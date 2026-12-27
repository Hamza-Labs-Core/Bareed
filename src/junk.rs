//! Junk email: each account's Junk Email folder, and its blocked and safe
//! senders. The lists are Bareed's own, kept encrypted per account like the
//! signature. Mail from a blocked sender that sync brings into the inbox is
//! moved to Junk, and the move goes to the server through the change queue;
//! mail from a safe sender is never moved to Junk by Bareed, by the lists or
//! by a rule.
//!
//! Precedence: an exact address beats a domain entry (`@example.com`), so a
//! blocked address in a safe domain is blocked and a safe address in a
//! blocked domain is safe; at the same level a safe entry beats a blocked
//! one. Blocking or trusting one address never removes a domain entry.
//!
//! Mail Bareed moves to Junk on sync is remembered (see [`identity`]), so a
//! server rule that moves it back to the inbox doesn't start a loop: the same
//! message is filtered at most once.
//!
//! Microsoft Graph reports a message as junk or not junk (`reportMessage`),
//! but has no API for Outlook's own blocked and safe senders lists, so those
//! are managed in Outlook on the web.
pub mod newsletter;
use crate::store::val;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashSet;

/// The folder role Bareed gives an account's Junk Email folder.
pub const ROLE: &str = "junk";
/// The most addresses one list keeps.
pub const MAX_ENTRIES: usize = 5000;
/// Entries shown per page in the Junk email settings editor so the text box
/// stays small and responsive even at MAX_ENTRIES.
pub const PAGE_SIZE: usize = 100;
/// Shown with the lists of a Microsoft account.
pub const MICROSOFT_NOTE: &str = "Bareed moves mail from blocked senders to Junk Email after each sync, and never moves mail from safe senders there. Outlook's own blocked and safe senders lists aren't available to apps; manage them in Outlook on the web under Settings > Mail > Junk email.";
/// Shown with the lists of any other account.
pub const NOTE: &str = "Bareed moves mail from blocked senders to Junk after each sync, and never moves mail from safe senders there. Enter one address per line or separate with commas. An entry like @example.com covers a whole domain; an address listed on its own beats its domain's entry.";
/// How long Bareed remembers a message it moved to Junk on sync.
pub const FILTERED_DAYS: i64 = 90;

/// Unmodified raw sender address straight from a message header or UI input (T1 & T2).
/// Distinct type from [`TrustKey`] so callers cannot accidentally pass a pre-lowercased
/// or pre-cleaned string into a trust or block check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RawSender<'a>(&'a str);

/// Validated, trust-eligible normalized sender key (T2).
/// Can ONLY be constructed from a [`RawSender`] containing zero hidden, bidi,
/// control, full-width, or spoofing characters.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct TrustKey(String);

/// Result of classifying a [`RawSender`] for trust decisions (X3):
/// distinguishes a missing/blank `From` header from a forbidden/spoofed sender.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SenderCheck {
    Empty,
    Trusted(TrustKey),
    Forbidden,
}

impl<'a> RawSender<'a> {
    pub fn new(raw: &'a str) -> Self {
        Self(raw)
    }

    pub fn from_message(msg: &'a Value) -> Self {
        Self(
            msg.pointer("/from/emailAddress/address")
                .and_then(Value::as_str)
                .unwrap_or(""),
        )
    }

    pub fn as_raw(&self) -> &'a str {
        self.0
    }

    /// Classifies this sender for trust decisions (X3):
    /// - `Empty`: missing or ASCII-space-only header (not a spoofed sender)
    /// - `Trusted(key)`: clean sender eligible for trust decisions
    /// - `Forbidden`: contains hidden, bidi, control, full-width, or spoofing characters
    pub fn check_trust(&self) -> SenderCheck {
        if self.0.is_empty() || self.0.chars().all(|c| c == ' ') {
            return SenderCheck::Empty;
        }
        match self.trust_key() {
            Some(k) => SenderCheck::Trusted(k),
            None => SenderCheck::Forbidden,
        }
    }

    /// Returns `Some(TrustKey)` ONLY if the unmodified raw sender has no hidden,
    /// bidi, control, full-width, or spoofing characters (T2). Used by every
    /// trust check (safe senders, load-pictures, contacts, correspondents,
    /// trust-granting rules).
    pub fn trust_key(&self) -> Option<TrustKey> {
        if self.0.chars().any(crate::avatar::is_confusable_email_char) {
            return None;
        }
        let cleaned = clean_raw(self.0);
        if cleaned.is_empty()
            || cleaned.len() > 320
            || cleaned.chars().any(crate::avatar::is_confusable_email_char)
        {
            return None;
        }
        Some(TrustKey(cleaned.to_lowercase()))
    }

    /// Returns `Some(TrustKey)` ONLY if the unmodified raw sender is a clean,
    /// structurally valid email address eligible for trust matching.
    pub fn trust_address(&self) -> Option<TrustKey> {
        normalize_address(self.0).map(TrustKey)
    }

    /// Returns the denial/block comparison address: accepts clean addresses AND
    /// strips hidden/bidi/control chars and folds spoofing look-alikes so an
    /// attacker can never evade a block list (T1 & T2).
    pub fn block_key(&self) -> Option<String> {
        normalize_address(self.0).or_else(|| denial_normalize_address(self.0))
    }

    /// Returns the exact entry to store when the user explicitly blocks THIS sender (X2):
    /// - For a clean address, its normalized `TrustKey` (`user@example.com`).
    /// - For a confusable/look-alike sender (e.g. `\u{212A}ate@example.com` or `b\u{200B}ad@evil.test`),
    ///   its non-spoofing-folded raw form (`\u{212A}ate@example.com`) so blocking it REALLY blocks
    ///   that attacker without folding into and blocking an innocent clean user (`kate@example.com`)!
    pub fn block_store_entry(&self) -> Option<String> {
        if let Some(tk) = self.trust_address() {
            return Some(tk.as_str().to_owned());
        }
        self.block_key()?;
        let cleaned = clean_raw(self.0);
        if cleaned.is_empty()
            || cleaned.len() > 320
            || cleaned.contains(['\0', '\r', '\n'])
        {
            return None;
        }
        Some(crate::rules::fold_address_raw(cleaned))
    }
}

impl TrustKey {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// An account's blocked and safe senders: addresses, or domains written
/// `@example.com`, lower case.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Senders {
    #[serde(default)]
    pub blocked: Vec<String>,
    #[serde(default)]
    pub safe: Vec<String>,
    #[serde(default, skip_serializing_if = "Policy::is_default")]
    pub policy: Policy,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Policy {
    pub safe_only: bool,
    pub contacts: bool,
    pub lists: Vec<String>,
}

impl Policy {
    fn is_default(&self) -> bool {
        self == &Self::default()
    }

    pub fn parse_lists(text: &str) -> Result<Vec<String>, &'static str> {
        let mut lists = Vec::new();
        let mut seen = HashSet::new();
        for item in text
            .split([',', ';', '\n', '\r'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let id =
                list_id(item).ok_or("Enter a valid mailing list ID, such as news.example.org.")?;
            if seen.insert(id.clone()) {
                lists.push(id);
            }
            if lists.len() > MAX_ENTRIES {
                return Err(SAFE_FULL);
            }
        }
        Ok(lists)
    }
}

fn list_id(value: &str) -> Option<String> {
    let id = value
        .rsplit_once('<')
        .map_or(Some(value), |(_, v)| v.strip_suffix('>'))?;
    (id.len() <= 255
        && valid_domain(id)
        && id
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c)))
    .then(|| id.to_ascii_lowercase())
}

