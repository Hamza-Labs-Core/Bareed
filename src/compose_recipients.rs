//! Shared compose recipient entry, autocomplete, avatar-eligibility policy, and
//! source-message provenance logic.
//!
//! Used directly by both [`crate::workspace::Workspace`] (the legacy modal) and
//! every open [`crate::compose_pane::DraftSession`] (inline reading-pane compose
//! and popped-out `ComposeWindow`), so there is only one implementation of:
//! - recipient parsing and chip list generation,
//! - trailing-token autocomplete query extraction,
//! - stale-suggestion protection across async debounced lookups,
//! - keyboard selection (Up/Down, Enter, Tab, Escape, Backspace),
//! - per-address avatar photo eligibility and Reply/Forward/Draft provenance floors.

use crate::avatar;
use crate::store::val;
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};

/// Policy environment supplied by the active workspace/account for evaluating
/// whether a compose recipient chip or autocomplete suggestion may load a photo.
pub trait RecipientPolicyEnv {
    fn is_blocked(&self, account: &str, norm_addr: &str) -> bool;
    fn folder_role_source(&self, account: &str, folder: &str) -> crate::pictures::RoleSource;
    fn receiving_provider(&self, account: &str) -> crate::pictures::ReceivingProvider;
}

#[derive(Clone, Debug)]
pub struct PrefilledRecipient {
    pub source_account: String,
    pub source_id: String,
    pub policy: avatar::AvatarPolicy,
    pub own_from: bool,
}

#[derive(Clone, Debug)]
pub struct ComposeSource {
    pub account: String,
    pub id: String,
    pub addresses: Vec<String>,
    pub policy: avatar::AvatarPolicy,
    pub own_from: bool,
}

#[derive(Clone, Debug)]
pub struct RestoredProvenance {
    pub prefilled: Vec<((usize, String), PrefilledRecipient)>,
    pub junk: Vec<String>,
    pub ineligible: Vec<String>,
    pub source: Option<ComposeSource>,
}

#[derive(Clone, Debug, Default)]
pub enum ComposePrefilledInit {
    #[default]
    None,
    FromSource(String, String, avatar::AvatarPolicy, String, bool),
    Restored(RestoredProvenance),
}

pub fn avatar_policy_to_json(p: &avatar::AvatarPolicy) -> Value {
    json!({
        "folder": p.folder,
        "folderRole": p.folder_role,
        "suspicious": p.suspicious,
        "picturesAllowed": p.pictures_allowed,
        "authorship": p.authorship.as_str(),
    })
}

pub fn avatar_policy_from_json(v: &Value) -> avatar::AvatarPolicy {
    avatar::AvatarPolicy {
        folder: val(v, "/folder"),
        folder_role: val(v, "/folderRole"),
        suspicious: v["suspicious"] == true,
        pictures_allowed: v["picturesAllowed"] == true,
        authorship: avatar::AuthorshipVerdict::parse(&val(v, "/authorship")),
    }
}

/// Two strictly separate recipient identity classes (R1):
/// - Valid RFC-5322 mailboxes match by normalized address (`avatar::normalize_email`).
/// - Invalid entries match verbatim (`mime::trim_mailbox_edge`, never folding/stripping
///   hidden or confusable characters) so removing or deduping an invalid chip like
///   `a\u{200B}lice@example.com` never collides with valid `alice@example.com`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum RecipientIdentity {
    Valid(String),
    Invalid(String),
}

pub fn recipient_identity(raw: &str) -> RecipientIdentity {
    let trimmed = crate::provider::mime::trim_mailbox_edge(raw);
    if let Ok(mut list) = crate::provider::mime::recipients(trimmed) {
        if list.len() == 1 {
            let (_, addr) = list.remove(0);
            return RecipientIdentity::Valid(avatar::normalize_email(&addr));
        }
    }
    RecipientIdentity::Invalid(trimmed.to_owned())
}

