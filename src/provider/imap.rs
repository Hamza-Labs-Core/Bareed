//! A small blocking IMAP4rev1 client with only the commands Bareed uses, and
//! the IMAP side of account sync, the change queue and folder creation.
use super::{mime, net, Io};
use crate::{store::val, Result};
use chrono::DateTime;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, HashSet},
    io::{BufRead, BufReader, Read, Write},
};

#[derive(Debug)]
struct Refused {
    bad: bool,
    response_code: Option<String>,
    detail: String,
}

impl Refused {
    fn new(status: &str, detail: &str) -> Self {
        let detail = detail.trim();
        let response_code = detail.starts_with('[').then(|| code(detail, "")).flatten()
            .and_then(|v| v.split_whitespace().next().map(str::to_ascii_uppercase));
        Self { bad: status.eq_ignore_ascii_case("BAD"), response_code, detail: detail.to_owned() }
    }

    fn permission_denied(&self) -> bool {
        matches!(self.response_code.as_deref(), Some("NOPERM" | "READ-ONLY"))
    }

    fn vanished(&self) -> bool {
        matches!(self.response_code.as_deref(), Some("EXPUNGEISSUED" | "NONEXISTENT"))
    }

    fn keyword_denied(&self) -> bool {
        self.bad || self.permission_denied()
            || matches!(self.response_code.as_deref(), Some("CANNOT" | "LIMIT" | "CLIENTBUG"))
    }
}
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.detail)
    }
}
impl std::error::Error for Refused {}

/// Largest single server response Bareed accepts (a whole message included).
const MAX_RESPONSE: usize = 256 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq)]
pub enum Item {
    Atom(String),
    Str(Vec<u8>),
    List(Vec<Item>),
    Nil,
}
impl Item {
    fn text(&self) -> String {
        match self {
            Item::Atom(a) => a.clone(),
            Item::Str(s) => String::from_utf8_lossy(s).into_owned(),
            _ => String::new(),
        }
    }
    fn number(&self) -> Option<u64> {
        match self {
            Item::Atom(a) => a.parse().ok(),
            _ => None,
        }
    }
}
/// Parses one response line, literals inline, into items.
struct Parser<'a> {
    b: &'a [u8],
    i: usize,
    depth: usize,
}
impl<'a> Parser<'a> {
    fn new(b: &'a [u8]) -> Self {
        Self { b, i: 0, depth: 0 }
    }
    fn space(&mut self) {
        while self.i < self.b.len() && matches!(self.b[self.i], b' ' | b'\r' | b'\n') {
            self.i += 1;
        }
    }
    fn all(&mut self) -> Result<Vec<Item>> {
        let mut out = vec![];
        loop {
            self.space();
            if self.i >= self.b.len() {
                return Ok(out);
            }
            out.push(self.item()?);
        }
    }
    fn item(&mut self) -> Result<Item> {
        self.space();
        let Some(&c) = self.b.get(self.i) else {
            return Err("The mail server sent an incomplete response.".into());
        };
        match c {
            b'(' => {
                // FETCH responses nest a few levels; anything deeper is hostile.
                if self.depth >= 32 {
                    return Err("The mail server sent a response nested too deeply.".into());
                }
                self.depth += 1;
                self.i += 1;
                let mut list = vec![];
                loop {
                    self.space();
                    match self.b.get(self.i) {
                        Some(b')') => {
                            self.i += 1;
                            self.depth -= 1;
                            return Ok(Item::List(list));
                        }
                        Some(_) => list.push(self.item()?),
                        None => return Err("The mail server sent an unfinished list.".into()),
                    }
                }
            }
            b'"' => {
                self.i += 1;
                let mut s = vec![];
                while let Some(&c) = self.b.get(self.i) {
                    self.i += 1;
                    match c {
                        b'\\' => {
                            if let Some(&n) = self.b.get(self.i) {
                                s.push(n);
                                self.i += 1;
                            }
                        }
                        b'"' => return Ok(Item::Str(s)),
                        _ => s.push(c),
                    }
                }
                Err("The mail server sent an unfinished string.".into())
            }
            b'{' => {
                let close = self.b[self.i..]
                    .iter()
                    .position(|&c| c == b'}')
                    .ok_or("Bad literal")?
                    + self.i;
                let digits = std::str::from_utf8(&self.b[self.i + 1..close])?.trim_end_matches('+');
                let n: usize = digits.parse()?;
                // "}\r\n" (a bare "\n" from lax servers is accepted too).
                let mut start = close + 1;
                if self.b.get(start) == Some(&b'\r') {
                    start += 1;
                }
                if self.b.get(start) == Some(&b'\n') {
                    start += 1;
                }
                let end = start.checked_add(n).ok_or("Bad literal")?;
                if end > self.b.len() {
                    return Err("The mail server sent a short literal.".into());
                }
                self.i = end;
                Ok(Item::Str(self.b[start..end].to_vec()))
            }
            _ => {
                let start = self.i;
                let mut depth = 0;
                while let Some(&c) = self.b.get(self.i) {
                    match c {
                        b'[' => depth += 1,
                        b']' => depth -= 1,
                        b' ' | b'(' | b')' | b'\r' | b'\n' if depth <= 0 => break,
                        _ => {}
                    }
                    self.i += 1;
                }
                // A stray ")" (say in a status line's free text) becomes its
                // own atom, so parsing always moves forward.
                if self.i == start {
                    self.i += 1;
                }
                let atom = String::from_utf8_lossy(&self.b[start..self.i]).into_owned();
                Ok(if atom.eq_ignore_ascii_case("NIL") {
                    Item::Nil
                } else {
                    Item::Atom(atom)
                })
            }
        }
    }
}
/// An IMAP nz-number: decimal digits without a sign or leading zero.
fn uid_number(text: &str) -> Option<u32> {
    let digits = text.bytes().all(|b| b.is_ascii_digit()) && !text.starts_with('0');
    digits.then(|| text.parse().ok()).flatten()
}
/// "[UIDVALIDITY 42]" style response codes found in status text.
fn code(text: &str, name: &str) -> Option<String> {
    let upper = text.to_ascii_uppercase();
    let start = upper.find(&format!("[{name}"))? + name.len() + 1;
    let end = text[start..].find(']')? + start;
    Some(text[start..end].trim().to_owned())
}

/// IMAP's modified UTF-7 for mailbox names (RFC 3501 5.1.3).
pub fn utf7_decode(name: &str) -> String {
    use base64::Engine;
    let mut out = String::new();
    let mut rest = name;
    while let Some(amp) = rest.find('&') {
        out.push_str(&rest[..amp]);
        let after = &rest[amp + 1..];
        let Some(dash) = after.find('-') else {
            out.push_str(&rest[amp..]);
            return out;
        };
        let chunk = &after[..dash];
        if chunk.is_empty() {
            out.push('&');
        } else {
            let decoded = base64::engine::general_purpose::STANDARD_NO_PAD
                .decode(chunk.replace(',', "/"))
                .ok()
                .filter(|b| b.len() % 2 == 0)
                .and_then(|b| {
                    String::from_utf16(
                        &b.chunks(2).map(|p| u16::from_be_bytes([p[0], p[1]])).collect::<Vec<_>>(),
                    )
                    .ok()
                });
            match decoded {
                Some(s) => out.push_str(&s),
                None => out.push_str(&rest[amp..amp + dash + 2]),
            }
        }
        rest = &after[dash + 1..];
    }
    out.push_str(rest);
    out
}
pub fn utf7_encode(name: &str) -> String {
    use base64::Engine;
    let mut out = String::new();
    let mut pending: Vec<u16> = vec![];
    let flush = |pending: &mut Vec<u16>, out: &mut String| {
        if !pending.is_empty() {
            let bytes: Vec<u8> = pending.iter().flat_map(|u| u.to_be_bytes()).collect();
            out.push('&');
            out.push_str(
                &base64::engine::general_purpose::STANDARD_NO_PAD
                    .encode(bytes)
                    .replace('/', ","),
            );
            out.push('-');
            pending.clear();
        }
    };
    for c in name.chars() {
        if (' '..='~').contains(&c) {
            flush(&mut pending, &mut out);
            if c == '&' {
                out.push_str("&-");
            } else {
                out.push(c);
            }
        } else {
            let mut buf = [0u16; 2];
            pending.extend_from_slice(c.encode_utf16(&mut buf));
        }
    }
    flush(&mut pending, &mut out);
    out
}

