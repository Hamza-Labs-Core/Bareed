use base64::Engine;
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use std::collections::HashSet;
use unicode_casefold::UnicodeCaseFold;

/// Maximum automatic sends one rule may make in a rolling hour before pausing.
pub const RULE_HOURLY_LIMIT: usize = 20;
/// Maximum automatic sends all rules on an account may make in a rolling hour.
pub const GLOBAL_HOURLY_LIMIT: usize = 60;
/// Rolling window (in seconds) for per-rule and per-account rate limits.
pub const RATE_WINDOW_SECS: i64 = 3600;
/// Minimum cooldown (in seconds) between automatic template replies from the
/// same rule to the same sender across distinct conversations (~4 days).
pub const REPLY_SENDER_COOLDOWN_SECS: i64 = 4 * 24 * 3600;
/// Retention window (in seconds) for per-message `rule-sent` / `rule-replied`
/// deduplication keys (90 days).
pub const RULE_SENT_RETENTION_SECS: i64 = 90 * 24 * 3600;
/// Schema version marker stamped onto message records after loop/list/bounce
/// headers have been extracted (`rules::apply_loop_headers`). `check_send_safety`
/// fails closed whenever this marker is absent.
pub const LOOP_HEADERS_VERSION: u64 = 1;
/// Fields populated by [`apply_loop_headers`] that must be persisted when
/// caching on-demand policy headers or Proton message bodies.
pub const LOOP_HEADER_FIELDS: [&str; 13] = [
    "autoSubmitted",
    "precedence",
    "listId",
    "listIdValue",
    "listUnsubscribeValues",
    "listUnsubscribePost",
    "bareedAuto",
    "autoResponseSuppress",
    "resentFrom",
    "returnPath",
    "xLoop",
    "isReport",
    "loopHeaders",
];
/// Marker header placed on mail automatically sent by Bareed rules so it is
/// never forwarded, redirected, or replied to in a loop.
pub const BAREED_AUTO_HEADER: &str = "X-Bareed-Auto";

/// One enabled rule that matched a message, with its eligible actions (send
/// actions are omitted when the rule is paused).
#[derive(Clone, Debug)]
pub struct MatchedRule<'a> {
    pub rule: &'a Value,
    pub actions: Vec<Value>,
}

/// How Bareed carries out a `redirect` rule action for an account's provider.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RedirectMode {
    /// Prepends RFC 5322 `Resent-*` headers above the original raw wire message
    /// and submits it through SMTP, leaving original headers and DKIM/ARC
    /// intact. Note: DMARC only passes when the original message carries an
    /// intact DKIM signature (so only verbatim wire bytes are eligible).
    Resent,
    /// Provider rejects foreign `From:` or `Resent-*` headers (Microsoft Graph,
    /// Gmail without `sendAs`, Proton Bridge, native Proton) or raw wire bytes
    /// are unavailable; attaches the original message as `Original message.eml`
    /// (`message/rfc822`) instead.
    ForwardAsAttachment,
}

/// Why an automatic send action (`forward`, `redirect`, or `reply`) was refused
/// by safety or loop protection.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SkipReason {
    Junk,
    BlockedSender,
    Suspicious,
    AutoSentByBareed,
    AutoSubmitted,
    MailingListOrBulk,
    SystemOrEmptySender,
    SenderIsTarget,
    SelfRecipient,
    BeforeRuleActive,
    MissingLoopHeaders,
}

/// Outcome of checking rolling hourly send limits before an automatic send.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RateDecision {
    Allow,
    RuleLimitReached,
    GlobalLimitReached,
}

fn glob(pattern: &str, value: &str) -> bool {
    let p: Vec<_> = pattern.chars().collect();
    let v: Vec<_> = value.chars().collect();
    let (mut i, mut j, mut star, mut retry) = (0, 0, None, 0);
    while j < v.len() {
        if i < p.len() && p[i] == '*' {
            star = Some(i);
            i += 1;
            retry = j;
        } else if i < p.len() && (p[i] == '?' || p[i] == v[j]) {
            i += 1;
            j += 1;
        } else if let Some(s) = star {
            retry += 1;
            j = retry;
            i = s + 1;
        } else {
            return false;
        }
    }
    p[i..].iter().all(|c| *c == '*')
}

/// Validates a regular expression for local rules (case-insensitive, bounded
/// compiled size so untrusted patterns cannot exhaust memory).
pub fn validate_regex(pattern: &str) -> crate::Result<regex::Regex> {
    let trimmed = pattern.trim();
    if trimmed.is_empty() {
        return Err(crate::i18n::tr("Enter a regular expression pattern.").into());
    }
    regex::RegexBuilder::new(trimmed)
        .case_insensitive(true)
        .size_limit(1 << 20)
        .dfa_size_limit(1 << 20)
        .build()
        .map_err(|_| crate::i18n::tr("That regular expression isn't valid.").into())
}

/// Formats a folder's full hierarchy path (e.g. `Inbox › Projects › 2026`, or
/// RTL `2026 ‹ Projects ‹ البريد الوارد`), localizing known system root folders.
pub fn format_folder_path(id: &str, name: &str, role: &str) -> String {
    let raw = if name.trim().is_empty() { id } else { name };
    let parts: Vec<&str> = if raw.contains('/') {
        raw.split('/').filter(|s| !s.is_empty()).collect()
    } else if raw.contains('.') && raw.to_ascii_lowercase().starts_with("inbox.") {
        raw.split('.').filter(|s| !s.is_empty()).collect()
    } else {
        vec![raw]
    };
    if parts.len() <= 1 {
        return crate::i18n::format_folder_name(id, name, role);
    }
    let formatted: Vec<String> = parts
        .iter()
        .enumerate()
        .map(|(i, seg)| {
            if i == 0 {
                let seg_role = match seg.to_ascii_lowercase().as_str() {
                    "inbox" => "inbox",
                    "trash" | "deleted items" => "trash",
                    "archive" => "archive",
                    "sent" | "sent items" => "sent",
                    "drafts" => "drafts",
                    "junk" | "junk email" | "spam" => "junk",
                    _ => "",
                };
                if !seg_role.is_empty() {
                    crate::i18n::format_folder_name(seg, seg, seg_role)
                } else {
                    crate::bidi::strip_bidi_controls(seg)
                }
            } else {
                crate::bidi::strip_bidi_controls(seg)
            }
        })
        .collect();
    let sep = if crate::i18n::is_rtl() { " ‹ " } else { " › " };
    formatted.join(sep)
}

/// The entry of folder `id` in an account's folder list.
fn folder_row<'a>(config: &'a Value, id: &str) -> Option<&'a Value> {
    config["folders"].as_array()?.iter().find(|f| f["id"] == id)
}

/// The folder that holds `folder`, from the tree the provider reported
/// (`parentFolderId`, empty for a top-level folder).
///
/// A list saved before Bareed kept the tree has no such field until the next
/// sync. Only then is the nearest listed folder whose path leads to this one
/// used, with the separator that provider writes.
fn parent_folder<'a>(config: &'a Value, folder: &'a Value) -> Option<&'a Value> {
    if let Some(parent) = folder.get("parentFolderId") {
        return folder_row(config, parent.as_str().filter(|p| !p.is_empty())?);
    }
    let path = |f: &'a Value| {
        f["name"].as_str().filter(|n| !n.is_empty()).or_else(|| f["id"].as_str()).unwrap_or("")
    };
    let name = path(folder);
    let separators: &[&str] = match config["provider"].as_str() {
        Some("outlook") => &[" / "],
        Some("imap" | "proton") if name.get(..6).is_some_and(|h| h.eq_ignore_ascii_case("inbox.")) => &["."],
        Some("imap" | "proton" | "proton-native") => &["/"],
        _ => &[" / ", "/"],
    };
    let leads_here = |base: &str| {
        name.get(..base.len()).is_some_and(|head| {
            head == base || (base.eq_ignore_ascii_case("inbox") && head.eq_ignore_ascii_case(base))
        }) && separators.iter().any(|sep| name[base.len()..].starts_with(sep))
    };
    config["folders"]
        .as_array()?
        .iter()
        .filter(|f| !path(f).is_empty() && leads_here(path(f)))
        .max_by_key(|f| path(f).len())
}

/// True for a folder "every folder" and "include subfolders" never mean:
/// Trash, Junk, Drafts, Sent and Outbox. A server that marks none of them is
/// read by the usual names.
fn set_aside(folder: &Value) -> bool {
    let role = folder["role"].as_str().unwrap_or("").to_ascii_lowercase();
    if !role.is_empty() {
        return matches!(role.as_str(), "trash" | "junk" | "spam" | "draft" | "drafts" | "sent" | "outbox");
    }
    let name = folder["name"].as_str().filter(|n| !n.is_empty()).or_else(|| folder["id"].as_str()).unwrap_or("");
    let last = name.rsplit(['/', '.']).next().unwrap_or("").trim().to_lowercase();
    crate::junk::junk_name(&last, "")
        || matches!(
            last.as_str(),
            "trash" | "bin" | "deleted" | "deleted items" | "deleted messages" | "junk" | "junk email" | "junk e-mail"
                | "spam" | "bulk mail" | "drafts" | "draft" | "sent" | "sent items" | "sent mail" | "sent messages"
                | "outbox" | "المهملات" | "العناصر المحذوفة" | "البريد غير الهام" | "البريد العشوائي" | "المسودات"
                | "البريد المرسل" | "العناصر المرسلة" | "المرسل" | "علبة الصادر" | "البريد الصادر"
        )
}

/// Trash or Deleted Items, by its role, or by its usual name where the
/// server marks none.
fn is_trash(folder: &Value) -> bool {
    let role = folder["role"].as_str().unwrap_or("").to_ascii_lowercase();
    if !role.is_empty() {
        return role == "trash";
    }
    let name = folder["name"].as_str().filter(|n| !n.is_empty()).or_else(|| folder["id"].as_str()).unwrap_or("");
    let last = name.rsplit(['/', '.']).next().unwrap_or("").trim().to_lowercase();
    matches!(
        last.as_str(),
        "trash" | "bin" | "deleted" | "deleted items" | "deleted messages" | "المهملات" | "العناصر المحذوفة"
    )
}

/// Whether `folder` is inside Trash or Deleted Items. Outlook keeps a folder
/// the reader deletes there, with the same ID: its mail is deleted mail, and
/// no rule takes it out or puts more in.
pub fn in_deleted(config: &Value, folder: &str) -> bool {
    folder_line(config, folder).iter().skip(1).any(|f| is_trash(f))
}

/// Why no rule or Sweep acts in, or moves mail into, a folder inside Trash or
/// Deleted Items.
pub const IN_DELETED: &str = "That folder is in Deleted Items. Choose another folder.";

/// Whether `rule` is aimed at a deleted folder: it names one to act in, or
/// moves mail into one. Such a rule does nothing until it is changed.
pub fn aims_at_deleted(config: &Value, rule: &Value) -> bool {
    let scope = rule_folder_scope(rule);
    (!matches!(scope.as_str(), "" | "*") && in_deleted(config, &scope))
        || rule["actions"].as_array().into_iter().flatten().any(|a| {
            matches!(a["type"].as_str(), Some("move" | "copy"))
                && a["value"].as_str().is_some_and(|d| in_deleted(config, d))
        })
}

/// `id` and every folder holding it, up to the top. A list that loops ends.
fn folder_line<'a>(config: &'a Value, id: &str) -> Vec<&'a Value> {
    let mut line: Vec<&Value> = vec![];
    let mut next = folder_row(config, id);
    while let Some(folder) = next {
        if line.iter().any(|seen| seen["id"] == folder["id"]) {
            break;
        }
        line.push(folder);
        next = parent_folder(config, folder);
    }
    line
}

/// `folder` and every folder under it, Trash and Junk included.
pub fn folder_and_below(config: &Value, folder: &str) -> Vec<String> {
    let below = config["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| f["id"].as_str())
        .filter(|id| *id != folder && folder_line(config, id).iter().any(|f| f["id"] == folder))
        .map(str::to_owned);
    std::iter::once(folder.to_owned()).chain(below).collect()
}

fn holds_mail(folder: &Value) -> bool {
    crate::store::physical_folder(folder["role"].as_str().unwrap_or(""), folder["virtual"] == true)
}

/// Whether `folder` is one of "every folder": it holds mail of its own, and
/// neither it nor a folder around it is Trash, Junk, Drafts, Sent or Outbox.
pub fn in_every_folder(config: &Value, folder: &str) -> bool {
    let line = folder_line(config, folder);
    line.first().is_some_and(|f| holds_mail(f)) && !line.iter().any(|f| set_aside(f))
}

/// Whether `folder` is inside `base` in the folder tree, with no Trash, Junk,
/// Drafts, Sent or Outbox on the way: a server may keep those inside Inbox.
/// Never matches a folder inside Trash or Deleted Items, even when `base` is
/// Trash itself.
fn inside(config: &Value, base: &str, folder: &str) -> bool {
    let line = folder_line(config, folder);
    let Some(at) = line.iter().position(|f| f["id"] == base) else { return false };
    at > 0
        && holds_mail(line[0])
        && !line[..at].iter().any(|f| set_aside(f))
        && !line.iter().skip(1).any(|f| is_trash(f))
}

/// `folder_id` and, when `include_subfolders` is true, every folder inside it.
pub fn resolve_folder_with_subfolders(
    config: &Value,
    folder_id: &str,
    include_subfolders: bool,
) -> Vec<String> {
    let Some(folders) = config["folders"].as_array() else {
        return if folder_id.is_empty() { vec![] } else { vec![folder_id.to_owned()] };
    };
    if !folder_row(config, folder_id).is_some_and(holds_mail) || in_deleted(config, folder_id) {
        return vec![];
    }
    let mut out = vec![folder_id.to_owned()];
    if include_subfolders {
        out.extend(
            folders
                .iter()
                .filter_map(|f| f["id"].as_str())
                .filter(|id| !id.is_empty() && !in_deleted(config, id) && inside(config, folder_id, id))
                .map(str::to_owned),
        );
    }
    out
}

fn inbox_id(config: &Value) -> Option<&str> {
    config["folders"].as_array()?.iter().find(|f| f["role"] == "inbox" && holds_mail(f))?["id"].as_str()
}

/// The folders a scope covers when a rule goes over mail already there:
/// `"*"` is every folder, `""` is the inbox, anything else that folder.
pub fn scope_folders(config: &Value, scope: &str, include_subfolders: bool) -> Vec<String> {
    match scope {
        "*" => config["folders"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|f| f["id"].as_str())
            .filter(|id| !id.is_empty() && in_every_folder(config, id))
            .map(str::to_owned)
            .collect(),
        "" => inbox_id(config)
            .map(|inbox| resolve_folder_with_subfolders(config, inbox, include_subfolders))
            .unwrap_or_default(),
        folder => resolve_folder_with_subfolders(config, folder, include_subfolders),
    }
}

/// Whether `rule` applies in `folder`. A rule with no folder applies in any,
/// unless it goes over old mail by itself (`needs_sweep_pass`): that one
/// stays in the inbox.
pub fn applies_in(config: &Value, rule: &Value, folder: &str) -> bool {
    if has_malformed_folder_spec(rule) {
        return false;
    }
    if folder.is_empty() {
        return true;
    }
    if in_deleted(config, folder) {
        return false;
    }
    let include = rule["includeSubfolders"] == true;
    match rule_folder_scope(rule).as_str() {
        "*" => in_every_folder(config, folder),
        "" if !needs_sweep_pass(rule) => true,
        "" => inbox_id(config).is_some_and(|inbox| inbox == folder || (include && inside(config, inbox, folder))),
        scope => scope == folder || (include && inside(config, scope, folder)),
    }
}

/// Which folders `rule` acts in, in the reader's words.
pub fn format_rule_folder_scope(
    rule: &Value,
    folders: &[(String, String, String, bool)],
) -> String {
    if has_malformed_folder_spec(rule) {
        return crate::i18n::tr("Invalid folder").to_owned();
    }
    let scope = rule_folder_scope(rule);
    if scope == "*" {
        return crate::i18n::tr("All folders").to_owned();
    }
    if scope.is_empty() && !needs_sweep_pass(rule) {
        return crate::i18n::tr("Any folder").to_owned();
    }
    let include_sub = rule["includeSubfolders"] == true;
    let label = if scope.is_empty() {
        folders
            .iter()
            .find(|f| f.2 == "inbox")
            .map(|f| format_folder_path(&f.0, &f.1, &f.2))
            .unwrap_or_else(|| crate::i18n::tr("Inbox").to_owned())
    } else if let Some(f) = folders.iter().find(|f| f.0 == scope) {
        format_folder_path(&f.0, &f.1, &f.2)
    } else {
        missing_folder_label(&scope)
    };
    if include_sub {
        crate::i18n::tr1("{} (including subfolders)", &crate::bidi::safe_identity(&label))
    } else {
        label
    }
}

/// A folder a rule names that the account no longer has.
pub fn missing_folder_label(id: &str) -> String {
    crate::i18n::tr1("{} (folder not found)", &crate::bidi::safe_identity(id))
}

/// Filters searchable dropdown choices by `query`, matching both localized
/// display labels and canonical keys in English and Arabic using normalized
/// text search. Returns matching 0-based indices into `choices`.
pub fn filter_combo_choices(choices: &[String], keys: &[String], query: &str) -> Vec<usize> {
    let needle = crate::search::normalize(query.trim());
    if needle.is_empty() {
        return (0..choices.len()).collect();
    }
    let tokens: Vec<&str> = needle.split_whitespace().collect();
    choices
        .iter()
        .enumerate()
        .filter(|(i, label)| {
            let norm_label = crate::search::normalize(label);
            let norm_key = keys
                .get(*i)
                .map(|k| crate::search::normalize(k))
                .unwrap_or_default();
            tokens
                .iter()
                .all(|tok| norm_label.contains(tok) || norm_key.contains(tok))
        })
        .map(|(i, _)| i)
        .collect()
}

/// Plain-language inline help shown below the Pattern input in the local rule
/// editor, explaining case-insensitivity, wildcards/patterns, and examples.
pub fn pattern_help(field: &str, op: &str) -> &'static str {
    match field {
        "size at least" | "size at most" => return crate::i18n::tr("Enter a size in bytes."),
        "received between" => return crate::i18n::tr("Enter dates as YYYY-MM-DD..YYYY-MM-DD."),
        "header" => {
            return crate::i18n::tr("Enter a header name followed by a colon and a pattern.")
        }
        "sent only to me" | "meeting request" => return crate::i18n::tr("No pattern is needed."),
        _ => {}
    }
    if field == "attachments" {
        return crate::i18n::tr(
            "Case-insensitive. Enter \"yes\" for messages with attachments or \"no\" for messages without them.",
        );
    }
    match op {
        "equals" => crate::i18n::tr(
            "Case-insensitive exact match for the full value. Example: \"news@example.com\".",
        ),
        "starts with" => crate::i18n::tr(
            "Case-insensitive. Matches values beginning with this text. Example: \"Re:\" or \"alerts@\".",
        ),
        "ends with" => crate::i18n::tr(
            "Case-insensitive. Matches values ending with this text. Example: \"@example.com\".",
        ),
        "wildcard" => crate::i18n::tr(
            "Case-insensitive. Use * for any text and ? for one character. Example: \"*invoice*\" or \"order-????\".",
        ),
        "domain" => crate::i18n::tr(
            "Case-insensitive exact sender domain (with or without @). Example: \"example.com\" matches anyone@example.com.",
        ),
        "regex" => crate::i18n::tr(
            "Case-insensitive regular expression. Use | for several terms (e.g. \"invoice|receipt\" or \"order #\\d+\"). Click Test rule to see matching messages.",
        ),
        _ => crate::i18n::tr(
            "Case-insensitive. Matches anywhere in the text. Example: \"invoice\" matches \"Monthly Invoice #42\". Use regex with | to match several values.",
        ),
    }
}

