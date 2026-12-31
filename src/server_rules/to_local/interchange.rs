//! Bareed rules in files: written as JSON or as a Sieve script, and read back
//! from those, from any other Sieve script and from Outlook's rules file.
//!
//! The JSON holds each rule whole. Its folders and reply templates are named
//! beside the rules, so another account can find its own. A Sieve script can
//! say only part of what Bareed rules do: what it can't is told, and the rules
//! themselves go with it as comments, which Bareed reads back as long as the
//! script under them is unchanged.
use super::*;
use crate::i18n::tr;
use base64::{engine::general_purpose::STANDARD, Engine};

pub const MAX_BYTES: usize = 8 * 1024 * 1024;
const MAX_RULES: usize = 5_000;
const FORMAT: &str = "bareed-rules";
const MARK: &str = "# Bareed rules v1 ";
const KEPT: &str = "#: ";
/// What a rule holds that is only about where it is stored.
const OWN: [&str; 11] = [
    "id",
    "order",
    "activeSince",
    "source",
    "history",
    "revision",
    "paused",
    "pausedAt",
    "pausedReason",
    "problem",
    "ran",
];
/// Conditions on text or addresses, which take any of `OPS`.
const TEXT: [&str; 10] = [
    "subject",
    "sender",
    "to",
    "cc",
    "bcc",
    "body",
    "category",
    "importance",
    "header",
    "sensitivity",
];
const OPS: [&str; 7] = [
    "wildcard",
    "contains",
    "equals",
    "starts with",
    "ends with",
    "domain",
    "regex",
];
/// Conditions that are read one way whatever is written as how they match.
const FIXED: [&str; 10] = [
    "attachments",
    "sent only to me",
    "size at least",
    "size at most",
    "received between",
    "meeting request",
    "age",
    "keepLatest",
    "reference",
    "conversationId",
];
const ACTIONS: [&str; 17] = [
    "mark read",
    "mark unread",
    "flag",
    "unflag",
    "move",
    "copy",
    "categorize",
    "uncategorize",
    "pin",
    "unpin",
    "set importance",
    "play sound",
    "show alert",
    "not junk",
    "forward",
    "forward as file",
    "redirect",
];

/// A rule a file holds, as Bareed would keep it.
#[derive(Clone, Debug)]
pub struct Brought {
    pub name: String,
    /// Null when nothing of it can run in Bareed.
    pub rule: Value,
    pub gaps: Vec<Value>,
}
/// The kind of file, for the log and for what the rule says of its origin.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Json,
    Sieve,
    Outlook,
}
impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Json => "json",
            Kind::Sieve => "sieve",
            Kind::Outlook => "outlook",
        }
    }
}

fn unreadable() -> Box<dyn std::error::Error> {
    tr("Bareed can't read rules from this file.").into()
}
/// The rules in a file. `own` is the account's address.
pub fn read(bytes: &[u8], own: &str, cx: &Context) -> crate::Result<(Kind, Vec<Brought>)> {
    if bytes.len() > MAX_BYTES {
        return Err(tr("This file is too large.").into());
    }
    if let Some(copies) = outlook::read(bytes, own, cx) {
        return Ok((Kind::Outlook, copies.into_iter().map(brought).collect()));
    }
    let text = std::str::from_utf8(bytes)
        .map_err(|_| unreadable())?
        .trim_start_matches('\u{feff}');
    if text.trim_start().starts_with('{') {
        let file = serde_json::from_str(text).map_err(|_| unreadable())?;
        return Ok((Kind::Json, from_json(&file, cx)?));
    }
    if let Some(file) = embedded(text) {
        return Ok((Kind::Sieve, from_json(&file, cx)?));
    }
    if Script::parse(text).is_err() {
        return Err(unreadable());
    }
    let script = json!({"id":"","script":text,"enabled":true});
    let copies = sieve(&script, tr("Sieve rule"), cx);
    Ok((Kind::Sieve, copies.into_iter().map(brought).collect()))
}
fn brought(copy: Copy) -> Brought {
    let mut rule = copy.rule;
    if let Some(o) = rule.as_object_mut() {
        o.remove("source");
    }
    Brought {
        name: copy.name,
        rule,
        gaps: copy.gaps,
    }
}

