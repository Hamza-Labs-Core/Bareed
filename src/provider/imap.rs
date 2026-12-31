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

pub(super) mod online;

/// Largest single server response Bareed accepts (a whole message included).
const MAX_RESPONSE: usize = 256 * 1024 * 1024;
/// The most one command's answer may hold, unless it asks for whole messages.
const MAX_ANSWER: usize = 64 * 1024 * 1024;
/// The longest line of an answer that carries no part of a message: a folder
/// name, a search window, the server's abilities.
const MAX_SHORT: usize = 1024 * 1024;
/// What holding one line costs besides its bytes.
const LINE_COST: usize = 64;
/// What is downloaded of a message past [`mime::MAX_MESSAGE_BYTES`]: its
/// headers, and its text where that comes first.
const LARGE_BODY: &str = "BODY.PEEK[]<0.262144>";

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
                let raw = std::str::from_utf8(&self.b[self.i + 1..close])?;
                let digits = raw.strip_suffix('+').unwrap_or(raw);
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return Err("Bad literal".into());
                }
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

/// Whether an IMAP UID set (comma-separated UIDs or `a:b` ranges) contains `uid`.
/// Returns `None` if the set is empty or contains syntax we cannot parse cleanly.
fn uid_set_contains(set: &str, uid: u32) -> Option<bool> {
    if set.is_empty() {
        return None;
    }
    let mut matched = false;
    for part in set.split(',') {
        if let Some((a, b)) = part.split_once(':') {
            let lo = uid_number(a)?;
            let hi = uid_number(b)?;
            let (min, max) = if lo <= hi { (lo, hi) } else { (hi, lo) };
            if (min..=max).contains(&uid) {
                matched = true;
            }
        } else if uid_number(part)? == uid {
            matched = true;
        }
    }
    Some(matched)
}

