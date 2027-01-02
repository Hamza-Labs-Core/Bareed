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

/// Exact Outlook folder identity in the `bareed-rules` v1 interchange format:
/// ordered raw segment names from top-level down to the folder (`path`) and
/// the role of the top-level folder (`topRole`).
#[derive(Clone, Debug, PartialEq, Eq)]
struct OutlookIdentity {
    path: Vec<String>,
    top_role: String,
}

/// Whether a folder name could be read as a path (Outlook `" / "`, IMAP `"/"`
/// or `"INBOX."`), matching web #308's `readsAsPath`.
fn reads_as_path(name: &str) -> bool {
    name.contains('/')
        || name
            .as_bytes()
            .get(..6)
            .is_some_and(|head| head.eq_ignore_ascii_case(b"inbox."))
}

fn valid_top_role(role: &str) -> bool {
    matches!(
        role,
        "" | "inbox" | "archive" | "trash" | "junk" | "sent" | "drafts" | "outbox"
    )
}

fn is_own_id(id: &str) -> bool {
    crate::store::mailboxes::split(id).is_none()
}

fn is_own_folder(f: &Folder) -> bool {
    is_own_id(&f.id)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum TreeCheck<'a> {
    /// Unique folder row, and every reachable ancestor ID is unique and acyclic.
    Unique(&'a Folder),
    /// No folder row has this ID.
    Missing,
    /// The leaf ID or an ancestor ID appears more than once (or cycles).
    DuplicateOrCycle,
}

fn check_outlook_tree<'a>(folders: &'a [Folder], id: &str) -> TreeCheck<'a> {
    let mut iter = folders.iter().filter(|f| f.id == id);
    let Some(leaf) = iter.next() else {
        return TreeCheck::Missing;
    };
    if iter.next().is_some() {
        return TreeCheck::DuplicateOrCycle;
    }
    let mut seen = vec![leaf.id.as_str()];
    let mut cur = leaf;
    while let Some(pid) = cur.parent_id.as_deref().filter(|p| !p.is_empty()) {
        if seen.contains(&pid) {
            return TreeCheck::DuplicateOrCycle;
        }
        let mut parents = folders.iter().filter(|p| p.id == pid);
        let Some(parent) = parents.next() else {
            break;
        };
        if parents.next().is_some() {
            return TreeCheck::DuplicateOrCycle;
        }
        seen.push(parent.id.as_str());
        cur = parent;
    }
    TreeCheck::Unique(leaf)
}

/// Exact segment lineage for an Outlook folder from its stored tree metadata
/// (`parentFolderId` and flattened `name` built as `"{parent} / {displayName}"`).
/// Returns `None` when tree metadata is missing, orphaned, cyclic, duplicated,
/// or inconsistent with `name`.
fn outlook_identity(folders: &[Folder], folder: &Folder) -> Option<OutlookIdentity> {
    if !matches!(check_outlook_tree(folders, &folder.id), TreeCheck::Unique(_)) {
        return None;
    }
    let mut chain = vec![folder];
    loop {
        let cur = *chain.last()?;
        match cur.parent_id.as_deref() {
            None => return None,
            Some("") => break,
            Some(pid) => {
                if chain.iter().any(|seen| seen.id == pid) {
                    return None;
                }
                let mut parents = folders.iter().filter(|p| p.id == pid);
                let parent = parents.next()?;
                if parents.next().is_some() {
                    return None;
                }
                chain.push(parent);
            }
        }
    }
    chain.reverse();
    let mut path = Vec::with_capacity(chain.len());
    path.push(chain[0].name.clone());
    for pair in chain.windows(2) {
        let (parent, child) = (pair[0], pair[1]);
        let segment = child
            .name
            .strip_prefix(parent.name.as_str())?
            .strip_prefix(" / ")?;
        path.push(segment.to_owned());
    }
    Some(OutlookIdentity {
        path,
        top_role: chain[0].role.clone(),
    })
}

fn folder_record(folders: &[Folder], f: &Folder, outlook: bool) -> Value {
    let mut record = json!({"name": f.name, "role": f.role});
    if outlook {
        if let Some(identity) = outlook_identity(folders, f) {
            if identity.path.len() > 1 || reads_as_path(&f.name) {
                record["path"] = json!(identity.path);
                record["topRole"] = json!(identity.top_role);
            }
        }
    }
    record
}

fn has_malformed_outlook_action(raw: &Value) -> bool {
    if crate::rules::has_malformed_sweep_destination(raw) {
        return true;
    }
    raw["actions"].as_array().into_iter().flatten().any(|a| {
        matches!(a["type"].as_str(), Some("move" | "copy"))
            && (a.get("value").is_some_and(|v| !v.is_string())
                || a["value"]
                    .as_str()
                    .is_some_and(|s| !s.is_empty() && s.trim().is_empty()))
    })
}