// JSON.

/// The rules with what they name: folders by their name and role, and reply
/// templates (`templates`, by ID) whole.
pub fn to_json(rules: &[Value], folders: &[Folder], templates: &Value) -> Value {
    let mut named = json!({});
    let mut replies = json!({});
    let mut out = vec![];
    for rule in rules {
        let mut rule = crate::rules::migrate_sweep_rule(rule);
        if let Some(o) = rule.as_object_mut() {
            for key in OWN {
                o.remove(key);
            }
        }
        let mut ids = vec![val(&rule, "/folder")];
        for a in rule["actions"].as_array().into_iter().flatten() {
            let value = val(a, "/value");
            match a["type"].as_str() {
                Some("move" | "copy") => ids.push(value),
                Some("reply") if templates[&value].is_object() => {
                    let t = &templates[&value];
                    replies[&value] =
                        json!({"name":t["name"],"subject":t["subject"],"body":t["body"]});
                }
                _ => {}
            }
        }
        for id in ids {
            if let Some(f) = folders.iter().find(|f| f.id == id) {
                named[&id] = json!({"name":f.name,"role":f.role});
            }
        }
        out.push(rule);
    }
    json!({"format":FORMAT,"version":1,"folders":named,"templates":replies,"rules":out})
}
/// This account's folder for `id` in the file.
fn place<'a>(named: &Value, id: &str, cx: &'a Context) -> Option<&'a Folder> {
    let known = &named[id];
    let (name, role) = (val(known, "/name"), val(known, "/role"));
    cx.folders
        .iter()
        .find(|f| f.id == id && (known.is_null() || f.name == name))
        .or_else(|| by_role(cx, &role).filter(|_| !role.is_empty()))
        .or_else(|| by_path(cx, &name).filter(|_| !name.is_empty()))
}
fn condition(c: &Value) -> bool {
    let (Some(field), Some(value)) = (c["field"].as_str(), c["value"].as_str()) else {
        return false;
    };
    let op = c["op"].as_str().unwrap_or_default();
    if value.trim().is_empty() {
        return false;
    }
    match field {
        "header" if !c["header"].is_string() && !value.contains(':') => false,
        "received between" => crate::rules::date_range(value).is_some(),
        "size at least" | "size at most" | "age" | "keepLatest" => {
            value.trim().parse::<u64>().is_ok()
        }
        _ if TEXT.contains(&field) => {
            OPS.contains(&op) && (op != "regex" || crate::rules::validate_regex(value).is_ok())
        }
        _ => FIXED.contains(&field),
    }
}
pub fn from_json(file: &Value, cx: &Context) -> crate::Result<Vec<Brought>> {
    if file["format"] != FORMAT {
        return Err(unreadable());
    }
    if file["version"].as_u64() != Some(1) {
        return Err(tr("This file comes from a newer version of Bareed.").into());
    }
    let rules = file["rules"].as_array().ok_or_else(unreadable)?;
    if rules.len() > MAX_RULES {
        return Err(tr("This file is too large.").into());
    }
    Ok(rules.iter().map(|r| one(r, file, cx)).collect())
}
/// How a condition or action is called in what was left out.
fn named(key: &str) -> &str {
    match key {
        "age" => "Older than (days)",
        "keepLatest" => "Number of messages to keep",
        "conversationId" => "Conversation",
        "uncategorize" => "Remove category",
        "notJunk" => "not junk",
        _ => key,
    }
}
fn one(written: &Value, file: &Value, cx: &Context) -> Brought {
    let mut rule = crate::rules::migrate_sweep_rule(written);
    let mut gaps = vec![];
    let name: String = val(&rule, "/name").trim().chars().take(300).collect();
    let Some(o) = rule.as_object_mut() else {
        return Brought {
            name,
            rule: Value::Null,
            gaps: vec![gap("nothing", "", "", "")],
        };
    };
    for key in OWN {
        o.remove(key);
    }
    // Without exceptions that can't be read, the rule would take more mail.
    let broken = ["conditions", "exceptions"]
        .iter()
        .any(|part| o.get(*part).is_some_and(|v| !v.is_null() && !v.is_array()));
    if broken {
        gaps.push(gap("damaged", "", "", ""));
        return Brought {
            name,
            rule: Value::Null,
            gaps,
        };
    }
    for part in ["conditions", "exceptions"] {
        let (kept, left): (Vec<Value>, Vec<Value>) = o
            .get(part)
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
            .into_iter()
            .partition(condition);
        for c in left {
            gaps.push(gap(
                "unavailable",
                "",
                named(&val(&c, "/field")),
                &val(&c, "/value"),
            ));
        }
        o.insert(part.into(), json!(kept));
    }
    let mut actions = vec![];
    let written = o.get("actions").and_then(Value::as_array).cloned();
    for mut a in written.unwrap_or_default() {
        let (kind, value) = (val(&a, "/type"), val(&a, "/value"));
        match kind.as_str() {
            "move" | "copy" => match place(&file["folders"], &value, cx) {
                // Only what is in Trash is ever deleted for good.
                Some(f) if a["purgeAfterMove"] != true || f.role == "trash" => {
                    a["value"] = json!(f.id);
                    if let Some(o) = a.as_object_mut() {
                        o.remove("archiveAll");
                    }
                    if kind == "move" && cx.imap && f.role == "all" {
                        a["archiveAll"] = json!(true);
                    }
                }
                _ => {
                    let name = val(&file["folders"][&value], "/name");
                    gaps.push(gap(
                        "folder",
                        "",
                        "",
                        if name.is_empty() { &value } else { &name },
                    ));
                    continue;
                }
            },
            "reply" => {
                let template = &file["templates"][&value];
                if !template.is_object() {
                    gaps.push(gap("unavailable", "", "reply", &val(&a, "/templateName")));
                    continue;
                }
                a["inlineTemplate"] = template.clone();
            }
            known if ACTIONS.contains(&known) => {}
            _ => {
                gaps.push(gap("unavailable", "", &kind, &value));
                continue;
            }
        }
        actions.push(a);
    }
    let folder = val(&rule, "/folder");
    if !matches!(folder.as_str(), "" | "*") {
        match place(&file["folders"], &folder, cx) {
            Some(f) => rule["folder"] = json!(f.id),
            None => {
                let name = val(&file["folders"][&folder], "/name");
                gaps.push(gap(
                    "folder",
                    "",
                    "",
                    if name.is_empty() { &folder } else { &name },
                ));
                rule["folder"] = json!("");
            }
        }
    }
    let nothing = actions.is_empty() || rule["conditions"].as_array().is_none_or(Vec::is_empty);
    if nothing && gaps.is_empty() {
        gaps.push(gap("nothing", "", "", ""));
    }
    rule["name"] = json!(name);
    rule["actions"] = json!(actions);
    rule["mode"] = json!(if rule["mode"] == "any" { "any" } else { "all" });
    rule["stop"] = json!(rule["stop"] == true);
    rule["enabled"] = json!(rule["enabled"] == true);
    Brought {
        name,
        rule: if nothing { Value::Null } else { rule },
        gaps,
    }
}

