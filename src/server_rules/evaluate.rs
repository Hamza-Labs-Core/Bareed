//! Local, side-effect-free execution. Extension state that belongs to the
//! provider (e.g. its duplicate database) must never be inferred from a miss.
use super::*;
use chrono::{DateTime, Datelike, FixedOffset, Utc};
use regex::RegexBuilder;
use std::collections::HashMap;
type Decision = std::result::Result<bool, &'static str>;
const SERVER: &str = "server";
type Vars = HashMap<String, String>;

fn complete_headers(m: &Value, name: &str) -> bool {
    let key = name.to_ascii_lowercase();
    if m["ruleHeadersDecoded"] == true
        && (matches!(
            key.as_str(),
            "received" | "dkim-signature" | "authentication-results"
        ) || key.starts_with("arc-"))
    {
        return false;
    }

    m["internetMessageHeaders"].is_array()
        || (m["ruleHeaders"].is_array() && m["ruleHeadersPartial"] != true)
}
pub(super) fn headers(m: &Value, name: &str) -> Vec<String> {
    let key = name.to_ascii_lowercase();
    let mut values = vec![];
    for h in m["internetMessageHeaders"].as_array().into_iter().flatten() {
        if val(h, "/name").eq_ignore_ascii_case(name) {
            values.push(decode_header(&val(h, "/value")))
        }
    }
    for h in m["ruleHeaders"].as_array().into_iter().flatten() {
        if h[0].as_str().is_some_and(|k| k.eq_ignore_ascii_case(name)) {
            let value = val(h, "/1");
            values.push(if m["ruleHeadersDecoded"] == true {
                value
            } else {
                decode_header(&value)
            })
        }
    }
    if !values.is_empty() {
        return values;
    }
    let address = |r: &Value| {
        let email = val(r, "/emailAddress/address");
        let display = val(r, "/emailAddress/name");
        if display.is_empty() {
            email
        } else {
            format!("{display} <{email}>")
        }
    };
    let s = match key.as_str() {
        "to" | "cc" | "bcc" | "reply-to" => {
            let k = match key.as_str() {
                "to" => "toRecipients",
                "cc" => "ccRecipients",
                "bcc" => "bccRecipients",
                _ => "replyTo",
            };
            let rs = m[k]
                .as_array()
                .into_iter()
                .flatten()
                .map(address)
                .collect::<Vec<_>>();
            if rs.is_empty() {
                return vec![];
            }
            rs.join(", ")
        }
        "from" | "sender" if m[&key]["emailAddress"].is_object() => address(&m[&key]),
        _ => {
            let field = match key.as_str() {
                "date" => "receivedDateTime",
                "subject" => "subject",
                "list-id" => "listIdValue",
                "message-id" => "internetMessageId",
                "in-reply-to" => "inReplyTo",
                "auto-submitted" => "autoSubmitted",
                "precedence" => "precedence",
                "importance" => "importance",
                _ => name,
            };
            let Some(v) = m[field]
                .as_str()
                .or_else(|| m["headers"][name].as_str())
                .or_else(|| m["headers"][&key].as_str())
            else {
                return vec![];
            };
            v.to_string()
        }
    };
    vec![s]
}
pub(super) fn addresses(text: &str, part: &str) -> Vec<String> {
    text.split([',', ';'])
        .filter_map(|piece| {
            let email = piece.rsplit('<').next()?.split('>').next()?.trim();
            let (local, domain) = email.rsplit_once('@')?;
            Some(
                match part {
                    ":domain" => domain,
                    ":localpart" => local,
                    ":user" => local.split('+').next()?,
                    ":detail" => local.split_once('+')?.1,
                    _ => email,
                }
                .to_string(),
            )
        })
        .collect()
}
fn expand(s: &str, vars: &Vars) -> String {
    let mut out = String::new();
    let mut rest = s;
    while let Some((left, right)) = rest.split_once("${") {
        let Some((name, tail)) = right.split_once('}') else {
            break;
        };
        out.push_str(left);
        let valid = !name.is_empty()
            && (name.bytes().all(|c| c.is_ascii_digit())
                || name.split('.').all(|part| {
                    part.starts_with(|c: char| c.is_ascii_alphabetic() || c == '_')
                        && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
                }));
        if !valid {
            out.push_str("${");
            rest = right;
            continue;
        }
        if let Some(v) = vars.get(&name.to_ascii_lowercase()) {
            out.push_str(v)
        }
        rest = tail;
        if out.len() > 65536 {
            break;
        }
    }
    out.push_str(rest);
    out
}
#[derive(Default)]
struct Args {
    tags: HashMap<String, String>,
    pos: Vec<Vec<String>>,
}
impl Args {
    fn new(ast: &Script, n: &Node, vars: &Vars, variables: bool) -> Self {
        let mut a = Self::default();
        let mut groups = n.operands.iter();
        let read = |r: &Range<usize>| {
            n.args[r.clone()]
                .iter()
                .map(|span| {
                    let value = decode(&ast.source[span.clone()]);
                    if variables {
                        expand(&value, vars)
                    } else {
                        value
                    }
                })
                .collect::<Vec<_>>()
        };
        while let Some(group) = groups.next() {
            let raw = &ast.source[n.args[group.start].clone()];
            if raw.starts_with(':') {
                let tag = raw.to_ascii_lowercase();
                let v = if matches!(
                    tag.as_str(),
                    ":value"
                        | ":count"
                        | ":comparator"
                        | ":zone"
                        | ":index"
                        | ":content"
                        | ":header"
                        | ":uniqueid"
                        | ":handle"
                        | ":seconds"
                        | ":days"
                        | ":subject"
                        | ":addresses"
                        | ":from"
                        | ":importance"
                        | ":options"
                        | ":message"
                ) {
                    groups.next().map(|r| read(r).join(",")).unwrap_or_default()
                } else {
                    String::new()
                };
                a.tags.insert(tag, v);
            } else {
                a.pos.push(read(group))
            }
        }
        if n.key == "hasflag" {
            if let Some(keys) = a.pos.last_mut() {
                *keys = keys
                    .iter()
                    .flat_map(|s| s.split_ascii_whitespace().map(str::to_owned))
                    .collect();
            }
        }
        a
    }
    fn has(&self, k: &str) -> bool {
        self.tags.contains_key(k)
    }
    fn tag(&self, k: &str) -> &str {
        self.tags.get(k).map(String::as_str).unwrap_or_default()
    }
    fn scalar(&self, i: usize) -> &str {
        self.pos
            .get(i)
            .and_then(|xs| xs.first())
            .map(String::as_str)
            .unwrap_or_default()
    }
    fn keys(&self) -> &[String] {
        self.pos.last().map(Vec::as_slice).unwrap_or_default()
    }
    fn matches(&self, mut hay: Vec<String>, vars: &mut Vars) -> Decision {
        if self.has(":list") {
            return Err(SERVER);
        }
        if self.has(":count") {
            hay = vec![hay.len().to_string()]
        }
        let numeric = self
            .tag(":comparator")
            .eq_ignore_ascii_case("i;ascii-numeric");
        let sensitive = self.tag(":comparator").eq_ignore_ascii_case("i;octet");
        let fold = |s: &str| {
            if sensitive {
                s.to_owned()
            } else {
                s.to_lowercase()
            }
        };
        for q in self.keys() {
            let rx = if self.has(":matches") || self.has(":regex") {
                let pattern = if self.has(":matches") {
                    let mut p = String::from(r"\A");
                    let mut escaped = false;
                    for c in q.chars() {
                        if !escaped && c == '\\' {
                            escaped = true;
                            continue;
                        }
                        if !escaped && c == '*' {
                            p.push_str("(.*)")
                        } else if !escaped && c == '?' {
                            p.push_str("(.)")
                        } else {
                            p.push_str(&regex::escape(&c.to_string()))
                        }
                        escaped = false;
                    }
                    p.push_str(r"\z");
                    p
                } else {
                    q.clone()
                };
                Some(
                    RegexBuilder::new(&pattern)
                        .case_insensitive(!sensitive)
                        .dot_matches_new_line(true)
                        .size_limit(1024 * 1024)
                        .build()
                        .map_err(|_| SERVER)?,
                )
            } else {
                None
            };
            for text in &hay {
                if let Some(rx) = &rx {
                    if let Some(caps) = rx.captures(text) {
                        for i in 0..=9 {
                            vars.insert(
                                i.to_string(),
                                caps.get(i).map_or("", |v| v.as_str()).into(),
                            );
                        }
                        return Ok(true);
                    }
                    continue;
                }
                let (x, y) = (fold(text), fold(q));
                let ord = if numeric {
                    let num = |v: &str| {
                        v.chars()
                            .take_while(char::is_ascii_digit)
                            .collect::<String>()
                            .parse::<u128>()
                            .unwrap_or(u128::MAX)
                    };
                    num(&x).cmp(&num(&y))
                } else {
                    x.cmp(&y)
                };
                let op = if self.has(":count") {
                    self.tag(":count")
                } else {
                    self.tag(":value")
                };
                if match op {
                    "ge" => ord.is_ge(),
                    "le" => ord.is_le(),
                    "gt" => ord.is_gt(),
                    "lt" => ord.is_lt(),
                    "ne" => ord.is_ne(),
                    _ if self.has(":contains") => x.contains(&y),
                    _ => ord.is_eq(),
                } {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
}
fn date_part(mut d: DateTime<FixedOffset>, part: &str, a: &Args) -> Option<String> {
    if a.has(":zone") {
        let zone = a.tag(":zone");
        if !zone.is_ascii() || zone.len() != 5 {
            return None;
        }
        let seconds = (zone[1..3].parse::<i32>().ok()? * 60 + zone[3..].parse::<i32>().ok()?) * 60;
        d = d.with_timezone(&FixedOffset::east_opt(if zone.starts_with('-') {
            -seconds
        } else {
            seconds
        })?);
    } else if !a.has(":originalzone") {
        d = d.to_utc().fixed_offset()
    }
    let f = match part {
        "date" => "%F",
        "time" => "%T",
        "year" => "%Y",
        "month" => "%m",
        "day" => "%d",
        "hour" => "%H",
        "minute" => "%M",
        "second" => "%S",
        "zone" => "%z",
        "weekday" => "%w",
        "julian" => return Some((d.num_days_from_ce() - 678576).to_string()),
        "iso8601" => return Some(d.to_rfc3339()),
        "std11" => return Some(d.to_rfc2822()),
        _ => return None,
    };
    Some(d.format(f).to_string())
}
struct Context<'a> {
    variables: bool,
    ast: &'a Script,
    m: &'a Value,
    vars: Vars,
    flags: Vec<String>,
}
impl Context<'_> {
    fn test(&mut self, i: usize) -> Decision {
        let n = &self.ast.nodes[i];
        let m = self.m;
        let a = Args::new(self.ast, n, &self.vars, self.variables);
        let names = a.pos.first().map(Vec::as_slice).unwrap_or_default();
        let mut incomplete = false;
        let hay = match n.key.as_str() {
            "true" => return Ok(true),
            "false" => return Ok(false),
            "not" => return self.test(*n.children.first().ok_or(SERVER)?).map(|v| !v),
            "anyof" | "allof" => {
                let any = n.key == "anyof";
                let mut result = Ok(!any);
                for &j in &n.children {
                    match self.test(j) {
                        Ok(v) if v == any => return Ok(any),
                        Err(e) => result = Err(e),
                        _ => {}
                    }
                }
                return result;
            }
            "exists" => {
                let mut result = Ok(true);
                for name in names {
                    if headers(m, name).is_empty() {
                        if complete_headers(m, name) {
                            return Ok(false);
                        }
                        result = Err(SERVER)
                    }
                }
                return result;
            }
            "mailboxexists" => {
                return Ok(names.iter().all(|k| {
                    m["ruleFolders"]
                        .as_array()
                        .is_some_and(|fs| fs.iter().any(|f| f["name"] == *k))
                }))
            }
            "size" => {
                let q = a.scalar(0);
                let limit = number(q).ok_or(SERVER)?;
                let size = m["size"].as_u64().ok_or(SERVER)?;
                return Ok(if a.has(":over") {
                    size > limit
                } else {
                    size < limit
                });
            }
            "string" => names.to_vec(),
            "body" => vec![m["body"]["content"].as_str().ok_or("body")?.to_owned()],
            "hasflag" => {
                if a.pos.len() > 1 {
                    names
                        .iter()
                        .flat_map(|k| {
                            self.vars
                                .get(&k.to_ascii_lowercase())
                                .into_iter()
                                .flat_map(|s| s.split_whitespace().map(str::to_owned))
                        })
                        .collect()
                } else {
                    self.flags.clone()
                }
            }
            "header" | "address" | "envelope" => {
                let part = [":domain", ":localpart", ":detail", ":user"]
                    .into_iter()
                    .find(|k| a.has(k))
                    .unwrap_or(":all");
                let mut out = vec![];
                for name in names {
                    let mut values = if n.key == "envelope" {
                        let key = name.to_ascii_lowercase();
                        if let Some(v) = m["envelope"][&key].as_str() {
                            vec![v.to_owned()]
                        } else {
                            let raw = headers(
                                m,
                                if key == "to" {
                                    "Delivered-To"
                                } else {
                                    "Return-Path"
                                },
                            );
                            if raw.is_empty() {
                                if key == "to" && m["ruleMailbox"].is_string() {
                                    vec![val(m, "/ruleMailbox")]
                                } else {
                                    headers(m, name)
                                }
                            } else {
                                raw
                            }
                        }
                    } else {
                        headers(m, name)
                    };
                    if values.is_empty() && !complete_headers(m, name) {
                        incomplete = true
                    }
                    if a.has(":last") {
                        values.reverse()
                    }
                    if let Ok(index) = a.tag(":index").parse::<usize>() {
                        values = values
                            .into_iter()
                            .nth(index.saturating_sub(1))
                            .into_iter()
                            .collect()
                    }
                    for v in values {
                        if n.key == "header" {
                            out.push(v)
                        } else {
                            out.extend(addresses(&v, part))
                        }
                    }
                }
                out
            }
            "currentdate" => {
                vec![date_part(Utc::now().fixed_offset(), a.scalar(0), &a).ok_or(SERVER)?]
            }
            "date" => {
                let dates = headers(m, a.scalar(0));
                let index = a
                    .tag(":index")
                    .parse::<usize>()
                    .unwrap_or(1)
                    .saturating_sub(1);
                let d = if a.has(":last") {
                    dates.iter().rev().nth(index)
                } else {
                    dates.get(index)
                };
                let Some(d) = d else { return Ok(false) };
                let Ok(stamp) =
                    DateTime::parse_from_rfc2822(d).or_else(|_| DateTime::parse_from_rfc3339(d))
                else {
                    return Ok(false);
                };
                vec![date_part(stamp, a.scalar(1), &a).ok_or(SERVER)?]
            }
            "spamtest" | "virustest" => {
                let spam = n.key == "spamtest";
                let score = headers(
                    m,
                    if spam {
                        "X-Spam-Score"
                    } else {
                        "X-Virus-Score"
                    },
                )
                .into_iter()
                .next()
                .ok_or(SERVER)?;
                let score = if spam && a.has(":percent") {
                    let raw = score.parse::<u32>().map_err(|_| SERVER)?;
                    match raw {
                        0 => "0".to_owned(),
                        1..=10 => (1 + 11 * (raw - 1)).to_string(),
                        _ => return Err(SERVER),
                    }
                } else {
                    score
                };
                vec![score]
            }
            "environment" => {
                let Some(value) = m["environment"][a.scalar(0)].as_str() else {
                    return Err(SERVER);
                };
                vec![value.to_string()]
            }
            "duplicate" => return m["duplicate"].as_bool().ok_or(SERVER),
            _ => return Err(SERVER),
        };
        let result = a.matches(hay, &mut self.vars)?;
        if incomplete && (!result || a.has(":count")) {
            return Err(SERVER);
        }
        Ok(result)
    }
    fn block(&mut self, indices: &[usize]) -> Decision {
        let mut taken = false;
        for &i in indices {
            let n = &self.ast.nodes[i];
            match n.key.as_str() {
                "require" | "global" => continue,
                "if" | "elsif" | "else" => {
                    if n.key == "if" {
                        taken = false
                    }
                    if taken {
                        continue;
                    }
                    let (condition, actions) = if n.key == "else" {
                        (true, n.children.as_slice())
                    } else {
                        let (&test, rest) = n.children.split_first().ok_or(SERVER)?;
                        (self.test(test)?, rest)
                    };
                    if condition {
                        taken = true;
                        if self.block(actions)? {
                            return Ok(true);
                        }
                    }
                }
                "set" => {
                    let a = Args::new(self.ast, n, &self.vars, self.variables);
                    let mut v = a.scalar(1).to_owned();
                    if a.has(":lower") {
                        v = v.to_lowercase()
                    }
                    if a.has(":upper") {
                        v = v.to_uppercase()
                    }
                    if a.has(":lowerfirst") || a.has(":upperfirst") {
                        if let Some(first) = v.chars().next() {
                            let replacement = if a.has(":lowerfirst") {
                                first.to_lowercase().to_string()
                            } else {
                                first.to_uppercase().to_string()
                            };
                            v.replace_range(..first.len_utf8(), &replacement);
                        }
                    }
                    if a.has(":quotewildcard") {
                        v = v
                            .replace('\\', "\\\\")
                            .replace('*', "\\*")
                            .replace('?', "\\?");
                    }
                    if a.has(":quoteregex") {
                        v = regex::escape(&v)
                    }
                    if a.has(":length") {
                        v = v.chars().count().to_string()
                    }
                    self.vars.insert(a.scalar(0).to_ascii_lowercase(), v);
                }
                "include" => return Err(SERVER),
                "return" => return Ok(false),
                _ if n.advanced => return Err(SERVER),
                _ => return Ok(true),
            }
        }
        Ok(false)
    }
}
pub(super) fn sieve(ast: &Script, m: &Value) -> Decision {
    let mut flags = Vec::new();
    for k in ["flags", "ruleFlags", "categories"] {
        flags.extend(
            m[k].as_array()
                .into_iter()
                .flatten()
                .filter_map(|x| x.as_str().map(str::to_owned)),
        )
    }
    if m["isRead"] == true {
        flags.push("\\Seen".into())
    }
    if m["flagged"] == true || m["flag"]["flagStatus"] == "flagged" {
        flags.push("\\Flagged".into())
    }
    if m["isJunk"] == true {
        flags.push("$Junk".into())
    }
    Context {
        variables: ast
            .required()
            .iter()
            .any(|r| r.eq_ignore_ascii_case("variables")),
        ast,
        m,
        vars: Vars::new(),
        flags,
    }
    .block(&ast.roots)
}
pub fn outcome(rule: &Value, m: &Value) -> Decision {
    if let Some(s) = rule["script"].as_str().or_else(|| rule["Sieve"].as_str()) {
        return sieve(&Script::parse(s).map_err(|_| SERVER)?, m);
    }
    let condition = graph_match(&rule["conditions"], m, false);
    let except = graph_match(&rule["exceptions"], m, true);
    if condition == Ok(false) || except == Ok(true) {
        return Ok(false);
    }
    Ok(condition? && !except?)
}