/// The rules with what they name: folders by their name and role (plus optional
/// exact `path` segments and `topRole` metadata for Outlook folders whose path
/// or name could otherwise be ambiguous), and reply templates (`templates`, by
/// ID) whole.
///
/// Mounted shared-mailbox IDs (`v1:shared:...`) never emit portable `folders`
/// metadata so they can only match a unique exact qualified ID on re-import and
/// never silently fall back to personal folders on desktop or web. Rules
/// referencing malformed scopes/sweep metadata or contradictory duplicate
/// Outlook folder IDs (leaf or ancestor) are skipped explicitly and reported in
/// the returned `left` list.
pub fn export_json(
    rules: &[Value],
    folders: &[Folder],
    templates: &Value,
    outlook: bool,
) -> (Value, Vec<(String, Vec<Value>)>) {
    let mut named = json!({});
    let mut replies = json!({});
    let mut out = vec![];
    let mut left = vec![];
    let mut lost_stop = false;
    for raw in rules {
        let malformed_scope = crate::rules::has_malformed_scope(raw);
        let malformed_action = if outlook {
            has_malformed_outlook_action(raw)
        } else {
            crate::rules::has_malformed_sweep_destination(raw)
        };
        let mut rule = crate::rules::migrate_sweep_rule(raw);
        let display_name = crate::store::display_rule_name(&rule);
        if let Some(o) = rule.as_object_mut() {
            for key in OWN {
                o.remove(key);
            }
        }
        let mut ids = vec![];
        let scope = val(&rule, "/folder");
        if !matches!(scope.as_str(), "" | "*") {
            ids.push(scope);
        }
        for a in rule["actions"].as_array().into_iter().flatten() {
            let value = val(a, "/value");
            if matches!(a["type"].as_str(), Some("move" | "copy")) && !value.is_empty() {
                ids.push(value);
            }
        }
        let mut gaps = vec![];
        if malformed_scope || malformed_action {
            gaps.push(gap("folder_ambiguous", "", "", ""));
        }
        if outlook {
            for id in &ids {
                if matches!(check_outlook_tree(folders, id), TreeCheck::DuplicateOrCycle) {
                    let label = folders
                        .iter()
                        .find(|f| f.id == *id && !f.name.is_empty())
                        .map_or(id.as_str(), |f| f.name.as_str());
                    let g = gap("folder_ambiguous", "", "", label);
                    if !gaps.contains(&g) {
                        gaps.push(g);
                    }
                }
            }
        }
        if !gaps.is_empty() {
            // An omitted enabled stopping rule that can execute at runtime
            // (`Prepared::rules_before` skips only malformed folder specs, not
            // malformed Outlook actions) leaves later exported rules without
            // its stop guard, so subsequent enabled rules must be exported off.
            if rule["enabled"] == true
                && rule["stop"] == true
                && !crate::rules::has_malformed_folder_spec(raw)
            {
                lost_stop = true;
            }
            left.push((display_name, gaps));
            continue;
        }
        if lost_stop && rule["enabled"] == true {
            rule["enabled"] = json!(false);
            left.push((display_name, vec![gap("stopped", "", "", "")]));
        }
        for a in rule["actions"].as_array().into_iter().flatten() {
            let value = val(a, "/value");
            if a["type"].as_str() == Some("reply") && templates[&value].is_object() {
                let t = &templates[&value];
                replies[&value] =
                    json!({"name":t["name"],"subject":t["subject"],"body":t["body"]});
            }
        }
        for id in ids {
            // On Outlook, never emit portable role/name/path metadata for
            // mounted shared-mailbox IDs: they must only match an exact
            // qualified ID. On IMAP, folder names starting with `v1:shared:`
            // are genuine folder names and keep their normal record.
            if outlook && !is_own_id(&id) {
                continue;
            }
            if outlook {
                if let TreeCheck::Unique(f) = check_outlook_tree(folders, &id) {
                    named[&id] = folder_record(folders, f, true);
                }
            } else if let Some(f) = folders.iter().find(|f| f.id == id) {
                named[&id] = folder_record(folders, f, false);
            }
        }
        out.push(rule);
    }
    (
        json!({"format":FORMAT,"version":1,"folders":named,"templates":replies,"rules":out}),
        left,
    )
}

pub fn to_json(rules: &[Value], folders: &[Folder], templates: &Value, outlook: bool) -> Value {
    export_json(rules, folders, templates, outlook).0
}

pub(super) enum Placed<'a> {
    Found(&'a Folder),
    Missing,
    Ambiguous,
}