/// Case-folds an address as received WITHOUT stripping hidden characters and WITHOUT
/// folding confusable/compatibility characters (e.g. Kelvin `\u{212A}`, long s `\u{017F}`,
/// full-width ASCII) into ASCII letters (R2).
pub(crate) fn fold_address_raw(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        if c.is_ascii() {
            out.push(c.to_ascii_lowercase());
        } else if crate::avatar::is_confusable_email_char(c) {
            out.push(c);
        } else {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

/// True if any action of `rule` grants trust / marks mail safe or not junk (R2).
pub fn rule_grants_trust(rule: &Value) -> bool {
    rule["actions"].as_array().is_some_and(|actions| {
        actions.iter().any(|a| {
            let t = a["type"].as_str().unwrap_or("").to_ascii_lowercase();
            matches!(
                t.as_str(),
                "not junk"
                    | "notjunk"
                    | "mark safe"
                    | "marksafe"
                    | "safe"
                    | "trust"
                    | "never block"
                    | "allow pictures"
            ) || a["report"]
                .as_str()
                .is_some_and(|r| r.eq_ignore_ascii_case("notJunk"))
                || a["notJunk"] == true
                || a["markSafe"] == true
                || a["safe"] == true
        })
    })
}

/// Extracts the normalized lowercase domain part of an email address.
pub fn sender_domain(address: &str) -> Option<String> {
    let trimmed = address.trim().trim_start_matches('@');
    let domain = match trimmed.rsplit_once('@') {
        Some((_, d)) => d,
        None => trimmed,
    };
    let domain_raw = domain.trim();
    if domain_raw.chars().any(crate::avatar::is_confusable_email_char) {
        return None;
    }
    let domain = domain_raw.to_ascii_lowercase();
    (!domain.is_empty() && domain.contains('.') && !domain.contains(char::is_whitespace))
        .then_some(domain)
}

/// True if `address` belongs to `domain` (exact raw domain match, ASCII/non-confusable
/// case-insensitive, ignoring an optional leading `@` on `domain`, and never folding
/// or stripping confusable/hidden characters in the domain part) (R2).
pub fn address_matches_domain(address: &str, domain: &str) -> bool {
    let target = domain.trim().trim_start_matches('@');
    if target.is_empty() {
        return false;
    }
    let Some((_, addr_domain)) = address.trim().rsplit_once('@') else {
        return false;
    };
    let raw_domain = addr_domain.trim();
    if raw_domain.is_empty() || raw_domain.chars().any(crate::avatar::is_confusable_email_char) {
        return false;
    }
    let a = fold_address_raw(raw_domain);
    let d = fold_address_raw(target);
    !a.is_empty() && a == d
}

fn address_matches_domain_ascii(address: &str, domain: &str) -> bool {
    let target = domain.trim().trim_start_matches('@');
    if target.is_empty() {
        return false;
    }
    let Some((_, addr_domain)) = address.trim().rsplit_once('@') else {
        return false;
    };
    let raw_domain = addr_domain.trim();
    if raw_domain.is_empty() || raw_domain.chars().any(crate::avatar::is_confusable_email_char) {
        return false;
    }
    raw_domain.to_ascii_lowercase() == target.to_ascii_lowercase()
}

/// One condition or exception, with its text read and its pattern compiled
/// once for all the mail it is checked against.
struct Cond {
    c: Value,
    raw_pattern: String,
    pattern: String,
    addr_pattern: String,
    /// When `true` (set on Sieve `i;ascii-casemap` imports whose pattern would
    /// otherwise broaden under full Unicode / SpecialCasing folding), fold only
    /// ASCII `A-Z` to `a-z` per RFC 4790 §9.2.1.
    ascii_case: bool,
    re: Option<regex::Regex>,
}

pub(crate) fn date_range(text: &str) -> Option<(chrono::NaiveDate, chrono::NaiveDate)> {
    let (a, b) = text.split_once("..")?;
    let start = a.trim().parse::<chrono::NaiveDate>().ok()?;
    let end = b.trim().parse::<chrono::NaiveDate>().ok()?;
    (start <= end).then_some((start, end))
}

impl Cond {
    fn new(c: &Value) -> Self {
        let mut condition = c.clone();
        if c["field"] == "header" && !c["header"].is_string() {
            if let Some((name, pattern)) = c["value"].as_str().and_then(|v| v.split_once(':')) {
                condition["header"] = json!(name.trim());
                condition["value"] = json!(pattern.trim());
            }
        }
        let c = &condition;
        let raw_pattern = c["value"].as_str().unwrap_or("").trim().to_owned();
        let ascii_case = c["asciiCase"] == true;
        let pattern: String = if ascii_case {
            raw_pattern.to_ascii_lowercase()
        } else {
            raw_pattern.case_fold().collect()
        };
        let addr_pattern = if ascii_case {
            raw_pattern.to_ascii_lowercase()
        } else {
            fold_address_raw(&raw_pattern)
        };
        let re = (c["op"] == "regex").then(|| validate_regex(&raw_pattern).ok()).flatten();
        Cond {
            c: condition,
            raw_pattern,
            pattern,
            addr_pattern,
            ascii_case,
            re,
        }
    }

    fn hit(&self, m: &Value, now_micros: i64, trust_granting: bool) -> bool {
        let (c, pattern) = (&self.c, &self.pattern);
        // Text left empty would match all mail.
        let check_text = |s: &str| {
            if pattern.is_empty() {
                return false;
            }
            let s: String = if self.ascii_case {
                s.to_ascii_lowercase()
            } else {
                s.case_fold().collect()
            };
            match c["op"].as_str() {
                Some("wildcard") => glob(pattern, &s),
                Some("equals") => s == *pattern,
                Some("starts with") => s.starts_with(pattern.as_str()),
                Some("ends with") => s.ends_with(pattern.as_str()),
                Some("contains") => s.contains(pattern.as_str()),
                Some("domain") => {
                    if self.ascii_case {
                        address_matches_domain_ascii(&s, pattern)
                    } else {
                        address_matches_domain(&s, pattern)
                    }
                }
                Some("regex") => self.re.as_ref().is_some_and(|re| re.is_match(&s)),
                _ => false,
            }
        };
        // R2: Address conditions compare the address as received (never stripping hidden chars,
        // never folding confusable characters like Kelvin U+212A into ASCII). A domain rule may
        // match when the raw domain part is truly identical, UNLESS the rule grants trust
        // (marks mail safe / not junk), in which case any confusable char in the address fails.
        let check_address = |raw_addr: &str| {
            if self.addr_pattern.is_empty() {
                return false;
            }
            if trust_granting && raw_addr.chars().any(crate::avatar::is_confusable_email_char) {
                return false;
            }
            let folded = if self.ascii_case {
                raw_addr.to_ascii_lowercase()
            } else {
                fold_address_raw(raw_addr)
            };
            match c["op"].as_str() {
                Some("wildcard") => glob(&self.addr_pattern, &folded),
                Some("equals") => folded == self.addr_pattern,
                Some("starts with") => folded.starts_with(self.addr_pattern.as_str()),
                Some("ends with") => folded.ends_with(self.addr_pattern.as_str()),
                Some("contains") => folded.contains(self.addr_pattern.as_str()),
                Some("domain") => {
                    if self.ascii_case {
                        address_matches_domain_ascii(raw_addr, &self.raw_pattern)
                    } else {
                        address_matches_domain(raw_addr, &self.raw_pattern)
                    }
                }
                Some("regex") => self.re.as_ref().is_some_and(|re| {
                    // Prevent Rust regex Unicode case-folding from folding confusables (e.g.
                    // U+212A Kelvin -> 'k', U+017F long s -> 's') into ASCII pattern letters.
                    let guarded: String = raw_addr
                        .chars()
                        .map(|ch| {
                            if crate::avatar::is_confusable_email_char(ch)
                                && !self.raw_pattern.contains(ch)
                            {
                                '\u{E000}'
                            } else {
                                ch
                            }
                        })
                        .collect();
                    re.is_match(&guarded)
                }),
                _ => false,
            }
        };
        match c["field"].as_str() {
            Some("age") => {
                let days = c["value"]
                    .as_str()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .or_else(|| c["value"].as_u64())
                    .filter(|&d| d > 0);
                let Some(days) = days else {
                    return false;
                };
                let Some(received) = m["receivedDateTime"]
                    .as_str()
                    .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                    .map(|t| t.timestamp_micros())
                else {
                    return false;
                };
                let cutoff = now_micros.saturating_sub(days_to_micros(days));
                received < cutoff
            }
            Some("keepLatest") => true,
            Some("conversationId") => m["conversationId"].is_string() && m["conversationId"] == c["value"],
            Some("reference") => ["references", "inReplyTo"].iter().any(|key| {
                crate::store::message_ids(m[*key].as_str().unwrap_or("")).iter().any(|id| id == pattern)
            }),
            Some("sent only to me") => {
                let to = m["toRecipients"].as_array();
                to.is_some_and(|a| {
                    a.len() == 1
                        && a[0]
                            .pointer("/emailAddress/address")
                            .and_then(Value::as_str)
                            .is_some_and(|addr| {
                                !addr.is_empty() && addr.eq_ignore_ascii_case(&self.raw_pattern)
                            })
                }) && ["ccRecipients", "bccRecipients"]
                    .iter()
                    .all(|k| m[*k].as_array().is_none_or(Vec::is_empty))
            }
            Some("size at least" | "size at most") => m["size"]
                .as_u64()
                .zip(self.raw_pattern.parse::<u64>().ok())
                .is_some_and(|(size, limit)| {
                    if c["field"] == "size at least" {
                        size >= limit
                    } else {
                        size <= limit
                    }
                }),
            Some("received between") => {
                date_range(&self.raw_pattern).is_some_and(|(start, end)| {
                    m["receivedDateTime"]
                        .as_str()
                        .and_then(|s| DateTime::parse_from_rfc3339(s).ok())
                        .is_some_and(|dt| (start..=end).contains(&dt.date_naive()))
                })
            }
            Some("header") => {
                let name = c["header"].as_str().unwrap_or("");
                !name.is_empty() && header_values(m, name).iter().any(|s| check_text(s))
            }
            Some("sensitivity") => {
                m["sensitivity"].as_str().is_some_and(check_text)
                    || header_values(m, "Sensitivity")
                        .iter()
                        .any(|s| check_text(s))
            }
            Some("meeting request") => {
                m["meetingMessageType"] == "meetingRequest"
                    || m["@odata.type"] == "#microsoft.graph.eventMessageRequest"
                    || m["isMeetingRequest"] == true
                    || header_values(m, "Content-Type").iter().any(|s| {
                        s.split(';').any(|part| {
                            part.trim()
                                .replace('"', "")
                                .eq_ignore_ascii_case("method=request")
                        })
                    })
            }
            Some("to" | "cc" | "bcc") => m[format!("{}Recipients", c["field"].as_str().unwrap())]
                .as_array()
                .into_iter()
                .flatten()
                .any(|x| {
                    check_address(
                        x.pointer("/emailAddress/address")
                            .and_then(Value::as_str)
                            .unwrap_or(""),
                    )
                }),
            Some("sender") => check_address(
                m.pointer("/from/emailAddress/address")
                    .and_then(Value::as_str)
                    .unwrap_or(""),
            ),
            Some("category") => m["categories"]
                .as_array()
                .into_iter()
                .flatten()
                .any(|x| check_text(x.as_str().unwrap_or(""))),
            Some("attachments") => check_text(if m["hasAttachments"] == true {
                "yes"
            } else {
                "no"
            }),
            Some(k) => check_text(
                m.pointer(match k {
                    "body" => "/body/content",
                    "subject" => "/subject",
                    "importance" => "/importance",
                    _ => return false,
                })
                .and_then(Value::as_str)
                .unwrap_or(""),
            ),
            None => false,
        }
    }
}

/// Returns the N in a `keepLatest` condition (or legacy Sweep `"Keep latest"`),
/// when this rule keeps the N newest matching messages.
pub fn keep_latest_count(rule: &Value) -> Option<usize> {
    if let Some(arr) = rule["conditions"].as_array() {
        for c in arr {
            if c["field"] == "keepLatest" {
                let n = c["value"]
                    .as_str()
                    .and_then(|s| s.trim().parse::<usize>().ok())
                    .or_else(|| c["value"].as_u64().and_then(|n| usize::try_from(n).ok()))
                    .filter(|&n| n > 0);
                if n.is_some() {
                    return n;
                }
            }
        }
    }
    if rule["sweep"].is_object() && rule["sweep"]["scope"] == "Keep latest" {
        return Some(1);
    }
    None
}

/// Duration in microseconds for `days` days, saturating at `i64::MAX` so
/// large `u64` day counts never wrap negative.
pub fn days_to_micros(days: u64) -> i64 {
    i64::try_from(days).unwrap_or(i64::MAX).saturating_mul(86_400_000_000)
}

/// Returns the N days in an `age` (`older than`) condition (or legacy Sweep
/// `"Older than 10 days"`).
pub fn older_than_days(rule: &Value) -> Option<u64> {
    if let Some(arr) = rule["conditions"].as_array() {
        let max_days = arr
            .iter()
            .filter(|c| c["field"] == "age")
            .filter_map(|c| {
                c["value"]
                    .as_str()
                    .and_then(|s| s.trim().parse::<u64>().ok())
                    .or_else(|| c["value"].as_u64())
                    .filter(|&n| n > 0)
            })
            .max();
        if max_days.is_some() {
            return max_days;
        }
    }
    if rule["sweep"].is_object() && rule["sweep"]["scope"] == "Older than 10 days" {
        return Some(10);
    }
    None
}

/// Optional folder scope of a local rule (`""` = any folder / incoming,
/// `"*"` = every physical folder, otherwise a specific folder ID).
/// Preserves exact untrimmed folder IDs (e.g. IMAP `"Projects "` vs
/// `"Projects"`); whitespace-only and padded wildcard values are rejected by
/// [`has_malformed_scope`].
pub fn rule_folder_scope(rule: &Value) -> String {
    if let Some(f) = rule["folder"].as_str() {
        if !f.is_empty() {
            return f.to_owned();
        }
    }
    rule["sweep"]["folder"]
        .as_str()
        .unwrap_or("")
        .to_owned()
}

/// True if this rule needs folder-level sweep evaluation after sync (legacy
/// Sweep rules, migrated Sweep rules, `keepLatest` rules, or `age` rules).
pub fn needs_sweep_pass(rule: &Value) -> bool {
    rule["sweep"].is_object()
        || rule["sweepRule"] == true
        || keep_latest_count(rule).is_some()
        || older_than_days(rule).is_some()
}

/// True if `rule` is a legacy unmigrated Sweep rule with the old `sweep` object.
pub fn is_legacy_sweep_rule(rule: &Value) -> bool {
    rule["sweep"].is_object()
}

fn is_malformed_folder_field(v: Option<&Value>) -> bool {
    match v {
        None | Some(Value::Null) => false,
        Some(Value::String(s)) => {
            (!s.is_empty() && s.trim().is_empty()) || (s != "*" && s.trim() == "*")
        }
        Some(_) => true,
    }
}

/// True when a rule carries an explicitly malformed folder scope — a non-string,
/// non-null value or a whitespace-only string — in top-level `folder` or legacy
/// `sweep.folder` (or a non-object, non-null `sweep`). Absent, `null`, `""`,
/// and `"*"` remain valid.
pub fn has_malformed_scope(rule: &Value) -> bool {
    if is_malformed_folder_field(rule.get("folder")) {
        return true;
    }
    match rule.get("sweep") {
        None | Some(Value::Null) => false,
        Some(Value::Object(sweep)) => is_malformed_folder_field(sweep.get("folder")),
        Some(_) => true,
    }
}

/// True when a legacy `sweep` object carries an explicitly malformed
/// `destination` (non-string, non-null, or whitespace-only string).
pub fn has_malformed_sweep_destination(rule: &Value) -> bool {
    rule.get("sweep")
        .and_then(Value::as_object)
        .is_some_and(|sweep| is_malformed_folder_field(sweep.get("destination")))
}

/// True when a rule's folder scope or legacy `sweep` metadata is malformed and
/// must neither be migrated into an unrestricted rule nor executed.
pub fn has_malformed_folder_spec(rule: &Value) -> bool {
    has_malformed_scope(rule) || has_malformed_sweep_destination(rule)
}

/// True when `folder_id` collides with a reserved scope token in the persisted
/// rule schema (`""` = any/inbox, `"*"` = all folders, or whitespace-only) and
/// therefore cannot be stored unambiguously as a single-folder scope.
pub fn is_unrepresentable_folder_scope_id(folder_id: &str) -> bool {
    folder_id.trim().is_empty() || folder_id.trim() == "*"
}

/// Migrates a legacy saved `sweep` rule (using the old `scope` strings
/// `"All messages"`, `"Keep latest"`, `"Older than 10 days"`) into the
/// unified editable local rule format without losing any fields.
/// Idempotent: already-migrated, malformed, or ordinary rules are returned unchanged.
pub fn migrate_sweep_rule(rule: &Value) -> Value {
    if !rule["sweep"].is_object() || has_malformed_folder_spec(rule) {
        return rule.clone();
    }
    let sweep = &rule["sweep"];
    let sender = sweep["sender"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| fold_address_raw(crate::junk::RawSender::new(s).as_raw()))
        .or_else(|| {
            rule["conditions"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(|c| c["value"].as_str())
                .map(|s| fold_address_raw(crate::junk::RawSender::new(s).as_raw()))
        })
        .unwrap_or_default();
    let folder = sweep["folder"].as_str().unwrap_or("").to_owned();
    let dest = sweep["destination"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .or_else(|| {
            rule["actions"]
                .as_array()
                .and_then(|a| a.iter().find(|x| x["type"] == "move"))
                .and_then(|x| x["value"].as_str())
                .map(str::to_owned)
        })
        .unwrap_or_default();
    let scope = sweep["scope"].as_str().unwrap_or("All messages");
    let mut conditions = vec![json!({
        "field": "sender",
        "op": "equals",
        "value": sender,
    })];
    match scope {
        "Keep latest" => conditions.push(json!({
            "field": "keepLatest",
            "op": "keep",
            "value": "1",
        })),
        "Older than 10 days" => conditions.push(json!({
            "field": "age",
            "op": "older than",
            "value": "10",
        })),
        _ => {}
    }
    // Anything else the rule asks for still narrows it.
    for c in rule["conditions"].as_array().into_iter().flatten() {
        let sender_again = c["field"] == "sender"
            && c["op"] == "equals"
            && c["value"].as_str().is_some_and(|v| v.trim().to_lowercase() == conditions[0]["value"].as_str().unwrap_or(""));
        if !sender_again && !conditions.contains(c) {
            conditions.push(c.clone());
        }
    }
    let actions = if rule["actions"].as_array().is_some_and(|a| !a.is_empty()) {
        rule["actions"].clone()
    } else if !dest.is_empty() {
        json!([{"type": "move", "value": dest}])
    } else {
        json!([])
    };
    let mut out = rule.clone();
    if let Some(obj) = out.as_object_mut() {
        obj.remove("sweep");
        obj.insert("sweepRule".into(), json!(true));
        if !sender.is_empty() {
            obj.insert("sweepSender".into(), json!(sender));
        }
        if !folder.is_empty() {
            obj.insert("folder".into(), json!(folder));
        }
        obj.insert("conditions".into(), Value::Array(conditions));
        obj.insert("actions".into(), actions);
        if obj.get("mode").is_none() {
            obj.insert("mode".into(), json!("all"));
        }
        if obj.get("exceptions").is_none() {
            obj.insert("exceptions".into(), json!([]));
        }
        if obj.get("stop").is_none() {
            obj.insert("stop".into(), json!(false));
        }
    }
    out
}

/// An exception that can't be read as written: an invalid regular expression
/// or no text. It can't say which mail to leave alone, so the rule leaves all
/// of it alone rather than acting on mail the exception was there to protect.
fn unreadable_exception(e: &Value) -> bool {
    if e["field"] == "meeting request" {
        return false;
    }
    if e["field"] == "header" {
        let cond = Cond::new(e);
        return cond.c["header"].as_str().is_none_or(|v| v.is_empty())
            || cond.pattern.is_empty()
            || (e["op"] == "regex" && cond.re.is_none());
    }
    if e["field"] == "received between" {
        return date_range(e["value"].as_str().unwrap_or("")).is_none();
    }
    if matches!(e["field"].as_str(), Some("size at least" | "size at most")) {
        return e["value"]
            .as_str()
            .and_then(|v| v.parse::<u64>().ok())
            .is_none();
    }
    let text = e["value"].as_str().unwrap_or("").trim();
    match e["op"].as_str() {
        Some("regex") => validate_regex(text).is_err(),
        Some("wildcard" | "equals" | "starts with" | "ends with" | "contains" | "domain") => text.is_empty(),
        _ => false,
    }
}

/// A rule's conditions and exceptions, read and compiled once.
/// An age always narrows: in a rule that matches any condition, the message
/// must be that old and meet one of the others. Keeping the latest is decided
/// over all the matching mail, not here.
pub struct Conditions {
    ages: Vec<Cond>,
    others: Vec<Cond>,
    exceptions: Vec<Cond>,
    any: bool,
    /// True when the owning rule has an action that grants trust (not junk / mark safe).
    trust_granting: bool,
    /// No condition, or an exception that can't be read: it matches nothing.
    none: bool,
}

impl Conditions {
    pub fn of(rule: &Value) -> Self {
        let conditions = rule["conditions"].as_array().map(Vec::as_slice).unwrap_or_default();
        let (ages, others): (Vec<&Value>, Vec<&Value>) =
            conditions.iter().filter(|c| c["field"] != "keepLatest").partition(|c| c["field"] == "age");
        let exceptions = rule["exceptions"].as_array().map(Vec::as_slice).unwrap_or_default();
        Conditions {
            none: (ages.is_empty() && others.is_empty()) || exceptions.iter().any(unreadable_exception),
            any: rule["mode"] == "any" && !others.is_empty(),
            trust_granting: rule_grants_trust(rule),
            ages: ages.into_iter().map(Cond::new).collect(),
            others: others.into_iter().map(Cond::new).collect(),
            exceptions: exceptions.iter().map(Cond::new).collect(),
        }
    }

    pub fn meets(&self, msg: &Value, now_micros: i64) -> bool {
        if self.none {
            return false;
        }
        // T2 & X3: check sender trust eligibility ONCE per message before evaluating ANY
        // trust-granting rule. Treat a missing/empty From separately from a forbidden
        // (spoofed/hidden-char) sender so a subject-based not-junk rule still matches when
        // From is missing, while any sender-based trust check still refuses empty senders.
        if self.trust_granting
            && matches!(
                crate::junk::RawSender::from_message(msg).check_trust(),
                crate::junk::SenderCheck::Forbidden
            )
        {
            return false;
        }
        let tg = self.trust_granting;
        let mut others = self.others.iter().map(|c| c.hit(msg, now_micros, tg));
        let pass = if self.any { others.any(|hit| hit) } else { others.all(|hit| hit) };
        pass && self.ages.iter().all(|c| c.hit(msg, now_micros, tg)) && !self.exceptions.iter().any(|e| e.hit(msg, now_micros, false))
    }
}

/// Where `rule` moves mail, when it does.
pub fn move_destination(rule: &Value) -> Option<&str> {
    rule["actions"].as_array()?.iter().find(|a| a["type"] == "move")?["value"].as_str().filter(|v| !v.is_empty())
}

/// One rule as [`Prepared`] keeps it, each part worked out when first asked.
struct Ready<'a> {
    rule: std::borrow::Cow<'a, Value>,
    conditions: std::cell::OnceCell<Conditions>,
    /// Whether it applies in a folder, by folder.
    folders: std::cell::RefCell<std::collections::HashMap<String, bool>>,
    destination: Option<String>,
    /// It moves mail into a deleted folder, so it does nothing.
    into_deleted: std::cell::OnceCell<bool>,
}

/// An account's rules made ready for many messages: each pattern compiled
/// once, where each rule applies worked out once a folder, and the rules that
/// stop more rules found by sender. Making it costs next to nothing; the work
/// is done as rules are checked.
pub struct Prepared<'a> {
    config: &'a Value,
    rules: &'a [Value],
    ready: Vec<Ready<'a>>,
    /// Rules that stop more rules, by the address or domain every match of
    /// theirs comes from, and those that name none.
    stops_from: std::collections::HashMap<String, Vec<usize>>,
    stops_at: std::collections::HashMap<String, Vec<usize>>,
    stops: Vec<usize>,
    /// Enabled rules that run on mail already in a folder.
    sweeps: Vec<usize>,
}

impl<'a> Prepared<'a> {
    pub fn new(config: &'a Value, rules: &'a [Value]) -> Self {
        let mut prepared = Prepared {
            config,
            rules,
            ready: Vec::with_capacity(rules.len()),
            stops_from: Default::default(),
            stops_at: Default::default(),
            stops: vec![],
            sweeps: vec![],
        };
        for (i, r) in rules.iter().enumerate() {
            let malformed = has_malformed_folder_spec(r);
            let rule = if is_legacy_sweep_rule(r) && !malformed {
                std::borrow::Cow::Owned(migrate_sweep_rule(r))
            } else {
                std::borrow::Cow::Borrowed(r)
            };
            if r["enabled"] == true && !malformed {
                if r["stop"] == true {
                    match only_sender(&rule) {
                        Some((from, false)) => prepared.stops_from.entry(from).or_default().push(i),
                        Some((domain, true)) => prepared.stops_at.entry(domain).or_default().push(i),
                        None => prepared.stops.push(i),
                    }
                }
                if needs_sweep_pass(&rule) {
                    prepared.sweeps.push(i);
                }
            }
            prepared.ready.push(Ready {
                destination: move_destination(&rule).map(str::to_owned),
                rule,
                conditions: Default::default(),
                folders: Default::default(),
                into_deleted: Default::default(),
            });
        }
        prepared
    }

    fn conditions(&self, i: usize) -> &Conditions {
        let r = &self.ready[i];
        r.conditions.get_or_init(|| Conditions::of(&r.rule))
    }

    fn into_deleted(&self, i: usize) -> bool {
        let r = &self.ready[i];
        *r.into_deleted.get_or_init(|| r.destination.as_deref().is_some_and(|d| in_deleted(self.config, d)))
    }

    /// Whether rule `i` applies in `folder`.
    fn applies(&self, i: usize, folder: &str) -> bool {
        let r = &self.ready[i];
        if has_malformed_folder_spec(&r.rule) {
            return false;
        }
        if folder.is_empty() {
            return true;
        }
        if let Some(&known) = r.folders.borrow().get(folder) {
            return known;
        }
        let here = applies_in(self.config, &r.rule, folder);
        r.folders.borrow_mut().insert(folder.to_owned(), here);
        here
    }

    /// Whether rule `i` acts on `msg` by its folder, conditions and exceptions.
    pub fn matches(&self, i: usize, msg: &Value, now_micros: i64) -> bool {
        self.applies(i, msg["folder"].as_str().unwrap_or("")) && self.conditions(i).meets(msg, now_micros)
    }

    /// Whether a rule before rule `i` says to stop processing more rules for
    /// `msg`.
    ///
    /// A rule that moved the mail out of its own folder still holds there,
    /// unless rule `i` is aimed at exactly that folder: "shop mail to News,
    /// stop" must not keep "News, older than 30 days" from working.
    pub fn stopped_before(&self, i: usize, msg: &Value, now_micros: i64) -> bool {
        let folder = msg["folder"].as_str().unwrap_or("");
        let scope = rule_folder_scope(&self.ready[i].rule);
        let holds = |&j: &usize| {
            let r = &self.ready[j];
            j < i
                && if r.destination.as_deref() == Some(folder) { scope != folder } else { self.applies(j, folder) }
                && self.conditions(j).meets(msg, now_micros)
        };
        let raw_from = val_str(msg, "/from/emailAddress/address");
        let from = fold_address_raw(raw_from);
        let domain = raw_from
            .trim()
            .rsplit_once('@')
            .map(|(_, d)| d.trim())
            .filter(|d| !d.is_empty() && !d.chars().any(crate::avatar::is_confusable_email_char))
            .map(fold_address_raw);
        self.stops.iter().any(holds)
            || self.stops_from.get(&from).is_some_and(|rules| rules.iter().any(holds))
            || domain.and_then(|d| self.stops_at.get(&d)).is_some_and(|rules| rules.iter().any(holds))
    }

    /// Whether another enabled rule that goes over old mail applies in `folder`.
    pub fn other_sweep_applies(&self, except: usize, folder: &str) -> bool {
        self.sweeps.iter().any(|&k| k != except && self.applies(k, folder))
    }

    /// Every enabled rule that matches `message` at `now_micros`, in order, up
    /// to and including the first one that stops more rules; and whether one
    /// did.
    ///
    /// This is the order for every kind of rule: ordinary, Sweep, age and keep
    /// the latest. One that keeps the latest acts only on what `past_kept`
    /// holds for it, but stops later rules for all the mail it matches, the
    /// kept included. A paused rule still matches and stops, with only its
    /// sends left out.
    pub fn rules_for(&self, message: &Value, now_micros: i64, past_kept: &PastKept) -> (Vec<MatchedRule<'a>>, bool) {
        self.rules_before(self.rules.len(), message, now_micros, past_kept)
    }

    /// [`Self::rules_for`] with only the rules before rule `upto`.
    pub fn rules_before(&self, upto: usize, message: &Value, now_micros: i64, past_kept: &PastKept) -> (Vec<MatchedRule<'a>>, bool) {
        let mut out = vec![];
        for (i, r) in self.rules[..upto].iter().enumerate() {
            if r["enabled"] != true
                || r["sweep"].is_object()
                || has_malformed_folder_spec(r)
                || !self.matches(i, message, now_micros)
            {
                continue;
            }
            let acts = !self.into_deleted(i)
                && (keep_latest_count(r).is_none()
                    || past_kept
                        .get(r["id"].as_str().unwrap_or(""))
                        .is_some_and(|ids| message["id"].as_str().is_some_and(|id| ids.contains(id))));
            if acts {
                let paused = r["paused"] == true;
                let actions = r["actions"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|a| !paused || !is_send_action(a))
                    .cloned()
                    .collect();
                out.push(MatchedRule { rule: r, actions });
            }
            if r["stop"] == true {
                return (out, true);
            }
        }
        (out, false)
    }

    /// [`matched_rules_in`], with the rules already made ready.
    pub fn arriving(&self, message: &Value) -> Vec<MatchedRule<'a>> {
        self.rules_for(message, Utc::now().timestamp_micros(), &PastKept::new()).0
    }
}

fn val_str<'v>(v: &'v Value, pointer: &str) -> &'v str {
    v.pointer(pointer).and_then(Value::as_str).unwrap_or("")
}