// Sieve.

/// One line without what would end a comment.
fn line(s: &str) -> String {
    s.chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .collect()
}
/// Text with nothing in it that `:matches` reads as a pattern.
fn literal(s: &str) -> String {
    s.replace('\\', "\\\\")
        .replace('*', "\\*")
        .replace('?', "\\?")
}
fn matching(op: &str, value: &str) -> Option<(&'static str, String)> {
    Some(match op {
        "contains" => (":contains", value.to_owned()),
        "equals" => (":is", value.to_owned()),
        "wildcard" => (":matches", value.replace('\\', "\\\\")),
        "starts with" => (":matches", format!("{}*", literal(value))),
        "ends with" => (":matches", format!("*{}", literal(value))),
        _ => return None,
    })
}
/// A Bareed condition as a Sieve test. None when the two don't match the same.
fn test(c: &Value, needs: &mut std::collections::BTreeSet<&'static str>) -> Option<String> {
    let (field, op) = (c["field"].as_str()?, c["op"].as_str().unwrap_or_default());
    let value = c["value"].as_str()?.trim();
    if value.is_empty() {
        return None;
    }
    let quote = super::super::quote;
    match field {
        "subject" => {
            let (how, text) = matching(op, value)?;
            Some(format!("header {how} \"subject\" {}", quote(&text)))
        }
        "sender" | "to" | "cc" | "bcc" => {
            let header = if field == "sender" { "from" } else { field };
            if op == "domain" {
                let domain = value.trim_start_matches('@');
                return Some(format!(
                    "address :domain :is \"{header}\" {}",
                    quote(domain)
                ));
            }
            let (how, text) = matching(op, value)?;
            Some(format!("address {how} \"{header}\" {}", quote(&text)))
        }
        "body" if op == "contains" => {
            needs.insert("body");
            Some(format!("body :text :contains {}", quote(value)))
        }
        "header" => {
            let (name, value) = match c["header"].as_str() {
                Some(name) => (name, value),
                None => value.split_once(':')?,
            };
            let (name, value) = (name.trim(), value.trim());
            if name.is_empty() || value.is_empty() || !name.bytes().all(|b| b.is_ascii_graphic()) {
                return None;
            }
            let (how, text) = matching(op, value)?;
            Some(format!("header {how} {} {}", quote(name), quote(&text)))
        }
        "reference" => Some(format!(
            "header :contains [\"references\", \"in-reply-to\"] {}",
            quote(value)
        )),
        // Sieve's are "more than" and "less than".
        "size at least" => Some(format!(
            "size :over {}",
            value.parse::<u64>().ok()?.checked_sub(1)?
        )),
        "size at most" => Some(format!(
            "size :under {}",
            value.parse::<u64>().ok()?.checked_add(1)?
        )),
        _ => None,
    }
}
fn commands(
    rule: &Value,
    folders: &[Folder],
    imap: bool,
    needs: &mut std::collections::BTreeSet<&'static str>,
    gaps: &mut Vec<Value>,
) -> Vec<String> {
    let quote = super::super::quote;
    let (mut marks, mut files) = (vec![], vec![]);
    for a in rule["actions"].as_array().into_iter().flatten() {
        let (kind, value) = (val(a, "/type"), val(a, "/value"));
        let mut flag = |command: &str, flag: &str| {
            needs.insert("imap4flags");
            marks.push(format!("{command} \"\\\\{flag}\";"));
        };
        match kind.as_str() {
            "mark read" => flag("addflag", "Seen"),
            "mark unread" => flag("removeflag", "Seen"),
            "flag" => flag("addflag", "Flagged"),
            "unflag" => flag("removeflag", "Flagged"),
            "move" if a["purgeAfterMove"] == true => files.push("discard;".to_owned()),
            "move" | "copy" => match folders.iter().find(|f| f.id == value) {
                Some(f) => {
                    let path = quote(if imap { &f.id } else { &f.name });
                    needs.insert("fileinto");
                    if kind == "copy" {
                        needs.insert("copy");
                        marks.push(format!("fileinto :copy {path};"));
                    } else {
                        files.push(format!("fileinto {path};"));
                    }
                }
                None => gaps.push(gap("folder", "", "", "")),
            },
            "redirect" => {
                needs.insert("copy");
                for to in value.split([',', ';']).filter(|s| !s.trim().is_empty()) {
                    marks.push(format!("redirect :copy {};", quote(to.trim())));
                }
            }
            _ => gaps.push(gap("sieve", "", named(&kind), "")),
        }
    }
    marks.extend(files);
    if !marks.is_empty() && rule["stop"] == true {
        marks.push("stop;".into());
    }
    marks
}
/// The rules as one Sieve script, with what each leaves out. A rule that is
/// off, or with a condition or an action Sieve can't say, is in the comments
/// alone: a part of it would take more mail, or do something else to it.
pub fn to_sieve(
    rules: &[Value],
    folders: &[Folder],
    templates: &Value,
    imap: bool,
) -> (String, Vec<(String, Vec<Value>)>) {
    let mut needs = std::collections::BTreeSet::new();
    let (mut code, mut left) = (String::new(), vec![]);
    for rule in rules {
        let rule = crate::rules::migrate_sweep_rule(rule);
        let name = crate::store::display_rule_name(&rule);
        let mut gaps = vec![];
        if rule["enabled"] != true {
            gaps.push(gap("off", "", "", ""));
        }
        let scope = crate::rules::rule_folder_scope(&rule);
        let inbox = folders.iter().any(|f| f.id == scope && f.role == "inbox");
        if !(scope.is_empty() || inbox) {
            gaps.push(gap("scope", "", "", ""));
        }
        let mut wanted = needs.clone();
        let mut tests = |part: &str| -> Vec<String> {
            let mut out = vec![];
            for c in rule[part].as_array().into_iter().flatten() {
                match test(c, &mut wanted) {
                    Some(t) => out.push(t),
                    None => gaps.push(gap("sieve", "", named(&val(c, "/field")), "")),
                }
            }
            out
        };
        let (mut when, unless) = (tests("conditions"), tests("exceptions"));
        let then = commands(&rule, folders, imap, &mut wanted, &mut gaps);
        // Nothing runs of a rule that a script can say only in part.
        let whole = gaps.is_empty() && !when.is_empty() && !then.is_empty();
        if whole {
            needs = wanted;
            if rule["mode"] == "any" && when.len() > 1 {
                when = vec![format!("anyof (\r\n    {}\r\n  )", when.join(",\r\n    "))];
            }
            if !unless.is_empty() {
                when.push(format!("not anyof ({})", unless.join(", ")));
            }
            let when = match when.as_slice() {
                [one] => one.clone(),
                _ => format!("allof (\r\n  {}\r\n)", when.join(",\r\n  ")),
            };
            code.push_str(&format!(
                "\r\n# {}\r\nif {when} {{\r\n  {}\r\n}}\r\n",
                line(&name),
                then.join("\r\n  ")
            ));
        }
        if !gaps.is_empty() {
            code.push_str(&format!("\r\n# Not in this script: {}\r\n", line(&name)));
            left.push((name, gaps));
        }
    }
    if !needs.is_empty() {
        let needs: Vec<String> = needs.iter().map(|n| format!("\"{n}\"")).collect();
        code.insert_str(0, &format!("require [{}];\r\n", needs.join(", ")));
    }
    let kept = STANDARD.encode(to_json(rules, folders, templates).to_string());
    let mut script = format!("{MARK}{}\r\n", mark(&code));
    for piece in kept.as_bytes().chunks(76) {
        script.push_str(KEPT);
        script.push_str(&String::from_utf8_lossy(piece));
        script.push_str("\r\n");
    }
    script.push_str(&code);
    (script, left)
}
/// Tells whether the script was changed since Bareed wrote it.
fn mark(code: &str) -> String {
    fnv(&code.replace('\r', ""))
}
/// The rules Bareed wrote above its script, unless the script was changed.
fn embedded(text: &str) -> Option<Value> {
    let (first, mut rest) = text.split_once('\n')?;
    let expected = first.trim_end().strip_prefix(MARK)?;
    let mut kept = String::new();
    while let Some(piece) = rest.strip_prefix(KEPT) {
        let (piece, after) = piece.split_once('\n')?;
        kept.push_str(piece.trim_end());
        rest = after;
    }
    if mark(rest) != expected {
        return None;
    }
    serde_json::from_slice(&STANDARD.decode(kept).ok()?).ok()
}