/// Safe folder lookup for plain or edited Sieve `fileinto` targets on an
/// Outlook account. Fails closed on path-like names (which carry no segment
/// metadata in Sieve), contradictory duplicate IDs (leaf or ancestor), missing
/// mounted shared-mailbox IDs, and ambiguous names or standard-role aliases.
pub(super) fn place_outlook_sieve<'a>(target: &str, cx: &'a Context) -> Placed<'a> {
    if target.is_empty() {
        return Placed::Missing;
    }
    match check_outlook_tree(cx.folders, target) {
        TreeCheck::DuplicateOrCycle => return Placed::Ambiguous,
        TreeCheck::Unique(f) => return Placed::Found(f),
        TreeCheck::Missing => {}
    }
    if !is_own_id(target) {
        return Placed::Missing;
    }
    if reads_as_path(target) {
        return Placed::Ambiguous;
    }
    let alias_role = match target.to_ascii_lowercase().as_str() {
        "trash" => Some("trash"),
        "archive" => Some("archive"),
        "spam" | "junk" => Some("junk"),
        "inbox" => Some("inbox"),
        _ => None,
    };
    let mut exact_matches: Vec<&'a Folder> = vec![];
    let mut ci_matches: Vec<&'a Folder> = vec![];
    let mut role_matches: Vec<&'a Folder> = vec![];
    let mut saw_duplicate = false;
    for f in cx.folders.iter().filter(|f| is_own_folder(*f)) {
        let top = f.parent_id.as_deref().is_none_or(str::is_empty);
        let is_exact = top && f.name == target;
        let is_ci = top && f.name.eq_ignore_ascii_case(target);
        let is_role = alias_role.is_some_and(|r| f.role == r);
        if !(is_exact || is_ci || is_role) {
            continue;
        }
        if matches!(
            check_outlook_tree(cx.folders, &f.id),
            TreeCheck::DuplicateOrCycle
        ) {
            saw_duplicate = true;
            continue;
        }
        if is_exact {
            exact_matches.push(f);
        }
        if is_ci {
            ci_matches.push(f);
        }
        if is_role {
            role_matches.push(f);
        }
    }
    if saw_duplicate {
        return Placed::Ambiguous;
    }
    // Check all distinct candidates across exact/case-insensitive top-level
    // names and standard role aliases before choosing one: any collision
    // (such as custom "Archive" beside localized Archive) must refuse.
    let mut candidates: Vec<&'a Folder> = vec![];
    for f in exact_matches.iter().chain(&ci_matches).chain(&role_matches) {
        if !candidates.iter().any(|c| c.id == f.id) {
            candidates.push(*f);
        }
    }
    if candidates.len() > 1 {
        return Placed::Ambiguous;
    }
    match candidates.first().copied() {
        Some(f)
            if exact_matches.iter().any(|e| e.id == f.id)
                || role_matches.iter().any(|r| r.id == f.id) =>
        {
            Placed::Found(f)
        }
        _ => Placed::Missing,
    }
}

/// This account's folder for `id` in the file.
fn place<'a>(named: &Value, id: &str, cx: &'a Context) -> Placed<'a> {
    if cx.outlook {
        return place_outlook(named, id, cx);
    }
    let known = &named[id];
    let (name, role) = (val(known, "/name"), val(known, "/role"));
    // IDs shaped like Outlook mounted shared-mailbox IDs (`v1:shared:...`) can
    // be genuine IMAP folder names, so require affirmative matching metadata
    // (as genuine IMAP exports always supply, without Outlook path metadata or
    // absent-metadata fallback) and forbid role/path fallback to personal
    // folders.
    if !is_own_id(id) {
        let Some(known_obj) = named
            .as_object()
            .and_then(|o| o.get(id))
            .and_then(Value::as_object)
        else {
            return Placed::Missing;
        };
        let Some(known_name) = known_obj.get("name").and_then(Value::as_str) else {
            return Placed::Missing;
        };
        let known_role = match known_obj.get("role") {
            None | Some(Value::Null) => "",
            Some(Value::String(s)) => s.as_str(),
            Some(_) => return Placed::Missing,
        };
        if known_name.is_empty()
            || known_obj.contains_key("path")
            || known_obj.contains_key("topRole")
        {
            return Placed::Missing;
        }
        return match cx
            .folders
            .iter()
            .find(|f| f.id == id && f.name == known_name && f.role == known_role)
        {
            Some(f) => Placed::Found(f),
            None => Placed::Missing,
        };
    }
    match cx
        .folders
        .iter()
        .find(|f| f.id == id && (known.is_null() || f.name == name))
        .or_else(|| by_role(cx, &role).filter(|_| !role.is_empty()))
        .or_else(|| by_path(cx, &name).filter(|_| !name.is_empty()))
    {
        Some(f) => Placed::Found(f),
        None => Placed::Missing,
    }
}