/// Marks that `rule` has gone over `msg` by itself. A rule does so once for
/// each message, so mail the reader moves back, marks or unflags afterwards
/// stays as they left it. Editing the rule starts it over.
pub fn mark_ran(rule: &Value, msg: &mut Value) {
    let Some(id) = rule["id"].as_str().filter(|id| !id.is_empty()) else { return };
    if !msg.is_object() {
        return;
    }
    if !msg["ruleRuns"].is_object() {
        msg["ruleRuns"] = json!({});
    }
    msg["ruleRuns"][id] = json!(rule["activeSince"].as_i64().unwrap_or(0));
}
pub fn already_ran(rule: &Value, msg: &Value) -> bool {
    rule["id"].as_str().is_some_and(|id| {
        msg["ruleRuns"][id].as_i64() == Some(rule["activeSince"].as_i64().unwrap_or(0))
    })
}

/// The one sender every match of `rule` comes from, when its conditions name
/// one: an address, or a domain (`true`). Only that sender's mail is read.
pub fn only_sender(rule: &Value) -> Option<(String, bool)> {
    let conditions = rule["conditions"].as_array()?;
    let others = conditions.iter().filter(|c| !matches!(c["field"].as_str(), Some("age" | "keepLatest")));
    if rule["mode"] == "any" && others.clone().count() != 1 {
        return None;
    }
    others.filter(|c| c["field"] == "sender").find_map(|c| {
        let value = fold_address_raw(c["value"].as_str()?.trim());
        match c["op"].as_str()? {
            "equals" if !value.is_empty() => Some((value, false)),
            "domain" => Some(value.trim_start_matches('@').to_owned()).filter(|d| !d.is_empty()).map(|d| (d, true)),
            _ => None,
        }
    })
}