pub fn split_display_and_email(raw: &str) -> (String, String) {
    let trimmed = crate::provider::mime::trim_mailbox_edge(raw);
    if let Ok(mut parsed) = crate::provider::mime::recipients(trimmed) {
        if parsed.len() == 1 {
            return parsed.remove(0);
        }
    }
    if let (Some(lt), Some(gt)) = (trimmed.rfind('<'), trimmed.rfind('>')) {
        if lt < gt {
            let name = trimmed[..lt].trim().trim_matches('"').trim().to_owned();
            let addr = crate::provider::mime::trim_mailbox_edge(&trimmed[lt + 1..gt]).to_owned();
            return (name, addr);
        }
    }
    (String::new(), trimmed.to_owned())
}

/// True iff `raw` is a single valid RFC-5322 mailbox entry accepted by `mime::recipients`,
/// with no second address left out in a comment: "ann@x (bob@y)" would go to Ann only.
pub fn is_valid_recipient_entry(raw: &str) -> bool {
    let trimmed = crate::provider::mime::trim_mailbox_edge(raw);
    match crate::provider::mime::recipients(trimmed) {
        Ok(list) if list.len() == 1 => !comment_names_another(trimmed, &list[0].1),
        _ => false,
    }
}

/// Calls `at` with each character outside quotes, angle brackets and comments, and `within`
/// with each one inside a comment.
fn scan_entry(text: &str, mut at: impl FnMut(usize, char), mut within: impl FnMut(char)) {
    let (mut quoted, mut angle, mut depth, mut escaped) = (false, false, 0usize, false);
    for (i, c) in text.char_indices() {
        if std::mem::take(&mut escaped) {
            continue;
        }
        match c {
            '\\' if quoted || depth > 0 => escaped = true,
            '"' if !angle && depth == 0 => quoted = !quoted,
            '(' if !quoted && !angle => {
                depth += 1;
                within(' ');
            }
            ')' if !quoted && !angle && depth > 0 => {
                depth -= 1;
                within(' ');
            }
            _ if depth > 0 => within(c),
            '<' if !quoted => angle = true,
            '>' if !quoted => angle = false,
            _ if !quoted && !angle => at(i, c),
            _ => {}
        }
    }
}

fn comment_names_another(entry: &str, address: &str) -> bool {
    if !entry.contains('(') {
        return false;
    }
    let mut comment = String::new();
    scan_entry(entry, |_, _| {}, |c| comment.push(c));
    comment
        .split(|c: char| c.is_whitespace() || ",;<>،؛".contains(c))
        .filter(|word| word.contains('@'))
        .any(|word| {
            crate::provider::mime::recipients(word)
                .is_ok_and(|l| l.iter().any(|(_, a)| !a.eq_ignore_ascii_case(address)))
        })
}

/// Splits what was typed or pasted into a recipient field. On top of the mail rules this
/// takes the Arabic comma and semicolon after a complete address, and white space between
/// complete addresses (a pasted column: the input turns its line breaks into spaces).
/// What isn't clearly several addresses stays whole, to be refused as it is.
pub fn split_typed_recipients(text: &str) -> Vec<String> {
    crate::provider::mime::split_mailbox_segments(text)
        .into_iter()
        .flat_map(|seg| {
            if is_valid_recipient_entry(&seg) {
                return vec![seg];
            }
            let mut ends = Vec::new();
            scan_entry(&seg, |i, c| if matches!(c, '،' | '؛') { ends.push(i) }, |_| {});
            let (mut out, mut from) = (Vec::new(), 0);
            for end in ends {
                if let Some(entries) = spaced_entries(&seg[from..end]) {
                    out.extend(entries);
                    // Both marks take two bytes.
                    from = end + '،'.len_utf8();
                }
            }
            match spaced_entries(&seg[from..]) {
                Some(entries) => out.extend(entries),
                None => out.push(seg[from..].to_owned()),
            }
            out
        })
        .collect()
}