fn place_outlook<'a>(named: &Value, id: &str, cx: &'a Context) -> Placed<'a> {
    if id.is_empty() {
        return Placed::Missing;
    }
    let same = match check_outlook_tree(cx.folders, id) {
        TreeCheck::DuplicateOrCycle => return Placed::Ambiguous,
        TreeCheck::Unique(f) => Some(f),
        TreeCheck::Missing => None,
    };
    let known = named.as_object().and_then(|o| o.get(id));
    let Some(known) = known else {
        return match same {
            Some(f) => Placed::Found(f),
            None => Placed::Missing,
        };
    };
    let Some(known_obj) = known.as_object() else {
        return Placed::Ambiguous;
    };
    let Some(name) = known_obj.get("name").and_then(Value::as_str) else {
        return Placed::Ambiguous;
    };
    let role = match known_obj.get("role") {
        None | Some(Value::Null) => "",
        Some(Value::String(s)) => s.as_str(),
        Some(_) => return Placed::Ambiguous,
    };
    let has_path = known_obj.contains_key("path");
    let has_top_role = known_obj.contains_key("topRole");
    let parts = if has_path || has_top_role {
        let Some(raw_path) = known_obj.get("path").and_then(Value::as_array) else {
            return Placed::Ambiguous;
        };
        if raw_path.is_empty() {
            return Placed::Ambiguous;
        }
        let Some(segments) = raw_path
            .iter()
            .map(|p| p.as_str().map(str::to_owned))
            .collect::<Option<Vec<String>>>()
        else {
            return Placed::Ambiguous;
        };
        if segments.join(" / ") != name {
            return Placed::Ambiguous;
        }
        let Some(top_role) = known_obj.get("topRole").and_then(Value::as_str) else {
            return Placed::Ambiguous;
        };
        if !valid_top_role(top_role) {
            return Placed::Ambiguous;
        }
        if !role.is_empty() && (segments.len() != 1 || top_role != role) {
            return Placed::Ambiguous;
        }
        Some(OutlookIdentity {
            path: segments,
            top_role: top_role.to_owned(),
        })
    } else {
        None
    };
    let fits = |f: &Folder| -> bool {
        if f.name != name {
            return false;
        }
        match &parts {
            Some(expected) => outlook_identity(cx.folders, f).as_ref() == Some(expected),
            None => true,
        }
    };
    if let Some(f) = same {
        return if f.role == role && fits(f) {
            Placed::Found(f)
        } else {
            Placed::Ambiguous
        };
    }
    // Mounted shared-mailbox references can only ever match their unique exact
    // qualified ID above; never fall back to personal folders by role or name.
    if !is_own_id(id) {
        return Placed::Missing;
    }
    if !role.is_empty() {
        let mut matches = cx
            .folders
            .iter()
            .filter(|f| is_own_folder(*f) && f.role == role);
        return match (matches.next(), matches.next()) {
            (Some(f), None) => match check_outlook_tree(cx.folders, &f.id) {
                TreeCheck::Unique(u) => Placed::Found(u),
                _ => Placed::Ambiguous,
            },
            (Some(_), Some(_)) => Placed::Ambiguous,
            (None, _) => Placed::Missing,
        };
    }
    if name.is_empty() {
        return Placed::Missing;
    }
    // Without segment metadata, a path-like name could refer to either a
    // top-level folder with that literal name or a nested path.
    if parts.is_none() && reads_as_path(name) {
        return Placed::Ambiguous;
    }
    let mut found: Option<&Folder> = None;
    let mut saw_duplicate = false;
    for f in cx
        .folders
        .iter()
        .filter(|f| is_own_folder(*f) && f.role.is_empty())
    {
        if f.name != name {
            continue;
        }
        if parts.is_none() && !f.parent_id.as_deref().is_none_or(str::is_empty) {
            continue;
        }
        if matches!(
            check_outlook_tree(cx.folders, &f.id),
            TreeCheck::DuplicateOrCycle
        ) {
            saw_duplicate = true;
            continue;
        }
        if !fits(f) {
            continue;
        }
        if found.is_some() {
            return Placed::Ambiguous;
        }
        found = Some(f);
    }
    match found {
        Some(f) if !saw_duplicate => Placed::Found(f),
        Some(_) => Placed::Ambiguous,
        None if saw_duplicate => Placed::Ambiguous,
        None => Placed::Missing,
    }
}