/// Finds an existing local Sweep rule matching `sender` (or its domain when
/// `match_domain` is true) so Sweeping the same sender again can offer to
/// update the existing rule instead of creating a duplicate.
///
/// One for the same `folder` comes first; one for another folder is still
/// returned, for the reader to decide on.
pub fn find_existing_sweep_rule<'a>(
    rules: &'a [Value],
    sender: crate::junk::RawSender<'_>,
    match_domain: bool,
    folder: &str,
) -> Option<&'a Value> {
    let target = if match_domain {
        sender_domain(sender.as_raw())?
    } else {
        fold_address_raw(sender.as_raw())
    };
    if target.is_empty() {
        return None;
    }
    let same_sender = |raw: &&Value| {
        if has_malformed_folder_spec(raw) {
            return false;
        }
        let is_sweep = raw["sweep"].is_object()
            || raw["sweepRule"] == true
            || raw["name"].as_str().is_some_and(|n| n.starts_with("Sweep:"));
        if !is_sweep {
            return false;
        }
        // Only a rule for this one sender: one that takes other mail too
        // can't be turned into a Sweep of it.
        only_sender(&migrate_sweep_rule(raw)) == Some((fold_address_raw(&target), match_domain))
    };
    rules
        .iter()
        .filter(same_sender)
        .find(|r| rule_folder_scope(r) == folder)
        .or_else(|| rules.iter().find(same_sender))
}

/// What a Sweep keeps of the rule it updates: everything but the sender, how
/// much to keep, the folder and where the mail goes.
pub fn sweep_extras(rule: &Value) -> (Vec<Value>, Vec<Value>) {
    let rule = migrate_sweep_rule(rule);
    let own_sender = only_sender(&rule);
    let rows = |key: &str| rule[key].as_array().cloned().unwrap_or_default();
    let mut sender_seen = false;
    let conditions = rows("conditions")
        .into_iter()
        .filter(|c| match c["field"].as_str() {
            Some("age" | "keepLatest") => false,
            Some("sender") if !sender_seen && own_sender.is_some() && matches!(c["op"].as_str(), Some("equals" | "domain")) => {
                sender_seen = true;
                false
            }
            _ => true,
        })
        .collect();
    let actions = rows("actions").into_iter().filter(|a| !matches!(a["type"].as_str(), Some("move" | "mark read"))).collect();
    (conditions, actions)
}