/// A command argument: either sent as typed, or as an IMAP string.
pub enum Arg<'a> {
    Raw(&'a str),
    Str(&'a [u8]),
}
pub struct Response {
    pub untagged: Vec<Vec<u8>>,
    pub text: String,
}
#[derive(Default, Debug)]
pub struct Fetched {
    gmail_id: Option<u64>,
    size: Option<u64>,
    /// None when the response carried no FLAGS item at all, which is not
    /// the same answer as an explicit empty "FLAGS ()".
    pub flags: Option<Vec<String>>,
    pub body: Option<Vec<u8>>,
    pub internal_date: Option<String>,
}
pub struct Mailbox {
    exists: Option<u32>,
    modseq: Option<u64>,
    pub readonly: bool,
    pub validity: u64,
    pub permanent_flags: Vec<String>,
}

pub struct Imap {
    conn: BufReader<net::Stream>,
    tag: u32,
    pub caps: HashSet<String>,
}
impl Imap {
    /// Connects with implicit TLS ("TLS") or STARTTLS. Nothing is sent in
    /// plain text except the STARTTLS command itself.
    pub fn connect(
        host: &str,
        port: u16,
        security: &str,
        tls: std::sync::Arc<rustls::ClientConfig>,
    ) -> Result<Self> {
        let tcp = net::Stream::connect(host, port)?;
        let stream = match security {
            "TLS" => net::Stream::tls(tcp, host, tls.clone())?,
            "STARTTLS" => net::Stream::Plain(tcp),
            _ => return Err("Choose TLS or STARTTLS for the incoming server.".into()),
        };
        let mut imap = Self {
            conn: BufReader::new(stream),
            tag: 0,
            caps: HashSet::new(),
        };
        let greeting = imap.read_line()?;
        if !(greeting.starts_with(b"* OK") || greeting.starts_with(b"* PREAUTH")) {
            return Err("The incoming mail server refused the connection.".into());
        }
        if security == "STARTTLS" {
            imap.command(&[Arg::Raw("STARTTLS")])?;
            let Imap { conn, tag, .. } = imap;
            if !conn.buffer().is_empty() {
                return Err("The incoming mail server sent data before encryption started.".into());
            }
            let tcp = conn.into_inner().into_plain()?;
            imap = Self {
                conn: BufReader::new(net::Stream::tls(tcp, host, tls)?),
                tag,
                caps: HashSet::new(),
            };
        }
        imap.capabilities()?;
        Ok(imap)
    }
    pub fn login(&mut self, user: &str, password: &str) -> Result<()> {
        if !self.conn.get_ref().is_tls() {
            return Err("Refusing to send a password without encryption.".into());
        }
        self.command(&[
            Arg::Raw("LOGIN"),
            Arg::Str(user.as_bytes()),
            Arg::Str(password.as_bytes()),
        ])
        .map_err(|e| format!("The incoming mail server rejected the sign-in: {e}"))?;
        self.capabilities()?;
        Ok(())
    }
    fn capabilities(&mut self) -> Result<()> {
        let r = self.command(&[Arg::Raw("CAPABILITY")])?;
        for line in r.untagged {
            let items = Parser::new(&line).all()?;
            if items.first().is_some_and(|i| i.text().eq_ignore_ascii_case("CAPABILITY")) {
                self.caps = items[1..].iter().map(|i| i.text().to_ascii_uppercase()).collect();
            }
        }
        Ok(())
    }
    pub fn has(&self, cap: &str) -> bool {
        self.caps.contains(&cap.to_ascii_uppercase())
    }
    /// One logical response line, CRLF removed, with literals kept inline.
    fn read_line(&mut self) -> Result<Vec<u8>> {
        let mut line = vec![];
        loop {
            let before = line.len();
            let n = (&mut self.conn)
                .take((MAX_RESPONSE - line.len()) as u64 + 1)
                .read_until(b'\n', &mut line)?;
            if n == 0 {
                return Err("The mail server closed the connection.".into());
            }
            if line.len() > MAX_RESPONSE {
                return Err("The mail server sent a response that is too large.".into());
            }
            let physical = &line[before..];
            let trimmed = physical.strip_suffix(b"\r\n").or(physical.strip_suffix(b"\n"));
            let Some(trimmed) = trimmed else {
                return Err("The mail server closed the connection.".into());
            };
            // "{123}" or "{123+}" at the end announces a literal of that many bytes.
            let literal = trimmed
                .strip_suffix(b"}")
                .and_then(|t| t.iter().rposition(|&c| c == b'{').map(|p| &t[p + 1..]))
                .and_then(|d| std::str::from_utf8(d).ok())
                .and_then(|d| d.trim_end_matches('+').parse::<usize>().ok());
            match literal {
                Some(size) => {
                    if line.len() + size > MAX_RESPONSE {
                        return Err("The mail server sent a message that is too large.".into());
                    }
                    let start = line.len();
                    line.resize(start + size, 0);
                    self.conn.read_exact(&mut line[start..])?;
                }
                None => {
                    let cut = line.len() - (physical.len() - trimmed.len());
                    line.truncate(cut);
                    return Ok(line);
                }
            }
        }
    }
    fn write_str(&mut self, out: &mut Vec<u8>, s: &[u8]) -> Result<()> {
        let plain = !s.is_empty()
            && s.iter().all(|&c| (0x20..0x7f).contains(&c));
        if plain {
            out.push(b'"');
            for &c in s {
                if c == b'"' || c == b'\\' {
                    out.push(b'\\');
                }
                out.push(c);
            }
            out.push(b'"');
            return Ok(());
        }
        // Anything else goes as a literal once the server is ready for it.
        out.extend_from_slice(format!("{{{}}}\r\n", s.len()).as_bytes());
        self.conn.get_mut().write_all(out)?;
        self.conn.get_mut().flush()?;
        out.clear();
        let reply = self.read_line()?;
        if !reply.starts_with(b"+") {
            return Err(format!("The mail server refused: {}", String::from_utf8_lossy(&reply)).into());
        }
        out.extend_from_slice(s);
        Ok(())
    }
    pub fn command(&mut self, args: &[Arg]) -> Result<Response> {
        self.tag += 1;
        let tag = format!("b{}", self.tag);
        let mut out = tag.clone().into_bytes();
        for a in args {
            out.push(b' ');
            match a {
                Arg::Raw(r) => out.extend_from_slice(r.as_bytes()),
                Arg::Str(s) => self.write_str(&mut out, s)?,
            }
        }
        out.extend_from_slice(b"\r\n");
        self.conn.get_mut().write_all(&out)?;
        self.conn.get_mut().flush()?;
        let mut untagged = vec![];
        let mut answered = false;
        loop {
            let line = self.read_line()?;
            if let Some(rest) = line.strip_prefix(b"* ") {
                untagged.push(rest.to_vec());
            } else if line.starts_with(b"+") {
                // Gmail sends a SASL error challenge before the tagged NO.
                if matches!(args.first(), Some(Arg::Raw("AUTHENTICATE"))) {
                    if answered {
                        self.conn.get_mut().write_all(b"*\r\n")?;
                        self.conn.get_mut().flush()?;
                        return Err("Unexpected second IMAP authentication challenge.".into());
                    }
                    answered = true;
                    self.conn.get_mut().write_all(b"\r\n")?;
                    self.conn.get_mut().flush()?;
                }
                continue;
            } else if let Some(rest) = line.strip_prefix(format!("{tag} ").as_bytes()) {
                let text = String::from_utf8_lossy(rest).into_owned();
                let (status, detail) = text.split_once(' ').unwrap_or((&text, ""));
                if status.eq_ignore_ascii_case("OK") {
                    return Ok(Response {
                        untagged,
                        text: detail.to_owned(),
                    });
                }
                if status.eq_ignore_ascii_case("NO") || status.eq_ignore_ascii_case("BAD") {
                    return Err(Box::new(Refused::new(status, detail)));
                }
                return Err(detail.trim().to_owned().into());
            }
        }
    }
    pub fn list(&mut self) -> Result<Vec<(Vec<String>, String, String)>> {
        let r = self.command(&[Arg::Raw("LIST"), Arg::Raw("\"\""), Arg::Raw("\"*\"")])?;
        let mut out = vec![];
        for line in r.untagged {
            let items = Parser::new(&line).all()?;
            if items.len() >= 4 && items[0].text().eq_ignore_ascii_case("LIST") {
                let flags = match &items[1] {
                    Item::List(l) => l.iter().map(Item::text).collect(),
                    _ => vec![],
                };
                let delim = if items[2] == Item::Nil { String::new() } else { items[2].text() };
                out.push((flags, delim, utf7_decode(&items[3].text())));
            }
        }
        Ok(out)
    }
    pub fn select(&mut self, name: &str, readonly: bool) -> Result<Mailbox> {
        let encoded = utf7_encode(name);
        let args = [Arg::Raw(if readonly { "EXAMINE" } else { "SELECT" }),
            Arg::Str(encoded.as_bytes()), Arg::Raw("(CONDSTORE)")];
        let r = if self.has("CONDSTORE") {
            match self.command(&args) {
                Err(e) if e.is::<Refused>() => self.command(&args[..2])?,
                result => result?,
            }
        } else {
            self.command(&args[..2])?
        };
        let mut modseq = None;
        let mut exists = None;
        let mut validity = None;
        let mut permanent = vec![];
        for line in &r.untagged {
            let text = String::from_utf8_lossy(line);
            let mut words = text.split_whitespace();
            let number = words.next();
            if words.next().is_some_and(|w| w.eq_ignore_ascii_case("EXISTS")) {
                exists = number.and_then(|n| n.parse().ok());
            }
            if let Some(v) = code(&text, "HIGHESTMODSEQ") {
                modseq = v.parse::<u64>().ok().filter(|&n| n != 0);
            }
            if let Some(v) = code(&text, "UIDVALIDITY") {
                validity = v.parse().ok();
            }
            if let Some(p) = code(&text, "PERMANENTFLAGS") {
                permanent = p
                    .trim_matches(['(', ')'])
                    .split_whitespace()
                    .map(str::to_owned)
                    .collect();
            }
        }
        Ok(Mailbox {
            exists,
            modseq,
            readonly: readonly || r.text.split_whitespace().next().is_some_and(|v| v.eq_ignore_ascii_case("[READ-ONLY]")),
            validity: validity.ok_or("The mail server did not report UIDVALIDITY.")?,
            permanent_flags: permanent,
        })
    }
    fn select_for_keywords(&mut self, name: &str) -> Result<Mailbox> {
        match self.select(name, false) {
            Err(e) if e.downcast_ref::<Refused>().is_some_and(Refused::permission_denied) => self.select(name, true),
            result => result,
        }
    }
    fn search_window(&mut self, high: &mut u32) -> Result<Vec<u32>> {
        let low = high.saturating_sub(63).max(1);
        let ids = self.search(&[Arg::Raw(&format!("UID SEARCH {low}:{high}"))])?;
        if ids.len() != (*high - low + 1) as usize {
            return Err("IMAP folder changed during search. Retry sync.".into());
        }
        *high = low - 1;
        Ok(ids)
    }
    fn search(&mut self, args: &[Arg]) -> Result<Vec<u32>> {
        let r = self.command(args)?;
        // RFC 3501 sends "* SEARCH" even for an empty mailbox. Without it, or
        // with a UID that doesn't parse, the answer is incomplete, and sync
        // would otherwise take it as "everything was deleted".
        let mut ids = vec![];
        let mut answered = false;
        for line in r.untagged {
            let items = Parser::new(&line).all()?;
            if matches!(items.first(), Some(Item::Atom(a)) if a.eq_ignore_ascii_case("SEARCH")) {
                answered = true;
                for item in &items[1..] {
                    let uid = match item {
                        Item::Atom(a) => uid_number(a),
                        _ => None,
                    }
                    .ok_or("The mail server sent an unreadable search result.")?;
                    ids.push(uid);
                }
            }
        }
        if !answered {
            return Err("The mail server didn't list the folder's messages.".into());
        }
        ids.sort_unstable();
        ids.dedup();
        Ok(ids)
    }
    fn fetches(untagged: &[Vec<u8>]) -> Result<BTreeMap<u32, Fetched>> {
        let mut out = BTreeMap::new();
        for line in untagged {
            let items = Parser::new(line).all()?;
            if items.len() < 3 || !items[1].text().eq_ignore_ascii_case("FETCH") {
                continue;
            }
            let Item::List(pairs) = &items[2] else { continue };
            let mut uid = None;
            let mut f = Fetched::default();
            for pair in pairs.chunks(2) {
                let [key, value] = pair else { continue };
                match key.text().to_ascii_uppercase().as_str() {
                    "UID" => uid = value.number(),
                    "X-GM-MSGID" => f.gmail_id = value.number(),
                    "RFC822.SIZE" => f.size = value.number(),
                    "FLAGS" => {
                        if let Item::List(l) = value {
                            f.flags = Some(l.iter().map(Item::text).collect());
                        }
                    }
                    "INTERNALDATE" => f.internal_date = Some(value.text()),
                    "BODY[]" | "RFC822" => {
                        if let Item::Str(s) = value {
                            f.body = Some(s.clone());
                        }
                    }
                    _ => {}
                }
            }
            if let Some(uid) = uid {
                let entry: &mut Fetched = out.entry(uid as u32).or_default();
                entry.gmail_id = f.gmail_id.or(entry.gmail_id);
                if f.flags.is_some() {
                    entry.flags = f.flags;
                }
                entry.size = f.size.or(entry.size);
                entry.body = f.body.or(entry.body.take());
                entry.internal_date = f.internal_date.or(entry.internal_date.take());
            }
        }
        Ok(out)
    }
    fn set(uids: &[u32]) -> String {
        uids.iter().map(u32::to_string).collect::<Vec<_>>().join(",")
    }
    pub fn fetch(&mut self, uids: &[u32], items: &str) -> Result<BTreeMap<u32, Fetched>> {
        if uids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let r = self.command(&[Arg::Raw(&format!("UID FETCH {} {items}", Self::set(uids)))])?;
        Self::fetches(&r.untagged)
    }
    /// Adds or removes one flag; returns the flags the server reported back.
    pub fn store(&mut self, uid: u32, add: bool, flag: &str) -> Result<Option<Vec<String>>> {
        let r = self.command(&[Arg::Raw(&format!(
            "UID STORE {uid} {}FLAGS ({flag})",
            if add { "+" } else { "-" }
        ))])?;
        Ok(Self::fetches(&r.untagged)?.remove(&uid).and_then(|f| f.flags))
    }
    /// Moves one message; returns (destination UIDVALIDITY, new UID) from COPYUID.
    pub fn move_to(&mut self, uid: u32, target: &str) -> Result<Option<(u64, u64)>> {
        let encoded = utf7_encode(target);
        let r = self.command(&[Arg::Raw(&format!("UID MOVE {uid}")), Arg::Str(encoded.as_bytes())])?;
        let texts = std::iter::once(r.text.clone())
            .chain(r.untagged.iter().map(|l| String::from_utf8_lossy(l).into_owned()));
        for text in texts {
            if let Some(c) = code(&text, "COPYUID") {
                let parts: Vec<&str> = c.split_whitespace().collect();
                if let [v, _, new] = parts[..] {
                    if let (Ok(v), Ok(new)) = (v.parse(), new.parse()) {
                        return Ok(Some((v, new)));
                    }
                }
            }
        }
        Ok(None)
    }
    pub fn create(&mut self, name: &str) -> Result<()> {
        let encoded = utf7_encode(name);
        self.command(&[Arg::Raw("CREATE"), Arg::Str(encoded.as_bytes())])?;
        Ok(())
    }
    pub fn logout(mut self) {
        let _ = self.command(&[Arg::Raw("LOGOUT")]);
    }
}

// ---- Account operations -------------------------------------------------------

fn port(config: &Value, key: &str) -> Result<u16> {
    let v = &config[key];
    let n = v
        .as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|n| (1..65536).contains(n))
        .ok_or("Check the incoming and outgoing TLS settings and ports.")?;
    Ok(n as u16)
}
/// TLS for this account: the pinned Bridge certificate for Proton, public roots otherwise.
pub fn tls(config: &Value) -> Result<std::sync::Arc<rustls::ClientConfig>> {
    if config["provider"] == "proton" || (cfg!(test) && config["testPinnedTls"] == true) {
        for k in ["imapHost", "smtpHost"] {
            if !matches!(val(config, &format!("/{k}")).as_str(), "localhost" | "127.0.0.1" | "::1") {
                return Err("Proton Mail Bridge must be on this computer.".into());
            }
        }
        return net::pinned_tls(&val(config, "/certificate"));
    }
    net::public_tls()
}
/// Validates the server settings and stores both ports as JSON numbers, as
/// earlier versions did: the account identity hashes the incoming port, so a
/// reconnect must produce the same value to find the same mailbox.
pub fn check(config: &mut Value) -> Result<()> {
    for p in ["imap", "smtp"] {
        let name = format!("{p}Port");
        config[&name] = json!(port(config, &name)?);
        if !matches!(val(config, &format!("/{p}Tls")).as_str(), "TLS" | "STARTTLS") {
            return Err("Check the incoming and outgoing TLS settings and ports.".into());
        }
    }
    Ok(())
}
pub fn open(config: &Value) -> Result<Imap> {
    let mut c = Imap::connect(
        &val(config, "/imapHost"),
        port(config, "imapPort")?,
        &val(config, "/imapTls"),
        tls(config)?,
    )?;
    if config["google"] == true {
        if !c.conn.get_ref().is_tls() {
            return Err("Google sign-in requires TLS.".into());
        }
        let response = super::google::xoauth2(config)?;
        if let Err(e) = c.command(&[Arg::Raw("AUTHENTICATE"), Arg::Raw("XOAUTH2"), Arg::Raw(&response)]) {
            if e.downcast_ref::<Refused>().is_some_and(|r| r.response_code.as_deref() == Some("AUTHENTICATIONFAILED")) {
                return Err(Box::new(super::google::Rejected));
            }
            return Err(e);
        }
        c.capabilities()?;
    } else {
        c.login(&val(config, "/username"), &val(config, "/password"))?;
    }
    Ok(c)
}
/// The remote identity of an IMAP message: [folder, UIDVALIDITY, UID] as
/// compact JSON with non-ASCII escaped, byte for byte as earlier versions
/// stored it.
pub fn remote_key(folder: &str, validity: u64, uid: u64) -> String {
    let mut out = String::new();
    for c in json!([folder, validity, uid]).to_string().chars() {
        if c.is_ascii() {
            out.push(c);
        } else {
            for unit in c.encode_utf16(&mut [0; 2]) {
                out.push_str(&format!("\\u{unit:04x}"));
            }
        }
    }
    out
}
pub fn folders(config: &Value, c: &mut Imap) -> Result<Vec<Value>> {
    let proton = config["provider"] == "proton";
    let mut out = vec![];
    for (flags, delim, name) in c.list()? {
        let tags: HashSet<String> = flags
            .iter()
            .map(|f| f.trim_start_matches('\\').to_lowercase())
            .collect();
        if tags.contains("noselect") {
            continue;
        }
        let mut role = ["trash", "junk", "spam", "archive", "sent", "drafts"]
            .into_iter()
            .find(|r| tags.contains(*r))
            .unwrap_or("")
            .to_owned();
        let lower = name.to_lowercase();
        // RFC 6154 allows read-only virtual All mailboxes. Only Gmail's
        // label model makes moving to All an Inbox removal.
        if config["provider"] == "imap" && c.has("X-GM-EXT-1") && role.is_empty() && flags.iter().any(|f| f.eq_ignore_ascii_case(r"\All")) {
            role = "all".into();
        }
        if role.is_empty() && ["inbox", "archive", "trash", "drafts", "sent", "spam"].contains(&lower.as_str()) {
            role = lower.clone();
        }
        if proton && !delim.is_empty() && lower.starts_with(&format!("labels{}", delim.to_lowercase())) {
            role = "label".into();
        }
        let mut row = json!({"id":name,"name":name,"role":role});
        if tags.contains("trash") || tags.contains("junk") || tags.contains("spam") {
            row["verified"] = json!(true);
        }
        if tags.contains("all")
            || tags.contains("flagged")
            || tags.contains("important")
            || matches!(lower.as_str(), "all mail" | "[gmail]/all mail" | "starred")
            || role == "label"
        {
            row["virtual"] = json!(true);
        }
        out.push(row);
    }
    Ok(out)
}
fn received(f: &Fetched) -> DateTime<chrono::FixedOffset> {
    f.internal_date
        .as_deref()
        .and_then(|d| DateTime::parse_from_str(d.trim(), "%d-%b-%Y %H:%M:%S %z").ok())
        .unwrap_or_else(|| chrono::Utc::now().fixed_offset())
}
fn keyword_cursor(c: &Imap, folder: &str, meta: &Mailbox, refused: bool) -> Value {
    let allowed = !refused && !meta.readonly && allows_arbitrary_keywords(&meta.permanent_flags);
    json!({"cursor":folder,"value":{"validity":meta.validity,"rights":folder_rights(c, meta),"keywords":allowed,"storeRefused":refused,
        "checkedAt":chrono::Utc::now().timestamp()}})
}