/// A tagged NO or BAD answer, preserving any untagged responses received
/// before the tagged status line (e.g., RFC 6851 §3.3 partial MOVE evidence).
#[derive(Debug)]
pub struct No {
    /// BAD: the server couldn't take the command at all.
    pub bad: bool,
    /// The response code's name, upper case, such as "TRYCREATE"; empty
    /// without one.
    pub code: String,
    pub text: String,
    /// Untagged responses collected before the tagged NO/BAD arrived.
    pub untagged: Vec<Vec<u8>>,
}
impl std::fmt::Display for No {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}
impl std::error::Error for No {}
impl No {
    fn parse(status: &str, detail: &str, untagged: Vec<Vec<u8>>) -> Self {
        let text = detail.trim().to_owned();
        let code = text
            .strip_prefix('[')
            .and_then(|t| t.split([']', ' ']).next())
            .unwrap_or("")
            .to_ascii_uppercase();
        No {
            bad: status.eq_ignore_ascii_case("BAD"),
            code,
            text,
            untagged,
        }
    }
    /// Whether retrying can't help (RFC 5530): BAD, or NO naming a mailbox
    /// that doesn't exist, missing permission, or an operation the server
    /// can't do. [INUSE], [LIMIT], [OVERQUOTA], [UNAVAILABLE], [SERVERBUG]
    /// and a plain NO can pass.
    pub fn is_final(&self) -> bool {
        self.bad || matches!(self.code.as_str(), "NONEXISTENT" | "NOPERM" | "CANNOT")
    }
    /// Whether the tagged answer or preceding untagged lines carry execution
    /// evidence for `UID MOVE <uid>` (RFC 6851 §3.3): COPYUID, EXPUNGE, or
    /// VANISHED referencing `uid` (or unparseable VANISHED, conservatively).
    pub fn has_move_evidence(&self, uid: u32) -> bool {
        if code(&self.text, "COPYUID").is_some() {
            return true;
        }
        self.untagged.iter().any(|line| {
            let text = String::from_utf8_lossy(line);
            if code(&text, "COPYUID").is_some() {
                return true;
            }
            let mut parts = text.split_whitespace();
            let Some(first) = parts.next() else {
                return false;
            };
            let Some(second) = parts.next() else {
                return false;
            };
            if second.eq_ignore_ascii_case("EXPUNGE") && uid_number(first).is_some() {
                return true;
            }
            if first.eq_ignore_ascii_case("VANISHED") {
                let set = if second.starts_with('(') {
                    let rest = text.trim_start();
                    let after_kw = rest[first.len()..].trim_start();
                    match after_kw.find(')') {
                        Some(end) => after_kw[end + 1..].split_whitespace().next(),
                        None => return true,
                    }
                } else {
                    Some(second)
                };
                return set.is_none_or(|s| uid_set_contains(s, uid).unwrap_or(true));
            }
            false
        })
    }
    /// Whether this tagged answer definitively proves `UID MOVE <uid>` did not
    /// execute: no execution evidence (COPYUID/EXPUNGE/VANISHED) and only a
    /// status or response code whose RFC definition means the command was not
    /// carried out:
    /// - `BAD` (RFC 3501 §7.1.3, RFC 9051 §7.1.3): protocol-level syntax or
    ///   argument error; the server rejected the command without executing it.
    /// - `TRYCREATE` (RFC 3501 §7.1, RFC 9051 §7.1, RFC 6851 §3.3): the
    ///   destination mailbox does not exist, so COPY/MOVE could not execute.
    /// - `NONEXISTENT` (RFC 5530 §3, RFC 9051 §7.1): the operation failed
    ///   because a referenced mailbox or object does not exist.
    /// - `NOPERM` (RFC 5530 §3, RFC 9051 §7.1): access control does not permit
    ///   this user to carry out the operation.
    /// - `CANNOT` (RFC 5530 §3, RFC 9051 §7.1): the operation violates a server
    ///   invariant and can never succeed.
    ///
    /// Ambiguous or non-refusal codes are intentionally excluded so the
    /// `attempted` checkpoint survives for lost-ack recovery:
    /// - `CLIENTBUG` and `OVERQUOTA` are explicitly allowed with `OK` in
    ///   RFC 5530 §3, so they do not prove non-execution.
    /// - `READ-ONLY` (RFC 3501 §7.1, RFC 9051 §7.1) reports that access is or
    ///   became read-only while selected, which can happen mid-MOVE.
    /// - `TOOBIG` (RFC 4469 §4.2, RFC 9051 §7.1) is defined for APPEND size
    ///   limits, not MOVE.
    /// - Plain `NO`, `SERVERBUG`, `UNAVAILABLE`, `INUSE`, `LIMIT`, etc. remain
    ///   ambiguous.
    pub fn move_definitely_not_executed(&self, uid: u32) -> bool {
        if self.has_move_evidence(uid) {
            return false;
        }
        self.bad
            || matches!(
                self.code.as_str(),
                "TRYCREATE" | "NONEXISTENT" | "NOPERM" | "CANNOT"
            )
    }
    fn permission_denied(&self) -> bool {
        matches!(self.code.as_str(), "NOPERM" | "READ-ONLY")
    }
    fn vanished(&self) -> bool {
        matches!(self.code.as_str(), "EXPUNGEISSUED" | "NONEXISTENT")
    }
    fn keyword_denied(&self) -> bool {
        self.bad
            || self.permission_denied()
            || matches!(self.code.as_str(), "CANNOT" | "LIMIT" | "CLIENTBUG")
    }
}
/// The tagged NO or BAD behind error `e`, if that's what it is.
pub fn no_of<'a>(e: &'a (dyn std::error::Error + 'static)) -> Option<&'a No> {
    e.downcast_ref::<No>()
}
fn has_code(e: &(dyn std::error::Error + 'static), code: &str) -> bool {
    no_of(e).is_some_and(|n| !n.bad && n.code == code)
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
    body_offset: Option<u64>,
    gmail_id: Option<u64>,
    size: Option<u64>,
    /// None when the response carried no FLAGS item at all, which is not
    /// the same answer as an explicit empty "FLAGS ()".
    pub flags: Option<Vec<String>>,
    pub gmail_labels: Option<Vec<String>>,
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

/// The server sent an incomplete or malformed SEARCH response.
#[derive(Debug)]
struct SearchOdd(String);
impl std::fmt::Display for SearchOdd {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for SearchOdd {}

pub struct Imap {
    conn: BufReader<net::Stream>,
    tag: u32,
    pub caps: HashSet<String>,
    /// True after a mid-command I/O or literal protocol desync; further commands
    /// on this connection fail immediately instead of reading shifted replies.
    poisoned: bool,
    /// The longest response line for any command on this connection.
    response_limit: usize,
    /// The longest response line for the command under way.
    line_limit: usize,
    /// What the answer to the command under way may still hold.
    room: usize,
}
impl Imap {
    /// The longest line, and the most in all, a command's answer may hold.
    fn limits(args: &[Arg]) -> (usize, usize) {
        let command = match args.first() {
            Some(Arg::Raw(command)) => command.to_ascii_uppercase(),
            _ => String::new(),
        };
        if command.contains("BODY.PEEK[]") && !command.contains("BODY.PEEK[]<") {
            (MAX_RESPONSE, MAX_RESPONSE)
        } else if command.starts_with("UID FETCH ") {
            (MAX_ANSWER, MAX_ANSWER)
        } else {
            (MAX_SHORT, MAX_ANSWER)
        }
    }
    /// Keeps one untagged line of an answer, up to the answer's limit.
    fn keep(&mut self, untagged: &mut Vec<Vec<u8>>, line: &[u8]) -> Result<()> {
        let Some(room) = self.room.checked_sub(line.len() + LINE_COST) else {
            self.poisoned = true;
            return Err("The mail server sent a response that is too large.".into());
        };
        self.room = room;
        untagged.push(line.to_vec());
        Ok(())
    }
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
            _ => return Err(crate::i18n::tr("Choose TLS or STARTTLS for the incoming server.").into()),
        };
        let mut imap = Self {
            conn: BufReader::new(stream),
            tag: 0,
            caps: HashSet::new(),
            poisoned: false, response_limit: MAX_RESPONSE, line_limit: MAX_SHORT, room: MAX_ANSWER,
        };
        let greeting = imap.read_line()?;
        if !(greeting.starts_with(b"* OK") || greeting.starts_with(b"* PREAUTH")) {
            return Err(crate::i18n::tr("The incoming mail server refused the connection.").into());
        }
        if security == "STARTTLS" {
            imap.command(&[Arg::Raw("STARTTLS")])?;
            let Imap { conn, tag, .. } = imap;
            if !conn.buffer().is_empty() {
                return Err(crate::i18n::tr("The incoming mail server sent data before encryption started.").into());
            }
            let tcp = conn.into_inner().into_plain()?;
            imap = Self {
                conn: BufReader::new(net::Stream::tls(tcp, host, tls)?),
                tag,
                caps: HashSet::new(),
                poisoned: false, response_limit: MAX_RESPONSE, line_limit: MAX_SHORT, room: MAX_ANSWER,
            };
        }
        imap.capabilities()?;
        Ok(imap)
    }
    /// Use a dedicated read-only connection. The desktop closes the transport
    /// on cancellation or renewal, and runs ordinary sync for every wakeup.
    pub(super) fn watch_inbox(&mut self, mut wake: impl FnMut(bool) -> Result<()>) -> Result<()> {
        if !self.has("IDLE") {
            return wake(false);
        }
        let mut exists = self.select("INBOX", true)?.exists;
        self.tag += 1;
        write!(self.conn.get_mut(), "b{} IDLE\r\n", self.tag)?;
        self.conn.get_mut().flush()?;
        let mut ready = false;
        loop {
            let line = self.read_line()?;
            if !ready && line.starts_with(b"+") {
                ready = true;
                self.conn
                    .get_mut()
                    .set_timeout(std::time::Duration::from_secs(25 * 60))?;
                // Catch arrivals between the previous connection and EXAMINE.
                wake(true)?;
                continue;
            }
            let Some(rest) = line.strip_prefix(b"* ") else {
                return Err("IMAP IDLE ended".into());
            };
            let mut words = rest
                .split(u8::is_ascii_whitespace)
                .filter(|w| !w.is_empty());
            let first = words.next().unwrap_or_default();
            if first.eq_ignore_ascii_case(b"BYE") {
                return Err("IMAP IDLE disconnected".into());
            }
            let kind = words.next().unwrap_or_default();
            let changed = if kind.eq_ignore_ascii_case(b"EXISTS") {
                let count = std::str::from_utf8(first)?.parse::<u32>()?;
                exists.replace(count) != Some(count)
            } else if kind.eq_ignore_ascii_case(b"EXPUNGE") {
                exists = exists.and_then(|n| n.checked_sub(1));
                true
            } else {
                kind.eq_ignore_ascii_case(b"FETCH")
            };
            if ready && changed {
                wake(true)?;
            }
        }
    }

    pub fn login(&mut self, user: &str, password: &str) -> Result<()> {
        if !self.conn.get_ref().is_tls() {
            return Err(crate::i18n::tr("Refusing to send a password without encryption.").into());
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
    /// Whether this connection lost protocol synchronization or I/O framing
    /// and must not be reused for further commands.
    pub fn is_poisoned(&self) -> bool {
        self.poisoned
    }
    /// Whether an initial physical IMAP response line may contain server-to-client
    /// literals. Per RFC 3501, `+` continuations, tagged status lines, and
    /// untagged `* OK`/`NO`/`BAD`/`BYE`/`PREAUTH` carry free-form `resp-text`
    /// and never literals; treating trailing `{123}` in their text as a literal
    /// would hang or desync the stream.
    fn can_have_literal(trimmed: &[u8]) -> bool {
        let Some(rest) = trimmed.strip_prefix(b"* ") else {
            return false;
        };
        let word = rest.split(|&b| b == b' ').next().unwrap_or(b"");
        !word.eq_ignore_ascii_case(b"OK")
            && !word.eq_ignore_ascii_case(b"NO")
            && !word.eq_ignore_ascii_case(b"BAD")
            && !word.eq_ignore_ascii_case(b"BYE")
            && !word.eq_ignore_ascii_case(b"PREAUTH")
    }
    /// Parses a trailing `{123}` or `{123+}` literal header from a physical line
    /// segment, requiring an IMAP token delimiter (`SP` or `(`) before `{` and
    /// strictly ASCII digits with at most one trailing `+`.
    fn trailing_literal(trimmed: &[u8]) -> Option<usize> {
        let before_close = trimmed.strip_suffix(b"}")?;
        let open = before_close.iter().rposition(|&c| c == b'{')?;
        if open > 0 && !matches!(before_close[open - 1], b' ' | b'(') {
            return None;
        }
        let digits = &before_close[open + 1..];
        let digits = digits.strip_suffix(b"+").unwrap_or(digits);
        if digits.is_empty() || !digits.iter().all(|b| b.is_ascii_digit()) {
            return None;
        }
        std::str::from_utf8(digits).ok()?.parse::<usize>().ok()
    }
    /// One logical response line, CRLF removed, with literals kept inline.
    fn read_line(&mut self) -> Result<Vec<u8>> {
        let mut line = vec![];
        let mut allow_literals = false;
        loop {
            let before = line.len();
            let n = (&mut self.conn)
                .take((self.line_limit - line.len()) as u64 + 1)
                .read_until(b'\n', &mut line)?;
            if n == 0 {
                return Err("The mail server closed the connection.".into());
            }
            if line.len() > self.line_limit {
                return Err("The mail server sent a response that is too large.".into());
            }
            let physical = &line[before..];
            let trimmed = physical.strip_suffix(b"\r\n").or(physical.strip_suffix(b"\n"));
            let Some(trimmed) = trimmed else {
                return Err("The mail server closed the connection.".into());
            };
            if before == 0 {
                allow_literals = Self::can_have_literal(trimmed);
            }
            let literal = allow_literals.then(|| Self::trailing_literal(trimmed)).flatten();
            match literal {
                Some(size) => {
                    if size > self.line_limit - line.len() {
                        return Err("The mail server sent a message that is too large.".into());
                    }
                    // Memory grows with what arrives, not with what is announced.
                    if (&mut self.conn).take(size as u64).read_to_end(&mut line)? < size {
                        return Err("The mail server closed the connection.".into());
                    }
                }
                None => {
                    let cut = line.len() - (physical.len() - trimmed.len());
                    line.truncate(cut);
                    return Ok(line);
                }
            }
        }
    }
    fn write_str(&mut self, tag: &str, out: &mut Vec<u8>, untagged: &mut Vec<Vec<u8>>, s: &[u8]) -> Result<()> {
        let plain = s.iter().all(|&c| (0x20..0x7f).contains(&c));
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
        if let Err(e) = self.conn.get_mut().write_all(out).and_then(|()| self.conn.get_mut().flush()) {
            self.poisoned = true;
            return Err(e.into());
        }
        out.clear();
        let tagged = format!("{tag} ");
        loop {
            let reply = match self.read_line() {
                Ok(l) => l,
                Err(e) => {
                    self.poisoned = true;
                    return Err(e);
                }
            };
            // RFC 3501 allows untagged responses before "+" continuation.
            if let Some(rest) = reply.strip_prefix(b"* ") {
                self.keep(untagged, rest)?;
                continue;
            }
            if reply == b"+" || reply.starts_with(b"+ ") {
                out.extend_from_slice(s);
                return Ok(());
            }
            // Only tagged NO/BAD cleanly reject a synchronizing literal without desync.
            if let Some(rest) = reply.strip_prefix(tagged.as_bytes()) {
                let text = String::from_utf8_lossy(rest).into_owned();
                let (status, detail) = text.split_once(' ').unwrap_or((&text, ""));
                if status.eq_ignore_ascii_case("NO") || status.eq_ignore_ascii_case("BAD") {
                    return Err(Box::new(No::parse(status, detail, std::mem::take(untagged))));
                }
            }
            self.poisoned = true;
            return Err(format!("The mail server refused: {}", String::from_utf8_lossy(&reply)).into());
        }
    }
    pub fn command(&mut self, args: &[Arg]) -> Result<Response> {
        if self.poisoned {
            return Err("The mail server connection lost synchronization.".into());
        }
        self.tag += 1;
        let (line, all) = Self::limits(args);
        self.line_limit = line.min(self.response_limit);
        self.room = all;
        let tag = format!("b{}", self.tag);
        let mut out = tag.clone().into_bytes();
        let mut untagged = vec![];
        for a in args {
            out.push(b' ');
            match a {
                Arg::Raw(r) => out.extend_from_slice(r.as_bytes()),
                Arg::Str(s) => self.write_str(&tag, &mut out, &mut untagged, s)?,
            }
        }
        out.extend_from_slice(b"\r\n");
        if let Err(e) = self.conn.get_mut().write_all(&out).and_then(|()| self.conn.get_mut().flush()) {
            self.poisoned = true;
            return Err(e.into());
        }
        let tagged = format!("{tag} ");
        let mut answered = false;
        loop {
            let line = match self.read_line() {
                Ok(l) => l,
                Err(e) => {
                    self.poisoned = true;
                    return Err(e);
                }
            };
            if let Some(rest) = line.strip_prefix(b"* ") {
                self.keep(&mut untagged, rest)?;
            } else if line.starts_with(b"+") && matches!(args.first(), Some(Arg::Raw("AUTHENTICATE"))) {
                // Gmail sends a SASL error challenge before the tagged NO.
                if answered {
                    let _ = self.conn.get_mut().write_all(b"*\r\n").and_then(|()| self.conn.get_mut().flush());
                    self.poisoned = true;
                    return Err("Unexpected second IMAP authentication challenge.".into());
                }
                answered = true;
                if let Err(e) = self.conn.get_mut().write_all(b"\r\n").and_then(|()| self.conn.get_mut().flush()) {
                    self.poisoned = true;
                    return Err(e.into());
                }
                continue;
            } else if let Some(rest) = line.strip_prefix(tagged.as_bytes()) {
                let text = String::from_utf8_lossy(rest).into_owned();
                let (status, detail) = text.split_once(' ').unwrap_or((&text, ""));
                if status.eq_ignore_ascii_case("OK") {
                    return Ok(Response {
                        untagged,
                        text: detail.to_owned(),
                    });
                }
                if status.eq_ignore_ascii_case("NO") || status.eq_ignore_ascii_case("BAD") {
                    return Err(Box::new(No::parse(status, detail, untagged)));
                }
                self.poisoned = true;
                return Err(format!("The mail server sent an unexpected response: {}", String::from_utf8_lossy(&line)).into());
            } else {
                self.poisoned = true;
                return Err(format!("The mail server sent an unexpected response: {}", String::from_utf8_lossy(&line)).into());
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
    /// LIST for a lookup that must see every folder: the folders, and how
    /// many LIST lines could not be read (unparsable, a flag list that
    /// isn't one, no name), which [`Self::list`] passes over.
    pub fn list_checked(&mut self) -> Result<(Vec<(Vec<String>, String, String)>, usize)> {
        let r = self.command(&[Arg::Raw("LIST"), Arg::Raw("\"\""), Arg::Raw("\"*\"")])?;
        let (mut out, mut malformed) = (vec![], 0);
        for line in r.untagged {
            if line.len() < 4 || !line[..4].eq_ignore_ascii_case(b"LIST") {
                continue;
            }
            let Ok(items) = Parser::new(&line).all() else {
                malformed += 1;
                continue;
            };
            let entry = match items.as_slice() {
                [_, Item::List(flags), delim @ (Item::Nil | Item::Str(_) | Item::Atom(_)), name @ (Item::Str(_) | Item::Atom(_)), ..]
                    if items[0].text().eq_ignore_ascii_case("LIST") && !name.text().is_empty() =>
                {
                    let delim = if *delim == Item::Nil { String::new() } else { delim.text() };
                    Some((flags.iter().map(Item::text).collect(), delim, utf7_decode(&name.text())))
                }
                _ => None,
            };
            match entry {
                Some(e) => out.push(e),
                None => malformed += 1,
            }
        }
        Ok((out, malformed))
    }
    /// The first personal namespace (RFC 2342): its prefix, such as "" or
    /// "INBOX.", and its hierarchy delimiter. ("", "") when the server has
    /// no NAMESPACE.
    pub fn namespace(&mut self) -> Result<(String, String)> {
        if !self.has("NAMESPACE") {
            return Ok(Default::default());
        }
        let r = self.command(&[Arg::Raw("NAMESPACE")])?;
        for line in r.untagged {
            let items = Parser::new(&line).all()?;
            if !items.first().is_some_and(|i| i.text().eq_ignore_ascii_case("NAMESPACE")) {
                continue;
            }
            if let Some(Item::List(personal)) = items.get(1) {
                if let Some(Item::List(first)) = personal.first() {
                    let prefix = first.first().map(Item::text).unwrap_or_default();
                    let delim = first.get(1).map(Item::text).unwrap_or_default();
                    return Ok((utf7_decode(&prefix), delim));
                }
            }
        }
        Ok(Default::default())
    }
    pub fn select(&mut self, name: &str, readonly: bool) -> Result<Mailbox> {
        let encoded = utf7_encode(name);
        let args = [Arg::Raw(if readonly { "EXAMINE" } else { "SELECT" }),
            Arg::Str(encoded.as_bytes()), Arg::Raw("(CONDSTORE)")];
        let r = if self.has("CONDSTORE") {
            match self.command(&args) {
                Err(e) if e.is::<No>() => self.command(&args[..2])?,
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
            Err(e) if no_of(e.as_ref()).is_some_and(No::permission_denied) => self.select(name, true),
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
    /// The UIDs a UID SEARCH command finds in the selected mailbox.
    pub fn search(&mut self, command: &[Arg]) -> Result<Vec<u32>> {
        let r = self.command(command)?;
        // RFC 3501 sends "* SEARCH" even for an empty mailbox. Without it, or
        // with a UID that doesn't parse, the answer is incomplete, and sync
        // would otherwise take it as "everything was deleted".
        let mut ids = vec![];
        let mut answered = false;
        for line in r.untagged {
            let items = Parser::new(&line)
                .all()
                .map_err(|_| Box::new(SearchOdd("The mail server sent an unreadable search result.".into())) as Box<dyn std::error::Error>)?;
            if matches!(items.first(), Some(Item::Atom(a)) if a.eq_ignore_ascii_case("SEARCH")) {
                answered = true;
                for item in &items[1..] {
                    let uid = match item {
                        Item::Atom(a) => uid_number(a),
                        _ => None,
                    }
                    .ok_or_else(|| Box::new(SearchOdd("The mail server sent an unreadable search result.".into())) as Box<dyn std::error::Error>)?;
                    ids.push(uid);
                }
            }
        }
        if !answered {
            return Err(Box::new(SearchOdd("The mail server didn't list the folder's messages.".into())));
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
                    "X-GM-LABELS" => {
                        if let Item::List(l) = value {
                            f.gmail_labels = Some(l.iter().map(Item::text).collect());
                        }
                    }
                    "INTERNALDATE" => f.internal_date = Some(value.text()),
                    k if k.starts_with("BODY[]<") && k.ends_with('>') => {
                        f.body_offset = k[7..k.len()-1].parse().ok();
                        f.body = match value {
                            Item::Str(s) => Some(s.clone()),
                            // Some servers answer the final probe with NIL.
                            Item::Nil if f.body_offset.is_some_and(|n| n > 0) => Some(Vec::new()),
                            _ => None,
                        };
                    }
                    k if matches!(k, "BODY[]" | "RFC822" | "BODY[HEADER]")
                        || (k.starts_with("BODY[HEADER.FIELDS") && k.ends_with(']')) =>
                    {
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
                if f.gmail_labels.is_some() {
                    entry.gmail_labels = f.gmail_labels;
                }
                entry.size = f.size.or(entry.size);
                if f.body.is_some() { entry.body_offset = f.body_offset; }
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
        self.place("UID MOVE", uid, target)
    }
    /// Copies one message; returns (destination UIDVALIDITY, new UID) from
    /// COPYUID, where the server sends it.
    pub fn copy_to(&mut self, uid: u32, target: &str) -> Result<Option<(u64, u64)>> {
        self.place("UID COPY", uid, target)
    }
    fn place(&mut self, verb: &str, uid: u32, target: &str) -> Result<Option<(u64, u64)>> {
        let encoded = utf7_encode(target);
        let r = self.command(&[Arg::Raw(&format!("{verb} {uid}")), Arg::Str(encoded.as_bytes())])?;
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
    /// Creates a mailbox; returns `true` when the server confirmed a brand-new
    /// mailbox was created, or `false` when it already existed (RFC 5530 [ALREADYEXISTS]).
    pub fn create_checked(&mut self, name: &str) -> Result<bool> {
        let encoded = utf7_encode(name);
        match self.command(&[Arg::Raw("CREATE"), Arg::Str(encoded.as_bytes())]) {
            Ok(_) => Ok(true),
            Err(e) if has_code(e.as_ref(), "ALREADYEXISTS") => Ok(false),
            Err(e) => Err(e),
        }
    }
    /// Creates a mailbox; one that exists already (RFC 5530 [ALREADYEXISTS])
    /// is no failure.
    pub fn create(&mut self, name: &str) -> Result<()> {
        self.create_checked(name).map(drop)
    }
    pub fn logout(mut self) {
        let _ = self.command(&[Arg::Raw("LOGOUT")]);
    }
    /// RENAME: the mailbox and every mailbox under it take the new name.
    pub fn rename(&mut self, from: &str, to: &str) -> Result<()> {
        let (from, to) = (utf7_encode(from), utf7_encode(to));
        self.command(&[Arg::Raw("RENAME"), Arg::Str(from.as_bytes()), Arg::Str(to.as_bytes())]).map(drop)
    }
    /// DELETE: the mailbox and the mail in it, for good.
    pub fn delete(&mut self, name: &str) -> Result<()> {
        let encoded = utf7_encode(name);
        self.command(&[Arg::Raw("DELETE"), Arg::Str(encoded.as_bytes())]).map(drop)
    }
    /// Copies every message of the selected mailbox to `target`.
    pub fn copy_all(&mut self, target: &str) -> Result<()> {
        let encoded = utf7_encode(target);
        self.command(&[Arg::Raw("UID COPY 1:*"), Arg::Str(encoded.as_bytes())]).map(drop)
    }
}

// ---- Account operations -------------------------------------------------------

pub(super) fn port(config: &Value, key: &str) -> Result<u16> {
    let v = &config[key];
    let n = v
        .as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|n| (1..65536).contains(n))
        .ok_or("Check the incoming and outgoing TLS settings and ports.")?;
    Ok(n as u16)
}
/// Proton Mail Bridge is only ever reached on this computer.
pub(super) fn on_this_computer(config: &Value) -> Result<()> {
    for k in ["imapHost", "smtpHost"] {
        if !matches!(val(config, &format!("/{k}")).as_str(), "localhost" | "127.0.0.1" | "::1") {
            return Err(crate::i18n::tr("Proton Mail Bridge must be on this computer.").into());
        }
    }
    Ok(())
}
/// TLS for this account: the pinned Bridge certificate for Proton, public roots otherwise.
pub fn tls(config: &Value) -> Result<std::sync::Arc<rustls::ClientConfig>> {
    if config["provider"] == "proton" || (cfg!(test) && config["testPinnedTls"] == true) {
        on_this_computer(config)?;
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
            if has_code(e.as_ref(), "AUTHENTICATIONFAILED") {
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
pub(super) fn select_source(c: &mut Imap, remote: &str) -> Result<u32> {
    let (folder, validity, uid): (String, u64, u32) = serde_json::from_str(remote)?;
    if uid == 0 || c.select(&folder, true)?.validity != validity {
        return Err(crate::i18n::tr("The message has moved. Sync and open it again.").into());
    }
    Ok(uid)
}

pub(super) fn source(c: &mut Imap, io: &mut super::Io, remote: &str, export: bool) -> Result<()> {
    let uid = select_source(c, remote)?;
    // This connection is dedicated to source retrieval. Bound literals even
    // if a server ignores partial fetches or reports an incorrect size.
    c.response_limit = (1 << 20) + 8192;
    let size = c.fetch(&[uid], "(UID RFC822.SIZE)")?.get(&uid)
        .and_then(|f| f.size).ok_or(crate::i18n::tr("Message size is unavailable."))?;
    if !export && size > super::SOURCE_LIMIT as u64 {
        return io.emit(&json!({"tooLarge":true}));
    }
    const PART: u64 = 1024 * 1024;
    // RFC822.SIZE is only an estimate on some servers. A short literal,
    // including a zero-length one at an exact part boundary, establishes EOF.
    let mut offset = 0u64;
    loop {
        let query = format!("(UID BODY.PEEK[]<{offset}.{PART}>)");
        let part = c.fetch(&[uid], &query)?.remove(&uid)
            .ok_or(crate::i18n::tr("Message source is unavailable."))?;
        let bytes = part.body.ok_or(crate::i18n::tr("Missing source data."))?;
        let n = bytes.len() as u64;
        if n > PART || part.body_offset != Some(offset) {
            return Err(crate::i18n::tr("Incomplete message source.").into());
        }
        offset += n;
        if !export && offset > super::SOURCE_LIMIT as u64 {
            return io.emit(&json!({"tooLarge":true}));
        }
        super::source_chunk(io, &bytes)?;
        if n < PART { break; }
    }
    io.emit(&json!({"done":offset}))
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
    let listed = c.list()?;
    build_folders(config, c, listed)
}

/// Like [`folders`], but uses [`Imap::list_checked`] and fails closed if any
/// `LIST` line is malformed so post-mutation refreshes never prune unrelated
/// cached folders from an incomplete server response.
pub fn folders_checked(config: &Value, c: &mut Imap) -> Result<Vec<Value>> {
    let listed = checked_list(c)?;
    build_folders(config, c, listed)
}

fn storage_quota(line: &[u8]) -> Option<u64> {
    let text = std::str::from_utf8(line).ok()?;
    if !text.split_whitespace().next()?.eq_ignore_ascii_case("QUOTA") { return None; }
    let fields = text.rsplit_once('(')?.1.trim_end_matches(')').split_whitespace().collect::<Vec<_>>();
    fields.chunks_exact(3).find(|v| v[0].eq_ignore_ascii_case("STORAGE"))?[2].parse::<u64>().ok()?.checked_mul(1024)
}
#[test]
fn imap_storage_limit_is_optional_and_in_bytes() {
    assert_eq!(storage_quota(b"QUOTA root (MESSAGE 1 50 STORAGE 9 100)"), Some(102400));
    assert_eq!(storage_quota(b"QUOTAROOT INBOX root"), None);
}

fn build_folders(
    config: &Value,
    c: &mut Imap,
    listed: Vec<(Vec<String>, String, String)>,
) -> Result<Vec<Value>> {
    let proton = config["provider"] == "proton";
    let has_gmail_ext = config["provider"] == "imap" && c.has("X-GM-EXT-1");
    let (prefix, _) = c.namespace()?;
    // Pass 1: collect selectable folders and record which special-use roles the server
    // explicitly advertised via RFC 6154 flags so a user-created folder named "Sent" or
    // "Drafts" can NEVER usurp or duplicate a server-assigned role.
    let mut parsed: Vec<(Vec<String>, HashSet<String>, String, String, String, &'static str)> =
        Vec::with_capacity(listed.len());
    let mut seen_server_roles: HashSet<String> = HashSet::new();
    for (flags, delim, name) in listed {
        let tags: HashSet<String> = flags
            .iter()
            .map(|f| f.trim_start_matches('\\').to_lowercase())
            .collect();
        if tags.contains("noselect") || tags.contains("nonexistent") {
            continue;
        }
        let mut role = ["trash", "junk", "spam", "archive", "sent", "drafts"]
            .into_iter()
            .find(|r| tags.contains(*r))
            .unwrap_or("")
            .to_owned();
        let mut role_source: &'static str = if !role.is_empty() {
            seen_server_roles.insert(role.clone());
            "server"
        } else {
            ""
        };
        // RFC 6154 allows read-only virtual All mailboxes. Only Gmail's
        // label model makes moving to All an Inbox removal.
        if has_gmail_ext && role.is_empty() && flags.iter().any(|f| f.eq_ignore_ascii_case(r"\All")) {
            role = "all".into();
            role_source = "server";
            seen_server_roles.insert("all".into());
        }
        parsed.push((flags, tags, delim, name, role, role_source));
    }
    let mut out = vec![];
    let mut separators: Vec<String> = vec![];
    // Folders named like a junk folder at the top of the personal namespace,
    // for a server that marks none \Junk.
    let mut junk_named = vec![];
    // Pass 2: apply name fallbacks ONLY when no folder in the LIST carries that special-use
    // flag, and tag them `"roleSource": "name"` so security gates fail closed on them.
    for (_flags, tags, delim, name, mut role, mut role_source) in parsed {
        let lower = name.to_lowercase();
        if role.is_empty() && lower == "inbox" {
            role = "inbox".into();
            role_source = "server";
        } else if role.is_empty()
            && ["archive", "trash", "drafts", "sent"].contains(&lower.as_str())
            && !seen_server_roles.contains(lower.as_str())
        {
            role = lower.clone();
            role_source = "name";
        }
        if proton && !delim.is_empty() && lower.starts_with(&format!("labels{}", delim.to_lowercase())) {
            role = "label".into();
            role_source = "provider";
        }
        if role.is_empty() && crate::junk::junk_name(&name, &prefix) {
            junk_named.push(out.len());
        }
        let mut row = json!({"id":name,"name":name,"role":role});
        // RFC 9208 STORAGE is in 1024-octet units. A shared quota root
        // constrains the whole mailbox, not each of its folders separately.
        if role == "inbox" && c.has("QUOTA") {
            if let Ok(response) = c.command(&[Arg::Raw("GETQUOTAROOT"), Arg::Str(utf7_encode(&name).as_bytes())]) {
                if let Some(limit) = response.untagged.iter().filter_map(|line| storage_quota(line)).min() {
                    row["mailboxQuota"] = json!(limit);
                }
            }
        }
        if !role_source.is_empty() {
            row["roleSource"] = json!(role_source);
        }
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
        separators.push(delim);
    }
    // The folder each one is in, by the separator the server gave for it. A
    // level that holds no mail isn't listed, so the one above it counts.
    let names: Vec<String> = out.iter().map(|f| val(f, "/id")).collect();
    for (row, separator) in out.iter_mut().zip(&separators) {
        let name = val(row, "/id");
        let mut parent = "";
        let mut path = name.as_str();
        while let Some((above, _)) = path.rsplit_once(separator.as_str()).filter(|_| !separator.is_empty()) {
            let inbox = above.eq_ignore_ascii_case("inbox");
            if let Some(found) = names.iter().find(|n| *n == above || (inbox && n.eq_ignore_ascii_case(above))) {
                parent = found;
                break;
            }
            path = above;
        }
        row["parentFolderId"] = json!(parent);
    }
    // The special-use \Junk folder wins; otherwise the first top-level one
    // named like it; otherwise one named in the personal namespace, created
    // on the server when mail is first moved there.
    if !out.iter().any(|f| matches!(val(f, "/role").as_str(), "junk" | "spam")) {
        match junk_named.first() {
            Some(&i) => {
                out[i]["role"] = json!(crate::junk::ROLE);
                out[i]["roleSource"] = json!("name");
            }
            None => {
                let name = format!("{prefix}Junk");
                out.push(json!({"id":name,"name":name,"role":crate::junk::ROLE,"roleSource":"name","synthetic":true}));
            }
        }
    }
    Ok(out)
}
/// The INTERNALDATE the server sent, when it sent one that parses.
fn arrival(f: &Fetched) -> Option<DateTime<chrono::FixedOffset>> {
    f.internal_date
        .as_deref()
        .and_then(|d| DateTime::parse_from_str(d.trim(), "%d-%b-%Y %H:%M:%S %z").ok())
}
/// When a message arrived, for sync: now, when the server didn't say.
fn received(f: &Fetched) -> DateTime<chrono::FixedOffset> {
    arrival(f).unwrap_or_else(|| chrono::Utc::now().fixed_offset())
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

/// Whether the server says a message is larger than Bareed downloads whole.
fn too_large(uid: u32, sizes: &BTreeMap<u32, Fetched>) -> bool {
    sizes.get(&uid).and_then(|row| row.size).is_some_and(|size| size > mime::MAX_MESSAGE_BYTES as u64)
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
#[cfg(test)]
pub fn sync(io: &mut Io, config: &Value, c: &mut Imap, folders: &[Value], cursors: &Value) -> Result<()> {
    sync_with_options(io, config, c, folders, cursors, false, &Value::Null)
}

/// Streams every folder to the desktop process. When `policy_backfill` is true,
/// unchanged-MODSEQ folders are still scanned so cached messages lacking current
/// picture-policy header evidence are backfilled before the marker advances.
/// `skip` names messages that stopped an earlier process, and how often: of
/// those only the headers are read.
pub fn sync_with_options(
    io: &mut Io,
    config: &Value,
    c: &mut Imap,
    folders: &[Value],
    cursors: &Value,
    policy_backfill: bool,
    skip: &Value,
) -> Result<()> {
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
            let (large, missing): (Vec<u32>, Vec<u32>) = missing.into_iter().partition(|&uid| too_large(uid, &sizes));
            let whole = body_batches(&missing, &sizes).map(|chunk| (chunk, "BODY.PEEK[]"));
            for (chunk, body) in whole.chain(large.chunks(1).map(|chunk| (chunk, LARGE_BODY))) {
                let fetched = c.fetch(chunk, &format!("({body})"))?;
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
    // for a historical Sent import. A Junk folder the server doesn't have yet
    // (`synthetic`) has nothing to sync.
    let mut mail_folders = Vec::new();
    for folder in folders
        .iter()
        .filter(|f| f["role"] != "label" && f["synthetic"] != true)
    {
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
        // During policy backfill, drop checkpoints predating the current
        // POLICY_EVIDENCE_VERSION once so cached messages above the checkpoint
        // are not skipped, while keeping compatible v2 checkpoints on later
        // interruptions.
        let policy_checkpoint_ok = !policy_backfill
            || scan["policy"].as_u64() == Some(crate::pictures::POLICY_EVIDENCE_VERSION);
        let resume = scan["validity"] == validity
            && scan["remaining"].is_u64()
            && scan["top"].is_u64()
            && scan["labels"] == labels
            && policy_checkpoint_ok;
        let mut high = meta.exists.ok_or("Missing IMAP EXISTS count")?;
        // A completed, uninterrupted pass can be skipped if the server
        // confirms no flag, append or expunge changes. Bridge labels have
        // independent state, so they must still be reconciled.
        let unchanged = if !proton && !resume && meta.modseq.is_some() {
            json!({"validity":validity,"modseq":meta.modseq,"exists":high,"keywords":keywords})
        } else { Value::Null };
        if !policy_backfill && !unchanged.is_null() && scan == &unchanged && cached.is_some() {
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
            let has_gm_labels = c.has("X-GM-EXT-1");
            let head_items = if has_gm_labels {
                "(RFC822.SIZE FLAGS X-GM-LABELS)"
            } else {
                "(RFC822.SIZE FLAGS)"
            };
            let fetched = c.fetch(chunk, head_items)?;
            if !chunk.iter().all(|uid| fetched.get(uid).is_some_and(|row| row.flags.is_some())) {
                return Err("Incomplete IMAP flag list".into());
            }
            let heads: Vec<Value> = fetched.iter().rev()
                .filter(|(uid,_)| chunk.contains(uid))
                .map(|(uid, row)| {
                    let mut head = mime::flags(row.flags.as_deref().unwrap_or_default());
                    if keywords {
                        head["pinned"] = json!(row.flags.iter().flatten().any(|f| f.eq_ignore_ascii_case(PIN_KEYWORD)));
                    }
                    head["remote"] = json!(remote_key(&fid, validity, *uid as u64));
                    head["folder"] = json!(fid);
                    if has_gm_labels {
                        head["gmailLabels"] = json!(row.gmail_labels.as_deref().unwrap_or(&[]));
                    }
                    if proton {
                        crate::store::remove_field(&mut head, "categories");
                    } else if no_keywords {
                        head["localCategories"] = json!(true);
                    }
                    head
                })
                .collect();
            io.emit(&json!({"heads":heads}))?;
            let needed = io.receive()?;
            let parse_uids = |arr: Option<&Vec<Value>>| -> Vec<u32> {
                arr.into_iter()
                    .flatten()
                    .filter_map(|r| serde_json::from_str::<Value>(r.as_str()?).ok())
                    .filter(|r| r[0] == json!(fid) && r[1].as_u64() == Some(validity))
                    .filter_map(|r| r[2].as_u64().map(|u| u as u32))
                    .collect()
            };
            let (uids, header_uids) = match &needed {
                Value::Array(arr) => (parse_uids(Some(arr)), Vec::new()),
                Value::Object(obj) => (
                    parse_uids(obj.get("bodies").and_then(Value::as_array)),
                    parse_uids(obj.get("headers").and_then(Value::as_array)),
                ),
                _ => (Vec::new(), Vec::new()),
            };
            // Backfill policy evidence using full header-only `BODY.PEEK[HEADER]`
            // (never `BODY.PEEK[]`) so ordinary headers stay intact and preserve the
            // exact same external-Received trace boundary as a full MIME parse.
            const POLICY_HEADER_FETCH: &str = "(BODY.PEEK[HEADER])";
            for batch in header_uids.chunks(64) {
                let rows = c.fetch(batch, POLICY_HEADER_FETCH)?;
                for &uid in batch.iter().rev() {
                    // Distinguish a valid empty `BODY[HEADER] {0}` literal (`Some(b"")`)
                    // from a missing FETCH row or missing header literal (`None`): omit
                    // emitting `policy` on missing rows/literals so sync keeps the
                    // backfill marker eligible for retry unless the message is gone.
                    let Some(raw) = rows.get(&uid).and_then(|row| row.body.as_deref()) else {
                        continue;
                    };
                    let mut patch = json!({
                        "remote": remote_key(&fid, validity, uid as u64),
                        "folder": fid,
                    });
                    let pairs = mime::header_lines(raw);
                    crate::pictures::apply_policy_headers(
                        &mut patch,
                        pairs.iter().map(|(n, v)| (n.as_str(), v.as_str())),
                    );
                    io.emit(&json!({"policy": patch}))?;
                }
            }
            // Bound aggregate literals, not just the number of UIDs. A large
            // message travels alone. Servers omitting SIZE get small batches.
            // One too large to download is kept as its headers and first text,
            // so that it never stops the rest of the folder.
            let attempt = |uid: u32| skip[remote_key(&fid, validity, uid as u64)].as_u64();
            let (large, uids): (Vec<u32>, Vec<u32>) =
                uids.into_iter().partition(|&uid| too_large(uid, &fetched) || attempt(uid).is_some());
            let whole = body_batches(&uids, &fetched).map(|batch| (batch, "BODY.PEEK[]"));
            for (batch, body) in whole.chain(large.chunks(1).map(|batch| (batch, LARGE_BODY))) {
                let labels = if has_gm_labels { " X-GM-LABELS" } else { "" };
                let bodies = c.fetch(batch, &format!("({body} FLAGS INTERNALDATE{labels})"))?;
                if !batch.iter().all(|id|bodies.contains_key(id)) {return Err("Incomplete IMAP body list".into());}
                for (uid, row) in bodies.into_iter().rev().filter(|(uid,_)| batch.contains(uid)) {
                    let msg_size = fetched.get(&uid).and_then(|row| row.size).filter(|_| body == LARGE_BODY);
                    let raw = match row.body.as_deref() {
                        Some(raw) => raw,
                        None if msg_size.is_some() => &[],
                        None => return Err("Missing IMAP body".into()),
                    };
                    // Bareed is told which message is being parsed/emitted only
                    // after the network fetch finishes, so a slow download or
                    // network stall is retried normally rather than permanently
                    // stubbed as unreadable.
                    io.emit(&json!({"reading":remote_key(&fid, validity, uid as u64)}))?;
                    let mut msg = match (attempt(uid), msg_size) {
                        (Some(attempt), _) => mime::read_skipped(raw, attempt, received(&row)),
                        (_, Some(size)) => mime::read_large(raw, size, received(&row)),
                        _ => mime::read(raw, received(&row)),
                    };
                    msg["size"] = json!(msg_size.unwrap_or(raw.len() as u64));
                    let state = mime::flags(row.flags.as_deref().unwrap_or_default());
                    for k in ["isRead", "flagged", "isJunk", "ruleFlags"] {
                        msg[k] = state[k].clone();
                    }
                    if has_gm_labels {
                        msg["gmailLabels"] = json!(row.gmail_labels.as_deref().unwrap_or(&[]));
                    }
                    if keywords {
                        msg["pinned"] = json!(row.flags.iter().flatten().any(|f| f.eq_ignore_ascii_case(PIN_KEYWORD)));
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
                    "top":top,"before":before,"count":count,"labels":labels,
                    "policy":crate::pictures::POLICY_EVIDENCE_VERSION}}))?;
            }
        }
        let rights = if !proton && cached.is_some() && previous["rights"]["validity"] == validity {
            previous["rights"].clone()
        } else { folder_rights(c,&meta) };
        io.emit(&json!({"end":fid,"coverage":rights,"unchanged":unchanged}))?;
    }
    Ok(())
}
// Separate from category encoding so pin metadata never appears as a category.
const PIN_KEYWORD: &str = "BareedPinned";

const NO_MOVE: &str = "This server lacks MOVE or UIDPLUS. Move the message in webmail.";
const SOURCE_GONE: &str = "The source UID changed or disappeared. Check the server copy.";
/// Creates the destination of a move. A server that won't create it
/// refuses the move for good only with a final answer (`No::is_final`), as
/// for the move itself; any other answer leaves the move queued.
fn create_for_move(c: &mut Imap, name: &str) -> Result<()> {
    c.create(name).map_err(|e| match no_of(e.as_ref()) {
        Some(n) if n.is_final() => Box::new(super::Refused(n.text.clone())) as Box<dyn std::error::Error>,
        _ => e,
    })
}
/// Whether the selected mailbox still has `uid`. The answer must carry that
/// UID: a server may add FETCH lines for other messages unasked.
fn has_uid(c: &mut Imap, uid: u32) -> Result<bool> {
    Ok(c.fetch(&[uid], "(UID)")?.contains_key(&uid))
}
/// More messages than this sharing one Message-ID in a folder are not worth
/// telling apart: the answer is unsure.
const MAX_CANDIDATES: usize = 8;
/// Normalizes a Message-ID to its bare core without surrounding angle brackets
/// or padding spaces. Returns None when empty or malformed (unbalanced angle
/// brackets, internal whitespace, control characters, or extra brackets), so
/// a lookup treats it as `unsure` instead of falsely declaring it `gone`.
pub(crate) fn normalize_message_id(raw: &str) -> Option<String> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }
    let core = match (s.starts_with('<'), s.ends_with('>')) {
        (true, true) => s[1..s.len() - 1].trim(),
        (false, false) => s,
        _ => return None,
    };
    if core.is_empty()
        || core.len() > 998
        || core.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '<' | '>'))
    {
        return None;
    }
    Some(core.to_owned())
}
/// Whether a message the server has (headers and INTERNALDATE, read as sync
/// reads them) is the one Bareed keeps: the same Message-ID, subject, sender
/// and arrival time. A Message-ID alone can be shared, by a copy sent to
/// oneself or by a careless sender.
fn same_message(found: &Value, ours: &Value) -> bool {
    let Some(our_id) = normalize_message_id(&val(ours, "/internetMessageId")) else {
        return false;
    };
    let Some(found_id) = normalize_message_id(&val(found, "/internetMessageId")) else {
        return false;
    };
    found_id.eq_ignore_ascii_case(&our_id)
        && val(found, "/subject") == val(ours, "/subject")
        && val(found, "/receivedDateTime") == val(ours, "/receivedDateTime")
        && val(found, "/from/emailAddress/address")
            .trim()
            .eq_ignore_ascii_case(val(ours, "/from/emailAddress/address").trim())
}
/// Where the server has a message now, for the change queue, as one of
/// three answers:
/// - found (`remote`, `folder`): its UID in the folder Bareed last
///   confirmed, when the server still has it; else the one message in the
///   folders sync reads whose Message-ID, subject, sender and arrival time
///   all match. A copy in a folder that only mirrors others (`\All`,
///   `\Flagged`, `\Important`) counts when no other folder has it.
/// - `gone`: a credible, complete enumeration found no message with its
///   Message-ID: LIST answered with every line readable, INBOX, the folder
///   Bareed last saw it in and every folder the account's syncs listed
///   before (`known_folders`) among them, or a `\All` folder that holds
///   them all; and every folder sync reads was opened, searched and its
///   candidates read.
/// - `unsure` (with why): anything less. No Message-ID to look for, several
///   matches, only messages that share the Message-ID but aren't this one,
///   or a lookup that couldn't check every candidate (a folder it couldn't
///   open or search, too many candidates, a candidate whose headers,
///   sender or arrival time didn't come back whole): an unchecked candidate
///   may be another exact copy, so a single match elsewhere doesn't prove
///   where it is. A server that refuses a step of the lookup (a NO or BAD,
///   even for good) leaves it unfinished, which is unsure too. Nothing is
///   deleted on that; the queue looks again later.
///
/// A connection that fails fails the whole lookup; the queue counts that
/// as a lookup that couldn't place it too, and backs off.
pub fn locate(config: &Value, c: &mut Imap, remote: &str, message: &Value) -> Result<Value> {
    match locate_checked(config, c, remote, message) {
        Err(e) if no_of(e.as_ref()).is_some() => {
            let why = e.to_string();
            let why = why.trim().trim_end_matches('.');
            Ok(json!({"unsure":format!("The server refused part of the lookup: {why}.")}))
        }
        other => other,
    }
}
/// The folders an account's syncs listed, which a lookup that says `gone`
/// must find listed again: `knownFolders` (see `store::remember_folders`),
/// or, before the account had that, its folders as the last sync listed
/// them, plus any non-synthetic Junk/Trash-roled folder in `folders` (since
/// `\All` on Gmail/Proton excludes Spam and Trash). Junk folders the server
/// doesn't have yet and Bridge's labels aren't among them.
fn known_folders(config: &Value) -> Vec<String> {
    let mut out: Vec<String> = if let Some(known) = config["knownFolders"].as_object() {
        known.keys().cloned().collect()
    } else {
        config["folders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|f| f["synthetic"] != true && f["role"] != "label")
            .map(|f| val(f, "/id"))
            .filter(|id| !id.is_empty())
            .collect()
    };
    for f in config["folders"].as_array().into_iter().flatten() {
        if f["synthetic"] != true && matches!(val(f, "/role").as_str(), "junk" | "trash") {
            let id = val(f, "/id");
            if !id.is_empty() && !out.contains(&id) {
                out.push(id);
            }
        }
    }
    out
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
    let result = match c.select(target, true) {
        Ok(meta) => find_copy(c, target, meta, gmail_id, action),
        Err(e) if no_of(e.as_ref()).is_some_and(|n| !n.bad && n.is_final()) => Ok(json!({"gone":true})),
        Err(e) => Err(e),
    };
    // A failed SEARCH cannot establish that the earlier MOVE was refused.
    result.map_err(|e| e.to_string().into())
}

/// Older queued moves may predate the explicit All Mail marker.
pub(crate) fn archive_move(config: &Value, action: &Value) -> bool {
    config["provider"] == "imap" && action["type"] == "move"
        && (action["archiveAll"] == true || config["folders"].as_array().is_some_and(|folders| {
            folders.iter().any(|f| f["role"] == "all" && f["id"].is_string() && f["id"] == action["value"])
        }))
}

fn locate_checked(config: &Value, c: &mut Imap, remote: &str, message: &Value) -> Result<Value> {
    let unsure = |why: &str| Ok(json!({"unsure":why}));
    let r: Value = serde_json::from_str(remote).map_err(|_| "Invalid remote message key.")?;
    let last = r[0].as_str().map(str::to_owned);
    let mut last_nonexistent = false;
    if let (Some(folder), Some(validity), Some(uid)) = (r[0].as_str(), r[1].as_u64(), r[2].as_u64().and_then(|n| u32::try_from(n).ok())) {
        match c.select(folder, true) {
            Ok(meta) if meta.validity == validity => {
                if has_uid(c, uid)? {
                    return Ok(json!({"remote":remote,"folder":folder}));
                }
            }
            Ok(_) => {}
            Err(e) if has_code(e.as_ref(), "NONEXISTENT") => {
                last_nonexistent = true;
            }
            // Refused, even for good ([NOPERM]): that folder may still hold it.
            Err(e) if no_of(e.as_ref()).is_some() => {
                let why = e.to_string();
                return unsure(&format!("The server wouldn't open {folder}, where Bareed last saw it: {}.", why.trim().trim_end_matches('.')));
            }
            Err(e) => return Err(e),
        }
    }
    let Some(core_id) = normalize_message_id(&val(message, "/internetMessageId")) else {
        return unsure("The message has no usable Message-ID to look for.");
    };
    let bracketed_id = format!("<{core_id}>");
    // What a candidate is told apart by: without all of it, no candidate
    // can be shown to be it, or not.
    if DateTime::parse_from_rfc3339(&val(message, "/receivedDateTime")).is_err() || val(message, "/from/emailAddress/address").trim().is_empty() {
        return unsure("Bareed's copy lacks the sender or arrival time to tell it apart by.");
    }
    let (listed, malformed) = c.list_checked()?;
    if listed.is_empty() {
        return unsure("The server listed no folders to look in.");
    }
    if malformed > 0 {
        return unsure("The server's folder list couldn't be read in full.");
    }
    let flagged = |flags: &[String], flag: &str| flags.iter().any(|f| f.eq_ignore_ascii_case(flag));
    let selectable = |flags: &[String]| !flagged(flags, "\\Noselect") && !flagged(flags, "\\NonExistent");
    let is_listed = |want: &str| {
        listed.iter().any(|(flags, _, name)| {
            (name == want || (want.eq_ignore_ascii_case("INBOX") && name.eq_ignore_ascii_case("INBOX"))) && selectable(flags)
        })
    };
    if !is_listed("INBOX") {
        return unsure("The server's folder list has no INBOX.");
    }
    // `\All` (e.g. Gmail/Proton All Mail) excludes Spam/Trash, so it never
    // waives checking the last folder or known folders. When SELECT already
    // confirmed `last` is [NONEXISTENT], treat `last` like any known folder so
    // it ages out via `knownFolders` instead of wedging forever.
    if let Some(last) = last.as_deref() {
        if !is_listed(last) && !last_nonexistent {
            return unsure("The folder Bareed last saw it in isn't on the server's folder list.");
        }
    }
    // A list shorter than the ones before may have left out the folder
    // it's in now (including Junk/Trash-roled folders).
    if let Some(missing) = known_folders(config).into_iter().find(|f| !is_listed(f)) {
        return unsure(&format!("{missing}, listed before, isn't on the server's folder list now."));
    }
    let proton = config["provider"] == "proton";
    // (remote, folder) of each match, in folders of their own and in
    // folders that mirror others; how many candidates weren't it; and why
    // some candidate couldn't be checked, if one couldn't.
    let (mut own, mut mirrored, mut others) = (vec![], vec![], 0usize);
    let mut unchecked: Option<String> = None;
    // A server's NO for one folder leaves that folder unchecked; a broken
    // connection ends the lookup.
    let refused = |e: &Box<dyn std::error::Error>| no_of(e.as_ref()).is_some();
    for (flags, delim, name) in listed {
        let has = |flag: &str| flagged(&flags, flag);
        // The folders sync reads (see `folders`): Bridge's labels only
        // repeat messages kept in a folder.
        let label = proton && !delim.is_empty() && name.to_lowercase().starts_with(&format!("labels{}", delim.to_lowercase()));
        if !selectable(&flags) || label {
            continue;
        }
        let validity = match c.select(&name, true) {
            Ok(meta) => meta.validity,
            Err(e) if refused(&e) => {
                unchecked.get_or_insert_with(|| format!("The server wouldn't open {name}."));
                continue;
            }
            Err(e) => return Err(e),
        };
        // Search both bracketed ("<id>") and bare ("id") forms so servers whose
        // Message-ID header lacks angle brackets or has padding spaces inside
        // them are still found, and an odd or refused SEARCH is `unsure`.
        let mut uids = vec![];
        let mut search_failed = false;
        for form in [bracketed_id.as_str(), core_id.as_str()] {
            match c.search(&[Arg::Raw("UID SEARCH HEADER Message-ID"), Arg::Str(form.as_bytes())]) {
                Ok(found) => uids.extend(found),
                Err(e) if refused(&e) || e.downcast_ref::<SearchOdd>().is_some() => {
                    unchecked.get_or_insert_with(|| format!("The server wouldn't search {name}."));
                    search_failed = true;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        if search_failed {
            continue;
        }
        uids.sort_unstable();
        uids.dedup();
        if uids.is_empty() {
            continue;
        }
        if uids.len() > MAX_CANDIDATES {
            unchecked.get_or_insert_with(|| format!("Too many messages in {name} share its Message-ID."));
            continue;
        }
        let fetched = match c.fetch(&uids, "(UID INTERNALDATE BODY.PEEK[HEADER])") {
            Ok(f) => f,
            Err(e) if refused(&e) => {
                unchecked.get_or_insert_with(|| format!("The server wouldn't read messages in {name}."));
                continue;
            }
            Err(e) => return Err(e),
        };
        for uid in &uids {
            let Some(row) = fetched.get(uid) else {
                unchecked.get_or_insert_with(|| format!("The server didn't send a message in {name} it found."));
                continue;
            };
            let (Some(head), Some(arrived)) = (row.body.as_deref(), arrival(row)) else {
                // Without its arrival time, an exact copy would look like
                // another message, and a copy elsewhere would win.
                unchecked.get_or_insert_with(|| format!("The server didn't send the headers and arrival time of a message in {name}."));
                continue;
            };
            let found = mime::read(head, arrived);
            if val(&found, "/from/emailAddress/address").trim().is_empty() {
                unchecked.get_or_insert_with(|| format!("A message in {name} has no sender to compare."));
                continue;
            }
            if !same_message(&found, message) {
                others += 1;
                continue;
            }
            let place = (remote_key(&name, validity, *uid as u64), name.clone());
            if has("\\All") || has("\\Flagged") || has("\\Important") {
                mirrored.push(place);
            } else {
                own.push(place);
            }
        }
    }
    if let Some(why) = unchecked {
        return unsure(&why);
    }
    let found = match (own.len(), mirrored.len()) {
        (1, _) => own.pop(),
        (0, 1) => mirrored.pop(),
        (0, 0) if others == 0 => return Ok(json!({"gone":true})),
        (0, 0) => return unsure("Messages on the server share its Message-ID, but none is it."),
        _ => None,
    };
    match found {
        Some((remote, folder)) => Ok(json!({"remote":remote,"folder":folder})),
        None => unsure("The server has more than one copy of it."),
    }
}
/// A moved snoozed message has a new folder and UID. Look for it using the
/// same strict identity, uniqueness, and folder-completeness checks as
/// `locate`, without issuing any STORE or MOVE against the new copy.
/// - If any folder cannot be listed, opened, searched, or read (`NO`/odd SEARCH),
///   or several copies match, or candidates share the Message-ID without
///   matching this message, return a retryable error (uncertain), never found
///   or gone.
/// - When the single matching copy is already in a timed move's destination
///   folder AND the move was actually attempted before (`action["attempted"] == true`,
///   e.g. a lost snooze or wake acknowledgement), return `{"remote": ...}` so
///   the move is acknowledged and the wake is kept.
/// - When the message has no Message-ID at all, return `{"gone": true}` without
///   a `remote` so `source_gone` never binds a queued change to another message.
fn locate_timed(
    config: &Value,
    c: &mut Imap,
    action: &Value,
    last: Option<&str>,
    last_nonexistent: bool,
) -> Result<Value> {
    let identity = &action["identity"];
    let raw_mid = {
        let from_id = val(identity, "/internetMessageId");
        if from_id.is_empty() {
            val(action, "/messageId")
        } else {
            from_id
        }
    };
    if raw_mid.trim().is_empty() {
        return Ok(json!({"gone":true}));
    }
    let Some(core_id) = normalize_message_id(&raw_mid) else {
        return Err("The message has no usable Message-ID to look for.".into());
    };
    let bracketed_id = format!("<{core_id}>");
    if DateTime::parse_from_rfc3339(&val(identity, "/receivedDateTime")).is_err()
        || val(identity, "/from/emailAddress/address").trim().is_empty()
    {
        return Err("Bareed's copy lacks the sender or arrival time to tell it apart by.".into());
    }
    let (listed, malformed) = match c.list_checked() {
        Ok(v) => v,
        Err(e) if no_of(e.as_ref()).is_some() => return Err(e.to_string().into()),
        Err(e) => return Err(e),
    };
    if listed.is_empty() {
        return Err("The server listed no folders to look in.".into());
    }
    if malformed > 0 {
        return Err("The server's folder list couldn't be read in full.".into());
    }
    let flagged = |flags: &[String], flag: &str| flags.iter().any(|f| f.eq_ignore_ascii_case(flag));
    let selectable = |flags: &[String]| !flagged(flags, "\\Noselect") && !flagged(flags, "\\NonExistent");
    let is_listed = |want: &str| {
        listed.iter().any(|(flags, _, name)| {
            (name == want || (want.eq_ignore_ascii_case("INBOX") && name.eq_ignore_ascii_case("INBOX")))
                && selectable(flags)
        })
    };
    if !is_listed("INBOX") {
        return Err("The server's folder list has no INBOX.".into());
    }
    if let Some(last) = last {
        if !is_listed(last) && !last_nonexistent {
            return Err("The folder Bareed last saw it in isn't on the server's folder list.".into());
        }
    }
    let dest = val(action, "/value");
    if val(action, "/type") == "move" && !dest.is_empty() && !is_listed(&dest) {
        return Err(format!("{dest}, the move destination, isn't on the server's folder list.").into());
    }
    if let Some(missing) = known_folders(config).into_iter().find(|f| !is_listed(f)) {
        return Err(format!("{missing}, listed before, isn't on the server's folder list now.").into());
    }
    let proton = config["provider"] == "proton";
    let (mut own, mut mirrored, mut others) = (vec![], vec![], 0usize);
    let mut unchecked: Option<String> = None;
    let refused = |e: &Box<dyn std::error::Error>| no_of(e.as_ref()).is_some();
    for (flags, delim, name) in listed {
        let has = |flag: &str| flagged(&flags, flag);
        let label = proton
            && !delim.is_empty()
            && name.to_lowercase().starts_with(&format!("labels{}", delim.to_lowercase()));
        if !selectable(&flags) || label {
            continue;
        }
        let validity = match c.select(&name, true) {
            Ok(meta) => meta.validity,
            Err(e) if refused(&e) => {
                unchecked.get_or_insert_with(|| format!("The server wouldn't open {name}."));
                continue;
            }
            Err(e) => return Err(e),
        };
        let mut uids = vec![];
        let mut search_failed = false;
        for form in [bracketed_id.as_str(), core_id.as_str()] {
            match c.search(&[Arg::Raw("UID SEARCH HEADER Message-ID"), Arg::Str(form.as_bytes())]) {
                Ok(found) => uids.extend(found),
                Err(e) if refused(&e) || e.downcast_ref::<SearchOdd>().is_some() => {
                    unchecked.get_or_insert_with(|| format!("The server wouldn't search {name}."));
                    search_failed = true;
                    break;
                }
                Err(e) => return Err(e),
            }
        }
        if search_failed {
            continue;
        }
        uids.sort_unstable();
        uids.dedup();
        if uids.is_empty() {
            continue;
        }
        if uids.len() > MAX_CANDIDATES {
            unchecked.get_or_insert_with(|| format!("Too many messages in {name} share its Message-ID."));
            continue;
        }
        let fetched = match c.fetch(&uids, "(UID FLAGS INTERNALDATE BODY.PEEK[HEADER])") {
            Ok(f) => f,
            Err(e) if refused(&e) => {
                unchecked.get_or_insert_with(|| format!("The server wouldn't read messages in {name}."));
                continue;
            }
            Err(e) => return Err(e),
        };
        for uid in &uids {
            let Some(row) = fetched.get(uid) else {
                unchecked.get_or_insert_with(|| format!("The server didn't send a message in {name} it found."));
                continue;
            };
            let (Some(head), Some(arrived), Some(msg_flags)) =
                (row.body.as_deref(), arrival(row), row.flags.as_deref())
            else {
                unchecked.get_or_insert_with(|| {
                    format!("The server didn't send the flags, headers and arrival time of a message in {name}.")
                });
                continue;
            };
            let found = mime::read(head, arrived);
            if val(&found, "/from/emailAddress/address").trim().is_empty() {
                unchecked.get_or_insert_with(|| format!("A message in {name} has no sender to compare."));
                continue;
            }
            if !same_message(&found, identity) {
                others += 1;
                continue;
            }
            let is_read = mime::flags(msg_flags)["isRead"] == true;
            let place = (remote_key(&name, validity, *uid as u64), name.clone(), is_read);
            if has("\\All") || has("\\Flagged") || has("\\Important") {
                mirrored.push(place);
            } else {
                own.push(place);
            }
        }
    }
    if let Some(why) = unchecked {
        return Err(why.into());
    }
    let found = match (own.len(), mirrored.len()) {
        (1, _) => own.pop(),
        (0, 1) => mirrored.pop(),
        (0, 0) if others == 0 => return Ok(json!({"gone":true})),
        (0, 0) => return Err("Messages on the server share its Message-ID, but none is it.".into()),
        _ => None,
    };
    let Some((remote, folder, is_read)) = found else {
        return Err("The server has more than one copy of it.".into());
    };
    let dest = val(action, "/value");
    if action["attempted"] == true
        && val(action, "/type") == "move"
        && !dest.is_empty()
        && (folder == dest || (folder.eq_ignore_ascii_case("INBOX") && dest.eq_ignore_ascii_case("INBOX")))
    {
        return Ok(json!({"remote":remote}));
    }
    Ok(json!({"gone":true,"folder":folder,"isRead":is_read,"remote":remote}))
}
/// Replays one queued local change on the server; returns `{"remote": ...}`
/// (or `{"gone": true, ...}` for conditional timed actions whose source moved).
pub fn apply(config: &Value, c: &mut Imap, remote: &str, action: &Value, mut emit: impl FnMut(&Value) -> Result<()>) -> Result<Value> {
    let r: Value = serde_json::from_str(remote).map_err(|_| "Invalid remote message key.")?;
    let (folder, validity, uid) = (
        r[0].as_str().ok_or("Invalid remote message key.")?.to_owned(),
        r[1].as_u64().ok_or("Invalid remote message key.")?,
        r[2].as_u64().and_then(|n| u32::try_from(n).ok()).ok_or("Invalid remote message key.")?,
    );
    let kind = val(action, "/type");
    let mut value = val(action, "/value");
    if kind == "find inbox" && config["provider"] == "imap" {
        let inbox = crate::timed::folder(config, "role", "inbox")
            .ok_or(crate::i18n::tr("No Inbox for this account."))?;
        let gmail_id = if c.has("X-GM-EXT-1") {
            match c.select(&folder, true) {
                Ok(meta) if meta.validity == validity => c.fetch(&[uid], "(UID X-GM-MSGID)")?.get(&uid).and_then(|f| f.gmail_id),
                Ok(_) => None,
                // A deleted or renamed label no longer supplies a Gmail ID.
                Err(e) if no_of(e.as_ref()).is_some_and(|n| !n.bad) => None,
                Err(e) => return Err(e),
            }
        } else {
            None
        };
        let meta = c.select(&inbox, true)?;
        return find_copy(c, &inbox, meta, gmail_id, action);
    }
    if kind == "classify" {
        return Ok(json!({"remote":remote}));
    }
    // Proton Mail Bridge has no arbitrary IMAP keyword support and cannot
    // remove labels over IMAP: keep colour categories local-only and ack locally.
    if config["provider"] == "proton" && matches!(kind.as_str(), "categorize" | "uncategorize" | "pin" | "unpin") {
        return Ok(json!({"remote":remote}));
    }
    // Check the source message first, before creating any synthetic destination
    // folder: if it is gone or moved, the queue reconciles it instead of
    // leaving an empty folder behind.
    let timed = action["source"].is_string();
    let archive = archive_move(config, action);
    if archive && action["inbox"].is_string() && action["inbox"] != folder {
        return Ok(json!({"remote":remote}));
    }
    if timed && action["source"] != folder {
        return locate_timed(config, c, action, Some(&folder), false);
    }
    let meta = if matches!(kind.as_str(), "categorize" | "uncategorize" | "pin" | "unpin") {
        match c.select_for_keywords(&folder) {
            Err(e) if has_code(e.as_ref(), "NONEXISTENT") => {
                return Err(Box::new(super::Gone(SOURCE_GONE.into())));
            }
            other => other?,
        }
    } else {
        match c.select(&folder, false) {
            Err(e) if archive && has_code(e.as_ref(), "NONEXISTENT") => {
                return archived(c, &value, None, action);
            }
            Err(e) if timed && has_code(e.as_ref(), "NONEXISTENT") => {
                return locate_timed(config, c, action, Some(&folder), true);
            }
            Err(e) if timed && no_of(e.as_ref()).is_some() => {
                return Err(e);
            }
            Err(e) if !timed && has_code(e.as_ref(), "NONEXISTENT") => {
                return Err(Box::new(super::Gone(SOURCE_GONE.into())));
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
            return locate_timed(config, c, action, Some(&folder), false);
        }
        return Err(Box::new(super::Gone(SOURCE_GONE.into())));
    };
    let existing_flags = current.flags.clone().unwrap_or_default();
    if kind == "copy" {
        let copy = c.copy_to(uid, &value)?;
        // A Gmail copy is another label on the same message: moving "the copy"
        // to Trash would take the original along, so it is not named for Undo.
        return Ok(match copy {
            Some((v, new)) if !c.has("X-GM-EXT-1") => json!({"remote":remote_key(&value, v, new)}),
            _ => json!({}),
        });
    }
    if kind == "move" {
        // A coalesced undo may already be in the destination. Verify the
        // source UID first so an external move still triggers reconciliation.
        let is_not_junk = action["report"] == "notJunk" || action["notJunk"] == true;
        let clear_junk_keywords = |c: &mut Imap| -> Result<()> {
            if !is_not_junk || meta.readonly {
                return Ok(());
            }
            // Clear server-side junk keywords (e.g. $Junk, Junk, Spam) before
            // moving so the message does not come back marked as junk on sync.
            let any_keyword = allows_arbitrary_keywords(&meta.permanent_flags);
            for kw in existing_flags
                .iter()
                .filter(|f| crate::pictures::is_junk_label(f))
            {
                let supported = any_keyword
                    || meta
                        .permanent_flags
                        .iter()
                        .any(|pf| pf.eq_ignore_ascii_case(kw));
                if !supported {
                    continue;
                }
                match c.store(uid, false, kw) {
                    Ok(_) => {}
                    Err(e)
                        if no_of(e.as_ref())
                            .is_some_and(|r| r.keyword_denied() || r.vanished()) => {}
                    Err(e) => return Err(e),
                }
            }
            Ok(())
        };
        if folder == value {
            clear_junk_keywords(c)?;
            return Ok(json!({"remote":remote}));
        }
        // A move to Junk on a server without a Junk folder creates it first
        // (Bareed shows a Junk folder for every account), in the personal
        // namespace: "INBOX.Junk" where the server keeps folders under INBOX.
        // LIST, NAMESPACE and CREATE do not change the selected mailbox.
        if action["create"] == true {
            let listed = c.list()?;
            if !listed.iter().any(|(_, _, name)| *name == value) {
                let (prefix, _) = c.namespace()?;
                if value.get(..prefix.len()).is_none_or(|head| !head.eq_ignore_ascii_case(&prefix)) {
                    value = format!("{prefix}{value}");
                }
                if folder == value {
                    clear_junk_keywords(c)?;
                    return Ok(json!({"remote":remote}));
                }
                if !listed.iter().any(|(_, _, name)| *name == value) {
                    if !c.has("MOVE") || !c.has("UIDPLUS") {
                        return Err(Box::new(super::Refused(NO_MOVE.into())));
                    }
                    create_for_move(c, &value)?;
                }
            }
        }
        if !c.has("MOVE") || !c.has("UIDPLUS") {
            return Err(Box::new(super::Refused(NO_MOVE.into())));
        }
        clear_junk_keywords(c)?;
        if timed && action["attempted"] != true && action["checkpoint"] == true {
            emit(&json!({"prepared": true}))?;
        }
        let wrap_move_err = |e: Box<dyn std::error::Error>| -> Box<dyn std::error::Error> {
            let definitive = no_of(e.as_ref()).is_some_and(|n| n.move_definitely_not_executed(uid));
            if timed && definitive {
                Box::new(super::MoveNotExecuted(e))
            } else {
                e
            }
        };
        let trycreate_without_evidence = |e: &(dyn std::error::Error + 'static)| {
            has_code(e, "TRYCREATE") && no_of(e).is_some_and(|n| !n.has_move_evidence(uid))
        };
        let moved = match c.move_to(uid, &value) {
            // Bareed's own Junk folder doesn't exist yet: create it, then
            // try once more. Any other folder missing was removed on
            // purpose, and is not brought back by a move.
            Err(e) if trycreate_without_evidence(e.as_ref()) && action["create"] == true => {
                // First MOVE returned [TRYCREATE] without execution evidence,
                // so if CREATE itself fails, MOVE has still not executed.
                create_for_move(c, &value).map_err(|e| {
                    if timed && (no_of(e.as_ref()).is_some() || e.downcast_ref::<super::Refused>().is_some()) {
                        Box::new(super::MoveNotExecuted(e))
                    } else {
                        e
                    }
                })?;
                c.move_to(uid, &value).map_err(|e| {
                    let definitive = no_of(e.as_ref()).is_some_and(|n| n.move_definitely_not_executed(uid));
                    let e = match no_of(e.as_ref()) {
                        Some(n) if !n.bad && n.code == "TRYCREATE" && !n.has_move_evidence(uid) => {
                            Box::new(super::Refused(n.text.clone())) as Box<dyn std::error::Error>
                        }
                        _ => e,
                    };
                    if timed && definitive {
                        Box::new(super::MoveNotExecuted(e))
                    } else {
                        e
                    }
                })?
            }
            Err(e) if trycreate_without_evidence(e.as_ref()) => {
                let err: Box<dyn std::error::Error> = Box::new(super::Refused(
                    no_of(e.as_ref()).map_or_else(|| e.to_string(), |n| n.text.clone()),
                ));
                return Err(if timed {
                    Box::new(super::MoveNotExecuted(err))
                } else {
                    err
                });
            }
            Err(e) => return Err(wrap_move_err(e)),
            Ok(moved) => moved,
        };
        let mut ack = match moved {
            Some((v, new)) => json!({"remote":remote_key(&value, v, new)}),
            None if archive => archived(c, &value, current.gmail_id, action)?,
            None => return Err(crate::i18n::tr("Move was submitted without a destination UID. Check the destination folder.").into()),
        };
        if archive {
            if let Some(flags) = &current.flags {
                ack["flags"] = mime::flags(flags);
            }
        }
        return Ok(ack);
    }
    if matches!(kind.as_str(), "categorize" | "uncategorize" | "pin" | "unpin") {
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
                Ok(None) => return Err(Box::new(super::Gone(SOURCE_GONE.into()))),
                Err(e) if no_of(e.as_ref()).is_some_and(No::vanished) => {
                    return Err(Box::new(super::Gone(SOURCE_GONE.into())));
                }
                Err(e) if no_of(e.as_ref()).is_some_and(No::keyword_denied) => false,
                Err(e) => return Err(e),
            };
            emit(&keyword_cursor(c, &folder, &meta, !retained))?;
            Ok(retained)
        };
        if matches!(kind.as_str(), "pin" | "unpin") {
            let add = kind == "pin";
            if existing_flags.iter().any(|f| f.eq_ignore_ascii_case(PIN_KEYWORD)) != add {
                store_keyword(add, PIN_KEYWORD)?;
            }
            return Ok(json!({"remote":remote}));
        }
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
/// Saves the Sent copy of a message that just went out, unless the server
/// saved one itself. A redirected message (`redirected`) keeps the original's
/// Message-ID, so a message with that ID in Sent says nothing about it.
///
/// Returns Bareed's own copy while the server might still add one of its own,
/// so a later sync can take Bareed's back: `{folder, validity, uid, messageId}`.
pub fn append_sent(config: &Value, data: &[u8], redirected: bool) -> Result<Option<Value>> {
    let host = val(config, "/smtpHost").to_ascii_lowercase();
    if config["provider"] == "proton" || matches!(host.as_str(), "smtp.gmail.com" | "smtp.googlemail.com") {
        return Ok(None);
    }
    // Microsoft saves the copy itself, a few seconds later.
    let looks = if matches!(host.as_str(), "smtp.office365.com" | "smtp-mail.outlook.com" | "outlook.office365.com") { 8 } else { 2 };
    append_copy(config, open(config)?, data, if redirected { 0 } else { looks })
}
/// `looks`: how many times, a second apart, to look for the server's own copy.
pub(super) fn append_copy(config: &Value, mut c: Imap, data: &[u8], looks: u32) -> Result<Option<Value>> {
    let result = append_message(config, &mut c, data, looks);
    c.logout();
    result
}
/// The messages in the open folder with this Message-ID. An answer that can't
/// be read counts as none: a copy too many is better than no copy.
fn with_message_id(c: &mut Imap, id: &str) -> Vec<u32> {
    c.search(&[Arg::Raw("UID SEARCH HEADER Message-ID"), Arg::Str(id.as_bytes())]).unwrap_or_default()
}
fn append_message(config: &Value, c: &mut Imap, data: &[u8], looks: u32) -> Result<Option<Value>> {
    let sent = match crate::timed::folder(config, "role", "sent") {
        Some(id) => id,
        None => folders(config, c)?
            .into_iter()
            .find(|f| f["role"] == "sent")
            .map(|f| val(&f, "/id"))
            .ok_or("No Sent folder found.")?,
    };
    let id = mail_parser::MessageParser::default()
        .parse_headers(data)
        .and_then(|m| m.message_id().map(str::to_owned))
        .filter(|id| looks > 0 && !id.is_empty());
    if let Some(id) = &id {
        if c.select(&sent, true).is_ok() {
            for look in 0..looks {
                if look > 0 {
                    std::thread::sleep(std::time::Duration::from_secs(1));
                }
                if !with_message_id(c, id).is_empty() {
                    return Ok(None);
                }
            }
        }
    }
    let saved = c.command(&[
        Arg::Raw("APPEND"),
        Arg::Str(utf7_encode(&sent).as_bytes()),
        Arg::Raw(r"(\Seen)"),
        Arg::Str(data),
    ])?;
    // The server saved its own copy in the meantime: take Bareed's back.
    // Only with the number the server gave it, so no other message can go.
    let appended = code(&saved.text, "APPENDUID").map(|t| t.split_whitespace().filter_map(|n| n.parse::<u64>().ok()).collect::<Vec<_>>());
    let Some((validity, own)) = appended.as_deref().and_then(|a| match a {
        &[validity, own] => Some((validity, u32::try_from(own).ok()?)),
        _ => None,
    }) else {
        return Ok(None);
    };
    let (Some(id), true) = (&id, c.has("UIDPLUS")) else {
        return Ok(None);
    };
    match c.select(&sent, false) {
        Ok(m) if m.validity == validity => {
            if take_back_own_copy(c, id, own) {
                return Ok(None);
            }
        }
        _ => return Ok(None),
    }
    Ok(Some(json!({"folder":sent,"validity":validity,"uid":own,"messageId":id})))
}
/// In the open folder: when the server has its own copy of a message besides
/// Bareed's (`own`), removes Bareed's, and only that one by its number.
/// True when nothing more is left to do.
fn take_back_own_copy(c: &mut Imap, id: &str, own: u32) -> bool {
    let copies = with_message_id(c, id);
    if !copies.contains(&own) {
        // Moved or deleted since: nothing of Bareed's is left to take.
        return !copies.is_empty();
    }
    if copies.len() > 1 && c.store(own, true, r"\Deleted").is_ok() {
        return c.command(&[Arg::Raw(&format!("UID EXPUNGE {own}"))]).is_ok();
    }
    false
}
/// Bareed's own Sent copies (`append_sent`) whose server copy arrived late:
/// Bareed's is taken back. Returns the copies that need no more looking at.
pub fn sent_duplicates(config: &Value, copies: &[Value]) -> Result<Vec<Value>> {
    let mut c = open(config)?;
    let mut done = vec![];
    for copy in copies {
        let (folder, id) = (val(copy, "/folder"), val(copy, "/messageId"));
        let (Some(validity), Some(own)) = (copy["validity"].as_u64(), copy["uid"].as_u64().and_then(|u| u32::try_from(u).ok())) else {
            done.push(copy.clone());
            continue;
        };
        match c.select(&folder, false) {
            // The folder was renumbered: that number may now be another message.
            Ok(m) if m.validity != validity => done.push(copy.clone()),
            Ok(_) if take_back_own_copy(&mut c, &id, own) => done.push(copy.clone()),
            _ => {}
        }
    }
    c.logout();
    Ok(done)
}
/// Authoritative outcome of an IMAP folder command so callers never guess
/// created or renamed folder IDs by diffing cached vs refreshed listings.
#[derive(Default, Debug, Clone, PartialEq, Eq)]
pub struct FolderCommandResult {
    pub created: bool,
    pub created_id: Option<String>,
    /// `(old_id, new_id, hierarchy_delimiter)` when a rename or move changed a folder's ID.
    pub renamed: Option<(String, String, String)>,
}

pub fn create_folder_checked(config: &Value, c: &mut Imap, name: &str) -> Result<(String, bool)> {
    let target = if config["provider"] == "proton" {
        format!("Folders/{name}")
    } else {
        name.to_owned()
    };
    let created = c.create_checked(&target)?;
    Ok((target, created))
}

fn checked_list(c: &mut Imap) -> Result<Vec<(Vec<String>, String, String)>> {
    let (listed, malformed) = c.list_checked()?;
    if malformed > 0 {
        return Err(crate::i18n::tr("The mail server returned an incomplete folder list.").into());
    }
    Ok(listed)
}

/// Where a folder's own name starts under `parent`: the parent, then the
/// server's hierarchy delimiter. No parent: the top of the account's own
/// folders (Proton Bridge keeps them under "Folders/").
fn folder_base(config: &Value, c: &mut Imap, parent: &str) -> Result<(String, String)> {
    let listed = checked_list(c)?;
    let delim = listed
        .iter()
        .find(|f| !parent.is_empty() && f.2 == parent)
        .or_else(|| listed.first())
        .map(|f| f.1.clone())
        .filter(|d| !d.is_empty())
        .unwrap_or_else(|| "/".into());
    let base = if !parent.is_empty() {
        format!("{parent}{delim}")
    } else if config["provider"] == "proton" {
        format!("Folders{delim}")
    } else {
        c.namespace()?.0
    };
    Ok((base, delim))
}

/// The folder commands of the folder pane: create a subfolder, rename,
/// delete, move under another folder and copy. IMAP renames move a folder
/// with everything under it; DELETE takes the mail in it for good, so the
/// folders under it go first. Gmail labels nest by name in the same way.
pub fn folder_command(config: &Value, c: &mut Imap, op: &str, data: &Value) -> Result<FolderCommandResult> {
    let id = val(data, "/id");
    let mut parent = val(data, "/parent");
    let mut op = op;
    // Deleted, not for good: into Trash, with everything under it, as
    // Outlook does.
    if op == "folder-delete" && data["permanent"] != true {
        parent = val(data, "/trash");
        if parent.is_empty() {
            return Err(crate::i18n::tr("This mailbox has no Deleted Items folder.").into());
        }
        op = "folder-move";
    }
    if let Some(expected_validity) = data["expectedValidity"].as_u64() {
        if matches!(op, "folder-rename" | "folder-delete" | "folder-move") && !id.is_empty() {
            let meta = c.select(&id, true)?;
            if meta.validity != expected_validity {
                return Err(crate::i18n::tr("This folder has changed, so the undo was skipped.").into());
            }
        }
    }
    match op {
        "folder" => {
            if parent.is_empty() {
                let (target, created) = create_folder_checked(config, c, &val(data, "/name"))?;
                return Ok(FolderCommandResult {
                    created,
                    created_id: created.then_some(target),
                    renamed: None,
                });
            }
            let (base, _) = folder_base(config, c, &parent)?;
            let target = format!("{base}{}", val(data, "/name"));
            let created = c.create_checked(&target)?;
            Ok(FolderCommandResult {
                created,
                created_id: created.then_some(target),
                renamed: None,
            })
        }
        "folder-rename" => {
            let listed = checked_list(c)?;
            let delim = listed.iter().find(|f| f.2 == id).map(|f| f.1.clone()).unwrap_or_default();
            let base = match (delim.is_empty(), id.rsplit_once(delim.as_str())) {
                (false, Some((up, _))) => format!("{up}{delim}"),
                _ => String::new(),
            };
            let new_id = format!("{base}{}", val(data, "/name"));
            c.rename(&id, &new_id)?;
            Ok(FolderCommandResult {
                created: false,
                created_id: None,
                renamed: Some((id, new_id, delim)),
            })
        }
        "folder-delete" => {
            let listed = checked_list(c)?;
            let delim = listed.iter().find(|f| f.2 == id).map(|f| f.1.clone()).unwrap_or_default();
            let mut under: Vec<String> = listed
                .iter()
                .filter(|f| !delim.is_empty() && f.2.starts_with(&format!("{id}{delim}")))
                .map(|f| f.2.clone())
                .collect();
            // IMAP cannot atomically guarantee a folder stays empty and childless
            // between LIST/SELECT and DELETE (TOCTOU race with delivery or subfolder
            // creation), so fail closed whenever `ifEmpty` is requested.
            if data["ifEmpty"] == true {
                if !under.is_empty() || c.select(&id, true)?.exists != Some(0) {
                    return Err(crate::i18n::tr("Mail is in this folder now, so it was kept.").into());
                }
                return Err(crate::i18n::tr(
                    "This mail server can't safely confirm the folder is empty before deleting it, so it was kept.",
                )
                .into());
            }
            // The deepest first: a server may refuse a folder with children.
            under.sort_by_key(|n| std::cmp::Reverse(n.len()));
            for name in under {
                c.delete(&name)?;
            }
            c.delete(&id)?;
            Ok(FolderCommandResult::default())
        }
        "folder-move" | "folder-copy" => {
            let (base, delim) = folder_base(config, c, &parent)?;
            let name = id.rsplit(delim.as_str()).next().unwrap_or(&id).to_owned();
            if !delim.is_empty() && (parent == id || parent.starts_with(&format!("{id}{delim}"))) {
                return Err(crate::i18n::tr("A folder can't go inside itself.").into());
            }
            let target = format!("{base}{name}");
            if op == "folder-move" {
                c.rename(&id, &target)?;
                return Ok(FolderCommandResult {
                    created: false,
                    created_id: None,
                    renamed: Some((id, target, delim)),
                });
            }
            // The whole tree: the folder and every selectable folder under it,
            // parents first, each with its mail. `\Noselect`/`\NonExistent`
            // intermediate hierarchy placeholders are skipped so SELECT never
            // aborts the copy.
            let tree = if delim.is_empty() {
                vec![(id.clone(), target)]
            } else {
                let listed = checked_list(c)?;
                folder_copy_plan(&id, &target, &delim, &listed)
            };
            for (from, to) in tree {
                c.create(&to)?;
                // An empty folder has nothing to copy.
                if c.select(&from, true)?.exists != Some(0) {
                    c.copy_all(&to)?;
                }
            }
            Ok(FolderCommandResult::default())
        }
        _ => Err("Unknown provider operation.".into()),
    }
}

/// Builds the ordered `(from, to)` list of selectable mailboxes to copy for an
/// IMAP `folder-copy`, skipping `\Noselect` and `\NonExistent` intermediate
/// hierarchy entries.
fn folder_copy_plan(
    id: &str,
    target: &str,
    delim: &str,
    listed: &[(Vec<String>, String, String)],
) -> Vec<(String, String)> {
    let noselect = |flags: &[String]| {
        flags.iter().any(|f| {
            let tag = f.trim_start_matches('\\');
            tag.eq_ignore_ascii_case("noselect") || tag.eq_ignore_ascii_case("nonexistent")
        })
    };
    let mut tree = vec![];
    if !listed.iter().any(|(flags, _, n)| n == id && noselect(flags)) {
        tree.push((id.to_owned(), target.to_owned()));
    }
    if !delim.is_empty() {
        let prefix = format!("{id}{delim}");
        let mut under: Vec<&str> = listed
            .iter()
            .filter(|(flags, _, n)| n.starts_with(&prefix) && !noselect(flags))
            .map(|(_, _, n)| n.as_str())
            .collect();
        under.sort_by_key(|n| n.len());
        for n in under {
            tree.push((n.to_owned(), format!("{target}{}", &n[id.len()..])));
        }
    }
    tree
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn idle_reconnect_catches_up_once_and_ignores_duplicate_exists() {
        use super::super::fixtures;
        let cert = fixtures::cert();
        let port = fixtures::serve(cert.server.clone(), true, |mut peer| {
            peer.say("* OK ready");
            while let Some(line) = peer.line() {
                let mut words = line.split_whitespace();
                let tag = words.next().unwrap();
                match words.next().unwrap() {
                    "CAPABILITY" => peer.say("* CAPABILITY IMAP4rev1 IDLE"),
                    "EXAMINE" => {
                        peer.say("* OK [UIDVALIDITY 1] valid");
                        peer.say("* 3 EXISTS");
                    }
                    "IDLE" => {
                        peer.say("+ idling");
                        peer.say("* 3 EXISTS");
                        peer.say("* 4 EXISTS");
                        peer.say("* 4 EXISTS");
                        peer.say("* BYE reconnect");
                        return;
                    }
                    _ => return,
                }
                peer.say(&format!("{tag} OK done"));
            }
        });
        for _ in 0..2 {
            let mut c = Imap::connect(
                "127.0.0.1",
                port,
                "TLS",
                net::pinned_tls(&cert.pem).unwrap(),
            )
            .unwrap();
            let mut signals = vec![];
            assert!(c
                .watch_inbox(|supported| {
                    signals.push(supported);
                    Ok(())
                })
                .is_err());
            assert_eq!(signals, [true, true]);
        }
        let mut c = hostile_server(|_, _| panic!("no IDLE command without capability"));
        let mut signals = vec![];
        c.watch_inbox(|supported| {
            signals.push(supported);
            Ok(())
        })
        .unwrap();
        assert_eq!(signals, [false]);
    }

    #[test]
    fn folder_copy_plan_skips_noselect_and_nonexistent_intermediate_folders() {
        let listed = vec![
            (vec!["\\HasChildren".into()], "/".into(), "Projects".into()),
            (vec!["\\Noselect".into(), "\\HasChildren".into()], "/".into(), "Projects/Archive".into()),
            (vec!["\\HasNoChildren".into()], "/".into(), "Projects/Archive/2025".into()),
            (vec!["\\NonExistent".into()], "/".into(), "Projects/Ghost".into()),
            (vec!["\\HasNoChildren".into()], "/".into(), "Projects/Active".into()),
            (vec!["\\HasNoChildren".into()], "/".into(), "Other".into()),
        ];
        let plan = folder_copy_plan("Projects", "Backup/Projects", "/", &listed);
        assert_eq!(
            plan,
            vec![
                ("Projects".into(), "Backup/Projects".into()),
                ("Projects/Active".into(), "Backup/Projects/Active".into()),
                ("Projects/Archive/2025".into(), "Backup/Projects/Archive/2025".into()),
            ]
        );
    }

    #[test]
    fn partial_fetch_nil_at_exact_mib_boundary_is_eof() {
        let rows = Imap::fetches(&[
            b"1 FETCH (UID 7 BODY[]<1048576> NIL)\r\n".to_vec(),
            b"2 FETCH (UID 8 BODY[]<0> NIL)\r\n".to_vec(),
            b"3 FETCH (UID 9 FLAGS ())\r\n".to_vec(),
        ]).unwrap();
        assert_eq!(rows[&7].body_offset, Some(1 << 20));
        assert_eq!(rows[&7].body.as_deref(), Some(&[][..]));
        assert!(rows[&8].body.is_none());
        assert!(rows[&9].body.is_none());
    }

    #[test]
    fn parses_fetch_lines_with_literals_and_codes() {
        let line = b"1 FETCH (UID 7 FLAGS (\\Seen $Junk) INTERNALDATE \"10-Dec-2026 08:00:00 +0000\" BODY[] {5}\r\nhello)";
        let f = Imap::fetches(&[line.to_vec()]).unwrap();
        assert_eq!(f[&7].flags.as_deref().unwrap(), ["\\Seen", "$Junk"]);
        assert_eq!(f[&7].body.as_deref(), Some(&b"hello"[..]));
        assert_eq!(received(&f[&7]).to_rfc3339(), "2026-12-10T08:00:00+00:00");
        // A UID alone confirms no flags; "FLAGS ()" confirms there are none.
        let g = Imap::fetches(&[
            b"1 FETCH (UID 7)".to_vec(),
            b"2 FETCH (UID 8 FLAGS () X-GM-LABELS ())".to_vec(),
            b"3 FETCH (UID 9 FLAGS (\\Seen) X-GM-LABELS (\\Inbox \\Junk))".to_vec(),
        ])
        .unwrap();
        assert_eq!(g[&7].flags, None);
        assert_eq!(g[&7].gmail_labels, None);
        assert_eq!(g[&8].flags.as_deref(), Some(&[][..]));
        assert_eq!(g[&8].gmail_labels.as_deref(), Some(&[][..]));
        assert_eq!(g[&9].gmail_labels.as_deref().unwrap(), ["\\Inbox", "\\Junk"]);
        let items = Parser::new(br#"LIST (\HasNoChildren \Sent) "/" {4}
Sent"#).all().unwrap();
        assert_eq!(items[3], Item::Str(b"Sent".to_vec()));
        assert_eq!(code("[COPYUID 9 7 12] Done", "COPYUID").as_deref(), Some("9 7 12"));
        assert_eq!(code("OK [PERMANENTFLAGS (\\Seen \\*)] Ok", "PERMANENTFLAGS").as_deref(), Some("(\\Seen \\*)"));
    }
    /// A server that answers the sign-in, then runs `hostile` for anything else.
    fn hostile_server(hostile: impl Fn(&mut super::super::fixtures::Conn, &str) + Send + Sync + 'static) -> Imap {
        let cert = super::super::fixtures::cert();
        let port = super::super::fixtures::serve(cert.server.clone(), true, move |mut c| {
            c.say("* OK hostile test IMAP");
            while let Some(line) = c.line() {
                let mut words = line.trim().split(' ');
                let (tag, command) = (words.next().unwrap_or("").to_owned(), words.next().unwrap_or(""));
                if command == "CAPABILITY" {
                    c.say("* CAPABILITY IMAP4rev1");
                    c.say(&format!("{tag} OK done"));
                } else {
                    hostile(&mut c, &tag);
                    return;
                }
            }
        });
        Imap::connect("127.0.0.1", port, "TLS", net::pinned_tls(&cert.pem).unwrap()).unwrap()
    }
    #[test]
    fn a_hostile_server_cannot_fill_the_memory() {
        let start = std::time::Instant::now();
        // A folder name of 64 MiB is refused as soon as it is announced.
        let mut c = hostile_server(|c, _| {
            c.say("* LIST () \"/\" {67108864}");
            while c.line().is_some() {}
        });
        assert!(c.list().err().unwrap().to_string().contains("too large"));
        assert!(c.is_poisoned());
        // One announced for a message and never sent ends with the connection.
        let mut c = hostile_server(|c, _| {
            c.say("* 1 FETCH (UID 1 BODY[] {209715200}");
            c.send(b"short");
            c.close_tls();
        });
        assert!(c.fetch(&[1], "(BODY.PEEK[])").is_err());
        assert!(c.is_poisoned());
        // So is a whole message no one asked for.
        let mut c = hostile_server(|c, _| {
            c.say("* 1 FETCH (UID 1 BODY[] {209715200}");
            while c.line().is_some() {}
        });
        assert!(c.fetch(&[1], "(FLAGS)").err().unwrap().to_string().contains("too large"));
        // Lines without end: the total is bounded, not just each one.
        let mut c = hostile_server(|c, _| {
            let lines = "* x\r\n".repeat(10_000);
            for _ in 0..200 {
                c.send(lines.as_bytes());
            }
        });
        assert!(c.list().err().unwrap().to_string().contains("too large"));
        assert!(c.is_poisoned());
        assert!(start.elapsed() < std::time::Duration::from_secs(30), "{:?}", start.elapsed());
    }
    #[test]
    fn only_a_command_for_whole_messages_gets_the_largest_answer() {
        let limits = |command: &str| Imap::limits(&[Arg::Raw(command)]);
        assert_eq!(limits("UID FETCH 1,2 (BODY.PEEK[] FLAGS INTERNALDATE)"), (MAX_RESPONSE, MAX_RESPONSE));
        assert_eq!(limits("UID FETCH 1 (BODY.PEEK[]<0.262144> FLAGS)"), (MAX_ANSWER, MAX_ANSWER));
        assert_eq!(limits("UID FETCH 1 (BODY.PEEK[HEADER])"), (MAX_ANSWER, MAX_ANSWER));
        for command in ["LIST", "UID SEARCH 1:64", "CAPABILITY", "EXAMINE"] {
            assert_eq!(limits(command), (MAX_SHORT, MAX_ANSWER), "{command}");
        }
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
    #[test]
    fn write_str_handles_untagged_before_continuation_and_tagged_rejection_without_desync() {
        let cert = super::super::fixtures::cert();
        let port = super::super::fixtures::serve(cert.server.clone(), true, move |mut c| {
            c.say("* OK literal test IMAP");
            while let Some(line) = c.line() {
                let parts: Vec<&str> = line.trim().splitn(3, ' ').collect();
                let (tag, cmd, rest) = (parts[0], parts.get(1).copied().unwrap_or(""), parts.get(2).copied().unwrap_or(""));
                match cmd {
                    "CAPABILITY" => {
                        c.say("* CAPABILITY IMAP4rev1");
                        c.say(&format!("{tag} OK done"));
                    }
                    "NOOP" => c.say(&format!("{tag} OK noop")),
                    "ECHO" => {
                        // Expects a synchronizing literal {N}.
                        let n: usize = rest.trim_matches(['{', '}']).parse().unwrap();
                        // Send an untagged line BEFORE `+` continuation (allowed by RFC 3501).
                        c.say("* 5 EXISTS");
                        c.say("+ Ready for literal");
                        let payload = c.read_exact(n);
                        let _crlf = c.line();
                        c.say(&format!("* ECHOED {}", payload.len()));
                        c.say(&format!("{tag} OK echoed"));
                    }
                    "REJECT" => {
                        // Rejects the synchronizing literal cleanly with a tagged NO.
                        c.say(&format!("{tag} NO [TOOBIG] Literal rejected"));
                    }
                    "GARBAGE" => {
                        // Protocol violation: neither untagged, continuation, nor our tag.
                        c.say("WRONG_TAG BAD desync");
                    }
                    _ => c.say(&format!("{tag} OK")),
                }
            }
        });
        let tls = net::pinned_tls(&cert.pem).unwrap();
        let mut imap = Imap::connect("127.0.0.1", port, "TLS", tls).unwrap();
        // Non-ASCII triggers a synchronizing literal.
        let non_ascii = "héllo".as_bytes();
        let r = imap.command(&[Arg::Raw("ECHO"), Arg::Str(non_ascii)]).unwrap();
        assert!(r.untagged.iter().any(|l| l == b"5 EXISTS"), "kept untagged before +");
        assert!(r.untagged.iter().any(|l| l == format!("ECHOED {}", non_ascii.len()).as_bytes()));
        // Next command stays in sync.
        assert_eq!(imap.command(&[Arg::Raw("NOOP")]).unwrap().text, "noop");
        // Tagged rejection of a literal returns a structured No and keeps the wire in sync.
        let err = imap.command(&[Arg::Raw("REJECT"), Arg::Str(non_ascii)]).err().unwrap();
        assert_eq!(no_of(err.as_ref()).map(|n| n.code.as_str()), Some("TOOBIG"));
        assert_eq!(imap.command(&[Arg::Raw("NOOP")]).unwrap().text, "noop");
        // Unexpected non-tagged reply poisons the connection so shifted replies can't be read.
        assert!(!imap.is_poisoned());
        assert!(imap.command(&[Arg::Raw("GARBAGE"), Arg::Str(non_ascii)]).is_err());
        assert!(imap.is_poisoned());
        let follow = imap.command(&[Arg::Raw("NOOP")]).err().unwrap();
        assert!(follow.to_string().contains("synchronization"), "{follow}");
    }

    #[test]
    fn imap_protocol_desync_in_write_str_and_command_poisons_connection() {
        let cert = super::super::fixtures::cert();
        for (case, reply_fn) in [
            ("write_str tagged OK", "OK_LITERAL"),
            ("command unexpected plus", "PLUS_CMD"),
            ("command unexpected garbage", "GARBAGE_CMD"),
        ] {
            let mode = reply_fn.to_owned();
            let port = super::super::fixtures::serve(cert.server.clone(), true, move |mut c| {
                c.say("* OK desync test IMAP");
                while let Some(line) = c.line() {
                    let parts: Vec<&str> = line.trim().splitn(3, ' ').collect();
                    let (tag, cmd) = (parts[0], parts.get(1).copied().unwrap_or(""));
                    match cmd {
                        "CAPABILITY" => {
                            c.say("* CAPABILITY IMAP4rev1");
                            c.say(&format!("{tag} OK done"));
                        }
                        "TRIGGER" => match mode.as_str() {
                            // Tagged OK instead of + or NO/BAD when expecting literal continuation.
                            "OK_LITERAL" => c.say(&format!("{tag} OK unexpected")),
                            // Unexpected + continuation after a non-literal command.
                            "PLUS_CMD" => c.say("+ unexpected continuation"),
                            // Non-* / non-tag garbage line.
                            "GARBAGE_CMD" => c.say("WRONG_TAG OK shifted"),
                            _ => {}
                        },
                        _ => c.say(&format!("{tag} OK")),
                    }
                }
            });
            let tls = net::pinned_tls(&cert.pem).unwrap();
            let mut imap = Imap::connect("127.0.0.1", port, "TLS", tls).unwrap();
            let res = if reply_fn == "OK_LITERAL" {
                imap.command(&[Arg::Raw("TRIGGER"), Arg::Str("héllo".as_bytes())])
            } else {
                imap.command(&[Arg::Raw("TRIGGER")])
            };
            assert!(res.is_err(), "{case}: must fail immediately instead of looping");
            assert!(imap.is_poisoned(), "{case}: must poison connection");
        }
    }

    #[test]
    fn imap_read_line_does_not_desync_on_braces_in_continuation_or_status_lines() {
        // Unit checks on trailing_literal and can_have_literal helpers.
        assert!(!Imap::can_have_literal(b"+ Ready {5}"));
        assert!(!Imap::can_have_literal(b"b1 NO [TOOBIG] Literal {999}"));
        assert!(!Imap::can_have_literal(b"* OK Welcome {10}"));
        assert!(!Imap::can_have_literal(b"* BYE Closing {1}"));
        assert!(Imap::can_have_literal(b"* 1 FETCH (BODY[] {5}"));
        assert!(Imap::can_have_literal(b"* LIST () \"/\" {5}"));
        assert_eq!(Imap::trailing_literal(b"* 1 FETCH (BODY[] {5}"), Some(5));
        assert_eq!(Imap::trailing_literal(b"* 1 FETCH ({0}"), Some(0));
        assert_eq!(Imap::trailing_literal(b"* 1 FETCH (BODY[] {5+}"), Some(5));
        assert_eq!(Imap::trailing_literal(b"* 1 FETCH (BODY[] {+5}"), None);
        assert_eq!(Imap::trailing_literal(b"* 1 FETCH (BODY[] {5++}"), None);
        assert_eq!(Imap::trailing_literal(b"* 1 FETCH (BODY[] foo{5}"), None);

        // End-to-end wire check: greeting, `+` continuation, and tagged NO all
        // ending with `{N}` must not trigger literal reads or desync the stream.
        let cert = super::super::fixtures::cert();
        let port = super::super::fixtures::serve(cert.server.clone(), true, move |mut c| {
            c.say("* OK Welcome {42}");
            while let Some(line) = c.line() {
                let parts: Vec<&str> = line.trim().splitn(3, ' ').collect();
                let (tag, cmd, rest) = (parts[0], parts.get(1).copied().unwrap_or(""), parts.get(2).copied().unwrap_or(""));
                match cmd {
                    "CAPABILITY" => {
                        c.say("* CAPABILITY IMAP4rev1");
                        c.say(&format!("{tag} OK done {{7}}"));
                    }
                    "ECHO" => {
                        let n: usize = rest.trim_matches(['{', '}']).parse().unwrap();
                        c.say("* OK [ALERT] Notice {9}");
                        c.say("+ Ready for literal {5}");
                        let payload = c.read_exact(n);
                        let _crlf = c.line();
                        // Untagged data line with TWO literals (including {0}) still works!
                        c.say(&format!("* 1 FETCH (BODY[1] {{{}}}\r\n{} BODY[2] {{0}}\r\n)", payload.len(), String::from_utf8_lossy(&payload)));
                        c.say(&format!("{tag} OK echoed {{3}}"));
                    }
                    "REJECT" => {
                        c.say(&format!("{tag} NO [TOOBIG] Literal {{999}}"));
                    }
                    "NOOP" => c.say(&format!("{tag} OK noop {{1}}")),
                    _ => c.say(&format!("{tag} OK")),
                }
            }
        });
        let tls = net::pinned_tls(&cert.pem).unwrap();
        let mut imap = Imap::connect("127.0.0.1", port, "TLS", tls).unwrap();
        let non_ascii = "héllo".as_bytes();
        let r = imap.command(&[Arg::Raw("ECHO"), Arg::Str(non_ascii)]).unwrap();
        assert_eq!(r.text, "echoed {3}");
        let fetched = r.untagged.iter().find(|l| l.starts_with(b"1 FETCH")).unwrap();
        let parsed = Parser::new(fetched).all().unwrap();
        assert_eq!(parsed.len(), 3, "two-literal FETCH parsed cleanly: {parsed:?}");
        let err = imap.command(&[Arg::Raw("REJECT"), Arg::Str(non_ascii)]).err().unwrap();
        assert_eq!(no_of(err.as_ref()).map(|n| n.code.as_str()), Some("TOOBIG"));
        assert!(!imap.is_poisoned(), "clean rejection with trailing {{999}} must not poison");
        assert_eq!(imap.command(&[Arg::Raw("NOOP")]).unwrap().text, "noop {1}");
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
pub(crate) fn folder_batch(config: &Value, c: &mut Imap, items: &[Value]) -> Result<Vec<Value>> {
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
                if no_of(e.as_ref()).is_some()
                    && !c.list()?.iter().any(|(_, _, name)| name == &source) =>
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
    let norm_role = |v: &Value| match val(v, "/role").as_str() {
        "spam" => "junk".to_owned(),
        other => other.to_owned(),
    };
    if norm_role(f) != norm_role(a) {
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
        let r = match c.command(&[Arg::Raw(&format!("UID MOVE {set}")), Arg::Str(encoded.as_bytes())]) {
            Ok(r) => r,
            Err(e) => {
                let Some(no) = no_of(e.as_ref()) else {
                    return Err(e);
                };
                // Only definitively non-executed refusals (allowlisted codes with no
                // COPYUID/EXPUNGE/VANISHED evidence) may be verified and settled as
                // refused; any ambiguous refusal or partial-execution evidence goes to review.
                let any_definitive = ids.iter().any(|&id| no.move_definitely_not_executed(id));
                let rows = if any_definitive {
                    c.fetch(&ids, "(UID FLAGS)")?
                } else {
                    BTreeMap::new()
                };
                for id in ids {
                    let seq = &by_uid[&id]["sequence"];
                    if no.move_definitely_not_executed(id) {
                        if let Some(flags) = rows.get(&id).and_then(|row| row.flags.as_ref()) {
                            out.push(json!({
                                "sequence": seq,
                                "refused": true,
                                "folder": source,
                                "isRead": flags.iter().any(|f| f.eq_ignore_ascii_case(r"\Seen")),
                                "error": no.text,
                            }));
                            continue;
                        }
                    }
                    out.push(json!({
                        "sequence": seq,
                        "review": true,
                        "error": if no.has_move_evidence(id) {
                            "Move outcome uncertain. Review Trash."
                        } else {
                            "Server refused the move. Review the source and Trash."
                        },
                    }));
                }
                return Ok(out);
            }
        };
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
        if no_of(e.as_ref()).is_none() { return Err(e); }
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
        Err(e) if no_of(e.as_ref()).is_some() => vec![],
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