fn folder_label(folders: &Value, id: &str) -> String {
    let name = val(&folders[id], "/name");
    if name.is_empty() {
        id.to_owned()
    } else {
        name
    }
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
            if let Some(v) = c.get("asciiCase") {
                match v.as_bool() {
                    Some(true) if op == "regex" => return false,
                    Some(_) => {}
                    None => return false,
                }
            }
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
    if !file["folders"].is_null() && !file["folders"].is_object() {
        return Err(unreadable());
    }
    let rules = file["rules"].as_array().ok_or_else(unreadable)?;
    if rules.len() > MAX_RULES {
        return Err(tr("This file is too large.").into());
    }
    let mut out = Vec::with_capacity(rules.len());
    let mut lost_stop = false;
    for r in rules {
        let wanted_stop = r["enabled"] == true && r["stop"] == true;
        let mut brought = one(r, file, cx);
        if lost_stop && brought.rule.is_object() && brought.rule["enabled"] == true {
            let g = gap("stopped", "", "", "");
            if !brought.gaps.contains(&g) {
                brought.gaps.push(g);
            }
            brought.rule["enabled"] = json!(false);
        }
        if wanted_stop
            && (brought.rule.is_null()
                || !brought.gaps.is_empty()
                || brought.rule["enabled"] != true)
        {
            lost_stop = true;
        }
        out.push(brought);
    }
    Ok(out)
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
    let raw_malformed_scope = crate::rules::has_malformed_scope(written);
    let raw_malformed_action = if cx.outlook {
        has_malformed_outlook_action(written)
    } else {
        crate::rules::has_malformed_sweep_destination(written)
    };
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
    let push_gap = |gaps: &mut Vec<Value>, g: Value| {
        if !gaps.contains(&g) {
            gaps.push(g);
        }
    };
    let mut refused = false;
    if raw_malformed_action {
        push_gap(&mut gaps, gap("folder_ambiguous", "", "", ""));
        refused = true;
    }
    let mut actions = vec![];
    let written = o.get("actions").and_then(Value::as_array).cloned();
    for mut a in written.unwrap_or_default() {
        let (kind, value) = (val(&a, "/type"), val(&a, "/value"));
        match kind.as_str() {
            "move" | "copy" => {
                if cx.outlook
                    && (a.get("value").is_some_and(|v| !v.is_string())
                        || a["value"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && s.trim().is_empty()))
                {
                    push_gap(&mut gaps, gap("folder_ambiguous", "", "", ""));
                    refused = true;
                    continue;
                }
                match place(&file["folders"], &value, cx) {
                    // Only what is in Trash is ever deleted for good.
                    Placed::Found(f) if a["purgeAfterMove"] != true || f.role == "trash" => {
                        a["value"] = json!(f.id);
                        if let Some(o) = a.as_object_mut() {
                            o.remove("archiveAll");
                        }
                        if kind == "move" && cx.imap && f.role == "all" {
                            a["archiveAll"] = json!(true);
                        }
                    }
                    Placed::Ambiguous => {
                        let label = folder_label(&file["folders"], &value);
                        push_gap(&mut gaps, gap("folder_ambiguous", "", "", &label));
                        refused = true;
                        continue;
                    }
                    _ => {
                        let label = folder_label(&file["folders"], &value);
                        push_gap(&mut gaps, gap("folder", "", "", &label));
                        if cx.outlook || !is_own_id(&value) {
                            refused = true;
                        }
                        continue;
                    }
                }
            }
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
    let malformed_scope = raw_malformed_scope || crate::rules::has_malformed_scope(&rule);
    if malformed_scope {
        push_gap(&mut gaps, gap("folder_ambiguous", "", "", ""));
        refused = true;
    } else {
        let folder = val(&rule, "/folder");
        if !matches!(folder.as_str(), "" | "*") {
            match place(&file["folders"], &folder, cx) {
                Placed::Found(f) if crate::rules::is_unrepresentable_folder_scope_id(&f.id) => {
                    let label = folder_label(&file["folders"], &folder);
                    push_gap(&mut gaps, gap("folder_ambiguous", "", "", &label));
                    refused = true;
                }
                Placed::Found(f) => rule["folder"] = json!(f.id),
                Placed::Ambiguous => {
                    let label = folder_label(&file["folders"], &folder);
                    push_gap(&mut gaps, gap("folder_ambiguous", "", "", &label));
                    refused = true;
                }
                Placed::Missing => {
                    let label = folder_label(&file["folders"], &folder);
                    push_gap(&mut gaps, gap("folder", "", "", &label));
                    if cx.outlook || !is_own_id(&folder) {
                        refused = true;
                    } else {
                        rule["folder"] = json!("");
                    }
                }
            }
        }
    }
    let nothing =
        refused || actions.is_empty() || rule["conditions"].as_array().is_none_or(Vec::is_empty);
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
        // Bareed's glob matches `?` against one Unicode scalar value while
        // Sieve `:matches` matches `?` against one octet (RFC 5228 §2.7.1),
        // and all-`*` wildcards (`*`, `**`) diverge on empty/missing values
        // (RFC 5228 §5.7): absent Subject/From matches `*` locally but not in
        // Sieve, while empty custom headers match `*` in Sieve but are ignored
        // locally.
        "wildcard" if !value.contains('?') && !value.bytes().all(|b| b == b'*') => {
            (":matches", value.replace('\\', "\\\\"))
        }
        "starts with" => (":matches", format!("{}*", literal(value))),
        "ends with" => (":matches", format!("*{}", literal(value))),
        _ => return None,
    })
}
/// True when Sieve's default `i;ascii-casemap` comparator is mathematically
/// guaranteed to match the exact same set of Unicode strings as Bareed's full
/// `UnicodeCaseFold` (`CaseFolding.txt` C+F, no normalization) for `(op, value)`.
///
/// RFC 5051 (`i;unicode-casemap`) performs titlecasing plus recursive
/// decomposition via `UnicodeData.txt` — it neither maps `ß` (`U+00DF`) to
/// `ss` nor avoids decomposing `é` (`U+00E9`) to `e\u{0301}`, so it is neither
/// a subset nor a superset of Bareed's folding. Default `i;ascii-casemap`
/// never decomposes (always a subset on positive conditions) and is exact when
/// no non-ASCII `CaseFolding.txt` (C+F) entry can match any part of `value`.
pub(super) fn ascii_casemap_exact_for_unicode_fold(op: &str, value: &str) -> bool {
    if !value.is_ascii() {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    // Wildcards can split ligatures or combining foldings at arbitrary positions.
    if op == "wildcard" && bytes.iter().any(|b| b.is_ascii_alphabetic()) {
        return false;
    }
    // Single-ASCII / `ss` targets of non-ASCII chars: `ſ`->`s`, `ß`/`ẞ`->`ss`, `K`->`k`.
    if bytes.iter().any(|&b| matches!(b, b's' | b'k')) {
        return false;
    }
    // Multi-ASCII ligatures: `ﬀ`->`ff`, `ﬁ`->`fi`, `ﬂ`->`fl`, `ﬃ`->`ffi`,
    // `ﬄ`->`ffl`, `ﬅ`/`ﬆ`->`st`.
    if ["ff", "fi", "fl", "st"].iter().any(|lig| lower.contains(lig)) {
        return false;
    }
    // Unanchored start (`contains` / `ends with`) can split the tail of a
    // ligature or `ŉ`->`\u{02bc}n`.
    if matches!(op, "contains" | "ends with")
        && bytes
            .first()
            .is_some_and(|&b| matches!(b, b'f' | b'i' | b'l' | b't' | b'n'))
    {
        return false;
    }
    // Unanchored end (`contains` / `starts with`) can split the head of a
    // ligature or ASCII+combining foldings (`İ`, `ǰ`, `ẖ`, `ẗ`, `ẘ`, `ẙ`, `ẚ`).
    if matches!(op, "contains" | "starts with")
        && bytes
            .last()
            .is_some_and(|&b| matches!(b, b'f' | b'i' | b'h' | b'j' | b't' | b'w' | b'y' | b'a'))
    {
        return false;
    }
    true
}
/// True when Sieve's default `i;ascii-casemap` comparator is strictly
/// equivalent to Bareed's `fold_address_raw` (`src/rules.rs`) for `(op, value)`.
///
/// `fold_address_raw` preserves confusable singletons (including `U+212A`
/// Kelvin and `U+017F` long s) and uses `char::to_lowercase()` for other
/// non-ASCII chars. Under Unicode `SpecialCasing.txt`, `U+0130` (`İ`)
/// lowercases to `"i\u{0307}"`, so pure-ASCII equality, domain, and `ends with`
/// are exact, while `starts with`/`contains` ending in `'i'` or wildcards
/// containing `'i'` can under-match `İ` under `i;ascii-casemap`.
pub(super) fn ascii_casemap_exact_for_address_fold(op: &str, value: &str) -> bool {
    if !value.is_ascii() {
        return false;
    }
    let lower = value.to_ascii_lowercase();
    match op {
        "equals" | "domain" | "ends with" => true,
        "starts with" | "contains" => !lower.ends_with('i'),
        "wildcard" => !lower.contains('i'),
        _ => false,
    }
}
/// RFC 5231 single-address guard for `From:` so executable Sieve never broadens
/// Bareed's first-address-only `sender` predicate across multi-address `From:`
/// headers.
const SINGLE_FROM_GUARD: &str =
    "address :count \"eq\" :comparator \"i;ascii-numeric\" \"from\" \"1\"";
const RELATIONAL_NEEDS: &[&str] = &["relational", "comparator-i;ascii-numeric"];

/// A Bareed leaf condition translated into sound executable Sieve bounds:
/// - `narrow`: guaranteed subset of Bareed runtime matching (`narrow => bareed`),
///   safe for positive conditions and safe to negate in `stop` upper bounds.
/// - `broad`: optional guaranteed superset (`bareed => broad`), required for
///   negated exceptions (`not anyof (broad)`) and for `stop: true` upper bounds
///   so protected mail can never fall through to later rules.
struct SieveTest {
    narrow: String,
    broad: Option<String>,
    needs_narrow: &'static [&'static str],
    needs_broad: &'static [&'static str],
}