/// True only when the mailbox explicitly advertises `PERMANENTFLAGS (\*)`,
/// meaning arbitrary custom keywords can be persisted. Empty/omitted
/// `PERMANENTFLAGS` or servers listing only specific keywords stay local-only
/// so sync never overwrites local categories.
fn allows_arbitrary_keywords(permanent_flags: &[String]) -> bool {
    permanent_flags.iter().any(|f| f == "\\*")
}

fn body_batches<'a>(mut rest: &'a [u32], sizes: &'a BTreeMap<u32, Fetched>) -> impl Iterator<Item = &'a [u32]> {
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let mut bytes = 0u64;
        let mut n = 0;
        for uid in rest {
            let size = sizes.get(uid).and_then(|row| row.size).unwrap_or(2 << 20);
            if n > 0 && bytes.saturating_add(size) > 8 << 20 {
                break;
            }
            bytes = bytes.saturating_add(size);
            n += 1;
        }
        let (batch, tail) = rest.split_at(n);
        rest = tail;
        Some(batch)
    })
}

/// Streams every folder to the desktop process, asking which bodies it lacks.
pub fn sync(io: &mut Io, config: &Value, c: &mut Imap, folders: &[Value], cursors: &Value) -> Result<()> {
    let proton = config["provider"] == "proton";
    let mut labels = Sha256::new();
    // Bridge exposes each label as another mailbox. Ask the parent for
    // cached digests one window at a time, keeping both IPC directions bounded.
    let mut label_folders: Vec<_> = folders.iter().filter(|f| f["role"] == "label").collect();
    label_folders.sort_by_key(|f| f["id"].as_str());
    for folder in label_folders {
        let id = val(folder, "/id");
        let meta = c.select(&id, true)?;
        let validity = meta.validity;
        let mut high = meta.exists.ok_or("Missing IMAP EXISTS count")?;
        labels.update((id.len() as u64).to_be_bytes());
        labels.update(id.as_bytes());
        labels.update(validity.to_be_bytes());
        labels.update(high.to_be_bytes());
        // Label membership can change on either side of an interrupted
        // window. Rebuild it from all UIDs, reusing cached message digests.
        io.emit(&json!({"labelStart":id}))?;
        while high > 0 {
            let ids = c.search_window(&mut high)?;
            for uid in &ids {
                labels.update(uid.to_be_bytes());
            }
            io.emit(&json!({"labelHeads":id,"validity":validity,"uids":ids}))?;
            let mut keys = io.receive()?;
            let missing: Vec<_> = ids.iter().copied().filter(|uid| !keys[uid.to_string()].is_string()).collect();
            let sizes = c.fetch(&missing, "(RFC822.SIZE)")?;
            for chunk in body_batches(&missing, &sizes) {
                let fetched = c.fetch(chunk, "(BODY.PEEK[])")?;
                for uid in chunk {
                    let raw = fetched.get(uid).and_then(|r| r.body.as_deref()).ok_or("Incomplete Bridge label")?;
                    keys[uid.to_string()] = json!(mime::bridge_key(raw));
                }
            }
            io.emit(&json!({"labelKeys":id,"keys":keys,"validity":validity}))?;
        }
        io.emit(&json!({"cursor":id,"value":{"validity":validity}}))?;
    }
    let labels = if proton { json!(format!("{:x}", labels.finalize())) } else { Value::Null };
    // Finish an interrupted folder before repeating completed scans. Seed
    // Focused from small Sent folders first, but never make Inbox wait
    // for a historical Sent import.
    let mut mail_folders = Vec::new();
    for folder in folders.iter().filter(|f| f["role"] != "label") {
        let id = val(folder, "/id");
        let priority = if cursors[&id]["scan"]["remaining"].is_number() {
            0
        } else if folder["role"] == "sent" && c.select(&id, true)?.exists.is_some_and(|n| n <= 64) {
            1
        } else if folder["role"] == "inbox" {
            2
        } else {
            3
        };
        mail_folders.push((priority, folder));
    }
    mail_folders.sort_by_key(|(priority, _)| *priority);
    for (_, folder) in mail_folders {
        let fid = val(folder, "/id");
        // EXAMINE preserves Recent but cannot establish write access.
        // ACLs and PERMANENTFLAGS can change without a new UIDVALIDITY.
        let mut meta = c.select(&fid, true)?;
        let previous = &cursors[&fid];
        let now = chrono::Utc::now().timestamp();
        let cached = previous["keywords"]
            .as_bool()
            .filter(|_| {
                previous["rights"]["validity"] == meta.validity
                    && previous["rights"]["writable"].is_boolean()
            })
            .filter(|_| previous["validity"].as_u64() == Some(meta.validity))
            .filter(|_| {
                previous["checkedAt"]
                    .as_i64()
                    .is_some_and(|at| (0..86400).contains(&now.saturating_sub(at)))
            });
        let keywords = if proton {
            false
        } else if let Some(known) = cached {
            known
        } else {
            meta = c.select_for_keywords(&fid)?;
            // A refreshed ACL cannot disprove a failed STORE for this mailbox.
            let refused = previous["validity"] == meta.validity && previous["storeRefused"] == true;
            let cursor = keyword_cursor(c, &fid, &meta, refused);
            io.emit(&cursor)?;
            cursor["value"]["keywords"] == true
        };
        if proton { meta = c.select_for_keywords(&fid)?; }
        let validity = meta.validity;
        let no_keywords = !keywords;
        // SEARCH takes sequence numbers but returns UIDs. Descending windows
        // avoid scanning gaps in sparse UID spaces. Expunges can shift a UID
        // down into the next window, never up past it. Filter that overlap.
        let scan = &previous["scan"];
        // Old checkpoints lack a high-water UID. Bridge must also reapply
        // rebuilt labels to messages above the interrupted mail window.
        let resume = scan["validity"] == validity && scan["remaining"].is_u64()
            && scan["top"].is_u64() && scan["labels"] == labels;
        let mut high = meta.exists.ok_or("Missing IMAP EXISTS count")?;
        // A completed, uninterrupted pass can be skipped if the server
        // confirms no flag, append or expunge changes. Bridge labels have
        // independent state, so they must still be reconciled.
        let unchanged = if !proton && !resume && meta.modseq.is_some() {
            json!({"validity":validity,"modseq":meta.modseq,"exists":high,"keywords":keywords})
        } else { Value::Null };
        if !unchanged.is_null() && scan == &unchanged && cached.is_some() {
            continue;
        }
        let old_top = scan["top"].as_u64().unwrap_or_default();
        let mut top = 0;
        let mut tail = 0;
        let mut before = u64::MAX;
        let mut count = 0;
        if resume {
            top = old_top;
            tail = high;
            let remaining = scan["remaining"].as_u64().and_then(|n| u32::try_from(n).ok());
            high = high.min(remaining.unwrap_or(u32::MAX));
            before = scan["before"].as_u64().unwrap_or(before);
            count = scan["count"].as_u64().unwrap_or_default();
        }
        io.emit(&json!({"begin":fid,"full":true,"resume":resume,"count":count}))?;
        // Sweep from current EXISTS down to the previous top UID. Keep
        // the old checkpoint until the entire tail is covered so another
        // disconnect cannot leave a gap between the two scans.
        while tail > 0 || high > 0 {
            let ids = if tail > 0 {
                let mut ids = c.search_window(&mut tail)?;
                if ids.first().is_some_and(|&uid| u64::from(uid) <= old_top) {
                    tail = 0;
                }
                ids.retain(|&uid| u64::from(uid) > old_top);
                ids
            } else {
                let mut ids = c.search_window(&mut high)?;
                ids.retain(|&uid| u64::from(uid) < before);
                let Some(&first) = ids.first() else { continue };
                before = u64::from(first);
                ids
            };
            let Some(&last) = ids.last() else { continue };
            top = top.max(u64::from(last));
            count += ids.len() as u64;
            let chunk = ids.as_slice();
            let fetched = c.fetch(chunk, "(RFC822.SIZE FLAGS)")?;
            if !chunk.iter().all(|uid| fetched.get(uid).is_some_and(|row| row.flags.is_some())) {
                return Err("Incomplete IMAP flag list".into());
            }
            let heads: Vec<Value> = fetched.iter().rev()
                .filter(|(uid,_)| chunk.contains(uid))
                .map(|(uid, row)| {
                    let mut head = mime::flags(row.flags.as_deref().unwrap_or_default());
                    head["remote"] = json!(remote_key(&fid, validity, *uid as u64));
                    head["folder"] = json!(fid);
                    if proton {
                        head.as_object_mut().unwrap().remove("categories");
                    } else if no_keywords {
                        head["localCategories"] = json!(true);
                    }
                    head
                })
                .collect();
            io.emit(&json!({"heads":heads}))?;
            let needed = io.receive()?;
            let uids: Vec<u32> = needed
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| serde_json::from_str::<Value>(r.as_str()?).ok())
                .filter(|r| r[0] == json!(fid) && r[1].as_u64() == Some(validity))
                .filter_map(|r| r[2].as_u64().map(|u| u as u32))
                .collect();
            // Bound aggregate literals, not just the number of UIDs. A large
            // message travels alone. Servers omitting SIZE get small batches.
            for batch in body_batches(&uids, &fetched) {
                let bodies=c.fetch(batch, "(BODY.PEEK[] FLAGS INTERNALDATE)")?;
                if !batch.iter().all(|id|bodies.contains_key(id)) {return Err("Incomplete IMAP body list".into());}
                for (uid, row) in bodies.into_iter().rev().filter(|(uid,_)| batch.contains(uid)) {
                    let raw = row.body.as_ref().ok_or("Missing IMAP body")?;
                    let mut msg = mime::read(raw, received(&row));
                    let state = mime::flags(row.flags.as_deref().unwrap_or_default());
                    for k in ["isRead", "flagged"] {
                        msg[k] = state[k].clone();
                    }
                    if !proton {
                        if no_keywords {
                            msg["localCategories"] = json!(true);
                        }
                        msg["categories"] = state["categories"].clone();
                    }
                    msg["folder"] = json!(fid);
                    msg["remote"] = json!(remote_key(&fid, validity, uid as u64));
                    if proton {
                        let key = mime::bridge_key(raw);
                        msg["bridgeKey"] = json!(key);
                    }
                    io.emit(&json!({"message":msg,"incoming":folder["role"] == "inbox"}))?;
                }
            }
            if tail == 0 {
                io.emit(&json!({"scan":fid,"value":{"validity":validity,"remaining":high,
                    "top":top,"before":before,"count":count,"labels":labels}}))?;
            }
        }
        let rights = if !proton && cached.is_some() && previous["rights"]["validity"] == validity {
            previous["rights"].clone()
        } else { folder_rights(c,&meta) };
        io.emit(&json!({"end":fid,"coverage":rights,"unchanged":unchanged}))?;
    }
    Ok(())
}
/// A moved message has a new folder and UID. Look for its Message-ID
/// without issuing any STORE or MOVE against the new copy.
fn locate(config: &Value, c: &mut Imap, action: &Value) -> Result<Value> {
    let mid = val(action, "/messageId");
    if !mid.is_empty() {
        for f in folders(config, c)?.iter().filter(|f| f["role"] != "label") {
            let name = val(f, "/id");
            let meta = match c.select(&name, true) {
                Err(e) if e.is::<Refused>() => continue,
                result => result?,
            };
            let matches = match c.search(&[Arg::Raw("UID SEARCH HEADER Message-ID"), Arg::Str(mid.as_bytes())]) {
                Err(e) if e.is::<Refused>() => continue,
                result => result?,
            };
            for uid in matches {
                if let Some(flags) = c.fetch(&[uid], "(FLAGS)")?.remove(&uid).and_then(|r| r.flags) {
                    return Ok(json!({"gone":true,"folder":name,"isRead":mime::flags(&flags)["isRead"],
                        "remote":remote_key(&name, meta.validity, uid.into())}));
                }
            }
        }
    }
    Ok(json!({"gone":true}))
}
/// Never choose between multiple copies of the same Message-ID.
fn find_copy(c: &mut Imap, target: &str, meta: Mailbox, gmail_id: Option<u64>, action: &Value) -> Result<Value> {
    let ids = if let Some(id) = gmail_id {
        c.search(&[Arg::Raw(&format!("UID SEARCH X-GM-MSGID {id}"))])?
    } else if let Some(mid) = action["messageId"].as_str().filter(|s| !s.is_empty()) {
        c.search(&[Arg::Raw("UID SEARCH HEADER Message-ID"), Arg::Str(mid.as_bytes())])?
    } else {
        return Ok(json!({"gone":true}));
    };
    let [uid] = ids.as_slice() else { return Ok(json!({"gone":true})) };
    Ok(json!({"remote":remote_key(target, meta.validity, (*uid).into())}))
}

