//! Lossless Sieve syntax tree. Tokens retain their source spans, including
//! trivia between tokens. Edits splice only the selected argument or node.
use crate::{store::val, Result};
use serde_json::{json, Value};
use std::ops::Range;
pub const CONSENT: &str = "Reconnect this account to allow Bareed to manage server rules.";
/// A Gmail edit made the updated filter but couldn't remove the old one.
pub const OLD_FILTER_KEPT: &str =
    "Saved the updated Gmail filter, but couldn't remove the old one. Delete the old filter, then refresh.";
pub fn graph_fields(actions: bool) -> &'static [&'static str] {
    if actions {
        &[
            "assignCategories",
            "copyToFolder",
            "delete",
            "forwardAsAttachmentTo",
            "forwardTo",
            "markAsRead",
            "markImportance",
            "moveToFolder",
            "permanentDelete",
            "redirectTo",
            "stopProcessingRules",
        ]
    } else {
        &[
            "bodyContains",
            "bodyOrSubjectContains",
            "categories",
            "fromAddresses",
            "hasAttachments",
            "headerContains",
            "importance",
            "isApprovalRequest",
            "isAutomaticForward",
            "isAutomaticReply",
            "isEncrypted",
            "isMeetingRequest",
            "isMeetingResponse",
            "isNonDeliveryReport",
            "isPermissionControlled",
            "isReadReceipt",
            "isSigned",
            "isVoicemail",
            "messageActionFlag",
            "notSentToMe",
            "recipientContains",
            "senderContains",
            "sensitivity",
            "sentCcMe",
            "sentOnlyToMe",
            "sentToAddresses",
            "sentToMe",
            "sentToOrCcMe",
            "subjectContains",
            "withinSizeRange",
        ]
    }
}
pub fn prefill(m: &Value) -> Value {
    let mut p = json!({});
    if m["from"]["emailAddress"]["address"].is_string() {
        p["fromAddresses"] = json!([m["from"]])
    }
    if m["subject"].is_string() {
        p["subjectContains"] = json!([m["subject"]])
    }
    if let Some(v) = m["listIdValue"]
        .as_str()
        .or_else(|| m["listId"].as_str())
        .or_else(|| {
            m["internetMessageHeaders"]
                .as_array()?
                .iter()
                .find(|h| val(h, "/name").eq_ignore_ascii_case("List-Id"))?["value"]
                .as_str()
        })
    {
        p["headerContains"] = json!([v])
    }
    p
}
/// Returns the message's physical folder ID for local Bareed rules (which can
/// scope to any folder). Server rules run on Inbox only and must not use this.
pub fn prefill_folder(m: &Value) -> String {
    val(m, "/folder")
}
pub const TESTS:&str="environment valid_notify_method notify_method_capability valid_ext_list address header envelope exists size allof anyof not body date currentdate string mailboxexists spamtest virustest duplicate true false hasflag";
pub const ACTIONS:&str="global expire unexpire fileinto redirect discard keep reject ereject vacation addflag setflag removeflag set include return addheader deleteheader notify stop";
pub fn extension(key: &str) -> &str {
    match key {
        "addflag" | "setflag" | "removeflag" | "hasflag" => "imap4flags",
        "set" | "string" => "variables",
        "mailboxexists" | ":create" => "mailbox",
        "currentdate" => "date",
        "addheader" | "deleteheader" => "editheader",
        "notify" | "valid_notify_method" | "notify_method_capability" => "enotify",
        "valid_ext_list" => "extlists",
        "global" => "include",
        "expire" | "unexpire" => "vnd.proton.expire",
        ":seconds" => "vacation-seconds",
        "return" => "include",
        ":copy" => "copy",
        ":regex" => "regex",
        "header" | "address" | "exists" | "size" | "allof" | "anyof" | "not" | "redirect"
        | "discard" | "keep" | "stop" | "true" | "false" | "if" | "elsif" | "else" | "require" => {
            ""
        }
        _ => key,
    }
}
pub fn available(k: &str, caps: &str) -> bool {
    let need = extension(k);
    need.is_empty()
        || caps
            .split_whitespace()
            .any(|v| v.eq_ignore_ascii_case(need))
}
#[derive(Debug, Clone, PartialEq)]
pub struct Node {
    pub key: String,
    pub span: Range<usize>,
    pub depth: usize,
    pub args: Vec<Range<usize>>,
    /// One range per operand. Keep list boundaries even for adjacent lists.
    pub operands: Vec<Range<usize>>,
    pub operand_spans: Vec<Range<usize>>,
    pub advanced: bool,
    pub children: Vec<usize>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    pub source: String,
    pub nodes: Vec<Node>,
    pub roots: Vec<usize>,
}
pub fn number(s: &str) -> Option<u64> {
    let (digits, factor) = match s.as_bytes().last()?.to_ascii_lowercase() {
        b'k' => (&s[..s.len() - 1], 1024),
        b'm' => (&s[..s.len() - 1], 1 << 20),
        b'g' => (&s[..s.len() - 1], 1 << 30),
        _ => (s, 1),
    };
    if !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse::<u64>().ok()?.checked_mul(factor)
}
pub fn text_literal(s: &str) -> String {
    let mut out = String::from("text:\r\n");
    for line in s.replace("\r\n", "\n").replace('\r', "\n").split('\n') {
        if line.starts_with('.') {
            out.push('.')
        }
        out.push_str(line);
        out.push_str("\r\n");
    }
    out.push_str(".\r\n");
    out
}
pub fn quote(s: &str) -> String {
    if s.contains(['\r', '\n']) {
        return text_literal(s);
    }
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}
pub fn decode(s: &str) -> String {
    if let Some(inner) = s.strip_prefix('"').and_then(|s| s.strip_suffix('"')) {
        let mut chars = inner.chars();
        let mut out = String::new();
        while let Some(c) = chars.next() {
            out.push(if c == '\\' {
                chars.next().unwrap_or('\\')
            } else {
                c
            });
        }
        out
    } else if s.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("text:")) {
        let body = s.split_once('\n').map_or("", |(_, v)| v);
        let body = body
            .strip_suffix(".\r\n")
            .or_else(|| body.strip_suffix(".\n"))
            .unwrap_or(body);
        let body = body
            .strip_suffix("\r\n")
            .or_else(|| body.strip_suffix('\n'))
            .unwrap_or(body);
        body.split_inclusive('\n')
            .map(|line| {
                if line.starts_with("..") {
                    &line[1..]
                } else {
                    line
                }
            })
            .collect()
    } else {
        s.to_string()
    }
}
/// Parse a single RFC 5228 section 2.4.2.4 `${hex:...}` or `${unicode:...}`
/// body (the substring strictly between `${` and `}`).
/// Returns `Ok(Some(decoded))` if valid UTF-8, `Ok(None)` if not an encoded-
/// character token (left literal per RFC 5228), or `Err(())` if valid `${hex:...}`
/// decodes to non-UTF-8 octets.
pub fn decode_encoded_token(inner: &str) -> std::result::Result<Option<String>, ()> {
    let Some((kind, body)) = inner.split_once(':') else {
        return Ok(None);
    };
    if kind.eq_ignore_ascii_case("hex") {
        let mut bytes = Vec::new();
        for tok in body.split_ascii_whitespace() {
            if tok.len() != 2 || !tok.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Ok(None);
            }
            bytes.push(u8::from_str_radix(tok, 16).map_err(|_| ())?);
        }
        if bytes.is_empty() {
            return Ok(None);
        }
        return String::from_utf8(bytes).map(Some).map_err(|_| ());
    }
    if kind.eq_ignore_ascii_case("unicode") {
        let mut out = String::new();
        for tok in body.split_ascii_whitespace() {
            if tok.is_empty() || tok.len() > 6 || !tok.bytes().all(|b| b.is_ascii_hexdigit()) {
                return Ok(None);
            }
            let code = u32::from_str_radix(tok, 16).map_err(|_| ())?;
            let Some(ch) = char::from_u32(code) else {
                return Ok(None);
            };
            out.push(ch);
        }
        if out.is_empty() {
            return Ok(None);
        }
        return Ok(Some(out));
    }
    Ok(None)
}
/// True if `inner` (between `${` and `}`) is a syntactically valid RFC 5228
/// `${hex:...}` or `${unicode:...}` encoded-character sequence.
pub fn is_encoded_character(inner: &str) -> bool {
    !matches!(decode_encoded_token(inner), Ok(None))
}
/// Decode RFC 5228 section 2.4.2.4 encoded characters in `s`.
/// Returns `None` if a valid `${hex:...}` produces non-UTF-8 octets.
pub fn decode_encoded_characters(s: &str) -> Option<String> {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    while let Some((left, right)) = rest.split_once("${") {
        out.push_str(left);
        let Some((inner, tail)) = right.split_once('}') else {
            out.push_str("${");
            out.push_str(right);
            return Some(out);
        };
        match decode_encoded_token(inner) {
            Ok(Some(decoded)) => {
                out.push_str(&decoded);
                rest = tail;
            }
            Ok(None) => {
                out.push_str("${");
                rest = right;
            }
            Err(()) => return None,
        }
    }
    out.push_str(rest);
    Some(out)
}
/// Apply the same RFC 2047 decoder to MIME, Graph and older cached raw fields.
pub fn decode_header(raw: &str) -> String {
    let unfolded = raw.trim().replace("\r\n", "").replace('\n', "");
    if !unfolded.contains("=?") {
        return unfolded;
    }
    let input = format!("{unfolded}\n");
    mail_parser::parsers::MessageStream::new(input.as_bytes())
        .parse_unstructured()
        .as_text()
        .unwrap_or(&unfolded)
        .to_string()
}
fn lex(s: &str) -> Result<Vec<Range<usize>>> {
    let b = s.as_bytes();
    let mut i = 0;
    let mut out = vec![];
    while i < b.len() {
        let start = i;
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b[i] == b'#' {
            i += s[i..].find('\n').unwrap_or(b.len() - i);
            continue;
        }
        if s[i..].starts_with("/*") {
            i += 4 + s[i + 2..].find("*/").ok_or("Unclosed comment")?;
            continue;
        }
        if s[i..]
            .get(..5)
            .is_some_and(|t| t.eq_ignore_ascii_case("text:"))
        {
            i += s[i..].find('\n').ok_or("Missing text body")? + 1;
            loop {
                let end = i + s[i..].find('\n').ok_or("Missing dot after text")?;
                let done = s[i..end].trim_end_matches('\r') == ".";
                i = end + 1;
                if done {
                    break;
                }
            }
        } else if b[i] == b'"' {
            i += 1;
            loop {
                match b.get(i) {
                    Some(b'"') => {
                        i += 1;
                        break;
                    }
                    Some(b'\\') => i += 2,
                    None => return Err("Unclosed quoted string".into()),
                    _ => i += 1,
                }
            }
        } else if b"{}[](),;".contains(&b[i]) {
            i += 1
        } else {
            while i < b.len() && !b[i].is_ascii_whitespace() && !b"{}[](),;#\"/".contains(&b[i]) {
                i += 1
            }
            if i == start {
                return Err("Unexpected Sieve character".into());
            }
        }
        out.push(start..i);
        if out.len() > 100000 {
            return Err("Too many Sieve tokens".into());
        }
    }
    Ok(out)
}
/// A highlighted readback adjacent to the advanced node's inline input.
/// Escape all provider text before applying local emphasis.
pub fn highlight(source: &str) -> slint::StyledText {
    let fallback = || slint::StyledText::from_plain_text(source);
    let Ok(tokens) = lex(source) else {
        return fallback();
    };
    let mut md = String::new();
    let escape = |s: &str| {
        s.chars()
            .flat_map(|c| {
                [c.is_ascii_punctuation().then_some('\\'), Some(c)]
                    .into_iter()
                    .flatten()
            })
            .collect::<String>()
    };
    let mut last = 0;
    for span in tokens {
        md.push_str(&escape(&source[last..span.start]));
        let word = &source[span.clone()];
        let mark = if word.starts_with(':') {
            "*"
        } else if word.starts_with(|c: char| c.is_ascii_alphabetic()) {
            "**"
        } else {
            ""
        };
        md.push_str(mark);
        md.push_str(&escape(word));
        md.push_str(mark);
        last = span.end;
    }
    md.push_str(&escape(&source[last..]));
    slint::StyledText::from_markdown(&md).unwrap_or_else(|_| fallback())
}
pub fn tokens(s: &str) -> Result<Vec<Range<usize>>> {
    lex(s)
}
/// The script with each `fileinto` that files into a folder of `names`
/// (old name to new) filing into the new name instead; `None` when no
/// `fileinto` names one. Only those strings change, byte for byte.
pub fn rename_fileinto(script: &str, names: &[(String, String)]) -> Option<String> {
    let t = lex(script).ok()?;
    let text = |i: usize| &script[t[i].clone()];
    let mut edits = vec![];
    let mut i = 0;
    while i < t.len() {
        if !text(i).eq_ignore_ascii_case("fileinto") {
            i += 1;
            continue;
        }
        i += 1;
        let mut mailbox = None;
        while i < t.len() && text(i) != ";" {
            let tok = text(i);
            if [":flags", ":mailboxid", ":specialuse"].iter().any(|tag| tok.eq_ignore_ascii_case(tag)) {
                // The tag's own argument: a string or a list of them.
                i += 1;
                if i < t.len() && text(i) == "[" {
                    while i < t.len() && text(i) != "]" {
                        i += 1;
                    }
                }
            } else if tok.starts_with('"') {
                mailbox = Some(i);
            }
            i += 1;
        }
        if let Some(m) = mailbox {
            let name = decode(text(m));
            if let Some((_, new)) = names.iter().find(|(old, _)| *old == name) {
                edits.push((t[m].clone(), quote(new)));
            }
        }
    }
    if edits.is_empty() {
        return None;
    }
    let mut out = script.to_owned();
    for (range, new) in edits.into_iter().rev() {
        out.replace_range(range, &new);
    }
    Some(out)
}
pub fn separator(s: &str) -> Result<usize> {
    lex(s)?
        .into_iter()
        .find(|r| &s[r.clone()] == ",")
        .map(|r| r.start)
        .ok_or_else(|| "Missing condition separator".into())
}
struct Parser<'a> {
    s: &'a str,
    t: Vec<Range<usize>>,
    i: usize,
    nodes: Vec<Node>,
}
impl Parser<'_> {
    fn peek(&self) -> &str {
        self.t.get(self.i).map_or("", |r| &self.s[r.clone()])
    }
    fn eat(&mut self, k: &str) -> bool {
        if self.peek() == k {
            self.i += 1;
            true
        } else {
            false
        }
    }
    fn expect(&mut self, k: &str) -> Result<()> {
        if !self.eat(k) {
            let line = self.s[..self.t.get(self.i).map_or(self.s.len(), |r| r.start)]
                .lines()
                .count()
                .max(1);
            return Err(crate::i18n::tr_fmt("Expected {} at line {}", &[&k, &line]).into());
        }
        Ok(())
    }
    fn node(&mut self, d: usize, test: bool) -> Result<usize> {
        if d > 64 {
            return Err("Sieve nesting too deep".into());
        }
        let key = self.peek().to_ascii_lowercase();
        if !key.starts_with(|c: char| c.is_ascii_alphabetic()) {
            return Err("Expected a Sieve command or test".into());
        }
        let idx = self.nodes.len();
        let start = self.t[self.i].start;
        self.i += 1;
        let advanced = !(if test { TESTS } else { ACTIONS })
            .split_whitespace()
            .any(|k| k == key)
            && !matches!(key.as_str(), "require" | "if" | "elsif" | "else");
        self.nodes.push(Node {
            key: key.clone(),
            span: start..start,
            depth: d,
            args: vec![],
            operands: vec![],
            operand_spans: vec![],
            children: vec![],
            advanced,
        });
        let mut children = vec![];
        let mut args = vec![];
        if matches!(key.as_str(), "if" | "elsif" | "not") {
            children.push(self.node(d + 1, true)?)
        } else if key != "else" {
            while !matches!(self.peek(), "" | ";" | "{" | "}" | "," | ")" | "(") {
                let start = args.len();
                let operand_start = self.t[self.i].start;
                if self.eat("[") {
                    loop {
                        if matches!(self.peek(), "" | "," | "]") {
                            return Err("Missing string in list".into());
                        }
                        args.push(self.t[self.i].clone());
                        self.i += 1;
                        if !self.eat(",") {
                            break;
                        }
                    }
                    self.expect("]")?;
                } else {
                    args.push(self.t[self.i].clone());
                    self.i += 1
                }
                self.nodes[idx].operands.push(start..args.len());
                self.nodes[idx]
                    .operand_spans
                    .push(operand_start..self.t[self.i - 1].end);
            }
            if self.eat("(") {
                loop {
                    children.push(self.node(d + 1, true)?);
                    if !self.eat(",") {
                        break;
                    }
                }
                self.expect(")")?
            }
        }
        if !test {
            if matches!(key.as_str(), "if" | "elsif" | "else") && self.peek() != "{" {
                return Err("Missing condition block".into());
            }
            if self.eat("{") {
                while !self.eat("}") {
                    children.push(self.node(d + 1, false)?)
                }
            } else {
                self.expect(";")?
            }
        }
        let n = &mut self.nodes[idx];
        n.children = children;
        n.args = args;
        n.span.end = self.t[self.i - 1].end;
        Ok(idx)
    }
}
impl Script {
    pub fn parse(s: &str) -> Result<Self> {
        let mut p = Parser {
            s,
            t: lex(s)?,
            i: 0,
            nodes: vec![],
        };
        let mut roots = vec![];
        while p.i < p.t.len() {
            roots.push(p.node(0, false)?)
        }
        // An else/elsif must immediately follow an if or elsif in the same
        // command list. Comments and whitespace have already been tokenized.
        for group in std::iter::once(&roots).chain(p.nodes.iter().map(|n| &n.children)) {
            let mut branch = false;
            for &id in group {
                let key = p.nodes[id].key.as_str();
                if matches!(key, "else" | "elsif") && !branch {
                    return Err("Invalid branch position".into());
                }
                branch = matches!(key, "if" | "elsif");
            }
        }
        Ok(Self {
            source: s.into(),
            nodes: p.nodes,
            roots,
        })
    }
    pub fn advanced(&self) -> usize {
        self.nodes.iter().filter(|n| n.advanced).count()
    }
    pub fn args(&self, n: &Node) -> Vec<String> {
        n.args
            .iter()
            .map(|r| decode(&self.source[r.clone()]))
            .collect()
    }
    pub fn required(&self) -> Vec<String> {
        self.nodes
            .iter()
            .filter(|n| n.key == "require")
            .flat_map(|n| self.args(n))
            .collect()
    }
}
fn contains(s: &str, q: &str) -> bool {
    s.to_lowercase().contains(&q.to_lowercase())
}
fn graph_match(c: &Value, m: &Value, any: bool) -> std::result::Result<bool, &'static str> {
    let mut pending = Ok(!any);
    let from = val(m, "/from/emailAddress/address");
    let subject = val(m, "/subject");
    let body = m["body"]["content"].as_str();
    let mailbox = val(m, "/ruleMailbox");
    let to = evaluate::headers(m, "To")
        .iter()
        .flat_map(|s| evaluate::addresses(s, ":all"))
        .collect::<Vec<_>>();
    let cc = evaluate::headers(m, "Cc")
        .iter()
        .flat_map(|s| evaluate::addresses(s, ":all"))
        .collect::<Vec<_>>();
    let to_me = to.iter().any(|x| x.eq_ignore_ascii_case(&mailbox));
    let cc_me = cc.iter().any(|x| x.eq_ignore_ascii_case(&mailbox));
    let has = |header: &str, value: &str| {
        evaluate::headers(m, header)
            .iter()
            .any(|s| contains(s, value))
    };
    for (k, v) in c.as_object().into_iter().flatten() {
        if v.is_null() || v == false || v.as_array().is_some_and(Vec::is_empty) {
            continue;
        }
        let find = |s: &str| {
            v.as_array()
                .is_some_and(|a| a.iter().any(|x| x.as_str().is_some_and(|q| contains(s, q))))
        };
        let result = match k.as_str() {
            "subjectContains" => find(&subject),
            "senderContains" => find(&from) || find(&val(m, "/sender/emailAddress/address")),
            "bodyOrSubjectContains" if find(&subject) => true,
            "bodyContains" | "bodyOrSubjectContains" => match body {
                Some(s) => find(s),
                None => {
                    pending = Err("body");
                    continue;
                }
            },
            "fromAddresses" => v
                .as_array()
                .into_iter()
                .flatten()
                .any(|x| val(x, "/emailAddress/address").eq_ignore_ascii_case(&from)),
            "sentToAddresses" => v.as_array().into_iter().flatten().any(|x| {
                to.iter()
                    .chain(&cc)
                    .any(|r| val(x, "/emailAddress/address").eq_ignore_ascii_case(r))
            }),
            "recipientContains" => to.iter().chain(&cc).any(|r| find(r)),
            "sentToMe" | "sentCcMe" | "sentOnlyToMe" | "sentToOrCcMe" | "notSentToMe"
                if mailbox.is_empty() =>
            {
                pending = Err("server");
                continue;
            }
            "sentToMe" => to_me,
            "sentCcMe" => cc_me,
            "sentOnlyToMe" => to_me && to.len() == 1 && cc.is_empty(),
            "sentToOrCcMe" => to_me || cc_me,
            "notSentToMe" => !to_me,
            "headerContains" if !m["internetMessageHeaders"].is_array() => {
                pending = Err("server");
                continue;
            }
            "headerContains" => m["internetMessageHeaders"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|h| {
                    find(&format!(
                        "{}: {}",
                        val(h, "/name"),
                        decode_header(&val(h, "/value"))
                    ))
                }),
            "categories" => m[k]
                .as_array()
                .into_iter()
                .flatten()
                .any(|x| v.as_array().is_some_and(|a| a.contains(x))),
            "withinSizeRange" => {
                let Some(size) = m["size"].as_u64() else {
                    pending = Err("server");
                    continue;
                };
                let kb = size.div_ceil(1024);
                kb >= v["minimumSize"].as_u64().unwrap_or(0)
                    && kb <= v["maximumSize"].as_u64().unwrap_or(u64::MAX)
            }
            "importance" | "sensitivity" => {
                let Some(actual) = m[k].as_str() else {
                    pending = Err("server");
                    continue;
                };
                v.as_str()
                    .is_some_and(|wanted| actual.eq_ignore_ascii_case(wanted))
            }
            "messageActionFlag" => {
                let wanted = v.as_str().unwrap_or_default();
                let xflag = evaluate::headers(m, "X-Message-Flag");
                if wanted.eq_ignore_ascii_case("any") {
                    if m["messageActionFlag"]
                        .as_str()
                        .is_some_and(|s| !s.is_empty() && !s.eq_ignore_ascii_case("none"))
                        || m["flag"]["flagStatus"] == "flagged"
                        || m["flagged"] == true
                        || xflag.iter().any(|s| !s.trim().is_empty())
                    {
                        true
                    } else if m["messageActionFlag"].is_string()
                        || m["flag"]["flagStatus"].is_string()
                        || m["flagged"].is_boolean()
                        || m["internetMessageHeaders"].is_array()
                    {
                        false
                    } else {
                        pending = Err("server");
                        continue;
                    }
                } else if let Some(actual) = m["messageActionFlag"].as_str() {
                    actual.eq_ignore_ascii_case(wanted)
                } else if !xflag.is_empty() {
                    has("X-Message-Flag", wanted)
                } else {
                    pending = Err("server");
                    continue;
                }
            }
            _ if !m[k].is_null() => m[k] == *v,
            _ if k.starts_with("is")
                && !m["internetMessageHeaders"].is_array()
                && !m["ruleHeaders"].is_array() =>
            {
                pending = Err("server");
                continue;
            }

            "isAutomaticReply" => has("Auto-Submitted", "auto-replied") || has("X-Autoreply", ""),
            "isAutomaticForward" => {
                has("X-MS-Exchange-Organization-AutoForwarded", "true") || has("X-Forwarded-To", "")
            }
            "isEncrypted" => {
                has("Content-Type", "multipart/encrypted") || has("Content-Type", "enveloped-data")
            }
            "isSigned" => {
                has("Content-Type", "multipart/signed") || has("Content-Type", "signed-data")
            }
            "isMeetingRequest" => {
                has("Content-Type", "method=request") || m["meetingMessageType"] == "meetingRequest"
            }
            "isMeetingResponse" => {
                has("Content-Type", "method=reply")
                    || matches!(
                        m["meetingMessageType"].as_str(),
                        Some("meetingAccepted" | "meetingTentativelyAccepted" | "meetingDeclined")
                    )
            }
            "isReadReceipt" => has("Content-Type", "disposition-notification"),
            "isNonDeliveryReport" => has("Content-Type", "delivery-status"),
            "isVoicemail" => {
                has("Content-Class", "voicemail") || has("X-VoiceMessage-Duration", "")
            }
            "isApprovalRequest" => has("X-MS-Exchange-Organization-Approval-Requestor", ""),
            "isPermissionControlled" => has("Content-Class", "rpmsg"),
            "hasAttachments" if m["attachments"].is_array() => {
                m["attachments"].as_array().is_some_and(|a| !a.is_empty())
            }
            "hasAttachments" => {
                pending = Err("server");
                continue;
            }
            _ => {
                pending = Err("unsupported");
                continue;
            }
        };
        // Positive evidence can establish a message type, but missing
        // provider metadata is insufficient to exclude it.
        if !result && k.starts_with("is") && m[k].is_null() {
            pending = Err("server");
            continue;
        }
        if result == any {
            return Ok(any);
        }
    }
    pending
}
mod evaluate;
pub mod linked;
pub mod to_local;
pub use evaluate::Evaluator;
#[cfg(test)]
pub use evaluate::outcome;
#[cfg(test)]
pub fn preview(rule: &Value, m: &Value) -> Option<bool> {
    outcome(rule, m).ok()
}
#[cfg(test)]
mod folder_rename_tests {
    #[test]
    fn fileinto_follows_a_renamed_folder_and_keeps_the_rest() {
        let names = vec![("Projects".to_owned(), "Work/Projects".to_owned())];
        let script = "require [\"fileinto\", \"imap4flags\"];\n# Projects stay\nif header :contains \"subject\" \"Projects\" {\n  fileinto :flags [\"\\\\Seen\"] \"Projects\";\n}\nfileinto \"Other\";\n";
        let out = super::rename_fileinto(script, &names).unwrap();
        assert_eq!(out, script.replace("[\"\\\\Seen\"] \"Projects\"", "[\"\\\\Seen\"] \"Work/Projects\""));
        assert!(super::rename_fileinto(&out, &names).is_none());
        assert!(super::rename_fileinto("fileinto :mailboxid \"Projects\" \"Inbox\";", &names).is_none());
    }
}