fn test(c: &Value, imap: bool, outlook: bool) -> Option<SieveTest> {
    let (field, op) = (c["field"].as_str()?, c["op"].as_str().unwrap_or_default());
    let raw_value = c["value"].as_str()?;
    let value = raw_value.trim();
    if value.is_empty() {
        return None;
    }
    let ascii_case = c["asciiCase"] == true;
    let quote = super::super::quote;
    let same = |expr: String, exact: bool| {
        let broad = exact.then(|| expr.clone());
        SieveTest {
            narrow: expr,
            broad,
            needs_narrow: &[],
            needs_broad: &[],
        }
    };
    match field {
        "subject" => {
            let (how, text) = matching(op, value)?;
            let exact = ascii_case || ascii_casemap_exact_for_unicode_fold(op, value);
            Some(same(format!("header {how} \"subject\" {}", quote(&text)), exact))
        }
        "sender" | "to" | "cc" | "bcc" => {
            // Bareed folds address fields via `fold_address_raw` (ASCII folded,
            // non-ASCII lowercased without confusable or `ß`->`ss` folding) and
            // `address_matches_domain` rejects confusable characters outright.
            // Reject confusable/control chars and (unless `asciiCase: true`,
            // which already runs RFC 4790 `i;ascii-casemap`) any non-ASCII char
            // with case mappings (including Unicode titlecase).
            if value.chars().any(|ch| {
                crate::avatar::is_confusable_email_char(ch)
                    || (!ascii_case
                        && !ch.is_ascii()
                        && (ch.is_lowercase()
                            || ch.is_uppercase()
                            || ch.to_lowercase().ne(std::iter::once(ch))
                            || ch.to_uppercase().ne(std::iter::once(ch))))
            }) {
                return None;
            }
            let header = if field == "sender" { "from" } else { field };
            let (plain, exact) = if op == "domain" {
                let domain = value.trim_start_matches('@');
                if domain.is_empty()
                    || domain.contains('@')
                    || domain.chars().any(char::is_whitespace)
                {
                    return None;
                }
                (
                    format!("address :domain :is \"{header}\" {}", quote(domain)),
                    ascii_case || ascii_casemap_exact_for_address_fold("domain", domain),
                )
            } else {
                let (how, text) = matching(op, value)?;
                (
                    format!("address {how} \"{header}\" {}", quote(&text)),
                    ascii_case || ascii_casemap_exact_for_address_fold(op, value),
                )
            };
            if field == "sender" {
                // Bareed checks only the first address in `From:` while RFC 5228
                // `address ... "from"` matches any address in `From:`. Guard
                // positive matches with RFC 5231 `:count "eq" "1"` so multi-From
                // messages can never broaden actions, while retaining plain
                // `address` as the sound upper bound for exceptions and stop
                // fall-through guards whenever ASCII casemap is exact.
                Some(SieveTest {
                    narrow: format!("allof ({SINGLE_FROM_GUARD}, {plain})"),
                    broad: exact.then_some(plain),
                    needs_narrow: RELATIONAL_NEEDS,
                    needs_broad: &[],
                })
            } else {
                Some(same(plain, exact))
            }
        }
        // `body :text` (RFC 5173 §5.3) permits HTML tag stripping and searches
        // decoded MIME parts, which can both miss raw-HTML stops (e.g. `<b>`)
        // and broaden positive conditions relative to Bareed's stored body text.
        // `reference` compares exact parsed Message-IDs in Bareed (`rules.rs`),
        // whereas Sieve substring `:contains` would broaden `42@example.org`
        // to `<142@example.org>`. Both stay in embedded JSON only.
        "body" | "reference" => None,
        "header" => {
            let (name, value) = match c["header"].as_str() {
                Some(name) => (name, value),
                None => value.split_once(':')?,
            };
            let (name, value) = (name.trim(), value.trim());
            if name.is_empty()
                || value.is_empty()
                || name.contains(':')
                || !name.bytes().all(|b| b.is_ascii_graphic())
            {
                return None;
            }
            let (how, text) = matching(op, value)?;
            let exact = ascii_case || ascii_casemap_exact_for_unicode_fold(op, value);
            Some(same(
                format!("header {how} {} {}", quote(name), quote(&text)),
                exact,
            ))
        }
        // Sieve `size` measures RFC 5322 wire octets (RFC 5228 §5.9). Only IMAP
        // stores RFC822.SIZE / raw wire length; Outlook stores MAPI
        // `PidTagMessageSize` (0x0E08) and other API providers store estimates
        // or server-side sizes, which can neither bound stops nor prevent
        // broadening. `rules::unreadable_exception` also parses size values
        // without trimming, so padded strings are not exact.
        "size at least" if imap && !outlook => Some(same(
            format!("size :over {}", value.parse::<u64>().ok()?.checked_sub(1)?),
            raw_value == value,
        )),
        "size at most" if imap && !outlook => Some(same(
            format!("size :under {}", value.parse::<u64>().ok()?.checked_add(1)?),
            raw_value == value,
        )),
        _ => None,
    }
}

