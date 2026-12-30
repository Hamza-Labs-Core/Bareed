use super::*;
use std::ops::Range;
mod sieve;
pub(in crate::workspace::server) fn append_sieve_rule(
    existing: &str,
    addition: &str,
    caps: &str,
) -> Result<String> {
    sieve::append_rule(existing, addition, caps)
}
#[derive(Clone)]
struct CheckedSnapshot {
    script: String,
    spans: Vec<Option<Range<usize>>>,
}
#[derive(Clone)]
pub(super) enum ReenableState {
    OffCanRestore {
        rule: Value,
        details: String,
    },
    OffOriginalGone {
        id: String,
        details: String,
    },
    ReplacedByOther {
        id: String,
        other: String,
        orig_present: bool,
        details: String,
    },
    StillActive {
        id: String,
        details: String,
    },
    ReloadFailed {
        id: String,
        details: String,
    },
    Unconfirmed {
        id: String,
        activating: bool,
        details: String,
    },
}
#[derive(Clone)]
pub(in crate::workspace) struct Editor {
    account: String,
    before: Value,
    draft: Value,
    kind: String,
    caps: Value,
    bindings: Vec<Binding>,
    contacts: Vec<String>,
    remote: Option<Value>,
    conflict_draft_text: Option<String>,
    last_checked: Option<CheckedSnapshot>,
    last_error_field: Option<usize>,
    deactivate_name: Option<String>,
    inactive_notice: Option<String>,
    reenable: Option<ReenableState>,
    pub(super) editor_gen: u64,
    pub(super) pending_create_reconcile: Option<String>,
    pub(super) pending_create_confirmed: bool,
    pub(super) pending_create_id: Option<String>,
    pub(super) pending_create_needs_consent: bool,
    pub(super) pending_create_missing_checks: u8,
    pub(super) reconcile_floor: Option<u64>,
    pub(super) reconcile_token: Option<u64>,
    /// Pre-create rule IDs captured from the open-time cache snapshot (always present for
    /// `kind == "create"` editors) and only extended — never emptied — at Save if cache is fresh.
    known_ids: std::collections::HashSet<String>,
}
impl Editor {
    pub(super) fn is_confirmation(&self) -> bool {
        !matches!(self.kind.as_str(), "create" | "update")
    }
    pub(super) fn is_confirmation_for(&self, account: &str) -> bool {
        self.account == account && self.is_confirmation()
    }
    pub(super) fn is_pending_create(&self, account: &str) -> bool {
        self.account == account && self.kind == "create"
    }
    pub(super) fn account(&self) -> &str {
        &self.account
    }
    pub(super) fn is_update_for(&self, account: &str) -> bool {
        self.account == account && self.kind == "update"
    }
    pub(super) fn accepts_reconcile_missing(
        &self,
        account: &str,
        op: Option<&ServerRuleOp>,
    ) -> bool {
        if !self.is_pending_create(account) || self.pending_create_reconcile.is_none() {
            return false;
        }
        let Some(floor) = self.reconcile_floor else {
            return false;
        };
        let Some(o) = op else {
            return false;
        };
        o.reconcile_gen == Some(self.editor_gen)
            && o.reconcile_token.is_some_and(|tok| tok >= floor)
    }
    pub(super) fn accepts_reconcile_failure(
        &self,
        account: &str,
        op: Option<&ServerRuleOp>,
    ) -> bool {
        if !self.is_pending_create(account) || self.pending_create_reconcile.is_none() {
            return false;
        }
        let Some(active) = self.reconcile_token else {
            return false;
        };
        let Some(o) = op else {
            return false;
        };
        o.reconcile_gen == Some(self.editor_gen) && o.reconcile_token == Some(active)
    }
    pub(super) fn submitted_name(&self) -> String {
        label(&self.draft)
    }
    pub(super) fn known_ids_clone(&self) -> std::collections::HashSet<String> {
        self.known_ids.clone()
    }
    pub(super) fn editor_actions(&self) -> &'static [&'static str] {
        if self.pending_create_reconcile.is_some() {
            if self.pending_create_needs_consent {
                &["Cancel", "Reconnect"]
            } else {
                &["Cancel", "Refresh"]
            }
        } else if self.is_gmail() {
            &["Cancel", "Test rule", "Save"]
        } else if self.can_check() {
            &["Cancel", "Add", "Test rule", "Check", "Save"]
        } else {
            &["Cancel", "Add", "Test rule", "Save"]
        }
    }
}
#[derive(Clone)]
enum Binding {
    Name,
    Graph(String, String),
    Token(Range<usize>, Token),
    Heading,
    Mode(bool, Vec<String>),
    Condition(usize),
    Option(sieve::options::OptionField),
    Add(Vec<(String, String)>),
    Target(Vec<usize>),
    /// One field of a Gmail filter: a criteria text, the attachment flag, a
    /// system label action, the user label to apply, or the forward address.
    Gmail(&'static str),
}
#[derive(Clone, Copy)]
enum Token {
    Number,
    Quoted,
    Raw,
    Advanced,
    Text,
}
pub(super) fn friendly(key: &str) -> String {
    match key {
        "valid_notify_method" => "Valid notification method".into(),
        "notify_method_capability" => "Notification capability".into(),
        "valid_ext_list" => "Valid external list".into(),
        "currentdate" => "Current date".into(),
        "hasflag" => "Has flag".into(),
        "mailboxexists" => "Folder exists".into(),
        "spamtest" => "Spam score".into(),
        "virustest" => "Virus score".into(),
        "addheader" => "Add header".into(),
        "deleteheader" => "Remove header".into(),
        "ereject" => "Reject during delivery".into(),
        "set" => "Set variable".into(),
        "fileinto" | "moveToFolder" => "Move to folder".into(),
        "copyToFolder" => "Copy to folder".into(),
        "vacation" => "Auto-reply".into(),
        "addflag" => "Add flag".into(),
        "setflag" => "Set flags".into(),
        "removeflag" => "Remove flag".into(),
        "allof" => "All of".into(),
        "anyof" => "Any of".into(),
        "elsif" => "Otherwise if".into(),
        "fromAddresses" => "From".into(),
        "sentToAddresses" => "Sent to".into(),
        "stopProcessingRules" => "Stop processing rules".into(),
        _ => {
            let mut s = String::new();
            for c in key.chars() {
                if s.is_empty() {
                    s.extend(c.to_uppercase())
                } else if c.is_uppercase() {
                    s.push(' ');
                    s.extend(c.to_lowercase())
                } else {
                    s.push(c)
                }
            }
            s
        }
    }
}
fn rule_choice(ui: &Desktop, key: &str) -> String {
    match key {
        "fyi" => tr(ui, "For your information"),
        "julian" => tr(ui, "Modified Julian day"),
        "iso8601" => "ISO 8601".into(),
        "std11" => "RFC 822".into(),
        _ => tr(ui, &friendly(key)),
    }
}
fn pick_enum(ui: &Desktop, label: &str, options: Vec<String>, value: String) -> Field {
    if options.is_empty() || !options.contains(&value) {
        return pick(label, options, value);
    }
    let pairs: Vec<_> = options
        .into_iter()
        .map(|k| {
            let shown = rule_choice(ui, &k);
            (k, shown)
        })
        .collect();
    choose_mapped_value(label, &pairs, &value)
}
fn pick(label: &str, options: Vec<String>, value: String) -> Field {
    Field {
        choices: model(options.into_iter().map(Into::into).collect()),
        ..field(label, value)
    }
}
fn folders(a: &Account) -> Vec<(String, String)> {
    let mut counts = HashMap::new();
    a.folders
        .iter()
        .filter(|f| !f.3)
        .map(|f| {
            let i = counts.entry(&f.1).or_insert(0);
            *i += 1;
            (
                f.0.clone(),
                if *i == 1 {
                    f.1.clone()
                } else {
                    format!("{} ({i})", f.1)
                },
            )
        })
        .collect()
}
fn graph_text(k: &str, v: &Value, a: &Account) -> String {
    if k.ends_with("Folder") {
        return folders(a)
            .into_iter()
            .find(|(id, _)| id == v)
            .map(|(_, n)| n)
            .unwrap_or_default();
    }
    if k == "withinSizeRange" {
        return format!(
            "{}–{}",
            v["minimumSize"].as_u64().unwrap_or(0),
            v["maximumSize"]
                .as_u64()
                .map(|n| n.to_string())
                .unwrap_or_default()
        );
    }
    if let Some(xs) = v.as_array() {
        return xs
            .iter()
            .map(|x| {
                x.as_str()
                    .or_else(|| x["emailAddress"]["address"].as_str())
                    .unwrap_or("")
            })
            .collect::<Vec<_>>()
            .join("; ");
    }
    v.as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| v.to_string())
}
fn addresses(k: &str) -> bool {
    matches!(
        k,
        "fromAddresses" | "sentToAddresses" | "forwardTo" | "redirectTo" | "forwardAsAttachmentTo"
    )
}
fn graph_boolean(k: &str) -> bool {
    k.starts_with("is")
        || matches!(
            k,
            "hasAttachments"
                | "sentToMe"
                | "sentCcMe"
                | "sentOnlyToMe"
                | "sentToOrCcMe"
                | "notSentToMe"
                | "delete"
                | "permanentDelete"
                | "stopProcessingRules"
                | "markAsRead"
        )
}
fn graph_options(k: &str, a: &Account) -> Vec<String> {
    if k.ends_with("Folder") {
        return folders(a).into_iter().map(|(_, n)| n).collect();
    }
    let options: &[&str] = match k {
        "importance" | "markImportance" => &["low", "normal", "high"],
        "sensitivity" => &["normal", "personal", "private", "confidential"],
        "messageActionFlag" => &[
            "any",
            "call",
            "doNotForward",
            "followUp",
            "fyi",
            "forward",
            "noResponseNecessary",
            "read",
            "reply",
            "replyToAll",
            "review",
        ],
        _ if graph_boolean(k) => &["true", "false"],
        _ => &[],
    };
    options.iter().map(|s| s.to_string()).collect()
}
fn graph_value(k: &str, s: &str, a: &Account) -> Result<Value> {
    if graph_boolean(k) {
        return Ok(json!(s.parse::<bool>()?));
    }
    if k.ends_with("Folder") {
        return Ok(json!(
            folders(a)
                .into_iter()
                .find(|(_, n)| n == s)
                .ok_or("Choose a folder")?
                .0
        ));
    }
    if k == "withinSizeRange" {
        let (min, max) = s
            .split_once(['–', '-'])
            .ok_or("Enter minimum–maximum in KB")?;
        let min = min.trim();
        let max = max.trim();
        let mut range = json!({});
        if !min.is_empty() {
            range["minimumSize"] = json!(min.parse::<u32>()?)
        }
        if !max.is_empty() {
            range["maximumSize"] = json!(max.parse::<u32>()?)
        }
        if range.as_object().is_some_and(|o| o.is_empty()) {
            return Err("Enter minimum–maximum in KB".into());
        }
        if range["minimumSize"].as_u64() > range["maximumSize"].as_u64()
            && range["maximumSize"].is_number()
        {
            return Err("Check the size range".into());
        }
        return Ok(range);
    }
    if !graph_options(k, a).is_empty() {
        return Ok(json!(s));
    }
    let mut xs = vec![];
    for x in s.split(';').map(str::trim).filter(|x| !x.is_empty()) {
        if addresses(k) {
            if !x.contains('@') || x.contains(char::is_whitespace) {
                return Err("Check the email address".into());
            }
            xs.push(json!({"emailAddress":{"address":x}}))
        } else {
            xs.push(json!(x))
        }
    }
    Ok(Value::Array(xs))
}
fn sieve_tag_label(tag: &str, ui: &Desktop) -> String {
    let lower = tag.to_ascii_lowercase();
    let key = match lower.as_str() {
        ":is" => "Equals",
        ":contains" => "Contains",
        ":matches" => "Wildcard",
        ":regex" => "Regular expression",
        ":list" => "In list",
        ":over" => "Over",
        ":under" => "Under",
        ":all" => "Full address",
        ":domain" => "Domain",
        ":localpart" => "Local part",
        ":user" => "User",
        ":detail" => "Detail",
        ":personal" => "Personal",
        ":global" => "Global",
        ":copy" => "Copy a message",
        ":create" => "Create missing folder",
        ":days" => "Days",
        ":seconds" => "Seconds",
        ":subject" => "Subject",
        ":from" => "From",
        ":addresses" => "Addresses",
        ":handle" => "Handle",
        ":mime" => "MIME",
        ":zone" => "Zone",
        ":originalzone" => "Original zone",
        ":comparator" => "Comparator",
        ":count" => "count",
        ":value" => "value",
        ":last" => "Last",
        ":index" => "Index",
        ":raw" => "Raw",
        ":text" => "Text",
        ":content" => "Content",
        ":once" => "Once",
        ":optional" => "Optional",
        ":flags" => "Flags",
        ":importance" => "Importance",
        ":message" => "Message",
        ":lower" => "Lowercase",
        ":upper" => "Uppercase",
        ":length" => "Length",
        ":quotewildcard" => "Quote wildcards",
        ":encodeurl" => "Encode URL",
        ":lowerfirst" => "Lowercase first",
        ":upperfirst" => "Uppercase first",
        _ => return tag.to_owned(),
    };
    tr(ui, key)
}
fn friendly_header_name(name: &str, ui: &Desktop) -> Option<String> {
    let key = match name.to_ascii_lowercase().as_str() {
        "subject" => "Subject",
        "from" => "From",
        "to" => "To",
        "cc" => "Cc",
        "reply-to" => "Reply-To",
        "date" => "Date",
        "sender" => "Sender",
        _ => return None,
    };
    Some(tr(ui, key))
}
fn summarize_sieve_args(ast: &Script, n: &Node, ui: &Desktop) -> String {
    let mut parts = Vec::with_capacity(n.args.len());
    let op_len = n.operands.len();
    for (j, span) in n.args.iter().enumerate() {
        let raw = &ast.source[span.clone()];
        if raw.starts_with(':') {
            parts.push(sieve_tag_label(raw, ui));
            continue;
        }
        let val = decode(raw);
        let op_idx = n.operands.iter().position(|r| r.contains(&j));
        let key_operand = n.operands.last().is_some_and(|r| r.contains(&j));
        let is_header = (n.key == "date" && op_len >= 3 && op_idx == Some(op_len - 3))
            || n.key == "exists"
            || (n.key == "addheader" && op_len >= 2 && op_idx == Some(op_len - 2))
            || (n.key == "deleteheader" && op_idx == Some(0))
            || (!key_operand && matches!(n.key.as_str(), "address" | "header" | "envelope"));
        let is_date_part = matches!(n.key.as_str(), "date" | "currentdate")
            && op_len >= 2
            && op_idx == Some(op_len - 2);
        if is_header {
            if let Some(translated) = friendly_header_name(&val, ui) {
                parts.push(translated);
            } else {
                parts.push(val);
            }
        } else if is_date_part {
            parts.push(rule_choice(ui, &val));
        } else {
            parts.push(val);
        }
    }
    parts.join(" ")
}
/// A rule as readable lines. `caps` is the account's server rules
/// capabilities: Gmail label names come from its `labels`.
/// A copy of `before` to create: what Duplicate starts from, named as a copy.
pub(super) fn duplicate_draft(before: &Value, a: &Account, ui: &Desktop) -> Value {
    if before["criteria"].is_object() || before["action"].is_object() {
        let mut copy = json!({});
        for k in ["criteria", "action"] {
            copy[k] = before[k].clone();
        }
        return copy;
    }
    let mut draft = before.clone();
    let key = match a.provider.as_str() {
        "outlook" => "displayName",
        "proton-native" => "Name",
        _ => "id",
    };
    draft[key] = json!(format!("{} ({})", label(before), tr(ui, "Copy")));
    if a.provider == "outlook" {
        if let Some(o) = draft.as_object_mut() {
            o.retain(|k, _| matches!(k.as_str(), "displayName" | "actions" | "conditions" | "exceptions"));
        }
    }
    draft
}
/// An Outlook rule's condition, exception or action value as shown.
fn outlook_value(group: &str, k: &str, v: &Value, a: &Account, ui: &Desktop) -> String {
    if graph_fields(group == "actions").contains(&k) {
        let text = graph_text(k, v, a);
        if !k.ends_with("Folder") && graph_options(k, a).contains(&text) {
            rule_choice(ui, &text)
        } else {
            text
        }
    } else if let Some(s) = v.as_str() {
        s.to_owned()
    } else if let Some(items) = v.as_array() {
        items
            .iter()
            .map(|x| x.as_str().map_or_else(|| x.to_string(), str::to_owned))
            .collect::<Vec<_>>()
            .join("; ")
    } else {
        v.to_string()
    }
}
/// One Outlook condition or action as read: its name, and its value when it
/// is not simply on.
fn outlook_item(group: &str, k: &str, v: &Value, a: &Account, ui: &Desktop) -> String {
    if k == "stopProcessingRules" {
        return tr(ui, "Stop processing more rules");
    }
    let name = tr(ui, &friendly(k));
    if *v == true {
        name
    } else {
        format!("{name} {}", outlook_value(group, k, v, a, ui))
    }
}
fn outlook_items(r: &Value, group: &str, a: &Account, ui: &Desktop) -> Vec<String> {
    r[group]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(_, v)| !(v.is_null() || *v == false || v.as_array().is_some_and(Vec::is_empty)))
        .map(|(k, v)| outlook_item(group, k, v, a, ui))
        .collect()
}
/// A rule as the reading pane lists it: when it runs, and what it does.
/// None for a Sieve script, which is shown as written.
pub(super) fn when_do(r: &Value, a: &Account, caps: &Value, ui: &Desktop) -> Option<(Vec<String>, Vec<String>)> {
    if r["criteria"].is_object() || r["action"].is_object() {
        let c = &r["criteria"];
        let mut when: Vec<String> = GMAIL_CRITERIA
            .iter()
            .filter_map(|(k, title)| {
                c[*k].as_str().filter(|s| !s.trim().is_empty()).map(|v| format!("{} {v}", tr(ui, title)))
            })
            .collect();
        if c["hasAttachment"] == true {
            when.push(tr(ui, "Has attachment"));
        }
        let mut then: Vec<String> = GMAIL_LABEL_ACTIONS
            .iter()
            .filter(|(_, _, add, label)| gmail_has_label(r, *add, label))
            .map(|(_, title, _, _)| tr(ui, title))
            .collect();
        if let Some(id) = gmail_applied_label(r) {
            let name = caps["labels"][id.as_str()].as_str().filter(|s| !s.is_empty()).unwrap_or(id.as_str());
            then.push(format!("{} {name}", tr(ui, "Apply the label")));
        }
        if let Some(to) = r["action"]["forward"].as_str().filter(|s| !s.is_empty()) {
            then.push(format!("{} {to}", tr(ui, "Forward it to")));
        }
        return Some((when, then));
    }
    if a.provider != "outlook" {
        return None;
    }
    let mut when = outlook_items(r, "conditions", a, ui);
    when.extend(
        outlook_items(r, "exceptions", a, ui)
            .into_iter()
            .map(|x| crate::i18n::tr1("Except {}", &x)),
    );
    Some((when, outlook_items(r, "actions", a, ui)))
}
/// A server rule on one line, for its row in the rules list: what it
/// matches, then what it does.
pub(super) fn one_line(r: &Value, a: &Account, caps: &Value, ui: &Desktop) -> String {
    let arrow = if crate::i18n::is_rtl() { " ← " } else { " → " };
    if a.provider == "outlook" && !(r["criteria"].is_object() || r["action"].is_object()) {
        let part = |group: &str| -> String { outlook_items(r, group, a, ui).join(", ") };
        let mut when = part("conditions");
        let except = part("exceptions");
        if !except.is_empty() {
            let except = format!("{} {except}", tr(ui, "Exceptions"));
            when = if when.is_empty() { except } else { format!("{when}; {except}") };
        }
        let then = part("actions");
        return [when, then]
            .into_iter()
            .filter(|s| !s.is_empty())
            .collect::<Vec<_>>()
            .join(arrow);
    }
    summary(r, a, caps, ui)
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" · ")
}
pub(super) fn summary(r: &Value, a: &Account, caps: &Value, ui: &Desktop) -> String {
    let mut lines = vec![];
    if r["criteria"].is_object() || r["action"].is_object() {
        return gmail_summary(r, caps, ui);
    }
    if a.provider == "outlook" {
        for group in ["conditions", "exceptions", "actions"] {
            for (k, v) in r[group].as_object().into_iter().flatten() {
                if v.is_null() || v == false || v.as_array().is_some_and(Vec::is_empty) {
                    continue;
                }
                let value = outlook_value(group, k, v, a, ui);
                lines.push(format!(
                    "{} · {}  {}",
                    tr(ui, &friendly(group)),
                    tr(ui, &friendly(k)),
                    value
                ))
            }
        }
    } else if let Ok(ast) = Script::parse(source(r)) {
        let hidden = if ast
            .required()
            .iter()
            .any(|s| s.eq_ignore_ascii_case("variables"))
        {
            sieve::helper(&ast).map(|(i, _)| i)
        } else {
            None
        };
        for (idx, n) in ast.nodes.iter().enumerate() {
            if n.key != "require" && Some(idx) != hidden {
                let args_text = if n.advanced {
                    n.key.clone()
                } else {
                    summarize_sieve_args(&ast, n, ui)
                };
                let head = if n.advanced {
                    tr(ui, "Unsupported command")
                } else {
                    tr(ui, &friendly(&n.key))
                };
                if args_text.is_empty() {
                    lines.push(format!("{}{}", "  ".repeat(n.depth), head));
                } else {
                    lines.push(format!("{}{}  {}", "  ".repeat(n.depth), head, args_text));
                }
            }
        }
    }
    lines.join("\n")
}
/// The Gmail filter criteria Bareed edits, with their field titles.
const GMAIL_CRITERIA: [(&str, &str); 5] = [
    ("from", "From"),
    ("to", "To"),
    ("subject", "Subject"),
    ("query", "Has the words"),
    ("negatedQuery", "Doesn't have"),
];
/// Gmail actions that add or remove a system label: (field, title, add, label).
const GMAIL_LABEL_ACTIONS: [(&str, &str, bool, &str); 5] = [
    ("archive", "Skip the Inbox (Archive it)", false, "INBOX"),
    ("read", "Mark as read", false, "UNREAD"),
    ("star", "Star it", true, "STARRED"),
    ("trash", "Delete it", true, "TRASH"),
    ("notSpam", "Never send it to Spam", false, "SPAM"),
];
/// Gmail names user labels `Label_<n>`; every other ID is a system label.
fn gmail_user_labels(caps: &Value) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = caps["labels"]
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(id, _)| id.starts_with("Label_"))
        .map(|(id, name)| (id.clone(), name.as_str().unwrap_or(id.as_str()).to_owned()))
        .collect();
    out.sort_by(|a, b| a.1.to_lowercase().cmp(&b.1.to_lowercase()));
    out
}
fn gmail_has_label(r: &Value, add: bool, label: &str) -> bool {
    let key = if add { "addLabelIds" } else { "removeLabelIds" };
    r["action"][key]
        .as_array()
        .is_some_and(|ids| ids.iter().any(|v| v == label))
}
fn gmail_set_label(r: &mut Value, add: bool, label: &str, on: bool) {
    let key = if add { "addLabelIds" } else { "removeLabelIds" };
    if !r["action"].is_object() {
        r["action"] = json!({});
    }
    let mut ids: Vec<Value> = r["action"][key].as_array().cloned().unwrap_or_default();
    ids.retain(|v| v != label);
    if on {
        ids.push(json!(label));
    }
    let action = r["action"].as_object_mut().expect("action is an object");
    if ids.is_empty() {
        action.remove(key);
    } else {
        action.insert(key.to_owned(), Value::Array(ids));
    }
}
/// The user label a Gmail filter applies, if any.
fn gmail_applied_label(r: &Value) -> Option<String> {
    r["action"]["addLabelIds"]
        .as_array()?
        .iter()
        .filter_map(Value::as_str)
        .find(|id| id.starts_with("Label_"))
        .map(str::to_owned)
}
fn gmail_criteria_set(r: &Value) -> bool {
    let c = &r["criteria"];
    GMAIL_CRITERIA
        .iter()
        .any(|(k, _)| c[*k].as_str().is_some_and(|s| !s.trim().is_empty()))
        || c["hasAttachment"] == true
        || c["size"].is_number()
}
fn gmail_action_set(r: &Value) -> bool {
    let a = &r["action"];
    ["addLabelIds", "removeLabelIds"]
        .iter()
        .any(|k| a[*k].as_array().is_some_and(|ids| !ids.is_empty()))
        || a["forward"].as_str().is_some_and(|s| !s.trim().is_empty())
}
/// A new Gmail filter's criteria from a message (see `server_rules::prefill`).
fn gmail_seed(seed: &Value) -> Value {
    let mut c = json!({});
    let first = |k: &str| seed[k][0].clone();
    if let Some(from) = first("fromAddresses")["emailAddress"]["address"].as_str() {
        c["from"] = json!(from);
    }
    if let Some(subject) = first("subjectContains").as_str() {
        c["subject"] = json!(subject);
    }
    if let Some(list) = first("headerContains").as_str() {
        // A List-Id reads `Name <id.example.com>`; Gmail's `list:` wants the id.
        let id = list
            .rsplit_once('<')
            .and_then(|(_, rest)| rest.split_once('>'))
            .map_or(list, |(id, _)| id)
            .trim();
        if !id.is_empty() {
            c["query"] = json!(format!("list:{id}"));
        }
    }
    if c.as_object().is_some_and(|o| o.is_empty()) {
        c["from"] = json!("");
    }
    c
}
fn gmail_summary(r: &Value, caps: &Value, ui: &Desktop) -> String {
    let mut lines = vec![];
    let c = &r["criteria"];
    for (k, title) in GMAIL_CRITERIA {
        if let Some(v) = c[k].as_str().filter(|s| !s.trim().is_empty()) {
            lines.push(format!("{}  {}", tr(ui, title), v));
        }
    }
    if c["hasAttachment"] == true {
        lines.push(tr(ui, "Has attachment"));
    }
    for (_, title, add, label) in GMAIL_LABEL_ACTIONS {
        if gmail_has_label(r, add, label) {
            lines.push(tr(ui, title));
        }
    }
    if let Some(id) = gmail_applied_label(r) {
        // The label's name, not Gmail's `Label_<n>` ID, when it is known.
        let name = caps["labels"][id.as_str()]
            .as_str()
            .filter(|s| !s.is_empty())
            .unwrap_or(id.as_str());
        lines.push(format!("{}  {}", tr(ui, "Apply the label"), name));
    }
    if let Some(to) = r["action"]["forward"].as_str().filter(|s| !s.is_empty()) {
        lines.push(format!("{}  {}", tr(ui, "Forward it to"), to));
    }
    lines.join("\n")
}
/// What changed in a Gmail filter's `criteria` or `action`, one line a field.
fn gmail_changes(old: &Value, new: &Value, ui: &Desktop) -> Vec<String> {
    let mut names: Vec<&String> = old
        .as_object()
        .into_iter()
        .flatten()
        .chain(new.as_object().into_iter().flatten())
        .map(|(k, _)| k)
        .collect();
    names.sort();
    names.dedup();
    let shown = |v: &Value| match v {
        Value::Null => "\u{2014}".to_owned(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    names
        .into_iter()
        .filter(|name| old[name.as_str()] != new[name.as_str()])
        .map(|name| {
            let title = GMAIL_CRITERIA
                .iter()
                .find(|(k, _)| *k == name.as_str())
                .map(|(_, t)| tr(ui, t))
                .unwrap_or_else(|| match name.as_str() {
                    "addLabelIds" => tr(ui, "Labels added"),
                    "removeLabelIds" => tr(ui, "Labels removed"),
                    "forward" => tr(ui, "Forward it to"),
                    "hasAttachment" => tr(ui, "Has attachment"),
                    _ => tr(ui, &friendly(name)),
                });
            format!(
                "{title}  {} \u{2192} {}",
                shown(&old[name.as_str()]),
                shown(&new[name.as_str()])
            )
        })
        .collect()
}
fn source(r: &Value) -> &str {
    r["script"]
        .as_str()
        .or_else(|| r["Sieve"].as_str())
        .unwrap_or("")
}
impl Editor {
    fn is_gmail(&self) -> bool {
        self.caps["gmail"] == true
    }
    fn gmail(&mut self, fields: &mut Vec<Field>, ui: &Desktop) {
        let yes_no = |ui: &Desktop| {
            vec![
                ("No".to_owned(), tr(ui, "No")),
                ("Yes".to_owned(), tr(ui, "Yes")),
            ]
        };
        for (k, title) in GMAIL_CRITERIA {
            let text = self.draft["criteria"][k]
                .as_str()
                .unwrap_or_default()
                .to_owned();
            let mut f = field(&tr(ui, title), text);
            if matches!(k, "from" | "to") {
                f.suggestions = model(self.contacts.iter().map(|x| x.as_str().into()).collect());
            }
            self.push(fields, f, Binding::Gmail(k))
        }
        let attachment = if self.draft["criteria"]["hasAttachment"] == true {
            "Yes"
        } else {
            "No"
        };
        let f = choose_mapped_value(&tr(ui, "Has attachment"), &yes_no(ui), attachment);
        self.push(fields, f, Binding::Gmail("hasAttachment"));
        for (k, title, add, label) in GMAIL_LABEL_ACTIONS {
            let on = if gmail_has_label(&self.draft, add, label) {
                "Yes"
            } else {
                "No"
            };
            let f = choose_mapped_value(&tr(ui, title), &yes_no(ui), on);
            self.push(fields, f, Binding::Gmail(k))
        }
        let mut labels = vec![(String::new(), tr(ui, "None"))];
        labels.extend(gmail_user_labels(&self.caps));
        let current = gmail_applied_label(&self.draft).unwrap_or_default();
        if !current.is_empty() && !labels.iter().any(|(id, _)| *id == current) {
            labels.push((current.clone(), current.clone()));
        }
        let f = choose_mapped_value(&tr(ui, "Apply the label"), &labels, &current);
        self.push(fields, f, Binding::Gmail("label"));
        let forward = self.draft["action"]["forward"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        let mut f = field(&tr(ui, "Forward it to"), forward);
        f.suggestions = model(self.contacts.iter().map(|x| x.as_str().into()).collect());
        self.push(fields, f, Binding::Gmail("forward"))
    }
    /// Reads the Gmail fields into the draft. Criteria and action fields that
    /// Bareed does not show (such as `size` or `excludeChats`) stay as they were.
    fn collect_gmail(&mut self, fields: &[Field]) {
        if !self.draft["criteria"].is_object() {
            self.draft["criteria"] = json!({});
        }
        if !self.draft["action"].is_object() {
            self.draft["action"] = json!({});
        }
        let set_text = |obj: &mut Value, k: &str, v: &str| {
            let o = obj.as_object_mut().expect("object");
            if v.trim().is_empty() {
                o.remove(k);
            } else {
                o.insert(k.to_owned(), json!(v.trim()));
            }
        };
        for (b, f) in self.bindings.clone().iter().zip(fields) {
            let Binding::Gmail(k) = b else {
                continue;
            };
            let canonical;
            let s = if f.choice_keys.iter().next().is_some() {
                canonical = canonical_field_value(f);
                canonical.as_str()
            } else {
                f.value.as_str()
            };
            match *k {
                "hasAttachment" => {
                    let o = self.draft["criteria"].as_object_mut().expect("object");
                    if s == "Yes" {
                        o.insert("hasAttachment".into(), json!(true));
                    } else {
                        o.remove("hasAttachment");
                    }
                }
                "label" => {
                    if let Some(old) = gmail_applied_label(&self.draft) {
                        gmail_set_label(&mut self.draft, true, &old, false);
                    }
                    if !s.trim().is_empty() {
                        gmail_set_label(&mut self.draft, true, s.trim(), true);
                    }
                }
                "forward" => set_text(&mut self.draft["action"], "forward", s),
                k => {
                    if let Some((_, _, add, label)) =
                        GMAIL_LABEL_ACTIONS.iter().find(|(key, ..)| *key == k)
                    {
                        gmail_set_label(&mut self.draft, *add, label, s == "Yes");
                    } else {
                        set_text(&mut self.draft["criteria"], k, s);
                    }
                }
            }
        }
    }
    fn can_check(&self) -> bool {
        self.caps["proton"] == true || self.caps["checkScript"] == true
    }
    fn push(&mut self, fields: &mut Vec<Field>, f: Field, b: Binding) {
        fields.push(f);
        self.bindings.push(b)
    }
    fn graph(&mut self, fields: &mut Vec<Field>, a: &Account, ui: &Desktop) {
        let mut add = vec![];
        for group in ["conditions", "exceptions", "actions"] {
            for &k in graph_fields(group == "actions") {
                let v = &self.draft[group][k];
                let mut title = format!("{} · {}", tr(ui, &friendly(group)), tr(ui, &friendly(k)));
                if k == "withinSizeRange" {
                    title.push_str(&format!(" ({})", tr(ui, "KB")))
                }
                if v.is_null() || v == false || v.as_array().is_some_and(Vec::is_empty) {
                    add.push((group.to_string(), k.to_string()));
                    continue;
                }
                let value = graph_text(k, v, a);
                let mut f = if k.ends_with("Folder") {
                    pick(&title, graph_options(k, a), value)
                } else {
                    pick_enum(ui, &title, graph_options(k, a), value)
                };
                if addresses(k) {
                    f.suggestions = model(self.contacts.iter().map(|x| x.as_str().into()).collect())
                }
                if matches!(k, "categories" | "assignCategories") {
                    f.suggestions = model(
                        a.categories
                            .iter()
                            .map(|c| c.name.as_str().into())
                            .collect(),
                    )
                }
                f.removable = true;
                self.push(fields, f, Binding::Graph(group.into(), k.into()))
            }
        }
        let options = add
            .iter()
            .map(|(g, k)| format!("{} · {}", tr(ui, &friendly(g)), tr(ui, &friendly(k))))
            .collect::<Vec<_>>();
        if let Some(first) = options.first().cloned() {
            self.push(
                fields,
                pick(
                    &tr(ui, "Add condition, exception or action"),
                    options,
                    first,
                ),
                Binding::Add(add),
            )
        }
    }
    fn clear_conflicts(&self, fields: &mut [Field], index: usize, ui: Option<&Desktop>) {
        use slint::Model;
        let Some(Binding::Option(opt)) = self.bindings.get(index) else {
            return;
        };
        if fields[index].value == opt.clear_value() {
            return;
        }
        for (j, (binding, field)) in self.bindings.iter().zip(fields).enumerate() {
            if let Binding::Option(other) = binding {
                if j != index && opt.conflicts(other) && field.value != other.clear_value() {
                    field.value = other.clear_value().into();
                    if let Some(ui) = ui {
                        ui.get_fields().set_row_data(j, field.clone())
                    }
                }
            }
        }
    }
    fn convert_unit(&self, fields: &mut [Field], i: usize) -> Result<Option<usize>> {
        let Binding::Option(opt) = &self.bindings[i] else {
            return Ok(None);
        };
        let Some(old) = &opt.interval_unit else {
            return Ok(None);
        };
        if fields[i].value == old.as_str() {
            return Ok(None);
        }
        let j = self
            .bindings
            .iter()
            .enumerate()
            .skip(i + 1)
            .take_while(|(j, _)| !fields[*j].heading)
            .find_map(|(j, b)| matches!(b, Binding::Token(_, Token::Number)).then_some(j))
            .ok_or("Invalid number")?;
        let amount = number(fields[j].value.as_str()).ok_or("Invalid number")?;
        let days = fields[i]
            .choices
            .iter()
            .next()
            .is_some_and(|v| v == fields[i].value);
        let converted = if days {
            if amount % 86400 != 0 {
                return Err("Interval must be a whole number of days".into());
            }
            amount / 86400
        } else {
            amount
                .checked_mul(86400)
                .filter(|v| *v <= u32::MAX as u64)
                .ok_or("Interval is too large")?
        };
        fields[j].value = converted.to_string().into();
        Ok(Some(j))
    }
    fn collect(&mut self, fields: &[Field], a: &Account, action: &str) -> Result<()> {
        let _ = self.collect_with_snapshot(fields, a, action)?;
        Ok(())
    }
    fn collect_with_snapshot(
        &mut self,
        fields: &[Field],
        a: &Account,
        action: &str,
    ) -> Result<Option<CheckedSnapshot>> {
        if self.is_gmail() {
            self.last_error_field = None;
            self.collect_gmail(fields);
            return Ok(None);
        }
        let mut edits = vec![];
        let src = source(&self.draft);
        let parsed_src = if a.provider != "outlook" {
            Some(Script::parse(src)?)
        } else {
            None
        };
        let required = parsed_src
            .as_ref()
            .map(Script::required)
            .unwrap_or_default();
        let variables = required
            .iter()
            .any(|r| r.eq_ignore_ascii_case("variables"));
        let encoded_char = required
            .iter()
            .any(|r| r.eq_ignore_ascii_case("encoded-character"));
        let helper = if variables {
            parsed_src.as_ref().and_then(sieve::helper).map(|(_, s)| s)
        } else {
            None
        };
        let dollar = helper.clone().unwrap_or_else(|| sieve::literal_name(src));
        let mut needs_dollar = false;
        let mut literal = |s: &str, expression: bool, switched_to_literal: bool| {
            if variables && !expression {
                let plain = if switched_to_literal {
                    sieve::shown(s, helper.as_deref())
                } else {
                    s.to_owned()
                };
                let (out, escaped) = sieve::literal(&plain, &dollar, encoded_char);
                if escaped {
                    needs_dollar = true;
                }
                out
            } else {
                s.to_owned()
            }
        };
        self.last_error_field = None;
        let mut controls = fields.to_vec();
        for i in 0..self.bindings.len().min(fields.len()) {
            let initial = match &self.bindings[i] {
                Binding::Option(opt) => Some(opt.initial.clone()),
                _ => None,
            };
            if let Some(initial) = initial {
                if let Err(err) = self.convert_unit(&mut controls, i) {
                    self.last_error_field = Some(i);
                    return Err(err);
                }
                if fields[i].value != initial.as_str() {
                    self.clear_conflicts(&mut controls, i, None)
                }
            }
        }
        let fields = controls.as_slice();
        let mut add = None;
        let mut target = 0;
        let mut removed_end = 0;
        let mut remove_condition = None;
        for (i, (b, f)) in self.bindings.iter().zip(fields).enumerate() {
            let (expression, initial_expression, mode_changed) =
                if let Some(Binding::Mode(initial, _)) = self.bindings.get(i + 1) {
                    let mode = &fields[i + 1];
                    let selected = mode.choices.iter().nth(1).is_some_and(|v| v == mode.value);
                    (selected, *initial, selected != *initial)
                } else {
                    (false, false, false)
                };
            let switched_to_literal = mode_changed && initial_expression && !expression;
            let canonical;
            let s = if f.choice_keys.iter().next().is_some() {
                canonical = canonical_field_value(f);
                canonical.as_str()
            } else {
                f.value.as_str()
            };
            let remove = action == format!("Remove {i}");
            match b {
                Binding::Name => {
                    let key = match a.provider.as_str() {
                        "outlook" => "displayName",
                        "proton-native" => "Name",
                        _ => "id",
                    };
                    self.draft[key] = json!(s.trim())
                }
                Binding::Graph(g, k) => {
                    let old = &self.draft[g][k];
                    if remove {
                        if self.before[g][k].is_null() {
                            crate::store::remove_field(&mut self.draft[g], k);
                        } else {
                            self.draft[g][k] = if graph_boolean(k) {
                                json!(false)
                            } else if old.is_array() {
                                json!([])
                            } else {
                                Value::Null
                            }
                        }
                    } else if s != graph_text(k, old, a) {
                        match graph_value(k, s, a) {
                            Ok(val) => {
                                // Keep an actively present field that normalized to empty
                                // distinct from an explicitly removed condition (`[]`), so
                                // it never vanishes on Add and is caught by Save validation.
                                self.draft[g][k] = if val.as_array().is_some_and(Vec::is_empty) {
                                    json!([""])
                                } else {
                                    val
                                };
                            }
                            Err(err) => {
                                self.last_error_field = Some(i);
                                return Err(err);
                            }
                        }
                    }
                }
                Binding::Condition(index) if remove => remove_condition = Some(*index),
                Binding::Option(opt) if opt.span.start >= removed_end => {
                    match opt.change(f, mode_changed) {
                        Ok(Some(text)) => edits.push((
                            opt.span.clone(),
                            literal(&text, expression, switched_to_literal),
                        )),
                        Ok(None) => {}
                        Err(err) => {
                            self.last_error_field = Some(i);
                            return Err(err);
                        }
                    }
                }
                Binding::Token(span, kind) => {
                    if span.start < removed_end || f.heading && !remove {
                        continue;
                    }
                    if matches!(kind, Token::Advanced) && !remove {
                        // Unsupported Sieve commands are read-only and preserved byte-for-byte.
                        continue;
                    }
                    let original = &source(&self.draft)[span.clone()];
                    if remove {
                        removed_end = span.end;
                        edits.push((span.clone(), String::new()));
                        continue;
                    }
                    let expected = if initial_expression {
                        decode(original)
                    } else {
                        sieve::shown(&decode(original), helper.as_deref())
                    };
                    if matches!(kind, Token::Raw) && s == original
                        || !matches!(kind, Token::Raw)
                            && !mode_changed
                            && s == expected
                    {
                        continue;
                    }
                    let new = match kind {
                        Token::Number => {
                            if number(s).is_none() {
                                self.last_error_field = Some(i);
                                return Err("Invalid number".into());
                            }
                            s.to_string()
                        }
                        Token::Quoted => quote(&literal(s, expression, switched_to_literal)),
                        Token::Text => text_literal(&literal(s, expression, switched_to_literal)),
                        _ => s.to_string(),
                    };
                    edits.push((span.clone(), new))
                }
                Binding::Target(ids) => {
                    target = f
                        .choices
                        .iter()
                        .position(|x| x == s)
                        .and_then(|i| ids.get(i).copied())
                        .unwrap_or(0)
                }
                Binding::Add(opts) if action == "Add" => {
                    add = f
                        .choices
                        .iter()
                        .position(|x| x == s)
                        .and_then(|i| opts.get(i).cloned())
                }
                _ => {}
            }
        }
        let mut snapshot = None;
        if a.provider == "outlook" {
            if let Some((g, k)) = add {
                let options = graph_options(&k, a);
                let value = options.first().map_or_else(
                    || {
                        if k == "withinSizeRange" {
                            "0–".into()
                        } else {
                            String::new()
                        }
                    },
                    Clone::clone,
                );
                self.draft[&g][&k] = if value.is_empty() {
                    json!([""])
                } else {
                    graph_value(&k, &value, a)?
                }
            }
        } else {
            let src = source(&self.draft).to_owned();
            let old_ast = Script::parse(&src).ok();
            let old_spans: Vec<Option<Range<usize>>> = self
                .bindings
                .iter()
                .enumerate()
                .map(|(i, b)| binding_span_in(b, fields.get(i), old_ast.as_ref()))
                .collect();
            let mut s = src.clone();
            edits.sort_by_key(|(span, _)| (span.start, span.end));
            for (span, text) in edits.iter().rev() {
                s.replace_range(span.clone(), text)
            }
            let mid = s.clone();
            if let Some(index) = remove_condition {
                s = sieve::remove_test(&s, sieve::remap(&src, &s, &edits, index)?)?;
            } else if let Some((_, key)) = add {
                let target = sieve::remap(&src, &s, &edits, target)?;
                s = sieve::insert(&s, target, &key, &val(&self.caps, "/sieve"))?;
            } else if let Some((dir, index)) = action
                .split_once(' ')
                .filter(|(d, _)| matches!(*d, "Up" | "Down"))
            {
                let index = sieve::remap(&src, &s, &edits, index.parse()?)?;
                s = sieve::reorder(&s, index, dir == "Up")?;
            }
            if needs_dollar && helper.is_none() {
                sieve::define_dollar(&mut s, &dollar)?
            }
            if s != src {
                s = sieve::requirements(s, &val(&self.caps, "/sieve"))?
            }
            let post_edits: Vec<(Range<usize>, String)> = differences_spans(&mid, &s)
                .into_iter()
                .filter_map(|(bs, ns)| Some((bs, s.get(ns)?.to_owned())))
                .collect();
            let mapped_spans = old_spans
                .into_iter()
                .map(|sp| {
                    sp.map(|r| {
                        let m_start = shift_pos(r.start, &edits);
                        let m_end = shift_pos(r.end, &edits).max(m_start);
                        let f_start = shift_pos(m_start, &post_edits).min(s.len());
                        let f_end = shift_pos(m_end, &post_edits).max(f_start).min(s.len());
                        f_start..f_end
                    })
                })
                .collect();
            snapshot = Some(CheckedSnapshot {
                script: s.clone(),
                spans: mapped_spans,
            });
            self.draft[if a.provider == "proton-native" {
                "Sieve"
            } else {
                "script"
            }] = json!(s)
        }
        Ok(snapshot)
    }
}
fn binding_span_in(b: &Binding, field: Option<&Field>, ast: Option<&Script>) -> Option<Range<usize>> {
    match b {
        Binding::Token(span, _) => Some(span.clone()),
        Binding::Option(opt) if opt.span.start < opt.span.end => Some(opt.span.clone()),
        Binding::Condition(idx) => ast?.nodes.get(*idx).map(|n| n.span.clone()),
        Binding::Heading => {
            let idx = usize::try_from(field?.node_index).ok()?;
            ast?.nodes.get(idx).map(|n| n.span.clone())
        }
        _ => None,
    }
}
fn shift_pos(pos: usize, edits: &[(Range<usize>, String)]) -> usize {
    let mut delta: isize = 0;
    for (r, rep) in edits {
        if r.end < pos || (r.end == pos && (r.start < r.end || r.start == pos)) {
            delta += rep.len() as isize - (r.end - r.start) as isize;
        } else if r.start < pos {
            return (r.start as isize + delta + rep.len() as isize).max(0) as usize;
        }
    }
    (pos as isize + delta).max(0) as usize
}
// Use UTF-8 boundaries for the smallest contiguous changed range within a slice,
// returning `(base_range, next_range)` relative to the full strings.
fn single_hunk_spans(
    base: &str,
    next: &str,
    base_offset: usize,
    next_offset: usize,
) -> Option<(Range<usize>, Range<usize>)> {
    if base == next {
        return None;
    }
    let start = base
        .chars()
        .zip(next.chars())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    let tail = base[start..]
        .chars()
        .rev()
        .zip(next[start..].chars().rev())
        .take_while(|(a, b)| a == b)
        .map(|(c, _)| c.len_utf8())
        .sum::<usize>();
    Some((
        base_offset + start..base_offset + base.len() - tail,
        next_offset + start..next_offset + next.len() - tail,
    ))
}
fn line_ranges(s: &str) -> Vec<Range<usize>> {
    let mut out = Vec::new();
    let bytes = s.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() {
        let start = pos;
        while pos < bytes.len() && bytes[pos] != b'\n' && bytes[pos] != b'\r' {
            pos += 1;
        }
        if pos > start {
            out.push(start..pos);
        }
        if pos < bytes.len() {
            let eol_start = pos;
            if bytes[pos] == b'\r' && bytes.get(pos + 1) == Some(&b'\n') {
                pos += 2;
            } else {
                pos += 1;
            }
            out.push(eol_start..pos);
        }
    }
    out
}
// When `base` has no trailing newline and `next` appends a newline separator
// (and optional trailing rules) after an edited final line, split the separator
// and appended tail into a separate insertion at `base.len()..base.len()`.
fn push_gap_hunks(
    base: &str,
    next: &str,
    gap_b: usize,
    b_end: usize,
    gap_n: usize,
    n_end: usize,
    hunks: &mut Vec<(Range<usize>, Range<usize>)>,
) {
    let b_slice = &base[gap_b..b_end];
    let n_slice = &next[gap_n..n_end];
    if b_end == base.len()
        && !b_slice.is_empty()
        && !b_slice.contains('\n')
        && !b_slice.contains('\r')
    {
        if let Some(nl_rel) = n_slice.find(['\r', '\n']) {
            if let Some(h) = single_hunk_spans(b_slice, &n_slice[..nl_rel], gap_b, gap_n) {
                hunks.push(h);
            }
            hunks.push((b_end..b_end, gap_n + nl_rel..n_end));
            return;
        }
    }
    if let Some(h) = single_hunk_spans(b_slice, n_slice, gap_b, gap_n) {
        hunks.push(h);
    }
}
// Compute multiple minimal non-overlapping UTF-8 byte replacement spans `(base_span, next_span)`.
fn differences_spans(base: &str, next: &str) -> Vec<(Range<usize>, Range<usize>)> {
    if base == next {
        return Vec::new();
    }
    let bl = line_ranges(base);
    let nl = line_ranges(next);
    if bl.is_empty() || nl.is_empty() {
        return single_hunk_spans(base, next, 0, 0).into_iter().collect();
    }
    let mut p = 0;
    while p < bl.len() && p < nl.len() && base[bl[p].clone()] == next[nl[p].clone()] {
        p += 1;
    }
    let mut s = 0;
    while p + s < bl.len()
        && p + s < nl.len()
        && base[bl[bl.len() - 1 - s].clone()] == next[nl[nl.len() - 1 - s].clone()]
    {
        s += 1;
    }
    let bm = &bl[p..bl.len() - s];
    let nm = &nl[p..nl.len() - s];
    let b_start = bm
        .first()
        .map(|r| r.start)
        .unwrap_or_else(|| bl.get(p).map_or(base.len(), |r| r.start));
    let b_end = bm.last().map_or(b_start, |r| r.end);
    let n_start = nm
        .first()
        .map(|r| r.start)
        .unwrap_or_else(|| nl.get(p).map_or(next.len(), |r| r.start));
    let n_end = nm.last().map_or(n_start, |r| r.end);
    if bm.is_empty() || nm.is_empty() || bm.len().saturating_mul(nm.len()) > 250_000 {
        let mut hunks = Vec::new();
        push_gap_hunks(base, next, b_start, b_end, n_start, n_end, &mut hunks);
        return hunks;
    }
    let rows = bm.len() + 1;
    let cols = nm.len() + 1;
    let mut dp = vec![0u32; rows * cols];
    for i in (0..bm.len()).rev() {
        for j in (0..nm.len()).rev() {
            dp[i * cols + j] = if base[bm[i].clone()] == next[nm[j].clone()] {
                dp[(i + 1) * cols + (j + 1)] + 1
            } else {
                dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
            };
        }
    }
    let mut hunks = Vec::new();
    let (mut i, mut j) = (0, 0);
    let mut gap_b = b_start;
    let mut gap_n = n_start;
    while i < bm.len() && j < nm.len() {
        if base[bm[i].clone()] == next[nm[j].clone()] {
            if let Some(h) = single_hunk_spans(
                &base[gap_b..bm[i].start],
                &next[gap_n..nm[j].start],
                gap_b,
                gap_n,
            ) {
                hunks.push(h);
            }
            gap_b = bm[i].end;
            gap_n = nm[j].end;
            i += 1;
            j += 1;
        } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
            i += 1;
        } else {
            j += 1;
        }
    }
    push_gap_hunks(base, next, gap_b, b_end, gap_n, n_end, &mut hunks);
    hunks
}
fn differences<'a>(base: &str, next: &'a str) -> Vec<(Range<usize>, &'a str)> {
    differences_spans(base, next)
        .into_iter()
        .map(|(bs, ns)| (bs, &next[ns]))
        .collect()
}
fn is_token_boundary(b: u8) -> bool {
    b.is_ascii_whitespace() || b"{}[](),;".contains(&b)
}
/// Expand character-level hunks onto whole Sieve token boundaries so merges
/// never splice characters inside a string, number, or identifier.
/// Maps each merged hunk's new-side span from its first and last raw edits so
/// multiple shrinking edits inside one multiline token never overflow or copy
/// trailing bytes. Returns `Err` (conflict fallback) rather than panicking.
fn token_hunks<'a>(
    base: &str,
    next: &'a str,
    tokens: &[Range<usize>],
) -> Result<Vec<(Range<usize>, &'a str)>> {
    let raw = differences_spans(base, next);
    let mut groups: Vec<(Range<usize>, usize, usize)> = Vec::with_capacity(raw.len());
    for (idx, (b_span, n_span)) in raw.iter().enumerate() {
        let rep = next.get(n_span.clone()).ok_or("Invalid edit span")?;
        let mut s = b_span.start;
        let mut e = b_span.end;
        for t in tokens {
            let touches = if b_span.start == b_span.end {
                (t.start < b_span.start && b_span.start < t.end)
                    || (b_span.start == t.end
                        && rep.as_bytes().first().is_some_and(|&b| !is_token_boundary(b)))
                    || (b_span.start == t.start
                        && rep.as_bytes().last().is_some_and(|&b| !is_token_boundary(b)))
            } else {
                b_span.start < t.end && t.start < b_span.end
            };
            if touches {
                s = s.min(t.start);
                e = e.max(t.end);
            }
        }
        if let Some((pb, _lo, hi)) = groups.last_mut() {
            if s < pb.end || (s == pb.end && pb.start < pb.end && s < e) {
                pb.start = pb.start.min(s);
                pb.end = pb.end.max(e);
                *hi = idx;
                continue;
            }
        }
        groups.push((s..e, idx, idx));
    }
    let mut out = Vec::with_capacity(groups.len());
    for (bs, lo, hi) in groups {
        let first = &raw[lo];
        let last = &raw[hi];
        let dl = first.0.start.checked_sub(bs.start).ok_or("Invalid hunk start")?;
        let dr = bs.end.checked_sub(last.0.end).ok_or("Invalid hunk end")?;
        let ns_start = first.1.start.checked_sub(dl).ok_or("Invalid mapped start")?;
        let ns_end = last.1.end.checked_add(dr).ok_or("Invalid mapped end")?;
        let slice = next.get(ns_start..ns_end).ok_or("Mapped hunk out of bounds")?;
        out.push((bs, slice));
    }
    Ok(out)
}
fn has_top_level_stop(src: &str) -> bool {
    Script::parse(src)
        .is_ok_and(|ast| ast.roots.iter().any(|&i| ast.nodes[i].key == "stop"))
}
fn first_top_level_stop_end(src: &str) -> Option<usize> {
    Script::parse(src).ok().and_then(|ast| {
        ast.roots
            .iter()
            .find(|&&i| ast.nodes[i].key == "stop")
            .map(|&i| ast.nodes[i].span.end)
    })
}
fn merge_scripts(base: &str, mine: &str, server: &str) -> Result<String> {
    let conflict =
        || Err("The same part changed on the server. Review both versions before saving.".into());
    let base_tokens = crate::server_rules::tokens(base).map_err(|_| {
        "The same part changed on the server. Review both versions before saving."
    })?;
    let Ok(local) = token_hunks(base, mine, &base_tokens) else {
        return conflict();
    };
    let Ok(remote) = token_hunks(base, server, &base_tokens) else {
        return conflict();
    };
    let mut out = String::with_capacity(server.len().max(mine.len()));
    let mut local_ranges: Vec<(Range<usize>, Range<usize>)> = Vec::new();
    let mut pos = 0usize;
    let (mut li, mut ri) = (0usize, 0usize);
    while li < local.len() || ri < remote.len() {
        match (local.get(li), remote.get(ri)) {
            (Some((ls, lt)), Some((rs, rt))) => {
                if ls == rs {
                    if lt == rt {
                        let Some(seg) = base.get(pos..ls.start) else { return conflict(); };
                        out.push_str(seg);
                        out.push_str(lt);
                        pos = ls.end;
                    } else if ls.start == ls.end
                        && Script::parse(rt).is_ok()
                        && Script::parse(lt).is_ok()
                    {
                        // Two whole-rule/command insertions at the same token boundary: keep both.
                        // Keep a server-inserted top-level `stop;` after the local rule so the local rule remains reachable.
                        let Some(seg) = base.get(pos..ls.start) else { return conflict(); };
                        out.push_str(seg);
                        if rt.trim().is_empty() && lt.starts_with(['\r', '\n']) {
                            let s0 = out.len();
                            out.push_str(lt);
                            if !lt.trim().is_empty() {
                                local_ranges.push((ls.clone(), s0..out.len()));
                            }
                        } else if lt.trim().is_empty() && rt.starts_with(['\r', '\n']) {
                            out.push_str(rt);
                        } else if has_top_level_stop(rt) && !has_top_level_stop(lt) {
                            let s0 = out.len();
                            out.push_str(lt);
                            let s1 = out.len();
                            if !lt.trim().is_empty() {
                                local_ranges.push((ls.clone(), s0..s1));
                            }
                            if !lt.ends_with('\n') && !rt.starts_with(['\r', '\n']) {
                                out.push('\n');
                            }
                            out.push_str(rt);
                        } else {
                            out.push_str(rt);
                            if !rt.ends_with('\n') && !lt.starts_with(['\r', '\n']) {
                                out.push('\n');
                            }
                            let s0 = out.len();
                            out.push_str(lt);
                            if !lt.trim().is_empty() {
                                local_ranges.push((ls.clone(), s0..out.len()));
                            }
                        }
                        pos = ls.end;
                    } else {
                        return conflict();
                    }
                    li += 1;
                    ri += 1;
                } else if ls.end <= rs.start && !(ls.start == rs.start && ls.start == ls.end) {
                    let Some(seg) = base.get(pos..ls.start) else { return conflict(); };
                    out.push_str(seg);
                    let s0 = out.len();
                    out.push_str(lt);
                    if !lt.trim().is_empty() {
                        local_ranges.push((ls.clone(), s0..out.len()));
                    }
                    pos = ls.end;
                    li += 1;
                } else if rs.end <= ls.start && !(rs.start == ls.start && rs.start == rs.end) {
                    let Some(seg) = base.get(pos..rs.start) else { return conflict(); };
                    out.push_str(seg);
                    out.push_str(rt);
                    pos = rs.end;
                    ri += 1;
                } else if ls.start == ls.end && ls.start == rs.start {
                    let Some(seg) = base.get(pos..ls.start) else { return conflict(); };
                    out.push_str(seg);
                    let s0 = out.len();
                    out.push_str(lt);
                    if !lt.trim().is_empty() {
                        local_ranges.push((ls.clone(), s0..out.len()));
                    }
                    pos = ls.start;
                    li += 1;
                } else if rs.start == rs.end && rs.start == ls.start {
                    let Some(seg) = base.get(pos..rs.start) else { return conflict(); };
                    out.push_str(seg);
                    out.push_str(rt);
                    pos = rs.start;
                    ri += 1;
                } else {
                    return conflict();
                }
            }
            (Some((ls, lt)), None) => {
                let Some(seg) = base.get(pos..ls.start) else { return conflict(); };
                out.push_str(seg);
                let s0 = out.len();
                out.push_str(lt);
                if !lt.trim().is_empty() {
                    local_ranges.push((ls.clone(), s0..out.len()));
                }
                pos = ls.end;
                li += 1;
            }
            (None, Some((rs, rt))) => {
                let Some(seg) = base.get(pos..rs.start) else { return conflict(); };
                out.push_str(seg);
                out.push_str(rt);
                pos = rs.end;
                ri += 1;
            }
            (None, None) => break,
        }
    }
    let Some(tail) = base.get(pos..) else { return conflict(); };
    out.push_str(tail);
    let merged_ast = Script::parse(&out)?;
    // Verify reachability after merge: if a server edit placed an unconditional
    // top-level `stop;` ahead of any newly added or edited local rule, conflict.
    if let Some(stop_end) = merged_ast
        .roots
        .iter()
        .find(|&&i| merged_ast.nodes[i].key == "stop")
        .map(|&i| merged_ast.nodes[i].span.end)
    {
        let base_stop_end = first_top_level_stop_end(base);
        for (bs, os) in &local_ranges {
            let was_unreachable = base_stop_end.is_some_and(|be| bs.start >= be);
            if !was_unreachable
                && os.start >= stop_end
                && merged_ast.nodes.iter().any(|n| {
                    n.key != "require"
                        && n.span.start >= stop_end
                        && n.span.start < os.end
                        && os.start < n.span.end
                })
            {
                return conflict();
            }
        }
    }
    Ok(out)
}
fn conflict_lines(mine: &str, server: &str) -> (Vec<ConflictLine>, Vec<ConflictLine>) {
    let m: Vec<&str> = mine.lines().collect();
    let s: Vec<&str> = server.lines().collect();
    let mut m_same = vec![false; m.len()];
    let mut s_same = vec![false; s.len()];
    if !m.is_empty() && !s.is_empty() && m.len().saturating_mul(s.len()) <= 250_000 {
        let cols = s.len() + 1;
        let mut dp = vec![0u32; (m.len() + 1) * cols];
        for i in (0..m.len()).rev() {
            for j in (0..s.len()).rev() {
                dp[i * cols + j] = if m[i] == s[j] {
                    dp[(i + 1) * cols + (j + 1)] + 1
                } else {
                    dp[(i + 1) * cols + j].max(dp[i * cols + (j + 1)])
                };
            }
        }
        let (mut i, mut j) = (0, 0);
        while i < m.len() && j < s.len() {
            if m[i] == s[j] {
                m_same[i] = true;
                s_same[j] = true;
                i += 1;
                j += 1;
            } else if dp[(i + 1) * cols + j] >= dp[i * cols + (j + 1)] {
                i += 1;
            } else {
                j += 1;
            }
        }
    } else {
        for (i, (a, b)) in m.iter().zip(s.iter()).enumerate() {
            if a == b {
                m_same[i] = true;
                s_same[i] = true;
            }
        }
    }
    let to_lines = |lines: &[&str], same: &[bool]| -> Vec<ConflictLine> {
        if lines.is_empty() {
            return vec![ConflictLine {
                text: "".into(),
                changed: false,
            }];
        }
        lines
            .iter()
            .zip(same)
            .map(|(line, &eq)| ConflictLine {
                text: crate::bidi::strip_bidi_controls(line).into(),
                changed: !eq,
            })
            .collect()
    };
    (to_lines(&m, &m_same), to_lines(&s, &s_same))
}
fn extract_error_line(error: &str) -> Option<usize> {
    let lower = error.to_ascii_lowercase();
    let idx = lower.find("line ")?;
    error[idx + 5..]
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|&n| n > 0)
}
fn extract_error_col(error: &str) -> Option<usize> {
    let stripped = strip_sieve_response(error);
    let lower = stripped.to_ascii_lowercase();
    for needle in ["column ", "col ", "col:", "char "] {
        if let Some(idx) = lower.find(needle) {
            if let Some(n) = stripped[idx + needle.len()..]
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|&n| n > 0)
            {
                return Some(n);
            }
        }
    }
    if let Some(idx) = lower.find("line ") {
        let after = &stripped[idx + 5..];
        let digits = after.bytes().take_while(|b| b.is_ascii_digit()).count();
        if digits > 0 && after.as_bytes().get(digits) == Some(&b':') {
            let rest = &after[digits + 1..];
            if let Some(n) = rest
                .split(|c: char| !c.is_ascii_digit())
                .next()
                .and_then(|s| s.parse::<usize>().ok())
                .filter(|&n| n > 0)
            {
                return Some(n);
            }
        }
    }
    None
}
fn extract_error_hints(error: &str) -> Vec<String> {
    let stripped = strip_sieve_response(error);
    let mut hints = Vec::new();
    let bytes = stripped.as_bytes();
    let mut i = 0;
    while i < bytes.len() {
        let b = bytes[i];
        if b == b'\'' || b == b'"' {
            let start = i + 1;
            i += 1;
            while i < bytes.len() && bytes[i] != b {
                if bytes[i] == b'\\' && i + 1 < bytes.len() {
                    i += 1;
                }
                i += 1;
            }
            if i < bytes.len() && i > start {
                hints.push(stripped[start..i].to_owned());
            }
            i += 1;
            continue;
        }
        if b == b':'
            && (i == 0 || bytes[i - 1].is_ascii_whitespace() || bytes[i - 1] == b'(')
            && bytes.get(i + 1).is_some_and(|c| c.is_ascii_alphabetic())
        {
            let start = i;
            i += 1;
            while i < bytes.len()
                && (bytes[i].is_ascii_alphanumeric() || bytes[i] == b'_' || bytes[i] == b'-')
            {
                i += 1;
            }
            hints.push(stripped[start..i].to_owned());
            continue;
        }
        i += 1;
    }
    hints
}
fn empty_sieve_match_value<'a>(
    ast: &'a Script,
    before_src: &str,
) -> Option<(Range<usize>, &'a str)> {
    let changed_next: Vec<Range<usize>> = if before_src.is_empty() {
        Vec::new()
    } else {
        differences_spans(before_src, &ast.source)
            .into_iter()
            .map(|(_, ns)| ns)
            .collect()
    };
    let is_new_or_edited = |span: &Range<usize>| {
        before_src.is_empty()
            || changed_next
                .iter()
                .any(|ns| ns.start < span.end && span.start < ns.end)
    };
    for n in &ast.nodes {
        if !matches!(
            n.key.as_str(),
            "header"
                | "address"
                | "envelope"
                | "body"
                | "exists"
                | "date"
                | "currentdate"
                | "mailboxexists"
                | "spamtest"
                | "virustest"
                | "valid_notify_method"
                | "notify_method_capability"
                | "valid_ext_list"
        ) {
            continue;
        }
        let args_lower: Vec<String> = n
            .args
            .iter()
            .map(|r| decode(&ast.source[r.clone()]).to_ascii_lowercase())
            .collect();
        let has_explicit_match = args_lower
            .iter()
            .any(|a| matches!(a.as_str(), ":is" | ":contains" | ":matches" | ":regex"));
        let is_null_envelope = n.key == "envelope"
            && (!has_explicit_match || args_lower.iter().any(|a| a == ":is"))
            && args_lower.iter().any(|a| a == "from");
        for op_range in &n.operands {
            for j in op_range.clone() {
                let Some(span) = n.args.get(j) else { continue };
                let raw = &ast.source[span.clone()];
                if raw.starts_with(':') {
                    continue;
                }
                if decode(raw).is_empty() {
                    let is_key = n.operands.last().is_some_and(|r| r.contains(&j));
                    if is_null_envelope && is_key {
                        continue;
                    }
                    if !is_new_or_edited(span) {
                        continue;
                    }
                    return Some((span.clone(), n.key.as_str()));
                }
            }
        }
    }
    None
}
fn confirm_dialog_height(message: &str, has_details: bool) -> f32 {
    let lines = (message.chars().count() as f32 / 48.0).ceil().max(1.0);
    let extra = if has_details { 48.0 } else { 0.0 };
    (156.0 + lines * 22.0 + extra).clamp(190.0, 420.0)
}
fn strip_sieve_response(raw: &str) -> String {
    let s = raw.trim();
    let rest = s
        .strip_prefix("NO ")
        .or_else(|| s.strip_prefix("BYE "))
        .or_else(|| s.strip_prefix("no "))
        .or_else(|| s.strip_prefix("bye "))
        .unwrap_or(s)
        .trim();
    if let Some(inner) = rest.strip_prefix('"').and_then(|v| v.strip_suffix('"')) {
        inner.replace("\\\"", "\"").replace("\\\\", "\\")
    } else {
        rest.to_owned()
    }
}
fn translate_sieve_diagnostic(reason: &str, ui: &Desktop) -> Option<String> {
    let lower = reason.to_ascii_lowercase();
    let key = if lower.contains("invalid test") || lower.contains("unknown test") {
        "Unknown or invalid condition"
    } else if lower.contains("unknown command") || lower.contains("invalid command") {
        "Unknown or invalid action"
    } else if lower.contains("missing require")
        || lower.contains("must be required")
        || lower.contains("not enabled")
        || lower.contains("unsupported extension")
        || lower.contains("unknown capability")
    {
        "This server does not support a required rule feature"
    } else if lower.contains("invalid address") {
        "Invalid email address"
    } else if lower.contains("invalid regex") || lower.contains("regular expression") {
        "Invalid regular expression"
    } else if lower.contains("quota") || lower.contains("too large") || lower.contains("exceeded") {
        "The script exceeds the server size limit"
    } else if lower.contains("syntax error")
        || lower.contains("parse error")
        || lower.contains("unexpected")
    {
        "Invalid rule syntax"
    } else {
        return None;
    };
    Some(tr(ui, key))
}
pub(super) fn friendly_server_error(raw: &str, ui: &Desktop) -> (String, Option<String>) {
    let lower = raw.to_ascii_lowercase();
    let clean = strip_sieve_response(raw);
    if lower.contains("(active)") || (lower.contains("active") && lower.contains("delete")) {
        return (
            tr(ui, "Turn this rule off before deleting it."),
            Some(raw.to_owned()),
        );
    }
    if let Some(line) = extract_error_line(raw) {
        let detail = clean
            .split_once(':')
            .map(|(_, r)| r.trim())
            .filter(|r| !r.is_empty());
        let prefix = crate::i18n::tr_fmt("Rule syntax error on line {}", &[&line]);
        let msg = match detail {
            Some(reason) => {
                if let Some(translated) = translate_sieve_diagnostic(reason, ui) {
                    format!("{prefix}: {translated}")
                } else if crate::i18n::is_rtl() {
                    prefix
                } else {
                    format!("{prefix}: {}", crate::bidi::strip_bidi_controls(reason))
                }
            }
            None => prefix,
        };
        return (msg, Some(raw.to_owned()));
    }
    if lower.contains("authentication failed")
        || lower.contains("auth failed")
        || lower.contains("invalid credentials")
        || lower.contains("login failed")
        || lower.contains("bad username")
        || lower.contains("wrong password")
        || lower.contains("unauthorized")
        || lower.contains("no compatible managesieve sign-in")
    {
        return (
            tr(
                ui,
                "Sign-in rejected by the server. Check your password or reconnect this account.",
            ),
            Some(raw.to_owned()),
        );
    }
    if lower.contains("timed out") || lower.contains("timeout") || lower.contains("10060") {
        return (
            tr(ui, "The server took too long to respond. Try again."),
            Some(raw.to_owned()),
        );
    }
    if lower.contains("actively refused")
        || lower.contains("connection refused")
        || lower.contains("10061")
        || lower.contains("os error")
        || lower.contains("could not find")
        || lower.contains("failed to lookup")
        || lower.contains("network is unreachable")
        || lower.contains("host unreachable")
        || lower.contains("connection reset")
        || lower.contains("broken pipe")
        || lower.contains("unexpected eof")
    {
        return (
            tr(
                ui,
                "Can't reach the server. Check your connection and try again.",
            ),
            Some(raw.to_owned()),
        );
    }
    if lower.contains("certificate") || lower.contains("tls") || lower.contains("handshake") {
        return (
            tr(ui, "Couldn't verify a secure connection to the server."),
            Some(raw.to_owned()),
        );
    }
    if raw.starts_with("NO ") || raw.starts_with("BYE ") || raw == "NO" || raw == "BYE" {
        return (
            tr(ui, "The server rejected this rule change."),
            Some(raw.to_owned()),
        );
    }
    (tr(ui, raw), None)
}
fn reapply(old: &Value, mine: &Value, fresh: &Value) -> Result<Value> {
    let mut merged = fresh.clone();
    for (key, value) in mine.as_object().ok_or("Invalid rule")? {
        if value == &old[key] || value == &fresh[key] {
            continue;
        }
        if matches!(
            key.as_str(),
            "conditions" | "actions" | "exceptions" | "criteria" | "action"
        ) {
            if !merged[key].is_object() {
                merged[key] = json!({})
            }
            let mine_fields = value.as_object().ok_or("Invalid rule field")?;
            for (name, field) in mine_fields {
                if *field != old[key][name] {
                    if fresh[key][name] != old[key][name] && fresh[key][name] != *field {
                        return Err(
                            "The same part changed on the server. Review both versions before saving."
                                .into(),
                        );
                    }
                    merged[key][name] = field.clone()
                }
            }
            // A Gmail field cleared in the draft is gone from it: the merge
            // keeps it cleared, unless the server changed that same field.
            if matches!(key.as_str(), "criteria" | "action") {
                for (name, was) in old[key].as_object().into_iter().flatten() {
                    if mine_fields.contains_key(name) {
                        continue;
                    }
                    let server = &fresh[key][name];
                    if server != was && !server.is_null() {
                        return Err(
                            "The same part changed on the server. Review both versions before saving."
                                .into(),
                        );
                    }
                    if let Some(o) = merged[key].as_object_mut() {
                        o.remove(name);
                    }
                }
            }
        } else if matches!(key.as_str(), "script" | "Sieve") && old[key] != fresh[key] {
            let base = old[key].as_str().ok_or("Missing script")?;
            let mine_src = value.as_str().ok_or("Missing script")?;
            let server = fresh[key].as_str().ok_or("Missing script")?;
            merged[key] = json!(merge_scripts(base, mine_src, server)?);
        } else if old[key] != fresh[key] {
            return Err(
                "The same part changed on the server. Review both versions before saving.".into(),
            );
        } else {
            merged[key] = value.clone()
        }
    }
    Ok(merged)
}
impl Workspace {
    pub(crate) fn rule_edited(&mut self, index: i32, ui: &Desktop) -> Option<u64> {
        if ui.get_busy() || self.server.editor.as_ref().is_some_and(|e| e.remote.is_some()) {
            return None;
        }
        let i = index as usize;
        self.server
            .editor
            .as_ref()?
            .clear_conflicts(&mut self.fields, i, Some(ui));
        let mut edit_error: Option<String> = None;
        if let Some(e) = self.server.editor.as_mut().filter(|e| i < e.bindings.len()) {
            use slint::Model;
            // Even an initially empty option or number field must keep the Slint
            // model synchronized so subsequent programmatic edits trigger resync.
            if matches!(&e.bindings[i], Binding::Option(opt) if opt.string_field())
                || matches!(&e.bindings[i], Binding::Token(_, Token::Number))
            {
                ui.get_fields().set_row_data(i, self.fields[i].clone());
            }
            // Entering a new interval number adopts the currently selected unit
            // (for example after switching 3600 s to Days and typing 2).
            if matches!(&e.bindings[i], Binding::Token(_, Token::Number)) {
                if let Some(u) = (0..i)
                    .rev()
                    .take_while(|&k| !self.fields[k].heading)
                    .find(|&k| {
                        matches!(
                            &e.bindings[k],
                            Binding::Option(opt) if opt.interval_unit.is_some()
                        )
                    })
                {
                    if let Binding::Option(opt) = &mut e.bindings[u] {
                        opt.interval_unit = Some(self.fields[u].value.to_string());
                    }
                }
            }
            // Switching a field (such as fileinto/mailboxexists Folder) to
            // "Uses variables" clears its ComboBox choices so expressions can be typed.
            if let Binding::Mode(_, saved_choices) = &e.bindings[i] {
                if i > 0 {
                    let uses_vars = self.fields[i]
                        .choices
                        .iter()
                        .nth(1)
                        .is_some_and(|v| v == self.fields[i].value);
                    if uses_vars {
                        if !self.fields[i - 1].editable_choices
                            && self.fields[i - 1].choices.row_count() > 0
                        {
                            self.fields[i - 1].choices = Default::default();
                            ui.get_fields().set_row_data(i - 1, self.fields[i - 1].clone());
                        }
                    } else if !self.fields[i - 1].editable_choices
                        && !saved_choices.is_empty()
                        && self.fields[i - 1].choices.row_count() == 0
                        && !self.fields[i - 1].value.contains("${")
                    {
                        let mut restored = saved_choices.clone();
                        let current = self.fields[i - 1].value.to_string();
                        if !restored.contains(&current) {
                            restored.push(current);
                        }
                        self.fields[i - 1].choices =
                            model(restored.into_iter().map(Into::into).collect());
                        ui.get_fields().set_row_data(i - 1, self.fields[i - 1].clone());
                    }
                }
            }
            match e.convert_unit(&mut self.fields, i) {
                Ok(Some(j)) => {
                    ui.get_fields().set_row_data(j, self.fields[j].clone());
                    if let Binding::Option(opt) = &mut e.bindings[i] {
                        opt.interval_unit = Some(self.fields[i].value.to_string())
                    }
                }
                Ok(None) => {}
                Err(err) => edit_error = Some(tr(ui, &err.to_string())),
            }
        }
        self.server.revision += 1;
        // Editing the rule invalidates any displayed preview results.
        ui.set_rule_preview_open(false);
        ui.set_rule_preview_summary("".into());
        ui.set_rule_preview_note("".into());
        ui.set_rule_preview_empty("".into());
        ui.set_rule_preview_items(model(vec![]));
        if let Some(err_msg) = edit_error {
            let rule_idx = (0..=i)
                .rev()
                .find(|&k| self.fields.get(k).is_some_and(|f| f.heading))
                .unwrap_or(i);
            ui.set_rule_error_index(index);
            ui.set_rule_error_rule_index(rule_idx as i32);
            ui.set_rule_error(err_msg.into());
            ui.set_rule_error_focus_pending(false);
        } else {
            ui.set_rule_error_index(-1);
            ui.set_rule_error_rule_index(-1);
            ui.set_rule_error("".into());
            ui.set_rule_error_focus_pending(false);
        }
        ui.set_status_details("".into());
        ui.set_status_details_open(false);
        Some(self.server.revision)
    }
    pub(super) fn show_rule_line_error(&self, error: &str, focus: bool, ui: &Desktop) -> bool {
        let Some(line) = extract_error_line(error) else {
            return false;
        };
        let Some(e) = self.server.editor.as_ref() else {
            return false;
        };
        let (script, mapped_spans): (&str, Option<&[Option<Range<usize>>]>) =
            if let Some(snap) = e.last_checked.as_ref() {
                (snap.script.as_str(), Some(snap.spans.as_slice()))
            } else {
                (source(&e.draft), None)
            };
        let ast = if mapped_spans.is_none() {
            Script::parse(script).ok()
        } else {
            None
        };
        let line_of = |at: usize| {
            let clamped = at.min(script.len());
            script[..clamped].bytes().filter(|&b| b == b'\n').count() + 1
        };
        let line_start = if line <= 1 {
            0
        } else {
            script
                .bytes()
                .enumerate()
                .filter(|(_, b)| *b == b'\n')
                .nth(line - 2)
                .map_or(script.len(), |(pos, _)| pos + 1)
        };
        let col = extract_error_col(error);
        let hints = extract_error_hints(error);
        let mut line_fields: Vec<(usize, Range<usize>)> = Vec::new();
        let mut line_headings: Vec<(usize, Range<usize>)> = Vec::new();
        let mut best_covering = None;
        let mut nearest_before = None;
        for (i, b) in e.bindings.iter().enumerate() {
            let span = if let Some(spans) = mapped_spans {
                spans.get(i).and_then(Clone::clone)
            } else {
                binding_span_in(b, self.fields.get(i), ast.as_ref())
            };
            let Some(span) = span else {
                continue;
            };
            let start_line = line_of(span.start);
            let end_line = line_of(span.end.saturating_sub(1).max(span.start));
            let is_heading = self.fields.get(i).is_some_and(|f| f.heading);
            if start_line == line {
                if is_heading {
                    line_headings.push((i, span.clone()));
                } else if span.start < span.end {
                    line_fields.push((i, span.clone()));
                }
            } else if start_line <= line && line <= end_line && best_covering.is_none() {
                best_covering = Some(i);
            }
            if start_line <= line {
                nearest_before = Some(i);
            }
        }
        let exact_by_col = col.and_then(|c| {
            let target = line_start.saturating_add(c.saturating_sub(1)).min(script.len());
            line_fields
                .iter()
                .filter(|(_, r)| r.start <= target && target < r.end)
                .min_by_key(|(_, r)| r.end - r.start)
                .map(|(i, _)| *i)
                .or_else(|| {
                    line_fields
                        .iter()
                        .min_by_key(|(_, r)| {
                            if target < r.start {
                                r.start - target
                            } else {
                                target.saturating_sub(r.end)
                            }
                        })
                        .map(|(i, _)| *i)
                })
        });
        let exact_by_hint = if exact_by_col.is_none() && !hints.is_empty() {
            let mut matched = Vec::new();
            for (i, r) in &line_fields {
                let raw = script.get(r.clone()).unwrap_or_default();
                let decoded = decode(raw);
                let val = self.fields.get(*i).map(|f| f.value.as_str()).unwrap_or("");
                if hints.iter().any(|h| {
                    h.eq_ignore_ascii_case(raw)
                        || h.eq_ignore_ascii_case(&decoded)
                        || h.eq_ignore_ascii_case(val)
                }) {
                    matched.push(*i);
                }
            }
            if matched.len() == 1 {
                Some(matched[0])
            } else {
                None
            }
        } else {
            None
        };
        let chosen_from_line = exact_by_col
            .or(exact_by_hint)
            .or_else(|| (line_fields.len() == 1).then(|| line_fields[0].0))
            .or_else(|| {
                // Ambiguous line with multiple operands: highlight the owning command heading.
                line_fields
                    .first()
                    .and_then(|(fi, _)| {
                        (0..=*fi)
                            .rev()
                            .find(|&k| self.fields.get(k).is_some_and(|f| f.heading))
                    })
                    .or_else(|| line_headings.first().map(|(i, _)| *i))
            });
        let Some(field_idx) = chosen_from_line
            .or(best_covering)
            .or(nearest_before)
            .or_else(|| (!self.fields.is_empty()).then_some(0))
        else {
            return false;
        };
        let rule_idx = (0..=field_idx)
            .rev()
            .find(|&k| self.fields.get(k).is_some_and(|f| f.heading))
            .unwrap_or(field_idx);
        let (friendly_msg, _) = friendly_server_error(error, ui);
        ui.set_rule_error_rule_index(rule_idx as i32);
        ui.set_rule_error_index(field_idx as i32);
        ui.set_rule_error(friendly_msg.into());
        if focus {
            ui.set_rule_error_reveal(ui.get_rule_error_reveal() + 1);
            ui.set_rule_error_focus_pending(true);
            ui.set_rule_error_focus(ui.get_rule_error_focus() + 1);
        } else {
            ui.set_rule_error_focus_pending(false);
        }
        true
    }
    #[cfg(test)]
    pub(crate) fn rule_check(&mut self, revision: u64, ui: &Desktop) -> Option<Value> {
        match self.rule_check_step(revision, ui) {
            LiveCheck::Request(req) => Some(req),
            LiveCheck::RetryAfter(_) | LiveCheck::Skip => None,
        }
    }
    pub(crate) fn rule_check_step(&mut self, revision: u64, ui: &Desktop) -> LiveCheck {
        const LIVE_CHECK_MIN_GAP: std::time::Duration = std::time::Duration::from_secs(10);
        const LIVE_CHECK_WINDOW: std::time::Duration = std::time::Duration::from_secs(60);
        const LIVE_CHECK_MAX_PER_WINDOW: usize = 4;
        if self.server.revision != revision {
            return LiveCheck::Skip;
        }
        let Some(mut e) = self.server.editor.clone() else {
            return LiveCheck::Skip;
        };
        if e.remote.is_some() {
            return LiveCheck::Skip;
        }
        if ui.get_busy() {
            self.server.pending_live_check = true;
            return LiveCheck::RetryAfter(std::time::Duration::from_millis(500));
        }
        let Some(a) = self.accounts.iter().find(|a| a.id == e.account).cloned() else {
            return LiveCheck::Skip;
        };
        let snapshot = match e.collect_with_snapshot(&self.fields, &a, "Check") {
            Ok(s) => s,
            Err(err) => {
                if let Some(fi) = e.last_error_field {
                    let rule_idx = (0..=fi)
                        .rev()
                        .find(|&k| self.fields.get(k).is_some_and(|f| f.heading))
                        .unwrap_or(fi);
                    ui.set_rule_error_index(fi as i32);
                    ui.set_rule_error_rule_index(rule_idx as i32);
                } else {
                    ui.set_rule_error_index(-1);
                    ui.set_rule_error_rule_index(-1);
                }
                ui.set_rule_error_focus_pending(false);
                ui.set_rule_error(tr(ui, &err.to_string()).into());
                return LiveCheck::Skip;
            }
        };
        if !e.can_check() {
            return LiveCheck::Skip;
        }
        let script = source(&e.draft).to_owned();
        // Local parse gate avoids network traffic for locally invalid scripts.
        if let Err(err) = Script::parse(&script) {
            if let Some(ed) = self.server.editor.as_mut() {
                ed.last_checked = snapshot;
            }
            let msg = err.to_string();
            if !self.show_rule_line_error(&msg, false, ui) {
                ui.set_rule_error_index(-1);
                ui.set_rule_error_rule_index(-1);
                ui.set_rule_error(tr(ui, &msg).into());
            }
            return LiveCheck::Skip;
        }
        if self.server.last_live_checked.as_deref() == Some(script.as_str()) {
            return LiveCheck::Skip;
        }
        if self
            .server
            .in_flight_live_check
            .as_ref()
            .is_some_and(|(r, s)| *r == revision && s == &script)
        {
            return LiveCheck::Skip;
        }
        let now = std::time::Instant::now();
        while self
            .server
            .live_check_times
            .front()
            .is_some_and(|t| now.duration_since(*t) >= LIVE_CHECK_WINDOW)
        {
            self.server.live_check_times.pop_front();
        }
        let mut wait: Option<std::time::Duration> = None;
        if let Some(last) = self.server.live_check_times.back() {
            let elapsed = now.duration_since(*last);
            if elapsed < LIVE_CHECK_MIN_GAP {
                wait = Some(LIVE_CHECK_MIN_GAP - elapsed);
            }
        }
        if self.server.live_check_times.len() >= LIVE_CHECK_MAX_PER_WINDOW {
            if let Some(oldest) = self.server.live_check_times.front() {
                let elapsed = now.duration_since(*oldest);
                if elapsed < LIVE_CHECK_WINDOW {
                    let rem = LIVE_CHECK_WINDOW - elapsed;
                    wait = Some(wait.map_or(rem, |w| w.max(rem)));
                }
            }
        }
        if let Some(delay) = wait {
            return LiveCheck::RetryAfter(delay.max(std::time::Duration::from_millis(250)));
        }
        self.server.live_check_times.push_back(now);
        self.server.in_flight_live_check = Some((revision, script));
        if let Some(ed) = self.server.editor.as_mut() {
            ed.last_checked = snapshot;
        }
        LiveCheck::Request(
            json!({"op":"rule-check","account":e.account,"revision":revision,
            "change":{"kind":"check","patch":e.draft}}),
        )
    }
    pub(crate) fn rule_checked(
        &mut self,
        revision: Option<u64>,
        result: std::result::Result<Value, String>,
        ui: &Desktop,
    ) -> bool {
        let in_flight = self
            .server
            .in_flight_live_check
            .as_ref()
            .is_some_and(|(r, _)| Some(*r) == revision)
            .then(|| self.server.in_flight_live_check.take())
            .flatten();
        if revision != Some(self.server.revision) || self.server.editor.is_none() {
            return false;
        }
        if ui.get_busy() {
            // Do not mark this script checked; reschedule once busy clears.
            self.server.pending_live_check = true;
            return true;
        }
        if let Some((_, checked_script)) = in_flight {
            self.server.last_live_checked = Some(checked_script);
        }
        let error = match result {
            Err(e) => e,
            Ok(v) if v["notApplied"] == true || v["outcomeUnknown"] == true => v["detail"]
                .as_str()
                .or_else(|| v["error"].as_str())
                .filter(|s| !s.is_empty())
                .unwrap_or("Check failed")
                .to_owned(),
            Ok(_) => String::new(),
        };
        if error.is_empty() {
            ui.set_rule_error("".into());
            ui.set_rule_error_index(-1);
            ui.set_rule_error_rule_index(-1);
            ui.set_rule_error_focus_pending(false);
            return false;
        }
        if !self.show_rule_line_error(&error, false, ui) {
            let (friendly_msg, _) = friendly_server_error(&error, ui);
            ui.set_rule_error(friendly_msg.into());
        }
        false
    }
    pub(in crate::workspace::server) fn edit_server(
        &mut self,
        id: &str,
        action: &str,
        mut before: Value,
        seed: Value,
        ui: &Desktop,
    ) -> Result<()> {
        let data = &self
            .server
            .cache
            .get(id)
            .ok_or("Open Server rules first")?
            .1;
        let rules = data["rules"]
            .as_array()
            .ok_or("Server rules not supported")?;
        let a = self
            .accounts
            .iter()
            .find(|a| a.id == id)
            .ok_or("Account missing")?;
        if a.provider == "proton-native"
            && matches!(action, "Edit" | "Duplicate")
            && !before["Sieve"].is_string()
        {
            return Err(tr(ui, "Proton did not return this filter's Sieve source.").into());
        }
        let mut draft = before.clone();
        let mut create = matches!(action, "New" | "Duplicate");
        let single_active = data["capabilities"]["singleActive"] == true;
        let mut inactive_notice = None;
        let gmail = data["capabilities"]["gmail"] == true;
        if create && gmail {
            draft = if action == "New" {
                json!({"criteria": gmail_seed(&seed), "action": {"removeLabelIds": ["UNREAD"]}})
            } else {
                let mut copy = json!({});
                for k in ["criteria", "action"] {
                    copy[k] = before[k].clone();
                }
                copy
            };
            before = Value::Null;
        } else if create {
            if action == "New" {
                let active_sieve = if single_active && a.provider != "outlook" && a.provider != "proton-native" {
                    rules
                        .iter()
                        .find(|r| enabled(r) && !locked(r) && Script::parse(source(r)).is_ok())
                        .cloned()
                } else {
                    None
                };
                if let Some(active) = active_sieve {
                    let appended = sieve::append_rule(
                        source(&active),
                        &sieve::initial(&seed),
                        &val(&data["capabilities"], "/sieve"),
                    )?;
                    before = active.clone();
                    draft = active;
                    draft["script"] = json!(appended);
                    create = false;
                } else {
                    draft = match a.provider.as_str() {
                        "outlook" => {
                            json!({"displayName":"","conditions":if seed.is_object(){seed}else{json!({"subjectContains":[""]})},"actions":{"markAsRead":true}})
                        }
                        "proton-native" => json!({"Name":"","Sieve":sieve::initial(&seed)}),
                        _ => json!({"id":"","script":sieve::initial(&seed)}),
                    };
                    before = Value::Null;
                }
            } else {
                let key = match a.provider.as_str() {
                    "outlook" => "displayName",
                    "proton-native" => "Name",
                    _ => "id",
                };
                draft[key] = json!(format!("{} ({})", label(&before), tr(ui, "Copy")));
                before = Value::Null;
            }
            if create && single_active && a.provider != "outlook" && a.provider != "proton-native" {
                inactive_notice = Some(tr(
                    ui,
                    "This script is inactive and won't run until you activate it.",
                ));
            }
            if create && a.provider == "outlook" {
                if let Some(fields) = draft.as_object_mut() {
                    fields.retain(|k, _| {
                        matches!(
                            k.as_str(),
                            "displayName" | "actions" | "conditions" | "exceptions"
                        )
                    });
                }
                draft["sequence"] = json!(
                    rules
                        .iter()
                        .filter_map(|r| r["sequence"].as_u64())
                        .max()
                        .unwrap_or(0)
                        .checked_add(1)
                        .ok_or("Invalid position")?
                );
                draft["isEnabled"] = json!(action == "New");
            }
        }
        let known_ids: std::collections::HashSet<String> = if create {
            rules.iter().map(|r| rid(r).to_owned()).collect()
        } else {
            std::collections::HashSet::new()
        };
        let caps = data["capabilities"].clone();
        let contacts = data["contacts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        let editor_gen = self.next_server_token();
        let e = Editor {
            account: id.into(),
            remote: None,
            conflict_draft_text: None,
            last_checked: None,
            last_error_field: None,
            deactivate_name: None,
            inactive_notice,
            reenable: None,
            editor_gen,
            pending_create_reconcile: None,
            pending_create_confirmed: false,
            pending_create_id: None,
            pending_create_needs_consent: false,
            pending_create_missing_checks: 0,
            reconcile_floor: None,
            reconcile_token: None,
            known_ids,
            draft,
            before,
            kind: if create {
                "create"
            } else if action == "Delete" {
                "delete"
            } else {
                "update"
            }
            .into(),
            caps,
            bindings: vec![],
            contacts,
        };
        self.show_server_editor(e, ui)
    }
    pub(in crate::workspace::server) fn confirm_server_toggle(
        &mut self,
        id: &str,
        before: Value,
        turning_on: bool,
        other_active: Option<String>,
        ui: &Desktop,
    ) -> Result<()> {
        let caps = self
            .server
            .cache
            .get(id)
            .map(|(_, d)| d["capabilities"].clone())
            .unwrap_or(Value::Null);
        let e = Editor {
            account: id.into(),
            remote: None,
            conflict_draft_text: None,
            last_checked: None,
            last_error_field: None,
            deactivate_name: other_active,
            inactive_notice: None,
            reenable: None,
            editor_gen: 0,
            pending_create_reconcile: None,
            pending_create_confirmed: false,
            pending_create_id: None,
            pending_create_needs_consent: false,
            pending_create_missing_checks: 0,
            reconcile_floor: None,
            reconcile_token: None,
            known_ids: std::collections::HashSet::new(),
            draft: before.clone(),
            before,
            kind: if turning_on { "activate" } else { "deactivate" }.into(),
            caps,
            bindings: vec![],
            contacts: vec![],
        };
        self.show_server_editor(e, ui)
    }
    pub(in crate::workspace::server) fn confirm_server_reenable(
        &mut self,
        id: &str,
        state: ReenableState,
        ui: &Desktop,
    ) -> Result<()> {
        let caps = self
            .server
            .cache
            .get(id)
            .map(|(_, d)| d["capabilities"].clone())
            .unwrap_or(Value::Null);
        let rule = match &state {
            ReenableState::OffCanRestore { rule, .. } => rule.clone(),
            ReenableState::OffOriginalGone { id, .. }
            | ReenableState::ReplacedByOther { id, .. }
            | ReenableState::StillActive { id, .. }
            | ReenableState::ReloadFailed { id, .. }
            | ReenableState::Unconfirmed { id, .. } => json!({"id": id, "enabled": false}),
        };
        let e = Editor {
            account: id.into(),
            remote: None,
            conflict_draft_text: None,
            last_checked: None,
            last_error_field: None,
            deactivate_name: None,
            inactive_notice: None,
            reenable: Some(state),
            editor_gen: 0,
            pending_create_reconcile: None,
            pending_create_confirmed: false,
            pending_create_id: None,
            pending_create_needs_consent: false,
            pending_create_missing_checks: 0,
            reconcile_floor: None,
            reconcile_token: None,
            known_ids: std::collections::HashSet::new(),
            draft: rule.clone(),
            before: rule,
            kind: "re-enable".into(),
            caps,
            bindings: vec![],
            contacts: vec![],
        };
        self.show_server_editor(e, ui)
    }
    pub(super) fn show_rule_conflict(&mut self, account: &str, data: &Value, ui: &Desktop) -> bool {
        if let Some(act) = self
            .server
            .editor
            .clone()
            .filter(|e| e.account == account && e.kind == "activate")
        {
            let target_id = rid(&act.before).to_owned();
            let rules = data["rules"].as_array();
            let target = rules
                .and_then(|rs| rs.iter().find(|r| rid(r) == target_id))
                .cloned();
            let other_active = rules.and_then(|rs| {
                rs.iter()
                    .find(|r| enabled(r) && rid(r) != target_id)
                    .map(label)
            });
            if let (Some(target), Some(other)) = (target, other_active) {
                if !enabled(&target) {
                    return self
                        .confirm_server_toggle(account, target, true, Some(other), ui)
                        .is_ok();
                }
            }
            return false;
        }
        let Some(mut preview) = self
            .server
            .editor
            .clone()
            .filter(|e| e.account == account && matches!(e.kind.as_str(), "update" | "create"))
        else {
            return false;
        };
        let Some(a) = self.accounts.iter().find(|a| a.id == account).cloned() else {
            return false;
        };
        let _ = preview.collect(&self.fields, &a, "Check");
        let e = self.server.editor.as_mut().unwrap();
        if e.kind == "create" {
            let msg = tr(
                ui,
                "A rule with this name already exists. Choose another name.",
            );
            ui.set_rule_conflict(msg.into());
            ui.set_rule_conflict_active(false);
            ui.set_rule_conflict_mine("".into());
            ui.set_rule_conflict_server("".into());
            ui.set_rule_conflict_mine_lines(model(vec![]));
            ui.set_rule_conflict_server_lines(model(vec![]));
            ui.set_rule_error_index(0);
            ui.set_rule_error_rule_index(-1);
            ui.set_status("".into());
            return true;
        }
        let fresh = data["rules"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|r| rid(r) == rid(&e.before))
            .cloned()
            .unwrap_or(Value::Null);
        let mut changes = Vec::new();
        for key in [
            "displayName",
            "Name",
            "isEnabled",
            "Status",
            "enabled",
            "sequence",
            "Priority",
            "conditions",
            "exceptions",
            "actions",
            "criteria",
            "action",
            "script",
            "Sieve",
        ] {
            let old = &e.before[key];
            let new = &fresh[key];
            if old == new {
                continue;
            }
            if matches!(key, "criteria" | "action") {
                // A Gmail filter changes field by field.
                changes.extend(gmail_changes(old, new, ui));
            } else if matches!(key, "script" | "Sieve") {
                let a_src = old.as_str().unwrap_or_default();
                let b_src = new.as_str().unwrap_or_default();
                for (span, replacement) in differences(a_src, b_src) {
                    let left = a_src
                        .get(..span.start)
                        .and_then(|s| s.rfind('\n'))
                        .map_or(0, |i| i + 1);
                    let right = a_src
                        .get(span.end..)
                        .and_then(|s| s.find('\n'))
                        .map_or(a_src.len(), |i| i + span.end);
                    let (Some(old_line), Some(pref), Some(suff)) = (
                        a_src.get(left..right),
                        a_src.get(left..span.start),
                        a_src.get(span.end..right),
                    ) else {
                        continue;
                    };
                    changes.push(format!("- {old_line}\n+ {pref}{replacement}{suff}"));
                }
            } else {
                let name = match key {
                    "displayName" | "Name" => "Rule name",
                    "isEnabled" | "Status" | "enabled" => "Enabled",
                    "sequence" | "Priority" => "Position",
                    _ => &friendly(key),
                };
                changes.push(format!("{}  {} \u{2192} {}", tr(ui, name), old, new));
            }
        }
        // Outlook rules and Gmail filters have no script: compare their summaries.
        let readable = a.provider == "outlook" || preview.is_gmail();
        let draft_text = if readable {
            summary(&preview.draft, &a, &preview.caps, ui)
        } else {
            source(&preview.draft).to_owned()
        };
        let server_text = if fresh.is_null() {
            String::new()
        } else if readable {
            summary(&fresh, &a, &preview.caps, ui)
        } else {
            source(&fresh).to_owned()
        };
        let overlap = !fresh.is_null()
            && !locked(&fresh)
            && reapply(&e.before, &preview.draft, &fresh).is_err();
        let summary_change = crate::bidi::strip_bidi_controls(&changes.join("\n"));
        let bounded_change: String = summary_change.lines().take(2).collect::<Vec<_>>().join("\n");
        let banner_msg = if fresh.is_null() {
            tr(ui, "The rule was deleted on the server.")
        } else if locked(&fresh) {
            tr(
                ui,
                if fresh["hasError"] == true {
                    "Outlook reported a rule error. Edit in Outlook on the web."
                } else {
                    "This rule is read-only. Edit in Outlook on the web."
                },
            )
        } else if overlap {
            tr(
                ui,
                "The same part changed on the server. Review both versions before saving.",
            )
        } else {
            tr(
                ui,
                "This rule changed on the server. Review both versions before saving.",
            )
        };
        let footer_msg = if fresh.is_null() || locked(&fresh) || bounded_change.is_empty() {
            String::new()
        } else {
            format!("{}\n{}", tr(ui, "Server changes"), bounded_change)
        };
        e.conflict_draft_text = Some(draft_text.clone());
        if fresh.is_null() || locked(&fresh) {
            ui.set_form_actions(strings(&["Cancel"]));
            ui.set_rule_conflict_mine(draft_text.into());
            ui.set_rule_conflict_server("".into());
            ui.set_rule_conflict_mine_lines(model(vec![]));
            ui.set_rule_conflict_server_lines(model(vec![]));
            ui.set_rule_draft_open(true);
        } else {
            let (mine_lines, server_lines) = conflict_lines(&draft_text, &server_text);
            ui.set_form_actions(strings(&[
                "Cancel",
                "Load server version",
                "Reapply my changes",
            ]));
            ui.set_rule_conflict_mine(draft_text.into());
            ui.set_rule_conflict_server(server_text.into());
            ui.set_rule_conflict_mine_lines(model(mine_lines));
            ui.set_rule_conflict_server_lines(model(server_lines));
        }
        e.remote = Some(fresh);
        ui.set_rule_conflict(banner_msg.into());
        ui.set_rule_conflict_active(true);
        ui.set_rule_picker_open_index(-1);
        ui.set_status(footer_msg.into());
        ui.set_status_details("".into());
        ui.set_status_details_open(false);
        true
    }
    fn show_server_editor(&mut self, mut e: Editor, ui: &Desktop) -> Result<()> {
        let a = self
            .accounts
            .iter()
            .find(|a| a.id == e.account)
            .ok_or("Account missing")?;
        e.bindings.clear();
        let mut fields = vec![];
        let mut form_message = String::new();
        let mut details_text = String::new();
        let mut custom_height: Option<f32> = None;
        if e.kind == "delete" {
            let active_single = e.caps["singleActive"] == true && enabled(&e.before);
            let name = crate::bidi::isolate_auto(&label(&e.before));
            if active_single {
                self.dialog(
                    ui,
                    &tr(ui, "Delete active server rule?"),
                    fields,
                    None,
                    &["Cancel", "Turn off and delete"],
                );
                form_message = crate::i18n::tr_fmt(
                    "Deleting \"{}\" will turn off server filtering until you activate another script.",
                    &[&name],
                );
                custom_height = Some(confirm_dialog_height(&form_message, false));
            } else {
                self.dialog(
                    ui,
                    &tr(ui, "Delete server rule?"),
                    fields,
                    None,
                    &["Cancel", "Delete"],
                );
                form_message = crate::i18n::tr_fmt("Delete \"{}\" from this server?", &[&name]);
                custom_height = Some(confirm_dialog_height(&form_message, false));
            }
        } else if e.kind == "activate" {
            let name = crate::bidi::isolate_auto(&label(&e.before));
            let other = crate::bidi::isolate_auto(
                e.deactivate_name.as_deref().unwrap_or_default(),
            );
            self.dialog(
                ui,
                &tr(ui, "Activate server rule?"),
                fields,
                None,
                &["Cancel", "Activate"],
            );
            form_message = crate::i18n::tr_fmt(
                "Only one Sieve script can be active on this server. Activating \"{}\" will turn off \"{}\".",
                &[&name, &other],
            );
            custom_height = Some(confirm_dialog_height(&form_message, false));
        } else if e.kind == "deactivate" {
            let name = crate::bidi::isolate_auto(&label(&e.before));
            self.dialog(
                ui,
                &tr(ui, "Turn off all server rules?"),
                fields,
                None,
                &["Cancel", "Turn off"],
            );
            form_message = crate::i18n::tr_fmt(
                "Turning off \"{}\" leaves no active Sieve script on this server. No server rules will run until you activate one.",
                &[&name],
            );
            custom_height = Some(confirm_dialog_height(&form_message, false));
        } else if e.kind == "re-enable" {
            let state = e.reenable.clone().unwrap_or_else(|| ReenableState::OffCanRestore {
                rule: e.before.clone(),
                details: String::new(),
            });
            let (title, actions): (String, &[&str]) = match &state {
                ReenableState::OffCanRestore { rule, details } => {
                    let name = crate::bidi::isolate_auto(&label(rule));
                    form_message = crate::i18n::tr_fmt(
                        "\"{}\" was turned off, but deleting it failed. No server rules are currently running. Turn \"{}\" back on?",
                        &[&name, &name],
                    );
                    details_text = details.clone();
                    (tr(ui, "Filtering is now off"), &["Cancel", "Turn back on"])
                }
                ReenableState::OffOriginalGone { id, details } => {
                    let name = crate::bidi::isolate_auto(id);
                    form_message = crate::i18n::tr_fmt(
                        "\"{}\" was turned off and is no longer on the server, though deleting it returned an error. No server rules are currently running.",
                        &[&name],
                    );
                    details_text = details.clone();
                    (tr(ui, "Filtering is now off"), &["Cancel"])
                }
                ReenableState::ReplacedByOther {
                    id,
                    other,
                    orig_present,
                    details,
                } => {
                    let name = crate::bidi::isolate_auto(id);
                    let other_iso = crate::bidi::isolate_auto(other);
                    form_message = if *orig_present {
                        crate::i18n::tr_fmt(
                            "\"{}\" was turned off, but deleting it failed. \"{}\" is now active on this server.",
                            &[&name, &other_iso],
                        )
                    } else {
                        crate::i18n::tr_fmt(
                            "Deleting \"{}\" returned an error, and it is no longer on the server. \"{}\" is now active on this server.",
                            &[&name, &other_iso],
                        )
                    };
                    details_text = details.clone();
                    (tr(ui, "Delete failed"), &["Cancel"])
                }
                ReenableState::StillActive { id, details } => {
                    let name = crate::bidi::isolate_auto(id);
                    form_message = crate::i18n::tr_fmt(
                        "Deleting \"{}\" failed. \"{}\" is still active on this server.",
                        &[&name, &name],
                    );
                    details_text = details.clone();
                    (tr(ui, "Delete failed"), &["Cancel"])
                }
                ReenableState::ReloadFailed { id, details } => {
                    let name = crate::bidi::isolate_auto(id);
                    form_message = crate::i18n::tr_fmt(
                        "Filtering may be off. \"{}\" was turned off, but deleting it failed and the server state couldn't be confirmed. Reconnect or refresh Server rules to check and recover.",
                        &[&name],
                    );
                    details_text = details.clone();
                    (tr(ui, "Filtering may be off"), &["Cancel", "Refresh"])
                }
                ReenableState::Unconfirmed {
                    id,
                    activating,
                    details,
                } => {
                    details_text = details.clone();
                    if *activating {
                        form_message = if id.is_empty() {
                            tr(
                                ui,
                                "Filtering state unconfirmed. The server state couldn't be confirmed. Reconnect or refresh Server rules to check.",
                            )
                        } else {
                            crate::i18n::tr_fmt(
                                "Filtering state unconfirmed. \"{}\" may now be active, but the server state couldn't be confirmed. Reconnect or refresh Server rules to check.",
                                &[&crate::bidi::isolate_auto(id)],
                            )
                        };
                        (tr(ui, "Filtering state unconfirmed"), &["Cancel", "Refresh"])
                    } else {
                        form_message = if id.is_empty() {
                            tr(
                                ui,
                                "Filtering may be off. The server state couldn't be confirmed. Reconnect or refresh Server rules to recover.",
                            )
                        } else {
                            crate::i18n::tr_fmt(
                                "Filtering may be off. \"{}\" may have been turned off and the server state couldn't be confirmed. Reconnect or refresh Server rules to recover.",
                                &[&crate::bidi::isolate_auto(id)],
                            )
                        };
                        (tr(ui, "Filtering may be off"), &["Cancel", "Refresh"])
                    }
                }
            };
            self.dialog(ui, &title, fields, None, actions);
            custom_height = Some(confirm_dialog_height(&form_message, !details_text.is_empty()));
        } else if e.is_gmail() {
            e.gmail(&mut fields, ui);
            let buttons = e.editor_actions();
            self.dialog(
                ui,
                &tr(
                    ui,
                    if e.kind == "create" {
                        "New Gmail filter"
                    } else {
                        "Edit Gmail filter"
                    },
                ),
                fields,
                None,
                buttons,
            );
        } else {
            if e.kind == "create" || matches!(a.provider.as_str(), "outlook" | "proton-native") {
                e.push(
                    &mut fields,
                    field(&tr(ui, "Rule name"), label(&e.draft)),
                    Binding::Name,
                )
            }
            if a.provider == "outlook" {
                e.graph(&mut fields, a, ui)
            } else {
                e.sieve(&mut fields, a, ui)?
            }
            let buttons = e.editor_actions();
            self.dialog(
                ui,
                &tr(
                    ui,
                    if e.kind == "create" {
                        "New server rule"
                    } else {
                        "Edit server rule"
                    },
                ),
                fields,
                None,
                buttons,
            );
            if let Some(note) = e.inactive_notice.clone() {
                form_message = note;
            }
        }
        if let Some(h) = custom_height {
            ui.set_form_height(h);
        }
        ui.set_form_message(form_message.into());
        ui.set_rule_conflict("".into());
        ui.set_rule_conflict_active(false);
        ui.set_rule_conflict_mine("".into());
        ui.set_rule_conflict_server("".into());
        ui.set_rule_conflict_mine_lines(model(vec![]));
        ui.set_rule_conflict_server_lines(model(vec![]));
        ui.set_rule_draft_open(true);
        ui.set_rule_error("".into());
        ui.set_rule_error_index(-1);
        ui.set_rule_error_rule_index(-1);
        ui.set_rule_error_focus(0);
        ui.set_rule_error_focus_pending(false);
        ui.set_rule_preview_open(false);
        ui.set_rule_preview_summary("".into());
        ui.set_rule_preview_note("".into());
        ui.set_rule_preview_empty("".into());
        ui.set_rule_preview_items(model(vec![]));
        ui.set_status_details(details_text.into());
        ui.set_status_details_open(false);
        ui.set_rule_reconcile_kind("".into());
        ui.set_rule_reconcile_text("".into());
        ui.set_rule_reconcile_hint("".into());
        ui.set_form_focus_target("".into());
        ui.set_form_focus_tick(0);
        self.server.last_live_checked = None;
        self.server.in_flight_live_check = None;
        self.server.pending_live_check = false;
        self.server.editor = Some(e);
        Ok(())
    }
    pub(in crate::workspace) fn submit_server(
        &mut self,
        action: &str,
        ui: &Desktop,
    ) -> Result<Option<Value>> {
        if ui.get_busy() {
            return Ok(None);
        }
        let mut e = self.server.editor.clone().ok_or("Editor closed")?;
        let a = self
            .accounts
            .iter()
            .find(|a| a.id == e.account)
            .ok_or("Account missing")?
            .clone();
        if e.kind == "activate" {
            if action != "Activate" {
                return Ok(None);
            }
            let expected = e.deactivate_name.clone().unwrap_or_default();
            let token = self.next_server_token();
            self.server.pending_activate =
                Some((e.account.clone(), rid(&e.before).to_owned(), token));
            return Ok(Some(self.track_server_job(
                &e.account,
                json!({"kind":"toggle","enabled":true,"before":e.before,"expectedActive":expected}),
                Some(token),
            )));
        }
        if e.kind == "re-enable" {
            if action == "Refresh" {
                return Ok(Some(job(&e.account, json!({"kind":"list"}))));
            }
            if action != "Turn back on" {
                return Ok(None);
            }
            let token = self.next_server_token();
            self.server.pending_activate =
                Some((e.account.clone(), rid(&e.before).to_owned(), token));
            return Ok(Some(self.track_server_job(
                &e.account,
                json!({"kind":"toggle","enabled":true,"before":e.before,"expectedActive":""}),
                Some(token),
            )));
        }
        if e.kind == "deactivate" {
            if action != "Turn off" {
                return Ok(None);
            }
            return Ok(Some(self.track_server_job(
                &e.account,
                json!({"kind":"toggle","enabled":false,"before":e.before}),
                None,
            )));
        }
        if e.kind == "delete" {
            let kind = match action {
                "Delete" => "delete",
                "Turn off and delete" => "deactivate-and-delete",
                _ => return Ok(None),
            };
            return Ok(Some(self.track_server_job(
                &e.account,
                json!({"kind":kind,"before":e.before,"patch":e.draft}),
                None,
            )));
        }
        if e.pending_create_reconcile.is_some() {
            if e.pending_create_needs_consent {
                if action == "Reconnect" && a.provider == "outlook" {
                    self.setup_email = a.email.clone();
                    return Ok(Some(json!({
                        "op": "account",
                        "body": {
                            "provider": "outlook",
                            "loginHint": a.email,
                            "expectedAccount": a.id
                        }
                    })));
                }
                if action == "Reconnect" && gmail_oauth(&a) {
                    self.setup_email = a.email.clone();
                    return Ok(Some(json!({
                        "op": "account",
                        "body": {
                            "provider": "imap",
                            "google": true,
                            "loginHint": a.email,
                            "expectedAccount": a.id,
                            "expectedEmail": a.email,
                            "gmailFiltersConsent": true
                        }
                    })));
                }
                return Ok(None);
            }
            if action == "Refresh" {
                let token = self.next_server_token();
                if let Some(ed) = self.server.editor.as_mut() {
                    ed.reconcile_floor = Some(token);
                    ed.reconcile_token = Some(token);
                }
                let text = self.set_reconcile_progress_banner(e.pending_create_confirmed, ui);
                ui.set_status(text.into());
                ui.set_status_details("".into());
                ui.set_status_details_open(false);
                self.focus_form_target("Refresh", ui);
                let mut req = job(&e.account, json!({"kind": "list"}));
                req["backgroundRefresh"] = json!(true);
                req["reconcileToken"] = json!(token);
                req["reconcileGen"] = json!(e.editor_gen);
                return Ok(Some(req));
            }
            return Ok(None);
        }
        // Handle conflict actions BEFORE validating/collecting the draft so an
        // invalid draft never blocks "Load server version", and block structural
        // edits while conflict resolution is active.
        if let Some(fresh) = e.remote.clone() {
            if action == "Load server version" {
                if fresh.is_null() || locked(&fresh) {
                    return Err(tr(ui, "Changed elsewhere, reloaded").into());
                }
                let mut preview = e.clone();
                let draft_copy = if preview.collect(&self.fields, &a, "Check").is_ok() {
                    if a.provider == "outlook" || e.is_gmail() {
                        summary(&preview.draft, &a, &e.caps, ui)
                    } else {
                        source(&preview.draft).to_owned()
                    }
                } else if let Some(saved) = e.conflict_draft_text.clone() {
                    saved
                } else if a.provider == "outlook" || e.is_gmail() {
                    summary(&e.draft, &a, &e.caps, ui)
                } else {
                    source(&e.draft).to_owned()
                };
                e.remote = None;
                e.conflict_draft_text = None;
                e.last_checked = None;
                e.before = fresh.clone();
                e.draft = fresh;
                self.show_server_editor(e, ui)?;
                let note = tr(
                    ui,
                    "Loaded server version. Your previous draft is shown below to copy.",
                );
                ui.set_rule_conflict(note.into());
                ui.set_rule_conflict_active(false);
                ui.set_rule_conflict_mine(draft_copy.into());
                ui.set_rule_conflict_server("".into());
                ui.set_rule_conflict_mine_lines(model(vec![]));
                ui.set_rule_conflict_server_lines(model(vec![]));
                ui.set_rule_draft_open(true);
                ui.set_status("".into());
                return Ok(None);
            }
            if action != "Reapply my changes" {
                return Err(tr(ui, "Resolve the conflict before editing this rule.").into());
            }
            if fresh.is_null() || locked(&fresh) {
                return Err(tr(ui, "Changed elsewhere, reloaded").into());
            }
            e.collect(&self.fields, &a, action)?;
            match reapply(&e.before, &e.draft, &fresh) {
                Ok(merged) => {
                    e.remote = None;
                    e.conflict_draft_text = None;
                    e.last_checked = None;
                    e.draft = merged;
                    e.before = fresh;
                    self.show_server_editor(e, ui)?;
                    return Ok(None);
                }
                Err(err) => {
                    let draft_copy = if a.provider == "outlook" || e.is_gmail() {
                        summary(&e.draft, &a, &e.caps, ui)
                    } else {
                        source(&e.draft).to_owned()
                    };
                    let server_copy = if a.provider == "outlook" || e.is_gmail() {
                        summary(&fresh, &a, &e.caps, ui)
                    } else {
                        source(&fresh).to_owned()
                    };
                    let (mine_lines, server_lines) = conflict_lines(&draft_copy, &server_copy);
                    ui.set_form_actions(strings(&[
                        "Cancel",
                        "Load server version",
                        "Reapply my changes",
                    ]));
                    ui.set_rule_conflict_active(true);
                    ui.set_rule_conflict_mine(draft_copy.into());
                    ui.set_rule_conflict_server(server_copy.into());
                    ui.set_rule_conflict_mine_lines(model(mine_lines));
                    ui.set_rule_conflict_server_lines(model(server_lines));
                    return Err(tr(ui, &err.to_string()).into());
                }
            }
        }
        let snapshot = match e.collect_with_snapshot(&self.fields, &a, action) {
            Ok(s) => s,
            Err(err) => {
                if let Some(fi) = e.last_error_field {
                    let rule_idx = (0..=fi)
                        .rev()
                        .find(|&k| self.fields.get(k).is_some_and(|f| f.heading))
                        .unwrap_or(fi);
                    let msg = tr(ui, &err.to_string());
                    ui.set_rule_error_index(fi as i32);
                    ui.set_rule_error_rule_index(rule_idx as i32);
                    ui.set_rule_error(msg.clone().into());
                    ui.set_rule_error_reveal(ui.get_rule_error_reveal() + 1);
                    ui.set_rule_error_focus_pending(true);
                    ui.set_rule_error_focus(ui.get_rule_error_focus() + 1);
                    return Err(msg.into());
                }
                return Err(err);
            }
        };
        if action == "Add"
            || action.starts_with("Remove ")
            || action.starts_with("Up ")
            || action.starts_with("Down ")
        {
            self.server.revision += 1;
            e.last_checked = None;
            self.show_server_editor(e, ui)?;
            return Ok(None);
        }
        if action == "Test rule" {
            return Ok(Some(json!({
                "op": "rule-preview",
                "account": e.account,
                "revision": self.server.revision,
                "body": e.draft
            })));
        }
        if action == "Check" && e.can_check() {
            if let Some(ed) = self.server.editor.as_mut() {
                ed.last_checked = snapshot;
            }
            return Ok(Some(job(
                &e.account,
                json!({"kind":"check","patch":e.draft}),
            )));
        }
        if action != "Save" {
            return Ok(None);
        }
        if e.is_gmail() {
            let (missing, key) = if !gmail_criteria_set(&e.draft) {
                (Some("Enter at least one condition"), "from")
            } else if !gmail_action_set(&e.draft) {
                (Some("Choose an action"), "archive")
            } else {
                (None, "")
            };
            if let Some(missing) = missing {
                let msg = tr(ui, missing);
                if let Some(fi) = e
                    .bindings
                    .iter()
                    .position(|b| matches!(b, Binding::Gmail(k) if *k == key))
                {
                    ui.set_rule_error_index(fi as i32);
                    ui.set_rule_error_rule_index(-1);
                    ui.set_rule_error(msg.clone().into());
                    ui.set_rule_error_reveal(ui.get_rule_error_reveal() + 1);
                    ui.set_rule_error_focus_pending(true);
                    ui.set_rule_error_focus(ui.get_rule_error_focus() + 1);
                }
                return Err(msg.into());
            }
        } else if label(&e.draft).trim().is_empty() {
            let msg = tr(ui, "Enter a rule name");
            if let Some(fi) = e
                .bindings
                .iter()
                .position(|b| matches!(b, Binding::Name))
            {
                ui.set_rule_error_index(fi as i32);
                ui.set_rule_error_rule_index(-1);
                ui.set_rule_error(msg.clone().into());
                ui.set_rule_error_reveal(ui.get_rule_error_reveal() + 1);
                ui.set_rule_error_focus_pending(true);
                ui.set_rule_error_focus(ui.get_rule_error_focus() + 1);
            }
            return Err(msg.into());
        }
        if a.provider == "outlook" {
            if !e.draft["actions"].as_object().is_some_and(|o| {
                o.values().any(|v| {
                    !v.is_null() && v != false && !v.as_array().is_some_and(Vec::is_empty)
                })
            }) {
                return Err(tr(ui, "Choose an action").into());
            }
            // Validate normalized values for every active (non-removed) field in the form,
            // distinguishing explicitly removed conditions from empty/whitespace/semicolon ones.
            for (fi, binding) in e.bindings.iter().enumerate() {
                let Binding::Graph(group, k) = binding else {
                    continue;
                };
                let v = &e.draft[group][k];
                let empty = v.is_null()
                    || v.as_str().is_some_and(|s| s.trim().is_empty())
                    || v.as_array().is_some_and(|xs| {
                        xs.is_empty()
                            || xs
                                .iter()
                                .all(|x| x.as_str().is_some_and(|s| s.trim().is_empty()))
                    })
                    || v.as_object().is_some_and(|o| o.is_empty());
                if empty {
                    let msg = format!("{} · {}", tr(ui, "Enter a value"), tr(ui, &friendly(k)));
                    ui.set_rule_error_index(fi as i32);
                    ui.set_rule_error_rule_index(-1);
                    ui.set_rule_error(msg.clone().into());
                    ui.set_rule_error_reveal(ui.get_rule_error_reveal() + 1);
                    ui.set_rule_error_focus_pending(true);
                    ui.set_rule_error_focus(ui.get_rule_error_focus() + 1);
                    return Err(msg.into());
                }
            }
        } else if let Ok(ast) = Script::parse(source(&e.draft)) {
            let before_src = if e.kind == "create" {
                ""
            } else {
                source(&e.before)
            };
            if let Some((span, key)) = empty_sieve_match_value(&ast, before_src) {
                let msg = format!("{} · {}", tr(ui, "Enter a value"), tr(ui, &friendly(key)));
                if let Some(fi) = snapshot.as_ref().and_then(|snap| {
                    snap.spans
                        .iter()
                        .enumerate()
                        .find(|(i, sp)| {
                            !self.fields.get(*i).is_some_and(|f| f.heading)
                                && sp.as_ref().is_some_and(|r| r == &span)
                        })
                        .map(|(i, _)| i)
                }) {
                    let rule_idx = (0..=fi)
                        .rev()
                        .find(|&k| self.fields.get(k).is_some_and(|f| f.heading))
                        .unwrap_or(fi);
                    ui.set_rule_error_index(fi as i32);
                    ui.set_rule_error_rule_index(rule_idx as i32);
                    ui.set_rule_error(msg.clone().into());
                    ui.set_rule_error_reveal(ui.get_rule_error_reveal() + 1);
                    ui.set_rule_error_focus_pending(true);
                    ui.set_rule_error_focus(ui.get_rule_error_focus() + 1);
                }
                return Err(msg.into());
            }
        }
        let fresh_known_ids: Option<Vec<String>> = if e.kind == "create" {
            self.server
                .cache
                .get(&e.account)
                .filter(|(at, _)| at.elapsed().as_secs() < 300)
                .and_then(|(_, d)| d["rules"].as_array())
                .map(|rs| rs.iter().map(|r| rid(r).to_owned()).collect())
        } else {
            None
        };
        if let Some(ed) = self.server.editor.as_mut() {
            ed.last_checked = snapshot;
            if ed.kind == "create" {
                ed.draft = e.draft.clone();
                if let Some(ids) = fresh_known_ids {
                    ed.known_ids.extend(ids);
                }
            }
        }
        let mut patch = e.draft;
        if e.kind == "update" {
            patch
                .as_object_mut()
                .ok_or("Invalid rule")?
                .retain(|k, v| *v != e.before[k] || matches!(k.as_str(), "script" | "Sieve"));
            for group in ["actions", "conditions", "exceptions"] {
                if let Some(o) = patch.get_mut(group).and_then(Value::as_object_mut) {
                    o.retain(|k, v| *v != e.before[group][k])
                }
            }
        }
        Ok(Some(self.track_server_job(
            &e.account,
            json!({"kind":e.kind,"before":e.before,"patch":patch}),
            None,
        )))
    }
}

#[cfg(test)]
mod r4_editor {
    use super::*;
    #[test]
    fn r4_reapply_both_append_keeps_server_rule() {
        let old = json!({"script":"keep;"});
        let mine = json!({"script":"keep;\r\nstop;"});
        let fresh = json!({"script":"keep;\r\ndiscard;"});
        let m = reapply(&old, &mine, &fresh).unwrap();
        let s = m["script"].as_str().unwrap();
        assert!(s.contains("discard") && s.contains("stop"), "merged: {s:?}");
    }
    #[test]
    fn round4_repro_reapply_multi_hunk_top_and_bottom() {
        let old = json!({"script":"if header :is \"Subject\" \"old\" {\r\n  keep;\r\n}"});
        let mine = json!({"script":"require \"fileinto\";\r\nif header :is \"Subject\" \"old\" {\r\n  keep;\r\n}\r\nfileinto \"Archive\";"});
        let fresh = json!({"script":"if header :is \"Subject\" \"remote\" {\r\n  keep;\r\n}"});
        let m = reapply(&old, &mine, &fresh).expect("non-overlapping top+bottom vs middle should merge");
        let s = m["script"].as_str().unwrap();
        assert!(s.contains("require \"fileinto\"") && s.contains("\"remote\"") && s.contains("fileinto \"Archive\""), "merged: {s:?}");
    }
    #[test]
    fn round4_repro_reapply_equal_span_conflict_and_identical_ok() {
        let old = json!({"script":"if header :is \"Subject\" \"old\" { keep; }"});
        let mine = json!({"script":"if header :is \"Subject\" \"mine\" { keep; }"});
        let theirs = json!({"script":"if header :is \"Subject\" \"theirs\" { keep; }"});
        assert!(reapply(&old, &mine, &theirs).is_err(), "equal differing span must conflict");
        let same = reapply(&old, &mine, &mine).unwrap();
        assert_eq!(same["script"], mine["script"]);
    }
    #[test]
    fn r5_reapply_same_token_old_a_old_b_conflicts() {
        let old = json!({"script": r#"if header :is "Subject" "old" { keep; }"#});
        let mine = json!({"script": r#"if header :is "Subject" "oldA" { keep; }"#});
        let fresh = json!({"script": r#"if header :is "Subject" "oldB" { keep; }"#});
        let res = reapply(&old, &mine, &fresh);
        assert!(res.is_err(), "oldA/oldB inside one string must conflict, got: {res:?}");

        let n_old = json!({"script": "if size :over 10 { keep; }"});
        let n_mine = json!({"script": "if size :over 100 { keep; }"});
        let n_fresh = json!({"script": "if size :over 105 { keep; }"});
        let n_res = reapply(&n_old, &n_mine, &n_fresh);
        assert!(n_res.is_err(), "same numeric token edited by both sides must conflict, got: {n_res:?}");
    }
    #[test]
    fn r6_multiline_shrink_merge_never_panics_or_copies_stray_bytes() {
        // 1. Exact prompt repro: two shrinking edits in one multiline text: token + server append.
        let base = "require \"vacation\";\nvacation text:\nHello there\nThanks,\nI am away until Monday the 5th\n.\n;\n";
        let mine = "require \"vacation\";\nvacation text:\nHi there\nThanks,\n\n.\n;\n";
        let server = format!("{base}keep;\n");
        let merged = reapply(&json!({"script": base}), &json!({"script": mine}), &json!({"script": server}))
            .expect("disjoint multiline shrink + server append must merge");
        let out = merged["script"].as_str().unwrap();
        assert_eq!(out, format!("{mine}keep;\n"), "exact merged script mismatch");

        // 2. Mirrored case: shrinking edits are on the server side, local appends keep.
        let mirrored = reapply(
            &json!({"script": base}),
            &json!({"script": format!("{base}keep;\n")}),
            &json!({"script": mine}),
        )
        .expect("mirrored server multiline shrink + local append must merge");
        assert_eq!(mirrored["script"].as_str().unwrap(), format!("{mine}keep;\n"));

        // 3. Trailing text longer than the shrink must not copy stray bytes or add extra blank lines.
        let tail = "if header :is \"Subject\" \"billing-notice-alpha-beta-gamma\" { keep; }\n";
        let base_long = format!("{base}{tail}");
        let mine_long = format!("{mine}{tail}");
        let server_long = format!("{base_long}stop;\n");
        let merged_long = reapply(
            &json!({"script": base_long}),
            &json!({"script": mine_long}),
            &json!({"script": server_long}),
        )
        .expect("multiline shrink with long trailing text must merge");
        assert_eq!(
            merged_long["script"].as_str().unwrap(),
            format!("{mine_long}stop;\n"),
            "stray bytes or extra blank line copied from trailing text"
        );

        // 4. Property-style fuzz over random multiline text: and quoted-string edits: never panics.
        let mut seed: u64 = 0x5eed_cafe_1234_5678;
        let mut next_u64 = || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let words = ["", "a", "Hi", "Hello world", "Longer line with spaces and 12345", "x\ny"];
        for _ in 0..200 {
            let l1 = words[(next_u64() as usize) % words.len()];
            let l2 = words[(next_u64() as usize) % words.len()];
            let l3 = words[(next_u64() as usize) % words.len()];
            let b = format!(
                "require \"vacation\";\nvacation text:\n{l1}\n{l2}\n{l3}\n.\n;\nif header :is \"Subject\" \"sub\n{l1}\" {{ keep; }}\n"
            );
            let mutate_one = |next_u64: &mut dyn FnMut() -> u64| {
                let a1 = words[(next_u64() as usize) % words.len()];
                let a2 = words[(next_u64() as usize) % words.len()];
                let a3 = words[(next_u64() as usize) % words.len()];
                let extra = if (next_u64() & 1) == 0 { "stop;\n" } else { "" };
                format!(
                    "require \"vacation\";\nvacation text:\n{a1}\n{a2}\n{a3}\n.\n;\nif header :is \"Subject\" \"sub\n{a1}\" {{ keep; }}\n{extra}"
                )
            };
            let m = mutate_one(&mut next_u64);
            let s = mutate_one(&mut next_u64);
            let _ = reapply(&json!({"script": b}), &json!({"script": m}), &json!({"script": s}));
        }
    }
    #[test]
    fn r7_script_without_final_newline_merges_without_false_conflict() {
        // 1. Two-line script with NO final newline: local edits line 2, server edits line 1 + appends rule.
        let base = "if header :is \"Subject\" \"a\" { keep; }\nif header :is \"Subject\" \"b\" { keep; }";
        let mine = "if header :is \"Subject\" \"a\" { keep; }\nif header :is \"Subject\" \"mine\" { keep; }";
        let server = "if header :is \"Subject\" \"remote\" { keep; }\nif header :is \"Subject\" \"b\" { keep; }\nstop;";
        let merged = reapply(
            &json!({"script": base}),
            &json!({"script": mine}),
            &json!({"script": server}),
        )
        .expect("script without final newline must not cause a false conflict");
        let out = merged["script"].as_str().unwrap();
        assert!(
            out.contains("\"remote\"") && out.contains("\"mine\"") && out.contains("stop;"),
            "unexpected merged script: {out:?}"
        );
        Script::parse(out).expect("merged script must parse");

        // 2. Single-line script with NO final newline: local edits Subject and appends a rule, server edits action.
        let base1 = r#"if header :is "Subject" "a" { keep; }"#;
        let mine1 = "if header :is \"Subject\" \"b\" { keep; }\nstop;";
        let server1 = r#"if header :is "Subject" "a" { discard; }"#;
        let merged1 = reapply(
            &json!({"script": base1}),
            &json!({"script": mine1}),
            &json!({"script": server1}),
        )
        .expect("single-line script without trailing newline must separate appended separator");
        let out1 = merged1["script"].as_str().unwrap();
        assert!(
            out1.contains("\"b\"") && out1.contains("discard;") && out1.contains("stop;"),
            "unexpected single-line merged script: {out1:?}"
        );
        Script::parse(out1).expect("single-line merged script must parse");
    }
    #[test]
    fn r8_append_rule_before_first_stop_and_reapply_keeps_local_reachable() {
        // 1. Two unconditional top-level stops: append_rule must insert before the FIRST stop.
        let existing = "if header :is \"Subject\" \"a\" { keep; }\nstop;\nstop;\n";
        let added = r#"if header :is "Subject" "new" { keep; }"#;
        let out = sieve::append_rule(existing, added, "fileinto").unwrap();
        let ast = Script::parse(&out).unwrap();
        let first_stop = ast.roots.iter().position(|&i| ast.nodes[i].key == "stop").unwrap();
        let new_pos = ast
            .roots
            .iter()
            .position(|&i| out[ast.nodes[i].span.clone()].contains("\"new\""))
            .unwrap();
        assert!(
            new_pos < first_stop,
            "new rule must be inserted before the FIRST top-level stop: {out:?}"
        );

        // 2. Concurrent reapply at same boundary: server appended `stop;`, local appended a rule.
        // Server's `stop;` must stay AFTER the local rule so the local rule remains reachable.
        let base = "keep;\n";
        let mine = "keep;\nif header :is \"Subject\" \"vip\" { keep; }\n";
        let server = "keep;\nstop;\n";
        let merged = reapply(
            &json!({"script": base}),
            &json!({"script": mine}),
            &json!({"script": server}),
        )
        .expect("same-boundary local rule + server stop must merge with stop after local rule");
        let m_src = merged["script"].as_str().unwrap();
        let m_ast = Script::parse(m_src).unwrap();
        let m_stop = m_ast.roots.iter().position(|&i| m_ast.nodes[i].key == "stop").unwrap();
        let m_vip = m_ast
            .roots
            .iter()
            .position(|&i| m_src[m_ast.nodes[i].span.clone()].contains("\"vip\""))
            .unwrap();
        assert!(
            m_vip < m_stop,
            "local rule must precede server stop in merged script: {m_src:?}"
        );

        // 3. Server inserted top-level `stop;` ahead of local rule in a different hunk -> must conflict.
        let base2 = "if header :is \"Subject\" \"a\" { keep; }\n";
        let mine2 = "if header :is \"Subject\" \"a\" { keep; }\nif header :is \"Subject\" \"b\" { keep; }\n";
        let server2 = "stop;\nif header :is \"Subject\" \"a\" { keep; }\n";
        assert!(
            reapply(
                &json!({"script": base2}),
                &json!({"script": mine2}),
                &json!({"script": server2}),
            )
            .is_err(),
            "post-merge reachability check must conflict when server stop precedes local rule"
        );
    }
    #[test]
    fn r8_append_rule_preserves_stop_indentation_ignores_comments_text_and_handles_crlf() {
        let added = r#"if header :is "Subject" "new" { keep; }"#;
        // 1. Indented stop with spaces and tabs keeps its indentation.
        let spaced = "keep;\n    stop;\n";
        let out_spaced = sieve::append_rule(spaced, added, "").unwrap();
        assert_eq!(
            out_spaced,
            format!("keep;\n{added}\n    stop;\n"),
            "4-space indentation on stop; must be preserved"
        );
        let tabbed = "\tstop;\n";
        let out_tabbed = sieve::append_rule(tabbed, added, "").unwrap();
        assert_eq!(
            out_tabbed,
            format!("{added}\n\tstop;\n"),
            "tab indentation on stop; must be preserved"
        );
        // 2. stop; inside # comment, /* */ comment, and text: string is ignored.
        let comments_and_text = concat!(
            "require \"vacation\";\n",
            "# stop;\n",
            "/* stop; */\n",
            "vacation text:\n",
            "stop;\n",
            ".\n",
            ";\n",
        );
        let out_ct = sieve::append_rule(comments_and_text, added, "vacation").unwrap();
        assert!(
            out_ct.ends_with(&format!("{added}\n")),
            "stop; inside comments or text: must not trigger early insertion: {out_ct:?}"
        );
        Script::parse(&out_ct).expect("appended comment/text script must parse");

        // 3. CRLF script preserves CRLF and indentation.
        let crlf = "keep;\r\n  stop;\r\n";
        let out_crlf = sieve::append_rule(crlf, added, "").unwrap();
        assert_eq!(
            out_crlf,
            format!("keep;\r\n{added}\r\n  stop;\r\n"),
            "CRLF script must preserve CRLF line endings and indentation"
        );
    }
}