/// MOVE already succeeded (or the source vanished before a replay).
/// An interrupted lookup must leave the receipt and later edits queued.
/// On retry, a missing source UID leads straight back to this lookup.
fn archived(c: &mut Imap, target: &str, gmail_id: Option<u64>, action: &Value) -> Result<Value> {
    match c.select(target, true) {
        Ok(meta) => find_copy(c, target, meta, gmail_id, action),
        Err(e) if e.is::<Refused>() => Ok(json!({"gone":true})),
        Err(e) => Err(e),
    }
}

/// Older queued moves may predate the explicit All Mail marker.
pub(crate) fn archive_move(config: &Value, action: &Value) -> bool {
    config["provider"] == "imap" && action["type"] == "move"
        && (action["archiveAll"] == true || config["folders"].as_array().is_some_and(|folders| {
            folders.iter().any(|f| f["role"] == "all" && f["id"].is_string() && f["id"] == action["value"])
        }))
}

/// Replays one queued local change on the server; returns the message's
/// remote key afterwards (a move gives it a new one).
pub fn apply(config: &Value, c: &mut Imap, remote: &str, action: &Value, mut emit: impl FnMut(&Value) -> Result<()>) -> Result<Value> {
    let r: Value = serde_json::from_str(remote).map_err(|_| "Invalid remote message key.")?;
    let (folder, validity, uid) = (
        r[0].as_str().ok_or("Invalid remote message key.")?.to_owned(),
        r[1].as_u64().ok_or("Invalid remote message key.")?,
        r[2].as_u64().and_then(|n| u32::try_from(n).ok()).ok_or("Invalid remote message key.")?,
    );
    let kind = val(action, "/type");
    let value = val(action, "/value");
    if kind == "find inbox" && config["provider"] == "imap" {
        let inbox = crate::timed::folder(config, "role", "inbox").ok_or("No Inbox for this account.")?;
        let gmail_id = if c.has("X-GM-EXT-1") {
            match c.select(&folder, true) {
                Ok(meta) if meta.validity == validity => c.fetch(&[uid], "(UID X-GM-MSGID)")?.get(&uid).and_then(|f| f.gmail_id),
                Ok(_) => None,
                // A deleted or renamed label no longer supplies a Gmail ID.
                Err(e) if e.is::<Refused>() => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        let meta = c.select(&inbox, true)?;
        return find_copy(c, &inbox, meta, gmail_id, action);
    }
    if kind == "classify" || (kind == "move" && folder == value) {
        return Ok(json!({"remote":remote}));
    }
    // Proton Mail Bridge has no arbitrary IMAP keyword support and cannot
    // remove labels over IMAP: keep colour categories local-only and ack locally.
    if config["provider"] == "proton" && matches!(kind.as_str(), "categorize" | "uncategorize") {
        return Ok(json!({"remote":remote}));
    }
    let timed = action["source"].is_string();
    let archive = archive_move(config, action);
    if archive && action["inbox"].is_string() && action["inbox"] != folder {
        return Ok(json!({"remote":remote}));
    }
    if timed && action["source"] != folder {
        return locate(config, c, action);
    }
    let meta = if matches!(kind.as_str(), "categorize" | "uncategorize") {
        c.select_for_keywords(&folder)?
    } else {
        match c.select(&folder, false) {
            Err(e) if timed && e.is::<Refused>() => {
                if c.list()?.iter().any(|(_, _, name)| name == &folder) {
                    return Err(e);
                }
                return locate(config, c, action);
            }
            other => other?,
        }
    };
    if config["provider"] == "imap"
        && (meta.readonly || !allows_arbitrary_keywords(&meta.permanent_flags))
    {
        // A SELECT alone can downgrade access, never prove that STORE works.
        emit(&keyword_cursor(c, &folder, &meta, false))?;
    }
    let fetched = if meta.validity != validity {
        BTreeMap::new()
    } else {
        let items = if archive && c.has("X-GM-EXT-1") { "(UID FLAGS X-GM-MSGID)" } else { "(UID FLAGS)" };
        c.fetch(&[uid], items)?
    };
    let Some(current) = fetched.get(&uid) else {
        if archive {
            return archived(c, &value, None, action);
        }
        if timed {
            return locate(config, c, action);
        }
        if matches!(kind.as_str(), "categorize" | "uncategorize") {
            return Ok(json!({"remote":remote}));
        }
        return Err("The source UID changed or disappeared. Check the server copy.".into());
    };
    let existing_flags = current.flags.clone().unwrap_or_default();
    if kind == "move" {
        if !c.has("MOVE") || !c.has("UIDPLUS") {
            return Err("This server lacks MOVE or UIDPLUS. Move the message in webmail.".into());
        }
        let mut ack = match c.move_to(uid, &value)? {
            Some((v, new)) => json!({"remote":remote_key(&value, v, new)}),
            None if archive => archived(c, &value, current.gmail_id, action)?,
            None => return Err("Move was submitted without a destination UID. Check the destination folder.".into()),
        };
        if archive {
            if let Some(flags) = &current.flags {
                ack["flags"] = mime::flags(flags);
            }
        }
        return Ok(ack);
    }
    if matches!(kind.as_str(), "categorize" | "uncategorize") {
        if meta.readonly || !allows_arbitrary_keywords(&meta.permanent_flags) {
            // Server does not advertise PERMANENTFLAGS \*: keep category locally only.
            return Ok(json!({"remote":remote}));
        }
        let mut store_keyword = |add: bool, flag: &str| -> Result<bool> {
            // A vanished UID says nothing about the folder. Missing FLAGS on
            // a returned UID is inconclusive and must stay queued for retry.
            let result = c.store(uid, add, flag).and_then(|marks| match marks {
                Some(flags) => Ok(Some(flags)),
                None => match c.fetch(&[uid], "(FLAGS)")?.remove(&uid) {
                    None => Ok(None),
                    Some(f) => f.flags.map(Some).ok_or_else(|| "The server did not confirm FLAGS.".into()),
                },
            });
            let retained = match result {
                Ok(Some(flags)) => flags.iter().any(|f| f.eq_ignore_ascii_case(flag)) == add,
                Ok(None) => return Ok(false),
                Err(e) if e.downcast_ref::<Refused>().is_some_and(Refused::vanished) => return Ok(false),
                Err(e) if e.downcast_ref::<Refused>().is_some_and(Refused::keyword_denied) => false,
                Err(e) => return Err(e),
            };
            emit(&keyword_cursor(c, &folder, &meta, !retained))?;
            Ok(retained)
        };
        if kind == "uncategorize" {
            let expected = mime::category_flag_checked(&value);
            // Remove every matching stored keyword using the exact spelling the server holds.
            let stored_matches: Vec<String> = existing_flags
                .iter()
                .filter(|f| {
                    mime::decode_category_flag(f)
                        .is_some_and(|decoded| crate::categories::same_name(&decoded, &value))
                        || expected.as_deref().is_some_and(|m| f.eq_ignore_ascii_case(m))
                })
                .cloned()
                .collect();
            for exact in stored_matches {
                if !store_keyword(false, &exact)? {
                    break;
                }
            }
            return Ok(json!({"remote":remote}));
        }
        let Some(mark) = mime::category_flag_checked(&value) else {
            // Encoded keyword exceeds server-safe length limit: keep locally only.
            return Ok(json!({"remote":remote}));
        };
        if existing_flags.iter().any(|f| f.eq_ignore_ascii_case(&mark)) {
            return Ok(json!({"remote":remote}));
        }
        store_keyword(true, &mark)?;
        return Ok(json!({"remote":remote}));
    }
    let mark = match kind.as_str() {
        "mark read" | "mark unread" => "\\Seen",
        "flag" | "unflag" => "\\Flagged",
        _ => return Err("Unknown change.".into()),
    };
    let add = !matches!(kind.as_str(), "mark unread" | "unflag");
    let marks = match c.store(uid, add, mark)? {
        Some(m) => Some(m),
        None => c.fetch(&[uid], "(FLAGS)")?.remove(&uid).and_then(|f| f.flags),
    };
    // No answer at all confirms nothing, removals included.
    let Some(marks) = marks else {
        return Err("The server did not confirm the change. Check the server copy.".into());
    };
    let has = marks.iter().any(|f| f.eq_ignore_ascii_case(mark));
    if has != add {
        return Err("The server did not retain the requested flag.".into());
    }
    Ok(json!({"remote":remote}))
}
pub fn append_sent(config: &Value, data: &[u8]) -> Result<()> {
    let host = val(config, "/smtpHost").to_ascii_lowercase();
    if config["provider"] == "proton" || matches!(host.as_str(), "smtp.gmail.com" | "smtp.googlemail.com") {
        return Ok(());
    }
    append_copy(config, open(config)?, data)
}
pub(super) fn append_copy(config: &Value, mut c: Imap, data: &[u8]) -> Result<()> {
    let result = append_message(config, &mut c, data);
    c.logout();
    result
}
fn append_message(config: &Value, c: &mut Imap, data: &[u8]) -> Result<()> {
    let sent = match crate::timed::folder(config, "role", "sent") {
        Some(id) => id,
        None => folders(config, c)?
            .into_iter()
            .find(|f| f["role"] == "sent")
            .map(|f| val(&f, "/id"))
            .ok_or("No Sent folder found.")?,
    };
    c.command(&[
        Arg::Raw("APPEND"),
        Arg::Str(utf7_encode(&sent).as_bytes()),
        Arg::Raw(r"(\Seen)"),
        Arg::Str(data),
    ])?;
    Ok(())
}
pub fn create_folder(config: &Value, c: &mut Imap, name: &str) -> Result<()> {
    if config["provider"] == "proton" {
        c.create(&format!("Folders/{name}"))
    } else {
        c.create(name)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn parses_fetch_lines_with_literals_and_codes() {
        let line = b"1 FETCH (UID 7 FLAGS (\\Seen $Junk) INTERNALDATE \"10-Dec-2026 08:00:00 +0000\" BODY[] {5}\r\nhello)";
        let f = Imap::fetches(&[line.to_vec()]).unwrap();
        assert_eq!(f[&7].flags.as_deref().unwrap(), ["\\Seen", "$Junk"]);
        assert_eq!(f[&7].body.as_deref(), Some(&b"hello"[..]));
        assert_eq!(received(&f[&7]).to_rfc3339(), "2026-12-10T08:00:00+00:00");
        // A UID alone confirms no flags; "FLAGS ()" confirms there are none.
        let g = Imap::fetches(&[b"1 FETCH (UID 7)".to_vec(), b"2 FETCH (UID 8 FLAGS ())".to_vec()]).unwrap();
        assert_eq!(g[&7].flags, None);
        assert_eq!(g[&8].flags.as_deref(), Some(&[][..]));
        let items = Parser::new(br#"LIST (\HasNoChildren \Sent) "/" {4}
Sent"#).all().unwrap();
        assert_eq!(items[3], Item::Str(b"Sent".to_vec()));
        assert_eq!(code("[COPYUID 9 7 12] Done", "COPYUID").as_deref(), Some("9 7 12"));
        assert_eq!(code("OK [PERMANENTFLAGS (\\Seen \\*)] Ok", "PERMANENTFLAGS").as_deref(), Some("(\\Seen \\*)"));
    }
    #[test]
    fn uids_follow_imap_number_syntax() {
        assert_eq!(uid_number("7"), Some(7));
        for bad in ["", "0", "01", "+7", "-7", "7a", "4294967296"] {
            assert_eq!(uid_number(bad), None, "{bad}");
        }
    }
    #[test]
    fn hostile_lines_end_instead_of_looping_or_recursing() {
        let items = Parser::new(b"OK [ALERT] closing ) paren").all().unwrap();
        assert_eq!(items[3], Item::Atom(")".into()));
        assert!(Parser::new(&[b'('; 10_000]).all().is_err());
    }
    #[test]
    fn modified_utf7_mailbox_names() {
        for (plain, wire) in [("Entwürfe", "Entw&APw-rfe"), ("A&B", "A&-B"), ("日本語", "&ZeVnLIqe-"), ("INBOX", "INBOX")] {
            assert_eq!(utf7_encode(plain), wire);
            assert_eq!(utf7_decode(wire), plain);
        }
        assert_eq!(utf7_decode("broken&"), "broken&");
        // Matches Python's json.dumps([...], separators=(",", ":")).
        assert_eq!(remote_key("Entwürfe", 42, 7), r#"["Entw\u00fcrfe",42,7]"#);
    }
}
fn uid_ranges(ids: &[u32]) -> String {
    let mut parts = vec![];
    let mut i = 0;
    while i < ids.len() {
        let first = ids[i];
        while i + 1 < ids.len() && ids[i].checked_add(1) == Some(ids[i + 1]) {
            i += 1
        }
        parts.push(if ids[i] == first {
            first.to_string()
        } else {
            format!("{first}:{}", ids[i])
        });
        i += 1;
    }
    parts.join(",")
}
fn expand_uids(s: &str) -> Option<Vec<u32>> {
    let mut ids = vec![];
    for part in s.split(',') {
        let (a, b) = part.split_once(':').unwrap_or((part, part));
        let a = uid_number(a)?;
        let b = uid_number(b)?;
        if a > b || b - a >= 64 || ids.len() + (b - a) as usize >= 64 {
            return None;
        }
        for id in a..=b {
            if ids.contains(&id) {
                return None;
            }
            ids.push(id)
        }
    }
    Some(ids)
}
fn copy_map(code: &str, validity: u64, ids: &[u32]) -> Option<BTreeMap<u32, u32>> {
    let parts = code.split_whitespace().collect::<Vec<_>>();
    let [v, src, dst] = parts[..] else { return None };
    let src = expand_uids(src)?;
    let dst = expand_uids(dst)?;
    if v.parse::<u64>().ok()? != validity || src.len() != dst.len() || src.iter().any(|id| !ids.contains(id))
    {
        return None;
    }
    Some(src.into_iter().zip(dst).collect())
}
fn copy_maps(codes: &[String], validity: u64, ids: &[u32]) -> Option<BTreeMap<u32, u32>> {
    let mut map = BTreeMap::new();
    let mut destinations = HashSet::new();
    for code in codes {
        for (src, dst) in copy_map(code, validity, ids)? {
            if let Some(old) = map.insert(src, dst) {
                if old != dst {
                    return None;
                }
            } else if !destinations.insert(dst) {
                return None;
            }
        }
    }
    Some(map)
}
fn folder_rights(c: &Imap, m: &Mailbox) -> Value {
    let allows = |flag: &str| {
        !m.readonly
            && m.permanent_flags
                .iter()
                .any(|f| f.eq_ignore_ascii_case(flag))
    };
    json!({"validity":m.validity,"writable":!m.readonly,"read":allows(r"\Seen"),"move":!m.readonly&&c.has("MOVE")&&c.has("UIDPLUS"),"purge":allows(r"\Deleted")&&c.has("UIDPLUS")})
}
pub(super) fn folder_batch(config: &Value, c: &mut Imap, items: &[Value]) -> Result<Vec<Value>> {
    if items.is_empty() || items.len() > 64 {
        return Err("Review invalid UID set".into());
    }
    let a = &items[0]["action"];
    let source = val(a, "/source");
    let dest = val(a, "/value");
    let kind = val(a, "/type");
    let mut by_uid = BTreeMap::new();
    for item in items {
        let r: Value = serde_json::from_str(&val(item, "/remote"))?;
        let id = r[2]
            .as_u64()
            .and_then(|n| u32::try_from(n).ok())
            .filter(|n| *n > 0)
            .ok_or("Invalid UID")?;
        if r[0] != source
            || r[1] != a["validity"]
            || [
                "source",
                "value",
                "type",
                "validity",
                "destinationValidity",
                "role",
            ]
            .iter()
            .any(|k| item["action"][*k] != a[*k])
            || by_uid.insert(id, item).is_some()
        {
            return Err("Review message identity".into());
        }
    }
    if items.iter().any(|i| i["keepServer"] == true) {
        if !items.iter().all(|i| i["keepServer"] == true) {
            return Err("Review mixed discard request".into());
        }
        let missing = match c.select(&source, true) {
            Ok(meta) if meta.validity == 0 => return Err("Review missing UIDVALIDITY".into()),
            Ok(meta) => a["validity"] != meta.validity,
            Err(e)
                if e.is::<Refused>() && !c.list()?.iter().any(|(_, _, name)| name == &source) =>
            {
                true
            }
            Err(e) => return Err(e),
        };
        if missing {
            return Ok(items.iter().map(|i| json!({"sequence":i["sequence"],"discardMissing":true,"gone":true,"ok":true})).collect());
        }
        let ids: Vec<_> = by_uid.keys().copied().collect();
        let present = c.search(&[Arg::Raw(&format!("UID SEARCH UID {}", uid_ranges(&ids)))])?;
        let rows = c.fetch(&ids, "(UID FLAGS)")?;
        let mut results = vec![];
        for id in ids {
            let seq = &by_uid[&id]["sequence"];
            results.push(match rows.get(&id).and_then(|r|r.flags.as_ref()) {
                Some(flags) => json!({"sequence":seq,"refused":true,"folder":source,
                    "isRead":flags.iter().any(|f|f.eq_ignore_ascii_case(r"\Seen")),
                    "error":"Kept the server version"}),
                None if !present.contains(&id) => json!({"sequence":seq,"discardMissing":true,"gone":true,"ok":true}),
                _ => json!({"sequence":seq,"review":true,"error":"Cannot verify the server copy"}),
            });
        }
        return Ok(results);
    }
    c.caps.clear();
    c.capabilities()?;
    let list = folders(config, c)?;
    let f = list
        .iter()
        .find(|f| f["id"] == source && f["virtual"] != true && f["role"] != "label")
        .ok_or("Review folder identity")?;
    if f["role"] != a["role"] {
        return Err("Review changed folder role".into());
    }
    let mut dv = 0;
    if kind == "move" {
        let trash: Vec<_> = list
            .iter()
            .filter(|d| d["role"] == "trash" && d["verified"] == true && d["virtual"] != true)
            .collect();
        if trash.len() != 1 || trash[0]["id"] != dest || dest == source || !c.has("MOVE") || !c.has("UIDPLUS")
        {
            return Err("Review Trash or server capabilities".into());
        }
        let target = c.select(&dest, false)?;
        dv = target.validity;
        if target.readonly || a["destinationValidity"] != dv {
            return Err("Review Trash identity".into());
        }
    }
    let m = c.select(&source, false)?;
    let rights = folder_rights(c, &m);
    let permission = match kind.as_str() {
        "mark read" => "read",
        "move" => "move",
        "purge" if f["verified"] == true && matches!(val(f, "/role").as_str(), "junk" | "trash" | "spam") => {
            "purge"
        }
        _ => return Err("Review unsupported operation".into()),
    };
    if rights[permission] != true || m.validity == 0 || a["validity"] != m.validity {
        return Err("Review changed folder access or UIDVALIDITY".into());
    }
    let mut ids = by_uid.keys().copied().collect::<Vec<_>>();
    let mut out = vec![];
    if items.iter().any(|i| i["verify"] == true) {
        let present = c.search(&[Arg::Raw(&format!("UID SEARCH UID {}", uid_ranges(&ids)))])?;
        ids.retain(|id| {
            let item = by_uid[id];
            if present.contains(id) {
                if kind == "move" && item["verify"] == true {
                    out.push(json!({"sequence":item["sequence"],"review":true,
                        "error":"Prior move uncertain. Review the source and Trash."}));
                    return false;
                }
                return true;
            }
            out.push(if kind == "purge" && item["verify"] == true {
                json!({"sequence":item["sequence"],"ok":true,"gone":true,"evidence":"absent"})
            } else {
                json!({"sequence":item["sequence"],"review":true,"error":"Source UID missing. Review destination."})
            });
            false
        });
    }
    if ids.is_empty() {
        return Ok(out);
    }
    let set = uid_ranges(&ids);
    if kind == "move" {
        let encoded = utf7_encode(&dest);
        let r = c.command(&[Arg::Raw(&format!("UID MOVE {set}")), Arg::Str(encoded.as_bytes())])?;
        let codes = std::iter::once(r.text)
            .chain(r.untagged.iter().map(|l| String::from_utf8_lossy(l).into_owned()))
            .filter_map(|text| code(&text, "COPYUID"))
            .collect::<Vec<_>>();
        let map = copy_maps(&codes, dv, &ids);
        for id in ids {
            let seq = &by_uid[&id]["sequence"];
            out.push(match map.as_ref().and_then(|m| m.get(&id)) {
                Some(new) => json!({"sequence":seq,"ok":true,"remote":remote_key(&dest,dv,*new as u64)}),
                None => json!({"sequence":seq,"review":true,"error":"Move mapping uncertain. Review Trash."}),
            });
        }
        return Ok(out);
    }
    let purge = kind == "purge";
    let flag = if purge { r"\Deleted" } else { r"\Seen" };
    if let Err(e) = c.command(&[Arg::Raw(&format!("UID STORE {set} +FLAGS.SILENT ({flag})"))]) {
        if !e.is::<Refused>() { return Err(e); }
        let rows = c.fetch(&ids, "(UID FLAGS)")?;
        for id in ids {
            let item = by_uid[&id];
            let seq = &item["sequence"];
            let flags = rows.get(&id).and_then(|row|row.flags.as_ref());
            out.push(match flags {
                Some(f) if !f.iter().any(|v|v.eq_ignore_ascii_case(flag)) =>
                    json!({"sequence":seq,"refused":true,"folder":source,
                        "isRead":f.iter().any(|v|v.eq_ignore_ascii_case(r"\Seen")),"error":"Server refused the flag change"}),
                Some(_) if !purge => json!({"sequence":seq,"ok":true,"remote":item["remote"]}),
                _ => json!({"sequence":seq,"review":true,"error":"Check whether messages are still marked for deletion"})
            });
        }
        return Ok(out);
    }
    let checked = (|| -> Result<Vec<u32>> {
        let rows = Imap::fetches(
            &c.command(&[Arg::Raw(&format!("UID FETCH {set} (UID FLAGS)"))])?
                .untagged,
        )?;
        let mut verified: Vec<_> = ids
            .iter()
            .copied()
            .filter(|id| {
                rows.get(id)
                    .and_then(|r| r.flags.as_ref())
                    .is_some_and(|flags| flags.iter().any(|f| f.eq_ignore_ascii_case(flag)))
            })
            .collect();
        if purge && !verified.is_empty() {
            let exact = uid_ranges(&verified);
            c.command(&[Arg::Raw(&format!("UID EXPUNGE {exact}"))])?;
            let remaining = c.search(&[Arg::Raw(&format!("UID SEARCH UID {exact}"))])?;
            verified.retain(|id| !remaining.contains(id));
        }
        Ok(verified)
    })();
    let checked = match checked {
        Ok(ids) => ids,
        Err(e) if e.is::<Refused>() => vec![],
        Err(e) => return Err(e),
    };
    for id in ids {
        let item = by_uid[&id];
        out.push(if checked.contains(&id) {
            json!({"sequence":item["sequence"],"ok":true,"remote":item["remote"],"gone":purge})
        } else {
            json!({"sequence":item["sequence"],"review":purge,
                "error":if purge {"Messages may still be marked for deletion"} else {"Server did not confirm Seen"}})
        });
    }
    Ok(out)
}
#[test]
fn folder_sparse_uid_sets_and_copy_cardinality() {
    let codes = ["8 3 9".into(), "8 5 11".into()];
    assert_eq!(
        copy_maps(&codes, 8, &[3, 4, 5]).unwrap(),
        BTreeMap::from([(3, 9), (5, 11)])
    );
    for conflict in ["8 3 11", "8 5 9", "9 5 11"] {
        assert!(copy_maps(&[codes[0].clone(), conflict.into()], 8, &[3, 4, 5]).is_none());
    }
    assert_eq!(uid_ranges(&[3, 4, 5, 9, 14, 15]), "3:5,9,14:15");
    assert_eq!(
        copy_map("8 3:4,9 6:7,11", 8, &[3, 4, 5, 9]).unwrap()[&9],
        11
    );
    for code in [
        "8 3:5 7",
        "8 3 1:*",
        "9 3 1",
        "8 2 5",
        "8 3:4 1,1",
        "8 1:4294967295 1",
    ] {
        assert!(copy_map(code, 8, &[3, 4, 5]).is_none());
    }
}
