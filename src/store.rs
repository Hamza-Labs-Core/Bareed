use crate::{vault, Result};
#[cfg(windows)]
use std::fs;
use chrono::{DateTime, Utc};
use fernet::Fernet;
use rocksdb::{
    BlockBasedOptions, Cache, Direction, IteratorMode, Options, ReadOptions, Transaction,
    TransactionDB, TransactionDBOptions,
};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, AtomicU64, Ordering},
    sync::{Condvar, Mutex},
    time::Duration,
};
use uuid::Uuid;
use zeroize::Zeroizing;

/// Returns `true` for user actions that previously lived only in the in-memory worker
/// queue and must be persisted to RocksDB first so closing Bareed never drops them (#215).
pub fn is_durable_action(op: &str) -> bool {
    matches!(
        op,
        "rsvp"
            | "copy-message"
            | "folder"
            | "folder-rename"
            | "folder-move"
            | "folder-delete"
            | "mark-folder-read"
            | "remove-item"
            | "schedule-change"
            | "outbox-retry"
    )
}

pub const PAGE: usize = 50;
/// A reply without threading headers joins a conversation with its subject
/// only if that conversation had mail this close to it.
pub const SUBJECT_WINDOW_HOURS: i64 = 72;
/// A grouped list row reads this many of its conversation's newest
/// summaries (for senders and the expanded rows); its count and unread
/// come from the conversation's counters, so they stay exact.
const MEMBERS_READ: usize = 100;
/// Hops an alias chain may take before it is treated as broken.
const ALIAS_HOPS: usize = 64;
/// Attempts of a write that meets a lock held by another writer.
const WRITE_ATTEMPTS: u32 = 6;
/// Messages of one conversation the migration indexes in one transaction.
const INDEX_BATCH: usize = 256;
/// Upper bounds on the unmigrated-remainder scan during search-v2 backfill.
const UNMIGRATED_SCAN_MAX_ITEMS: usize = 2_000;
const UNMIGRATED_SCAN_MAX_TIME: Duration = Duration::from_millis(200);
/// Maximum failed indexing passes before a record is quarantined as unindexable
/// so search-v2 migration can still finish and stop retrying on every startup.
const MAX_REINDEX_ATTEMPTS: u8 = 4;
/// Messages or calendar events updated per transaction during a category rename.
pub const CATEGORY_RENAME_BATCH: usize = 128;

/// Returns true when a search query during search-v2 backfill contains Arabic /
/// Persian / Urdu characters (including `ؤ`, `ئ`, `ے`, alef/ta-marbuta/ya/kaf
/// variants, and diacritics), digits (`0-9`, Arabic-Indic `٠-٩`, Persian `۰-۹`),
/// or any character folded by `search::normalize`. Pure ASCII alphabetic queries
/// return `false` and stay on the fast v1 index path.
fn query_needs_unmigrated_scan(filter: &crate::search::Filter) -> bool {
    filter
        .indexed_terms()
        .chain(filter.legacy_indexed_terms())
        .any(|term| {
            term.chars().any(|c| {
                c.is_ascii_digit()
                    || matches!(
                        c,
                        '\u{0600}'..='\u{06FF}'
                            | '\u{0750}'..='\u{077F}'
                            | '\u{08A0}'..='\u{08FF}'
                            | '\u{FB50}'..='\u{FDFF}'
                            | '\u{FE70}'..='\u{FEFF}'
                    )
            }) || crate::search::normalize(term) != term.to_lowercase()
        })
        || filter.nested().any(query_needs_unmigrated_scan)
}

/// Outcome of acknowledging one queued mail change in [`Store::ack_with_folder_outcome`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AckOutcome {
    /// The change was acknowledged (or was already absent from the queue).
    Applied,
    /// Deferred because dirty duplicate `owner` (currently in `folder`) owns `remote`.
    Deferred { owner: String, folder: String },
    /// Ownership or placement of `remote` changed since deferral; the acked op
    /// was dropped and `recheck` was marked so placement is revalidated before binding.
    Revalidate,
}

/// Persisted state of an in-progress category rename so remote Graph steps
/// and bounded local batches can resume idempotently after any failure or restart.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct CategoryRenameMigration {
    pub old_id: String,
    pub old_name: String,
    pub new_name: String,
    pub color: String,
    pub new_id: Option<String>,
    #[serde(default)]
    pub delete_attempted: bool,
    #[serde(default)]
    pub restoring: bool,
    pub remote_attempted: bool,
    pub remote_created: bool,
    pub remote_deleted: bool,
    pub master_updated: bool,
    pub messages_done: bool,
    pub events_done: bool,
    pub affected_messages: usize,
    #[serde(default)]
    pub cursor: Option<Vec<u8>>,
}

#[derive(Default)]
struct CategoryCoordinator {
    version: u64,
    editing: bool,
}

#[derive(Default)]
struct CategoryAccountState {
    inner: Mutex<CategoryCoordinator>,
    cv: Condvar,
}

/// Exclusive per-account guard held while a master-category edit (including
/// remote provider calls and local migration) is in flight. Rejects concurrent
/// background sync writes for this account without blocking other accounts.
pub struct CategoryEditGuard {
    state: std::sync::Arc<CategoryAccountState>,
}
impl Drop for CategoryEditGuard {
    fn drop(&mut self) {
        let mut inner = self.state.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.version += 1;
        inner.editing = false;
        self.state.cv.notify_all();
    }
}

#[derive(Default)]
struct EventLockState {
    busy: Mutex<bool>,
    cv: Condvar,
}

/// Exclusive per-event guard serializing concurrent calendar edits/toggles on one event.
pub struct EventLockGuard<'a> {
    store: &'a Store,
    key: (String, String),
    state: std::sync::Arc<EventLockState>,
}
impl Drop for EventLockGuard<'_> {
    fn drop(&mut self) {
        let mut busy = self.state.busy.lock().unwrap_or_else(|e| e.into_inner());
        *busy = false;
        self.state.cv.notify_one();
        let mut locks = self.store.event_locks.lock().unwrap_or_else(|e| e.into_inner());
        if std::sync::Arc::strong_count(&self.state) == 2
            && locks.get(&self.key).is_some_and(|v| std::sync::Arc::ptr_eq(v, &self.state))
        {
            locks.remove(&self.key);
        }
    }
}
/// Messages "Always move" reclassifies in one transaction.
const RECLASSIFY_BATCH: usize = 64;
/// Whether a store error is a lock conflict or a busy store, which clears
/// once the other writer is done.
const ACCOUNT_FAMILIES: &[&str] = &[
    "alias",
    "auto-replies",
    "avatar",
    "avatar-purge-rev",
    "backfill",
    "picture-sync",
    "brief",
    "cal-dirty",
    "cal-pending",
    "cat-rename",
    "categories",
    "calendars",
    "contact",
    "conv",
    "convstat",
    "correspondent",
    "cursor",
    "favorite-folders",
    "filemark",
    "filequeue",
    "filetext",
    "fileunjudged",
    "folder-sort",
    "sync-scan",
    "sync-seen",
    "bridge-uid",
    "bridge-member",
    "dirty",
    "folder-layout",
    "folder-coverage",
    "folder-job",
    "folder-relocate",
    "folder-target",
    "folder-tokens",
    "from",
    "from-ready",
    "focused-reindex",
    "junk-filtered",
    "junk-senders",
    "junk-version",
    "label",
    "list",
    "mail-sorts",
    "members",
    "msgid",
    "organizer-version",
    "override",
    "pending",
    "pending-action",
    "pending-message",
    "queued",
    "recent-searches",
    "saved-searches",
    "recheck",
    "record",
    "refby",
    "reindex",
    "body-reindex",
    "unindexable",
    "reminded",
    "remote",
    "rule-pass",
    "rule-rate",
    "rule-replied",
    "rule-sent",
    "rule-touch",
    "search",
    "search2",
    "searchb",
    "sequence",
    "signature",
    "sizeless",
    "sizes-queued",
    "pictures",
    "pictures-blocked",
    "proton-key-pins",
    "tablist",
    "tabstat",
    "tabthread",
    "thread",
    "topic",
    unsaved_copy::FAMILY,
    "woke",
];
#[derive(Debug)]
struct RemoteChanged;
impl std::fmt::Display for RemoteChanged {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Remote mapping changed")
    }
}
impl std::error::Error for RemoteChanged {}
fn transient(e: &(dyn std::error::Error + 'static)) -> bool {
    e.is::<RemoteChanged>()
        || e.downcast_ref::<rocksdb::Error>().is_some_and(|e| {
            matches!(
                e.kind(),
                rocksdb::ErrorKind::Busy
                    | rocksdb::ErrorKind::TimedOut
                    | rocksdb::ErrorKind::TryAgain
            )
        })
}
/// Returned by [`Store::settle`] when the server's reconciliation answer itself
/// is incomplete or malformed (distinct from local storage/lock failures).
#[derive(Debug)]
pub struct IncompleteAnswer(pub &'static str);
impl std::fmt::Display for IncompleteAnswer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for IncompleteAnswer {}
/// Terminal storage/migration errors that background retry loops (such as
/// category rename migration) must not keep retrying, detected by downcasting
/// rather than matching English display strings.
#[derive(Debug)]
pub struct TerminalError(pub String);
impl std::fmt::Display for TerminalError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for TerminalError {}
pub fn terminal_err(msg: impl Into<String>) -> Box<dyn std::error::Error> {
    Box::new(TerminalError(msg.into()))
}
/// Builds a localized display name for auto-generated Sweep and Ignore rules
/// at render time so stored rules stay language-independent and update on
/// live language switches.
/// A Bareed rule on one line, for its row in the rules list: what it
/// matches, then what it does.
pub fn rule_line(v: &Value) -> String {
    let side = |key: &str| {
        v[key]
            .as_array()
            .into_iter()
            .flatten()
            .map(crate::rules::format_condition_summary)
            .filter(|s| !s.trim().is_empty())
            .collect::<Vec<_>>()
            .join(", ")
    };
    let mut when = side("conditions");
    let except = side("exceptions");
    if !except.is_empty() {
        let except = format!("{} {except}", crate::i18n::tr("Exceptions"));
        when = if when.is_empty() { except } else { format!("{when}; {except}") };
    }
    let mut then_parts: Vec<String> = v["actions"]
        .as_array()
        .into_iter()
        .flatten()
        .map(crate::rules::format_action_summary)
        .filter(|s| !s.trim().is_empty())
        .collect();
    if v["stop"] == true {
        then_parts.push(crate::i18n::tr("Stop processing more rules").to_owned());
    }
    let then = then_parts.join(", ");
    let arrow = if crate::i18n::is_rtl() { " ← " } else { " → " };
    [when, then].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(arrow)
}
/// What the last listing of the server's rules said of a linked copy, as
/// its row says it. None for a rule with nothing to tell.
pub fn rule_drift_label(v: &Value) -> Option<&'static str> {
    match v["source"]["drift"].as_str()? {
        "changed" => Some(crate::i18n::tr("Server rule changed")),
        // The rule is still on the server when the listing gave what it
        // is now: only the part this copy was made from is gone.
        "deleted" if v["source"]["server"].as_str().is_some_and(|s| !s.is_empty()) => {
            Some(crate::i18n::tr("Server rule part removed"))
        }
        "deleted" => Some(crate::i18n::tr("Server rule deleted")),
        "duplicate" => Some(crate::i18n::tr("Two copies of this server rule")),
        _ => None,
    }
}
pub fn display_rule_name(v: &Value) -> String {
    if v["sweep"].is_object() {
        let sender = val(v, "/sweep/sender");
        let scope = val(v, "/sweep/scope");
        if !sender.is_empty() && !scope.is_empty() {
            return crate::i18n::tr2(
                "Sweep: {} ({})",
                &crate::bidi::safe_address(&sender),
                &crate::i18n::tr_str(&scope),
            );
        }
    }
    if v["ignore"] == true {
        let raw = val(v, "/name");
        let subj = raw.strip_prefix("Ignore: ").unwrap_or(&raw);
        return crate::i18n::tr1("Ignore: {}", &crate::bidi::safe_identity(subj));
    }
    val(v, "/name")
}
fn counts(bytes: Option<Vec<u8>>) -> (u64, u64) {
    match bytes {
        Some(b) if b.len() == 16 => (
            u64::from_be_bytes(b[..8].try_into().unwrap()),
            u64::from_be_bytes(b[8..].try_into().unwrap()),
        ),
        _ => (0, 0),
    }
}
/// Messages of one conversation the reading pane lists.
pub const THREAD_SHOWN: usize = 50;
/// The components of a store key.
fn split_key(mut bytes: &[u8]) -> Vec<&[u8]> {
    let mut out = vec![];
    while bytes.len() >= 4 {
        let n = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        if bytes.len() < 4 + n {
            break;
        }
        out.push(&bytes[4..4 + n]);
        bytes = &bytes[4 + n..];
    }
    out
}
fn mail_preview(v: &Value) -> String {
    if v["pendingPurge"] == true {
        crate::i18n::tr("Waiting to delete").into()
    } else if v["wakeAt"].is_number() {
        crate::i18n::tr2("Wakes {} - {}", &crate::timed::display(&v["wakeAt"]), &val(v, "/preview"))
    } else {
        val(v, "/preview")
    }
}
/// The first key after every key that starts with `prefix`; None when
/// there is none (a prefix of 0xff bytes only).
fn prefix_end(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut upper = prefix.to_vec();
    while upper.last() == Some(&255) {
        upper.pop();
    }
    *upper.last_mut()? += 1;
    Some(upper)
}
/// The encoded (date, id) tail of a list or search index key, which orders
/// every folder's run of keys alike; empty for a malformed key.
fn tail(k: &[u8]) -> Vec<u8> {
    match split_key(k).as_slice() {
        [.., sort, id] => k[k.len() - (8 + sort.len() + id.len())..].to_vec(),
        _ => vec![],
    }
}
/// A message's To recipients, names and addresses, for search's `to:`.
fn recipients(msg: &Value) -> String {
    msg["toRecipients"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| format!("{} {}", val(r, "/emailAddress/name"), val(r, "/emailAddress/address")))
        .collect::<Vec<_>>()
        .join(", ")
}
/// A message's Cc recipients, names and addresses, for search's `cc:`.
fn cc_recipients(msg: &Value) -> String {
    msg["ccRecipients"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|r| format!("{} {}", val(r, "/emailAddress/name"), val(r, "/emailAddress/address")))
        .collect::<Vec<_>>()
        .join(", ")
}
/// The sort component of list and search index keys (see `listing`):
/// newest first, so a time range is one contiguous run of keys.
fn sort_key(micros: i64) -> String {
    format!("{:016x}", !(micros.max(0) as u64))
}
/// When a message sorts in its folder's list: when it woke from a snooze,
/// never before it arrived, or else when it arrived.
fn list_stamp(msg: &Value) -> i64 {
    let received = received_micros(msg);
    let stamp = msg["wokeAt"].as_i64().map_or(received, |t| t.max(received));
    // Reserve a band above any RFC3339 timestamp without changing key
    // length or cursor ordering. Members retain their receipt timestamps.
    if msg["pinned"] == true { (1_i64 << 62) | stamp.max(0) } else { stamp }
}
/// Where a mail search looks.
#[derive(Clone, Debug, PartialEq)]
pub enum Scope {
    /// One folder; "@star" is every flagged message.
    Folder(String),
    /// Several folders.
    Folders(Vec<String>),
    Label(String),
    /// A label and those below it.
    Labels(Vec<String>),
    /// Every folder of the account.
    All,
}
impl Scope {
    fn labels(&self) -> Option<&[String]> {
        match self {
            Scope::Label(label) => Some(std::slice::from_ref(label)),
            Scope::Labels(labels) => Some(labels),
            _ => None,
        }
    }
}
fn received_micros(msg: &Value) -> i64 {
    DateTime::parse_from_rfc3339(&val(msg, "/receivedDateTime"))
        .map(|d| d.timestamp_micros())
        .unwrap_or(0)
}
/// Whether this account's mail server keeps its own Sent copy for every
/// message it sends: Outlook, Proton, and Gmail. Plain IMAP servers often
/// rely on the mail client to save one, so an absent Sent copy doesn't prove
/// the message wasn't delivered.
pub(crate) fn server_keeps_sent(config: &Value) -> bool {
    let provider = val(config, "/provider");
    if matches!(provider.as_str(), "outlook" | "proton" | "proton-native") || config["google"] == true {
        return true;
    }
    let host = val(config, "/smtpHost").to_ascii_lowercase();
    matches!(
        host.as_str(),
        "smtp.gmail.com"
            | "smtp.googlemail.com"
            | "smtp.office365.com"
            | "smtp-mail.outlook.com"
            | "outlook.office365.com"
    )
}
/// Whether `msg`, stored in Sent as `local`, matches draft `d` by exact
/// identity (`Message-ID`, Outlook `sentAs`, or Proton draft ID).
fn exact_sent_copy_of(d: &Value, local: &str, msg: &Value) -> bool {
    let own = message_ids(&val(d, "/messageId"));
    if own.first().is_some_and(|m| message_ids(&val(msg, "/internetMessageId")).first() == Some(m)) {
        return true;
    }
    for field in ["/sentAs", "/protonDraft"] {
        let remote = val(d, field);
        if !remote.is_empty() && [local.to_owned(), val(msg, "/remote"), val(msg, "/id")].contains(&remote) {
            return true;
        }
    }
    false
}
/// Outlook's direct sends get a Message-ID of Microsoft's own. When no draft
/// matches a Sent copy by exact identity, fall back to matching copies dated
/// within the attempt's delivery window `[sendStartedAt - 30s, matchUntil/uncertainAt + 5m]`
/// with the same subject and recipients. Requires positive `sendStartedAt`,
/// upper-bound timestamp, and `received` timestamp so missing or zero values
/// never open a historical matching window.
fn outlook_heuristic_sent_copy_of(d: &Value, msg: &Value, received: i64) -> bool {
    const CLOCK_SKEW_SECS: i64 = 30;
    const DELIVERY_WINDOW_SECS: i64 = 300;
    let Some(started) = d["sendStartedAt"].as_i64().filter(|&t| t > 0) else {
        return false;
    };
    let Some(ended) = d["matchUntil"]
        .as_i64()
        .filter(|&t| t > 0)
        .or_else(|| d["uncertainAt"].as_i64().filter(|&t| t > 0))
    else {
        return false;
    };
    let ended = ended.max(started);
    let Some(lower) = started.checked_sub(CLOCK_SKEW_SECS).and_then(|s| s.checked_mul(1_000_000)) else {
        return false;
    };
    let Some(upper) = ended.checked_add(DELIVERY_WINDOW_SECS).and_then(|s| s.checked_mul(1_000_000)) else {
        return false;
    };
    if d["sentAs"].is_string()
        || received <= 0
        || received < lower
        || received > upper
    {
        return false;
    }
    let drafted: BTreeSet<String> = ["to", "cc"].iter().flat_map(|f| draft_addresses(&d[*f])).collect();
    let stored: BTreeSet<String> = ["toRecipients", "ccRecipients"]
        .iter()
        .flat_map(|f| msg[*f].as_array().cloned().unwrap_or_default())
        .map(|r| val(&r, "/emailAddress/address").trim().to_lowercase())
        .filter(|a| !a.is_empty())
        .collect();
    !drafted.is_empty() && drafted == stored && val(d, "/subject").trim() == val(msg, "/subject").trim()
}
/// The addresses in a draft's recipient field: text such as
/// `Name <a@b>, c@d`, or a list of such.
fn draft_addresses(field: &Value) -> Vec<String> {
    let text = match field {
        Value::Array(list) => list.iter().map(|v| v.as_str().map(str::to_owned).unwrap_or_else(|| val(v, "/emailAddress/address")))
            .collect::<Vec<_>>().join(","),
        v => v.as_str().unwrap_or("").to_owned(),
    };
    text.split([',', ';'])
        .map(|part| {
            let part = part.trim();
            let inner = part.rsplit_once('<').and_then(|(_, r)| r.split_once('>')).map_or(part, |(a, _)| a);
            inner.trim().trim_matches('"').to_lowercase()
        })
        .filter(|a| a.contains('@'))
        .collect()
}
/// Message-IDs named in a header, without angle brackets, lowercased.
pub fn message_ids(text: &str) -> Vec<String> {
    let mut out: Vec<String> = text
        .split('<')
        .skip(1)
        .filter_map(|p| p.split('>').next())
        .map(|id| id.trim().to_lowercase())
        .filter(|id| !id.is_empty())
        .collect();
    if out.is_empty() {
        out = text.split_whitespace().map(str::to_lowercase).collect();
    }
    out
}
/// A subject without its reply and forward prefixes, in lowercase with
/// single spaces, and whether it had such a prefix.
pub fn topic(subject: &str) -> (String, bool) {
    const PREFIXES: [&str; 12] = ["re", "fw", "fwd", "aw", "wg", "sv", "vs", "tr", "antw", "rif", "odp", "ref"];
    let mut rest = subject.trim();
    let mut reply = false;
    while let Some(colon) = rest.find(':').filter(|&c| c <= 10) {
        let head = rest[..colon].trim();
        let word = head.split(['[', '(']).next().unwrap_or("").trim();
        let tail_ok = head[word.len()..].chars().all(|c| c.is_ascii_digit() || "[]() ".contains(c));
        if !tail_ok || !PREFIXES.iter().any(|p| word.eq_ignore_ascii_case(p)) {
            break;
        }
        reply = true;
        rest = rest[colon + 1..].trim_start();
    }
    (rest.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase(), reply)
}
/// A message's conversation: the one stored with it, or for a message
/// stored before Bareed kept conversations, the one its headers name.
fn conversation_of(msg: &Value, id: &str) -> String {
    let stored = val(msg, "/conversation");
    if !stored.is_empty() {
        return stored;
    }
    let microsoft = val(msg, "/conversationId");
    if !microsoft.is_empty() {
        return format!("g:{microsoft}");
    }
    let named = message_ids(&val(msg, "/references"))
        .into_iter()
        .chain(message_ids(&val(msg, "/inReplyTo")))
        .chain(message_ids(&val(msg, "/internetMessageId")))
        .next();
    named.map_or_else(|| format!("m:{id}"), |root| format!("h:{root}"))
}
enum CandidateSource {
    Prefix(Vec<u8>),
    BodyBloom {
        prefix: Vec<u8>,
        trigrams: Vec<String>,
    },
}

fn de_null_default<'de, D, T>(d: D) -> std::result::Result<T, D::Error>
where
    D: serde::Deserializer<'de>,
    T: Default + serde::Deserialize<'de>,
{
    Ok(<Option<T> as serde::Deserialize>::deserialize(d)?.unwrap_or_default())
}

#[derive(serde::Deserialize, Default)]
struct SortBrief {
    #[serde(default, deserialize_with = "de_null_default")]
    id: String,
    #[serde(default, deserialize_with = "de_null_default")]
    title: String,
    #[serde(default, deserialize_with = "de_null_default")]
    sender: String,
    #[serde(default, deserialize_with = "de_null_default")]
    to: String,
    #[serde(default, deserialize_with = "de_null_default")]
    date: String,
    #[serde(default, deserialize_with = "de_null_default")]
    read: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    flagged: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    pinned: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    attach: bool,
    #[serde(default, deserialize_with = "de_null_default")]
    importance: String,
    #[serde(default, deserialize_with = "de_null_default")]
    size: u64,
    #[serde(default, deserialize_with = "de_null_default")]
    tab: String,
    #[serde(default, deserialize_with = "de_null_default")]
    categories: Vec<String>,
}

#[derive(Clone)]
struct CompactSortKey {
    pinned: bool,
    num: i64,
    text: String,
    received: i64,
    id: String,
}

impl CompactSortKey {
    fn from_brief(b: &SortBrief, field: crate::list_sort::SortField, first_cat: String) -> Self {
        let received = crate::list_sort::parse_timestamp_micros(&b.date);
        let (num, text) = match field {
            crate::list_sort::SortField::Date => (received, String::new()),
            crate::list_sort::SortField::From => (0, crate::search::normalize(b.sender.trim())),
            crate::list_sort::SortField::To => (0, crate::search::normalize(b.to.trim())),
            crate::list_sort::SortField::Subject => (0, crate::search::normalize(b.title.trim())),
            crate::list_sort::SortField::Size => (b.size.min(i64::MAX as u64) as i64, String::new()),
            crate::list_sort::SortField::Importance => {
                (crate::list_sort::parse_importance(&b.importance) as i64, String::new())
            }
            crate::list_sort::SortField::Flagged => (i64::from(b.flagged), String::new()),
            crate::list_sort::SortField::Category => (0, crate::search::normalize(first_cat.trim())),
            crate::list_sort::SortField::Attachments => (i64::from(b.attach), String::new()),
            crate::list_sort::SortField::Read => (i64::from(!b.read), String::new()),
        };
        Self { pinned: b.pinned, num, text, received, id: b.id.clone() }
    }

    fn from_value(v: &Value, field: crate::list_sort::SortField, first_cat: String) -> Self {
        let received = crate::list_sort::parse_timestamp_micros(&val(v, "/date"));
        let (num, text) = match field {
            crate::list_sort::SortField::Date => (received, String::new()),
            crate::list_sort::SortField::From => (0, crate::search::normalize(val(v, "/sender").trim())),
            crate::list_sort::SortField::To => (0, crate::search::normalize(val(v, "/to").trim())),
            crate::list_sort::SortField::Subject => (0, crate::search::normalize(val(v, "/title").trim())),
            crate::list_sort::SortField::Size => {
                (v["size"].as_u64().unwrap_or(0).min(i64::MAX as u64) as i64, String::new())
            }
            crate::list_sort::SortField::Importance => {
                (crate::list_sort::parse_importance(&val(v, "/importance")) as i64, String::new())
            }
            crate::list_sort::SortField::Flagged => (i64::from(v["flagged"] == true), String::new()),
            crate::list_sort::SortField::Category => (0, crate::search::normalize(first_cat.trim())),
            crate::list_sort::SortField::Attachments => (i64::from(v["attach"] == true), String::new()),
            crate::list_sort::SortField::Read => (i64::from(v["read"] != true), String::new()),
        };
        Self { pinned: v["pinned"] == true, num, text, received, id: val(v, "/id") }
    }
}

fn compare_compact(a: &CompactSortKey, b: &CompactSortKey, sort: crate::list_sort::MailSort) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let pin = b.pinned.cmp(&a.pinned);
    if pin != Ordering::Equal {
        return pin;
    }
    let primary = match sort.field {
        crate::list_sort::SortField::From
        | crate::list_sort::SortField::To
        | crate::list_sort::SortField::Subject => a.text.cmp(&b.text),
        crate::list_sort::SortField::Category => match (a.text.is_empty(), b.text.is_empty()) {
            (false, true) => Ordering::Less,
            (true, false) => Ordering::Greater,
            _ => a.text.cmp(&b.text),
        },
        _ => a.num.cmp(&b.num),
    };
    let ordered = match sort.dir {
        crate::list_sort::SortDir::Asc => primary,
        crate::list_sort::SortDir::Desc => primary.reverse(),
    };
    if ordered != Ordering::Equal {
        return ordered;
    }
    b.received.cmp(&a.received).then_with(|| b.id.cmp(&a.id))
}

fn select_sorted_page<T>(
    items: &mut Vec<T>,
    skip: usize,
    take: usize,
    sort: crate::list_sort::MailSort,
    key_of: impl Fn(&T) -> &CompactSortKey,
) -> Vec<T> {
    if skip >= items.len() || take == 0 {
        return Vec::new();
    }
    let end = (skip + take).min(items.len());
    let cmp = |a: &T, b: &T| compare_compact(key_of(a), key_of(b), sort);
    items.select_nth_unstable_by(end - 1, cmp);
    if skip > 0 {
        items[..end].select_nth_unstable_by(skip, cmp);
    }
    items[skip..end].sort_by(cmp);
    items.drain(skip..end).collect()
}

#[derive(Clone, Default, Debug, PartialEq)]
pub struct Entry {
    pub id: String,
    pub title: String,
    pub subtitle: String,
    pub meta: String,
    /// Raw RFC3339 received timestamp for locale/Outlook date formatting and sorting.
    pub received: String,
    pub unread: bool,
    pub preview: String,
    /// The conversation's tag in a grouped mail list; empty otherwise.
    pub conversation: String,
    /// Messages of the conversation in this folder (0 in an ungrouped list).
    pub count: usize,
    /// One message listed under its expanded conversation.
    pub child: bool,
    /// Whether the message, or any of the conversation's newest, is flagged.
    pub flagged: bool,
    pub pinned: bool,
    /// Whether the message (or any member in a conversation) has attachments.
    pub attach: bool,
    /// Message importance: `1` = High, `0` = Normal, `-1` = Low.
    pub importance: i8,
    /// Approximate message size in bytes (for Size sorting).
    pub size: u64,
    /// To recipients summary (for To sorting and Sent folder display).
    pub to: String,
    /// A conversation's row: the IDs of all its messages in the folder when
    /// it was listed, newest first. Its actions cover these and no others.
    pub members: Vec<String>,
    /// Category names assigned to the message (or aggregated across a conversation's newest).
    pub categories: Vec<String>,
    /// Sender email address of the row's representative message (newest in folder/tab).
    pub address: String,
    /// Sender display name of the row's representative message.
    pub sender_name: String,
    /// Effective Focused/Other tab of the row's representative message.
    pub tab: String,
    /// The message's physical folder when known (populated in mail lists,
    /// virtual views, and cross-folder searches; empty in single-folder searches).
    pub folder: String,
    /// The mailbox of a search result that is not in the one shown; empty for
    /// every other row. Such a row's `id` is not a message ID, so nothing but
    /// opening it can act on it (see `reader::search`).
    pub mailbox: String,
    /// True on a conversation summary row whose messages come from more than one
    /// distinct sender (so a single verified checkmark never implies every
    /// participant in the thread is verified).
    pub mixed_senders: bool,
    /// Whether the message (or any member in a conversation) carries hard-junk,
    /// auth-failure, impersonation, or spam-flag evidence.
    pub suspicious: bool,
    /// Whether the message's picture-policy evidence is complete (so remote avatar
    /// lookups are permitted when not suspicious/junk/blocked).
    pub verdict_known: bool,
    /// Sender authorship verdict derived from `Authorship::signed_domain()`.
    pub authorship: crate::avatar::AuthorshipVerdict,
    /// Where the next page starts when this row ends one (ungrouped lists
    /// and searches); None otherwise.
    pub cursor: Option<Cursor>,
    /// A rule's row in Rules: whether the rule is on, when its row can turn
    /// it on or off. None for every other row.
    pub rule_on: Option<bool>,
    /// A rule's row: whether the rule is on (or active).
    pub rule_enabled: bool,
    /// A rule's row: the server reported an error with the rule, a change
    /// to it is not confirmed, or it is a copy of a server rule that left
    /// part of the rule out and has not been turned on since.
    pub rule_problem: bool,
    /// A rule's row: where a copy of a server rule came from (its `source`,
    /// as JSON). Empty for any other rule.
    pub rule_source: String,
    /// A rule's row, for a rule that stops the rules after it: the mail it
    /// stops them for (its `mode`, `conditions` and `exceptions`, as JSON).
    /// Empty for any other rule.
    pub rule_stops: String,
    /// A rule's row: the rule can only be changed elsewhere.
    pub rule_locked: bool,
    /// Rules: the state its icon draws, on a source ("local", "server",
    /// "loading", "error", "reconnect", "unsupported", "app-password") or a
    /// rule ("on", "off", "locked", "error", "conflict"); its row's subtitle
    /// says it in full.
    pub rule_state: String,
}
/// A row's place in a date-ordered mail index: its key's encoded (date, id)
/// tail. A next page starts after it, so mail arriving or leaving while
/// paging neither repeats nor skips a row.
#[derive(Clone, Debug, Default, PartialEq, Eq, PartialOrd, Ord)]
pub struct Cursor(Vec<u8>);
/// Where a page of mail starts.
#[derive(Clone, Copy, Debug)]
pub enum Start<'a> {
    /// Skip this many pages (lists without cursors, and tests).
    Page(usize),
    /// Strictly after this row.
    After(&'a Cursor),
}
impl From<usize> for Start<'_> {
    fn from(page: usize) -> Self {
        Start::Page(page)
    }
}
impl<'a> From<&'a Cursor> for Start<'a> {
    fn from(cursor: &'a Cursor) -> Self {
        Start::After(cursor)
    }
}
/// Dry-run counts for a manual folder rule run: messages not yet sent by the
/// matching rule (`new_sends`) and messages already claimed (`already_sent`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RuleSendPreview {
    pub new_sends: usize,
    pub already_sent: usize,
}
#[derive(Clone, Debug, Default)]
pub struct Account {
    pub gmail: bool,
    pub bridge: bool,
    pub id: String,
    pub email: String,
    pub provider: String,
    pub home_id: String,
    pub trusted_auth_host: String,
    pub own_domain: String,
    pub own_tenant: Option<crate::pictures::OwnTenant>,
    pub receiving_provider: crate::pictures::ReceivingProvider,
    /// Provider id, display name, role and virtual mailbox marker.
    pub folders: Vec<(String, String, String, bool)>,
    /// Unread message counts per folder ID from the same consistent store snapshot.
    pub folder_unread: std::collections::HashMap<String, u64>,
    /// Verified role provenance (`server`, `provider`, or `name`) per folder ID.
    pub folder_role_sources: std::collections::HashMap<String, crate::pictures::RoleSource>,
    /// User-configured manual email aliases belonging to this account (never overwritten by sync/reconnect).
    pub aliases: Vec<String>,
    /// Monotonic version of `aliases`, bumped on every `set_aliases` save so late
    /// background account snapshots cannot roll back a completed alias save.
    pub aliases_version: u64,
    /// Read-only email aliases synced from the provider (replaced on provider sync/reconnect).
    pub provider_aliases: Vec<String>,
    /// Messages waiting in, or stopped in, this account's Outbox.
    pub outbox_count: u64,
    /// The name mail goes out under, and the Reply-To address, if set.
    pub sender_name: String,
    pub reply_to: String,
    /// The signature new messages, replies and forwards start with.
    pub signature: crate::signature::Signature,
    /// The automatic replies setting last read from or saved to Microsoft
    /// (see `autoreply`); null when never read.
    pub auto_replies: Value,
    pub quick_steps: Vec<Value>,
    /// Saved reply templates for Bareed rules (see `rules`).
    pub templates: Vec<Value>,
    /// Blocked and safe senders (see `junk`).
    pub junk: crate::junk::Senders,
    /// Monotonic version of `junk`, bumped on every save or block/trust.
    pub junk_version: u64,
    /// Per-account Outlook-style master category list.
    pub categories: Vec<crate::categories::Category>,
    /// Whether Microsoft org-directory photos need interactive `User.ReadBasic.All` consent.
    pub directory_consent_missing: bool,
    /// Whether this IMAP account is a Google/Gmail account (`"google": true` in config).
    pub google: bool,
    /// The account's non-secret server settings (IMAP, SMTP, username and
    /// CardDAV address), as text, so a reconnect form starts from them.
    pub connection: Value,
}
impl Account {
    /// True when an IMAP account has a Sent folder whose role was inferred only from
    /// its display name (`RoleSource::NameInferred`) instead of server `SPECIAL-USE` flags.
    pub fn has_unverified_sent_role(&self) -> bool {
        if matches!(
            self.provider.as_str(),
            "outlook" | "proton-native" | "sample" | "local" | ""
        ) {
            return false;
        }
        self.folders.iter().any(|(fid, _, role, _)| {
            matches!(role.to_ascii_lowercase().as_str(), "sent" | "sentitems")
                && !self
                    .folder_role_sources
                    .get(fid)
                    .copied()
                    .unwrap_or(crate::pictures::RoleSource::NameInferred)
                    .is_trusted_for_own_mail()
        })
    }
}
/// How long the queue waits to look again for a message it couldn't place,
/// after `attempts` lookups that couldn't: the next sync after the first,
/// then 5 minutes, doubling up to a day.
pub fn placement_delay(attempts: u64) -> i64 {
    if attempts <= 1 {
        return 0;
    }
    (300i64 << (attempts - 2).min(16)).min(86_400)
}
/// Whether the queue looks for a message it couldn't place at `now`, by
/// its mark's note ([`Store::recheck_note`]).
pub fn placement_due(note: &Value, now: i64) -> bool {
    note["next"].as_i64().is_none_or(|next| next <= now)
}
/// How many listings in a row, and for how long, a folder an account's
/// syncs listed before must be missing from them before a lookup stops
/// requiring it (see [`remember_folders`]).
pub const FOLDER_MISSING_LISTINGS: u64 = 3;
pub const FOLDER_MISSING_SECONDS: i64 = 7 * 86_400;
/// The folders an account's syncs listed (`knownFolders`), after a new
/// listing `folders` at `now` (Unix seconds). The change queue says a
/// message is gone from the server only when a lookup's folder list has
/// every one of them (see `imap::locate`): a list that comes back shorter
/// may have left out the folder it's in. A folder stays known until
/// missing from [`FOLDER_MISSING_LISTINGS`] listings in a row over
/// [`FOLDER_MISSING_SECONDS`] or more: removed on the server, by now. Junk
/// folders the server doesn't have yet and Bridge's labels don't count.
pub fn remember_folders(known: &Value, folders: &Value, now: i64) -> Value {
    let listed: std::collections::HashSet<String> = folders
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["synthetic"] != true && f["role"] != "label")
        .map(|f| val(f, "/id"))
        .filter(|id| !id.is_empty())
        .collect();
    let mut out = serde_json::Map::new();
    for (name, note) in known.as_object().into_iter().flatten() {
        if listed.contains(name) {
            continue;
        }
        let missing = note["missing"].as_u64().unwrap_or(0).saturating_add(1);
        let since = note["since"].as_i64().unwrap_or(now);
        if missing >= FOLDER_MISSING_LISTINGS && now.saturating_sub(since) >= FOLDER_MISSING_SECONDS {
            continue;
        }
        out.insert(name.clone(), json!({"missing":missing,"since":since}));
    }
    for name in listed {
        out.insert(name, json!({}));
    }
    Value::Object(out)
}
/// The folder of an IMAP remote key (`imap::remote_key`): where the server
/// last confirmed the message. None for any other provider's key.
fn confirmed_folder(remote: &str) -> Option<String> {
    let r: Value = serde_json::from_str(remote).ok()?;
    let parts = r.as_array()?;
    if parts.len() != 3 || !parts[1].is_u64() || !parts[2].is_u64() {
        return None;
    }
    parts[0].as_str().filter(|f| !f.is_empty()).map(str::to_owned)
}
pub fn val(v: &Value, path: &str) -> String {
    v.pointer(path)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}
/// The non-secret connection settings of an account config, as text: never
/// a password, token or certificate.
pub fn connection_settings(config: &Value) -> Value {
    let mut out = serde_json::Map::new();
    for k in [
        "imapHost",
        "imapPort",
        "imapTls",
        "smtpHost",
        "smtpPort",
        "smtpTls",
        "username",
        "carddavUrl",
        "displayName",
        "replyTo",
    ] {
        let text = match &config[k] {
            Value::String(s) if !s.trim().is_empty() => s.clone(),
            Value::Number(n) => n.to_string(),
            _ => continue,
        };
        out.insert(k.to_owned(), Value::String(text));
    }
    Value::Object(out)
}
pub fn uid() -> String {
    Uuid::new_v4().simple().to_string()
}
/// A save started from a copy of a draft that has been saved again since.
pub const STALE_DRAFT: &str =
    "This draft was saved again after you opened it. Close it and open the draft again to see the latest version.";
/// A Junk email settings save started from an older copy of the sender lists.
pub const STALE_JUNK_SENDERS: &str =
    "Blocked or safe senders changed while this dialog was open. Reopen Junk email settings to review and save again.";
/// A change counter threads can wait on. The store bumps `calendar` on every
/// change to events, calendar lists or calendar visibility, so the reminder
/// clock wakes at once for those and sleeps through mail traffic.
#[derive(Default)]
pub struct Signal {
    /// (changes so far, closed)
    state: Mutex<(u64, bool)>,
    cv: Condvar,
}
impl Signal {
    fn lock(&self) -> std::sync::MutexGuard<'_, (u64, bool)> {
        self.state.lock().unwrap_or_else(|e| e.into_inner())
    }
    pub fn bump(&self) {
        let mut s = self.lock();
        s.0 = s.0.wrapping_add(1);
        self.cv.notify_all();
    }
    /// Wakes every waiter for good; used when Bareed shuts down.
    pub fn close(&self) {
        self.lock().1 = true;
        self.cv.notify_all();
    }
    pub fn current(&self) -> u64 {
        self.lock().0
    }
    pub fn closed(&self) -> bool {
        self.lock().1
    }
    /// Waits until the count moves past `seen`, the signal closes or `timeout`
    /// passes. Returns the count and whether the signal is closed.
    pub fn wait(&self, seen: u64, timeout: Duration) -> (u64, bool) {
        let guard = self.lock();
        let (guard, _) = self
            .cv
            .wait_timeout_while(guard, timeout, |s| s.0 == seen && !s.1)
            .unwrap_or_else(|e| e.into_inner());
        *guard
    }
}
thread_local! {
    /// What happens in the store just before a rule is read to be changed,
    /// once: a test's stand-in for a change saved in the meantime.
    #[cfg(test)]
    pub(crate) static BEFORE_RULE_CHANGE: std::cell::RefCell<Option<Box<dyn FnOnce(&Store)>>> = const { std::cell::RefCell::new(None) };
    #[cfg(test)]
    static BEFORE_MAIL_LOCK: std::cell::RefCell<Option<(Vec<u8>, std::sync::mpsc::Sender<()>)>> = const { std::cell::RefCell::new(None) };
    /// What became of a message cannot be stored.
    #[cfg(test)]
    pub(crate) static REFUSE_SEND_RESULTS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    #[cfg(test)]
    static REMOVAL_LOCKED: std::cell::Cell<Option<Box<dyn FnOnce()>>> = const { std::cell::Cell::new(None) };
    #[cfg(test)]
    pub(crate) static BEFORE_DROP_UNCERTAIN: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
    #[cfg(test)]
    pub(crate) static BEFORE_PRUNE_STALE_UNCERTAIN: std::cell::Cell<Option<Box<dyn FnOnce()>>> =
        const { std::cell::Cell::new(None) };
    #[cfg(test)]
    static ON_STORE_RETRY: std::cell::Cell<Option<std::sync::mpsc::Sender<()>>> = const { std::cell::Cell::new(None) };
    #[cfg(test)]
    static BEFORE_TX_COMMIT_HOOK: std::cell::Cell<
        Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    > = const { std::cell::Cell::new(None) };
    #[cfg(test)]
    static AFTER_TX_COMMIT_BEFORE_BUMP_HOOK: std::cell::Cell<
        Option<(std::sync::mpsc::Sender<()>, std::sync::mpsc::Receiver<()>)>,
    > = const { std::cell::Cell::new(None) };
    /// The store (by address) whose calendar signals this thread is holding
    /// back, and whether any were held. See `Store::calendar_batch`.
    static BATCH: std::cell::Cell<Option<(usize, bool)>> = const { std::cell::Cell::new(None) };
}
/// Calendar changes made on this thread are signalled once, on `flush` or
/// when the batch ends, instead of once per event.
pub struct CalendarBatch<'a>(&'a Store);
impl CalendarBatch<'_> {
    /// Signals the changes held so far, if any.
    pub fn flush(&self) {
        let held = BATCH.with(|b| match b.get() {
            Some((store, held)) if store == self.0.address() => {
                b.set(Some((store, false)));
                held
            }
            _ => false,
        });
        if held {
            self.0.calendar.bump();
        }
    }
}
impl Drop for CalendarBatch<'_> {
    fn drop(&mut self) {
        self.flush();
        BATCH.with(|b| b.set(None));
    }
}
// History lives only for the current session. Store the changed field, never a
// whole message (which may have acquired a new remote ID or body since).
struct UndoEdit {
    id: String,
    field: &'static str,
    expected: Value,
    inverse: Value,
}

impl UndoEdit {
    fn state(msg: &Value, field: &str) -> Value {
        match field {
            "pinned" | "flagged" => json!(msg[field] == true),
            "flag" if !msg[field].is_object() => json!({"flagStatus": if msg["flagged"] == true {"flagged"} else {"notFlagged"}}),
            "categories" => json!(crate::categories::names_of(msg)),
            _ => msg[field].clone(),
        }
    }

    fn capture(id: &str, action: &Value, before: &Value, after: &Value) -> Option<Self> {
        let (field, inverse) = match action["type"].as_str()? {
            "move" if !before["wakeAt"].is_number() && before["folder"].is_string() => {
                ("folder", json!({"type":"move","value":before["folder"]}))
            }
            "set importance" => (
                "importance",
                json!({"type":"set importance","value":before["importance"].as_str().unwrap_or("normal")}),
            ),
            "pin" | "unpin" => (
                "pinned",
                json!({"type":if before["pinned"] == true {"pin"} else {"unpin"}}),
            ),
            "flag" | "unflag" => (
                "flag",
                json!({
                    "type":if before["flagged"] == true {"flag"} else {"unflag"},
                    "followUp":Self::state(before, "flag")
                }),
            ),
            "mark read" | "mark unread" => (
                "isRead",
                json!({"type":if before["isRead"] == true {"mark read"} else {"mark unread"}}),
            ),
            "categorize" | "uncategorize" => (
                "categories",
                json!({
                    "type":if action["type"] == "categorize" {"uncategorize"} else {"categorize"},
                    "value":action["value"]
                }),
            ),
            _ => return None,
        };
        let expected = Self::state(after, field);
        (Self::state(before, field) != expected).then(|| Self {
            id: id.to_owned(), field, expected, inverse,
        })
    }
}

// A reply may finish after later actions. Reserve its place before sending.
pub(crate) fn undo_order() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);
    NEXT.fetch_add(1, Ordering::Relaxed)
}

struct UndoGroup {
    order: u64,
    edits: Vec<UndoEdit>,
    rule: Option<Value>,
    previous_rule: Option<Value>,
    /// The change that takes back a rule the same action made on the server.
    /// Only the server can make it, so it is handed back by `undo_mail_and_server`.
    server: Option<Value>,
    /// A folder change: the folder job that undoes it.
    folder: Option<Value>,
}
impl UndoGroup {
    fn record(self, stack: &mut std::collections::VecDeque<Self>) {
        let index = stack.partition_point(|g| g.order < self.order);
        stack.insert(index, self);
        if stack.len() > 32 { stack.pop_front(); }
    }
    /// A copy that can't be undone. It holds its place, so Undo says so
    /// instead of taking back the change before it unasked.
    fn final_copy() -> Self {
        Self { order: undo_order(), edits: vec![], rule: None, previous_rule: None, server: None, folder: None }
    }
    fn is_final_copy(&self) -> bool {
        self.edits.is_empty() && self.rule.is_none() && self.server.is_none() && self.folder.is_none()
    }
}
type MailHistory = std::sync::Arc<Mutex<std::collections::VecDeque<UndoGroup>>>;
pub(crate) fn physical_folder(role: &str, virtual_folder: bool) -> bool {
    !virtual_folder && !matches!(role, "label" | "all" | "starred" | "search")
}
pub(crate) fn physical_id(config: &Value, id: &str) -> bool {
    !id.is_empty() && config["folders"].as_array().is_some_and(|folders| folders.iter().any(|f|
        f["id"] == id && physical_folder(&val(f, "/role"), f["virtual"] == true)))
}
mod file_text;
pub use file_text::{FileText, Waiting, WaitingFile};
mod folders;
pub mod local;
mod mail_sorts;
mod recents;
pub use recents::SavedSearch;
mod search_more;
mod sizes;
pub mod unsaved_copy;
use search_more::Told;
pub use search_more::Missing;
mod ribbon;
pub(crate) use ribbon::PickedIn;
pub use mail_sorts::FolderSorts;

/// Keeps `Store::saving_sent_count` raised while a server-accepted send is
/// still saving its Sent copy.
pub struct SavingSentGuard<'a>(&'a Store);

impl Drop for SavingSentGuard<'_> {
    fn drop(&mut self) {
        self.0.saving_sent.fetch_sub(1, Ordering::AcqRel);
    }
}

pub struct Store {
    db: TransactionDB,
    cipher: Fernet,
    pub root: PathBuf,
    pub kept_at_startup: bool,
    pub revision: AtomicU64,
    pub sync_progress: Mutex<std::collections::HashMap<String, (String, u64)>>,
    /// Bumped on calendar changes only; see `Signal`.
    pub calendar: Signal,
    search_key: [u8; 32],
    search_v2_ready: AtomicBool,
    search_body_ready: AtomicBool,
    body_audit_done: AtomicBool,
    /// Attachments cannot be read safely on this computer; see `file_text`.
    files_unable: AtomicBool,
    /// This start noted that a file is being read; see `file_text`.
    reading_noted: Mutex<bool>,
    /// Index entries conversation merges have moved, for tests that bound it.
    #[cfg(test)]
    pub moved: AtomicU64,
    /// Whether `Store::open` ran physical compaction for the junk-filtered migration.
    #[cfg(test)]
    pub junk_compacted: bool,
    /// Runs inside `unqueue` once it has counted a message's queue, for
    /// tests that race another writer against it.
    #[cfg(test)]
    pub unqueue_hook: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// Runs inside `settle` right after reading the unlocked remote-ownership
    /// hint and locking `record(Mail, id)`, for tests that race remote-key
    /// ownership changes against `settle`.
    #[cfg(test)]
    pub settle_hook: Mutex<Option<Box<dyn Fn() + Send>>>,
    /// Runs inside `ack_with_folder` right after reading the unlocked
    /// remote-ownership hint and locking `record(Mail, id)`, receiving the
    /// 0-based retry attempt number.
    #[cfg(test)]
    pub ack_hook: Mutex<Option<Box<dyn Fn(usize) + Send>>>,
    /// One-shot hook run inside `merge_remote_once` / `remove_remote_once` right
    /// after locking the hinted `record(Mail, id)` and before locking `remote`.
    #[cfg(test)]
    pub remote_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// One-shot hook run inside `clean_up` right before the write transaction
    /// locks candidate and superseding messages, for concurrency tests.
    #[cfg(test)]
    pub cleanup_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// Runs inside `audit_body_index` right after taking its snapshot and before
    /// deleting candidate orphans, so tests can race a concurrent ingest against it.
    #[cfg(test)]
    pub audit_orphan_hook: Mutex<Option<Box<dyn FnOnce() + Send>>>,
    /// RocksDB deadlock errors seen during retries, for lock-order regression tests.
    #[cfg(test)]
    pub deadlocks: AtomicU64,
    /// Optional message ID forced to fail in `index_batch` to test `reindex` deferral.
    #[cfg(test)]
    pub fail_index_id: Mutex<Option<String>>,
    /// Per-query item cap for the bounded unmigrated-remainder scan during v2 backfill.
    #[cfg(test)]
    pub unmigrated_scan_cap: std::sync::atomic::AtomicUsize,
    /// Count of `brief` rows unpacked by the pending-purge brief migration,
    /// used to prove `Store::open` does not scan briefs and resumed / empty-store
    /// runs skip already-covered or empty work.
    #[cfg(test)]
    pub pending_purge_briefs_unpacked: std::sync::atomic::AtomicUsize,
    pub inline_cache: Mutex<crate::jobs::InlineCache>,
    /// Per account, bumped when a change to automatic replies starts and
    /// when it is stored; see `store_auto_replies`.
    auto_reply_versions: Mutex<std::collections::HashMap<String, u64>>,
    /// Per-account master-category edit serialization and sync version tracking.
    category_accounts: Mutex<std::collections::HashMap<String, std::sync::Arc<CategoryAccountState>>>,
    /// Per-(account, event) locks serializing calendar category toggles and edits.
    event_locks: Mutex<std::collections::HashMap<(String, String), std::sync::Arc<EventLockState>>>,
    folder_dispatch: Mutex<std::collections::HashMap<String, std::sync::Arc<Mutex<()>>>>,
    folder_events: Mutex<std::collections::BTreeMap<(String, String), Value>>,
    mail_history: Mutex<std::collections::HashMap<String, MailHistory>>,
    pub(crate) mail_retries: crate::timed::Retries,
    pub(crate) online: crate::timed::Online,
    /// In-flight sends that the server already accepted while Bareed is still
    /// saving a copy to Sent (IMAP APPEND). In-memory only: after a crash the
    /// draft is already settled as sent and must never be resent.
    saving_sent: std::sync::atomic::AtomicUsize,
    /// Which copies of unsaved drafts are over; see `unsaved_copy`.
    unsaved_copies: Mutex<unsaved_copy::Copies>,
    /// Per account, bumped when a user Focused Inbox sender override starts
    /// and when it is stored; prevents a concurrent sync from wiping it with
    /// a stale list from Microsoft Graph.
    override_versions: Mutex<std::collections::HashMap<String, u64>>,
    /// Live in-memory mirror of `settings/ask-before-pictures`, published
    /// synchronously from the UI thread before background persistence finishes.
    ask_before_pictures: std::sync::atomic::AtomicBool,
    /// Monotonic revision of UI-thread Privacy toggle publications so older
    /// background persistence writes never clobber a newer runtime toggle.
    ask_before_pictures_rev: AtomicU64,
    /// Opt-in: ask before loading pictures from senders the user has never
    /// written to (default false, SEC-16).
    ask_pictures_unknown_senders: std::sync::atomic::AtomicBool,
    ask_pictures_unknown_senders_rev: AtomicU64,
    /// Opt-in user proxy URL (SOCKS5 or HTTP) for picture fetches only (default empty, SEC-16).
    picture_proxy: Mutex<String>,
    picture_proxy_rev: AtomicU64,
    /// Live in-memory mirror of `settings/show-sender-logos` (default true).
    show_sender_logos: std::sync::atomic::AtomicBool,
    /// Monotonic revision of UI-thread BIMI toggle publications.
    show_sender_logos_rev: AtomicU64,
    /// Live in-memory mirror of `settings/bimi-use-doh` (opt-in Cloudflare/Google DoH, default false).
    bimi_use_doh: std::sync::atomic::AtomicBool,
    /// Monotonic revision of UI-thread BIMI DoH toggle publications.
    bimi_use_doh_rev: AtomicU64,
    /// Live in-memory mirror of `settings/contact-photos`, published
    /// synchronously from the UI thread before background persistence finishes.
    show_contact_photos: std::sync::atomic::AtomicBool,
    show_contact_photos_rev: AtomicU64,
    /// Live in-memory mirror of `settings/undo-send-seconds` (0 = Off, clamped 0..=10).
    undo_send_seconds: std::sync::atomic::AtomicU8,
    undo_send_seconds_rev: AtomicU64,
    /// Monotonic epoch bumped whenever sender picture permissions, blocked/safe
    /// sender lists, or the Privacy toggle change so active picture downloads
    /// invalidate immediately and recheck authorization before each HTTP fetch.
    picture_policy_epoch: AtomicU64,
    /// Monotonic epoch bumped ONLY for global BIMI policy changes (such as the
    /// show-sender-logos toggle), never for unrelated message or single-sender updates.
    bimi_policy_epoch: AtomicU64,
    /// Per-message BIMI metadata stamps bumped only for the specific `(account, id)`
    /// whose BIMI-relevant fields changed, so updating one message never invalidates
    /// another row's cached logo.
    bimi_message_stamps: std::sync::RwLock<std::collections::HashMap<(String, String), u64>>,
    /// Bounded set of `(account, id)` messages whose BIMI stamp has actually been
    /// observed (cached, probed, or queried). Bulk prunes skip stamping unobserved
    /// deleted messages so pruning >16k old messages never overflows `bimi_message_stamps`
    /// and wipes unrelated cached logos.
    bimi_observed_messages: std::sync::RwLock<std::collections::HashSet<(String, String)>>,
    /// Per-message refcount of transactions currently mid-commit (marked right
    /// before `inner.commit()` and cleared right after `bump_bimi_message_stamp`).
    /// While > 0, BIMI cache reads miss so the old positive logo is never served
    /// during the window between RocksDB commit and stamp publication.
    bimi_pending_commits: std::sync::RwLock<std::collections::HashMap<(String, String), usize>>,
    /// Lock-free count of in-flight transactions holding `PendingBimiGuard` entries,
    /// allowing `is_bimi_message_pending` to skip the RwLock + map lookup when 0.
    bimi_pending_count: std::sync::atomic::AtomicUsize,
    /// Per-sender/domain BIMI stamps bumped when a single sender or domain is blocked,
    /// unblocked, or has picture permission changed — keeping unrelated senders cached.
    bimi_sender_stamps: std::sync::RwLock<std::collections::HashMap<(String, String), u64>>,
    /// Monotonic sequence source for `bimi_message_stamps` and `bimi_sender_stamps`.
    bimi_stamp_seq: AtomicU64,
    /// True once `settings/contact-index-done` has been verified or backfilled.
    contact_index_ready: std::sync::atomic::AtomicBool,
    /// The background parts using this store, named when an update waits for them.
    pub holders: crate::holders::Holders,
    /// Holds this store's share of the process-wide RocksDB open-file budget
    /// (dropped last, after `db` closes all SST handles).
    _fd_lease: FdLease<'static>,
}

const MAX_OPEN_FILES_MIN: u64 = 20;
const MAX_OPEN_FILES_CAP: u64 = 256;
const NOFILE_HEADROOM: u64 = 128;
const CONSERVATIVE_NOFILE_FALLBACK: u64 = 256;
/// Brief wait for another store in the same process to release FD budget
/// before opening in overdraft (only runs off the UI thread).
const FD_POOL_WAIT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(unix), allow(dead_code))]
pub(crate) enum NofileLimit {
    /// Known finite soft `RLIMIT_NOFILE`.
    Finite(u64),
    /// Effectively unbounded (`RLIM_INFINITY` on Unix, or Windows).
    Unlimited,
    /// `getrlimit` failed; fall back to a conservative 256 soft limit (budget 128).
    Unknown,
}

static FD_POOL: FdPool = FdPool::new();

struct FdPoolState {
    /// Sum of effective RocksDB `max_open_files` across all live finite-budget
    /// stores (including overdraft leases).
    reserved: u64,
    /// Portion of `reserved` granted above the remaining budget when fewer than
    /// `MAX_OPEN_FILES_MIN` (20) descriptors remained.
    overdraft: u64,
}

/// Process-wide cooperative budget for RocksDB `max_open_files`.
///
/// Note: RocksDB's LRU table cache is non-strict (`strict_capacity_limit` is
/// false by default, so pinned iterators can briefly hold handles above the
/// configured limit), and RocksDB clamps positive `max_open_files` to at least
/// 20. This pool is therefore a truthful budget rather than a hard kernel cap.
struct FdPool {
    state: Mutex<FdPoolState>,
    released: Condvar,
}

struct FdLease<'a> {
    pool: &'a FdPool,
    reserved: u64,
    overdraft: u64,
}

impl Drop for FdLease<'_> {
    fn drop(&mut self) {
        if self.reserved > 0 || self.overdraft > 0 {
            let mut state = self.pool.state.lock().unwrap_or_else(|e| e.into_inner());
            state.reserved -= self.reserved;
            state.overdraft -= self.overdraft;
            drop(state);
            self.pool.released.notify_all();
        }
    }
}

/// Aggregate RocksDB open-file budget for the process (`soft - 128`), or `None`
/// when open files are unbounded (Windows / `RLIM_INFINITY`). If the limit
/// cannot be read, assume a conservative 256 (budget 128).
fn aggregate_fd_budget(limit: NofileLimit) -> Option<u64> {
    match limit {
        NofileLimit::Unlimited => None,
        NofileLimit::Finite(soft) => Some(soft.saturating_sub(NOFILE_HEADROOM)),
        NofileLimit::Unknown => Some(CONSERVATIVE_NOFILE_FALLBACK.saturating_sub(NOFILE_HEADROOM)),
    }
}

impl FdPool {
    const fn new() -> Self {
        Self {
            state: Mutex::new(FdPoolState {
                reserved: 0,
                overdraft: 0,
            }),
            released: Condvar::new(),
        }
    }

    #[cfg(test)]
    fn snapshot(&self) -> (u64, u64) {
        let s = self.state.lock().unwrap_or_else(|e| e.into_inner());
        (s.reserved, s.overdraft)
    }

    /// Reserves the exact effective `max_open_files` RocksDB will use
    /// (`clamp(min(256, remaining), 20, 256)`). If fewer than 20 remain, waits
    /// briefly (off the UI thread) for a concurrent store to drop; if none
    /// releases in time, opens anyway with 20 and records the excess in
    /// `overdraft`. Never fails an open.
    fn acquire(&self, limit: NofileLimit) -> (FdLease<'_>, i32) {
        self.acquire_with_wait(limit, FD_POOL_WAIT)
    }

    fn acquire_with_wait(&self, limit: NofileLimit, wait: Duration) -> (FdLease<'_>, i32) {
        let Some(budget) = aggregate_fd_budget(limit) else {
            return (
                FdLease {
                    pool: self,
                    reserved: 0,
                    overdraft: 0,
                },
                MAX_OPEN_FILES_CAP as i32,
            );
        };
        let deadline = (!wait.is_zero()).then(|| std::time::Instant::now() + wait);
        let mut state = self.state.lock().unwrap_or_else(|e| e.into_inner());
        loop {
            let remaining = budget.saturating_sub(state.reserved);
            if remaining >= MAX_OPEN_FILES_MIN {
                let take = remaining.min(MAX_OPEN_FILES_CAP);
                state.reserved += take;
                return (
                    FdLease {
                        pool: self,
                        reserved: take,
                        overdraft: 0,
                    },
                    take as i32,
                );
            }
            let Some(until) = deadline else {
                break;
            };
            if budget < MAX_OPEN_FILES_MIN || state.reserved == 0 {
                break;
            }
            let Some(left) = until.checked_duration_since(std::time::Instant::now()) else {
                break;
            };
            if left.is_zero() {
                break;
            }
            let (next, result) = self
                .released
                .wait_timeout(state, left)
                .unwrap_or_else(|e| e.into_inner());
            state = next;
            if result.timed_out() {
                break;
            }
        }
        let remaining = budget.saturating_sub(state.reserved);
        if remaining >= MAX_OPEN_FILES_MIN {
            let take = remaining.min(MAX_OPEN_FILES_CAP);
            state.reserved += take;
            return (
                FdLease {
                    pool: self,
                    reserved: take,
                    overdraft: 0,
                },
                take as i32,
            );
        }
        let take = MAX_OPEN_FILES_MIN;
        let over = take.saturating_sub(remaining);
        state.reserved += take;
        state.overdraft += over;
        (
            FdLease {
                pool: self,
                reserved: take,
                overdraft: over,
            },
            take as i32,
        )
    }
}

fn effective_nofile_limit() -> NofileLimit {
    #[cfg(unix)]
    {
        crate::unix::raise_nofile_limit()
    }
    #[cfg(not(unix))]
    {
        NofileLimit::Unlimited
    }
}
/// Error returned when a per-account picture block/allow list reaches its 1,024-sender cap.
#[derive(Debug)]
pub struct PictureLimitReached;
impl std::fmt::Display for PictureLimitReached {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::i18n::tr("The 1,024-sender picture list limit has been reached."))
    }
}
impl std::error::Error for PictureLimitReached {}
/// Error returned by [`Store::cache_policy_headers`] when the target message was
/// deleted or moved to a different remote key before policy headers were stored.
#[derive(Debug)]
pub struct PolicyTargetGone(&'static str);
impl std::fmt::Display for PolicyTargetGone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.0)
    }
}
impl std::error::Error for PolicyTargetGone {}
/// Per-transaction / per-batch cache of decrypted account metadata, deferred
/// `tabstat` counter deltas, and sorted correspondent keys to write once at
/// the end of the transaction after all record locks are held.
#[derive(Clone, Default)]
pub(crate) struct AccountMeta {
    provider: Option<String>,
    receiving_provider: crate::pictures::ReceivingProvider,
    trusted_auth_host: Option<String>,
    own_domain: String,
    own_tenant: Option<crate::pictures::OwnTenant>,
    sent_folders: BTreeSet<String>,
    /// Only server-assigned special-use or provider well-known Sent/Drafts/Outbox folder IDs.
    own_mail_folders: BTreeSet<String>,
    /// Account's own normalized primary address, `@`-username, and configured/provider aliases.
    own_addresses: Vec<String>,
    all_mail: BTreeSet<String>,
    junk_folders: BTreeSet<String>,
}
impl AccountMeta {
    fn targets_all_mail(&self, action: &Value) -> bool {
        self.provider.as_deref() == Some("imap")
            && action["value"].as_str().is_some_and(|id| self.all_mail.contains(id))
    }
    fn is_sent(&self, folder: &str) -> bool {
        folder.eq_ignore_ascii_case("sent")
            || folder.eq_ignore_ascii_case("sent items")
            || folder.eq_ignore_ascii_case("sent mail")
            || self.sent_folders.contains(folder)
    }
    /// True only when `folder` has trusted server/provider own-mail role provenance AND
    /// `raw_from` is a clean, photo-eligible address belonging to this account (primary or alias).
    fn is_own_mail(&self, folder: &str, raw_from: &str) -> bool {
        self.own_mail_folders.contains(folder)
            && crate::pictures::is_own_sender(raw_from, &self.own_addresses)
    }
    fn is_junk_folder(&self, folder: &str) -> bool {
        self.junk_folders.contains(folder)
            || crate::pictures::is_junk_folder(folder, "", self.receiving_provider)
    }
}
/// Per-message caching helper for IDN look-alike domain lookups so IDN-heavy
/// messages scan contact records at most once.
pub(crate) struct KnownDomainMatcher<'a> {
    store: &'a Store,
    account: &'a str,
    results: std::cell::RefCell<std::collections::HashMap<(String, String), bool>>,
    contact_domains: std::cell::RefCell<Option<std::collections::HashMap<String, Vec<String>>>>,
}

impl<'a> KnownDomainMatcher<'a> {
    pub(crate) fn matches(&self, skel: &str, ascii_domain: &str) -> bool {
        if skel.is_empty() {
            return false;
        }
        let cache_key = (skel.to_owned(), ascii_domain.to_owned());
        if let Some(&cached) = self.results.borrow().get(&cache_key) {
            return cached;
        }
        let k = key(&[
            "correspondent_dom",
            self.account,
            &self.store.correspondent_domain_tag(skel),
        ]);
        if let Ok(Some(raw)) = self.store.db.get(&k) {
            if let Ok(v) = self.store.unpack(&raw) {
                if let Some(known) = v.as_str() {
                    if known != ascii_domain {
                        self.results.borrow_mut().insert(cache_key, true);
                        return true;
                    }
                }
            }
        }
        let mut contact_domains = self.contact_domains.borrow_mut();
        let map = contact_domains
            .get_or_insert_with(|| self.store.load_contact_domain_skeletons(self.account));
        let matched = map
            .get(skel)
            .is_some_and(|domains| domains.iter().any(|d| d != ascii_domain));
        self.results.borrow_mut().insert(cache_key, matched);
        matched
    }
}

#[derive(Default)]
struct WriteBatchCtx {
    accounts: std::collections::HashMap<String, AccountMeta>,
    tab_deltas: std::collections::BTreeMap<(String, String, &'static str), (i64, i64)>,
    correspondents: BTreeSet<Vec<u8>>,
    correspondent_domains: std::collections::BTreeMap<Vec<u8>, String>,
    queued: Vec<(String, String, Value)>,
    dirty_deletes: BTreeSet<(String, String)>,
    skip_rule_touch: bool,
}
fn is_inbox_folder(config: &Value, folder: &str) -> bool {
    folder.eq_ignore_ascii_case("inbox")
        || config["folders"].as_array().into_iter().flatten().any(|f| {
            val(f, "/role").eq_ignore_ascii_case("inbox") && val(f, "/id") == folder
        })
}
fn is_junk_folder_in_config(config: &Value, folder: &str) -> bool {
    if folder.is_empty() {
        return false;
    }
    let provider = crate::pictures::ReceivingProvider::from_account_config(config);
    if crate::pictures::is_junk_folder(folder, "", provider) {
        return true;
    }
    let Some(folders) = config["folders"].as_array() else {
        return false;
    };
    let Some(entry) = folders.iter().find(|f| val(f, "/id") == folder) else {
        return false;
    };
    let role = val(entry, "/role").to_ascii_lowercase();
    if role == "junk"
        || role == "spam"
        || crate::pictures::is_junk_folder_name(&val(entry, "/name"))
    {
        return true;
    }
    let mut parent_id = val(entry, "/parentFolderId");
    let mut hops = 0usize;
    while !parent_id.is_empty() && hops < 16 {
        hops += 1;
        let Some(parent) = folders.iter().find(|f| val(f, "/id") == parent_id) else {
            break;
        };
        let prole = val(parent, "/role").to_ascii_lowercase();
        if prole == "junk"
            || prole == "spam"
            || crate::pictures::is_junk_folder_name(&val(parent, "/name"))
        {
            return true;
        }
        parent_id = val(parent, "/parentFolderId");
    }
    false
}
#[derive(Default)]
struct ArchiveEdits {
    // Whether the edit came from the retiring source, and the action itself.
    retained: Vec<(bool, Value)>,
    // Source edits that must receive fresh sequences after a folder job.
    deferred: Vec<Value>,
}
struct PendingBimiGuard<'a> {
    store: &'a Store,
    stamps: &'a BTreeSet<(String, String)>,
    active: bool,
}
impl<'a> PendingBimiGuard<'a> {
    fn enter(store: &'a Store, stamps: &'a BTreeSet<(String, String)>) -> Self {
        let active = !stamps.is_empty();
        if active {
            // Increment atomic counter BEFORE inserting keys so readers observing
            // count == 0 are guaranteed no commit has entered the pending window.
            store.bimi_pending_count.fetch_add(1, Ordering::SeqCst);
            if let Ok(mut m) = store.bimi_pending_commits.write() {
                for key in stamps {
                    *m.entry(key.clone()).or_insert(0) += 1;
                }
            }
        }
        Self {
            store,
            stamps,
            active,
        }
    }
}
impl Drop for PendingBimiGuard<'_> {
    fn drop(&mut self) {
        if self.active {
            if let Ok(mut m) = self.store.bimi_pending_commits.write() {
                for key in self.stamps {
                    if let Some(count) = m.get_mut(key) {
                        *count = count.saturating_sub(1);
                        if *count == 0 {
                            m.remove(key);
                        }
                    }
                }
            }
            // Decrement atomic counter AFTER removing keys so readers see the map
            // entries for the entire pending window.
            self.store.bimi_pending_count.fetch_sub(1, Ordering::Release);
        }
    }
}
struct Tx<'a> {
    inner: Transaction<'a, TransactionDB>,
    store: &'a Store,
    pending_bimi_stamps: std::cell::RefCell<BTreeSet<(String, String)>>,
    pending_bimi_deletes: std::cell::RefCell<BTreeSet<(String, String)>>,
}
impl<'a> std::ops::Deref for Tx<'a> {
    type Target = Transaction<'a, TransactionDB>;
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}
impl<'a> Tx<'a> {
    fn queue_bimi_stamp(&self, account: &str, id: &str) {
        self.pending_bimi_stamps
            .borrow_mut()
            .insert((account.to_owned(), id.to_owned()));
    }
    /// Queues a bulk-deletion BIMI stamp that only writes to `bimi_message_stamps`
    /// if `(account, id)` was actually observed by BIMI, preventing large prunes
    /// from overflowing the 16,384 stamp cap and wiping unrelated cached logos.
    fn queue_bimi_delete_stamp(&self, account: &str, id: &str) {
        self.pending_bimi_deletes
            .borrow_mut()
            .insert((account.to_owned(), id.to_owned()));
    }
    fn commit(self) -> std::result::Result<(), rocksdb::Error> {
        let mut stamps = self.pending_bimi_stamps.into_inner();
        let deletes = self.pending_bimi_deletes.into_inner();
        let mut pending_keys = stamps.clone();
        for (account, id) in &deletes {
            let key = (account.clone(), id.clone());
            pending_keys.insert(key.clone());
            if self.store.is_bimi_message_observed(account, id) {
                stamps.insert(key);
            }
        }
        #[cfg(test)]
        if !pending_keys.is_empty() {
            if let Some((entered, release)) = BEFORE_TX_COMMIT_HOOK.take() {
                let _ = entered.send(());
                let _ = release.recv();
            }
        }
        // Mark ALL modified and deleted message keys pending BEFORE `inner.commit()`
        // and hold until AFTER `bump_bimi_message_stamps_batch` completes, so even
        // a delete that becomes observed concurrently during `inner.commit()` can
        // never briefly return a stale cached positive before its stamp bumps.
        let _pending = PendingBimiGuard::enter(self.store, &pending_keys);
        self.inner.commit()?;
        #[cfg(test)]
        if !pending_keys.is_empty() {
            if let Some((entered, release)) = AFTER_TX_COMMIT_BEFORE_BUMP_HOOK.take() {
                let _ = entered.send(());
                let _ = release.recv();
            }
        }
        // Re-check bulk deletes in case another thread observed `(account, id)`
        // concurrently during `inner.commit()`.
        for (account, id) in &deletes {
            let key = (account.clone(), id.clone());
            if !stamps.contains(&key) && self.store.is_bimi_message_observed(account, id) {
                stamps.insert(key);
            }
        }
        if !stamps.is_empty() {
            self.store.bump_bimi_message_stamps_batch(&stamps);
        }
        Ok(())
    }
}
// Length-prefixed components keep arbitrary provider IDs and folder names distinct.
fn key(parts: &[&str]) -> Vec<u8> {
    let mut out = Vec::new();
    for p in parts {
        out.extend_from_slice(&(p.len() as u32).to_be_bytes());
        out.extend_from_slice(p.as_bytes());
    }
    out
}
fn prefix_upper(prefix: &[u8]) -> Option<Vec<u8>> {
    let mut upper = prefix.to_vec();
    while upper.last() == Some(&255) {
        upper.pop();
    }
    if let Some(last) = upper.last_mut() {
        *last += 1;
        Some(upper)
    } else {
        None
    }
}
#[cfg(test)]
fn folders() -> Value {
    json!(["Inbox", "Sent", "Archive", "Trash"]
        .map(|name| json!({"id":name,"name":name,"role":name.to_lowercase(),"roleSource":"provider"})))
}
fn latest_id() -> String {
    format!("{:016x}{}", Utc::now().timestamp_micros(), uid())
}
impl Store {
    #[cfg(test)]
    pub fn test_held_write(&self) {
        self.seed().unwrap();
        let (tx_ready, rx_ready) = std::sync::mpsc::channel();
        let (release, held) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            scope.spawn(move || {
                let tx = self.tx();
                let k = key(&["settings", "theme"]);
                tx.get_for_update(&k, true).unwrap();
                tx.put(k, b"Dark").unwrap();
                tx_ready.send(()).unwrap();
                held.recv_timeout(std::time::Duration::from_secs(4))
                    .unwrap();
                tx.commit().unwrap();
            });
            rx_ready.recv().unwrap();
            assert_eq!(self.theme().unwrap(), "System");
            assert!(!self
                .mail("sample", "Inbox", "", 0, false, false, &|| false)
                .unwrap()
                .is_empty());
            self.save_item("unrelated", "tasks", json!({"title":"Independent writer"}))
                .unwrap();
            release.send(()).unwrap();
        });
    }
    #[cfg(test)]
    pub fn open(root: &Path) -> Result<Self> {
        Self::open_profile(root, true)
    }
    /// A synchronous WAL write also commits all preceding writes. TransactionDB
    /// does not expose flush_wal, so use a tombstone outside the record keys.
    pub fn sync_for_update(&self) -> Result<()> {
        let mut opts = rocksdb::WriteOptions::default();
        opts.set_sync(true);
        self.db.delete_opt(b"bareed-update-barrier", &opts)?;
        Ok(())
    }

    pub fn open_profile(root: &Path, custom: bool) -> Result<Self> {
        Self::open_profile_with_pool(
            root,
            custom,
            &FD_POOL,
            effective_nofile_limit(),
            #[cfg(test)]
            vault::open_memory,
        )
    }

    // The ignored native window fixture shares its profile with a release executable.
    #[cfg(all(test, windows))]
    pub(crate) fn open_for_native_window(root: &Path) -> Result<Self> {
        Self::open_profile_with_pool(root, true, &FD_POOL, effective_nofile_limit(), vault::open)
    }
    fn open_profile_with_pool(
        root: &Path,
        custom: bool,
        pool: &'static FdPool,
        limit: NofileLimit,
        #[cfg(test)] open_vault: fn(&Path) -> Result<Fernet>,
    ) -> Result<Self> {
        let (fd_lease, max_open_files) = pool.acquire(limit);
        #[cfg(windows)]
        let _ = crate::security::windows::prefer_user_owner();
        crate::security::profile(root, custom)?;
        #[cfg(not(test))]
        let cipher = vault::open(root)?;
        #[cfg(test)]
        let cipher = open_vault(root)?;
        crate::security::database(&root.join("mail.rocks"))?;
        let mut opts = Options::default();
        opts.create_if_missing(true);
        opts.set_write_buffer_size(2 << 20);
        opts.set_max_write_buffer_number(3);
        opts.set_max_background_jobs(2);
        // RocksDB defaults table_cache_numshardbits to 6 (64 shards); with a
        // small max_open_files that leaves one slot per shard and thrashes SST
        // opens whenever two active files hash to the same shard. Keep the
        // table cache unsharded and reserve from the process-wide FD pool.
        opts.set_max_open_files(max_open_files);
        opts.set_table_cache_num_shard_bits(0);
        opts.set_max_total_wal_size(16 << 20);
        let mut table = BlockBasedOptions::default();
        table.set_block_cache(&Cache::new_lru_cache(4 << 20));
        table.set_bloom_filter(10.0, false);
        opts.set_block_based_table_factory(&table);
        let mut txn = TransactionDBOptions::default();
        txn.set_default_lock_timeout(2000);
        let db_path = root.join("mail.rocks");
        let db = TransactionDB::open(&opts, &txn, &db_path)?;
        crate::security::database(&db_path)?;
        let tag_key = key(&["settings", "search-key"]);
        let bytes = match db.get(&tag_key)? {
            Some(e) => cipher
                .decrypt(std::str::from_utf8(&e).map_err(|_| "Cannot open search key")?)
                .map_err(|_| "Cannot open search key")?,
            None => {
                let bytes = Zeroizing::new(Fernet::generate_key());
                db.put(&tag_key, cipher.encrypt(bytes.as_bytes()))?;
                bytes.as_bytes().to_vec()
            }
        };
        let search_key = Sha256::digest(Zeroizing::new(bytes).as_slice()).into();
        let ask_pictures = db
            .get(key(&["settings", "ask-before-pictures"]))?
            .as_deref()
            == Some(b"1");
        let ask_unknown_pictures = db
            .get(key(&["settings", "ask-pictures-unknown-senders"]))?
            .as_deref()
            == Some(b"1");
        let picture_proxy_val = match db.get(key(&["settings", "picture-proxy"]))? {
            None => String::new(),
            Some(raw) => std::str::from_utf8(&raw)
                .ok()
                .and_then(|s| cipher.decrypt(s).ok())
                .and_then(|plain| serde_json::from_slice::<String>(&plain).ok())
                // Fail closed if a stored proxy entry exists but is corrupt.
                .unwrap_or_else(|| "invalid://corrupt-picture-proxy".to_owned()),
        };
        let show_logos = db
            .get(key(&["settings", "show-sender-logos"]))?
            .as_deref()
            != Some(b"0");
        let bimi_use_doh = db
            .get(key(&["settings", "bimi-use-doh"]))?
            .as_deref()
            == Some(b"1");
        let contact_photos = db
            .get(key(&["settings", "contact-photos"]))?
            .as_deref()
            != Some(b"0");
        let undo_send_secs = db
            .get(key(&["settings", "undo-send-seconds"]))?
            .as_deref()
            .and_then(|b| std::str::from_utf8(b).ok())
            .and_then(|s| s.trim().parse::<u8>().ok())
            .map(|n| n.min(10))
            .unwrap_or(0);
        let mut store = Self {
            kept_at_startup: false,
            db,
            cipher,
            root: root.to_owned(),
            revision: AtomicU64::new(0),
            sync_progress: Default::default(),
            calendar: Signal::default(),
            search_key,
            search_v2_ready: AtomicBool::new(false),
            search_body_ready: AtomicBool::new(false),
            body_audit_done: AtomicBool::new(false),
            files_unable: AtomicBool::new(false),
            reading_noted: Mutex::new(false),
            #[cfg(test)]
            moved: AtomicU64::new(0),
            #[cfg(test)]
            junk_compacted: false,
            #[cfg(test)]
            unqueue_hook: Mutex::new(None),
            #[cfg(test)]
            settle_hook: Mutex::new(None),
            #[cfg(test)]
            ack_hook: Mutex::new(None),
            #[cfg(test)]
            remote_hook: Mutex::new(None),
            #[cfg(test)]
            cleanup_hook: Mutex::new(None),
            #[cfg(test)]
            audit_orphan_hook: Mutex::new(None),
            #[cfg(test)]
            deadlocks: AtomicU64::new(0),
            #[cfg(test)]
            fail_index_id: Mutex::new(None),
            #[cfg(test)]
            unmigrated_scan_cap: std::sync::atomic::AtomicUsize::new(UNMIGRATED_SCAN_MAX_ITEMS),
            #[cfg(test)]
            pending_purge_briefs_unpacked: std::sync::atomic::AtomicUsize::new(0),
            inline_cache: Default::default(),
            folder_dispatch: Default::default(),
            folder_events: Default::default(),
            mail_history: Default::default(),
            mail_retries: Default::default(),
            online: Default::default(),
            saving_sent: std::sync::atomic::AtomicUsize::new(0),
            unsaved_copies: Default::default(),
            auto_reply_versions: Default::default(),
            category_accounts: Default::default(),
            event_locks: Default::default(),
            override_versions: Default::default(),
            ask_before_pictures: std::sync::atomic::AtomicBool::new(ask_pictures),
            ask_before_pictures_rev: AtomicU64::new(0),
            ask_pictures_unknown_senders: std::sync::atomic::AtomicBool::new(ask_unknown_pictures),
            ask_pictures_unknown_senders_rev: AtomicU64::new(0),
            picture_proxy: Mutex::new(picture_proxy_val),
            picture_proxy_rev: AtomicU64::new(0),
            show_sender_logos: std::sync::atomic::AtomicBool::new(show_logos),
            show_sender_logos_rev: AtomicU64::new(0),
            bimi_use_doh: std::sync::atomic::AtomicBool::new(bimi_use_doh),
            bimi_use_doh_rev: AtomicU64::new(0),
            show_contact_photos: std::sync::atomic::AtomicBool::new(contact_photos),
            show_contact_photos_rev: AtomicU64::new(0),
            undo_send_seconds: std::sync::atomic::AtomicU8::new(undo_send_secs),
            undo_send_seconds_rev: AtomicU64::new(0),
            picture_policy_epoch: AtomicU64::new(0),
            bimi_policy_epoch: AtomicU64::new(0),
            bimi_message_stamps: std::sync::RwLock::new(std::collections::HashMap::new()),
            bimi_observed_messages: std::sync::RwLock::new(std::collections::HashSet::new()),
            bimi_pending_commits: std::sync::RwLock::new(std::collections::HashMap::new()),
            bimi_pending_count: std::sync::atomic::AtomicUsize::new(0),
            bimi_sender_stamps: std::sync::RwLock::new(std::collections::HashMap::new()),
            bimi_stamp_seq: AtomicU64::new(0),
            contact_index_ready: std::sync::atomic::AtomicBool::new(false),
            holders: Default::default(),
            _fd_lease: fd_lease,
        };
        // Retire only the built-in account. Keep any user-created drafts and
        // organizer records in the encrypted profile, outside the account list.
        let demo = key(&["account", "sample"]);
        if let Some(data) = store.db.get(&demo)? {
            if store.unpack(&data)?["provider"] == "sample" {
                store.db.delete(demo)?;
            }
        }
        // A token cache that can't be read only means that account signs in again.
        #[cfg(windows)]
        let _ = store.adopt_msal_tokens();
        store.resync_outlook_for_html()?;
        store.check_outlook_sync_schema()?;
        store.index_queue()?;
        store.plan_outlook_conversations()?;
        store.migrate_focused_tag_domains()?;
        store.migrate_all_sweep_rules()?;
        store.keep_hidden_calendars_silent()?;
        store.note_no_older_files()?;
        if store.migrate_junk_filtered()? {
            // Physically compact tombstones of unkeyed legacy hashes out of SSTs
            // (TransactionDB doesn't expose compact_range directly in rocksdb 0.24).
            let Self {
                kept_at_startup,
                db,
                cipher,
                root,
                revision,
                calendar,
                search_key,
                search_v2_ready,
                search_body_ready,
                body_audit_done,
                files_unable,
                reading_noted,
                #[cfg(test)]
                moved,
                #[cfg(test)]
                junk_compacted: _,
                #[cfg(test)]
                unqueue_hook,
                #[cfg(test)]
                settle_hook,
                #[cfg(test)]
                ack_hook,
                #[cfg(test)]
                remote_hook,
                #[cfg(test)]
                cleanup_hook,
                #[cfg(test)]
                audit_orphan_hook,
                #[cfg(test)]
                deadlocks,
                #[cfg(test)]
                fail_index_id,
                #[cfg(test)]
                unmigrated_scan_cap,
                #[cfg(test)]
                pending_purge_briefs_unpacked,
                inline_cache,
                folder_dispatch,
                folder_events,
                mail_retries,
                online,
                saving_sent,
                unsaved_copies,
                mail_history,
                auto_reply_versions,
                category_accounts,
                event_locks,
                override_versions,
                sync_progress,
                ask_before_pictures,
                ask_before_pictures_rev,
                ask_pictures_unknown_senders,
                ask_pictures_unknown_senders_rev,
                picture_proxy,
                picture_proxy_rev,
                show_sender_logos,
                show_sender_logos_rev,
                bimi_use_doh,
                bimi_use_doh_rev,
                show_contact_photos,
                show_contact_photos_rev,
                undo_send_seconds,
                undo_send_seconds_rev,
                picture_policy_epoch,
                bimi_policy_epoch,
                bimi_message_stamps,
                bimi_observed_messages,
                bimi_pending_commits,
                bimi_pending_count,
                bimi_sender_stamps,
                bimi_stamp_seq,
                contact_index_ready,
                holders,
                _fd_lease,
            } = store;
            drop(db);
            let prefix = key(&["junk-filtered"]);
            let upper_bound = prefix_upper(&prefix);
            {
                let compact = rocksdb::DB::open(&opts, &db_path)?;
                compact.compact_range(Some(prefix.as_slice()), upper_bound.as_deref());
            }
            let db = TransactionDB::open(&opts, &txn, &db_path)?;
            crate::security::database(&db_path)?;
            db.put(key(&["settings", "junk-filtered-hmac"]), b"1")?;
            store = Self {
                kept_at_startup,
                db,
                cipher,
                root,
                revision,
                calendar,
                search_key,
                search_v2_ready,
                search_body_ready,
                body_audit_done,
                files_unable,
                reading_noted,
                #[cfg(test)]
                moved,
                #[cfg(test)]
                junk_compacted: true,
                #[cfg(test)]
                unqueue_hook,
                #[cfg(test)]
                settle_hook,
                #[cfg(test)]
                ack_hook,
                #[cfg(test)]
                remote_hook,
                #[cfg(test)]
                cleanup_hook,
                #[cfg(test)]
                audit_orphan_hook,
                #[cfg(test)]
                deadlocks,
                #[cfg(test)]
                fail_index_id,
                #[cfg(test)]
                unmigrated_scan_cap,
                #[cfg(test)]
                pending_purge_briefs_unpacked,
                inline_cache,
                folder_dispatch,
                folder_events,
                mail_retries,
                online,
                saving_sent,
                unsaved_copies,
                mail_history,
                auto_reply_versions,
                category_accounts,
                event_locks,
                override_versions,
                sync_progress,
                ask_before_pictures,
                ask_before_pictures_rev,
                ask_pictures_unknown_senders,
                ask_pictures_unknown_senders_rev,
                picture_proxy,
                picture_proxy_rev,
                show_sender_logos,
                show_sender_logos_rev,
                bimi_use_doh,
                bimi_use_doh_rev,
                show_contact_photos,
                show_contact_photos_rev,
                undo_send_seconds,
                undo_send_seconds_rev,
                picture_policy_epoch,
                bimi_policy_epoch,
                bimi_message_stamps,
                bimi_observed_messages,
                bimi_pending_commits,
                bimi_pending_count,
                bimi_sender_stamps,
                bimi_stamp_seq,
                contact_index_ready,
                holders,
                _fd_lease,
            };
        }
        // A profile without mail has nothing to index.
        let indexed = key(&["settings", "conversation-index"]);
        if store.db.get(&indexed)?.is_none() && store.rows(key(&["brief"])).next().is_none() {
            store.db.put(indexed, b"1")?;
        }
        let search = key(&["settings", "search-index-v2"]);
        if store.db.get(&search)?.is_none()
            && store.rows(key(&["brief"])).next().is_none()
            && store.rows(key(&["search"])).next().is_none()
            && store.rows(key(&["reindex"])).next().is_none()
        {
            store.db.put(&search, b"1")?;
        }
        let v2_done = store.db.get(&search)?.is_some()
            && store.rows(key(&["reindex"])).next().is_none();
        store.search_v2_ready.store(v2_done, Ordering::Release);
        let body_search = key(&["settings", "search-body-index-v2"]);
        if store.db.get(&body_search)?.is_none()
            && store.rows(key(&["brief"])).next().is_none()
            && store.rows(key(&["body-reindex"])).next().is_none()
        {
            store.db.put(&body_search, b"1")?;
        }
        let body_done = store.db.get(&body_search)?.is_some()
            && store.rows(key(&["body-reindex"])).next().is_none();
        store.search_body_ready.store(body_done, Ordering::Release);
        let focused_indexed = key(&["settings", "focused-index"]);
        if store.db.get(&focused_indexed)?.is_none() && store.rows(key(&["brief"])).next().is_none() {
            store.db.put(key(&["settings", "focused-correspondents-done"]), b"1")?;
            store.db.put(key(&["settings", "outlook-correspondents-done"]), b"1")?;
            store.db.put(focused_indexed, b"1")?;
        }
        let brief_policy_indexed = key(&["settings", "brief-policy-index-v2"]);
        if store.db.get(&brief_policy_indexed)?.is_none() && store.rows(key(&["brief"])).next().is_none() {
            store.db.put(brief_policy_indexed, b"1")?;
        }
        let purge_briefs = key(&["settings", "pending-purge-briefs-v1"]);
        if store.db.get(&purge_briefs)?.is_none() && store.rows(key(&["brief"])).next().is_none() {
            store.db.put(purge_briefs, b"1")?;
        }
        // Clean up expired print files from earlier runs at startup (Store::open runs off the UI thread).
        store.kept_at_startup = crate::print::sweep_root(root, crate::print::PRINT_LIFETIME);
        // Open runs on the storage worker before any provider job can claim a draft.
        for account in store.accounts()? {
            store.resume_folder_relocation(&account.id)?;
            store.recover_folders(&account.id)?;
            for row in store.rows(key(&["record", &account.id, "drafts"])) {
                let Ok(d) = store.unpack(&row?.1) else { continue };
                if d["delivery"] == "sending" {
                    let id = val(&d, "/id");
                    // Bareed was closed mid-send. Scheduled mail and what a
                    // rule sends keep to their own lists.
                    let own = d["sendAt"].is_number() || d["ruleSend"] == true;
                    let result = if d["serverSchedule"].is_string() {
                        "recover"
                    } else if d["handover"] == false && (d["sendAt"].is_number() || !own) {
                        // It never left, so it goes again by itself.
                        "retry"
                    } else {
                        "uncertain"
                    };
                    let settled = json!({"outbox":!own,"now":Utc::now().timestamp(),"error":"","recovered":true});
                    store.finish_send(&account.id, &id, result, settled)?;
                }
            }
        }
        Ok(store)
    }
    /// Profiles before HMAC-keyed `junk-filtered` keys stored unkeyed SHA-256
    /// digests in RocksDB keys. Wrap every legacy key with `search_key`
    /// (`v0:<HMAC>`) in bounded batches and delete the unkeyed keys once so no
    /// unkeyed hashes remain on disk while preserving every 90-day anti-loop mark.
    /// Uses a crash-safe multi-phase marker: every rewrite transaction writes
    /// `"migrating"` atomically with the wrapped keys and deletions, so a crash
    /// between batches or after the last batch commit before `"compact"` still
    /// resumes unfinished batches and requires compaction on reopen; `"compact"`
    /// is written once all batches finish, and `Store::open` writes `"1"` only
    /// after `compact_range` completes.
    /// Returns whether `Store::open` must run compaction.
    fn migrate_junk_filtered(&self) -> Result<bool> {
        let done = key(&["settings", "junk-filtered-hmac"]);
        let existing = self.db.get(&done)?;
        match existing.as_deref() {
            Some(b"1") => return Ok(false),
            Some(b"compact") => return Ok(true),
            _ => {}
        }
        let migrated = self.migrate_junk_filtered_rewrites(existing.as_deref() == Some(b"migrating"), None)?;
        if migrated {
            self.db.put(done, b"compact")?;
        } else {
            self.db.put(done, b"1")?;
        }
        Ok(migrated)
    }
    fn migrate_junk_filtered_rewrites(&self, started_migrating: bool, max_batches: Option<usize>) -> Result<bool> {
        const MIGRATE_BATCH: usize = 1000;
        let done = key(&["settings", "junk-filtered-hmac"]);
        let prefix = key(&["junk-filtered"]);
        let upper_bound = prefix_upper(&prefix);
        let mut after: Option<Vec<u8>> = None;
        let mut migrated = started_migrating;
        let mut batches_done = 0usize;
        loop {
            if max_batches.is_some_and(|limit| batches_done >= limit) {
                break;
            }
            let mut opts = ReadOptions::default();
            opts.set_iterate_lower_bound(prefix.clone());
            if let Some(u) = &upper_bound {
                opts.set_iterate_upper_bound(u.clone());
            }
            let from = after.as_deref().unwrap_or(&prefix);
            let mut batch = Vec::with_capacity(MIGRATE_BATCH);
            let mut last_key: Option<Vec<u8>> = None;
            for row in self.db.iterator_opt(IteratorMode::From(from, Direction::Forward), opts) {
                let (k, v) = row?;
                if after.as_deref() == Some(k.as_ref()) {
                    continue;
                }
                last_key = Some(k.to_vec());
                batch.push((k, v));
                if batch.len() >= MIGRATE_BATCH {
                    break;
                }
            }
            if batch.is_empty() {
                break;
            }
            let tx = self.tx();
            let mut dirty = false;
            for (k, v) in batch {
                let parts = split_key(&k);
                let (Some(account), Some(digest)) = (parts.get(1), parts.get(2)) else {
                    tx.delete(&k)?;
                    dirty = true;
                    continue;
                };
                let (Ok(account), Ok(digest)) = (std::str::from_utf8(account), std::str::from_utf8(digest)) else {
                    // Delete malformed non-UTF8 keys instead of failing Store::open.
                    tx.delete(&k)?;
                    dirty = true;
                    continue;
                };
                if digest.starts_with("v0:") || digest.starts_with("v1:") {
                    continue;
                }
                let wrapped = self.legacy_junk_filtered_key(account, digest);
                tx.put(wrapped, &v)?;
                tx.delete(&k)?;
                dirty = true;
            }
            if dirty {
                tx.put(&done, b"migrating")?;
                tx.commit()?;
                migrated = true;
                batches_done += 1;
            }
            after = last_key;
        }
        Ok(migrated)
    }
    /// Runs only the rewrite batches of `migrate_junk_filtered` (stopping before
    /// writing `"compact"` or running compaction) to simulate a crash mid-migration
    /// or right after the final rewrite commit.
    #[cfg(test)]
    pub fn migrate_junk_filtered_rewrites_only(&self, max_batches: Option<usize>) -> Result<bool> {
        let done = key(&["settings", "junk-filtered-hmac"]);
        let started = self.db.get(&done)?.as_deref() == Some(b"migrating");
        self.migrate_junk_filtered_rewrites(started, max_batches)
    }
    /// Keyed `junk-filtered` RocksDB key (`v1:<HMAC(search_key, basis)>`).
    fn junk_filtered_key(&self, account: &str, msg: &Value) -> Vec<u8> {
        let tag = crate::junk::identity(&self.search_key, msg);
        key(&["junk-filtered", account, &format!("v1:{tag}")])
    }
    /// Keyed migration lookup key (`v0:<HMAC(search_key, "junk-filtered-legacy\0" || legacy_sha256)>`).
    fn legacy_junk_filtered_key(&self, account: &str, legacy_hex: &str) -> Vec<u8> {
        use hmac::{Hmac, Mac};
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.search_key).unwrap();
        mac.update(b"junk-filtered-legacy\0");
        mac.update(legacy_hex.as_bytes());
        let wrapped = format!("v0:{:x}", mac.finalize().into_bytes());
        key(&["junk-filtered", account, &wrapped])
    }
    /// Makes the profile look as it was before HMAC migration of `junk-filtered` keys.
    #[cfg(test)]
    pub fn write_legacy_junk_filtered(&self, account: &str, msg: &Value, at: i64) -> Result<()> {
        let legacy = crate::junk::legacy_identity(msg);
        self.db.put(key(&["junk-filtered", account, &legacy]), at.to_be_bytes())?;
        self.db.delete(key(&["settings", "junk-filtered-hmac"]))?;
        Ok(())
    }
    /// Writes a raw key under the `junk-filtered` prefix (possibly non-UTF8) and
    /// clears the migration marker, for testing migration resilience.
    #[cfg(test)]
    pub fn write_raw_junk_filtered(&self, account: &[u8], digest: &[u8], at: i64) -> Result<()> {
        let mut raw = key(&["junk-filtered"]);
        raw.extend_from_slice(&(account.len() as u32).to_be_bytes());
        raw.extend_from_slice(account);
        raw.extend_from_slice(&(digest.len() as u32).to_be_bytes());
        raw.extend_from_slice(digest);
        self.db.put(raw, at.to_be_bytes())?;
        self.db.delete(key(&["settings", "junk-filtered-hmac"]))?;
        Ok(())
    }
    /// All raw third key components under `junk-filtered/<account>`, for tests.
    #[cfg(test)]
    pub fn junk_filtered_keys(&self, account: &str) -> Result<Vec<String>> {
        let mut out = vec![];
        for row in self.rows(key(&["junk-filtered", account])) {
            let (k, _) = row?;
            if let Some(part) = split_key(&k).get(2) {
                out.push(String::from_utf8_lossy(part).into_owned());
            }
        }
        Ok(out)
    }
    /// Reads the `junk-filtered-hmac` migration marker, for tests.
    #[cfg(test)]
    pub fn junk_filtered_migration_marker(&self) -> Result<Option<String>> {
        Ok(self
            .db
            .get(key(&["settings", "junk-filtered-hmac"]))?
            .map(|b| String::from_utf8_lossy(&b).into_owned()))
    }
    /// Sets the `junk-filtered-hmac` migration marker, for tests.
    #[cfg(test)]
    pub fn set_junk_filtered_migration_marker(&self, value: &str) -> Result<()> {
        self.db.put(key(&["settings", "junk-filtered-hmac"]), value.as_bytes())?;
        Ok(())
    }
    /// Schema version for `settings/queue-index`:
    /// - v1 (`"1"`): legacy `queued/<account>/<message>/<seq>` index (commit 9b73709)
    /// - v2 (`"2"`): unified `pending-message/<account>/<message>/<seq>` index
    const QUEUE_INDEX_VERSION: &'static [u8] = b"2";

    /// Profiles from before the unified `pending-message` queue index (including
    /// v1 profiles that wrote `settings/queue-index = "1"` for the old `queued`
    /// family) list each queued change under its message once, so a message's
    /// changes are found without reading the whole queue.
    fn index_queue(&self) -> Result<()> {
        let done = key(&["settings", "queue-index"]);
        if self.db.get(&done)?.as_deref() == Some(Self::QUEUE_INDEX_VERSION) {
            return Ok(());
        }
        for row in self.rows(key(&["pending"])) {
            let (k, v) = row?;
            let parts = split_key(&k);
            let (Some(account), Some(seq)) = (parts.get(1), parts.get(2)) else { continue };
            let id = val(&self.unpack(&v)?, "/message");
            let index = key(&[
                "pending-message",
                std::str::from_utf8(account)?,
                &id,
                std::str::from_utf8(seq)?,
            ]);
            if self.db.get(&index)?.is_none() {
                self.db.put(index, &k)?;
            }
        }
        for row in self.rows(key(&["queued"])) {
            self.db.delete(row?.0)?;
        }
        self.db.put(done, Self::QUEUE_INDEX_VERSION)?;
        Ok(())
    }
    /// Bareed 0.6.1 and earlier did not keep Outlook's conversation IDs.
    /// Each Outlook mailbox then fetches them once, folder by folder, with a
    /// light listing of IDs apart from the mail sync: its sync checkpoints
    /// stay, and no message is downloaded again.
    fn plan_outlook_conversations(&self) -> Result<()> {
        let done = key(&["settings", "outlook-conversations"]);
        if self.db.get(&done)?.is_some() {
            return Ok(());
        }
        for row in self.rows(key(&["account"])) {
            let config = self.unpack(&row?.1)?;
            if config["provider"] == "outlook" {
                self.db.put(key(&["backfill", &val(&config, "/id")]), self.pack(&json!({"done":[]})))?;
            }
        }
        self.db.put(done, b"1")?;
        Ok(())
    }
    /// Makes the profile look as Bareed 0.6.1 left it, for the conversation
    /// IDs of its Outlook mailboxes.
    #[cfg(test)]
    pub fn forget_outlook_conversations(&self) -> Result<()> {
        self.db.delete(key(&["settings", "outlook-conversations"]))?;
        self.plan_outlook_conversations()
    }
    /// The folders whose conversation IDs a mailbox has fetched, while it
    /// still has some to fetch.
    pub fn conversation_backfill(&self, account: &str) -> Result<Option<Value>> {
        self.db
            .get(key(&["backfill", account]))?
            .map(|v| Ok(self.unpack(&v)?["done"].clone()))
            .transpose()
    }
    /// Notes that one folder's conversation IDs are fetched.
    pub fn backfilled_folder(&self, account: &str, folder: &str, page: Option<&Value>) -> Result<()> {
        let k = key(&["backfill", account]);
        let Some(v) = self.db.get(&k)? else { return Ok(()) };
        let mut plan = self.unpack(&v)?;
        if let Some(done) = plan["done"].as_array_mut() {
            done.retain(|v| v["folder"] != folder);
            if let Some(page) = page {
                done.push(page.clone());
            } else if !done.contains(&json!(folder)) {
                done.push(json!(folder));
            }
        }
        self.db.put(k, self.pack(&plan))?;
        Ok(())
    }
    /// Every folder's conversation IDs are fetched.
    pub fn backfill_finished(&self, account: &str) -> Result<()> {
        self.db.delete(key(&["backfill", account]))?;
        Ok(())
    }
    /// Gives stored messages their Microsoft conversation IDs, as listed by
    /// remote ID, and moves them to that conversation. A conversation ID
    /// never changes, so messages with local changes still waiting for the
    /// server take it too. Returns how many messages changed.
    pub fn set_conversation_ids(&self, account: &str, listed: &[Value]) -> Result<usize> {
        self.retrying(|| {
            let tx = self.tx();
            let mut found = vec![];
            for m in listed {
                let (remote, conversation) = (val(m, "/id"), val(m, "/conversationId"));
                if remote.is_empty() || conversation.is_empty() {
                    continue;
                }
                if let Some(id) = tx.get(key(&["remote", account, &remote]))? {
                    found.push((String::from_utf8(id)?, remote, conversation));
                }
            }
            Self::sort_by_mail_key(account, &mut found, |(id, _, _)| id);
            found.dedup_by(|a, b| a.0 == b.0);
            // Lock all record keys up front in encoded record_key order before acquiring any
            // shared index/counter locks so concurrent writers cannot AB-BA deadlock.
            let mut locked = Vec::with_capacity(found.len());
            for (id, remote, conversation) in &found {
                let Some(bytes) = tx.get_for_update(Self::record_key(account, "Mail", id), true)? else {
                    continue;
                };
                locked.push((id.as_str(), remote.as_str(), conversation.as_str(), self.unpack(&bytes)?));
            }
            let mut ctx = WriteBatchCtx::default();
            let mut changed = 0;
            for (id, remote, conversation, old) in &locked {
                if old["remote"] != json!(remote) || val(old, "/conversationId") == *conversation {
                    continue;
                }
                let mut msg = old.clone();
                msg["conversationId"] = json!(conversation);
                self.write_mail_with(&tx, account, id, Some(old), &msg, &mut ctx)?;
                changed += 1;
            }
            if changed > 0 {
                self.flush_batch_ctx(&tx, &mut ctx)?;
                self.commit(tx)?;
            }
            Ok(changed)
        })
    }
    /// Phase 1 of the HMAC domain-separation migration (runs in `Store::open`):
    /// migrates any `override` keys stored under the legacy `conversation\0`
    /// prefix to `override\0` (never overwriting an existing new-domain key),
    /// deletes legacy `correspondent` keys, and atomically records a `"reseed"`
    /// phase marker in the same transaction so the startup indexer thread
    /// finishes reseeding IMAP/Proton correspondents off the startup path —
    /// safely resuming even if the process terminates right after deletion or
    /// partway through reseeding.
    fn migrate_focused_tag_domains(&self) -> Result<()> {
        let marker = key(&["settings", "focused-tag-domains"]);
        match self.db.get(&marker)?.as_deref() {
            Some(b"1") => return Ok(()),
            Some(b"reseed") => {
                // Older builds could leave a stale completion flag across a crash.
                self.db.delete(key(&["settings", "focused-correspondents-done"]))?;
                return Ok(());
            }
            _ => {}
        }
        let mut override_moves: Vec<(Vec<u8>, Vec<u8>, Vec<u8>)> = vec![];
        for row in self.rows(key(&["override"])) {
            let (old_k, raw) = row?;
            let parts = split_key(&old_k);
            if parts.len() != 3 {
                continue;
            }
            let account = String::from_utf8_lossy(parts[1]).into_owned();
            if let Ok(rec) = self.unpack(&raw) {
                // Same key as set_focused_override uses, so a look-alike never
                // moves onto the genuine sender's choice.
                let address = val(&rec, "/address");
                let addr = crate::rules::fold_address_raw(address.trim_matches(' '));
                if !addr.is_empty() {
                    let new_k = key(&["override", &account, &self.override_tag(&addr)]);
                    if old_k.as_ref() != new_k.as_slice() {
                        override_moves.push((old_k.to_vec(), new_k, raw.to_vec()));
                    }
                }
            }
        }
        let legacy_correspondents: Vec<Box<[u8]>> = self
            .rows(key(&["correspondent"]))
            .map(|r| r.map(|(k, _)| k))
            .collect::<std::result::Result<_, _>>()?;
        if override_moves.is_empty() && legacy_correspondents.is_empty() {
            self.db.put(marker, b"1")?;
            return Ok(());
        }
        let needs_reseed = !legacy_correspondents.is_empty();
        self.retrying(|| {
            let tx = self.tx();
            for (old_k, new_k, raw) in &override_moves {
                if tx.get(new_k)?.is_none() {
                    tx.put(new_k, raw)?;
                }
                tx.delete(old_k)?;
            }
            for old_k in &legacy_correspondents {
                tx.delete(old_k)?;
            }
            if needs_reseed {
                tx.delete(key(&["settings", "focused-correspondents-done"]))?;
            }
            tx.put(&marker, if needs_reseed { b"reseed".as_slice() } else { b"1".as_slice() })?;
            tx.commit()?;
            Ok(())
        })?;
        Ok(())
    }
    /// Phase 2 of the HMAC domain-separation migration (runs on the startup
    /// indexer thread): when the `"reseed"` phase marker is pending (even with
    /// zero correspondent keys present), reseeds `correspondent` keys from Sent
    /// folders for IMAP/Proton accounts and marks the migration complete.
    pub fn complete_focused_tag_migration(&self) -> Result<bool> {
        self.complete_focused_tag_migration_in(INDEX_BATCH, usize::MAX)
    }
    /// Like [`Self::complete_focused_tag_migration`], bounded by chunk `size`
    /// and `max_chunks` so tests can simulate termination partway through reseeding.
    pub fn complete_focused_tag_migration_in(&self, size: usize, max_chunks: usize) -> Result<bool> {
        let marker = key(&["settings", "focused-tag-domains"]);
        if self.db.get(&marker)?.as_deref() != Some(b"reseed") {
            return Ok(false);
        }
        let finished = self.seed_legacy_correspondents_in(size, max_chunks, false)?;
        if finished {
            self.finish_correspondent_seed(Some(&marker))?;
        }
        Ok(finished)
    }
    fn finish_correspondent_seed(&self, migration: Option<&[u8]>) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            tx.put(key(&["settings", "focused-correspondents-done"]), b"1")?;
            tx.put(key(&["settings", "outlook-correspondents-done"]), b"1")?;
            if let Some(marker) = migration {
                tx.put(marker, b"1")?;
            }
            tx.commit()?;
            Ok(())
        })
    }
    /// Whether the HMAC domain migration still has correspondent reseeding pending.
    #[cfg(test)]
    pub fn focused_tag_reseed_pending(&self) -> Result<bool> {
        Ok(self.db.get(key(&["settings", "focused-tag-domains"]))?.as_deref() == Some(b"reseed"))
    }
    /// One-time background upgrade for cached briefs created before
    /// `brief["pendingPurge"]` existed: legacy briefs stored the literal English
    /// `"Waiting to delete"` preview without a boolean marker. Scans briefs in
    /// bounded batches off the startup path, locks `Mail` records in encoded-key
    /// order before `brief` locks, updates matching briefs so they translate
    /// dynamically, and writes the completion marker only after the full scan
    /// succeeds. Returns `true` when complete, `false` if paused early.
    pub fn migrate_pending_purge_briefs(&self, cancelled: &impl Fn() -> bool) -> Result<bool> {
        self.migrate_pending_purge_briefs_in(INDEX_BATCH, usize::MAX, cancelled)
    }
    /// Like [`Self::migrate_pending_purge_briefs`], bounded by scan `batch_size`
    /// and `max_batches` so tests can verify incremental progress and deferred
    /// completion-marker writes.
    pub fn migrate_pending_purge_briefs_in(
        &self,
        batch_size: usize,
        max_batches: usize,
        cancelled: &impl Fn() -> bool,
    ) -> Result<bool> {
        let marker = key(&["settings", "pending-purge-briefs-v1"]);
        if self.db.get(&marker)?.is_some() {
            return Ok(true);
        }
        let checkpoint = key(&["settings", "pending-purge-briefs-v1-at"]);
        let batch_size = batch_size.max(1);
        let prefix = key(&["brief"]);
        let mut resume: Option<Vec<u8>> = self.db.get(&checkpoint)?;
        let mut batches_done = 0usize;

        loop {
            if cancelled() || batches_done >= max_batches {
                return Ok(false);
            }
            let mut bounds = ReadOptions::default();
            bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            let mode = match &resume {
                Some(at) => IteratorMode::From(at, Direction::Forward),
                None => IteratorMode::Start,
            };
            let mut scanned = 0usize;
            let mut last_key: Option<Vec<u8>> = None;
            let mut candidates: Vec<(String, String)> = Vec::new();
            let mut reached_end = true;

            for row in self.db.iterator_opt(mode, bounds) {
                let (k, raw) = row?;
                if resume.as_deref() == Some(&*k) {
                    continue;
                }
                if scanned >= batch_size {
                    reached_end = false;
                    break;
                }
                scanned += 1;
                last_key = Some(k.to_vec());
                #[cfg(test)]
                self.pending_purge_briefs_unpacked.fetch_add(1, Ordering::Relaxed);
                let Ok(brief) = self.unpack(&raw) else { continue };
                if brief["pendingPurge"] != true && brief["preview"] == "Waiting to delete" {
                    let parts = split_key(&k);
                    if parts.len() == 3 {
                        if let (Ok(account), Ok(id)) = (std::str::from_utf8(parts[1]), std::str::from_utf8(parts[2])) {
                            candidates.push((account.to_owned(), id.to_owned()));
                        }
                    }
                }
            }

            if !candidates.is_empty() {
                let mut acct_names: Vec<&str> = candidates.iter().map(|(a, _)| a.as_str()).collect();
                acct_names.sort();
                acct_names.dedup();
                let locks: Vec<_> = acct_names
                    .iter()
                    .map(|a| crate::jobs::account_lock(&self.root, a))
                    .collect();
                let _guards: Vec<_> = locks
                    .iter()
                    .map(|l| l.read().unwrap_or_else(|e| e.into_inner()))
                    .collect();
                let keyed = Self::ordered_index_batch(&candidates);
                self.retrying(|| {
                    let tx = self.tx();
                    // Phase 1: lock every Mail record in encoded-key order before any brief lock.
                    let mut brief_keys: Vec<Vec<u8>> = Vec::new();
                    for (mk, account, id) in &keyed {
                        let Some(mraw) = tx.get_for_update(mk, true)? else { continue };
                        let Ok(msg) = self.unpack(&mraw) else { continue };
                        if msg["pendingPurge"].is_string() {
                            brief_keys.push(key(&["brief", account, id]));
                        }
                    }
                    // Phase 2: lock and update matching briefs in encoded-key order.
                    brief_keys.sort();
                    let mut updated_any = false;
                    for bk in brief_keys {
                        let Some(braw) = tx.get_for_update(&bk, true)? else { continue };
                        let Ok(mut brief) = self.unpack(&braw) else { continue };
                        if brief["pendingPurge"] != true {
                            brief["pendingPurge"] = json!(true);
                            brief["preview"] = json!("");
                            tx.put(bk, self.pack(&brief))?;
                            updated_any = true;
                        }
                    }
                    if reached_end {
                        tx.delete(&checkpoint)?;
                        tx.put(&marker, b"1")?;
                    } else if let Some(ref k) = last_key {
                        tx.put(&checkpoint, k)?;
                    }
                    if updated_any {
                        self.commit(tx)
                    } else {
                        tx.commit()?;
                        Ok(())
                    }
                })?;
            } else if reached_end {
                self.retrying(|| {
                    let tx = self.tx();
                    tx.delete(&checkpoint)?;
                    tx.put(&marker, b"1")?;
                    tx.commit()?;
                    Ok(())
                })?;
            } else if let Some(ref k) = last_key {
                self.db.put(&checkpoint, k)?;
            }

            batches_done += 1;
            if reached_end {
                return Ok(true);
            }
            resume = last_key;
        }
    }
    #[cfg(test)]
    pub fn pending_purge_briefs_migrated(&self) -> Result<bool> {
        Ok(self.db.get(key(&["settings", "pending-purge-briefs-v1"]))?.is_some())
    }
    #[cfg(test)]
    pub fn simulate_legacy_pending_purge_brief(&self, account: &str, id: &str) -> Result<()> {
        let bk = key(&["brief", account, id]);
        let mut brief = self.unpack(&self.db.get(&bk)?.ok_or("Missing brief")?)?;
        if let Some(obj) = brief.as_object_mut() {
            obj.remove("pendingPurge");
            obj.insert("preview".into(), json!("Waiting to delete"));
        }
        self.db.put(&bk, self.pack(&brief))?;
        self.db.delete(key(&["settings", "pending-purge-briefs-v1"]))?;
        self.db.delete(key(&["settings", "pending-purge-briefs-v1-at"]))?;
        Ok(())
    }
    /// Older sanitized HTML has lost image sources. Refresh Graph bodies once
    /// through normal background sync. IMAP uses its UID inventory instead.
    fn resync_outlook_for_html(&self) -> Result<()> {
        let done = key(&["settings", "outlook-picture-bodies"]);
        if self.db.get(&done)?.is_some() {
            return Ok(());
        }
        for row in self.rows(key(&["account"])) {
            let config = self.unpack(&row?.1)?;
            if config["provider"] != "outlook" {
                continue;
            }
            let cursors: Vec<Box<[u8]>> = self
                .rows(key(&["cursor", &val(&config, "/id")]))
                .map(|r| r.map(|(k, _)| k))
                .collect::<std::result::Result<_, _>>()?;
            for cursor in cursors {
                self.db.delete(cursor)?;
            }
        }
        self.db.put(done, b"1")?;
        Ok(())
    }
    /// Drops saved Graph delta cursors for Outlook accounts whenever
    /// `graph::SYNC_SCHEMA_VERSION` advances (e.g. adding
    /// `inferenceClassification` to `$select`), so the next sync re-selects
    /// the new fields instead of replaying an older delta URL's `$select`.
    /// IMAP/Proton cursors are untouched.
    fn check_outlook_sync_schema(&self) -> Result<()> {
        let key_ver = key(&["settings", "outlook-sync-schema"]);
        let want = crate::provider::graph::SYNC_SCHEMA_VERSION.to_be_bytes();
        if self.db.get(&key_ver)?.as_deref() == Some(want.as_slice()) {
            return Ok(());
        }
        for row in self.rows(key(&["account"])) {
            let config = self.unpack(&row?.1)?;
            if config["provider"] != "outlook" {
                continue;
            }
            let cursors: Vec<Box<[u8]>> = self
                .rows(key(&["cursor", &val(&config, "/id")]))
                .map(|r| r.map(|(k, _)| k))
                .collect::<std::result::Result<_, _>>()?;
            for cursor in cursors {
                self.db.delete(cursor)?;
            }
        }
        self.db.put(key_ver, want)?;
        Ok(())
    }
    /// Bareed 0.4 and earlier kept Microsoft sign-ins in a DPAPI-protected
    /// MSAL cache next to the profile. Carry each Outlook account's refresh
    /// token over once, so upgrading doesn't ask everyone to sign in again,
    /// then clear the old copies. Runs at every open, so a cleanup that
    /// failed (a locked file, say) is simply tried again.
    #[cfg(windows)]
    fn adopt_msal_tokens(&self) -> Result<()> {
        let mut waiting = std::collections::HashSet::new();
        for row in self.rows(key(&["account"])) {
            let config = self.unpack(&row?.1)?;
            let client = val(&config, "/clientId");
            let home = val(&config, "/homeId");
            if config["provider"] != "outlook" || Uuid::parse_str(&client).is_err() || home.is_empty() {
                continue;
            }
            if !config["oauth"]["refreshToken"].is_string() {
                let token = self.read_msal(&client).ok().and_then(|cache| {
                    cache["RefreshToken"].as_object()?.values().find_map(|t| {
                        (t["home_account_id"] == home.as_str() && t["client_id"] == client.as_str())
                            .then(|| t["secret"].as_str().map(str::to_owned))
                            .flatten()
                    })
                });
                let Some(secret) = token else {
                    // Keep the cache for an account whose token can't be read yet.
                    waiting.insert(client);
                    continue;
                };
                let oauth = json!({"oauth":{"refreshToken":secret}});
                self.merge_credentials(&val(&config, "/id"), &oauth, None)?;
            }
            // The token lives only in the encrypted account record now.
            let _ = self.forget_msal_account(&config);
        }
        // Whole caches nobody waits on any more, including entries of
        // mailboxes removed since, and interrupted rewrites.
        for entry in fs::read_dir(&self.root)?.flatten() {
            let name = entry.file_name().to_string_lossy().into_owned();
            let Some(rest) = name.strip_prefix("msal-") else { continue };
            let client = rest.strip_suffix(".tmp").unwrap_or(rest);
            if rest.ends_with(".tmp") || !waiting.contains(client) {
                let _ = fs::remove_file(entry.path());
            }
        }
        Ok(())
    }
    #[cfg(windows)]
    fn read_msal(&self, client: &str) -> Result<Value> {
        let blob = fs::read(self.root.join(format!("msal-{client}")))?;
        Ok(serde_json::from_slice(&vault::unprotect(&blob)?)?)
    }
    /// Removes one account's entries from the old MSAL cache, keeping the
    /// other accounts it holds, and deletes the file once it holds none.
    #[cfg(windows)]
    fn forget_msal_account(&self, config: &Value) -> Result<()> {
        let client = val(config, "/clientId");
        let home = val(config, "/homeId");
        if config["provider"] != "outlook" || Uuid::parse_str(&client).is_err() || home.is_empty() {
            return Ok(());
        }
        let path = self.root.join(format!("msal-{client}"));
        if !path.exists() {
            return Ok(());
        }
        let mut cache = self.read_msal(&client)?;
        let mut left = 0;
        for section in ["AccessToken", "RefreshToken", "IdToken", "Account"] {
            if let Some(entries) = cache[section].as_object_mut() {
                entries.retain(|_, e| e["home_account_id"] != home.as_str());
                left += entries.len();
            }
        }
        if left == 0 {
            fs::remove_file(&path)?;
            return Ok(());
        }
        let plain = Zeroizing::new(cache.to_string().into_bytes());
        let tmp = path.with_extension("tmp");
        let written = vault::protect(&plain)
            .and_then(|blob| Ok(fs::write(&tmp, &*blob)?))
            .and_then(|()| Ok(fs::rename(&tmp, &path)?));
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written
    }
    fn pack(&self, v: &Value) -> Vec<u8> {
        self.cipher.encrypt(v.to_string().as_bytes()).into_bytes()
    }
    fn unpack(&self, bytes: &[u8]) -> Result<Value> {
        let plain = Zeroizing::new(
            self.cipher
                .decrypt(std::str::from_utf8(bytes)?)
                .map_err(|_| terminal_err(crate::i18n::tr("Cannot authenticate cached record")))?,
        );
        Ok(serde_json::from_slice(&plain)?)
    }
    fn unpack_as<T: serde::de::DeserializeOwned>(&self, bytes: &[u8]) -> Result<T> {
        let plain = Zeroizing::new(
            self.cipher
                .decrypt(std::str::from_utf8(bytes)?)
                .map_err(|_| terminal_err(crate::i18n::tr("Cannot authenticate cached record")))?,
        );
        Ok(serde_json::from_slice(&plain)?)
    }
    fn rows(
        &self,
        prefix: Vec<u8>,
    ) -> impl Iterator<Item = std::result::Result<(Box<[u8]>, Box<[u8]>), rocksdb::Error>> + '_
    {
        let mut opts = ReadOptions::default();
        let mut upper = prefix.clone();
        while upper.last() == Some(&255) {
            upper.pop();
        }
        if let Some(last) = upper.last_mut() {
            *last += 1;
            opts.set_iterate_upper_bound(upper);
        }
        opts.set_iterate_lower_bound(prefix.clone());
        self.db
            .iterator_opt(IteratorMode::From(&prefix, Direction::Forward), opts)
    }
    /// Keys-only prefix scan over RocksDB using a raw iterator (never copies values).
    fn row_keys(&self, prefix: Vec<u8>) -> Result<Vec<Vec<u8>>> {
        let mut opts = ReadOptions::default();
        let mut upper = prefix.clone();
        while upper.last() == Some(&255) {
            upper.pop();
        }
        if let Some(last) = upper.last_mut() {
            *last += 1;
            opts.set_iterate_upper_bound(upper);
        }
        opts.set_iterate_lower_bound(prefix.clone());
        let mut iter = self.db.raw_iterator_opt(opts);
        iter.seek(&prefix);
        let mut out = Vec::new();
        while iter.valid() {
            if let Some(k) = iter.key() {
                out.push(k.to_vec());
            }
            iter.next();
        }
        iter.status()?;
        Ok(out)
    }
    /// A transaction that fails at once, rather than waiting out the lock
    /// timeout, when it would deadlock with another.
    fn tx(&self) -> Tx<'_> {
        self.tx_with(&rocksdb::WriteOptions::default())
    }
    /// A transaction whose commit, and every one before it, survives a power cut.
    fn synced_tx(&self) -> Tx<'_> {
        let mut write = rocksdb::WriteOptions::default();
        write.set_sync(true);
        self.tx_with(&write)
    }
    fn tx_with(&self, write: &rocksdb::WriteOptions) -> Tx<'_> {
        let mut options = rocksdb::TransactionOptions::default();
        options.set_deadlock_detect(true);
        Tx {
            inner: self.db.transaction_opt(write, &options),
            store: self,
            pending_bimi_stamps: std::cell::RefCell::new(BTreeSet::new()),
            pending_bimi_deletes: std::cell::RefCell::new(BTreeSet::new()),
        }
    }
    /// Runs a write again, after a growing pause, while it fails on a lock
    /// held by another writer or a busy store; other errors return at once.
    fn retrying<T>(&self, mut write: impl FnMut() -> Result<T>) -> Result<T> {
        let mut pause = Duration::from_millis(10);
        for _ in 1..WRITE_ATTEMPTS {
            match write() {
                Err(e) if transient(e.as_ref()) => {
                    #[cfg(test)]
                    if e.to_string().contains("Deadlock") {
                        self.deadlocks.fetch_add(1, Ordering::Relaxed);
                    }
                    #[cfg(test)]
                    if let Some(signal) = ON_STORE_RETRY.take() {
                        signal.send(()).unwrap();
                    }
                    std::thread::sleep(pause);
                    pause *= 3;
                }
                done => return done,
            }
        }
        write()
    }
    fn commit(&self, tx: Tx) -> Result<()> {
        tx.commit()?;
        self.revision.fetch_add(1, Ordering::Release);
        Ok(())
    }
    fn record_key(account: &str, kind: &str, id: &str) -> Vec<u8> {
        key(&["record", account, kind, id])
    }
    /// Match folder jobs' encoded record order. Each ID is length-prefixed,
    /// so comparing raw IDs can reverse the lock order for different lengths.
    fn lock_mail_pair<T, E>(
        account: &str,
        mk: &[u8],
        other: Option<String>,
        mut lock: impl FnMut(&[u8]) -> std::result::Result<T, E>,
    ) -> std::result::Result<(T, Option<(String, T)>), E> {
        let Some(other) = other else { return Ok((lock(mk)?, None)) };
        let dest = Self::record_key(account, "Mail", &other);
        #[cfg(test)]
        let mut lock = |key: &[u8]| {
            BEFORE_MAIL_LOCK.with_borrow_mut(|hook| {
                if hook.as_ref().is_some_and(|(target, _)| target == key) {
                    hook.take().unwrap().1.send(()).unwrap();
                }
            });
            lock(key)
        };
        let (ours, theirs) = if dest.as_slice() < mk {
            let theirs = lock(&dest)?;
            (lock(mk)?, theirs)
        } else {
            (lock(mk)?, lock(&dest)?)
        };
        Ok((ours, Some((other, theirs))))
    }
    #[cfg(test)]
    pub fn seed(&self) -> Result<()> {
        if self.db.get(key(&["account", "sample"]))?.is_some() {
            return Ok(());
        }
        let tx = self.tx();
        tx.put(key(&["account","sample"]),self.pack(&json!({"id":"sample","email":"Sample mailbox","provider":"sample","folders":folders()})))?;
        let rows: Vec<Value> = serde_json::from_str(include_str!("../assets/sample.json"))?;
        let mut ctx = WriteBatchCtx::default();
        for row in rows {
            let id = row["id"].to_string();
            let sender = val(&row, "/sender");
            let body = ["body", "steps", "closing"]
                .iter()
                .filter_map(|k| row[*k].as_array())
                .flatten()
                .filter_map(Value::as_str)
                .collect::<Vec<_>>()
                .join("\n\n");
            let msg = json!({"id":id,"folder":"Inbox","subject":row["subject"],"isRead":row["unread"]==false,"flagged":row["liked"],"categories":[],
                           "from":{"emailAddress":{"name":sender,"address":format!("{}@example.com",sender.to_lowercase().replace(' ',"."))}},
                           "body":{"content":body},"loopHeaders":crate::rules::LOOP_HEADERS_VERSION,"receivedDateTime":(Utc::now()-chrono::Duration::hours(row["id"].as_i64().unwrap_or(1))).to_rfc3339()});
            self.write_mail_with(&tx, "sample", &id, None, &msg, &mut ctx)?;
        }
        self.flush_batch_ctx(&tx, &mut ctx)?;
        for (kind, v) in [
            (
                "people",
                json!({"displayName":"Nina Novak","emailAddresses":[{"address":"nina.novak@example.com"}]}),
            ),
            (
                "tasks",
                json!({"title":"Confirm lunch with Nina","status":"notStarted"}),
            ),
            (
                "calendar",
                json!({"subject":"Family dinner planning","start":{"dateTime":format!("{}T18:00:00Z",Utc::now().date_naive())},"end":{"dateTime":format!("{}T18:30:00Z",Utc::now().date_naive())}}),
            ),
            (
                "Rules",
                json!({"name":"Flag reservations","mode":"all","enabled":true,"stop":false,"conditions":[{"field":"subject","op":"wildcard","value":"*reservation*"}],"actions":[{"type":"flag"}],"exceptions":[]}),
            ),
        ] {
            let mut item = v;
            let id = latest_id();
            item["id"] = json!(id);
            tx.put(Self::record_key("sample", kind, &id), self.pack(&item))?;
            if kind == "people" {
                self.update_contact_index_tx(&tx, "sample", &id, None, Some(&item))?;
            }
        }
        self.commit(tx)
    }
    pub fn accounts(&self) -> Result<Vec<Account>> {
        let snapshot = self.db.snapshot();
        let prefix = key(&["account"]);
        let mut opts = ReadOptions::default();
        opts.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let mut out = vec![];
        for row in snapshot.iterator_opt(IteratorMode::Start, opts) {
            let mut v = self.unpack(&row?.1)?;
            let id = val(&v, "/id");
            // Every account shows a Junk folder, even before its next sync.
            crate::junk::ensure_folder(&val(&v, "/provider"), &mut v["folders"]);
            let signature = match snapshot.get(key(&["signature", &id]))? {
                Some(raw) => serde_json::from_value(self.unpack(&raw)?)?,
                None => Default::default(),
            };
            let auto_replies = match snapshot.get(key(&["auto-replies", &id]))? {
                Some(raw) => self.unpack(&raw)?,
                None => Value::Null,
            };
            let junk = match snapshot.get(key(&["junk-senders", &id]))? {
                Some(raw) => serde_json::from_value(self.unpack(&raw)?)?,
                None => Default::default(),
            };
            let junk_version = snapshot
                .get(key(&["junk-version", &id]))?
                .and_then(|b| <[u8; 8]>::try_from(b.as_slice()).ok())
                .map(u64::from_be_bytes)
                .unwrap_or(0);
            let categories = match snapshot.get(key(&["categories", &id]))? {
                Some(raw) => serde_json::from_value(self.unpack(&raw)?)?,
                None => vec![],
            };
            let prov_str = val(&v, "/provider");
            let email_str = val(&v, "/email");
            let primary_norm = crate::junk::normalize_address(&email_str)
                .unwrap_or_else(|| crate::avatar::normalize_email(&email_str));
            let collect_list = |fields: &[&str]| -> Vec<String> {
                let mut list: Vec<String> = Vec::new();
                for field in fields {
                    for item in v[*field].as_array().into_iter().flatten() {
                        let raw = if let Some(s) = item.as_str() {
                            Some(s)
                        } else if item.is_object() {
                            ["address", "email", "Email"]
                                .into_iter()
                                .find_map(|k| item.get(k).and_then(Value::as_str))
                        } else {
                            None
                        };
                        if let Some(s) = raw {
                            if crate::avatar::address_photo_eligible(s) {
                                if let Some(norm) = crate::junk::normalize_address(s) {
                                    if norm != primary_norm && !list.contains(&norm) {
                                        list.push(norm);
                                    }
                                }
                            }
                        }
                    }
                }
                list
            };
            let aliases = collect_list(&["aliases"]);
            let aliases_version = v["aliasesVersion"].as_u64().unwrap_or(0);
            let provider_aliases = collect_list(&["providerAliases", "addresses", "Addresses"]);
            let folder_role_sources: std::collections::HashMap<String, crate::pictures::RoleSource> =
                v["folders"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|f| {
                        let fid = val(f, "/id");
                        let role = val(f, "/role");
                        if fid.is_empty() || role.is_empty() {
                            return None;
                        }
                        let src = crate::pictures::RoleSource::parse(&val(f, "/roleSource"), &prov_str);
                        Some((fid, src))
                    })
                    .collect();
            let folders: Vec<(String, String, String, bool)> = v["folders"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|f| (val(f, "/id"), val(f, "/name"), val(f, "/role"), f["virtual"] == true))
                .collect();
            let mut folder_unread = std::collections::HashMap::new();
            for (fid, _, _, _) in &folders {
                if fid.is_empty() {
                    continue;
                }
                let u = counts(snapshot.get(key(&["tabstat", &id, fid, crate::focused::FOCUSED]))?).1
                    .saturating_add(
                        counts(snapshot.get(key(&["tabstat", &id, fid, crate::focused::OTHER]))?).1,
                    );
                if u > 0 {
                    folder_unread.insert(fid.clone(), u);
                }
            }
            let outbox_count = self.outbox_count(&id) as u64;
            out.push(Account {
                gmail: v["google"] == true || matches!(val(&v,"/imapHost").to_ascii_lowercase().as_str(),"imap.gmail.com"|"imap.googlemail.com"),
                bridge: crate::rules::is_proton_bridge_config(&v),
                signature,
                auto_replies,
                junk,
                junk_version,
                categories,
                directory_consent_missing: v["directoryConsentMissing"] == true,
                google: v["google"] == true,
                connection: connection_settings(&v),
                quick_steps: self.quick_steps_in(&snapshot, &id)?,
                templates: self.templates_in(&snapshot, &id)?,
                id,
                email: email_str,
                provider: prov_str,
                home_id: val(&v, "/homeId"),
                trusted_auth_host: crate::pictures::trusted_host_name(&val(&v, "/imapHost"))
                    .unwrap_or_default(),
                own_domain: crate::pictures::address_domain(&val(&v, "/email")).unwrap_or_default(),
                own_tenant: crate::pictures::OwnTenant::from_config(&v),
                receiving_provider: crate::pictures::ReceivingProvider::from_account_config(&v),
                folders,
                folder_unread,
                folder_role_sources,
                aliases,
                aliases_version,
                provider_aliases,
                outbox_count,
                sender_name: crate::provider::mime::clean_name(&val(&v, "/displayName")),
                reply_to: val(&v, "/replyTo"),
            });
        }
        Ok(out)
    }
    pub fn config(&self, account: &str) -> Result<Value> {
        self.try_config(account)?.ok_or_else(|| terminal_err(crate::i18n::tr("Account not found")))
    }
    pub(crate) fn try_config(&self, account: &str) -> Result<Option<Value>> {
        self.db.get(key(&["account", account]))?.map(|bytes| self.unpack(&bytes)).transpose()
    }
    #[cfg(test)]
    pub fn put_raw_brief_for_test(&self, account: &str, id: &str, brief: &Value) -> Result<()> {
        self.db.put(key(&["brief", account, id]), self.pack(brief))?;
        Ok(())
    }
    /// Seeds `count` varied legacy `(Mail, brief)` pairs lacking `policyClassified`/`authorship`
    /// across Inbox/Junk/Sent folders and Signed/PathOnly/Failed/Unknown headers for
    /// large-profile backfill benchmarks.
    #[cfg(test)]
    pub fn seed_varied_legacy_briefs_for_test(&self, account: &str, count: usize) -> Result<()> {
        let make_msg = |folder: &str, addr: &str, auth_hdr: Option<&str>| {
            let mut msg = json!({
                "folder": folder,
                "subject": "Legacy Benchmark",
                "from": {"emailAddress": {"name": "Bench", "address": addr}},
                "receivedDateTime": "2026-06-01T10:00:00Z",
                "body": {"content": "Hi"},
                "internetMessageId": format!("<bench-{folder}@example.test>")
            });
            if let Some(h) = auth_hdr {
                crate::pictures::apply_policy_headers(&mut msg, [("Authentication-Results", h)]);
            }
            self.pack(&msg)
        };
        let make_brief = |folder: &str, addr: &str| {
            self.pack(&json!({
                "id": "bench",
                "title": "Legacy Benchmark",
                "sender": "Bench",
                "address": addr,
                "date": "2026-06-01T10:00:00Z",
                "read": true,
                "flagged": false,
                "preview": "Hi",
                "categories": [],
                "tab": "focused",
                "folder": folder
            }))
        };
        let variants = [
            (
                make_msg(
                    "inbox",
                    "signed@example.test",
                    Some("spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test"),
                ),
                make_brief("inbox", "signed@example.test"),
            ),
            (
                make_msg(
                    "inbox",
                    "pathonly@example.test",
                    Some("spf=pass smtp.mailfrom=relay.example.test; dkim=none"),
                ),
                make_brief("inbox", "pathonly@example.test"),
            ),
            (
                make_msg(
                    "inbox",
                    "failed@example.test",
                    Some("spf=fail; dkim=fail header.d=example.test; dmarc=fail header.from=example.test"),
                ),
                make_brief("inbox", "failed@example.test"),
            ),
            (
                make_msg(
                    "junkemail",
                    "junk@example.test",
                    Some("spf=pass smtp.mailfrom=example.test; dkim=pass header.d=example.test; dmarc=pass header.from=example.test"),
                ),
                make_brief("junkemail", "junk@example.test"),
            ),
            (
                make_msg("sentitems", "me@example.test", None),
                make_brief("sentitems", "me@example.test"),
            ),
        ];
        for chunk_start in (0..count).step_by(2000) {
            let tx = self.tx();
            let end = (chunk_start + 2000).min(count);
            for i in chunk_start..end {
                let id = format!("m-bench-{i:06}");
                let (ref packed_msg, ref packed_brief) = variants[i % variants.len()];
                tx.put(Self::record_key(account, "Mail", &id), packed_msg)?;
                tx.put(key(&["brief", account, &id]), packed_brief)?;
            }
            tx.commit()?;
        }
        Ok(())
    }
    /// Returns `(total_classified, clean_signed, clean_path_only, failed_suspicious, junk_suspicious, sent_unknown)`
    /// across classified briefs for `account`.
    #[cfg(test)]
    pub fn count_classified_briefs_breakdown_for_test(
        &self,
        account: &str,
    ) -> Result<(usize, usize, usize, usize, usize, usize)> {
        let (mut total, mut signed, mut path_only, mut failed, mut junk, mut sent_unknown) =
            (0, 0, 0, 0, 0, 0);
        for row in self.rows(key(&["brief", account])) {
            let (_, raw) = row?;
            let b = self.unpack(&raw)?;
            if b["policyClassified"] != true {
                continue;
            }
            total += 1;
            let folder = b["folder"].as_str().unwrap_or("");
            let susp = b["suspicious"] == true;
            let auth = b["authorship"].as_str().unwrap_or("");
            if folder == "junkemail" && susp {
                junk += 1;
            } else if folder == "sentitems" && !susp && auth == "unknown" {
                sent_unknown += 1;
            } else if !susp && auth == "signed" {
                signed += 1;
            } else if !susp && auth == "path_only" {
                path_only += 1;
            } else if susp && auth == "failed" {
                failed += 1;
            }
        }
        Ok((total, signed, path_only, failed, junk, sent_unknown))
    }
    #[cfg(test)]
    pub fn count_classified_briefs_for_test(&self, account: &str) -> Result<usize> {
        let mut n = 0usize;
        for row in self.rows(key(&["brief", account])) {
            let (_, raw) = row?;
            let b = self.unpack(&raw)?;
            if b["policyClassified"] == true && b["authorship"].as_str() == Some("signed") {
                n += 1;
            }
        }
        Ok(n)
    }
    #[cfg(test)]
    pub fn reset_brief_policy_index_for_test(&self) -> Result<()> {
        self.db.delete(key(&["settings", "brief-policy-index-v2"]))?;
        self.db.delete(key(&["settings", "brief-policy-index-scanned-v2"]))?;
        self.db.delete(key(&["settings", "brief-policy-index-at-v2"]))?;
        Ok(())
    }
    /// Returns persisted favorite folder IDs for `account`, or `None` if the user has not
    /// customized favorites yet (allowing the UI to fall back to Outlook-style starter defaults).
    pub fn favorite_folders(&self, account: &str) -> Result<Option<Vec<String>>> {
        let Some(raw) = self.db.get(key(&["favorite-folders", account]))? else {
            return Ok(None);
        };
        let val = self.unpack(&raw)?;
        let Some(arr) = val.as_array() else {
            return Ok(None);
        };
        Ok(Some(
            arr.iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
        ))
    }

    /// Persists the ordered list of favorite folder IDs for `account` encrypted at rest,
    /// refusing to recreate settings if `account` has already been removed and filtering out
    /// any non-virtual folder IDs that no longer exist in the account's live folder configuration.
    pub fn save_favorite_folders(&self, account: &str, ids: &[String]) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            let Some(raw_acct) = tx.get_for_update(key(&["account", account]), true)? else {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            };
            let config = self.unpack(&raw_acct)?;
            let live_ids: BTreeSet<&str> = config["folders"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|f| f["id"].as_str())
                .collect();
            let filtered: Vec<Value> = if live_ids.is_empty() {
                ids.iter().cloned().map(Value::String).collect()
            } else {
                ids.iter()
                    .filter(|fid| fid.starts_with('@') || live_ids.contains(fid.as_str()))
                    .cloned()
                    .map(Value::String)
                    .collect()
            };
            tx.put(
                key(&["favorite-folders", account]),
                self.pack(&Value::Array(filtered)),
            )?;
            self.commit(tx)
        })
    }

    /// The folders of `account` whose subfolders the folder pane sorts A to
    /// Z ("" for the account's own folders), as Sort subfolders A to Z left them.
    pub fn folder_sort(&self, account: &str) -> Result<Option<Vec<String>>> {
        let Some(raw) = self.db.get(key(&["folder-sort", account]))? else {
            return Ok(None);
        };
        Ok(self.unpack(&raw)?.as_array().map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect()))
    }

    /// Saves [`Self::folder_sort`], never for an account already removed.
    pub fn save_folder_sort(&self, account: &str, ids: &[String]) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            tx.put(key(&["folder-sort", account]), self.pack(&json!(ids)))?;
            self.commit(tx)
        })
    }

    #[cfg(test)]
    pub fn save_config(&self, id: &str, config: &Value) -> Result<()> {
        let tx = self.tx();
        let ak = key(&["account", id]);
        let prior = tx
            .get_for_update(&ak, true)?
            .and_then(|raw| self.unpack(&raw).ok())
            .map(|c| c["folders"].clone());
        tx.put(ak, self.pack(config))?;
        if config["folders"].is_array() {
            self.sync_folder_tokens_in_tx(&tx, id, prior.as_ref(), &config["folders"], &[])?;
        }
        self.commit(tx)
    }
    /// Saves rotated sign-in tokens from a provider job into the account
    /// record. A mailbox removed meanwhile stays removed.
    /// `previous` is the refresh token the job started from. If the account
    /// holds a different one by now (a reconnect, or another job's rotation),
    /// that newer sign-in wins and this patch is dropped. Returns `true` when
    /// the patch was saved.
    pub fn merge_credentials(&self, account: &str, patch: &Value, previous: Option<&str>) -> Result<bool> {
        self.retrying(|| {
            let k = key(&["account", account]);
            let tx = self.tx();
            let Some(raw) = tx.get_for_update(&k, true)? else {
                return Ok(false);
            };
            let mut config = self.unpack(&raw)?;
            if config["oauth"]["refreshToken"].as_str() != previous {
                return Ok(false);
            }
            if let Some(next) = patch.get("oauth") {
                if next["refreshToken"].as_str() == previous
                    && next["expiresAt"].as_i64() < config["oauth"]["expiresAt"].as_i64()
                {
                    return Ok(false);
                }
            }
            for (name, value) in patch.as_object().ok_or("Invalid credentials")? {
                if name != "oauth"
                    && !((name == "categoryConsentMissing" || name == "directoryConsentMissing")
                        && value.is_boolean())
                    && !(name == "tenant" && value.is_object())
                    && !((name == "carddavDiscoveredUrl" || name == "carddavDiscoveredFor")
                        && (value.is_string() || value.is_null()))
                    && !((name == "googlePeopleWarmedAt"
                        || name == "carddavRediscoveredAt"
                        || name == "carddavDiscoverFailedAt")
                        && (value.is_i64() || value.is_null()))
                {
                    return Err("Unexpected credential field".into());
                }
                if value.is_null() {
                    if let Some(obj) = config.as_object_mut() {
                        obj.remove(name);
                    }
                } else {
                    config[name] = value.clone();
                }
            }
            tx.put(k, self.pack(&config))?;
            self.commit(tx)?;
            Ok(true)
        })
    }
    #[cfg(test)]
    pub fn connect_account(&self, config: Value) -> Result<String> {
        self.connect_account_matching(config, None)
    }
    pub fn connect_account_matching(
        &self,
        mut config: Value,
        expected_id: Option<&str>,
    ) -> Result<String> {
        let provider = val(&config, "/provider");
        let identity = if matches!(provider.as_str(), "outlook" | "proton-native") {
            val(&config, "/homeId")
        } else {
            json!([
                val(&config, "/imapHost").to_lowercase(),
                config["imapPort"].to_string(),
                config["username"]
            ])
            .to_string()
        };
        if identity.is_empty() {
            return Err("Provider did not identify this account".into());
        }
        let lookup = key(&[
            "identity",
            &provider,
            &format!("{:x}", Sha256::digest(identity.as_bytes())),
        ]);
        let partial_aliases = config
            .as_object_mut()
            .and_then(|o| o.remove("providerAliasesPartial"))
            .is_some_and(|v| v == true);
        self.retrying(|| {
            let tx = self.tx();
            let existing_id = tx
                .get_for_update(&lookup, true)?
                .map(String::from_utf8)
                .transpose()?;
            let id = if let Some(exp) = expected_id.filter(|s| !s.is_empty()) {
                if let Some(found) = &existing_id {
                    if found != exp {
                        return Err(crate::i18n::tr(
                            "Sign-in matched a different account. Sign in with the original account.",
                        )
                        .into());
                    }
                    found.clone()
                } else {
                    let stored = tx
                        .get_for_update(&key(&["account", exp]), true)?
                        .and_then(|bytes| self.unpack(&bytes).ok());
                    let Some(stored) = stored else {
                        return Err(crate::i18n::tr(
                            "Sign-in matched a different account. Sign in with the original account.",
                        )
                        .into());
                    };
                    let stored_home = val(&stored, "/homeId");
                    let new_home = val(&config, "/homeId");
                    let stored_email = val(&stored, "/email");
                    let new_email = val(&config, "/email");
                    let matches_expected = if !stored_home.is_empty() {
                        stored_home == new_home
                    } else {
                        !stored_email.is_empty() && stored_email.eq_ignore_ascii_case(&new_email)
                    };
                    if !matches_expected {
                        return Err(crate::i18n::tr(
                            "Sign-in matched a different account. Sign in with the original account.",
                        )
                        .into());
                    }
                    exp.to_owned()
                }
            } else {
                existing_id.clone().unwrap_or_else(uid)
            };
            let ak = key(&["account", &id]);
            let mut next_cfg = config.clone();
            if existing_id.is_some() || expected_id.is_some_and(|s| !s.is_empty()) {
                if let Some(old_raw) = tx.get_for_update(&ak, true)? {
                    if let Ok(old_cfg) = self.unpack(&old_raw) {
                        // A reconnect that doesn't mention CardDAV keeps the address
                        // book; only an explicit (even empty) value replaces it.
                        if next_cfg.get("carddavUrl").is_none_or(Value::is_null)
                            && old_cfg["carddavUrl"].is_string()
                        {
                            next_cfg["carddavUrl"] = old_cfg["carddavUrl"].clone();
                        }
                        // The sender name and Reply-To stay unless the sign-in form names them.
                        for field in ["displayName", "replyTo"] {
                            if next_cfg.get(field).is_none_or(Value::is_null) && old_cfg[field].is_string() {
                                next_cfg[field] = old_cfg[field].clone();
                            }
                        }
                        // Preserve user-configured manual `aliases` and their version across reconnects.
                        if old_cfg["aliases"].is_array() {
                            next_cfg["aliases"] = old_cfg["aliases"].clone();
                        }
                        if old_cfg["aliasesVersion"].is_u64() {
                            next_cfg["aliasesVersion"] = old_cfg["aliasesVersion"].clone();
                        }
                        // Only a complete `/me` response replaces `providerAliases`.
                        // A transient `/me` error preserves existing aliases; a reduced HTTP 400
                        // fallback merges into existing aliases so known proxies are never wiped.
                        if !next_cfg["providerAliases"].is_array() {
                            if old_cfg["providerAliases"].is_array() {
                                next_cfg["providerAliases"] = old_cfg["providerAliases"].clone();
                            }
                            if old_cfg["providerAliasesFetchedAt"].is_i64() {
                                next_cfg["providerAliasesFetchedAt"] =
                                    old_cfg["providerAliasesFetchedAt"].clone();
                            }
                        } else if partial_aliases {
                            let primary_raw = val(&next_cfg, "/email");
                            let primary = crate::junk::normalize_address(&primary_raw)
                                .unwrap_or_else(|| crate::avatar::normalize_email(&primary_raw));
                            let mut merged: Vec<String> = Vec::new();
                            for src in [&old_cfg["providerAliases"], &next_cfg["providerAliases"]] {
                                for raw_a in src.as_array().into_iter().flatten().filter_map(Value::as_str) {
                                    if !crate::avatar::address_photo_eligible(raw_a) {
                                        continue;
                                    }
                                    if let Some(norm) = crate::junk::normalize_address(raw_a) {
                                        if norm != primary && !merged.contains(&norm) {
                                            merged.push(norm);
                                        }
                                    }
                                }
                            }
                            next_cfg["providerAliases"] = json!(merged);
                        }
                    }
                }
            }
            next_cfg["id"] = json!(id);
            next_cfg.as_object_mut().unwrap().remove("categoryConsentMissing");
            crate::junk::ensure_folder(&provider, &mut next_cfg["folders"]);
            tx.put(&lookup, id.as_bytes())?;
            tx.put(&ak, self.pack(&next_cfg))?;
            if next_cfg["folders"].is_array() {
                self.sync_folder_tokens_in_tx(&tx, &id, None, &next_cfg["folders"], &[])?;
            }
            self.commit(tx)?;
            Ok(id)
        })
    }
    /// Deletes a mailbox and everything cached for it in one transaction.
    /// Callers must hold the account's sync claims so no sync writes behind it.
    pub fn remove_account(&self, account: &str) -> Result<bool> {
        self.mail_retries.forget(account);
        self.online.lost(account);
        self.mail_history.lock().unwrap_or_else(|e| e.into_inner()).remove(account);
        let _config = self.retrying(|| {
            let tx = self.tx();
            let k = key(&["account", account]);
            let config = self.unpack(&tx.get_for_update(&k, true)?.ok_or_else(|| terminal_err(crate::i18n::tr("Account not found")))?)?;
            tx.delete(&k)?;
            #[cfg(test)]
            if let Some(locked) = REMOVAL_LOCKED.take() {
                locked();
            }
            for family in ACCOUNT_FAMILIES {
                for row in self.rows(key(&[family, account])) {
                    tx.delete(row?.0)?;
                }
            }
            for row in self.rows(key(&["identity", &val(&config, "/provider")])) {
                let (k, v) = row?;
                if &*v == account.as_bytes() {
                    tx.delete(k)?;
                }
            }
            self.commit(tx)?;
            Ok(config)
        })?;
        self.folder_events.lock().unwrap_or_else(|e| e.into_inner()).retain(|(a,_),_| a != account);
        self.category_accounts.lock().unwrap_or_else(|e| e.into_inner()).remove(account);
        self.auto_reply_versions.lock().unwrap_or_else(|e| e.into_inner()).remove(account);
        self.override_versions.lock().unwrap_or_else(|e| e.into_inner()).remove(account);
        self.event_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .retain(|(acc, _), _| acc != account);
        self.calendar.bump();
        self.inline_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .forget(account);
        if let Ok(mut stamps) = self.bimi_message_stamps.write() {
            stamps.retain(|(acc, _), _| acc != account);
        }
        if let Ok(mut obs) = self.bimi_observed_messages.write() {
            obs.retain(|(acc, _)| acc != account);
        }
        if let Ok(mut stamps) = self.bimi_sender_stamps.write() {
            stamps.retain(|(acc, _), _| acc != account);
        }
        self.bump_bimi_policy_epoch();
        // Purge generated print files when a mailbox is removed so deleted mail never lingers on disk.
        crate::print::sweep_root(&self.root, Duration::ZERO);
        let kept = crate::security::handoff::remove_account(&self.root, account);
        // A mailbox removed before Bareed ever adopted its old sign-in.
        #[cfg(windows)]
        let _ = self.forget_msal_account(&_config);
        Ok(kept)
    }

    /// Exports all logical, non-secret records for `account` into a portable
    /// [`crate::backup::BackupPayload`]. Callers must hold the account's sync claims.
    pub(crate) fn export_account_backup(&self, account: &str) -> Result<crate::backup::BackupPayload> {
        let config = self.config(account)?;
        let aliases = config["aliases"]
            .as_array()
            .map(|arr| {
                arr.iter()
                    .filter_map(|v| v.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default();
        let meta = crate::backup::BackupAccountMeta {
            id: account.to_owned(),
            email: val(&config, "/email"),
            display_name: val(&config, "/displayName"),
            provider: val(&config, "/provider"),
            folders: config.get("folders").cloned().unwrap_or_else(|| {
                json!([
                    {"id": "Inbox", "name": "Inbox", "kind": "inbox"},
                    {"id": "Sent", "name": "Sent", "kind": "sent"},
                    {"id": "Drafts", "name": "Drafts", "kind": "drafts"},
                    {"id": "Archive", "name": "Archive", "kind": "archive"},
                    {"id": "Trash", "name": "Trash", "kind": "trash"}
                ])
            }),
            aliases,
        };

        let read_kind = |kind: &str| -> Result<Vec<Value>> {
            let mut out = Vec::new();
            for row in self.rows(key(&["record", account, kind])) {
                let (_k, v) = row?;
                out.push(self.unpack(&v)?);
            }
            Ok(out)
        };
        let read_single = |parts: &[&str]| -> Result<Option<Value>> {
            match self.db.get(key(parts))? {
                Some(raw) => Ok(Some(self.unpack(&raw)?)),
                None => Ok(None),
            }
        };

        let mail = read_kind("Mail")?;
        let drafts = read_kind("drafts")?;
        let people = read_kind("people")?;
        let tasks = read_kind("tasks")?;
        let calendar = read_kind("calendar")?;
        let rules = read_kind("Rules")?;
        let rule_versions = read_kind("RuleVersions")?;
        let quick_steps = read_kind("QuickSteps")?;

        let counts = crate::backup::BackupCounts {
            mail: mail.len(),
            drafts: drafts.len(),
            people: people.len(),
            tasks: tasks.len(),
            calendar: calendar.len(),
            rules: rules.len(),
            rule_versions: rule_versions.len(),
            quick_steps: quick_steps.len(),
        };

        Ok(crate::backup::BackupPayload {
            version: crate::backup::FORMAT_VERSION,
            created_at: Utc::now().to_rfc3339(),
            account: meta,
            counts,
            mail,
            drafts,
            people,
            tasks,
            calendar,
            rules,
            rule_versions,
            quick_steps,
            categories: read_single(&["categories", account])?,
            signature: read_single(&["signature", account])?,
            favorite_folders: read_single(&["favorite-folders", account])?,
            junk_senders: read_single(&["junk-senders", account])?,
            pictures_blocked: read_single(&["pictures-blocked", account])?,
            calendars_list: read_single(&["calendars", account, "list"])?,
            calendars_hidden: read_single(&["calendars", account, "hidden"])?,
            folder_layout: read_single(&["folder-layout", account])?,
        })
    }

    /// Restores a verified [`crate::backup::BackupPayload`] idempotently into `target_account`
    /// (or into a Local Archive account when `target_account` is `None`).
    /// Never writes credentials and converts all Outbox/scheduled items into safe Drafts.
    pub(crate) fn restore_account_backup(
        &self,
        target_account: Option<&str>,
        payload: &crate::backup::BackupPayload,
    ) -> Result<crate::backup::RestoreSummary> {
        let dest_account = match target_account {
            Some(acc) => {
                if self.try_config(acc)?.is_none() {
                    return Err(terminal_err(crate::i18n::tr("Account not found")));
                }
                acc.to_owned()
            }
            None => {
                let hash = Sha256::digest(
                    format!("{}:{}", payload.account.provider, payload.account.email).as_bytes(),
                );
                let mut short = String::with_capacity(16);
                for b in &hash[..8] {
                    use std::fmt::Write as _;
                    let _ = write!(&mut short, "{b:02x}");
                }
                let archive_id = format!("archive-{short}");
                if self.try_config(&archive_id)?.is_none() {
                    let archive_folders = if payload.account.folders.is_array() {
                        payload.account.folders.clone()
                    } else {
                        json!([
                            {"id": "Inbox", "name": "Inbox", "kind": "inbox"},
                            {"id": "Sent", "name": "Sent", "kind": "sent"},
                            {"id": "Drafts", "name": "Drafts", "kind": "drafts"},
                            {"id": "Archive", "name": "Archive", "kind": "archive"},
                            {"id": "Trash", "name": "Trash", "kind": "trash"}
                        ])
                    };
                    let email = if payload.account.email.is_empty() {
                        crate::i18n::tr("Local Archive").to_owned()
                    } else {
                        payload.account.email.clone()
                    };
                    let display = if payload.account.display_name.is_empty() {
                        email.clone()
                    } else {
                        payload.account.display_name.clone()
                    };
                    let cfg = json!({
                        "id": archive_id,
                        "email": email,
                        "displayName": display,
                        "provider": "local",
                        "archive": true,
                        "folders": archive_folders,
                        "aliases": payload.account.aliases,
                    });
                    self.retrying(|| {
                        let tx = self.tx();
                        tx.put(key(&["account", &archive_id]), self.pack(&cfg))?;
                        self.commit(tx)
                    })?;
                }
                archive_id
            }
        };

        // Collect existing Message-IDs in dest_account for idempotent mail deduplication.
        let mut existing_msg_ids: BTreeSet<String> = BTreeSet::new();
        for row in self.rows(key(&["record", &dest_account, "Mail"])) {
            let (_k, v) = row?;
            if let Ok(m) = self.unpack(&v) {
                let mid = val(&m, "/messageId");
                if !mid.is_empty() {
                    existing_msg_ids.insert(mid);
                }
            }
        }

        let mut imported_count = 0usize;
        let mut skipped_duplicates = 0usize;
        let mut outbox_to_drafts_count = 0usize;

        self.retrying(|| {
            let tx = self.tx();
            let mut ctx = WriteBatchCtx::default();
            let mut seen_msg_ids = existing_msg_ids.clone();
            let mut tx_imported = 0usize;
            let mut tx_skipped = 0usize;
            let mut tx_outbox = 0usize;

            for raw_msg in &payload.mail {
                let mut msg = raw_msg.clone();
                let id = msg["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(latest_id);
                msg["id"] = json!(id);
                let mid = val(&msg, "/messageId");
                let mk = Self::record_key(&dest_account, "Mail", &id);
                if tx.get(&mk)?.is_some() || (!mid.is_empty() && seen_msg_ids.contains(&mid)) {
                    tx_skipped += 1;
                    continue;
                }
                if !mid.is_empty() {
                    seen_msg_ids.insert(mid);
                }
                self.write_mail_with(&tx, &dest_account, &id, None, &msg, &mut ctx)?;
                tx_imported += 1;
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;

            for raw_draft in &payload.drafts {
                let mut draft = raw_draft.clone();
                let id = draft["id"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .map(str::to_owned)
                    .unwrap_or_else(latest_id);
                draft["id"] = json!(id);
                let dk = Self::record_key(&dest_account, "drafts", &id);
                if tx.get(&dk)?.is_some() {
                    tx_skipped += 1;
                    continue;
                }
                if crate::backup::sanitize_restored_draft(&mut draft) {
                    tx_outbox += 1;
                }
                if draft.get("revision").and_then(Value::as_u64).is_none() {
                    draft["revision"] = json!(1);
                }
                tx.put(&dk, self.pack(&draft))?;
                tx_imported += 1;
            }

            for (kind, items) in [
                ("people", &payload.people),
                ("tasks", &payload.tasks),
                ("calendar", &payload.calendar),
                ("Rules", &payload.rules),
                ("RuleVersions", &payload.rule_versions),
                ("QuickSteps", &payload.quick_steps),
            ] {
                for raw in items {
                    let mut item = raw.clone();
                    let id = item["id"]
                        .as_str()
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .unwrap_or_else(latest_id);
                    item["id"] = json!(id);
                    let rk = Self::record_key(&dest_account, kind, &id);
                    if tx.get(&rk)?.is_some() {
                        tx_skipped += 1;
                        continue;
                    }
                    tx.put(&rk, self.pack(&item))?;
                    if kind == "people" {
                        self.update_contact_index_tx(&tx, &dest_account, &id, None, Some(&item))?;
                    }
                    tx_imported += 1;
                }
            }

            let put_if_absent = |parts: &[&str], value: &Option<Value>| -> Result<()> {
                if let Some(v) = value {
                    let k = key(parts);
                    if tx.get(&k)?.is_none() {
                        tx.put(&k, self.pack(v))?;
                    }
                }
                Ok(())
            };
            put_if_absent(&["categories", &dest_account], &payload.categories)?;
            put_if_absent(&["signature", &dest_account], &payload.signature)?;
            put_if_absent(&["favorite-folders", &dest_account], &payload.favorite_folders)?;
            put_if_absent(&["junk-senders", &dest_account], &payload.junk_senders)?;
            put_if_absent(&["pictures-blocked", &dest_account], &payload.pictures_blocked)?;
            put_if_absent(&["calendars", &dest_account, "list"], &payload.calendars_list)?;
            put_if_absent(&["calendars", &dest_account, "hidden"], &payload.calendars_hidden)?;
            put_if_absent(&["folder-layout", &dest_account], &payload.folder_layout)?;

            self.commit(tx)?;
            imported_count = tx_imported;
            skipped_duplicates = tx_skipped;
            outbox_to_drafts_count = tx_outbox;
            Ok(())
        })?;

        self.calendar.bump();
        Ok(crate::backup::RestoreSummary {
            target_account: dest_account,
            imported_count,
            skipped_duplicates,
            outbox_to_drafts_count,
            counts: payload.counts.clone(),
        })
    }

    #[cfg(test)]
    pub(crate) fn import_backup_test_mail(&self, account: &str, msg: Value) -> Result<()> {
        let id = val(&msg, "/id");
        self.retrying(|| {
            let tx = self.tx();
            self.write_mail(&tx, account, &id, None, &msg)?;
            self.commit(tx)
        })
    }

    /// Persists an in-flight user action (RSVP, copy, folder edit, mark-folder-read,
    /// item deletion, schedule change, or outbox retry) before it enters the in-memory
    /// worker queue so closing Bareed behind a slow sync never drops it (#215).
    pub fn enqueue_pending_action(&self, account: &str, request: &Value) -> Result<String> {
        let (id, entry) = Self::pending_entry(account, request);
        self.retrying(|| {
            let tx = self.synced_tx();
            tx.put(key(&["pending-action", account, &id]), self.pack(&entry))?;
            self.commit(tx)
        })?;
        tracing::info!(event = "pending_action.enqueued", op = %val(request,"/op"));
        Ok(id)
    }

    fn pending_entry(account: &str, request: &Value) -> (String, Value) {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let op = val(request, "/op");
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        let id = format!("{:016x}{:08x}{}", Utc::now().timestamp_micros(), seq, uid());
        let entry = json!({
            "id": id,
            "account": account,
            "op": op,
            "request": request,
            "state": "queued",
            "createdAt": Utc::now().timestamp(),
        });
        (id, entry)
    }

    // Stage non-idempotent work with the message. A failed transaction must
    // never play a sound, copy mail or trigger a permanent deletion.
    fn stage_rule_effect(
        &self,
        tx: &Tx,
        account: &str,
        id: &str,
        msg: &mut Value,
        action: &Value,
    ) -> Result<()> {
        let request = json!({"op":"rule-effect","id":id,"body":action});
        let (key_id, entry) = Self::pending_entry(account, &request);
        msg["lastRuleEffect"] = json!(key_id);
        tx.put(
            key(&["pending-action", account, &key_id]),
            self.pack(&entry),
        )?;
        Ok(())
    }

    /// Atomically claims a queued durable action (`queued` -> `in_flight`) inside a
    /// synced transaction so it can NEVER execute twice across worker threads or restarts.
    /// Returns `Ok(Some(request))` if claimed by this caller, or `Ok(None)` if already
    /// claimed or completed.
    pub fn claim_pending_action(&self, account: &str, action_id: &str) -> Result<Option<Value>> {
        let mut claimed = None;
        self.retrying(|| {
            let tx = self.synced_tx();
            let k = key(&["pending-action", account, action_id]);
            let Some(raw) = tx.get_for_update(&k, true)? else {
                claimed = None;
                return Ok(());
            };
            let mut entry = self.unpack(&raw)?;
            if entry["state"] != "queued" {
                claimed = None;
                return Ok(());
            }
            entry["state"] = json!("in_flight");
            entry["claimedAt"] = json!(Utc::now().timestamp());
            let req = entry["request"].clone();
            tx.put(&k, self.pack(&entry))?;
            self.commit(tx)?;
            claimed = Some(req);
            Ok(())
        })?;
        Ok(claimed)
    }

    /// Removes a completed durable action from the store.
    pub fn finish_pending_action(&self, account: &str, action_id: &str) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            tx.delete(key(&["pending-action", account, action_id]))?;
            self.commit(tx)
        })
    }

    /// Lists all durable actions still in `"queued"` state for `account` (in order).
    /// Actions already marked `"in_flight"` are intentionally skipped so non-idempotent
    /// sends (invitation replies, scheduled sends, outbox retries) can never fire twice.
    pub fn list_queued_pending_actions(&self, account: &str) -> Result<Vec<(String, Value)>> {
        let mut out = Vec::new();
        for row in self.rows(key(&["pending-action", account])) {
            let (_k, v) = row?;
            let entry = self.unpack(&v)?;
            if entry["state"] == "queued" {
                let id = val(&entry, "/id");
                if !id.is_empty() {
                    out.push((id, entry["request"].clone()));
                }
            }
        }
        Ok(out)
    }
    pub fn change_folders(
        &self,
        account: &str,
        replace: Option<&Value>,
        new_name: Option<&str>,
    ) -> Result<()> {
        let resolved_junk = self.retrying(|| {
            let k = key(&["account", account]);
            let tx = self.tx();
            let original = self.unpack(&tx.get_for_update(&k, true)?.ok_or("Account missing")?)?;
            let mut config = original.clone();
            let mut resolved_junk: Option<String> = None;
            let mut folders_changed = false;
            if let Some(rows) = replace {
                let provider = val(&config, "/provider");
                let prior_folders = config["folders"].clone();
                let now = Utc::now().timestamp();
                if !config["knownFolders"].is_object() {
                    config["knownFolders"] = remember_folders(&Value::Null, &prior_folders, now);
                }
                let mut next = rows.clone();
                crate::junk::ensure_folder(&provider, &mut next);
                if config["folders"] != next {
                    let ids: BTreeSet<_> = next
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|r| r["id"].as_str())
                        .collect();
                    for f in config["folders"].as_array().into_iter().flatten() {
                        if !f["id"].as_str().is_some_and(|id| ids.contains(id)) {
                            tx.delete(key(&["folder-coverage", account, &val(f, "/id")]))?;
                        }
                    }
                    // Prune deleted/renamed non-virtual folder IDs from persisted favorites atomically
                    // so recreating an IMAP folder with the same name later never resurrects a stale pin.
                    if !ids.is_empty() {
                        let fav_key = key(&["favorite-folders", account]);
                        if let Some(raw) = tx.get_for_update(&fav_key, true)? {
                            if let Some(arr) = self.unpack(&raw)?.as_array() {
                                let kept: Vec<Value> = arr
                                    .iter()
                                    .filter(|v| {
                                        v.as_str().is_some_and(|fid| {
                                            fid.starts_with('@') || ids.contains(fid)
                                        })
                                    })
                                    .cloned()
                                    .collect();
                                if kept.len() != arr.len() {
                                    tx.put(fav_key, self.pack(&Value::Array(kept)))?;
                                }
                            }
                        }
                    }
                    config["folders"] = next;
                    config["foldersDiscovered"] = json!(false);
                    folders_changed = true;
                }
                let has_inbox = provider == "outlook"
                    || rows.as_array().into_iter().flatten().any(|f| {
                        f["synthetic"] != true
                            && f["role"] != "label"
                            && (f["role"] == "inbox" || val(f, "/id").eq_ignore_ascii_case("INBOX"))
                    });
                if has_inbox {
                    config["knownFolders"] = remember_folders(&config["knownFolders"], &config["folders"], now);
                }
                if provider == "outlook" {
                    resolved_junk = config["folders"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|f| f["role"] == crate::junk::ROLE)
                        .map(|f| val(f, "/id"))
                        .filter(|id| !id.is_empty() && !id.eq_ignore_ascii_case("junkemail"));
                }
            }
            if let Some(name) = new_name {
                let folders = config["folders"].as_array_mut().ok_or("Invalid folders")?;
                if folders
                    .iter()
                    .any(|f| val(f, "/name").eq_ignore_ascii_case(name))
                {
                    return Err(crate::i18n::tr("Folder already exists.").into());
                }
                folders.push(json!({"id":name,"name":name,"role":""}));
                folders_changed = true;
            }
            if config != original {
                if folders_changed {
                    let layout_key = key(&["folder-layout", account]);
                    if let Some(raw) = tx.get_for_update(&layout_key, true)? {
                        let mut layout: FolderLayout = self.folder_decode(&raw)?;
                        layout.revision += 1;
                        tx.put(layout_key, self.pack(&json!(layout)))?;
                    }
                    self.sync_folder_tokens_in_tx(
                        &tx,
                        account,
                        Some(&original["folders"]),
                        &config["folders"],
                        &[],
                    )?;
                }
                tx.put(k, self.pack(&config))?;
                self.commit(tx)?;
            }
            Ok(resolved_junk)
        })?;
        // Rescue any Graph messages, queued moves or rules still pointing at
        // the synthetic "junkemail" alias now that we know the real folder ID.
        if let Some(real_junk) = resolved_junk {
            self.migrate_junkemail_alias(account, &real_junk)?;
        }
        Ok(())
    }
    /// Re-files messages, queued moves and rules on an Outlook account from
    /// the well-known `"junkemail"` alias to the mailbox's actual Junk folder ID.
    fn migrate_junkemail_alias(&self, account: &str, real_junk: &str) -> Result<()> {
        let mut ids = vec![];
        for row in self.rows(key(&["list", account, "junkemail"])) {
            let Some(brief) = self.db.get(row?.1)? else { continue };
            let id = val(&self.unpack(&brief)?, "/id");
            if !id.is_empty() {
                ids.push(id);
            }
        }
        for id in ids {
            self.retrying(|| {
                let tx = self.tx();
                let mk = Self::record_key(account, "Mail", &id);
                let Some(bytes) = tx.get_for_update(&mk, true)? else {
                    return Ok(());
                };
                let old = self.unpack(&bytes)?;
                if val(&old, "/folder").eq_ignore_ascii_case("junkemail") {
                    let mut msg = old.clone();
                    msg["folder"] = json!(real_junk);
                    self.write_mail(&tx, account, &id, Some(&old), &msg)?;
                    self.commit(tx)?;
                }
                Ok(())
            })?;
        }
        // Rewrite queued moves still targeting "junkemail".
        let pending_keys: Vec<Box<[u8]>> = self
            .rows(key(&["pending", account]))
            .map(|r| r.map(|(k, _)| k))
            .collect::<std::result::Result<_, _>>()?;
        for k in pending_keys {
            self.retrying(|| {
                let tx = self.tx();
                let Some(bytes) = tx.get_for_update(&k, true)? else {
                    return Ok(());
                };
                let mut job = self.unpack(&bytes)?;
                if job["action"]["type"] == "move"
                    && val(&job, "/action/value").eq_ignore_ascii_case("junkemail")
                {
                    job["action"]["value"] = json!(real_junk);
                    tx.put(&k, self.pack(&job))?;
                    self.commit(tx)?;
                }
                Ok(())
            })?;
        }
        // Rewrite rules whose move action targeted "junkemail".
        let rule_keys: Vec<Box<[u8]>> = self
            .rows(key(&["record", account, "Rules"]))
            .map(|r| r.map(|(k, _)| k))
            .collect::<std::result::Result<_, _>>()?;
        for k in rule_keys {
            self.retrying(|| {
                let tx = self.tx();
                let Some(bytes) = tx.get_for_update(&k, true)? else {
                    return Ok(());
                };
                let mut rule = self.unpack(&bytes)?;
                let mut changed = false;
                if let Some(actions) = rule["actions"].as_array_mut() {
                    for a in actions {
                        if a["type"] == "move" && val(a, "/value").eq_ignore_ascii_case("junkemail") {
                            a["value"] = json!(real_junk);
                            changed = true;
                        }
                    }
                }
                if changed {
                    tx.put(&k, self.pack(&rule))?;
                    self.commit(tx)?;
                }
                Ok(())
            })?;
        }
        Ok(())
    }
    pub fn organizer_version(&self, account: &str, kind: &str) -> Result<Vec<u8>> {
        Ok(self
            .db
            .get(key(&["organizer-version", account, kind]))?
            .unwrap_or_default())
    }
    fn mark_organizer_edit(tx: &Tx, account: &str, kind: &str) -> Result<()> {
        if matches!(kind, "calendar" | "people" | "tasks") {
            tx.put(key(&["organizer-version", account, kind]), uid().as_bytes())?;
        }
        Ok(())
    }
    // A user edit made after fetching began takes precedence over every stale response.
    pub fn cache_organizer(
        &self,
        account: &str,
        kind: &str,
        version: &[u8],
        id: &str,
        item: Option<&Value>,
    ) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            let actual = tx
                .get_for_update(key(&["organizer-version", account, kind]), true)?
                .unwrap_or_default();
            if actual != version {
                return Ok(());
            }
            let k = Self::record_key(account, kind, id);
            if let Some(item) = item {
                let migration = if kind == "calendar" { self.active_rename(&tx, account)? } else { None };
                let mut item = item.clone();
                if item["categories"].is_array() {
                    item["categories"] = json!(crate::categories::names_of(&item));
                }
                let old_val = tx
                    .get_for_update(&k, true)?
                    .map(|old| self.unpack(&old))
                    .transpose()?;
                let unchanged = if let Some(old_val) = &old_val {
                    if kind == "calendar" && tx.get(key(&["cal-dirty", account, id]))?.is_some() {
                        item["categories"] = json!(crate::categories::names_of(old_val));
                    }
                    if kind == "people" {
                        if item["photoPng"].as_str().is_none_or(str::is_empty) {
                            if let Some(p) = old_val["photoPng"].as_str().filter(|s| !s.is_empty()) {
                                item["photoPng"] = json!(p);
                            }
                        }
                        if item["vcard"].as_str().is_none_or(str::is_empty) {
                            if let Some(vc) = old_val["vcard"].as_str().filter(|s| !s.is_empty()) {
                                item["vcard"] = json!(vc);
                            }
                        }
                    }
                    *old_val == item
                } else {
                    false
                };
                let renamed = self.rename_synced_item(&tx, account, id, &mut item, migration.as_ref(), None)?;
                if unchanged && !renamed {
                    return Ok(());
                }
                tx.put(k, self.pack(&item))?;
                if kind == "people" {
                    self.update_contact_index_tx(&tx, account, id, old_val.as_ref(), Some(&item))?;
                    self.invalidate_contact_avatars_tx(&tx, account, old_val.as_ref(), Some(&item))?;
                }
            } else {
                let old_val = if kind == "people" {
                    tx.get_for_update(&k, true)?
                        .map(|old| self.unpack(&old))
                        .transpose()?
                } else {
                    None
                };
                tx.delete(k)?;
                if kind == "people" {
                    self.update_contact_index_tx(&tx, account, id, old_val.as_ref(), None)?;
                    self.invalidate_contact_avatars_tx(&tx, account, old_val.as_ref(), None)?;
                }
            }
            self.commit(tx)?;
            self.changed(kind);
            Ok(())
        })
    }
    fn changed(&self, kind: &str) {
        if kind == "calendar" || kind == "people" {
            self.calendar_changed();
        }
    }
    fn address(&self) -> usize {
        self as *const Self as usize
    }
    /// Wakes the reminder clock, unless this thread is batching changes.
    fn calendar_changed(&self) {
        let held = BATCH.with(|b| match b.get() {
            Some((store, _)) if store == self.address() => {
                b.set(Some((store, true)));
                true
            }
            _ => false,
        });
        if !held {
            self.calendar.bump();
        }
    }
    /// Starts holding back calendar change signals made on this thread, for
    /// a provider refresh that writes many events. Other threads (the user's
    /// edits, visibility changes) still signal at once.
    pub fn calendar_batch(&self) -> CalendarBatch<'_> {
        BATCH.with(|b| b.set(Some((self.address(), false))));
        CalendarBatch(self)
    }
    pub fn prune_organizer(
        &self,
        account: &str,
        kind: &str,
        version: &[u8],
        seen: &std::collections::HashSet<String>,
        covered: &dyn Fn(&Value) -> bool,
    ) -> Result<()> {
        for row in self.rows(key(&["record", account, kind])) {
            let v = self.unpack(&row?.1)?;
            let id = val(&v, "/id");
            if !seen.contains(&id) && covered(&v) {
                self.cache_organizer(account, kind, version, &id, None)?;
            }
        }
        Ok(())
    }
    /// Keeps what Microsoft said about a message's meeting on the message,
    /// so the answer buttons need asking once. A later sync keeps it too.
    pub fn note_meeting(&self, account: &str, id: &str, meeting: &Value) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            let k = Self::record_key(account, "Mail", id);
            let mut msg = self.unpack(&tx.get_for_update(&k, true)?.ok_or(crate::i18n::tr("This item is no longer available."))?)?;
            if msg["meeting"] == *meeting {
                return Ok(());
            }
            msg["meeting"] = meeting.clone();
            self.put_mail_record(&tx, account, id, &msg, &mut WriteBatchCtx::default())?;
            self.commit(tx)
        })
    }
    pub fn record_if_present(&self, account: &str, kind: &str, id: &str) -> Result<Option<Value>> {
        self.db.get(Self::record_key(account, kind, id))?.map(|raw| self.unpack(&raw)).transpose()
    }
    pub fn record(&self, account: &str, kind: &str, id: &str) -> Result<Value> {
        self.record_if_present(account, kind, id)?.ok_or_else(|| crate::i18n::tr("This item is no longer available.").into())
    }
    fn tokens(&self, text: &str) -> BTreeSet<String> {
        self.trigrams(&crate::search::normalize(text))
    }
    /// Legacy v1 search trigrams (`.to_lowercase()` without Arabic/multilingual
    /// normalization), used only to remove pre-v2 `"search"` postings when a
    /// message is updated, deleted, or migrated to `"search2"`.
    fn legacy_tokens(&self, text: &str) -> BTreeSet<String> {
        self.trigrams(&text.to_lowercase())
    }
    fn trigram_tag(&self, tri: &str) -> String {
        use hmac::{Hmac, Mac};
        let mut tag = Hmac::<Sha256>::new_from_slice(&self.search_key).unwrap();
        tag.update(tri.as_bytes());
        format!("{:x}", tag.finalize().into_bytes())[..20].to_owned()
    }
    fn trigrams(&self, normalized: &str) -> BTreeSet<String> {
        let chars: Vec<_> = normalized.chars().collect();
        chars
            .windows(3)
            .map(|w| self.trigram_tag(&w.iter().collect::<String>()))
            .collect()
    }
    fn legacy_search_keys(&self, account: &str, id: &str, msg: &Value) -> Vec<Vec<u8>> {
        let folder = val(msg, "/folder");
        let sort = sort_key(list_stamp(msg));
        let (title, sender, address) = Self::search_fields(msg);
        let mut secondary = Vec::new();
        if msg["protonBody"] == true {
            for (view, member) in [
                ("5", !matches!(folder.as_str(), "3" | "4")),
                ("10", msg["flagged"] == true),
                ("7", msg["protonSent"] == true),
                ("8", msg["protonDraftFolder"] == true),
            ] {
                if member && view != folder {
                    secondary.push(view);
                }
            }
        }
        let mut keys = Vec::new();
        for t in self.legacy_tokens(&format!("{title} {sender} {address}")) {
            keys.push(key(&["search", account, &folder, &t, &sort, id]));
            for view in &secondary {
                keys.push(key(&["search", account, view, &t, &sort, id]));
            }
        }
        keys.sort();
        keys.dedup();
        keys
    }
    fn has_search_entry(&self, tx: &Tx, account: &str, id: &str, msg: &Value) -> Result<bool> {
        let (title, sender, address) = Self::search_fields(msg);
        let prefix: String = crate::search::normalize(&format!("{title} {sender} {address}")).chars().take(3).collect();
        let Some(token) = self.trigrams(&prefix).into_iter().next() else {
            return Ok(true);
        };
        let sort = sort_key(list_stamp(msg));
        Ok(tx.get(key(&["search2", account, &val(msg, "/folder"), &token, &sort, id]))?.is_some())
    }
    fn body_search_keys(&self, account: &str, id: &str, msg: &Value) -> Vec<Vec<u8>> {
        if msg["pendingPurge"].is_string() {
            return Vec::new();
        }
        let folder = val(msg, "/folder");
        let sort = sort_key(list_stamp(msg));
        let mut keys = vec![key(&["searchb", account, &folder, &sort, id])];
        if msg["protonBody"] == true {
            for (view, member) in [
                ("5", !matches!(folder.as_str(), "3" | "4")),
                ("10", msg["flagged"] == true),
                ("7", msg["protonSent"] == true),
                ("8", msg["protonDraftFolder"] == true),
            ] {
                if member && view != folder {
                    keys.push(key(&["searchb", account, view, &sort, id]));
                }
            }
        }
        keys
    }
    fn has_body_search_entry(
        &self,
        tx: &Tx,
        account: &str,
        id: &str,
        msg: &Value,
        expected_tag: [u8; crate::body_index::BRIEF_TAG_LEN],
    ) -> Result<bool> {
        if msg["pendingPurge"].is_string() {
            return Ok(true);
        }
        let sort = sort_key(list_stamp(msg));
        let primary = key(&["searchb", account, &val(msg, "/folder"), &sort, id]);
        let Some(raw) = tx.get(primary)?.filter(|raw| crate::body_index::bloom_brief_tag(raw) == Some(expected_tag)) else {
            return Ok(false);
        };
        Ok(crate::body_index::covers_files(&raw) || !self.has_file_text(tx, account, id)?)
    }
    fn search_fields(msg: &Value) -> (String, String, String) {
        let mut sender = val(msg, "/from/emailAddress/name");
        let address = val(msg, "/from/emailAddress/address");
        if sender.is_empty() {
            sender = address.clone();
        }
        (val(msg, "/subject"), sender, address)
    }
    /// Single source of truth for per-message `(suspicious, verdict_known, authorship)` used by
    /// `write_mail_with` briefs, `Store::thread()`, and resumable legacy brief backfill.
    /// Uses `crate::pictures::authorship(&pi).signed_domain()` as the sole positive trust gate.
    #[allow(clippy::too_many_arguments)]
    fn classify_mail_policy(
        account: &str,
        msg: &Value,
        folder_is_junk: bool,
        folder_is_own: bool,
        provider: crate::pictures::ReceivingProvider,
        trusted_auth_host: Option<&str>,
        own_domain: &str,
        own_tenant: Option<&crate::pictures::OwnTenant>,
        own_addresses: &[String],
    ) -> (bool, bool, crate::avatar::AuthorshipVerdict) {
        let Some(map) = msg.as_object() else {
            return (folder_is_junk, folder_is_own || folder_is_junk, crate::avatar::AuthorshipVerdict::Unknown);
        };
        let folder_role = if folder_is_junk { Some("junk") } else { None };
        let html = val(msg, "/html");
        let mut pi = crate::pictures::policy_input_from_map(account, map, folder_role, provider, &html);
        pi.own_domain = own_domain.to_owned();
        pi.own_tenant = own_tenant.cloned();
        pi.own_addresses = own_addresses.to_vec();
        pi.own_sender = crate::pictures::is_own_sender(&pi.sender, &pi.own_addresses);
        if let Some(h) = trusted_auth_host {
            pi.trusted_auth_host = h.to_owned();
        }
        let (suspicious, raw_authorship) = crate::pictures::classify_message_policy(&pi);
        let authorship = crate::avatar::AuthorshipVerdict::from_authorship(&raw_authorship);
        let verdict_known = msg["policyEvidenceVersion"].as_u64()
            == Some(crate::pictures::POLICY_EVIDENCE_VERSION)
            || folder_is_own
            || folder_is_junk;
        (suspicious, verdict_known, authorship)
    }
    fn listing(&self, account: &str, id: &str, msg: &Value, group: &str) -> (Vec<Vec<u8>>, Value) {
        let folder = val(msg, "/folder");
        let date = val(msg, "/receivedDateTime");
        let sort = sort_key(list_stamp(msg));
        let (title, sender, address) = Self::search_fields(msg);
        let preview: String = msg
            .pointer("/body/content")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(120)
            .map(|c| if c.is_whitespace() { ' ' } else { c })
            .collect();
        let cats: Vec<String> = crate::categories::names_of(msg);
        let tab = crate::focused::classification_of(msg);
        let mut brief = json!({"id":id,"title":title,"wakeAt":msg["wakeAt"],"sender":sender,"address":address,"date":date,"read":msg["isRead"],"flagged":msg["flagged"] == true,"preview":preview,"categories":cats,"tab":tab});
        // For search's to:, cc: and has:attachment without reading the whole message.
        // Always write `cc` (even when empty) so `cc:` never decrypts whole records.
        brief["to"] = json!(recipients(msg));
        brief["cc"] = json!(cc_recipients(msg));
        brief["pinned"] = json!(msg["pinned"] == true);
        brief["attach"] = json!(msg["hasAttachments"] == true);
        // A cheap negative test. Resolve aliases at search time so changes
        // to the account never require rewriting the mailbox.
        if let Some(body) = msg
            .pointer("/body/content")
            .and_then(Value::as_str)
            .filter(|s| !s.trim().is_empty())
        {
            brief["mayMention"] = json!(body.contains('@'));
        }
        let importance = val(msg, "/importance");
        brief["importance"] = json!(if importance.eq_ignore_ascii_case("normal") {
            ""
        } else {
            importance.as_str()
        });
        brief["size"] = json!(crate::body_index::estimate_size(msg));
        brief["sized"] = json!(crate::body_index::knows_size(msg));
        brief["folder"] = json!(folder);
        if let Some(woke) = msg["wokeAt"].as_i64() {
            brief["wokeAt"] = json!(woke);
        }
        if msg["pendingPurge"].is_string() {
            brief["pendingPurge"] = json!(true);
            brief["preview"] = json!("");
        }
        let mut keys = vec![
            key(&["list", account, &folder, &sort, id]),
            self.tab_key(account, id, msg),
            key(&["tabthread", account, &folder, tab, &sort, group, id]),
        ];
        // A woken message sorts by its wake, newer than its date: `search_mail`
        // finds it here when a `before:` bound would skip its keys.
        if msg["wokeAt"].is_i64() || msg["pinned"] == true {
            keys.push(key(&["woke", account, &sort, id]));
        }
        if msg["flagged"] == true {
            keys.push(key(&["list", account, "@star", &sort, id]));
        }
        let mut secondary = Vec::new();
        if msg["protonBody"] == true {
            for (view, member) in [
                ("5", !matches!(folder.as_str(), "3" | "4")),
                ("10", msg["flagged"] == true),
                ("7", msg["protonSent"] == true),
                ("8", msg["protonDraftFolder"] == true),
            ] {
                if member && view != folder {
                    secondary.push(view);
                    keys.push(key(&["list", account, view, &sort, id]));
                }
            }
        }
        for cat in msg["categories"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            keys.push(key(&["label", account, cat, &sort, id]));
        }
        for t in self.tokens(&format!("{title} {sender} {address}")) {
            keys.push(key(&["search2", account, &folder, &t, &sort, id]));
            for view in &secondary {
                keys.push(key(&["search2", account, view, &t, &sort, id]));
            }
        }
        keys.extend(self.sender_keys(account, &folder, &val(msg, "/from/emailAddress/address"), id));
        keys.extend(self.thread_keys(account, id, msg, group));
        (keys, brief)
    }
    /// A message's entries under its sender and the sender's domain, so a
    /// Sweep reads that sender's mail alone.
    fn sender_keys(&self, account: &str, folder: &str, address: &str, id: &str) -> Vec<Vec<u8>> {
        use unicode_casefold::UnicodeCaseFold;
        let address: String = address.trim().case_fold().collect();
        if address.is_empty() {
            return vec![];
        }
        let mut keys = vec![key(&["from", account, &self.sender_tag(&address, false), folder, id])];
        if let Some((_, domain)) = address.rsplit_once('@').filter(|(_, d)| !d.trim().is_empty()) {
            keys.push(key(&["from", account, &self.sender_tag(domain.trim(), true), folder, id]));
        }
        keys
    }
    /// The index tag of an address or, with `domain`, of everyone there.
    fn sender_tag(&self, sender: &str, domain: bool) -> String {
        self.keyed_tag(if domain { b"from-domain" } else { b"from" }, sender)
    }
    /// The conversation index entries of one message, each pointing at its
    /// summary: the folder's messages newest first, with the conversation
    /// tag in the key so a grouped list reads no records to group; one
    /// conversation's messages in one folder (`member_key`); and in every
    /// folder, with the folder last so a merge finds the other entries.
    /// `group` is the tag of the conversation the message groups under
    /// (`group`), all of whose messages' entries carry it.
    fn thread_keys(&self, account: &str, id: &str, msg: &Value, group: &str) -> Vec<Vec<u8>> {
        let folder = val(msg, "/folder");
        let sort = format!("{:016x}", !(received_micros(msg).max(0) as u64));
        let list_sort = (msg["wokeAt"].is_i64() || msg["pinned"] == true).then(|| sort_key(list_stamp(msg)));
        vec![
            key(&[
                "thread",
                account,
                &folder,
                list_sort.as_ref().unwrap_or(&sort),
                group,
                id,
            ]),
            self.member_key(account, id, msg, group),
            key(&["members", account, group, &sort, id, &folder]),
        ]
    }
    /// A message's entry under its folder and Focused/Other tab. While it is
    /// there, the message is counted in that tab's counters.
    fn tab_key(&self, account: &str, id: &str, msg: &Value) -> Vec<u8> {
        let sort = sort_key(list_stamp(msg));
        let tab = crate::focused::classification_of(msg);
        key(&["tablist", account, &val(msg, "/folder"), tab, &sort, id])
    }
    /// Applies (total, unread) counter deltas to `tabstat` keys in sorted
    /// `(folder, tab)` order so opposite-direction tab moves cannot deadlock.
    fn adjust_tabstat(
        &self,
        tx: &Tx,
        account: &str,
        deltas: &[(String, &'static str, i64, i64)],
    ) -> Result<()> {
        let mut merged: std::collections::BTreeMap<(&str, &str), (i64, i64)> = Default::default();
        for (folder, tab, dt, du) in deltas {
            let entry = merged.entry((folder.as_str(), *tab)).or_insert((0, 0));
            entry.0 += dt;
            entry.1 += du;
        }
        for ((folder, tab), (dt, du)) in merged {
            if dt == 0 && du == 0 {
                continue;
            }
            let k = key(&["tabstat", account, folder, tab]);
            let (total, unread) = counts(tx.get_for_update(&k, true)?);
            let total = total.saturating_add_signed(dt);
            let unread = unread.saturating_add_signed(du).min(total);
            if total == 0 {
                tx.delete(k)?;
            } else {
                let mut bytes = total.to_be_bytes().to_vec();
                bytes.extend(unread.to_be_bytes());
                tx.put(k, bytes)?;
            }
        }
        Ok(())
    }
    /// A message's entry under its conversation in its folder. While it is
    /// there, the message is counted in that conversation's counters.
    fn member_key(&self, account: &str, id: &str, msg: &Value, group: &str) -> Vec<u8> {
        let sort = format!("{:016x}", !(received_micros(msg).max(0) as u64));
        key(&["conv", account, &val(msg, "/folder"), group, &sort, id])
    }
    /// Adds `by` to the message and, if unread, to the unread counter of its
    /// conversation in its folder, in the writer's transaction.
    fn count(&self, tx: &Tx, account: &str, msg: &Value, group: &str, by: i64) -> Result<()> {
        let k = key(&["convstat", account, &val(msg, "/folder"), group]);
        let (total, unread) = counts(tx.get_for_update(&k, true)?);
        let total = total.saturating_add_signed(by);
        let unread = if msg["isRead"] == true { unread } else { unread.saturating_add_signed(by) }.min(total);
        if total == 0 {
            tx.delete(k)?;
        } else {
            let mut bytes = total.to_be_bytes().to_vec();
            bytes.extend(unread.to_be_bytes());
            tx.put(k, bytes)?;
        }
        Ok(())
    }
    /// Whether any key of `family` remains for `account`.
    #[cfg(test)]
    pub fn has_keys(&self, family: &str, account: &str) -> bool {
        self.rows(key(&[family, account])).next().is_some()
    }
    /// The conversation a stored message groups under, aliases followed.
    #[cfg(test)]
    pub fn grouped_as(&self, account: &str, id: &str) -> Result<String> {
        let tx = self.tx();
        let msg = self.unpack(&tx.get(Self::record_key(account, "Mail", id))?.ok_or("No such message")?)?;
        self.root(&tx, account, &conversation_of(&msg, id))
    }
    #[cfg(test)]
    pub fn thread_tags(&self, account: &str, folder: &str, id: &str) -> Vec<String> {
        self.rows(key(&["thread", account, folder])).filter_map(|row| {
            let (k, _) = row.unwrap();
            let parts = split_key(&k);
            (parts[5] == id.as_bytes()).then(|| String::from_utf8_lossy(parts[4]).into_owned())
        }).collect()
    }
    /// A conversation's messages and unread messages in one folder.
    #[cfg(test)]
    pub fn conversation_counts(&self, account: &str, folder: &str, tag: &str) -> Result<(u64, u64)> {
        Ok(counts(self.db.get(key(&["convstat", account, folder, tag]))?))
    }
    /// Takes a message out of the lists, search and conversation index, and
    /// off its conversation's counters if it was counted there.
    fn unlist(&self, tx: &Tx, account: &str, id: &str, msg: &Value) -> Result<()> {
        if let Some((folder, tab, unread)) = self.unlist_inner(tx, account, id, msg)? {
            self.adjust_tabstat(tx, account, &[(folder, tab, -1, if unread { -1 } else { 0 })])?;
        }
        Ok(())
    }
    /// Like `unlist`, but returns the removed `(folder, tab, unread)` counter
    /// delta so `write_mail` can merge and apply old+new tabstat updates in
    /// sorted key order.
    fn unlist_inner(&self, tx: &Tx, account: &str, id: &str, msg: &Value) -> Result<Option<(String, &'static str, bool)>> {
        let group = self.group(tx, account, id, msg)?;
        let counted = tx.get_for_update(self.member_key(account, id, msg, &group), true)?.is_some();
        let tab_counted = tx.get_for_update(self.tab_key(account, id, msg), true)?.is_some();
        for k in self.listing(account, id, msg, &group).0 {
            tx.delete(k)?;
        }
        for k in self.body_search_keys(account, id, msg) {
            tx.delete(k)?;
        }
        if !self.search_v2_ready.load(Ordering::Acquire) {
            for k in self.legacy_search_keys(account, id, msg) {
                tx.delete(k)?;
            }
        }
        if counted {
            self.count(tx, account, msg, &group, -1)?;
        }
        Ok(tab_counted.then(|| (val(msg, "/folder"), crate::focused::classification_of(msg), msg["isRead"] != true)))
    }
    /// The tag of the conversation a message groups under: its own, or the
    /// one that was merged with it (`root`).
    fn group(&self, tx: &Tx, account: &str, id: &str, msg: &Value) -> Result<String> {
        Ok(self.tag(&self.root(tx, account, &conversation_of(msg, id))?))
    }
    /// The conversation that `conversation` groups under, following the
    /// aliases merges left: a merge points the smaller conversation at the
    /// larger one and moves only its index entries, so no message record is
    /// written again. A chain walked is shortened to point at the end.
    ///
    /// Every alias key read is locked, the absent one that ends the chain
    /// included, so the answer holds until the transaction ends: a merge
    /// must lock that key to alias the conversation, so it waits for this
    /// writer, or this writer waits for it and reads the alias it left. A
    /// writer therefore never files or unlists a message under a
    /// conversation merged away meanwhile, and a merge never joins a stale
    /// root. Writers that resolve aliases run under `retrying`, as these
    /// locks can meet in a deadlock the store detects.
    fn root(&self, tx: &Tx, account: &str, conversation: &str) -> Result<String> {
        let mut current = conversation.to_owned();
        let mut walked = vec![];
        for _ in 0..ALIAS_HOPS {
            let tag = self.tag(&current);
            let Some(v) = tx.get_for_update(key(&["alias", account, &tag]), true)? else { break };
            let next = val(&self.unpack(&v)?, "/conversation");
            if next.is_empty() || next == current {
                break;
            }
            walked.push(tag);
            current = next;
        }
        if walked.len() > 1 {
            let direct = self.pack(&json!({"conversation":current}));
            for tag in &walked[..walked.len() - 1] {
                tx.put(key(&["alias", account, tag]), &direct)?;
            }
        }
        Ok(current)
    }
    /// The tag a conversation's messages are indexed under, given the tag a
    /// list row carried before any merge since.
    fn root_tag(&self, get: impl Fn(&[u8]) -> Result<Option<Vec<u8>>>, account: &str, tag: &str) -> Result<String> {
        let mut tag = tag.to_owned();
        for _ in 0..ALIAS_HOPS {
            let Some(v) = get(&key(&["alias", account, &tag]))? else { break };
            let next = val(&self.unpack(&v)?, "/conversation");
            if next.is_empty() || self.tag(&next) == tag {
                break;
            }
            tag = self.tag(&next);
        }
        Ok(tag)
    }
    /// The entries naming a message under each Message-ID its headers name,
    /// so a parent that arrives late finds its replies.
    fn refby_keys(&self, account: &str, id: &str, msg: &Value) -> Vec<Vec<u8>> {
        let mut refs = message_ids(&val(msg, "/references"));
        refs.extend(message_ids(&val(msg, "/inReplyTo")));
        refs.sort();
        refs.dedup();
        refs.iter().map(|r| key(&["refby", account, &self.tag(r), id])).collect()
    }
    /// The keys under `prefix`, as the transaction sees them: its own
    /// writes included.
    fn tx_keys(&self, tx: &Tx, prefix: Vec<u8>) -> Result<Vec<Box<[u8]>>> {
        let mut bounds = ReadOptions::default();
        bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let mut out = vec![];
        for row in tx.iterator_opt(IteratorMode::Start, bounds) {
            out.push(row?.0);
        }
        Ok(out)
    }
    /// Domain-separated keyed HMAC tag so keys across unrelated families
    /// (conversations, correspondents, sender overrides) cannot be correlated on disk.
    fn keyed_tag(&self, domain: &[u8], value: &str) -> String {
        use hmac::{Hmac, Mac};
        let mut tag = Hmac::<Sha256>::new_from_slice(&self.search_key).unwrap();
        tag.update(domain);
        tag.update(b"\0");
        tag.update(value.as_bytes());
        format!("{:x}", tag.finalize().into_bytes())[..24].to_owned()
    }
    /// A conversation as it appears in index keys: keyed with the search
    /// key, so the profile on disk does not show which messages are replies.
    fn tag(&self, conversation: &str) -> String {
        self.keyed_tag(b"conversation", conversation)
    }
    /// Domain-separated HMAC tag for `correspondent` keys.
    fn correspondent_tag(&self, addr: &str) -> String {
        self.keyed_tag(b"correspondent", addr)
    }
    /// Domain-separated HMAC tag for `correspondent_dom` domain-skeleton index keys.
    fn correspondent_domain_tag(&self, skel: &str) -> String {
        self.keyed_tag(b"correspondent_dom", skel)
    }
    /// Domain-separated HMAC tag for `contact` address index keys.
    fn contact_tag(&self, addr: &str) -> String {
        self.keyed_tag(b"contact", addr)
    }
    fn contact_emails(v: &Value) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for e in v["emailAddresses"].as_array().into_iter().flatten() {
            let raw = val(e, "/address");
            if !crate::avatar::address_photo_eligible(&raw) {
                continue;
            }
            let addr = crate::avatar::normalize_email(&raw);
            if !addr.is_empty() && addr.len() <= 320 && !addr.chars().any(char::is_control) {
                out.insert(addr);
            }
        }
        let raw_direct = val(v, "/email");
        if crate::avatar::address_photo_eligible(&raw_direct) {
            let direct = crate::avatar::normalize_email(&raw_direct);
            if !direct.is_empty() && direct.len() <= 320 && !direct.chars().any(char::is_control) {
                out.insert(direct);
            }
        }
        out
    }
    /// Maintains the keyed HMAC index `contact/<scope>/<tag>/<id>` inside the
    /// same transaction as the `record/<scope>/people/<id>` write/delete.
    fn update_contact_index_tx(
        &self,
        tx: &Tx,
        scope: &str,
        id: &str,
        old: Option<&Value>,
        new: Option<&Value>,
    ) -> Result<()> {
        let old_emails = old.map(Self::contact_emails).unwrap_or_default();
        let new_emails = new.map(Self::contact_emails).unwrap_or_default();
        let mut ops: Vec<(Vec<u8>, bool)> = Vec::new();
        for addr in old_emails.difference(&new_emails) {
            ops.push((key(&["contact", scope, &self.contact_tag(addr), id]), false));
        }
        for addr in &new_emails {
            ops.push((key(&["contact", scope, &self.contact_tag(addr), id]), true));
        }
        ops.sort_by(|a, b| a.0.cmp(&b.0));
        for (k, present) in ops {
            if present {
                tx.put(k, b"1")?;
            } else {
                tx.delete(k)?;
            }
        }
        Ok(())
    }
    fn legacy_contact_emails(v: &Value) -> BTreeSet<String> {
        let mut out = BTreeSet::new();
        for e in v["emailAddresses"].as_array().into_iter().flatten() {
            let addr = val(e, "/address").trim().to_lowercase();
            if !addr.is_empty() && addr.len() <= 320 && !addr.chars().any(char::is_control) {
                out.insert(addr);
            }
        }
        let direct = val(v, "/email").trim().to_lowercase();
        if !direct.is_empty() && direct.len() <= 320 && !direct.chars().any(char::is_control) {
            out.insert(direct);
        }
        out
    }
    /// One-time backfill / v3 normalization & eligibility migration of `contact/<scope>/<tag>/<id>`:
    /// - Scans ONLY `record/<scope>/people/` per known scope via keys-only raw iterator (never
    ///   scanning Mail/Calendar/Tasks records or copying values).
    /// - Removes orphan `contact/<scope>/<tag>/<id>` rows whose `(scope, id)` has no live
    ///   contact record so contacts deleted by an older binary never resurrect.
    /// - Removes stale legacy/ineligible keys and writes eligible normalized keys in bounded
    ///   transactions that lock and reread each record in sorted key order.
    fn ensure_contact_index(&self) -> Result<()> {
        const CONTACT_INDEX_VERSION: &[u8] = b"3";
        if self.contact_index_ready.load(Ordering::Acquire) {
            return Ok(());
        }
        let done = key(&["settings", "contact-index-done"]);
        if self.db.get(&done)?.as_deref() == Some(CONTACT_INDEX_VERSION) {
            self.contact_index_ready.store(true, Ordering::Release);
            return Ok(());
        }
        let mut scopes: BTreeSet<String> = BTreeSet::new();
        scopes.insert(crate::calendar::LOCAL.to_owned());
        for k in self.row_keys(key(&["account"]))? {
            let parts = split_key(&k);
            if parts.len() == 2 {
                scopes.insert(String::from_utf8_lossy(parts[1]).into_owned());
            }
        }
        let mut records: Vec<(Vec<u8>, String, String)> = Vec::new();
        let mut live_ids: std::collections::HashSet<(String, String)> = std::collections::HashSet::new();
        for scope in &scopes {
            for k in self.row_keys(key(&["record", scope, "people"]))? {
                let parts = split_key(&k);
                if parts.len() != 4 || parts[2] != b"people" {
                    continue;
                }
                let id = String::from_utf8_lossy(parts[3]).into_owned();
                live_ids.insert((scope.clone(), id.clone()));
                records.push((k, scope.clone(), id));
            }
        }
        // Remove orphan `contact/<scope>/<tag>/<id>` rows whose contact record no longer exists
        // (e.g. deleted by an older binary) or whose scope was removed.
        let mut orphans: Vec<Vec<u8>> = Vec::new();
        for k in self.row_keys(key(&["contact"]))? {
            let parts = split_key(&k);
            if parts.len() == 4 {
                let scope = String::from_utf8_lossy(parts[1]).into_owned();
                let id = String::from_utf8_lossy(parts[3]).into_owned();
                if !live_ids.contains(&(scope, id)) {
                    orphans.push(k);
                }
            }
        }
        orphans.sort();
        const BACKFILL_CHUNK: usize = 64;
        for chunk in orphans.chunks(BACKFILL_CHUNK) {
            self.retrying(|| {
                let tx = self.tx();
                for ck in chunk {
                    // Re-verify record is still absent before deleting orphan index key.
                    let parts = split_key(ck);
                    if parts.len() == 4 {
                        let scope = String::from_utf8_lossy(parts[1]);
                        let id = String::from_utf8_lossy(parts[3]);
                        let rk = Self::record_key(&scope, "people", &id);
                        if tx.get_for_update(&rk, true)?.is_none() {
                            tx.delete(ck)?;
                        }
                    }
                }
                tx.commit()?;
                Ok(())
            })?;
        }
        records.sort_by(|a, b| a.0.cmp(&b.0));
        for chunk in records.chunks(BACKFILL_CHUNK) {
            self.retrying(|| {
                let tx = self.tx();
                let mut ops: Vec<(Vec<u8>, bool)> = Vec::new();
                for (rk, scope, id) in chunk {
                    // Lock and reread in sorted record-key order (matching store_item/remove).
                    let Some(raw) = tx.get_for_update(rk, true)? else {
                        continue;
                    };
                    if let Ok(v) = self.unpack(&raw) {
                        let new_emails = Self::contact_emails(&v);
                        let mut old_emails = Self::legacy_contact_emails(&v);
                        // Also drop any v2-indexed normalized keys for now-ineligible raw addresses.
                        for e in v["emailAddresses"].as_array().into_iter().flatten() {
                            let norm = crate::avatar::normalize_email(&val(e, "/address"));
                            if !norm.is_empty() {
                                old_emails.insert(norm);
                            }
                        }
                        let norm_direct = crate::avatar::normalize_email(&val(&v, "/email"));
                        if !norm_direct.is_empty() {
                            old_emails.insert(norm_direct);
                        }
                        for stale in old_emails.difference(&new_emails) {
                            ops.push((key(&["contact", scope, &self.contact_tag(stale), id]), false));
                        }
                        for addr in &new_emails {
                            ops.push((key(&["contact", scope, &self.contact_tag(addr), id]), true));
                        }
                    }
                }
                ops.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                ops.dedup_by(|a, b| {
                    if a.0 == b.0 {
                        // Put (`true`) wins over delete (`false`) for the same key.
                        b.1 = b.1 || a.1;
                        true
                    } else {
                        false
                    }
                });
                for (ck, present) in ops {
                    if present {
                        tx.put(ck, b"1")?;
                    } else {
                        tx.delete(ck)?;
                    }
                }
                tx.commit()?;
                Ok(())
            })?;
        }
        self.retrying(|| {
            let tx = self.tx();
            tx.put(&done, CONTACT_INDEX_VERSION)?;
            tx.commit()?;
            Ok(())
        })?;
        self.contact_index_ready.store(true, Ordering::Release);
        Ok(())
    }
    #[cfg(test)]
    pub fn downgrade_contact_index_to_v1_for_test(&self) -> Result<()> {
        let mut stale: Vec<Vec<u8>> = Vec::new();
        for row in self.rows(key(&["contact"])) {
            let (k, _) = row?;
            stale.push(k.to_vec());
        }
        for k in stale {
            self.db.delete(k)?;
        }
        for row in self.rows(key(&["record"])) {
            let (k, raw) = row?;
            let parts = split_key(&k);
            if parts.len() != 4 || parts[2] != b"people" {
                continue;
            }
            let scope = String::from_utf8_lossy(parts[1]).into_owned();
            let id = String::from_utf8_lossy(parts[3]).into_owned();
            if let Ok(v) = self.unpack(&raw) {
                for addr in Self::legacy_contact_emails(&v) {
                    self.db
                        .put(key(&["contact", &scope, &self.contact_tag(&addr), &id]), b"1")?;
                }
            }
        }
        self.db.put(key(&["settings", "contact-index-done"]), b"1")?;
        self.contact_index_ready.store(false, Ordering::Release);
        Ok(())
    }
    #[cfg(test)]
    pub fn plant_stale_contact_index_v2_for_test(
        &self,
        entries: &[(&str, &str, &str)],
    ) -> Result<()> {
        for &(scope, norm_addr, id) in entries {
            self.db.put(
                key(&["contact", scope, &self.contact_tag(norm_addr), id]),
                b"1",
            )?;
        }
        self.db.put(key(&["settings", "contact-index-done"]), b"2")?;
        self.contact_index_ready.store(false, Ordering::Release);
        Ok(())
    }
    /// Domain-separated HMAC tag for Focused Inbox `override` keys.
    fn override_tag(&self, addr: &str) -> String {
        self.keyed_tag(b"override", addr)
    }
    /// Works out the conversation of a message about to be stored, unless it
    /// already has one: Microsoft's conversation ID; else the conversation of
    /// a stored copy or of the first stored message its headers name; else the
    /// first message its References name; else, for a reply without those
    /// headers, a conversation with the same subject that had mail within
    /// `SUBJECT_WINDOW_HOURS`; else a conversation of its own. Replies stored
    /// earlier under a conversation of their own, because this message was
    /// missing, join its conversation in the same transaction. Returns the
    /// conversation to store, or None to keep the message's own.
    fn assign_conversation(&self, tx: &Tx, account: &str, id: &str, msg: &Value) -> Result<Option<String>> {
        let current = val(msg, "/conversation");
        let microsoft = val(msg, "/conversationId");
        if !microsoft.is_empty() {
            let c = format!("g:{microsoft}");
            return Ok((c != current).then_some(c));
        }
        if !current.is_empty() {
            return Ok(None);
        }
        let own = message_ids(&val(msg, "/internetMessageId")).into_iter().next();
        let mut refs = message_ids(&val(msg, "/references"));
        refs.extend(message_ids(&val(msg, "/inReplyTo")));
        let stamp = received_micros(msg);
        let (subject, reply) = topic(&val(msg, "/subject"));
        let mut found = None;
        // A stored copy first, then the thread's root and on down its replies.
        for r in own.iter().chain(refs.iter()) {
            if let Some(v) = tx.get(key(&["msgid", account, &self.tag(r)]))? {
                found = Some(val(&self.unpack(&v)?, "/conversation"));
                break;
            }
        }
        if found.is_none() {
            found = refs.first().map(|root| format!("h:{root}"));
        }
        if found.is_none() && reply && !subject.is_empty() {
            if let Some(v) = tx.get(key(&["topic", account, &self.tag(&subject)]))? {
                let seen = self.unpack(&v)?;
                let gap = (stamp - seen["at"].as_i64().unwrap_or(i64::MIN / 2)).unsigned_abs();
                if gap <= SUBJECT_WINDOW_HOURS as u64 * 3_600_000_000 {
                    found = Some(val(&seen, "/conversation"));
                }
            }
        }
        let conversation = found
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| own.as_ref().map_or_else(|| format!("m:{id}"), |o| format!("h:{o}")));
        // The conversation it was merged into, if it was.
        let conversation = self.root(tx, account, &conversation)?;
        for k in self.refby_keys(account, id, msg) {
            tx.put(k, b"")?;
        }
        self.remember_conversation(tx, account, own.as_deref(), &subject, stamp, &conversation)?;
        if let Some(own) = &own {
            self.reconcile(tx, account, id, own, &conversation)?;
        }
        Ok(Some(conversation))
    }
    /// Stored messages that name `own` in their headers but were filed under
    /// another conversation, because this message was not there yet, join
    /// `into` with the rest of their conversation.
    fn reconcile(&self, tx: &Tx, account: &str, id: &str, own: &str, into: &str) -> Result<()> {
        let target = self.root(tx, account, into)?;
        let mut apart = BTreeSet::new();
        for k in self.tx_keys(tx, key(&["refby", account, &self.tag(own)]))? {
            let Some(r) = split_key(&k).get(3).map(|p| String::from_utf8_lossy(p).into_owned()) else {
                continue;
            };
            if r == id {
                continue;
            }
            let Some(bytes) = tx.get(Self::record_key(account, "Mail", &r))? else {
                continue;
            };
            let Ok(msg) = self.unpack(&bytes) else {
                continue;
            };
            let theirs = self.root(tx, account, &conversation_of(&msg, &r))?;
            // Microsoft's conversations are Microsoft's to keep.
            if theirs != target && !theirs.starts_with("g:") {
                apart.insert(theirs);
            }
        }
        for from in apart {
            self.merge_conversation(tx, account, &from, into)?;
        }
        Ok(())
    }
    /// Joins conversations `from` and `into`, in the caller's transaction:
    /// the one with fewer messages becomes an alias of the other, and its
    /// index entries and counters move there. Message records keep the
    /// conversation they were stored with, and everything that groups
    /// resolves it through the aliases (`root`). As the smaller side always
    /// moves, a message's entries move at most log2(n) times however its
    /// conversation's mail arrives, so a chain arriving newest first costs
    /// linear time, and no merge writes a message's record (only woken members
    /// lacking an ordinary thread key do an unlocked read to learn their
    /// promoted timestamp).
    fn merge_conversation(&self, tx: &Tx, account: &str, from: &str, into: &str) -> Result<()> {
        let (a, b) = (self.root(tx, account, from)?, self.root(tx, account, into)?);
        if a == b {
            return Ok(());
        }
        let (ta, tb) = (self.tag(&a), self.tag(&b));
        let (root, child, to) = if self.fewer_members(tx, account, &ta, &tb)? { (b, ta, tb) } else { (a, tb, ta) };
        // Phase 1 (unlocked): validate every child member's membership, conv,
        // and thread keys BEFORE publishing the alias or moving any entries/convstat.
        // If a woken member's Mail record is corrupt or has a stale timestamp,
        // recover its promoted timestamp from `brief["wokeAt"]` or the `woke`
        // index, verifying each candidate against the actual `thread` index;
        // defer cleanly on any malformed key or unrecoverable missing entry so
        // `convstat`, `members`, `conv`, and `thread` never diverge.
        let member_keys = self.tx_keys(tx, key(&["members", account, &child]))?;
        let mut woke_by_id: Option<std::collections::HashMap<String, String>> = None;
        let mut plan: Vec<(String, String, String, String)> = Vec::with_capacity(member_keys.len());
        for k in &member_keys {
            let raw_parts = split_key(k);
            let [p0, p1, p2, sort_b, id_b, folder_b] = raw_parts.as_slice() else {
                return Ok(());
            };
            let (Ok(p0), Ok(p1), Ok(p2), Ok(sort), Ok(id), Ok(folder)) = (
                std::str::from_utf8(p0),
                std::str::from_utf8(p1),
                std::str::from_utf8(p2),
                std::str::from_utf8(sort_b),
                std::str::from_utf8(id_b),
                std::str::from_utf8(folder_b),
            ) else {
                return Ok(());
            };
            // Require strict UTF-8 and byte-for-byte round-trip equality so a
            // truncated tail or extra bytes cannot pass Phase 1 and diverge in Phase 2.
            if p0 != "members"
                || p1 != account
                || p2 != child
                || key(&["members", account, &child, sort, id, folder]).as_slice() != &**k
            {
                return Ok(());
            }
            let (sort, id, folder) = (sort.to_owned(), id.to_owned(), folder.to_owned());
            if tx.get(key(&["conv", account, &folder, &child, &sort, &id]))?.is_none() {
                return Ok(());
            }
            let has_thread = |cand: &str| -> Result<bool> {
                Ok(tx.get(key(&["thread", account, &folder, cand, &child, &id]))?.is_some())
            };
            if has_thread(&sort)? {
                plan.push((sort.clone(), id.clone(), folder.clone(), sort.clone()));
                continue;
            }
            // Ordinary thread key absent: recover promoted wake sort key
            // unlocked from Mail -> brief["wokeAt"] -> woke index, validating
            // each candidate actually points to an existing `thread` key.
            let mut promoted: Option<String> = None;
            if let Some(bytes) = tx.get(Self::record_key(account, "Mail", &id))? {
                if let Ok(msg) = self.unpack(&bytes) {
                    let cand = sort_key(list_stamp(&msg));
                    if has_thread(&cand)? {
                        promoted = Some(cand);
                    }
                }
            }
            if promoted.is_none() {
                if let Some(bytes) = tx.get(key(&["brief", account, &id]))? {
                    if let Ok(brief) = self.unpack(&bytes) {
                        if let Some(woke) = brief["wokeAt"].as_i64() {
                            let received = DateTime::parse_from_rfc3339(&val(&brief, "/date"))
                                .map(|d| d.timestamp_micros())
                                .unwrap_or(0);
                            let cand = sort_key(woke.max(received));
                            if has_thread(&cand)? {
                                promoted = Some(cand);
                            }
                        }
                    }
                }
            }
            if promoted.is_none() {
                let map = match woke_by_id.as_ref() {
                    Some(m) => m,
                    None => {
                        let mut m = std::collections::HashMap::new();
                        for wk in self.tx_keys(tx, key(&["woke", account]))? {
                            if let [w0, w1, sort_b, id_b] = split_key(&wk).as_slice() {
                                if let (Ok("woke"), Ok(acc), Ok(sort_s), Ok(id_s)) = (
                                    std::str::from_utf8(w0),
                                    std::str::from_utf8(w1),
                                    std::str::from_utf8(sort_b),
                                    std::str::from_utf8(id_b),
                                ) {
                                    if acc == account && key(&["woke", account, sort_s, id_s]).as_slice() == &*wk {
                                        m.insert(id_s.to_owned(), sort_s.to_owned());
                                    }
                                }
                            }
                        }
                        woke_by_id.insert(m)
                    }
                };
                if let Some(cand) = map.get(&id) {
                    if has_thread(cand)? {
                        promoted = Some(cand.clone());
                    }
                }
            }
            let Some(list_sort) = promoted else {
                // Unrecoverable or stale thread position for a child member:
                // defer merging this child before writing `alias`.
                return Ok(());
            };
            plan.push((sort.clone(), id.clone(), folder.clone(), list_sort));
        }
        // Phase 2: publish alias and move every planned member + convstat atomically.
        tx.put(key(&["alias", account, &child]), self.pack(&json!({"conversation":root})))?;
        let mut folders = BTreeSet::new();
        for (sort, id, folder, list_sort) in plan {
            let summary = key(&["brief", account, &id]);
            let old_thread = key(&["thread", account, &folder, &list_sort, &child, &id]);
            let new_thread = key(&["thread", account, &folder, &list_sort, &to, &id]);
            if tx.get_for_update(&old_thread, true)?.is_some() {
                tx.delete(old_thread)?;
                tx.put(new_thread, &summary)?;
            }
            for (old, new) in [
                (key(&["members", account, &child, &sort, &id, &folder]), key(&["members", account, &to, &sort, &id, &folder])),
                (key(&["conv", account, &folder, &child, &sort, &id]), key(&["conv", account, &folder, &to, &sort, &id])),
            ] {
                if tx.get_for_update(&old, true)?.is_some() {
                    tx.delete(old)?;
                    tx.put(new, &summary)?;
                }
            }
            for tab in [crate::focused::FOCUSED, crate::focused::OTHER] {
                let old = key(&["tabthread", account, &folder, tab, &list_sort, &child, &id]);
                let new = key(&["tabthread", account, &folder, tab, &list_sort, &to, &id]);
                if tx.get_for_update(&old, true)?.is_some() {
                    tx.delete(old)?;
                    tx.put(new, &summary)?;
                }
            }
            folders.insert(folder);
            #[cfg(test)]
            self.moved.fetch_add(1, Ordering::Relaxed);
        }
        for folder in folders {
            let gone = key(&["convstat", account, &folder, &child]);
            let (total, unread) = counts(tx.get_for_update(&gone, true)?);
            if total == 0 {
                continue;
            }
            tx.delete(gone)?;
            let k = key(&["convstat", account, &folder, &to]);
            let (t, u) = counts(tx.get_for_update(&k, true)?);
            let mut bytes = (t + total).to_be_bytes().to_vec();
            bytes.extend((u + unread).to_be_bytes());
            tx.put(k, bytes)?;
        }
        Ok(())
    }
    /// Whether conversation `a` has no more index entries than `b`, counting
    /// both together so the cost is that of the smaller.
    fn fewer_members(&self, tx: &Tx, account: &str, a: &str, b: &str) -> Result<bool> {
        let entries = |tag: &str| {
            let prefix = key(&["members", account, tag]);
            let mut bounds = ReadOptions::default();
            bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            tx.iterator_opt(IteratorMode::Start, bounds)
        };
        let (mut x, mut y) = (entries(a), entries(b));
        loop {
            let more_a = x.next().transpose()?.is_some();
            if !more_a {
                return Ok(true);
            }
            if y.next().transpose()?.is_none() {
                return Ok(false);
            }
        }
    }
    /// Notes a message's ID and subject, so later replies find its conversation.
    fn remember_conversation(
        &self,
        tx: &Tx,
        account: &str,
        own: Option<&str>,
        subject: &str,
        stamp: i64,
        conversation: &str,
    ) -> Result<()> {
        if let Some(own) = own {
            let k = key(&["msgid", account, &self.tag(own)]);
            if tx.get(&k)?.is_none() {
                tx.put(k, self.pack(&json!({"conversation":conversation})))?;
            }
        }
        if !subject.is_empty() {
            let k = key(&["topic", account, &self.tag(subject)]);
            let newer = match tx.get(&k)? {
                Some(v) => self.unpack(&v)?["at"].as_i64().unwrap_or(i64::MIN) <= stamp,
                None => true,
            };
            if newer {
                tx.put(k, self.pack(&json!({"conversation":conversation,"at":stamp})))?;
            }
        }
        Ok(())
    }
    /// Whether every stored message is in the conversation index. Until
    /// then mail lists show single messages.
    pub fn conversations_ready(&self) -> Result<bool> {
        Ok(self.db.get(key(&["settings", "conversation-index"]))?.is_some())
    }
    /// Adds messages stored by Bareed 0.6.1 and earlier to the conversation
    /// index, a batch at a time, once, assigning each its conversation as a
    /// new message would be. Runs on a worker at startup; a message written
    /// meanwhile is indexed by that write. A checkpoint after each batch
    /// lets a later run resume; a batch that keeps failing is indexed
    /// message by message, and a message that still fails is set aside and
    /// tried again at each start, without holding up the rest. Returns
    /// whether it indexed anything.
    pub fn index_conversations(&self) -> Result<bool> {
        self.index_conversations_in(INDEX_BATCH, usize::MAX)
    }
    /// `index_conversations` in batches of `size`, stopping after `batches`.
    pub fn index_conversations_in(&self, size: usize, batches: usize) -> Result<bool> {
        self.index_mail_in("conversation-index", size, batches, &crate::updating)
    }
    /// Returns true once the v2 search index migration has finished with no
    /// deferred `reindex` messages remaining.
    pub fn search_v2_ready(&self) -> bool {
        self.search_v2_ready.load(Ordering::Acquire)
    }
    /// Returns true once the one-time hashed message-body search index
    /// (`searchb`) has finished covering every existing message.
    pub fn search_body_ready(&self) -> bool {
        self.search_body_ready.load(Ordering::Acquire)
    }
    /// One-time resumable background backfill of hashed body trigrams (`searchb`)
    /// for existing profiles. Writes only `searchb` keys in small batches so the
    /// UI and sync remain responsive, checkpoints after every batch, and resumes
    /// cleanly across restarts.
    pub fn index_bodies(&self, cancelled: &dyn Fn() -> bool) -> Result<bool> {
        self.index_bodies_in(64, cancelled)
    }
    pub fn index_bodies_in(&self, size: usize, cancelled: &dyn Fn() -> bool) -> Result<bool> {
        self.index_bodies_batches(size, usize::MAX, cancelled)
    }
    pub fn index_bodies_batches(
        &self,
        size: usize,
        batches: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool> {
        let mut indexed = self.index_bodies_set_aside(cancelled)?;
        let done = key(&["settings", "search-body-index-v2"]);
        if self.db.get(&done)?.is_some() {
            let mut audited = false;
            if !self.body_audit_done.load(Ordering::Acquire) {
                audited = self.audit_body_index(cancelled)?;
                if !cancelled() {
                    self.body_audit_done.store(true, Ordering::Release);
                }
            }
            if self.rows(key(&["body-reindex"])).next().is_none() {
                self.search_body_ready.store(true, Ordering::Release);
            }
            if indexed || audited {
                self.revision.fetch_add(1, Ordering::Release);
            }
            return Ok(indexed || audited);
        }
        // Clean up any pre-Bloom v1 `searchb` postings once before v2 backfill starts.
        let legacy_done = key(&["settings", "search-body-index"]);
        let legacy_cp = key(&["settings", "search-body-index-at"]);
        if self.db.get(&legacy_done)?.is_some() || self.db.get(&legacy_cp)?.is_some() {
            for row in self.rows(key(&["searchb"])) {
                let (k, _) = row?;
                if split_key(&k).len() != 5 {
                    self.db.delete(k)?;
                }
            }
            self.db.delete(&legacy_done)?;
            self.db.delete(&legacy_cp)?;
        }
        let checkpoint = key(&["settings", "search-body-index-v2-at"]);
        let resume = self.db.get(&checkpoint)?;
        let prefix = key(&["brief"]);
        let mut bounds = ReadOptions::default();
        bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let mode = match &resume {
            Some(at) => IteratorMode::From(at, Direction::Forward),
            None => IteratorMode::Start,
        };
        let (mut batch, mut left) = (Vec::<(String, String)>::new(), batches);
        let mut last: Option<Box<[u8]>> = None;
        let mut rows = self.db.iterator_opt(mode, bounds);
        loop {
            let row = rows.next().transpose()?;
            let end = row.is_none();
            if let Some((k, _)) = row {
                if resume.as_deref() == Some(&*k) {
                    continue;
                }
                let parts = split_key(&k);
                if parts.len() == 3 {
                    batch.push((
                        String::from_utf8_lossy(parts[1]).into_owned(),
                        String::from_utf8_lossy(parts[2]).into_owned(),
                    ));
                }
                last = Some(k);
            }
            if batch.len() == size || (end && !batch.is_empty()) {
                if left == 0 || cancelled() {
                    break;
                }
                self.index_bodies_resilient(&batch)?;
                indexed = true;
                batch.clear();
                left -= 1;
                if let Some(at) = &last {
                    self.db.put(&checkpoint, at)?;
                }
            }
            if end {
                if self.index_bodies_set_aside(cancelled)? {
                    indexed = true;
                }
                if self.rows(key(&["body-reindex"])).next().is_some() {
                    break;
                }
                self.db.put(&done, b"1")?;
                self.db.delete(&checkpoint)?;
                self.search_body_ready.store(true, Ordering::Release);
                break;
            }
        }
        if indexed {
            self.revision.fetch_add(1, Ordering::Release);
        }
        Ok(indexed)
    }
    fn index_bodies_resilient(&self, batch: &[(String, String)]) -> Result<()> {
        if self.retrying(|| self.index_bodies_batch(batch)).is_ok() {
            return Ok(());
        }
        for item in batch {
            if self.retrying(|| self.index_bodies_batch(std::slice::from_ref(item))).is_err() {
                let lock = crate::jobs::account_lock(&self.root, &item.0);
                let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
                if self.db.get(Self::record_key(&item.0, "Mail", &item.1))?.is_some() {
                    let rk = key(&["body-reindex", &item.0, &item.1]);
                    if self.is_unreadable_mail(&item.0, &item.1)? {
                        let prev = self.db.get(&rk)?.and_then(|v| v.first().copied()).unwrap_or(0);
                        let next = prev.saturating_add(1);
                        if next >= MAX_REINDEX_ATTEMPTS {
                            self.db.delete(&rk)?;
                        } else {
                            self.db.put(&rk, [next])?;
                        }
                    } else {
                        self.db.put(&rk, b"")?;
                    }
                }
            }
        }
        Ok(())
    }
    fn index_bodies_set_aside(&self, cancelled: &dyn Fn() -> bool) -> Result<bool> {
        let keys: Vec<(Box<[u8]>, Box<[u8]>)> = self
            .rows(key(&["body-reindex"]))
            .collect::<std::result::Result<_, _>>()?;
        let mut indexed = false;
        for (k, val_bytes) in keys {
            if cancelled() {
                break;
            }
            let parts = split_key(&k);
            if parts.len() != 3 {
                continue;
            }
            let account = String::from_utf8_lossy(parts[1]).into_owned();
            let id = String::from_utf8_lossy(parts[2]).into_owned();
            if self.retrying(|| self.index_bodies_batch(&[(account.clone(), id.clone())])).is_ok() {
                self.db.delete(&k)?;
                indexed = true;
            } else {
                let lock = crate::jobs::account_lock(&self.root, &account);
                let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
                if self.db.get(Self::record_key(&account, "Mail", &id))?.is_none() {
                    self.db.delete(&k)?;
                } else if self.is_unreadable_mail(&account, &id)? {
                    let prev = val_bytes.first().copied().unwrap_or(0);
                    let next = prev.saturating_add(1);
                    if next >= MAX_REINDEX_ATTEMPTS {
                        self.db.delete(&k)?;
                    } else {
                        self.db.put(&k, [next])?;
                    }
                }
            }
        }
        Ok(indexed)
    }
    /// Writes only `searchb` postings for a batch of existing messages. Never
    /// rewrites unrelated index namespaces or counters, keeping contention low.
    fn index_bodies_batch(&self, batch: &[(String, String)]) -> Result<()> {
        let mut acct_names: Vec<&str> = batch.iter().map(|(a, _)| a.as_str()).collect();
        acct_names.sort();
        acct_names.dedup();
        let locks: Vec<_> = acct_names
            .iter()
            .map(|a| crate::jobs::account_lock(&self.root, a))
            .collect();
        let _guards: Vec<_> = locks
            .iter()
            .map(|l| l.read().unwrap_or_else(|e| e.into_inner()))
            .collect();
        let keyed = Self::ordered_index_batch(batch);
        let tx = self.tx();
        let mut locked = Vec::with_capacity(keyed.len());
        for (rk, account, id) in &keyed {
            let Some(data) = tx.get_for_update(rk, true)? else {
                continue;
            };
            locked.push((*account, *id, self.unpack(&data)?));
        }
        let base = crate::body_index::base_hmac(&self.search_key);
        for (account, id, msg) in &locked {
            let summary_key = key(&["brief", account, id]);
            let Some(mut brief_raw) = tx.get(&summary_key)? else {
                continue;
            };
            // Backfill newly introduced brief fields (`size`, `importance`, `cc`, `attach`, `to`)
            // on existing profiles in the same pass so sorting and `cc:` work without full reads.
            if let Ok(mut brief) = self.unpack(&brief_raw) {
                let needs_brief = brief.get("size").is_none()
                    || brief.get("importance").is_none()
                    || brief.get("cc").is_none()
                    || brief.get("attach").is_none()
                    || brief.get("to").is_none();
                if needs_brief {
                    if brief.get("size").is_none() {
                        brief["size"] = json!(crate::body_index::estimate_size(msg));
                        brief["sized"] = json!(crate::body_index::knows_size(msg));
                    }
                    if brief.get("importance").is_none() {
                        let imp = val(msg, "/importance");
                        brief["importance"] = json!(if imp.eq_ignore_ascii_case("normal") {
                            ""
                        } else {
                            imp.as_str()
                        });
                    }
                    if brief.get("cc").is_none() {
                        brief["cc"] = json!(cc_recipients(msg));
                    }
                    if brief.get("attach").is_none() {
                        brief["attach"] = json!(msg["hasAttachments"] == true);
                    }
                    if brief.get("to").is_none() {
                        brief["to"] = json!(recipients(msg));
                    }
                    brief_raw = self.pack(&brief);
                    tx.put(&summary_key, &brief_raw)?;
                }
            }
            let brief_tag = crate::body_index::brief_fingerprint(&brief_raw);
            if self.has_body_search_entry(&tx, account, id, msg, brief_tag)? {
                continue;
            }
            let body_keys = self.body_search_keys(account, id, msg);
            if !body_keys.is_empty() {
                let files = self.indexed_file_text(&tx, account, id, msg)?;
                let bloom = crate::body_index::build_mail_bloom(&base, account, id, msg, files.as_deref(), brief_tag);
                for k in body_keys {
                    tx.put(k, &bloom)?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
    /// Low-priority, cancellable post-startup audit of `searchb`.
    /// Runs once per session on the background indexer thread (never in `Store::open`).
    /// Walks only raw keys and ciphertext fingerprints (zero decryption) to detect:
    /// - messages written by an older Bareed without `searchb`,
    /// - messages overwritten in place under the same `(folder, sort, id)` (`brief_tag` mismatch),
    /// - v1 Bloom records lacking `brief_tag`, and
    /// - orphaned `searchb` entries left behind after deletes/moves by an older Bareed.
    pub fn audit_body_index(&self, cancelled: &dyn Fn() -> bool) -> Result<bool> {
        let snap = self.db.snapshot();
        let brief_prefix = key(&["brief"]);
        let mut brief_tags: std::collections::HashMap<Box<[u8]>, [u8; crate::body_index::BRIEF_TAG_LEN]> =
            std::collections::HashMap::new();
        {
            let mut opts = ReadOptions::default();
            opts.set_iterate_range(rocksdb::PrefixRange(brief_prefix.as_slice()));
            for (n, row) in snap.iterator_opt(IteratorMode::Start, opts).enumerate() {
                if n & 0xFF == 0 && cancelled() {
                    return Ok(false);
                }
                let (k, v) = row?;
                if k.len() > brief_prefix.len() {
                    brief_tags.insert(
                        k[brief_prefix.len()..].into(),
                        crate::body_index::brief_fingerprint(&v),
                    );
                }
            }
        }
        // An earlier version knows nothing of the text of files: it indexes a
        // message without it, and leaves it behind when it deletes one.
        self.drop_lost_file_text(&|end| brief_tags.contains_key(end))?;
        let mut with_files: std::collections::HashSet<Box<[u8]>> = std::collections::HashSet::new();
        {
            let prefix = key(&["filemark"]);
            let mut opts = ReadOptions::default();
            opts.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            for row in snap.iterator_opt(IteratorMode::Start, opts) {
                let (k, v) = row?;
                if v.first() == Some(&1) {
                    with_files.insert(k[prefix.len()..].into());
                }
            }
        }
        let list_prefix = key(&["list"]);
        let searchb_prefix = key(&["searchb"]);
        let watch = Self::earlier_version_watch();
        let mut list_opts = ReadOptions::default();
        list_opts.set_iterate_range(rocksdb::PrefixRange(list_prefix.as_slice()));
        let mut sb_opts = ReadOptions::default();
        sb_opts.set_iterate_range(rocksdb::PrefixRange(searchb_prefix.as_slice()));
        let mut list_it = snap.iterator_opt(IteratorMode::Start, list_opts);
        let mut sb_it = snap.iterator_opt(IteratorMode::Start, sb_opts);

        let next_list = |it: &mut rocksdb::DBIteratorWithThreadMode<'_, rocksdb::TransactionDB>|
            -> Result<Option<Box<[u8]>>> {
            while let Some(res) = it.next() {
                let (k, _) = res?;
                let parts = split_key(&k);
                if parts.len() == 5 && parts[2] != b"@star" {
                    return Ok(Some(k));
                }
            }
            Ok(None)
        };
        let next_sb = |it: &mut rocksdb::DBIteratorWithThreadMode<'_, rocksdb::TransactionDB>|
            -> Result<Option<(Box<[u8]>, Box<[u8]>)>> {
            while let Some(res) = it.next() {
                let (k, v) = res?;
                if k.len() > searchb_prefix.len() && k[..] != watch[..] {
                    return Ok(Some((k, v)));
                }
            }
            Ok(None)
        };

        let mut cur_l = next_list(&mut list_it)?;
        let mut cur_s = next_sb(&mut sb_it)?;
        let mut dirty: std::collections::BTreeSet<(String, String)> = std::collections::BTreeSet::new();
        let mut orphans: Vec<Box<[u8]>> = Vec::new();
        let mut lookup_buf: Vec<u8> = Vec::with_capacity(128);
        let mut steps = 0usize;

        while cur_l.is_some() || cur_s.is_some() {
            steps += 1;
            if steps & 0xFF == 0 && cancelled() {
                return Ok(false);
            }
            match (&cur_l, &cur_s) {
                (Some(lk), Some((sk, sv))) => match lk[list_prefix.len()..].cmp(&sk[searchb_prefix.len()..]) {
                    std::cmp::Ordering::Less => {
                        let parts = split_key(lk);
                        if parts.len() == 5 {
                            dirty.insert((
                                String::from_utf8_lossy(parts[1]).into_owned(),
                                String::from_utf8_lossy(parts[4]).into_owned(),
                            ));
                        }
                        cur_l = next_list(&mut list_it)?;
                    }
                    std::cmp::Ordering::Greater => {
                        orphans.push(sk.clone());
                        cur_s = next_sb(&mut sb_it)?;
                    }
                    std::cmp::Ordering::Equal => {
                        let parts = split_key(lk);
                        if parts.len() == 5 {
                            lookup_buf.clear();
                            lookup_buf.extend_from_slice(&(parts[1].len() as u32).to_be_bytes());
                            lookup_buf.extend_from_slice(parts[1]);
                            lookup_buf.extend_from_slice(&(parts[4].len() as u32).to_be_bytes());
                            lookup_buf.extend_from_slice(parts[4]);
                            let expected = brief_tags.get(lookup_buf.as_slice()).copied();
                            let actual = crate::body_index::bloom_brief_tag(sv);
                            let files = with_files.contains(lookup_buf.as_slice()) && !crate::body_index::covers_files(sv);
                            if expected.is_none() || actual != expected || files {
                                dirty.insert((
                                    String::from_utf8_lossy(parts[1]).into_owned(),
                                    String::from_utf8_lossy(parts[4]).into_owned(),
                                ));
                            }
                        }
                        cur_l = next_list(&mut list_it)?;
                        cur_s = next_sb(&mut sb_it)?;
                    }
                },
                (Some(lk), None) => {
                    let parts = split_key(lk);
                    if parts.len() == 5 {
                        dirty.insert((
                            String::from_utf8_lossy(parts[1]).into_owned(),
                            String::from_utf8_lossy(parts[4]).into_owned(),
                        ));
                    }
                    cur_l = next_list(&mut list_it)?;
                }
                (None, Some((sk, _))) => {
                    orphans.push(sk.clone());
                    cur_s = next_sb(&mut sb_it)?;
                }
                (None, None) => break,
            }
        }
        drop(list_it);
        drop(sb_it);
        drop(snap);
        self.notice_earlier_version()?;

        let mut changed = false;
        if !orphans.is_empty() {
            #[cfg(test)]
            if let Some(hook) = self.audit_orphan_hook.lock().unwrap().take() {
                hook();
            }
            for chunk in orphans.chunks(256) {
                if cancelled() {
                    return Ok(changed);
                }
                let mut parsed: Vec<(Option<Vec<u8>>, Vec<u8>, &[u8])> = chunk
                    .iter()
                    .map(|ok| {
                        let parts = split_key(ok);
                        let mail_key = (parts.len() == 5).then(|| {
                            Self::record_key(
                                &String::from_utf8_lossy(parts[1]),
                                "Mail",
                                &String::from_utf8_lossy(parts[4]),
                            )
                        });
                        let mut list_key = Vec::with_capacity(
                            list_prefix.len() + ok.len().saturating_sub(searchb_prefix.len()),
                        );
                        list_key.extend_from_slice(&list_prefix);
                        if ok.len() > searchb_prefix.len() {
                            list_key.extend_from_slice(&ok[searchb_prefix.len()..]);
                        }
                        (mail_key, list_key, ok.as_ref())
                    })
                    .collect();
                parsed.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.2.cmp(b.2)));
                let deleted_any = self.retrying(|| {
                    let tx = self.tx();
                    let mut removed = false;
                    let mut locked_mail: Option<&[u8]> = None;
                    for (mail_key, list_key, ok) in &parsed {
                        if let Some(mk) = mail_key.as_deref() {
                            if locked_mail != Some(mk) {
                                let _ = tx.get_for_update(mk, true)?;
                                locked_mail = Some(mk);
                            }
                        }
                        if tx.get_for_update(*ok, true)?.is_none() {
                            continue;
                        }
                        if tx.get(list_key)?.is_some() {
                            continue;
                        }
                        tx.delete(*ok)?;
                        removed = true;
                    }
                    self.commit(tx)?;
                    Ok(removed)
                })?;
                if deleted_any {
                    changed = true;
                }
            }
        }
        if !dirty.is_empty() {
            let items: Vec<(String, String)> = dirty.into_iter().collect();
            for chunk in items.chunks(256) {
                if cancelled() {
                    return Ok(changed);
                }
                let tx = self.tx();
                for (account, id) in chunk {
                    tx.put(key(&["body-reindex", account, id]), b"1")?;
                }
                tx.commit()?;
            }
            if self.index_bodies_set_aside(cancelled)? {
                changed = true;
            }
        }
        Ok(changed)
    }
    /// Versions 0.6.2 and 0.6.3 already assigned conversations but wrote no search postings.
    /// Keep a separate checkpoint, sharing the locked re-list and retry path.
    pub fn index_search(&self, cancelled: &dyn Fn() -> bool) -> Result<bool> {
        self.index_search_in(INDEX_BATCH, cancelled)
    }
    pub fn index_search_in(&self, size: usize, cancelled: &dyn Fn() -> bool) -> Result<bool> {
        self.index_mail_in("search-index-v2", size, usize::MAX, cancelled)
    }
    #[cfg(test)]
    pub fn index_search_batches(&self, size: usize, batches: usize, cancelled: &dyn Fn() -> bool) -> Result<bool> {
        self.index_mail_in("search-index-v2", size, batches, cancelled)
    }
    fn index_mail_in(&self, marker: &str, size: usize, batches: usize, cancelled: &dyn Fn() -> bool) -> Result<bool> {
        let mut indexed = self.index_set_aside(cancelled)?;
        let done = key(&["settings", marker]);
        if self.db.get(&done)?.is_some() {
            if marker == "search-index-v2" && self.rows(key(&["reindex"])).next().is_none() {
                self.search_v2_ready.store(true, Ordering::Release);
            }
            if indexed {
                self.revision.fetch_add(1, Ordering::Release);
            }
            return Ok(indexed);
        }
        let checkpoint = key(&["settings", &format!("{marker}-at")]);
        let resume = self.db.get(&checkpoint)?;
        let prefix = key(&["brief"]);
        let mut bounds = ReadOptions::default();
        bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let mode = match &resume {
            Some(at) => IteratorMode::From(at, Direction::Forward),
            None => IteratorMode::Start,
        };
        let (mut batch, mut left) = (Vec::<(String, String)>::new(), batches);
        let mut last: Option<Box<[u8]>> = None;
        let mut rows = self.db.iterator_opt(mode, bounds);
        loop {
            let row = rows.next().transpose()?;
            let end = row.is_none();
            if let Some((k, _)) = row {
                if resume.as_deref() == Some(&*k) {
                    continue;
                }
                let parts = split_key(&k);
                if parts.len() == 3 {
                    batch.push((
                        String::from_utf8_lossy(parts[1]).into_owned(),
                        String::from_utf8_lossy(parts[2]).into_owned(),
                    ));
                }
                last = Some(k);
            }
            if batch.len() == size || (end && !batch.is_empty()) {
                if left == 0 || cancelled() {
                    break;
                }
                self.index_resilient(&batch)?;
                indexed = true;
                batch.clear();
                left -= 1;
                if let Some(at) = &last {
                    self.db.put(&checkpoint, at)?;
                }
            }
            if end {
                if marker == "search-index-v2" {
                    // Retry any messages deferred earlier in this run before
                    // deciding whether v2 migration is truly complete.
                    if self.index_set_aside(cancelled)? {
                        indexed = true;
                    }
                    if self.rows(key(&["reindex"])).next().is_some() {
                        // Deferred messages remain unindexed in v2: keep v1
                        // postings intact and do NOT mark v2 complete yet.
                        break;
                    }
                    let mut v1_cleared = true;
                    let v1_base = key(&["search"]);
                    let v1_end = prefix_end(&v1_base);
                    let mut sweep_from = v1_base;
                    loop {
                        let mut sweep_opts = ReadOptions::default();
                        sweep_opts.set_iterate_lower_bound(sweep_from.clone());
                        if let Some(ref end) = v1_end {
                            sweep_opts.set_iterate_upper_bound(end.clone());
                        }
                        let mut v1_keys: Vec<Box<[u8]>> = self
                            .db
                            .iterator_opt(IteratorMode::From(&sweep_from, Direction::Forward), sweep_opts)
                            .take(size.max(1))
                            .map(|r| r.map(|(k, _)| k))
                            .collect::<std::result::Result<_, _>>()?;
                        if v1_keys.is_empty() {
                            break;
                        }
                        if left == 0 || cancelled() {
                            v1_cleared = false;
                            break;
                        }
                        let mut next_cursor = v1_keys.last().unwrap().to_vec();
                        next_cursor.push(0);
                        v1_keys.sort();
                        self.retrying(|| {
                            let tx = self.tx();
                            for k in &v1_keys {
                                tx.delete(k)?;
                            }
                            tx.commit()?;
                            Ok(())
                        })?;
                        sweep_from = next_cursor;
                        indexed = true;
                        left -= 1;
                    }
                    if !v1_cleared {
                        break;
                    }
                }
                self.db.put(&done, b"1")?;
                self.db.delete(&checkpoint)?;
                if marker == "search-index-v2" {
                    self.search_v2_ready.store(true, Ordering::Release);
                }
                break;
            }
        }
        self.revision.fetch_add(1, Ordering::Release);
        Ok(indexed)
    }
    /// Confirms whether a stored Mail record is permanently unreadable (invalid
    /// ciphertext or corrupt JSON) vs merely failed due to lock contention or
    /// another transient error.
    fn is_unreadable_mail(&self, account: &str, id: &str) -> Result<bool> {
        let Some(raw) = self.db.get(Self::record_key(account, "Mail", id))? else {
            return Ok(false);
        };
        Ok(self.unpack(&raw).is_err())
    }
    /// Indexes a batch, retrying lock conflicts; if it still fails, each
    /// message on its own, setting aside those that fail (only while the
    /// record still exists under the account's lifecycle read lock). Only
    /// confirmed unreadable records count toward quarantine; transient/lock
    /// failures stay in `reindex` without exhausting the retry cap.
    fn index_resilient(&self, batch: &[(String, String)]) -> Result<()> {
        if self.retrying(|| self.index_batch(batch)).is_ok() {
            return Ok(());
        }
        for item in batch {
            if self.retrying(|| self.index_batch(std::slice::from_ref(item))).is_err() {
                let lock = crate::jobs::account_lock(&self.root, &item.0);
                let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
                if self.db.get(Self::record_key(&item.0, "Mail", &item.1))?.is_some() {
                    let rk = key(&["reindex", &item.0, &item.1]);
                    if self.is_unreadable_mail(&item.0, &item.1)? {
                        let prev = self.db.get(&rk)?.and_then(|v| v.first().copied()).unwrap_or(0);
                        let next = prev.saturating_add(1);
                        if next >= MAX_REINDEX_ATTEMPTS {
                            self.db.delete(&rk)?;
                            self.db.put(key(&["unindexable", &item.0, &item.1]), b"1")?;
                        } else {
                            self.db.put(&rk, [next])?;
                        }
                    } else {
                        self.db.put(&rk, b"")?;
                    }
                }
            }
        }
        Ok(())
    }
    /// Tries the messages an earlier run set aside again. Only records
    /// confirmed unreadable (decrypt/unpack failure) count toward
    /// `MAX_REINDEX_ATTEMPTS` and quarantine under `unindexable`; readable
    /// records that fail due to sustained lock contention (or another
    /// deterministic non-unpack failure) remain in `reindex`, so v2 will not
    /// mark complete, while legacy v1 postings and the deferred scan keep
    /// search results accurate.
    fn index_set_aside(&self, cancelled: &dyn Fn() -> bool) -> Result<bool> {
        let keys: Vec<(Box<[u8]>, Box<[u8]>)> = self
            .rows(key(&["reindex"]))
            .collect::<std::result::Result<_, _>>()?;
        let mut indexed = false;
        for (k, val_bytes) in keys {
            if cancelled() {
                break;
            }
            let parts = split_key(&k);
            if parts.len() != 3 {
                continue;
            }
            let item = (String::from_utf8_lossy(parts[1]).into_owned(), String::from_utf8_lossy(parts[2]).into_owned());
            if self.retrying(|| self.index_batch(std::slice::from_ref(&item))).is_ok() {
                self.db.delete(&k)?;
                indexed = true;
            } else if self.db.get(Self::record_key(&item.0, "Mail", &item.1))?.is_none() {
                self.db.delete(&k)?;
            } else if self.is_unreadable_mail(&item.0, &item.1)? {
                let prev = val_bytes.first().copied().unwrap_or(0);
                let next = prev.saturating_add(1);
                if next >= MAX_REINDEX_ATTEMPTS {
                    self.db.delete(&k)?;
                    self.db.put(key(&["unindexable", &item.0, &item.1]), b"1")?;
                } else {
                    self.db.put(&k, [next])?;
                }
            }
        }
        Ok(indexed)
    }
    /// Sorts items by their encoded length-prefixed `Mail` `record_key` so
    /// every multi-record writer locks Mail records in one global order.
    fn sort_by_mail_key<T>(account: &str, items: &mut [T], id: impl Fn(&T) -> &str) {
        items.sort_by_cached_key(|item| Self::record_key(account, "Mail", id(item)));
    }
    /// Sorts and deduplicates single-account Mail IDs in encoded length-prefixed
    /// `record_key` order so every multi-record transaction locks Mail records
    /// identically (preventing AB-BA deadlocks on different-length IDs like `"aa"` vs `"z"`).
    fn sort_mail_ids_by_key(account: &str, ids: &mut Vec<String>) {
        Self::sort_by_mail_key(account, ids, |id| id.as_str());
        ids.dedup();
    }
    /// Orders indexing batch entries by their encoded (length-prefixed)
    /// `record_key`, matching folder jobs and other bulk writers so different-
    /// length IDs (e.g. `"aa"` vs `"z"`) are always locked in the exact same order.
    fn ordered_index_batch<'a>(batch: &'a [(String, String)]) -> Vec<(Vec<u8>, &'a str, &'a str)> {
        let mut keyed: Vec<(Vec<u8>, &str, &str)> = batch
            .iter()
            .map(|(a, id)| (Self::record_key(a, "Mail", id), a.as_str(), id.as_str()))
            .collect();
        keyed.sort_by(|x, y| x.0.cmp(&y.0));
        keyed.dedup_by(|x, y| x.0 == y.0);
        keyed
    }
    #[cfg(test)]
    pub fn ordered_index_ids_for_test(batch: &[(String, String)]) -> Vec<String> {
        Self::ordered_index_batch(batch)
            .into_iter()
            .map(|(_, _, id)| id.to_owned())
            .collect()
    }
    #[cfg(test)]
    pub fn sort_mail_ids_for_test(account: &str, ids: &[&str]) -> Vec<String> {
        let mut out: Vec<String> = ids.iter().map(|s| (*s).to_owned()).collect();
        Self::sort_mail_ids_by_key(account, &mut out);
        out
    }
    /// Indexes messages in one transaction, holding per-account lifecycle read
    /// locks in canonical sorted order so account removal cannot race this batch
    /// and leave orphan alias/reindex keys, and locking their records in encoded
    /// `record_key` order up front before acquiring shared counter locks, as
    /// every bulk change does.
    fn index_batch(&self, batch: &[(String, String)]) -> Result<()> {
        #[cfg(test)]
        if let Some(target) = self.fail_index_id.lock().unwrap().as_deref() {
            if batch.iter().any(|(_, id)| id == target) {
                return Err("simulated lock conflict".into());
            }
        }
        let mut acct_names: Vec<&str> = batch.iter().map(|(a, _)| a.as_str()).collect();
        acct_names.sort();
        acct_names.dedup();
        let locks: Vec<_> = acct_names
            .iter()
            .map(|a| crate::jobs::account_lock(&self.root, a))
            .collect();
        let _guards: Vec<_> = locks
            .iter()
            .map(|l| l.read().unwrap_or_else(|e| e.into_inner()))
            .collect();
        let keyed = Self::ordered_index_batch(batch);
        let tx = self.tx();
        let mut locked = Vec::with_capacity(keyed.len());
        for (rk, account, id) in &keyed {
            let Some(data) = tx.get_for_update(rk, true)? else {
                continue;
            };
            locked.push((*account, *id, self.unpack(&data)?));
        }
        let mut ctx = WriteBatchCtx::default();
        for (account, id, old) in &locked {
            // All postings for a message are written atomically. Probe just
            // one trigram to avoid rewriting mail indexed by a concurrent sync
            // or a previous run. A shorter string has no postings to repair.
            if !val(old, "/conversation").is_empty() && self.has_search_entry(&tx, account, id, old)? {
                continue;
            }
            self.write_mail_with(&tx, account, id, Some(old), old, &mut ctx)?;
        }
        self.flush_batch_ctx(&tx, &mut ctx)?;
        tx.commit()?;
        Ok(())
    }
    /// Whether every stored message is in the Focused/Other tab index.
    #[cfg(test)]
    pub fn focused_index_ready(&self) -> Result<bool> {
        Ok(self.db.get(key(&["settings", "focused-index"]))?.is_some())
    }
    /// Indexes messages stored by Bareed 0.6.3 and earlier into `tablist`,
    /// `tabthread` and `tabstat`, in batches on a startup worker.
    ///
    /// Targeted and resumable: writes only the new tab index keys/counters
    /// (never rewriting unrelated indexes or unchanged encrypted message
    /// records), classifies legacy IMAP/Proton messages using stored headers
    /// or sender heuristics + Sent correspondence + user overrides,
    /// checkpoints after each batch, persists failed IDs in `focused-reindex`
    /// for retry, and only marks complete once every message is covered.
    pub fn index_focused(&self) -> Result<bool> {
        self.index_focused_in(INDEX_BATCH, usize::MAX)
    }
    /// `index_focused` in batches of `size`, stopping after `batches`.
    pub fn index_focused_in(&self, size: usize, batches: usize) -> Result<bool> {
        let done = key(&["settings", "focused-index"]);
        self.complete_focused_tag_migration_in(size, usize::MAX)?;
        if self.db.get(key(&["settings", "focused-correspondents-done"]))?.is_none() {
            self.seed_legacy_correspondents_in(size, usize::MAX, false)?;
            self.finish_correspondent_seed(None)?;
        } else if self.db.get(key(&["settings", "outlook-correspondents-done"]))?.is_none() {
            self.seed_legacy_correspondents_in(size, usize::MAX, true)?;
            self.db.put(key(&["settings", "outlook-correspondents-done"]), b"1")?;
        }
        // Sync may have deferred messages even on an already indexed profile.
        let (mut indexed, mut first_error) = self.index_focused_set_aside()?;
        if self.db.get(&done)?.is_some() {
            if indexed {
                self.revision.fetch_add(1, Ordering::Release);
            }
            if let Some(err) = first_error {
                return Err(crate::i18n::tr1("Focused Inbox indexing incomplete: {}", &err).into());
            }
            return Ok(indexed);
        }
        let scanned = key(&["settings", "focused-index-scanned"]);
        let checkpoint = key(&["settings", "focused-index-at"]);
        let mut reached_end = self.db.get(&scanned)?.is_some();
        if !reached_end {
            let resume = self.db.get(&checkpoint)?;
            let prefix = key(&["brief"]);
            let mut bounds = ReadOptions::default();
            bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            let mode = match &resume {
                Some(at) => IteratorMode::From(at, Direction::Forward),
                None => IteratorMode::Start,
            };
            let (mut batch, mut left) = (Vec::<(String, String)>::new(), batches);
            let mut last: Option<Box<[u8]>> = None;
            let mut rows = self.db.iterator_opt(mode, bounds);
            loop {
                if crate::updating() { return Err(crate::i18n::tr("Closing Bareed to finish the update...").into()); }
                let row = rows.next().transpose()?;
                let end = row.is_none();
                if let Some((k, _)) = row {
                    if resume.as_deref() == Some(&*k) {
                        continue;
                    }
                    let parts = split_key(&k);
                    if parts.len() == 3 {
                        batch.push((
                            String::from_utf8_lossy(parts[1]).into_owned(),
                            String::from_utf8_lossy(parts[2]).into_owned(),
                        ));
                    }
                    last = Some(k);
                }
                if batch.len() == size || (end && !batch.is_empty()) {
                    if left == 0 {
                        break;
                    }
                    if let Some(err) = self.index_focused_resilient(&batch)? {
                        first_error.get_or_insert(err);
                    }
                    indexed = true;
                    batch.clear();
                    left -= 1;
                    if let Some(at) = &last {
                        self.db.put(&checkpoint, at)?;
                    }
                }
                if end {
                    self.db.put(&scanned, b"1")?;
                    self.db.delete(&checkpoint)?;
                    reached_end = true;
                    break;
                }
            }
        }
        if indexed {
            self.revision.fetch_add(1, Ordering::Release);
        }
        if reached_end {
            let remaining = self.rows(key(&["focused-reindex"])).count();
            if remaining == 0 {
                self.db.put(&done, b"1")?;
                self.db.delete(&scanned)?;
                self.revision.fetch_add(1, Ordering::Release);
                return Ok(indexed);
            }
            let detail = first_error.unwrap_or_else(|| crate::i18n::tr("one or more messages could not be indexed").into());
            return Err(crate::i18n::tr2("Focused Inbox indexing incomplete ({} failed): {}", &remaining, &detail).into());
        }
        if let Some(err) = first_error {
            return Err(crate::i18n::tr1("Focused Inbox indexing encountered an error: {}", &err).into());
        }
        Ok(indexed)
    }
    /// Seeds `correspondent` keys from legacy Sent messages of IMAP, Proton,
    /// and Outlook accounts so Focused Inbox classification and picture sender
    /// trust recognize prior correspondence without rewriting message records.
    /// Returns `true` when all chunks finished, or `false` if stopped after
    /// `max_chunks`.
    fn seed_legacy_correspondents_in(
        &self,
        size: usize,
        max_chunks: usize,
        outlook_only: bool,
    ) -> Result<bool> {
        let mut targets = vec![];
        for row in self.rows(key(&["account"])) {
            let config = self.unpack(&row?.1)?;
            let provider = val(&config, "/provider");
            let eligible = if outlook_only {
                provider == "outlook"
            } else {
                matches!(provider.as_str(), "imap" | "proton" | "proton-native" | "outlook")
            };
            if !eligible {
                continue;
            }
            let account = val(&config, "/id");
            if account.is_empty() {
                continue;
            }
            let mut folders = std::collections::BTreeMap::new();
            for name in ["Sent", "Sent Items", "Sent Mail"] {
                folders.insert(name.to_owned(), false);
            }
            for name in ["Trash", "Deleted Items", "Deleted Messages", "Deleted"] {
                folders.insert(name.to_owned(), true);
            }
            for f in config["folders"].as_array().into_iter().flatten() {
                let role = val(f, "/role");
                let fid = val(f, "/id");
                if !fid.is_empty() && matches!(role.as_str(), "sent" | "trash" | "deleteditems") {
                    folders.insert(fid, role != "sent");
                }
            }
            targets.push((account, val(&config, "/email").trim().to_lowercase(), folders));
        }
        let mut chunks_done = 0usize;
        let mut failed = 0usize;
        for (account, own, folders) in targets {
            let lock = crate::jobs::account_lock(&self.root, &account);
            for (folder, deleted) in folders {
                let mut ids = vec![];
                for hit in self.rows(key(&["list", &account, &folder])) {
                    let (k, _) = hit?;
                    if let Some(id_bytes) = split_key(&k).get(4) {
                        ids.push((String::from_utf8_lossy(id_bytes).into_owned(), k));
                    }
                }
                for chunk in ids.chunks(size.max(1)) {
                    if crate::updating() { return Err(crate::i18n::tr("Closing Bareed to finish the update...").into()); }
                    if chunks_done >= max_chunks {
                        return Ok(false);
                    }
                    let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
                    // Stop if the account was removed before this chunk ran.
                    if self.db.get(key(&["account", &account]))?.is_none() {
                        break;
                    }
                    let mut addrs = vec![];
                    for (id, list_key) in chunk {
                        let Some(bytes) = self.db.get(Self::record_key(&account, "Mail", id))? else {
                            // A concurrent removal also deletes its list entry.
                            if self.db.get(list_key)?.is_some() {
                                failed += 1;
                            }
                            continue;
                        };
                        let Ok(msg) = self.unpack(&bytes) else {
                            failed += 1;
                            continue;
                        };
                        if deleted && (own.is_empty() || crate::focused::sender_address(&msg) != own) {
                            continue;
                        }
                        for field in ["toRecipients", "ccRecipients", "bccRecipients"] {
                            for r in msg[field].as_array().into_iter().flatten() {
                                // Kept as written: folding case first would turn a
                                // look-alike letter into the ASCII one it imitates.
                                let addr = val(r, "/emailAddress/address");
                                if !addr.trim().is_empty() {
                                    addrs.push(addr);
                                }
                            }
                        }
                    }
                    if !addrs.is_empty() {
                        let raw: Vec<crate::junk::RawSender<'_>> =
                            addrs.iter().map(|a| crate::junk::RawSender::new(a)).collect();
                        self.note_correspondents_raw(&account, &raw)?;
                    }
                    chunks_done += 1;
                }
            }
        }
        if failed != 0 {
            return Err(crate::i18n::tr_n(
                "Focused Inbox correspondent seeding incomplete ({} unreadable message).",
                "Focused Inbox correspondent seeding incomplete ({} unreadable messages).",
                failed as i64,
            ).into());
        }
        Ok(true)
    }
    /// Indexes a batch into the tab index, retrying lock conflicts; if the
    /// batch still fails, tries each message on its own and persists any
    /// failing IDs in `focused-reindex` for retry.
    fn index_focused_resilient(&self, batch: &[(String, String)]) -> Result<Option<String>> {
        if self.retrying(|| self.index_focused_batch(batch)).is_ok() {
            return Ok(None);
        }
        let mut first_error = None;
        for item in batch {
            if let Err(e) = self.retrying(|| self.index_focused_batch(std::slice::from_ref(item))) {
                let lock = crate::jobs::account_lock(&self.root, &item.0);
                let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
                if self.db.get(Self::record_key(&item.0, "Mail", &item.1))?.is_some() {
                    self.db.put(key(&["focused-reindex", &item.0, &item.1]), b"")?;
                    first_error.get_or_insert_with(|| e.to_string());
                }
            }
        }
        Ok(first_error)
    }
    /// Retries messages persisted in `focused-reindex` by an earlier run.
    fn index_focused_set_aside(&self) -> Result<(bool, Option<String>)> {
        let keys: Vec<Box<[u8]>> = self
            .rows(key(&["focused-reindex"]))
            .map(|r| r.map(|(k, _)| k))
            .collect::<std::result::Result<_, _>>()?;
        let mut indexed = false;
        let mut first_error = None;
        for k in keys {
            if crate::updating() { return Err(crate::i18n::tr("Closing Bareed to finish the update...").into()); }
            let parts = split_key(&k);
            if parts.len() != 3 {
                self.db.delete(&k)?;
                continue;
            }
            let item = (
                String::from_utf8_lossy(parts[1]).into_owned(),
                String::from_utf8_lossy(parts[2]).into_owned(),
            );
            match self.retrying(|| self.index_focused_batch(std::slice::from_ref(&item))) {
                Ok(()) => {
                    self.db.delete(&k)?;
                    indexed = true;
                }
                Err(e) => {
                    first_error.get_or_insert_with(|| e.to_string());
                }
            }
        }
        Ok((indexed, first_error))
    }
    /// Targeted tab-index migration for one batch: takes per-account lifecycle
    /// read locks in sorted order, locks all message records up front in key
    /// order, writes only `tablist`, `tabthread` and `tabstat` (never touching
    /// unrelated indexes or rewriting unchanged encrypted records), and runs
    /// the local IMAP classifier for legacy IMAP/Proton messages.
    fn index_focused_batch(&self, batch: &[(String, String)]) -> Result<()> {
        // Hold shared lifecycle locks in canonical sorted account order so
        // account removal cannot race this batch and leave orphan tab entries.
        let mut acct_names: Vec<&str> = batch.iter().map(|(a, _)| a.as_str()).collect();
        acct_names.sort();
        acct_names.dedup();
        let locks: Vec<_> = acct_names
            .iter()
            .map(|a| crate::jobs::account_lock(&self.root, a))
            .collect();
        let _guards: Vec<_> = locks
            .iter()
            .map(|l| l.read().unwrap_or_else(|e| e.into_inner()))
            .collect();
        let keyed = Self::ordered_index_batch(batch);
        let tx = self.tx();
        // Lock all record keys up front in encoded record_key order before
        // acquiring any shared index/tabstat locks.
        let mut locked = Vec::with_capacity(keyed.len());
        for (mk, account, id) in &keyed {
            let Some(data) = tx.get_for_update(mk, true)? else {
                continue;
            };
            locked.push((*account, *id, mk.clone(), self.unpack(&data)?));
        }
        let mut ctx = WriteBatchCtx::default();
        for (account, id, _mk, mut msg) in locked {
            let old_tab = crate::focused::classification_of(&msg);
            let old_tkey = self.tab_key(account, id, &msg);
            let had_tab = tx.get_for_update(&old_tkey, true)?.is_some();
            let folder = val(&msg, "/folder");
            let (is_imap_like, is_sent) = {
                let meta = self.account_meta(&mut ctx, account);
                (
                    matches!(
                        meta.provider.as_deref(),
                        Some("imap" | "proton" | "proton-native")
                    ),
                    meta.is_sent(&folder),
                )
            };
            let needs_classify = msg["inferenceClassification"].is_null() && is_imap_like && !is_sent;
            // Already indexed by a concurrent write or earlier run, and either
            // not a legacy unclassified IMAP/Proton message or already classified.
            if had_tab && !needs_classify {
                continue;
            }
            let mut msg_changed = false;
            if needs_classify {
                let sender = crate::focused::sender_address(&msg);
                let ov = self.sender_override_tx(&tx, account, &sender)?;
                let corr = self.is_correspondent_tx(&tx, account, &sender)?;
                let classified = crate::focused::classify_imap(&msg, ov.as_deref(), corr);
                if classified != crate::focused::FOCUSED {
                    msg["inferenceClassification"] = json!(classified);
                    msg_changed = true;
                }
            }
            let tab = crate::focused::classification_of(&msg);
            // If `index_conversations` already wrote default `"focused"` tab
            // entries on a <= 0.6.1 upgrade and classification kept `"focused"`,
            // nothing needs to change.
            if had_tab && tab == old_tab {
                continue;
            }
            let sort = sort_key(list_stamp(&msg));
            let group = self.group(&tx, account, id, &msg)?;
            let summary_key = key(&["brief", account, id]);
            let unread = if msg["isRead"] == true { 0 } else { 1 };
            if had_tab {
                // Reclassified out of the default `"focused"` tab entry written
                // earlier (e.g. by `index_conversations` on a <= 0.6.1 upgrade).
                tx.delete(&old_tkey)?;
                tx.delete(key(&["tabthread", account, &folder, old_tab, &sort, &group, id]))?;
                let old_entry = ctx.tab_deltas.entry((account.to_owned(), folder.clone(), old_tab)).or_insert((0, 0));
                old_entry.0 -= 1;
                old_entry.1 -= unread;
            }
            let tkey = key(&["tablist", account, &folder, tab, &sort, id]);
            if tx.get_for_update(&tkey, true)?.is_some() {
                continue;
            }
            tx.put(tkey, &summary_key)?;
            tx.put(key(&["tabthread", account, &folder, tab, &sort, &group, id]), &summary_key)?;
            // Only rewrite the small brief summary if its effective tab disagrees.
            if let Some(brief_bytes) = tx.get_for_update(&summary_key, true)? {
                let mut brief = self.unpack(&brief_bytes)?;
                let brief_tab = crate::focused::normalize(&val(&brief, "/tab")).unwrap_or(crate::focused::FOCUSED);
                if brief_tab != tab {
                    brief["tab"] = json!(tab);
                    tx.put(&summary_key, self.pack(&brief))?;
                }
            }
            if msg_changed {
                self.put_mail_record(&tx, account, id, &msg, &mut ctx)?;
            }
            let entry = ctx.tab_deltas.entry((account.to_owned(), folder, tab)).or_insert((0, 0));
            entry.0 += 1;
            entry.1 += unread;
        }
        self.flush_batch_ctx(&tx, &mut ctx)?;
        tx.commit()?;
        Ok(())
    }
    /// One page of a folder grouped into conversations, newest first: a row
    /// per conversation, standing for its newest message in the folder,
    /// and under the `expanded` one a row per message. Paging walks the
    /// folder's index keys, which carry the conversation, and reads only
    /// the summaries of the rows shown, so the cost is linear in the page's
    /// depth and bounded per row. Counts come from the conversation's
    /// counters; each row carries the IDs of the messages it stands for,
    /// which its actions cover.
    #[cfg(test)]
    pub fn conversations(
        &self,
        account: &str,
        folder: &str,
        page: usize,
        expanded: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        self.conversations_tab(account, folder, page, expanded, None, cancelled)
    }
    /// Like [`Self::conversations`], optionally restricted to a Focused Inbox
    /// tab (`Some("focused")` or `Some("other")`).
    pub fn conversations_tab(
        &self,
        account: &str,
        folder: &str,
        page: usize,
        expanded: &str,
        tab: Option<&str>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        let tab = tab.and_then(crate::focused::normalize);
        let snapshot = self.db.snapshot();
        let use_tab_index = tab.is_some() && snapshot.get(key(&["settings", "focused-index"]))?.is_some();
        let prefix = match (tab, use_tab_index) {
            (Some(t), true) => key(&["tabthread", account, folder, t]),
            _ => key(&["thread", account, folder]),
        };
        let tag_index = if use_tab_index { 5 } else { 4 };
        let mut bounds = ReadOptions::default();
        bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let mut seen = std::collections::HashSet::new();
        let mut skip = page * PAGE;
        let (mut out, mut rows) = (vec![], 0);
        for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
            if cancelled() {
                break;
            }
            let (k, _) = hit?;
            let Some(tag) = split_key(&k).get(tag_index).map(|t| String::from_utf8_lossy(t).into_owned()) else {
                continue;
            };
            if !seen.insert(tag.clone()) {
                continue;
            }
            if (tab.is_none() || use_tab_index) && skip > 0 {
                skip -= 1;
                continue;
            }
            let (total, unread) = counts(snapshot.get(key(&["convstat", account, folder, &tag]))?);
            // One conversation's members, newest first; only the first few are read.
            let members = key(&["conv", account, folder, &tag]);
            let mut bounds = ReadOptions::default();
            bounds.set_iterate_range(rocksdb::PrefixRange(members.as_slice()));
            let (mut row, mut children, mut senders, mut ids) = (None::<Entry>, vec![], Vec::<String>::new(), vec![]);
            let mut sender_addrs = std::collections::HashSet::<String>::new();
            let mut incomplete_sender_set = false;
            let mut tab_unread = false;
            // Every member's ID, so the row's actions cover all it counts.
            for member in snapshot.iterator_opt(IteratorMode::Start, bounds) {
                if cancelled() {
                    break;
                }
                let (k, summary) = member?;
                let parts = split_key(&k);
                let Some(id_bytes) = parts.get(5) else {
                    continue;
                };
                let id_str = String::from_utf8_lossy(id_bytes).into_owned();
                if let Some(t) = tab {
                    if ids.len() >= MEMBERS_READ && use_tab_index {
                        let sort = parts.get(4).map(|p| String::from_utf8_lossy(p)).unwrap_or_default();
                        if snapshot.get(key(&["tablist", account, folder, t, &sort, &id_str]))?.is_some() {
                            ids.push(id_str);
                            incomplete_sender_set = true;
                            // If this conversation still has unread mail we haven't seen in this tab yet,
                            // check this member's summary too so conversations >100 members stay exact.
                            if !tab_unread && (total == 0 || unread > 0) {
                                if let Some(bytes) = snapshot.get(summary)? {
                                    let v = self.unpack(&bytes)?;
                                    tab_unread |= v["read"] != true;
                                }
                            }
                            continue;
                        }
                        // A wake promotes both list keys but leaves member order
                        // chronological. Read the brief only for promoted members.
                        if snapshot.get(key(&["list", account, folder, &sort, &id_str]))?.is_some() {
                            continue;
                        }
                    }
                    let Some(bytes) = snapshot.get(summary)? else {
                        incomplete_sender_set = true;
                        continue;
                    };
                    let v = self.unpack(&bytes)?;
                    let member_tab = crate::focused::normalize(&val(&v, "/tab")).unwrap_or(crate::focused::FOCUSED);
                    if member_tab != t {
                        continue;
                    }
                    ids.push(id_str);
                    tab_unread |= v["read"] != true;
                    if ids.len() > MEMBERS_READ {
                        incomplete_sender_set = true;
                        continue;
                    }
                    let sender = val(&v, "/sender");
                    if !sender.is_empty() && !senders.contains(&sender) {
                        senders.push(sender.clone());
                    }
                    let raw_addr = val(&v, "/address");
                    if let Some(norm) = crate::junk::normalize_address(&raw_addr) {
                        sender_addrs.insert(norm);
                    } else {
                        incomplete_sender_set = true;
                    }
                    let raw_date = val(&v, "/date");
                    let entry = Entry {
                        id: val(&v, "/id"),
                        title: val(&v, "/title"),
                        subtitle: sender.clone(),
                        meta: raw_date.chars().take(10).collect(),
                        received: raw_date,
                        unread: v["read"] != true,
                        flagged: v["flagged"] == true,
                        pinned: v["pinned"] == true,
                        attach: v["attach"] == true,
                        importance: crate::list_sort::parse_importance(&val(&v, "/importance")),
                        size: v["size"].as_u64().unwrap_or(0),
                        to: val(&v, "/to"),
                        preview: mail_preview(&v),
                        conversation: tag.clone(),
                        count: 1,
                        child: true,
                        members: vec![],
                        address: raw_addr,
                        sender_name: sender,
                        categories: self.brief_categories(&snapshot, account, &v)?,
                        tab: member_tab.to_owned(),
                        folder: if matches!(folder, "5" | "10" | "7" | "8") { val(&v, "/folder") } else { String::new() },
                        suspicious: v["suspicious"] == true,
                        verdict_known: v["verdictKnown"] == true,
                        authorship: crate::avatar::AuthorshipVerdict::parse(&val(&v, "/authorship")),
                        ..Default::default()
                    };
                    match &mut row {
                        None => row = Some(Entry { child: false, ..entry.clone() }),
                        Some(r) => {
                            r.unread |= entry.unread;
                            r.flagged |= entry.flagged;
                            r.pinned |= entry.pinned;
                            r.attach |= entry.attach;
                            r.importance = r.importance.max(entry.importance);
                            r.size = r.size.saturating_add(entry.size);
                            r.suspicious |= entry.suspicious;
                            r.verdict_known &= entry.verdict_known;
                            r.authorship = r.authorship.merge_conservative(entry.authorship);
                            for c in &entry.categories {
                                if !r.categories.iter().any(|seen| crate::categories::same_name(seen, c)) {
                                    r.categories.push(c.clone());
                                }
                            }
                        }
                    }
                    children.push(entry);
                } else {
                    ids.push(id_str);
                    if ids.len() > MEMBERS_READ {
                        incomplete_sender_set = true;
                        continue;
                    }
                    let Some(bytes) = snapshot.get(summary)? else {
                        incomplete_sender_set = true;
                        continue;
                    };
                    let v = self.unpack(&bytes)?;
                    let sender = val(&v, "/sender");
                    if !sender.is_empty() && !senders.contains(&sender) {
                        senders.push(sender.clone());
                    }
                    let raw_addr = val(&v, "/address");
                    if let Some(norm) = crate::junk::normalize_address(&raw_addr) {
                        sender_addrs.insert(norm);
                    } else {
                        incomplete_sender_set = true;
                    }
                    let member_tab = crate::focused::normalize(&val(&v, "/tab")).unwrap_or(crate::focused::FOCUSED);
                    let raw_date = val(&v, "/date");
                    let entry = Entry {
                        id: val(&v, "/id"),
                        title: val(&v, "/title"),
                        subtitle: sender.clone(),
                        meta: raw_date.chars().take(10).collect(),
                        received: raw_date,
                        unread: v["read"] != true,
                        flagged: v["flagged"] == true,
                        pinned: v["pinned"] == true,
                        attach: v["attach"] == true,
                        importance: crate::list_sort::parse_importance(&val(&v, "/importance")),
                        size: v["size"].as_u64().unwrap_or(0),
                        to: val(&v, "/to"),
                        preview: mail_preview(&v),
                        conversation: tag.clone(),
                        count: 1,
                        child: true,
                        members: vec![],
                        address: raw_addr,
                        sender_name: sender,
                        categories: self.brief_categories(&snapshot, account, &v)?,
                        tab: member_tab.to_owned(),
                        folder: if matches!(folder, "5" | "10" | "7" | "8") { val(&v, "/folder") } else { String::new() },
                        suspicious: v["suspicious"] == true,
                        verdict_known: v["verdictKnown"] == true,
                        authorship: crate::avatar::AuthorshipVerdict::parse(&val(&v, "/authorship")),
                        ..Default::default()
                    };
                    match &mut row {
                        None => row = Some(Entry { child: false, ..entry.clone() }),
                        Some(r) => {
                            r.unread |= entry.unread;
                            r.flagged |= entry.flagged;
                            r.pinned |= entry.pinned;
                            r.attach |= entry.attach;
                            r.importance = r.importance.max(entry.importance);
                            r.size = r.size.saturating_add(entry.size);
                            r.suspicious |= entry.suspicious;
                            r.verdict_known &= entry.verdict_known;
                            r.authorship = r.authorship.merge_conservative(entry.authorship);
                            for c in &entry.categories {
                                if !r.categories.iter().any(|seen| crate::categories::same_name(seen, c)) {
                                    r.categories.push(c.clone());
                                }
                            }
                        }
                    }
                    children.push(entry);
                }
            }
            if cancelled() {
                break;
            }
            let Some(mut row) = row else { continue };
            if tab.is_some() && !use_tab_index && skip > 0 {
                skip -= 1;
                continue;
            }
            // Messages indexed before the counters existed count by their entries.
            if tab.is_some() {
                row.count = ids.len();
                row.unread = tab_unread;
            } else {
                row.count = if total > 0 { total as usize } else { ids.len() };
                row.unread = if total > 0 { unread > 0 } else { row.unread };
            }
            // The leading thread key may represent a pin older than the
            // bounded set of member summaries above.
            if tab.is_none() || use_tab_index {
                row.pinned |= split_key(&k)[tag_index - 1].first().is_some_and(|b| *b < b'c');
            }
            row.members = ids;
            if row.count > MEMBERS_READ {
                incomplete_sender_set = true;
            }
            // Compare normalized email addresses (not display names) and suppress
            // the verified checkmark whenever the full sender set cannot be established.
            row.mixed_senders =
                sender_addrs.len() > 1 || (row.count > 1 && incomplete_sender_set);
            if senders.len() > 1 {
                let mut names = senders.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
                if senders.len() > 3 {
                    names.push_str("; …");
                }
                row.subtitle = names;
            }
            out.push(row);
            if children.len() > 1 && tag == expanded {
                out.extend(children);
            }
            rows += 1;
            if rows > PAGE {
                break;
            }
        }
        Ok(out)
    }
    /// Bounded, resumable backfill that classifies legacy `brief` records
    /// lacking `policyClassified`/`suspicious`/`verdictKnown`/`authorship` from
    /// their full `Mail` records using the account's `trusted_auth_host`.
    /// Honours `cancelled` between batches and preserves its checkpoint on early stop.
    pub fn index_brief_policy(&self, cancelled: &dyn Fn() -> bool) -> Result<bool> {
        self.index_brief_policy_in(INDEX_BATCH, usize::MAX, cancelled)
    }
    pub fn index_brief_policy_in(
        &self,
        size: usize,
        batches: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<bool> {
        let done = key(&["settings", "brief-policy-index-v2"]);
        if self.db.get(&done)?.is_some() {
            return Ok(false);
        }
        let scanned = key(&["settings", "brief-policy-index-scanned-v2"]);
        let checkpoint = key(&["settings", "brief-policy-index-at-v2"]);
        let mut updated = false;
        if self.db.get(&scanned)?.is_none() {
            let resume = self.db.get(&checkpoint)?;
            let prefix = key(&["brief"]);
            let mut bounds = ReadOptions::default();
            bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            let mode = match &resume {
                Some(at) => IteratorMode::From(at, Direction::Forward),
                None => IteratorMode::Start,
            };
            let (mut batch, mut left) = (Vec::<(String, String)>::new(), batches);
            let mut last: Option<Box<[u8]>> = None;
            let mut rows = self.db.iterator_opt(mode, bounds);
            loop {
                if cancelled() {
                    break;
                }
                let row = rows.next().transpose()?;
                let end = row.is_none();
                if let Some((k, _)) = row {
                    if resume.as_deref() == Some(&*k) {
                        continue;
                    }
                    let parts = split_key(&k);
                    if parts.len() == 3 {
                        batch.push((
                            String::from_utf8_lossy(parts[1]).into_owned(),
                            String::from_utf8_lossy(parts[2]).into_owned(),
                        ));
                    }
                    last = Some(k);
                }
                if batch.len() == size || (end && !batch.is_empty()) {
                    if left == 0 || cancelled() {
                        break;
                    }
                    if self.backfill_brief_policy_batch(&batch)? {
                        updated = true;
                    }
                    batch.clear();
                    left -= 1;
                    if let Some(at) = &last {
                        self.db.put(&checkpoint, at)?;
                    }
                }
                if end {
                    self.db.put(&scanned, b"1")?;
                    self.db.delete(&checkpoint)?;
                    self.db.put(&done, b"1")?;
                    break;
                }
            }
        } else {
            self.db.put(&done, b"1")?;
        }
        if updated {
            self.revision.fetch_add(1, Ordering::Release);
        }
        Ok(updated)
    }
    fn backfill_brief_policy_batch(&self, batch: &[(String, String)]) -> Result<bool> {
        let mut items: Vec<(String, String, Vec<u8>, Vec<u8>)> = batch
            .iter()
            .map(|(account, id)| {
                let mkey = Self::record_key(account, "Mail", id);
                let bkey = key(&["brief", account, id]);
                (account.clone(), id.clone(), mkey, bkey)
            })
            .collect();
        // Sort by encoded Mail record_key so multi-record locks match `write_mail` / `edit_mail`
        // lock order (`account -> Mail (record_key order) -> brief (key order)`).
        items.sort_by(|a, b| a.2.cmp(&b.2));
        items.dedup_by(|a, b| a.2 == b.2);
        self.retrying(|| {
            let tx = self.tx();
            let mut ctx = WriteBatchCtx::default();
            // Phase 0: fast-skip already-classified briefs with plain reads (no locks).
            let mut candidates: Vec<usize> = Vec::new();
            for (idx, (_, _, _, bkey)) in items.iter().enumerate() {
                let Some(peek_raw) = tx.get(bkey)? else {
                    continue;
                };
                let peek_brief = self.unpack(&peek_raw)?;
                if peek_brief["policyClassified"] == true && peek_brief["authorship"].is_string() {
                    continue;
                }
                candidates.push(idx);
            }
            if candidates.is_empty() {
                return Ok(false);
            }
            // Phase 1: lock ALL Mail records up front in encoded `record_key` order before
            // acquiring any `brief` lock, preventing AB-BA deadlocks with concurrent `ingest`
            // or `edit_mail` transactions.
            let mut locked_mail: Vec<(usize, Value)> = Vec::with_capacity(candidates.len());
            for idx in candidates {
                let (_, _, mkey, _) = &items[idx];
                let Some(mraw) = tx.get_for_update(mkey, true)? else {
                    continue;
                };
                locked_mail.push((idx, self.unpack(&mraw)?));
            }
            if locked_mail.is_empty() {
                return Ok(false);
            }
            // Phase 2: lock and update `brief` records in encoded `brief` key order.
            locked_mail.sort_by(|a, b| items[a.0].3.cmp(&items[b.0].3));
            let mut changed = false;
            for (idx, msg) in locked_mail {
                let (account, _, _, bkey) = &items[idx];
                let Some(braw) = tx.get_for_update(bkey, true)? else {
                    continue;
                };
                let mut brief = self.unpack(&braw)?;
                if brief["policyClassified"] == true && brief["authorship"].is_string() {
                    continue;
                }
                let folder = val(&msg, "/folder");
                let meta = self.account_meta(&mut ctx, account);
                let folder_is_junk = meta.is_junk_folder(&folder);
                let folder_is_own = meta.is_own_mail(&folder, &val(&msg, "/from/emailAddress/address"));
                let (suspicious, verdict_known, authorship) = Self::classify_mail_policy(
                    account,
                    &msg,
                    folder_is_junk,
                    folder_is_own,
                    meta.receiving_provider,
                    meta.trusted_auth_host.as_deref(),
                    &meta.own_domain,
                    meta.own_tenant.as_ref(),
                    &meta.own_addresses,
                );
                if suspicious {
                    brief["suspicious"] = json!(true);
                } else if let Some(obj) = brief.as_object_mut() {
                    obj.remove("suspicious");
                }
                if verdict_known {
                    brief["verdictKnown"] = json!(true);
                } else if let Some(obj) = brief.as_object_mut() {
                    obj.remove("verdictKnown");
                }
                brief["authorship"] = json!(authorship.as_str());
                brief["policyClassified"] = json!(true);
                tx.put(bkey, self.pack(&brief))?;
                changed = true;
            }
            if changed {
                tx.commit()?;
            }
            Ok(changed)
        })
    }
    /// The messages of one conversation in every folder, newest first, as
    /// the reading pane lists them: at most `THREAD_SHOWN`.
    pub fn thread(&self, account: &str, tag: &str) -> Result<Vec<Value>> {
        let tag = &self.root_tag(|k| Ok(self.db.get(k)?), account, tag)?;
        let mut ctx = WriteBatchCtx::default();
        let meta = self.account_meta(&mut ctx, account).clone();
        let mut out = vec![];
        for row in self.rows(key(&["members", account, tag])).take(THREAD_SHOWN) {
            let (k, _) = row?;
            let Some(id) = split_key(&k).get(4).map(|t| String::from_utf8_lossy(t).into_owned()) else {
                continue;
            };
            let Some(data) = self.db.get(Self::record_key(account, "Mail", &id))? else {
                continue;
            };
            let msg = self.unpack(&data)?;
            let mut sender = val(&msg, "/from/emailAddress/name");
            if sender.is_empty() {
                sender = val(&msg, "/from/emailAddress/address");
            }
            let folder = val(&msg, "/folder");
            let folder_is_junk = meta.is_junk_folder(&folder);
            let folder_is_own = meta.is_own_mail(&folder, &val(&msg, "/from/emailAddress/address"));
            let (suspicious, verdict_known, authorship) = Self::classify_mail_policy(
                account,
                &msg,
                folder_is_junk,
                folder_is_own,
                meta.receiving_provider,
                meta.trusted_auth_host.as_deref(),
                &meta.own_domain,
                meta.own_tenant.as_ref(),
                &meta.own_addresses,
            );
            let text: String = val(&msg, "/body/content").chars().take(4000).collect();
            out.push(json!({"id":id,"folder":msg["folder"],"subject":msg["subject"],"sender":sender,
                "address":val(&msg, "/from/emailAddress/address"),"date":msg["receivedDateTime"],
                "read":msg["isRead"] == true,"flagged":msg["flagged"] == true,"text":text,
                "categories":crate::categories::names_of(&msg),
                "suspicious":suspicious,"verdictKnown":verdict_known,
                "authorship":authorship.as_str()}));
        }
        Ok(out)
    }
    /// Applies one change to the messages of a conversation the user saw in
    /// one folder (`ids`, as its list row carried them), in one transaction:
    /// only those still in that folder and that conversation, so mail that
    /// arrived or moved since is left alone. Records are locked in key
    /// order, and a lock conflict is retried. Returns how many messages it
    /// covered and whether the transaction recorded an undo entry.
    pub fn conversation_action(
        &self,
        account: &str,
        folder: &str,
        tag: &str,
        ids: &[String],
        action: &Value,
    ) -> Result<(usize, bool)> {
        if !matches!(
            val(action, "/type").as_str(),
            "mark read" | "mark unread" | "flag" | "unflag" | "pin" | "unpin" | "move" | "classify" | "snooze" | "wake"
        ) {
            return Err(crate::i18n::tr("Unknown conversation action").into());
        }
        self.edit_mail(account, Some((folder, tag)), ids, action, None, undo_order())
    }

    /// A toolbar command on several picked rows at once: each message
    /// matching `folder` (or, when `folder` is empty for cross-folder search /
    /// virtual views, each message matching its own expected physical folder
    /// in `message_folders`) changes as one Undo group.
    pub fn selection_action(
        &self,
        account: &str,
        folder: &str,
        message_folders: Option<&std::collections::HashMap<String, String>>,
        ids: &[String],
        action: &Value,
    ) -> Result<(usize, bool)> {
        if !matches!(
            val(action, "/type").as_str(),
            "mark read" | "mark unread" | "flag" | "unflag" | "pin" | "unpin" | "move" | "categorize" | "uncategorize" | "classify" | "snooze" | "wake"
        ) {
            return Err(crate::i18n::tr("This command works on one item at a time.").into());
        }
        if ids.is_empty() {
            return Err(crate::i18n::tr("Select an item first.").into());
        }
        self.edit_mail_with_folders(account, Some((folder, "")), message_folders, ids, action, None, undo_order())
    }

    /// Of the messages `picked` in the list of `view`, those no longer there:
    /// moved, deleted, or not flagged or snoozed any more. Each comes with
    /// the folder it was in.
    pub fn left_the_list(&self, account: &str, view: &str, picked: &[(String, String)]) -> Result<Vec<String>> {
        let mut gone = vec![];
        for (id, folder) in picked {
            let here = self.record_if_present(account, "Mail", id)?.is_some_and(|m| {
                !m["pendingPurge"].is_string()
                    && match view {
                        "@snoozed" => m["wakeAt"].is_number(),
                        "@star" => m["flagged"] == true && m["folder"] == folder.as_str(),
                        _ => m["folder"] == folder.as_str(),
                    }
            });
            if !here {
                gone.push(id.clone());
            }
        }
        Ok(gone)
    }

    fn history(&self, account: &str) -> MailHistory {
        self.mail_history.lock().unwrap_or_else(|e| e.into_inner())
            .entry(account.to_owned()).or_default().clone()
    }

    /// Ignore uses exact provider conversation IDs or RFC reply references.
    /// Never match future mail by subject alone.
    pub fn ignore_conversation(&self, account: &str, folder: &str, id: &str, trash: &str) -> Result<usize> {
        let msg = self.record(account, "Mail", id)?;
        if msg["folder"] != folder || folder == trash { return Err(crate::i18n::tr("Select a message outside Trash.").into()); }
        let tag = self.group(&self.tx(), account, id, &msg)?;
        let mut ids = Vec::new();
        let mut references = BTreeSet::new();
        for row in self.rows(key(&["conv", account, folder, &tag])) {
            let (k, _) = row?;
            let member = std::str::from_utf8(split_key(&k)[5])?.to_owned();
            let mail = self.record(account, "Mail", &member)?;
            for path in ["/internetMessageId", "/references", "/inReplyTo"] {
                references.extend(message_ids(&val(&mail, path)));
            }
            ids.push(member);
        }
        let graph = val(&msg, "/conversationId");
        let conditions = if !graph.is_empty() {
            vec![json!({"field":"conversationId","op":"equals","value":graph})]
        } else {
            references.into_iter().map(|r| json!({"field":"reference","op":"equals","value":r})).collect()
        };
        if conditions.is_empty() || !ids.iter().any(|i| i == id) { return Err(crate::i18n::tr("No stable conversation ID.").into()); }
        let rule = json!({"id":latest_id(),"ignore":true,"name":format!("Ignore: {}",val(&msg,"/subject")), "mode":"any","enabled":true,"stop":true,
            "conditions":conditions,"actions":[{"type":"move","value":trash}]});
        self.edit_mail(account, Some((folder, &tag)), &ids, &json!({"type":"move","value":trash}),
            Some(rule), undo_order()).map(|(count, _)| count)
    }

    pub fn user_mail_action(&self, account: &str, id: &str, action: &Value) -> Result<bool> {
        self.edit_mail(account, None, &[id.to_owned()], action, None, undo_order()).map(|(_, recorded)| recorded)
    }

    pub(crate) fn edit_mail(&self, account: &str, conversation: Option<(&str, &str)>, ids: &[String], action: &Value,
        rule: Option<Value>, order: u64) -> Result<(usize, bool)> {
        self.edit_mail_with_folders(account, conversation, None, ids, action, rule, order)
    }

    pub(crate) fn edit_mail_with_folders(
        &self,
        account: &str,
        conversation: Option<(&str, &str)>,
        message_folders: Option<&std::collections::HashMap<String, String>>,
        ids: &[String],
        action: &Value,
        rule: Option<Value>,
        order: u64,
    ) -> Result<(usize, bool)> {
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        let mut ids = ids.to_vec();
        Self::sort_mail_ids_by_key(account, &mut ids);
        ids.dedup();
        let (count, changes) = self.retrying(|| {
            let mut changes = Vec::new();
            let tx = self.tx();
            // Lock all record keys up front in encoded record_key order before acquiring any
            // alias, convstat, sequence or tabstat locks to prevent AB-BA deadlocks.
            let mut locked = Vec::with_capacity(ids.len());
            for id in &ids {
                let Some(bytes) = tx.get_for_update(Self::record_key(account, "Mail", id), true)? else {
                    if conversation.is_none() { return Err(crate::i18n::tr("Message not found").into()); }
                    continue;
                };
                locked.push((id.as_str(), self.unpack(&bytes)?));
            }
            if let Some(rule) = &rule {
                tx.put(Self::record_key(account, "Rules", &val(rule, "/id")), self.pack(rule))?;
            }
            // The row's conversation may have been merged into another since;
            // locked, as `root` locks, so no merge moves it until this commits.
            // An empty tag: rows the user picked, not one conversation.
            let target = conversation.filter(|(_, tag)| !tag.is_empty()).map(|(_, tag)|
                self.root_tag(|k| Ok(tx.get_for_update(k, true)?), account, tag)).transpose()?;
            let mut ctx = WriteBatchCtx::default();
            let mut covered = 0;
            for (id, old) in &locked {
                // A send can finish after a manual move. Compare under the
                // record lock so filing cannot overtake that move or its Undo.
                if action["type"] == "quick" && action["originalFolder"].is_string()
                    && old["folder"] != action["originalFolder"] {
                    return Err(crate::i18n::tr("The message has moved since the reply was started.").into());
                }
                if let Some((folder, "")) = conversation {
                    let folder_ok = if folder == "@snoozed" && action["type"] == "wake" {
                        old["wakeAt"].is_number()
                    } else if let Some(expected) = message_folders.and_then(|m| m.get(*id)) {
                        !expected.is_empty() && old["folder"] == expected.as_str()
                    } else if folder.is_empty() {
                        false
                    } else {
                        old["folder"] == folder
                    };
                    if old["pendingPurge"].is_string() || !folder_ok {
                        continue;
                    }
                }
                if let (Some((folder, _)), Some(tag)) = (conversation, &target) {
                    if old["pendingPurge"].is_string() || old["folder"] != folder || &self.group(&tx, account, id, old)? != tag {
                        continue;
                    }
                }
                covered += 1;
                let mut msg = old.clone();
                let actions = if action["type"] == "quick" {
                    action["actions"].as_array().ok_or(crate::i18n::tr("Missing actions."))?.as_slice()
                } else { std::slice::from_ref(action) };
                for part in actions {
                    self.apply_with(&tx, account, id, &mut msg, part, &mut ctx)?;
                    if let Some(change) = UndoEdit::capture(id, part, old, &msg) {
                        changes.push(change);
                    }
                }
                if *old != msg {
                    self.write_mail_with(&tx, account, id, Some(old), &msg, &mut ctx)?;
                }
            }
            if rule.is_some() && changes.is_empty() { return Err(crate::i18n::tr("The conversation moved.").into()); }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            self.commit(tx)?;
            Ok((covered, changes))
        })?;
        let recorded = !changes.is_empty();
        if recorded {
            UndoGroup { order, edits: changes, rule, previous_rule: None, server: None, folder: None }.record(&mut stack);
        }
        Ok((count, recorded))
    }

    #[cfg(test)]
    pub fn undo_mail(&self, account: &str) -> Result<usize> {
        self.undo_mail_and_server(account).map(|(count, _)| count)
    }
    /// Undoes the last action. When it also made a rule on the server, returns
    /// the change that takes that rule back, for the caller to send. An error
    /// leaves the server rule on, and says so.
    pub fn undo_mail_and_server(&self, account: &str) -> Result<(usize, Option<Value>)> {
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        if stack.back().is_some_and(UndoGroup::is_final_copy) {
            stack.pop_back();
            return Err(if stack.is_empty() {
                crate::i18n::tr("The last copy can't be undone.")
            } else {
                crate::i18n::tr("The last copy can't be undone. Undo again to take back the change before it.")
            }.into());
        }
        let group = stack.back().ok_or(crate::i18n::tr("Nothing to undo."))?;
        let changes = &group.edits;
        let server = group.server.clone();
        let refused = |why: &str| -> Box<dyn std::error::Error> {
            match server {
                Some(_) => format!("{why} {}", crate::i18n::tr("The rule on the server stays on. You can delete it in Rules.")).into(),
                None => why.into(),
            }
        };
        if changes.iter().any(|edit| edit.field == "folder") {
            let config = self.config(account)?;
            if changes.iter().any(|edit| edit.field == "folder" && !config["folders"].as_array()
                .is_some_and(|folders| folders.iter().any(|f| f["id"] == edit.inverse["value"]))) {
                stack.pop_back();
                return Err(refused(crate::i18n::tr("The original folder no longer exists.")));
            }
        }
        // Capture order was sorted by record key. Lock every message before
        // touching indexes and enqueue normal provider actions in this commit.
        let result = self.retrying(|| {
            let tx = self.tx();
            for change in changes {
                let Some(raw) = tx.get_for_update(Self::record_key(account, "Mail", &change.id), true)? else {
                    return Ok(false);
                };
                let old = self.unpack(&raw)?;
                if old["pendingPurge"].is_string() || UndoEdit::state(&old, change.field) != change.expected {
                    return Ok(false);
                }
            }
            if let Some(rule) = &group.rule {
                let key = Self::record_key(account, "Rules", &val(rule, "/id"));
                if let Some(bytes) = tx.get_for_update(&key, true)? {
                    if self.unpack(&bytes)? != *rule { return Ok(false); }
                    if let Some(prev) = &group.previous_rule {
                        tx.put(&key, self.pack(prev))?;
                    } else {
                        tx.delete(&key)?;
                    }
                }
            }
            let mut ctx = WriteBatchCtx::default();
            for change in changes {
                // Read our own earlier inverse when a quick step touched
                // several fields of the same locked record.
                let old = self.unpack(&tx.get(Self::record_key(account, "Mail", &change.id))?.ok_or(crate::i18n::tr("Missing message."))?)?;
                let mut msg = old.clone();
                self.apply_with(&tx, account, &change.id, &mut msg, &change.inverse, &mut ctx)?;
                self.write_mail_with(&tx, account, &change.id, Some(&old), &msg, &mut ctx)?;
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            self.commit(tx)?;
            Ok(true)
        })?;
        let count = changes.len();
        stack.pop_back();
        if !result { return Err(refused(crate::i18n::tr("The message changed. This action could not be undone."))); }
        Ok((count, server))
    }
    fn account_meta<'a>(&self, ctx: &'a mut WriteBatchCtx, account: &str) -> &'a AccountMeta {
        ctx.accounts.entry(account.to_owned()).or_insert_with(|| {
            let Some(cfg) = self
                .db
                .get(key(&["account", account]))
                .ok()
                .flatten()
                .and_then(|b| self.unpack(&b).ok())
            else {
                return AccountMeta::default();
            };
            let prov_str = val(&cfg, "/provider");
            let provider = Some(prov_str.clone()).filter(|p| !p.is_empty());
            let receiving_provider = crate::pictures::ReceivingProvider::from_account_config(&cfg);
            let folders = |role: &str| cfg["folders"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|f| f["role"] == role)
                .map(|f| val(f, "/id"))
                .filter(|id| !id.is_empty())
                .collect();
            let own_mail_folders: BTreeSet<String> = cfg["folders"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|f| {
                    let role = val(f, "/role");
                    let src = crate::pictures::RoleSource::parse(&val(f, "/roleSource"), &prov_str);
                    crate::pictures::is_own_mail_role(&role, src)
                })
                .map(|f| val(f, "/id"))
                .filter(|id| !id.is_empty())
                .collect();
            let own_addresses = crate::pictures::own_addresses_from_config(&cfg);
            let junk_folders = cfg["folders"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|f| val(f, "/id"))
                .filter(|id| !id.is_empty() && is_junk_folder_in_config(&cfg, id))
                .collect();
            AccountMeta {
                provider,
                receiving_provider,
                trusted_auth_host: crate::pictures::trusted_host_name(&val(&cfg, "/imapHost")),
                own_domain: crate::pictures::address_domain(&val(&cfg, "/email")).unwrap_or_default(),
                own_tenant: crate::pictures::OwnTenant::from_config(&cfg),
                sent_folders: folders("sent"),
                own_mail_folders,
                own_addresses,
                all_mail: folders("all"),
                junk_folders,
            }
        })
    }
    /// Applies accumulated correspondent puts (in sorted RocksDB key order),
    /// `tabstat` counter deltas (in sorted `(account, folder, tab)` order), and
    /// deferred queue writes (`sequence` then sorted `dirty`)
    /// once at the end of a transaction, strictly after all record, alias, and
    /// `convstat` locks have been acquired.
    fn flush_batch_ctx(&self, tx: &Tx, ctx: &mut WriteBatchCtx) -> Result<()> {
        let mut changes = self.flush_batch_writes(tx, ctx)?;
        for (account, id) in std::mem::take(&mut ctx.dirty_deletes) {
            changes.insert(key(&["dirty", &account, &id]), 0);
        }
        for (dirty, add) in changes {
            if add == 0 {
                tx.delete(dirty)?;
                continue;
            }
            let count = tx
                .get_for_update(&dirty, true)?
                .map(|b| b.try_into().map(u64::from_be_bytes))
                .transpose()
                .map_err(|_| "Invalid queue count")?
                .unwrap_or(0);
            tx.put(dirty, (count + add).to_be_bytes())?;
        }
        Ok(())
    }
    /// Write correspondents, tabstat deltas, recheck notes and queued actions
    /// with their sequence numbers. Return dirty-count increments without
    /// writing dirty keys so callers can combine them with resets in key order.
    fn flush_batch_writes(&self, tx: &Tx, ctx: &mut WriteBatchCtx) -> Result<std::collections::BTreeMap<Vec<u8>, u64>> {
        let mut dirty_adds = std::collections::BTreeMap::new();
        for k in &ctx.correspondents {
            if tx.get(k)?.is_none() {
                tx.put(k, b"1")?;
            }
        }
        ctx.correspondents.clear();
        for (k, domain) in &ctx.correspondent_domains {
            if tx.get(k)?.is_none() {
                tx.put(k, self.pack(&json!(domain)))?;
            }
        }
        ctx.correspondent_domains.clear();
        if !ctx.tab_deltas.is_empty() {
            let mut by_account: std::collections::BTreeMap<&str, Vec<(String, &'static str, i64, i64)>> =
                Default::default();
            for ((account, folder, tab), (dt, du)) in &ctx.tab_deltas {
                by_account
                    .entry(account.as_str())
                    .or_default()
                    .push((folder.clone(), *tab, *dt, *du));
            }
            for (account, deltas) in by_account {
                self.adjust_tabstat(tx, account, &deltas)?;
            }
            ctx.tab_deltas.clear();
        }
        if !ctx.queued.is_empty() {
            let mut by_account: std::collections::BTreeMap<&str, Vec<(&str, &Value)>> = Default::default();
            for (account, id, action) in &ctx.queued {
                // A new user action on a previously discarded Graph message
                // wakes its targeted lookup immediately so it settles before
                // replaying the action.
                let marker = key(&["recheck", account, id]);
                // Every recheck writer holds this Mail lock through commit,
                // protecting both the read and the conditional marker update.
                if let Some(bytes) = tx.get(&marker)? {
                    let existing = self.unpack(&bytes)?;
                    if existing["discarded"] == true {
                        let mut note = json!({});
                        if existing["classify"] == true {
                            note["classify"] = json!(true);
                        }
                        tx.put(marker, self.pack(&note))?;
                    }
                }
                by_account
                    .entry(account.as_str())
                    .or_default()
                    .push((id.as_str(), action));
            }
            for (account, items) in by_account {
                let seq_key = key(&["sequence", account]);
                let mut seq = tx
                    .get_for_update(&seq_key, true)?
                    .map(|b| b.try_into().map(u64::from_be_bytes))
                    .transpose()
                    .map_err(|_| "Invalid queue sequence")?
                    .unwrap_or(0);
                for (id, action) in items {
                    seq = seq.checked_add(1).ok_or("Queue sequence overflow")?;
                    let hex = format!("{seq:016x}");
                    tx.put(
                        key(&["pending", account, &hex]),
                        self.pack(&json!({"message":id,"action":action,"sequence":seq})),
                    )?;
                    tx.put(
                        key(&["pending-message", account, id, &hex]),
                        key(&["pending", account, &hex]),
                    )?;
                    *dirty_adds.entry(key(&["dirty", account, id])).or_insert(0) += 1;
                }
                tx.put(seq_key, seq.to_be_bytes())?;
            }
            ctx.queued.clear();
        }
        Ok(dirty_adds)
    }
    /// Normalizes local-only fields before persisting any `Mail` record: clears
    /// `notJunkOverride` whenever the stored folder is a Junk folder. Shared by
    /// both full Mail writes (`write_mail_with`) and direct Mail writes
    /// (`note_meeting`, `reindex_focused_batch`, `cache_reader_html`, `ack_with_folder_outcome`).
    fn put_mail_record(
        &self,
        tx: &Tx,
        account: &str,
        id: &str,
        msg: &Value,
        ctx: &mut WriteBatchCtx,
    ) -> Result<()> {
        let strip_override = msg.get("notJunkOverride").is_some()
            && self.account_meta(ctx, account).is_junk_folder(&val(msg, "/folder"));
        let mut cleaned;
        let to_store = if strip_override {
            cleaned = msg.clone();
            cleaned.as_object_mut().unwrap().remove("notJunkOverride");
            &cleaned
        } else {
            msg
        };
        tx.put(Self::record_key(account, "Mail", id), self.pack(to_store))?;
        if ctx.skip_rule_touch {
            Ok(())
        } else {
            self.touch_for_rules(tx, account, id, &val(msg, "/folder"))
        }
    }
    /// Notes for the next pass of the rules that go over mail already there
    /// that message `id` changed, and a folder it changed in. Each note is
    /// new, so one written after a pass read the last stays for the next.
    fn touch_for_rules(&self, tx: &Tx, account: &str, id: &str, folder: &str) -> Result<()> {
        let at = key(&["rule-touch", account, id]);
        let mut folders: Vec<String> = match tx.get(&at)? {
            Some(v) => String::from_utf8_lossy(&v).split('\n').skip(1).map(str::to_owned).collect(),
            None => vec![],
        };
        if !folders.iter().any(|f| f == folder) {
            folders.push(folder.to_owned());
        }
        tx.put(&at, format!("{}\n{}", latest_id(), folders.join("\n")))?;
        Ok(())
    }
    fn write_mail(
        &self,
        tx: &Tx,
        account: &str,
        id: &str,
        old: Option<&Value>,
        msg: &Value,
    ) -> Result<()> {
        let mut ctx = WriteBatchCtx::default();
        self.write_mail_with(tx, account, id, old, msg, &mut ctx)?;
        self.flush_batch_ctx(tx, &mut ctx)
    }
    fn write_mail_with(
        &self,
        tx: &Tx,
        account: &str,
        id: &str,
        old: Option<&Value>,
        msg: &Value,
        ctx: &mut WriteBatchCtx,
    ) -> Result<()> {
        let assigned;
        let msg = match self.assign_conversation(tx, account, id, msg)? {
            Some(conversation) => {
                let mut m = msg.clone();
                m["conversation"] = json!(conversation);
                assigned = m;
                &assigned
            }
            None => msg,
        };
        // Read before the message leaves the index below.
        let kept_bloom = match old {
            Some(old) => self.reusable_bloom(tx, account, id, old, msg)?,
            None => None,
        };
        if let Some(old) = old {
            let meta_changed = [
                "folder",
                "isJunk",
                "junk",
                "notJunkOverride",
                "spamFlag",
                "exchangeScl",
                "authHeaders",
                "pathHints",
                "policyEvidenceVersion",
                "bimiSelector",
                "bimiSelectorDkimDomains",
                "bimiSelectorDkimSignatures",
                "multipleFrom",
                "toRecipients",
                "ccRecipients",
                "listId",
                "labels",
                "gmailLabels",
                "from",
            ]
            .iter()
            .any(|f| old.get(*f) != msg.get(*f));
            let junk_flag_changed = crate::pictures::is_junk_flag_list(old.get("flags"))
                != crate::pictures::is_junk_flag_list(msg.get("flags"));
            let html_link_changed = {
                let old_html = old
                    .get("pictureHtml")
                    .or_else(|| old.get("html"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let new_html = msg
                    .get("pictureHtml")
                    .or_else(|| msg.get("html"))
                    .and_then(Value::as_str)
                    .unwrap_or("");
                let sender = msg
                    .pointer("/from/emailAddress/address")
                    .and_then(Value::as_str)
                    .unwrap_or("");
                crate::pictures::link_mismatch_changed(old_html, new_html, sender)
            };
            if meta_changed || junk_flag_changed || html_link_changed {
                tx.queue_bimi_stamp(account, id);
            }
            if let Some((folder, tab, unread)) = self.unlist_inner(tx, account, id, old)? {
                let entry = ctx.tab_deltas.entry((account.to_owned(), folder, tab)).or_insert((0, 0));
                entry.0 -= 1;
                if unread {
                    entry.1 -= 1;
                }
            }
        }
        let group = self.group(tx, account, id, msg)?;
        let counted = tx.get_for_update(self.member_key(account, id, msg, &group), true)?.is_some();
        let tab_counted = tx.get_for_update(self.tab_key(account, id, msg), true)?.is_some();
        let (keys, mut brief) = self.listing(account, id, msg, &group);
        let meta = self.account_meta(ctx, account);
        let folder = val(msg, "/folder");
        let folder_is_junk = meta.is_junk_folder(&folder);
        let folder_is_own = meta.is_own_mail(&folder, &val(msg, "/from/emailAddress/address"));
        let (suspicious, verdict_known, authorship) = Self::classify_mail_policy(
            account,
            msg,
            folder_is_junk,
            folder_is_own,
            meta.receiving_provider,
            meta.trusted_auth_host.as_deref(),
            &meta.own_domain,
            meta.own_tenant.as_ref(),
            &meta.own_addresses,
        );
        if suspicious {
            brief["suspicious"] = json!(true);
        }
        if verdict_known {
            brief["verdictKnown"] = json!(true);
        }
        brief["authorship"] = json!(authorship.as_str());
        brief["policyClassified"] = json!(true);
        let encoded = self.pack(&brief);
        let brief_tag = crate::body_index::brief_fingerprint(&encoded);
        let summary_key = key(&["brief", account, id]);
        tx.put(&summary_key, encoded)?;
        tx.delete(key(&["unindexable", account, id]))?;
        for k in keys {
            tx.put(k, &summary_key)?;
        }
        // A size the server has not told yet is asked for after a sync.
        if meta.provider.as_deref() == Some("outlook") {
            let unsized_key = key(&["sizeless", account, id]);
            if brief["sized"] == false && !val(msg, "/remote").is_empty() {
                tx.put(unsized_key, b"")?;
            } else {
                tx.delete(unsized_key)?;
            }
        }
        let kept_bloom = kept_bloom.and_then(|bloom| crate::body_index::retag(bloom, brief_tag));
        let files = if kept_bloom.is_some() { None } else { self.indexed_file_text(tx, account, id, msg)? };
        let body_keys = self.body_search_keys(account, id, msg);
        if !body_keys.is_empty() {
            let bloom = kept_bloom.unwrap_or_else(|| {
                let base = crate::body_index::base_hmac(&self.search_key);
                crate::body_index::build_mail_bloom(&base, account, id, msg, files.as_deref(), brief_tag)
            });
            for k in body_keys {
                tx.put(k, &bloom)?;
            }
        }
        if !counted {
            self.count(tx, account, msg, &group, 1)?;
        }
        if !tab_counted {
            let entry = ctx
                .tab_deltas
                .entry((account.to_owned(), val(msg, "/folder"), crate::focused::classification_of(msg)))
                .or_insert((0, 0));
            entry.0 += 1;
            if msg["isRead"] != true {
                entry.1 += 1;
            }
        }
        // Track correspondents from Sent messages for IMAP Focused Inbox classification
        // (cached per batch; written in sorted key order in flush_batch_ctx).
        if self.account_meta(ctx, account).is_sent(&val(msg, "/folder")) {
            for field in ["toRecipients", "ccRecipients", "bccRecipients"] {
                for r in msg[field].as_array().into_iter().flatten() {
                    let raw = val(r, "/emailAddress/address");
                    if let Some(trusted) = crate::junk::RawSender::new(&raw).trust_key() {
                        let addr = trusted.as_str();
                        ctx.correspondents
                            .insert(key(&["correspondent", account, &self.correspondent_tag(addr)]));
                        if let Some((_, dom)) = addr.rsplit_once('@') {
                            if let Some((skel, ascii_reg)) = crate::lookalike::domain_skeleton_and_ascii(dom) {
                                ctx.correspondent_domains.insert(
                                    key(&["correspondent_dom", account, &self.correspondent_domain_tag(&skel)]),
                                    ascii_reg,
                                );
                            }
                        }
                    }
                }
            }
        }
        // This derived cache is local only. Discard it on a body replacement,
        // including partial provider patches and Proton draft invalidation.
        let strip_cache = msg.get("readerCache").is_some()
            && old.is_none_or(|previous| {
                previous["html"] != msg["html"]
                    || previous["pictureHtml"] != msg["pictureHtml"]
                    || previous["readerCache"] != msg["readerCache"]
            });
        let mut fresh;
        let msg = if strip_cache {
            fresh = msg.clone();
            fresh.as_object_mut().unwrap().remove("readerCache");
            &fresh
        } else {
            msg
        };
        if !ctx.skip_rule_touch {
            if let Some(old) = old.filter(|o| o["folder"] != msg["folder"]) {
                // The folder it left changed too, for a rule that keeps the latest.
                self.touch_for_rules(tx, account, id, &val(old, "/folder"))?;
            }
        }
        self.put_mail_record(tx, account, id, msg, ctx)?;
        Ok(())
    }
    /// A page of a folder's mail by page number (tests; the reader pages
    /// with cursors through `mail_from`).
    #[cfg(test)]
    pub fn mail(
        &self,
        account: &str,
        folder: &str,
        query: &str,
        page: usize,
        flagged: bool,
        label: bool,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        self.mail_tab(account, folder, query, page, flagged, label, None, cancelled)
    }
    /// Like [`Self::mail`], optionally filtered to a Focused Inbox tab
    /// (`Some("focused")` or `Some("other")`).
    #[cfg(test)]
    pub fn mail_tab(
        &self, account: &str, folder: &str, query: &str, page: usize, flagged: bool, label: bool,
        tab: Option<&str>, cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        self.mail_from(account, folder, query, Start::Page(page), flagged, label, tab, cancelled)
    }
    /// A page of a folder's mail, from a page number or, steadier while
    /// mail arrives, after the last row of the page before (`Start::After`).
    #[allow(clippy::too_many_arguments)]
    pub fn mail_from(
        &self,
        account: &str,
        folder: &str,
        query: &str,
        start: Start,
        flagged: bool,
        label: bool,
        tab: Option<&str>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        if !query.trim().is_empty() {
            let scope = if label {
                Scope::Label(folder.into())
            } else if flagged {
                Scope::Folder("@star".into())
            } else {
                Scope::Folder(folder.into())
            };
            return self.search_mail(account, &scope, &crate::search::parse(query)?, start, cancelled);
        }
        let tab = if flagged || label { None } else { tab.and_then(crate::focused::normalize) };
        let snapshot = self.db.snapshot();
        let indexed = tab.is_some() && snapshot.get(key(&["settings", "focused-index"]))?.is_some();
        let prefix = match tab {
            Some(t) if indexed => key(&["tablist", account, folder, t]),
            _ => key(&[
                if label { "label" } else { "list" },
                account,
                if flagged { "@star" } else { folder },
            ]),
        };
        let mut out = vec![];
        let (begin, mut skip, after) = match start {
            Start::Page(page) => (prefix.clone(), page.saturating_mul(PAGE), None),
            Start::After(cursor) => ([prefix.clone(), cursor.0.clone()].concat(), 0, Some(cursor)),
        };
        let mut bounds = ReadOptions::default();
        bounds.set_iterate_lower_bound(begin.clone());
        if let Some(end) = prefix_end(&prefix) {
            bounds.set_iterate_upper_bound(end);
        }
        for hit in snapshot.iterator_opt(IteratorMode::From(&begin, Direction::Forward), bounds) {
            if cancelled() {
                break;
            }
            let (k, ptr) = hit?;
            // Before migration, only matching rows count toward a skipped page.
            if skip > 0 && (tab.is_none() || indexed) {
                skip -= 1;
                continue;
            }
            let tail = tail(&k);
            if after.is_some_and(|c| tail.as_slice() <= c.0.as_slice()) {
                continue;
            }
            let Some(bytes) = snapshot.get(ptr)? else {
                continue;
            };
            let v = self.unpack(&bytes)?;
            let mut entry = Self::entry(&v);
            if tab.is_some_and(|t| t != entry.tab) {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            if flagged || label || folder == "@star" || matches!(folder, "5" | "10" | "7" | "8") {
                entry.folder = val(&v, "/folder");
                if entry.folder.is_empty() {
                    if let Some(raw) = snapshot.get(Self::record_key(account, "Mail", &entry.id))? {
                        if let Ok(m) = self.unpack(&raw) {
                            entry.folder = val(&m, "/folder");
                        }
                    }
                }
            }
            entry.categories = self.brief_categories(&snapshot, account, &v)?;
            entry.cursor = Some(Cursor(tail));
            out.push(entry);
            if out.len() > PAGE {
                break;
            }
        }
        Ok(out)
    }
    /// A mail list row from a message's summary.
    fn entry(v: &Value) -> Entry {
        let raw_date = val(v, "/date");
        Entry {
            id: val(v, "/id"),
            title: val(v, "/title"),
            subtitle: val(v, "/sender"),
            meta: raw_date.chars().take(10).collect(),
            received: raw_date,
            unread: v["read"] != true,
            flagged: v["flagged"] == true,
            pinned: v["pinned"] == true,
            attach: v["attach"] == true,
            importance: crate::list_sort::parse_importance(&val(v, "/importance")),
            size: v["size"].as_u64().unwrap_or(0),
            to: val(v, "/to"),
            preview: mail_preview(v),
            address: val(v, "/address"),
            sender_name: val(v, "/sender"),
            tab: crate::focused::normalize(&val(v, "/tab")).unwrap_or(crate::focused::FOCUSED).to_owned(),
            suspicious: v["suspicious"] == true,
            verdict_known: v["verdictKnown"] == true,
            authorship: crate::avatar::AuthorshipVerdict::parse(&val(v, "/authorship")),
            ..Default::default()
        }
    }
    /// Like [`Self::mail_from`], applying any [`crate::list_sort::MailSort`].
    /// Default `(Date, Desc)` delegates directly to the cursor-indexed fast path.
    /// `(Date, Asc)` walks pinned messages from the front and unpinned messages
    /// in reverse index order in O(PAGE). Other fields sort bounded folder
    /// summaries in memory using `compare_entries`.
    #[allow(clippy::too_many_arguments)]
    pub fn mail_sorted(
        &self,
        account: &str,
        folder: &str,
        query: &str,
        start: Start,
        page: usize,
        flagged: bool,
        label: bool,
        tab: Option<&str>,
        sort: crate::list_sort::MailSort,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        if sort.is_default() {
            return self.mail_from(account, folder, query, start, flagged, label, tab, cancelled);
        }
        if !query.trim().is_empty() {
            let scope = if label {
                Scope::Label(folder.into())
            } else if flagged {
                Scope::Folder("@star".into())
            } else {
                Scope::Folder(folder.into())
            };
            return Ok(self
                .search_mail_sorted(account, &scope, &crate::search::parse(query)?, start, page, sort, cancelled)?
                .0);
        }
        let tab = if flagged || label { None } else { tab.and_then(crate::focused::normalize) };
        let snapshot = self.db.snapshot();
        let indexed = tab.is_some() && snapshot.get(key(&["settings", "focused-index"]))?.is_some();
        let prefix = match tab {
            Some(t) if indexed => key(&["tablist", account, folder, t]),
            _ => key(&[
                if label { "label" } else { "list" },
                account,
                if flagged { "@star" } else { folder },
            ]),
        };
        let need_folder = flagged || label || folder == "@star" || matches!(folder, "5" | "10" | "7" | "8");
        let load_entry = |ptr: &[u8]| -> Result<Option<Entry>> {
            let Some(bytes) = snapshot.get(ptr)? else {
                return Ok(None);
            };
            let v = self.unpack(&bytes)?;
            let mut entry = Self::entry(&v);
            if tab.is_some_and(|t| t != entry.tab) {
                return Ok(None);
            }
            if need_folder {
                entry.folder = val(&v, "/folder");
                if entry.folder.is_empty() {
                    if let Some(raw) = snapshot.get(Self::record_key(account, "Mail", &entry.id))? {
                        if let Ok(m) = self.unpack(&raw) {
                            entry.folder = val(&m, "/folder");
                        }
                    }
                }
            }
            entry.categories = self.brief_categories(&snapshot, account, &v)?;
            Ok(Some(entry))
        };
        // Fast path for Date ascending: pinned items sit at the start of the
        // index (sort_key first byte < 'c'), unpinned sit at the end in newest-first
        // order, so reverse iteration yields oldest-first in O(PAGE) time.
        if sort.field == crate::list_sort::SortField::Date && sort.dir == crate::list_sort::SortDir::Asc {
            let mut pinned = Vec::new();
            let mut p_bounds = ReadOptions::default();
            p_bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            for hit in snapshot.iterator_opt(IteratorMode::Start, p_bounds) {
                if cancelled() {
                    return Ok(vec![]);
                }
                let (k, ptr) = hit?;
                let parts = split_key(&k);
                let sort_part = parts.get(parts.len().saturating_sub(2)).copied().unwrap_or(&[]);
                if sort_part.first().is_none_or(|b| *b >= b'c') {
                    break;
                }
                if let Some(entry) = load_entry(&ptr)? {
                    if entry.pinned {
                        pinned.push(entry);
                    }
                }
            }
            pinned.sort_by(|a, b| crate::list_sort::compare_entries(a, b, sort));
            let skip = page.saturating_mul(PAGE);
            let mut out = Vec::new();
            let mut skipped = 0usize;
            for entry in pinned {
                if skipped < skip {
                    skipped += 1;
                    continue;
                }
                out.push(entry);
                if out.len() > PAGE {
                    return Ok(out);
                }
            }
            let mut r_bounds = ReadOptions::default();
            r_bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            for hit in snapshot.iterator_opt(IteratorMode::End, r_bounds) {
                if cancelled() {
                    return Ok(vec![]);
                }
                let (_, ptr) = hit?;
                let Some(entry) = load_entry(&ptr)? else {
                    continue;
                };
                if entry.pinned {
                    continue;
                }
                if skipped < skip {
                    skipped += 1;
                    continue;
                }
                out.push(entry);
                if out.len() > PAGE {
                    break;
                }
            }
            return Ok(out);
        }
        // Full-folder compact sort (no artificial row cap): extract only compact
        // sort keys across every message in the folder, select the requested page
        // in O(N), and hydrate full `Entry` structs only for the `PAGE + 1` winners.
        let need_cats = sort.field == crate::list_sort::SortField::Category;
        let mut keys: Vec<(CompactSortKey, Box<[u8]>)> = Vec::new();
        let mut bounds = ReadOptions::default();
        bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
            if cancelled() {
                return Ok(vec![]);
            }
            let (_, ptr) = hit?;
            let Some(bytes) = snapshot.get(&ptr)? else {
                continue;
            };
            let b: SortBrief = self.unpack_as(&bytes)?;
            let member_tab = crate::focused::normalize(&b.tab).unwrap_or(crate::focused::FOCUSED);
            if tab.is_some_and(|t| t != member_tab) {
                continue;
            }
            let first_cat = if need_cats {
                self.first_brief_category_name(&snapshot, account, &b.categories)?
            } else {
                String::new()
            };
            keys.push((CompactSortKey::from_brief(&b, sort.field, first_cat), ptr));
        }
        let skip = page.saturating_mul(PAGE);
        let winners = select_sorted_page(&mut keys, skip, PAGE + 1, sort, |x| &x.0);
        let mut out = Vec::with_capacity(winners.len());
        for (_, ptr) in winners {
            if cancelled() {
                return Ok(vec![]);
            }
            if let Some(entry) = load_entry(&ptr)? {
                out.push(entry);
            }
        }
        Ok(out)
    }
    /// Hydrates a single conversation summary (and its children when `tag == expanded`)
    /// from its `conv` index, matching [`Self::conversations_tab`].
    #[allow(clippy::too_many_arguments)]
    fn hydrate_conversation(
        &self,
        snapshot: &rocksdb::SnapshotWithThreadMode<'_, rocksdb::TransactionDB>,
        account: &str,
        folder: &str,
        tag: &str,
        lead_pinned: bool,
        tab: Option<&str>,
        use_tab_index: bool,
        expanded: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Option<(Entry, Vec<Entry>)>> {
        let (total, unread) = counts(snapshot.get(key(&["convstat", account, folder, tag]))?);
        let members = key(&["conv", account, folder, tag]);
        let mut bounds = ReadOptions::default();
        bounds.set_iterate_range(rocksdb::PrefixRange(members.as_slice()));
        let (mut row, mut children, mut senders, mut ids) =
            (None::<Entry>, vec![], Vec::<String>::new(), vec![]);
        let mut sender_addrs = std::collections::HashSet::<String>::new();
        let mut incomplete_sender_set = false;
        let mut tab_unread = false;
        for member in snapshot.iterator_opt(IteratorMode::Start, bounds) {
            if cancelled() {
                return Ok(None);
            }
            let (k, summary) = member?;
            let parts = split_key(&k);
            let Some(id_bytes) = parts.get(5) else {
                continue;
            };
            let id_str = String::from_utf8_lossy(id_bytes).into_owned();
            if let Some(t) = tab {
                if ids.len() >= MEMBERS_READ && use_tab_index {
                    let sort = parts.get(4).map(|p| String::from_utf8_lossy(p)).unwrap_or_default();
                    if snapshot.get(key(&["tablist", account, folder, t, &sort, &id_str]))?.is_some() {
                        ids.push(id_str);
                        incomplete_sender_set = true;
                        if !tab_unread && (total == 0 || unread > 0) {
                            if let Some(bytes) = snapshot.get(summary)? {
                                let v = self.unpack(&bytes)?;
                                tab_unread |= v["read"] != true;
                            }
                        }
                        continue;
                    }
                    if snapshot.get(key(&["list", account, folder, &sort, &id_str]))?.is_some() {
                        continue;
                    }
                }
                let Some(bytes) = snapshot.get(summary)? else {
                    incomplete_sender_set = true;
                    continue;
                };
                let v = self.unpack(&bytes)?;
                let member_tab = crate::focused::normalize(&val(&v, "/tab")).unwrap_or(crate::focused::FOCUSED);
                if member_tab != t {
                    continue;
                }
                ids.push(id_str);
                tab_unread |= v["read"] != true;
                if ids.len() > MEMBERS_READ {
                    incomplete_sender_set = true;
                    continue;
                }
                let sender = val(&v, "/sender");
                if !sender.is_empty() && !senders.contains(&sender) {
                    senders.push(sender.clone());
                }
                let raw_addr = val(&v, "/address");
                if let Some(norm) = crate::junk::normalize_address(&raw_addr) {
                    sender_addrs.insert(norm);
                } else {
                    incomplete_sender_set = true;
                }
                let raw_date = val(&v, "/date");
                let entry = Entry {
                    id: val(&v, "/id"),
                    title: val(&v, "/title"),
                    subtitle: sender.clone(),
                    meta: raw_date.chars().take(10).collect(),
                    received: raw_date,
                    unread: v["read"] != true,
                    flagged: v["flagged"] == true,
                    pinned: v["pinned"] == true,
                    attach: v["attach"] == true,
                    importance: crate::list_sort::parse_importance(&val(&v, "/importance")),
                    size: v["size"].as_u64().unwrap_or(0),
                    to: val(&v, "/to"),
                    preview: mail_preview(&v),
                    conversation: tag.to_owned(),
                    count: 1,
                    child: true,
                    members: vec![],
                    address: raw_addr,
                    sender_name: sender,
                    categories: self.brief_categories(snapshot, account, &v)?,
                    tab: member_tab.to_owned(),
                    folder: if matches!(folder, "5" | "10" | "7" | "8") { val(&v, "/folder") } else { String::new() },
                    suspicious: v["suspicious"] == true,
                    verdict_known: v["verdictKnown"] == true,
                    authorship: crate::avatar::AuthorshipVerdict::parse(&val(&v, "/authorship")),
                    ..Default::default()
                };
                match &mut row {
                    None => row = Some(Entry { child: false, ..entry.clone() }),
                    Some(r) => {
                        r.unread |= entry.unread;
                        r.flagged |= entry.flagged;
                        r.pinned |= entry.pinned;
                        r.attach |= entry.attach;
                        r.importance = r.importance.max(entry.importance);
                        r.size = r.size.saturating_add(entry.size);
                        r.suspicious |= entry.suspicious;
                        r.verdict_known &= entry.verdict_known;
                        r.authorship = r.authorship.merge_conservative(entry.authorship);
                        for c in &entry.categories {
                            if !r.categories.iter().any(|seen| crate::categories::same_name(seen, c)) {
                                r.categories.push(c.clone());
                            }
                        }
                    }
                }
                children.push(entry);
            } else {
                ids.push(id_str);
                if ids.len() > MEMBERS_READ {
                    incomplete_sender_set = true;
                    continue;
                }
                let Some(bytes) = snapshot.get(summary)? else {
                    incomplete_sender_set = true;
                    continue;
                };
                let v = self.unpack(&bytes)?;
                let sender = val(&v, "/sender");
                if !sender.is_empty() && !senders.contains(&sender) {
                    senders.push(sender.clone());
                }
                let raw_addr = val(&v, "/address");
                if let Some(norm) = crate::junk::normalize_address(&raw_addr) {
                    sender_addrs.insert(norm);
                } else {
                    incomplete_sender_set = true;
                }
                let member_tab = crate::focused::normalize(&val(&v, "/tab")).unwrap_or(crate::focused::FOCUSED);
                let raw_date = val(&v, "/date");
                let entry = Entry {
                    id: val(&v, "/id"),
                    title: val(&v, "/title"),
                    subtitle: sender.clone(),
                    meta: raw_date.chars().take(10).collect(),
                    received: raw_date,
                    unread: v["read"] != true,
                    flagged: v["flagged"] == true,
                    pinned: v["pinned"] == true,
                    attach: v["attach"] == true,
                    importance: crate::list_sort::parse_importance(&val(&v, "/importance")),
                    size: v["size"].as_u64().unwrap_or(0),
                    to: val(&v, "/to"),
                    preview: mail_preview(&v),
                    conversation: tag.to_owned(),
                    count: 1,
                    child: true,
                    members: vec![],
                    address: raw_addr,
                    sender_name: sender,
                    categories: self.brief_categories(snapshot, account, &v)?,
                    tab: member_tab.to_owned(),
                    folder: if matches!(folder, "5" | "10" | "7" | "8") { val(&v, "/folder") } else { String::new() },
                    suspicious: v["suspicious"] == true,
                    verdict_known: v["verdictKnown"] == true,
                    authorship: crate::avatar::AuthorshipVerdict::parse(&val(&v, "/authorship")),
                    ..Default::default()
                };
                match &mut row {
                    None => row = Some(Entry { child: false, ..entry.clone() }),
                    Some(r) => {
                        r.unread |= entry.unread;
                        r.flagged |= entry.flagged;
                        r.pinned |= entry.pinned;
                        r.attach |= entry.attach;
                        r.importance = r.importance.max(entry.importance);
                        r.size = r.size.saturating_add(entry.size);
                        r.suspicious |= entry.suspicious;
                        r.verdict_known &= entry.verdict_known;
                        r.authorship = r.authorship.merge_conservative(entry.authorship);
                        for c in &entry.categories {
                            if !r.categories.iter().any(|seen| crate::categories::same_name(seen, c)) {
                                r.categories.push(c.clone());
                            }
                        }
                    }
                }
                children.push(entry);
            }
        }
        let Some(mut row) = row else { return Ok(None) };
        if tab.is_some() {
            row.count = ids.len();
            row.unread = tab_unread;
        } else {
            row.count = if total > 0 { total as usize } else { ids.len() };
            row.unread = if total > 0 { unread > 0 } else { row.unread };
        }
        if tab.is_none() || use_tab_index {
            row.pinned |= lead_pinned;
        }
        row.members = ids;
        if row.count > MEMBERS_READ {
            incomplete_sender_set = true;
        }
        row.mixed_senders = sender_addrs.len() > 1 || (row.count > 1 && incomplete_sender_set);
        if senders.len() > 1 {
            let mut names = senders.iter().take(3).cloned().collect::<Vec<_>>().join("; ");
            if senders.len() > 3 {
                names.push_str("; …");
            }
            row.subtitle = names;
        }
        let expand_children = if children.len() > 1 && tag == expanded {
            children
        } else {
            vec![]
        };
        Ok(Some((row, expand_children)))
    }
    /// Like [`Self::conversations_tab`], applying any [`crate::list_sort::MailSort`]
    /// across the entire folder in a single cancellable pass (zero conversation cap)
    /// and hydrating only the `PAGE + 1` conversations shown on `page`.
    #[allow(clippy::too_many_arguments)]
    pub fn conversations_sorted(
        &self,
        account: &str,
        folder: &str,
        page: usize,
        expanded: &str,
        tab: Option<&str>,
        sort: crate::list_sort::MailSort,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        if sort.is_default() {
            return self.conversations_tab(account, folder, page, expanded, tab, cancelled);
        }
        let tab = tab.and_then(crate::focused::normalize);
        let snapshot = self.db.snapshot();
        let use_tab_index = tab.is_some() && snapshot.get(key(&["settings", "focused-index"]))?.is_some();
        let prefix = match (tab, use_tab_index) {
            (Some(t), true) => key(&["tabthread", account, folder, t]),
            _ => key(&["thread", account, folder]),
        };
        let tag_index = if use_tab_index { 5 } else { 4 };
        let mut bounds = ReadOptions::default();
        bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));

        let skip = page.saturating_mul(PAGE);
        // Zero-decrypt fast path for Date ascending when the tab index covers the folder:
        // the `thread`/`tabthread` key itself carries each conversation's newest sort key
        // and pin bit, so we select the `PAGE + 1` conversation tags before reading any brief.
        if sort.field == crate::list_sort::SortField::Date
            && sort.dir == crate::list_sort::SortDir::Asc
            && (tab.is_none() || use_tab_index)
        {
            let mut seen = std::collections::HashSet::<String>::new();
            let mut convs: Vec<(bool, Vec<u8>, String)> = Vec::new();
            for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
                if cancelled() {
                    return Ok(vec![]);
                }
                let (k, _) = hit?;
                let parts = split_key(&k);
                let Some(tag_b) = parts.get(tag_index) else {
                    continue;
                };
                let tag = String::from_utf8_lossy(tag_b).into_owned();
                if !seen.insert(tag.clone()) {
                    continue;
                }
                let sort_part = parts.get(tag_index - 1).copied().unwrap_or(&[]);
                let lead_pinned = sort_part.first().is_some_and(|b| *b < b'c');
                convs.push((lead_pinned, sort_part.to_vec(), tag));
            }
            // Pinned first; within each group, larger inverted sort key = older first!
            let cmp = |a: &(bool, Vec<u8>, String), b: &(bool, Vec<u8>, String)| {
                b.0.cmp(&a.0)
                    .then_with(|| b.1.cmp(&a.1))
                    .then_with(|| b.2.cmp(&a.2))
            };
            let end = (skip + PAGE + 1).min(convs.len());
            if skip >= convs.len() {
                return Ok(vec![]);
            }
            if end > 0 {
                convs.select_nth_unstable_by(end - 1, cmp);
            }
            if skip > 0 {
                convs[..end].select_nth_unstable_by(skip, cmp);
            }
            convs[skip..end].sort_by(cmp);
            let mut out = Vec::new();
            for (lead_pinned, _, tag) in convs.into_iter().skip(skip).take(PAGE + 1) {
                if cancelled() {
                    return Ok(vec![]);
                }
                if let Some((row, children)) = self.hydrate_conversation(
                    &snapshot,
                    account,
                    folder,
                    &tag,
                    lead_pinned,
                    tab,
                    use_tab_index,
                    expanded,
                    cancelled,
                )? {
                    out.push(row);
                    out.extend(children);
                }
            }
            return Ok(out);
        }

        // Single-pass full-folder conversation key aggregation (no 2,000 cap).
        let need_cats = sort.field == crate::list_sort::SortField::Category;
        let mut by_tag: std::collections::HashMap<String, usize> = std::collections::HashMap::new();
        let mut convs: Vec<(CompactSortKey, String, bool)> = Vec::new();
        for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
            if cancelled() {
                return Ok(vec![]);
            }
            let (k, ptr) = hit?;
            let parts = split_key(&k);
            let Some(tag_b) = parts.get(tag_index) else {
                continue;
            };
            let tag = String::from_utf8_lossy(tag_b).into_owned();
            let sort_part = parts.get(tag_index - 1).copied().unwrap_or(&[]);
            let lead_pinned = (tab.is_none() || use_tab_index)
                && sort_part.first().is_some_and(|b| *b < b'c');
            let Some(bytes) = snapshot.get(&ptr)? else {
                continue;
            };
            let b: SortBrief = self.unpack_as(&bytes)?;
            let member_tab = crate::focused::normalize(&b.tab).unwrap_or(crate::focused::FOCUSED);
            if tab.is_some_and(|t| t != member_tab) {
                continue;
            }
            if let Some(&idx) = by_tag.get(&tag) {
                let (ck, _, lp) = &mut convs[idx];
                *lp |= lead_pinned;
                ck.pinned |= b.pinned || lead_pinned;
                match sort.field {
                    crate::list_sort::SortField::Size => {
                        ck.num = ck.num.saturating_add(b.size as i64);
                    }
                    crate::list_sort::SortField::Importance => {
                        ck.num = ck.num.max(crate::list_sort::parse_importance(&b.importance) as i64);
                    }
                    crate::list_sort::SortField::Flagged => {
                        ck.num |= i64::from(b.flagged);
                    }
                    crate::list_sort::SortField::Attachments => {
                        ck.num |= i64::from(b.attach);
                    }
                    crate::list_sort::SortField::Read => {
                        ck.num |= i64::from(!b.read);
                    }
                    crate::list_sort::SortField::Category if ck.text.is_empty() => {
                        let first_cat = self.first_brief_category_name(&snapshot, account, &b.categories)?;
                        if !first_cat.is_empty() {
                            ck.text = crate::search::normalize(first_cat.trim());
                        }
                    }
                    _ => {}
                }
            } else {
                let first_cat = if need_cats {
                    self.first_brief_category_name(&snapshot, account, &b.categories)?
                } else {
                    String::new()
                };
                let mut ck = CompactSortKey::from_brief(&b, sort.field, first_cat);
                ck.pinned |= lead_pinned;
                let idx = convs.len();
                by_tag.insert(tag.clone(), idx);
                convs.push((ck, tag, lead_pinned));
            }
        }
        let winners = select_sorted_page(&mut convs, skip, PAGE + 1, sort, |x| &x.0);
        let mut out = Vec::new();
        for (_, tag, lead_pinned) in winners {
            if cancelled() {
                return Ok(vec![]);
            }
            if let Some((row, children)) = self.hydrate_conversation(
                &snapshot,
                account,
                folder,
                &tag,
                lead_pinned,
                tab,
                use_tab_index,
                expanded,
                cancelled,
            )? {
                out.push(row);
                out.extend(children);
            }
        }
        Ok(out)
    }
    /// Like [`Self::search_mail_checked`], applying any [`crate::list_sort::MailSort`]
    /// across EVERY matching message (no 2,000-result cap) in a single cancellable pass.
    #[allow(clippy::too_many_arguments)]
    pub fn search_mail_sorted<'c>(
        &self,
        account: &str,
        scope: &Scope,
        filter: &crate::search::Filter,
        start: impl Into<Start<'c>>,
        page: usize,
        sort: crate::list_sort::MailSort,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Vec<Entry>, Missing)> {
        if sort.is_default() {
            return self.search_mail_impl(account, scope, filter, start.into(), None, cancelled);
        }
        self.search_mail_impl(account, scope, filter, Start::Page(0), Some((page, sort)), cancelled)
    }
    /// Resolves only the first visible category name for `SortField::Category` without
    /// unpacking a full `serde_json::Value`.
    fn first_brief_category_name(
        &self,
        snapshot: &rocksdb::SnapshotWithThreadMode<'_, rocksdb::TransactionDB>,
        account: &str,
        brief_cats: &[String],
    ) -> Result<String> {
        let mut names: Vec<String> = brief_cats.to_vec();
        if let Some(raw) = snapshot.get(key(&["categories", account]))? {
            if let Ok(cats) = serde_json::from_value::<Vec<crate::categories::Category>>(self.unpack(&raw)?) {
                let mut filtered = Vec::new();
                for name in names {
                    if cats.iter().any(|c| crate::categories::same_name(&c.name, &name)) {
                        filtered.push(name);
                    }
                }
                names = filtered;
            }
        }
        Ok(names.into_iter().next().unwrap_or_default())
    }
    /// The account's mail folders that hold messages, found by skipping
    /// from one folder's list entries to the next: a seek per folder.
    fn mail_folders(&self, account: &str, cancelled: &dyn Fn() -> bool) -> Result<Vec<String>> {
        let base = key(&["list", account]);
        let Some(end) = prefix_end(&base) else { return Ok(vec![]) };
        let (mut out, mut at) = (vec![], base.clone());
        loop {
            if cancelled() {
                return Ok(out);
            }
            let mut opts = ReadOptions::default();
            opts.set_iterate_lower_bound(base.clone());
            opts.set_iterate_upper_bound(end.clone());
            let Some(row) = self.db.iterator_opt(IteratorMode::From(&at, Direction::Forward), opts).next() else {
                return Ok(out);
            };
            let k = row?.0;
            let folder = split_key(&k).get(2).map(|f| String::from_utf8_lossy(f).into_owned()).ok_or("Bad list entry")?;
            match prefix_end(&key(&["list", account, &folder])) {
                Some(next) => at = next,
                None => return Ok(out),
            }
            if folder != "@star" {
                out.push(folder);
            }
        }
    }
    fn candidates_in_counted(
        &self,
        ns: &str,
        account: &str,
        folder: &str,
        tokens: &BTreeSet<String>,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<(Vec<u8>, usize)> {
        let mut best = key(&["list", account, folder]);
        let mut smallest = usize::MAX;
        // When every part of the text is in many messages, count further: the
        // rarest part may still be in far fewer than the one counted first.
        for cap in [16, 1024] {
            smallest = usize::MAX;
            for token in tokens.iter().take(128) {
                if cancelled() {
                    return None;
                }
                let prefix = key(&[ns, account, folder, token]);
                let n = self.rows(prefix.clone()).take(smallest.min(cap)).count();
                if n < smallest {
                    smallest = n;
                    best = prefix;
                }
                if n == 0 {
                    break;
                }
            }
            if smallest < cap {
                break;
            }
        }
        Some((best, smallest))
    }
    /// The index sources to read for a search of one folder: picks the narrowest
    /// index path across `search2` (`from:`, `subject:`, free words) and compact
    /// per-message Bloom records in `searchb` (`body:` and free words).
    /// Multi-word queries where one word is in the subject and another is in the
    /// body always match because each free word probes the union of `search2`
    /// and `searchb`. Returns `None` once `cancelled`.
    fn candidates_for_filter(
        &self,
        account: &str,
        folder: &str,
        filter: &crate::search::Filter,
        legacy_tokens: &BTreeSet<String>,
        cancelled: &dyn Fn() -> bool,
    ) -> Option<Vec<CandidateSource>> {
        let mut best_header: Option<(Vec<u8>, usize)> = None;
        for term in filter.from.iter().chain(&filter.subject) {
            let toks = self.tokens(term);
            if toks.is_empty() {
                continue;
            }
            let (p, n) = self.candidates_in_counted("search2", account, folder, &toks, cancelled)?;
            if best_header.as_ref().is_none_or(|(_, cur)| n < *cur) {
                best_header = Some((p, n));
            }
            if n == 0 {
                break;
            }
        }
        let mut out: Vec<CandidateSource> = Vec::new();
        // If `from:` or `subject:` already gives an empty or small posting list (< 16),
        // `search2` alone beats scanning `searchb` Bloom filters.
        if let Some((p, n)) = &best_header {
            if *n < 16 {
                out.push(CandidateSource::Prefix(p.clone()));
            }
        }
        if out.is_empty() && !filter.body.is_empty() {
            // Every `body:` term MUST appear in the body: combine all their trigrams
            // into a single Bloom check so false positives stay near zero.
            let mut body_tris = Vec::new();
            for term in &filter.body {
                for tri in crate::body_index::query_trigrams(term) {
                    if !body_tris.contains(&tri) {
                        body_tris.push(tri);
                    }
                }
            }
            if !body_tris.is_empty() {
                out.push(CandidateSource::BodyBloom {
                    prefix: key(&["searchb", account, folder]),
                    trigrams: body_tris,
                });
            }
        }
        if out.is_empty() && !filter.words.is_empty() {
            // Pick the free word with the smallest `search2` posting count (breaking ties
            // by most trigrams so the Bloom filter has the lowest false-positive rate).
            let mut best_word: Option<(Vec<u8>, usize, Vec<String>, Vec<String>)> = None;
            for term in &filter.words {
                let tris = crate::body_index::query_trigrams(term);
                // The word may be written otherwise in the text of files.
                let form = crate::search::in_files(term);
                let in_files = if form == *term { vec![] } else { crate::body_index::query_trigrams(&form) };
                if tris.is_empty() || form != *term && in_files.is_empty() {
                    continue;
                }
                let toks = self.tokens(term);
                let (p2, n2) = self.candidates_in_counted("search2", account, folder, &toks, cancelled)?;
                let better = match &best_word {
                    None => true,
                    Some((_, cur_n, cur_tris, _)) => {
                        n2 < *cur_n || (n2 == *cur_n && tris.len() > cur_tris.len())
                    }
                };
                if better {
                    best_word = Some((p2, n2, tris, in_files));
                }
            }
            if let Some((p2, n2, tris, in_files)) = best_word {
                if n2 > 0 {
                    out.push(CandidateSource::Prefix(p2));
                }
                out.push(CandidateSource::BodyBloom {
                    prefix: key(&["searchb", account, folder]),
                    trigrams: tris,
                });
                if !in_files.is_empty() {
                    out.push(CandidateSource::BodyBloom {
                        prefix: key(&["searchb", account, folder]),
                        trigrams: in_files,
                    });
                }
            }
        }
        if out.is_empty() {
            if let Some((p, _)) = best_header {
                out.push(CandidateSource::Prefix(p));
            } else if let Some(group) = filter.any.first() {
                // Either of several: what each of them could be.
                for one in group {
                    let mut tokens = BTreeSet::new();
                    for term in one.legacy_indexed_terms() {
                        tokens.extend(self.legacy_tokens(term));
                    }
                    out.extend(self.candidates_for_filter(account, folder, one, &tokens, cancelled)?);
                }
            } else {
                out.push(CandidateSource::Prefix(key(&["list", account, folder])));
            }
        }
        if !self.search_v2_ready.load(Ordering::Acquire)
            && !legacy_tokens.is_empty()
            && self.rows(key(&["search", account, folder])).next().is_some()
        {
            let (p, _) = self.candidates_in_counted("search", account, folder, legacy_tokens, cancelled)?;
            out.push(CandidateSource::Prefix(p));
        }
        Some(out)
    }
    /// Mail matching a parsed search, newest first, a page of `PAGE` (and one
    /// more, to tell there is a next page) at a time, from a page number or
    /// after a row's cursor.
    pub fn search_mail<'c>(
        &self,
        account: &str,
        scope: &Scope,
        filter: &crate::search::Filter,
        start: impl Into<Start<'c>>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        Ok(self.search_mail_checked(account, scope, filter, start, cancelled)?.0)
    }
    /// Like [`Self::search_mail`], also returning whether a bounded unmigrated
    /// remainder scan during search-v2 backfill stopped early before reaching
    /// the end of the account's unmigrated summaries (`true` = results may be
    /// incomplete while indexing). Runs on the reader worker, never the UI thread.
    pub fn search_mail_checked<'c>(
        &self,
        account: &str,
        scope: &Scope,
        filter: &crate::search::Filter,
        start: impl Into<Start<'c>>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Vec<Entry>, bool)> {
        let (rows, missing) = self.search_mail_impl(account, scope, filter, start.into(), None, cancelled)?;
        Ok((rows, missing.indexing))
    }
    fn search_mail_impl<'c>(
        &self,
        account: &str,
        scope: &Scope,
        filter: &crate::search::Filter,
        start: Start<'c>,
        sorted: Option<(usize, crate::list_sort::MailSort)>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(Vec<Entry>, Missing)> {
        use std::{cmp::Reverse, collections::BinaryHeap};
        let mut resolved;
        let filter = if filter.asks_for_conversation() {
            resolved = filter.clone();
            self.resolve_conversations(account, &mut resolved, cancelled)?;
            &resolved
        } else {
            filter
        };
        let mine;
        let filter = if filter.asks_for_me() && filter.own.is_empty() {
            let own: Vec<String> = self.own_addresses(account)?.iter().map(|a| crate::search::normalize(a)).collect();
            let mut asked = filter.clone();
            asked.sent_from(&own);
            mine = asked;
            &mine
        } else {
            filter
        };
        // Summaries of an earlier version do not say that a size is a guess.
        let guesses = filter.asks_for_size() && self.try_config(account)?.is_some_and(|c| c["provider"] == "outlook");
        let v2_ready = self.search_v2_ready.load(Ordering::Acquire);
        let body_ready = self.search_body_ready.load(Ordering::Acquire);
        let mut legacy_tokens = BTreeSet::new();
        if !v2_ready {
            for term in filter.legacy_indexed_terms() {
                legacy_tokens.extend(self.legacy_tokens(term));
            }
        }
        let mut sources: Vec<CandidateSource> = vec![];
        match scope {
            Scope::Label(_) | Scope::Labels(_) => {
                for label in scope.labels().unwrap_or_default() {
                    sources.push(CandidateSource::Prefix(key(&["label", account, label])));
                }
            }
            Scope::Folder(f) if f == "@star" => {
                sources.push(CandidateSource::Prefix(key(&["list", account, "@star"])));
            }
            Scope::All if filter.flagged => {
                sources.push(CandidateSource::Prefix(key(&["list", account, "@star"])));
            }
            Scope::Folder(f) => match self.candidates_for_filter(account, f, filter, &legacy_tokens, cancelled) {
                Some(ps) => sources.extend(ps),
                None => return Ok((vec![], Missing::default())),
            },
            Scope::All | Scope::Folders(_) => {
                let folders = match scope {
                    Scope::Folders(fs) => fs.clone(),
                    _ => self.mail_folders(account, cancelled)?,
                };
                for f in folders {
                    match self.candidates_for_filter(account, &f, filter, &legacy_tokens, cancelled) {
                        Some(ps) => sources.extend(ps),
                        None => return Ok((vec![], Missing::default())),
                    }
                }
            }
        }
        if cancelled() {
            return Ok((vec![], Missing::default()));
        }
        // The first instant of each day in this computer's time zone.
        let zone = crate::zones::local();
        let day = |d: chrono::NaiveDate| crate::zones::day_start(&zone, d);
        let (from, until) = (filter.after.and_then(day), filter.before.and_then(day));
        let (skip, after) = match start {
            Start::Page(page) => (page * PAGE, None),
            Start::After(cursor) => (0, Some(cursor.0.as_slice())),
        };
        let snapshot = self.db.snapshot();
        let base_hmac = crate::body_index::base_hmac(&self.search_key);
        type Row = std::result::Result<(Box<[u8]>, Box<[u8]>), rocksdb::Error>;
        let mut runs: Vec<(Box<dyn Iterator<Item = Row> + '_>, Option<(Box<[u8]>, Box<[u8]>)>)> = vec![];
        // Woken messages sort by their wake, newer than their date, so a
        // `before:` bound starts past them: they are read from the few
        // `woke` keys instead, and `matches` judges them by their date.
        let mut woken: Vec<(Vec<u8>, Vec<u8>)> = vec![];
        if let Some(b) = until.filter(|b| *b > 0) {
            let bound = sort_key(b - 1);
            let prefix = key(&["woke", account]);
            let mut opts = ReadOptions::default();
            if let Some(end) = prefix_end(&prefix) {
                opts.set_iterate_upper_bound(end);
            }
            for row in snapshot.iterator_opt(IteratorMode::From(&prefix, Direction::Forward), opts) {
                if cancelled() {
                    return Ok((vec![], Missing::default()));
                }
                let (k, _) = row?;
                if let [_, _, sort, id] = split_key(&k).as_slice() {
                    if *sort >= bound.as_bytes() {
                        break;
                    }
                    woken.push((sort.to_vec(), id.to_vec()));
                }
            }
        }
        // Each run's next entry, ordered by its (date, id) key tail as the
        // index orders it: the newest first across every run.
        let mut heads: BinaryHeap<Reverse<(Vec<u8>, usize)>> = BinaryHeap::new();
        for source in sources {
            if cancelled() {
                return Ok((vec![], Missing::default()));
            }
            let prefix = match &source {
                CandidateSource::Prefix(p) | CandidateSource::BodyBloom { prefix: p, .. } => p.clone(),
            };
            // Newest first: `before:` is where a run starts, `after:` where it ends.
            let mut begin = match until {
                Some(b) if b <= 0 => continue,
                Some(b) => [prefix.clone(), key(&[&sort_key(b - 1)])].concat(),
                None => prefix.clone(),
            };
            if let Some(c) = after {
                let resume = [prefix.clone(), c.to_vec()].concat();
                begin = begin.max(resume);
            }
            let end = match from {
                Some(a) if a > 0 => Some([prefix.clone(), key(&[&format!("{:016x}", !(a as u64) + 1)])].concat()),
                _ => prefix_end(&prefix),
            };
            let mut opts = ReadOptions::default();
            opts.set_iterate_lower_bound(begin.clone());
            if let Some(end) = end {
                opts.set_iterate_upper_bound(end);
            }
            let raw_iter = snapshot.iterator_opt(IteratorMode::From(&begin, Direction::Forward), opts);
            let mut rows: Box<dyn Iterator<Item = Row> + '_> = match &source {
                CandidateSource::Prefix(_) => Box::new(raw_iter),
                CandidateSource::BodyBloom { trigrams, .. } => {
                    let tris = trigrams.clone();
                    let acct = account.to_owned();
                    let hmac = base_hmac.clone();
                    Box::new(raw_iter.filter_map(move |item| {
                        if cancelled() {
                            return None;
                        }
                        match item {
                            Err(e) => Some(Err(e)),
                            Ok((k, bloom)) => {
                                let parts = split_key(&k);
                                let id_b = parts.get(4)?;
                                let id = std::str::from_utf8(id_b).ok()?;
                                if crate::body_index::bloom_matches(&bloom, &hmac, &acct, id, &tris) {
                                    let brief_ptr = key(&["brief", &acct, id]).into_boxed_slice();
                                    Some(Ok((k, brief_ptr)))
                                } else {
                                    None
                                }
                            }
                        }
                    }))
                }
            };
            if let Some((k, ptr)) = rows.next().transpose()? {
                heads.push(Reverse((tail(&k), runs.len())));
                runs.push((rows, Some((k, ptr))));
            }
            let mut early: Vec<Row> = vec![];
            for (sort, id) in &woken {
                let parts = [sort.as_slice(), id.as_slice()];
                let mut k = prefix.clone();
                for p in parts {
                    k.extend_from_slice(&(p.len() as u32).to_be_bytes());
                    k.extend_from_slice(p);
                }
                if let Some(val_bytes) = snapshot.get(&k)? {
                    match &source {
                        CandidateSource::Prefix(_) => {
                            early.push(Ok((k.into_boxed_slice(), val_bytes.into_boxed_slice())));
                        }
                        CandidateSource::BodyBloom { trigrams, .. } => {
                            if let Ok(id_str) = std::str::from_utf8(id) {
                                if crate::body_index::bloom_matches(
                                    &val_bytes, &base_hmac, account, id_str, trigrams,
                                ) {
                                    let brief_ptr = key(&["brief", account, id_str]).into_boxed_slice();
                                    early.push(Ok((k.into_boxed_slice(), brief_ptr)));
                                }
                            }
                        }
                    }
                }
            }
            let mut rows: Box<dyn Iterator<Item = Row>> = Box::new(early.into_iter());
            if let Some((k, ptr)) = rows.next().transpose()? {
                heads.push(Reverse((tail(&k), runs.len())));
                runs.push((rows, Some((k, ptr))));
            }
        }
        // Any messages deferred to `reindex` (e.g. after transient lock
        // contention during migration) are merged directly into the candidate
        // heap rather than falling back to a full folder scan.
        let (reading, unreadable, unjudged) = if filter.searches_words() { self.files_missing(account) } else { Default::default() };
        let mut missing = Missing {
            indexing: !body_ready && filter.searches_body(),
            reading,
            unreadable,
            unjudged,
            ..Default::default()
        };
        let stored = |k: Vec<u8>| -> Result<Option<Vec<u8>>> { Ok(snapshot.get(k)?) };
        let files = |id: &str| self.file_texts(&stored, account, id);
        if !v2_ready {
            // Map woken message IDs to their promoted list sort key from the
            // tiny `woke` index so synthetic deferred/unmigrated candidates
            // sort identically to real postings even for legacy summaries that
            // predate `brief["wokeAt"]`.
            let mut woke_sort: std::collections::HashMap<String, String> = std::collections::HashMap::new();
            {
                let wp = key(&["woke", account]);
                let mut wopts = ReadOptions::default();
                if let Some(end) = prefix_end(&wp) {
                    wopts.set_iterate_upper_bound(end);
                }
                for row in snapshot.iterator_opt(IteratorMode::From(&wp, Direction::Forward), wopts) {
                    if cancelled() {
                        return Ok((vec![], Missing::default()));
                    }
                    let (wk, _) = row?;
                    if let [_, _, sort_b, id_b] = split_key(&wk).as_slice() {
                        woke_sort.insert(
                            String::from_utf8_lossy(id_b).into_owned(),
                            String::from_utf8_lossy(sort_b).into_owned(),
                        );
                    }
                }
            }
            let brief_sort = |v: &Value, id: &str| -> String {
                if let Some(s) = woke_sort.get(id) {
                    return s.clone();
                }
                let received = DateTime::parse_from_rfc3339(&val(v, "/date"))
                    .map(|d| d.timestamp_micros())
                    .unwrap_or(0);
                let stamp = v["wokeAt"].as_i64().map_or(received, |t| t.max(received));
                sort_key(stamp)
            };
            let reindex_prefix = key(&["reindex", account]);
            let mut opts = ReadOptions::default();
            if let Some(end) = prefix_end(&reindex_prefix) {
                opts.set_iterate_upper_bound(end);
            }
            let mut deferred: Vec<(Vec<u8>, Box<[u8]>, Box<[u8]>)> = Vec::new();
            for row in snapshot.iterator_opt(IteratorMode::From(&reindex_prefix, Direction::Forward), opts) {
                if cancelled() {
                    return Ok((vec![], Missing::default()));
                }
                let (k, _) = row?;
                let parts = split_key(&k);
                let Some(id_bytes) = parts.get(2) else { continue };
                let id = String::from_utf8_lossy(id_bytes);
                // Read folder/flagged/date from the brief summary (never decrypting
                // the full record unless needed, and skipping unreadable/corrupt
                // records rather than failing the whole search).
                let brief_key = key(&["brief", account, &id]);
                let Some(raw) = snapshot.get(&brief_key)? else {
                    continue;
                };
                let Ok(v) = self.unpack(&raw) else {
                    continue;
                };
                let mut sort = brief_sort(&v, &id);
                let read_full = || -> Result<Option<Value>> {
                    let Some(bytes) = snapshot.get(Self::record_key(account, "Mail", &id))? else {
                        return Ok(None);
                    };
                    Ok(self.unpack(&bytes).ok())
                };
                let in_scope = match scope {
                    Scope::Label(_) | Scope::Labels(_) => {
                        if let Some(m) = read_full()? {
                            sort = sort_key(list_stamp(&m));
                        }
                        let mut found = false;
                        for label in scope.labels().unwrap_or_default() {
                            found |= snapshot.get(key(&["label", account, label, &sort, &id]))?.is_some();
                        }
                        found
                    }
                    Scope::Folder(f) if f == "@star" => v["flagged"] == true,
                    Scope::All if filter.flagged => v["flagged"] == true,
                    Scope::All => true,
                    Scope::Folders(fs) => {
                        let mut folder = val(&v, "/folder");
                        if folder.is_empty() {
                            if let Some(m) = read_full()? {
                                sort = sort_key(list_stamp(&m));
                                folder = val(&m, "/folder");
                            }
                        }
                        fs.contains(&folder)
                    }
                    Scope::Folder(f) => {
                        let folder = val(&v, "/folder");
                        if !folder.is_empty() && folder == *f {
                            true
                        } else if folder.is_empty() || matches!(f.as_str(), "5" | "10" | "7" | "8") {
                            if let Some(m) = read_full()? {
                                sort = sort_key(list_stamp(&m));
                                let mf = val(&m, "/folder");
                                mf == *f
                                    || (m["protonBody"] == true
                                        && match f.as_str() {
                                            "5" => !matches!(mf.as_str(), "3" | "4"),
                                            "10" => m["flagged"] == true,
                                            "7" => m["protonSent"] == true,
                                            "8" => m["protonDraftFolder"] == true,
                                            _ => false,
                                        })
                            } else {
                                false
                            }
                        } else {
                            false
                        }
                    }
                };
                if in_scope {
                    let dk = key(&["deferred", account, &sort, &id]);
                    let t = tail(&dk);
                    deferred.push((t, dk.into_boxed_slice(), brief_key.into_boxed_slice()));
                }
            }
            if !deferred.is_empty() {
                deferred.sort_by(|a, b| a.0.cmp(&b.0));
                let mut rows: Box<dyn Iterator<Item = Row>> = Box::new(
                    deferred.into_iter().map(|(_, k, ptr)| Ok((k, ptr))),
                );
                if let Some((k, ptr)) = rows.next().transpose()? {
                    heads.push(Reverse((tail(&k), runs.len())));
                    runs.push((rows, Some((k, ptr))));
                }
            }
            // While v2 backfill is still running, queries containing Arabic
            // letters or Arabic-Indic/Persian digits (or anything normalization
            // folds) also check only the un-migrated summaries past the v2
            // checkpoint, bounded in both item count and time. Pure ASCII
            // queries stay on the fast v1 index path above.
            let needs_remainder = scope.labels().is_none()
                && !matches!(scope, Scope::Folder(f) if f == "@star")
                && !(matches!(scope, Scope::All) && filter.flagged)
                && query_needs_unmigrated_scan(filter);
            if needs_remainder {
                let acct_prefix = key(&["brief", account]);
                if let Some(acct_end) = prefix_end(&acct_prefix) {
                    let checkpoint = snapshot.get(key(&["settings", "search-index-v2-at"]))?;
                    let past_account = checkpoint
                        .as_deref()
                        .is_some_and(|cp| cp >= acct_end.as_slice());
                    if !past_account {
                        let begin = match checkpoint.as_deref() {
                            Some(cp) if cp > acct_prefix.as_slice() => cp.to_vec(),
                            _ => acct_prefix.clone(),
                        };
                        let mut opts = ReadOptions::default();
                        opts.set_iterate_lower_bound(begin.clone());
                        opts.set_iterate_upper_bound(acct_end);
                        let max_items = {
                            #[cfg(test)]
                            {
                                self.unmigrated_scan_cap.load(Ordering::Relaxed)
                            }
                            #[cfg(not(test))]
                            {
                                UNMIGRATED_SCAN_MAX_ITEMS
                            }
                        };
                        let started = std::time::Instant::now();
                        let mut scanned = 0usize;
                        let mut unmigrated: Vec<(Vec<u8>, Box<[u8]>, Box<[u8]>)> = Vec::new();
                        // Iterate `[begin, acct_end)` in reverse so monotonic /
                        // fixed-width IDs (such as IMAP UIDs) cover the newest
                        // mail first during a long backfill.
                        for row in snapshot.iterator_opt(IteratorMode::End, opts) {
                            if cancelled() {
                                return Ok((vec![], Missing::default()));
                            }
                            let (k, bytes) = row?;
                            if checkpoint.as_deref() == Some(&*k) {
                                continue;
                            }
                            if scanned >= max_items || (scanned > 0 && started.elapsed() >= UNMIGRATED_SCAN_MAX_TIME) {
                                missing.indexing = true;
                                break;
                            }
                            scanned += 1;
                            let Ok(v) = self.unpack(&bytes) else {
                                continue;
                            };
                            let id = val(&v, "/id");
                            if id.is_empty() {
                                continue;
                            }
                            let folder_ok = match scope {
                                Scope::All => true,
                                Scope::Folders(fs) => v["folder"].is_null() || fs.contains(&val(&v, "/folder")),
                                Scope::Folder(f) => {
                                    val(&v, "/folder") == *f
                                        || v["folder"].is_null()
                                        || matches!(f.as_str(), "5" | "10" | "7" | "8")
                                }
                                Scope::Label(_) | Scope::Labels(_) => false,
                            };
                            if !folder_ok {
                                continue;
                            }
                            let whole = |mid: &str| -> Result<Option<Value>> {
                                Ok(snapshot
                                    .get(Self::record_key(account, "Mail", mid))?
                                    .and_then(|b| self.unpack(&b).ok()))
                            };
                            // One that can't be told is counted below.
                            let look = search_more::Look { whole: &whole, files: &files, guesses };
                            if self.matches(filter, &v, from, until, &look)? == Told::No {
                                continue;
                            }
                            let mut sort = brief_sort(&v, &id);
                            if let (Scope::Folders(fs), true) = (scope, v["folder"].is_null()) {
                                let Some(m) = whole(&id)? else { continue };
                                sort = sort_key(list_stamp(&m));
                                if !fs.contains(&val(&m, "/folder")) {
                                    continue;
                                }
                            }
                            if let Scope::Folder(f) = scope {
                                if val(&v, "/folder") != *f {
                                    let Some(m) = whole(&id)? else { continue };
                                    sort = sort_key(list_stamp(&m));
                                    let folder = val(&m, "/folder");
                                    let in_view = folder == *f
                                        || (m["protonBody"] == true
                                            && match f.as_str() {
                                                "5" => !matches!(folder.as_str(), "3" | "4"),
                                                "10" => m["flagged"] == true,
                                                "7" => m["protonSent"] == true,
                                                "8" => m["protonDraftFolder"] == true,
                                                _ => false,
                                            });
                                    if !in_view {
                                        continue;
                                    }
                                }
                            }
                            let uk = key(&["unmigrated", account, &sort, &id]);
                            let t = tail(&uk);
                            unmigrated.push((t, uk.into_boxed_slice(), k));
                        }
                        if !unmigrated.is_empty() {
                            unmigrated.sort_by(|a, b| a.0.cmp(&b.0));
                            let mut rows: Box<dyn Iterator<Item = Row>> = Box::new(
                                unmigrated.into_iter().map(|(_, uk, ptr)| Ok((uk, ptr))),
                            );
                            if let Some((uk, ptr)) = rows.next().transpose()? {
                                heads.push(Reverse((tail(&uk), runs.len())));
                                runs.push((rows, Some((uk, ptr))));
                            }
                        }
                    }
                }
            }
        }
        let (mut out, mut skip) = (vec![], skip);
        let mut sorted_hits: Vec<(CompactSortKey, Box<[u8]>, String, Vec<String>)> = Vec::new();
        // A single Proton record can occur in several sorted folder runs.
        // Identical (date, id) tails are adjacent in the merge; `seen_ids`
        // also prevents duplicate entries if two runs ever disagree on sort.
        let mut previous = None;
        let mut seen_ids: std::collections::HashSet<String> = std::collections::HashSet::new();
        while !cancelled() {
            let Some(Reverse((sort, i))) = heads.pop() else {
                break;
            };
            let (rows, head) = &mut runs[i];
            let Some((k, ptr)) = head.take() else { continue };
            if let Some((nk, nptr)) = rows.next().transpose()? {
                heads.push(Reverse((tail(&nk), i)));
                *head = Some((nk, nptr));
            }
            if after.is_some_and(|c| sort.as_slice() <= c) {
                continue;
            }
            if previous.as_ref() == Some(&sort) {
                continue;
            }
            previous = Some(sort.clone());
            let Some(bytes) = snapshot.get(&ptr)? else {
                continue;
            };
            let Ok(v) = self.unpack(&bytes) else {
                continue;
            };
            let entry_id = val(&v, "/id");
            if !entry_id.is_empty() && !seen_ids.insert(entry_id) {
                continue;
            }
            // Older summaries are completed from the whole message, read
            // through the same snapshot as the index: a message deleted or
            // corrupted meanwhile is skipped (while real DB errors still
            // propagate), never failing the search.
            let whole = |id: &str| -> Result<Option<Value>> {
                let Some(raw) = snapshot.get(Self::record_key(account, "Mail", id))? else {
                    return Ok(None);
                };
                Ok(self.unpack(&raw).ok())
            };
            let told = self.matches(filter, &v, from, until, &search_more::Look { whole: &whole, files: &files, guesses })?;
            if told == Told::No {
                continue;
            }
            let categories = self.brief_categories(&snapshot, account, &v)?;
            if !filter.categories.iter().all(|name| {
                let want = crate::search::normalize_category(name);
                categories.iter().any(|c| crate::search::normalize_category(c) == want)
            }) {
                continue;
            }
            if let Told::Unknown(why) = told {
                missing = missing.with(why);
                continue;
            }
            let mut resolved_folder = val(&v, "/folder");
            let need_folder = matches!(scope, Scope::All | Scope::Folders(_))
                || scope.labels().is_some()
                || matches!(scope, Scope::Folder(f) if f == "@star")
                || matches!(scope, Scope::Folder(f) if !resolved_folder.is_empty() && resolved_folder != *f);
            if need_folder {
                if resolved_folder.is_empty() {
                    let parts = split_key(&k);
                    let ns = parts.first().copied();
                    let folder = parts.get(2).map(|f| String::from_utf8_lossy(f).into_owned()).unwrap_or_default();
                    if folder == "@star"
                        || ns == Some(b"label".as_slice())
                        || ns == Some(b"deferred".as_slice())
                        || ns == Some(b"unmigrated".as_slice())
                    {
                        match whole(&val(&v, "/id"))? {
                            Some(m) => resolved_folder = val(&m, "/folder"),
                            None => continue,
                        }
                    } else {
                        resolved_folder = folder;
                    }
                }
            } else {
                resolved_folder.clear();
            }
            if let Some((_, sort_spec)) = sorted {
                let ck = CompactSortKey::from_value(&v, sort_spec.field, categories.first().cloned().unwrap_or_default());
                sorted_hits.push((ck, ptr, resolved_folder, categories));
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let mut entry = Self::entry(&v);
            entry.categories = categories;
            entry.cursor = Some(Cursor(sort));
            entry.folder = resolved_folder;
            out.push(entry);
            if out.len() > PAGE {
                break;
            }
        }
        if let Some((page, sort_spec)) = sorted {
            if cancelled() {
                return Ok((vec![], Missing::default()));
            }
            let page_skip = page.saturating_mul(PAGE);
            let winners = select_sorted_page(&mut sorted_hits, page_skip, PAGE + 1, sort_spec, |x| &x.0);
            for (_, ptr, resolved_folder, categories) in winners {
                if cancelled() {
                    return Ok((vec![], Missing::default()));
                }
                let Some(bytes) = snapshot.get(&ptr)? else {
                    continue;
                };
                if let Ok(v) = self.unpack(&bytes) {
                    let mut entry = Self::entry(&v);
                    entry.categories = categories;
                    entry.folder = resolved_folder;
                    out.push(entry);
                }
            }
        }
        for entry in &mut out {
            if cancelled() {
                return Ok((vec![], Missing::default()));
            }
            self.show_file_found(&stored, account, filter, entry, cancelled)?;
        }
        Ok((out, missing))
    }
    /// Unread counts for the Focused and Other tabs of `folder` (usually Inbox).
    #[cfg(test)]
    pub fn inbox_unread_counts(&self, account: &str, folder: &str) -> Result<(u64, u64)> {
        self.inbox_unread_counts_cancellable(account, folder, &|| false)
    }
    /// A folder's `(total, unread)` from the counts the store keeps, without
    /// reading its messages.
    pub fn folder_totals(&self, account: &str, folder: &str) -> Result<(u64, u64)> {
        let mut out = (0, 0);
        for tab in [crate::focused::FOCUSED, crate::focused::OTHER] {
            let (t, u) = counts(self.db.get(key(&["tabstat", account, folder, tab]))?);
            out = (out.0 + t, out.1 + u);
        }
        Ok(out)
    }
    /// Exact `(total, unread)` counts from `tabstat` for `(account, folder, tab)`.
    #[cfg(test)]
    pub fn tab_counts(&self, account: &str, folder: &str, tab: &str) -> Result<(u64, u64)> {
        Ok(counts(self.db.get(key(&["tabstat", account, folder, tab]))?))
    }
    /// All stored Mail record IDs for `account`.
    #[cfg(test)]
    pub fn mail_ids(&self, account: &str) -> Result<Vec<String>> {
        let mut out = vec![];
        for row in self.rows(key(&["record", account, "Mail"])) {
            let (k, _) = row?;
            let parts = split_key(&k);
            if let Some(id) = parts.get(3) {
                out.push(String::from_utf8(id.to_vec())?);
            }
        }
        Ok(out)
    }
    /// Like [`Self::inbox_unread_counts`], reading both counters from one
    /// consistent snapshot when indexed and honoring `cancelled` during the
    /// pre-migration fallback scan so the list reader is never blocked.
    pub fn inbox_unread_counts_cancellable(
        &self,
        account: &str,
        folder: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<(u64, u64)> {
        if folder.is_empty() || cancelled() {
            return Ok((0, 0));
        }
        let snapshot = self.db.snapshot();
        if snapshot.get(key(&["settings", "focused-index"]))?.is_some() {
            let focused = counts(snapshot.get(key(&["tabstat", account, folder, crate::focused::FOCUSED]))?).1;
            let other = counts(snapshot.get(key(&["tabstat", account, folder, crate::focused::OTHER]))?).1;
            return Ok((focused, other));
        }
        let prefix = key(&["list", account, folder]);
        let mut bounds = ReadOptions::default();
        bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let (mut focused, mut other) = (0u64, 0u64);
        for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
            if cancelled() {
                return Ok((0, 0));
            }
            let Some(bytes) = snapshot.get(hit?.1)? else { continue };
            let v = self.unpack(&bytes)?;
            if v["read"] == true {
                continue;
            }
            if crate::focused::normalize(&val(&v, "/tab")) == Some(crate::focused::OTHER) {
                other += 1;
            } else {
                focused += 1;
            }
        }
        Ok((focused, other))
}
    /// Whether the message summarized by `v` passes every part of `f`.
    /// Summaries stored before search kept recipients and attachments are
    /// checked against the whole message.
    /// `look.whole` reads a message by ID (None when it is gone): such a
    /// summary does not match.
    fn matches(
        &self,
        f: &crate::search::Filter,
        v: &Value,
        from: Option<i64>,
        until: Option<i64>,
        look: &search_more::Look,
    ) -> Result<Told> {
        if !self.matches_terms(f, v, from, until, look)? {
            return Ok(Told::No);
        }
        search_more::sizes_and_names(f, v, look)?.and(|| self.matches_groups(f, v, look))
    }
    fn matches_terms(
        &self,
        f: &crate::search::Filter,
        v: &Value,
        from: Option<i64>,
        until: Option<i64>,
        look: &search_more::Look,
    ) -> Result<bool> {
        if f.conversation.is_some() && !f.members.contains(&val(v, "/id")) {
            return Ok(false);
        }
        let whole = look.whole;
        let mut ok = f.read.is_none_or(|read| (v["read"] == true) == read)
            && (!f.flagged || v["flagged"] == true)
            && (!f.important || crate::list_sort::parse_importance(&val(v, "/importance")) == 1);
        if ok && (from.is_some() || until.is_some()) {
            let stamp = DateTime::parse_from_rfc3339(&val(v, "/date"))
                .map_or(0, |d| d.timestamp_micros())
                .max(0);
            ok = from.is_none_or(|a| stamp >= a) && until.is_none_or(|b| stamp < b);
        }
        let norm = |p: &str| crate::search::normalize(&val(v, p));
        let mut loaded_whole: Option<Option<Value>> = None;
        if ok && (!f.from.is_empty() || !f.subject.is_empty()) {
            let title = if !f.subject.is_empty() { norm("/title") } else { String::new() };
            let (sender, address) = if !f.from.is_empty() {
                (norm("/sender"), norm("/address"))
            } else {
                (String::new(), String::new())
            };
            ok = f.from.iter().all(|w| crate::search::is_from(w, &sender, &address))
                && f.subject.iter().all(|w| title.contains(w));
        }
        if ok && (!f.words.is_empty() || !f.body.is_empty()) {
            let pending_purge = v["pendingPurge"] == true;
            let title = if !f.words.is_empty() { norm("/title") } else { String::new() };
            let (sender, address) = if !f.words.is_empty() {
                (norm("/sender"), norm("/address"))
            } else {
                (String::new(), String::new())
            };
            let preview = if pending_purge {
                String::new()
            } else {
                crate::search::normalize(&crate::body_index::collapse_whitespace(&val(v, "/preview")))
            };
            let in_brief = |w: &String| {
                title.contains(w) || sender.contains(w) || address.contains(w) || preview.contains(w)
            };
            let in_files = |files: &[String], w: &String| {
                files.iter().any(|t| t.contains(w)) || !files.is_empty() && {
                    let form = crate::search::in_files(w);
                    !form.is_empty() && form != *w && files.iter().any(|t| t.contains(&form))
                }
            };
            let mut brief_words_ok = f.words.iter().all(in_brief);
            let brief_body_ok = f.body.iter().all(|w| preview.contains(w));
            // The words inside the message's files, which are read before the
            // message itself: they are far smaller than the files it holds.
            let mut files: Vec<String> = vec![];
            if !brief_words_ok && !pending_purge {
                files = (look.files)(&val(v, "/id"))?.iter().map(|(_, text)| crate::search::normalize(text)).collect();
                brief_words_ok =
                    !files.is_empty() && f.words.iter().all(|w| in_brief(w) || in_files(&files, w));
            }
            if !(brief_words_ok && brief_body_ok) {
                if pending_purge {
                    ok = false;
                } else {
                    if loaded_whole.is_none() {
                        loaded_whole = Some(whole(&val(v, "/id"))?);
                    }
                    let Some(m) = loaded_whole.as_ref().and_then(Option::as_ref) else {
                        return Ok(false);
                    };
                    if m["pendingPurge"].is_string() {
                        ok = false;
                    } else {
                        let body = crate::search::normalize(&crate::body_index::extract_body_text(m));
                        ok = f.words.iter().all(|w| {
                            title.contains(w)
                                || sender.contains(w)
                                || address.contains(w)
                                || body.contains(w)
                                || in_files(&files, w)
                        }) && f.body.iter().all(|w| body.contains(w));
                    }
                }
            }
        }
        if ok && f.mentioned {
            if v["pendingPurge"] == true || v["mayMention"] == false || f.own.is_empty() {
                return Ok(false);
            }
            if loaded_whole.is_none() {
                loaded_whole = Some(whole(&val(v, "/id"))?);
            }
            ok = loaded_whole
                .as_ref()
                .and_then(Option::as_ref)
                .is_some_and(|m| crate::search::mentions_me(&crate::body_index::extract_body_text(m), &f.own));
        }
        let to_asked = f.to_me || !f.to.is_empty();
        if !ok || (!to_asked && f.cc.is_empty() && !f.attachment) {
            return Ok(ok);
        }
        let need_whole_attach = f.attachment && v.get("attach").is_none();
        let need_whole_to = to_asked && v.get("to").is_none();
        let need_whole_cc = !f.cc.is_empty() && v.get("cc").is_none();
        if need_whole_attach || need_whole_to || need_whole_cc {
            if loaded_whole.is_none() {
                loaded_whole = Some(whole(&val(v, "/id"))?);
            }
            if loaded_whole.as_ref().and_then(Option::as_ref).is_none() {
                return Ok(false);
            }
        }
        let whole_ref = loaded_whole.as_ref().and_then(Option::as_ref);
        let attach = if need_whole_attach {
            whole_ref.is_some_and(|m| m["hasAttachments"] == true)
        } else {
            v["attach"] == true
        };
        if f.attachment && !attach {
            return Ok(false);
        }
        if to_asked {
            let to = if need_whole_to {
                whole_ref.map_or_else(String::new, |m| crate::search::normalize(&recipients(m)))
            } else {
                norm("/to")
            };
            let among = |w: &String| crate::search::is_among(w, &to);
            if !f.to.iter().all(among) || f.to_me && !f.own.iter().any(among) {
                return Ok(false);
            }
        }
        if !f.cc.is_empty() {
            let cc = if need_whole_cc {
                whole_ref.map_or_else(String::new, |m| crate::search::normalize(&cc_recipients(m)))
            } else {
                norm("/cc")
            };
            if !f.cc.iter().all(|w| crate::search::is_among(w, &cc)) {
                return Ok(false);
            }
        }
        Ok(true)
    }
    /// True when `organizer_address` belongs to someone the user knows:
    /// own address, contact, correspondent, allowed/safe sender, or same
    /// non-consumer organisation (SEC-21).
    /// T2: evaluates raw sender eligibility via `RawSender::trust_key` BEFORE any
    /// lowercasing so spoofing characters (e.g. Kelvin U+212A) never gain trust.
    pub fn is_known_organizer(&self, account: &str, organizer_address: &str) -> bool {
        let raw = crate::junk::RawSender::new(organizer_address);
        let Some(tk) = raw.trust_key() else {
            return false;
        };
        let norm = tk.as_str();
        if self.is_own_address(account, norm).unwrap_or(false)
            || self.is_contact(account, organizer_address).unwrap_or(false)
            || self.is_correspondent(account, organizer_address).unwrap_or(false)
            || self.pictures_allowed(account, organizer_address, false).unwrap_or(false)
            || self
                .junk_senders(account)
                .is_ok_and(|senders| senders.sender_may_be_trusted(raw))
        {
            return true;
        }
        if let Some(org_dom) = crate::pictures::address_domain(norm) {
            if let Ok(Some(tenant)) = self.account_tenant(account) {
                if !tenant.consumer && tenant.owns(&org_dom) {
                    return true;
                }
            }
            if let Ok(Some(own_dom)) = self.account_domain(account) {
                if !own_dom.is_empty()
                    && !crate::pictures::is_shared_mailbox_domain(&own_dom)
                    && org_dom == own_dom
                {
                    return true;
                }
            }
        }
        false
    }
    /// True when a calendar event is an unanswered invitation from someone the
    /// user does not know, which must stay out of calendar views, Today views,
    /// counts, and reminders until the user accepts it (SEC-21).
    ///
    /// Never holds events the user owns/created, events in shared, delegate,
    /// secondary, or read-only/subscription calendars, events with no
    /// organizer, non-RSVP events, or events without an unanswered status.
    pub fn is_held_unknown_invite(
        &self,
        account: &str,
        event: &Value,
        calendars: &[Value],
    ) -> bool {
        if account.is_empty() || account == crate::calendar::LOCAL {
            return false;
        }
        // Only hold invitations the signed-in user can actually answer.
        if !crate::calendar::is_invite(event) {
            return false;
        }
        // Require an explicit unanswered response from the server.
        let resp = val(event, "/responseStatus/response").to_ascii_lowercase();
        if !matches!(resp.as_str(), "notresponded" | "none") {
            return false;
        }
        // Never hold events from shared, delegate, secondary, or subscription/read-only calendars.
        if event["isShared"] == true || event["calendarReadOnly"] == true {
            return false;
        }
        let cal_id = val(event, "/calendarId");
        if !cal_id.is_empty() {
            if let Some(cal) = calendars.iter().find(|c| val(c, "/id") == cal_id) {
                if cal["canEdit"] == false
                    || cal["isDefaultCalendar"] == false
                    || cal["isShared"] == true
                    || cal["isSharedWithMe"] == true
                {
                    return false;
                }
                let owner = val(cal, "/owner/address");
                if !owner.trim().is_empty() && !self.is_own_address(account, &owner).unwrap_or(false)
                {
                    return false;
                }
            }
        }
        // When attendees are listed, confirm the user has not already answered
        // and (unless the server explicitly marked `notResponded`) is an attendee.
        if let Some(attendees) = event["attendees"].as_array().filter(|a| !a.is_empty()) {
            let own = attendees.iter().find(|a| {
                let addr = val(a, "/emailAddress/address");
                !addr.trim().is_empty() && self.is_own_address(account, &addr).unwrap_or(false)
            });
            match own {
                Some(entry) => {
                    let st = val(entry, "/status/response").to_ascii_lowercase();
                    if !matches!(st.as_str(), "" | "none" | "notresponded") {
                        return false;
                    }
                }
                None if resp != "notresponded" => return false,
                None => {}
            }
        }
        let organizer = val(event, "/organizer/emailAddress/address");
        if organizer.trim().is_empty() {
            return false;
        }
        !self.is_known_organizer(account, &organizer)
    }
    pub fn month(&self,account: &str,date:chrono::NaiveDate,query:&str,cancelled:&dyn Fn()->bool)->Result<crate::calendar::Month>{
        // Events in calendars switched off in the calendar list stay out of the grid.
        let hidden=self.hidden_calendars(account)?;
        let calendars=self.calendars(account)?;
        let mut held_invites = Vec::new();
        let mut visible = Vec::new();
        for row in self.rows(key(&["record",account,"calendar"])).take_while(|_|!cancelled()) {
            let v = self.unpack(&row?.1)?;
            if hidden.contains(&val(&v,"/calendarId")) {
                continue;
            }
            if self.is_held_unknown_invite(account, &v, &calendars) {
                held_invites.push(crate::calendar::HeldInvite::from_event(&v));
                continue;
            }
            visible.push(Ok(v));
        }
        held_invites.sort_by(|a, b| {
            a.start_ts
                .unwrap_or(i64::MAX)
                .cmp(&b.start_ts.unwrap_or(i64::MAX))
                .then_with(|| a.start_raw.cmp(&b.start_raw))
                .then_with(|| a.id.cmp(&b.id))
        });
        let mut month=crate::calendar::month(date,query,visible.into_iter())?;
        let silent=self.silent_calendars(account)?;
        month.calendars=calendars.iter().map(|c| crate::calendar::Source::from(c,&hidden,&silent)).collect();
        month.held_invites = held_invites;
        Ok(month)
    }
    /// Reads all visible calendar events overlapping `[start, end)` plus mini-month
    /// event dots around `mini_anchor`, expanding recurring events off the UI thread.
    pub fn calendar_range(
        &self,
        account: &str,
        start: chrono::NaiveDate,
        end: chrono::NaiveDate,
        mini_anchor: chrono::NaiveDate,
        query: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<crate::calendar::CalendarRange> {
        let hidden = self.hidden_calendars(account)?;
        let calendars = self.calendars(account)?;
        let mut held_invites = Vec::new();
        let mut visible = Vec::new();
        for row in self
            .rows(key(&["record", account, "calendar"]))
            .take_while(|_| !cancelled())
        {
            let v = self.unpack(&row?.1)?;
            if hidden.contains(&val(&v, "/calendarId")) {
                continue;
            }
            if self.is_held_unknown_invite(account, &v, &calendars) {
                held_invites.push(crate::calendar::HeldInvite::from_event(&v));
                continue;
            }
            visible.push(Ok(v));
        }
        held_invites.sort_by(|a, b| {
            a.start_ts
                .unwrap_or(i64::MAX)
                .cmp(&b.start_ts.unwrap_or(i64::MAX))
                .then_with(|| a.start_raw.cmp(&b.start_raw))
                .then_with(|| a.id.cmp(&b.id))
        });
        // Events made on this computer stay in view beside the mailbox's.
        let here = self.events_here(account)?;
        let silent_here = self.silent_calendars(crate::calendar::LOCAL)?.contains(local::CALENDAR);
        let hidden_here = hidden.contains(local::CALENDAR);
        // Without a mailbox there is no list of calendars to choose from, but
        // a choice made earlier can still be taken back.
        let list_here = !here.is_empty() || account == crate::calendar::LOCAL && (silent_here || hidden_here);
        if !hidden_here {
            visible.extend(here.into_iter().map(Ok));
        } else if account == crate::calendar::LOCAL {
            visible.clear();
        }
        let mut range = crate::calendar::range(start, end, mini_anchor, query, visible.into_iter())?;
        let silent = self.silent_calendars(account)?;
        range.calendars = calendars
            .iter()
            .map(|c| crate::calendar::Source::from(c, &hidden, &silent))
            .collect();
        if list_here {
            range.calendars.push(self.calendar_here(!hidden_here, !silent_here));
        }
        range.held_invites = held_invites;
        Ok(range)
    }
    /// Every stored event of one account (or of the local calendar).
    pub fn events(&self, account: &str) -> Result<Vec<Value>> {
        self.rows(key(&["record", account, "calendar"])).map(|row| self.unpack(&row?.1)).collect()
    }
    /// The account's calendars as the provider last listed them.
    pub fn calendars(&self, account: &str) -> Result<Vec<Value>> {
        Ok(match self.db.get(key(&["calendars", account, "list"]))? {
            Some(data) => self.unpack(&data)?.as_array().cloned().unwrap_or_default(),
            None => vec![],
        })
    }
    pub fn set_calendars(&self, account: &str, list: &Value) -> Result<()> {
        if !list.is_array() {
            return Err(crate::i18n::tr("Microsoft returned an incomplete calendar list.").into());
        }
        let tx = self.tx();
        let k = key(&["calendars", account, "list"]);
        if let Some(old) = tx.get_for_update(&k, true)? {
            if self.unpack(&old)? == *list {
                return Ok(());
            }
        }
        tx.put(k, self.pack(list))?;
        self.commit(tx)?;
        self.calendar_changed();
        Ok(())
    }
    pub fn hidden_calendars(&self, account: &str) -> Result<std::collections::HashSet<String>> {
        Ok(match self.db.get(key(&["calendars", account, "hidden"]))? {
            Some(data) => serde_json::from_slice::<Vec<String>>(&data)?.into_iter().collect(),
            None => Default::default(),
        })
    }
    /// Switches one calendar on or off in the calendar view.
    pub fn show_calendar(&self, account: &str, id: &str, shown: bool) -> Result<()> {
        let tx = self.tx();
        let k = key(&["calendars", account, "hidden"]);
        let mut hidden: BTreeSet<String> = match tx.get_for_update(&k, true)? {
            Some(data) => serde_json::from_slice(&data)?,
            None => BTreeSet::new(),
        };
        if shown {
            hidden.remove(id);
        } else {
            hidden.insert(id.to_owned());
        }
        tx.put(k, serde_json::to_vec(&hidden)?)?;
        self.commit(tx)?;
        self.calendar.bump();
        Ok(())
    }
    /// Reminders already shown for one account, kept across restarts.
    pub fn reminded(&self, account: &str) -> Result<std::collections::HashSet<String>> {
        let prefix = key(&["reminded", account]);
        let mut out = std::collections::HashSet::new();
        for row in self.rows(prefix.clone()) {
            let (k, _) = row?;
            let rest = &k[prefix.len()..];
            if rest.len() >= 4 {
                out.insert(String::from_utf8_lossy(&rest[4..]).into_owned());
            }
        }
        Ok(out)
    }
    /// Records a reminder as shown. Not a user change: the revision stays, so
    /// the views do not redraw for it.
    pub fn mark_reminded(&self, account: &str, reminder: &str, end: DateTime<Utc>) -> Result<()> {
        self.db.put(key(&["reminded", account, reminder]), end.timestamp().to_be_bytes())?;
        Ok(())
    }
    /// Forgets shown reminders of events that ended before `before`.
    pub fn forget_reminded(&self, before: DateTime<Utc>) -> Result<()> {
        for row in self.rows(key(&["reminded"])) {
            let (k, v) = row?;
            let end = i64::from_be_bytes(v.as_ref().try_into().unwrap_or([0; 8]));
            if end < before.timestamp() {
                self.db.delete(k)?;
            }
        }
        Ok(())
    }
    pub fn sync_minutes(&self)->Result<i32>{
        Ok(match self.db.get(key(&["settings","sync-minutes"]))?.as_deref() {
            Some([v @ (0|1|5|15)])=>*v as i32,_=>1,
        })
    }
    pub fn set_sync_minutes(&self,n:i32)->Result<()>{
        if !matches!(n,0|1|5|15){return Err(crate::i18n::tr("Unsupported sync interval").into())}
        self.db.put(key(&["settings","sync-minutes"]),[n as u8])?;
        Ok(())
    }
    /// Show as conversations (on unless turned off, as in Outlook).
    pub fn conversations_view(&self) -> Result<bool> {
        Ok(self.db.get(key(&["settings", "conversations"]))?.as_deref() != Some(b"0"))
    }
    pub fn set_conversations_view(&self, on: bool) -> Result<()> {
        self.db.put(key(&["settings", "conversations"]), if on { b"1" } else { b"0" })?;
        Ok(())
    }
    /// Focused Inbox (on unless turned off, as in Outlook).
    pub fn focused_inbox(&self) -> Result<bool> {
        Ok(self.db.get(key(&["settings", "focused-inbox"]))?.as_deref() != Some(b"0"))
    }
    pub fn set_focused_inbox(&self, on: bool) -> Result<()> {
        self.db.put(key(&["settings", "focused-inbox"]), if on { b"1" } else { b"0" })?;
        Ok(())
    }
    /// Show contact photos in avatars (on unless turned off).
    pub fn show_contact_photos(&self) -> Result<bool> {
        Ok(self.show_contact_photos.load(Ordering::Acquire))
    }
    /// Synchronously publishes a UI-thread Contact Photos toggle so workers observe it immediately.
    pub fn publish_show_contact_photos(&self, on: bool) -> u64 {
        self.show_contact_photos.store(on, Ordering::Release);
        self.show_contact_photos_rev.fetch_add(1, Ordering::AcqRel) + 1
    }
    /// Persists a published Contact Photos toggle off-thread without clobbering newer toggles.
    pub fn persist_show_contact_photos(&self, on: bool, rev: u64) -> Result<()> {
        if rev != 0 && self.show_contact_photos_rev.load(Ordering::Acquire) != rev {
            return Ok(());
        }
        self.db.put(key(&["settings", "contact-photos"]), if on { b"1" } else { b"0" })?;
        Ok(())
    }
    #[cfg(test)]
    pub fn set_show_contact_photos(&self, on: bool) -> Result<()> {
        let rev = self.publish_show_contact_photos(on);
        self.persist_show_contact_photos(on, rev)
    }
    /// Undo Send delay in seconds (`0` = Off, `1..=10`).
    pub fn undo_send_seconds(&self) -> u8 {
        self.undo_send_seconds.load(Ordering::Acquire).min(10)
    }
    /// Synchronously publishes a UI-thread Undo Send delay so sends observe it immediately.
    pub fn publish_undo_send_seconds(&self, seconds: u8) -> u64 {
        self.undo_send_seconds.store(seconds.min(10), Ordering::Release);
        self.undo_send_seconds_rev.fetch_add(1, Ordering::AcqRel) + 1
    }
    /// Persists a published Undo Send delay off-thread without clobbering newer updates.
    pub fn persist_undo_send_seconds(&self, seconds: u8, rev: u64) -> Result<()> {
        if rev != 0 && self.undo_send_seconds_rev.load(Ordering::Acquire) != rev {
            return Ok(());
        }
        let clamped = seconds.min(10);
        self.db.put(
            key(&["settings", "undo-send-seconds"]),
            clamped.to_string().as_bytes(),
        )?;
        Ok(())
    }
    /// Sets and persists the Undo Send delay in seconds (`0..=10`).
    pub fn set_undo_send_seconds(&self, seconds: u8) -> Result<()> {
        let rev = self.publish_undo_send_seconds(seconds);
        self.persist_undo_send_seconds(seconds, rev)
    }
    /// Domain-separated HMAC tag for `avatar` cache keys so email addresses never
    /// appear in plaintext in RocksDB keys.
    fn avatar_tag(&self, addr: &str) -> String {
        self.keyed_tag(b"avatar", addr)
    }
    /// Persisted monotonic per-account avatar purge revision used to serialize
    /// contact invalidation / account purge against concurrent cache commits.
    pub fn avatar_purge_rev(&self, account: &str) -> Result<u64> {
        Ok(self
            .db
            .get(key(&["avatar-purge-rev", account]))?
            .and_then(|b| <[u8; 8]>::try_from(b.as_slice()).ok())
            .map(u64::from_be_bytes)
            .unwrap_or(0))
    }
    fn bump_avatar_purge_rev_tx(&self, tx: &Tx, account: &str) -> Result<u64> {
        let rk = key(&["avatar-purge-rev", account]);
        let cur = tx
            .get_for_update(&rk, true)?
            .and_then(|b| <[u8; 8]>::try_from(b.as_slice()).ok())
            .map(u64::from_be_bytes)
            .unwrap_or(0);
        let next = cur.wrapping_add(1);
        tx.put(&rk, next.to_be_bytes())?;
        Ok(next)
    }
    pub fn bump_avatar_purge_rev(&self, account: &str) -> Result<u64> {
        self.retrying(|| {
            let tx = self.tx();
            let next = self.bump_avatar_purge_rev_tx(&tx, account)?;
            self.commit(tx)?;
            Ok(next)
        })
    }
    /// Invalidates cached avatar entries for every email address in `old` and `new`
    /// atomically inside the same RocksDB transaction, and bumps the persisted
    /// `avatar-purge-rev` so concurrent cache commits from older fetches are rejected.
    fn invalidate_contact_avatars_tx(
        &self,
        tx: &Tx,
        account: &str,
        old: Option<&Value>,
        new: Option<&Value>,
    ) -> Result<()> {
        let _ = self.bump_avatar_purge_rev_tx(tx, account)?;
        let mut keys: Vec<Vec<u8>> = Vec::new();
        for rec in [old, new].into_iter().flatten() {
            for addr in Self::contact_emails(rec) {
                let norm = crate::avatar::normalize_email(&addr);
                if !norm.is_empty() {
                    keys.push(key(&["avatar", account, &self.avatar_tag(&norm)]));
                }
            }
        }
        keys.sort();
        keys.dedup();
        for k in keys {
            tx.delete(k)?;
        }
        Ok(())
    }
    /// Reads an encrypted cached avatar entry for `(account, email)`.
    pub fn cached_avatar(&self, account: &str, email: &str) -> Result<Option<crate::avatar::AvatarCacheEntry>> {
        let addr = crate::avatar::normalize_email(email);
        if addr.is_empty() {
            return Ok(None);
        }
        let k = key(&["avatar", account, &self.avatar_tag(&addr)]);
        match self.db.get(&k)? {
            Some(raw) => Ok(Some(serde_json::from_value(self.unpack(&raw)?)?)),
            None => Ok(None),
        }
    }
    /// Writes an encrypted avatar cache entry (photo or negative "no photo") ONLY if
    /// the persisted `avatar-purge-rev` for `account` still equals `expected_rev` inside
    /// the RocksDB transaction (prevents stale writes racing against contact save/delete/purge).
    pub fn put_cached_avatar_if_rev(
        &self,
        account: &str,
        email: &str,
        entry: &crate::avatar::AvatarCacheEntry,
        expected_rev: u64,
    ) -> Result<bool> {
        let addr = crate::avatar::normalize_email(email);
        if addr.is_empty() {
            return Ok(false);
        }
        let k = key(&["avatar", account, &self.avatar_tag(&addr)]);
        let rk = key(&["avatar-purge-rev", account]);
        let packed = self.pack(&serde_json::to_value(entry)?);
        self.retrying(|| {
            let tx = self.tx();
            if account != crate::calendar::LOCAL
                && tx.get_for_update(key(&["account", account]), true)?.is_none()
            {
                return Ok(false);
            }
            let cur_rev = tx
                .get_for_update(&rk, true)?
                .and_then(|b| <[u8; 8]>::try_from(b.as_slice()).ok())
                .map(u64::from_be_bytes)
                .unwrap_or(0);
            if cur_rev != expected_rev {
                return Ok(false);
            }
            tx.put(&k, &packed)?;
            self.commit(tx)?;
            Ok(true)
        })
    }
    /// Writes an encrypted avatar cache entry unconditionally (test helper).
    #[cfg(test)]
    pub fn put_cached_avatar(&self, account: &str, email: &str, entry: &crate::avatar::AvatarCacheEntry) -> Result<()> {
        let rev = self.avatar_purge_rev(account)?;
        let _ = self.put_cached_avatar_if_rev(account, email, entry, rev)?;
        Ok(())
    }
    /// Looks up a stored contact matching `email` (case-insensitive) via the O(1)
    /// keyed HMAC `contact` index instead of decrypting every contact record.
    /// Returns `(contact_json, belongs_to_account)` where `belongs_to_account` is true
    /// when found in `account`'s own contacts (not the fallback `__local__` contacts).
    pub fn contact_for_email(&self, account: &str, email: &str) -> Result<Option<(Value, bool)>> {
        if !crate::avatar::address_photo_eligible(email) {
            return Ok(None);
        }
        let target = crate::avatar::normalize_email(email);
        if target.is_empty() || target.len() > 320 || target.chars().any(char::is_control) {
            return Ok(None);
        }
        self.ensure_contact_index()?;
        let tag = self.contact_tag(&target);
        let scopes: Vec<(&str, bool)> = if account == crate::calendar::LOCAL || account.is_empty() {
            vec![(crate::calendar::LOCAL, true)]
        } else {
            vec![(account, true), (crate::calendar::LOCAL, false)]
        };
        for (scope, own) in scopes {
            for hit in self.rows(key(&["contact", scope, &tag])) {
                let (k, _) = hit?;
                let parts = split_key(&k);
                if parts.len() < 4 {
                    continue;
                }
                let id = String::from_utf8_lossy(parts[3]);
                let rk = Self::record_key(scope, "people", &id);
                if let Some(raw) = self.db.get(&rk)? {
                    let v = self.unpack(&raw)?;
                    let matched = v["emailAddresses"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .any(|e| {
                            let raw_addr = val(e, "/address");
                            crate::avatar::address_photo_eligible(&raw_addr)
                                && crate::avatar::normalize_email(&raw_addr) == target
                        })
                        || {
                            let raw_direct = val(&v, "/email");
                            crate::avatar::address_photo_eligible(&raw_direct)
                                && crate::avatar::normalize_email(&raw_direct) == target
                        };
                    if matched {
                        return Ok(Some((v, own)));
                    }
                }
            }
        }
        Ok(None)
    }
    /// Lists matching `(display_name, email)` pairs for compose autocomplete from
    /// saved contacts and recent non-junk, non-suspicious mail correspondents.
    #[cfg(test)]
    pub fn autocomplete_people(&self, account: &str, query: &str, limit: usize) -> Result<Vec<(String, String)>> {
        Ok(self
            .autocomplete_people_with_eligibility(account, query, limit)?
            .into_iter()
            .map(|(name, addr, _)| (name, addr))
            .collect())
    }
    /// Lists matching `(display_name, email, avatar_eligible)` tuples for compose autocomplete.
    /// Non-junk, non-suspicious Outlook/IMAP correspondents remain selectable as candidates
    /// even before `verdictKnown` is populated; only their remote avatar lookup is gated
    /// (`avatar_eligible == false`) until classified and `Signed`.
    pub fn autocomplete_people_with_eligibility(
        &self,
        account: &str,
        query: &str,
        limit: usize,
    ) -> Result<Vec<(String, String, bool)>> {
        let q = query.trim().to_lowercase();
        if q.is_empty() || limit == 0 {
            return Ok(vec![]);
        }
        let mut out: Vec<(String, String, bool)> = Vec::new();
        let mut seen = std::collections::HashSet::<String>::new();
        let scopes: Vec<&str> = if account == crate::calendar::LOCAL {
            vec![account]
        } else {
            vec![account, crate::calendar::LOCAL]
        };
        for scope in scopes {
            for hit in self.rows(key(&["record", scope, "people"])) {
                let v = self.unpack(&hit?.1)?;
                let name = val(&v, "/displayName");
                for e in v["emailAddresses"].as_array().into_iter().flatten() {
                    let addr = val(e, "/address").trim().to_owned();
                    let norm = crate::avatar::normalize_email(&addr);
                    if norm.is_empty() || seen.contains(&norm) {
                        continue;
                    }
                    if name.to_lowercase().contains(&q) || norm.contains(&q) {
                        seen.insert(norm);
                        out.push((
                            if name.is_empty() { addr.clone() } else { name.clone() },
                            addr,
                            true,
                        ));
                        if out.len() >= limit {
                            return Ok(out);
                        }
                    }
                }
            }
        }
        // Supplement with recent senders from non-Junk, non-suspicious mail briefs.
        // Never drop unclassified/unverified Outlook senders from the candidate list;
        // gate ONLY their avatar eligibility (`avatar_eligible`) on classified + verdictKnown + Signed.
        if account != crate::calendar::LOCAL {
            let cfg = self.try_config(account)?.unwrap_or(Value::Null);
            let recv_provider = crate::pictures::ReceivingProvider::from_account_config(&cfg);
            let mut junk_folders = std::collections::HashSet::<String>::new();
            for f in cfg["folders"].as_array().into_iter().flatten() {
                if val(f, "/role").eq_ignore_ascii_case("junk") {
                    junk_folders.insert(val(f, "/id"));
                }
            }
            for hit in self.rows(key(&["brief", account])).take(400) {
                let v = self.unpack(&hit?.1)?;
                if v["suspicious"] == true {
                    continue;
                }
                let folder = val(&v, "/folder");
                if junk_folders.contains(&folder)
                    || crate::pictures::is_junk_folder(&folder, "", recv_provider)
                {
                    continue;
                }
                let addr = val(&v, "/address").trim().to_owned();
                let norm = crate::avatar::normalize_email(&addr);
                if norm.is_empty() || seen.contains(&norm) {
                    continue;
                }
                if self.is_blocked_sender(account, &norm).unwrap_or(false) {
                    continue;
                }
                let name = val(&v, "/sender");
                if name.to_lowercase().contains(&q) || norm.contains(&q) {
                    let picture_blocked = self.is_picture_blocked(account, &norm).unwrap_or(false);
                    let authorship = crate::avatar::AuthorshipVerdict::parse(&val(&v, "/authorship"));
                    let avatar_eligible = !picture_blocked
                        && v["policyClassified"] == true
                        && v["verdictKnown"] == true
                        && authorship.allows_verified_photo();
                    seen.insert(norm);
                    out.push((
                        if name.is_empty() { addr.clone() } else { name },
                        addr,
                        avatar_eligible,
                    ));
                    if out.len() >= limit {
                        break;
                    }
                }
            }
        }
        Ok(out)
    }
    /// Remembered Calendar view (Day, Work week, Week, Month, Agenda; defaults to Month).
    pub fn calendar_view(&self) -> Result<crate::calendar::CalendarView> {
        Ok(match self.db.get(key(&["settings", "calendar-view"]))? {
            Some(bytes) => crate::calendar::CalendarView::parse(&String::from_utf8_lossy(&bytes)),
            None => crate::calendar::CalendarView::Month,
        })
    }
    pub fn set_calendar_view(&self, view: crate::calendar::CalendarView) -> Result<()> {
        self.db.put(key(&["settings", "calendar-view"]), view.as_str().as_bytes())?;
        Ok(())
    }
    /// The ribbon commands the user unpinned, comma-separated.
    pub fn ribbon_hidden(&self) -> Result<String> {
        Ok(self.db.get(key(&["settings", "ribbon-hidden"]))?
            .map(|bytes| String::from_utf8_lossy(&bytes).into_owned()).unwrap_or_default())
    }
    pub fn set_ribbon_hidden(&self, hidden: &str) -> Result<()> {
        self.db.put(key(&["settings", "ribbon-hidden"]), hidden.as_bytes())?;
        Ok(())
    }
    /// Reading-pane zoom percentage (70..=200, default 100).
    pub fn mail_zoom(&self) -> Result<i32> {
        Ok(self
            .db
            .get(key(&["settings", "mail-zoom"]))?
            .and_then(|bytes| String::from_utf8_lossy(&bytes).trim().parse::<i32>().ok())
            .unwrap_or(100)
            .clamp(70, 200))
    }
    pub fn set_mail_zoom(&self, percent: i32) -> Result<()> {
        let clamped = percent.clamp(70, 200);
        self.db.put(key(&["settings", "mail-zoom"]), clamped.to_string().as_bytes())?;
        Ok(())
    }
    /// Active message list sort (`field:dir`, default `date:desc`).
    pub fn mail_sort(&self) -> Result<crate::list_sort::MailSort> {
        Ok(self
            .db
            .get(key(&["settings", "mail-sort"]))?
            .map(|bytes| crate::list_sort::MailSort::parse(&String::from_utf8_lossy(&bytes)))
            .unwrap_or_default())
    }
    pub fn set_mail_sort(&self, sort: crate::list_sort::MailSort) -> Result<()> {
        self.db.put(key(&["settings", "mail-sort"]), sort.encode().as_bytes())?;
        Ok(())
    }
    /// Global privacy setting: ask before downloading remote pictures for
    /// untrusted senders. Defaults to `false` (normal Inbox mail loads pictures
    /// automatically unless the message is junk, blocked, or suspicious).
    pub fn ask_before_pictures(&self) -> Result<bool> {
        Ok(self.ask_before_pictures.load(Ordering::Acquire))
    }
    /// Monotonic epoch bumped whenever any picture permission, sender-block, or
    /// global privacy toggle changes so in-flight picture jobs re-check or abort.
    pub(crate) fn picture_policy_epoch(&self) -> u64 {
        self.picture_policy_epoch.load(Ordering::Acquire)
    }
    pub(crate) fn bump_picture_policy_epoch(&self) {
        self.picture_policy_epoch.fetch_add(1, Ordering::AcqRel);
    }
    pub(crate) fn bimi_policy_epoch(&self) -> u64 {
        self.bimi_policy_epoch.load(Ordering::Acquire)
    }
    pub(crate) fn bump_bimi_policy_epoch(&self) {
        self.bimi_policy_epoch.fetch_add(1, Ordering::AcqRel);
    }
    pub(crate) fn bimi_message_stamp(&self, account: &str, id: &str) -> u64 {
        self.bimi_message_stamps
            .read()
            .ok()
            .and_then(|m| m.get(&(account.to_owned(), id.to_owned())).copied())
            .unwrap_or(0)
    }
    /// True while a transaction modifying `(account, id)`'s BIMI-relevant fields
    /// is mid-commit (between entering `inner.commit()` and finishing the
    /// post-commit stamp bump), forcing cache lookups to miss cleanly.
    pub(crate) fn is_bimi_message_pending(&self, account: &str, id: &str) -> bool {
        if self.bimi_pending_count.load(Ordering::Acquire) == 0 {
            return false;
        }
        self.bimi_pending_commits
            .read()
            .ok()
            .and_then(|m| m.get(&(account.to_owned(), id.to_owned())).copied())
            .is_some_and(|c| c > 0)
    }
    fn note_bimi_message_observed(&self, account: &str, id: &str) {
        const OBSERVED_CAP: usize = 16_384;
        if account.is_empty() || id.is_empty() {
            return;
        }
        let key = (account.to_owned(), id.to_owned());
        if let Ok(obs) = self.bimi_observed_messages.read() {
            if obs.contains(&key) {
                return;
            }
        }
        if let Ok(mut obs) = self.bimi_observed_messages.write() {
            if obs.len() >= OBSERVED_CAP && !obs.contains(&key) {
                obs.clear();
                self.bump_bimi_policy_epoch();
            }
            obs.insert(key);
        }
    }
    fn is_bimi_message_observed(&self, account: &str, id: &str) -> bool {
        let key = (account.to_owned(), id.to_owned());
        if self
            .bimi_observed_messages
            .read()
            .ok()
            .is_some_and(|obs| obs.contains(&key))
        {
            return true;
        }
        self.bimi_message_stamps
            .read()
            .ok()
            .is_some_and(|m| m.contains_key(&key))
    }
    pub(crate) fn bimi_effective_stamp(&self, account: &str, id: &str, sender: &str) -> u64 {
        self.note_bimi_message_observed(account, id);
        let msg = self.bimi_message_stamp(account, id);
        let norm = sender.trim().to_ascii_lowercase();
        let mut h = msg.wrapping_mul(0x9E37_79B9_7F4A_7C15);
        let mut any_nonzero = msg != 0;
        if !norm.is_empty() {
            if let Ok(m) = self.bimi_sender_stamps.read() {
                if let Some(&a) = m.get(&(account.to_owned(), norm.clone())) {
                    if a != 0 {
                        any_nonzero = true;
                        h ^= a.wrapping_mul(0xBF58_476D_1CE4_E5B9);
                    }
                }
                // Fold stamps for the exact domain AND every parent domain suffix
                // (e.g. `news.example.com` and `example.com`) so blocking `@example.com`
                // or removing a safe override invalidates every covered subdomain immediately.
                if let Some((_, raw_dom)) = norm.rsplit_once('@') {
                    let mut cur = raw_dom.trim_start_matches('@').trim_end_matches('.');
                    let mut depth: u64 = 1;
                    while !cur.is_empty() {
                        if let Some(&d) = m.get(&(account.to_owned(), cur.to_owned())) {
                            if d != 0 {
                                any_nonzero = true;
                                h = h.rotate_left(7)
                                    ^ d.wrapping_mul(0x94D0_49BB_1331_11EB ^ depth.wrapping_mul(0x517C_C1B7_2722_0A95));
                            }
                        }
                        depth += 1;
                        match cur.split_once('.') {
                            Some((_, parent)) => cur = parent,
                            None => break,
                        }
                    }
                }
            }
        }
        if !any_nonzero {
            return 0;
        }
        let mixed = h ^ (h >> 30);
        if mixed == 0 { 1 } else { mixed }
    }
    #[cfg(test)]
    pub(crate) fn bump_bimi_message_stamp(&self, account: &str, id: &str) {
        let next = self.bimi_stamp_seq.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut m) = self.bimi_message_stamps.write() {
            let key = (account.to_owned(), id.to_owned());
            if m.len() >= 16_384 && !m.contains_key(&key) {
                m.clear();
                self.bump_bimi_policy_epoch();
            }
            m.insert(key, next);
        }
    }
    pub(crate) fn bump_bimi_message_stamps_batch(&self, stamps: &BTreeSet<(String, String)>) {
        if stamps.is_empty() {
            return;
        }
        const CAP: usize = 16_384;
        if let Ok(mut m) = self.bimi_message_stamps.write() {
            let new_keys = stamps.iter().filter(|k| !m.contains_key(*k)).count();
            if m.len() + new_keys > CAP {
                m.clear();
                self.bump_bimi_policy_epoch();
                return;
            }
            let base = self
                .bimi_stamp_seq
                .fetch_add(stamps.len() as u64, Ordering::AcqRel);
            for (idx, key) in stamps.iter().enumerate() {
                m.insert(key.clone(), base + idx as u64 + 1);
            }
        }
    }
    #[cfg(test)]
    pub fn bimi_message_stamp_count(&self) -> usize {
        self.bimi_message_stamps
            .read()
            .map(|m| m.len())
            .unwrap_or(0)
    }
    #[cfg(test)]
    pub fn set_before_bimi_commit_hook(
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        BEFORE_TX_COMMIT_HOOK.set(Some((entered, release)));
    }
    #[cfg(test)]
    pub fn set_after_bimi_commit_before_bump_hook(
        entered: std::sync::mpsc::Sender<()>,
        release: std::sync::mpsc::Receiver<()>,
    ) {
        AFTER_TX_COMMIT_BEFORE_BUMP_HOOK.set(Some((entered, release)));
    }
    #[cfg(test)]
    pub fn test_write_mail_then_drop_uncommitted(
        &self,
        account: &str,
        id: &str,
        updated: &Value,
    ) -> Result<()> {
        let old = self.record(account, "Mail", id).ok();
        let tx = self.tx();
        self.write_mail(&tx, account, id, old.as_ref(), updated)?;
        drop(tx);
        Ok(())
    }
    pub(crate) fn bump_bimi_sender_stamp(&self, account: &str, sender_or_domain: &str) {
        let norm = sender_or_domain
            .trim()
            .trim_start_matches('@')
            .to_ascii_lowercase();
        if norm.is_empty() {
            return;
        }
        let next = self.bimi_stamp_seq.fetch_add(1, Ordering::AcqRel) + 1;
        if let Ok(mut m) = self.bimi_sender_stamps.write() {
            let key = (account.to_owned(), norm);
            if m.len() >= 4_096 && !m.contains_key(&key) {
                m.clear();
                self.bump_bimi_policy_epoch();
            }
            m.insert(key, next);
        }
    }
    fn bump_bimi_senders_diff(
        &self,
        account: &str,
        old_senders: &crate::junk::Senders,
        new_senders: &crate::junk::Senders,
    ) {
        for (old_list, new_list) in [
            (&old_senders.blocked, &new_senders.blocked),
            (&old_senders.safe, &new_senders.safe),
        ] {
            for entry in old_list {
                if !new_list.iter().any(|n| n.eq_ignore_ascii_case(entry)) {
                    self.bump_bimi_sender_stamp(account, entry);
                }
            }
            for entry in new_list {
                if !old_list.iter().any(|o| o.eq_ignore_ascii_case(entry)) {
                    self.bump_bimi_sender_stamp(account, entry);
                }
            }
        }
    }
    /// Publishes the Privacy toggle synchronously to shared state on the UI
    /// thread (no disk I/O) and returns the monotonic publication revision so
    /// the background persistence worker rejects superseded writes and never
    /// clobbers the live runtime atomic.
    pub fn publish_ask_before_pictures(&self, ask: bool) -> u64 {
        self.ask_before_pictures.store(ask, Ordering::Release);
        self.bump_picture_policy_epoch();
        self.ask_before_pictures_rev.fetch_add(1, Ordering::AcqRel) + 1
    }
    /// Persists a previously published Privacy toggle to disk ONLY (never
    /// writes the runtime atomic), skipping writes superseded by a newer UI toggle.
    pub fn persist_ask_before_pictures(&self, ask: bool, rev: u64) -> Result<()> {
        if rev != 0 && self.ask_before_pictures_rev.load(Ordering::Acquire) != rev {
            return Ok(());
        }
        self.db.put(
            key(&["settings", "ask-before-pictures"]),
            if ask { b"1" } else { b"0" },
        )?;
        Ok(())
    }
    #[cfg(test)]
    pub fn set_ask_before_pictures(&self, ask: bool) -> Result<()> {
        let rev = self.publish_ask_before_pictures(ask);
        self.persist_ask_before_pictures(ask, rev)
    }
    /// Opt-in: ask before loading pictures from senders the user has never
    /// written to (default `false`, SEC-16).
    pub fn ask_pictures_unknown_senders(&self) -> Result<bool> {
        Ok(self.ask_pictures_unknown_senders.load(Ordering::Acquire))
    }
    pub fn publish_ask_pictures_unknown_senders(&self, ask: bool) -> u64 {
        self.ask_pictures_unknown_senders.store(ask, Ordering::Release);
        self.bump_picture_policy_epoch();
        self.bump_bimi_policy_epoch();
        self.ask_pictures_unknown_senders_rev.fetch_add(1, Ordering::AcqRel) + 1
    }
    pub fn persist_ask_pictures_unknown_senders(&self, ask: bool, rev: u64) -> Result<()> {
        if rev != 0 && self.ask_pictures_unknown_senders_rev.load(Ordering::Acquire) != rev {
            return Ok(());
        }
        self.db.put(
            key(&["settings", "ask-pictures-unknown-senders"]),
            if ask { b"1" } else { b"0" },
        )?;
        Ok(())
    }
    #[cfg(test)]
    pub fn set_ask_pictures_unknown_senders(&self, ask: bool) -> Result<()> {
        let rev = self.publish_ask_pictures_unknown_senders(ask);
        self.persist_ask_pictures_unknown_senders(ask, rev)
    }
    /// Optional SOCKS5 or HTTP proxy URL for picture fetches only (empty = off, SEC-16).
    pub fn picture_proxy(&self) -> Result<String> {
        Ok(self.picture_proxy.lock().unwrap_or_else(|e| e.into_inner()).clone())
    }
    pub fn publish_picture_proxy(&self, raw: &str) -> Result<(String, u64)> {
        let normalized = match crate::privacy::parse_picture_proxy(raw)? {
            crate::privacy::PictureFetchRoute::Direct => String::new(),
            crate::privacy::PictureFetchRoute::UserProxy(u) => u,
        };
        *self.picture_proxy.lock().unwrap_or_else(|e| e.into_inner()) = normalized.clone();
        self.bump_picture_policy_epoch();
        let rev = self.picture_proxy_rev.fetch_add(1, Ordering::AcqRel) + 1;
        Ok((normalized, rev))
    }
    pub fn persist_picture_proxy(&self, normalized: &str, rev: u64) -> Result<()> {
        if rev != 0 && self.picture_proxy_rev.load(Ordering::Acquire) != rev {
            return Ok(());
        }
        let k = key(&["settings", "picture-proxy"]);
        if normalized.is_empty() {
            self.db.delete(k)?;
        } else {
            self.db.put(k, self.pack(&json!(normalized)))?;
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn set_picture_proxy(&self, raw: &str) -> Result<String> {
        let (norm, rev) = self.publish_picture_proxy(raw)?;
        self.persist_picture_proxy(&norm, rev)?;
        Ok(norm)
    }
    /// Whether BIMI sender brand logos are enabled (default `true`).
    pub fn show_sender_logos(&self) -> Result<bool> {
        Ok(self.show_sender_logos.load(Ordering::Acquire))
    }
    /// Publishes the BIMI toggle synchronously on the UI thread (no disk I/O).
    pub fn publish_show_sender_logos(&self, show: bool) -> u64 {
        self.show_sender_logos.store(show, Ordering::Release);
        self.bump_bimi_policy_epoch();
        self.show_sender_logos_rev.fetch_add(1, Ordering::AcqRel) + 1
    }
    /// Persists a previously published BIMI toggle to disk, skipping superseded writes.
    pub fn persist_show_sender_logos(&self, show: bool, rev: u64) -> Result<()> {
        if rev != 0 && self.show_sender_logos_rev.load(Ordering::Acquire) != rev {
            return Ok(());
        }
        self.db.put(
            key(&["settings", "show-sender-logos"]),
            if show { b"1" } else { b"0" },
        )?;
        Ok(())
    }
    #[cfg(test)]
    pub fn set_show_sender_logos(&self, show: bool) -> Result<()> {
        let rev = self.publish_show_sender_logos(show);
        self.persist_show_sender_logos(show, rev)
    }
    /// Whether opt-in Cloudflare/Google DoH is enabled for BIMI DNS lookups
    /// (default `false`: system DNS resolver is used by default).
    pub fn bimi_use_doh(&self) -> Result<bool> {
        Ok(self.bimi_use_doh.load(Ordering::Acquire))
    }
    /// Publishes the opt-in BIMI DoH toggle synchronously on the UI thread (no disk I/O).
    pub fn publish_bimi_use_doh(&self, on: bool) -> u64 {
        self.bimi_use_doh.store(on, Ordering::Release);
        self.bimi_use_doh_rev.fetch_add(1, Ordering::AcqRel) + 1
    }
    /// Persists a previously published BIMI DoH toggle to disk, skipping superseded writes.
    pub fn persist_bimi_use_doh(&self, on: bool, rev: u64) -> Result<()> {
        if rev != 0 && self.bimi_use_doh_rev.load(Ordering::Acquire) != rev {
            return Ok(());
        }
        self.db.put(
            key(&["settings", "bimi-use-doh"]),
            if on { b"1" } else { b"0" },
        )?;
        Ok(())
    }
    #[cfg(test)]
    pub fn set_bimi_use_doh(&self, on: bool) -> Result<()> {
        let rev = self.publish_bimi_use_doh(on);
        self.persist_bimi_use_doh(on, rev)
    }
    /// Keyed HMAC digest for BIMI cache entries so sender domains, selectors,
    /// and CRL URLs never appear in plaintext in RocksDB keys.
    fn bimi_cache_key(&self, namespace: &str, raw_key: &str) -> Vec<u8> {
        use hmac::{Hmac, Mac};
        let mut mac = Hmac::<Sha256>::new_from_slice(&self.search_key).unwrap();
        mac.update(b"bimi-cache-v1\0");
        mac.update(namespace.as_bytes());
        mac.update(b"\0");
        mac.update(raw_key.as_bytes());
        let tag = format!("v1:{:x}", mac.finalize().into_bytes());
        key(&["bimi", &tag])
    }
    /// Reads an encrypted per-domain BIMI cache entry without touching `revision`.
    pub fn get_bimi_cache(&self, cache_key: &str) -> Result<Option<Value>> {
        let Some(raw) = self.db.get(self.bimi_cache_key("domain", cache_key))? else {
            return Ok(None);
        };
        Ok(Some(self.unpack(&raw)?))
    }
    /// Writes an encrypted per-domain BIMI cache entry without touching `revision`.
    pub fn put_bimi_cache(&self, cache_key: &str, value: &Value) -> Result<()> {
        self.db
            .put(self.bimi_cache_key("domain", cache_key), self.pack(value))?;
        Ok(())
    }
    /// Deletes an encrypted per-domain BIMI cache entry (e.g. when its cached
    /// PNG payload fails decoding).
    pub fn delete_bimi_cache(&self, cache_key: &str) -> Result<()> {
        self.db.delete(self.bimi_cache_key("domain", cache_key))?;
        Ok(())
    }
    /// Reads an encrypted CRL cache entry (keyed by HMAC of CRL URL).
    pub fn get_bimi_crl_cache(&self, crl_url: &str) -> Result<Option<Value>> {
        let Some(raw) = self.db.get(self.bimi_cache_key("crl", crl_url))? else {
            return Ok(None);
        };
        Ok(Some(self.unpack(&raw)?))
    }
    /// Writes an encrypted CRL cache entry (keyed by HMAC of CRL URL).
    pub fn put_bimi_crl_cache(&self, crl_url: &str, value: &Value) -> Result<()> {
        self.db
            .put(self.bimi_cache_key("crl", crl_url), self.pack(value))?;
        Ok(())
    }
    #[cfg(test)]
    pub fn debug_bimi_raw_keys(&self) -> Vec<Vec<u8>> {
        self.rows(key(&["bimi"]))
            .filter_map(|r| r.ok().map(|(k, _)| k.to_vec()))
            .collect()
    }
    /// True if `address` is one of `account`'s own configured addresses or aliases.
    pub fn is_own_address(&self, account: &str, address: &str) -> Result<bool> {
        if account.is_empty() || address.trim().is_empty() {
            return Ok(false);
        }
        let Some(raw) = self.db.get(key(&["account", account]))? else {
            return Ok(false);
        };
        let cfg = self.unpack(&raw)?;
        let own = crate::pictures::own_addresses_from_config(&cfg);
        Ok(crate::pictures::is_own_sender(address, &own))
    }
    /// Returns the verified role provenance (`Server`, `Provider`, or `NameInferred`) for
    /// `folder` in `account`'s stored folder list.
    pub fn folder_role_source(&self, account: &str, folder: &str) -> Result<crate::pictures::RoleSource> {
        if account.is_empty() || folder.is_empty() {
            return Ok(crate::pictures::RoleSource::NameInferred);
        }
        let Some(raw) = self.db.get(key(&["account", account]))? else {
            return Ok(crate::pictures::RoleSource::NameInferred);
        };
        let cfg = self.unpack(&raw)?;
        Ok(crate::pictures::folder_role_and_source_in_config(&cfg, folder).1)
    }
    /// Saves the user-edited alias list for `account` inside its encrypted account config,
    /// bumping the monotonic `aliasesVersion` so late account snapshots cannot roll it back.
    pub fn set_aliases(&self, account: &str, aliases: &[String]) -> Result<Vec<String>> {
        self.set_aliases_versioned(account, aliases).map(|(a, _)| a)
    }
    /// Saves the name an account sends under and its Reply-To address. An
    /// empty name sends from the bare address; an empty Reply-To sends none.
    pub fn set_sender_identity(&self, account: &str, name: &str, reply_to: &str) -> Result<Value> {
        let name = crate::provider::mime::clean_name(name);
        let reply_to = reply_to.trim().to_owned();
        if !reply_to.is_empty() {
            let parsed = crate::provider::mime::recipients(&reply_to)?;
            if parsed.len() != 1 || reply_to.contains(['\r', '\n']) {
                return Err(crate::i18n::tr("Enter one reply-to address.").into());
            }
        }
        self.retrying(|| {
            let tx = self.tx();
            let ak = key(&["account", account]);
            let Some(raw) = tx.get_for_update(&ak, true)? else {
                return Err(crate::i18n::tr("This mailbox is no longer available.").into());
            };
            let mut cfg = self.unpack(&raw)?;
            cfg["displayName"] = json!(name);
            cfg["replyTo"] = json!(reply_to);
            tx.put(&ak, self.pack(&cfg))?;
            self.commit(tx)?;
            Ok(())
        })?;
        Ok(json!({"displayName":name,"replyTo":reply_to}))
    }
    /// Saves the user-edited alias list and returns `(normalized_aliases, new_version)`.
    pub fn set_aliases_versioned(&self, account: &str, aliases: &[String]) -> Result<(Vec<String>, u64)> {
        let mut out = Vec::new();
        let mut version = 0u64;
        self.retrying(|| {
            let tx = self.tx();
            let ak = key(&["account", account]);
            let Some(raw) = tx.get_for_update(&ak, true)? else {
                return Err(crate::i18n::tr("This mailbox is no longer available.").into());
            };
            let mut cfg = self.unpack(&raw)?;
            let primary_raw = val(&cfg, "/email");
            let primary = crate::junk::normalize_address(&primary_raw)
                .unwrap_or_else(|| crate::avatar::normalize_email(&primary_raw));
            let mut clean: Vec<String> = Vec::new();
            for raw_a in aliases {
                if !crate::avatar::address_photo_eligible(raw_a) {
                    continue;
                }
                let Some(norm) = crate::junk::normalize_address(raw_a) else {
                    continue;
                };
                if norm != primary && !clean.contains(&norm) {
                    clean.push(norm);
                }
            }
            let next_ver = cfg["aliasesVersion"].as_u64().unwrap_or(0).saturating_add(1);
            cfg["aliases"] = json!(clean);
            cfg["aliasesVersion"] = json!(next_ver);
            tx.put(&ak, self.pack(&cfg))?;
            self.commit(tx)?;
            out = clean;
            version = next_ver;
            Ok(())
        })?;
        Ok((out, version))
    }
    /// Merges partial provider-synced aliases (from a reduced HTTP 400 `/me` fallback) into
    /// existing `providerAliases` for `account` so known proxy aliases are never wiped.
    pub fn merge_provider_aliases(
        &self,
        account: &str,
        aliases: &[String],
        fetched_at: Option<i64>,
    ) -> Result<Vec<String>> {
        let mut out = Vec::new();
        self.retrying(|| {
            let tx = self.tx();
            let ak = key(&["account", account]);
            let Some(raw) = tx.get_for_update(&ak, true)? else {
                return Ok(());
            };
            let mut cfg = self.unpack(&raw)?;
            let primary_raw = val(&cfg, "/email");
            let primary = crate::junk::normalize_address(&primary_raw)
                .unwrap_or_else(|| crate::avatar::normalize_email(&primary_raw));
            let mut merged: Vec<String> = Vec::new();
            let existing: Vec<String> = cfg["providerAliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            for raw_a in existing.iter().chain(aliases.iter()) {
                if !crate::avatar::address_photo_eligible(raw_a) {
                    continue;
                }
                let Some(norm) = crate::junk::normalize_address(raw_a) else {
                    continue;
                };
                if norm != primary && !merged.contains(&norm) {
                    merged.push(norm);
                }
            }
            let new_val = json!(merged);
            let mut changed = cfg["providerAliases"] != new_val;
            if changed {
                cfg["providerAliases"] = new_val;
            }
            if let Some(ts) = fetched_at {
                if cfg["providerAliasesFetchedAt"].as_i64() != Some(ts) {
                    cfg["providerAliasesFetchedAt"] = json!(ts);
                    changed = true;
                }
            }
            if changed {
                tx.put(&ak, self.pack(&cfg))?;
                self.commit(tx)?;
            }
            out = merged;
            Ok(())
        })?;
        Ok(out)
    }
    /// Replaces provider-synced aliases (`providerAliases`) for `account` without touching
    /// user-configured manual `aliases`. Passing an empty slice clears `providerAliases`.
    pub fn set_provider_aliases(
        &self,
        account: &str,
        aliases: &[String],
        fetched_at: Option<i64>,
    ) -> Result<Vec<String>> {
        let mut out = Vec::new();
        self.retrying(|| {
            let tx = self.tx();
            let ak = key(&["account", account]);
            let Some(raw) = tx.get_for_update(&ak, true)? else {
                return Ok(());
            };
            let mut cfg = self.unpack(&raw)?;
            let primary_raw = val(&cfg, "/email");
            let primary = crate::junk::normalize_address(&primary_raw)
                .unwrap_or_else(|| crate::avatar::normalize_email(&primary_raw));
            let mut clean: Vec<String> = Vec::new();
            for raw_a in aliases {
                if !crate::avatar::address_photo_eligible(raw_a) {
                    continue;
                }
                let Some(norm) = crate::junk::normalize_address(raw_a) else {
                    continue;
                };
                if norm != primary && !clean.contains(&norm) {
                    clean.push(norm);
                }
            }
            let new_val = json!(clean);
            let mut changed = cfg["providerAliases"] != new_val;
            if changed {
                cfg["providerAliases"] = new_val;
            }
            if let Some(ts) = fetched_at {
                if cfg["providerAliasesFetchedAt"].as_i64() != Some(ts) {
                    cfg["providerAliasesFetchedAt"] = json!(ts);
                    changed = true;
                }
            }
            if changed {
                tx.put(&ak, self.pack(&cfg))?;
                self.commit(tx)?;
            }
            out = clean;
            Ok(())
        })?;
        Ok(out)
    }
    /// Records the timestamp of a failed provider-alias refresh attempt so subsequent syncs
    /// back off instead of retrying every minute, without disturbing existing `providerAliases`.
    pub fn note_provider_aliases_attempt(&self, account: &str, attempted_at: i64) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            let ak = key(&["account", account]);
            let Some(raw) = tx.get_for_update(&ak, true)? else {
                return Ok(());
            };
            let mut cfg = self.unpack(&raw)?;
            if cfg["providerAliasesFetchedAt"].as_i64() != Some(attempted_at) {
                cfg["providerAliasesFetchedAt"] = json!(attempted_at);
                tx.put(&ak, self.pack(&cfg))?;
                self.commit(tx)?;
            }
            Ok(())
        })
    }
    /// Returns `Ok(Some(role))` when `folder` is found in `account`'s folder
    /// metadata (with `role` normalized to lowercase, inheriting `"junk"` for
    /// known junk folder names and junk subfolders), or `Ok(None)` when the
    /// folder or account cannot be resolved.
    pub fn folder_role(&self, account: &str, folder: &str) -> Result<Option<String>> {
        if account.is_empty() || folder.is_empty() {
            return Ok(None);
        }
        let Some(raw) = self.db.get(key(&["account", account]))? else {
            return Ok(None);
        };
        let cfg = self.unpack(&raw)?;
        let Some(folders) = cfg["folders"].as_array() else {
            return Ok(None);
        };
        let Some(entry) = folders.iter().find(|f| val(f, "/id") == folder) else {
            return Ok(None);
        };
        let role = val(entry, "/role").to_lowercase();
        if !role.is_empty() {
            return Ok(Some(role));
        }
        let name = val(entry, "/name");
        if crate::pictures::is_junk_folder_name(&name)
            || crate::pictures::is_junk_folder_name(folder)
        {
            return Ok(Some("junk".to_owned()));
        }
        // Inherit `"junk"` from any ancestor folder via `parentFolderId` chain.
        let mut parent_id = val(entry, "/parentFolderId");
        let mut visited = std::collections::HashSet::new();
        visited.insert(folder.to_owned());
        while !parent_id.is_empty() && visited.insert(parent_id.clone()) {
            let Some(parent) = folders.iter().find(|f| val(f, "/id") == parent_id) else {
                break;
            };
            let prole = val(parent, "/role").to_lowercase();
            if prole == "junk"
                || prole == "spam"
                || crate::pictures::is_junk_folder_name(&val(parent, "/name"))
            {
                return Ok(Some("junk".to_owned()));
            }
            parent_id = val(parent, "/parentFolderId");
        }
        // Inherit `"junk"` from any junk-role ancestor prefix (Graph child folders
        // format `name` as `"<parent> / <child>"`; IMAP uses `"/"` or `"."`).
        let norm_name = name.trim().to_ascii_lowercase().replace(" / ", "/");
        let norm_id = folder.trim().to_ascii_lowercase().replace(" / ", "/");
        for other in folders {
            let orole = val(other, "/role").to_lowercase();
            if orole != "junk" && orole != "spam" {
                continue;
            }
            for ancestor in [val(other, "/name"), val(other, "/id")] {
                let prefix = ancestor.trim().to_ascii_lowercase().replace(" / ", "/");
                if prefix.is_empty() {
                    continue;
                }
                for candidate in [&norm_name, &norm_id] {
                    if candidate
                        .strip_prefix(&prefix)
                        .is_some_and(|rest| rest.starts_with('/') || rest.starts_with('.'))
                    {
                        return Ok(Some("junk".to_owned()));
                    }
                }
            }
        }
        Ok(Some(String::new()))
    }
    /// Identifies the receiving mail provider for `account` so authentication
    /// headers can be matched to the provider's own `authserv-id`.
    pub fn receiving_provider(&self, account: &str) -> Result<crate::pictures::ReceivingProvider> {
        if account.is_empty() {
            return Ok(crate::pictures::ReceivingProvider::Generic);
        }
        let Some(raw) = self.db.get(key(&["account", account]))? else {
            return Ok(crate::pictures::ReceivingProvider::Generic);
        };
        let cfg = self.unpack(&raw)?;
        Ok(crate::pictures::ReceivingProvider::from_account_config(&cfg))
    }
    /// Registrable domain of the account's own address, or `None` when the
    /// account has no usable address.
    pub fn account_domain(&self, account: &str) -> Result<Option<String>> {
        if account.is_empty() {
            return Ok(None);
        }
        let Some(raw) = self.db.get(key(&["account", account]))? else {
            return Ok(None);
        };
        let cfg = self.unpack(&raw)?;
        Ok(crate::pictures::address_domain(&val(&cfg, "/email")))
    }
    /// The account's own Microsoft 365 organization, once a sync has learned
    /// it. `None` for other providers and until then.
    pub fn account_tenant(&self, account: &str) -> Result<Option<crate::pictures::OwnTenant>> {
        if account.is_empty() {
            return Ok(None);
        }
        let Some(raw) = self.db.get(key(&["account", account]))? else {
            return Ok(None);
        };
        Ok(crate::pictures::OwnTenant::from_config(&self.unpack(&raw)?))
    }
    /// Returns the account's normalized IMAP server hostname for matching
    /// `Authentication-Results` `authserv-id` on Generic IMAP accounts.
    pub fn trusted_auth_host(&self, account: &str) -> Result<Option<String>> {
        if account.is_empty() {
            return Ok(None);
        }
        let Some(raw) = self.db.get(key(&["account", account]))? else {
            return Ok(None);
        };
        let cfg = self.unpack(&raw)?;
        Ok(crate::pictures::trusted_host_name(&val(&cfg, "/imapHost")))
    }
    /// The provider name of an account ("outlook", "imap", "proton", ...), if stored.
    fn provider_of(&self, account: &str) -> Option<String> {
        self.db
            .get(key(&["account", account]))
            .ok()
            .flatten()
            .and_then(|b| self.unpack(&b).ok())
            .map(|c| val(&c, "/provider"))
            .filter(|p| !p.is_empty())
    }
    /// Stored Focused/Other sender override ("focused" or "other") for `address`.
    #[cfg(test)]
    pub fn sender_override(&self, account: &str, address: &str) -> Result<Option<String>> {
        let addr = crate::rules::fold_address_raw(crate::junk::RawSender::new(address).as_raw());
        if addr.is_empty() {
            return Ok(None);
        }
        match self.db.get(key(&["override", account, &self.override_tag(&addr)]))? {
            Some(raw) => {
                let v = self.unpack(&raw)?;
                Ok(crate::focused::normalize(&val(&v, "/classifyAs")).map(str::to_owned))
            }
            None => Ok(None),
        }
    }
    fn sender_override_tx(&self, tx: &Tx, account: &str, address: &str) -> Result<Option<String>> {
        let addr = crate::rules::fold_address_raw(crate::junk::RawSender::new(address).as_raw());
        if addr.is_empty() {
            return Ok(None);
        }
        match tx.get(key(&["override", account, &self.override_tag(&addr)]))? {
            Some(raw) => {
                let v = self.unpack(&raw)?;
                Ok(crate::focused::normalize(&val(&v, "/classifyAs")).map(str::to_owned))
            }
            None => Ok(None),
        }
    }
    /// Current override version for `account`: a sync started at this version
    /// may replace cached overrides only while the version is unchanged.
    pub fn override_version(&self, account: &str) -> u64 {
        self.override_versions
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(account)
            .copied()
            .unwrap_or(0)
    }
    /// Marks that a user-initiated Focused Inbox override change is starting for
    /// `account`, invalidating any in-flight sync's override snapshot.
    pub fn begin_override_change(&self, account: &str) -> u64 {
        let mut versions = self.override_versions.lock().unwrap_or_else(|e| e.into_inner());
        let v = versions.entry(account.to_owned()).or_insert(0);
        *v += 1;
        *v
    }
    /// Persists a per-sender Focused/Other override ("Always move to Focused/Other"),
    /// taking a [`RawSender`] so Kelvin/confusable characters never fold into a different user (X2).
    pub fn set_sender_override_raw(
        &self,
        account: &str,
        sender: crate::junk::RawSender<'_>,
        name: &str,
        classify_as: &str,
        remote_id: Option<&str>,
    ) -> Result<()> {
        let addr = crate::rules::fold_address_raw(sender.as_raw());
        if addr.is_empty() {
            return Err(crate::i18n::tr("Missing sender address.").into());
        }
        let Some(classify_as) = crate::focused::normalize(classify_as) else {
            return Err(crate::i18n::tr("Unknown inbox tab.").into());
        };
        let mut record = json!({
            "address": addr,
            "name": name.trim(),
            "classifyAs": classify_as,
        });
        if let Some(rid) = remote_id.filter(|r| !r.is_empty()) {
            record["remoteId"] = json!(rid);
        }
        let k = key(&["override", account, &self.override_tag(&addr)]);
        let mut versions = self.override_versions.lock().unwrap_or_else(|e| e.into_inner());
        self.retrying(|| {
            let tx = self.tx();
            if let Some(existing) = tx.get_for_update(&k, true)? {
                if self.unpack(&existing).ok().as_ref() == Some(&record) {
                    return Ok(());
                }
            }
            tx.put(&k, self.pack(&record))?;
            self.commit(tx)
        })?;
        let v = versions.entry(account.to_owned()).or_insert(0);
        *v += 1;
        Ok(())
    }
    /// Persists a per-sender Focused/Other override ("Always move to Focused/Other").
    #[cfg(test)]
    pub fn set_sender_override(
        &self,
        account: &str,
        address: &str,
        name: &str,
        classify_as: &str,
        remote_id: Option<&str>,
    ) -> Result<()> {
        self.set_sender_override_raw(
            account,
            crate::junk::RawSender::new(address),
            name,
            classify_as,
            remote_id,
        )
    }
    /// Synchronizes cached sender overrides for `account` with the list returned
    /// by Microsoft Graph. Drops stale sync snapshots overtaken by a concurrent
    /// user override (`read_at`), retries transient lock conflicts, and diffs
    /// before committing so unchanged lists never bump `revision`.
    pub fn sync_sender_overrides(
        &self,
        account: &str,
        overrides: &[Value],
        read_at: Option<u64>,
    ) -> Result<bool> {
        let mut desired: std::collections::BTreeMap<Vec<u8>, Value> = Default::default();
        for item in overrides {
            let raw_str = val(item, "/senderEmailAddress/address");
            let addr = crate::rules::fold_address_raw(crate::junk::RawSender::new(&raw_str).as_raw());
            let Some(tab) = crate::focused::normalize(&val(item, "/classifyAs")) else {
                continue;
            };
            if addr.is_empty() {
                continue;
            }
            let mut record = json!({
                "address": addr,
                "name": val(item, "/senderEmailAddress/name").trim(),
                "classifyAs": tab,
            });
            let rid = val(item, "/id");
            if !rid.is_empty() {
                record["remoteId"] = json!(rid);
            }
            desired.insert(key(&["override", account, &self.override_tag(&addr)]), record);
        }
        let versions = self.override_versions.lock().unwrap_or_else(|e| e.into_inner());
        let current = versions.get(account).copied().unwrap_or(0);
        if read_at.is_some_and(|seen| seen != current) {
            return Ok(false);
        }
        let changed = self.retrying(|| {
            let tx = self.tx();
            let existing_keys = self.tx_keys(&tx, key(&["override", account]))?;
            let mut existing: std::collections::BTreeMap<Vec<u8>, Option<Value>> = Default::default();
            for k in existing_keys {
                let val = tx
                    .get_for_update(&k, true)?
                    .and_then(|raw| self.unpack(&raw).ok());
                existing.insert(k.to_vec(), val);
            }
            let mut deletes: Vec<Vec<u8>> = vec![];
            for k in existing.keys() {
                if !desired.contains_key(k) {
                    deletes.push(k.clone());
                }
            }
            let mut puts: Vec<(&Vec<u8>, &Value)> = vec![];
            for (k, rec) in &desired {
                let same = existing
                    .get(k)
                    .and_then(|opt| opt.as_ref())
                    .is_some_and(|old| old == rec);
                if !same {
                    puts.push((k, rec));
                }
            }
            if deletes.is_empty() && puts.is_empty() {
                return Ok(false);
            }
            for k in deletes {
                tx.delete(k)?;
            }
            for (k, rec) in puts {
                tx.put(k, self.pack(rec))?;
            }
            self.commit(tx)?;
            Ok(true)
        })?;
        Ok(changed)
    }
    /// Lists every stored Focused Inbox sender override for `account`.
    #[cfg(test)]
    pub fn list_sender_overrides(&self, account: &str) -> Result<Vec<Value>> {
        self.rows(key(&["override", account]))
            .map(|row| self.unpack(&row?.1))
            .collect()
    }
    /// Moves every message in `folder` (Inbox) from `sender` to `classify_as`.
    pub fn reclassify_sender_in_inbox_raw(
        &self,
        account: &str,
        folder: &str,
        sender: crate::junk::RawSender<'_>,
        classify_as: &str,
        queue_remote: bool,
    ) -> Result<usize> {
        self.reclassify_sender_in_inbox_in(
            account,
            folder,
            sender.as_raw(),
            classify_as,
            queue_remote,
            RECLASSIFY_BATCH,
        )
    }
    /// Moves every message in `folder` (Inbox) from `address` to `classify_as`.
    /// Processes matching records in bounded sorted batches with per-batch
    /// commit and lock-conflict retry so large senders never hold one huge
    /// transaction and partial progress survives retries cleanly.
    #[cfg(test)]
    pub fn reclassify_sender_in_inbox(
        &self,
        account: &str,
        folder: &str,
        address: &str,
        classify_as: &str,
        queue_remote: bool,
    ) -> Result<usize> {
        self.reclassify_sender_in_inbox_raw(
            account,
            folder,
            crate::junk::RawSender::new(address),
            classify_as,
            queue_remote,
        )
    }
    /// Like [`Self::reclassify_sender_in_inbox`], with an explicit transaction batch size.
    pub fn reclassify_sender_in_inbox_in(
        &self,
        account: &str,
        folder: &str,
        address: &str,
        classify_as: &str,
        queue_remote: bool,
        batch_size: usize,
    ) -> Result<usize> {
        let addr = crate::rules::fold_address_raw(crate::junk::RawSender::new(address).as_raw());
        let Some(target) = crate::focused::normalize(classify_as) else {
            return Err(crate::i18n::tr("Unknown inbox tab.").into());
        };
        if addr.is_empty() || folder.is_empty() {
            return Ok(0);
        }
        let snapshot = self.db.snapshot();
        let prefix = key(&["list", account, folder]);
        let mut bounds = ReadOptions::default();
        bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let mut ids = vec![];
        for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
            let Some(bytes) = snapshot.get(hit?.1)? else { continue };
            let brief = self.unpack(&bytes)?;
            if crate::rules::fold_address_raw(&val(&brief, "/address")) == addr {
                let id = val(&brief, "/id");
                if !id.is_empty() {
                    ids.push(id);
                }
            }
        }
        if ids.is_empty() {
            return Ok(0);
        }
        Self::sort_mail_ids_by_key(account, &mut ids);
        ids.dedup();
        let mut total_changed = 0usize;
        for chunk in ids.chunks(batch_size.max(1)) {
            let moved = self.retrying(|| {
                let tx = self.tx();
                // Lock all record keys up front in sorted order before acquiring any
                // shared sequence/convstat/tabstat locks to prevent AB-BA deadlocks.
                let mut locked = Vec::with_capacity(chunk.len());
                for id in chunk {
                    let Some(bytes) = tx.get_for_update(Self::record_key(account, "Mail", id), true)? else {
                        continue;
                    };
                    locked.push((id.as_str(), self.unpack(&bytes)?));
                }
                let mut ctx = WriteBatchCtx::default();
                let mut changed = 0;
                for (id, old) in &locked {
                    if old["folder"] != folder || old["pendingPurge"].is_string()
                        || crate::rules::fold_address_raw(
                            crate::junk::RawSender::from_message(old).as_raw(),
                        ) != addr
                    {
                        continue;
                    }
                    if crate::focused::classification_of(old) == target
                        && old["inferenceClassification"].as_str() == Some(target)
                    {
                        continue;
                    }
                    let mut msg = old.clone();
                    msg["inferenceClassification"] = json!(target);
                    if queue_remote && account != "sample" {
                        ctx.queued.push((
                            account.to_owned(),
                            (*id).to_owned(),
                            json!({"type":"classify","value":target}),
                        ));
                    }
                    self.write_mail_with(&tx, account, id, Some(old), &msg, &mut ctx)?;
                    changed += 1;
                }
                if changed > 0 {
                    self.flush_batch_ctx(&tx, &mut ctx)?;
                    self.commit(tx)?;
                }
                Ok(changed)
            })?;
            total_changed += moved;
        }
        Ok(total_changed)
    }
    /// True if the user has previously sent mail to `address` from `account`.
    pub fn is_correspondent(&self, account: &str, address: &str) -> Result<bool> {
        let Some(tk) = crate::junk::RawSender::new(address).trust_key() else {
            return Ok(false);
        };
        Ok(self.db.get(key(&["correspondent", account, &self.correspondent_tag(tk.as_str())]))?.is_some())
    }
    /// True if `address` appears in the address book (`people`) for `account`
    /// or in the local profile address book, via the O(1) keyed HMAC index.
    pub fn is_contact(&self, account: &str, address: &str) -> Result<bool> {
        if !crate::avatar::address_photo_eligible(address) {
            return Ok(false);
        }
        let addr = crate::avatar::normalize_email(address);
        if addr.is_empty() || addr.len() > 320 || addr.chars().any(char::is_control) {
            return Ok(false);
        }
        self.ensure_contact_index()?;
        let tag = self.contact_tag(&addr);
        let scopes: &[&str] = if account == crate::calendar::LOCAL || account.is_empty() {
            &[crate::calendar::LOCAL]
        } else {
            &[account, crate::calendar::LOCAL]
        };
        for scope in scopes {
            if self.rows(key(&["contact", scope, &tag])).next().transpose()?.is_some() {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn is_correspondent_tx(&self, tx: &Tx, account: &str, address: &str) -> Result<bool> {
        let Some(tk) = crate::junk::RawSender::new(address).trust_key() else {
            return Ok(false);
        };
        Ok(tx.get(key(&["correspondent", account, &self.correspondent_tag(tk.as_str())]))?.is_some())
    }
    #[cfg(test)]
    pub fn note_correspondents(&self, account: &str, addresses: &[String]) -> Result<()> {
        let raw: Vec<crate::junk::RawSender<'_>> =
            addresses.iter().map(|a| crate::junk::RawSender::new(a)).collect();
        self.note_correspondents_raw(account, &raw)
    }
    /// Records recipients the user sent mail to as correspondents for `account`,
    /// accepting [`RawSender`] entries and deriving `TrustKey` here so confusable
    /// addresses are never persisted as trusted correspondents (X2).
    pub fn note_correspondents_raw(
        &self,
        account: &str,
        addresses: &[crate::junk::RawSender<'_>],
    ) -> Result<()> {
        let trusted: Vec<crate::junk::TrustKey> = addresses
            .iter()
            .filter_map(|raw| raw.trust_key())
            .collect();
        let mut keys: Vec<Vec<u8>> = trusted
            .iter()
            .map(|tk| key(&["correspondent", account, &self.correspondent_tag(tk.as_str())]))
            .collect();
        keys.sort();
        keys.dedup();
        let mut dom_entries: std::collections::BTreeMap<Vec<u8>, String> = Default::default();
        for tk in &trusted {
            if let Some((_, dom)) = tk.as_str().rsplit_once('@') {
                if let Some((skel, ascii_reg)) = crate::lookalike::domain_skeleton_and_ascii(dom) {
                    dom_entries.insert(
                        key(&["correspondent_dom", account, &self.correspondent_domain_tag(&skel)]),
                        ascii_reg,
                    );
                }
            }
        }
        if keys.is_empty() && dom_entries.is_empty() {
            return Ok(());
        }
        let changed = self.retrying(|| {
            let tx = self.tx();
            let mut added = false;
            for k in &keys {
                if tx.get(k)?.is_none() {
                    tx.put(k, b"1")?;
                    added = true;
                }
            }
            for (k, domain) in &dom_entries {
                if tx.get(k)?.is_none() {
                    tx.put(k, self.pack(&json!(domain)))?;
                    added = true;
                }
            }
            if added {
                tx.commit()?;
            }
            Ok(added)
        })?;
        if changed {
            self.calendar_changed();
        }
        Ok(())
    }
    /// All local rules for `account` matching `query`, in execution order.
    pub fn rule_entries(
        &self,
        account: &str,
        query: &str,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        let mut out = vec![];
        let query = crate::search::normalize(query);
        let rule_config = self.try_config(account)?.unwrap_or_default();
        let rule_folders: Vec<(String, String, String, bool)> = rule_config["folders"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|f| (val(f, "/id"), val(f, "/name"), val(f, "/role"), f["virtual"] == true))
            .collect();
        let rule_email = val(&rule_config, "/email");
        for v in self.rules(account)? {
            if cancelled() {
                break;
            }
            let deleted = crate::rules::aims_at_deleted(&rule_config, &v);
            let applies = crate::rules::format_rule_folder_scope(&v, &rule_folders);
            let scope_text = if rule_email.is_empty() {
                crate::i18n::tr1("Applies to: {}", &crate::bidi::safe_identity(&applies))
            } else {
                crate::i18n::tr2(
                    "{} · Applies to: {}",
                    &crate::bidi::safe_address(&rule_email),
                    &crate::bidi::safe_identity(&applies),
                )
            };
            let title = display_rule_name(&v);
            let subtitle = match rule_drift_label(&v) {
                Some(drift) => format!("{drift} · {scope_text}"),
                // It does nothing until another folder is chosen.
                None if deleted => format!("{} · {scope_text}", crate::i18n::tr("Aimed at a deleted folder")),
                None => format!(
                    "{} · {}",
                    if v["paused"] == true {
                        crate::i18n::tr("Paused")
                    } else if v["enabled"] == true {
                        crate::i18n::tr("Enabled")
                    } else {
                        crate::i18n::tr("Disabled")
                    },
                    scope_text
                ),
            };
            // A rule is found by what it does too.
            let line = rule_line(&v);
            if !crate::search::normalize(&format!("{title} {subtitle} {line}")).contains(&query) {
                continue;
            }
            out.push(Entry {
                id: val(&v, "/id"),
                title,
                subtitle,
                rule_on: Some(v["enabled"] == true),
                rule_enabled: v["enabled"] == true,
                // A copy of a server rule that left part of it out, until
                // it has been looked at and turned on; a linked copy whose
                // server rule changed, is gone or has another copy; or a rule
                // paused by its send rate limit.
                rule_problem: v["paused"] == true
                    || deleted
                    || (v["enabled"] != true
                        && v["source"]["gaps"]
                            .as_array()
                            .is_some_and(|g| !g.is_empty()))
                    || rule_drift_label(&v).is_some(),
                rule_state: if v["paused"] == true || deleted {
                    "warn".to_owned()
                } else {
                    String::new()
                },
                meta: rule_drift_label(&v).unwrap_or_default().to_owned(),
                rule_source: if v["source"].is_object() {
                    v["source"].to_string()
                } else {
                    String::new()
                },
                rule_stops: if v["stop"] == true {
                    json!({"mode": v["mode"], "conditions": v["conditions"], "exceptions": v["exceptions"]}).to_string()
                } else {
                    String::new()
                },
                preview: line,
                ..Default::default()
            });
        }
        Ok(out)
    }
    /// Returns a per-message caching matcher for `known_domain_matches_skeleton`
    /// so IDN-heavy messages scan the account's contacts at most once.
    pub(crate) fn known_domain_matcher<'a>(&'a self, account: &'a str) -> KnownDomainMatcher<'a> {
        KnownDomainMatcher {
            store: self,
            account,
            results: std::cell::RefCell::new(std::collections::HashMap::new()),
            contact_domains: std::cell::RefCell::new(None),
        }
    }
    fn load_contact_domain_skeletons(&self, account: &str) -> std::collections::HashMap<String, Vec<String>> {
        let mut map: std::collections::HashMap<String, Vec<String>> = std::collections::HashMap::new();
        let scopes: &[&str] = if account == crate::calendar::LOCAL || account.is_empty() {
            &[crate::calendar::LOCAL]
        } else {
            &[account, crate::calendar::LOCAL]
        };
        let mut scanned = 0usize;
        for scope in scopes {
            for row in self.rows(key(&["record", scope, "people"])) {
                if scanned >= 2000 {
                    break;
                }
                scanned += 1;
                let Ok((_, bytes)) = row else { continue };
                let Ok(v) = self.unpack(&bytes) else { continue };
                for email in Self::contact_emails(&v) {
                    if let Some((_, dom)) = email.rsplit_once('@') {
                        if let Some((c_skel, c_ascii)) = crate::lookalike::domain_skeleton_and_ascii(dom) {
                            let entry = map.entry(c_skel).or_default();
                            if !entry.contains(&c_ascii) {
                                entry.push(c_ascii);
                            }
                        }
                    }
                }
            }
        }
        map
    }
    /// True if `skel` (a look-alike host's registrable-domain skeleton) matches
    /// a different domain that the user already corresponds with or has in
    /// contacts (SEC-05).
    #[allow(dead_code)]
    pub fn known_domain_matches_skeleton(&self, account: &str, skel: &str, ascii_domain: &str) -> bool {
        self.known_domain_matcher(account).matches(skel, ascii_domain)
    }
    /// Returns the matching contact display name when `display_name` uses
    /// look-alike characters to mimic a contact and `sender_address` is unknown
    /// (SEC-05). Short-circuits with zero DB reads for normal names.
    pub fn contact_name_lookalike(
        &self,
        account: &str,
        display_name: &str,
        sender_address: &str,
    ) -> Option<String> {
        if !crate::lookalike::has_lookalike_chars(display_name) {
            return None;
        }
        let known = self.is_contact(account, sender_address).unwrap_or(false)
            || self.is_correspondent(account, sender_address).unwrap_or(false);
        if known {
            return None;
        }
        let target = crate::lookalike::name_skeleton(display_name);
        if target.is_empty() {
            return None;
        }
        let sender_norm = crate::lookalike::normalized_display_name(display_name);
        let scopes: &[&str] = if account == crate::calendar::LOCAL || account.is_empty() {
            &[crate::calendar::LOCAL]
        } else {
            &[account, crate::calendar::LOCAL]
        };
        let mut scanned = 0usize;
        for scope in scopes {
            for row in self.rows(key(&["record", scope, "people"])) {
                if scanned >= 2000 {
                    break;
                }
                scanned += 1;
                let Ok((_, bytes)) = row else { continue };
                let Ok(v) = self.unpack(&bytes) else { continue };
                let name = val(&v, "/displayName");
                let trimmed = name.trim();
                if !trimmed.is_empty()
                    && crate::lookalike::name_skeleton(trimmed) == target
                    && crate::lookalike::normalized_display_name(trimmed) != sender_norm
                {
                    return Some(trimmed.to_owned());
                }
            }
        }
        None
    }
    pub fn items(
        &self,
        account: &str,
        kind: &str,
        query: &str,
        page: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        if kind == "Rules" {
            return Ok(self
                .rule_entries(account, query, cancelled)?
                .into_iter()
                .skip(page * PAGE)
                .take(PAGE + 1)
                .collect());
        }
        self.items_of(&[account], kind, query, page, cancelled)
    }
    /// One list of the items of several accounts, one account after the other.
    fn items_of(
        &self,
        accounts: &[&str],
        kind: &str,
        query: &str,
        page: usize,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        let mut out = vec![];
        let mut skip = page * PAGE;
        let query = crate::search::normalize(query);
        let scheduled = kind == "scheduled";
        let waiting = kind == "waiting";
        let kind = if scheduled || waiting { "drafts" } else { kind };
        let rows = accounts.iter().flat_map(|a| self.rows(key(&["record", a, kind])).map(move |hit| (*a, hit)));
        for (owner, hit) in rows {
            if cancelled() {
                break;
            }
            let v = self.unpack(&hit?.1)?;
            if kind == "drafts" {
                // Each draft shows in one list: the Outbox, Scheduled or Drafts.
                let outbox = v["outbox"] == true;
                let timed = !outbox && (v["sendAt"].is_number() || crate::timed::checking(&v));
                if outbox != waiting || timed != scheduled {
                    continue;
                }
            }
            let (title, subtitle) = match kind {
                "drafts" if scheduled => (val(&v, "/subject"), crate::timed::schedule_label(&v)),
                "drafts" if waiting => (val(&v, "/subject"), crate::timed::outbox_label(&v)),
                "people" => (
                    val(&v, "/displayName"),
                    val(&v, "/emailAddresses/0/address"),
                ),
                "tasks" => (val(&v, "/title"), val(&v, "/status")),
                "calendar" => (val(&v, "/subject"), val(&v, "/start/dateTime")),
                _ => (val(&v, "/subject"), val(&v, "/to")),
            };
            if !crate::search::normalize(&format!("{title} {subtitle}")).contains(&query) {
                continue;
            }
            if skip > 0 {
                skip -= 1;
                continue;
            }
            let (address, sender_name) = if kind == "people" {
                (subtitle.clone(), title.clone())
            } else {
                (String::new(), String::new())
            };
            out.push(Entry {
                id: Self::entry_id(owner, accounts[0], val(&v, "/id")),
                title,
                subtitle,
                address,
                sender_name,
                ..Default::default()
            });
            if out.len() > PAGE {
                break;
            }
        }
        Ok(out)
    }
    fn address_list_contains_exact(&self, family: &str, account: &str, entry: &str) -> Result<bool> {
        if entry.is_empty() || entry.len() > 320 || entry.contains(['\0', '\r', '\n']) {
            return Ok(false);
        }
        let Some(raw) = self.db.get(key(&[family, account]))? else {
            return Ok(false);
        };
        let list: std::collections::BTreeSet<String> = serde_json::from_value(self.unpack(&raw)?)?;
        Ok(list.contains(entry))
    }
    /// True if `sender` is on `account`'s unified junk blocked-senders list.
    #[allow(dead_code)]
    pub fn is_blocked_sender(&self, account: &str, sender: &str) -> Result<bool> {
        Ok(self.junk_senders(account)?.sender_is_blocked(crate::junk::RawSender::new(sender)))
    }
    /// Adds or removes a [`RawSender`] on `account`'s unified `junk-senders` blocked list (X2).
    /// Blocking a confusable sender stores its non-spoofing-folded raw entry so that sender is
    /// really blocked without blocking an innocent clean user; revokes prior explicit picture
    /// allow only for a matching `TrustKey`.
    pub fn set_blocked_sender_raw(
        &self,
        account: &str,
        sender: crate::junk::RawSender<'_>,
        blocked: bool,
    ) -> Result<bool> {
        let Some(entry) = sender.block_store_entry() else {
            return Ok(false);
        };
        let trust_key = sender.trust_key();
        let k_allow = key(&["pictures", account]);
        let k_junk = key(&["junk-senders", account]);
        let k_ver = key(&["junk-version", account]);
        let unpack = |raw: Option<Vec<u8>>| -> Result<std::collections::BTreeSet<String>> {
            match raw {
                Some(raw) => Ok(serde_json::from_value(self.unpack(&raw)?)?),
                None => Ok(Default::default()),
            }
        };
        let out = self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(crate::i18n::tr("This mailbox is no longer available.").into());
            }
            // Encoded keys are 4-byte length-prefixed:
            // account (7) < pictures (8) < junk-senders (12) < junk-version (12).
            let mut allowed = unpack(tx.get_for_update(&k_allow, true)?)?;
            let mut senders: crate::junk::Senders = match tx.get_for_update(&k_junk, true)? {
                Some(raw) => serde_json::from_value(self.unpack(&raw)?)?,
                None => Default::default(),
            };
            let old_senders = senders.clone();
            let current = tx
                .get_for_update(&k_ver, true)?
                .and_then(|b| <[u8; 8]>::try_from(b.as_slice()).ok())
                .map(u64::from_be_bytes)
                .unwrap_or(0);
            if blocked {
                let revoked = trust_key
                    .as_ref()
                    .is_some_and(|tk| allowed.remove(tk.as_str()));
                if let Err(err) = senders.block_raw(sender) {
                    if revoked {
                        tx.put(&k_allow, self.pack(&json!(allowed)))?;
                        self.commit(tx)?;
                    }
                    self.bump_picture_policy_epoch();
                    return Err(err.into());
                }
            } else {
                senders.unblock_raw(sender);
            }
            let next = current + 1;
            tx.put(&k_allow, self.pack(&json!(allowed)))?;
            tx.put(&k_junk, self.pack(&serde_json::to_value(&senders)?))?;
            tx.put(&k_ver, next.to_be_bytes())?;
            self.commit(tx)?;
            Ok((old_senders, senders))
        })?;
        self.bump_picture_policy_epoch();
        self.bump_bimi_sender_stamp(account, &entry);
        self.queue_files_let_through(account, &out.0, &out.1)?;
        Ok(blocked)
    }
    #[allow(dead_code)]
    pub fn set_blocked_sender(&self, account: &str, sender: &str, blocked: bool) -> Result<bool> {
        self.set_blocked_sender_raw(account, crate::junk::RawSender::new(sender), blocked)
    }
    /// True if the user explicitly chose "Block pictures" for `sender`.
    /// Checks exact raw stored entry (for blocked confusables without blocking clean users)
    /// AND `block_key` (so blocking clean `bad@evil.test` still blocks `b\u{200B}ad@evil.test`).
    pub fn is_picture_blocked(&self, account: &str, sender: &str) -> Result<bool> {
        let raw = crate::junk::RawSender::new(sender);
        if let Some(exact) = raw.block_store_entry() {
            if self.address_list_contains_exact("pictures-blocked", account, &exact)? {
                return Ok(true);
            }
        }
        // The same fallback `picture_permission_raw` stores for `anna@office`.
        if let Some(denial) = raw
            .block_key()
            .or_else(|| raw.trust_key().map(|tk| tk.as_str().to_owned()))
        {
            return self.address_list_contains_exact("pictures-blocked", account, &denial);
        }
        Ok(false)
    }
    /// True if `sender` is on `account`'s unified `junk-senders` safe-senders list
    /// ("Never block sender" / safe senders).
    pub fn is_safe_sender(&self, account: &str, sender: &str) -> Result<bool> {
        Ok(self.junk_senders(account)?.sender_may_be_trusted(crate::junk::RawSender::new(sender)))
    }
    #[cfg(test)]
    pub fn set_safe_sender_raw(
        &self,
        account: &str,
        sender: crate::junk::RawSender<'_>,
        safe: bool,
    ) -> Result<bool> {
        let Some(norm) = sender.trust_address() else {
            return Ok(false);
        };
        self.change_junk_senders(account, |list| {
            if safe {
                list.trust_raw(sender)
            } else {
                list.safe.retain(|e| e != norm.as_str());
                Ok(())
            }
        })?;
        Ok(safe)
    }
    #[cfg(test)]
    pub fn set_safe_sender(&self, account: &str, sender: &str, safe: bool) -> Result<bool> {
        self.set_safe_sender_raw(account, crate::junk::RawSender::new(sender), safe)
    }
    /// Hook deciding whether `address` is a trusted sender for `account`.
    /// Checks explicitly allowed picture senders, addresses the user has sent
    /// mail to, the user's contacts/address book, and the account's safe senders.
    #[allow(dead_code)]
    pub fn trusted_sender(&self, account: &str, address: &str) -> Result<bool> {
        if crate::junk::RawSender::new(address).trust_key().is_none()
            || self.is_blocked_sender(account, address)?
        {
            return Ok(false);
        }
        if self.pictures_allowed(account, address, false)? {
            return Ok(true);
        }
        self.trusted_sender_non_picture(account, address)
    }
    /// Same as [`Self::trusted_sender`] without re-reading/decrypting the
    /// `"pictures"` allow-list (used when the caller already checked it).
    #[allow(dead_code)]
    pub fn trusted_sender_non_picture(&self, account: &str, address: &str) -> Result<bool> {
        if crate::junk::RawSender::new(address).trust_key().is_none()
            || self.is_blocked_sender(account, address)?
        {
            return Ok(false);
        }
        if self.is_correspondent(account, address)? {
            return Ok(true);
        }
        if self.is_contact(account, address)? {
            return Ok(true);
        }
        if self.is_safe_sender(account, address)? {
            return Ok(true);
        }
        Ok(false)
    }
    /// Accessed by the single picture worker. Keep sender addresses encrypted.
    pub fn pictures_allowed(&self, account: &str, sender: &str, remember: bool) -> Result<bool> {
        self.picture_permission_raw(
            account,
            crate::junk::RawSender::new(sender),
            remember.then_some(true),
        )
    }
    /// Queries or updates picture allow/block permission for a [`RawSender`] (X2).
    /// - Allow/query derives a validated `TrustKey` here; untrustable senders save nothing.
    /// - Block stores `RawSender::block_store_entry()` (never folding Kelvin `\u{212A}` into `k`)
    ///   and only revokes from `allowed` if the sender has a matching `TrustKey`.
    pub fn picture_permission_raw(
        &self,
        account: &str,
        raw_sender: crate::junk::RawSender<'_>,
        change: Option<bool>,
    ) -> Result<bool> {
        let trust_key = raw_sender.trust_key();
        let entry = if change != Some(false) {
            let Some(tk) = &trust_key else {
                return Ok(false);
            };
            tk.as_str().to_owned()
        } else {
            // A sender without a dot in its domain (`anna@office`) can be allowed,
            // so taking that back must work for it too.
            let Some(be) = raw_sender
                .block_store_entry()
                .or_else(|| trust_key.as_ref().map(|tk| tk.as_str().to_owned()))
            else {
                return Ok(false);
            };
            be
        };
        let k_allow = key(&["pictures", account]);
        let k_block = key(&["pictures-blocked", account]);
        let unpack = |raw: Option<Vec<u8>>| -> Result<std::collections::BTreeSet<String>> {
            match raw {
                Some(raw) => Ok(serde_json::from_value(self.unpack(&raw)?)?),
                None => Ok(Default::default()),
            }
        };
        let Some(allow) = change else {
            return Ok(unpack(self.db.get(&k_allow)?)?.contains(&entry));
        };
        self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(crate::i18n::tr("This mailbox is no longer available.").into());
            }
            // Lock in strict byte order: account < pictures < pictures-blocked.
            let mut allowed = unpack(tx.get_for_update(&k_allow, true)?)?;
            let mut blocked = unpack(tx.get_for_update(&k_block, true)?)?;
            if allow {
                if allowed.len() >= 1024 && !allowed.contains(&entry) {
                    return Err(PictureLimitReached.into());
                }
                allowed.insert(entry.clone());
                blocked.remove(&entry);
            } else {
                let revoked = trust_key
                    .as_ref()
                    .is_some_and(|tk| allowed.remove(tk.as_str()));
                if blocked.len() >= 1024 && !blocked.contains(&entry) {
                    if revoked {
                        tx.put(&k_allow, self.pack(&json!(allowed)))?;
                        self.commit(tx)?;
                    }
                    self.bump_picture_policy_epoch();
                    return Err(PictureLimitReached.into());
                }
                blocked.insert(entry.clone());
            }
            tx.put(&k_allow, self.pack(&json!(allowed)))?;
            tx.put(&k_block, self.pack(&json!(blocked)))?;
            self.commit(tx)?;
            self.bump_picture_policy_epoch();
            self.bump_bimi_sender_stamp(account, &entry);
            self.calendar_changed();
            Ok(allow)
        })
    }
    pub fn picture_permission(
        &self,
        account: &str,
        sender: &str,
        change: Option<bool>,
    ) -> Result<bool> {
        self.picture_permission_raw(account, crate::junk::RawSender::new(sender), change)
    }
    /// An account's signature, kept encrypted like its other settings.
    pub fn signature(&self, account: &str) -> Result<crate::signature::Signature> {
        match self.db.get(key(&["signature", account]))? {
            Some(raw) => Ok(serde_json::from_value(self.unpack(&raw)?)?),
            None => Ok(Default::default()),
        }
    }
    pub fn set_signature(&self, account: &str, signature: &crate::signature::Signature) -> Result<()> {
        self.put_account_setting("signature", account, &serde_json::to_value(signature)?)
    }
    /// The automatic replies setting last read from or saved to Microsoft.
    #[cfg(test)]
    pub fn auto_replies(&self, account: &str) -> Result<Value> {
        match self.db.get(key(&["auto-replies", account]))? {
            Some(raw) => self.unpack(&raw),
            None => Ok(Value::Null),
        }
    }
    pub fn set_auto_replies(&self, account: &str, setting: &Value) -> Result<()> {
        self.put_account_setting("auto-replies", account, setting)
    }
    /// The automatic replies version of `account` now: a read started at
    /// this version may store what it read only while it is still current.
    pub fn auto_reply_version(&self, account: &str) -> u64 {
        self.auto_reply_versions.lock().unwrap_or_else(|e| e.into_inner()).get(account).copied().unwrap_or(0)
    }
    /// A change to `account`'s automatic replies is about to be sent: reads
    /// already under way can no longer be trusted.
    pub fn begin_auto_reply_change(&self, account: &str) -> u64 {
        let mut versions = self.auto_reply_versions.lock().unwrap_or_else(|e| e.into_inner());
        let v = versions.entry(account.to_owned()).or_insert(0);
        *v += 1;
        *v
    }
    /// Stores a setting Microsoft returned. `read_at` is the version a read
    /// started at (None for a change the user made, which always stores and
    /// makes a new version). Returns whether it was stored and the version
    /// it stands at; a read overtaken by a change is not stored.
    pub fn store_auto_replies(&self, account: &str, setting: &Value, read_at: Option<u64>) -> Result<(bool, u64)> {
        let mut versions = self.auto_reply_versions.lock().unwrap_or_else(|e| e.into_inner());
        let v = versions.entry(account.to_owned()).or_insert(0);
        if read_at.is_some_and(|seen| seen != *v) {
            return Ok((false, *v));
        }
        self.set_auto_replies(account, setting)?;
        if read_at.is_none() {
            *v += 1;
        }
        Ok((true, *v))
    }
    /// An account's blocked and safe senders, kept encrypted like its other settings.
    pub fn junk_senders(&self, account: &str) -> Result<crate::junk::Senders> {
        match self.db.get(key(&["junk-senders", account]))? {
            Some(raw) => Ok(serde_json::from_value(self.unpack(&raw)?)?),
            None => Ok(Default::default()),
        }
    }
    /// Monotonic version of `account`'s blocked/safe sender lists.
    pub fn junk_senders_version(&self, account: &str) -> Result<u64> {
        Ok(self
            .db
            .get(key(&["junk-version", account]))?
            .and_then(|b| <[u8; 8]>::try_from(b.as_slice()).ok())
            .map(u64::from_be_bytes)
            .unwrap_or(0))
    }
    /// The ID of an account's Junk folder (see `junk::ensure_folder`).
    pub fn junk_folder(&self, account: &str) -> Result<Option<String>> {
        let mut config = self.config(account)?;
        Ok(Self::folder_with_role(&mut config, crate::junk::ROLE))
    }
    /// The ID of the folder with `role` in an account record, a Junk folder
    /// always there.
    pub fn folder_with_role(config: &mut Value, role: &str) -> Option<String> {
        crate::junk::ensure_folder(&val(config, "/provider"), &mut config["folders"]);
        config["folders"].as_array()?.iter().find(|f| f["role"] == role).map(|f| val(f, "/id"))
    }
    #[cfg(test)]
    pub fn set_junk_senders(&self, account: &str, senders: &crate::junk::Senders) -> Result<()> {
        self.set_junk_senders_checked(account, senders, None).map(drop)
    }
    /// Saves an account's sender lists under a retrying, deadlock-detecting
    /// transaction. When `expected` is given, refuses a stale overwrite if
    /// another change landed meanwhile. Returns the new version.
    ///
    /// Locks in strict length-prefixed encoded-key order:
    /// `account` (len 7) < `pictures` (len 8) < `junk-senders` (len 12) < `junk-version` (len 12).
    pub fn set_junk_senders_checked(
        &self,
        account: &str,
        senders: &crate::junk::Senders,
        expected: Option<u64>,
    ) -> Result<u64> {
        let encoded = serde_json::to_value(senders)?;
        let (next, old_senders) = self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            let pk = key(&["pictures", account]);
            let pictures_raw = tx.get_for_update(&pk, true)?;
            let k = key(&["junk-senders", account]);
            let old_senders: crate::junk::Senders = match tx.get_for_update(&k, true)? {
                Some(raw) => serde_json::from_value(self.unpack(&raw)?)?,
                None => Default::default(),
            };
            let vk = key(&["junk-version", account]);
            let current = tx
                .get_for_update(&vk, true)?
                .and_then(|b| <[u8; 8]>::try_from(b.as_slice()).ok())
                .map(u64::from_be_bytes)
                .unwrap_or(0);
            if expected.is_some_and(|want| want != current) {
                return Err(STALE_JUNK_SENDERS.into());
            }
            let next = current + 1;
            if let Some(raw) = pictures_raw {
                let mut allowed: std::collections::BTreeSet<String> =
                    serde_json::from_value(self.unpack(&raw)?)?;
                let before = allowed.len();
                allowed.retain(|addr| !senders.is_blocked(addr));
                if allowed.len() != before {
                    tx.put(&pk, self.pack(&json!(allowed)))?;
                }
            }
            tx.put(&k, self.pack(&encoded))?;
            tx.put(&vk, next.to_be_bytes())?;
            self.commit(tx)?;
            Ok((next, old_senders))
        })?;
        self.bump_picture_policy_epoch();
        self.bump_bimi_senders_diff(account, &old_senders, senders);
        self.queue_files_let_through(account, &old_senders, senders)?;
        Ok(next)
    }
    /// Changes an account's sender lists in one transaction, so two changes
    /// made at once both stay; returns the lists as stored and their new version.
    ///
    /// Locks in strict length-prefixed encoded-key order:
    /// `account` (len 7) < `pictures` (len 8) < `junk-senders` (len 12) < `junk-version` (len 12).
    pub fn change_junk_senders(
        &self,
        account: &str,
        change: impl Fn(&mut crate::junk::Senders) -> std::result::Result<(), &'static str>,
    ) -> Result<(crate::junk::Senders, u64)> {
        let (out, old_senders) = self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            let pk = key(&["pictures", account]);
            let pictures_raw = tx.get_for_update(&pk, true)?;
            let k = key(&["junk-senders", account]);
            let mut senders: crate::junk::Senders = match tx.get_for_update(&k, true)? {
                Some(raw) => serde_json::from_value(self.unpack(&raw)?)?,
                None => Default::default(),
            };
            let old_senders = senders.clone();
            let vk = key(&["junk-version", account]);
            let current = tx
                .get_for_update(&vk, true)?
                .and_then(|b| <[u8; 8]>::try_from(b.as_slice()).ok())
                .map(u64::from_be_bytes)
                .unwrap_or(0);
            if let Err(err) = change(&mut senders) {
                if err == crate::junk::BLOCKED_FULL {
                    self.bump_picture_policy_epoch();
                }
                return Err(err.into());
            }
            let next = current + 1;
            if let Some(raw) = pictures_raw {
                let mut allowed: std::collections::BTreeSet<String> =
                    serde_json::from_value(self.unpack(&raw)?)?;
                let before = allowed.len();
                allowed.retain(|addr| !senders.is_blocked(addr));
                if allowed.len() != before {
                    tx.put(&pk, self.pack(&json!(allowed)))?;
                }
            }
            tx.put(&k, self.pack(&serde_json::to_value(&senders)?))?;
            tx.put(&vk, next.to_be_bytes())?;
            self.commit(tx)?;
            Ok(((senders, next), old_senders))
        })?;
        self.bump_picture_policy_epoch();
        self.bump_bimi_senders_diff(account, &old_senders, &out.0);
        self.queue_files_let_through(account, &old_senders, &out.0)?;
        self.calendar_changed();
        Ok(out)
    }
    /// Moves the messages from `sender` ([`RawSender`]) in `folders` to the Junk folder
    /// `junk`, each through the change queue; returns how many moved (X2).
    pub fn junk_sender_mail_raw(
        &self,
        account: &str,
        sender: crate::junk::RawSender<'_>,
        folders: &[String],
        junk: &str,
    ) -> Result<usize> {
        let Some(target) = sender.block_store_entry() else {
            return Ok(0);
        };
        let clean_target = sender.trust_address().is_some();
        if junk.is_empty() {
            return Ok(0);
        }
        let matches = |msg_addr: &str| {
            let r = crate::junk::RawSender::new(msg_addr);
            if clean_target {
                r.block_key().as_deref() == Some(target.as_str())
            } else {
                r.block_store_entry().as_deref() == Some(target.as_str())
            }
        };
        let mut moved = 0;
        for folder in folders.iter().filter(|f| *f != junk) {
            let mut ids = vec![];
            for row in self.rows(key(&["list", account, folder])) {
                let Some(brief) = self.db.get(row?.1)? else { continue };
                let brief = self.unpack(&brief)?;
                if matches(&val(&brief, "/address")) {
                    ids.push(val(&brief, "/id"));
                }
            }
            moved += self.move_sender_mail_raw(account, sender, &ids, folder, junk, true)?;
        }
        Ok(moved)
    }
    /// Moves the messages from `address` in `folders` to the Junk folder
    /// `junk`, each through the change queue; returns how many moved.
    #[cfg(test)]
    pub fn junk_sender_mail(&self, account: &str, address: &str, folders: &[String], junk: &str) -> Result<usize> {
        self.junk_sender_mail_raw(account, crate::junk::RawSender::new(address), folders, junk)
    }
    /// Moves those of messages `ids` that are still in folder `from` and
    /// were sent by `sender` ([`RawSender`]) to folder `to`, each through the change queue;
    /// the checks and the move share one transaction. Returns how many moved (X2).
    pub fn move_sender_mail_raw(
        &self,
        account: &str,
        sender: crate::junk::RawSender<'_>,
        ids: &[String],
        from: &str,
        to: &str,
        for_block: bool,
    ) -> Result<usize> {
        let target = if for_block {
            let Some(t) = sender.block_store_entry() else {
                return Ok(0);
            };
            t
        } else {
            let Some(tk) = sender.trust_address() else {
                return Ok(0);
            };
            tk.as_str().to_owned()
        };
        let clean_target = sender.trust_address().is_some();
        if from.is_empty() || to.is_empty() || from == to {
            return Ok(0);
        }
        let mut moved = 0;
        for id in ids {
            let done = self.retrying(|| {
                let tx = self.tx();
                let Some(bytes) = tx.get_for_update(Self::record_key(account, "Mail", id), true)? else {
                    return Ok(false);
                };
                let old = self.unpack(&bytes)?;
                let msg_raw = crate::junk::RawSender::from_message(&old);
                let sender_matches = if for_block {
                    if clean_target {
                        msg_raw.block_key().as_deref() == Some(target.as_str())
                    } else {
                        msg_raw.block_store_entry().as_deref() == Some(target.as_str())
                    }
                } else {
                    msg_raw.trust_address().map(|tk| tk.as_str().to_owned()).as_deref()
                        == Some(target.as_str())
                };
                if old["folder"] != from || !sender_matches {
                    return Ok(false);
                }
                let mut msg = old.clone();
                let mut ctx = WriteBatchCtx::default();
                self.apply_with(&tx, account, id, &mut msg, &json!({"type":"move","value":to}), &mut ctx)?;
                self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
                self.flush_batch_ctx(&tx, &mut ctx)?;
                self.commit(tx)?;
                Ok(true)
            })?;
            moved += usize::from(done);
        }
        Ok(moved)
    }
    /// Moves those of messages `ids` that are still in folder `from` and
    /// were sent by `address` to folder `to`, each through the change queue;
    /// the checks and the move share one transaction. Returns how many moved.
    #[cfg(test)]
    pub fn move_sender_mail(&self, account: &str, address: &str, ids: &[String], from: &str, to: &str) -> Result<usize> {
        self.move_sender_mail_raw(account, crate::junk::RawSender::new(address), ids, from, to, false)
    }
    /// Forgets the messages Bareed moved to Junk on sync before `cutoff`
    /// (Unix seconds), so the record stays bounded.
    pub fn prune_junk_filtered(&self, account: &str, cutoff: i64) -> Result<usize> {
        let mut gone = 0;
        for row in self.rows(key(&["junk-filtered", account])) {
            let (k, v) = row?;
            let at = <[u8; 8]>::try_from(v.as_ref()).map(i64::from_be_bytes).unwrap_or(i64::MIN);
            if at < cutoff {
                self.db.delete(k)?;
                gone += 1;
            }
        }
        Ok(gone)
    }
    /// Reads category names from a list summary (`brief`), falling back to the
    /// full message record once for summaries stored before categories were cached.
    /// Propagates RocksDB read errors while tolerating unreadable/corrupt records.
    fn brief_categories(
        &self,
        snapshot: &rocksdb::SnapshotWithThreadMode<'_, TransactionDB>,
        account: &str,
        brief: &Value,
    ) -> Result<Vec<String>> {
        if brief.get("categories").is_some() {
            return Ok(crate::categories::names_of(brief));
        }
        let id = val(brief, "/id");
        if id.is_empty() {
            return Ok(vec![]);
        }
        let Some(bytes) = snapshot.get(Self::record_key(account, "Mail", &id))? else {
            return Ok(vec![]);
        };
        Ok(self
            .unpack(&bytes)
            .ok()
            .map(|msg| crate::categories::names_of(&msg))
            .unwrap_or_default())
    }
    fn category_account(&self, account: &str) -> std::sync::Arc<CategoryAccountState> {
        self.category_accounts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(account.to_owned())
            .or_default()
            .clone()
    }
    fn bump_category_version(&self, account: &str) -> u64 {
        let state = self.category_account(account);
        let mut inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.version += 1;
        inner.version
    }
    #[cfg(test)]
    pub fn has_category_version_entry(&self, account: &str) -> bool {
        self.category_accounts
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_key(account)
    }
    /// Acquires the exclusive per-event lock serializing calendar edits and category toggles.
    pub fn lock_event(&self, account: &str, event_id: &str) -> EventLockGuard<'_> {
        let key = (account.to_owned(), event_id.to_owned());
        let state = self
            .event_locks
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(key.clone())
            .or_default()
            .clone();
        let mut busy = state.busy.lock().unwrap_or_else(|e| e.into_inner());
        while *busy {
            busy = state.cv.wait(busy).unwrap_or_else(|e| e.into_inner());
        }
        *busy = true;
        drop(busy);
        EventLockGuard { state, store: self, key }
    }
    /// Updates only the `categories` field of a calendar event from its latest
    /// stored record, advancing `organizer-version` so no stale refresh clobbers it.
    pub fn update_event_categories(&self, account: &str, event_id: &str, cats: &[String]) -> Result<Vec<String>> {
        let deduped = crate::categories::dedupe_names(cats.iter().cloned());
        self.retrying(|| {
            let tx = self.tx();
            Self::mark_organizer_edit(&tx, account, "calendar")?;
            let k = Self::record_key(account, "calendar", event_id);
            let bytes = tx
                .get_for_update(&k, true)?
                .ok_or(crate::i18n::tr("This item is no longer available."))?;
            let mut ev = self.unpack(&bytes)?;
            ev["categories"] = json!(deduped);
            tx.put(k, self.pack(&ev))?;
            self.commit(tx)
        })?;
        self.calendar_changed();
        Ok(deduped)
    }
    /// An account's Outlook-style master category list.
    pub fn categories(&self, account: &str) -> Result<Vec<crate::categories::Category>> {
        match self.db.get(key(&["categories", account]))? {
            Some(raw) => Ok(serde_json::from_value(self.unpack(&raw)?)?),
            None => Ok(vec![]),
        }
    }
    /// The master category version of `account`: a sync started at this version
    /// may store the list it read only while it is still current.
    pub fn category_version(&self, account: &str) -> u64 {
        let state = self.category_account(account);
        let inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        inner.version
    }
    /// Serializes master-list edits for `account` and marks that an edit is in
    /// flight so background sync cannot overwrite the master list while it runs.
    /// Other accounts are never blocked.
    pub fn begin_category_change(&self, account: &str) -> CategoryEditGuard {
        let state = self.category_account(account);
        let mut inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        while inner.editing {
            inner = state.cv.wait(inner).unwrap_or_else(|e| e.into_inner());
        }
        inner.editing = true;
        inner.version += 1;
        drop(inner);
        CategoryEditGuard { state }
    }
    /// Non-blocking variant of [`Self::begin_category_change`]: returns `None`
    /// immediately if an edit is already in flight for `account`.
    pub fn try_begin_category_change(&self, account: &str) -> Option<CategoryEditGuard> {
        let state = self.category_account(account);
        let mut inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
        if inner.editing {
            return None;
        }
        inner.editing = true;
        inner.version += 1;
        drop(inner);
        Some(CategoryEditGuard { state })
    }
    /// Persisted in-progress rename migration for `account`, if any.
    pub fn category_rename_migration(&self, account: &str) -> Result<Option<CategoryRenameMigration>> {
        match self.db.get(key(&["cat-rename", account]))? {
            Some(raw) => Ok(Some(serde_json::from_value(self.unpack(&raw)?)?)),
            None => Ok(None),
        }
    }
    // Hold a shared lock through commit so master publication and checkpoint
    // removal cannot pass a sync write that still carries the old spelling.
    fn active_rename(&self, tx: &Tx, account: &str) -> Result<Option<CategoryRenameMigration>> {
        let Some(raw) = tx.get_for_update(key(&["cat-rename", account]), false)? else {
            return Ok(None);
        };
        let m: CategoryRenameMigration = serde_json::from_value(self.unpack(&raw)?)?;
        Ok((m.master_updated && m.old_name != m.new_name).then_some(m))
    }

    fn rename_synced_item(
        &self, tx: &Tx, account: &str, id: &str, item: &mut Value,
        migration: Option<&CategoryRenameMigration>, mail_ctx: Option<&mut WriteBatchCtx>,
    ) -> Result<bool> {
        let Some(m) = migration else { return Ok(false) };
        let mut names = crate::categories::names_of(item);
        let Some(old) = names.iter_mut().find(|n| **n != m.new_name && crate::categories::same_name(n, &m.old_name)) else {
            return Ok(false);
        };
        let removed = std::mem::replace(old, m.new_name.clone());
        item["categories"] = json!(crate::categories::dedupe_names(names));
        let provider = self.provider_of_tx(tx, account)?;
        if let Some(ctx) = mail_ctx {
            // Preserve the order of any rule actions already queued for this message.
            for (kind, name) in [("uncategorize", &removed), ("categorize", &m.new_name)] {
                if Self::should_queue_mail_category(&provider, name) {
                    ctx.queued.push((account.to_owned(), id.to_owned(), json!({"type":kind,"value":name})));
                }
            }
        } else if provider == "outlook" {
            self.queue_calendar(tx, account, id, &val(item, "/calendarId"),
                &json!({"type":"rename-category","old":removed,"new":m.new_name}))?;
        }
        Ok(true)
    }

    /// Saves or updates the persisted rename migration record for `account`.
    pub fn save_category_rename_migration(&self, account: &str, migration: &CategoryRenameMigration) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            if account != crate::calendar::LOCAL && tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            tx.put(key(&["cat-rename", account]), self.pack(&serde_json::to_value(migration)?))?;
            self.commit(tx)
        })
    }
    /// Clears the persisted rename migration record for `account`.
    pub fn clear_category_rename_migration(&self, account: &str) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            tx.delete(key(&["cat-rename", account]))?;
            self.commit(tx)
        })
    }
    /// Caller holds the category edit guard. Publish Graph's final list and
    /// release the failed rename together, without opening a sync race.
    pub fn abandon_category_restore(&self, account: &str, list: Vec<crate::categories::Category>) -> Result<()> {
        let encoded = serde_json::to_value(crate::categories::dedupe_master(list))?;
        self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            tx.delete(key(&["cat-rename", account]))?;
            tx.put(key(&["categories", account]), self.pack(&encoded))?;
            self.commit(tx)
        })?;
        self.bump_category_version(account);
        Ok(())
    }
    /// Stores the master category list synced from the provider, unless a user
    /// edit is in flight, overtook the sync (`read_at` no longer matches), or
    /// an incomplete rename migration is pending. Imported categories are
    /// deduplicated case-insensitively.
    pub fn store_synced_categories(
        &self,
        account: &str,
        list: &[crate::categories::Category],
        read_at: u64,
    ) -> Result<bool> {
        let state = self.category_account(account);
        {
            let mut inner = state.inner.lock().unwrap_or_else(|e| e.into_inner());
            if inner.editing || inner.version != read_at {
                return Ok(false);
            }
            inner.editing = true;
        }
        struct SyncSlot(std::sync::Arc<CategoryAccountState>);
        impl Drop for SyncSlot {
            fn drop(&mut self) {
                let mut inner = self.0.inner.lock().unwrap_or_else(|e| e.into_inner());
                inner.editing = false;
                self.0.cv.notify_all();
            }
        }
        let _slot = SyncSlot(state);
        let deduped = crate::categories::dedupe_master(list.to_vec());
        self.retrying(|| {
            let tx = self.tx();
            if account != crate::calendar::LOCAL && tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Ok(false);
            }
            if tx.get_for_update(key(&["cat-rename", account]), true)?.is_some() {
                return Ok(false);
            }
            let k = key(&["categories", account]);
            let encoded = serde_json::to_value(&deduped)?;
            if let Some(old) = tx.get_for_update(&k, true)? {
                if self.unpack(&old)? == encoded {
                    return Ok(true);
                }
            }
            tx.put(k, self.pack(&encoded))?;
            self.commit(tx)?;
            Ok(true)
        })
    }
    /// Adds a category to `account`'s master list. Rejects empty or duplicate names.
    pub fn create_category(
        &self,
        account: &str,
        name: &str,
        color: &str,
        id: Option<&str>,
    ) -> Result<crate::categories::Category> {
        let name = crate::categories::clean_name(name)?;
        let color = crate::categories::normalize_color(color)?;
        self.bump_category_version(account);
        let created = self.retrying(|| {
            let tx = self.tx();
            if account != crate::calendar::LOCAL && tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            let k = key(&["categories", account]);
            let mut list: Vec<crate::categories::Category> = match tx.get_for_update(&k, true)? {
                Some(raw) => serde_json::from_value(self.unpack(&raw)?)?,
                None => vec![],
            };
            if list.iter().any(|c| crate::categories::same_name(&c.name, &name)) {
                return Err(crate::i18n::tr("A category with that name already exists.").into());
            }
            let cat = crate::categories::Category {
                id: id.filter(|s| !s.is_empty()).map(str::to_owned).unwrap_or_else(uid),
                name: name.clone(),
                color: color.clone(),
            };
            list.push(cat.clone());
            tx.put(k, self.pack(&serde_json::to_value(&list)?))?;
            self.commit(tx)?;
            Ok(cat)
        })?;
        self.bump_category_version(account);
        Ok(created)
    }
    /// Changes the preset colour of one category in `account`'s master list.
    pub fn recolor_category(&self, account: &str, id: &str, color: &str) -> Result<crate::categories::Category> {
        let color = crate::categories::normalize_color(color)?;
        self.bump_category_version(account);
        let updated = self.retrying(|| {
            let tx = self.tx();
            if account != crate::calendar::LOCAL && tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            let k = key(&["categories", account]);
            let mut list: Vec<crate::categories::Category> = match tx.get_for_update(&k, true)? {
                Some(raw) => serde_json::from_value(self.unpack(&raw)?)?,
                None => vec![],
            };
            let Some(cat) = list.iter_mut().find(|c| c.id == id) else {
                return Err(terminal_err(crate::i18n::tr("Category not found.")));
            };
            cat.color = color.clone();
            let result = cat.clone();
            tx.put(k, self.pack(&serde_json::to_value(&list)?))?;
            self.commit(tx)?;
            Ok(result)
        })?;
        self.bump_category_version(account);
        Ok(updated)
    }
    fn provider_of_tx(&self, tx: &Tx, account: &str) -> Result<String> {
        if account == "sample" || account == crate::calendar::LOCAL {
            return Ok("sample".into());
        }
        Ok(tx
            .get(key(&["account", account]))?
            .and_then(|b| self.unpack(&b).ok())
            .map(|c| val(&c, "/provider"))
            .unwrap_or_default())
    }
    /// Whether mail category changes on `provider` for `name` should be queued
    /// for remote replay. Proton and sample/local profiles keep categories local;
    /// IMAP skips names whose Base32 keyword exceeds the server-safe length cap.
    fn should_queue_mail_category(provider: &str, name: &str) -> bool {
        match provider {
            "sample" | "proton" => false,
            "imap" => crate::provider::mime::category_flag_checked(name).is_some(),
            _ => true,
        }
    }
    /// Whether `name` on a message in `folder` of `account` is kept locally only
    /// (not persisted on the mail server), so retiring a duplicate record must
    /// transfer it to the surviving record instead of losing it.
    fn is_local_only_category(
        &self,
        tx: &Tx,
        account: &str,
        config: &Value,
        folder: &str,
        name: &str,
    ) -> Result<bool> {
        let provider = val(config, "/provider");
        match provider.as_str() {
            "sample" => Ok(true),
            "proton" => {
                let is_bridge_label = config["folders"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|f| f["role"] == "label" && crate::categories::same_name(&val(f, "/id"), name));
                Ok(!is_bridge_label)
            }
            "imap" => {
                if crate::provider::mime::category_flag_checked(name).is_none() {
                    return Ok(true);
                }
                if !folder.is_empty() {
                    if let Some(raw) = tx.get(key(&["cursor", account, folder]))? {
                        if let Ok(cur) = self.unpack(&raw) {
                            if cur["value"]["keywords"] == false {
                                return Ok(true);
                            }
                        }
                    }
                }
                Ok(false)
            }
            _ => Ok(false),
        }
    }
    /// Collects local-only category names from a duplicate record being retired.
    fn local_only_categories_of(
        &self,
        tx: &Tx,
        account: &str,
        config: &Value,
        msg: &Value,
    ) -> Result<Vec<String>> {
        let folder = val(msg, "/folder");
        let mut out = vec![];
        for name in crate::categories::names_of(msg) {
            if self.is_local_only_category(tx, account, config, &folder, &name)? {
                out.push(name);
            }
        }
        Ok(out)
    }
    /// Appends transferred local-only categories onto `msg["categories"]`,
    /// deduplicating case-insensitively and skipping any category being removed
    /// by a queued `uncategorize` on `msg`.
    fn merge_transferred_categories(msg: &mut Value, transferred: Vec<String>, queued: &[(Box<[u8]>, Value)]) {
        if transferred.is_empty() {
            return;
        }
        let mut cats = crate::categories::names_of(msg);
        let mut changed = false;
        for cat in transferred {
            let removing = queued.iter().any(|(_, j)| {
                j["action"]["type"] == "uncategorize"
                    && crate::categories::same_name(&val(&j["action"], "/value"), &cat)
            });
            if !removing && !cats.iter().any(|c| crate::categories::same_name(c, &cat)) {
                cats.push(cat);
                changed = true;
            }
        }
        if changed {
            msg["categories"] = json!(cats);
        }
    }
    /// Applies the master-list half of a `CategoryRenameMigration` in one small
    /// transaction and persists `master_updated = true`. Idempotent on resume.
    pub fn apply_rename_master_step(
        &self,
        account: &str,
        migration: &mut CategoryRenameMigration,
    ) -> Result<crate::categories::Category> {
        let new_name = crate::categories::clean_name(&migration.new_name)?;
        let new_color = crate::categories::normalize_color(&migration.color)?;
        self.bump_category_version(account);
        let updated = self.retrying(|| {
            let tx = self.tx();
            if account != crate::calendar::LOCAL && tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            let k = key(&["categories", account]);
            let mut list: Vec<crate::categories::Category> = match tx.get_for_update(&k, true)? {
                Some(raw) => serde_json::from_value(self.unpack(&raw)?)?,
                None => vec![],
            };
            let target_id = migration.new_id.as_deref().unwrap_or(&migration.old_id);
            let result = if migration.master_updated {
                list.iter()
                    .find(|c| c.id == target_id || crate::categories::same_name(&c.name, &new_name))
                    .cloned()
                    .unwrap_or(crate::categories::Category {
                        id: target_id.to_owned(),
                        name: new_name.clone(),
                        color: new_color.clone(),
                    })
            } else {
                let Some(pos) = list
                    .iter()
                    .position(|c| c.id == migration.old_id || crate::categories::same_name(&c.name, &migration.old_name))
                else {
                    return Err(terminal_err(crate::i18n::tr("Category not found.")));
                };
                if list
                    .iter()
                    .enumerate()
                    .any(|(i, c)| i != pos && crate::categories::same_name(&c.name, &new_name))
                {
                    return Err(crate::i18n::tr("A category with that name already exists.").into());
                }
                list[pos].name = new_name.clone();
                list[pos].color = new_color.clone();
                if let Some(nid) = migration.new_id.as_deref().filter(|s| !s.is_empty()) {
                    list[pos].id = nid.to_owned();
                }
                let result = list[pos].clone();
                tx.put(k, self.pack(&serde_json::to_value(&list)?))?;
                result
            };
            let mut next = migration.clone();
            next.master_updated = true;
            if next.old_name == next.new_name {
                next.messages_done = true;
                next.events_done = true;
            }
            tx.put(key(&["cat-rename", account]), self.pack(&serde_json::to_value(&next)?))?;
            self.commit(tx)?;
            Ok((result, next))
        })?;
        *migration = updated.1;
        self.bump_category_version(account);
        Ok(updated.0)
    }
    /// Runs up to `max_batches` bounded transactions of size `batch_size` to
    /// propagate a category rename across messages and calendar events.
    /// Returns `Ok(true)` once all messages and calendar events are migrated
    /// (clearing the migration record), or `Ok(false)` if paused at `max_batches`.
    pub fn apply_rename_batches(
        &self,
        account: &str,
        migration: &mut CategoryRenameMigration,
        batch_size: usize,
        max_batches: usize,
    ) -> Result<bool> {
        let batch_size = batch_size.max(1);
        let mut batches_run = 0usize;
        let old_name = migration.old_name.clone();
        let new_name = migration.new_name.clone();

        if old_name == new_name {
            migration.messages_done = true;
            migration.events_done = true;
        }

        // Phase 1: bounded message batches (no global lock held).
        while !migration.messages_done && batches_run < max_batches {
            let mut msg_ids = vec![];
            let mut seen = std::collections::HashSet::new();
            let mut next = migration.clone();
            let mut scanned = 0;
            let prefix = key(&["label", account]);
            let mut opts = ReadOptions::default();
            opts.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            let after = migration.cursor.as_deref();
            for row in self.db.iterator_opt(IteratorMode::From(after.unwrap_or(&prefix), Direction::Forward), opts)
                .filter(|r| r.as_ref().map_or(true, |(k, _)| Some(k.as_ref()) != after))
                .take(batch_size)
            {
                let (rk, _) = row?;
                scanned += 1;
                next.cursor = Some(rk.to_vec());
                let parts = split_key(&rk);
                if parts.len() == 5 {
                    let cat = String::from_utf8_lossy(parts[2]);
                    if crate::categories::same_name(&cat, &old_name) && cat.as_ref() != new_name.as_str() {
                        let mid = String::from_utf8_lossy(parts[4]).into_owned();
                        if seen.insert(mid.clone()) {
                            msg_ids.push(mid);
                        }
                    }
                }
            }
            if scanned < batch_size {
                next.messages_done = true;
                next.cursor = None;
            }
            Self::sort_mail_ids_by_key(account, &mut msg_ids);
            let batch_affected = self.retrying(|| {
                let tx = self.tx();
                let provider = self.provider_of_tx(&tx, account)?;
                // LIFECYCLE protects account removal. Lock the migration before
                // records in the same order as incoming sync writes.
                tx.get_for_update(key(&["cat-rename", account]), true)?;
                // Lock all sorted records before taking any shared conversation locks.
                let mut records = Vec::with_capacity(msg_ids.len());
                for mid in &msg_ids {
                    if let Some(bytes) = tx.get_for_update(Self::record_key(account, "Mail", mid), true)? {
                        records.push((mid, bytes));
                    }
                }
                let mut affected = 0usize;
                let mut ctx = WriteBatchCtx::default();
                for (mid, bytes) in records {
                    let old = self.unpack(&bytes)?;
                    if old["pendingPurge"].is_string() { continue; }
                    let raw_cats: Vec<String> = old["categories"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_owned)
                        .collect();
                    let mut removed: Vec<String> = vec![];
                    let mut next_cats: Vec<String> = vec![];
                    let mut had_new_exact = false;
                    for c in &raw_cats {
                        if crate::categories::same_name(c, &old_name) {
                            if c == &new_name {
                                had_new_exact = true;
                            } else if !removed.contains(c) {
                                removed.push(c.clone());
                            }
                            if !next_cats.iter().any(|n| crate::categories::same_name(n, &new_name)) {
                                next_cats.push(new_name.clone());
                            }
                        } else if !next_cats.iter().any(|n| crate::categories::same_name(n, c)) {
                            if c == &new_name {
                                had_new_exact = true;
                            }
                            next_cats.push(c.clone());
                        }
                    }
                    if removed.is_empty() && raw_cats == next_cats {
                        continue;
                    }
                    let mut msg = old.clone();
                    msg["categories"] = json!(next_cats);
                    if !removed.is_empty() {
                        // Remove obsolete IMAP keywords even for a local-only target.
                        // merge_remote preserves over-limit names across server refreshes.
                        for r in &removed {
                            if Self::should_queue_mail_category(&provider, r) {
                                ctx.queued.push((account.to_owned(), mid.clone(), json!({"type":"uncategorize","value":r})));
                            }
                        }
                        // Providers remove all case variants, including an existing exact target.
                        if (!had_new_exact || crate::categories::same_name(&old_name, &new_name))
                            && Self::should_queue_mail_category(&provider, &new_name)
                        {
                            ctx.queued.push((account.to_owned(), mid.clone(), json!({"type":"categorize","value":new_name})));
                        }
                        affected += 1;
                    }
                    self.write_mail_with(&tx, account, mid, Some(&old), &msg, &mut ctx)?;
                }
                self.flush_batch_ctx(&tx, &mut ctx)?;
                let mut next = next.clone();
                next.affected_messages += affected;
                tx.put(key(&["cat-rename", account]), self.pack(&serde_json::to_value(&next)?))?;
                self.commit(tx)?;
                Ok(affected)
            })?;
            next.affected_messages += batch_affected;
            *migration = next;
            batches_run += 1;
        }

        // Phase 2: bounded calendar event batches (with organizer-version bump and Graph queue).
        while migration.messages_done && !migration.events_done && batches_run < max_batches {
            let mut ev_ids = vec![];
            let mut next = migration.clone();
            let mut scanned = 0;
            let prefix = key(&["record", account, "calendar"]);
            let mut opts = ReadOptions::default();
            opts.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            let after = migration.cursor.as_deref();
            for row in self.db.iterator_opt(IteratorMode::From(after.unwrap_or(&prefix), Direction::Forward), opts)
                .filter(|r| r.as_ref().map_or(true, |(k, _)| Some(k.as_ref()) != after))
                .take(batch_size)
            {
                let (rk, bytes) = row?;
                scanned += 1;
                next.cursor = Some(rk.to_vec());
                let ev = self.unpack(&bytes)?;
                if crate::categories::names_of(&ev)
                    .iter()
                    .any(|c| crate::categories::same_name(c, &old_name) && c.as_str() != new_name.as_str())
                {
                    let eid = val(&ev, "/id");
                    if !eid.is_empty() {
                        ev_ids.push(eid);
                    }
                }
            }
            if scanned < batch_size {
                next.events_done = true;
                next.cursor = None;
            }
            ev_ids.sort();
            ev_ids.dedup();
            let _guards: Vec<_> = ev_ids.iter().map(|id| self.lock_event(account, id)).collect();
            let cal_changed = self.retrying(|| {
                let tx = self.tx();
                let provider = self.provider_of_tx(&tx, account)?;
                if !ev_ids.is_empty() {
                    Self::mark_organizer_edit(&tx, account, "calendar")?;
                }
                tx.get_for_update(key(&["cat-rename", account]), true)?;
                let mut changed_any = false;
                for eid in &ev_ids {
                    let ek = Self::record_key(account, "calendar", eid);
                    let Some(bytes) = tx.get_for_update(&ek, true)? else {
                        continue;
                    };
                    let mut ev = self.unpack(&bytes)?;
                    let old_cats = crate::categories::names_of(&ev);
                    let mut next_cats: Vec<String> = vec![];
                    let mut changed = false;
                    for c in &old_cats {
                        if crate::categories::same_name(c, &old_name) {
                            if c != &new_name {
                                changed = true;
                            }
                            if !next_cats.iter().any(|n| crate::categories::same_name(n, &new_name)) {
                                next_cats.push(new_name.clone());
                            }
                        } else if !next_cats.iter().any(|n| crate::categories::same_name(n, c)) {
                            next_cats.push(c.clone());
                        }
                    }
                    if changed {
                        ev["categories"] = json!(next_cats);
                        tx.put(ek, self.pack(&ev))?;
                        if provider == "outlook" {
                            let cal_id = val(&ev, "/calendarId");
                            self.queue_calendar(
                                &tx,
                                account,
                                eid,
                                &cal_id,
                                &json!({"type":"rename-category","old":old_name,"new":new_name}),
                            )?;
                        }
                        changed_any = true;
                    }
                }
                tx.put(key(&["cat-rename", account]), self.pack(&serde_json::to_value(&next)?))?;
                self.commit(tx)?;
                Ok(changed_any)
            })?;
            *migration = next;
            if cal_changed {
                self.calendar_changed();
            }
            batches_run += 1;
        }

        if migration.messages_done && migration.events_done {
            // Fence refreshes started during the last batch, even when no
            // cached event matched or a restart resumed after events_done.
            self.retrying(|| {
                let tx = self.tx();
                if old_name != new_name {
                    Self::mark_organizer_edit(&tx, account, "calendar")?;
                }
                tx.delete(key(&["cat-rename", account]))?;
                self.commit(tx)
            })?;
            self.bump_category_version(account);
            return Ok(true);
        }
        Ok(false)
    }
    /// Renames (and optionally recolours / updates provider ID of) a category
    /// in `account`'s master list, propagating the new name in resumable bounded
    /// batches across messages and calendar events. Returns the updated category
    /// and how many messages were updated.
    #[cfg(test)]
    pub fn rename_category(
        &self,
        account: &str,
        id: &str,
        new_name: &str,
        new_color: Option<&str>,
        new_id: Option<&str>,
    ) -> Result<(crate::categories::Category, usize)> {
        let new_name = crate::categories::clean_name(new_name)?;
        let new_color = new_color.map(crate::categories::normalize_color).transpose()?;
        let list = self.categories(account)?;
        let Some(old) = list.iter().find(|c| c.id == id).cloned() else {
            return Err(terminal_err(crate::i18n::tr("Category not found.")));
        };
        let mut migration = CategoryRenameMigration {
            old_id: old.id.clone(),
            old_name: old.name.clone(),
            new_name,
            color: new_color.unwrap_or(old.color),
            new_id: new_id.filter(|s| !s.is_empty()).map(str::to_owned),
            delete_attempted: false,
            restoring: false,
            remote_attempted: true,
            remote_created: true,
            remote_deleted: true,
            master_updated: false,
            messages_done: false,
            events_done: false,
            affected_messages: 0,
            cursor: None,
        };
        let updated = self.apply_rename_master_step(account, &mut migration)?;
        self.apply_rename_batches(account, &mut migration, CATEGORY_RENAME_BATCH, usize::MAX)?;
        Ok((updated, migration.affected_messages))
    }
    /// Removes a category from `account`'s master list.
    pub fn delete_category(&self, account: &str, id: &str) -> Result<crate::categories::Category> {
        self.bump_category_version(account);
        let removed = self.retrying(|| {
            let tx = self.tx();
            if account != crate::calendar::LOCAL && tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            let k = key(&["categories", account]);
            let mut list: Vec<crate::categories::Category> = match tx.get_for_update(&k, true)? {
                Some(raw) => serde_json::from_value(self.unpack(&raw)?)?,
                None => vec![],
            };
            let Some(pos) = list.iter().position(|c| c.id == id) else {
                return Err(terminal_err(crate::i18n::tr("Category not found.")));
            };
            let gone = list.remove(pos);
            tx.put(k, self.pack(&serde_json::to_value(&list)?))?;
            self.commit(tx)?;
            Ok(gone)
        })?;
        self.bump_category_version(account);
        Ok(removed)
    }
    /// Writes one encrypted per-account setting, only while the account exists.
    fn put_account_setting(&self, family: &str, account: &str, v: &Value) -> Result<()> {
        // Retried: a sync storing mail holds the sender lists while it does.
        self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            tx.put(key(&[family, account]), self.pack(v))?;
            self.commit(tx)
        })
    }
    pub fn theme(&self) -> Result<String> {
        Ok(self
            .db
            .get(key(&["settings", "theme"]))?
            .and_then(|s| String::from_utf8(s).ok())
            .unwrap_or_else(|| "System".into()))
    }
    pub fn set_theme(&self, v: &str) -> Result<()> {
        self.db.put(key(&["settings", "theme"]), v.as_bytes())?;
        Ok(())
    }
    /// What the shared Maktab settings said when Bareed last agreed with them.
    pub fn shared_seen(&self) -> Result<Option<String>> {
        Ok(self.db.get(key(&["settings", "shared-seen"]))?.and_then(|s| String::from_utf8(s).ok()))
    }
    pub fn set_shared_seen(&self, v: &str) -> Result<()> {
        self.db.put(key(&["settings", "shared-seen"]), v.as_bytes())?;
        Ok(())
    }
    pub fn language(&self) -> Result<String> {
        let raw = self
            .db
            .get(key(&["settings", "language"]))?
            .and_then(|s| String::from_utf8(s).ok())
            .unwrap_or_else(|| "system".into());
        Ok(crate::i18n::normalize_pref(&raw).into())
    }
    pub fn set_language(&self, v: &str) -> Result<()> {
        let norm = crate::i18n::normalize_pref(v);
        self.db.put(key(&["settings", "language"]), norm.as_bytes())?;
        Ok(())
    }
    pub fn hijri_dates(&self) -> Result<bool> {
        Ok(self.db.get(key(&["settings", "hijri"]))?.as_deref() == Some(b"1"))
    }
    pub fn set_hijri_dates(&self, on: bool) -> Result<()> {
        self.db.put(key(&["settings", "hijri"]), if on { b"1" } else { b"0" })?;
        Ok(())
    }
    /// The dark theme adapts the colours of messages made for a light
    /// page. On unless the reader turned it off.
    pub fn adapt_mail(&self) -> Result<bool> {
        Ok(self.db.get(key(&["settings", "adapt-mail"]))?.as_deref() != Some(b"0"))
    }
    pub fn set_adapt_mail(&self, on: bool) -> Result<()> {
        self.db.put(key(&["settings", "adapt-mail"]), if on { b"1" } else { b"0" })?;
        Ok(())
    }
    /// How people like to write: font, format, reply audience and window.
    pub fn writing(&self) -> Result<crate::signature::Writing> {
        let raw = self.db.get(key(&["settings", "writing"]))?.unwrap_or_default();
        Ok(crate::signature::Writing::parse(&String::from_utf8_lossy(&raw)))
    }
    pub fn set_writing(&self, writing: &crate::signature::Writing) -> Result<()> {
        self.db.put(key(&["settings", "writing"]), serde_json::to_vec(writing)?)?;
        Ok(())
    }
    pub fn auto_read(&self) -> Result<bool> {
        Ok(self.db.get(key(&["settings", "auto-read"]))?.as_deref() != Some(b"0"))
    }
    pub fn set_auto_read(&self, on: bool) -> Result<()> {
        tracing::debug!(on, "Saving automatic read preference");
        self.db.put(
            key(&["settings", "auto-read"]),
            if on { b"1" } else { b"0" },
        )?;
        Ok(())
    }
    fn queue_calendar(
        &self,
        tx: &Tx,
        account: &str,
        event_id: &str,
        calendar_id: &str,
        action: &Value,
    ) -> Result<()> {
        if !calendar_id.is_empty() && self.calendars(account)?.iter()
            .any(|c| c["id"] == calendar_id && c["canEdit"] == false)
        {
            return Ok(());
        }
        let seq_key = key(&["sequence", account]);
        let prev = tx
            .get_for_update(&seq_key, true)?
            .map(|b| b.try_into().map(u64::from_be_bytes))
            .transpose()
            .map_err(|_| "Invalid queue sequence")?
            .unwrap_or(0);
        let seq = prev.checked_add(1).ok_or("Queue sequence overflow")?;
        tx.put(seq_key, seq.to_be_bytes())?;
        let dirty = key(&["cal-dirty", account, event_id]);
        let count = tx
            .get_for_update(&dirty, true)?
            .map(|b| b.try_into().map(u64::from_be_bytes))
            .transpose()
            .map_err(|_| "Invalid queue count")?
            .unwrap_or(0);
        tx.put(dirty, (count + 1).to_be_bytes())?;
        tx.put(
            key(&["cal-pending", account, &format!("{seq:016x}")]),
            self.pack(&json!({"event":event_id,"calendar":calendar_id,"action":action,"sequence":seq})),
        )?;
        Ok(())
    }
    #[cfg(test)]
    pub fn pending_calendar(&self, account: &str) -> Result<Vec<(Vec<u8>, Value)>> {
        self.pending_calendar_after(account, None)
    }
    pub fn pending_calendar_after(
        &self,
        account: &str,
        after: Option<&[u8]>,
    ) -> Result<Vec<(Vec<u8>, Value)>> {
        let prefix = key(&["cal-pending", account]);
        let mut opts = ReadOptions::default();
        opts.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let from = after.unwrap_or(&prefix);
        self.db
            .iterator_opt(IteratorMode::From(from, Direction::Forward), opts)
            .filter(|row| {
                row.as_ref()
                    .map_or(true, |(k, _)| Some(k.as_ref()) != after)
            })
            .take(100)
            .map(|row| {
                let (k, v) = row?;
                Ok((k.to_vec(), self.unpack(&v)?))
            })
            .collect()
    }
    pub fn calendar_pending(&self, k: &[u8]) -> Result<bool> {
        Ok(self.db.get(k)?.is_some())
    }
    pub fn ack_calendar(&self, account: &str, event_id: &str, k: &[u8]) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            Self::mark_organizer_edit(&tx, account, "calendar")?;
            if tx.get_for_update(k, true)?.is_none() {
                return Ok(());
            }
            let dirty = key(&["cal-dirty", account, event_id]);
            if let Some(bytes) = tx.get_for_update(&dirty, true)? {
                let count = u64::from_be_bytes(bytes.try_into().map_err(|_| "Invalid queue count")?);
                if count <= 1 {
                    tx.delete(dirty)?;
                } else {
                    tx.put(dirty, (count - 1).to_be_bytes())?;
                }
            }
            tx.delete(k)?;
            self.commit(tx)
        })
    }
    fn skip_archive(msg: &Value, action: &Value) -> bool {
        action["archiveAll"] == true && action["inbox"].is_string() && msg["folder"] != action["inbox"]
    }
    fn apply_with(
        &self,
        tx: &Tx,
        account: &str,
        id: &str,
        msg: &mut Value,
        action: &Value,
        ctx: &mut WriteBatchCtx,
    ) -> Result<()> {
        if msg["pendingPurge"].is_string() {
            return Err(crate::i18n::tr("Waiting to delete this message").into());
        }
        let action_type = val(action, "/type");
        if Self::skip_archive(msg, action) {
            return Ok(());
        }
        // Copies discovered on the next sync must not copy themselves again.
        if action_type == "copy" && msg["folder"] == action["value"] {
            return Ok(());
        }
        if action_type == "copy" && account == "sample" {
            let destination = val(action, "/value");
            if !physical_id(&self.config(account)?, &destination) {
                return Err(crate::i18n::tr("No supported destination for this copy.").into());
            }
            let copy_id = uid();
            let mut copy = msg.clone();
            copy["id"] = json!(copy_id);
            copy["folder"] = json!(destination);
            if let Some(obj) = copy.as_object_mut() {
                obj.remove("remote");
            }
            self.write_mail_with(tx, account, &copy_id, None, &copy, ctx)?;
            msg["lastRuleEffect"] = json!(copy_id);
            return Ok(());
        }
        if matches!(action_type.as_str(), "copy" | "play sound" | "show alert") {
            return self.stage_rule_effect(tx, account, id, msg, action);
        }
        if action_type == "move" && action["purgeAfterMove"] == true {
            self.stage_rule_effect(
                tx,
                account,
                id,
                msg,
                &json!({"type":"purge","folder":action["value"]}),
            )?;
        }
        let mut cleaned;
        let action = if matches!(action_type.as_str(), "categorize" | "uncategorize") {
            cleaned = action.clone();
            cleaned["value"] = json!(crate::categories::clean_name(&val(action, "/value"))?);
            &cleaned
        } else {
            action
        };
        let (field, value) = match action_type.as_str() {
            "snooze" => {
                if msg["folder"] != action["inbox"] {
                    return Err(crate::i18n::tr("Select a message in Inbox.").into());
                }
                self.apply_with(
                    tx,
                    account,
                    id,
                    msg,
                    &json!({"type":"move","value":action["value"],"source":action["inbox"]}),
                    ctx,
                )?;
                msg["wakeAt"] = action["at"].clone();
                tx.put(
                    Self::record_key(account, "wake", id),
                    self.pack(&json!({"id":id,"at":action["at"],"inbox":action["inbox"]})),
                )?;
                return Ok(());
            }
            "wake" => {
                if !msg["wakeAt"].is_number() || (action["at"].is_number() && msg["wakeAt"] != action["at"]) {
                    return Ok(());
                }
                let source = msg["folder"].clone();
                self.apply_with(
                    tx,
                    account,
                    id,
                    msg,
                    &json!({"type":"move","value":action["inbox"],"source":source}),
                    ctx,
                )?;
                self.apply_with(
                    tx,
                    account,
                    id,
                    msg,
                    &json!({"type":"mark unread","source":action["inbox"]}),
                    ctx,
                )?;
                msg["wokeAt"] = action["now"].clone();
                return Ok(());
            }
            "set importance"
                if matches!(action["value"].as_str(), Some("low" | "normal" | "high")) =>
            {
                ("importance", action["value"].clone())
            }
            "mark read" => ("isRead", json!(true)),
            "mark unread" => ("isRead", json!(false)),
            "pin" | "unpin" => ("pinned", json!(action_type == "pin")),
            "flag" => ("flagged", json!(true)),
            "unflag" => ("flagged", json!(false)),
            "move" => {
                let dest = val(action, "/value");
                if action["report"] == "notJunk" || action["notJunk"] == true {
                    msg["isJunk"] = json!(false);
                    msg["notJunkOverride"] = json!(true);
                    for field in ["gmailLabels", "labels", "flags"] {
                        if let Some(arr) = msg.get_mut(field).and_then(Value::as_array_mut) {
                            arr.retain(|v| {
                                !v.as_str().is_some_and(crate::pictures::is_junk_label)
                            });
                        }
                    }
                } else if action["report"] == "junk"
                    || self.account_meta(ctx, account).is_junk_folder(&dest)
                {
                    if let Some(obj) = msg.as_object_mut() {
                        obj.remove("notJunkOverride");
                    }
                }
                ("folder", action["value"].clone())
            }
            "categorize" => {
                let name = val(action, "/value");
                let mut cats = crate::categories::names_of(msg);
                if !cats.iter().any(|s| crate::categories::same_name(s, &name)) {
                    cats.push(name);
                }
                ("categories", json!(cats))
            }
            "uncategorize" => {
                let name = val(action, "/value");
                let mut cats = crate::categories::names_of(msg);
                cats.retain(|s| !crate::categories::same_name(s, &name));
                ("categories", json!(cats))
            }
            "classify" => {
                let Some(tab) = crate::focused::normalize(&val(action, "/value")) else {
                    return Err(crate::i18n::tr("Unknown inbox tab.").into());
                };
                ("inferenceClassification", json!(tab))
            }
            _ => return Err(crate::i18n::tr("Unknown mail action").into()),
        };
        if field == "folder" && msg[field] != value {
            msg.as_object_mut().unwrap().remove("wokeAt");
            msg.as_object_mut().unwrap().remove("wakeAt");
            tx.delete(Self::record_key(account, "wake", id))?;
        }
        let follow_up = (field == "flagged").then(|| {
            if action["followUp"].is_object() {
                action["followUp"].clone()
            } else {
                json!({"flagStatus":if value == true {"flagged"} else {"notFlagged"}})
            }
        });
        let changed_date = follow_up.as_ref().is_some_and(|flag| UndoEdit::state(msg, "flag") != *flag);
        let changed = UndoEdit::state(msg, field) != value;
        let in_place_not_junk = action_type == "move"
            && !changed
            && (action["report"] == "notJunk" || action["notJunk"] == true);
        if changed || changed_date || in_place_not_junk {
            if let Some(flag) = follow_up { msg["flag"] = flag; }
            if matches!(field, "folder" | "isRead") {
                msg["localEdit"] = json!(uid());
            }
            msg[field] = value;
            let should_queue = if account == "sample" || field == "importance" {
                false
            } else if in_place_not_junk {
                // In-place Not junk (already in Inbox, e.g. IMAP $Junk / Gmail label / Proton SpamScore):
                // local marks are already cleared; only IMAP needs server keyword clearing.
                self.account_meta(ctx, account).provider.as_deref() == Some("imap")
            } else if matches!(action_type.as_str(), "categorize" | "uncategorize") {
                let provider = self.provider_of_tx(tx, account)?;
                Self::should_queue_mail_category(&provider, &val(action, "/value"))
            } else if field == "pinned" {
                self.account_meta(ctx, account).provider.as_deref() == Some("imap")
            } else if action_type == "classify" || (field == "flagged" && !changed) {
                self.account_meta(ctx, account).provider.as_deref() == Some("outlook")
            } else {
                true
            };
            if should_queue {
                let mut queued = action.clone();
                // Older saved rules only carry the destination folder ID.
                if action_type == "move" && self.account_meta(ctx, account).targets_all_mail(action) {
                    queued["archiveAll"] = json!(true);
                }
                ctx.queued.push((account.to_owned(), id.to_owned(), queued));
            }
        }
        Ok(())
    }
    /// A Starred row can disappear or acquire a different UID after selection.
    /// Recheck the selected local identity without creating a replacement.
    pub(crate) fn archive_inbox_id(&self, account: &str, id: &str, action: &Value) -> Result<bool> {
        self.retrying(|| {
            let tx = self.tx();
            let Some(row) = tx.get_for_update(Self::record_key(account, "Mail", id), true)? else {
                return Ok(false);
            };
            let old = self.unpack(&row)?;
            if old["folder"] != action["inbox"] || old["pendingPurge"].is_string() {
                return Ok(false);
            }
            let mut msg = old.clone();
            let mut ctx = WriteBatchCtx::default();
            self.apply_with(&tx, account, id, &mut msg, action, &mut ctx)?;
            self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
            self.flush_batch_ctx(&tx, &mut ctx)?;
            self.commit(tx)?;
            Ok(true)
        })
    }
    /// A label search proved this Inbox UID exists. Queue against that
    /// identity even if the Inbox has not synced the message yet.
    pub(crate) fn archive_inbox_copy(
        &self, account: &str, remote: &str, selected: &Value, action: &Value,
    ) -> Result<bool> {
        self.retrying(|| {
            let tx = self.tx();
            // A label lookup may finish after account removal. Hold both
            // shared locks through commit, before taking Mail and remote locks.
            if tx.get_for_update(key(&["account", account]), false)?.is_none() {
                return Ok(false);
            }
            let migration = self.active_rename(&tx, account)?;
            let rk = key(&["remote", account, remote]);
            let mapping = tx.get(&rk)?;
            let id = mapping.clone().map(String::from_utf8).transpose()?.unwrap_or_else(uid);
            let mk = Self::record_key(account, "Mail", &id);
            let old = tx.get_for_update(mk, true)?.map(|b| self.unpack(&b)).transpose()?;
            if tx.get_for_update(&rk, true)? != mapping {
                return Err(Box::new(RemoteChanged));
            }
            let mut msg = old.clone().unwrap_or_else(|| {
                let mut copy = selected.clone();
                if let Some(fields) = copy.as_object_mut() {
                    for field in ["wakeAt", "wokeAt", "localEdit"] {
                        fields.remove(field);
                    }
                }
                copy["id"] = json!(id);
                copy["remote"] = json!(remote);
                copy["folder"] = action["inbox"].clone();
                copy
            });
            if msg["folder"] != action["inbox"] || msg["pendingPurge"].is_string() {
                return Ok(false);
            }
            let mut ctx = WriteBatchCtx::default();
            self.apply_with(&tx, account, &id, &mut msg, action, &mut ctx)?;
            self.rename_synced_item(&tx, account, &id, &mut msg, migration.as_ref(), Some(&mut ctx))?;
            tx.put(rk, id.as_bytes())?;
            self.write_mail_with(&tx, account, &id, old.as_ref(), &msg, &mut ctx)?;
            self.flush_batch_ctx(&tx, &mut ctx)?;
            self.commit(tx)?;
            Ok(true)
        })
    }

    /// Applies one change to a message. A lock conflict is retried.
    pub fn mail_action(&self, account: &str, id: &str, action: Value) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            let bytes = tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
            if action["type"] == "wake" && action["at"].is_number() {
                if let Some(row) = &bytes {
                    if self.unpack(row)?["pendingPurge"].is_string() { return Ok(()); }
                }
                let k = Self::record_key(account, "wake", id);
                if let Some(timer) = tx.get_for_update(&k, true)? {
                    if self.unpack(&timer)?["at"] == action["at"] {
                        tx.delete(k)?;
                    }
                }
                if bytes.is_none() {
                    return self.commit(tx);
                }
            }
            let old = self.unpack(&bytes.ok_or(crate::i18n::tr("Message not found"))?)?;
            let mut msg = old.clone();
            let mut ctx = WriteBatchCtx::default();
            match action["type"].as_str() {
                Some("resolve") => {
                    if msg["folder"] == "@snoozed" {
                        msg["folder"] = action["value"].clone();
                    }
                }
                _ => self.apply_with(&tx, account, id, &mut msg, &action, &mut ctx)?,
            }
            if old != msg {
                self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
                self.flush_batch_ctx(&tx, &mut ctx)?;
            }
            self.commit(tx)
        })
    }
    /// Patch only the unindexed reader cache in the current encrypted body.
    /// Keep pictureHtml absent on pre-CID records: IMAP uses that distinction
    /// to schedule a full MIME recovery. A true value reuses identical HTML,
    /// and an empty string remembers an unsupported layout.
    pub(crate) fn cache_reader_html(&self, account: &str, id: &str, html: &str, recovered: &str) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            let key = Self::record_key(account, "Mail", id);
            let Some(raw) = tx.get_for_update(&key, true)? else { return Ok(()) };
            let mut msg = self.unpack(&raw)?;
            if msg["html"] != html || !msg["readerCache"].is_null()
                || msg["pictureHtml"].as_str().is_some_and(|s| !s.is_empty())
            {
                return Ok(());
            }
            msg["readerCache"] = if recovered == html { Value::Bool(true) } else { json!(recovered) };
            self.put_mail_record(&tx, account, id, &msg, &mut WriteBatchCtx::default())?;
            // The display projection did not change. Do not schedule another refresh.
            tx.commit()?;
            Ok(())
        })
    }

    /// A body fetch can finish after a deletion or a flag edit. Update only
    /// the existing copy, without replaying rules or touching pending actions.
    pub fn cache_proton_body(&self, account: &str, id: &str, remote: &str, patch: &Value) -> Result<Value> {
        self.retrying(|| {
            let tx = self.tx();
            let raw = tx.get_for_update(Self::record_key(account, "Mail", id), true)?
                .ok_or(crate::i18n::tr("This message is no longer available."))?;
            let old = self.unpack(&raw)?;
            if old["remote"] != remote || old["protonBody"] != true || !patch["body"].is_object() {
                return Err(crate::i18n::tr("Proton message changed. Refresh and try again.").into());
            }
            let mut msg = old.clone();
            if patch
                .get("protonRefused")
                .and_then(Value::as_str)
                .is_none_or(str::is_empty)
            {
                msg.as_object_mut().unwrap().remove("protonRefused");
            }
            for field in [
                "body",
                "html",
                "pictureHtml",
                "protonRefused",
                "protonSignature",
                "attachments",
                "hasAttachments",
                "authHeaders",
                "authResults",
                "spamFlag",
                "exchangeScl",
                "pathHints",
                "policyEvidenceVersion",
                "bimiSelector",
                "bimiSelectorDkimDomains",
                "bimiSelectorDkimSignatures",
            ]
            .into_iter()
            .chain(crate::rules::LOOP_HEADER_FIELDS)
            {
                if let Some(value) = patch.get(field) {
                    msg[field] = value.clone();
                }
            }
            self.write_mail(&tx, account, id, Some(&old), &msg)?;
            // Quietly cache policy evidence without bumping `store.revision`;
            // callers reconcile clean evidence or tighten immediately without flicker.
            tx.commit()?;
            Ok(msg)
        })
    }
    /// Persists bounded picture-policy evidence (`authHeaders`, `spamFlag`,
    /// `exchangeScl`, `pathHints`, `policyEvidenceVersion`) fetched on demand for a message,
    /// without replaying rules or touching pending actions.
    pub fn cache_policy_headers(
        &self,
        account: &str,
        id: &str,
        remote: &str,
        patch: &Value,
    ) -> Result<Value> {
        self.retrying(|| {
            let tx = self.tx();
            let raw = tx
                .get_for_update(Self::record_key(account, "Mail", id), true)?
                .ok_or(PolicyTargetGone("This message is no longer available."))?;
            let old = self.unpack(&raw)?;
            if val(&old, "/remote") != remote {
                return Err(PolicyTargetGone("This message moved while checking its headers.").into());
            }
            let mut msg = old.clone();
            for field in crate::pictures::POLICY_EVIDENCE_FIELDS
                .iter()
                .copied()
                .chain(crate::rules::LOOP_HEADER_FIELDS)
            {
                if let Some(value) = patch.get(field) {
                    msg[field] = value.clone();
                }
            }
            self.write_mail(&tx, account, id, Some(&old), &msg)?;
            // Quietly cache policy evidence without bumping `store.revision`;
            // callers reconcile clean evidence or tighten immediately without flicker.
            tx.commit()?;
            Ok(msg)
        })
    }
    /// Keeps the files downloaded for a message (and notes on any skipped),
    /// unless the message changed remote copy in the meantime.
    pub fn set_attachments(&self, account: &str, id: &str, remote: &str, files: Value, skipped: Value) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            let bytes = tx
                .get_for_update(Self::record_key(account, "Mail", id), true)?
                .ok_or(crate::i18n::tr("This message is no longer available."))?;
            let old = self.unpack(&bytes)?;
            if val(&old, "/remote") != remote {
                return Err(crate::i18n::tr("This message moved while its attachments downloaded. Try again.").into());
            }
            let mut msg = old.clone();
            msg["attachments"] = files.clone();
            msg["attachmentsSkipped"] = skipped.clone();
            self.write_mail(&tx, account, id, Some(&old), &msg)?;
            self.commit(tx)
        })
    }
    pub fn save_item(&self, account: &str, kind: &str, item: Value) -> Result<String> {
        Ok(val(&self.store_item(account, kind, item, false)?, "/id"))
    }
    /// Stores an item. A draft carrying `revision` is stored only if that is
    /// still its stored revision; every stored draft gets the next one.
    pub fn store_item(
        &self,
        account: &str,
        kind: &str,
        item: Value,
        claim: bool,
    ) -> Result<Value> {
        self.store_with(account, kind, item, claim, &[])
    }
    /// The same, and it removes these copies of the draft; see `unsaved_copy`.
    fn store_with(
        &self,
        account: &str,
        kind: &str,
        item: Value,
        claim: bool,
        copies: &[String],
    ) -> Result<Value> {
        self.retrying(|| {
            let mut item = item.clone();
            let id = item["id"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(latest_id);
            let k = Self::record_key(account, kind, &id);
            // The claim that a message is being sent must be on disk before a
            // byte leaves: after a power cut the draft would otherwise still
            // look unsent, and go a second time.
            let tx = if claim { self.synced_tx() } else { self.tx() };
            Self::mark_organizer_edit(&tx, account, kind)?;
            let old_item = if let Some(data) = tx.get_for_update(&k, true)? {
                let old = self.unpack(&data)?;
                if kind == "calendar" && tx.get(key(&["cal-dirty", account, &id]))?.is_some() {
                    item["categories"] = json!(crate::categories::names_of(&old));
                }
                if old["delivery"].is_string() {
                    return Err(crate::i18n::tr("Check this draft's delivery status before editing.").into());
                }
                if kind == "drafts" {
                    // A save names the revision its form started from; any other
                    // save since then wins, and this one is refused whole.
                    let current = old["revision"].as_u64().unwrap_or(0);
                    if let Some(expected) = item.get("revision") {
                        if expected.as_u64() != Some(current) {
                            return Err(crate::i18n::tr(STALE_DRAFT).into());
                        }
                    }
                    item["revision"] = json!(current + 1);
                    for field in ["attachments", "html"] {
                        if item.get(field).is_none() {
                            if let Some(v) = old.get(field) {
                                item[field] = v.clone();
                            }
                        }
                    }
                }
                Some(old)
            } else if kind == "drafts" && item["id"].is_string() {
                return Err(crate::i18n::tr("Draft no longer exists.").into());
            } else {
                if kind == "drafts" {
                    item["revision"] = json!(1);
                }
                None
            };
            item["id"] = json!(id);
            if kind == "drafts" {
                Self::forget_in(&tx, account, Some(&id), copies)?;
                if claim || crate::timed::outbox_waiting(&item) || item["sendAt"].is_number() {
                    self.drop_copies(&tx, account, &id)?;
                }
                self.index_send(&tx, account, &id, &item, claim)?;
                let sending = Self::record_key(account, "submitting", &id);
                if claim {
                    tx.put(sending, b"1")?;
                } else {
                    tx.delete(sending)?;
                }
                if claim
                    || !item["uncertainAt"].is_i64()
                    || !item["deliveryNote"].is_string()
                    || item["deliveryNeverSent"] == true
                {
                    tx.delete(Self::record_key(account, "uncertain", &id))?;
                }
            }
            if claim {
                item["delivery"] = json!("sending");
            }
            tx.put(k, self.pack(&item))?;
            if kind == "people" {
                self.update_contact_index_tx(&tx, account, &id, old_item.as_ref(), Some(&item))?;
                self.invalidate_contact_avatars_tx(&tx, account, old_item.as_ref(), Some(&item))?;
            }
            self.commit(tx)?;
            self.changed(kind);
            Ok(item)
        })
    }
    pub fn remove(&self, account: &str, kind: &str, id: &str) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            Self::mark_organizer_edit(&tx, account, kind)?;
            let k = Self::record_key(account, kind, id);
            let bytes = tx
                .get_for_update(&k, true)?
                .ok_or(crate::i18n::tr("Item no longer exists"))?;
            let stored = self.unpack(&bytes)?;
            if stored["sendAt"].is_number() {
                return Err(crate::i18n::tr("Cancel the scheduled delivery first.").into());
            }
            if crate::timed::checking(&stored) {
                return Err(crate::i18n::tr("Checking delivery with Microsoft. Try again shortly.").into());
            }
            if stored["delivery"] == "sending" {
                return Err(crate::i18n::tr("Submission is in progress").into());
            }
            tx.delete(k)?;
            if kind == "drafts" {
                self.drop_copies(&tx, account, id)?;
                tx.delete(Self::record_key(account, "outbox", id))?;
                tx.delete(Self::record_key(account, "uncertain", id))?;
                Self::mark_outbox(&tx, account, id, None)?;
                Self::mark_undo_pending(&tx, account, id, None)?;
            }
            if kind == "Mail" {
                tx.queue_bimi_delete_stamp(account, id);
            }
            if kind == "people" {
                self.update_contact_index_tx(&tx, account, id, Some(&stored), None)?;
                self.invalidate_contact_avatars_tx(&tx, account, Some(&stored), None)?;
            }
            self.commit(tx)?;
            self.changed(kind);
            Ok(())
        })
    }
    #[cfg(test)]
    pub fn ingest(&self, account: &str, id: &str, msg: Value, rules: &[Value]) -> Result<()> {
        let tx = self.tx();
        let k = Self::record_key(account, "Mail", id);
        if tx.get_for_update(&k, true)?.is_some() {
            return Ok(());
        }
        let mut msg = msg;
        msg["id"] = json!(id);
        let mut ctx = WriteBatchCtx::default();
        let config = self.config(account).unwrap_or_default();
        let arrived = msg.clone();
        let matched = crate::rules::matched_rules_in(&config, rules, &arrived);
        crate::rules::mark_all_ran(&matched, &mut msg);
        for action in crate::rules::changes_of(&matched) {
            self.apply_with(&tx, account, id, &mut msg, &action, &mut ctx)?;
        }
        self.write_mail_with(&tx, account, id, None, &msg, &mut ctx)?;
        self.flush_batch_ctx(&tx, &mut ctx)?;
        self.commit(tx)
    }
    /// Stores many new messages, a transaction per thousand, for large fixtures.
    #[cfg(test)]
    pub fn ingest_many(&self, account: &str, messages: Vec<(String, Value)>) -> Result<()> {
        for chunk in messages.chunks(1000) {
            let tx = self.tx();
            let mut ctx = WriteBatchCtx::default();
            for (id, msg) in chunk {
                let mut msg = msg.clone();
                msg["id"] = json!(id);
                self.write_mail_with(&tx, account, id, None, &msg, &mut ctx)?;
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            self.commit(tx)?;
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn forget_search_index(&self) -> Result<()> {
        for ns in ["search", "search2", "searchb"] {
            for row in self.rows(key(&[ns])) {
                self.db.delete(row?.0)?;
            }
        }
        self.db.delete(key(&["settings", "search-index-v2"]))?;
        self.db.delete(key(&["settings", "search-index-v2-at"]))?;
        self.search_v2_ready.store(false, Ordering::Release);
        Ok(())
    }
    /// Simulates an existing profile upgraded before body indexing existed:
    /// clears `searchb` and the body-index markers while keeping `search2`
    /// intact, so tests can verify resumable background body reindexing.
    #[cfg(test)]
    pub fn forget_body_search_index(&self) -> Result<()> {
        for ns in ["searchb", "body-reindex"] {
            for row in self.rows(key(&[ns])) {
                self.db.delete(row?.0)?;
            }
        }
        self.db.delete(key(&["settings", "search-body-index"]))?;
        self.db.delete(key(&["settings", "search-body-index-at"]))?;
        self.db.delete(key(&["settings", "search-body-index-v2"]))?;
        self.db.delete(key(&["settings", "search-body-index-v2-at"]))?;
        self.search_body_ready.store(false, Ordering::Release);
        Ok(())
    }
    /// Returns every raw key in the given namespace, for tests verifying that
    /// no readable message-body plaintext appears on disk.
    #[cfg(test)]
    pub fn raw_namespace_keys(&self, namespace: &str) -> Result<Vec<Vec<u8>>> {
        let mut out = Vec::new();
        for row in self.rows(key(&[namespace])) {
            out.push(row?.0.into_vec());
        }
        Ok(out)
    }
    /// Deletes raw RocksDB keys directly, for concurrency/race tests.
    #[cfg(test)]
    pub fn delete_raw_keys_for_test(&self, keys: &[Vec<u8>]) -> Result<()> {
        let tx = self.tx();
        for k in keys {
            tx.delete(k)?;
        }
        tx.commit()?;
        Ok(())
    }
    /// Returns the decrypted summary JSON (`brief`) for a message, for tests.
    #[cfg(test)]
    pub fn brief_json_for_test(&self, account: &str, id: &str) -> Result<Option<Value>> {
        let Some(raw) = self.db.get(key(&["brief", account, id]))? else {
            return Ok(None);
        };
        Ok(Some(self.unpack(&raw)?))
    }
    /// Strips `size`, `importance`, and `cc` from every stored brief of `account`
    /// to simulate a profile upgraded from before those fields existed.
    #[cfg(test)]
    pub fn strip_legacy_brief_fields_for_test(&self, account: &str) -> Result<()> {
        let prefix = key(&["brief", account]);
        let keys: Vec<(Box<[u8]>, Box<[u8]>)> = self
            .rows(prefix)
            .collect::<std::result::Result<_, _>>()?;
        let tx = self.tx();
        for (k, raw) in keys {
            let mut v = self.unpack(&raw)?;
            if let Some(obj) = v.as_object_mut() {
                obj.remove("size");
                obj.remove("importance");
                obj.remove("cc");
            }
            tx.put(k, self.pack(&v))?;
        }
        tx.commit()?;
        Ok(())
    }
    /// Simulates an older Bareed build writing to a profile whose body index was
    /// already marked complete: ingests `new_id` without `searchb` or `size`/`cc`/`importance`
    /// in `brief`, updates `existing_id`'s body & `brief` in place under the same
    /// `(folder, sort, id)` without touching `searchb`, and inserts an orphaned `searchb`
    /// key for a message deleted/moved by the older build.
    #[cfg(test)]
    pub fn simulate_older_bareed_write_for_test(
        &self,
        account: &str,
        new_id: &str,
        new_msg: Value,
        existing_id: &str,
        updated_body: &str,
        orphan_folder: &str,
        orphan_id: &str,
    ) -> Result<()> {
        let tx = self.tx();
        // 1. New message written by older Bareed: record + list + legacy brief (no size/cc/importance, no searchb).
        let mut nm = new_msg;
        nm["id"] = json!(new_id);
        let group = self.group(&tx, account, new_id, &nm)?;
        let (keys, mut brief) = self.listing(account, new_id, &nm, &group);
        if let Some(obj) = brief.as_object_mut() {
            obj.remove("size");
            obj.remove("importance");
            obj.remove("cc");
        }
        let summary_key = key(&["brief", account, new_id]);
        tx.put(Self::record_key(account, "Mail", new_id), self.pack(&nm))?;
        tx.put(&summary_key, self.pack(&brief))?;
        for k in keys {
            tx.put(k, &summary_key)?;
        }
        // 2. Existing message overwritten in place under the SAME (folder, sort, id) with new body & fresh brief.
        let ek = Self::record_key(account, "Mail", existing_id);
        if let Some(raw) = tx.get_for_update(&ek, true)? {
            let mut em = self.unpack(&raw)?;
            em["body"]["content"] = json!(updated_body);
            let egroup = self.group(&tx, account, existing_id, &em)?;
            let (_, mut ebrief) = self.listing(account, existing_id, &em, &egroup);
            if let Some(obj) = ebrief.as_object_mut() {
                obj.remove("size");
                obj.remove("importance");
                obj.remove("cc");
            }
            tx.put(&ek, self.pack(&em))?;
            tx.put(key(&["brief", account, existing_id]), self.pack(&ebrief))?;
        }
        // 3. Orphaned searchb key left behind after older Bareed moved/deleted a message.
        let base = crate::body_index::base_hmac(&self.search_key);
        let orphan_bloom = crate::body_index::encode_bloom(
            &base,
            account,
            orphan_id,
            &["orp".into()],
            false,
            [0u8; crate::body_index::BRIEF_TAG_LEN],
        );
        tx.put(
            key(&["searchb", account, orphan_folder, &sort_key(1_700_000_000_000_000), orphan_id]),
            orphan_bloom,
        )?;
        tx.commit()?;
        Ok(())
    }
    /// Simulates a profile upgraded from Bareed v1 search (before Arabic
    /// normalization and the `"search2"` namespace): removes `"search2"` and
    /// the v2 marker, and writes real v1 `"search"` postings using `.to_lowercase()`.
    #[cfg(test)]
    pub fn simulate_v1_search_index(&self) -> Result<()> {
        self.forget_search_index()?;
        let tx = self.tx();
        for row in self.rows(key(&["record"])) {
            let (k, v) = row?;
            let parts = split_key(&k);
            if parts.len() == 4 && parts[2] == b"Mail" {
                let account = String::from_utf8_lossy(parts[1]).into_owned();
                let id = String::from_utf8_lossy(parts[3]).into_owned();
                let msg = self.unpack(&v)?;
                let brief_key = key(&["brief", &account, &id]);
                for sk in self.legacy_search_keys(&account, &id, &msg) {
                    tx.put(sk, &brief_key)?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }
    #[cfg(test)]
    pub fn count_search_postings(&self, namespace: &str) -> Result<usize> {
        Ok(self.rows(key(&[namespace])).count())
    }
    #[cfg(test)]
    pub fn bind_remote_for_test(&self, account: &str, remote: &str, id: &str) -> Result<()> {
        self.db.put(key(&["remote", account, remote]), id.as_bytes())?;
        Ok(())
    }
    #[cfg(test)]
    pub fn corrupt_mail_record_for_test(&self, account: &str, id: &str) -> Result<()> {
        self.db.put(Self::record_key(account, "Mail", id), b"not a valid record")?;
        Ok(())
    }
    /// Leaves the profile as one from before the sender index.
    #[cfg(test)]
    pub fn forget_sender_index_for_test(&self) {
        for family in ["from", "from-ready"] {
            for row in self.rows(key(&[family])) {
                self.db.delete(row.unwrap().0).unwrap();
            }
        }
    }
    #[cfg(test)]
    pub fn delete_mail_record_for_test(&self, account: &str, id: &str) -> Result<()> {
        self.db.delete(Self::record_key(account, "Mail", id))?;
        Ok(())
    }
    #[cfg(test)]
    pub fn is_unindexable_for_test(&self, account: &str, id: &str) -> Result<bool> {
        Ok(self.db.get(key(&["unindexable", account, id]))?.is_some())
    }
    #[cfg(test)]
    pub fn strip_brief_fields_for_test(&self, account: &str, id: &str, fields: &[&str]) -> Result<()> {
        let bk = key(&["brief", account, id]);
        if let Some(raw) = self.db.get(&bk)? {
            let mut v = self.unpack(&raw)?;
            if let Some(obj) = v.as_object_mut() {
                for f in fields {
                    obj.remove(*f);
                }
            }
            self.db.put(bk, self.pack(&v))?;
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn alias_count_for_test(&self, account: &str) -> Result<usize> {
        Ok(self.rows(key(&["alias", account])).count())
    }
    /// Overwrites only the `Mail` record's `wokeAt` field without updating any
    /// index (`thread`/`brief`/`woke`), simulating a stale Mail timestamp.
    #[cfg(test)]
    pub fn set_mail_woke_at_raw_for_test(&self, account: &str, id: &str, woke_at: i64) -> Result<()> {
        let mk = Self::record_key(account, "Mail", id);
        if let Some(raw) = self.db.get(&mk)? {
            let mut msg = self.unpack(&raw)?;
            msg["wokeAt"] = json!(woke_at);
            self.db.put(mk, self.pack(&msg))?;
        }
        Ok(())
    }
    #[cfg(test)]
    pub fn delete_woke_and_corrupt_brief_for_test(&self, account: &str, id: &str) -> Result<()> {
        self.db.put(key(&["brief", account, id]), b"corrupt brief")?;
        let to_del: Vec<Box<[u8]>> = self
            .rows(key(&["woke", account]))
            .filter_map(|r| r.ok().map(|(k, _)| k))
            .filter(|k| split_key(k).get(3).copied() == Some(id.as_bytes()))
            .collect();
        for k in to_del {
            self.db.delete(k)?;
        }
        Ok(())
    }
    /// Verifies that for every conversation tag in `(account, folder)`, the
    /// `convstat` total equals the exact count of `conv` keys and `members`
    /// keys in that folder, returning `(tag, convstat_total, conv_count, members_count)`.
    #[cfg(test)]
    pub fn conv_consistency_for_test(&self, account: &str, folder: &str) -> Result<Vec<(String, u64, usize, usize)>> {
        let mut tags = BTreeSet::new();
        let mut stat_map = std::collections::HashMap::<String, u64>::new();
        for row in self.rows(key(&["convstat", account, folder])) {
            let (k, v) = row?;
            if let Some(tag) = split_key(&k).get(3).map(|p| String::from_utf8_lossy(p).into_owned()) {
                let (total, _) = counts(Some(v.to_vec()));
                tags.insert(tag.clone());
                stat_map.insert(tag, total);
            }
        }
        let mut conv_map = std::collections::HashMap::<String, usize>::new();
        for row in self.rows(key(&["conv", account, folder])) {
            let (k, _) = row?;
            if let Some(tag) = split_key(&k).get(3).map(|p| String::from_utf8_lossy(p).into_owned()) {
                tags.insert(tag.clone());
                *conv_map.entry(tag).or_default() += 1;
            }
        }
        let mut mem_map = std::collections::HashMap::<String, usize>::new();
        for row in self.rows(key(&["members", account])) {
            let (k, _) = row?;
            let parts = split_key(&k);
            if parts.len() == 6 && parts[5] == folder.as_bytes() {
                let tag = String::from_utf8_lossy(parts[2]).into_owned();
                tags.insert(tag.clone());
                *mem_map.entry(tag).or_default() += 1;
            }
        }
        Ok(tags
            .into_iter()
            .map(|t| {
                (
                    t.clone(),
                    stat_map.get(&t).copied().unwrap_or(0),
                    conv_map.get(&t).copied().unwrap_or(0),
                    mem_map.get(&t).copied().unwrap_or(0),
                )
            })
            .collect())
    }
    #[cfg(test)]
    pub fn search_candidate_namespaces(
        &self,
        account: &str,
        folder: &str,
        filter: &crate::search::Filter,
    ) -> Vec<String> {
        let mut legacy = BTreeSet::new();
        if !self.search_v2_ready.load(Ordering::Acquire) {
            for term in filter.legacy_indexed_terms() {
                legacy.extend(self.legacy_tokens(term));
            }
        }
        self.candidates_for_filter(account, folder, filter, &legacy, &|| false)
            .unwrap_or_default()
            .into_iter()
            .filter_map(|src| {
                let p = match &src {
                    CandidateSource::Prefix(p) | CandidateSource::BodyBloom { prefix: p, .. } => p,
                };
                split_key(p).first().map(|ns| String::from_utf8_lossy(ns).into_owned())
            })
            .collect()
    }
    #[cfg(test)]
    pub fn erase_mail_for_test(&self, account: &str, id: &str) -> Result<()> {
        let tx = self.tx();
        let k = Self::record_key(account, "Mail", id);
        if let Some(bytes) = tx.get_for_update(&k, true)? {
            let msg = self.unpack(&bytes)?;
            let mut ctx = WriteBatchCtx::default();
            self.erase_mail(&tx, account, id, &msg, &mut ctx)?;
            self.flush_batch_ctx(&tx, &mut ctx)?;
        }
        self.commit(tx)
    }
    /// Makes the profile look as Bareed 0.6.1 left it: no conversation index,
    /// and messages stored without their conversation.
    #[cfg(test)]
    pub fn forget_conversation_index(&self) -> Result<()> {
        for family in ["thread", "tabthread", "conv", "members", "msgid", "topic", "convstat", "refby", "alias"] {
            for row in self.rows(key(&[family])) {
                self.db.delete(row?.0)?;
            }
        }
        for row in self.rows(key(&["record"])) {
            let (k, v) = row?;
            let mut msg = self.unpack(&v)?;
            if let Some(fields) = msg.as_object_mut() {
                if fields.remove("conversation").is_some() {
                    self.db.put(&k, self.pack(&msg))?;
                }
            }
        }
        self.db.delete(key(&["settings", "conversation-index"]))?;
        Ok(())
    }
    /// Makes the profile look as Bareed 0.6.3 left it: no Focused Inbox tab
    /// index, counters, or migration markers.
    #[cfg(test)]
    pub fn forget_focused_index(&self) -> Result<()> {
        for family in ["tablist", "tabthread", "tabstat", "focused-reindex"] {
            for row in self.rows(key(&[family])) {
                self.db.delete(row?.0)?;
            }
        }
        for setting in [
            "focused-index",
            "focused-index-at",
            "focused-index-scanned",
            "focused-correspondents-done",
            "outlook-correspondents-done",
        ] {
            self.db.delete(key(&["settings", setting]))?;
        }
        Ok(())
    }
    /// Makes the profile look like a genuine pre-Focused-Inbox profile: strips
    /// `inferenceClassification` from stored Mail records, strips `tab` from
    /// `brief` summaries, removes `correspondent` keys, and forgets the tab index.
    #[cfg(test)]
    pub fn make_legacy_focused_profile(&self) -> Result<()> {
        self.forget_focused_index()?;
        for row in self.rows(key(&["correspondent"])) {
            self.db.delete(row?.0)?;
        }
        for row in self.rows(key(&["brief"])) {
            let (k, v) = row?;
            let mut brief = self.unpack(&v)?;
            if let Some(obj) = brief.as_object_mut() {
                if obj.remove("tab").is_some() {
                    self.db.put(&k, self.pack(&brief))?;
                }
            }
        }
        for row in self.rows(key(&["record"])) {
            let (k, v) = row?;
            let parts = split_key(&k);
            if parts.get(2).copied() != Some(b"Mail".as_slice()) {
                continue;
            }
            let mut msg = self.unpack(&v)?;
            if let Some(obj) = msg.as_object_mut() {
                if obj.remove("inferenceClassification").is_some() {
                    self.db.put(&k, self.pack(&msg))?;
                }
            }
        }
        Ok(())
    }
    /// Writes an unversioned pre-upgrade cursor and clears the Outlook sync
    /// schema marker, simulating a profile upgraded from Bareed 0.6.3.
    #[cfg(test)]
    pub fn set_legacy_cursor(&self, account: &str, folder: &str, value: &Value) -> Result<()> {
        self.db.put(
            key(&["cursor", account, folder]),
            self.pack(&json!({"folder":folder,"value":value})),
        )?;
        self.db.delete(key(&["settings", "outlook-sync-schema"]))?;
        Ok(())
    }
    /// Corrupts a stored Mail record's bytes directly (for migration fault-injection tests).
    #[cfg(test)]
    pub fn corrupt_mail_record(&self, account: &str, id: &str) -> Result<()> {
        self.db.put(Self::record_key(account, "Mail", id), b"corrupted-record")?;
        Ok(())
    }
    /// Raw encrypted bytes of a stored Mail record (for verifying migration doesn't rewrite it).
    #[cfg(test)]
    pub fn raw_mail_record(&self, account: &str, id: &str) -> Result<Option<Vec<u8>>> {
        Ok(self.db.get(Self::record_key(account, "Mail", id))?)
    }
    /// Restores raw encrypted bytes of a stored Mail record (for fault-injection recovery tests).
    #[cfg(test)]
    pub fn restore_raw_mail_record(&self, account: &str, id: &str, bytes: &[u8]) -> Result<()> {
        self.db.put(Self::record_key(account, "Mail", id), bytes)?;
        Ok(())
    }
    /// Returns IDs currently persisted in `focused-reindex` for retry.
    #[cfg(test)]
    pub fn focused_reindex_ids(&self) -> Result<Vec<(String, String)>> {
        let mut out = vec![];
        for row in self.rows(key(&["focused-reindex"])) {
            let (k, _) = row?;
            let parts = split_key(&k);
            if parts.len() == 3 {
                out.push((
                    String::from_utf8_lossy(parts[1]).into_owned(),
                    String::from_utf8_lossy(parts[2]).into_owned(),
                ));
            }
        }
        Ok(out)
    }
    /// Whether a focused-index migration checkpoint is currently stored.
    #[cfg(test)]
    pub fn has_focused_checkpoint(&self) -> Result<bool> {
        Ok(self.db.get(key(&["settings", "focused-index-at"]))?.is_some())
    }
    /// Corrupts a stored `brief` summary directly (for verifying paging skips
    /// skipped conversations without decrypting their member briefs).
    #[cfg(test)]
    pub fn corrupt_brief(&self, account: &str, id: &str) -> Result<()> {
        self.db.put(key(&["brief", account, id]), b"corrupted-brief")?;
        Ok(())
    }
    /// Writes legacy `conversation\0`-domain override & correspondent keys and
    /// clears `focused-tag-domains` so reopening exercises the domain migration.
    #[cfg(test)]
    pub fn write_legacy_focused_domain_keys(
        &self,
        account: &str,
        override_addr: &str,
        override_tab: &str,
        corr_addr: &str,
    ) -> Result<()> {
        let ov_addr = crate::rules::fold_address_raw(override_addr.trim());
        let c_addr = corr_addr.trim().to_lowercase();
        let ov_rec = json!({"address": ov_addr, "name": "Legacy", "classifyAs": override_tab});
        self.db.put(key(&["override", account, &self.tag(&ov_addr)]), self.pack(&ov_rec))?;
        self.db.put(key(&["correspondent", account, &self.tag(&c_addr)]), b"1")?;
        self.db.delete(key(&["settings", "focused-tag-domains"]))?;
        Ok(())
    }
    /// Checks whether a key exists under `family`/`account` for the given HMAC domain and value.
    #[cfg(test)]
    pub fn has_domain_key(&self, family: &str, account: &str, domain: &[u8], value: &str) -> Result<bool> {
        let tag = self.keyed_tag(domain, &value.trim().to_lowercase());
        Ok(self.db.get(key(&[family, account, &tag]))?.is_some())
    }
    /// Counts remaining Focused Inbox index/state keys for `account` (for account-removal race tests).
    #[cfg(test)]
    pub fn focused_keys_for_account(&self, account: &str) -> usize {
        ["tablist", "tabthread", "tabstat", "focused-reindex", "correspondent", "override"]
            .into_iter()
            .map(|fam| self.rows(key(&[fam, account])).count())
            .sum()
    }
    /// Counts all remaining per-account keys across every family (for account-removal race tests).
    #[cfg(test)]
    pub fn all_keys_for_account(&self, account: &str) -> usize {
        ACCOUNT_FAMILIES
            .iter()
            .map(|fam| self.rows(key(&[fam, account])).count())
            .sum()
    }
    /// The versions rule `id` keeps, the oldest first. They are stored
    /// beside the rule, not in it: the rules are read whole each time they
    /// run, and their versions are only read to be shown or added to.
    pub fn rule_versions(&self, account: &str, id: &str) -> Result<Vec<Value>> {
        Ok(self
            .record_if_present(account, "RuleVersions", id)?
            .and_then(|kept| kept["versions"].as_array().cloned())
            .unwrap_or_default())
    }
    /// Stores the versions rule `id` keeps; none removes what was stored.
    pub fn set_rule_versions(&self, account: &str, id: &str, versions: &[Value]) -> Result<()> {
        if versions.is_empty() {
            if self.record_if_present(account, "RuleVersions", id)?.is_some() {
                self.remove(account, "RuleVersions", id)?;
            }
            return Ok(());
        }
        self.save_item(account, "RuleVersions", json!({"id": id, "versions": versions}))?;
        Ok(())
    }
    /// Changes Bareed rule `id` and the versions kept beside it in one step:
    /// `change` is handed the rule as it is stored at that moment, with its
    /// versions as `history`, and answers whether what it made of it is to
    /// be stored. Nothing saved in between is lost: the rule is held from
    /// the read to the write. Answers the rule as stored, or None when there
    /// is no such rule or `change` left it alone.
    pub fn change_rule(
        &self,
        account: &str,
        id: &str,
        mut change: impl FnMut(&mut Value) -> Result<bool>,
    ) -> Result<Option<Value>> {
        #[cfg(test)]
        {
            let meanwhile = BEFORE_RULE_CHANGE.with(|c| c.borrow_mut().take());
            if let Some(meanwhile) = meanwhile {
                meanwhile(self);
            }
        }
        self.retrying(|| {
            let tx = self.tx();
            let k = Self::record_key(account, "Rules", id);
            let vk = Self::record_key(account, "RuleVersions", id);
            let Some(raw) = tx.get_for_update(&k, true)? else {
                return Ok(None);
            };
            let mut rule = self.unpack(&raw)?;
            let kept = match tx.get_for_update(&vk, true)? {
                Some(raw) => self.unpack(&raw)?["versions"].take(),
                None => Value::Null,
            };
            rule["id"] = json!(id);
            if let Some(o) = rule.as_object_mut() {
                o.remove("history");
                if kept.as_array().is_some_and(|kept| !kept.is_empty()) {
                    o.insert("history".into(), kept);
                }
            }
            if !change(&mut rule)? {
                return Ok(None);
            }
            rule["id"] = json!(id);
            let stored = rule.clone();
            let versions = rule
                .as_object_mut()
                .and_then(|o| o.remove("history"))
                .filter(|kept| kept.as_array().is_some_and(|kept| !kept.is_empty()));
            tx.put(k, self.pack(&rule))?;
            match versions {
                Some(kept) => tx.put(vk, self.pack(&json!({"id": id, "versions": kept})))?,
                None => tx.delete(vk)?,
            }
            self.commit(tx)?;
            self.changed("Rules");
            Ok(Some(stored))
        })
    }
    /// Keeps Bareed rule `id` and removes rule `other`, with its versions,
    /// in one step. Both rules are held, in the order of their keys, from
    /// the read to the write: `choose` is handed `id` as it is stored and
    /// `other` if it is still there, with all the account's rules, changes the one to keep, and answers
    /// whether the other is to go. Neither changes when it says no or
    /// fails, so the two can never both end up gone.
    pub fn keep_one_rule(
        &self,
        account: &str,
        id: &str,
        other: &str,
        mut choose: impl FnMut(&mut Value, Option<&Value>, &[Value]) -> Result<bool>,
    ) -> Result<bool> {
        self.retrying(|| {
            let tx = self.tx();
            let k = Self::record_key(account, "Rules", id);
            let ok = Self::record_key(account, "Rules", other);
            // Hold every rule of the account, in key order, not just the
            // two: what `choose` reads of the others (say, that another
            // copy still has a part) must still be true when this commits,
            // or two keeps at once could each delete the other's last copy.
            let mut keys = BTreeSet::new();
            for row in self.rows(key(&["record", account, "Rules"])) {
                keys.insert(row?.0.into_vec());
            }
            keys.insert(k.clone());
            keys.insert(ok.clone());
            let mut held = Vec::with_capacity(keys.len());
            for key in keys {
                let value = tx.get_for_update(&key, true)?;
                held.push((key, value));
            }
            let raw = held.iter().find(|(key, _)| *key == k).and_then(|(_, v)| v.clone());
            let other_raw = held.iter().find(|(key, _)| *key == ok).and_then(|(_, v)| v.clone());
            let Some(raw) = raw else {
                return Err(crate::i18n::tr("This item is no longer available.").into());
            };
            let mut rule = self.unpack(&raw)?;
            rule["id"] = json!(id);
            let mut twin = None;
            if let Some(raw) = other_raw {
                let mut stored = self.unpack(&raw)?;
                stored["id"] = json!(other);
                twin = Some(stored);
            }
            // The account's rules as they are with all of them held, so
            // what is decided of the one that goes holds when it goes.
            let all = held
                .iter()
                .filter_map(|(_, v)| v.as_ref())
                .map(|v| self.unpack(v))
                .collect::<Result<Vec<_>>>()?;
            if !choose(&mut rule, twin.as_ref(), &all)? {
                return Ok(false);
            }
            rule["id"] = json!(id);
            if let Some(o) = rule.as_object_mut() {
                o.remove("history");
            }
            tx.put(k, self.pack(&rule))?;
            tx.delete(ok)?;
            tx.delete(Self::record_key(account, "RuleVersions", other))?;
            self.commit(tx)?;
            self.changed("Rules");
            Ok(true)
        })
    }
    pub fn sweep_tab(&self, account: &str) -> Result<Option<String>> {
        let Some(raw) = self.db.get(key(&["sweep-tab", account]))? else {
            return Ok(None);
        };
        let v = self.unpack(&raw)?;
        Ok(v.as_str().map(str::to_owned))
    }
    pub fn set_sweep_tab(&self, account: &str, tab: &str) -> Result<()> {
        if !matches!(tab, "local" | "server") {
            return Ok(());
        }
        self.put_account_setting("sweep-tab", account, &json!(tab))
    }
    pub fn rules(&self, account: &str) -> Result<Vec<Value>> {
        let mut list: Vec<Value> = self
            .rows(key(&["record", account, "Rules"]))
            .map(|r| self.unpack(&r?.1))
            .collect::<Result<Vec<_>>>()?;
        list.sort_by(|a, b| {
            let oa = a["order"].as_u64().unwrap_or(u64::MAX);
            let ob = b["order"].as_u64().unwrap_or(u64::MAX);
            oa.cmp(&ob).then_with(|| val(a, "/id").cmp(&val(b, "/id")))
        });
        Ok(list)
    }
    /// Moves a local rule up (`delta < 0`) or down (`delta > 0`) in run order.
    pub fn reorder_rule(&self, account: &str, id: &str, delta: isize) -> Result<bool> {
        if delta == 0 {
            return Ok(false);
        }
        let changed = self.retrying(|| {
            let tx = self.tx();
            let prefix = key(&["record", account, "Rules"]);
            let keys = self.tx_keys(&tx, prefix)?;
            let mut rules: Vec<(Vec<u8>, Value)> = Vec::with_capacity(keys.len());
            for k in keys {
                if let Some(raw) = tx.get_for_update(&k, true)? {
                    rules.push((k.to_vec(), self.unpack(&raw)?));
                }
            }
            rules.sort_by(|a, b| {
                let oa = a.1["order"].as_u64().unwrap_or(u64::MAX);
                let ob = b.1["order"].as_u64().unwrap_or(u64::MAX);
                oa.cmp(&ob).then_with(|| val(&a.1, "/id").cmp(&val(&b.1, "/id")))
            });
            let Some(pos) = rules.iter().position(|(_, r)| val(r, "/id") == id) else {
                return Ok(false);
            };
            let target = pos as isize + delta;
            if target < 0 || target as usize >= rules.len() {
                return Ok(false);
            }
            let target = target as usize;
            let item = rules.remove(pos);
            rules.insert(target, item);
            for (idx, (k, mut rule)) in rules.into_iter().enumerate() {
                rule["order"] = json!((idx + 1) as u64);
                tx.put(&k, self.pack(&rule))?;
            }
            self.commit(tx)?;
            Ok(true)
        })?;
        if changed {
            self.changed("Rules");
        }
        Ok(changed)
    }
    /// Migrates all legacy saved `sweep` rules for `account` into the unified
    /// editable local rule format without losing any rule or setting.
    pub fn migrate_sweep_rules(&self, account: &str) -> Result<usize> {
        let migrated = self.retrying(|| {
            let tx = self.tx();
            let prefix = key(&["record", account, "Rules"]);
            let keys = self.tx_keys(&tx, prefix)?;
            let mut count = 0usize;
            for k in keys {
                let Some(raw) = tx.get_for_update(&k, true)? else {
                    continue;
                };
                let rule = self.unpack(&raw)?;
                if !crate::rules::is_legacy_sweep_rule(&rule) {
                    continue;
                }
                let updated = crate::rules::migrate_sweep_rule(&rule);
                tx.put(&k, self.pack(&updated))?;
                count += 1;
            }
            if count > 0 {
                self.commit(tx)?;
            }
            Ok(count)
        })?;
        if migrated > 0 {
            self.changed("Rules");
        }
        Ok(migrated)
    }
    fn migrate_all_sweep_rules(&self) -> Result<()> {
        let mut accounts = Vec::new();
        for row in self.rows(key(&["account"])) {
            let v = self.unpack(&row?.1)?;
            let id = val(&v, "/id");
            if !id.is_empty() {
                accounts.push(id);
            }
        }
        for account in accounts {
            let _ = self.migrate_sweep_rules(&account)?;
        }
        Ok(())
    }
    pub fn templates(&self, account: &str) -> Result<Vec<Value>> {
        self.templates_in(&self.db.snapshot(), account)
    }
    fn templates_in(
        &self,
        snapshot: &rocksdb::SnapshotWithThreadMode<'_, TransactionDB>,
        account: &str,
    ) -> Result<Vec<Value>> {
        let prefix = key(&["record", account, "Templates"]);
        let mut bounds = ReadOptions::default();
        bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        snapshot
            .iterator_opt(IteratorMode::Start, bounds)
            .map(|row| self.unpack(&row?.1))
            .collect()
    }
    /// All normalized email addresses belonging to `account` (primary address,
    /// `@`-containing username, user-configured aliases, and provider-synced aliases).
    pub fn own_addresses(&self, account: &str) -> Result<Vec<String>> {
        let cfg = self.config(account)?;
        Ok(crate::pictures::own_addresses_from_config(&cfg))
    }
    pub fn rule_has_replied(&self, account: &str, rule_id: &str, conv_key: &str) -> Result<bool> {
        let tag = self.keyed_tag(b"rule-replied", conv_key);
        Ok(self
            .db
            .get(key(&["rule-replied", account, rule_id, &tag]))?
            .is_some())
    }
    /// True if `rule_id` already sent an automatic template reply to `sender`
    /// within the per-sender cooldown window (~4 days).
    pub fn rule_has_replied_sender(
        &self,
        account: &str,
        rule_id: &str,
        sender: &str,
        now: i64,
    ) -> Result<bool> {
        let Some(norm) = crate::junk::normalize_address(sender) else {
            return Ok(false);
        };
        let tag = format!("sender:{}", self.keyed_tag(b"rule-replied-sender", &norm));
        let Some(raw) = self.db.get(key(&["rule-replied", account, rule_id, &tag]))? else {
            return Ok(false);
        };
        if raw.len() == 8 {
            let last = i64::from_be_bytes(raw[..8].try_into().unwrap());
            return Ok(now.saturating_sub(last) < crate::rules::REPLY_SENDER_COOLDOWN_SECS);
        }
        Ok(true)
    }
    /// Atomically claims once-per-conversation and per-sender (~4-day cooldown)
    /// reply rights for `(rule_id, conv_key, sender)`.
    /// Returns `Ok(true)` the first time, `Ok(false)` if either limit blocks.
    pub fn try_claim_rule_reply(
        &self,
        account: &str,
        rule_id: &str,
        conv_key: &str,
        sender: &str,
        now: i64,
    ) -> Result<bool> {
        let conv_tag = self.keyed_tag(b"rule-replied", conv_key);
        let conv_k = key(&["rule-replied", account, rule_id, &conv_tag]);
        let sender_k = crate::junk::normalize_address(sender).map(|norm| {
            let tag = format!("sender:{}", self.keyed_tag(b"rule-replied-sender", &norm));
            key(&["rule-replied", account, rule_id, &tag])
        });
        self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(&conv_k, true)?.is_some() {
                return Ok(false);
            }
            if let Some(ref sk) = sender_k {
                if let Some(raw) = tx.get_for_update(sk, true)? {
                    if raw.len() == 8 {
                        let last = i64::from_be_bytes(raw[..8].try_into().unwrap());
                        if now.saturating_sub(last) < crate::rules::REPLY_SENDER_COOLDOWN_SECS {
                            return Ok(false);
                        }
                    } else {
                        return Ok(false);
                    }
                }
            }
            tx.put(&conv_k, now.to_be_bytes())?;
            if let Some(ref sk) = sender_k {
                tx.put(sk, now.to_be_bytes())?;
            }
            self.commit(tx)?;
            Ok(true)
        })
    }
    /// True if `rule_id` already automatically sent for `msg_key` (survives IMAP
    /// UIDVALIDITY resets, cache rebuilds, and re-added messages).
    pub fn rule_has_sent(&self, account: &str, rule_id: &str, msg_key: &str) -> Result<bool> {
        let tag = self.keyed_tag(b"rule-sent", msg_key);
        Ok(self
            .db
            .get(key(&["rule-sent", account, rule_id, &tag]))?
            .is_some())
    }
    /// Atomically claims automatic send rights for `(rule_id, msg_key)` so a
    /// message is never re-sent after UIDVALIDITY resets or cache rebuilds.
    pub fn try_claim_rule_send(
        &self,
        account: &str,
        rule_id: &str,
        msg_key: &str,
        now: i64,
    ) -> Result<bool> {
        let tag = self.keyed_tag(b"rule-sent", msg_key);
        let k = key(&["rule-sent", account, rule_id, &tag]);
        self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(&k, true)?.is_some() {
                return Ok(false);
            }
            tx.put(&k, now.to_be_bytes())?;
            self.commit(tx)?;
            Ok(true)
        })
    }
    /// Unconditionally records (or refreshes) the send claim for
    /// `(rule_id, msg_key)`, used when the user explicitly opts into re-sending.
    pub fn record_rule_send(
        &self,
        account: &str,
        rule_id: &str,
        msg_key: &str,
        now: i64,
    ) -> Result<()> {
        let tag = self.keyed_tag(b"rule-sent", msg_key);
        let k = key(&["rule-sent", account, rule_id, &tag]);
        self.db.put(k, now.to_be_bytes())?;
        Ok(())
    }
    /// Deletes all persisted per-rule deduplication and rate-limit keys for
    /// `rule_id` when the rule is removed.
    pub fn clear_rule_send_state(&self, account: &str, rule_id: &str) -> Result<usize> {
        let mut gone = 0;
        for prefix in [
            key(&["rule-sent", account, rule_id]),
            key(&["rule-replied", account, rule_id]),
        ] {
            for row in self.rows(prefix) {
                let (k, _) = row?;
                self.db.delete(k)?;
                gone += 1;
            }
        }
        let rate_key = key(&["rule-rate", account, "rule", rule_id]);
        if self.db.get(&rate_key)?.is_some() {
            self.db.delete(&rate_key)?;
            gone += 1;
        }
        Ok(gone)
    }
    /// Prunes `rule-sent` and `rule-replied` per-message keys older than
    /// `cutoff` (Unix seconds) so the store stays bounded.
    pub fn prune_rule_send_state(&self, account: &str, cutoff: i64) -> Result<usize> {
        let mut gone = 0;
        for prefix in [
            key(&["rule-sent", account]),
            key(&["rule-replied", account]),
        ] {
            for row in self.rows(prefix) {
                let (k, v) = row?;
                let at = <[u8; 8]>::try_from(v.as_ref())
                    .map(i64::from_be_bytes)
                    .unwrap_or(i64::MIN);
                if at < cutoff {
                    self.db.delete(k)?;
                    gone += 1;
                }
            }
        }
        Ok(gone)
    }
    /// Checks and records one automatic rule send against the per-rule and
    /// global hourly limits. When a limit is reached, marks the rule `paused`
    /// with a visible reason and returns the limit variant without recording.
    pub fn check_and_record_rule_send(
        &self,
        account: &str,
        rule_id: &str,
        now: i64,
    ) -> Result<crate::rules::RateDecision> {
        let rule_key = key(&["rule-rate", account, "rule", rule_id]);
        let global_key = key(&["rule-rate", account, "global"]);
        let cutoff = now.saturating_sub(crate::rules::RATE_WINDOW_SECS);
        let decision = self.retrying(|| {
            let tx = self.tx();
            let mut rule_stamps: Vec<i64> = match tx.get_for_update(&rule_key, true)? {
                Some(raw) => serde_json::from_value(self.unpack(&raw)?).unwrap_or_default(),
                None => vec![],
            };
            let mut global_stamps: Vec<i64> = match tx.get_for_update(&global_key, true)? {
                Some(raw) => serde_json::from_value(self.unpack(&raw)?).unwrap_or_default(),
                None => vec![],
            };
            rule_stamps.retain(|&t| t > cutoff && t <= now + 60);
            global_stamps.retain(|&t| t > cutoff && t <= now + 60);
            let decision = crate::rules::check_rate_limit(&rule_stamps, &global_stamps, now);
            match decision {
                crate::rules::RateDecision::Allow => {
                    rule_stamps.push(now);
                    global_stamps.push(now);
                    tx.put(&rule_key, self.pack(&json!(rule_stamps)))?;
                    tx.put(&global_key, self.pack(&json!(global_stamps)))?;
                    self.commit(tx)?;
                    Ok(decision)
                }
                crate::rules::RateDecision::RuleLimitReached
                | crate::rules::RateDecision::GlobalLimitReached => {
                    let reason = if decision == crate::rules::RateDecision::GlobalLimitReached {
                        "global-limit"
                    } else {
                        "rule-limit"
                    };
                    let rk = Self::record_key(account, "Rules", rule_id);
                    if let Some(raw) = tx.get_for_update(&rk, true)? {
                        let mut rule = self.unpack(&raw)?;
                        rule["paused"] = json!(true);
                        rule["pausedAt"] = json!(now);
                        rule["pausedReason"] = json!(reason);
                        tx.put(&rk, self.pack(&rule))?;
                    }
                    self.commit(tx)?;
                    Ok(decision)
                }
            }
        })?;
        if decision != crate::rules::RateDecision::Allow {
            self.changed("Rules");
        }
        Ok(decision)
    }
    /// Clears a rate-limit pause on `rule_id`, re-enables it, and advances
    /// `activeSince` to `now` so resuming never floods older mail.
    pub fn resume_rule(&self, account: &str, rule_id: &str, now: i64) -> Result<()> {
        let rk = Self::record_key(account, "Rules", rule_id);
        self.retrying(|| {
            let tx = self.tx();
            let raw = tx
                .get_for_update(&rk, true)?
                .ok_or(crate::i18n::tr("Item no longer exists"))?;
            let mut rule = self.unpack(&raw)?;
            rule["enabled"] = json!(true);
            rule["activeSince"] = json!(now);
            if let Some(obj) = rule.as_object_mut() {
                obj.remove("paused");
                obj.remove("pausedAt");
                obj.remove("pausedReason");
            }
            tx.put(&rk, self.pack(&rule))?;
            self.commit(tx)
        })?;
        self.changed("Rules");
        Ok(())
    }
    /// Lists every cached message ID currently in `folder`.
    pub fn folder_message_ids(&self, account: &str, folder: &str) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        for row in self.rows(key(&["list", account, folder])) {
            let ptr = row?.1;
            let Some(brief) = self.db.get(ptr)? else {
                continue;
            };
            let id = val(&self.unpack(&brief)?, "/id");
            if !id.is_empty() {
                ids.push(id);
            }
        }
        Ok(ids)
    }
    /// Dry-run count of automatic outbound messages (`forward`, `redirect`,
    /// `reply`) that running rules on `folder` would send (excluding already
    /// claimed messages).
    pub fn count_rule_sends(&self, account: &str, folder: &str) -> Result<usize> {
        Ok(self.count_rule_sends_detail(account, folder)?.new_sends)
    }
    /// Detailed dry-run count of outbound rule sends in `folder`, splitting
    /// messages not yet claimed (`new_sends`) from those already sent by the
    /// same rule (`already_sent`).
    pub fn count_rule_sends_detail(
        &self,
        account: &str,
        folder: &str,
    ) -> Result<RuleSendPreview> {
        let rules = self.rules(account)?;
        if !rules.iter().any(|r| {
            r["enabled"] == true
                && r["paused"] != true
                && !r["sweep"].is_object()
                && crate::rules::rule_has_send_action(r)
        }) {
            return Ok(RuleSendPreview::default());
        }
        let config = self.config(account)?;
        let ids = self.folder_message_ids(account, folder)?;
        self.count_sends(account, &config, &ids, |msg| {
            if msg["folder"] != folder {
                return vec![];
            }
            crate::rules::matched_rules_in(&config, &rules, msg).into_iter().map(|m| (m.rule.clone(), m.actions)).collect()
        })
    }
    /// How many messages `rule` alone would send for `ids`.
    pub fn count_one_rule_sends(&self, account: &str, rule: &Value, ids: &[String]) -> Result<RuleSendPreview> {
        let sends = crate::rules::sends_of(rule);
        if sends.is_empty() {
            return Ok(RuleSendPreview::default());
        }
        self.count_sends(account, &self.config(account)?, ids, |_| vec![(rule.clone(), sends.clone())])
    }
    fn count_sends(
        &self,
        account: &str,
        config: &Value,
        ids: &[String],
        matched: impl Fn(&Value) -> Vec<(Value, Vec<Value>)>,
    ) -> Result<RuleSendPreview> {
        let mut preview = RuleSendPreview::default();
        let senders = self.junk_senders(account)?;
        let own = self.own_addresses(account)?;
        let templates = self.templates(account)?;
        let now = chrono::Utc::now().timestamp();
        let mut replied_preview: std::collections::HashSet<(String, String)> = Default::default();
        let mut sender_preview: std::collections::HashSet<(String, String)> = Default::default();
        let mut sent_preview: std::collections::HashSet<(String, String)> = Default::default();
        for id in ids {
            let Some(msg) = self.record_if_present(account, "Mail", id)? else {
                continue;
            };
            if msg["pendingPurge"].is_string() {
                continue;
            }
            let msg_dedupe = crate::rules::message_dedupe_key(&msg);
            for (rule, actions) in matched(&msg) {
                let rule_id = val(&rule, "/id");
                let already = self.rule_has_sent(account, &rule_id, &msg_dedupe)?
                    || sent_preview.contains(&(rule_id.clone(), msg_dedupe.clone()));
                let mut rule_counted_new = false;
                for action in actions
                    .iter()
                    .filter(|a| crate::rules::is_send_action(a))
                {
                    match crate::rules::check_send_safety(
                        action,
                        &rule,
                        &msg,
                        config,
                        &senders,
                        &own,
                        true,
                    ) {
                        Ok(()) | Err(crate::rules::SkipReason::MissingLoopHeaders) => {}
                        Err(_) => continue,
                    }
                    if action["type"] == "reply" {
                        let tmpl_id = val(action, "/value");
                        if !templates.iter().any(|t| val(t, "/id") == tmpl_id) {
                            continue;
                        }
                        let conv = crate::rules::conversation_key(&msg);
                        let sender = crate::rules::reply_recipient(&msg).unwrap_or_default();
                        if self.rule_has_replied(account, &rule_id, &conv)?
                            || self.rule_has_replied_sender(account, &rule_id, &sender, now)?
                            || !replied_preview.insert((rule_id.clone(), conv))
                            || (!sender.is_empty() && !sender_preview.insert((rule_id.clone(), sender)))
                        {
                            continue;
                        }
                    }
                    if already {
                        preview.already_sent += 1;
                    } else {
                        preview.new_sends += 1;
                        rule_counted_new = true;
                    }
                }
                if rule_counted_new {
                    sent_preview.insert((rule_id, msg_dedupe.clone()));
                }
            }
        }
        Ok(preview)
    }
    /// Runs every rule, in order, on the mail in `folder`; returns how many
    /// messages one matched.
    pub fn run_rules(&self, account: &str, folder: &str) -> Result<usize> {
        let rules = self.rules(account)?;
        let config = self.config(account)?;
        let now = Utc::now().timestamp_micros();
        // Rules never move a safe sender's mail to Junk either.
        let safe = (self.junk_senders(account)?, self.junk_folder(account)?.unwrap_or_default());
        let prepared = crate::rules::Prepared::new(&config, &rules);
        let past_kept = self.past_kept(account, &prepared, &rules, folder, now)?;
        let mut matched = 0;
        for id in self.folder_message_ids(account, folder)? {
            if self.retrying(|| self.run_rules_on(account, folder, (&prepared, &past_kept), now, &safe, &id))? {
                matched += 1;
            }
        }
        Ok(matched)
    }
    /// Runs the rules on one message still in `folder`; returns whether any
    /// matched.
    fn run_rules_on(
        &self,
        account: &str,
        folder: &str,
        (prepared, past_kept): (&crate::rules::Prepared, &crate::rules::PastKept),
        now: i64,
        (senders, junk): &(crate::junk::Senders, String),
        id: &str,
    ) -> Result<bool> {
        let tx = self.tx();
        let Some(data) = tx.get_for_update(Self::record_key(account, "Mail", id), true)? else {
            return Ok(false);
        };
        let old = self.unpack(&data)?;
        if old["folder"] != folder || old["pendingPurge"].is_string() {
            return Ok(false);
        }
        let mut msg = old.clone();
        let (matched, _) = prepared.rules_for(&old, now, past_kept);
        let mut actions: Vec<Value> = crate::rules::changes_of(&matched);
        if actions.is_empty() {
            return Ok(false);
        }
        let contact = senders.policy.contacts
            && self.is_contact(account, crate::junk::RawSender::from_message(&msg).as_raw())?;
        crate::junk::spare_known(&mut actions, &msg, senders, junk, contact);
        let mut ctx = WriteBatchCtx::default();
        for a in actions {
            self.apply_with(&tx, account, id, &mut msg, &a, &mut ctx)?;
        }
        crate::rules::mark_all_ran(&matched, &mut msg);
        if old != msg {
            self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
            self.flush_batch_ctx(&tx, &mut ctx)?;
            self.commit(tx)?;
        }
        Ok(true)
    }
    #[cfg(test)]
    pub fn pending(&self, account: &str) -> Result<Vec<(Vec<u8>, Value)>> {
        self.pending_after(account, None)
    }
    // A due tick retries timed moves without enabling periodic sync for
    // unrelated edits in mailboxes set to manual refresh.
    pub fn has_pending_moves(&self, account: &str) -> Result<bool> {
        for row in self.rows(key(&["pending", account])) {
            let job = self.unpack(&row?.1)?;
            if job["action"]["source"].is_string()
                || job["action"]["archiveAll"] == true
                || (job["action"]["type"] == "move" && job["action"]["value"] == "@snoozed")
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub fn pending_after(
        &self,
        account: &str,
        after: Option<&[u8]>,
    ) -> Result<Vec<(Vec<u8>, Value)>> {
        let prefix = key(&["pending", account]);
        let mut opts = ReadOptions::default();
        opts.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let from = after.unwrap_or(&prefix);
        self.db
            .iterator_opt(IteratorMode::From(from, Direction::Forward), opts)
            .filter(|row| {
                row.as_ref()
                    .map_or(true, |(k, _)| Some(k.as_ref()) != after)
            })
            .take(100)
            .map(|row| {
                let (k, v) = row?;
                Ok((k.to_vec(), self.unpack(&v)?))
            })
            .collect()
    }
    pub fn remote_id(&self, account: &str, remote: &str) -> Result<Option<String>> {
        Ok(self
            .db
            .get(key(&["remote", account, remote]))?
            .map(String::from_utf8)
            .transpose()?)
    }
    #[cfg(test)]
    pub fn bind_remote(&self, account: &str, remote: &str, id: &str) -> Result<()> {
        let tx = self.tx();
        tx.put(key(&["remote", account, remote]), id.as_bytes())?;
        self.commit(tx)
    }
    // The marker "3" is this recovery's own revision. It happens to equal
    // `pictures::POLICY_EVIDENCE_VERSION` today; the two are unrelated and
    // change independently.
    pub fn needs_picture_sync(&self, account: &str) -> Result<bool> {
        Ok(self.db.get(key(&["picture-sync", account]))?.as_deref() != Some(b"3"))
    }
    pub fn pictures_synced(&self, account: &str) -> Result<()> {
        for row in self.rows(key(&["picture-sync", account])) {
            self.db.delete(row?.0)?;
        }
        self.db.put(key(&["picture-sync", account]), b"3")?;
        Ok(())
    }
    pub fn picture_sync_retries(&self, account: &str) -> Result<u8> {
        Ok(self
            .db
            .get(key(&["picture-sync", account, "retries"]))?
            .and_then(|b| b.first().copied())
            .unwrap_or(0))
    }
    pub fn set_picture_sync_retries(&self, account: &str, count: u8) -> Result<()> {
        let k = key(&["picture-sync", account, "retries"]);
        if count == 0 {
            self.db.delete(k)?;
        } else {
            self.db.put(k, [count])?;
        }
        Ok(())
    }
    pub fn pending_policy_headers(&self, account: &str) -> Result<std::collections::HashSet<String>> {
        let mut out = std::collections::HashSet::new();
        for row in self.rows(key(&["picture-sync", account, "missing"])) {
            if let Ok(remote) = String::from_utf8(row?.1.to_vec()) {
                if !remote.is_empty() {
                    out.insert(remote);
                }
            }
        }
        Ok(out)
    }
    pub fn add_pending_policy_header(&self, account: &str, remote: &str) -> Result<()> {
        self.db.put(
            key(&["picture-sync", account, "missing", remote]),
            remote.as_bytes(),
        )?;
        Ok(())
    }
    pub fn clear_pending_policy_header(&self, account: &str, remote: &str) -> Result<()> {
        self.db
            .delete(key(&["picture-sync", account, "missing", remote]))?;
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn put_raw(&self, parts: &[&str], value: &[u8]) -> Result<()> {
        self.db.put(key(parts), value)?;
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn pack_for_test(&self, value: &Value) -> Vec<u8> {
        self.pack(value)
    }
    /// Reads saved cursors alongside each folder's `sync-scan` invalidation
    /// generation so a concurrent `discard_unplaced` invalidation cannot be
    /// overwritten by an in-flight sync's checkpoint or CONDSTORE `unchanged` write.
    pub fn cursors_with_scan_gens(
        &self,
        account: &str,
    ) -> Result<(Value, std::collections::HashMap<String, u64>)> {
        let is_outlook = self.provider_of(account).as_deref() == Some("outlook");
        let mut cursors = json!({});
        for row in self.rows(key(&["cursor", account])) {
            let item = self.unpack(&row?.1)?;
            if is_outlook
                && item["schema"].as_u64() != Some(crate::provider::graph::SYNC_SCHEMA_VERSION as u64)
            {
                continue;
            }
            // Old Bridge cursors held a digest for every UID. Rebuild once
            // into the paged index instead of forwarding them over the pipe.
            if !item["value"]["keys"].is_object() {
                cursors[val(&item, "/folder")] = item["value"].clone();
            }
        }
        let mut scan_gens = std::collections::HashMap::new();
        for row in self.rows(key(&["sync-scan", account])) {
            let item = self.unpack(&row?.1)?;
            let folder = val(&item, "/folder");
            if let Some(gen) = item["gen"].as_u64() {
                scan_gens.insert(folder.clone(), gen);
            }
            if !item["value"].is_null() {
                cursors[&folder]["scan"] = item["value"].clone();
            }
        }
        Ok((cursors, scan_gens))
    }
    #[cfg(test)]
    pub fn cursors(&self, account: &str) -> Result<Value> {
        Ok(self.cursors_with_scan_gens(account)?.0)
    }
    // Keep IMAP traversal separate from the keyword/ACL cursor, which
    // foreground actions can replace independently of a running sync.
    // Conditional on `expected_gen` so a concurrent discard_unplaced
    // invalidation cannot be overwritten by an in-flight checkpoint or
    // CONDSTORE `unchanged` write.
    pub fn set_scan_if_gen(
        &self,
        account: &str,
        folder: &str,
        value: &Value,
        expected_gen: u64,
    ) -> Result<bool> {
        self.retrying(|| {
            let tx = self.tx();
            let k = key(&["sync-scan", account, folder]);
            let current_gen = tx
                .get_for_update(&k, true)?
                .map(|b| self.unpack(&b))
                .transpose()?
                .and_then(|item| item["gen"].as_u64())
                .unwrap_or(0);
            if current_gen != expected_gen {
                return Ok(false);
            }
            if value.is_null() && current_gen == 0 {
                tx.delete(&k)?;
            } else {
                tx.put(
                    &k,
                    self.pack(&json!({"folder": folder, "value": value, "gen": current_gen})),
                )?;
            }
            tx.commit()?;
            Ok(true)
        })
    }
    /// Clears a folder's saved IMAP scan checkpoint / CONDSTORE `unchanged`
    /// state and bumps its generation so any concurrent in-flight sync cannot
    /// write back a stale checkpoint or `unchanged` marker over it.
    fn invalidate_scan(&self, tx: &Tx, account: &str, folder: &str) -> Result<()> {
        let k = key(&["sync-scan", account, folder]);
        let current_gen = tx
            .get_for_update(&k, true)?
            .map(|b| self.unpack(&b))
            .transpose()?
            .and_then(|item| item["gen"].as_u64())
            .unwrap_or(0);
        let next_gen = current_gen.saturating_add(1);
        tx.put(
            &k,
            self.pack(&json!({"folder": folder, "value": Value::Null, "gen": next_gen})),
        )?;
        Ok(())
    }
    pub fn set_cursor(&self, account: &str, folder: &str, value: &Value) -> Result<()> {
        // An action's read-only SELECT has no previous cursor. Preserve a
        // stronger STORE refusal even through intervening ACL downgrades.
        if value["keywords"] == false && value["storeRefused"] != true {
            return self.retrying(|| {
                let tx = self.tx();
                let k = key(&["cursor", account, folder]);
                if let Some(bytes) = tx.get_for_update(&k, true)? {
                    let previous = self.unpack(&bytes)?;
                    if previous["value"]["validity"] == value["validity"] && previous["value"]["storeRefused"] == true {
                        return Ok(());
                    }
                }
                tx.put(k, self.pack(&json!({"folder":folder,"value":value})))?;
                tx.commit()?;
                Ok(())
            });
        }
        self.db.put(
            key(&["cursor", account, folder]),
            self.pack(&json!({
                "folder": folder,
                "value": value,
                "schema": crate::provider::graph::SYNC_SCHEMA_VERSION,
            })),
        )?;
        Ok(())
    }
    /// Forgets a message the provider deleted. A lock conflict is retried.
    pub fn remove_remote(&self, account: &str, folder: &str, remote: &str) -> Result<()> {
        self.retrying(|| self.remove_remote_once(account, folder, remote))
    }
    fn remove_remote_once(&self, account: &str, folder: &str, remote: &str) -> Result<()> {
        let rk = key(&["remote", account, remote]);
        let tx = self.tx();
        // Resolve optimistically, then lock `record(Mail, id)` BEFORE `remote/<account>/<remote>`,
        // matching merge_remote_once, ack_with_folder_outcome, settle and prune_one.
        let Some(ptr) = tx.get(&rk)? else {
            return Ok(());
        };
        let id = String::from_utf8(ptr)?;
        let mk = Self::record_key(account, "Mail", &id);
        let prelocked = tx.get_for_update(&mk, true)?;
        let msg = prelocked.map(|b| self.unpack(&b)).transpose()?;
        // Lock `recheck` BEFORE `remote` to preserve the global lock order:
        // record(Mail) -> pending/recheck -> remote.
        if msg.as_ref().is_some_and(|m| m["remote"] == remote) {
            tx.get_for_update(key(&["recheck", account, &id]), true)?;
        }
        #[cfg(test)]
        {
            let hook = self.remote_hook.lock().unwrap_or_else(|e| e.into_inner()).take();
            if let Some(hook) = hook {
                hook();
            }
        }
        let Some(cur) = tx.get_for_update(&rk, true)? else {
            return Ok(());
        };
        if cur != id.as_bytes() {
            return Err(Box::new(RemoteChanged));
        }
        let Some(msg) = msg else {
            return Ok(());
        };
        if msg["remote"] != remote {
            return Ok(());
        }
        // Changes of it still wait for the server, or the queue is finding
        // out where the server has it: the queue settles it, deletion included.
        if self.held_for_queue(&tx, account, &id, remote)? {
            return self.commit(tx);
        }
        if msg["folder"] != folder {
            return Ok(());
        }
        self.unlist(&tx, account, &id, &msg)?;
        for k in self.refby_keys(account, &id, &msg) {
            tx.delete(k)?;
        }
        tx.delete(mk)?;
        tx.queue_bimi_delete_stamp(account, &id);
        tx.delete(Self::record_key(account, "wake", &id))?;
        tx.delete(key(&["brief", account, &id]))?;
        tx.delete(key(&["focused-reindex", account, &id]))?;
        tx.delete(key(&["body-reindex", account, &id]))?;
        self.drop_file_text(&tx, account, &id)?;
        tx.delete(&rk)?;
        self.commit(tx)
    }
    /// Resolve a conditional move and its dependent flag change together.
    /// If IMAP already synced the new UID, keep that copy and retire this one.
    /// When later plain user changes are still queued for the message, never
    /// delete the local record or those changes silently: drop only conditional
    /// timed actions, keep the record and plain changes, and mark `recheck`
    /// when no usable server remote was returned so the queue settles or
    /// reports them. Returns `true` when `recheck` was marked.
    pub fn source_gone(&self, account: &str, id: &str, job: &[u8], ack: &Value) -> Result<bool> {
        self.retrying(|| {
            let tx = self.tx();
            let mk = Self::record_key(account, "Mail", id);
            let old = self.unpack(&tx.get_for_update(&mk, true)?.ok_or("Message disappeared")?)?;
            if tx.get_for_update(job, true)?.is_none() {
                return Ok(false);
            }
            let queued = self.queued_for(&tx, account, id)?;
            let is_folder = |a: &Value| a["job"].is_string();
            if queued.iter().any(|(_, pending)| is_folder(&pending["action"])) {
                return Err("Folder receipt required".into());
            }
            let is_timed = |a: &Value| {
                !is_folder(a)
                    && (a["source"].is_string() || (a["type"] == "move" && a["value"] == "@snoozed"))
            };
            let plain: Vec<&Value> = queued
                .iter()
                .filter(|(_, pending)| !is_timed(&pending["action"]))
                .map(|(_, pending)| &pending["action"])
                .collect();
            let has_plain = !plain.is_empty();
            let remote = val(ack, "/remote");
            let rk = key(&["remote", account, &remote]);
            let keep_here = !remote.is_empty() && tx.get_for_update(&rk, true)?.is_none_or(|ptr| ptr == id.as_bytes());
            if keep_here {
                let mut remaining = 0_usize;
                for (k, pending) in &queued {
                    if is_timed(&pending["action"]) {
                        self.drop_queued(&tx, account, id, k)?;
                    } else {
                        remaining += 1;
                    }
                }
                tx.delete(Self::record_key(account, "wake", id))?;
                let old_rk = key(&["remote", account, &val(&old, "/remote")]);
                if tx.get_for_update(&old_rk, true)?.as_deref() == Some(id.as_bytes()) {
                    tx.delete(old_rk)?;
                }
                let has_queued = |kinds: &[&str]| {
                    plain.iter().any(|a| kinds.contains(&val(a, "/type").as_str()))
                };
                let mut msg = old.clone();
                msg["remote"] = json!(remote);
                if !has_queued(&["move"]) && !val(ack, "/folder").is_empty() {
                    msg["folder"] = ack["folder"].clone();
                }
                if ack["isRead"].is_boolean() && !has_queued(&["mark read", "mark unread"]) {
                    msg["isRead"] = ack["isRead"].clone();
                }
                for field in ["wakeAt", "wokeAt"] {
                    msg.as_object_mut().ok_or("Malformed message")?.remove(field);
                }
                tx.put(rk, id.as_bytes())?;
                let mut ctx = WriteBatchCtx::default();
                self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
                self.flush_batch_ctx(&tx, &mut ctx)?;
                tx.put(self.move_mark(account, &msg, id), b"")?;
                self.set_dirty(&tx, account, id, remaining)?;
                self.commit(tx)?;
                return Ok(false);
            }
            if has_plain {
                // Keep the local record and every later plain user change: drop
                // only the conditional timed actions and mark `recheck` so
                // reconciliation locates it (or surfaces it / reports deletion).
                let mut remaining = 0_usize;
                for (k, pending) in &queued {
                    if is_timed(&pending["action"]) {
                        self.drop_queued(&tx, account, id, k)?;
                    } else {
                        remaining += 1;
                    }
                }
                tx.delete(Self::record_key(account, "wake", id))?;
                let mut msg = old.clone();
                for field in ["wakeAt", "wokeAt"] {
                    msg.as_object_mut().ok_or("Malformed message")?.remove(field);
                }
                let mut ctx = WriteBatchCtx::default();
                if msg != old {
                    self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
                }
                self.flush_batch_ctx(&tx, &mut ctx)?;
                self.set_dirty(&tx, account, id, remaining)?;
                let marker = key(&["recheck", account, id]);
                let note = tx
                    .get_for_update(&marker, true)?
                    .map(|b| self.unpack(&b))
                    .transpose()?
                    .unwrap_or_else(|| json!({}));
                tx.put(marker, self.pack(&note))?;
                self.commit(tx)?;
                return Ok(true);
            }
            for (k, _) in &queued {
                self.drop_queued(&tx, account, id, k)?;
            }
            self.forget(&tx, account, id, &old)?;
            self.commit(tx)?;
            Ok(false)
        })
    }
    #[cfg(test)]
    pub fn ack(&self, account: &str, id: &str, k: &[u8], remote: &str) -> Result<bool> {
        self.ack_with_folder(account, id, k, remote, None)
    }
    /// Persists that a queued timed move (`pending` key `k`) is about to be
    /// sent to the server, returning whether it had already been attempted
    /// before this call (`None` if `k` is no longer queued). Only when it had
    /// already been attempted may a retry accept destination-only evidence as
    /// a lost acknowledgement instead of an external manual move.
    pub fn mark_move_attempted(&self, account: &str, id: &str, k: &[u8]) -> Result<Option<bool>> {
        self.retrying(|| {
            let tx = self.tx();
            tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
            let Some(bytes) = tx.get_for_update(k, true)? else {
                return Ok(None);
            };
            let mut job = self.unpack(&bytes)?;
            let was_attempted = job["attempted"] == true;
            if !was_attempted {
                job["attempted"] = json!(true);
                tx.put(k, self.pack(&job))?;
                self.commit(tx)?;
            }
            Ok(Some(was_attempted))
        })
    }
    /// Clears the `attempted` marker on queued timed move `k` after the server
    /// definitively rejected the MOVE without executing it (e.g. Graph 4xx or
    /// IMAP tagged NO/BAD), so a subsequent manual move is never mistaken for
    /// a lost acknowledgement.
    pub fn clear_move_attempted(&self, account: &str, id: &str, k: &[u8]) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
            let Some(bytes) = tx.get_for_update(k, true)? else {
                return Ok(());
            };
            let mut job = self.unpack(&bytes)?;
            if job.as_object_mut().and_then(|o| o.remove("attempted")).is_some() {
                tx.put(k, self.pack(&job))?;
                self.commit(tx)?;
            }
            Ok(())
        })
    }
    /// Acknowledges a replayed change, returning `true` when acknowledged and
    /// `false` when deferred on a dirty duplicate. See [`Self::ack_with_folder_outcome`].
    #[cfg(test)]
    pub fn ack_with_folder(&self, account: &str, id: &str, k: &[u8], remote: &str, folder: Option<&str>) -> Result<bool> {
        Ok(matches!(
            self.ack_with_folder_outcome(account, id, k, remote, folder, None)?,
            AckOutcome::Applied
        ))
    }
    /// Drops a deferred ack whose duplicate owner moved or disappeared and marks
    /// `recheck` atomically so placement is revalidated before binding.
    fn revalidate_deferred_ack(&self, tx: Tx, account: &str, id: &str, k: &[u8]) -> Result<AckOutcome> {
        self.drop_queued(&tx, account, id, k)?;
        let left = self.queued_for(&tx, account, id)?.len();
        self.set_dirty(&tx, account, id, left)?;
        let marker = key(&["recheck", account, id]);
        let note = tx
            .get_for_update(&marker, true)?
            .map(|b| self.unpack(&b))
            .transpose()?
            .unwrap_or_else(|| json!({}));
        tx.put(marker, self.pack(&note))?;
        self.commit(tx)?;
        Ok(AckOutcome::Revalidate)
    }
    /// Acknowledges a replayed change, retrying transient lock conflicts.
    /// If the provider resolved a folder alias (such as Graph `"junkemail"` ->
    /// real folder ID), updates the local message folder when no later move is
    /// queued. If the remote changed and `remote/<account>/<remote>` already
    /// points to another local record (e.g., an intervening sync imported the
    /// destination UID after a lost MOVE ack), reconciles the duplicate like
    /// [`Self::settle`]: takes `account` (S) -> `cat-rename` (S) -> sorted
    /// `record(Mail)` (X) -> `pending` (X) -> `remote` (X), defers
    /// (`AckOutcome::Deferred`) if that other copy is dirty, and otherwise
    /// retires it via `forget_with` + `flush_batch_ctx` before recomputing
    /// remaining queued count and updating `dirty` last. If `remote` ownership
    /// changes between the unlocked hint and locking `remote`, retries via
    /// `RemoteChanged`.
    /// When retrying a deferred ack (`expected_owner = Some((owner, folder))`)
    /// and `remote` is no longer owned by `owner` in `folder`, drops `k` and
    /// marks `recheck` (`AckOutcome::Revalidate`) instead of binding a stale remote.
    /// If the Mail record disappeared meanwhile, drops the orphan op.
    pub fn ack_with_folder_outcome(
        &self,
        account: &str,
        id: &str,
        k: &[u8],
        remote: &str,
        folder: Option<&str>,
        expected_owner: Option<(&str, &str)>,
    ) -> Result<AckOutcome> {
        self.ack_with(account, id, k, remote, folder, expected_owner, &Value::Null, || {})
    }
    pub(crate) fn ack_with_flags(&self, account: &str, id: &str, k: &[u8], remote: &str, flags: &Value) -> Result<AckOutcome> {
        self.ack_with(account, id, k, remote, None, None, flags, || {})
    }
    fn ack_with(
        &self, account: &str, id: &str, k: &[u8], remote: &str, folder: Option<&str>,
        expected_owner: Option<(&str, &str)>, flags: &Value, mut after_lookup: impl FnMut(),
    ) -> Result<AckOutcome> {
        #[cfg(test)]
        let mut attempt = 0_usize;
        self.retrying(|| {
            #[cfg(test)]
            let cur_attempt = {
                let n = attempt;
                attempt += 1;
                n
            };
            let tx = self.tx();
            // Lock account (shared) and active rename (shared) before sorted
            // Mail records, matching settle and merge_remote_once.
            let config = tx
                .get_for_update(key(&["account", account]), false)?
                .map(|b| self.unpack(&b))
                .transpose()?
                .unwrap_or_default();
            let migration = self.active_rename(&tx, account)?;
            let mk = Self::record_key(account, "Mail", id);
            let rk = key(&["remote", account, remote]);
            // Resolve `rk` optimistically, then pre-lock both `id` and any owner
            // of `remote` in encoded Mail key order BEFORE locking `rk`, so `ack`
            // never takes `A -> remote -> B` against `merge_remote`/`remove_remote`'s
            // `B -> remote`.
            let hinted_other = if !remote.is_empty() {
                tx.get(&rk)?
                    .map(String::from_utf8)
                    .transpose()?
                    .filter(|o| o != id)
            } else {
                None
            };
            after_lookup();
            let (record, prelocked) = Self::lock_mail_pair(account, &mk, hinted_other, |key| {
                tx.get_for_update(key, true)
            })?;
            #[cfg(test)]
            if let Some(hook) = self.ack_hook.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                hook(cur_attempt);
            }
            let Some(pending_bytes) = tx.get_for_update(k, true)? else {
                return Ok(AckOutcome::Applied);
            };
            let pending = self.unpack(&pending_bytes)?;
            if pending["message"] != id || pending["action"]["job"].is_string() {
                return Err("Incorrect queue receipt".into());
            }
            let mut ctx = WriteBatchCtx::default();
            // Gmail already lists the Inbox message in All Mail. Keep that
            // identity, including its folder jobs, even when both rows are dirty.
            let archive = pending["action"]["type"] == "move"
                && (pending["action"]["archiveAll"] == true
                    || crate::provider::imap::archive_move(&config, &pending["action"]));
            // Only merge into a verified All Mail copy. A dangling or stale
            // mapping uses the normal rebind and duplicate cleanup below.
            let destination = match &prelocked {
                Some((dest, Some(bytes))) if archive => {
                    let existing = self.unpack(bytes)?;
                    (existing["remote"] == remote).then_some((dest.as_str(), existing))
                }
                _ => None,
            };
            if let Some(bytes) = record.as_deref().filter(|_| archive && (remote.is_empty() || destination.is_some())) {
                let msg = self.unpack(bytes)?;
                let other = destination.as_ref().map(|(dest, _)| *dest);
                let edits = self.archive_edits(&tx, account, id, k, other)?;
                let mut markers = vec![key(&["recheck", account, id])];
                if let Some(dest) = other {
                    markers.push(key(&["recheck", account, dest]));
                }
                markers.sort_unstable();
                for marker in markers {
                    tx.get_for_update(marker, true)?;
                }
                let source_key = key(&["remote", account, &val(&msg, "/remote")]);
                let mut keys = [&source_key, &rk];
                keys.sort_unstable();
                for remote_key in keys {
                    let current = tx.get_for_update(remote_key, true)?;
                    if remote_key == &rk && current.as_deref() != other.map(str::as_bytes) {
                        return Err(Box::new(RemoteChanged));
                    }
                }
                let dirty = key(&["dirty", account, id]);
                // Snooze queues a plain move. Save both timers before erasing
                // the source or replaying a move that clears the destination.
                let wake = |owner: &str| -> Result<Option<Value>> {
                    tx.get(Self::record_key(account, "wake", owner))?.map(|b| self.unpack(&b)).transpose()
                };
                let source_wake = wake(id)?;
                let dest_wake = other.map(wake).transpose()?.flatten();
                self.erase_mail(&tx, account, id, &msg, &mut ctx)?;
                if let Some((dest, existing)) = destination {
                    let mut merged = existing.clone();
                    // Only the pre-MOVE FETCH is fresh. On replay, retain the
                    // destination's state when the source UID is already gone.
                    for field in ["isRead", "flagged"] {
                        if flags[field].is_boolean() {
                            merged[field] = flags[field].clone();
                        }
                    }
                    let mut categories = crate::categories::names_of(&existing);
                    for name in crate::categories::names_of(&msg) {
                        if !categories.iter().any(|c| crate::categories::same_name(c, &name)) {
                            categories.push(name);
                        }
                    }
                    if !categories.is_empty() {
                        merged["categories"] = json!(categories);
                    }
                    // Reapply optimistic changes without enqueueing them twice.
                    let mut last_move = None;
                    let retained = edits.retained.iter().map(|(source, action)| (*source, action));
                    for (from_source, action) in retained.chain(edits.deferred.iter().map(|a| (true, a))) {
                        if merged["pendingPurge"].is_string() || Self::skip_archive(&merged, action) {
                            continue;
                        }
                        // Folder-job moves and mark-read entries use the same
                        // optimistic changes as ordinary edits. A second move
                        // to the same folder can still replace a snooze timer.
                        self.apply_with(&tx, account, dest, &mut merged, action, &mut ctx)?;
                        if action["type"] == "move" {
                            last_move = Some(from_source);
                        }
                    }
                    ctx.queued.clear();
                    ctx.queued.extend(edits.deferred.into_iter().map(|a| (account.to_owned(), dest.to_owned(), a)));
                    if let Some(from_source) = last_move {
                        let (owner, timer) = if from_source { (&msg, source_wake) } else { (&existing, dest_wake) };
                        if merged["folder"] == owner["folder"] {
                            merged.as_object_mut().unwrap().remove("wokeAt");
                            merged.as_object_mut().unwrap().remove("wakeAt");
                            tx.delete(Self::record_key(account, "wake", dest))?;
                            if owner["wokeAt"].is_number() {
                                merged["wokeAt"] = owner["wokeAt"].clone();
                            }
                            if let Some(mut timer) = timer.filter(|t| t["at"] == owner["wakeAt"]) {
                                merged["wakeAt"] = timer["at"].clone();
                                timer["id"] = json!(dest);
                                tx.put(Self::record_key(account, "wake", dest), self.pack(&timer))?;
                            }
                        }
                    }
                    self.rename_synced_item(&tx, account, dest, &mut merged, migration.as_ref(), Some(&mut ctx))?;
                    tx.put(Self::move_mark_for(&val(&config, "/provider"), account, &merged, dest), b"")?;
                    if merged != existing {
                        self.write_mail_with(&tx, account, dest, Some(&existing), &merged, &mut ctx)?;
                    }
                }
                // Both rows are locked. Count retained and freshly queued
                // edits together, then write each dirty key once in order.
                let mut counts = self.flush_batch_writes(&tx, &mut ctx)?;
                counts.insert(dirty, 0);
                if let Some(dest) = other {
                    *counts.entry(key(&["dirty", account, dest])).or_default() += edits.retained.len() as u64;
                }
                for (key, count) in counts {
                    if count == 0 {
                        tx.delete(key)?;
                    } else {
                        tx.put(key, count.to_be_bytes())?;
                    }
                }
                self.commit(tx)?;
                return Ok(AckOutcome::Applied);
            }
            if let Some(bytes) = record {
                let old = self.unpack(&bytes)?;
                let mut msg = old.clone();
                let prev_remote = val(&old, "/remote");
                let mut retired_local_cats = vec![];
                if let Some((exp_owner, exp_folder)) = expected_owner {
                    if remote.is_empty() || prev_remote == remote {
                        return self.revalidate_deferred_ack(tx, account, id, k);
                    }
                    match tx.get_for_update(&rk, true)?.map(String::from_utf8).transpose()? {
                        Some(other) if other == exp_owner && other != id => {
                            let theirs_bytes = match &prelocked {
                                Some((locked_id, bytes)) if locked_id == &other => bytes.as_deref(),
                                _ => return Err(Box::new(RemoteChanged)),
                            };
                            let Some(theirs_bytes) = theirs_bytes else {
                                return self.revalidate_deferred_ack(tx, account, id, k);
                            };
                            let theirs = self.unpack(theirs_bytes)?;
                            if val(&theirs, "/folder") != exp_folder {
                                return self.revalidate_deferred_ack(tx, account, id, k);
                            }
                            // Holding `record(Mail, other)` exclusively prevents any
                            // concurrent writer from changing `dirty/<account>/<other>`,
                            // so `tx.get` avoids acquiring `dirty` before tabstat/convstat.
                            if tx.get(key(&["dirty", account, &other]))?.is_some() {
                                return Ok(AckOutcome::Deferred {
                                    owner: other,
                                    folder: exp_folder.to_owned(),
                                });
                            }
                            retired_local_cats =
                                self.local_only_categories_of(&tx, account, &config, &theirs)?;
                            self.rebind(&tx, account, id, &old, &rk)?;
                            self.forget_with(&tx, account, &other, &theirs, &mut ctx)?;
                            msg["remote"] = json!(remote);
                        }
                        _ => return self.revalidate_deferred_ack(tx, account, id, k),
                    }
                } else if prev_remote != remote {
                    if !remote.is_empty() {
                        match tx.get_for_update(&rk, true)?.map(String::from_utf8).transpose()? {
                            Some(other) if other != id => {
                                let theirs_bytes = match &prelocked {
                                    Some((locked_id, bytes)) if locked_id == &other => bytes.as_deref(),
                                    _ => return Err(Box::new(RemoteChanged)),
                                };
                                if let Some(theirs_bytes) = theirs_bytes {
                                    let theirs = self.unpack(theirs_bytes)?;
                                    // Holding `record(Mail, other)` exclusively prevents any
                                    // concurrent writer from changing `dirty/<account>/<other>`,
                                    // so `tx.get` avoids acquiring `dirty` before tabstat/convstat.
                                    if tx.get(key(&["dirty", account, &other]))?.is_some() {
                                        return Ok(AckOutcome::Deferred {
                                            owner: other,
                                            folder: val(&theirs, "/folder"),
                                        });
                                    }
                                    retired_local_cats =
                                        self.local_only_categories_of(&tx, account, &config, &theirs)?;
                                    self.rebind(&tx, account, id, &old, &rk)?;
                                    self.forget_with(&tx, account, &other, &theirs, &mut ctx)?;
                                } else {
                                    self.rebind(&tx, account, id, &old, &rk)?;
                                }
                            }
                            Some(_) => self.rebind(&tx, account, id, &old, &rk)?,
                            None => self.rebind(&tx, account, id, &old, &rk)?,
                        }
                    } else if !prev_remote.is_empty() {
                        let old_rk = key(&["remote", account, &prev_remote]);
                        if tx.get_for_update(&old_rk, true)?.as_deref() == Some(id.as_bytes()) {
                            tx.delete(old_rk)?;
                        }
                    }
                    msg["remote"] = json!(remote);
                }
                self.drop_queued(&tx, account, id, k)?;
                let remaining = self.queued_for(&tx, account, id)?;
                Self::merge_transferred_categories(&mut msg, retired_local_cats, &remaining);
                let renamed =
                    self.rename_synced_item(&tx, account, id, &mut msg, migration.as_ref(), Some(&mut ctx))?;
                let refile = folder
                    .filter(|f| !f.is_empty() && msg["folder"] != *f)
                    .filter(|_| !remaining.iter().any(|(_, job)| job["action"]["type"] == "move"));
                if let Some(real_folder) = refile {
                    msg["folder"] = json!(real_folder);
                    self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
                } else if renamed || msg["categories"] != old["categories"] {
                    self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
                } else if msg != old {
                    self.put_mail_record(&tx, account, id, &msg, &mut ctx)?;
                }
                if pending["action"]["type"] == "move" || msg["folder"] != old["folder"] {
                    tx.put(
                        Self::move_mark_for(&val(&config, "/provider"), account, &msg, id),
                        b"",
                    )?;
                }
            } else {
                self.drop_queued(&tx, account, id, k)?;
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            let remaining_count = self.queued_for(&tx, account, id)?.len();
            self.set_dirty(&tx, account, id, remaining_count)?;
            self.commit(tx)?;
            Ok(AckOutcome::Applied)
        })
    }
    /// Drops a queued `"move"` `k` when a later queued `"move"` for the same
    /// message supersedes it (`A -> Junk -> B` coalesces into `A -> B` before
    /// anything is sent to the server). Returns `true` if `k` was dropped.
    pub fn coalesce_move(&self, account: &str, id: &str, k: &[u8]) -> Result<bool> {
        self.retrying(|| {
            let tx = self.tx();
            tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
            let Some(bytes) = tx.get_for_update(k, true)? else {
                return Ok(false);
            };
            let job = self.unpack(&bytes)?;
            let is_barrier = |a: &Value| {
                a["job"].is_string()
                    || a["archiveAll"] == true
                    || a["source"].is_string()
                    || (a["type"] == "move" && a["value"] == "@snoozed")
            };
            if job["action"]["type"] != "move" || is_barrier(&job["action"]) {
                return Ok(false);
            }
            let queued = self.queued_for(&tx, account, id)?;
            let report = job["action"]["report"].as_str().filter(|r| !r.is_empty());
            let mut has_later_move = false;
            for (qk, qjob) in &queued {
                if qk.as_ref() <= k {
                    continue;
                }
                // Any folder-job or conditional/timed action depends on the folder
                // established by earlier moves, so it acts as a coalescing barrier.
                if is_barrier(&qjob["action"]) {
                    break;
                }
                if qjob["action"]["type"] == "move"
                    && match report {
                        None => true,
                        Some(r) => qjob["action"]["report"].as_str() == Some(r),
                    }
                {
                    has_later_move = true;
                    break;
                }
            }
            if !has_later_move {
                return Ok(false);
            }
            self.drop_queued(&tx, account, id, k)?;
            let left = self.queued_for(&tx, account, id)?.len();
            self.set_dirty(&tx, account, id, left)?;
            self.commit(tx)?;
            Ok(true)
        })
    }
    /// Drops a queued `"classify"` `k` when a later queued `"classify"` for the
    /// same message supersedes it before anything is sent to the server.
    /// Returns `true` if `k` was dropped.
    pub fn coalesce_classify(&self, account: &str, id: &str, k: &[u8]) -> Result<bool> {
        self.retrying(|| {
            let tx = self.tx();
            tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
            let Some(bytes) = tx.get_for_update(k, true)? else {
                return Ok(false);
            };
            let job = self.unpack(&bytes)?;
            if job["action"]["type"] != "classify" {
                return Ok(false);
            }
            let queued = self.queued_for(&tx, account, id)?;
            let has_later_classify = queued
                .iter()
                .any(|(qk, qjob)| qk.as_ref() > k && qjob["action"]["type"] == "classify");
            if !has_later_classify {
                return Ok(false);
            }
            self.drop_queued(&tx, account, id, k)?;
            let left = self.queued_for(&tx, account, id)?.len();
            self.set_dirty(&tx, account, id, left)?;
            self.commit(tx)?;
            Ok(true)
        })
    }
    /// Drops a queued change whose `Mail` record no longer exists so an orphan
    /// op cannot brick the account's queue.
    pub fn drop_orphan(&self, account: &str, id: &str, k: &[u8]) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(Self::record_key(account, "Mail", id), true)?.is_some() {
                return Ok(());
            }
            let Some(bytes) = tx.get_for_update(k, true)? else {
                return Ok(());
            };
            let job = self.unpack(&bytes)?;
            if job["action"]["job"].is_string() {
                return Err("Incorrect queue receipt".into());
            }
            self.drop_queued(&tx, account, id, k)?;
            let left = self.queued_for(&tx, account, id)?.len();
            self.set_dirty(&tx, account, id, left)?;
            self.commit(tx)
        })
    }
    /// Both Mail rows are locked. Move later edits to the surviving UID,
    /// preserving sequence numbers unless a folder job must drain first.
    /// With no destination evidence, retire the dead UID and its queue.
    fn archive_edits(
        &self, tx: &Tx, account: &str, id: &str, receipt: &[u8], survivor: Option<&str>,
    ) -> Result<ArchiveEdits> {
        let mut edits = std::collections::BTreeMap::new();
        for owner in std::iter::once(id).chain(survivor) {
            for index in self.tx_keys(tx, key(&["pending-message", account, owner]))? {
                let pk = tx.get(&index)?.ok_or("Missing pending index")?;
                edits.insert(pk, (owner, index));
            }
        }
        let mut pending = Vec::new();
        for (pk, (owner, index)) in edits {
            let bytes = tx.get_for_update(&pk, true)?.ok_or("Missing pending edit")?;
            if owner == id {
                tx.delete(index)?;
                if pk == receipt || survivor.is_none() {
                    tx.delete(pk)?;
                    continue;
                }
            }
            pending.push((owner == id, pk, self.unpack(&bytes)?));
        }
        // A folder job owns a snapshot of the destination UID. No imported
        // edit may change that UID before the job settles.
        let last_job = pending.iter().rposition(|(source, _, edit)| !*source && edit["action"]["job"].is_string());
        let mut actions = ArchiveEdits::default();
        for (pos, (source, pk, mut edit)) in pending.into_iter().enumerate() {
            if source {
                // Keep subsequent source edits behind a deferred undo too.
                if !actions.deferred.is_empty() || last_job.is_some_and(|last| pos < last) {
                    tx.delete(pk)?;
                    actions.deferred.push(edit["action"].take());
                    continue;
                }
                let dest = survivor.ok_or("Missing archive destination")?;
                let seq = edit["sequence"].as_u64().ok_or("Missing sequence")?;
                edit["message"] = json!(dest);
                tx.put(&pk, self.pack(&edit))?;
                tx.put(key(&["pending-message", account, dest, &format!("{seq:016x}")]), &pk)?;
            }
            actions.retained.push((source, edit["action"].take()));
        }
        Ok(actions)
    }

    /// Deletes queued change `k` of message `id` and its index entry.
    fn drop_queued(&self, tx: &Tx, account: &str, id: &str, k: &[u8]) -> Result<()> {
        tx.delete(k)?;
        if let Some(seq) = split_key(k).get(2) {
            tx.delete(key(&["pending-message", account, id, std::str::from_utf8(seq)?]))?;
        }
        Ok(())
    }
    /// Whether message `id` currently has a queued folder-job item. Caller must
    /// hold `record(Mail, id)` exclusively so unlocked reads are serialized.
    fn has_folder_job_queued(&self, tx: &Tx, account: &str, id: &str) -> Result<bool> {
        for ik in self.tx_keys(tx, key(&["pending-message", account, id]))? {
            let Some(seq) = split_key(&ik).get(3).map(|s| std::str::from_utf8(s)).transpose()? else {
                continue;
            };
            let k = key(&["pending", account, seq]);
            if let Some(bytes) = tx.get(&k)? {
                if self.unpack(&bytes)?["action"]["job"].is_string() {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }
    /// The queued changes of message `id`, oldest first, locked. Found
    /// through the per-message index, so this reads only that message's
    /// changes, not the account's whole queue. Callers hold the message's
    /// record lock first (as `mail_action` and `apply_folder_once` do), so no
    /// change of it can be queued while they look.
    fn queued_for(&self, tx: &Tx, account: &str, id: &str) -> Result<Vec<(Box<[u8]>, Value)>> {
        let mut out = vec![];
        for ik in self.tx_keys(tx, key(&["pending-message", account, id]))? {
            let Some(seq) = split_key(&ik).get(3).map(|s| std::str::from_utf8(s)).transpose()? else { continue };
            let k = key(&["pending", account, seq]);
            match tx.get_for_update(&k, true)? {
                Some(bytes) => out.push((k.into_boxed_slice(), self.unpack(&bytes)?)),
                // Left behind by a change already gone.
                None => tx.delete(&ik)?,
            }
        }
        Ok(out)
    }
    /// The changes of message `id` waiting for the server, oldest first.
    pub fn queued_actions(&self, account: &str, id: &str) -> Result<Vec<Value>> {
        let mut out = vec![];
        for row in self.rows(key(&["pending-message", account, id])) {
            let (ik, _) = row?;
            let Some(seq) = split_key(&ik).get(3).map(|s| std::str::from_utf8(s)).transpose()? else { continue };
            if let Some(bytes) = self.db.get(key(&["pending", account, seq]))? {
                out.push(self.unpack(&bytes)?["action"].clone());
            }
        }
        Ok(out)
    }
    /// Makes the profile look as it was before the queue index.
    #[cfg(test)]
    pub fn forget_queue_index(&self) -> Result<()> {
        for row in self.rows(key(&["pending-message"])) {
            self.db.delete(row?.0)?;
        }
        self.db.delete(key(&["settings", "queue-index"]))?;
        Ok(())
    }
    /// Makes the profile look like a v1 queue-index profile (commit 9b73709):
    /// `settings/queue-index = "1"`, legacy `queued` index populated, no
    /// `pending-message` keys.
    #[cfg(test)]
    pub fn downgrade_queue_index_to_v1(&self) -> Result<()> {
        for row in self.rows(key(&["pending-message"])) {
            self.db.delete(row?.0)?;
        }
        for row in self.rows(key(&["pending"])) {
            let (k, v) = row?;
            let parts = split_key(&k);
            let (Some(account), Some(seq)) = (parts.get(1), parts.get(2)) else { continue };
            let id = val(&self.unpack(&v)?, "/message");
            self.db.put(
                key(&["queued", std::str::from_utf8(account)?, &id, std::str::from_utf8(seq)?]),
                &k,
            )?;
        }
        self.db.put(key(&["settings", "queue-index"]), b"1")?;
        Ok(())
    }
    #[cfg(test)]
    pub fn queue_index_marker(&self) -> Result<Option<Vec<u8>>> {
        Ok(self.db.get(key(&["settings", "queue-index"]))?)
    }
    #[cfg(test)]
    pub fn put_pending_message_entry(&self, account: &str, id: &str, pending_key: &[u8]) -> Result<()> {
        if let Some(seq) = split_key(pending_key).get(2) {
            self.db.put(
                key(&["pending-message", account, id, std::str::from_utf8(seq)?]),
                pending_key,
            )?;
        }
        Ok(())
    }
    /// How many changes of message `id` wait for the server, by its count.
    #[cfg(test)]
    pub fn queue_count(&self, account: &str, id: &str) -> Result<u64> {
        Ok(self
            .db
            .get(key(&["dirty", account, id]))?
            .map(|b| b.try_into().map(u64::from_be_bytes))
            .transpose()
            .map_err(|_| "Invalid queue count")?
            .unwrap_or(0))
    }
    fn set_dirty(&self, tx: &Tx, account: &str, id: &str, count: usize) -> Result<()> {
        let dirty = key(&["dirty", account, id]);
        tx.get_for_update(&dirty, true)?;
        if count == 0 {
            tx.delete(dirty)?;
        } else {
            tx.put(dirty, (count as u64).to_be_bytes())?;
        }
        Ok(())
    }
    /// Whether queued change `k` still waits for the server.
    pub fn is_queued(&self, k: &[u8]) -> Result<bool> {
        Ok(self.db.get(k)?.is_some())
    }
    /// Takes queued change `k` of message `id` out of the queue: the server
    /// refused it for good, or found the message gone. Any later changes of
    /// the message (including moves queued while this request was in flight)
    /// stay queued and wait for reconciliation. When `mark_recheck` is true,
    /// writes the `recheck` marker (recording the move's destination when `k`
    /// was a move) inside the same transaction so no sync can slip in between.
    /// Returns whether `k` was still queued.
    pub fn unqueue(&self, account: &str, id: &str, k: &[u8], mark_recheck: bool) -> Result<bool> {
        self.retrying(|| {
            let tx = self.tx();
            // The message first, as mail_action and ack lock it: while this
            // transaction holds it, no change of the message can be queued,
            // so the count written below is the queue's.
            tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
            let Some(job) = tx.get_for_update(k, true)? else {
                return Ok(false);
            };
            let job = self.unpack(&job)?;
            if job["action"]["job"].is_string() {
                return Err("Incorrect queue receipt".into());
            }
            self.drop_queued(&tx, account, id, k)?;
            let left = self.queued_for(&tx, account, id)?.len();
            #[cfg(test)]
            if let Some(hook) = self.unqueue_hook.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                hook();
            }
            self.set_dirty(&tx, account, id, left)?;
            if mark_recheck {
                // Where the user last moved it, for the status line when it
                // turns out deleted, in this round or a later one.
                let marker = key(&["recheck", account, id]);
                let mut note = tx
                    .get_for_update(&marker, true)?
                    .map(|b| self.unpack(&b))
                    .transpose()?
                    .unwrap_or_else(|| json!({}));
                if job["action"]["type"] == "move" {
                    let target = val(&job, "/action/value");
                    if !target.is_empty() {
                        note["moved"] = json!(target);
                    }
                }
                if job["action"]["type"] == "classify" {
                    note["classify"] = json!(true);
                }
                tx.put(marker, self.pack(&note))?;
            }
            self.commit(tx)?;
            Ok(true)
        })
    }
    /// Whether a deletion sync heard of must wait for the queue: changes of
    /// the message wait for the server, or the queue is finding out where
    /// the server has it (and only a confirmed absence deletes it). Marks it
    /// for the queue to settle.
    fn held_for_queue(&self, tx: &Tx, account: &str, id: &str, remote: &str) -> Result<bool> {
        let marker = key(&["recheck", account, id]);
        if tx.get_for_update(&marker, true)?.is_some() {
            return Ok(true);
        }
        if tx.get(key(&["dirty", account, id]))?.is_some() {
            // Folder-job entries settle through their own verified receipts;
            // hold the message against sync pruning without marking `recheck`.
            if !self.has_folder_job_queued(tx, account, id)? {
                tx.put(marker, self.pack(&json!({"remote":remote})))?;
            }
            return Ok(true);
        }
        Ok(false)
    }
    /// Marks message `id` to be filed where the server has it, its queued
    /// changes kept: one found it gone from where Bareed last saw it.
    pub fn recheck(&self, account: &str, id: &str) -> Result<()> {
        self.recheck_with_moved(account, id, None)
    }
    /// Marks message `id` to be filed where the server has it, optionally
    /// noting the folder `moved` that a move tried to take it to.
    pub fn recheck_with_moved(&self, account: &str, id: &str, moved: Option<&str>) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
            let marker = key(&["recheck", account, id]);
            let mut note = tx
                .get_for_update(&marker, true)?
                .map(|b| self.unpack(&b))
                .transpose()?
                .unwrap_or_else(|| json!({}));
            if let Some(target) = moved.filter(|t| !t.is_empty()) {
                note["moved"] = json!(target);
            }
            tx.put(marker, self.pack(&note))?;
            self.commit(tx)
        })
    }
    /// The note kept with a mark ([`Self::rechecks`]): `moved`, where the
    /// user last moved the message, when a move of it left the queue.
    pub fn recheck_note(&self, account: &str, id: &str) -> Result<Value> {
        Ok(self.db.get(key(&["recheck", account, id]))?.map(|b| self.unpack(&b)).transpose()?.unwrap_or_default())
    }
    /// Records that the queue couldn't place marked message `id` at `now`
    /// (Unix seconds), and why: the mark stays, with its changes, and the
    /// queue looks again after [`placement_delay`]. Returns the note, or
    /// None when the message was placed or its changes discarded meanwhile.
    pub fn unplaced(&self, account: &str, id: &str, why: &str, now: i64) -> Result<Option<Value>> {
        self.retrying(|| {
            let tx = self.tx();
            // The message first, as unqueue, settle and mail_action lock it.
            tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
            let marker = key(&["recheck", account, id]);
            let Some(bytes) = tx.get_for_update(&marker, true)? else {
                return Ok(None);
            };
            let mut note = self.unpack(&bytes)?;
            if note["discarded"] == true {
                // If the user discarded all waiting changes while a lookup was
                // in flight, never resurface the message as user-unplaced.
                if self.queued_for(&tx, account, id)?.is_empty() {
                    return Ok(None);
                }
                if let Some(fields) = note.as_object_mut() {
                    fields.remove("discarded");
                    fields.remove("unsureAttempts");
                }
            }
            let attempts = note["attempts"].as_u64().unwrap_or(0) + 1;
            note["attempts"] = json!(attempts);
            note["why"] = json!(why);
            note["next"] = json!(now.saturating_add(placement_delay(attempts)));
            if !note["since"].is_i64() {
                note["since"] = json!(now);
            }
            tx.put(marker, self.pack(&note))?;
            self.commit(tx)?;
            Ok(Some(note))
        })
    }
    /// Records backoff on a discarded message's targeted server lookup.
    /// Uses `placement_delay(attempts + 1)` so even the first failed lookup
    /// waits before retrying (preventing repeated 5xx errors on every sync).
    /// When `resurface` is true (a non-transient `unsure` answer persisted
    /// past the backoff), clears `discarded` on the second attempt so the
    /// message surfaces again as unplaced with Retry and Discard actions.
    pub fn backoff_discarded(&self, account: &str, id: &str, why: &str, now: i64, resurface: bool) -> Result<Option<Value>> {
        self.retrying(|| {
            let tx = self.tx();
            tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
            let marker = key(&["recheck", account, id]);
            let Some(bytes) = tx.get_for_update(&marker, true)? else {
                return Ok(None);
            };
            let mut note = self.unpack(&bytes)?;
            if note["discarded"] != true || !self.queued_for(&tx, account, id)?.is_empty() {
                return Ok(None);
            }
            let attempts = note["attempts"].as_u64().unwrap_or(0) + 1;
            note["attempts"] = json!(attempts);
            note["why"] = json!(why);
            note["next"] = json!(now.saturating_add(placement_delay(attempts + 1)));
            if !note["since"].is_i64() {
                note["since"] = json!(now);
            }
            if resurface {
                let unsure_attempts = note["unsureAttempts"].as_u64().unwrap_or(0) + 1;
                note["unsureAttempts"] = json!(unsure_attempts);
                if unsure_attempts >= 2 {
                    if let Some(fields) = note.as_object_mut() {
                        fields.remove("discarded");
                        fields.remove("unsureAttempts");
                    }
                }
            }
            tx.put(marker, self.pack(&note))?;
            self.commit(tx)?;
            Ok(Some(note))
        })
    }
    /// Retry on a message the queue couldn't place: it looks again at the
    /// next sync, with the waiting changes kept. False when the message is
    /// no longer waiting to be placed.
    pub fn retry_placement(&self, account: &str, id: &str) -> Result<bool> {
        self.retrying(|| {
            let tx = self.tx();
            tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
            let marker = key(&["recheck", account, id]);
            let Some(bytes) = tx.get_for_update(&marker, true)? else {
                return Ok(false);
            };
            let mut note = self.unpack(&bytes)?;
            if note["discarded"] == true && self.queued_for(&tx, account, id)?.is_empty() {
                return Ok(false);
            }
            if let Some(fields) = note.as_object_mut() {
                for field in ["attempts", "next", "why", "since", "unsureAttempts"] {
                    fields.remove(field);
                }
            }
            tx.put(marker, self.pack(&note))?;
            self.commit(tx)?;
            Ok(true)
        })
    }
    /// Discard waiting changes, on a message the queue couldn't place: its
    /// changes leave the queue so the next sync shows it as the server has it.
    /// Only on the user's word.
    ///
    /// On Outlook/Graph, keeps a targeted `{"discarded":true}` recheck marker
    /// (without invalidating account delta cursors or deleting the local record)
    /// so the next sync runs `GET /me/messages/{remote}` and settles folder and
    /// flags directly (or forgets on 404/410), avoiding in-flight cursor races
    /// and avoiding re-importing existing mail through incoming junk rules.
    ///
    /// On IMAP, drops the mark and moves the copy back to the folder the server
    /// last confirmed it in (its remote key's), where the next sync settles it,
    /// or forgets a copy stranded in a synthetic folder with no known confirmed
    /// folder. Returns how many changes were discarded, or None when it is no
    /// longer waiting to be placed.
    pub fn discard_unplaced(&self, account: &str, id: &str) -> Result<Option<usize>> {
        self.retrying(|| {
            let tx = self.tx();
            // Read config inside the retrying transaction; lock account (shared)
            // before Mail record, matching remove_account's lock order.
            let config = tx
                .get_for_update(key(&["account", account]), false)?
                .map(|b| self.unpack(&b))
                .transpose()?
                .unwrap_or_default();
            let provider = val(&config, "/provider");
            let mk = Self::record_key(account, "Mail", id);
            let record = tx.get_for_update(&mk, true)?;
            let marker = key(&["recheck", account, id]);
            let Some(marker_bytes) = tx.get_for_update(&marker, true)? else {
                return Ok(None);
            };
            let existing = self.unpack(&marker_bytes)?;
            let queued = self.queued_for(&tx, account, id)?;
            if existing["discarded"] == true && queued.is_empty() {
                return Ok(None);
            }
            let had_classify = existing["classify"] == true
                || queued.iter().any(|(_, j)| j["action"]["type"] == "classify");
            let mut dropped = 0_usize;
            let mut kept_folder = 0_usize;
            for (k, job) in &queued {
                if job["action"]["job"].is_string() {
                    kept_folder += 1;
                } else {
                    self.drop_queued(&tx, account, id, k)?;
                    dropped += 1;
                }
            }
            let mut ctx = WriteBatchCtx::default();
            let mut invalidate_folder: Option<String> = None;
            if kept_folder > 0 {
                tx.delete(&marker)?;
            } else if matches!(provider.as_str(), "outlook" | "proton-native") {
                // Keep a targeted recheck marker instead of resetting account-wide
                // delta/event cursors: the next sync runs a targeted message lookup
                // (GET /me/messages/{remote} on Graph, GET /mail/v4/messages/{remote}
                // on native Proton) to settle authoritative folder/flags (or forget
                // on 404/410/2501) while preserving the remote identity so
                // blocked-sender rules never refire.
                let has_remote = record
                    .as_ref()
                    .map(|b| self.unpack(b))
                    .transpose()?
                    .is_some_and(|m| !val(&m, "/remote").is_empty());
                if has_remote {
                    let mut note = json!({"discarded":true});
                    if had_classify {
                        note["classify"] = json!(true);
                    }
                    tx.put(&marker, self.pack(&note))?;
                } else {
                    tx.delete(&marker)?;
                }
            } else {
                tx.delete(&marker)?;
                let folders_list = config["folders"].as_array().filter(|list| !list.is_empty());
                if let Some(bytes) = record {
                    let old = self.unpack(&bytes)?;
                    let current_folder = val(&old, "/folder");
                    if let Some(list) = folders_list {
                        let synced: std::collections::HashSet<String> = list
                            .iter()
                            .filter(|f| f["synthetic"] != true && f["role"] != "label")
                            .map(|f| val(f, "/id"))
                            .collect();
                        let known: std::collections::HashSet<String> = config["knownFolders"]
                            .as_object()
                            .into_iter()
                            .flatten()
                            .map(|(k, _)| k.clone())
                            .collect();
                        let is_unsynced_local = list.iter().any(|f| {
                            val(f, "/id") == current_folder && (f["synthetic"] == true || f["role"] == "label")
                        });
                        let confirmed = confirmed_folder(&val(&old, "/remote"));
                        let restore_to = confirmed
                            .as_deref()
                            .filter(|f| synced.contains(*f) || (is_unsynced_local && known.contains(*f)));
                        if let Some(folder) = restore_to {
                            if current_folder != folder {
                                let mut msg = old.clone();
                                msg["folder"] = json!(folder);
                                tx.delete(Self::record_key(account, "wake", id))?;
                                if let Some(fields) = msg.as_object_mut() {
                                    fields.remove("wakeAt");
                                    fields.remove("wokeAt");
                                }
                                self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
                                tx.put(Self::move_mark_for(&provider, account, &msg, id), b"")?;
                            }
                            invalidate_folder = Some(folder.to_owned());
                        } else if is_unsynced_local {
                            self.forget_with(&tx, account, id, &old, &mut ctx)?;
                        } else if !current_folder.is_empty() {
                            invalidate_folder = Some(current_folder);
                        }
                        // Otherwise current_folder is either synced or merely missing from
                        // config["folders"] (e.g. a transient short LIST): never forget it.
                    } else if !current_folder.is_empty() {
                        invalidate_folder = Some(current_folder);
                    }
                }
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            self.set_dirty(&tx, account, id, kept_folder)?;
            if let Some(folder) = invalidate_folder.as_deref() {
                self.invalidate_scan(&tx, account, folder)?;
            }
            self.commit(tx)?;
            Ok(Some(dropped))
        })
    }
    /// How many messages the queue looked for and couldn't place yet.
    pub fn unplaced_count(&self, account: &str) -> Result<usize> {
        let mut n = 0;
        for row in self.rows(key(&["recheck", account])) {
            let note = self.unpack(&row?.1)?;
            if note["discarded"] != true && note["attempts"].as_u64().is_some_and(|a| a > 0) {
                n += 1;
            }
        }
        Ok(n)
    }
    /// Messages marked to be filed where the server has them: after a change
    /// was refused or found the message gone, or a deletion arrived while
    /// changes of it waited for the server. Their changes wait until then.
    pub fn rechecks(&self, account: &str) -> Result<Vec<String>> {
        let mut out = vec![];
        for row in self.rows(key(&["recheck", account])) {
            let (k, _) = row?;
            if let Some(id) = split_key(&k).last() {
                out.push(String::from_utf8(id.to_vec())?);
            }
        }
        Ok(out)
    }
    /// A message, or None once it no longer exists; unlike [`Self::record`],
    /// a message that can't be read is an error, not a missing one.
    pub fn mail_record(&self, account: &str, id: &str) -> Result<Option<Value>> {
        self.db
            .get(Self::record_key(account, "Mail", id))?
            .map(|b| self.unpack(&b))
            .transpose()
    }
    /// Deletes a message and everything kept for it, queued changes included.
    fn forget(&self, tx: &Tx, account: &str, id: &str, msg: &Value) -> Result<()> {
        let mut ctx = WriteBatchCtx::default();
        self.forget_with(tx, account, id, msg, &mut ctx)?;
        self.flush_batch_ctx(tx, &mut ctx)
    }
    /// Like [`Self::forget`], deferring `tabstat` and `dirty` updates into
    /// `ctx` so callers updating another message in the same transaction obey
    /// the unified lock order (sorted `record(Mail)` -> alias/conv/tablist/
    /// convstat -> correspondent -> tabstat -> sequence -> dirty).
    fn forget_with(
        &self,
        tx: &Tx,
        account: &str,
        id: &str,
        msg: &Value,
        ctx: &mut WriteBatchCtx,
    ) -> Result<()> {
        for (k, _) in self.queued_for(tx, account, id)? {
            self.drop_queued(tx, account, id, &k)?;
        }
        let remote = val(msg, "/remote");
        if !remote.is_empty() {
            let rk = key(&["remote", account, &remote]);
            if tx.get_for_update(&rk, true)?.as_deref() == Some(id.as_bytes()) {
                tx.delete(rk)?;
            }
        }
        if let Some((folder, tab, unread)) = self.unlist_inner(tx, account, id, msg)? {
            let entry = ctx.tab_deltas.entry((account.to_owned(), folder, tab)).or_insert((0, 0));
            entry.0 -= 1;
            if unread {
                entry.1 -= 1;
            }
        }
        for k in self.refby_keys(account, id, msg) {
            tx.delete(k)?;
        }
        tx.delete(Self::record_key(account, "Mail", id))?;
        tx.queue_bimi_delete_stamp(account, id);
        tx.delete(Self::record_key(account, "wake", id))?;
        tx.delete(key(&["brief", account, id]))?;
        tx.delete(key(&["recheck", account, id]))?;
        tx.delete(key(&["focused-reindex", account, id]))?;
        tx.delete(key(&["body-reindex", account, id]))?;
        self.drop_file_text(tx, account, id)?;
        ctx.dirty_deletes.insert((account.to_owned(), id.to_owned()));
        Ok(())
    }
    /// Files marked message `id` where the server has it. `place` is the
    /// queue's answer: `remote` and `folder` where the server has it, or
    /// `gone` once the server confirmed it has none (it is deleted here
    /// too). Any other answer is an error and changes nothing.
    ///
    /// Moves of it queued since keep its folder (where they will take it)
    /// and replay from the new place. A copy Bareed already keeps under that
    /// remote key, with no changes of its own waiting, is the same server
    /// message and makes way for this one, which carries the user's
    /// changes. While that copy has changes waiting, nothing changes:
    /// returns false, and the mark stays for later.
    pub fn settle(&self, account: &str, id: &str, place: &Value) -> Result<bool> {
        let gone = place["gone"] == true;
        let (remote, folder) = (val(place, "/remote"), val(place, "/folder"));
        if !gone && (remote.is_empty() || folder.is_empty()) {
            return Err(Box::new(IncompleteAnswer(
                "The server's answer didn't say where the message is.",
            )));
        }
        self.retrying(|| {
            let tx = self.tx();
            // Lock account (shared) and active rename (shared) before Mail
            // record, matching merge_remote_once, discard_unplaced and remove_account.
            let config = tx
                .get_for_update(key(&["account", account]), false)?
                .map(|b| self.unpack(&b))
                .transpose()?
                .unwrap_or_default();
            let migration = self.active_rename(&tx, account)?;
            let marker = key(&["recheck", account, id]);
            let mk = Self::record_key(account, "Mail", id);
            let rk = key(&["remote", account, &remote]);
            // Resolve `rk` optimistically, then pre-lock both `id` and any owner
            // of `remote` in encoded Mail key order BEFORE locking `rk`, so `settle`
            // never takes `A -> remote -> B` against `merge_remote`/`remove_remote`'s
            // `B -> remote`. If ownership changes before locking `rk`, retry via
            // `RemoteChanged`.
            let hinted_other = if !gone {
                tx.get(&rk)?
                    .map(String::from_utf8)
                    .transpose()?
                    .filter(|o| o != id)
            } else {
                None
            };
            let (record, prelocked) = Self::lock_mail_pair(account, &mk, hinted_other, |key| {
                tx.get_for_update(key, true)
            })?;
            let Some(bytes) = record else {
                tx.delete(marker)?;
                self.commit(tx)?;
                return Ok(true);
            };
            #[cfg(test)]
            if let Some(hook) = self.settle_hook.lock().unwrap_or_else(|e| e.into_inner()).as_ref() {
                hook();
            }
            // No longer marked: placed meanwhile, or its changes discarded
            // by the user, who then wants it as the server has it.
            let Some(marker_bytes) = tx.get_for_update(&marker, true)? else {
                return Ok(false);
            };
            let note = self.unpack(&marker_bytes)?;
            let old = self.unpack(&bytes)?;
            if gone {
                if self.has_folder_job_queued(&tx, account, id)? {
                    return Ok(false);
                }
                self.forget(&tx, account, id, &old)?;
                self.commit(tx)?;
                return Ok(true);
            }
            let queued = self.queued_for(&tx, account, id)?;
            let has_queued = |kinds: &[&str]| {
                queued
                    .iter()
                    .any(|(_, job)| kinds.contains(&val(job, "/action/type").as_str()))
            };
            if matches!(val(&config, "/provider").as_str(), "outlook" | "proton-native") {
                let need_tab = val(&config, "/provider") == "outlook"
                    && (note["classify"] == true || is_inbox_folder(&config, &folder));
                let has_tab = place["inferenceClassification"]
                    .as_str()
                    .and_then(crate::focused::normalize)
                    .is_some();
                let complete = !folder.is_empty()
                    && place["isRead"].is_boolean()
                    && place["flagged"].is_boolean()
                    && place["categories"].is_array()
                    && (!need_tab || has_tab);
                if !complete {
                    return Err(Box::new(IncompleteAnswer("The server's answer was incomplete.")));
                }
            }
            let mut ctx = WriteBatchCtx::default();
            let mut retired_local_cats = vec![];
            match tx.get_for_update(&rk, true)?.map(String::from_utf8).transpose()? {
                Some(other) if other != id => {
                    let theirs_bytes = match &prelocked {
                        Some((locked_id, bytes)) if locked_id == &other => bytes.as_deref(),
                        _ => return Err(Box::new(RemoteChanged)),
                    };
                    match theirs_bytes {
                        // Holding `record(Mail, other)` exclusively prevents any concurrent
                        // writer from changing `dirty/<account>/<other>`, so reading via
                        // `tx.get` avoids acquiring `dirty` before conversation/tabstat locks.
                        Some(_) if tx.get(key(&["dirty", account, &other]))?.is_some() => return Ok(false),
                        Some(theirs) => {
                            let theirs = self.unpack(theirs)?;
                            retired_local_cats =
                                self.local_only_categories_of(&tx, account, &config, &theirs)?;
                            self.rebind(&tx, account, id, &old, &rk)?;
                            self.forget_with(&tx, account, &other, &theirs, &mut ctx)?;
                        }
                        None => self.rebind(&tx, account, id, &old, &rk)?,
                    }
                }
                Some(_) => self.rebind(&tx, account, id, &old, &rk)?,
                None => self.rebind(&tx, account, id, &old, &rk)?,
            }
            let mut msg = old.clone();
            msg["remote"] = json!(remote);
            if !has_queued(&["move"]) {
                msg["folder"] = json!(folder);
            }
            if is_junk_folder_in_config(&config, &val(&msg, "/folder")) {
                if let Some(fields) = msg.as_object_mut() {
                    fields.remove("notJunkOverride");
                }
            }
            if msg["folder"] != old["folder"] {
                tx.delete(Self::record_key(account, "wake", id))?;
                if let Some(fields) = msg.as_object_mut() {
                    fields.remove("wakeAt");
                    fields.remove("wokeAt");
                }
            }
            if place["isRead"].is_boolean() && !has_queued(&["mark read", "mark unread"]) {
                msg["isRead"] = place["isRead"].clone();
            }
            if place["flagged"].is_boolean() && !has_queued(&["flag", "unflag"]) {
                msg["flagged"] = place["flagged"].clone();
            }
            if place["categories"].is_array() {
                let mut merged = crate::categories::names_of(place);
                let old_folder = val(&old, "/folder");
                for local in crate::categories::names_of(&old) {
                    if self.is_local_only_category(&tx, account, &config, &old_folder, &local)?
                        && !merged.iter().any(|c| crate::categories::same_name(c, &local))
                    {
                        merged.push(local);
                    }
                }
                // Replay still-outstanding category ops in sequence on top of the
                // authoritative server state + local-only assignments so local state
                // matches what the server will hold once the remaining queue applies.
                for (_, job) in &queued {
                    let kind = val(job, "/action/type");
                    if !matches!(kind.as_str(), "categorize" | "uncategorize") {
                        continue;
                    }
                    let raw_name = val(job, "/action/value");
                    let name = crate::categories::clean_name(&raw_name).unwrap_or(raw_name);
                    if name.is_empty() {
                        continue;
                    }
                    if kind == "categorize" {
                        if !merged.iter().any(|c| crate::categories::same_name(c, &name)) {
                            merged.push(name);
                        }
                    } else {
                        merged.retain(|c| !crate::categories::same_name(c, &name));
                    }
                }
                msg["categories"] = json!(merged);
            }
            Self::merge_transferred_categories(&mut msg, retired_local_cats, &queued);
            if let Some(tab) = place["inferenceClassification"].as_str().and_then(crate::focused::normalize) {
                if !has_queued(&["classify"]) {
                    msg["inferenceClassification"] = json!(tab);
                }
            }
            let renamed =
                self.rename_synced_item(&tx, account, id, &mut msg, migration.as_ref(), Some(&mut ctx))?;
            if renamed || msg != old {
                self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
            }
            if !has_queued(&["move"]) {
                tx.put(
                    Self::move_mark_for(&val(&config, "/provider"), account, &msg, id),
                    b"",
                )?;
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            // Only changes still queued (including any queued by an active rename)
            // keep it apart from the server's copy.
            let total_queued = self.queued_for(&tx, account, id)?.len();
            self.set_dirty(&tx, account, id, total_queued)?;
            tx.delete(marker)?;
            self.commit(tx)?;
            Ok(true)
        })
    }
    /// Points remote key `rk` at message `id`, dropping its previous one.
    fn rebind(&self, tx: &Tx, account: &str, id: &str, old: &Value, rk: &[u8]) -> Result<()> {
        let prev_remote = val(old, "/remote");
        if !prev_remote.is_empty() {
            let previous = key(&["remote", account, &prev_remote]);
            if *previous != *rk && tx.get_for_update(&previous, true)?.as_deref() == Some(id.as_bytes()) {
                tx.delete(previous)?;
            }
        }
        tx.put(rk, id.as_bytes())?;
        Ok(())
    }
    /// Stores a message as the provider has it, unless it has local changes
    /// still waiting for the server. A lock conflict is retried.
    #[cfg(test)]
    pub fn merge_remote(&self, account: &str, remote: &str, patch: &Value, rules: &[Value]) -> Result<()> {
        self.merge_remote_labels(account, remote, patch, rules, &Default::default())
    }
    #[cfg(test)]
    pub fn merge_remote_labels(
        &self,
        account: &str,
        remote: &str,
        patch: &Value,
        rules: &[Value],
        bridge_label_folders: &std::collections::HashSet<String>,
    ) -> Result<()> {
        self.merge_synced(account, remote, patch, rules, bridge_label_folders, &self.sync_meta(account))
            .map(drop)
    }
    /// [`Self::merge_remote`] for mail arriving in the inbox: a new message
    /// gets the rules, then the sender lists with Junk folder `junk` (see
    /// `junk::filter`). The lists are read in the transaction that stores
    /// the message, locked against change until it commits: a sender
    /// blocked or trusted while a sync runs counts for every message stored
    /// after, and Block sender (which moves the sender's stored mail after
    /// changing the list) sees every message stored before.
    #[cfg(test)]
    pub fn merge_incoming(
        &self,
        account: &str,
        remote: &str,
        patch: &Value,
        rules: &[Value],
        junk: Option<&str>,
    ) -> Result<()> {
        self.merge_incoming_labels(account, remote, patch, rules, junk, &Default::default())
    }
    #[cfg(test)]
    pub fn merge_incoming_labels(
        &self,
        account: &str,
        remote: &str,
        patch: &Value,
        rules: &[Value],
        junk: Option<&str>,
        bridge_label_folders: &std::collections::HashSet<String>,
    ) -> Result<()> {
        self.merge_incoming_synced(
            account,
            remote,
            patch,
            rules,
            junk,
            bridge_label_folders,
            &self.sync_meta(account),
        )
        .map(drop)
    }
    // Folder discovery fixes provider and Sent roles for the round. Cache
    // only those fields, not credentials or any transactional message state.
    pub(crate) fn sync_meta(&self, account: &str) -> AccountMeta {
        self.account_meta(&mut WriteBatchCtx::default(), account).clone()
    }
    pub(crate) fn merge_synced(
        &self,
        account: &str,
        remote: &str,
        patch: &Value,
        rules: &[Value],
        bridge_label_folders: &std::collections::HashSet<String>,
        meta: &AccountMeta,
    ) -> Result<String> {
        self.retrying(|| self.merge_remote_once(account, remote, patch, rules, None, bridge_label_folders, meta))
    }
    pub(crate) fn merge_incoming_synced(
        &self,
        account: &str,
        remote: &str,
        patch: &Value,
        rules: &[Value],
        junk: Option<&str>,
        bridge_label_folders: &std::collections::HashSet<String>,
        meta: &AccountMeta,
    ) -> Result<String> {
        self.retrying(|| self.merge_remote_once(account, remote, patch, rules, Some(junk), bridge_label_folders, meta))
    }
    fn merge_remote_once(
        &self,
        account: &str,
        remote: &str,
        patch: &Value,
        rules: &[Value],
        junk: Option<Option<&str>>,
        bridge_label_folders: &std::collections::HashSet<String>,
        meta: &AccountMeta,
    ) -> Result<String> {
        let rk = key(&["remote", account, remote]);
        let tx = self.tx();
        // Lock account (shared), active rename (shared), and readiness (shared) first,
        // then resolve `rk` optimistically and lock `record(Mail, id)` BEFORE `remote`,
        // matching remove_remote_once, ack_with_folder_outcome, settle and prune_one.
        let config = tx
            .get_for_update(key(&["account", account]), false)?
            .map(|b| self.unpack(&b))
            .transpose()?
            .unwrap_or_default();
        let migration = self.active_rename(&tx, account)?;
        // Hold a shared readiness lock through commit so the seeder cannot
        // publish completion and drain the retry queue before this write lands.
        let ready = key(&["settings", "focused-correspondents-done"]);
        let seeded = tx.get_for_update(ready, false)?.is_some();
        let mapping = tx.get(&rk)?;
        let (id, old, marker_note) = match mapping {
            Some(ptr) => {
                let id = String::from_utf8(ptr)?;
                let prelocked = tx.get_for_update(Self::record_key(account, "Mail", &id), true)?;
                let old = prelocked.map(|b| self.unpack(&b)).transpose()?;
                // Lock `recheck` BEFORE `remote` to preserve the global lock order:
                // record(Mail) -> pending/recheck -> remote.
                let marker = key(&["recheck", account, &id]);
                let marker_note = if old.as_ref().is_some_and(|p| p["remote"] == remote) {
                    tx.get_for_update(&marker, true)?
                        .map(|b| self.unpack(&b))
                        .transpose()?
                } else {
                    None
                };
                #[cfg(test)]
                {
                    let hook = self.remote_hook.lock().unwrap_or_else(|e| e.into_inner()).take();
                    if let Some(hook) = hook {
                        hook();
                    }
                }
                if tx.get_for_update(&rk, true)?.as_deref() != Some(id.as_bytes()) {
                    return Err(Box::new(RemoteChanged));
                }
                (id, old, marker_note)
            }
            None => {
                if tx.get_for_update(&rk, true)?.is_some() {
                    return Err(Box::new(RemoteChanged));
                }
                // Brand-new message: a fresh UUIDv4 cannot be held by any other
                // transaction, so locking it after `rk` cannot form a cycle.
                let new_id = uid();
                let old = tx
                    .get_for_update(Self::record_key(account, "Mail", &new_id), true)?
                    .map(|b| self.unpack(&b))
                    .transpose()?;
                (new_id, old, None)
            }
        };
        let dirty = old.is_some() && tx.get(key(&["dirty", account, &id]))?.is_some();
        if let Some(previous) = old.as_ref().filter(|_| dirty) {
            // Its conversation never changes, so it is taken even now.
            let conversation = &patch["conversationId"];
            if conversation.as_str().is_some_and(|c| !c.is_empty()) && previous["conversationId"] != *conversation {
                let mut msg = previous.clone();
                msg["conversationId"] = conversation.clone();
                self.write_mail(&tx, account, &id, Some(previous), &msg)?;
                self.commit(tx)?;
            }
            return Ok(id);
        }
        // Only clear `recheck` when the patch carries complete authoritative
        // server state (folder, isRead, flagged, categories, and
        // inferenceClassification when Outlook classification matters), so
        // partial Graph incremental delta patches that omit unchanged fields
        // cannot leave refused local flags, categories, or tabs stuck.
        let marker = key(&["recheck", account, &id]);
        let patch_folder = val(patch, "/folder");
        let old_folder = old.as_ref().map(|p| val(p, "/folder")).unwrap_or_default();
        let effective_folder = if !patch_folder.is_empty() {
            &patch_folder
        } else {
            &old_folder
        };
        let need_tab = val(&config, "/provider") == "outlook"
            && (marker_note.as_ref().is_some_and(|n| n["classify"] == true)
                || is_inbox_folder(&config, effective_folder));
        let has_tab = patch["inferenceClassification"]
            .as_str()
            .and_then(crate::focused::normalize)
            .is_some();
        let complete_state = !patch_folder.is_empty()
            && patch["isRead"].is_boolean()
            && patch["flagged"].is_boolean()
            && patch["categories"].is_array()
            && (!need_tab || has_tab);
        let clear_recheck = complete_state && marker_note.is_some();
        const PROTON_DRAFT_CACHED_FIELDS: &[&str] = &[
            "body",
            "html",
            "pictureHtml",
            "attachments",
            "attachmentsSkipped",
            "protonRefused",
            "protonSignature",
            "authHeaders",
            "authResults",
            "spamFlag",
            "exchangeScl",
            "pathHints",
            "policyEvidenceVersion",
        ];
        let invalidate_proton_draft =
            patch["protonBody"] == true && old.as_ref().is_some_and(|m| m["isDraft"] == true);
        if migration.is_none() {
            if let (Some(previous), Some(changes)) = (&old, patch.as_object()) {
                let drops_draft_cache = invalidate_proton_draft
                    && PROTON_DRAFT_CACHED_FIELDS
                        .iter()
                        .any(|field| !changes.contains_key(*field) && previous.get(*field).is_some());
                let clears_junk_override = previous.get("notJunkOverride").is_some()
                    && is_junk_folder_in_config(&config, effective_folder);
                if !drops_draft_cache
                    && !clears_junk_override
                    && changes.iter().all(|(k, v)| {
                        matches!(
                            k.as_str(),
                            "localCategories" | "localEdit" | "pendingPurge" | "notJunkOverride"
                        ) || previous.get(k) == Some(v)
                            || (k == "id" && v == remote)
                    })
                {
                    if clear_recheck {
                        tx.delete(&marker)?;
                        self.commit(tx)?;
                    }
                    return Ok(id);
                }
            }
        }
        let mut msg = old.clone().unwrap_or_else(|| json!({}));
        let patch_obj = patch.as_object().ok_or("Malformed provider message")?;
        for (k, v) in patch_obj {
            if matches!(
                k.as_str(),
                "localCategories" | "localEdit" | "pendingPurge" | "notJunkOverride"
            ) {
                continue;
            }
            if k == "inferenceClassification" {
                if let Some(tab) = v.as_str().and_then(crate::focused::normalize) {
                    msg[k] = json!(tab);
                }
                continue;
            }
            msg[k] = v.clone();
        }
        // A remote change to the binary IMAP/Proton flag supersedes local
        // dates. An unchanged bit leaves local completion and dates intact.
        if !patch["flag"].is_object() && patch["flagged"].is_boolean()
            && old.as_ref().is_some_and(|previous| previous["flagged"] != patch["flagged"]) {
            msg["flag"] = json!({"flagStatus":if patch["flagged"] == true {"flagged"} else {"notFlagged"}});
        }
        // Snapshots do not tell us which drafts were edited or sent since the last cursor.
        if invalidate_proton_draft {
            for field in PROTON_DRAFT_CACHED_FIELDS {
                if !patch_obj.contains_key(*field) {
                    msg.as_object_mut().unwrap().remove(*field);
                }
            }
        }
        if patch_obj.contains_key("categories") && msg["categories"].is_array() {
            let mut merged = crate::categories::names_of(&msg);
            if let Some(previous) = &old {
                let provider = meta.provider.as_deref().unwrap_or_default();
                for local in crate::categories::names_of(previous) {
                    let preserve = match provider {
                        "proton" => !bridge_label_folders.iter().any(|id| crate::categories::same_name(id, &local)),
                        "imap" => patch["localCategories"] == true
                            || crate::provider::mime::category_flag_checked(&local).is_none(),
                        _ => false,
                    };
                    if preserve && !merged.iter().any(|c| crate::categories::same_name(c, &local)) {
                        merged.push(local);
                    }
                }
            }
            msg["categories"] = json!(merged);
        }
        msg["id"] = json!(id);
        msg["remote"] = json!(remote);
        if old.as_ref().is_some_and(|v| v["folder"] != msg["folder"]) {
            tx.delete(Self::record_key(account, "wake", &id))?;
            msg.as_object_mut().unwrap().remove("wakeAt");
            msg.as_object_mut().unwrap().remove("wokeAt");
        }
        if is_junk_folder_in_config(&config, &val(&msg, "/folder")) {
            if let Some(fields) = msg.as_object_mut() {
                fields.remove("notJunkOverride");
            }
        }
        let mut ctx = WriteBatchCtx::default();
        ctx.accounts.insert(account.to_owned(), meta.clone());
        if old.is_none() {
            if msg["inferenceClassification"].is_null()
                && matches!(
                    self.account_meta(&mut ctx, account).provider.as_deref(),
                    Some("imap" | "proton" | "proton-native")
                )
            {
                if seeded {
                    let sender = crate::focused::sender_address(&msg);
                    let ov = self.sender_override_tx(&tx, account, &sender)?;
                    let corr = self.is_correspondent_tx(&tx, account, &sender)?;
                    msg["inferenceClassification"] = json!(crate::focused::classify_imap(&msg, ov.as_deref(), corr));
                } else {
                    tx.put(key(&["focused-reindex", account, &id]), b"")?;
                }
            }
            let arrived = msg.clone();
            let matched = crate::rules::matched_rules_in(&config, rules, &arrived);
            let mut actions: Vec<Value> = crate::rules::changes_of(&matched);
            crate::rules::mark_all_ran(&matched, &mut msg);
            if let Some(folder) = junk {
                let senders: crate::junk::Senders = match tx.get_for_update(key(&["junk-senders", account]), false)? {
                    Some(raw) => serde_json::from_value(self.unpack(&raw)?)?,
                    None => Default::default(),
                };
                // A message Bareed already moved to Junk once, back in the
                // inbox (by a server rule, say), stays where it is.
                let mark = self.junk_filtered_key(account, &msg);
                let legacy = self.legacy_junk_filtered_key(account, &crate::junk::legacy_identity(&msg));
                let before = tx.get_for_update(&mark, true)?.is_some()
                    || tx.get_for_update(&legacy, true)?.is_some();
                let contact = senders.policy.contacts
                    && self
                        .is_contact(account, crate::junk::RawSender::from_message(&msg).as_raw())?;
                let (filtered, moved) =
                    crate::junk::filter_incoming(actions, &msg, &senders, folder, before, contact);
                actions = filtered;
                if moved {
                    tx.put(&mark, Utc::now().timestamp().to_be_bytes())?;
                }
            }
            for action in actions {
                self.apply_with(&tx, account, &id, &mut msg, &action, &mut ctx)?;
            }
        }
        let renamed = self.rename_synced_item(&tx, account, &id, &mut msg, migration.as_ref(), Some(&mut ctx))?;
        if !renamed && old.as_ref() == Some(&msg) {
            if clear_recheck {
                tx.delete(&marker)?;
                self.commit(tx)?;
            }
            return Ok(id);
        }
        if clear_recheck {
            tx.delete(&marker)?;
        }
        self.write_mail_with(&tx, account, &id, old.as_ref(), &msg, &mut ctx)?;
        self.flush_batch_ctx(&tx, &mut ctx)?;
        tx.put(&rk, id.as_bytes())?;
        self.commit(tx)?;
        Ok(id)
    }
    pub fn bridge_keys(&self, account: &str, folder: &str, validity: &Value, ids: &[Value]) -> Result<Value> {
        let mut keys = json!({});
        for id in ids {
            let uid = id.to_string();
            if let Some(raw) = self.db.get(key(&["bridge-uid",account,folder,&uid]))? {
                let cached = self.unpack(&raw)?;
                if cached["validity"] == *validity {
                    keys[uid] = cached["digest"].clone();
                }
            }
        }
        Ok(keys)
    }
    pub fn bridge_page(&self, account: &str, folder: &str, event: &Value, generation: &str) -> Result<()> {
        let tx = self.tx();
        for (uid, digest) in event["keys"].as_object().ok_or("Missing Bridge label keys")? {
            let tag = self.keyed_tag(b"bridge",digest.as_str().ok_or("Missing Bridge digest")?);
            tx.put(key(&["bridge-uid",account,folder,uid]),
                self.pack(&json!({"validity":event["validity"],"digest":digest,"generation":generation})))?;
            tx.put(key(&["bridge-member",account,folder,&tag]),b"")?;
        }
        tx.commit()?;
        Ok(())
    }
    // Only a complete label traversal can retire old UID mappings. A
    // disconnect leaves the cache usable for the next top-down rebuild.
    pub fn finish_bridge_label(&self, account: &str, folder: &str, generation: &str) -> Result<()> {
        let mut tx = self.tx();
        for (i, row) in self.rows(key(&["bridge-uid", account, folder])).enumerate() {
            let (k, value) = row?;
            if self.unpack(&value)?["generation"] != generation {
                tx.delete(k)?;
            }
            if i % 512 == 511 {
                tx.commit()?;
                tx = self.tx();
            }
        }
        tx.commit()?;
        Ok(())
    }
    pub fn bridge_categories(&self, account: &str, folders: &std::collections::HashSet<String>, digest: &str) -> Result<Value> {
        let mut labels = vec![];
        let tag = self.keyed_tag(b"bridge",digest);
        for folder in folders {
            if self.db.get(key(&["bridge-member",account,folder,&tag]))?.is_some() {
                labels.push(folder);
            }
        }
        labels.sort();
        Ok(json!(labels))
    }
    // Snapshot membership is keyed by the same brief pointer as the list
    // index. A hit avoids decrypting both brief and body during pruning.
    // Flush a bounded batch before advancing any provider continuation.
    pub fn mark_seen(&self, account: &str, scope: &str, ids: &[String]) -> Result<()> {
        if ids.is_empty() { return Ok(()); }
        let prefix = key(&["sync-seen", account, scope]);
        self.retrying(|| {
            let tx = self.tx();
            for id in ids {
                tx.put([prefix.as_slice(), &key(&["brief", account, id])].concat(), b"")?;
            }
            tx.commit()?;
            Ok(())
        })
    }
    // A successful MOVE can precede the provider's first page, or land
    // behind a saved Graph continuation. Publish proof with the receipt,
    // atomically with dropping dirty, even for immutable remote IDs.
    fn move_mark_for(provider: &str, account: &str, msg: &Value, id: &str) -> Vec<u8> {
        let scope = if provider == "proton-native" {
            "proton"
        } else {
            msg["folder"].as_str().unwrap_or_default()
        };
        [key(&["sync-seen", account, scope]), key(&["brief", account, id])].concat()
    }
    fn move_mark(&self, account: &str, msg: &Value, id: &str) -> Vec<u8> {
        Self::move_mark_for(
            self.sync_meta(account).provider.as_deref().unwrap_or_default(),
            account,
            msg,
            id,
        )
    }
    pub fn clear_seen(&self, account: &str, scope: &str) -> Result<()> {
        self.reset_sync_index("sync-seen", account, scope)
    }
    pub fn clear_bridge_members(&self, account: &str, folder: &str) -> Result<()> {
        self.reset_sync_index("bridge-member", account, folder)
    }
    fn reset_sync_index(&self, family: &str, account: &str, scope: &str) -> Result<()> {
        let mut rows = self.rows(key(&[family, account, scope]));
        loop {
            // Retry only the uncommitted batch, preserving bounded memory.
            let batch = rows.by_ref().take(512).collect::<std::result::Result<Vec<_>, _>>()?;
            if batch.is_empty() {
                return Ok(());
            }
            self.retrying(|| {
                let tx = self.tx();
                for (k, _) in &batch {
                    tx.delete(k)?;
                }
                tx.commit()?;
                Ok(())
            })?;
        }
    }
    pub fn prune(&self, account: &str, folder: &str, seen: &std::collections::HashSet<String>) -> Result<()> {
        self.prune_list(account, folder, None, seen)
    }
    pub fn prune_snapshot(&self, account: &str, folder: &str, scope: &str) -> Result<()> {
        self.prune_list(account, folder, Some(key(&["sync-seen", account, scope])), &Default::default())
    }
    fn prune_list(&self, account: &str, folder: &str, marks: Option<Vec<u8>>,
        seen: &std::collections::HashSet<String>) -> Result<()> {
        for hit in self.rows(key(&["list", account, folder])) {
            let pointer = hit?.1;
            let mark = marks.as_ref().map(|prefix| [prefix.as_slice(), &pointer].concat());
            if let Some(k) = &mark {
                if self.db.get(k)?.is_some() {
                    continue;
                }
            }
            let Some(bytes) = self.db.get(pointer)? else {
                continue;
            };
            let brief = self.unpack(&bytes)?;
            // All Mail also indexes messages owned by other folders.
            if brief["folder"].as_str().is_some_and(|owner| owner != folder) {
                continue;
            }
            let id = val(&brief, "/id");
            self.retrying(|| self.prune_one(account, folder, seen, &id, mark.as_deref()))?;
        }
        Ok(())
    }
    /// Forgets one message of `folder` the provider no longer lists.
    fn prune_one(&self, account: &str, folder: &str, seen: &std::collections::HashSet<String>, id: &str, mark: Option<&[u8]>) -> Result<()> {
        let tx = self.tx();
        let mk = Self::record_key(account, "Mail", id);
        let Some(row) = tx.get_for_update(&mk, true)? else {
            return Ok(());
        };
        // An acknowledgement may have committed after the list lookup.
        if let Some(k) = mark {
            if tx.get(k)?.is_some() {
                return Ok(());
            }
        }
        let msg = self.unpack(&row)?;
        let remote = val(&msg, "/remote");
        if remote.is_empty() || seen.contains(&remote) || msg["folder"] != folder {
            return Ok(());
        }
        // As in remove_remote: settled by the queue.
        if self.held_for_queue(&tx, account, id, &remote)? {
            return self.commit(tx);
        }
        let rk = key(&["remote", account, &remote]);
        if tx.get_for_update(&rk, true)?.as_deref() == Some(id.as_bytes()) {
            tx.delete(rk)?;
        }
        self.unlist(&tx, account, id, &msg)?;
        for k in self.refby_keys(account, id, &msg) {
            tx.delete(k)?;
        }
        tx.delete(mk)?;
        tx.queue_bimi_delete_stamp(account, id);
        tx.delete(Self::record_key(account, "wake", id))?;
        tx.delete(key(&["brief", account, id]))?;
        tx.delete(key(&["focused-reindex", account, id]))?;
        tx.delete(key(&["body-reindex", account, id]))?;
        self.drop_file_text(&tx, account, id)?;
        self.commit(tx)
    }
    pub fn checkpoint_send(&self, account: &str, id: &str, remote: &str) -> Result<()> {
        self.retrying(|| self.checkpoint_send_once(account, id, remote, "serverSchedule"))
    }
    /// How far a send has come, on disk before the provider goes on: that the
    /// message leaves next, or a draft it made on the server that has to be
    /// removed if the send fails.
    pub fn checkpoint_step(&self, account: &str, id: &str, event: &Value) -> Result<()> {
        self.retrying(|| {
            let tx = self.synced_tx();
            let k = Self::record_key(account, "drafts", id);
            let mut d = self.unpack(&tx.get_for_update(&k, true)?.ok_or(crate::i18n::tr(STALE_DRAFT))?)?;
            if d["delivery"] != "sending" {
                return Err(crate::i18n::tr(STALE_DRAFT).into());
            }
            let made = val(event, "/serverDraft");
            let gone = val(event, "/serverDraftRemoved");
            let mut left: Vec<String> = d["serverDrafts"].as_array().into_iter().flatten()
                .filter_map(Value::as_str).filter(|x| *x != made && *x != gone).map(str::to_owned).collect();
            if event["handover"] == true {
                // The draft it goes from may be the sent message: hands off.
                d["handover"] = json!(true);
                // Outlook keeps that draft's ID in Sent: how it is found there.
                if !made.is_empty() {
                    d["sentAs"] = json!(made);
                }
            } else if !made.is_empty() {
                left.push(made);
            }
            d["serverDrafts"] = json!(left);
            let tag_made = val(event, "/serverDraftTag");
            let tag_gone = val(event, "/serverDraftTagRemoved");
            if !tag_made.is_empty() || !tag_gone.is_empty() {
                let mut tags: Vec<String> = d["serverDraftTags"].as_array().into_iter().flatten()
                    .filter_map(Value::as_str).filter(|x| *x != tag_made && *x != tag_gone).map(str::to_owned).collect();
                if !tag_made.is_empty() {
                    tags.push(tag_made);
                }
                d["serverDraftTags"] = json!(tags);
            }
            tx.put(k, self.pack(&d))?;
            self.commit(tx)
        })
    }
    pub fn checkpoint_proton(&self, account: &str, id: &str, remote: &str) -> Result<()> {
        self.retrying(|| self.checkpoint_send_once(account, id, remote, "protonDraft"))
    }
    fn checkpoint_send_once(
        &self,
        account: &str,
        id: &str,
        remote: &str,
        field: &str,
    ) -> Result<()> {
        let tx = self.tx();
        let k = Self::record_key(account, "drafts", id);
        let mut d = self.unpack(&tx.get_for_update(&k, true)?.ok_or(crate::i18n::tr(STALE_DRAFT))?)?;
        if d["delivery"] != "sending" || remote.is_empty() {
            return Err(crate::i18n::tr(STALE_DRAFT).into());
        }
        d[field] = json!(remote);
        tx.put(k, self.pack(&d))?;
        self.commit(tx)
    }
    pub fn timer_draft(&self, account: &str, id: &str, item: &Value) -> Result<Option<Value>> {
        if let Some(bytes) = self.db.get(Self::record_key(account, "drafts", id))? {
            let d = self.unpack(&bytes)?;
            if d["revision"] == item["revision"]
                && d["delivery"].is_null()
                && (crate::timed::checking(&d)
                    || ((d["sendAt"].is_i64() || crate::timed::outbox_waiting(&d))
                        && d.get("retryAt").unwrap_or(&d["sendAt"]) == &item["at"]))
            {
                return Ok(Some(d));
            }
        }
        self.discard_timer(account, "outbox", item)?;
        Ok(None)
    }
    /// Discard only the exact timer we observed, preserving concurrent edits.
    pub fn discard_timer(&self, account: &str, kind: &str, item: &Value) -> Result<()> {
        self.retrying(|| self.discard_timer_once(account, kind, item))
    }
    fn discard_timer_once(&self, account: &str, kind: &str, item: &Value) -> Result<()> {
        let tx = self.tx();
        let k = Self::record_key(account, kind, &val(item, "/id"));
        if let Some(bytes) = tx.get_for_update(&k, true)? {
            if self.unpack(&bytes)? == *item {
                tx.delete(k)?;
            }
        }
        self.commit(tx)
    }
    fn index_send(&self, tx: &Tx, account: &str, id: &str, draft: &Value, claimed: bool) -> Result<()> {
        let k = Self::record_key(account, "outbox", id);
        let checking = crate::timed::checking(draft);
        Self::mark_outbox(tx, account, id, Some(draft))?;
        Self::mark_undo_pending(tx, account, id, (!claimed).then_some(draft))?;
        if !claimed && (draft["sendAt"].is_number() || checking || crate::timed::outbox_waiting(draft)) {
            let at = if checking {
                json!(0)
            } else {
                draft.get("retryAt").unwrap_or(&draft["sendAt"]).clone()
            };
            tx.put(
                k,
                self.pack(&json!({"id":id,"at":at,"revision":draft["revision"]})),
            )?;
        } else {
            tx.delete(k)?;
        }
        Ok(())
    }
    /// Keeps the Outbox count's index in step with a draft: marked while the
    /// draft waits in the Outbox or failed there, cleared otherwise.
    fn mark_outbox(tx: &Tx, account: &str, id: &str, draft: Option<&Value>) -> Result<()> {
        let k = Self::record_key(account, "outboxed", id);
        if draft.is_some_and(|d| d["outbox"] == true) {
            tx.put(k, b"1")?;
        } else {
            tx.delete(k)?;
        }
        Ok(())
    }
    /// Keeps the Undo Send pending index in step with a draft so startup
    /// recovery and exit/account-removal checks find messages in the delay
    /// window without scanning every draft.
    fn mark_undo_pending(tx: &Tx, account: &str, id: &str, draft: Option<&Value>) -> Result<()> {
        let k = Self::record_key(account, "undo-pending", id);
        if draft.is_some_and(|d| d["undoSend"] == true && d["delivery"].is_null()) {
            tx.put(k, b"1")?;
        } else {
            tx.delete(k)?;
        }
        Ok(())
    }
    /// Returns every message currently waiting in an Undo Send delay across all
    /// accounts (used on startup to restore the Undo banner after a restart).
    pub fn pending_undo_sends(&self) -> Result<Vec<Value>> {
        let mut out = Vec::new();
        let mut account_ids: Vec<String> = self
            .accounts()?
            .into_iter()
            .map(|a| a.id)
            .collect();
        if !account_ids.iter().any(|id| id == "sample") {
            account_ids.push("sample".to_owned());
        }
        for account in account_ids {
            let prefix = key(&["record", &account, "undo-pending"]);
            for row in self.rows(prefix.clone()) {
                let (k, _) = row?;
                let Some(id_bytes) = k.get(prefix.len() + 4..) else { continue };
                let Ok(id) = std::str::from_utf8(id_bytes) else { continue };
                let Ok(Some(d)) = self.record_if_present(&account, "drafts", id) else { continue };
                if d["undoSend"] != true || !d["delivery"].is_null() {
                    continue;
                }
                let Some(until) = d["undoSendUntil"].as_i64().or_else(|| d["sendAt"].as_i64()) else {
                    continue;
                };
                out.push(json!({
                    "undoSend": true,
                    "account": account,
                    "id": id,
                    "revision": d["revision"],
                    "until": until,
                    "subject": val(&d, "/subject"),
                    "scheduledAt": d["undoScheduledAt"],
                }));
            }
        }
        out.sort_by_key(|v| v["until"].as_i64().unwrap_or(i64::MAX));
        Ok(out)
    }
    /// Atomically cancels a pending Undo Send draft before it is claimed for
    /// delivery, returning `(restored_draft, restored_scheduled_at)` or `None`
    /// if the message was already claimed, sent, or modified.
    pub fn cancel_undo_send(
        &self,
        account: &str,
        id: &str,
        expected_rev: Option<u64>,
    ) -> Result<Option<(Value, Option<i64>)>> {
        self.retrying(|| {
            let tx = self.tx();
            let k = Self::record_key(account, "drafts", id);
            let Some(bytes) = tx.get_for_update(&k, true)? else {
                return Ok(None);
            };
            let mut d = self.unpack(&bytes)?;
            if d["undoSend"] != true || !d["delivery"].is_null() {
                return Ok(None);
            }
            if let Some(exp) = expected_rev {
                if d["revision"].as_u64() != Some(exp) {
                    return Ok(None);
                }
            }
            let restored_schedule = d["undoScheduledAt"].as_i64();
            crate::timed::clear_schedule(&mut d);
            let next_rev = d["revision"].as_u64().unwrap_or(0).saturating_add(1);
            d["revision"] = json!(next_rev);
            d["updated"] = json!(chrono::Utc::now().timestamp_micros());
            self.index_send(&tx, account, id, &d, false)?;
            tx.put(k, self.pack(&d))?;
            self.commit(tx)?;
            self.changed("drafts");
            Ok(Some((d, restored_schedule)))
        })
    }
    /// How many messages are in an account's Outbox.
    pub fn outbox_count(&self, account: &str) -> usize {
        self.rows(key(&["record", account, "outboxed"])).filter(|r| r.is_ok()).count()
    }
    /// Messages marked "may have been sent" that have since shown up in Sent
    /// went after all: they leave Drafts and the Outbox. Matched by
    /// Message-ID, by the server's own ID for the message (Outlook, Proton),
    /// or, for Outlook's direct sends, which get an ID of the server's, by
    /// subject and recipients. Returns how many were settled.
    pub fn settle_uncertain(&self, account: &str) -> Result<usize> {
        let prefix = key(&["record", account, "uncertain"]);
        // The rest of each key is the draft's ID, length first (see `key`).
        let ids: Vec<String> = self.rows(prefix.clone()).filter_map(|r| r.ok())
            .filter_map(|(k, _)| String::from_utf8(k.get(prefix.len() + 4..)?.to_vec()).ok())
            .collect();
        if ids.is_empty() {
            return Ok(0);
        }
        let config = self.config(account)?;
        let outlook = config["provider"] == "outlook";
        let sent: Vec<String> = config["folders"].as_array().into_iter().flatten()
            .filter(|f| matches!(val(f, "/role").to_ascii_lowercase().as_str(), "sent" | "sentitems"))
            .map(|f| val(f, "/id")).filter(|f| !f.is_empty()).collect();
        let mut waiting = vec![];
        for id in ids {
            let Some(d) = self.record_if_present(account, "drafts", &id)? else {
                #[cfg(test)]
                if let Some(hook) = BEFORE_PRUNE_STALE_UNCERTAIN.take() {
                    hook();
                }
                self.prune_stale_uncertain(account, &id)?;
                continue;
            };
            if !Self::is_uncertain_draft(&d) {
                #[cfg(test)]
                if let Some(hook) = BEFORE_PRUNE_STALE_UNCERTAIN.take() {
                    hook();
                }
                self.prune_stale_uncertain(account, &id)?;
                continue;
            }
            waiting.push((id, d));
        }
        if waiting.is_empty() {
            return Ok(0);
        }
        // Only bound the Sent scan by timestamp when every waiting draft has a
        // reliable positive `sendStartedAt`. If any draft lacks one (e.g. crash
        // recovery without `sendStartedAt`), keep `since = 0` so older exact
        // `sentAs`/`messageId`/`protonDraft` matches within the 500-message cap
        // are never skipped.
        let since = if waiting
            .iter()
            .all(|(_, d)| d["sendStartedAt"].as_i64().is_some_and(|t| t > 0))
        {
            let earliest = waiting
                .iter()
                .filter_map(|(_, d)| d["sendStartedAt"].as_i64().filter(|&t| t > 0))
                .min()
                .unwrap_or(0);
            // A message can't be dated much before Bareed started sending it.
            earliest.saturating_sub(2 * 3600).saturating_mul(1_000_000)
        } else {
            0
        };
        let mut settled = 0;
        for folder in sent {
            let mut unpinned = 0usize;
            for row in self.rows(key(&["list", account, &folder])) {
                if unpinned >= 500 || waiting.is_empty() {
                    break;
                }
                let Some(brief) = self.db.get(row?.1)? else { continue };
                let brief = self.unpack(&brief)?;
                let mid = val(&brief, "/id");
                let Some(msg) = self.mail_record(account, &mid)? else { continue };
                let received = received_micros(&msg);
                // Pinned messages sort above every unpinned message regardless
                // of date, so pass over them instead of stopping the scan.
                let pinned = msg["pinned"] == true || brief["pinned"] == true;
                if !pinned {
                    unpinned += 1;
                    if !msg["wokeAt"].is_i64() && since > 0 && received != 0 && received < since {
                        break;
                    }
                }
                let sent_id = {
                    let remote = val(&msg, "/remote");
                    if remote.is_empty() { mid.clone() } else { remote }
                };
                if self.db.get(Self::record_key(account, "settled-sent", &sent_id))?.is_some() {
                    continue;
                }
                // Check all uncertain candidates for an exact identity match first;
                // only if no candidate matches by exact identity, consider Outlook
                // heuristic matches.
                let mut exact_matched = false;
                while let Some(i) = waiting.iter().position(|(_, d)| exact_sent_copy_of(d, &mid, &msg)) {
                    exact_matched = true;
                    let (id, expected) = waiting.remove(i);
                    #[cfg(test)]
                    if let Some(hook) = BEFORE_DROP_UNCERTAIN.take() {
                        hook();
                    }
                    if self.drop_uncertain(account, &id, &expected, &sent_id)? {
                        settled += 1;
                        // One Sent copy can settle at most one uncertain draft.
                        break;
                    }
                }
                if !exact_matched && outlook {
                    while let Some(i) = waiting
                        .iter()
                        .position(|(_, d)| outlook_heuristic_sent_copy_of(d, &msg, received))
                    {
                        let (id, expected) = waiting.remove(i);
                        #[cfg(test)]
                        if let Some(hook) = BEFORE_DROP_UNCERTAIN.take() {
                            hook();
                        }
                        if self.drop_uncertain(account, &id, &expected, &sent_id)? {
                            settled += 1;
                            // One Sent copy can settle at most one uncertain draft.
                            break;
                        }
                    }
                }
            }
        }
        Ok(settled)
    }
    /// Bareed saved this Sent copy itself (`imap::append_sent`); the server
    /// may still add its own, and then Bareed's goes (`sent_copies`).
    pub fn remember_sent_copy(&self, account: &str, copy: &Value, now: i64) -> Result<()> {
        let mut copy = copy.clone();
        copy["at"] = json!(now);
        self.db.put(Self::sent_copy_key(account, &copy), self.pack(&copy))?;
        Ok(())
    }
    /// Bareed's own Sent copies still to compare with the server's. Those
    /// older than two days are let go: by then the server would have saved one.
    pub fn sent_copies(&self, account: &str, now: i64) -> Result<Vec<Value>> {
        let mut copies = vec![];
        for row in self.rows(key(&["record", account, "sentcopy"])) {
            let (k, v) = row?;
            let copy = self.unpack(&v)?;
            if copy["at"].as_i64().is_none_or(|at| now - at > 2 * 86400) {
                self.db.delete(k)?;
            } else {
                copies.push(copy);
            }
        }
        Ok(copies)
    }
    pub fn forget_sent_copy(&self, account: &str, copy: &Value) -> Result<()> {
        self.db.delete(Self::sent_copy_key(account, copy))?;
        Ok(())
    }
    fn sent_copy_key(account: &str, copy: &Value) -> Vec<u8> {
        let id = format!("{}:{}:{}", copy["validity"], copy["uid"], val(copy, "/folder"));
        Self::record_key(account, "sentcopy", &id)
    }
    fn is_uncertain_draft(d: &Value) -> bool {
        d["uncertainAt"].is_i64()
            && d["deliveryNote"].is_string()
            && !d["delivery"].is_string()
            && d["deliveryNeverSent"] != true
    }
    /// Removes a stale `"uncertain"` index entry only after re-reading the draft
    /// under a transaction lock and confirming it is still absent or no longer uncertain.
    fn prune_stale_uncertain(&self, account: &str, id: &str) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            let k = Self::record_key(account, "drafts", id);
            let stale = match tx.get_for_update(&k, true)? {
                None => true,
                Some(bytes) => !Self::is_uncertain_draft(&self.unpack(&bytes)?),
            };
            if stale {
                tx.delete(Self::record_key(account, "uncertain", id))?;
                self.commit(tx)?;
            }
            Ok(())
        })
    }
    #[cfg(test)]
    pub(crate) fn test_seed_uncertain_index(&self, account: &str, id: &str) {
        self.db.put(Self::record_key(account, "uncertain", id), b"1").unwrap();
    }
    #[cfg(test)]
    pub(crate) fn test_has_uncertain_index(&self, account: &str, id: &str) -> bool {
        self.db.get(Self::record_key(account, "uncertain", id)).unwrap().is_some()
    }
    fn drop_uncertain(&self, account: &str, id: &str, expected: &Value, sent_id: &str) -> Result<bool> {
        self.retrying(|| {
            let tx = self.tx();
            let settled_key = Self::record_key(account, "settled-sent", sent_id);
            if tx.get_for_update(&settled_key, true)?.is_some() {
                return Ok(false);
            }
            let k = Self::record_key(account, "drafts", id);
            let Some(bytes) = tx.get_for_update(&k, true)? else {
                tx.delete(Self::record_key(account, "uncertain", id))?;
                self.commit(tx)?;
                return Ok(false);
            };
            let d = self.unpack(&bytes)?;
            if !Self::is_uncertain_draft(&d) {
                tx.delete(Self::record_key(account, "uncertain", id))?;
                self.commit(tx)?;
                return Ok(false);
            }
            // Refuse to delete if the draft was edited or retried since the snapshot
            // that matched this Sent copy.
            let same_snapshot = d["revision"] == expected["revision"]
                && d["updated"] == expected["updated"]
                && d["uncertainAt"] == expected["uncertainAt"]
                && d["matchUntil"] == expected["matchUntil"]
                && d["delivery"] == expected["delivery"]
                && d["sendStartedAt"] == expected["sendStartedAt"]
                && d["messageId"] == expected["messageId"]
                && d["sentAs"] == expected["sentAs"]
                && d["protonDraft"] == expected["protonDraft"];
            if !same_snapshot {
                return Ok(false);
            }
            tx.put(&settled_key, b"1")?;
            tx.delete(Self::record_key(account, "uncertain", id))?;
            tx.delete(k)?;
            self.drop_copies(&tx, account, id)?;
            tx.delete(Self::record_key(account, "outbox", id))?;
            Self::mark_outbox(&tx, account, id, None)?;
            Self::mark_undo_pending(&tx, account, id, None)?;
            self.commit(tx)?;
            self.changed("drafts");
            Ok(true)
        })
    }
    /// How many messages are being sent right now.
    pub fn sending_count(&self, account: &str) -> usize {
        self.rows(key(&["record", account, "submitting"])).filter(|r| r.is_ok()).count()
    }
    /// Marks that a server-accepted send is still saving its Sent copy.
    /// Dropped automatically when saving finishes or fails.
    pub fn begin_saving_sent(&self) -> SavingSentGuard<'_> {
        self.saving_sent.fetch_add(1, Ordering::AcqRel);
        SavingSentGuard(self)
    }
    /// How many accepted sends are currently saving their Sent copy.
    pub fn saving_sent_count(&self) -> usize {
        self.saving_sent.load(Ordering::Acquire)
    }
    /// How many messages would stay behind if Bareed closed now: those in
    /// the Outbox, those being sent, and those waiting in the Undo Send delay.
    pub fn unsent_count(&self, account: &str) -> usize {
        let ids = |kind: &str| -> std::collections::HashSet<Vec<u8>> {
            let prefix = key(&["record", account, kind]);
            self.rows(prefix.clone()).filter_map(|r| r.ok()).map(|(k, _)| k[prefix.len()..].to_vec()).collect()
        };
        let mut all = ids("outboxed");
        all.extend(ids("submitting"));
        all.extend(ids("undo-pending"));
        all.len()
    }
    /// The connection is back: messages waiting in the Outbox, and scheduled
    /// ones whose time came meanwhile, are due now instead of at the end of
    /// their backoff. Their attempt count stays.
    pub fn wake_outbox(&self, account: &str, now: i64) -> Result<usize> {
        let mut woke = 0;
        for item in self.due(account, "outbox", i64::MAX)? {
            if item["at"].as_i64().is_none_or(|at| at <= now) {
                continue;
            }
            let id = val(&item, "/id");
            let done = self.retrying(|| {
                let tx = self.tx();
                let k = Self::record_key(account, "drafts", &id);
                let Some(bytes) = tx.get_for_update(&k, true)? else { return Ok(false) };
                let mut d = self.unpack(&bytes)?;
                if d["undoSend"] == true
                    || !(crate::timed::outbox_waiting(&d) || crate::timed::overdue(&d, now))
                    || d["revision"] != item["revision"]
                {
                    return Ok(false);
                }
                d["retryAt"] = json!(now);
                self.index_send(&tx, account, &id, &d, false)?;
                tx.put(k, self.pack(&d))?;
                self.commit(tx)?;
                Ok(true)
            })?;
            woke += usize::from(done);
        }
        Ok(woke)
    }
    pub fn due(&self, account: &str, kind: &str, now: i64) -> Result<Vec<Value>> {
        let mut due = vec![];
        for row in self.rows(key(&["record", account, kind])) {
            let v = self.unpack(&row?.1)?;
            if v["at"].as_i64().is_some_and(|t| t <= now) {
                due.push(v);
            }
        }
        Ok(due)
    }
    pub fn expire_schedule(&self, account: &str, id: &str, revision: &Value) -> Result<()> {
        self.retrying(|| self.expire_schedule_once(account, id, revision))
    }
    fn expire_schedule_once(&self, account: &str, id: &str, revision: &Value) -> Result<()> {
        let tx = self.tx();
        let k = Self::record_key(account, "drafts", id);
        let d = self.unpack(&tx.get_for_update(&k, true)?.ok_or(crate::i18n::tr(STALE_DRAFT))?)?;
        if d["revision"] != *revision || !d["serverSchedule"].is_string() {
            return Err(crate::i18n::tr(STALE_DRAFT).into());
        }
        tx.delete(k)?;
        self.drop_copies(&tx, account, id)?;
        tx.delete(Self::record_key(account, "outbox", id))?;
        Self::mark_outbox(&tx, account, id, None)?;
        Self::mark_undo_pending(&tx, account, id, None)?;
        self.commit(tx)
    }
    /// Returns the encrypted per-account map of pinned Proton recipient keys
    /// (`normalized email -> PinEntry`), loading both current and legacy formats.
    pub fn proton_key_pins(
        &self,
        account: &str,
    ) -> Result<std::collections::BTreeMap<String, crate::proton_keys::PinEntry>> {
        let Some(bytes) = self.db.get(key(&["proton-key-pins", account]))? else {
            return Ok(std::collections::BTreeMap::new());
        };
        let v = self.unpack(&bytes)?;
        Ok(crate::proton_keys::parse_pin_table(&v))
    }

    #[cfg(test)]
    pub(crate) fn raw_value_for_test(&self, parts: &[&str]) -> Option<Vec<u8>> {
        self.db.get(key(parts)).ok().flatten()
    }

    #[cfg(test)]
    pub(crate) fn save_raw_proton_pins_for_test(&self, account: &str, v: &Value) -> Result<()> {
        let tx = self.tx();
        tx.put(key(&["proton-key-pins", account]), self.pack(v))?;
        self.commit(tx)
    }

    /// Checks observed Proton recipient keys against this account's encrypted
    /// pin table and atomically persists first-seen, narrowed, or accepted pins.
    pub fn check_and_save_proton_key_pins(
        &self,
        account: &str,
        observed: &std::collections::BTreeMap<String, Vec<String>>,
        accepted: &std::collections::BTreeMap<String, Vec<String>>,
    ) -> Result<crate::proton_keys::PinDecision> {
        self.retrying(|| {
            let tx = self.tx();
            let k = key(&["proton-key-pins", account]);
            let mut pinned = match tx.get_for_update(&k, true)? {
                Some(bytes) => crate::proton_keys::parse_pin_table(&self.unpack(&bytes)?),
                None => std::collections::BTreeMap::new(),
            };
            let decision = crate::proton_keys::compare_pins(&pinned, observed, accepted);
            if let crate::proton_keys::PinDecision::Proceed { ref updates } = decision {
                if !updates.is_empty() {
                    for (email, entry) in updates {
                        pinned.insert(email.clone(), entry.clone());
                    }
                    tx.put(&k, self.pack(&json!(pinned)))?;
                    self.commit(tx)?;
                }
            }
            Ok(decision)
        })
    }

    /// Settles a draft once its submission ends. A lock conflict is retried.
    pub fn finish_send(&self, account: &str, id: &str, result: &str, sent: Value) -> Result<()> {
        #[cfg(test)]
        if REFUSE_SEND_RESULTS.get() {
            return Err("disk full".into());
        }
        self.retrying(|| self.finish_send_once(account, id, result, sent.clone()))
    }
    fn finish_send_once(&self, account: &str, id: &str, result: &str, mut sent: Value) -> Result<()> {
        let tx = self.tx();
        let k = Self::record_key(account, "drafts", id);
        let Some(bytes) = tx.get_for_update(&k, true)? else {
            return Ok(());
        };
        let mut draft = self.unpack(&bytes)?;
        if draft["delivery"] != "sending" {
            return Ok(());
        }
        draft.as_object_mut().unwrap().remove("handover");
        tx.delete(Self::record_key(account, "submitting", id))?;
        let recover = result == "recover" || (result == "uncertain" && draft["serverSchedule"].is_string());
        if result == "retry" || recover {
            draft.as_object_mut().unwrap().remove("delivery");
            if recover {
                draft["recovering"] = json!(true);
            } else {
                // A send that could not reach the server waits in the Outbox.
                if sent["outbox"] == true {
                    draft["outbox"] = json!(true);
                }
                if draft["outbox"] == true {
                    draft["outboxReason"] = sent["error"].clone();
                }
                let attempt = draft["attempt"].as_u64().unwrap_or(0).min(6);
                draft["attempt"] = json!(attempt + 1);
                draft["retryAt"] = json!(sent["now"].as_i64().ok_or("Missing retry time")? + (60_i64 << attempt));
            }
            self.index_send(&tx, account, id, &draft, false)?;
            tx.put(k, self.pack(&draft))?;
            return self.commit(tx);
        }
        if result == "scheduled" {
            draft.as_object_mut().unwrap().remove("delivery");
            draft["serverSchedule"] = sent["remote"].clone();
            self.index_send(&tx, account, id, &draft, false)?;
            tx.put(k, self.pack(&draft))?;
            return self.commit(tx);
        }
        for field in ["sendAt", "serverSchedule", "retryAt", "attempt", "delivery"] {
            draft.as_object_mut().unwrap().remove(field);
        }
        tx.delete(Self::record_key(account, "outbox", id))?;
        draft.as_object_mut().unwrap().remove("outboxReason");
        if sent["outbox"] == true && matches!(result, "permanent" | "uncertain") {
            draft["outbox"] = json!(true);
        }
        Self::mark_outbox(&tx, account, id, (result != "ok").then_some(&draft))?;
        Self::mark_undo_pending(&tx, account, id, None)?;
        match result {
            "ok" => {
                tx.delete(k)?;
                self.drop_copies(&tx, account, id)?;
                if account == "sample" || sent["folder"] == "Sent" {
                    sent["id"] = json!(id);
                    self.write_mail(&tx, account, id, None, &sent)?;
                }
            }
            "permanent" => {
                draft["deliveryNote"] = sent["error"].clone();
                if sent["neverSent"] == true {
                    draft["deliveryNeverSent"] = json!(true);
                } else {
                    draft.as_object_mut().unwrap().remove("deliveryNeverSent");
                }
                if sent["protonKeyChanges"].is_array() {
                    draft["protonKeyChanges"] = sent["protonKeyChanges"].clone();
                } else {
                    draft.as_object_mut().unwrap().remove("protonKeyChanges");
                }
                tx.put(k, self.pack(&draft))?;
            }
            "uncertain" => {
                draft["deliveryNote"] = json!("May have been sent. Check Sent before resending.");
                draft.as_object_mut().unwrap().remove("deliveryNeverSent");
                // Sync looks for it in Sent from now on (`settle_uncertain`).
                // Keep `uncertainAt = now` so post-recovery Retry gating
                // (`now - uncertainAt >= 86400`) never enables unconfirmed
                // resends before Sent reconciliation runs after a multi-day
                // restart; store the bounded Outlook heuristic ceiling in
                // `matchUntil` instead.
                const RECOVERY_UNCERTAIN_BOUND_SECS: i64 = 300;
                let now = sent["now"].as_i64().unwrap_or_else(|| Utc::now().timestamp());
                let recovered = sent["recovered"] == true;
                let started = draft["sendStartedAt"].as_i64().filter(|&t| t > 0);
                if recovered {
                    match started {
                        Some(s) => {
                            draft["matchUntil"] =
                                json!(s.saturating_add(RECOVERY_UNCERTAIN_BOUND_SECS).min(now));
                        }
                        None => {
                            draft.as_object_mut().unwrap().remove("matchUntil");
                        }
                    }
                } else {
                    if draft["sendStartedAt"].is_null() && now > 0 {
                        draft["sendStartedAt"] = json!(now);
                    }
                    draft.as_object_mut().unwrap().remove("matchUntil");
                }
                draft["uncertainAt"] = json!(now);
                let keeps = sent["serverSent"]
                    .as_bool()
                    .unwrap_or_else(|| self.config(account).is_ok_and(|c| server_keeps_sent(&c)));
                if keeps {
                    draft["serverSent"] = json!(true);
                } else {
                    draft.as_object_mut().unwrap().remove("serverSent");
                }
                tx.put(Self::record_key(account, "uncertain", id), b"1")?;
                tx.put(k, self.pack(&draft))?;
            }
            _ => tx.put(k, self.pack(&draft))?,
        }
        self.commit(tx)
    }
}

#[cfg(test)]
mod outlook_html_tests {
    use super::*;

    #[test]
    fn sender_limit_preserves_old_grants_and_allows_revocation() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        s.db.put(key(&["account","a"]),s.pack(&json!({}))).unwrap();
        let list:Vec<_>=(0..1024).map(|i|format!("{i}@test")).collect();
        s.db.put(key(&["pictures","a"]),s.pack(&json!(list))).unwrap();
        let err = s.pictures_allowed("a", "new@test", true).unwrap_err();
        assert!(err.is::<PictureLimitReached>(), "expected PictureLimitReached, got {err:?}");
        let held = s.db.transaction();
        held.get_for_update(key(&["account","a"]), true).unwrap();
        held.get_for_update(key(&["pictures","a"]), true).unwrap();
        assert!(s.pictures_allowed("a"," 1@TEST ",false).unwrap());
        drop(held);
        assert!(s.picture_permission("missing","1@test",Some(true)).is_err());
        assert!(!s.picture_permission("a"," 1@TEST ",Some(false)).unwrap());
        assert!(!s.pictures_allowed("a","1@test",false).unwrap());
        assert!(s.is_picture_blocked("a","1@Test").unwrap());
        assert!(!s.is_picture_blocked("a","2@test").unwrap());
        assert!(s.pictures_allowed("a","new@test",true).unwrap());
    }
    #[test]
    fn outlook_accounts_resync_once_for_picture_sources() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let outlook = store
            .connect_account(json!({"provider":"outlook","clientId":"5182090e-0573-4349-9975-bb5106527f51",
                "email":"me@outlook.com","homeId":"u.t","folders":[],"oauth":{"refreshToken":"r"}}))
            .unwrap();
        let imap = store
            .connect_account(json!({"email":"a@b.test","provider":"imap","imapHost":"i.b.test","smtpHost":"s.b.test",
                "imapPort":993,"smtpPort":465,"imapTls":"TLS","smtpTls":"TLS","username":"a","password":"p","folders":[]}))
            .unwrap();
        for account in [&outlook, &imap] {
            store.set_cursor(account, "inbox", &json!("https://cursor")).unwrap();
        }
        // The older formatted-mail migration already ran.
        store.db.put(key(&["settings","outlook-html-bodies"]), b"1").unwrap();
        store.db.delete(key(&["settings", "outlook-picture-bodies"])).unwrap();
        drop(store);
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(store.cursors(&outlook).unwrap(), json!({}), "Outlook mail is fetched again");
        assert_eq!(store.cursors(&imap).unwrap(), json!({"inbox":"https://cursor"}));
        assert!(store.needs_picture_sync(&imap).unwrap());
        store.pictures_synced(&imap).unwrap();
        // Only once: later checkpoints survive reopening.
        store.set_cursor(&outlook, "inbox", &json!("https://next")).unwrap();
        drop(store);
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(store.cursors(&outlook).unwrap(), json!({"inbox":"https://next"}));
        assert!(!store.needs_picture_sync(&imap).unwrap());
    }
}

#[cfg(test)]
mod conversation_write_tests {
    use super::*;

    fn mail(own: &str, parent: &str, hour: u32) -> Value {
        json!({"folder":"Inbox","subject":"Trip","isRead":false,"categories":[],"from":{"emailAddress":{"address":"a@x.test"}},
            "body":{"content":"Hi"},"receivedDateTime":format!("2026-12-10T{hour:02}:00:00Z"),
            "internetMessageId":own,"inReplyTo":parent,"references":parent})
    }

    #[test]
    fn mail_pair_locks_match_folder_job_order_for_unequal_id_lengths() {
        for (id, other) in [("10", "2"), ("2", "10"), ("10", "11"), ("11", "10")] {
            let mk = Store::record_key("a", "Mail", id);
            let dest = Store::record_key("a", "Mail", other);
            let mut expected = [mk.clone(), dest.clone()];
            expected.sort();
            let mut acquired = Vec::new();
            let (ours, theirs) = Store::lock_mail_pair("a", &mk, Some(other.to_owned()), |key| {
                acquired.push(key.to_vec());
                Ok::<_, std::convert::Infallible>(key.to_vec())
            }).unwrap();
            assert_eq!(acquired, expected);
            assert_eq!(ours, mk);
            assert_eq!(theirs, Some((other.to_owned(), dest)));
        }
    }

    #[test]
    fn imap_archive_ack_rebinds_dangling_all_mail_mapping_and_keeps_later_edit() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.merge_remote("a", "in", &mail("<trip@x>", "", 10), &[]).unwrap();
        let id = store.remote_id("a", "in").unwrap().unwrap();
        store.bind_remote("a", "all", "missing").unwrap();
        store.mail_action("a", &id, json!({"type":"move","value":"All","archiveAll":true})).unwrap();
        store.mail_action("a", &id, json!({"type":"flag"})).unwrap();
        let pending = store.pending("a").unwrap();
        assert!(store.ack("a", &id, &pending[0].0, "all").unwrap());
        assert_eq!(store.remote_id("a", "all").unwrap().as_ref(), Some(&id));
        assert!(store.remote_id("a", "in").unwrap().is_none());
        let row = store.record("a", "Mail", &id).unwrap();
        assert_eq!(row["remote"], "all");
        assert_eq!(row["folder"], "All");
        assert_eq!(row["flagged"], true);
        assert_eq!(store.pending("a").unwrap(), pending[1..]);
        assert!(store.ack("a", &id, &pending[1].0, "all").unwrap());
        for family in ["pending", "pending-message", "dirty"] {
            assert!(!store.has_keys(family, "a"));
        }
    }

    #[test]
    fn imap_archive_ack_contends_in_encoded_mail_order() {
        check_mail_pair_contention(true);
    }

    #[test]
    fn imap_archive_settle_contends_in_encoded_mail_order() {
        check_mail_pair_contention(false);
    }

    fn check_mail_pair_contention(ack: bool) {
        for (id, dest) in [("2", "10"), ("10", "2")] {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(dir.path()).unwrap();
            for (owner, remote, folder) in [(id, "in", "Inbox"), (dest, "all", "All")] {
                let mut m = mail("<trip@x>", "", 10);
                m["remote"] = json!(remote);
                m["folder"] = json!(folder);
                store.ingest("a", owner, m, &[]).unwrap();
                store.bind_remote("a", remote, owner).unwrap();
            }
            let receipt = if ack {
                store.mail_action("a", id, json!({"type":"move","value":"All","archiveAll":true})).unwrap();
                Some(store.pending("a").unwrap()[0].0.clone())
            } else {
                store.recheck("a", id).unwrap();
                None
            };
            let short = Store::record_key("a", "Mail", "2");
            let long = Store::record_key("a", "Mail", "10");
            let tx = store.tx();
            tx.get_for_update(&short, true).unwrap();
            std::thread::scope(|scope| {
                let (signal, waiting) = std::sync::mpsc::channel();
                let s = &store;
                let worker = scope.spawn(move || {
                    BEFORE_MAIL_LOCK.set(Some((short, signal)));
                    match receipt {
                        Some(k) => s.ack("a", id, &k, "all").unwrap(),
                        None => s.settle("a", id, &json!({"folder":"All","remote":"all"})).unwrap(),
                    }
                });
                // At the request for "2", a raw-ID writer already holds "10".
                // Either transaction can be the victim, so check both results.
                waiting.recv_timeout(Duration::from_secs(10)).unwrap();
                let second = tx.get_for_update(&long, true);
                tx.commit().unwrap();
                assert!(worker.join().unwrap());
                assert!(second.is_ok(), "id={id}: {second:?}");
            });
            assert_eq!(store.deadlocks.load(Ordering::Relaxed), 0, "id={id}");
            let (survivor, retired) = if ack { (dest, id) } else { (id, dest) };
            assert!(store.record_if_present("a", "Mail", retired).unwrap().is_none());
            assert!(store.remote_id("a", "in").unwrap().is_none());
            assert_eq!(store.remote_id("a", "all").unwrap().as_deref(), Some(survivor));
            assert_eq!(store.record("a", "Mail", survivor).unwrap()["folder"], "All");
            assert!(store.pending("a").unwrap().is_empty());
            assert!(!store.has_keys("dirty", "a"));
        }
    }

    #[test]
    fn imap_archive_ack_rebinds_mismatched_all_mail_owner() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let mut m = mail("<trip@x>", "", 10);
        store.merge_remote("a", "in", &m, &[]).unwrap();
        m["folder"] = json!("All");
        store.merge_remote("a", "stale", &m, &[]).unwrap();
        let id = store.remote_id("a", "in").unwrap().unwrap();
        let other = store.remote_id("a", "stale").unwrap().unwrap();
        store.bind_remote("a", "all", &other).unwrap();
        store.mail_action("a", &id, json!({"type":"move","value":"All","archiveAll":true})).unwrap();
        let receipt = store.pending("a").unwrap()[0].0.clone();
        assert!(store.ack("a", &id, &receipt, "all").unwrap());
        assert_eq!(store.remote_id("a", "all").unwrap(), Some(id.clone()));
        assert_eq!(store.record("a", "Mail", &id).unwrap()["remote"], "all");
        assert!(store.record_if_present("a", "Mail", &other).unwrap().is_none());
        for remote in ["in", "stale"] {
            assert!(store.remote_id("a", remote).unwrap().is_none());
        }
        for family in ["pending", "pending-message", "dirty"] {
            assert!(!store.has_keys(family, "a"));
        }
    }

    #[test]
    fn imap_archive_ack_drops_orphan_receipt_without_retiring_destination() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let mut m = mail("<trip@x>", "", 10);
        store.merge_remote("a", "in", &m, &[]).unwrap();
        m["folder"] = json!("All");
        store.merge_remote("a", "all", &m, &[]).unwrap();
        let id = store.remote_id("a", "in").unwrap().unwrap();
        let dest = store.remote_id("a", "all").unwrap().unwrap();
        store.mail_action("a", &id, json!({"type":"move","value":"All","archiveAll":true})).unwrap();
        let receipt = store.pending("a").unwrap()[0].0.clone();
        store.db.delete(Store::record_key("a", "Mail", &id)).unwrap();
        assert!(store.ack("a", &id, &receipt, "all").unwrap());
        assert_eq!(store.remote_id("a", "all").unwrap(), Some(dest));
        for family in ["pending", "pending-message", "dirty"] {
            assert!(!store.has_keys(family, "a"));
        }
    }

    #[test]
    fn imap_archive_upgrades_pending_index_without_a_folder_job() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.save_config("a", &json!({"id":"a","provider":"imap"})).unwrap();
        let mut m = mail("<trip@x>", "", 10);
        store.merge_remote("a", "in", &m, &[]).unwrap();
        m["folder"] = json!("All");
        store.merge_remote("a", "all", &m, &[]).unwrap();
        let id = store.remote_id("a", "in").unwrap().unwrap();
        let dest = store.remote_id("a", "all").unwrap().unwrap();
        store.mail_action("a", &dest, json!({"type":"mark read"})).unwrap();
        store.forget_pending_index("a").unwrap();
        assert!(!store.has_keys("folder-job", "a"));
        drop(store);

        let store = Store::open(dir.path()).unwrap();
        store.mail_action("a", &id, json!({"type":"move","value":"All","archiveAll":true})).unwrap();
        let pending = store.pending("a").unwrap();
        // Leave the first edit unacknowledged, just like a transient STORE failure.
        store.ack_with_flags("a", &id, &pending[1].0, "all", &json!({"isRead":false})).unwrap();
        store.merge_remote("a", "all", &m, &[]).unwrap();
        assert_eq!(store.record("a", "Mail", &dest).unwrap()["isRead"], true);
        store.ack("a", &dest, &pending[0].0, "all").unwrap();
        assert!(!store.has_keys("dirty", "a"));
        assert!(!store.has_keys("pending-message", "a"));
        assert!(store.pending("a").unwrap().is_empty());
    }

    #[test]
    fn imap_archive_starred_rechecks_local_id_after_prune_or_relocation() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let action = json!({"type":"move","value":"All","archiveAll":true,"inbox":"Inbox"});
        let mut m = mail("<trip@x>", "", 10);
        store.merge_remote("a", "old", &m, &[]).unwrap();
        let picked = store.remote_id("a", "old").unwrap().unwrap();
        store.remove_remote("a", "Inbox", "old").unwrap();
        assert!(!store.archive_inbox_id("a", &picked, &action).unwrap());
        assert!(store.remote_id("a", "old").unwrap().is_none());
        assert!(store.pending("a").unwrap().is_empty());

        store.merge_remote("a", "new", &m, &[]).unwrap();
        let picked = store.remote_id("a", "new").unwrap().unwrap();
        m["folder"] = json!("Work");
        store.merge_remote("a", "new", &m, &[]).unwrap();
        assert!(!store.archive_inbox_id("a", &picked, &action).unwrap());
        assert!(store.pending("a").unwrap().is_empty());
        // A move back into Inbox changed the UID but kept the selected ID.
        store.mail_action("a", &picked, json!({"type":"move","value":"Inbox"})).unwrap();
        store.ack("a", &picked, &store.pending("a").unwrap()[0].0, "latest").unwrap();
        assert!(store.archive_inbox_id("a", &picked, &action).unwrap());
        assert!(store.remote_id("a", "new").unwrap().is_none());
        assert_eq!(store.record("a", "Mail", &picked).unwrap()["remote"], "latest");
        assert_eq!(store.pending("a").unwrap()[0].1["message"], picked);
    }

    #[test]
    fn imap_archive_inbox_copy_waits_for_account_removal() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.save_config("a", &json!({"id":"a","provider":"imap"})).unwrap();
        let (locked, ready) = std::sync::mpsc::channel();
        let (retry, blocked) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            let s = &store;
            let removal = scope.spawn(move || {
                REMOVAL_LOCKED.set(Some(Box::new(move || {
                    locked.send(()).unwrap();
                    // Hold the exclusive account lock through the first timeout.
                    blocked.recv_timeout(Duration::from_secs(10)).unwrap();
                })));
                s.remove_account("a").unwrap();
            });
            ready.recv_timeout(Duration::from_secs(10)).unwrap();
            let worker = scope.spawn(move || {
                ON_STORE_RETRY.set(Some(retry));
                let action = json!({"type":"move","value":"All","archiveAll":true,"inbox":"Inbox"});
                s.archive_inbox_copy("a", "late", &mail("<trip@x>", "", 10), &action).unwrap()
            });
            removal.join().unwrap();
            assert!(!worker.join().unwrap());
        });
        assert!(store.db.get(key(&["account", "a"])).unwrap().is_none());
        assert_eq!(store.all_keys_for_account("a"), 0);
    }

    #[test]
    fn imap_archive_inbox_copy_respects_active_rename_and_account_removal() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.save_config("a", &json!({"id":"a","provider":"imap"})).unwrap();
        store.save_category_rename_migration("a", &CategoryRenameMigration {
            old_id: "old".into(), old_name: "Old".into(), new_name: "New".into(),
            color: "preset0".into(), new_id: None, delete_attempted: false, restoring: false,
            remote_attempted: false, remote_created: false, remote_deleted: false,
            master_updated: true, messages_done: false, events_done: false,
            affected_messages: 0, cursor: None,
        }).unwrap();
        let mut label = mail("<trip@x>", "", 10);
        label["folder"] = json!("Work");
        label["categories"] = json!(["Old"]);
        let action = json!({"type":"move","value":"All","archiveAll":true,"inbox":"Inbox"});
        assert!(store.archive_inbox_copy("a", "in", &label, &action).unwrap());
        let id = store.remote_id("a", "in").unwrap().unwrap();
        assert_eq!(store.record("a", "Mail", &id).unwrap()["categories"], json!(["New"]));
        let pending = store.pending("a").unwrap();
        assert_eq!(pending.len(), 3);
        assert_eq!(pending[0].1["action"], action);
        assert_eq!(pending[1].1["action"], json!({"type":"uncategorize","value":"Old"}));
        assert_eq!(pending[2].1["action"], json!({"type":"categorize","value":"New"}));

        store.remove_account("a").unwrap();
        assert!(!store.archive_inbox_copy("a", "late", &label, &action).unwrap());
        assert_eq!(store.all_keys_for_account("a"), 0);
    }

    #[test]
    fn imap_archive_new_inbox_copy_has_its_own_edit_and_no_label_timer() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.save_config("a", &json!({"provider":"imap"})).unwrap();
        let mut label = mail("<trip@x>", "", 10);
        label["folder"] = json!("Work");
        label["wakeAt"] = json!(12345);
        label["wokeAt"] = json!(123);
        label["localEdit"] = json!("label-edit");
        let action = json!({"type":"move","value":"All","archiveAll":true,"inbox":"Inbox"});
        assert!(store.archive_inbox_copy("a", "in", &label, &action).unwrap());
        let id = store.remote_id("a", "in").unwrap().unwrap();
        let row = store.record("a", "Mail", &id).unwrap();
        assert_eq!(row["folder"], "All");
        assert!(row["wakeAt"].is_null() && row["wokeAt"].is_null());
        assert!(row["localEdit"].is_string());
        assert_ne!(row["localEdit"], label["localEdit"]);
    }

    #[test]
    fn imap_archive_replay_preserves_woke_at_from_last_mover() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let mut m = mail("<trip@x>", "", 10);
        store.merge_remote("a", "in", &m, &[]).unwrap();
        m["folder"] = json!("All");
        store.merge_remote("a", "all", &m, &[]).unwrap();
        let id = store.remote_id("a", "in").unwrap().unwrap();
        let dest = store.remote_id("a", "all").unwrap().unwrap();
        store.mail_action("a", &id, json!({"type":"move","value":"All","archiveAll":true})).unwrap();
        store.mail_action("a", &dest, json!({"type":"move","value":"Inbox"})).unwrap();
        store.mail_action("a", &dest, json!({"type":"snooze","inbox":"Inbox","value":"@snoozed","at":12345})).unwrap();
        store.mail_action("a", &dest, json!({"type":"wake","inbox":"Inbox","at":12345,"now":12346})).unwrap();
        store.ack("a", &id, &store.pending("a").unwrap()[0].0, "all").unwrap();
        let row = store.record("a", "Mail", &dest).unwrap();
        assert_eq!(row["folder"], "Inbox");
        assert_eq!(row["wokeAt"], 12346);
        assert!(row["wakeAt"].is_null());
        assert!(store.due("a", "wake", i64::MAX).unwrap().is_empty());
    }

    #[test]
    fn imap_archive_same_folder_moves_use_the_last_timer() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let mut m = mail("<trip@x>", "", 10);
        store.merge_remote("a", "in", &m, &[]).unwrap();
        m["folder"] = json!("All");
        store.merge_remote("a", "all", &m, &[]).unwrap();
        let id = store.remote_id("a", "in").unwrap().unwrap();
        let dest = store.remote_id("a", "all").unwrap().unwrap();
        store.mail_action("a", &id, json!({"type":"move","value":"All","archiveAll":true})).unwrap();
        for owner in [&id, &dest] {
            store.mail_action("a", owner, json!({"type":"move","value":"Inbox"})).unwrap();
        }
        for (owner, at) in [(&id, 12345), (&dest, 99999)] {
            store.mail_action("a", owner, json!({"type":"snooze","inbox":"Inbox","value":"@snoozed","at":at})).unwrap();
        }
        store.ack("a", &id, &store.pending("a").unwrap()[0].0, "all").unwrap();
        let row = store.record("a", "Mail", &dest).unwrap();
        assert_eq!(row["folder"], "@snoozed");
        assert_eq!(row["wakeAt"], 99999);
        assert_eq!(store.due("a", "wake", i64::MAX).unwrap(), [json!({"id":dest,"at":99999,"inbox":"Inbox"})]);
    }

    #[test]
    fn imap_archive_replay_preserves_destination_snooze() {
        check_archive_snooze(false, false);
    }

    #[test]
    fn imap_archive_replay_prefers_the_later_destination_snooze() {
        check_archive_snooze(true, false);
    }

    #[test]
    fn imap_archive_skipped_after_undo_keeps_destination_timer() {
        check_archive_snooze(false, true);
    }

    fn check_archive_snooze(snooze_source: bool, rearchive: bool) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.save_config("a", &json!({"provider":"imap"})).unwrap();
        let mut m = mail("<trip@x>", "", 10);
        store.merge_remote("a", "in", &m, &[]).unwrap();
        m["folder"] = json!("All");
        store.merge_remote("a", "all", &m, &[]).unwrap();
        let id = store.remote_id("a", "in").unwrap().unwrap();
        let dest = store.remote_id("a", "all").unwrap().unwrap();
        store.mail_action("a", &id, json!({"type":"move","value":"All","archiveAll":true})).unwrap();
        let receipt = store.pending("a").unwrap()[0].0.clone();
        let snooze = |owner: &str, at: i64| {
            store.mail_action("a", owner, json!({"type":"move","value":"Inbox"})).unwrap();
            store.mail_action("a", owner, json!({"type":"snooze","inbox":"Inbox","value":"@snoozed","at":at})).unwrap();
        };
        if snooze_source {
            snooze(&id, 12345);
        }
        if rearchive {
            store.mail_action("a", &id, json!({"type":"move","value":"Inbox"})).unwrap();
        }
        snooze(&dest, 99999);
        if rearchive {
            store.mail_action("a", &id, json!({"type":"move","value":"All","archiveAll":true,"inbox":"Inbox"})).unwrap();
        }
        store.ack("a", &id, &receipt, "all").unwrap();
        let survivor = store.record("a", "Mail", &dest).unwrap();
        assert_eq!(survivor["folder"], "@snoozed");
        assert_eq!(survivor["wakeAt"], 99999);
        assert!(store.due("a", "wake", 12345).unwrap().is_empty());
        assert_eq!(store.due("a", "wake", i64::MAX).unwrap(), [json!({"id":dest,"at":99999,"inbox":"Inbox"})]);
        store.mail_action("a", &dest, json!({"type":"wake","at":99999,"inbox":"Inbox","now":99999})).unwrap();
        assert_eq!(store.record("a", "Mail", &dest).unwrap()["folder"], "Inbox");
        assert!(store.due("a", "wake", i64::MAX).unwrap().is_empty());
    }

    #[test]
    fn imap_archive_retries_when_sync_installs_mapping_between_lookup_and_lock() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let mut m = mail("<trip@x>", "", 10);
        store.save_config("a", &json!({"provider":"imap"})).unwrap();
        let local = "local".repeat(7);
        assert!(crate::provider::mime::category_flag_checked(&local).is_none());
        m["categories"] = json!([local]);
        store.merge_remote("a", "in", &m, &[]).unwrap();
        let id = store.remote_id("a", "in").unwrap().unwrap();
        store.mail_action("a", &id, json!({"type":"move","value":"All","archiveAll":true})).unwrap();
        let receipt = store.pending("a").unwrap()[0].0.clone();
        let mut attempts = 0;
        store.ack_with("a", &id, &receipt, "all", None, None, &Value::Null, || {
            attempts += 1;
            if attempts == 1 {
                m["folder"] = json!("All");
                m["categories"] = json!(["Blue"]);
                store.merge_remote("a", "all", &m, &[]).unwrap();
            }
        }).unwrap();
        assert_eq!(attempts, 2);
        let survivor = store.remote_id("a", "all").unwrap().unwrap();
        assert_ne!(survivor, id);
        assert!(store.record_if_present("a", "Mail", &id).unwrap().is_none());
        assert!(store.pending("a").unwrap().is_empty());
        assert!(store.db.get(key(&["dirty", "a", &id])).unwrap().is_none());
        assert!(store.db.get(key(&["dirty", "a", &survivor])).unwrap().is_none());
        // This snapshot started before MOVE and did not list the new UID.
        store.prune_snapshot("a", "All", "All").unwrap();
        assert_eq!(store.remote_id("a", "all").unwrap().as_ref(), Some(&survivor));
        store.merge_remote("a", "all", &m, &[]).unwrap();
        assert_eq!(store.record("a", "Mail", &survivor).unwrap()["categories"], json!(["Blue", local]));
    }

    #[test]
    fn timer_writes_retry_when_their_records_are_locked() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let claimed = store.store_item("acct", "drafts", json!({}), true).unwrap();
        let pending = store.store_item("acct", "drafts", json!({"serverSchedule":"old","sendAt":100}), false).unwrap();
        let item = store.due("acct", "outbox", 100).unwrap().pop().unwrap();
        let to_expire = store.store_item("acct", "drafts", json!({"serverSchedule":"sent","sendAt":200}), false).unwrap();
        let tx = store.tx();
        for (kind, d) in [("drafts", &claimed), ("outbox", &pending), ("drafts", &to_expire)] {
            tx.get_for_update(Store::record_key("acct", kind, &val(d, "/id")), true).unwrap();
        }
        std::thread::scope(|scope| {
            scope.spawn(|| store.checkpoint_send("acct", &val(&claimed, "/id"), "new").unwrap());
            scope.spawn(|| store.discard_timer("acct", "outbox", &item).unwrap());
            scope.spawn(|| store.expire_schedule("acct", &val(&to_expire, "/id"), &to_expire["revision"]).unwrap());
            std::thread::sleep(Duration::from_millis(2600));
            drop(tx);
        });
        assert!(store.due("acct", "outbox", i64::MAX).unwrap().is_empty());
        assert_eq!(store.record("acct", "drafts", &val(&claimed, "/id")).unwrap()["serverSchedule"], "new");
        assert!(store.record("acct", "drafts", &val(&to_expire, "/id")).is_err());
    }

    #[test]
    fn a_bulk_change_waits_out_a_held_lock_and_writers_lock_records_in_key_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        for (id, own, parent, hour) in [("1", "<a@x>", "", 1), ("2", "<b@x>", "<a@x>", 2), ("3", "<c@x>", "<a@x>", 3)] {
            store.ingest("acct", id, mail(own, parent, hour), &[]).unwrap();
        }
        let row = store.conversations("acct", "Inbox", 0, "", &|| false).unwrap()[0].clone();
        let (held, release) = std::sync::mpsc::channel();
        std::thread::scope(|scope| {
            // Another writer holds message 2 past the store's lock timeout.
            scope.spawn(|| {
                let tx = store.tx();
                tx.get_for_update(Store::record_key("acct", "Mail", "2"), true).unwrap();
                held.send(()).unwrap();
                std::thread::sleep(Duration::from_millis(2600));
                drop(tx);
            });
            release.recv().unwrap();
            let action = json!({"type":"mark read"});
            let (covered, _) = store.conversation_action("acct", "Inbox", &row.conversation, &row.members, &action).unwrap();
            assert_eq!(covered, 3, "retried once the lock was free, not failed");
        });
        assert_eq!(store.conversation_counts("acct", "Inbox", &row.conversation).unwrap(), (3, 0));
        // Two bulk writers taking the same records in opposite orders both finish.
        let ids: Vec<String> = row.members.clone();
        let reversed: Vec<String> = ids.iter().rev().cloned().collect();
        std::thread::scope(|scope| {
            for (n, list) in [ids, reversed].into_iter().enumerate() {
                let store = &store;
                let tag = row.conversation.clone();
                scope.spawn(move || {
                    for i in 0..40 {
                        let kind = if (i + n) % 2 == 0 { "flag" } else { "unflag" };
                        store.conversation_action("acct", "Inbox", &tag, &list, &json!({"type":kind})).unwrap();
                    }
                });
            }
        });
        // Other errors are not retried.
        assert!(!transient(&*Box::<dyn std::error::Error>::from("Cannot authenticate cached record")));
    }

    #[test]
    fn the_index_migration_resumes_from_its_checkpoint_and_sets_aside_what_fails() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        for i in 0..9u32 {
            let parent = if i == 0 { String::new() } else { "<m0@x>".to_owned() };
            store.ingest("acct", &format!("{i}"), mail(&format!("<m{i}@x>"), &parent, i + 1), &[]).unwrap();
        }
        store.forget_conversation_index().unwrap();
        // A record that cannot be read, among the others.
        store.db.put(Store::record_key("acct", "Mail", "4"), b"not a record").unwrap();
        // The first run stops after two batches of two, as if the app closed.
        assert!(store.index_conversations_in(2, 2).unwrap());
        assert!(!store.conversations_ready().unwrap());
        assert!(store.db.get(key(&["settings", "conversation-index-at"])).unwrap().is_some(), "a checkpoint is kept");
        let indexed = |id: &str| store.db.get(Store::record_key("acct", "Mail", id)).unwrap().and_then(|v| store.unpack(&v).ok());
        assert!(indexed("0").unwrap()["conversation"].is_string() && indexed("3").unwrap()["conversation"].is_string());
        assert!(indexed("5").unwrap()["conversation"].is_null(), "not reached yet");
        // The next run resumes there; the bad record is set aside, the rest indexed.
        assert!(store.index_conversations_in(2, usize::MAX).unwrap());
        assert!(store.conversations_ready().unwrap());
        let row = store.conversations("acct", "Inbox", 0, "", &|| false).unwrap();
        assert_eq!(row.len(), 1);
        assert_eq!(row[0].count, 8, "each readable message counted once");
        assert!(store.db.get(key(&["reindex", "acct", "4"])).unwrap().is_some());
        // Once readable again, the next start indexes it.
        let tx = store.tx();
        store.write_mail(&tx, "acct", "4", None, &mail("<m4@x>", "<m0@x>", 5)).unwrap();
        tx.commit().unwrap();
        store.forget_one("acct", "4");
        assert!(store.index_conversations().unwrap());
        assert!(store.db.get(key(&["reindex", "acct", "4"])).unwrap().is_none());
        assert_eq!(store.conversations("acct", "Inbox", 0, "", &|| false).unwrap()[0].count, 9);
    }

    /// Every index entry naming message `id`, as (family, folder, tag).
    fn entries_of(store: &Store, account: &str, id: &str) -> Vec<(String, String, String)> {
        let mut out = vec![];
        for family in ["list", "thread", "conv", "members"] {
            for row in store.rows(key(&[family, account])) {
                let (k, _) = row.unwrap();
                let p: Vec<String> = split_key(&k).iter().map(|p| String::from_utf8_lossy(p).into_owned()).collect();
                let (folder, tag, named) = match family {
                    "list" => (p[2].clone(), String::new(), p[4].clone()),
                    "thread" => (p[2].clone(), p[4].clone(), p[5].clone()),
                    "conv" => (p[2].clone(), p[3].clone(), p[5].clone()),
                    _ => (p[5].clone(), p[2].clone(), p[4].clone()),
                };
                if named == id {
                    out.push((family.to_owned(), folder, tag));
                }
            }
        }
        out.sort();
        out
    }

    #[test]
    fn a_move_racing_a_merge_of_its_conversation_lists_the_message_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        for round in 0..150 {
            let account = format!("acct{round}");
            let account = account.as_str();
            // Two messages under <root@x>'s conversation, and a reply to <p@x>
            // filed under a conversation of its own until <p@x> arrives.
            store.ingest(account, "s1", mail("<s1@x>", "<root@x>", 1), &[]).unwrap();
            store.ingest(account, "s2", mail("<s2@x>", "<root@x>", 2), &[]).unwrap();
            store.ingest(account, "r", mail("<r@x>", "<p@x>", 4), &[]).unwrap();
            let barrier = std::sync::Barrier::new(2);
            std::thread::scope(|scope| {
                scope.spawn(|| {
                    barrier.wait();
                    // Sync stores <p@x>, merging the reply's conversation into the larger one.
                    store.merge_remote(account, "p", &mail("<p@x>", "<root@x>", 3), &[]).unwrap();
                });
                barrier.wait();
                store.mail_action(account, "r", json!({"type":"move","value":"Archive"})).unwrap();
            });
            let joined = store.grouped_as(account, "r").unwrap();
            let root = store.tag(&joined);
            assert_eq!(root, store.tag("h:root@x"), "round {round}: the reply joined the larger conversation");
            let expected: Vec<(String, String, String)> = [("conv", root.as_str()), ("list", ""), ("members", &root), ("thread", &root)]
                .iter()
                .map(|(f, t)| (f.to_string(), "Archive".to_owned(), t.to_string()))
                .collect();
            assert_eq!(entries_of(&store, account, "r"), expected, "round {round}: listed in exactly one folder");
            let mut stats = std::collections::BTreeMap::new();
            for row in store.rows(key(&["convstat", account])) {
                let (k, v) = row.unwrap();
                let p = split_key(&k);
                stats.insert(
                    (String::from_utf8_lossy(p[2]).into_owned(), String::from_utf8_lossy(p[3]).into_owned()),
                    counts(Some(v.to_vec())),
                );
            }
            let exact = std::collections::BTreeMap::from([(("Archive".to_owned(), root.clone()), (1, 1)), (("Inbox".to_owned(), root.clone()), (3, 3))]);
            assert_eq!(stats, exact, "round {round}: exact counters, none left under the merged-away conversation");
        }
    }

    #[test]
    fn multi_record_locks_corrupt_and_stale_child_merges_keep_convstat_consistent() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        s.save_config(
            "a",
            &json!({
                "id": "a",
                "email": "me@example.test",
                "provider": "imap",
                "folders": [{"id": "Inbox", "name": "Inbox", "role": "inbox"}]
            }),
        )
        .unwrap();
        let cat = s.create_category("a", "OldCat", "preset0", None).unwrap();

        // 1. Different-length IDs ("aa", "z", "bbb", "a") across set_conversation_ids,
        // conversation_action, reclassify_sender_in_inbox, category rename, index_focused, and index_search.
        for (id, remote, idx) in [("aa", "r-aa", 1), ("z", "r-z", 2), ("bbb", "r-bbb", 3), ("a", "r-a", 4)] {
            s.ingest(
                "a",
                id,
                json!({
                    "folder": "Inbox",
                    "remote": remote,
                    "subject": "Shared thread",
                    "from": {"emailAddress": {"name": "Alice", "address": "alice@example.test"}},
                    "receivedDateTime": format!("2026-03-0{idx}T10:00:00Z"),
                    "isRead": false,
                    "categories": ["OldCat"],
                    "body": {"content": "body"},
                    "internetMessageId": format!("<{id}@example.test>"),
                    "inReplyTo": if id == "aa" { "" } else { "<aa@example.test>" }
                }),
                &[],
            )
            .unwrap();
            s.bind_remote_for_test("a", remote, id).unwrap();
        }
        let changed = s
            .set_conversation_ids(
                "a",
                &[
                    json!({"id": "r-aa", "conversationId": "c1"}),
                    json!({"id": "r-z", "conversationId": "c1"}),
                    json!({"id": "r-bbb", "conversationId": "c1"}),
                    json!({"id": "r-a", "conversationId": "c1"}),
                ],
            )
            .unwrap();
        assert_eq!(changed, 4);
        let convs = s.conversations("a", "Inbox", 0, "", &|| false).unwrap();
        let c1_row = convs.iter().find(|c| c.count == 4).unwrap();
        let covered = s
            .conversation_action(
                "a",
                "Inbox",
                &c1_row.conversation,
                &["aa".into(), "z".into(), "bbb".into(), "a".into()],
                &json!({"type": "mark read"}),
            )
            .unwrap();
        assert_eq!(covered.0, 4);
        assert_eq!(
            s.reclassify_sender_in_inbox("a", "Inbox", "alice@example.test", "other", false).unwrap(),
            4
        );
        let (_, renamed_count) = s.rename_category("a", &cat.id, "NewCat", None, None).unwrap();
        assert_eq!(renamed_count, 4);
        s.index_focused().unwrap();
        s.simulate_v1_search_index().unwrap();
        s.index_search_in(4, &|| false).unwrap();
        assert!(s.search_v2_ready());

        // 2. Case A: corrupt woken child member recovers promoted thread key from brief/woke.
        let woke_at = chrono::DateTime::parse_from_rfc3339("2026-04-20T10:00:00Z")
            .unwrap()
            .timestamp_micros();
        for (id, mid, reply, ts, woke) in [
            ("r1", "<r1@t>", "", "2026-04-01T10:00:00Z", None),
            ("r2", "<r2@t>", "<r1@t>", "2026-04-02T10:00:00Z", None),
            ("r3", "<r3@t>", "<r2@t>", "2026-04-03T10:00:00Z", None),
            ("c_ok", "<c_ok@t>", "<missing-a@t>", "2026-04-04T10:00:00Z", None),
            ("c_woke", "<c_woke@t>", "<missing-a@t>", "2026-04-05T10:00:00Z", Some(woke_at)),
        ] {
            let mut m = json!({
                "folder": "Inbox",
                "subject": "Merge A",
                "from": {"emailAddress": {"name": "Bob", "address": "bob@example.test"}},
                "receivedDateTime": ts,
                "isRead": false,
                "categories": [],
                "body": {"content": id},
                "internetMessageId": mid,
                "inReplyTo": reply
            });
            if let Some(w) = woke {
                m["wokeAt"] = json!(w);
            }
            s.ingest("a", id, m, &[]).unwrap();
        }
        s.corrupt_mail_record_for_test("a", "c_woke").unwrap();
        let moved_before_a = s.moved.load(Ordering::Relaxed);
        s.ingest(
            "a",
            "p_a",
            json!({
                "folder": "Inbox",
                "subject": "Merge A",
                "from": {"emailAddress": {"name": "Bob", "address": "bob@example.test"}},
                "receivedDateTime": "2026-04-06T10:00:00Z",
                "isRead": false,
                "categories": [],
                "body": {"content": "parent A"},
                "internetMessageId": "<missing-a@t>",
                "inReplyTo": "<r3@t>"
            }),
            &[],
        )
        .unwrap();
        assert!(s.moved.load(Ordering::Relaxed) > moved_before_a, "Case A must merge");
        assert!(s.conversations("a", "Inbox", 0, "", &|| false).unwrap().iter().any(|c| c.count == 6));

        // 3. Case B (fresh account "b"): unrecoverable corrupt woken child defers BEFORE publishing
        // any alias — verify `moved` is unchanged, `alias_count == 0`, and convstat/conv/members match.
        let woke_b = chrono::DateTime::parse_from_rfc3339("2026-04-25T10:00:00Z")
            .unwrap()
            .timestamp_micros();
        for (id, mid, reply, ts, woke) in [
            ("rb1", "<rb1@t>", "", "2026-04-10T10:00:00Z", None),
            ("rb2", "<rb2@t>", "<rb1@t>", "2026-04-11T10:00:00Z", None),
            ("rb3", "<rb3@t>", "<rb2@t>", "2026-04-12T10:00:00Z", None),
            ("cb_ok", "<cb_ok@t>", "<missing-b@t>", "2026-04-13T10:00:00Z", None),
            ("cb_lost", "<cb_lost@t>", "<missing-b@t>", "2026-04-14T10:00:00Z", Some(woke_b)),
        ] {
            let mut m = json!({
                "folder": "Inbox",
                "subject": "Merge B",
                "from": {"emailAddress": {"name": "Bob", "address": "bob@example.test"}},
                "receivedDateTime": ts,
                "isRead": false,
                "categories": [],
                "body": {"content": id},
                "internetMessageId": mid,
                "inReplyTo": reply
            });
            if let Some(w) = woke {
                m["wokeAt"] = json!(w);
            }
            s.ingest("b", id, m, &[]).unwrap();
        }
        s.corrupt_mail_record_for_test("b", "cb_lost").unwrap();
        s.delete_woke_and_corrupt_brief_for_test("b", "cb_lost").unwrap();
        let moved_before_b = s.moved.load(Ordering::Relaxed);
        s.ingest(
            "b",
            "p_b",
            json!({
                "folder": "Inbox",
                "subject": "Merge B",
                "from": {"emailAddress": {"name": "Bob", "address": "bob@example.test"}},
                "receivedDateTime": "2026-04-15T10:00:00Z",
                "isRead": false,
                "categories": [],
                "body": {"content": "parent B"},
                "internetMessageId": "<missing-b@t>",
                "inReplyTo": "<rb3@t>"
            }),
            &[],
        )
        .unwrap();
        assert_eq!(
            s.moved.load(Ordering::Relaxed),
            moved_before_b,
            "Case B: unrecoverable child must defer merge (moved unchanged)"
        );
        assert_eq!(
            s.alias_count_for_test("b").unwrap(),
            0,
            "Case B: deferred merge must not publish an alias"
        );
        for (tag, stat, conv_n, mem_n) in s.conv_consistency_for_test("b", "Inbox").unwrap() {
            assert_eq!((stat as usize, conv_n, mem_n), (mem_n, mem_n, mem_n), "Case B tag {tag}");
        }

        // 4. Case B2 (stale Mail timestamp): Mail record has a stale `wokeAt` whose thread key
        // does not exist; when brief/woke are also gone, merge_conversation MUST NOT accept the
        // stale Mail timestamp and MUST defer without publishing an alias.
        let stale_woke = chrono::DateTime::parse_from_rfc3339("2026-06-01T10:00:00Z")
            .unwrap()
            .timestamp_micros();
        for (id, mid, reply, ts, woke) in [
            ("st1", "<st1@t>", "", "2026-04-10T10:00:00Z", None),
            ("st2", "<st2@t>", "<st1@t>", "2026-04-11T10:00:00Z", None),
            ("st3", "<st3@t>", "<st2@t>", "2026-04-12T10:00:00Z", None),
            ("st_ok", "<st_ok@t>", "<missing-st@t>", "2026-04-13T10:00:00Z", None),
            ("st_woke", "<st_woke@t>", "<missing-st@t>", "2026-04-14T10:00:00Z", Some(woke_b)),
        ] {
            let mut m = json!({
                "folder": "Inbox",
                "subject": "Merge Stale",
                "from": {"emailAddress": {"name": "Bob", "address": "bob@example.test"}},
                "receivedDateTime": ts,
                "isRead": false,
                "categories": [],
                "body": {"content": id},
                "internetMessageId": mid,
                "inReplyTo": reply
            });
            if let Some(w) = woke {
                m["wokeAt"] = json!(w);
            }
            s.ingest("stale", id, m, &[]).unwrap();
        }
        s.set_mail_woke_at_raw_for_test("stale", "st_woke", stale_woke).unwrap();
        s.delete_woke_and_corrupt_brief_for_test("stale", "st_woke").unwrap();
        let moved_before_st = s.moved.load(Ordering::Relaxed);
        s.ingest(
            "stale",
            "p_st",
            json!({
                "folder": "Inbox",
                "subject": "Merge Stale",
                "from": {"emailAddress": {"name": "Bob", "address": "bob@example.test"}},
                "receivedDateTime": "2026-04-15T10:00:00Z",
                "isRead": false,
                "categories": [],
                "body": {"content": "parent Stale"},
                "internetMessageId": "<missing-st@t>",
                "inReplyTo": "<st3@t>"
            }),
            &[],
        )
        .unwrap();
        assert_eq!(
            s.moved.load(Ordering::Relaxed),
            moved_before_st,
            "Case B2: stale Mail timestamp with no matching thread key must defer"
        );
        assert_eq!(
            s.alias_count_for_test("stale").unwrap(),
            0,
            "Case B2: deferred merge on stale timestamp must not publish an alias"
        );
        for (tag, stat, conv_n, mem_n) in s.conv_consistency_for_test("stale", "Inbox").unwrap() {
            assert_eq!((stat as usize, conv_n, mem_n), (mem_n, mem_n, mem_n), "Case B2 tag {tag}");
        }

        // 4b. Case B3 (malformed membership key with truncated tail): `split_key`
        // silently stops before truncated trailing bytes, so Phase 1 MUST verify
        // strict UTF-8 and byte-for-byte equality with the rebuilt key before
        // accepting the plan or publishing an alias.
        for (id, mid, reply, ts) in [
            ("mt1", "<mt1@t>", "", "2026-04-10T10:00:00Z"),
            ("mt2", "<mt2@t>", "<mt1@t>", "2026-04-11T10:00:00Z"),
            ("mt3", "<mt3@t>", "<mt2@t>", "2026-04-12T10:00:00Z"),
            ("mt_child", "<mt_child@t>", "<missing-mt@t>", "2026-04-13T10:00:00Z"),
        ] {
            s.ingest(
                "malformed",
                id,
                json!({
                    "folder": "Inbox",
                    "subject": "Malformed Tail",
                    "from": {"emailAddress": {"name": "Bob", "address": "bob@example.test"}},
                    "receivedDateTime": ts,
                    "isRead": false,
                    "categories": [],
                    "body": {"content": id},
                    "internetMessageId": mid,
                    "inReplyTo": reply
                }),
                &[],
            )
            .unwrap();
        }
        // Append a truncated tail `[0, 0, 0, 99, 0xaa]` to `mt_child`'s membership key.
        {
            let tx = s.tx();
            let prefix = key(&["members", "malformed"]);
            let child_key = s
                .tx_keys(&tx, prefix)
                .unwrap()
                .into_iter()
                .find(|k| split_key(k).get(4).is_some_and(|id| *id == b"mt_child"))
                .expect("mt_child membership key");
            let mut bad_key = child_key.to_vec();
            bad_key.extend_from_slice(&[0, 0, 0, 99, 0xaa]);
            tx.delete(child_key).unwrap();
            tx.put(bad_key, b"").unwrap();
            tx.commit().unwrap();
        }
        let stats_before_mt = s.conv_consistency_for_test("malformed", "Inbox").unwrap();
        let moved_before_mt = s.moved.load(Ordering::Relaxed);
        s.ingest(
            "malformed",
            "p_mt",
            json!({
                "folder": "Inbox",
                "subject": "Malformed Tail",
                "from": {"emailAddress": {"name": "Bob", "address": "bob@example.test"}},
                "receivedDateTime": "2026-04-15T10:00:00Z",
                "isRead": false,
                "categories": [],
                "body": {"content": "bridge"},
                "internetMessageId": "<missing-mt@t>",
                "inReplyTo": "<mt3@t>"
            }),
            &[],
        )
        .unwrap();
        assert_eq!(
            s.moved.load(Ordering::Relaxed),
            moved_before_mt,
            "Case B3: malformed membership key tail must defer merge (moved unchanged)"
        );
        assert_eq!(
            s.alias_count_for_test("malformed").unwrap(),
            0,
            "Case B3: malformed membership key tail must publish zero aliases"
        );
        let child_stat_before = stats_before_mt
            .iter()
            .find(|(_, stat, _, _)| *stat == 1)
            .expect("child convstat before");
        let stats_after_mt = s.conv_consistency_for_test("malformed", "Inbox").unwrap();
        let child_stat_after = stats_after_mt
            .iter()
            .find(|(tag, _, _, _)| tag == &child_stat_before.0)
            .expect("child convstat after");
        assert_eq!(
            child_stat_after.1, child_stat_before.1,
            "Case B3: child convstat counter must remain unchanged when merge defers"
        );

        // 5. Case C (corrupt refby skipped, readable refby merges) & Case D (deleted woken Mail recovers).
        let tmp_c = tempfile::tempdir().unwrap();
        let sc = Store::open(tmp_c.path()).unwrap();
        sc.ingest(
            "a",
            "ref_bad",
            json!({
                "folder": "Inbox",
                "subject": "RefBy Bad",
                "from": {"emailAddress": {"name": "Dana", "address": "dana@example.test"}},
                "receivedDateTime": "2026-04-21T10:00:00Z",
                "isRead": false,
                "categories": [],
                "body": {"content": "bad"},
                "internetMessageId": "<ref_bad@t>",
                "references": "<bad_root@t> <bridge_ref@t>"
            }),
            &[],
        )
        .unwrap();
        sc.ingest(
            "a",
            "ref_good",
            json!({
                "folder": "Inbox",
                "subject": "RefBy Good",
                "from": {"emailAddress": {"name": "Dana", "address": "dana@example.test"}},
                "receivedDateTime": "2026-04-22T10:00:00Z",
                "isRead": false,
                "categories": [],
                "body": {"content": "good"},
                "internetMessageId": "<ref_good@t>",
                "references": "<other_root@t> <bridge_ref@t>"
            }),
            &[],
        )
        .unwrap();
        sc.corrupt_mail_record_for_test("a", "ref_bad").unwrap();
        sc.ingest(
            "a",
            "bridge_msg",
            json!({
                "folder": "Inbox",
                "subject": "Bridge",
                "from": {"emailAddress": {"name": "Dana", "address": "dana@example.test"}},
                "receivedDateTime": "2026-04-23T10:00:00Z",
                "isRead": false,
                "categories": [],
                "body": {"content": "bridge"},
                "internetMessageId": "<bridge_ref@t>"
            }),
            &[],
        )
        .unwrap();
        let bridge_convs = sc.conversations("a", "Inbox", 0, "", &|| false).unwrap();
        let bridge_row = bridge_convs
            .iter()
            .find(|c| c.members.iter().any(|m| m == "bridge_msg"))
            .expect("bridging ingest must succeed");
        assert_eq!(bridge_row.count, 2);

        for (id, mid, reply, ts, woke) in [
            ("d1", "<d1@t>", "", "2026-05-01T10:00:00Z", None),
            ("d2", "<d2@t>", "<d1@t>", "2026-05-02T10:00:00Z", None),
            ("d3", "<d3@t>", "<d2@t>", "2026-05-03T10:00:00Z", None),
            ("d4", "<d4@t>", "<d3@t>", "2026-05-04T10:00:00Z", None),
            ("d_ok", "<d_ok@t>", "<missing-del@t>", "2026-05-04T12:00:00Z", None),
            ("dw_del", "<dw_del@t>", "<missing-del@t>", "2026-05-05T10:00:00Z", Some(woke_at)),
        ] {
            let mut m = json!({
                "folder": "Inbox",
                "subject": "Merge Deleted Woken",
                "from": {"emailAddress": {"name": "Eve", "address": "eve@example.test"}},
                "receivedDateTime": ts,
                "isRead": false,
                "categories": [],
                "body": {"content": id},
                "internetMessageId": mid,
                "inReplyTo": reply
            });
            if let Some(w) = woke {
                m["wokeAt"] = json!(w);
            }
            sc.ingest("a", id, m, &[]).unwrap();
        }
        sc.delete_mail_record_for_test("a", "dw_del").unwrap();
        let moved_before_d = sc.moved.load(Ordering::Relaxed);
        sc.ingest(
            "a",
            "d_bridge",
            json!({
                "folder": "Inbox",
                "subject": "Merge Deleted Woken",
                "from": {"emailAddress": {"name": "Eve", "address": "eve@example.test"}},
                "receivedDateTime": "2026-05-06T10:00:00Z",
                "isRead": false,
                "categories": [],
                "body": {"content": "bridge"},
                "internetMessageId": "<missing-del@t>",
                "inReplyTo": "<d4@t>"
            }),
            &[],
        )
        .unwrap();
        assert!(sc.moved.load(Ordering::Relaxed) > moved_before_d, "Case D must merge");
        for (tag, stat, conv_n, mem_n) in sc.conv_consistency_for_test("a", "Inbox").unwrap() {
            assert_eq!((stat as usize, conv_n, mem_n), (mem_n, mem_n, mem_n), "Case D tag {tag}");
        }
    }

    impl Store {
        /// Takes one message out of the conversation index, as a record
        /// written by Bareed 0.6.1 would be.
        fn forget_one(&self, account: &str, id: &str) {
            let k = Store::record_key(account, "Mail", id);
            let mut msg = self.unpack(&self.db.get(&k).unwrap().unwrap()).unwrap();
            let tx = self.tx();
            self.unlist(&tx, account, id, &msg).unwrap();
            msg.as_object_mut().unwrap().remove("conversation");
            tx.put(&k, self.pack(&msg)).unwrap();
            tx.commit().unwrap();
        }
    }
}

#[cfg(test)]
mod category_concurrency_tests {
    use super::*;

    #[test]
    fn reconnect_ack_and_meeting_retry_after_record_lock_timeout() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        let config = json!({"provider":"outlook","homeId":"test"});
        let a = s.connect_account(config.clone()).unwrap();
        s.ingest(&a, "m", json!({"folder":"Inbox","remote":"r"}), &[]).unwrap();
        s.mail_action(&a, "m", json!({"type":"mark read"})).unwrap();
        let k = s.pending(&a).unwrap().remove(0).0;
        let tx = s.tx();
        tx.get_for_update(key(&["account",&a]), true).unwrap();
        tx.get_for_update(Store::record_key(&a, "Mail", "m"), true).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| assert_eq!(s.connect_account(config).unwrap(), a));
            scope.spawn(|| s.ack(&a, "m", &k, "next").unwrap());
            scope.spawn(|| s.note_meeting(&a, "m", &json!({"id":"meeting"})).unwrap());
            std::thread::sleep(Duration::from_millis(2600));
            drop(tx);
        });
        let msg = s.record(&a, "Mail", "m").unwrap();
        assert_eq!(msg["remote"], "next");
        assert_eq!(msg["meeting"]["id"], "meeting");
        assert!(s.pending(&a).unwrap().is_empty());
    }

    #[test]
    fn rename_locks_conversation_counts_before_checking_queue_sequence() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        s.save_config("a", &json!({"provider":"outlook","id":"a"})).unwrap();
        s.create_category("a", "Old", "preset0", Some("c")).unwrap();
        s.ingest("a", "m", json!({"folder":"Inbox","categories":["Old"]}), &[]).unwrap();
        let group = s.tag(&s.grouped_as("a", "m").unwrap());
        assert_eq!(s.conversation_counts("a", "Inbox", &group).unwrap().0, 1);
        s.db.put(key(&["sequence", "a"]), [1]).unwrap();
        let tx = s.tx();
        tx.get_for_update(key(&["convstat", "a", "Inbox", &group]), true).unwrap();
        std::thread::scope(|scope| {
            let (send, recv) = std::sync::mpsc::channel();
            let store = &s;
            scope.spawn(move || {
                let error = store.rename_category("a", "c", "New", None, None).unwrap_err();
                send.send(error.to_string()).unwrap();
            });
            // A malformed sequence must remain unobserved while convstat is held.
            assert!(matches!(recv.recv_timeout(Duration::from_millis(500)), Err(std::sync::mpsc::RecvTimeoutError::Timeout)));
            drop(tx);
            assert_eq!(recv.recv().unwrap(), "Invalid queue sequence");
        });
        assert_eq!(s.record("a", "Mail", "m").unwrap()["categories"], json!(["Old"]));
    }

    #[test]
    fn account_and_organizer_writes_retry_while_batches_only_read_the_account() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        s.save_config("a", &json!({"provider":"proton","id":"a","folders":[]})).unwrap();
        s.create_category("a", "Old", "preset0", Some("c")).unwrap();
        s.save_item("a", "calendar", json!({"id":"remove"})).unwrap();
        for i in 0..600 {
            s.db.put(key(&["label","a","Old","sort",&format!("{i:04}")]), []).unwrap();
        }
        crate::jobs::execute(&s, "a", json!({"op":"categories-rename","body":{"id":"c","name":"New"}})).unwrap();
        let tx = s.tx();
        tx.get_for_update(key(&["account","a"]), true).unwrap();
        // The continuation can read a committed account under a writer.
        crate::jobs::execute(&s, "a", json!({"op":"continue-rename"})).unwrap();
        tx.get_for_update(key(&["organizer-version","a","calendar"]), true).unwrap();
        std::thread::scope(|scope| {
            scope.spawn(|| assert!(s.merge_credentials("a", &json!({"categoryConsentMissing":true}), None).unwrap()));
            scope.spawn(|| s.change_folders("a", None, Some("Inbox")).unwrap());
            scope.spawn(|| s.save_item("a", "calendar", json!({"id":"save"})).unwrap());
            scope.spawn(|| s.remove("a", "calendar", "remove").unwrap());
            std::thread::sleep(Duration::from_millis(2600));
            drop(tx);
        });
        assert_eq!(s.config("a").unwrap()["folders"][0]["name"], "Inbox");
        assert_eq!(s.config("a").unwrap()["categoryConsentMissing"], true);
        assert_eq!(s.events("a").unwrap()[0]["id"], "save");
    }

    #[test]
    fn event_guards_prune_and_refresh_races_follow_version_order() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        for id in 0..256 {
            let _guard = store.lock_event("a", &id.to_string());
        }
        assert!(store.event_locks.lock().unwrap().is_empty());
        store.save_item("a", "calendar", json!({"id":"e"})).unwrap();
        std::thread::scope(|scope| {
            for _ in 0..2 {
                scope.spawn(|| {
                    for _ in 0..40 {
                        let v = store.organizer_version("a", "calendar").unwrap();
                        store.cache_organizer("a", "calendar", &v, "e", Some(&json!({"id":"e","subject":"sync"}))).unwrap();
                    }
                });
            }
            for _ in 0..40 {
                store.update_event_categories("a", "e", &["Work".into()]).unwrap();
            }
        });
    }

    #[test]
    fn orphaned_labels_advance_persisted_cursor_and_background_jobs_finish() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.save_config("a", &json!({"provider":"proton","id":"a"})).unwrap();
        store.create_category("a", "Old", "preset0", Some("c")).unwrap();
        for i in 0..600 {
            store.db.put(key(&["label","a","Old","sort",&format!("{i:04}")]), []).unwrap();
        }
        let result = crate::jobs::execute(&store, "a", json!({"op":"categories-rename","body":{"id":"c","name":"New"}})).unwrap();
        assert_eq!(result["continuing"], true);
        let checkpoint = || store.category_rename_migration("a").unwrap().unwrap().cursor.unwrap();
        let first = checkpoint();
        let step = || crate::jobs::execute(&store, "a", json!({"op":"continue-rename"})).unwrap();
        assert_eq!(step()["done"], false);
        assert!(checkpoint() > first);
        assert_eq!(step()["done"], true);
        assert!(store.category_rename_migration("a").unwrap().is_none());
    }
}

#[cfg(test)]
impl Store {
    /// Rewrites every summary of `account` as an older Bareed stored it,
    /// without the message's folder.
    pub fn forget_summary_folders(&self, account: &str) {
        let prefix = key(&["brief", account]);
        let keys: Vec<Box<[u8]>> = self.rows(prefix).map(|r| r.unwrap().0).collect();
        for k in keys {
            let mut brief = self.unpack(&self.db.get(&k).unwrap().unwrap()).unwrap();
            brief.as_object_mut().unwrap().remove("folder");
            self.db.put(&k, self.pack(&brief)).unwrap();
        }
    }
}
#[cfg(test)]
mod search_summary_tests {
    use super::*;

    #[test]
    fn summaries_stored_before_search_filters_are_checked_against_the_message() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let msg = json!({"folder":"Inbox","subject":"Plans","isRead":true,"hasAttachments":true,"categories":[],
            "from":{"emailAddress":{"name":"Ann","address":"ann@x.test"}},
            "toRecipients":[{"emailAddress":{"name":"Bo Li","address":"bo@x.test"}}],
            "body":{"content":"Hi"},"receivedDateTime":"2026-12-10T09:00:00Z"});
        store.ingest("acct", "1", msg, &[]).unwrap();
        // As an older Bareed wrote it: no recipients, attachments or folder.
        let k = key(&["brief", "acct", "1"]);
        let mut brief = store.unpack(&store.db.get(&k).unwrap().unwrap()).unwrap();
        for field in ["to", "attach", "folder"] {
            assert!(brief.as_object_mut().unwrap().remove(field).is_some(), "{field} is kept now");
        }
        store.db.put(&k, store.pack(&brief)).unwrap();
        let found = |q: &str, scope: &Scope| {
            store.search_mail("acct", scope, &crate::search::parse(q).unwrap(), 0, &|| false).unwrap()
        };
        let inbox = Scope::Folder("Inbox".into());
        assert_eq!(found("to:\"bo li\" has:attachment", &inbox).len(), 1);
        assert!(found("to:cy", &inbox).is_empty());
        // The folder then comes from the index key.
        assert_eq!(found("plans", &Scope::All)[0].folder, "Inbox");
    }

    /// An older summary, as in the test above, of a flagged message.
    fn legacy(store: &Store, id: &str, subject: &str) {
        let msg = json!({"folder":"Inbox","subject":subject,"isRead":true,"hasAttachments":true,"categories":[],"flagged":true,
            "from":{"emailAddress":{"name":"Ann","address":"ann@x.test"}},
            "toRecipients":[{"emailAddress":{"name":"Bo Li","address":"bo@x.test"}}],
            "body":{"content":"Hi"},"receivedDateTime":"2026-12-10T09:00:00Z"});
        store.ingest("acct", id, msg, &[]).unwrap();
        let k = key(&["brief", "acct", id]);
        let mut brief = store.unpack(&store.db.get(&k).unwrap().unwrap()).unwrap();
        for field in ["to", "attach", "folder"] {
            brief.as_object_mut().unwrap().remove(field);
        }
        store.db.put(&k, store.pack(&brief)).unwrap();
    }

    #[test]
    fn a_message_deleted_during_a_search_of_older_summaries_never_fails_it() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        legacy(&store, "1", "Plans");
        let search = |q: &str, scope: &Scope, cancelled: &dyn Fn() -> bool| {
            store.search_mail("acct", scope, &crate::search::parse(q).unwrap(), 0, cancelled)
        };
        let inbox = Scope::Folder("Inbox".into());
        for (q, scope) in [("to:\"bo li\"", &inbox), ("has:attachment", &Scope::All), ("is:flagged", &Scope::All)] {
            // How many cancellation checks the search makes; the last two
            // are the merge loop's (one row, then the end), after the
            // snapshot is taken.
            let checks = std::cell::Cell::new(0);
            assert_eq!(search(q, scope, &|| { checks.set(checks.get() + 1); false }).unwrap().len(), 1, "{q}");
            let in_loop = checks.get() - 1;
            // The message is deleted once the search has its snapshot, while
            // it reads rows: the search finds it as the snapshot has it.
            let calls = std::cell::Cell::new(0);
            let deleting = || {
                calls.set(calls.get() + 1);
                if calls.get() == in_loop {
                    store.remove("acct", "Mail", "1").unwrap();
                }
                false
            };
            let found = search(q, scope, &deleting).unwrap_or_else(|e| panic!("{q}: {e}"));
            assert_eq!(found.len(), 1, "{q}: found through the snapshot");
            if q == "is:flagged" {
                assert_eq!(found[0].folder, "Inbox", "the folder read through the snapshot too");
            }
            assert!(store.record("acct", "Mail", "1").is_err(), "{q}: deleted meanwhile");
            // Gone before the search starts, its index left behind: skipped.
            assert!(search(q, scope, &|| false).unwrap().is_empty(), "{q}");
            legacy(&store, "1", "Plans");
        }
    }

    #[test]
    fn remove_remote_and_prune_delete_focused_reindex_keys() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let acct = store
            .connect_account(json!({
                "provider":"imap","email":"a@example.test","host":"127.0.0.1","port":143,
                "folders":[{"id":"INBOX","name":"INBOX","role":"inbox"}]
            }))
            .unwrap();
        // Put the profile into unseeded correspondent state so merge_remote writes
        // `focused-reindex/<acct>/<id>` markers for new IMAP messages.
        store.db.delete(key(&["settings", "focused-correspondents-done"])).unwrap();
        let m1 = json!({"folder":"INBOX","subject":"Remove me","isRead":false,"categories":[]});
        let m2 = json!({"folder":"INBOX","subject":"Prune me","isRead":false,"categories":[]});
        store.merge_remote(&acct, r#"["INBOX",1,1]"#, &m1, &[]).unwrap();
        store.merge_remote(&acct, r#"["INBOX",1,2]"#, &m2, &[]).unwrap();
        assert_eq!(store.focused_reindex_ids().unwrap().len(), 2);

        store.remove_remote(&acct, "INBOX", r#"["INBOX",1,1]"#).unwrap();
        assert_eq!(store.focused_reindex_ids().unwrap().len(), 1);

        store.prune(&acct, "INBOX", &std::collections::HashSet::new()).unwrap();
        assert!(store.focused_reindex_ids().unwrap().is_empty());
    }

    #[test]
    fn remove_account_clears_version_maps_and_inline_cache_recovering_poisoned_locks() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let a = store
            .connect_account(json!({
                "provider":"outlook","email":"a@outlook.com","homeId":"u.a",
                "folders":[{"id":"inbox-a","name":"Inbox","role":"inbox"}]
            }))
            .unwrap();
        let b = store
            .connect_account(json!({
                "provider":"outlook","email":"b@outlook.com","homeId":"u.b",
                "folders":[{"id":"inbox-b","name":"Inbox","role":"inbox"}]
            }))
            .unwrap();
        store.begin_auto_reply_change(&a);
        store.begin_auto_reply_change(&b);
        store.begin_override_change(&a);
        store.begin_override_change(&b);
        {
            let mut cache = store.inline_cache.lock().unwrap();
            cache.insert_for_test(&a, "m1", "r1", json!([{"contentId":"c1"}]));
            cache.insert_for_test(&b, "m2", "r2", json!([{"contentId":"c2"}]));
        }
        assert!(store.auto_reply_version(&a) > 0);
        assert!(store.override_version(&a) > 0);
        assert!(store.inline_cache.lock().unwrap().has_account(&a));

        // Poison all three mutexes to ensure remove_account recovers poisoned locks cleanly.
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = store.auto_reply_versions.lock().unwrap();
            panic!("poison auto_reply_versions");
        }));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = store.override_versions.lock().unwrap();
            panic!("poison override_versions");
        }));
        let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            let _g = store.inline_cache.lock().unwrap();
            panic!("poison inline_cache");
        }));

        store.remove_account(&a).unwrap();

        assert_eq!(store.auto_reply_version(&a), 0, "removed account auto_reply_versions cleared");
        assert!(store.auto_reply_version(&b) > 0, "other account auto_reply_versions kept");
        assert_eq!(store.override_version(&a), 0, "removed account override_versions cleared");
        assert!(store.override_version(&b) > 0, "other account override_versions kept");
        let cache = store.inline_cache.lock().unwrap_or_else(|e| e.into_inner());
        assert!(!cache.has_account(&a), "removed account inline_cache cleared");
        assert!(cache.has_account(&b), "other account inline_cache kept");
    }
}
// Folder operations share the ordinary mail queue. A target's sequence is both
// its receipt and the link back from a provider result to the frozen manifest.
#[derive(Debug)]
struct FolderConflict;
impl std::fmt::Display for FolderConflict {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Folder job changed")
    }
}
impl std::error::Error for FolderConflict {}
const FOLDER_BYTES: usize = 8 * 1024 * 1024;
#[derive(serde::Serialize, serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct FolderLayout {
    version: u8,
    incarnation: String,
    revision: u64,
    favorites: Vec<String>,
    folder_order: Option<Vec<String>>,
    favorite_order: Option<Vec<String>>,
}
#[derive(serde::Serialize, serde::Deserialize, Clone)]
#[serde(rename_all = "camelCase")]
struct FolderJob {
    version: u8,
    account: String,
    incarnation: String,
    folder: String,
    job: String,
    revision: u64,
    mode: String,
    source: String,
    destination: String,
    destination_name: String,
    role: String,
    validity: u64,
    destination_validity: u64,
    cached: bool,
    checked_at: i64,
    phase: String,
    total: usize,
    chunks: usize,
    next: usize,
    offset: usize,
    committed: usize,
    queued: usize,
    acknowledged: usize,
    skipped: usize,
    failed: usize,
    stopped: bool,
    paused: bool,
    #[serde(default)]
    keep_server: bool,
    reason: String,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct FolderChunk {
    version: u8,
    items: Vec<FolderTarget>,
}
#[derive(serde::Serialize, serde::Deserialize)]
struct FolderTarget {
    id: String,
    remote: String,
    edit: String,
    sequence: Option<u64>,
    result: String,
    attempts: u32,
    due: i64,
}
impl FolderJob {
    fn key(&self) -> Vec<u8> {
        key(&["folder-job", &self.account, &self.job])
    }
    fn target(&self, n: usize) -> Vec<u8> {
        key(&["folder-target", &self.account, &self.job, &format!("{n:016x}")])
    }
    fn terminal(&self) -> bool {
        matches!(self.phase.as_str(), "complete" | "stopped" | "cancelled")
    }
    fn event(&self) -> Value {
        let mut v = json!(self);
        v["done"] = json!(if self.next < self.chunks && !self.stopped {
            self.committed + self.skipped
        } else {
            self.acknowledged + self.skipped + self.failed
        });
        v["more"] = json!(self.phase == "applying");
        if self.phase == "checking" {
            v["total"] = Value::Null;
        }
        v
    }
    fn advance(&mut self) {
        self.revision += 1;
        self.phase = if self.paused {
            "paused"
        } else if !self.stopped && self.next < self.chunks {
            "applying"
        } else if self.queued > 0 {
            "queued"
        } else if self.failed > 0 {
            "review"
        } else if self.stopped {
            "stopped"
        } else {
            "complete"
        }
        .into();
    }
}
fn folder_baseline(c: &Value) -> Vec<String> {
    let mut rows = Vec::new();
    let mut seen = BTreeSet::new();
    let mut star = false;
    let mut snoozed = false;
    for f in c["folders"].as_array().into_iter().flatten() {
        let id = val(f, "/id");
        if id.is_empty() || !seen.insert(id.clone()) {
            continue;
        }
        let name = val(f, "/name");
        let snooze = name.eq_ignore_ascii_case("Snoozed") || name.eq_ignore_ascii_case("Folders/Snoozed");
        snoozed |= name.eq_ignore_ascii_case("Snoozed") || (c["provider"] == "proton" && snooze);
        let rank = match val(f, "/role").as_str() {
            "inbox" => 0,
            "starred" => {
                star = true;
                1
            }
            "drafts" => 3,
            "sent" => 4,
            "draft" => 5,
            _ if snooze => 6,
            "archive" => 7,
            "junk" | "spam" => 8,
            "trash" => 9,
            "label" => 11,
            _ => 10,
        };
        rows.push((rank, format!("provider:{id}")));
    }
    if !star {
        rows.push((1, "local:@star".into()));
    }
    rows.push((2, "local:@draft".into()));
    rows.push((5, "local:@scheduled".into()));
    rows.push((5, "local:@outbox".into()));
    if !snoozed {
        rows.push((6, "local:@snoozed".into()));
    }
    rows.sort_by_key(|r| r.0);
    rows.into_iter().map(|r| r.1).collect()
}
fn projected(saved: &[String], base: &[String]) -> Vec<String> {
    let mut left: BTreeSet<_> = base.iter().collect();
    saved
        .iter()
        .chain(base)
        .filter(|id| left.remove(*id))
        .cloned()
        .collect()
}
impl Store {
    fn folder_decode<T: serde::de::DeserializeOwned>(&self, bytes: &[u8]) -> Result<T> {
        let v = self.unpack(bytes)?;
        if v["version"] != 1 {
            return Err("Unsupported folder data version".into());
        }
        Ok(serde_json::from_value(v)?)
    }
    fn project_layout(l: &mut FolderLayout, base: &[String]) {
        let available: BTreeSet<_> = base.iter().collect();
        let mut seen = BTreeSet::new();
        l.favorites
            .retain(|i| available.contains(i) && seen.insert(i.clone()));
        for (o, ids) in [
            (&mut l.folder_order, base),
            (&mut l.favorite_order, l.favorites.as_slice()),
        ] {
            if let Some(saved) = o {
                let order = projected(saved, ids);
                *o = (order != *ids).then_some(order);
            }
        }
    }
    fn layout(&self, a: &str, edit: Option<&Value>) -> Result<(FolderLayout, Value)> {
        if let (None, Some(raw)) = (edit, self.db.get(key(&["folder-layout", a]))?) {
            let config = self.config(a)?;
            let mut layout = self.folder_decode(&raw)?;
            Self::project_layout(&mut layout, &folder_baseline(&config));
            return Ok((layout, config));
        }
        self.retrying(|| {
            let tx = self.tx();
            let config = self.unpack(
                &tx.get_for_update(key(&["account", a]), false)?
                    .ok_or("Account missing")?,
            )?;
            let k = key(&["folder-layout", a]);
            let original = tx.get_for_update(&k, true)?;
            let mut l: FolderLayout = match &original {
                Some(b) => self.folder_decode(b)?,
                None => FolderLayout {
                    version: 1,
                    incarnation: uid(),
                    revision: 0,
                    favorites: vec![],
                    folder_order: None,
                    favorite_order: None,
                },
            };
            let base = folder_baseline(&config);
            if let Some(b) = edit {
                if b["revision"] != l.revision || b["incarnation"] != l.incarnation {
                    return Err("Folder list changed".into());
                }
                let id = val(b, "/folder");
                if !base.contains(&id) {
                    return Err("Folder missing".into());
                }
                let fav = b["section"] == "favorites";
                let cmd = val(b, "/action");
                match cmd.as_str() {
                    "pin" => {
                        if !l.favorites.contains(&id) {
                            l.favorites.push(id.clone());
                            if let Some(o) = &mut l.favorite_order {
                                o.push(id)
                            }
                        }
                    }
                    "unpin" => {
                        l.favorites.retain(|i| i != &id);
                        if let Some(o) = &mut l.favorite_order {
                            o.retain(|i| i != &id)
                        }
                    }
                    "up" | "down" | "reset" => {
                        let (order, default) = if fav {
                            (&mut l.favorite_order, &l.favorites)
                        } else {
                            (&mut l.folder_order, &base)
                        };
                        if cmd == "reset" {
                            *order = None
                        } else {
                            let mut ids = projected(order.as_deref().unwrap_or_default(), default);
                            let i = ids.iter().position(|s| s == &id).ok_or("Folder missing")?;
                            let visible = |j: &usize| !fav || base.contains(&ids[*j]);
                            let j = if cmd == "up" {
                                (0..i).rev().find(visible)
                            } else {
                                (i + 1..ids.len()).find(visible)
                            }
                            .ok_or("No adjacent folder")?;
                            ids.swap(i, j);
                            *order = (ids != *default).then_some(ids);
                        }
                    }
                    _ => return Err("Unknown layout action".into()),
                }
                l.revision += 1;
            }
            if edit.is_some() || original.is_none() {
                tx.put(k, self.pack(&json!(l)))?;
                tx.commit()?;
            }
            Self::project_layout(&mut l, &base);
            Ok((l, config))
        })
    }
    // Called only after a completed discovery. A sparse, provisional
    // change_folders update must not discard hidden shortcuts.
    pub(crate) fn prune_layout(&self, a: &str) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            let account = key(&["account", a]);
            let mut c = self.unpack(
                &tx.get_for_update(&account, true)?
                    .ok_or("Missing account")?,
            )?;
            if matches!(c["provider"].as_str(), Some("imap" | "proton"))
                && c["foldersDiscovered"] != true
            {
                c["foldersDiscovered"] = json!(true);
                tx.put(account, self.pack(&c))?;
            }
            let k = key(&["folder-layout", a]);
            let Some(raw) = tx.get_for_update(&k, true)? else {
                tx.commit()?;
                return Ok(());
            };
            let mut l: FolderLayout = self.folder_decode(&raw)?;
            let base: BTreeSet<_> = folder_baseline(&c).into_iter().collect();
            let original = json!(l);
            for ids in [Some(&mut l.favorites), l.favorite_order.as_mut(), l.folder_order.as_mut()].into_iter().flatten() {
                let mut seen = BTreeSet::new();
                ids.retain(|id| (id.starts_with("local:") || base.contains(id)) && seen.insert(id.clone()));
            }
            if original != json!(l) {
                l.revision += 1;
                tx.put(k, self.pack(&json!(l)))?;
            }
            tx.commit()?;
            Ok(())
        })
    }
    pub(crate) fn edit_layout(&self, a: &str, b: &Value) -> Result<Value> {
        self.layout(a, Some(b))?;
        self.folder_snapshot(a)
    }
    pub(crate) fn folder_coverage(&self, a: &str, id: &str, coverage: &Value) -> Result<()> {
        let k = key(&["folder-coverage", a, id]);
        if coverage.is_null() {
            self.db.delete(k)?
        } else {
            let mut v = coverage.clone();
            v["version"] = json!(1);
            v["checkedAt"] = json!(Utc::now().timestamp());
            self.db.put(k, self.pack(&v))?
        }
        Ok(())
    }
    fn coverage(&self, a: &str, c: &Value, f: &Value) -> Result<Value> {
        if c["provider"] == "sample" {
            return Ok(json!({"read":true,"move":true,"purge":true,"verified":true,"validity":0}));
        }
        let k = key(&["folder-coverage", a, &val(f, "/id")]);
        match self.db.get(k)? {
            Some(b) => self.folder_decode(&b),
            None => Ok(Value::Null),
        }
    }
    fn folder_access(&self, a: &str, c: &Value, id: &str) -> Result<Value> {
        let rows = c["folders"].as_array().ok_or("Missing folders")?;
        let f = rows.iter().find(|f| f["id"] == id).ok_or("Folder missing")?;
        let trash = self.folder_trash(a, c)?;
        self.folder_capability(a, c, f, &trash)
    }
    fn folder_trash(&self, a: &str, c: &Value) -> Result<Option<(Value, Value)>> {
        let mut trash = c["folders"].as_array().into_iter().flatten().filter(|f| {
            f["role"] == "trash"
                && (c["provider"] == "sample" || f["verified"] == true)
                && f["virtual"] != true
        });
        let Some(dest) = trash.next().filter(|_| trash.next().is_none()) else {
            return Ok(None);
        };
        Ok(Some((dest.clone(), self.coverage(a, c, dest)?)))
    }
    fn folder_capability(
        &self,
        a: &str,
        c: &Value,
        f: &Value,
        trash: &Option<(Value, Value)>,
    ) -> Result<Value> {
        let cov = self.coverage(a, c, f)?;
        let role = val(f, "/role");
        let physical = !cov.is_null()
            && f["virtual"] != true
            && !matches!(role.as_str(), "label" | "all" | "starred" | "search");
        let purge = (c["provider"] == "sample" || f["verified"] == true)
            && matches!(role.as_str(), "trash" | "junk" | "spam");
        let (dest, dc) = trash
            .as_ref()
            .filter(|_| !purge)
            .map(|(d, dc)| (d, dc))
            .unwrap_or((&Value::Null, &Value::Null));
        let can_move =
            dest["id"] != f["id"] && cov["move"] == true && dc["writable"] != false && !dc.is_null();
        let empty = physical && if purge { cov["purge"] == true } else { can_move };
        Ok(json!({
        "covered":!cov.is_null(),"checkedAt":cov["checkedAt"],"read":physical&&cov["read"]==true,
        "empty":empty,"mode":if purge{"purge"}else{"move"},"role":role,
        "validity":cov["validity"].as_u64().unwrap_or(0),"destinationValidity":dc["validity"].as_u64().unwrap_or(0),
        "destination":val(dest,"/id"),"destinationName":val(dest,"/name")
        }))
    }
    pub fn folder_snapshot(&self, a: &str) -> Result<Value> {
        let (l, c) = self.layout(a, None)?;
        let trash = self.folder_trash(a, &c)?;
        let mut caps = json!({});
        for f in c["folders"].as_array().into_iter().flatten() {
            let id = val(f, "/id");
            caps[format!("provider:{id}")] = self.folder_capability(a, &c, f, &trash)?;
        }
        let mut activities = vec![];
        for row in self.rows(key(&["folder-job", a])) {
            let j: FolderJob = self.folder_decode(&row?.1)?;
            if !j.terminal() {
                activities.push(j.event())
            }
        }
        Ok(
            json!({"account":a,"incarnation":l.incarnation,"revision":l.revision,"layout":l,"coverage":caps,"capabilities":caps,"activities":activities,"nativeFavorites":false,"nativeOrder":false}),
        )
    }
    #[allow(dead_code)] // Consumed by the desktop activity pump in Package A.
    pub fn take_folder_events(&self) -> Vec<Value> {
        std::mem::take(&mut *self.folder_events.lock().unwrap_or_else(|e| e.into_inner()))
            .into_values()
            .collect()
    }
    fn publish_folder(&self, j: &FolderJob) -> Value {
        let v = j.event();
        let mut events = self.folder_events.lock().unwrap_or_else(|e| e.into_inner());
        let e = events.entry((j.account.clone(), j.job.clone())).or_default();
        if e["revision"].as_u64().unwrap_or(0) <= j.revision {
            *e = v.clone();
        }
        v
    }
    fn folder_job(&self, a: &str, id: &str) -> Result<FolderJob> {
        let j: FolderJob = self.folder_decode(
            &self
                .db
                .get(key(&["folder-job", a, id]))?
                .ok_or("Folder job missing")?,
        )?;
        if j.account != a
            || j.job != id
            || j.folder != format!("provider:{}", j.source)
            || !matches!(j.mode.as_str(), "read" | "move" | "purge")
            || j.next > j.chunks
        {
            return Err("Invalid folder job".into());
        }
        Ok(j)
    }
    fn save_folder_job(&self, tx: &Tx, j: &FolderJob) -> Result<()> {
        let old: FolderJob =
            self.folder_decode(&tx.get_for_update(j.key(), true)?.ok_or("Folder job missing")?)?;
        if old.revision + 1 != j.revision {
            return Err(Box::new(FolderConflict));
        }
        tx.put(j.key(), self.pack(&json!(j)))?;
        Ok(())
    }
    #[cfg(test)]
    pub(crate) fn forget_pending_index(&self, a: &str) -> Result<()> {
        for row in self.rows(key(&["pending-message", a])) {
            self.db.delete(row?.0)?;
        }
        Ok(())
    }
    fn recover_folders(&self, a: &str) -> Result<()> {
        // Upgrade pre-index queues before any worker can settle a receipt.
        for row in self.rows(key(&["pending", a])) {
            let (k, raw) = row?;
            let p = self.unpack(&raw)?;
            if let Some(seq) = p["sequence"].as_u64() {
                let index = key(&[
                    "pending-message",
                    a,
                    &val(&p, "/message"),
                    &format!("{seq:016x}"),
                ]);
                if self.db.get(&index)?.is_none() {
                    self.db.put(index, k)?;
                }
            }
        }
        for row in self.rows(key(&["folder-job", a])) {
            let Ok(j) = self.folder_decode::<FolderJob>(&row?.1) else {
                continue;
            };
            if j.terminal() || matches!(j.phase.as_str(), "checking" | "confirm") {
                self.clean_folder(&j)?;
            } else if j.phase == "sending" {
                let mut j = j;
                j.advance();
                self.db.put(j.key(), self.pack(&json!(j)))?;
            }
        }
        Ok(())
    }
    fn clean_folder(&self, j: &FolderJob) -> Result<()> {
        for row in self.rows(key(&["folder-target", &j.account, &j.job])) {
            self.db.delete(row?.0)?;
        }
        self.db.delete(j.key())?;
        Ok(())
    }
    fn finish_folder(&self, j: &FolderJob) -> Result<Value> {
        let e = self.publish_folder(j);
        if j.terminal() {
            self.clean_folder(j)?
        }
        Ok(e)
    }

    fn validate_folder(&self, j: &FolderJob) -> Result<()> {
        let (l, c) = self.layout(&j.account, None)?;
        let cap = self.folder_access(&j.account, &c, &j.source)?;
        if l.incarnation != j.incarnation
            || cap["role"] != j.role
            || cap["validity"] != j.validity
            || (if j.mode == "read" {
                cap["read"] != true
            } else {
                cap["empty"] != true
                    || cap["mode"] != j.mode
                    || cap["destination"] != j.destination
                    || cap["destinationValidity"] != j.destination_validity
            })
        {
            return Err(crate::i18n::tr("Folder access changed. Review again.").into());
        }
        Ok(())
    }
    pub(crate) fn start_folder(
        &self,
        a: &str,
        b: &Value,
        read: bool,
        refresh: impl FnOnce() -> bool,
    ) -> Result<Value> {
        let (l, c) = self.layout(a, None)?;
        if b["incarnation"] != l.incarnation || b["revision"] != l.revision {
            return Err("Folder list changed".into());
        }
        let folder = val(b, "/folder");
        let source = folder
            .strip_prefix("provider:")
            .ok_or(crate::i18n::tr("Choose a mail folder"))?
            .to_owned();
        let offline = b["offline"] == true || c["provider"] == "sample";
        let cap = self.folder_access(a, &c, &source)?;
        let id = b["job"].as_str().map(str::to_owned).unwrap_or_else(uid);
        uuid::Uuid::parse_str(&id)?;
        let mut j = FolderJob {
            version: 1,
            account: a.into(),
            incarnation: l.incarnation,
            folder,
            job: id,
            revision: 1,
            mode: if read { "read".into() } else { val(&cap, "/mode") },
            source,
            destination: val(&cap, "/destination"),
            destination_name: val(&cap, "/destinationName"),
            role: val(&cap, "/role"),
            validity: cap["validity"].as_u64().unwrap_or(0),
            destination_validity: cap["destinationValidity"].as_u64().unwrap_or(0),
            cached: false,
            checked_at: cap["checkedAt"].as_i64().unwrap_or(0),
            phase: "checking".into(),
            total: 0,
            chunks: 0,
            next: 0,
            offset: 0,
            committed: 0,
            queued: 0,
            acknowledged: 0,
            skipped: 0,
            failed: 0,
            paused: false,
            keep_server: false,
            stopped: false,
            reason: String::new(),
        };
        if offline {
            self.validate_folder(&j)?;
        }
        self.retrying(|| {
            let tx = self.tx();
            tx.get_for_update(key(&["folder-layout", a]), true)?;
            for row in self.rows(key(&["folder-job", a])) {
                let other: FolderJob = self.folder_decode(&row?.1)?;
                if other.job == j.job
                    || (!other.terminal()
                        && (other.folder == j.folder
                            || matches!(other.phase.as_str(), "checking" | "applying")))
                {
                    return Err(crate::i18n::tr("Folder work is already in progress").into());
                }
            }
            tx.put(j.key(), self.pack(&json!(j)))?;
            tx.commit()?;
            Ok(())
        })?;
        self.publish_folder(&j);
        j.cached = refresh();
        let mut check = || -> Result<()> {
            self.folder_job(a, &j.job)?;
            let cap = self.folder_access(a, &self.config(a)?, &j.source)?;
            // Discovery can supply the first coverage, a new UIDVALIDITY or a
            // different Trash destination. Freeze these together after sync.
            if !offline {
                if !read {
                    j.mode = val(&cap, "/mode");
                }
                j.role = val(&cap, "/role");
                j.destination = val(&cap, "/destination");
                j.validity = cap["validity"].as_u64().unwrap_or(0);
                j.destination_validity = cap["destinationValidity"].as_u64().unwrap_or(0);
            }
            self.validate_folder(&j)?;
            j.checked_at = cap["checkedAt"].as_i64().unwrap_or(0);
            j.destination_name = val(&cap, "/destinationName");
            if let Some(expected) = b["expectedMode"].as_str() {
                if expected != j.mode { return Err(crate::i18n::tr("Folder permissions changed. Review the action again.").into()); }
            }
            self.capture_folder(&mut j, b["onlyMessage"].as_str())?;
            self.validate_folder(&j)
        };
        if let Err(e) = check() {
            self.clean_folder(&j)?;
            j.phase = "cancelled".into();
            j.revision += 1;
            j.reason = e.to_string();
            self.publish_folder(&j);
            return Err(e);
        }
        j.phase = if j.total == 0 {
            "complete"
        } else if read {
            "applying"
        } else {
            "confirm"
        }
        .into();
        j.revision += 1;
        if let Err(error) = self.retrying(|| {
            let tx = self.tx();
            self.save_folder_job(&tx, &j)?;
            Ok(tx.commit()?)
        }) {
            self.clean_folder(&j)?;
            return Err(error);
        }
        self.finish_folder(&j)
    }
    fn capture_folder(&self, j: &mut FolderJob, only: Option<&str>) -> Result<()> {
        let start = std::time::Instant::now();
        let snapshot = self.db.snapshot();
        let prefix = key(&["list", &j.account, &j.source]);
        let mut opts = ReadOptions::default();
        opts.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let mut chunk = FolderChunk {
            version: 1,
            items: vec![],
        };
        let mut bytes = 0;
        let mut size = 0;
        let mut seen = BTreeSet::new();
        let mut flush = |j: &mut FolderJob, chunk: &mut FolderChunk| -> Result<()> {
            if chunk.items.is_empty() {
                return Ok(());
            }
            let data = self.pack(&json!(chunk));
            size += data.len();
            if size > 256 * 1024 * 1024 {
                return Err("Folder manifest too large".into());
            }
            self.retrying(|| {
                let tx = self.tx();
                tx.put(j.target(j.chunks), &data)?;
                let current: FolderJob =
                    self.folder_decode(&tx.get_for_update(j.key(), false)?.ok_or("Cancelled")?)?;
                if current.phase != "checking" {
                    return Err("Cancelled".into());
                }
                Ok(tx.commit()?)
            })?;
            j.chunks += 1;
            j.total += chunk.items.len();
            chunk.items.clear();
            Ok(())
        };
        for row in snapshot.iterator_opt(IteratorMode::From(&prefix, Direction::Forward), opts) {
            if start.elapsed() > Duration::from_secs(120) || seen.len() >= 1_000_000 {
                return Err("Folder check exceeded its limit".into());
            }
            let (k, _) = row?;
            let id = std::str::from_utf8(split_key(&k).last().ok_or("Invalid list key")?)?;
            if only.is_some_and(|picked| id != picked) || !seen.insert(id.to_owned()) {
                continue;
            }
            let raw = snapshot
                .get(Self::record_key(&j.account, "Mail", id))?
                .ok_or("Missing listed message")?;
            if raw.len() > FOLDER_BYTES {
                return Err("Message exceeds folder operation limit".into());
            }
            let msg = self.unpack(&raw)?;
            if msg["folder"] != j.source || j.mode == "read" && msg["isRead"] == true {
                continue;
            }
            if chunk.items.len() == 64 || bytes + raw.len() > FOLDER_BYTES {
                flush(j, &mut chunk)?;
                bytes = 0;
            }
            bytes += raw.len();
            chunk.items.push(FolderTarget {
                id: id.into(),
                remote: val(&msg, "/remote"),
                edit: val(&msg, "/localEdit"),
                sequence: None,
                result: String::new(),
                attempts: 0,
                due: 0,
            });
        }
        flush(j, &mut chunk)
    }
    fn dispatch_lock(&self, a: &str) -> std::sync::Arc<Mutex<()>> {
        self.folder_dispatch
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(a.into())
            .or_default()
            .clone()
    }
    fn obsolete_imap_source(&self, j: &FolderJob) -> Result<bool> {
        let c = self.config(&j.account)?;
        if !matches!(c["provider"].as_str(), Some("imap" | "proton")) || j.validity == 0 {
            return Ok(false);
        }
        let folders = c["folders"].as_array().ok_or("Missing folders")?;
        let Some(f) = folders.iter().find(|f| f["id"] == j.source) else {
            return Ok(c["foldersDiscovered"] == true);
        };
        let v = self.coverage(&j.account, &c, f)?["validity"]
            .as_u64()
            .unwrap_or(0);
        Ok(v != 0 && v != j.validity)
    }
    pub(crate) fn folder_command(&self, a: &str, b: &Value, op: &str) -> Result<Value> {
        let id = val(b, "/job");
        let j = self.folder_job(a, &id)?;
        if b["incarnation"] != j.incarnation || b["folder"] != j.folder {
            return Err("Folder changed".into());
        }
        if op == "folder-step" {
            if j.phase != "applying" {
                return Ok(j.event());
            }
            self.validate_folder(&j)?;
            return self.apply_folder(&j);
        }
        let lock = self.dispatch_lock(a);
        let guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let action = val(b, "/action");
        let j = self.retrying(|| {
            for _ in 0..WRITE_ATTEMPTS {
                match self.control_once(a, b, op, &action) {
                    Err(e)
                        if e.is::<FolderConflict>()
                            && op != "folder-confirm"
                            && !matches!(action.as_str(), "keep-server" | "cancel" | "dismiss") =>
                    {
                        continue
                    }
                    result => return result,
                }
            }
            Err("Folder checkpoint changed repeatedly".into())
        })?;
        drop(guard);
        if j.keep_server || matches!(action.as_str(), "resume" | "retry") {
            self.mail_retries.reset(a, "");
        }
        self.finish_folder(&j)
    }
    pub(crate) fn latest_folder(&self, event: &Value) -> Result<Value> {
        let a = val(event, "/account");
        let id = val(event, "/job");
        if let Some(raw) = self.db.get(key(&["folder-job", &a, &id]))? {
            return Ok(self.folder_decode::<FolderJob>(&raw)?.event());
        }
        Ok(self
            .folder_events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(&(a, id))
            .filter(|latest| latest["revision"].as_u64() >= event["revision"].as_u64())
            .cloned()
            .unwrap_or_else(|| event.clone()))
    }
    fn control_once(&self, a: &str, b: &Value, op: &str, action: &str) -> Result<FolderJob> {
        let mut j = self.folder_job(a, &val(b, "/job"))?;
        if b["incarnation"] != j.incarnation || b["folder"] != j.folder {
            return Err("Folder changed".into());
        }
        let tx = self.tx();

        match (op, action) {
            ("folder-confirm", _) if j.phase == "confirm" && b["revision"] == j.revision => {
                self.validate_folder(&j)?;
                j.advance()
            }
            ("folder-control", "cancel") if matches!(j.phase.as_str(), "checking" | "confirm") => {
                j.phase = "cancelled".into();
                j.revision += 1;
            }
            ("folder-control", "keep-server" | "cancel" | "dismiss")
                if j.queued > 0
                    && j.paused
                    && b["confirmed"] == true
                    && b["revision"] == j.revision =>
            {
                if action != "keep-server" && !self.obsolete_imap_source(&j)? {
                    return Err("Confirm Keep server version first".into());
                }
                // A confirmed discard is verification-only, including on restart.
                // Never allow an unconfirmed later Retry to turn it back into a write.
                j.keep_server = true;
                j.stopped = true;
                j.paused = false;
                j.reason.clear();
                j.advance();
            }
            ("folder-control", "dismiss") if j.phase == "review" && j.queued == 0 => {
                j.phase = "complete".into();
                j.revision += 1;
            }
            ("folder-control", "stop") if j.phase == "applying" || j.queued > 0 => {
                j.stopped = true;
                j.advance()
            }
            ("folder-control", "pause") if j.queued > 0 => {
                j.paused = true;
                j.advance()
            }
            ("folder-control", "resume" | "retry") if j.paused || j.queued > 0 => {
                if !j.keep_server {
                    self.validate_folder(&j)?;
                }
                if action == "retry" {
                    for n in 0..j.chunks.min(j.next + 1) {
                        let k = j.target(n);
                        let raw = tx.get(&k)?.ok_or("Missing chunk")?;
                        let mut chunk: FolderChunk = self.folder_decode(&raw)?;
                        if chunk.items.iter().any(|t| t.due != 0) {
                            if tx.get_for_update(&k, true)?.as_ref() != Some(&raw) {
                                return Err(Box::new(FolderConflict));
                            }
                            for t in &mut chunk.items {
                                t.due = 0;
                            }
                            tx.put(k, self.pack(&json!(chunk)))?;
                        }
                    }
                }
                j.paused = false;
                j.reason.clear();
                j.advance();
            }
            _ => return Err(crate::i18n::tr("Folder action is no longer available").into()),
        }
        self.save_folder_job(&tx, &j)?;
        tx.commit()?;
        Ok(j)
    }
    fn erase_mail(
        &self,
        tx: &Tx,
        a: &str,
        id: &str,
        msg: &Value,
        ctx: &mut WriteBatchCtx,
    ) -> Result<()> {
        let remote = val(msg, "/remote");
        if !remote.is_empty() {
            let rk = key(&["remote", a, &remote]);
            if tx.get_for_update(&rk, true)?.as_deref() == Some(id.as_bytes()) {
                tx.delete(rk)?;
            }
        }
        if let Some((folder, tab, unread)) = self.unlist_inner(tx, a, id, msg)? {
            let d = ctx.tab_deltas.entry((a.into(), folder, tab)).or_default();
            d.0 -= 1;
            d.1 -= i64::from(unread);
        }
        for k in self.refby_keys(a, id, msg) {
            tx.delete(k)?
        }
        for kind in ["Mail", "wake"] {
            tx.delete(Self::record_key(a, kind, id))?
        }
        tx.queue_bimi_delete_stamp(a, id);
        tx.delete(key(&["brief", a, id]))?;
        tx.delete(key(&["recheck", a, id]))?;
        tx.delete(key(&["focused-reindex", a, id]))?;
        tx.delete(key(&["body-reindex", a, id]))?;
        self.drop_file_text(tx, a, id)
    }
    fn apply_folder(&self, initial: &FolderJob) -> Result<Value> {
        let mut limit = 64;
        let j = self.retrying(|| {
            // Delivery may have advanced a counter or a control may have won
            // the checkpoint while we held mail locks. Re-read before retrying.
            for _ in 0..WRITE_ATTEMPTS {
                match self.apply_folder_once(initial, &mut limit) {
                    Err(e) if e.is::<FolderConflict>() => continue,
                    other => return other,
                }
            }
            Err("Folder checkpoint changed repeatedly".into())
        })?;
        self.finish_folder(&j)
    }
    fn apply_folder_once(&self, initial: &FolderJob, limit: &mut usize) -> Result<FolderJob> {
        let a = &initial.account;
        let mut j = self.folder_job(a, &initial.job)?;
        if j.phase != "applying" || j.next != initial.next || j.offset != initial.offset {
            return Ok(j);
        }
        let tk = j.target(j.next);
        let raw = self.db.get(&tk)?.ok_or("Missing folder targets")?;
        let mut chunk: FolderChunk = self.folder_decode(&raw)?;
        if chunk.items.len() > 64 || chunk.items.len() <= j.offset {
            return Err("Invalid folder targets".into());
        }
        if chunk.items.iter().map(|t| &t.id).collect::<BTreeSet<_>>().len() != chunk.items.len() {
            return Err("Duplicate folder target".into());
        }
        let tx = self.tx();
        let mut ctx = WriteBatchCtx::default();
        let mut slots = vec![];
        let mut bytes = 0;
        for (slot, t) in chunk.items.iter().enumerate().skip(j.offset).take(*limit) {
            if !t.result.is_empty() || t.id.is_empty() || t.sequence.is_some() {
                return Err("Invalid folder checkpoint".into());
            }
            let k = Self::record_key(a, "Mail", &t.id);
            let n = tx.get(&k)?.map_or(0, |r| r.len());
            if bytes + n > FOLDER_BYTES && !slots.is_empty() {
                break;
            }
            bytes += n;
            slots.push((t.id.as_str(), k, slot));
        }
        *limit = (*limit / 2).max(1);
        Self::sort_by_mail_key(a, &mut slots, |(id, _, _)| id);
        let mut locked = vec![];
        bytes = 0;
        for (_, k, slot) in slots {
            let row = tx.get_for_update(k, true)?;
            bytes += row.as_ref().map_or(0, Vec::len);
            if bytes > FOLDER_BYTES {
                return Err(Box::new(FolderConflict));
            }
            locked.push((slot, row));
        }
        let mut queued = vec![];
        for (slot, row) in locked {
            let t = &mut chunk.items[slot];
            let id = &t.id;
            j.offset += 1;
            let old = row.map(|r| self.unpack(&r)).transpose()?.unwrap_or_default();
            if old["folder"] != j.source
                || val(&old, "/remote") != t.remote
                || val(&old, "/localEdit") != t.edit
                || old["pendingPurge"].is_string()
                || j.mode == "read" && old["isRead"] == true
                || a != "sample"
                    && (t.remote.is_empty()
                        || tx.get(key(&["dirty", a, id]))?.is_some()
                        || tx.get(key(&["recheck", a, id]))?.is_some())
            {
                j.skipped += 1;
                t.result = "skipped".into();
                continue;
            }
            let action = json!({
                "type": match j.mode.as_str() { "read" => "mark read", "move" => "move", _ => "purge" },
                "source":j.source, "value":j.destination, "job":j.job, "chunk":j.next, "slot":slot,
                "remote":t.remote, "validity":j.validity, "destinationValidity":j.destination_validity, "role":j.role
            });
            let mut msg = old.clone();
            if j.mode == "purge" {
                if a == "sample" {
                    self.erase_mail(&tx, a, id, &old, &mut ctx)?
                } else {
                    msg["pendingPurge"] = json!(j.job);
                    self.write_mail_with(&tx, a, id, Some(&old), &msg, &mut ctx)?;
                    ctx.queued.push((a.clone(), id.clone(), action));
                }
            } else {
                self.apply_with(&tx, a, id, &mut msg, &action, &mut ctx)?;
                self.write_mail_with(&tx, a, id, Some(&old), &msg, &mut ctx)?;
            }
            j.committed += 1;
            if a == "sample" {
                j.acknowledged += 1;
                t.result = "ok".into()
            } else {
                queued.push(slot);
                t.result = "queued".into();
                j.queued += 1;
            }
        }
        if ctx.queued.len() != queued.len() {
            return Err("Missing folder intent".into());
        }
        self.flush_batch_ctx(&tx, &mut ctx)?;
        if !queued.is_empty() {
            let mut seq = u64::from_be_bytes(
                tx.get(key(&["sequence", a]))?
                    .ok_or("Missing queue sequence")?
                    .try_into()
                    .map_err(|_| "Invalid sequence")?,
            );
            for slot in queued.into_iter().rev() {
                chunk.items[slot].sequence = Some(seq);
                seq -= 1;
            }
        }
        if tx.get_for_update(&tk, true)?.as_ref() != Some(&raw) {
            return Err(Box::new(FolderConflict));
        }
        tx.put(tk, self.pack(&json!(chunk)))?;
        if j.offset == chunk.items.len() {
            j.next += 1;
            j.offset = 0;
        }
        if j.committed + j.skipped > j.total || (j.next == j.chunks && j.committed + j.skipped != j.total) {
            return Err("Invalid sealed folder count".into());
        }
        j.advance();
        self.save_folder_job(&tx, &j)?;
        self.commit(tx)?;
        Ok(j)
    }
}
impl Store {
    fn receipt(
        &self,
        tx: &Tx,
        a: &str,
        p: &Value,
        lock: bool,
    ) -> Result<(FolderJob, FolderChunk, Vec<u8>, usize)> {
        let action = &p["action"];
        let id = val(action, "/job");
        let n = action["chunk"].as_u64().ok_or("Missing chunk")? as usize;
        let slot = action["slot"].as_u64().ok_or("Missing slot")? as usize;
        let tk = key(&["folder-target", a, &id, &format!("{n:016x}")]);
        let read = |k: &[u8]| {
            if lock {
                tx.get_for_update(k, true)
            } else {
                tx.get(k)
            }
        };
        let chunk: FolderChunk = self.folder_decode(&read(&tk)?.ok_or("Missing chunk")?)?;
        let j: FolderJob =
            self.folder_decode(&read(&key(&["folder-job", a, &id]))?.ok_or("Missing job")?)?;
        Self::verify_receipt(a, p, &j, &chunk, slot)?;
        Ok((j, chunk, tk, slot))
    }
    fn verify_receipt(
        a: &str,
        p: &Value,
        j: &FolderJob,
        chunk: &FolderChunk,
        slot: usize,
    ) -> Result<()> {
        let action = &p["action"];
        let id = val(action, "/job");
        let t = chunk.items.get(slot).ok_or("Missing target")?;
        if t.sequence.is_none()
            || t.sequence != p["sequence"].as_u64()
            || p["message"] != t.id
            || action["remote"] != t.remote
        {
            return Err("Invalid folder receipt".into());
        }
        if j.job != id
            || j.account != a
            || action["role"] != j.role
            || action["validity"] != j.validity
            || action["destinationValidity"] != j.destination_validity
            || action["source"] != j.source
            || action["value"] != j.destination
            || action["type"]
                != match j.mode.as_str() {
                    "read" => "mark read",
                    "move" => "move",
                    "purge" => "purge",
                    _ => return Err("Unknown folder operation".into()),
                }
        {
            return Err("Invalid folder intent".into());
        }
        Ok(())
    }
    // Journal before IPC. After a process exit "sending" requires verification,
    // including when the server committed but the receipt never reached us.
    #[cfg(test)]
    pub(crate) fn begin_delivery(&self, a: &str, p: &Value, now: i64) -> Result<Option<Value>> {
        Ok(self.dispatch_folder(a, &[p], now, |_| Ok(()))?.pop())
    }
    pub(crate) fn eligible_folder(
        &self,
        a: &str,
        pending: &[&Value],
        now: i64,
    ) -> Result<Vec<Value>> {
        self.envelope(a, pending, now, false)
    }
    fn envelope(&self, a: &str, pending: &[&Value], now: i64, journal: bool) -> Result<Vec<Value>> {
        let Some(first) = pending.first() else {
            return Ok(vec![]);
        };
        let action = &first["action"];
        let job = self.folder_job(a, &val(action, "/job"))?;
        if job.paused {
            return Ok(vec![]);
        }
        let valid = job.keep_server || self.validate_folder(&job).is_ok();
        for p in pending {
            if p["action"]["job"] != action["job"] || p["action"]["chunk"] != action["chunk"] {
                return Err("Mixed folder checkpoint".into());
            }
            let id = val(p, "/message");
            let remote = val(&p["action"], "/remote");
            if !valid
                || remote.is_empty()
                || self.remote_id(a, &remote)?.as_deref() != Some(&id)
                || self.record(a, "Mail", &id)?["remote"] != remote
            {
                self.delay_folder(
                    a,
                    p,
                    now,
                    &json!({"review":true,"error":crate::i18n::tr("Folder access or message identity changed")}),
                )?;
                return Ok(vec![]);
            }
        }
        let local = job.keep_server && self.obsolete_imap_source(&job)?;
        self.retrying(|| {
            let tx = self.tx();
            // One chunk per envelope, locked before the shared job row.
            let (mut j, mut chunk, tk, _) = self.receipt(&tx, a, first, journal)?;
            if j.paused || j.keep_server != job.keep_server {
                return Ok(vec![]);
            }
            let mut items = vec![];
            for p in pending {
                let slot = p["action"]["slot"].as_u64().ok_or("Missing slot")? as usize;
                Self::verify_receipt(a, p, &j, &chunk, slot)?;
                let t = &mut chunk.items[slot];
                if !matches!(t.result.as_str(), "queued" | "sending" | "uncertain")
                    || (!j.keep_server && t.due > now)
                {
                    continue;
                }
                let verify = t.result == "sending" || t.result == "uncertain" || j.keep_server;
                if journal && !local {
                    t.result = "sending".into();
                    t.attempts = t.attempts.saturating_add(1);
                }
                items.push(json!({
                    "sequence": p["sequence"], "remote": t.remote, "action": p["action"],
                    "verify": verify, "keepServer": j.keep_server, "localDiscard":local
                }));
            }
            if !journal || items.is_empty() || local {
                return Ok(items);
            }
            tx.put(tk, self.pack(&json!(chunk)))?;
            if j.phase == "queued" {
                j.phase = "sending".into();
            }
            j.revision += 1;
            tx.put(j.key(), self.pack(&json!(j)))?;
            tx.commit()?;
            self.publish_folder(&j);
            Ok(items)
        })
    }
    // Hold only across the fresh checkpoint and IPC handoff, never connection or reply.
    pub(crate) fn dispatch_folder(
        &self,
        a: &str,
        pending: &[&Value],
        now: i64,
        send: impl FnOnce(&[Value]) -> Result<()>,
    ) -> Result<Vec<Value>> {
        let lock = self.dispatch_lock(a);
        let _guard = lock.lock().unwrap_or_else(|e| e.into_inner());
        let items = self.envelope(a, pending, now, true)?;
        if !items.is_empty() && items[0]["localDiscard"] != true {
            send(&items)?;
        }
        Ok(items)
    }
    pub(crate) fn delay_folder(&self, a: &str, p: &Value, now: i64, r: &Value) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            let seq = p["sequence"].as_u64().ok_or("Missing sequence")?;
            let Some(raw) =
                tx.get_for_update(key(&["pending", a, &format!("{seq:016x}")]), true)?
            else {
                return Ok(());
            };
            if self.unpack(&raw)? != *p {
                return Err("Pending action changed".into());
            }
            let (mut j, mut chunk, tk, slot) = self.receipt(&tx, a, p, true)?;
            let t = &mut chunk.items[slot];
            let status = r["status"].as_u64().unwrap_or(0);
            let review = r["review"] == true
                || matches!(status, 400 | 403 | 404 | 409 | 412)
                || status == 401 && t.attempts > 1;
            if matches!(t.result.as_str(), "sending" | "uncertain") {
                t.result = if status == 429 { "queued" } else { "uncertain" }.into();
            }
            let wait = (2i64.pow(t.attempts.min(10)) + ((slot as i64 + now) % 5))
                .max(r["retryAfter"].as_i64().unwrap_or(0));
            t.due = if review { 0 } else { now.saturating_add(wait) };
            j.paused |= review;
            j.reason = r["error"]
                .as_str()
                .unwrap_or(crate::i18n::tr("Waiting for server verification"))
                .into();
            j.advance();
            if review {
                j.phase = "review".into()
            }
            tx.put(tk, self.pack(&json!(chunk)))?;
            tx.put(j.key(), self.pack(&json!(j)))?;
            tx.commit()?;
            self.publish_folder(&j);
            Ok(())
        })
    }
    pub(crate) fn settle_folder(
        &self,
        a: &str,
        k: &[u8],
        p: &Value,
        r: &Value,
    ) -> Result<Option<Value>> {
        let id = val(p, "/message");
        let action = &p["action"];
        let remote = val(action, "/remote");
        let result = self.retrying(|| {
            let tx = self.tx();
            let mk = Self::record_key(a, "Mail", &id);
            let row = tx.get_for_update(&mk, true)?;
            let Some(bytes) = tx.get_for_update(k, true)? else {
                return Ok(None);
            };
            if self.unpack(&bytes)? != *p {
                return Err("Pending action changed".into());
            }
            let old = self.unpack(&row.ok_or("Missing pending message")?)?;
            if old["remote"] != remote {
                return Err("Pending identity changed".into());
            }
            let mut ctx = WriteBatchCtx::default();
            let refused = r["refused"] == true && r["discardMissing"] != true;
            let purge = action["type"] == "purge";
            if purge && old["pendingPurge"] != action["job"] {
                return Err("Invalid purge receipt".into());
            }
            let discard_missing = r["discardMissing"] == true;
            let dirty = key(&["dirty", a, &id]);
            let count = u64::from_be_bytes(
                tx.get(&dirty)?
                    .ok_or("Missing dirty count")?
                    .try_into()
                    .map_err(|_| "Invalid dirty count")?,
            );
            if count == 0 {
                return Err("Invalid dirty count".into());
            }
            let mut later_edits = Vec::new();
            if count > 1 && (discard_missing || refused) {
                for index in self.tx_keys(&tx, key(&["pending-message", a, &id]))? {
                    let pk = tx.get(&index)?.ok_or("Missing pending index")?;
                    if pk.as_slice() <= k {
                        continue;
                    }
                    let later = self.unpack(&tx.get(&pk)?.ok_or("Missing pending edit")?)?;
                    if later["message"] != id || later["action"]["job"].is_string() {
                        return Err("Invalid pending edit".into());
                    }
                    if discard_missing {
                        tx.delete(pk)?;
                        tx.delete(index)?;
                    }
                    later_edits.push(later);
                }
                if later_edits.len() as u64 != count - 1 {
                    return Err("Incomplete pending index".into());
                }
            }
            if discard_missing {
                self.erase_mail(&tx, a, &id, &old, &mut ctx)?;
            } else if purge && !refused {
                if r["gone"] != true {
                    return Err("Missing deletion evidence".into());
                }
                self.erase_mail(&tx, a, &id, &old, &mut ctx)?;
            } else if refused {
                let mut msg = old.clone();
                msg.as_object_mut()
                    .ok_or("Invalid message")?
                    .remove("pendingPurge");
                if r["folder"].is_string() {
                    msg["folder"] = r["folder"].clone()
                }
                if r["isRead"].is_boolean() {
                    msg["isRead"] = r["isRead"].clone()
                }
                // Reapply only the affected fields. Later queue entries already exist.
                for later in later_edits {
                    match val(&later, "/action/type").as_str() {
                        "move" => msg["folder"] = later["action"]["value"].clone(),
                        "mark read" => msg["isRead"] = json!(true),
                        "mark unread" => msg["isRead"] = json!(false),
                        _ => {}
                    }
                }
                self.write_mail_with(&tx, a, &id, Some(&old), &msg, &mut ctx)?;
                if msg["folder"] != old["folder"] {
                    tx.put(self.move_mark(a, &msg, &id), b"")?;
                }
            } else {
                let new = r["remote"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .ok_or("Missing remote evidence")?;
                let moved = (action["type"] == "move").then(|| self.move_mark(a, &old, &id));
                if new != remote {
                    let rk = key(&["remote", a, new]);
                    if tx
                        .get_for_update(&rk, true)?
                        .is_some_and(|ptr| ptr != id.as_bytes())
                    {
                        return Err("Ambiguous remote identity".into());
                    }
                    tx.delete(key(&["remote", a, &remote]))?;
                    tx.put(rk, id.as_bytes())?;
                    let mut msg = old;
                    msg["remote"] = json!(new);
                    tx.put(mk, self.pack(&msg))?;
                }
                if let Some(mark) = moved {
                    tx.put(mark, b"")?;
                }
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            if tx.get_for_update(&dirty, true)?.as_deref() != Some(count.to_be_bytes().as_slice()) {
                return Err("Dirty count changed".into());
            }
            tx.delete(key(&[
                "pending-message",
                a,
                &id,
                &format!("{:016x}", p["sequence"].as_u64().ok_or("Missing sequence")?),
            ]))?;
            if count == 1 || discard_missing {
                tx.delete(dirty)?
            } else if count > 1 && !purge && !discard_missing {
                tx.put(dirty, (count - 1).to_be_bytes())?
            } else {
                return Err("Invalid dirty count".into());
            }
            tx.delete(k)?;
            let (mut j, mut chunk, tk, slot) = self.receipt(&tx, a, p, true)?;
            if discard_missing && !j.keep_server {
                return Err("Missing discard confirmation".into());
            }
            let absent = discard_missing || purge && r["evidence"] == "absent";
            chunk.items[slot].result = if refused { "failed" } else if absent { "absent" } else { "ok" }.into();
            j.queued = j.queued.checked_sub(1).ok_or("Invalid job count")?;
            if refused {
                j.failed += 1;
                j.reason = val(r, "/error")
            } else if absent {
                j.skipped += 1;
                j.committed -= 1;
            } else {
                j.acknowledged += 1;
            }
            if j.queued == 0 {
                // A pause taken while the first chunks were in flight still holds the unapplied rest.
                if j.stopped || j.next >= j.chunks {
                    j.paused = false;
                }
                if j.failed == 0 {
                    j.reason.clear()
                }
            }
            j.advance();
            tx.put(tk, self.pack(&json!(chunk)))?;
            tx.put(j.key(), self.pack(&json!(j)))?;
            self.commit(tx)?;
            Ok(Some(j))
        })?;
        result.map(|j| self.finish_folder(&j)).transpose()
    }
}
#[cfg(test)]
mod folder_checks {
    use super::*;
    #[test]
    fn folder_order_matches_synthetic_suppression_and_stable_ties() {
        let c = json!({"provider":"proton","folders":[
 {"id":"a","role":"label"},{"id":"b","role":"drafts"},{"id":"c","role":"sent"},
 {"id":"x","role":""},{"id":"y","role":""},{"id":"r","role":"inbox"},
 {"id":"s","role":"starred"},{"id":"z","name":"Folders/Snoozed"}]});
        assert_eq!(
            folder_baseline(&c),
            [
                "provider:r",
                "provider:s",
                "local:@draft",
                "provider:b",
                "provider:c",
                "local:@scheduled",
                "local:@outbox",
                "provider:z",
                "provider:x",
                "provider:y",
                "provider:a"
            ]
        );
    }
    #[test]
    fn folder_capture_failure_and_malformed_checkpoint_are_atomic() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(d.path()).unwrap();
        s.save_config(
            "sample",
            &json!({"id":"sample","provider":"sample","folders":folders()}),
        )
        .unwrap();
        s.ingest("sample", "x", json!({"folder":"Inbox","isRead":false}), &[])
            .unwrap();
        let mut b = s.folder_snapshot("sample").unwrap();
        b["folder"] = json!("provider:Inbox");
        let original = s.raw_mail_record("sample", "x").unwrap().unwrap();
        s.corrupt_mail_record("sample", "x").unwrap();
        assert!(s.start_folder("sample", &b, true, || false).is_err());
        assert!(!s.has_keys("folder-target", "sample"));
        assert!(!s.has_keys("folder-job", "sample"));
        s.restore_raw_mail_record("sample", "x", &original).unwrap();
        let j = s.start_folder("sample", &b, true, || false).unwrap();
        let job = s.folder_job("sample", &val(&j, "/job")).unwrap();
        s.db.put(job.target(0), s.pack(&json!({"version":2,"items":[]})))
            .unwrap();
        assert!(s.folder_command("sample", &j, "folder-step").is_err());
        assert_eq!(s.record("sample", "Mail", "x").unwrap()["isRead"], false);
        s.remove_account("sample").unwrap();
        assert_eq!(s.all_keys_for_account("sample"), 0);
    }
    #[test]
    fn folder_step_rechecks_edits_after_record_lock_wait() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(d.path()).unwrap();
        s.save_config(
            "sample",
            &json!({"id":"sample","provider":"sample","folders":folders()}),
        )
        .unwrap();
        s.ingest("sample", "x", json!({"folder":"Inbox","isRead":false}), &[])
            .unwrap();
        let mut b = s.folder_snapshot("sample").unwrap();
        b["folder"] = json!("provider:Inbox");
        let j = s.start_folder("sample", &b, true, || false).unwrap();
        let tx = s.tx();
        let k = Store::record_key("sample", "Mail", "x");
        let mut m = s.unpack(&tx.get_for_update(&k, true).unwrap().unwrap()).unwrap();
        std::thread::scope(|scope| {
            let worker = scope.spawn(|| s.folder_command("sample", &j, "folder-step").unwrap());
            std::thread::sleep(Duration::from_millis(75));
            m["localEdit"] = json!("newer");
            tx.put(k, s.pack(&m)).unwrap();
            tx.commit().unwrap();
            assert_eq!(worker.join().unwrap()["skipped"], 1);
        });
        assert_eq!(s.deadlocks.load(Ordering::Relaxed), 0);
    }

    #[test]
    fn folder_bytes_split_resumes_inside_frozen_chunk() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(d.path()).unwrap();
        let a = "sample";
        s.save_config(a, &json!({"id":a,"provider":"sample","folders":folders()}))
            .unwrap();
        for id in ["x", "y"] {
            s.ingest(a, id, json!({"folder":"Inbox","isRead":false}), &[])
                .unwrap();
        }
        let mut b = s.folder_snapshot(a).unwrap();
        b["folder"] = json!("provider:Inbox");
        let j = s.start_folder(a, &b, true, || false).unwrap();
        assert_eq!(j["chunks"], 1);
        for id in ["x", "y"] {
            let mut m = s.record(a, "Mail", id).unwrap();
            m["padding"] = json!("x".repeat(FOLDER_BYTES / 2));
            s.db.put(Store::record_key(a, "Mail", id), s.pack(&m))
                .unwrap();
        }
        let j = s.folder_command(a, &j, "folder-step").unwrap();
        assert_eq!(j["offset"], 1);
        assert_eq!(j["next"], 0);
        let j = s.folder_command(a, &j, "folder-step").unwrap();
        assert_eq!(j["acknowledged"], 2);
        assert_eq!(j["phase"], "complete");
    }

    fn latest_options_file(root: &Path) -> PathBuf {
        std::fs::read_dir(root.join("mail.rocks"))
            .unwrap()
            .filter_map(|e| e.ok())
            .filter_map(|e| {
                let name = e.file_name();
                let digits = name.to_str()?.strip_prefix("OPTIONS-")?;
                if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
                    return None;
                }
                Some((digits.parse::<u64>().ok()?, e.path()))
            })
            .max_by_key(|(n, _)| *n)
            .map(|(_, path)| path)
            .expect("RocksDB writes an OPTIONS-<digits> file")
    }

    fn parse_rocksdb_option(text: &str, name: &str) -> i64 {
        text.lines()
            .find_map(|line| {
                let (k, v) = line.trim().split_once('=')?;
                (k.trim() == name).then(|| v.trim().parse().unwrap())
            })
            .unwrap_or_else(|| panic!("missing {name} in RocksDB OPTIONS"))
    }

    #[test]
    fn table_cache_holds_multiple_ssts_per_shard() {
        let d = tempfile::tempdir().unwrap();
        let s = Store::open(d.path()).unwrap();
        let text = std::fs::read_to_string(latest_options_file(d.path())).unwrap();
        let max_open_files = parse_rocksdb_option(&text, "max_open_files");
        let shard_bits = parse_rocksdb_option(&text, "table_cache_numshardbits");
        assert_ne!(max_open_files, -1, "max_open_files must remain bounded");
        assert_eq!(shard_bits, 0, "table cache must be unsharded");
        let limit = effective_nofile_limit();
        // RocksDB clips max_open_files to [20, GetMaxOpenFiles()].
        let ceiling = aggregate_fd_budget(limit).map_or(MAX_OPEN_FILES_CAP as i64, |b| {
            b.min(MAX_OPEN_FILES_CAP).max(MAX_OPEN_FILES_MIN) as i64
        });
        assert!(
            (MAX_OPEN_FILES_MIN as i64..=ceiling).contains(&max_open_files),
            "max_open_files={max_open_files} outside [{MAX_OPEN_FILES_MIN}, {ceiling}] for limit={limit:?}"
        );
        #[cfg(windows)]
        assert_eq!(max_open_files, MAX_OPEN_FILES_CAP as i64);
        let table_cache = max_open_files - 10;
        let shards = 1_i64 << shard_bits;
        let per_shard = (table_cache + shards - 1) / shards;
        assert!(
            per_shard >= 10,
            "table cache would thrash SST opens: max_open_files={max_open_files}, shard_bits={shard_bits}, per_shard={per_shard}"
        );
        drop(s);
    }

    #[test]
    fn fd_pool_accounts_effective_limits_wait_and_overdraft() {
        // RocksDB 10.4.2 clamps any non-(-1) max_open_files up to 20.
        let rocksdb_effective = |requested: i32| -> u64 { requested.max(20) as u64 };

        // 1. Budget 128 (soft limit 256) with 6 overlapping stores:
        //    First takes 128 (no overdraft), next five open with effective 20
        //    each and record truthful reserved = 228 and overdraft = 100.
        let pool = FdPool::new();
        let (l1, n1) = pool.acquire_with_wait(NofileLimit::Finite(256), Duration::ZERO);
        let mut live_effective = rocksdb_effective(n1);
        assert_eq!(n1, 128);
        assert_eq!(live_effective, 128);
        assert_eq!(pool.snapshot(), (128, 0));
        let mut extras = Vec::new();
        for i in 1..=5_u64 {
            let (lease, n) = pool.acquire_with_wait(NofileLimit::Finite(256), Duration::ZERO);
            assert_eq!(n, 20);
            live_effective += rocksdb_effective(n);
            let (reserved, overdraft) = pool.snapshot();
            assert_eq!(reserved, live_effective);
            assert_eq!(overdraft, i * 20);
            extras.push((lease, rocksdb_effective(n)));
        }
        assert_eq!(live_effective, 228);
        assert_eq!(pool.snapshot(), (228, 100));
        // Releasing the first holder frees 128; remaining budget is 128 - 100 = 28 >= 20,
        // so a new store fits without adding overdraft.
        drop(l1);
        live_effective -= 128;
        assert_eq!(pool.snapshot(), (100, 100));
        let (l7, n7) = pool.acquire_with_wait(NofileLimit::Finite(256), Duration::ZERO);
        assert_eq!(n7, 28);
        live_effective += rocksdb_effective(n7);
        assert_eq!(live_effective, 128);
        assert_eq!(pool.snapshot(), (128, 100));
        // Dropping the 5 overdraft leases clears overdraft completely.
        for (lease, eff) in extras {
            drop(lease);
            live_effective -= eff;
        }
        assert_eq!(live_effective, 28);
        assert_eq!(pool.snapshot(), (28, 0));
        drop(l7);
        assert_eq!(pool.snapshot(), (0, 0));
        // Full reuse after release.
        let (reused, n_reused) = pool.acquire_with_wait(NofileLimit::Finite(256), Duration::ZERO);
        assert_eq!(n_reused, 128);
        assert_eq!(pool.snapshot(), (128, 0));
        drop(reused);
        assert_eq!(pool.snapshot(), (0, 0));

        // 2. Partial remainder (< 20): budget 264 (soft limit 392) with 6 overlapping stores.
        //    First takes 256 (8 left < 20); second opens with 20 (overdraft = 12);
        //    stores 3..6 open with 20 each (overdraft += 80 -> 92 total).
        let (a, na) = pool.acquire_with_wait(NofileLimit::Finite(392), Duration::ZERO);
        let mut eff_sum = rocksdb_effective(na);
        assert_eq!(na, 256);
        assert_eq!(pool.snapshot(), (256, 0));
        assert!(eff_sum <= 264);
        let (b, nb) = pool.acquire_with_wait(NofileLimit::Finite(392), Duration::ZERO);
        assert_eq!(nb, 20);
        eff_sum += rocksdb_effective(nb);
        assert_eq!(eff_sum, 276);
        assert_eq!(pool.snapshot(), (276, 12));
        let mut more = Vec::new();
        for i in 1..=4_u64 {
            let (lease, n) = pool.acquire_with_wait(NofileLimit::Finite(392), Duration::ZERO);
            assert_eq!(n, 20);
            eff_sum += rocksdb_effective(n);
            assert_eq!(pool.snapshot(), (eff_sum, 12 + i * 20));
            more.push(lease);
        }
        assert_eq!(eff_sum, 356);
        assert_eq!(pool.snapshot(), (356, 92));
        drop(a);
        assert_eq!(pool.snapshot(), (100, 92));
        drop(b);
        drop(more);
        assert_eq!(pool.snapshot(), (0, 0));

        // 3. Budget 896 (soft limit 1024): sum of effective limits stays <= 896 with no overdraft.
        let (s1, n1) = pool.acquire_with_wait(NofileLimit::Finite(1024), Duration::ZERO);
        let (s2, n2) = pool.acquire_with_wait(NofileLimit::Finite(1024), Duration::ZERO);
        let (s3, n3) = pool.acquire_with_wait(NofileLimit::Finite(1024), Duration::ZERO);
        let (s4, n4) = pool.acquire_with_wait(NofileLimit::Finite(1024), Duration::ZERO);
        assert_eq!((n1, n2, n3, n4), (256, 256, 256, 128));
        let sum4 = rocksdb_effective(n1)
            + rocksdb_effective(n2)
            + rocksdb_effective(n3)
            + rocksdb_effective(n4);
        assert_eq!(sum4, 896);
        assert_eq!(pool.snapshot(), (896, 0));
        drop((s1, s2));
        assert_eq!(pool.snapshot(), (384, 0));
        let (s5, n5) = pool.acquire_with_wait(NofileLimit::Finite(1024), Duration::ZERO);
        let (s6, n6) = pool.acquire_with_wait(NofileLimit::Finite(1024), Duration::ZERO);
        assert_eq!((n5, n6), (256, 256));
        assert_eq!(pool.snapshot(), (896, 0));
        drop((s3, s4, s5, s6));
        assert_eq!(pool.snapshot(), (0, 0));

        // 4. Waiting briefly avoids overdraft when a concurrent store releases in time.
        std::thread::scope(|scope| {
            let (held, n_held) = pool.acquire_with_wait(NofileLimit::Finite(256), FD_POOL_WAIT);
            assert_eq!(n_held, 128);
            let waiter = scope.spawn(|| {
                let (lease, n) = pool.acquire_with_wait(NofileLimit::Finite(256), FD_POOL_WAIT);
                assert_eq!(n, 128);
                assert_eq!(pool.snapshot(), (128, 0));
                drop(lease);
            });
            std::thread::sleep(Duration::from_millis(30));
            drop(held);
            waiter.join().unwrap();
        });
        assert_eq!(pool.snapshot(), (0, 0));

        // 5. Unknown falls back conservatively to 256 -> budget 128; Unlimited gives 256;
        //    very low limits (< 148) immediately open with effective 20 and truthful overdraft.
        let (u1, nu1) = pool.acquire_with_wait(NofileLimit::Unknown, Duration::ZERO);
        let (u2, nu2) = pool.acquire_with_wait(NofileLimit::Unknown, Duration::ZERO);
        assert_eq!((nu1, nu2), (128, 20));
        assert_eq!(pool.snapshot(), (148, 20));
        drop((u1, u2));
        assert_eq!(pool.snapshot(), (0, 0));

        let (inf1, ni1) = pool.acquire_with_wait(NofileLimit::Unlimited, Duration::ZERO);
        let (inf2, ni2) = pool.acquire_with_wait(NofileLimit::Unlimited, Duration::ZERO);
        assert_eq!((ni1, ni2), (256, 256));
        assert_eq!(pool.snapshot(), (0, 0));
        drop((inf1, inf2));

        for (low, expected_over) in [(140, 8), (128, 20), (64, 20), (0, 20)] {
            let start = std::time::Instant::now();
            let (lease, n) = pool.acquire_with_wait(NofileLimit::Finite(low), FD_POOL_WAIT);
            assert!(
                start.elapsed() < Duration::from_millis(500),
                "impossible budget must not sleep for FD_POOL_WAIT"
            );
            assert_eq!(n, 20);
            assert_eq!(pool.snapshot(), (20, expected_over));
            drop(lease);
            assert_eq!(pool.snapshot(), (0, 0));
        }

        // 6. Concurrent tests checking independent sum of effective limits across
        //    overlapping threads, both within budget (no overdraft) and under exhaustion.
        let sum_within = AtomicU64::new(0);
        let gate_within = std::sync::Barrier::new(4);
        std::thread::scope(|scope| {
            for _ in 0..4 {
                scope.spawn(|| {
                    let (lease, n) = pool.acquire_with_wait(NofileLimit::Finite(1024), FD_POOL_WAIT);
                    // Observe while every lease is held, pass both barriers, then
                    // assert: a failing assertion must never strand peers at a barrier.
                    let eff = rocksdb_effective(n);
                    sum_within.fetch_add(eff, Ordering::AcqRel);
                    gate_within.wait();
                    let (reserved, overdraft) = pool.snapshot();
                    let active = sum_within.load(Ordering::Acquire);
                    gate_within.wait();
                    drop(lease);
                    assert_eq!(n as u64, eff);
                    assert_eq!(overdraft, 0);
                    assert_eq!(active, reserved);
                    assert!(active <= 896, "effective sum {active} exceeded budget 896");
                });
            }
        });
        assert_eq!(pool.snapshot(), (0, 0));

        let sum_over = AtomicU64::new(0);
        let gate_over = std::sync::Barrier::new(6);
        std::thread::scope(|scope| {
            for _ in 0..6 {
                scope.spawn(|| {
                    let (lease, n) = pool.acquire_with_wait(NofileLimit::Finite(256), Duration::ZERO);
                    let eff = rocksdb_effective(n);
                    sum_over.fetch_add(eff, Ordering::AcqRel);
                    gate_over.wait();
                    let (reserved, overdraft) = pool.snapshot();
                    let active = sum_over.load(Ordering::Acquire);
                    gate_over.wait();
                    drop(lease);
                    assert_eq!(n as u64, eff);
                    assert_eq!(active, 228);
                    assert_eq!(reserved, active);
                    assert_eq!(overdraft, 100);
                });
            }
        });
        assert_eq!(pool.snapshot(), (0, 0));

        let limit = NofileLimit::Finite(512); // budget = 384
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..80 {
                        let (lease, n) = pool.acquire_with_wait(limit, FD_POOL_WAIT);
                        assert_eq!(n as u64, rocksdb_effective(n));
                        assert!((20..=256).contains(&n));
                        let (reserved, overdraft) = pool.snapshot();
                        if overdraft == 0 {
                            assert!(reserved <= 384, "reserved={reserved} exceeded budget 384");
                        }
                        std::thread::yield_now();
                        drop(lease);
                    }
                });
            }
        });
        assert_eq!(pool.snapshot(), (0, 0));

        let tight = NofileLimit::Finite(256); // budget = 128
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    for _ in 0..80 {
                        let (lease, n) = pool.acquire_with_wait(tight, Duration::ZERO);
                        assert_eq!(n as u64, rocksdb_effective(n));
                        assert!((20..=128).contains(&n));
                        let (reserved, overdraft) = pool.snapshot();
                        if overdraft == 0 {
                            assert!(reserved <= 128, "reserved={reserved} exceeded budget 128");
                        }
                        std::thread::yield_now();
                        drop(lease);
                    }
                });
            }
        });
        // 7. Double-spend regression at budget 384 (soft limit 512):
        //    Open 2 stores (256 + 128 = 384), then 10 overdrafts (10 * 20 = 200 -> 584).
        //    Close the first 2 stores: 200 remains reserved for the 10 live overdrafts,
        //    so new stores may only take 384 - 200 = 184 (never re-spending 384).
        let (f1, nf1) = pool.acquire_with_wait(NofileLimit::Finite(512), Duration::ZERO);
        let (f2, nf2) = pool.acquire_with_wait(NofileLimit::Finite(512), Duration::ZERO);
        assert_eq!((nf1, nf2), (256, 128));
        let mut live_eff = rocksdb_effective(nf1) + rocksdb_effective(nf2);
        assert_eq!(live_eff, 384);
        assert_eq!(pool.snapshot(), (384, 0));
        let mut over10 = Vec::new();
        for _ in 0..10 {
            let (lease, n) = pool.acquire_with_wait(NofileLimit::Finite(512), Duration::ZERO);
            assert_eq!(n, 20);
            live_eff += rocksdb_effective(n);
            over10.push(lease);
        }
        assert_eq!(live_eff, 584);
        assert_eq!(pool.snapshot(), (584, 200));
        drop((f1, f2));
        live_eff -= 384;
        assert_eq!(live_eff, 200);
        assert_eq!(pool.snapshot(), (200, 200));
        let (next1, nn1) = pool.acquire_with_wait(NofileLimit::Finite(512), Duration::ZERO);
        assert_eq!(nn1, 184);
        live_eff += rocksdb_effective(nn1);
        assert_eq!(live_eff, 384);
        assert_eq!(pool.snapshot(), (384, 200));
        let (next2, nn2) = pool.acquire_with_wait(NofileLimit::Finite(512), Duration::ZERO);
        assert_eq!(nn2, 20);
        live_eff += rocksdb_effective(nn2);
        assert_eq!(live_eff, 404);
        assert_eq!(pool.snapshot(), (404, 220));
        drop(over10);
        drop(next2);
        live_eff -= 220;
        assert_eq!(live_eff, 184);
        assert_eq!(pool.snapshot(), (184, 0));
        assert!(live_eff <= 384);
        drop(next1);
        assert_eq!(pool.snapshot(), (0, 0));
    }

    #[test]
    fn store_open_and_drop_acquire_and_release_fd_lease() {
        static TEST_POOL: FdPool = FdPool::new();
        let d1 = tempfile::tempdir().unwrap();
        let d2 = tempfile::tempdir().unwrap();
        assert_eq!(TEST_POOL.snapshot(), (0, 0));

        let s1 = Store::open_profile_with_pool(
            d1.path(),
            true,
            &TEST_POOL,
            NofileLimit::Finite(256),
            crate::vault::open_memory,
        )
        .unwrap();
        assert_eq!(TEST_POOL.snapshot(), (128, 0));
        let text = std::fs::read_to_string(latest_options_file(d1.path())).unwrap();
        let expected_opt = match effective_nofile_limit() {
            NofileLimit::Finite(soft) => 128_i64.min((soft as i64).max(20)),
            NofileLimit::Unlimited | NofileLimit::Unknown => 128,
        };
        assert_eq!(parse_rocksdb_option(&text, "max_open_files"), expected_opt);
        assert_eq!(parse_rocksdb_option(&text, "table_cache_numshardbits"), 0);

        drop(s1);
        assert_eq!(TEST_POOL.snapshot(), (0, 0));

        let s2 = Store::open_profile_with_pool(
            d2.path(),
            true,
            &TEST_POOL,
            NofileLimit::Finite(256),
            crate::vault::open_memory,
        )
        .unwrap();
        assert_eq!(TEST_POOL.snapshot(), (128, 0));
        drop(s2);
        assert_eq!(TEST_POOL.snapshot(), (0, 0));

        // A failed open must release its lease cleanly too.
        let not_a_dir = d2.path().join("file");
        std::fs::write(&not_a_dir, b"x").unwrap();
        assert!(
            Store::open_profile_with_pool(
                &not_a_dir,
                true,
                &TEST_POOL,
                NofileLimit::Finite(256),
                crate::vault::open_memory,
            )
            .is_err()
        );
        assert_eq!(TEST_POOL.snapshot(), (0, 0));
    }

    #[test]
    fn pending_purge_store_open_does_not_scan_legacy_briefs() {
        let dir = tempfile::tempdir().unwrap();
        {
            let s = Store::open(dir.path()).unwrap();
            s.save_config(
                "u",
                &json!({
                    "id": "u",
                    "email": "u@example.test",
                    "provider": "imap",
                    "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
                }),
            )
            .unwrap();
            let messages: Vec<(String, Value)> = (0..1000)
                .map(|i| {
                    let id = format!("m{i:04}");
                    let msg = json!({
                        "folder": "INBOX",
                        "subject": format!("Purging {i}"),
                        "from": {"emailAddress": {"name": "Ann", "address": "ann@example.test"}},
                        "receivedDateTime": "2026-12-10T10:00:00Z",
                        "body": {"content": format!("Body {i}")},
                        "pendingPurge": format!("job-{i}")
                    });
                    (id, msg)
                })
                .collect();
            s.ingest_many("u", messages).unwrap();
            let tx = s.tx();
            for i in 0..1000 {
                let id = format!("m{i:04}");
                let bk = key(&["brief", "u", &id]);
                let mut brief = s.unpack(&s.db.get(&bk).unwrap().unwrap()).unwrap();
                if let Some(obj) = brief.as_object_mut() {
                    obj.remove("pendingPurge");
                    obj.insert("preview".into(), json!("Waiting to delete"));
                }
                tx.put(&bk, s.pack(&brief)).unwrap();
            }
            tx.delete(key(&["settings", "pending-purge-briefs-v1"])).unwrap();
            tx.delete(key(&["settings", "pending-purge-briefs-v1-at"])).unwrap();
            tx.commit().unwrap();
        }

        let reopened = Store::open(dir.path()).unwrap();
        assert_eq!(
            reopened.pending_purge_briefs_unpacked.load(Ordering::Relaxed),
            0,
            "Store::open must not unpack briefs for pending-purge migration"
        );
        assert!(
            !reopened.pending_purge_briefs_migrated().unwrap(),
            "Store::open must leave pending-purge marker unset when briefs exist"
        );

        assert!(reopened.migrate_pending_purge_briefs(&|| false).unwrap());
        assert_eq!(
            reopened.pending_purge_briefs_unpacked.load(Ordering::Relaxed),
            1000,
            "background pass must unpack all 1000 legacy briefs"
        );
        assert!(reopened.pending_purge_briefs_migrated().unwrap());
    }

    #[test]
    fn pending_purge_migration_resumes_from_checkpoint() {
        let _ar = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        let dir = tempfile::tempdir().unwrap();
        {
            let s = Store::open(dir.path()).unwrap();
            s.save_config(
                "u",
                &json!({
                    "id": "u",
                    "email": "u@example.test",
                    "provider": "imap",
                    "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
                }),
            )
            .unwrap();
            for (idx, (id, purging)) in [("n1", false), ("p1", true), ("p2", true), ("p3", true)]
                .into_iter()
                .enumerate()
            {
                let mut msg = json!({
                    "folder": "INBOX",
                    "subject": format!("Subject {id}"),
                    "from": {"emailAddress": {"name": "Ann", "address": "ann@example.test"}},
                    "receivedDateTime": format!("2026-12-10T10:0{idx}:00Z"),
                    "body": {"content": format!("Body {id}")}
                });
                if purging {
                    msg["pendingPurge"] = json!(format!("job-{idx}"));
                }
                s.ingest("u", id, msg, &[]).unwrap();
                if purging {
                    s.simulate_legacy_pending_purge_brief("u", id).unwrap();
                }
            }
        }

        let reopened = Store::open(dir.path()).unwrap();
        assert_eq!(reopened.pending_purge_briefs_unpacked.load(Ordering::Relaxed), 0);
        // Key order is n1 < p1 < p2 < p3, so batch_size=2 processes n1 and p1 and checkpoints at p1.
        assert!(
            !reopened.migrate_pending_purge_briefs_in(2, 1, &|| false).unwrap(),
            "first bounded batch must pause after checkpointing p1"
        );
        assert!(!reopened.pending_purge_briefs_migrated().unwrap());
        assert_eq!(reopened.pending_purge_briefs_unpacked.load(Ordering::Relaxed), 2);

        let after_first = reopened.mail("u", "INBOX", "", 0, false, false, &|| false).unwrap();
        let preview_of = |entries: &[Entry], id: &str| {
            entries.iter().find(|e| e.id == id).unwrap().preview.clone()
        };
        assert_eq!(
            preview_of(&after_first, "p1"),
            crate::i18n::tr("Waiting to delete"),
            "p1 must be migrated after the first batch"
        );
        assert_eq!(
            preview_of(&after_first, "p2"),
            "Waiting to delete",
            "p2 must still be legacy before resuming"
        );
        assert_eq!(
            preview_of(&after_first, "p3"),
            "Waiting to delete",
            "p3 must still be legacy before resuming"
        );

        // Rewrite ONLY p1's brief back to legacy via direct db.put (keeping marker/checkpoint untouched).
        let bk_p1 = key(&["brief", "u", "p1"]);
        let mut p1_brief = reopened.unpack(&reopened.db.get(&bk_p1).unwrap().unwrap()).unwrap();
        p1_brief.as_object_mut().unwrap().remove("pendingPurge");
        p1_brief["preview"] = json!("Waiting to delete");
        reopened.db.put(&bk_p1, reopened.pack(&p1_brief)).unwrap();

        // Resuming to completion must start strictly after checkpoint p1, leaving p1 untouched
        // while migrating p2 and p3 and writing the completion marker.
        assert!(reopened.migrate_pending_purge_briefs(&|| false).unwrap());
        assert!(reopened.pending_purge_briefs_migrated().unwrap());

        let after_done = reopened.mail("u", "INBOX", "", 0, false, false, &|| false).unwrap();
        assert_eq!(
            preview_of(&after_done, "p1"),
            "Waiting to delete",
            "p1 must remain legacy, proving the migration resumed after the checkpoint"
        );
        let raw_p1 = reopened.unpack(&reopened.db.get(&bk_p1).unwrap().unwrap()).unwrap();
        assert_ne!(
            raw_p1["pendingPurge"],
            json!(true),
            "p1 raw brief must not be re-migrated after checkpoint resume"
        );
        assert_eq!(
            preview_of(&after_done, "p2"),
            crate::i18n::tr("Waiting to delete"),
            "p2 must be migrated on resume"
        );
        assert_eq!(
            preview_of(&after_done, "p3"),
            crate::i18n::tr("Waiting to delete"),
            "p3 must be migrated on resume"
        );
        assert_eq!(
            reopened.pending_purge_briefs_unpacked.load(Ordering::Relaxed),
            4,
            "resumed run must only unpack the remaining 2 briefs after checkpoint"
        );
    }

    #[test]
    fn pending_purge_empty_store_fast_path_skips_background_pass() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        assert!(
            store.pending_purge_briefs_migrated().unwrap(),
            "new empty profile must receive the pending-purge marker immediately in Store::open"
        );
        assert_eq!(
            store.pending_purge_briefs_unpacked.load(Ordering::Relaxed),
            0,
            "empty profile must unpack 0 briefs in Store::open"
        );
        // Passing cancelled=true proves the background pass returns immediately on the marker
        // without ever starting the scan loop.
        assert!(
            store.migrate_pending_purge_briefs(&|| true).unwrap(),
            "background pass must short-circuit on the pre-set marker without starting"
        );
        assert_eq!(
            store.pending_purge_briefs_unpacked.load(Ordering::Relaxed),
            0,
            "background pass on an empty profile must unpack 0 briefs"
        );
    }

    #[test]
    fn junk_and_picture_sender_lock_order_matches_encoded_keys_without_deadlock() {
        let a = "acct-1";
        let k_account = key(&["account", a]);
        let k_pictures = key(&["pictures", a]);
        let k_junk = key(&["junk-senders", a]);
        let k_ver = key(&["junk-version", a]);
        let k_pic_blocked = key(&["pictures-blocked", a]);
        assert!(k_account < k_pictures, "len 7 < len 8");
        assert!(k_pictures < k_junk, "len 8 < len 12");
        assert!(k_junk < k_ver, "same len 12, 's' < 'v'");
        assert!(k_ver < k_pic_blocked, "len 12 < len 16");

        let dir = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
        let account = store
            .connect_account(json!({
                "provider": "imap",
                "email": "me@example.test",
                "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
            }))
            .unwrap();
        store.pictures_allowed(&account, "race@example.test", true).unwrap();

        let s1 = store.clone();
        let a1 = account.clone();
        let t1 = std::thread::spawn(move || {
            for i in 0..40 {
                let addr = format!("s{i}@example.test");
                let _ = s1.picture_permission(&a1, &addr, Some(i % 2 == 0));
            }
        });
        let s2 = store.clone();
        let a2 = account.clone();
        let t2 = std::thread::spawn(move || {
            for i in 0..40 {
                let addr = format!("s{i}@example.test");
                let _ = s2.change_junk_senders(&a2, |list| {
                    if i % 2 == 0 {
                        list.block(&addr)
                    } else {
                        list.trust(&addr)
                    }
                });
            }
        });
        let s3 = store.clone();
        let a3 = account.clone();
        let t3 = std::thread::spawn(move || {
            for i in 0..20 {
                let senders = crate::junk::Senders {
                    blocked: vec![format!("b{i}@example.test")],
                    safe: vec![format!("ok{i}@example.test")],
                    ..Default::default()
                };
                let _ = s3.set_junk_senders_checked(&a3, &senders, None);
            }
        });
        t1.join().unwrap();
        t2.join().unwrap();
        t3.join().unwrap();
        assert_eq!(
            store.deadlocks.load(Ordering::Acquire),
            0,
            "lock order account -> pictures -> junk-senders -> junk-version must never deadlock"
        );
    }

    #[test]
    fn favorites_respect_account_removal_prune_deleted_folders_and_expose_unread_counts() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let acct = store
            .connect_account(json!({
                "email": "favs@example.test",
                "provider": "imap",
                "folders": [
                    {"id": "INBOX", "name": "Inbox", "role": "inbox"},
                    {"id": "Projects", "name": "Projects", "role": ""},
                    {"id": "Sent", "name": "Sent", "role": "sent"}
                ]
            }))
            .unwrap();

        // 1. Unread counts flow into Account::folder_unread from tabstat.
        let msg = json!({
            "id": "m1",
            "folder": "INBOX",
            "subject": "Unread test",
            "isRead": false,
            "receivedDateTime": "2026-12-17T10:00:00Z"
        });
        store.merge_remote(&acct, "m1", &msg, &[]).unwrap();
        let accounts = store.accounts().unwrap();
        let found = accounts.iter().find(|a| a.id == acct).unwrap();
        assert_eq!(found.folder_unread.get("INBOX").copied(), Some(1));
        assert_eq!(found.folder_unread.get("Projects").copied(), None);

        // 2. Saving favorites persists encrypted; deleting/renaming an IMAP folder prunes stale IDs
        //    while keeping virtual `@draft` intact!
        store
            .save_favorite_folders(
                &acct,
                &["INBOX".into(), "@draft".into(), "Projects".into()],
            )
            .unwrap();
        store
            .change_folders(
                &acct,
                Some(&json!([
                    {"id": "INBOX", "name": "Inbox", "role": "inbox"},
                    {"id": "ProjectsRenamed", "name": "ProjectsRenamed", "role": ""},
                    {"id": "Sent", "name": "Sent", "role": "sent"}
                ])),
                None,
            )
            .unwrap();
        assert_eq!(
            store.favorite_folders(&acct).unwrap(),
            Some(vec!["INBOX".to_string(), "@draft".to_string()]),
            "deleted/renamed IMAP folder must be pruned from persisted favorites"
        );
        // A delayed settings write carrying the pre-deletion snapshot must NOT resurrect "Projects".
        store
            .save_favorite_folders(
                &acct,
                &["INBOX".into(), "@draft".into(), "Projects".into()],
            )
            .unwrap();
        assert_eq!(
            store.favorite_folders(&acct).unwrap(),
            Some(vec!["INBOX".to_string(), "@draft".to_string()]),
            "delayed save_favorite_folders with stale snapshot must not resurrect deleted folders"
        );

        // 3. Removing the account deletes favorites, and a late save_favorite_folders refuses to recreate keys!
        store.remove_account(&acct).unwrap();
        assert!(
            store.save_favorite_folders(&acct, &["INBOX".into()]).is_err(),
            "late save_favorite_folders must fail after account removal"
        );
        assert_eq!(store.all_keys_for_account(&acct), 0);
    }

    /// SEC-21: Server-added calendar invitations from unknown organizers must NEVER
    /// appear in calendar views, Today views, counts, mini-month dots, or reminders
    /// until accepted; they surface in `held_invites` for review, are not deleted
    /// or declined on the server, and appear normally once accepted. Events the user
    /// created, already accepted, or from a contact, correspondent, allowed sender,
    /// or own organisation always show.
    #[test]
    fn sec21_unknown_organizer_invites_held_from_calendar_today_counts_and_reminders() {
        use crate::reminders::Backend;
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let acct = "work";
        let tenant_id = "aaaaaaaa-1111-2222-3333-444444444444";
        store
            .save_config(
                acct,
                &json!({
                    "id": acct,
                    "email": "me@contoso.test",
                    "provider": "outlook",
                    "homeId": format!("00000000-0000-0000-0000-000000000001.{tenant_id}"),
                    "tenant": {
                        "id": tenant_id,
                        "domains": ["contoso.test", "contoso.onmicrosoft.com"],
                        "consumer": false
                    }
                }),
            )
            .unwrap();

        // Populate known people: contact, correspondent, allowed sender.
        store
            .store_item(
                acct,
                "people",
                json!({
                    "displayName": "Known Contact",
                    "emailAddresses": [{"address": "contact@partner.test"}]
                }),
                false,
            )
            .unwrap();
        store
            .note_correspondents(acct, &["written@vendor.test".into()])
            .unwrap();
        store
            .pictures_allowed(acct, "allowed@service.test", true)
            .unwrap();

        store
            .set_calendars(
                acct,
                &json!([
                    {"id": "primary", "name": "Calendar", "isDefaultCalendar": true, "canEdit": true},
                    {"id": "shared-team", "name": "Team Shared", "isDefaultCalendar": false, "canEdit": true},
                    {"id": "holidays-sub", "name": "Public Holidays", "isDefaultCalendar": false, "canEdit": false}
                ]),
            )
            .unwrap();

        let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        let make_ev = |id: &str, subject: &str, org: &str, is_org: bool, resp: &str| {
            json!({
                "id": id,
                "subject": subject,
                "calendarId": "primary",
                "isOrganizer": is_org,
                "isCancelled": false,
                "isReminderOn": true,
                "reminderMinutesBeforeStart": 15,
                "responseRequested": true,
                "responseStatus": {"response": resp},
                "organizer": {"emailAddress": {"name": subject, "address": org}},
                "start": {"dateTime": "2026-12-21T10:00:00Z", "timeZone": "UTC"},
                "end": {"dateTime": "2026-12-21T11:00:00Z", "timeZone": "UTC"},
                "location": {"displayName": "Online"}
            })
        };

        // 1. Unknown stranger invite (no email needed!) -> MUST be held!
        store
            .save_item(
                acct,
                "calendar",
                make_ev("ev-stranger", "Crypto Pitch", "stranger@outside.test", false, "notResponded"),
            )
            .unwrap();
        // 2. Own created event -> always shows.
        store
            .save_item(
                acct,
                "calendar",
                make_ev("ev-own", "My Planning", "me@contoso.test", true, "organizer"),
            )
            .unwrap();
        // 2b. User-created event with no isOrganizer / organizer fields -> always shows.
        store
            .save_item(
                acct,
                "calendar",
                json!({
                    "id": "ev-no-org",
                    "subject": "Dentist",
                    "calendarId": "primary",
                    "isCancelled": false,
                    "start": {"dateTime": "2026-12-21T12:00:00Z", "timeZone": "UTC"},
                    "end": {"dateTime": "2026-12-21T13:00:00Z", "timeZone": "UTC"}
                }),
            )
            .unwrap();
        // 2c. Shared/delegate calendar event with unknown organizer -> NEVER held!
        let mut shared_ev = make_ev("ev-shared-cal", "Shared Room", "external@delegate.test", false, "notResponded");
        shared_ev["calendarId"] = json!("shared-team");
        store.save_item(acct, "calendar", shared_ev).unwrap();
        // 2d. Calendar subscription / read-only calendar event -> NEVER held!
        let mut sub_ev = make_ev("ev-subscription", "Solstice", "feed@holidays.test", false, "notResponded");
        sub_ev["calendarId"] = json!("holidays-sub");
        store.save_item(acct, "calendar", sub_ev).unwrap();
        // 2e. Broadcast event with responseRequested=false -> NEVER held!
        let mut no_rsvp = make_ev("ev-no-rsvp", "FYI Announcement", "announce@outside.test", false, "notResponded");
        no_rsvp["responseRequested"] = json!(false);
        store.save_item(acct, "calendar", no_rsvp).unwrap();
        // 2f. Event with empty responseStatus -> NEVER held!
        store
            .save_item(
                acct,
                "calendar",
                make_ev("ev-empty-resp", "Static Entry", "other@outside.test", false, ""),
            )
            .unwrap();
        // 2g. Event where user is NOT an attendee and status is `none` -> NEVER held!
        let mut not_attendee = make_ev("ev-other-attendees", "Colleague Call", "host@outside.test", false, "none");
        not_attendee["attendees"] = json!([{"emailAddress": {"name": "Alice", "address": "alice@elsewhere.test"}, "status": {"response": "none"}}]);
        store.save_item(acct, "calendar", not_attendee).unwrap();
        // 3. Already accepted invite from stranger -> shows.
        store
            .save_item(
                acct,
                "calendar",
                make_ev("ev-accepted", "Accepted Call", "stranger2@outside.test", false, "accepted"),
            )
            .unwrap();
        // 4. Invite from contact -> shows.
        store
            .save_item(
                acct,
                "calendar",
                make_ev("ev-contact", "Partner Sync", "contact@partner.test", false, "none"),
            )
            .unwrap();
        // 5. Invite from correspondent -> shows.
        store
            .save_item(
                acct,
                "calendar",
                make_ev("ev-corr", "Vendor Review", "written@vendor.test", false, "none"),
            )
            .unwrap();
        // 6. Invite from allowed sender -> shows.
        store
            .save_item(
                acct,
                "calendar",
                make_ev("ev-allowed", "Service Demo", "allowed@service.test", false, "none"),
            )
            .unwrap();
        // 7. Invite from same organisation -> shows.
        store
            .save_item(
                acct,
                "calendar",
                make_ev("ev-org", "Team Standup", "colleague@contoso.test", false, "none"),
            )
            .unwrap();

        let range = store
            .calendar_range(acct, day, day + chrono::Duration::days(1), day, "", &|| false)
            .unwrap();
        let visible_ids: Vec<&str> = range
            .day(day)
            .map(|d| d.events.iter().map(|e| e.id.as_str()).collect())
            .unwrap_or_default();
        assert!(!visible_ids.contains(&"ev-stranger"), "unknown invite must NOT appear in calendar/Today");
        for expected in [
            "ev-own",
            "ev-no-org",
            "ev-shared-cal",
            "ev-subscription",
            "ev-no-rsvp",
            "ev-empty-resp",
            "ev-other-attendees",
            "ev-accepted",
            "ev-contact",
            "ev-corr",
            "ev-allowed",
            "ev-org",
        ] {
            assert!(visible_ids.contains(&expected), "expected {expected} to be visible");
        }
        assert_eq!(range.held_invites.len(), 1);
        assert_eq!(range.held_invites[0].id, "ev-stranger");

        let month = store.month(acct, day, "", &|| false).unwrap();
        assert_eq!(month.held_invites.len(), 1);
        assert!(!month
            .day(day)
            .unwrap()
            .events
            .iter()
            .any(|e| e.id == "ev-stranger"));

        let due = store.reminders(acct).unwrap();
        assert!(
            !due.iter().any(|d| d.key.contains("ev-stranger")),
            "unknown invite must NOT schedule a reminder"
        );
        assert!(due.iter().any(|d| d.key.contains("ev-own")));

        // Event stays intact in store (not deleted or declined automatically).
        assert!(store.record(acct, "calendar", "ev-stranger").is_ok());

        // Accepting the invite makes it appear normally in calendar, counts, and reminders!
        let mut accepted = store.record(acct, "calendar", "ev-stranger").unwrap();
        accepted["responseStatus"] = json!({"response": "accepted"});
        store.save_item(acct, "calendar", accepted).unwrap();

        let range_after = store
            .calendar_range(acct, day, day + chrono::Duration::days(1), day, "", &|| false)
            .unwrap();
        assert!(range_after.held_invites.is_empty());
        assert!(range_after
            .day(day)
            .unwrap()
            .events
            .iter()
            .any(|e| e.id == "ev-stranger"));
        assert!(store
            .reminders(acct)
            .unwrap()
            .iter()
            .any(|d| d.key.contains("ev-stranger")));

        // Consumer account (outlook.com): another outlook.com stranger is NOT "own organisation"!
        let consumer = "personal";
        store
            .save_config(
                consumer,
                &json!({"id": consumer, "email": "me@outlook.com", "provider": "outlook"}),
            )
            .unwrap();
        store
            .save_item(
                consumer,
                "calendar",
                make_ev("ev-spam", "Free Prize", "spammer@outlook.com", false, "notResponded"),
            )
            .unwrap();
        let c_range = store
            .calendar_range(consumer, day, day + chrono::Duration::days(1), day, "", &|| false)
            .unwrap();
        assert!(c_range.day(day).map_or(true, |d| d.events.is_empty()));
        assert!(!c_range.mini_event_days.contains(&day), "held invite must not add mini-month dot/count");
        assert_eq!(c_range.held_invites.len(), 1);
        assert!(store.reminders(consumer).unwrap().is_empty());
    }

    /// SEC-16: Picture proxy and "ask before loading pictures from unknown senders"
    /// settings default to off and round-trip across store restarts (encrypted).
    #[test]
    fn sec16_picture_privacy_settings_persist() {
        let dir = tempfile::tempdir().unwrap();
        {
            let store = Store::open(dir.path()).unwrap();
            assert!(!store.ask_pictures_unknown_senders().unwrap());
            assert_eq!(store.picture_proxy().unwrap(), "");
            assert!(store.set_picture_proxy("ftp://proxy.local:21").is_err());

            store.set_ask_pictures_unknown_senders(true).unwrap();
            let norm = store.set_picture_proxy("socks5://127.0.0.1:9050").unwrap();
            assert_eq!(norm, "socks5h://127.0.0.1:9050");
        }
        {
            let store = Store::open(dir.path()).unwrap();
            assert!(store.ask_pictures_unknown_senders().unwrap());
            assert_eq!(store.picture_proxy().unwrap(), "socks5h://127.0.0.1:9050");
            assert_eq!(store.set_picture_proxy("").unwrap(), "");
            store.set_ask_pictures_unknown_senders(false).unwrap();
        }
        let store = Store::open(dir.path()).unwrap();
        assert!(!store.ask_pictures_unknown_senders().unwrap());
        assert_eq!(store.picture_proxy().unwrap(), "");
    }

    #[test]
    fn sec21_held_invites_sort_chronologically_by_rfc3339_start() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let acct = "work";
        store
            .save_config(
                acct,
                &json!({"id": acct, "email": "me@contoso.test", "provider": "outlook"}),
            )
            .unwrap();
        let mk = |id: &str, start: &str, end: &str, tz: &str| {
            json!({
                "id": id,
                "subject": id,
                "calendarId": "primary",
                "isOrganizer": false,
                "isCancelled": false,
                "responseRequested": true,
                "responseStatus": {"response": "notResponded"},
                "organizer": {"emailAddress": {"name": "Stranger", "address": "stranger@outside.test"}},
                "start": {"dateTime": start, "timeZone": tz},
                "end": {"dateTime": end, "timeZone": tz}
            })
        };
        store.save_item(acct, "calendar", mk("ev-jan", "2027-01-05T09:00:00Z", "2027-01-05T10:00:00Z", "UTC")).unwrap();
        // Timezone-less Graph UTC timestamp (07:30Z) must sort ahead of 08:00Z RFC 3339.
        store.save_item(acct, "calendar", mk("ev-graph-utc", "2026-12-21T07:30:00.0000000", "2026-12-21T08:00:00.0000000", "UTC")).unwrap();
        // RFC 3339 with explicit offset (+03:00 -> 08:00Z).
        store.save_item(acct, "calendar", mk("ev-dec-early", "2026-12-21T11:00:00+03:00", "2026-12-21T12:00:00+03:00", "UTC")).unwrap();
        // Timezone-less Graph Eastern Standard Time (05:00 EST -> 10:00Z) must sort between 08:00Z and 15:00Z.
        store.save_item(acct, "calendar", mk("ev-graph-est", "2026-12-21T05:00:00.0000000", "2026-12-21T06:00:00.0000000", "Eastern Standard Time")).unwrap();
        store.save_item(acct, "calendar", mk("ev-dec-late", "2026-12-21T15:00:00Z", "2026-12-21T16:00:00Z", "UTC")).unwrap();

        let day = chrono::NaiveDate::from_ymd_opt(2026, 12, 21).unwrap();
        let range = store
            .calendar_range(acct, day, day + chrono::Duration::days(1), day, "", &|| false)
            .unwrap();
        let ids: Vec<&str> = range.held_invites.iter().map(|h| h.id.as_str()).collect();
        assert_eq!(ids, vec!["ev-graph-utc", "ev-dec-early", "ev-graph-est", "ev-dec-late", "ev-jan"]);
    }

    #[test]
    fn contact_name_lookalike_allows_identical_cyrillic_and_greek_and_flags_mixed_script() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let acct = store
            .connect_account(json!({
                "provider": "imap",
                "email": "me@example.test",
                "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
            }))
            .unwrap();
        store
            .store_item(
                &acct,
                "people",
                json!({
                    "id": "c-ru",
                    "displayName": "Анна",
                    "emailAddresses": [{"address": "anna@old.example"}]
                }),
                false,
            )
            .unwrap();
        store
            .store_item(
                &acct,
                "people",
                json!({
                    "id": "c-gr",
                    "displayName": "Αλέξης",
                    "emailAddresses": [{"address": "alexis@old.example"}]
                }),
                false,
            )
            .unwrap();
        store
            .store_item(
                &acct,
                "people",
                json!({
                    "id": "c-en",
                    "displayName": "Anna",
                    "emailAddresses": [{"address": "anna.en@old.example"}]
                }),
                false,
            )
            .unwrap();

        // Identical Cyrillic or Greek contact writing from a new address is NOT a look-alike.
        assert_eq!(
            store.contact_name_lookalike(&acct, "Анна", "anna@new.example"),
            None
        );
        assert_eq!(
            store.contact_name_lookalike(&acct, "анна", "anna@new.example"),
            None
        );
        assert_eq!(
            store.contact_name_lookalike(&acct, "Αλέξης", "alexis@new.example"),
            None
        );

        // Mixed-script spoofs ARE still flagged.
        assert_eq!(
            store.contact_name_lookalike(&acct, "A\u{043D}\u{043D}\u{0430}", "spoof@evil.example"),
            Some("Анна".into())
        );
        assert_eq!(
            store.contact_name_lookalike(&acct, "\u{0410}nna", "spoof@evil.example"),
            Some("Anna".into())
        );
    }

    #[test]
    fn known_domain_matcher_caches_idn_contact_lookups() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let acct = store
            .connect_account(json!({
                "provider": "imap",
                "email": "me@example.test",
                "folders": [{"id": "INBOX", "name": "Inbox", "role": "inbox"}]
            }))
            .unwrap();
        store
            .store_item(
                &acct,
                "people",
                json!({
                    "id": "c-aco",
                    "displayName": "Aco Support",
                    "emailAddresses": [{"address": "help@aco.com"}]
                }),
                false,
            )
            .unwrap();
        let matcher = store.known_domain_matcher(&acct);
        let (spoof_skel, spoof_ascii) =
            crate::lookalike::domain_skeleton_and_ascii("\u{0430}\u{0441}\u{043E}.com").unwrap();
        assert!(matcher.matches(&spoof_skel, &spoof_ascii));
        // Second call hits the per-message cache and agrees.
        assert!(matcher.matches(&spoof_skel, &spoof_ascii));
        // Exact same ASCII domain does not self-match.
        assert!(!matcher.matches("aco.com", "aco.com"));
        assert!(matcher.contact_domains.borrow().is_some());
    }
}

#[cfg(test)]
mod review_probe_tests {
    use super::*;

    /// Mail stored before summaries kept their folder (2026-12-12) and not
    /// touched since: the sender index made for it must still find it.
    #[test]
    fn probe_sweep_finds_mail_whose_summary_predates_the_folder_field() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        s.save_config("a", &json!({"id":"a","email":"me@x.test","provider":"imap","folders":[
            {"id":"Inbox","name":"Inbox","role":"inbox"},{"id":"News","name":"News","role":""}]})).unwrap();
        s.ingest("a", "old", json!({"folder":"Inbox","subject":"x","receivedDateTime":"2026-11-01T00:00:00Z",
            "from":{"emailAddress":{"name":"P","address":"p@shop.test"}}}), &[]).unwrap();
        let bkey = key(&["brief", "a", "old"]);
        let mut brief = s.unpack(&s.db.get(&bkey).unwrap().unwrap()).unwrap();
        brief.as_object_mut().unwrap().remove("folder");
        s.db.put(&bkey, s.pack(&brief)).unwrap();
        s.forget_sender_index_for_test();
        let now = chrono::DateTime::parse_from_rfc3339("2026-12-22T00:00:00Z").unwrap().timestamp_micros();
        let spec = json!({"folder":"Inbox","sender":"p@shop.test","destination":"News","action":"move","scope":"All messages"});
        assert_eq!(s.preview_sweep("a", &spec, now).unwrap()["count"], 1, "main's folder list finds it");
    }

    /// Non-rule lists (drafts and Outbox) must stream pagination without
    /// materializing every record in RocksDB up front.
    #[test]
    fn non_rule_lists_stream_pagination_without_full_materialization() {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        let folders = json!([{"id":"Inbox","name":"Inbox","role":"inbox"}]);
        s.save_config("a", &json!({"id":"a","email":"a@x.test","provider":"imap","folders":folders})).unwrap();
        s.save_config("b", &json!({"id":"b","email":"b@x.test","provider":"imap","folders":folders})).unwrap();
        for i in 0..60 {
            let d = json!({
                "id": format!("d{i:03}"),
                "subject": format!("Draft {i:03}"),
                "to": "x@example.test"
            });
            s.db.put(Store::record_key("a", "drafts", &format!("d{i:03}")), s.pack(&d)).unwrap();
            let o = json!({
                "id": format!("o{i:03}"),
                "subject": format!("Outbox {i:03}"),
                "to": "x@example.test",
                "outbox": true
            });
            s.db.put(Store::record_key("b", "drafts", &format!("o{i:03}")), s.pack(&o)).unwrap();
        }
        // Corrupt the final draft and final outbox record (past PAGE + 1).
        // Streaming page 0 must stop at PAGE + 1 without ever reading/unpacking them.
        s.db.put(Store::record_key("a", "drafts", "d059"), b"not valid json").unwrap();
        s.db.put(Store::record_key("b", "drafts", "o059"), b"not valid json").unwrap();

        let drafts_p0 = s.items("a", "drafts", "", 0, &|| false).unwrap();
        assert_eq!(drafts_p0.len(), PAGE + 1, "drafts page 0 streams up to PAGE + 1");
        assert_eq!(drafts_p0[0].id, "d000");

        let outbox_p0 = s.items("b", "waiting", "", 0, &|| false).unwrap();
        assert_eq!(outbox_p0.len(), PAGE + 1, "outbox page 0 streams up to PAGE + 1");
        assert_eq!(outbox_p0[0].id, "o000");

        // Restoring the last records lets page 1 return the remaining items cleanly.
        let d59 = json!({"id":"d059","subject":"Draft 059","to":"x@example.test"});
        let o59 = json!({"id":"o059","subject":"Outbox 059","to":"x@example.test","outbox":true});
        s.db.put(Store::record_key("a", "drafts", "d059"), s.pack(&d59)).unwrap();
        s.db.put(Store::record_key("b", "drafts", "o059"), s.pack(&o59)).unwrap();
        assert_eq!(s.items("a", "drafts", "", 1, &|| false).unwrap().len(), 10);
        assert_eq!(s.items("b", "waiting", "", 1, &|| false).unwrap().len(), 10);
    }
}
