use crate::{
    avatar::{self, AvatarLoader, ResolvedAvatar},
    calendar::{self, CalendarRange, CalendarView, Month},
    categories::{self, Category},
    store::{val, Account, Cursor, Entry, PAGE},
    Agenda, AgendaRow, Attachment, AutocompleteItem, CalAllDay, CalBar, CalBlock, CalCol, CalDay,
    CalSource, CategoryChip, CategoryOption, ColorPreset, Desktop, Field, MiniDay, Nav,
    RecipientChip, Result, Row, ThreadItem,
};
use chrono::{Datelike, Local, NaiveDate, TimeZone, Timelike};
use serde_json::{json, Value};
use slint::{ComponentHandle, Model, ModelRc, SharedString, VecModel};
use std::rc::Rc;
use std::sync::Arc;

pub fn color_presets() -> ModelRc<ColorPreset> {
    model(
        categories::PRESETS
            .iter()
            .map(|p| ColorPreset {
                code: p.code.into(),
                label: crate::i18n::tr(p.label).into(),
                swatch: slint::Color::from_rgb_u8(p.rgb.0, p.rgb.1, p.rgb.2),
            })
            .collect(),
    )
}
fn swatch_color(code: &str) -> (slint::Color, bool) {
    match categories::rgb(code) {
        Some((r, g, b)) => (slint::Color::from_rgb_u8(r, g, b), true),
        None => (slint::Color::default(), false),
    }
}
fn chip_for(name: &str, master: &[Category]) -> CategoryChip {
    let (swatch, has_color) = categories::find_by_name(master, name)
        .map(|c| swatch_color(&c.color))
        .unwrap_or_default();
    CategoryChip {
        name: name.into(),
        swatch,
        has_color,
    }
}
fn row_chips(names: &[String], master: &[Category]) -> ModelRc<CategoryChip> {
    const MAX_ROW_CHIPS: usize = 3;
    let mut chips: Vec<CategoryChip> = names
        .iter()
        .take(MAX_ROW_CHIPS)
        .map(|n| chip_for(n, master))
        .collect();
    if names.len() > MAX_ROW_CHIPS {
        chips.push(CategoryChip {
            name: format!("+{}", names.len() - MAX_ROW_CHIPS).into(),
            swatch: slint::Color::default(),
            has_color: false,
        });
    }
    model(chips)
}
fn detail_chips(names: &[String], master: &[Category]) -> ModelRc<CategoryChip> {
    model(names.iter().map(|n| chip_for(n, master)).collect())
}
fn category_options(assigned: &[String], master: &[Category]) -> Vec<CategoryOption> {
    let mut out: Vec<CategoryOption> = master
        .iter()
        .map(|c| {
            let (swatch, has_color) = swatch_color(&c.color);
            CategoryOption {
                id: c.id.clone().into(),
                name: c.name.clone().into(),
                color_code: c.color.clone().into(),
                swatch,
                has_color,
                checked: assigned.iter().any(|a| categories::same_name(a, &c.name)),
            }
        })
        .collect();
    // Show categories assigned to the item even if they aren't in the master list,
    // so the user can still uncheck them.
    for a in assigned {
        if !master.iter().any(|c| categories::same_name(&c.name, a)) {
            out.push(CategoryOption {
                id: String::new().into(),
                name: a.clone().into(),
                color_code: "none".into(),
                swatch: slint::Color::default(),
                has_color: false,
                checked: true,
            });
        }
    }
    out
}
pub fn model<T: Clone + 'static>(items: Vec<T>) -> ModelRc<T> {
    Rc::new(VecModel::from(items)).into()
}
pub fn strings(items: &[&str]) -> ModelRc<SharedString> {
    model(items.iter().map(|s| (*s).into()).collect())
}
// Slint closes open flyouts when the command model changes. A refresh
// that only changes message data should keep the existing delegates.
fn sync_tools(ui: &Desktop, tools: &[&str]) {
    let current = ui.get_tools();
    if current.row_count() != tools.len() || current.iter().zip(tools).any(|(old, new)| old.as_str() != *new) {
        ui.set_tools(strings(tools));
    }
}
fn field(label: &str, value: String) -> Field {
    Field {
        key: label.into(),
        label: crate::i18n::tr_str(label).into(),
        value: value.into(),
        ..Default::default()
    }
}
fn multiline_field(label: &str, value: String) -> Field {
    Field {
        multiline: true,
        ..field(label, value)
    }
}
/// A choice field whose system options are translated for display while keeping
/// their canonical English keys in `choice_keys` for submission.
fn choose_value(label: &str, options: &[&str], current: String) -> Field {
    let translated: Vec<SharedString> = options
        .iter()
        .map(|o| crate::i18n::tr_str(o).into())
        .collect();
    let shown = crate::i18n::tr_str(&current);
    Field {
        value_key: current.into(),
        choices: model(translated),
        choice_keys: strings(options),
        ..field(label, shown)
    }
}
/// A choice field backed by explicit `(key, display_label)` pairs, such as
/// folders where system folder names are localized for display while the
/// canonical folder ID stays in `choice_keys` / `value_key`.
fn choose_mapped_value(label: &str, pairs: &[(String, String)], current_key: &str) -> Field {
    let keys: Vec<SharedString> = pairs.iter().map(|(k, _)| k.as_str().into()).collect();
    let labels: Vec<SharedString> = pairs.iter().map(|(_, l)| l.as_str().into()).collect();
    let shown = pairs
        .iter()
        .find(|(k, _)| k == current_key)
        .map(|(_, l)| l.clone())
        .unwrap_or_default();
    Field {
        value_key: current_key.into(),
        choices: model(labels),
        choice_keys: model(keys),
        ..field(label, shown)
    }
}
fn choose_mapped(label: &str, pairs: &[(String, String)]) -> Field {
    let first = pairs.first().map(|(k, _)| k.as_str()).unwrap_or("");
    choose_mapped_value(label, pairs, first)
}
/// A choice field whose options are user-defined or technical identifiers
/// (calendar names, quick step names, protocol tokens) and must never be translated.
fn choose_raw_value(label: &str, options: &[&str], current: String) -> Field {
    Field {
        choices: strings(options),
        ..field(label, current)
    }
}
fn choose_raw(label: &str, options: &[&str]) -> Field {
    choose_raw_value(label, options, options[0].into())
}
/// Maps a field's selected value back to its canonical option key when the
/// field holds `choice_keys`. Prefers `value_key` when it matches the displayed
/// `value` so duplicate display labels (e.g. a custom folder sharing a system
/// folder's translated name) stay unambiguous, while still honoring direct
/// `field.value` edits in tests.
fn canonical_field_value(f: &Field) -> String {
    use slint::Model;
    let val = f.value.trim();
    if f.choice_keys.row_count() > 0 && f.choice_keys.row_count() == f.choices.row_count() {
        let vk = f.value_key.trim();
        if !vk.is_empty() {
            for idx in 0..f.choice_keys.row_count() {
                if f.choice_keys.row_data(idx).is_some_and(|k| k.as_str() == vk)
                    && f.choices.row_data(idx).is_some_and(|label| label.as_str() == val)
                {
                    return vk.to_owned();
                }
            }
        }
        for idx in 0..f.choices.row_count() {
            if f.choices.row_data(idx).is_some_and(|label| label.as_str() == val) {
                if let Some(canon) = f.choice_keys.row_data(idx) {
                    return canon.to_string();
                }
            }
        }
    }
    val.to_owned()
}
/// Returns the displayed label for canonical choice `key` inside `field`.
fn display_choice_for_key(f: &Field, key: &str) -> String {
    use slint::Model;
    if f.choice_keys.row_count() > 0 && f.choice_keys.row_count() == f.choices.row_count() {
        for idx in 0..f.choice_keys.row_count() {
            if f.choice_keys.row_data(idx).is_some_and(|k| k.as_str() == key) {
                if let Some(label) = f.choices.row_data(idx) {
                    return label.to_string();
                }
            }
        }
    }
    crate::i18n::tr_str(key)
}
const CUSTOM_TIME: &str = "Custom date and time (YYYY-MM-DD HH:MM)";

pub fn change_field(fields: &mut [Field], i: usize, value: SharedString, model: ModelRc<Field>) {
    use slint::Model;
    let Some(field) = fields.get_mut(i) else { return };
    if field.choice_keys.row_count() > 0 && field.choice_keys.row_count() == field.choices.row_count() {
        if let Some(idx) = (0..field.choice_keys.row_count())
            .find(|&idx| field.choice_keys.row_data(idx).is_some_and(|k| k == value))
        {
            field.value_key = value;
            if let Some(shown) = field.choices.row_data(idx) {
                field.value = shown;
            }
        } else if let Some(idx) = (0..field.choices.row_count())
            .find(|&idx| field.choices.row_data(idx).is_some_and(|l| l == value))
        {
            field.value = value;
            field.value_key = field.choice_keys.row_data(idx).unwrap_or_default();
        } else {
            field.value = value;
            field.value_key = SharedString::default();
        }
    } else {
        field.value = value;
    }
    if field.choices.row_count() > 0 {
        // Keep the source model current even after the widget has changed
        // its own selection, so another change to Custom is observable.
        model.set_row_data(i, field.clone());
    }
    if field.key == CUSTOM_TIME && i > 0 {
        let custom_label = display_choice_for_key(&fields[i - 1], "Custom");
        if fields[i - 1].value.as_str() != custom_label || fields[i - 1].value_key.as_str() != "Custom" {
            // Update only the combo box so typing keeps focus and the caret.
            fields[i - 1].value_key = "Custom".into();
            fields[i - 1].value = custom_label.into();
            model.set_row_data(i - 1, fields[i - 1].clone());
        }
    }
}

fn split_display_and_email(raw: &str) -> (String, String) {
    let trimmed = raw.trim();
    if let (Some(lt), Some(gt)) = (trimmed.rfind('<'), trimmed.rfind('>')) {
        if lt < gt {
            let name = trimmed[..lt].trim().trim_matches('"').trim().to_owned();
            let addr = trimmed[lt + 1..gt].trim().to_owned();
            return (name, addr);
        }
    }
    (String::new(), trimmed.to_owned())
}

fn parse_recipient_entries(raw: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    let mut seen = std::collections::HashSet::new();
    for part in raw.split([',', ';']) {
        let (name, addr) = split_display_and_email(part);
        let norm = avatar::normalize_email(&addr);
        if norm.contains('@')
            && !norm.starts_with('@')
            && !norm.ends_with('@')
            && seen.insert(norm)
        {
            out.push((name, addr));
        }
    }
    out
}

fn time_fields(at: &Value) -> Vec<Field> {
    let preset = if at.is_number() {
        "Custom"
    } else {
        crate::timed::PRESETS[0]
    };
    vec![
        choose_value("When (local time)", crate::timed::PRESETS, preset.into()),
        field(CUSTOM_TIME, crate::timed::display(at)),
    ]
}
fn chosen_time(choice: &str, custom: &str) -> Result<i64> {
    crate::timed::when(choice, custom, chrono::Utc::now(), &crate::zones::local())
}
const INVITE: &str = "Invite people (email addresses, separated by commas)";
const RESPOND: &str = "Respond to invitation";
const JUNK_BLOCKED: &str = "Blocked senders (one per line or comma-separated)";
const JUNK_SAFE: &str = "Safe senders (one per line or comma-separated)";
const EXPANDED_OCCURRENCE_MSG: &str =
    "This is an expanded occurrence of a recurring series. Manage the series in your calendar provider.";
/// A message Microsoft confirmed is a meeting request the user can answer.
/// Only these show the answer buttons; the confirmation is kept on the
/// message by the "check-invitation" job.
pub(crate) fn confirmed_invitation(v: &Value) -> bool {
    v["meeting"]["invitation"] == true
}
/// Text in a message that suggests it carries a meeting.
const MEETING_HINTS: &[&str] = &[
    "begin:vcalendar",
    "text/calendar",
    ".ics",
    "teams.microsoft.com/l/meetup-join",
    "join microsoft teams meeting",
    "invitation from google calendar",
    "meet.google.com/",
    "zoom.us/j/",
    "webex.com/meet",
];
/// A cheap first guess at whether a message may be a meeting request worth
/// asking Microsoft about: any message Graph typed as a meeting message, an
/// "Invitation:" or "Updated invitation:" subject, a message mentioning a
/// calendar file, or (in the Inbox) an untyped message whose text reads like
/// a meeting. Responses to the user's own meetings and cancellations never
/// qualify. A guess shows nothing by itself; Microsoft has the last word.
pub(crate) fn invitation_candidate(v: &Value, in_inbox: bool) -> bool {
    let kind = val(v, "/@odata.type");
    let subject = val(v, "/subject").trim().to_lowercase();
    if kind.ends_with("eventMessageResponse")
        || matches!(val(v, "/meetingMessageType").as_str(), "meetingCancelled" | "meetingAccepted" | "meetingTenativelyAccepted" | "meetingTentativelyAccepted" | "meetingDeclined")
        || ["canceled:", "cancelled:", "accepted:", "declined:", "tentative:"].iter().any(|p| subject.starts_with(p))
    {
        return false;
    }
    if kind.contains("eventMessage") || v["meetingMessageType"] == "meetingRequest" {
        return true;
    }
    if ["invitation:", "updated invitation:", "invitation updated:"].iter().any(|p| subject.starts_with(p)) {
        return true;
    }
    // Only the start of the text is read: the hints sit near the top.
    let text: String = val(v, "/body/content").chars().take(4000).collect::<String>().to_lowercase();
    let calendar_file = text.contains(".ics") || text.contains("text/calendar") || text.contains("begin:vcalendar");
    calendar_file || (in_inbox && kind.is_empty() && MEETING_HINTS.iter().any(|h| text.contains(h)))
}
/// What Refresh asks for: an organizer view of an Outlook mailbox re-reads
/// that collection (for the calendar, every calendar); elsewhere mail syncs.
fn refresh_request(section: &str, provider: &str) -> Value {
    match section {
        "Calendar" | "People" | "Tasks" if provider == "outlook" => {
            json!({"op":"refresh-organizer","kind":section_kind(section)})
        }
        _ => json!({"op":"sync"}),
    }
}
fn section_kind(section: &str) -> &'static str {
    match section {
        "Calendar" => "calendar",
        "People" => "people",
        "Tasks" => "tasks",
        _ => "",
    }
}
/// A calendar's colour for the view, or none to use the accent.
fn source_tint(calendars: &[calendar::Source], calendar: &str) -> (slint::Color, bool) {
    match calendars.iter().find(|c| c.id == calendar).and_then(|c| c.color) {
        Some((r, g, b)) => (slint::Color::from_rgb_u8(r, g, b), true),
        None => (slint::Color::default(), false),
    }
}
/// An event's colour: first assigned category colour if any, else its calendar colour, else accent.
fn event_tint(
    calendars: &[calendar::Source],
    master: &[Category],
    calendar: &str,
    event_categories: &[String],
) -> (slint::Color, bool) {
    for name in event_categories {
        if let Some(rgb) = categories::find_by_name(master, name).and_then(|c| categories::rgb(&c.color)) {
            return (slint::Color::from_rgb_u8(rgb.0, rgb.1, rgb.2), true);
        }
    }
    source_tint(calendars, calendar)
}
fn choose(label: &str, options: &[&str]) -> Field {
    choose_value(label, options, options[0].into())
}
/// Captures an optimistic category toggle so the UI can revert it if the
/// background worker queue rejects the job or the provider call fails.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CategoryToggle {
    pub item_id: String,
    pub previous: Vec<String>,
    pub name: String,
    pub added: bool,
}

/// Applies one category toggle (`add` or remove) to a category list.
pub(crate) fn apply_category_toggle(current: &[String], name: &str, add: bool) -> Vec<String> {
    let mut assigned = categories::dedupe_names(current.iter().cloned());
    if add {
        if !assigned.iter().any(|c| categories::same_name(c, name)) {
            assigned.push(name.to_owned());
        }
    } else {
        assigned.retain(|c| !categories::same_name(c, name));
    }
    assigned
}

#[derive(Default)]
struct PendingCategories {
    clicks: Vec<(String, bool, CategoryToggle)>,
    confirmed: std::collections::HashMap<(String, bool, String), Vec<String>>,
}

impl PendingCategories {
    fn track(&mut self, account: String, calendar: bool, toggle: CategoryToggle) {
        self.confirmed.entry((account.clone(), calendar, toggle.item_id.clone()))
            .or_insert_with(|| toggle.previous.clone());
        self.clicks.push((account, calendar, toggle));
    }

    fn finish(&mut self, account: &str, calendar: bool, toggle: &CategoryToggle, result: Option<&Value>) -> Option<Vec<String>> {
        let index = self.clicks.iter().position(|(a, cal, t)| a == account && *cal == calendar && t == toggle)?;
        self.clicks.remove(index);
        let key = (account.to_owned(), calendar, toggle.item_id.clone());
        let mut base = self.confirmed.remove(&key)?;
        if let Some(v) = result {
            base = if v["categories"].is_array() {
                categories::names_of(v)
            } else {
                apply_category_toggle(&base, &toggle.name, toggle.added)
            };
        }
        if self.clicks.iter().any(|(a, cal, t)| a == account && *cal == calendar && t.item_id == toggle.item_id) {
            self.confirmed.insert(key, base.clone());
        }
        Some(overlay_toggles(base, &self.clicks, account, calendar, &toggle.item_id))
    }
}

fn overlay_toggles(mut cats: Vec<String>, pending: &[(String, bool, CategoryToggle)], account: &str, calendar: bool, item: &str) -> Vec<String> {
    for (a, cal, t) in pending {
        if a == account && *cal == calendar && t.item_id == item {
            cats = apply_category_toggle(&cats, &t.name, t.added);
        }
    }
    cats
}

/// Computes the reverted category list when an optimistic toggle fails.
/// On immediate queue rejection (`exact_previous == true`), restores the exact
/// snapshot from before the click. On asynchronous provider failure, undoes
/// only this failed toggle so any earlier succeeded toggle stays intact.
pub(crate) fn revert_category_toggle_list(
    current: &[String],
    toggle: &CategoryToggle,
    exact_previous: bool,
) -> Vec<String> {
    if exact_previous {
        return toggle.previous.clone();
    }
    if toggle.added {
        apply_category_toggle(current, &toggle.name, false)
    } else {
        let original = toggle
            .previous
            .iter()
            .find(|c| categories::same_name(c, &toggle.name))
            .map(String::as_str)
            .unwrap_or(&toggle.name);
        apply_category_toggle(current, original, true)
    }
}

fn missing_category(master: &[Category], id: &str) -> bool {
    !id.is_empty() && !master.iter().any(|c| c.id == id)
}

#[derive(Clone, Debug)]
struct PrefilledRecipient {
    source_account: String,
    source_id: String,
    policy: avatar::AvatarPolicy,
    own_from: bool,
}

#[derive(Clone, Debug)]
struct ComposeSource {
    account: String,
    id: String,
    addresses: Vec<String>,
    policy: avatar::AvatarPolicy,
    own_from: bool,
}

#[derive(Clone, Debug)]
struct RestoredProvenance {
    prefilled: Vec<((usize, String), PrefilledRecipient)>,
    junk: Vec<String>,
    ineligible: Vec<String>,
    source: Option<ComposeSource>,
}

enum ComposePrefilledInit {
    None,
    FromSource(String, String, avatar::AvatarPolicy, String, bool),
    Restored(RestoredProvenance),
}

fn avatar_policy_to_json(p: &avatar::AvatarPolicy) -> Value {
    json!({
        "folder": p.folder,
        "folderRole": p.folder_role,
        "suspicious": p.suspicious,
        "picturesAllowed": p.pictures_allowed,
        "authorship": p.authorship.as_str(),
    })
}

fn avatar_policy_from_json(v: &Value) -> avatar::AvatarPolicy {
    avatar::AvatarPolicy {
        folder: val(v, "/folder"),
        folder_role: val(v, "/folderRole"),
        suspicious: v["suspicious"] == true,
        pictures_allowed: v["picturesAllowed"] == true,
        authorship: avatar::AuthorshipVerdict::parse(&val(v, "/authorship")),
    }
}

#[derive(Clone, Debug)]
enum SyncNote {
    Synced(String),
    Failed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DisplayedDetailBimi {
    account: String,
    message_id: String,
    sender_address: String,
    folder: String,
    png_digest: [u8; 32],
    verified: bool,
    verified_org: String,
    expires_at: i64,
}
impl DisplayedDetailBimi {
    fn same_visual(
        &self,
        account: &str,
        message_id: &str,
        png_digest: [u8; 32],
        verified: bool,
        verified_org: &str,
    ) -> bool {
        self.account == account
            && self.message_id == message_id
            && self.png_digest == png_digest
            && self.verified == verified
            && self.verified_org == verified_org
    }
}

pub struct Workspace {
    pub reader: crate::reader::Reader,
    pub view_version: u64,
    pub form_version: u64,
    pub sign_in: Option<crate::jobs::SignIn>,
    pub accounts: Vec<Account>,
    pub account: usize,
    pub section: String,
    folder: String,
    page: usize,
    entries: Vec<Entry>,
    row_style: (String, Vec<Category>),
    row_model: Option<std::rc::Rc<slint::VecModel<Row>>>,
    bimi: Option<std::sync::Arc<crate::bimi::Worker>>,
    bimi_invalidation_gen: u64,
    /// Tracks `expires_at` ONLY for currently visible list rows and the
    /// currently displayed reading-pane badge so expired badges are cleared
    /// and revalidated promptly without accumulating offscreen history.
    bimi_shown: std::cell::RefCell<std::collections::HashMap<(String, String), i64>>,
    /// Tracks the rendered PNG digest per list-row surface `(account, message_id, child)`
    /// independently of the reading pane (`bimi_detail_shown`), so one surface's
    /// update can never mask stale artwork on another surface or duplicate row.
    bimi_row_digests: std::cell::RefCell<std::collections::HashMap<(String, String, bool), [u8; 32]>>,
    /// Tracks the currently displayed reading-pane logo state (account, message,
    /// sender address, folder, PNG digest, verified flag/org, and its own expiry)
    /// independently of `selected_id`, so conversation toggles never orphan the
    /// displayed badge from sender-block invalidations, deliveries, or expiry.
    bimi_detail_shown: std::cell::RefCell<Option<DisplayedDetailBimi>>,
    #[cfg(test)]
    bimi_detail_writes: std::cell::Cell<usize>,
    #[cfg(test)]
    bimi_detail_fast_path_hits: std::cell::Cell<usize>,
    #[cfg(test)]
    bimi_delivery_hook: std::cell::RefCell<Option<Box<dyn FnOnce()>>>,
    detail_account: String,
    pub picture_version: Option<[u8; 32]>,
    /// Monotonic selection lifetime incremented on every navigation away from
    /// the current message (including plain-text and coalesced navigations).
    selection_id: u64,
    /// Only text delegates, never decoded pictures. Reuse on permission revocation.
    pub(crate) structured_text: Option<ModelRc<crate::BodyBlock>>,
    pub selected: Value,
    selected_id: String,
    text_part: usize,
    consent: Option<(String, String)>,
    pub fields: Vec<Field>,
    editing: String,
    draft_base: Value,
    pub editor: crate::compose::Editor,
    pub preview_version: u64,
    /// Stand-in used when no mailbox is connected. Calendar, people and tasks
    /// still work on this computer; mail views ask the user to add an account.
    local: Account,
    anchor: NaiveDate,
    day: NaiveDate,
    month: Option<Month>,
    pub cal_view: CalendarView,
    pub hijri_dates: bool,
    mini_anchor: NaiveDate,
    mini_picker_open: bool,
    mini_picker_year: i32,
    agenda_days: u32,
    cal_range: Option<CalendarRange>,
    cal_range_view: Option<CalendarView>,
    cal_scroll_needed: bool,
    pending_cal_selection: Option<String>,
    new_event_slot: Option<(NaiveDate, u32)>,
    /// Account the Accounts page has selected, which may differ from `current`.
    pub picked_account: String,
    setup_email: String,
    /// Settings behind the open setup form, and which config key each field edits.
    setup: Value,
    setup_keys: Vec<&'static str>,
    /// Files listed in the compose form, in order.
    compose_files: Vec<ComposeFile>,
    /// The bytes `compose_files` adds up to, kept as files come and go.
    compose_bytes: u64,
    /// Message saves and sends dispatched and not yet finished, including
    /// ones whose form was cancelled.
    pub writes_pending: usize,
    /// Mail syncs running per mailbox, and how each mailbox's last one ended.
    syncing: std::collections::HashMap<String, usize>,
    sync_note: std::collections::HashMap<String, SyncNote>,
    pub category_ops: Vec<String>,
    /// Drafts written by a save or send, with the revision stored. A copy of
    /// one shown from before that write is stale: Edit waits for a fresh one.
    written_drafts: std::collections::HashMap<String, u64>,
    /// File pickers and reads still running for the open compose form.
    pub attaching: usize,
    /// Messages already sent to Microsoft to confirm a meeting request.
    pub invitation_checks: std::collections::HashSet<String>,
    /// How many messages the change queue couldn't place, per account, as
    /// the status line last told (see [`unplaced_changed`]).
    pub unplaced_shown: std::collections::HashMap<String, u64>,
    /// Show as conversations: mail folders list one row per conversation.
    pub conversations: bool,
    /// Focused Inbox: split Inbox into Focused and Other tabs.
    pub focused_enabled: bool,
    /// Active Inbox tab when Focused Inbox is on ("focused" or "other").
    pub inbox_tab: String,
    /// The conversation whose messages the list shows under it.
    expanded: String,
    /// The list row picked: its message id and whether it is a message
    /// under an expanded conversation.
    row_id: String,
    row_child: bool,
    /// The conversation the reading pane shows, newest first, and which of
    /// its messages are open. `focus` is the one shown in full, which the
    /// reply actions answer; empty means the picked row's message.
    thread: Vec<Value>,
    thread_tag: String,
    thread_open: std::collections::HashSet<String>,
    /// A row pick can reset expansion before the same message arrives again.
    shown_thread_open: std::collections::HashSet<String>,
    focus: String,
    focus_open: bool,
    /// The account the open signature, aliases, or automatic replies form is for.
    settings_account: String,
    /// Editable list of alias email addresses while the Aliases dialog is open.
    alias_edit: Vec<String>,
    /// Accounts with an in-flight `aliases` save and the submitted list so cancelling and
    /// reopening Aliases cannot launch an overlapping save that overwrites pending edits.
    pub alias_saving: std::collections::HashMap<String, Vec<String>>,
    /// Highest `aliases_version` applied per account so late account snapshots cannot roll back
    /// a completed alias save.
    aliases_versions: std::collections::HashMap<String, u64>,
    /// Paged editor state while the Junk email settings dialog is open.
    junk_edit: Option<crate::junk::PagedSenders>,
    /// Accounts with an in-flight `junk-senders` save so overlapping saves are prevented.
    pub junk_saving: std::collections::HashSet<String>,
    /// Highest junk-senders version applied per account so out-of-order worker
    /// replies cannot overwrite newer state.
    junk_versions: std::collections::HashMap<String, u64>,
    /// The automatic replies version each account's shown setting came from
    /// (see `Store::store_auto_replies`): an older answer arriving late is dropped.
    auto_reply_versions: std::collections::HashMap<String, u64>,
    /// When the banner next changes on its own (a schedule starting or ending).
    auto_reply_due: std::cell::Cell<Option<chrono::DateTime<chrono::Utc>>>,
    /// Optimistic category toggle awaiting dispatch, for rollback on rejection/failure.
    last_category_toggle: Option<CategoryToggle>,
    pending_toggles: PendingCategories,
    /// The list and detail reads the view waits on: actions on rows or on
    /// the item shown wait for them (see `Loading::wait`).
    loading: Loading,
    /// Where each page of the list starts (by page number): after the last
    /// row of the page before, so new mail never repeats or skips a row.
    cursors: Vec<Option<Cursor>>,
    /// The view (all but its page) the cursors were recorded in: they are
    /// kept, so moving back and forth finds the same pages, until it changes.
    cursor_view: String,
    /// The item the open "Delete selected item?" dialog deletes, fixed
    /// when it opened: its kind and id.
    delete_target: Option<(String, String)>,
    /// Per-direction text blocks for mixed-direction mail, preserved across
    /// `restore_text` when the picture worker finds no structured/image layout.
    bidi_blocks: Vec<crate::BodyBlock>,
    /// Set by `retranslate` so the next `show_detail` re-renders headers, body,
    /// and blocks in the new language without clearing `selected`/`detail_account`
    /// (which would briefly hide the toolbar between list and detail deliveries).
    retranslating_detail: bool,
    recent_moves: std::collections::HashMap<String, Vec<String>>,
    /// Background avatar loader (bounded concurrency, encrypted cache, deduplicated).
    pub avatars: Option<Arc<AvatarLoader>>,
    /// "Show contact photos" preference (default ON).
    pub show_contact_photos: bool,
    /// Bounded LRU UI-thread cache of resolved avatars (max 512 entries, 7-day TTL).
    avatar_cache: avatar::WorkspaceAvatarCache,
    /// Account + normalized email + raw email + policy currently shown in the reading-pane / People detail avatar.
    reading_avatar_account: String,
    reading_avatar_addr: String,
    reading_avatar_raw_addr: String,
    reading_avatar_name: String,
    reading_avatar_policy: avatar::AvatarPolicy,
    /// Whether the reading pane's picture policy verdict has arrived for the open message.
    reading_verdict_known: bool,
    /// Cached per-message picture verdicts `(suspicious, pictures_allowed, authorship)` observed via
    /// `install_with_banner`, bounded to 512 entries so list rows stay consistent with the banner.
    message_verdicts: std::collections::HashMap<String, (bool, bool, avatar::AuthorshipVerdict)>,
    /// Pending local contact photo change in the open Contact dialog:
    /// `None` = untouched, `Some("")` = cleared, `Some(b64)` = new PNG bytes.
    contact_photo_png: Option<String>,
    /// Monotonic generation for async contact-photo picker decodes; bumped on pick start,
    /// replacement, removal, and dialog open/close so late completions never leak into
    /// another contact's editor.
    contact_photo_gen: u64,
    /// True while an async contact-photo file pick or decode is in flight for the open Contact dialog.
    contact_photo_picking: bool,
    /// Active compose autocomplete field (`0=To, 1=Cc, 2=Bcc`, `-1=none`).
    autocomplete_field: i32,
    /// Trailing query token that produced the currently shown autocomplete suggestions.
    autocomplete_query: String,
    /// True while visible autocomplete rows belong to an older query awaiting debounced results.
    autocomplete_stale: bool,
    autocomplete_candidates: Vec<(String, String, bool)>,
    /// Per-(field, normalized address) policies inherited from the source message when
    /// Reply / Reply all / Forward prefills recipient fields; unchanged addresses retain
    /// their inherited policy even when other recipients in the same field are edited,
    /// and late verdicts on the source message reconcile these entries in place.
    compose_prefilled_policies: std::collections::HashMap<(usize, String), PrefilledRecipient>,
    /// Source `(account, message_id, original normalized addresses, source policy)` for the
    /// open Reply / Reply all / Forward (or reopened draft) dialog. While the source verdict
    /// is pending/unknown, `policy` acts as a conservative floor for those addresses in ANY
    /// compose field; a late Warn/Junk verdict permanently adds all of them to `compose_junk_addresses`.
    compose_source: Option<ComposeSource>,
    /// Addresses prefilled from a Junk or suspicious message; remain denied for remote avatar
    /// lookups even after editing the compose field.
    compose_junk_addresses: std::collections::HashSet<String>,
    /// Addresses picked from an avatar-ineligible autocomplete suggestion (e.g. unsigned
    /// recent correspondent); remain denied across chip refresh, edits, and saved drafts.
    compose_ineligible_addresses: std::collections::HashSet<String>,
    /// Last reported scroll viewport of the message/people list.
    viewport_top: f32,
    viewport_height: f32,
}

/// Shared list-row height calculation matching `Desktop::row-height` in `desktop.slint`
/// for both LTR (English) and RTL (Arabic) layouts, including child rows and category chips.
pub fn list_row_height(section: &str, child: bool, has_chips: bool, rtl: bool) -> f32 {
    if section == "Mail" {
        let base = if child {
            if rtl { 70.0 } else { 58.0 }
        } else if rtl {
            96.0
        } else {
            76.0
        };
        let chips = if has_chips {
            if rtl { 26.0 } else { 22.0 }
        } else {
            0.0
        };
        base + chips
    } else if rtl {
        68.0
    } else {
        60.0
    }
}
fn check_draft_action(section: &str, action: &str, pending: usize, stale: bool) -> Result<()> {
    // Only Drafts actions touch a draft; Edit elsewhere opens other items.
    if section == "Drafts"
        && matches!(action, "Edit" | "Edit time" | "Send now" | "Cancel send" | "Cancel & edit")
        && (pending > 0 || stale)
    {
        return Err(crate::i18n::tr("Wait for the draft to finish saving.").into());
    }
    Ok(())
}

#[test]
fn draft_actions_wait_for_current_revision() {
    for action in ["Edit", "Edit time", "Send now", "Cancel send", "Cancel & edit"] {
        assert!(check_draft_action("Drafts", action, 1, false).is_err());
        assert!(check_draft_action("Drafts", action, 0, true).is_err());
        assert!(check_draft_action("Drafts", action, 0, false).is_ok());
    }
    for section in ["Calendar", "Tasks", "People", "Rules"] {
        assert!(check_draft_action(section, "Edit", 1, true).is_ok(), "{section} Edit is not a draft action");
    }
}

impl Workspace {
    pub fn new(reader: crate::reader::Reader, accounts: Vec<Account>) -> Result<Self> {
        let junk_versions = accounts.iter().map(|a| (a.id.clone(), a.junk_version)).collect();
        let aliases_versions = accounts.iter().map(|a| (a.id.clone(), a.aliases_version)).collect();
        let mut s = Self {
            reader,
            view_version: 0,
            form_version: 0,
            sign_in: None,
            accounts,
            account: 0,
            section: "Mail".into(),
            folder: String::new(),
            page: 0,
            entries: vec![],
            row_style: Default::default(),
            row_model: None,
            bimi: None,
            bimi_invalidation_gen: 0,
            bimi_shown: std::cell::RefCell::new(std::collections::HashMap::new()),
            bimi_row_digests: std::cell::RefCell::new(std::collections::HashMap::new()),
            bimi_detail_shown: std::cell::RefCell::new(None),
            #[cfg(test)]
            bimi_detail_writes: std::cell::Cell::new(0),
            #[cfg(test)]
            bimi_detail_fast_path_hits: std::cell::Cell::new(0),
            #[cfg(test)]
            bimi_delivery_hook: std::cell::RefCell::new(None),
            detail_account: String::new(),
            picture_version: None,
            selection_id: 1,
            structured_text: None,
            selected: Value::Null,
            selected_id: String::new(),
            text_part: 0,
            consent: None,
            fields: vec![],
            editing: String::new(),
            draft_base: Value::Null,
            editor: Default::default(),
            preview_version: 0,
            local: Account {
                id: calendar::LOCAL.into(),
                email: "No account connected".into(),
                provider: "local".into(),
                ..Default::default()
            },
            anchor: Local::now().date_naive(),
            day: Local::now().date_naive(),
            month: None,
            cal_view: CalendarView::Month,
            hijri_dates: false,
            mini_anchor: calendar::first_of_month(Local::now().date_naive()),
            mini_picker_open: false,
            mini_picker_year: Local::now().date_naive().year(),
            agenda_days: calendar::AGENDA_PAGE_DAYS,
            cal_range: None,
            cal_range_view: None,
            cal_scroll_needed: true,
            pending_cal_selection: None,
            new_event_slot: None,
            picked_account: String::new(),
            setup_email: String::new(),
            setup: Value::Null,
            setup_keys: vec![],
            compose_files: vec![],
            compose_bytes: 0,
            attaching: 0,
            writes_pending: 0,
            syncing: Default::default(),
            sync_note: Default::default(),
            category_ops: Vec::new(),
            written_drafts: Default::default(),
            invitation_checks: Default::default(),
            unplaced_shown: Default::default(),
            conversations: true,
            focused_enabled: true,
            inbox_tab: crate::focused::FOCUSED.into(),
            expanded: String::new(),
            row_id: String::new(),
            row_child: false,
            thread: vec![],
            thread_tag: String::new(),
            thread_open: Default::default(),
            shown_thread_open: Default::default(),
            focus: String::new(),
            focus_open: true,
            settings_account: String::new(),
            alias_edit: Vec::new(),
            alias_saving: Default::default(),
            aliases_versions,
            junk_edit: None,
            junk_saving: Default::default(),
            junk_versions,
            auto_reply_versions: Default::default(),
            auto_reply_due: Default::default(),
            last_category_toggle: None,
            pending_toggles: PendingCategories::default(),
            loading: Loading::default(),
            cursors: vec![],
            cursor_view: String::new(),
            delete_target: None,
            bidi_blocks: vec![],
            retranslating_detail: false,
            recent_moves: Default::default(),
            avatars: None,
            show_contact_photos: true,
            avatar_cache: Default::default(),
            reading_avatar_account: String::new(),
            reading_avatar_addr: String::new(),
            reading_avatar_raw_addr: String::new(),
            reading_avatar_name: String::new(),
            reading_avatar_policy: Default::default(),
            reading_verdict_known: false,
            message_verdicts: std::collections::HashMap::new(),
            contact_photo_png: None,
            contact_photo_gen: 0,
            contact_photo_picking: false,
            autocomplete_field: -1,
            autocomplete_query: String::new(),
            autocomplete_stale: false,
            autocomplete_candidates: Vec::new(),
            compose_prefilled_policies: std::collections::HashMap::new(),
            compose_source: None,
            compose_junk_addresses: std::collections::HashSet::new(),
            compose_ineligible_addresses: std::collections::HashSet::new(),
            viewport_top: 0.0,
            viewport_height: 0.0,
        };
        s.folder = s.role("inbox").unwrap_or_default();
        Ok(s)
    }
    pub fn current(&self) -> &Account {
        self.accounts.get(self.account).unwrap_or(&self.local)
    }
    /// Connects the background avatar loader and initial "Show contact photos" setting.
    pub fn set_avatars(&mut self, loader: Arc<AvatarLoader>, show_contact_photos: bool, ui: &Desktop) {
        self.avatars = Some(loader);
        self.show_contact_photos = show_contact_photos;
        ui.set_show_contact_photos(show_contact_photos);
    }
    pub fn purge_account_avatars(&mut self, account: &str) {
        self.avatar_cache.purge_account(account);
        if self.reading_avatar_account == account {
            self.reading_avatar_account.clear();
            self.reading_avatar_addr.clear();
            self.reading_avatar_raw_addr.clear();
            self.reading_avatar_name.clear();
            self.reading_avatar_policy = Default::default();
        }
        if let Some(loader) = &self.avatars {
            loader.purge_account(account);
        }
    }
    #[cfg(test)]
    pub fn avatar_cache_len(&self) -> usize {
        self.avatar_cache.len()
    }
    /// Toggles "Show contact photos" and quietly updates all visible avatar slots.
    /// When enabled while an un-enriched Microsoft/Proton message is already open,
    /// spawns policy-header enrichment so the reading pane doesn't stay on hold.
    pub fn set_show_contact_photos(&mut self, on: bool, ui: &Desktop) {
        self.show_contact_photos = on;
        ui.set_show_contact_photos(on);
        if let Some(loader) = &self.avatars {
            loader.set_enabled(on);
        }
        if !on {
            self.avatar_cache.clear();
            self.refresh_all_visible_avatars(ui);
        } else {
            if !self.reading_verdict_known {
                let _ = self.maybe_spawn_detail_policy_enrichment(ui);
            }
            self.refresh_all_visible_avatars(ui);
            self.request_visible_avatars();
        }
    }
    /// Spawns asynchronous policy-header enrichment for the currently open Mail
    /// detail when contact photos are enabled, no picture job is running, and the
    /// Microsoft/Proton message still lacks current policy evidence. In-flight
    /// deduplication is enforced by `POLICY_INFLIGHT` in `pictures.rs` keyed by
    /// `(store_ptr, account, id, detail_generation)` so its RAII slot always releases.
    fn maybe_spawn_detail_policy_enrichment(&self, ui: &Desktop) -> bool {
        if !self.show_contact_photos
            || self.kind() != "Mail"
            || !self.selected.is_object()
            || self.selected_id.is_empty()
        {
            return false;
        }
        let acct = self.current().id.clone();
        let detail_gen = self.reader.detail_generation();
        let folder = val(&self.selected, "/folder");
        let role = self.folder_role_of(&folder).to_owned();
        let provider = self.receiving_provider();
        let is_junk = crate::pictures::is_junk_folder(&folder, &role, provider)
            || crate::pictures::record_is_hard_junk(&self.selected, &role, provider);
        let detail_addr = val(&self.selected, "/from/emailAddress/address");
        let role_src = self.folder_role_source_in(&acct, &folder);
        let is_own = self.is_own_account_address(&acct, &detail_addr)
            && crate::pictures::is_own_mail_role(&role, role_src);
        let has_current_evidence = self.selected["policyEvidenceVersion"].as_u64()
            == Some(crate::pictures::POLICY_EVIDENCE_VERSION);
        let needs_enrichment = !is_junk
            && !is_own
            && matches!(
                provider,
                crate::pictures::ReceivingProvider::Microsoft
                    | crate::pictures::ReceivingProvider::Proton
            )
            && !has_current_evidence;
        let has_picture_job = self.selected["pictureJobPending"] == true
            || (self.selected["pictureJobPending"].is_null()
                && !val(&self.selected, "/pictureKey").is_empty());
        if !needs_enrichment || has_picture_job {
            return false;
        }
        let Some(store) = self.avatars.as_ref().map(|a| a.store().clone()) else {
            return false;
        };
        crate::pictures::spawn_policy_headers_enrichment_for_detail(
            store,
            ui.as_weak(),
            self.reader.detail_epoch(),
            detail_gen,
            self.reader.picture_epoch(),
            self.reader.picture_generation(),
            provider,
            acct,
            self.selected_id.clone(),
            detail_addr,
            role,
            val(&self.selected, "/html"),
        )
    }
    /// Updates the currently visible viewport of the message/people list and queues visible rows.
    pub fn set_list_viewport(&mut self, top: f32, height: f32) {
        self.viewport_top = top.max(0.0);
        self.viewport_height = height.max(0.0);
        self.request_visible_avatars();
    }
    fn resolve_ui_avatar(
        &self,
        account: &str,
        name: &str,
        address: &str,
        policy: &avatar::AvatarPolicy,
    ) -> ResolvedAvatar {
        let norm = avatar::normalize_email(address);
        if !self.show_contact_photos
            || norm.is_empty()
            || !avatar::address_photo_eligible(address)
            || !policy.allows_photo()
        {
            return ResolvedAvatar::initials_only(name, address);
        }
        let now = chrono::Utc::now().timestamp();
        if let Some(cached) = self.avatar_cache.get(account, &norm, now) {
            return cached;
        }
        if let Some(loader) = &self.avatars {
            if let Some(cached) = loader.get_cached_for_policy(account, name, address, policy) {
                return cached;
            }
        }
        ResolvedAvatar::initials_only(name, address)
    }
    fn record_authorship(&self, v: &Value) -> avatar::AuthorshipVerdict {
        let Some(map) = v.as_object() else {
            return avatar::AuthorshipVerdict::Unknown;
        };
        if map.contains_key("authHeaders") || map.contains_key("policyEvidenceVersion") {
            let folder = val(v, "/folder");
            let role = self.folder_role_of(&folder);
            let provider = self.receiving_provider();
            let html = val(v, "/html");
            let mut pi = crate::pictures::policy_input_from_map(
                &self.current().id,
                map,
                (!role.is_empty()).then_some(role),
                provider,
                &html,
            );
            pi.own_domain = self.current().own_domain.clone();
            pi.own_tenant = self.current().own_tenant.clone();
            pi.trusted_auth_host = self.current().trusted_auth_host.clone();
            return avatar::AuthorshipVerdict::from_authorship(&crate::pictures::authorship(&pi));
        }
        let persisted = val(v, "/authorship");
        if !persisted.is_empty() {
            return avatar::AuthorshipVerdict::parse(&persisted);
        }
        avatar::AuthorshipVerdict::Unknown
    }
    fn entry_avatar_policy(&self, acct: &str, e: &Entry) -> avatar::AvatarPolicy {
        if self.section != "Mail" {
            return avatar::AvatarPolicy::trusted_surface();
        }
        if !e.id.is_empty() && e.id == self.selected_id && self.reading_avatar_account == acct {
            return self.reading_avatar_policy.clone();
        }
        let f = if e.folder.is_empty() {
            self.folder.clone()
        } else {
            e.folder.clone()
        };
        let r = self.folder_role_of(&f).to_owned();
        let is_junk = crate::pictures::is_junk_folder(&f, &r, self.receiving_provider());
        let (suspicious, pictures_allowed, authorship) =
            if let Some(&(s, a, auth)) = self.message_verdicts.get(&e.id) {
                (
                    s || e.suspicious || is_junk,
                    a && !e.suspicious && !is_junk,
                    auth.merge_conservative(e.authorship),
                )
            } else {
                let susp = e.suspicious || is_junk;
                let role_src = self.folder_role_source_in(acct, &f);
                let is_own = self.is_own_account_address(acct, &e.address)
                    && crate::pictures::is_own_mail_role(&r, role_src);
                let known = e.verdict_known || is_own;
                (susp, known && !susp, e.authorship)
            };
        avatar::AvatarPolicy {
            folder: f,
            folder_role: r,
            suspicious,
            pictures_allowed,
            authorship,
        }
    }
    fn thread_item_avatar_policy(&self, acct: &str, m: &Value) -> avatar::AvatarPolicy {
        let mid = val(m, "/id");
        if !mid.is_empty() && mid == self.selected_id && self.reading_avatar_account == acct {
            return self.reading_avatar_policy.clone();
        }
        let folder = val(m, "/folder");
        let role = self.folder_role_of(&folder).to_owned();
        let is_junk = crate::pictures::is_junk_folder(&folder, &role, self.receiving_provider());
        let item_auth = avatar::AuthorshipVerdict::parse(&val(m, "/authorship"));
        let (suspicious, pictures_allowed, authorship) =
            if let Some(&(s, a, auth)) = self.message_verdicts.get(&mid) {
                (s || is_junk, a && !is_junk, auth.merge_conservative(item_auth))
            } else {
                let susp = m["suspicious"] == true || is_junk;
                let role_src = self.folder_role_source_in(acct, &folder);
                let raw_from = val(m, "/from/emailAddress/address");
                let is_own = self.is_own_account_address(acct, &raw_from)
                    && crate::pictures::is_own_mail_role(&role, role_src);
                let known = m["verdictKnown"] == true || is_own;
                (susp, known && !susp, item_auth)
            };
        avatar::AvatarPolicy {
            folder,
            folder_role: role,
            suspicious,
            pictures_allowed,
            authorship,
        }
    }
    /// True only when `raw_addr` is a clean, photo-eligible address that matches `acct`'s
    /// configured account address or one of its explicit aliases (`own_domain` is NOT enough).
    fn is_own_account_address(&self, acct: &str, raw_addr: &str) -> bool {
        if acct.is_empty() || !avatar::address_photo_eligible(raw_addr) {
            return false;
        }
        let norm = avatar::normalize_email(raw_addr);
        if norm.is_empty() {
            return false;
        }
        if let Some(loader) = &self.avatars {
            if let Ok(is_own) = loader.store().is_own_address(acct, &norm) {
                return is_own;
            }
        }
        self.accounts
            .iter()
            .find(|a| a.id == acct)
            .is_some_and(|a| {
                avatar::normalize_email(&a.email) == norm
                    || a.aliases.iter().chain(a.provider_aliases.iter()).any(|al| {
                        avatar::address_photo_eligible(al) && avatar::normalize_email(al) == norm
                    })
            })
    }
    /// Own-mail exemption for compose source floors: applies ONLY when the source message's
    /// normalized From is one of the account's own addresses/aliases AND it lives in a
    /// trusted server- or provider-assigned own-mail role (`sent`/`sentitems`/`drafts`/`outbox`),
    /// never on name-inferred IMAP folders or foreign senders dragged into Sent/Drafts.
    fn policy_is_clean_own_mail(
        p: &avatar::AvatarPolicy,
        role_source: crate::pictures::RoleSource,
        own_from: bool,
    ) -> bool {
        own_from
            && !p.suspicious
            && p.pictures_allowed
            && crate::pictures::is_own_mail_role(&p.folder_role, role_source)
    }
    fn autocomplete_avatar_policy(&self, addr: &str, avatar_eligible: bool) -> avatar::AvatarPolicy {
        let norm = avatar::normalize_email(addr);
        let blocked = norm.is_empty()
            || self.current().junk.is_blocked(&norm)
            || self.compose_junk_addresses.contains(&norm);
        if !avatar_eligible
            || blocked
            || !avatar::address_photo_eligible(addr)
            || self.compose_ineligible_addresses.contains(&norm)
        {
            return avatar::AvatarPolicy {
                suspicious: blocked,
                pictures_allowed: false,
                authorship: avatar::AuthorshipVerdict::Unknown,
                ..Default::default()
            };
        }
        let mut policy = avatar::AvatarPolicy::trusted_surface();
        if let Some(ref src) = self.compose_source {
            let src_role_src = self.folder_role_source_in(&src.account, &src.policy.folder);
            if !src.policy.allows_photo()
                && !Self::policy_is_clean_own_mail(&src.policy, src_role_src, src.own_from)
                && src.addresses.iter().any(|a| a == &norm)
            {
                policy = policy.merge_conservative(&src.policy);
            }
        }
        for ((_, a), pref) in &self.compose_prefilled_policies {
            let pref_role_src = self.folder_role_source_in(&pref.source_account, &pref.policy.folder);
            if a == &norm
                && !pref.policy.allows_photo()
                && !Self::policy_is_clean_own_mail(&pref.policy, pref_role_src, pref.own_from)
            {
                policy = policy.merge_conservative(&pref.policy);
            }
        }
        policy
    }
    /// Computes the avatar policy directly from a full Mail source record `v`
    /// (for Reply / Reply all / Forward prefilled chips) rather than trusting a
    /// potentially stale `reading_avatar_policy`. Conservatively merges with
    /// `reading_avatar_policy` only when `v` is the currently selected message so
    /// an active hold or block can tighten, never loosen, the policy.
    fn source_record_avatar_policy(&self, acct: &str, id: &str, v: &Value) -> avatar::AvatarPolicy {
        let folder = val(v, "/folder");
        let role = self.folder_role_of(&folder).to_owned();
        let role_src = self.folder_role_source_in(acct, &folder);
        let provider = self.receiving_provider();
        let is_junk = crate::pictures::is_junk_folder(&folder, &role, provider)
            || crate::pictures::record_is_hard_junk(v, &role, provider);
        let raw_from = val(v, "/from/emailAddress/address");
        let is_own = self.is_own_account_address(acct, &raw_from)
            && crate::pictures::is_own_mail_role(&role, role_src);
        let record_susp = self.record_is_suspicious(v) || v["suspicious"] == true;
        let record_auth = self.record_authorship(v);
        let sender_addr = avatar::normalize_email(&raw_from);
        let sender_picture_blocked = !sender_addr.is_empty()
            && self
                .avatars
                .as_ref()
                .and_then(|a| a.store().is_picture_blocked(acct, &sender_addr).ok())
                .unwrap_or(false);
        let has_current_evidence = v["policyEvidenceVersion"].as_u64()
            == Some(crate::pictures::POLICY_EVIDENCE_VERSION);
        let needs_enrichment = !is_junk
            && !is_own
            && matches!(
                provider,
                crate::pictures::ReceivingProvider::Microsoft
                    | crate::pictures::ReceivingProvider::Proton
            )
            && !has_current_evidence;
        let has_picture_job = v["pictureJobPending"] == true
            || (v["pictureJobPending"].is_null() && !val(v, "/pictureKey").is_empty());
        let mut policy = if let Some(&(vs, va, vauth)) = self.message_verdicts.get(id) {
            let auth = vauth.merge_conservative(record_auth);
            let susp = vs || record_susp || is_junk || auth == avatar::AuthorshipVerdict::Failed;
            avatar::AvatarPolicy {
                folder,
                folder_role: role,
                suspicious: susp,
                pictures_allowed: va && !susp && !sender_picture_blocked,
                authorship: auth,
            }
        } else {
            let verdict_known = is_own
                || (!needs_enrichment
                    && !has_picture_job
                    && (v["authHeaders"].is_array()
                        || has_current_evidence
                        || v["verdictKnown"] == true));
            let auth = if verdict_known {
                record_auth
            } else {
                avatar::AuthorshipVerdict::Unknown
            };
            let susp = record_susp || is_junk || auth == avatar::AuthorshipVerdict::Failed;
            avatar::AvatarPolicy {
                folder,
                folder_role: role,
                suspicious: susp,
                pictures_allowed: verdict_known && !susp && !sender_picture_blocked,
                authorship: auth,
            }
        };
        if !id.is_empty() && id == self.selected_id && self.reading_avatar_account == acct {
            policy = policy.merge_conservative(&self.reading_avatar_policy);
        }
        policy
    }
    fn entry_avatar_target(&self, e: &Entry) -> Option<(String, String)> {
        match self.section.as_str() {
            "Mail" => {
                let addr = if !e.address.is_empty() {
                    e.address.clone()
                } else {
                    e.subtitle.clone()
                };
                let name = if !e.sender_name.is_empty() {
                    e.sender_name.clone()
                } else if !e.address.is_empty() {
                    String::new()
                } else {
                    e.subtitle.clone()
                };
                Some((name, addr))
            }
            "People" => Some((
                e.title.clone(),
                if !e.address.is_empty() {
                    e.address.clone()
                } else {
                    e.subtitle.clone()
                },
            )),
            _ => None,
        }
    }
    fn entry_avatar_label_name(&self, e: &Entry) -> String {
        let Some((name, addr)) = self.entry_avatar_target(e) else {
            return String::new();
        };
        let trimmed_name = name.trim();
        if !trimmed_name.is_empty() {
            crate::bidi::safe_identity(trimmed_name)
        } else {
            crate::bidi::safe_address(addr.trim())
        }
    }
    /// Computes visible viewport items (tagged with account & picture policy) and
    /// replaces the viewport queue on the bounded loader (cancelling stale pending jobs).
    fn record_is_suspicious(&self, v: &Value) -> bool {
        let Some(map) = v.as_object() else {
            return false;
        };
        let folder = val(v, "/folder");
        let role = self.folder_role_of(&folder);
        let provider = self.receiving_provider();
        let html = val(v, "/html");
        let mut pi = crate::pictures::policy_input_from_map(
            &self.current().id,
            map,
            (!role.is_empty()).then_some(role),
            provider,
            &html,
        );
        pi.own_domain = self.current().own_domain.clone();
        pi.own_tenant = self.current().own_tenant.clone();
        pi.trusted_auth_host = self.current().trusted_auth_host.clone();
        crate::pictures::classify_message_policy(&pi).0
    }
    /// Localized accessible label for the reading-pane / People detail avatar.
    /// Keeps sending-domain verification distinct from personal identity and announces it
    /// once (only when `AuthorshipVerdict::Signed`, where `authorship_note` is empty).
    fn reading_avatar_label(&self, has_photo: bool) -> String {
        let label_name = if !self.reading_avatar_name.is_empty() {
            self.reading_avatar_name.clone()
        } else {
            self.reading_avatar_addr.clone()
        };
        if label_name.is_empty() {
            return String::new();
        }
        if self.kind() == "Mail"
            && self.reading_avatar_policy.authorship == avatar::AuthorshipVerdict::Signed
        {
            if let Some(domain) = crate::pictures::address_domain(&self.reading_avatar_addr) {
                let safe_domain = crate::bidi::safe_address(&domain);
                return if has_photo {
                    crate::i18n::tr2(
                        "Photo of {} (sending domain {} verified)",
                        &label_name,
                        &safe_domain,
                    )
                } else {
                    crate::i18n::tr2(
                        "Initials for {} (sending domain {} verified)",
                        &label_name,
                        &safe_domain,
                    )
                };
            }
        }
        if has_photo {
            crate::i18n::tr1("Photo of {}", &label_name)
        } else {
            crate::i18n::tr1("Initials for {}", &label_name)
        }
    }
    /// Computes the avatar policy for a Compose recipient chip:
    /// - Blocked senders and addresses inherited from Junk/suspicious mail are always denied.
    /// - Addresses picked from avatar-ineligible autocomplete suggestions remain denied.
    /// - Whenever the Reply/Forward source message's policy does not allow photos (pending,
    ///   PathOnly, ForeignTenant, Unknown, or Failed), that source policy acts as a
    ///   conservative floor for its source addresses across ALL fields (even if retyped or
    ///   moved to Cc/Bcc). Only a `Signed` clean source releases it.
    /// - Prefilled Reply/Forward recipients keep their source message's policy for each
    ///   unchanged normalized address even if other recipients in the same field are edited.
    /// - User-entered recipients use `trusted_surface()`.
    fn recipient_chip_avatar_policy(&self, field_idx: usize, addr: &str) -> avatar::AvatarPolicy {
        let norm = avatar::normalize_email(addr);
        if norm.is_empty()
            || self.current().junk.is_blocked(&norm)
            || self.compose_junk_addresses.contains(&norm)
        {
            return avatar::AvatarPolicy {
                suspicious: true,
                pictures_allowed: false,
                authorship: avatar::AuthorshipVerdict::Unknown,
                ..Default::default()
            };
        }
        if !avatar::address_photo_eligible(addr) || self.compose_ineligible_addresses.contains(&norm) {
            return avatar::AvatarPolicy {
                suspicious: false,
                pictures_allowed: false,
                authorship: avatar::AuthorshipVerdict::Unknown,
                ..Default::default()
            };
        }
        let mut policy = self
            .compose_prefilled_policies
            .get(&(field_idx, norm.clone()))
            .map(|pref| {
                let pref_role_src = self.folder_role_source_in(&pref.source_account, &pref.policy.folder);
                if Self::policy_is_clean_own_mail(&pref.policy, pref_role_src, pref.own_from) {
                    avatar::AvatarPolicy::trusted_surface()
                } else {
                    pref.policy.clone()
                }
            })
            .unwrap_or_else(avatar::AvatarPolicy::trusted_surface);
        if let Some(ref src) = self.compose_source {
            let src_role_src = self.folder_role_source_in(&src.account, &src.policy.folder);
            if !src.policy.allows_photo()
                && !Self::policy_is_clean_own_mail(&src.policy, src_role_src, src.own_from)
                && src.addresses.iter().any(|a| a == &norm)
            {
                policy = policy.merge_conservative(&src.policy);
            }
        }
        policy
    }
    /// Serializes active compose recipient provenance (`compose_prefilled_policies`,
    /// `compose_junk_addresses`, `compose_ineligible_addresses`, `compose_source`) into a
    /// draft JSON payload so saving and reopening a draft preserves every inherited restriction.
    fn export_compose_provenance(&self) -> Option<Value> {
        if self.compose_prefilled_policies.is_empty()
            && self.compose_junk_addresses.is_empty()
            && self.compose_ineligible_addresses.is_empty()
            && self.compose_source.is_none()
        {
            return None;
        }
        let mut prefilled: Vec<Value> = self
            .compose_prefilled_policies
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
        let mut junk: Vec<String> = self.compose_junk_addresses.iter().cloned().collect();
        junk.sort();
        let mut ineligible: Vec<String> =
            self.compose_ineligible_addresses.iter().cloned().collect();
        ineligible.sort();
        let source = self.compose_source.as_ref().map(|src| {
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
    /// Restores compose recipient provenance from a saved draft before `dialog_with_prefilled`
    /// issues its first `request_visible_avatars()` call. Reconciles against any newer
    /// in-memory verdict observed for the source message while the draft was closed.
    fn restore_draft_provenance(&self, v: &Value) -> ComposePrefilledInit {
        let acct = self.current().id.clone();
        if let Some(prov) = v.get("avatarProvenance").filter(|p| p.is_object()) {
            let mut prefilled: Vec<((usize, String), PrefilledRecipient)> = prov["prefilled"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|item| {
                    let fi = item["field"].as_u64()? as usize;
                    if fi >= 3 {
                        return None;
                    }
                    let norm = avatar::normalize_email(&val(item, "/address"));
                    if norm.is_empty() {
                        return None;
                    }
                    Some((
                        (fi, norm),
                        PrefilledRecipient {
                            source_account: val(item, "/sourceAccount"),
                            source_id: val(item, "/sourceId"),
                            policy: avatar_policy_from_json(&item["policy"]),
                            own_from: item["ownFrom"] == true,
                        },
                    ))
                })
                .collect();
            let mut junk: Vec<String> = prov["junk"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a.as_str())
                .map(avatar::normalize_email)
                .filter(|a| !a.is_empty())
                .collect();
            let ineligible: Vec<String> = prov["ineligible"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a.as_str())
                .map(avatar::normalize_email)
                .filter(|a| !a.is_empty())
                .collect();
            let mut source = prov.get("source").filter(|s| s.is_object()).and_then(|s| {
                let s_acct = val(s, "/account");
                let s_id = val(s, "/id");
                if s_acct.is_empty() || s_id.is_empty() {
                    return None;
                }
                let addresses = s["addresses"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|a| a.as_str())
                    .map(avatar::normalize_email)
                    .filter(|a| !a.is_empty())
                    .collect();
                Some(ComposeSource {
                    account: s_acct,
                    id: s_id,
                    addresses,
                    policy: avatar_policy_from_json(&s["policy"]),
                    own_from: s["ownFrom"] == true,
                })
            });
            // Fail closed on persisted `ownFrom`: clear `own_from = false` on both
            // `source` and every `prefilled` entry before reconciling, and restore
            // `true` ONLY when `src.account == acct` AND the live source record still
            // exists on disk AND still passes `is_own_account_address` + clean trusted
            // own-mail role checks.
            for (_, pref) in &mut prefilled {
                pref.own_from = false;
            }
            if let Some(ref mut src) = source {
                src.own_from = false;
                if src.account == acct {
                    let current_rec = self
                        .avatars
                        .as_ref()
                        .and_then(|a| a.store().record(&acct, "Mail", &src.id).ok());
                    let mut live_own_from = false;
                    let live_policy = if let Some(ref rec) = current_rec {
                        let raw_from = val(rec, "/from/emailAddress/address");
                        live_own_from = self.is_own_account_address(&acct, &raw_from);
                        let norm_from = avatar::normalize_email(&raw_from);
                        if !norm_from.is_empty() && !src.addresses.contains(&norm_from) {
                            src.addresses.push(norm_from);
                        }
                        Some(self.source_record_avatar_policy(&acct, &src.id, rec))
                    } else if let Some(&(vs, va, vauth)) = self.message_verdicts.get(&src.id) {
                        let susp = vs || vauth == avatar::AuthorshipVerdict::Failed;
                        Some(avatar::AvatarPolicy {
                            folder: src.policy.folder.clone(),
                            folder_role: src.policy.folder_role.clone(),
                            suspicious: susp,
                            pictures_allowed: va && !susp,
                            authorship: vauth,
                        })
                    } else {
                        let any_pic_blocked = self.avatars.as_ref().is_some_and(|a| {
                            src.addresses.iter().any(|addr| {
                                a.store().is_picture_blocked(&acct, addr).unwrap_or(false)
                            })
                        });
                        if any_pic_blocked {
                            let mut tightened = src.policy.clone();
                            tightened.pictures_allowed = false;
                            Some(tightened)
                        } else {
                            None
                        }
                    };
                    if let Some(live_pol) = live_policy {
                        let live_role_src = self.folder_role_source_in(&acct, &live_pol.folder);
                        let merged_susp = src.policy.suspicious
                            || live_pol.suspicious
                            || live_pol.authorship == avatar::AuthorshipVerdict::Failed;
                        if merged_susp {
                            src.own_from = false;
                            src.policy = src.policy.merge_conservative(&live_pol);
                            src.policy.suspicious = true;
                            src.policy.pictures_allowed = false;
                            for a in &src.addresses {
                                if !junk.contains(a) {
                                    junk.push(a.clone());
                                }
                            }
                            for ((_, norm), pref) in &mut prefilled {
                                if pref.source_account == src.account && pref.source_id == src.id {
                                    pref.own_from = false;
                                    pref.policy = src.policy.clone();
                                    if !junk.contains(norm) {
                                        junk.push(norm.clone());
                                    }
                                }
                            }
                        } else if current_rec.is_some()
                            && Self::policy_is_clean_own_mail(&live_pol, live_role_src, live_own_from)
                        {
                            if !src.policy.suspicious {
                                src.own_from = true;
                                src.policy = live_pol;
                                for (_, pref) in &mut prefilled {
                                    if pref.source_account == src.account
                                        && pref.source_id == src.id
                                        && !pref.policy.suspicious
                                    {
                                        pref.own_from = true;
                                        pref.policy = src.policy.clone();
                                    }
                                }
                            }
                        } else if !live_pol.allows_photo() {
                            // Source is no longer clean Signed (e.g. downgraded to PathOnly,
                            // ForeignTenant, Unknown, foreign mail in Sent/Drafts, or picture-blocked):
                            // tighten saved provenance so stale "allowed" permission never survives restore.
                            src.own_from = false;
                            src.policy = src.policy.merge_conservative(&live_pol);
                            for (_, pref) in &mut prefilled {
                                if pref.source_account == src.account && pref.source_id == src.id {
                                    pref.own_from = false;
                                    pref.policy = pref.policy.merge_conservative(&src.policy);
                                }
                            }
                        } else if !src.policy.allows_photo() && !src.policy.suspicious {
                            // Source was previously pending and has now settled as clean Signed.
                            src.policy = live_pol;
                            for (_, pref) in &mut prefilled {
                                if pref.source_account == src.account
                                    && pref.source_id == src.id
                                    && !pref.policy.suspicious
                                {
                                    pref.policy = src.policy.clone();
                                }
                            }
                        }
                    }
                }
            }
            return ComposePrefilledInit::Restored(RestoredProvenance {
                prefilled,
                junk,
                ineligible,
                source,
            });
        }
        // Fallback for legacy drafts saved without `avatarProvenance`: derive from `replySource`/`forwardSource`.
        if let Some(src_id) = v["replySource"]
            .as_str()
            .or_else(|| v["forwardSource"].as_str())
            .filter(|s| !s.is_empty())
        {
            if let Some(src_rec) = self
                .avatars
                .as_ref()
                .and_then(|a| a.store().record(&acct, "Mail", src_id).ok())
            {
                let src_pol = self.source_record_avatar_policy(&acct, src_id, &src_rec);
                let src_sender = val(&src_rec, "/from/emailAddress/address");
                let src_own_from = self.is_own_account_address(&acct, &src_sender);
                return ComposePrefilledInit::FromSource(
                    acct,
                    src_id.to_owned(),
                    src_pol,
                    src_sender,
                    src_own_from,
                );
            }
        }
        ComposePrefilledInit::None
    }
    /// Reconciles prefilled recipient policies for field `field_idx` (`0=To, 1=Cc, 2=Bcc`)
    /// after a user edit: retains the inherited policy for every unchanged normalized address
    /// still present in that field and releases only addresses the user removed or replaced.
    /// Addresses in `compose_junk_addresses` (and pending `compose_source` addresses) stay denied.
    pub fn note_compose_recipient_edited(&mut self, field_idx: usize) {
        if field_idx >= 3 {
            return;
        }
        let present: std::collections::HashSet<String> = self
            .fields
            .get(field_idx)
            .map(|f| {
                parse_recipient_entries(f.value.as_str())
                    .into_iter()
                    .map(|(_, a)| avatar::normalize_email(&a))
                    .filter(|a| !a.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        self.compose_prefilled_policies
            .retain(|(fi, norm), _| *fi != field_idx || present.contains(norm));
    }
    /// Updates open Reply/Forward prefilled recipient policies and `compose_source` when an
    /// asynchronous verdict settles on their source message: a late `Signed` releases the
    /// chip's photo lookup, while a late `Warn`/`Failed`/Junk permanently adds those source
    /// addresses to `compose_junk_addresses`.
    fn reconcile_compose_prefilled_for_source(
        &mut self,
        account: &str,
        message_id: &str,
        new_policy: &avatar::AvatarPolicy,
    ) {
        if account.is_empty() || message_id.is_empty() {
            return;
        }
        let is_junk = new_policy.suspicious
            || crate::pictures::is_junk_folder(
                &new_policy.folder,
                &new_policy.folder_role,
                self.receiving_provider(),
            );
        let mut newly_junk = Vec::new();
        for ((_, norm), pref) in &mut self.compose_prefilled_policies {
            if pref.source_account == account && pref.source_id == message_id {
                pref.policy = new_policy.clone();
                if is_junk {
                    newly_junk.push(norm.clone());
                }
            }
        }
        if let Some(ref mut src) = self.compose_source {
            if src.account == account && src.id == message_id {
                src.policy = new_policy.clone();
                if is_junk {
                    for norm in &src.addresses {
                        newly_junk.push(norm.clone());
                    }
                }
            }
        }
        for norm in newly_junk {
            self.compose_junk_addresses.insert(norm);
        }
    }

    /// Called by `pictures::install_with_banner` once a picture decision arrives for the
    /// open reading-pane message. If `enrichment_pending` is true (Microsoft/Proton policy
    /// headers are still in flight), remote avatar lookups stay held until
    /// `on_policy_enrichment_settled` fires.
    pub fn on_picture_verdict(
        &mut self,
        ui: &Desktop,
        enrichment_pending: bool,
        banner_authorship: Option<&crate::pictures::Authorship>,
    ) {
        if self.kind() != "Mail" || !self.selected.is_object() {
            return;
        }
        let folder = val(&self.selected, "/folder");
        let role = self.folder_role_of(&folder).to_owned();
        let reason = ui.get_picture_block_reason().to_string();
        let record_susp = self.record_is_suspicious(&self.selected);
        let record_auth = self.record_authorship(&self.selected);
        let authorship = if enrichment_pending {
            avatar::AuthorshipVerdict::Unknown
        } else if let Some(ba) = banner_authorship {
            let from_banner = avatar::AuthorshipVerdict::from_authorship(ba);
            if self.selected["authHeaders"].is_array() {
                record_auth.merge_conservative(from_banner)
            } else {
                from_banner
            }
        } else {
            record_auth
        };
        let suspicious = ui.get_junk_message()
            || matches!(reason.as_str(), "suspicious" | "junk")
            || record_susp
            || authorship == avatar::AuthorshipVerdict::Failed;
        self.reading_verdict_known = !enrichment_pending || suspicious;
        let pictures_allowed = self.reading_verdict_known && !ui.get_blocked_pictures() && !suspicious;
        self.reading_avatar_policy = avatar::AvatarPolicy {
            folder,
            folder_role: role,
            suspicious,
            pictures_allowed,
            authorship,
        };
        if !self.selected_id.is_empty() && self.reading_verdict_known {
            if self.message_verdicts.len() >= 512 {
                self.message_verdicts.clear();
            }
            self.message_verdicts.insert(
                self.selected_id.clone(),
                (suspicious, pictures_allowed, authorship),
            );
        }
        let acct = self.current().id.clone();
        let mid = self.selected_id.clone();
        let pol = self.reading_avatar_policy.clone();
        self.reconcile_compose_prefilled_for_source(&acct, &mid, &pol);
        self.refresh_all_visible_avatars(ui);
        self.request_visible_avatars();
    }

    /// Called by `pictures::spawn_policy_headers_fetch` when asynchronous policy-header
    /// enrichment settles without tightening (or fails). Releases held remote avatar
    /// lookups only when enrichment succeeded and the reconciled record is clean and `Signed`.
    pub fn on_policy_enrichment_settled(&mut self, ui: &Desktop, succeeded: bool) {
        if self.kind() != "Mail" || !self.selected.is_object() {
            return;
        }
        if !succeeded {
            // Enrichment failed (network/auth error): keep remote lookup held and show initials.
            self.reading_verdict_known = false;
            self.reading_avatar_policy.pictures_allowed = false;
            self.reading_avatar_policy.authorship = avatar::AuthorshipVerdict::Unknown;
            let acct = self.current().id.clone();
            let mid = self.selected_id.clone();
            let pol = self.reading_avatar_policy.clone();
            self.reconcile_compose_prefilled_for_source(&acct, &mid, &pol);
            self.refresh_all_visible_avatars(ui);
            return;
        }
        self.on_picture_verdict(ui, false, None);
    }

    pub fn request_visible_avatars(&self) {
        if !self.show_contact_photos {
            return;
        }
        let Some(loader) = &self.avatars else {
            return;
        };
        let acct = self.current().id.clone();
        let mut targets: Vec<avatar::AvatarRequest> = Vec::new();
        // 1. Reading pane header avatar (carries the active message's picture verdict & authorship).
        if self.reading_avatar_account == acct && !self.reading_avatar_addr.is_empty() {
            let raw_addr = if self.reading_avatar_raw_addr.is_empty() {
                self.reading_avatar_addr.clone()
            } else {
                self.reading_avatar_raw_addr.clone()
            };
            targets.push(avatar::AvatarRequest {
                account: acct.clone(),
                name: self.reading_avatar_name.clone(),
                address: raw_addr,
                policy: self.reading_avatar_policy.clone(),
            });
        }
        // 2. Visible thread-card participants around the focused message in the reading pane.
        if self.section == "Mail" && self.thread.len() > 1 {
            let focus_idx = self
                .thread
                .iter()
                .position(|m| val(m, "/id") == self.selected_id)
                .unwrap_or(0);
            let start = focus_idx.saturating_sub(8);
            let end = (focus_idx + 9).min(self.thread.len());
            for m in &self.thread[start..end] {
                let addr = val(m, "/address");
                if addr.is_empty() {
                    continue;
                }
                let name = val(m, "/sender");
                let policy = self.thread_item_avatar_policy(&acct, m);
                targets.push(avatar::AvatarRequest {
                    account: acct.clone(),
                    name,
                    address: addr,
                    policy,
                });
            }
        }
        // 3. Visible list rows in viewport (never trigger remote lookups for unverified/suspicious/junk/held mail).
        if matches!(self.section.as_str(), "Mail" | "People") && !self.entries.is_empty() {
            let mut y = 0.0f32;
            let top = self.viewport_top;
            let bottom = if self.viewport_height > 0.0 {
                top + self.viewport_height + 240.0
            } else {
                1600.0
            };
            let min_y = (top - 240.0).max(0.0);
            let rtl = crate::i18n::is_rtl();
            for e in &self.entries {
                let h = list_row_height(&self.section, e.child, !e.categories.is_empty(), rtl);
                if y + h >= min_y && y <= bottom {
                    if let Some((name, addr)) = self.entry_avatar_target(e) {
                        if !addr.is_empty() {
                            let policy = self.entry_avatar_policy(&acct, e);
                            targets.push(avatar::AvatarRequest {
                                account: acct.clone(),
                                name,
                                address: addr,
                                policy,
                            });
                        }
                    }
                }
                y += h;
            }
        }
        // 4. Visible compose recipient chips (To/Cc/Bcc) combined with autocomplete so
        // neither compose surface ever wipes the other's pending queue.
        // Prefilled Reply/Forward recipients inherit their source message's policy until edited.
        if self.fields.first().is_some_and(|f| f.key == "To" || f.label == "To") {
            for fi in 0..3 {
                let Some(f) = self.fields.get(fi) else { continue };
                for (name, addr) in parse_recipient_entries(f.value.as_str()) {
                    if !addr.is_empty() {
                        let policy = self.recipient_chip_avatar_policy(fi, &addr);
                        targets.push(avatar::AvatarRequest {
                            account: acct.clone(),
                            name,
                            address: addr,
                            policy,
                        });
                    }
                }
            }
        }
        // 5. Visible compose autocomplete suggestions (candidate list keeps unclassified
        // Outlook senders; only avatar lookup is gated by `avatar_eligible`).
        if self.autocomplete_field >= 0 {
            for (name, addr, avatar_eligible) in &self.autocomplete_candidates {
                if !addr.is_empty() {
                    let policy = self.autocomplete_avatar_policy(addr, *avatar_eligible);
                    targets.push(avatar::AvatarRequest {
                        account: acct.clone(),
                        name: name.clone(),
                        address: addr.clone(),
                        policy,
                    });
                }
            }
        }
        loader.set_visible(&acct, &targets);
    }
    /// Stamped UI callback entry point: verifies that the loader's `(gen, purge_ver, policy_rev)`
    /// stamp is still current before caching or patching UI models. If stale (e.g. policy
    /// tightened after the worker finished), drops the stale photo and refreshes visible slots.
    /// `evict_cache` is `true` only when an allowed fetch authoritatively returned `NoPhoto`
    /// (evicting any stale cached photo in `avatar_cache`), and `false` for policy denials.
    #[allow(clippy::too_many_arguments)]
    pub fn apply_avatar_stamped(
        &mut self,
        account: &str,
        address: &str,
        resolved: ResolvedAvatar,
        fetched_at: i64,
        gen: u64,
        purge_ver: u64,
        policy_rev: u64,
        evict_cache: bool,
        ui: &Desktop,
    ) {
        if let Some(loader) = &self.avatars {
            if !loader.is_stamp_current(account, address, gen, purge_ver, policy_rev) {
                self.refresh_all_visible_avatars(ui);
                return;
            }
        }
        self.apply_avatar_with_ts(account, address, resolved, fetched_at, evict_cache, ui);
    }
    /// Quietly replaces initials with a loaded photo across list rows, reading pane,
    /// thread cards, recipient chips and compose autocomplete without re-laying out the list.
    /// Drops late callbacks for non-current or removed accounts and gates every Mail slot
    /// on that slot's own current [`avatar::AvatarPolicy::allows_photo`] verdict.
    #[cfg(test)]
    pub fn apply_avatar(&mut self, account: &str, address: &str, resolved: ResolvedAvatar, ui: &Desktop) {
        self.apply_avatar_with_ts(
            account,
            address,
            resolved,
            chrono::Utc::now().timestamp(),
            false,
            ui,
        );
    }
    pub fn apply_avatar_with_ts(
        &mut self,
        account: &str,
        address: &str,
        resolved: ResolvedAvatar,
        fetched_at: i64,
        evict_cache: bool,
        ui: &Desktop,
    ) {
        let norm = avatar::normalize_email(address);
        if norm.is_empty() || !self.show_contact_photos {
            return;
        }
        // Drop late callbacks from non-current or removed accounts.
        if self.current().id != account {
            return;
        }
        if resolved.photo.is_some() {
            self.avatar_cache.insert(account, &norm, fetched_at, resolved.clone());
        } else {
            // An authoritative allowed `NoPhoto` delivery evicts any stale photo cached in
            // `avatar_cache`; a policy denial (`evict_cache == false`) preserves `avatar_cache`
            // so other allowed slots for the same address keep their cached photo.
            if evict_cache {
                self.avatar_cache.remove(account, &norm);
            }
            self.refresh_all_visible_avatars(ui);
            return;
        }
        let photo = resolved.slint_image();
        let has_photo = resolved.photo.is_some();
        let bg = resolved.slint_bg();
        let fg = resolved.slint_fg();
        // 1. Patch matching rows in-place via VecModel::set_row_data (no scroll jump, no flicker),
        // strictly gating each row on its OWN authorship & picture policy.
        if let Some(vec_model) = ui.get_rows().as_any().downcast_ref::<VecModel<Row>>() {
            for (idx, e) in self.entries.iter().enumerate() {
                if let Some((name, addr)) = self.entry_avatar_target(e) {
                    if avatar::normalize_email(&addr) == norm {
                        let allowed = avatar::address_photo_eligible(&addr)
                            && self.entry_avatar_policy(account, e).allows_photo();
                        if let Some(mut row) = vec_model.row_data(idx) {
                            if allowed {
                                row.avatar_photo = photo.clone();
                                row.has_avatar_photo = has_photo;
                                row.avatar_initials = avatar::initials(&name, &addr).into();
                                row.avatar_bg = bg;
                                row.avatar_fg = fg;
                            } else {
                                let init = ResolvedAvatar::initials_only(&name, &addr);
                                row.avatar_photo = slint::Image::default();
                                row.has_avatar_photo = false;
                                row.avatar_initials = init.initials.as_str().into();
                                row.avatar_bg = init.slint_bg();
                                row.avatar_fg = init.slint_fg();
                            }
                            vec_model.set_row_data(idx, row);
                        }
                    }
                }
            }
        }
        // 2. Patch reading-pane / People detail header avatar, gated on reading_avatar_policy.
        if self.reading_avatar_account == account && self.reading_avatar_addr == norm {
            let raw_addr = if self.reading_avatar_raw_addr.is_empty() {
                self.reading_avatar_addr.as_str()
            } else {
                self.reading_avatar_raw_addr.as_str()
            };
            if avatar::address_photo_eligible(raw_addr) && self.reading_avatar_policy.allows_photo() {
                ui.set_reading_avatar_photo(photo.clone());
                ui.set_reading_has_avatar_photo(has_photo);
                ui.set_reading_avatar_initials(avatar::initials(&self.reading_avatar_name, &norm).into());
                ui.set_reading_avatar_bg(bg);
                ui.set_reading_avatar_fg(fg);
                ui.set_reading_avatar_label(self.reading_avatar_label(has_photo).into());
            } else {
                let init = ResolvedAvatar::initials_only(&self.reading_avatar_name, &norm);
                ui.set_reading_avatar_photo(slint::Image::default());
                ui.set_reading_has_avatar_photo(false);
                ui.set_reading_avatar_initials(init.initials.as_str().into());
                ui.set_reading_avatar_bg(init.slint_bg());
                ui.set_reading_avatar_fg(init.slint_fg());
                ui.set_reading_avatar_label(self.reading_avatar_label(false).into());
            }
        }
        // 3. Patch ThreadCard avatars in-place, gated on each card's own authorship & policy.
        let focus = ui.get_thread_focus();
        if focus >= 0 {
            let at = focus as usize;
            if let Some(before) = ui.get_thread_before().as_any().downcast_ref::<VecModel<ThreadItem>>() {
                for (i, m) in self.thread.iter().take(at).enumerate() {
                    let raw_m_addr = val(m, "/address");
                    if avatar::normalize_email(&raw_m_addr) == norm {
                        let allowed = avatar::address_photo_eligible(&raw_m_addr)
                            && self.thread_item_avatar_policy(account, m).allows_photo();
                        if let Some(mut card) = before.row_data(i) {
                            if allowed {
                                card.avatar_photo = photo.clone();
                                card.has_avatar_photo = has_photo;
                                card.avatar_bg = bg;
                                card.avatar_fg = fg;
                            } else {
                                let init = ResolvedAvatar::initials_only(&val(m, "/sender"), &norm);
                                card.avatar_photo = slint::Image::default();
                                card.has_avatar_photo = false;
                                card.avatar_initials = init.initials.as_str().into();
                                card.avatar_bg = init.slint_bg();
                                card.avatar_fg = init.slint_fg();
                            }
                            before.set_row_data(i, card);
                        }
                    }
                }
            }
            if let Some(after) = ui.get_thread_after().as_any().downcast_ref::<VecModel<ThreadItem>>() {
                for (i, m) in self.thread.iter().skip(at + 1).enumerate() {
                    let raw_m_addr = val(m, "/address");
                    if avatar::normalize_email(&raw_m_addr) == norm {
                        let allowed = avatar::address_photo_eligible(&raw_m_addr)
                            && self.thread_item_avatar_policy(account, m).allows_photo();
                        if let Some(mut card) = after.row_data(i) {
                            if allowed {
                                card.avatar_photo = photo.clone();
                                card.has_avatar_photo = has_photo;
                                card.avatar_bg = bg;
                                card.avatar_fg = fg;
                            } else {
                                let init = ResolvedAvatar::initials_only(&val(m, "/sender"), &norm);
                                card.avatar_photo = slint::Image::default();
                                card.has_avatar_photo = false;
                                card.avatar_initials = init.initials.as_str().into();
                                card.avatar_bg = init.slint_bg();
                                card.avatar_fg = init.slint_fg();
                            }
                            after.set_row_data(i, card);
                        }
                    }
                }
            }
        }
        // 4. Patch Compose recipient chips and autocomplete suggestions in-place,
        // gating every chip on `recipient_chip_avatar_policy`.
        if ui.get_form() == "New message" {
            let patch_chip_model = |m: slint::ModelRc<RecipientChip>| {
                if let Some(chips) = m.as_any().downcast_ref::<VecModel<RecipientChip>>() {
                    for i in 0..chips.row_count() {
                        if let Some(mut chip) = chips.row_data(i) {
                            if avatar::normalize_email(chip.address.as_str()) == norm {
                                let allowed = self
                                    .recipient_chip_avatar_policy(
                                        chip.field_index.max(0) as usize,
                                        chip.address.as_str(),
                                    )
                                    .allows_photo();
                                if allowed {
                                    chip.avatar_photo = photo.clone();
                                    chip.has_avatar_photo = has_photo;
                                    chip.avatar_bg = bg;
                                    chip.avatar_fg = fg;
                                } else {
                                    let init = ResolvedAvatar::initials_only(
                                        chip.name.as_str(),
                                        chip.address.as_str(),
                                    );
                                    chip.avatar_photo = slint::Image::default();
                                    chip.has_avatar_photo = false;
                                    chip.avatar_bg = init.slint_bg();
                                    chip.avatar_fg = init.slint_fg();
                                }
                                chips.set_row_data(i, chip);
                            }
                        }
                    }
                }
            };
            patch_chip_model(ui.get_recipient_chips());
            patch_chip_model(ui.get_to_chips());
            patch_chip_model(ui.get_cc_chips());
            patch_chip_model(ui.get_bcc_chips());
            if let Some(sugs) = ui.get_autocomplete_items().as_any().downcast_ref::<VecModel<AutocompleteItem>>() {
                for i in 0..sugs.row_count() {
                    if let Some(mut sug) = sugs.row_data(i) {
                        if avatar::normalize_email(sug.address.as_str()) == norm {
                            let eligible = self
                                .autocomplete_candidates
                                .get(i)
                                .is_some_and(|(_, a, ok)| *ok && avatar::normalize_email(a) == norm);
                            let allowed = self.autocomplete_avatar_policy(sug.address.as_str(), eligible).allows_photo();
                            if allowed {
                                sug.avatar_photo = photo.clone();
                                sug.has_avatar_photo = has_photo;
                                sug.avatar_bg = bg;
                                sug.avatar_fg = fg;
                            } else {
                                let init = ResolvedAvatar::initials_only(sug.name.as_str(), sug.address.as_str());
                                sug.avatar_photo = slint::Image::default();
                                sug.has_avatar_photo = false;
                                sug.avatar_bg = init.slint_bg();
                                sug.avatar_fg = init.slint_fg();
                            }
                            sugs.set_row_data(i, sug);
                        }
                    }
                }
            }
        }
    }
    fn refresh_all_visible_avatars(&self, ui: &Desktop) {
        let acct = self.current().id.clone();
        if let Some(vec_model) = ui.get_rows().as_any().downcast_ref::<VecModel<Row>>() {
            for (idx, e) in self.entries.iter().enumerate() {
                if let Some((name, addr)) = self.entry_avatar_target(e) {
                    let pol = self.entry_avatar_policy(&acct, e);
                    let av = self.resolve_ui_avatar(&acct, &name, &addr, &pol);
                    if let Some(mut row) = vec_model.row_data(idx) {
                        row.avatar_photo = av.slint_image();
                        row.has_avatar_photo = av.photo.is_some();
                        row.avatar_initials = av.initials.as_str().into();
                        row.avatar_bg = av.slint_bg();
                        row.avatar_fg = av.slint_fg();
                        vec_model.set_row_data(idx, row);
                    }
                }
            }
        }
        if self.reading_avatar_account == acct && !self.reading_avatar_addr.is_empty() {
            let raw_addr = if self.reading_avatar_raw_addr.is_empty() {
                self.reading_avatar_addr.as_str()
            } else {
                self.reading_avatar_raw_addr.as_str()
            };
            let av = self.resolve_ui_avatar(
                &acct,
                &self.reading_avatar_name,
                raw_addr,
                &self.reading_avatar_policy,
            );
            ui.set_reading_avatar_photo(av.slint_image());
            ui.set_reading_has_avatar_photo(av.photo.is_some());
            ui.set_reading_avatar_initials(av.initials.as_str().into());
            ui.set_reading_avatar_bg(av.slint_bg());
            ui.set_reading_avatar_fg(av.slint_fg());
            ui.set_reading_avatar_label(self.reading_avatar_label(av.photo.is_some()).into());
        }
        // Also refresh ThreadCard avatars (before and after focus).
        let focus = ui.get_thread_focus();
        if focus >= 0 {
            let at = focus as usize;
            if let Some(before) = ui.get_thread_before().as_any().downcast_ref::<VecModel<ThreadItem>>() {
                for (i, m) in self.thread.iter().take(at).enumerate() {
                    let pol = self.thread_item_avatar_policy(&acct, m);
                    let av = self.resolve_ui_avatar(&acct, &val(m, "/sender"), &val(m, "/address"), &pol);
                    if let Some(mut card) = before.row_data(i) {
                        card.avatar_photo = av.slint_image();
                        card.has_avatar_photo = av.photo.is_some();
                        card.avatar_initials = av.initials.as_str().into();
                        card.avatar_bg = av.slint_bg();
                        card.avatar_fg = av.slint_fg();
                        before.set_row_data(i, card);
                    }
                }
            }
            if let Some(after) = ui.get_thread_after().as_any().downcast_ref::<VecModel<ThreadItem>>() {
                for (i, m) in self.thread.iter().skip(at + 1).enumerate() {
                    let pol = self.thread_item_avatar_policy(&acct, m);
                    let av = self.resolve_ui_avatar(&acct, &val(m, "/sender"), &val(m, "/address"), &pol);
                    if let Some(mut card) = after.row_data(i) {
                        card.avatar_photo = av.slint_image();
                        card.has_avatar_photo = av.photo.is_some();
                        card.avatar_initials = av.initials.as_str().into();
                        card.avatar_bg = av.slint_bg();
                        card.avatar_fg = av.slint_fg();
                        after.set_row_data(i, card);
                    }
                }
            }
        }
        if ui.get_form() == "New message" {
            self.refresh_recipient_chips(ui);
            if let Some(sugs) = ui.get_autocomplete_items().as_any().downcast_ref::<VecModel<AutocompleteItem>>() {
                for i in 0..sugs.row_count() {
                    if let Some(mut sug) = sugs.row_data(i) {
                        let eligible = self
                            .autocomplete_candidates
                            .get(i)
                            .is_some_and(|(_, _, ok)| *ok);
                        let pol = self.autocomplete_avatar_policy(sug.address.as_str(), eligible);
                        let av = self.resolve_ui_avatar(&acct, sug.name.as_str(), sug.address.as_str(), &pol);
                        sug.avatar_photo = av.slint_image();
                        sug.has_avatar_photo = av.photo.is_some();
                        sug.avatar_initials = av.initials.as_str().into();
                        sug.avatar_bg = av.slint_bg();
                        sug.avatar_fg = av.slint_fg();
                        sugs.set_row_data(i, sug);
                    }
                }
            }
        }
    }
    /// Parses completed addresses in `To` / `Cc` / `Bcc` into `RecipientChip`s with avatars,
    /// enforcing per-chip policies (prefilled Reply/Forward policies + blocked/junk denial).
    pub fn refresh_recipient_chips(&self, ui: &Desktop) {
        let acct = self.current().id.clone();
        let mut chips = Vec::new();
        let mut to_chips = Vec::new();
        let mut cc_chips = Vec::new();
        let mut bcc_chips = Vec::new();
        let mut to_fetch = Vec::new();
        for fi in 0..3 {
            let Some(f) = self.fields.get(fi) else { continue };
            for (name, addr) in parse_recipient_entries(f.value.as_str()) {
                let policy = self.recipient_chip_avatar_policy(fi, &addr);
                let av = self.resolve_ui_avatar(&acct, &name, &addr, &policy);
                to_fetch.push((name.clone(), addr.clone()));
                let chip = RecipientChip {
                    field_index: fi as i32,
                    name: name.into(),
                    address: addr.into(),
                    avatar_photo: av.slint_image(),
                    has_avatar_photo: av.photo.is_some(),
                    avatar_initials: av.initials.as_str().into(),
                    avatar_bg: av.slint_bg(),
                    avatar_fg: av.slint_fg(),
                };
                match fi {
                    0 => to_chips.push(chip.clone()),
                    1 => cc_chips.push(chip.clone()),
                    _ => bcc_chips.push(chip.clone()),
                }
                chips.push(chip);
            }
        }
        ui.set_recipient_chips(model(chips));
        ui.set_to_chips(model(to_chips));
        ui.set_cc_chips(model(cc_chips));
        ui.set_bcc_chips(model(bcc_chips));
        if !to_fetch.is_empty() {
            self.request_visible_avatars();
        }
    }
    /// Returns the active compose autocomplete query if `field_idx` is To/Cc/Bcc in `New message`.
    pub fn compose_autocomplete_query(&self, field_idx: usize, ui: &Desktop) -> Option<String> {
        if ui.get_form() != "New message" || field_idx >= 3 {
            return None;
        }
        let text = self.fields.get(field_idx)?.value.as_str();
        let tail = text.rsplit([',', ';']).next().unwrap_or("").trim();
        if tail.is_empty() || tail.contains('@') && tail.contains(' ') {
            return None;
        }
        Some(tail.to_owned())
    }
    /// Installs compose autocomplete suggestions with explicit per-candidate avatar eligibility.
    pub fn set_autocomplete_with_eligibility(
        &mut self,
        field: i32,
        items: Vec<(String, String, bool)>,
        ui: &Desktop,
    ) {
        if ui.get_form() != "New message" {
            self.autocomplete_field = -1;
            self.autocomplete_query.clear();
            self.autocomplete_stale = false;
            self.autocomplete_candidates.clear();
            ui.set_autocomplete_field(-1);
            ui.set_autocomplete_index(-1);
            ui.set_autocomplete_stale(false);
            ui.set_autocomplete_items(model(vec![]));
            return;
        }
        let acct = self.current().id.clone();
        self.autocomplete_field = if items.is_empty() { -1 } else { field };
        self.autocomplete_stale = false;
        self.autocomplete_query = if self.autocomplete_field >= 0 {
            self.compose_autocomplete_query(self.autocomplete_field as usize, ui)
                .unwrap_or_default()
        } else {
            String::new()
        };
        self.autocomplete_candidates = items.clone();
        let rows: Vec<AutocompleteItem> = items
            .iter()
            .map(|(name, addr, eligible)| {
                let pol = self.autocomplete_avatar_policy(addr, *eligible);
                let av = self.resolve_ui_avatar(&acct, name, addr, &pol);
                AutocompleteItem {
                    name: name.clone().into(),
                    address: addr.clone().into(),
                    avatar_photo: av.slint_image(),
                    has_avatar_photo: av.photo.is_some(),
                    avatar_initials: av.initials.as_str().into(),
                    avatar_bg: av.slint_bg(),
                    avatar_fg: av.slint_fg(),
                }
            })
            .collect();
        ui.set_autocomplete_field(self.autocomplete_field);
        ui.set_autocomplete_index(if self.autocomplete_field >= 0 { 0 } else { -1 });
        ui.set_autocomplete_stale(false);
        ui.set_autocomplete_items(model(rows));
        self.request_visible_avatars();
    }
    /// Marks open autocomplete rows as stale and clears the highlight immediately on a query
    /// change WITHOUT collapsing the inline list (avoiding layout jumps on every keystroke)
    /// until the debounced results for the new query arrive.
    pub fn clear_stale_autocomplete_for_query(&mut self, field_idx: usize, query: &str, ui: &Desktop) {
        if self.autocomplete_field == field_idx as i32 && !self.autocomplete_candidates.is_empty() {
            if self.autocomplete_query.to_lowercase() != query.to_lowercase() {
                self.autocomplete_stale = true;
                ui.set_autocomplete_index(-1);
                ui.set_autocomplete_stale(true);
            }
        } else if self.autocomplete_field >= 0 || ui.get_autocomplete_index() >= 0 {
            self.set_autocomplete(-1, vec![], ui);
        }
    }
    /// Shared production handler for `ui.on_change_field`: updates the field value, reconciles
    /// compose recipient chips, immediately clears stale autocomplete rows on query changes,
    /// dismisses autocomplete when editing non-recipient fields (`idx >= 3`), and returns
    /// `Some((account, query))` when an asynchronous autocomplete lookup should be submitted.
    pub fn handle_compose_field_change(
        &mut self,
        idx: usize,
        value: SharedString,
        ui: &Desktop,
    ) -> Option<(String, String)> {
        self.edit_field(idx, value, ui);
        if ui.get_form() != "New message" {
            return None;
        }
        if idx < 3 {
            self.note_compose_recipient_edited(idx);
            self.refresh_recipient_chips(ui);
            if let Some(q) = self.compose_autocomplete_query(idx, ui) {
                self.clear_stale_autocomplete_for_query(idx, &q, ui);
                Some((self.current().id.clone(), q))
            } else {
                self.set_autocomplete(-1, vec![], ui);
                None
            }
        } else {
            if self.autocomplete_field >= 0 || ui.get_autocomplete_index() >= 0 {
                self.set_autocomplete(-1, vec![], ui);
            }
            None
        }
    }
    /// Installs compose autocomplete suggestions with their avatars and queues photo fetches.
    pub fn set_autocomplete(&mut self, field: i32, items: Vec<(String, String)>, ui: &Desktop) {
        let with_elig = items.into_iter().map(|(n, a)| (n, a, true)).collect();
        self.set_autocomplete_with_eligibility(field, with_elig, ui);
    }
    /// Removes a recipient chip from compose field `field_idx` (`0=To, 1=Cc, 2=Bcc`).
    pub fn remove_recipient(&mut self, field_idx: usize, address: &str, ui: &Desktop) {
        if ui.get_form() != "New message" || field_idx >= 3 || field_idx >= self.fields.len() {
            return;
        }
        let target = avatar::normalize_email(address);
        let kept: Vec<String> = self.fields[field_idx]
            .value
            .as_str()
            .split([',', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .filter(|entry| {
                let (_, addr) = split_display_and_email(entry);
                avatar::normalize_email(&addr) != target
            })
            .map(str::to_owned)
            .collect();
        let next: SharedString = kept.join(", ").into();
        change_field(&mut self.fields, field_idx, next, ui.get_fields());
        ui.get_fields().set_row_data(field_idx, self.fields[field_idx].clone());
        self.note_compose_recipient_edited(field_idx);
        // Clear any open autocomplete suggestions so a stale click can never pop
        // a surviving recipient after a chip is removed.
        if self.autocomplete_field >= 0 {
            self.set_autocomplete(-1, vec![], ui);
        }
        self.refresh_recipient_chips(ui);
    }
    /// Validates and adds an alias email address to the open Aliases dialog.
    /// Returns `true` when the alias was added cleanly, or `false` after setting a status error.
    pub fn add_alias(&mut self, raw: &str, ui: &Desktop) -> bool {
        if ui.get_form() != "Aliases"
            || ui.get_busy()
            || self.alias_saving.contains_key(&self.settings_account)
        {
            return false;
        }
        let trimmed = raw.trim();
        if trimmed.is_empty() || !avatar::address_photo_eligible(trimmed) {
            ui.set_status(crate::i18n::tr("Enter a valid email address.").into());
            return false;
        }
        let Some(norm) = crate::junk::normalize_address(trimmed) else {
            ui.set_status(crate::i18n::tr("Enter a valid email address.").into());
            return false;
        };
        let norm_or_lower = |s: &str| {
            crate::junk::normalize_address(s).unwrap_or_else(|| avatar::normalize_email(s))
        };
        let (primary, in_provider) = self
            .accounts
            .iter()
            .find(|a| a.id == self.settings_account)
            .map(|a| {
                (
                    norm_or_lower(&a.email),
                    a.provider_aliases
                        .iter()
                        .any(|pa| norm_or_lower(pa) == norm),
                )
            })
            .unwrap_or_default();
        if !primary.is_empty() && norm == primary {
            ui.set_status(
                crate::i18n::tr("That is already the primary address for this account.").into(),
            );
            return false;
        }
        if in_provider
            || self
                .alias_edit
                .iter()
                .any(|a| norm_or_lower(a) == norm)
        {
            ui.set_status(crate::i18n::tr("That alias is already listed.").into());
            return false;
        }
        self.alias_edit.push(norm);
        ui.set_alias_chips(model(
            self.alias_edit.iter().map(|s| s.as_str().into()).collect(),
        ));
        ui.set_alias_input("".into());
        ui.set_status("".into());
        true
    }
    /// Removes an alias chip from the open Aliases dialog.
    pub fn remove_alias(&mut self, address: &str, ui: &Desktop) {
        if ui.get_form() != "Aliases"
            || ui.get_busy()
            || self.alias_saving.contains_key(&self.settings_account)
        {
            return;
        }
        let target = crate::junk::normalize_address(address)
            .unwrap_or_else(|| avatar::normalize_email(address));
        self.alias_edit.retain(|a| {
            crate::junk::normalize_address(a).unwrap_or_else(|| avatar::normalize_email(a))
                != target
        });
        ui.set_alias_chips(model(
            self.alias_edit.iter().map(|s| s.as_str().into()).collect(),
        ));
        ui.set_status("".into());
    }
    /// Records an in-flight `aliases` save for `account` so reopening Aliases before the worker
    /// completes shows the pending list and blocks overlapping saves.
    pub fn begin_alias_save(&mut self, account: &str, aliases: Vec<String>) {
        self.alias_saving.insert(account.to_owned(), aliases);
    }
    /// Clears in-flight `aliases` save ownership for `account` on both success and failure,
    /// updates the account's aliases/version monotonically, and unlocks a reopened Aliases dialog
    /// (`stale_form == true`). On failure, restores the list that was being saved so the user can
    /// retry without losing their edits.
    pub fn finish_alias_save(
        &mut self,
        account: &str,
        saved: Option<(&[String], u64)>,
        stale_form: bool,
        error: Option<&str>,
        ui: &Desktop,
    ) {
        let pending = self.alias_saving.remove(account);
        if let Some((aliases, version)) = saved {
            let seen = self.aliases_versions.entry(account.to_owned()).or_insert(0);
            if version >= *seen {
                *seen = version;
                if let Some(acc) = self.accounts.iter_mut().find(|a| a.id == account) {
                    acc.aliases = aliases.to_vec();
                    acc.aliases_version = version;
                }
            }
        }
        if stale_form && ui.get_form() == "Aliases" && self.settings_account == account {
            self.alias_edit = if saved.is_some() {
                self.accounts
                    .iter()
                    .find(|a| a.id == account)
                    .map(|a| a.aliases.clone())
                    .unwrap_or_default()
            } else {
                pending.unwrap_or_else(|| {
                    self.accounts
                        .iter()
                        .find(|a| a.id == account)
                        .map(|a| a.aliases.clone())
                        .unwrap_or_default()
                })
            };
            ui.set_alias_chips(model(
                self.alias_edit.iter().map(|s| s.as_str().into()).collect(),
            ));
            ui.set_busy(false);
            if let Some(err) = error {
                ui.set_status(crate::i18n::tr_str(err).into());
            } else {
                ui.set_status("".into());
            }
        }
    }
    /// Accepts a compose autocomplete suggestion into field `field_idx` (`0=To, 1=Cc, 2=Bcc`).
    /// Only replaces the trailing token when it matches the active query that produced the
    /// open suggestions, preventing stale autocomplete clicks from overwriting an existing recipient.
    pub fn pick_autocomplete(&mut self, field_idx: usize, address: &str, ui: &Desktop) {
        if ui.get_form() != "New message"
            || self.autocomplete_stale
            || field_idx >= 3
            || field_idx >= self.fields.len()
        {
            return;
        }
        if self.autocomplete_field != field_idx as i32 {
            self.set_autocomplete(-1, vec![], ui);
            return;
        }
        let current = self.fields[field_idx].value.to_string();
        let active_query = self.compose_autocomplete_query(field_idx, ui);
        if !self.autocomplete_query.is_empty() {
            let matches = active_query
                .as_deref()
                .is_some_and(|q| q.to_lowercase() == self.autocomplete_query.to_lowercase());
            if !matches {
                self.set_autocomplete(-1, vec![], ui);
                return;
            }
        }
        let mut parts: Vec<String> = current
            .split([',', ';'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .collect();
        let trailing_sep = current.trim_end().ends_with([',', ';']);
        if !trailing_sep {
            if !self.autocomplete_query.is_empty() {
                parts.pop();
            } else if parts
                .last()
                .is_some_and(|last| parse_recipient_entries(last).is_empty())
            {
                parts.pop();
            }
        }
        let target = avatar::normalize_email(address);
        let picked_ineligible = self.autocomplete_candidates.iter().any(|(_, a, eligible)| {
            avatar::normalize_email(a) == target && !*eligible
        });
        if picked_ineligible && !target.is_empty() {
            self.compose_ineligible_addresses.insert(target.clone());
        }
        if !parts.iter().any(|p| avatar::normalize_email(&split_display_and_email(p).1) == target) {
            parts.push(address.trim().to_owned());
        }
        let next: SharedString = parts.join(", ").into();
        change_field(&mut self.fields, field_idx, next, ui.get_fields());
        ui.get_fields().set_row_data(field_idx, self.fields[field_idx].clone());
        self.note_compose_recipient_edited(field_idx);
        self.set_autocomplete(-1, vec![], ui);
        self.refresh_recipient_chips(ui);
    }
    /// Captures `(form_version, contact_photo_gen)` when launching an async contact-photo pick,
    /// invalidating any earlier in-flight pick and disabling Save until the pick/decode finishes
    /// or is cancelled. Returns `None` while the Contact dialog is busy saving or not open.
    pub fn begin_contact_photo_pick(&mut self, ui: &Desktop) -> Option<(u64, u64)> {
        if ui.get_busy() || !ui.get_form_contact_photo() {
            return None;
        }
        self.contact_photo_gen = self.contact_photo_gen.wrapping_add(1);
        self.contact_photo_picking = true;
        ui.set_form_contact_photo_busy(true);
        Some((self.form_version, self.contact_photo_gen))
    }
    /// Clears pending photo-pick state when the user cancels the OS file picker,
    /// only if `(form_version, photo_gen)` is still the active pick (so Save never gets stuck).
    pub fn cancel_contact_photo_pick(
        &mut self,
        form_version: u64,
        photo_gen: u64,
        ui: &Desktop,
    ) {
        if self.form_version == form_version && self.contact_photo_gen == photo_gen {
            self.contact_photo_picking = false;
            ui.set_form_contact_photo_busy(false);
        }
    }
    /// Applies an async contact-photo decode completion only if the same Contact dialog and photo
    /// generation are still active (and not busy saving); drops stale success and error completions.
    pub fn finish_contact_photo_pick(
        &mut self,
        form_version: u64,
        photo_gen: u64,
        encoded: Option<String>,
        ui: &Desktop,
    ) -> bool {
        if self.form_version != form_version
            || self.contact_photo_gen != photo_gen
            || !ui.get_form_contact_photo()
            || ui.get_busy()
        {
            return false;
        }
        self.contact_photo_picking = false;
        ui.set_form_contact_photo_busy(false);
        match encoded {
            Some(b64) => self.set_contact_photo(Some(b64), ui),
            None => ui.set_status(
                crate::i18n::tr("Choose a JPEG or PNG photo up to 256 KB.").into(),
            ),
        }
        true
    }
    /// Stages or clears a local contact photo in the open Contact dialog.
    /// Ignored while Save is busy or when the Contact dialog is not open.
    pub fn set_contact_photo(&mut self, png_b64: Option<String>, ui: &Desktop) {
        if ui.get_busy() || !ui.get_form_contact_photo() {
            return;
        }
        self.contact_photo_gen = self.contact_photo_gen.wrapping_add(1);
        self.contact_photo_picking = false;
        ui.set_form_contact_photo_busy(false);
        match png_b64 {
            Some(b64) if !b64.is_empty() => {
                if let Ok(bytes) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, &b64) {
                    if let Ok(decoded) = avatar::decode_photo(&bytes) {
                        ui.set_contact_photo_preview(decoded.to_slint_image());
                        ui.set_contact_has_photo(true);
                        self.contact_photo_png = Some(b64);
                        return;
                    }
                }
                ui.set_status(
                    crate::i18n::tr("Choose a JPEG or PNG photo up to 256 KB.").into(),
                );
            }
            _ => {
                self.contact_photo_png = Some(String::new());
                ui.set_contact_has_photo(false);
                ui.set_contact_photo_preview(slint::Image::default());
            }
        }
    }
    /// A mail sync for `account` went to the background.
    pub fn sync_started(&mut self, account: &str, ui: &Desktop) {
        *self.syncing.entry(account.to_owned()).or_default() += 1;
        self.show_sync_state(ui);
    }
    /// A mail sync for `account` ended, well or not.
    /// `None` means the sync never ran because another one held the
    /// mailbox; that one's own result decides the note.
    pub fn sync_finished(&mut self, account: &str, ok: Option<bool>, ui: &Desktop) {
        if let Some(n) = self.syncing.get_mut(account) {
            *n = n.saturating_sub(1);
        }
        let Some(ok) = ok else {
            self.show_sync_state(ui);
            return;
        };
        let note = if ok {
            SyncNote::Synced(Local::now().format("%H:%M").to_string())
        } else {
            SyncNote::Failed
        };
        self.sync_note.insert(account.to_owned(), note);
        self.show_sync_state(ui);
    }
    /// The title bar says whether the shown mailbox is syncing and how its
    /// last sync went.
    pub fn show_sync_state(&self, ui: &Desktop) {
        if !self.connected() {
            ui.set_syncing(false);
            ui.set_sync_state(crate::i18n::tr("On this computer").into());
            return;
        }
        let id = &self.current().id;
        let busy = self.syncing.get(id).copied().unwrap_or(0) > 0;
        ui.set_syncing(busy);
        ui.set_sync_state(if busy {
            crate::i18n::tr("Syncing...").into()
        } else {
            match self.sync_note.get(id) {
                Some(SyncNote::Synced(at)) => crate::i18n::tr1("Synced {}", at).into(),
                Some(SyncNote::Failed) => crate::i18n::tr("Sync failed").into(),
                None => "".into(),
            }
        });
    }
    /// Whether a mail sync for `account` is already in the background.
    pub fn is_syncing(&self, account: &str) -> bool {
        self.syncing.get(account).copied().unwrap_or(0) > 0
    }
    fn connected(&self) -> bool {
        self.account < self.accounts.len()
    }
    /// Views that only make sense with a mailbox behind them.
    fn needs_mailbox(&self) -> bool {
        matches!(self.section.as_str(), "Mail" | "Drafts" | "Rules")
    }
    fn role(&self, role: &str) -> Option<String> {
        self.current()
            .folders
            .iter()
            .find(|f| f.2 == role)
            .map(|f| f.0.clone())
    }
    fn receiving_provider(&self) -> crate::pictures::ReceivingProvider {
        let acc = self.current();
        if acc.receiving_provider != crate::pictures::ReceivingProvider::Generic {
            return acc.receiving_provider;
        }
        crate::pictures::ReceivingProvider::from_account_config(&json!({
            "provider": acc.provider
        }))
    }
    fn folder_role_of(&self, folder: &str) -> &str {
        self.current()
            .folders
            .iter()
            .find(|f| f.0 == folder)
            .map(|f| f.2.as_str())
            .unwrap_or("")
    }
    fn folder_role_source_in(&self, acct: &str, folder: &str) -> crate::pictures::RoleSource {
        let acc = self
            .accounts
            .iter()
            .find(|a| a.id == acct)
            .unwrap_or_else(|| self.current());
        if let Some(&src) = acc.folder_role_sources.get(folder) {
            return src;
        }
        if acc.folders.iter().any(|f| f.0 == folder) {
            return crate::pictures::RoleSource::parse("", &acc.provider);
        }
        crate::pictures::RoleSource::NameInferred
    }
    fn selected_is_hard_junk(&self) -> bool {
        self.selected.is_object()
            && crate::pictures::record_is_hard_junk(
                &self.selected,
                self.folder_role_of(&val(&self.selected, "/folder")),
                self.receiving_provider(),
            )
    }
    /// Whether the folder shown is the account's Junk folder (or a junk subfolder).
    fn in_junk(&self) -> bool {
        if self.section != "Mail" || self.folder.is_empty() {
            return false;
        }
        self.role(crate::junk::ROLE).as_deref() == Some(self.folder.as_str())
            || crate::pictures::is_junk_folder(
                &self.folder,
                self.folder_role_of(&self.folder),
                self.receiving_provider(),
            )
    }
    /// Whether the current view is a virtual folder (`@star` or a Proton label)
    /// where `Block sender` cannot move messages from the view's folder.
    fn in_virtual_folder(&self) -> bool {
        is_virtual_folder(&self.folder, &self.current().folders)
    }
    /// Junk, Not junk, Block sender, Unblock sender and Never block sender on the picked
    /// list row; the sender is the one of the message the reading pane shows.
    fn junk_command(&self, action: &str) -> Result<Option<Value>> {
        let target = self.list_target().ok_or(crate::i18n::tr("Select an item first."))?;
        Ok(Some(match action {
            "Junk" => {
                let junk = self.role(crate::junk::ROLE).ok_or(crate::i18n::tr("This mailbox has no Junk folder."))?;
                if self.in_junk() {
                    return Err(crate::i18n::tr("This message is already in Junk.").into());
                }
                target.job(&self.folder, crate::junk::move_to(&junk, Some("junk")))
            }
            "Not junk" => {
                if !self.in_junk() && !self.selected_is_hard_junk() {
                    return Err(crate::i18n::tr("Not junk moves mail out of the Junk folder. Open Junk first.").into());
                }
                let inbox = self.role("inbox").ok_or(crate::i18n::tr("This mailbox has no inbox."))?;
                target.job(&self.folder, json!({"type":"move","value":inbox,"report":"notJunk"}))
            }
            _ => {
                if action == "Block sender" && self.in_virtual_folder() {
                    return Err(crate::i18n::tr("Block sender isn't available in Starred or label views (including All Mail). Open the message's folder first.").into());
                }
                let address = crate::junk::sender(&self.selected);
                if address.is_empty() {
                    return Err(crate::i18n::tr(crate::junk::NO_ADDRESS).into());
                }
                let list = match action {
                    "Block sender" => "blocked",
                    "Unblock sender" => "unblock",
                    _ => "safe",
                };
                json!({"op":"sender","body":{"address":address,"list":list,
                    "folder":self.folder,"messages":target.messages}})
            }
        }))
    }
    fn kind(&self) -> &str {
        match self.section.as_str() {
            "Drafts" => "drafts",
            "Tasks" => "tasks",
            "Calendar" => "calendar",
            "People" => "people",
            s => s,
        }
    }
    pub fn remember_move(&mut self, account: &str, folder: &str) {
        let folders = self.recent_moves.entry(account.to_owned()).or_default();
        folders.retain(|f| f != folder);
        folders.insert(0, folder.to_owned());
        folders.truncate(5);
    }
    fn destinations<'a>(&'a self, action: &str) -> Vec<&'a (String, String, String, bool)> {
        let account = self.current();
        if action == "Copy to" && !matches!(account.provider.as_str(), "outlook" | "imap") {
            return Vec::new();
        }
        account.folders.iter().filter(|f| crate::store::physical_folder(&f.2, f.3)
            && (action != "Sweep" || f.0 != self.folder)
            && (!(matches!(action, "Quick step" | "Sweep") || account.provider == "proton-native")
                || !matches!(f.2.as_str(), "sent" | "drafts"))).collect()
    }

    fn destination(&self, action: &str, name: &str) -> Result<String> {
        let mut choices = self.destinations(action).into_iter().filter(|f| f.1 == name);
        let folder = choices.next().ok_or(crate::i18n::tr("Choose an available folder."))?;
        if choices.next().is_some() { return Err(crate::i18n::tr("Choose a folder with a unique name.").into()); }
        Ok(folder.0.clone())
    }
    /// Resolves a dialog folder choice submitted via `choose_mapped`: matches the
    /// canonical folder ID directly when present (avoiding name collisions with
    /// translated system folder labels), falling back to unique name lookup.
    fn destination_id(&self, action: &str, picked: &str) -> Result<String> {
        if let Some(folder) = self.destinations(action).into_iter().find(|f| f.0 == picked) {
            return Ok(folder.0.clone());
        }
        self.destination(action, picked)
    }

    fn recent_folders(&self) -> Vec<&(String, String, String, bool)> {
        self.recent_moves.get(&self.current().id).into_iter().flatten()
            .filter(|id| *id != &self.folder)
            .filter_map(|id| self.destinations("Move").into_iter().find(|f| &f.0 == id))
            .take(3).collect()
    }
    fn purge_folder(&self) -> bool {
        if self.current().provider == "proton-native" { return matches!(self.folder.as_str(), "3" | "4"); }
        self.current().folders.iter().any(|f| f.0 == self.folder && matches!(f.2.as_str(), "trash" | "junk" | "spam"))
    }
    fn in_inbox(&self) -> bool {
        self.section == "Mail"
            && self.connected()
            && self.role("inbox").as_deref() == Some(self.folder.as_str())
    }
    fn active_tab(&self) -> Option<String> {
        (self.in_inbox() && self.focused_enabled).then(|| self.inbox_tab.clone())
    }
    /// Clears list rows, selection, reading pane, thread cards, and toolbar so
    /// switching tabs, views, or sections never leaves stale rows or actions on
    /// screen while the fresh `List` read is in flight.
    fn clear_list_view(&mut self, ui: &Desktop) {
        ui.set_flyout(ModelRc::default());
        self.page = 0;
        self.cursors.clear();
        self.loading.detail_settled();
        self.loading.shown.clear();
        self.entries.clear();
        self.clear_detail(ui);
        self.bimi_shown.borrow_mut().clear();
        self.bimi_row_digests.borrow_mut().clear();
        self.expanded.clear();
        self.row_id.clear();
        self.row_child = false;
        self.row_model = None;
        ui.set_rows(model(vec![]));
        ui.set_picked(-1);
    }
    /// View: Focused Inbox on or off.
    pub fn toggle_focused(&mut self, on: bool, ui: &Desktop) -> Result<()> {
        self.focused_enabled = on;
        ui.set_focused_enabled(on);
        if self.section == "Mail" {
            self.clear_list_view(ui);
            self.refresh(ui)?;
        }
        Ok(())
    }
    /// Switches between Focused and Other tabs on the Inbox.
    pub fn select_inbox_tab(&mut self, tab: &str, ui: &Desktop) -> Result<()> {
        let Some(tab) = crate::focused::normalize(tab) else {
            return Ok(());
        };
        if self.inbox_tab == tab {
            return Ok(());
        }
        self.inbox_tab = tab.to_owned();
        ui.set_inbox_tab(tab.into());
        self.clear_list_view(ui);
        self.refresh(ui)
    }
    pub fn switch_account(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        if i >= self.accounts.len() {
            return Ok(());
        }
        self.account = i;
        self.folder = self.role("inbox").unwrap_or_default();
        self.navigate("Mail", ui)
    }
    pub fn navigate(&mut self, section: &str, ui: &Desktop) -> Result<()> {
        self.view_version += 1;
        self.section = section.into();
        self.clear_list_view(ui);
        ui.set_search("".into());
        ui.set_status("".into());
        ui.set_cat_menu_open(false);
        ui.set_reading_chips(model(vec![]));
        self.clear_calendar(ui);
        if section == "Calendar" {
            self.cal_scroll_needed = true;
            if self.cal_view == CalendarView::WorkWeek {
                self.day = calendar::snap_work_week(self.day);
                self.anchor = calendar::snap_work_week(self.anchor);
            }
            self.mini_picker_open = false;
            self.mini_anchor = calendar::first_of_month(self.anchor);
            self.mini_picker_year = self.mini_anchor.year();
        }
        self.refresh(ui)
    }
    fn clear_calendar(&mut self, ui: &Desktop) {
        self.month = None;
        self.cal_range = None;
        self.cal_range_view = None;
        self.pending_cal_selection = None;
        self.mini_picker_open = false;
        ui.set_mini_picker_open(false);
        ui.set_cal_sources(model(vec![]));
        ui.set_cal_days(model(vec![]));
        ui.set_cal_bars(model(vec![]));
        ui.set_cal_cols(model(vec![]));
        ui.set_cal_allday(model(vec![]));
        ui.set_cal_allday_lanes(0);
        ui.set_cal_blocks(model(vec![]));
        ui.set_cal_now_col(-1);
        ui.set_cal_agenda_rows(model(vec![]));
        ui.set_mini_days(model(vec![]));
        ui.set_cal_picked("".into());
        ui.set_agenda(model(vec![]));
        ui.set_agenda_picked(-1);
        ui.set_cal_detail("".into());
        ui.set_cal_chips(model(vec![]));
        ui.set_cal_invite(false);
        ui.set_cal_can_categorize(false);
        ui.set_cal_sync_note("".into());
        ui.set_cal_empty_agenda(crate::i18n::tr("No events scheduled.").into());
    }
    /// Clears the loaded calendar range and view models during in-calendar
    /// navigation or view changes so stale slots/events can never be clicked
    /// while the fresh range is loading, while keeping the mini-month current.
    fn invalidate_calendar_range(&mut self, ui: &Desktop) {
        self.month = None;
        self.cal_range = None;
        self.cal_range_view = None;
        self.pending_cal_selection = None;
        self.selected_id.clear();
        self.selected = Value::Null;
        ui.set_cal_days(model(vec![]));
        ui.set_cal_bars(model(vec![]));
        ui.set_cal_cols(model(vec![]));
        ui.set_cal_allday(model(vec![]));
        ui.set_cal_allday_lanes(0);
        ui.set_cal_blocks(model(vec![]));
        ui.set_cal_now_col(-1);
        ui.set_cal_agenda_rows(model(vec![]));
        ui.set_cal_picked("".into());
        ui.set_agenda(model(vec![]));
        ui.set_agenda_picked(-1);
        ui.set_cal_detail("".into());
        ui.set_cal_chips(model(vec![]));
        ui.set_cal_invite(false);
        ui.set_cal_can_categorize(false);
        ui.set_cat_menu_open(false);
        sync_tools(ui, &["New event"]);
        self.redraw_mini_days(ui);
    }
    /// Whether `self.cal_range` matches the currently requested calendar view
    /// and visible `[start, end)` range.
    fn cal_range_matches(&self) -> bool {
        let Some(r) = &self.cal_range else { return false };
        let (want_start, want_end) = self.cal_view.visible_range(self.anchor, self.agenda_days);
        self.section == "Calendar"
            && self.cal_range_view == Some(self.cal_view)
            && r.start == want_start
            && r.end == want_end
    }
    /// Immediately redraws the 42-day mini-month grid for `self.mini_anchor`.
    fn redraw_mini_days(&self, ui: &Desktop) {
        let today = Local::now().date_naive();
        let (hi_start, hi_end) = self.cal_view.highlight_range(self.anchor, self.agenda_days);
        let empty = std::collections::BTreeSet::new();
        let dots = self
            .cal_range
            .as_ref()
            .map(|r| &r.mini_event_days)
            .unwrap_or(&empty);
        let mini_cells = calendar::mini_month_days(
            self.mini_anchor,
            self.day,
            today,
            hi_start,
            hi_end,
            dots,
        );
        self.refresh_mini_picker_ui(ui);
        ui.set_mini_days(model(
            mini_cells
                .into_iter()
                .map(|d| MiniDay {
                    label: d.date.day().to_string().into(),
                    date_label: crate::i18n::format_dmy(d.date).into(),
                    in_month: d.in_month,
                    today: d.today,
                    selected: d.selected,
                    in_range: d.in_range,
                    has_events: d.has_events,
                })
                .collect(),
        ));
    }
    fn update_calendar_banners(&self, ui: &Desktop) {
        let today = Local::now().date_naive();
        let title = self.cal_view.title(self.anchor, self.agenda_days);
        let query = ui.get_search();
        let q = query.trim();
        let empty_text = if !q.is_empty() {
            crate::i18n::tr2("No events matching \"{}\" in {}.", &q, &title)
        } else if self.anchor == today {
            crate::i18n::tr_n(
                "No events scheduled in the next {} day.",
                "No events scheduled in the next {} days.",
                self.agenda_days as i64,
            )
        } else {
            crate::i18n::tr1("No events scheduled for {}.", &title)
        };
        ui.set_cal_empty_agenda(empty_text.into());
        let note = if self.connected() && self.current().provider == "outlook" {
            let (hi_start, hi_end) = self.cal_view.highlight_range(self.anchor, self.agenda_days);
            calendar::sync_window_note(today, hi_start, hi_end).unwrap_or_default()
        } else {
            String::new()
        };
        ui.set_cal_sync_note(note.into());
    }
    fn sidebar(&self) -> Vec<(String, String, String)> {
        let mut folders: Vec<_> = self.current().folders.iter().map(|f| (f.0.clone(), f.1.clone(), f.2.clone())).collect();
        if !folders.iter().any(|f| f.2 == "starred") {
            folders.insert(
                1.min(folders.len()),
                ("@star".into(), "Starred".into(), "starred".into()),
            );
        }
        // Local compose drafts are distinct from a provider's mail folder of the same name.
        for f in &mut folders {
            if f.2 == "drafts" {
                f.1 = "Server drafts".into();
            }
        }
        folders.insert(
            2.min(folders.len()),
            ("@draft".into(), "Drafts".into(), "draft".into()),
        );
        folders.push(("@scheduled".into(),"Scheduled".into(),"draft".into()));
        if !folders.iter().any(|f|f.1.eq_ignore_ascii_case("Snoozed") || (self.current().provider=="proton" && f.1.eq_ignore_ascii_case("Folders/Snoozed"))){
            folders.push(("@snoozed".into(),"Snoozed".into(),String::new()));
        }
        // Servers list folders in their own order (Outlook's is alphabetical).
        // Show the standard folders first, in Outlook's order, then the rest
        // as the server gave them, so a folder's subfolders stay together.
        let rank = |f: &(String, String, String)| match f.2.as_str() {
            "inbox" => 0,
            "starred" => 1,
            "draft" if f.0 == "@draft" => 2,
            "drafts" => 3,
            "sent" => 4,
            "draft" => 5,
            _ if f.0 == "@snoozed"
                || f.1.eq_ignore_ascii_case("Snoozed")
                || (self.current().provider == "proton" && f.1.eq_ignore_ascii_case("Folders/Snoozed")) => 6,
            "archive" => 7,
            "junk" | "spam" => 8,
            "trash" => 9,
            "label" => 11,
            _ => 10,
        };
        folders.sort_by_key(rank);
        folders
    }
    pub fn pick_folder(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        if let Some(f) = self.sidebar().get(i) {
            self.folder = f.0.clone();
            self.navigate(
                if matches!(self.folder.as_str(), "@draft" | "@scheduled") {
                    "Drafts"
                } else {
                    "Mail"
                },
                ui,
            )?;
        }
        Ok(())
    }
    pub fn search(&mut self, ui: &Desktop) -> Result<()> {
        self.page = 0;
        self.cursors.clear();
        if self.section == "Calendar" {
            self.invalidate_calendar_range(ui);
        }
        self.refresh(ui)
    }
    fn show_account_names(&self, ui: &Desktop) {
        let names = ui.get_account_names();
        let expected: Vec<SharedString> = self
            .accounts
            .iter()
            .map(|a| crate::bidi::safe_address(&a.email).into())
            .collect();
        if !names.iter().eq(expected.iter().cloned()) {
            ui.set_account_names(model(expected));
        }
        let unverified = ui.get_account_sent_unverified();
        let expected_unverified: Vec<bool> = self
            .accounts
            .iter()
            .map(Account::has_unverified_sent_role)
            .collect();
        if !unverified.iter().eq(expected_unverified.iter().copied()) {
            ui.set_account_sent_unverified(model(expected_unverified));
        }
    }

    pub fn refresh(&mut self, ui: &Desktop) -> Result<()> {
        ui.set_profile_loaded(true);
        let acc = self.current();
        ui.set_account_name(crate::bidi::safe_address(&acc.email).into());
        ui.set_account_provider(provider_label(&acc.provider).into());
        ui.set_has_account(self.connected());
        self.show_sync_state(ui);
        ui.set_show_folders(self.connected() && matches!(self.section.as_str(), "Mail" | "Drafts"));
        self.show_account_names(ui);
        let folders = self.sidebar();
        let nav = folders.iter().map(|f| Nav {
            name: crate::i18n::format_folder_name(&f.0, &f.1, &f.2).into(),
            icon_index: match f.2.as_str() {
                "inbox" => 0,
                "starred" => 1,
                "sent" => 2,
                "draft" | "drafts" => 3,
                "trash" => 5,
                _ => 4,
            },
        });
        if !ui.get_folders().iter().eq(nav.clone()) {
            ui.set_folders(model(nav.collect()));
        }
        ui.set_mode(self.section.clone().into());
        self.show_auto_replies(ui);
        let mail = self.section == "Mail";
        let folder = folders.iter().find(|f| f.0 == self.folder);
        let in_inbox = self.in_inbox();
        ui.set_is_inbox(in_inbox);
        ui.set_focused_enabled(self.focused_enabled);
        ui.set_inbox_tab(self.inbox_tab.clone().into());
        if !in_inbox || !self.focused_enabled {
            ui.set_focused_unread(0);
            ui.set_other_unread(0);
        }
        ui.set_heading(
            if mail || self.folder == "@scheduled" && self.section == "Drafts" {
                folder
                    .map(|f| crate::i18n::format_folder_name(&f.0, &f.1, &f.2))
                    .unwrap_or_else(|| crate::i18n::tr("Inbox").to_owned())
            } else {
                crate::i18n::tr_str(&self.section)
            }
            .into(),
        );
        let query = ui.get_search();
        // The filter row shows what the query asks for.
        let shown = crate::search::shown(&query, Local::now().date_naive());
        ui.set_filter_unread(shown.unread);
        ui.set_filter_flagged(shown.flagged);
        ui.set_filter_attachment(shown.attachment);
        ui.set_filter_date(shown.date.into());
        if self.section == "Calendar" {
            ui.set_cal_view(self.cal_view.as_str().into());
            ui.set_cal_title(self.cal_view.title(self.anchor, self.agenda_days).into());
            ui.set_cal_agenda_days(self.agenda_days as i32);
            ui.set_cal_account(if self.connected() {
                format!(
                    "{} · {}",
                    crate::bidi::safe_address(&acc.email),
                    provider_label(&acc.provider)
                )
            } else {
                crate::i18n::tr("On this computer").into()
            }.into());
            self.refresh_mini_picker_ui(ui);
            self.update_calendar_banners(ui);
            let (start, end) = self.cal_view.visible_range(self.anchor, self.agenda_days);
            let view = format!(
                "Calendar\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{}\u{1}{query}",
                acc.id,
                self.cal_view.as_str(),
                self.anchor,
                start,
                end,
                self.mini_anchor
            );
            let token = self.reader.request(crate::reader::Query::CalendarRange {
                account: acc.id.clone(),
                view: self.cal_view,
                anchor: self.anchor,
                start,
                end,
                mini_anchor: self.mini_anchor,
                query: query.to_string(),
            });
            self.loading.list_asked(token, view);
            return Ok(());
        }
        // Without a mailbox, still read the account list: it supersedes any
        // outstanding read and notices a mailbox connected from this view.
        let disconnected = self.needs_mailbox() && !self.connected();
        let all_folders = mail && ui.get_search_scope() == "All folders";
        // What the rows list: actions on rows wait while a list of anything
        // else is on its way (a new query, scope, folder, page or expanded
        // conversation).
        // Search spans both Inbox tabs. Clearing it restores the selected tab.
        let tab = if query.trim().is_empty() { self.active_tab() } else { None };
        let base = format!(
            "{}\u{1}{}\u{1}{}\u{1}{query}\u{1}{all_folders}\u{1}{}\u{1}{disconnected}\u{1}{tab:?}",
            self.section, acc.id, self.folder, self.conversations
        );
        let account = acc.id.clone();
        let label = folder.is_some_and(|f| f.2 == "label");
        let proton_view = acc.provider == "proton-native"
            && matches!(self.folder.as_str(), "5" | "10" | "7" | "8");
        if base != self.cursor_view {
            // Another view (a new query, scope, filter, folder or account)
            // starts on its first page: its pages start elsewhere, and a
            // page number of the view before could pass all its results.
            // This holds however the read is asked for, such as a refresh
            // that takes up a search edit before its pause in typing ends.
            self.page = 0;
            self.cursors.clear();
            self.cursor_view = base.clone();
        }
        let view = format!("{base}\u{1}{}\u{1}{}", self.page, self.expanded);
        let job = crate::reader::Query::List {
            account,
            kind: if disconnected { "none".into() } else { self.kind().to_owned() },
            folder: self.folder.clone(),
            query: query.to_string(),
            page: self.page,
            label,
            // Proton's All Mail and Starred are secondary views of the same
            // message, so they share the single-message indexes.
            conversations: self.conversations && mail && !proton_view,
            expanded: self.expanded.clone(),
            tab,
            inbox_folder: (in_inbox && self.focused_enabled).then(|| self.folder.clone()),
            all_folders,
            after: if self.page > 0 { self.cursors.get(self.page).cloned().flatten() } else { None },
        };
        let token = self.reader.request(job);
        self.loading.list_asked(token, view);
        Ok(())
    }
    /// Installs a fresh account list. Returns true when the shown mailbox changed,
    /// in which case the caller must discard its result and re-read.
    fn set_accounts(&mut self, mut accounts: Vec<Account>, local: Vec<Category>, ui: &Desktop) -> bool {
        let aid = self.current().id.clone();
        let had = self.connected();
        let old_categories = self.current().categories.clone();
        let removed_ids: Vec<String> = self
            .accounts
            .iter()
            .filter(|old| !accounts.iter().any(|n| n.id == old.id))
            .map(|old| old.id.clone())
            .collect();
        preserve_newer_junk(&mut accounts, &self.accounts, &mut self.junk_versions);
        preserve_newer_aliases(&mut accounts, &self.accounts, &mut self.aliases_versions);
        self.local.categories = local;
        self.accounts = accounts;
        for gone in removed_ids {
            self.purge_account_avatars(&gone);
        }
        self.account = self.accounts.iter().position(|a| a.id == aid).unwrap_or(0);
        if self.current().id != aid && ui.get_cat_manage_open() {
            self.close_category_dialog(ui);
        }
        self.show_auto_replies(ui);
        if self.current().id != aid || self.current().categories != old_categories {
            self.sync_category_ui(ui);
        }
        self.show_account_names(ui);
        if self.folder=="@snoozed" && self.current().id==aid {
            if let Some(f)=self.current().folders.iter().find(|f|f.1.eq_ignore_ascii_case("Snoozed") || (self.current().provider=="proton" && f.1.eq_ignore_ascii_case("Folders/Snoozed"))) {
                self.folder=f.0.clone();
                return true;
            }
        }
        if had != self.connected() || self.current().id != aid {
            // The shown mailbox was added or removed: redraw chrome for the new one.
            if self.folder.is_empty() || !self.current().folders.iter().any(|f| f.0 == self.folder) {
                self.folder = self.role("inbox").unwrap_or_default();
            }
            let acc = self.current();
            ui.set_account_name(crate::bidi::safe_address(&acc.email).into());
            ui.set_account_provider(provider_label(&acc.provider).into());
            ui.set_has_account(self.connected());
            ui.set_show_folders(self.connected() && matches!(self.section.as_str(), "Mail" | "Drafts"));
            self.prune_bimi_shown();
            self.revalidate_detail_bimi(ui);
            return true;
        }
        self.revalidate_detail_bimi(ui);
        false
    }
    pub fn present_month(
        &mut self,
        generation: u64,
        account: &str,
        month: Month,
        accounts: Vec<Account>,
        local: Vec<Category>,
        ui: &Desktop,
    ) -> Result<()> {
        if self.loading.list_is_stale(generation) {
            return Ok(());
        }
        if self.set_accounts(accounts, local, ui) {
            self.clear_calendar(ui);
            return self.refresh(ui);
        }
        if self.section != "Calendar" || account != self.current().id || month.anchor != self.anchor {
            return Ok(());
        }
        if !self.loading.list_done(generation) {
            return Ok(());
        }
        self.loading.detail_settled();
        ui.set_search_error("".into());
        if let Some(id) = self.pending_cal_selection.take() {
            self.selected_id = id;
        }
        let start = month.days.first().map_or(calendar::grid_start(month.anchor), |d| d.date);
        let end = start + chrono::Duration::days(month.days.len() as i64);
        let mini_event_days = month.days.iter().filter(|d| !d.events.is_empty()).map(|d| d.date).collect();
        self.cal_range_view = Some(CalendarView::Month);
        self.cal_range = Some(CalendarRange {
            start,
            end,
            days: month.days.clone(),
            calendars: month.calendars.clone(),
            mini_anchor: self.mini_anchor,
            mini_event_days,
        });
        self.month = Some(month);
        self.draw_calendar(ui);
        self.show_day(ui);
        Ok(())
    }
    #[allow(clippy::too_many_arguments)]
    pub fn present_calendar(
        &mut self,
        generation: u64,
        account: &str,
        view: CalendarView,
        anchor: NaiveDate,
        range: CalendarRange,
        accounts: Vec<Account>,
        local: Vec<Category>,
        ui: &Desktop,
    ) -> Result<()> {
        if self.loading.list_is_stale(generation) {
            return Ok(());
        }
        if self.set_accounts(accounts, local, ui) {
            self.clear_calendar(ui);
            return self.refresh(ui);
        }
        let (want_start, want_end) = self.cal_view.visible_range(self.anchor, self.agenda_days);
        if self.section != "Calendar"
            || account != self.current().id
            || view != self.cal_view
            || anchor != self.anchor
            || range.start != want_start
            || range.end != want_end
            || range.mini_anchor != self.mini_anchor
        {
            return Ok(());
        }
        if !self.loading.list_done(generation) {
            return Ok(());
        }
        self.loading.detail_settled();
        ui.set_search_error("".into());
        if let Some(id) = self.pending_cal_selection.take() {
            self.selected_id = id;
        }
        self.month = (view == CalendarView::Month).then(|| range.to_month(anchor));
        self.cal_range_view = Some(view);
        self.cal_range = Some(range);
        self.draw_calendar(ui);
        self.show_day(ui);
        Ok(())
    }
    /// Redraws the picker after a background refresh, keeping a year the user is still typing.
    fn refresh_mini_picker_ui(&self, ui: &Desktop) {
        self.show_mini_picker(ui, self.mini_picker_open && ui.get_mini_picker_open());
    }
    fn sync_mini_picker_ui(&self, ui: &Desktop) {
        self.show_mini_picker(ui, false);
    }
    fn show_mini_picker(&self, ui: &Desktop, keep_draft: bool) {
        ui.set_mini_title(crate::i18n::format_month_year(self.mini_anchor).into());
        ui.set_mini_picker_open(self.mini_picker_open);
        if !keep_draft {
            ui.set_mini_picker_year(self.mini_picker_year.to_string().into());
        }
        ui.set_mini_active_month(if self.mini_picker_year == self.mini_anchor.year() {
            self.mini_anchor.month() as i32
        } else {
            0
        });
    }
    /// Updates the current-time ("now") indicator line on Day / Work week / Week views.
    pub fn update_now_line(&self, ui: &Desktop) {
        if self.section != "Calendar" || !self.cal_view.is_time_grid() {
            ui.set_cal_now_col(-1);
            return;
        }
        let Some(range) = &self.cal_range else {
            ui.set_cal_now_col(-1);
            return;
        };
        let now = Local::now();
        let today = now.date_naive();
        let col = range.days.iter().position(|d| d.date == today);
        ui.set_cal_now_col(col.map_or(-1, |i| i as i32));
        ui.set_cal_now_mins((now.hour() * 60 + now.minute()) as i32);
    }
    fn draw_calendar(&mut self, ui: &Desktop) {
        let Some(range) = &self.cal_range else { return };
        let today = Local::now().date_naive();
        let master = self.current().categories.clone();
        ui.set_cal_view(self.cal_view.as_str().into());
        ui.set_cal_title(self.cal_view.title(self.anchor, self.agenda_days).into());
        ui.set_cal_agenda_days(self.agenda_days as i32);
        self.update_calendar_banners(ui);

        // Calendars visibility list in the left sidebar.
        let names = calendar::labels(&range.calendars);
        ui.set_cal_sources(model(
            range
                .calendars
                .iter()
                .zip(names)
                .map(|(c, name)| {
                    let (tint, tinted) = source_tint(&range.calendars, &c.id);
                    CalSource { id: c.id.clone().into(), name: name.into(), tint, tinted, shown: c.shown }
                })
                .collect(),
        ));

        // Mini-month calendar grid (42 days) with visible range highlight & event dots.
        self.redraw_mini_days(ui);

        let Some(range) = &self.cal_range else { return };
        match self.cal_view {
            CalendarView::Month => {
                let month = range.to_month(self.anchor);
                let (bars, more) = calendar::layout(&month);
                ui.set_cal_days(model(
                    month
                        .days
                        .iter()
                        .enumerate()
                        .zip(more)
                        .map(|((idx, d), more)| {
                            let hijri = if self.hijri_dates {
                                crate::hijri::format_cell(d.date, idx == 0)
                            } else {
                                String::new()
                            };
                            let mut date_label = crate::i18n::format_accessible_date(d.date);
                            if self.hijri_dates {
                                let hl = crate::hijri::format_long(d.date);
                                if !hl.is_empty() {
                                    date_label = format!("{date_label} ({hl})");
                                }
                            }
                            CalDay {
                                label: d.date.day().to_string().into(),
                                hijri: hijri.into(),
                                date_label: date_label.into(),
                                in_month: d.date.month() == month.anchor.month(),
                                today: d.date == today,
                                selected: d.date == self.day,
                                more: more as i32,
                            }
                        })
                        .collect(),
                ));
                ui.set_cal_bars(model(
                    bars.into_iter()
                        .map(|b| {
                            let (tint, tinted) = event_tint(&range.calendars, &master, &b.calendar, &b.categories);
                            CalBar {
                                tint,
                                tinted,
                                id: b.id.into(),
                                text: b.text.into(),
                                week: b.week as i32,
                                col: b.col as i32,
                                span: b.span as i32,
                                lane: b.lane as i32,
                                starts: b.starts,
                                ends: b.ends,
                            }
                        })
                        .collect(),
                ));
                ui.set_cal_cols(model(vec![]));
                ui.set_cal_allday(model(vec![]));
                ui.set_cal_allday_lanes(0);
                ui.set_cal_blocks(model(vec![]));
                ui.set_cal_now_col(-1);
                ui.set_cal_agenda_rows(model(vec![]));
            }
            CalendarView::Day | CalendarView::WorkWeek | CalendarView::Week => {
                ui.set_cal_days(model(vec![]));
                ui.set_cal_bars(model(vec![]));
                ui.set_cal_agenda_rows(model(vec![]));
                ui.set_cal_cols(model(
                    range
                        .days
                        .iter()
                        .enumerate()
                        .map(|(idx, d)| {
                            let hijri = if self.hijri_dates {
                                crate::hijri::format_cell(d.date, idx == 0)
                            } else {
                                String::new()
                            };
                            let mut date_label = crate::i18n::format_accessible_date(d.date);
                            if self.hijri_dates {
                                let hl = crate::hijri::format_long(d.date);
                                if !hl.is_empty() {
                                    date_label = format!("{date_label} ({hl})");
                                }
                            }
                            CalCol {
                                label: crate::i18n::weekday_short(d.date.weekday()).into(),
                                sublabel: d.date.day().to_string().into(),
                                hijri: hijri.into(),
                                date_label: date_label.into(),
                                today: d.date == today,
                                selected: d.date == self.day,
                            }
                        })
                        .collect(),
                ));
                let layout = calendar::time_grid_layout(&range.days);
                ui.set_cal_allday_lanes(layout.all_day_lanes as i32);
                ui.set_cal_allday(model(
                    layout
                        .all_day
                        .into_iter()
                        .map(|b| {
                            let (tint, tinted) = event_tint(&range.calendars, &master, &b.calendar, &b.categories);
                            CalAllDay {
                                id: b.id.into(),
                                date: b.date.format("%Y-%m-%d").to_string().into(),
                                text: b.text.into(),
                                col: b.col as i32,
                                span: b.span as i32,
                                lane: b.lane as i32,
                                starts: b.starts,
                                ends: b.ends,
                                tint,
                                tinted,
                            }
                        })
                        .collect(),
                ));
                ui.set_cal_blocks(model(
                    layout
                        .blocks
                        .into_iter()
                        .map(|b| {
                            let (tint, tinted) = event_tint(&range.calendars, &master, &b.calendar, &b.categories);
                            CalBlock {
                                id: b.id.into(),
                                date: b.date.format("%Y-%m-%d").to_string().into(),
                                title: b.title.into(),
                                time: b.time.into(),
                                place: b.location.into(),
                                day_col: b.day_col as i32,
                                start_min: b.start_min,
                                end_min: b.end_min,
                                col: b.col as i32,
                                cols: b.cols as i32,
                                span: b.span as i32,
                                tint,
                                tinted,
                            }
                        })
                        .collect(),
                ));
                let today_visible = range.days.iter().any(|d| d.date == today);
                self.update_now_line(ui);
                if self.cal_scroll_needed {
                    self.cal_scroll_needed = false;
                    let now_hour = Local::now().hour();
                    let target_hour = if today_visible && (8..20).contains(&now_hour) {
                        now_hour.saturating_sub(1).clamp(7, 18)
                    } else {
                        8
                    };
                    ui.set_cal_scroll_y((target_hour * 52) as f32);
                    ui.set_cal_scroll_rev(ui.get_cal_scroll_rev().wrapping_add(1));
                }
            }
            CalendarView::Agenda => {
                ui.set_cal_days(model(vec![]));
                ui.set_cal_bars(model(vec![]));
                ui.set_cal_cols(model(vec![]));
                ui.set_cal_allday(model(vec![]));
                ui.set_cal_allday_lanes(0);
                ui.set_cal_blocks(model(vec![]));
                ui.set_cal_now_col(-1);
                let groups = calendar::agenda_groups(range, today);
                let mut rows = vec![];
                for g in groups {
                    let date_iso = g.date.format("%Y-%m-%d").to_string();
                    let date_label = g.header.clone();
                    rows.push(AgendaRow {
                        is_header: true,
                        header: g.header.into(),
                        is_today: g.is_today,
                        id: "".into(),
                        date: date_iso.clone().into(),
                        date_label: date_label.clone().into(),
                        time: "".into(),
                        title: "".into(),
                        place: "".into(),
                        tint: slint::Color::default(),
                        tinted: false,
                    });
                    for e in g.events {
                        let (tint, tinted) = event_tint(&range.calendars, &master, &e.calendar, &e.categories);
                        rows.push(AgendaRow {
                            is_header: false,
                            header: "".into(),
                            is_today: g.is_today,
                            id: e.id.clone().into(),
                            date: date_iso.clone().into(),
                            date_label: date_label.clone().into(),
                            time: calendar::time_label(&e, g.date).into(),
                            title: if e.subject.is_empty() {
                                crate::i18n::tr("(No title)").into()
                            } else {
                                e.subject.clone().into()
                            },
                            place: e.location.clone().into(),
                            tint,
                            tinted,
                        });
                    }
                }
                ui.set_cal_agenda_rows(model(rows));
            }
        }
    }
    fn show_day(&mut self, ui: &Desktop) {
        let day = self.day;
        let master = self.current().categories.clone();
        let (events, calendars) = match &self.cal_range {
            Some(r) => (
                r.day(day).map(|d| d.events.clone()).unwrap_or_default(),
                r.calendars.clone(),
            ),
            None => match &self.month {
                Some(m) => (
                    m.day(day).map(|d| d.events.clone()).unwrap_or_default(),
                    m.calendars.clone(),
                ),
                None => (vec![], vec![]),
            },
        };
        ui.set_agenda_title(crate::i18n::format_weekday_month_day(day).into());
        let tints: Vec<(slint::Color, bool)> = events
            .iter()
            .map(|e| event_tint(&calendars, &master, &e.calendar, &e.categories))
            .collect();
        ui.set_agenda(model(
            events
                .iter()
                .zip(tints)
                .map(|(e, (tint, tinted))| Agenda {
                    tint,
                    tinted,
                    time: calendar::time_label(e, day).into(),
                    title: if e.subject.is_empty() { crate::i18n::tr("(No title)").into() } else { e.subject.clone().into() },
                    place: e.location.clone().into(),
                })
                .collect(),
        ));
        let prev_id = self.selected_id.clone();
        let picked = events.iter().position(|e| e.id == self.selected_id);
        match picked {
            Some(i) => self.selected = events[i].raw.clone(),
            None => {
                self.selected = Value::Null;
                self.selected_id.clear();
            }
        }
        ui.set_agenda_picked(picked.map_or(-1, |i| i as i32));
        ui.set_cal_detail(picked.map(|_| calendar::details(&self.selected)).unwrap_or_default().into());
        let cal_cats = self.overlay_pending(picked.map(|i| events[i].categories.clone()).unwrap_or_default());
        if picked.is_some() {
            self.selected["categories"] = json!(cal_cats);
        }
        let expanded = picked.is_some() && calendar::is_expanded_occurrence(&self.selected);
        ui.set_cal_chips(detail_chips(&cal_cats, &self.current().categories));
        ui.set_cal_can_categorize(picked.is_some() && !expanded);
        ui.set_cal_invite(
            picked.is_some()
                && !expanded
                && self.current().provider == "outlook"
                && calendar::is_invite(&self.selected),
        );
        ui.set_cal_picked(self.selected_id.clone().into());
        if self.selected_id != prev_id || self.selected_id.is_empty() || expanded {
            ui.set_cat_menu_open(false);
        } else if ui.get_cat_menu_open() {
            ui.set_cat_options(model(category_options(&cal_cats, &self.current().categories)));
        }
        sync_tools(ui, if picked.is_some() && !expanded {
            &["New event", "Edit", "Delete"]
        } else {
            &["New event"]
        });
    }
    /// Toggles optional Umm al-Qura Hijri dates on calendar day cells and
    /// immediately redraws the active calendar view.
    pub fn set_hijri_dates(&mut self, on: bool, ui: &Desktop) {
        self.hijri_dates = on;
        ui.set_hijri_dates(on);
        if self.section == "Calendar" && self.cal_range.is_some() {
            self.draw_calendar(ui);
        }
    }
    /// Refreshes every Rust-supplied localized UI string, calendar grid, and
    /// view after a live language switch in Settings.
    pub fn retranslate(&mut self, ui: &Desktop) -> Result<()> {
        // search_scope and filter_date hold canonical keys; desktop.slint translates
        // their displayed labels automatically via @tr when the language changes.
        if self.cal_view == CalendarView::WorkWeek {
            self.day = calendar::snap_work_week(self.day);
            self.anchor = calendar::snap_work_week(self.anchor);
        }
        self.cal_range = None;
        self.cal_range_view = None;
        self.month = None;
        // Force rows, detail, and bidi blocks to re-render in the new language
        // while keeping `selected`, `detail_account`, `selected_id`, and any
        // finished `picture_version` intact so neither the toolbar nor rendered
        // pictures flash away between list, detail, and picture deliveries.
        self.entries.clear();
        self.retranslating_detail = true;
        self.bidi_blocks.clear();
        self.structured_text = None;
        self.show_sync_state(ui);
        self.refresh(ui)
    }
    /// Switches the active calendar view (Day, Work week, Week, Month, Agenda).
    pub fn set_calendar_view(&mut self, view: CalendarView, ui: &Desktop) -> Result<()> {
        let changed = self.cal_view != view;
        self.cal_view = view;
        ui.set_cal_view(view.as_str().into());
        if view.is_time_grid() && changed {
            self.cal_scroll_needed = true;
        }
        if view == CalendarView::Agenda {
            self.agenda_days = calendar::AGENDA_PAGE_DAYS;
        }
        if view == CalendarView::WorkWeek {
            self.day = calendar::snap_work_week(self.day);
        }
        self.anchor = self.day;
        self.mini_anchor = calendar::first_of_month(self.anchor);
        self.mini_picker_year = self.mini_anchor.year();
        if self.section == "Calendar" {
            self.invalidate_calendar_range(ui);
            self.refresh(ui)?;
        }
        Ok(())
    }
    fn pick_day_inner(&mut self, i: usize, pending_selection: Option<String>, ui: &Desktop) -> Result<()> {
        if !self.cal_range_matches() {
            return Ok(());
        }
        let Some(date) = self.cal_range.as_ref().and_then(|r| r.days.get(i)).map(|d| d.date) else {
            return Ok(());
        };
        self.day = date;
        if self.cal_view == CalendarView::Month
            && (date.month() != self.anchor.month() || date.year() != self.anchor.year())
        {
            self.anchor = date;
            self.mini_anchor = calendar::first_of_month(date);
            self.mini_picker_year = date.year();
            self.invalidate_calendar_range(ui);
            self.pending_cal_selection = pending_selection;
            return self.refresh(ui);
        }
        self.pending_cal_selection = None;
        if let Some(id) = pending_selection {
            self.selected_id = id;
        }
        self.draw_calendar(ui);
        self.show_day(ui);
        Ok(())
    }
    pub fn pick_day(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        self.pick_day_inner(i, None, ui)
    }
    /// A click on a day column header in Day / Work week / Week views.
    pub fn pick_grid_day(&mut self, col: usize, ui: &Desktop) -> Result<()> {
        if !self.cal_range_matches() {
            return Ok(());
        }
        let Some(date) = self.cal_range.as_ref().and_then(|r| r.days.get(col)).map(|d| d.date) else {
            return Ok(());
        };
        self.day = date;
        self.draw_calendar(ui);
        self.show_day(ui);
        Ok(())
    }
    /// A click on an event bar in Month view: open the day under the pointer with that event picked.
    pub fn pick_bar(&mut self, id: &str, i: usize, ui: &Desktop) -> Result<()> {
        if !self.cal_range_matches() {
            return Ok(());
        }
        if !self.cal_range.as_ref().is_some_and(|r| r.days.iter().any(|d| d.events.iter().any(|e| e.id == id))) {
            return Ok(());
        }
        self.pick_day_inner(i, Some(id.to_string()), ui)
    }
    /// A click on an event in Day / Work week / Week / Agenda views: selects it and opens its details.
    pub fn pick_calendar_event(&mut self, id: &str, date_iso: &str, ui: &Desktop) -> Result<()> {
        if !self.cal_range_matches() {
            return Ok(());
        }
        let Some(range) = &self.cal_range else {
            return Ok(());
        };
        let requested = NaiveDate::parse_from_str(date_iso, "%Y-%m-%d").ok();
        let found_date = requested
            .filter(|&d| range.day(d).is_some_and(|day| day.events.iter().any(|e| e.id == id)))
            .or_else(|| range.find_event(id).map(|(d, _)| d));
        let Some(date) = found_date else {
            return Ok(());
        };
        self.pending_cal_selection = None;
        self.day = date;
        self.selected_id = id.to_string();
        self.draw_calendar(ui);
        self.show_day(ui);
        Ok(())
    }
    /// A click on an empty time slot in Day / Work week / Week views: opens the event form at that date & hour.
    pub fn create_event_at(&mut self, col: usize, hour: u32, ui: &Desktop) -> Result<()> {
        if !self.cal_range_matches() {
            return Ok(());
        }
        let Some(date) = self.cal_range.as_ref().and_then(|r| r.days.get(col)).map(|d| d.date) else {
            return Ok(());
        };
        self.day = date;
        self.new_event_slot = Some((date, hour.min(23)));
        self.command("New", ui)?;
        Ok(())
    }
    /// Extends the Agenda view by another 30 days.
    pub fn load_more_agenda(&mut self, ui: &Desktop) -> Result<()> {
        self.agenda_days = self.agenda_days.saturating_add(calendar::AGENDA_PAGE_DAYS);
        if self.section == "Calendar" {
            self.invalidate_calendar_range(ui);
            self.refresh(ui)?;
        }
        Ok(())
    }
    /// Steps the mini-month calendar backward or forward by `delta` months without moving the main view.
    pub fn mini_shift_month(&mut self, delta: i32, ui: &Desktop) -> Result<()> {
        self.mini_anchor = calendar::shift_month(self.mini_anchor, delta);
        self.mini_picker_year = self.mini_anchor.year();
        self.redraw_mini_days(ui);
        if self.section == "Calendar" {
            self.refresh(ui)?;
        }
        Ok(())
    }
    /// Clicking a day in the mini-month moves the main calendar view to that date.
    pub fn mini_pick_day(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        if i >= 42 {
            return Ok(());
        }
        let mut date = calendar::grid_start(self.mini_anchor) + chrono::Duration::days(i as i64);
        if self.cal_view == CalendarView::WorkWeek {
            date = calendar::snap_work_week(date);
        }
        self.day = date;
        self.anchor = date;
        self.mini_anchor = calendar::first_of_month(date);
        self.mini_picker_year = date.year();
        self.agenda_days = calendar::AGENDA_PAGE_DAYS;
        if self.section == "Calendar" {
            self.invalidate_calendar_range(ui);
            self.refresh(ui)?;
        } else {
            self.selected_id.clear();
            self.selected = Value::Null;
        }
        Ok(())
    }
    /// Opens or closes the mini-month year & 12-month picker.
    pub fn mini_toggle_picker(&mut self, ui: &Desktop) {
        self.mini_picker_open = !self.mini_picker_open;
        self.mini_picker_year = self.mini_anchor.year();
        self.sync_mini_picker_ui(ui);
    }
    /// Moves the year picker by `delta` years (`0` jumps to the current year).
    pub fn mini_shift_year(&mut self, delta: i32, ui: &Desktop) {
        if delta == 0 {
            self.mini_picker_year = Local::now().date_naive().year();
        } else {
            self.mini_picker_year =
                (self.mini_picker_year + delta).clamp(calendar::MIN_YEAR, calendar::MAX_YEAR);
        }
        self.sync_mini_picker_ui(ui);
    }
    /// Jumps the year picker directly to a typed 4-digit year.
    pub fn mini_jump_year(&mut self, text: &str, ui: &Desktop) -> Result<()> {
        let normalized = crate::search::normalize_digits(text);
        let year: i32 = normalized
            .trim()
            .parse()
            .map_err(|_| crate::i18n::tr2("Enter a year between {} and {}.", &calendar::MIN_YEAR, &calendar::MAX_YEAR))?;
        if !(calendar::MIN_YEAR..=calendar::MAX_YEAR).contains(&year) {
            return Err(crate::i18n::tr2("Enter a year between {} and {}.", &calendar::MIN_YEAR, &calendar::MAX_YEAR).into());
        }
        self.mini_picker_year = year;
        ui.set_status("".into());
        self.sync_mini_picker_ui(ui);
        Ok(())
    }
    /// Picks a month (1..=12) in the year picker, jumping both mini-month and main view there.
    pub fn mini_pick_month(&mut self, month: u32, ui: &Desktop) -> Result<()> {
        // A year typed in the box counts even before Enter or Go.
        let normalized_year = crate::search::normalize_digits(&ui.get_mini_picker_year());
        if let Ok(year) = normalized_year.trim().parse::<i32>() {
            if (calendar::MIN_YEAR..=calendar::MAX_YEAR).contains(&year) {
                self.mini_picker_year = year;
            }
        }
        let mut target = calendar::date_in_month(self.mini_picker_year, month, self.day.day());
        if self.cal_view == CalendarView::WorkWeek {
            target = calendar::snap_work_week(target);
        }
        self.mini_picker_open = false;
        self.day = target;
        self.anchor = target;
        self.mini_anchor = calendar::first_of_month(target);
        self.mini_picker_year = target.year();
        self.agenda_days = calendar::AGENDA_PAGE_DAYS;
        self.sync_mini_picker_ui(ui);
        if self.section == "Calendar" {
            self.invalidate_calendar_range(ui);
            self.refresh(ui)?;
        } else {
            self.selected_id.clear();
            self.selected = Value::Null;
        }
        Ok(())
    }
    /// Switches a calendar on or off: the list updates at once, the grid once
    /// the choice is saved.
    pub fn toggle_calendar(&mut self, id: &str, ui: &Desktop) -> Result<Option<Value>> {
        if !self.cal_range_matches() {
            return Ok(None);
        }
        let Some(c) = self.cal_range.as_mut().and_then(|r| r.calendars.iter_mut().find(|c| c.id == id)) else {
            return Ok(None);
        };
        c.shown = !c.shown;
        let shown = c.shown;
        if let Some(m) = self.month.as_mut() {
            if let Some(mc) = m.calendars.iter_mut().find(|c| c.id == id) {
                mc.shown = shown;
            }
        }
        self.draw_calendar(ui);
        Ok(Some(json!({"op":"calendar-visibility","body":{"id":id,"shown":shown}})))
    }
    pub fn pick_event(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        if !self.cal_range_matches() {
            return Ok(());
        }
        let day = self.day;
        let event = self
            .cal_range
            .as_ref()
            .and_then(|r| r.day(day))
            .and_then(|d| d.events.get(i))
            .or_else(|| self.month.as_ref().and_then(|m| m.day(day)).and_then(|d| d.events.get(i)));
        if let Some(e) = event {
            self.pending_cal_selection = None;
            self.selected_id = e.id.clone();
        }
        self.show_day(ui);
        Ok(())
    }
    pub fn present(
        &mut self,
        mut entries: Vec<Entry>,
        accounts: Vec<Account>,
        local: Vec<Category>,
        unread_counts: (u64, u64),
        ui: &Desktop,
    ) -> Result<()> {
        if self.set_accounts(accounts, local, ui) {
            return self.navigate(&self.section.clone(), ui);
        }
        ui.set_focused_unread(unread_counts.0.min(i32::MAX as u64) as i32);
        ui.set_other_unread(unread_counts.1.min(i32::MAX as u64) as i32);
        // A page holds PAGE rows, not counting messages listed under their
        // conversation; one more tells there is a next page.
        let mut tops = 0;
        let end = entries
            .iter()
            .position(|e| {
                tops += usize::from(!e.child);
                tops > PAGE
            })
            .unwrap_or(entries.len());
        ui.set_has_next(end < entries.len());
        ui.set_has_prev(self.page > 0);
        // The next page starts right after this page's last row as shown
        // now, like Outlook's: mail arriving or leaving above it moves the
        // boundary with what is shown, so the pages read on neither skip
        // nor repeat a row. A moved boundary moves every page after it, so
        // their starts are found again as they are read.
        let next = (end < entries.len() && end > 0).then(|| entries[end - 1].cursor.clone()).flatten();
        if self.cursors.get(self.page + 1).cloned().flatten() != next {
            self.cursors.truncate(self.page + 1);
            if next.is_some() {
                self.cursors.resize(self.page + 1, None);
                self.cursors.push(next);
            }
        }
        entries.truncate(end);
        if !entries.iter().any(|e| !e.child && e.conversation == self.expanded) {
            self.expanded.clear();
        }
        let master = self.current().categories.clone();
        let section = self.section.as_str();
        // Before publishing a rebuilt or refreshed list, reconcile any displayed
        // reader badge (including during a conversation toggle when `selected_id`
        // is empty) against the live `entries` metadata and worker cache so the
        // reader immediately clears on Junk/sender-change/removal and converges
        // on updated artwork in the same pass as the rows.
        if section == "Mail" {
            self.reconcile_detail_bimi_with_entries(&entries, ui);
        }
        // Keep the ListView delegates (and their scroll position) across sync ticks.
        if entries != self.entries || self.row_style.0 != self.expanded || self.row_style.1 != master
            || ui.get_rows().row_count() != entries.len()
        {
            let acct_id = self.current().id.clone();
            let is_mail = section == "Mail";
            let show_logos = ui.get_show_sender_logos();
            self.bimi_row_digests.borrow_mut().clear();
            let built: Vec<Row> = entries
                .iter()
                .map(|e| {
                    let (show_avatar, av) = match self.entry_avatar_target(e) {
                        Some((name, addr)) => {
                            let pol = self.entry_avatar_policy(&acct_id, e);
                            (true, self.resolve_ui_avatar(&acct_id, &name, &addr, &pol))
                        }
                        None => (false, ResolvedAvatar::initials_only("", "")),
                    };
                    let row_title = match section {
                        "People" => crate::bidi::safe_identity(&e.title),
                        "Accounts" => crate::bidi::safe_address(&e.title),
                        _ => crate::bidi::strip_bidi_controls(&e.title),
                    };
                    let row_subtitle = match section {
                        "Mail" => crate::bidi::safe_sender_list(&e.subtitle),
                        "Drafts" => crate::bidi::safe_recipient_list(&e.subtitle),
                        "People" => crate::bidi::safe_address(&e.subtitle),
                        _ => crate::bidi::strip_bidi_controls(&e.subtitle),
                    };
                    let initials = if is_mail {
                        crate::bimi::sender_initials(&e.sender_name, &e.address)
                    } else {
                        String::new()
                    };
                    let hue_key = if !e.address.is_empty() {
                        e.address.as_str()
                    } else {
                        e.subtitle.as_str()
                    };
                    let row_folder = if e.folder.is_empty() {
                        self.folder.as_str()
                    } else {
                        e.folder.as_str()
                    };
                    let cached = if is_mail
                        && show_logos
                        && self.bimi_ui_allows_message(&acct_id, row_folder, &e.address)
                    {
                        self.bimi
                            .as_ref()
                            .and_then(|b| b.cached_for_message_with_sender(&acct_id, &e.id, &e.address))
                    } else {
                        None
                    };
                    let (logo, has_logo, verified, verified_org) = match cached {
                        Some(c) => match c.rgba_png.as_deref().and_then(crate::bimi::decode_png_to_slint_image) {
                            Some(img) => {
                                self.bimi_shown
                                    .borrow_mut()
                                    .insert((acct_id.clone(), e.id.clone()), c.expires_at);
                                self.bimi_row_digests
                                    .borrow_mut()
                                    .insert((acct_id.clone(), e.id.clone(), e.child), c.png_digest);
                                // Suppress the verified checkmark on mixed-sender conversation
                                // summary rows so a single checkmark never implies every
                                // participant in the thread is verified.
                                let show_verified = c.verified && (e.child || !e.mixed_senders);
                                let org = if show_verified { c.verified_org } else { String::new() };
                                (img, true, show_verified, org)
                            }
                            None => {
                                self.clear_bimi_surfaces_and_tracking(&acct_id, &e.id, ui);
                                if let Some(worker) = &self.bimi {
                                    worker.evict_corrupt(&acct_id, &e.id, c.png_digest);
                                }
                                (slint::Image::default(), false, false, String::new())
                            }
                        },
                        None => (slint::Image::default(), false, false, String::new()),
                    };
                    Row {
                        title: row_title.into(),
                        subtitle: row_subtitle.into(),
                        meta: e.meta.clone().into(),
                        unread: e.unread,
                        preview: crate::bidi::strip_bidi_controls(&e.preview).into(),
                        count: e.count.min(i32::MAX as usize) as i32,
                        child: e.child,
                        expanded: !e.child && e.count > 1 && e.conversation == self.expanded,
                        chips: row_chips(&e.categories, &master),
                        initials: initials.into(),
                        avatar_hue: crate::bimi::avatar_hue(hue_key),
                        logo,
                        has_logo,
                        verified,
                        verified_org: verified_org.into(),
                        show_avatar,
                        avatar_photo: av.slint_image(),
                        has_avatar_photo: av.photo.is_some(),
                        avatar_initials: av.initials.as_str().into(),
                        avatar_name: self.entry_avatar_label_name(e).into(),
                        avatar_bg: av.slint_bg(),
                        avatar_fg: av.slint_fg(),
                    }
                })
                .collect();
            let rm = std::rc::Rc::new(slint::VecModel::from(built));
            ui.set_rows(ModelRc::from(rm.clone()));
            self.row_model = Some(rm);
            self.row_style = (self.expanded.clone(), master);
        } else if section == "Mail" {
            // Even when `entries` didn't change (e.g. a folder's role or display name
            // changed to/from Junk, a sender became blocked/unblocked, or a message's
            // cached logo was invalidated/expired), enforce the shared UI eligibility
            // helper, clear stale rows, and restore eligible fresh cached positives on
            // unbadged rows using precomputed `png_digest` metadata (zero PNG clone,
            // decode, or SHA-256 when a row is already up to date).
            let acct_id = self.current().id.clone();
            let show_logos = ui.get_show_sender_logos();
            if let Some(rm) = &self.row_model {
                // Snapshot rendered row digests before iterating so updating one
                // row (or a duplicate summary/child row) can never mask another.
                let prev_row_digests = self.bimi_row_digests.borrow().clone();
                for (i, e) in entries.iter().enumerate() {
                    let row_folder = if e.folder.is_empty() {
                        self.folder.as_str()
                    } else {
                        e.folder.as_str()
                    };
                    let key = (acct_id.clone(), e.id.clone());
                    let row_key = (acct_id.clone(), e.id.clone(), e.child);
                    let row_snapshot = rm.row_data(i);
                    let row_has_badge = row_snapshot
                        .as_ref()
                        .is_some_and(|r| r.has_logo || r.verified || !r.verified_org.is_empty());
                    let allowed = show_logos
                        && self.bimi_ui_allows_message(&acct_id, row_folder, &e.address);
                    if !allowed {
                        // Avoid O(N^2) clearing scans when logos are off and this row
                        // has no badge or active tracking on either surface.
                        let tracked = self.bimi_shown.borrow().contains_key(&key)
                            || self.bimi_row_digests.borrow().contains_key(&row_key)
                            || self.detail_matches_bimi(&acct_id, &e.id);
                        if row_has_badge || tracked {
                            self.clear_bimi_surfaces_and_tracking(&acct_id, &e.id, ui);
                        }
                        continue;
                    }
                    let Some(worker) = &self.bimi else { continue };
                    let meta = worker.cached_meta_for_message_with_sender(&acct_id, &e.id, &e.address);
                    match meta {
                        Some(m) => {
                            let show_verified = m.verified && (e.child || !e.mixed_senders);
                            let verified_org = if show_verified {
                                m.verified_org.as_str()
                            } else {
                                ""
                            };
                            let prev_digest = prev_row_digests.get(&row_key).copied();
                            let needs_write = row_snapshot.as_ref().is_some_and(|row| {
                                !row.has_logo
                                    || row.verified != show_verified
                                    || row.verified_org.as_str() != verified_org
                                    || prev_digest != Some(m.png_digest)
                            });
                            if !needs_write {
                                self.bimi_shown.borrow_mut().insert(key, m.expires_at);
                                continue;
                            }
                            let Some(c) =
                                worker.cached_for_message_with_sender(&acct_id, &e.id, &e.address)
                            else {
                                self.clear_bimi_surfaces_and_tracking(&acct_id, &e.id, ui);
                                continue;
                            };
                            if let Some(img) = c
                                .rgba_png
                                .as_deref()
                                .and_then(crate::bimi::decode_png_to_slint_image)
                            {
                                let show_verified = c.verified && (e.child || !e.mixed_senders);
                                let verified_org = if show_verified {
                                    c.verified_org.as_str()
                                } else {
                                    ""
                                };
                                self.bimi_shown.borrow_mut().insert(key, c.expires_at);
                                self.bimi_row_digests
                                    .borrow_mut()
                                    .insert(row_key, c.png_digest);
                                if let Some(mut row) = rm.row_data(i) {
                                    row.logo = img;
                                    row.has_logo = true;
                                    row.verified = show_verified;
                                    row.verified_org = verified_org.into();
                                    rm.set_row_data(i, row);
                                }
                            } else {
                                // Corrupt cached PNG bytes: clear stale badges and evict the
                                // bad payload across message/domain/stored caches so subsequent
                                // refreshes neither decode nor re-enqueue it.
                                self.clear_bimi_surfaces_and_tracking(&acct_id, &e.id, ui);
                                worker.evict_corrupt(&acct_id, &e.id, c.png_digest);
                            }
                        }
                        None => {
                            if row_has_badge
                                || self.bimi_shown.borrow().contains_key(&key)
                                || self.bimi_row_digests.borrow().contains_key(&row_key)
                            {
                                self.clear_bimi_surfaces_and_tracking(&acct_id, &e.id, ui);
                            }
                        }
                    }
                }
            }
        }
        self.entries = entries;
        self.prune_bimi_shown();
        if self.section == "Mail" {
            self.enqueue_visible_bimi(ui);
        }
        self.request_visible_avatars();
        let idx = self
            .entries
            .iter()
            .position(|e| e.id == self.row_id && e.child == self.row_child)
            .or_else(|| self.entries.iter().position(|e| e.id == self.row_id))
            .unwrap_or(0);
        self.open_row(idx, ui)
    }
    /// A click on a list row. A conversation's row also shows or hides its
    /// messages under it; picking one of those shows that message.
    pub fn pick(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        let Some(row) = self.entries.get(i).cloned() else {
            return self.open_row(i, ui);
        };
        let again = self.row_id == row.id && self.row_child == row.child;
        self.focus.clear();
        self.focus_open = true;
        if !again {
            ui.set_flyout(ModelRc::default());
            self.thread_open.clear();
        }
        self.row_id = row.id.clone();
        self.row_child = row.child;
        if self.section == "Mail" && !row.child && row.count > 1 {
            if self.expanded == row.conversation && again {
                self.expanded.clear();
            } else {
                self.expanded = row.conversation.clone();
            }
            // The list reads again with the messages under the row, then
            // opens it. Until then nothing acts on the message shown before:
            // replies and forwards wait for this row's detail.
            if again {
                self.selected = Value::Null;
                self.selected_id.clear();
                sync_tools(ui, &[]);
            } else {
                self.clear_detail(ui);
            }
            self.loading.detail_after_list();
            ui.set_picked(i as i32);
            return self.refresh(ui);
        }
        self.open_row(i, ui)
    }
    /// Reads row `i` into the reading pane, with its conversation for mail.
    fn open_row(&mut self, i: usize, ui: &Desktop) -> Result<()> {
        if let Some(row) = self.entries.get(i) {
            // Every view's list, Accounts too, keeps the row picked, so the
            // keyboard moves on from it.
            self.row_id = row.id.clone();
            self.row_child = row.child;
            if self.section != "Accounts" {
                let thread = if self.section == "Mail" && !row.conversation.is_empty() {
                    row.conversation.clone()
                } else {
                    String::new()
                };
                let id = if !thread.is_empty() && thread == self.thread_tag && !self.focus.is_empty() {
                    self.focus.clone()
                } else {
                    row.id.clone()
                };
                if id != self.selected_id {
                    self.text_part = 0;
                }
                let same = (self.kind() == "Mail" || self.retranslating_detail)
                    && id == self.selected_id
                    && self.detail_account == self.current().id
                    && self.selected.is_object();
                if !same {
                    self.selection_id = self.selection_id.saturating_add(1);
                }
                let token = self.reader.request(crate::reader::Query::Detail {
                    account: self.current().id.clone(),
                    kind: self.kind().into(),
                    id,
                    index: i,
                    part: self.text_part,
                    consent: self.consent.take(),
                    selection: self.selection_id,
                    thread,
                });
                self.loading.detail_asked(token);
                ui.set_picked(i as i32);
                if !same {
                    ui.set_flyout(ModelRc::default());
                    sync_tools(ui, &[]);
                }
                return Ok(());
            }
        }
        // Shown at once: nothing to wait for.
        self.loading.detail_settled();
        self.show_detail(i, Value::Null, ui)
    }
    /// Called on the UI thread when background search-v2 indexing completes.
    /// If a mail search is currently active, reruns it asynchronously so the
    /// generation-checked result replaces any incomplete rows and clears the
    /// incomplete-results warning; otherwise clears the warning immediately.
    pub fn search_index_ready(&mut self, ui: &Desktop) {
        if self.section == "Mail" && !ui.get_search().trim().is_empty() {
            let _ = self.refresh(ui);
        } else {
            ui.set_search_incomplete(false);
        }
    }
    /// A list read answered: shows it if it is the one the view waits on.
    pub fn present_list(
        &mut self,
        token: u64,
        entries: Vec<Entry>,
        accounts: Vec<Account>,
        local: Vec<Category>,
        unread: (u64, u64),
        incomplete: bool,
        ui: &Desktop,
    ) -> Result<()> {
        if !self.loading.list_done(token) {
            return Ok(());
        }
        ui.set_search_error("".into());
        ui.set_search_incomplete(incomplete);
        self.present(entries, accounts, local, unread, ui)
    }
    /// A list read failed, such as a search that does not parse: the rows
    /// of the query before are not left to act on, and the error stays by
    /// the list until a read works.
    pub fn list_failed(&mut self, token: u64, error: String, ui: &Desktop) {
        if !self.loading.list_done(token) {
            return;
        }
        if self.section == "Calendar" {
            // Nothing of the month read before stays to pick or act on:
            // no bars, agenda or event, and the error shows in the view.
            self.clear_calendar(ui);
            self.selected = Value::Null;
            self.selected_id.clear();
            self.loading.detail_settled();
            ui.set_search_error(error.into());
            ui.set_search_incomplete(false);
            self.show_day(ui);
            return;
        }
        self.entries.clear();
        self.row_model = None;
        ui.set_rows(model(vec![]));
        ui.set_has_next(false);
        ui.set_has_prev(self.page > 0);
        ui.set_search_error(error.into());
        ui.set_search_incomplete(false);
        self.clear_thread(ui);
        self.loading.detail_settled();
        let _ = self.show_detail(0, Value::Null, ui);
    }
    /// A detail read answered.
    pub fn detail_arrived(&mut self, token: u64, i: usize, v: Value, ui: &Desktop) -> Result<()> {
        self.loading.detail_done(token);
        self.show_detail(i, v, ui)
    }
    /// A detail read failed: nothing of the item shown before it stays,
    /// to read or act on.
    pub fn detail_failed(&mut self, token: u64, ui: &Desktop) {
        if self.loading.detail_done(token) {
            self.clear_detail(ui);
        }
    }
    /// Empties the reading pane: no item, text, conversation, files or
    /// actions on them.
    fn clear_detail(&mut self, ui: &Desktop) {
        ui.set_flyout(ModelRc::default());
        ui.set_reading_chips(model(vec![]));
        ui.set_cat_menu_open(false);
        self.selected = Value::Null;
        self.selected_id.clear();
        self.retranslating_detail = false;
        self.selection_id = self.selection_id.saturating_add(1);
        self.clear_thread(ui);
        ui.set_subject("".into());
        ui.set_sender("".into());
        ui.set_sender_initials("".into());
        ui.set_sender_avatar_hue(0);
        ui.set_sender_logo(slint::Image::default());
        ui.set_sender_has_logo(false);
        ui.set_sender_verified(false);
        ui.set_sender_verified_org("".into());
        *self.bimi_detail_shown.borrow_mut() = None;
        self.prune_bimi_shown();
        ui.set_info("".into());
        ui.set_body("".into());
        self.reading_avatar_account.clear();
        self.reading_avatar_addr.clear();
        self.reading_avatar_name.clear();
        self.reading_avatar_policy = Default::default();
        self.reading_verdict_known = false;
        ui.set_show_reading_avatar(false);
        ui.set_reading_has_avatar_photo(false);
        ui.set_reading_avatar_photo(slint::Image::default());
        ui.set_reading_avatar_initials("".into());
        ui.set_reading_avatar_label("".into());
        ui.set_rich(false);
        self.picture_version = None;
        self.bidi_blocks.clear();
        self.structured_text = None;
        ui.set_body_blocks(model(vec![]));
        // The next message starts at its top, with nothing selected.
        crate::pictures::mail::forget(ui);
        ui.set_blocked_pictures(false);
        ui.set_picture_room(false);
        ui.set_trusted_pictures(false);
        ui.set_failed_pictures(false);
        ui.set_known_sender(false);
        ui.set_picture_sender("".into());
        ui.set_picture_block_reason("".into());
        ui.set_picture_warning(Default::default());
        ui.set_authorship_note(Default::default());
        ui.set_junk_message(false);
        ui.set_text_previous(false);
        ui.set_text_next(false);
        ui.set_attachments(model(vec![]));
        ui.set_attachment_note("".into());
        ui.set_attachment_download(false);
        sync_tools(ui, &[]);
    }
    /// The search box was edited: the rows shown are the old query's until
    /// the new search runs (after a pause in typing), so nothing acts on
    /// them meanwhile.
    pub fn search_edited(&mut self) {
        self.loading.edited = true;
    }
    /// The pause after typing in the search box ended: searches, unless a
    /// dialog is open, in which case the search runs when it closes.
    pub fn search_due(&mut self, ui: &Desktop) -> Result<()> {
        if !ui.get_form().is_empty() || !self.loading.edited {
            return Ok(());
        }
        self.search(ui)
    }
    /// A read the view waits on was dropped while a dialog was open.
    pub fn read_dropped(&mut self, lane: crate::reader::Lane, token: u64) {
        self.loading.dropped(lane, token);
    }
    /// Asks again for reads dropped while a dialog was open.
    fn ask_again(&mut self, ui: &Desktop) -> Result<()> {
        if self.loading.edited {
            self.search(ui)?;
        } else if self.loading.list_dropped {
            self.loading.list_dropped = false;
            self.refresh(ui)?;
        } else if self.loading.detail_dropped {
            self.loading.detail_dropped = false;
            if let Some(i) = self.picked_row() {
                self.open_row(i, ui)?;
            }
        }
        Ok(())
    }
    pub(crate) fn install_interim(&mut self, ui: &Desktop, blocks: Vec<crate::pictures::Block>) {
        // A sync refresh or retranslate must never replace a completed picture
        // layout with text-only interim blocks. When retranslating a message
        // whose pictures are already rendered, silently refresh `structured_text`
        // (for "Block pictures") without touching the displayed `body_blocks`.
        if self.picture_version.is_some() {
            if self.structured_text.is_none() {
                let rows = crate::pictures::mail::rows(blocks);
                if !rows.is_empty() {
                    self.structured_text = Some(model(rows));
                }
            }
            return;
        }
        if self.structured_text.is_some() {
            return;
        }
        let rows = crate::pictures::mail::rows(blocks);
        if !rows.is_empty() {
            let text = model(rows);
            ui.set_body_blocks(text.clone());
            self.structured_text = Some(text);
            ui.set_text_next(false);
        }
    }

    pub(crate) fn hide_pictures(&self, ui: &Desktop) {
        if let Some(text) = &self.structured_text {
            if ui.get_body_blocks() != *text {
                ui.set_body_blocks(text.clone());
            }
        } else {
            self.restore_text(ui);
        }
    }

    /// Return to the selected message's text without discarding its page state.
    fn restore_text(&self, ui: &Desktop) {
        if !self.bidi_blocks.is_empty() {
            ui.set_body_blocks(model(self.bidi_blocks.clone()));
        } else if ui.get_body_blocks().row_count() > 0 {
            ui.set_body_blocks(model(vec![]));
        }
        ui.set_text_next(!ui.get_rich() && self.bidi_blocks.is_empty() && self.selected["moreText"] == true);
    }

    // Account and list state can change while the reading pane stays identical.
    fn sync_ribbon(&self, ui: &Desktop) {
        if self.section != "Mail" { return; }
        let target = self.list_target();
        ui.set_ribbon_unread(target.as_ref().is_some_and(|t| t.unread));
        ui.set_ribbon_pinned(self.picked_row().and_then(|i| self.entries.get(i)).is_some_and(|e| e.pinned));
        ui.set_ribbon_flagged(target.is_some_and(|t| t.flagged));
        ui.set_ribbon_junk(self.in_junk() || self.selected_is_hard_junk());
        ui.set_ribbon_virtual(self.in_virtual_folder());
        ui.set_ribbon_unplaced(self.kind() == "Mail" && !unplaced_note(&self.selected).is_empty());
        let inbox = inbox_card_allowed(self.in_inbox(), &self.folder, &self.selected);
        let row = self.picked_row().and_then(|i| self.entries.get(i));
        let direction = inbox_move_direction(self.focused_enabled && ui.get_search().trim().is_empty(), &self.inbox_tab, row);
        ui.set_ribbon_inbox_tab(if inbox { direction } else { "" }.into());
        let recent = self.recent_folders();
        let ids = recent.iter().map(|f| SharedString::from(format!("Recent {}", f.0)));
        if !ui.get_recent_ids().iter().eq(ids.clone()) { ui.set_recent_ids(model(ids.collect())); }
        let names = recent.iter().map(|f| SharedString::from(crate::i18n::format_folder_name(&f.0, &f.1, &f.2)));
        if !ui.get_ribbon_recents().iter().eq(names.clone()) {
            ui.set_ribbon_recents(model(names.collect()));
        }
        let step_ids = self.current().quick_steps.iter().map(|step| SharedString::from(format!("Quick step {}", val(step, "/id"))));
        if !ui.get_step_ids().iter().eq(step_ids.clone()) { ui.set_step_ids(model(step_ids.collect())); }
        let steps = self.current().quick_steps.iter().map(|step| SharedString::from(val(step, "/name")));
        if !ui.get_quick_steps().iter().eq(steps.clone()) {
            ui.set_quick_steps(model(steps.collect()));
        }
        ui.set_ribbon_meeting(self.current().provider == "outlook");
        ui.set_ribbon_copy(!self.destinations("Copy to").is_empty());
        ui.set_ribbon_purge(self.purge_folder());
        ui.set_ribbon_empty(self.current().folders.iter().any(|f| f.0 == self.folder &&
            crate::store::physical_folder(&f.2, f.3))
            && (self.current().provider != "proton-native" || self.purge_folder()));
        ui.set_ribbon_snooze(if self.in_inbox() { "Snooze" } else if self.folder == "@snoozed"
            || self.current().folders.iter().any(|(id, name, _, _)| id == &self.folder &&
                (name.eq_ignore_ascii_case("Snoozed") || name.eq_ignore_ascii_case("Folders/Snoozed"))) {
            "Unsnooze"
        } else { "" }.into());
        refresh_open_menu(ui);
    }

    pub fn show_detail(&mut self, i: usize, v: Value, ui: &Desktop) -> Result<()> {
        // Each successful read still settles its generation. Compare the projected
        // record (including pending category edits) before touching any delegates.
        let mut v = v;
        let force_retranslate = std::mem::take(&mut self.retranslating_detail);
        let same_record = self.kind() == "Mail"
            && v.is_object()
            && self.selected.is_object()
            && !self.selected_id.is_empty()
            && self.entries.get(i).is_some()
            && self.detail_account == self.current().id
            && v["id"] == self.selected_id;
        if !same_record {
            // Another message: nothing of the last one's place or selection
            // is kept, and outside a conversation it is read from its top.
            crate::pictures::mail::forget(ui);
            // The colours of its sender were asked for the last message only.
            ui.set_mail_original(false);
            // Room kept over the last message, for a bar of its that shrank,
            // is no room of this one: inside a conversation too.
            ui.set_held_room(0.);
            if ui.get_thread_focus() < 0 {
                ui.set_mail_top_tick(ui.get_mail_top_tick().wrapping_add(1));
            }
        }
        let same_mail = !force_retranslate && same_record;
        if !same_record && self.section == "Mail" && !self.selected_id.is_empty() {
            ui.set_flyout(ModelRc::default());
        }
        if same_mail {
            v["categories"] = json!(self.overlay_pending(categories::names_of(&v)));
            if v == self.selected && ui.get_picked() == i as i32 && ui.get_tools().row_count() != 0
                && self.entries.get(i).is_some_and(|e| e.conversation == self.thread_tag)
            {
                self.sync_ribbon(ui);
                if self.thread_open != self.shown_thread_open {
                    self.show_thread(&self.thread_tag.clone(), &v, ui);
                } else if ui.get_focus_open() != self.focus_open {
                    ui.set_focus_open(self.focus_open);
                }
                #[cfg(test)]
                self.bimi_detail_fast_path_hits
                    .set(self.bimi_detail_fast_path_hits.get() + 1);
                self.revalidate_detail_bimi(ui);
                return Ok(());
            }
        }
        // Only body fields decide `same_content`/`same_body` so policy-only
        // enrichment (Graph policy-headers, Proton body headers, IMAP backfill,
        // Gmail label refresh) never clears rendered blocks to plain text and
        // causes flicker. Policy changes still run a fresh picture job whose
        // `install_with_banner` updates the InfoBar and atomically replaces
        // blocks if the decision tightened.
        let same_content = same_record
            && ["body", "richBody", "textPart", "moreText", "pictureKey", "from"]
                .iter()
                .all(|key| v[*key] == self.selected[*key]);
        let same_body = same_mail
            && same_content
            && v["richBlocks"] == self.selected["richBlocks"]
            && v["richRtl"] == self.selected["richRtl"];
        let keep_blocks = force_retranslate && same_content;
        let keep_pictures = keep_blocks
            && v["pictureKey"].is_string()
            && self.picture_version.is_some();
        self.detail_account = self.current().id.clone();
        let prev_id = self.selected_id.clone();
        self.selected = Value::Null;
        self.selected_id.clear();
        self.retranslating_detail = false;
        if !same_body {
            // Reset reading-pane avatar policy & verdict hold BEFORE show_thread runs
            // so switching from an allowed message A to a suspicious message B can never
            // leak A's permissive policy onto B's sender.
            self.reading_avatar_account.clear();
            self.reading_avatar_addr.clear();
            self.reading_avatar_name.clear();
            self.reading_avatar_policy = Default::default();
            self.reading_verdict_known = false;
            if !keep_pictures {
                self.picture_version = None;
                ui.set_blocked_pictures(false);
                ui.set_picture_room(false);
                ui.set_trusted_pictures(false);
                ui.set_failed_pictures(false);
                ui.set_known_sender(false);
                ui.set_picture_sender("".into());
                ui.set_picture_block_reason("".into());
                ui.set_picture_warning(Default::default());
                ui.set_authorship_note(Default::default());
                ui.set_junk_message(false);
            }
            self.bidi_blocks.clear();
            self.structured_text = None;
            if !keep_blocks {
                ui.set_body_blocks(model(vec![]));
            }
            ui.set_text_previous(false);
            ui.set_text_next(false);
        }
        ui.set_picked(if i < self.entries.len() { i as i32 } else { -1 });
        ui.set_attachments(model(vec![]));
        ui.set_attachment_note("".into());
        ui.set_attachment_download(false);
        ui.set_reading_chips(model(vec![]));
        // Mail shows its conversation again below; anything else shows none.
        ui.set_thread_before(model(vec![]));
        ui.set_thread_after(model(vec![]));
        ui.set_thread_focus(-1);
        ui.set_focus_open(true);
        let mut title = String::new();
        let mut sender = String::new();
        let mut info = String::new();
        let mut body = String::new();
        let mut rich: Option<String> = None;
        let mut rich_blocks: Option<Vec<crate::BodyBlock>> = None;
        let mut rich_rtl: Option<bool> = None;
        let mut styled: Option<slint::StyledText> = None;
        if let Some(row) = self.entries.get(i).cloned() {
            self.selected_id = row.id.clone();
            title = row.title.clone();
            sender = row.subtitle.clone();
            if self.kind() == "Mail" && v.is_object() {
                // The message shown may be another of the row's conversation.
                let shown = val(&v, "/id");
                if !shown.is_empty() {
                    self.selected_id = shown;
                }
                title = crate::bidi::strip_bidi_controls(&val(&v, "/subject"));
                let name = val(&v, "/from/emailAddress/name");
                sender = if !name.is_empty() {
                    crate::bidi::safe_identity(&name)
                } else {
                    crate::bidi::safe_address(&val(&v, "/from/emailAddress/address"))
                };
                self.show_thread_inner(&row.conversation, &v, ui, false);
            }
            if self.section == "Accounts" {
                self.picked_account = row.id.clone();
                title = crate::bidi::safe_address(&title);
                sender = provider_label(&row.subtitle).into();
                let picked = self.accounts.iter().find(|a| a.id == row.id);
                let dir_missing = picked.is_some_and(|a| a.directory_consent_missing);
                let sent_unverified = picked.is_some_and(Account::has_unverified_sent_role);
                body = crate::i18n::tr1(
                    "Signed in as {}.\n\nMail, folders, rules and pending changes for this mailbox are stored encrypted on this computer. Removing the account deletes that local copy; mail on the server is not touched.",
                    &title,
                );
                if sent_unverified {
                    body.push_str("\n\n");
                    body.push_str(&crate::i18n::tr(
                        "Your mail server doesn't mark its Sent folder, so replies from it show initials instead of photos.",
                    ));
                }
                if dir_missing {
                    body.push_str("\n\n");
                    body.push_str(&crate::i18n::tr(
                        "Organisation directory photos need additional Microsoft permission (User.ReadBasic.All). Choose \"Enable directory photos\" to reconnect this account and allow directory photos.",
                    ));
                }
            } else {
                match self.kind() {
                    "Mail" => {
                        let addr = val(&v, "/from/emailAddress/address");
                        let addr_shown = crate::bidi::safe_address(&addr);
                        info = format!(
                            "{}   ·   {}",
                            addr_shown,
                            chrono::DateTime::parse_from_rfc3339(&val(&v, "/receivedDateTime"))
                                .map(|d| crate::i18n::format_mail_datetime(&d.with_timezone(&chrono::Local)))
                                .unwrap_or_default()
                        );
                        let unplaced = unplaced_note(&v);
                        if !unplaced.is_empty() {
                            info.push_str("   ·   ");
                            info.push_str(&unplaced);
                        }
                        if let Some(signature) = v["protonSignature"].as_str() {
                            info.push_str(&format!("  ·  {}", crate::i18n::tr_str(signature)));
                        }
                        if v["wakeAt"].is_number() {
                            info.push_str(&format!(" - {}", crate::i18n::tr1("Wakes {}", &crate::timed::display(&v["wakeAt"]))));
                        }
                        if confirmed_invitation(&v) {
                            info.push_str(&format!("   ·   {}", crate::i18n::tr("Meeting invitation")));
                        } else if v["meeting"].is_null()
                            && self.current().provider == "outlook"
                            && invitation_candidate(&v, self.role("inbox").as_deref() == Some(self.folder.as_str()))
                        {
                            // Asked once per message shown (which may be another
                            // of the row's conversation), off the UI thread; the
                            // answer is kept on the message and the view redraws
                            // with it. A busy queue means asking again next time
                            // it is opened.
                            let shown = self.selected_id.clone();
                            if let Some(request) = invitation_check(&mut self.invitation_checks, &shown) {
                                if !crate::background(&self.current().id.clone(), request) {
                                    self.invitation_checks.remove(&shown);
                                }
                            }
                        }
                        body = crate::bidi::strip_bidi_controls(&val(&v, "/body/content"));
                        let msg_folder = val(&v, "/folder");
                        let is_junk = crate::pictures::record_is_hard_junk(
                            &v,
                            self.folder_role_of(&msg_folder),
                            self.receiving_provider(),
                        );
                        ui.set_junk_message(is_junk);
                        if is_junk {
                            ui.set_picture_block_reason("junk".into());
                        } else if ui.get_picture_block_reason() == "junk" {
                            ui.set_picture_block_reason("".into());
                        }
                        self.show_attachments(&v, ui);
                        let formatted = val(&v, "/richBody");
                        if !formatted.is_empty() {
                            rich = Some(crate::bidi::strip_bidi_controls(&formatted));
                        }
                        if let Some(arr) = v["richBlocks"].as_array().filter(|a| a.len() > 1) {
                            let parsed = crate::pictures::mail::rows(
                                arr.iter().map(crate::pictures::Block::from_json).collect(),
                            );
                            if !parsed.is_empty() {
                                rich_blocks = Some(parsed);
                            }
                        } else if let Some(rtl) = v["richRtl"].as_bool() {
                            rich_rtl = Some(rtl);
                        } else if let Some(html) = v["html"].as_str().filter(|h| !h.trim().is_empty()) {
                            if let Some(blocks) = crate::pictures::bidi_blocks(html) {
                                if blocks.len() > 1 {
                                    rich_blocks = Some(crate::pictures::mail::rows(blocks));
                                } else if let Some(only) = blocks.first() {
                                    rich_rtl = Some(only.is_rtl());
                                }
                            }
                        }
                    }
                    "drafts" => {
                        if !self.stale_draft(&row.id, &v) {
                            self.written_drafts.remove(&row.id);
                        }
                        title = crate::bidi::strip_bidi_controls(&title);
                        sender = crate::bidi::safe_recipient_list(&sender);
                        info = crate::i18n::tr1("To {}", &crate::bidi::safe_recipient_list(&val(&v, "/to")));
                        if crate::timed::checking(&v) {
                            info.push_str(&format!(" - {}", crate::i18n::tr("Checking delivery...")));
                        } else if v["sendAt"].is_number() {
                            info.push_str(&format!(" · {}", crate::i18n::tr1("Scheduled {}", &crate::timed::display(&v["sendAt"]))));
                        }
                        body = crate::bidi::strip_bidi_controls(&val(&v, "/body"));
                        self.show_attachments(&v, ui);
                        if let Some(note) = v["deliveryNote"].as_str() {
                            info.push_str(&format!(" - {}", crate::bidi::strip_bidi_controls(note)));
                        }
                        if v["delivery"].is_string() {
                            info.push_str(&format!(" · {}", crate::i18n::tr("Check Sent before resending")));
                        }
                    }
                    "calendar" => {
                        title = crate::bidi::strip_bidi_controls(&title);
                        info = format!(
                            "{} – {}",
                            val(&v, "/start/dateTime"),
                            val(&v, "/end/dateTime")
                        );
                        body = crate::bidi::strip_bidi_controls(&val(&v, "/location/displayName"));
                    }
                    "people" => {
                        title = crate::bidi::safe_identity(&title);
                        sender = crate::bidi::safe_address(&sender);
                        body = crate::bidi::strip_bidi_controls(&val(&v, "/companyName"));
                    }
                    "tasks" => {
                        title = crate::bidi::strip_bidi_controls(&title);
                        body = crate::bidi::strip_bidi_controls(&val(&v, "/dueDateTime/dateTime"));
                    }
                    "Rules" => {
                        title = crate::store::display_rule_name(&v);
                        body = format_rule(&v);
                        info = if v["enabled"] == true {
                            crate::i18n::tr("Enabled")
                        } else {
                            crate::i18n::tr("Disabled")
                        }
                        .into();
                    }
                    _ => {}
                }
                // Formatted mail is shown whole. Plain text, including mail whose
                // formatting StyledText refused, is paged.
                if !same_body {
                    styled = rich.as_deref().and_then(|md| slint::StyledText::from_markdown(md).ok());
                    let formatted_whole = styled.is_some() || rich_blocks.is_some();
                    ui.set_text_previous(!formatted_whole && v["textPart"].as_u64().unwrap_or(0) > 0);
                    ui.set_text_next(!formatted_whole && v["moreText"] == true);
                }
                self.selected = v;
                if self.section == "Mail" && self.selected.is_object() {
                    let cats = self.overlay_pending(categories::names_of(&self.selected));
                    self.selected["categories"] = json!(cats);
                    ui.set_reading_chips(detail_chips(&cats, &self.current().categories));
                }
            }
        } else if self.needs_mailbox() && !self.connected() {
            title = crate::i18n::tr("Connect a mailbox").into();
            body = crate::i18n::tr("Add your email account to read and send mail, keep drafts and run rules. Calendar, People and Tasks already work on this computer.").into();
        } else if self.section == "Accounts" {
            self.picked_account.clear();
            title = crate::i18n::tr("No accounts yet").into();
            body = crate::i18n::tr("Add Outlook.com, Microsoft 365, Gmail, iCloud, Yahoo, Proton or any other IMAP mailbox. Start with your email address.").into();
        } else if self.section != "Settings" {
            title = if ui.get_search().is_empty() {
                crate::i18n::tr1("No items in {}", &ui.get_heading())
            } else {
                crate::i18n::tr("No matching items").into()
            };
        }
        let ui_rtl = crate::i18n::is_rtl();
        ui.set_subject_rtl(crate::bidi::is_rtl_subject(&title, ui_rtl));
        ui.set_body_rtl(rich_rtl.unwrap_or_else(|| crate::bidi::is_rtl_paragraph(&body, ui_rtl)));
        ui.set_subject(title.into());
        ui.set_sender(sender.clone().into());
        self.apply_detail_sender_avatar(&sender, ui);
        ui.set_info(info.into());
        ui.set_body(body.clone().into());
        // Update reading-pane / People detail header avatar.
        let (show_reading_avatar, detail_name, detail_addr) = if self.entries.get(i).is_some() {
            match self.kind() {
                "Mail" if self.selected.is_object() => (
                    true,
                    sender.clone(),
                    val(&self.selected, "/from/emailAddress/address"),
                ),
                "people" if self.selected.is_object() => (
                    true,
                    val(&self.selected, "/displayName"),
                    val(&self.selected, "/emailAddresses/0/address"),
                ),
                _ => (false, String::new(), String::new()),
            }
        } else {
            (false, String::new(), String::new())
        };
        let acct = self.current().id.clone();
        self.reading_avatar_account = if show_reading_avatar { acct.clone() } else { String::new() };
        self.reading_avatar_addr = if show_reading_avatar {
            avatar::normalize_email(&detail_addr)
        } else {
            String::new()
        };
        self.reading_avatar_raw_addr = if show_reading_avatar {
            detail_addr.clone()
        } else {
            String::new()
        };
        self.reading_avatar_name = if show_reading_avatar { detail_name.clone() } else { String::new() };
        self.reading_avatar_policy = if self.kind() == "Mail" && self.selected.is_object() {
            let folder = val(&self.selected, "/folder");
            let role = self
                .current()
                .folders
                .iter()
                .find(|f| f.0 == folder)
                .map(|f| f.2.clone())
                .unwrap_or_default();
            let provider = self.receiving_provider();
            let is_junk = crate::pictures::is_junk_folder(&folder, &role, provider)
                || crate::pictures::record_is_hard_junk(&self.selected, &role, provider);
            let role_src = self.folder_role_source_in(&acct, &folder);
            let is_own = self.is_own_account_address(&acct, &detail_addr)
                && crate::pictures::is_own_mail_role(&role, role_src);
            let has_current_evidence = self.selected["policyEvidenceVersion"].as_u64()
                == Some(crate::pictures::POLICY_EVIDENCE_VERSION);
            let needs_enrichment = !is_junk
                && !is_own
                && matches!(
                    provider,
                    crate::pictures::ReceivingProvider::Microsoft
                        | crate::pictures::ReceivingProvider::Proton
                )
                && !has_current_evidence;
            // Hold for an asynchronous verdict whenever a picture job was submitted OR
            // Microsoft/Proton mail lacks current policy evidence (even plain-text or
            // HTML with no <img>). When no picture job will run, spawn policy-header
            // enrichment directly and hold until `on_policy_enrichment_settled`.
            let has_picture_job = self.selected["pictureJobPending"] == true
                || (self.selected["pictureJobPending"].is_null()
                    && !val(&self.selected, "/pictureKey").is_empty());
            if !same_body {
                self.reading_verdict_known = !(has_picture_job || needs_enrichment);
                // When photos are the only reason to enrich (no picture job), only fetch
                // extra Graph/Proton headers when `show_contact_photos` is enabled.
                let _ = self.maybe_spawn_detail_policy_enrichment(ui);
            }
            let record_susp = self.record_is_suspicious(&self.selected);
            let authorship = if self.reading_verdict_known {
                self.record_authorship(&self.selected)
            } else {
                avatar::AuthorshipVerdict::Unknown
            };
            let reason = ui.get_picture_block_reason().to_string();
            let suspicious = ui.get_junk_message()
                || matches!(reason.as_str(), "suspicious" | "junk")
                || record_susp
                || authorship == avatar::AuthorshipVerdict::Failed;
            avatar::AvatarPolicy {
                folder,
                folder_role: role,
                suspicious,
                pictures_allowed: self.reading_verdict_known && !ui.get_blocked_pictures() && !suspicious,
                authorship,
            }
        } else {
            self.reading_verdict_known = true;
            avatar::AvatarPolicy::trusted_surface()
        };
        if show_reading_avatar {
            let av = self.resolve_ui_avatar(&acct, &detail_name, &detail_addr, &self.reading_avatar_policy);
            ui.set_show_reading_avatar(true);
            ui.set_reading_avatar_photo(av.slint_image());
            ui.set_reading_has_avatar_photo(av.photo.is_some());
            ui.set_reading_avatar_initials(av.initials.as_str().into());
            ui.set_reading_avatar_bg(av.slint_bg());
            ui.set_reading_avatar_fg(av.slint_fg());
            ui.set_reading_avatar_label(self.reading_avatar_label(av.photo.is_some()).into());
            self.request_visible_avatars();
        } else {
            ui.set_show_reading_avatar(false);
            ui.set_reading_has_avatar_photo(false);
            ui.set_reading_avatar_photo(slint::Image::default());
            ui.set_reading_avatar_initials("".into());
            ui.set_reading_avatar_label("".into());
        }
        if self.selected_id != prev_id || self.selected_id.is_empty() {
            ui.set_cat_menu_open(false);
        } else if ui.get_cat_menu_open() && self.section == "Mail" {
            let assigned = categories::names_of(&self.selected);
            ui.set_cat_options(model(category_options(&assigned, &self.current().categories)));
        }
        // A message whose HTML StyledText cannot hold still reads as plain text.
        // For mixed-direction HTML or plain-text mail (both RTL and LTR paragraphs),
        // split into per-direction BodyBlocks so each paragraph aligns naturally.
        if !same_body {
            if let Some(blocks) = rich_blocks {
                ui.set_rich(false);
                self.bidi_blocks = blocks.clone();
                if !keep_pictures {
                    ui.set_body_blocks(model(blocks));
                }
            } else {
                let mut replaced_blocks = false;
                match styled {
                    Some(text) => {
                        ui.set_rich_body(text);
                        ui.set_rich(true);
                    }
                    None => {
                        ui.set_rich(false);
                        if self.kind() == "Mail" && crate::bidi::has_rtl(&body) {
                            let parts = crate::bidi::split_paragraphs_by_dir(&body, ui_rtl);
                            if parts.len() > 1 {
                                let blocks = crate::pictures::mail::rows(
                                    parts
                                        .into_iter()
                                        .map(|(rtl, chunk)| crate::pictures::Block::plain_with_rtl(chunk, rtl))
                                        .collect(),
                                );
                                self.bidi_blocks = blocks.clone();
                                if !keep_pictures {
                                    ui.set_body_blocks(model(blocks));
                                }
                                replaced_blocks = true;
                            }
                        }
                    }
                }
                if keep_blocks
                    && !keep_pictures
                    && !replaced_blocks
                    && self.selected["pictureKey"].is_null()
                {
                    ui.set_body_blocks(model(vec![]));
                }
            }
        }
        let has = !self.selected_id.is_empty() || (self.section == "Accounts" && !self.picked_account.is_empty());
        if self.needs_mailbox() && !self.connected() {
            sync_tools(ui, &[]);
            return Ok(());
        }
        self.sync_ribbon(ui);
        let invite = self.section == "Mail" && has && self.current().provider == "outlook" && confirmed_invitation(&self.selected);
        let dir_consent_missing = self.section == "Accounts"
            && self
                .accounts
                .iter()
                .find(|a| a.id == self.picked_account)
                .is_some_and(|a| a.directory_consent_missing);
        sync_tools(ui, match (self.section.as_str(), has) {
            // Fewer mail actions for an invitation, so the answers fit the toolbar.
            ("Mail", true) if invite => &["Accept", "Tentative", "Decline", "Reply", "Forward", "Categorize", "Trash"],
            ("Mail", true) if self.in_junk() => &["Reply", "Reply all", "Forward", "Not junk", "Trash"],
            ("Mail", true) => &["Reply", "Reply all", "Forward", "Categorize", "Archive", "Trash"],
            ("Mail", false) => &["Compose", "New folder", "Junk email options…"],
            ("Accounts", true) if dir_consent_missing => {
                &["Add account", "Enable directory photos", "Aliases", "Signature", "Automatic replies", "Junk email", "Remove account"]
            }
            ("Accounts", true) => &["Add account", "Aliases", "Signature", "Automatic replies", "Junk email", "Remove account"],
            ("Accounts", false) => &["Add account"],
            ("Rules", true) => &["New", "Edit", "Toggle", "Run on folder", "Delete"],
            ("Rules", false) => &["New"],
            ("Drafts", true) if self.folder == "@scheduled" => {
                &["Edit time", "Cancel & edit", "Send now", "Cancel send"]
            }
            ("Drafts", true) => &["Compose", "Edit", "Delete"],
            ("Drafts", false) => &["Compose"],
            ("Settings", _) => &[],
            ("Tasks", true) => &["New", "Edit", "Complete", "Delete"],
            (_, true) => &["New", "Edit", "Delete"],
            (_, false) => &["New"],
        });
        Ok(())
    }
    fn cancel_sign_in(&mut self, ui: &Desktop) -> bool {
        if self.sign_in.as_ref().is_some_and(|attempt| !attempt.cancel()) {
            // The result has already won the race to commit.
            return false;
        }
        if self.sign_in.take().is_some() {
            ui.set_busy(false);
        }
        ui.set_sign_in_status("".into());
        true
    }

    pub fn begin_sign_in(&mut self, ui: &Desktop) -> bool {
        if !self.cancel_sign_in(ui) {
            return false;
        }
        self.form_version += 1;
        self.sign_in = Some(Default::default());
        ui.set_status("".into());
        ui.set_sign_in_status(
            crate::i18n::tr("Waiting for sign-in in your browser. Choose Cancel to stop.").into(),
        );
        true
    }

    /// Sign-in belongs to the form, independent of the selected mailbox or view.
    pub fn finish_sign_in(&mut self, form: u64, result: std::result::Result<Value, String>, ui: &Desktop) {
        if form != self.form_version || self.sign_in.is_none() {
            return;
        }
        self.sign_in = None;
        ui.set_busy(false);
        match result {
            Err(error) => ui.set_sign_in_status(
                crate::i18n::tr_str(&crate::bidi::strip_bidi_controls(&error)).into(),
            ),
            Ok(v) => {
                if let Some(aid) = v["account"].as_str().filter(|s| !s.is_empty()) {
                    self.purge_account_avatars(aid);
                }
                self.close_form(ui);
                match self.refresh(ui) {
                    Ok(()) => ui.set_status(crate::i18n::tr("Account connected.").into()),
                    Err(e) => ui.set_status(e.to_string().into()),
                }
            }
        }
    }

    fn dialog(
        &mut self,
        ui: &Desktop,
        name: &str,
        fields: Vec<Field>,
        body: Option<String>,
        actions: &[&str],
    ) {
        self.dialog_with_prefilled(ui, name, fields, body, actions, ComposePrefilledInit::None);
    }

    fn dialog_with_prefilled(
        &mut self,
        ui: &Desktop,
        name: &str,
        fields: Vec<Field>,
        body: Option<String>,
        actions: &[&str],
        prefilled_init: ComposePrefilledInit,
    ) {
        if !self.cancel_sign_in(ui) {
            return;
        }
        ui.set_cat_menu_open(false);
        self.form_version += 1;
        self.fields = fields;
        // Size the dialog to its content: title, actions, fields and an optional body.
        let fields_height: f32 = self
            .fields
            .iter()
            .map(|f| if f.multiline { 155.0 } else { 75.0 })
            .sum();
        let height = 150.0 + fields_height + if body.is_some() { 190.0 } else { 0.0 };
        ui.set_form_height(height.clamp(240.0, 680.0));
        ui.set_form_title(crate::i18n::tr_str(name).into());
        ui.set_fields(model(self.fields.clone()));
        ui.set_preview_blocks(model(vec![]));
        ui.set_form(name.into());
        ui.set_has_body(body.is_some());
        ui.set_editor_body(body.unwrap_or_default().into());
        ui.set_form_actions(strings(actions));
        ui.set_status("".into());
        self.compose_files.clear();
        self.compose_bytes = 0;
        self.attaching = 0;
        ui.set_form_attach(false);
        ui.set_form_files(model(vec![]));
        ui.set_recipient_chips(model(vec![]));
        ui.set_to_chips(model(vec![]));
        ui.set_cc_chips(model(vec![]));
        ui.set_bcc_chips(model(vec![]));
        self.compose_prefilled_policies.clear();
        self.compose_source = None;
        self.compose_junk_addresses.clear();
        self.compose_ineligible_addresses.clear();
        // Install or restore source-message policies BEFORE `request_visible_avatars()` so no
        // Reply / Reply all / Forward / reopened Draft recipient chip can ever queue a
        // `trusted_surface()` lookup before its provenance restrictions are in place.
        match prefilled_init {
            ComposePrefilledInit::FromSource(src_acct, src_id, src_pol, src_sender, src_own_from) => {
                let src_junk = src_pol.suspicious
                    || crate::pictures::is_junk_folder(
                        &src_pol.folder,
                        &src_pol.folder_role,
                        self.receiving_provider(),
                    );
                let mut orig_addrs: Vec<String> = Vec::new();
                for fi in 0..3 {
                    let Some(f) = self.fields.get(fi) else { continue };
                    for (_, addr) in parse_recipient_entries(f.value.as_str()) {
                        let norm = avatar::normalize_email(&addr);
                        if norm.is_empty() {
                            continue;
                        }
                        self.compose_prefilled_policies.insert(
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
                            self.compose_junk_addresses.insert(norm);
                        }
                    }
                }
                let norm_sender = avatar::normalize_email(&src_sender);
                if !norm_sender.is_empty() {
                    if !orig_addrs.contains(&norm_sender) {
                        orig_addrs.push(norm_sender.clone());
                    }
                    if src_junk {
                        self.compose_junk_addresses.insert(norm_sender);
                    }
                }
                if !src_acct.is_empty() && !src_id.is_empty() {
                    self.compose_source = Some(ComposeSource {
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
                    self.compose_prefilled_policies.insert(key, pref);
                }
                for norm in restored.junk {
                    self.compose_junk_addresses.insert(norm);
                }
                for norm in restored.ineligible {
                    self.compose_ineligible_addresses.insert(norm);
                }
                self.compose_source = restored.source;
            }
            ComposePrefilledInit::None => {}
        }
        self.autocomplete_field = -1;
        self.autocomplete_query.clear();
        self.autocomplete_stale = false;
        self.autocomplete_candidates.clear();
        self.request_visible_avatars();
        ui.set_autocomplete_field(-1);
        ui.set_autocomplete_index(-1);
        ui.set_autocomplete_stale(false);
        ui.set_recipient_focused(false);
        ui.set_focused_recipient_field(-1);
        ui.set_autocomplete_items(model(vec![]));
        self.contact_photo_png = None;
        self.contact_photo_gen = self.contact_photo_gen.wrapping_add(1);
        self.contact_photo_picking = false;
        ui.set_form_contact_photo(false);
        ui.set_form_contact_photo_busy(false);
        ui.set_contact_has_photo(false);
        ui.set_contact_photo_preview(slint::Image::default());
        ui.set_contact_photo_initials("".into());
        self.alias_edit.clear();
        ui.set_alias_chips(model(vec![]));
        ui.set_provider_alias_chips(model(vec![]));
        ui.set_provider_alias_heading("".into());
        ui.set_alias_sent_unverified(false);
        ui.set_alias_input("".into());
    }
    pub fn close_form(&mut self, ui: &Desktop) {
        if matches!(ui.get_form().as_str(), "View message source" | "Message details") {
            crate::message_view::clear(ui);
        }
        if !self.cancel_sign_in(ui) {
            return;
        }
        self.editor = Default::default();
        self.form_version += 1;
        ui.set_preview_blocks(model(vec![]));
        ui.set_has_quote(false);
        ui.set_busy(false);
        self.fields.clear();
        self.editing.clear();
        self.junk_edit = None;
        self.alias_edit.clear();
        ui.set_alias_chips(model(vec![]));
        ui.set_provider_alias_chips(model(vec![]));
        ui.set_provider_alias_heading("".into());
        ui.set_alias_sent_unverified(false);
        ui.set_alias_input("".into());
        self.draft_base = Value::Null;
        self.compose_files.clear();
        self.compose_bytes = 0;
        self.attaching = 0;
        ui.set_form_attach(false);
        ui.set_form_files(model(vec![]));
        ui.set_recipient_chips(model(vec![]));
        ui.set_to_chips(model(vec![]));
        ui.set_cc_chips(model(vec![]));
        ui.set_bcc_chips(model(vec![]));
        self.compose_prefilled_policies.clear();
        self.compose_source = None;
        self.compose_junk_addresses.clear();
        self.compose_ineligible_addresses.clear();
        self.autocomplete_field = -1;
        self.autocomplete_query.clear();
        self.autocomplete_stale = false;
        self.autocomplete_candidates.clear();
        self.request_visible_avatars();
        ui.set_autocomplete_field(-1);
        ui.set_autocomplete_index(-1);
        ui.set_autocomplete_stale(false);
        ui.set_recipient_focused(false);
        ui.set_focused_recipient_field(-1);
        ui.set_autocomplete_items(model(vec![]));
        self.contact_photo_png = None;
        self.contact_photo_gen = self.contact_photo_gen.wrapping_add(1);
        self.contact_photo_picking = false;
        ui.set_form_contact_photo(false);
        ui.set_form_contact_photo_busy(false);
        ui.set_contact_has_photo(false);
        ui.set_contact_photo_preview(slint::Image::default());
        ui.set_contact_photo_initials("".into());
        ui.set_fields(model(vec![]));
        ui.set_form("".into());
        ui.set_editor_body("".into());
        self.delete_target = None;
        // Reads answered while the dialog was open were not shown.
        if let Err(e) = self.ask_again(ui) {
            ui.set_status(e.to_string().into());
        }
    }
    fn form_value(&self, i: usize) -> String {
        self.fields.get(i).map(canonical_field_value).unwrap_or_default()
    }
    /// Returns `(folder_id, display_name)` pairs for every folder in the active
    /// account (system folders localized, custom folders verbatim) for rule pickers.
    fn rule_folder_pairs(&self) -> Vec<(String, String)> {
        self.current()
            .folders
            .iter()
            .map(|f| (f.0.clone(), crate::i18n::format_folder_name(&f.0, &f.1, &f.2)))
            .collect()
    }
    /// Handles a field edit from the UI, updating dependent fields such as
    /// switching the rule editor's destination between a mapped folder picker
    /// (for `move` rules) and free text (for `categorize` rules).
    pub fn edit_field(&mut self, i: usize, value: SharedString, ui: &Desktop) {
        use slint::Model;
        let model = ui.get_fields();
        change_field(&mut self.fields, i, value, model.clone());
        let form = ui.get_form();
        if matches!(form.as_str(), "New rule" | "Edit rule") && i == 4 && self.fields.len() > 5 {
            let action = canonical_field_value(&self.fields[4]);
            let pairs = self.rule_folder_pairs();
            if action == "move" && !pairs.is_empty() {
                if self.fields[5].choices.row_count() == 0 {
                    let prev = canonical_field_value(&self.fields[5]);
                    let current = pairs
                        .iter()
                        .find(|(id, _)| id == &prev)
                        .map(|(id, _)| id.as_str())
                        .unwrap_or_else(|| pairs[0].0.as_str());
                    self.fields[5] = choose_mapped_value("Destination folder or category", &pairs, current);
                    model.set_row_data(5, self.fields[5].clone());
                }
            } else if self.fields[5].choices.row_count() > 0 {
                self.fields[5] = field("Destination folder or category", String::new());
                model.set_row_data(5, self.fields[5].clone());
            }
        }
    }
    #[cfg(test)]
    pub fn settle_loading_for_test(&mut self) {
        if let Some((_, view)) = self.loading.list.take() {
            self.loading.shown = view;
        }
        self.loading.list_dropped = false;
        self.loading.edited = false;
        self.loading.detail_settled();
    }
    fn step_editor(&mut self, ui: &Desktop, step: Value) -> Result<()> {
        let folders = self.destinations("Quick step");
        let pairs: Vec<(String, String)> = folders
            .iter()
            .map(|f| (f.0.clone(), crate::i18n::format_folder_name(&f.0, &f.1, &f.2)))
            .collect();
        if pairs.is_empty() { return Err(crate::i18n::tr("No destination folder available.").into()); }
        let selected = folders.iter().find(|f| f.0 == step["destination"]);
        let missing = step.is_object() && selected.is_none();
        let current_id = selected.map(|f| f.0.as_str()).unwrap_or(if missing { "" } else { pairs[0].0.as_str() });
        let fields = vec![field("Name", val(&step, "/name")),
            choose_value("First action", &["Mark read", "Mark unread", "Flag", "Reply"],
                step["first"].as_str().unwrap_or("Mark read").into()),
            choose_mapped_value("Then move to (choose Trash to delete)", &pairs, current_id)];
        self.draft_base = step;
        self.dialog(ui, "Quick step", fields, None, &["Cancel", "Save"]);
        if missing { ui.set_status(crate::i18n::tr("The previous folder is unavailable. Choose a new destination.").into()); }
        Ok(())
    }

    pub fn command(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        if let Some(step_id) = action.strip_prefix("Quick step ") {
            if let Some(wait) = self.loading.wait("Reply") {
                self.ask_again(ui)?;
                return Err(wait.into());
            }
            let Some(step) = self.current().quick_steps.iter().find(|s| !step_id.is_empty() && s["id"] == step_id).cloned() else {
                self.sync_ribbon(ui);
                return Err(crate::i18n::tr("Quick steps changed. Choose the step again.").into());
            };
            if self.selected_id.is_empty() { return Err(crate::i18n::tr("Select a message first.").into()); }
            if !self.destinations("Quick step").iter().any(|f| f.0 == step["destination"]) {
                return Err(crate::i18n::tr("Quick step destination is unavailable. Choose a new folder in Manage quick steps.").into());
            }
            if step["first"] == "Reply" {
                let folder = val(&self.selected, "/folder");
                if folder.is_empty() { return Err(crate::i18n::tr("The original folder is unavailable.").into()); }
                self.command("Reply", ui)?;
                self.draft_base["afterReply"] = step;
                self.draft_base["afterReply"]["originalFolder"] = json!(folder);
                ui.set_status(crate::i18n::tr("The original will move only after the reply is sent.").into());
                return Ok(None);
            }
            return Ok(Some(json!({"op":"run-step","id":self.selected_id,"body":step})));
        }
        if let Some(wait) = self.loading.wait(if action.starts_with("Recent ") { "Move" } else { action }) {
            self.ask_again(ui)?;
            return Err(wait.into());
        }
        let v = self.selected.clone();
        let id = self.selected_id.clone();
        check_draft_action(&self.section, action, self.writes_pending, self.stale_draft(&id, &v))?;
        match action {
            "Mail" | "Rules" | "Tasks" | "People" | "Calendar" | "Accounts" | "Settings" => {
                if action == "Mail" {
                    self.folder = self.role("inbox").unwrap_or_default();
                }
                if action == "Calendar" && self.section != "Calendar" {
                    let today = Local::now().date_naive();
                    self.day = if self.cal_view == CalendarView::WorkWeek {
                        calendar::snap_work_week(today)
                    } else {
                        today
                    };
                    self.anchor = self.day;
                }
                self.navigate(action, ui)?;
                if self.current().provider == "outlook"
                    && matches!(action, "Calendar" | "People" | "Tasks")
                {
                    return Ok(Some(json!({"op":"refresh-organizer","kind":self.kind()})));
                }
            }
            "Download pictures" | "Always allow pictures" | "Block pictures" if self.section == "Mail" => {
                if id.is_empty() {
                    return Err(crate::i18n::tr("Select an item first.").into());
                }
                if let Some(i) = self.picked_row() {
                    let sender = val(&v, "/from/emailAddress/address").trim().to_lowercase();
                    if action == "Download pictures" {
                        self.consent = Some((id, sender));
                    } else {
                        self.reader.picture_permission(self.current().id.clone(), sender, action == "Always allow pictures")?;
                        if action == "Block pictures" {
                            self.picture_version = None;
                            self.hide_pictures(ui);
                        }
                    }
                    self.open_row(i, ui)?;
                    self.consent = None;
                }
            }
            "Next text" | "Previous text" => {
                self.text_part = if action == "Next text" {
                    self.text_part + 1
                } else {
                    self.text_part.saturating_sub(1)
                };
                if let Some(i) = self.picked_row() {
                    self.open_row(i, ui)?;
                }
            }
            "Previous period" | "Next period" | "Previous month" | "Next month" | "Today" => {
                let today = Local::now().date_naive();
                self.anchor = match action {
                    "Today" => today,
                    "Next period" => self.cal_view.step(self.anchor, 1, self.agenda_days),
                    "Previous period" => self.cal_view.step(self.anchor, -1, self.agenda_days),
                    "Next month" => calendar::shift_month(self.anchor, 1),
                    _ => calendar::shift_month(self.anchor, -1),
                };
                if self.cal_view == CalendarView::WorkWeek {
                    self.anchor = calendar::snap_work_week(self.anchor);
                }
                if action == "Today" {
                    self.agenda_days = calendar::AGENDA_PAGE_DAYS;
                    self.cal_scroll_needed = true;
                }
                self.day = if action == "Today" || self.cal_view != CalendarView::Month {
                    self.anchor
                } else {
                    calendar::first_of_month(self.anchor)
                };
                self.mini_anchor = calendar::first_of_month(self.anchor);
                self.mini_picker_year = self.mini_anchor.year();
                self.invalidate_calendar_range(ui);
                self.refresh(ui)?;
            }
            "Previous day" | "Next day" | "Previous week" | "Next week" => {
                let delta = match action {
                    "Previous day" => -1,
                    "Next day" => 1,
                    "Previous week" => -7,
                    _ => 7,
                };
                let target = self.cal_view.step_day(self.day, delta);
                self.day = target;
                let (hi_start, hi_end) = self.cal_view.highlight_range(self.anchor, self.agenda_days);
                if target >= hi_start && target < hi_end && self.cal_range_matches() {
                    self.draw_calendar(ui);
                    self.show_day(ui);
                } else {
                    self.anchor = target;
                    self.mini_anchor = calendar::first_of_month(target);
                    self.mini_picker_year = self.mini_anchor.year();
                    self.invalidate_calendar_range(ui);
                    self.refresh(ui)?;
                }
            }
            "Calendar day" => self.set_calendar_view(CalendarView::Day, ui)?,
            "Calendar work week" => self.set_calendar_view(CalendarView::WorkWeek, ui)?,
            "Calendar week" => self.set_calendar_view(CalendarView::Week, ui)?,
            "Calendar month" => self.set_calendar_view(CalendarView::Month, ui)?,
            "Calendar agenda" => self.set_calendar_view(CalendarView::Agenda, ui)?,
            "Edit" | "Delete" | "Complete" | "Toggle" | "Archive" | "Trash" | "Reply" | "Reply all" | "Forward"
            | "Categorize" | "Download attachments" | "Accept" | "Tentative" | "Decline" | "Edit time" | "Send now"
            | "Cancel send" | "Cancel & edit"
            | "Move to Focused" | "Move to Other" | "Always move to Focused" | "Always move to Other"
                // Actions on the list row need only the row picked, not its
                // detail, which may still be on its way.
                if id.is_empty() && !(ROW_ACTIONS.contains(&action) && self.picked_row().is_some()) =>
            {
                return Err(crate::i18n::tr("Select an item first.").into());
            }
            "Categorize" => {
                if self.section == "Calendar" && calendar::is_expanded_occurrence(&self.selected) {
                    return Err(crate::i18n::tr(EXPANDED_OCCURRENCE_MSG).into());
                }
                if ui.get_cat_menu_open() {
                    ui.set_cat_menu_open(false);
                } else {
                    let assigned = categories::names_of(&self.selected);
                    ui.set_cat_options(model(category_options(&assigned, &self.current().categories)));
                    ui.set_cat_menu_open(true);
                }
            }
            "Message details" | "View message source" => {
                if self.section != "Mail" || id.is_empty() { return Err(crate::i18n::tr("Select a message first.").into()); }
                let op = if action == "Message details" { "message-details" } else { "message-source" };
                self.dialog(ui, action, vec![], None, &["Cancel"]);
                return Ok(Some(json!({"op":op, "id":id})));
            }
            "Print" => {
                if self.section == "Calendar" {
                    let monday = crate::print::week_start(self.day);
                    let sunday = monday + chrono::Duration::days(6);
                    self.dialog(
                        ui,
                        "Print calendar",
                        vec![choose("Range", &["Selected week", "Selected day"])],
                        None,
                        &["Cancel", "Print"],
                    );
                    ui.set_status(
                        crate::i18n::tr_fmt(
                            "Day: {} · Week: {} – {}",
                            &[
                                &crate::i18n::format_month_day_year_long(self.day),
                                &crate::i18n::format_weekday_month_day(monday),
                                &crate::i18n::format_month_day_year_long(sunday),
                            ],
                        )
                        .into(),
                    );
                    return Ok(None);
                }
                if matches!(self.section.as_str(), "Mail" | "Drafts") {
                    return Ok(Some(print_request(
                        &self.section,
                        self.kind(),
                        &self.entries,
                        &self.row_id,
                        self.row_child,
                        &self.focus,
                        &id,
                    )?));
                }
                return Err(crate::i18n::tr("Print is available for messages and the calendar.").into());
            }
            "Move to Focused" | "Move to Other" => {
                if !inbox_card_allowed(self.in_inbox(), &self.folder, &self.selected) {
                    return Err(crate::i18n::tr("Focused Inbox actions apply only to Inbox messages.").into());
                }
                let target = self.list_target().ok_or(crate::i18n::tr("Select an item first."))?;
                let tab = if action == "Move to Focused" {
                    crate::focused::FOCUSED
                } else {
                    crate::focused::OTHER
                };
                return Ok(Some(target.job(&self.folder, json!({"type":"classify","value":tab}))));
            }
            "Always move to Focused" | "Always move to Other" => {
                if !inbox_card_allowed(self.in_inbox(), &self.folder, &self.selected) {
                    return Err(crate::i18n::tr("Focused Inbox actions apply only to Inbox messages.").into());
                }
                let (address, name) = inbox_row_sender(
                    &self.entries,
                    &self.row_id,
                    self.row_child,
                    &self.folder,
                    &self.selected_id,
                    &self.selected,
                )
                .ok_or(crate::i18n::tr("This message has no sender address."))?;
                let tab = if action == "Always move to Focused" {
                    crate::focused::FOCUSED
                } else {
                    crate::focused::OTHER
                };
                return Ok(Some(json!({
                    "op": "classification-override",
                    "body": {"address": address, "name": name, "classifyAs": tab, "folder": self.folder}
                })));
            }
            "New event" | "New contact" | "New task" if self.section == "Mail" => {
                let section = match action { "New event" => "Calendar", "New contact" => "People", _ => "Tasks" };
                self.navigate(section, ui)?;
                return self.command("New", ui);
            }
            "New event" => return self.command("New", ui),
            "Download attachments" => {
                ui.set_status(crate::i18n::tr("Downloading attachments...").into());
                return Ok(Some(json!({"op":"download-attachments","id":id})));
            }
            "Accept" | "Tentative" | "Decline" => {
                if self.section == "Calendar" && calendar::is_expanded_occurrence(&v) {
                    return Err(crate::i18n::tr(EXPANDED_OCCURRENCE_MSG).into());
                }
                let target = match self.section.as_str() {
                    "Calendar" if calendar::is_invite(&v) => json!({"event":id}),
                    "Mail" if confirmed_invitation(&v) => json!({"message":id}),
                    _ => return Err(crate::i18n::tr("Select a meeting invitation first.").into()),
                };
                if self.current().provider != "outlook" {
                    return Err(crate::i18n::tr("Answering meeting invitations needs a Microsoft account.").into());
                }
                let mut options = vec!["Accept", "Tentative", "Decline"];
                options.retain(|o| *o != action);
                options.insert(0, action);
                self.dialog(
                    ui,
                    RESPOND,
                    vec![
                        choose("Response", &options),
                        field("Comment (optional)", String::new()),
                        choose("Send a response to the organizer", &["Yes", "No"]),
                    ],
                    None,
                    &["Cancel", "Send"],
                );
                self.draft_base = target;
                let subject = val(&v, "/subject");
                if !subject.is_empty() {
                    ui.set_form_title(crate::i18n::tr1("Respond to {}", &subject).into());
                }
            }
            "Aliases" | "Signature" | "Automatic replies" | "Junk email" | "Junk email options…" => {
                // The Accounts page acts on the account picked there; elsewhere on the one shown.
                let target = if self.section == "Accounts" { self.picked_account.clone() } else { self.current().id.clone() };
                let kind = if action == "Junk email options…" { "Junk email" } else { action };
                return self.open_account_setting(kind, &target, ui);
            }
            "Turn off automatic replies" => {
                if self.current().provider != "outlook" {
                    return Err(crate::autoreply::NOT_AVAILABLE.into());
                }
                ui.set_status(crate::i18n::tr("Turning off automatic replies...").into());
                return Ok(Some(json!({"op":"auto-replies","account":self.current().id,"body":{"status":"disabled"}})));
            }
            "Enable directory photos" => {
                let Some(acc) = self.accounts.iter().find(|a| a.id == self.picked_account).cloned() else {
                    return Err(crate::i18n::tr("Select an account first.").into());
                };
                if acc.provider != "outlook" {
                    return Err(crate::i18n::tr(
                        "Organisation directory photos are only available for Microsoft accounts.",
                    )
                    .into());
                }
                // Open a visible reconnect dialog so browser sign-in status, errors, and
                // Cancel are always visible to the user (localized in RTL).
                self.dialog(ui, "Enable directory photos", vec![], None, &["Cancel"]);
                ui.set_form_title(
                    crate::i18n::tr1(
                        "Enable directory photos for {}",
                        &crate::bidi::safe_address(&acc.email),
                    )
                    .into(),
                );
                ui.set_status(
                    crate::i18n::tr(
                        "Sign in with this Microsoft account in your browser to allow organisation directory photos.",
                    )
                    .into(),
                );
                return Ok(Some(json!({
                    "op": "account",
                    "body": {
                        "provider": "outlook",
                        "loginHint": acc.email,
                        "directoryConsent": true,
                        "expectedHomeId": acc.home_id
                    }
                })));
            }
            "Remove account" => {
                let Some(acc) = self.accounts.iter().find(|a| a.id == self.picked_account) else {
                    return Err(crate::i18n::tr("Select an account first.").into());
                };
                let email = acc.email.clone();
                self.dialog(ui, "Remove account", vec![], None, &["Cancel", "Remove"]);
                ui.set_status(
                    crate::i18n::tr1(
                        "Remove {} from Bareed? Its local mail, rules and unsent changes are deleted from this computer. Nothing is deleted on the server.",
                        &crate::bidi::safe_address(&email),
                    )
                    .into(),
                );
            }
            "Refresh" => {
                self.refresh(ui)?;
                if self.connected() {
                    return Ok(Some(refresh_request(&self.section, &self.current().provider)));
                }
            }
            "Next page" | "Previous page" => {
                // The buttons come back with the page (see `Loading::wait`).
                ui.set_has_next(false);
                ui.set_has_prev(false);
                self.page = if action == "Next page" {
                    self.page + 1
                } else {
                    self.page.saturating_sub(1)
                };
                self.refresh(ui)?;
            }
            "Flag custom" => {
                let target = self.list_target().ok_or(crate::i18n::tr("Select an item first."))?;
                self.dialog(ui, "Flag custom", vec![field("Due date (YYYY-MM-DD)", Local::now().date_naive().to_string())],
                    None, &["Cancel", "Flag"]);
                self.draft_base = target.job(&self.folder, Value::Null);
            }
            "Flag today" | "Flag tomorrow" | "Flag this week" | "Flag next week" | "Flag no date" | "Mark complete" | "Clear flag" => {
                let target = self.list_target().ok_or(crate::i18n::tr("Select an item first."))?;
                let change = follow_up(action, Local::now().date_naive(), None)?;
                return Ok(Some(target.job(&self.folder, change)));
            }
            "Report phishing" => {
                if id.is_empty() { return Err(crate::i18n::tr("Select a message first.").into()); }
                let microsoft = self.current().provider == "outlook";
                let job = if microsoft {
                    json!({"op":"report-phishing","id":id})
                } else {
                    let junk = self.role("junk").or_else(|| self.role("spam"))
                        .ok_or(crate::i18n::tr("Report phishing in your provider's webmail. No Junk folder is available."))?;
                    if self.folder == junk { return Err(crate::i18n::tr("Report phishing in your provider's webmail.").into()); }
                    json!({"op":"mail","id":id,"body":{"type":"move","value":junk}})
                };
                self.dialog(ui, "Report phishing", vec![], None, &["Cancel", if microsoft { "Report" } else { "Move to Junk" }]);
                self.draft_base = job;
                ui.set_status(crate::i18n::tr(if microsoft {
                    "Report this message to Microsoft as phishing? It will stay in this folder. Reports cannot be undone."
                } else {
                    "This provider requires webmail to report phishing. Move this message to Junk without sending a report?"
                }).into());
            }
            "Undo" => return Ok(Some(json!({"op":"undo-mail"}))),
            "Tomorrow 08:00" | "Monday 08:00" => {
                return Ok(Some(self.timed_job("snooze", json!(chosen_time(action, "")?))?));
            }
            "Pin" | "Unpin" | "Archive" | "Trash" | "Toggle read" | "Toggle star" | "Mark read" | "Mark unread" => {
                // The picked list row, whichever message the reading pane shows.
                let target = self.list_target().ok_or(crate::i18n::tr("Select an item first."))?;
                let source = self.picked_row().map(|i| self.entries[i].folder.as_str())
                    .filter(|f| !f.is_empty()).unwrap_or(&self.folder);
                let change = match action {
                    "Pin" | "Unpin" => json!({"type":action.to_lowercase()}),
                    "Toggle read" => json!({"type":if target.unread{"mark read"}else{"mark unread"}}),
                    "Mark read" => json!({"type":"mark read"}),
                    "Mark unread" => json!({"type":"mark unread"}),
                    "Toggle star" => json!({"type":if target.flagged{"unflag"}else{"flag"}}),
                    "Archive" => match archive_action(self.current(), source)? {
                        Some(change) => change,
                        None => {
                            ui.set_status(crate::i18n::tr("This message is already in All Mail.").into());
                            return Ok(None);
                        }
                    },
                    _ => json!({"type":"move","value":self.role("trash").ok_or(crate::i18n::tr("This mailbox has no matching destination folder"))?}),
                };
                if change["lookupInbox"] == true {
                    return Ok(Some(json!({"op":"archive-inbox","messages":target.messages})));
                }
                return Ok(Some(target.job(source, change)));
            }
            "Junk" | "Not junk" | "Block sender" | "Unblock sender" | "Never block sender" => return self.junk_command(action),
            "Retry placing" | "Discard waiting changes" => {
                if self.kind() != "Mail" || unplaced_note(&self.selected).is_empty() {
                    return Err(crate::i18n::tr("This message isn't waiting to be found on the server.").into());
                }
                let discard = action == "Discard waiting changes";
                let job = json!({"op":"placement","body":{"message":self.selected_id,"discard":discard}});
                if !discard { return Ok(Some(job)); }
                self.dialog(ui, action, vec![], None, &["Cancel", "Discard"]);
                self.draft_base = job;
                ui.set_status(crate::i18n::tr("Discard the waiting changes to this message? The next sync will show the server’s copy.").into());
            }
            "Edit time" | "Snooze" => self.dialog(ui, action, time_fields(&v["sendAt"]), None, &["Cancel", "Confirm"]),
            "Send now" | "Cancel send" | "Cancel & edit" => {
                return Ok(Some(
                    json!({"op":"schedule-change","id":id,"revision":v["revision"],"cancel":action!="Send now","edit":action=="Cancel & edit"}),
                ))
            }
            "Unsnooze" => return Ok(Some(self.timed_job("wake", Value::Null)?)),
            "Manage quick steps" => {
                let names: Vec<_> = self.current().quick_steps.iter().filter_map(|s| s["name"].as_str()).collect();
                if names.is_empty() { self.step_editor(ui, Value::Null)?; }
                else {
                    let fields = vec![choose_raw("Quick step", &names)];
                    self.dialog(ui, action, fields, None, &["Cancel", "New", "Edit", "Delete"]);
                }
            }
            "Sweep" => {
                if !self.current().folders.iter().any(|f| f.0 == self.folder && crate::store::physical_folder(&f.2, f.3)) {
                    return Err(crate::i18n::tr("Choose a physical folder to Sweep.").into());
                }
                let sender = val(&v, "/from/emailAddress/address");
                if sender.trim().is_empty() || v["folder"] != self.folder { return Err(crate::i18n::tr("Choose a sender in this folder.").into()); }
                let mut folders = self.destinations("Sweep");
                folders.sort_by_key(|f| f.2 != "trash");
                let pairs: Vec<(String, String)> = folders
                    .iter()
                    .map(|f| (f.0.clone(), crate::i18n::format_folder_name(&f.0, &f.1, &f.2)))
                    .collect();
                if pairs.is_empty() { return Err(crate::i18n::tr("No destination folder available.").into()); }
                let fields = vec![choose("Messages from this sender", &["All messages", "Keep latest", "Older than 10 days"]),
                    choose_mapped("Move to (choose Trash to delete)", &pairs), choose("Always do this for future messages", &["No", "Yes"])];
                self.draft_base = json!({"folder":self.folder,"sender":sender});
                self.dialog(ui, action, fields, None, &["Cancel", "Sweep"]);
                ui.set_form_title(crate::i18n::tr1("Sweep messages from {}", &crate::bidi::safe_address(&sender)).into());
            }
            "Edit" if self.section == "Rules" && (v["ignore"] == true || v["conditions"].as_array()
                .is_some_and(|conditions| conditions.iter().any(|c| matches!(c["field"].as_str(), Some("conversationId" | "reference"))))) => {
                return Err(crate::i18n::tr("Disable or delete this Ignore rule and create a new one from Mail.").into());
            }
            "Edit" if self.section == "Rules" && v["sweep"].is_object() => {
                return Err(crate::i18n::tr("Disable or delete this Sweep rule and create a new one from Mail.").into());
            }
            "Ignore conversation" => {
                let trash = self.role("trash").ok_or(crate::i18n::tr("This mailbox has no Trash folder."))?;
                self.dialog(ui, action, vec![], None, &["Cancel", "Ignore"]);
                self.draft_base = json!({"op":"ignore-conversation","id":self.row_id,"body":{"folder":self.folder,"trash":trash}});
                ui.set_status(crate::i18n::tr("Move this conversation in this folder and future Inbox replies to Trash? You can disable the rule in Rules.").into());
            }
            "Empty folder" | "Delete permanently" => {
                let empty = action == "Empty folder";
                let purge = self.purge_folder();
                if !empty && (!purge || id.is_empty() || v["folder"] != self.folder) { return Err(crate::i18n::tr("Choose a message in Trash or Junk.").into()); }
                let native = self.current().provider == "proton-native";
                if native && !purge { return Err(crate::i18n::tr("Choose Trash or Spam in Proton Mail.").into()); }
                self.dialog(ui, action, vec![], None, &["Cancel", if purge { "Permanently delete" } else { "Move to Trash" }]);
                self.draft_base = json!({"op":if native {"proton-purge"} else {"ribbon-delete"},"id":id,
                    "body":{"folder":self.folder,"empty":empty,"purge":purge}});
                let prompt = crate::i18n::tr1(
                    "Permanently delete \"{}\"? This cannot be undone.",
                    &crate::bidi::safe_identity(&val(&v, "/subject")),
                );
                ui.set_status(match (empty, purge, native) {
                    (true, true, true) => crate::i18n::tr("Permanently delete every message in this Proton Mail folder?"),
                    (true, true, _) => crate::i18n::tr("Permanently delete all messages cached in this folder? This cannot be undone."),
                    (true, false, _) => crate::i18n::tr("Move every message cached in this folder to Trash?"),
                    _ => prompt.as_str(),
                }.into());
            }
            _ if action.starts_with("Recent ") => {
                let id = &action["Recent ".len()..];
                let folder = self.destinations("Move").into_iter().find(|f| f.0 == id && f.0 != self.folder)
                    .ok_or(crate::i18n::tr("Folder is no longer available."))?;
                let row = self.list_target().ok_or(crate::i18n::tr("Select an item first."))?;
                return Ok(Some(row.job(&self.folder, json!({"type":"move","value":folder.0}))));
            }
            "Copy to" | "Move" | "Run on folder" => {
                if action == "Copy to" {
                    if id.is_empty() || v["pendingPurge"].is_string() { return Err(crate::i18n::tr("Select an available message first.").into()); }
                    self.draft_base = json!({"id":id});
                }
                let pairs: Vec<(String, String)> = self
                    .destinations(action)
                    .into_iter()
                    .map(|f| (f.0.clone(), crate::i18n::format_folder_name(&f.0, &f.1, &f.2)))
                    .collect();
                if pairs.is_empty() {
                    return Err(crate::i18n::tr("No folders available").into());
                }
                self.dialog(
                    ui,
                    action,
                    vec![choose_mapped("Folder", &pairs)],
                    None,
                    &["Cancel", "Apply"],
                );
            }
            "New folder" => self.dialog(
                ui,
                action,
                vec![field("Name", String::new())],
                None,
                &["Cancel", "Create"],
            ),
            "Reply with meeting" => {
                if id.is_empty() { return Err(crate::i18n::tr("Select a message first.").into()); }
                if self.current().provider != "outlook" { return Err(crate::i18n::tr("Sending meeting invitations needs a Microsoft account.").into()); }
                let (to, cc) = reply_all(&v, &self.current().email);
                let people = [to, cc].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("; ");
                self.command("New event", ui)?;
                self.fields[0].value = crate::bidi::strip_bidi_controls(&val(&v, "/subject")).into();
                if let Some(invite) = self.fields.iter_mut().find(|f| f.key == INVITE) {
                    invite.value = people.into();
                }
                ui.set_fields(model(self.fields.clone()));
            }
            "Forward as attachment" => {
                if id.is_empty() { return Err(crate::i18n::tr("Select a message first.").into()); }
                if v["hasAttachments"] == true && v["attachmentsCached"] != true {
                    return Err(crate::i18n::tr("Download this message's attachments before forwarding it.").into());
                }
                self.command("Compose", ui)?;
                self.fields[3].value = format!("Fwd: {}", crate::bidi::strip_bidi_controls(&val(&v, "/subject"))).into();
                ui.set_fields(model(self.fields.clone()));
                self.draft_base["attachedMessage"] = json!(id);
                self.compose_files.push(ComposeFile {
                    quoted_picture:false, id:"original-eml".into(), name:"Original message.eml".into(), size:0, picked:None,
                });
                self.show_compose_files(ui);
                ui.set_status(crate::i18n::tr("The attached .eml is rebuilt from the saved message when you send or save.").into());
            }
            "Compose" | "Reply" | "Reply all" | "Forward" if !self.connected() => {
                return Err(crate::i18n::tr("Add an email account before writing messages.").into());
            }
            "Compose" | "Reply" | "Reply all" | "Forward" | "Edit"
                if action != "Edit" || self.section == "Drafts" =>
            {
                if action == "Edit" && (v["delivery"].is_string() || v["sendAt"].is_number()) {
                    return Err(crate::i18n::tr("This draft is locked by its delivery status.").into());
                }
                let long = v["moreText"] == true || v["textPart"].as_u64().unwrap_or(0) > 0;
                if action == "Edit" && long && !v["editorText"].is_string() {
                    return Err(crate::i18n::tr("This draft exceeds the native editor's current size limit.").into());
                }
                self.editing = if action == "Edit" {
                    id.clone()
                } else {
                    String::new()
                };
                self.draft_base = match action {
                    "Reply" => json!({"replySource":id,"replyMethod":"reply"}),
                    "Reply all" => {
                        let (_, cc) = reply_all(&v, &self.current().email);
                        json!({"replySource":id,"replyMethod":"replyAll","cc":cc})
                    }
                    "Edit" => v.clone(),
                    "Forward" => {
                        if v["hasAttachments"] == true && v["attachmentsCached"] != true {
                            return Err(crate::i18n::tr("Download this message's attachments before forwarding it.").into());
                        }
                        json!({"forwardSource":id})
                    }
                    _ => json!({}),
                };
                let (to, subject, body) = match action {
                    "Edit" => (
                        crate::bidi::strip_bidi_controls(&val(&v, "/to")),
                        crate::bidi::strip_bidi_controls(&val(&v, "/subject")),
                        v["editorText"].as_str().map(str::to_owned).unwrap_or_else(|| val(&v, "/body")),
                    ),
                    "Reply" => (
                        crate::bidi::strip_bidi_controls(
                            v.pointer("/replyTo/0/emailAddress/address")
                                .and_then(Value::as_str)
                                .unwrap_or(&val(&v, "/from/emailAddress/address")),
                        ),
                        format!("Re: {}", crate::bidi::strip_bidi_controls(&val(&v, "/subject"))),
                        String::new(),
                    ),
                    "Reply all" => (
                        crate::bidi::strip_bidi_controls(&reply_all(&v, &self.current().email).0),
                        format!("Re: {}", crate::bidi::strip_bidi_controls(&val(&v, "/subject"))),
                        String::new(),
                    ),
                    "Forward" => (
                        String::new(),
                        format!("Fwd: {}", crate::bidi::strip_bidi_controls(&val(&v, "/subject"))),
                        String::new(),
                    ),
                    _ => Default::default(),
                };
                if matches!(action, "Forward" | "Reply" | "Reply all") {
                    self.draft_base["quoteSource"] = json!(id);
                    if self.current().provider == "proton-native" && v["remote"].is_string() {
                        self.draft_base["protonParent"] = v["remote"].clone();
                        self.draft_base["protonAction"] = json!(match action {
                            "Reply all" => 1,
                            "Forward" => 2,
                            _ => 0,
                        });
                    }
                }
                let prefilled_init = if matches!(action, "Forward" | "Reply" | "Reply all") {
                    let acct = self.current().id.clone();
                    let src_pol = self.source_record_avatar_policy(&acct, &id, &v);
                    let src_sender = val(&v, "/from/emailAddress/address");
                    let src_own_from = self.is_own_account_address(&acct, &src_sender);
                    ComposePrefilledInit::FromSource(acct, id.clone(), src_pol, src_sender, src_own_from)
                } else if action == "Edit" {
                    self.restore_draft_provenance(&v)
                } else {
                    ComposePrefilledInit::None
                };
                let body = signed_body(action, &body, self.current());
                self.editor = crate::compose::Editor::open(&body, &self.draft_base);
                self.dialog_with_prefilled(
                    ui,
                    "New message",
                    vec![
                        field("To", to),
                        field("Cc", crate::bidi::strip_bidi_controls(&val(&self.draft_base, "/cc"))),
                        field("Bcc", crate::bidi::strip_bidi_controls(&val(&self.draft_base, "/bcc"))),
                        field("Subject", subject),
                    ],
                    Some(body),
                    &["Cancel", "Save draft", "Send later", "Send"],
                    prefilled_init,
                );
                // Forwarded files and a draft's own files start out attached.
                if matches!(action, "Forward" | "Edit") {
                    let pictures=self.editor.pictures();
                    self.compose_files = v["attachmentList"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .map(|a| ComposeFile {
                            quoted_picture: a["inline"]==true && !pictures.contains(&val(a,"/id"))
                                && (action=="Forward" || self.draft_base["quoted"]==true),
                            id: val(a, "/id"),
                            name: val(a, "/name"),
                            size: a["size"].as_u64().unwrap_or(0),
                            picked: None,
                        })
                        .collect();
                    self.compose_bytes = self.compose_files.iter().map(|f| f.size).sum();
                }
                ui.set_has_quote(self.draft_base["quoteSource"].is_string() || self.draft_base["quoted"] == true);
                ui.set_form_attach(true);
                self.show_compose_files(ui);
                self.refresh_recipient_chips(ui);
                if action == "Forward" {
                    let skipped: Vec<String> = v["attachmentsSkipped"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|n| n.as_str().map(str::to_owned))
                        .collect();
                    if !skipped.is_empty() {
                        ui.set_status(
                            crate::i18n::tr1("Not included: {}", &skipped.join(" ")).into(),
                        );
                    }
                }
            }
            "Delete" => {
                if self.section == "Calendar" && calendar::is_expanded_occurrence(&v) {
                    return Err(crate::i18n::tr(EXPANDED_OCCURRENCE_MSG).into());
                }
                // The row picked now, even if its detail has not arrived:
                // the dialog deletes this item and no other.
                let target = delete_target(&self.entries, &self.row_id, self.row_child, &id);
                self.dialog(
                    ui,
                    "Delete selected item?",
                    vec![],
                    None,
                    &["Cancel", "Delete"],
                );
                self.delete_target = Some((self.kind().to_owned(), target));
            }
            "Complete" => {
                return Ok(Some(complete_task(&id, &v)));
            }
            "Toggle" => {
                let mut rule = v;
                rule["enabled"] = json!(rule["enabled"] != true);
                rule["id"] = json!(id);
                return Ok(Some(json!({"op":"rule","body":rule})));
            }
            "Add account" => {
                self.setup_email.clear();
                self.dialog(
                    ui,
                    "Add account",
                    vec![field("Email address", String::new())],
                    None,
                    &["Cancel", "Advanced setup", "Continue"],
                );
                ui.set_status(crate::i18n::tr("Enter your email address. Bareed finds the right settings.").into());
            }
            "New" | "Edit" => {
                self.editing = if action == "Edit" { id } else { String::new() };
                let v = if action == "Edit" { v } else { Value::Null };
                if action == "Edit" && self.kind() == "calendar" {
                    if calendar::is_expanded_occurrence(&v) {
                        return Err(crate::i18n::tr(EXPANDED_OCCURRENCE_MSG).into());
                    }
                    if v["recurrence"].is_object() || v["seriesMasterId"].is_string() {
                        return Err(crate::i18n::tr("Recurring series need the existing calendar editor.").into());
                    }
                }
                // Times are edited as local date + clock times, like Outlook.
                let existing = if action == "Edit" { calendar::event_in(&Local, v.clone()) } else { None };
                let all_day = existing.as_ref().is_some_and(calendar::is_all_day);
                let ymd = |d: NaiveDate| d.format("%Y-%m-%d").to_string();
                let slot = self.new_event_slot.take();
                let (date, start, end_date, end) = match &existing {
                    Some(e) => (
                        ymd(e.start.date()),
                        e.start.format("%H:%M").to_string(),
                        // All-day events end at midnight after their last day; show that day.
                        ymd(if all_day { e.end.date() - chrono::Duration::days(1) } else { e.end.date() }),
                        e.end.format("%H:%M").to_string(),
                    ),
                    None => match slot {
                        Some((d, hour)) if hour < 23 => (
                            ymd(d),
                            format!("{hour:02}:00"),
                            ymd(d),
                            format!("{:02}:00", hour + 1),
                        ),
                        Some((d, _)) => (
                            ymd(d),
                            "23:00".into(),
                            ymd(d + chrono::Duration::days(1)),
                            "00:00".into(),
                        ),
                        None => (ymd(self.day), "09:00".into(), ymd(self.day), "10:00".into()),
                    },
                };
                let (name, mut fields) = match self.kind() {
                    "calendar" => {
                        let mut fields = vec![
                            field("Subject", val(&v, "/subject")),
                            field("Start date (YYYY-MM-DD)", date),
                            field("Starts (HH:MM)", start),
                            field("End date (YYYY-MM-DD)", end_date),
                            field("Ends (HH:MM)", end),
                            field("Location", val(&v, "/location/displayName")),
                            choose("All day", if all_day { &["Yes", "No"] } else { &["No", "Yes"] }),
                        ];
                        let reminders: Vec<&str> = calendar::REMINDERS.iter().map(|r| r.0).collect();
                        fields.push(choose_value("Reminder", &reminders, calendar::reminder_choice(&v)));
                        // Only the organizer invites people; an attendee's copy has no say.
                        let attendees = calendar::attendee_line(&v);
                        if v["isOrganizer"] != false {
                            fields.push(field(INVITE, attendees.clone()));
                        }
                        self.draft_base = json!({"attendees":attendees});
                        // A new event goes to the calendar picked here; an existing one stays put.
                        // Labels never repeat, so the choice maps back to one
                        // calendar ID, and they are the sidebar's labels.
                        let writable = self
                            .cal_range
                            .as_ref()
                            .map(|r| calendar::writable_labels(&r.calendars))
                            .or_else(|| self.month.as_ref().map(|m| calendar::writable_labels(&m.calendars)))
                            .unwrap_or_default();
                        if action == "New" && writable.len() > 1 {
                            let names: Vec<&str> = writable.iter().map(|(_, l)| l.as_str()).collect();
                            let default = writable.iter().position(|(c, _)| c.default).unwrap_or(0);
                            fields.push(choose_raw_value("Calendar", &names, writable[default].1.clone()));
                            self.draft_base["calendars"] = json!(writable.iter().map(|(c, _)| c.id.clone()).collect::<Vec<_>>());
                            self.draft_base["calendarLabels"] = json!(writable.iter().map(|(_, l)| l.clone()).collect::<Vec<_>>());
                        }
                        ("Event", fields)
                    }
                    "people" => (
                        "Contact",
                        vec![
                            field("Name", val(&v, "/displayName")),
                            field("Email", val(&v, "/emailAddresses/0/address")),
                            field("Company", val(&v, "/companyName")),
                        ],
                    ),
                    "tasks" => (
                        "Task",
                        vec![
                            field("Title", val(&v, "/title")),
                            field(
                                "Due date (YYYY-MM-DD)",
                                val(&v, "/dueDateTime/dateTime").chars().take(10).collect(),
                            ),
                        ],
                    ),
                    "Rules" => (
                        if action == "Edit" {
                            "Edit rule"
                        } else {
                            "New rule"
                        },
                        vec![
                            field("Rule name", String::new()),
                            choose(
                                "Match field",
                                &[
                                    "subject",
                                    "sender",
                                    "to",
                                    "cc",
                                    "body",
                                    "category",
                                    "importance",
                                    "attachments",
                                ],
                            ),
                            choose(
                                "Match type",
                                &["wildcard", "contains", "equals", "starts with", "ends with"],
                            ),
                            field("Pattern", String::new()),
                            choose(
                                "Action",
                                &[
                                    "mark read",
                                    "flag",
                                    "unflag",
                                    "mark unread",
                                    "move",
                                    "categorize",
                                ],
                            ),
                            field("Destination folder or category", String::new()),
                        ],
                    ),
                    _ => return Ok(None),
                };
                if name == "Edit rule" {
                    let target = val(&v, "/actions/0/value");
                    let is_move = v["actions"][0]["type"] == "move";
                    let pairs = self.rule_folder_pairs();
                    if is_move && !pairs.is_empty() {
                        fields[5] = choose_mapped_value(
                            "Destination folder or category",
                            &pairs,
                            &target,
                        );
                    }
                    let current = [
                        val(&v, "/name"),
                        val(&v, "/conditions/0/field"),
                        val(&v, "/conditions/0/op"),
                        val(&v, "/conditions/0/value"),
                        val(&v, "/actions/0/type"),
                        target,
                    ];
                    for (field, value) in fields.iter_mut().zip(current) {
                        if field.choice_keys.row_count() > 0 {
                            field.value_key = value.clone().into();
                            field.value = display_choice_for_key(field, &value).into();
                        } else {
                            field.value = value.into();
                        }
                    }
                }
                self.dialog(ui, name, fields, None, &["Cancel", "Save"]);
                if name == "Contact" {
                    let cname = val(&v, "/displayName");
                    let caddr = val(&v, "/emailAddresses/0/address");
                    ui.set_form_contact_photo(true);
                    ui.set_contact_photo_initials(avatar::initials(&cname, &caddr).into());
                    if let Some(b64) = v["photoPng"].as_str().filter(|s| !s.is_empty()) {
                        if let Ok(bytes) = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64) {
                            if let Ok(decoded) = avatar::decode_photo(&bytes) {
                                ui.set_contact_photo_preview(decoded.to_slint_image());
                                ui.set_contact_has_photo(true);
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        Ok(None)
    }
    pub fn submit(&mut self, action: &str, ui: &Desktop) -> Result<Option<Value>> {
        // Retire the old browser before re-reading the editable address or
        // provider. A retry can now lead to a different setup flow.
        if self.sign_in.is_some() && matches!(action, "Sign in with Google" | "Continue")
            && !self.cancel_sign_in(ui)
        {
            return Ok(None);
        }
        if self.sign_in.is_none() {
            ui.set_sign_in_status("".into());
        }
        if action == "Cancel" {
            self.close_form(ui);
            ui.set_status("".into());
            self.refresh(ui)?;
            return Ok(None);
        }
        let form = ui.get_form().to_string();
        if form == "New message" && self.attaching == 0 {
            // A picture deleted by an edit not yet reported must leave the plan too.
            self.edit_body(ui.get_editor_body().as_str(), ui);
        }
        let f = |i| self.form_value(i);
        let id = self.selected_id.clone();
        let mut body = match form.as_str() {
            "Manage quick steps" => {
                let step = self.current().quick_steps.iter().find(|step| step["name"] == f(0)).cloned().ok_or(crate::i18n::tr("Step no longer available."))?;
                if action == "Delete" { return Ok(Some(json!({"op":"remove-step","id":step["id"]}))); }
                self.step_editor(ui, if action == "New" { Value::Null } else { step })?;
                return Ok(None);
            }
            "Quick step" => {
                let folder = self.destination_id(&form, &f(2))?;
                let mut step = json!({"name":f(0),"first":f(1),"destination":folder});
                if self.draft_base["id"].is_string() { step["id"] = self.draft_base["id"].clone(); }
                return Ok(Some(json!({"op":"save-step","body":step})));
            }
            "Sweep" => {
                let mut spec = self.draft_base.clone();
                spec["destination"] = json!(self.destination_id(&form, &f(1))?);
                spec["scope"] = json!(f(0));
                spec["always"] = json!(f(2) == "Yes");
                return Ok(Some(json!({"op":"sweep","body":spec})));
            }
            "Flag custom" => {
                let due = NaiveDate::parse_from_str(f(0).trim(), "%Y-%m-%d").map_err(|_| crate::i18n::tr("Enter a date as YYYY-MM-DD."))?;
                let mut job = self.draft_base.clone();
                let change = follow_up("Flag custom", Local::now().date_naive(), Some(due))?;
                if job["op"] == "conversation" { job["body"]["action"] = change; } else { job["body"] = change; }
                return Ok(Some(job));
            }
            "Report phishing" => {
                if !matches!((action, self.draft_base["op"].as_str()),
                    ("Report", Some("report-phishing")) | ("Move to Junk", Some("mail"))) {
                    return Err(crate::i18n::tr("Confirm the action first.").into());
                }
                return Ok(Some(self.draft_base.clone()));
            }
            "Edit time" | "Snooze" => {
                let at = chosen_time(&f(0), &f(1))?;
                if form == "Snooze" {
                    return Ok(Some(self.timed_job("snooze", json!(at))?));
                }
                return Ok(Some(
                    json!({"op":"schedule-change","id":id,"revision":self.selected["revision"],"at":at}),
                ));
            }
            "Print calendar" => {
                let week = f(0) != "Selected day";
                return Ok(Some(json!({
                    "op": "print-calendar",
                    "body": {"day": self.day.format("%Y-%m-%d").to_string(), "week": week}
                })));
            }
            "Copy to" | "Move" | "Run on folder" => {
                let target = self.destination_id(&form, &f(0))?;
                if form == "Copy to" {
                    let id = val(&self.draft_base, "/id");
                    if id.is_empty() { return Err(crate::i18n::tr("Select a message first.").into()); }
                    return Ok(Some(json!({"op":"copy-message","id":id,"body":{"value":target}})));
                }
                if form == "Move" {
                    let row = self.list_target().ok_or(crate::i18n::tr("Select an item first."))?;
                    return Ok(Some(row.job(&self.folder, move_action(self.current(), &target))));
                }
                return Ok(Some(
                    json!({"op":"run","body":{"folder":target,"apply":true}}),
                ));
            }
            "New folder" => return Ok(Some(json!({"op":"folder","body":{"name":f(0)}}))),
            "Delete selected item?" => {
                let (kind, target) = self.delete_target.clone().ok_or(crate::i18n::tr("Select an item first."))?;
                return Ok(Some(
                    json!({"op":if kind=="Rules"{"remove-rule"}else{"remove-item"},"kind":kind,"id":target}),
                ))
            }
            "New message" => {
                if self.attaching > 0 {
                    return Err(crate::i18n::tr("Wait for the files to finish attaching.").into());
                }
                // Ctrl+Enter asks to "Send": once a send time is being
                // chosen, that is the Schedule button, never sending now.
                let action = if action == "Send" && self.fields.len() > 4 { "Schedule" } else { action };
                if action == "Send later" {
                    self.fields.extend(time_fields(&Value::Null));
                    ui.set_fields(model(self.fields.clone()));
                    ui.set_form_title(crate::i18n::tr("Schedule send").into());
                    ui.set_form_actions(strings(&["Cancel", "Save draft", "Back", "Schedule"]));
                    self.show_compose_files(ui);
                    if self.current().provider != "outlook" {
                        ui.set_status(crate::i18n::tr("Keep Bareed open to send on time. Otherwise it sends on next start.").into());
                    }
                    return Ok(None);
                }
                if action == "Back" {
                    self.fields.truncate(4);
                    ui.set_fields(model(self.fields.clone()));
                    self.show_compose_files(ui);
                    ui.set_form_title(crate::i18n::tr("New message").into());
                    ui.set_form_actions(strings(&["Cancel", "Save draft", "Send later", "Send"]));
                    ui.set_status("".into());
                    return Ok(None);
                }
                let mut d = self.draft_base.clone();
                if action == "Schedule" {
                    d["sendAt"] = json!(chosen_time(&f(4), &f(5))?);
                }
                // Ids only: picked files' bytes stay off the UI thread, and the
                // job refuses a plan naming a file that is not there.
                d["attachmentPlan"] = json!(self
                    .compose_files
                    .iter()
                    .map(|f| match f.picked {
                        Some(_) => json!({"new":f.id}),
                        None => json!({"keep":f.id}),
                    })
                    .collect::<Vec<_>>());
                d["to"] = json!(f(0));
                d["cc"] = json!(f(1));
                d["bcc"] = json!(f(2));
                d["subject"] = json!(f(3));
                d["body"] = json!(ui.get_editor_body().as_str());
                self.editor.edited(ui.get_editor_body().as_str());
                self.editor.save(&mut d);
                d["quoted"] = json!(ui.get_has_quote());
                if let Some(prov) = self.export_compose_provenance() {
                    d["avatarProvenance"] = prov;
                } else if let Some(obj) = d.as_object_mut() {
                    obj.remove("avatarProvenance");
                }
                if !self.editing.is_empty() {
                    d["id"] = json!(self.editing);
                }
                return Ok(Some(
                    json!({"op":if matches!(action,"Send"|"Schedule"){"send"}else{"draft"},
                        "edited":self.draft_base["deliveryNote"].is_string(),"body":d}),
                ));
            }
            "Enable directory photos" => {
                let Some(acc) = self.accounts.iter().find(|a| a.id == self.picked_account).cloned() else {
                    return Err(crate::i18n::tr("Select an account first.").into());
                };
                if acc.provider != "outlook" {
                    return Err(crate::i18n::tr(
                        "Organisation directory photos are only available for Microsoft accounts.",
                    )
                    .into());
                }
                // Open a visible reconnect dialog so browser sign-in status, errors, and
                // Cancel are always visible to the user (localized in RTL).
                self.dialog(ui, "Enable directory photos", vec![], None, &["Cancel"]);
                ui.set_form_title(
                    crate::i18n::tr1(
                        "Enable directory photos for {}",
                        &crate::bidi::safe_address(&acc.email),
                    )
                    .into(),
                );
                ui.set_status(
                    crate::i18n::tr(
                        "Sign in with this Microsoft account in your browser to allow organisation directory photos.",
                    )
                    .into(),
                );
                return Ok(Some(json!({
                    "op": "account",
                    "body": {
                        "provider": "outlook",
                        "loginHint": acc.email,
                        "directoryConsent": true,
                        "expectedHomeId": acc.home_id
                    }
                })));
            }
            "Remove account" => {
                return Ok(Some(json!({"op":"remove-account","account":self.picked_account})));
            }
            "Discard waiting changes" | "Ignore conversation" | "Empty folder" | "Delete permanently" => {
                let expected = if form == "Discard waiting changes" { "Discard" }
                    else if form == "Ignore conversation" { "Ignore" }
                    else if self.draft_base["body"]["purge"] == true { "Permanently delete" } else { "Move to Trash" };
                if action != expected { return Err(crate::i18n::tr("Confirm the action first.").into()); }
                return Ok(Some(self.draft_base.clone()));
            }
            "Aliases" => {
                if self.alias_saving.contains_key(&self.settings_account) {
                    return Err(crate::i18n::tr("Wait for the previous aliases save to finish.").into());
                }
                let pending = ui.get_alias_input().to_string();
                if !pending.trim().is_empty() && !self.add_alias(&pending, ui) {
                    return Ok(None);
                }
                return Ok(Some(json!({
                    "op": "aliases",
                    "account": self.settings_account,
                    "body": {"aliases": self.alias_edit},
                })));
            }
            "Signature" => {
                let text = crate::signature::Signature::clean(ui.get_editor_body().as_str());
                return Ok(Some(json!({"op":"signature","account":self.settings_account,
                    "body":{"text":text,"newMessages":f(0) != "No","replies":f(1) != "No"}})));
            }
            "Junk email" => {
                if self.junk_saving.contains(&self.settings_account) {
                    return Err(crate::i18n::tr("Wait for the previous Junk email settings save to finish.").into());
                }
                let blocked_text = f(0);
                let safe_text = f(1);
                let Some(edit) = self.junk_edit.as_ref() else {
                    return Ok(Some(json!({"op":"junk-senders","account":self.settings_account,"body":{"blocked":blocked_text,"safe":safe_text}})));
                };
                match apply_junk_form_action(edit, action, &blocked_text, &safe_text)? {
                    JunkFormOutcome::Page(next) => {
                        self.junk_edit = Some(next);
                        if let Some(acc) = self.accounts.iter().find(|a| a.id == self.settings_account).cloned() {
                            self.show_junk_page(&acc.email, &acc.provider, ui);
                        }
                        return Ok(None);
                    }
                    JunkFormOutcome::Save(senders, version) => {
                        // Do not mutate self.junk_edit before the save succeeds;
                        // a failed/busy Save retry keeps the original page slice.
                        return Ok(Some(json!({"op":"junk-senders","account":self.settings_account,
                            "body":{"blocked":senders.blocked,"safe":senders.safe,"version":version}})));
                    }
                }
            }
            "Automatic replies" => {
                let change = auto_reply_change(&self.fields, ui.get_editor_body().as_str(), &self.draft_base)?;
                return Ok(Some(json!({"op":"auto-replies","account":self.settings_account,"body":change})));
            }
            "Add account" => {
                let email = f(0);
                if action == "Advanced setup" {
                    self.setup_email = crate::junk::normalize_address(&email).unwrap_or_else(|| email.trim().to_owned());
                    self.dialog(
                        ui,
                        "Advanced setup",
                        vec![choose_raw("Account type", &[MICROSOFT, "Google", "IMAP / SMTP", "Proton Mail Bridge", "Proton Mail"])],
                        None,
                        &["Cancel", "Continue"],
                    );
                    return Ok(None);
                }
                let (normalized, kind) = add_account_plan(&email)?;
                self.setup_email = normalized.clone();
                return match kind {
                    Preset::Microsoft => Ok(Some(
                        json!({"op":"account","body":{"provider":"outlook","loginHint":normalized}}),
                    )),
                    Preset::Proton => {
                        self.proton_form(ui);
                        Ok(None)
                    }
                    Preset::Imap(settings) if settings["imapHost"] == "imap.gmail.com" => {
                        self.google_setup(ui);
                        Ok(None)
                    }
                    Preset::Imap(settings) => {
                        self.setup_form("IMAP / SMTP", &settings, false, ui);
                        Ok(None)
                    }
                    Preset::Unknown => {
                        ui.set_status(crate::i18n::tr("Looking up settings for this address...").into());
                        Ok(Some(json!({"op":"autoconfig","body":{"email":normalized}})))
                    }
                };
            }
            "Advanced setup" => {
                return match f(0).as_str() {
                    "Proton Mail" => { self.proton_form(ui); Ok(None) }
                    "Google" => {
                        self.google_setup(ui);
                        Ok(None)
                    }
                    MICROSOFT => Ok(Some(
                        json!({"op":"account","body":{"provider":"outlook","loginHint":self.setup_email}}),
                    )),
                    kind => {
                        // Manual setup: show every field, prefilled only with guesses.
                        let guess = if kind == "Proton Mail Bridge" { json!({}) } else { guess_servers(&self.setup_email) };
                        self.setup_form(kind, &guess, true, ui);
                        Ok(None)
                    }
                };
            }
            "Proton Mail" => {
                if f(0).is_empty() || self.fields[1].value.is_empty() {
                    return Err(crate::i18n::tr("Enter your Proton username and password.").into());
                }
                return Ok(Some(
                    json!({"op":"account","body":{"provider":"proton-native","email":f(0),
                    "password":self.fields[1].value.as_str()}}),
                ));
            }
            "Google" => {
                self.setup_email = f(0);
                if action == "Use an app password instead" {
                    if let Preset::Imap(settings) = preset("gmail.com") {
                        self.setup_form("IMAP / SMTP", &settings, false, ui);
                    }
                    return Ok(None);
                }
                return Ok(Some(json!({"op":"account","body":{"provider":"imap","google":true,"loginHint":self.setup_email}})));
            }
            "IMAP / SMTP" | "Proton Mail Bridge" => {
                let values = self.setup_values();
                match action {
                    "Back" => {
                        let email = val(&values, "/email");
                        self.close_form(ui);
                        self.command("Add account", ui)?;
                        if let Some(f) = self.fields.get_mut(0) {
                            f.value = email.into();
                            ui.set_fields(model(self.fields.clone()));
                        }
                        return Ok(None);
                    }
                    "Server settings" => {
                        let kind = form.clone();
                        self.setup_form(&kind, &values, true, ui);
                        return Ok(None);
                    }
                    _ => {}
                }
                for (key, msg) in [
                    ("email", crate::i18n::tr("Enter your email address.")),
                    ("password", crate::i18n::tr("Enter your password.")),
                    ("imapHost", crate::i18n::tr("Enter the incoming (IMAP) server.")),
                    ("smtpHost", crate::i18n::tr("Enter the outgoing (SMTP) server.")),
                ] {
                    if val(&values, &format!("/{key}")).trim().is_empty() {
                        return Err(msg.into());
                    }
                }
                let mut config = json!({"provider":if form == "Proton Mail Bridge" {"proton"} else {"imap"}});
                let is_proton = form == "Proton Mail Bridge";
                for key in ["email", "username", "password", "imapHost", "imapPort", "imapTls", "smtpHost", "smtpPort", "smtpTls", "certificateFile", "carddavUrl"] {
                    if key == "carddavUrl" && (is_proton || val(&values, "/carddavUrl").trim().is_empty()) {
                        continue;
                    }
                    if !values[key].is_null() {
                        config[key] = values[key].clone();
                    }
                }
                if val(&config, "/username").is_empty() {
                    config["username"] = config["email"].clone();
                }
                return Ok(Some(json!({"op":"account","body":config})));
            }
            "New rule" | "Edit rule" => {
                let mut change = json!({"type":f(4)});
                if f(4) == "move" {
                    let picked = f(5);
                    let target = self
                        .current()
                        .folders
                        .iter()
                        .find(|v| v.0 == picked)
                        .or_else(|| self.current().folders.iter().find(|v| v.1 == picked))
                        .ok_or(crate::i18n::tr("Enter an existing folder name"))?;
                    change = move_action(self.current(), &target.0);
                }
                if f(4) == "categorize" {
                    change["value"] = json!(f(5));
                }
                let mut rule = if form == "Edit rule" {
                    self.selected.clone()
                } else {
                    json!({"mode":"all","enabled":true,"stop":false,"exceptions":[],"actions":[{}],"conditions":[{}]})
                };
                rule["name"] = json!(f(0));
                rule["conditions"][0] = json!({"field":f(1),"op":f(2),"value":f(3)});
                rule["actions"][0] = change;
                return Ok(Some(json!({"op":"rule","body":rule})));
            }
            "Event" => {
                let (start, end) = event_times(&f(1), &f(2), &f(3), &f(4), f(6) == "Yes")?;
                let mut event = json!({"title":f(0),"start":start,"end":end,"location":f(5),"allDay":f(6) == "Yes"});
                let named = |key: &str| {
                    self.fields
                        .iter()
                        .position(|f| f.key == key)
                        .map(|i| self.form_value(i))
                };
                if let Some(choice) = named("Reminder") {
                    let minutes = calendar::REMINDERS.iter().find(|r| r.0 == choice).map(|r| r.1);
                    // An unlisted lead time (set in Outlook) is kept as it is.
                    if let Some(m) = minutes {
                        event["reminder"] = json!(m);
                    }
                }
                if let Some(line) = named(INVITE) {
                    // Unchanged attendees are left out, so an edit keeps their responses.
                    if line != val(&self.draft_base, "/attendees") {
                        event["attendees"] = json!(line);
                    }
                }
                if let Some(i) = self.fields.iter().position(|f| f.key == "Calendar") {
                    let picked = self.form_value(i);
                    match picked_calendar(&self.draft_base, &picked) {
                        Some(id) => event["calendar"] = json!(id),
                        None => return Err(crate::i18n::tr("Pick a calendar for the event.").into()),
                    }
                }
                event
            }
            RESPOND => {
                let response = match f(0).as_str() {
                    "Accept" => "accept",
                    "Tentative" => "tentativelyAccept",
                    _ => "decline",
                };
                let mut body = self.draft_base.clone();
                body["response"] = json!(response);
                body["comment"] = json!(f(1));
                body["sendResponse"] = json!(f(2) != "No");
                return Ok(Some(json!({"op":"rsvp","body":body})));
            }
            "Contact" => {
                if self.contact_photo_picking || ui.get_form_contact_photo_busy() {
                    return Err(crate::i18n::tr("Wait for the photo to finish loading.").into());
                }
                let email = f(1);
                let mut body = json!({"name":f(0),"email":email,"company":f(2)});
                if let Some(photo) = &self.contact_photo_png {
                    body["photoPng"] = json!(photo);
                }
                body
            }
            "Task" => {
                json!({"title":f(0),"due":f(1),"done":!self.editing.is_empty()&&self.selected["status"]=="completed"})
            }
            _ => return Ok(None),
        };
        if !self.editing.is_empty() {
            body["id"] = json!(self.editing);
        }
        Ok(Some(json!({"op":"item","kind":self.kind(),"body":body})))
    }
    fn google_setup(&mut self, ui: &Desktop) {
        self.dialog(ui, "Google", vec![field("Email address", self.setup_email.clone())], None,
            &["Cancel", "Sign in with Google", "Use an app password instead"]);
    }
    /// Password step of account setup. Known settings show only email and
    /// password; `full` (or anything missing) shows every server field.
    fn setup_form(&mut self, kind: &str, preset: &Value, full: bool, ui: &Desktop) {
        let proton = kind == "Proton Mail Bridge";
        let mut settings = if proton {
            json!({"imapHost":"127.0.0.1","imapPort":"1143","imapTls":"STARTTLS",
                   "smtpHost":"127.0.0.1","smtpPort":"1025","smtpTls":"STARTTLS"})
        } else {
            json!({"imapPort":"993","imapTls":"TLS","smtpPort":"465","smtpTls":"TLS"})
        };
        for (k, v) in preset.as_object().into_iter().flatten() {
            if !(v.is_string() && v.as_str() == Some("")) {
                settings[k] = v.clone();
            }
        }
        if val(&settings, "/email").is_empty() {
            settings["email"] = json!(self.setup_email);
        }
        if val(&settings, "/username").is_empty() {
            settings["username"] = settings["email"].clone();
        }
        let known = !val(&settings, "/imapHost").is_empty() && !val(&settings, "/smtpHost").is_empty();
        let full = full || !known;
        let security = |label: &str, v: String| {
            if v == "STARTTLS" { choose_raw(label, &["STARTTLS", "TLS"]) } else { choose_raw(label, &["TLS", "STARTTLS"]) }
        };
        let password = Field {
            secret: true,
            ..field(
                if proton { "Bridge password (shown in the Proton Mail Bridge app)" } else { "Password" },
                String::new(),
            )
        };
        let mut rows: Vec<(&'static str, Field)> = vec![("email", field("Email", val(&settings, "/email")))];
        if full {
            rows.push(("username", field("Username", val(&settings, "/username"))));
        }
        rows.push(("password", password));
        if full {
            rows.extend([
                ("imapHost", field("Incoming (IMAP) server", val(&settings, "/imapHost"))),
                ("imapPort", field("IMAP port", val(&settings, "/imapPort"))),
                ("imapTls", security("IMAP security", val(&settings, "/imapTls"))),
                ("smtpHost", field("Outgoing (SMTP) server", val(&settings, "/smtpHost"))),
                ("smtpPort", field("SMTP port", val(&settings, "/smtpPort"))),
                ("smtpTls", security("SMTP security", val(&settings, "/smtpTls"))),
            ]);
            if !proton {
                rows.push(("carddavUrl", field("CardDAV address book URL (optional)", val(&settings, "/carddavUrl"))));
            }
        }
        if proton {
            rows.push(("certificateFile", field("Bridge certificate (.pem file exported from Bridge)", String::new())));
        }
        let note = val(&settings, "/note");
        self.setup = settings;
        self.setup_keys = rows.iter().map(|r| r.0).collect();
        let actions: &[&str] = if full { &["Cancel", "Back", "Connect"] } else { &["Cancel", "Back", "Server settings", "Connect"] };
        self.dialog(ui, kind, rows.into_iter().map(|r| r.1).collect(), None, actions);
        let who = val(&self.setup, "/email");
        if !who.is_empty() {
            ui.set_form_title(crate::i18n::tr1("Connect {}", &crate::bidi::safe_address(&who)).into());
        }
        ui.set_status(
            if !note.is_empty() {
                crate::i18n::tr_str(&note)
            } else if proton {
                crate::i18n::tr("Proton Mail needs the Proton Mail Bridge app running on this computer.").to_owned()
            } else if known {
                crate::i18n::tr("Enter your password to connect.").to_owned()
            } else {
                crate::i18n::tr("Enter the incoming (IMAP) and outgoing (SMTP) server names from your email provider, then your password.").to_owned()
            }
            .into(),
        );
    }
    /// Current setup values: the hidden settings overlaid with what the form shows.
    fn setup_values(&self) -> Value {
        let mut config = self.setup.clone();
        for (key, f) in self.setup_keys.iter().zip(&self.fields) {
            config[*key] = json!(if *key == "password" { f.value.to_string() } else { f.value.trim().to_owned() });
        }
        config
    }
    /// The email-first lookup came back (or failed): continue to the password step.
    pub fn autoconfig_done(&mut self, found: std::result::Result<Value, String>, ui: &Desktop) {
        ui.set_busy(false);
        let mut settings = match found {
            Ok(v) if v["found"] == true => {
                let mut v = v;
                v["note"] = json!(crate::i18n::tr1(
                    "Found settings published by {}. Enter your password.",
                    &crate::bidi::safe_identity(&val(&v, "/source")),
                ));
                v
            }
            Ok(v) if v["imapHost"].is_string() => v,
            _ => guess_servers(&self.setup_email),
        };
        let found = settings["note"].is_string();
        if !found {
            settings["note"] = json!(crate::i18n::tr("Couldn't find settings for this address automatically. These are common defaults; check them with your email provider."));
        }
        self.setup_form("IMAP / SMTP", &settings, !found, ui);
    }
    /// Opens the signature or automatic replies settings of account `i`
    /// (from the Settings page).
    pub fn account_setting(&mut self, action: &str, i: usize, ui: &Desktop) -> Result<Option<Value>> {
        let Some(id) = self.accounts.get(i).map(|a| a.id.clone()) else {
            return Ok(None);
        };
        self.open_account_setting(action, &id, ui)
    }
    fn open_account_setting(&mut self, action: &str, id: &str, ui: &Desktop) -> Result<Option<Value>> {
        let Some(acc) = self.accounts.iter().find(|a| a.id == id).cloned() else {
            return Err(crate::i18n::tr("Select an account first.").into());
        };
        if action == "Automatic replies" {
            if acc.provider != "outlook" {
                return Err(crate::i18n::tr1(
                    "Automatic replies aren't available for {} accounts in Bareed. Set them up on your email provider's website.",
                    &provider_label(&acc.provider),
                )
                .into());
            }
            // Microsoft has the setting: read it first, off the UI thread;
            // the form opens when it arrives.
            ui.set_status(
                crate::i18n::tr1("Reading automatic replies for {}...", &crate::bidi::safe_address(&acc.email)).into(),
            );
            return Ok(Some(json!({"op":"auto-replies-read","account":acc.id})));
        }
        if action == "Aliases" {
            self.dialog(ui, "Aliases", vec![], None, &["Cancel", "Save"]);
            self.settings_account = acc.id.clone();
            let pending = self.alias_saving.get(&acc.id).cloned();
            self.alias_edit = pending.clone().unwrap_or_else(|| acc.aliases.clone());
            ui.set_alias_chips(model(
                self.alias_edit.iter().map(|s| s.as_str().into()).collect(),
            ));
            ui.set_provider_alias_chips(model(
                acc.provider_aliases
                    .iter()
                    .map(|s| s.as_str().into())
                    .collect(),
            ));
            let prov_heading = if acc.google {
                crate::i18n::tr("From Google")
            } else {
                match acc.provider.as_str() {
                    "outlook" => crate::i18n::tr("From Outlook"),
                    "proton-native" | "proton" => crate::i18n::tr("From Proton"),
                    _ => crate::i18n::tr("From your mail provider"),
                }
            };
            ui.set_provider_alias_heading(prov_heading.into());
            let sent_unverified = acc.has_unverified_sent_role();
            ui.set_alias_sent_unverified(sent_unverified);
            ui.set_alias_input("".into());
            ui.set_form_height(
                if !acc.provider_aliases.is_empty() || sent_unverified {
                    440.0
                } else {
                    360.0
                },
            );
            ui.set_form_title(
                crate::i18n::tr1("Aliases for {}", &crate::bidi::safe_address(&acc.email)).into(),
            );
            if pending.is_some() {
                ui.set_busy(true);
                ui.set_status(
                    crate::i18n::tr("Wait for the previous aliases save to finish.").into(),
                );
            }
            return Ok(None);
        }
        if action == "Junk email" {
            if self.junk_saving.contains(&acc.id) {
                return Err(crate::i18n::tr("Wait for the previous Junk email settings save to finish.").into());
            }
            self.settings_account = acc.id.clone();
            self.junk_edit = Some(crate::junk::PagedSenders::new(&acc.junk, acc.junk_version));
            self.show_junk_page(&acc.email, &acc.provider, ui);
            return Ok(None);
        }
        let yes_no = |on: bool| if on { ["Yes", "No"] } else { ["No", "Yes"] };
        let sig = &acc.signature;
        self.dialog(
            ui,
            "Signature",
            vec![
                choose("Add to new messages", &yes_no(sig.new_messages)),
                choose("Add to replies and forwards", &yes_no(sig.replies)),
            ],
            Some(sig.text.clone()),
            &["Cancel", "Save"],
        );
        self.settings_account = acc.id.clone();
        ui.set_form_title(crate::i18n::tr1("Signature for {}", &crate::bidi::safe_address(&acc.email)).into());
        ui.set_status(crate::i18n::tr("Plain text. Bareed adds it below what you write, after a \"-- \" line, and above quoted text.").into());
        Ok(None)
    }
    /// Renders the current page of `self.junk_edit` into the Junk email dialog.
    fn show_junk_page(&mut self, email: &str, provider: &str, ui: &Desktop) {
        let Some(edit) = self.junk_edit.as_ref() else { return };
        let pages = edit.page_count();
        let blocked_label = crate::junk::PagedSenders::label(JUNK_BLOCKED, edit.blocked.len(), edit.page, pages);
        let safe_label = crate::junk::PagedSenders::label(JUNK_SAFE, edit.safe.len(), edit.page, pages);
        let fields = vec![
            multiline_field(&blocked_label, edit.blocked_page()),
            multiline_field(&safe_label, edit.safe_page()),
        ];
        let mut actions = vec!["Cancel"];
        if edit.page > 0 {
            actions.push("Previous");
        }
        if edit.page + 1 < pages {
            actions.push("Next");
        }
        actions.push("Save");
        self.dialog(ui, "Junk email", fields, None, &actions);
        let shown_email = if crate::i18n::is_rtl() {
            crate::bidi::safe_address(email)
        } else {
            crate::bidi::strip_bidi_controls(email)
        };
        ui.set_form_title(crate::i18n::tr1("Junk email for {}", &shown_email).into());
        let note = if provider == "outlook" { crate::junk::MICROSOFT_NOTE } else { crate::junk::NOTE };
        ui.set_status(crate::i18n::tr(note).into());
    }
    /// The automatic replies form, filled with the setting just read for `account`.
    pub fn auto_replies_form(&mut self, account: &str, setting: &Value, ui: &Desktop) {
        use crate::autoreply::*;
        let Some(acc) = self.accounts.iter().find(|a| a.id == account).cloned() else { return };
        let status = val(setting, "/status");
        let internal = val(setting, "/internalReplyMessage");
        let external = val(setting, "/externalReplyMessage");
        // A schedule's own time zone, else the mailbox's.
        let zone = [val(setting, "/scheduledStartDateTime/timeZone"), val(setting, "/mailboxTimeZone")]
            .into_iter()
            .find(|z| !z.trim().is_empty())
            .unwrap_or_else(|| "UTC".into());
        let tomorrow = Local::now().date_naive() + chrono::Duration::days(1);
        // Both times show in that one zone, each converted from its own.
        let time = |key: &str, default: String| {
            let shown = shown_in(&setting[key], &zone);
            if shown.is_empty() { default } else { shown }
        };
        let (start, end) = (
            time("scheduledStartDateTime", format!("{} 09:00", tomorrow.format("%Y-%m-%d"))),
            time("scheduledEndDateTime", format!("{} 17:00", (tomorrow + chrono::Duration::days(7)).format("%Y-%m-%d"))),
        );
        let first = |labels: &[&'static str; 3], current: &str| {
            let mut options = labels.to_vec();
            options.retain(|o| *o != current);
            options.insert(0, labels.iter().find(|l| **l == current).copied().unwrap_or(labels[0]));
            options
        };
        let statuses = first(&STATUS_CHOICES, label(&STATUSES, &STATUS_CHOICES, &status));
        let audiences = first(&AUDIENCE_CHOICES, label(&AUDIENCES, &AUDIENCE_CHOICES, &val(setting, "/externalAudience")));
        self.dialog(
            ui,
            "Automatic replies",
            vec![
                choose("Automatic replies", &statuses),
                field(AUTO_START, start.clone()),
                field(AUTO_END, end.clone()),
                field(AUTO_ZONE, zone.clone()),
                choose("Send replies outside your organization", &audiences),
                field(AUTO_EXTERNAL, if external == internal { String::new() } else { external.clone() }),
            ],
            Some(internal.clone()),
            &["Cancel", "Save"],
        );
        self.settings_account = acc.id.clone();
        // What the form showed, and each time as Microsoft keeps it: a time
        // the user doesn't edit goes back exactly as it was, in its own zone.
        let pair = |key: &str| if parse_time(&val(setting, &format!("/{key}/dateTime"))).is_some() { setting[key].clone() } else { Value::Null };
        self.draft_base = json!({"internal":internal,"external":external,
            "start":pair("scheduledStartDateTime"),"end":pair("scheduledEndDateTime"),
            "shownStart":start,"shownEnd":end,"shownZone":zone});
        ui.set_form_title(
            crate::i18n::tr1("Automatic replies for {}", &crate::bidi::safe_address(&acc.email)).into(),
        );
        ui.set_status(crate::i18n::tr("Write the reply people in your organization get in the box below. Times are in the time zone shown, unless a time names its own zone in brackets.").into());
    }
    /// A signature, automatic replies or master categories setting was saved or
    /// read: the account list (and any open banner/dialog) use it at once.
    pub fn account_setting_saved(&mut self, account: &str, op: &str, v: &Value, ui: &Desktop) {
        if matches!(
            op,
            "categories-create" | "categories-recolor" | "categories-rename" | "categories-delete" | "categories-sync"
        ) {
            if let Ok(cats) = serde_json::from_value::<Vec<Category>>(v["categories"].clone()) {
                if account == calendar::LOCAL {
                    self.local.categories = cats;
                } else if let Some(acc) = self.accounts.iter_mut().find(|a| a.id == account) {
                    acc.categories = cats;
                }
                if ui.get_cat_manage_open() && self.current().id == account && op != "categories-sync" {
                    self.cancel_edit_category(ui);
                    self.cancel_delete_category(ui);
                }
                self.sync_category_ui(ui);
            }
            return;
        }
        let Some(acc) = self.accounts.iter_mut().find(|a| a.id == account) else { return };
        match op {
            "signature" => match serde_json::from_value(v["signature"].clone()) {
                Ok(sig) => acc.signature = sig,
                Err(_) => return,
            },
            "aliases" => {
                if !newest_aliases(&mut self.aliases_versions, account, v) {
                    return;
                }
                if let Some(arr) = v["aliases"].as_array() {
                    acc.aliases = arr
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                    if let Some(version) = v["version"].as_u64() {
                        acc.aliases_version = version;
                    }
                }
                return;
            }
            "junk-senders" | "sender" => {
                if !newest_junk_senders(&mut self.junk_versions, account, v) {
                    return;
                }
                if let Ok(junk) = serde_json::from_value::<crate::junk::Senders>(v["junk"].clone()) {
                    let prev_junk = acc.junk.clone();
                    acc.junk = junk.clone();
                    if let Some(version) = v["version"].as_u64() {
                        acc.junk_version = version;
                    }
                    self.invalidate_bimi_for_sender_change(account, &prev_junk, &junk, ui);
                }
                return;
            }
            "auto-replies" | "auto-replies-read" if v["autoReplies"].is_object() => {
                if !newest_auto_replies(&mut self.auto_reply_versions, account, v) {
                    return;
                }
                acc.auto_replies = v["autoReplies"].clone()
            }
            _ => return,
        }
        self.show_auto_replies(ui);
    }
    /// Sets initial categories for the local calendar profile before any account is connected.
    pub fn set_local_categories(&mut self, cats: Vec<Category>) {
        self.local.categories = cats;
    }
    /// Synchronizes open category menus, dialogs and visible chips with the current account.
    pub fn sync_category_ui(&self, ui: &Desktop) {
        let master = &self.current().categories;
        if ui.get_cat_manage_open() {
            ui.set_cat_manage_account(crate::bidi::safe_address(&self.current().email).into());
            ui.set_cat_manage_list(model(category_options(&[], master)));
            if missing_category(master, &ui.get_cat_edit_id()) {
                self.cancel_edit_category(ui);
            }
            if missing_category(master, &ui.get_cat_delete_id()) {
                self.cancel_delete_category(ui);
            }
        }
        let assigned = categories::names_of(&self.selected);
        if ui.get_cat_menu_open() {
            ui.set_cat_options(model(category_options(&assigned, master)));
        }
        if self.section == "Mail" && self.selected.is_object() {
            ui.set_reading_chips(detail_chips(&assigned, master));
        } else if self.section == "Calendar" && self.selected.is_object() {
            ui.set_cal_chips(detail_chips(&assigned, master));
        }
    }
    /// Toggles one category on the selected mail message or calendar event.
    /// Updates visible chips and menu checkboxes optimistically and returns
    /// the background job (offline mail queue or calendar update).
    pub fn toggle_category(&mut self, name: &str, add: bool, ui: &Desktop) -> Result<Option<Value>> {
        if let Some(reason) = self.loading.wait("Categorize") {
            return Err(reason.into());
        }
        let id = self.selected_id.clone();
        if id.is_empty() {
            return Err(crate::i18n::tr("Select an item first.").into());
        }
        if self.section == "Calendar" && calendar::is_expanded_occurrence(&self.selected) {
            return Err(crate::i18n::tr(EXPANDED_OCCURRENCE_MSG).into());
        }
        let name = categories::clean_name(name)?;
        let previous = categories::names_of(&self.selected);
        let assigned = apply_category_toggle(&previous, &name, add);
        if let Some(obj) = self.selected.as_object_mut() {
            obj.insert("categories".into(), json!(assigned));
        }
        self.last_category_toggle = Some(CategoryToggle {
            item_id: id.clone(),
            previous,
            name: name.clone(),
            added: add,
        });
        let master = self.current().categories.clone();
        ui.set_cat_options(model(category_options(&assigned, &master)));
        if self.section == "Calendar" {
            ui.set_cal_chips(detail_chips(&assigned, &master));
            return Ok(Some(json!({
                "op":"event-categories",
                "body":{"id":id,"type":if add {"categorize"} else {"uncategorize"},"value":name}
            })));
        }
        ui.set_reading_chips(detail_chips(&assigned, &master));
        Ok(Some(json!({
            "op":"mail",
            "id":id,
            "body":{"type":if add {"categorize"} else {"uncategorize"},"value":name}
        })))
    }
    pub fn take_last_category_toggle(&mut self) -> Option<CategoryToggle> {
        self.last_category_toggle.take()
    }
    /// Reverts an optimistic category toggle on the currently selected item and
    /// immediately updates visible chips and popover checkboxes.
    pub fn revert_category_toggle(&mut self, toggle: &CategoryToggle, exact_previous: bool, ui: &Desktop) {
        if self.selected_id != toggle.item_id || !self.selected.is_object() {
            return;
        }
        let current = categories::names_of(&self.selected);
        let reverted = revert_category_toggle_list(&current, toggle, exact_previous);
        if let Some(obj) = self.selected.as_object_mut() {
            obj.insert("categories".into(), json!(reverted));
        }
        self.sync_category_ui(ui);
    }
    pub fn track_category_toggle(&mut self, toggle: CategoryToggle) {
        self.pending_toggles.track(self.current().id.clone(), self.section == "Calendar", toggle);
    }
    fn overlay_pending(&self, cats: Vec<String>) -> Vec<String> {
        overlay_toggles(cats, &self.pending_toggles.clicks, &self.current().id, self.section == "Calendar", &self.selected_id)
    }
    // Called before the form/version check. The user can open an unrelated
    // editor while the worker is still waiting for Graph.
    pub fn finish_category_toggle(&mut self, account: &str, calendar: bool, toggle: &CategoryToggle, result: Option<&Value>, ui: &Desktop) {
        let Some(shown) = self.pending_toggles.finish(account, calendar, toggle, result) else { return };
        if self.current().id != account || self.selected_id != toggle.item_id
            || calendar != (self.section == "Calendar") || !self.selected.is_object()
        {
            return;
        }
        self.selected["categories"] = json!(shown);
        self.sync_category_ui(ui);
    }
    /// Opens the Manage / New Category dialog behind the Categorize menu.
    pub fn open_category_dialog(&mut self, _new_only: bool, ui: &Desktop) {
        ui.set_cat_menu_open(false);
        ui.set_cat_manage_account(crate::bidi::safe_address(&self.current().email).into());
        ui.set_cat_manage_list(model(category_options(&[], &self.current().categories)));
        self.cancel_edit_category(ui);
        self.cancel_delete_category(ui);
        ui.set_status("".into());
        ui.set_busy(self.category_ops.contains(&self.current().id));
        ui.set_cat_manage_open(true);
    }
    pub fn close_category_dialog(&mut self, ui: &Desktop) {
        self.cancel_delete_category(ui);
        ui.set_cat_manage_open(false);
        ui.set_busy(false);
        ui.set_status("".into());
    }
    pub fn pick_category_color(&self, code: &str, ui: &Desktop) {
        if let Some(p) = categories::preset(code) {
            ui.set_cat_edit_color(p.code.into());
            ui.set_cat_edit_color_label(crate::i18n::tr(p.label).into());
        }
    }
    pub fn start_edit_category(&self, id: &str, ui: &Desktop) {
        let Some(cat) = self.current().categories.iter().find(|c| c.id == id) else {
            return;
        };
        self.cancel_delete_category(ui);
        ui.set_cat_edit_id(cat.id.clone().into());
        ui.set_cat_edit_name(cat.name.clone().into());
        let code = categories::preset(&cat.color).map(|p| p.code).unwrap_or("preset0");
        self.pick_category_color(code, ui);
        ui.set_status("".into());
    }
    pub fn cancel_edit_category(&self, ui: &Desktop) {
        ui.set_cat_edit_id("".into());
        ui.set_cat_edit_name("".into());
        let next = categories::next_unused_color(&self.current().categories);
        self.pick_category_color(next, ui);
    }
    pub fn start_delete_category(&self, id: &str, ui: &Desktop) {
        let Some(cat) = self.current().categories.iter().find(|c| c.id == id) else {
            return;
        };
        ui.set_cat_delete_id(cat.id.clone().into());
        ui.set_cat_delete_name(cat.name.clone().into());
        ui.set_cat_delete_note(crate::i18n::tr(categories::DELETE_NOTE).into());
        ui.set_status("".into());
    }
    pub fn cancel_delete_category(&self, ui: &Desktop) {
        ui.set_cat_delete_id("".into());
        ui.set_cat_delete_name("".into());
        ui.set_cat_delete_note("".into());
    }
    pub fn save_category(&self, ui: &Desktop) -> Result<Option<Value>> {
        let name = categories::clean_name(ui.get_cat_edit_name().as_str())?;
        let color = categories::normalize_color(ui.get_cat_edit_color().as_str())?;
        let edit_id = ui.get_cat_edit_id().to_string();
        let account = self.current().id.clone();
        if edit_id.is_empty() {
            Ok(Some(json!({
                "op":"categories-create",
                "account":account,
                "body":{"name":name,"color":color}
            })))
        } else {
            Ok(Some(json!({
                "op":"categories-rename",
                "account":account,
                "body":{"id":edit_id,"name":name,"color":color}
            })))
        }
    }
    pub fn delete_category(&self, id: &str, ui: &Desktop) -> Result<Option<Value>> {
        if id.is_empty() {
            return Ok(None);
        }
        self.cancel_delete_category(ui);
        Ok(Some(json!({
            "op":"categories-delete",
            "account":self.current().id,
            "body":{"id":id}
        })))
    }
    /// The mail view's banner while the shown mailbox's automatic replies are on.
    fn show_auto_replies(&self, ui: &Desktop) {
        let acc = self.current();
        let now = chrono::Utc::now();
        let (text, due) = if matches!(self.section.as_str(), "Mail" | "Drafts") && self.connected() && acc.provider == "outlook" {
            (crate::autoreply::banner(&acc.email, &acc.auto_replies, now), crate::autoreply::next_change(&acc.auto_replies, now))
        } else {
            (String::new(), None)
        };
        self.auto_reply_due.set(due);
        ui.set_auto_reply_note(text.into());
    }
    /// Called by the window's timer: shows the banner again once a schedule
    /// has started or ended. Memory only, no disk.
    pub fn auto_reply_tick(&self, ui: &Desktop) {
        if self.auto_reply_due.get().is_some_and(|due| chrono::Utc::now() >= due) {
            self.show_auto_replies(ui);
        }
    }
    /// A save or send stored draft `id` at `revision`. Called as soon as the
    /// write finishes, before the refreshed copy arrives.
    pub fn draft_written(&mut self, id: &str, revision: u64) {
        let seen = self.written_drafts.entry(id.to_owned()).or_insert(0);
        *seen = (*seen).max(revision);
    }
    /// True while the shown copy of draft `id` predates its latest write.
    fn stale_draft(&self, id: &str, shown: &Value) -> bool {
        self.written_drafts.get(id).is_some_and(|&r| shown["revision"].as_u64().unwrap_or(0) < r)
    }
    pub fn failed_draft(&mut self, id: &str, revision: Option<u64>) {
        self.editing = id.into();
        self.draft_base["retrySaved"] = json!(true);
        if let Some(fields) = self.draft_base.as_object_mut() {
            fields.remove("quoteSource");
            fields.remove("forwardSource");
            fields.remove("attachedMessage");
        }
        // The next save continues from the copy this send stored.
        if let Some(revision) = revision {
            self.draft_base["revision"] = json!(revision);
        }
        // The draft now holds the files, each under the id the form knows it by.
        for f in &mut self.compose_files {
            f.picked = None;
        }
    }
    /// The reading pane's file list: names and sizes only, never the bytes.
    fn show_attachments(&self, v: &Value, ui: &Desktop) {
        ui.set_attachments(model(
            v["attachmentList"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|a| Attachment {
                    name: crate::bidi::strip_bidi_controls(&val(a, "/name")).into(),
                    size: {
                        let mut label =
                            crate::attachments::size_label(a["size"].as_u64().unwrap_or(0));
                        if let Some(status) = a["protonSignature"].as_str() {
                            label.push_str(&format!(" - {}", crate::i18n::tr_str(status)));
                        }
                        label.into()
                    },
                    risky: a["risky"] == true,
                })
                .collect(),
        ));
        // Microsoft Graph sync keeps only that files exist; they download on request.
        ui.set_attachment_download(
            v["hasAttachments"] == true && v["attachmentsCached"] != true
                && matches!(self.current().provider.as_str(), "outlook" | "proton-native"),
        );
        let skipped: Vec<String> = v["attachmentsSkipped"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|n| n.as_str().map(crate::bidi::strip_bidi_controls))
            .collect();
        ui.set_attachment_note(skipped.join(" ").into());
    }
    /// View: Show as conversations on or off; the folder lists again from
    /// its first page.
    pub fn show_conversations(&mut self, on: bool, ui: &Desktop) -> Result<()> {
        self.conversations = on;
        self.expanded.clear();
        self.page = 0;
        self.cursors.clear();
        if self.section == "Mail" {
            self.refresh(ui)?;
        }
        Ok(())
    }
    /// Cancels any in-flight or queued picture load (called when Privacy is tightened).
    pub fn cancel_pending_pictures(&self) {
        self.reader.cancel_pictures();
    }
    pub fn set_bimi(&mut self, worker: std::sync::Arc<crate::bimi::Worker>) {
        self.bimi = Some(worker);
    }
    #[cfg(test)]
    pub fn seed_test_bimi_rows(
        &mut self,
        entries: Vec<Entry>,
        rm: std::rc::Rc<slint::VecModel<Row>>,
        ui: &Desktop,
    ) {
        self.section = "Mail".into();
        self.entries = entries;
        ui.set_rows(ModelRc::from(rm.clone()));
        self.row_model = Some(rm);
        self.prune_bimi_shown();
    }
    #[cfg(test)]
    pub fn seed_test_bimi_detail(
        &mut self,
        account: &str,
        message_id: &str,
        sender_address: &str,
    ) {
        self.seed_test_bimi_detail_in_folder(account, message_id, "INBOX", sender_address);
    }
    #[cfg(test)]
    pub fn seed_test_bimi_detail_in_folder(
        &mut self,
        account: &str,
        message_id: &str,
        folder: &str,
        sender_address: &str,
    ) {
        self.detail_account = account.to_owned();
        self.selected_id = message_id.to_owned();
        self.selected = serde_json::json!({
            "id": message_id,
            "folder": folder,
            "from": { "emailAddress": { "name": "", "address": sender_address } }
        });
        *self.bimi_detail_shown.borrow_mut() = None;
        self.prune_bimi_shown();
    }
    #[cfg(test)]
    pub fn set_test_folder_role(&mut self, account: &str, folder_id: &str, role: &str) {
        if let Some(acct) = self.accounts.iter_mut().find(|a| a.id == account) {
            for (fid, _, r, _) in &mut acct.folders {
                if fid == folder_id {
                    *r = role.to_owned();
                }
            }
        }
    }
    #[cfg(test)]
    pub fn test_show_rows(&mut self, entries: Vec<Entry>, ui: &Desktop) -> Result<()> {
        let accounts = self.accounts.clone();
        let local = self.local.categories.clone();
        self.present(entries, accounts, local, (0, 0), ui)
    }
    #[cfg(test)]
    pub fn test_apply_detail_sender_avatar(&self, sender_display: &str, ui: &Desktop) {
        self.apply_detail_sender_avatar(sender_display, ui);
    }
    #[cfg(test)]
    pub fn set_test_entries(&mut self, entries: Vec<Entry>) {
        self.entries = entries;
    }
    #[cfg(test)]
    pub fn set_test_folder(&mut self, folder: &str) {
        self.folder = folder.to_owned();
    }
    pub fn set_show_sender_logos(&mut self, on: bool, ui: &Desktop) {
        self.bimi_invalidation_gen = self.bimi_invalidation_gen.saturating_add(1);
        if let Some(worker) = &self.bimi {
            worker.set_enabled(on);
            self.bimi_invalidation_gen = worker.invalidation_generation();
        }
        if !on {
            self.clear_visible_bimi_badges(ui);
        } else if self.section == "Mail" {
            self.enqueue_visible_bimi(ui);
        }
    }
    pub fn on_ask_before_pictures_changed(&mut self, ask: bool, ui: &Desktop) {
        if ask {
            if let Some(worker) = &self.bimi {
                worker.cancel_inflight_fetches();
            }
        } else if self.section == "Mail" && ui.get_show_sender_logos() {
            self.enqueue_visible_bimi(ui);
        }
    }
    /// Shared UI junk/blocked-sender eligibility check used identically across
    /// BOTH cached (`show_rows`, `apply_detail_sender_avatar`) and async
    /// (`apply_bimi_updates_at`) logo paths, evaluated against the message's own
    /// account, folder, folder role, and sender address.
    fn bimi_ui_allows_message(&self, account_id: &str, folder: &str, address: &str) -> bool {
        let norm_addr = address.trim();
        if norm_addr.is_empty() {
            return false;
        }
        let Some(acct) = self.accounts.iter().find(|a| a.id == account_id) else {
            return false;
        };
        let eff_folder = if folder.is_empty() {
            if account_id == self.current().id {
                self.folder.as_str()
            } else {
                ""
            }
        } else {
            folder
        };
        let (folder_name, folder_role) = acct
            .folders
            .iter()
            .find(|(fid, _, _, _)| fid == eff_folder)
            .map(|(_, name, role, _)| (name.as_str(), role.as_str()))
            .unwrap_or(("", ""));
        let provider = if acct.receiving_provider != crate::pictures::ReceivingProvider::Generic {
            acct.receiving_provider
        } else {
            crate::pictures::ReceivingProvider::from_account_config(&json!({
                "provider": acct.provider
            }))
        };
        if crate::bimi::is_bimi_junk_folder(eff_folder, folder_name, folder_role, provider) {
            return false;
        }
        if acct.junk.is_blocked(norm_addr) {
            return false;
        }
        true
    }
    /// True if the reading pane currently displays `(account, message_id)` —
    /// checked primarily via `bimi_detail_shown` so an already-displayed reader
    /// badge remains tracked even when `selected_id` is temporarily cleared
    /// during a conversation toggle.
    fn detail_matches_bimi(&self, account: &str, message_id: &str) -> bool {
        if self
            .bimi_detail_shown
            .borrow()
            .as_ref()
            .is_some_and(|d| d.account == account && d.message_id == message_id)
        {
            return true;
        }
        let detail_acct = if !self.detail_account.is_empty() {
            self.detail_account.as_str()
        } else {
            self.current().id.as_str()
        };
        !self.selected_id.is_empty() && account == detail_acct && message_id == self.selected_id
    }
    /// Clears both any matching visible list rows AND the reading pane (when
    /// showing `(account, message_id)`) before removing the shared `bimi_shown`
    /// expiry-tracking key, ensuring neither surface can ever remain badged
    /// without expiry tracking.
    fn clear_bimi_surfaces_and_tracking(&self, account: &str, message_id: &str, ui: &Desktop) {
        if account == self.current().id {
            if let Some(rm) = &self.row_model {
                for (i, entry) in self.entries.iter().enumerate() {
                    if entry.id == message_id {
                        if let Some(mut row) = rm.row_data(i) {
                            if row.has_logo || row.verified || !row.verified_org.is_empty() {
                                row.logo = slint::Image::default();
                                row.has_logo = false;
                                row.verified = false;
                                row.verified_org = "".into();
                                rm.set_row_data(i, row);
                            }
                        }
                    }
                }
            }
        }
        {
            let mut row_digests = self.bimi_row_digests.borrow_mut();
            row_digests.remove(&(account.to_owned(), message_id.to_owned(), false));
            row_digests.remove(&(account.to_owned(), message_id.to_owned(), true));
        }
        if self.detail_matches_bimi(account, message_id) {
            if self.bimi_detail_shown.borrow_mut().take().is_some()
                || ui.get_sender_has_logo()
                || ui.get_sender_verified()
                || !ui.get_sender_verified_org().is_empty()
            {
                ui.set_sender_logo(slint::Image::default());
                ui.set_sender_has_logo(false);
                ui.set_sender_verified(false);
                ui.set_sender_verified_org("".into());
                #[cfg(test)]
                self.bimi_detail_writes.set(self.bimi_detail_writes.get() + 1);
            }
        }
        self.bimi_shown
            .borrow_mut()
            .remove(&(account.to_owned(), message_id.to_owned()));
    }
    /// Synchronizes the reading-pane avatar/badge for `(acct, msg_id)` with the
    /// worker cache using precomputed `png_digest` metadata (zero PNG
    /// clone/decode/SHA-256 when unchanged): restores missing eligible cached
    /// positives AND clears BOTH reading pane and matching list rows together
    /// with `bimi_shown` on miss, decode error, or policy rejection.
    fn sync_detail_bimi_from_cache_for(
        &self,
        acct: &str,
        msg_id: &str,
        sel_folder: &str,
        sel_addr: &str,
        clear_when_no_worker: bool,
        ui: &Desktop,
    ) {
        let allowed = ui.get_show_sender_logos()
            && self.bimi_ui_allows_message(acct, sel_folder, sel_addr);
        if !allowed {
            self.clear_bimi_surfaces_and_tracking(acct, msg_id, ui);
            return;
        }
        let Some(worker) = &self.bimi else {
            if clear_when_no_worker {
                self.clear_bimi_surfaces_and_tracking(acct, msg_id, ui);
            }
            return;
        };
        let Some(meta) = worker.cached_meta_for_message_with_sender(acct, msg_id, sel_addr) else {
            self.clear_bimi_surfaces_and_tracking(acct, msg_id, ui);
            return;
        };
        let visual_matches = self.bimi_detail_shown.borrow().as_ref().is_some_and(|d| {
            d.same_visual(
                acct,
                msg_id,
                meta.png_digest,
                meta.verified,
                &meta.verified_org,
            )
        });
        let needs_write = !visual_matches
            || !ui.get_sender_has_logo()
            || ui.get_sender_verified() != meta.verified
            || ui.get_sender_verified_org().as_str() != meta.verified_org.as_str();
        if !needs_write {
            if let Some(d) = self.bimi_detail_shown.borrow_mut().as_mut() {
                d.sender_address = sel_addr.to_owned();
                d.folder = sel_folder.to_owned();
                d.expires_at = meta.expires_at;
            }
            self.bimi_shown
                .borrow_mut()
                .insert((acct.to_owned(), msg_id.to_owned()), meta.expires_at);
            return;
        }
        let Some(c) = worker.cached_for_message_with_sender(acct, msg_id, sel_addr) else {
            self.clear_bimi_surfaces_and_tracking(acct, msg_id, ui);
            return;
        };
        if let Some(img) = c
            .rgba_png
            .as_deref()
            .and_then(crate::bimi::decode_png_to_slint_image)
        {
            let next_detail = DisplayedDetailBimi {
                account: acct.to_owned(),
                message_id: msg_id.to_owned(),
                sender_address: sel_addr.to_owned(),
                folder: sel_folder.to_owned(),
                png_digest: c.png_digest,
                verified: c.verified,
                verified_org: c.verified_org.clone(),
                expires_at: c.expires_at,
            };
            self.bimi_shown
                .borrow_mut()
                .insert((acct.to_owned(), msg_id.to_owned()), c.expires_at);
            ui.set_sender_logo(img);
            ui.set_sender_has_logo(true);
            ui.set_sender_verified(c.verified);
            ui.set_sender_verified_org(c.verified_org.into());
            *self.bimi_detail_shown.borrow_mut() = Some(next_detail);
            #[cfg(test)]
            self.bimi_detail_writes.set(self.bimi_detail_writes.get() + 1);
        } else {
            self.clear_bimi_surfaces_and_tracking(acct, msg_id, ui);
            worker.evict_corrupt(acct, msg_id, c.png_digest);
        }
    }
    fn sync_detail_bimi_from_cache(
        &self,
        acct: &str,
        sel_folder: &str,
        sel_addr: &str,
        clear_when_no_worker: bool,
        ui: &Desktop,
    ) {
        self.sync_detail_bimi_from_cache_for(
            acct,
            &self.selected_id,
            sel_folder,
            sel_addr,
            clear_when_no_worker,
            ui,
        );
    }
    /// Resolves `(live_sender, live_folder)` when `(account, message_id)` has a
    /// matching row in `entries`. Shared by `present()` (`reconcile_detail_bimi_with_entries`)
    /// and async delivery (`apply_bimi_updates_at`) so virtual views (e.g. Starred
    /// where `entry.folder` is empty and falls back to `self.folder`) apply the
    /// exact same live-folder / sender rules on both paths without blinking.
    fn live_detail_entry_context(
        &self,
        entries: &[Entry],
        account: &str,
        message_id: &str,
        expected_sender: &str,
    ) -> Option<std::result::Result<(String, String), ()>> {
        if account != self.current().id {
            return None;
        }
        let entry = entries.iter().find(|e| e.id == message_id)?;
        let live_sender = entry.address.trim().to_ascii_lowercase();
        let expected = expected_sender.trim().to_ascii_lowercase();
        if live_sender.is_empty() || live_sender != expected {
            return Some(Err(()));
        }
        let live_folder = if entry.folder.is_empty() {
            self.folder.as_str()
        } else {
            entry.folder.as_str()
        };
        Some(Ok((entry.address.clone(), live_folder.to_owned())))
    }
    /// True only when `message_id` is an intentionally off-list non-row
    /// member of an active conversation whose conversation is still represented
    /// in `entries` (e.g. opened via `thread_pick` from a collapsed thread).
    /// Returns `false` for a standalone or head message that was removed from `entries`.
    fn is_offlist_conversation_message(&self, acct: &str, message_id: &str, entries: &[Entry]) -> bool {
        if acct != self.current().id
            || message_id.is_empty()
            || self.thread_tag.is_empty()
            || self.row_id == message_id
            || self.thread.len() <= 1
        {
            return false;
        }
        self.thread.iter().any(|m| val(m, "/id") == message_id)
            && entries.iter().any(|e| {
                !e.conversation.is_empty()
                    && e.conversation == self.thread_tag
                    && e.id != message_id
            })
    }
    fn is_offlist_conversation_detail(&self, acct: &str, entries: &[Entry]) -> bool {
        self.is_offlist_conversation_message(acct, &self.selected_id, entries)
    }
    /// Reconciles the displayed reading-pane badge against live `entries`
    /// metadata (folder, sender, presence) and the worker cache during
    /// `present()`, covering BOTH active selections and the conversation-toggle
    /// window where `selected_id` is temporarily empty.
    fn reconcile_detail_bimi_with_entries(&self, entries: &[Entry], ui: &Desktop) {
        if self.section != "Mail" {
            return;
        }
        let current_acct = self.current().id.as_str();
        if !self.selected_id.is_empty() && self.selected.is_object() {
            let acct = if !self.detail_account.is_empty() {
                self.detail_account.as_str()
            } else {
                current_acct
            };
            let stored_addr = val(&self.selected, "/from/emailAddress/address");
            let stored_folder = val(&self.selected, "/folder");
            if acct != current_acct {
                self.clear_bimi_surfaces_and_tracking(acct, &self.selected_id, ui);
                return;
            }
            match self.live_detail_entry_context(entries, acct, &self.selected_id, &stored_addr) {
                Some(Ok((live_addr, live_folder))) => {
                    self.sync_detail_bimi_from_cache_for(
                        acct,
                        &self.selected_id,
                        &live_folder,
                        &live_addr,
                        false,
                        ui,
                    );
                }
                Some(Err(())) => {
                    self.clear_bimi_surfaces_and_tracking(acct, &self.selected_id, ui);
                }
                None if self.is_offlist_conversation_detail(acct, entries) => {
                    self.sync_detail_bimi_from_cache_for(
                        acct,
                        &self.selected_id,
                        &stored_folder,
                        &stored_addr,
                        false,
                        ui,
                    );
                }
                None => {
                    self.clear_bimi_surfaces_and_tracking(acct, &self.selected_id, ui);
                }
            }
            return;
        }
        let Some(d) = self.bimi_detail_shown.borrow().clone() else {
            return;
        };
        match self.live_detail_entry_context(entries, &d.account, &d.message_id, &d.sender_address) {
            Some(Ok((live_addr, live_folder))) => {
                self.sync_detail_bimi_from_cache_for(
                    &d.account,
                    &d.message_id,
                    &live_folder,
                    &live_addr,
                    false,
                    ui,
                );
            }
            None if self.is_offlist_conversation_message(&d.account, &d.message_id, entries) => {
                self.sync_detail_bimi_from_cache_for(
                    &d.account,
                    &d.message_id,
                    &d.folder,
                    &d.sender_address,
                    false,
                    ui,
                );
            }
            Some(Err(())) | None => {
                self.clear_bimi_surfaces_and_tracking(&d.account, &d.message_id, ui);
            }
        }
    }
    /// Revalidates the currently open reading-pane sender avatar/badge against
    /// `bimi_ui_allows_message` and worker cache freshness, clearing stale
    /// badges AND restoring eligible cached positives even on the
    /// unchanged-detail fast path.
    fn revalidate_detail_bimi(&self, ui: &Desktop) {
        if self.section != "Mail" || self.selected_id.is_empty() || !self.selected.is_object() {
            return;
        }
        let acct = if !self.detail_account.is_empty() {
            self.detail_account.as_str()
        } else {
            self.current().id.as_str()
        };
        let sel_addr = val(&self.selected, "/from/emailAddress/address");
        let sel_folder = val(&self.selected, "/folder");
        self.sync_detail_bimi_from_cache(acct, &sel_folder, &sel_addr, false, ui);
    }
    fn prune_bimi_shown(&self) {
        if self.section != "Mail" {
            self.bimi_shown.borrow_mut().clear();
            self.bimi_row_digests.borrow_mut().clear();
            return;
        }
        let current_acct = self.current().id.as_str();
        let detail_acct = if !self.detail_account.is_empty() {
            self.detail_account.as_str()
        } else {
            current_acct
        };
        let sel_id = self.selected_id.as_str();
        let detail_shown = self
            .bimi_detail_shown
            .borrow()
            .as_ref()
            .map(|d| (d.account.clone(), d.message_id.clone()));
        self.bimi_shown.borrow_mut().retain(|(acct, id), _| {
            detail_shown
                .as_ref()
                .is_some_and(|(da, did)| acct == da && id == did)
                || (!sel_id.is_empty() && acct == detail_acct && id == sel_id)
                || (acct == current_acct && self.entries.iter().any(|e| e.id == *id))
        });
        self.bimi_row_digests
            .borrow_mut()
            .retain(|(acct, id, is_child), _| {
                acct == current_acct
                    && self
                        .entries
                        .iter()
                        .any(|e| e.id == *id && e.child == *is_child)
            });
    }
    #[cfg(test)]
    pub fn bimi_shown_len(&self) -> usize {
        self.bimi_shown.borrow().len()
    }
    #[cfg(test)]
    pub fn bimi_shown_contains(&self, account: &str, message_id: &str) -> bool {
        self.bimi_shown
            .borrow()
            .contains_key(&(account.to_owned(), message_id.to_owned()))
    }
    #[cfg(test)]
    pub fn bimi_detail_write_count(&self) -> usize {
        self.bimi_detail_writes.get()
    }
    #[cfg(test)]
    pub fn bimi_detail_fast_path_count(&self) -> usize {
        self.bimi_detail_fast_path_hits.get()
    }
    #[cfg(test)]
    pub fn set_bimi_delivery_hook(&self, hook: impl FnOnce() + 'static) {
        *self.bimi_delivery_hook.borrow_mut() = Some(Box::new(hook));
    }
    fn clear_visible_bimi_badges(&self, ui: &Desktop) {
        self.bimi_shown.borrow_mut().clear();
        self.bimi_row_digests.borrow_mut().clear();
        *self.bimi_detail_shown.borrow_mut() = None;
        if let Some(rm) = &self.row_model {
            for i in 0..rm.row_count() {
                if let Some(mut row) = rm.row_data(i) {
                    if row.has_logo || row.verified {
                        row.logo = slint::Image::default();
                        row.has_logo = false;
                        row.verified = false;
                        row.verified_org = "".into();
                        rm.set_row_data(i, row);
                    }
                }
            }
        }
        ui.set_sender_logo(slint::Image::default());
        ui.set_sender_has_logo(false);
        ui.set_sender_verified(false);
        ui.set_sender_verified_org("".into());
    }
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn invalidate_bimi_messages(&mut self, ui: &Desktop) {
        self.bimi_invalidation_gen = self.bimi_invalidation_gen.saturating_add(1);
        if let Some(worker) = &self.bimi {
            worker.invalidate_messages();
            self.bimi_invalidation_gen = worker.invalidation_generation();
        }
        self.clear_visible_bimi_badges(ui);
        if self.section == "Mail" && ui.get_show_sender_logos() {
            self.enqueue_visible_bimi(ui);
        }
    }
    /// Invalidates BIMI state ONLY for messages whose sender's blocked status
    /// changed between `prev_junk` and `next_junk`, leaving unaffected senders'
    /// visible logos and cache entries completely intact.
    pub fn invalidate_bimi_for_sender_change(
        &mut self,
        account: &str,
        prev_junk: &crate::junk::Senders,
        next_junk: &crate::junk::Senders,
        ui: &Desktop,
    ) {
        let mut affected_ids: Vec<String> = Vec::new();
        let mut to_reprobe: Vec<crate::bimi::RowProbe> = Vec::new();
        let show_logos = ui.get_show_sender_logos();
        let current_acct = self.current().id.clone();
        if self.section == "Mail" && current_acct == account {
            let provider = self.receiving_provider();
            let default_folder = self.folder.clone();
            let folders = self.current().folders.clone();
            for (i, entry) in self.entries.iter().enumerate() {
                if entry.address.is_empty() {
                    continue;
                }
                let was_blocked = prev_junk.is_blocked(&entry.address);
                let now_blocked = next_junk.is_blocked(&entry.address);
                if was_blocked == now_blocked {
                    continue;
                }
                if !affected_ids.contains(&entry.id) {
                    affected_ids.push(entry.id.clone());
                }
                if now_blocked {
                    if let Some(rm) = &self.row_model {
                        if let Some(mut row) = rm.row_data(i) {
                            if row.has_logo || row.verified {
                                row.logo = slint::Image::default();
                                row.has_logo = false;
                                row.verified = false;
                                row.verified_org = "".into();
                                rm.set_row_data(i, row);
                            }
                        }
                    }
                } else if show_logos {
                    let row_folder = if entry.folder.is_empty() {
                        default_folder.clone()
                    } else {
                        entry.folder.clone()
                    };
                    let (row_name, row_role) = folders
                        .iter()
                        .find(|(fid, _, _, _)| fid == &row_folder)
                        .map(|(_, name, role, _)| (name.clone(), role.clone()))
                        .unwrap_or_default();
                    to_reprobe.push(crate::bimi::RowProbe {
                        account: current_acct.clone(),
                        message_id: entry.id.clone(),
                        folder: row_folder,
                        folder_name: row_name,
                        folder_role: row_role,
                        provider,
                        sender_address: entry.address.clone(),
                    });
                }
            }
        }
        let detail_acct = if !self.detail_account.is_empty() {
            self.detail_account.clone()
        } else {
            current_acct
        };
        let mut reprobe_selected = false;
        let displayed_detail = self.bimi_detail_shown.borrow().clone();
        if detail_acct == account && !self.selected_id.is_empty() {
            let sel_addr = val(&self.selected, "/from/emailAddress/address");
            if !sel_addr.is_empty() {
                let was_blocked = prev_junk.is_blocked(&sel_addr);
                let now_blocked = next_junk.is_blocked(&sel_addr);
                if was_blocked != now_blocked {
                    if !affected_ids.contains(&self.selected_id) {
                        affected_ids.push(self.selected_id.clone());
                    }
                    if now_blocked {
                        *self.bimi_detail_shown.borrow_mut() = None;
                        ui.set_sender_logo(slint::Image::default());
                        ui.set_sender_has_logo(false);
                        ui.set_sender_verified(false);
                        ui.set_sender_verified_org("".into());
                        #[cfg(test)]
                        self.bimi_detail_writes.set(self.bimi_detail_writes.get() + 1);
                    } else if show_logos {
                        reprobe_selected = true;
                    }
                }
            }
        } else if let Some(d) = displayed_detail {
            // Even while `selected_id` is temporarily cleared (e.g. during a
            // conversation expand/collapse toggle), check the displayed reader
            // badge's stored sender so blocking clears it immediately.
            if d.account == account && !d.sender_address.is_empty() {
                let was_blocked = prev_junk.is_blocked(&d.sender_address);
                let now_blocked = next_junk.is_blocked(&d.sender_address);
                if was_blocked != now_blocked {
                    if !affected_ids.contains(&d.message_id) {
                        affected_ids.push(d.message_id.clone());
                    }
                    if now_blocked {
                        *self.bimi_detail_shown.borrow_mut() = None;
                        ui.set_sender_logo(slint::Image::default());
                        ui.set_sender_has_logo(false);
                        ui.set_sender_verified(false);
                        ui.set_sender_verified_org("".into());
                        #[cfg(test)]
                        self.bimi_detail_writes.set(self.bimi_detail_writes.get() + 1);
                    }
                }
            }
        }
        // Never drop `bimi_shown` for an affected message while the reader still
        // displays that badge: clear any matching reader badge first.
        for id in &affected_ids {
            if self.detail_matches_bimi(account, id) {
                if self.bimi_detail_shown.borrow_mut().take().is_some()
                    || ui.get_sender_has_logo()
                    || ui.get_sender_verified()
                    || !ui.get_sender_verified_org().is_empty()
                {
                    ui.set_sender_logo(slint::Image::default());
                    ui.set_sender_has_logo(false);
                    ui.set_sender_verified(false);
                    ui.set_sender_verified_org("".into());
                    #[cfg(test)]
                    self.bimi_detail_writes.set(self.bimi_detail_writes.get() + 1);
                }
            }
        }
        if !affected_ids.is_empty() {
            let mut shown = self.bimi_shown.borrow_mut();
            let mut row_digests = self.bimi_row_digests.borrow_mut();
            for id in &affected_ids {
                shown.remove(&(account.to_owned(), id.clone()));
                row_digests.remove(&(account.to_owned(), id.clone(), false));
                row_digests.remove(&(account.to_owned(), id.clone(), true));
            }
        }
        if let Some(worker) = &self.bimi {
            if !affected_ids.is_empty() {
                worker.invalidate_affected_messages(account, &affected_ids);
            }
            if !to_reprobe.is_empty() {
                worker.enqueue(to_reprobe);
            }
        }
        if reprobe_selected {
            let sel_id = self.selected_id.clone();
            self.reprobe_bimi_message(account, &sel_id, ui);
        }
    }
    fn build_detail_bimi_probe(
        &self,
        acct_id: &str,
        message_id: &str,
        folder: &str,
        sender_address: &str,
    ) -> Option<crate::bimi::RowProbe> {
        if message_id.is_empty() || sender_address.trim().is_empty() {
            return None;
        }
        let acct = self.accounts.iter().find(|a| a.id == acct_id)?;
        if acct.id.is_empty() || acct.provider == "local" {
            return None;
        }
        let eff_folder = if folder.is_empty() {
            if acct_id == self.current().id {
                self.folder.as_str()
            } else {
                ""
            }
        } else {
            folder
        };
        if !self.bimi_ui_allows_message(acct_id, eff_folder, sender_address) {
            return None;
        }
        let (folder_name, folder_role) = acct
            .folders
            .iter()
            .find(|(fid, _, _, _)| fid == eff_folder)
            .map(|(_, name, role, _)| (name.clone(), role.clone()))
            .unwrap_or_default();
        let provider = if acct.receiving_provider != crate::pictures::ReceivingProvider::Generic {
            acct.receiving_provider
        } else {
            crate::pictures::ReceivingProvider::from_account_config(&json!({
                "provider": acct.provider
            }))
        };
        Some(crate::bimi::RowProbe {
            account: acct.id.clone(),
            message_id: message_id.to_owned(),
            folder: eff_folder.to_owned(),
            folder_name,
            folder_role,
            provider,
            sender_address: sender_address.to_owned(),
        })
    }
    fn enqueue_detail_bimi_probe(
        &self,
        acct_id: &str,
        message_id: &str,
        folder: &str,
        sender_address: &str,
        ui: &Desktop,
    ) {
        if !ui.get_show_sender_logos() || self.section != "Mail" {
            return;
        }
        let Some(worker) = &self.bimi else { return };
        if let Some(probe) =
            self.build_detail_bimi_probe(acct_id, message_id, folder, sender_address)
        {
            worker.enqueue(vec![probe]);
        }
    }
    pub fn reprobe_bimi_message(&mut self, account: &str, message_id: &str, ui: &Desktop) {
        if !ui.get_show_sender_logos() || self.section != "Mail" {
            return;
        }
        let Some(worker) = &self.bimi else { return };
        let acct = self.current();
        if acct.id != account || acct.provider == "local" {
            return;
        }
        if let Some(entry) = self.entries.iter().find(|e| e.id == message_id) {
            let folder = if entry.folder.is_empty() {
                self.folder.clone()
            } else {
                entry.folder.clone()
            };
            let (folder_name, folder_role) = acct
                .folders
                .iter()
                .find(|(fid, _, _, _)| fid == &folder)
                .map(|(_, name, role, _)| (name.clone(), role.clone()))
                .unwrap_or_default();
            worker.enqueue(vec![crate::bimi::RowProbe {
                account: acct.id.clone(),
                message_id: entry.id.clone(),
                folder,
                folder_name,
                folder_role,
                provider: self.receiving_provider(),
                sender_address: entry.address.clone(),
            }]);
            return;
        }
        if message_id == self.selected_id
            && self.selected.is_object()
            && self.is_offlist_conversation_detail(account, &self.entries)
        {
            let sel_folder = val(&self.selected, "/folder");
            let sel_addr = val(&self.selected, "/from/emailAddress/address");
            self.enqueue_detail_bimi_probe(account, message_id, &sel_folder, &sel_addr, ui);
        }
    }
    fn enqueue_visible_bimi(&self, ui: &Desktop) {
        if !ui.get_show_sender_logos() || self.section != "Mail" {
            return;
        }
        let Some(worker) = &self.bimi else { return };
        let acct = self.current();
        if acct.id.is_empty() || acct.provider == "local" {
            return;
        }
        let provider = self.receiving_provider();
        let default_folder = self.folder.clone();
        let mut probes: Vec<crate::bimi::RowProbe> = self
            .entries
            .iter()
            .filter(|e| !e.id.is_empty() && !e.address.is_empty())
            .map(|e| {
                let folder = if e.folder.is_empty() {
                    default_folder.clone()
                } else {
                    e.folder.clone()
                };
                let (folder_name, folder_role) = acct
                    .folders
                    .iter()
                    .find(|(fid, _, _, _)| fid == &folder)
                    .map(|(_, name, role, _)| (name.clone(), role.clone()))
                    .unwrap_or_default();
                crate::bimi::RowProbe {
                    account: acct.id.clone(),
                    message_id: e.id.clone(),
                    folder,
                    folder_name,
                    folder_role,
                    provider,
                    sender_address: e.address.clone(),
                }
            })
            .collect();
        if !self.selected_id.is_empty()
            && self.selected.is_object()
            && self.is_offlist_conversation_detail(&acct.id, &self.entries)
            && !probes
                .iter()
                .any(|p| p.account == acct.id && p.message_id == self.selected_id)
        {
            let sel_folder = val(&self.selected, "/folder");
            let sel_addr = val(&self.selected, "/from/emailAddress/address");
            if let Some(probe) =
                self.build_detail_bimi_probe(&acct.id, &self.selected_id, &sel_folder, &sel_addr)
            {
                probes.push(probe);
            }
        }
        worker.enqueue(probes);
    }
    fn apply_detail_sender_avatar(&self, sender_display: &str, ui: &Desktop) {
        if self.section != "Mail" || self.selected_id.is_empty() || sender_display.is_empty() {
            *self.bimi_detail_shown.borrow_mut() = None;
            ui.set_sender_initials("".into());
            ui.set_sender_avatar_hue(0);
            ui.set_sender_logo(slint::Image::default());
            ui.set_sender_has_logo(false);
            ui.set_sender_verified(false);
            ui.set_sender_verified_org("".into());
            self.prune_bimi_shown();
            return;
        }
        let addr = val(&self.selected, "/from/emailAddress/address");
        let name = val(&self.selected, "/from/emailAddress/name");
        let initials = crate::bimi::sender_initials(
            if name.is_empty() { sender_display } else { &name },
            &addr,
        );
        let hue_key = if !addr.is_empty() { addr.as_str() } else { sender_display };
        ui.set_sender_initials(initials.into());
        ui.set_sender_avatar_hue(crate::bimi::avatar_hue(hue_key));
        let acct = if !self.detail_account.is_empty() {
            self.detail_account.as_str()
        } else {
            self.current().id.as_str()
        };
        let sel_folder = val(&self.selected, "/folder");
        self.sync_detail_bimi_from_cache(acct, &sel_folder, &addr, true, ui);
        if self.bimi_detail_shown.borrow().is_none()
            && self.is_offlist_conversation_detail(acct, &self.entries)
        {
            self.enqueue_detail_bimi_probe(acct, &self.selected_id, &sel_folder, &addr, ui);
        }
        self.prune_bimi_shown();
    }
    /// Quietly installs resolved BIMI logos into visible list rows (in-place via
    /// `VecModel::set_row_data`, never re-laying out the whole list) and the
    /// reading-pane header when matching.
    ///
    /// Out-of-order deliveries within the same `invalidation_gen` are ALL applied;
    /// stale updates from a superseded invalidation generation (after blocking a
    /// sender, changing junk status, or toggling the setting) are dropped.
    pub fn apply_bimi_updates(
        &mut self,
        updates: Vec<crate::bimi::UiLogoUpdate>,
        invalidation_gen: u64,
        ui: &Desktop,
    ) {
        self.apply_bimi_updates_at(
            updates,
            invalidation_gen,
            crate::bimi::now_unix_secs_pub(),
            ui,
        );
    }
    pub fn apply_bimi_updates_at(
        &mut self,
        updates: Vec<crate::bimi::UiLogoUpdate>,
        invalidation_gen: u64,
        now: i64,
        ui: &Desktop,
    ) {
        let current_gen = self
            .bimi
            .as_ref()
            .map(|b| b.invalidation_generation())
            .unwrap_or(self.bimi_invalidation_gen);
        if invalidation_gen != current_gen {
            return;
        }
        if !ui.get_show_sender_logos() || self.section != "Mail" {
            return;
        }
        let current_acct = self.current().id.clone();
        let default_folder = self.folder.clone();
        let detail_acct = if !self.detail_account.is_empty() {
            self.detail_account.clone()
        } else {
            current_acct.clone()
        };
        for upd in updates {
            // Reject expired positive results BEFORE decoding PNG bytes so delayed
            // queued deliveries can never bring an expired logo or checkmark back.
            if upd.rgba_png.is_some() && upd.expires_at > 0 && upd.expires_at <= now {
                continue;
            }
            let upd_sender = upd.sender_address.trim().to_ascii_lowercase();
            let decoded_img = upd.rgba_png.as_deref().and_then(|bytes| {
                crate::bimi::decode_png_to_slint_image(bytes)
                    .map(|img| (img, crate::bimi::png_digest(bytes)))
            });
            // If `rgba_png` was `Some` but failed PNG decoding, record its digest so
            // we validate the message stamp, clear matching surfaces, and evict the
            // corrupt payload across caches instead of silently leaving stale art.
            let corrupt_digest = upd
                .rgba_png
                .as_deref()
                .filter(|_| decoded_img.is_none())
                .map(crate::bimi::png_digest);
            let key = (upd.account.clone(), upd.message_id.clone());

            // Stage list and reading-pane transitions first (all-or-nothing per delivery)
            // without mutating any UI surface until the single `delivery_stamp_matches`
            // validation succeeds.
            enum StagedRowAction {
                Apply {
                    index: usize,
                    is_child: bool,
                    show_verified: bool,
                    verified_org: String,
                },
                Clear {
                    index: usize,
                    is_child: bool,
                },
            }
            enum StagedDetailAction {
                None,
                Apply {
                    sender_address: String,
                    folder: String,
                },
                Clear,
            }

            let mut row_indices: Vec<usize> = Vec::new();
            let mut staged_rows: Vec<StagedRowAction> = Vec::new();
            let mut check_addrs: Vec<String> = Vec::new();

            if upd.account == current_acct && self.row_model.is_some() {
                for (i, entry) in self.entries.iter().enumerate() {
                    if entry.id == upd.message_id {
                        row_indices.push(i);
                        if !check_addrs.iter().any(|a| a == &entry.address) {
                            check_addrs.push(entry.address.clone());
                        }
                        if decoded_img.is_none() {
                            staged_rows.push(StagedRowAction::Clear {
                                index: i,
                                is_child: entry.child,
                            });
                        } else {
                            let row_folder = if entry.folder.is_empty() {
                                default_folder.as_str()
                            } else {
                                entry.folder.as_str()
                            };
                            let row_sender = entry.address.trim().to_ascii_lowercase();
                            if upd_sender.is_empty()
                                || row_sender != upd_sender
                                || !self.bimi_ui_allows_message(&upd.account, row_folder, &entry.address)
                            {
                                staged_rows.push(StagedRowAction::Clear {
                                    index: i,
                                    is_child: entry.child,
                                });
                            } else {
                                let show_verified =
                                    upd.verified && (entry.child || !entry.mixed_senders);
                                let verified_org = if show_verified {
                                    upd.verified_org.clone()
                                } else {
                                    String::new()
                                };
                                staged_rows.push(StagedRowAction::Apply {
                                    index: i,
                                    is_child: entry.child,
                                    show_verified,
                                    verified_org,
                                });
                            }
                        }
                    }
                }
            }

            let mut staged_detail = StagedDetailAction::None;
            let mut used_toggle_fallback = false;
            let detail_ctx: Option<(String, String)> = if upd.account == detail_acct
                && upd.message_id == self.selected_id
                && !self.selected_id.is_empty()
            {
                let stored_addr = val(&self.selected, "/from/emailAddress/address");
                let stored_folder = val(&self.selected, "/folder");
                if self.row_model.is_some() {
                    if upd.account != current_acct {
                        staged_detail = StagedDetailAction::Clear;
                        None
                    } else {
                        match self.live_detail_entry_context(
                            &self.entries,
                            &upd.account,
                            &self.selected_id,
                            &stored_addr,
                        ) {
                            Some(Ok((live_addr, live_folder))) => Some((live_addr, live_folder)),
                            Some(Err(())) => {
                                staged_detail = StagedDetailAction::Clear;
                                None
                            }
                            None if self.is_offlist_conversation_detail(&upd.account, &self.entries) => {
                                Some((stored_addr, stored_folder))
                            }
                            None => {
                                staged_detail = StagedDetailAction::Clear;
                                None
                            }
                        }
                    }
                } else {
                    Some((stored_addr, stored_folder))
                }
            } else if let Some(d) = self
                .bimi_detail_shown
                .borrow()
                .as_ref()
                .filter(|d| d.account == upd.account && d.message_id == upd.message_id)
                .cloned()
            {
                used_toggle_fallback = true;
                // Fallback during conversation toggle (`selected_id` empty): apply
                // the same live-entry sender/folder rule used by `present()`, letting
                // `bimi_ui_allows_message` enforce Junk/blocked gates without blinking
                // in virtual views (e.g. Starred).
                match self.live_detail_entry_context(
                    &self.entries,
                    &upd.account,
                    &upd.message_id,
                    &d.sender_address,
                ) {
                    Some(Ok((live_addr, live_folder))) => Some((live_addr, live_folder)),
                    None if self.is_offlist_conversation_message(
                        &upd.account,
                        &upd.message_id,
                        &self.entries,
                    ) =>
                    {
                        Some((d.sender_address.clone(), d.folder.clone()))
                    }
                    Some(Err(())) | None => {
                        staged_detail = StagedDetailAction::Clear;
                        None
                    }
                }
            } else {
                None
            };
            if let Some((sel_addr, sel_folder)) = detail_ctx {
                if !sel_addr.is_empty() && !check_addrs.iter().any(|a| a == &sel_addr) {
                    check_addrs.push(sel_addr.clone());
                }
                if decoded_img.is_none() {
                    staged_detail = StagedDetailAction::Clear;
                } else {
                    let sel_sender = sel_addr.trim().to_ascii_lowercase();
                    if !upd_sender.is_empty()
                        && sel_sender == upd_sender
                        && self.bimi_ui_allows_message(&upd.account, &sel_folder, &sel_addr)
                    {
                        staged_detail = StagedDetailAction::Apply {
                            sender_address: sel_addr,
                            folder: sel_folder,
                        };
                    } else {
                        staged_detail = StagedDetailAction::Clear;
                    }
                }
            }

            if row_indices.is_empty() && matches!(staged_detail, StagedDetailAction::None) {
                if let Some(bad_digest) = corrupt_digest {
                    if let Some(worker) = &self.bimi {
                        worker.evict_corrupt_digest_only(bad_digest);
                    }
                }
                continue;
            }

            #[cfg(test)]
            if let Some(hook) = self.bimi_delivery_hook.borrow_mut().take() {
                hook();
            }

            // Validate once with `delivery_stamp_matches` before publishing ANY surface.
            let stamp_ok = self.bimi.as_ref().is_none_or(|worker| {
                check_addrs.iter().all(|addr| {
                    worker.delivery_stamp_matches(
                        &upd.account,
                        &upd.message_id,
                        addr,
                        upd.message_stamp,
                    )
                })
            });
            if !stamp_ok {
                if let Some(bad_digest) = corrupt_digest {
                    if let Some(worker) = &self.bimi {
                        worker.evict_corrupt_digest_only(bad_digest);
                    }
                }
                // If the message is mid-commit or no longer has a valid cached logo
                // for its current stamp, clear matching badges and expiry tracking
                // together so list and reader stay in sync with nothing untracked.
                let clear_stale = self.bimi.as_ref().is_some_and(|worker| {
                    worker.is_message_pending(&upd.account, &upd.message_id)
                        || check_addrs.iter().all(|addr| {
                            worker
                                .cached_for_message_with_sender(&upd.account, &upd.message_id, addr)
                                .is_none()
                        })
                });
                if clear_stale {
                    self.clear_bimi_surfaces_and_tracking(&upd.account, &upd.message_id, ui);
                }
                continue;
            }
            if let Some(bad_digest) = corrupt_digest {
                self.clear_bimi_surfaces_and_tracking(&upd.account, &upd.message_id, ui);
                if let Some(worker) = &self.bimi {
                    worker.evict_corrupt(&upd.account, &upd.message_id, bad_digest);
                }
                continue;
            }

            // Validation succeeded: publish list rows, reading pane, and `bimi_shown`
            // expiry tracking together with no early `continue` in between.
            let mut applied_positive = false;
            let mut cleared_key = false;

            if let Some(rm) = &self.row_model {
                // Snapshot per-row digests before applying so duplicate rows never
                // mask one another and reader writes never mask list rows.
                let prev_row_digests = self.bimi_row_digests.borrow().clone();
                for action in staged_rows {
                    match action {
                        StagedRowAction::Apply {
                            index,
                            is_child,
                            show_verified,
                            verified_org,
                        } => {
                            if let Some((img, digest)) = decoded_img.as_ref() {
                                applied_positive = true;
                                let row_key = (upd.account.clone(), upd.message_id.clone(), is_child);
                                let prev_digest = prev_row_digests.get(&row_key).copied();
                                if let Some(mut row) = rm.row_data(index) {
                                    // Compare per-row artwork digest too so changed brand artwork
                                    // always updates while identical re-deliveries skip `set_row_data`.
                                    if !row.has_logo
                                        || row.verified != show_verified
                                        || row.verified_org.as_str() != verified_org.as_str()
                                        || prev_digest != Some(*digest)
                                    {
                                        row.logo = img.clone();
                                        row.has_logo = true;
                                        row.verified = show_verified;
                                        row.verified_org = verified_org.into();
                                        rm.set_row_data(index, row);
                                    }
                                }
                                self.bimi_row_digests.borrow_mut().insert(row_key, *digest);
                            }
                        }
                        StagedRowAction::Clear { index, is_child } => {
                            cleared_key = true;
                            self.bimi_row_digests.borrow_mut().remove(&(
                                upd.account.clone(),
                                upd.message_id.clone(),
                                is_child,
                            ));
                            if let Some(mut row) = rm.row_data(index) {
                                if row.has_logo || row.verified || !row.verified_org.is_empty() {
                                    row.logo = slint::Image::default();
                                    row.has_logo = false;
                                    row.verified = false;
                                    row.verified_org = "".into();
                                    rm.set_row_data(index, row);
                                }
                            }
                        }
                    }
                }
            }

            match staged_detail {
                StagedDetailAction::Apply {
                    sender_address,
                    folder,
                } => {
                    if let Some((img, digest)) = decoded_img {
                        applied_positive = true;
                        let prev_detail = self.bimi_detail_shown.borrow().clone();
                        let visual_matches = prev_detail.as_ref().is_some_and(|d| {
                            d.same_visual(
                                &upd.account,
                                &upd.message_id,
                                digest,
                                upd.verified,
                                &upd.verified_org,
                            )
                        });
                        // During a conversation toggle (`selected_id` empty), an identical-artwork
                        // positive delivery must not extend the displayed reader's expiry unless
                        // backed by a fresh authoritative cache renewal; genuinely new artwork
                        // adopts the new expiry normally.
                        let detail_expires_at = if used_toggle_fallback && visual_matches {
                            let prev_exp = prev_detail.as_ref().map(|d| d.expires_at).unwrap_or(0);
                            let renewed_in_cache = self.bimi.as_ref().is_some_and(|worker| {
                                worker
                                    .cached_meta_for_message_with_sender(
                                        &upd.account,
                                        &upd.message_id,
                                        &sender_address,
                                    )
                                    .is_some_and(|m| {
                                        m.png_digest == digest
                                            && m.verified == upd.verified
                                            && m.verified_org == upd.verified_org
                                            && m.expires_at > now
                                            && (upd.expires_at <= 0 || m.expires_at >= upd.expires_at)
                                    })
                            });
                            if renewed_in_cache {
                                upd.expires_at
                            } else if prev_exp > 0
                                && (upd.expires_at <= 0 || prev_exp < upd.expires_at)
                            {
                                prev_exp
                            } else {
                                upd.expires_at
                            }
                        } else {
                            upd.expires_at
                        };
                        let next_detail = DisplayedDetailBimi {
                            account: upd.account.clone(),
                            message_id: upd.message_id.clone(),
                            sender_address,
                            folder,
                            png_digest: digest,
                            verified: upd.verified,
                            verified_org: upd.verified_org.clone(),
                            expires_at: detail_expires_at,
                        };
                        if !visual_matches
                            || !ui.get_sender_has_logo()
                            || ui.get_sender_verified() != upd.verified
                            || ui.get_sender_verified_org().as_str() != upd.verified_org.as_str()
                        {
                            ui.set_sender_logo(img);
                            ui.set_sender_has_logo(true);
                            ui.set_sender_verified(upd.verified);
                            ui.set_sender_verified_org(upd.verified_org.into());
                            #[cfg(test)]
                            self.bimi_detail_writes.set(self.bimi_detail_writes.get() + 1);
                        }
                        *self.bimi_detail_shown.borrow_mut() = Some(next_detail);
                    }
                }
                StagedDetailAction::Clear => {
                    cleared_key = true;
                    if self.bimi_detail_shown.borrow_mut().take().is_some()
                        || ui.get_sender_has_logo()
                        || ui.get_sender_verified()
                        || !ui.get_sender_verified_org().is_empty()
                    {
                        ui.set_sender_logo(slint::Image::default());
                        ui.set_sender_has_logo(false);
                        ui.set_sender_verified(false);
                        ui.set_sender_verified_org("".into());
                        #[cfg(test)]
                        self.bimi_detail_writes.set(self.bimi_detail_writes.get() + 1);
                    }
                }
                StagedDetailAction::None => {}
            }

            if applied_positive {
                let mut eff_exp = upd.expires_at;
                if let Some(d) = self
                    .bimi_detail_shown
                    .borrow()
                    .as_ref()
                    .filter(|d| d.account == upd.account && d.message_id == upd.message_id)
                {
                    if d.expires_at > 0 && (eff_exp <= 0 || d.expires_at < eff_exp) {
                        eff_exp = d.expires_at;
                    }
                }
                self.bimi_shown.borrow_mut().insert(key, eff_exp);
            } else if cleared_key {
                self.bimi_shown.borrow_mut().remove(&key);
            }
        }
    }
    /// Clears any visible BIMI logos/badges whose validity (`expires_at`) has
    /// elapsed from both the message list and reading pane, and schedules
    /// background revalidation when network lookups are allowed (respecting
    /// "Ask before downloading pictures").
    pub fn check_bimi_expiry(&mut self, ui: &Desktop) {
        self.check_bimi_expiry_at(crate::bimi::now_unix_secs_pub(), ui);
    }
    pub fn check_bimi_expiry_at(&mut self, now: i64, ui: &Desktop) {
        if self.section != "Mail" {
            return;
        }
        let current_acct = self.current().id.clone();
        let detail_acct = if !self.detail_account.is_empty() {
            self.detail_account.clone()
        } else {
            current_acct.clone()
        };
        let detail_expired_self = self
            .bimi_detail_shown
            .borrow()
            .as_ref()
            .is_some_and(|d| d.expires_at > 0 && d.expires_at <= now);
        let expired_keys: Vec<(String, String)> = self
            .bimi_shown
            .borrow()
            .iter()
            .filter(|(_, &exp)| exp > 0 && exp <= now)
            .map(|(k, _)| k.clone())
            .collect();
        if expired_keys.is_empty() && !detail_expired_self {
            return;
        }
        let expired_set: std::collections::HashSet<(String, String)> =
            expired_keys.into_iter().collect();
        {
            let mut shown = self.bimi_shown.borrow_mut();
            let mut row_digests = self.bimi_row_digests.borrow_mut();
            for k in &expired_set {
                shown.remove(k);
                row_digests.remove(&(k.0.clone(), k.1.clone(), false));
                row_digests.remove(&(k.0.clone(), k.1.clone(), true));
            }
        }
        let provider = self.receiving_provider();
        let default_folder = self.folder.clone();
        let folders = self.current().folders.clone();
        let mut to_revalidate: Vec<crate::bimi::RowProbe> = Vec::new();
        let mut expired_ids_by_acct: std::collections::HashMap<String, Vec<String>> =
            std::collections::HashMap::new();
        for (acct, id) in &expired_set {
            expired_ids_by_acct
                .entry(acct.clone())
                .or_default()
                .push(id.clone());
        }

        if let Some(rm) = &self.row_model {
            for (i, entry) in self.entries.iter().enumerate() {
                if !expired_set.contains(&(current_acct.clone(), entry.id.clone())) {
                    continue;
                }
                if let Some(mut row) = rm.row_data(i) {
                    if row.has_logo || row.verified || !row.verified_org.is_empty() {
                        row.logo = slint::Image::default();
                        row.has_logo = false;
                        row.verified = false;
                        row.verified_org = "".into();
                        rm.set_row_data(i, row);
                    }
                }
                if !entry.address.is_empty()
                    && !to_revalidate
                        .iter()
                        .any(|p| p.account == current_acct && p.message_id == entry.id)
                {
                    let row_folder = if entry.folder.is_empty() {
                        default_folder.clone()
                    } else {
                        entry.folder.clone()
                    };
                    let (row_name, row_role) = folders
                        .iter()
                        .find(|(fid, _, _, _)| fid == &row_folder)
                        .map(|(_, name, role, _)| (name.clone(), role.clone()))
                        .unwrap_or_default();
                    to_revalidate.push(crate::bimi::RowProbe {
                        account: current_acct.clone(),
                        message_id: entry.id.clone(),
                        folder: row_folder,
                        folder_name: row_name,
                        folder_role: row_role,
                        provider,
                        sender_address: entry.address.clone(),
                    });
                }
            }
        }
        // Identify the displayed reading-pane badge primarily via `bimi_detail_shown`
        // (including its own `expires_at`, so another surface's later expiry can never
        // extend an un-updated reader badge's validity).
        let detail_shown_key = self
            .bimi_detail_shown
            .borrow()
            .as_ref()
            .map(|d| (d.account.clone(), d.message_id.clone()));
        let detail_expired = detail_expired_self
            || detail_shown_key
                .as_ref()
                .is_some_and(|k| expired_set.contains(k))
            || (!self.selected_id.is_empty()
                && expired_set.contains(&(detail_acct.clone(), self.selected_id.clone())));
        if detail_expired {
            *self.bimi_detail_shown.borrow_mut() = None;
            ui.set_sender_logo(slint::Image::default());
            ui.set_sender_has_logo(false);
            ui.set_sender_verified(false);
            ui.set_sender_verified_org("".into());
            #[cfg(test)]
            self.bimi_detail_writes.set(self.bimi_detail_writes.get() + 1);
            if !self.selected_id.is_empty() {
                let sel_addr = val(&self.selected, "/from/emailAddress/address");
                if !sel_addr.is_empty()
                    && !to_revalidate
                        .iter()
                        .any(|p| p.account == detail_acct && p.message_id == self.selected_id)
                {
                    let sel_folder = val(&self.selected, "/folder");
                    let folder = if sel_folder.is_empty() {
                        default_folder
                    } else {
                        sel_folder
                    };
                    let (folder_name, folder_role) = folders
                        .iter()
                        .find(|(fid, _, _, _)| fid == &folder)
                        .map(|(_, name, role, _)| (name.clone(), role.clone()))
                        .unwrap_or_default();
                    to_revalidate.push(crate::bimi::RowProbe {
                        account: detail_acct,
                        message_id: self.selected_id.clone(),
                        folder,
                        folder_name,
                        folder_role,
                        provider,
                        sender_address: sel_addr,
                    });
                }
            }
        }
        if let Some(worker) = &self.bimi {
            for (acct, ids) in expired_ids_by_acct {
                worker.invalidate_affected_messages(&acct, &ids);
            }
            if ui.get_show_sender_logos()
                && !worker.is_ask_before_pictures()
                && !to_revalidate.is_empty()
            {
                worker.enqueue(to_revalidate);
            }
        }
    }
    /// The list row picked, by its message and kind.
    fn picked_row(&self) -> Option<usize> {
        self.entries
            .iter()
            .position(|e| e.id == self.row_id && e.child == self.row_child)
    }
    /// Runs a keyboard shortcut's command (see `shortcuts::command`): list
    /// movement and leaving search here, the rest as the toolbar runs them.
    pub fn shortcut(&mut self, command: &str, ui: &Desktop) -> Result<Option<Value>> {
        match command {
            "Clear search" => {
                ui.set_search("".into());
                self.search(ui)?;
            }
            "Open item" => match self.picked_row() {
                Some(i) => self.pick(i, ui)?,
                None if !self.entries.is_empty() => self.open_row(0, ui)?,
                None => {}
            },
            c if crate::shortcuts::step(Some(0), 1, c).is_some() => {
                let picked = self.picked_row();
                let Some(i) = crate::shortcuts::step(picked, self.entries.len(), c) else {
                    return Ok(None);
                };
                if Some(i) != picked {
                    // Like a click, but moving never expands a conversation.
                    self.focus.clear();
                    self.focus_open = true;
                    self.thread_open.clear();
                    self.open_row(i, ui)?;
                }
                self.reveal(i, ui);
            }
            c => return self.command(c, ui),
        }
        Ok(None)
    }
    /// Scrolls the list so row `i` is in view, reading the active row heights
    /// from `Desktop` (single shared source of truth for both LTR and RTL).
    fn reveal(&self, i: usize, ui: &Desktop) {
        let mail = self.section == "Mail";
        let mail_h = ui.get_row_height_mail();
        let child_h = ui.get_row_height_child();
        let chips_h = ui.get_row_height_chips();
        let other_h = ui.get_row_height_other();
        let height = |e: &Entry| {
            if !mail {
                return other_h;
            }
            let base = if e.child { child_h } else { mail_h };
            base + if e.categories.is_empty() { 0.0 } else { chips_h }
        };
        let top: f32 = self.entries.iter().take(i).map(height).sum();
        ui.set_reveal_top(top);
        ui.set_reveal_height(self.entries.get(i).map_or(0.0, height));
        ui.set_reveal(ui.get_reveal().wrapping_add(1));
    }
    /// What the toolbar's folder actions act on: the picked list row, not
    /// the message the reading pane shows.
    fn timed_job(&self, op: &str, at: Value) -> Result<Value> {
        let target = self.list_target().ok_or(crate::i18n::tr("Select an item first."))?;
        let mut request = target.job(&self.folder, Value::Null);
        request["op"] = json!(op);
        request["at"] = at;
        Ok(request)
    }
    fn list_target(&self) -> Option<ListTarget> {
        list_target(&self.section, &self.entries, &self.row_id, self.row_child, &self.selected_id, &self.selected)
    }
    fn clear_thread(&mut self, ui: &Desktop) {
        self.thread.clear();
        self.thread_tag.clear();
        self.thread_open.clear();
        self.shown_thread_open.clear();
        self.focus.clear();
        self.focus_open = true;
        ui.set_thread_before(model(vec![]));
        ui.set_thread_after(model(vec![]));
        ui.set_thread_focus(-1);
        ui.set_focus_open(true);
    }
    /// Lists the conversation of the message shown, newest first, around it.
    fn show_thread(&mut self, tag: &str, shown: &Value, ui: &Desktop) {
        self.show_thread_inner(tag, shown, ui, true);
    }
    fn show_thread_inner(&mut self, tag: &str, shown: &Value, ui: &Desktop, queue_avatars: bool) {
        let items = shown["thread"].as_array().cloned().unwrap_or_default();
        if tag != self.thread_tag {
            self.thread_open.clear();
            self.focus_open = true;
        }
        self.shown_thread_open.clone_from(&self.thread_open);
        self.thread_tag = tag.to_owned();
        let id = val(shown, "/id");
        let at = items.iter().position(|m| val(m, "/id") == id);
        let (Some(at), true) = (at, items.len() > 1) else {
            self.thread = items;
            ui.set_thread_before(model(vec![]));
            ui.set_thread_after(model(vec![]));
            ui.set_thread_focus(-1);
            ui.set_focus_open(true);
            return;
        };
        let acct = self.current().id.clone();
        let folders = &self.current().folders;
        let card = |m: &Value| {
            let date = chrono::DateTime::parse_from_rfc3339(&val(m, "/date"))
                .map(|d| crate::i18n::format_mail_datetime(&d.with_timezone(&chrono::Local)))
                .unwrap_or_default();
            let folder = val(m, "/folder");
            let place = folders
                .iter()
                .find(|f| f.0 == folder)
                .map(|f| crate::bidi::safe_identity(&crate::i18n::format_folder_name(&f.0, &f.1, &f.2)))
                .unwrap_or_default();
            let info = if place.is_empty() { date } else { format!("{date} · {place}") };
            let text = crate::bidi::strip_bidi_controls(&val(m, "/text"));
            let sender_name = val(m, "/sender");
            let sender_addr = val(m, "/address");
            let pol = self.thread_item_avatar_policy(&acct, m);
            let av = self.resolve_ui_avatar(&acct, &sender_name, &sender_addr, &pol);
            ThreadItem {
                sender: crate::bidi::safe_identity(&sender_name).into(),
                info: info.into(),
                preview: text
                    .split_whitespace()
                    .collect::<Vec<_>>()
                    .join(" ")
                    .chars()
                    .take(140)
                    .collect::<String>()
                    .into(),
                text: text.into(),
                open: self.thread_open.contains(&val(m, "/id")),
                unread: m["read"] != true,
                avatar_photo: av.slint_image(),
                has_avatar_photo: av.photo.is_some(),
                avatar_initials: av.initials.as_str().into(),
                avatar_bg: av.slint_bg(),
                avatar_fg: av.slint_fg(),
            }
        };
        let before: Vec<ThreadItem> = items[..at].iter().map(card).collect();
        let after: Vec<ThreadItem> = items[at + 1..].iter().map(card).collect();
        ui.set_thread_before(model(before));
        ui.set_thread_after(model(after));
        ui.set_thread_focus(at as i32);
        ui.set_focus_open(self.focus_open);
        self.thread = items;
        if queue_avatars {
            self.request_visible_avatars();
        }
    }
    /// A click on message `j` of the conversation in the reading pane: the
    /// message shown in full folds or unfolds; another one opens, the first
    /// click shows it in full and makes it the one replies answer.
    pub fn thread_pick(&mut self, j: usize, ui: &Desktop) -> Result<()> {
        let Some(id) = self.thread.get(j).map(|m| val(m, "/id")) else {
            return Ok(());
        };
        if id == self.selected_id {
            self.focus_open = !self.focus_open;
            ui.set_focus_open(self.focus_open);
            return Ok(());
        }
        if self.thread_open.contains(&id) {
            self.thread_open.remove(&id);
            let shown = self.selected.clone();
            self.show_thread(&self.thread_tag.clone(), &json!({"id":shown["id"],"thread":self.thread}), ui);
            return Ok(());
        }
        // The message shown before stays open above or below.
        self.thread_open.insert(self.selected_id.clone());
        self.thread_open.insert(id.clone());
        ui.set_flyout(ModelRc::default());
        self.focus = id;
        self.focus_open = true;
        match self.picked_row() {
            Some(i) => self.open_row(i, ui),
            None => Ok(()),
        }
    }
    fn proton_form(&mut self, ui: &Desktop) {
        let secret = |name: &str| Field {
            secret: true,
            ..field(name, String::new())
        };
        self.dialog(
            ui,
            "Proton Mail",
            vec![
                field("Email or username", self.setup_email.clone()),
                secret("Password"),
            ],
            None,
            &["Cancel", "Sign in"],
        );
    }
    pub fn selected_id(&self) -> String {
        self.selected_id.clone()
    }
    /// Reads the open message again so its pictures are judged afresh, after
    /// evidence about it arrived late.
    pub(crate) fn rejudge_pictures(&mut self, ui: &Desktop) {
        if let Some(i) = self.picked_row() {
            let _ = self.open_row(i, ui);
        }
    }
    /// True while the reading pane is waiting on a detail read (not yet shown).
    pub fn detail_pending(&self) -> bool {
        self.loading.detail.is_some() || self.loading.detail_awaits_list
    }
    /// The name of a file in the reading pane, for the Save dialog.
    pub fn attachment_name(&self, i: usize) -> Option<String> {
        self.selected["attachmentList"].get(i).map(|a| val(a, "/name"))
    }
    /// A job that opens or saves file `i` of the selected message.
    pub fn attachment_job(&self, i: usize, path: Option<String>) -> Option<Value> {
        if self.selected_id.is_empty() || self.attachment_name(i).is_none() {
            return None;
        }
        let file = val(&self.selected["attachmentList"][i], "/id");
        let mut job = json!({"op":"open-attachment","kind":self.kind(),"id":self.selected_id,"file":file});
        if let Some(path) = path {
            job["op"] = json!("save-attachment");
            job["path"] = json!(path);
        }
        Some(job)
    }
    /// The picked files the open compose form lists. A save or send holds
    /// them until it finishes, even if the form is cancelled meanwhile.
    pub fn held_files(&self) -> Vec<std::sync::Arc<crate::attachments::Picked>> {
        self.compose_files.iter().filter_map(|f| f.picked.clone()).collect()
    }
    /// What the open compose form already carries: bytes and files.
    pub fn compose_size(&self) -> (u64, usize) {
        (self.compose_bytes, self.compose_files.len())
    }
    /// Files read from disk for the compose form `form`, if it is still open.
    pub fn add_files(
        &mut self,
        form: u64,
        files: Vec<std::sync::Arc<crate::attachments::Picked>>,
        mut problems: Vec<String>,
        ui: &Desktop,
    ) {
        if form != self.form_version {
            return;
        }
        self.attaching = self.attaching.saturating_sub(1);
        let mut refused = 0;
        for f in files {
            let size = f.bytes.len() as u64;
            // Two pickers may have run at once: check the totals again here.
            if self.compose_files.len() >= crate::attachments::MAX_FILES {
                refused += 1;
                continue;
            }
            if self.compose_bytes + size > crate::attachments::SEND_LIMIT {
                let safe_name = crate::bidi::isolate_auto(&crate::bidi::strip_bidi_controls(&f.name));
                problems.push(crate::i18n::tr2(
                    "{} would take this message past the {} limit.",
                    &safe_name,
                    &crate::attachments::size_label(crate::attachments::SEND_LIMIT),
                ));
                continue;
            }
            self.compose_bytes += size;
            self.compose_files.push(ComposeFile { quoted_picture:false, id: f.id.clone(), name: f.name.clone(), size, picked: Some(f) });
        }
        if refused > 0 {
            problems.push(crate::i18n::tr2(
                "{} {} not attached.",
                &crate::attachments::too_many(),
                &refused,
            ));
        }
        self.show_compose_files(ui);
        ui.set_status(problems.join(" ").into());
    }
    pub fn edit_body(&mut self, text: &str, ui: &Desktop) {
        let previous = self.editor.pictures();
        self.editor.edited(text);
        let current = self.editor.pictures();
        let old = self.compose_files.len();
        self.compose_files.retain(|f| {
            (!f.quoted_picture || ui.get_has_quote())
                && (!previous.contains(&f.id) || current.contains(&f.id))
        });
        if old != self.compose_files.len() {
            self.compose_bytes = self.compose_files.iter().map(|f| f.size).sum();
            self.show_compose_files(ui);
        }
    }
    pub fn preview_draft(&self, ui: &Desktop) -> Value {
        let mut d = self.draft_base.clone();
        self.editor.save(&mut d);
        d["quoted"] = json!(ui.get_has_quote());
        if !self.editing.is_empty() { d["id"] = json!(self.editing); }
        d
    }
    pub fn add_picture(&mut self, form: u64, at: usize, result: std::result::Result<Option<std::sync::Arc<crate::attachments::Picked>>, String>, ui: &Desktop) {
        if form != self.form_version { return; }
        match result {
            Ok(Some(file)) => {
                let id = file.id.clone();
                self.add_files(form, vec![file], vec![], ui);
                if self.compose_files.iter().any(|f| f.id == id) {
                    self.editor.edited(ui.get_editor_body().as_str());
                    self.preview_version += 1;
                    ui.set_editor_body(self.editor.picture(at, &id).into());
                    ui.set_preview_blocks(model(vec![]));
                }
            }
            Ok(None) => self.add_files(form, vec![], vec![], ui),
            Err(e) => self.add_files(form, vec![], vec![e], ui),
        }
    }
    pub fn remove_file(&mut self, i: usize, ui: &Desktop) {
        if i < self.compose_files.len() {
            let gone = self.compose_files.remove(i);
            self.editor.edited(ui.get_editor_body().as_str());
            self.preview_version += 1;
            ui.set_editor_body(self.editor.remove(&gone.id).into());
            ui.set_preview_blocks(model(vec![]));
            self.compose_bytes = self.compose_bytes.saturating_sub(gone.size);
            self.show_compose_files(ui);
        }
    }
    fn show_compose_files(&self, ui: &Desktop) {
        ui.set_form_files(model(
            self.compose_files
                .iter()
                .map(|f| Attachment {
                    name: f.name.as_str().into(),
                    size: if f.id == "original-eml" && f.size == 0 { "".into() } else { crate::attachments::size_label(f.size).into() },
                    risky: false,
                })
                .collect(),
        ));
        // Room for the attach row and each file under the message body.
        ui.set_form_height(compose_height(self.fields.len(), self.compose_files.len()));
    }
}

fn compose_height(fields: usize, files: usize) -> f32 {
    let height = 150.0 + 75.0 * fields as f32 + 190.0 + 44.0 + 34.0 * files as f32;
    height.clamp(240.0, 760.0)
}
/// A file listed in the compose form: one the message already has (kept by
/// its stored id), or one the user picked, whose bytes `picked` holds.
struct ComposeFile {
    quoted_picture: bool,
    id: String,
    name: String,
    size: u64,
    picked: Option<std::sync::Arc<crate::attachments::Picked>>,
}
const MICROSOFT: &str = "Microsoft (Outlook.com, Hotmail, Live, Microsoft 365)";
/// The calendar ID behind a picked label, from the labels and IDs the event
/// form was built with (in the same order).
fn picked_calendar(base: &Value, picked: &str) -> Option<String> {
    let labels = base["calendarLabels"].as_array()?;
    let index = labels.iter().position(|l| l.as_str() == Some(picked))?;
    base["calendars"].get(index)?.as_str().map(str::to_owned)
}
/// The body the compose form opens with for `action` ("Compose", "Reply",
/// "Reply all", "Forward" or "Edit" of a draft), signed with the signature of
/// `account`, the mailbox the message is written from.
fn signed_body(action: &str, body: &str, account: &Account) -> String {
    use crate::signature::{place, Compose};
    let kind = match action {
        "Edit" => Compose::Draft,
        "Reply" | "Reply all" => Compose::Reply,
        "Forward" => Compose::Forward,
        _ => Compose::New,
    };
    place(kind, body, &account.signature)
}
const AUTO_START: &str = "Start (YYYY-MM-DD HH:MM)";
const AUTO_END: &str = "End (YYYY-MM-DD HH:MM)";
const AUTO_ZONE: &str = "Time zone";
const AUTO_EXTERNAL: &str = "Reply outside your organization (leave empty to send the same reply)";
/// The change the automatic replies form asks for. An edited time goes to
/// Microsoft as written, in the time zone the form names, or in the zone
/// written after it in brackets (how the form shows a time it can't convert
/// to the form's zone, so editing it never moves it to another zone); a time
/// left as shown (zone included) goes back exactly as Microsoft had it, so a
/// start and end kept in different zones never move. A reply message is sent only
/// when it was edited, so formatting set in Outlook survives other changes.
fn auto_reply_change(fields: &[Field], internal: &str, original: &Value) -> Result<Value> {
    use crate::autoreply::*;
    let get = |key: &str| {
        fields
            .iter()
            .find(|f| f.key == key)
            .map(canonical_field_value)
            .unwrap_or_default()
    };
    let status = value(&STATUSES, &STATUS_CHOICES, &get("Automatic replies"));
    let audience = value(&AUDIENCES, &AUDIENCE_CHOICES, &get("Send replies outside your organization"));
    let internal = internal.replace("\r\n", "\n").trim().to_owned();
    let external = match get(AUTO_EXTERNAL) {
        e if e.is_empty() => internal.clone(),
        e => e,
    };
    if status != "disabled" && internal.is_empty() {
        return Err(crate::i18n::tr("Write the automatic reply.").into());
    }
    let mut change = json!({"status":status,"externalAudience":audience});
    if status == "scheduled" {
        let zone = get(AUTO_ZONE);
        if zone.is_empty() {
            return Err(crate::i18n::tr("Enter the time zone of the start and end times.").into());
        }
        let time = |label: &str, key: &str, shown: &str| -> Result<Value> {
            let text = get(label);
            let kept = &original[key];
            if kept.is_object() && text == val(original, shown) && zone == val(original, "/shownZone") {
                return Ok(kept.clone());
            }
            let (at, own) = form_entry(&text)?;
            Ok(json!({"dateTime":at,"timeZone":own.unwrap_or_else(|| zone.clone())}))
        };
        let start = time(AUTO_START, "start", "/shownStart")?;
        let end = time(AUTO_END, "end", "/shownEnd")?;
        let backwards = match (pair_instant(&start), pair_instant(&end)) {
            (Some(s), Some(e)) => e <= s,
            _ => val(&start, "/timeZone") == val(&end, "/timeZone")
                && parse_time(&val(&end, "/dateTime")) <= parse_time(&val(&start, "/dateTime")),
        };
        if backwards {
            return Err(crate::i18n::tr("Automatic replies must end after they start.").into());
        }
        change["scheduledStartDateTime"] = start;
        change["scheduledEndDateTime"] = end;
    }
    if internal != val(original, "/internal") {
        change["internalReplyMessage"] = json!(internal);
    }
    if external != val(original, "/external") {
        change["externalReplyMessage"] = json!(external);
    }
    Ok(change)
}
/// Whether `folder` is a virtual view (`@star`, Proton All Mail / Starred,
/// or a Proton Bridge label) where `Block sender` cannot move mail out of that view.
pub(crate) fn is_virtual_folder(folder: &str, folders: &[(String, String, String, bool)]) -> bool {
    folder == "@star"
        || folders
            .iter()
            .any(|f| f.0 == folder && !crate::store::physical_folder(&f.2, f.3))
}
/// Snapshot just the visible commands when opening. A sync can update the ribbon
/// without replacing the open model, moving keyboard focus or losing scroll.
pub fn install_ribbon_menus(ui: &Desktop) {
    use slint::ComponentHandle;
    let weak = ui.as_weak();
    let search_ui = ui.as_weak();
    let mut_search = std::cell::RefCell::new((String::new(), String::new(), std::time::Instant::now()));
    ui.on_menu_character(|text| {
        !text.is_empty() && text.chars().all(|c| !c.is_control() && !('\u{f700}'..='\u{f7ff}').contains(&c))
    });
    ui.on_menu_search(move |typed, current, categories| {
        let Some(ui) = search_ui.upgrade() else { return current };
        let name = if categories { "Categorize".to_owned() } else { ui.get_menu_name().to_string() };
        let labels: Vec<SharedString> = if categories {
            ui.get_cat_options().iter().map(|o|o.name).chain([
                crate::i18n::tr("New category…").into(), crate::i18n::tr("Manage categories…").into()
            ]).collect()
        } else {
            // The More menu may end with a row that is not in the flyout.
            let extra = Some(ui.get_picture_menu_command()).filter(|c| !c.is_empty()).map(|c| ui.invoke_caption(c));
            ui.get_flyout().iter().enumerate().map(|(i,s)|ui.invoke_menu_label(s,i as i32)).chain(extra).collect()
        };
        let mut state = mut_search.borrow_mut();
        let (menu, prefix, last) = &mut *state;
        if *menu != name || current < 0 || last.elapsed() > std::time::Duration::from_millis(900) {
            prefix.clear();
        }
        *menu = name;
        *last = std::time::Instant::now();
        let typed = typed.to_lowercase();
        let find = |query: &str, start: i32| (0..labels.len()).map(|i|(i + start.max(0) as usize) % labels.len())
            .find(|&i|crate::bidi::strip_bidi_controls(&labels[i]).to_lowercase().starts_with(query));
        if !prefix.is_empty() {
            prefix.push_str(&typed);
            if let Some(i) = find(prefix, current) { return i as i32; }
        }
        *prefix = typed;
        find(prefix, current + 1).map_or(current, |i|i as i32)
    });
    ui.on_menu_items(move |name| {
        let Some(ui) = weak.upgrade() else { return ModelRc::default() };
        match name.as_str() {
            "More" | "Reader" => more_actions(&ui, name == "More"),
            "Move" => {
                let mut items: Vec<_> = ui.get_recent_ids().iter().collect();
                items.push("Move".into());
                if ui.get_ribbon_copy() { items.push("Copy to".into()); }
                model(items)
            }
            "Quick steps" => {
                let mut items: Vec<_> = ui.get_step_ids().iter().collect();
                items.push("Manage quick steps".into());
                model(items)
            }
            "Junk" | "Not junk" => {
                let mut items = vec![if ui.get_ribbon_junk() { "Not junk" } else { "Junk" }];
                sender_actions(&mut items, ui.get_ribbon_virtual());
                strings(&items)
            }
            "Reply" => {
                let mut items = vec!["Reply", "Reply all", "Forward", "Forward as attachment"];
                if ui.get_ribbon_meeting() { items.push("Reply with meeting"); }
                strings(&items)
            }
            "Trash" => {
                let mut items = vec!["Trash"];
                delete_actions(&mut items, &ui);
                strings(&items)
            }
            _ => ModelRc::default(),
        }
    });
}

fn sender_actions(items: &mut Vec<&'static str>, virtual_folder: bool) {
    if !virtual_folder { items.push("Block sender"); }
    items.extend(["Never block sender", "Junk email options…"]);
}

fn delete_actions(items: &mut Vec<&'static str>, ui: &Desktop) {
    if ui.get_ribbon_purge() { items.push("Delete permanently"); }
    else if !ui.get_ribbon_virtual() { items.push("Ignore conversation"); }
    if ui.get_ribbon_empty() { items.push("Empty folder"); }
}

fn refresh_open_menu(ui: &Desktop) {
    let old = ui.get_flyout();
    let name = ui.get_menu_name();
    if old.row_count() == 0 || matches!(name.as_str(), "Compose" | "Toggle star") { return; }
    if name == "Snooze" {
        if ui.get_ribbon_snooze() != "Snooze" {
            ui.set_flyout(ModelRc::default());
            ui.set_menu_index(-1);
        }
        return;
    }
    let next = ui.invoke_menu_items(name.clone());
    // Move and Quick steps snapshot labels and IDs together. Close if either
    // changes so an in-flight click cannot select a different destination.
    let labels = match name.as_str() {
        "Move" => Some(ui.get_ribbon_recents()),
        "Quick steps" => Some(ui.get_quick_steps()),
        _ => None,
    };
    if let Some(labels) = labels {
        if !old.iter().eq(next.iter()) || !ui.get_menu_labels().iter().eq(labels.iter()) {
            ui.set_flyout(ModelRc::default());
            ui.set_menu_index(-1);
        }
        return;
    }
    if old.iter().eq(next.iter()) { return; }
    let selected = usize::try_from(ui.get_menu_index()).ok().and_then(|i| old.row_data(i));
    let index = selected.and_then(|cmd| next.iter().position(|s| s == cmd));
    ui.set_flyout(next);
    ui.set_menu_index(index.map_or(-1, |i| i as i32));
}

fn more_actions(ui: &Desktop, overflow: bool) -> ModelRc<SharedString> {
    let mut commands: Vec<_> = if overflow {
        ui.get_ribbon_commands().iter().skip(ui.get_ribbon_count() as usize).collect()
    } else { vec![] };
    let mut items = vec![];
    if ui.get_tools().row_data(0).as_deref() == Some("Compose") {
        items.extend(["Junk email options…", "New event"]);
    } else {
        items.extend([
            "Print", if ui.get_ribbon_unread() { "Mark read" } else { "Mark unread" },
            "Categorize", "Toggle star", if ui.get_ribbon_pinned() { "Unpin" } else { "Pin" },
        ]);
        match ui.get_ribbon_snooze().as_str() {
            "Snooze" => items.push("Snooze"),
            "Unsnooze" => items.push("Unsnooze"),
            _ => {}
        }
        items.push("Move");
        match ui.get_ribbon_inbox_tab().as_str() {
            crate::focused::OTHER => items.extend(["Move to Focused", "Always move to Focused"]),
            crate::focused::FOCUSED => items.extend(["Move to Other", "Always move to Other"]),
            _ => {}
        }
        items.push(if ui.get_ribbon_junk() { "Not junk" } else { "Junk" });
        sender_actions(&mut items, ui.get_ribbon_virtual());
        delete_actions(&mut items, ui);
        items.extend(["Message details", "View message source", "New folder", "Run on folder"]);
        if ui.get_ribbon_unplaced() { items.extend(["Retry placing", "Discard waiting changes"]); }
    }
    for item in items {
        if !commands.iter().any(|command| command == item) { commands.push(item.into()); }
    }
    model(commands)
}

/// Whether a `junk-senders` / `sender` worker reply is at least as new as the
/// last one applied for `account`, so out-of-order worker replies never clobber
/// fresher sender lists on the UI thread.
pub(crate) fn newest_junk_senders(shown: &mut std::collections::HashMap<String, u64>, account: &str, v: &Value) -> bool {
    let version = v["version"].as_u64().unwrap_or(0);
    let seen = shown.entry(account.to_owned()).or_insert(0);
    if version < *seen {
        return false;
    }
    *seen = version;
    true
}
/// Prevents a stale `Store::accounts()` snapshot from rolling back any
/// account's `junk` / `junk_version` behind what the UI already applied.
pub(crate) fn preserve_newer_junk(
    incoming: &mut [Account],
    existing: &[Account],
    versions: &mut std::collections::HashMap<String, u64>,
) {
    for acc in incoming {
        let seen = versions.get(&acc.id).copied().unwrap_or(0);
        if acc.junk_version < seen {
            if let Some(prev) = existing.iter().find(|e| e.id == acc.id && e.junk_version >= acc.junk_version) {
                acc.junk = prev.junk.clone();
                acc.junk_version = prev.junk_version;
            }
        } else if let Some(prev) = existing.iter().find(|e| e.id == acc.id && e.junk_version > acc.junk_version) {
            acc.junk = prev.junk.clone();
            acc.junk_version = prev.junk_version;
            versions.insert(acc.id.clone(), prev.junk_version);
        } else {
            versions.insert(acc.id.clone(), acc.junk_version);
        }
    }
}
/// Returns `true` when `v`'s alias save version is at least as new as the
/// last one applied for `account`, so out-of-order replies never clobber fresher aliases.
pub(crate) fn newest_aliases(
    shown: &mut std::collections::HashMap<String, u64>,
    account: &str,
    v: &Value,
) -> bool {
    let version = v["version"].as_u64().unwrap_or(0);
    let seen = shown.entry(account.to_owned()).or_insert(0);
    if version < *seen {
        return false;
    }
    *seen = version;
    true
}
/// Prevents a stale `Store::accounts()` snapshot from rolling back any
/// account's `aliases` / `aliases_version` behind what the UI already applied.
pub(crate) fn preserve_newer_aliases(
    incoming: &mut [Account],
    existing: &[Account],
    versions: &mut std::collections::HashMap<String, u64>,
) {
    for acc in incoming {
        let seen = versions.get(&acc.id).copied().unwrap_or(0);
        if acc.aliases_version < seen {
            if let Some(prev) = existing
                .iter()
                .find(|e| e.id == acc.id && e.aliases_version >= acc.aliases_version)
            {
                acc.aliases = prev.aliases.clone();
                acc.aliases_version = prev.aliases_version;
            }
        } else if let Some(prev) = existing
            .iter()
            .find(|e| e.id == acc.id && e.aliases_version > acc.aliases_version)
        {
            acc.aliases = prev.aliases.clone();
            acc.aliases_version = prev.aliases_version;
            versions.insert(acc.id.clone(), prev.aliases_version);
        } else {
            versions.insert(acc.id.clone(), acc.aliases_version);
        }
    }
}
/// Result of applying a Junk email dialog action against a clone of `PagedSenders`.
#[derive(Debug)]
pub(crate) enum JunkFormOutcome {
    Page(crate::junk::PagedSenders),
    Save(crate::junk::Senders, u64),
}
/// Applies a Junk email dialog action (`"Previous"`, `"Next"`, or `"Save"`)
/// against a clone of `edit` without mutating `edit` itself. Computes the target
/// page relative to `edit.page` before any shrink-clamp so clicking Previous
/// after emptying the last page never double-decrements.
pub(crate) fn apply_junk_form_action(
    edit: &crate::junk::PagedSenders,
    action: &str,
    blocked_text: &str,
    safe_text: &str,
) -> Result<JunkFormOutcome> {
    let prev_page = edit.page;
    let mut draft = edit.clone();
    draft.apply_page(blocked_text, safe_text)?;
    if matches!(action, "Previous" | "Next") {
        let pages = draft.page_count();
        draft.page = if action == "Previous" {
            prev_page.saturating_sub(1).min(pages - 1)
        } else {
            (prev_page + 1).min(pages - 1)
        };
        return Ok(JunkFormOutcome::Page(draft));
    }
    let version = draft.version;
    Ok(JunkFormOutcome::Save(draft.into_senders(), version))
}
/// Normalizes an address entered in Add account and picks its setup preset.
fn add_account_plan(raw_email: &str) -> Result<(String, Preset)> {
    let Some(normalized) = crate::junk::normalize_address(raw_email) else {
        return Err(crate::i18n::tr("Enter your full email address, like name@example.com.").into());
    };
    let (_, domain) = normalized.rsplit_once('@').unwrap();
    Ok((normalized.clone(), preset(domain)))
}
/// Whether an automatic replies answer (a read or a save, see `jobs`) is
/// the newest for `account`: a read a change overtook ("stale") never is,
/// nor is one older than what is shown. Records the version it brings.
fn newest_auto_replies(shown: &mut std::collections::HashMap<String, u64>, account: &str, v: &Value) -> bool {
    if v["stale"] == true {
        return false;
    }
    let version = v["version"].as_u64().unwrap_or(0);
    let seen = shown.entry(account.to_owned()).or_insert(0);
    if version < *seen {
        return false;
    }
    *seen = version;
    true
}
/// The status line after a sync: complete, and how many messages the change
/// queue couldn't place on the server yet (their changes wait).
pub fn sync_status(v: &Value) -> String {
    match v["unplaced"].as_u64().unwrap_or(0) {
        0 => crate::i18n::tr("Sync complete.").into(),
        n => crate::i18n::tr_n(
            "Sync complete. {} message couldn't be found on the server for certain; its changes wait. Open it, then More, to retry or discard them.",
            "Sync complete. {} messages couldn't be found on the server for certain; its changes wait. Open it, then More, to retry or discard them.",
            n as i64,
        ),
    }
}
/// The status line after a background sync (`v`) of `account`, when the
/// number of messages the change queue couldn't place differs from what the
/// status line last told (`shown`, updated); None when it doesn't, so a
/// sync every few minutes says nothing new. A sync the user started tells
/// it through [`sync_status`]: it calls this too, so the next background
/// sync doesn't repeat it.
pub fn unplaced_changed(shown: &mut std::collections::HashMap<String, u64>, account: &str, v: &Value) -> Option<String> {
    let n = v["unplaced"].as_u64()?;
    let before = shown.insert(account.to_owned(), n).unwrap_or(0);
    if n == before {
        return None;
    }
    Some(match n {
        0 => crate::i18n::tr("Every message the change queue was looking for on the server is settled.").into(),
        n => crate::i18n::tr_n(
            "{} message couldn't be found on the server for certain; its changes wait. Open it, then More, to retry or discard them.",
            "{} messages couldn't be found on the server for certain; its changes wait. Open it, then More, to retry or discard them.",
            n as i64,
        ),
    })
}
/// The note the reading pane shows on a message the change queue couldn't
/// place on the server yet; empty for any other.
pub fn unplaced_note(v: &Value) -> String {
    let note = &v["unplaced"];
    if !note["attempts"].as_u64().is_some_and(|a| a > 0) {
        return String::new();
    }
    let why = val(note, "/why");
    let why = why.trim().trim_end_matches('.');
    if why.is_empty() {
        crate::i18n::tr(
            "Not found on the server for certain; changes wait. More: Retry placing or Discard waiting changes",
        )
        .to_owned()
    } else {
        crate::i18n::tr1(
            "Not found on the server for certain ({}); changes wait. More: Retry placing or Discard waiting changes",
            &crate::bidi::strip_bidi_controls(&crate::i18n::tr_str(why)),
        )
    }
}
pub fn provider_label(provider: &str) -> &'static str {
    match provider {
        "proton" => "Proton Mail Bridge",
        "proton-native" => "Proton Mail",
        "outlook" => "Microsoft (Outlook.com / Microsoft 365)",
        "local" => crate::i18n::tr("On this computer"),
        _ => "IMAP / SMTP",
    }
}
enum Preset {
    Microsoft,
    Proton,
    Imap(Value),
    Unknown,
}
/// Built-in settings for the big consumer providers, so most people only type a password.
fn preset(domain: &str) -> Preset {
    let label = domain.split('.').next().unwrap_or("");
    if matches!(domain, "msn.com" | "passport.com" | "windowslive.com")
        || matches!(label, "outlook" | "hotmail" | "live")
    {
        return Preset::Microsoft;
    }
    if matches!(domain, "proton.me" | "protonmail.com" | "protonmail.ch" | "pm.me") {
        return Preset::Proton;
    }
    let imap = |imap: &str, smtp: &str, smtp_port: &str, note: &str| {
        Preset::Imap(json!({
            "imapHost": imap, "imapPort": "993", "imapTls": "TLS",
            "smtpHost": smtp, "smtpPort": smtp_port,
            "smtpTls": if smtp_port == "587" { "STARTTLS" } else { "TLS" },
            "note": note,
        }))
    };
    match domain {
        "gmail.com" | "googlemail.com" => imap("imap.gmail.com", "smtp.gmail.com", "465",
            "Gmail: enter a Google app password (Google Account → Security → 2-Step Verification → App passwords at myaccount.google.com/apppasswords). Your normal Google password won't work here."),
        "icloud.com" | "me.com" | "mac.com" => imap("imap.mail.me.com", "smtp.mail.me.com", "587",
            "iCloud: enter an app-specific password from account.apple.com → Sign-In and Security."),
        "aol.com" => imap("imap.aol.com", "smtp.aol.com", "465",
            "AOL: enter an app password from AOL Account Security."),
        "fastmail.com" | "fastmail.fm" => imap("imap.fastmail.com", "smtp.fastmail.com", "465",
            "Fastmail: enter an app password from Settings → Privacy & Security."),
        "zoho.com" | "zohomail.com" => imap("imap.zoho.com", "smtp.zoho.com", "465",
            "Zoho: make sure IMAP access is on in Zoho Mail settings, then enter your password or app password."),
        "gmx.com" => imap("imap.gmx.com", "mail.gmx.com", "587", "GMX: turn on IMAP access in GMX settings first."),
        "gmx.net" | "gmx.de" => imap("imap.gmx.net", "mail.gmx.net", "587", "GMX: turn on IMAP access in GMX settings first."),
        "yandex.com" | "yandex.ru" | "ya.ru" => imap("imap.yandex.com", "smtp.yandex.com", "465",
            "Yandex: enter an app password from Yandex ID → Security."),
        _ if matches!(label, "yahoo" | "ymail" | "rocketmail") => imap("imap.mail.yahoo.com", "smtp.mail.yahoo.com", "465",
            "Yahoo: enter an app password from Yahoo Account Security → Generate app password."),
        _ => Preset::Unknown,
    }
}
fn guess_servers(email: &str) -> Value {
    let domain = email.rsplit_once('@').map(|(_, d)| d.to_lowercase()).unwrap_or_default();
    match preset(&domain) {
        Preset::Imap(v) => v,
        _ if domain.is_empty() => json!({}),
        _ => json!({"imapHost":format!("imap.{domain}"),"imapPort":"993","imapTls":"TLS",
                    "smtpHost":format!("smtp.{domain}"),"smtpPort":"465","smtpTls":"TLS"}),
    }
}
/// Toggles a task's completion. The due date goes along: the job sends a
/// task's whole editable state, so leaving it out would clear it.
pub fn complete_task(id: &str, v: &Value) -> Value {
    json!({"op":"item","kind":"tasks","body":{"id":id,"title":v["title"],"keepDue":true,"done":v["status"]!="completed"}})
}
/// Turns the event form's local date and clock times into RFC 3339 instants.
/// An end at or before the start runs into the next day (overnight events).
/// Form dates and clock times to RFC3339 local instants. An empty end date
/// means the start date; on the same day an earlier end time means overnight.
/// All-day events run from the start date through the end date inclusive.
fn event_times(date: &str, start: &str, end_date: &str, end: &str, all_day: bool) -> Result<(String, String)> {
    let parse = |d: &str| {
        NaiveDate::parse_from_str(d.trim(), "%Y-%m-%d")
            .map_err(|_| crate::i18n::tr1("Enter dates as YYYY-MM-DD, for example 2026-12-24 (got \"{}\").", &d.trim()))
    };
    let day = parse(date)?;
    let last = if end_date.trim().is_empty() { day } else { parse(end_date)? };
    if last < day {
        return Err(crate::i18n::tr("The end date is before the start date.").into());
    }
    let clock = |t: &str| {
        chrono::NaiveTime::parse_from_str(t.trim(), "%H:%M")
            .map_err(|_| crate::i18n::tr1("Enter times as HH:MM, for example 09:30 (got \"{}\").", &t.trim()))
    };
    let (from, mut to) = if all_day {
        (day.and_time(chrono::NaiveTime::MIN), (last + chrono::Duration::days(1)).and_time(chrono::NaiveTime::MIN))
    } else {
        (day.and_time(clock(start)?), last.and_time(clock(end)?))
    };
    if to <= from {
        if last != day {
            return Err(crate::i18n::tr("The event ends before it starts.").into());
        }
        to += chrono::Duration::days(1);
    }
    // In a DST gap, take the first valid instant after the missing hour.
    let local = |t: chrono::NaiveDateTime| {
        Local
            .from_local_datetime(&t)
            .earliest()
            .or_else(|| Local.from_local_datetime(&(t + chrono::Duration::hours(1))).earliest())
            .map(|t| t.format("%Y-%m-%dT%H:%M:%S%:z").to_string())
            .ok_or(crate::i18n::tr("That time doesn't exist in your time zone."))
    };
    Ok((local(from)?, local(to)?))
}
fn format_rule(v: &Value) -> String {
    let mut lines = vec![];
    for (key, title) in [
        ("conditions", crate::i18n::tr("Conditions")),
        ("exceptions", crate::i18n::tr("Exceptions")),
        ("actions", crate::i18n::tr("Actions")),
    ] {
        if let Some(rows) = v[key].as_array() {
            if rows.is_empty() {
                continue;
            }
            lines.push(title.to_string());
            for row in rows {
                lines.push(
                    ["field", "op", "type", "value"]
                        .iter()
                        .filter_map(|k| row[k].as_str())
                        .collect::<Vec<_>>()
                        .join(" "),
                );
            }
            lines.push(String::new());
        }
    }
    lines.join("\n")
}
fn move_action(account: &Account, dest: &str) -> Value {
    let mut action = json!({"type":"move","value":dest});
    if account.provider == "imap" && account.folders.iter().any(|f| f.0 == dest && f.2 == "all") {
        action["archiveAll"] = json!(true);
    }
    action
}

pub(crate) fn archive_action(account: &Account, source: &str) -> Result<Option<Value>> {
    let by_role = |role: &str| account.folders.iter().find(|f| f.2 == role).map(|f| &f.0);
    if let Some(dest) = by_role("archive") {
        return Ok(Some(json!({"type":"move","value":dest})));
    }
    if account.provider == "imap" {
        if let Some(dest) = by_role("all") {
            if source == dest {
                return Ok(None);
            }
            let inbox = by_role("inbox").ok_or(crate::i18n::tr("No Inbox for this account."))?;
            if source != inbox {
                return Ok(Some(json!({"lookupInbox":true})));
            }
            let mut action = move_action(account, dest);
            action["inbox"] = json!(inbox);
            return Ok(Some(action));
        }
    }
    Err(crate::i18n::tr("This mailbox has no matching destination folder").into())
}

/// What the toolbar's folder actions (read, star, archive, delete, move)
/// act on: the list row picked. Clicking another message of a conversation
/// in the reading pane changes which message replies answer, never this.
#[derive(Debug, PartialEq)]
struct ListTarget {
    /// A conversation's row: its tag. Empty for one message's row.
    conversation: String,
    /// The messages covered: for a conversation's row those it stood for
    /// in the folder when listed, so mail arriving later is left alone.
    messages: Vec<String>,
    unread: bool,
    flagged: bool,
}
impl ListTarget {
    fn job(&self, folder: &str, change: Value) -> Value {
        if self.conversation.is_empty() {
            json!({"op":"mail","id":self.messages[0],"body":change})
        } else {
            json!({"op":"conversation","body":{"folder":folder,"conversation":self.conversation,"messages":self.messages,"action":change}})
        }
    }
}
/// The target of the list row `row_id` (`child` under an expanded
/// conversation). `shown` is the message the reading pane shows, whose
/// state is fresher than the row's when it is the row's message.
fn list_target(section: &str, entries: &[Entry], row_id: &str, child: bool, shown_id: &str, shown: &Value) -> Option<ListTarget> {
    let row = entries.iter().find(|e| e.id == row_id && e.child == child)?;
    let shown_flag = shown["flagged"] == true;
    if section == "Mail" && !row.child && row.count > 1 && !row.members.is_empty() {
        return Some(ListTarget {
            conversation: row.conversation.clone(),
            messages: row.members.clone(),
            unread: row.unread,
            flagged: row.flagged || (shown_flag && row.members.iter().any(|m| m == shown_id)),
        });
    }
    let current = row.id == shown_id && shown.is_object();
    Some(ListTarget {
        conversation: String::new(),
        messages: vec![row.id.clone()],
        unread: if current { shown["isRead"] != true } else { row.unread },
        flagged: if current { shown_flag } else { row.flagged },
    })
}
/// Builds the print job for the current Mail or Drafts selection:
/// printing a conversation row (without an individual reading-pane card
/// focused) prints every member message of the conversation; printing a child
/// row, an individual reading-pane card, a single-message row, or a draft
/// prints that single message.
fn print_request(
    section: &str,
    kind: &str,
    entries: &[Entry],
    row_id: &str,
    row_child: bool,
    focus: &str,
    selected_id: &str,
) -> Result<Value> {
    if selected_id.is_empty() {
        return Err(crate::i18n::tr("Select a message to print first.").into());
    }
    if section == "Mail" && focus.is_empty() {
        if let Some(row) = entries.iter().find(|e| e.id == row_id && e.child == row_child) {
            if !row.child && row.count > 1 && !row.members.is_empty() {
                return Ok(json!({
                    "op": "print-conversation",
                    "conversation": row.conversation,
                    "messages": row.members,
                }));
            }
        }
    }
    Ok(json!({"op": "print-message", "kind": kind, "id": selected_id}))
}
/// Focused Inbox actions are allowed only while viewing the Inbox and when the
/// reading-pane card is not from another folder (e.g. a Sent reply picked via `thread_pick`).
fn inbox_card_allowed(in_inbox: bool, inbox_folder: &str, selected: &Value) -> bool {
    if !in_inbox {
        return false;
    }
    if selected.is_object() {
        let card_folder = val(selected, "/folder");
        if !card_folder.is_empty() && card_folder != inbox_folder {
            return false;
        }
    }
    true
}
/// The effective tab of the current Inbox row for offering "Move to Other" vs
/// "Move to Focused": uses the active Inbox tab when Focused Inbox tabs are on,
/// or the picked Inbox row's own tab when tabs are off (never a reading-pane
/// card from another tab or folder).
fn inbox_move_direction(focused_enabled: bool, inbox_tab: &str, row: Option<&Entry>) -> &'static str {
    if focused_enabled {
        crate::focused::normalize(inbox_tab).unwrap_or(crate::focused::FOCUSED)
    } else {
        row.and_then(|r| crate::focused::normalize(&r.tab))
            .unwrap_or(crate::focused::FOCUSED)
    }
}
/// The sender `(address, display_name)` of the picked Inbox list row for
/// "Always move to Focused/Other": reads from the picked row so clicking a Sent
/// reply or other-tab card in the reading pane can never override the wrong sender.
fn inbox_row_sender(
    entries: &[Entry],
    row_id: &str,
    row_child: bool,
    inbox_folder: &str,
    selected_id: &str,
    selected: &Value,
) -> Option<(String, String)> {
    let row = entries.iter().find(|e| e.id == row_id && e.child == row_child)?;
    if !row.address.trim().is_empty() {
        return Some((row.address.clone(), row.sender_name.clone()));
    }
    if selected.is_object()
        && selected_id == row.id
        && val(selected, "/folder") == inbox_folder
    {
        let address = val(selected, "/from/emailAddress/address");
        if !address.trim().is_empty() {
            return Some((address, val(selected, "/from/emailAddress/name")));
        }
    }
    None
}
/// The item a Delete acts on: the list row picked, whose detail may still
/// be on its way, or with no row picked (the calendar), the item shown.
fn delete_target(entries: &[Entry], row_id: &str, child: bool, shown_id: &str) -> String {
    entries
        .iter()
        .find(|e| e.id == row_id && e.child == child)
        .map_or_else(|| shown_id.to_owned(), |e| e.id.clone())
}
/// Calendar days, including weekends. Keep the chosen date stable across
/// time zones by sending a date with an explicit UTC clock to Graph.
fn follow_up(action: &str, today: NaiveDate, custom: Option<NaiveDate>) -> Result<Value> {
    let end = today + chrono::Duration::days(6 - i64::from(today.weekday().num_days_from_monday()));
    let due = match action {
        "Flag today" => today,
        "Flag tomorrow" => today + chrono::Duration::days(1),
        "Flag this week" => end,
        "Flag next week" => end + chrono::Duration::days(7),
        "Flag custom" => custom.ok_or(crate::i18n::tr("Choose a follow-up date."))?,
        "Flag no date" => return Ok(json!({"type":"flag","followUp":{"flagStatus":"flagged"}})),
        "Clear flag" => return Ok(json!({"type":"unflag"})),
        "Mark complete" => return Ok(json!({"type":"unflag","followUp":{"flagStatus":"complete",
            "completedDateTime":{"dateTime":chrono::Utc::now().format("%Y-%m-%dT%H:%M:%S.0000000").to_string(),"timeZone":"UTC"}}})),
        _ => return Err(crate::i18n::tr("Unknown follow-up action.").into()),
    };
    let date = |day: NaiveDate| json!({"dateTime":format!("{day}T00:00:00.0000000"),"timeZone":"UTC"});
    Ok(json!({"type":"flag","followUp":{"flagStatus":"flagged","startDateTime":date(today.min(due)),"dueDateTime":date(due)}}))
}

/// Actions on the picked list row: they need the rows of the view shown.
const ROW_ACTIONS: &[&str] = &[
    "Tomorrow 08:00", "Monday 08:00",
    "Empty folder", "Ignore conversation",
    "Flag custom", "Flag today", "Flag tomorrow", "Flag this week", "Flag next week", "Flag no date", "Mark complete", "Clear flag",
    "Pin", "Unpin", "Junk", "Not junk", "Archive", "Trash", "Toggle read", "Toggle star", "Mark read", "Mark unread", "Move", "Delete",
    "Snooze", "Unsnooze",
];
/// Actions on the item the reading pane shows (for mail, the focused
/// message): they need its detail, not the one shown before it.
const DETAIL_ACTIONS: &[&str] = &[
    "Delete permanently",
    "Sweep", "Reply with meeting", "Forward as attachment", "Copy to", "Report phishing", "Reply", "Reply all", "Forward", "Edit", "Complete", "Toggle", "Accept", "Tentative", "Decline",
    "Message details", "View message source", "Download attachments", "Categorize", "Download pictures", "Always allow pictures", "Block pictures", "Edit time", "Send now",
    "Cancel send", "Cancel & edit",
    "Print",
    "Move to Focused", "Move to Other", "Always move to Focused", "Always move to Other",
    "Block sender", "Unblock sender", "Never block sender", "Retry placing", "Discard waiting changes",
];
/// The reads the view waits on. Reads finish on the reader's threads and
/// arrive on the UI thread, which never waits for them: until they do, the
/// actions that need them answer "wait" instead of acting on what was
/// shown before.
#[derive(Debug, Default)]
struct Loading {
    /// The list read asked for and not yet shown, and the view it lists.
    list: Option<(u64, String)>,
    /// The view the rows shown list.
    shown: String,
    /// The detail read asked for and not yet shown.
    detail: Option<u64>,
    /// The detail to show comes with the list read on its way (a
    /// conversation's row was picked, whose messages it lists).
    detail_awaits_list: bool,
    /// The search box was edited and the new search not asked for yet.
    edited: bool,
    /// A read was answered while a dialog was open, and not shown.
    list_dropped: bool,
    detail_dropped: bool,
}
impl Loading {
    fn list_asked(&mut self, token: u64, view: String) {
        self.list = Some((token, view));
        // The query the read asks for is the one in the search box.
        self.edited = false;
    }
    /// Whether `token` is older than the latest list read currently awaited.
    fn list_is_stale(&self, token: u64) -> bool {
        matches!(self.list, Some((asked, _)) if token < asked)
    }
    /// The list read `token` arrived; true when the view waited on it (an
    /// older one is superseded by a newer read).
    fn list_done(&mut self, token: u64) -> bool {
        match &self.list {
            Some((asked, _)) if token < *asked => false,
            _ => {
                if let Some((_, view)) = self.list.take() {
                    self.shown = view;
                }
                self.list_dropped = false;
                true
            }
        }
    }
    /// No detail is on its way: what the pane shows is all there is.
    fn detail_settled(&mut self) {
        self.detail = None;
        self.detail_awaits_list = false;
        self.detail_dropped = false;
    }
    /// The item shown is no longer the one picked; its detail is asked for
    /// once the list on its way arrives.
    fn detail_after_list(&mut self) {
        self.detail = None;
        self.detail_awaits_list = true;
        self.detail_dropped = false;
    }
    fn detail_asked(&mut self, token: u64) {
        self.detail = Some(token);
        self.detail_awaits_list = false;
        self.detail_dropped = false;
    }
    fn detail_done(&mut self, token: u64) -> bool {
        if self.detail.is_some_and(|asked| token < asked) {
            return false;
        }
        self.detail = None;
        self.detail_dropped = false;
        true
    }
    fn dropped(&mut self, lane: crate::reader::Lane, token: u64) {
        match lane {
            crate::reader::Lane::List if self.list.as_ref().is_some_and(|(asked, _)| token >= *asked) => self.list_dropped = true,
            crate::reader::Lane::Detail if self.detail.is_some_and(|asked| token >= asked) => self.detail_dropped = true,
            _ => {}
        }
    }
    /// The rows shown are another view's than the one asked for (a new
    /// search, scope, folder or page is on its way).
    fn rows_stale(&self) -> bool {
        self.edited || self.list.as_ref().is_some_and(|(_, view)| *view != self.shown)
    }
    /// Why `action` has to wait, if it does.
    fn wait(&self, action: &str) -> Option<&'static str> {
        let row = ROW_ACTIONS.contains(&action);
        let detail = DETAIL_ACTIONS.contains(&action);
        // A page starts after the last row of the one before: paging waits
        // for that row, so two quick clicks never pass a page unread.
        let page = matches!(action, "Next page" | "Previous page");
        if (row || detail) && self.rows_stale() || page && (self.edited || self.list.is_some()) {
            Some(crate::i18n::tr("Wait for the list to finish loading."))
        } else if detail && (self.detail.is_some() || self.detail_awaits_list) {
            Some(crate::i18n::tr("Wait for the item to finish loading."))
        } else {
            None
        }
    }
}
/// The request that asks Microsoft whether the message shown is a meeting
/// invitation, once per message: the message's ID goes in the request and
/// in `asked`.
fn invitation_check(asked: &mut std::collections::HashSet<String>, shown: &str) -> Option<Value> {
    (!shown.is_empty() && asked.insert(shown.to_owned())).then(|| json!({"op":"check-invitation","body":{"message":shown}}))
}
#[cfg(test)]
mod list_target_tests {
    use super::*;

    #[test]
    fn delete_acts_on_the_row_picked_even_before_its_detail_arrives() {
        let rows = vec![row("a", 0, false, &[]), row("b", 0, false, &[])];
        // A was shown; Down picked B, whose detail is still on its way.
        assert_eq!(delete_target(&rows, "b", false, "a"), "b");
        // No row picked (the calendar): the item shown.
        assert_eq!(delete_target(&[], "", false, "event"), "event");
        // While B loads, Delete may open (it needs only the row); replies,
        // edits and toggles of the item shown wait for B.
        let mut l = Loading::default();
        l.list_asked(1, "Drafts".into());
        assert!(l.list_done(1));
        l.detail_asked(2);
        assert_eq!(l.wait("Delete"), None);
        assert_eq!(l.wait("Trash"), None);
        for action in ["Reply", "Reply all", "Forward", "Edit", "Complete", "Toggle", "Accept", "Categorize"] {
            assert_eq!(l.wait(action), Some("Wait for the item to finish loading."), "{action}");
        }
        assert_eq!(l.wait("Compose"), None, "new items need nothing shown");
        assert!(!l.detail_done(1), "an older detail is not the one waited on");
        assert!(l.detail_done(2));
        assert_eq!(l.wait("Reply"), None);
    }

    #[test]
    fn scheduled_and_snooze_actions_wait_for_what_they_act_on() {
        let mut l = Loading::default();
        l.list_asked(1, "Mail scheduled".into());
        assert!(l.list_done(1));
        l.detail_asked(2);
        for action in ["Edit time", "Send now", "Cancel send", "Cancel & edit"] {
            assert_eq!(l.wait(action), Some("Wait for the item to finish loading."), "{action}");
        }
        assert!(l.detail_done(2));
        l.list_asked(3, "Mail inbox from:ann".into());
        for action in ["Snooze", "Unsnooze", "Edit time", "Send now", "Cancel send", "Cancel & edit"] {
            assert_eq!(l.wait(action), Some("Wait for the list to finish loading."), "{action}");
        }
        assert!(l.list_done(3));
        for action in ["Snooze", "Unsnooze", "Send now"] {
            assert_eq!(l.wait(action), None, "{action}");
        }
    }

    #[test]
    fn junk_and_placement_actions_wait_for_what_they_act_on() {
        let mut l = Loading::default();
        l.list_asked(1, "Mail inbox".into());
        assert!(l.list_done(1));
        l.detail_asked(2);
        // Row-only junk actions act on the picked row even while detail loads.
        for action in ["Junk", "Not junk"] {
            assert_eq!(l.wait(action), None, "{action}");
        }
        // Detail-dependent junk and placement actions wait for the detail read.
        for action in ["Block sender", "Never block sender", "Retry placing", "Discard waiting changes"] {
            assert_eq!(l.wait(action), Some("Wait for the item to finish loading."), "{action}");
        }
        assert!(l.detail_done(2));
        // When a new list replaces the rows, all of them wait for the list.
        l.list_asked(3, "Mail junk".into());
        for action in ["Junk", "Not junk", "Block sender", "Never block sender", "Retry placing", "Discard waiting changes"] {
            assert_eq!(l.wait(action), Some("Wait for the list to finish loading."), "{action}");
        }
        assert!(l.list_done(3));
        for action in ["Junk", "Not junk", "Block sender", "Never block sender", "Retry placing", "Discard waiting changes"] {
            assert_eq!(l.wait(action), None, "{action}");
        }
    }

    #[test]
    fn row_actions_wait_while_another_list_replaces_the_rows() {
        let mut l = Loading::default();
        l.list_asked(1, "Mail inbox".into());
        assert!(l.list_done(1));
        // The same view read again (a sync): its rows stay actionable.
        l.list_asked(2, "Mail inbox".into());
        assert_eq!(l.wait("Trash"), None);
        // A new search is on its way: the old rows are not its results.
        l.list_asked(3, "Mail inbox from:ann".into());
        for action in ["Trash", "Archive", "Mark read", "Toggle star", "Move", "Delete", "Reply", "Categorize"] {
            assert_eq!(l.wait(action), Some("Wait for the list to finish loading."), "{action}");
        }
        // A superseded answer does not end the wait; the newest does.
        assert!(!l.list_done(2));
        assert!(l.wait("Trash").is_some());
        assert!(l.list_done(3));
        assert_eq!(l.wait("Trash"), None);
        // A read answered while a dialog was open is asked for again.
        l.list_asked(4, "Mail archive".into());
        l.dropped(crate::reader::Lane::List, 4);
        assert!(l.list_dropped);
        l.dropped(crate::reader::Lane::Detail, 9);
        assert!(!l.detail_dropped, "no detail was waited on");
        assert!(l.list_done(4) && !l.list_dropped);
    }

    fn row(id: &str, count: usize, child: bool, members: &[&str]) -> Entry {
        Entry {
            id: id.into(),
            conversation: "trip".into(),
            count,
            child,
            unread: true,
            members: members.iter().map(|m| m.to_string()).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn folder_actions_act_on_the_picked_row_not_the_card_shown() {
        let entries = [
            row("5", 3, false, &["5", "2", "1"]),
            row("5", 1, true, &[]),
            row("2", 1, true, &[]),
            row("1", 1, true, &[]),
            Entry { id: "9".into(), conversation: "other".into(), count: 1, members: vec!["9".into()], ..Default::default() },
        ];
        // The reading pane shows the conversation's reply in Sent, "6".
        let sent = json!({"id":"6","isRead":true,"flagged":true});
        let target = list_target("Mail", &entries, "5", false, "6", &sent).unwrap();
        assert_eq!(target.messages, ["5", "2", "1"], "the messages the row stood for, not the card");
        assert!(target.unread && !target.flagged, "the Sent card's flag is not the row's");
        let job = target.job("Inbox", json!({"type":"move","value":"Trash"}));
        assert_eq!(job, json!({"op":"conversation","body":{"folder":"Inbox","conversation":"trip","messages":["5","2","1"],"action":{"type":"move","value":"Trash"}}}));
        // A message picked under its expanded conversation: that message only.
        let child = list_target("Mail", &entries, "2", true, "6", &sent).unwrap();
        assert_eq!(child.job("Inbox", json!({"type":"flag"})), json!({"op":"mail","id":"2","body":{"type":"flag"}}));
        assert!(child.unread && !child.flagged);
        // A single message's row shown in full: its own, fresher, state.
        let shown = json!({"id":"9","isRead":true,"flagged":true});
        let single = list_target("Mail", &entries, "9", false, "9", &shown).unwrap();
        assert_eq!((single.messages.clone(), single.unread, single.flagged), (vec!["9".to_owned()], false, true));
        assert_eq!(list_target("Mail", &entries, "7", false, "6", &sent), None, "no row picked");
    }

    #[test]
    fn the_invitation_check_asks_about_the_message_shown_once() {
        let mut asked = std::collections::HashSet::new();
        // The row stands for "5"; the pane shows its conversation's "6".
        assert_eq!(invitation_check(&mut asked, "6"), Some(json!({"op":"check-invitation","body":{"message":"6"}})));
        assert!(asked.contains("6") && !asked.contains("5"));
        assert_eq!(invitation_check(&mut asked, "6"), None, "asked once");
        assert_eq!(invitation_check(&mut asked, ""), None);
    }

    #[test]
    fn inbox_focused_actions_follow_picked_inbox_row_and_disallow_non_inbox_cards() {
        let entries = [
            Entry {
                id: "m1".into(),
                conversation: "c1".into(),
                count: 2,
                child: false,
                unread: true,
                members: vec!["m1".into(), "m0".into()],
                address: "alice@example.test".into(),
                sender_name: "Alice".into(),
                tab: "focused".into(),
                ..Default::default()
            },
            Entry {
                id: "m2".into(),
                conversation: "c2".into(),
                count: 1,
                child: false,
                unread: false,
                members: vec!["m2".into()],
                address: "deals@shop.test".into(),
                sender_name: "Deals".into(),
                tab: "other".into(),
                ..Default::default()
            },
        ];
        // After thread_pick of a Sent reply in the same conversation, Focused Inbox
        // actions are disallowed so the user's own address can never be overridden.
        let sent_card = json!({
            "id": "sent-reply",
            "folder": "Sent",
            "inferenceClassification": "other",
            "from": {"emailAddress": {"name": "Me", "address": "me@example.test"}}
        });
        assert!(!inbox_card_allowed(true, "Inbox", &sent_card));
        assert!(!inbox_card_allowed(false, "Sent", &Value::Null));

        // After thread_pick of an other-tab Inbox card in the same conversation:
        // allowed because it is an Inbox card, direction follows the active Inbox tab
        // ("focused"), and "Always move" uses the picked Inbox row's sender (Alice),
        // NOT the other-tab card's sender (bot@example.test).
        let other_tab_inbox_card = json!({
            "id": "m-other",
            "folder": "Inbox",
            "inferenceClassification": "other",
            "from": {"emailAddress": {"name": "Bot", "address": "bot@example.test"}}
        });
        assert!(inbox_card_allowed(true, "Inbox", &other_tab_inbox_card));
        assert_eq!(
            inbox_move_direction(true, "focused", entries.first()),
            "focused",
            "direction follows the active Inbox tab, not the other-tab reading-pane card"
        );
        assert_eq!(
            inbox_move_direction(false, "focused", entries.get(1)),
            "other",
            "when Focused tabs are off, direction follows the picked Inbox row's tab"
        );
        assert_eq!(
            inbox_row_sender(&entries, "m1", false, "Inbox", "m-other", &other_tab_inbox_card),
            Some(("alice@example.test".into(), "Alice".into())),
            "Always move must use the picked Inbox row's sender, not the reading-pane card's"
        );
        assert_eq!(
            inbox_row_sender(&entries, "m1", false, "Inbox", "sent-reply", &sent_card),
            Some(("alice@example.test".into(), "Alice".into()))
        );
    }

    #[test]
    fn print_request_prints_collapsed_conversation_and_keeps_single_card_printing() {
        let entries = [
            row("m3", 3, false, &["m3", "m2", "m1"]),
            row("m3", 1, true, &[]),
            row("m2", 1, true, &[]),
            row("m1", 1, true, &[]),
            Entry {
                id: "m9".into(),
                conversation: "solo".into(),
                count: 1,
                members: vec!["m9".into()],
                ..Default::default()
            },
        ];
        // Collapsed (or parent) conversation row with no individual reading-pane card focused.
        assert_eq!(
            print_request("Mail", "Mail", &entries, "m3", false, "", "m3").unwrap(),
            json!({"op":"print-conversation","conversation":"trip","messages":["m3","m2","m1"]})
        );
        // Individual child row under an expanded conversation: single message only.
        assert_eq!(
            print_request("Mail", "Mail", &entries, "m2", true, "", "m2").unwrap(),
            json!({"op":"print-message","kind":"Mail","id":"m2"})
        );
        // Individual card clicked in the reading pane (`focus` set): single message only.
        assert_eq!(
            print_request("Mail", "Mail", &entries, "m3", false, "m1", "m1").unwrap(),
            json!({"op":"print-message","kind":"Mail","id":"m1"})
        );
        // Single-message row: single message print.
        assert_eq!(
            print_request("Mail", "Mail", &entries, "m9", false, "", "m9").unwrap(),
            json!({"op":"print-message","kind":"Mail","id":"m9"})
        );
        // Drafts always use single-message print.
        assert_eq!(
            print_request("Drafts", "drafts", &entries, "d1", false, "", "d1").unwrap(),
            json!({"op":"print-message","kind":"drafts","id":"d1"})
        );
        // Nothing selected fails cleanly.
        assert!(print_request("Mail", "Mail", &entries, "", false, "", "").is_err());
    }

    #[test]
    fn select_inbox_tab_and_toggle_focused_clear_stale_rows_picked_and_tools_before_refresh() {
        use slint::{ComponentHandle, Model};
        use std::sync::Once;
        struct HeadlessPlatform;
        impl slint::platform::Platform for HeadlessPlatform {
            fn create_window_adapter(
                &self,
            ) -> std::result::Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(slint::platform::software_renderer::MinimalSoftwareWindow::new(
                    slint::platform::software_renderer::RepaintBufferType::ReusedBuffer,
                ))
            }
        }
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            let _ = slint::platform::set_platform(Box::new(HeadlessPlatform));
        });

        let tmp = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(crate::store::Store::open(tmp.path()).unwrap());
        let ui = Desktop::new().unwrap();
        let reader = crate::reader::Reader::new(store, ui.as_weak());
        let account = Account {
            id: "a1".into(),
            email: "me@example.test".into(),
            provider: "imap".into(),
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        };
        let mut w = Workspace::new(reader, vec![account]).unwrap();

        let seed_stale = |w: &mut Workspace, ui: &Desktop| {
            w.entries = vec![Entry {
                id: "focused-1".into(),
                title: "Focused mail".into(),
                subtitle: "Alice".into(),
                tab: "focused".into(),
                ..Default::default()
            }];
            w.row_id = "focused-1".into();
            w.selected_id = "focused-1".into();
            w.selected = json!({"id":"focused-1","folder":"INBOX","subject":"Focused mail"});
            ui.set_rows(model(vec![Row {
                title: "Focused mail".into(),
                subtitle: "Alice".into(),
                meta: "2026-12-10".into(),
                unread: true,
                preview: "Hi".into(),
                count: 1,
                child: false,
                expanded: false,
                chips: model(vec![]),
                initials: "A".into(),
                avatar_hue: 0,
                ..Default::default()
            }]));
            ui.set_picked(0);
            ui.set_subject("Focused mail".into());
            ui.set_body("Body".into());
            ui.set_reading_chips(model(vec![crate::CategoryChip::default()]));
            ui.set_cat_menu_open(true);
            ui.set_body_blocks(model(vec![crate::BodyBlock::default()]));
            ui.set_blocked_pictures(true);
            ui.set_trusted_pictures(true);
            ui.set_known_sender(true);
            ui.set_tools(strings(&["Reply", "Archive", "Trash"]));
        };

        // Switching to Other tab must immediately clear stale Focused rows, entries, picked, and tools.
        seed_stale(&mut w, &ui);
        w.select_inbox_tab("other", &ui).unwrap();
        assert_eq!(ui.get_inbox_tab().as_str(), "other");
        assert!(w.entries.is_empty(), "entries cleared on tab switch");
        assert_eq!(ui.get_rows().row_count(), 0, "UI rows cleared on tab switch");
        assert_eq!(ui.get_picked(), -1, "picked reset on tab switch");
        assert_eq!(ui.get_tools().row_count(), 0, "tools cleared on tab switch");
        assert!(w.selected_id.is_empty(), "selected_id cleared on tab switch");
        assert!(ui.get_subject().is_empty(), "reading pane subject cleared on tab switch");

        assert_eq!(ui.get_reading_chips().row_count(), 0);
        assert!(!ui.get_cat_menu_open());
        assert_eq!(ui.get_body_blocks().row_count(), 0);
        assert!(!ui.get_blocked_pictures() && !ui.get_trusted_pictures() && !ui.get_known_sender());

        // Toggling Focused Inbox off while in Mail must also clear stale rows, entries, picked, and tools.
        seed_stale(&mut w, &ui);
        w.toggle_focused(false, &ui).unwrap();
        assert!(!ui.get_focused_enabled());
        assert!(w.entries.is_empty(), "entries cleared on toggle_focused");
        assert_eq!(ui.get_rows().row_count(), 0, "UI rows cleared on toggle_focused");
        assert_eq!(ui.get_picked(), -1, "picked reset on toggle_focused");
        assert_eq!(ui.get_tools().row_count(), 0, "tools cleared on toggle_focused");
        assert!(w.selected_id.is_empty(), "selected_id cleared on toggle_focused");
        assert!(ui.get_subject().is_empty(), "reading pane subject cleared on toggle_focused");
    }
}
#[cfg(test)]
mod sidebar_tests {
    use super::*;

    #[test]
    fn standard_folders_come_first_in_outlooks_order() {
        use slint::ComponentHandle;
        use std::sync::Once;
        struct HeadlessPlatform;
        impl slint::platform::Platform for HeadlessPlatform {
            fn create_window_adapter(
                &self,
            ) -> std::result::Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
                Ok(slint::platform::software_renderer::MinimalSoftwareWindow::new(
                    slint::platform::software_renderer::RepaintBufferType::ReusedBuffer,
                ))
            }
        }
        static INIT: Once = Once::new();
        INIT.call_once(|| {
            let _ = slint::platform::set_platform(Box::new(HeadlessPlatform));
        });
        let tmp = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(crate::store::Store::open(tmp.path()).unwrap());
        let ui = Desktop::new().unwrap();
        let reader = crate::reader::Reader::new(store, ui.as_weak());
        let f = |id: &str, name: &str, role: &str| (id.to_string(), name.to_string(), role.to_string(), false);
        // Outlook lists top-level folders alphabetically, then subfolders.
        let account = Account {
            id: "a1".into(),
            email: "me@example.test".into(),
            provider: "graph".into(),
            folders: vec![
                f("ar", "Archive", "archive"),
                f("ch", "Conversation History", ""),
                f("de", "Deleted Items", "trash"),
                f("dr", "Drafts", "drafts"),
                f("in", "Inbox", "inbox"),
                f("ju", "Junk Email", "junk"),
                f("ou", "Outbox", ""),
                f("se", "Sent Items", "sent"),
                f("pr", "Projects", ""),
                f("in-a", "Inbox / Receipts", ""),
                f("pr-a", "Projects / Bareed", ""),
            ],
            ..Default::default()
        };
        let w = Workspace::new(reader, vec![account]).unwrap();
        let names: Vec<String> = w.sidebar().into_iter().map(|f| f.1).collect();
        assert_eq!(
            names,
            [
                "Inbox", "Starred", "Drafts", "Server drafts", "Sent Items", "Scheduled", "Snoozed",
                "Archive", "Junk Email", "Deleted Items", "Conversation History", "Outbox", "Projects",
                "Inbox / Receipts", "Projects / Bareed",
            ]
        );
    }
}
#[cfg(test)]
mod setup_tests {
    use super::*;
    #[test]
    fn email_domains_pick_the_right_setup() {
        for d in ["outlook.com", "hotmail.co.uk", "live.com", "msn.com", "outlook.sa"] {
            assert!(matches!(preset(d), Preset::Microsoft), "{d}");
        }
        assert!(matches!(preset("pm.me"), Preset::Proton));
        let Preset::Imap(g) = preset("gmail.com") else { panic!("gmail") };
        assert_eq!(g["imapHost"], "imap.gmail.com");
        let Preset::Imap(i) = preset("icloud.com") else { panic!("icloud") };
        assert_eq!((i["smtpPort"].as_str(), i["smtpTls"].as_str()), (Some("587"), Some("STARTTLS")));
        assert!(matches!(preset("yahoo.co.jp"), Preset::Imap(_)));
        assert!(matches!(preset("example.org"), Preset::Unknown));
        assert!(matches!(preset("liveevents.org"), Preset::Unknown));
        assert_eq!(guess_servers("me@example.org")["smtpHost"], "smtp.example.org");
    }
}
#[cfg(test)]
mod event_form_tests {
    use serde_json::json;

    #[test]
    fn calendars_with_the_same_name_stay_apart_in_the_picker() {
        let source = |id: &str, name: &str| crate::calendar::Source {
            id: id.into(), name: name.into(), color: None, shown: true, can_edit: true, default: false,
        };
        let writable = [source("a", "Work"), source("b", "Calendar"), source("c", "Work"), source("d", "Work 2"), source("e", "work")];
        let labels = crate::calendar::labels(&writable);
        assert_eq!(labels, ["Work", "Calendar", "Work 3", "Work 2", "work 4"]);
        let base = json!({"calendars":["a","b","c","d","e"],"calendarLabels":labels});
        for (label, id) in [("Work", "a"), ("Work 3", "c"), ("Work 2", "d"), ("work 4", "e")] {
            assert_eq!(super::picked_calendar(&base, label).as_deref(), Some(id), "{label}");
        }
        assert_eq!(super::picked_calendar(&base, "Nope"), None);
    }

    #[test]
    fn the_picker_and_the_sidebar_give_each_calendar_the_same_label() {
        let source = |id: &str, name: &str, can_edit: bool| crate::calendar::Source {
            id: id.into(), name: name.into(), color: None, shown: true, can_edit, default: false,
        };
        // A read-only "Work" first: labelled alone, the writable one would be
        // "Work" in the picker but "Work 2" in the sidebar.
        let all = [source("shared", "Work", false), source("mine", "Work", true), source("home", "Home", true)];
        let sidebar: Vec<(String, String)> = all.iter().map(|c| c.id.clone()).zip(crate::calendar::labels(&all)).collect();
        assert_eq!(sidebar, [("shared".into(), "Work".into()), ("mine".into(), "Work 2".into()), ("home".into(), "Home".into())]);
        let picker: Vec<(String, String)> = crate::calendar::writable_labels(&all).into_iter().map(|(c, l)| (c.id, l)).collect();
        assert_eq!(picker, [("mine".to_owned(), "Work 2".to_owned()), ("home".to_owned(), "Home".to_owned())]);
        for pair in &picker {
            assert!(sidebar.contains(pair), "{pair:?} reads the same in the sidebar");
        }
        let base = json!({"calendars":["mine","home"],"calendarLabels":["Work 2","Home"]});
        assert_eq!(super::picked_calendar(&base, "Work 2").as_deref(), Some("mine"));
        assert_eq!(super::picked_calendar(&base, "Work"), None, "the read-only calendar is never offered");
    }

    #[test]
    fn refresh_in_an_outlook_calendar_refreshes_the_calendars() {
        assert_eq!(super::refresh_request("Calendar", "outlook"), json!({"op":"refresh-organizer","kind":"calendar"}));
        assert_eq!(super::refresh_request("Tasks", "outlook"), json!({"op":"refresh-organizer","kind":"tasks"}));
        assert_eq!(super::refresh_request("Mail", "outlook"), json!({"op":"sync"}));
        assert_eq!(super::refresh_request("Calendar", "imap"), json!({"op":"sync"}));
    }

    #[test]
    fn only_likely_meeting_messages_are_checked_and_only_confirmed_ones_are_answerable() {
        let m = |kind: &str, subject: &str, body: &str| json!({"@odata.type":kind,"subject":subject,"body":{"content":body}});
        let c = |v: &serde_json::Value| super::invitation_candidate(v, true);
        assert!(c(&m("#microsoft.graph.eventMessageRequest", "Sync", "")));
        assert!(c(&json!({"meetingMessageType":"meetingRequest","subject":"Sync"})));
        assert!(c(&m("#microsoft.graph.eventMessage", "Updated: Sync", "")), "typed only as an eventMessage");
        assert!(c(&m("", "Invitation: Lunch @ Fri", "")), "an invitation from another calendar");
        assert!(c(&m("", "Updated invitation: Lunch", "")));
        assert!(c(&m("", "Lunch", "Attached: invite.ics")), "a calendar file");
        assert!(c(&m("", "Weekly sync", "Join Microsoft Teams Meeting\nhttps://teams.microsoft.com/l/meetup-join/x")));
        assert!(!super::invitation_candidate(&m("", "Weekly sync", "https://teams.microsoft.com/l/meetup-join/x"), false), "outside the Inbox");
        assert!(!c(&m("#microsoft.graph.eventMessageResponse", "Accepted: Sync", "")));
        assert!(!c(&m("#microsoft.graph.eventMessage", "Canceled: Sync", "")));
        assert!(!c(&json!({"@odata.type":"#microsoft.graph.eventMessage","meetingMessageType":"meetingCancelled","subject":"Sync"})));
        assert!(!c(&m("", "Quarterly report", "See the attached PDF.")));
        // A guess is not an answerable invitation: Microsoft must confirm it.
        let mut conference = m("", "Invitation: Conference", "Programme attached as PDF.");
        conference["hasAttachments"] = json!(true);
        assert!(c(&conference) && !super::confirmed_invitation(&conference));
        conference["meeting"] = json!({"invitation":false,"event":""});
        assert!(!super::confirmed_invitation(&conference));
        conference["meeting"] = json!({"invitation":true,"event":"e1"});
        assert!(super::confirmed_invitation(&conference));
    }
    #[test]
    fn overnight_and_all_day_times_from_the_form() {
        let hours = |(s, e): (String, String)| {
            (chrono::DateTime::parse_from_rfc3339(&e).unwrap() - chrono::DateTime::parse_from_rfc3339(&s).unwrap()).num_hours()
        };
        assert_eq!(hours(super::event_times("2026-12-12", "22:00", "2026-12-12", "01:00", false).unwrap()), 3);
        assert_eq!(hours(super::event_times("2026-12-12", "22:00", "", "01:00", false).unwrap()), 3);
        let (s, e) = super::event_times("2026-12-24", "", "2026-12-24", "", true).unwrap();
        assert!(s.starts_with("2026-12-24T00:00:00") && e.starts_with("2026-12-25T00:00:00"));
        // Multi-day: a conference and a three-day all-day trip.
        assert_eq!(hours(super::event_times("2026-12-14", "09:00", "2026-12-16", "17:00", false).unwrap()), 56);
        let (s, e) = super::event_times("2026-12-24", "", "2026-12-26", "", true).unwrap();
        assert!(s.starts_with("2026-12-24T00:00:00") && e.starts_with("2026-12-27T00:00:00"));
        assert!(super::event_times("2026-12-24", "09:00", "2026-12-23", "10:00", false).is_err());
        assert!(super::event_times("2026-12-24", "", "2026-12-23", "", true).is_err());
        assert!(super::event_times("24/12/2026", "09:00", "", "10:00", false).is_err());
        assert!(super::event_times("2026-12-24", "9am", "", "10:00", false).is_err());
    }
}

/// "Name <address>", quoting a name that would otherwise read as several recipients.
fn mailbox(entry: &Value) -> Option<(String, String)> {
    let raw_addr = entry.pointer("/emailAddress/address")?.as_str()?.trim();
    let address = crate::bidi::strip_bidi_controls(raw_addr);
    let address = address.trim();
    if address.is_empty() {
        return None;
    }
    let raw_name = entry.pointer("/emailAddress/name").and_then(Value::as_str).unwrap_or("").trim();
    let name = crate::bidi::strip_bidi_controls(raw_name);
    let name = name.trim();
    let text = if name.is_empty() || name.eq_ignore_ascii_case(address) {
        address.to_owned()
    } else if name.contains([',', ';', '<', '>', '"', '(', ')', '@', ':', '\\']) {
        format!("\"{}\" <{address}>", name.replace('\\', "\\\\").replace('"', "\\\""))
    } else {
        format!("{name} <{address}>")
    };
    Some((avatar::normalize_email(address), text))
}

/// The To and Cc lines of a reply to everyone: the sender (or Reply-To) and the
/// original To recipients, then the original Cc, without the user's own
/// address and without anyone twice.
fn reply_all(message: &Value, me: &str) -> (String, String) {
    let mut seen = std::collections::HashSet::from([avatar::normalize_email(me)]);
    let mut take = |entries: Vec<&Value>| {
        entries
            .into_iter()
            .filter_map(mailbox)
            .filter(|(address, _)| seen.insert(address.clone()))
            .map(|(_, text)| text)
            .collect::<Vec<_>>()
            .join(", ")
    };
    let list = |pointer: &str| message.pointer(pointer).and_then(Value::as_array).map(|a| a.iter().collect::<Vec<_>>()).unwrap_or_default();
    let mut to = list("/replyTo");
    if to.is_empty() {
        to.extend(message.get("from"));
    }
    to.extend(list("/toRecipients"));
    let to = take(to);
    let cc = take(list("/ccRecipients"));
    (to, cc)
}

#[cfg(test)]
mod reply_all_tests {
    use super::reply_all;
    use serde_json::json;

    fn who(name: &str, address: &str) -> serde_json::Value {
        json!({"emailAddress":{"name":name,"address":address}})
    }

    #[test]
    fn everyone_but_me_once_with_names_kept_safe() {
        let message = json!({
            "from": who("Ann Lee", "ann@x.test"),
            "toRecipients": [who("Me", "ME@mine.test"), who("Doe, Jo", "jo@x.test"), who("", "ann@x.test")],
            "ccRecipients": [who("Bo \"B\" Ray", "bo@y.test"), who("Jo", "JO@x.test"), who("", "")]
        });
        let (to, cc) = reply_all(&message, "me@mine.test");
        assert_eq!(to, r#"Ann Lee <ann@x.test>, "Doe, Jo" <jo@x.test>"#);
        assert_eq!(cc, r#""Bo \"B\" Ray" <bo@y.test>"#);
        for line in [&to, &cc] {
            assert!(crate::provider::mime::recipients(line).is_ok(), "{line}");
        }
        let with_reply_to = json!({"from": who("List", "list@x.test"), "replyTo": [who("Ann", "ann@x.test")], "toRecipients": [who("List", "list@x.test")]});
        assert_eq!(reply_all(&with_reply_to, "me@mine.test").0, "Ann <ann@x.test>, List <list@x.test>");
    }
}

#[cfg(test)]
mod account_settings_tests {
    use super::*;
    use crate::signature::Signature;

    fn account(id: &str, text: &str, new_messages: bool, replies: bool) -> Account {
        Account { id: id.into(), email: format!("{id}@x.test"), provider: "outlook".into(),
                  signature: Signature { text: text.into(), new_messages, replies }, ..Default::default() }
    }

    #[test]
    fn each_mailbox_signs_with_its_own_signature_and_drafts_are_never_signed_again() {
        let work = account("work", "Sam Lee\nContoso", true, true);
        let home = account("home", "Sam", false, true);
        assert_eq!(signed_body("Compose", "", &work), "\n\n-- \nSam Lee\nContoso");
        assert_eq!(signed_body("Compose", "", &home), "", "home signs replies only");
        assert_eq!(signed_body("Reply", "", &home), "\n\n-- \nSam");
        assert_eq!(signed_body("Reply all", "", &work), "\n\n-- \nSam Lee\nContoso");
        let forward = signed_body("Forward", "Original text", &work);
        assert_eq!(forward, "\n\n-- \nSam Lee\nContoso\n\nOriginal text");
        // Editing a saved draft keeps its body exactly, signed or not.
        let draft = format!("Hello{forward}");
        assert_eq!(signed_body("Edit", &draft, &work), draft);
        assert_eq!(signed_body("Edit", "Unsigned", &work), "Unsigned");
        assert_eq!(signed_body("Compose", "", &account("none", "", true, true)), "");
    }

    fn form(status: &str, start: &str, end: &str, zone: &str, audience: &str, external: &str) -> Vec<Field> {
        vec![
            choose("Automatic replies", &[status]),
            field(AUTO_START, start.into()),
            field(AUTO_END, end.into()),
            field(AUTO_ZONE, zone.into()),
            choose("Send replies outside your organization", &[audience]),
            field(AUTO_EXTERNAL, external.into()),
        ]
    }

    #[test]
    fn the_automatic_replies_form_sends_times_in_their_zone_and_only_edited_messages() {
        let original = json!({"internal":"Away.","external":"Away."});
        let scheduled = form("On during a time range", "2026-12-20 08:00", "2026-12-27 17:30", "Pacific Standard Time", "My contacts only", "");
        let change = auto_reply_change(&scheduled, "Away.\r\n", &original).unwrap();
        assert_eq!(change, json!({"status":"scheduled","externalAudience":"contactsOnly",
            "scheduledStartDateTime":{"dateTime":"2026-12-20T08:00:00","timeZone":"Pacific Standard Time"},
            "scheduledEndDateTime":{"dateTime":"2026-12-27T17:30:00","timeZone":"Pacific Standard Time"}}),
            "unchanged messages are left out");
        let on = form("On", "", "", "", "Everyone outside", "Out of office.");
        let change = auto_reply_change(&on, "Back Monday.", &original).unwrap();
        assert_eq!(change, json!({"status":"alwaysEnabled","externalAudience":"all",
            "internalReplyMessage":"Back Monday.","externalReplyMessage":"Out of office."}));
        // An empty outside reply sends the inside one.
        let change = auto_reply_change(&form("On", "", "", "", "No", ""), "Back Monday.", &original).unwrap();
        assert_eq!(change["externalReplyMessage"], "Back Monday.");
        assert_eq!(change["externalAudience"], "none");
        let off = auto_reply_change(&form("Off", "", "", "", "No", ""), "", &original).unwrap();
        assert_eq!(off["status"], "disabled");
        // Mistakes are caught before anything is sent.
        let backwards = form("On during a time range", "2026-12-27 17:00", "2026-12-20 08:00", "UTC", "No", "");
        assert!(auto_reply_change(&backwards, "Away.", &original).is_err());
        let no_zone = form("On during a time range", "2026-12-20 08:00", "2026-12-27 17:00", " ", "No", "");
        assert!(auto_reply_change(&no_zone, "Away.", &original).is_err());
        let bad_time = form("On during a time range", "20.12.2026 08:00", "2026-12-27 17:00", "UTC", "No", "");
        assert!(auto_reply_change(&bad_time, "Away.", &original).is_err());
        assert!(auto_reply_change(&form("On", "", "", "", "No", ""), "  ", &original).is_err(), "an empty reply");
    }

    #[test]
    fn a_schedule_with_two_zones_keeps_each_time_unless_it_is_edited() {
        // Microsoft has the start in Tokyo and the end in Berlin; the form
        // shows both in Tokyo time (the start's zone).
        let start = json!({"dateTime":"2026-12-20T08:00:00.0000000","timeZone":"Tokyo Standard Time"});
        let end = json!({"dateTime":"2026-12-27T17:00:00.0000000","timeZone":"W. Europe Standard Time"});
        let shown_end = crate::autoreply::shown_in(&end, "Tokyo Standard Time");
        assert_eq!(shown_end, "2026-12-28 01:00", "the same instant in the shown zone");
        let original = json!({"internal":"Away.","external":"Away.","start":start,"end":end,
            "shownStart":"2026-12-20 08:00","shownEnd":shown_end,"shownZone":"Tokyo Standard Time"});
        let scheduled = |s: &str, e: &str, zone: &str| form("On during a time range", s, e, zone, "No", "");

        // Nothing edited: both go back exactly as Microsoft has them.
        let change = auto_reply_change(&scheduled("2026-12-20 08:00", "2026-12-28 01:00", "Tokyo Standard Time"), "Away.", &original).unwrap();
        assert_eq!(change["scheduledStartDateTime"], start);
        assert_eq!(change["scheduledEndDateTime"], end, "the end is not moved into the start's zone");
        // Only the start edited: it goes in the shown zone, the end stays as it was.
        let change = auto_reply_change(&scheduled("2026-12-21 09:00", "2026-12-28 01:00", "Tokyo Standard Time"), "Away.", &original).unwrap();
        assert_eq!(change["scheduledStartDateTime"], json!({"dateTime":"2026-12-21T09:00:00","timeZone":"Tokyo Standard Time"}));
        assert_eq!(change["scheduledEndDateTime"], end);
        // Only the end edited: it goes in the shown zone.
        let change = auto_reply_change(&scheduled("2026-12-20 08:00", "2026-12-29 10:00", "Tokyo Standard Time"), "Away.", &original).unwrap();
        assert_eq!(change["scheduledStartDateTime"], start);
        assert_eq!(change["scheduledEndDateTime"], json!({"dateTime":"2026-12-29T10:00:00","timeZone":"Tokyo Standard Time"}));
        // A new zone edits both times: both go in it, as written.
        let change = auto_reply_change(&scheduled("2026-12-20 08:00", "2026-12-28 01:00", "UTC"), "Away.", &original).unwrap();
        assert_eq!(change["scheduledStartDateTime"], json!({"dateTime":"2026-12-20T08:00:00","timeZone":"UTC"}));
        assert_eq!(change["scheduledEndDateTime"], json!({"dateTime":"2026-12-28T01:00:00","timeZone":"UTC"}));
        // An edited end before the kept start (compared as instants) is refused.
        assert!(auto_reply_change(&scheduled("2026-12-20 08:00", "2026-12-20 07:59", "Tokyo Standard Time"), "Away.", &original).is_err());
        // Whatever the form makes is a valid PATCH, Microsoft's fractional
        // seconds included, and the times left alone go back as they came.
        let untouched = auto_reply_change(&scheduled("2026-12-20 08:00", "2026-12-28 01:00", "Tokyo Standard Time"), "Back soon.", &original).unwrap();
        let body = crate::autoreply::to_graph(&untouched).expect("a schedule as Microsoft returned it can be saved");
        assert_eq!(body["automaticRepliesSetting"]["scheduledStartDateTime"], start);
        assert_eq!(body["automaticRepliesSetting"]["scheduledEndDateTime"], end);
        assert_eq!(body["automaticRepliesSetting"]["internalReplyMessage"], "<html><body>Back soon.</body></html>");
        let edited = auto_reply_change(&scheduled("2026-12-21 09:00", "2026-12-28 01:00", "Tokyo Standard Time"), "Away.", &original).unwrap();
        let body = crate::autoreply::to_graph(&edited).unwrap();
        assert_eq!(body["automaticRepliesSetting"]["scheduledStartDateTime"]["dateTime"], "2026-12-21T09:00:00");
        assert_eq!(body["automaticRepliesSetting"]["scheduledEndDateTime"], end);
    }

    #[test]
    fn a_time_in_a_zone_bareed_cannot_convert_keeps_its_zone() {
        // The start is in Tokyo; the end in a zone Bareed doesn't know, so
        // the form can't show it in Tokyo time: it shows as written, with
        // its own zone beside it.
        let start = json!({"dateTime":"2026-12-20T08:00:00.0000000","timeZone":"Tokyo Standard Time"});
        let end = json!({"dateTime":"2026-12-27T17:00:00.0000000","timeZone":"tzone://Microsoft/Custom"});
        let shown_end = crate::autoreply::shown_in(&end, "Tokyo Standard Time");
        assert_eq!(shown_end, "2026-12-27 17:00 (tzone://Microsoft/Custom)");
        let original = json!({"internal":"Away.","external":"Away.","start":start,"end":end,
            "shownStart":"2026-12-20 08:00","shownEnd":shown_end,"shownZone":"Tokyo Standard Time"});
        let scheduled = |s: &str, e: &str, zone: &str| form("On during a time range", s, e, zone, "No", "");
        // Left alone: back exactly as it was.
        let change = auto_reply_change(&scheduled("2026-12-20 08:00", &shown_end, "Tokyo Standard Time"), "Away.", &original).unwrap();
        assert_eq!(change["scheduledEndDateTime"], end);
        // Edited: the new time, still in its own zone, not in Tokyo's.
        let change = auto_reply_change(&scheduled("2026-12-20 08:00", "2026-12-29 10:00 (tzone://Microsoft/Custom)", "Tokyo Standard Time"), "Away.", &original).unwrap();
        assert_eq!(change["scheduledEndDateTime"], json!({"dateTime":"2026-12-29T10:00:00","timeZone":"tzone://Microsoft/Custom"}));
        assert_eq!(change["scheduledStartDateTime"], start);
        // A new form zone moves the start, but the end keeps the zone it names.
        let change = auto_reply_change(&scheduled("2026-12-20 08:00", &shown_end, "UTC"), "Away.", &original).unwrap();
        assert_eq!(change["scheduledStartDateTime"], json!({"dateTime":"2026-12-20T08:00:00","timeZone":"UTC"}));
        assert_eq!(change["scheduledEndDateTime"], json!({"dateTime":"2026-12-27T17:00:00","timeZone":"tzone://Microsoft/Custom"}));
        assert!(crate::autoreply::to_graph(&change).is_ok());
        // Only removing the zone from beside the time puts it in the form's zone.
        let change = auto_reply_change(&scheduled("2026-12-20 08:00", "2026-12-29 10:00", "Tokyo Standard Time"), "Away.", &original).unwrap();
        assert_eq!(change["scheduledEndDateTime"], json!({"dateTime":"2026-12-29T10:00:00","timeZone":"Tokyo Standard Time"}));
    }

    #[test]
    fn a_late_automatic_replies_answer_never_replaces_a_newer_one() {
        let mut shown = std::collections::HashMap::new();
        let answer = |version: u64, stale: bool| json!({"autoReplies":{"status":"disabled"},"version":version,"stale":stale});
        assert!(newest_auto_replies(&mut shown, "a", &answer(0, false)), "a first read");
        // The user's save (version 2) arrives first, then a read that started
        // before it: the read was overtaken, so it is dropped.
        assert!(newest_auto_replies(&mut shown, "a", &answer(2, false)));
        assert!(!newest_auto_replies(&mut shown, "a", &answer(2, true)), "a stale read");
        assert!(!newest_auto_replies(&mut shown, "a", &answer(1, false)), "an older version");
        assert_eq!(shown["a"], 2);
        assert!(newest_auto_replies(&mut shown, "a", &answer(2, false)), "a later read at the same version");
        assert!(newest_auto_replies(&mut shown, "b", &answer(0, false)), "accounts are separate");
    }

    #[test]
    fn block_sender_is_hidden_in_starred_and_proton_label_views() {
        let folders = vec![
            ("INBOX".into(), "INBOX".into(), "inbox".into(), false),
            ("Labels/Work".into(), "Labels/Work".into(), "label".into(), false),
            ("5".into(), "All Mail".into(), "all".into(), false),
            ("10".into(), "Starred".into(), "starred".into(), false),
            ("Junk".into(), "Junk".into(), "junk".into(), false),
        ];
        assert!(is_virtual_folder("@star", &folders));
        assert!(is_virtual_folder("Labels/Work", &folders));
        assert!(is_virtual_folder("5", &folders));
        assert!(is_virtual_folder("10", &folders));
        assert!(!is_virtual_folder("INBOX", &folders));
        assert!(!is_virtual_folder("Junk", &folders));
        for virtual_folder in [false, true] {
            let mut items = vec![];
            sender_actions(&mut items, virtual_folder);
            assert_eq!(items.contains(&"Block sender"), !virtual_folder);
            assert!(items.contains(&"Never block sender"));
            assert!(items.contains(&"Junk email options…"));
        }
    }

    #[test]
    fn stale_junk_senders_worker_reply_does_not_overwrite_newer_version() {
        let mut shown = std::collections::HashMap::new();
        assert!(newest_junk_senders(&mut shown, "a", &json!({"version":2})));
        assert!(!newest_junk_senders(&mut shown, "a", &json!({"version":1})), "out-of-order reply dropped");
        assert!(newest_junk_senders(&mut shown, "a", &json!({"version":2})));
        assert!(newest_junk_senders(&mut shown, "a", &json!({"version":3})));
        assert!(newest_junk_senders(&mut shown, "b", &json!({"version":1})));
    }

    #[test]
    fn set_accounts_preserves_newer_junk_version() {
        let make = |blocked: &[&str], v: u64| Account {
            id: "a".into(),
            email: "a@x.test".into(),
            provider: "imap".into(),
            junk: crate::junk::Senders {
                blocked: blocked.iter().map(|s| (*s).to_owned()).collect(),
                safe: vec![],
            },
            junk_version: v,
            ..Default::default()
        };
        let existing = vec![make(&["new@x.test"], 3)];
        let mut versions = std::collections::HashMap::from([("a".to_owned(), 3u64)]);
        // Stale snapshot (version 1) must not roll back version 3.
        let mut stale = vec![make(&["old@x.test"], 1)];
        preserve_newer_junk(&mut stale, &existing, &mut versions);
        assert_eq!(stale[0].junk.blocked, ["new@x.test"]);
        assert_eq!(stale[0].junk_version, 3);
        assert_eq!(versions["a"], 3);
        // Fresh snapshot (version 4) is accepted and advances versions.
        let mut fresh = vec![make(&["newest@x.test"], 4)];
        preserve_newer_junk(&mut fresh, &existing, &mut versions);
        assert_eq!(fresh[0].junk.blocked, ["newest@x.test"]);
        assert_eq!(fresh[0].junk_version, 4);
        assert_eq!(versions["a"], 4);
    }

    #[test]
    fn junk_form_action_clones_on_save_and_avoids_previous_double_decrement() {
        let blocked: Vec<String> = (0..250).map(|i| format!("b{i}@spam.test")).collect();
        let edit = crate::junk::PagedSenders::new(&crate::junk::Senders { blocked, safe: vec![] }, 7);
        // Save applies to a clone without mutating `edit`: retrying Save after a
        // busy/failed attempt must never wipe page 1.
        let first = match apply_junk_form_action(&edit, "Save", "", "").unwrap() {
            JunkFormOutcome::Save(s, v) => (s, v),
            other => panic!("expected Save, got {other:?}"),
        };
        let retry = match apply_junk_form_action(&edit, "Save", "", "").unwrap() {
            JunkFormOutcome::Save(s, v) => (s, v),
            other => panic!("expected Save, got {other:?}"),
        };
        assert_eq!(first, retry);
        assert_eq!(first.0.blocked.len(), 150);
        assert_eq!(first.0.blocked[0], "b100@spam.test");
        assert_eq!(first.1, 7);

        // On page 2 (entries 200..250), emptying page 2 shrinks page_count from 3
        // to 2. Clicking Previous must land on page 1, NOT page 0.
        let mut on_last = edit.clone();
        on_last.page = 2;
        let prev = match apply_junk_form_action(&on_last, "Previous", "", "").unwrap() {
            JunkFormOutcome::Page(p) => p,
            other => panic!("expected Page, got {other:?}"),
        };
        assert_eq!(prev.page, 1, "Previous after shrinking last page must land on page 1, not 0");
        assert_eq!(prev.blocked.len(), 200);
    }

    #[test]
    fn add_account_plan_uses_normalized_address() {
        let (addr, kind) = add_account_plan("  <Alice@Outlook.COM> ").unwrap();
        assert_eq!(addr, "alice@outlook.com");
        assert!(matches!(kind, Preset::Microsoft));
        let (addr, kind) = add_account_plan("mailto:<Bob@Custom.Test>").unwrap();
        assert_eq!(addr, "bob@custom.test");
        assert!(matches!(kind, Preset::Unknown));
        let (addr, kind) = add_account_plan("  \"Carol@Proton.ME\" ").unwrap();
        assert_eq!(addr, "carol@proton.me");
        assert!(matches!(kind, Preset::Proton));
    }

    #[test]
    fn category_chips_and_options_resolve_colours_and_overflow() {
        use slint::Model;
        let master = vec![
            Category { id: "1".into(), name: "Bills".into(), color: "preset0".into() },
            Category { id: "2".into(), name: "Work".into(), color: "preset7".into() },
            Category { id: "3".into(), name: "Home".into(), color: "preset4".into() },
            Category { id: "4".into(), name: "Travel".into(), color: "preset3".into() },
        ];
        let assigned = vec!["bills".into(), "Work".into(), "Home".into(), "Travel".into(), "Legacy".into()];
        let chips = row_chips(&assigned, &master);
        assert_eq!(chips.row_count(), 4);
        assert!(chips.row_data(0).unwrap().has_color);
        assert_eq!(chips.row_data(3).unwrap().name.as_str(), "+2");

        let opts = category_options(&["bills".into(), "Legacy".into()], &master);
        assert_eq!(opts.len(), 5);
        assert!(opts[0].checked && opts[0].has_color, "case-insensitive check for Bills");
        assert!(!opts[1].checked, "Work unchecked");
        assert!(opts[4].checked && !opts[4].has_color && opts[4].name == "Legacy", "non-master assigned category still uncheckable");
    }

    #[test]
    fn failed_double_toggle_returns_to_confirmed_baseline_for_each_kind() {
        let mut pending = PendingCategories::default();
        let add = CategoryToggle { item_id: "1".into(), previous: vec![], name: "B".into(), added: true };
        let remove = CategoryToggle { previous: vec!["B".into()], added: false, ..add.clone() };
        pending.track("a".into(), false, add.clone());
        pending.track("a".into(), true, add.clone());
        pending.track("a".into(), true, remove.clone());
        assert_eq!(pending.finish("a", true, &add, None), Some(vec![]));
        assert_eq!(pending.finish("a", true, &remove, None), Some(vec![]));
        assert_eq!(pending.finish("a", false, &add, Some(&json!({}))), Some(vec!["B".into()]));
        assert!(pending.confirmed.is_empty());
    }

    #[test]
    fn pending_toggles_overlay_only_the_same_account_item_and_kind() {
        let toggle = CategoryToggle { item_id:"e".into(), previous:vec![], name:"Work".into(), added:true };
        let pending = vec![("a".into(), true, toggle)];
        let overlay = |a, cal, id| overlay_toggles(vec!["VIP".into()], &pending, a, cal, id);
        assert_eq!(overlay("a", true, "e"), ["VIP", "Work"]);
        assert_eq!(overlay("b", true, "e"), ["VIP"]);
        assert_eq!(overlay("a", false, "e"), ["VIP"]);
        assert_eq!(overlay("a", true, "x"), ["VIP"]);
    }

    #[test]
    fn optimistic_category_toggle_reverts_on_queue_rejection_and_provider_failure() {
        let initial = vec!["Bills".to_owned()];
        let after_add = apply_category_toggle(&initial, "VIP", true);
        assert_eq!(after_add, vec!["Bills", "VIP"]);
        let toggle_add = CategoryToggle {
            item_id: "ev1".into(),
            previous: initial.clone(),
            name: "VIP".into(),
            added: true,
        };
        // Queue rejection restores the exact pre-toggle snapshot.
        assert_eq!(revert_category_toggle_list(&after_add, &toggle_add, true), initial);

        // Async provider failure on a second toggle ("Travel") removes only "Travel"
        // and preserves the earlier succeeded toggle ("VIP").
        let after_second = apply_category_toggle(&after_add, "Travel", true);
        let toggle_second = CategoryToggle {
            item_id: "ev1".into(),
            previous: after_add.clone(),
            name: "Travel".into(),
            added: true,
        };
        assert_eq!(revert_category_toggle_list(&after_second, &toggle_second, false), after_add);

        // Async failure when uncategorizing restores the removed category with its prior spelling.
        let after_remove = apply_category_toggle(&after_add, "bills", false);
        assert_eq!(after_remove, vec!["VIP"]);
        let toggle_remove = CategoryToggle {
            item_id: "ev1".into(),
            previous: after_add.clone(),
            name: "bills".into(),
            added: false,
        };
        assert_eq!(revert_category_toggle_list(&after_remove, &toggle_remove, false), vec!["VIP", "Bills"]);

        // Delete dialog explanation clarifies that existing assignments remain (as in Outlook).
        assert!(categories::DELETE_NOTE.to_lowercase().contains("existing"));
        assert!(categories::DELETE_NOTE.to_lowercase().contains("remain"));
    }
}

#[test]
fn typing_custom_time_selects_custom_in_snooze_and_compose() {
    use slint::Model;
    for offset in [0, 4] {
        let mut fields = vec![Field::default(); offset];
        fields.extend(time_fields(&Value::Null));
        let shown = model(fields.clone());
        change_field(&mut fields, offset + 1, "2027-05-01 11:15".into(), shown.clone());
        assert_eq!(fields[offset].value, "Custom");
        assert_eq!(shown.row_data(offset).unwrap().value, "Custom");
        assert_eq!(fields[offset + 1].value, "2027-05-01 11:15");
        change_field(&mut fields, offset, "Monday 08:00".into(), shown.clone());
        assert_eq!(shown.row_data(offset).unwrap().value, "Monday 08:00");
        change_field(&mut fields, offset + 1, "2027-05-01 11:16".into(), shown.clone());
        assert_eq!(shown.row_data(offset).unwrap().value, "Custom");
    }
}

#[test]
fn compose_height_accounts_for_schedule_fields_and_files() {
    assert!(compose_height(4, 1) > compose_height(4, 0));
    assert!(compose_height(6, 1) > compose_height(4, 1));
    assert_eq!(compose_height(6, 100), 760.0);
}
/// The workspace driven as the app drives it, through a real window
/// (headless) and a real store: reads are taken from the reader and
/// answered as its threads answer them, in the order a test picks.
#[cfg(test)]
mod view_tests {
    use super::*;
    use slint::ComponentHandle;
    use crate::reader::{Lane, Reader};
    use crate::store::Store;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::Model;

    thread_local! {
        /// What was last copied, by the reader or from a ribbon menu.
        static TEST_CLIPBOARD: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
    }

    struct Headless;
    impl slint::platform::Platform for Headless {
        fn set_clipboard_text(&self, text: &str, _: slint::platform::Clipboard) {
            TEST_CLIPBOARD.with(|s| *s.borrow_mut() = text.to_owned());
        }
        fn create_window_adapter(&self) -> std::result::Result<std::rc::Rc<dyn slint::platform::WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::ReusedBuffer))
        }
    }

    struct View {
        _tmp: tempfile::TempDir,
        picture_job: Option<crate::pictures::Request>,
        store: Store,
        ui: Desktop,
        w: Workspace,
    }
    impl View {
        fn new(conversations: bool, mail: &[(&str, Value)]) -> Self {
            // Each test thread has its own platform.
            let _ = slint::platform::set_platform(Box::new(Headless));
            let tmp = tempfile::tempdir().unwrap();
            let store = Store::open(tmp.path()).unwrap();
            for (id, m) in mail {
                store.ingest("a", id, m.clone(), &[]).unwrap();
            }
            let folders: Vec<Value> =
                ["inbox", "trash", "archive"].iter().map(|r| json!({"id":title(r),"name":title(r),"role":r})).collect();
            store.save_config("a", &json!({"id":"a","email":"me@x.test","provider":"imap","folders":folders})).unwrap();
            let account = store.accounts().unwrap().remove(0);
            let ui = Desktop::new().unwrap();
            crate::pictures::mail::wire(&ui);
            install_ribbon_menus(&ui);
            ui.on_write_clipboard(|text| TEST_CLIPBOARD.with(|s| *s.borrow_mut() = text.to_string()));
            let mut w = Workspace::new(Reader::manual(), vec![account]).unwrap();
            w.conversations = conversations;
            w.refresh(&ui).unwrap();
            let mut v = Self { _tmp: tmp, picture_job: None, store, ui, w };
            v.run(Lane::List);
            v.run(Lane::Detail);
            v
        }
        /// Answers the newest read of `lane`; false when none waits.
        fn run(&mut self, lane: Lane) -> bool {
            let Some((generation, q)) = self.w.reader.take(lane) else { return false };
            let mut pictures = None;
            let result = crate::reader::read(&self.store, q, generation, &mut pictures, || false).map_err(|e| e.to_string());
            self.picture_job = pictures;
            crate::reader::answer(&mut self.w, &self.ui, lane, generation, result);
            true
        }
        fn command(&mut self, action: &str) -> std::result::Result<Option<Value>, String> {
            self.w.command(action, &self.ui).map_err(|e| e.to_string())
        }
        fn rows(&self) -> Vec<String> {
            self.w.entries.iter().map(|e| e.id.clone()).collect()
        }
        fn tools(&self) -> Vec<String> {
            self.ui.get_tools().iter().map(|t| t.to_string()).collect()
        }
    }
    fn title(role: &str) -> String {
        let mut c = role.chars();
        c.next().map(|f| f.to_uppercase().chain(c).collect()).unwrap_or_default()
    }
    fn message(subject: &str, from: &str, at: &str, own: &str, in_reply_to: &str) -> Value {
        json!({"folder":"Inbox","subject":subject,"isRead":false,"categories":[],
            "from":{"emailAddress":{"name":from,"address":format!("{}@x.test", from.to_lowercase())}},
            "body":{"content":format!("{subject} from {from}")},"receivedDateTime":at,
            "internetMessageId":own,"inReplyTo":in_reply_to,"references":in_reply_to})
    }
    #[test]
    fn sync_ticks_preserve_reader_and_list_models_until_content_changes() {
        let mut mail = message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", "");
        let html = "<table><tr><td>Original</td></tr></table>";
        mail["pictureHtml"] = json!(html);
        mail["html"] = json!(html);
        let mut v = View::new(false, &[("a", mail)]);
        crate::pictures::render_local(&mut v.w, &v.ui, &v.picture_job.take().unwrap().html);
        let rows = v.ui.get_rows();
        let folders = v.ui.get_folders();
        let accounts = v.ui.get_account_names();
        let blocks = v.ui.get_body_blocks();
        let tools = v.ui.get_tools();
        let chips = v.ui.get_reading_chips();
        let files = v.ui.get_attachments();
        assert_eq!(blocks.row_count(), 1);
        for _ in 0..4 {
            v.w.refresh(&v.ui).unwrap();
            assert!(v.run(Lane::List));
            assert_eq!(v.ui.get_picked(), 0);
            assert!(v.ui.get_rows() == rows && v.ui.get_tools() == tools);
            assert!(v.ui.get_folders() == folders && v.ui.get_account_names() == accounts);
            assert!(v.run(Lane::Detail));
            assert!(v.ui.get_body_blocks() == blocks);
            crate::pictures::render_local(&mut v.w, &v.ui, &v.picture_job.take().unwrap().html);
            assert!(v.ui.get_body_blocks() == blocks && v.ui.get_attachments() == files);
            assert!(v.ui.get_reading_chips() == chips && v.ui.get_tools() == tools);
        }
        let mut changed = v.w.selected.clone();
        changed["body"]["content"] = json!("Corrected");
        changed["richBody"] = Value::Null;
        changed["pictureKey"] = Value::Null;
        v.w.show_detail(0, changed, &v.ui).unwrap();
        assert_eq!(v.ui.get_body(), "Corrected");
        assert_eq!(v.ui.get_body_blocks().row_count(), 0);
    }

    #[test]
    fn picture_warning_does_not_linger_on_the_next_message() {
        use crate::pictures::{BlockReason, Decision};
        let mut mail = message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", "");
        let html = r#"<a href="https://login.evil-example.test/x">bank-example.test</a><img src="https://cdn.x.test/hero.png">"#;
        mail["pictureHtml"] = json!(html);
        mail["html"] = json!(html);
        let mut v = View::new(false, &[("a", mail)]);
        let job = v.picture_job.take().unwrap();
        let (decision, link) = crate::pictures::decide_pictures_with_link(&job.policy, |_, _| false);
        assert_eq!(decision, Decision::Block(BlockReason::LinkDomainMismatch));
        crate::pictures::set_picture_reason(&v.ui, Some(BlockReason::LinkDomainMismatch), link);
        assert_eq!(v.ui.get_picture_warning().kind, "link");
        let mut changed = v.w.selected.clone();
        changed["body"]["content"] = json!("Corrected");
        changed["richBody"] = Value::Null;
        changed["pictureKey"] = Value::Null;
        v.w.show_detail(0, changed, &v.ui).unwrap();
        let warning = v.ui.get_picture_warning();
        assert_eq!(
            (warning.kind.as_str(), warning.shown.as_str(), warning.target.as_str()),
            ("", "", ""),
            "the previous message's warning is still set"
        );
    }

    #[test]
    fn unrelated_tenant_warning_reaches_the_reading_pane_in_both_languages() {
        use crate::pictures::{Authorship, BannerState, BlockReason, Decision};
        for (lang, text) in [
            (crate::i18n::Lang::En, "relayed this message as if it came from"),
            (crate::i18n::Lang::Ar, "مرّرت مؤسسة Microsoft 365"),
        ] {
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let mut mail = message("Your account", "Harbor", "2026-12-09T09:00:00Z", "<a@x>", "");
            mail["from"]["emailAddress"]["address"] = json!("noreply@harbor-example.test");
            let html = r#"<p>Hi</p><img src="https://cdn.harbor-example.test/hero.png">"#;
            mail["pictureHtml"] = json!(html);
            mail["html"] = json!(html);
            // The evidence as the header scan stores it on the record.
            mail["authHeaders"] = json!([{"kind": "auth", "aboveBoundary": true,
                "value": "mx.test; spf=pass smtp.mailfrom=harbor-example.test; dmarc=pass header.from=harbor-example.test"}]);
            mail["pathHints"] = json!({"orgs": ["relay-example.onmicrosoft.com"],
                "entities": ["HybridOnPrem"], "sfp1501": true});
            mail["policyEvidenceVersion"] = json!(crate::pictures::POLICY_EVIDENCE_VERSION);
            let mut v = View::new(false, &[("a", mail)]);
            crate::i18n::apply_ui_lang(&v.ui);
            let mut job = v.picture_job.take().unwrap();
            assert_eq!(job.policy.own_domain, "x.test");
            assert_eq!(job.policy.path_hints.orgs, ["relay-example.onmicrosoft.com"]);
            // The fixture account names no server, so name the one that wrote the results.
            job.policy.trusted_auth_host = "mx.test".into();
            let verdict = crate::pictures::judge_pictures(&job.policy, |_, _| false);
            assert_eq!(verdict.decision, Decision::Block(BlockReason::ForeignTenant));
            crate::pictures::render_local_with_banner(
                &mut v.w,
                &v.ui,
                &job.html,
                BannerState {
                    blocked: true,
                    trusted: false,
                    known_sender: true,
                    sender: "noreply@harbor-example.test".into(),
                    block_reason: Some(BlockReason::ForeignTenant),
                    detail: verdict.detail,
                    authorship: verdict.authorship,
                    is_junk: false,
                    failed_pictures: false,
                    enriched_policy: None,
                    enrichment_pending: false,
                },
            );
            assert!(v.ui.get_blocked_pictures());
            assert_eq!(v.ui.get_picture_block_reason(), "suspicious");
            let shown = v.ui.get_suspicious_picture_message();
            assert!(shown.contains(text), "{lang:?}: {shown}");
            for host in ["relay-example.onmicrosoft.com", "harbor-example.test"] {
                assert!(shown.contains(&crate::bidi::safe_address(host)), "{lang:?}: {shown}");
            }
            // A warning replaces the neutral note; it is never shown as verified.
            assert_eq!(v.ui.get_authorship_message(), "");

            // A path-only message that is not suspicious shows the neutral note.
            crate::pictures::render_local_with_banner(
                &mut v.w,
                &v.ui,
                &job.html,
                BannerState {
                    blocked: false,
                    trusted: false,
                    known_sender: true,
                    sender: "noreply@harbor-example.test".into(),
                    block_reason: None,
                    detail: None,
                    authorship: Authorship::PathOnly { relay: "outlook.com".into() },
                    is_junk: false,
                    failed_pictures: false,
                    enriched_policy: None,
                    enrichment_pending: false,
                },
            );
            assert_eq!(v.ui.get_picture_warning().kind, "");
            let note = v.ui.get_authorship_message();
            let expected = if lang == crate::i18n::Lang::Ar { "وصلت هذه الرسالة عبر خوادم بريد" } else { "This message came through" };
            assert!(note.contains(expected), "{lang:?}: {note}");
            assert!(note.contains(&crate::bidi::safe_address("outlook.com")), "{lang:?}: {note}");

            // The path-only note and the sending-organization note.
            for (authorship, en, ar) in [
                (
                    Authorship::PathOnly { relay: String::new() },
                    "We checked how this message arrived, but couldn't confirm it came from",
                    "تحققنا من طريقة وصول هذه الرسالة، لكن تعذّر تأكيد أنها من",
                ),
                (
                    Authorship::ForeignTenant { org: "parent-example.test".into(), relayed: false },
                    "It arrived through the Microsoft 365 organization",
                    "وصلت عبر مؤسسة",
                ),
            ] {
                crate::pictures::set_authorship_note(&v.ui, &authorship, "noreply@harbor-example.test");
                let note = v.ui.get_authorship_message();
                let expected = if lang == crate::i18n::Lang::Ar { ar } else { en };
                assert!(note.contains(expected), "{lang:?}: {note}");
                assert!(note.contains(&crate::bidi::safe_address("harbor-example.test")), "{lang:?}: {note}");
                if let Authorship::ForeignTenant { org, .. } = &authorship {
                    assert!(note.contains(&crate::bidi::safe_address(org)), "{lang:?}: {note}");
                }
            }

            // Opening other content clears both.
            let mut changed = v.w.selected.clone();
            changed["body"]["content"] = json!("Corrected");
            changed["richBody"] = Value::Null;
            changed["pictureKey"] = Value::Null;
            v.w.show_detail(0, changed, &v.ui).unwrap();
            assert_eq!(v.ui.get_authorship_message(), "");
            assert_eq!(v.ui.get_picture_warning().kind, "");
        }
    }

    #[test]
    fn picture_banner_sender_is_bidi_isolated_for_display() {
        let mut mail = message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", "");
        let html = r#"<p>Hi</p><img src="https://cdn.x.test/hero.png">"#;
        mail["pictureHtml"] = json!(html);
        mail["html"] = json!(html);
        let mut v = View::new(false, &[("a", mail)]);
        let job_html = v.picture_job.take().unwrap().html;
        crate::pictures::render_local_with_banner(
            &mut v.w,
            &v.ui,
            &job_html,
            crate::pictures::BannerState {
                blocked: true,
                trusted: false,
                known_sender: true,
                sender: "\u{202E}عمر@example.test".into(),
                block_reason: Some(crate::pictures::BlockReason::BlockedSender),
                detail: None,
                authorship: crate::pictures::Authorship::Unknown,
                is_junk: false,
                failed_pictures: false,
                enriched_policy: None,
                enrichment_pending: false,
            },
        );
        assert_eq!(
            v.ui.get_picture_sender().as_str(),
            crate::bidi::safe_address("عمر@example.test")
        );
    }

    #[test]
    fn policy_only_change_updates_banner_without_reinstalling_body_and_policy_fields_break_same_body() {
        let mut mail = message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", "");
        let html = r#"<table><tr><td>Original</td><td><img src="https://cdn.x.test/hero.png"></td></tr></table>"#;
        mail["pictureHtml"] = json!(html);
        mail["html"] = json!(html);
        let mut v = View::new(false, &[("a", mail)]);
        let job_html = v.picture_job.take().unwrap().html;
        crate::pictures::render_local_with_banner(
            &mut v.w,
            &v.ui,
            &job_html,
            crate::pictures::BannerState {
                blocked: true,
                trusted: false,
                known_sender: true,
                sender: "studio@x.test".into(),
                block_reason: Some(crate::pictures::BlockReason::AskBeforeDownloading),
                detail: None,
                authorship: crate::pictures::Authorship::Unknown,
                is_junk: false,
                failed_pictures: false,
                enriched_policy: None,
                enrichment_pending: false,
            },
        );
        let blocks = v.ui.get_body_blocks();
        let ver = v.w.picture_version;
        assert!(ver.is_some());
        assert_eq!(blocks.row_count(), 1);
        assert!(v.ui.get_blocked_pictures());
        assert_eq!(v.ui.get_picture_block_reason(), "privacy");

        // 1. Policy-only change (e.g. reason changes to suspicious, or sender becomes trusted,
        // or failed_pictures flag changes) updates the InfoBar banner state BEFORE install()'s
        // picture_version early return, without reinstalling body_blocks.
        crate::pictures::render_local_with_banner(
            &mut v.w,
            &v.ui,
            &job_html,
            crate::pictures::BannerState {
                blocked: true,
                trusted: false,
                known_sender: true,
                sender: "studio@x.test".into(),
                block_reason: Some(crate::pictures::BlockReason::AuthFailure),
                detail: None,
                authorship: crate::pictures::Authorship::Unknown,
                is_junk: false,
                failed_pictures: false,
                enriched_policy: Some(json!({
                    "authHeaders": [{"kind": "auth", "value": "spf=pass; dmarc=pass; compauth=pass"}],
                    "policyEvidenceVersion": crate::pictures::POLICY_EVIDENCE_VERSION
                })),
                enrichment_pending: false,
            },
        );
        assert!(v.ui.get_body_blocks() == blocks, "policy-only change must not reinstall body_blocks");
        assert_eq!(v.w.picture_version, ver);
        assert!(v.ui.get_blocked_pictures());
        assert_eq!(v.ui.get_picture_block_reason(), "suspicious");
        // Enriched Graph evidence is reconciled onto w.selected so the next sync tick sees an identical record.
        assert_eq!(
            v.w.selected["policyEvidenceVersion"],
            crate::pictures::POLICY_EVIDENCE_VERSION
        );

        crate::pictures::render_local_with_banner(
            &mut v.w,
            &v.ui,
            &job_html,
            crate::pictures::BannerState {
                blocked: false,
                trusted: true,
                known_sender: true,
                sender: "studio@x.test".into(),
                block_reason: None,
                detail: None,
                authorship: crate::pictures::Authorship::Unknown,
                is_junk: false,
                failed_pictures: true,
                enriched_policy: None,
                enrichment_pending: false,
            },
        );
        assert!(v.ui.get_body_blocks() == blocks, "trust/failed update must not reinstall body_blocks");
        assert!(!v.ui.get_blocked_pictures());
        assert!(v.ui.get_trusted_pictures());
        assert!(v.ui.get_failed_pictures(), "single message-level failed_pictures banner flag updates");
        assert_eq!(v.ui.get_picture_block_reason(), "");

        // 2. Policy-only record updates (Graph evidence enrichment, folder/isJunk/spam/label
        // changes) do NOT clear rendered body_blocks to plain text (no flicker); instead
        // show_detail keeps body_blocks steady while updating junk banner state and letting
        // the fresh picture job atomically replace blocks if the decision tightened.
        for (label, mutate) in [
            ("Graph enrichment", Box::new(|m: &mut Value| {
                m["policyEvidenceVersion"] = json!(crate::pictures::POLICY_EVIDENCE_VERSION);
                m["authHeaders"] = json!([{"kind": "auth", "value": "spf=pass; dmarc=pass; compauth=pass"}]);
            }) as Box<dyn Fn(&mut Value)>),
            ("moved to Junk", Box::new(|m: &mut Value| { m["folder"] = json!("Junk"); })),
            ("isJunk set", Box::new(|m: &mut Value| { m["isJunk"] = json!(true); })),
            ("gmailLabels changed", Box::new(|m: &mut Value| { m["gmailLabels"] = json!(["\\Junk"]); })),
        ] {
            let mut mutated = v.w.selected.clone();
            mutate(&mut mutated);
            v.w.show_detail(0, mutated, &v.ui).unwrap();
            assert!(
                v.ui.get_body_blocks() == blocks,
                "{label} must NOT clear body_blocks to plain text (prevents flicker)"
            );
            assert_eq!(v.w.picture_version, ver, "{label} keeps steady picture_version until worker replaces it");
            if matches!(label, "moved to Junk" | "isJunk set" | "gmailLabels changed") {
                assert!(v.ui.get_junk_message(), "{label} must mark junk_message");
                assert_eq!(v.ui.get_picture_block_reason(), "junk", "{label} must show junk reason");
            }
        }
    }

    #[test]
    fn one_time_consent_selection_advances_across_plain_text_intermediate_navigation() {
        let mut msg_a = message("Has Image", "Alice", "2026-12-10T10:00:00Z", "<a@x>", "");
        let html = r#"<img src="https://cdn.x.test/pic.png">"#;
        msg_a["pictureHtml"] = json!(html);
        msg_a["html"] = json!(html);
        let msg_b = message("Plain Only", "Bob", "2026-12-10T09:00:00Z", "<b@x>", "");
        let mut v = View::new(false, &[("a", msg_a), ("b", msg_b)]);
        let job_a1 = v.picture_job.take().expect("message A emits a picture job");
        let sel_a1 = job_a1.selection;

        // Same-selection refresh on A keeps the same selection lifetime.
        v.w.open_row(0, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        let job_a_refresh = v.picture_job.take().unwrap();
        assert_eq!(job_a_refresh.selection, sel_a1, "same-selection refresh keeps selection id");

        // Navigate to plain-text B (emits NO picture job!), then back to A.
        v.w.pick(1, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        assert!(v.picture_job.take().is_none(), "plain-text B produces no picture job");
        v.w.pick(0, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        let job_a2 = v.picture_job.take().unwrap();
        assert!(
            job_a2.selection > sel_a1,
            "returning to A after plain-text B must advance selection lifetime ({} > {})",
            job_a2.selection,
            sel_a1
        );
    }

    #[test]
    fn review_rtl_and_background_notice_pixels() {
        use slint::ComponentHandle;
        let mut v = View::new(
            false,
            &[("a", message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", ""))],
        );
        let ui = &v.ui;
        ui.window().set_size(slint::PhysicalSize::new(1500, 800));
        ui.show().unwrap();
        let html = crate::provider::mime::picture_html(
            r##"<table dir="rtl" width="400" background="https://example.test/bg"><tr><td bgcolor="#154075">A</td><td bgcolor="#ca4b68">B</td></tr></table>"##,
        );
        let mut first_y = 0;
        for failed in [false, true] {
            crate::pictures::render_local_with_banner(
                &mut v.w,
                ui,
                &html,
                crate::pictures::BannerState {
                    blocked: false,
                    trusted: true,
                    known_sender: true,
                    sender: "studio@x.test".into(),
                    block_reason: None,
            detail: None,
            authorship: crate::pictures::Authorship::Unknown,
                    is_junk: false,
                    failed_pictures: failed,
                    enriched_policy: None,
                    enrichment_pending: false,
                },
            );
            let buf = ui.window().take_snapshot().unwrap();
            let first = |color: [u8; 3]| {
                let i = buf.as_bytes().chunks_exact(4).position(|px| px[..3] == color).unwrap();
                (i % 1500, i / 1500)
            };
            let (x, y) = first([0x15, 0x40, 0x75]);
            let (other, _) = first([0xca, 0x4b, 0x68]);
            // The cells run right to left. The table itself stays at the
            // left of a left-to-right message, as it does in a browser.
            assert!(x > other && other < 700, "RTL positions {x} {other}");
            if failed {
                assert!((28..=52).contains(&(y - first_y)), "expected one compact retry notice");
            } else {
                first_y = y;
            }
        }
        ui.hide().unwrap();
    }

    #[test]
    fn neon_junk_and_backdrop_pixels() {
        use slint::ComponentHandle;
        let mut v = View::new(
            false,
            &[("a", message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", ""))],
        );
        let ui = &v.ui;
        ui.window().set_size(slint::PhysicalSize::new(1500, 800));
        ui.show().unwrap();
        let fixture = include_str!("../docs/design/rendering/fixtures/15-nested.html");
        let src = fixture.split("url('").nth(1).unwrap().split('\'').next().unwrap();
        let html = crate::provider::mime::picture_html(&format!(
            r##"<table width="500"><tr><td background="{src}"><div style="background:#eee">Banner</div><p>Body</p></td></tr>
            <tr><td style="line-height:30px;color:#bb1155;background-color:#ddeeff;padding-top:18px;padding-bottom:12px;padding-right:30px">Ordinary text</td></tr></table>"##
        ));
        crate::pictures::render_local(&mut v.w, ui, &html);
        ui.set_junk_message(true);
        let buf = ui.window().take_snapshot().unwrap();
        let count = |rgb: [u8; 3]| buf.as_bytes().chunks_exact(4).filter(|px| px[..3] == rgb).count();
        let art = count([255, 204, 102]);
        let ink = count([187, 17, 85]);
        let paper = count([221, 238, 255]);
        assert!(
            art > 0 && ink > 0 && paper > 25000,
            "backdrop {art}, junk paragraph ink {ink}, padding background {paper}"
        );
        ui.hide().unwrap();
    }

    #[test]
    fn review_picture_menu_click() {
        let v = View::new(
            false,
            &[("a", message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", ""))],
        );
        let ui = &v.ui;
        let last = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
        let cmd = last.clone();
        ui.on_cmd(move |name| *cmd.borrow_mut() = name.to_string());
        ui.set_trusted_pictures(true);
        assert!(ui.get_picture_menu_command().is_empty());
        ui.invoke_open_menu("More".into(), 10.);
        let action = ui.get_picture_menu_command();
        assert_eq!(ui.invoke_caption(action.clone()), "Block pictures from this sender");
        ui.invoke_activate_menu_item(action);
        assert_eq!(*last.borrow(), "Block pictures");
        assert_eq!(ui.get_flyout().row_count(), 0);
        ui.set_trusted_pictures(false);
        ui.invoke_open_menu("More".into(), 10.);
        assert!(ui.get_picture_menu_command().is_empty());
    }

    #[test]
    fn neon3_interim_pixels() {
        use slint::ComponentHandle;
        let mut mail = message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", "");
        let html = r##"<table width="520" align="center"><tr><td style="padding:24px 32px;background:#ddeeff;border-radius:14px">Hello<img src="https://example.test/pixel" width="1" height="1"></td></tr><tr><td>Next line</td></tr></table>"##;
        mail["html"] = json!(crate::provider::mime::safe_html(html));
        mail["pictureHtml"] = json!(crate::provider::mime::picture_html(html));
        let mut v = View::new(false, &[("a", mail)]);
        v.ui.window().set_size(slint::PhysicalSize::new(1500, 800));
        v.ui.show().unwrap();
        let before = v.ui.window().take_snapshot().unwrap();
        assert!(
            before
                .as_bytes()
                .chunks_exact(4)
                .filter(|px| px[..3] == [0xdd, 0xee, 0xff])
                .count()
                > 30000
        );
        // The fixture worker supplies a local PNG for the HTTPS identifier.
        crate::pictures::render_granted_fixture(&mut v.w, &v.ui, v.picture_job.take().unwrap());
        let after = v.ui.window().take_snapshot().unwrap();
        assert!(
            before.as_bytes() == after.as_bytes(),
            "resolving a tracking pixel moved the reading pane"
        );
        v.ui.hide().unwrap();
    }

    /// What Slint paints is where the layout put it. The layout itself is
    /// held to the browser by the gate in `pictures::mail::tests`; this
    /// test holds the painting to the layout. With BAREED_RENDER_DIR set,
    /// the window is saved for every fixture and corpus template.
    #[test]
    fn render_reader_fixtures() {
        use i_slint_backend_testing::ElementHandle;
        use slint::ComponentHandle;
        let out = std::env::var_os("BAREED_RENDER_DIR");
        if let Some(out) = &out {
            std::fs::create_dir_all(out).unwrap();
        }
        let mut pages = vec![];
        for dir in ["docs/design/rendering/fixtures", "docs/design/rendering/corpus"] {
            for entry in std::fs::read_dir(dir).unwrap() {
                let path = entry.unwrap().path();
                if path.extension().is_some_and(|e| e == "html") {
                    pages.push(path);
                }
            }
        }
        pages.sort();
        let (mut failures, mut checked) = (vec![], 0);
        for path in pages {
            let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
            let always = matches!(
                name.as_str(),
                "05-receipt" | "10-columns" | "13-shipping" | "16-frames" | "17-surfaces" | "23-geometry" | "review-09-borders"
            );
            if out.is_none() && !always {
                continue;
            }
            let html = std::fs::read_to_string(&path).unwrap();
            let mut mail = message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", "");
            let safe = crate::provider::mime::safe_html(&html);
            mail["body"]["content"] = json!(crate::rich::plain(&safe));
            mail["html"] = json!(safe);
            mail["pictureHtml"] = json!(crate::provider::mime::picture_html(&html));
            let mut v = View::new(false, &[("a", mail)]);
            let job = v.picture_job.take().expect("fixture must reach the picture worker");
            crate::pictures::render_local(&mut v.w, &v.ui, &job.html);
            v.ui.set_dark(name.contains("dark"));
            // A capture to set beside the browser's asks for the browser's width.
            let width = std::env::var("BAREED_RENDER_WIDTH").ok().and_then(|w| w.parse().ok()).unwrap_or(1500usize);
            let height = 1400usize;
            v.ui.window().set_size(slint::PhysicalSize::new(width as u32, height as u32));
            v.ui.show().unwrap();
            // The pane reports its width, and the message is laid out for it.
            slint::platform::update_timers_and_animations();
            let buf = v.ui.window().take_snapshot().unwrap();
            if let Some(out) = &out {
                image::save_buffer(
                    std::path::Path::new(out).join(format!("{name}.png")),
                    buf.as_bytes(),
                    buf.width(),
                    buf.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
            // The pages a review wrote are kept in the dark theme as well.
            if let Some(out) = out.as_ref().filter(|_| (name.starts_with("seventh-") || name.starts_with("eighth-")) && !name.contains("dark")) {
                v.ui.set_dark(true);
                let dark = v.ui.window().take_snapshot().unwrap();
                image::save_buffer(
                    std::path::Path::new(out).join(format!("{name}-dark.png")),
                    dark.as_bytes(),
                    dark.width(),
                    dark.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
                v.ui.set_dark(false);
            }
            let rows = v.ui.get_body_blocks();
            assert_eq!(rows.row_count(), 1, "{name} is one laid out page");
            let row = rows.row_data(0).unwrap();
            assert!(row.doc > 0, "{name} is laid out");
            let canvas = ElementHandle::find_by_element_type_name(&v.ui, "MailCanvas").next().expect("the page is on screen");
            let (origin, size) = (canvas.absolute_position(), canvas.size());
            let items = crate::pictures::mail::items(&row);
            let reach = items.iter().map(|i| i.x + i.w).fold(0f32, f32::max);
            if reach > size.width + 1. {
                failures.push(format!("{name}: the page reaches {reach} in a pane of {}", size.width));
            }
            let rgb = |c: slint::Color| [c.red(), c.green(), c.blue()];
            let inks: Vec<[u8; 3]> = items.iter().filter(|i| i.kind != 0).flat_map(|i| [rgb(i.light), rgb(i.dark)]).collect();
            for item in items.iter().filter(|i| i.kind == 0 && i.background.alpha() == 255 && i.w >= 6. && i.h >= 6.) {
                let colour = rgb(item.background);
                let unique = items.iter().filter(|i| i.kind == 0 && rgb(i.background) == colour).count() == 1;
                if !unique || inks.contains(&colour) || colour == [255; 3] || colour == [0; 3] {
                    continue;
                }
                // The colour is looked for inside the rectangle and in a band
                // of eight pixels around it. A picture or a letter far away
                // may share it; paint that leaked or moved is next to it.
                let (left, top) = (origin.x + item.x, origin.y + item.y);
                let mut found = (usize::MAX, usize::MAX, 0usize, 0usize);
                for (n, px) in buf.as_bytes().chunks_exact(4).enumerate() {
                    let (x, y) = ((n % width) as f32, (n / width) as f32);
                    if px[..3] == colour
                        && x >= (left - 8.).max(origin.x)
                        && x <= left + item.w + 8.
                        && y >= (top - 8.).max(origin.y)
                        && y <= top + item.h + 8.
                    {
                        found = (found.0.min(n % width), found.1.min(n / width), found.2.max(n % width), found.3.max(n / width));
                    }
                }
                if found.0 == usize::MAX {
                    continue;
                }
                checked += 1;
                let inside = found.0 as f32 >= left - 1.5
                    && found.1 as f32 >= top - 1.5
                    && found.2 as f32 <= left + item.w + 1.5
                    && found.3 as f32 <= top + item.h + 1.5;
                if !inside {
                    failures.push(format!(
                        "{name}: #{:02x}{:02x}{:02x} is painted at {found:?}, the layout put it at {left},{top} {}x{}",
                        colour[0], colour[1], colour[2], item.w, item.h
                    ));
                }
            }
            v.ui.hide().unwrap();
        }
        assert!(failures.is_empty(), "{failures:#?}");
        assert!(checked >= 12, "only {checked} painted boxes were compared with the layout");
    }

    /// A message from a file of the corpus, open in a window.
    fn reading(html: &str, size: (u32, u32)) -> View {
        use slint::ComponentHandle;
        let mut mail = message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", "");
        let safe = crate::provider::mime::safe_html(html);
        mail["body"]["content"] = json!(crate::rich::plain(&safe));
        mail["html"] = json!(safe);
        mail["pictureHtml"] = json!(crate::provider::mime::picture_html(html));
        let mut v = View::new(false, &[("a", mail)]);
        let job = v.picture_job.take().expect("the message reaches the picture worker");
        crate::pictures::render_local(&mut v.w, &v.ui, &job.html);
        v.picture_job = Some(job);
        v.ui.window().set_size(slint::PhysicalSize::new(size.0, size.1));
        v.ui.show().unwrap();
        slint::platform::update_timers_and_animations();
        v.ui.window().take_snapshot().unwrap();
        v
    }

    fn canvas(v: &View) -> (slint::LogicalPosition, Vec<crate::MailItem>) {
        use i_slint_backend_testing::ElementHandle;
        let canvas = ElementHandle::find_by_element_type_name(&v.ui, "MailCanvas").next().expect("the page is on screen");
        let row = v.ui.get_body_blocks().row_data(0).unwrap();
        (canvas.absolute_position(), crate::pictures::mail::items(&row))
    }

    /// Drag across a run of text and copy.
    fn copied(v: &View, origin: slint::LogicalPosition, item: &crate::MailItem) -> String {
        use slint::platform::{Key, PointerEventButton, WindowEvent};
        use slint::ComponentHandle;
        let window = v.ui.window();
        let at = |x: f32| slint::LogicalPosition::new(origin.x + item.x + x, origin.y + item.y + item.h.min(20.) / 2.);
        let button = PointerEventButton::Left;
        TEST_CLIPBOARD.with(|copied| copied.borrow_mut().clear());
        window.dispatch_event(WindowEvent::PointerMoved { position: at(1.) });
        window.dispatch_event(WindowEvent::PointerPressed { position: at(1.), button });
        for step in 1..=20 {
            window.dispatch_event(WindowEvent::PointerMoved { position: at(1. + (item.w - 2.) * step as f32 / 20.) });
        }
        window.dispatch_event(WindowEvent::PointerReleased { position: at(item.w - 1.), button });
        window.dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
        window.dispatch_event(WindowEvent::KeyPressed { text: "c".into() });
        window.dispatch_event(WindowEvent::KeyReleased { text: "c".into() });
        window.dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
        TEST_CLIPBOARD.with(|copied| copied.borrow().clone())
    }

    /// The reviewers' clipboard probe: a drag across a run and Ctrl+C. On
    /// the receipt and the quoted reply most text has an authored line
    /// height, and that text copied nothing.
    #[test]
    fn seventh_01_every_run_of_text_on_a_receipt_and_a_quoted_reply_can_be_copied() {
        for name in ["seventh-04-receipt", "seventh-01-gmail"] {
            let html = std::fs::read_to_string(format!("docs/design/rendering/corpus/{name}.html")).unwrap();
            let v = reading(&html, (1500, 1400));
            let (origin, items) = canvas(&v);
            let squeezed = |s: &str| s.split_whitespace().collect::<String>();
            let (mut runs, mut silent) = (0, vec![]);
            for item in items.iter().filter(|i| (i.kind == 1 && i.link.is_empty() || i.kind == 2) && i.w >= 12.) {
                if origin.y + item.y + item.h > 1390. {
                    continue;
                }
                runs += 1;
                let got = copied(&v, origin, item);
                if squeezed(&got).is_empty() || item.kind == 1 && !squeezed(&item.label).contains(&squeezed(&got)) {
                    silent.push(format!("{:?} copied {got:?}", item.label));
                }
            }
            assert!(silent.is_empty(), "{name}: {silent:#?}");
            assert!(runs >= 5, "{name}: only {runs} runs of text were tried");
            // The runs the reviewers named: text with an authored line height.
            assert!(items.iter().any(|i| i.kind == 1 && i.link.is_empty() && i.factor != 1.), "{name} has no such run");
        }
    }

    #[test]
    fn seventh_01_a_link_box_and_a_linked_picture_say_what_they_are() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        let html = r##"<table><tr><td><a href="https://shop.example.test/go" style="display:block;background:#123456;padding:10px 24px;color:#ffffff;text-decoration:none;line-height:20px">Shop the sale</a></td></tr><tr><td><a href="https://shop.example.test/lookbook"><img src="https://img.example.test/look.png" width="200" height="100" alt="" style="display:block"></a></td></tr></table>"##;
        let mut v = reading(html, (1200, 800));
        let job = v.picture_job.take().unwrap();
        crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (200, 100));
        slint::platform::update_timers_and_animations();
        let (_, items) = canvas(&v);
        let boxed = items.iter().find(|i| i.kind == 0 && !i.link.is_empty()).expect("the button is a box with a link");
        assert_eq!(boxed.label, "Shop the sale");
        let picture = items.iter().find(|i| i.kind == 3).unwrap();
        assert_eq!((picture.link.as_str(), picture.label.as_str()), ("https://shop.example.test/lookbook", "https://shop.example.test/lookbook"));
        for (label, least) in [("Shop the sale", 2), ("https://shop.example.test/lookbook", 1)] {
            let buttons = ElementHandle::find_by_accessible_label(&v.ui, label)
                .filter(|e| e.accessible_role() == Some(AccessibleRole::Button))
                .count();
            assert!(buttons >= least, "{label}: {buttons} buttons say so");
        }
    }

    const NEWS: &str = r#"<div style="font-family:Arial;font-size:16px;line-height:22px;padding:16px"><p>Studio news</p><img IMG style="display:block" src="https://img.example.test/hero.png"><p>Below the picture</p>REST</div>"#;

    /// With BAREED_RENDER_DIR set, the window as it is now.
    fn shot(v: &View, name: &str) {
        use slint::ComponentHandle;
        let Some(out) = std::env::var_os("BAREED_RENDER_DIR") else { return };
        std::fs::create_dir_all(&out).unwrap();
        slint::platform::update_timers_and_animations();
        let buf = v.ui.window().take_snapshot().unwrap();
        image::save_buffer(std::path::Path::new(&out).join(format!("{name}.png")), buf.as_bytes(), buf.width(), buf.height(), image::ColorType::Rgba8)
            .unwrap();
    }

    /// Where a run is in the window, from where the page is and where the
    /// layout put the run on it. It need not be in view.
    fn place_of(v: &View, label: &str) -> f32 {
        use slint::ComponentHandle;
        slint::platform::update_timers_and_animations();
        v.ui.window().take_snapshot().unwrap();
        let (origin, items) = canvas(v);
        let item = items.iter().find(|i| i.label == label).unwrap_or_else(|| panic!("{label} is on the page"));
        origin.y + item.y
    }

    fn top_of(v: &View, label: &str) -> f32 {
        use i_slint_backend_testing::ElementHandle;
        use slint::ComponentHandle;
        slint::platform::update_timers_and_animations();
        v.ui.window().take_snapshot().unwrap();
        ElementHandle::find_by_accessible_label(&v.ui, label).next().unwrap_or_else(|| panic!("{label} is on the page")).absolute_position().y
    }

    /// Allowing pictures took the bar away and everything under it moved
    /// up 45 pixels, though the picture's room was already kept.
    #[test]
    fn seventh_08_allowing_pictures_of_a_declared_size_moves_nothing() {
        let html = NEWS.replace("IMG", r#"width="360" height="180""#).replace("REST", "");
        let mut v = reading(&html, (1200, 900));
        assert!(v.ui.get_blocked_pictures());
        let before = top_of(&v, "Below the picture");
        shot(&v, "jump-sized-blocked");
        let job = v.picture_job.take().unwrap();
        crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (360, 180));
        assert!(!v.ui.get_blocked_pictures() && v.ui.get_picture_room());
        let after = top_of(&v, "Below the picture");
        shot(&v, "jump-sized-allowed");
        assert!((after - before).abs() < 0.5, "the text was at {before} and is at {after}");
        // The room is for this reading only.
        v.w.clear_detail(&v.ui);
        assert!(!v.ui.get_picture_room());
    }

    /// A picture that only says its width has no height to keep room for.
    /// When it arrives above what is being read, the pane scrolls with it.
    #[test]
    fn seventh_08_a_picture_arriving_above_the_reader_leaves_their_place_alone() {
        use slint::platform::WindowEvent;
        use slint::ComponentHandle;
        // Rows of a table are runs of their own. Paragraphs that follow each other are one run.
        let rows: String = (1..=40).map(|n| format!(r#"<tr><td style="padding:8px 0">Row number {n}</td></tr>"#)).collect();
        let html = NEWS.replace("IMG", r#"width="360""#).replace("REST", &format!("<table>{rows}</table>"));
        let mut v = reading(&html, (1200, 700));
        let job = v.picture_job.take().unwrap();
        let start = place_of(&v, "Row number 7");
        let position = slint::LogicalPosition::new(900., 400.);
        for _ in 0..3 {
            v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -120. });
        }
        let before = place_of(&v, "Row number 7");
        assert!(before < start - 100., "the pane scrolled: {start} then {before}");
        shot(&v, "jump-width-scrolled-blocked");
        crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (600, 300));
        let after = place_of(&v, "Row number 7");
        shot(&v, "jump-width-scrolled-allowed");
        let (_, items) = canvas(&v);
        let picture = items.iter().find(|i| i.kind == 3).expect("the picture is shown");
        assert_eq!((picture.w, picture.h), (360., 180.));
        assert!(
            (after - before).abs() < 1.,
            "the reader's place was at {before} and is at {after}; the message is {} above the pane",
            crate::pictures::mail::offset()
        );
    }

    // Eighth review.

    thread_local! {
        /// Links the reader was asked to open, and keys that reached the shortcuts.
        static OPENED: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
        static KEYS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    }

    /// The window as the app wires it, as far as these tests look.
    fn wired(v: &View) {
        OPENED.with(|o| o.borrow_mut().clear());
        KEYS.with(|k| k.borrow_mut().clear());
        v.ui.on_open_link(|url| OPENED.with(|o| o.borrow_mut().push(url.to_string())));
        v.ui.on_shortcut(|text, _, _, _, _| {
            KEYS.with(|k| k.borrow_mut().push(text.to_string()));
            Default::default()
        });
    }

    fn pointer(v: &View, origin: slint::LogicalPosition, x: f32, y: f32) -> slint::LogicalPosition {
        let _ = v;
        slint::LogicalPosition::new(origin.x + x, origin.y + y)
    }

    fn click(v: &View, position: slint::LogicalPosition) {
        use slint::platform::{PointerEventButton, WindowEvent};
        use slint::ComponentHandle;
        let button = PointerEventButton::Left;
        v.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
        v.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        v.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
    }

    fn drag(v: &View, from: slint::LogicalPosition, to: slint::LogicalPosition) {
        use slint::platform::{PointerEventButton, WindowEvent};
        use slint::ComponentHandle;
        let button = PointerEventButton::Left;
        let window = v.ui.window();
        window.dispatch_event(WindowEvent::PointerMoved { position: from });
        window.dispatch_event(WindowEvent::PointerPressed { position: from, button });
        for step in 1..=20 {
            let t = step as f32 / 20.;
            let position = slint::LogicalPosition::new(from.x + (to.x - from.x) * t, from.y + (to.y - from.y) * t);
            window.dispatch_event(WindowEvent::PointerMoved { position });
        }
        window.dispatch_event(WindowEvent::PointerReleased { position: to, button });
    }

    fn press_keys(v: &View, keys: &[slint::SharedString]) {
        use slint::platform::WindowEvent;
        use slint::ComponentHandle;
        for text in keys {
            v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        }
        for text in keys.iter().rev() {
            v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: text.clone() });
        }
    }

    fn copy(v: &View) -> String {
        TEST_CLIPBOARD.with(|copied| copied.borrow_mut().clear());
        press_keys(v, &[slint::platform::Key::Control.into(), "c".into()]);
        TEST_CLIPBOARD.with(|copied| copied.borrow().clone())
    }

    #[test]
    fn eighth_02_a_long_link_is_text_to_select_and_only_a_click_opens_it() {
        let html = std::fs::read_to_string("docs/design/rendering/corpus/seventh-06-url.html").unwrap();
        let v = reading(&html, (1500, 900));
        wired(&v);
        let (origin, items) = canvas(&v);
        let link = items.iter().find(|i| i.label.starts_with("https://files.example.test/share/")).unwrap();
        let href = link.label.to_string();
        // A drag from the first line into the second selects, and opens nothing.
        drag(&v, pointer(&v, origin, link.x + 2., link.y + 8.), pointer(&v, origin, link.x + 300., link.y + 30.));
        shot(&v, "eighth-long-link-selected");
        let got = copy(&v);
        assert!(got.starts_with("https://files.example") && href.contains(&got), "copied {got:?}");
        assert!(OPENED.with(|o| o.borrow().is_empty()), "a drag opened {:?}", OPENED.with(|o| o.borrow().clone()));
        // A click opens the link, once.
        click(&v, pointer(&v, origin, link.x + 40., link.y + 30.));
        assert_eq!(OPENED.with(|o| o.borrow().clone()), [href]);
    }

    const LINKS: &str = r##"<table><tr><td><a href="https://shop.example.test/go" style="display:block;background:#123456;padding:10px 24px;color:#ffffff;text-decoration:none;line-height:20px">Shop the sale</a></td></tr><tr><td style="padding:12px 0;font-size:14px">Read <a href="https://shop.example.test/terms">the terms</a> before you order.</td></tr><tr><td><a href="https://shop.example.test/lookbook"><img src="https://img.example.test/look.png" width="200" height="100" alt="Lookbook" style="display:block"></a></td></tr><tr><td style="padding:12px 0;font-size:14px;line-height:20px">No link in this line.</td></tr></table>"##;

    #[test]
    fn eighth_03_hovering_any_link_shows_where_it_leads() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        use slint::platform::WindowEvent;
        use slint::ComponentHandle;
        let mut v = reading(LINKS, (1200, 800));
        let job = v.picture_job.take().unwrap();
        crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (200, 100));
        slint::platform::update_timers_and_animations();
        v.ui.window().take_snapshot().unwrap();
        wired(&v);
        let (origin, items) = canvas(&v);
        let tip = |v: &View, x: f32, y: f32| {
            v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: pointer(v, origin, x, y) });
            slint::platform::update_timers_and_animations();
            v.ui.global::<crate::Tips>().get_message().to_string()
        };
        // The box of the button, outside its words.
        let button = items.iter().find(|i| i.kind == 0 && !i.link.is_empty()).unwrap();
        assert_eq!(tip(&v, button.x + 4., button.y + 4.), "https://shop.example.test/go");
        // Words that are a link inside a sentence, and the words beside them.
        let sentence = items.iter().find(|i| i.label.starts_with("Read the terms")).unwrap();
        assert_eq!(tip(&v, sentence.x + 50., sentence.y + sentence.h / 2.), "https://shop.example.test/terms");
        shot(&v, "eighth-hover");
        assert_eq!(tip(&v, sentence.x + 5., sentence.y + sentence.h / 2.), "");
        let picture = items.iter().find(|i| i.kind == 3).unwrap();
        assert_eq!(tip(&v, picture.x + 100., picture.y + 50.), "https://shop.example.test/lookbook");
        let plain = items.iter().find(|i| i.label.starts_with("No link")).unwrap();
        assert_eq!(tip(&v, plain.x + 20., plain.y + 10.), "");
        // A screen reader is told the same.
        let described = ElementHandle::find_by_accessible_label(&v.ui, "Shop the sale")
            .filter(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .filter_map(|e| e.accessible_description())
            .any(|d| d == "https://shop.example.test/go");
        assert!(described, "the button says where it leads");
        // A click in the sentence follows the link under the pointer, and only there.
        click(&v, pointer(&v, origin, sentence.x + 5., sentence.y + sentence.h / 2.));
        assert!(OPENED.with(|o| o.borrow().is_empty()));
        click(&v, pointer(&v, origin, sentence.x + 50., sentence.y + sentence.h / 2.));
        assert_eq!(OPENED.with(|o| o.borrow().clone()), ["https://shop.example.test/terms"]);
    }

    #[test]
    fn eighth_04_after_a_click_in_the_message_the_keys_still_reach_the_list() {
        use i_slint_backend_testing::ElementHandle;
        use slint::platform::Key;
        let html = std::fs::read_to_string("docs/design/rendering/corpus/seventh-04-receipt.html").unwrap();
        let v = reading(&html, (1500, 1000));
        wired(&v);
        let (origin, items) = canvas(&v);
        let run = items.iter().find(|i| i.kind == 1 && i.link.is_empty() && i.w > 40.).unwrap();
        click(&v, pointer(&v, origin, run.x + 10., run.y + run.h.min(20.) / 2.));
        for key in [Key::DownArrow, Key::UpArrow, Key::Home, Key::End, Key::PageDown, Key::PageUp, Key::Delete] {
            let key: slint::SharedString = key.into();
            press_keys(&v, std::slice::from_ref(&key));
            assert_eq!(KEYS.with(|k| k.borrow().last().cloned()), Some(key.to_string()), "the key did not reach the shortcuts");
        }
        // No run of text is an input to stop at with Tab.
        let page = ElementHandle::find_by_element_type_name(&v.ui, "MailCanvas").next().unwrap();
        let (top, left) = (page.absolute_position().y, page.absolute_position().x);
        let inside = ElementHandle::find_by_element_type_name(&v.ui, "TextInput")
            .filter(|e| {
                let p = e.absolute_position();
                p.y >= top && p.y < top + page.size().height && p.x >= left && p.x < left + page.size().width && e.size().height > 0.
            })
            .count();
        assert_eq!(inside, 0, "runs of text are inputs");
    }

    #[test]
    fn eighth_05_a_selection_crosses_runs_and_ctrl_a_takes_the_whole_message() {
        let html = std::fs::read_to_string("docs/design/rendering/corpus/seventh-04-receipt.html").unwrap();
        let v = reading(&html, (1500, 1000));
        wired(&v);
        let (origin, items) = canvas(&v);
        let mut runs: Vec<&crate::MailItem> = items.iter().filter(|i| (i.kind == 1 || i.kind == 2) && i.w > 30.).collect();
        runs.sort_by(|a, b| a.y.total_cmp(&b.y).then(a.x.total_cmp(&b.x)));
        let (first, last) = (runs[0], runs[runs.len() - 1]);
        assert!(last.y > first.y + first.h, "the receipt has more than one row of text");
        let squeezed = |s: &str| s.split_whitespace().collect::<String>();
        // From the start of the first run to the end of the last.
        drag(&v, pointer(&v, origin, first.x + 1., first.y + 4.), pointer(&v, origin, last.x + last.w - 1., last.y + last.h - 3.));
        shot(&v, "eighth-selection");
        let got = squeezed(&copy(&v));
        let middle = runs[runs.len() / 2];
        for run in [first, middle, last] {
            let words = squeezed(run.label.as_str());
            assert!(got.contains(&words[..words.len().min(12)]), "{:?} is not in what was copied: {got:?}", run.label);
        }
        // A click elsewhere ends the selection.
        click(&v, pointer(&v, origin, first.x + 1., first.y + 4.));
        assert_eq!(copy(&v), "");
        // Ctrl+A in the message takes all of its text, in reading order.
        press_keys(&v, &[slint::platform::Key::Control.into(), "a".into()]);
        let all = squeezed(&copy(&v));
        let places: Vec<usize> = [first, middle, last]
            .iter()
            .map(|run| {
                let words = squeezed(run.label.as_str());
                all.find(&words[..words.len().min(12)]).unwrap_or_else(|| panic!("{:?} is missing from {all:?}", run.label))
            })
            .collect();
        assert!(places[0] <= places[1] && places[1] <= places[2], "{places:?}");
    }

    #[test]
    fn eighth_07_a_message_opened_after_another_was_scrolled_keeps_its_own_place() {
        use slint::platform::WindowEvent;
        use slint::ComponentHandle;
        let rows: String = (1..=40).map(|n| format!(r#"<tr><td style="padding:8px 0">Row number {n}</td></tr>"#)).collect();
        let long = format!(r#"<div style="font-size:16px;line-height:22px;padding:16px"><p>A long letter</p><table>{rows}</table></div>"#);
        let news = NEWS.replace("IMG", r#"width="360""#).replace("REST", "");
        let mut mails = vec![];
        for (id, subject, at, html) in [("a", "Long", "2026-12-09T09:00:00Z", long.as_str()), ("b", "News", "2026-12-08T09:00:00Z", news.as_str())] {
            let mut mail = message(subject, "Studio", at, &format!("<{id}@x>"), "");
            let safe = crate::provider::mime::safe_html(html);
            mail["body"]["content"] = json!(crate::rich::plain(&safe));
            mail["html"] = json!(safe);
            mail["pictureHtml"] = json!(crate::provider::mime::picture_html(html));
            mails.push((id, mail));
        }
        let mut v = View::new(false, &mails);
        let job = v.picture_job.take().unwrap();
        crate::pictures::render_local(&mut v.w, &v.ui, &job.html);
        v.ui.window().set_size(slint::PhysicalSize::new(1200, 700));
        v.ui.show().unwrap();
        let start = place_of(&v, "Row number 7");
        let position = slint::LogicalPosition::new(900., 400.);
        for _ in 0..3 {
            v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -120. });
        }
        assert!(place_of(&v, "Row number 7") < start - 100., "the long letter is scrolled");
        assert!(crate::pictures::mail::offset() > 100.);
        // The other message, whose picture says only its width.
        v.w.open_row(1, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        let job = v.picture_job.take().unwrap();
        crate::pictures::render_local(&mut v.w, &v.ui, &job.html);
        let before = place_of(&v, "Below the picture");
        let pane = canvas(&v).0;
        // The pane is at its very top: scrolling up moves nothing.
        v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: 120. });
        assert!((place_of(&v, "Below the picture") - before).abs() < 0.5, "the place in the last message was kept for the next");
        assert!(crate::pictures::mail::offset() <= 0., "the message is {} above the pane", crate::pictures::mail::offset());
        crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (600, 400));
        let after = place_of(&v, "Below the picture");
        let pane_after = canvas(&v).0;
        // The pane is not scrolled: the page is where it was.
        assert!((pane_after.y - pane.y).abs() < 0.5, "the page was at {} and is at {}", pane.y, pane_after.y);
        // While its pictures were blocked the message kept no room for one
        // that says only its width. Allowed, it takes its 240 pixels.
        assert!((after - before - 240.).abs() < 1., "the text was at {before} and is at {after}");
    }

    #[test]
    fn eighth_02_the_menu_copies_where_a_link_leads_and_the_whole_message() {
        use i_slint_backend_testing::ElementHandle;
        use slint::platform::{PointerEventButton, WindowEvent};
        use slint::ComponentHandle;
        let v = reading(LINKS, (1200, 800));
        wired(&v);
        let (origin, items) = canvas(&v);
        let sentence = items.iter().find(|i| i.label.starts_with("Read the terms")).unwrap();
        let menu = |v: &View, x: f32, y: f32| -> Vec<&'static str> {
            let position = pointer(v, origin, x, y);
            let button = PointerEventButton::Right;
            v.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
            v.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
            v.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
            ["Copy", "Copy link address", "Select all message text", "Copy message text"]
                .into_iter()
                .filter(|label| ElementHandle::find_by_accessible_label(&v.ui, label).next().is_some())
                .collect()
        };
        let pick = |v: &View, label: &str| {
            TEST_CLIPBOARD.with(|copied| copied.borrow_mut().clear());
            ElementHandle::find_by_accessible_label(&v.ui, label).next().unwrap().invoke_accessible_default_action();
            TEST_CLIPBOARD.with(|copied| copied.borrow().clone())
        };
        // On a link the menu offers its address, and copies it without opening it.
        let offered = menu(&v, sentence.x + 50., sentence.y + sentence.h / 2.);
        assert_eq!(offered, ["Copy link address", "Select all message text", "Copy message text"]);
        shot(&v, "eighth-menu");
        assert_eq!(pick(&v, "Copy link address"), "https://shop.example.test/terms");
        assert!(OPENED.with(|o| o.borrow().is_empty()));
        assert!(ElementHandle::find_by_accessible_label(&v.ui, "Copy message text").next().is_none(), "the menu closes");
        // Off a link it does not. The whole message is copied in reading order.
        let offered = menu(&v, sentence.x + 5., sentence.y + sentence.h / 2.);
        assert_eq!(offered, ["Select all message text", "Copy message text"]);
        let all = pick(&v, "Copy message text");
        let places: Vec<usize> = ["Shop the sale", "Read the terms before you order.", "No link in this line."]
            .iter()
            .map(|words| all.find(words).unwrap_or_else(|| panic!("{words:?} is missing from {all:?}")))
            .collect();
        assert!(places[0] < places[1] && places[1] < places[2]);
        // Select all, then Copy is offered and copies the same.
        menu(&v, sentence.x + 5., sentence.y + sentence.h / 2.);
        pick(&v, "Select all message text");
        assert!(v.ui.get_mail_chosen() && v.ui.get_mail_marks().row_count() >= 3);
        let offered = menu(&v, sentence.x + 5., sentence.y + sentence.h / 2.);
        assert_eq!(offered[0], "Copy");
        assert_eq!(pick(&v, "Copy"), all);
    }

    /// The room where the picture bar was is given back once it is out of
    /// sight, and the pane keeps the reader's place while it goes.
    #[test]
    fn eighth_15_the_room_of_the_picture_bar_is_given_back_out_of_sight() {
        use slint::platform::WindowEvent;
        use slint::ComponentHandle;
        let rows: String = (1..=40).map(|n| format!(r#"<tr><td style="padding:8px 0">Row number {n}</td></tr>"#)).collect();
        let html = NEWS.replace("IMG", r#"width="360" height="180""#).replace("REST", &format!("<table>{rows}</table>"));
        let mut v = reading(&html, (1200, 700));
        let job = v.picture_job.take().unwrap();
        crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (360, 180));
        assert!(v.ui.get_picture_room());
        let start = place_of(&v, "Row number 20");
        let position = slint::LogicalPosition::new(900., 400.);
        for _ in 0..3 {
            v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -120. });
        }
        settled(&v);
        let scrolled = place_of(&v, "Row number 20");
        assert!(!v.ui.get_picture_room(), "the empty strip is still kept");
        // What one notch scrolls, measured now that the strip is gone.
        v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -120. });
        settled(&v);
        let fourth = place_of(&v, "Row number 20");
        let notch = scrolled - fourth;
        assert!(notch > 20., "a notch scrolls {notch}");
        // The pane moved by three notches and no more: the strip went without a jump.
        assert!((start - scrolled - 3. * notch).abs() < 1.5, "{start} then {scrolled}, and a notch is {notch}");
    }

    // Ninth review.

    #[test]
    fn ninth_01_a_linked_picture_and_an_empty_linked_box_open_on_a_click() {
        let html = r##"<div style="padding:16px"><a href="https://x.test/go"><img src="https://img.example.test/hero.png" width="600" height="400" alt="" style="display:block"></a><a href="https://x.test/box" style="display:block;background:#123456;height:40px;margin-top:10px"></a></div>"##;
        let mut v = reading(html, (1200, 900));
        let job = v.picture_job.take().unwrap();
        crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (600, 400));
        slint::platform::update_timers_and_animations();
        v.ui.window().take_snapshot().unwrap();
        wired(&v);
        let (origin, items) = canvas(&v);
        assert!(items.iter().all(|i| i.kind != 1 && i.kind != 2), "the message has no text");
        let picture = items.iter().find(|i| i.kind == 3).unwrap();
        let boxed = items.iter().find(|i| i.kind == 0 && i.link == "https://x.test/box").unwrap();
        let (on_picture, on_box) = (pointer(&v, origin, picture.x + 300., picture.y + 200.), pointer(&v, origin, boxed.x + 40., boxed.y + 20.));
        click(&v, on_picture);
        assert_eq!(OPENED.with(|o| o.borrow().clone()), ["https://x.test/go"]);
        click(&v, on_box);
        assert_eq!(OPENED.with(|o| o.borrow().clone()), ["https://x.test/go", "https://x.test/box"]);
        // A drag is not a click, on one link or from one to another.
        drag(&v, on_picture, pointer(&v, origin, picture.x + 420., picture.y + 260.));
        drag(&v, on_picture, on_box);
        assert_eq!(OPENED.with(|o| o.borrow().len()), 2, "a drag opened {:?}", OPENED.with(|o| o.borrow().clone()));
    }

    /// Press a key, and say which link the keyboard is on afterwards.
    fn keyed(v: &View, key: slint::platform::Key) -> Option<String> {
        press_keys(v, &[key.into()]);
        (v.ui.get_mail_ring_doc() > 0).then(|| v.ui.get_mail_ring_link().to_string())
    }

    fn menu_is_open(v: &View) -> bool {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&v.ui, "Copy message text").next().is_some()
    }

    #[test]
    fn ninth_03_the_keyboard_reaches_every_link_and_only_links() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        use slint::platform::Key;
        let v = reading(LINKS, (1200, 800));
        wired(&v);
        let (origin, items) = canvas(&v);
        // A link inside a sentence is told to a screen reader on its own.
        let told = ElementHandle::find_by_accessible_label(&v.ui, "the terms")
            .filter(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .filter_map(|e| e.accessible_description())
            .any(|d| d == "https://shop.example.test/terms");
        assert!(told, "the link in the sentence says where it leads");
        // The reader is in the message.
        let plain = items.iter().find(|i| i.label.starts_with("No link")).unwrap();
        let in_message = pointer(&v, origin, plain.x + 20., plain.y + 10.);
        click(&v, in_message);
        assert_eq!(v.ui.get_mail_ring_doc(), 0);
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/go"));
        let ring = v.ui.get_mail_ring();
        assert!(ring.w > 20. && ring.h > 10., "the ring is around the link: {} by {}", ring.w, ring.h);
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/terms"));
        shot(&v, "ninth-link-ring");
        // Enter opens the link the keyboard is on.
        press_keys(&v, &[Key::Return.into()]);
        assert_eq!(OPENED.with(|o| o.borrow().clone()), ["https://shop.example.test/terms"]);
        // Back with Shift+Tab, and Escape leaves the links.
        assert_eq!(keyed(&v, Key::Backtab).as_deref(), Some("https://shop.example.test/go"));
        assert_eq!(keyed(&v, Key::Escape), None);
        // From the first link to the last.
        let mut seen = vec![];
        for _ in 0..8 {
            match keyed(&v, Key::Tab) {
                Some(link) => seen.push(link),
                None => break,
            }
        }
        seen.dedup();
        assert_eq!(seen, ["https://shop.example.test/go", "https://shop.example.test/terms", "https://shop.example.test/lookbook"]);
        // After the last link Tab goes on to the rest of the window, and
        // does not come round to the first link again.
        assert_eq!(v.ui.get_mail_ring_doc(), 0);
        assert_eq!(keyed(&v, Key::Tab), None);
        assert_eq!(keyed(&v, Key::Tab), None);
        assert_eq!(OPENED.with(|o| o.borrow().len()), 1);
        // Back in the message, Shift+Tab comes in at the last link.
        click(&v, in_message);
        assert_eq!(keyed(&v, Key::Backtab).as_deref(), Some("https://shop.example.test/lookbook"));
    }

    #[test]
    fn tenth_02_enter_in_the_menu_of_a_link_takes_the_menu_item_and_never_opens_the_link() {
        use slint::platform::Key;
        let v = reading(LINKS, (1200, 800));
        wired(&v);
        let (origin, items) = canvas(&v);
        let plain = items.iter().find(|i| i.label.starts_with("No link")).unwrap();
        click(&v, pointer(&v, origin, plain.x + 20., plain.y + 10.));
        keyed(&v, Key::Tab);
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/terms"));
        // Shift+F10 opens the menu of the link. Every key is the menu's now.
        TEST_CLIPBOARD.with(|copied| copied.borrow_mut().clear());
        press_keys(&v, &[Key::Shift.into(), Key::F10.into()]);
        assert!(menu_is_open(&v), "Shift+F10 opens the menu");
        shot(&v, "tenth-link-menu");
        // Enter takes the first item, Copy link address. The link is not opened.
        press_keys(&v, &[Key::Return.into()]);
        assert!(!menu_is_open(&v), "the menu closes");
        assert_eq!(TEST_CLIPBOARD.with(|copied| copied.borrow().clone()), "https://shop.example.test/terms");
        assert!(OPENED.with(|o| o.borrow().is_empty()), "Enter in the menu opened {:?}", OPENED.with(|o| o.borrow().clone()));
        // The Menu key does the same, the arrows move in it, and Escape closes it.
        press_keys(&v, &[Key::Menu.into()]);
        assert!(menu_is_open(&v), "the Menu key opens the menu");
        TEST_CLIPBOARD.with(|copied| copied.borrow_mut().clear());
        press_keys(&v, &[Key::DownArrow.into()]);
        press_keys(&v, &[Key::DownArrow.into()]);
        press_keys(&v, &[Key::Return.into()]);
        let all = TEST_CLIPBOARD.with(|copied| copied.borrow().clone());
        assert!(all.contains("Shop the sale") && all.contains("No link in this line."), "the third item copies the message: {all:?}");
        press_keys(&v, &[Key::Menu.into()]);
        press_keys(&v, &[Key::Escape.into()]);
        assert!(!menu_is_open(&v));
        assert!(OPENED.with(|o| o.borrow().is_empty()));
        // With the menu closed, Enter is the link's again.
        assert_eq!(v.ui.get_mail_ring_link(), "https://shop.example.test/terms");
        press_keys(&v, &[Key::Return.into()]);
        assert_eq!(OPENED.with(|o| o.borrow().clone()), ["https://shop.example.test/terms"]);
    }

    #[test]
    fn tenth_05_the_ring_follows_its_link_and_the_keyboard_stays_on_it() {
        use slint::platform::Key;
        let html = r#"<div style="text-align:center;font-size:14px;line-height:20px;padding:16px"><img src="https://img.example.test/hero.png" width="360" style="display:block"><p>Read <a href="https://shop.example.test/terms">the terms</a> first.</p></div>"#;
        let mut v = reading(html, (1200, 800));
        wired(&v);
        let job = v.picture_job.take().unwrap();
        let (origin, items) = canvas(&v);
        let run = items.iter().find(|i| i.label.starts_with("Read")).unwrap();
        click(&v, pointer(&v, origin, run.x + 1., run.y + run.h / 2.));
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/terms"));
        let link = |v: &View| {
            let row = v.ui.get_body_blocks().row_data(0).unwrap();
            crate::pictures::mail::items(&row).into_iter().find(|i| i.kind == 6).expect("the link is on the page")
        };
        let around = |v: &View| {
            let (ring, link) = (v.ui.get_mail_ring(), link(v));
            assert!(
                (ring.x - link.x).abs() < 0.5 && (ring.y - link.y).abs() < 0.5 && (ring.w - link.w).abs() < 0.5 && (ring.h - link.h).abs() < 0.5,
                "the ring is at {}, {} and the link at {}, {}",
                ring.x, ring.y, link.x, link.y
            );
            (ring.x, ring.y)
        };
        let first = around(&v);
        // A narrower pane moves the centred line: the ring goes with the link.
        assert!(crate::pictures::mail::resize(&v.ui, 500.));
        let narrow = around(&v);
        assert!(narrow.0 < first.0 - 5., "the link moved from {} to {}", first.0, narrow.0);
        // The picture arrives above the link. The keyboard is still on the link, where it is now.
        crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (600, 300));
        assert_eq!(v.ui.get_mail_ring_link(), "https://shop.example.test/terms");
        assert_eq!(v.ui.get_mail_ring_doc(), v.ui.get_body_blocks().row_data(0).unwrap().doc);
        let below = around(&v);
        assert!(below.1 > narrow.1 + 100., "the link went down from {} to {}", narrow.1, below.1);
        press_keys(&v, &[Key::Return.into()]);
        assert_eq!(OPENED.with(|o| o.borrow().clone()), ["https://shop.example.test/terms"]);
    }

    #[test]
    fn tenth_07_a_blocked_linked_picture_without_a_size_is_told_to_a_screen_reader() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        let html = r#"<div style="font-size:14px;padding:16px"><p>Hello</p><a href="https://x.test/go"><img src="https://img.example.test/sale.png" alt="Spring sale"></a></div>"#;
        let v = reading(html, (1200, 800));
        assert!(v.ui.get_blocked_pictures());
        let told = ElementHandle::find_by_accessible_label(&v.ui, "Spring sale")
            .filter(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .filter_map(|e| e.accessible_description())
            .any(|d| d == "https://x.test/go");
        assert!(told, "the link around the blocked picture is not told");
    }

    #[test]
    fn tenth_08_the_keyboard_is_shown_where_a_link_leads() {
        use i_slint_backend_testing::ElementHandle;
        use slint::platform::Key;
        let v = reading(LINKS, (1200, 800));
        wired(&v);
        let (origin, items) = canvas(&v);
        let plain = items.iter().find(|i| i.label.starts_with("No link")).unwrap();
        click(&v, pointer(&v, origin, plain.x + 20., plain.y + 10.));
        let tips = v.ui.global::<crate::Tips>();
        assert_eq!(tips.get_message(), "");
        keyed(&v, Key::Tab);
        assert_eq!((tips.get_lead().as_str(), tips.get_message().as_str()), ("shop.example.test", "https://shop.example.test/go"));
        keyed(&v, Key::Tab);
        assert_eq!(tips.get_message(), "https://shop.example.test/terms");
        // It is on screen beside the link, not only kept.
        slint::platform::update_timers_and_animations();
        v.ui.window().take_snapshot().unwrap();
        shot(&v, "tenth-ring-tip");
        let host = ElementHandle::find_by_accessible_label(&v.ui, "shop.example.test").find(|e| e.size().width > 30. && e.size().height > 0.);
        assert!(host.is_some(), "the host is not shown");
        // Leaving the links takes it away.
        keyed(&v, Key::Escape);
        assert_eq!((tips.get_lead().as_str(), tips.get_message().as_str()), ("", ""));
    }

    #[test]
    fn tenth_11_a_taller_pane_paints_more_of_what_is_selected() {
        let rows: String = (1..=90).map(|n| format!(r#"<tr><td style="padding:8px 0">Row number {n}</td></tr>"#)).collect();
        let html = format!(r#"<div style="font-size:16px;line-height:22px;padding:16px"><p>A long letter</p><table>{rows}</table></div>"#);
        let v = reading(&html, (1200, 600));
        wired(&v);
        let (origin, items) = canvas(&v);
        let first = items.iter().find(|i| i.label == "A long letter").unwrap();
        click(&v, pointer(&v, origin, first.x + 5., first.y + 8.));
        press_keys(&v, &[slint::platform::Key::Control.into(), "a".into()]);
        place_of(&v, "Row number 1");
        let short = v.ui.get_mail_marks().row_count();
        assert!(short >= 10 && short < 80, "{short} lines are painted in a pane 600 high");
        // Only the height changes.
        v.ui.window().set_size(slint::PhysicalSize::new(1200, 1100));
        place_of(&v, "Row number 1");
        place_of(&v, "Row number 1");
        let tall = v.ui.get_mail_marks().row_count();
        assert!(tall >= short + 8, "{short} lines were painted, and {tall} in a taller pane");
    }

    #[test]
    fn ninth_04_the_tip_of_a_long_address_shows_the_host_it_leads_to() {
        use i_slint_backend_testing::ElementHandle;
        use slint::platform::WindowEvent;
        use slint::ComponentHandle;
        let host = format!("{}.evil.test", vec!["a".repeat(50); 6].join("."));
        let html = format!(r#"<table><tr><td style="padding:12px 0;font-size:14px;line-height:20px">Visit <a href="https://{host}/login?next=home">your account</a> now.</td></tr></table>"#);
        let v = reading(&html, (1200, 800));
        wired(&v);
        let (origin, items) = canvas(&v);
        let link = items.iter().find(|i| i.kind == 6).expect("the link in the sentence is on the page");
        assert_eq!(link.label, "your account");
        v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: pointer(&v, origin, link.x + link.w / 2., link.y + link.h / 2.) });
        slint::platform::update_timers_and_animations();
        let tips = v.ui.global::<crate::Tips>();
        let (lead, tip) = (tips.get_lead().to_string(), tips.get_message().to_string());
        assert!(lead.ends_with(".evil.test"), "the tip hides where the link leads: {lead:?} {tip:?}");
        assert!(tip.starts_with("https://") && lead.chars().count() + tip.chars().count() <= 70, "{lead:?} {tip:?}");
        shot(&v, "ninth-long-tip");
        v.ui.window().take_snapshot().unwrap();
        // What is on screen: the tip is no wider than 460, and the host is
        // inside it at its full width, not cut short by the address.
        let tooltip = ElementHandle::find_by_element_type_name(&v.ui, "Tooltip").find(|e| e.size().width > 40.).expect("the tip is shown");
        assert!(tooltip.size().width <= 460.5, "the tip is {} wide", tooltip.size().width);
        let host = ElementHandle::find_by_accessible_label(&v.ui, &lead).find(|e| e.size().width > 0.).expect("the host is shown");
        let (left, right) = (host.absolute_position().x, host.absolute_position().x + host.size().width);
        assert!(host.size().width >= lead.chars().count() as f32 * 4., "the host has {} px for {} letters", host.size().width, lead.chars().count());
        assert!(left >= tooltip.absolute_position().x && right <= tooltip.absolute_position().x + tooltip.size().width + 0.5, "the host runs from {left} to {right}");
    }

    #[test]
    fn ninth_05_a_blocked_picture_that_says_only_its_width_leaves_no_hole() {
        let html = NEWS.replace("IMG", r#"width="600""#).replace("REST", "");
        let mut v = reading(&html, (1200, 900));
        assert!(v.ui.get_blocked_pictures());
        let gap = |v: &View| place_of(v, "Below the picture") - place_of(v, "Studio news") - 22.;
        // What is left is the margins of the two paragraphs, 16 px each.
        assert!((gap(&v) - 32.).abs() <= 4., "{} px are kept for a picture that will not come", gap(&v));
        shot(&v, "ninth-blocked-no-hole");
        // Allowed and on their way: the likely room is kept, as before.
        let job = v.picture_job.take().unwrap();
        crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (0, 0));
        assert!(!v.ui.get_blocked_pictures());
        assert!(gap(&v) >= 240., "{} px for a picture on its way", gap(&v));
    }

    #[test]
    fn ninth_06_a_click_in_the_message_lays_nothing_out_again() {
        let v = reading(LINKS, (1200, 800));
        wired(&v);
        let (origin, items) = canvas(&v);
        let plain = items.iter().find(|i| i.label.starts_with("No link")).unwrap();
        let before = crate::pictures::mail::layouts();
        click(&v, pointer(&v, origin, plain.x + 20., plain.y + 10.));
        assert_eq!(crate::pictures::mail::layouts(), before, "a click laid the message out");
        assert!(!v.ui.get_mail_chosen());
        // Afterwards a new width costs one layout, as it did before the click.
        assert!(crate::pictures::mail::resize(&v.ui, 500.));
        assert_eq!(crate::pictures::mail::layouts(), before + 1);
    }

    #[test]
    fn ninth_15_what_is_selected_stays_selected_on_the_same_words_when_pictures_arrive() {
        let html = NEWS.replace("IMG", r#"width="360""#).replace("REST", "");
        let mut v = reading(&html, (1200, 900));
        wired(&v);
        let job = v.picture_job.take().unwrap();
        let (origin, items) = canvas(&v);
        let run = items.iter().find(|i| i.label == "Below the picture").unwrap();
        let y = run.y + run.h / 2.;
        drag(&v, pointer(&v, origin, run.x + 1., y), pointer(&v, origin, run.x + run.w - 1., y));
        assert_eq!(copy(&v), "Below the picture");
        let was = v.ui.get_mail_marks().row_data(0).expect("the selection is painted");
        crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (600, 300));
        assert_eq!(copy(&v), "Below the picture");
        let now = v.ui.get_mail_marks().row_data(0).expect("the selection is still painted");
        assert!((now.y - was.y - 180.).abs() < 1. && (now.w - was.w).abs() < 0.5, "painted at {} and then at {}", was.y, now.y);
    }

    // Eleventh review.

    /// Let what was asked of the window happen, and paint it.
    fn settled(v: &View) {
        use slint::ComponentHandle;
        for _ in 0..3 {
            slint::platform::update_timers_and_animations();
            v.ui.window().take_snapshot().unwrap();
        }
    }

    fn moved_to(v: &View, position: slint::LogicalPosition) {
        use slint::ComponentHandle;
        v.ui.window().dispatch_event(slint::platform::WindowEvent::PointerMoved { position });
        slint::platform::update_timers_and_animations();
    }

    /// The keyboard on the second link of `LINKS`, the one inside a sentence.
    fn on_the_terms(v: &View) {
        use slint::platform::Key;
        wired(v);
        let (origin, items) = canvas(v);
        let plain = items.iter().find(|i| i.label.starts_with("No link")).unwrap();
        click(v, pointer(v, origin, plain.x + 20., plain.y + 10.));
        // The pointer is out of the way of whatever opens.
        moved_to(v, slint::LogicalPosition::new(2., 2.));
        keyed(v, Key::Tab);
        assert_eq!(keyed(v, Key::Tab).as_deref(), Some("https://shop.example.test/terms"));
    }

    #[test]
    fn eleventh_01_the_tip_shows_the_end_of_a_host_of_heavy_letters() {
        use i_slint_backend_testing::ElementHandle;
        use slint::ComponentHandle;
        let host = format!("paypal.com.{}.evil.tk", vec!["m".repeat(40); 3].join("."));
        let html = format!(r#"<table><tr><td style="padding:12px 0;font-size:14px;line-height:20px">Visit <a href="https://{host}/login?next=home">your account</a> now.</td></tr></table>"#);
        let v = reading(&html, (1200, 800));
        wired(&v);
        let (origin, items) = canvas(&v);
        let link = items.iter().find(|i| i.kind == 6).expect("the link in the sentence is on the page");
        moved_to(&v, pointer(&v, origin, link.x + link.w / 2., link.y + link.h / 2.));
        let tips = v.ui.global::<crate::Tips>();
        let lead = tips.get_lead().to_string();
        assert!(lead.starts_with('\u{2026}') && lead.ends_with(".evil.tk"), "the tip hides where the link leads: {lead:?}");
        v.ui.window().take_snapshot().unwrap();
        shot(&v, "eleventh-heavy-host");
        let tooltip = ElementHandle::find_by_element_type_name(&v.ui, "Tooltip").find(|e| e.size().width > 40.).expect("the tip is shown");
        assert!(tooltip.size().width <= 460.5, "the tip is {} wide", tooltip.size().width);
        let shown = ElementHandle::find_by_accessible_label(&v.ui, &lead).find(|e| e.size().width > 0.).expect("the host is shown");
        let (width, letters) = (shown.size().width, lead.chars().count() as f32);
        // The host is given the width it asks for, up to 432. It has less
        // than that, so it has all it asked for and nothing of it is cut:
        // its end, which says whose it is, is on screen.
        assert!(width < 431.5, "the host fills the tip and may be cut at its end: {width} px");
        // And that is the width of heavy letters, not of ordinary ones.
        assert!(width >= letters * 6., "the host has {width} px for {letters} letters");
        // Measured against itself: every heavy letter more makes the host
        // as much wider, on past the 330 px the tip once gave it.
        let wide = |letters: usize| -> f32 {
            let lead = format!("{}.evil.tk", "m".repeat(letters));
            tips.set_lead(lead.as_str().into());
            slint::platform::update_timers_and_animations();
            v.ui.window().take_snapshot().unwrap();
            ElementHandle::find_by_accessible_label(&v.ui, &lead).map(|e| e.size().width).filter(|w| *w > 0.).fold(f32::MAX, f32::min)
        };
        let (ten, twenty) = (wide(10), wide(20));
        let each = (twenty - ten) / 10.;
        assert!(ten < 300. && each > 6., "ten heavy letters have {ten} px and twenty have {twenty}");
        let asked = ten + each * 24.;
        let given = wide(34);
        assert!(asked > 330., "34 heavy letters ask for only {asked} px");
        assert!(given >= asked.min(432.) - 2., "the host asks for {asked} px and has {given}");
        let lead = tips.get_lead().to_string();
        let shown = ElementHandle::find_by_accessible_label(&v.ui, &lead).find(|e| e.size().width > 0. && e.size().width <= given + 0.5).expect("the host is shown");
        let (left, right) = (shown.absolute_position().x, shown.absolute_position().x + shown.size().width);
        assert!(left >= tooltip.absolute_position().x && right <= tooltip.absolute_position().x + tooltip.size().width + 0.5, "the host runs from {left} to {right}");
    }

    #[test]
    fn eleventh_03_the_tip_of_a_link_is_not_shown_over_the_menu_of_that_link() {
        use i_slint_backend_testing::ElementHandle;
        use slint::platform::Key;
        use slint::ComponentHandle;
        let v = reading(LINKS, (1200, 800));
        on_the_terms(&v);
        let tip_is_shown = |v: &View| {
            slint::platform::update_timers_and_animations();
            v.ui.window().take_snapshot().unwrap();
            ElementHandle::find_by_element_type_name(&v.ui, "Tooltip").any(|e| e.size().width > 40.)
        };
        let tips = v.ui.global::<crate::Tips>();
        assert!(tip_is_shown(&v), "the keyboard is shown where the link leads");
        press_keys(&v, &[Key::Shift.into(), Key::F10.into()]);
        assert!(menu_is_open(&v));
        shot(&v, "eleventh-menu-without-tip");
        assert!(!tip_is_shown(&v), "the tip lies over the menu");
        // The page moves under the menu and the tip is put where the link is now: still not shown.
        v.ui.invoke_mail_ring_show(false);
        assert!(!tip_is_shown(&v), "the tip came back over the menu when it was put again");
        assert_eq!(tips.get_message(), "https://shop.example.test/terms");
        // The menu goes, and the tip is back beside the link.
        press_keys(&v, &[Key::Escape.into()]);
        assert!(!menu_is_open(&v));
        assert!(tip_is_shown(&v), "the tip did not come back when the menu was closed");
        assert_eq!((tips.get_lead().as_str(), tips.get_message().as_str()), ("shop.example.test", "https://shop.example.test/terms"));
        assert_eq!(v.ui.get_mail_ring_link(), "https://shop.example.test/terms");
    }

    /// A message laid out again, as when a picture of it comes, puts the
    /// tip of the link the keyboard is on where the link now is. It took
    /// the tip from the badge of a verified sender, which is nobody's as
    /// the links of a message know owners.
    #[test]
    fn twenty_sixth_7_a_page_laid_out_again_leaves_the_tip_of_a_badge() {
        use slint::ComponentHandle;
        let v = reading(LINKS, (1200, 800));
        on_the_terms(&v);
        let tips = v.ui.global::<crate::Tips>();
        assert_eq!((tips.get_owner(), tips.get_message().as_str()), (2, "https://shop.example.test/terms"));
        // The badge beside the sender takes the tip, as the badge does it.
        tips.invoke_dismiss();
        tips.set_badge_kind(2);
        tips.set_message("Verified sender".into());
        v.ui.invoke_mail_ring_show(false);
        assert_eq!((tips.get_badge_kind(), tips.get_owner(), tips.get_message().as_str()), (2, 0, "Verified sender"), "the page laid out again took the tip of the badge");
        // A badge that is about to show its tip has said so, and shows nothing yet.
        tips.invoke_dismiss();
        tips.set_badge_kind(1);
        v.ui.invoke_mail_ring_show(false);
        assert_eq!((tips.get_badge_kind(), tips.get_owner(), tips.get_message().as_str()), (1, 0, ""), "the page laid out again took the tip a badge was about to show");
        // The keys moved to a link take the tip from anyone.
        v.ui.invoke_mail_ring_show(true);
        assert_eq!((tips.get_badge_kind(), tips.get_owner(), tips.get_message().as_str()), (0, 2, "https://shop.example.test/terms"));
        // The menu of a message is one of the things that are open over the window.
        assert!(!menu_is_open(&v));
    }

    #[test]
    fn eleventh_04_the_item_of_the_menu_the_keys_are_on_is_marked_and_told() {
        // In both themes and in both directions of the window.
        for (dark, rtl) in [(false, false), (true, false), (false, true), (true, true)] {
            menu_item_is_marked(dark, rtl);
        }
    }

    fn menu_item_is_marked(dark: bool, rtl: bool) {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        use slint::platform::Key;
        use slint::ComponentHandle;
        let v = reading(LINKS, (1200, 800));
        v.ui.set_dark(dark);
        v.ui.global::<crate::Dir>().set_rtl(rtl);
        v.ui.set_rtl(rtl);
        settled(&v);
        on_the_terms(&v);
        press_keys(&v, &[Key::Shift.into(), Key::F10.into()]);
        assert!(menu_is_open(&v));
        let labels = ["Copy link address", "Select all message text", "Copy message text"];
        // For each item: whether a screen reader is told it is the selected
        // one, the colour it is painted on, and the colour of its edge.
        let state = |v: &View| -> Vec<(Option<bool>, [u8; 3], [u8; 3])> {
            slint::platform::update_timers_and_animations();
            let shot = v.ui.window().take_snapshot().unwrap();
            labels
                .iter()
                .map(|label| {
                    let row = ElementHandle::find_by_accessible_label(&v.ui, label)
                        .find(|e| e.accessible_role() == Some(AccessibleRole::ListItem))
                        .unwrap_or_else(|| panic!("{label} is an item of the menu"));
                    let (at, size) = (row.absolute_position(), row.size());
                    assert!(size.width > 100. && size.height > 20., "{label} is {} by {}", size.width, size.height);
                    // Beside the words, where only the row is painted.
                    let (x, y) = ((at.x + size.width - 5.) as u32, (at.y + 4.) as u32);
                    let px = &shot.as_bytes()[((y * shot.width() + x) * 4) as usize..][..3];
                    // Its left edge, half way down, where the outline is straight.
                    let (x, y) = ((at.x + 1.) as u32, (at.y + size.height / 2.) as u32);
                    let edge = &shot.as_bytes()[((y * shot.width() + x) * 4) as usize..][..3];
                    (row.accessible_item_selected(), [px[0], px[1], px[2]], [edge[0], edge[1], edge[2]])
                })
                .collect()
        };
        let on = |v: &View, at: usize| {
            let rows = state(v);
            for (k, row) in rows.iter().enumerate() {
                assert_eq!(row.0, Some(k == at), "{} is told as selected: {:?}, with the keys on {}", labels[k], row.0, labels[at]);
            }
            let (other, third) = (rows[(at + 1) % 3].1, rows[(at + 2) % 3].1);
            assert_eq!(other, third, "the two items the keys are not on look alike");
            assert_ne!(rows[at].1, other, "{} is painted like the others: {:?}", labels[at], rows[at].1);
            // The fill is faint. The outline is what is seen: it stands out
            // 3 to 1 or better from the menu around the row, from the fill
            // inside it, and from the edge of a row the keys are not on.
            let outline = rows[at].2;
            for (what, colour) in [("the menu", other), ("the fill of the row", rows[at].1), ("the edge of another row", rows[(at + 1) % 3].2)] {
                let ratio = contrast(outline, colour);
                assert!(ratio >= 3., "the outline {outline:?} is {ratio:.2} to 1 against {what}, {colour:?}");
            }
        };
        // The menu opens with the keys on its first item, for all to see.
        on(&v, 0);
        shot(&v, "eleventh-menu-selection");
        for (key, at) in [(Key::DownArrow, 1), (Key::DownArrow, 2), (Key::DownArrow, 0), (Key::UpArrow, 2), (Key::Home, 0), (Key::End, 2), (Key::UpArrow, 1)] {
            press_keys(&v, &[key.into()]);
            on(&v, at);
        }
        // The menu itself is told as a list of that many items.
        let list = ElementHandle::find_by_accessible_label(&v.ui, "Message text").find(|e| e.accessible_role() == Some(AccessibleRole::List));
        assert_eq!(list.and_then(|l| l.accessible_item_count()), Some(3));
        // Enter takes the item the keys are on: the second.
        press_keys(&v, &[Key::Return.into()]);
        assert!(!menu_is_open(&v));
        assert!(v.ui.get_mail_chosen(), "Select all message text was not taken");
        assert!(OPENED.with(|o| o.borrow().is_empty()));
        // The keys are the message's again, and the keyboard is still on its link.
        press_keys(&v, &[Key::Return.into()]);
        assert_eq!(OPENED.with(|o| o.borrow().clone()), ["https://shop.example.test/terms"]);
    }

    #[test]
    fn eleventh_05_a_menu_that_is_not_on_screen_takes_no_key() {
        use slint::platform::Key;
        let v = reading(LINKS, (1200, 800));
        on_the_terms(&v);
        press_keys(&v, &[Key::Shift.into(), Key::F10.into()]);
        assert!(menu_is_open(&v));
        // Another view comes up before the menu was used: it is not on screen.
        v.ui.set_mode("Settings".into());
        assert!(!menu_is_open(&v), "the menu of a message is shown in another view");
        TEST_CLIPBOARD.with(|copied| copied.borrow_mut().clear());
        press_keys(&v, &[Key::Return.into()]);
        press_keys(&v, &[Key::DownArrow.into()]);
        press_keys(&v, &[" ".into()]);
        assert_eq!(TEST_CLIPBOARD.with(|copied| copied.borrow().clone()), "", "a menu that is not shown took a key");
        assert!(!v.ui.get_mail_chosen());
        // And it does not come back with the mail view.
        slint::platform::update_timers_and_animations();
        v.ui.set_mode("Mail".into());
        slint::platform::update_timers_and_animations();
        assert!(!menu_is_open(&v), "the menu came back with the view");
        press_keys(&v, &[Key::DownArrow.into()]);
        press_keys(&v, &[" ".into()]);
        assert_eq!(TEST_CLIPBOARD.with(|copied| copied.borrow().clone()), "");
        assert!(!v.ui.get_mail_chosen());
    }

    #[test]
    fn eleventh_06_the_tip_of_the_keyboard_and_the_tip_of_the_pointer_leave_each_other_alone() {
        use slint::platform::Key;
        use slint::ComponentHandle;
        let v = reading(LINKS, (1200, 800));
        wired(&v);
        let (origin, items) = canvas(&v);
        let plain = items.iter().find(|i| i.label.starts_with("No link")).unwrap();
        let sentence = items.iter().find(|i| i.label.starts_with("Read the terms")).unwrap();
        let on_terms = pointer(&v, origin, sentence.x + 50., sentence.y + sentence.h / 2.);
        let beside = pointer(&v, origin, sentence.x + 5., sentence.y + sentence.h / 2.);
        let tips = v.ui.global::<crate::Tips>();
        let tip = || tips.get_message().to_string();
        click(&v, pointer(&v, origin, plain.x + 20., plain.y + 10.));
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/go"));
        assert_eq!(tip(), "https://shop.example.test/go");
        // The pointer goes to another link: the tip is the pointer's now.
        moved_to(&v, on_terms);
        assert_eq!(tip(), "https://shop.example.test/terms");
        // The keyboard leaves the links. That takes its ring away, and not the pointer's tip.
        assert_eq!(keyed(&v, Key::Escape), None);
        assert_eq!(tip(), "https://shop.example.test/terms", "leaving the links took the pointer's tip away");
        // The pointer leaves its link: its own tip goes.
        moved_to(&v, beside);
        assert_eq!(tip(), "");
        // Again, and this time the pointer leaves first: the tip of the
        // link the keyboard is on is back, not gone with the pointer's.
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/go"));
        assert_eq!(tip(), "https://shop.example.test/go");
        moved_to(&v, on_terms);
        assert_eq!(tip(), "https://shop.example.test/terms");
        moved_to(&v, beside);
        assert_eq!((tips.get_lead().as_str(), tip().as_str()), ("shop.example.test", "https://shop.example.test/go"), "the pointer took the keyboard's tip with its own");
        assert_eq!(v.ui.get_mail_ring_link(), "https://shop.example.test/go");
    }

    #[test]
    fn eleventh_07_the_link_the_keyboard_is_on_stays_in_view_when_the_page_is_laid_out_again() {
        use slint::platform::Key;
        let rows: String = (1..=30)
            .map(|n| format!(r#"<tr><td style="padding:8px 0">Row number {n} with a few more words in it, so that it takes more lines in a narrow pane.</td></tr>"#))
            .collect();
        let html = format!(r#"<div style="font-size:14px;line-height:20px;padding:16px"><table>{rows}</table><p>Read <a href="https://shop.example.test/terms">the terms</a> first.</p></div>"#);
        let v = reading(&html, (1400, 600));
        wired(&v);
        let (origin, items) = canvas(&v);
        let first = items.iter().find(|i| i.label.starts_with("Row number 1 ")).unwrap();
        click(&v, pointer(&v, origin, first.x + 5., first.y + 8.));
        // The only link is far under the pane: Tab brings it into view.
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/terms"));
        settled(&v);
        let (offset, view, ring) = (crate::pictures::mail::offset(), crate::pictures::mail::view(), v.ui.get_mail_ring());
        assert!(view > 100. && offset > 100., "the pane is {view} high and scrolled by {offset}");
        assert!(ring.y >= offset && ring.y + ring.h <= offset + view, "the link is at {} in a pane from {offset} to {}", ring.y, offset + view);
        let asked = v.ui.get_mail_shift();
        // A much narrower pane: every row above the link takes more lines, and the link goes down.
        assert!(crate::pictures::mail::resize(&v.ui, 300.));
        let (offset, view, ring) = (crate::pictures::mail::offset(), crate::pictures::mail::view(), v.ui.get_mail_ring());
        assert!(ring.y > offset + view, "the link did not leave the pane: it is at {} and the pane ends at {}", ring.y, offset + view);
        // The pane is asked to follow it, by as much as brings it back.
        let to = offset + v.ui.get_mail_shift();
        assert!(v.ui.get_mail_shift() > asked + 100., "the pane was not asked to scroll: {} then {}", asked, v.ui.get_mail_shift());
        assert!(ring.y >= to && ring.y + ring.h <= to + view, "the link is at {} and the pane will be from {to} to {}", ring.y, to + view);
    }

    #[test]
    fn eleventh_08_the_keyboard_stays_on_its_link_when_a_picture_becomes_a_link_before_it() {
        use slint::platform::Key;
        // Two links of words and a picture between them lead to one address.
        let html = r#"<div style="font-size:14px;line-height:20px;padding:16px"><table><tr><td><a href="https://shop.example.test/offer">First offer</a></td></tr></table><a href="https://shop.example.test/offer"><img src="https://img.example.test/mid.png" alt=""></a><table><tr><td><a href="https://shop.example.test/offer">Second offer</a></td></tr><tr><td>No link in this line.</td></tr></table></div>"#;
        let mut v = reading(html, (1200, 800));
        wired(&v);
        let job = v.picture_job.take().unwrap();
        let (origin, items) = canvas(&v);
        let plain = items.iter().find(|i| i.label.starts_with("No link")).unwrap();
        click(&v, pointer(&v, origin, plain.x + 20., plain.y + 10.));
        // The ring is on the item of the page that says this.
        let on = |v: &View, find: &dyn Fn(&crate::MailItem) -> bool| {
            let (_, items) = canvas(v);
            let item = items.iter().find(|i| find(*i)).expect("it is on the page");
            let ring = v.ui.get_mail_ring();
            let (x, y) = (ring.x + ring.w / 2., ring.y + ring.h / 2.);
            v.ui.get_mail_ring_doc() > 0 && x > item.x && x < item.x + item.w && y > item.y && y < item.y + item.h
        };
        let second = |i: &crate::MailItem| (i.kind == 1 || i.kind == 2) && i.label == "Second offer";
        // The picture is blocked and in an anchor of its own: the host it
        // leads to stands in for it, between the two links of words.
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/offer"));
        assert!(on(&v, &|i| (i.kind == 1 || i.kind == 2) && i.label == "First offer"));
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/offer"));
        assert!(on(&v, &|i| i.kind == 7 && i.label == "shop.example.test"), "the second Tab is on the words that stand in for the picture");
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/offer"));
        assert!(on(&v, &second), "the third Tab is on the second link");
        // The picture arrives, and is a link between the two.
        crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (200, 100));
        assert_eq!(v.ui.get_mail_ring_link(), "https://shop.example.test/offer");
        assert!(on(&v, &second), "the keyboard went to another link to the same address");
        // Shift+Tab goes back to the picture, and once more to the first link.
        assert_eq!(keyed(&v, Key::Backtab).as_deref(), Some("https://shop.example.test/offer"));
        assert!(on(&v, &|i| i.kind == 3), "the picture is the stop before it");
        keyed(&v, Key::Backtab);
        assert!(on(&v, &|i| (i.kind == 1 || i.kind == 2) && i.label == "First offer"));
    }

    #[test]
    fn eleventh_10_a_blocked_linked_picture_that_says_no_size_is_reached_with_the_keyboard() {
        use slint::platform::Key;
        let html = r#"<div style="font-size:14px;line-height:20px;padding:16px"><table><tr><td>Hello there</td></tr></table><a href="https://x.test/go"><img src="https://img.example.test/sale.png" alt="Spring sale"></a></div>"#;
        let v = reading(html, (1200, 800));
        wired(&v);
        assert!(v.ui.get_blocked_pictures());
        let (origin, items) = canvas(&v);
        // Its words stand in for it, in the colour of a link.
        let stand = items.iter().find(|i| i.kind == 7).expect("words stand in for the picture");
        assert_eq!((stand.label.as_str(), stand.link.as_str()), ("Spring sale", "https://x.test/go"));
        assert!(stand.w > 40. && stand.w < 200. && stand.h >= 14., "{} by {}", stand.w, stand.h);
        shot(&v, "eleventh-linked-picture-blocked");
        let hello = items.iter().find(|i| i.label.starts_with("Hello")).unwrap();
        click(&v, pointer(&v, origin, hello.x + 5., hello.y + hello.h / 2.));
        // Tab stops at it, and the ring is around it.
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://x.test/go"));
        let ring = v.ui.get_mail_ring();
        assert!((ring.x - stand.x).abs() < 0.5 && (ring.y - stand.y).abs() < 0.5 && (ring.w - stand.w).abs() < 0.5, "the ring is at {}, {} and the words at {}, {}", ring.x, ring.y, stand.x, stand.y);
        // Enter follows the link, and so does a click on the words.
        press_keys(&v, &[Key::Return.into()]);
        assert_eq!(OPENED.with(|o| o.borrow().clone()), ["https://x.test/go"]);
        click(&v, pointer(&v, origin, stand.x + stand.w / 2., stand.y + stand.h / 2.));
        assert_eq!(OPENED.with(|o| o.borrow().len()), 2, "a click on the words opened {:?}", OPENED.with(|o| o.borrow().clone()));
    }

    // Twelfth review.

    /// How far two colours are apart, as WCAG counts it: 1 to 21.
    fn contrast(a: [u8; 3], b: [u8; 3]) -> f32 {
        let light = |c: [u8; 3]| {
            let part = |v: u8| {
                let v = f32::from(v) / 255.;
                if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
            };
            0.2126 * part(c[0]) + 0.7152 * part(c[1]) + 0.0722 * part(c[2])
        };
        let (a, b) = (light(a), light(b));
        (a.max(b) + 0.05) / (a.min(b) + 0.05)
    }

    #[test]
    fn twelfth_01_a_blocked_picture_that_names_another_site_than_its_link_is_warned_of() {
        use crate::pictures::{BlockReason, Decision};
        // No words in the link: the picture says where it claims to lead.
        let html = r#"<div style="font-size:14px;padding:16px"><table><tr><td>Hello there</td></tr></table><a href="https://login.evil-example.test/x"><img src="https://cdn.x.test/hero.png" alt="https://www.bank-example.test/signin"></a></div>"#;
        let mut v = reading(html, (1200, 800));
        let job = v.picture_job.take().unwrap();
        let (decision, link) = crate::pictures::decide_pictures_with_link(&job.policy, |_, _| false);
        assert_eq!(decision, Decision::Block(BlockReason::LinkDomainMismatch), "what the picture says is not checked against where the link leads");
        crate::pictures::set_picture_reason(&v.ui, Some(BlockReason::LinkDomainMismatch), link);
        let warning = v.ui.get_picture_warning();
        assert_eq!(warning.kind, "link");
        assert!(warning.shown.contains("bank-example.test") && warning.target.contains("evil-example.test"), "{:?} and {:?}", warning.shown, warning.target);
        // And the page shows those words as the link, which is why it is warned of.
        let (_, items) = canvas(&v);
        let stand = items.iter().find(|i| i.kind == 7).expect("words stand in for the picture");
        assert_eq!((stand.label.as_str(), stand.link.as_str()), ("https://www.bank-example.test/signin", "https://login.evil-example.test/x"));
    }

    #[test]
    fn twelfth_02_the_menu_of_a_link_scrolled_out_of_the_pane_opens_inside_the_window() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        use slint::platform::{Key, WindowEvent};
        use slint::ComponentHandle;
        let rows: String = (1..=40).map(|n| format!(r#"<tr><td style="padding:8px 0">Row number {n}</td></tr>"#)).collect();
        let html = format!(r#"<div style="font-size:14px;line-height:20px;padding:16px"><p>Read <a href="https://shop.example.test/terms">the terms</a> first.</p><table>{rows}</table></div>"#);
        let v = reading(&html, (1200, 700));
        wired(&v);
        let (origin, items) = canvas(&v);
        let run = items.iter().find(|i| i.label.starts_with("Read")).unwrap();
        click(&v, pointer(&v, origin, run.x + 1., run.y + run.h / 2.));
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/terms"));
        settled(&v);
        // The reader scrolls on: the link is far above the pane.
        let position = slint::LogicalPosition::new(900., 400.);
        for _ in 0..6 {
            v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -120. });
        }
        settled(&v);
        let (offset, ring) = (crate::pictures::mail::offset(), v.ui.get_mail_ring());
        assert!(ring.y + ring.h < offset - 100., "the link at {} is not far above the pane, which starts at {offset}", ring.y);
        assert_eq!(v.ui.get_mail_ring_link(), "https://shop.example.test/terms");
        // Shift+F10: the pane brings the link back, and the menu is in the window.
        press_keys(&v, &[Key::Shift.into(), Key::F10.into()]);
        assert!(menu_is_open(&v));
        settled(&v);
        // Asked and not yet done, or done: either way the pane ends on the link.
        let (now, view, ring) = (crate::pictures::mail::offset() + v.ui.get_mail_shift(), crate::pictures::mail::view(), v.ui.get_mail_ring());
        assert!(now < offset - 100., "the pane was not scrolled back: it started at {offset} and starts at {now}");
        assert!(ring.y >= now && ring.y + ring.h <= now + view, "the link is at {} in a pane from {now} to {}", ring.y, now + view);
        let height = v.ui.window().size().height as f32;
        let rows: Vec<ElementHandle> = ["Copy link address", "Select all message text", "Copy message text"]
            .iter()
            .map(|label| {
                ElementHandle::find_by_accessible_label(&v.ui, label)
                    .find(|e| e.accessible_role() == Some(AccessibleRole::ListItem))
                    .unwrap_or_else(|| panic!("{label} is an item of the menu"))
            })
            .collect();
        for row in &rows {
            let (top, bottom) = (row.absolute_position().y, row.absolute_position().y + row.size().height);
            assert!(top >= 6. && bottom <= height - 6. && row.size().height > 20., "an item of the menu runs from {top} to {bottom} in a window {height} high");
        }
        shot(&v, "twelfth-menu-in-window");
        // Once the pane has moved, the link is in it again.
        press_keys(&v, &[Key::Escape.into()]);
        settled(&v);
        let (offset, view, ring) = (crate::pictures::mail::offset(), crate::pictures::mail::view(), v.ui.get_mail_ring());
        assert!(ring.y >= offset && ring.y + ring.h <= offset + view, "the link is at {} and the pane runs from {offset} to {}", ring.y, offset + view);
    }

    /// Two links to one address, and one to another.
    const TWINS: &str = r#"<table><tr><td style="padding:12px 0;font-size:14px;line-height:20px">First <a href="https://shop.example.test/offer">the offer</a> here.</td></tr><tr><td style="padding:12px 0;font-size:14px;line-height:20px">Again <a href="https://shop.example.test/offer">the same offer</a> there.</td></tr><tr><td style="padding:12px 0;font-size:14px;line-height:20px">And <a href="https://other.example.test/terms">the terms</a> too.</td></tr><tr><td style="padding:12px 0;font-size:14px;line-height:20px">No link in this line.</td></tr></table>"#;

    #[test]
    fn twelfth_04_a_tip_is_taken_away_by_whose_it_is_and_not_by_what_it_says() {
        use i_slint_backend_testing::ElementHandle;
        use slint::platform::Key;
        use slint::ComponentHandle;
        let v = reading(TWINS, (1200, 800));
        wired(&v);
        let (origin, items) = canvas(&v);
        let plain = items.iter().find(|i| i.label.starts_with("No link")).unwrap();
        // The middle of each link, from the buttons a screen reader is told of.
        let links: Vec<&crate::MailItem> = items.iter().filter(|i| i.kind == 6).collect();
        assert_eq!(links.iter().map(|i| i.label.as_str()).collect::<Vec<_>>(), ["the offer", "the same offer", "the terms"]);
        let middle = |i: &crate::MailItem| pointer(&v, origin, i.x + i.w / 2., i.y + i.h / 2.);
        let (same, terms) = (middle(links[1]), middle(links[2]));
        let beside = pointer(&v, origin, plain.x + 20., plain.y + 10.);
        let tips = v.ui.global::<crate::Tips>();
        let across = v.ui.window().size().width as f32 / v.ui.window().scale_factor();
        // Whose the tip is, by where it is on screen: under the pointer (1)
        // or under the link the keyboard is on (2). And what it says.
        let tip = |pointer: slint::LogicalPosition| -> (i32, String) {
            let message = tips.get_message().to_string();
            if message.is_empty() {
                return (0, message);
            }
            let shown = ElementHandle::find_by_element_type_name(&v.ui, "Tooltip").find(|e| e.size().width > 40.).expect("the tip is shown");
            let (at, size) = (shown.absolute_position(), shown.size());
            let placed = |center: f32, bottom: f32| {
                (at.x - (center - size.width / 2.).clamp(4., across - size.width - 4.)).abs() < 2. && (at.y - (bottom + 6.)).abs() < 2.
            };
            let ring = v.ui.get_mail_ring();
            let by_pointer = placed(pointer.x, pointer.y + 20.);
            let by_ring = v.ui.get_mail_ring_doc() > 0 && placed(origin.x + ring.x + ring.w / 2., origin.y + ring.y + ring.h + 2.);
            let whose = match (by_pointer, by_ring) {
                (true, false) => 1,
                (false, true) => 2,
                _ => panic!("the tip {message:?} is at {at:?}, {size:?}: by the pointer {by_pointer}, by the ring {by_ring}"),
            };
            (whose, message)
        };
        click(&v, beside);
        // The keyboard is on the first link, and the pointer on the other link to the same address.
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/offer"));
        assert_eq!(tip(beside), (2, "https://shop.example.test/offer".to_owned()));
        moved_to(&v, same);
        assert_eq!(tip(same), (1, "https://shop.example.test/offer".to_owned()), "the tip says the same and is the pointer's now");
        // Escape leaves the links. The tip says what the ring's said, and is not the ring's.
        assert_eq!(keyed(&v, Key::Escape), None);
        assert_eq!(tip(same), (1, "https://shop.example.test/offer".to_owned()), "leaving the links took away the pointer's tip");
        moved_to(&v, beside);
        assert_eq!(tip(beside), (0, String::new()));
        // The keyboard on the first link again, and the pointer on the link to another address.
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/offer"));
        moved_to(&v, terms);
        assert_eq!(tip(terms), (1, "https://other.example.test/terms".to_owned()));
        // The page is laid out again under both. The ring is put again, and the pointer's tip stays:
        // at once, and when what was put off has been done and a frame drawn.
        assert!(crate::pictures::mail::resize(&v.ui, 520.));
        assert_eq!(tip(terms), (1, "https://other.example.test/terms".to_owned()), "laying the page out again put the ring's tip over the pointer's");
        settled(&v);
        let (_, again) = canvas(&v);
        let under = again.iter().find(|i| i.kind == 6 && i.label == "the terms").expect("the link is on the new page");
        assert!((under.x - links[2].x).abs() < 1. && (under.y - links[2].y).abs() < 1., "the link moved from under the pointer, and the test tests nothing");
        assert_eq!(tip(terms), (1, "https://other.example.test/terms".to_owned()), "the new page took the pointer's tip away, though the pointer is still on the link");
        // The pointer's tip goes, and the ring's is back.
        moved_to(&v, beside);
        assert_eq!(tip(beside), (2, "https://shop.example.test/offer".to_owned()));
        // A Tab is the keyboard's own move: its tip takes the place of the pointer's.
        moved_to(&v, same);
        assert_eq!(tip(same).0, 1);
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/offer"));
        assert_eq!(tip(same), (2, "https://shop.example.test/offer".to_owned()));
        // The inverse: the keyboard's tip is up and the pointer rests on a link. The page is laid
        // out again under both, and the tip stays the keyboard's: at once, and when all is settled.
        assert!(crate::pictures::mail::resize(&v.ui, 600.));
        assert_ne!(tips.get_owner(), 1, "laying the page out again gave the keyboard's tip to the pointer");
        settled(&v);
        let (_, again) = canvas(&v);
        let under = again.iter().find(|i| i.kind == 6 && i.label == "the same offer").expect("the link is on the new page");
        assert!((under.x - links[1].x).abs() < 1. && (under.y - links[1].y).abs() < 1., "the link moved from under the pointer, and the test tests nothing");
        assert_eq!(tip(same), (2, "https://shop.example.test/offer".to_owned()), "the new page gave the keyboard's tip to the pointer, which had not moved");
        // The pointer moves: that is its own doing, and the tip is its own again.
        moved_to(&v, terms);
        assert_eq!(tip(terms), (1, "https://other.example.test/terms".to_owned()));
    }

    #[test]
    fn twelfth_06_block_pictures_ends_the_more_menu_for_the_keys_and_for_typing() {
        use i_slint_backend_testing::ElementHandle;
        use slint::platform::{update_timers_and_animations, Key, WindowEvent};
        use slint::ComponentHandle;
        for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let v = View::new(false, &[("a", message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
            let ui = &v.ui;
            let last = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
            let cmd = last.clone();
            ui.on_cmd(move |name| *cmd.borrow_mut() = name.to_string());
            ui.set_trusted_pictures(true);
            // The words of the window follow the language, as in the app.
            crate::i18n::apply_ui_lang(ui);
            ui.show().unwrap();
            ui.window().set_size(slint::PhysicalSize::new(1200, 810));
            ui.invoke_open_menu("More".into(), 10.);
            update_timers_and_animations();
            // The rows of a menu are made when it is first drawn or keyed.
            ui.window().take_snapshot().unwrap();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Home.into() });
            update_timers_and_animations();
            let command = ui.get_picture_menu_command();
            assert_eq!(command, "Block pictures");
            let flyout = ui.get_flyout().row_count();
            // It is a row of the menu, after those of the flyout.
            assert_eq!(ElementHandle::find_by_element_type_name(ui, "MenuRow").count(), flyout + 1);
            update_timers_and_animations();
            let caption = ui.invoke_caption(command);
            if lang == crate::i18n::Lang::En {
                assert_eq!(caption, "Block pictures from this sender");
            } else {
                assert!(!caption.is_empty() && !caption.is_ascii(), "the caption is not translated: {caption:?}");
            }
            // Typing what it says goes to it, in the language it is shown in.
            let typed = crate::bidi::strip_bidi_controls(&caption).to_lowercase();
            assert_eq!(ui.invoke_menu_search(typed.as_str().into(), -1, false), flyout as i32, "typing {typed:?} does not find the last row");
            // End goes to it and Enter takes it.
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::End.into() });
            assert_eq!(ui.get_menu_index(), flyout as i32);
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Return.into() });
            assert_eq!(*last.borrow(), "Block pictures");
            assert_eq!(ui.get_flyout().row_count(), 0);
            ui.hide().unwrap();
        }
    }

    #[test]
    fn twelfth_09_the_tip_of_the_pointer_does_not_come_back_after_the_menu_it_opened() {
        use slint::platform::{Key, PointerEventButton, WindowEvent};
        use slint::ComponentHandle;
        let v = reading(TWINS, (1200, 800));
        wired(&v);
        let (origin, items) = canvas(&v);
        let link = items.iter().find(|i| i.kind == 6 && i.label == "the terms").unwrap();
        let position = pointer(&v, origin, link.x + link.w / 2., link.y + link.h / 2.);
        let tips = v.ui.global::<crate::Tips>();
        moved_to(&v, position);
        assert_eq!(tips.get_message(), "https://other.example.test/terms");
        // The right button opens the menu where the pointer is.
        let button = PointerEventButton::Right;
        v.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        v.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        assert!(menu_is_open(&v));
        assert_eq!((tips.get_owner(), tips.get_message().as_str()), (0, ""), "the tip is kept under the menu");
        // The menu goes, and no tip is back for a pointer that has not moved.
        slint::platform::update_timers_and_animations();
        press_keys(&v, &[Key::Escape.into()]);
        assert!(!menu_is_open(&v));
        slint::platform::update_timers_and_animations();
        v.ui.window().take_snapshot().unwrap();
        assert_eq!(tips.get_message(), "", "a tip came back when the menu closed");
        // The keyboard on one link, and the right button on another: the
        // menu is the pointer's, and when it goes the pointer's tip is not back.
        let plain = items.iter().find(|i| i.label.starts_with("No link")).unwrap();
        let beside = pointer(&v, origin, plain.x + 20., plain.y + 10.);
        click(&v, beside);
        moved_to(&v, beside);
        assert_eq!(keyed(&v, Key::Tab).as_deref(), Some("https://shop.example.test/offer"));
        assert_eq!(tips.get_message(), "https://shop.example.test/offer");
        moved_to(&v, position);
        assert_eq!(tips.get_message(), "https://other.example.test/terms");
        v.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        v.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        assert!(menu_is_open(&v));
        slint::platform::update_timers_and_animations();
        v.ui.window().take_snapshot().unwrap();
        assert_ne!(tips.get_message(), "https://other.example.test/terms", "the pointer's tip is over its own menu");
        press_keys(&v, &[Key::Escape.into()]);
        assert!(!menu_is_open(&v));
        slint::platform::update_timers_and_animations();
        v.ui.window().take_snapshot().unwrap();
        assert_ne!(tips.get_message(), "https://other.example.test/terms", "the pointer's tip came back when its menu closed");
    }

    /// A pointer that rests where nothing is, with no tip up, and a new
    /// page that brings a link under it: what is under the pointer is
    /// asked again, and the link's tip is put.
    #[test]
    fn sixteenth_09_a_new_page_under_a_resting_pointer_is_asked_what_is_under_it() {
        use i_slint_backend_testing::ElementHandle;
        use slint::ComponentHandle;
        // The link is in the middle of the page, wherever that is at the width of the page.
        let html = r#"<table width="100%"><tr><td align="center" style="padding:12px 0;font-size:14px;line-height:20px">Read <a href="https://other.example.test/terms">the terms</a> now.</td></tr><tr><td style="padding:12px 0;font-size:14px;line-height:20px">No link in this line.</td></tr></table>"#;
        let v = reading(html, (1200, 800));
        wired(&v);
        let wide = ElementHandle::find_by_element_type_name(&v.ui, "MailCanvas").next().unwrap().size().width;
        let place = |v: &View| {
            let (origin, items) = canvas(v);
            let link = items.iter().find(|i| i.kind == 6 && i.label == "the terms").expect("the link is on the page");
            (origin, link.x, link.y, link.w, link.h)
        };
        // Where the link is on a narrow page, and on the page as it is now.
        assert!(crate::pictures::mail::resize(&v.ui, 300.));
        settled(&v);
        let (_, x, y, w, h) = place(&v);
        assert!(crate::pictures::mail::resize(&v.ui, wide));
        settled(&v);
        let (origin, now, ..) = place(&v);
        assert!(now > x + w + 20., "the link is at {now} on the wide page and at {x} on the narrow one: too near, and the test tests nothing");
        // The pointer rests where the link will be. Nothing is there now, and no tip is up.
        let position = pointer(&v, origin, x + w / 2., y + h / 2.);
        let tips = v.ui.global::<crate::Tips>();
        moved_to(&v, position);
        settled(&v);
        assert_eq!((tips.get_owner(), tips.get_message().as_str()), (0, ""));
        // The narrow page comes under it. The pointer has not moved.
        assert!(crate::pictures::mail::resize(&v.ui, 300.));
        settled(&v);
        let (_, again, ..) = place(&v);
        assert!((again - x).abs() < 1., "the link is at {again} and was at {x}");
        assert_eq!((tips.get_owner(), tips.get_message().as_str()), (1, "https://other.example.test/terms"), "the new page was not asked what is under the pointer");
    }

    /// The reader lays the message out once, and hands the check the links
    /// of that layout with the copy that has the pictures. The first frame
    /// already says what the check found.
    #[test]
    fn thirteenth_07_the_reader_hands_the_check_the_page_it_laid_out() {
        use crate::pictures::{BlockReason, Decision, PageLinks};
        // The plain copy has no picture in it. Only the picture copy says what the picture claims.
        let mut mail = message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", "");
        let plain = r#"<table><tr><td>Hello there</td></tr></table><a href="https://login.evil-example.test/x"></a>"#;
        let pictures = r#"<table><tr><td>Hello there</td></tr></table><a href="https://login.evil-example.test/x"><img src="https://cdn.x.test/hero.png" alt="https://www.bank-example.test/signin"></a>"#;
        mail["html"] = json!(plain);
        mail["pictureHtml"] = json!(pictures);
        let mut v = View::new(false, &[("a", mail)]);
        // Before the worker has answered: the bar is the reader's own finding.
        assert!(v.ui.get_blocked_pictures(), "the first frame shows no bar");
        assert_eq!(v.ui.get_picture_block_reason(), "suspicious", "the first frame does not warn of the link");
        let job = v.picture_job.take().expect("the message reaches the picture worker");
        assert!(!job.policy.html.contains("<img") && !job.policy.html.contains("bank-example"), "{}", job.policy.html);
        assert!(job.policy.picture_html.contains("bank-example"), "the reader did not hand the picture copy to the check");
        assert!(matches!(job.policy.page, PageLinks::Laid(_)), "the reader did not hand the links of its layout to the check: {:?}", job.policy.page);
        let warned = Decision::Block(BlockReason::LinkDomainMismatch);
        assert_eq!(crate::pictures::decide_pictures_with_link(&job.policy, |_, _| false).0, warned);
        // The links judged are those of that layout: the copy is not read for them again.
        let mut kept = job.policy.clone();
        kept.picture_html = plain.to_owned();
        assert_eq!(crate::pictures::decide_pictures_with_link(&kept, |_, _| false).0, warned, "the page was parsed again for its links");
        // With neither the layout nor the copy, the same message says nothing against itself.
        let mut blind = kept.clone();
        blind.page = PageLinks::Unread;
        assert_ne!(crate::pictures::decide_pictures_with_link(&blind, |_, _| false).0, warned);
    }

    // Fourteenth review.

    /// A link that says one site and leads to another, under a picture.
    const SPOOF: &str = r#"<div style="font-family:Arial;font-size:16px;line-height:22px;padding:16px"><p>Studio news</p><img width="360" height="180" style="display:block" src="https://img.example.test/hero.png"><table><tr><td style="padding:8px 0"><a href="https://login.accounts.evil-example.test/x">https://signin.accounts.bank-example.test/</a></td></tr>ROWS</table></div>"#;
    const SHOWN: &str = "signin.accounts.bank-example.test";
    const TARGET: &str = "login.accounts.evil-example.test";

    /// A bar over the message, found by what it tells a screen reader, and
    /// the buttons on it from left to right.
    fn bar_saying(v: &View, says: &str) -> (i_slint_backend_testing::ElementHandle, Vec<i_slint_backend_testing::ElementHandle>) {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        settled(v);
        // The words inside the bar say the same: the bar is the wider of the two.
        let bar = ElementHandle::find_by_accessible_label(&v.ui, says)
            .filter(|e| e.accessible_role() == Some(AccessibleRole::Text))
            .max_by(|a, b| a.size().width.total_cmp(&b.size().width))
            .unwrap_or_else(|| panic!("no bar says {says:?}"));
        let (at, size) = (bar.absolute_position(), bar.size());
        let mut links: Vec<ElementHandle> = ElementHandle::find_by_element_type_name(&v.ui, "InfoLink")
            .filter(|e| {
                let (p, s) = (e.absolute_position(), e.size());
                s.width > 1. && p.y >= at.y - 0.5 && p.y + s.height <= at.y + size.height + 0.5 && p.x >= at.x - 0.5 && p.x + s.width <= at.x + size.width + 0.5
            })
            .collect();
        links.sort_by(|a, b| a.absolute_position().x.total_cmp(&b.absolute_position().x));
        (bar, links)
    }

    /// The window in a theme, a direction and the language that goes with it.
    fn dressed(v: &View, dark: bool, rtl: bool) {
        use slint::ComponentHandle;
        crate::i18n::apply_ui_lang(&v.ui);
        v.ui.set_dark(dark);
        v.ui.global::<crate::Dir>().set_rtl(rtl);
        v.ui.set_rtl(rtl);
        settled(v);
    }

    /// The warning of a link though the sender's pictures are blocked, as
    /// the store, the verdict and the window make it: the bar is found by
    /// what it says, and measured where it is drawn.
    #[test]
    fn fourteenth_09_the_bar_that_warns_of_a_link_holds_its_words_and_its_buttons_apart() {
        for (dark, rtl) in [(false, false), (true, false), (false, true), (true, true)] {
            warning_bar_holds(1200, dark, rtl);
        }
    }

    /// The same in a window as narrow as it gets, and a little wider: the
    /// pane has no room for the words beside the buttons, and the buttons
    /// go under the words, whole.
    #[test]
    fn fifteenth_04_a_narrow_pane_puts_the_buttons_of_a_bar_under_its_words() {
        for rtl in [false, true] {
            // How wide each button is where there is room for everything.
            let whole = warning_bar_holds(1200, false, rtl);
            for width in [870, 960, 1050] {
                let narrow = warning_bar_holds(width, false, rtl);
                for ((label, least), (_, has)) in whole.iter().zip(&narrow) {
                    assert!(*has >= least - 1., "{width} wide, right to left {rtl}: {label:?} is cut to {has} of {least}");
                }
            }
        }
    }

    /// Returns its buttons, by what they say, and how wide each is.
    fn warning_bar_holds(width: u32, dark: bool, rtl: bool) -> Vec<(String, f32)> {
        use crate::pictures::{BlockReason, Decision, WarningDetail};
        use slint::ComponentHandle;
        let html = SPOOF.replace("ROWS", "");
        {
            let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let mut v = reading(&html, (width, 800));
            dressed(&v, dark, rtl);
            let job = v.picture_job.take().unwrap();
            assert!(!job.sender.is_empty());
            // From a stranger the message is warned of.
            let (decision, detail) = crate::pictures::render_judged_fixture(&mut v.w, &v.ui, &v.store, &job);
            assert_eq!(decision, Decision::Block(BlockReason::LinkDomainMismatch));
            assert!(matches!(detail, Some(WarningDetail::Link(_))), "{detail:?}");
            // The reader blocks the pictures of this sender. The store says so, and the verdict keeps both.
            v.store.picture_permission("a", &job.sender, Some(false)).unwrap();
            let (decision, detail) = crate::pictures::render_judged_fixture(&mut v.w, &v.ui, &v.store, &job);
            assert_eq!(decision, Decision::Block(BlockReason::PictureBlocked), "the block is kept");
            assert!(matches!(detail, Some(WarningDetail::Link(_))), "the link is not warned of: {detail:?}");
            assert_eq!(v.ui.get_picture_block_reason(), "picture-blocked");
            let said = v.ui.get_blocked_picture_message().to_string();
            assert!(said.contains(SHOWN) && said.contains(TARGET), "{said:?}");
            if rtl {
                assert!(!said.starts_with("Pictures"), "the bar is not translated: {said:?}");
            } else {
                assert!(said.starts_with("Pictures from this sender are blocked. A link shows "), "{said:?}");
            }
            let what = format!("{width} wide, dark {dark}, right to left {rtl}");
            let (bar, links) = bar_saying(&v, &said);
            let (at, size) = (bar.absolute_position(), bar.size());
            // It says more than one line holds here, and grows to hold it.
            assert!(size.height > 33., "{what}: the bar is {} high for {said:?} in {} of width", size.height, size.width);
            assert!((v.ui.get_picture_bar_height() - size.height).abs() < 0.5, "{what}: the window knows the bar as {} high and it is {}", v.ui.get_picture_bar_height(), size.height);
            // Both buttons are on it, whole, apart from each other, and at its far edge.
            assert_eq!(links.len(), 2, "{what}: {} buttons are on the bar", links.len());
            let edges: Vec<(f32, f32)> = links.iter().map(|l| (l.absolute_position().x, l.absolute_position().x + l.size().width)).collect();
            assert!(edges.iter().all(|(from, to)| to - from > 40.), "{what}: {edges:?}");
            // Side by side, or one over the other when the bar is too narrow for both.
            let tops: Vec<f32> = links.iter().map(|l| l.absolute_position().y).collect();
            let apart = (edges[1].0 - edges[0].1).max((tops[1] - tops[0]).abs() - links[0].size().height);
            assert!(apart >= 3., "{what}: the buttons are {apart} apart, at {edges:?} and {tops:?}");
            let (first, last) = (edges.iter().map(|e| e.0).fold(f32::MAX, f32::min), edges.iter().map(|e| e.1).fold(f32::MIN, f32::max));
            if rtl {
                assert!((first - (at.x + 8.)).abs() < 1.5, "{what}: the buttons start at {first} on a bar from {}", at.x);
            } else {
                assert!((last - (at.x + size.width - 8.)).abs() < 1.5, "{what}: the buttons end at {last} on a bar to {}", at.x + size.width);
            }
            let labels: Vec<String> = links.iter().map(|l| l.accessible_label().unwrap_or_default().to_string()).collect();
            // Each button says what it does, in this language, in the order they are read:
            // down the bar, and across it from where a line starts.
            let mut read: Vec<(f32, f32, &String)> = links.iter().zip(&labels).map(|(l, label)| (l.absolute_position().y.round(), l.absolute_position().x, label)).collect();
            read.sort_by(|a, b| a.0.total_cmp(&b.0).then(if rtl { b.1.total_cmp(&a.1) } else { a.1.total_cmp(&b.1) }));
            let sender = v.ui.get_picture_sender();
            assert!(!sender.is_empty());
            let hints = [crate::i18n::tr("Download pictures for this message").to_owned(), crate::i18n::tr1("Always allow pictures from {}", &sender)];
            assert_eq!(read.iter().map(|r| r.2.as_str()).collect::<Vec<_>>(), hints.iter().map(String::as_str).collect::<Vec<_>>(), "{what}");
            // And in the order a screen reader goes through them, which is the order
            // they stand in the window's tree of elements, whatever side they are drawn on.
            let gone: Vec<String> = i_slint_backend_testing::ElementHandle::find_by_element_type_name(&v.ui, "InfoLink")
                .filter(|e| {
                    let (p, s) = (e.absolute_position(), e.size());
                    s.width > 1. && p.y >= at.y - 0.5 && p.y + s.height <= at.y + size.height + 0.5 && p.x >= at.x - 0.5 && p.x + s.width <= at.x + size.width + 0.5
                })
                .map(|e| e.accessible_label().unwrap_or_default().to_string())
                .collect();
            assert_eq!(gone, hints, "{what}: the order the buttons are gone through");
            assert!(hints[1].contains(sender.as_str()), "{what}: {hints:?}");
            if rtl {
                assert!(hints.iter().all(|h| !h.starts_with("Download") && !h.starts_with("Always")), "{what}: the hints are not translated: {hints:?}");
            } else {
                assert_eq!(hints, ["Download pictures for this message".to_owned(), format!("Always allow pictures from {sender}")]);
            }
            // The words are beside the buttons and not under them.
            let words = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&v.ui, &said)
                .filter(|e| e.size().width > 1. && e.size().width < size.width - 1.)
                .min_by(|a, b| a.size().width.total_cmp(&b.size().width))
                .unwrap_or_else(|| panic!("{what}: the words of the bar are not found"));
            let (from, to) = (words.absolute_position().x, words.absolute_position().x + words.size().width);
            // They have room to be read in: most of the bar when the buttons are under them.
            assert!(to - from > 140., "{what}: the words have {} of width in a bar {} wide", to - from, size.width);
            let under = links.iter().all(|l| l.absolute_position().y >= words.absolute_position().y + words.size().height - 0.5);
            assert!(under || to <= edges[0].0 - 3. || from >= edges[1].1 + 3., "{what}: the words run from {from} to {to} and the buttons are at {edges:?}");
            if under {
                assert!(to - from > size.width - 60., "{what}: the buttons are under the words, which have only {} of {}", to - from, size.width);
            }
            // And they can be read on the bar, in this theme.
            slint::platform::update_timers_and_animations();
            let frame = v.ui.window().take_snapshot().unwrap();
            let pixel = |x: f32, y: f32| {
                let px = &frame.as_bytes()[((y as u32 * frame.width() + x as u32) * 4) as usize..][..3];
                [px[0], px[1], px[2]]
            };
            // Above the words, inside its edge, only the bar is painted.
            let ground = pixel((from + to) / 2., at.y + 2.);
            let mut best = 1f32;
            let (mut y, bottom) = (at.y + 3., words.absolute_position().y + words.size().height - 3.);
            while y < bottom {
                let mut x = from;
                while x < to {
                    best = best.max(contrast(pixel(x, y), ground));
                    x += 1.;
                }
                y += 1.;
            }
            // Thin letters are never painted at their full colour: 3 to 1 at the least is asked of the darkest of them.
            assert!(best >= 3., "{what}: the words are {best:.2} to 1 against the bar, {ground:?}");
            shot(&v, &format!("fourteenth-bar-{width}-{}-{}", if dark { "dark" } else { "light" }, if rtl { "rtl" } else { "ltr" }));
            // Without the warning the same bar says one line, and the window knows it.
            crate::pictures::set_picture_reason(&v.ui, Some(BlockReason::PictureBlocked), None);
            let plain = v.ui.get_blocked_picture_message().to_string();
            assert!(!plain.contains("evil-example") && plain.chars().count() + 30 < said.chars().count(), "{plain:?}");
            let (bar, _) = bar_saying(&v, &plain);
            assert!((v.ui.get_picture_bar_height() - bar.size().height).abs() < 0.5 && bar.size().height < size.height - 5., "{what}: {} and {}", bar.size().height, v.ui.get_picture_bar_height());
            if width == 1200 {
                assert!((bar.size().height - 30.).abs() < 0.5, "{what}: {}", bar.size().height);
            }
            v.ui.hide().unwrap();
            let mut widths: Vec<(String, f32)> = labels.into_iter().zip(edges.iter().map(|(from, to)| to - from)).collect();
            widths.sort_by(|a, b| a.0.cmp(&b.0));
            widths
        }
    }

    /// A warning of several lines takes more room than a bar of one. When
    /// the pictures are allowed the room it leaves is as high as it was,
    /// and what the pane gives back out of sight is as much.
    #[test]
    fn fourteenth_03_a_warning_of_several_lines_leaves_and_gives_back_the_room_it_took() {
        room_of_a_wrapped_warning(0);
    }

    /// The pictures are allowed and cannot be fetched: the bar that offers
    /// to try again stands in the room the warning left, and nothing moves.
    #[test]
    fn fifteenth_03_a_picture_that_fails_under_a_warning_of_several_lines_moves_nothing() {
        room_of_a_wrapped_warning(1);
    }

    /// The reader has scrolled past the warning while the pictures were on
    /// their way. They fail, and a bar comes above what is read; a second
    /// try brings them, and the bar goes. Nothing in view moves either time.
    #[test]
    fn sixteenth_03_a_picture_that_fails_after_the_reader_scrolled_on_moves_nothing() {
        room_of_a_wrapped_warning(2);
    }

    /// `fails`: 0 the pictures come, 1 they fail before the reader scrolls, 2 after.
    fn room_of_a_wrapped_warning(fails: u8) {
        use crate::pictures::{BlockReason, Decision};
        use slint::platform::WindowEvent;
        use slint::ComponentHandle;
        let rows: String = (1..=40).map(|n| format!(r#"<tr><td style="padding:8px 0">Row number {n}</td></tr>"#)).collect();
        let html = SPOOF.replace("ROWS", &rows);
        for rtl in [false, true] {
            let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let mut v = reading(&html, (1200, 700));
            dressed(&v, false, rtl);
            let job = v.picture_job.take().unwrap();
            let (decision, _) = crate::pictures::render_judged_fixture(&mut v.w, &v.ui, &v.store, &job);
            assert_eq!(decision, Decision::Block(BlockReason::LinkDomainMismatch));
            assert_eq!(v.ui.get_picture_block_reason(), "suspicious");
            let said = v.ui.get_suspicious_picture_message().to_string();
            assert!(said.contains(SHOWN) && said.contains(TARGET), "{said:?}");
            assert_eq!(said.starts_with("Pictures blocked. A link shows "), !rtl, "{said:?}");
            let (bar, links) = bar_saying(&v, &said);
            let high = bar.size().height;
            assert!(high > 33., "the warning is {high} high: it says one line, and the test tests nothing");
            assert_eq!(links.len(), 1);
            assert!((v.ui.get_picture_bar_height() - high).abs() < 0.5);
            // The pictures are allowed: the bar goes, and nothing under it moves.
            let before = place_of(&v, "Row number 3");
            crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, if fails > 0 { (0, 0) } else { (360, 180) });
            assert!(!v.ui.get_blocked_pictures() && v.ui.get_picture_room());
            let after = place_of(&v, "Row number 3");
            assert!((after - before).abs() < 0.5, "right to left {rtl}: the text was at {before} and is at {after}, under a bar {high} high");
            if fails == 1 {
                // No picture comes: the bar that says so takes the place of the room.
                crate::pictures::render_failed_fixture(&mut v.w, &v.ui, &job);
                settled(&v);
                assert!(v.ui.get_failed_pictures() && v.ui.get_picture_room());
                let failed = place_of(&v, "Row number 3");
                assert!((failed - before).abs() < 0.5, "right to left {rtl}: the text was at {before} and is at {failed} when the pictures failed, under a bar {high} high");
                assert!(v.ui.get_retry_bar_height() >= 30. && v.ui.get_retry_bar_height() < high, "the bar to retry is {} high and the warning was {high}", v.ui.get_retry_bar_height());
            }
            // The reader scrolls on, and the room is given back without a jump.
            let start = place_of(&v, "Row number 20");
            // The pane is wherever the row is: the wheel turns over it.
            let (origin, items) = canvas(&v);
            let row = items.iter().find(|i| i.label == "Row number 3").unwrap();
            let position = slint::LogicalPosition::new(origin.x + row.x + 4., 400.);
            for _ in 0..3 {
                v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -120. });
            }
            settled(&v);
            let scrolled = place_of(&v, "Row number 20");
            assert!(!v.ui.get_picture_room(), "the empty strip is still kept");
            v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -120. });
            settled(&v);
            let fourth = place_of(&v, "Row number 20");
            let notch = scrolled - fourth;
            assert!(notch > 20., "a notch scrolls {notch}");
            assert!((start - scrolled - 3. * notch).abs() < 1.5, "right to left {rtl}, failing {fails}: {start} then {scrolled}, a notch is {notch}, and the bar was {high} high");
            if fails == 1 {
                assert!(v.ui.get_failed_pictures(), "the bar to retry went with the room");
            }
            if fails == 2 {
                // The pictures fail now, with the reader far below where the bar comes.
                assert!(!v.ui.get_failed_pictures());
                crate::pictures::render_failed_fixture(&mut v.w, &v.ui, &job);
                settled(&v);
                assert!(v.ui.get_failed_pictures() && !v.ui.get_picture_room());
                let failed = place_of(&v, "Row number 20");
                assert!((failed - fourth).abs() < 1., "right to left {rtl}: the text was at {fourth} and is at {failed} when the pictures failed above it");
            }
            if fails > 0 {
                // A second try brings them: the bar goes, and what is read stays.
                crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (360, 180));
                settled(&v);
                assert!(!v.ui.get_failed_pictures());
                let retried = place_of(&v, "Row number 20");
                assert!((retried - fourth).abs() < 1., "right to left {rtl}, failing {fails}: the text was at {fourth} and is at {retried} when the pictures came after all");
            }
            v.ui.hide().unwrap();
        }
    }

    // Seventeenth review.

    /// Paints four frames, one at a time, and holds a row to where it was on
    /// each of them: the first frame after a change is one the reader sees.
    fn held(v: &View, label: &str, at: f32, what: &str) {
        for frame in 1..=4 {
            let now = place_of(v, label);
            // Said apart: where the page is in the window, where the row is in the page, and how far the message is scrolled.
            let (origin, items) = canvas(v);
            let local = items.iter().find(|i| i.label == label).map(|i| i.y).unwrap_or(f32::NAN);
            assert!(
                (now - at).abs() < 1.,
                "{what}: on frame {frame} after it, {label:?} is at {now} and was at {at}; the page is at {}, the row at {local} in it, the message is scrolled {} and {} of room is kept",
                origin.y,
                crate::pictures::mail::offset(),
                v.ui.get_held_room()
            );
        }
    }

    /// Rows to read first, and the picture and the link under them, so that
    /// a narrower pane wraps nothing above a row. Nothing in it is wider
    /// than the narrowest pane: a page wider than its pane is shown
    /// smaller, and every row of it moves then.
    fn rows_over_a_spoof() -> String {
        let rows: String = (1..=60).map(|n| format!(r#"<tr><td style="padding:8px 0">Row number {n}</td></tr>"#)).collect();
        format!(
            r#"<div style="font-family:Arial;font-size:16px;line-height:22px;padding:16px"><table>{rows}</table><p style="font-size:11px"><a href="https://{TARGET}/">{SHOWN}</a></p><img width="120" height="60" style="display:block" src="https://img.example.test/hero.png"></div>"#
        )
    }

    /// The reader is far down the message. Bars above it come, go, change
    /// for another and grow as the window narrows; the row being read is
    /// where it was on every frame painted, the first one too.
    #[test]
    fn seventeenth_05_what_is_read_stays_on_every_frame_while_the_bars_above_it_change() {
        use crate::pictures::{BlockReason, Decision};
        use slint::platform::WindowEvent;
        use slint::ComponentHandle;
        let html = rows_over_a_spoof();
        const ROW: &str = "Row number 30";
        for rtl in [false, true] {
            let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let mut v = reading(&html, (1200, 700));
            dressed(&v, false, rtl);
            let job = v.picture_job.take().unwrap();
            // The sender's pictures are blocked and a link is warned of: a bar of several lines and two buttons.
            v.store.picture_permission("a", &job.sender, Some(false)).unwrap();
            let (decision, _) = crate::pictures::render_judged_fixture(&mut v.w, &v.ui, &v.store, &job);
            assert_eq!(decision, Decision::Block(BlockReason::PictureBlocked));
            settled(&v);
            let top = place_of(&v, ROW);
            let (origin, items) = canvas(&v);
            let row = items.iter().find(|i| i.label == "Row number 3").unwrap();
            let position = slint::LogicalPosition::new(origin.x + row.x + 4., 400.);
            for _ in 0..6 {
                v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -120. });
            }
            settled(&v);
            let at = place_of(&v, ROW);
            assert!(top - at > 110., "right to left {rtl}: six notches scrolled {}", top - at);
            let wide = v.ui.get_picture_bar_height();
            // The window narrows past where the buttons go under the words, and widens again.
            for (width, what) in [(1050, "narrowed to 1050"), (960, "narrowed to 960"), (870, "narrowed to 870"), (1200, "widened to 1200")] {
                v.ui.window().set_size(slint::PhysicalSize::new(width, 700));
                held(&v, ROW, at, &format!("right to left {rtl}, {what}"));
                if width == 870 {
                    let narrow = v.ui.get_picture_bar_height();
                    assert!((narrow - wide).abs() > 1., "right to left {rtl}: the bar is {narrow} high at 870 and {wide} at 1200, and the test tests nothing");
                }
            }
            // Another bar takes its place: the warning alone, which says less.
            crate::pictures::set_picture_reason(&v.ui, Some(BlockReason::LinkDomainMismatch), None);
            assert_eq!(v.ui.get_picture_block_reason(), "suspicious");
            held(&v, ROW, at, &format!("right to left {rtl}, one bar for another"));
            // The pictures are allowed and the bar goes.
            crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (0, 0));
            assert!(!v.ui.get_blocked_pictures());
            held(&v, ROW, at, &format!("right to left {rtl}, the bar gone"));
            // They cannot be fetched, and a bar comes to say so.
            crate::pictures::render_failed_fixture(&mut v.w, &v.ui, &job);
            assert!(v.ui.get_failed_pictures());
            held(&v, ROW, at, &format!("right to left {rtl}, a bar come"));
            // That bar too grows and shrinks with the window.
            for width in [870, 1200] {
                v.ui.window().set_size(slint::PhysicalSize::new(width, 700));
                held(&v, ROW, at, &format!("right to left {rtl}, {width} wide under the bar to retry"));
            }
            // A second try brings them, and it goes.
            crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (360, 180));
            assert!(!v.ui.get_failed_pictures());
            held(&v, ROW, at, &format!("right to left {rtl}, the bar to retry gone"));
            v.ui.hide().unwrap();
        }
    }

    /// The same at the top of the message, where the bars are in view and
    /// nothing is scrolled to make up for them: the room of a bar is kept
    /// when it goes, and the pane stays at its top, on every frame.
    #[test]
    fn seventeenth_05_the_top_of_a_message_stays_on_every_frame_while_its_bars_change() {
        use crate::pictures::{BlockReason, Decision};
        use slint::ComponentHandle;
        let html = rows_over_a_spoof();
        const ROW: &str = "Row number 3";
        for rtl in [false, true] {
            let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let mut v = reading(&html, (1200, 700));
            dressed(&v, false, rtl);
            let job = v.picture_job.take().unwrap();
            let (decision, _) = crate::pictures::render_judged_fixture(&mut v.w, &v.ui, &v.store, &job);
            assert_eq!(decision, Decision::Block(BlockReason::LinkDomainMismatch));
            let said = v.ui.get_suspicious_picture_message().to_string();
            let (bar, _) = bar_saying(&v, &said);
            let (bar_top, high) = (bar.absolute_position().y, bar.size().height);
            assert!(high > 33., "the warning is {high} high: it says one line, and the test tests nothing");
            let at = place_of(&v, ROW);
            // How far under the bar the page of the message begins: the bar and the
            // message flow together while this holds, and the pane is at its top.
            let under = canvas(&v).0.y - bar_top - high;
            let local = at - canvas(&v).0.y;
            // The window narrows and widens. The bar grows over the row, and the row is as far under it on every frame.
            for width in [1050, 960, 870, 1200] {
                v.ui.window().set_size(slint::PhysicalSize::new(width, 700));
                // Where the bar and the row are on the first frame is where they are on every frame after it.
                let mut first = None;
                for frame in 1..=4 {
                    let now = place_of(&v, ROW);
                    let (bar, tall) = (bar.absolute_position().y, bar.size().height);
                    let page = canvas(&v).0.y;
                    assert!((page - bar - tall - under).abs() < 1., "right to left {rtl}, {width} wide, frame {frame}: the message begins at {page} under a bar at {bar}, {tall} high, and began {under} under it");
                    // Nothing in this message is wider than the pane: the row is where it was in its page.
                    assert!((now - page - local).abs() < 1., "right to left {rtl}, {width} wide, frame {frame}: the row is {} into its page and was {local}", now - page);
                    assert_eq!(v.ui.get_held_room(), 0.);
                    let (bar_was, tall_was, row_was) = *first.get_or_insert((bar, tall, now));
                    assert!((bar - bar_was).abs() < 1. && (tall - tall_was).abs() < 1. && (now - row_was).abs() < 1., "right to left {rtl}, {width} wide, frame {frame}: the bar is at {bar}, {tall} high, over a row at {now}; on the first frame they were at {bar_was}, {tall_was} and {row_was}");
                }
                // Back at the width it had, everything is where it was.
                if width == 1200 {
                    let (bar_was, tall_was, row_was) = first.unwrap();
                    assert!((bar_was - bar_top).abs() < 1. && (tall_was - high).abs() < 1. && (row_was - at).abs() < 1., "right to left {rtl}: the bar is at {bar_was}, {tall_was} high, over a row at {row_was}, and they were at {bar_top}, {high} and {at}");
                }
            }
            let at = place_of(&v, ROW);
            // The pictures are allowed: the bar goes and its room is kept.
            crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (0, 0));
            assert!(!v.ui.get_blocked_pictures() && v.ui.get_picture_room());
            held(&v, ROW, at, &format!("right to left {rtl}, the warning gone at the top"));
            // They fail: the bar to retry stands in that room.
            crate::pictures::render_failed_fixture(&mut v.w, &v.ui, &job);
            assert!(v.ui.get_failed_pictures() && v.ui.get_picture_room());
            held(&v, ROW, at, &format!("right to left {rtl}, the bar to retry come at the top"));
            let retry = bar_saying(&v, crate::i18n::tr("Some pictures couldn't be downloaded")).0.absolute_position().y;
            assert!((retry - bar_top).abs() < 1., "right to left {rtl}: the bar to retry is at {retry} and the warning was at {bar_top}");
            // A second try brings them.
            crate::pictures::render_allowed_fixture(&mut v.w, &v.ui, &job, (360, 180));
            assert!(!v.ui.get_failed_pictures());
            held(&v, ROW, at, &format!("right to left {rtl}, the bar to retry gone at the top"));
            v.ui.hide().unwrap();
        }
    }

    /// The widest window in which the warning is taller with its link named
    /// than without: in one language that is a wide window, and in another,
    /// whose words are shorter, a narrower one.
    fn width_where_a_named_link_makes_the_warning_taller(html: &str, rtl: bool) -> u32 {
        use crate::pictures::BlockReason;
        use slint::ComponentHandle;
        let mut seen = vec![];
        for width in (870..=1200u32).rev().step_by(30) {
            let mut v = reading(html, (width, 700));
            dressed(&v, false, rtl);
            let job = v.picture_job.take().unwrap();
            crate::pictures::render_judged_fixture(&mut v.w, &v.ui, &v.store, &job);
            settled(&v);
            let tall = v.ui.get_picture_bar_height();
            crate::pictures::set_picture_reason(&v.ui, Some(BlockReason::LinkDomainMismatch), None);
            settled(&v);
            let low = v.ui.get_picture_bar_height();
            v.ui.hide().unwrap();
            if tall - low > 5. {
                return width;
            }
            seen.push((width, tall, low));
        }
        panic!("right to left {rtl}: the warning is as high with its link as without at every width, and the test tests nothing: {seen:?}");
    }

    /// The reader has scrolled a little: the heading is partly out of view
    /// and the bar still in it. The warning grows, and the window narrows
    /// and widens; the rows of the message stay on every frame.
    #[test]
    fn eighteenth_07_what_is_read_stays_when_a_bar_grows_and_the_pane_is_scrolled_only_a_little() {
        use crate::pictures::{BlockReason, Decision};
        use slint::platform::WindowEvent;
        use slint::ComponentHandle;
        let html = rows_over_a_spoof();
        const ROW: &str = "Row number 12";
        for rtl in [false, true] {
            let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let wide = width_where_a_named_link_makes_the_warning_taller(&html, rtl);
            let mut v = reading(&html, (wide, 700));
            dressed(&v, false, rtl);
            let job = v.picture_job.take().unwrap();
            let (decision, _) = crate::pictures::render_judged_fixture(&mut v.w, &v.ui, &v.store, &job);
            assert_eq!(decision, Decision::Block(BlockReason::LinkDomainMismatch));
            settled(&v);
            let tall = v.ui.get_picture_bar_height();
            // The warning that names no link says less, and is lower.
            crate::pictures::set_picture_reason(&v.ui, Some(BlockReason::LinkDomainMismatch), None);
            let vague = v.ui.get_suspicious_picture_message().to_string();
            let (bar, _) = bar_saying(&v, &vague);
            let low = bar.size().height;
            assert!(tall - low > 5., "right to left {rtl}: the warning is {tall} high with its link and {low} without, and the test tests nothing");
            let top = place_of(&v, ROW);
            let (origin, items) = canvas(&v);
            let row = items.iter().find(|i| i.label == "Row number 3").unwrap();
            let position = slint::LogicalPosition::new(origin.x + row.x + 4., 400.);
            v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -120. });
            settled(&v);
            let at = place_of(&v, ROW);
            assert!(top - at > 5., "right to left {rtl}: a notch scrolled {}", top - at);
            // The bar is still in view under the toolbar: the message has not reached the top of the pane.
            let foot = bar.absolute_position().y + bar.size().height;
            assert!(foot > 60., "right to left {rtl}: the bar ends at {foot}, out of view, and the test tests nothing");
            // The warning names its link again, and grows.
            let (decision, _) = crate::pictures::render_judged_fixture(&mut v.w, &v.ui, &v.store, &job);
            assert_eq!(decision, Decision::Block(BlockReason::LinkDomainMismatch));
            held(&v, ROW, at, &format!("right to left {rtl}, the warning grown under a pane scrolled a little"));
            assert!((v.ui.get_picture_bar_height() - tall).abs() < 0.5);
            // The window narrows, the bar grows again, and it widens.
            for width in [960, 870, wide] {
                v.ui.window().set_size(slint::PhysicalSize::new(width, 700));
                held(&v, ROW, at, &format!("right to left {rtl}, {width} wide under a pane scrolled a little"));
            }
            v.ui.hide().unwrap();
        }
    }

    // Nineteenth review.

    /// A message whose page is wider than a narrow pane and is shown
    /// smaller there: every row of it moves when the window narrows. What
    /// is at the top of the pane is found again, and stays there.
    #[test]
    fn nineteenth_0c_what_is_at_the_top_of_the_pane_stays_when_the_page_is_shown_smaller() {
        use slint::platform::WindowEvent;
        use slint::ComponentHandle;
        let rows: String = (1..=60).map(|n| format!(r#"<tr><td style="padding:8px 0">Row number {n}</td></tr>"#)).collect();
        let html = format!(
            r#"<div style="font-family:Arial;font-size:16px;line-height:22px;padding:16px"><img width="560" height="40" style="display:block" src="https://img.example.test/wide.png"><table>{rows}</table></div>"#
        );
        for rtl in [false, true] {
            let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let v = reading(&html, (1500, 700));
            dressed(&v, false, rtl);
            let (origin, items) = canvas(&v);
            let row = items.iter().find(|i| i.label == "Row number 3").unwrap();
            let position = slint::LogicalPosition::new(origin.x + row.x + 4., 400.);
            for _ in 0..6 {
                v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -120. });
            }
            settled(&v);
            // The first row at the top of the pane, in part or whole.
            let offset = crate::pictures::mail::offset();
            assert!(offset > 40., "right to left {rtl}: the message is scrolled {offset}, and the test tests nothing");
            let (_, items) = canvas(&v);
            let first = items
                .iter()
                .filter(|i| i.kind == 1 && i.label.starts_with("Row number") && i.y + i.h > offset)
                .min_by(|a, b| a.y.total_cmp(&b.y))
                .expect("a row is at the top of the pane")
                .clone();
            let far = items.iter().find(|i| i.label == "Row number 60").unwrap().y;
            let at = place_of(&v, &first.label);
            let mut shrunk = false;
            for width in [1100, 870, 1500] {
                v.ui.window().set_size(slint::PhysicalSize::new(width, 700));
                for frame in 1..=4 {
                    let now = place_of(&v, &first.label);
                    let (origin, items) = canvas(&v);
                    let row = items.iter().find(|i| i.label == first.label).unwrap();
                    // The point of the row that was at the top of the pane is kept: its own
                    // top moves by no more than the row grew or shrank.
                    assert!(
                        (now - at).abs() <= first.h + 1.,
                        "right to left {rtl}, {width} wide, frame {frame}: {:?} is at {now} and was at {at}; the page is at {}, the row at {} in it and was at {}, and the message is scrolled {}",
                        first.label,
                        origin.y,
                        row.y,
                        first.y,
                        crate::pictures::mail::offset()
                    );
                }
                let (_, items) = canvas(&v);
                shrunk |= (items.iter().find(|i| i.label == "Row number 60").unwrap().y - far).abs() > 40.;
            }
            assert!(shrunk, "right to left {rtl}: the page was never shown smaller, and the test tests nothing");
            v.ui.hide().unwrap();
        }
    }

    /// A bar above the message shrinks by more than the pane is scrolled.
    /// The pane stops at its top and the rest is kept as room over the
    /// message, so that no row moves; the room goes as the reader scrolls on.
    #[test]
    fn nineteenth_23_a_bar_that_shrinks_by_more_than_is_scrolled_leaves_room_and_moves_nothing() {
        use crate::pictures::{BlockReason, Decision};
        use slint::platform::WindowEvent;
        use slint::ComponentHandle;
        let html = rows_over_a_spoof();
        const ROW: &str = "Row number 12";
        for rtl in [false, true] {
            let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let wide = width_where_a_named_link_makes_the_warning_taller(&html, rtl);
            let mut v = reading(&html, (wide, 700));
            dressed(&v, false, rtl);
            let job = v.picture_job.take().unwrap();
            let (decision, _) = crate::pictures::render_judged_fixture(&mut v.w, &v.ui, &v.store, &job);
            assert_eq!(decision, Decision::Block(BlockReason::LinkDomainMismatch));
            settled(&v);
            let tall = v.ui.get_picture_bar_height();
            let top = place_of(&v, ROW);
            let (origin, items) = canvas(&v);
            let row = items.iter().find(|i| i.label == "Row number 3").unwrap();
            let position = slint::LogicalPosition::new(origin.x + row.x + 4., 400.);
            // The least the wheel scrolls.
            v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -4. });
            settled(&v);
            let at = place_of(&v, ROW);
            let scrolled = top - at;
            assert!(scrolled > 0.5, "right to left {rtl}: the wheel scrolled {scrolled}");
            assert_eq!(v.ui.get_held_room(), 0.);
            // The warning that names no link says less, and is lower.
            crate::pictures::set_picture_reason(&v.ui, Some(BlockReason::LinkDomainMismatch), None);
            held(&v, ROW, at, &format!("right to left {rtl}, a warning that shrank under a pane scrolled {scrolled}"));
            let low = v.ui.get_picture_bar_height();
            let (went, room) = (tall - low, v.ui.get_held_room());
            assert!(went > 5., "right to left {rtl}: the warning is {tall} high with its link and {low} without, and the test tests nothing");
            assert!((room - (went - scrolled).max(0.)).abs() < 1., "right to left {rtl}: {went} went from above a pane scrolled {scrolled}, and {room} is kept");
            // It grows again: what is read stays, whatever room is kept.
            let (decision, _) = crate::pictures::render_judged_fixture(&mut v.w, &v.ui, &v.store, &job);
            assert_eq!(decision, Decision::Block(BlockReason::LinkDomainMismatch));
            held(&v, ROW, at, &format!("right to left {rtl}, the warning grown again"));
            // The reader scrolls on, and no room is kept once the pane is scrolled past it.
            for _ in 0..3 {
                v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -120. });
            }
            settled(&v);
            assert_eq!(v.ui.get_held_room(), 0., "right to left {rtl}");
            let on = place_of(&v, ROW);
            assert!(on < at - 20., "right to left {rtl}: the pane did not scroll on: {on} after {at}");
            v.ui.hide().unwrap();
        }
    }

    /// The reader is at the foot of the message. A bar far above grows and
    /// shrinks; the last rows stay on every frame.
    #[test]
    fn nineteenth_23_the_foot_of_a_message_stays_while_a_bar_above_it_changes() {
        use crate::pictures::{BlockReason, Decision};
        use slint::platform::WindowEvent;
        use slint::ComponentHandle;
        let html = rows_over_a_spoof();
        const ROW: &str = "Row number 58";
        for rtl in [false, true] {
            let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let mut v = reading(&html, (1200, 700));
            dressed(&v, false, rtl);
            let job = v.picture_job.take().unwrap();
            let (decision, _) = crate::pictures::render_judged_fixture(&mut v.w, &v.ui, &v.store, &job);
            assert_eq!(decision, Decision::Block(BlockReason::LinkDomainMismatch));
            crate::pictures::set_picture_reason(&v.ui, Some(BlockReason::LinkDomainMismatch), None);
            settled(&v);
            let (origin, items) = canvas(&v);
            let row = items.iter().find(|i| i.label == "Row number 3").unwrap();
            let position = slint::LogicalPosition::new(origin.x + row.x + 4., 400.);
            // As far as the pane goes.
            let mut last = f32::MAX;
            for _ in 0..200 {
                v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -120. });
                settled(&v);
                let now = place_of(&v, ROW);
                if (last - now).abs() < 0.5 {
                    break;
                }
                last = now;
            }
            let at = place_of(&v, ROW);
            assert!(at < 700., "right to left {rtl}: the foot of the message is not in view: {ROW} is at {at}");
            // The warning names its link, and grows; then it says less again.
            let (decision, _) = crate::pictures::render_judged_fixture(&mut v.w, &v.ui, &v.store, &job);
            assert_eq!(decision, Decision::Block(BlockReason::LinkDomainMismatch));
            held(&v, ROW, at, &format!("right to left {rtl}, the warning grown over the foot of the message"));
            crate::pictures::set_picture_reason(&v.ui, Some(BlockReason::LinkDomainMismatch), None);
            held(&v, ROW, at, &format!("right to left {rtl}, the warning shrunk over the foot of the message"));
            assert_eq!(v.ui.get_held_room(), 0.);
            v.ui.hide().unwrap();
        }
    }

    /// A message with a tag of more attributes than any tag has, short and
    /// very long, opens in the pane with its words and none of the tag's.
    #[test]
    fn nineteenth_22_a_message_with_a_crowded_tag_opens_with_its_words() {
        use slint::ComponentHandle;
        for (many, what) in [(600usize, "a short message"), (100_000, "a message over the limit as it came")] {
            let names: String = (0..many).map(|n| format!("zq{n} ")).collect();
            let html = format!(
                r#"<table {names}><tr><td style="padding:8px 0">Hello there</td></tr><tr><td {names} style="padding:8px 0">Second row</td></tr></table><img width="120" height="60" style="display:block" src="https://img.example.test/hero.png">"#
            );
            assert_eq!(html.len() > crate::pictures::HTML_LIMIT, many > 600);
            for rtl in [false, true] {
                let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
                let _lang = crate::i18n::test_support::ScopedLang::new(lang);
                let v = reading(&html, (1200, 700));
                dressed(&v, false, rtl);
                let (origin, items) = canvas(&v);
                // Words with no line height of their own are runs of the second kind.
                let said: Vec<&str> = items.iter().filter(|i| i.kind == 1 || i.kind == 2).map(|i| i.label.as_str()).collect();
                assert_eq!(said, ["Hello there", "Second row"], "{what}, right to left {rtl}");
                // The first words are near the top of the page, and not under a tag written out.
                let first = items.iter().find(|i| i.label == "Hello there").unwrap();
                assert!(first.y < 60. && origin.y + first.y < 600., "{what}, right to left {rtl}: the first words are at {} in the page", first.y);
                v.ui.hide().unwrap();
            }
        }
    }

    /// How many pixels of the page are white or nearly white in the window
    /// as it is painted now, and how many pixels of the page there are.
    /// Surfaces are what is asked about. A picture of the message is the
    /// author's artwork, and so is a picture behind a box where it covers
    /// the box: those places are left out of both counts. A picture that
    /// stands in a part of its box leaves the rest of the box to be seen,
    /// and that is counted. So is the room of every run of words: white
    /// letters are the author's ink, but a run that is white over more
    /// than two fifths of its room stands on a white surface, and then its
    /// white is counted.
    fn white_in_page(v: &View) -> (usize, usize) {
        use i_slint_backend_testing::ElementHandle;
        use slint::ComponentHandle;
        slint::platform::update_timers_and_animations();
        let shot = v.ui.window().take_snapshot().unwrap();
        let canvas = ElementHandle::find_by_element_type_name(&v.ui, "MailCanvas").next().expect("the page is on screen");
        let (at, size) = (canvas.absolute_position(), canvas.size());
        let row = v.ui.get_body_blocks().row_data(0).unwrap();
        let shown = crate::pictures::mail::items(&row);
        let room = |i: &crate::MailItem| [at.x + i.x - 1., at.y + i.y - 1., i.w + 2., i.h + 2.];
        let artwork: Vec<[f32; 4]> = shown
            .iter()
            .filter(|i| i.kind == 3 || i.kind == 0 && i.backdrop.size().width > 0 && (i.fit == 1 || i.fit == 3 || i.fit == 0 && i.repeat == 0))
            .map(room)
            .collect();
        let words: Vec<[f32; 4]> = shown.iter().filter(|i| i.kind != 0 && i.kind != 3).map(room).collect();
        // The white pixels and all pixels of each run of words.
        let mut written = vec![(0usize, 0usize); words.len()];
        let holds = |r: &[f32; 4], x: f32, y: f32| x >= r[0] && x < r[0] + r[2] && y >= r[1] && y < r[1] + r[3];
        let width = shot.width() as usize;
        let (mut white, mut all) = (0, 0);
        for (n, px) in shot.as_bytes().chunks_exact(4).enumerate() {
            let (x, y) = ((n % width) as f32, (n / width) as f32);
            if !(x >= at.x && x < at.x + size.width && y >= at.y && y < at.y + size.height) || artwork.iter().any(|r| holds(r, x, y)) {
                continue;
            }
            let is_white = px[..3].iter().all(|c| *c >= 0xf0);
            all += 1;
            match words.iter().position(|r| holds(r, x, y)) {
                Some(run) => {
                    written[run].1 += 1;
                    written[run].0 += usize::from(is_white);
                }
                None => white += usize::from(is_white),
            }
        }
        for (light, room) in written {
            if light * 5 > room * 2 {
                white += light;
            }
        }
        (white, all)
    }

    /// A picture that covers its box is cut as its position says: from
    /// the top it keeps its top, from the middle its middle. The artwork
    /// is green at its top, red under that and blue from half way down,
    /// and the pixels of the window say which part is shown.
    #[test]
    fn twenty_first_07_a_picture_that_covers_its_box_is_placed_as_its_position_says() {
        use slint::ComponentHandle;
        let art = image::RgbaImage::from_fn(100, 400, |_, y| {
            image::Rgba(if y < 40 {
                [0, 200, 0, 255]
            } else if y < 200 {
                [200, 0, 0, 255]
            } else {
                [0, 0, 200, 255]
            })
        });
        for (position, place, wanted) in [("top", 2, ("green", "green")), ("center", 1, ("red", "blue")), ("left top", 0, ("green", "green"))] {
            let html = format!(
                r##"<table width="300" cellpadding="0" cellspacing="0"><tr><td width="300" height="100" bgcolor="#222222" style="width:300px;height:100px;background-image:url(https://img.example.test/art.png);background-size:cover;background-position:{position}">&nbsp;</td></tr></table>"##
            );
            let mut v = reading(&html, (1500, 800));
            let job = v.picture_job.take().unwrap();
            crate::pictures::render_painted_fixture(&mut v.w, &v.ui, &job, &art);
            settled(&v);
            let (origin, items) = canvas(&v);
            let boxed = items.iter().find(|i| i.kind == 0 && i.backdrop.size().width > 0).unwrap_or_else(|| panic!("{position}: the box has its picture"));
            assert_eq!((boxed.fit, boxed.place), (1, place), "{position}");
            assert!((boxed.w - 300.).abs() <= 1. && (boxed.h - 100.).abs() <= 1., "{position}: the box is {}x{}", boxed.w, boxed.h);
            let shot = v.ui.window().take_snapshot().unwrap();
            let colour = |down: f32| {
                let (x, y) = ((origin.x + boxed.x + boxed.w / 2.) as usize, (origin.y + boxed.y + boxed.h * down) as usize);
                let px = &shot.as_bytes()[(y * shot.width() as usize + x) * 4..][..3];
                match (px[0], px[1], px[2]) {
                    (r, g, b) if g > 140 && r < 90 && b < 90 => "green",
                    (r, g, b) if r > 140 && g < 90 && b < 90 => "red",
                    (r, g, b) if b > 140 && r < 90 && g < 90 => "blue",
                    _ => "something else",
                }
            };
            assert_eq!((colour(0.25), colour(0.75)), wanted, "{position}: the upper and the lower half of the box");
            v.ui.hide().unwrap();
        }
    }

    /// A picture behind a box that is drawn once, at its own size, stands
    /// where its position says, each way for itself. The artwork is a red
    /// strip of 60 by 30 in a box of 300 by 100: the pixels of the window
    /// say where it is, and that it is not where it would be the other
    /// way round.
    #[test]
    fn twenty_second_h_a_picture_drawn_once_stands_where_its_position_says() {
        use slint::ComponentHandle;
        let art = image::RgbaImage::from_pixel(60, 30, image::Rgba([200, 0, 0, 255]));
        for (position, across, down) in [
            ("left top", 0., 0.),
            ("center top", 0.5, 0.),
            ("right top", 1., 0.),
            ("left center", 0., 0.5),
            ("center center", 0.5, 0.5),
            ("right center", 1., 0.5),
            ("left bottom", 0., 1.),
            ("center bottom", 0.5, 1.),
            ("right bottom", 1., 1.),
            ("50% 100%", 0.5, 1.),
            ("bottom", 0.5, 1.),
            ("right", 1., 0.5),
        ] {
            let html = format!(
                r##"<table width="300" cellpadding="0" cellspacing="0"><tr><td width="300" height="100" bgcolor="#222222" style="width:300px;height:100px;background-image:url(https://img.example.test/art.png);background-repeat:no-repeat;background-position:{position}">&nbsp;</td></tr></table>"##
            );
            let mut v = reading(&html, (1500, 800));
            let job = v.picture_job.take().unwrap();
            crate::pictures::render_painted_fixture(&mut v.w, &v.ui, &job, &art);
            settled(&v);
            let (origin, items) = canvas(&v);
            let boxed = items.iter().find(|i| i.kind == 0 && i.backdrop.size().width > 0).unwrap_or_else(|| panic!("{position}: the box has its picture"));
            assert!((boxed.w - 300.).abs() <= 1. && (boxed.h - 100.).abs() <= 1., "{position}: the box is {}x{}", boxed.w, boxed.h);
            assert_eq!((boxed.place_x, boxed.place_y), (across, down), "{position}");
            let shot = v.ui.window().take_snapshot().unwrap();
            let red = |across: f32, down: f32| {
                let (x, y) = ((origin.x + boxed.x + (boxed.w - 60.) * across + 30.) as usize, (origin.y + boxed.y + (boxed.h - 30.) * down + 15.) as usize);
                let px = &shot.as_bytes()[(y * shot.width() as usize + x) * 4..][..3];
                px[0] > 140 && px[1] < 90 && px[2] < 90
            };
            assert!(red(across, down), "{position}: the picture is not where its position says");
            for (other_across, other_down) in [(1. - across, down), (across, 1. - down), (1. - across, 1. - down)] {
                if (other_across, other_down) != (across, down) {
                    assert!(!red(other_across, other_down), "{position}: the picture is also at {other_across} across and {other_down} down");
                }
            }
            v.ui.hide().unwrap();
        }
    }

    /// A white hero with a picture behind it that stands whole at its far
    /// end, opened in the dark theme: the picture is where its position
    /// says, and nothing of the hero around it is white, on the frame the
    /// picture comes in and after.
    #[test]
    fn twenty_second_p3_the_surface_around_a_picture_that_stands_in_a_part_of_its_box_is_dark() {
        use slint::ComponentHandle;
        let html = r##"<html><body bgcolor="#ffffff" style="margin:0"><table width="600" cellpadding="0" cellspacing="0"><tr><td bgcolor="#ffffff" width="600" height="200" valign="top" style="width:600px;height:200px;background-image:url(https://img.example.test/mark.png);background-size:contain;background-repeat:no-repeat;background-position:right center;color:#000000;font-family:Arial,sans-serif;font-size:16px;line-height:24px">Words over art</td></tr></table></body></html>"##;
        let art = image::RgbaImage::from_pixel(50, 50, image::Rgba([200, 0, 0, 255]));
        let mut v = reading(html, (1500, 800));
        v.ui.set_dark(true);
        let job = v.picture_job.take().unwrap();
        crate::pictures::render_painted_fixture(&mut v.w, &v.ui, &job, &art);
        for frame in ["the frame the picture comes in", "settled"] {
            let (white, all) = white_in_page(&v);
            assert!(all > 20_000, "{frame}: the page is on screen, {all} pixels of it");
            assert_eq!(white, 0, "{frame}: {white} of {all} pixels are white");
            let (origin, items) = canvas(&v);
            let hero = items.iter().find(|i| i.kind == 0 && i.backdrop.size().width > 0).expect("the hero has its picture");
            assert!((hero.w - 600.).abs() <= 1. && (hero.h - 200.).abs() <= 1., "{frame}: the hero is {}x{}", hero.w, hero.h);
            let shot = v.ui.window().take_snapshot().unwrap();
            let at = |across: f32| {
                let (x, y) = ((origin.x + hero.x + across) as usize, (origin.y + hero.y + hero.h / 2.) as usize);
                let px = &shot.as_bytes()[(y * shot.width() as usize + x) * 4..][..3];
                (px[0], px[1], px[2])
            };
            // The picture is as high as the hero, 200 by 200, at its right end.
            let (r, g, b) = at(500.);
            assert!(r > 140 && g < 90 && b < 90, "{frame}: the picture is not at the right end: {r},{g},{b}");
            let (r, g, b) = at(300.);
            assert!(r < 90 && g < 90 && b < 90, "{frame}: the middle of the hero is {r},{g},{b}");
            // The words are light on the dark surface that shows.
            let words = items.iter().find(|i| (i.kind == 1 || i.kind == 2) && i.label.contains("Words over art")).expect("the words are on the page");
            let ink = words.adapted.as_argb_encoded() & 0xffffff;
            assert!(crate::pictures::mail::tree::contrast(ink, crate::pictures::mail::tree::DARK_PAPER) >= 4.5, "{frame}: the words are #{ink:06x}");
            settled(&v);
        }
        v.ui.hide().unwrap();
    }

    /// The bar about colours says one thing while the message is adapted
    /// and another while it is not, and its button is called differently.
    /// It is as high and its button as wide in both, at every width, so
    /// turning the colours back and forth moves no row on any frame. Junk
    /// has the bar as well.
    #[test]
    fn twenty_first_08_turning_the_colours_back_moves_nothing_at_any_width() {
        use slint::platform::WindowEvent;
        use slint::ComponentHandle;
        let rows: String = (1..=60).map(|n| format!(r#"<tr><td style="padding:8px 0">Row number {n}</td></tr>"#)).collect();
        let html = format!(r##"<div style="background:#ffffff;color:#222222;font-family:Arial;font-size:16px;line-height:22px;padding:16px"><table>{rows}</table></div>"##);
        const ROW: &str = "Row number 12";
        for rtl in [false, true] {
            let lang = if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En };
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let adapted = crate::i18n::tr("Colors were adapted to the dark theme.").to_string();
            let original = crate::i18n::tr("This message is shown in its original colors.").to_string();
            for width in [1200u32, 1050, 960, 870] {
                let v = reading(&html, (width, 700));
                dressed(&v, true, rtl);
                assert!(v.ui.get_mail_adaptable(), "right to left {rtl}, {width} wide: the page says it is adapted");
                let (origin, items) = canvas(&v);
                let row = items.iter().find(|i| i.label == "Row number 3").unwrap();
                let position = slint::LogicalPosition::new(origin.x + row.x + 4., 400.);
                v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -120. });
                settled(&v);
                let at = place_of(&v, ROW);
                let (bar, links) = bar_saying(&v, &adapted);
                assert_eq!(links.len(), 1, "right to left {rtl}, {width} wide");
                let (high, wide) = (bar.size().height, links[0].size().width);
                // The sender's colours, and back.
                v.ui.set_mail_original(true);
                held(&v, ROW, at, &format!("right to left {rtl}, {width} wide, the sender's colours asked for"));
                let (bar, links) = bar_saying(&v, &original);
                assert_eq!(links.len(), 1, "right to left {rtl}, {width} wide");
                assert!(
                    (bar.size().height - high).abs() < 0.5 && (links[0].size().width - wide).abs() < 0.5,
                    "right to left {rtl}, {width} wide: the bar was {high} high with a button {wide} wide, and is {} with one {}",
                    bar.size().height,
                    links[0].size().width
                );
                v.ui.set_mail_original(false);
                held(&v, ROW, at, &format!("right to left {rtl}, {width} wide, adapted again"));
                // Junk is adapted too, and offers its own colours as well.
                v.ui.set_junk_message(true);
                settled(&v);
                let (_, links) = bar_saying(&v, &adapted);
                assert_eq!(links.len(), 1, "right to left {rtl}, {width} wide: junk has the bar");
                v.ui.hide().unwrap();
            }
        }
    }

    /// Room kept over a message, for a bar of its that shrank, went with
    /// the reader into the next message of the same conversation and
    /// stood there as a gap over it.
    #[test]
    fn twenty_first_09_room_kept_over_one_message_is_not_kept_over_the_next_in_its_conversation() {
        let mut v = View::new(true, &[
            ("m2", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<m2@x>", "")),
            ("m3", message("Re: Trip", "Bo", "2026-12-10T09:00:00Z", "<m3@x>", "<m2@x>")),
        ]);
        v.w.pick(0, &v.ui).unwrap();
        assert!(v.run(Lane::List) && v.run(Lane::Detail));
        v.w.pick(2, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        v.w.thread_pick(0, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        assert_eq!(v.w.selected_id, "m3");
        assert!(v.ui.get_thread_focus() >= 0, "the message is read inside its conversation");
        // A bar over it shrank by more than the pane was scrolled.
        v.ui.set_held_room(37.);
        // The same message picked in the list again is still the one read.
        v.w.pick(1, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        assert_eq!(v.w.selected_id, "m3");
        v.ui.set_held_room(37.);
        // Another message of the conversation has none of it.
        v.w.thread_pick(1, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        assert_eq!(v.w.selected_id, "m2");
        assert_eq!(v.ui.get_held_room(), 0., "the room of the last message is over this one");
    }

    /// A newsletter made for a white page, in the dark theme: no surface
    /// of it is left white, from the first frame the theme is painted in.
    /// The reader can have the sender's colours back for this message, on
    /// a bar that keeps its height, and can turn the adapting off for all.
    /// In the light theme the message is as its sender made it, and a
    /// message made for a dark page is left alone in both.
    #[test]
    fn twentieth_08_the_dark_theme_leaves_no_surface_of_a_light_message_white() {
        use i_slint_backend_testing::ElementHandle;
        use slint::ComponentHandle;
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        const ADAPTED: &str = "Colors were adapted to the dark theme.";
        const ORIGINAL: &str = "This message is shown in its original colors.";
        let bars = |v: &View, says: &str| ElementHandle::find_by_accessible_label(&v.ui, says).count();
        let v = reading(crate::pictures::mail::SOCIAL, (1200, 900));
        crate::i18n::apply_ui_lang(&v.ui);
        // The light theme: a white page, and nothing said about colours.
        let (white, all) = white_in_page(&v);
        assert!(all > 20_000 && white * 2 > all, "light theme: {white} of {all} pixels of the page are white");
        assert!(v.ui.get_mail_adaptable(), "the page says that the dark theme would change it");
        assert_eq!(bars(&v, ADAPTED), 0, "the light theme has no bar about colours");
        // The dark theme: the first frame it is painted in has no white.
        v.ui.set_dark(true);
        let (white, all) = white_in_page(&v);
        assert_eq!(white, 0, "dark theme, first frame: {white} of {all} pixels of the page are white");
        settled(&v);
        assert_eq!(white_in_page(&v).0, 0, "dark theme, settled");
        // The bar that says so is small, and gives the colours back.
        let (bar, links) = bar_saying(&v, ADAPTED);
        let high = bar.size().height;
        assert!(high <= 36., "the bar is {high} high");
        assert_eq!(links.len(), 1, "one button is on the bar");
        assert_eq!(links[0].accessible_label().unwrap_or_default().as_str(), "Show this message in the colors its sender chose");
        links[0].invoke_accessible_default_action();
        settled(&v);
        assert!(v.ui.get_mail_original());
        let (white, all) = white_in_page(&v);
        assert!(white * 2 > all, "original colours: {white} of {all} pixels of the page are white");
        let (bar, links) = bar_saying(&v, ORIGINAL);
        assert!((bar.size().height - high).abs() < 0.5, "the bar was {high} high and is {}", bar.size().height);
        assert_eq!(links.len(), 1);
        links[0].invoke_accessible_default_action();
        settled(&v);
        assert!(!v.ui.get_mail_original());
        assert_eq!(white_in_page(&v).0, 0, "adapted again");
        // Turned off in the settings: every message keeps its colours, and no bar offers them.
        v.ui.set_adapt_mail(false);
        settled(&v);
        let (white, all) = white_in_page(&v);
        assert!(white * 2 > all, "adapting is off: {white} of {all} pixels of the page are white");
        assert_eq!(bars(&v, ADAPTED) + bars(&v, ORIGINAL), 0, "no bar when adapting is off");
        v.ui.set_adapt_mail(true);
        settled(&v);
        assert_eq!(white_in_page(&v).0, 0);
        // Back in the light theme it is white again.
        v.ui.set_dark(false);
        settled(&v);
        let (white, all) = white_in_page(&v);
        assert!(white * 2 > all, "light theme again: {white} of {all}");
        v.ui.hide().unwrap();
        // A message made for a dark page: nothing to adapt, and no bar.
        let v = reading(crate::pictures::mail::GAMES, (1200, 900));
        crate::i18n::apply_ui_lang(&v.ui);
        v.ui.set_dark(true);
        settled(&v);
        assert!(!v.ui.get_mail_adaptable(), "a dark message is left as it is");
        assert_eq!(bars(&v, ADAPTED) + bars(&v, ORIGINAL), 0);
        let (white, _) = white_in_page(&v);
        assert_eq!(white, 0, "a dark message has no white surface");
        v.ui.hide().unwrap();
    }

    /// A message opened while the dark theme is already on: the first
    /// frame it is painted in has no white surface, and the bar that
    /// offers its own colours is there with it.
    #[test]
    fn twenty_first_p3_a_message_opened_in_the_dark_theme_is_dark_on_its_first_frame() {
        use slint::ComponentHandle;
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        // The newer one opens first; the newsletter is the older.
        let plain = message("Lunch", "Ann", "2026-12-10T09:00:00Z", "<p@x>", "");
        let mut letter = message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<n@x>", "");
        let safe = crate::provider::mime::safe_html(crate::pictures::mail::SOCIAL);
        letter["body"]["content"] = json!(crate::rich::plain(&safe));
        letter["html"] = json!(safe);
        letter["pictureHtml"] = json!(crate::provider::mime::picture_html(crate::pictures::mail::SOCIAL));
        let mut v = View::new(false, &[("p", plain), ("n", letter)]);
        let row = v.rows().iter().position(|id| id == "n").expect("the newsletter is in the list");
        assert_ne!(v.w.selected_id, "n", "the plain message is the one open");
        crate::i18n::apply_ui_lang(&v.ui);
        v.ui.window().set_size(slint::PhysicalSize::new(1200, 900));
        v.ui.show().unwrap();
        v.ui.set_dark(true);
        settled(&v);
        assert!(!v.ui.get_mail_adaptable(), "nothing of a plain message is adapted");
        // The newsletter is opened, and painted for the first time.
        v.w.pick(row, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        let job = v.picture_job.take().expect("the newsletter reaches the picture worker");
        crate::pictures::render_local(&mut v.w, &v.ui, &job.html);
        assert!(v.ui.get_mail_adaptable() && !v.ui.get_mail_original());
        let (white, all) = white_in_page(&v);
        assert!(all > 20_000, "the page is on screen: {all} pixels of it");
        assert_eq!(white, 0, "the first frame of a message opened in the dark theme: {white} of {all} pixels are white");
        let (bar, links) = bar_saying(&v, "Colors were adapted to the dark theme.");
        assert!(bar.size().height <= 36. && links.len() == 1);
        assert_eq!(white_in_page(&v).0, 0, "settled");
        v.ui.hide().unwrap();
    }

    /// A message too long for its links to be read says that, and not that
    /// it may be suspicious. No message of that length reaches the picture
    /// check from the reader today, so the bar is set as the check would.
    #[test]
    fn fourteenth_08_a_message_too_long_to_check_says_so_on_its_bar() {
        use crate::pictures::{BlockReason, WarningDetail};
        use slint::ComponentHandle;
        for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let v = reading(&SPOOF.replace("ROWS", ""), (1200, 800));
            crate::i18n::apply_ui_lang(&v.ui);
            v.ui.set_blocked_pictures(true);
            crate::pictures::set_picture_reason(&v.ui, Some(BlockReason::LinkDomainMismatch), None);
            let vague = v.ui.get_suspicious_picture_message().to_string();
            crate::pictures::set_picture_reason(&v.ui, Some(BlockReason::LinkDomainMismatch), Some(WarningDetail::Unchecked));
            assert_eq!(v.ui.get_picture_warning().kind, "unchecked");
            let said = v.ui.get_suspicious_picture_message().to_string();
            assert!(!said.is_empty() && said != vague, "{said:?}");
            if lang == crate::i18n::Lang::En {
                assert_eq!(said, "Pictures blocked. This message is too long for all its links to be checked.");
            } else {
                assert!(!said.is_ascii(), "the bar is not translated: {said:?}");
            }
            let (bar, links) = bar_saying(&v, &said);
            assert!(bar.size().height >= 30. && links.len() == 1);
            v.ui.hide().unwrap();
        }
    }

    const LIST_WAIT: &str = "Wait for the list to finish loading.";
    const ITEM_WAIT: &str = "Wait for the item to finish loading.";

    #[test]
    fn ribbon_undo_replays_only_changed_fields_and_queues_inverses() {
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let store = &v.store;
        for (action, field, expected, inverse) in [
            (json!({"type":"move","value":"Archive"}), "folder", json!("Inbox"), "move"),
            (json!({"type":"move","value":"Trash"}), "folder", json!("Inbox"), "move"),
            (json!({"type":"move","value":"Projects"}), "folder", json!("Inbox"), "move"),
            (json!({"type":"mark read"}), "isRead", json!(false), "mark unread"),
            (json!({"type":"flag"}), "flagged", json!(false), "unflag"),
            (json!({"type":"categorize","value":"Blue"}), "categories", json!([]), "uncategorize"),
        ] {
            assert!(store.user_mail_action("a", "a", &action).unwrap());
            assert!(store.undo_mail("other").is_err());
            assert_eq!(store.undo_mail("a").unwrap(), 1);
            assert_eq!(store.record("a", "Mail", "a").unwrap()[field], expected);
            assert_eq!(store.pending("a").unwrap().last().unwrap().1["action"]["type"], inverse);
            assert!(store.undo_mail("a").is_err());
        }
        store.user_mail_action("a", "a", &json!({"type":"flag"})).unwrap();
        store.user_mail_action("a", "a", &json!({"type":"mark read"})).unwrap();
        store.undo_mail("a").unwrap();
        assert_eq!(store.record("a", "Mail", "a").unwrap()["flagged"], true);
        store.mail_action("a", "a", json!({"type":"unflag"})).unwrap();
        assert!(store.undo_mail("a").is_err());
    }

    #[test]
    fn ribbon_undo_conversation_excludes_new_arrivals() {
        let v = View::new(true, &[
            ("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "")),
            ("b", message("Re: Trip", "Bo", "2026-12-10T09:00:00Z", "<b@x>", "<a@x>")),
        ]);
        let row = &v.w.entries[0];
        assert_eq!(v.store.conversation_action("a", "Inbox", &row.conversation, &row.members,
            &json!({"type":"mark read"})).unwrap(), (2, true));
        let mut later = message("Re: Trip", "Sam", "2026-12-11T09:00:00Z", "<c@x>", "<a@x>");
        later["isRead"] = json!(true);
        v.store.ingest("a", "c", later, &[]).unwrap();
        assert_eq!(v.store.undo_mail("a").unwrap(), 2);
        for id in ["a", "b", "c"] {
            assert_eq!(v.store.record("a", "Mail", id).unwrap()["isRead"], id == "c");
        }
    }

    #[test]
    fn ribbon_pin_promotes_folder_and_thread_and_survives_refresh() {
        let mut v = View::new(false, &[
            ("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "")),
            ("b", message("Budget", "Bo", "2026-12-10T09:00:00Z", "<b@x>", "")),
        ]);
        assert_eq!(v.rows(), ["b", "a"]);
        v.store.user_mail_action("a", "a", &json!({"type":"pin"})).unwrap();
        v.w.refresh(&v.ui).unwrap();
        v.run(Lane::List);
        assert_eq!(v.rows(), ["a", "b"]);
        assert!(v.w.entries[0].pinned);
        assert_eq!(v.store.conversations("a", "Inbox", 0, "", &|| false).unwrap()[0].id, "a");
        assert_eq!(v.store.pending("a").unwrap()[0].1["action"]["type"], "pin");
        v.store.user_mail_action("a", "a", &json!({"type":"unpin"})).unwrap();
        assert_eq!(v.store.conversations("a", "Inbox", 0, "", &|| false).unwrap()[0].id, "b");
    }

    #[test]
    fn ribbon_phishing_needs_confirmation_and_keeps_the_original_target() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        // The account projection supplies a synthetic Junk folder until the
        // first IMAP sync. The fallback must only offer a confirmed move.
        assert_eq!(v.command("Report phishing").unwrap(), None);
        assert!(v.ui.get_status().contains("without sending a report"));
        assert!(v.w.submit("Report", &v.ui).is_err());
        assert_eq!(v.w.submit("Move to Junk", &v.ui).unwrap(),
            Some(json!({"op":"mail","id":"a","body":{"type":"move","value":"Junk"}})));
        v.w.close_form(&v.ui);
        let mut config = v.store.config("a").unwrap();
        config["provider"] = json!("outlook");
        v.store.save_config("a", &config).unwrap();
        v.w.accounts = v.store.accounts().unwrap();
        assert_eq!(v.command("Report phishing").unwrap(), None);
        assert_eq!(v.w.submit("Cancel", &v.ui).unwrap(), None);
        v.run(Lane::List);
        v.run(Lane::Detail);
        v.command("Report phishing").unwrap();
        v.w.selected_id = "other".into();
        assert_eq!(v.w.submit("Report", &v.ui).unwrap(), Some(json!({"op":"report-phishing","id":"a"})));
    }

    #[test]
    fn ribbon_flag_dates_and_undo_preserve_previous_deadline() {
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let today = NaiveDate::from_ymd_opt(2026, 12, 30).unwrap();
        for (command, expected) in [("Flag today", "2026-12-30"), ("Flag tomorrow", "2026-12-31"),
            ("Flag this week", "2027-01-03"), ("Flag next week", "2027-01-10"), ("Flag custom", "2026-12-30")] {
            let change = follow_up(command, today, Some(today)).unwrap();
            assert_eq!(change["followUp"]["dueDateTime"]["dateTime"], format!("{expected}T00:00:00.0000000"));
            v.store.user_mail_action("a", "a", &change).unwrap();
        }
        for command in ["Flag no date", "Mark complete", "Clear flag"] {
            v.store.user_mail_action("a", "a", &follow_up(command, today, None).unwrap()).unwrap();
            v.store.undo_mail("a").unwrap();
            assert_eq!(v.store.record("a", "Mail", "a").unwrap()["flag"]["dueDateTime"]["dateTime"], "2026-12-30T00:00:00.0000000");
        }
    }

    #[test]
    fn ribbon_recents_are_per_account_and_copy_targets_the_open_message() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        for name in ["Archive", "Trash", "Archive"] { v.w.remember_move("a", name); }
        v.w.remember_move("other", "Inbox");
        assert_eq!(v.w.recent_folders().iter().map(|f| f.0.as_str()).collect::<Vec<_>>(), ["Archive", "Trash"]);
        v.command("Copy to").unwrap();
        v.w.selected_id = "other".into();
        let job = v.w.submit("Apply", &v.ui).unwrap().unwrap();
        assert_eq!(job["op"], "copy-message");
        assert_eq!(job["id"], "a");
        v.w.selected_id.clear();
        assert!(v.command("Copy to").is_err());
    }

    #[test]
    fn ribbon_forward_attaches_a_removable_message_and_meeting_prefills_sender() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.command("Forward as attachment").unwrap();
        assert_eq!(v.w.compose_files[0].name, "Original message.eml");
        let job = v.w.submit("Save draft", &v.ui).unwrap().unwrap();
        assert_eq!(job["body"]["attachedMessage"], "a");
        assert_eq!(job["body"]["attachmentPlan"][0]["keep"], "original-eml");
        let files = crate::jobs::preview_source(&v.store, "a", &mut job["body"].clone()).unwrap();
        assert_eq!(files[0]["contentType"], "message/rfc822");
        assert!(!files[0]["contentBytes"].as_str().unwrap().is_empty());
        v.w.failed_draft("saved", Some(2));
        let retry = v.w.submit("Save draft", &v.ui).unwrap().unwrap();
        assert!(retry["body"]["attachedMessage"].is_null());
        assert_eq!(retry["body"]["attachmentPlan"][0]["keep"], "original-eml");
        v.w.remove_file(0, &v.ui);
        assert!(v.w.compose_files.is_empty());
        v.w.close_form(&v.ui);
        v.w.accounts[0].provider = "outlook".into();
        v.command("Reply with meeting").unwrap();
        assert_eq!(v.w.form_value(0), "Trip");
        assert!(v.w.fields.iter().any(|f| f.label == INVITE && f.value.contains("ann@x.test")));
    }

    #[test]
    fn ribbon_permanent_delete_confirms_the_open_thread_member() {
        let mut v = View::new(true, &[
            ("b", message("Older note", "Ann", "2026-12-09T09:00:00Z", "<b@x>", "")),
            ("a", message("Re: Older note", "Bo", "2026-12-10T09:00:00Z", "<a@x>", "<b@x>")),
        ]);
        v.w.folder = "Trash".into();
        v.w.row_id = "a".into();
        v.w.selected_id = "b".into();
        v.w.selected = json!({"id":"b","subject":"Older note","folder":"Trash"});
        v.command("Delete permanently").unwrap();
        assert!(v.ui.get_status().contains("Older note"));
        v.w.selected_id = "a".into();
        let req = v.w.submit("Permanently delete",&v.ui).unwrap().unwrap();
        assert_eq!(req["id"],"b");
        v.w.selected_id.clear();
        assert!(v.command("Delete permanently").is_err());
        assert!(DETAIL_ACTIONS.contains(&"Delete permanently"));
    }

    #[test]
    fn ribbon_virtual_folders_and_deleted_reply_destinations_are_unavailable() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.w.accounts[0].folders.push(("gmail".into(),"Important".into(),"".into(),true));
        for action in ["Sweep","Quick step","Copy to"] {
            assert!(v.w.destination(action,"Important").is_err());
        }
        v.w.accounts[0].quick_steps = vec![json!({"id":"reply","name":"Reply and file","first":"Reply","destination":"deleted"})];
        v.w.sync_ribbon(&v.ui);
        assert!(v.command("Quick step reply").unwrap_err().contains("unavailable"));
        assert_eq!(v.ui.get_form(),"");
        v.w.accounts[0].quick_steps[0]["destination"] = json!("Trash");
        v.command("Quick step reply").unwrap();
        assert_eq!(v.w.draft_base["afterReply"]["originalFolder"], "Inbox");
        v.w.close_form(&v.ui);
        v.w.folder = "gmail".into();
        assert!(v.command("Sweep").unwrap_err().contains("physical"));
    }

    #[test]
    fn ribbon_destinations_validate_the_same_choices_at_submit() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        for role in ["label","all","starred","search"] {
            v.w.accounts[0].folders.push((role.into(),"Trash".into(),role.into(),false));
        }
        for action in ["Quick step","Sweep","Copy to","Move"] {
            assert_eq!(v.w.destination(action,"Trash").unwrap(), "Trash");
        }
        assert!(v.w.destination("Sweep","Inbox").is_err());
        v.w.accounts[0].folders.push(("duplicate".into(),"Trash".into(),"".into(),false));
        assert!(v.w.destination("Copy to","Trash").is_err());
        v.w.step_editor(&v.ui,json!({"id":"step","name":"File","first":"Flag","destination":"deleted"})).unwrap();
        assert!(v.ui.get_status().contains("unavailable"));
        assert!(v.w.submit("Save",&v.ui).is_err());
        v.w.fields[2].value = "Archive".into();
        assert_eq!(v.w.submit("Save",&v.ui).unwrap().unwrap()["body"]["destination"],"Archive");
        for provider in ["proton","proton-native"] {
            v.w.accounts[0].provider = provider.into();
            assert!(v.w.destinations("Copy to").is_empty());
        }
    }

    #[test]
    fn ribbon_ignore_conditions_cannot_be_overwritten_by_rule_editor() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.w.section = "Rules".into();
        for field in ["reference","conversationId"] {
            v.w.selected = json!({"conditions":[{"field":field}]});
            assert!(v.command("Edit").unwrap_err().contains("Ignore"));
        }
    }

    #[test]
    fn ribbon_flyout_second_row_click_dispatches_a_message_action() {
        use slint::{ComponentHandle, platform::{PointerEventButton, WindowEvent, update_timers_and_animations}};
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = calls.clone();
        ui.on_cmd(move |name| log.borrow_mut().push(name.to_string()));
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1500, 900));
        update_timers_and_animations();
        ui.invoke_open_menu("More".into(), 100.);
        update_timers_and_animations();
        // Locate the first label so the click follows the old top gap too.
        let shot = ui.window().take_snapshot().unwrap();
        let first = (86..220).find(|y| (142..290).any(|x| {
            let p = shot.as_slice()[y * 1500 + x];
            p.r < 160 && p.g < 160
        })).unwrap();
        let position = slint::LogicalPosition::new(176., first as f32 + 39.);
        let button = PointerEventButton::Left;
        ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        let expected = if ui.get_ribbon_unread() { "Mark read" } else { "Mark unread" };
        assert_eq!(*calls.borrow(), [expected]);
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_flyout_virtual_disallows_ignore() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.store.mail_action("a", "a", json!({"type":"flag"})).unwrap();
        v.w.folder = "@star".into();
        v.w.sync_ribbon(&v.ui);
        for name in ["More", "Trash"] {
            v.ui.invoke_open_menu(name.into(), 0.);
            assert!(!v.ui.get_flyout().iter().any(|s| s == "Ignore conversation"), "{name} offered Ignore in Starred");
        }
    }

    #[test]
    fn ribbon_flyout_loading_and_navigation_invalidate_target() {
        let mut v = View::new(false, &[
            ("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "")),
            ("b", message("Lunch", "Bo", "2026-12-10T09:00:00Z", "<b@x>", "")),
        ]);
        v.ui.invoke_open_menu("Move".into(), 0.);
        v.w.pick(1, &v.ui).unwrap();
        assert_eq!(v.ui.get_tools().row_count(), 0);
        v.ui.invoke_open_menu("Move".into(), 0.);
        assert_eq!(v.ui.get_flyout().row_count(), 0, "Move opened during detail load");
        v.ui.invoke_open_menu("Compose".into(), 0.);
        let trash = v.w.sidebar().iter().position(|f| f.0 == "Trash").unwrap();
        v.w.pick_folder(trash, &v.ui).unwrap();
        assert_eq!(v.ui.get_flyout().row_count(), 0, "folder switch retained menu");
    }

    #[test]
    fn ribbon_flyout_quick_step_never_retargets() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.w.accounts[0].quick_steps = vec![
            json!({"id":"first","name":"File","first":"Flag","destination":"Archive"}),
            json!({"id":"second","name":"Read","first":"Mark read","destination":"Trash"}),
        ];
        v.w.sync_ribbon(&v.ui);
        v.ui.invoke_open_menu("Quick steps".into(), 0.);
        let first = v.ui.get_flyout().row_data(0).unwrap();
        let second = v.ui.get_flyout().row_data(1).unwrap();
        v.w.accounts[0].quick_steps.remove(0);
        v.w.sync_ribbon(&v.ui);
        assert_eq!(v.ui.get_flyout().row_count(), 0);
        assert_eq!(v.ui.get_menu_labels().iter().collect::<Vec<_>>(), ["File", "Read"]);
        assert!(v.command(&first).is_err(), "File silently ran Read");
        assert_eq!(v.command(&second).unwrap().unwrap()["body"]["name"], "Read");
    }

    #[test]
    fn ribbon_flyout_recent_move_never_retargets() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.w.remember_move("a", "Archive");
        v.w.sync_ribbon(&v.ui);
        v.ui.invoke_open_menu("Move".into(), 0.);
        let original = v.ui.get_flyout().row_data(0).unwrap();
        v.w.remember_move("a", "Trash");
        v.w.sync_ribbon(&v.ui);
        assert_eq!(v.ui.get_flyout().row_count(), 0);
        assert_eq!(v.ui.get_menu_labels().row_data(0).unwrap(), "Archive");
        assert_eq!(v.command(&original).unwrap().unwrap()["body"]["value"], "Archive");
        v.w.accounts[0].folders.retain(|f| f.0 != "Archive");
        v.w.sync_ribbon(&v.ui);
        assert!(v.command(&original).is_err());
    }

    #[test]
    fn ribbon_flyout_flag_selection_survives_caption_change() {
        use slint::{ComponentHandle, platform::{Key, WindowEvent, update_timers_and_animations}};
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.show().unwrap();
        let calls = Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = calls.clone();
        ui.on_cmd(move |cmd| log.borrow_mut().push(cmd.to_string()));
        ui.invoke_open_menu("Toggle star".into(), 100.);
        update_timers_and_animations();
        for _ in 0..2 {
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::DownArrow.into() });
        }
        ui.set_ribbon_flagged(true);
        update_timers_and_animations();
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Return.into() });
        assert_eq!(*calls.borrow(), ["Flag tomorrow"]);
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_flyout_reply_includes_plain_reply() {
        use slint::ComponentHandle;
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.ui.show().unwrap();
        v.ui.window().set_size(slint::PhysicalSize::new(520, 680));
        v.ui.invoke_open_menu("More".into(), 0.);
        v.ui.invoke_activate_menu_item("Reply".into());
        assert_eq!(v.ui.get_flyout().row_data(0).unwrap(), "Reply");
        v.ui.hide().unwrap();
    }

    #[test]
    fn ribbon_flyout_category_keyboard_rtl_and_handoff() {
        use slint::{ComponentHandle, platform::{Key, WindowEvent, update_timers_and_animations}};
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1200, 680));
        let weak = ui.as_weak();
        ui.on_cmd(move |cmd| if cmd == "Categorize" { weak.unwrap().set_cat_menu_open(true); });
        let calls = Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = calls.clone();
        ui.on_toggle_category(move |name, add| log.borrow_mut().push((name.to_string(), add)));
        ui.set_cat_options(model(vec![CategoryOption { name:"Home".into(), ..Default::default() }]));
        let key = |text| {
            ui.window().dispatch_event(WindowEvent::KeyPressed { text });
            update_timers_and_animations();
        };
        for rtl in [false, true] {
            ui.set_rtl(rtl);
            ui.invoke_open_menu("More".into(), 300.);
            update_timers_and_animations();
            ui.invoke_activate_menu_item("Categorize".into());
            update_timers_and_animations();
            assert!(ui.get_cat_menu_open() && ui.get_flyout().row_count() == 0);
            let shot = ui.window().take_snapshot().unwrap();
            let x = if rtl { 486 } else { 314 };
            assert!((94..110).any(|y| (x..x+16).any(|x| shot.as_slice()[y*1200+x].r < 160)));
            key(Key::DownArrow.into());
            key(if rtl { " ".into() } else { Key::Return.into() });
            assert_eq!(calls.borrow_mut().pop(), Some(("Home".to_owned(), true)));
            if rtl { for _ in 0..3 { key(Key::Tab.into()); } } else { key(Key::Escape.into()); }
            assert!(!ui.get_cat_menu_open());
        }
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_flyout_no_implicit_trash() {
        use slint::{ComponentHandle, platform::{Key, WindowEvent, update_timers_and_animations}};
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.show().unwrap();
        let calls = Rc::new(std::cell::Cell::new(0));
        let hits = calls.clone();
        ui.on_cmd(move |_| hits.set(hits.get() + 1));
        ui.invoke_open_menu("Trash".into(), 100.);
        update_timers_and_animations();
        for text in [Key::Return.into(), SharedString::from(" ")] {
            ui.window().dispatch_event(WindowEvent::KeyPressed { text });
            assert_eq!(calls.get(), 0, "no delete without selection");
        }
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_flyout_no_implicit_category() {
        use slint::{ComponentHandle, platform::{Key, WindowEvent, update_timers_and_animations}};
        let v = View::new(false, &[]);
        let ui = &v.ui;
        ui.show().unwrap();
        let calls = Rc::new(std::cell::Cell::new(0));
        let hits = calls.clone();
        ui.on_toggle_category(move |_, _| hits.set(hits.get() + 1));
        ui.set_cat_options(model(vec![CategoryOption { name: "Home".into(), ..Default::default() }]));
        ui.set_cat_menu_open(true);
        update_timers_and_animations();
        for text in [Key::Return.into(), SharedString::from(" ")] {
            ui.window().dispatch_event(WindowEvent::KeyPressed { text });
            assert_eq!(calls.get(), 0, "no category toggle without selection");
        }
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_flyout_hover_replaces_keyboard_selection() {
        use slint::{ComponentHandle, platform::{Key, WindowEvent, update_timers_and_animations}};
        let v = View::new(false, &[]);
        let ui = &v.ui;
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1200, 680));
        let calls = Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = calls.clone();
        ui.on_cmd(move |cmd| log.borrow_mut().push(cmd.to_string()));
        ui.invoke_open_menu("Compose".into(), 100.);
        update_timers_and_animations();
        ui.window().take_snapshot().unwrap();
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::DownArrow.into() });
        assert_eq!(ui.get_menu_index(), 0);
        ui.window().dispatch_event(WindowEvent::PointerMoved { position: slint::LogicalPosition::new(175., 134.) });
        update_timers_and_animations();
        assert_eq!(ui.get_menu_index(), 1);
        let shot = ui.window().take_snapshot().unwrap();
        let pixel = |y: usize| shot.as_slice()[y * 1200 + 284];
        assert_eq!(pixel(102), pixel(166));
        assert_ne!(pixel(102), pixel(134));
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Return.into() });
        assert_eq!(*calls.borrow(), ["New contact"]);
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_flyout_refreshes_open_more_and_keeps_command() {
        use slint::{ComponentHandle, platform::{Key, WindowEvent, update_timers_and_animations}};
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1500, 900));
        update_timers_and_animations();
        ui.invoke_open_menu("More".into(), 100.);
        update_timers_and_animations();
        let calls = Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = calls.clone();
        ui.on_cmd(move |cmd| log.borrow_mut().push(cmd.to_string()));
        let menu = ui.get_flyout().iter().collect::<Vec<_>>();
        for _ in 0..=menu.iter().position(|s| s == "Never block sender").unwrap() {
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::DownArrow.into() });
        }
        v.w.selected["isRead"] = json!(true);
        v.w.entries[0].pinned = true;
        v.w.folder = "@snoozed".into();
        v.w.sync_ribbon(ui);
        update_timers_and_animations();
        for cmd in ["Mark unread", "Unpin", "Unsnooze"] {
            assert!(ui.get_flyout().iter().any(|s| s == cmd), "missing {cmd} in open More");
        }
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Return.into() });
        assert_eq!(*calls.borrow(), ["Never block sender"]);
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_flyout_more_contexts() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let check = |v: &mut View, folder: &str, yes: &[&str], no: &[&str]| {
            v.w.folder = folder.into();
            v.w.sync_ribbon(&v.ui);
            v.ui.invoke_open_menu("More".into(), 0.);
            let items = v.ui.get_flyout().iter().map(|s| s.to_string()).collect::<Vec<_>>();
            for item in yes { assert!(items.iter().any(|s| s == item), "{folder} missing {item} in {items:?}"); }
            for item in no { assert!(!items.iter().any(|s| s == item), "{folder} unexpected {item}"); }
        };
        let junk = v.w.role(crate::junk::ROLE).unwrap();
        v.w.selected["isRead"] = json!(true);
        v.w.selected["flagged"] = json!(true);
        v.w.entries[0].pinned = true;
        check(&mut v, "Trash", &["Mark unread", "Unpin", "Toggle star", "Delete permanently"], &["Mark read", "Pin", "Ignore conversation"]);
        assert!(v.ui.get_ribbon_flagged());
        v.w.selected["folder"] = json!("Sent");
        check(&mut v, "Inbox", &[], &["Move to Other", "Move to Focused", "Always move to Other", "Always move to Focused"]);
        v.w.selected["folder"] = json!("Inbox");
        check(&mut v, &junk, &["Not junk", "Delete permanently"], &["Junk", "Ignore conversation"]);
        check(&mut v, "@star", &[], &["Block sender", "Empty folder"]);
        check(&mut v, "@snoozed", &["Unsnooze"], &["Snooze"]);
        v.w.focused_enabled = true;
        v.w.inbox_tab = crate::focused::OTHER.into();
        check(&mut v, "Inbox", &["Move to Focused", "Always move to Focused"], &["Move to Other"]);
        v.ui.set_search("Trip".into());
        v.w.entries[0].tab = crate::focused::FOCUSED.into();
        check(&mut v, "Inbox", &["Move to Other", "Always move to Other"], &["Move to Focused"]);
        v.w.selected["unplaced"] = json!({"attempts":1});
        check(&mut v, "Inbox", &[], &[]);
        let items = v.ui.get_flyout().iter().collect::<Vec<_>>();
        assert_eq!(&items[items.len()-2..], ["Retry placing", "Discard waiting changes"]);
        v.w.accounts[0].provider = "proton-native".into();
        v.w.accounts[0].folders.push(("3".into(), "Trash".into(), "trash".into(), false));
        check(&mut v, "3", &["Delete permanently", "Empty folder"], &[]);
    }

    #[test]
    fn inspection_local_record() {
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let info = crate::jobs::execute(&v.store,"a",json!({"op":"message-details","id":"a"})).unwrap();
        assert_eq!(info["fields"][0], "Ann <ann@x.test>");
        assert_eq!(info["reconstructed"],true);
        let store = std::sync::Arc::new(v.store);
        crate::jobs::message_source(&store,"a","a").unwrap().show(&v.ui);
        let page = v.ui.invoke_source_page(0);
        assert!(page.contains("X-Bareed-Source: reconstructed") && page.contains("Trip from Ann"));
    }

    #[test]
    fn inspection_paged_only() {
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let raw = "あ".repeat(65536);
        crate::message_view::Source::new(raw.as_bytes().to_vec()).show(&v.ui);
        assert!(v.ui.get_source_pages() > 4);
        for i in 0..v.ui.get_source_pages() { assert!(v.ui.invoke_source_page(i).len() <= 32768); }
        v.ui.invoke_copy_source();
        TEST_CLIPBOARD.with(|v|assert_eq!(v.take(),raw));
        crate::message_view::Source::new(vec![]).show(&v.ui);
        assert!(!v.ui.get_source_too_large(),"empty source reported too large");
    }

    #[test]
    fn inspection_local_html() {
        let mut msg = message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "");
        msg["body"] = json!({"contentType":"HTML","content":"<b>Trip</b>"});
        let v = View::new(false,&[("a",msg)]);
        let db = std::sync::Arc::new(v.store);
        crate::jobs::message_source(&db,"a","a").unwrap().show(&v.ui);
        let page=v.ui.invoke_source_page(0);
        assert!(v.ui.get_reconstructed());
        assert!(page.contains("text/html"),"{page}");
    }

    #[test]
    fn inspection_close_status() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        for cmd in ["Message details","View message source"] {
            v.command(cmd).unwrap();
            v.ui.set_status("Working...".into());
            if cmd == "View message source" {
                assert!(crate::message_view::begin_save(&v.ui));
                assert!(!crate::message_view::begin_save(&v.ui));
                assert!(v.ui.get_source_saving());
            }
            v.w.close_form(&v.ui);
            assert!(!v.ui.get_source_saving());
            assert!(v.ui.get_status().is_empty(),"{}",v.ui.get_status());
        }
    }

    #[test]
    fn inspection_navigation() {
        use slint::{ComponentHandle,platform::{Key,WindowEvent,update_timers_and_animations}};
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1500,900));
        update_timers_and_animations();
        ui.invoke_open_menu("More".into(),100.);
        update_timers_and_animations();
        let key = |text| ui.window().dispatch_event(WindowEvent::KeyPressed{text});
        key(Key::End.into());
        let end = ui.get_menu_index();
        key(Key::Home.into());
        let home = ui.get_menu_index();
        key("s".into()); key("n".into());
        assert_eq!((end,home,ui.get_menu_index()),(ui.get_flyout().row_count() as i32-1,0,ui.get_flyout().iter().position(|v|v=="Snooze").unwrap() as i32));
        ui.window().set_size(slint::PhysicalSize::new(520,900));
        update_timers_and_animations();
        refresh_open_menu(ui);
        assert!(ui.get_overflow_count() > 0);
        assert_eq!(ui.get_overflow_count(),ui.get_ribbon_commands().row_count() as i32-ui.get_ribbon_count());
        ui.hide().unwrap();
    }

    #[test]
    fn discard_waiting_changes_requires_explicit_confirmation() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.w.selected["unplaced"] = json!({"attempts":1});
        assert_eq!(v.command("Retry placing").unwrap().unwrap()["body"]["discard"], false);
        assert!(v.command("Discard waiting changes").unwrap().is_none());
        assert_eq!(v.ui.get_form(), "Discard waiting changes");
        assert_eq!(v.ui.get_form_actions().iter().collect::<Vec<_>>(), ["Cancel", "Discard"]);
        assert!(v.w.submit("Confirm", &v.ui).is_err());
        v.w.selected_id = "b".into();
        assert_eq!(v.w.submit("Discard", &v.ui).unwrap().unwrap(),
            json!({"op":"placement","body":{"message":"a","discard":true}}));
    }

    #[test]
    fn sync_updates_junk_and_closes_stale_snooze() {
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.invoke_open_menu("Junk".into(), 100.);
        ui.set_ribbon_junk(true);
        refresh_open_menu(ui);
        assert_eq!(ui.get_flyout().row_data(0).unwrap(), "Not junk");
        ui.set_ribbon_junk(false);
        refresh_open_menu(ui);
        assert_eq!(ui.get_flyout().row_data(0).unwrap(), "Junk");
        for next in ["Unsnooze", ""] {
            ui.set_ribbon_snooze("Snooze".into());
            ui.invoke_open_menu("Snooze".into(), 100.);
            refresh_open_menu(ui);
            assert!(ui.get_flyout().row_count() > 0);
            ui.set_ribbon_snooze(next.into());
            refresh_open_menu(ui);
            assert_eq!(ui.get_flyout().row_count(), 0);
        }
    }

    #[test]
    fn menu_rows_expose_position_and_keyboard_selection() {
        use i_slint_backend_testing::ElementHandle;
        use slint::{ComponentHandle, platform::{Key, WindowEvent, update_timers_and_animations}};
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1200, 810));
        for categories in [false, true] {
            if categories {
                ui.set_cat_options(model(vec![CategoryOption { name: "Trip".into(), ..Default::default() }]));
                ui.set_cat_menu_open(true);
            } else {
                ui.invoke_open_menu("Reply".into(), 100.);
            }
            update_timers_and_animations();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Home.into() });
            update_timers_and_animations();
            let rows: Vec<_> = ElementHandle::find_by_element_type_name(ui, "MenuRow").collect();
            let count = if categories { 3 } else { ui.get_flyout().row_count() };
            assert_eq!(rows.len(), count);
            for (i, row) in rows.iter().enumerate() {
                assert_eq!(row.accessible_item_selectable(), Some(true));
                assert_eq!(row.accessible_item_index(), Some(i));
                assert_eq!(row.accessible_item_count(), Some(count));
                assert_eq!(row.accessible_item_selected(), Some(i == 0));
            }
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
            update_timers_and_animations();
        }
        ui.hide().unwrap();
    }

    #[test]
    fn menu_typeahead_accepts_only_printable_keys() {
        use slint::{ComponentHandle, platform::{Key, WindowEvent, update_timers_and_animations}};
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        let typed = Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = typed.clone();
        ui.on_menu_search(move |text, index, _| { log.borrow_mut().push(text.to_string()); index });
        ui.show().unwrap();
        ui.invoke_open_menu("Reply".into(), 100.);
        update_timers_and_animations();
        for text in [Key::LeftArrow.into(), Key::RightArrow.into(), Key::Backspace.into(),
            Key::PageUp.into(), Key::F1.into(), "\u{f7ff}".into(), "\u{1}".into(), "r".into(), "ر".into()] {
            ui.window().dispatch_event(WindowEvent::KeyPressed { text });
        }
        assert_eq!(*typed.borrow(), ["r", "ر"]);
        ui.hide().unwrap();
    }

    #[test]
    fn categorize_preserves_reader_anchor_and_resets_for_ribbon() {
        use i_slint_backend_testing::ElementHandle;
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1900, 900));
        let weak = ui.as_weak();
        ui.on_cmd(move |cmd| if cmd == "Categorize" { weak.unwrap().set_cat_menu_open(true); });
        ui.set_cat_options(model(vec![CategoryOption { name:"Home".into(), ..Default::default() }]));
        update_timers_and_animations();
        let button = |label: &str| ElementHandle::find_by_accessible_label(ui, label).next().unwrap();
        let reader = button("Message actions");
        let expected = reader.absolute_position().y + reader.size().height;
        reader.invoke_accessible_default_action();
        update_timers_and_animations();
        ui.invoke_activate_menu_item("Categorize".into());
        update_timers_and_animations();
        let top = || ElementHandle::find_by_element_type_name(ui, "MenuRow").next().unwrap().absolute_position().y - 6.;
        assert!((top() - expected).abs() < 2.);
        ui.set_cat_menu_open(false);
        update_timers_and_animations();
        button("Categorize").invoke_accessible_default_action();
        update_timers_and_animations();
        assert!((top() - 80.).abs() < 2.);
        ui.set_cat_menu_open(false);
        update_timers_and_animations();
        // Opened by command (keyboard shortcut) after the Reader menu left its
        // position behind: dismissed without a pick, and after a Reader pick.
        for pick in [false, true] {
            button("Message actions").invoke_accessible_default_action();
            update_timers_and_animations();
            if pick {
                ui.invoke_activate_menu_item("Categorize".into());
                update_timers_and_animations();
                assert!((top() - expected).abs() < 2.);
                ui.set_cat_menu_open(false);
            } else {
                ui.set_flyout(Default::default());
            }
            update_timers_and_animations();
            assert_eq!(ui.get_flyout().row_count(), 0);
            ui.invoke_cmd("Categorize".into());
            update_timers_and_animations();
            assert!((top() - 80.).abs() < 2., "pick={pick}");
            ui.set_cat_menu_open(false);
            update_timers_and_animations();
        }
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_sync_refreshes_open_menus_without_selection_change() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        let selected = v.w.selected.clone();
        let has = |item: &str| ui.get_flyout().iter().any(|s| s == item);
        let inbox = v.w.accounts[0].folders.iter().position(|f| f.0 == v.w.folder).unwrap();
        ui.invoke_open_menu("Trash".into(), 100.);
        assert!(has("Ignore conversation"));
        v.w.accounts[0].folders[inbox].2 = "trash".into();
        v.w.sync_ribbon(ui);
        assert!(has("Delete permanently") && !has("Ignore conversation"));

        ui.invoke_open_menu("Junk".into(), 100.);
        assert!(has("Block sender"));
        v.w.accounts[0].folders[inbox].3 = true;
        v.w.sync_ribbon(ui);
        assert!(!has("Block sender") && has("Never block sender"));

        ui.invoke_open_menu("Reply".into(), 100.);
        assert!(!has("Reply with meeting"));
        v.w.accounts[0].provider = "outlook".into();
        v.w.sync_ribbon(ui);
        assert!(has("Reply with meeting"));
        assert_eq!(v.w.selected, selected);
    }

    #[test]
    fn details_pills_wrap_and_expose_only_visible_verification() {
        use i_slint_backend_testing::ElementHandle;
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let v = View::new(false, &[]);
        let ui = &v.ui;
        crate::i18n::apply_ui_lang(ui);
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1200, 810));
        ui.set_form("Message details".into());
        let info = json!({"fields":["","","","","","","",""], "microsoft":true,
            "auth":{"signedDomain":"example.test","spf":"pass","dkim":"pass",
                    "dmarc":"pass","compauth":"permerror"}});
        crate::message_view::show_details(ui, &info);
        update_timers_and_animations();
        let one = |label: &str| {
            let mut items = ElementHandle::find_by_accessible_label(ui, label);
            let item = items.next().unwrap_or_else(|| panic!("missing chip {label}"));
            assert!(items.next().is_none(), "duplicate announcement of {label}");
            item
        };
        let spf = one("SPF · Pass");
        let dkim = one("DKIM · Pass · Verified");
        assert_eq!(spf.size().height, 26.);
        assert!(spf.size().width < dkim.size().width);
        assert!(one("compauth · Permanent error").size().width > spf.size().width);
        crate::pictures::set_picture_reason(ui, Some(crate::pictures::BlockReason::AwaitingEvidence), None);
        update_timers_and_animations();
        assert!(ElementHandle::find_by_accessible_label(ui, "DKIM · Pass · Verified").next().is_none());
        assert!(one("DKIM · Pass").is_valid());
        ui.set_message_auth(model((0..4).map(|_| crate::AuthChip {
            outcome: "permerror".into(), green: false,
        }).collect()));
        update_timers_and_animations();
        let first = one("SPF · Permanent error");
        let last = one("compauth · Permanent error");
        assert!(last.absolute_position().y > first.absolute_position().y);
        assert!(last.size().width > first.size().width);
        ui.hide().unwrap();
    }

    #[test]
    fn arabic_details_use_header_date_and_method_first_pills() {
        use i_slint_backend_testing::ElementHandle;
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        let v = View::new(false, &[]);
        let ui = &v.ui;
        crate::i18n::apply_ui_lang(ui);
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1200, 810));
        ui.set_form("Message details".into());
        let info = crate::message_view::details(crate::message_view::auth_tests::SOFTSEAL,
            &json!({}), &json!({"provider":"outlook"})).unwrap();
        crate::message_view::show_details(ui, &info);
        update_timers_and_animations();
        assert!(ElementHandle::find_by_accessible_label(ui, "تاريخ الإرسال").next().is_some());
        let positions = |id: &str| ElementHandle::find_by_element_id(ui, id)
            .map(|item| item.absolute_position().x).collect::<Vec<_>>();
        let methods = positions("AuthPill::methodtext");
        let outcomes = positions("AuthPill::outcometext");
        assert_eq!((methods.len(), outcomes.len()), (4, 4));
        assert!(methods.iter().zip(&outcomes).all(|(method, outcome)| method > outcome));
        ui.hide().unwrap();
    }

    #[test]
    fn details_partial_hops_and_negative_rtl_delays() {
        let v = View::new(false, &[]);
        // Details are shown once in LTR; flipping the language afterwards
        // must flip the arrow and the delay isolation without a re-render.
        v.ui.set_rtl(false);
        crate::message_view::show_details(&v.ui, &json!({"hops":[
            {"from":"a.test"}, {"by":"b.test"}, {}, {"from":"a.test","by":"b.test","delay":-4}
        ]}));
        let hops = v.ui.get_message_hops();
        let route = |hop: &crate::MailHop| crate::bidi::strip_bidi_controls(&v.ui.invoke_hop_route(hop.origin.clone(), hop.receiver.clone()));
        for rtl in [false, true, false] {
            v.ui.set_rtl(rtl);
            for (i, expected) in ["a.test", "b.test", ""].iter().enumerate() {
                assert_eq!(route(&hops.row_data(i).unwrap()), *expected);
            }
            let full = hops.row_data(3).unwrap();
            assert_eq!(route(&full), if rtl { "b.test ← a.test" } else { "a.test → b.test" });
            assert_eq!(full.delay.as_str(), "-4");
            assert_eq!(v.ui.invoke_hop_delay(full.delay.clone()).as_str(), if rtl { "\u{2066}-4\u{2069}" } else { "-4" });
        }
    }

    #[test]
    fn proton_native_source_marks_reconstruction_including_large_messages() {
        use crate::message_view::Source;
        let v = View::new(false, &[]);
        Source::new(b"From: sender@example.test\r\n\r\n".to_vec())
            .for_provider("proton-native").show(&v.ui);
        assert!(v.ui.get_reconstructed() && v.ui.get_proton_source());
        Source::new(vec![]).for_provider("proton").show(&v.ui);
        assert!(!v.ui.get_reconstructed() && !v.ui.get_proton_source());
        Source::reconstructed(&json!({})).unwrap().show(&v.ui);
        assert!(v.ui.get_reconstructed() && !v.ui.get_proton_source());
        v.store.save_config("a", &json!({"provider":"proton-native","email":"me@example.test"})).unwrap();
        v.store.merge_remote("a", "large", &json!({"folder":"0","size":crate::provider::SOURCE_LIMIT + 1}), &[]).unwrap();
        let id = v.store.remote_id("a","large").unwrap().unwrap();
        let store = std::sync::Arc::new(v.store);
        crate::jobs::message_source(&store, "a", &id).unwrap().show(&v.ui);
        assert!(v.ui.get_source_too_large() && v.ui.get_reconstructed() && v.ui.get_proton_source());
    }

    #[test]
    fn message_details_m365_chip_snapshots() {
        use crate::i18n::{Lang, apply_ui_lang, test_support::ScopedLang};
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1200, 810));
        ui.set_form("Message details".into());
        let fixture = String::from_utf8_lossy(crate::message_view::auth_tests::M365_RELAYED_SPOOF);
        for lang in [Lang::En, Lang::Ar] {
            let _guard = ScopedLang::new(lang);
            apply_ui_lang(ui);
            for (theme, dark) in [("light", false), ("dark", true)] {
                ui.set_dark(dark);
                let signed = fixture.replace("header.d=relay.other.test", "header.d=relay.example.test");
                let long = fixture.replace("compauth=pass", "compauth=permerror");
                for (identity, raw) in [
                    ("aligned", signed.as_bytes()),
                    ("long", long.as_bytes()),
                    ("held", signed.as_bytes()),
                    ("unaligned", fixture.as_bytes()),
                    ("softseal", crate::message_view::auth_tests::SOFTSEAL),
                ] {
                    let info = crate::message_view::details(raw, &json!({}), &json!({"provider":"outlook"})).unwrap();
                    crate::message_view::show_details(ui, &info);
                    let chips = ui.get_message_auth();
                    let spf = chips.row_data(0).unwrap();
                    assert_eq!(spf.outcome, "pass");
                    assert!(!spf.green, "SPF is a route check");
                    if identity == "long" {
                        assert_eq!(chips.row_data(3).unwrap().outcome, "permerror");
                    }
                    // The reading pane can start waiting while details are already open.
                    let reason = (identity == "held").then_some(crate::pictures::BlockReason::AwaitingEvidence);
                    crate::pictures::set_picture_reason(ui, reason, None);
                    update_timers_and_animations();
                    let shot = ui.window().take_snapshot().unwrap();
                    let green = if dark { (22, 68, 46) } else { (214, 244, 223) };
                    let pixels = shot.as_slice().iter().filter(|p| (p.r,p.g,p.b) == green).count();
                    if let Some(dir) = std::env::var_os("BAREED_AUTH_SHOTS") {
                        let path = std::path::Path::new(&dir).join(format!("{}-{theme}-{identity}.png", lang.code()));
                        image::save_buffer(path, shot.as_bytes(), shot.width(), shot.height(), image::ColorType::Rgba8).unwrap();
                    }
                    if identity == "aligned" {
                        assert!(pixels > 1000, "{lang:?} {theme} {identity}");
                    } else {
                        assert_eq!(pixels, 0, "{lang:?} {theme} {identity}");
                    }
                }
            }
        }
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_flyout_viewers_target_selected_message_and_clear_on_close() {
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.ui.show().unwrap();
        v.ui.window().set_size(slint::PhysicalSize::new(1200, 810));
        let raw = format!("From: Ann <ann@example.test>\r\nTo: me@example.test\r\n\r\n{}", "日".repeat(12000));
        for rtl in [true, false] {
            v.ui.set_rtl(rtl);
            let job = v.command("View message source").unwrap().unwrap();
            assert_eq!(job, json!({"op":"message-source","id":"a"}));
            v.ui.set_status("Working...".into());
            let (view,form)=(v.w.view_version,v.w.form_version);
            v.ui.set_busy(true);
            crate::finish_inspection(&v.w,&v.ui,"a",view,form,Ok(Value::Null),Some(crate::message_view::Source::new(raw.as_bytes().to_vec())));
            assert!(!v.ui.get_busy());
            assert_eq!(v.ui.get_status().as_str(), "");
            update_timers_and_animations();
            assert_eq!(v.ui.get_source_pages(), 2);
            assert_eq!(format!("{}{}", v.ui.invoke_source_page(0), v.ui.invoke_source_page(1)), raw);
            v.ui.invoke_copy_source();
            TEST_CLIPBOARD.with(|s| assert_eq!(s.take(), raw));
            v.ui.window().take_snapshot().unwrap();
            v.w.close_form(&v.ui);
            update_timers_and_animations();
            assert!(v.ui.invoke_source_page(0).is_empty());
            v.ui.invoke_copy_source();
            TEST_CLIPBOARD.with(|s| assert!(s.take().is_empty()));
            let job = v.command("Message details").unwrap().unwrap();
            assert_eq!(job, json!({"op":"message-details","id":"a"}));
            let info = crate::message_view::details(raw.as_bytes(), &v.w.selected, &json!({})).unwrap();
            v.ui.set_status("Working...".into());
            crate::finish_inspection(&v.w,&v.ui,"a",view,form,Err("stale".into()),None);
            assert_eq!(v.ui.get_status().as_str(),"Working...");
            crate::finish_inspection(&v.w,&v.ui,"a",v.w.view_version,v.w.form_version,Ok(info),None);
            assert_eq!(v.ui.get_status().as_str(), "");
            update_timers_and_animations();
            assert_eq!(crate::bidi::strip_bidi_controls(&v.ui.get_message_fields().row_data(0).unwrap()), "Ann <ann@example.test>");
            v.ui.window().take_snapshot().unwrap();
            v.w.close_form(&v.ui);
            update_timers_and_animations();
            assert_eq!(v.ui.get_message_fields().row_count(), 0);
        }
        v.ui.hide().unwrap();
    }

    #[test]
    fn ribbon_flyout_source_and_details_in_both_menus() {
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        for name in ["More", "Reader"] {
            v.ui.invoke_open_menu(name.into(), 100.);
            for cmd in ["View message source", "Message details"] {
                assert!(v.ui.get_flyout().iter().any(|s| s == cmd), "{name} missing {cmd}");
            }
        }
    }

    #[test]
    fn ribbon_flyout_more_activates_print_directly() {
        use slint::{ComponentHandle, platform::{Key, WindowEvent, update_timers_and_animations}};
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = calls.clone();
        ui.on_cmd(move |name| log.borrow_mut().push(name.to_string()));
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1500, 900));
        update_timers_and_animations();
        ui.invoke_open_menu("More".into(), 100.);
        update_timers_and_animations();
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::DownArrow.into() });
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Return.into() });
        assert_eq!(*calls.borrow(), ["Print"], "More must dispatch a real action directly");
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_flyout_more_has_no_top_gap() {
        use slint::ComponentHandle;
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.show().unwrap();
        ui.window().set_size(slint::PhysicalSize::new(1500, 900));
        slint::platform::update_timers_and_animations();
        ui.invoke_open_menu("More".into(), 100.);
        slint::platform::update_timers_and_animations();
        let shot = ui.window().take_snapshot().unwrap();
        let first = (86..220).find(|y| (110..300).any(|x| {
            let p = shot.as_slice()[y * 1500 + x];
            p.r < 160 && p.g < 160
        })).unwrap();
        assert!(first < 110, "first ink at y={first}, menu starts at y=80");
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_flyout_snapshots_show_leading_icons_and_labels() {
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        for empty in [false, true] {
            let mail = [("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))];
            let v = View::new(false, if empty { &[] } else { &mail });
            let ui = &v.ui;
            ui.show().unwrap();
            ui.window().set_size(slint::PhysicalSize::new(1500, 900));
            update_timers_and_animations();
            for name in ["More", "Move"] {
                for rtl in [false, true] {
                    ui.set_rtl(rtl);
                    ui.invoke_open_menu(name.into(), 100.);
                    update_timers_and_animations();
                    let shot = ui.window().take_snapshot().unwrap();
                    let items = ui.get_flyout();
                    assert!(items.row_count() > 0);
                    if name == "More" && empty {
                        assert_eq!(items.iter().collect::<Vec<_>>(), ["Junk email options…", "New event"]);
                    }
                    for (i, item) in items.iter().enumerate() {
                        let ink = |xs: std::ops::Range<usize>| (94+i*32..110+i*32).any(|y| xs.clone().any(|x| {
                            let p = shot.as_slice()[y * 1500 + x];
                            p.r < 180 && p.g < 180
                        }));
                        assert!(ink(if rtl { 286..302 } else { 114..130 }), "icon {name}/{item} rtl={rtl} empty={empty}");
                        assert!(ink(if rtl { 114..276 } else { 140..302 }), "label {name}/{item} rtl={rtl} empty={empty}");
                    }
                }
            }
            ui.hide().unwrap();
        }
    }

    #[test]
    fn ribbon_flyout_more_tracks_folder_and_deduplicates_overflow() {
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.show().unwrap();
        let open = |width| {
            ui.window().set_size(slint::PhysicalSize::new(width, 680));
            update_timers_and_animations();
            ui.invoke_open_menu("More".into(), 100.);
            ui.get_flyout().iter().map(|s| s.to_string()).collect::<Vec<_>>()
        };
        let inbox = open(1500);
        assert_eq!(inbox, ["Print", "Mark read", "Categorize", "Toggle star", "Pin", "Snooze",
            "Move", "Move to Other", "Always move to Other", "Junk", "Block sender",
            "Never block sender", "Junk email options…", "Ignore conversation", "Empty folder",
            "Message details", "View message source", "New folder", "Run on folder"]);
        let compact = open(900);
        assert_eq!(&compact[..2], ["Print", "Undo"]);
        assert_eq!(&compact[2..], &inbox[1..]);
        v.w.accounts[0].folders.push(("Work".into(), "Work".into(), "".into(), false));
        v.w.folder = "Work".into();
        v.w.sync_ribbon(ui);
        assert_eq!(open(1500), ["Print", "Mark read", "Categorize", "Toggle star", "Pin", "Move",
            "Junk", "Block sender", "Never block sender", "Junk email options…", "Ignore conversation",
            "Empty folder", "Message details", "View message source", "New folder", "Run on folder"]);
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_flyout_keyboard_skips_missing_recents_and_wraps() {
        use slint::{ComponentHandle, platform::{Key, WindowEvent, update_timers_and_animations}};
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
        let log = calls.clone();
        ui.on_cmd(move |name| log.borrow_mut().push(name.to_string()));
        ui.show().unwrap();
        ui.set_ribbon_copy(true);
        ui.invoke_open_menu("Move".into(), 100.);
        update_timers_and_animations();
        assert_eq!(ui.get_flyout().iter().collect::<Vec<_>>(), ["Move", "Copy to"]);
        for key in [Key::UpArrow, Key::DownArrow, Key::DownArrow, Key::Return] {
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text: key.into() });
            update_timers_and_animations();
        }
        assert_eq!(*calls.borrow(), ["Copy to"]);
        assert_eq!(ui.get_flyout().row_count(), 0);
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_more_submenus_restore_escape_and_shortcuts() {
        use slint::{ComponentHandle, platform::{Key, WindowEvent, update_timers_and_animations}};
        let v = View::new(false, &[]);
        let ui = &v.ui;
        ui.show().unwrap();
        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        let hits = count.clone();
        ui.on_shortcut(move |_, _, _, _, _| { hits.set(hits.get() + 1); "Handled".into() });
        let press = |text: slint::SharedString| {
            update_timers_and_animations();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
        };
        for name in ["Quick steps","Move","Snooze","Toggle star","Reply","Trash"] {
            ui.invoke_open_menu("More".into(), 0.);
            update_timers_and_animations();
            ui.invoke_activate_menu_item(name.into());
            assert!(ui.get_flyout().row_count() > 0);
            assert_ne!(ui.get_flyout().row_data(0).unwrap(), "Compose");
            press(Key::Escape.into());
            assert_eq!(ui.get_flyout().row_count(), 0);
        }
        ui.invoke_open_menu("More".into(), 0.);
        update_timers_and_animations();
        ui.invoke_activate_menu_item("Print".into());
        press("x".into());
        assert_eq!(count.get(), 1);
        ui.invoke_open_menu("Junk".into(), 0.);
        press(Key::Backtab.into());
        assert_eq!(ui.get_flyout().row_count(), 0);
        ui.invoke_open_menu("Junk".into(), 0.);
        for _ in 0..7 {
            if ui.get_flyout().row_count() == 0 { break; }
            press(Key::Tab.into());
            update_timers_and_animations();
        }
        assert_eq!(ui.get_flyout().row_count(), 0);
        ui.invoke_open_menu("More".into(), 0.);
        ui.set_form("Example".into());
        update_timers_and_animations();
        assert_eq!(ui.get_flyout().row_count(), 0);
        ui.set_form("".into());
        update_timers_and_animations();
        ui.invoke_open_menu("More".into(), 0.);
        ui.set_mode("Settings".into());
        update_timers_and_animations();
        assert_eq!(ui.get_flyout().row_count(), 0);
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_same_detail_tracks_steps_and_recents_without_reinstalling_body() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let shown = v.w.selected.clone();
        let blocks = v.ui.get_body_blocks();
        let tools = v.ui.get_tools();
        v.w.accounts[0].quick_steps = vec![
            json!({"id":"file","name":"File","first":"Flag","destination":"Archive"}),
            json!({"id":"read","name":"Read","first":"Mark read","destination":"Trash"}),
        ];
        v.w.remember_move("a", "Archive");
        v.w.show_detail(0,shown.clone(),&v.ui).unwrap();
        assert_eq!(v.ui.get_ribbon_recents().row_data(0).unwrap(),"Archive");
        assert_eq!(v.ui.get_quick_steps().row_data(0).unwrap(),"File");
        v.w.accounts[0].quick_steps.remove(0);
        assert!(v.command("Quick step file").unwrap_err().contains("changed"));
        assert_eq!(v.ui.get_quick_steps().row_data(0).unwrap(),"Read");
        v.w.show_detail(0,shown.clone(),&v.ui).unwrap();
        assert_eq!(v.command("Quick step read").unwrap().unwrap()["body"]["name"],"Read");
        v.w.accounts[0].quick_steps[0]["name"] = json!("Read and delete");
        v.w.accounts[0].provider = "proton".into();
        v.w.show_detail(0,shown,&v.ui).unwrap();
        assert_eq!(v.ui.get_quick_steps().row_data(0).unwrap(),"Read and delete");
        assert!(!v.ui.get_ribbon_copy());
        assert!(v.ui.get_body_blocks() == blocks && v.ui.get_tools() == tools);
    }

    #[test]
    fn ribbon_conversation_updates_without_reinstalling_open_message() {
        let mut v = View::new(true, &[
            ("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "")),
            ("b", message("Re: Trip", "Bo", "2026-12-10T09:00:00Z", "<b@x>", "<a@x>")),
        ]);
        let shown = v.w.selected.clone();
        let blocks = v.ui.get_body_blocks();
        let tools = v.ui.get_tools();
        assert_eq!(v.w.entries[0].members.len(),2);
        for active in [true, false] {
            let row = &mut v.w.entries[0];
            row.unread = !active;
            row.flagged = active;
            row.pinned = active;
            v.w.show_detail(0,shown.clone(),&v.ui).unwrap();
            assert_eq!(v.ui.get_ribbon_unread(),!active);
            assert_eq!(v.ui.get_ribbon_flagged(),active);
            assert_eq!(v.ui.get_ribbon_pinned(),active);
            assert!(v.ui.get_body_blocks() == blocks && v.ui.get_tools() == tools);
        }
    }

    #[test]
    fn ribbon_more_fits_at_compact_breakpoints_and_skips_empty_menu() {
        use slint::ComponentHandle;
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.show().unwrap();
        for (width, count) in [(900,14),(950,15)] {
            ui.window().set_size(slint::PhysicalSize::new(width,680));
            slint::platform::update_timers_and_animations();
            let shot = ui.window().take_snapshot().unwrap();
            assert_eq!(ui.get_ribbon_count(),count);
            // The final glyph must have room for the rest of its hit area.
            let w = width as usize;
            let last = (40..82).filter_map(|y| {
                let row = &shot.as_slice()[y*w..(y+1)*w];
                row.iter().rposition(|pixel| *pixel != row[0])
            }).max().unwrap();
            assert!(last < w - 12 && last > w - 90, "last ribbon pixel {last} at {w}");
        }
        // Outside Inbox/Snoozed the same width now fits Undo as well.
        let threshold = ui.get_ribbon_thresholds().row_data(0).unwrap();
        ui.set_ribbon_snooze("".into());
        let commands: Vec<_> = ui.get_ribbon_commands().iter().map(|s| s.to_string()).collect();
        assert_eq!(&commands[13..], ["Print", "Undo"]);
        assert_eq!(ui.get_ribbon_count(), 15);
        assert_eq!(threshold - ui.get_ribbon_thresholds().row_data(0).unwrap(), 47.);
        ui.set_tools(strings(&[]));
        ui.invoke_open_menu("More".into(), 0.);
        assert_eq!(ui.get_flyout().row_count(),0);
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_move_stays_open_when_sync_changes_only_message_state() {
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.ui.show().unwrap();
        update_timers_and_animations();
        v.ui.invoke_open_menu("Move".into(), 120.);
        update_timers_and_animations();
        let tools = v.ui.get_tools();
        let menu = v.ui.get_flyout();
        assert!(menu.iter().any(|item| item == "Move"));
        // Force the detail update past its identical-record early return.
        v.store.mail_action("a", "a", json!({"type":"flag"})).unwrap();
        v.w.refresh(&v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert!(v.run(Lane::Detail));
        update_timers_and_animations();
        assert!(v.ui.get_ribbon_flagged());
        assert!(v.ui.get_tools() == tools);
        assert!(v.ui.get_flyout() == menu);
        sync_tools(&v.ui, &[]);
        update_timers_and_animations();
        assert_eq!(v.ui.get_flyout().row_count(), 0);
        v.ui.hide().unwrap();
    }

    #[test]
    fn ribbon_more_does_not_dim_between_selection_and_detail() {
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        let mut v = View::new(false, &[
            ("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "")),
            ("b", message("Lunch", "Bo", "2026-12-10T09:00:00Z", "<b@x>", "")),
        ]);
        v.ui.show().unwrap();
        v.ui.window().set_size(slint::PhysicalSize::new(900,680));
        let ribbon = |ui: &Desktop| {
            update_timers_and_animations();
            let image = ui.window().take_snapshot().unwrap();
            image.as_bytes()[39*900*4..83*900*4].to_vec()
        };
        let before = ribbon(&v.ui);
        v.w.pick(1,&v.ui).unwrap();
        assert_eq!(v.ui.get_tools().row_count(), 0);
        assert!(ribbon(&v.ui) == before, "ribbon changed during the detail read");
        v.ui.invoke_open_menu("More".into(), 0.);
        assert_eq!(v.ui.get_flyout().row_count(), 0);
        assert!(v.run(Lane::Detail));
        assert!(ribbon(&v.ui) == before);
        v.ui.hide().unwrap();
    }

    #[test]
    fn ribbon_keeps_commands_during_selection_and_conversation_detail_reads() {
        let mut v = View::new(false, &[
            ("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "")),
            ("b", message("Re: Trip", "Bo", "2026-12-10T09:00:00Z", "<b@x>", "<a@x>")),
        ]);
        let check_loading = |ui: &Desktop| {
            assert_eq!(ui.get_tools().row_count(),0);
            assert_eq!(ui.get_ribbon_commands().row_count(),16);
            ui.invoke_open_menu("More".into(),0.);
            assert_eq!(ui.get_flyout().row_count(),0);
        };
        v.w.pick(1,&v.ui).unwrap();
        check_loading(&v.ui);
        assert!(v.run(Lane::Detail));
        assert_eq!(v.ui.get_ribbon_commands().row_count(),16);
        v.w.conversations = true;
        v.w.refresh(&v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert!(v.run(Lane::Detail));
        for _ in 0..2 {
            v.w.pick(0,&v.ui).unwrap();
            check_loading(&v.ui);
            assert!(v.run(Lane::List));
            check_loading(&v.ui);
            assert!(v.run(Lane::Detail));
            assert_eq!(v.ui.get_ribbon_commands().row_count(),16);
        }
    }

    #[test]
    fn ribbon_measures_every_label_threshold_and_mirrors_flyout_anchor() {
        use slint::ComponentHandle;
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.show().unwrap();
        assert_eq!(ui.invoke_menu_start(400., 80.),400.);
        ui.set_rtl(true);
        assert_eq!(ui.invoke_menu_start(400., 80.),264.);
        ui.set_rtl(false);
        for toggled in [false, true] {
            ui.set_ribbon_unread(!toggled);
            ui.set_ribbon_flagged(toggled);
            ui.set_ribbon_pinned(toggled);
            ui.set_ribbon_junk(toggled);
            let thresholds: Vec<_> = ui.get_ribbon_thresholds().iter().collect();
            assert_eq!(thresholds.len(),15);
            for (index, threshold) in thresholds.iter().enumerate() {
                let width = threshold.ceil() as u32 + 1;
                ui.window().set_size(slint::PhysicalSize::new(width,680));
                slint::platform::update_timers_and_animations();
                let shot = ui.window().take_snapshot().unwrap();
                assert_eq!(ui.get_ribbon_labels(),index as i32 + 2,"width {width}");
                let w = width as usize;
                let last = (40..82).filter_map(|y| {
                    let row = &shot.as_slice()[y*w..(y+1)*w];
                    row.iter().rposition(|pixel| *pixel != row[0])
                }).max().unwrap();
                assert!(last < w - 12 && last > w - 60, "More at {last} of {w}");
            }
        }
        ui.hide().unwrap();
    }

    #[test]
    fn ribbon_junk_routes_reports_and_sender_lists_through_account_controls() {
        let mut v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.ui.invoke_open_menu("Junk".into(),0.);
        let menu: Vec<_> = v.ui.get_flyout().iter().map(|s| s.to_string()).collect();
        assert_eq!(menu, ["Junk","Block sender","Never block sender","Junk email options…"]);
        assert!(v.command("Not junk").is_err());
        assert_eq!(v.command("Junk").unwrap().unwrap()["body"]["report"],"junk");
        for (cmd,list) in [("Block sender","blocked"),("Never block sender","safe")] {
            let job = v.command(cmd).unwrap().unwrap();
            assert_eq!(job["op"],"sender");
            assert_eq!(job["body"]["list"],list);
        }
        v.w.folder = v.w.role(crate::junk::ROLE).unwrap();
        v.w.sync_ribbon(&v.ui);
        assert!(v.ui.get_ribbon_junk());
        assert_eq!(v.command("Not junk").unwrap().unwrap()["body"]["report"],"notJunk");
        v.w.folder = "@star".into();
        v.w.sync_ribbon(&v.ui);
        v.ui.invoke_open_menu("Junk".into(),0.);
        assert!(!v.ui.get_flyout().iter().any(|name| name == "Block sender"));
        assert!(v.command("Block sender").is_err());
    }

    #[test]
    fn ribbon_order_collapse_and_render() {
        use slint::ComponentHandle;
        let v = View::new(false, &[("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        let ui = &v.ui;
        ui.show().unwrap();
        let commands: Vec<_> = ui.get_ribbon_commands().iter().map(|s| s.to_string()).collect();
        assert_eq!(commands, ["Compose", "Trash", "Archive", "Sweep", "Move", "Junk", "Report phishing", "Reply", "Quick steps", "Mark read",
                              "Categorize", "Toggle star", "Pin", "Snooze", "Print", "Undo"]);
        for (size, width, count, labels) in [("wide", 2240, 16, 16), ("medium", 1440, 16, 0), ("narrow", 870, 14, 1)] {
            ui.window().set_size(slint::PhysicalSize::new(width, 680));
            for dark in [false, true] {
                ui.set_dark(dark);
                slint::platform::update_timers_and_animations();
                let shot = ui.window().take_snapshot().unwrap();
                assert_eq!(shot.width(), width);
                assert_eq!(ui.get_ribbon_count(), count, "{size}");
                if size == "medium" {
                    assert!((2..16).contains(&ui.get_ribbon_labels()));
                } else {
                    assert_eq!(ui.get_ribbon_labels(), labels, "{size}");
                }
                // With all labels visible the commands should occupy only
                // their natural width, including the trailing More button.
                if size == "wide" {
                    for y in 40..82 {
                        let row = &shot.as_slice()[(y * width) as usize..((y + 1) * width) as usize];
                        assert!(row[1950..].iter().all(|p| *p == row[0]), "wide ribbon stretched");
                    }
                }
                if let Some(dir) = std::env::var_os("BAREED_RIBBON_SHOTS") {
                    let theme = if dark { "dark" } else { "light" };
                    let start = 39 * width as usize * 4;
                    let end = start + 44 * width as usize * 4;
                    image::save_buffer(std::path::Path::new(&dir).join(format!("{size}-{theme}.png")),
                        &shot.as_bytes()[start..end], width, 44, image::ColorType::Rgba8).unwrap();
                }
            }
        }
    }

    #[test]
    fn ribbon_organizer_commands_open_the_right_editor() {
        let mut v = View::new(false, &[]);
        for (command, section) in [("New event", "Calendar"), ("New contact", "People"), ("New task", "Tasks")] {
            v.command("Mail").unwrap();
            v.command(command).unwrap();
            assert_eq!(v.w.section, section);
            assert!(!v.ui.get_form().is_empty());
            v.w.close_form(&v.ui);
        }
    }

    #[test]
    fn imap_archive_rule_uses_the_all_mail_role() {
        let mut v = View::new(false, &[]);
        v.w.accounts[0].folders.push(("Alle".into(), "Alle Nachrichten".into(), "all".into(), false));
        v.ui.set_form("New rule".into());
        v.w.fields = ["File trips", "subject", "equals", "Trip", "move", "Alle Nachrichten"]
            .into_iter().map(|value| field("", value.into())).collect();
        let request = v.w.submit("Save", &v.ui).unwrap().unwrap();
        assert_eq!(request["body"]["actions"][0], json!({"type":"move","value":"Alle","archiveAll":true}));
    }

    #[test]
    fn imap_archive_from_builtin_starred_resolves_each_copy_to_inbox() {
        use crate::provider::{fixtures, imap::remote_key};
        let inbox = "INBOX";
        let all = "[Gmail]/Alle Nachrichten";
        let starred = "[Gmail]/Starred";
        for picked in [inbox, all, starred] {
            let cert = fixtures::cert();
            let state = std::sync::Arc::new(std::sync::Mutex::new(fixtures::ImapState::default()));
            let port = fixtures::imap(cert.server, state.clone());
            let mut v = View::new(false, &[]);
            v.store.save_config("a", &json!({
                "id":"a","provider":"imap","email":"me@x.test","username":"local","password":"fixture",
                "imapHost":"127.0.0.1","imapPort":port,"imapTls":"STARTTLS",
                "smtpHost":"127.0.0.1","smtpPort":1,"smtpTls":"STARTTLS",
                "certificate":cert.pem,"testPinnedTls":true,
                "folders":[{"id":inbox,"name":"Inbox","role":"inbox"},
                    {"id":all,"name":all,"role":"all","virtual":true},
                    {"id":starred,"name":starred,"virtual":true}]
            })).unwrap();
            for (folder, validity, uid) in [(inbox, 42, 7), (all, 99, 12), (starred, 99, 18)] {
                let mut m = message("Trip", "Ann", "2026-12-09T09:00:00Z", "<same@example.test>", "");
                m["folder"] = json!(folder);
                m["flagged"] = json!(true);
                v.store.merge_remote("a", &remote_key(folder, validity, uid), &m, &[]).unwrap();
            }
            v.w.accounts = v.store.accounts().unwrap();
            v.w.folder = "@star".into();
            v.w.refresh(&v.ui).unwrap();
            assert!(v.run(Lane::List));
            assert_eq!(v.rows().len(), 3);
            let index = v.rows().iter().position(|id| v.store.record("a", "Mail", id).unwrap()["folder"] == picked).unwrap();
            v.w.pick(index, &v.ui).unwrap();
            let req = v.command("Archive").unwrap().unwrap();
            let result = crate::jobs::execute(&v.store, "a", req).unwrap();
            assert_eq!(result["messages"], 1, "{picked}");
            let commands = state.lock().unwrap().commands.clone();
            assert_eq!(commands.iter().any(|cmd| cmd.starts_with("UID SEARCH")), picked != inbox);
            if picked == inbox {
                assert!(commands.is_empty());
            }
            let inbox_id = v.store.remote_id("a", &remote_key(inbox, 42, 7)).unwrap().unwrap();
            let pending = v.store.pending("a").unwrap();
            assert_eq!(pending.len(), 1);
            assert_eq!(pending[0].1["message"], inbox_id);
            assert_eq!(pending[0].1["action"]["value"], all);
        }
    }

    #[test]
    fn imap_archive_uses_each_all_folders_search_result_even_before_detail_loads() {
        let mut archived = message("Trip", "Ann", "2026-12-08T09:00:00Z", "<old@x>", "");
        archived["folder"] = json!("Alle");
        let mut v = View::new(false, &[
            ("new", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<new@x>", "")),
            ("old", archived),
        ]);
        let folders = json!([{"id":"Inbox","name":"Inbox","role":"inbox"},
            {"id":"Alle","name":"Alle Nachrichten","role":"all","virtual":true}]);
        v.store.change_folders("a", Some(&folders), None).unwrap();
        v.w.accounts = v.store.accounts().unwrap();
        v.ui.set_search_scope("All folders".into());
        v.ui.set_search("Trip".into());
        for open in ["Alle", "Inbox"] {
            v.w.folder = open.into();
            v.w.search(&v.ui).unwrap();
            assert!(v.run(Lane::List));
            assert_eq!(v.rows(), ["new", "old"]);
            v.w.pick(0, &v.ui).unwrap();
            let change = json!({"type":"move","value":"Alle","archiveAll":true,"inbox":"Inbox"});
            assert_eq!(v.command("Archive"), Ok(Some(json!({"op":"mail","id":"new","body":change}))));
            assert_eq!(move_action(v.w.current(), "Alle"), json!({"type":"move","value":"Alle","archiveAll":true}));
            v.w.pick(1, &v.ui).unwrap();
            assert_eq!(v.command("Archive"), Ok(None));
            assert_eq!(v.ui.get_status(), "This message is already in All Mail.");
        }
    }

    #[test]
    fn replying_after_picking_another_collapsed_conversation_waits_for_its_message() {
        let mut v = View::new(true, &[
            ("a1", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a1@x>", "")),
            ("a2", message("Re: Trip", "Ann", "2026-12-10T09:00:00Z", "<a2@x>", "<a1@x>")),
            ("b1", message("Budget", "Bo", "2026-12-07T09:00:00Z", "<b1@x>", "")),
            ("b2", message("Re: Budget", "Bo", "2026-12-08T09:00:00Z", "<b2@x>", "<b1@x>")),
        ]);
        assert_eq!(v.w.entries.len(), 2, "two collapsed conversations: {:?}", v.rows());
        assert_eq!(v.ui.get_sender(), crate::bidi::safe_identity("Ann").as_str(), "Trip's newest message is shown");
        // Picking Budget's collapsed row lists its messages under it first.
        v.w.pick(1, &v.ui).unwrap();
        // The rows change with the expanded conversation: nothing acts on
        // the rows or the message shown before.
        assert_eq!(v.command("Reply"), Err(LIST_WAIT.into()), "never Trip's message");
        assert_eq!(v.command("Forward"), Err(LIST_WAIT.into()));
        assert_eq!(v.command("Trash"), Err(LIST_WAIT.into()));
        assert!(v.tools().is_empty(), "no actions on the message shown before");
        assert_eq!(v.ui.get_sender(), "", "Trip's message is no longer shown");
        assert!(!v.run(Lane::Detail), "nothing asked for Trip again");
        // The list arrives and asks for Budget's message: replies still wait.
        assert!(v.run(Lane::List));
        assert_eq!(v.rows(), ["a2", "b2", "b2", "b1"]);
        assert_eq!(v.command("Reply"), Err(ITEM_WAIT.into()));
        assert_eq!(v.command("Forward"), Err(ITEM_WAIT.into()));
        assert_eq!(v.command("Trash"), Ok(Some(json!({"op":"conversation","body":{"folder":"Inbox","conversation":v.w.entries[1].conversation,"messages":["b2","b1"],"action":{"type":"move","value":"Trash"}}}))));
        assert!(v.run(Lane::Detail));
        v.command("Reply").unwrap();
        assert_eq!(v.ui.get_form(), "New message");
        assert_eq!((v.w.form_value(0), v.w.form_value(3)), ("bo@x.test".into(), "Re: Re: Budget".into()));
        assert_eq!(v.w.draft_base["replySource"], "b2");
    }

    #[test]
    fn edited_searches_keep_old_rows_inert_until_their_results_even_across_a_dialog() {
        let mut v = View::new(false, &[
            ("q", message("Quarterly report", "Ann", "2026-12-09T09:00:00Z", "<q@x>", "")),
            ("l", message("Lunch", "Lee", "2026-12-10T09:00:00Z", "<l@x>", "")),
        ]);
        assert_eq!(v.rows(), ["l", "q"]);
        // Typed; the search waits for a pause in typing. The rows shown are
        // not its results.
        v.ui.set_search("quarterly".into());
        v.w.search_edited();
        for action in ["Trash", "Archive", "Mark read", "Delete", "Reply", "Forward", "Next page"] {
            assert_eq!(v.command(action), Err(LIST_WAIT.into()), "{action}");
        }
        // A wait asks for the search at once.
        assert!(v.run(Lane::List));
        assert_eq!(v.rows(), ["q"]);
        // A dialog opens before the pause ends: the search is not lost but
        // runs when the dialog closes.
        v.ui.set_search("lunch".into());
        v.w.search_edited();
        v.command("New folder").unwrap();
        assert_eq!(v.ui.get_form(), "New folder");
        v.w.search_due(&v.ui).unwrap();
        assert!(!v.run(Lane::List), "no search while the dialog is open");
        v.w.close_form(&v.ui);
        assert!(v.run(Lane::List), "asked when the dialog closed");
        assert_eq!(v.rows(), ["l"]);
        assert!(v.run(Lane::Detail));
        assert_eq!(v.command("Trash"), Ok(Some(json!({"op":"mail","id":"l","body":{"type":"move","value":"Trash"}}))));
        // A filter that does not parse: the old rows wait, then are cleared.
        v.ui.set_search("before:2026-13-45".into());
        v.w.search_edited();
        assert_eq!(v.command("Trash"), Err(LIST_WAIT.into()));
        v.w.search_due(&v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert!(v.rows().is_empty());
        assert!(!v.ui.get_search_error().is_empty());
        assert_eq!(v.command("Trash"), Err("Select an item first.".into()));
    }

    #[test]
    fn inbox_switches_wait_for_new_rows_and_print_waits_for_their_detail() {
        let mut other = message("Note B", "Bo", "2026-12-02T00:00:00Z", "<b@x>", "");
        other["inferenceClassification"] = json!("other");
        let mut v = View::new(false, &[
            ("a", message("Note A", "Ann", "2026-12-01T00:00:00Z", "<a@x>", "")),
            ("b", other),
        ]);
        assert_eq!(v.rows(), ["a"]);
        assert_eq!((v.ui.get_focused_unread(), v.ui.get_other_unread()), (1, 1));
        v.w.select_inbox_tab("other", &v.ui).unwrap();
        for action in ["Trash", "Print", "Next page", "Always move to Focused"] {
            assert_eq!(v.command(action), Err(LIST_WAIT.into()));
        }
        assert!(v.run(Lane::List));
        assert_eq!(v.rows(), ["b"]);
        assert_eq!(v.command("Print"), Err(ITEM_WAIT.into()));
        assert!(v.run(Lane::Detail));
        assert_eq!(v.command("Print").unwrap().unwrap()["id"], "b");

        v.ui.set_search("subject:Note".into());
        v.w.search(&v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.rows(), ["b", "a"]);
        assert_eq!(v.w.entries[1].tab, "focused");
        v.w.shortcut("Clear search", &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.rows(), ["b"]);

        // Returning to the last shown tab before the next read finishes
        // still waits because the switch cleared its rows.
        v.w.select_inbox_tab("focused", &v.ui).unwrap();
        v.w.select_inbox_tab("other", &v.ui).unwrap();
        assert_eq!(v.command("Delete"), Err(LIST_WAIT.into()));
        assert!(v.run(Lane::List));
        v.w.toggle_focused(false, &v.ui).unwrap();
        assert_eq!(v.command("Print"), Err(LIST_WAIT.into()));
        assert!(v.run(Lane::List));
        assert_eq!(v.rows(), ["b", "a"]);
    }

    #[test]
    fn inbox_cursor_survives_index_migration_and_resets_on_tab_change() {
        let mut v = View::new(false, &[]);
        let start = chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap();
        let mail = (0..2 * (PAGE + 1)).map(|i| {
            let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
            let mut m = message("Note", "Ann", &at, &format!("<{i}@x>"), "");
            m["inferenceClassification"] = json!(if i % 2 == 0 { "focused" } else { "other" });
            (format!("m{i}"), m)
        }).collect();
        v.store.ingest_many("a", mail).unwrap();
        v.store.forget_focused_index().unwrap();
        v.w.refresh(&v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.rows().len(), PAGE);
        assert!(v.w.cursors[1].is_some());
        let fallback = v.store.mail_tab("a", "Inbox", "", 1, false, false, Some("focused"), &|| false).unwrap();
        assert_eq!(fallback.len(), 1);
        assert_eq!(fallback[0].id, "m0");
        assert!(v.store.index_focused().unwrap());
        v.store.ingest("a", "new", message("New", "Bo", "2026-12-11T00:00:00Z", "<new@x>", ""), &[]).unwrap();
        v.command("Next page").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.rows(), ["m0"]);
        v.w.select_inbox_tab("other", &v.ui).unwrap();
        assert_eq!(v.w.page, 0);
        assert!(v.w.cursors.is_empty());
        assert!(v.run(Lane::List));
        assert_eq!(v.rows()[0], format!("m{}", 2 * PAGE + 1));
        v.command("Next page").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.rows(), ["m1"]);
    }

    #[test]
    fn paging_waits_for_each_page_and_back_and_forth_keeps_its_boundaries() {
        let total = crate::store::PAGE * 2 + 5;
        let start = chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap();
        let mail: Vec<(String, Value)> = (0..total)
            .map(|i| {
                let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
                (format!("m{i:03}"), message(&format!("Note {i}"), "Ann", &at, &format!("<{i}@x>"), ""))
            })
            .collect();
        let refs: Vec<(&str, Value)> = mail.iter().map(|(id, m)| (id.as_str(), m.clone())).collect();
        let mut v = View::new(false, &refs);
        let first = v.rows();
        assert_eq!(first.len(), crate::store::PAGE);
        assert!(v.ui.get_has_next());
        // Two quick clicks: the second waits for the page the first asked for.
        v.command("Next page").unwrap();
        assert!(!v.ui.get_has_next() && !v.ui.get_has_prev(), "the buttons wait for the page");
        assert_eq!(v.command("Next page"), Err(LIST_WAIT.into()));
        assert_eq!(v.command("Previous page"), Err(LIST_WAIT.into()));
        assert_eq!(v.w.page, 1);
        assert!(v.run(Lane::List));
        let second = v.rows();
        assert_eq!(second[0], format!("m{:03}", total - 1 - crate::store::PAGE), "page 2 starts after page 1's last row");
        // Back and forth with nothing changed: page 2 is the page it was.
        v.command("Previous page").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.rows(), first);
        v.command("Next page").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.rows(), second);
        // New mail arrives; back on page 1 it shows, its last row moves, and
        // page 2 goes on right after what page 1 shows (see the tests below).
        v.store.ingest("a", "new", message("New", "Bo", "2026-12-11T00:00:00Z", "<new@x>", ""), &[]).unwrap();
        v.command("Previous page").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.rows()[0], "new");
        v.command("Next page").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.rows()[0], first[crate::store::PAGE - 1]);
        // Another view (a search) starts its pages afresh.
        v.ui.set_search("note".into());
        v.w.search(&v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.w.page, 0);
        assert_eq!(v.rows()[0], first[0]);
    }

    /// `count` notes, one a minute; newest first, as the list shows them.
    fn notes(count: usize) -> (Vec<(String, Value)>, Vec<String>) {
        let start = chrono::DateTime::parse_from_rfc3339("2026-12-01T00:00:00Z").unwrap();
        let mail: Vec<(String, Value)> = (0..count)
            .map(|i| {
                let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
                (format!("m{i:03}"), message(&format!("Note {i}"), "Ann", &at, &format!("<{i}@x>"), ""))
            })
            .collect();
        let order = mail.iter().rev().map(|(id, _)| id.clone()).collect();
        (mail, order)
    }
    fn view_of(mail: &[(String, Value)]) -> View {
        let refs: Vec<(&str, Value)> = mail.iter().map(|(id, m)| (id.as_str(), m.clone())).collect();
        View::new(false, &refs)
    }
    /// Reads page 1 again, then page 2: together they are `order`'s first
    /// rows, with no row skipped or repeated.
    fn assert_pages_continue(v: &mut View, order: &[String]) {
        assert_eq!(v.w.page, 1);
        v.command("Previous page").unwrap();
        assert!(v.run(Lane::List));
        let one = v.rows();
        assert_eq!(one.len(), crate::store::PAGE);
        v.command("Next page").unwrap();
        assert!(v.run(Lane::List));
        let both: Vec<String> = one.into_iter().chain(v.rows()).collect();
        assert_eq!(both, order[..both.len()], "pages 1 and 2 continue each other");
        assert_eq!(both.len(), crate::store::PAGE * 2, "page 2 is full");
    }

    #[test]
    fn pages_after_new_mail_continue_right_after_what_page_1_shows() {
        let (mail, mut order) = notes(crate::store::PAGE * 2 + 5);
        let mut v = view_of(&mail);
        v.command("Next page").unwrap();
        assert!(v.run(Lane::List));
        // Two messages arrive while page 2 is shown: page 1 now ends two
        // rows earlier, and page 2 starts with the rows pushed off it.
        for (id, at) in [("new1", "2026-12-11T00:00:00Z"), ("new2", "2026-12-11T00:01:00Z")] {
            v.store.ingest("a", id, message("New", "Bo", at, &format!("<{id}@x>"), ""), &[]).unwrap();
            order.insert(0, id.into());
        }
        assert_pages_continue(&mut v, &order);
        // A refresh of page 1 (not paging back) moves the boundary too.
        v.command("Previous page").unwrap();
        assert!(v.run(Lane::List));
        v.store.ingest("a", "new3", message("New", "Bo", "2026-12-11T00:02:00Z", "<new3@x>", ""), &[]).unwrap();
        order.insert(0, "new3".into());
        v.command("Refresh").unwrap();
        assert!(v.run(Lane::List));
        v.command("Next page").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.rows()[0], order[crate::store::PAGE]);
        assert_pages_continue(&mut v, &order);
    }

    #[test]
    fn pages_after_deleted_mail_continue_right_after_what_page_1_shows() {
        let (mail, mut order) = notes(crate::store::PAGE * 2 + 5);
        let mut v = view_of(&mail);
        v.command("Next page").unwrap();
        assert!(v.run(Lane::List));
        // Moves a message out of the inbox, as Trash does.
        fn trash(v: &View, id: &str) {
            crate::jobs::execute(&v.store, "a", json!({"op":"mail","id":id,"body":{"type":"move","value":"Trash"}})).unwrap();
        }
        // Two of page 1's rows are deleted elsewhere: page 1 now ends two
        // rows later, and page 2 does not repeat them.
        for id in [order[0].clone(), order[10].clone()] {
            trash(&v, &id);
            order.retain(|o| *o != id);
        }
        assert_pages_continue(&mut v, &order);
        // Page 1's last row is deleted: page 2 still starts right after
        // what page 1 now shows.
        let last = order[crate::store::PAGE - 1].clone();
        trash(&v, &last);
        order.retain(|o| *o != last);
        assert_pages_continue(&mut v, &order);
    }

    #[test]
    fn a_refresh_that_takes_up_a_search_edit_starts_its_results_on_page_1() {
        let (mut mail, _) = notes(crate::store::PAGE * 2 + 5);
        mail.push(("odd".into(), message("Quarterly report", "Lee", "2026-11-01T00:00:00Z", "<odd@x>", "")));
        let mut v = view_of(&mail);
        v.command("Next page").unwrap();
        assert!(v.run(Lane::List));
        v.command("Next page").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.w.page, 2);
        // Typed a query with one match; a refresh (a background sync or the
        // Refresh button) comes before the pause in typing ends.
        v.ui.set_search("quarterly".into());
        v.w.search_edited();
        v.command("Refresh").unwrap();
        assert_eq!(v.w.page, 0, "the new query starts on its first page");
        assert!(v.run(Lane::List));
        assert_eq!(v.rows(), ["odd"]);
        assert!(!v.ui.get_has_prev() && !v.ui.get_has_next());
        // The pause ends: the search was already asked for.
        v.w.search_due(&v.ui).unwrap();
        assert!(!v.run(Lane::List));
        assert_eq!(v.rows(), ["odd"]);
        // A refresh with nothing edited keeps the page.
        v.ui.set_search("".into());
        v.w.search(&v.ui).unwrap();
        assert!(v.run(Lane::List));
        v.command("Next page").unwrap();
        assert!(v.run(Lane::List));
        v.command("Refresh").unwrap();
        assert_eq!(v.w.page, 1);
        assert!(v.run(Lane::List));
        assert_eq!(v.rows().len(), crate::store::PAGE);
    }

    #[test]
    fn a_calendar_read_that_fails_leaves_nothing_of_the_month_before_it() {
        let mut v = View::new(false, &[]);
        let today = Local::now().date_naive();
        let at = |h: u32| today.and_hms_opt(h, 0, 0).unwrap().and_local_timezone(Local).unwrap().to_rfc3339();
        crate::jobs::execute(&v.store, "a", json!({"op":"item","kind":"calendar","body":{"title":"Dentist","start":at(9),"end":at(10)}})).unwrap();
        v.command("Calendar").unwrap();
        assert!(v.run(Lane::List));
        assert!(v.ui.get_cal_bars().row_count() > 0);
        v.w.pick_event(0, &v.ui).unwrap();
        assert!(v.tools().contains(&"Edit".to_string()));
        let bar = v.ui.get_cal_bars().row_data(0).unwrap().id.to_string();
        // The next read of the month fails.
        v.command("Refresh").unwrap();
        let (generation, _) = v.w.reader.take(Lane::List).unwrap();
        crate::reader::answer(&mut v.w, &v.ui, Lane::List, generation, Err("The calendar could not be read.".into()));
        assert_eq!(v.ui.get_search_error(), "The calendar could not be read.", "the error shows in the Calendar view");
        assert_eq!(v.ui.get_cal_bars().row_count(), 0);
        assert_eq!(v.ui.get_cal_days().row_count(), 0);
        assert_eq!(v.ui.get_agenda().row_count(), 0);
        assert_eq!(v.ui.get_cal_detail(), "");
        assert_eq!(v.tools(), ["New event"]);
        // A click on where the old event was finds nothing to act on.
        v.w.pick_bar(&bar, 0, &v.ui).unwrap();
        assert_eq!(v.w.selected_id, "", "a stale bar click picks nothing on its own");
        v.w.pick_event(0, &v.ui).unwrap();
        assert_eq!(v.tools(), ["New event"]);
        assert_eq!(v.command("Edit"), Err("Select an item first.".into()));
        assert_eq!(v.command("Delete"), Err("Select an item first.".into()));
        // The next read that works shows the month and clears the error.
        v.command("Refresh").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_search_error(), "");
        assert!(v.ui.get_cal_bars().row_count() > 0);
    }

    #[test]
    fn escape_closes_category_management_and_restores_shortcuts() {
        use slint::{ComponentHandle, platform::{Key, WindowEvent, update_timers_and_animations}};
        let mut v = View::new(false, &[]);
        let ui = &v.ui;
        ui.show().unwrap();
        let weak = ui.as_weak();
        ui.on_close_category_dialog(move || weak.unwrap().set_cat_manage_open(false));
        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        let hits = count.clone();
        ui.on_shortcut(move |_, _, _, _, _| { hits.set(hits.get() + 1); "Handled".into() });
        let press = |text: slint::SharedString| {
            update_timers_and_animations();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
        };
        v.w.open_category_dialog(false, ui);
        press(Key::Escape.into());
        assert!(!ui.get_cat_manage_open());
        press("x".into());
        assert_eq!(count.get(), 1);
        ui.set_cat_menu_open(true);
        press(Key::Escape.into());
        assert!(!ui.get_cat_menu_open());
        press("x".into());
        assert_eq!(count.get(), 2);
        ui.hide().unwrap();
    }

    #[test]
    fn picking_the_focused_child_collapses_previously_open_thread_cards() {
        let mut v = View::new(true, &[
            ("m2", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<m2@x>", "")),
            ("m3", message("Re: Trip", "Bo", "2026-12-10T09:00:00Z", "<m3@x>", "<m2@x>")),
        ]);
        v.w.pick(0, &v.ui).unwrap();
        assert!(v.run(Lane::List) && v.run(Lane::Detail));
        assert_eq!(v.rows(), ["m3", "m3", "m2"]);
        v.w.pick(2, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        // Focus m3 through the thread, leaving m2 expanded below it.
        v.w.thread_pick(0, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        assert_eq!(v.w.selected_id, "m3");
        assert!(v.ui.get_thread_after().row_data(0).unwrap().open);
        let body = v.ui.get_body_blocks();
        v.w.pick(1, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        assert!(v.w.thread_open.is_empty());
        assert!(!v.ui.get_thread_after().row_data(0).unwrap().open);
        assert!(v.ui.get_body_blocks() == body);
        v.w.thread_pick(1, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        assert_eq!(v.w.selected_id, "m2");
    }

    #[test]
    fn a_detail_that_fails_leaves_nothing_of_the_item_before_it() {
        let mut v = View::new(true, &[
            ("a1", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a1@x>", "")),
            ("a2", message("Re: Trip", "Ann", "2026-12-10T09:00:00Z", "<a2@x>", "<a1@x>")),
            ("b", message("Budget", "Bo", "2026-12-08T09:00:00Z", "<b@x>", "")),
        ]);
        // Trip's conversation is shown, its messages as cards.
        assert_eq!(v.ui.get_sender(), crate::bidi::safe_identity("Ann").as_str());
        assert!(!v.ui.get_body().is_empty());
        assert!(v.ui.get_thread_before().row_count() + v.ui.get_thread_after().row_count() > 0);
        assert!(!v.tools().is_empty());
        // Budget is deleted before its detail is read.
        v.w.pick(1, &v.ui).unwrap();
        v.ui.set_reading_chips(model(vec![CategoryChip::default()]));
        v.ui.set_cat_menu_open(true);
        v.store.remove("a", "Mail", "b").unwrap();
        assert!(v.run(Lane::Detail));
        assert!(!v.ui.get_status().is_empty(), "the error is shown");
        assert_eq!((v.ui.get_subject(), v.ui.get_sender(), v.ui.get_info(), v.ui.get_body()), Default::default());
        assert_eq!(v.ui.get_thread_before().row_count() + v.ui.get_thread_after().row_count(), 0);
        assert_eq!(v.ui.get_attachments().row_count(), 0);
        assert_eq!(v.ui.get_reading_chips().row_count(), 0);
        assert!(!v.ui.get_cat_menu_open());
        assert!(v.tools().is_empty());
        assert_eq!(v.command("Reply"), Err("Select an item first.".into()));
        assert!(v.w.attachment_job(0, None).is_none());
    }

    #[test]
    fn structured_text_is_ready_before_images_and_block_restores_the_same_rows() {
        let mut mail = message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", "");
        let html = r#"<table><tr><td>Headline</td></tr></table><img src="https://example.test/hero">"#;
        mail["html"] = json!(crate::provider::mime::safe_html(html));
        mail["pictureHtml"] = json!(crate::provider::mime::picture_html(html));
        let mut v = View::new(false, &[("a", mail)]);
        // Only the reader answer has run. No permission lookup or decode yet.
        let text = v.ui.get_body_blocks();
        assert_eq!(text.row_count(), 1);
        assert_eq!(crate::pictures::mail::texts(&text.row_data(0).unwrap())[0].label, "Headline");
        let job = v.picture_job.take().unwrap();
        crate::pictures::render_granted_fixture(&mut v.w, &v.ui, job);
        let with_image = v.ui.get_body_blocks();
        assert_eq!(with_image.row_count(), 1);
        let shown = crate::pictures::mail::items(&with_image.row_data(0).unwrap());
        assert!(shown.iter().any(|i| i.kind == 3 && i.picture.size().width > 0), "the picture joined the page");
        assert!(shown.iter().any(|i| i.label == "Headline"));
        v.w.refresh(&v.ui).unwrap();
        assert!(v.run(Lane::List) && v.run(Lane::Detail));
        assert!(v.ui.get_body_blocks() == with_image, "no interim repaint during refresh");
        v.command("Block pictures").unwrap();
        assert!(v.ui.get_body_blocks() == text, "hide remote pixels immediately");
        assert!(v.run(Lane::Detail));
        assert!(v.ui.get_body_blocks() == text);
        let job = v.picture_job.take().unwrap();
        crate::pictures::render_local(&mut v.w, &v.ui, &job.html);
        assert!(v.ui.get_blocked_pictures());
        assert!(v.ui.get_body_blocks() == text);
    }

    #[test]
    fn the_picture_banner_arrives_with_the_message() {
        let mut mail = message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", "");
        let html = r#"<table><tr><td>Headline</td></tr></table><img src="https://example.test/hero">"#;
        mail["html"] = json!(crate::provider::mime::safe_html(html));
        mail["pictureHtml"] = json!(crate::provider::mime::picture_html(html));
        let mut v = View::new(false, &[("a", mail)]);
        // Nothing asks before downloading: no banner, and none is invented.
        assert!(!v.ui.get_blocked_pictures());
        v.store.set_ask_before_pictures(true).unwrap();
        v.w.open_row(0, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        // Only the reader has answered. The picture worker has not run, and
        // the banner is already there with the text: the page will not move.
        assert!(v.picture_job.is_some());
        assert!(v.ui.get_blocked_pictures());
        assert_eq!(v.ui.get_picture_block_reason(), "privacy");
        assert_eq!(v.ui.get_picture_sender().as_str(), crate::bidi::safe_address("studio@x.test"));
        assert_eq!(v.ui.get_body_blocks().row_count(), 1);
    }

    #[test]
    fn large_table_with_only_a_blocked_pixel_keeps_rich_or_paged_text() {
        // More runs of text than the layout takes on.
        let row = format!("<tr>{}</tr>", "<td>Price</td>".repeat(4));
        let html = format!(r#"<table>{}</table><img src="https://example.test/pixel">"#, row.repeat(140));
        for rich in [true, false] {
            let mut mail = message("Table", "Studio", "2026-12-09T09:00:00Z", "<a@x>", "");
            mail["body"]["content"] = json!("x".repeat(9000));
            if rich { mail["html"] = json!(crate::provider::mime::safe_html(&html)); }
            mail["pictureHtml"] = json!(crate::provider::mime::picture_html(&html));
            let mut v = View::new(false, &[("a", mail)]);
            assert_eq!(v.ui.get_rich(), rich);
            assert_eq!(v.ui.get_body_blocks().row_count(), 0);
            let job = v.picture_job.take().unwrap();
            crate::pictures::render_local(&mut v.w, &v.ui, &job.html);
            assert!(v.ui.get_blocked_pictures());
            assert_eq!(v.ui.get_body_blocks().row_count(), 0);
            assert_eq!(v.ui.get_rich(), rich);
            assert_eq!(v.ui.get_text_next(), !rich);
        }
    }

    #[test]
    fn blocking_or_losing_the_last_picture_restores_plain_text_paging() {
        let mut mail = message("Long", "Ann", "2026-12-10T09:00:00Z", "<a@x>", "");
        mail["body"]["content"] = json!("x".repeat(9000));
        let mut v = View::new(false, &[("a", mail)]);
        assert!(v.ui.get_text_next() && !v.ui.get_rich());
        for action in ["empty layout", "Block pictures"] {
            v.ui.set_body_blocks(model(vec![crate::BodyBlock::default()]));
            v.ui.set_text_next(false);
            v.w.picture_version = Some([1; 32]);
            if action == "Block pictures" {
                v.command(action).unwrap();
                assert!(v.w.picture_version.is_none());
            } else {
                let html = r#"<img width="1" src="https://example.test/pixel">"#;
                crate::pictures::render_local(&mut v.w, &v.ui, html);
                assert!(v.ui.get_blocked_pictures());
            }
            assert_eq!(v.ui.get_body_blocks().row_count(), 0);
            assert!(v.ui.get_text_next());
        }
        assert!(v.run(Lane::Detail));
        assert!(v.ui.get_text_next());
    }

    #[test]
    fn picture_actions_wait_on_loading_and_failed_detail_clears_picture_state() {
        let mut v = View::new(false, &[
            ("a", message("First", "Ann", "2026-12-10T09:00:00Z", "<a@x>", "")),
            ("b", message("Second", "Bo", "2026-12-09T09:00:00Z", "<b@x>", "")),
        ]);
        // Simulate pictures already displayed on message "a".
        v.ui.set_body_blocks(model(vec![crate::BodyBlock::default()]));
        v.ui.set_blocked_pictures(true);
        v.ui.set_trusted_pictures(true);
        v.ui.set_known_sender(true);
        // Picking "b" starts a detail read: picture actions wait for "b".
        v.w.pick(1, &v.ui).unwrap();
        assert!(v.w.detail_pending());
        for action in ["Download pictures", "Always allow pictures", "Block pictures"] {
            assert_eq!(v.command(action), Err(ITEM_WAIT.into()), "{action}");
        }
        // If "b" fails to load, every piece of "a"'s picture UI is cleared.
        v.store.remove("a", "Mail", "b").unwrap();
        assert!(v.run(Lane::Detail));
        assert!(!v.w.detail_pending());
        assert_eq!(v.ui.get_body_blocks().row_count(), 0);
        assert!(!v.ui.get_blocked_pictures());
        assert!(!v.ui.get_trusted_pictures());
        assert!(!v.ui.get_known_sender());
        for action in ["Download pictures", "Always allow pictures", "Block pictures"] {
            assert_eq!(v.command(action), Err("Select an item first.".into()), "{action}");
        }
        // While a new search is pending, picture actions wait for the list.
        v.w.pick(0, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        v.ui.set_search("second".into());
        v.w.search_edited();
        for action in ["Download pictures", "Always allow pictures", "Block pictures"] {
            assert_eq!(v.command(action), Err(LIST_WAIT.into()), "{action}");
        }
    }

    #[test]
    fn handoff_retry_and_cancel_retire_previous_attempts() {
        let mut v = View::new(false, &[]);
        v.w.google_setup(&v.ui);
        use crate::provider::oauth::tests::pending_browser;
        use std::{net::TcpStream, time::Duration};
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let (busy, _other) = std::sync::mpsc::sync_channel(0);
        let queues = crate::WorkQueues { inspect: tx.clone(), sign_in: tx, local: busy.clone(), provider: busy.clone(), toggles: busy };
        let start = |v: &mut View| {
            let job = v.w.submit("Sign in with Google", &v.ui);
            crate::dispatch(&queues, &mut v.w, &v.ui, job);
            assert!(v.ui.get_sign_in_status().contains("browser"));
            rx.try_recv().unwrap()
        };
        let first = start(&mut v);
        let (old, waiting) = pending_browser(first.sign_in.unwrap());
        let _idle = TcpStream::connect(old).unwrap();
        let second = start(&mut v);
        assert_ne!(first.form, second.form);
        assert!(waiting.join().unwrap().unwrap_err().contains("cancelled"));
        assert!(TcpStream::connect_timeout(&old, Duration::from_millis(200)).is_err());
        let (new, waiting) = pending_browser(second.sign_in.unwrap());
        let _idle = TcpStream::connect(new).unwrap();
        v.w.finish_sign_in(first.form, Err("old error".into()), &v.ui);
        assert!(v.ui.get_busy() && v.ui.get_sign_in_status().contains("browser"));
        v.w.submit("Cancel", &v.ui).unwrap();
        assert_ne!(second.form, v.w.form_version);
        assert!(waiting.join().unwrap().unwrap_err().contains("cancelled"));
        assert!(TcpStream::connect_timeout(&new, Duration::from_millis(200)).is_err());
        v.w.finish_sign_in(second.form, Ok(json!({"account":"late"})), &v.ui);
        assert!(v.ui.get_form().is_empty() && v.ui.get_sign_in_status().is_empty());
        assert!(!v.ui.get_busy());
    }

    #[test]
    fn handoff_microsoft_continue_retires_busy_attempt_in_both_forms() {
        let mut v = View::new(false, &[]);
        for advanced in [false, true] {
            v.command("Add account").unwrap();
            v.w.fields[0].value = "me@outlook.com".into();
            if advanced {
                v.w.submit("Advanced setup", &v.ui).unwrap();
            }
            assert!(v.w.begin_sign_in(&v.ui));
            v.ui.set_busy(true);
            let first = v.w.sign_in.clone().unwrap();
            let job = v.w.submit("Continue", &v.ui).unwrap().unwrap();
            assert_eq!(job["body"]["provider"], "outlook");
            assert!(first.cancelled());
            v.w.submit("Cancel", &v.ui).unwrap();
        }
    }

    #[test]
    fn handoff_view_changes_cannot_hide_errors_or_success() {
        let mut v = View::new(false, &[]);
        v.w.google_setup(&v.ui);
        assert!(v.w.begin_sign_in(&v.ui));
        v.w.view_version += 1;
        v.w.finish_sign_in(v.w.form_version, Err("Google did not share a verified email address.".into()), &v.ui);
        v.ui.set_status("Unrelated update".into());
        assert!(v.ui.get_sign_in_status().contains("verified email"));
        crate::setup_hint(&v.ui);
        assert!(v.ui.get_sign_in_status().contains("Bareed Setup"));
        crate::close_hint(&v.ui);
        assert!(v.ui.get_sign_in_status().contains("Cancel"));
        assert_eq!(v.ui.get_form(), "Google");
        assert!(!v.ui.get_busy());
        assert!(v.w.begin_sign_in(&v.ui));
        let id = v.store.connect_account(json!({"provider":"imap","email":"new@example.test","username":"new@example.test"})).unwrap();
        v.w.view_version += 1;
        v.w.finish_sign_in(v.w.form_version, Ok(json!({"account":id})), &v.ui);
        assert!(v.ui.get_form().is_empty());
        assert!(v.run(Lane::List));
        assert!(v.w.accounts.iter().any(|a| a.id == id));
    }

    #[test]
    fn google_setup_offers_browser_and_password_for_both_domains_and_advanced_setup() {
        let mut v = View::new(false, &[]);
        for domain in ["gmail.com", "googlemail.com", "example.test"] {
            v.command("Add account").unwrap();
            let email = format!("me@{domain}");
            v.w.fields[0].value = email.clone().into();
            if domain == "example.test" {
                v.w.submit("Advanced setup", &v.ui).unwrap();
                v.w.fields[0].value = "Google".into();
            }
            v.w.submit("Continue", &v.ui).unwrap();
            assert_eq!(v.ui.get_form(), "Google");
            assert_eq!(v.w.fields.len(), 1);
            let job = v.w.submit("Sign in with Google", &v.ui).unwrap().unwrap();
            assert_eq!(job["body"], json!({"provider":"imap","google":true,"loginHint":email}));
            v.w.submit("Use an app password instead", &v.ui).unwrap();
            assert_eq!(v.ui.get_form(), "IMAP / SMTP");
            assert_eq!(v.w.setup_values()["imapHost"], "imap.gmail.com");
            assert!(v.w.fields[1].secret);
            v.w.submit("Cancel", &v.ui).unwrap();
        }
    }

    #[test]
    fn compose_submit_captures_unreported_body_edit_before_building_plan() {
        let mut v = View::new(false, &[
            ("a", message("Hello", "Ann", "2026-12-10T09:00:00Z", "<a@x>", "")),
        ]);
        v.command("Compose").unwrap();
        assert_eq!(v.ui.get_form(), "New message");
        let pic = crate::attachments::stage("pic.png", vec![1, 2, 3]);
        let pic_id = pic.id.clone();
        v.w.attaching = 1;
        v.w.add_picture(v.w.form_version, 0, Ok(Some(pic)), &v.ui);
        assert_eq!(v.w.compose_files.len(), 1);
        assert!(v.ui.get_editor_body().contains("[Picture]"));
        // User deletes the picture placeholder without body_edited firing first,
        // then submits (as Ctrl+Enter or clicking Send does).
        v.ui.set_editor_body("Plain text only".into());
        let job = v.w.submit("Send", &v.ui).unwrap().unwrap();
        assert_eq!(job["op"], "send");
        assert_eq!(job["body"]["attachmentPlan"], json!([]));
        assert!(!v.w.compose_files.iter().any(|f| f.id == pic_id));
    }

    #[test]
    fn junk_email_options_opens_for_current_account_from_mail_view_and_restores_shortcuts() {
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle,
        };
        let mut v = View::new(
            false,
            &[("m1", message("Promo", "Spam", "2026-12-10T09:00:00Z", "<m1@x>", ""))],
        );
        // Add a second account and configure distinct blocked/safe senders on each.
        let folders: Vec<Value> = ["inbox", "trash", "archive", "junk"]
            .iter()
            .map(|r| json!({"id":title(r),"name":title(r),"role":r}))
            .collect();
        v.store
            .save_config(
                "a",
                &json!({"id":"a","email":"me@x.test","provider":"imap","folders":folders}),
            )
            .unwrap();
        v.store
            .set_junk_senders(
                "a",
                &crate::junk::Senders {
                    blocked: vec!["spam-a@x.test".into()],
                    safe: vec!["safe-a@x.test".into()],
                },
            )
            .unwrap();
        v.store
            .save_config(
                "b",
                &json!({"id":"b","email":"work@x.test","provider":"imap","folders":folders}),
            )
            .unwrap();
        v.store
            .set_junk_senders(
                "b",
                &crate::junk::Senders {
                    blocked: vec!["spam-b@x.test".into()],
                    safe: vec!["safe-b@x.test".into()],
                },
            )
            .unwrap();
        v.store
            .ingest("b", "mb1", message("Work", "Boss", "2026-12-10T10:00:00Z", "<mb1@x>", ""), &[])
            .unwrap();
        let accounts = v.store.accounts().unwrap();
        v.w.set_accounts(accounts, vec![], &v.ui);
        v.w.refresh(&v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert!(v.run(Lane::Detail));

        // Mail view More menu includes "Junk email options…" right alongside Junk actions.
        v.ui.invoke_open_menu("More".into(), 0.);
        assert!(v.ui.get_flyout().iter().any(|item| item == "Junk"));
        assert!(v.ui.get_flyout().iter().any(|item| item == "Junk email options…"));
        v.command("Junk email options…").unwrap();
        assert_eq!(v.ui.get_form(), "Junk email");
        assert_eq!(v.ui.get_form_title(), "Junk email for me@x.test");
        assert_eq!(v.w.form_value(0), "spam-a@x.test");
        assert_eq!(v.w.form_value(1), "safe-a@x.test");

        // Escape closes the Junk email dialog via shortcuts and restores shortcut focus.
        let ui = &v.ui;
        ui.show().unwrap();
        let weak = ui.as_weak();
        let count = std::rc::Rc::new(std::cell::Cell::new(0));
        let hits = count.clone();
        ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
            let ui = weak.unwrap();
            let mode = ui.get_mode().to_string();
            let form = ui.get_form().to_string();
            let ctx = crate::shortcuts::Context {
                mode: &mode,
                form: &form,
                typing,
                searching: false,
                help: false,
                mac: false,
            };
            let press = crate::shortcuts::Press { text: &text, ctrl, shift, alt };
            let cmd = crate::shortcuts::command(press, &ctx).unwrap_or("");
            if cmd == "Cancel" {
                ui.set_form("".into());
            } else {
                hits.set(hits.get() + 1);
            }
            cmd.into()
        });
        let press = |text: slint::SharedString| {
            update_timers_and_animations();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
        };
        press(Key::Escape.into());
        assert_eq!(ui.get_form(), "");
        press("r".into());
        assert_eq!(count.get(), 1, "shortcuts focus must be restored after closing Junk email dialog");
        ui.hide().unwrap();

        // Switching accounts opens Junk email options… for the newly selected account.
        let b_idx = v.w.accounts.iter().position(|a| a.id == "b").unwrap();
        v.w.switch_account(b_idx, &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert!(v.run(Lane::Detail));
        v.command("Junk email options…").unwrap();
        assert_eq!(v.ui.get_form(), "Junk email");
        assert_eq!(v.ui.get_form_title(), "Junk email for work@x.test");
        assert_eq!(v.w.form_value(0), "spam-b@x.test");
        assert_eq!(v.w.form_value(1), "safe-b@x.test");
        v.w.close_form(&v.ui);

        // Even in an empty folder (no message selected), Mail toolbar offers Junk email options….
        let archive_idx = v
            .w
            .sidebar()
            .iter()
            .position(|(id, _, _)| id == "Archive")
            .unwrap();
        v.w.pick_folder(archive_idx, &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert!(v.rows().is_empty());
        assert!(v.tools().contains(&"Junk email options…".to_string()));
        v.command("Junk email options…").unwrap();
        assert_eq!(v.ui.get_form(), "Junk email");
        assert_eq!(v.ui.get_form_title(), "Junk email for work@x.test");
        v.w.close_form(&v.ui);

        // Settings per-account row must NOT contain a "Junk email" button.
        let slint = include_str!("ui/desktop.slint");
        let settings_start = slint.find(r#"if root.mode=="Settings":"#).unwrap();
        let settings_block = &slint[settings_start..settings_start + 1500];
        assert!(
            !settings_block.contains(r#"account-setting("Junk email""#),
            "Settings per-account row must not include a Junk email button"
        );
    }

    #[test]
    fn calendar_view_preference_persists_across_restarts_and_store_range_respects_hidden() {
        let tmp = tempfile::tempdir().unwrap();
        {
            let s = Store::open(tmp.path()).unwrap();
            assert_eq!(s.calendar_view().unwrap(), CalendarView::Month);
            for view in [
                CalendarView::Day,
                CalendarView::WorkWeek,
                CalendarView::Week,
                CalendarView::Agenda,
                CalendarView::Month,
            ] {
                s.set_calendar_view(view).unwrap();
                assert_eq!(s.calendar_view().unwrap(), view);
            }
            s.set_calendar_view(CalendarView::WorkWeek).unwrap();
            s.set_calendars(
                "a",
                &json!([
                    {"id": "c1", "name": "Work", "color": "lightBlue", "canEdit": true, "isDefaultCalendar": true},
                    {"id": "c2", "name": "Private", "color": "lightGreen", "canEdit": true, "isDefaultCalendar": false}
                ]),
            )
            .unwrap();
            s.show_calendar("a", "c2", false).unwrap();
            s.save_item(
                "a",
                "calendar",
                json!({
                    "id": "e1",
                    "calendarId": "c1",
                    "subject": "Weekly sync",
                    "start": {"dateTime": "2026-12-28T09:00:00Z"},
                    "end": {"dateTime": "2026-12-28T10:00:00Z"},
                    "recurrence": {
                        "pattern": {"type": "weekly", "interval": 1, "daysOfWeek": ["monday"]},
                        "range": {"type": "noEnd", "startDate": "2026-12-28"}
                    }
                }),
            )
            .unwrap();
            s.save_item(
                "a",
                "calendar",
                json!({
                    "id": "e2",
                    "calendarId": "c2",
                    "subject": "Hidden",
                    "start": {"dateTime": "2027-01-04T11:00:00Z"},
                    "end": {"dateTime": "2027-01-04T12:00:00Z"}
                }),
            )
            .unwrap();
        }
        // Reopen store and verify preference + range query across year boundary
        let reopened = Store::open(tmp.path()).unwrap();
        assert_eq!(reopened.calendar_view().unwrap(), CalendarView::WorkWeek);
        let d = |y, m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap();
        let r = reopened
            .calendar_range("a", d(2026, 12, 28), d(2027, 1, 11), d(2027, 1, 1), "", &|| false)
            .unwrap();
        assert!(r.day(d(2026, 12, 28)).unwrap().events.iter().any(|e| e.subject == "Weekly sync"));
        assert!(r.day(d(2027, 1, 4)).unwrap().events.iter().any(|e| e.subject == "Weekly sync"));
        assert!(!r.day(d(2027, 1, 4)).unwrap().events.iter().any(|e| e.subject == "Hidden"));
        assert!(r.mini_event_days.contains(&d(2027, 1, 4)));
    }

    #[test]
    fn calendar_view_switching_time_grid_overlap_slot_create_and_agenda_paging() {
        let mut v = View::new(false, &[]);
        let today = Local::now().date_naive();
        let at = |d: NaiveDate, h: u32, m: u32| {
            d.and_hms_opt(h, m, 0)
                .unwrap()
                .and_local_timezone(Local)
                .earliest()
                .unwrap()
                .to_rfc3339()
        };
        // Two overlapping timed events today, one all-day event today, and one event 45 days ahead.
        crate::jobs::execute(
            &v.store,
            "a",
            json!({"op":"item","kind":"calendar","body":{"title":"Standup","start":at(today, 9, 0),"end":at(today, 10, 0),"location":"Room A"}}),
        )
        .unwrap();
        crate::jobs::execute(
            &v.store,
            "a",
            json!({"op":"item","kind":"calendar","body":{"title":"Design review","start":at(today, 9, 30),"end":at(today, 10, 30),"location":"Room B"}}),
        )
        .unwrap();
        crate::jobs::execute(
            &v.store,
            "a",
            json!({"op":"item","kind":"calendar","body":{"title":"Company holiday","start":at(today, 0, 0),"end":at(today + chrono::Duration::days(1), 0, 0),"allDay":true}}),
        )
        .unwrap();
        let later = today + chrono::Duration::days(45);
        crate::jobs::execute(
            &v.store,
            "a",
            json!({"op":"item","kind":"calendar","body":{"title":"Quarterly offsite","start":at(later, 10, 0),"end":at(later, 12, 0),"location":"HQ"}}),
        )
        .unwrap();

        // Start in Month view
        v.command("Calendar").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_cal_view(), "month");
        assert_eq!(v.ui.get_cal_days().row_count(), 42);
        assert!(v.ui.get_cal_bars().row_count() >= 3);
        assert_eq!(v.ui.get_mini_days().row_count(), 42);

        // Switch to Day view
        v.w.set_calendar_view(CalendarView::Day, &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_cal_view(), "day");
        assert_eq!(v.ui.get_cal_title(), today.format("%-d %B %Y").to_string());
        assert_eq!(v.ui.get_cal_cols().row_count(), 1);
        assert_eq!(v.ui.get_cal_allday().row_count(), 1);
        assert_eq!(v.ui.get_cal_blocks().row_count(), 2);
        assert_eq!(v.ui.get_cal_now_col(), 0, "now line sits on today's column");
        assert!(v.ui.get_cal_scroll_y() >= 364.0, "scrolled near 8:00 or current time");
        let b0 = v.ui.get_cal_blocks().row_data(0).unwrap();
        let b1 = v.ui.get_cal_blocks().row_data(1).unwrap();
        assert_eq!((b0.cols, b1.cols), (2, 2));
        assert_ne!(b0.col, b1.col, "overlapping blocks placed side by side");

        // Clicking a timed block opens the same event details as Month view
        v.w.pick_calendar_event(&b0.id, &b0.date, &v.ui).unwrap();
        assert_eq!(v.ui.get_cal_picked(), b0.id);
        assert!(v.ui.get_agenda_picked() >= 0);
        assert!(v.tools().contains(&"Edit".to_string()));
        assert!(v.tools().contains(&"Delete".to_string()));

        // Clicking an empty slot opens the event form prefilled at that hour
        v.w.create_event_at(0, 14, &v.ui).unwrap();
        assert_eq!(v.ui.get_form(), "Event");
        assert_eq!(v.w.fields[1].value, today.format("%Y-%m-%d").to_string());
        assert_eq!(v.w.fields[2].value, "14:00");
        assert_eq!(v.w.fields[4].value, "15:00");
        v.w.submit("Cancel", &v.ui).unwrap();
        assert!(v.run(Lane::List));

        // Switch to Work week (5 columns Mon-Fri) and Week (7 columns Mon-Sun)
        v.w.set_calendar_view(CalendarView::WorkWeek, &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_cal_view(), "work-week");
        assert_eq!(v.ui.get_cal_cols().row_count(), 5);

        v.w.set_calendar_view(CalendarView::Week, &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_cal_view(), "week");
        assert_eq!(v.ui.get_cal_cols().row_count(), 7);

        // Switch to Agenda: initial 30 days shows today's group (1 header + 3 events = 4 rows), omitting empty days
        v.w.set_calendar_view(CalendarView::Agenda, &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_cal_view(), "agenda");
        assert_eq!(v.ui.get_cal_agenda_days(), 30);
        assert_eq!(v.ui.get_cal_agenda_rows().row_count(), 4);
        assert!(v.ui.get_cal_agenda_rows().row_data(0).unwrap().is_header);
        assert!(v.ui.get_cal_agenda_rows().row_data(0).unwrap().is_today);

        // Load more extends Agenda to 60 days and includes the +45d event
        v.w.load_more_agenda(&v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_cal_agenda_days(), 60);
        assert_eq!(v.ui.get_cal_agenda_rows().row_count(), 6);
        let offsite = v.ui.get_cal_agenda_rows().row_data(5).unwrap();
        assert_eq!(offsite.title, "Quarterly offsite");
        v.w.pick_calendar_event(&offsite.id, &offsite.date, &v.ui).unwrap();
        assert_eq!(v.ui.get_cal_picked(), offsite.id);

        // Empty Agenda state when search matches nothing
        v.ui.set_search("nonexistent-xyz".into());
        v.w.search(&v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_cal_agenda_rows().row_count(), 0);
    }

    #[test]
    fn calendar_mini_month_year_picker_and_keyboard_navigation() {
        let mut v = View::new(false, &[]);
        // Seed an event in July 2030
        v.store
            .save_item(
                "a",
                "calendar",
                json!({
                    "id": "future-2030",
                    "subject": "World Cup Watch",
                    "start": {"dateTime": "2030-07-15T18:00:00Z"},
                    "end": {"dateTime": "2030-07-15T20:00:00Z"}
                }),
            )
            .unwrap();
        v.command("Calendar").unwrap();
        assert!(v.run(Lane::List));
        let start_anchor = v.w.anchor;

        // Stepping mini-month advances mini_anchor without moving main view anchor
        v.w.mini_shift_month(1, &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.w.anchor, start_anchor);
        assert_eq!(v.w.mini_anchor, calendar::shift_month(calendar::first_of_month(start_anchor), 1));

        // Open year picker, reject invalid year, jump to 2030, and pick July
        v.w.mini_toggle_picker(&v.ui);
        assert!(v.ui.get_mini_picker_open());
        assert!(v.w.mini_jump_year("not-a-year", &v.ui).is_err());
        assert!(v.w.mini_jump_year("1800", &v.ui).is_err());
        v.w.mini_jump_year("2030", &v.ui).unwrap();
        assert_eq!(v.ui.get_mini_picker_year(), "2030");
        v.w.mini_shift_year(1, &v.ui);
        assert_eq!(v.ui.get_mini_picker_year(), "2031");
        v.w.mini_shift_year(-1, &v.ui);
        assert_eq!(v.ui.get_mini_picker_year(), "2030");
        v.w.mini_pick_month(7, &v.ui).unwrap();
        assert!(!v.ui.get_mini_picker_open());
        assert!(v.run(Lane::List));
        assert_eq!((v.w.anchor.year(), v.w.anchor.month()), (2030, 7));
        // A year typed but not yet submitted still applies to a month click,
        // even if a background refresh lands while it is being typed.
        v.w.mini_toggle_picker(&v.ui);
        v.ui.set_mini_picker_year("2042".into());
        v.w.redraw_mini_days(&v.ui);
        assert_eq!(v.ui.get_mini_picker_year(), "2042");
        v.w.mini_pick_month(3, &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!((v.w.anchor.year(), v.w.anchor.month()), (2042, 3));
        v.w.mini_toggle_picker(&v.ui);
        v.ui.set_mini_picker_year("2030".into());
        v.w.mini_pick_month(7, &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!((v.w.anchor.year(), v.w.anchor.month()), (2030, 7));
        assert_eq!(v.ui.get_cal_title(), "July 2030");
        // Mini-month marks July 15, 2030 with an event dot
        let has_dot = (0..42).any(|i| {
            let d = v.ui.get_mini_days().row_data(i).unwrap();
            d.label == "15" && d.in_month && d.has_events
        });
        assert!(has_dot, "mini-month marks July 15 2030 with an event dot");

        // Clicking a mini-month day moves main view directly to that day
        let idx_15 = (0..42)
            .find(|&i| {
                let d = v.ui.get_mini_days().row_data(i).unwrap();
                d.label == "15" && d.in_month
            })
            .unwrap();
        v.w.mini_pick_day(idx_15, &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.w.day, NaiveDate::from_ymd_opt(2030, 7, 15).unwrap());

        // Keyboard shortcuts switch views and step dates
        v.w.shortcut("Calendar day", &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_cal_view(), "day");
        assert_eq!(v.ui.get_cal_title(), "15 July 2030");

        v.w.shortcut("Next period", &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.w.day, NaiveDate::from_ymd_opt(2030, 7, 16).unwrap());

        v.w.shortcut("Previous day", &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.w.day, NaiveDate::from_ymd_opt(2030, 7, 15).unwrap());

        v.w.shortcut("Next week", &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.w.day, NaiveDate::from_ymd_opt(2030, 7, 22).unwrap());

        v.w.shortcut("Calendar week", &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_cal_view(), "week");
        assert_eq!(v.ui.get_cal_title(), "22–28 July 2030");

        v.w.shortcut("Today", &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.w.day, Local::now().date_naive());
    }

    #[test]
    fn actions_are_blocked_and_hidden_on_expanded_occurrences_including_first() {
        let mut v = View::new(false, &[]);
        // Switch account provider to outlook in the store so RSVP would normally be eligible.
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        let start_day = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        v.store
            .save_item(
                "a",
                "calendar",
                json!({
                    "id": "rec-master",
                    "subject": "Team Sync",
                    "isOrganizer": false,
                    "responseRequested": true,
                    "start": {"dateTime": "2026-12-14T10:00:00", "timeZone": "UTC"},
                    "end": {"dateTime": "2026-12-14T11:00:00", "timeZone": "UTC"},
                    "recurrence": {
                        "pattern": {"type": "daily", "interval": 1},
                        "range": {"type": "endDate", "startDate": "2026-12-14", "endDate": "2026-12-16", "recurrenceTimeZone": "UTC"}
                    }
                }),
            )
            .unwrap();
        v.command("Calendar").unwrap();
        assert!(v.run(Lane::List));
        // Jump to Dec 14, 2026 in Week view
        v.w.anchor = start_day;
        v.w.day = start_day;
        v.w.set_calendar_view(CalendarView::Week, &v.ui).unwrap();
        assert!(v.run(Lane::List));

        // Check BOTH the FIRST occurrence (Dec 14) and a LATER occurrence (Dec 15)
        for day in [start_day, NaiveDate::from_ymd_opt(2026, 12, 15).unwrap()] {
            let expected_id = format!("rec-master@{}", day.format("%Y-%m-%d"));
            v.w.pick_calendar_event(&expected_id, &day.format("%Y-%m-%d").to_string(), &v.ui).unwrap();
            assert_eq!(v.w.selected_id, expected_id, "never carries master ID silently");
            assert!(calendar::is_expanded_occurrence(&v.w.selected));
            assert_eq!(v.tools(), vec!["New event"], "Edit and Delete hidden for expanded occurrence");
            assert!(!v.ui.get_cal_can_categorize(), "Categorize hidden for expanded occurrence");
            assert!(!v.ui.get_cal_invite(), "RSVP hidden for expanded occurrence");
            for action in ["Edit", "Delete", "Categorize", "Accept", "Tentative", "Decline"] {
                let err = v.command(action).unwrap_err();
                assert!(err.contains("recurring series"), "{action}: {err}");
            }
            let err = v.w.toggle_category("Work", true, &v.ui).unwrap_err().to_string();
            assert!(err.contains("recurring series"), "toggle_category: {err}");
            assert_eq!(v.ui.get_form(), "", "no modal opened for blocked actions");
            assert!(!v.ui.get_cat_menu_open());
        }
        // Master record remains intact in store.
        assert!(v.store.record("a", "calendar", "rec-master").is_ok());
    }

    #[test]
    fn work_week_snaps_weekends_and_arrows_skip_saturday_and_sunday() {
        let mut v = View::new(false, &[]);
        let fri = NaiveDate::from_ymd_opt(2026, 12, 11).unwrap();
        let sat = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        let sun = NaiveDate::from_ymd_opt(2026, 12, 13).unwrap();
        let mon = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();

        v.command("Calendar").unwrap();
        assert!(v.run(Lane::List));

        // Start on Saturday and switch to Work week -> snaps to Friday Dec 11
        v.w.day = sat;
        v.w.anchor = sat;
        v.w.set_calendar_view(CalendarView::WorkWeek, &v.ui).unwrap();
        assert_eq!(v.w.day, fri, "Saturday snaps to Friday in Work week");
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_cal_cols().row_count(), 5);
        assert!(v.ui.get_cal_cols().row_data(4).unwrap().selected, "Friday column is selected");
        assert!(v.ui.get_cal_cols().row_data(4).unwrap().date_label.contains("11 December 2026"));

        // Switch from Sunday to Work week -> also snaps to Friday Dec 11
        v.w.set_calendar_view(CalendarView::Week, &v.ui).unwrap();
        assert!(v.run(Lane::List));
        v.w.day = sun;
        v.w.anchor = sun;
        v.w.set_calendar_view(CalendarView::WorkWeek, &v.ui).unwrap();
        assert_eq!(v.w.day, fri, "Sunday snaps to Friday in Work week");
        assert!(v.run(Lane::List));

        // Next day from Friday skips Sat/Sun -> Monday Dec 14
        v.w.shortcut("Next day", &v.ui).unwrap();
        assert_eq!(v.w.day, mon);
        assert!(v.run(Lane::List));

        // Previous day from Monday skips Sat/Sun -> Friday Dec 11
        v.w.shortcut("Previous day", &v.ui).unwrap();
        assert_eq!(v.w.day, fri);
        assert!(v.run(Lane::List));

        // Today in Work week always lands on a weekday (Mon..Fri)
        v.w.shortcut("Today", &v.ui).unwrap();
        assert!(!matches!(v.w.day.weekday(), chrono::Weekday::Sat | chrono::Weekday::Sun));
        assert!(v.run(Lane::List));
    }

    #[test]
    fn stale_out_of_order_calendar_range_rapid_view_switch_and_slot_click_while_loading() {
        let mut v = View::new(false, &[]);
        let day1 = NaiveDate::from_ymd_opt(2026, 12, 14).unwrap();
        v.store
            .save_item(
                "a",
                "calendar",
                json!({
                    "id": "ev1",
                    "subject": "Monday Event",
                    "start": {"dateTime": "2026-12-14T09:00:00Z"},
                    "end": {"dateTime": "2026-12-14T10:00:00Z"}
                }),
            )
            .unwrap();
        v.command("Calendar").unwrap();
        assert!(v.run(Lane::List));
        v.w.day = day1;
        v.w.anchor = day1;
        v.w.set_calendar_view(CalendarView::Day, &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_cal_cols().row_count(), 1);

        // Trigger Next period (moves to Dec 15) WITHOUT delivering the reader response yet:
        // cal_range and view models must be invalidated immediately so a slot click while
        // loading CANNOT create an event on the stale Dec 14 date!
        v.command("Next period").unwrap();
        assert_eq!(v.ui.get_cal_cols().row_count(), 0, "stale columns cleared while loading");
        assert_eq!(v.ui.get_cal_blocks().row_count(), 0, "stale blocks cleared while loading");
        v.w.create_event_at(0, 10, &v.ui).unwrap();
        assert_eq!(v.ui.get_form(), "", "slot click while loading must not open form on wrong date");
        v.w.pick_grid_day(0, &v.ui).unwrap();
        v.w.pick_day(0, &v.ui).unwrap();
        v.w.pick_bar("ev1", 0, &v.ui).unwrap();
        v.w.pick_calendar_event("ev1", "2026-12-14", &v.ui).unwrap();
        assert_eq!(v.w.selected_id, "");

        // Rapid view switching: Day -> Week -> Month -> Agenda; capture an older generation
        // and deliver it out of order after Agenda has been requested.
        let (stale_gen, stale_q) = v.w.reader.take(Lane::List).unwrap();
        let stale_data = crate::reader::read(&v.store, stale_q, stale_gen, &mut None, || false).unwrap();

        v.w.set_calendar_view(CalendarView::Week, &v.ui).unwrap();
        v.w.set_calendar_view(CalendarView::Month, &v.ui).unwrap();
        v.w.set_calendar_view(CalendarView::Agenda, &v.ui).unwrap();
        // Deliver stale Day result from stale_gen -> MUST be ignored without mutating cal_range or loading!
        crate::reader::answer(&mut v.w, &v.ui, Lane::List, stale_gen, Ok(stale_data));
        assert!(v.w.cal_range.is_none(), "stale out-of-order CalendarRange must not populate cal_range");
        assert_eq!(v.ui.get_cal_view(), "agenda");

        // Now deliver the current Agenda request -> presents cleanly!
        assert!(v.run(Lane::List));
        assert!(v.w.cal_range.is_some());
        assert_eq!(v.w.cal_range_view, Some(CalendarView::Agenda));

        // mini_shift_month redraws mini_days immediately BEFORE the reader answers!
        let before_title = v.ui.get_mini_title().to_string();
        v.w.mini_shift_month(1, &v.ui).unwrap();
        assert_ne!(v.ui.get_mini_title().to_string(), before_title);
        assert_eq!(v.ui.get_mini_days().row_count(), 42, "mini_days redrawn immediately");
        assert!(v.run(Lane::List));

        // Sync window notice & empty agenda text checks
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        v.w.mini_jump_year("2030", &v.ui).unwrap();
        v.w.mini_pick_month(7, &v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert!(v.ui.get_cal_sync_note().contains("synced window"));
        assert!(v.ui.get_cal_empty_agenda().contains("No events scheduled for"));
        v.ui.set_search("nonexistent".into());
        v.w.search(&v.ui).unwrap();
        assert!(v.run(Lane::List));
        assert!(v.ui.get_cal_empty_agenda().contains("No events matching \"nonexistent\""));
    }

    #[test]
    fn escape_with_mini_picker_respects_modals_help_category_manager_and_mode_switch() {
        use slint::{
            platform::{update_timers_and_animations, Key, WindowEvent},
            ComponentHandle,
        };
        let mut v = View::new(false, &[]);
        v.command("Calendar").unwrap();
        assert!(v.run(Lane::List));
        let ui = &v.ui;
        ui.show().unwrap();
        let weak = ui.as_weak();
        ui.on_mini_toggle_picker(move || {
            let ui = weak.unwrap();
            ui.set_mini_picker_open(!ui.get_mini_picker_open());
        });
        let weak = ui.as_weak();
        ui.on_close_category_dialog(move || weak.unwrap().set_cat_manage_open(false));
        let shortcut_calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let sc = shortcut_calls.clone();
        let weak = ui.as_weak();
        ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
            let ui = weak.unwrap();
            let (mode, form, search) = (ui.get_mode(), ui.get_form(), ui.get_search());
            let ctx = crate::shortcuts::Context {
                mode: &mode,
                form: &form,
                typing,
                searching: !search.is_empty(),
                help: ui.get_help_open(),
                mac: false,
            };
            let Some(cmd) = crate::shortcuts::command(
                crate::shortcuts::Press { text: &text, ctrl, shift, alt },
                &ctx,
            ) else {
                return "".into();
            };
            sc.borrow_mut().push(cmd.into());
            match cmd {
                "Close help" => ui.set_help_open(false),
                "Cancel" => ui.set_form("".into()),
                _ => {}
            }
            cmd.into()
        });
        let press = |text: slint::SharedString| {
            update_timers_and_animations();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
        };

        // 1. Open mini picker in Calendar -> Escape closes it AND restores shortcuts focus
        v.w.mini_toggle_picker(ui);
        assert!(ui.get_mini_picker_open());
        press(Key::Escape.into());
        assert!(!ui.get_mini_picker_open(), "Escape closes mini picker in Calendar");
        press("t".into());
        assert_eq!(shortcut_calls.borrow().last().map(String::as_str), Some("Today"), "shortcuts focus restored");

        // 2. Open mini picker + Help -> Escape closes Help without hijacking to mini picker
        ui.set_mini_picker_open(true);
        ui.set_help_open(true);
        press(Key::Escape.into());
        assert!(!ui.get_help_open(), "Help closes on Escape");
        assert!(ui.get_mini_picker_open(), "mini picker did not hijack Help Escape");

        // 3. Open mini picker + Category manager -> Escape closes Category manager first
        ui.set_cat_manage_open(true);
        press(Key::Escape.into());
        assert!(!ui.get_cat_manage_open(), "Category manager closes on Escape");
        assert!(ui.get_mini_picker_open(), "mini picker did not hijack Category manager Escape");

        // 4. Open mini picker + modal form -> Escape closes Form first
        ui.set_form("Event".into());
        press(Key::Escape.into());
        assert_eq!(ui.get_form(), "", "Form closes on Escape");
        assert!(ui.get_mini_picker_open(), "mini picker did not hijack modal Form Escape");

        // 5. Mode switch to Mail resets mini_picker_open in both Workspace and UI
        v.w.mini_picker_open = true;
        ui.set_mini_picker_open(true);
        v.w.navigate("Mail", ui).unwrap();
        assert!(!v.w.mini_picker_open);
        assert!(!ui.get_mini_picker_open(), "mode switch resets mini_picker_open");
    }

    #[test]
    fn clicking_month_event_in_adjacent_month_cell_preserves_selection_until_range_arrives() {
        let mut v = View::new(false, &[]);
        let jan2 = NaiveDate::from_ymd_opt(2027, 1, 2).unwrap();
        v.store
            .save_item(
                "a",
                "calendar",
                json!({
                    "id": "jan-event",
                    "subject": "New Year Brunch",
                    "isAllDay": true,
                    "start": {"dateTime": "2027-01-02T00:00:00", "timeZone": "UTC"},
                    "end": {"dateTime": "2027-01-03T00:00:00", "timeZone": "UTC"}
                }),
            )
            .unwrap();

        v.command("Calendar").unwrap();
        assert!(v.run(Lane::List));

        // Anchor Month view on December 2026 (42-day grid runs 2026-11-30 .. 2027-01-10).
        let dec15 = NaiveDate::from_ymd_opt(2026, 12, 15).unwrap();
        v.w.day = dec15;
        v.w.anchor = dec15;
        v.w.set_calendar_view(CalendarView::Month, &v.ui).unwrap();
        assert!(v.run(Lane::List));

        let idx_jan2 = v
            .w
            .cal_range
            .as_ref()
            .unwrap()
            .days
            .iter()
            .position(|d| d.date == jan2)
            .expect("Jan 2 2027 is visible in Dec 2026 adjacent-month cells");

        // Capture a stale generation before clicking the adjacent-month bar.
        v.w.refresh(&v.ui).unwrap();
        let (stale_gen, stale_q) = v.w.reader.take(Lane::List).unwrap();
        let stale_data = crate::reader::read(&v.store, stale_q, stale_gen, &mut None, || false).unwrap();

        // Click the event bar in the adjacent-month cell (Jan 2):
        // triggers month navigation + range invalidation while keeping pending selection.
        v.w.pick_bar("jan-event", idx_jan2, &v.ui).unwrap();
        assert_eq!(v.w.day, jan2);
        assert_eq!(v.w.anchor, jan2);
        assert!(v.w.cal_range.is_none(), "stale range cleared while navigating");
        assert_eq!(v.w.selected_id, "", "selection not active before matching range arrives");
        assert_eq!(v.ui.get_cal_picked(), "");

        // Stale out-of-order range must not apply or discard the pending selection.
        crate::reader::answer(&mut v.w, &v.ui, Lane::List, stale_gen, Ok(stale_data));
        assert!(v.w.cal_range.is_none());

        // Once the matching Jan 2027 range arrives, the clicked event is selected.
        assert!(v.run(Lane::List));
        assert_eq!(v.w.selected_id, "jan-event");
        assert_eq!(v.ui.get_cal_picked(), "jan-event");
        assert!(v.ui.get_agenda_picked() >= 0);
        assert!(v.tools().contains(&"Edit".to_string()));
        assert!(v.tools().contains(&"Delete".to_string()));

        // Clicking an adjacent-month bar and then navigating away before the range arrives
        // must cancel the pending selection so it does not leak onto another range.
        let feb1 = NaiveDate::from_ymd_opt(2027, 2, 1).unwrap();
        v.store
            .save_item(
                "a",
                "calendar",
                json!({
                    "id": "feb-event",
                    "subject": "Feb Kickoff",
                    "isAllDay": true,
                    "start": {"dateTime": "2027-02-01T00:00:00", "timeZone": "UTC"},
                    "end": {"dateTime": "2027-02-02T00:00:00", "timeZone": "UTC"}
                }),
            )
            .unwrap();
        v.w.refresh(&v.ui).unwrap();
        assert!(v.run(Lane::List));
        let idx_feb1 = v
            .w
            .cal_range
            .as_ref()
            .unwrap()
            .days
            .iter()
            .position(|d| d.date == feb1)
            .expect("Feb 1 2027 is visible in Jan 2027 adjacent-month cells");
        v.w.pick_bar("feb-event", idx_feb1, &v.ui).unwrap();
        // Navigate away before Feb arrives
        v.command("Next period").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.w.selected_id, "", "abandoned pending selection must not leak");
    }
}
