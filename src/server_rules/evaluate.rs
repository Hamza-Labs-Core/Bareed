//! Local, side-effect-free execution. Extension state that belongs to the
//! provider (e.g. its duplicate database) must never be inferred from a miss.
use super::*;
use chrono::{DateTime, Datelike, FixedOffset, Utc};
use regex::{Regex, RegexBuilder};
use std::collections::HashMap;
type Decision = std::result::Result<bool, &'static str>;
const SERVER: &str = "server";
const UNSUPPORTED: &str = "unsupported";
const MAX_VARS: usize = 128;
const MAX_VAR_BYTES: usize = 64 * 1024;
const MAX_STEPS: usize = 10_000;
const MAX_REGEX_CACHE: usize = 256;
type Vars = HashMap<String, String>;
type RegexCache = HashMap<(bool, String), Option<Regex>>;

const MATCH_TAGS: &[&str] = &[
    ":is",
    ":contains",
    ":matches",
    ":regex",
    ":value",
    ":count",
    ":comparator",
];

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
fn expand(s: &str, vars: &Vars, steps: &mut usize) -> std::result::Result<String, &'static str> {
    let mut out = String::new();
    let mut rest = s;
    while let Some((left, right)) = rest.split_once("${") {
        *steps += 1;
        if *steps > MAX_STEPS {
            return Err(SERVER);
        }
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
            if out.len().saturating_add(v.len()) > MAX_VAR_BYTES {
                return Err(SERVER);
            }
            out.push_str(v)
        }
        rest = tail;
        if out.len() > MAX_VAR_BYTES {
            return Err(SERVER);
        }
    }
    if out.len().saturating_add(rest.len()) > MAX_VAR_BYTES {
        return Err(SERVER);
    }
    out.push_str(rest);
    Ok(out)
}
/// Lowercase unescaped ASCII letters in a regex pattern so that matching against
/// an ASCII-lowercased haystack implements RFC 4790 `i;ascii-casemap` without
/// folding non-ASCII letters (such as É/é) or altering regex escapes.
fn ascii_ci_regex(pattern: &str) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut chars = pattern.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\\' {
            out.push(c);
            if let Some(next) = chars.next() {
                out.push(next);
                if matches!(next, 'p' | 'P') && chars.peek() == Some(&'{') {
                    for ch in chars.by_ref() {
                        out.push(ch);
                        if ch == '}' {
                            break;
                        }
                    }
                }
            }
        } else if c == '[' && chars.peek() == Some(&':') {
            out.push(c);
            for ch in chars.by_ref() {
                out.push(ch);
                if ch == ']' {
                    break;
                }
            }
        } else {
            out.push(c.to_ascii_lowercase());
        }
    }
    out
}
#[derive(Default)]
struct Args {
    tags: HashMap<String, String>,
    pos: Vec<Vec<String>>,
}
impl Args {
    fn new(
        ast: &Script,
        n: &Node,
        vars: &Vars,
        variables: bool,
        encoded_char: bool,
        steps: &mut usize,
    ) -> std::result::Result<Self, &'static str> {
        let mut a = Self::default();
        let mut groups = n.operands.iter();
        let mut read = |r: &Range<usize>| -> std::result::Result<Vec<String>, &'static str> {
            let mut vals = Vec::with_capacity(r.len());
            for span in &n.args[r.clone()] {
                let mut value = decode(&ast.source[span.clone()]);
                if encoded_char {
                    value = decode_encoded_characters(&value).ok_or(SERVER)?;
                }
                if variables {
                    value = expand(&value, vars, steps)?;
                }
                vals.push(value);
            }
            Ok(vals)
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
                    match groups.next() {
                        Some(r) => read(r)?.join(","),
                        None => String::new(),
                    }
                } else {
                    String::new()
                };
                a.tags.insert(tag, v);
            } else {
                a.pos.push(read(group)?)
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
        Ok(a)
    }
    fn check_tags(&self, allowed: &[&str], extra: &[&str]) -> std::result::Result<(), &'static str> {
        for tag in self.tags.keys() {
            if !allowed.iter().any(|k| *k == tag) && !extra.iter().any(|k| *k == tag) {
                return Err(UNSUPPORTED);
            }
        }
        Ok(())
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
    fn matches(&self, mut hay: Vec<String>, ctx: &mut Context<'_>) -> Decision {
        if self.has(":list") {
            return Err(UNSUPPORTED);
        }
        if self.has(":comparator") {
            let cmp = self.tag(":comparator");
            if !cmp.eq_ignore_ascii_case("i;ascii-casemap")
                && !cmp.eq_ignore_ascii_case("i;octet")
                && !cmp.eq_ignore_ascii_case("i;ascii-numeric")
            {
                return Err(UNSUPPORTED);
            }
        }
        let op = if self.has(":count") {
            self.tag(":count")
        } else if self.has(":value") {
            self.tag(":value")
        } else {
            ""
        };
        if !op.is_empty() && !matches!(op, "gt" | "ge" | "lt" | "le" | "eq" | "ne") {
            return Err(UNSUPPORTED);
        }
        if self.has(":count") {
            hay = vec![hay.len().to_string()]
        }
        let numeric = self
            .tag(":comparator")
            .eq_ignore_ascii_case("i;ascii-numeric");
        let sensitive = self.tag(":comparator").eq_ignore_ascii_case("i;octet");
        // RFC 4790: i;ascii-casemap folds ASCII characters only.
        let fold = |s: &str| {
            if sensitive {
                s.to_owned()
            } else {
                s.to_ascii_lowercase()
            }
        };
        for q in self.keys() {
            let (rx_key, fold_hay) = if self.has(":matches") {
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
                    } else if !sensitive && c.is_ascii_alphabetic() {
                        p.push('[');
                        p.push(c.to_ascii_uppercase());
                        p.push(c.to_ascii_lowercase());
                        p.push(']');
                    } else {
                        p.push_str(&regex::escape(&c.to_string()))
                    }
                    escaped = false;
                }
                p.push_str(r"\z");
                (Some((false, p)), false)
            } else if self.has(":regex") {
                if sensitive {
                    (Some((false, q.clone())), false)
                } else {
                    (Some((false, ascii_ci_regex(q))), true)
                }
            } else {
                (None, false)
            };
            if let Some(key) = &rx_key {
                if !ctx.regex_cache.contains_key(key) {
                    if ctx.regex_cache.len() >= MAX_REGEX_CACHE {
                        return Err(SERVER);
                    }
                    let compiled = RegexBuilder::new(&key.1)
                        .case_insensitive(key.0)
                        .dot_matches_new_line(true)
                        .size_limit(1024 * 1024)
                        .build()
                        .ok();
                    ctx.regex_cache.insert(key.clone(), compiled);
                }
                if ctx.regex_cache.get(key).and_then(Option::as_ref).is_none() {
                    return Err(UNSUPPORTED);
                }
            }
            for text in &hay {
                ctx.tick()?;
                if let Some(key) = &rx_key {
                    let rx = ctx
                        .regex_cache
                        .get(key)
                        .and_then(Option::as_ref)
                        .ok_or(SERVER)?;
                    let folded;
                    let target = if fold_hay {
                        folded = text.to_ascii_lowercase();
                        folded.as_str()
                    } else {
                        text.as_str()
                    };
                    if let Some(caps) = rx.captures(target) {
                        for i in 0..=9 {
                            let val = caps
                                .get(i)
                                .map_or("", |m| &text[m.start()..m.end()])
                                .to_owned();
                            ctx.set_var(i.to_string(), val)?;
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
                if match op {
                    "ge" => ord.is_ge(),
                    "le" => ord.is_le(),
                    "gt" => ord.is_gt(),
                    "lt" => ord.is_lt(),
                    "ne" => ord.is_ne(),
                    "eq" => ord.is_eq(),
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
fn date_part(mut d: DateTime<FixedOffset>, part: &str, a: &Args, allow_original: bool) -> Option<String> {
    if a.has(":zone") {
        let zone = a.tag(":zone");
        if !zone.is_ascii() || zone.len() != 5 || !zone.starts_with(['+', '-']) {
            return None;
        }
        let hours = zone[1..3].parse::<i32>().ok()?;
        let mins = zone[3..].parse::<i32>().ok()?;
        if hours > 23 || mins > 59 {
            return None;
        }
        let seconds = (hours * 60 + mins) * 60;
        d = d.with_timezone(&FixedOffset::east_opt(if zone.starts_with('-') {
            -seconds
        } else {
            seconds
        })?);
    } else if !(allow_original && a.has(":originalzone")) {
        // RFC 5260: without :zone (or :originalzone on date), the server's
        // local timezone applies, which local preview cannot know.
        return None;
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
    encoded_char: bool,
    ast: &'a Script,
    m: &'a Value,
    vars: Vars,
    var_bytes: usize,
    steps: usize,
    regex_cache: &'a mut RegexCache,
    flags: Vec<String>,
}
impl Context<'_> {
    fn tick(&mut self) -> std::result::Result<(), &'static str> {
        self.steps += 1;
        if self.steps > MAX_STEPS {
            return Err(SERVER);
        }
        Ok(())
    }
    fn set_var(&mut self, key: String, value: String) -> std::result::Result<(), &'static str> {
        let old = self.vars.get(&key).map(|v| key.len() + v.len());
        if old.is_none() && self.vars.len() >= MAX_VARS {
            return Err(SERVER);
        }
        let added = key.len().saturating_add(value.len());
        let next = self
            .var_bytes
            .saturating_sub(old.unwrap_or(0))
            .saturating_add(added);
        if next > MAX_VAR_BYTES {
            return Err(SERVER);
        }
        self.var_bytes = next;
        self.vars.insert(key, value);
        Ok(())
    }
    fn test(&mut self, i: usize) -> Decision {
        self.tick()?;
        let n = &self.ast.nodes[i];
        let m = self.m;
        let a = Args::new(
            self.ast,
            n,
            &self.vars,
            self.variables,
            self.encoded_char,
            &mut self.steps,
        )?;
        let names = a.pos.first().map(Vec::as_slice).unwrap_or_default();
        let mut incomplete = false;
        let hay = match n.key.as_str() {
            "true" => {
                a.check_tags(&[], &[])?;
                return Ok(true);
            }
            "false" => {
                a.check_tags(&[], &[])?;
                return Ok(false);
            }
            "not" => {
                a.check_tags(&[], &[])?;
                return self.test(*n.children.first().ok_or(SERVER)?).map(|v| !v);
            }
            "anyof" | "allof" => {
                a.check_tags(&[], &[])?;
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
                a.check_tags(&[], &[])?;
                let mut result = Ok(true);
                for name in names {
                    self.tick()?;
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
                a.check_tags(&[], &[])?;
                return Ok(names.iter().all(|k| {
                    m["ruleFolders"]
                        .as_array()
                        .is_some_and(|fs| fs.iter().any(|f| f["name"] == *k))
                }));
            }
            "size" => {
                a.check_tags(&[], &[":over", ":under"])?;
                if a.has(":over") == a.has(":under") {
                    return Err(UNSUPPORTED);
                }
                let q = a.scalar(0);
                let limit = number(q).ok_or(UNSUPPORTED)?;
                let size = m["size"].as_u64().ok_or(SERVER)?;
                return Ok(if a.has(":over") {
                    size > limit
                } else {
                    size < limit
                });
            }
            "string" => {
                a.check_tags(MATCH_TAGS, &[])?;
                names.to_vec()
            }
            "body" => {
                a.check_tags(MATCH_TAGS, &[":text"])?;
                vec![m["body"]["content"].as_str().ok_or("body")?.to_owned()]
            }
            "hasflag" => {
                a.check_tags(MATCH_TAGS, &[])?;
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
                match n.key.as_str() {
                    "header" => a.check_tags(MATCH_TAGS, &[":index", ":last"])?,
                    "address" => a.check_tags(
                        MATCH_TAGS,
                        &[":all", ":localpart", ":domain", ":user", ":detail", ":index", ":last"],
                    )?,
                    _ => a.check_tags(
                        MATCH_TAGS,
                        &[":all", ":localpart", ":domain", ":user", ":detail"],
                    )?,
                }
                let part = [":domain", ":localpart", ":detail", ":user"]
                    .into_iter()
                    .find(|k| a.has(k))
                    .unwrap_or(":all");
                let mut out = vec![];
                for name in names {
                    self.tick()?;
                    let mut values = if n.key == "envelope" {
                        let key = name.to_ascii_lowercase();
                        if !matches!(key.as_str(), "from" | "to") {
                            return Err(UNSUPPORTED);
                        }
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
                                return Err(SERVER);
                            }
                            raw
                        }
                    } else {
                        if (a.has(":index") || a.has(":last")) && !complete_headers(m, name) {
                            return Err(SERVER);
                        }
                        headers(m, name)
                    };
                    if n.key != "envelope"
                        && !complete_headers(m, name)
                        && (values.is_empty() || m["ruleHeadersPartial"] == true)
                    {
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
                        } else if n.key == "envelope"
                            && (v.trim().is_empty()
                                || v.trim()
                                    .strip_prefix('<')
                                    .and_then(|s| s.strip_suffix('>'))
                                    .is_some_and(|s| s.trim().is_empty()))
                        {
                            // RFC 5228 section 5.4: null reverse-path <> has empty address.
                            if part != ":detail" {
                                out.push(String::new());
                            }
                        } else {
                            out.extend(addresses(&v, part))
                        }
                    }
                }
                out
            }
            "currentdate" => {
                a.check_tags(MATCH_TAGS, &[":zone"])?;
                vec![date_part(Utc::now().fixed_offset(), a.scalar(0), &a, false).ok_or(SERVER)?]
            }
            "date" => {
                a.check_tags(MATCH_TAGS, &[":zone", ":originalzone", ":index", ":last"])?;
                if !complete_headers(m, a.scalar(0)) {
                    return Err(SERVER);
                }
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
                vec![date_part(stamp, a.scalar(1), &a, true).ok_or(SERVER)?]
            }
            "spamtest" | "virustest" => {
                a.check_tags(MATCH_TAGS, &[])?;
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
                vec![score]
            }
            "environment" => {
                a.check_tags(MATCH_TAGS, &[])?;
                let Some(value) = m["environment"][a.scalar(0)].as_str() else {
                    return Err(SERVER);
                };
                vec![value.to_string()]
            }
            "duplicate" => {
                a.check_tags(&[], &[":handle", ":header", ":uniqueid", ":seconds", ":last"])?;
                return m["duplicate"].as_bool().ok_or(SERVER);
            }
            _ => return Err(UNSUPPORTED),
        };
        let result = a.matches(hay, self)?;
        if incomplete && (!result || a.has(":count")) {
            return Err(SERVER);
        }
        Ok(result)
    }
    fn block(&mut self, indices: &[usize]) -> Decision {
        let mut taken = false;
        for &i in indices {
            self.tick()?;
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
                    let a = Args::new(
                        self.ast,
                        n,
                        &self.vars,
                        self.variables,
                        self.encoded_char,
                        &mut self.steps,
                    )?;
                    a.check_tags(
                        &[],
                        &[
                            ":lower",
                            ":upper",
                            ":lowerfirst",
                            ":upperfirst",
                            ":quotewildcard",
                            ":quoteregex",
                            ":length",
                        ],
                    )?;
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
                    self.set_var(a.scalar(0).to_ascii_lowercase(), v)?;
                }
                "include" => return Err(UNSUPPORTED),
                "return" => return Ok(false),
                _ if n.advanced => return Err(UNSUPPORTED),
                _ => return Ok(true),
            }
        }
        Ok(false)
    }
}
pub enum Evaluator {
    Sieve {
        ast: Script,
        variables: bool,
        encoded_char: bool,
        regex_cache: RegexCache,
    },
    Graph(Value),
    Gmail(Value),
}
/// Plain search words of a Gmail filter field. Search operators (quotes,
/// groups, `OR`, negation, `field:` terms) are decided only by Gmail.
fn gmail_terms(q: &str) -> Option<Vec<String>> {
    if q.contains(['{', '}', '(', ')', '"', '*', ':', '|']) {
        return None;
    }
    let mut terms = vec![];
    for t in q.split_whitespace() {
        if matches!(t, "OR" | "AND" | "AROUND") || t.starts_with('-') || t.starts_with('+') {
            return None;
        }
        terms.push(t.to_lowercase());
    }
    Some(terms)
}
fn gmail_contains(hay: &str, q: &str) -> Decision {
    let hay = hay.to_lowercase();
    let terms = gmail_terms(q).ok_or(SERVER)?;
    Ok(terms.iter().all(|t| hay.contains(t.as_str())))
}
/// A Gmail filter's `criteria`, all of which must match. What only Gmail can
/// decide locally (full-text queries, sizes) answers `server`, never a guess.
fn gmail_match(rule: &Value, m: &Value) -> Decision {
    let mut pending: Decision = Ok(true);
    for (k, v) in rule["criteria"].as_object().into_iter().flatten() {
        let text = v.as_str().unwrap_or_default().trim();
        let result = match k.as_str() {
            "from" | "to" | "subject" | "query" | "negatedQuery" if text.is_empty() => continue,
            "excludeChats" => continue,
            "hasAttachment" if v != true => continue,
            "sizeComparison" if rule["criteria"]["size"].is_null() => continue,
            "from" => {
                let from = format!(
                    "{} {}",
                    val(m, "/from/emailAddress/address"),
                    val(m, "/from/emailAddress/name")
                );
                if from.trim().is_empty() {
                    Err(SERVER)
                } else {
                    gmail_contains(&from, text)
                }
            }
            "to" => {
                let to = ["To", "Cc"]
                    .iter()
                    .flat_map(|h| headers(m, h))
                    .collect::<Vec<_>>()
                    .join(", ");
                if to.trim().is_empty() {
                    Err(SERVER)
                } else {
                    gmail_contains(&to, text)
                }
            }
            "subject" => gmail_contains(&val(m, "/subject"), text),
            "hasAttachment" => m["hasAttachments"].as_bool().ok_or(SERVER),
            "query" | "negatedQuery" | "size" | "sizeComparison" => Err(SERVER),
            _ => Err(UNSUPPORTED),
        };
        match result {
            Ok(false) => return Ok(false),
            Ok(true) => {}
            Err(e) => {
                if pending.is_ok() || e == UNSUPPORTED {
                    pending = Err(e)
                }
            }
        }
    }
    pending
}
impl Evaluator {
    pub fn prepare(rule: &Value) -> std::result::Result<Self, &'static str> {
        if let Some(s) = rule["script"].as_str().or_else(|| rule["Sieve"].as_str()) {
            let ast = Script::parse(s).map_err(|_| UNSUPPORTED)?;
            let req = ast.required();
            let variables = req.iter().any(|r| r.eq_ignore_ascii_case("variables"));
            let encoded_char = req
                .iter()
                .any(|r| r.eq_ignore_ascii_case("encoded-character"));
            Ok(Self::Sieve {
                ast,
                variables,
                encoded_char,
                regex_cache: RegexCache::new(),
            })
        } else if rule["criteria"].is_object() {
            Ok(Self::Gmail(rule.clone()))
        } else {
            Ok(Self::Graph(rule.clone()))
        }
    }
    pub fn outcome(&mut self, m: &Value) -> Decision {
        match self {
            Self::Sieve {
                ast,
                variables,
                encoded_char,
                regex_cache,
            } => {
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
                    variables: *variables,
                    encoded_char: *encoded_char,
                    ast,
                    m,
                    vars: Vars::new(),
                    var_bytes: 0,
                    steps: 0,
                    regex_cache,
                    flags,
                }
                .block(&ast.roots)
            }
            Self::Graph(rule) => {
                let condition = graph_match(&rule["conditions"], m, false);
                let except = graph_match(&rule["exceptions"], m, true);
                if condition == Ok(false) || except == Ok(true) {
                    return Ok(false);
                }
                Ok(condition? && !except?)
            }
            Self::Gmail(rule) => gmail_match(rule, m),
        }
    }
}
#[cfg(test)]
pub fn outcome(rule: &Value, m: &Value) -> Decision {
    Evaluator::prepare(rule)?.outcome(m)
}
#[cfg(test)]
mod gmail_tests {
    use super::*;

