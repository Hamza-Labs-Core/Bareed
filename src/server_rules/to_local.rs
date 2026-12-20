//! Server rules as Bareed rules: what a copy of a Microsoft rule, a Gmail
//! filter or a block of a Sieve script keeps, and what it has to leave out.
//!
//! A copy never matches more mail than the server rule does. A match Bareed
//! rules can't make (a regular expression, a header Bareed doesn't read) and
//! an action only a server can take (forwarding, replying, deleting for
//! good) are left out and named, and the copy is then made turned off.
use super::{Node, Script};
use crate::store::val;
use serde_json::{json, Value};

/// A folder of the account the rules are copied in.
pub struct Folder {
    pub id: String,
    pub name: String,
    pub role: String,
}
/// The account's folders, from its stored settings.
pub fn folders(config: &Value) -> Vec<Folder> {
    config["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["virtual"] != true)
        .map(|f| Folder {
            id: val(f, "/id"),
            name: val(f, "/name"),
            role: val(f, "/role"),
        })
        .filter(|f| !f.id.is_empty())
        .collect()
}
pub struct Context<'a> {
    pub account: &'a str,
    /// An IMAP mailbox archives to All Mail with a move that says so.
    pub imap: bool,
    pub folders: &'a [Folder],
    /// Gmail's label names, by label ID.
    pub labels: &'a Value,
}
/// How much of a server rule its copy keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// All of it: the copy is on when the server rule is.
    Full,
    /// At least one condition and one action: the copy is made turned off.
    Partial,
    /// Nothing Bareed rules can run: no copy is made.
    None,
}
/// One Bareed rule a server rule would be copied as.
#[derive(Clone, Debug)]
pub struct Copy {
    pub fit: Fit,
    pub name: String,
    /// The server rule's ID; with `#n` for the n-th block of a Sieve script
    /// that has several.
    pub server_id: String,
    /// Changes when what the server rule matches or does changes.
    pub fingerprint: String,
    /// The Bareed rule, null when nothing fits.
    pub rule: Value,
    /// What was left out (see `gap_text`).
    pub gaps: Vec<Value>,
}
/// Whether a copy of the same server rule is already among `existing`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    New,
    /// A copy exists, of the rule as it was before it changed on the server.
    Changed,
    Same,
}
pub fn known(copy: &Copy, existing: &[Value]) -> Known {
    let mut found = Known::New;
    if copy.server_id.is_empty() {
        return found;
    }
    for e in existing {
        if e["source"]["serverId"] == copy.server_id.as_str() {
            if e["source"]["fingerprint"] == copy.fingerprint.as_str() {
                return Known::Same;
            }
            found = Known::Changed;
        }
    }
    found
}
/// The sentence a left-out part is told with, by its kind; `named` when
/// there is something to name in it.
pub fn gap_template(kind: &str, named: bool) -> &'static str {
    match (kind, named) {
        ("folder", true) => "The folder {} wasn't found on this account",
        ("folder", false) => "The folder it moves mail to wasn't found on this account",
        ("combine", _) => "{} can't be combined with the other conditions in Bareed rules",
        ("branch", _) => {
            "It runs only when an earlier part of the script doesn't match, which Bareed rules can't keep"
        }
        ("always", _) => "It runs on every message, and Bareed rules need a condition",
        ("nothing", _) => "Nothing it does is available in Bareed rules",
        ("unread", _) => "Bareed couldn't read this script",
        ("words", _) => {
            "Gmail matches {} in the subject as whole words, and Bareed rules match it anywhere in the subject"
        }
        (_, true) => "{} isn't available in Bareed rules",
        (_, false) => "Part of it isn't available in Bareed rules",
    }
}
/// Every sentence `gap_template` can give.
#[cfg(test)]
pub const GAP_TEMPLATES: [&str; 10] = [
    "The folder {} wasn't found on this account",
    "The folder it moves mail to wasn't found on this account",
    "{} can't be combined with the other conditions in Bareed rules",
    "It runs only when an earlier part of the script doesn't match, which Bareed rules can't keep",
    "It runs on every message, and Bareed rules need a condition",
    "Nothing it does is available in Bareed rules",
    "Bareed couldn't read this script",
    "Gmail matches {} in the subject as whole words, and Bareed rules match it anywhere in the subject",
    "{} isn't available in Bareed rules",
    "Part of it isn't available in Bareed rules",
];
/// A left-out part as it is told, in the language shown now. `graph_label`
/// names a Microsoft condition or action by its key.
pub fn gap_text(gap: &Value, graph_label: &dyn Fn(&str) -> String) -> String {
    let key = val(gap, "/key");
    let label = val(gap, "/label");
    let label = if !key.is_empty() {
        graph_label(&key)
    } else if label.is_empty() {
        String::new()
    } else {
        crate::i18n::tr_str(&label)
    };
    let value = val(gap, "/value");
    let what = [label.trim(), value.trim()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let what = crate::bidi::strip_bidi_controls(&what);
    let template = crate::i18n::tr_str(gap_template(&val(gap, "/t"), !what.is_empty()));
    template.replacen("{}", &what, 1)
}
/// The Bareed rules `rule` would be copied as: one, or one for each block
/// of a Sieve script. `name` is the rule's name as Rules lists it.
pub fn map(rule: &Value, name: &str, cx: &Context) -> Vec<Copy> {
    let id = rule_id(rule);
    let name = if name.trim().is_empty() {
        id
    } else {
        name.trim()
    };
    if rule["criteria"].is_object() || rule["action"].is_object() {
        vec![gmail(rule, name, cx)]
    } else if rule["script"].is_string() || rule["Sieve"].is_string() {
        sieve(rule, name, cx)
    } else {
        vec![graph(rule, name, cx)]
    }
}
/// What copying `rules` did, and the rules (by their place in `rules`) that
/// were copied whole and can be turned off on the server.
pub struct Outcome {
    pub report: Value,
    pub whole: Vec<usize>,
}
/// Copies `rules` in the order given: each copy not already among
/// `existing` is handed to `save`, which stores it and answers its ID.
pub fn copy_all(
    rules: &[Value],
    names: &[String],
    cx: &Context,
    existing: &mut Vec<Value>,
    save: &mut dyn FnMut(&Value) -> crate::Result<String>,
) -> Outcome {
    let (mut copied, mut partial, mut already) = (0u64, 0u64, 0u64);
    let mut skipped = vec![];
    let mut failed = vec![];
    let mut whole = vec![];
    for (k, r) in rules.iter().enumerate() {
        let name = names.get(k).map_or("", String::as_str);
        let copies = map(r, name, cx);
        let mut all = !copies.is_empty();
        for c in copies {
            if c.fit == Fit::None {
                all = false;
                skipped.push(json!({"label": c.name, "gaps": c.gaps}));
                continue;
            }
            if c.fit == Fit::Partial {
                all = false;
            }
            let state = known(&c, existing);
            if state == Known::Same {
                already += 1;
                continue;
            }
            let mut rule = c.rule.clone();
            if state == Known::Changed {
                rule["name"] = json!(crate::i18n::tr1("{} (updated)", &c.name));
            }
            match save(&rule) {
                Ok(id) => {
                    rule["id"] = json!(id);
                    existing.push(rule);
                    if c.fit == Fit::Full {
                        copied += 1;
                    } else {
                        partial += 1;
                    }
                }
                Err(e) => {
                    all = false;
                    failed.push(json!({"label": c.name, "problem": e.to_string()}));
                }
            }
        }
        if all && enabled(r) && r["isReadOnly"] != true && r["hasError"] != true {
            whole.push(k);
        }
    }
    Outcome {
        report: json!({"copied": copied, "partial": partial, "already": already, "skipped": skipped, "failed": failed}),
        whole,
    }
}
fn rule_id(r: &Value) -> &str {
    r["id"]
        .as_str()
        .or_else(|| r["ID"].as_str())
        .unwrap_or_default()
}
fn enabled(r: &Value) -> bool {
    r["isEnabled"] == true || r["enabled"] == true || r["Status"] == 1
}
fn is_set(v: &Value) -> bool {
    !(v.is_null() || *v == false || v.as_array().is_some_and(Vec::is_empty))
}
fn gap(kind: &str, key: &str, label: &str, value: &str) -> Value {
    json!({"t": kind, "key": key, "label": label, "value": value})
}
fn cond(field: &str, op: &str, value: &str) -> Value {
    json!({"field": field, "op": op, "value": value})
}
fn act(kind: &str) -> Value {
    json!({"type": kind})
}
fn fnv(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}
/// `v` written the same way whatever order its fields came in, without the
/// fields a server leaves unset.
fn canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(o) => {
            let mut fields: Vec<(&String, &Value)> = o.iter().filter(|(_, x)| is_set(x)).collect();
            fields.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (k, x) in fields {
                out.push_str(k);
                out.push(':');
                canonical(x, out);
                out.push(',');
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for x in a {
                canonical(x, out);
                out.push(',');
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}
fn by_role<'a>(cx: &'a Context, role: &str) -> Option<&'a Folder> {
    cx.folders.iter().find(|f| f.role == role)
}
fn by_path<'a>(cx: &'a Context, path: &str) -> Option<&'a Folder> {
    cx.folders
        .iter()
        .find(|f| f.id == path)
        .or_else(|| cx.folders.iter().find(|f| f.name == path))
        .or_else(|| cx.folders.iter().find(|f| f.id.eq_ignore_ascii_case(path)))
}
fn move_to(cx: &Context, f: &Folder) -> Value {
    let mut action = json!({"type": "move", "value": f.id});
    if cx.imap && f.role == "all" {
        action["archiveAll"] = json!(true);
    }
    action
}
/// A rule being put together.
#[derive(Default)]
struct Draft {
    /// What must all hold. Each is one condition, or several of which any
    /// may hold, with what to say if those can't be kept.
    groups: Vec<(Vec<Value>, Value)>,
    /// The server rule runs when any one of its conditions holds.
    any: bool,
    exceptions: Vec<Value>,
    actions: Vec<Value>,
    moved: bool,
    stop: bool,
    gaps: Vec<Value>,
}
impl Draft {
    fn finish(
        mut self,
        name: &str,
        on: bool,
        server_id: String,
        fingerprint: String,
        cx: &Context,
    ) -> Copy {
        let groups = std::mem::take(&mut self.groups);
        let mut mode = "all";
        let mut conditions: Vec<Value> = vec![];
        if self.any {
            mode = "any";
            for (found, _) in groups {
                conditions.extend(found);
            }
        } else {
            // Bareed rules hold all of their conditions or any of them, never
            // a mix: several values for one condition can't be kept beside
            // other conditions.
            let (single, several): (Vec<_>, Vec<_>) =
                groups.into_iter().partition(|(found, _)| found.len() == 1);
            let mut several = several.into_iter();
            if single.is_empty() {
                if let Some((found, _)) = several.next() {
                    mode = "any";
                    conditions = found;
                }
            } else {
                for (found, _) in single {
                    conditions.extend(found);
                }
            }
            for (_, what) in several {
                self.gaps.push(what);
            }
        }
        if conditions.len() < 2 {
            mode = "all";
        }
        // A move comes last, after what marks the message.
        self.actions.sort_by_key(|a| a["type"] == "move");
        if conditions.is_empty() && self.gaps.is_empty() {
            self.gaps.push(gap("always", "", "", ""));
        }
        if self.actions.is_empty() && self.gaps.is_empty() {
            self.gaps.push(gap("nothing", "", "", ""));
        }
        let fit = if conditions.is_empty() || self.actions.is_empty() {
            Fit::None
        } else if self.gaps.is_empty() {
            Fit::Full
        } else {
            Fit::Partial
        };
        let rule = if fit == Fit::None {
            Value::Null
        } else {
            let mut source =
                json!({"account": cx.account, "serverId": server_id, "fingerprint": fingerprint});
            if !self.gaps.is_empty() {
                source["gaps"] = json!(self.gaps);
            }
            json!({
                "name": name,
                "enabled": on && fit == Fit::Full,
                "mode": mode,
                "stop": self.stop,
                "conditions": conditions,
                "exceptions": self.exceptions,
                "actions": self.actions,
                "source": source,
            })
        };
        Copy {
            fit,
            name: name.to_owned(),
            server_id,
            fingerprint,
            rule,
            gaps: self.gaps,
        }
    }
}
/// One condition for each of `fields` and each of `values`.
fn each(fields: &[&str], op: &str, values: &[String]) -> Vec<Value> {
    let mut out = vec![];
    for value in values {
        for field in fields {
            out.push(cond(field, op, value));
        }
    }
    out
}