impl Senders {
    // A List-Id is a filtering hint only. It never grants remote content access.
    pub fn safe_message(&self, msg: &Value, contact: bool) -> bool {
        let raw = RawSender::from_message(msg);
        if let Some(blocked) = self.verdict_raw(raw) {
            return !blocked;
        }
        raw.trust_address().is_some()
            && ((self.policy.contacts && contact)
                || (!self.policy.lists.is_empty()
                    && crate::rules::header_values(msg, "List-Id")
                        .iter()
                        .filter_map(|v| list_id(v))
                        .any(|id| self.policy.lists.contains(&id))))
    }
}

/// Strips outer whitespace, angle brackets, quotes and an optional `mailto:`
/// prefix.
fn clean_raw(raw: &str) -> &str {
    let mut e = raw.trim().trim_matches(['<', '>', '"', '\'']).trim();
    if e.get(..7).is_some_and(|p| p.eq_ignore_ascii_case("mailto:")) {
        e = e[7..].trim().trim_matches(['<', '>', '"', '\'']).trim();
    }
    e
}
/// Whether `domain` (already lower case) has at least two non-empty, well-formed
/// labels (no leading/trailing dot, no empty `..` label, no leading/trailing
/// hyphen in a label).
fn valid_domain(domain: &str) -> bool {
    if domain.is_empty()
        || !domain.contains('.')
        || domain.starts_with('.')
        || domain.ends_with('.')
    {
        return false;
    }
    domain.split('.').all(|label| {
        !label.is_empty()
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label
                .chars()
                .all(|c| !c.is_whitespace() && !c.is_control() && !matches!(c, '@' | '<' | '>' | '"' | '\'' | ',' | ';'))
    })
}
/// Validates and normalizes one email address across every path: trims,
/// strips surrounding angle brackets/quotes and `mailto:`, rejects empty
/// labels, leading/trailing dots, multiple `@`, whitespace, control chars,
/// and hidden/bidi/look-alike confusable characters (R2), and lowercases the address.
pub fn normalize_address(raw: &str) -> Option<String> {
    let e = clean_raw(raw);
    if e.is_empty()
        || e.len() > 320
        || e.chars()
            .any(|c| c.is_whitespace() || c.is_control() || crate::avatar::is_confusable_email_char(c))
    {
        return None;
    }
    let (local, domain) = e.split_once('@')?;
    if local.is_empty()
        || local.starts_with('.')
        || local.ends_with('.')
        || local.contains("..")
        || local.chars().any(|c| matches!(c, '<' | '>' | '"' | '\'' | ',' | ';'))
        || domain.contains('@')
    {
        return None;
    }
    let domain = domain.to_lowercase();
    if !valid_domain(&domain) {
        return None;
    }
    Some(format!("{}@{domain}", local.to_lowercase()))
}
/// Normalizes an address for DENIAL/BLOCK matching only (never for granting trust):
/// strips hidden format/bidi/control characters and folds full-width ASCII and
/// compatibility ASCII lookalikes so attackers cannot evade blocked senders or
/// blocked domains by inserting hidden or look-alike characters (R2).
pub(crate) fn denial_normalize_address(raw: &str) -> Option<String> {
    let cleaned: String = clean_raw(raw)
        .chars()
        .filter(|&c| !crate::avatar::is_email_format_char(c) && !c.is_control())
        .map(|c| match c {
            '\u{FF01}'..='\u{FF5E}' => char::from_u32(c as u32 - 0xFEE0).unwrap_or(c),
            '\u{212A}' => 'k',
            '\u{017F}' => 's',
            other => other,
        })
        .collect();
    normalize_address(&cleaned)
}
/// One list entry as Bareed keeps it (`user@example.com` or `@example.com`),
/// or None for text that is neither a valid address nor a valid domain.
fn entry(raw: &str) -> Option<String> {
    let e = clean_raw(raw);
    if e.is_empty()
        || e.len() > 320
        || e.chars()
            .any(|c| c.is_whitespace() || c.is_control() || crate::avatar::is_confusable_email_char(c))
    {
        return None;
    }
    if let Some(rest) = e.strip_prefix('@') {
        let domain = rest.to_lowercase();
        return valid_domain(&domain).then(|| format!("@{domain}"));
    }
    if e.contains('@') {
        return normalize_address(e);
    }
    let domain = e.to_lowercase();
    valid_domain(&domain).then(|| format!("@{domain}"))
}
/// One blocked-list entry: accepts clean addresses/domains AND preserves stored
/// confusable blocked addresses (`\u{212A}ate@example.com`) without folding them into
/// an innocent user's address (X2).
fn entry_for_blocked(raw: &str) -> Option<String> {
    entry(raw).or_else(|| RawSender::new(raw).block_store_entry())
}
/// Whether list entry `e` covers `address` (normalized lower case): the same
/// address, or an address in the domain or one of its subdomains.
fn covers(e: &str, address: &str) -> bool {
    match e.strip_prefix('@') {
        Some(domain) => address
            .rsplit_once('@')
            .is_some_and(|(_, d)| d == domain || d.ends_with(&format!(".{domain}"))),
        None => e == address,
    }
}
impl Senders {
    /// The entries in `text`, separated by commas, semicolons, spaces or
    /// lines; duplicates and invalid entries are left out, in linear time.
    pub fn parse(text: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for e in text.split([',', ';', '\n', '\r', ' ', '\t']).filter_map(entry) {
            if out.len() >= MAX_ENTRIES {
                break;
            }
            if seen.insert(e.clone()) {
                out.push(e);
            }
        }
        out
    }
    fn parse_blocked(text: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut seen: HashSet<String> = HashSet::new();
        for e in text
            .split([',', ';', '\n', '\r', ' ', '\t'])
            .filter_map(entry_for_blocked)
        {
            if out.len() >= MAX_ENTRIES {
                break;
            }
            if seen.insert(e.clone()) {
                out.push(e);
            }
        }
        out
    }
    /// The lists from the settings form. An entry in both stays safe only.
    pub fn from_text(blocked: &str, safe: &str) -> Self {
        let safe = Self::parse(safe);
        let safe_set: HashSet<&str> = safe.iter().map(String::as_str).collect();
        let blocked = Self::parse_blocked(blocked)
            .into_iter()
            .filter(|e| !safe_set.contains(e.as_str()))
            .collect();
        Self {
            blocked,
            safe,
            ..Default::default()
        }
    }
    /// Some(true) for a blocked sender, Some(false) for a safe one: an exact
    /// address entry decides first, then the domain entries; at each level
    /// safe beats blocked.
    ///
    /// Security direction (T1, T2, X2): takes [`RawSender`] directly. Addresses
    /// containing hidden, bidi, control, full-width, or spoofing characters
    /// NEVER match `safe` (exact or domain), while matching `blocked` either by
    /// their exact raw stored entry (e.g. `\u{212A}ate@example.com`) OR via
    /// `RawSender::block_key` (so blocking `bad@evil.test` still blocks `b\u{200B}ad@evil.test`).
    fn verdict_raw(&self, raw: RawSender<'_>) -> Option<bool> {
        if let Some(a) = raw.trust_address() {
            let a = a.as_str();
            if self.safe.iter().any(|e| e == a) {
                return Some(false);
            }
            if self.blocked.iter().any(|e| e == a) {
                return Some(true);
            }
            let domain = |list: &[String]| list.iter().any(|e| e.starts_with('@') && covers(e, a));
            if domain(&self.safe) {
                return Some(false);
            }
            return domain(&self.blocked).then_some(true);
        }
        if let Some(exact) = raw.block_store_entry() {
            if self.blocked.iter().any(|e| e == &exact) {
                return Some(true);
            }
        }
        let d = raw.block_key()?;
        if self.blocked.iter().any(|e| e == &d) {
            return Some(true);
        }
        self.blocked
            .iter()
            .any(|e| e.starts_with('@') && covers(e, &d))
            .then_some(true)
    }
    /// The single trust decision on `Senders`: true iff `raw` is trust-eligible
    /// and covered by `safe` (with exact-over-domain precedence).
    pub fn sender_may_be_trusted(&self, raw: RawSender<'_>) -> bool {
        self.verdict_raw(raw) == Some(false)
    }
    /// The single block decision on `Senders`: true iff `raw` (including hidden
    /// or spoofing look-alike variants) is covered by `blocked`.
    pub fn sender_is_blocked(&self, raw: RawSender<'_>) -> bool {
        self.verdict_raw(raw) == Some(true)
    }
    pub fn is_safe(&self, address: &str) -> bool {
        self.sender_may_be_trusted(RawSender::new(address))
    }
    pub fn is_blocked(&self, address: &str) -> bool {
        self.sender_is_blocked(RawSender::new(address))
    }
    /// If `address` is blocked by a domain entry (e.g. `@example.com`) rather than
    /// an exact address entry, returns that matching domain entry.
    pub fn blocking_domain(&self, address: &str) -> Option<&str> {
        let raw = RawSender::new(address);
        if !self.sender_is_blocked(raw) {
            return None;
        }
        if let Some(exact) = raw.block_store_entry() {
            if self.blocked.iter().any(|e| e == &exact) {
                return None;
            }
        }
        let a = raw.block_key()?;
        if self.blocked.iter().any(|e| e == &a) {
            return None;
        }
        self.blocked
            .iter()
            .find(|e| e.starts_with('@') && covers(e, &a))
            .map(String::as_str)
    }
    /// Blocks one [`RawSender`] (X2): stores the clean `TrustKey` for normal senders
    /// or the non-spoofing-folded raw form for confusables so blocking a look-alike
    /// attacker really blocks them without blocking an innocent user.
    pub fn block_raw(&mut self, raw: RawSender<'_>) -> Result<(), &'static str> {
        let e = raw.block_store_entry().ok_or(NO_ADDRESS)?;
        if !self.blocked.contains(&e) && self.blocked.len() >= MAX_ENTRIES {
            return Err(BLOCKED_FULL);
        }
        if raw.trust_address().is_some() {
            self.safe.retain(|s| s != &e);
        }
        if !self.blocked.contains(&e) {
            self.blocked.push(e);
        }
        Ok(())
    }
    /// Removes one [`RawSender`] from the blocked list (X2).
    pub fn unblock_raw(&mut self, raw: RawSender<'_>) {
        if let Some(e) = raw.block_store_entry() {
            self.blocked.retain(|b| b != &e);
        }
    }
    /// Trusts one [`RawSender`] (X2): refuses confusable/hidden-character senders.
    pub fn trust_raw(&mut self, raw: RawSender<'_>) -> Result<(), &'static str> {
        let e = raw.trust_address().ok_or(NO_ADDRESS)?.as_str().to_owned();
        if !self.safe.contains(&e) && self.safe.len() >= MAX_ENTRIES {
            return Err(SAFE_FULL);
        }
        self.blocked.retain(|b| b != &e);
        if !self.safe.contains(&e) {
            self.safe.push(e);
        }
        Ok(())
    }
    /// Blocks one address: it joins the blocked senders and leaves the safe
    /// ones. A safe domain entry stays; the address entry beats it.
    pub fn block(&mut self, address: &str) -> Result<(), &'static str> {
        self.block_raw(RawSender::new(address))
    }
    /// Trusts one address: it joins the safe senders and leaves the blocked
    /// ones. A blocked domain entry stays; the address entry beats it.
    pub fn trust(&mut self, address: &str) -> Result<(), &'static str> {
        self.trust_raw(RawSender::new(address))
    }
}
/// Paged editor state for large blocked/safe sender lists so each multi-line
/// editor holds at most `PAGE_SIZE` entries at a time.
#[derive(Clone, Debug, Default)]
pub struct PagedSenders {
    pub policy: Policy,
    pub blocked: Vec<String>,
    pub safe: Vec<String>,
    pub page: usize,
    pub version: u64,
}
impl PagedSenders {
    pub fn new(senders: &Senders, version: u64) -> Self {
        Self {
            policy: senders.policy.clone(),
            blocked: senders.blocked.clone(),
            safe: senders.safe.clone(),
            page: 0,
            version,
        }
    }
    pub fn page_count(&self) -> usize {
        let longest = self.blocked.len().max(self.safe.len());
        longest.div_ceil(PAGE_SIZE).max(1)
    }
    fn slice(list: &[String], page: usize) -> (usize, usize) {
        let start = (page * PAGE_SIZE).min(list.len());
        let end = (start + PAGE_SIZE).min(list.len());
        (start, end)
    }
    pub fn blocked_page(&self) -> String {
        let (s, e) = Self::slice(&self.blocked, self.page);
        self.blocked[s..e].join("\n")
    }
    pub fn safe_page(&self) -> String {
        let (s, e) = Self::slice(&self.safe, self.page);
        self.safe[s..e].join("\n")
    }
    pub fn label(base: &str, total: usize, page: usize, pages: usize) -> String {
        let base_t = crate::i18n::tr_str(base);
        if pages <= 1 {
            return base_t;
        }
        let start = (page * PAGE_SIZE).min(total);
        let end = (start + PAGE_SIZE).min(total);
        if start == end {
            crate::i18n::tr_fmt(
                "{} (page {} of {}, {} total)",
                &[&base_t, &(page + 1), &pages, &total],
            )
        } else {
            crate::i18n::tr_fmt(
                "{} ({}–{} of {}, page {} of {})",
                &[&base_t, &(start + 1), &end, &total, &(page + 1), &pages],
            )
        }
    }
    fn splice_list(
        list: &[String],
        page: usize,
        text: &str,
        full_err: &'static str,
    ) -> std::result::Result<Vec<String>, &'static str> {
        let (start, end) = Self::slice(list, page);
        let edited = text.split([',', ';', '\n', '\r', ' ', '\t']).filter_map(entry);
        let mut merged = Vec::with_capacity(list.len().saturating_sub(end - start));
        let mut seen = HashSet::new();
        for item in list[..start]
            .iter()
            .cloned()
            .chain(edited)
            .chain(list[end..].iter().cloned())
        {
            if seen.insert(item.clone()) {
                if merged.len() >= MAX_ENTRIES {
                    return Err(full_err);
                }
                merged.push(item);
            }
        }
        Ok(merged)
    }
    /// Splices edits made to the current page back into both lists in O(N),
    /// deduplicating and rejecting edits that would exceed `MAX_ENTRIES`
    /// instead of silently truncating tail pages. Cross-list safe-over-blocked
    /// precedence is deferred to [`Self::into_senders`].
    pub fn apply_page(&mut self, blocked_text: &str, safe_text: &str) -> std::result::Result<(), &'static str> {
        let new_safe = Self::splice_list(&self.safe, self.page, safe_text, SAFE_FULL)?;
        let new_blocked = Self::splice_list(&self.blocked, self.page, blocked_text, BLOCKED_FULL)?;
        self.safe = new_safe;
        self.blocked = new_blocked;
        let pages = self.page_count();
        if self.page >= pages {
            self.page = pages - 1;
        }
        Ok(())
    }
    pub fn into_senders(self) -> Senders {
        let safe_set: HashSet<&str> = self.safe.iter().map(String::as_str).collect();
        let blocked = self
            .blocked
            .iter()
            .filter(|e| !safe_set.contains(e.as_str()))
            .cloned()
            .collect();
        Senders {
            blocked,
            safe: self.safe,
            policy: self.policy,
        }
    }
}
pub const NO_ADDRESS: &str = "This message has no sender address Bareed can block or trust.";
pub const BLOCKED_FULL: &str =
    "The blocked senders list is full (5,000 entries). Remove some under Accounts → Junk email or More → Junk email options…, or block a whole domain.";