/// The complete addresses in `text` if it holds nothing else. A tab counts between two of
/// them; at either end it is part of the text, which is then no address.
fn spaced_entries(text: &str) -> Option<Vec<String>> {
    let text = crate::provider::mime::trim_mailbox_edge(text);
    if !text.contains('@') || text.starts_with('\t') || text.ends_with('\t') {
        return None;
    }
    if is_valid_recipient_entry(text) {
        return Some(vec![text.to_owned()]);
    }
    let mut spaces = Vec::new();
    scan_entry(text, |i, c| if matches!(c, ' ' | '\t' | '\r' | '\n') { spaces.push(i) }, |_| {});
    let (mut out, mut from) = (Vec::new(), 0);
    for end in spaces.into_iter().chain([text.len()]) {
        // "Ann <ann@x>" and "ann@x (Ann)" go on after the space.
        if text[end..].trim_start().starts_with(['<', '(']) {
            continue;
        }
        let entry = text[from..end].trim();
        if entry.contains(['@']) && is_valid_recipient_entry(entry) {
            out.push(entry.to_owned());
            from = end;
        }
    }
    text[from..].trim().is_empty().then_some(out)
}

pub fn parse_recipient_entries(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for item in crate::provider::mime::parse_mailbox_list(raw) {
        if let crate::provider::mime::ParsedMailbox::Valid { name, address, .. } = item {
            let norm = avatar::normalize_email(&address);
            if !norm.is_empty() && seen.insert(norm) {
                out.push((name, address));
            }
        }
    }
    out
}

/// Extracts the trailing partial query token from a comma/semicolon-separated recipient field,
/// respecting quoted display names with commas (e.g. `"Doe, Jane" <jane@example.test>`).
pub fn trailing_autocomplete_query(text: &str) -> Option<String> {
    let segs = crate::provider::mime::split_mailbox_segments(text);
    let tail = segs
        .last()
        .map(|s| crate::provider::mime::trim_mailbox_edge(s))
        .unwrap_or("");
    if tail.is_empty() || (tail.contains('@') && tail.contains(' ')) {
        return None;
    }
    Some(tail.to_owned())
}

/// Splits a raw recipient header string into committed entries (preserving both valid
/// mailboxes and invalid tokens in non-trailing segments so nothing is silently dropped)
/// and any trailing incomplete text still being typed.
pub fn split_committed_and_input(raw: &str) -> (Vec<String>, String) {
    let segs = crate::provider::mime::split_mailbox_segments(raw);
    let mut committed = Vec::new();
    let mut seen: HashSet<RecipientIdentity> = HashSet::new();
    let mut leftover = Vec::new();
    let last_idx = segs.len().saturating_sub(1);
    for (idx, seg) in segs.into_iter().enumerate() {
        let trimmed = crate::provider::mime::trim_mailbox_edge(&seg);
        if trimmed.is_empty() {
            continue;
        }
        match crate::provider::mime::recipients(trimmed) {
            Ok(mut list) if list.len() == 1 => {
                let (_, addr) = list.remove(0);
                let norm = avatar::normalize_email(&addr);
                if !norm.is_empty() && seen.insert(RecipientIdentity::Valid(norm)) {
                    committed.push(trimmed.to_owned());
                }
            }
            _ if idx < last_idx => {
                // Keep non-trailing invalid tokens visibly committed as invalid chips!
                if seen.insert(RecipientIdentity::Invalid(trimmed.to_owned())) {
                    committed.push(trimmed.to_owned());
                }
            }
            _ => {
                leftover.push(trimmed.to_owned());
            }
        }
    }
    (committed, leftover.join(", "))
}

/// Combines committed recipient entries and the current live input text into a single
/// comma-separated header string for parsing, provenance checks, and MIME serialization.
pub fn combine_committed_and_input(committed: &[String], input: &str) -> String {
    let trimmed = crate::provider::mime::trim_mailbox_edge(input);
    if committed.is_empty() {
        return trimmed.to_owned();
    }
    if trimmed.is_empty() {
        return committed.join(", ");
    }
    format!("{}, {}", committed.join(", "), trimmed)
}