    #[test]
    fn gmail_filters_match_what_bareed_can_see_and_leave_the_rest_to_gmail() {
        let m = json!({"from":{"emailAddress":{"address":"Shop@X.test","name":"The Shop"}},
            "subject":"Your Invoice 42","hasAttachments":true});
        let rule = |c: Value| json!({"id":"f","criteria":c,"action":{"removeLabelIds":["INBOX"]}});
        assert_eq!(outcome(&rule(json!({"from":"shop@x.test"})), &m), Ok(true));
        assert_eq!(outcome(&rule(json!({"from":"the shop","subject":"invoice"})), &m), Ok(true));
        assert_eq!(outcome(&rule(json!({"from":"other@x.test"})), &m), Ok(false));
        assert_eq!(outcome(&rule(json!({"subject":"invoice","hasAttachment":true})), &m), Ok(true));
        assert_eq!(
            outcome(&rule(json!({"subject":"receipt","query":"anything"})), &m),
            Ok(false),
            "a sure miss decides"
        );
        assert!(
            outcome(&rule(json!({"subject":"invoice","query":"label:x"})), &m).is_err(),
            "full-text queries are Gmail's call"
        );
        assert!(outcome(&rule(json!({"from":"a OR b"})), &m).is_err());
        assert!(outcome(&rule(json!({"future":"x"})), &m).is_err());
        assert_eq!(outcome(&rule(json!({"from":"","excludeChats":true,"subject":"42"})), &m), Ok(true));
    }
}