// Microsoft rules.

fn texts(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().or_else(|| x["emailAddress"]["address"].as_str()))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}
fn shown(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.to_owned();
    }
    if v.is_array() {
        return texts(v).join("; ");
    }
    if let Some(n) = v.as_u64() {
        return n.to_string();
    }
    String::new()
}
/// The conditions a Microsoft condition is in Bareed rules: any of them
/// holding is the condition holding. Empty when there is none.
fn graph_conditions(key: &str, v: &Value) -> Vec<Value> {
    let values = texts(v);
    match key {
        "subjectContains" => each(&["subject"], "contains", &values),
        "bodyContains" => each(&["body"], "contains", &values),
        "senderContains" => each(&["sender"], "contains", &values),
        "bodyOrSubjectContains" => each(&["subject", "body"], "contains", &values),
        "fromAddresses" => each(&["sender"], "equals", &values),
        "sentToAddresses" => each(&["to", "cc"], "equals", &values),
        "recipientContains" => each(&["to", "cc"], "contains", &values),
        "categories" => each(&["category"], "equals", &values),
        "hasAttachments" if *v == true => vec![cond("attachments", "equals", "yes")],
        "importance" => v
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|s| vec![cond("importance", "equals", s)])
            .unwrap_or_default(),
        _ => vec![],
    }
}
fn graph(r: &Value, name: &str, cx: &Context) -> Copy {
    let mut d = Draft::default();
    for (k, v) in r["conditions"].as_object().into_iter().flatten() {
        if !is_set(v) {
            continue;
        }
        let found = graph_conditions(k, v);
        if found.is_empty() {
            d.gaps.push(gap("unavailable", k, "", &shown(v)));
        } else {
            d.groups.push((found, gap("combine", k, "", &shown(v))));
        }
    }
    for (k, v) in r["exceptions"].as_object().into_iter().flatten() {
        if !is_set(v) {
            continue;
        }
        // The rule holds back when any exception holds, as a Bareed rule does.
        let found = graph_conditions(k, v);
        if found.is_empty() {
            d.gaps.push(gap("unavailable", k, "", &shown(v)));
        } else {
            d.exceptions.extend(found);
        }
    }
    for (k, v) in r["actions"].as_object().into_iter().flatten() {
        if !is_set(v) {
            continue;
        }
        match k.as_str() {
            "stopProcessingRules" => d.stop = true,
            "markAsRead" => d.actions.push(act("mark read")),
            "assignCategories" => {
                for category in texts(v) {
                    d.actions
                        .push(json!({"type": "categorize", "value": category}));
                }
            }
            "moveToFolder" => match v
                .as_str()
                .and_then(|id| cx.folders.iter().find(|f| f.id == id))
            {
                Some(f) => d.actions.push(move_to(cx, f)),
                None => d.gaps.push(gap("folder", "", "", "")),
            },
            "delete" => match by_role(cx, "trash") {
                Some(f) => d.actions.push(move_to(cx, f)),
                None => d.gaps.push(gap("unavailable", k, "", "")),
            },
            _ => {
                let value = if k.ends_with("Folder") {
                    v.as_str()
                        .and_then(|id| cx.folders.iter().find(|f| f.id == id))
                        .map(|f| f.name.clone())
                        .unwrap_or_default()
                } else {
                    shown(v)
                };
                d.gaps.push(gap("unavailable", k, "", &value));
            }
        }
    }
    let mut print = String::new();
    for part in ["conditions", "exceptions", "actions"] {
        canonical(&r[part], &mut print);
    }
    d.finish(name, enabled(r), rule_id(r).to_owned(), fnv(&print), cx)
}

