//! Lossless Sieve syntax tree. Tokens retain their source spans, including
//! trivia between tokens. Edits splice only the selected argument or node.
use crate::{store::val, Result};
use serde_json::{json, Value};
use std::ops::Range;
pub const CONSENT: &str = "Reconnect this account to allow Bareed to manage server rules.";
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
pub const TESTS:&str="address header envelope exists size allof anyof not body date currentdate string mailboxexists spamtest virustest duplicate true false hasflag";
pub const ACTIONS:&str="fileinto redirect discard keep reject ereject vacation addflag setflag removeflag set include return addheader deleteheader notify stop";
pub fn extension(key: &str) -> &str {
    match key {
        "addflag" | "setflag" | "removeflag" | "hasflag" => "imap4flags",
        "set" | "string" => "variables",
        "mailboxexists" | ":create" => "mailbox",
        "currentdate" => "date",
        "addheader" | "deleteheader" => "editheader",
        "notify" => "enotify",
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
    pub advanced: bool,
    pub children: Vec<usize>,
}
#[derive(Debug, Clone, PartialEq)]
pub struct Script {
    pub source: String,
    pub nodes: Vec<Node>,
    pub roots: Vec<usize>,
}
pub fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}
pub fn decode(s: &str) -> String {
    if s.starts_with('"') && s.ends_with('"') {
        s[1..s.len() - 1]
            .replace("\\\"", "\"")
            .replace("\\\\", "\\")
    } else if s.starts_with("text:") {
        s.split_once('\n')
            .map_or("", |(_, v)| v)
            .trim_end_matches(['\r', '\n'])
            .strip_suffix('.')
            .unwrap_or("")
            .trim_end_matches(['\r', '\n'])
            .replace("\n..", "\n.")
    } else {
        s.to_owned()
    }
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
        if s[i..].starts_with("text:") {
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
                    Some(b'\r' | b'\n') | None => return Err("Unclosed quoted string".into()),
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
            return Err(format!(
                "Expected {k} at line {}",
                self.s[..self.t.get(self.i).map_or(self.s.len(), |r| r.start)]
                    .lines()
                    .count()
                    .max(1)
            )
            .into());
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
            children: vec![],
            advanced,
        });
        let mut children = vec![];
        let mut args = vec![];
        if matches!(key.as_str(), "if" | "elsif" | "not") {
            children.push(self.node(d + 1, true)?)
        } else if key != "else" {
            while !matches!(self.peek(), "" | ";" | "{" | "}" | "," | ")" | "(") {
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
        Ok(Self {
            source: s.into(),
            nodes: p.nodes,
            roots,
        })
    }
    pub fn generate(&self) -> String {
        self.source.clone()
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
fn graph_match(c: &Value, m: &Value, any: bool) -> Option<bool> {
    let mut uncertain = false;
    let from = val(m, "/from/emailAddress/address");
    let subject = val(m, "/subject");
    let body = val(m, "/body/content");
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
            "senderContains" => find(&from),
            "bodyContains" => find(&body),
            "bodyOrSubjectContains" => find(&subject) || find(&body),
            "fromAddresses" => v
                .as_array()?
                .iter()
                .any(|x| val(x, "/emailAddress/address").eq_ignore_ascii_case(&from)),
            "sentToAddresses" => m["toRecipients"].as_array()?.iter().any(|r| {
                v.as_array().is_some_and(|a| {
                    a.iter().any(|x| {
                        val(x, "/emailAddress/address")
                            .eq_ignore_ascii_case(&val(r, "/emailAddress/address"))
                    })
                })
            }),
            "recipientContains" => m["toRecipients"]
                .as_array()?
                .iter()
                .any(|x| find(&val(x, "/emailAddress/address"))),
            "headerContains" if m["listIdValue"].as_str().is_some_and(find) => true,
            "headerContains" if m["internetMessageHeaders"].is_array() => {
                find(&m["internetMessageHeaders"].to_string())
            }
            "categories" => m[k]
                .as_array()?
                .iter()
                .any(|x| v.as_array().is_some_and(|a| a.contains(x))),
            "withinSizeRange" => {
                let size = m["size"].as_u64()?.div_ceil(1024);
                size >= v["minimumSize"].as_u64().unwrap_or(0)
                    && size <= v["maximumSize"].as_u64().unwrap_or(u64::MAX)
            }
            _ if !m[k].is_null() => m[k] == *v,
            _ => {
                uncertain = true;
                continue;
            }
        };
        if result == any {
            return Some(any);
        }
    }
    (!uncertain).then_some(!any)
}
fn sieve_test(ast: &Script, i: usize, m: &Value) -> Option<bool> {
    let n = &ast.nodes[i];
    let a = ast.args(n);
    let mut children = n.children.iter().map(|j| sieve_test(ast, *j, m));
    match n.key.as_str() {
        "true" => Some(true),
        "false" => Some(false),
        "not" => Some(!children.next()??),
        "allof" | "anyof" => {
            let any = n.key == "anyof";
            let mut unknown = false;
            for v in children {
                if v == Some(any) {
                    return Some(any);
                }
                unknown |= v.is_none()
            }
            (!unknown).then_some(!any)
        }
        "size" => {
            let q = a.last()?;
            let number = q
                .trim_end_matches(['K', 'M', 'G', 'k', 'm', 'g'])
                .parse::<u64>()
                .ok()?;
            let limit = number.checked_mul(match q.to_uppercase().chars().last()? {
                'K' => 1024,
                'M' => 1024 * 1024,
                'G' => 1024 * 1024 * 1024,
                _ => 1,
            })?;
            let size = m["size"].as_u64()?;
            Some(if a.first()? == ":over" {
                size > limit
            } else {
                size < limit
            })
        }
        "address" | "header" | "body" | "exists" => {
            let args: Vec<_> = a.iter().filter(|s| !s.starts_with(':')).collect();
            if a.iter()
                .any(|s| s.starts_with(':') && !matches!(s.as_str(), ":contains" | ":is" | ":all"))
            {
                return None;
            }
            if args.len()
                != if n.key == "body" || n.key == "exists" {
                    1
                } else {
                    2
                }
            {
                return None;
            }
            let text = if n.key == "body" {
                m["body"]["content"].as_str()?
            } else {
                match args[0].to_ascii_lowercase().as_str() {
                    "subject" => m["subject"].as_str()?,
                    "from" => m["from"]["emailAddress"]["address"].as_str()?,
                    "list-id" => m["listIdValue"].as_str()?,
                    _ => return None,
                }
            };
            Some(
                n.key == "exists"
                    || if a.iter().any(|s| s == ":contains") {
                        contains(text, args.last()?)
                    } else {
                        text.eq_ignore_ascii_case(args.last()?)
                    },
            )
        }
        _ => None,
    }
}
pub fn preview(rule: &Value, m: &Value) -> Option<bool> {
    if let Some(s) = rule["script"].as_str().or_else(|| rule["Script"].as_str()) {
        let ast = Script::parse(s).ok()?;
        for i in &ast.roots {
            let n = &ast.nodes[*i];
            match n.key.as_str() {
                "require" => continue,
                "if" | "elsif" => {
                    if sieve_test(&ast, *n.children.first()?, m)? {
                        return Some(true);
                    }
                }
                "else" => return Some(true),
                _ if n.advanced => return None,
                _ => return Some(true),
            }
        }
        return Some(false);
    }
    Some(graph_match(&rule["conditions"], m, false)? && !graph_match(&rule["exceptions"], m, true)?)
}