fn combine_sieve_clause(any: bool, mut when: Vec<String>, unless: &[String]) -> String {
    if any && when.len() > 1 {
        when = vec![format!("anyof (\r\n    {}\r\n  )", when.join(",\r\n    "))];
    }
    if !unless.is_empty() {
        when.push(format!("not anyof ({})", unless.join(", ")));
    }
    match when.as_slice() {
        [one] => one.clone(),
        _ => format!("allof (\r\n  {}\r\n)", when.join(",\r\n  ")),
    }
}
fn commands(
    rule: &Value,
    folders: &[Folder],
    imap: bool,
    outlook: bool,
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
            "move" | "copy" => {
                if outlook
                    && (a.get("value").is_some_and(|v| !v.is_string())
                        || a["value"]
                            .as_str()
                            .is_some_and(|s| !s.is_empty() && s.trim().is_empty()))
                {
                    gaps.push(gap("folder_ambiguous", "", "", ""));
                    continue;
                }
                let purge = kind == "move" && a["purgeAfterMove"] == true;
                let resolved = if outlook {
                    match check_outlook_tree(folders, &value) {
                        TreeCheck::Unique(f) => Some(f),
                        TreeCheck::DuplicateOrCycle => {
                            let label = folders
                                .iter()
                                .find(|f| f.id == value && !f.name.is_empty())
                                .map_or(value.as_str(), |f| f.name.as_str());
                            gaps.push(gap("folder_ambiguous", "", "", label));
                            continue;
                        }
                        TreeCheck::Missing => None,
                    }
                } else {
                    folders.iter().find(|f| f.id == value)
                };
                match resolved {
                    Some(f) if outlook && !is_own_folder(f) => {
                        gaps.push(gap("scope", "", "", ""));
                    }
                    Some(f) if purge => {
                        if f.role == "trash" {
                            files.push("discard;".to_owned());
                        } else {
                            gaps.push(gap("folder", "", "", &f.name));
                        }
                    }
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
                }
            }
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
    outlook: bool,
) -> (String, Vec<(String, Vec<Value>)>) {
    let mut needs = std::collections::BTreeSet::new();
    let (mut code, mut left) = (String::new(), vec![]);
    let mut lost_stop = false;
    for raw in rules {
        let malformed_scope = crate::rules::has_malformed_scope(raw);
        let malformed_action = if outlook {
            has_malformed_outlook_action(raw)
        } else {
            crate::rules::has_malformed_sweep_destination(raw)
        };
        let rule = crate::rules::migrate_sweep_rule(raw);
        let name = crate::store::display_rule_name(&rule);
        let mut gaps = vec![];
        if rule["enabled"] != true {
            gaps.push(gap("off", "", "", ""));
        } else if lost_stop {
            gaps.push(gap("stopped", "", "", ""));
        }
        if malformed_scope || malformed_action {
            gaps.push(gap("folder_ambiguous", "", "", ""));
        } else if outlook {
            let scope = val(&rule, "/folder");
            if scope == "*" {
                gaps.push(gap("scope", "", "", ""));
            } else if !scope.is_empty() {
                match check_outlook_tree(folders, &scope) {
                    TreeCheck::DuplicateOrCycle => {
                        let label = folders
                            .iter()
                            .find(|f| f.id == scope && !f.name.is_empty())
                            .map_or(scope.as_str(), |f| f.name.as_str());
                        gaps.push(gap("folder_ambiguous", "", "", label));
                    }
                    TreeCheck::Unique(f) if is_own_folder(f) && f.role == "inbox" => {}
                    TreeCheck::Unique(_) => gaps.push(gap("scope", "", "", "")),
                    TreeCheck::Missing => gaps.push(gap("folder", "", "", &scope)),
                }
            }
        } else {
            let scope = crate::rules::rule_folder_scope(&rule);
            let inbox = folders
                .iter()
                .any(|f| f.id == scope && f.role == "inbox");
            if !(scope.is_empty() || inbox) {
                gaps.push(gap("scope", "", "", ""));
            }
        }
        let mut emitted = false;
        let mut stop_covered = false;
        if !(malformed_scope || malformed_action) {
            let mut wanted = needs.clone();
            let mut when = vec![];
            let mut stop_when = vec![];
            let mut stop_when_needs: Vec<&'static str> = vec![];
            let mut all_conditions_have_broad = true;
            for c in rule["conditions"].as_array().into_iter().flatten() {
                match test(c, imap, outlook) {
                    Some(t) => {
                        wanted.extend(t.needs_narrow.iter().copied());
                        when.push(t.narrow);
                        match t.broad {
                            Some(b) => {
                                stop_when.push(b);
                                stop_when_needs.extend(t.needs_broad.iter().copied());
                            }
                            None => all_conditions_have_broad = false,
                        }
                    }
                    None => {
                        all_conditions_have_broad = false;
                        gaps.push(gap("sieve", "", named(&val(c, "/field")), ""));
                    }
                }
            }
            let mut unless = vec![];
            let mut stop_unless = vec![];
            let mut stop_unless_needs: Vec<&'static str> = vec![];
            for c in rule["exceptions"].as_array().into_iter().flatten() {
                match test(c, imap, outlook) {
                    Some(SieveTest {
                        narrow,
                        broad: Some(broad),
                        needs_narrow,
                        needs_broad,
                    }) => {
                        wanted.extend(needs_broad.iter().copied());
                        unless.push(broad);
                        stop_unless.push(narrow);
                        stop_unless_needs.extend(needs_narrow.iter().copied());
                    }
                    // An exception without a guaranteed superset (e.g. `STRASSE`
                    // missing `Straße`, or `?1` missing `é1`) would broaden the rule.
                    Some(SieveTest { broad: None, .. }) | None => {
                        gaps.push(gap("sieve", "", named(&val(c, "/field")), ""));
                    }
                }
            }
            let then = commands(&rule, folders, imap, outlook, &mut wanted, &mut gaps);
            // Nothing runs of a rule that a script can say only in part.
            let whole = gaps.is_empty() && !when.is_empty() && !then.is_empty();
            if whole {
                emitted = true;
                let any = rule["mode"] == "any";
                let action_clause = combine_sieve_clause(any, when, &unless);
                let stop_guard = if rule["stop"] == true && all_conditions_have_broad {
                    let upper_clause = combine_sieve_clause(any, stop_when, &stop_unless);
                    stop_covered = true;
                    if upper_clause != action_clause {
                        wanted.extend(stop_when_needs);
                        wanted.extend(stop_unless_needs);
                        Some(upper_clause)
                    } else {
                        None
                    }
                } else {
                    None
                };
                needs = wanted;
                code.push_str(&format!(
                    "\r\n# {}\r\nif {action_clause} {{\r\n  {}\r\n}}",
                    line(&name),
                    then.join("\r\n  ")
                ));
                if let Some(upper_clause) = stop_guard {
                    code.push_str(&format!(" elsif {upper_clause} {{\r\n  stop;\r\n}}"));
                }
                code.push_str("\r\n");
            }
        }
        if (!emitted || !stop_covered)
            && rule["enabled"] == true
            && rule["stop"] == true
            && !crate::rules::has_malformed_folder_spec(raw)
        {
            let scope_can_hit_inbox = if outlook {
                let scope = val(&rule, "/folder");
                if scope.is_empty() || scope == "*" {
                    true
                } else {
                    match check_outlook_tree(folders, &scope) {
                        TreeCheck::Unique(f) => {
                            (is_own_folder(f) && f.role == "inbox")
                                || rule["includeSubfolders"] == true
                        }
                        TreeCheck::DuplicateOrCycle | TreeCheck::Missing => true,
                    }
                }
            } else {
                let scope = crate::rules::rule_folder_scope(&rule);
                scope.is_empty()
                    || scope == "*"
                    || rule["includeSubfolders"] == true
                    || folders
                        .iter()
                        .any(|f| f.id == scope && f.role == "inbox")
            };
            if scope_can_hit_inbox {
                lost_stop = true;
            }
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
    let kept = STANDARD.encode(to_json(rules, folders, templates, outlook).to_string());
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