// Gmail filters.

/// The addresses a Gmail From or To names, as conditions on `fields`: any
/// holding is the criterion holding. None when it names anything else (a
/// word of a name, a search operator), which Bareed rules can't match.
fn gmail_addresses(v: &str, fields: &[&str]) -> Option<Vec<Value>> {
    let t = v.trim();
    let braces = t.len() > 1 && t.starts_with('{') && t.ends_with('}');
    let parens = t.len() > 1 && t.starts_with('(') && t.ends_with(')');
    let inner = if braces || parens {
        &t[1..t.len() - 1]
    } else {
        t
    };
    let parts: Vec<&str> = if braces {
        inner.split_whitespace().collect()
    } else {
        inner
            .split(" OR ")
            .flat_map(|p| p.split(['|', ',']))
            .collect()
    };
    let mut out = vec![];
    for part in parts {
        let p = part.trim().trim_matches('"');
        if p.is_empty()
            || p.starts_with('-')
            || p.chars()
                .any(|c| c.is_whitespace() || "(){}\"*:<>".contains(c))
        {
            return None;
        }
        match p.split_once('@') {
            Some((local, domain)) if !domain.is_empty() && !domain.contains('@') => {
                for field in fields {
                    out.push(cond(
                        field,
                        // "@domain" is everyone at the domain.
                        match local {
                            "" => "ends with",
                            _ => "equals",
                        },
                        p,
                    ));
                }
            }
            // A domain alone: mail from it, or from a part of it.
            None if p.contains('.') && !p.starts_with('.') && !p.ends_with('.') => {
                for field in fields {
                    out.push(cond(field, "ends with", &format!("@{p}")));
                    out.push(cond(field, "ends with", &format!(".{p}")));
                }
            }
            _ => return None,
        }
    }
    (!out.is_empty()).then_some(out)
}
/// The words a Gmail Subject asks for: a quoted phrase as one, or every
/// word. None when it uses a search operator. Gmail matches them as whole
/// words, which Bareed rules can't.
fn gmail_words(v: &str) -> Option<Vec<String>> {
    let s = v.trim();
    let quoted = s.len() > 1 && s.starts_with('"') && s.ends_with('"');
    let p = if quoted { &s[1..s.len() - 1] } else { s };
    if p.trim().is_empty() || p.chars().any(|c| "\"(){}|*".contains(c)) {
        return None;
    }
    if quoted {
        return Some(vec![p.trim().to_owned()]);
    }
    let words: Vec<&str> = p.split_whitespace().collect();
    if words
        .iter()
        .any(|w| matches!(*w, "OR" | "AND" | "AROUND") || w.starts_with('-') || w.starts_with('+'))
    {
        return None;
    }
    Some(words.into_iter().map(str::to_owned).collect())
}
fn gmail(r: &Value, name: &str, cx: &Context) -> Copy {
    let mut d = Draft::default();
    let c = &r["criteria"];
    let senders: &[&str] = &["sender"];
    let recipients: &[&str] = &["to", "cc"];
    for (key, label, fields) in [("from", "From", senders), ("to", "To", recipients)] {
        let v = val(c, &format!("/{key}"));
        if v.trim().is_empty() {
            continue;
        }
        match gmail_addresses(&v, fields) {
            Some(found) => d.groups.push((found, gap("combine", "", label, v.trim()))),
            None => d.gaps.push(gap("unavailable", "", label, v.trim())),
        }
    }
    let subject = val(c, "/subject");
    if !subject.trim().is_empty() {
        match gmail_words(&subject) {
            Some(words) => {
                // Gmail matches whole words; "contains" also finds them
                // inside longer words, so the copy waits for a look.
                d.gaps.push(gap("words", "", "", subject.trim()));
                for word in words {
                    d.groups.push((
                        vec![cond("subject", "contains", &word)],
                        gap("combine", "", "Subject", &word),
                    ));
                }
            }
            None => d
                .gaps
                .push(gap("unavailable", "", "Subject", subject.trim())),
        }
    }
    for (key, label) in [("query", "Has the words"), ("negatedQuery", "Doesn't have")] {
        let v = val(c, &format!("/{key}"));
        if !v.trim().is_empty() {
            d.gaps.push(gap("unavailable", "", label, v.trim()));
        }
    }
    if c["hasAttachment"] == true {
        d.groups.push((
            vec![cond("attachments", "equals", "yes")],
            gap("combine", "", "Has attachment", ""),
        ));
    }
    if c["size"].is_number() {
        let size = format!("{} {}", val(c, "/sizeComparison"), c["size"]);
        d.gaps.push(gap("unavailable", "", "Size", size.trim()));
    }
    let ids = |key: &str| -> Vec<String> {
        r["action"][key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let add = ids("addLabelIds");
    let remove = ids("removeLabelIds");
    let has = |list: &[String], id: &str| list.iter().any(|x| x == id);
    // Trash and Spam are folders here; a label with Skip the Inbox is a
    // move to its folder, and a label alone is a category.
    let mut filed = false;
    if has(&add, "TRASH") {
        filed = true;
        match by_role(cx, "trash") {
            Some(f) => d.actions.push(move_to(cx, f)),
            None => d.gaps.push(gap("unavailable", "", "Delete it", "")),
        }
    } else if has(&add, "SPAM") {
        filed = true;
        match by_role(cx, "junk") {
            Some(f) => d.actions.push(move_to(cx, f)),
            None => d
                .gaps
                .push(gap("unavailable", "", "Apply the label", "SPAM")),
        }
    }
    let archive = has(&remove, "INBOX");
    for id in add.iter().filter(|id| id.starts_with("Label_")) {
        let Some(label) = cx.labels[id.as_str()]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        else {
            d.gaps.push(gap("unavailable", "", "Apply the label", id));
            continue;
        };
        if archive && !filed {
            filed = true;
            match by_path(cx, label) {
                Some(f) => d.actions.push(move_to(cx, f)),
                None => d.gaps.push(gap("folder", "", "", label)),
            }
        } else {
            d.actions
                .push(json!({"type": "categorize", "value": label}));
        }
    }
    if archive && !filed {
        match by_role(cx, "archive").or_else(|| by_role(cx, "all").filter(|_| cx.imap)) {
            Some(f) => d.actions.push(move_to(cx, f)),
            None => d
                .gaps
                .push(gap("unavailable", "", "Skip the Inbox (Archive it)", "")),
        }
    }
    if has(&remove, "UNREAD") {
        d.actions.push(act("mark read"));
    }
    if has(&add, "STARRED") {
        d.actions.push(act("flag"));
    }
    for id in &add {
        if !id.starts_with("Label_") && !matches!(id.as_str(), "TRASH" | "SPAM" | "STARRED") {
            d.gaps.push(gap("unavailable", "", "Apply the label", id));
        }
    }
    for id in &remove {
        match id.as_str() {
            "INBOX" | "UNREAD" => {}
            "SPAM" => d
                .gaps
                .push(gap("unavailable", "", "Never send it to Spam", "")),
            _ => d.gaps.push(gap("unavailable", "", "Labels removed", id)),
        }
    }
    let forward = val(&r["action"], "/forward");
    if !forward.trim().is_empty() {
        d.gaps
            .push(gap("unavailable", "", "Forward it to", forward.trim()));
    }
    let mut print = String::new();
    canonical(c, &mut print);
    canonical(&r["action"], &mut print);
    // A Gmail filter is on for as long as it exists.
    d.finish(name, true, rule_id(r).to_owned(), fnv(&print), cx)
}

// Sieve scripts (IMAP servers and Proton).

/// A test's or command's arguments: its tags, and its strings and lists.
struct Operands {
    tags: Vec<String>,
    lists: Vec<Vec<String>>,
    comparator: String,
}
fn operands(ast: &Script, n: &Node) -> Operands {
    let mut out = Operands {
        tags: vec![],
        lists: vec![],
        comparator: String::new(),
    };
    let mut rest = n.operands.iter();
    while let Some(op) = rest.next() {
        let Some(tokens) = n.args.get(op.clone()) else {
            continue;
        };
        let raw: Vec<&str> = tokens.iter().map(|r| &ast.source[r.clone()]).collect();
        if raw.len() == 1 && raw[0].starts_with(':') {
            let tag = raw[0].to_ascii_lowercase();
            if tag == ":comparator" {
                out.comparator = rest
                    .next()
                    .and_then(|next| n.args.get(next.clone()))
                    .and_then(|tokens| tokens.first())
                    .map(|r| super::decode(&ast.source[r.clone()]).to_ascii_lowercase())
                    .unwrap_or_default();
            } else {
                out.tags.push(tag);
            }
        } else {
            out.lists
                .push(raw.iter().map(|s| super::decode(s)).collect());
        }
    }
    out
}
fn has_variable(o: &Operands) -> bool {
    o.lists.iter().flatten().any(|s| s.contains("${"))
}
/// A piece of a script as written, on one line.
fn snippet(ast: &Script, n: &Node) -> String {
    let text = ast.source[n.span.clone()]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().count() > 80 {
        format!("{}…", text.chars().take(80).collect::<String>())
    } else {
        text
    }
}
/// The conditions a Sieve test is in Bareed rules: any of them holding is
/// the test holding. None when Bareed rules can't make the same match.
fn sieve_leaf(ast: &Script, n: &Node, vars: bool) -> Option<Vec<Value>> {
    let o = operands(ast, n);
    let known = |t: &String| {
        matches!(
            t.as_str(),
            ":is" | ":contains" | ":matches" | ":all" | ":localpart" | ":domain" | ":text"
        )
    };
    // Bareed rules match without regard to case, as these comparators do.
    if !o.tags.iter().all(known)
        || !matches!(
            o.comparator.as_str(),
            "" | "i;ascii-casemap" | "i;unicode-casemap"
        )
    {
        return None;
    }
    if vars && has_variable(&o) {
        return None;
    }
    let has = |t: &str| o.tags.iter().any(|x| x == t);
    let kind = [":contains", ":matches", ":is"]
        .into_iter()
        .find(|t| has(t))
        .unwrap_or(":is");
    let part = [":localpart", ":domain", ":all"]
        .into_iter()
        .find(|t| has(t))
        .unwrap_or(":all");
    let parted = has(":all") || has(":localpart") || has(":domain");
    let mut out = vec![];
    match n.key.as_str() {
        "header" | "address" => {
            let address = n.key == "address";
            if o.lists.len() != 2 || has(":text") || (!address && parted) {
                return None;
            }
            for name in &o.lists[0] {
                let field = match name.to_ascii_lowercase().as_str() {
                    "subject" if !address => "subject",
                    "from" => "sender",
                    "to" => "to",
                    "cc" => "cc",
                    _ => return None,
                };
                for value in &o.lists[1] {
                    // Bareed rules look for a value without the spaces around
                    // it, which would match more mail than the server does.
                    if value.trim().is_empty() || value.trim().len() != value.len() {
                        return None;
                    }
                    let (op, text) = if !address && field != "subject" {
                        // The header holds a name too; only "contains" finds
                        // the same mail in the address alone.
                        if kind != ":contains" {
                            return None;
                        }
                        ("contains", value.clone())
                    } else {
                        match (part, kind) {
                            (":all", ":is") => ("equals", value.clone()),
                            (":all", ":contains") => ("contains", value.clone()),
                            (":all", ":matches") if !value.contains('\\') => {
                                ("wildcard", value.clone())
                            }
                            (":domain", ":is") => ("ends with", format!("@{value}")),
                            (":localpart", ":is") => ("starts with", format!("{value}@")),
                            _ => return None,
                        }
                    };
                    out.push(cond(field, op, &text));
                }
            }
        }
        "body" => {
            if o.lists.len() != 1 || kind != ":contains" || parted {
                return None;
            }
            for value in &o.lists[0] {
                if value.trim().is_empty() || value.trim().len() != value.len() {
                    return None;
                }
                out.push(cond("body", "contains", value));
            }
        }
        _ => return None,
    }
    (!out.is_empty()).then_some(out)
}
fn sieve_leaves(ast: &Script, ids: &[usize], vars: bool) -> Option<Vec<Value>> {
    let mut out = vec![];
    for &id in ids {
        out.extend(sieve_leaf(ast, &ast.nodes[id], vars)?);
    }
    (!out.is_empty()).then_some(out)
}
/// One of the tests that must all hold.
fn sieve_part(ast: &Script, id: usize, vars: bool, d: &mut Draft) {
    let n = &ast.nodes[id];
    match n.key.as_str() {
        "allof" => {
            for &child in &n.children {
                sieve_part(ast, child, vars, d);
            }
        }
        "true" => {}
        "anyof" => match sieve_leaves(ast, &n.children, vars) {
            Some(found) => d
                .groups
                .push((found, gap("combine", "", "", &snippet(ast, n)))),
            None => d.gaps.push(gap("unavailable", "", "", &snippet(ast, n))),
        },
        // "Not this" is an exception when Bareed rules can match "this".
        "not" => {
            let found = n.children.first().and_then(|&inner| {
                let m = &ast.nodes[inner];
                match m.key.as_str() {
                    "anyof" => sieve_leaves(ast, &m.children, vars),
                    "allof" if m.children.len() == 1 => sieve_leaves(ast, &m.children, vars),
                    _ => sieve_leaf(ast, m, vars),
                }
            });
            match found {
                Some(found) => d.exceptions.extend(found),
                None => d.gaps.push(gap("unavailable", "", "", &snippet(ast, n))),
            }
        }
        _ => match sieve_leaf(ast, n, vars) {
            Some(found) => d
                .groups
                .push((found, gap("combine", "", "", &snippet(ast, n)))),
            None => d.gaps.push(gap("unavailable", "", "", &snippet(ast, n))),
        },
    }
}
/// The test of an `if` or `elsif`.
fn sieve_test(ast: &Script, id: usize, vars: bool, d: &mut Draft) {
    let n = &ast.nodes[id];
    match n.key.as_str() {
        "anyof" => {
            let mut all = vec![];
            for &child in &n.children {
                match sieve_leaf(ast, &ast.nodes[child], vars) {
                    Some(found) => all.extend(found),
                    None => {
                        d.gaps
                            .push(gap("unavailable", "", "", &snippet(ast, &ast.nodes[child])))
                    }
                }
            }
            if !all.is_empty() {
                d.any = true;
                d.groups.push((all, Value::Null));
            }
        }
        "not" => d.gaps.push(gap("unavailable", "", "", &snippet(ast, n))),
        _ => sieve_part(ast, id, vars, d),
    }
}
/// What an earlier branch matches, as the exceptions of a later one. None
/// when Bareed rules can't say "unless the earlier branch matched".
fn branch_exceptions(ast: &Script, id: usize, vars: bool) -> Option<Vec<Value>> {
    let n = &ast.nodes[id];
    match n.key.as_str() {
        "anyof" => sieve_leaves(ast, &n.children, vars),
        "allof" if n.children.len() == 1 => branch_exceptions(ast, n.children[0], vars),
        "allof" | "not" | "true" | "false" => None,
        _ => sieve_leaf(ast, n, vars),
    }
}
fn sieve_commands(ast: &Script, ids: &[usize], vars: bool, cx: &Context, d: &mut Draft) {
    for &id in ids {
        let n = &ast.nodes[id];
        let o = operands(ast, n);
        let plain = o.comparator.is_empty() && !(vars && has_variable(&o));
        match n.key.as_str() {
            "keep" if o.tags.is_empty() => {}
            "stop" => {
                d.stop = true;
                break;
            }
            "fileinto"
                if plain
                    && !d.moved
                    && o.tags.iter().all(|t| t == ":create")
                    && o.lists.len() == 1
                    && o.lists[0].len() == 1 =>
            {
                d.moved = true;
                let path = &o.lists[0][0];
                match by_path(cx, path) {
                    Some(f) => d.actions.push(move_to(cx, f)),
                    None => d.gaps.push(gap("folder", "", "", path)),
                }
            }
            "addflag" | "setflag" | "removeflag"
                if plain && o.tags.is_empty() && o.lists.len() == 1 =>
            {
                let on = n.key != "removeflag";
                for flag in o.lists[0].iter().flat_map(|s| s.split_whitespace()) {
                    match flag.to_ascii_lowercase().as_str() {
                        "\\seen" => {
                            d.actions
                                .push(act(if on { "mark read" } else { "mark unread" }))
                        }
                        "\\flagged" => d.actions.push(act(if on { "flag" } else { "unflag" })),
                        _ => d
                            .gaps
                            .push(gap("unavailable", "", "", &format!("{} {flag}", n.key))),
                    }
                }
            }
            _ => d.gaps.push(gap("unavailable", "", "", &snippet(ast, n))),
        }
    }
}
/// One `if`, `elsif` or `else` with the branches before it in its chain.
fn sieve_block(ast: &Script, id: usize, earlier: &[usize], vars: bool, cx: &Context) -> Draft {
    let n = &ast.nodes[id];
    let mut d = Draft::default();
    if n.key == "else" {
        d.gaps.push(gap("branch", "", "", ""));
        return d;
    }
    let Some((&test, commands)) = n.children.split_first() else {
        return d;
    };
    sieve_test(ast, test, vars, &mut d);
    let mut kept = true;
    for &branch in earlier {
        match ast.nodes[branch]
            .children
            .first()
            .and_then(|&t| branch_exceptions(ast, t, vars))
        {
            Some(found) => d.exceptions.extend(found),
            None => kept = false,
        }
    }
    if !kept {
        d.gaps.push(gap("branch", "", "", ""));
    }
    sieve_commands(ast, commands, vars, cx, &mut d);
    d
}
/// Proton starts its scripts with a block that leaves spam alone.
fn spam_guard(ast: &Script, n: &Node) -> bool {
    fn only_spam(ast: &Script, id: usize) -> bool {
        let t = &ast.nodes[id];
        match t.key.as_str() {
            "allof" | "anyof" | "not" => {
                !t.children.is_empty() && t.children.iter().all(|&child| only_spam(ast, child))
            }
            "environment" | "spamtest" => true,
            _ => false,
        }
    }
    let Some((&test, commands)) = n.children.split_first() else {
        return false;
    };
    only_spam(ast, test) && commands.len() == 1 && ast.nodes[commands[0]].key == "return"
}
/// The variable Bareed's own editor writes a literal `$` with.
fn dollar_helper(ast: &Script, n: &Node) -> bool {
    let args = ast.args(n);
    n.key == "set" && args.len() == 2 && args[1] == "$" && args[0].starts_with("bareed_dollar")
}
fn sieve(r: &Value, name: &str, cx: &Context) -> Vec<Copy> {
    let id = rule_id(r);
    let source = r["script"]
        .as_str()
        .or_else(|| r["Sieve"].as_str())
        .unwrap_or("");
    let on = enabled(r);
    let Ok(ast) = Script::parse(source) else {
        let mut d = Draft::default();
        d.gaps.push(gap("unread", "", "", ""));
        return vec![d.finish(name, false, id.to_owned(), fnv(source), cx)];
    };
    let vars = ast
        .required()
        .iter()
        .any(|s| s.eq_ignore_ascii_case("variables"));
    // Each draft with the text its fingerprint is taken from.
    let mut drafts: Vec<(Draft, String)> = vec![];
    let mut chain: Vec<usize> = vec![];
    let mut loose = false;
    for &root in &ast.roots {
        let n = &ast.nodes[root];
        let text = &ast.source[n.span.clone()];
        match n.key.as_str() {
            "require" | "keep" => {}
            "set" if dollar_helper(&ast, n) => {}
            // Nothing after it runs.
            "stop" => break,
            "if" => {
                loose = false;
                chain.clear();
                if !spam_guard(&ast, n) {
                    drafts.push((sieve_block(&ast, root, &[], vars, cx), text.to_owned()));
                    chain.push(root);
                }
            }
            "elsif" | "else" => {
                loose = false;
                let mut print = String::new();
                for &branch in &chain {
                    print.push_str(&ast.source[ast.nodes[branch].span.clone()]);
                    print.push('\n');
                }
                print.push_str(text);
                drafts.push((sieve_block(&ast, root, &chain, vars, cx), print));
                chain.push(root);
            }
            // A command outside any `if` runs on every message.
            _ => {
                chain.clear();
                if !loose {
                    loose = true;
                    let mut d = Draft::default();
                    d.gaps.push(gap("always", "", "", ""));
                    drafts.push((d, text.to_owned()));
                }
            }
        }
    }
    if drafts.is_empty() {
        let mut d = Draft::default();
        d.gaps.push(gap("nothing", "", "", ""));
        return vec![d.finish(name, false, id.to_owned(), fnv(source), cx)];
    }
    let several = drafts.len() > 1;
    drafts
        .into_iter()
        .enumerate()
        .map(|(i, (d, text))| {
            if several {
                d.finish(
                    &format!("{name} ({})", i + 1),
                    on,
                    format!("{id}#{}", i + 1),
                    fnv(&text),
                    cx,
                )
            } else {
                d.finish(name, on, id.to_owned(), fnv(&text), cx)
            }
        })
        .collect()
}

#[cfg(test)]
mod tests;