/// Own-mail exemption for compose source floors: applies ONLY when the source message's
/// normalized From is one of the account's own addresses/aliases AND it lives in a
/// trusted server- or provider-assigned own-mail role (`sent`/`sentitems`/`drafts`/`outbox`),
/// never on name-inferred IMAP folders or foreign senders dragged into Sent/Drafts.
pub fn policy_is_clean_own_mail(
    p: &avatar::AvatarPolicy,
    role_source: crate::pictures::RoleSource,
    own_from: bool,
) -> bool {
    own_from
        && !p.suspicious
        && p.pictures_allowed
        && crate::pictures::is_own_mail_role(&p.folder_role, role_source)
}

/// Per-draft compose recipient autocomplete and avatar-provenance state.
#[derive(Clone, Debug)]
pub struct ComposeRecipientState {
    /// Active compose autocomplete field (`0=To, 1=Cc, 2=Bcc`, `-1=none`).
    pub autocomplete_field: i32,
    /// Trailing query token that produced the currently shown autocomplete suggestions.
    pub autocomplete_query: String,
    /// True while visible autocomplete rows belong to an older query awaiting debounced results.
    pub autocomplete_stale: bool,
    /// Currently shown candidates `(name, address, avatar_eligible)`.
    pub autocomplete_candidates: Vec<(String, String, bool)>,
    /// Currently highlighted suggestion index (`-1` when none or stale).
    pub autocomplete_index: i32,
    /// Currently focused recipient field (`0=To, 1=Cc, 2=Bcc`, `-1=none`).
    pub focused_field: i32,
    /// Per-(field, normalized address) policies inherited from the source message when
    /// Reply / Reply all / Forward prefills recipient fields.
    pub prefilled_policies: HashMap<(usize, String), PrefilledRecipient>,
    /// Source `(account, message_id, original normalized addresses, source policy)` floor.
    pub source: Option<ComposeSource>,
    /// Addresses prefilled from a Junk or suspicious message; remain denied across edits.
    pub junk_addresses: HashSet<String>,
    /// Addresses picked from an avatar-ineligible autocomplete suggestion; remain denied
    /// across chip refresh, edits, and saved drafts.
    pub ineligible_addresses: HashSet<String>,
}

impl Default for ComposeRecipientState {
    fn default() -> Self {
        Self {
            autocomplete_field: -1,
            autocomplete_query: String::new(),
            autocomplete_stale: false,
            autocomplete_candidates: Vec::new(),
            autocomplete_index: -1,
            focused_field: -1,
            prefilled_policies: HashMap::new(),
            source: None,
            junk_addresses: HashSet::new(),
            ineligible_addresses: HashSet::new(),
        }
    }
}

impl ComposeRecipientState {
    pub fn clear(&mut self) {
        *self = Self::default();
    }

    pub fn clear_autocomplete(&mut self) {
        self.autocomplete_field = -1;
        self.autocomplete_query.clear();
        self.autocomplete_stale = false;
        self.autocomplete_candidates.clear();
        self.autocomplete_index = -1;
    }

