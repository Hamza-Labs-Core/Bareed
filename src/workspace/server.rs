use super::*;
use crate::server_rules::*;
use std::collections::{HashMap, VecDeque};
mod editor;
use editor::Editor;
pub(crate) enum LiveCheck {
    Request(Value),
    RetryAfter(std::time::Duration),
    Skip,
}
#[derive(Clone, Debug, Default)]
pub(crate) struct ServerRuleOp {
    pub(crate) kind: String,
    pub(crate) enabled: Option<bool>,
    pub(crate) id: String,
    pub(crate) label: String,
    pub(crate) single_active: bool,
    pub(crate) background: bool,
    pub(crate) token: Option<u64>,
    pub(crate) reconcile_token: Option<u64>,
    pub(crate) reconcile_gen: Option<u64>,
    /// The account's list generation a `list` was sent at (see `State::list_gen`).
    pub(crate) list_gen: Option<u64>,
}
#[derive(Clone, Debug)]
struct FilteringWarning {
    short: String,
    detail: String,
}
#[derive(Default)]
pub(super) struct State {
    revision: u64,
    next_token: u64,
    pub(super) cache: HashMap<String, (std::time::Instant, Value)>,
    live_check_times: VecDeque<std::time::Instant>,
    last_live_checked: Option<String>,
    in_flight_live_check: Option<(u64, String)>,
    pending_live_check: bool,
    pending_activate: Option<(String, String, u64)>,
    in_flight_op: HashMap<String, ServerRuleOp>,
    filtering_off_warning: HashMap<String, FilteringWarning>,
    unconfirmed_rules: std::collections::HashSet<(String, String)>,
    pub(super) editor: Option<Editor>,
    pub(super) seed: Option<(String, Value)>,
    /// Physical folder of the message that launched "Create rule from this
    /// message", carried only into the local rule editor fallback (server rules
    /// run on Inbox only and ignore it).
    pub(super) seed_folder: Option<String>,
    /// A Bareed rule to open in Edit once its details are shown.
    pub(super) edit_when_shown: Option<String>,
    /// A copy to Bareed rules waiting for its confirmation.
    pub(super) copy: Option<super::rules_import::PendingCopy>,
    /// The account server rules were last copied in.
    pub(super) copied: Option<String>,
    /// The rule whose versions are listed, while their form is open.
    pub(super) versions: Option<Value>,
    /// The copy to keep, of two copies of a server rule, and the other
    /// copy its confirmation names, while that is open.
    pub(super) keep_copy: Option<(String, String)>,
    /// Rule sources (Bareed rules, or an account's server rules) folded
    /// shut, by their row's ID. Kept while Bareed runs.
    pub(super) collapsed: std::collections::HashSet<String>,
    /// How many Bareed rules the last unsearched list had.
    local_total: usize,
    /// The pane's list: filter, sort, page and rules picked together.
    pub(super) view: super::rules_view::RulesView,
    /// Accounts whose server rules list is being fetched right now.
    loading_accounts: std::collections::HashSet<String>,
    /// The last failed list per account, and whether it needs a reconnect
    /// (consent). Cleared by a list that works, a reconnect or removal.
    pub(super) last_errors: HashMap<String, (String, bool)>,
    /// Background list requests waiting for the app to send them (see
    /// `take_pending_server_rule_loads`).
    pending_auto_loads: Vec<Value>,
    /// Per account, the generation of the newest list Bareed asked for. A
    /// new load, Refresh or reconnect starts a new one; a reply to a list of
    /// an older generation changes nothing.
    list_gen: HashMap<String, u64>,
    /// Added to the clock that dates rules lists, so tests can age a list
    /// without waiting.
    #[cfg(test)]
    clock_offset: std::time::Duration,
}
/// What `State::take_lists` keeps: the lists, their generations and (in
/// tests) the clock.
pub(super) struct KeptLists {
    cache: HashMap<String, (std::time::Instant, Value)>,
    list_gen: HashMap<String, u64>,
    #[cfg(test)]
    clock_offset: std::time::Duration,
}
impl State {
    /// The server rules lists, to keep across leaving Rules. An account
    /// whose server state is in doubt (a change still running, rules
    /// unconfirmed, filtering maybe off) loses its list: Rules loads it
    /// again rather than show what may be wrong.
    pub(super) fn take_lists(&mut self) -> KeptLists {
        let mut cache = std::mem::take(&mut self.cache);
        cache.retain(|id, _| {
            !self.in_flight_op.contains_key(id)
                && !self.filtering_off_warning.contains_key(id)
                && !self.unconfirmed_rules.iter().any(|(acc, _)| acc == id)
        });
        KeptLists {
            cache,
            list_gen: std::mem::take(&mut self.list_gen),
            #[cfg(test)]
            clock_offset: self.clock_offset,
        }
    }
    pub(super) fn restore_lists(&mut self, kept: KeptLists) {
        self.cache = kept.cache;
        self.list_gen = kept.list_gen;
        #[cfg(test)]
        {
            self.clock_offset = kept.clock_offset;
        }
    }
}
/// How long a fetched server rules list counts as fresh. Past that, Rules
/// still shows it and searches it, and loads it again in the background.
const RULES_FRESH_SECS: u64 = 300;
fn tr(_ui: &Desktop, key: &str) -> String {
    crate::i18n::tr_str(key)
}
fn gmail(a: &Account) -> bool {
    a.gmail
        || matches!(
            a.email.to_ascii_lowercase().split_once('@'),
            Some((_, "gmail.com" | "googlemail.com"))
        )
}
/// Signed in with Google: Gmail filters are managed through the Gmail API.
fn gmail_oauth(a: &Account) -> bool {
    a.google && a.provider == "imap"
}
fn supported(a: &Account) -> bool {
    gmail_oauth(a)
        || (!gmail(a)
            && matches!(
                a.provider.as_str(),
                "imap" | "proton" | "outlook" | "proton-native"
            ))
}
pub(super) fn label(r: &Value) -> String {
    if r["criteria"].is_object() && r["displayName"].is_null() {
        return gmail_label(r);
    }
    ["displayName", "Name", "id"]
        .iter()
        .find_map(|k| r[*k].as_str())
        .unwrap_or_default()
        .into()
}
/// A rule's name for messages about an operation on it: a Gmail filter is
/// named by what it matches, never by its opaque ID (empty when it matches
/// nothing Bareed can name).
pub(crate) fn op_label(r: &Value) -> String {
    if r["criteria"].is_object() && r["displayName"].is_null() {
        return gmail_title(r);
    }
    label(r)
}
/// Gmail filters have no name: their title is what they match.
pub(super) fn gmail_label(r: &Value) -> String {
    let title = gmail_title(r);
    if title.is_empty() {
        rid(r).to_owned()
    } else {
        title
    }
}
fn gmail_title(r: &Value) -> String {
    let c = &r["criteria"];
    let mut parts = vec![];
    for (key, title) in [
        ("from", "From"),
        ("to", "To"),
        ("subject", "Subject"),
        ("query", "Has the words"),
        ("negatedQuery", "Doesn't have"),
    ] {
        let v = val(c, &format!("/{key}"));
        if !v.trim().is_empty() && parts.len() < 2 {
            parts.push(format!("{}: {}", crate::i18n::tr_str(title), v.trim()));
        }
    }
    if parts.is_empty() && c["hasAttachment"] == true {
        parts.push(crate::i18n::tr_str("Has attachment"));
    }
    parts.join(", ")
}
fn provider_name(a: &Account) -> String {
    match a.provider.as_str() {
        "outlook" => "Microsoft".into(),
        "proton" | "proton-native" => "Proton".into(),
        _ if gmail_oauth(a) => "Gmail".into(),
        _ => a
            .email
            .split_once('@')
            .map_or("IMAP".into(), |(_, s)| s.to_owned()),
    }
}
pub(super) fn enabled(r: &Value) -> bool {
    r["isEnabled"] == true || r["enabled"] == true || r["Status"] == 1
}
pub(super) fn locked(r: &Value) -> bool {
    r["isReadOnly"] == true || r["hasError"] == true
}
fn job(account: &str, change: Value) -> Value {
    json!({"op":"server-rules","account":account,"change":change})
}
pub(super) fn header(account: &str) -> String {
    format!("@rules/{account}")
}
/// A copy of a server rule to create, as Duplicate starts one.
pub(super) fn duplicate_draft(before: &Value, a: &Account, ui: &Desktop) -> Value {
    editor::duplicate_draft(before, a, ui)
}
/// A Microsoft rule's condition or action, named as the rule editor names it.
pub(super) fn graph_label(key: &str) -> String {
    crate::i18n::tr_str(&editor::friendly(key))
}
/// Appends a Sieve rule block to an existing script cleanly (before any
/// top-level `stop;`), updating required extensions.
pub(super) fn append_sieve_rule(existing: &str, addition: &str, caps: &str) -> Result<String> {
    editor::append_sieve_rule(existing, addition, caps)
}
/// A server's error about one rule, as Bareed says it.
pub(super) fn friendly_rule_error(raw: &str, ui: &Desktop) -> String {
    editor::friendly_server_error(raw, ui).0
}
/// "1,000 rules", or "12 of 1,000 rules" while searching.
fn rule_count(shown: usize, total: usize, searching: bool) -> String {
    if searching {
        crate::i18n::tr_n_fmt(
            "{0} of {1} rule",
            "{0} of {1} rules",
            total as i64,
            &[&group_digits(shown), &group_digits(total)],
        )
    } else {
        crate::i18n::tr_n_fmt("{0} rule", "{0} rules", total as i64, &[&group_digits(total)])
    }
}
/// A count with its thousands marked, as the language marks them.
pub(crate) fn group_digits(n: usize) -> String {
    let digits = n.to_string();
    let sep = if crate::i18n::is_rtl() { '\u{066C}' } else { ',' };
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(c);
    }
    out
}
/// A source of rules in the Rules list: Bareed rules (per account when
/// multiple accounts exist), or one account's server rules. Every other row
/// there is a rule of the source above it.
pub(super) fn rule_source(e: &Entry) -> bool {
    e.id == "@rules/"
        || e.id.starts_with("@local/")
        || (e.id.starts_with("@rules/") && e.tab != "rule")
}
pub(super) fn local_header(account: &str, current: &str) -> String {
    if account == current || account.is_empty() {
        "@rules/".into()
    } else {
        format!("@local/{account}")
    }
}
pub(super) fn rid(r: &Value) -> &str {
    r["id"]
        .as_str()
        .or_else(|| r["ID"].as_str())
        .unwrap_or_default()
}
/// Puts `rows` in the model shown, in place when it is ours, and only when
/// they changed.
impl Workspace {
    pub(super) fn rules_supported(&self) -> bool {
        supported(self.current())
    }
    pub(super) fn rule_sections(&mut self, rows: &mut Vec<Entry>, ui: &Desktop) {
        // A list is kept however old it is: a stale one shows (and is
        // searched) while a newer one loads. Only a removed account's goes.
        let accounts = &self.accounts;
        self.server
            .cache
            .retain(|id, _| accounts.iter().any(|a| &a.id == id));
        // Search rules finds server rules too, by name, state or what they do.
        let query = crate::search::normalize(ui.get_search().as_str());
        self.server
            .last_errors
            .retain(|id, _| accounts.iter().any(|a| &a.id == id));
        self.server
            .loading_accounts
            .retain(|id| accounts.iter().any(|a| &a.id == id));
        // Group local Bareed rules by account when several accounts exist,
        // keeping the single `@rules/` header for one-account setups.
        let incoming_local = std::mem::take(rows);
        let current_id = self.current().id.clone();
        if self.accounts.len() <= 1 {
            let local_total = incoming_local.len();
            if query.is_empty() {
                self.server.local_total = local_total;
            }
            let local_count =
                rule_count(local_total, self.server.local_total.max(local_total), !query.is_empty());
            let subtitle = if let Some(a) = self.accounts.first() {
                crate::i18n::tr1(
                    "Run in Bareed while it's open, on {}.",
                    &crate::bidi::safe_address(&a.email),
                )
            } else {
                tr(ui, "Run in Bareed while it's open, on this account.")
            };
            rows.push(Entry {
                id: "@rules/".into(),
                folder: current_id,
                count: local_total,
                meta: local_count,
                title: tr(ui, "Bareed rules"),
                subtitle,
                rule_state: "local".into(),
                ..Default::default()
            });
            if !self.server.collapsed.contains("@rules/") {
                rows.extend(incoming_local);
            }
        } else {
            // Order: current account first under `@rules/`, then every other account under `@local/<id>`.
            let mut ordered: Vec<&Account> = self
                .accounts
                .iter()
                .filter(|a| a.id == current_id)
                .collect();
            ordered.extend(self.accounts.iter().filter(|a| a.id != current_id));
            for a in ordered {
                let hdr_id = local_header(&a.id, &current_id);
                let mut group: Vec<Entry> = incoming_local
                    .iter()
                    .filter(|e| e.folder == a.id || (e.folder.is_empty() && a.id == current_id))
                    .cloned()
                    .collect();
                let count = group.len();
                let count_label = rule_count(count, count, !query.is_empty());
                let folded = self.server.collapsed.contains(&hdr_id);
                rows.push(Entry {
                    id: hdr_id,
                    folder: a.id.clone(),
                    count,
                    meta: count_label,
                    title: format!(
                        "{} – {}",
                        tr(ui, "Bareed rules"),
                        crate::bidi::safe_address(&a.email)
                    ),
                    subtitle: crate::i18n::tr1(
                        "Run in Bareed while it's open, on {}.",
                        &crate::bidi::safe_address(&a.email),
                    ),
                    rule_state: "local".into(),
                    ..Default::default()
                });
                if !folded {
                    for e in &mut group {
                        if e.folder.is_empty() {
                            e.folder = a.id.clone();
                        }
                    }
                    rows.extend(group);
                }
            }
        }
        for a in &self.accounts {
            let data = self
                .server
                .cache
                .get(&a.id)
                .map(|(_, v)| v)
                .unwrap_or(&Value::Null);
            let provider = provider_name(a);
            let provider = provider.as_str();
            let unavailable = !supported(a) || data["unsupported"] == true;
            let app_password_gmail =
                (gmail(a) && !gmail_oauth(a)) || data["reason"] == "gmail-app-password";
            // A load waiting to be sent is already loading.
            let loading = self.server.loading_accounts.contains(&a.id)
                || self
                    .server
                    .pending_auto_loads
                    .iter()
                    .any(|r| r["account"] == a.id.as_str());
            let failed = self.server.last_errors.get(&a.id);
            // A list already shown stays while a newer one loads: its rows
            // keep their place, and the count says it's updating.
            let updating = loading && data["rules"].is_array();
            let loading = loading && !updating;
            let no_toggle = data["capabilities"]["toggle"] == false;
            let single_active = data["capabilities"]["singleActive"] == true;
            let active_name = data["rules"]
                .as_array()
                .and_then(|rs| rs.iter().find(|r| enabled(r)).map(label));
            let kind = if self.server.filtering_off_warning.contains_key(&a.id) {
                "error"
            } else if app_password_gmail {
                "app-password"
            } else if unavailable {
                "unsupported"
            } else if loading {
                "loading"
            } else if let Some((_, consent)) = failed {
                if *consent {
                    "reconnect"
                } else {
                    "error"
                }
            } else {
                "server"
            };
            let note = if let Some(warn) = self.server.filtering_off_warning.get(&a.id) {
                warn.short.clone()
            } else if app_password_gmail {
                tr(
                    ui,
                    "Sign in with Google to manage Gmail filters, or use Bareed rules.",
                )
            } else if unavailable {
                tr(
                    ui,
                    if a.provider == "proton" {
                        "Manage filters in Proton"
                    } else {
                        "Server rules not supported"
                    },
                )
            } else if loading {
                tr(ui, "Loading…")
            } else if let Some((_, consent)) = failed {
                tr(
                    ui,
                    if *consent {
                        "Reconnect to manage server rules"
                    } else {
                        "Couldn't load server rules"
                    },
                )
            } else if single_active {
                if let Some(name) = active_name.as_deref() {
                    crate::i18n::tr_fmt(
                        "Active script \"{}\" runs on {}'s servers, even when Bareed is closed. Only one script can be active.",
                        &[
                            &crate::bidi::strip_bidi_controls(name),
                            &crate::bidi::safe_identity(provider),
                        ],
                    )
                } else {
                    crate::i18n::tr_fmt(
                        "No script is active yet. Activate a script to run rules on {}'s servers when Bareed is closed.",
                        &[&crate::bidi::safe_identity(provider)],
                    )
                }
            } else {
                tr(ui, "Run on %1's servers, even when Bareed is closed.")
                    .replace("%1", &crate::bidi::safe_identity(provider))
            };
            let head = rows.len();
            let folded = self.server.collapsed.contains(&header(&a.id));
            rows.push(Entry {
                id: header(&a.id),
                folder: a.id.clone(),
                title: if unavailable {
                    a.email.clone()
                } else {
                    format!(
                        "{} – {}",
                        tr(ui, "Server rules"),
                        crate::bidi::safe_address(&a.email)
                    )
                },
                subtitle: note,
                rule_state: kind.into(),
                tab: if unavailable { "unsupported" } else { "header" }.into(),
                ..Default::default()
            });
            for r in data["rules"].as_array().into_iter().flatten() {
                let is_unconfirmed = self
                    .server
                    .unconfirmed_rules
                    .contains(&(a.id.clone(), rid(r).to_owned()));
                let state = if is_unconfirmed {
                    "Unconfirmed — refresh to check"
                } else if locked(r) {
                    "Edit in Outlook on the web"
                } else if single_active {
                    if enabled(r) {
                        "Active — runs on server"
                    } else {
                        "Inactive — does not run"
                    }
                } else if no_toggle || enabled(r) {
                    // Gmail filters are always on while they exist.
                    if no_toggle {
                        "Active"
                    } else {
                        "Enabled"
                    }
                } else {
                    "Disabled"
                };
                let title = crate::bidi::strip_bidi_controls(&label(r));
                let line = editor::one_line(r, a, &data["capabilities"], ui);
                if !query.is_empty()
                    && !crate::search::normalize(&format!("{title} {} {line}", tr(ui, state)))
                        .contains(&query)
                {
                    continue;
                }
                rows[head].count += 1;
                if folded {
                    continue;
                }
                rows.push(Entry {
                    id: format!("{}/{}", header(&a.id), rid(r)),
                    folder: a.id.clone(),
                    title,
                    subtitle: tr(ui, state),
                    // On or off shows in the row's box; any other state
                    // is named beside it.
                    meta: if matches!(state, "Enabled" | "Disabled") {
                        String::new()
                    } else {
                        tr(ui, state)
                    },
                    preview: line,
                    // The box turns the rule on or off as Toggle does, where
                    // Toggle can.
                    rule_on: (!locked(r) && !no_toggle).then(|| enabled(r)),
                    rule_enabled: no_toggle || enabled(r),
                    rule_problem: is_unconfirmed || r["hasError"] == true,
                    rule_locked: locked(r),
                    rule_state: if is_unconfirmed {
                        "conflict"
                    } else if r["hasError"] == true {
                        "error"
                    } else if locked(r) {
                        "locked"
                    } else if no_toggle || enabled(r) {
                        "on"
                    } else {
                        "off"
                    }
                    .into(),
                    tab: "rule".into(),
                    ..Default::default()
                })
            }
            if let Some(all) = data["rules"].as_array() {
                let count = rule_count(rows[head].count, all.len(), !query.is_empty());
                rows[head].meta = if updating {
                    crate::i18n::tr_fmt("{} · Updating…", &[&count])
                } else {
                    count
                };
            }
        }
    }
    /// The server rule of rule row `row`, as last listed.
    pub(super) fn server_rule(&self, row: &Entry) -> Value {
        self.rule_at(row)
    }
    fn rule_at(&self, row: &Entry) -> Value {
        self.server
            .cache
            .get(&row.folder)
            .and_then(|(_, v)| v["rules"].as_array())
            .and_then(|rs| {
                rs.iter()
                    .find(|r| row.id == format!("{}/{}", header(&row.folder), rid(r)))
            })
            .cloned()
            .unwrap_or_default()
    }
    pub(super) fn show_rule_section(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        let row = &self.entries[i];
        let r = self.rule_at(row);
        if self.selected_id != row.id || self.selected != r {
            self.clear_detail(ui);
            self.selected_id = self.entries[i].id.clone();
            self.selected = r.clone();
        }
        let row = &self.entries[i];
        ui.set_picked(i as i32);
        self.sync_rule_list(ui);
        ui.set_subject(row.title.as_str().into());
        ui.set_subject_rtl(crate::i18n::is_rtl());
        ui.set_sender(row.subtitle.as_str().into());
        ui.set_body_rtl(crate::i18n::is_rtl());
        super::rules_view::show_rule_parts(ui, &row.rule_state, vec![], vec![]);
        if row.id == "@rules/" || row.id.starts_with("@local/") {
            if !row.folder.is_empty() {
                if let Some(pos) = self.accounts.iter().position(|a| a.id == row.folder) {
                    self.account = pos;
                }
            }
            ui.set_body(
                tr(
                    ui,
                    "Bareed rules run on this computer while Bareed is open, for this account. Choose New to create one.",
                )
                .into(),
            );
            use super::rules_files::{EXPORT, IMPORT};
            sync_tools(ui, &["New", IMPORT, EXPORT]);
            return Ok(());
        }
        let account_id = row.folder.clone();
        let tab = row.tab.clone();
        let Some(account) = self.accounts.iter().find(|a| a.id == account_id).cloned() else {
            ui.set_body("".into());
            sync_tools(ui, &[]);
            return Ok(());
        };
        let data = self
            .server
            .cache
            .get(&account_id)
            .map(|(_, d)| d.clone())
            .unwrap_or(Value::Null);
        let mut tools = vec![];
        if tab == "unsupported" {
            let app_password_gmail = (gmail(&account) && !gmail_oauth(&account))
                || data["reason"] == "gmail-app-password";
            let text = if app_password_gmail {
                tr(
                    ui,
                    "This Gmail account was added with an app password, so Bareed can't reach its Gmail filters. To manage Gmail filters here, remove it and add it again with Sign in with Google. You can also use Bareed rules.",
                )
            } else if account.provider == "proton" {
                tr(
                    ui,
                    "Proton Mail Bridge doesn't share filters with other apps. Manage filters in Proton, or use Bareed rules.",
                )
            } else {
                tr(
                    ui,
                    "This server doesn't offer server rules. Use Bareed rules instead. They run while Bareed is open.",
                )
            };
            ui.set_body(text.into());
            sync_tools(ui, &tools);
            return Ok(());
        }
        if r.is_object() {
            tools.push("Server rules");
            if data["rules"].is_array() {
                tools.push("New")
            }
            if locked(&r) {
                ui.set_body(
                    tr(
                        ui,
                        if r["hasError"] == true {
                            "Outlook reported a rule error. Edit in Outlook on the web."
                        } else {
                            "This rule is read-only. Edit in Outlook on the web."
                        },
                    )
                    .into(),
                );
                tools.push(super::rules_import::COPY);
            } else {
                tools.push("Edit");
                // Gmail filters can't be turned off, only deleted.
                if data["capabilities"]["toggle"] != false {
                    tools.push("Toggle");
                }
                tools.extend(["Duplicate", "Test rule", super::rules_import::COPY]);
                if data["capabilities"]["reorder"] == true && self.server.view.sort == "Run order" {
                    tools.extend(["Move up", "Move down"])
                }
                tools.push("Delete");
                // When it runs and what it does, as two lists; a Sieve
                // script as written.
                match editor::when_do(&r, &account, &data["capabilities"], ui) {
                    Some((when, then)) => {
                        ui.set_body("".into());
                        super::rules_view::show_rule_parts(ui, &self.entries[i].rule_state, when, then);
                    }
                    None => ui.set_body(editor::summary(&r, &account, &data["capabilities"], ui).into()),
                }
            }
            // A rule copied to Bareed rules says so, and opens its copy.
            if let Some(note) = self.copied_note(&account_id, rid(&r)) {
                tools.push(super::rules_link::OPEN_COPY);
                let said = ui.get_body().to_string();
                let body = if said.is_empty() {
                    note
                } else {
                    [said, note].join("\n\n")
                };
                ui.set_body(body.into());
            }
            sync_tools(ui, &tools);
            return Ok(());
        }
        // An account header: never a blank pane.
        let loaded = data["rules"].as_array();
        if loaded.is_none() && !self.server.last_errors.contains_key(&account_id) {
            self.queue_rule_load(&account_id, false);
        }
        let loading = self.server.loading_accounts.contains(&account_id)
            || self
                .server
                .pending_auto_loads
                .iter()
                .any(|r| r["account"] == account_id.as_str());
        let provider = provider_name(&account);
        let body = if let Some(warn) = self.server.filtering_off_warning.get(&account_id) {
            tools.push("Server rules");
            if loaded.is_some() {
                tools.push("New");
            }
            warn.detail.clone()
        } else if let Some(rules) = loaded {
            tools.extend(["Server rules", "New"]);
            if !rules.is_empty() {
                tools.push(super::rules_import::COPY_ALL);
            }
            if rules.is_empty() {
                crate::i18n::tr_fmt(
                    "No server rules yet. Choose New to create a rule that runs on {}'s servers even when Bareed is closed.",
                    &[&crate::bidi::safe_identity(&provider)],
                )
            } else {
                let count = rules.len().to_string();
                crate::i18n::tr_n_fmt(
                    "{0} server rule runs on {1}'s servers, even when Bareed is closed. Choose a rule to see or change it.",
                    "{0} server rules run on {1}'s servers, even when Bareed is closed. Choose a rule to see or change it.",
                    rules.len() as i64,
                    &[&count, &crate::bidi::safe_identity(&provider)],
                )
            }
        } else if loading {
            tools.push("Server rules");
            tr(ui, "Loading server rules…")
        } else if let Some((error, consent)) = self.server.last_errors.get(&account_id) {
            if *consent {
                tools.extend(["Reconnect", "Server rules"]);
                format!(
                    "{}\n\n{}",
                    tr(ui, CONSENT),
                    tr(
                        ui,
                        "Choose Reconnect to sign in again and allow Bareed to manage server rules.",
                    )
                )
            } else {
                tools.extend(["Server rules", "Reconnect"]);
                format!(
                    "{}\n\n{}",
                    crate::i18n::tr1("Couldn't load server rules. {}", error),
                    tr(
                        ui,
                        "Choose Refresh to try again, or Reconnect if this account's sign-in changed.",
                    )
                )
            }
        } else {
            tools.push("Server rules");
            tr(ui, "Choose Refresh to load server rules.")
        };
        ui.set_body(body.into());
        sync_tools(ui, &tools);
        Ok(())
    }
    /// The time rules lists are dated by.
    fn rules_now(&self) -> std::time::Instant {
        #[cfg(test)]
        {
            std::time::Instant::now() + self.server.clock_offset
        }
        #[cfg(not(test))]
        {
            std::time::Instant::now()
        }
    }
    /// A change to `account`'s server rules is on its way: lists read
    /// before it no longer count (its reply brings the rules as they are
    /// after it), so none can show the rules from before the change, and
    /// none keeps the account "Updating…".
    pub(super) fn supersede_rule_lists(&mut self, account: &str) {
        self.bump_list_gen(account);
        self.server.loading_accounts.remove(account);
        self.server
            .pending_auto_loads
            .retain(|r| r["account"] != account);
    }
    /// Keeps `data` as `account`'s latest rules list, dated now.
    fn cache_rules(&mut self, account: &str, data: Value) {
        let now = self.rules_now();
        self.server.cache.insert(account.into(), (now, data));
    }
    /// A list younger than `RULES_FRESH_SECS`: no need to load it again.
    /// An older one is still shown; its age only decides when to reload.
    fn rule_cache_fresh(&self, account: &str) -> bool {
        let now = self.rules_now();
        self.server.cache.get(account).is_some_and(|(at, _)| {
            now.saturating_duration_since(*at).as_secs() < RULES_FRESH_SECS
        })
    }
    /// Puts `account`'s server state in doubt, as a change Bareed couldn't
    /// confirm leaves it: `"unconfirmed"` marks its first rule so, and
    /// `"filtering-off"` warns that filtering may be off.
    #[cfg(test)]
    pub(super) fn doubt_server_rules(&mut self, account: &str, how: &str) {
        match how {
            "unconfirmed" => {
                let first = self
                    .server
                    .cache
                    .get(account)
                    .and_then(|(_, d)| d["rules"].as_array()?.first().map(|r| rid(r).to_owned()))
                    .unwrap_or_default();
                self.server
                    .unconfirmed_rules
                    .insert((account.to_owned(), first));
            }
            _ => {
                self.server.filtering_off_warning.insert(
                    account.to_owned(),
                    FilteringWarning {
                        short: "Filtering may be off".into(),
                        detail: String::new(),
                    },
                );
            }
        }
    }
    /// Moves the rules clock on by `by`, as if that much time had passed.
    #[cfg(test)]
    pub(super) fn advance_rules_clock(&mut self, by: std::time::Duration) {
        self.server.clock_offset += by;
    }
    /// Queues a background list of `account`'s server rules for the app to
    /// send, unless one is already queued or running, or (without `force`)
    /// its rules are still fresh.
    pub(super) fn queue_rule_load(&mut self, account: &str, force: bool) -> bool {
        if !self
            .accounts
            .iter()
            .any(|a| a.id == account && supported(a))
        {
            return false;
        }
        if self
            .server
            .pending_auto_loads
            .iter()
            .any(|r| r["account"] == account)
        {
            return false;
        }
        if !force && (self.server.loading_accounts.contains(account) || self.rule_cache_fresh(account)) {
            return false;
        }
        let generation = self.bump_list_gen(account);
        let mut req = job(account, json!({"kind":"list"}));
        req["backgroundRefresh"] = json!(true);
        req["autoLoad"] = json!(true);
        req["listGen"] = json!(generation);
        self.server.pending_auto_loads.push(req);
        true
    }
    /// Starts a newer list generation for `account`: replies to lists sent
    /// before it no longer change what Rules shows.
    fn bump_list_gen(&mut self, account: &str) -> u64 {
        let generation = self.server.list_gen.entry(account.to_owned()).or_default();
        *generation = generation.saturating_add(1);
        *generation
    }
    fn current_list_gen(&self, account: &str) -> u64 {
        self.server.list_gen.get(account).copied().unwrap_or(0)
    }
    /// A list of `account`'s rules at its current generation.
    fn list_job(&self, account: &str, change: Value) -> Value {
        let mut req = job(account, change);
        req["listGen"] = json!(self.current_list_gen(account));
        req
    }
    /// A list sent before the account's newest one began.
    fn stale_list(&self, account: &str, list_gen: Option<u64>) -> bool {
        list_gen.is_some_and(|g| g < self.current_list_gen(account))
    }
    /// Entering Rules or searching rules loads, in the background, every
    /// supported account whose rules are missing or stale, so a search
    /// covers every account. An account whose last load failed waits for
    /// Refresh or Reconnect.
    pub(super) fn queue_rule_auto_loads(&mut self) {
        let ids: Vec<String> = self
            .accounts
            .iter()
            .filter(|a| supported(a))
            .map(|a| a.id.clone())
            .collect();
        for id in ids {
            if !self.server.last_errors.contains_key(&id) {
                self.queue_rule_load(&id, false);
            }
        }
    }
    pub(crate) fn has_pending_server_rule_loads(&self) -> bool {
        !self.server.pending_auto_loads.is_empty()
    }
    /// The queued background loads, now marked as loading. The app sends
    /// each one and calls `server_rule_load_not_dispatched` for any it couldn't.
    pub(crate) fn take_pending_server_rule_loads(&mut self) -> Vec<Value> {
        let loads = std::mem::take(&mut self.server.pending_auto_loads);
        for r in &loads {
            self.server.loading_accounts.insert(val(r, "/account"));
        }
        loads
    }
    /// A list that won't be answered is no longer loading, unless a newer
    /// list for the account has started since. True when it stopped loading.
    pub(crate) fn server_rule_load_not_started(
        &mut self,
        account: &str,
        list_gen: Option<u64>,
    ) -> bool {
        if self.stale_list(account, list_gen) {
            return false;
        }
        self.server.loading_accounts.remove(account)
    }
    /// A list the app couldn't send: Rules says so (Refresh tries again)
    /// rather than showing "Loading…" for a list that never runs.
    pub(crate) fn server_rule_load_not_dispatched(
        &mut self,
        account: &str,
        list_gen: Option<u64>,
        ui: Option<&Desktop>,
    ) {
        if !self.server_rule_load_not_started(account, list_gen) {
            return;
        }
        self.server.last_errors.insert(
            account.to_owned(),
            (
                crate::i18n::tr_str("Background workers are busy. Try again shortly."),
                false,
            ),
        );
        if let Some(ui) = ui {
            if self.section == "Rules" && ui.get_form().is_empty() {
                let _ = self.refresh(ui);
                self.rerender_rule_header(account, ui);
            }
        }
    }
    /// A reconnected account starts over: its old error and rules are
    /// dropped, and Rules loads them again with the new sign-in. Lists sent
    /// with the old sign-in no longer count.
    pub(crate) fn server_account_reconnected(&mut self, account: &str) {
        self.server.last_errors.remove(account);
        self.server.cache.remove(account);
        self.server.loading_accounts.remove(account);
        self.server
            .pending_auto_loads
            .retain(|r| r["account"] != account);
        self.bump_list_gen(account);
        if self.section == "Rules" {
            self.queue_rule_load(account, true);
        }
    }
    /// Shows the selected account header again with what is now known.
    fn rerender_rule_header(&mut self, account: &str, ui: &Desktop) {
        if self.section != "Rules" || !ui.get_form().is_empty() {
            return;
        }
        if let Some(i) = self
            .entries
            .iter()
            .position(|e| e.id == self.row_id && e.id == header(account))
        {
            let _ = self.show_rule_section(i, ui);
        }
    }
    pub(crate) fn rule_revision(&self) -> u64 {
        self.server.revision
    }
    pub(crate) fn mark_pending_live_check(&mut self) {
        if self.server.editor.is_some() {
            self.server.pending_live_check = true;
        }
    }
    pub(crate) fn take_pending_live_check(&mut self) -> Option<(u64, u64)> {
        if self.server.pending_live_check && self.server.editor.is_some() {
            self.server.pending_live_check = false;
            Some((self.server.revision, self.form_version))
        } else {
            None
        }
    }
    fn next_server_token(&mut self) -> u64 {
        self.server.next_token = self.server.next_token.wrapping_add(1).max(1);
        self.server.next_token
    }
    fn track_server_job(&mut self, account: &str, change: Value, token: Option<u64>) -> Value {
        self.supersede_rule_lists(account);
        let kind = val(&change, "/kind");
        let single_active = self
            .server
            .cache
            .get(account)
            .is_some_and(|(_, d)| d["capabilities"]["singleActive"] == true);
        let rule_label = if kind == "create" {
            op_label(&change["patch"])
        } else {
            op_label(&change["before"])
        };
        if matches!(
            kind.as_str(),
            "deactivate-and-delete" | "toggle" | "delete" | "create" | "update"
        ) {
            self.server.in_flight_op.insert(
                account.to_owned(),
                ServerRuleOp {
                    kind,
                    enabled: change["enabled"].as_bool(),
                    id: rid(&change["before"]).to_owned(),
                    label: rule_label,
                    single_active,
                    background: false,
                    token,
                    reconcile_token: None,
                    reconcile_gen: None,
                    list_gen: None,
                },
            );
        }
        let mut req = job(account, change);
        if single_active {
            req["singleActive"] = json!(true);
        }
        if let Some(t) = token {
            req["token"] = json!(t);
        }
        req
    }
    pub(crate) fn discard_rule_seed(&mut self, account: &str) {
        if self
            .server
            .seed
            .as_ref()
            .is_some_and(|(id, _)| id == account)
        {
            self.server.seed = None;
            self.server.seed_folder = None;
        }
    }
    pub(super) fn rule_from_message(&mut self, clicked: Option<&Value>, ui: &Desktop) -> Result<Option<Value>> {
        let record = clicked.unwrap_or(&self.selected);
        if !self.rules_supported() || !record.is_object() {
            return Ok(None);
        }
        let id = self.current().id.clone();
        let seed = prefill(record);
        let source_folder = prefill_folder(record);
        let seed_folder = (!source_folder.is_empty()).then_some(source_folder);
        let remote = if self.current().provider == "outlook" && seed["headerContains"].is_null() {
            val(record, "/remote")
        } else {
            String::new()
        };
        let cached_unsupported = !matches!(self.current().provider.as_str(), "outlook" | "proton-native")
            && self
                .server
                .cache
                .get(&id)
                .is_some_and(|(_, d)| d["unsupported"] == true);
        self.navigate("Rules", ui)?;
        // This account's rules come with the request below.
        self.server
            .pending_auto_loads
            .retain(|r| r["account"] != id.as_str());
        if cached_unsupported {
            self.open_local_rule_from_seed(&id, &seed, seed_folder.as_deref(), ui)?;
            return Ok(None);
        }
        self.row_id = header(&id);
        self.server.seed = Some((id.clone(), seed));
        self.server.seed_folder = seed_folder;
        Ok(Some(self.list_job(
            &id,
            json!({"kind":"list","sourceMessage":remote}),
        )))
    }
    pub(super) fn server_command(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        let Some(row) = self.entries.iter().find(|e| e.id == self.row_id).cloned() else {
            return Ok(None);
        };
        if row.folder.is_empty() {
            return Ok(None);
        }
        if row.tab == "unsupported" {
            return Ok(None);
        }
        let account = &row.folder;
        if action == "Server rules" {
            // Refresh: this list replaces any older one, and Rules shows it
            // loading right away instead of the last error.
            self.server.last_errors.remove(account);
            self.server.loading_accounts.insert(account.to_owned());
            self.server
                .pending_auto_loads
                .retain(|r| r["account"] != account.as_str());
            let generation = self.bump_list_gen(account);
            let mut req = job(account, json!({"kind":"list"}));
            req["listGen"] = json!(generation);
            if self.section == "Rules" && ui.get_form().is_empty() {
                let _ = self.refresh(ui);
                self.rerender_rule_header(account, ui);
            }
            return Ok(Some(req));
        }
        let before = self.rule_at(&row);
        if action == "New"
            || (!locked(&before)
                && before.is_object()
                && matches!(action, "Edit" | "Duplicate" | "Delete"))
        {
            self.edit_server(account, action, before, Value::Null, ui)?;
            return Ok(None);
        }
        if !before.is_object() || locked(&before) {
            return Ok(None);
        }
        match action {
            "Toggle" => {
                let single_active = self
                    .server
                    .cache
                    .get(account)
                    .is_some_and(|(_, d)| d["capabilities"]["singleActive"] == true);
                let turning_on = !enabled(&before);
                if single_active {
                    if !turning_on {
                        self.confirm_server_toggle(account, before, false, None, ui)?;
                        return Ok(None);
                    }
                    let other_active = self
                        .server
                        .cache
                        .get(account)
                        .and_then(|(_, d)| d["rules"].as_array())
                        .and_then(|rs| {
                            rs.iter()
                                .find(|r| enabled(r) && rid(r) != rid(&before))
                                .map(label)
                        });
                    if other_active.is_some() {
                        self.confirm_server_toggle(account, before, true, other_active, ui)?;
                        return Ok(None);
                    }
                    let token = self.next_server_token();
                    self.server.pending_activate =
                        Some((account.to_owned(), rid(&before).to_owned(), token));
                    return Ok(Some(self.track_server_job(
                        account,
                        json!({"kind":"toggle","enabled":true,"before":before,"expectedActive":""}),
                        Some(token),
                    )));
                }
                Ok(Some(self.track_server_job(
                    account,
                    json!({"kind":"toggle","enabled":turning_on,"before":before}),
                    None,
                )))
            }
            "Move up" | "Move down" => {
                self.move_rule(&row, if action == "Move up" { -1 } else { 1 })
            }
            "Test rule" => Ok(Some(
                json!({"op":"rule-preview","account":account,"body":before}),
            )),
            _ => Ok(None),
        }
    }
    fn move_rule(&mut self, row: &Entry, delta: isize) -> Result<Option<Value>> {
        let Some((_, data)) = self.server.cache.get(&row.folder) else {
            return Ok(None);
        };
        if data["capabilities"]["reorder"] != true {
            return Ok(None);
        }
        let r = self.rule_at(row);
        let rs = data["rules"].as_array().ok_or("Missing rules")?;
        let Some(i) = rs
            .iter()
            .position(|x| x == &r)
            .and_then(|i| i.checked_add_signed(delta))
            .filter(|i| *i < rs.len())
        else {
            return Ok(None);
        };
        if locked(&r) || locked(&rs[i]) {
            return Ok(None);
        }
        self.supersede_rule_lists(&row.folder);
        Ok(Some(job(
            &row.folder,
            json!({"kind":"reorder","before":r,"sequence":i+1}),
        )))
    }
    /// The on/off box of rule row `i`: picks the rule and turns it on or
    /// off, as Toggle does.
    pub fn toggle_rule_row(&mut self, i: usize, ui: &Desktop) -> Result<Option<Value>> {
        if self.section != "Rules" {
            return Ok(None);
        }
        let Some(row) = self.entries.get(i).filter(|e| e.rule_on.is_some()).cloned() else {
            return Ok(None);
        };
        if self.row_id != row.id {
            self.pick(i, ui)?;
        }
        if row.id.starts_with("@rules/") {
            return self.command("Toggle", ui);
        }
        // A Bareed rule is turned over where it is kept, so the box works
        // before the rule's details have been read.
        Ok(Some(json!({"op":"toggle-rule","id":row.id})))
    }
    /// Folds the rule source of row `i` shut ("collapse"), opens it
    /// ("expand") or turns it over ("toggle"). On a rule, only "collapse"
    /// acts: it folds the rule's source and picks it, as a tree does.
    pub fn rule_group(&mut self, i: usize, how: &str, ui: &Desktop) -> Result<()> {
        if self.section != "Rules" {
            return Ok(());
        }
        let Some(source) = self.entries.get(..=i).and_then(|s| s.iter().rposition(rule_source)) else {
            return Ok(());
        };
        let id = self.entries[source].id.clone();
        let folded = self.server.collapsed.contains(&id);
        let fold = match how {
            "collapse" => true,
            "expand" => false,
            _ => !folded,
        };
        if source != i && !fold {
            return Ok(());
        }
        // The rule picked folds away with its source: the source is picked.
        if fold
            && self.row_id != id
            && self.picked_row().is_some_and(|p| p > source && self.entries.get(source + 1..=p).is_some_and(|s| !s.iter().any(rule_source)))
        {
            self.pick(source, ui)?;
        }
        if fold == folded {
            return Ok(());
        }
        if fold {
            self.server.collapsed.insert(id);
        } else {
            self.server.collapsed.remove(&id);
        }
        self.refresh(ui)
    }
    /// Opens rule row `i` to edit, on a double click or Enter. Enter on a
    /// source folds it shut or open.
    pub fn open_rule(&mut self, i: usize, ui: &Desktop) -> Result<Option<Value>> {
        let Some(row) = self.entries.get(i).cloned() else {
            return Ok(None);
        };
        if self.section != "Rules" {
            self.pick(i, ui)?;
            return Ok(None);
        }
        if rule_source(&row) {
            if self.row_id != row.id {
                self.pick(i, ui)?;
            }
            if row.count > 0 {
                self.rule_group(i, "toggle", ui)?;
            }
            return Ok(None);
        }
        if self.row_id != row.id {
            self.pick(i, ui)?;
        }
        if row.id.starts_with("@rules/") {
            // Read-only rules have no Edit.
            if !ui.get_tools().iter().any(|t| t == "Edit") {
                return Ok(None);
            }
            return self.command("Edit", ui);
        }
        if self.selected_id == row.id && self.selected.is_object() && self.loading.wait("Edit").is_none() {
            return self.command("Edit", ui);
        }
        // Edit opens when the rule's details arrive.
        self.server.edit_when_shown = Some(row.id);
        Ok(None)
    }
    /// A Bareed rule's details arrived: opens Edit if a double click or
    /// Enter asked for it while they were read.
    pub(super) fn edit_rule_when_shown(&mut self, ui: &Desktop) -> Result<()> {
        if self.section == "Rules"
            && !self.selected_id.is_empty()
            && self.server.edit_when_shown.as_deref() == Some(self.selected_id.as_str())
        {
            self.server.edit_when_shown = None;
            if let Some(req) = self.command("Edit", ui)? {
                tracing::debug!(op = %req["op"], "Edit asked for work");
            }
        }
        Ok(())
    }
    pub(crate) fn drag_server_rule(&mut self, i: usize, delta: isize) -> Result<Option<Value>> {
        if self.section != "Rules" || delta == 0 {
            return Ok(None);
        }
        let Some(row) = self.entries.get(i).filter(|e| e.tab == "rule").cloned() else {
            return Ok(None);
        };
        // Rules move only where they are listed in the order they run.
        if self.server.view.sort != "Run order" {
            return Ok(None);
        }
        self.move_rule(&row, delta)
    }
    pub(crate) fn server_result(
        &mut self,
        account: &str,
        result: std::result::Result<Value, String>,
        ui: &Desktop,
    ) {
        let _ = self.finish_server_rule(account, None, true, result, ui);
    }
    fn repair_deleted_rule_selection(&mut self, account: &str) {
        let prefix = format!("{}/", header(account));
        let Some(selected_rid) = self.row_id.strip_prefix(&prefix) else {
            return;
        };
        let still_exists = self
            .server
            .cache
            .get(account)
            .and_then(|(_, d)| d["rules"].as_array())
            .is_some_and(|rs| rs.iter().any(|r| rid(r) == selected_rid));
        if !still_exists {
            self.row_id = header(account);
        }
    }
    pub(super) fn set_reconcile_banner(&self, kind: &str, text: &str, hint: &str, ui: &Desktop) {
        ui.set_rule_reconcile_kind(kind.into());
        ui.set_rule_reconcile_text(text.into());
        ui.set_rule_reconcile_hint(hint.into());
    }
    pub(super) fn set_reconcile_progress_banner(&self, confirmed: bool, ui: &Desktop) -> String {
        let (text_key, hint_key) = if confirmed {
            (
                "Rule created. Waiting for it to appear on the server…",
                "Editing is paused while Bareed waits for the new rule to appear on the server.",
            )
        } else {
            (
                "This rule may have been created. Refreshing…",
                "Editing is paused while Bareed checks whether the rule was created.",
            )
        };
        let text = tr(ui, text_key);
        let hint = tr(ui, hint_key);
        self.set_reconcile_banner("progress", &text, &hint, ui);
        text
    }
    fn reconcile_consent_banner(&self, confirmed: bool, ui: &Desktop) -> (String, String) {
        if confirmed {
            (
                tr(
                    ui,
                    "Rule created. Reconnect this account to refresh server rules.",
                ),
                tr(
                    ui,
                    "Editing is paused until you reconnect and Bareed refreshes the server list.",
                ),
            )
        } else {
            (
                tr(ui, CONSENT),
                tr(
                    ui,
                    "Editing is paused until you reconnect and Bareed checks whether the rule was created.",
                ),
            )
        }
    }
    fn reconcile_error_banner(&self, confirmed: bool, ui: &Desktop) -> (String, String) {
        if confirmed {
            (
                tr(
                    ui,
                    "Rule created, but Bareed couldn't refresh the server list. Try again.",
                ),
                tr(
                    ui,
                    "Editing is paused until Refresh loads the updated server list.",
                ),
            )
        } else {
            (
                tr(
                    ui,
                    "Couldn't check whether the rule was created. Try again.",
                ),
                tr(
                    ui,
                    "Editing is paused until Refresh confirms whether the rule was created.",
                ),
            )
        }
    }
    fn find_pending_create_id(
        rules: &[Value],
        target_name: &str,
        created_id: Option<&str>,
        known_ids: &std::collections::HashSet<String>,
    ) -> Option<String> {
        if let Some(cid) = created_id.filter(|s| !s.is_empty()) {
            return rules
                .iter()
                .find(|r| rid(r) == cid)
                .map(|r| rid(r).to_owned());
        }
        if target_name.is_empty() {
            return None;
        }
        rules
            .iter()
            .find(|r| label(r).trim() == target_name && !known_ids.contains(rid(r)))
            .map(|r| rid(r).to_owned())
    }
    pub(super) fn focus_form_target(&self, target: &str, ui: &Desktop) {
        let resolved = if target == "first-field"
            && !self
                .fields
                .first()
                .is_some_and(|f| !f.heading && !f.advanced)
        {
            "Save"
        } else {
            target
        };
        ui.set_form_focus_target(resolved.into());
        let next = ui.get_form_focus_tick().wrapping_add(1).max(1);
        ui.set_form_focus_tick(next);
    }
    pub(crate) fn has_pending_create_consent(&self) -> bool {
        self.pending_create_consent_account().is_some()
    }
    pub(crate) fn pending_create_consent_account(&self) -> Option<String> {
        self.server.editor.as_ref().and_then(|ed| {
            (ed.pending_create_reconcile.is_some() && ed.pending_create_needs_consent)
                .then(|| ed.account().to_owned())
        })
    }
    #[cfg(test)]
    pub(super) fn expire_server_cache(&mut self, account: &str, remove: bool) {
        if remove {
            self.server.cache.remove(account);
        } else if self.server.cache.contains_key(account) {
            // Ages this account's list past fresh; the others keep their age.
            let by = std::time::Duration::from_secs(RULES_FRESH_SECS + 5);
            self.advance_rules_clock(by);
            for (id, (at, _)) in self.server.cache.iter_mut() {
                if id != account {
                    *at += by;
                }
            }
        }
    }
    pub(crate) fn accepts_pending_create_reconcile_missing(
        &self,
        account: &str,
        op: Option<&ServerRuleOp>,
    ) -> bool {
        self.server
            .editor
            .as_ref()
            .is_some_and(|ed| ed.accepts_reconcile_missing(account, op))
    }
    pub(crate) fn accepts_pending_create_reconcile_failure(
        &self,
        account: &str,
        op: Option<&ServerRuleOp>,
    ) -> bool {
        self.server
            .editor
            .as_ref()
            .is_some_and(|ed| ed.accepts_reconcile_failure(account, op))
    }
    pub(crate) fn pending_create_list_finds_rule(&self, account: &str, data: &Value) -> bool {
        let Some((pending_name, created_id, known_ids)) =
            self.server.editor.as_ref().and_then(|ed| {
                ed.is_pending_create(account)
                    .then(|| {
                        ed.pending_create_reconcile.as_ref().map(|n| {
                            (
                                n.clone(),
                                ed.pending_create_id.clone(),
                                ed.known_ids_clone(),
                            )
                        })
                    })
                    .flatten()
            })
        else {
            return false;
        };
        data["rules"].as_array().is_some_and(|rs| {
            Self::find_pending_create_id(
                rs,
                pending_name.trim(),
                created_id.as_deref(),
                &known_ids,
            )
            .is_some()
        })
    }
    pub(crate) fn resume_pending_create_after_reconnect(
        &mut self,
        ui: &Desktop,
    ) -> Option<(String, Value)> {
        let (account, editor_gen, confirmed) = self.server.editor.as_ref().and_then(|ed| {
            ed.pending_create_reconcile.as_ref().map(|_| {
                (
                    ed.account().to_owned(),
                    ed.editor_gen,
                    ed.pending_create_confirmed,
                )
            })
        })?;
        let token = self.next_server_token();
        if let Some(ed) = self.server.editor.as_mut() {
            ed.pending_create_needs_consent = false;
            ed.reconcile_floor = Some(token);
            ed.reconcile_token = Some(token);
            ui.set_form_actions(strings(ed.editor_actions()));
        }
        ui.set_sign_in_status("".into());
        ui.set_sign_in_announcement("".into());
        ui.set_rule_conflict_active(true);
        ui.set_rule_picker_open_index(-1);
        let text = self.set_reconcile_progress_banner(confirmed, ui);
        ui.set_status(text.into());
        ui.set_status_details("".into());
        ui.set_status_details_open(false);
        self.focus_form_target("Refresh", ui);
        let mut req = job(&account, json!({"kind": "list"}));
        req["backgroundRefresh"] = json!(true);
        req["reconcileToken"] = json!(token);
        req["reconcileGen"] = json!(editor_gen);
        Some((account, req))
    }
    pub(crate) fn fail_pending_create_reconcile(
        &mut self,
        account: &str,
        details: &str,
        ui: &Desktop,
    ) -> bool {
        let Some((needs_consent, confirmed, actions)) = self
            .server
            .editor
            .as_mut()
            .filter(|ed| ed.is_pending_create(account) && ed.pending_create_reconcile.is_some())
            .map(|ed| {
                ed.reconcile_token = None;
                ed.pending_create_missing_checks = 0;
                (
                    ed.pending_create_needs_consent,
                    ed.pending_create_confirmed,
                    ed.editor_actions(),
                )
            })
        else {
            return false;
        };
        ui.set_form_actions(strings(actions));
        if needs_consent {
            let (text, hint) = self.reconcile_consent_banner(confirmed, ui);
            self.set_reconcile_banner("warning", &text, &hint, ui);
            ui.set_status(text.into());
            ui.set_status_details("".into());
            ui.set_status_details_open(false);
            self.focus_form_target("Reconnect", ui);
            return true;
        }
        let (text, hint) = self.reconcile_error_banner(confirmed, ui);
        self.set_reconcile_banner("error", &text, &hint, ui);
        ui.set_status(text.into());
        ui.set_status_details(details.into());
        ui.set_status_details_open(false);
        self.focus_form_target("Refresh", ui);
        true
    }
    pub(crate) fn fail_pending_create_reconcile_for_token(
        &mut self,
        account: &str,
        token: u64,
        details: &str,
        ui: &Desktop,
    ) -> bool {
        let matches = self.server.editor.as_ref().is_some_and(|ed| {
            ed.is_pending_create(account)
                && ed.pending_create_reconcile.is_some()
                && ed.reconcile_token == Some(token)
        });
        if !matches {
            return false;
        }
        self.fail_pending_create_reconcile(account, details, ui)
    }
    pub(crate) fn timeout_pending_create_reconcile(
        &mut self,
        account: &str,
        token: u64,
        ui: &Desktop,
    ) -> bool {
        let matches = self.server.editor.as_ref().is_some_and(|ed| {
            ed.is_pending_create(account)
                && ed.pending_create_reconcile.is_some()
                && ed.reconcile_token == Some(token)
        });
        if !matches {
            return false;
        }
        if !ui.get_cat_manage_open() {
            ui.set_busy(false);
        }
        self.fail_pending_create_reconcile(account, "", ui)
    }
    fn begin_pending_create_reconcile(
        &mut self,
        account: &str,
        details: &str,
        needs_consent: bool,
        confirmed: bool,
        created_id: Option<String>,
        ui: &Desktop,
    ) -> Option<Value> {
        let submitted_name = self
            .server
            .editor
            .as_ref()
            .map(|ed| {
                let from_draft = ed.submitted_name();
                if !from_draft.is_empty() {
                    from_draft
                } else {
                    self.fields
                        .first()
                        .map(|f| f.value.trim().to_owned())
                        .unwrap_or_default()
                }
            })
            .unwrap_or_default();
        let token = (!needs_consent).then(|| self.next_server_token());
        let mut editor_gen = 0;
        let created_id = created_id.filter(|s| !s.is_empty());
        if let Some(ed) = self.server.editor.as_mut() {
            editor_gen = ed.editor_gen;
            ed.pending_create_reconcile = Some(submitted_name);
            ed.pending_create_confirmed = confirmed;
            ed.pending_create_id = created_id;
            ed.pending_create_needs_consent = needs_consent;
            ed.pending_create_missing_checks = 0;
            ed.reconcile_floor = token;
            ed.reconcile_token = token;
            ui.set_form_actions(strings(ed.editor_actions()));
        }
        ui.set_rule_conflict_active(true);
        ui.set_rule_picker_open_index(-1);
        if needs_consent {
            let (text, hint) = self.reconcile_consent_banner(confirmed, ui);
            self.set_reconcile_banner("warning", &text, &hint, ui);
            ui.set_status(text.into());
            ui.set_status_details("".into());
            ui.set_status_details_open(false);
            self.focus_form_target("Reconnect", ui);
            return None;
        }
        let text = self.set_reconcile_progress_banner(confirmed, ui);
        ui.set_status(text.into());
        ui.set_status_details(details.into());
        ui.set_status_details_open(false);
        self.focus_form_target("Refresh", ui);
        let mut req = job(account, json!({"kind": "list"}));
        req["backgroundRefresh"] = json!(true);
        if let Some(tok) = token {
            req["reconcileToken"] = json!(tok);
            req["reconcileGen"] = json!(editor_gen);
        }
        Some(req)
    }
    fn enter_confirmed_create_pending_appearance(
        &mut self,
        created_id: Option<String>,
        ui: &Desktop,
    ) {
        let submitted_name = self
            .server
            .editor
            .as_ref()
            .map(|ed| {
                let from_draft = ed.submitted_name();
                if !from_draft.is_empty() {
                    from_draft
                } else {
                    self.fields
                        .first()
                        .map(|f| f.value.trim().to_owned())
                        .unwrap_or_default()
                }
            })
            .unwrap_or_default();
        let floor = self.next_server_token();
        let created_id = created_id.filter(|s| !s.is_empty());
        if let Some(ed) = self.server.editor.as_mut() {
            ed.pending_create_reconcile = Some(submitted_name);
            ed.pending_create_confirmed = true;
            ed.pending_create_id = created_id;
            ed.pending_create_needs_consent = false;
            ed.pending_create_missing_checks = 0;
            ed.reconcile_floor = Some(floor);
            ed.reconcile_token = None;
            ui.set_form_actions(strings(ed.editor_actions()));
        }
        ui.set_rule_conflict_active(true);
        ui.set_rule_picker_open_index(-1);
        let text = tr(
            ui,
            "Rule created, but it hasn't appeared on the server yet. Refresh to check again.",
        );
        let hint = tr(
            ui,
            "Editing is paused while Bareed waits for the new rule to appear on the server.",
        );
        self.set_reconcile_banner("warning", &text, &hint, ui);
        ui.set_status(text.into());
        ui.set_status_details("".into());
        ui.set_status_details_open(false);
        self.focus_form_target("Refresh", ui);
    }
    fn reconcile_pending_create(
        &mut self,
        account: &str,
        op: Option<&ServerRuleOp>,
        ui: &Desktop,
    ) -> bool {
        let Some((pending_name, confirmed, created_id, known_ids, accepts_missing)) =
            self.server.editor.as_ref().and_then(|ed| {
                ed.is_pending_create(account)
                    .then(|| {
                        ed.pending_create_reconcile.as_ref().map(|n| {
                            (
                                n.clone(),
                                ed.pending_create_confirmed,
                                ed.pending_create_id.clone(),
                                ed.known_ids_clone(),
                                ed.accepts_reconcile_missing(account, op),
                            )
                        })
                    })
                    .flatten()
            })
        else {
            return false;
        };
        let target_name = pending_name.trim();
        let matched_id = self
            .server
            .cache
            .get(account)
            .and_then(|(_, d)| d["rules"].as_array())
            .and_then(|rs| {
                Self::find_pending_create_id(
                    rs,
                    target_name,
                    created_id.as_deref(),
                    &known_ids,
                )
            });
        // Any list for the same account that contains the created rule may safely resolve "found".
        if let Some(new_id) = matched_id {
            self.close_form(ui);
            self.row_id = format!("{}/{new_id}", header(account));
            ui.set_status("".into());
            ui.set_status_details("".into());
            ui.set_status_details_open(false);
            if self.section == "Rules" {
                let _ = self.refresh(ui);
            }
            return true;
        }
        // Only a list at or above the reconcile token floor and matching editor generation may
        // conclude the reconcile check.
        if !accepts_missing {
            return false;
        }
        // A confirmed server write must NEVER re-enable Save even if the server list temporarily
        // omits the newly created rule (visibility lag). Keep Refresh available until it appears.
        if confirmed {
            if let Some(ed) = self.server.editor.as_mut() {
                ed.reconcile_token = None;
                ui.set_form_actions(strings(ed.editor_actions()));
            }
            let text = tr(
                ui,
                "Rule created, but it hasn't appeared on the server yet. Refresh to check again.",
            );
            let hint = tr(
                ui,
                "Editing is paused while Bareed waits for the new rule to appear on the server.",
            );
            self.set_reconcile_banner("warning", &text, &hint, ui);
            ui.set_rule_conflict_active(true);
            ui.set_status(text.into());
            ui.set_status_details("".into());
            ui.set_status_details_open(false);
            self.focus_form_target("Refresh", ui);
            return true;
        }
        // Require two consecutive missing reconcile lists before re-enabling Save so eventual
        // consistency / Graph list lag on the first check cannot cause a duplicate create.
        let missing_checks = self
            .server
            .editor
            .as_mut()
            .map(|ed| {
                ed.pending_create_missing_checks =
                    ed.pending_create_missing_checks.saturating_add(1);
                ed.pending_create_missing_checks
            })
            .unwrap_or(0);
        if missing_checks < 2 {
            let next_floor = self.next_server_token();
            if let Some(ed) = self.server.editor.as_mut() {
                ed.reconcile_floor = Some(next_floor);
                ed.reconcile_token = None;
                ui.set_form_actions(strings(ed.editor_actions()));
            }
            let text = tr(
                ui,
                "Rule wasn't found yet. Refresh once more to confirm before saving again.",
            );
            let hint = tr(
                ui,
                "Editing is paused until a second Refresh confirms the rule wasn't created.",
            );
            self.set_reconcile_banner("warning", &text, &hint, ui);
            ui.set_rule_conflict_active(true);
            ui.set_status(text.into());
            ui.set_status_details("".into());
            ui.set_status_details_open(false);
            self.focus_form_target("Refresh", ui);
            return true;
        }
        if let Some(ed) = self.server.editor.as_mut() {
            ed.pending_create_reconcile = None;
            ed.pending_create_confirmed = false;
            ed.pending_create_id = None;
            ed.pending_create_needs_consent = false;
            ed.pending_create_missing_checks = 0;
            ed.reconcile_floor = None;
            ed.reconcile_token = None;
            ui.set_form_actions(strings(ed.editor_actions()));
        }
        self.set_reconcile_banner("", "", "", ui);
        ui.set_rule_conflict_active(false);
        ui.set_status(tr(ui, "The rule wasn't created. You can save again.").into());
        ui.set_status_details("".into());
        ui.set_status_details_open(false);
        self.focus_form_target("first-field", ui);
        true
    }
    /// A Gmail edit saved the updated filter but couldn't delete the old one,
    /// so both exist. The editor closes (Save again would add a third filter),
    /// both filters show at once, and the status says what to do.
    fn finish_old_filter_kept(
        &mut self,
        account: &str,
        same_context: bool,
        data: Value,
        ui: &Desktop,
    ) -> Option<Value> {
        let delete_err = val(&data, "/deleteError");
        let reload_err = val(&data, "/reloadError");
        let created = val(&data, "/createdId");
        if data["reloadFailed"] == true || !data["rules"].is_array() {
            self.server.cache.remove(account);
        } else {
            let listed = data["rules"]
                .as_array()
                .is_some_and(|rs| rs.iter().any(|r| !created.is_empty() && rid(r) == created));
            if listed && same_context {
                self.row_id = format!("{}/{created}", header(account));
            }
            self.cache_rules(account, data);
            self.repair_deleted_rule_selection(account);
        }
        if self
            .server
            .editor
            .as_ref()
            .is_some_and(|e| e.is_update_for(account))
        {
            self.close_form(ui);
        }
        if self.section == "Rules" && ui.get_form().is_empty() {
            if let Err(e) = self.refresh(ui) {
                ui.set_status(e.to_string().into());
            }
        }
        if same_context || ui.get_form().is_empty() {
            let details = if reload_err.is_empty() {
                delete_err
            } else {
                format!("{delete_err}\n{reload_err}")
            };
            ui.set_status(tr(ui, OLD_FILTER_KEPT).into());
            ui.set_status_details(details.into());
            ui.set_status_details_open(false);
        }
        None
    }
    fn show_reconnect_dialog(&mut self, account: &str, ui: &Desktop) {
        if self
            .server
            .editor
            .as_ref()
            .is_some_and(|e| e.is_confirmation_for(account))
        {
            self.close_form(ui);
        }
        if !ui.get_form().is_empty() {
            return;
        }
        let Some(a) = self
            .accounts
            .iter()
            .find(|a| a.id == account && (a.provider == "outlook" || gmail_oauth(a)))
        else {
            return;
        };
        let target_id = a.id.clone();
        self.setup_email = a.email.clone();
        self.dialog(ui, "Server rules", vec![], None, &["Cancel", "Reconnect"]);
        if ui.get_form() != "Server rules" {
            return;
        }
        self.reconnect_account = Some(target_id);
        ui.set_form_title(
            format!(
                "{} \u{2013} {}",
                tr(ui, "Server rules"),
                crate::bidi::safe_address(&self.setup_email)
            )
            .into(),
        );
    }
    pub(crate) fn finish_server_rule(
        &mut self,
        account: &str,
        op: Option<&ServerRuleOp>,
        same_context: bool,
        result: std::result::Result<Value, String>,
        ui: &Desktop,
    ) -> Option<Value> {
        let is_bg = op.is_some_and(|o| o.background);
        if !is_bg {
            if same_context {
                ui.set_form_lock_dismiss(false);
            } else {
                self.discard_rule_seed(account);
            }
        }
        let tracked = if op.is_none() {
            self.server.in_flight_op.remove(account)
        } else {
            if let Some(o) = op {
                if !o.background
                    && self
                        .server
                        .in_flight_op
                        .get(account)
                        .is_some_and(|t| t.kind == o.kind && t.token == o.token)
                {
                    self.server.in_flight_op.remove(account);
                }
            }
            None
        };
        let op_ref = op.or(tracked.as_ref());
        let is_bg = op_ref.is_some_and(|o| o.background);
        let list_reply = op_ref.is_some_and(|o| o.kind == "list");
        // A list sent before a newer load, Refresh or reconnect began is out
        // of date: it neither shows its rules or error nor ends the loading.
        if list_reply && op_ref.is_some_and(|o| self.stale_list(account, o.list_gen)) {
            return None;
        }
        // A change's reply brings the rules as they are after it. A list
        // sent while the change ran may have read the server before it
        // landed: it no longer counts, so it can't undo what this shows.
        if !list_reply && result.as_ref().is_ok_and(|d| d["rules"].is_array()) {
            self.supersede_rule_lists(account);
        }
        if list_reply
            || result
                .as_ref()
                .is_ok_and(|d| d["rules"].is_array() || d["unsupported"] == true)
        {
            self.server.loading_accounts.remove(account);
            // This answer stands in for a load still waiting to be sent.
            self.server
                .pending_auto_loads
                .retain(|r| r["account"] != account);
        }
        match &result {
            Ok(d) if (d["rules"].is_array() && d["reloadFailed"] != true) || d["unsupported"] == true => {
                self.server.last_errors.remove(account);
            }
            Ok(d) if list_reply && d["notApplied"] == true => {
                let raw = d["detail"]
                    .as_str()
                    .or_else(|| d["error"].as_str())
                    .unwrap_or_default();
                let consent = d["needsConsent"] == true;
                let shown = if consent {
                    tr(ui, CONSENT)
                } else {
                    editor::friendly_server_error(raw, ui).0
                };
                self.server
                    .last_errors
                    .insert(account.to_owned(), (shown, consent));
            }
            Err(e) if list_reply => {
                let shown = editor::friendly_server_error(e, ui).0;
                self.server
                    .last_errors
                    .insert(account.to_owned(), (shown, false));
            }
            _ => {}
        }
        let is_single_active = op_ref.is_some_and(|o| o.single_active)
            || self
                .server
                .cache
                .get(account)
                .is_some_and(|(_, d)| d["capabilities"]["singleActive"] == true);
        let per_rule_op = !is_single_active
            && op_ref.is_some_and(|o| matches!(o.kind.as_str(), "toggle" | "delete"));
        // A Gmail filter's ID means nothing to a reader: it goes unnamed.
        let gmail_filters = self
            .accounts
            .iter()
            .any(|a| a.id == account && gmail_oauth(a));
        let rule_name = op_ref
            .map(|o| {
                if !o.label.is_empty() || gmail_filters {
                    o.label.as_str()
                } else {
                    o.id.as_str()
                }
            })
            .unwrap_or("");
        let data = match result {
            Err(e) => {
                if is_bg {
                    if self.accepts_pending_create_reconcile_failure(account, op_ref) {
                        self.fail_pending_create_reconcile(account, &e, ui);
                    } else if list_reply && self.section == "Rules" && ui.get_form().is_empty() {
                        let _ = self.refresh(ui);
                        self.rerender_rule_header(account, ui);
                    } else if list_reply {
                        self.refresh_sweep_after_server_list(account, ui);
                    }
                    return None;
                }
                if list_reply {
                    self.rerender_rule_header(account, ui);
                }
                if self
                    .server
                    .seed
                    .as_ref()
                    .is_some_and(|(id, _)| id == account)
                {
                    self.server.seed = None
                }
                if self
                    .server
                    .pending_activate
                    .as_ref()
                    .is_some_and(|(id, _, tok)| {
                        id == account
                            && op_ref
                                .is_some_and(|o| o.kind == "toggle" && o.token == Some(*tok))
                    })
                {
                    self.server.pending_activate = None;
                }
                let is_state_op = op_ref.is_some_and(|o| {
                    o.kind == "deactivate-and-delete"
                        || (o.kind == "toggle" && o.enabled.is_some())
                });
                if is_single_active && is_state_op {
                    let activating = op_ref
                        .is_some_and(|o| o.kind == "toggle" && o.enabled == Some(true));
                    let name = op_ref.map(|o| o.id.clone()).unwrap_or_default();
                    let (short, detail) = if activating {
                        let s = tr(ui, "Filtering state unconfirmed");
                        let d = if name.is_empty() {
                            tr(
                                ui,
                                "Filtering state unconfirmed. The server state couldn't be confirmed. Reconnect or refresh Server rules to check.",
                            )
                        } else {
                            crate::i18n::tr_fmt(
                                "Filtering state unconfirmed. \"{}\" may now be active, but the server state couldn't be confirmed. Reconnect or refresh Server rules to check.",
                                &[&crate::bidi::isolate_auto(&name)],
                            )
                        };
                        (s, d)
                    } else {
                        let s = tr(ui, "Filtering may be off");
                        let d = if name.is_empty() {
                            tr(
                                ui,
                                "Filtering may be off. The server state couldn't be confirmed. Reconnect or refresh Server rules to recover.",
                            )
                        } else {
                            crate::i18n::tr_fmt(
                                "Filtering may be off. \"{}\" may have been turned off and the server state couldn't be confirmed. Reconnect or refresh Server rules to recover.",
                                &[&crate::bidi::isolate_auto(&name)],
                            )
                        };
                        (s, d)
                    };
                    self.server.cache.remove(account);
                    self.server.filtering_off_warning.insert(
                        account.into(),
                        FilteringWarning {
                            short: short.clone(),
                            detail,
                        },
                    );
                    if same_context && self.server.editor.is_some() {
                        self.close_form(ui);
                    }
                    let _ = self.refresh(ui);
                    if same_context || ui.get_form().is_empty() {
                        if let Err(err) = self.confirm_server_reenable(
                            account,
                            editor::ReenableState::Unconfirmed {
                                id: name,
                                activating,
                                details: e.clone(),
                            },
                            ui,
                        ) {
                            ui.set_status(err.to_string().into());
                        }
                    } else {
                        ui.set_status(short.into());
                        ui.set_status_details(e.into());
                        ui.set_status_details_open(false);
                    }
                    return None;
                }
                let lower = e.to_ascii_lowercase();
                let is_definite_client = lower.contains("read-only")
                    || e.contains("Manage filters in Proton")
                    || e == tr(ui, "Manage filters in Proton");
                let is_create_op = op_ref.is_some_and(|o| o.kind == "create");
                if is_create_op
                    && !is_definite_client
                    && same_context
                    && self
                        .server
                        .editor
                        .as_ref()
                        .is_some_and(|ed| ed.is_pending_create(account))
                {
                    return self.begin_pending_create_reconcile(account, &e, false, false, None, ui);
                }
                if per_rule_op && !is_definite_client {
                    if let Some(o) = op_ref {
                        if !o.id.is_empty() {
                            self.server
                                .unconfirmed_rules
                                .insert((account.to_owned(), o.id.clone()));
                        }
                    }
                    if same_context
                        && self
                            .server
                            .editor
                            .as_ref()
                            .is_some_and(Editor::is_confirmation)
                    {
                        self.close_form(ui);
                    }
                    let _ = self.refresh(ui);
                    if !rule_name.is_empty() && (same_context || ui.get_form().is_empty()) {
                        let msg = crate::i18n::tr_fmt(
                            "Couldn't update rule \"{}\". Check your connection and refresh Server rules.",
                            &[&crate::bidi::isolate_auto(rule_name)],
                        );
                        ui.set_status(msg.into());
                        ui.set_status_details(e.into());
                        ui.set_status_details_open(false);
                    }
                    let mut req = self.list_job(account, json!({"kind": "list"}));
                    req["backgroundRefresh"] = json!(true);
                    return Some(req);
                }
                if !same_context {
                    return None;
                }
                if self
                    .server
                    .editor
                    .as_ref()
                    .is_some_and(Editor::is_confirmation)
                {
                    self.close_form(ui);
                }
                if !self.show_rule_line_error(&e, true, ui) {
                    ui.set_rule_error("".into());
                    ui.set_rule_error_index(-1);
                    ui.set_rule_error_rule_index(-1);
                }
                let (friendly, details) = editor::friendly_server_error(&e, ui);
                let status = if per_rule_op && !rule_name.is_empty() {
                    format!("{}: {friendly}", crate::bidi::isolate_auto(rule_name))
                } else {
                    friendly
                };
                ui.set_status(status.into());
                ui.set_status_details(details.unwrap_or_default().into());
                ui.set_status_details_open(false);
                return None;
            }
            Ok(v) => v,
        };
        if same_context && !is_bg {
            ui.set_status_details("".into());
            ui.set_status_details_open(false);
        }
        if let Some(list) = data["preview"].as_array() {
            if !same_context {
                return None;
            }
            if !ui.get_form().is_empty() {
                if let Some(rev) = data["revision"].as_u64() {
                    if rev != self.server.revision {
                        return None;
                    }
                }
            }
            let items: Vec<slint::SharedString> = list
                .iter()
                .filter_map(Value::as_str)
                .map(|s| crate::bidi::strip_bidi_controls(s).into())
                .collect();
            let total = data["total"].as_u64().unwrap_or(items.len() as u64);
            let needs_body = data["needsBody"].as_u64().unwrap_or(0);
            let server_only = data["serverOnly"].as_u64().unwrap_or(0);
            let unsupported = data["unsupported"].as_u64().unwrap_or(0);
            let undecidable = needs_body
                .saturating_add(server_only)
                .saturating_add(unsupported)
                .min(total);
            let evaluated = total.saturating_sub(undecidable);
            let matched = items.len() as u64;
            let matched_str = matched.to_string();
            let eval_str = evaluated.to_string();
            let summary_line = if total == 0 {
                tr(ui, "No recent messages to check")
            } else if evaluated == 0 {
                if unsupported > 0 && server_only == 0 && needs_body == 0 {
                    tr(ui, "Unsupported rule for local preview")
                } else {
                    tr(ui, "Couldn't evaluate locally")
                }
            } else {
                crate::i18n::tr_n_fmt(
                    "Matched {0} of {1}",
                    "Matched {0} of {1}",
                    matched as i64,
                    &[&matched_str, &eval_str],
                )
            };
            let mut notes = Vec::new();
            if total > 0 {
                notes.push(crate::i18n::tr_n(
                    "Checked a local sample of {} recent message.",
                    "Checked a local sample of {} recent messages.",
                    total as i64,
                ));
            }
            if needs_body > 0 {
                notes.push(crate::i18n::tr_n(
                    "{} message needs message body.",
                    "{} messages need message body.",
                    needs_body as i64,
                ));
            }
            if unsupported > 0 {
                notes.push(crate::i18n::tr_n(
                    "Unsupported rule for local preview ({} message).",
                    "Unsupported rule for local preview ({} messages).",
                    unsupported as i64,
                ));
            }
            if server_only > 0 {
                notes.push(crate::i18n::tr_n(
                    "Can't tell here for {} message (required data unavailable locally).",
                    "Can't tell here for {} messages (required data unavailable locally).",
                    server_only as i64,
                ));
            }
            let empty_line = if total == 0 {
                tr(ui, "No recent messages in this local sample to check.")
            } else if evaluated == 0 && unsupported > 0 && server_only == 0 && needs_body == 0 {
                tr(ui, "This rule uses features that local preview cannot evaluate.")
            } else if evaluated == 0 {
                tr(ui, "Can't tell here for any of the sampled messages.")
            } else if undecidable > 0 {
                tr(ui, "None of the messages that could be checked here matched.")
            } else {
                tr(ui, "None of the checked recent messages matched.")
            };
            let note_line = notes.join("  \u{b7}  ");
            let header_line = if note_line.is_empty() {
                summary_line.clone()
            } else {
                format!("{summary_line}  \u{b7}  {note_line}")
            };
            if ui.get_form().is_empty() {
                let titles = if items.is_empty() {
                    empty_line
                } else {
                    items
                        .iter()
                        .map(|s| s.as_str())
                        .collect::<Vec<_>>()
                        .join("\n")
                };
                let full = format!("{header_line}\n{titles}");
                ui.set_status(header_line.into());
                ui.set_body(full.into());
            } else {
                ui.set_rule_preview_summary(summary_line.into());
                ui.set_rule_preview_note(note_line.into());
                ui.set_rule_preview_empty(empty_line.into());
                ui.set_rule_preview_items(model(items));
                ui.set_rule_preview_open(true);
                ui.set_status("".into());
            }
            return None;
        }
        if data["checked"] == true {
            if !same_context {
                return None;
            }
            ui.set_rule_error("".into());
            ui.set_rule_error_index(-1);
            ui.set_rule_error_rule_index(-1);
            ui.set_status(tr(ui, "Script is valid").into());
            return None;
        }
        let reply_kind = op_ref
            .map(|o| o.kind.as_str())
            .or_else(|| data["opKind"].as_str());
        let reply_token = op_ref
            .and_then(|o| o.token)
            .or_else(|| data["token"].as_u64());
        let pending_act = if self
            .server
            .pending_activate
            .as_ref()
            .is_some_and(|(id, _, tok)| {
                id == account && reply_kind == Some("toggle") && reply_token == Some(*tok)
            })
        {
            self.server.pending_activate.take().map(|(_, s, _)| s)
        } else {
            None
        };
        if data["notApplied"] == true {
            if self
                .server
                .seed
                .as_ref()
                .is_some_and(|(id, _)| id == account)
            {
                self.server.seed = None;
            }
            let raw = data["detail"]
                .as_str()
                .or_else(|| data["error"].as_str())
                .unwrap_or("");
            let needs_consent = data["needsConsent"] == true;
            if is_bg {
                if self.accepts_pending_create_reconcile_failure(account, op_ref) {
                    if needs_consent {
                        let mut confirmed = false;
                        if let Some(ed) = self.server.editor.as_mut() {
                            ed.pending_create_needs_consent = true;
                            ed.reconcile_token = None;
                            ed.pending_create_missing_checks = 0;
                            confirmed = ed.pending_create_confirmed;
                            ui.set_form_actions(strings(ed.editor_actions()));
                        }
                        let (text, hint) = self.reconcile_consent_banner(confirmed, ui);
                        self.set_reconcile_banner("warning", &text, &hint, ui);
                        ui.set_status(text.into());
                        ui.set_status_details("".into());
                        ui.set_status_details_open(false);
                        self.focus_form_target("Reconnect", ui);
                    } else {
                        self.fail_pending_create_reconcile(account, raw, ui);
                    }
                } else if list_reply && self.section == "Rules" && ui.get_form().is_empty() {
                    let _ = self.refresh(ui);
                    self.rerender_rule_header(account, ui);
                }
                return None;
            }
            if !same_context {
                return None;
            }
            if needs_consent {
                self.show_reconnect_dialog(account, ui);
                ui.set_rule_error("".into());
                ui.set_rule_error_index(-1);
                ui.set_rule_error_rule_index(-1);
                ui.set_status(tr(ui, CONSENT).into());
                ui.set_status_details("".into());
                ui.set_status_details_open(false);
                return None;
            }
            if self
                .server
                .editor
                .as_ref()
                .is_some_and(Editor::is_confirmation)
            {
                self.close_form(ui);
            }
            if !self.show_rule_line_error(raw, true, ui) {
                ui.set_rule_error("".into());
                ui.set_rule_error_index(-1);
                ui.set_rule_error_rule_index(-1);
            }
            let (friendly, details) = editor::friendly_server_error(raw, ui);
            let status = if per_rule_op && !rule_name.is_empty() {
                format!("{}: {friendly}", crate::bidi::isolate_auto(rule_name))
            } else {
                friendly
            };
            ui.set_status(status.into());
            ui.set_status_details(details.unwrap_or_default().into());
            ui.set_status_details_open(false);
            return None;
        }
        if data["createConfirmed"] == true {
            let details = data["detail"]
                .as_str()
                .or_else(|| data["error"].as_str())
                .unwrap_or("")
                .to_owned();
            let needs_consent = data["needsConsent"] == true;
            let created_id = data["createdId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned);
            if is_bg {
                return None;
            }
            if same_context
                && self
                    .server
                    .editor
                    .as_ref()
                    .is_some_and(|ed| ed.is_pending_create(account))
            {
                return self.begin_pending_create_reconcile(
                    account,
                    &details,
                    needs_consent,
                    true,
                    created_id,
                    ui,
                );
            }
            if needs_consent {
                if same_context {
                    self.show_reconnect_dialog(account, ui);
                    ui.set_status(
                        tr(
                            ui,
                            "Rule created. Reconnect this account to refresh server rules.",
                        )
                        .into(),
                    );
                    ui.set_status_details("".into());
                    ui.set_status_details_open(false);
                } else if self.section == "Rules" && ui.get_form().is_empty() {
                    ui.set_status(tr(ui, "Rule created.").into());
                }
                return None;
            }
            if same_context {
                if let Some(cid) = created_id {
                    self.row_id = format!("{}/{cid}", header(account));
                }
            } else if self.section == "Rules" && ui.get_form().is_empty() {
                ui.set_status(tr(ui, "Rule created.").into());
            }
            let mut req = self.list_job(account, json!({"kind": "list"}));
            req["backgroundRefresh"] = json!(true);
            return Some(req);
        }
        if data["outcomeUnknown"] == true {
            let details = data["detail"]
                .as_str()
                .or_else(|| data["error"].as_str())
                .unwrap_or("")
                .to_owned();
            if is_bg {
                if self.accepts_pending_create_reconcile_failure(account, op_ref) {
                    self.fail_pending_create_reconcile(account, &details, ui);
                }
                return None;
            }
            let single_active_unknown = data["singleActive"] == true
                || (data["singleActive"].is_null() && is_single_active);
            if !single_active_unknown {
                let needs_consent = data["needsConsent"] == true;
                if same_context
                    && self
                        .server
                        .editor
                        .as_ref()
                        .is_some_and(|ed| ed.is_pending_create(account))
                {
                    return self.begin_pending_create_reconcile(
                        account,
                        &details,
                        needs_consent,
                        false,
                        None,
                        ui,
                    );
                }
                let target_id = data["scriptId"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .or_else(|| op_ref.map(|o| o.id.as_str()).filter(|s| !s.is_empty()))
                    .unwrap_or("");
                if !target_id.is_empty() {
                    self.server
                        .unconfirmed_rules
                        .insert((account.to_owned(), target_id.to_owned()));
                }
                if same_context
                    && self
                        .server
                        .editor
                        .as_ref()
                        .is_some_and(Editor::is_confirmation)
                {
                    self.close_form(ui);
                }
                let _ = self.refresh(ui);
                if needs_consent {
                    if same_context {
                        self.show_reconnect_dialog(account, ui);
                        ui.set_status(tr(ui, CONSENT).into());
                        ui.set_status_details("".into());
                        ui.set_status_details_open(false);
                    }
                    return None;
                }
                if same_context || ui.get_form().is_empty() {
                    let msg = if !rule_name.is_empty() {
                        crate::i18n::tr_fmt(
                            "Couldn't update rule \"{}\". Check your connection and refresh Server rules.",
                            &[&crate::bidi::isolate_auto(rule_name)],
                        )
                    } else {
                        editor::friendly_server_error(&details, ui).0
                    };
                    ui.set_status(msg.into());
                    ui.set_status_details(details.into());
                    ui.set_status_details_open(false);
                }
                let mut req = self.list_job(account, json!({"kind": "list"}));
                req["backgroundRefresh"] = json!(true);
                return Some(req);
            }
            let activating = data["outcomeAction"] == "activate";
            let name = data["scriptId"]
                .as_str()
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .unwrap_or_else(|| val(&data, "/deactivatedId"));
            let (short, detail) = if activating {
                let s = tr(ui, "Filtering state unconfirmed");
                let d = if name.is_empty() {
                    tr(
                        ui,
                        "Filtering state unconfirmed. The server state couldn't be confirmed. Reconnect or refresh Server rules to check.",
                    )
                } else {
                    crate::i18n::tr_fmt(
                        "Filtering state unconfirmed. \"{}\" may now be active, but the server state couldn't be confirmed. Reconnect or refresh Server rules to check.",
                        &[&crate::bidi::isolate_auto(&name)],
                    )
                };
                (s, d)
            } else {
                let s = tr(ui, "Filtering may be off");
                let d = if name.is_empty() {
                    tr(
                        ui,
                        "Filtering may be off. The server state couldn't be confirmed. Reconnect or refresh Server rules to recover.",
                    )
                } else {
                    crate::i18n::tr_fmt(
                        "Filtering may be off. \"{}\" may have been turned off and the server state couldn't be confirmed. Reconnect or refresh Server rules to recover.",
                        &[&crate::bidi::isolate_auto(&name)],
                    )
                };
                (s, d)
            };
            self.server.cache.remove(account);
            self.server.filtering_off_warning.insert(
                account.into(),
                FilteringWarning {
                    short: short.clone(),
                    detail,
                },
            );
            if same_context && self.server.editor.is_some() {
                self.close_form(ui);
            }
            let _ = self.refresh(ui);
            if same_context || ui.get_form().is_empty() {
                if let Err(err) = self.confirm_server_reenable(
                    account,
                    editor::ReenableState::Unconfirmed {
                        id: name,
                        activating,
                        details,
                    },
                    ui,
                ) {
                    ui.set_status(err.to_string().into());
                }
            } else {
                ui.set_status(short.into());
                ui.set_status_details(details.into());
                ui.set_status_details_open(false);
            }
            return None;
        }
        // Reconcile the persistent warning and unconfirmed rows on every authoritative rules list.
        if data["reloadFailed"] != true {
            if let Some(rs) = data["rules"].as_array() {
                self.server
                    .unconfirmed_rules
                    .retain(|(acc, _)| acc != account);
                if rs.iter().any(enabled) || data["capabilities"]["singleActive"] != true {
                    self.server.filtering_off_warning.remove(account);
                } else if self.server.filtering_off_warning.contains_key(account) {
                    self.server.filtering_off_warning.insert(
                        account.into(),
                        FilteringWarning {
                            short: tr(ui, "Filtering is off"),
                            detail: tr(
                                ui,
                                "No server script is active. Filtering is off until you activate one.",
                            ),
                        },
                    );
                }
            }
        }
        if data["oldFilterKept"] == true {
            return self.finish_old_filter_kept(account, same_context, data, ui);
        }
        if data["deactivatedButDeleteFailed"] == true {
            let deact_id = val(&data, "/deactivatedId");
            let delete_err = val(&data, "/deleteError");
            let reload_err = val(&data, "/reloadError");
            let reload_failed = data["reloadFailed"] == true || !data["rules"].is_array();
            let state = if reload_failed {
                let details = if reload_err.is_empty() {
                    delete_err
                } else {
                    format!("{delete_err}\n{reload_err}")
                };
                self.server.cache.remove(account);
                let detail = crate::i18n::tr_fmt(
                    "Filtering may be off. \"{}\" was turned off, but deleting it failed and the server state couldn't be confirmed. Reconnect or refresh Server rules to check and recover.",
                    &[&crate::bidi::isolate_auto(&deact_id)],
                );
                self.server.filtering_off_warning.insert(
                    account.into(),
                    FilteringWarning {
                        short: tr(ui, "Filtering may be off"),
                        detail,
                    },
                );
                editor::ReenableState::ReloadFailed {
                    id: deact_id,
                    details,
                }
            } else {
                let rules = data["rules"].as_array().unwrap();
                let orig = rules.iter().find(|r| rid(r) == deact_id).cloned();
                let active_other = rules
                    .iter()
                    .find(|r| enabled(r) && rid(r) != deact_id)
                    .map(label);
                let orig_still_active = orig.as_ref().is_some_and(enabled);
                self.cache_rules(account, data);
                if orig_still_active {
                    self.server.filtering_off_warning.remove(account);
                    editor::ReenableState::StillActive {
                        id: deact_id,
                        details: delete_err,
                    }
                } else if let Some(other) = active_other {
                    self.server.filtering_off_warning.remove(account);
                    editor::ReenableState::ReplacedByOther {
                        id: deact_id,
                        other,
                        orig_present: orig.is_some(),
                        details: delete_err,
                    }
                } else if let Some(rule) = orig {
                    self.server.filtering_off_warning.insert(
                        account.into(),
                        FilteringWarning {
                            short: tr(ui, "Filtering is off"),
                            detail: tr(
                                ui,
                                "No server script is active. Filtering is off until you activate one.",
                            ),
                        },
                    );
                    editor::ReenableState::OffCanRestore {
                        rule,
                        details: delete_err,
                    }
                } else {
                    self.server.filtering_off_warning.insert(
                        account.into(),
                        FilteringWarning {
                            short: tr(ui, "Filtering is off"),
                            detail: tr(
                                ui,
                                "No server script is active. Filtering is off until you activate one.",
                            ),
                        },
                    );
                    editor::ReenableState::OffOriginalGone {
                        id: deact_id,
                        details: delete_err,
                    }
                }
            };
            if same_context && self.server.editor.is_some() {
                self.close_form(ui);
            }
            let _ = self.refresh(ui);
            if same_context || ui.get_form().is_empty() {
                if let Err(e) = self.confirm_server_reenable(account, state, ui) {
                    ui.set_status(e.to_string().into());
                }
            } else if let Some(warn) = self.server.filtering_off_warning.get(account) {
                ui.set_status(warn.short.as_str().into());
            }
            return None;
        }
        let created_id = data["createdId"]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned);
        let was_created = data["created"] == true || created_id.is_some();
        if is_bg || !same_context {
            if data["rules"].is_array() {
                self.cache_rules(account, data);
                if self.reconcile_pending_create(account, op_ref, ui) {
                    return None;
                }
                self.repair_deleted_rule_selection(account);
                self.refresh_sweep_after_server_list(account, ui);
                if self.section == "Rules" && ui.get_form().is_empty() {
                    let _ = self.refresh(ui);
                    if was_created && !same_context {
                        ui.set_status(tr(ui, "Rule created.").into());
                    }
                }
            } else if data["unsupported"] == true {
                self.cache_rules(account, data);
                self.refresh_sweep_after_server_list(account, ui);
                if self.section == "Rules" && ui.get_form().is_empty() {
                    let _ = self.refresh(ui);
                }
            } else if was_created
                && !same_context
                && self.section == "Rules"
                && ui.get_form().is_empty()
            {
                ui.set_status(tr(ui, "Rule created.").into());
            }
            return None;
        }
        let conflict = data["conflict"] == true;
        if conflict && self.show_rule_conflict(account, &data, ui) {
            self.cache_rules(account, data);
            return None;
        }
        if conflict {
            if let Some(target_id) = pending_act {
                let target = data["rules"]
                    .as_array()
                    .and_then(|rs| rs.iter().find(|r| rid(r) == target_id))
                    .cloned();
                let other_active = data["rules"].as_array().and_then(|rs| {
                    rs.iter()
                        .find(|r| enabled(r) && rid(r) != target_id)
                        .map(label)
                });
                self.cache_rules(account, data);
                let _ = self.refresh(ui);
                if let (Some(target), Some(other)) = (target, other_active) {
                    if !enabled(&target)
                        && self
                            .confirm_server_toggle(account, target, true, Some(other), ui)
                            .is_ok()
                    {
                        return None;
                    }
                }
                ui.set_status(tr(ui, "Changed elsewhere, reloaded").into());
                return None;
            }
        }
        let mut created_in_list = None;
        let mut created_missing_no_editor = false;
        if was_created && !conflict {
            let pending_editor = self
                .server
                .editor
                .as_ref()
                .filter(|ed| ed.is_pending_create(account))
                .map(|ed| (ed.submitted_name(), ed.known_ids_clone()));
            if let Some(rules) = data["rules"].as_array() {
                created_in_list = if let Some((submitted_name, known_ids)) = &pending_editor {
                    Self::find_pending_create_id(
                        rules,
                        submitted_name.trim(),
                        created_id.as_deref(),
                        known_ids,
                    )
                } else {
                    created_id.as_deref().and_then(|cid| {
                        rules
                            .iter()
                            .find(|r| rid(r) == cid)
                            .map(|r| rid(r).to_owned())
                    })
                };
                if created_in_list.is_none() {
                    if pending_editor.is_some() {
                        // Server confirmed create, but the immediate reload list was stale and omitted
                        // the new rule: keep Save locked in confirmed pending-appearance state.
                        self.cache_rules(account, data);
                        self.enter_confirmed_create_pending_appearance(created_id, ui);
                        return None;
                    }
                    if created_id.is_some() {
                        created_missing_no_editor = true;
                    }
                }
            }
        }
        if self.server.editor.is_some() {
            self.close_form(ui)
        }
        if data["listHeader"].is_array() {
            if let Some((id, seed)) = &mut self.server.seed {
                if id == account {
                    seed["headerContains"] = data["listHeader"].clone()
                }
            }
        }
        self.cache_rules(account, data);
        self.refresh_sweep_after_server_list(account, ui);
        if let Some(new_id) = created_in_list {
            self.row_id = format!("{}/{new_id}", header(account));
        }
        self.repair_deleted_rule_selection(account);
        ui.set_status(if conflict {
            tr(ui, "Changed elsewhere, reloaded").into()
        } else if created_missing_no_editor {
            tr(ui, "Rule created, but it hasn't appeared on the server yet.").into()
        } else {
            "".into()
        });
        if let Err(e) = self.refresh(ui) {
            ui.set_status(e.to_string().into())
        }
        if self
            .server
            .seed
            .as_ref()
            .is_some_and(|(id, _)| id == account)
        {
            let seed = self.server.seed.take().unwrap().1;
            let seed_folder = self.server.seed_folder.take();
            let unsupported = self
                .server
                .cache
                .get(account)
                .is_some_and(|(_, d)| d["unsupported"] == true || !d["rules"].is_array());
            if unsupported {
                if let Err(e) =
                    self.open_local_rule_from_seed(account, &seed, seed_folder.as_deref(), ui)
                {
                    ui.set_status(e.to_string().into())
                }
            } else if let Err(e) = self.edit_server(account, "New", Value::Null, seed, ui) {
                ui.set_status(e.to_string().into())
            }
        }
        None
    }
}