pub const SAFE_FULL: &str =
    "The safe senders list is full (5,000 entries). Remove some under Accounts → Junk email or More → Junk email options…, or trust a whole domain.";

/// A message's normalized sender address, or empty if absent/invalid.
pub fn sender(msg: &Value) -> String {
    normalize_address(&val(msg, "/from/emailAddress/address")).unwrap_or_default()
}
/// The move that puts a message in Junk; `report` tells Microsoft (see
/// `provider::graph`), for the user's own Junk and Not junk only. Whether
/// the server needs the folder created first is decided when the change
/// queue replays the move (see [`synthetic`]), whatever made it.
pub fn move_to(folder: &str, report: Option<&str>) -> Value {
    let mut action = json!({"type":"move","value":folder});
    if let Some(report) = report {
        action["report"] = json!(report);
    }
    action
}
/// What happens to a message sync just brought into the inbox, given the
/// actions the rules chose: a safe sender's mail is never moved to Junk, and
/// a blocked sender's goes there last, whatever the rules did before, unless
/// Bareed moved this very message to Junk `before` (a server rule may have
/// moved it back). Returns the actions and whether a move to Junk was added.
#[cfg(test)]
pub fn filter(
    actions: Vec<Value>,
    msg: &Value,
    senders: &Senders,
    junk: Option<&str>,
    before: bool,
) -> (Vec<Value>, bool) {
    filter_incoming(actions, msg, senders, junk, before, false)
}
pub fn filter_incoming(
    mut actions: Vec<Value>,
    msg: &Value,
    senders: &Senders,
    junk: Option<&str>,
    before: bool,
    contact: bool,
) -> (Vec<Value>, bool) {
    let Some(junk) = junk.filter(|j| !j.is_empty()) else {
        return (actions, false);
    };
    // T1: pass the unmodified RawSender straight to block & trust checks so hidden-char
    // blocked senders never become "" via sender(msg) and slip past into Inbox.
    let raw = RawSender::from_message(msg);
    let block = !spare_known(&mut actions, msg, senders, junk, contact)
        && !before
        && (senders.policy.safe_only || senders.sender_is_blocked(raw));
    if block {
        actions.push(move_to(junk, None));
    }
    (actions, block)
}
/// The unhashed identity basis of a message that survives a move between
/// folders: its normalized Message-ID, or without one its sender, date and
/// subject.
pub fn identity_basis(msg: &Value) -> String {
    let id = val(msg, "/internetMessageId").trim().to_lowercase();
    if id.is_empty() {
        let from = sender(msg);
        let from = if from.is_empty() {
            RawSender::from_message(msg).as_raw().trim().to_owned()
        } else {
            from
        };
        format!("from:{from}\n{}\n{}", val(msg, "/receivedDateTime"), val(msg, "/subject"))
    } else {
        format!("id:{id}")
    }
}
/// A message's keyed identity for `junk-filtered` records, using HMAC-SHA256
/// with the store's `search_key` so keys on disk reveal neither Message-IDs
/// nor sender/subject hashes.
pub fn identity(key: &[u8], msg: &Value) -> String {
    use hmac::{Hmac, Mac};
    use sha2::Sha256;
    let basis = identity_basis(msg);
    let mut mac = Hmac::<Sha256>::new_from_slice(key).unwrap();
    mac.update(b"junk-filtered\0");
    mac.update(basis.as_bytes());
    format!("{:x}", mac.finalize().into_bytes())
}
/// Legacy unkeyed SHA-256 identity used by profiles before HMAC migration.
pub fn legacy_identity(msg: &Value) -> String {
    use sha2::{Digest, Sha256};
    format!("{:x}", Sha256::digest(identity_basis(msg).as_bytes()))
}
/// Whether a move target refers to the account's Junk folder (including Graph's
/// well-known `"junkemail"` alias so rules saved before folder ID resolution
/// cannot bypass `spare_safe`).
pub fn is_junk_destination(target: &str, junk: &str) -> bool {
    !junk.is_empty() && (target == junk || target.eq_ignore_ascii_case("junkemail"))
}
/// Drops the moves to Junk folder `junk` from a safe sender's actions;
/// returns whether the sender is safe.
#[cfg(test)]
pub fn spare_safe(actions: &mut Vec<Value>, msg: &Value, senders: &Senders, junk: &str) -> bool {
    spare_known(actions, msg, senders, junk, false)
}
pub fn spare_known(
    actions: &mut Vec<Value>,
    msg: &Value,
    senders: &Senders,
    junk: &str,
    contact: bool,
) -> bool {
    let safe = senders.safe_message(msg, contact);
    if safe {
        actions.retain(|a| {
            !(a["type"] == "move" && a["value"].as_str().is_some_and(|v| is_junk_destination(v, junk)))
        });
    }
    safe
}