    /// Installs or restores source-message policies BEFORE any visible-avatar request runs
    /// so no Reply / Reply all / Forward / reopened Draft recipient chip can ever queue a
    /// `trusted_surface()` lookup before its provenance restrictions are in place.
    pub fn init_from_prefilled(
        &mut self,
        fields: [&str; 3],
        prefilled_init: ComposePrefilledInit,
        provider: crate::pictures::ReceivingProvider,
    ) {
        self.prefilled_policies.clear();
        self.source = None;
        self.junk_addresses.clear();
        self.ineligible_addresses.clear();
        self.clear_autocomplete();

        match prefilled_init {
            ComposePrefilledInit::FromSource(
                src_acct,
                src_id,
                src_pol,
                src_sender,
                src_own_from,
            ) => {
                let src_junk = src_pol.suspicious
                    || crate::pictures::is_junk_folder(
                        &src_pol.folder,
                        &src_pol.folder_role,
                        provider,
                    );
                let mut orig_addrs: Vec<String> = Vec::new();
                for (fi, raw) in fields.iter().enumerate() {
                    for (_, addr) in parse_recipient_entries(raw) {
                        let norm = avatar::normalize_email(&addr);
                        if norm.is_empty() {
                            continue;
                        }
                        self.prefilled_policies.insert(
                            (fi, norm.clone()),
                            PrefilledRecipient {
                                source_account: src_acct.clone(),
                                source_id: src_id.clone(),
                                policy: src_pol.clone(),
                                own_from: src_own_from,
                            },
                        );
                        if !orig_addrs.contains(&norm) {
                            orig_addrs.push(norm.clone());
                        }
                        if src_junk {
                            self.junk_addresses.insert(norm);
                        }
                    }
                }
                let norm_sender = avatar::normalize_email(&src_sender);
                if !norm_sender.is_empty() {
                    if !orig_addrs.contains(&norm_sender) {
                        orig_addrs.push(norm_sender.clone());
                    }
                    if src_junk {
                        self.junk_addresses.insert(norm_sender);
                    }
                }
                if !src_acct.is_empty() && !src_id.is_empty() {
                    self.source = Some(ComposeSource {
                        account: src_acct,
                        id: src_id,
                        addresses: orig_addrs,
                        policy: src_pol,
                        own_from: src_own_from,
                    });
                }
            }
            ComposePrefilledInit::Restored(restored) => {
                for (key, pref) in restored.prefilled {
                    self.prefilled_policies.insert(key, pref);
                }
                for norm in restored.junk {
                    self.junk_addresses.insert(norm);
                }
                for norm in restored.ineligible {
                    self.ineligible_addresses.insert(norm);
                }
                self.source = restored.source;
            }
            ComposePrefilledInit::None => {}
        }
    }

    /// Serializes active compose recipient provenance into a draft JSON payload so
    /// saving and reopening a draft preserves every inherited restriction.
    pub fn export_provenance(&self) -> Option<Value> {
        if self.prefilled_policies.is_empty()
            && self.junk_addresses.is_empty()
            && self.ineligible_addresses.is_empty()
            && self.source.is_none()
        {
            return None;
        }
        let mut prefilled: Vec<Value> = self
            .prefilled_policies
            .iter()
            .map(|((fi, norm), pref)| {
                json!({
                    "field": *fi,
                    "address": norm,
                    "sourceAccount": pref.source_account,
                    "sourceId": pref.source_id,
                    "policy": avatar_policy_to_json(&pref.policy),
                    "ownFrom": pref.own_from,
                })
            })
            .collect();
        prefilled.sort_by(|a, b| {
            (a["field"].as_u64(), a["address"].as_str())
                .cmp(&(b["field"].as_u64(), b["address"].as_str()))
        });
        let mut junk: Vec<String> = self.junk_addresses.iter().cloned().collect();
        junk.sort();
        let mut ineligible: Vec<String> = self.ineligible_addresses.iter().cloned().collect();
        ineligible.sort();
        let source = self.source.as_ref().map(|src| {
            json!({
                "account": src.account,
                "id": src.id,
                "addresses": src.addresses,
                "policy": avatar_policy_to_json(&src.policy),
                "ownFrom": src.own_from,
            })
        });
        Some(json!({
            "prefilled": prefilled,
            "junk": junk,
            "ineligible": ineligible,
            "source": source,
        }))
    }

    /// Avatar policy for an autocomplete suggestion row.
    pub fn autocomplete_avatar_policy(
        &self,
        account: &str,
        addr: &str,
        avatar_eligible: bool,
        env: &impl RecipientPolicyEnv,
    ) -> avatar::AvatarPolicy {
        let norm = avatar::normalize_email(addr);
        let blocked = norm.is_empty()
            || env.is_blocked(account, &norm)
            || self.junk_addresses.contains(&norm);
        if !avatar_eligible
            || blocked
            || !avatar::address_photo_eligible(addr)
            || self.ineligible_addresses.contains(&norm)
        {
            return avatar::AvatarPolicy {
                suspicious: blocked,
                pictures_allowed: false,
                authorship: avatar::AuthorshipVerdict::Unknown,
                ..Default::default()
            };
        }
        let mut policy = avatar::AvatarPolicy::trusted_surface();
        if let Some(ref src) = self.source {
            let src_role_src = env.folder_role_source(&src.account, &src.policy.folder);
            if !src.policy.allows_photo()
                && !policy_is_clean_own_mail(&src.policy, src_role_src, src.own_from)
                && src.addresses.iter().any(|a| a == &norm)
            {
                policy = policy.merge_conservative(&src.policy);
            }
        }
        for ((_, a), pref) in &self.prefilled_policies {
            let pref_role_src = env.folder_role_source(&pref.source_account, &pref.policy.folder);
            if a == &norm
                && !pref.policy.allows_photo()
                && !policy_is_clean_own_mail(&pref.policy, pref_role_src, pref.own_from)
            {
                policy = policy.merge_conservative(&pref.policy);
            }
        }
        policy
    }