/// Human-readable summary of one Bareed rule condition for the reading pane
/// (`local_when_do`) and rules list preview (`rule_line`).
pub fn format_condition_summary(cond: &Value) -> String {
    let field = cond["field"].as_str().unwrap_or("");
    let op = cond["op"].as_str().unwrap_or("");
    let value = cond["value"].as_str().unwrap_or("").trim();
    match field {
        "keepLatest" => {
            let n = value.parse::<i64>().unwrap_or(1).max(1);
            crate::i18n::tr_n(
                "Keep latest {} message",
                "Keep latest {} messages",
                n,
            )
        }
        "age" => {
            let n = value.parse::<i64>().unwrap_or(10).max(1);
            crate::i18n::tr_n(
                "Older than {} day",
                "Older than {} days",
                n,
            )
        }
        "sender" if op == "domain" => {
            crate::i18n::tr1("From domain {}", &crate::bidi::safe_identity(value.trim_start_matches('@')))
        }
        _ => ["field", "op", "value"]
            .into_iter()
            .filter_map(|k| {
                let text = cond[k].as_str()?;
                Some(if k == "value" { text.to_owned() } else { crate::i18n::tr_str(text) })
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

/// True if `action` sends mail (`forward`, `redirect`, or `reply`).
pub fn is_send_action(action: &Value) -> bool {
    matches!(
        action["type"].as_str(),
        Some("forward" | "forward as file" | "redirect" | "reply")
    )
}

/// True if `rule` contains at least one outbound send action.
pub fn rule_has_send_action(rule: &Value) -> bool {
    rule["actions"]
        .as_array()
        .is_some_and(|list| list.iter().any(is_send_action))
}

/// The messages each "keep the latest" rule goes over, by rule ID: the ones
/// past those it keeps. Empty where only arriving mail is looked at.
pub type PastKept = std::collections::HashMap<String, HashSet<String>>;

/// Every enabled rule that matches `message` as it arrives. Rules that keep
/// the latest go over the whole folder after the sync instead.
pub fn matched_rules_in<'a>(config: &'a Value, rules: &'a [Value], message: &Value) -> Vec<MatchedRule<'a>> {
    Prepared::new(config, rules).arriving(message)
}

/// What the matched rules do to the message itself, in order: all but sending.
pub fn changes_of(matched: &[MatchedRule]) -> Vec<Value> {
    matched.iter().flat_map(|m| &m.actions).filter(|a| !is_send_action(a)).cloned().collect()
}

/// [`mark_ran`] for each matched rule that also goes over old mail.
pub fn mark_all_ran(matched: &[MatchedRule], msg: &mut Value) {
    for m in matched.iter().filter(|m| needs_sweep_pass(m.rule)) {
        mark_ran(m.rule, msg);
    }
}

/// What `rule` sends when run by itself: nothing while it is paused.
pub fn sends_of(rule: &Value) -> Vec<Value> {
    let actions = rule["actions"].as_array().into_iter().flatten();
    actions.filter(|a| rule["paused"] != true && is_send_action(a)).cloned().collect()
}

#[cfg(test)]
pub fn matched_rules<'a>(rules: &'a [Value], message: &Value) -> Vec<MatchedRule<'a>> {
    matched_rules_in(&Value::Null, rules, message)
}
#[cfg(test)]
pub fn actions(rules: &[Value], message: &Value) -> Vec<Value> {
    matched_rules(rules, message)
        .into_iter()
        .flat_map(|m| m.actions)
        .collect()
}

/// True if an account config points at Gmail (OAuth or app-password host).
pub fn is_gmail_config(config: &Value) -> bool {
    if config["google"] == true {
        return true;
    }
    for key in ["/smtpHost", "/imapHost", "/host"] {
        let host = crate::store::val(config, key).trim().to_ascii_lowercase();
        if host == "gmail.com"
            || host.ends_with(".gmail.com")
            || host == "googlemail.com"
            || host.ends_with(".googlemail.com")
        {
            return true;
        }
    }
    false
}

/// True if an account config points at Proton Mail Bridge (native `"proton"`
/// provider, explicit `bridge: true` flag, or an IMAP account configured
/// against localhost/127.0.0.1/::1 on Bridge ports 1143/1025, with a pinned
/// Bridge certificate, or with a Proton Bridge banner).
pub fn is_proton_bridge_config(config: &Value) -> bool {
    if config["provider"] == "proton" || config["bridge"] == true {
        return true;
    }
    if config["provider"] != "imap" {
        return false;
    }
    let is_loopback = |key: &str| {
        matches!(
            crate::store::val(config, key).trim().to_ascii_lowercase().as_str(),
            "127.0.0.1" | "localhost" | "::1"
        )
    };
    if !(is_loopback("/imapHost") || is_loopback("/smtpHost") || is_loopback("/host")) {
        return false;
    }
    let imap_port = config["imapPort"].as_u64();
    let smtp_port = config["smtpPort"].as_u64();
    if matches!(imap_port, Some(1143)) || matches!(smtp_port, Some(1025)) {
        return true;
    }
    if !crate::store::val(config, "/certificate").trim().is_empty() {
        return true;
    }
    for key in ["/imapBanner", "/smtpBanner", "/serverBanner"] {
        let banner = crate::store::val(config, key).to_ascii_lowercase();
        if banner.contains("proton") || banner.contains("bridge") {
            return true;
        }
    }
    false
}

/// Whether the provider allows RFC 5322 `Resent-*` redirection with original
/// `From:` headers intact, or must fall back to forwarding as an `.eml` attachment.
///
/// Only non-Gmail, non-Proton-Bridge IMAP/SMTP accounts use `Resent-*` (and only
/// when verbatim wire bytes are available so DMARC can pass via intact DKIM).
/// Microsoft Graph, Gmail (without `sendAs`), Proton Bridge, native Proton, and
/// sample accounts use the `.eml` attachment fallback.
pub fn redirect_mode_for_account(provider: &str, is_gmail: bool, is_bridge: bool) -> RedirectMode {
    match provider {
        "imap" if !is_gmail && !is_bridge => RedirectMode::Resent,
        _ => RedirectMode::ForwardAsAttachment,
    }
}

pub fn redirect_mode(config: &Value) -> RedirectMode {
    redirect_mode_for_account(
        &crate::store::val(config, "/provider"),
        is_gmail_config(config),
        is_proton_bridge_config(config),
    )
}

/// Validates and normalizes target addresses for a `forward` or `redirect` rule
/// action. Refuses empty lists, invalid addresses, header newlines, and the
/// account's own addresses/aliases (to prevent immediate self-loops).
pub fn parse_target_addresses(raw: &str, own_addresses: &[String]) -> crate::Result<Vec<String>> {
    if raw.contains(['\r', '\n']) {
        return Err(crate::i18n::tr("Check the recipient addresses.").into());
    }
    let parsed = crate::provider::mime::recipients(raw)
        .map_err(|_| crate::i18n::tr("Enter one or more valid email addresses, separated by commas."))?;
    if parsed.is_empty() {
        return Err(crate::i18n::tr("Enter at least one valid email address.").into());
    }
    let own: HashSet<String> = own_addresses
        .iter()
        .filter_map(|a| crate::junk::normalize_address(a))
        .collect();
    let mut out = Vec::with_capacity(parsed.len());
    let mut seen = HashSet::new();
    for (_, addr) in parsed {
        let Some(norm) = crate::junk::normalize_address(&addr) else {
            return Err(
                crate::i18n::tr("Enter one or more valid email addresses, separated by commas.")
                    .into(),
            );
        };
        if own.contains(&norm) {
            return Err(crate::i18n::tr(
                "You can't forward or redirect mail to this account's own address.",
            )
            .into());
        }
        if seen.insert(norm.clone()) {
            out.push(norm);
        }
    }
    Ok(out)
}

/// Returns any target addresses whose domain differs from all domains of the
/// account's own addresses/aliases (and verified organization domains, if any).
pub fn external_target_addresses(
    targets: &[String],
    own_addresses: &[String],
    org_domains: &[String],
) -> Vec<String> {
    let mut own_domains: HashSet<String> = own_addresses
        .iter()
        .filter_map(|a| crate::junk::normalize_address(a))
        .filter_map(|a| a.split_once('@').map(|(_, d)| d.to_ascii_lowercase()))
        .collect();
    for d in org_domains {
        let trimmed = d.trim().to_ascii_lowercase();
        if !trimmed.is_empty() {
            own_domains.insert(trimmed);
        }
    }
    targets
        .iter()
        .filter(|addr| {
            let domain = addr
                .split_once('@')
                .map(|(_, d)| d.to_ascii_lowercase())
                .unwrap_or_default();
            domain.is_empty() || !own_domains.contains(&domain)
        })
        .cloned()
        .collect()
}

/// Collects every value of header `name` (case-insensitive) stored on `msg`
/// across `ruleHeaders`, `internetMessageHeaders`, and projected top-level fields.
pub fn header_values(msg: &Value, name: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut push = |v: &str| {
        let t = v.trim();
        if !t.is_empty() {
            out.push(t.to_owned());
        }
    };
    if let Some(arr) = msg["ruleHeaders"].as_array() {
        for pair in arr {
            if let Some(items) = pair.as_array() {
                if items.len() >= 2
                    && items[0]
                        .as_str()
                        .is_some_and(|n| n.eq_ignore_ascii_case(name))
                {
                    if let Some(v) = items[1].as_str() {
                        push(v);
                    }
                }
            }
        }
    }
    if let Some(arr) = msg["internetMessageHeaders"].as_array() {
        for h in arr {
            if h["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
            {
                if let Some(v) = h["value"].as_str() {
                    push(v);
                }
            }
        }
    }
    match name.to_ascii_lowercase().as_str() {
        "auto-submitted" => {
            if let Some(v) = msg["autoSubmitted"].as_str() {
                push(v);
            }
        }
        "precedence" => {
            if let Some(v) = msg["precedence"].as_str() {
                push(v);
            }
        }
        "list-id" => {
            if let Some(v) = msg["listIdValue"].as_str() {
                push(v);
            } else if msg["listId"] == true {
                push("<list>");
            }
        }
        "x-bareed-auto" => {
            if let Some(v) = msg["bareedAuto"].as_str() {
                push(v);
            }
        }
        "x-auto-response-suppress" => {
            if let Some(v) = msg["autoResponseSuppress"].as_str() {
                push(v);
            }
        }
        "resent-from" => {
            if let Some(v) = msg["resentFrom"].as_str() {
                push(v);
            }
        }
        "return-path" => {
            if let Some(v) = msg["returnPath"].as_str() {
                push(v);
            }
        }
        "x-loop" => {
            if let Some(v) = msg["xLoop"].as_str() {
                push(v);
            } else if let Some(arr) = msg["xLoop"].as_array() {
                for item in arr {
                    if let Some(v) = item.as_str() {
                        push(v);
                    }
                }
            }
        }
        _ => {}
    }
    out
}

/// Projects RFC 3834 / mailing-list / bounce / Bareed loop-prevention headers
/// onto `target` and stamps `loopHeaders: 1`. Shared across MIME, Microsoft Graph,
/// and native Proton header extraction so every provider records the exact same
/// safety fields.
pub fn apply_loop_headers<'a>(
    target: &mut Value,
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
) {
    let mut x_loops: Vec<String> = Vec::new();
    let mut unsubscribe = Vec::new();
    let mut post = Vec::new();
    for (name, value) in headers {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        match name.to_ascii_lowercase().as_str() {
            "auto-submitted" => target["autoSubmitted"] = json!(trimmed.to_ascii_lowercase()),
            "precedence" => target["precedence"] = json!(trimmed.to_ascii_lowercase()),
            "list-unsubscribe" if unsubscribe.len() < 2 => {
                unsubscribe.push(if trimmed.len() <= 8192 { trimmed } else { "" })
            }
            "list-unsubscribe-post" if post.len() < 2 => {
                post.push(if trimmed.len() <= 128 { trimmed } else { "" })
            }
            "list-id" => {
                target["listId"] = json!(true);
                target["listIdValue"] = json!(trimmed);
            }
            "x-bareed-auto" => target["bareedAuto"] = json!(trimmed),
            "x-auto-response-suppress" => target["autoResponseSuppress"] = json!(trimmed),
            "resent-from" => target["resentFrom"] = json!(trimmed),
            "return-path" => target["returnPath"] = json!(trimmed),
            "x-loop" => {
                if x_loops.len() < 16 && !x_loops.iter().any(|existing| existing.eq_ignore_ascii_case(trimmed)) {
                    x_loops.push(trimmed.to_owned());
                }
            }
            "content-type" => {
                let media = trimmed.split(';').next().unwrap_or("").trim();
                if media.eq_ignore_ascii_case("multipart/report") {
                    target["isReport"] = json!(true);
                }
            }
            _ => {}
        }
    }
    if !unsubscribe.is_empty() {
        target["listUnsubscribeValues"] = json!(unsubscribe);
    }
    if !post.is_empty() {
        target["listUnsubscribePost"] = json!(post);
    }
    if !x_loops.is_empty() {
        target["xLoop"] = json!(x_loops);
    }
    target["loopHeaders"] = json!(LOOP_HEADERS_VERSION);
}

/// Strips any `Bcc:` header (including RFC 5322 folded continuation lines) from
/// a raw RFC 5322 message while leaving every other header, `DKIM-Signature`,
/// `ARC-*`, and the entire message body byte-for-byte intact.
pub fn strip_bcc_headers(raw: &[u8]) -> Vec<u8> {
    // Find the header/body boundary (\r\n\r\n or \n\n).
    let (hdr_end, sep_len) = if let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n") {
        (pos + 2, 2)
    } else if let Some(pos) = raw.windows(2).position(|w| w == b"\n\n") {
        (pos + 1, 1)
    } else {
        (raw.len(), 0)
    };
    let header_block = &raw[..hdr_end];
    let rest = &raw[hdr_end..];
    let mut out = Vec::with_capacity(raw.len());
    let mut pos = 0usize;
    let mut skipping = false;
    while pos < header_block.len() {
        let line_end = header_block[pos..]
            .iter()
            .position(|&b| b == b'\n')
            .map_or(header_block.len(), |off| pos + off + 1);
        let line = &header_block[pos..line_end];
        pos = line_end;
        let is_continuation = matches!(line.first(), Some(b' ' | b'\t'));
        if is_continuation {
            if !skipping {
                out.extend_from_slice(line);
            }
            continue;
        }
        let is_bcc = line
            .iter()
            .position(|&b| b == b':')
            .is_some_and(|colon| {
                let name = &line[..colon];
                name.trim_ascii().eq_ignore_ascii_case(b"bcc")
            });
        skipping = is_bcc;
        if !skipping {
            out.extend_from_slice(line);
        }
    }
    if sep_len > 0 || !rest.is_empty() {
        out.extend_from_slice(rest);
    }
    out
}

/// True if `msg` carries Bareed's own automatic-send marker.
pub fn is_auto_sent_by_bareed(msg: &Value) -> bool {
    !header_values(msg, BAREED_AUTO_HEADER).is_empty()
}

/// True if `msg` carries an RFC 3834 `Auto-Submitted` header whose value is
/// anything other than `"no"`. Used for automatic replies.
pub fn is_auto_submitted(msg: &Value) -> bool {
    header_values(msg, "Auto-Submitted").iter().any(|val| {
        let token = val.split(';').next().unwrap_or("").trim();
        !token.is_empty() && !token.eq_ignore_ascii_case("no")
    })
}

/// True if `msg` carries `Auto-Submitted: auto-replied` or `auto-forwarded`.
/// Used for forward/redirect actions so ordinary `auto-generated` receipts and
/// invoices can still be forwarded while auto-reply / auto-forward loops stop.
pub fn is_auto_forwarded_or_replied(msg: &Value) -> bool {
    header_values(msg, "Auto-Submitted").iter().any(|val| {
        let token = val.split(';').next().unwrap_or("").trim();
        token.eq_ignore_ascii_case("auto-replied")
            || token.eq_ignore_ascii_case("auto-forwarded")
    })
}

/// True if `msg` carries an RFC 5321 null reverse-path (`Return-Path: <>`),
/// indicating a bounce / DSN / automated notification that must never be
/// auto-replied to.
pub fn is_null_return_path(msg: &Value) -> bool {
    header_values(msg, "Return-Path").iter().any(|v| {
        let compact: String = v.chars().filter(|c| !c.is_whitespace()).collect();
        compact == "<>"
    })
}

/// True if `msg` looks like mailing-list, bulk, or auto-response-suppressed mail
/// that must never receive an automatic reply (RFC 3834).
pub fn is_bulk_or_list_for_reply(msg: &Value) -> bool {
    if msg["listId"] == true || !header_values(msg, "List-Id").is_empty() {
        return true;
    }
    if header_values(msg, "Precedence").iter().any(|p| {
        matches!(
            p.trim().to_ascii_lowercase().as_str(),
            "bulk" | "list" | "junk" | "auto_reply" | "auto-reply"
        )
    }) {
        return true;
    }
    if header_values(msg, "X-Auto-Response-Suppress")
        .iter()
        .any(|v| {
            v.split([',', ' ', '\t']).any(|tok| {
                let t = tok.trim().to_ascii_lowercase();
                matches!(t.as_str(), "all" | "oof" | "autoreply" | "auto-reply")
            })
        })
    {
        return true;
    }
    false
}

/// True if `msg` is a delivery-status or disposition notification
/// (`Content-Type: multipart/report`, RFC 6522 / DSN / MDN) that must never be
/// auto-forwarded, redirected, or auto-replied to.
pub fn is_report_message(msg: &Value) -> bool {
    if msg["isReport"] == true {
        return true;
    }
    header_values(msg, "Content-Type").iter().any(|ct| {
        ct.split(';')
            .next()
            .unwrap_or("")
            .trim()
            .eq_ignore_ascii_case("multipart/report")
    })
}

/// True if `msg` already carries an `X-Loop:` header matching any address in
/// `own` or `targets`.
pub fn has_x_loop(msg: &Value, own: &HashSet<String>, targets: &[String]) -> bool {
    for val in header_values(msg, "X-Loop") {
        if let Some(norm) = crate::junk::normalize_address(&val) {
            if own.contains(&norm) || targets.iter().any(|t| t == &norm) {
                return true;
            }
        }
        if let Ok(addrs) = crate::provider::mime::recipients(&val) {
            for (_, addr) in addrs {
                if let Some(norm) = crate::junk::normalize_address(&addr) {
                    if own.contains(&norm) || targets.iter().any(|t| t == &norm) {
                        return true;
                    }
                }
            }
        }
    }
    false
}

/// True if `address` is empty, invalid, or a bounce/daemon sender
/// (`mailer-daemon`, `postmaster`, `bounce*`) that must never be auto-forwarded,
/// redirected, or auto-replied to (while still permitting `noreply` receipts to
/// be forwarded).
pub fn is_bounce_or_daemon_sender(address: &str) -> bool {
    let Some(norm) = crate::junk::normalize_address(address) else {
        return true;
    };
    let local = norm.split('@').next().unwrap_or("");
    let base = local.split('+').next().unwrap_or(local);
    matches!(base, "mailer-daemon" | "postmaster") || local.starts_with("bounce")
}

/// True if `address` is empty, invalid, or a standard bounce/daemon/noreply/list
/// sender that should never receive an automatic reply.
pub fn is_system_or_empty_sender(address: &str) -> bool {
    if is_bounce_or_daemon_sender(address) {
        return true;
    }
    let Some(norm) = crate::junk::normalize_address(address) else {
        return true;
    };
    let local = norm.split('@').next().unwrap_or("");
    let base = local.split('+').next().unwrap_or(local);
    matches!(
        base,
        "auto-reply"
            | "autoreply"
            | "noreply"
            | "no-reply"
            | "donotreply"
            | "do-not-reply"
            | "listserv"
            | "majordomo"
    ) || local.starts_with("owner-")
        || local.ends_with("-request")
}

/// Message arrival timestamp in Unix seconds, from `receivedDateTime` (or
/// fallback `sentDateTime`).
pub fn message_timestamp(msg: &Value) -> Option<i64> {
    for key in ["/receivedDateTime", "/sentDateTime"] {
        let raw = crate::store::val(msg, key);
        if let Ok(dt) = DateTime::parse_from_rfc3339(raw.trim()) {
            return Some(dt.timestamp());
        }
    }
    None
}

/// True if `msg` is eligible to trigger `rule`'s send actions. Automatic sync
/// only acts on mail arriving on or after `rule["activeSince"]`; an explicit
/// confirmed manual folder run overrides the arrival cutoff.
pub fn is_new_for_rule(rule: &Value, msg: &Value, confirmed_manual_run: bool) -> bool {
    if confirmed_manual_run {
        return true;
    }
    let Some(since) = rule["activeSince"].as_i64() else {
        return false;
    };
    let Some(ts) = message_timestamp(msg) else {
        return false;
    };
    ts >= since
}

/// Stable conversation identifier for once-per-conversation template replies.
pub fn conversation_key(msg: &Value) -> String {
    let conv = crate::store::val(msg, "/conversationId");
    if !conv.trim().is_empty() {
        return format!("conv:{}", conv.trim().to_lowercase());
    }
    for key in ["references", "inReplyTo"] {
        let ids = crate::store::message_ids(msg[key].as_str().unwrap_or(""));
        if let Some(root) = ids.first() {
            return format!("root:{root}");
        }
    }
    let ids = crate::store::message_ids(msg["internetMessageId"].as_str().unwrap_or(""));
    if let Some(id) = ids.first() {
        return format!("msg:{id}");
    }
    let sender = crate::junk::sender(msg);
    let subj = strip_subject_prefixes(&crate::store::val(msg, "/subject")).to_lowercase();
    format!("subj:{sender}\0{subj}")
}

/// Stable per-message deduplication key for automatic rule sends across IMAP
/// UIDVALIDITY resets, cache rebuilds, or re-synced copies. Prefers RFC 5322
/// `Message-ID` (`internetMessageId`).
pub fn message_dedupe_key(msg: &Value) -> String {
    let ids = crate::store::message_ids(msg["internetMessageId"].as_str().unwrap_or(""));
    if let Some(id) = ids.first() {
        return format!("msgid:{id}");
    }
    let sender = crate::junk::sender(msg);
    let ts = message_timestamp(msg).unwrap_or(0);
    let subj = crate::store::val(msg, "/subject").trim().to_lowercase();
    format!("fallback:{sender}\0{ts}\0{subj}")
}

fn strip_subject_prefixes(subject: &str) -> &str {
    let mut s = subject.trim();
    loop {
        let lower = s.to_ascii_lowercase();
        if let Some(rest) = lower
            .strip_prefix("re:")
            .or_else(|| lower.strip_prefix("fwd:"))
            .or_else(|| lower.strip_prefix("fw:"))
        {
            let cut = s.len() - rest.len();
            s = s[cut..].trim_start();
        } else {
            break;
        }
    }
    s
}

/// Reply target for an incoming message (`Reply-To[0]` when valid, else `From`).
pub fn reply_recipient(msg: &Value) -> Option<String> {
    if let Some(rt) = msg
        .pointer("/replyTo/0/emailAddress/address")
        .and_then(Value::as_str)
        .and_then(crate::junk::normalize_address)
    {
        return Some(rt);
    }
    crate::junk::normalize_address(&crate::store::val(msg, "/from/emailAddress/address"))
}

/// Checks rolling hourly rate limits (per-rule and per-account global).
pub fn check_rate_limit(
    rule_stamps: &[i64],
    global_stamps: &[i64],
    now: i64,
) -> RateDecision {
    let cutoff = now.saturating_sub(RATE_WINDOW_SECS);
    let recent = |stamps: &[i64]| stamps.iter().filter(|&&t| t > cutoff && t <= now + 60).count();
    if recent(rule_stamps) >= RULE_HOURLY_LIMIT {
        return RateDecision::RuleLimitReached;
    }
    if recent(global_stamps) >= GLOBAL_HOURLY_LIMIT {
        return RateDecision::GlobalLimitReached;
    }
    RateDecision::Allow
}

/// Evaluates every safety, junk/phishing/suspicious, blocked-sender, and loop
/// protection rule before a rule may send a forward, redirect, or template reply.
pub fn check_send_safety(
    action: &Value,
    rule: &Value,
    msg: &Value,
    config: &Value,
    senders: &crate::junk::Senders,
    own_addresses: &[String],
    confirmed_manual_run: bool,
) -> std::result::Result<(), SkipReason> {
    if !is_new_for_rule(rule, msg, confirmed_manual_run) {
        return Err(SkipReason::BeforeRuleActive);
    }
    // T1: pass unmodified RawSender to every block decision so hidden-char senders
    // never slip past check_send_safety.
    let raw_from = crate::junk::RawSender::from_message(msg);
    if senders.sender_is_blocked(raw_from) {
        return Err(SkipReason::BlockedSender);
    }
    let from = crate::junk::sender(msg);
    let folder = crate::store::val(msg, "/folder");
    let provider = crate::pictures::ReceivingProvider::from_account_config(config);
    let (folder_role, _) = crate::pictures::folder_role_and_source_in_config(config, &folder);
    if crate::pictures::record_is_hard_junk(msg, &folder_role, provider) {
        return Err(SkipReason::Junk);
    }
    if let Some(map) = msg.as_object() {
        let html = crate::store::val(msg, "/html");
        let mut pi = crate::pictures::policy_input_from_map(
            &crate::store::val(config, "/id"),
            map,
            (!folder_role.is_empty()).then_some(folder_role.as_str()),
            provider,
            &html,
        );
        pi.own_domain =
            crate::pictures::address_domain(&crate::store::val(config, "/email")).unwrap_or_default();
        pi.own_tenant = crate::pictures::OwnTenant::from_config(config);
        pi.trusted_auth_host =
            crate::pictures::trusted_host_name(&crate::store::val(config, "/imapHost"))
                .unwrap_or_default();
        pi.sender_blocked = senders.sender_is_blocked(raw_from);
        if crate::pictures::classify_message_policy(&pi).0 {
            return Err(SkipReason::Suspicious);
        }
    }
    if is_auto_sent_by_bareed(msg) {
        return Err(SkipReason::AutoSentByBareed);
    }

    let own: HashSet<String> = own_addresses
        .iter()
        .filter_map(|a| crate::junk::normalize_address(a))
        .collect();

    match action["type"].as_str() {
        Some("forward" | "forward as file" | "redirect") => {
            if is_auto_forwarded_or_replied(msg) {
                return Err(SkipReason::AutoSubmitted);
            }
            if is_null_return_path(msg)
                || is_report_message(msg)
                || is_bounce_or_daemon_sender(&from)
            {
                return Err(SkipReason::SystemOrEmptySender);
            }
            let targets = match parse_target_addresses(
                action["value"].as_str().unwrap_or(""),
                own_addresses,
            ) {
                Ok(t) => t,
                Err(_) => return Err(SkipReason::SelfRecipient),
            };
            if !from.is_empty() && own.contains(&from) {
                return Err(SkipReason::SelfRecipient);
            }
            if !from.is_empty() && targets.iter().any(|t| t == &from) {
                return Err(SkipReason::SenderIsTarget);
            }
            if has_x_loop(msg, &own, &targets) {
                return Err(SkipReason::SenderIsTarget);
            }
            for resent in header_values(msg, "Resent-From") {
                if let Ok(addrs) = crate::provider::mime::recipients(&resent) {
                    for (_, addr) in addrs {
                        if let Some(norm) = crate::junk::normalize_address(&addr) {
                            if own.contains(&norm) || targets.iter().any(|t| t == &norm) {
                                return Err(SkipReason::SenderIsTarget);
                            }
                        }
                    }
                }
            }
            // Fail closed when loop/list/bounce headers have never been inspected.
            if msg["loopHeaders"].as_u64() != Some(LOOP_HEADERS_VERSION) {
                return Err(SkipReason::MissingLoopHeaders);
            }
            Ok(())
        }
        Some("reply") => {
            if is_auto_submitted(msg) {
                return Err(SkipReason::AutoSubmitted);
            }
            if is_bulk_or_list_for_reply(msg) {
                return Err(SkipReason::MailingListOrBulk);
            }
            if is_null_return_path(msg) || is_report_message(msg) {
                return Err(SkipReason::SystemOrEmptySender);
            }
            let Some(target) = reply_recipient(msg) else {
                return Err(SkipReason::SystemOrEmptySender);
            };
            if is_system_or_empty_sender(&target) {
                return Err(SkipReason::SystemOrEmptySender);
            }
            if own.contains(&target) || (!from.is_empty() && own.contains(&from)) {
                return Err(SkipReason::SelfRecipient);
            }
            if has_x_loop(msg, &own, &[]) {
                return Err(SkipReason::SenderIsTarget);
            }
            if senders.is_blocked(&target) {
                return Err(SkipReason::BlockedSender);
            }
            // Fail closed when loop/list/bounce headers have never been inspected.
            if msg["loopHeaders"].as_u64() != Some(LOOP_HEADERS_VERSION) {
                return Err(SkipReason::MissingLoopHeaders);
            }
            Ok(())
        }
        _ => Ok(()),
    }
}

/// Subject line for a forwarded message, avoiding duplicate `Fwd:` prefixes.
pub fn forward_subject(original: &str) -> String {
    let clean = crate::bidi::strip_bidi_controls(original)
        .replace(['\r', '\n'], " ")
        .trim()
        .to_owned();
    let lower = clean.to_ascii_lowercase();
    if lower.starts_with("fwd:") || lower.starts_with("fw:") {
        clean
    } else if clean.is_empty() {
        "Fwd:".to_owned()
    } else {
        format!("Fwd: {clean}")
    }
}

/// Subject line for a template reply, using the template's subject if present
/// or `Re: <original>` otherwise.
pub fn reply_subject(template_subject: &str, original: &str) -> String {
    let custom = crate::bidi::strip_bidi_controls(template_subject)
        .replace(['\r', '\n'], " ")
        .trim()
        .to_owned();
    if !custom.is_empty() {
        return custom;
    }
    let clean = crate::bidi::strip_bidi_controls(original)
        .replace(['\r', '\n'], " ")
        .trim()
        .to_owned();
    let lower = clean.to_ascii_lowercase();
    if lower.starts_with("re:") {
        clean
    } else if clean.is_empty() {
        "Re:".to_owned()
    } else {
        format!("Re: {clean}")
    }
}

/// Builds a draft queued through the normal outbox/sent-items path for a
/// `forward` rule action (original quoted + attachments preserved).
pub fn build_forward_draft(
    original: &Value,
    targets: &[String],
    rule_id: &str,
    rule_name: &str,
    now: i64,
) -> Value {
    let from_name = crate::store::val(original, "/from/emailAddress/name");
    let from_addr = crate::store::val(original, "/from/emailAddress/address");
    let from_line = if from_name.trim().is_empty() {
        from_addr
    } else {
        format!("{} <{}>", from_name.trim(), from_addr)
    };
    let to_line = original["toRecipients"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|r| r.pointer("/emailAddress/address").and_then(Value::as_str))
        .collect::<Vec<_>>()
        .join(", ");
    let date_line = crate::store::val(original, "/receivedDateTime");
    let orig_subject = crate::store::val(original, "/subject");
    let mut header_lines = vec!["---------- Forwarded message ----------".to_owned()];
    if !from_line.trim().is_empty() {
        header_lines.push(format!("From: {}", from_line.trim()));
    }
    if !date_line.trim().is_empty() {
        header_lines.push(format!("Date: {}", date_line.trim()));
    }
    header_lines.push(format!("Subject: {orig_subject}"));
    if !to_line.trim().is_empty() {
        header_lines.push(format!("To: {to_line}"));
    }
    let intro = header_lines.join("\n");
    json!({
        "to": targets.join(", "),
        "cc": "",
        "bcc": "",
        "subject": forward_subject(&orig_subject),
        "editorText": intro,
        "body": intro,
        "forwardSource": original["id"],
        "quoted": true,
        "sendAt": now,
        "autoSubmitted": "auto-forwarded",
        "bareedAuto": "rule-forward",
        "ruleSend": true,
        "ruleId": rule_id,
        "ruleName": rule_name,
        "ruleAction": "forward",
        "ruleSource": original["id"],
    })
}

/// Prepends RFC 5322 §3.6.6 `Resent-*` headers and Bareed's loop-prevention
/// headers above `raw_original` without modifying any original header,
/// `DKIM-Signature`, `ARC-*`, or body byte.
pub fn build_resent_raw(
    raw_original: &[u8],
    account_email: &str,
    targets: &[String],
    now: DateTime<Utc>,
) -> crate::Result<Vec<u8>> {
    let from = crate::junk::normalize_address(account_email)
        .ok_or_else(|| crate::i18n::tr("Account address is missing."))?;
    if targets.is_empty()
        || from.contains(['\r', '\n'])
        || targets.iter().any(|t| t.contains(['\r', '\n']))
    {
        return Err(crate::i18n::tr("Check the recipient addresses.").into());
    }
    let msg_id = format!("<{}@bareed.local>", uuid::Uuid::new_v4().simple());
    let prefix = format!(
        "Resent-From: {from}\r\n\
         Resent-To: {}\r\n\
         Resent-Date: {}\r\n\
         Resent-Message-ID: {msg_id}\r\n\
         Auto-Submitted: auto-forwarded\r\n\
         {BAREED_AUTO_HEADER}: rule-redirect\r\n",
        targets.join(", "),
        now.to_rfc2822(),
    );
    let cleaned = strip_bcc_headers(raw_original);
    let mut out = Vec::with_capacity(prefix.len() + cleaned.len());
    out.extend_from_slice(prefix.as_bytes());
    out.extend_from_slice(&cleaned);
    Ok(out)
}

/// Builds a draft queued through the normal outbox/sent-items path for a true
/// RFC 5322 `Resent-*` redirect over SMTP.
pub fn build_redirect_resent_draft(
    raw_resent: &[u8],
    original: &Value,
    targets: &[String],
    rule_id: &str,
    rule_name: &str,
    now: i64,
) -> Value {
    json!({
        "to": targets.join(", "),
        "cc": "",
        "bcc": "",
        "subject": crate::store::val(original, "/subject").replace(['\r', '\n'], " "),
        "body": crate::store::val(original, "/body/content"),
        "rawMime": base64::engine::general_purpose::STANDARD.encode(raw_resent),
        "sendAt": now,
        "autoSubmitted": "auto-forwarded",
        "bareedAuto": "rule-redirect",
        "ruleSend": true,
        "ruleId": rule_id,
        "ruleName": rule_name,
        "ruleAction": "redirect",
        "ruleSource": original["id"],
    })
}

/// Builds a draft queued through the normal outbox/sent-items path for the
/// forward-as-attachment redirect fallback (original `.eml` attached untouched).
pub fn build_redirect_attachment_draft(
    raw_eml: &[u8],
    original: &Value,
    targets: &[String],
    rule_id: &str,
    rule_name: &str,
    now: i64,
) -> Value {
    let orig_subject = crate::store::val(original, "/subject");
    let note = crate::i18n::tr("Redirected message attached.");
    json!({
        "to": targets.join(", "),
        "cc": "",
        "bcc": "",
        "subject": forward_subject(&orig_subject),
        "editorText": note,
        "body": note,
        "attachments": [{
            "name": "Original message.eml",
            "fileId": "original-eml",
            "contentType": "message/rfc822",
            "contentBytes": base64::engine::general_purpose::STANDARD.encode(raw_eml),
        }],
        "sendAt": now,
        "autoSubmitted": "auto-forwarded",
        "bareedAuto": "rule-redirect",
        "ruleSend": true,
        "ruleId": rule_id,
        "ruleName": rule_name,
        "ruleAction": "redirect",
        "ruleSource": original["id"],
    })
}

/// Builds a draft queued through the normal outbox/sent-items path for a
/// `reply` with a saved template action.
pub fn build_reply_draft(
    original: &Value,
    template: &Value,
    rule_id: &str,
    rule_name: &str,
    now: i64,
) -> crate::Result<Value> {
    let target = reply_recipient(original)
        .ok_or_else(|| crate::i18n::tr("This message has no sender address to reply to."))?;
    let tmpl_body = crate::store::val(template, "/body");
    if tmpl_body.trim().is_empty() {
        return Err(crate::i18n::tr("The reply template is empty.").into());
    }
    let tmpl_subject = crate::store::val(template, "/subject");
    let orig_subject = crate::store::val(original, "/subject");
    let msg_id = crate::store::val(original, "/internetMessageId");
    let refs = format!("{} {}", crate::store::val(original, "/references"), msg_id);
    Ok(json!({
        "to": target,
        "cc": "",
        "bcc": "",
        "subject": reply_subject(&tmpl_subject, &orig_subject),
        "editorText": tmpl_body,
        "body": tmpl_body,
        "inReplyTo": msg_id,
        "references": refs.trim(),
        "sendAt": now,
        "autoSubmitted": "auto-replied",
        "bareedAuto": "rule-reply",
        "ruleSend": true,
        "ruleId": rule_id,
        "ruleName": rule_name,
        "ruleAction": "reply",
        "ruleSource": original["id"],
    }))
}

/// Human-readable summary of one Bareed rule action, used by the reading pane
/// (`local_when_do`), rules list preview (`rule_line`), and plain text fallback.
pub fn format_action_summary(action: &Value) -> String {
    let value = action["value"].as_str().unwrap_or("").trim();
    match action["type"].as_str() {
        Some("move") if action["purgeAfterMove"] == true => {
            crate::i18n::tr_str("permanently delete")
        }
        Some("forward as file") => format!(
            "{} {}",
            crate::i18n::tr("forward as file"),
            format_address_list(value)
        ),
        Some("forward") => {
            let addrs = format_address_list(value);
            crate::i18n::tr1("Forward to {}", &addrs)
        }
        Some("redirect") => {
            let addrs = format_address_list(value);
            crate::i18n::tr1("Redirect to {}", &addrs)
        }
        Some("reply") => {
            let label = action["templateName"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .unwrap_or(value);
            crate::i18n::tr1("Reply with template: {}", &crate::bidi::safe_identity(label))
        }
        _ => ["type", "value"]
            .into_iter()
            .filter_map(|k| {
                let text = action[k].as_str()?;
                Some(if k == "value" { text.to_owned() } else { crate::i18n::tr_str(text) })
            })
            .collect::<Vec<_>>()
            .join(" "),
    }
}

fn format_address_list(raw: &str) -> String {
    let parts: Vec<String> = raw
        .split([',', ';'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(crate::bidi::safe_address)
        .collect();
    if parts.is_empty() {
        crate::bidi::safe_address(raw)
    } else {
        parts.join(", ")
    }
}

/// Localized explanation shown in the Rules reading pane when a rule has been
/// automatically paused for hitting a send rate limit.
pub fn paused_explanation(rule: &Value) -> String {
    match rule["pausedReason"].as_str() {
        Some("global-limit") => crate::i18n::tr1(
            "This rule is paused because this account reached the hourly rule send limit ({} sends/hour). Resume, toggle, or edit it to run again.",
            &GLOBAL_HOURLY_LIMIT,
        ),
        _ => crate::i18n::tr1(
            "This rule is paused because it reached its hourly send limit ({} sends/hour). Resume, toggle, or edit it to run again.",
            &RULE_HOURLY_LIMIT,
        ),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mark_ran_tolerates_non_object_message() {
        let rule = json!({"id":"r1","activeSince":5});
        for bad in [json!("text"), json!(7), json!([1]), Value::Null] {
            let mut msg = bad.clone();
            mark_ran(&rule, &mut msg);
            assert_eq!(msg, bad);
        }
        let mut msg = json!({"id":"m1"});
        mark_ran(&rule, &mut msg);
        assert!(already_ran(&rule, &msg));
    }

    fn account_cfg(provider: &str) -> Value {
        json!({
            "id": "a",
            "provider": provider,
            "email": "me@example.test",
            "folders": [
                {"id": "INBOX", "name": "Inbox", "role": "inbox"},
                {"id": "Junk", "name": "Junk", "role": "junk"}
            ]
        })
    }

    fn clean_msg(ts: &str) -> Value {
        json!({
            "id": "m1",
            "folder": "INBOX",
            "subject": "Invoice 42",
            "receivedDateTime": ts,
            "internetMessageId": "<m1@sender.test>",
            "conversationId": "conv-1",
            "from": {"emailAddress": {"name": "Alice", "address": "alice@sender.test"}},
            "toRecipients": [{"emailAddress": {"address": "me@example.test"}}],
            "body": {"content": "Please see invoice 42."},
            "html": "<p>Please see invoice 42.</p>",
            "hasAttachments": false,
            "attachments": [],
            "loopHeaders": LOOP_HEADERS_VERSION
        })
    }

    fn fwd_rule(since: i64, to: &str) -> Value {
        json!({
            "id": "r1",
            "name": "Forward invoices",
            "enabled": true,
            "activeSince": since,
            "mode": "all",
            "stop": false,
            "conditions": [{"field": "subject", "op": "contains", "value": "invoice"}],
            "exceptions": [],
            "actions": [{"type": "forward", "value": to}]
        })
    }

    #[test]
    fn target_address_validation_rejects_bad_and_self_addresses() {
        let own = vec!["me@example.test".to_owned(), "alias@example.test".to_owned()];
        assert_eq!(
            parse_target_addresses("Bob <BOB@work.test>, carol@work.test; bob@work.test", &own).unwrap(),
            vec!["bob@work.test", "carol@work.test"]
        );
        assert!(parse_target_addresses("", &own).is_err());
        assert!(parse_target_addresses("not-an-address", &own).is_err());
        assert!(parse_target_addresses("bob@work.test\r\nBcc: evil@x.test", &own).is_err());
        assert!(parse_target_addresses("ME@example.test", &own).is_err());
        assert!(parse_target_addresses("bob@work.test, alias@example.test", &own).is_err());
    }

    #[test]
    fn safety_blocks_junk_phishing_suspicious_and_blocked_senders() {
        let cfg = account_cfg("imap");
        let own = vec!["me@example.test".to_owned()];
        let since = 1_700_000_000;
        let ts = DateTime::from_timestamp(since + 60, 0).unwrap().to_rfc3339();
        let rule = fwd_rule(since, "dest@work.test");
        let action = &rule["actions"][0];
        let senders = crate::junk::Senders::default();

        // Clean new mail is allowed.
        let msg = clean_msg(&ts);
        assert_eq!(
            check_send_safety(action, &rule, &msg, &cfg, &senders, &own, false),
            Ok(())
        );

        // Blocked sender is refused.
        let blocked = crate::junk::Senders {
            blocked: vec!["alice@sender.test".into()],
            safe: vec![],
            ..Default::default()
        };
        assert_eq!(
            check_send_safety(action, &rule, &msg, &cfg, &blocked, &own, false),
            Err(SkipReason::BlockedSender)
        );

        // Junk folder or isJunk flag is refused.
        let mut junk_msg = msg.clone();
        junk_msg["folder"] = json!("Junk");
        assert_eq!(
            check_send_safety(action, &rule, &junk_msg, &cfg, &senders, &own, false),
            Err(SkipReason::Junk)
        );
        let mut flagged_junk = msg.clone();
        flagged_junk["isJunk"] = json!(true);
        assert_eq!(
            check_send_safety(action, &rule, &flagged_junk, &cfg, &senders, &own, false),
            Err(SkipReason::Junk)
        );

        // Display-name impersonation (phishing) is refused as suspicious.
        let mut phish = msg.clone();
        phish["from"] = json!({"emailAddress": {"name": "ceo@paypal.com", "address": "spoof@evil.test"}});
        assert_eq!(
            check_send_safety(action, &rule, &phish, &cfg, &senders, &own, false),
            Err(SkipReason::Suspicious)
        );

        // Provider spam flag (X-Spam-Flag: YES / Exchange SCL >= 5) is refused.
        let mut spam = msg.clone();
        spam["spamFlag"] = json!("YES");
        assert_eq!(
            check_send_safety(action, &rule, &spam, &cfg, &senders, &own, false),
            Err(SkipReason::Suspicious)
        );
        let mut scl = msg.clone();
        scl["exchangeScl"] = json!(6);
        assert_eq!(
            check_send_safety(action, &rule, &scl, &cfg, &senders, &own, false),
            Err(SkipReason::Suspicious)
        );
    }

    #[test]
    fn loop_protection_blocks_bareed_auto_submitted_lists_and_target_sender() {
        let cfg = account_cfg("imap");
        let own = vec!["me@example.test".to_owned()];
        let since = 1_700_000_000;
        let ts = DateTime::from_timestamp(since + 60, 0).unwrap().to_rfc3339();
        let senders = crate::junk::Senders::default();
        let rule = fwd_rule(since, "dest@work.test");
        let fwd = &rule["actions"][0];
        let reply = json!({"type": "reply", "value": "t1"});

        // Auto-sent by Bareed (via header or projected field).
        let mut auto_bareed = clean_msg(&ts);
        auto_bareed["ruleHeaders"] = json!([["X-Bareed-Auto", "rule-forward"]]);
        assert_eq!(
            check_send_safety(fwd, &rule, &auto_bareed, &cfg, &senders, &own, false),
            Err(SkipReason::AutoSentByBareed)
        );
        assert_eq!(
            check_send_safety(&reply, &rule, &auto_bareed, &cfg, &senders, &own, false),
            Err(SkipReason::AutoSentByBareed)
        );

        // Auto-Submitted: auto-generated (e.g. receipts/invoices) is allowed for
        // forward/redirect, but blocked for replies. auto-replied and
        // auto-forwarded are blocked for all send actions; Auto-Submitted: no allows.
        let redir = json!({"type": "redirect", "value": "dest@work.test"});
        let mut auto_sub = clean_msg(&ts);
        auto_sub["autoSubmitted"] = json!("auto-generated");
        assert_eq!(
            check_send_safety(fwd, &rule, &auto_sub, &cfg, &senders, &own, false),
            Ok(())
        );
        assert_eq!(
            check_send_safety(&redir, &rule, &auto_sub, &cfg, &senders, &own, false),
            Ok(())
        );
        assert_eq!(
            check_send_safety(&reply, &rule, &auto_sub, &cfg, &senders, &own, false),
            Err(SkipReason::AutoSubmitted)
        );
        for blocked_val in ["auto-replied", "auto-forwarded"] {
            auto_sub["autoSubmitted"] = json!(blocked_val);
            assert_eq!(
                check_send_safety(fwd, &rule, &auto_sub, &cfg, &senders, &own, false),
                Err(SkipReason::AutoSubmitted),
                "forward must block {blocked_val}"
            );
            assert_eq!(
                check_send_safety(&redir, &rule, &auto_sub, &cfg, &senders, &own, false),
                Err(SkipReason::AutoSubmitted),
                "redirect must block {blocked_val}"
            );
            assert_eq!(
                check_send_safety(&reply, &rule, &auto_sub, &cfg, &senders, &own, false),
                Err(SkipReason::AutoSubmitted),
                "reply must block {blocked_val}"
            );
        }
        auto_sub["autoSubmitted"] = json!("no");
        assert_eq!(
            check_send_safety(fwd, &rule, &auto_sub, &cfg, &senders, &own, false),
            Ok(())
        );
        assert_eq!(
            check_send_safety(&reply, &rule, &auto_sub, &cfg, &senders, &own, false),
            Ok(())
        );

        // List-Id and Precedence bulk/list/junk block reply (still allow user-configured forward).
        let mut list_msg = clean_msg(&ts);
        list_msg["listId"] = json!(true);
        assert_eq!(
            check_send_safety(&reply, &rule, &list_msg, &cfg, &senders, &own, false),
            Err(SkipReason::MailingListOrBulk)
        );
        for prec in ["bulk", "list", "junk"] {
            let mut bulk = clean_msg(&ts);
            bulk["precedence"] = json!(prec);
            assert_eq!(
                check_send_safety(&reply, &rule, &bulk, &cfg, &senders, &own, false),
                Err(SkipReason::MailingListOrBulk),
                "precedence={prec}"
            );
        }

        // Mail coming from the target address is never forwarded back to it.
        let mut from_target = clean_msg(&ts);
        from_target["from"] = json!({"emailAddress": {"address": "dest@work.test"}});
        assert_eq!(
            check_send_safety(fwd, &rule, &from_target, &cfg, &senders, &own, false),
            Err(SkipReason::SenderIsTarget)
        );

        // Mail with Resent-From matching own account or target is refused.
        let mut resent = clean_msg(&ts);
        resent["ruleHeaders"] = json!([["Resent-From", "me@example.test"]]);
        assert_eq!(
            check_send_safety(fwd, &rule, &resent, &cfg, &senders, &own, false),
            Err(SkipReason::SenderIsTarget)
        );

        // Self-sender is never replied to.
        let mut from_self = clean_msg(&ts);
        from_self["from"] = json!({"emailAddress": {"address": "me@example.test"}});
        assert_eq!(
            check_send_safety(&reply, &rule, &from_self, &cfg, &senders, &own, false),
            Err(SkipReason::SelfRecipient)
        );
    }

    #[test]
    fn only_new_mail_after_active_since_triggers_automatic_sends() {
        let cfg = account_cfg("imap");
        let own = vec!["me@example.test".to_owned()];
        let senders = crate::junk::Senders::default();
        let since = 1_700_000_000;
        let rule = fwd_rule(since, "dest@work.test");
        let fwd = &rule["actions"][0];

        let older = clean_msg(&DateTime::from_timestamp(since - 1, 0).unwrap().to_rfc3339());
        assert_eq!(
            check_send_safety(fwd, &rule, &older, &cfg, &senders, &own, false),
            Err(SkipReason::BeforeRuleActive)
        );
        // Explicit confirmed manual run overrides the arrival cutoff.
        assert_eq!(
            check_send_safety(fwd, &rule, &older, &cfg, &senders, &own, true),
            Ok(())
        );
        // Rule missing activeSince fails closed on automatic sync.
        let mut no_since = rule.clone();
        no_since.as_object_mut().unwrap().remove("activeSince");
        let newer = clean_msg(&DateTime::from_timestamp(since + 10, 0).unwrap().to_rfc3339());
        assert_eq!(
            check_send_safety(fwd, &no_since, &newer, &cfg, &senders, &own, false),
            Err(SkipReason::BeforeRuleActive)
        );
    }

    #[test]
    fn rate_limits_enforce_per_rule_and_global_hourly_caps() {
        let now = 1_700_010_000;
        let old = vec![now - RATE_WINDOW_SECS - 10; RULE_HOURLY_LIMIT + 5];
        assert_eq!(check_rate_limit(&old, &old, now), RateDecision::Allow);

        let full_rule: Vec<i64> = (0..RULE_HOURLY_LIMIT).map(|i| now - i as i64).collect();
        assert_eq!(
            check_rate_limit(&full_rule, &full_rule, now),
            RateDecision::RuleLimitReached
        );

        let small_rule = vec![now - 5];
        let full_global: Vec<i64> = (0..GLOBAL_HOURLY_LIMIT).map(|i| now - i as i64).collect();
        assert_eq!(
            check_rate_limit(&small_rule, &full_global, now),
            RateDecision::GlobalLimitReached
        );
    }

    #[test]
    fn resent_redirect_prepends_headers_and_leaves_dkim_arc_and_body_verbatim() {
        let original = b"ARC-Seal: i=1; a=rsa-sha256; d=relay.test; b=arcseal==\r\n\
DKIM-Signature: v=1; a=rsa-sha256; d=sender.test; s=k1; h=from:to:subject; bh=abc=; b=sig==\r\n\
From: Alice <alice@sender.test>\r\n\
To: me@example.test\r\n\
Subject: Contract\r\n\
\r\n\
Signed body bytes.\r\n";
        let now = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let resent = build_resent_raw(
            original,
            "me@example.test",
            &["dest@work.test".to_owned()],
            now,
        )
        .unwrap();
        assert!(
            resent.ends_with(original),
            "original headers, DKIM-Signature, ARC-Seal, and body bytes must remain byte-for-byte untouched"
        );
        let head = std::str::from_utf8(&resent[..resent.len() - original.len()]).unwrap();
        assert!(head.contains("Resent-From: me@example.test\r\n"));
        assert!(head.contains("Resent-To: dest@work.test\r\n"));
        assert!(head.contains("Resent-Date: "));
        assert!(head.contains("Resent-Message-ID: <"));
        assert!(head.contains("Auto-Submitted: auto-forwarded\r\n"));
        assert!(head.contains("X-Bareed-Auto: rule-redirect\r\n"));
    }

    #[test]
    fn redirect_mode_matches_provider_capabilities() {
        assert_eq!(redirect_mode(&account_cfg("imap")), RedirectMode::Resent);
        assert_eq!(
            redirect_mode(&account_cfg("proton")),
            RedirectMode::ForwardAsAttachment
        );
        assert_eq!(
            redirect_mode(&account_cfg("sample")),
            RedirectMode::ForwardAsAttachment
        );
        assert_eq!(
            redirect_mode(&account_cfg("outlook")),
            RedirectMode::ForwardAsAttachment
        );
        assert_eq!(
            redirect_mode(&account_cfg("proton-native")),
            RedirectMode::ForwardAsAttachment
        );
        let gmail = json!({"provider": "imap", "google": true, "smtpHost": "smtp.gmail.com"});
        assert_eq!(redirect_mode(&gmail), RedirectMode::ForwardAsAttachment);
        let gmail_app_pw = json!({"provider": "imap", "smtpHost": "smtp.gmail.com"});
        assert_eq!(
            redirect_mode(&gmail_app_pw),
            RedirectMode::ForwardAsAttachment
        );
        // Proton Bridge detection via loopback host + Bridge ports, bridge flag, or banner.
        let bridge_ports = json!({"provider": "imap", "imapHost": "127.0.0.1", "imapPort": 1143, "smtpHost": "127.0.0.1", "smtpPort": 1025});
        assert!(is_proton_bridge_config(&bridge_ports));
        assert_eq!(redirect_mode(&bridge_ports), RedirectMode::ForwardAsAttachment);
        let bridge_flag = json!({"provider": "imap", "bridge": true, "imapHost": "mail.example.test"});
        assert!(is_proton_bridge_config(&bridge_flag));
        assert_eq!(redirect_mode(&bridge_flag), RedirectMode::ForwardAsAttachment);
        let bridge_banner = json!({"provider": "imap", "imapHost": "localhost", "imapPort": 9999, "imapBanner": "* OK Proton Mail Bridge"});
        assert!(is_proton_bridge_config(&bridge_banner));
        assert_eq!(redirect_mode(&bridge_banner), RedirectMode::ForwardAsAttachment);
        let normal_imap = json!({"provider": "imap", "imapHost": "imap.fastmail.com", "imapPort": 993, "smtpHost": "smtp.fastmail.com", "smtpPort": 465});
        assert!(!is_proton_bridge_config(&normal_imap));
        assert_eq!(redirect_mode(&normal_imap), RedirectMode::Resent);
    }

    #[test]
    fn missing_loop_headers_fails_closed_and_own_from_is_refused() {
        let cfg = account_cfg("imap");
        let own = vec!["me@example.test".to_owned(), "alias@example.test".to_owned()];
        let senders = crate::junk::Senders::default();
        let since = 1_700_000_000;
        let ts = DateTime::from_timestamp(since + 60, 0).unwrap().to_rfc3339();
        let rule = fwd_rule(since, "dest@work.test");
        let fwd = &rule["actions"][0];
        let redir = json!({"type": "redirect", "value": "dest@work.test"});
        let reply = json!({"type": "reply", "value": "t1"});

        let mut no_marker = clean_msg(&ts);
        no_marker.as_object_mut().unwrap().remove("loopHeaders");
        for act in [fwd, &redir, &reply] {
            assert_eq!(
                check_send_safety(act, &rule, &no_marker, &cfg, &senders, &own, false),
                Err(SkipReason::MissingLoopHeaders)
            );
        }

        // Own address or alias in From is refused for forward and redirect as well as reply.
        for addr in ["me@example.test", "alias@example.test"] {
            let mut self_from = clean_msg(&ts);
            self_from["from"] = json!({"emailAddress": {"address": addr}});
            assert_eq!(
                check_send_safety(fwd, &rule, &self_from, &cfg, &senders, &own, false),
                Err(SkipReason::SelfRecipient)
            );
            assert_eq!(
                check_send_safety(&redir, &rule, &self_from, &cfg, &senders, &own, false),
                Err(SkipReason::SelfRecipient)
            );
        }
    }

    #[test]
    fn strip_bcc_headers_removes_single_and_folded_bcc_without_touching_dkim_or_body() {
        let raw = b"DKIM-Signature: v=1; a=rsa-sha256; d=firm.test; b=sig==\r\n\
From: alice@firm.test\r\n\
To: me@example.test\r\n\
Bcc: secret1@hidden.test,\r\n\
\tsecret2@hidden.test\r\n\
Subject: Confidential\r\n\
bcc: secret3@hidden.test\r\n\
\r\n\
Bcc: keep-this-body-line@example.test\r\n";
        let stripped = strip_bcc_headers(raw);
        let text = String::from_utf8(stripped).unwrap();
        assert!(!text.contains("secret1@hidden.test"), "{text}");
        assert!(!text.contains("secret2@hidden.test"), "{text}");
        assert!(!text.contains("secret3@hidden.test"), "{text}");
        assert!(text.contains("DKIM-Signature: v=1; a=rsa-sha256; d=firm.test; b=sig==\r\n"));
        assert!(text.contains("From: alice@firm.test\r\n"));
        assert!(text.contains("Subject: Confidential\r\n"));
        assert!(text.ends_with("\r\n\r\nBcc: keep-this-body-line@example.test\r\n"));
    }

    #[test]
    fn paused_rule_still_matches_runs_non_send_actions_and_honours_stop() {
        let mut first = fwd_rule(1_700_000_000, "dest@work.test");
        first["paused"] = json!(true);
        first["stop"] = json!(true);
        first["actions"] = json!([
            {"type": "mark read"},
            {"type": "forward", "value": "dest@work.test"}
        ]);
        let mut second = fwd_rule(1_700_000_000, "other@work.test");
        second["id"] = json!("r2");
        second["actions"] = json!([
            {"type": "flag"},
            {"type": "forward", "value": "other@work.test"}
        ]);
        let msg = clean_msg("2026-12-20T08:00:00Z");
        let pair1 = [first.clone(), second.clone()];
        let matched = matched_rules(&pair1, &msg);
        assert_eq!(matched.len(), 1, "paused rule with stop:true must stop later rules");
        assert_eq!(matched[0].actions, vec![json!({"type": "mark read"})]);

        // Even a send-only paused rule with stop:true drops its send action and stops later rules.
        let mut send_only = fwd_rule(1_700_000_000, "dest@work.test");
        send_only["paused"] = json!(true);
        send_only["stop"] = json!(true);
        let pair2 = [send_only, second];
        let matched2 = matched_rules(&pair2, &msg);
        assert_eq!(matched2.len(), 1);
        assert!(matched2[0].actions.is_empty());
    }

    #[test]
    fn system_senders_and_null_return_path_are_blocked_for_replies() {
        for addr in [
            "",
            "mailer-daemon@mx.test",
            "postmaster@mx.test",
            "noreply@shop.test",
            "no-reply@shop.test",
            "donotreply@bank.test",
            "do-not-reply@bank.test",
            "noreply+receipts@shop.test",
            "bounce@mail.test",
            "bounces-123@mail.test",
            "owner-announce@lists.test",
            "team-request@lists.test",
            "listserv@uni.test",
            "majordomo@org.test",
        ] {
            assert!(is_system_or_empty_sender(addr), "expected system sender: {addr}");
        }
        assert!(!is_system_or_empty_sender("alice@client.test"));
        assert!(!is_system_or_empty_sender("request@client.test"));

        let cfg = account_cfg("imap");
        let own = vec!["me@example.test".to_owned()];
        let senders = crate::junk::Senders::default();
        let since = 1_700_000_000;
        let ts = DateTime::from_timestamp(since + 60, 0).unwrap().to_rfc3339();
        let rule = fwd_rule(since, "dest@work.test");
        let reply = json!({"type": "reply", "value": "t1"});

        let mut null_rp = clean_msg(&ts);
        null_rp["returnPath"] = json!("<>");
        assert!(is_null_return_path(&null_rp));
        assert_eq!(
            check_send_safety(&reply, &rule, &null_rp, &cfg, &senders, &own, false),
            Err(SkipReason::SystemOrEmptySender)
        );
        // Header form in ruleHeaders is caught as well.
        let mut null_rp_hdr = clean_msg(&ts);
        null_rp_hdr["ruleHeaders"] = json!([["Return-Path", "<>"]]);
        assert_eq!(
            check_send_safety(&reply, &rule, &null_rp_hdr, &cfg, &senders, &own, false),
            Err(SkipReason::SystemOrEmptySender)
        );
    }

    #[test]
    fn external_target_addresses_detects_domains_outside_account_and_aliases() {
        let own = vec!["me@company.test".to_owned(), "sales@alias.test".to_owned()];
        let org = vec!["corp.test".to_owned()];
        let targets = vec![
            "bob@company.test".to_owned(),
            "carol@alias.test".to_owned(),
            "dan@corp.test".to_owned(),
            "ext@outside.test".to_owned(),
        ];
        assert_eq!(
            external_target_addresses(&targets, &own, &org),
            vec!["ext@outside.test".to_owned()]
        );
    }

    #[test]
    fn conversation_key_prefers_conversation_id_then_root_reference_then_message_id() {
        assert_eq!(
            conversation_key(&json!({"conversationId": "ABC-1", "internetMessageId": "<m@x>"})),
            "conv:abc-1"
        );
        assert_eq!(
            conversation_key(&json!({"references": "<root@x> <mid@x>", "internetMessageId": "<m@x>"})),
            "root:root@x"
        );
        assert_eq!(
            conversation_key(&json!({"internetMessageId": "<m@x>"})),
            "msg:m@x"
        );
        assert_eq!(
            conversation_key(&json!({"subject": "Re: Fwd: Hello", "from": {"emailAddress": {"address": "a@b.test"}}})),
            "subj:a@b.test\0hello"
        );
    }

    #[test]
    fn bounce_with_null_return_path_daemon_sender_report_or_x_loop_is_not_forwarded_or_redirected() {
        let cfg = account_cfg("imap");
        let own = vec!["me@example.test".to_owned()];
        let senders = crate::junk::Senders::default();
        let since = 1_700_000_000;
        let ts = DateTime::from_timestamp(since + 60, 0).unwrap().to_rfc3339();
        let rule = fwd_rule(since, "dest@work.test");
        let fwd = json!({"type": "forward", "value": "dest@work.test"});
        let redir = json!({"type": "redirect", "value": "dest@work.test"});
        let reply = json!({"type": "reply", "value": "t1"});

        // Bounce with Return-Path: <> and NO Auto-Submitted header is neither forwarded nor redirected.
        let mut bounce = clean_msg(&ts);
        bounce["subject"] = json!("Undeliverable: Fwd: invoice 42");
        apply_loop_headers(&mut bounce, [("Return-Path", "<>")]);
        for act in [&fwd, &redir, &reply] {
            assert_eq!(
                check_send_safety(act, &rule, &bounce, &cfg, &senders, &own, false),
                Err(SkipReason::SystemOrEmptySender),
                "null Return-Path bounce must be blocked for {act}"
            );
        }

        // MAILER-DAEMON / postmaster / bounce* senders are blocked for forward and redirect.
        for addr in [
            "MAILER-DAEMON@exchange.test",
            "postmaster@corp.test",
            "bounces+123@relay.test",
        ] {
            let mut m = clean_msg(&ts);
            m["from"]["emailAddress"]["address"] = json!(addr);
            for act in [&fwd, &redir] {
                assert_eq!(
                    check_send_safety(act, &rule, &m, &cfg, &senders, &own, false),
                    Err(SkipReason::SystemOrEmptySender),
                    "bounce/daemon sender {addr} must be blocked for {act}"
                );
            }
        }

        // Ordinary noreply receipts/invoices are still allowed for forward/redirect (blocked for reply).
        let mut receipt = clean_msg(&ts);
        receipt["from"]["emailAddress"]["address"] = json!("no-reply@billing.test");
        assert_eq!(
            check_send_safety(&fwd, &rule, &receipt, &cfg, &senders, &own, false),
            Ok(())
        );
        assert_eq!(
            check_send_safety(&redir, &rule, &receipt, &cfg, &senders, &own, false),
            Ok(())
        );
        assert_eq!(
            check_send_safety(&reply, &rule, &receipt, &cfg, &senders, &own, false),
            Err(SkipReason::SystemOrEmptySender)
        );

        // DSN/MDN (Content-Type: multipart/report) is blocked for forward, redirect, and reply.
        let mut dsn = clean_msg(&ts);
        apply_loop_headers(
            &mut dsn,
            [("Content-Type", "multipart/report; report-type=delivery-status; boundary=abc")],
        );
        assert_eq!(dsn["isReport"], true);
        for act in [&fwd, &redir, &reply] {
            assert_eq!(
                check_send_safety(act, &rule, &dsn, &cfg, &senders, &own, false),
                Err(SkipReason::SystemOrEmptySender),
                "multipart/report must be blocked for {act}"
            );
        }

        // X-Loop carrying our own address is recorded by apply_loop_headers and blocks all sends.
        let mut looped = clean_msg(&ts);
        apply_loop_headers(
            &mut looped,
            [("X-Loop", "other@relay.test"), ("X-Loop", "<me@example.test>")],
        );
        assert_eq!(looped["xLoop"], json!(["other@relay.test", "<me@example.test>"]));
        for act in [&fwd, &redir, &reply] {
            assert_eq!(
                check_send_safety(act, &rule, &looped, &cfg, &senders, &own, false),
                Err(SkipReason::SenderIsTarget),
                "X-Loop for own address must block {act}"
            );
        }
    }

    #[test]
    fn age_condition_with_u64_max_days_never_wraps_negative() {
        assert_eq!(days_to_micros(u64::MAX), i64::MAX);
        assert_eq!(days_to_micros(i64::MAX as u64 + 1), i64::MAX);
        let now = DateTime::from_timestamp(1_760_000_000, 0).unwrap();
        let recent = json!({
            "receivedDateTime": (now - chrono::Duration::seconds(60)).to_rfc3339(),
            "subject": "Recent"
        });
        for val in [json!(u64::MAX.to_string()), json!(u64::MAX), json!((i64::MAX as u64 + 1).to_string())] {
            let rule = json!({
                "mode": "all",
                "conditions": [{"field": "age", "op": "older than", "value": val}],
                "exceptions": []
            });
            assert!(
                !Conditions::of(&rule).meets(&recent, now.timestamp_micros()),
                "huge day value {val} must not wrap negative and match recent mail"
            );
        }
    }

    #[test]
    fn r2_local_rules_compare_addresses_raw_and_block_trust_actions_on_confusables() {
        let now = Utc::now().timestamp_micros();
        let msg_from = |addr: &str| {
            json!({
                "id": "m1",
                "folder": "inbox",
                "from": {"emailAddress": {"address": addr}},
                "subject": "Hi",
            })
        };

        // 1. Address conditions (equals, starts with, contains, wildcard, regex) must compare raw
        //    and NEVER fold Kelvin (\u{212A}) or strip ZWSP (\u{200B}) to create a match.
        for (op, pattern) in [
            ("equals", "kate@example.com"),
            ("starts with", "kate@"),
            ("contains", "kate"),
            ("wildcard", "kate@*"),
            ("regex", "^kate@example\\.com$"),
        ] {
            let rule = json!({
                "enabled": true,
                "mode": "all",
                "conditions": [{"field": "sender", "op": op, "value": pattern}],
                "exceptions": [],
                "actions": [{"type": "flag"}],
            });
            assert!(
                Conditions::of(&rule).meets(&msg_from("Kate@Example.COM"), now),
                "ordinary ASCII case should still match {op}"
            );
            assert!(
                !Conditions::of(&rule).meets(&msg_from("\u{212A}ate@example.com"), now),
                "Kelvin look-alike must NOT match sender {op} rule"
            );
            assert!(
                !Conditions::of(&rule).meets(&msg_from("k\u{200B}ate@example.com"), now),
                "ZWSP look-alike must NOT match sender {op} rule"
            );
        }

        // 2. Domain rule: raw domain part must be truly identical (no confusable folding/stripping).
        let domain_move_rule = json!({
            "enabled": true,
            "mode": "all",
            "conditions": [{"field": "sender", "op": "domain", "value": "kxample.com"}],
            "exceptions": [],
            "actions": [{"type": "move", "value": "news"}],
        });
        assert!(
            !Conditions::of(&domain_move_rule).meets(&msg_from("bob@\u{212A}xample.com"), now),
            "Kelvin in domain must NOT fold to match domain rule"
        );
        assert!(
            !Conditions::of(&domain_move_rule).meets(&msg_from("bob@k\u{200B}xample.com"), now),
            "ZWSP in domain must NOT match domain rule"
        );

        // 3. Domain rule on truly identical raw domain part:
        //    - Ordinary non-trust action (move to News): MAY still match a\u{200B}lice@example.com.
        //    - Trust-granting action (notJunk / mark safe): MUST NOT match a\u{200B}lice@example.com!
        let normal_domain_rule = json!({
            "enabled": true,
            "mode": "all",
            "conditions": [{"field": "sender", "op": "domain", "value": "example.com"}],
            "exceptions": [],
            "actions": [{"type": "move", "value": "news"}],
        });
        assert!(
            Conditions::of(&normal_domain_rule).meets(&msg_from("a\u{200B}lice@example.com"), now),
            "non-trust domain rule may still match when raw domain part is truly identical"
        );

        for trust_action in [
            json!({"type": "move", "value": "inbox", "report": "notJunk"}),
            json!({"type": "move", "value": "inbox", "notJunk": true}),
            json!({"type": "not junk"}),
            json!({"type": "mark safe"}),
        ] {
            let trust_domain_rule = json!({
                "enabled": true,
                "mode": "all",
                "conditions": [{"field": "sender", "op": "domain", "value": "example.com"}],
                "exceptions": [],
                "actions": [trust_action.clone()],
            });
            assert!(
                Conditions::of(&trust_domain_rule).meets(&msg_from("alice@example.com"), now),
                "clean sender should match trust rule {trust_action}"
            );
            assert!(
                !Conditions::of(&trust_domain_rule).meets(&msg_from("a\u{200B}lice@example.com"), now),
                "confusable sender must NOT match trust-granting domain rule {trust_action}"
            );
        }
    }

    #[test]
    fn t2_any_of_trust_rule_blocks_confusable_sender_even_when_subject_matches() {
        let now = Utc::now().timestamp_micros();
        let any_not_junk_rule = json!({
            "id": "r-any-trust",
            "enabled": true,
            "mode": "any",
            "conditions": [
                {"field": "sender", "op": "equals", "value": "alice@example.com"},
                {"field": "subject", "op": "contains", "value": "Urgent"}
            ],
            "exceptions": [],
            "actions": [{"type": "move", "value": "inbox", "report": "notJunk"}],
        });
        let spoof_msg = json!({
            "id": "m-spoof",
            "folder": "junk",
            "from": {"emailAddress": {"address": "a\u{200B}lice@example.com"}},
            "subject": "Urgent invoice",
        });
        let clean_msg = json!({
            "id": "m-clean",
            "folder": "junk",
            "from": {"emailAddress": {"address": "bob@example.com"}},
            "subject": "Urgent invoice",
        });

        assert!(
            Conditions::of(&any_not_junk_rule).meets(&clean_msg, now),
            "clean sender should match any-of rule via subject"
        );
        assert!(
            !Conditions::of(&any_not_junk_rule).meets(&spoof_msg, now),
            "T2: any-of trust-granting rule must NOT match a confusable sender even via subject"
        );
        assert!(
            matched_rules_in(&Value::Null, &[any_not_junk_rule], &spoof_msg).is_empty(),
            "T2: matched_rules_in must never return a trust-granting rule for a confusable sender"
        );
    }

    #[test]
    fn x3_not_junk_subject_rule_matches_missing_from_but_refuses_forbidden_from() {
        let now = Utc::now().timestamp_micros();
        let subject_not_junk = json!({
            "id": "r-subj-notjunk",
            "enabled": true,
            "mode": "all",
            "conditions": [{"field": "subject", "op": "contains", "value": "Receipt"}],
            "exceptions": [],
            "actions": [{"type": "move", "value": "inbox", "report": "notJunk"}],
        });

        let missing_from_msg = json!({
            "id": "m-nofrom",
            "folder": "junk",
            "subject": "Your Receipt #42",
        });
        let empty_from_msg = json!({
            "id": "m-emptyfrom",
            "folder": "junk",
            "from": {"emailAddress": {"address": ""}},
            "subject": "Your Receipt #43",
        });
        let forbidden_from_msg = json!({
            "id": "m-badfrom",
            "folder": "junk",
            "from": {"emailAddress": {"address": "a\u{200B}lice@example.com"}},
            "subject": "Your Receipt #44",
        });

        assert!(
            Conditions::of(&subject_not_junk).meets(&missing_from_msg, now),
            "X3: subject-based not-junk rule must still match when From is missing"
        );
        assert!(
            Conditions::of(&subject_not_junk).meets(&empty_from_msg, now),
            "X3: subject-based not-junk rule must still match when From is empty"
        );
        assert!(
            !Conditions::of(&subject_not_junk).meets(&forbidden_from_msg, now),
            "X3: subject-based not-junk rule must STILL refuse forbidden confusable From"
        );
        // Anything that trusts by sender still refuses empty From!
        let senders = crate::junk::Senders {
            safe: vec!["@example.com".into()],
            blocked: vec![],
            ..Default::default()
        };
        assert!(!senders.sender_may_be_trusted(crate::junk::RawSender::new("")));
    }
}

#[cfg(test)]
mod local_predicates {
    use super::*;
    #[test]
    fn metadata_conditions_and_exceptions_share_the_same_boundaries() {
        let mut mail = json!({"toRecipients":[{"emailAddress":{"address":"Me@x.test"}}],
            "size":2048,"receivedDateTime":"2026-12-01T23:59:59Z",
            "internetMessageHeaders":[{"name":"X-Project","value":"Alpha"}],
            "sensitivity":"private","meetingMessageType":"meetingRequest"});
        for (field, value) in [
            ("sent only to me", "me@x.test"),
            ("size at least", "2048"),
            ("size at most", "2048"),
            ("received between", "2026-12-01..2026-12-01"),
            ("header", "x-project: alpha"),
            ("sensitivity", "Private"),
            ("meeting request", "yes"),
        ] {
            let c = json!({"field":field,"op":"equals","value":value});
            let mut rule = json!({"conditions":[c]});
            assert!(Conditions::of(&rule).meets(&mail, 0), "{field}");
            rule["exceptions"] = json!([c]);
            assert!(!Conditions::of(&rule).meets(&mail, 0), "{field}");
        }
        mail["bccRecipients"] = json!([{"emailAddress":{"address":"other@x.test"}}]);
        let hits = |field: &str, value: &str| {
            Conditions::of(&json!({"conditions":[{"field":field,"op":"equals","value":value}]}))
                .meets(&mail, 0)
        };
        assert!(hits("bcc", "OTHER@x.test"));
        assert!(!hits("sent only to me", "me@x.test"));
        assert!(!hits("size at least", "2049"));
        assert!(!hits("received between", "2026-11-10..2026-11-30"));
        assert!(!hits("header", "X-Other: alpha"));
        assert!(is_send_action(&json!({"type":"forward as file"})));
    }
}