/// The folder Bareed treats as Junk when a provider lists none: an existing
/// `spam`-role folder (upgraded from 0.6.3) or unroled top-level junk folder
/// is promoted to `role: "junk"` instead of creating a duplicate; otherwise
/// Graph's well-known name (resolved to its real ID on sync/move) or a
/// synthetic `"Junk"` folder for IMAP.
pub fn ensure_folder(provider: &str, folders: &mut Value) {
    let Some(list) = folders.as_array_mut() else { return };
    if list.iter().any(|f| f["role"] == ROLE) {
        return;
    }
    // Upgrading from 0.6.3: IMAP saved "Spam" with role "spam".
    if let Some(f) = list.iter_mut().find(|f| val(f, "/role").eq_ignore_ascii_case("spam")) {
        f["role"] = json!(ROLE);
        return;
    }
    let (id, name) = match provider {
        "outlook" => ("junkemail", "Junk Email"),
        "proton-native" => ("4", "Spam"),
        _ => ("Junk", "Junk"),
    };
    // A folder of that name (or another top-level junk/spam name) the provider
    // listed is the one, whatever its role was.
    if let Some(f) = list
        .iter_mut()
        .find(|f| val(f, "/role").is_empty() && val(f, "/name").eq_ignore_ascii_case(name))
    {
        f["role"] = json!(ROLE);
        return;
    }
    if let Some(f) = list
        .iter_mut()
        .find(|f| val(f, "/role").is_empty() && junk_name(&val(f, "/name"), ""))
    {
        f["role"] = json!(ROLE);
        return;
    }
    // A local archive has no server on which to create a missing folder.
    if provider == "local" {
        return;
    }
    let mut folder = json!({"id":id,"name":name,"role":ROLE});
    if !matches!(provider, "outlook" | "proton-native") {
        folder["synthetic"] = json!(true);
    }
    list.push(folder);
}
/// The ID of an account's Junk folder when the server may not have it yet
/// (see [`ensure_folder`]): a move there asks the server to create it.
pub fn synthetic(config: &Value) -> Option<String> {
    let mut folders = config["folders"].clone();
    if !folders.is_array() {
        folders = json!([]);
    }
    ensure_folder(&val(config, "/provider"), &mut folders);
    folders.as_array()?.iter().find(|f| f["role"] == ROLE && f["synthetic"] == true).map(|f| val(f, "/id"))
}
/// Whether an IMAP folder is a usual junk folder at the top of the personal
/// namespace `prefix` (such as "Junk", or "INBOX.Junk" where the namespace
/// is "INBOX."), never a user's folder nested deeper.
pub fn junk_name(name: &str, prefix: &str) -> bool {
    let leaf = match name.get(..prefix.len()) {
        Some(head) if head.eq_ignore_ascii_case(prefix) => &name[prefix.len()..],
        _ => return false,
    };
    matches!(
        leaf.to_lowercase().as_str(),
        "junk" | "spam" | "junk email" | "junk e-mail" | "junk mail" | "bulk mail"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(address: &str) -> Value {
        json!({"from":{"emailAddress":{"name":"X","address":address}}})
    }

    #[test]
    fn strict_filter_does_not_grant_picture_trust_or_override_explicit_blocks() {
        let mut senders = Senders::from_text("bad@safe.test", "@safe.test");
        senders.policy.safe_only = true;
        senders.policy.contacts = true;
        senders.policy.lists = Policy::parse_lists("News.Example.org, news.example.org").unwrap();
        assert_eq!(senders.policy.lists, ["news.example.org"]);
        assert!(Policy::parse_lists("not a list").is_err());
        for (sender, contact, list, safe) in [
            ("bad@safe.test", true, true, false),
            ("person@x.test", true, false, true),
            ("person@x.test", false, false, false),
            ("person@x.test", false, true, true),
            ("pe\u{200B}rson@x.test", true, true, false),
        ] {
            let mut msg = from(sender);
            if list {
                msg["ruleHeaders"] = json!([["List-Id", "News <news.example.org>"]]);
            }
            let (_, moved) = filter_incoming(vec![], &msg, &senders, Some("junk"), false, contact);
            assert_eq!(moved, !safe);
            assert!(!senders.is_safe(sender));
            assert!(!filter_incoming(vec![], &msg, &senders, Some("junk"), true, contact).1);
        }
    }

    #[test]
    fn lists_keep_addresses_and_domains_once_in_lower_case() {
        assert_eq!(
            Senders::parse("Bad@Spam.test, <bad@spam.test>; @Ads.Example.com\nexample.org not-an-address a@b @x"),
            ["bad@spam.test", "@ads.example.com", "@example.org"]
        );
        let s = Senders::from_text("a@x.test, b@x.test", "b@x.test");
        assert_eq!(s.blocked, ["a@x.test"]);
        assert_eq!(s.safe, ["b@x.test"]);
    }

    #[test]
    fn safe_senders_win_over_blocked_ones() {
        let s = Senders {
            blocked: vec!["@spam.test".into(), "me@x.test".into()],
            safe: vec!["friend@spam.test".into()],
            ..Default::default()
        };
        assert!(s.is_blocked("anyone@spam.test"));
        assert!(s.is_blocked("x@mail.spam.test"), "subdomains are covered");
        assert!(!s.is_blocked("x@notspam.test"));
        assert!(!s.is_blocked("Friend@Spam.test"));
        assert!(s.is_safe("friend@spam.test"));
        assert!(!s.is_blocked(""));
    }

    #[test]
    fn blocking_and_trusting_move_an_address_between_the_lists() {
        let mut s = Senders::default();
        s.trust("Pal@x.test").unwrap();
        s.block("pal@x.test").unwrap();
        assert_eq!(
            s,
            Senders {
                blocked: vec!["pal@x.test".into()],
                safe: vec![],
                ..Default::default()
            }
        );
        s.trust("pal@x.test").unwrap();
        assert_eq!(
            s,
            Senders {
                blocked: vec![],
                safe: vec!["pal@x.test".into()],
                ..Default::default()
            }
        );
        assert_eq!(s.block(""), Err(NO_ADDRESS));
        assert_eq!(s.trust("@x.test"), Err(NO_ADDRESS));
    }

    #[test]
    fn an_address_entry_is_an_exception_to_its_domain_and_never_removes_it() {
        // Blocking one address in a safe domain keeps the domain safe.
        let mut s = Senders {
            blocked: vec![],
            safe: vec!["@example.com".into()],
            ..Default::default()
        };
        s.block("bad@example.com").unwrap();
        assert_eq!(s, Senders { blocked: vec!["bad@example.com".into()], safe: vec!["@example.com".into()], ..Default::default() });
        assert!(s.is_blocked("bad@example.com"), "the address beats its safe domain");
        assert!(s.is_safe("good@example.com") && !s.is_blocked("good@example.com"));
        assert!(s.is_safe("x@mail.example.com"));
        // Trusting one address in a blocked domain keeps the domain blocked.
        let mut s = Senders {
            blocked: vec!["@spam.test".into()],
            safe: vec![],
            ..Default::default()
        };
        s.trust("friend@spam.test").unwrap();
        assert_eq!(
            s,
            Senders {
                blocked: vec!["@spam.test".into()],
                safe: vec!["friend@spam.test".into()],
                ..Default::default()
            }
        );
        assert!(s.is_safe("friend@spam.test") && !s.is_blocked("friend@spam.test"));
        assert!(s.is_blocked("other@spam.test"));
        // At the same level safe beats blocked.
        let both = Senders {
            blocked: vec!["a@x.test".into(), "@y.test".into()],
            safe: vec!["a@x.test".into(), "@y.test".into()],
            ..Default::default()
        };
        assert!(both.is_safe("a@x.test") && !both.is_blocked("a@x.test"));
        assert!(both.is_safe("b@y.test") && !both.is_blocked("b@y.test"));
    }

    #[test]
    fn a_full_list_refuses_a_new_entry_and_changes_neither_list() {
        let full = |prefix: &str| (0..MAX_ENTRIES).map(|i| format!("{prefix}{i}@full.test")).collect::<Vec<_>>();
        let mut s = Senders { blocked: full("b"), safe: vec!["pal@x.test".into()], ..Default::default() };
        let before = s.clone();
        assert_eq!(s.block("pal@x.test"), Err(BLOCKED_FULL));
        assert_eq!(s, before, "the safe entry stays when the block can't be kept");
        s.block("b7@full.test").unwrap();
        assert_eq!(s, before, "an address already blocked needs no room");
        let mut s = Senders {
            blocked: vec!["pal@x.test".into()],
            safe: full("s"),
            ..Default::default()
        };
        let before = s.clone();
        assert_eq!(s.trust("pal@x.test"), Err(SAFE_FULL));
        assert_eq!(s, before);
    }

    #[test]
    fn a_message_keeps_its_identity_across_folders() {
        let key = [7u8; 32];
        let other_key = [9u8; 32];
        let m = |id: &str, subject: &str| {
            json!({"internetMessageId":id,"subject":subject,"receivedDateTime":"2026-12-10T08:00:00+00:00",
                "from":{"emailAddress":{"address":"Bad@X.test"}},"folder":"INBOX","remote":"r1"})
        };
        let mut moved = m("<A@x.test>", "Offer");
        moved["folder"] = json!("Junk");
        moved["remote"] = json!("r2");
        assert_eq!(identity(&key, &m("<a@x.test>", "Offer")), identity(&key, &moved));
        assert_ne!(identity(&key, &m("<a@x.test>", "Offer")), identity(&other_key, &moved), "keyed with search_key");
        assert_ne!(identity(&key, &m("<a@x.test>", "Offer")), identity(&key, &m("<b@x.test>", "Offer")));
        // Without a Message-ID: sender, date and subject.
        assert_eq!(identity(&key, &m("", "Offer")), identity(&key, &m("", "Offer")));
        assert_ne!(identity(&key, &m("", "Offer")), identity(&key, &m("", "Other")));
        assert!(!identity(&key, &m("", "Offer")).contains("bad@x.test"));
    }

    #[test]
    fn sync_moves_blocked_mail_last_and_safe_mail_never() {
        let s = Senders {
            blocked: vec!["bad@x.test".into(), "pal@x.test".into()],
            safe: vec!["pal@x.test".into()],
            ..Default::default()
        };
        let rule_move = json!({"type":"move","value":"Archive"});
        let to_junk = filter(vec![rule_move.clone()], &from("BAD@x.test"), &s, Some("J"), false);
        assert_eq!(to_junk, (vec![rule_move.clone(), move_to("J", None)], true));
        assert_eq!(move_to("J", None), json!({"type":"move","value":"J"}));
        // Moved to Junk once already: not again.
        assert_eq!(filter(vec![rule_move.clone()], &from("BAD@x.test"), &s, Some("J"), true), (vec![rule_move.clone()], false));
        // A rule moving a safe sender's mail to Junk is dropped; others stay.
        let flag = json!({"type":"flag"});
        let kept = filter(vec![flag.clone(), json!({"type":"move","value":"J"})], &from("pal@x.test"), &s, Some("J"), false);
        assert_eq!(kept, (vec![flag.clone()], false));
        assert_eq!(filter(vec![flag.clone()], &from("other@x.test"), &s, Some("J"), false), (vec![flag.clone()], false));
        assert_eq!(filter(vec![], &from("bad@x.test"), &s, None, false), (Vec::<Value>::new(), false));
    }

    #[test]
    fn local_archives_only_use_junk_folders_present_in_the_source() {
        let mut folders = json!([{"id":"Work","name":"Work","role":""}]);
        let original = folders.clone();
        ensure_folder("local", &mut folders);
        assert_eq!(folders, original);
        assert_eq!(
            synthetic(&json!({"provider":"local","folders":folders})),
            None
        );

        let mut listed = json!([{"id":"Junk","name":"Junk","role":""}]);
        ensure_folder("local", &mut listed);
        assert_eq!(listed, json!([{"id":"Junk","name":"Junk","role":"junk"}]));
    }

    #[test]
    fn every_account_gets_a_junk_folder() {
        let mut graph = json!([{"id":"AQ1","name":"Inbox","role":"inbox"}]);
        ensure_folder("outlook", &mut graph);
        assert_eq!(graph[1], json!({"id":"junkemail","name":"Junk Email","role":"junk"}));
        let mut listed = json!([{"id":"I","name":"INBOX","role":"inbox"},{"id":"Junk","name":"Junk","role":""}]);
        ensure_folder("imap", &mut listed);
        assert_eq!(listed.as_array().unwrap().len(), 2);
        assert_eq!(listed[1]["role"], "junk");
        let mut flagged = json!([{"id":"[Gmail]/Spam","name":"[Gmail]/Spam","role":"junk"}]);
        let before = flagged.clone();
        ensure_folder("imap", &mut flagged);
        assert_eq!(flagged, before);
        let mut none = json!([{"id":"INBOX","name":"INBOX","role":"inbox"}]);
        ensure_folder("proton", &mut none);
        assert_eq!(none[1], json!({"id":"Junk","name":"Junk","role":"junk","synthetic":true}));
        let mut proton_native = json!([{"id":"0","name":"Inbox","role":"inbox"}]);
        ensure_folder("proton-native", &mut proton_native);
        assert_eq!(proton_native[1], json!({"id":"4","name":"Spam","role":"junk"}));
        assert_eq!(synthetic(&json!({"provider":"proton-native","folders":[]})), None);
        assert_eq!(synthetic(&json!({"provider":"imap","folders":[]})).as_deref(), Some("Junk"));
        assert_eq!(synthetic(&json!({"provider":"imap","folders":listed})), None);
        assert_eq!(synthetic(&json!({"provider":"outlook","folders":[]})), None);
    }

    #[test]
    fn only_a_top_level_folder_of_the_personal_namespace_is_named_junk() {
        assert!(junk_name("Junk", ""));
        assert!(junk_name("Junk E-mail", ""));
        assert!(junk_name("INBOX.Spam", "INBOX."));
        assert!(junk_name("inbox.junk", "INBOX."));
        assert!(!junk_name("INBOX.Spam", ""), "nested under INBOX without an INBOX. namespace");
        assert!(!junk_name("Projects/Spam", ""));
        assert!(!junk_name("INBOX.Projects.Spam", "INBOX."));
        assert!(!junk_name("Junk", "INBOX."), "outside the personal namespace");
        assert!(!junk_name("Spam.Reports", ""));
    }

    #[test]
    fn upgrading_from_0_6_3_maps_spam_role_to_junk_without_duplicate() {
        let mut upgraded = json!([
            {"id":"INBOX","name":"INBOX","role":"inbox"},
            {"id":"Spam","name":"Spam","role":"spam"}
        ]);
        ensure_folder("imap", &mut upgraded);
        assert_eq!(upgraded.as_array().unwrap().len(), 2, "no duplicate Junk folder");
        assert_eq!(upgraded[1], json!({"id":"Spam","name":"Spam","role":"junk"}));
        let mut unroled_spam = json!([
            {"id":"INBOX","name":"INBOX","role":"inbox"},
            {"id":"Spam","name":"Spam","role":""}
        ]);
        ensure_folder("imap", &mut unroled_spam);
        assert_eq!(unroled_spam.as_array().unwrap().len(), 2);
        assert_eq!(unroled_spam[1]["role"], "junk");
    }

    #[test]
    fn address_validation_rejects_bad_dots_and_normalizes_consistently() {
        for bad in [
            "",
            "user@.example.com",
            "user@example.com.",
            "user@a..b.com",
            "@.example.com",
            "@example.com.",
            "@a..b.com",
            ".user@example.com",
            "user.@example.com",
            "u..ser@example.com",
            "a@b@example.com",
            "user@-bad.com",
            "user@bad-.com",
            "user@localhost",
            "user @example.com",
        ] {
            assert_eq!(normalize_address(bad), None, "normalize_address({bad})");
            if !bad.starts_with('@') && !bad.contains(' ') {
                assert!(Senders::parse(bad).is_empty(), "parse({bad})");
            }
        }
        for bad_domain in ["@.example.com", "@example.com.", "@a..b.com", "@-bad.com", "@bad-.com"] {
            assert!(Senders::parse(bad_domain).is_empty(), "parse({bad_domain})");
        }
        // Consistent normalization across every entry point.
        for raw in ["  <User.Name@Sub.Example.COM> ", "mailto:User.Name@Sub.Example.COM", "\"user.name@sub.example.com\""] {
            assert_eq!(normalize_address(raw).as_deref(), Some("user.name@sub.example.com"), "{raw}");
            assert_eq!(Senders::parse(raw), ["user.name@sub.example.com"], "{raw}");
            assert_eq!(sender(&from(raw)), "user.name@sub.example.com", "{raw}");
        }
        let s = Senders {
            blocked: vec!["user.name@sub.example.com".into()],
            safe: vec![],
            ..Default::default()
        };
        assert!(s.is_blocked("  <User.Name@Sub.Example.COM> "));
        assert!(s.is_blocked("mailto:User.Name@Sub.Example.COM"));
    }

    #[test]
    fn parsing_and_paging_5000_senders_is_linear_and_preserves_all_pages() {
        let mut raw_blocked = String::new();
        let mut raw_safe = String::new();
        for i in 0..MAX_ENTRIES {
            raw_blocked.push_str(&format!("b{i}@spam.test, b{i}@spam.test\n"));
        }
        raw_blocked.push_str("overlap@safe.test\n");
        for i in 0..500 {
            raw_safe.push_str(&format!("s{i}@safe.test\n"));
        }
        raw_safe.push_str("overlap@safe.test\n");
        let parsed = Senders::from_text(&raw_blocked, &raw_safe);
        assert_eq!(parsed.blocked.len(), MAX_ENTRIES);
        assert_eq!(parsed.safe.len(), 501);
        assert!(!parsed.blocked.contains(&"overlap@safe.test".to_owned()));

        let mut paged = PagedSenders::new(&parsed, 3);
        assert_eq!(paged.page_count(), MAX_ENTRIES / PAGE_SIZE);
        assert_eq!(paged.blocked_page().lines().count(), PAGE_SIZE);
        assert!(paged.blocked_page().len() < 4096, "page stays small for the UI editor");
        // Edit page 1 (entries 100..200): replace with a single address.
        paged.page = 1;
        paged.apply_page("edited@page1.test", &paged.safe_page()).unwrap();
        let final_lists = paged.into_senders();
        assert_eq!(final_lists.blocked.len(), MAX_ENTRIES - PAGE_SIZE + 1);
        assert_eq!(final_lists.blocked[0], "b0@spam.test", "page 0 untouched");
        assert_eq!(final_lists.blocked[100], "edited@page1.test");
        assert_eq!(final_lists.blocked[101], "b200@spam.test", "pages 2..49 untouched");
    }

    #[test]
    fn spare_safe_recognizes_graph_junkemail_alias() {
        let s = Senders {
            blocked: vec![],
            safe: vec!["friend@x.test".into()],
            ..Default::default()
        };
        let mut actions = vec![
            json!({"type":"flag"}),
            json!({"type":"move","value":"junkemail"}),
            json!({"type":"move","value":"real-junk-id"}),
        ];
        assert!(spare_safe(&mut actions, &from("friend@x.test"), &s, "real-junk-id"));
        assert_eq!(actions, [json!({"type":"flag"})]);
    }

    #[test]
    fn clean_raw_handles_multibyte_utf8_and_mailto_brackets() {
        for (raw, want) in [
            ("info@münchen.de", "info@münchen.de"),
            ("иван@example.com", "иван@example.com"),
            ("ü@example.com", "ü@example.com"),
            ("😀@example.com", "😀@example.com"),
            ("mailto:<a@b.c>", "a@b.c"),
            ("MAILTO:\"<User@Example.COM>\"", "user@example.com"),
            ("<mailto:User@Example.COM>", "user@example.com"),
            ("mailto:'info@münchen.de'", "info@münchen.de"),
        ] {
            assert_eq!(normalize_address(raw).as_deref(), Some(want), "{raw}");
            assert_eq!(Senders::parse(raw), [want], "{raw}");
        }
    }

    #[test]
    fn paged_senders_rejects_overflow_and_defers_cross_list_removal() {
        let blocked: Vec<String> = (0..MAX_ENTRIES).map(|i| format!("b{i}@spam.test")).collect();
        let safe: Vec<String> = (0..MAX_ENTRIES).map(|i| format!("s{i}@safe.test")).collect();
        let mut paged = PagedSenders::new(&Senders { blocked, safe, ..Default::default() }, 5);
        let original = paged.clone();
        // Adding one more unique entry to page 0 of a full blocked list fails
        // with BLOCKED_FULL and leaves PagedSenders untouched (no tail truncation).
        let extra_blocked = format!("{}\noverflow@spam.test", paged.blocked_page());
        assert_eq!(paged.apply_page(&extra_blocked, &paged.safe_page()), Err(BLOCKED_FULL));
        assert_eq!(paged.blocked, original.blocked);
        assert_eq!(paged.safe, original.safe);
        // Same for safe list overflow.
        let extra_safe = format!("{}\noverflow@safe.test", paged.safe_page());
        assert_eq!(paged.apply_page(&paged.blocked_page(), &extra_safe), Err(SAFE_FULL));
        assert_eq!(paged.blocked, original.blocked);
        assert_eq!(paged.safe, original.safe);
        // A duplicate of an existing entry does not overflow.
        let dup_blocked = format!("{}\nb0@spam.test", paged.blocked_page());
        assert_eq!(paged.apply_page(&dup_blocked, &paged.safe_page()), Ok(()));
        assert_eq!(paged.blocked.len(), MAX_ENTRIES);

        // Cross-list removal is deferred to into_senders(), not done mid-paging.
        let mut small = PagedSenders::new(
            &Senders {
                blocked: vec!["overlap@x.test".into(), "stay@x.test".into()],
                safe: vec![],
                ..Default::default()
            },
            1,
        );
        small.apply_page(&small.blocked_page(), "overlap@x.test").unwrap();
        assert!(small.blocked.contains(&"overlap@x.test".to_owned()), "kept while editing pages");
        let saved = small.into_senders();
        assert_eq!(saved.safe, ["overlap@x.test"]);
        assert_eq!(saved.blocked, ["stay@x.test"]);
    }

    #[test]
    fn r2_confusable_addresses_never_match_safe_but_still_match_blocked() {
        let senders = Senders {
            blocked: vec!["bad@evil.test".into(), "@blocked.test".into()],
            safe: vec![
                "alice@safe.test".into(),
                "kate@safe.test".into(),
                "@safe.test".into(),
            ],
            ..Default::default()
        };

        // Trust (safe senders / safe domains): MUST NEVER match addresses with hidden or look-alike chars!
        for confusable_safe in [
            "a\u{200B}lice@safe.test",
            "alice@sa\u{200B}fe.test",
            "\u{202E}alice@safe.test",
            "\u{212A}ate@safe.test",
            "\u{FF41}lice@safe.test",
            "bob@safe.test\u{200B}",
            "a\u{00AD}lice@safe.test",
        ] {
            assert!(
                !senders.is_safe(confusable_safe),
                "safe list must NOT match confusable address {confusable_safe:?}"
            );
        }

        // Block (blocked senders / blocked domains): MUST STILL match so attackers cannot evade blocks!
        for confusable_blocked in [
            "b\u{200B}ad@evil.test",
            "bad@ev\u{200B}il.test",
            "\u{202E}bad@evil.test",
            "b\u{00AD}ad@evil.test",
            "\u{FF42}ad@evil.test",
            "anyone@blo\u{200B}cked.test",
            "a\u{200B}nyone@blocked.test",
            "anyone@sub.blo\u{200B}cked.test",
        ] {
            assert!(
                senders.is_blocked(confusable_blocked),
                "block list MUST STILL match confusable address {confusable_blocked:?}"
            );
        }
        assert_eq!(
            senders.blocking_domain("anyone@blo\u{200B}cked.test"),
            Some("@blocked.test"),
            "blocking_domain must report matching domain even with hidden chars"
        );

        // Even when an exact clean address is safe under a blocked domain, a confusable
        // look-alike of that address must NOT inherit safe status and MUST stay blocked!
        let mixed = Senders {
            blocked: vec!["@evil.test".into()],
            safe: vec!["friend@evil.test".into()],
            ..Default::default()
        };
        assert!(mixed.is_safe("friend@evil.test"));
        assert!(!mixed.is_safe("f\u{200B}riend@evil.test"));
        assert!(mixed.is_blocked("f\u{200B}riend@evil.test"));

        // Store load-pictures allowances (trust) vs picture blocks (denial):
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path()).unwrap();
        store.seed().unwrap();
        let acct = store.accounts().unwrap()[0].id.clone();
        store.pictures_allowed(&acct, "kate@safe.test", true).unwrap();
        store.note_correspondents(&acct, &["kate@safe.test".into()]).unwrap();
        store.picture_permission(&acct, "bad@evil.test", Some(false)).unwrap();

        assert!(store.pictures_allowed(&acct, "kate@safe.test", false).unwrap());
        assert!(
            !store.pictures_allowed(&acct, "\u{212A}ate@safe.test", false).unwrap(),
            "Kelvin look-alike must NOT match load-pictures allowance"
        );
        assert!(
            !store.pictures_allowed(&acct, "k\u{200B}ate@safe.test", false).unwrap(),
            "ZWSP look-alike must NOT match load-pictures allowance"
        );
        assert!(
            !store.is_correspondent(&acct, "\u{212A}ate@safe.test").unwrap(),
            "Kelvin look-alike must NOT match correspondent trust"
        );
        assert!(
            store.is_picture_blocked(&acct, "b\u{200B}ad@evil.test").unwrap(),
            "ZWSP look-alike must STILL match picture block list"
        );
    }

    #[test]
    fn t1_incoming_filter_lands_hidden_char_blocked_sender_in_junk_and_blocks_rule_send() {
        // 1. Real incoming sync path: block bad@evil.test, receive b\u{200B}ad@evil.test via
        //    Store::merge_incoming_synced -> must land in Junk!
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path()).unwrap();
        store.seed().unwrap();
        let acct = store.accounts().unwrap()[0].id.clone();
        assert!(store.set_blocked_sender(&acct, "bad@evil.test", true).unwrap());

        let meta = store.sync_meta(&acct);
        let empty_bridge = std::collections::HashSet::new();
        let incoming_msg = json!({
            "folder": "inbox",
            "from": {"emailAddress": {"name": "Bad", "address": "b\u{200B}ad@evil.test"}},
            "subject": "Hidden char spam",
            "receivedDateTime": "2026-12-20T10:00:00Z",
            "internetMessageId": "<t1-hidden-1@evil.test>",
            "body": {"content": "Buy now"},
        });
        let id = store
            .merge_incoming_synced(
                &acct,
                "remote-t1-1",
                &incoming_msg,
                &[],
                Some("junk"),
                &empty_bridge,
                &meta,
            )
            .unwrap();
        let stored = store.record(&acct, "Mail", &id).unwrap();
        assert_eq!(
            stored["folder"].as_str(),
            Some("junk"),
            "T1: blocked sender with hidden ZWSP arriving via incoming sync MUST land in Junk"
        );

        // 2. Direct junk::filter check with hidden-char blocked sender.
        let senders = Senders {
            blocked: vec!["bad@evil.test".into()],
            safe: vec![],
            ..Default::default()
        };
        let (acts, moved) = filter(vec![], &incoming_msg, &senders, Some("junk"), false);
        assert!(moved, "T1: junk::filter must move b\\u{{200B}}ad@evil.test to Junk");
        assert!(acts.iter().any(|a| a["type"] == "move" && a["value"] == "junk"));

        // 3. Rule send-safety check must also refuse forwarding/replying to b\u{200B}ad@evil.test.
        let rule = json!({"activeSince": 0});
        let fwd = json!({"type": "forward", "value": "other@example.test"});
        let cfg = json!({"id": acct, "email": "me@example.test", "provider": "sample"});
        let mut msg_for_rule = incoming_msg.clone();
        msg_for_rule["loopHeaders"] = json!(crate::rules::LOOP_HEADERS_VERSION);
        assert_eq!(
            crate::rules::check_send_safety(
                &fwd,
                &rule,
                &msg_for_rule,
                &cfg,
                &senders,
                &["me@example.test".into()],
                true,
            ),
            Err(crate::rules::SkipReason::BlockedSender),
            "T1: check_send_safety must refuse blocked sender with hidden character"
        );
    }

    #[test]
    fn t3_german_eszett_and_turkish_dotless_i_stay_valid_and_match_saved_entries() {
        // German ß and Turkish ı must stay valid, never refused, and never equal ASCII ss / i.
        for intl in ["straße@example.de", "ışık@example.tr"] {
            assert!(
                crate::avatar::address_photo_eligible(intl),
                "T3: international address {intl} must remain photo-eligible"
            );
            assert!(
                crate::provider::mime::recipients(intl).is_ok(),
                "T3: international address {intl} must be accepted by mime::recipients"
            );
            assert_eq!(
                normalize_address(intl).as_deref(),
                Some(intl),
                "T3: normalize_address must accept {intl}"
            );
        }

        // Existing saved safe & blocked entries with ß and ı must keep matching after round-trip!
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path()).unwrap();
        store.seed().unwrap();
        let acct = store.accounts().unwrap()[0].id.clone();
        let saved = Senders {
            safe: vec!["straße@example.de".into()],
            blocked: vec!["ışık@example.tr".into()],
            ..Default::default()
        };
        store.set_junk_senders(&acct, &saved).unwrap();
        let loaded = store.junk_senders(&acct).unwrap();

        assert!(loaded.is_safe("straße@example.de"), "T3: saved ß safe sender must match");
        assert!(!loaded.is_safe("strasse@example.de"), "T3: ß must never equal ASCII ss");
        assert!(loaded.is_blocked("ışık@example.tr"), "T3: saved ı blocked sender must match");
        assert!(!loaded.is_blocked("isik@example.tr"), "T3: ı must never equal ASCII i");

        // Spoofing chars (Kelvin, long s, ZWSP, full-width) must STILL be refused for trust!
        for spoof in [
            "\u{212A}ate@example.com",
            "\u{017F}am@example.com",
            "a\u{200B}lice@example.com",
            "\u{FF41}lice@example.com",
        ] {
            assert!(
                !crate::avatar::address_photo_eligible(spoof),
                "T3: spoof address {spoof:?} must stay refused"
            );
            assert!(
                normalize_address(spoof).is_none(),
                "T3: normalize_address must refuse spoof {spoof:?}"
            );
        }
    }
}