    /// Avatar policy for a Compose recipient chip (`0=To, 1=Cc, 2=Bcc`).
    pub fn recipient_chip_avatar_policy(
        &self,
        account: &str,
        field_idx: usize,
        addr: &str,
        env: &impl RecipientPolicyEnv,
    ) -> avatar::AvatarPolicy {
        let norm = avatar::normalize_email(addr);
        if norm.is_empty()
            || env.is_blocked(account, &norm)
            || self.junk_addresses.contains(&norm)
        {
            return avatar::AvatarPolicy {
                suspicious: true,
                pictures_allowed: false,
                authorship: avatar::AuthorshipVerdict::Unknown,
                ..Default::default()
            };
        }
        if !avatar::address_photo_eligible(addr) || self.ineligible_addresses.contains(&norm) {
            return avatar::AvatarPolicy {
                suspicious: false,
                pictures_allowed: false,
                authorship: avatar::AuthorshipVerdict::Unknown,
                ..Default::default()
            };
        }
        let mut policy = self
            .prefilled_policies
            .get(&(field_idx, norm.clone()))
            .map(|pref| {
                let pref_role_src =
                    env.folder_role_source(&pref.source_account, &pref.policy.folder);
                if policy_is_clean_own_mail(&pref.policy, pref_role_src, pref.own_from) {
                    avatar::AvatarPolicy::trusted_surface()
                } else {
                    pref.policy.clone()
                }
            })
            .unwrap_or_else(avatar::AvatarPolicy::trusted_surface);
        if let Some(ref src) = self.source {
            let src_role_src = env.folder_role_source(&src.account, &src.policy.folder);
            if !src.policy.allows_photo()
                && !policy_is_clean_own_mail(&src.policy, src_role_src, src.own_from)
                && src.addresses.iter().any(|a| a == &norm)
            {
                policy = policy.merge_conservative(&src.policy);
            }
        }
        policy
    }

    /// Reconciles prefilled recipient policies for field `field_idx` (`0=To, 1=Cc, 2=Bcc`)
    /// after a user edit: retains inherited policies for unchanged addresses still present
    /// and releases only addresses removed or replaced.
    pub fn note_recipient_edited(&mut self, field_idx: usize, field_text: &str) {
        if field_idx >= 3 {
            return;
        }
        let present: HashSet<String> = parse_recipient_entries(field_text)
            .into_iter()
            .map(|(_, a)| avatar::normalize_email(&a))
            .filter(|a| !a.is_empty())
            .collect();
        self.prefilled_policies
            .retain(|(fi, norm), _| *fi != field_idx || present.contains(norm));
    }

    /// Updates open Reply/Forward prefilled policies and `source` when an asynchronous
    /// verdict settles on their source message.
    pub fn reconcile_for_source(
        &mut self,
        account: &str,
        message_id: &str,
        new_policy: &avatar::AvatarPolicy,
        provider: crate::pictures::ReceivingProvider,
    ) -> bool {
        if account.is_empty() || message_id.is_empty() {
            return false;
        }
        let is_junk = new_policy.suspicious
            || crate::pictures::is_junk_folder(
                &new_policy.folder,
                &new_policy.folder_role,
                provider,
            );
        let mut changed = false;
        let mut newly_junk = Vec::new();
        for ((_, norm), pref) in &mut self.prefilled_policies {
            if pref.source_account == account && pref.source_id == message_id {
                pref.policy = new_policy.clone();
                changed = true;
                if is_junk {
                    newly_junk.push(norm.clone());
                }
            }
        }
        if let Some(ref mut src) = self.source {
            if src.account == account && src.id == message_id {
                src.policy = new_policy.clone();
                changed = true;
                if is_junk {
                    for norm in &src.addresses {
                        newly_junk.push(norm.clone());
                    }
                }
            }
        }
        for norm in newly_junk {
            self.junk_addresses.insert(norm);
        }
        changed
    }

    /// Marks open autocomplete rows as stale and clears highlight immediately on a query
    /// change WITHOUT collapsing the list until debounced results arrive.
    pub fn mark_stale_for_query(&mut self, field_idx: usize, query: &str) {
        if self.autocomplete_field == field_idx as i32 && !self.autocomplete_candidates.is_empty() {
            if self.autocomplete_query.to_lowercase() != query.to_lowercase() {
                self.autocomplete_stale = true;
                self.autocomplete_index = -1;
            }
        } else if self.autocomplete_field >= 0 || self.autocomplete_index >= 0 {
            self.clear_autocomplete();
        }
    }

    /// Installs fresh autocomplete candidates for `field` and `active_query`. The first is
    /// highlighted for Enter and Tab, but a complete address is never up for replacement:
    /// then only that same address is.
    pub fn set_autocomplete(
        &mut self,
        field: i32,
        active_query: String,
        items: Vec<(String, String, bool)>,
    ) {
        if items.is_empty() || !(0..3).contains(&field) {
            self.clear_autocomplete();
            return;
        }
        self.autocomplete_field = field;
        self.autocomplete_stale = false;
        self.autocomplete_index = if is_valid_recipient_entry(&active_query) {
            let same = |(_, address, _): &(String, String, bool)| {
                address.eq_ignore_ascii_case(crate::provider::mime::trim_mailbox_edge(&active_query))
            };
            items.iter().position(same).map_or(-1, |i| i as i32)
        } else {
            0
        };
        self.autocomplete_query = active_query;
        self.autocomplete_candidates = items;
    }

    /// Moves the highlighted autocomplete index up (`-1`) or down (`+1`) when not stale.
    pub fn move_highlight(&mut self, delta: i32) -> bool {
        if self.autocomplete_stale
            || self.autocomplete_field < 0
            || self.autocomplete_candidates.is_empty()
        {
            return false;
        }
        let len = self.autocomplete_candidates.len() as i32;
        if delta > 0 {
            self.autocomplete_index = if self.autocomplete_index + 1 >= len {
                0
            } else {
                self.autocomplete_index + 1
            };
        } else if delta < 0 {
            self.autocomplete_index = if self.autocomplete_index <= 0 {
                len - 1
            } else {
                self.autocomplete_index - 1
            };
        }
        true
    }

    /// Returns the currently highlighted suggestion's address if selectable (open and not stale).
    pub fn highlighted_address(&self) -> Option<String> {
        if self.autocomplete_stale || self.autocomplete_field < 0 {
            return None;
        }
        let idx = usize::try_from(self.autocomplete_index).ok()?;
        self.autocomplete_candidates
            .get(idx)
            .map(|(_, addr, _)| addr.clone())
    }

    /// Accepts a compose autocomplete suggestion into field `field_idx` (`0=To, 1=Cc, 2=Bcc`).
    /// Only replaces the trailing token when it matches the active query that produced the
    /// open suggestions, preventing stale autocomplete clicks/keys from overwriting an
    /// existing recipient. Returns `Some(updated_field_text)` when accepted.
    pub fn pick_autocomplete(
        &mut self,
        field_idx: usize,
        current_text: &str,
        address: &str,
        other_fields: &[String],
    ) -> Option<String> {
        if self.autocomplete_stale || field_idx >= 3 {
            return None;
        }
        if self.autocomplete_field != field_idx as i32 {
            self.clear_autocomplete();
            return None;
        }
        let active_query = trailing_autocomplete_query(current_text);
        if !self.autocomplete_query.is_empty() {
            let matches = active_query
                .as_deref()
                .is_some_and(|q| q.to_lowercase() == self.autocomplete_query.to_lowercase());
            if !matches {
                self.clear_autocomplete();
                return None;
            }
        }
        let mut parts: Vec<String> = crate::provider::mime::split_mailbox_segments(current_text)
            .into_iter()
            .map(|s| crate::provider::mime::trim_mailbox_edge(&s).to_owned())
            .filter(|s| !s.is_empty())
            .collect();
        let trailing_sep = current_text
            .trim_end_matches([' ', '\r', '\n'])
            .ends_with([',', ';']);
        if !trailing_sep
            && (!self.autocomplete_query.is_empty()
                || parts
                    .last()
                    .is_some_and(|last| !is_valid_recipient_entry(last)))
        {
            parts.pop();
        }
        // Only locally saved lists emit a comma-separated candidate. Never expand
        // arbitrary text or a stale suggestion as multiple recipients.
        if let Some(line) = address.strip_prefix('⟦').and_then(|s| s.strip_suffix('⟧')) {
            if !self
                .autocomplete_candidates
                .iter()
                .any(|(_, a, eligible)| !eligible && a == address)
            {
                return None;
            }
            let members = crate::provider::mime::recipients(line).ok()?;
            let mut seen: HashSet<_> = parts.iter().map(|p| recipient_identity(p)).collect();
            for line in other_fields {
                for entry in crate::provider::mime::split_mailbox_segments(line) {
                    seen.insert(recipient_identity(&entry));
                }
            }
            for (_, member) in members {
                if seen.insert(recipient_identity(&member)) {
                    parts.push(member);
                }
            }
            let next = parts.join(", ");
            self.note_recipient_edited(field_idx, &next);
            self.clear_autocomplete();
            return Some(next);
        }
        let target = avatar::normalize_email(address);
        let target_id = recipient_identity(address);
        let picked_ineligible = self.autocomplete_candidates.iter().any(|(_, a, eligible)| {
            avatar::normalize_email(a) == target && !*eligible
        });
        if picked_ineligible && !target.is_empty() {
            self.ineligible_addresses.insert(target.clone());
        }
        if !parts.iter().any(|p| recipient_identity(p) == target_id) {
            parts.push(crate::provider::mime::trim_mailbox_edge(address).to_owned());
        }
        let next = parts.join(", ");
        self.note_recipient_edited(field_idx, &next);
        self.clear_autocomplete();
        Some(next)
    }

    /// Removes `address` from field `field_idx` (`0=To, 1=Cc, 2=Bcc`), matching valid
    /// chips by normalized address and invalid chips verbatim as two separate identity
    /// classes (R1), reconciles prefilled policies, and clears autocomplete suggestions.
    pub fn remove_recipient(
        &mut self,
        field_idx: usize,
        current_text: &str,
        address: &str,
    ) -> String {
        if field_idx >= 3 {
            return current_text.to_owned();
        }
        let target_id = recipient_identity(address);
        let kept: Vec<String> = crate::provider::mime::split_mailbox_segments(current_text)
            .into_iter()
            .map(|s| crate::provider::mime::trim_mailbox_edge(&s).to_owned())
            .filter(|s| !s.is_empty())
            .filter(|entry| recipient_identity(entry) != target_id)
            .collect();
        let next = kept.join(", ");
        self.note_recipient_edited(field_idx, &next);
        if self.autocomplete_field >= 0 {
            self.clear_autocomplete();
        }
        next
    }

    /// Removes the last parsed recipient in `field_idx` (used when pressing Backspace on
    /// an empty recipient input box).
    #[allow(dead_code)]
    pub fn remove_last_recipient(
        &mut self,
        field_idx: usize,
        current_text: &str,
    ) -> Option<String> {
        let entries = parse_recipient_entries(current_text);
        let (_, last_addr) = entries.last()?;
        Some(self.remove_recipient(field_idx, current_text, last_addr))
    }
}
