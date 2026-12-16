use crate::{
    calendar::{self, CalendarRange, CalendarView, Month},
    categories::{self, Category},
    store::{val, Account, Cursor, Entry, PAGE},
    Agenda, AgendaRow, Attachment, CalAllDay, CalBar, CalBlock, CalCol, CalDay, CalSource,
    CategoryChip, CategoryOption, ColorPreset, ConflictLine, Desktop, Field, MiniDay, Nav, Result,
    Row, ThreadItem,
};
use chrono::{Datelike, Local, NaiveDate, TimeZone, Timelike};
use serde_json::{json, Value};
use slint::{Model, ModelRc, SharedString, VecModel};
use std::rc::Rc;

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
    if field.choices.row_count() > 0 && !field.editable_choices {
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

mod server;
pub(crate) use server::{LiveCheck, ServerRuleOp};
#[derive(Clone, Debug)]
enum SyncNote {
    Synced(String),
    Failed,
}

pub struct Workspace {
    server: server::State,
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
    reconnect_account: Option<String>,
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
    /// The account the open signature or automatic replies form is for.
    settings_account: String,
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
            detail_account: String::new(),
            picture_version: None,
            selection_id: 1,
            structured_text: None,
            selected: Value::Null,
            selected_id: String::new(),
            text_part: 0,
            consent: None,
            server: Default::default(),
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
            reconnect_account: None,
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
        };
        s.folder = s.role("inbox").unwrap_or_default();
        Ok(s)
    }
    pub fn current(&self) -> &Account {
        self.accounts.get(self.account).unwrap_or(&self.local)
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
        self.expanded.clear();
        self.row_id.clear();
        self.row_child = false;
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
        self.server = Default::default();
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
        preserve_newer_junk(&mut accounts, &self.accounts, &mut self.junk_versions);
        self.local.categories = local;
        self.accounts = accounts;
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
            return true;
        }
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
        if self.section == "Rules" {
            self.rule_sections(&mut entries, ui);
        }
        if !entries.iter().any(|e| !e.child && e.conversation == self.expanded) {
            self.expanded.clear();
        }
        let master = self.current().categories.clone();
        let section = self.section.as_str();
        // Keep the ListView delegates (and their scroll position) across sync ticks.
        if entries != self.entries || self.row_style.0 != self.expanded || self.row_style.1 != master
            || ui.get_rows().row_count() != entries.len()
        {
            ui.set_rows(model(
                entries
                    .iter()
                    .map(|e| {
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
                        }
                    })
                    .collect(),
            ));
            self.row_style = (self.expanded.clone(), master);
        }
        self.entries = entries;
        let idx = self
            .entries
            .iter()
            .position(|e| e.id == self.row_id && e.child == self.row_child)
            .or_else(|| self.entries.iter().position(|e| e.id == self.row_id))
            .or_else(|| {
                (self.section == "Rules").then(|| self.entries.iter().position(|e| !e.id.starts_with("@rules/"))).flatten()
            })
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
            if self.section == "Rules" && row.id.starts_with("@rules/") {
                self.loading.detail_settled();
                return self.show_rule_section(i, ui);
            }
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
        if self.section == "Rules" && self.row_id.starts_with("@rules/") { return Ok(()) }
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
        ui.set_info("".into());
        ui.set_body("".into());
        ui.set_rich(false);
        self.picture_version = None;
        self.bidi_blocks.clear();
        self.structured_text = None;
        ui.set_body_blocks(model(vec![]));
        ui.set_blocked_pictures(false);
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
        ui.set_can_create_rule(self.rules_supported());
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
            if !keep_pictures {
                self.picture_version = None;
                ui.set_blocked_pictures(false);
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
                self.show_thread(&row.conversation, &v, ui);
            }
            if self.section == "Accounts" {
                self.picked_account = row.id.clone();
                title = crate::bidi::safe_address(&title);
                sender = provider_label(&row.subtitle).into();
                body = crate::i18n::tr1(
                    "Signed in as {}.\n\nMail, folders, rules and pending changes for this mailbox are stored encrypted on this computer. Removing the account deletes that local copy; mail on the server is not touched.",
                    &title,
                );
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
        ui.set_sender(sender.into());
        ui.set_info(info.into());
        ui.set_body(body.clone().into());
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
        sync_tools(ui, match (self.section.as_str(), has) {
            // Fewer mail actions for an invitation, so the answers fit the toolbar.
            ("Mail", true) if invite => &["Accept", "Tentative", "Decline", "Reply", "Forward", "Categorize", "Trash"],
            ("Mail", true) if self.in_junk() => &["Reply", "Reply all", "Forward", "Not junk", "Trash"],
            ("Mail", true) => &["Reply", "Reply all", "Forward", "Categorize", "Archive", "Trash"],
            ("Mail", false) => &["Compose", "New folder", "Junk email options…"],
            ("Accounts", true) => &["Add account", "Signature", "Automatic replies", "Junk email", "Remove account"],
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
        ui.set_sign_in_announcement("".into());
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
        ui.set_sign_in_announcement(
            crate::i18n::tr("Waiting for sign-in in your browser. Choose Cancel to stop.").into(),
        );
        true
    }

    /// Sign-in belongs to the form, independent of the selected mailbox or view.
    /// Returns a follow-up background reconcile request when a pending server-rule create
    /// was waiting on Outlook consent.
    pub fn finish_sign_in(
        &mut self,
        form: u64,
        result: std::result::Result<Value, String>,
        ui: &Desktop,
    ) -> Option<(String, Value)> {
        if form != self.form_version || self.sign_in.is_none() {
            return None;
        }
        self.sign_in = None;
        ui.set_busy(false);
        match result {
            Err(error) => {
                ui.set_sign_in_status(
                    crate::i18n::tr_str(&crate::bidi::strip_bidi_controls(&error)).into(),
                );
                ui.set_sign_in_announcement(
                    crate::i18n::tr_str(&crate::bidi::strip_bidi_controls(&error)).into(),
                );
                None
            }
            Ok(val) => {
                let expected = self.pending_create_consent_account().or_else(|| {
                    (ui.get_form() == "Server rules")
                        .then(|| self.reconnect_account.clone())
                        .flatten()
                });
                let expected_required =
                    expected.is_some() || ui.get_form() == "Server rules";
                if expected_required {
                    let returned = val["account"].as_str().filter(|s| !s.is_empty());
                    if expected.as_deref().is_none() || returned != expected.as_deref() {
                        ui.set_sign_in_status(
                            crate::i18n::tr(
                                "Sign-in matched a different account. Sign in with the original account.",
                            )
                            .into(),
                        );
                        ui.set_sign_in_announcement(
                            crate::i18n::tr(
                                "Sign-in matched a different account. Sign in with the original account.",
                            )
                            .into(),
                        );
                        return None;
                    }
                }
                if let Some(follow) = self.resume_pending_create_after_reconnect(ui) {
                    return Some(follow);
                }
                self.close_form(ui);
                match self.refresh(ui) {
                    Ok(()) => ui.set_status(crate::i18n::tr("Account connected.").into()),
                    Err(e) => ui.set_status(e.to_string().into()),
                }
                None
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
        if !self.cancel_sign_in(ui) {
            return;
        }
        ui.set_cat_menu_open(false);
        self.form_version += 1;
        self.server.seed=None;
        self.server.editor=None;
        self.reconnect_account = None;
        ui.set_form_message("".into());
        ui.set_form_lock_dismiss(false);
        ui.set_rule_conflict("".into());
        ui.set_rule_conflict_active(false);
        ui.set_rule_conflict_mine("".into());
        ui.set_rule_conflict_server("".into());
        ui.set_rule_conflict_mine_lines(model(vec![]));
        ui.set_rule_conflict_server_lines(model(vec![]));
        ui.set_rule_draft_open(true);
        ui.set_rule_error_rule_index(-1);
        ui.set_rule_error_focus(0);
        ui.set_rule_error_focus_pending(false);
        ui.set_rule_picker_open_index(-1);
        ui.set_rule_preview_open(false);
        ui.set_rule_preview_summary("".into());
        ui.set_rule_preview_note("".into());
        ui.set_rule_preview_empty("".into());
        ui.set_rule_preview_items(model(vec![]));
        ui.set_status_details("".into());
        ui.set_status_details_open(false);
        ui.set_rule_reconcile_kind("".into());
        ui.set_rule_reconcile_text("".into());
        ui.set_rule_reconcile_hint("".into());
        ui.set_form_focus_target("".into());
        ui.set_form_focus_tick(0);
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
        ui.set_form_lock_dismiss(false);
        ui.set_rule_error("".into());
        ui.set_rule_error_index(-1);
        self.server.editor = None;
        self.server.seed=None;
        self.reconnect_account = None;
        ui.set_form_message("".into());
        ui.set_form_lock_dismiss(false);
        ui.set_rule_conflict("".into());
        ui.set_rule_conflict_active(false);
        ui.set_rule_conflict_mine("".into());
        ui.set_rule_conflict_server("".into());
        ui.set_rule_conflict_mine_lines(model(vec![]));
        ui.set_rule_conflict_server_lines(model(vec![]));
        ui.set_rule_draft_open(true);
        ui.set_rule_error_rule_index(-1);
        ui.set_rule_error_focus(0);
        ui.set_rule_error_focus_pending(false);
        ui.set_rule_picker_open_index(-1);
        ui.set_rule_preview_open(false);
        ui.set_rule_preview_summary("".into());
        ui.set_rule_preview_note("".into());
        ui.set_rule_preview_empty("".into());
        ui.set_rule_preview_items(model(vec![]));
        ui.set_status_details("".into());
        ui.set_status_details_open(false);
        ui.set_rule_reconcile_kind("".into());
        ui.set_rule_reconcile_text("".into());
        ui.set_rule_reconcile_hint("".into());
        ui.set_form_focus_target("".into());
        ui.set_form_focus_tick(0);
        self.fields.clear();
        self.editing.clear();
        self.junk_edit = None;
        self.draft_base = Value::Null;
        self.compose_files.clear();
        self.compose_bytes = 0;
        self.attaching = 0;
        ui.set_form_attach(false);
        ui.set_form_files(model(vec![]));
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
        if ui.get_rule_conflict_active() || (self.server.editor.is_some() && ui.get_busy()) {
            if let Some(f) = self.fields.get(i) {
                model.set_row_data(i, f.clone());
            }
            return;
        }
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
        if action == "Create rule from this message" && self.section == "Mail" {
            return self.rule_from_message(ui);
        }
        if self.section == "Rules" && self.row_id.starts_with("@rules/") && !(self.row_id == "@rules/" && action == "New") &&
            matches!(action, "New"|"Edit"|"Toggle"|"Delete"|"Server rules"|"Move up"|"Move down"|"Duplicate"|"Test rule"|"Run on folder") {
            return self.server_command(action,ui);
        }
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
            "Signature" | "Automatic replies" | "Junk email" | "Junk email options…" => {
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
                let body = signed_body(action, &body, self.current());
                self.editor = crate::compose::Editor::open(&body, &self.draft_base);
                self.dialog(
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
            ui.set_sign_in_announcement("".into());
        }
        if action == "Cancel" {
            if ui.get_busy() && ui.get_form_lock_dismiss() {
                return Ok(None);
            }
            if self.sign_in.is_some() && self.has_pending_create_consent() {
                let _ = self.cancel_sign_in(ui);
                return Ok(None);
            }
            self.close_form(ui);
            ui.set_status("".into());
            self.refresh(ui)?;
            return Ok(None);
        }
        if ui.get_form()=="Server rules" && action=="Reconnect" {
            let Some(a) = self.reconnect_account.as_deref().and_then(|id| {
                self.accounts
                    .iter()
                    .find(|a| a.id == id && a.provider == "outlook")
            }) else {
                return Err(crate::i18n::tr("Account not found").into());
            };
            let login_hint = if !a.email.is_empty() {
                a.email.as_str()
            } else {
                self.setup_email.as_str()
            };
            let body = json!({
                "provider": "outlook",
                "loginHint": login_hint,
                "expectedAccount": a.id
            });
            return Ok(Some(json!({"op":"account","body":body})));
        }
        if self.server.editor.is_some() {
            return self.submit_server(action,ui);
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
                if !self.editing.is_empty() {
                    d["id"] = json!(self.editing);
                }
                return Ok(Some(
                    json!({"op":if matches!(action,"Send"|"Schedule"){"send"}else{"draft"},
                        "edited":self.draft_base["deliveryNote"].is_string(),"body":d}),
                ));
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
                for key in ["email", "username", "password", "imapHost", "imapPort", "imapTls", "smtpHost", "smtpPort", "smtpTls", "certificateFile"] {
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
            "Contact" => json!({"name":f(0),"email":f(1),"company":f(2)}),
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
            "junk-senders" | "sender" => {
                if !newest_junk_senders(&mut self.junk_versions, account, v) {
                    return;
                }
                if let Ok(junk) = serde_json::from_value(v["junk"].clone()) {
                    acc.junk = junk;
                    if let Some(version) = v["version"].as_u64() {
                        acc.junk_version = version;
                    }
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
    /// Scrolls the list so row `i` is in view, from the row heights the
    /// list draws (desktop.slint).
    fn reveal(&self, i: usize, ui: &Desktop) {
        let mail = self.section == "Mail";
        let height = |e: &Entry| {
            if !mail {
                return 60.0;
            }
            let base = if e.child { 58.0 } else { 76.0 };
            base + if e.categories.is_empty() { 0.0 } else { 22.0 }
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
            ThreadItem {
                sender: crate::bidi::safe_identity(&val(m, "/sender")).into(),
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
            }
        };
        let before: Vec<ThreadItem> = items[..at].iter().map(card).collect();
        let after: Vec<ThreadItem> = items[at + 1..].iter().map(card).collect();
        ui.set_thread_before(model(before));
        ui.set_thread_after(model(after));
        ui.set_thread_focus(at as i32);
        ui.set_focus_open(self.focus_open);
        self.thread = items;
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
            ui.get_flyout().iter().enumerate().map(|(i,s)|ui.invoke_menu_label(s,i as i32)).collect()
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
        if ui.get_can_create_rule() { items.push("Create rule from this message"); }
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
    Some((address.to_ascii_lowercase(), text))
}

/// The To and Cc lines of a reply to everyone: the sender (or Reply-To) and the
/// original To recipients, then the original Cc, without the user's own
/// address and without anyone twice.
fn reply_all(message: &Value, me: &str) -> (String, String) {
    let mut seen = std::collections::HashSet::from([me.trim().to_ascii_lowercase()]);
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
    use crate::reader::{Lane, Reader};
    use crate::store::Store;
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::Model;

    thread_local! {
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
            ui.on_highlight_sieve(|s| crate::server_rules::highlight(&s));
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
    fn render_reader_fixtures() {
        use slint::ComponentHandle;
        let Some(out) = std::env::var_os("BAREED_RENDER_DIR") else { return };
        let out = std::path::PathBuf::from(out);
        std::fs::create_dir_all(&out).unwrap();
        for fixture in std::fs::read_dir("docs/design/rendering/fixtures").unwrap() {
            let path = fixture.unwrap().path();
            let html = std::fs::read_to_string(&path).unwrap();
            let name = path.file_stem().unwrap().to_str().unwrap();
            let mut mail = message("Dispatch", "Studio", "2026-12-09T09:00:00Z", "<a@x>", "");
            let safe = crate::provider::mime::safe_html(&html);
            let pictures = crate::provider::mime::picture_html(&html);
            mail["body"]["content"] = json!(crate::rich::plain(&safe));
            mail["html"] = json!(safe);
            mail["pictureHtml"] = json!(pictures);
            let mut v = View::new(false, &[("a", mail)]);
            let job = v.picture_job.take().expect("fixture must reach the picture worker");
            crate::pictures::render_local(&mut v.w, &v.ui, &job.html);
            assert!(v.ui.get_body_blocks().row_count() > 0, "{name}");
            v.ui.set_dark(name.contains("dark"));
            v.ui.window().set_size(slint::PhysicalSize::new(1280, 800));
            v.ui.show().unwrap();
            let buf = v.ui.window().take_snapshot().unwrap();
            image::save_buffer(out.join(format!("{name}.png")), buf.as_bytes(), buf.width(), buf.height(), image::ColorType::Rgba8).unwrap();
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
    fn sieve_corpus() {
        for (source,old) in [
            r#"# Fastmail
require ["fileinto","imap4flags"];
if anyof (address :is "from" "boss@example.org", header :contains "Subject" "urgent") { addflag "\\Flagged"; fileinto "Work"; stop; }"#,
            r#"require ["envelope", "fileinto", "mailbox", "copy"];
/* Dovecot */ if envelope :matches "to" "*+*@example.org" { fileinto :copy :create "Lists"; }"#,
            r#"require ["variables", "include", "imap4flags"];
set "label" "Work"; include :personal "shared"; if string :is "${label}" "Work" { setflag ["\\Seen","foo"]; }"#,
            r#"require ["vacation"];
vacation :days 5 :subject "Away" :from "me@example.org" :addresses ["one@x","two@x"] text:
Out of office
.
;"#,
            r#"require ["body", "regex", "date", "relational"];
if not exists "Subject" { discard; } elsif body :regex "sale.*" { if currentdate :is "weekday" "1" { keep; } else { stop; } } else { redirect "a@x"; }"#,
            r#"require ["spamtest","virustest","duplicate","editheader","enotify","reject"];
if anyof (duplicate, spamtest :is "9", virustest :is "5") { addheader "X-Test" "yes"; notify "mailto:a@x"; reject "No"; }"#,
        ].into_iter().zip(["urgent","Lists","shared","Away","sale.*","yes"]){
            let mut view=completion_editor(source);
            assert!(!view.w.fields.iter().any(|f|f.advanced),"{source}");
            let field=view.w.fields.iter_mut().find(|f|f.value==old).unwrap();
            field.value="changed".into();
            assert_eq!(review_save(&mut view),source.replacen(old,"changed",1));
        }
    }
    // Adapted from the public examples, using synthetic addresses.
    // https://www.fastmail.help/hc/en-us/articles/360058753794-Sieve-examples
    // https://doc.dovecot.org/main/howto/sieve.html
    // https://proton.me/support/sieve-advanced-custom-filters
    // Generated spam guard: https://www.reddit.com/r/ProtonMail/comments/1vjz2c4/
    #[test]
    fn review_real_world_roundtrip() {
        for (name,script) in [
     ("Fastmail",r#"require ["fileinto","copy"];
# domain filing
if address :domain :is "From" "domain.com" { fileinto :copy "INBOX.Folder Name"; }"#),
     ("Pigeonhole",r#"require ["comparator-i;ascii-numeric","relational","fileinto"];
if allof (not header :matches "X-Spam-Score" "-*", /* score */ header :value "ge" :comparator "i;ascii-numeric" "X-Spam-Score" "10") { fileinto "spam"; stop; }"#),
     ("Proton",r#"require ["include","environment","variables","relational","comparator-i;ascii-numeric","fileinto","imap4flags"];
# Generated: skip spam
if allof (environment :matches "vnd.proton.spam-threshold" "*", spamtest :value "ge" :comparator "i;ascii-numeric" "${1}") { return; }
if address :all :comparator "i;unicode-casemap" :contains "From" "store" { addflag "\\Seen"; fileinto "Purchases"; }"#),
     ("Vacation","require [\"vacation\",\"vacation-seconds\"];\r\nvacation :seconds 7200 :subject \"Holiday\" :from \"u@example.org\" :addresses [\"a@x\",\"b@x\"] :mime :handle \"out\" text:\r\nContent-Type: text/plain\r\n\r\n..hello\r\n.\r\n;"),
     ("Nested",r#"require ["include","enotify","variables","mailbox","duplicate","editheader","foreverypart"];
global "result"; include :optional :once :personal "common";
if duplicate :header "message-id" :seconds 90 :last { discard; }
elsif mailboxexists "Shop" { if valid_notify_method "mailto:x@y" { notify :importance "1" :message "New" "mailto:x@y"; } else { keep; } }
else { deleteheader :last :index 1 "X-Old"; stop; }"#)
     ] {

        let (old,new)=match name{
            "Fastmail"=>("domain.com","example.net"),
            "Pigeonhole"=>("10","11"),
            "Proton"=>("store","shop"),
            "Vacation"=>("Holiday","Rest"),
            _=>("New","Alert")
        };
        let mut view=completion_editor(script);
        assert!(!view.w.fields.iter().any(|f|f.advanced),"{name}");
        let field=view.w.fields.iter_mut().find(|f|f.value==old).unwrap_or_else(||panic!("{name}: missing {old}"));
        field.value=new.into();
        assert_eq!(review_save(&mut view),script.replacen(old,new,1),"{name}");
     }
    }

    fn review_save(v: &mut View) -> String {
        v.w.submit_server("Save", &v.ui).unwrap().unwrap()["change"]["patch"]["script"]
            .as_str()
            .unwrap()
            .to_string()
    }
    #[test]
    fn review_dot_twice() {
        let mut src = "vacation text:\r\n..x\r\n.\r\n;".to_string();
        for suffix in ["1", "2"] {
            let mut v = completion_editor(&src);
            let f =
                v.w.fields
                    .iter_mut()
                    .find(|f| f.label.trim() == "Message")
                    .unwrap();
            f.value = format!("{}{suffix}", f.value).into();
            src = review_save(&mut v);
        }
        assert_eq!(src, "vacation text:\r\n..x12\r\n.\r\n;");
    }
    #[test]
    fn review_option_newline() {
        let mut v = completion_editor("vacation :subject \"old\" \"away\";");
        v.w.fields
            .iter_mut()
            .find(|f| f.label.trim() == "Subject")
            .unwrap()
            .value = "first\n.second".into();
        assert!(review_save(&mut v).contains("text:\r\nfirst\r\n..second\r\n.\r\n"));
    }
    #[test]
    fn review_general_escape_roundtrip() {
        let src = r#"if header :is "Subject" "\a" { keep; }"#;
        let mut v = completion_editor(src);
        assert!(
            v.w.fields.iter().any(|f| f.value == "a"),
            "escape not decoded"
        );
        assert_eq!(review_save(&mut v), src);
    }
    #[test]
    fn review_remove_after_advanced() {
        let mut v = completion_editor(r#"x-test; if allof (exists "From", exists "To") { discard; }"#);
        let i =
            v.w.fields
                .iter()
                .position(|f| f.heading && f.node_index == 3)
                .unwrap();
        v.w.submit_server(&format!("Remove {i}"), &v.ui).unwrap();
        assert_eq!(
            review_save(&mut v),
            r#"x-test; if allof ( exists "To") { discard; }"#
        );
    }
    #[test]
    fn review_move_after_regex() {
        let mut v = completion_editor(
            r#"if allof (header :contains "Subject" "sale", exists "To") { discard; }"#,
        );
        v.w.fields
            .iter_mut()
            .find(|f| f.label.trim() == "Match type")
            .unwrap()
            .value = "Regular expression".into();
        v.w.submit_server("Down 2", &v.ui).unwrap();
        assert!(review_save(&mut v).contains(r#"allof (exists "To", header :regex "Subject" "sale")"#));
    }
    #[test]
    fn review_last_condition() {
        let mut v = completion_editor(r#"if exists "To" { discard; }"#);
        let i =
            v.w.fields
                .iter()
                .position(|f| f.heading && f.node_index == 1)
                .unwrap();
        assert!(
            v.w.submit_server(&format!("Remove {i}"), &v.ui).is_err(),
            "removed the final condition"
        );
        assert_eq!(review_save(&mut v), r#"if exists "To" { discard; }"#);
    }
    fn neon_edit(src: &str, label: &str, value: &str) -> Result<String> {
        let mut v = completion_editor(src);
        v.w.fields
            .iter_mut()
            .find(|f| f.label.trim() == label)
            .unwrap_or_else(|| panic!("missing {label}"))
            .value = value.into();
        Ok(
            v.w.submit_server("Save", &v.ui)?.unwrap()["change"]["patch"]["script"]
                .as_str()
                .unwrap()
                .to_owned(),
        )
    }
    #[test]
    fn neon_literals() {
        let src = neon_edit(
            r#"require "variables"; if header :is "Subject" "old" { discard; }"#,
            "Value",
            "${x}",
        )
        .unwrap();
        assert_eq!(
            crate::server_rules::outcome(
                &json!({"script":src}),
                &json!({"ruleHeaders":[["Subject","${x}"]]})
            ),
            Ok(true),
            "{src}"
        );
    }
    #[test]
    fn neon_cr() {
        let src = neon_edit("vacation \"out\";", "Message", "a\r.x").unwrap();
        assert!(src.contains("a\r\n..x"), "{src:?}");
    }
    #[test]
    fn neon_newline() {
        let src = neon_edit("vacation \"out\";", "Subject", "Out\nnow").unwrap();
        assert!(crate::server_rules::Script::parse(&src).is_ok())
    }
    #[test]
    fn neon_ui_numbers() {
        for n in ["10KK", "+100"] {
            assert!(
                neon_edit("if size :over 10K {keep;}", "Value", n).is_err(),
                "{n}"
            )
        }
    }
    #[test]
    fn neon_exclusive() {
        let mut bad = vec![];
        for (src, label, val, remove) in [
            (
                r#"if body :raw "x" {keep;}"#,
                "Content types",
                "text/plain",
                ":raw",
            ),
            (
                r#"if body :content "image" "x" {keep;}"#,
                "Body format",
                "Raw content",
                ":content",
            ),
            (
                r#"if date :originalzone "Date" "year" "2026" {keep;}"#,
                "Time zone",
                "+0200",
                ":originalzone",
            ),
            (
                r#"if date :zone "+0200" "Date" "year" "2026" {keep;}"#,
                "Original zone",
                "On",
                ":zone",
            ),
            (r#"set :lower "x" "a";"#, "Uppercase", "On", ":lower"),
            (
                r#"set :upperfirst "x" "a";"#,
                "Lowercase first",
                "On",
                ":upperfirst",
            ),
        ] {
            let result = neon_edit(src, label, val).unwrap();
            if result.contains(remove) {
                bad.push(result)
            }
        }
        assert!(bad.is_empty(), "{bad:?}");
    }
    #[test]
    fn neon_last() {
        let src = neon_edit(r#"if header "From" "x" {keep;}"#, "Last", "On").unwrap();
        assert!(src.contains("require \"index\"") && src.contains(":index 1"), "{src}");
    }
    #[test]
    fn neon_seed() {
        let mail = message("Briefing", "Ada", "2026-12-09T09:00:00Z", "<a@x>", "");
        let mut v = View::new(false, &[("a", mail)]);
        v.command("Create rule from this message").unwrap();
        v.run(Lane::List);
        v.w.server_result("a", Err("offline".into()), &v.ui);
        v.w.server_result(
            "a",
            Ok(json!({"rules":[],"capabilities":{"sieve":"fileinto"}})),
            &v.ui,
        );
        assert!(v.ui.get_form().is_empty(), "stale seed opened an editor");
    }
    #[test]
    fn neon_sparse_create() {
        let mut v = View::new(false, &[]);
        v.store.save_config("a",&json!({"id":"a","provider":"outlook","email":"me@x.test","folders":[{"id":"i","name":"Inbox","role":"inbox"}]})).unwrap();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result("a",Ok(json!({"capabilities":{"graph":true,"reorder":true},"rules":[{"id":"one","displayName":"one","actions":{"delete":true},"sequence":1},{"id":"two","sequence":5},{"id":"three","sequence":10}]})),&v.ui);
        v.run(Lane::List);
        let i =
            v.ui.get_rows()
                .iter()
                .position(|r| r.title == "one")
                .unwrap();
        v.w.pick(i, &v.ui).unwrap();
        v.command("Duplicate").unwrap();
        let req = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        assert_eq!(req["change"]["patch"]["sequence"], 11);
    }
    #[test]
    fn repro_double_escape_on_reedit(){
        let src=neon_edit(r#"require "variables"; if header :is "Subject" "old" {keep;}"#,"Value","Cost ${x}").unwrap();
        let v=completion_editor(&src);
        assert!(v.w.fields.iter().any(|f|f.value=="Cost ${x}"),"{src}");
        let next=neon_edit(&src,"Value","New cost ${x}").unwrap();
        assert_eq!(next.matches("set \"bareed_dollar").count(),1,"{next}");
        assert_eq!(crate::server_rules::outcome(&json!({"script":next}),&json!({"ruleHeaders":[["Subject","New cost ${x}"]]})),Ok(true));
    }
    #[test]
    fn repro_destroys_existing_variable_reference(){
        let src=r#"require ["variables","fileinto"]; fileinto "Orders/${1}";"#;
        let out=neon_edit(src,"Folder","Shop/${1}").unwrap();
        assert_eq!(out,src.replace("Orders","Shop"));
    }
    #[test]
    fn repro_variable_mode(){
        let v=completion_editor(r#"require "variables"; if header :is "Subject" "${name}" {keep;}"#);
        assert!(v.w.fields.iter().any(|f|f.value=="Uses variables" && f.choices.iter().any(|s|s=="Literal text")));
    }
    #[test]
    fn repro_no_version_autocheck(){
        let mut v=completion_editor("keep;");
        let rev=v.w.rule_edited(0,&v.ui).unwrap();
        assert!(v.w.rule_check(rev,&v.ui).is_none(),"CHECKSCRIPT scheduled");
        assert!(!v.ui.get_form_actions().iter().any(|s|s=="Check"));
    }
    #[test]
    fn repro_exclusive_quoting(){
        let src=neon_edit(r#"require ["variables","regex"]; set :quotewildcard "x" "a";"#,"Escape regular expression","On").unwrap();
        assert!(!src.contains(":quotewildcard"),"{src}");
    }
    #[test]
    fn repro_line_resync(){
        let src=include_str!("ui/desktop.slint");
        assert!(src.contains("changed shown-value => { self.text = self.shown-value; }"),"LineEdit has no resync");
        // Start empty, type, then clear via the mutually exclusive combo.
        let mut v = completion_editor(r#"if body :raw "x" {keep;}"#);
        let index = |label: &str| v.w.fields.iter().position(|f| f.label.trim() == label).unwrap();
        let content = index("Content types");
        let format = index("Body format");
        for (i, text) in [(content, "text/plain"), (format, "Raw content")] {
            v.w.edit_field(i, text.into(), &v.ui);
            v.w.rule_edited(i as i32, &v.ui);
            assert_eq!(v.ui.get_fields().row_data(content).unwrap().value.as_str(),
                if i == content { "text/plain" } else { "" });
        }
    }
    #[test]
    fn repro_stale_dialog(){
        let mail=message("Briefing","Ada","2026-12-09T09:00:00Z","<a@x>","");
        let mut v=View::new(false,&[("a",mail)]);
        v.command("Create rule from this message").unwrap();v.run(Lane::List);
        v.w.dialog(&v.ui,"Other",vec![],None,&["Cancel"]);v.w.close_form(&v.ui);
        v.w.server_result("a",Ok(json!({"rules":[],"capabilities":{"sieve":"fileinto"}})),&v.ui);
        assert!(v.ui.get_form().is_empty(),"stale seed reopened editor");
    }
    #[test]
    fn repro_conflict(){
        let mut v=completion_editor(r#"if header :is "Subject" "old" { keep; }"#);
        v.w.fields.iter_mut().find(|f|f.value=="old").unwrap().value="mine".into();
        let _=v.w.submit_server("Save",&v.ui).unwrap().unwrap();
        let remote=r#"if header :is "Subject" "old" { stop; }"#;
        v.w.server_result("a",Ok(json!({"conflict":true,"capabilities":{"sieve":"fileinto"},"rules":[{"id":"main","enabled":true,"script":remote}]})),&v.ui);
        assert!(v.w.fields.iter().any(|f|f.value=="mine"),"draft lost");
        assert!(v.ui.get_form_actions().iter().any(|s|s=="Reapply my changes"));
        assert!(v.ui.get_status().contains("stop")||v.ui.get_rule_error().contains("stop"));
        v.w.submit_server("Reapply my changes",&v.ui).unwrap();
        assert_eq!(review_save(&mut v),remote.replace("old","mine"));
    }
    #[test]
    fn repro_operands(){
        let v=completion_editor(r#"if address :is ["From","To"] ["a@x","b@x"] {keep;}"#);
        for s in ["a@x","b@x"]{let f=v.w.fields.iter().find(|f|f.value==s).unwrap();assert_eq!(f.label.trim(),"Address");}
    }
    #[test]
    fn repro_uppercase(){
        let v=completion_editor("if size :OVER 10K {keep;}");
        assert!(v.w.fields.iter().any(|f|f.choices.iter().any(|s|s==":under" || s=="Under")),"missing size picker");
    }
    #[test]
    fn repro_vacation_convert(){
        let src=neon_edit(r#"vacation :days 7 "out";"#,"Interval unit","Seconds").unwrap();
        assert!(src.contains(":seconds 604800"),"{src}");
    }
    #[test]
    fn repro_ar_catalog(){
        let _lang=crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        let v=completion_editor("if true {discard;}");
        assert!(v.ui.get_rtl());
        for key in ["Edit server rule","Add condition or action","Reapply my changes","Uses variables","Discard"]{
           assert_ne!(crate::i18n::tr_str(key),key,"{key}");
        }
    }
    // ---- Round 4 review repros (Claude + Neon) ----
    #[test]
    fn r4_reapply_same_span_server_edit_is_not_silently_dropped(){
        let mut v=completion_editor(r#"if header :is "Subject" "old" { keep; }"#);
        v.w.fields.iter_mut().find(|f|f.value=="old").unwrap().value="mine".into();
        let _=v.w.submit_server("Save",&v.ui).unwrap().unwrap();
        let remote=r#"if header :is "Subject" "theirs" { keep; }"#;
        v.w.server_result("a",Ok(json!({"conflict":true,"capabilities":{"sieve":"fileinto"},"rules":[{"id":"main","enabled":true,"script":remote}]})),&v.ui);
        if v.w.submit_server("Reapply my changes",&v.ui).is_ok() {
            let saved=review_save(&mut v);
            assert!(saved.contains("theirs"),"server edit silently discarded; would save: {saved}");
        }
    }
    #[test]
    fn r4_mixed_literal_and_variable_survive_edit(){
        let src=r#"require "variables"; set "bareed_dollar" "$"; if header :is "Subject" "${bareed_dollar}{x} ${y}" {keep;}"#;
        assert_eq!(crate::server_rules::outcome(&json!({"script":src}),&json!({"ruleHeaders":[["Subject","${x} "]],"ruleHeadersDecoded":true})),Ok(true));
        let v=completion_editor(src);
        let shown=v.w.fields.iter().find(|f|f.label.trim()=="Value").unwrap().value.to_string();
        let out=neon_edit(src,"Value",&format!("{shown}!")).unwrap();
        assert_eq!(crate::server_rules::outcome(&json!({"script":out}),&json!({"ruleHeaders":[["Subject","${x} !"]]})),Ok(true),"literal ${{x}} became a variable: {out}");
        let dept_src=r#"require "variables"; set "bareed_dollar" "$"; set "dept" "Sales"; if header :is "Subject" "${dept}/Cost ${bareed_dollar}{x}" {keep;}"#;
        let mut dv=completion_editor(dept_src);
        let field=dv.w.fields.iter_mut().find(|f|f.value.contains("Cost")).unwrap();
        field.value=field.value.replace("Cost","Price").into();
        let dout=review_save(&mut dv);
        assert_eq!(crate::server_rules::outcome(&json!({"script":dout}),&json!({"ruleHeaders":[["Subject","Sales/Price ${x}"]]})),Ok(true),"mixed literal broken: {dout}");
    }
    #[test]
    fn r4_other_clients_roundtrip(){
        for (name,script,old,new) in [
            ("Roundcube","require [\"fileinto\",\"date\",\"relational\"];\r\n# rule:[spam]\r\nif anyof (header :contains \"subject\" \"SPAM\", currentdate :value \"ge\" \"date\" \"2026-01-01\")\r\n{\r\n\tfileinto \"Junk\";\r\n\tstop;\r\n}\r\n","Junk","Spam"),
            ("Thunderbird","require [\"fileinto\"];\n\n# Sieve Filter\nif not anyof (address :domain :is \"from\" \"example.test\", not exists \"List-Id\") {\n  fileinto \"Other\";\n}\n","Other","Else"),
            ("Dovecot","require [\"variables\",\"fileinto\",\"mailbox\"];\nif header :matches \"List-Id\" \"*<*.example.test>*\" {\n  set :lower \"list\" \"${2}\";\n  fileinto :create \"Lists/${list}\";\n}\n","Lists/${list}","L/${list}"),
            ("Opaque","require [\"vnd.dovecot.pipe\",\"fileinto\"];\r\nif header :is \"X-A\" \"b\" {\r\n  pipe :try \"x\"   [\"a\",\t\"b\"] ;  # c\r\n  fileinto \"F\";\r\n}\r\nforeverypart { if header :contains \"Content-Type\" \"zip\" { break; } }\r\n","F","G"),
        ]{
            let mut v=completion_editor(script);
            let f=v.w.fields.iter_mut().find(|f|f.value==old).unwrap_or_else(||panic!("{name}: missing {old}"));
            f.value=new.into();
            assert_eq!(review_save(&mut v),script.replacen(&format!("\"{old}\""),&format!("\"{new}\""),1),"{name}");
        }
    }
    #[test]
    fn round4_repro_create_conflict_keeps_form_open_and_draft(){
        let mut v=View::new(false,&[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result("a",Ok(json!({"capabilities":{"sieve":"fileinto"},"rules":[{"id":"main","enabled":true,"script":"keep;"}]})),&v.ui);
        v.run(Lane::List);
        let i=v.ui.get_rows().iter().position(|r|r.title.starts_with("Server rules")).unwrap();
        v.w.pick(i,&v.ui).unwrap();
        v.command("New").unwrap();
        v.w.fields[0].value="main".into();
        v.w.fields.iter_mut().find(|f|f.label.trim()=="Value").unwrap().value="important".into();
        let _=v.w.submit_server("Save",&v.ui).unwrap().unwrap();
        v.w.server_result("a",Ok(json!({"conflict":true,"capabilities":{"sieve":"fileinto"},"rules":[{"id":"main","enabled":true,"script":"keep;"}]})),&v.ui);
        assert!(!v.ui.get_form().is_empty(),"create conflict closed form and discarded draft");
        assert!(v.w.fields.iter().any(|f|f.value=="important"),"draft field lost");
        assert!(v.ui.get_rule_conflict().to_lowercase().contains("name"),"missing rename prompt: {}",v.ui.get_rule_conflict());
    }
    #[test]
    fn round4_repro_conflict_overlap_offers_load_server_and_keeps_draft(){
        let mut v=completion_editor(r#"if header :is "Subject" "old" { keep; }"#);
        v.w.fields.iter_mut().find(|f|f.value=="old").unwrap().value="mine".into();
        let _=v.w.submit_server("Save",&v.ui).unwrap().unwrap();
        let remote=r#"if header :is "Subject" "theirs" { keep; }"#;
        v.w.server_result("a",Ok(json!({"conflict":true,"capabilities":{"sieve":"fileinto"},"rules":[{"id":"main","enabled":true,"script":remote}]})),&v.ui);
        assert!(v.ui.get_form_actions().iter().any(|s|s=="Load server version"),"missing Load server version action: {:?}",v.ui.get_form_actions().iter().collect::<Vec<_>>());
        assert!(v.ui.get_rule_conflict_mine().contains("mine"),"side-by-side draft missing");
        assert!(v.ui.get_rule_conflict_server().contains("theirs"),"side-by-side server version missing");
        v.w.submit_server("Load server version",&v.ui).unwrap();
        assert!(v.w.fields.iter().any(|f|f.value=="theirs"),"server version not loaded");
        assert!(v.ui.get_rule_conflict_mine().contains("mine"),"previous draft not kept available to copy");
    }
    #[test]
    fn round4_repro_date_currentdate_key_lists(){
        for (src, expect_header) in [
            (r#"require "date"; if currentdate :is "weekday" ["0","6"] { keep; }"#, false),
            (r#"require "date"; if date :is "Date" "weekday" ["0","6"] { keep; }"#, true),
        ] {
            let v=completion_editor(src);
            if expect_header {
                let h=v.w.fields.iter().find(|f|f.value=="Date").unwrap();
                assert_eq!(h.label.trim(),"Header","{src}");
            }
            let dp=v.w.fields.iter().find(|f|f.value_key=="weekday" || f.value=="weekday" || f.value=="Weekday").unwrap();
            assert_eq!(dp.label.trim(),"Date part","{src}");
            assert!(dp.choices.row_count()>0,"Date part missing picker: {src}");
            for k in ["0","6"] {
                let f=v.w.fields.iter().find(|f|f.value==k).unwrap();
                assert_eq!(f.label.trim(),"Value","key {k} mislabeled in {src}");
                assert_eq!(f.choices.row_count(),0,"key {k} got picker in {src}");
            }
        }
    }
    #[test]
    fn round4_repro_vacation_unit_switch_and_number_resync(){
        let mut v=completion_editor(r#"require ["vacation","vacation-seconds"]; vacation :seconds 3600 "out";"#);
        let unit=v.w.fields.iter().position(|f|f.label.trim()=="Interval unit").unwrap();
        let num=v.w.fields.iter().position(|f|f.label.trim()=="Interval").unwrap();
        v.w.edit_field(unit,"Days".into(),&v.ui);
        v.w.rule_edited(unit as i32,&v.ui);
        v.w.edit_field(num,"2".into(),&v.ui);
        v.w.rule_edited(num as i32,&v.ui);
        assert_eq!(v.ui.get_fields().row_data(num).unwrap().value.as_str(),"2","number field did not resync to UI model");
        let saved=review_save(&mut v);
        assert!(saved.contains(":days 2"),"failed switching 3600s -> Days -> 2: {saved}");
    }
    #[test]
    fn round4_repro_fileinto_mailboxexists_uses_variables_clears_choices(){
        for src in [
            r#"require ["variables","fileinto"]; fileinto "Archive";"#,
            r#"require ["variables","mailbox"]; if mailboxexists "Archive" { keep; }"#,
        ] {
            let mut v=completion_editor(src);
            let folder=v.w.fields.iter().position(|f|f.label.trim()=="Folder").unwrap();
            assert!(v.w.fields[folder].choices.row_count()>0,"expected initial folder choices for {src}");
            let mode=folder+1;
            v.w.edit_field(mode,"Uses variables".into(),&v.ui);
            v.w.rule_edited(mode as i32,&v.ui);
            assert_eq!(v.w.fields[folder].choices.row_count(),0,"choices not cleared in workspace for {src}");
            assert_eq!(v.ui.get_fields().row_data(folder).unwrap().choices.row_count(),0,"choices not cleared in UI model for {src}");
        }
    }
    #[test]
    fn round4_repro_rtl_and_arabic_strings(){
        let slint=include_str!("ui/desktop.slint");
        let multi=slint.lines().find(|l|l.contains("field.multiline && !field.advanced")).unwrap();
        assert!(multi.contains("horizontal-alignment:Dir.start") || multi.contains("horizontal-alignment: Dir.start"),"multiline TextEdit missing Dir.start: {multi}");
        let err_line=slint.lines().find(|l|l.contains("i==root.rule-error-index")).unwrap();
        assert!(err_line.contains("horizontal-alignment:Dir.start") || err_line.contains("horizontal-alignment: Dir.start"),"rule-error Label missing Dir.start: {err_line}");
        let adv=slint.lines().find(|l|l.contains("advanced-code :=")).unwrap();
        assert!(!adv.contains("Dir.start"),"advanced Sieve code must stay LTR: {adv}");
        let _lang=crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        for key in ["Missing condition separator","Zone","value","count"] {
            assert_ne!(crate::i18n::tr_str(key),key,"missing Arabic translation for {key}");
        }
        let parse_err=crate::server_rules::Script::parse("keep").unwrap_err().to_string();
        assert!(!parse_err.starts_with("Expected "), "parser Expected message not translated in Arabic: {parse_err}");
    }
    // ---- Round 5 review repros (Astra) ----
    #[test]
    fn r5_conflict_dialog_panes_visible_and_all_three_actions() {
        use slint::ComponentHandle;
        for rtl in [false, true] {
            let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                crate::i18n::Lang::Ar
            } else {
                crate::i18n::Lang::En
            });
            let mut v = completion_localized_editor(r#"if header :is "Subject" "old" { keep; }"#, rtl);
            v.w.fields.iter_mut().find(|f| f.value == "old").unwrap().value = "mine".into();
            let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
            let remote = r#"if header :is "Subject" "theirs" { keep; }"#;
            v.w.server_result(
                "a",
                Ok(json!({"conflict":true,"capabilities":{"sieve":"fileinto"},"rules":[{"id":"main","enabled":true,"script":remote}]})),
                &v.ui,
            );
            let actions: Vec<String> = v.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
            for expected in ["Cancel", "Load server version", "Reapply my changes"] {
                assert!(actions.iter().any(|a| a == expected), "rtl={rtl} missing action {expected} in {actions:?}");
            }
            v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
            v.ui.show().unwrap();
            slint::platform::update_timers_and_animations();
            let shot = v.ui.window().take_snapshot().unwrap();
            if let Some(out) = std::env::var_os("BAREED_R5_SHOTS") {
                image::save_buffer(
                    std::path::PathBuf::from(out).join(if rtl { "conflict-ar.png" } else { "conflict-en.png" }),
                    shot.as_bytes(),
                    shot.width(),
                    shot.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
            v.ui.hide().unwrap();
            // Both side-by-side script bodies (below the pane headings: y=210..335,
            // left pane x=195..530, right pane x=555..890) must render visible text ink.
            let body_ink = |x0: usize, x1: usize, y0: usize, y1: usize| {
                (y0..y1)
                    .flat_map(|y| (x0..x1).map(move |x| y * 1100 + x))
                    .filter(|&i| {
                        let p = shot.as_slice()[i];
                        p.g < 180
                    })
                    .count()
            };
            let left_ink = body_ink(195, 530, 210, 335);
            let right_ink = body_ink(555, 890, 210, 335);
            assert!(left_ink > 120 && right_ink > 120, "rtl={rtl} side-by-side panes look empty: left_ink={left_ink}, right_ink={right_ink}");
            // Primary Reapply button must be visibly rendered in the footer (y=680..775).
            let (ax0, ax1) = if rtl { (180, 420) } else { (680, 920) };
            let primary_px = (680..775)
                .flat_map(|y| (ax0..ax1).map(move |x| y * 1100 + x))
                .filter(|&i| {
                    let p = shot.as_slice()[i];
                    p.b > 180 && p.r < 90 && p.g < 60
                })
                .count();
            assert!(primary_px > 400, "rtl={rtl} conflict primary button not visible: primary_px={primary_px}");
        }
    }
    #[test]
    fn r5_load_server_version_long_script_keeps_actions_on_screen() {
        use slint::ComponentHandle;
        for rtl in [false, true] {
            let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                crate::i18n::Lang::Ar
            } else {
                crate::i18n::Lang::En
            });
            let prefix = "keep;\n".repeat(40);
            let base = format!(r#"{prefix}if header :is "Subject" "old" {{ keep; }}"#);
            let remote = base.replace("old", "theirs");
            let mut v = completion_localized_editor(&base, rtl);
            v.w.fields.iter_mut().find(|f| f.value == "old").unwrap().value = "mine".into();
            let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
            v.w.server_result(
                "a",
                Ok(json!({"conflict":true,"capabilities":{"sieve":"fileinto"},"rules":[{"id":"main","enabled":true,"script":remote}]})),
                &v.ui,
            );
            v.w.submit_server("Load server version", &v.ui).unwrap();
            assert!(
                v.ui.get_status().lines().count() <= 3,
                "rtl={rtl} footer status must stay bounded, got {} lines",
                v.ui.get_status().lines().count()
            );
            assert!(v.ui.get_rule_conflict_mine().contains("mine"));
            v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
            v.ui.show().unwrap();
            slint::platform::update_timers_and_animations();
            let shot = v.ui.window().take_snapshot().unwrap();
            if let Some(out) = std::env::var_os("BAREED_R5_SHOTS") {
                image::save_buffer(
                    std::path::PathBuf::from(out).join(if rtl { "long-load-ar.png" } else { "long-load-en.png" }),
                    shot.as_bytes(),
                    shot.width(),
                    shot.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
            }
            v.ui.hide().unwrap();
            // Primary Save button (accent purple/blue #2a00e0) must remain visible in the dialog footer (y=680..775).
            let (x0, x1) = if rtl { (250, 450) } else { (650, 850) };
            let accent_pixels = (680..775)
                .flat_map(|y| (x0..x1).map(move |x| y * 1100 + x))
                .filter(|&i| {
                    let p = shot.as_slice()[i];
                    p.b > 180 && p.r < 90 && p.g < 60
                })
                .count();
            assert!(accent_pixels > 400, "rtl={rtl} primary Save button pushed off-screen: accent_pixels={accent_pixels}");
        }
    }
    #[test]
    fn r5_modal_focus_trap_and_escape_returns_focus() {
        use slint::{
            ComponentHandle,
            platform::{Key, WindowEvent, update_timers_and_animations},
        };
        let mut v = completion_editor(r#"if header :is "Subject" "old" { keep; }"#);
        v.w.fields.iter_mut().find(|f| f.value == "old").unwrap().value = "mine".into();
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        let remote = r#"if header :is "Subject" "theirs" { keep; }"#;
        v.w.server_result(
            "a",
            Ok(json!({"conflict":true,"capabilities":{"sieve":"fileinto"},"rules":[{"id":"main","enabled":true,"script":remote}]})),
            &v.ui,
        );
        let ui = &v.ui;
        let minimized = std::rc::Rc::new(std::cell::Cell::new(false));
        let min_flag = minimized.clone();
        ui.on_chrome(move |c| {
            if c == "minimize" {
                min_flag.set(true);
            }
        });
        let cancelled = std::rc::Rc::new(std::cell::Cell::new(false));
        let cancel_flag = cancelled.clone();
        let weak = ui.as_weak();
        ui.on_submit(move |a| {
            if a == "Cancel" {
                cancel_flag.set(true);
                if let Some(u) = weak.upgrade() {
                    u.set_form("".into());
                }
            }
        });
        let main_hits = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let hits = main_hits.clone();
        ui.on_shortcut(move |text, _, _, _, typing| {
            if text == "r" && !typing {
                hits.set(hits.get() + 1);
                return "Handled".into();
            }
            "".into()
        });
        ui.window().set_size(slint::PhysicalSize::new(1100, 820));
        ui.show().unwrap();
        let press = |text: slint::SharedString| {
            update_timers_and_animations();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            update_timers_and_animations();
        };
        // Tabbing repeatedly inside the conflict modal must never reach the titlebar minimize button.
        for _ in 0..2 {
            press(Key::Tab.into());
        }
        let shot = ui.window().take_snapshot().unwrap();
        // Titlebar minimize button area (x=990..1035, y=0..38) must not have focus ring accent color.
        let min_focus_px = (0..38)
            .flat_map(|y| (990..1035).map(move |x| y * 1100 + x))
            .filter(|&i| {
                let p = shot.as_slice()[i];
                p.b > 180 && p.r < 90 && p.g < 60
            })
            .count();
        assert_eq!(min_focus_px, 0, "Tab escaped modal to titlebar minimize button ({min_focus_px} focus px)");
        assert!(!minimized.get(), "minimize button activated inside modal");
        press(Key::Escape.into());
        assert!(cancelled.get(), "Escape must cancel the conflict modal");
        assert!(ui.get_form().is_empty(), "form must close on Escape");
        press("r".into());
        assert_eq!(main_hits.get(), 1, "focus must return to main window after closing modal");
        ui.hide().unwrap();
    }
    #[test]
    fn r5_server_syntax_error_maps_to_rule_and_field_inline() {
        use slint::ComponentHandle;
        for rtl in [false, true] {
            let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                crate::i18n::Lang::Ar
            } else {
                crate::i18n::Lang::En
            });
            let mut v = completion_localized_editor(r#"if header :is "Subject" "old" { keep; }"#, rtl);
            v.w.server_result("a", Err(r#"NO "line 1: Invalid test""#.into()), &v.ui);
            assert!(
                v.ui.get_rule_error_index() >= 0,
                "rtl={rtl} syntax error stayed in footer with field index {}",
                v.ui.get_rule_error_index()
            );
            assert!(
                v.ui.get_rule_error_rule_index() >= 0,
                "rtl={rtl} rule heading was not highlighted"
            );
            assert!(
                !v.ui.get_rule_error().is_empty(),
                "rtl={rtl} inline rule_error message was empty"
            );
            assert!(
                v.ui.get_status_details().contains("line 1: Invalid test"),
                "rtl={rtl} raw details missing"
            );
            if let Some(out) = std::env::var_os("BAREED_R5_SHOTS") {
                v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
                v.ui.show().unwrap();
                slint::platform::update_timers_and_animations();
                let shot = v.ui.window().take_snapshot().unwrap();
                image::save_buffer(
                    std::path::PathBuf::from(out).join(if rtl { "syntax-error-ar.png" } else { "syntax-error-en.png" }),
                    shot.as_bytes(),
                    shot.width(),
                    shot.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
                v.ui.hide().unwrap();
            }
        }
    }
    #[test]
    fn r5_header_name_is_editable_picker() {
        use slint::ComponentHandle;
        for rtl in [false, true] {
            let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                crate::i18n::Lang::Ar
            } else {
                crate::i18n::Lang::En
            });
            let mut v = completion_localized_editor(r#"if exists "Subject" { keep; }"#, rtl);
            let idx = v
                .w
                .fields
                .iter()
                .position(|f| f.value == "Subject")
                .unwrap();
            assert!(v.w.fields[idx].editable_choices, "Header field must be editable picker");
            let choices: Vec<String> = v.w.fields[idx].choices.iter().map(|s| s.to_string()).collect();
            for hdr in [
                "Subject",
                "From",
                "To",
                "Cc",
                "Reply-To",
                "List-Id",
                "List-Unsubscribe",
                "X-Spam-Flag",
                "X-Spam-Status",
                "Return-Path",
                "Received",
                "Message-ID",
                "Delivered-To",
                "Sender",
            ] {
                assert!(choices.iter().any(|c| c == hdr), "missing header choice {hdr} in {choices:?}");
            }
            if let Some(out) = std::env::var_os("BAREED_R5_SHOTS") {
                v.ui.set_rule_picker_open_index(idx as i32);
                v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
                v.ui.show().unwrap();
                slint::platform::update_timers_and_animations();
                let shot = v.ui.window().take_snapshot().unwrap();
                image::save_buffer(
                    std::path::PathBuf::from(out).join(if rtl { "header-picker-ar.png" } else { "header-picker-en.png" }),
                    shot.as_bytes(),
                    shot.width(),
                    shot.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
                v.ui.hide().unwrap();
            }
            v.w.edit_field(idx, "X-Custom-Tag".into(), &v.ui);
            v.w.rule_edited(idx as i32, &v.ui);
            assert!(review_save(&mut v).contains(r#""X-Custom-Tag""#));
        }
    }
    #[test]
    fn r5_preview_undecidable_friendly_en_and_ar() {
        {
            let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
            let mut v = View::new(false, &[]);
            v.w.server_result("a", Ok(json!({"preview":[],"serverOnly":3,"total":3})), &v.ui);
            let st = v.ui.get_status().to_string();
            assert!(!st.contains("requires server data"), "old alarming copy remained: {st}");
            assert!(st.to_lowercase().contains("can't tell here"), "unexpected EN copy: {st}");
            assert!(!st.to_lowercase().contains("will be checked on the server"), "false server promise remained: {st}");
        }
        {
            let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
            let mut v = View::new(false, &[]);
            v.w.server_result("a", Ok(json!({"preview":[],"serverOnly":3,"total":3})), &v.ui);
            let st = v.ui.get_status().to_string();
            assert!(!st.contains("requires server data") && !st.contains("Can't tell here"), "untranslated AR copy: {st}");
            assert!(st.contains("غير متاحة محليًا"), "missing natural Arabic copy: {st}");
        }
    }
    #[test]
    fn r5_all_action_labels_translated_in_arabic() {
        let slint = include_str!("ui/desktop.slint");
        let fn_start = slint.find("pure function tr-action(").unwrap();
        let fn_end = slint[fn_start..].find("return id;").unwrap() + fn_start;
        let tr_action_body = &slint[fn_start..fn_end];
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        for action in [
            "Load server version",
            "Reapply my changes",
            "Apply",
            "Use an app password instead",
            "Server settings",
            "Sign in",
            "Cancel",
            "Save",
            "Add",
            "Test rule",
            "Check",
            "Delete",
            "Reconnect",
            "Duplicate",
            "Move up",
            "Move down",
            "Server rules",
            "Activate",
            "Turn off",
            "Turn off and delete",
            "Turn back on",
            "Refresh",
        ] {
            assert!(
                tr_action_body.contains(&format!("if (id == \"{action}\")")),
                "tr-action in desktop.slint missing {action}"
            );
            assert_ne!(
                crate::i18n::tr_str(action),
                action,
                "missing Arabic translation in .po for action {action}"
            );
        }
    }
    #[test]
    fn r5_friendly_connection_and_auth_errors() {
        for rtl in [false, true] {
            let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                crate::i18n::Lang::Ar
            } else {
                crate::i18n::Lang::En
            });
            let mut v = completion_localized_editor(r#"if header :is "Subject" "old" { keep; }"#, rtl);
            v.w.server_result(
                "a",
                Err("No connection could be made because the target machine actively refused it. (os error 10061)".into()),
                &v.ui,
            );
            let down = v.ui.get_status().to_string();
            assert!(!down.contains("os error 10061") && !down.contains("actively refused"), "rtl={rtl} raw OS error shown: {down}");
            assert!(v.ui.get_status_details().contains("10061"), "rtl={rtl} details missing raw OS error");
            v.w.server_result("a", Err(r#"NO "Authentication failed""#.into()), &v.ui);
            let auth = v.ui.get_status().to_string();
            assert!(!auth.starts_with("NO "), "rtl={rtl} raw NO response shown: {auth}");
            assert!(v.ui.get_status_details().contains("Authentication failed"), "rtl={rtl} details missing raw auth error");
        }
    }
    #[test]
    fn r6_single_active_appends_new_and_confirms_activation_and_deactivation() {
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let rc_script = r#"if header :is "Subject" "rc" { keep; }"#;
        let extra_script = r#"if header :is "Subject" "extra" { keep; }"#;
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [
                    {"id": "roundcube", "enabled": true, "script": rc_script, "structured": true},
                    {"id": "extra", "enabled": false, "script": extra_script, "structured": true}
                ]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        // Header subtitle must truthfully describe single-active behavior (not claim all scripts run).
        let hdr = v.ui.get_rows().iter().find(|r| r.title.starts_with("Server rules")).unwrap();
        assert!(
            hdr.subtitle.contains("roundcube") || hdr.subtitle.to_lowercase().contains("active"),
            "header subtitle must be truthful about singleActive script: {}",
            hdr.subtitle
        );
        // 1. Clicking New on a singleActive server with an active script appends to the active script by default.
        let hdr_idx = v.ui.get_rows().iter().position(|r| r.title.starts_with("Server rules")).unwrap();
        v.w.pick(hdr_idx, &v.ui).unwrap();
        v.command("New").unwrap();
        v.w.fields
            .iter_mut()
            .rev()
            .find(|f| f.value.is_empty() && f.label.trim() == "Value")
            .unwrap()
            .value = "alerts".into();
        let req = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        assert_eq!(req["change"]["kind"], "update", "New on singleActive with active script should append to active script");
        assert_eq!(req["change"]["before"]["id"], "roundcube");
        assert!(req["change"]["patch"]["script"].as_str().unwrap().contains("rc"));
        v.w.close_form(&v.ui);

        // 2. Activating an inactive script while roundcube is active must prompt confirmation naming roundcube.
        let extra_idx = v.ui.get_rows().iter().position(|r| r.title == "extra").unwrap();
        v.w.pick(extra_idx, &v.ui).unwrap();
        let immediate = v.command("Toggle").unwrap();
        assert!(immediate.is_none(), "Toggle on inactive singleActive script must confirm first, not send SETACTIVE immediately");
        assert!(!v.ui.get_form().is_empty(), "confirmation modal must open");
        assert!(
            v.ui.get_form_message().contains("roundcube")
                || v.ui.get_status().contains("roundcube")
                || v.ui.get_form_title().contains("roundcube")
                || v.ui.get_rule_conflict().contains("roundcube"),
            "confirmation must name the script that will be turned off (roundcube)"
        );
        if let Some(out) = std::env::var_os("BAREED_R6_SHOTS") {
            use slint::ComponentHandle;
            for rtl in [false, true] {
                let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                    crate::i18n::Lang::Ar
                } else {
                    crate::i18n::Lang::En
                });
                let mut sv = View::new(false, &[]);
                crate::i18n::apply_ui_lang(&sv.ui);
                sv.command("Rules").unwrap();
                sv.run(Lane::List);
                sv.w.server_result(
                    "a",
                    Ok(json!({
                        "capabilities": {"sieve": "fileinto", "singleActive": true},
                        "rules": [
                            {"id": "roundcube", "enabled": true, "script": rc_script, "structured": true},
                            {"id": "extra", "enabled": false, "script": extra_script, "structured": true}
                        ]
                    })),
                    &sv.ui,
                );
                sv.run(Lane::List);
                let ei = sv.ui.get_rows().iter().position(|r| r.title == "extra").unwrap();
                sv.w.pick(ei, &sv.ui).unwrap();
                sv.command("Toggle").unwrap();
                sv.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
                sv.ui.show().unwrap();
                slint::platform::update_timers_and_animations();
                let shot = sv.ui.window().take_snapshot().unwrap();
                image::save_buffer(
                    std::path::PathBuf::from(&out).join(if rtl { "activate-confirm-ar.png" } else { "activate-confirm-en.png" }),
                    shot.as_bytes(),
                    shot.width(),
                    shot.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
                sv.ui.hide().unwrap();
            }
        }
        let confirmed = v.w.submit_server("Activate", &v.ui).unwrap().unwrap();
        assert_eq!(confirmed["change"]["kind"], "toggle");
        assert_eq!(confirmed["change"]["enabled"], true);
        v.w.close_form(&v.ui);

        // 3. Turning off the active script must also confirm before sending SETACTIVE "".
        let rc_idx = v.ui.get_rows().iter().position(|r| r.title == "roundcube").unwrap();
        v.w.pick(rc_idx, &v.ui).unwrap();
        let immediate_off = v.command("Toggle").unwrap();
        assert!(immediate_off.is_none(), "Deactivating the only active script must confirm before SETACTIVE \"\"");
        assert!(!v.ui.get_form().is_empty(), "deactivation confirmation modal must open");
        let confirmed_off = v.w.submit_server("Turn off", &v.ui).unwrap().unwrap();
        assert_eq!(confirmed_off["change"]["kind"], "toggle");
        assert_eq!(confirmed_off["change"]["enabled"], false);
    }
    #[test]
    fn r6_unsupported_sieve_command_is_readonly_card_not_textedit() {
        let slint = include_str!("ui/desktop.slint");
        let adv_line = slint.lines().find(|l| l.contains("advanced-code :=")).unwrap();
        assert!(
            !adv_line.contains("TextEdit") && !adv_line.contains("LineEdit"),
            "unsupported Sieve command must not use an editable raw text box: {adv_line}"
        );
        let src = r#"if header :is "Subject" "old" { x-future :tag "body"; keep; }"#;
        let mut v = completion_editor(src);
        let adv = v.w.fields.iter_mut().find(|f| f.advanced).unwrap();
        adv.value = "hacked;".into();
        v.w.fields.iter_mut().find(|f| f.value == "old").unwrap().value = "new".into();
        let saved = review_save(&mut v);
        assert!(
            saved.contains(r#"x-future :tag "body";"#) && !saved.contains("hacked"),
            "unsupported command must be preserved byte-for-byte: {saved}"
        );
        if let Some(out) = std::env::var_os("BAREED_R6_SHOTS") {
            use slint::ComponentHandle;
            let card_src = r#"if exists "Subject" { x-future :tag "body"; keep; }"#;
            for rtl in [false, true] {
                let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                    crate::i18n::Lang::Ar
                } else {
                    crate::i18n::Lang::En
                });
                let sv = completion_localized_editor(card_src, rtl);
                sv.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
                sv.ui.show().unwrap();
                slint::platform::update_timers_and_animations();
                let shot = sv.ui.window().take_snapshot().unwrap();
                image::save_buffer(
                    std::path::PathBuf::from(&out).join(if rtl { "unsupported-card-ar.png" } else { "unsupported-card-en.png" }),
                    shot.as_bytes(),
                    shot.width(),
                    shot.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
                sv.ui.hide().unwrap();
            }
        }
    }
    #[test]
    fn r6_conflict_load_server_ignores_invalid_draft_and_disables_structural_edits() {
        let base = r#"require ["vacation","vacation-seconds"]; vacation :seconds 3600 "out";"#;
        let remote = r#"require ["vacation","vacation-seconds"]; vacation :seconds 7200 "away";"#;
        let mut v = completion_editor(base);
        v.w.fields.iter_mut().find(|f| f.value == "out").unwrap().value = "mine".into();
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        v.w.server_result(
            "a",
            Ok(json!({"conflict":true,"capabilities":{"sieve":"vacation vacation-seconds"},"rules":[{"id":"main","enabled":true,"script":remote}]})),
            &v.ui,
        );
        // Make the draft invalid (bad interval number), then click Load server version: must NOT be blocked!
        v.w.fields.iter_mut().find(|f| f.label.trim() == "Interval").unwrap().value = "abc".into();
        // Structural edits during conflict must be rejected cleanly without mutating.
        assert!(v.w.submit_server("Add", &v.ui).is_err(), "Add must be blocked during conflict");
        assert!(v.w.submit_server("Remove 1", &v.ui).is_err(), "Remove must be blocked during conflict");
        assert!(v.w.submit_server("Up 1", &v.ui).is_err(), "Up must be blocked during conflict");
        // Now Load server version must succeed even though draft has invalid number "abc"!
        v.w.submit_server("Load server version", &v.ui)
            .expect("Load server version must not validate draft first");
        assert!(v.w.fields.iter().any(|f| f.value == "away"), "server version must load");
        assert!(v.ui.get_rule_conflict_mine().contains("mine"), "previous draft must be preserved");
        if let Some(out) = std::env::var_os("BAREED_R6_SHOTS") {
            use slint::ComponentHandle;
            let two_base = "keep;\nstop;\nif header :is \"Subject\" \"old\" { keep; }\n";
            let two_remote = "keep;\nstop;\nif header :is \"Subject\" \"theirs\" { keep; }\n";
            for rtl in [false, true] {
                let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                    crate::i18n::Lang::Ar
                } else {
                    crate::i18n::Lang::En
                });
                let mut sv = completion_localized_editor(two_base, rtl);
                sv.w.fields.iter_mut().find(|f| f.value == "old").unwrap().value = "mine".into();
                let _ = sv.w.submit_server("Save", &sv.ui).unwrap().unwrap();
                sv.w.server_result(
                    "a",
                    Ok(json!({"conflict":true,"capabilities":{"sieve":"fileinto"},"rules":[{"id":"main","enabled":true,"script":two_remote}]})),
                    &sv.ui,
                );
                sv.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
                sv.ui.show().unwrap();
                slint::platform::update_timers_and_animations();
                let shot = sv.ui.window().take_snapshot().unwrap();
                image::save_buffer(
                    std::path::PathBuf::from(&out).join(if rtl { "conflict-disabled-ar.png" } else { "conflict-disabled-en.png" }),
                    shot.as_bytes(),
                    shot.width(),
                    shot.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
                sv.ui.hide().unwrap();
            }
        }
    }
    #[test]
    fn r6_test_rule_results_scrollable_not_truncated_in_footer() {
        let mut v = completion_editor(r#"if header :is "Subject" "old" { keep; }"#);
        let titles: Vec<String> = (1..=15).map(|i| format!("Matching email #{i}")).collect();
        v.w.server_result(
            "a",
            Ok(json!({"preview": titles, "serverOnly": 3, "total": 20})),
            &v.ui,
        );
        assert!(
            v.ui.get_status().lines().count() <= 2,
            "Test-rule results must not dump 15 lines into the 54px footer: {}",
            v.ui.get_status()
        );
        assert!(v.ui.get_rule_preview_open(), "scrollable results card must open");
        assert_eq!(v.ui.get_rule_preview_items().row_count(), 15, "all 15 matched emails must be listed");
        assert!(v.ui.get_rule_preview_summary().contains("Matched 15 of 17"));
        assert!(v.ui.get_rule_preview_note().contains("Checked a local sample of 20 recent messages"));
        assert!(v.ui.get_rule_preview_note().contains("Can't tell here"));
        if let Some(out) = std::env::var_os("BAREED_R6_SHOTS") {
            use slint::ComponentHandle;
            for rtl in [false, true] {
                let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                    crate::i18n::Lang::Ar
                } else {
                    crate::i18n::Lang::En
                });
                let mut sv = completion_localized_editor(r#"if header :is "Subject" "old" { keep; }"#, rtl);
                sv.w.server_result(
                    "a",
                    Ok(json!({"preview": titles, "serverOnly": 3, "total": 20})),
                    &sv.ui,
                );
                sv.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
                sv.ui.show().unwrap();
                slint::platform::update_timers_and_animations();
                let shot = sv.ui.window().take_snapshot().unwrap();
                image::save_buffer(
                    std::path::PathBuf::from(&out).join(if rtl { "results-ar.png" } else { "results-en.png" }),
                    shot.as_bytes(),
                    shot.width(),
                    shot.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
                sv.ui.hide().unwrap();
            }
        }
    }
    #[test]
    fn r6_main_rules_view_shows_expandable_details_on_connection_error() {
        let slint = include_str!("ui/desktop.slint");
        let bar_start = slint.find(r#"if root.profile-loaded && root.status!="" && root.form=="" && !root.cat-manage-open:"#).unwrap();
        let bar_end = slint[bar_start..].find("if root.flyout.length").unwrap() + bar_start;
        let main_bar = &slint[bar_start..bar_end];
        assert!(
            main_bar.contains("status-details"),
            "Main Rules view status bar must include expandable Details control"
        );
        for rtl in [false, true] {
            let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                crate::i18n::Lang::Ar
            } else {
                crate::i18n::Lang::En
            });
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            v.command("Rules").unwrap();
            v.run(Lane::List);
            v.w.server_result(
                "a",
                Err("No connection could be made because the target machine actively refused it. (os error 10061)".into()),
                &v.ui,
            );
            assert!(v.ui.get_form().is_empty());
            assert!(v.ui.get_status_details().contains("10061"));
            if let Some(out) = std::env::var_os("BAREED_R6_SHOTS") {
                use slint::ComponentHandle;
                v.ui.set_status_details_open(true);
                v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
                v.ui.show().unwrap();
                slint::platform::update_timers_and_animations();
                let shot = v.ui.window().take_snapshot().unwrap();
                image::save_buffer(
                    std::path::PathBuf::from(&out).join(if rtl { "main-details-ar.png" } else { "main-details-en.png" }),
                    shot.as_bytes(),
                    shot.width(),
                    shot.height(),
                    image::ColorType::Rgba8,
                )
                .unwrap();
                v.ui.hide().unwrap();
            }
        }
    }
    #[test]
    fn r6_inline_syntax_error_maps_against_submitted_script_after_require_shift() {
        let src = "if header :is \"Subject\" \"a\" { keep; }\nif header :is \"Subject\" \"b\" { keep; }\n";
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto regex", "singleActive": true, "checkScript": true},
                "rules": [{"id": "main", "enabled": true, "script": src, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Edit").unwrap();
        // Changing rule 1 Match type to Regular expression causes collect() to prepend `require "regex";\n`,
        // shifting rule 2 from line 2 to line 3 in the submitted script!
        let mt = v.w.fields.iter().position(|f| f.label.trim() == "Match type").unwrap();
        v.w.edit_field(mt, "Regular expression".into(), &v.ui);
        let rev = v.w.rule_edited(mt as i32, &v.ui).unwrap();
        let req = v.w.rule_check(rev, &v.ui).expect("rule_check should produce request");
        let submitted = req["change"]["patch"]["script"].as_str().unwrap();
        assert!(submitted.lines().next().unwrap().contains("require"), "expected require line added: {submitted}");
        assert!(submitted.lines().nth(2).unwrap().contains("\"b\""), "rule 2 should be on line 3: {submitted}");
        v.w.rule_checked(Some(rev), Err(r#"NO "line 3: Invalid test""#.into()), &v.ui);
        let err_idx = v.ui.get_rule_error_index() as usize;
        let b_idx = v.w.fields.iter().position(|f| f.value == "b").unwrap();
        let b_heading = (0..=b_idx).rev().find(|&k| v.w.fields[k].heading).unwrap();
        assert!(
            err_idx >= b_heading && err_idx <= b_idx,
            "line 3 error should map to rule 2 ({b_heading}..={b_idx}), got {err_idx}"
        );
    }
    #[test]
    fn r6_live_syntax_check_debounced_and_rate_capped_while_explicit_check_works() {
        let main_rs = include_str!("main.rs");
        assert!(
            !main_rs.contains("Duration::from_millis(700)"),
            "live syntax check debounce must not be 700ms (fail2ban lockout risk)"
        );
        let src = r#"if header :is "Subject" "old" { keep; }"#;
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true, "checkScript": true},
                "rules": [{"id": "main", "enabled": true, "script": src, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Edit").unwrap();
        let val_idx = v.w.fields.iter().position(|f| f.value == "old").unwrap();
        let mut fired = 0;
        for n in 0..6 {
            v.w.edit_field(val_idx, format!("v{n}").into(), &v.ui);
            let rev = v.w.rule_edited(val_idx as i32, &v.ui).unwrap();
            if v.w.rule_check(rev, &v.ui).is_some() {
                fired += 1;
            }
        }
        assert!(fired <= 1, "rapid live checks must be rate-capped, fired {fired} times");
        // Explicit Check button must still work immediately!
        let explicit = v.w.submit_server("Check", &v.ui).unwrap();
        assert!(explicit.is_some(), "explicit Check button must still work immediately");
    }
    #[test]
    fn r6_delete_active_script_offers_turn_off_and_delete_and_translates_no_active() {
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [{"id": "main", "enabled": true, "script": "keep;", "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Delete").unwrap();
        let actions: Vec<String> = v.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
        assert!(
            actions.iter().any(|a| a == "Turn off and delete"),
            "deleting active singleActive script must offer 'Turn off and delete', got {actions:?}"
        );
        // Check typed notApplied NO (ACTIVE) handling through the real job decoder in BOTH EN and AR.
        for rtl in [false, true] {
            let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                crate::i18n::Lang::Ar
            } else {
                crate::i18n::Lang::En
            });
            crate::i18n::apply_ui_lang(&v.ui);
            v.run(Lane::List);
            let row_idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
            v.w.pick(row_idx, &v.ui).unwrap();
            v.command("Delete").unwrap();
            let req = v.w.submit_server("Turn off and delete", &v.ui).unwrap().unwrap();
            assert_eq!(req["change"]["kind"], "deactivate-and-delete");
            let raw_reply = json!({
                "notApplied": true,
                "detail": r#"NO (ACTIVE) "Cannot delete active script""#,
                "needsConsent": false,
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "conflict": false
            });
            let decoded = crate::jobs::checked_reply(raw_reply).map_err(|e| e.to_string());
            assert!(
                decoded.is_ok(),
                "rtl={rtl}: jobs::checked_reply must preserve typed notApplied, got {decoded:?}"
            );
            v.w.finish_server_rule("a", None, true, decoded, &v.ui);
            let st = v.ui.get_status().to_string();
            assert!(!st.starts_with("NO "), "rtl={rtl}: raw NO (ACTIVE) leaked: {st}");
            assert!(
                v.ui.get_form().is_empty(),
                "rtl={rtl}: notApplied must close confirmation dialog without opening recovery dialog"
            );
            v.run(Lane::List);
            assert!(
                v.ui.get_rows().iter().any(|r| r.title == "main"),
                "rtl={rtl}: notApplied must keep cached rule intact"
            );
            if rtl {
                assert!(st.contains("أوقف"), "missing Arabic active-delete hint: {st}");
            } else {
                assert!(st.contains("Turn this rule off before deleting it"), "missing EN active-delete hint: {st}");
            }
        }
    }
    #[test]
    fn r6_focus_restores_to_opener_and_full_tab_shift_tab_with_header_picker() {
        use slint::{
            ComponentHandle,
            platform::{Key, WindowEvent, update_timers_and_animations},
        };
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [{"id": "main", "enabled": true, "script": r#"if exists "Subject" { keep; }"#, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let row_idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v.w.pick(row_idx, &v.ui).unwrap();
        let weak = v.ui.as_weak();
        let reopened = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let reopened_c = reopened.clone();
        v.ui.on_cmd(move |c| {
            if c == "Edit" {
                reopened_c.set(reopened_c.get() + 1);
            }
        });
        v.ui.on_submit(move |a| {
            if a == "Cancel" {
                if let Some(u) = weak.upgrade() {
                    u.set_form("".into());
                }
            }
        });
        v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
        v.ui.show().unwrap();
        let edit_pos = slint::LogicalPosition::new(487.0, 59.0);
        v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: edit_pos });
        v.ui.window().dispatch_event(WindowEvent::PointerPressed { position: edit_pos, button: slint::platform::PointerEventButton::Left });
        v.ui.window().dispatch_event(WindowEvent::PointerReleased { position: edit_pos, button: slint::platform::PointerEventButton::Left });
        update_timers_and_animations();
        assert_eq!(reopened.get(), 1, "clicking Edit toolbar button should trigger Edit");
        v.command("Edit").unwrap();
        let ui = &v.ui;
        let press = |text: slint::SharedString| {
            update_timers_and_animations();
            ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            ui.window().dispatch_event(WindowEvent::KeyReleased { text });
            update_timers_and_animations();
        };
        assert!(!ui.get_form().is_empty());
        // Expand header picker and cycle Tab + Backtab repeatedly; minimize button must NEVER get focus!
        let hdr_idx = v.w.fields.iter().position(|f| f.value == "Subject").unwrap();
        ui.set_rule_picker_open_index(hdr_idx as i32);
        update_timers_and_animations();
        for _ in 0..24 {
            press(Key::Tab.into());
            let shot = ui.window().take_snapshot().unwrap();
            let min_focus_px = (0..38)
                .flat_map(|y| (990..1035).map(move |x| y * 1100 + x))
                .filter(|&i| {
                    let p = shot.as_slice()[i];
                    p.b > 180 && p.r < 90 && p.g < 60
                })
                .count();
            assert_eq!(min_focus_px, 0, "Tab escaped modal with HeaderPicker open");
        }
        for _ in 0..24 {
            press(Key::Backtab.into());
            let shot = ui.window().take_snapshot().unwrap();
            let min_focus_px = (0..38)
                .flat_map(|y| (990..1035).map(move |x| y * 1100 + x))
                .filter(|&i| {
                    let p = shot.as_slice()[i];
                    p.b > 180 && p.r < 90 && p.g < 60
                })
                .count();
            assert_eq!(min_focus_px, 0, "Shift+Tab escaped modal with HeaderPicker open");
        }
        // First Escape closes HeaderPicker; second Escape closes modal and restores focus to Edit button!
        press(Key::Escape.into());
        assert_eq!(ui.get_rule_picker_open_index(), -1, "first Escape closes HeaderPicker");
        assert!(!ui.get_form().is_empty(), "modal stays open when Escape closes HeaderPicker");
        press(Key::Escape.into());
        assert!(ui.get_form().is_empty(), "second Escape closes modal");
        // Pressing Space/Enter on the restored Edit button must trigger Edit again!
        press(" ".into());
        assert_eq!(reopened.get(), 2, "focus must return to the Edit button that opened the modal");
        ui.hide().unwrap();
    }
    #[test]
    fn r6_arabic_server_diagnostic_translated_and_load_notice_shown_once() {
        // 1. Arabic syntax error must translate recognized diagnostic ("Invalid test"), keeping raw in Details.
        {
            let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
            let mut v = completion_localized_editor(r#"if header :is "Subject" "old" { keep; }"#, true);
            v.w.server_result("a", Err(r#"NO "line 1: Invalid test""#.into()), &v.ui);
            assert!(
                !v.ui.get_rule_error().contains("Invalid test"),
                "Arabic inline error leaked English diagnostic: {}",
                v.ui.get_rule_error()
            );
            assert!(
                !v.ui.get_status().contains("Invalid test"),
                "Arabic status leaked English diagnostic: {}",
                v.ui.get_status()
            );
            assert!(
                v.ui.get_status_details().contains("Invalid test"),
                "raw server diagnostic must be preserved in Details"
            );
        }
        // 2. Load server version notice must appear once (not both above and below the editor).
        let mut v = completion_editor(r#"if header :is "Subject" "old" { keep; }"#);
        v.w.fields.iter_mut().find(|f| f.value == "old").unwrap().value = "mine".into();
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        v.w.server_result(
            "a",
            Ok(json!({"conflict":true,"capabilities":{"sieve":"fileinto"},"rules":[{"id":"main","enabled":true,"script":r#"if header :is "Subject" "theirs" { keep; }"#}]})),
            &v.ui,
        );
        v.w.submit_server("Load server version", &v.ui).unwrap();
        assert!(!v.ui.get_rule_conflict().is_empty(), "notice should appear in top banner");
        assert!(
            v.ui.get_status().is_empty(),
            "Load server version notice must not be duplicated in footer status: {}",
            v.ui.get_status()
        );
    }
    #[test]
    fn r7_activation_sends_expected_active_and_reconfirms_on_conflict() {
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [
                    {"id": "roundcube", "enabled": true, "script": "keep;", "structured": true},
                    {"id": "extra", "enabled": false, "script": "stop;", "structured": true}
                ]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let extra_idx = v.ui.get_rows().iter().position(|r| r.title == "extra").unwrap();
        v.w.pick(extra_idx, &v.ui).unwrap();
        assert!(v.command("Toggle").unwrap().is_none());
        assert!(v.ui.get_form_message().contains("roundcube"));
        let req = v.w.submit_server("Activate", &v.ui).unwrap().unwrap();
        assert_eq!(req["change"]["kind"], "toggle");
        assert_eq!(req["change"]["enabled"], true);
        assert_eq!(
            req["change"]["expectedActive"], "roundcube",
            "Activate request must include expectedActive"
        );
        // Simulate another client activating "z_filters" before SETACTIVE ran -> server returns conflict + fresh rules.
        v.w.server_result(
            "a",
            Ok(json!({
                "conflict": true,
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [
                    {"id": "roundcube", "enabled": false, "script": "keep;", "structured": true},
                    {"id": "extra", "enabled": false, "script": "stop;", "structured": true},
                    {"id": "z_filters", "enabled": true, "script": "keep;", "structured": true}
                ]
            })),
            &v.ui,
        );
        assert!(!v.ui.get_form().is_empty(), "conflict must re-prompt confirmation");
        assert!(
            v.ui.get_form_message().contains("z_filters"),
            "re-confirmation must name the new active script z_filters: {}",
            v.ui.get_form_message()
        );
        let req2 = v.w.submit_server("Activate", &v.ui).unwrap().unwrap();
        assert_eq!(req2["change"]["expectedActive"], "z_filters");
    }
    #[test]
    fn r7_failed_turn_off_and_delete_reloads_warns_off_and_offers_turn_back_on() {
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [{"id": "main", "enabled": true, "script": "keep;", "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Delete").unwrap();
        let _ = v.w.submit_server("Turn off and delete", &v.ui).unwrap().unwrap();
        v.w.server_result(
            "a",
            Ok(json!({
                "deactivatedButDeleteFailed": true,
                "deactivatedId": "main",
                "deleteError": r#"NO "Delete denied""#,
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [{"id": "main", "enabled": false, "script": "keep;", "structured": true}]
            })),
            &v.ui,
        );
        assert!(!v.ui.get_form().is_empty(), "partial failure must open warning dialog");
        assert!(
            v.ui.get_form_message().to_lowercase().contains("turned off")
                && v.ui.get_form_message().to_lowercase().contains("no server rules"),
            "dialog must plainly state filtering is now off: {}",
            v.ui.get_form_message()
        );
        assert!(
            v.ui.get_status_details().contains("Delete denied"),
            "raw delete error must be in Details"
        );
        let actions: Vec<String> = v.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
        assert!(
            actions.iter().any(|a| a == "Turn back on"),
            "dialog must offer Turn back on, got {actions:?}"
        );
        let req = v.w.submit_server("Turn back on", &v.ui).unwrap().unwrap();
        assert_eq!(req["change"]["kind"], "toggle");
        assert_eq!(req["change"]["enabled"], true);
        assert_eq!(req["change"]["before"]["id"], "main");
    }
    #[test]
    fn r7_untouched_new_sieve_rule_refuses_save_with_enter_a_value() {
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [{"id": "roundcube", "enabled": true, "script": r#"if header :is "Subject" "rc" { keep; }"#, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let hdr_idx = v.ui.get_rows().iter().position(|r| r.title.starts_with("Server rules")).unwrap();
        v.w.pick(hdr_idx, &v.ui).unwrap();
        v.command("New").unwrap();
        let err = v
            .w
            .submit_server("Save", &v.ui)
            .expect_err("untouched New rule with empty match value must refuse to save");
        assert!(
            err.to_string().contains("Enter a value"),
            "expected 'Enter a value', got: {err}"
        );
        assert!(v.ui.get_rule_error_index() >= 0, "empty Value field should be highlighted inline");
        v.w.fields
            .iter_mut()
            .rev()
            .find(|f| f.value.is_empty() && f.label.trim() == "Value")
            .unwrap()
            .value = "invoices".into();
        let ok = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        assert!(ok["change"]["patch"]["script"].as_str().unwrap().contains("invoices"));
    }
    #[test]
    fn r7_conflict_mode_locks_deleted_and_locked_rules_without_duplicate_banners() {
        let slint = include_str!("ui/desktop.slint");
        assert!(
            slint.contains("conflict-locked: root.rule-conflict-active"),
            "conflict-locked must use explicit rule-conflict-active state"
        );
        // 1. Deleted rule on server: conflict-active must be true and banner not duplicated in status.
        let mut v = completion_editor(r#"keep; if header :is "Subject" "old" { keep; }"#);
        v.w.fields.iter_mut().find(|f| f.value == "old").unwrap().value = "mine".into();
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        v.w.server_result(
            "a",
            Ok(json!({"conflict": true, "capabilities": {"sieve": "fileinto"}, "rules": []})),
            &v.ui,
        );
        assert!(v.ui.get_rule_conflict_active(), "deleted rule conflict must lock structural controls");
        assert!(!v.ui.get_rule_conflict().is_empty());
        assert!(
            v.ui.get_status().is_empty(),
            "deleted banner must not repeat in footer: {}",
            v.ui.get_status()
        );
        assert!(v.w.submit_server("Remove 0", &v.ui).is_err());

        // 2. Locked rule on server: conflict-active must be true and banner not duplicated in status.
        let mut v2 = completion_editor(r#"keep; if header :is "Subject" "old" { keep; }"#);
        v2.w.fields.iter_mut().find(|f| f.value == "old").unwrap().value = "mine".into();
        let _ = v2.w.submit_server("Save", &v2.ui).unwrap().unwrap();
        v2.w.server_result(
            "a",
            Ok(json!({
                "conflict": true,
                "capabilities": {"sieve": "fileinto"},
                "rules": [{"id": "main", "enabled": true, "isReadOnly": true, "script": "keep;"}]
            })),
            &v2.ui,
        );
        assert!(v2.ui.get_rule_conflict_active(), "locked rule conflict must lock structural controls");
        assert!(v2.ui.get_status().is_empty(), "locked banner must not repeat in footer");
        assert!(v2.w.submit_server("Up 0", &v2.ui).is_err());

        // 3. Create conflict: banner not duplicated in status.
        let mut v3 = View::new(false, &[]);
        v3.command("Rules").unwrap();
        v3.run(Lane::List);
        v3.w.server_result(
            "a",
            Ok(json!({"capabilities": {"sieve": "fileinto"}, "rules": [{"id": "main", "enabled": true, "script": "keep;"}]})),
            &v3.ui,
        );
        v3.run(Lane::List);
        let i = v3.ui.get_rows().iter().position(|r| r.title.starts_with("Server rules")).unwrap();
        v3.w.pick(i, &v3.ui).unwrap();
        v3.command("New").unwrap();
        v3.w.fields[0].value = "main".into();
        v3.w.fields.iter_mut().find(|f| f.label.trim() == "Value").unwrap().value = "x".into();
        let _ = v3.w.submit_server("Save", &v3.ui).unwrap().unwrap();
        v3.w.server_result(
            "a",
            Ok(json!({"conflict": true, "capabilities": {"sieve": "fileinto"}, "rules": [{"id": "main", "enabled": true, "script": "keep;"}]})),
            &v3.ui,
        );
        assert!(!v3.ui.get_rule_conflict().is_empty());
        assert!(v3.ui.get_status().is_empty(), "create conflict must not repeat in footer");
    }
    #[test]
    fn r7_test_results_clear_on_edit_and_ignore_stale_revisions() {
        let mut v = completion_editor(r#"if header :is "Subject" "old" { keep; }"#);
        let req1 = v.w.submit_server("Test rule", &v.ui).unwrap().unwrap();
        let rev1 = req1["revision"].as_u64().expect("Test rule must carry revision");
        v.w.server_result(
            "a",
            Ok(json!({"preview": ["Match 1"], "total": 10, "revision": rev1})),
            &v.ui,
        );
        assert!(v.ui.get_rule_preview_open(), "matching revision preview should display");
        // Edit a field -> preview must clear immediately and bump revision.
        let val_idx = v.w.fields.iter().position(|f| f.value == "old").unwrap();
        v.w.edit_field(val_idx, "new".into(), &v.ui);
        let rev2 = v.w.rule_edited(val_idx as i32, &v.ui).unwrap();
        assert!(rev2 > rev1);
        assert!(!v.ui.get_rule_preview_open(), "editing must clear stale preview results");
        // Late response for rev1 must be ignored.
        v.w.server_result(
            "a",
            Ok(json!({"preview": ["Stale match"], "total": 10, "revision": rev1})),
            &v.ui,
        );
        assert!(!v.ui.get_rule_preview_open(), "stale preview revision must be ignored");
        // Response for rev2 displays normally.
        v.w.server_result(
            "a",
            Ok(json!({"preview": ["Fresh match"], "total": 10, "revision": rev2})),
            &v.ui,
        );
        assert!(v.ui.get_rule_preview_open());
        assert_eq!(v.ui.get_rule_preview_items().row_count(), 1);
    }
    #[test]
    fn r7_arabic_match_count_uses_localized_phrase_not_reversed_slash() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        let mut v = completion_localized_editor(r#"if header :is "Subject" "old" { keep; }"#, true);
        let titles: Vec<String> = (1..=15).map(|i| format!("رسالة #{i}")).collect();
        v.w.server_result(
            "a",
            Ok(json!({"preview": titles, "total": 20, "serverOnly": 0})),
            &v.ui,
        );
        let summary = v.ui.get_rule_preview_summary().to_string();
        assert_eq!(summary, "تطابقت 15 رسالة من أصل 20");
        assert!(!summary.contains('/'), "Arabic match count must not use reversible slash: {summary}");
    }
    #[test]
    fn r7_inline_errors_target_exact_operand_or_heading_and_reset_local_index() {
        // 1. Ambiguous multi-operand error on line 1 must highlight the command heading, not blindly the first operand.
        let mut v = completion_editor(r#"if header :is "Subject" "old" { keep; }"#);
        let hdr_idx = v.w.fields.iter().position(|f| f.value == "Subject").unwrap();
        let val_idx = v.w.fields.iter().position(|f| f.value == "old").unwrap();
        let hdr_heading = (0..=hdr_idx).rev().find(|&k| v.w.fields[k].heading).unwrap();
        v.w.server_result("a", Err(r#"NO "line 1: Invalid test""#.into()), &v.ui);
        assert_eq!(
            v.ui.get_rule_error_index() as usize,
            hdr_heading,
            "ambiguous line error must highlight command heading ({hdr_heading}), not arbitrary operand"
        );
        // 2. Error naming a specific operand ("old") or column targets that exact operand.
        v.w.server_result("a", Err(r#"NO "line 1: Invalid pattern \"old\"""#.into()), &v.ui);
        assert_eq!(
            v.ui.get_rule_error_index() as usize,
            val_idx,
            "error quoting 'old' must target Value operand ({val_idx})"
        );
        // 3. Local validation error on field B must NOT inherit the index of a previously edited valid field A.
        let mut v2 = View::new(false, &[]);
        v2.command("Rules").unwrap();
        v2.run(Lane::List);
        v2.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "vacation", "singleActive": true, "checkScript": true},
                "rules": [{"id": "main", "enabled": true, "script": r#"require "vacation"; vacation :days 7 "Away";"#, "structured": true}]
            })),
            &v2.ui,
        );
        v2.run(Lane::List);
        let row = v2.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v2.w.pick(row, &v2.ui).unwrap();
        v2.command("Edit").unwrap();
        let num_idx = v2.w.fields.iter().position(|f| f.value == "7").unwrap();
        let msg_idx = v2.w.fields.iter().position(|f| f.value == "Away").unwrap();
        v2.w.edit_field(num_idx, "notanumber".into(), &v2.ui);
        // Now edit the valid Message field last so msg_idx is the last-edited field.
        v2.w.edit_field(msg_idx, "Still away".into(), &v2.ui);
        let rev = v2.w.rule_edited(msg_idx as i32, &v2.ui).unwrap();
        assert_eq!(v2.ui.get_rule_error_index(), -1, "valid edit must not leave stale error index");
        let _ = v2.w.rule_check(rev, &v2.ui);
        assert_eq!(
            v2.ui.get_rule_error_index() as usize,
            num_idx,
            "local validation error must point at invalid number field ({num_idx}), not last edited ({msg_idx})"
        );
    }
    #[test]
    fn r7_preview_describes_sample_and_separates_no_match_from_undecidable() {
        for rtl in [false, true] {
            let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                crate::i18n::Lang::Ar
            } else {
                crate::i18n::Lang::En
            });
            let mut v = completion_localized_editor(r#"if header :is "Subject" "old" { keep; }"#, rtl);
            // Case A: 50 recent messages checked, all 50 undecidable (can't tell here).
            v.w.server_result(
                "a",
                Ok(json!({"preview": [], "total": 50, "serverOnly": 50, "needsBody": 0})),
                &v.ui,
            );
            let note_u = v.ui.get_rule_preview_note().to_string();
            let empty_u = v.ui.get_rule_preview_empty().to_string();
            assert!(note_u.contains("50"), "rtl={rtl} note must describe 50-message sample: {note_u}");
            assert!(!note_u.to_lowercase().contains("will be checked on the server"));
            // Case B: 50 recent messages checked, 0 undecidable, 0 matched (definite non-match).
            v.w.server_result(
                "a",
                Ok(json!({"preview": [], "total": 50, "serverOnly": 0, "needsBody": 0})),
                &v.ui,
            );
            let empty_m = v.ui.get_rule_preview_empty().to_string();
            assert_ne!(
                empty_u, empty_m,
                "rtl={rtl} undecidable empty state and definite non-match must be distinct"
            );
            assert!(!empty_m.contains("in this inbox"), "must not claim entire inbox was checked: {empty_m}");
        }
    }
    #[test]
    fn r7_screen_reader_default_action_uses_unified_activate_handler() {
        let widgets = include_str!("ui/widgets.slint");
        assert!(
            widgets.contains("accessible-action-default => { root.activate(true); }"),
            "screen-reader default action must call unified activate()"
        );
        assert!(
            widgets.contains("clicked => { root.activate(true); }"),
            "pointer click must call unified activate()"
        );
        assert!(
            widgets.contains("root.activate(false);"),
            "keyboard activation must call unified activate()"
        );
    }
    #[test]
    fn r7_confirmation_dialog_uses_wrapping_form_message_without_54px_clip() {
        let slint = include_str!("ui/desktop.slint");
        let msg_line = slint
            .lines()
            .find(|l| l.contains("if root.form-message!=\"\":"))
            .expect("form-message element missing in desktop.slint");
        assert!(msg_line.contains("wrap:word-wrap"), "form-message must wrap: {msg_line}");
        assert!(
            !msg_line.contains("max-height: 54px") && !msg_line.contains("overflow: elide"),
            "form-message must not be capped at 54px with ellipsis: {msg_line}"
        );
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let long_a = "very_long_roundcube_production_filter_script_name_2026";
        let long_b = "another_very_long_custom_department_rule_script_name_2026";
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [
                    {"id": long_a, "enabled": true, "script": "keep;", "structured": true},
                    {"id": long_b, "enabled": false, "script": "stop;", "structured": true}
                ]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == long_b).unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Toggle").unwrap();
        assert!(
            v.ui.get_form_message().contains(long_a) && v.ui.get_form_message().contains(long_b),
            "confirmation message must show both script names in form-message: {}",
            v.ui.get_form_message()
        );
        assert!(
            v.ui.get_status().is_empty(),
            "confirmation message must not live in the 54px footer status: {}",
            v.ui.get_status()
        );
        assert!(
            v.ui.get_form_height() >= 170.0 && v.ui.get_form_height() <= 420.0,
            "confirmation dialog height should size cleanly to content: {}",
            v.ui.get_form_height()
        );
    }
    #[test]
    fn r7_arabic_rule_summary_translates_operators_and_headers_keeps_user_values() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [{"id": "extra", "enabled": false, "script": r#"if header :is "Subject" "extra" { keep; }"#, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "extra").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        let body = v.ui.get_body().to_string();
        assert!(!body.contains(":is"), "raw Sieve operator leaked in Arabic summary: {body}");
        assert!(!body.contains("Subject"), "untranslated header name leaked in Arabic summary: {body}");
        assert!(body.contains("يساوي") && body.contains("الموضوع"), "missing Arabic operator/header: {body}");
        assert!(body.contains("extra"), "user match value must be preserved verbatim: {body}");
    }
    #[test]
    fn r7_new_with_unparseable_active_script_explains_inactive() {
        for rtl in [false, true] {
            let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                crate::i18n::Lang::Ar
            } else {
                crate::i18n::Lang::En
            });
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            v.command("Rules").unwrap();
            v.run(Lane::List);
            v.w.server_result(
                "a",
                Ok(json!({
                    "capabilities": {"sieve": "fileinto", "singleActive": true},
                    "rules": [{"id": "broken", "enabled": true, "script": "if {{{ broken syntax", "structured": false}]
                })),
                &v.ui,
            );
            v.run(Lane::List);
            let hdr = v.ui.get_rows().iter().position(|r| r.title.starts_with("Server rules") || r.title.starts_with("قواعد الخادم")).unwrap();
            v.w.pick(hdr, &v.ui).unwrap();
            v.command("New").unwrap();
            let msg = v.ui.get_form_message().to_string();
            if rtl {
                assert!(msg.contains("غير نشط"), "missing Arabic inactive notice: {msg}");
            } else {
                assert!(
                    msg.contains("This script is inactive and won't run until you activate it."),
                    "missing EN inactive notice: {msg}"
                );
            }
        }
    }
    #[test]
    fn r7_rate_limited_live_check_returns_retry_delay_and_main_rearms_timer() {
        let main_rs = include_str!("main.rs");
        assert!(
            main_rs.contains("LiveCheck::RetryAfter") && main_rs.contains("schedule_rule_check"),
            "main.rs must re-arm rule_timer on LiveCheck::RetryAfter"
        );
        let src = r#"if header :is "Subject" "old" { keep; }"#;
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true, "checkScript": true},
                "rules": [{"id": "main", "enabled": true, "script": src, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Edit").unwrap();
        let val_idx = v.w.fields.iter().position(|f| f.value == "old").unwrap();
        v.w.edit_field(val_idx, "first".into(), &v.ui);
        let rev1 = v.w.rule_edited(val_idx as i32, &v.ui).unwrap();
        assert!(matches!(v.w.rule_check_step(rev1, &v.ui), LiveCheck::Request(_)));
        v.w.edit_field(val_idx, "second".into(), &v.ui);
        let rev2 = v.w.rule_edited(val_idx as i32, &v.ui).unwrap();
        match v.w.rule_check_step(rev2, &v.ui) {
            LiveCheck::RetryAfter(wait) => {
                assert!(wait.as_millis() >= 250, "retry delay should reflect remaining cooldown: {wait:?}");
            }
            _ => panic!("rate-limited live check must return LiveCheck::RetryAfter"),
        }
    }
    #[test]
    fn r8_partial_delete_failed_reload_and_err_timeout_clear_cache_and_warn() {
        // Part A: deactivatedButDeleteFailed with reloadFailed: true and no rules clears cache,
        // records persistent warning, and opens recovery dialog offering Refresh.
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [{"id": "main", "enabled": true, "script": "keep;", "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Delete").unwrap();
        let _ = v.w.submit_server("Turn off and delete", &v.ui).unwrap().unwrap();
        v.w.server_result(
            "a",
            Ok(json!({
                "deactivatedButDeleteFailed": true,
                "deactivatedId": "main",
                "deleteError": r#"NO "Delete denied""#,
                "reloadFailed": true,
                "reloadError": "connection dropped",
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "conflict": false
            })),
            &v.ui,
        );
        v.run(Lane::List);
        assert!(!v.ui.get_form().is_empty(), "failed reload partial delete must open recovery warning");
        let msg = v.ui.get_form_message().to_string();
        assert!(
            msg.contains("main") && msg.to_lowercase().contains("confirmed"),
            "warning must name script and state server state couldn't be confirmed: {msg}"
        );
        let actions: Vec<String> = v.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
        assert!(actions.iter().any(|a| a == "Refresh"), "must offer Refresh recovery: {actions:?}");
        assert!(!actions.iter().any(|a| a == "Turn back on"), "must not offer Turn back on when unconfirmed");
        assert!(
            v.ui.get_status_details().contains("Delete denied")
                && v.ui.get_status_details().contains("connection dropped"),
            "Details must carry both delete and reload errors: {}",
            v.ui.get_status_details()
        );
        let refresh_req = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
        assert_eq!(refresh_req["change"]["kind"], "list");
        // Dismiss the recovery dialog so Lane::List presents the refreshed Rules list.
        v.w.submit("Cancel", &v.ui).unwrap();
        v.run(Lane::List);
        assert!(
            !v.ui.get_rows().iter().any(|r| r.title == "main"),
            "account rule cache must be cleared after failed reload"
        );

        // Part B: Err timeout on toggle(enabled: false) clears cache, persists warning, and offers recovery.
        let mut v2 = View::new(false, &[]);
        v2.command("Rules").unwrap();
        v2.run(Lane::List);
        v2.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [{"id": "main", "enabled": true, "script": "keep;", "structured": true}]
            })),
            &v2.ui,
        );
        v2.run(Lane::List);
        let idx2 = v2.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v2.w.pick(idx2, &v2.ui).unwrap();
        v2.command("Toggle").unwrap();
        let _ = v2.w.submit_server("Turn off", &v2.ui).unwrap().unwrap();
        v2.w.server_result("a", Err("ManageSieve operation timed out".into()), &v2.ui);
        assert!(!v2.ui.get_form().is_empty(), "timed-out deactivation must warn user");
        let actions2: Vec<String> = v2.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
        assert!(actions2.iter().any(|a| a == "Refresh"), "must offer Refresh: {actions2:?}");
        v2.w.submit("Cancel", &v2.ui).unwrap();
        v2.run(Lane::List);
        assert!(
            !v2.ui.get_rows().iter().any(|r| r.title == "main"),
            "cache must be cleared after timed-out set_enabled(false)"
        );
    }
    #[test]
    fn r8_cancel_or_escape_during_destructive_op_preserves_warning_and_locks_dismiss() {
        use i_slint_backend_testing::ElementHandle;
        use slint::{
            ComponentHandle,
            platform::{Key, PointerEventButton, WindowEvent, update_timers_and_animations},
        };
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [{"id": "main", "enabled": true, "script": "keep;", "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Delete").unwrap();
        let _ = v.w.submit_server("Turn off and delete", &v.ui).unwrap().unwrap();

        let submits = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let submits_cb = submits.clone();
        v.ui.on_submit(move |a| submits_cb.borrow_mut().push(a.to_string()));
        v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
        v.ui.show().unwrap();
        v.ui.set_busy(true);
        v.ui.set_form_lock_dismiss(true);
        update_timers_and_animations();

        // Real widget accessibility + pointer click + default action + real Escape key while locked.
        let cancel_btn = ElementHandle::find_by_accessible_label(&v.ui, "Cancel")
            .next()
            .expect("Cancel button must exist in confirmation dialog");
        assert_eq!(
            cancel_btn.accessible_enabled(),
            Some(false),
            "Cancel button must expose disabled accessibility state while destructive op runs"
        );
        cancel_btn.mock_single_click(PointerEventButton::Left);
        cancel_btn.invoke_accessible_default_action();
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Escape.into() });
        update_timers_and_animations();
        assert!(
            submits.borrow().is_empty(),
            "neither Cancel click/a11y nor Escape may submit while dismiss-locked: {:?}",
            submits.borrow()
        );
        assert!(
            !v.ui.get_form().is_empty(),
            "dialog must stay open while destructive op runs"
        );
        let _ = v.w.submit("Cancel", &v.ui).unwrap();
        assert!(!v.ui.get_form().is_empty(), "backend Cancel must also be blocked while locked");

        // Once unlocked, Cancel re-enables and real Escape triggers Cancel.
        v.ui.set_busy(false);
        v.ui.set_form_lock_dismiss(false);
        update_timers_and_animations();
        let cancel_unlocked = ElementHandle::find_by_accessible_label(&v.ui, "Cancel")
            .next()
            .expect("Cancel button must remain present");
        assert_eq!(cancel_unlocked.accessible_enabled(), Some(true));
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Escape.into() });
        update_timers_and_animations();
        assert_eq!(
            submits.borrow().as_slice(),
            ["Cancel"],
            "real Escape key must trigger Cancel once unlocked"
        );
        v.ui.hide().unwrap();

        // Even if the dialog was closed (same_context = false), the arriving partial-delete result
        // must STILL open the warning dialog and persist the account-level filtering-off notice.
        v.w.close_form(&v.ui);
        assert!(v.ui.get_form().is_empty());
        let op = ServerRuleOp {
            kind: "deactivate-and-delete".into(),
            enabled: None,
            id: "main".into(),
            label: "main".into(),
            single_active: true,
            background: false,
            token: None,
            ..Default::default()
        };
        v.w.finish_server_rule(
            "a",
            Some(&op),
            false,
            Ok(json!({
                "deactivatedButDeleteFailed": true,
                "deactivatedId": "main",
                "deleteError": r#"NO "Delete denied""#,
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [{"id": "main", "enabled": false, "script": "keep;", "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        assert!(
            !v.ui.get_form().is_empty(),
            "partial delete warning must still surface even when dialog closed (same_context=false)"
        );
        // Dismiss the recovery dialog and verify the persistent account-level warning remains in Rules.
        v.w.submit("Cancel", &v.ui).unwrap();
        v.run(Lane::List);
        let hdr = v
            .ui
            .get_rows()
            .iter()
            .find(|r| r.title.starts_with("Server rules"))
            .unwrap();
        assert!(
            hdr.subtitle.to_lowercase().contains("filtering is off"),
            "persistent account-level status line must warn filtering is off: {}",
            hdr.subtitle
        );
    }
    #[test]
    fn r8_outlook_empty_whitespace_or_semicolon_condition_blocked_while_removed_allowed() {
        let mut v = View::new(false, &[]);
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"reorder": true},
                "rules": [{
                    "id": "r1",
                    "displayName": "Invoices",
                    "isEnabled": true,
                    "sequence": 1,
                    "conditions": {"subjectContains": ["old"]},
                    "actions": {"markAsRead": true}
                }]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "Invoices").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Edit").unwrap();
        let subj_idx = v.w.fields.iter().position(|f| f.value == "old").unwrap();
        // Set subjectContains to whitespace + semicolons only -> must NOT save as [].
        v.w.edit_field(subj_idx, "   ; ;  ".into(), &v.ui);
        let err = v
            .w
            .submit_server("Save", &v.ui)
            .expect_err("whitespace/semicolon Outlook condition must be rejected on Save");
        assert!(err.to_string().contains("Enter a value"), "unexpected error: {err}");
        assert_eq!(
            v.ui.get_rule_error_index() as usize,
            subj_idx,
            "incomplete Outlook condition field must be highlighted inline"
        );
        // Explicitly removing the condition via Remove must still allow Save cleanly.
        assert!(v.w.submit_server(&format!("Remove {subj_idx}"), &v.ui).unwrap().is_none());
        let saved = v
            .w
            .submit_server("Save", &v.ui)
            .expect("explicitly removed Outlook condition must save cleanly")
            .unwrap();
        assert_eq!(saved["change"]["patch"]["conditions"]["subjectContains"], json!([]));
    }
    #[test]
    fn r8_empty_sieve_check_ignores_existing_and_string_environment_hasflag() {
        let script = concat!(
            "require [\"variables\",\"environment\",\"imap4flags\"];\n",
            "if string :is \"${x}\" \"\" { keep; }\n",
            "if environment :is \"name\" \"\" { keep; }\n",
            "if hasflag :is \"\" { keep; }\n",
            "if header :is \"Subject\" \"\" { keep; }\n",
            "if header :is \"From\" \"old@example.test\" { keep; }\n",
        );
        let mut v = completion_editor(script);
        // Edit an unrelated field ("old@example.test" -> "new@example.test") -> must save cleanly!
        let from_idx = v
            .w
            .fields
            .iter()
            .position(|f| f.value == "old@example.test")
            .unwrap();
        v.w.edit_field(from_idx, "new@example.test".into(), &v.ui);
        let saved = v
            .w
            .submit_server("Save", &v.ui)
            .expect("editing an unrelated field must not be blocked by pre-existing empty values or string/environment/hasflag")
            .unwrap();
        assert!(saved["change"]["patch"]["script"]
            .as_str()
            .unwrap()
            .contains("new@example.test"));

        // Clearing a previously non-empty header value to "" IS edited and must still be blocked.
        let mut v2 = completion_editor(script);
        let from_idx2 = v2
            .w
            .fields
            .iter()
            .position(|f| f.value == "old@example.test")
            .unwrap();
        v2.w.edit_field(from_idx2, "".into(), &v2.ui);
        assert!(
            v2.w.submit_server("Save", &v2.ui).is_err(),
            "newly emptied header value must still be flagged"
        );
    }
    #[test]
    fn r8_locked_conflict_disables_inputs_pickers_combos_and_blocks_edits() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        use slint::{
            ComponentHandle,
            platform::{Key, PointerEventButton, WindowEvent, update_timers_and_animations},
        };
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let script = "keep;\nstop;\nif header :is \"Subject\" \"old\" { keep; }\n";
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [{"id": "main", "enabled": true, "script": script, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let rule_row = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v.w.pick(rule_row, &v.ui).unwrap();
        v.command("Edit").unwrap();
        let val_idx = v.w.fields.iter().position(|f| f.value == "old").unwrap();
        let hdr_idx = v.w.fields.iter().position(|f| f.value == "Subject").unwrap();
        let match_idx = v
            .w
            .fields
            .iter()
            .position(|f| {
                f.choices.row_count() > 0
                    && !f.editable_choices
                    && f.label.trim() == "Match type"
            })
            .unwrap();
        let val_label = v.w.fields[val_idx].label.to_string();
        let hdr_label = v.w.fields[hdr_idx].label.to_string();
        let match_label = v.w.fields[match_idx].label.to_string();

        v.w.edit_field(val_idx, "mine".into(), &v.ui);
        v.ui.get_fields().set_row_data(val_idx, v.w.fields[val_idx].clone());
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        v.w.server_result(
            "a",
            Ok(json!({
                "conflict": true,
                "capabilities": {"sieve": "fileinto"},
                "rules": [{
                    "id": "main",
                    "enabled": true,
                    "script": "keep;\nstop;\nif header :is \"Subject\" \"theirs\" { keep; }\n"
                }]
            })),
            &v.ui,
        );
        assert!(v.ui.get_rule_conflict_active());
        assert_eq!(v.ui.get_rule_picker_open_index(), -1);

        let changes = std::rc::Rc::new(std::cell::Cell::new(0usize));
        let changes_cb = changes.clone();
        v.ui.on_change_field(move |_, _| changes_cb.set(changes_cb.get() + 1));
        let submits = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let submits_cb = submits.clone();
        v.ui.on_submit(move |a| submits_cb.borrow_mut().push(a.to_string()));

        v.ui.set_form_height(840.0);
        v.ui.window().set_size(slint::PhysicalSize::new(1100, 1000));
        v.ui.show().unwrap();
        update_timers_and_animations();

        // 1. LineEdit: disabled a11y, read-only (blocks typing), yet allows selection + copy.
        let val_el = ElementHandle::find_by_accessible_label(&v.ui, &val_label)
            .find(|e| e.accessible_value().as_deref() == Some("mine"))
            .expect("value LineEdit must exist");
        assert_eq!(val_el.accessible_enabled(), Some(false));
        assert_eq!(val_el.accessible_read_only(), Some(true));
        val_el.mock_single_click(PointerEventButton::Left);
        update_timers_and_animations();
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "Z".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "Z".into() });
        update_timers_and_animations();
        assert_eq!(changes.get(), 0, "typing into read-only LineEdit during conflict must not emit change-field");
        assert_eq!(val_el.accessible_value().as_deref(), Some("mine"));

        // Real Select-All + Copy on the read-only LineEdit must populate clipboard.
        TEST_CLIPBOARD.with(|c| c.borrow_mut().clear());
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "a".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "a".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "c".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "c".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
        update_timers_and_animations();
        let copied = TEST_CLIPBOARD.with(|c| c.borrow().clone());
        assert_eq!(copied, "mine", "read-only conflict LineEdit must still allow select-all + copy");

        // 2. HeaderPicker input (read-only + disabled a11y + copyable) & dropdown button (disabled).
        let hdr_el = ElementHandle::find_by_accessible_label(&v.ui, &hdr_label)
            .find(|e| e.accessible_value().as_deref() == Some("Subject"))
            .expect("HeaderPicker LineEdit must exist");
        assert_eq!(hdr_el.accessible_enabled(), Some(false));
        assert_eq!(hdr_el.accessible_read_only(), Some(true));
        let picker_btn = ElementHandle::find_by_accessible_label(&v.ui, "Choose a header")
            .next()
            .expect("HeaderPicker dropdown button must exist");
        assert_eq!(picker_btn.accessible_enabled(), Some(false));
        picker_btn.mock_single_click(PointerEventButton::Left);
        picker_btn.invoke_accessible_default_action();
        update_timers_and_animations();
        assert_eq!(
            v.ui.get_rule_picker_open_index(),
            -1,
            "HeaderPicker dropdown must not open while conflict-locked"
        );

        // 3. ComboBox (Match) exposes disabled accessibility state.
        let combo_el = ElementHandle::find_by_accessible_label(&v.ui, &match_label)
            .find(|e| e.accessible_role() == Some(AccessibleRole::Combobox))
            .expect("Match ComboBox must exist");
        assert_eq!(combo_el.accessible_enabled(), Some(false));

        // 4. RuleGrip and Remove buttons expose disabled a11y and ignore pointer/key/default events.
        let grip = ElementHandle::find_by_accessible_label(
            &v.ui,
            "Drag to reorder or use the arrow keys",
        )
        .next()
        .expect("RuleGrip must exist for 2-rule script");
        assert_eq!(grip.accessible_enabled(), Some(false));
        grip.mock_single_click(PointerEventButton::Left);
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::DownArrow.into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::DownArrow.into() });
        let rem = ElementHandle::find_by_accessible_label(&v.ui, "Remove")
            .next()
            .expect("Remove button must exist");
        assert_eq!(rem.accessible_enabled(), Some(false));
        rem.mock_single_click(PointerEventButton::Left);
        rem.invoke_accessible_default_action();
        update_timers_and_animations();
        assert!(
            submits.borrow().is_empty(),
            "locked reorder/remove controls must not submit actions: {:?}",
            submits.borrow()
        );
        v.ui.hide().unwrap();

        // 5. Backend guard rejects edits while conflict-locked.
        v.w.edit_field(val_idx, "tampered".into(), &v.ui);
        assert_eq!(v.w.fields[val_idx].value.as_str(), "mine");
        assert!(v.w.rule_edited(val_idx as i32, &v.ui).is_none());
    }
    #[test]
    fn r8_recovery_dialog_matches_refreshed_state_and_omits_restore_when_gone() {
        // Case 1: Refreshed state shows another script ("other_active") is now active.
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "deactivatedButDeleteFailed": true,
                "deactivatedId": "main",
                "deleteError": r#"NO "Delete denied""#,
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [
                    {"id": "main", "enabled": false, "script": "keep;", "structured": true},
                    {"id": "other_active", "enabled": true, "script": "stop;", "structured": true}
                ]
            })),
            &v.ui,
        );
        let msg = v.ui.get_form_message().to_string();
        assert!(msg.contains("other_active"), "must name replacement active script: {msg}");
        assert!(
            !msg.to_lowercase().contains("no server rules"),
            "must not claim filtering is off when another script is active: {msg}"
        );
        let actions: Vec<String> = v.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
        assert!(!actions.iter().any(|a| a == "Turn back on"), "must not offer restore when another script is active: {actions:?}");

        // Case 2: Refreshed state shows original script is GONE and no script is active.
        let mut v2 = View::new(false, &[]);
        v2.command("Rules").unwrap();
        v2.run(Lane::List);
        v2.w.server_result(
            "a",
            Ok(json!({
                "deactivatedButDeleteFailed": true,
                "deactivatedId": "main",
                "deleteError": r#"NO "Delete error""#,
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": []
            })),
            &v2.ui,
        );
        let msg2 = v2.ui.get_form_message().to_string();
        assert!(
            msg2.to_lowercase().contains("no longer on the server")
                && msg2.to_lowercase().contains("no server rules"),
            "must report original gone and filtering off: {msg2}"
        );
        let actions2: Vec<String> = v2.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
        assert!(
            !actions2.iter().any(|a| a == "Turn back on"),
            "must NOT offer Turn back on when original script is gone: {actions2:?}"
        );
    }
    #[test]
    fn r8_preview_describes_local_sample_splits_unsupported_and_never_zero_of_n() {
        // Evaluator distinguishes unsupported rule from unavailable data.
        let mut ev_unsup = crate::server_rules::Evaluator::prepare(&json!({
            "script": r#"if header :mime :is "Subject" "x" { keep; }"#
        }))
        .unwrap();
        assert_eq!(
            ev_unsup.outcome(&json!({"ruleHeaders":[["Subject","x"]]})),
            Err("unsupported"),
            "unknown :mime tag must report unsupported"
        );
        let mut ev_unavail = crate::server_rules::Evaluator::prepare(&json!({
            "script": r#"if header :is "X-Custom" "x" { keep; }"#
        }))
        .unwrap();
        assert_eq!(
            ev_unavail.outcome(&json!({})),
            Err("server"),
            "missing headers must report server/data-unavailable"
        );

        // UI summary never says "Matched 0 of 50" when nothing could be evaluated, says local sample,
        // and reports unsupported rule separately from unavailable data in EN and AR.
        for rtl in [false, true] {
            let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                crate::i18n::Lang::Ar
            } else {
                crate::i18n::Lang::En
            });
            let mut v = completion_localized_editor(r#"if header :is "Subject" "old" { keep; }"#, rtl);
            // All 50 unsupported:
            v.w.server_result(
                "a",
                Ok(json!({"preview": [], "total": 50, "serverOnly": 0, "unsupported": 50, "needsBody": 0})),
                &v.ui,
            );
            let sum_u = v.ui.get_rule_preview_summary().to_string();
            let note_u = v.ui.get_rule_preview_note().to_string();
            assert!(!sum_u.contains("0 of 50") && !sum_u.contains("0 من أصل 50"), "rtl={rtl} must not show 0 of 50: {sum_u}");
            // All 50 data-unavailable:
            v.w.server_result(
                "a",
                Ok(json!({"preview": [], "total": 50, "serverOnly": 50, "unsupported": 0, "needsBody": 0})),
                &v.ui,
            );
            let sum_d = v.ui.get_rule_preview_summary().to_string();
            let note_d = v.ui.get_rule_preview_note().to_string();
            assert!(!sum_d.contains("0 of 50") && !sum_d.contains("0 من أصل 50"), "rtl={rtl} must not show 0 of 50: {sum_d}");
            assert_ne!(sum_u, sum_d, "rtl={rtl} unsupported rule vs data unavailable summaries must be distinct");
            assert_ne!(note_u, note_d, "rtl={rtl} unsupported rule vs data unavailable notes must be distinct");
            if !rtl {
                assert!(note_d.to_lowercase().contains("local sample"), "EN note must say local sample: {note_d}");
                assert!(note_u.to_lowercase().contains("unsupported"), "EN unsupported note must say unsupported: {note_u}");
                assert!(note_d.to_lowercase().contains("unavailable"), "EN data-unavailable note must say unavailable: {note_d}");
            } else {
                assert!(note_d.contains("عيّنة محلية"), "AR note must say local sample: {note_d}");
                assert!(note_u.contains("غير مدعومة"), "AR unsupported note must say unsupported: {note_u}");
            }
        }
    }
    #[test]
    fn r8_details_grows_recovery_dialog_without_collapsing_message() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        use slint::{
            ComponentHandle,
            platform::{PointerEventButton, update_timers_and_animations},
        };
        for rtl in [false, true] {
            let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                crate::i18n::Lang::Ar
            } else {
                crate::i18n::Lang::En
            });
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            v.command("Rules").unwrap();
            v.run(Lane::List);
            v.w.server_result(
                "a",
                Ok(json!({
                    "deactivatedButDeleteFailed": true,
                    "deactivatedId": "main",
                    "deleteError": r#"NO "Delete denied by server""#,
                    "capabilities": {"sieve": "fileinto", "singleActive": true},
                    "rules": [{"id": "main", "enabled": false, "script": "keep;", "structured": true}]
                })),
                &v.ui,
            );
            // Render at minimum supported window size (870x510) in both LTR and RTL.
            v.ui.window().set_size(slint::PhysicalSize::new(870, 510));
            v.ui.show().unwrap();
            update_timers_and_animations();

            let card_closed = ElementHandle::find_by_element_id(&v.ui, "Desktop::formcard")
                .next()
                .expect("dialog card must be rendered");
            let msg_closed = ElementHandle::find_by_element_id(&v.ui, "Desktop::formmsg")
                .next()
                .expect("recovery message must be rendered");
            assert_eq!(
                msg_closed.accessible_label().as_deref(),
                Some(v.ui.get_form_message().as_str()),
                "rtl={rtl} recovery message must be exposed to accessibility"
            );
            assert!(
                card_closed.size().height >= 190.0
                    && card_closed.absolute_position().y + card_closed.size().height <= 510.5,
                "rtl={rtl} closed card out of 510px bounds: pos={:?} size={:?}",
                card_closed.absolute_position(),
                card_closed.size()
            );
            assert!(
                msg_closed.size().height >= 14.0,
                "rtl={rtl} recovery message collapsed before expanding Details: {:?}",
                msg_closed.size()
            );
            let card_h_before = card_closed.size().height;
            let msg_h_before = msg_closed.size().height;

            // Click the real Details button (not direct property mutation).
            let details_lbl = crate::i18n::tr_str("Details");
            let details_btn = ElementHandle::find_by_accessible_label(&v.ui, &details_lbl)
                .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
                .unwrap_or_else(|| panic!("rtl={rtl} missing Details button ({details_lbl})"));
            details_btn.mock_single_click(PointerEventButton::Left);
            update_timers_and_animations();
            assert!(v.ui.get_status_details_open(), "rtl={rtl} clicking Details must expand details");

            let card_open = ElementHandle::find_by_element_id(&v.ui, "Desktop::formcard")
                .next()
                .unwrap();
            let msg_open = ElementHandle::find_by_element_id(&v.ui, "Desktop::formmsg")
                .next()
                .unwrap();
            let details_box = ElementHandle::find_by_element_id(&v.ui, "Desktop::formdetails")
                .next()
                .expect("expanded Details TextEdit must be rendered");
            let card_top = card_open.absolute_position().y;
            let card_bottom = card_top + card_open.size().height;
            let card_left = card_open.absolute_position().x;
            let card_right = card_left + card_open.size().width;

            assert!(
                card_open.size().height > card_h_before + 40.0,
                "rtl={rtl} dialog must grow when Details opens: before={card_h_before} after={}",
                card_open.size().height
            );
            assert!(
                card_bottom <= 510.5,
                "rtl={rtl} expanded dialog must stay within 510px min window height: bottom={card_bottom}"
            );
            assert!(
                msg_open.size().height >= msg_h_before - 0.5 && msg_open.size().height >= 14.0,
                "rtl={rtl} recovery message must not collapse when Details opens: before={msg_h_before} after={}",
                msg_open.size().height
            );
            assert!(
                details_box.size().height >= 70.0
                    && details_box.absolute_position().y
                        >= msg_open.absolute_position().y + msg_open.size().height - 0.5,
                "rtl={rtl} Details box must render cleanly below message without clipping: msg={:?}/{:?} details={:?}/{:?}",
                msg_open.absolute_position(),
                msg_open.size(),
                details_box.absolute_position(),
                details_box.size()
            );

            // Both action buttons must stay fully inside the dialog bounds and below Details.
            for action in ["Cancel", "Turn back on"] {
                let lbl = crate::i18n::tr_str(action);
                let btn = ElementHandle::find_by_accessible_label(&v.ui, &lbl)
                    .find(|e| e.accessible_role() == Some(AccessibleRole::Button))
                    .unwrap_or_else(|| panic!("rtl={rtl} missing button {lbl}"));
                let p = btn.absolute_position();
                let s = btn.size();
                assert!(
                    p.x >= card_left - 0.5
                        && p.x + s.width <= card_right + 0.5
                        && p.y >= details_box.absolute_position().y + details_box.size().height - 0.5
                        && p.y + s.height <= card_bottom + 0.5,
                    "rtl={rtl} button {action} clipped or overlapping: btn={p:?}/{s:?} card=({card_left}..{card_right}, {card_top}..{card_bottom}) details_bottom={}",
                    details_box.absolute_position().y + details_box.size().height
                );
            }
            v.ui.hide().unwrap();
        }
    }
    #[test]
    fn r8_live_validation_reschedules_after_busy_and_only_marks_checked_on_accept() {
        let src = r#"if header :is "Subject" "old" { keep; }"#;
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true, "checkScript": true},
                "rules": [{"id": "main", "enabled": true, "script": src, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Edit").unwrap();
        let val_idx = v.w.fields.iter().position(|f| f.value == "old").unwrap();
        v.w.edit_field(val_idx, "first".into(), &v.ui);
        let rev1 = v.w.rule_edited(val_idx as i32, &v.ui).unwrap();

        // 1. If busy when timer fires, rule_check_step must return RetryAfter and mark pending.
        v.ui.set_busy(true);
        assert!(
            matches!(v.w.rule_check_step(rev1, &v.ui), LiveCheck::RetryAfter(_)),
            "busy UI must trigger RetryAfter instead of silently skipping"
        );
        assert!(v.w.take_pending_live_check().is_some(), "busy retry must record pending live check");

        // 2. Once busy clears, request fires — but script is NOT marked checked until accepted.
        v.ui.set_busy(false);
        assert!(matches!(v.w.rule_check_step(rev1, &v.ui), LiveCheck::Request(_)));

        // 3. If result arrives while UI became busy again, rule_checked rejects it, requests retry,
        //    and does NOT mark the script as checked.
        v.ui.set_busy(true);
        let needs_retry = v.w.rule_checked(Some(rev1), Ok(json!({"checked": true})), &v.ui);
        assert!(needs_retry, "result dropped due to busy must request reschedule");
        assert!(v.w.take_pending_live_check().is_some());

        // 4. After busy clears, the same script is NOT skipped (it was never accepted) — wait/retry is returned.
        v.ui.set_busy(false);
        assert!(
            matches!(v.w.rule_check_step(rev1, &v.ui), LiveCheck::RetryAfter(_)),
            "unaccepted script must not be skipped as already checked"
        );

        // 5. Simulate an edit and accepted check: only after accept does the script skip re-checking.
        v.w.edit_field(val_idx, "second".into(), &v.ui);
        let rev2 = v.w.rule_edited(val_idx as i32, &v.ui).unwrap();
        // Reset rate-limit by testing accept directly on rev2 after busy clears:
        assert!(matches!(v.w.rule_check_step(rev2, &v.ui), LiveCheck::RetryAfter(_)));
        let _ = v.w.rule_checked(Some(rev2), Ok(json!({"checked": true})), &v.ui);
    }
    #[test]
    fn r8_pending_activate_only_cleared_by_matching_toggle_token() {
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [
                    {"id": "extra", "enabled": false, "script": "stop;", "structured": true}
                ]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "extra").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        let req = v.command("Toggle").unwrap().unwrap();
        let tok = req["token"].as_u64().expect("Toggle activation must carry a request token");

        // An unrelated successful `list` reply arrives first -> must NOT clear pending_activate!
        let list_op = ServerRuleOp {
            kind: "list".into(),
            enabled: None,
            id: String::new(),
            label: String::new(),
            single_active: true,
            background: false,
            token: None,
            ..Default::default()
        };
        v.w.finish_server_rule(
            "a",
            Some(&list_op),
            true,
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [
                    {"id": "extra", "enabled": false, "script": "stop;", "structured": true}
                ]
            })),
            &v.ui,
        );

        // Now the matching toggle conflict arrives with `tok` -> pending_activate must still be intact
        // and open the activation confirmation naming "z_other".
        let toggle_op = ServerRuleOp {
            kind: "toggle".into(),
            enabled: Some(true),
            id: "extra".into(),
            label: "extra".into(),
            single_active: true,
            background: false,
            token: Some(tok),
            ..Default::default()
        };
        v.w.finish_server_rule(
            "a",
            Some(&toggle_op),
            true,
            Ok(json!({
                "conflict": true,
                "token": tok,
                "opKind": "toggle",
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [
                    {"id": "extra", "enabled": false, "script": "stop;", "structured": true},
                    {"id": "z_other", "enabled": true, "script": "keep;", "structured": true}
                ]
            })),
            &v.ui,
        );
        assert!(
            !v.ui.get_form().is_empty() && v.ui.get_form_message().contains("z_other"),
            "matching toggle token conflict must still re-prompt naming z_other: {}",
            v.ui.get_form_message()
        );
    }
    #[test]
    fn r8_delete_confirmation_short_title_isolated_name_and_arabic_copy() {
        let script_name = "roundcube_very_long_production_filters_2026";
        for rtl in [false, true] {
            let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                crate::i18n::Lang::Ar
            } else {
                crate::i18n::Lang::En
            });
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            v.command("Rules").unwrap();
            v.run(Lane::List);
            v.w.server_result(
                "a",
                Ok(json!({
                    "capabilities": {"sieve": "fileinto", "singleActive": true},
                    "rules": [{"id": script_name, "enabled": true, "script": "keep;", "structured": true}]
                })),
                &v.ui,
            );
            v.run(Lane::List);
            let idx = v.ui.get_rows().iter().position(|r| r.title == script_name).unwrap();
            v.w.pick(idx, &v.ui).unwrap();
            v.command("Delete").unwrap();
            let title = v.ui.get_form_title().to_string();
            let body = v.ui.get_form_message().to_string();
            assert!(
                !title.contains(script_name),
                "rtl={rtl} delete dialog title must be short without full script name: {title}"
            );
            let isolated = format!("{}{script_name}{}", crate::bidi::FSI, crate::bidi::PDI);
            assert!(
                body.contains(&isolated),
                "rtl={rtl} delete body must contain bidi-isolated script name: {body:?}"
            );
            if rtl {
                assert!(
                    body.contains("سيؤدي حذف البرنامج النصي")
                        && body.contains("إلى إيقاف التصفية على الخادم حتى تفعّل برنامجًا آخر."),
                    "Arabic delete confirmation copy mismatch: {body}"
                );
                assert!(
                    !body.contains("جميع قواعد الخادم"),
                    "Arabic delete confirmation must avoid 'جميع قواعد الخادم': {body}"
                );
            } else {
                assert!(
                    body.contains("will turn off server filtering"),
                    "EN delete confirmation copy mismatch: {body}"
                );
            }
        }
    }
    #[test]
    fn r8_preview_plurals_en_and_ar() {
        // English singular/plural for sample size.
        {
            let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
            let mut v = completion_localized_editor(r#"if header :is "Subject" "old" { keep; }"#, false);
            v.w.server_result(
                "a",
                Ok(json!({"preview": ["One"], "total": 1, "serverOnly": 0})),
                &v.ui,
            );
            let note1 = v.ui.get_rule_preview_note().to_string();
            assert!(
                note1.contains("1 recent message.") && !note1.contains("1 recent messages"),
                "EN singular sample failed: {note1}"
            );
            v.w.server_result(
                "a",
                Ok(json!({"preview": ["One", "Two"], "total": 5, "serverOnly": 0})),
                &v.ui,
            );
            let note5 = v.ui.get_rule_preview_note().to_string();
            assert!(note5.contains("5 recent messages."), "EN plural sample failed: {note5}");
        }
        // Arabic plural forms for matched count (1, 2, 3, 15) and sample count (1, 2, 3).
        {
            let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
            let mut v = completion_localized_editor(r#"if header :is "Subject" "old" { keep; }"#, true);
            for (count, expected) in [
                (1usize, "تطابقت رسالة واحدة من أصل 20"),
                (2usize, "تطابقت رسالتان من أصل 20"),
                (3usize, "تطابقت 3 رسائل من أصل 20"),
                (15usize, "تطابقت 15 رسالة من أصل 20"),
            ] {
                let items: Vec<String> = (1..=count).map(|i| format!("رسالة {i}")).collect();
                v.w.server_result(
                    "a",
                    Ok(json!({"preview": items, "total": 20, "serverOnly": 0})),
                    &v.ui,
                );
                assert_eq!(
                    v.ui.get_rule_preview_summary().as_str(),
                    expected,
                    "Arabic plural mismatch for count={count}"
                );
            }
            v.w.server_result(
                "a",
                Ok(json!({"preview": ["واحدة"], "total": 1, "serverOnly": 0})),
                &v.ui,
            );
            assert!(
                v.ui.get_rule_preview_note().contains("رسالة حديثة واحدة"),
                "AR singular sample mismatch: {}",
                v.ui.get_rule_preview_note()
            );
        }
    }
    #[test]
    fn r9_outcome_unknown_clears_cache_persists_warning_and_reconciles_on_list() {
        use i_slint_backend_testing::ElementHandle;
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        let long_name = "very_long_production_sieve_script_name_for_team_routing_2026_v9";
        for rtl in [false, true] {
            let _lang = crate::i18n::test_support::ScopedLang::new(if rtl {
                crate::i18n::Lang::Ar
            } else {
                crate::i18n::Lang::En
            });
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            v.command("Rules").unwrap();
            v.run(Lane::List);
            v.w.server_result(
                "a",
                Ok(json!({
                    "capabilities": {"sieve": "fileinto", "singleActive": true},
                    "rules": [{"id": long_name, "enabled": true, "script": "keep;", "structured": true}]
                })),
                &v.ui,
            );
            v.run(Lane::List);
            // Provider returns typed outcomeUnknown: true (e.g. EOF / BYE / reset / post-write reload failure).
            v.w.server_result(
                "a",
                Ok(json!({
                    "outcomeUnknown": true,
                    "singleActive": true,
                    "deactivatedId": long_name,
                    "error": "Incomplete ManageSieve response",
                    "capabilities": {"sieve": "fileinto", "singleActive": true},
                    "conflict": false
                })),
                &v.ui,
            );
            assert!(!v.ui.get_form().is_empty(), "rtl={rtl} outcomeUnknown must open recovery dialog");
            let dialog_msg = v.ui.get_form_message().to_string();
            assert!(
                dialog_msg.contains(long_name),
                "rtl={rtl} recovery dialog must name script: {dialog_msg}"
            );
            if !rtl {
                assert!(
                    dialog_msg.starts_with("Filtering may be off."),
                    "EN recovery dialog must lead with short status: {dialog_msg}"
                );
            }
            assert!(v.ui.get_status_details().contains("Incomplete ManageSieve response"));
            let actions: Vec<String> = v.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
            assert!(actions.iter().any(|a| a == "Refresh"), "rtl={rtl} must offer Refresh: {actions:?}");

            // Dismiss dialog: cache is cleared, header shows short status, detail body wraps full recovery text.
            v.w.submit("Cancel", &v.ui).unwrap();
            v.run(Lane::List);
            assert!(
                !v.ui.get_rows().iter().any(|r| r.title == long_name),
                "rtl={rtl} outcomeUnknown must invalidate account cache"
            );
            let hdr_idx = v
                .w
                .entries
                .iter()
                .position(|e| e.id == "@rules/a")
                .expect("Rules section header row must exist");
            let hdr_sub = v.ui.get_rows().row_data(hdr_idx).unwrap().subtitle.to_string();
            assert!(
                !hdr_sub.contains(long_name),
                "rtl={rtl} list row subtitle must stay short so long script name never pushes status out: {hdr_sub}"
            );
            assert_eq!(hdr_sub, crate::i18n::tr_str("Filtering may be off"));

            v.w.pick(hdr_idx, &v.ui).unwrap();
            assert_eq!(v.ui.get_sender().as_str(), hdr_sub);
            assert!(
                v.ui.get_body().contains(long_name),
                "rtl={rtl} detail body must carry full recovery text naming script: {}",
                v.ui.get_body()
            );
            v.ui.window().set_size(slint::PhysicalSize::new(870, 510));
            v.ui.show().unwrap();
            update_timers_and_animations();
            let detail_el = ElementHandle::find_by_element_id(&v.ui, "Desktop::detailbody")
                .next()
                .expect("wrapping accessible detail body must be rendered");
            assert_eq!(
                detail_el.accessible_label().as_deref(),
                Some(v.ui.get_body().as_str()),
                "rtl={rtl} detail recovery body must be accessible"
            );
            assert!(
                detail_el.size().height > 20.0 && detail_el.size().width <= 870.0,
                "rtl={rtl} detail body must wrap within window bounds: {:?}",
                detail_el.size()
            );
            v.ui.hide().unwrap();

            // Reconcile on authoritative list with NO active script -> replaces with confirmed-off copy.
            v.w.server_result(
                "a",
                Ok(json!({
                    "capabilities": {"sieve": "fileinto", "singleActive": true},
                    "rules": [{"id": long_name, "enabled": false, "script": "keep;", "structured": true}]
                })),
                &v.ui,
            );
            v.run(Lane::List);
            let hdr_idx2 = v
                .w
                .entries
                .iter()
                .position(|e| e.id == "@rules/a")
                .unwrap();
            assert_eq!(
                v.ui.get_rows().row_data(hdr_idx2).unwrap().subtitle.as_str(),
                crate::i18n::tr_str("Filtering is off")
            );
            v.w.pick(hdr_idx2, &v.ui).unwrap();
            assert_eq!(
                v.ui.get_body().as_str(),
                crate::i18n::tr_str("No server script is active. Filtering is off until you activate one.")
            );

            // Reconcile on authoritative list WITH an active script while the account header stays selected ->
            // clears BOTH the list row warning AND the selected header's visible + accessible detail body.
            v.w.server_result(
                "a",
                Ok(json!({
                    "capabilities": {"sieve": "fileinto", "singleActive": true},
                    "rules": [{"id": long_name, "enabled": true, "script": "keep;", "structured": true}]
                })),
                &v.ui,
            );
            v.run(Lane::List);
            let hdr_idx3 = v
                .w
                .entries
                .iter()
                .position(|e| e.id == "@rules/a")
                .unwrap();
            let sub3 = v.ui.get_rows().row_data(hdr_idx3).unwrap().subtitle.to_string();
            assert!(
                sub3 != crate::i18n::tr_str("Filtering is off")
                    && sub3 != crate::i18n::tr_str("Filtering may be off"),
                "rtl={rtl} active script list must clear persistent warning: {sub3}"
            );
            assert!(
                v.ui.get_body().is_empty(),
                "rtl={rtl} selected account header body must clear when warning clears: {}",
                v.ui.get_body()
            );
            v.ui.window().set_size(slint::PhysicalSize::new(870, 510));
            v.ui.show().unwrap();
            update_timers_and_animations();
            let cleared_el = ElementHandle::find_by_element_id(&v.ui, "Desktop::detailbody")
                .next()
                .expect("detail body element must remain present");
            assert_eq!(
                cleared_el.accessible_label().as_deref(),
                Some(""),
                "rtl={rtl} accessible label of selected account header body must clear"
            );
            v.ui.hide().unwrap();
        }
    }
    #[test]
    fn r10_activation_outcome_unknown_replaces_confirmed_off_clears_cache_and_offers_refresh() {
        for (label, err_detail) in [
            ("dropped_ack", "Incomplete ManageSieve response"),
            ("failed_reload", "BYE \"reload failed after SETACTIVE\""),
        ] {
            let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            v.command("Rules").unwrap();
            v.run(Lane::List);
            // Start in confirmed-off state after partial delete failure.
            v.w.server_result(
                "a",
                Ok(json!({
                    "deactivatedButDeleteFailed": true,
                    "deactivatedId": "main",
                    "deleteError": r#"NO "Delete denied""#,
                    "capabilities": {"sieve": "fileinto", "singleActive": true},
                    "rules": [{"id": "main", "enabled": false, "script": "keep;", "structured": true}]
                })),
                &v.ui,
            );
            let req = v.w.submit_server("Turn back on", &v.ui).unwrap().unwrap();
            assert_eq!(req["change"]["kind"], "toggle");
            assert_eq!(req["change"]["enabled"], true);

            // Activation loses ack or fails post-activation reload -> typed outcomeUnknown.
            v.w.server_result(
                "a",
                Ok(json!({
                    "outcomeUnknown": true,
                    "outcomeAction": "activate",
                    "singleActive": true,
                    "deactivatedId": "main",
                    "scriptId": "main",
                    "error": err_detail,
                    "capabilities": {"sieve": "fileinto", "singleActive": true},
                    "conflict": false
                })),
                &v.ui,
            );
            assert!(!v.ui.get_form().is_empty(), "{label}: must open unconfirmed recovery dialog");
            let msg = v.ui.get_form_message().to_string();
            assert!(
                msg.starts_with("Filtering state unconfirmed.") && msg.contains("main"),
                "{label}: must replace confirmed-off with unconfirmed activation notice: {msg}"
            );
            let actions: Vec<String> = v.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
            assert!(actions.iter().any(|a| a == "Refresh"), "{label}: must offer Refresh: {actions:?}");
            assert!(!actions.iter().any(|a| a == "Turn back on"), "{label}: must not offer Turn back on: {actions:?}");
            assert!(v.ui.get_status_details().contains(err_detail));

            // Dismiss dialog: stale inactive cache is invalidated and header shows unconfirmed warning.
            v.w.submit("Cancel", &v.ui).unwrap();
            v.run(Lane::List);
            assert!(
                !v.ui.get_rows().iter().any(|r| r.title == "main"),
                "{label}: stale inactive script cache must be invalidated"
            );
            let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
            assert_eq!(
                v.ui.get_rows().row_data(hdr_idx).unwrap().subtitle.as_str(),
                "Filtering state unconfirmed",
                "{label}: definite Filtering is off warning must be replaced with unconfirmed status"
            );
        }
    }
    #[test]
    fn r10_per_rule_failures_preserve_consent_friendly_errors_and_mark_unconfirmed_with_refresh() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        // Part A: Outlook toggle returning CONSENT opens Reconnect dialog (not "check your connection").
        let mut v = View::new(false, &[]);
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"reorder": true, "singleActive": false},
                "rules": [{
                    "id": "r1",
                    "displayName": "VIP Invoices",
                    "isEnabled": true,
                    "sequence": 1,
                    "conditions": {"subjectContains": ["invoice"]},
                    "actions": {"markAsRead": true}
                }]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "VIP Invoices").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        let _ = v.command("Toggle").unwrap().unwrap();
        let typed_consent: Box<dyn std::error::Error> =
            crate::provider::oauth::ConsentRequired(crate::server_rules::CONSENT.into()).into();
        let decoded_consent = crate::jobs::checked_reply(crate::provider::provider_error(
            typed_consent.as_ref(),
        ))
        .map_err(|e| e.to_string());
        let follow_consent = v.w.finish_server_rule(
            "a",
            None,
            true,
            decoded_consent,
            &v.ui,
        );
        assert!(follow_consent.is_none(), "CONSENT must not queue blind refresh");
        assert_eq!(v.ui.get_form().as_str(), "Server rules", "CONSENT must open Reconnect dialog");
        let actions: Vec<String> = v.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
        assert!(actions.iter().any(|a| a == "Reconnect"), "must offer Reconnect: {actions:?}");
        assert!(
            !v.ui.get_status().to_lowercase().contains("check your connection"),
            "CONSENT must not be masked as connection error: {}",
            v.ui.get_status()
        );
        v.w.submit("Cancel", &v.ui).unwrap();

        // Part B: Outlook read-only error shows friendly read-only message prefixed with isolated rule name.
        v.w.pick(idx, &v.ui).unwrap();
        let _ = v.command("Toggle").unwrap().unwrap();
        let follow_ro = v.w.finish_server_rule(
            "a",
            None,
            true,
            Err("This rule is read-only. Edit in Outlook on the web.".into()),
            &v.ui,
        );
        assert!(follow_ro.is_none(), "read-only error must not queue blind refresh");
        let ro_status = v.ui.get_status().to_string();
        let isolated = format!("{}VIP Invoices{}", crate::bidi::FSI, crate::bidi::PDI);
        assert!(
            ro_status.contains(&isolated) && ro_status.contains("read-only"),
            "read-only error must keep friendly message prefixed with isolated rule name: {ro_status:?}"
        );
        assert!(!ro_status.to_lowercase().contains("check your connection"));

        // Part C: Transport timeout marks row unconfirmed AND returns background list refresh request,
        // failed background refresh preserves status, and successful refresh reconciles row state.
        let _ = v.command("Toggle").unwrap().unwrap();
        let follow_refresh = v.w.finish_server_rule(
            "a",
            None,
            true,
            Err("Connection timed out".into()),
            &v.ui,
        );
        let req = follow_refresh.expect("transport failure on per-rule toggle must trigger background list refresh");
        assert_eq!(req["op"], "server-rules");
        assert_eq!(req["backgroundRefresh"], true);
        assert_eq!(req["change"]["kind"], "list");
        v.run(Lane::List);
        let row_unconfirmed = v.ui.get_rows().iter().find(|r| r.title == "VIP Invoices").unwrap();
        assert_eq!(
            row_unconfirmed.subtitle.as_str(),
            "Unconfirmed — refresh to check",
            "timed-out per-rule toggle must mark row unconfirmed"
        );
        let saved_status = v.ui.get_status().to_string();
        let bg_op = ServerRuleOp {
            kind: "list".into(),
            enabled: None,
            id: String::new(),
            label: String::new(),
            single_active: false,
            background: true,
            token: None,
            ..Default::default()
        };
        assert!(v.w.finish_server_rule("a", Some(&bg_op), true, Err("still offline".into()), &v.ui).is_none());
        assert_eq!(
            v.ui.get_status().as_str(),
            saved_status,
            "failed background refresh must not clobber the user's status message"
        );
        // Authoritative list response clears the unconfirmed marker and reflects actual server state.
        v.w.finish_server_rule(
            "a",
            Some(&bg_op),
            true,
            Ok(json!({
                "capabilities": {"reorder": true, "singleActive": false},
                "rules": [{
                    "id": "r1",
                    "displayName": "VIP Invoices",
                    "isEnabled": false,
                    "sequence": 1,
                    "conditions": {"subjectContains": ["invoice"]},
                    "actions": {"markAsRead": true}
                }]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let row_reconciled = v.ui.get_rows().iter().find(|r| r.title == "VIP Invoices").unwrap();
        assert_eq!(row_reconciled.subtitle.as_str(), "Disabled");
        assert_eq!(
            v.ui.get_status().as_str(),
            saved_status,
            "successful background refresh must not clear the user's status message"
        );
    }
    #[test]
    fn r11_job_decoder_preserves_not_applied_and_outcome_unknown() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [{"id": "main", "enabled": true, "script": "keep;", "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        // 1. Both detail-keyed AND legacy error-keyed notApplied survive jobs::checked_reply as Ok(...).
        for payload in [
            json!({
                "notApplied": true,
                "detail": r#"NO "Refused""#,
                "needsConsent": false,
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "conflict": false
            }),
            json!({
                "notApplied": true,
                "error": r#"NO "Refused""#,
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "conflict": false
            }),
        ] {
            let idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
            v.w.pick(idx, &v.ui).unwrap();
            v.command("Toggle").unwrap();
            let _ = v.w.submit_server("Turn off", &v.ui).unwrap().unwrap();
            let decoded = crate::jobs::checked_reply(payload).map_err(|e| e.to_string());
            assert!(
                decoded.is_ok(),
                "jobs::checked_reply must NOT convert typed notApplied into Err: {decoded:?}"
            );
            v.w.finish_server_rule("a", None, true, decoded, &v.ui);
            v.run(Lane::List);
            assert!(v.ui.get_form().is_empty(), "notApplied must close confirmation and not open recovery");
            assert!(v.ui.get_rows().iter().any(|r| r.title == "main"), "notApplied must keep cache");
            let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
            let hdr_sub = v.ui.get_rows().row_data(hdr_idx).unwrap().subtitle.to_string();
            assert!(!hdr_sub.to_lowercase().contains("filtering"), "no warning on refusal: {hdr_sub}");
            assert!(v.ui.get_status_details().contains("Refused"));
        }
        // 2. Typed outcomeUnknown survives jobs::checked_reply as Ok(...) and opens recovery dialog.
        let idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Toggle").unwrap();
        let _ = v.w.submit_server("Turn off", &v.ui).unwrap().unwrap();
        let unknown_payload = json!({
            "outcomeUnknown": true,
            "outcomeAction": "deactivate",
            "singleActive": true,
            "deactivatedId": "main",
            "scriptId": "main",
            "detail": "Incomplete ManageSieve response",
            "needsConsent": false,
            "capabilities": {"sieve": "fileinto", "singleActive": true},
            "conflict": false
        });
        let decoded = crate::jobs::checked_reply(unknown_payload).map_err(|e| e.to_string());
        assert!(
            decoded.is_ok(),
            "jobs::checked_reply must preserve typed outcomeUnknown: {decoded:?}"
        );
        v.w.finish_server_rule("a", None, true, decoded, &v.ui);
        assert!(
            !v.ui.get_form().is_empty(),
            "outcomeUnknown must open recovery dialog"
        );
        // Dismiss the recovery dialog so Lane::List renders the refreshed Rules list.
        v.w.submit("Cancel", &v.ui).unwrap();
        v.run(Lane::List);
        assert!(
            !v.ui.get_rows().iter().any(|r| r.title == "main"),
            "outcomeUnknown on singleActive must clear stale cached script"
        );
        let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
        let hdr_sub = v.ui.get_rows().row_data(hdr_idx).unwrap().subtitle.to_string();
        assert!(
            hdr_sub.to_lowercase().contains("filtering may be off"),
            "expected filtering-may-be-off warning on header, got: {hdr_sub}"
        );
    }
    #[test]
    fn r11_outlook_504_and_reload_errors_mark_unconfirmed_with_background_refresh() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let seed_list = json!({
            "capabilities": {"graph": true, "reorder": true, "singleActive": false},
            "rules": [{
                "id": "r1",
                "displayName": "VIP Invoices",
                "isEnabled": true,
                "sequence": 1,
                "conditions": {"subjectContains": ["invoice"]},
                "actions": {"markAsRead": true}
            }]
        });
        v.w.server_result("a", Ok(seed_list.clone()), &v.ui);
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "VIP Invoices").unwrap();

        // Case 1 & 2: Raw Err("Microsoft Graph returned HTTP 504.") and Err("protocol: unexpected frame")
        // default to unconfirmed + background list refresh.
        for err_msg in [
            "Microsoft Graph returned HTTP 504.",
            "protocol: unexpected frame",
            "body data reading stalled",
        ] {
            v.w.server_result("a", Ok(seed_list.clone()), &v.ui);
            v.run(Lane::List);
            v.w.pick(idx, &v.ui).unwrap();
            let _ = v.command("Toggle").unwrap().unwrap();
            let req = v
                .w
                .finish_server_rule("a", None, true, Err(err_msg.into()), &v.ui)
                .unwrap_or_else(|| panic!("{err_msg}: must trigger background refresh"));
            assert_eq!(req["backgroundRefresh"], true, "{err_msg}");
            assert_eq!(req["change"]["kind"], "list", "{err_msg}");
            v.run(Lane::List);
            let row = v.ui.get_rows().iter().find(|r| r.title == "VIP Invoices").unwrap();
            assert_eq!(
                row.subtitle.as_str(),
                "Unconfirmed — refresh to check",
                "{err_msg}: row must be marked unconfirmed"
            );
        }

        // Case 3: Typed outcomeUnknown (mutation OK + reload HTTP 500) through jobs::checked_reply.
        v.w.server_result("a", Ok(seed_list.clone()), &v.ui);
        v.run(Lane::List);
        v.w.pick(idx, &v.ui).unwrap();
        let _ = v.command("Toggle").unwrap().unwrap();
        let decoded_500 = crate::jobs::checked_reply(json!({
            "outcomeUnknown": true,
            "outcomeAction": "deactivate",
            "singleActive": false,
            "deactivatedId": "r1",
            "scriptId": "r1",
            "detail": "Microsoft Graph returned HTTP 500.",
            "needsConsent": false,
            "capabilities": {"graph": true, "reorder": true},
            "conflict": false
        }))
        .map_err(|e| e.to_string());
        assert!(decoded_500.is_ok());
        let req_500 = v
            .w
            .finish_server_rule("a", None, true, decoded_500, &v.ui)
            .expect("reload 500 outcomeUnknown must trigger background refresh");
        assert_eq!(req_500["backgroundRefresh"], true);
        v.run(Lane::List);
        let row_500 = v.ui.get_rows().iter().find(|r| r.title == "VIP Invoices").unwrap();
        assert_eq!(row_500.subtitle.as_str(), "Unconfirmed — refresh to check");

        // Case 4: Typed outcomeUnknown (mutation OK + reload HTTP 403 / CONSENT) marks row unconfirmed
        // AND opens Reconnect dialog.
        v.w.server_result("a", Ok(seed_list), &v.ui);
        v.run(Lane::List);
        v.w.pick(idx, &v.ui).unwrap();
        let _ = v.command("Toggle").unwrap().unwrap();
        let decoded_403 = crate::jobs::checked_reply(json!({
            "outcomeUnknown": true,
            "outcomeAction": "deactivate",
            "singleActive": false,
            "deactivatedId": "r1",
            "scriptId": "r1",
            "detail": crate::server_rules::CONSENT,
            "needsConsent": true,
            "capabilities": {"graph": true, "reorder": true},
            "conflict": false
        }))
        .map_err(|e| e.to_string());
        assert!(decoded_403.is_ok());
        assert!(v.w.finish_server_rule("a", None, true, decoded_403, &v.ui).is_none());
        assert_eq!(v.ui.get_form().as_str(), "Server rules", "reload 403 must open Reconnect dialog");
        v.w.submit("Cancel", &v.ui).unwrap();
        v.run(Lane::List);
        let row_403 = v.ui.get_rows().iter().find(|r| r.title == "VIP Invoices").unwrap();
        assert_eq!(
            row_403.subtitle.as_str(),
            "Unconfirmed — refresh to check",
            "mutation OK + reload 403 must still mark row unconfirmed"
        );
    }
    #[test]
    fn r11_reconnect_dialog_in_en_and_ar_for_toggle_and_delete_confirmation() {
        for (lang, label) in [(crate::i18n::Lang::En, "en"), (crate::i18n::Lang::Ar, "ar")] {
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            for op_case in ["toggle", "delete"] {
                let mut v = View::new(false, &[]);
                crate::i18n::apply_ui_lang(&v.ui);
                let mut cfg = v.store.config("a").unwrap();
                cfg["provider"] = json!("outlook");
                v.store.save_config("a", &cfg).unwrap();
                v.w.accounts[0].provider = "outlook".into();
                v.command("Rules").unwrap();
                v.run(Lane::List);
                v.w.server_result(
                    "a",
                    Ok(json!({
                        "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                        "rules": [{
                            "id": "r1",
                            "displayName": "VIP Invoices",
                            "isEnabled": true,
                            "sequence": 1,
                            "conditions": {"subjectContains": ["invoice"]},
                            "actions": {"markAsRead": true}
                        }]
                    })),
                    &v.ui,
                );
                v.run(Lane::List);
                let idx = v.ui.get_rows().iter().position(|r| r.title == "VIP Invoices").unwrap();
                v.w.pick(idx, &v.ui).unwrap();
                if op_case == "toggle" {
                    let _ = v.command("Toggle").unwrap().unwrap();
                } else {
                    v.command("Delete").unwrap();
                    assert!(
                        !v.ui.get_form().is_empty(),
                        "{label}/{op_case}: delete confirmation modal must be open"
                    );
                    let req = v.w.submit_server("Delete", &v.ui).unwrap().unwrap();
                    assert_eq!(req["change"]["kind"], "delete");
                    assert!(
                        !v.ui.get_form().is_empty(),
                        "{label}/{op_case}: delete confirmation modal stays open while request runs"
                    );
                }
                // Drive through the real provider_error + jobs::checked_reply path with typed ConsentRequired.
                let typed_err: Box<dyn std::error::Error> =
                    crate::provider::oauth::ConsentRequired(crate::server_rules::CONSENT.into())
                        .into();
                let decoded = crate::jobs::checked_reply(crate::provider::provider_error(
                    typed_err.as_ref(),
                ))
                .map_err(|e| e.to_string());
                assert!(
                    decoded.is_ok(),
                    "{label}/{op_case}: jobs::checked_reply must preserve needsConsent discriminator: {decoded:?}"
                );
                let follow = v.w.finish_server_rule("a", None, true, decoded, &v.ui);
                assert!(follow.is_none(), "{label}/{op_case}: CONSENT must not queue background refresh");
                assert_eq!(
                    v.ui.get_form().as_str(),
                    "Server rules",
                    "{label}/{op_case}: Reconnect dialog must open (replacing delete confirmation if open)"
                );
                let actions: Vec<String> = v
                    .ui
                    .get_form_actions()
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
                assert!(
                    actions.iter().any(|a| a == "Reconnect"),
                    "{label}/{op_case}: Reconnect button missing: {actions:?}"
                );
                let expected_status = crate::i18n::tr_str(crate::server_rules::CONSENT);
                assert_eq!(
                    v.ui.get_status().as_str(),
                    expected_status,
                    "{label}/{op_case}: status must show localized CONSENT message"
                );
            }
        }
    }
    #[test]
    fn r11_background_refresh_preserves_status_details_and_open_form() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [{
                    "id": "r1",
                    "displayName": "VIP Invoices",
                    "isEnabled": true,
                    "sequence": 1,
                    "conditions": {"subjectContains": ["invoice"]},
                    "actions": {"markAsRead": true}
                }]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "VIP Invoices").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        let _ = v.command("Toggle").unwrap().unwrap();
        let _ = v
            .w
            .finish_server_rule(
                "a",
                None,
                true,
                Err("Microsoft Graph returned HTTP 504.".into()),
                &v.ui,
            )
            .expect("504 must queue background refresh");
        v.run(Lane::List);
        // Simulate an active foreground operation (busy=true) and visible status/details while
        // the background refresh finishes.
        v.ui.set_busy(true);
        v.ui.set_status("Foreground action in progress".into());
        v.ui.set_status_details("HTTP 504 detail".into());
        let bg_op = ServerRuleOp {
            kind: "list".into(),
            enabled: None,
            id: String::new(),
            label: String::new(),
            single_active: false,
            background: true,
            token: None,
            ..Default::default()
        };
        v.w.finish_server_rule(
            "a",
            Some(&bg_op),
            true,
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [{
                    "id": "r1",
                    "displayName": "VIP Invoices",
                    "isEnabled": false,
                    "sequence": 1,
                    "conditions": {"subjectContains": ["invoice"]},
                    "actions": {"markAsRead": true}
                }]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        assert!(v.ui.get_busy(), "background refresh must not clear busy");
        assert_eq!(
            v.ui.get_status().as_str(),
            "Foreground action in progress",
            "background refresh must not clear status"
        );
        assert_eq!(
            v.ui.get_status_details().as_str(),
            "HTTP 504 detail",
            "background refresh must not clear status details"
        );
        let row = v.ui.get_rows().iter().find(|r| r.title == "VIP Invoices").unwrap();
        assert_eq!(
            row.subtitle.as_str(),
            "Disabled",
            "background refresh must still reconcile cache and row state"
        );
        // Also ensure an open editor form stays open when a background refresh succeeds.
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Edit").unwrap();
        assert!(!v.ui.get_form().is_empty());
        v.ui.set_status("Editing draft".into());
        v.w.finish_server_rule(
            "a",
            Some(&bg_op),
            true,
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [{
                    "id": "r1",
                    "displayName": "VIP Invoices",
                    "isEnabled": true,
                    "sequence": 1,
                    "conditions": {"subjectContains": ["invoice"]},
                    "actions": {"markAsRead": true}
                }]
            })),
            &v.ui,
        );
        assert!(!v.ui.get_form().is_empty(), "background refresh must not close an open editor form");
        assert_eq!(v.ui.get_status().as_str(), "Editing draft");
    }
    #[test]
    fn r12_unknown_create_blocks_duplicate_save_reconciles_found_and_reenables_when_missing() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let existing = json!({
            "id": "r-old",
            "displayName": "Existing",
            "isEnabled": true,
            "sequence": 1,
            "conditions": {"subjectContains": ["old"]},
            "actions": {"markAsRead": true}
        });
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [existing]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let bg_op = ServerRuleOp {
            kind: "list".into(),
            enabled: None,
            id: String::new(),
            label: String::new(),
            single_active: false,
            background: true,
            token: None,
            ..Default::default()
        };

        // Part A: Create succeeds on server, reload fails (outcomeUnknown) -> Save blocked ->
        // background reconcile finds the created rule -> closes form and selects it -> no 2nd POST.
        let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
        v.w.pick(hdr_idx, &v.ui).unwrap();
        v.command("New").unwrap();
        let name_idx = v.w.fields.iter().position(|f| f.label.contains("Rule name")).unwrap();
        v.w.edit_field(name_idx, "VIP Invoices".into(), &v.ui);
        if let Some(subj_idx) = v.w.fields.iter().position(|f| f.label.contains("Subject")) {
            v.w.edit_field(subj_idx, "invoice".into(), &v.ui);
        }
        let first_post = v.w.submit_server("Save", &v.ui).unwrap().expect("first Save must emit create job");
        assert_eq!(first_post["change"]["kind"], "create");
        let unknown_reply = crate::jobs::checked_reply(json!({
            "outcomeUnknown": true,
            "outcomeAction": "deactivate",
            "singleActive": false,
            "deactivatedId": "",
            "scriptId": "",
            "detail": "Microsoft Graph returned HTTP 504.",
            "needsConsent": false,
            "capabilities": {"graph": true, "reorder": true},
            "conflict": false
        }))
        .map_err(|e| e.to_string());
        let bg_req = v
            .w
            .finish_server_rule("a", None, true, unknown_reply, &v.ui)
            .expect("unknown create must trigger background list refresh");
        assert_eq!(bg_req["backgroundRefresh"], true);
        assert_eq!(bg_req["change"]["kind"], "list");
        assert!(!v.ui.get_form().is_empty(), "create form must stay open while reconciling");
        let pending_actions: Vec<String> = v.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
        assert!(
            !pending_actions.iter().any(|a| a == "Save"),
            "Save must be blocked while create reconciliation is pending: {pending_actions:?}"
        );
        assert!(
            v.ui.get_status().contains("may have been created"),
            "status must explain pending reconciliation: {}",
            v.ui.get_status()
        );
        // Attempting Save during reconciliation must NOT emit a second POST.
        assert!(
            v.w.submit_server("Save", &v.ui).unwrap().is_none(),
            "second Save while reconciling must not emit a duplicate POST"
        );
        // Background list returns with the newly created rule -> closes form and selects it.
        v.w.finish_server_rule(
            "a",
            Some(&bg_op),
            true,
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [
                    existing,
                    {
                        "id": "r-created",
                        "displayName": "VIP Invoices",
                        "isEnabled": true,
                        "sequence": 2,
                        "conditions": {"subjectContains": ["invoice"]},
                        "actions": {"markAsRead": true}
                    }
                ]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        assert!(v.ui.get_form().is_empty(), "finding the created rule must close the create form");
        assert_eq!(
            v.w.row_id, "@rules/a/r-created",
            "reconciled create must select the newly created rule"
        );
        assert!(
            v.w.submit_server("Save", &v.ui).is_err(),
            "after reconcile closes the form, Save cannot send a second POST"
        );

        // Part B: Unknown create followed by background list where the rule was NOT created ->
        // keeps draft open and re-enables Save so the user can retry.
        let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
        v.w.pick(hdr_idx, &v.ui).unwrap();
        v.command("New").unwrap();
        let name_idx = v.w.fields.iter().position(|f| f.label.contains("Rule name")).unwrap();
        v.w.edit_field(name_idx, "Retry Rule".into(), &v.ui);
        if let Some(subj_idx) = v.w.fields.iter().position(|f| f.label.contains("Subject")) {
            v.w.edit_field(subj_idx, "retry".into(), &v.ui);
        }
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        let bg_req_b = v
            .w
            .finish_server_rule(
                "a",
                None,
                true,
                Ok(json!({
                    "outcomeUnknown": true,
                    "singleActive": false,
                    "scriptId": "",
                    "detail": "Microsoft Graph returned HTTP 504.",
                    "needsConsent": false,
                    "capabilities": {"graph": true, "reorder": true},
                    "conflict": false
                })),
                &v.ui,
            )
            .expect("unknown create must request background refresh");
        assert!(
            !v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
            "Save must be hidden before reconciliation"
        );
        let bg_op_b = ServerRuleOp {
            reconcile_token: bg_req_b["reconcileToken"].as_u64(),
            reconcile_gen: bg_req_b["reconcileGen"].as_u64(),
            ..bg_op.clone()
        };
        // 1st missing background refresh keeps Save locked (requires 2 consecutive missing checks).
        v.w.finish_server_rule(
            "a",
            Some(&bg_op_b),
            true,
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [existing]
            })),
            &v.ui,
        );
        assert!(
            !v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
            "1st missing list must keep Save locked until a second Refresh confirms"
        );
        let bg_req_b2 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
        let bg_op_b2 = ServerRuleOp {
            reconcile_token: bg_req_b2["reconcileToken"].as_u64(),
            reconcile_gen: bg_req_b2["reconcileGen"].as_u64(),
            ..bg_op.clone()
        };
        v.w.finish_server_rule(
            "a",
            Some(&bg_op_b2),
            true,
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [existing]
            })),
            &v.ui,
        );
        assert!(!v.ui.get_form().is_empty(), "draft must remain open when rule was not created");
        assert!(
            v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
            "Save must re-enable after two consecutive missing reconciled lists"
        );
        let retry_post = v
            .w
            .submit_server("Save", &v.ui)
            .unwrap()
            .expect("Save must work again once re-enabled");
        assert_eq!(retry_post["change"]["kind"], "create");
    }
    #[test]
    fn r12_background_delete_reconcile_repairs_selection_without_jumping_accounts_or_local_rules() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        let folders: Vec<Value> = ["inbox", "trash", "archive"]
            .iter()
            .map(|r| json!({"id": title(r), "name": title(r), "role": r}))
            .collect();
        v.store
            .save_config(
                "a",
                &json!({"id":"a","email":"a@x.test","provider":"outlook","folders":folders}),
            )
            .unwrap();
        v.store
            .save_config(
                "b",
                &json!({"id":"b","email":"b@x.test","provider":"outlook","folders":folders}),
            )
            .unwrap();
        v.store
            .save_item(
                "a",
                "Rules",
                json!({
                    "id": "local-1",
                    "name": "Local First Rule",
                    "enabled": true,
                    "conditions": [{"field":"subject","op":"contains","value":"local"}],
                    "actions": [{"type":"read"}]
                }),
            )
            .unwrap();
        v.w.accounts = v.store.accounts().unwrap();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let a_rules = json!({
            "capabilities": {"graph": true, "reorder": true, "singleActive": false},
            "rules": [{"id":"a1","displayName":"Acct A Rule","isEnabled":true,"sequence":1}]
        });
        let b_rules_before = json!({
            "capabilities": {"graph": true, "reorder": true, "singleActive": false},
            "rules": [
                {"id":"b1","displayName":"Acct B Deleted","isEnabled":true,"sequence":1},
                {"id":"b2","displayName":"Acct B Kept","isEnabled":true,"sequence":2}
            ]
        });
        v.w.server_result("a", Ok(a_rules), &v.ui);
        v.w.server_result("b", Ok(b_rules_before), &v.ui);
        v.run(Lane::List);
        let bg_op = ServerRuleOp {
            kind: "list".into(),
            enabled: None,
            id: String::new(),
            label: String::new(),
            single_active: false,
            background: true,
            token: None,
            ..Default::default()
        };

        // Case 1: Selected rule on account "b" disappears in a background refresh ->
        // selection moves to account "b"'s header, NEVER jumping to local-1 or account "a".
        let b1_idx = v.w.entries.iter().position(|e| e.id == "@rules/b/b1").unwrap();
        v.w.pick(b1_idx, &v.ui).unwrap();
        assert_eq!(v.w.row_id, "@rules/b/b1");
        v.w.finish_server_rule(
            "b",
            Some(&bg_op),
            true,
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [
                    {"id":"b2","displayName":"Acct B Kept","isEnabled":true,"sequence":1}
                ]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        assert_eq!(
            v.w.row_id, "@rules/b",
            "background delete of selected rule must select affected account's header, not local rule or another account"
        );
        let picked = v.ui.get_picked() as usize;
        assert_eq!(v.w.entries[picked].id, "@rules/b");

        // Case 2: Another account's rule disappears in a background refresh while "@rules/b/b2" is selected ->
        // selection stays on "@rules/b/b2".
        let b2_idx = v.w.entries.iter().position(|e| e.id == "@rules/b/b2").unwrap();
        v.w.pick(b2_idx, &v.ui).unwrap();
        v.w.finish_server_rule(
            "a",
            Some(&bg_op),
            true,
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": []
            })),
            &v.ui,
        );
        v.run(Lane::List);
        assert_eq!(
            v.w.row_id, "@rules/b/b2",
            "background refresh on another account must not disturb current selection"
        );
    }
    #[test]
    fn r12_complete_server_rules_job_busy_gate() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let payload = json!({
            "capabilities": {"graph": true, "reorder": true, "singleActive": false},
            "rules": [{"id":"r1","displayName":"VIP","isEnabled":true,"sequence":1}]
        });
        let bg_op = ServerRuleOp {
            kind: "list".into(),
            enabled: None,
            id: String::new(),
            label: String::new(),
            single_active: false,
            background: true,
            token: None,
            ..Default::default()
        };
        let fg_op = ServerRuleOp {
            background: false,
            ..bg_op.clone()
        };
        // Background completion must NOT clear busy.
        v.ui.set_busy(true);
        let (view, form) = (v.w.view_version, v.w.form_version);
        let _ = crate::complete_server_rules_job(
            &mut v.w,
            &v.ui,
            "a",
            view,
            form,
            Some(&bg_op),
            Ok(payload.clone()),
        );
        assert!(
            v.ui.get_busy(),
            "complete_server_rules_job must NOT clear busy for background refresh"
        );
        // Foreground completion MUST clear busy.
        let (view, form) = (v.w.view_version, v.w.form_version);
        let _ = crate::complete_server_rules_job(
            &mut v.w,
            &v.ui,
            "a",
            view,
            form,
            Some(&fg_op),
            Ok(payload),
        );
        assert!(
            !v.ui.get_busy(),
            "complete_server_rules_job must clear busy for foreground completion"
        );
    }
    #[test]
    fn r12_rule_checked_treats_not_applied_and_outcome_unknown_as_failure() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true, "checkScript": true},
                "rules": [{"id": "main", "enabled": true, "script": "keep;", "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Edit").unwrap();
        let rev = v.w.rule_revision();
        for reply in [
            json!({"notApplied": true, "detail": "line 1: unknown test"}),
            json!({"outcomeUnknown": true, "detail": "Connection timed out"}),
        ] {
            v.ui.set_rule_error("".into());
            let decoded = crate::jobs::checked_reply(reply).map_err(|e| e.to_string());
            assert!(decoded.is_ok());
            v.w.rule_checked(Some(rev), decoded, &v.ui);
            assert!(
                !v.ui.get_rule_error().is_empty(),
                "rule_checked must treat typed failure envelopes as check failure, not clear error"
            );
        }
    }
    #[test]
    fn r13_managesieve_create_refusal_sets_line_error_and_keeps_save() {
        use i_slint_backend_testing::ElementHandle;
        use slint::{
            ComponentHandle,
            platform::{WindowEvent, update_timers_and_animations},
        };
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
        v.ui.show().unwrap();
        let edited_field = std::rc::Rc::new(std::cell::Cell::new(-1i32));
        let edited_field_c = edited_field.clone();
        v.ui.on_change_field(move |idx, _| edited_field_c.set(idx));
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let script = "if header :contains \"Subject\" \"invoice\" {\r\n  keep;\r\n  redirect \"bob@example.org\";\r\n}";
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true, "checkScript": true},
                "rules": [{"id": "base", "enabled": false, "script": script, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "base").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Duplicate").unwrap();
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();
        let req = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        assert_eq!(req["change"]["kind"], "create");
        // Drive the REAL raw ManageSieve refusal through provider::server::execute -> jobs::checked_reply.
        let raw_classified = crate::provider::test_sieve_create_refusal(
            r#"NO "line 3: unknown extension""#,
            &req["change"],
        );
        let reply = match raw_classified {
            Ok(v) => crate::jobs::checked_reply(v).map_err(|e| e.to_string()),
            Err(e) => Err(e.to_string()),
        };
        assert!(
            reply.is_ok(),
            "ManageSieve create refusal must classify to typed Ok(notApplied), got {reply:?}"
        );
        let follow = v.w.finish_server_rule("a", None, true, reply, &v.ui);
        assert!(follow.is_none(), "refused ManageSieve create must NOT trigger background reconcile");
        let err_idx = v.ui.get_rule_error_index();
        assert!(
            err_idx >= 0,
            "line 3 refusal must highlight the offending field, got index {err_idx}"
        );
        let err_text = v.ui.get_rule_error().to_string();
        assert!(!err_text.is_empty(), "line 3 refusal must set inline rule error");
        let actions: Vec<String> = v.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
        assert!(
            actions.iter().any(|a| a == "Save"),
            "Save must remain available after a refused create: {actions:?}"
        );
        assert!(
            !v.ui.get_rule_conflict_active(),
            "refused create must not lock fields read-only"
        );
        assert!(
            !v.ui.get_status().contains("may have been created"),
            "refused create must not claim it may have been created: {}",
            v.ui.get_status()
        );
        // Verify accessible-description and focus move onto the offending control.
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();
        let err_label = v.w.fields[err_idx as usize].label.to_string();
        let matches: Vec<_> = ElementHandle::find_by_accessible_label(&v.ui, &err_label).collect();
        let offending = matches
            .iter()
            .find(|e| e.accessible_description().as_deref() == Some(err_text.as_str()))
            .unwrap_or_else(|| {
                let diag: Vec<_> = matches
                    .iter()
                    .map(|e| {
                        (
                            e.type_name(),
                            e.accessible_role(),
                            e.accessible_value(),
                            e.accessible_description(),
                        )
                    })
                    .collect();
                panic!(
                    "offending control {err_label:?} (idx={err_idx}, form={:?}, rule_err={:?}) must expose accessible-description {err_text:?}; found={diag:?}",
                    v.ui.get_form(),
                    v.ui.get_rule_error(),
                )
            });
        assert_eq!(
            offending.accessible_description().as_deref(),
            Some(err_text.as_str())
        );
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "X".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "X".into() });
        update_timers_and_animations();
        assert_eq!(
            edited_field.get(),
            err_idx,
            "focus must move to offending control {err_idx} on line refusal"
        );
    }
    #[test]
    fn r13_pending_create_refresh_clears_busy_handles_failure_timeout_locks_edits_clears_details_and_consent() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let existing = json!({
            "id": "r-old",
            "displayName": "Existing",
            "isEnabled": true,
            "sequence": 1,
            "conditions": {"subjectContains": ["old"]},
            "actions": {"markAsRead": true}
        });
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [existing]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
        v.w.pick(hdr_idx, &v.ui).unwrap();
        v.command("New").unwrap();
        let name_idx = v.w.fields.iter().position(|f| f.label.contains("Rule name")).unwrap();
        v.w.edit_field(name_idx, "VIP Invoices".into(), &v.ui);
        if let Some(subj_idx) = v.w.fields.iter().position(|f| f.label.contains("Subject")) {
            v.w.edit_field(subj_idx, "invoice".into(), &v.ui);
        }
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        let init_bg = v
            .w
            .finish_server_rule(
                "a",
                None,
                true,
                Ok(json!({
                    "outcomeUnknown": true,
                    "singleActive": false,
                    "scriptId": "",
                    "detail": "Microsoft Graph returned HTTP 504.",
                    "needsConsent": false,
                    "capabilities": {"graph": true, "reorder": true},
                    "conflict": false
                })),
                &v.ui,
            )
            .expect("unknown create must request background refresh");
        let init_token = init_bg["reconcileToken"].as_u64().expect("must include reconcileToken");

        // Item 4: Fields are locked read-only during reconcile so edits cannot be lost.
        assert!(
            v.ui.get_rule_conflict_active(),
            "pending-create reconcile must lock editor fields read-only"
        );
        v.w.edit_field(name_idx, "Unsaved Edit During Reconcile".into(), &v.ui);
        assert_eq!(
            v.w.fields[name_idx].value.as_str(),
            "VIP Invoices",
            "edits while reconciling must be blocked so nothing can be thrown away"
        );

        // Item 2 & 3: Manual Refresh + failed background list driven through complete_server_rules_job
        // with busy set beforehand must clear busy, show retryable error, and keep duplicate protection.
        let retry_req = v
            .w
            .submit_server("Refresh", &v.ui)
            .unwrap()
            .expect("Refresh during reconcile must emit background list request");
        assert_eq!(retry_req["backgroundRefresh"], true);
        let retry_token = retry_req["reconcileToken"].as_u64().expect("Refresh must carry fresh reconcileToken");
        let retry_gen = retry_req["reconcileGen"].as_u64().expect("Refresh must carry reconcileGen");
        assert_ne!(retry_token, init_token);
        let bg_op = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: Some(retry_token),
            reconcile_gen: Some(retry_gen),
            ..Default::default()
        };
        v.ui.set_busy(true);
        let (view, form) = (v.w.view_version, v.w.form_version);
        let _ = crate::complete_server_rules_job(
            &mut v.w,
            &v.ui,
            "a",
            view,
            form,
            Some(&bg_op),
            Err("Network offline".into()),
        );
        assert!(
            !v.ui.get_busy(),
            "complete_server_rules_job must clear busy when pending-create reconcile fails"
        );
        assert_eq!(
            v.ui.get_status().as_str(),
            "Couldn't check whether the rule was created. Try again.",
            "failed reconcile must leave Refreshing… and show failure message"
        );
        assert!(
            v.ui.get_status_details().contains("Network offline"),
            "failed reconcile must preserve failure details"
        );
        assert!(
            !v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
            "failed reconcile must keep Save blocked"
        );
        assert!(
            v.ui.get_form_actions().iter().any(|a| a.as_str() == "Refresh"),
            "failed reconcile must keep Refresh available to retry"
        );

        // Item 3: Missing completion (timeout) must also recover cleanly and clear busy.
        let retry_req2 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
        let timeout_token = retry_req2["reconcileToken"].as_u64().unwrap();
        let timeout_gen = retry_req2["reconcileGen"].as_u64().unwrap();
        assert!(
            !v.w.timeout_pending_create_reconcile("a", init_token, &v.ui),
            "stale reconcile token must be ignored"
        );
        v.ui.set_busy(true);
        assert!(
            v.w.timeout_pending_create_reconcile("a", timeout_token, &v.ui),
            "matching reconcile timeout must fire"
        );
        assert!(!v.ui.get_busy(), "reconcile timeout must clear busy");
        assert_eq!(
            v.ui.get_status().as_str(),
            "Couldn't check whether the rule was created. Try again."
        );
        assert!(!v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));

        // Item 2 & 5: Reconcile finds rule is NOT on server -> clears busy, unlocks fields,
        // shows clear not-created message, clears BOTH status_details and status_details_open,
        // and re-enables Save.
        let retry_req3 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
        let bg_op3 = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: retry_req3["reconcileToken"].as_u64(),
            reconcile_gen: retry_req3["reconcileGen"].as_u64().or(Some(timeout_gen)),
            ..Default::default()
        };
        v.ui.set_busy(true);
        v.ui.set_status_details("Stale 504 detail".into());
        v.ui.set_status_details_open(true);
        let (view, form) = (v.w.view_version, v.w.form_version);
        let _ = crate::complete_server_rules_job(
            &mut v.w,
            &v.ui,
            "a",
            view,
            form,
            Some(&bg_op3),
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [existing]
            })),
        );
        assert!(!v.ui.get_busy(), "1st missing-rule reconcile must clear busy");
        assert!(!v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));
        let retry_req4 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
        let bg_op4 = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: retry_req4["reconcileToken"].as_u64(),
            reconcile_gen: retry_req4["reconcileGen"].as_u64().or(Some(timeout_gen)),
            ..Default::default()
        };
        v.ui.set_busy(true);
        v.ui.set_status_details("Stale 504 detail".into());
        v.ui.set_status_details_open(true);
        let _ = crate::complete_server_rules_job(
            &mut v.w,
            &v.ui,
            "a",
            view,
            form,
            Some(&bg_op4),
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [existing]
            })),
        );
        assert!(!v.ui.get_busy(), "2nd missing-rule reconcile must clear busy");
        assert!(
            !v.ui.get_rule_conflict_active(),
            "missing-rule reconcile must unlock editor fields"
        );
        assert_eq!(
            v.ui.get_status().as_str(),
            "The rule wasn't created. You can save again."
        );
        assert!(
            v.ui.get_status_details().is_empty(),
            "missing-rule reconcile must clear stale status_details"
        );
        assert!(
            !v.ui.get_status_details_open(),
            "missing-rule reconcile must close status_details_open"
        );
        assert!(v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));

        // Item 7: Consent during pending create hides Refresh and shows Reconnect.
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        let consent_follow = v.w.finish_server_rule(
            "a",
            None,
            true,
            Ok(json!({
                "outcomeUnknown": true,
                "singleActive": false,
                "scriptId": "",
                "detail": crate::server_rules::CONSENT,
                "needsConsent": true,
                "capabilities": {"graph": true, "reorder": true},
                "conflict": false
            })),
            &v.ui,
        );
        assert!(consent_follow.is_none(), "consent pending create must not launch doomed refresh");
        let consent_actions: Vec<String> =
            v.ui.get_form_actions().iter().map(|s| s.to_string()).collect();
        assert!(
            consent_actions.iter().any(|a| a == "Reconnect"),
            "consent pending create must offer Reconnect: {consent_actions:?}"
        );
        assert!(
            !consent_actions.iter().any(|a| a == "Refresh" || a == "Save"),
            "consent pending create must hide Refresh and Save: {consent_actions:?}"
        );
        let reconnect_job = v
            .w
            .submit_server("Reconnect", &v.ui)
            .unwrap()
            .expect("Reconnect button must emit Outlook account reconnect request");
        assert_eq!(reconnect_job["op"], "account");
        assert_eq!(reconnect_job["body"]["provider"], "outlook");
        v.w.submit("Cancel", &v.ui).unwrap();

        // Item 6: Untyped raw Err matching CONSENT text does NOT spoof Reconnect dialog.
        let r_idx = v.ui.get_rows().iter().position(|r| r.title == "Existing").unwrap();
        v.w.pick(r_idx, &v.ui).unwrap();
        let _ = v.command("Toggle").unwrap().unwrap();
        let _ = v.w.finish_server_rule(
            "a",
            None,
            true,
            Err(crate::server_rules::CONSENT.into()),
            &v.ui,
        );
        assert_ne!(
            v.ui.get_form().as_str(),
            "Server rules",
            "untyped Err text matching CONSENT must NOT open Reconnect dialog"
        );
    }
    #[test]
    fn r14_stale_untokened_and_older_reconcile_completions_are_ignored_until_current_resolves() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let existing = json!({
            "id": "r-old",
            "displayName": "Existing",
            "isEnabled": true,
            "sequence": 1,
            "conditions": {"subjectContains": ["old"]},
            "actions": {"markAsRead": true}
        });
        let base_list = json!({
            "capabilities": {"graph": true, "reorder": true, "singleActive": false},
            "rules": [existing]
        });
        v.w.server_result("a", Ok(base_list.clone()), &v.ui);
        v.run(Lane::List);
        let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
        v.w.pick(hdr_idx, &v.ui).unwrap();
        v.command("New").unwrap();
        let name_idx = v.w.fields.iter().position(|f| f.label.contains("Rule name")).unwrap();
        v.w.edit_field(name_idx, "NoDup Rule".into(), &v.ui);
        if let Some(subj_idx) = v.w.fields.iter().position(|f| f.label.contains("Subject")) {
            v.w.edit_field(subj_idx, "nodup".into(), &v.ui);
        }
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        let req_a = v
            .w
            .finish_server_rule(
                "a",
                None,
                true,
                Ok(json!({
                    "outcomeUnknown": true,
                    "singleActive": false,
                    "scriptId": "",
                    "detail": "HTTP 504",
                    "needsConsent": false,
                    "capabilities": {"graph": true, "reorder": true},
                    "conflict": false
                })),
                &v.ui,
            )
            .expect("must start reconcile A");
        let tok_a = req_a["reconcileToken"].as_u64().unwrap();
        let gen = req_a["reconcileGen"].as_u64().unwrap();

        // 1. Untokened stale list without the rule MUST NOT re-enable Save.
        let untokened = ServerRuleOp {
            kind: "list".into(),
            background: true,
            ..Default::default()
        };
        v.w.finish_server_rule("a", Some(&untokened), true, Ok(base_list.clone()), &v.ui);
        assert!(
            !v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
            "untokened stale list must leave Save locked"
        );
        assert!(v.ui.get_rule_conflict_active());

        // 2. Time out A, start retry B -> deliver A's late missing, failure, and consent results:
        //    EVERY ONE of A's late results must be ignored!
        assert!(v.w.timeout_pending_create_reconcile("a", tok_a, &v.ui));
        let req_b = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
        let tok_b = req_b["reconcileToken"].as_u64().unwrap();
        assert!(tok_b > tok_a);
        let op_a = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: Some(tok_a),
            reconcile_gen: Some(gen),
            ..Default::default()
        };
        let op_b = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: Some(tok_b),
            reconcile_gen: Some(gen),
            ..Default::default()
        };

        // Late A missing -> ignored.
        v.w.finish_server_rule("a", Some(&op_a), true, Ok(base_list.clone()), &v.ui);
        assert!(!v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));
        assert_eq!(v.ui.get_rule_reconcile_kind().as_str(), "progress");

        // Late A failure -> ignored.
        v.w.finish_server_rule("a", Some(&op_a), true, Err("late A timeout".into()), &v.ui);
        assert_eq!(
            v.ui.get_rule_reconcile_kind().as_str(),
            "progress",
            "late A failure must not overwrite active retry B"
        );

        // Late A consent -> ignored.
        v.w.finish_server_rule(
            "a",
            Some(&op_a),
            true,
            Ok(json!({
                "notApplied": true,
                "needsConsent": true,
                "detail": crate::server_rules::CONSENT,
                "conflict": false
            })),
            &v.ui,
        );
        assert!(
            !v.ui.get_form_actions().iter().any(|a| a.as_str() == "Reconnect"),
            "late A consent must not hijack active retry B"
        );
        assert_eq!(v.ui.get_rule_reconcile_kind().as_str(), "progress");

        // 3. Deliver B's result (1st missing), then a 2nd Refresh -> resolves missing and restores Save!
        v.w.finish_server_rule("a", Some(&op_b), true, Ok(base_list.clone()), &v.ui);
        assert!(!v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));
        let req_c = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
        let op_c = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: req_c["reconcileToken"].as_u64(),
            reconcile_gen: req_c["reconcileGen"].as_u64(),
            ..Default::default()
        };
        v.w.finish_server_rule("a", Some(&op_c), true, Ok(base_list), &v.ui);
        assert!(v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));
        assert!(!v.ui.get_rule_conflict_active());
        assert_eq!(
            v.ui.get_status().as_str(),
            "The rule wasn't created. You can save again."
        );

        // 4. Any list (even untokened) that CONTAINS the created rule safely resolves "found".
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        let _ = v
            .w
            .finish_server_rule(
                "a",
                None,
                true,
                Ok(json!({
                    "outcomeUnknown": true,
                    "singleActive": false,
                    "scriptId": "",
                    "detail": "HTTP 504",
                    "needsConsent": false,
                    "capabilities": {"graph": true, "reorder": true},
                    "conflict": false
                })),
                &v.ui,
            )
            .unwrap();
        v.w.finish_server_rule(
            "a",
            Some(&untokened),
            true,
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [
                    existing,
                    {
                        "id": "r-new",
                        "displayName": "NoDup Rule",
                        "isEnabled": true,
                        "sequence": 2
                    }
                ]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        assert!(v.ui.get_form().is_empty(), "found rule in any list safely closes form");
        assert_eq!(v.w.row_id, "@rules/a/r-new");
    }
    #[test]
    fn r14_reconnect_preserves_pending_create_draft_and_reconciles_found_and_missing() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        for found_after_reconnect in [true, false] {
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            let mut cfg = v.store.config("a").unwrap();
            cfg["provider"] = json!("outlook");
            v.store.save_config("a", &cfg).unwrap();
            v.w.accounts[0].provider = "outlook".into();
            v.command("Rules").unwrap();
            v.run(Lane::List);
            let existing = json!({
                "id": "r-old",
                "displayName": "Existing",
                "isEnabled": true,
                "sequence": 1,
                "conditions": {"subjectContains": ["old"]},
                "actions": {"markAsRead": true}
            });
            v.w.server_result(
                "a",
                Ok(json!({
                    "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                    "rules": [existing]
                })),
                &v.ui,
            );
            v.run(Lane::List);
            let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
            v.w.pick(hdr_idx, &v.ui).unwrap();
            v.command("New").unwrap();
            let name_idx = v.w.fields.iter().position(|f| f.label.contains("Rule name")).unwrap();
            v.w.edit_field(name_idx, "Consent Rule".into(), &v.ui);
            if let Some(subj_idx) = v.w.fields.iter().position(|f| f.label.contains("Subject")) {
                v.w.edit_field(subj_idx, "consent".into(), &v.ui);
            }
            let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
            let follow = v.w.finish_server_rule(
                "a",
                None,
                true,
                Ok(json!({
                    "outcomeUnknown": true,
                    "singleActive": false,
                    "scriptId": "",
                    "detail": crate::server_rules::CONSENT,
                    "needsConsent": true,
                    "capabilities": {"graph": true, "reorder": true},
                    "conflict": false
                })),
                &v.ui,
            );
            assert!(follow.is_none());
            // Opus P3: fail_pending_create_reconcile while needs_consent is set keeps consent state & Reconnect.
            assert!(v.w.fail_pending_create_reconcile("a", "err", &v.ui));
            assert!(v.ui.get_form_actions().iter().any(|a| a.as_str() == "Reconnect"));
            assert!(!v.ui.get_status().contains("Try again"));

            // Failed sign-in keeps pending create draft and consent state.
            assert!(v.w.begin_sign_in(&v.ui));
            let form_v = v.w.form_version;
            assert!(v.w.finish_sign_in(form_v, Err("Browser closed".into()), &v.ui).is_none());
            assert!(!v.ui.get_form().is_empty(), "failed sign-in must keep draft open");
            assert!(v.ui.get_form_actions().iter().any(|a| a.as_str() == "Reconnect"));

            // Cancelled sign-in keeps pending create draft and consent state.
            assert!(v.w.begin_sign_in(&v.ui));
            v.w.submit("Cancel", &v.ui).unwrap();
            assert!(!v.ui.get_form().is_empty(), "cancelling sign-in must keep pending create draft");
            assert!(v.ui.get_form_actions().iter().any(|a| a.as_str() == "Reconnect"));

            // Successful sign-in keeps draft, stays locked, and immediately returns a tokened reconcile request!
            assert!(v.w.begin_sign_in(&v.ui));
            let form_v = v.w.form_version;
            let (acc, req) = v
                .w
                .finish_sign_in(form_v, Ok(json!({"account": "a"})), &v.ui)
                .expect("successful reconnect must start reconcile list without closing draft");
            assert_eq!(acc, "a");
            assert_eq!(req["backgroundRefresh"], true);
            assert_eq!(req["change"]["kind"], "list");
            assert!(!v.ui.get_form().is_empty(), "draft must stay open until reconcile settles");
            assert!(v.ui.get_rule_conflict_active(), "duplicate protection must stay active");
            assert!(v.ui.get_form_actions().iter().any(|a| a.as_str() == "Refresh"));
            assert!(!v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));

            let op = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: req["reconcileToken"].as_u64(),
                reconcile_gen: req["reconcileGen"].as_u64(),
                ..Default::default()
            };
            let rules = if found_after_reconnect {
                vec![
                    existing,
                    json!({"id": "r-consented", "displayName": "Consent Rule", "isEnabled": true, "sequence": 2}),
                ]
            } else {
                vec![existing]
            };
            v.w.finish_server_rule(
                "a",
                Some(&op),
                true,
                Ok(json!({"capabilities": {"graph": true, "reorder": true, "singleActive": false}, "rules": rules})),
                &v.ui,
            );
            v.run(Lane::List);
            if found_after_reconnect {
                assert!(v.ui.get_form().is_empty(), "found rule must close editor");
                assert_eq!(v.w.row_id, "@rules/a/r-consented");
            } else {
                assert!(!v.ui.get_form().is_empty(), "1st missing rule must keep draft open");
                assert!(!v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));
                let req_confirm = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
                let op_confirm = ServerRuleOp {
                    kind: "list".into(),
                    background: true,
                    reconcile_token: req_confirm["reconcileToken"].as_u64(),
                    reconcile_gen: req_confirm["reconcileGen"].as_u64(),
                    ..Default::default()
                };
                v.w.finish_server_rule(
                    "a",
                    Some(&op_confirm),
                    true,
                    Ok(json!({"capabilities": {"graph": true, "reorder": true, "singleActive": false}, "rules": rules})),
                    &v.ui,
                );
                assert!(!v.ui.get_form().is_empty(), "missing rule must keep draft open");
                assert!(!v.ui.get_rule_conflict_active(), "missing rule must unlock fields");
                assert_eq!(v.w.fields[name_idx].value.as_str(), "Consent Rule");
                assert!(v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));
                let retry = v.w.submit_server("Save", &v.ui).unwrap().expect("Save must work again");
                assert_eq!(retry["change"]["kind"], "create");
            }
        }
    }
    #[test]
    fn r14_focus_moves_on_reconcile_transitions_in_en_and_ar_and_dispatch_bg_never_sets_busy() {
        use slint::{
            ComponentHandle,
            platform::{Key, WindowEvent, update_timers_and_animations},
        };
        for (lang, label) in [(crate::i18n::Lang::En, "en"), (crate::i18n::Lang::Ar, "ar")] {
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            let mut cfg = v.store.config("a").unwrap();
            cfg["provider"] = json!("outlook");
            v.store.save_config("a", &cfg).unwrap();
            v.w.accounts[0].provider = "outlook".into();
            v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
            v.ui.show().unwrap();
            let submitted = std::rc::Rc::new(std::cell::RefCell::new(String::new()));
            let submitted_c = submitted.clone();
            v.ui.on_submit(move |a| *submitted_c.borrow_mut() = a.to_string());
            let changed_idx = std::rc::Rc::new(std::cell::Cell::new(-1i32));
            let changed_idx_c = changed_idx.clone();
            v.ui.on_change_field(move |idx, _| changed_idx_c.set(idx));

            v.command("Rules").unwrap();
            v.run(Lane::List);
            let existing = json!({
                "id": "r-old",
                "displayName": "Existing",
                "isEnabled": true,
                "sequence": 1,
                "conditions": {"subjectContains": ["old"]},
                "actions": {"markAsRead": true}
            });
            v.w.server_result(
                "a",
                Ok(json!({
                    "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                    "rules": [existing]
                })),
                &v.ui,
            );
            v.run(Lane::List);
            let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
            v.w.pick(hdr_idx, &v.ui).unwrap();
            v.command("New").unwrap();
            update_timers_and_animations();
            let _ = v.ui.window().take_snapshot();
            v.w.edit_field(0, "Focus Rule".into(), &v.ui);
            if v.w.fields.len() > 1 {
                v.w.edit_field(1, "focus".into(), &v.ui);
            }
            let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
            let req1 = v
                .w
                .finish_server_rule(
                    "a",
                    None,
                    true,
                    Ok(json!({
                        "outcomeUnknown": true,
                        "singleActive": false,
                        "scriptId": "",
                        "detail": "HTTP 504",
                        "needsConsent": false,
                        "capabilities": {"graph": true, "reorder": true},
                        "conflict": false
                    })),
                    &v.ui,
                )
                .unwrap();
            update_timers_and_animations();
            assert_eq!(v.ui.get_rule_reconcile_kind().as_str(), "progress", "{label}");
            assert!(!v.ui.get_rule_reconcile_hint().is_empty(), "{label}: lock hint must be set");

            // 1. Entering reconcile focuses Refresh.
            submitted.borrow_mut().clear();
            v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Return.into() });
            v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Return.into() });
            update_timers_and_animations();
            assert_eq!(
                submitted.borrow().as_str(),
                "Refresh",
                "{label}: entering reconcile must focus Refresh"
            );

            // 2. Failure focuses Refresh and non-Refresh action does NOT overwrite the error message.
            let op1 = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: req1["reconcileToken"].as_u64(),
                reconcile_gen: req1["reconcileGen"].as_u64(),
                ..Default::default()
            };
            v.w.finish_server_rule("a", Some(&op1), true, Err("offline".into()), &v.ui);
            update_timers_and_animations();
            assert_eq!(v.ui.get_rule_reconcile_kind().as_str(), "error", "{label}");
            let err_status = v.ui.get_status().to_string();
            assert!(v.w.submit_server("Save", &v.ui).unwrap().is_none());
            assert_eq!(
                v.ui.get_status().as_str(),
                err_status,
                "{label}: non-Refresh action must not overwrite failed reconcile status"
            );
            submitted.borrow_mut().clear();
            v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Return.into() });
            v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Return.into() });
            update_timers_and_animations();
            assert_eq!(
                submitted.borrow().as_str(),
                "Refresh",
                "{label}: failure must focus Refresh"
            );

            // 3. Starting Refresh clears stale Details AND real main::dispatch does NOT set busy!
            v.ui.set_status_details("Stale offline error".into());
            v.ui.set_status_details_open(true);
            let refresh_res = v.w.submit_server("Refresh", &v.ui);
            assert!(v.ui.get_status_details().is_empty(), "{label}: Refresh must clear stale details");
            assert!(!v.ui.get_status_details_open(), "{label}: Refresh must close details");
            let status_before_dispatch = v.ui.get_status().to_string();
            let dispatched = crate::dispatch_for_test(&mut v.w, &v.ui, refresh_res)
                .expect("dispatch must submit background refresh to provider queue");
            assert_eq!(dispatched["backgroundRefresh"], true);
            assert!(
                !v.ui.get_busy(),
                "{label}: main::dispatch must NOT set busy for backgroundRefresh"
            );
            assert_eq!(
                v.ui.get_status().as_str(),
                status_before_dispatch,
                "{label}: main::dispatch must NOT overwrite Refreshing… with Working..."
            );

            // 4. Timeout focuses Refresh.
            let tok2 = dispatched["reconcileToken"].as_u64().unwrap();
            assert!(v.w.timeout_pending_create_reconcile("a", tok2, &v.ui));
            update_timers_and_animations();
            submitted.borrow_mut().clear();
            v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Return.into() });
            v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Return.into() });
            update_timers_and_animations();
            assert_eq!(
                submitted.borrow().as_str(),
                "Refresh",
                "{label}: timeout must focus Refresh"
            );

            // 5. Missing rule (two consecutive missing lists) focuses first editable field (i == 0).
            let req3 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
            let op3 = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: req3["reconcileToken"].as_u64(),
                reconcile_gen: req3["reconcileGen"].as_u64(),
                ..Default::default()
            };
            v.w.finish_server_rule(
                "a",
                Some(&op3),
                true,
                Ok(json!({
                    "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                    "rules": [existing]
                })),
                &v.ui,
            );
            let req4 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
            let op4 = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: req4["reconcileToken"].as_u64(),
                reconcile_gen: req4["reconcileGen"].as_u64(),
                ..Default::default()
            };
            v.w.finish_server_rule(
                "a",
                Some(&op4),
                true,
                Ok(json!({
                    "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                    "rules": [existing]
                })),
                &v.ui,
            );
            update_timers_and_animations();
            assert_eq!(v.ui.get_rule_reconcile_kind().as_str(), "", "{label}");
            changed_idx.set(-1);
            v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "Q".into() });
            v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "Q".into() });
            update_timers_and_animations();
            assert_eq!(
                changed_idx.get(),
                0,
                "{label}: missing-rule reconcile must focus first editable field"
            );

            // 6. Consent during pending create focuses Reconnect.
            let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
            let _ = v.w.finish_server_rule(
                "a",
                None,
                true,
                Ok(json!({
                    "outcomeUnknown": true,
                    "singleActive": false,
                    "scriptId": "",
                    "detail": crate::server_rules::CONSENT,
                    "needsConsent": true,
                    "capabilities": {"graph": true, "reorder": true},
                    "conflict": false
                })),
                &v.ui,
            );
            update_timers_and_animations();
            assert_eq!(v.ui.get_rule_reconcile_kind().as_str(), "warning", "{label}");
            submitted.borrow_mut().clear();
            v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Return.into() });
            v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Return.into() });
            update_timers_and_animations();
            assert_eq!(
                submitted.borrow().as_str(),
                "Reconnect",
                "{label}: consent reconcile must focus Reconnect"
            );

            // 7. Contrast: real main::dispatch DOES set busy for a foreground server-rules request.
            let fg_dispatched = crate::dispatch_for_test(
                &mut v.w,
                &v.ui,
                Ok(Some(json!({"op": "server-rules", "account": "a", "change": {"kind": "list"}}))),
            );
            assert!(fg_dispatched.is_some());
            assert!(v.ui.get_busy(), "{label}: foreground dispatch with open form must set busy");
        }
    }
    #[test]
    fn r15_confirmed_create_reload_failure_retains_id_and_never_reenables_save_on_missing_list() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let existing = json!({
            "id": "r-old",
            "displayName": "Lag Rule",
            "isEnabled": true,
            "sequence": 1,
            "conditions": {"subjectContains": ["old"]},
            "actions": {"markAsRead": true}
        });
        let base_list = json!({
            "capabilities": {"graph": true, "reorder": true, "singleActive": false},
            "rules": [existing]
        });
        v.w.server_result("a", Ok(base_list.clone()), &v.ui);
        v.run(Lane::List);
        let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
        v.w.pick(hdr_idx, &v.ui).unwrap();
        v.command("New").unwrap();
        let name_idx = v.w.fields.iter().position(|f| f.label.contains("Rule name")).unwrap();
        v.w.edit_field(name_idx, "Lag Rule".into(), &v.ui);
        if let Some(subj_idx) = v.w.fields.iter().position(|f| f.label.contains("Subject")) {
            v.w.edit_field(subj_idx, "lag".into(), &v.ui);
        }
        let req = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        assert_eq!(req["change"]["kind"], "create");

        // Real provider path: POST succeeds returning id "r-confirmed-42", then reload GET fails.
        let raw = crate::provider::test_create_confirmed_reload_fail(
            Some("r-confirmed-42"),
            "Microsoft Graph returned HTTP 503.",
            &req["change"],
        )
        .unwrap();
        assert_eq!(raw["createConfirmed"], true);
        assert_eq!(raw["createdId"], "r-confirmed-42");
        assert!(raw.get("outcomeUnknown").is_none());
        let decoded = crate::jobs::checked_reply(raw).map_err(|e| e.to_string());
        assert!(decoded.is_ok());

        let bg_req = v
            .w
            .finish_server_rule("a", None, true, decoded, &v.ui)
            .expect("confirmed create with failed reload must start reconcile list");
        assert_eq!(bg_req["backgroundRefresh"], true);
        assert_eq!(v.ui.get_rule_reconcile_kind().as_str(), "progress");
        assert!(
            v.ui.get_rule_reconcile_text().contains("Rule created"),
            "must tell user rule was created: {}",
            v.ui.get_rule_reconcile_text()
        );
        assert!(
            !v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
            "Save must be blocked after confirmed create"
        );

        // Reconcile list arrives WITHOUT "r-confirmed-42" (server visibility lag),
        // even containing an older same-named rule "r-old".
        let bg_op = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: bg_req["reconcileToken"].as_u64(),
            reconcile_gen: bg_req["reconcileGen"].as_u64(),
            ..Default::default()
        };
        v.w.finish_server_rule("a", Some(&bg_op), true, Ok(base_list), &v.ui);
        assert!(!v.ui.get_form().is_empty(), "form must stay open while waiting for confirmed id");
        assert!(
            v.ui.get_rule_conflict_active(),
            "fields must stay locked after confirmed create even if list temporarily omits it"
        );
        assert!(
            !v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
            "Save must NEVER re-enable for a confirmed create when list omits the new id"
        );
        assert!(
            v.ui.get_form_actions().iter().any(|a| a.as_str() == "Refresh"),
            "Refresh must stay available"
        );
        assert!(
            v.w.submit_server("Save", &v.ui).unwrap().is_none(),
            "second Save must not be possible after confirmed create"
        );
        assert_eq!(v.ui.get_rule_reconcile_kind().as_str(), "warning");
        assert!(
            v.ui.get_rule_reconcile_text().contains("hasn't appeared on the server yet"),
            "must report pending appearance, got: {}",
            v.ui.get_rule_reconcile_text()
        );

        // Next Refresh returns the created rule by its retained id (even with normalized name) -> closes and selects!
        let retry_req = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
        let retry_op = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: retry_req["reconcileToken"].as_u64(),
            reconcile_gen: retry_req["reconcileGen"].as_u64(),
            ..Default::default()
        };
        v.w.finish_server_rule(
            "a",
            Some(&retry_op),
            true,
            Ok(json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [
                    existing,
                    {
                        "id": "r-confirmed-42",
                        "displayName": "Lag Rule (server normalized)",
                        "isEnabled": true,
                        "sequence": 2
                    }
                ]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        assert!(v.ui.get_form().is_empty(), "finding confirmed id must close editor");
        assert_eq!(v.w.row_id, "@rules/a/r-confirmed-42");
    }
    #[test]
    fn r15_expired_cache_on_save_does_not_falsely_match_existing_same_named_rule() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        for remove_cache in [false, true] {
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            let mut cfg = v.store.config("a").unwrap();
            cfg["provider"] = json!("outlook");
            v.store.save_config("a", &cfg).unwrap();
            v.w.accounts[0].provider = "outlook".into();
            v.command("Rules").unwrap();
            v.run(Lane::List);
            let existing = json!({
                "id": "r-existing-vip",
                "displayName": "VIP",
                "isEnabled": true,
                "sequence": 1,
                "conditions": {"subjectContains": ["old"]},
                "actions": {"markAsRead": true}
            });
            let list_with_only_old = json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [existing]
            });
            v.w.server_result("a", Ok(list_with_only_old.clone()), &v.ui);
            v.run(Lane::List);
            let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
            v.w.pick(hdr_idx, &v.ui).unwrap();
            v.command("New").unwrap();

            // Cache expires (>300s) or is evicted before user clicks Save!
            v.w.expire_server_cache("a", remove_cache);

            let name_idx = v.w.fields.iter().position(|f| f.label.contains("Rule name")).unwrap();
            v.w.edit_field(name_idx, "VIP".into(), &v.ui);
            if let Some(subj_idx) = v.w.fields.iter().position(|f| f.label.contains("Subject")) {
                v.w.edit_field(subj_idx, "new-vip".into(), &v.ui);
            }
            let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
            let bg_req = v
                .w
                .finish_server_rule(
                    "a",
                    None,
                    true,
                    Ok(json!({
                        "outcomeUnknown": true,
                        "singleActive": false,
                        "scriptId": "",
                        "detail": "Microsoft Graph returned HTTP 504.",
                        "needsConsent": false,
                        "capabilities": {"graph": true, "reorder": true},
                        "conflict": false
                    })),
                    &v.ui,
                )
                .expect("uncertain create must trigger reconcile");

            // Reconcile list contains ONLY the pre-existing same-named rule "r-existing-vip".
            let bg_op = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: bg_req["reconcileToken"].as_u64(),
                reconcile_gen: bg_req["reconcileGen"].as_u64(),
                ..Default::default()
            };
            v.w.finish_server_rule("a", Some(&bg_op), true, Ok(list_with_only_old.clone()), &v.ui);
            assert!(
                !v.ui.get_form().is_empty(),
                "remove_cache={remove_cache}: old same-named rule must NOT falsely close form after cache expiry"
            );
            let bg_req2 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
            let bg_op2 = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: bg_req2["reconcileToken"].as_u64(),
                reconcile_gen: bg_req2["reconcileGen"].as_u64(),
                ..Default::default()
            };
            v.w.finish_server_rule("a", Some(&bg_op2), true, Ok(list_with_only_old), &v.ui);
            assert!(
                !v.ui.get_form().is_empty(),
                "remove_cache={remove_cache}: 2nd list with only old same-named rule must NOT falsely close form"
            );
            assert!(
                !v.ui.get_rule_conflict_active(),
                "remove_cache={remove_cache}: missing new rule must unlock editor fields"
            );
            assert!(
                v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
                "remove_cache={remove_cache}: Save must be restored when only old rule exists"
            );
            assert_eq!(v.w.fields[name_idx].value.as_str(), "VIP");
        }
    }
    #[test]
    fn r15_passive_background_validation_does_not_steal_focus_while_explicit_save_does() {
        use i_slint_backend_testing::ElementHandle;
        use slint::{
            ComponentHandle,
            platform::{PointerEventButton, WindowEvent, update_timers_and_animations},
        };
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
        v.ui.show().unwrap();
        let edited_field = std::rc::Rc::new(std::cell::Cell::new(-1i32));
        let edited_field_c = edited_field.clone();
        v.ui.on_change_field(move |idx, _| edited_field_c.set(idx));
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let script = concat!(
            "require [\"vacation\",\"vacation-seconds\",\"fileinto\"];\n",
            "if header :contains \"Subject\" \"r1\" { fileinto \"A\"; }\n",
            "if header :contains \"Subject\" \"r2\" { fileinto \"B\"; }\n",
            "if header :contains \"Subject\" \"r3\" { fileinto \"C\"; }\n",
            "if header :contains \"Subject\" \"r4\" { fileinto \"D\"; }\n",
            "if header :contains \"Subject\" \"r5\" { fileinto \"E\"; }\n",
            "vacation :seconds 3600 \"out\";\n"
        );
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "vacation vacation-seconds fileinto", "singleActive": true, "checkScript": true},
                "rules": [{"id": "ooo", "enabled": false, "script": script, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "ooo").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Duplicate").unwrap();
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();

        let name_idx = v.w.fields.iter().position(|f| f.label.trim() == "Rule name").unwrap();
        let num_idx = v.w.fields.iter().position(|f| f.label.trim() == "Interval").unwrap();
        let name_label = v.w.fields[name_idx].label.to_string();

        // Leave an invalid number in Interval, then move focus to Rule name.
        v.w.edit_field(num_idx, "abc".into(), &v.ui);
        let rev = v.w.rule_edited(num_idx as i32, &v.ui).unwrap();
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();

        let name_el = ElementHandle::find_by_accessible_label(&v.ui, &name_label)
            .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::TextInput))
            .expect("Rule name LineEdit must exist");
        name_el.mock_single_click(PointerEventButton::Left);
        update_timers_and_animations();
        let name_y_before = name_el.absolute_position().y;
        edited_field.set(-1);
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "A".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "A".into() });
        update_timers_and_animations();
        assert_eq!(edited_field.get(), name_idx as i32, "Rule name must hold focus before passive check");

        // Trigger the 3.5s passive validation (both local collect error and async rule_checked error).
        let _ = v.w.rule_check(rev, &v.ui);
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();
        assert_eq!(v.ui.get_rule_error_index(), num_idx as i32, "passive validation must highlight invalid number");
        assert!(!v.ui.get_rule_error().is_empty());
        assert!(
            (name_el.absolute_position().y - name_y_before).abs() < 0.5,
            "passive local validation must NOT scroll viewport (before={name_y_before}, after={})",
            name_el.absolute_position().y
        );

        edited_field.set(-1);
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "B".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "B".into() });
        update_timers_and_animations();
        assert_eq!(
            edited_field.get(),
            name_idx as i32,
            "passive local validation must NOT steal focus from Rule name"
        );

        let _ = v.w.rule_checked(Some(rev), Err(r#"NO "line 7: '3600' invalid""#.into()), &v.ui);
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();
        assert_eq!(
            v.ui.get_rule_error_index(),
            num_idx as i32,
            "passive async rule_checked must still highlight offending field"
        );
        assert!(
            (name_el.absolute_position().y - name_y_before).abs() < 0.5,
            "passive async rule_checked must NOT scroll viewport (before={name_y_before}, after={})",
            name_el.absolute_position().y
        );
        edited_field.set(-1);
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "C".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "C".into() });
        update_timers_and_animations();
        assert_eq!(
            edited_field.get(),
            name_idx as i32,
            "passive async rule_checked must NOT steal focus from Rule name"
        );

        // Contrast: explicit Save DOES scroll viewport and move focus to the offending number field.
        assert!(v.w.submit_server("Save", &v.ui).is_err());
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();
        assert!(
            name_el.absolute_position().y < name_y_before - 50.0,
            "explicit Save must scroll viewport to off-screen offending field (before={name_y_before}, after={})",
            name_el.absolute_position().y
        );
        edited_field.set(-1);
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "9".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "9".into() });
        update_timers_and_animations();
        assert_eq!(
            edited_field.get(),
            num_idx as i32,
            "explicit Save must move focus to offending Interval field"
        );
    }
    #[test]
    fn r15_reconcile_live_region_recovery_descriptions_per_state_hints_and_stable_height_en_and_ar() {
        use i_slint_backend_testing::{AccessibleLiveness, AccessibleRole, ElementHandle};
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        for (lang, label) in [(crate::i18n::Lang::En, "en"), (crate::i18n::Lang::Ar, "ar")] {
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            let mut cfg = v.store.config("a").unwrap();
            cfg["provider"] = json!("outlook");
            v.store.save_config("a", &cfg).unwrap();
            v.w.accounts[0].provider = "outlook".into();
            v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
            v.ui.show().unwrap();
            v.command("Rules").unwrap();
            v.run(Lane::List);
            let existing = json!({
                "id": "r-old",
                "displayName": "Existing",
                "isEnabled": true,
                "sequence": 1,
                "conditions": {"subjectContains": ["old"]},
                "actions": {"markAsRead": true}
            });
            v.w.server_result(
                "a",
                Ok(json!({
                    "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                    "rules": [existing]
                })),
                &v.ui,
            );
            v.run(Lane::List);
            let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
            v.w.pick(hdr_idx, &v.ui).unwrap();
            v.command("New").unwrap();
            update_timers_and_animations();
            let _ = v.ui.window().take_snapshot();

            let slot_height = |ui: &Desktop| -> f32 {
                ElementHandle::find_by_element_id(ui, "Desktop::rule-status-slot")
                    .next()
                    .expect("rule-status-slot must exist")
                    .size()
                    .height
            };
            let live_el = |ui: &Desktop| -> ElementHandle {
                ElementHandle::find_by_element_id(ui, "Desktop::rule-status-live")
                    .next()
                    .expect("rule-status-live must exist")
            };

            // State 0: ordinary empty editor.
            let h_ordinary = slot_height(&v.ui);
            assert!(h_ordinary >= 70.0, "{label}: reserved status slot too short: {h_ordinary}");
            assert_eq!(
                live_el(&v.ui).accessible_live_region(),
                Some(AccessibleLiveness::Polite),
                "{label}: reconcile status region must be a polite live region"
            );

            // State 1: progress (uncertain create).
            v.w.edit_field(0, "Live Rule".into(), &v.ui);
            if v.w.fields.len() > 1 {
                v.w.edit_field(1, "live".into(), &v.ui);
            }
            let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
            let req1 = v
                .w
                .finish_server_rule(
                    "a",
                    None,
                    true,
                    Ok(json!({
                        "outcomeUnknown": true,
                        "singleActive": false,
                        "scriptId": "",
                        "detail": "HTTP 504",
                        "needsConsent": false,
                        "capabilities": {"graph": true, "reorder": true},
                        "conflict": false
                    })),
                    &v.ui,
                )
                .unwrap();
            update_timers_and_animations();
            let _ = v.ui.window().take_snapshot();
            let check_slot_height = |ui: &Desktop, state: &str, h_state: f32| {
                if lang == crate::i18n::Lang::En {
                    assert!(
                        (h_state - h_ordinary).abs() < 0.5,
                        "{label}: status slot height changed on {state}: ordinary={h_ordinary} {state}={h_state}"
                    );
                } else {
                    assert!(
                        h_state >= h_ordinary - 0.5,
                        "{label}: status slot shrank on {state}: ordinary={h_ordinary} {state}={h_state}"
                    );
                }
                let slot = ElementHandle::find_by_element_id(ui, "Desktop::rule-status-slot").next().unwrap();
                let slot_top = slot.absolute_position().y;
                let slot_bottom = slot_top + slot.size().height;
                let primary = ElementHandle::find_by_element_id(ui, "Desktop::rule-status-primary").next().unwrap();
                let hint = ElementHandle::find_by_element_id(ui, "Desktop::rule-status-hint").next().unwrap();
                assert!(
                    primary.absolute_position().y >= slot_top - 0.5
                        && hint.absolute_position().y + hint.size().height <= slot_bottom + 0.5,
                    "{label}/{state}: labels overflow slot (slot={slot_top}..{slot_bottom}, primary={}..{}, hint={}..{})",
                    primary.absolute_position().y,
                    primary.absolute_position().y + primary.size().height,
                    hint.absolute_position().y,
                    hint.absolute_position().y + hint.size().height,
                );
                let actions_top = ElementHandle::find_by_element_id(ui, "Desktop::form-action-btn")
                    .map(|e| e.absolute_position().y)
                    .fold(f32::INFINITY, f32::min);
                assert!(actions_top.is_finite(), "{label}/{state}: modal action buttons must be present");
                assert!(
                    slot_bottom <= actions_top + 0.5,
                    "{label}/{state}: status slot ({slot_bottom}) overlaps actions row ({actions_top})"
                );
            };
            let h_progress = slot_height(&v.ui);
            check_slot_height(&v.ui, "progress", h_progress);
            let prog_hint = v.ui.get_rule_reconcile_hint().to_string();
            let prog_expected = format!("{} {}", v.ui.get_rule_reconcile_text(), prog_hint);
            assert_eq!(
                prog_hint,
                crate::i18n::tr_str("Editing is paused while Bareed checks whether the rule was created."),
                "{label}: progress lock hint mismatch"
            );
            assert_eq!(live_el(&v.ui).accessible_label().as_deref(), Some(prog_expected.as_str()));
            let modal_action = |ui: &Desktop, lbl: &str| -> ElementHandle {
                ElementHandle::find_by_element_id(ui, "Desktop::form-action-btn")
                    .find(|e| {
                        e.accessible_role() == Some(AccessibleRole::Button)
                            && e.accessible_label().as_deref() == Some(lbl)
                    })
                    .unwrap_or_else(|| panic!("{label}: modal action button {lbl:?} must exist"))
            };
            let refresh_lbl = crate::i18n::tr_str("Refresh");
            let refresh_prog = modal_action(&v.ui, &refresh_lbl);
            assert_eq!(
                refresh_prog.accessible_description().as_deref(),
                Some(prog_expected.as_str()),
                "{label}: Refresh button must carry progress status + hint description"
            );

            // State 2: failure + collapsed Details.
            let op1 = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: req1["reconcileToken"].as_u64(),
                reconcile_gen: req1["reconcileGen"].as_u64(),
                ..Default::default()
            };
            v.w.finish_server_rule("a", Some(&op1), true, Err("HTTP 503 Service Unavailable".into()), &v.ui);
            update_timers_and_animations();
            let _ = v.ui.window().take_snapshot();
            let h_error = slot_height(&v.ui);
            check_slot_height(&v.ui, "error+Details", h_error);
            let err_hint = v.ui.get_rule_reconcile_hint().to_string();
            assert_ne!(err_hint, prog_hint, "{label}: error lock hint must differ from progress checking hint");
            assert_eq!(
                err_hint,
                crate::i18n::tr_str("Editing is paused until Refresh confirms whether the rule was created."),
                "{label}: error lock hint mismatch"
            );
            let err_expected = format!("{} {}", v.ui.get_rule_reconcile_text(), err_hint);
            assert_eq!(live_el(&v.ui).accessible_label().as_deref(), Some(err_expected.as_str()));
            let refresh_err = modal_action(&v.ui, &refresh_lbl);
            assert_eq!(
                refresh_err.accessible_description().as_deref(),
                Some(err_expected.as_str()),
                "{label}: Refresh button description must update to failure status + error hint"
            );

            // State 3: consent (warning).
            let req2 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
            let op2 = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: req2["reconcileToken"].as_u64(),
                reconcile_gen: req2["reconcileGen"].as_u64(),
                ..Default::default()
            };
            v.w.finish_server_rule(
                "a",
                Some(&op2),
                true,
                Ok(json!({
                    "notApplied": true,
                    "needsConsent": true,
                    "detail": crate::server_rules::CONSENT,
                    "conflict": false
                })),
                &v.ui,
            );
            update_timers_and_animations();
            let _ = v.ui.window().take_snapshot();
            let h_consent = slot_height(&v.ui);
            check_slot_height(&v.ui, "consent", h_consent);
            let consent_hint = v.ui.get_rule_reconcile_hint().to_string();
            assert_eq!(
                consent_hint,
                crate::i18n::tr_str("Editing is paused until you reconnect and Bareed checks whether the rule was created."),
                "{label}: consent lock hint mismatch"
            );
            let consent_expected = format!("{} {}", v.ui.get_rule_reconcile_text(), consent_hint);
            assert_eq!(live_el(&v.ui).accessible_label().as_deref(), Some(consent_expected.as_str()));
            let reconnect_lbl = crate::i18n::tr_str("Reconnect");
            let reconnect_btn = modal_action(&v.ui, &reconnect_lbl);
            assert_eq!(
                reconnect_btn.accessible_description().as_deref(),
                Some(consent_expected.as_str()),
                "{label}: Reconnect button must carry consent status + reconnect hint description"
            );
        }
    }
    #[test]
    fn r15_late_error_and_consent_after_timeout_are_ignored_without_stealing_focus_or_details() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let existing = json!({
            "id": "r-old",
            "displayName": "Existing",
            "isEnabled": true,
            "sequence": 1,
            "conditions": {"subjectContains": ["old"]},
            "actions": {"markAsRead": true}
        });
        let base_list = json!({
            "capabilities": {"graph": true, "reorder": true, "singleActive": false},
            "rules": [existing]
        });
        v.w.server_result("a", Ok(base_list.clone()), &v.ui);
        v.run(Lane::List);
        let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
        v.w.pick(hdr_idx, &v.ui).unwrap();
        v.command("New").unwrap();
        v.w.edit_field(0, "Timeout Rule".into(), &v.ui);
        if v.w.fields.len() > 1 {
            v.w.edit_field(1, "timeout".into(), &v.ui);
        }
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        let req_a = v
            .w
            .finish_server_rule(
                "a",
                None,
                true,
                Ok(json!({
                    "outcomeUnknown": true,
                    "singleActive": false,
                    "scriptId": "",
                    "detail": "HTTP 504",
                    "needsConsent": false,
                    "capabilities": {"graph": true, "reorder": true},
                    "conflict": false
                })),
                &v.ui,
            )
            .unwrap();
        let tok_a = req_a["reconcileToken"].as_u64().unwrap();
        let gen = req_a["reconcileGen"].as_u64().unwrap();
        let op_a = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: Some(tok_a),
            reconcile_gen: Some(gen),
            ..Default::default()
        };

        // 30s timeout fires -> clears active reconcile_token while keeping reconcile_floor.
        assert!(v.w.timeout_pending_create_reconcile("a", tok_a, &v.ui));
        let tick_after_timeout = v.ui.get_form_focus_tick();
        v.ui.set_status_details("Sentinel details".into());

        // 1. Late error for timed-out tok_a MUST be ignored (no focus jump, no Details overwrite).
        v.w.finish_server_rule("a", Some(&op_a), true, Err("late socket reset".into()), &v.ui);
        assert_eq!(
            v.ui.get_form_focus_tick(),
            tick_after_timeout,
            "late error after timeout must not steal focus"
        );
        assert_eq!(
            v.ui.get_status_details().as_str(),
            "Sentinel details",
            "late error after timeout must not rewrite Details"
        );

        // 2. Late consent for timed-out tok_a MUST be ignored (no focus jump, no Reconnect hijack).
        v.w.finish_server_rule(
            "a",
            Some(&op_a),
            true,
            Ok(json!({
                "notApplied": true,
                "needsConsent": true,
                "detail": crate::server_rules::CONSENT,
                "conflict": false
            })),
            &v.ui,
        );
        assert_eq!(
            v.ui.get_form_focus_tick(),
            tick_after_timeout,
            "late consent after timeout must not steal focus"
        );
        assert!(
            v.ui.get_form_actions().iter().any(|a| a.as_str() == "Refresh"),
            "late consent after timeout must not switch actions to Reconnect"
        );
        assert!(!v.ui.get_form_actions().iter().any(|a| a.as_str() == "Reconnect"));

        // 3. Contrast: late successful list for tok_a (>= floor) WITHOUT the rule counts as 1st missing check,
        // and a 2nd Refresh missing check resolves missing and restores Save.
        v.w.finish_server_rule("a", Some(&op_a), true, Ok(base_list.clone()), &v.ui);
        assert!(
            !v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
            "1st missing list keeps Save locked pending 2nd confirmation"
        );
        let req_b = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
        let op_b = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: req_b["reconcileToken"].as_u64(),
            reconcile_gen: req_b["reconcileGen"].as_u64(),
            ..Default::default()
        };
        v.w.finish_server_rule("a", Some(&op_b), true, Ok(base_list), &v.ui);
        assert!(v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));
        assert!(!v.ui.get_rule_conflict_active());
    }
    #[test]
    fn r16_successful_but_stale_reload_enters_confirmed_pending_appearance_and_selects_without_editor() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let cases = [
            (
                "outlook",
                json!({"graph": true, "reorder": true, "singleActive": false}),
                json!({"id": "r-old", "displayName": "Old", "isEnabled": true, "sequence": 1, "conditions": {"subjectContains": ["old"]}, "actions": {"markAsRead": true}}),
                "r-graph-stale",
                json!({"id": "r-graph-stale", "displayName": "Lag Rule", "isEnabled": true, "sequence": 2, "conditions": {"subjectContains": ["lag"]}, "actions": {"markAsRead": true}}),
            ),
            (
                "proton-native",
                json!({"sieve": "fileinto", "singleActive": false, "checkScript": true}),
                json!({"ID": "pf-old", "Name": "Old", "Status": 1, "Sieve": "keep;", "Version": 2, "Priority": 1}),
                "pf-stale-1",
                json!({"ID": "pf-stale-1", "Name": "Lag Rule", "Status": 1, "Sieve": "keep;", "Version": 2, "Priority": 2}),
            ),
            (
                "imap",
                json!({"sieve": "fileinto", "singleActive": true, "checkScript": true}),
                json!({"id": "old", "enabled": false, "script": "keep;", "structured": true}),
                "lag-script",
                json!({"id": "lag-script", "enabled": false, "script": "keep;", "structured": true}),
            ),
        ];
        for (provider, caps, existing, new_id, new_rule) in cases {
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            let mut cfg = v.store.config("a").unwrap();
            cfg["provider"] = json!(provider);
            v.store.save_config("a", &cfg).unwrap();
            v.w.accounts[0].provider = provider.into();
            v.command("Rules").unwrap();
            v.run(Lane::List);
            v.w.server_result(
                "a",
                Ok(json!({"capabilities": caps, "rules": [existing]})),
                &v.ui,
            );
            v.run(Lane::List);
            let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
            v.w.pick(hdr_idx, &v.ui).unwrap();
            v.command("New").unwrap();
            let name_idx = v.w.fields.iter().position(|f| f.label.contains("Rule name")).unwrap();
            v.w.edit_field(name_idx, if provider == "imap" { new_id } else { "Lag Rule" }.into(), &v.ui);
            for i in 0..v.w.fields.len() {
                if i != name_idx && !v.w.fields[i].heading && v.w.fields[i].choices.row_count() == 0 && v.w.fields[i].value.is_empty() {
                    v.w.edit_field(i, "lag".into(), &v.ui);
                }
            }
            let req = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
            assert_eq!(req["change"]["kind"], "create", "{provider}");

            // Immediate reload succeeds with a STALE list lacking `new_id`, while carrying createdId.
            let follow = v.w.finish_server_rule(
                "a",
                None,
                true,
                Ok(json!({
                    "created": true,
                    "createdId": new_id,
                    "capabilities": caps,
                    "rules": [existing],
                    "conflict": false
                })),
                &v.ui,
            );
            assert!(follow.is_none(), "{provider}: stale reload waits for user Refresh");
            assert!(!v.ui.get_form().is_empty(), "{provider}: stale reload must NOT close editor");
            assert!(v.ui.get_rule_conflict_active(), "{provider}: stale reload must lock fields");
            assert!(
                !v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
                "{provider}: Save must be locked on stale confirmed create"
            );
            assert!(
                v.ui.get_form_actions().iter().any(|a| a.as_str() == "Refresh"),
                "{provider}: Refresh must be shown"
            );
            assert!(
                v.ui.get_form_actions().iter().any(|a| a.as_str() == "Cancel"),
                "{provider}: Cancel must be shown"
            );
            assert!(
                v.w.submit_server("Save", &v.ui).unwrap().is_none(),
                "{provider}: duplicate Save must be blocked"
            );
            assert_eq!(v.ui.get_rule_reconcile_kind().as_str(), "warning", "{provider}");
            assert!(
                v.ui.get_rule_reconcile_text().contains("hasn't appeared on the server yet"),
                "{provider}: unexpected reconcile text: {}",
                v.ui.get_rule_reconcile_text()
            );

            // User clicks Refresh and receives list containing `new_id` -> closes and selects it.
            let refresh_req = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
            let op = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: refresh_req["reconcileToken"].as_u64(),
                reconcile_gen: refresh_req["reconcileGen"].as_u64(),
                ..Default::default()
            };
            v.w.finish_server_rule(
                "a",
                Some(&op),
                true,
                Ok(json!({"capabilities": caps, "rules": [existing, new_rule]})),
                &v.ui,
            );
            v.run(Lane::List);
            assert!(v.ui.get_form().is_empty(), "{provider}: appearing id must close editor");
            assert_eq!(v.w.row_id, format!("@rules/a/{new_id}"), "{provider}");

            // P3-b: Confirmed create reply arriving with NO editor pending selects the created rule.
            v.w.row_id = "@rules/a".into();
            v.w.finish_server_rule(
                "a",
                None,
                true,
                Ok(json!({
                    "created": true,
                    "createdId": new_id,
                    "capabilities": caps,
                    "rules": [existing, new_rule],
                    "conflict": false
                })),
                &v.ui,
            );
            v.run(Lane::List);
            assert_eq!(
                v.w.row_id,
                format!("@rules/a/{new_id}"),
                "{provider}: confirmed create without pending editor must select created rule"
            );
        }
    }
    #[test]
    fn r16_arabic_wrapped_confirmed_error_with_details_fits_slot_without_overlapping_actions() {
        use i_slint_backend_testing::ElementHandle;
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        v.ui.window().set_size(slint::PhysicalSize::new(640, 760));
        v.ui.show().unwrap();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let existing = json!({
            "id": "r-old",
            "displayName": "Existing",
            "isEnabled": true,
            "sequence": 1,
            "conditions": {"subjectContains": ["old"]},
            "actions": {"markAsRead": true}
        });
        v.w.server_result(
            "a",
            Ok(json!({"capabilities": {"graph": true, "reorder": true, "singleActive": false}, "rules": [existing]})),
            &v.ui,
        );
        v.run(Lane::List);
        let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
        v.w.pick(hdr_idx, &v.ui).unwrap();
        v.command("New").unwrap();
        v.w.edit_field(0, "AR Rule".into(), &v.ui);
        if v.w.fields.len() > 1 {
            v.w.edit_field(1, "ar".into(), &v.ui);
        }
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        let req = v
            .w
            .finish_server_rule(
                "a",
                None,
                true,
                Ok(json!({
                    "createConfirmed": true,
                    "createdId": "r-ar-err",
                    "detail": "HTTP 503 Service Unavailable",
                    "needsConsent": false,
                    "capabilities": {"graph": true, "reorder": true},
                    "conflict": false
                })),
                &v.ui,
            )
            .unwrap();
        let op = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: req["reconcileToken"].as_u64(),
            reconcile_gen: req["reconcileGen"].as_u64(),
            ..Default::default()
        };
        v.w.finish_server_rule("a", Some(&op), true, Err("HTTP 503 Service Unavailable".into()), &v.ui);
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();

        assert!(!v.ui.get_status_details().is_empty(), "Details button must be visible");
        let slot = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-slot")
            .next()
            .expect("rule-status-slot must exist");
        let primary = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-primary")
            .next()
            .expect("rule-status-primary must exist");
        let hint = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-hint")
            .next()
            .expect("rule-status-hint must exist");
        let slot_top = slot.absolute_position().y;
        let slot_h = slot.size().height;
        let slot_bottom = slot_top + slot_h;
        let inner_h = primary.size().height + hint.size().height + 2.0;
        assert!(
            inner_h <= slot_h + 0.5,
            "AR wrapped confirmed-error inner height ({inner_h}) must fit inside slot height ({slot_h})"
        );
        assert!(
            primary.absolute_position().y >= slot_top - 0.5
                && hint.absolute_position().y + hint.size().height <= slot_bottom + 0.5,
            "AR labels spill outside slot: slot={slot_top}..{slot_bottom}, primary={}..{}, hint={}..{}",
            primary.absolute_position().y,
            primary.absolute_position().y + primary.size().height,
            hint.absolute_position().y,
            hint.absolute_position().y + hint.size().height
        );
        let actions_top = ElementHandle::find_by_element_id(&v.ui, "Desktop::form-action-btn")
            .map(|e| e.absolute_position().y)
            .fold(f32::INFINITY, f32::min);
        assert!(actions_top.is_finite(), "modal action buttons must be present");
        assert!(
            slot_bottom <= actions_top + 0.5,
            "AR status slot bottom ({slot_bottom}) must not overlap action row ({actions_top})"
        );
    }
    #[test]
    fn r16_reconnect_shows_sign_in_progress_and_errors_keeps_confirmed_wording_and_skips_countdown_chatter_en_ar() {
        use i_slint_backend_testing::ElementHandle;
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        for (lang, base_label) in [(crate::i18n::Lang::En, "en"), (crate::i18n::Lang::Ar, "ar")] {
            for dark in [false, true] {
                let label = format!("{base_label}/{}", if dark { "dark" } else { "light" });
                let _lang = crate::i18n::test_support::ScopedLang::new(lang);
                let mut v = View::new(false, &[]);
                crate::i18n::apply_ui_lang(&v.ui);
                v.ui.set_dark(dark);
                let mut cfg = v.store.config("a").unwrap();
                cfg["provider"] = json!("outlook");
                v.store.save_config("a", &cfg).unwrap();
                v.w.accounts[0].provider = "outlook".into();
                let win_size = if lang == crate::i18n::Lang::Ar {
                    slint::PhysicalSize::new(640, 760)
                } else {
                    slint::PhysicalSize::new(1100, 820)
                };
                v.ui.window().set_size(win_size);
                v.ui.show().unwrap();
                let assert_reconnect_geometry = |ui: &Desktop, phase: &str| {
                    let slot = ElementHandle::find_by_element_id(ui, "Desktop::rule-status-slot")
                        .next()
                        .unwrap_or_else(|| panic!("{label}/{phase}: rule-status-slot must exist"));
                    let primary = ElementHandle::find_by_element_id(ui, "Desktop::rule-status-primary")
                        .next()
                        .unwrap_or_else(|| panic!("{label}/{phase}: rule-status-primary must exist"));
                    let sign_in = ElementHandle::find_by_element_id(ui, "Desktop::rule-status-sign-in")
                        .next()
                        .unwrap_or_else(|| panic!("{label}/{phase}: rule-status-sign-in must exist"));
                    let hint = ElementHandle::find_by_element_id(ui, "Desktop::rule-status-hint")
                        .next()
                        .unwrap_or_else(|| panic!("{label}/{phase}: rule-status-hint must exist"));
                    let slot_top = slot.absolute_position().y;
                    let slot_bottom = slot_top + slot.size().height;
                    let p_top = primary.absolute_position().y;
                    let p_bottom = p_top + primary.size().height;
                    let s_top = sign_in.absolute_position().y;
                    let s_bottom = s_top + sign_in.size().height;
                    let h_top = hint.absolute_position().y;
                    let h_bottom = h_top + hint.size().height;
                    assert!(
                        p_top >= slot_top - 0.5
                            && p_bottom <= s_top + 0.5
                            && s_bottom <= h_top + 0.5
                            && h_bottom <= slot_bottom + 0.5,
                        "{label}/{phase}: reconnect labels spill or overlap inside slot (slot={slot_top}..{slot_bottom}, primary={p_top}..{p_bottom}, sign_in={s_top}..{s_bottom}, hint={h_top}..{h_bottom})"
                    );
                    let actions_top = ElementHandle::find_by_element_id(ui, "Desktop::form-action-btn")
                        .map(|e| e.absolute_position().y)
                        .fold(f32::INFINITY, f32::min);
                    assert!(actions_top.is_finite(), "{label}/{phase}: modal action buttons must be present");
                    assert!(
                        slot_bottom <= actions_top + 0.5,
                        "{label}/{phase}: status slot ({slot_bottom}) overlaps actions row ({actions_top})"
                    );
                };
                v.command("Rules").unwrap();
                v.run(Lane::List);
                let existing = json!({
                    "id": "r-old",
                    "displayName": "Existing",
                    "isEnabled": true,
                    "sequence": 1,
                    "conditions": {"subjectContains": ["old"]},
                    "actions": {"markAsRead": true}
                });
                v.w.server_result(
                    "a",
                    Ok(json!({"capabilities": {"graph": true, "reorder": true, "singleActive": false}, "rules": [existing]})),
                    &v.ui,
                );
                v.run(Lane::List);
                let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
                v.w.pick(hdr_idx, &v.ui).unwrap();
                v.command("New").unwrap();
                v.w.edit_field(0, "Consent Created".into(), &v.ui);
                if v.w.fields.len() > 1 {
                    v.w.edit_field(1, "cc".into(), &v.ui);
                }
                let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
                let _ = v.w.finish_server_rule(
                    "a",
                    None,
                    true,
                    Ok(json!({
                        "createConfirmed": true,
                        "createdId": "r-conf-consent",
                        "detail": crate::server_rules::CONSENT,
                        "needsConsent": true,
                        "capabilities": {"graph": true, "reorder": true},
                        "conflict": false
                    })),
                    &v.ui,
                );
                update_timers_and_animations();
                let _ = v.ui.window().take_snapshot();

                let confirmed_consent =
                    crate::i18n::tr_str("Rule created. Reconnect this account to refresh server rules.");
                assert_eq!(
                    v.ui.get_rule_reconcile_text().as_str(),
                    confirmed_consent,
                    "{label}: confirmed create consent must state that the rule was created"
                );

                // Begin Reconnect -> browser progress is visibly shown in the slot and announced once.
                assert!(v.w.begin_sign_in(&v.ui));
                let form_v = v.w.form_version;
                update_timers_and_animations();
                let _ = v.ui.window().take_snapshot();
                let sign_in_el = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-sign-in")
                    .next()
                    .unwrap_or_else(|| panic!("{label}: sign-in progress must be visible inside rule-status-slot"));
                assert!(sign_in_el.size().height > 0.0, "{label}: sign-in label must have non-zero height");
                assert_reconnect_geometry(&v.ui, "reconnect-progress");
                let waiting = crate::i18n::tr_str("Waiting for sign-in in your browser. Choose Cancel to stop.");
                assert_eq!(v.ui.get_sign_in_status().as_str(), waiting, "{label}");
                let live_waiting = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-live")
                    .next()
                    .unwrap()
                    .accessible_label()
                    .unwrap_or_default();
                assert!(
                    live_waiting.contains(&confirmed_consent) && live_waiting.contains(&waiting),
                    "{label}: live region must include confirmed headline and sign-in instruction, got: {live_waiting:?}"
                );

                // Countdown ticks update visible status every second but announce ONCE (no per-second chatter).
                crate::update_sign_in_countdown(&v.ui, 12);
                update_timers_and_animations();
                let _ = v.ui.window().take_snapshot();
                assert_reconnect_geometry(&v.ui, "reconnect-countdown");
                assert!(v.ui.get_sign_in_status().contains("12"), "{label}");
                let checking_once =
                    crate::i18n::tr_str("Browser sign-in received. Checking your mailbox...");
                let live_tick_12 = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-live")
                    .next()
                    .unwrap()
                    .accessible_label()
                    .unwrap_or_default();
                assert!(
                    live_tick_12.contains(&confirmed_consent) && live_tick_12.contains(&checking_once),
                    "{label}: live region must announce checking state once, got: {live_tick_12:?}"
                );
                assert!(
                    !live_tick_12.contains("12"),
                    "{label}: live region must not embed countdown seconds: {live_tick_12:?}"
                );

                crate::update_sign_in_countdown(&v.ui, 11);
                crate::update_sign_in_countdown(&v.ui, 10);
                update_timers_and_animations();
                let _ = v.ui.window().take_snapshot();
                assert!(v.ui.get_sign_in_status().contains("10"), "{label}");
                let live_tick_10 = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-live")
                    .next()
                    .unwrap()
                    .accessible_label()
                    .unwrap_or_default();
                assert_eq!(
                    live_tick_10, live_tick_12,
                    "{label}: countdown ticks must NOT change live-region announcement"
                );

                // Auth failure during Reconnect is visibly shown and announced alongside confirmed headline.
                assert!(v.w.finish_sign_in(form_v, Err("Browser closed".into()), &v.ui).is_none());
                update_timers_and_animations();
                let _ = v.ui.window().take_snapshot();
                let err_el = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-sign-in")
                    .next()
                    .unwrap_or_else(|| panic!("{label}: sign-in error must be visible inside rule-status-slot"));
                assert!(err_el.size().height > 0.0, "{label}");
                assert_reconnect_geometry(&v.ui, "reconnect-failure");
                assert_eq!(v.ui.get_rule_reconcile_text().as_str(), confirmed_consent, "{label}");
                let live_err = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-live")
                    .next()
                    .unwrap()
                    .accessible_label()
                    .unwrap_or_default();
                assert!(
                    live_err.contains(&confirmed_consent) && live_err.contains("Browser closed"),
                    "{label}: live region must announce auth failure alongside confirmed headline, got: {live_err:?}"
                );
            }
        }
    }
    #[test]
    fn r16_rebuilding_fields_after_prior_explicit_save_error_does_not_steal_focus_on_passive_error() {
        use i_slint_backend_testing::ElementHandle;
        use slint::{
            ComponentHandle,
            platform::{PointerEventButton, WindowEvent, update_timers_and_animations},
        };
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
        v.ui.show().unwrap();
        let edited_field = std::rc::Rc::new(std::cell::Cell::new(-1i32));
        let edited_field_c = edited_field.clone();
        v.ui.on_change_field(move |idx, _| edited_field_c.set(idx));
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let script = r#"require ["vacation","vacation-seconds"]; vacation :seconds 3600 "out";"#;
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "vacation vacation-seconds fileinto", "singleActive": true, "checkScript": true},
                "rules": [{"id": "ooo", "enabled": false, "script": script, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "ooo").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Duplicate").unwrap();
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();

        let name_idx = v.w.fields.iter().position(|f| f.label.trim() == "Rule name").unwrap();
        let num_idx = v.w.fields.iter().position(|f| f.label.trim() == "Interval").unwrap();
        let name_label = v.w.fields[name_idx].label.to_string();

        // 1. Trigger an earlier explicit Save error on Rule name (y=0, stays scrolled at top) ->
        // consumes one-shot focus flag while leaving rule_error_focus > 0.
        v.w.edit_field(name_idx, "".into(), &v.ui);
        assert!(v.w.submit_server("Save", &v.ui).is_err());
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();
        assert!(v.ui.get_rule_error_focus() > 0);
        assert!(
            !v.ui.get_rule_error_focus_pending(),
            "one-shot focus flag must clear after focusing offending field"
        );

        // 2. Keep focus on Rule name, enter an invalid number in Interval, and trigger passive check.
        let name_el = ElementHandle::find_by_accessible_label(&v.ui, &name_label)
            .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::TextInput))
            .expect("Rule name LineEdit must remain visible at top of ScrollView");
        name_el.mock_single_click(PointerEventButton::Left);
        update_timers_and_animations();
        edited_field.set(-1);
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "A".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "A".into() });
        update_timers_and_animations();
        assert_eq!(edited_field.get(), name_idx as i32, "Rule name must hold focus before rebuild");

        v.w.edit_field(num_idx, "abc".into(), &v.ui);
        let rev = v.w.rule_edited(num_idx as i32, &v.ui).unwrap();
        let _ = v.w.rule_check(rev, &v.ui);
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();
        assert_eq!(v.ui.get_rule_error_index(), num_idx as i32);
        assert!(!v.ui.get_rule_error().is_empty());

        // 3. Add a line and recreate the offending Interval LineEdit in-place while the passive error
        // is showing (keeping Rule name alive): Interval's `init` must NOT steal focus from Rule name.
        let fields_model = v.ui.get_fields();
        let vec_model = fields_model
            .as_any()
            .downcast_ref::<slint::VecModel<Field>>()
            .expect("fields model must be VecModel");
        vec_model.push(field("Extra line", String::new()));
        let mut swapped = v.w.fields[num_idx].clone();
        swapped.choices = strings(&["opt"]);
        vec_model.set_row_data(num_idx, swapped);
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();
        vec_model.set_row_data(num_idx, v.w.fields[num_idx].clone());
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();

        edited_field.set(-1);
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "Z".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "Z".into() });
        update_timers_and_animations();
        assert_eq!(
            edited_field.get(),
            name_idx as i32,
            "Rule name must still receive the keystroke after adding a line and recreating Interval"
        );
    }
    #[test]
    fn r16_unconfirmed_create_requires_two_consecutive_missing_lists_before_reenabling_save() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        for appears_on_second in [true, false] {
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            let mut cfg = v.store.config("a").unwrap();
            cfg["provider"] = json!("outlook");
            v.store.save_config("a", &cfg).unwrap();
            v.w.accounts[0].provider = "outlook".into();
            v.command("Rules").unwrap();
            v.run(Lane::List);
            let existing = json!({
                "id": "r-old",
                "displayName": "Old",
                "isEnabled": true,
                "sequence": 1,
                "conditions": {"subjectContains": ["old"]},
                "actions": {"markAsRead": true}
            });
            let list_without = json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [existing]
            });
            v.w.server_result("a", Ok(list_without.clone()), &v.ui);
            v.run(Lane::List);
            let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
            v.w.pick(hdr_idx, &v.ui).unwrap();
            v.command("New").unwrap();
            v.w.edit_field(0, "Lag Unconfirmed".into(), &v.ui);
            if v.w.fields.len() > 1 {
                v.w.edit_field(1, "lag".into(), &v.ui);
            }
            let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
            let req1 = v
                .w
                .finish_server_rule(
                    "a",
                    None,
                    true,
                    Ok(json!({
                        "outcomeUnknown": true,
                        "singleActive": false,
                        "scriptId": "",
                        "detail": "Microsoft Graph returned HTTP 504.",
                        "needsConsent": false,
                        "capabilities": {"graph": true, "reorder": true},
                        "conflict": false
                    })),
                    &v.ui,
                )
                .unwrap();
            let op1 = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: req1["reconcileToken"].as_u64(),
                reconcile_gen: req1["reconcileGen"].as_u64(),
                ..Default::default()
            };

            // 1st missing list MUST NOT re-enable Save immediately.
            v.w.finish_server_rule("a", Some(&op1), true, Ok(list_without.clone()), &v.ui);
            assert!(!v.ui.get_form().is_empty());
            assert!(v.ui.get_rule_conflict_active(), "1st missing list must keep fields locked");
            assert!(
                !v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
                "1st missing list must NOT re-enable Save"
            );
            assert!(v.ui.get_form_actions().iter().any(|a| a.as_str() == "Refresh"));
            assert!(
                v.ui.get_rule_reconcile_text().contains("Refresh once more"),
                "unexpected 1st-missing status: {}",
                v.ui.get_rule_reconcile_text()
            );

            // Replaying the same 1st token cannot satisfy the 2nd check.
            v.w.finish_server_rule("a", Some(&op1), true, Ok(list_without.clone()), &v.ui);
            assert!(
                !v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
                "replayed 1st token must NOT count as 2nd missing list"
            );

            // 2nd Refresh check settles the state.
            let req2 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
            let op2 = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: req2["reconcileToken"].as_u64(),
                reconcile_gen: req2["reconcileGen"].as_u64(),
                ..Default::default()
            };
            if appears_on_second {
                v.w.finish_server_rule(
                    "a",
                    Some(&op2),
                    true,
                    Ok(json!({
                        "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                        "rules": [
                            existing,
                            {"id": "r-lagged-2", "displayName": "Lag Unconfirmed", "isEnabled": true, "sequence": 2}
                        ]
                    })),
                    &v.ui,
                );
                v.run(Lane::List);
                assert!(v.ui.get_form().is_empty(), "rule appearing on 2nd list must close editor");
                assert_eq!(v.w.row_id, "@rules/a/r-lagged-2");
            } else {
                v.w.finish_server_rule("a", Some(&op2), true, Ok(list_without), &v.ui);
                assert!(!v.ui.get_form().is_empty());
                assert!(!v.ui.get_rule_conflict_active(), "2nd missing list must unlock fields");
                assert!(v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));
                assert_eq!(
                    v.ui.get_status().as_str(),
                    "The rule wasn't created. You can save again."
                );
            }
        }
    }
    #[test]
    fn r17_late_create_reply_after_cancel_or_nav_keeps_selection_and_updates_cache() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let r_old = json!({
            "id": "r-old",
            "displayName": "Old",
            "isEnabled": true,
            "sequence": 1,
            "conditions": {"subjectContains": ["old"]},
            "actions": {"markAsRead": true}
        });
        let r_other = json!({
            "id": "r-other",
            "displayName": "Other",
            "isEnabled": true,
            "sequence": 2,
            "conditions": {"subjectContains": ["other"]},
            "actions": {"markAsRead": true}
        });
        let caps = json!({"graph": true, "reorder": true, "singleActive": false});
        v.w.server_result("a", Ok(json!({"capabilities": caps, "rules": [r_old, r_other]})), &v.ui);
        v.run(Lane::List);

        // Case 1: Save -> Cancel -> pick r-other -> late successful reload arrives.
        let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
        v.w.pick(hdr_idx, &v.ui).unwrap();
        v.command("New").unwrap();
        v.w.edit_field(0, "Late Rule".into(), &v.ui);
        if v.w.fields.len() > 1 {
            v.w.edit_field(1, "late".into(), &v.ui);
        }
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        let (view_before, form_before) = (v.w.view_version, v.w.form_version);
        v.w.submit("Cancel", &v.ui).unwrap();
        let other_idx = v.w.entries.iter().position(|e| e.id == "@rules/a/r-other").unwrap();
        v.w.pick(other_idx, &v.ui).unwrap();
        assert_eq!(v.w.row_id, "@rules/a/r-other");

        let r_new = json!({
            "id": "r-new-1",
            "displayName": "Late Rule",
            "isEnabled": true,
            "sequence": 3,
            "conditions": {"subjectContains": ["late"]},
            "actions": {"markAsRead": true}
        });
        let _ = crate::complete_server_rules_job(
            &mut v.w,
            &v.ui,
            "a",
            view_before,
            form_before,
            None,
            Ok(json!({
                "created": true,
                "createdId": "r-new-1",
                "capabilities": caps,
                "rules": [r_old, r_other, r_new],
                "conflict": false
            })),
        );
        v.run(Lane::List);
        assert_eq!(
            v.w.row_id, "@rules/a/r-other",
            "late successful create after Cancel must NOT jump selection away from r-other"
        );
        assert!(
            v.w.entries.iter().any(|e| e.id == "@rules/a/r-new-1"),
            "background cache update must still add r-new-1 to the rules list"
        );
        assert_eq!(
            v.ui.get_status().as_str(),
            "Rule created.",
            "late successful create after Cancel on Rules must show translated status cue"
        );

        // Case 2: Save -> Cancel -> pick r-other -> late confirmed create whose reload failed.
        v.w.pick(hdr_idx, &v.ui).unwrap();
        v.command("New").unwrap();
        v.w.edit_field(0, "Late Fail Reload".into(), &v.ui);
        if v.w.fields.len() > 1 {
            v.w.edit_field(1, "late2".into(), &v.ui);
        }
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        let (view_before2, form_before2) = (v.w.view_version, v.w.form_version);
        v.w.submit("Cancel", &v.ui).unwrap();
        let other_idx = v.w.entries.iter().position(|e| e.id == "@rules/a/r-other").unwrap();
        v.w.pick(other_idx, &v.ui).unwrap();
        let follow = crate::complete_server_rules_job(
            &mut v.w,
            &v.ui,
            "a",
            view_before2,
            form_before2,
            None,
            Ok(json!({
                "createConfirmed": true,
                "createdId": "r-new-2",
                "detail": "HTTP 503",
                "needsConsent": false,
                "capabilities": caps,
                "conflict": false
            })),
        );
        assert_eq!(
            follow.as_ref().and_then(|r| r["backgroundRefresh"].as_bool()),
            Some(true),
            "late confirmed create reload failure must still trigger background refresh"
        );
        assert_eq!(
            v.w.row_id, "@rules/a/r-other",
            "late confirmed create reload failure after Cancel must NOT overwrite row_id"
        );
        assert_eq!(
            v.ui.get_status().as_str(),
            "Rule created.",
            "late confirmed create reload failure after Cancel on Rules must still emit Rule created."
        );

        // Case 3: Navigate to Mail -> late replies (both reload ok and reload failed) must NOT leak
        // a server-rule id into Mail's shared selection state.
        v.command("Mail").unwrap();
        v.run(Lane::List);
        let mail_row_id = v.w.row_id.clone();
        assert!(!mail_row_id.starts_with("@rules/"));
        let _ = crate::complete_server_rules_job(
            &mut v.w,
            &v.ui,
            "a",
            view_before,
            form_before,
            None,
            Ok(json!({
                "created": true,
                "createdId": "r-new-3",
                "capabilities": caps,
                "rules": [r_old, r_other, r_new, {"id": "r-new-3", "displayName": "Nav Rule", "isEnabled": true, "sequence": 4}],
                "conflict": false
            })),
        );
        assert_eq!(v.w.row_id, mail_row_id, "late successful reload in Mail must not set server-rule row_id");
        let _ = crate::complete_server_rules_job(
            &mut v.w,
            &v.ui,
            "a",
            view_before2,
            form_before2,
            None,
            Ok(json!({
                "createConfirmed": true,
                "createdId": "r-new-4",
                "detail": "HTTP 503",
                "needsConsent": false,
                "capabilities": caps,
                "conflict": false
            })),
        );
        assert_eq!(v.w.row_id, mail_row_id, "late confirmed-create reload fail in Mail must not set server-rule row_id");
    }
    #[test]
    fn r17_reconcile_error_or_timeout_resets_consecutive_missing_count() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        for interrupt_by_timeout in [false, true] {
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            let mut cfg = v.store.config("a").unwrap();
            cfg["provider"] = json!("outlook");
            v.store.save_config("a", &cfg).unwrap();
            v.w.accounts[0].provider = "outlook".into();
            v.command("Rules").unwrap();
            v.run(Lane::List);
            let existing = json!({
                "id": "r-old",
                "displayName": "Old",
                "isEnabled": true,
                "sequence": 1,
                "conditions": {"subjectContains": ["old"]},
                "actions": {"markAsRead": true}
            });
            let list_without = json!({
                "capabilities": {"graph": true, "reorder": true, "singleActive": false},
                "rules": [existing]
            });
            v.w.server_result("a", Ok(list_without.clone()), &v.ui);
            v.run(Lane::List);
            let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
            v.w.pick(hdr_idx, &v.ui).unwrap();
            v.command("New").unwrap();
            v.w.edit_field(0, "Consecutive Rule".into(), &v.ui);
            if v.w.fields.len() > 1 {
                v.w.edit_field(1, "cons".into(), &v.ui);
            }
            let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
            let req1 = v
                .w
                .finish_server_rule(
                    "a",
                    None,
                    true,
                    Ok(json!({
                        "outcomeUnknown": true,
                        "singleActive": false,
                        "scriptId": "",
                        "detail": "HTTP 504",
                        "needsConsent": false,
                        "capabilities": {"graph": true, "reorder": true},
                        "conflict": false
                    })),
                    &v.ui,
                )
                .unwrap();
            let op1 = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: req1["reconcileToken"].as_u64(),
                reconcile_gen: req1["reconcileGen"].as_u64(),
                ..Default::default()
            };

            // 1. First missing list (count -> 1, Save stays locked).
            v.w.finish_server_rule("a", Some(&op1), true, Ok(list_without.clone()), &v.ui);
            assert!(!v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));

            // 2. Intervening error or timeout MUST reset consecutive missing count to 0.
            let req2 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
            let tok2 = req2["reconcileToken"].as_u64().unwrap();
            if interrupt_by_timeout {
                assert!(v.w.timeout_pending_create_reconcile("a", tok2, &v.ui));
            } else {
                let op2 = ServerRuleOp {
                    kind: "list".into(),
                    background: true,
                    reconcile_token: Some(tok2),
                    reconcile_gen: req2["reconcileGen"].as_u64(),
                    ..Default::default()
                };
                v.w.finish_server_rule("a", Some(&op2), true, Err("HTTP 503".into()), &v.ui);
            }

            // 3. First missing list AFTER the error/timeout must NOT re-enable Save (count is 1, not 2).
            let req3 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
            let op3 = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: req3["reconcileToken"].as_u64(),
                reconcile_gen: req3["reconcileGen"].as_u64(),
                ..Default::default()
            };
            v.w.finish_server_rule("a", Some(&op3), true, Ok(list_without.clone()), &v.ui);
            assert!(
                !v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
                "timeout={interrupt_by_timeout}: missing list after error/timeout must reset streak to 1 and keep Save locked"
            );
            assert!(v.ui.get_rule_conflict_active());

            // 4. Second consecutive missing list after the error/timeout unlocks Save.
            let req4 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
            let op4 = ServerRuleOp {
                kind: "list".into(),
                background: true,
                reconcile_token: req4["reconcileToken"].as_u64(),
                reconcile_gen: req4["reconcileGen"].as_u64(),
                ..Default::default()
            };
            v.w.finish_server_rule("a", Some(&op4), true, Ok(list_without), &v.ui);
            assert!(
                v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
                "timeout={interrupt_by_timeout}: two consecutive missing lists must restore Save"
            );
            assert!(!v.ui.get_rule_conflict_active());
        }
    }
    #[test]
    fn r17_confirmed_create_missing_from_list_without_editor_sets_pending_status_en_and_ar() {
        for (lang, label) in [(crate::i18n::Lang::En, "en"), (crate::i18n::Lang::Ar, "ar")] {
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            let mut cfg = v.store.config("a").unwrap();
            cfg["provider"] = json!("outlook");
            v.store.save_config("a", &cfg).unwrap();
            v.w.accounts[0].provider = "outlook".into();
            v.command("Rules").unwrap();
            v.run(Lane::List);
            let existing = json!({
                "id": "r-old",
                "displayName": "Old",
                "isEnabled": true,
                "sequence": 1,
                "conditions": {"subjectContains": ["old"]},
                "actions": {"markAsRead": true}
            });
            let caps = json!({"graph": true, "reorder": true, "singleActive": false});
            v.w.server_result("a", Ok(json!({"capabilities": caps, "rules": [existing]})), &v.ui);
            v.run(Lane::List);
            assert!(v.ui.get_form().is_empty(), "{label}: no editor should be pending");

            v.w.finish_server_rule(
                "a",
                None,
                true,
                Ok(json!({
                    "created": true,
                    "createdId": "r-missing-no-editor",
                    "capabilities": caps,
                    "rules": [existing],
                    "conflict": false
                })),
                &v.ui,
            );
            assert_eq!(
                v.ui.get_status().as_str(),
                crate::i18n::tr_str("Rule created, but it hasn't appeared on the server yet."),
                "{label}: confirmed create missing from list without editor must report pending status"
            );
            if lang == crate::i18n::Lang::Ar {
                assert_ne!(
                    v.ui.get_status().as_str(),
                    "Rule created, but it hasn't appeared on the server yet.",
                    "Arabic pending status must be translated, not fallback English"
                );
            }
            // Opus P3-1: created: true WITHOUT createdId and no editor pending must NOT claim pending appearance.
            v.w.finish_server_rule(
                "a",
                None,
                true,
                Ok(json!({
                    "created": true,
                    "capabilities": caps,
                    "rules": [existing],
                    "conflict": false
                })),
                &v.ui,
            );
            assert_eq!(
                v.ui.get_status().as_str(),
                "",
                "{label}: created: true without createdId and no editor must not set pending status"
            );
            // Opus P3-3: late create cue in EN and AR differs from English in AR.
            v.w.finish_server_rule(
                "a",
                None,
                false,
                Ok(json!({
                    "created": true,
                    "createdId": "r-late-cue",
                    "capabilities": caps,
                    "rules": [existing, {"id": "r-late-cue", "displayName": "Late", "isEnabled": true, "sequence": 2}],
                    "conflict": false
                })),
                &v.ui,
            );
            assert_eq!(
                v.ui.get_status().as_str(),
                crate::i18n::tr_str("Rule created."),
                "{label}: late create cue must be localized"
            );
            if lang == crate::i18n::Lang::Ar {
                assert_ne!(
                    v.ui.get_status().as_str(),
                    "Rule created.",
                    "Arabic late create status must be translated"
                );
            }
        }
    }
    #[test]
    fn r18_in_flight_save_locks_rule_fields_and_structure_controls_while_cancel_works() {
        use i_slint_backend_testing::{AccessibleRole, ElementHandle};
        use slint::{
            ComponentHandle,
            platform::{PointerEventButton, WindowEvent, update_timers_and_animations},
        };
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
        v.ui.show().unwrap();
        let edited_field = std::rc::Rc::new(std::cell::Cell::new(-1i32));
        let edited_field_c = edited_field.clone();
        v.ui.on_change_field(move |idx, _| edited_field_c.set(idx));
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let script = r#"require ["fileinto"]; if allof (header :contains "Subject" "old", header :contains "From" "a@x") { fileinto "Archive"; }"#;
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true, "checkScript": true},
                "rules": [{"id": "flt", "enabled": false, "script": script, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "flt").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Duplicate").unwrap();
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();

        let name_idx = v.w.fields.iter().position(|f| f.label.trim() == "Rule name").unwrap();
        let name_label = v.w.fields[name_idx].label.to_string();
        let orig_name = v.w.fields[name_idx].value.to_string();
        let orig_field_count = v.w.fields.len();
        let rem_idx = v.w.fields.iter().position(|f| f.removable).unwrap();

        // Dispatch foreground Save -> sets busy = true while request is in flight.
        let save_res = v.w.submit_server("Save", &v.ui);
        let dispatched = crate::dispatch_for_test(&mut v.w, &v.ui, save_res);
        assert!(dispatched.is_some());
        assert!(v.ui.get_busy(), "foreground Save must set busy");
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();

        // Rule fields and Add/Save buttons must be disabled while Cancel stays enabled.
        let name_el = ElementHandle::find_by_accessible_label(&v.ui, &name_label)
            .find(|e| e.accessible_role() == Some(AccessibleRole::TextInput))
            .expect("Rule name LineEdit must exist");
        assert_eq!(
            name_el.accessible_enabled(),
            Some(false),
            "Rule name field must be locked during in-flight Save"
        );
        let modal_btn = |lbl: &str| {
            ElementHandle::find_by_element_id(&v.ui, "Desktop::form-action-btn")
                .find(|e| e.accessible_role() == Some(AccessibleRole::Button) && e.accessible_label().as_deref() == Some(lbl))
                .unwrap_or_else(|| panic!("modal button {lbl:?} must exist"))
        };
        assert_eq!(modal_btn("Save").accessible_enabled(), Some(false), "Save must be disabled while busy");
        assert_eq!(modal_btn("Add").accessible_enabled(), Some(false), "Add must be disabled while busy");
        assert_eq!(modal_btn("Cancel").accessible_enabled(), Some(true), "Cancel must stay enabled while busy");

        // Attempting to type or programmatically edit/add/remove during in-flight Save is rejected.
        edited_field.set(-1);
        name_el.mock_single_click(PointerEventButton::Left);
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "Q".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "Q".into() });
        update_timers_and_animations();
        assert_eq!(edited_field.get(), -1, "locked field must not emit edits while Save is in flight");

        v.w.edit_field(name_idx, "Lost Edit".into(), &v.ui);
        assert_eq!(v.w.fields[name_idx].value.as_str(), orig_name, "edit_field must reject edits while busy");
        assert!(v.w.rule_edited(name_idx as i32, &v.ui).is_none(), "rule_edited must not advance revision while busy");
        assert!(v.w.submit_server("Add", &v.ui).unwrap().is_none(), "Add must be blocked while busy");
        assert!(v.w.submit_server(&format!("Remove {rem_idx}"), &v.ui).unwrap().is_none(), "Remove must be blocked while busy");
        assert_eq!(v.w.fields.len(), orig_field_count);

        // Cancel remains reachable and closes the editor cleanly.
        v.w.submit("Cancel", &v.ui).unwrap();
        assert!(v.ui.get_form().is_empty(), "Cancel must close editor during in-flight non-destructive Save");
    }
    #[test]
    fn r18_reconnect_rejects_mismatched_microsoft_account_in_worker_and_finish_sign_in_en_ar() {
        use i_slint_backend_testing::ElementHandle;
        use slint::{ComponentHandle, platform::update_timers_and_animations};
        let en_msg = "Sign-in matched a different account. Sign in with the original account.";
        for (lang, base_label) in [(crate::i18n::Lang::En, "en"), (crate::i18n::Lang::Ar, "ar")] {
            for dark in [false, true] {
                let label = format!("{base_label}/{}", if dark { "dark" } else { "light" });
                let _lang = crate::i18n::test_support::ScopedLang::new(lang);
                let mut v = View::new(false, &[]);
                crate::i18n::apply_ui_lang(&v.ui);
                v.ui.set_dark(dark);
                let mut cfg = v.store.config("a").unwrap();
                cfg["provider"] = json!("outlook");
                cfg["email"] = json!("a@outlook.test");
                cfg["homeId"] = json!("home-a");
                v.store.save_config("a", &cfg).unwrap();
                v.w.accounts[0].provider = "outlook".into();
                v.w.accounts[0].email = "a@outlook.test".into();
                let win_size = if lang == crate::i18n::Lang::Ar {
                    slint::PhysicalSize::new(640, 760)
                } else {
                    slint::PhysicalSize::new(1100, 820)
                };
                v.ui.window().set_size(win_size);
                v.ui.show().unwrap();
                v.command("Rules").unwrap();
                v.run(Lane::List);
                let existing = json!({
                    "id": "r-old",
                    "displayName": "Existing",
                    "isEnabled": true,
                    "sequence": 1,
                    "conditions": {"subjectContains": ["old"]},
                    "actions": {"markAsRead": true}
                });
                v.w.server_result(
                    "a",
                    Ok(json!({"capabilities": {"graph": true, "reorder": true, "singleActive": false}, "rules": [existing]})),
                    &v.ui,
                );
                v.run(Lane::List);
                let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
                v.w.pick(hdr_idx, &v.ui).unwrap();
                v.command("New").unwrap();
                v.w.edit_field(0, "Account A Rule".into(), &v.ui);
                if v.w.fields.len() > 1 {
                    v.w.edit_field(1, "acct-a".into(), &v.ui);
                }
                let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
                let _ = v.w.finish_server_rule(
                    "a",
                    None,
                    true,
                    Ok(json!({
                        "createConfirmed": true,
                        "createdId": "r-conf-a",
                        "detail": crate::server_rules::CONSENT,
                        "needsConsent": true,
                        "capabilities": {"graph": true, "reorder": true},
                        "conflict": false
                    })),
                    &v.ui,
                );

                // Reconnect request carries expectedAccount = "a".
                let recon_req = v.w.submit_server("Reconnect", &v.ui).unwrap().unwrap();
                assert_eq!(recon_req["body"]["expectedAccount"], "a", "{label}");

                let expected_err = crate::i18n::tr_str(en_msg);
                if lang == crate::i18n::Lang::Ar {
                    assert_ne!(expected_err, en_msg, "Arabic mismatch error must be translated");
                }

                // 1. Worker/Store layer rejects signing into account B during reconnect for A and does NOT add B.
                let attempt = crate::jobs::SignIn::default();
                let err = attempt
                    .save_for(
                        &v.store,
                        json!({"account": {"provider": "outlook", "email": "b@outlook.test", "homeId": "home-b"}}),
                        Some("a"),
                    )
                    .expect_err("worker save_for must reject mismatched Microsoft account B");
                assert_eq!(err.to_string(), expected_err, "{label}");
                assert_eq!(
                    v.store.accounts().unwrap().len(),
                    1,
                    "{label}: mismatched account B must NOT be added to profile"
                );

                // Matching account A succeeds without adding a duplicate account.
                let attempt_ok = crate::jobs::SignIn::default();
                let saved = attempt_ok
                    .save_for(
                        &v.store,
                        json!({"account": {"provider": "outlook", "email": "a@outlook.test", "homeId": "home-a"}}),
                        Some("a"),
                    )
                    .expect("matching Microsoft account A must succeed");
                assert_eq!(saved["account"], "a", "{label}");
                assert_eq!(v.store.accounts().unwrap().len(), 1, "{label}");

                // 2. Workspace finish_sign_in rejects real {"account":"b"} shape, preserving draft + consent on A.
                assert!(v.w.begin_sign_in(&v.ui));
                let form_v = v.w.form_version;
                let follow = v.w.finish_sign_in(form_v, Ok(json!({"account": "b"})), &v.ui);
                assert!(follow.is_none(), "{label}: mismatched account must not start reconcile on A");
                assert!(!v.ui.get_form().is_empty(), "{label}: draft must stay open");
                assert_eq!(v.w.fields[0].value.as_str(), "Account A Rule", "{label}: draft content must stay intact");
                assert!(v.w.has_pending_create_consent(), "{label}: consent state on A must stay intact");
                assert!(
                    v.ui.get_form_actions().iter().any(|a| a.as_str() == "Reconnect"),
                    "{label}: Reconnect action must remain available"
                );
                assert_eq!(v.ui.get_sign_in_status().as_str(), expected_err, "{label}");
                update_timers_and_animations();
                let _ = v.ui.window().take_snapshot();
                let live_lbl = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-live")
                    .next()
                    .unwrap()
                    .accessible_label()
                    .unwrap_or_default();
                assert!(
                    live_lbl.contains(&expected_err),
                    "{label}: mismatch error must appear in status live region, got: {live_lbl:?}"
                );
                // Slot geometry check in EN/AR light/dark (narrow 640x760 for Arabic): primary, sign-in, hint must fit without overlap.
                let slot = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-slot")
                    .next()
                    .unwrap_or_else(|| panic!("{label}: rule-status-slot must exist"));
                let primary = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-primary")
                    .next()
                    .unwrap_or_else(|| panic!("{label}: rule-status-primary must exist"));
                let sign_in = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-sign-in")
                    .next()
                    .unwrap_or_else(|| panic!("{label}: rule-status-sign-in must exist"));
                let hint = ElementHandle::find_by_element_id(&v.ui, "Desktop::rule-status-hint")
                    .next()
                    .unwrap_or_else(|| panic!("{label}: rule-status-hint must exist"));
                let slot_top = slot.absolute_position().y;
                let slot_bottom = slot_top + slot.size().height;
                let p_top = primary.absolute_position().y;
                let p_bottom = p_top + primary.size().height;
                let s_top = sign_in.absolute_position().y;
                let s_bottom = s_top + sign_in.size().height;
                let h_top = hint.absolute_position().y;
                let h_bottom = h_top + hint.size().height;
                assert!(
                    p_top >= slot_top - 0.5
                        && p_bottom <= s_top + 0.5
                        && s_bottom <= h_top + 0.5
                        && h_bottom <= slot_bottom + 0.5,
                    "{label}: mismatch-error labels spill or overlap inside slot (slot={slot_top}..{slot_bottom}, primary={p_top}..{p_bottom}, sign_in={s_top}..{s_bottom}, hint={h_top}..{h_bottom})"
                );
                let actions_top = ElementHandle::find_by_element_id(&v.ui, "Desktop::form-action-btn")
                    .map(|e| e.absolute_position().y)
                    .fold(f32::INFINITY, f32::min);
                assert!(actions_top.is_finite(), "{label}: modal action buttons must be present");
                assert!(
                    slot_bottom <= actions_top + 0.5,
                    "{label}: status slot ({slot_bottom}) overlaps actions row ({actions_top})"
                );

                // 3. Signing into the matching account A resumes reconcile cleanly.
                assert!(v.w.begin_sign_in(&v.ui));
                let form_v2 = v.w.form_version;
                let (acc, req) = v
                    .w
                    .finish_sign_in(form_v2, Ok(json!({"account": "a"})), &v.ui)
                    .expect("matching account A must resume reconcile");
                assert_eq!(acc, "a", "{label}");
                assert_eq!(req["change"]["kind"], "list", "{label}");
            }
        }
    }
    #[test]
    fn r18_production_add_and_remove_rebuilds_after_save_error_never_steal_focus() {
        use i_slint_backend_testing::ElementHandle;
        use slint::{
            ComponentHandle,
            platform::{PointerEventButton, WindowEvent, update_timers_and_animations},
        };
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
        v.ui.show().unwrap();
        let edited_field = std::rc::Rc::new(std::cell::Cell::new(-1i32));
        let edited_field_c = edited_field.clone();
        v.ui.on_change_field(move |idx, _| edited_field_c.set(idx));
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let script = r#"require ["vacation","vacation-seconds","fileinto"]; if allof (header :contains "Subject" "one", header :contains "From" "two") { fileinto "Archive"; } vacation :seconds 3600 "out";"#;
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "vacation vacation-seconds fileinto", "singleActive": true, "checkScript": true},
                "rules": [{"id": "combo", "enabled": false, "script": script, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "combo").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Duplicate").unwrap();
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();

        // 1. Trigger an earlier explicit Save error on Rule name.
        let name_idx = v.w.fields.iter().position(|f| f.label.trim() == "Rule name").unwrap();
        v.w.edit_field(name_idx, "".into(), &v.ui);
        assert!(v.w.submit_server("Save", &v.ui).is_err());
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();
        assert!(v.ui.get_rule_error_focus() > 0);
        assert!(!v.ui.get_rule_error_focus_pending());

        // 2. Restore Rule name and trigger actual production Add & Remove rebuilds via show_server_editor.
        v.w.edit_field(name_idx, "Prod Rebuild".into(), &v.ui);
        assert!(v.w.submit_server("Add", &v.ui).unwrap().is_none());
        let before_remove = v.w.fields.len();
        assert!(
            v.w.fields
                .iter()
                .filter(|f| f.heading && f.label.contains("All of"))
                .all(|f| !f.removable),
            "outer allof group must NOT be marked removable"
        );
        let rem_idx = v
            .w
            .fields
            .iter()
            .position(|f| f.heading && f.removable && f.label.contains("Subject contains"))
            .expect("child condition inside multi-child allof must be removable");
        assert!(
            v.w.submit_server(&format!("Remove {rem_idx}"), &v.ui)
                .unwrap()
                .is_none(),
            "production Remove on removable child condition must succeed"
        );
        assert!(
            v.w.fields.len() < before_remove,
            "production Remove must rebuild editor with fewer fields"
        );
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();
        assert_eq!(v.ui.get_rule_error_focus(), 0);
        assert!(!v.ui.get_rule_error_focus_pending());

        // 3. Focus Rule name, invalidate Interval, and verify passive validation does not steal focus.
        let name_idx = v.w.fields.iter().position(|f| f.label.trim() == "Rule name").unwrap();
        let num_idx = v.w.fields.iter().position(|f| f.label.trim() == "Interval").unwrap();
        let name_label = v.w.fields[name_idx].label.to_string();
        let name_el = ElementHandle::find_by_accessible_label(&v.ui, &name_label)
            .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::TextInput))
            .expect("Rule name LineEdit must exist after production Add/Remove rebuild");
        name_el.mock_single_click(PointerEventButton::Left);
        update_timers_and_animations();
        edited_field.set(-1);
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "A".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "A".into() });
        update_timers_and_animations();
        assert_eq!(edited_field.get(), name_idx as i32);

        v.w.edit_field(num_idx, "abc".into(), &v.ui);
        let rev = v.w.rule_edited(num_idx as i32, &v.ui).unwrap();
        let _ = v.w.rule_check(rev, &v.ui);
        update_timers_and_animations();
        let _ = v.ui.window().take_snapshot();
        assert_eq!(v.ui.get_rule_error_index(), num_idx as i32);

        edited_field.set(-1);
        v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "B".into() });
        v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "B".into() });
        update_timers_and_animations();
        assert_eq!(
            edited_field.get(),
            name_idx as i32,
            "Rule name must retain focus during passive validation after production Add/Remove rebuild"
        );
    }
    #[test]
    fn r18_background_consent_resets_consecutive_missing_checks_before_reconnect() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        let mut cfg = v.store.config("a").unwrap();
        cfg["provider"] = json!("outlook");
        v.store.save_config("a", &cfg).unwrap();
        v.w.accounts[0].provider = "outlook".into();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let existing = json!({
            "id": "r-old",
            "displayName": "Old",
            "isEnabled": true,
            "sequence": 1,
            "conditions": {"subjectContains": ["old"]},
            "actions": {"markAsRead": true}
        });
        let list_without = json!({
            "capabilities": {"graph": true, "reorder": true, "singleActive": false},
            "rules": [existing]
        });
        v.w.server_result("a", Ok(list_without.clone()), &v.ui);
        v.run(Lane::List);
        let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
        v.w.pick(hdr_idx, &v.ui).unwrap();
        v.command("New").unwrap();
        v.w.edit_field(0, "Consent Reset Rule".into(), &v.ui);
        if v.w.fields.len() > 1 {
            v.w.edit_field(1, "cr".into(), &v.ui);
        }
        let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
        let req1 = v
            .w
            .finish_server_rule(
                "a",
                None,
                true,
                Ok(json!({
                    "outcomeUnknown": true,
                    "singleActive": false,
                    "scriptId": "",
                    "detail": "HTTP 504",
                    "needsConsent": false,
                    "capabilities": {"graph": true, "reorder": true},
                    "conflict": false
                })),
                &v.ui,
            )
            .unwrap();
        let op1 = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: req1["reconcileToken"].as_u64(),
            reconcile_gen: req1["reconcileGen"].as_u64(),
            ..Default::default()
        };

        // 1. First missing list (count -> 1, Save stays locked).
        v.w.finish_server_rule("a", Some(&op1), true, Ok(list_without.clone()), &v.ui);
        assert!(!v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));

        // 2. Next Refresh hits background notApplied + needsConsent -> resets count to 0.
        let req2 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
        let op2 = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: req2["reconcileToken"].as_u64(),
            reconcile_gen: req2["reconcileGen"].as_u64(),
            ..Default::default()
        };
        v.w.finish_server_rule(
            "a",
            Some(&op2),
            true,
            Ok(json!({
                "notApplied": true,
                "needsConsent": true,
                "detail": crate::server_rules::CONSENT,
                "conflict": false
            })),
            &v.ui,
        );
        assert!(v.w.has_pending_create_consent());

        // 3. Reconnect resumes reconcile; 1st missing list after reconnect MUST keep Save locked.
        assert!(v.w.begin_sign_in(&v.ui));
        let form_v = v.w.form_version;
        let (_, req3) = v
            .w
            .finish_sign_in(form_v, Ok(json!({"account": "a"})), &v.ui)
            .expect("matching reconnect must resume reconcile");
        let op3 = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: req3["reconcileToken"].as_u64(),
            reconcile_gen: req3["reconcileGen"].as_u64(),
            ..Default::default()
        };
        v.w.finish_server_rule("a", Some(&op3), true, Ok(list_without.clone()), &v.ui);
        assert!(
            !v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"),
            "1st missing list after background consent + reconnect must keep Save locked"
        );
        assert!(v.ui.get_rule_conflict_active());

        // 4. 2nd consecutive missing list after reconnect unlocks Save.
        let req4 = v.w.submit_server("Refresh", &v.ui).unwrap().unwrap();
        let op4 = ServerRuleOp {
            kind: "list".into(),
            background: true,
            reconcile_token: req4["reconcileToken"].as_u64(),
            reconcile_gen: req4["reconcileGen"].as_u64(),
            ..Default::default()
        };
        v.w.finish_server_rule("a", Some(&op4), true, Ok(list_without), &v.ui);
        assert!(v.ui.get_form_actions().iter().any(|a| a.as_str() == "Save"));
        assert!(!v.ui.get_rule_conflict_active());
    }
    #[test]
    fn r19_escape_cancels_in_flight_save_and_respects_form_lock_dismiss() {
        use slint::{
            ComponentHandle,
            platform::{Key, WindowEvent, update_timers_and_animations},
        };
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.ui.window().set_size(slint::PhysicalSize::new(1100, 820));
        v.ui.show().unwrap();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let script = r#"require ["fileinto"]; if allof (header :contains "Subject" "old", header :contains "From" "a@x") { fileinto "Archive"; }"#;
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true, "checkScript": true},
                "rules": [{"id": "flt", "enabled": false, "script": script, "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "flt").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Duplicate").unwrap();
        let save_res = v.w.submit_server("Save", &v.ui);
        let dispatched = crate::dispatch_for_test(&mut v.w, &v.ui, save_res);
        assert!(dispatched.is_some());
        assert!(v.ui.get_busy());
        assert!(!v.ui.get_form_lock_dismiss());
        assert!(v.ui.get_sign_in_status().is_empty());

        let _tmp = v._tmp;
        let ui = v.ui;
        let w = std::rc::Rc::new(std::cell::RefCell::new(v.w));
        let shortcut_submits = std::rc::Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let ui_weak = ui.as_weak();
        let w_sc = w.clone();
        let submits_sc = shortcut_submits.clone();
        ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
            let Some(ui) = ui_weak.upgrade() else { return "".into() };
            crate::handle_shortcut(
                &ui,
                &text,
                ctrl,
                shift,
                alt,
                typing,
                |cmd| {
                    submits_sc.borrow_mut().push(cmd.to_owned());
                    let _ = w_sc.borrow_mut().submit(cmd, &ui);
                },
                |cmd| {
                    let _ = w_sc.borrow_mut().shortcut(cmd, &ui);
                },
            )
        });
        let ui_weak2 = ui.as_weak();
        let w_sub = w.clone();
        ui.on_submit(move |action| {
            let Some(ui) = ui_weak2.upgrade() else { return };
            let _ = w_sub.borrow_mut().submit(&action, &ui);
        });

        // 1. Escape during in-flight non-destructive Save closes the editor via handle_shortcut.
        update_timers_and_animations();
        let _ = ui.window().take_snapshot();
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
        ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Escape.into() });
        update_timers_and_animations();
        assert_eq!(shortcut_submits.borrow().as_slice(), ["Cancel"]);
        assert!(ui.get_form().is_empty(), "Escape must cancel in-flight non-destructive Save");
        let _ = ui.window().take_snapshot();

        // 2. Escape during in-flight destructive Delete (form_lock_dismiss == true) keeps dialog open.
        shortcut_submits.borrow_mut().clear();
        let idx2 = ui.get_rows().iter().position(|r| r.title == "flt").unwrap();
        w.borrow_mut().pick(idx2, &ui).unwrap();
        w.borrow_mut().command("Delete", &ui).unwrap();
        assert!(!ui.get_form().is_empty());
        let del_res = w.borrow_mut().submit_server("Delete", &ui);
        let dispatched_del = crate::dispatch_for_test(&mut w.borrow_mut(), &ui, del_res);
        assert!(dispatched_del.is_some());
        assert!(ui.get_busy());
        assert!(ui.get_form_lock_dismiss());
        update_timers_and_animations();
        let _ = ui.window().take_snapshot();
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
        ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Escape.into() });
        update_timers_and_animations();
        assert!(
            shortcut_submits.borrow().is_empty(),
            "Escape must NOT fire Cancel when form_lock_dismiss is true"
        );
        assert!(
            !ui.get_form().is_empty(),
            "locked destructive confirmation must stay open on Escape"
        );

        // 3. Existing busy guard for Send and non-Rules Cancel stays intact.
        ui.set_mode("Mail".into());
        ui.set_form("New message".into());
        ui.set_busy(true);
        ui.set_form_lock_dismiss(false);
        ui.set_sign_in_status("".into());
        let mut fired = Vec::<String>::new();
        let send_key: slint::SharedString = Key::Return.into();
        let send_cmd = crate::handle_shortcut(
            &ui,
            &send_key,
            true,
            false,
            false,
            true,
            |c| fired.push(c.to_owned()),
            |_| {},
        );
        assert_eq!(send_cmd.as_str(), "Send");
        let esc_key: slint::SharedString = Key::Escape.into();
        let cancel_cmd = crate::handle_shortcut(
            &ui,
            &esc_key,
            false,
            false,
            false,
            true,
            |c| fired.push(c.to_owned()),
            |_| {},
        );
        assert_eq!(cancel_cmd.as_str(), "Cancel");
        assert!(
            fired.is_empty(),
            "busy Mail compose must still drop Send and Cancel shortcuts, fired={fired:?}"
        );
    }
    #[test]
    fn r19_standalone_reconnect_preserves_exact_account_id_with_duplicate_emails() {
        let en_mismatch = "Sign-in matched a different account. Sign in with the original account.";
        for (lang, label) in [(crate::i18n::Lang::En, "en"), (crate::i18n::Lang::Ar, "ar")] {
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            let mut cfg1 = v.store.config("a").unwrap();
            cfg1["provider"] = json!("outlook");
            cfg1["email"] = json!("shared@outlook.test");
            cfg1["homeId"] = json!("home-a1");
            v.store.save_config("a", &cfg1).unwrap();
            let mut cfg2 = cfg1.clone();
            cfg2["id"] = json!("a2");
            cfg2["homeId"] = json!("home-a2");
            v.store.save_config("a2", &cfg2).unwrap();
            v.w.accounts[0].provider = "outlook".into();
            v.w.accounts[0].email = "shared@outlook.test".into();
            let mut acct2 = v.w.accounts[0].clone();
            acct2.id = "a2".into();
            v.w.accounts.push(acct2);

            v.command("Rules").unwrap();
            v.run(Lane::List);

            // Trigger standalone consent dialog specifically on the SECOND account ("a2"),
            // which shares the exact same email as the FIRST account ("a").
            let typed_err: Box<dyn std::error::Error> =
                crate::provider::oauth::ConsentRequired(crate::server_rules::CONSENT.into()).into();
            let decoded = crate::jobs::checked_reply(crate::provider::provider_error(
                typed_err.as_ref(),
            ))
            .map_err(|e| e.to_string());
            let follow = v.w.finish_server_rule("a2", None, true, decoded, &v.ui);
            assert!(follow.is_none(), "{label}");
            assert_eq!(v.ui.get_form().as_str(), "Server rules", "{label}");

            // 1. Standalone Reconnect request targets exact account "a2", NOT first matching email "a".
            let req = v.w.submit("Reconnect", &v.ui).unwrap().unwrap();
            assert_eq!(req["op"], "account", "{label}");
            assert_eq!(req["body"]["provider"], "outlook", "{label}");
            assert_eq!(req["body"]["loginHint"], "shared@outlook.test", "{label}");
            assert_eq!(
                req["body"]["expectedAccount"], "a2",
                "{label}: standalone reconnect must target exact account a2, not first matching email a"
            );

            // 2. Worker save_for rejects home-a1 (same email!) and accepts home-a2 for expectedAccount "a2".
            let expected_err = crate::i18n::tr_str(en_mismatch);
            let err = crate::jobs::SignIn::default()
                .save_for(
                    &v.store,
                    json!({"account": {"provider": "outlook", "email": "shared@outlook.test", "homeId": "home-a1"}}),
                    Some("a2"),
                )
                .expect_err("home-a1 must be rejected when reconnecting a2");
            assert_eq!(err.to_string(), expected_err, "{label}");
            let saved = crate::jobs::SignIn::default()
                .save_for(
                    &v.store,
                    json!({"account": {"provider": "outlook", "email": "shared@outlook.test", "homeId": "home-a2"}}),
                    Some("a2"),
                )
                .expect("home-a2 must succeed when reconnecting a2");
            assert_eq!(saved["account"], "a2", "{label}");

            // 3. finish_sign_in rejects "a" (first matching email) and accepts "a2".
            assert!(v.w.begin_sign_in(&v.ui));
            let form_v = v.w.form_version;
            let _ = v.w.finish_sign_in(form_v, Ok(json!({"account": "a"})), &v.ui);
            assert_eq!(
                v.ui.get_form().as_str(),
                "Server rules",
                "{label}: mismatched account a must keep standalone reconnect dialog open"
            );
            assert_eq!(v.ui.get_sign_in_status().as_str(), expected_err, "{label}");

            assert!(v.w.begin_sign_in(&v.ui));
            let form_v2 = v.w.form_version;
            let _ = v.w.finish_sign_in(form_v2, Ok(json!({"account": "a2"})), &v.ui);
            assert!(
                v.ui.get_form().is_empty(),
                "{label}: matching account a2 must complete standalone reconnect and close dialog"
            );

            // 4. Missing target account is rejected before launching reconnect (never omits expectedAccount).
            let typed_err2: Box<dyn std::error::Error> =
                crate::provider::oauth::ConsentRequired(crate::server_rules::CONSENT.into()).into();
            let decoded2 = crate::jobs::checked_reply(crate::provider::provider_error(
                typed_err2.as_ref(),
            ))
            .map_err(|e| e.to_string());
            let _ = v.w.finish_server_rule("a2", None, true, decoded2, &v.ui);
            assert_eq!(v.ui.get_form().as_str(), "Server rules", "{label}");
            v.w.accounts.retain(|a| a.id != "a2");
            let missing_err = v
                .w
                .submit("Reconnect", &v.ui)
                .expect_err("missing target account must be rejected before launching reconnect");
            assert_eq!(
                missing_err.to_string(),
                crate::i18n::tr_str("Account not found"),
                "{label}"
            );
        }
    }
    #[test]
    fn r19_sieve_removable_flag_matches_remove_test() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        // 1. Lone condition directly under if: condition is NOT removable, action IS removable.
        let v_lone = completion_editor(r#"if header :contains "Subject" "one" { keep; }"#);
        assert!(
            v_lone
                .w
                .fields
                .iter()
                .filter(|f| f.heading && f.label.contains("Subject contains"))
                .all(|f| !f.removable),
            "lone condition directly under if must not show Remove"
        );
        assert!(
            v_lone
                .w
                .fields
                .iter()
                .any(|f| f.heading && f.label.contains("Keep") && f.removable),
            "action heading must remain removable"
        );

        // 2. Single-child allof: neither allof nor its lone child is removable.
        let v_single = completion_editor(r#"if allof (header :contains "Subject" "one") { keep; }"#);
        assert!(
            v_single
                .w
                .fields
                .iter()
                .filter(|f| f.heading && (f.label.contains("All of") || f.label.contains("Subject contains")))
                .all(|f| !f.removable),
            "outer allof and lone child condition must not show Remove"
        );

        // 3. Multi-child allof: outer allof is NOT removable; both child conditions ARE removable;
        //    after removing one child, the remaining lone child is NO LONGER removable.
        let mut v_multi = completion_editor(
            r#"require ["fileinto"]; if allof (header :contains "Subject" "one", header :contains "From" "two") { fileinto "Archive"; }"#,
        );
        assert!(
            v_multi
                .w
                .fields
                .iter()
                .filter(|f| f.heading && f.label.contains("All of"))
                .all(|f| !f.removable),
            "outer allof must not show Remove"
        );
        let subj_idx = v_multi
            .w
            .fields
            .iter()
            .position(|f| f.heading && f.label.contains("Subject contains") && f.removable)
            .expect("first child of 2-child allof must be removable");
        assert!(
            v_multi
                .w
                .fields
                .iter()
                .any(|f| f.heading && f.label.contains("Header") && f.removable),
            "second child of 2-child allof must be removable"
        );
        assert!(
            v_multi
                .w
                .submit_server(&format!("Remove {subj_idx}"), &v_multi.ui)
                .unwrap()
                .is_none()
        );
        assert!(
            v_multi
                .w
                .fields
                .iter()
                .filter(|f| f.heading && (f.label.contains("All of") || f.label.contains("Header")))
                .all(|f| !f.removable),
            "after removing one child, remaining lone child condition must no longer be removable"
        );
    }
    #[test]
    fn r19_late_create_confirmed_without_rules_emits_status_en_ar() {
        for (lang, label) in [(crate::i18n::Lang::En, "en"), (crate::i18n::Lang::Ar, "ar")] {
            let _lang = crate::i18n::test_support::ScopedLang::new(lang);
            let mut v = View::new(false, &[]);
            crate::i18n::apply_ui_lang(&v.ui);
            let mut cfg = v.store.config("a").unwrap();
            cfg["provider"] = json!("outlook");
            v.store.save_config("a", &cfg).unwrap();
            v.w.accounts[0].provider = "outlook".into();
            v.command("Rules").unwrap();
            v.run(Lane::List);
            let caps = json!({"graph": true, "reorder": true, "singleActive": false});
            let r_old = json!({
                "id": "r-old",
                "displayName": "Old",
                "isEnabled": true,
                "sequence": 1,
                "conditions": {"subjectContains": ["old"]},
                "actions": {"markAsRead": true}
            });
            v.w.server_result("a", Ok(json!({"capabilities": caps, "rules": [r_old]})), &v.ui);
            v.run(Lane::List);

            let expected = crate::i18n::tr_str("Rule created.");
            if lang == crate::i18n::Lang::Ar {
                assert_ne!(expected, "Rule created.", "Arabic Rule created. must be translated");
            }

            for needs_consent in [false, true] {
                let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
                v.w.pick(hdr_idx, &v.ui).unwrap();
                v.command("New").unwrap();
                v.w.edit_field(0, "Confirmed Late".into(), &v.ui);
                if v.w.fields.len() > 1 {
                    v.w.edit_field(1, "late".into(), &v.ui);
                }
                let _ = v.w.submit_server("Save", &v.ui).unwrap().unwrap();
                let (view_before, form_before) = (v.w.view_version, v.w.form_version);
                v.w.submit("Cancel", &v.ui).unwrap();
                assert!(v.ui.get_form().is_empty(), "{label}");
                assert_eq!(v.ui.get_status().as_str(), "", "{label}");

                let follow = crate::complete_server_rules_job(
                    &mut v.w,
                    &v.ui,
                    "a",
                    view_before,
                    form_before,
                    None,
                    Ok(json!({
                        "createConfirmed": true,
                        "createdId": "r-late-conf",
                        "detail": if needs_consent { crate::server_rules::CONSENT } else { "HTTP 503" },
                        "needsConsent": needs_consent,
                        "capabilities": caps,
                        "conflict": false
                    })),
                );
                assert_eq!(
                    follow.is_some(),
                    !needs_consent,
                    "{label}/consent={needs_consent}"
                );
                assert!(
                    v.ui.get_form().is_empty(),
                    "{label}/consent={needs_consent}: cancelled late create must not pop a dialog"
                );
                assert_eq!(
                    v.ui.get_status().as_str(),
                    expected,
                    "{label}/consent={needs_consent}: late createConfirmed without rules must emit translated Rule created."
                );
            }

            // Navigating away to Mail must suppress the Rules status cue.
            v.command("Mail").unwrap();
            v.run(Lane::List);
            v.ui.set_status("".into());
            let (mail_view, mail_form) = (v.w.view_version.saturating_sub(1), v.w.form_version);
            let _ = crate::complete_server_rules_job(
                &mut v.w,
                &v.ui,
                "a",
                mail_view,
                mail_form,
                None,
                Ok(json!({
                    "createConfirmed": true,
                    "createdId": "r-late-mail",
                    "detail": "HTTP 503",
                    "needsConsent": false,
                    "capabilities": caps,
                    "conflict": false
                })),
            );
            assert_eq!(
                v.ui.get_status().as_str(),
                "",
                "{label}: late createConfirmed while in Mail must not emit Rules status"
            );
        }
    }
    #[test]
    fn r10_explicit_no_refusal_keeps_cache_no_warning_and_empty_form() {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result(
            "a",
            Ok(json!({
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "rules": [{"id": "main", "enabled": true, "script": "keep;", "structured": true}]
            })),
            &v.ui,
        );
        v.run(Lane::List);
        let idx = v.ui.get_rows().iter().position(|r| r.title == "main").unwrap();
        v.w.pick(idx, &v.ui).unwrap();
        v.command("Toggle").unwrap();
        let _ = v.w.submit_server("Turn off", &v.ui).unwrap().unwrap();
        // Deliver typed notApplied for NO "Refused" while the Turn off confirmation dialog is still open.
        v.w.server_result(
            "a",
            Ok(json!({
                "notApplied": true,
                "error": r#"NO "Refused""#,
                "capabilities": {"sieve": "fileinto", "singleActive": true},
                "conflict": false
            })),
            &v.ui,
        );
        v.run(Lane::List);
        assert!(v.ui.get_form().is_empty(), "explicit NO refusal must keep form empty");
        assert!(
            v.ui.get_rows().iter().any(|r| r.title == "main"),
            "explicit NO refusal must keep cached rule intact"
        );
        let hdr_idx = v.w.entries.iter().position(|e| e.id == "@rules/a").unwrap();
        let hdr_sub = v.ui.get_rows().row_data(hdr_idx).unwrap().subtitle.to_string();
        assert!(
            !hdr_sub.to_lowercase().contains("filtering is off")
                && !hdr_sub.to_lowercase().contains("filtering may be off")
                && !hdr_sub.to_lowercase().contains("unconfirmed"),
            "explicit NO refusal must not set any filtering warning: {hdr_sub}"
        );
        assert!(
            v.ui.get_status().contains("rejected"),
            "explicit NO refusal must show friendly rejection status: {}",
            v.ui.get_status()
        );
        assert!(v.ui.get_status_details().contains("Refused"));
    }
    #[test]
    fn r9_non_single_active_failure_warns_only_about_named_rule() {
        for (provider, rule_json, display_name) in [
            (
                "outlook",
                json!({
                    "id": "r1",
                    "displayName": "VIP Invoices",
                    "isEnabled": true,
                    "sequence": 1,
                    "conditions": {"subjectContains": ["invoice"]},
                    "actions": {"markAsRead": true}
                }),
                "VIP Invoices",
            ),
            (
                "proton-native",
                json!({
                    "ID": "p1",
                    "Name": "Proton VIP",
                    "Status": 1,
                    "Sieve": "keep;",
                    "Version": 2,
                    "Priority": 1
                }),
                "Proton VIP",
            ),
        ] {
            let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
            let mut v = View::new(false, &[]);
            let mut cfg = v.store.config("a").unwrap();
            cfg["provider"] = json!(provider);
            v.store.save_config("a", &cfg).unwrap();
            v.w.accounts[0].provider = provider.into();
            v.command("Rules").unwrap();
            v.run(Lane::List);
            v.w.server_result(
                "a",
                Ok(json!({
                    "capabilities": {"reorder": true, "singleActive": false},
                    "rules": [rule_json]
                })),
                &v.ui,
            );
            v.run(Lane::List);
            let idx = v
                .ui
                .get_rows()
                .iter()
                .position(|r| r.title == display_name)
                .expect("rule row must exist");
            v.w.pick(idx, &v.ui).unwrap();
            let _req = v.command("Toggle").unwrap().unwrap();
            v.w.server_result("a", Err("Connection timed out".into()), &v.ui);
            assert!(
                v.ui.get_form().is_empty(),
                "{provider}: single-rule timeout must NOT open account-wide filtering-off dialog"
            );
            let st = v.ui.get_status().to_string();
            assert!(
                st.contains(display_name) && !st.to_lowercase().contains("filtering may be off"),
                "{provider}: status must warn about named rule only, got: {st}"
            );
            assert!(
                v.ui.get_status_details().contains("Connection timed out"),
                "{provider}: Details must hold raw error"
            );
            v.run(Lane::List);
            assert!(
                v.ui.get_rows().iter().any(|r| r.title == display_name),
                "{provider}: per-rule timeout must NOT clear the account rule cache"
            );
            let hdr_idx = v
                .w
                .entries
                .iter()
                .position(|e| e.id == "@rules/a")
                .unwrap();
            let hdr = v.ui.get_rows().row_data(hdr_idx).unwrap();
            assert!(
                !hdr.subtitle.to_lowercase().contains("filtering"),
                "{provider}: header must not show account-wide filtering warning: {}",
                hdr.subtitle
            );
        }
    }
    #[test]
    fn r9_preview_job_splits_unsupported_unavailable_and_pluralizes_body_and_evaluated_counts() {
        let v = View::new(
            false,
            &[
                (
                    "m1",
                    json!({
                        "folder": "Inbox",
                        "subject": "Invoice #1",
                        "from": {"emailAddress": {"address": "a@example.test"}},
                        "receivedDateTime": "2026-04-01T10:00:00Z",
                        "ruleHeaders": [["Subject", "Invoice #1"], ["From", "a@example.test"], ["Date", "Wed, 01 Apr 2026 10:00:00 +0000"]],
                        "ruleHeadersPartial": true
                    }),
                ),
                (
                    "m2",
                    json!({
                        "folder": "Inbox",
                        "subject": "Newsletter",
                        "from": {"emailAddress": {"address": "b@example.test"}},
                        "receivedDateTime": "2026-04-02T10:00:00Z",
                        "ruleHeaders": [["Subject", "Newsletter"], ["From", "b@example.test"], ["Date", "Thu, 02 Apr 2026 10:00:00 +0000"]],
                        "ruleHeadersPartial": true
                    }),
                ),
            ],
        );

        // 1. Direct evaluate::outcome must preserve Err("unsupported") vs Err("server").
        let mime_rule = json!({"script": r#"if header :mime :type "Content-Type" "text" { keep; }"#});
        let list_rule = json!({"script": r#"require "extlists"; if header :list "From" "tag:example.test,2026:vips" { keep; }"#});
        let include_rule = json!({"script": r#"require "include"; include :personal "common"; keep;"#});
        let missing_hdr_rule = json!({"script": r#"if header :is "X-Custom-Tag" "yes" { keep; }"#});
        let date_no_zone_rule = json!({"script": r#"require "date"; if date :is "Date" "year" "2026" { keep; }"#});
        let body_rule = json!({"script": r#"require "body"; if body :contains "secret" { keep; }"#});

        let sample_mail = json!({
            "ruleHeaders": [["Subject", "Invoice #1"], ["Date", "Wed, 01 Apr 2026 10:00:00 +0000"]],
            "ruleHeadersPartial": true
        });
        for rule in [&mime_rule, &list_rule, &include_rule] {
            assert_eq!(
                crate::server_rules::outcome(rule, &sample_mail),
                Err("unsupported"),
                "outcome helper must return Err(\"unsupported\") unchanged for {rule}"
            );
        }
        for rule in [&missing_hdr_rule, &date_no_zone_rule] {
            assert_eq!(
                crate::server_rules::outcome(rule, &sample_mail),
                Err("server"),
                "outcome helper must return Err(\"server\") for unavailable data in {rule}"
            );
        }
        assert_eq!(crate::server_rules::outcome(&body_rule, &sample_mail), Err("body"));

        // 2. Drive each case through the real rule-preview job.
        for (name, rule) in [
            ("unknown-tag", &mime_rule),
            (":list", &list_rule),
            ("include", &include_rule),
        ] {
            let res = crate::jobs::execute(
                &v.store,
                "a",
                json!({"op": "rule-preview", "body": rule}),
            )
            .unwrap();
            assert_eq!(res["total"], 2, "{name}: total");
            assert_eq!(res["unsupported"], 2, "{name}: must count as unsupported: {res}");
            assert_eq!(res["serverOnly"], 0, "{name}: must not count as serverOnly: {res}");
        }
        for (name, rule) in [
            ("missing-header", &missing_hdr_rule),
            ("date-without-zone", &date_no_zone_rule),
        ] {
            let res = crate::jobs::execute(
                &v.store,
                "a",
                json!({"op": "rule-preview", "body": rule}),
            )
            .unwrap();
            assert_eq!(res["total"], 2, "{name}: total");
            assert_eq!(res["serverOnly"], 2, "{name}: must count as serverOnly: {res}");
            assert_eq!(res["unsupported"], 0, "{name}: must not count as unsupported: {res}");
        }
        let body_res = crate::jobs::execute(
            &v.store,
            "a",
            json!({"op": "rule-preview", "body": &body_rule}),
        )
        .unwrap();
        assert_eq!(body_res["needsBody"], 2);
        assert_eq!(body_res["serverOnly"], 0);
        assert_eq!(body_res["unsupported"], 0);

        // 3. Evaluated count + body count plurals (EN & all 6 AR forms) + Arabic unavailable phrasing.
        {
            let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
            let mut ev = completion_localized_editor(r#"if header :is "Subject" "old" { keep; }"#, false);
            ev.w.server_result(
                "a",
                Ok(json!({"preview": ["One"], "total": 10, "serverOnly": 2, "unsupported": 1, "needsBody": 1})),
                &ev.ui,
            );
            assert_eq!(
                ev.ui.get_rule_preview_summary().as_str(),
                "Matched 1 of 6",
                "matches must be reported against evaluated count (10 - 2 - 1 - 1 = 6)"
            );
            assert!(
                ev.ui.get_rule_preview_note().contains("1 message needs message body."),
                "EN singular body count failed: {}",
                ev.ui.get_rule_preview_note()
            );
            ev.w.server_result(
                "a",
                Ok(json!({"preview": ["One"], "total": 10, "serverOnly": 0, "unsupported": 0, "needsBody": 3})),
                &ev.ui,
            );
            assert!(
                ev.ui.get_rule_preview_note().contains("3 messages need message body."),
                "EN plural body count failed: {}",
                ev.ui.get_rule_preview_note()
            );
        }
        {
            let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
            let mut av = completion_localized_editor(r#"if header :is "Subject" "old" { keep; }"#, true);
            // All 6 Arabic plural forms for needsBody & serverOnly (0, 1, 2, 3, 15, 100).
            for (n, expected_body, expected_unavail) in [
                (0i64, "لا توجد رسائل تحتاج إلى نص الرسالة.", "لا يمكن التحقق هنا (البيانات المطلوبة غير متاحة محليًا)."),
                (1, "رسالة واحدة تحتاج إلى نص الرسالة.", "لا يمكن التحقق هنا لرسالة واحدة (البيانات المطلوبة غير متاحة محليًا)."),
                (2, "رسالتان تحتاجان إلى نص الرسالة.", "لا يمكن التحقق هنا لرسالتين (البيانات المطلوبة غير متاحة محليًا)."),
                (3, "3 رسائل تحتاج إلى نص الرسالة.", "لا يمكن التحقق هنا لـ 3 رسائل (البيانات المطلوبة غير متاحة محليًا)."),
                (15, "15 رسالة تحتاج إلى نص الرسالة.", "لا يمكن التحقق هنا لـ 15 رسالة (البيانات المطلوبة غير متاحة محليًا)."),
                (100, "100 رسالة تحتاج إلى نص الرسالة.", "لا يمكن التحقق هنا لـ 100 رسالة (البيانات المطلوبة غير متاحة محليًا)."),
            ] {
                assert_eq!(
                    crate::i18n::tr_n("{} message needs message body.", "{} messages need message body.", n),
                    expected_body,
                    "AR body plural mismatch for n={n}"
                );
                assert_eq!(
                    crate::i18n::tr_n(
                        "Can't tell here for {} message (required data unavailable locally).",
                        "Can't tell here for {} messages (required data unavailable locally).",
                        n,
                    ),
                    expected_unavail,
                    "AR unavailable wording mismatch for n={n}"
                );
            }
            av.w.server_result(
                "a",
                Ok(json!({"preview": ["رسالة 1", "رسالة 2"], "total": 10, "serverOnly": 3, "unsupported": 0, "needsBody": 2})),
                &av.ui,
            );
            // evaluated = 10 - 3 - 2 = 5
            assert_eq!(av.ui.get_rule_preview_summary().as_str(), "تطابقت رسالتان من أصل 5");
            let ar_note = av.ui.get_rule_preview_note().to_string();
            assert!(ar_note.contains("البيانات المطلوبة غير متاحة محليًا"), "AR note missing updated wording: {ar_note}");
            assert!(ar_note.contains("رسالتان تحتاجان إلى نص الرسالة."), "AR note missing dual body plural: {ar_note}");
        }
    }
    fn completion_editor(script:&str)->View {completion_localized_editor(script,false)}
    fn completion_localized_editor(script:&str,_rtl:bool)->View {
        let mut v=View::new(false,&[]);
        crate::i18n::apply_ui_lang(&v.ui);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        v.w.server_result("a", Ok(json!({"capabilities":{"sieve":"fileinto copy mailbox vacation vacation-seconds imap4flags variables include regex index body date comparator-i;ascii-numeric enotify editheader duplicate","singleActive":true},
            "rules":[{"id":"main","enabled":true,"script":script,"structured":true}]})), &v.ui);
        v.run(Lane::List);
        let index=v.ui.get_rows().iter().position(|r|r.title=="main").unwrap();
        v.w.pick(index,&v.ui).unwrap();
        v.command("Edit").unwrap();
        v
    }
    #[test]
    fn completion_visual_options(){
        let v=completion_editor(r#"if address :contains "from" "x" { fileinto :copy :create "Archive"; vacation :days 3 "Away"; }"#);
        for label in ["Comparator","Copy","Create missing folder","Handle","MIME","Addresses","From","Subject","Interval unit"] {
            assert!(v.w.fields.iter().any(|f|f.label.trim()==label),"missing visual option {label}");
        }
        assert!(v.w.fields.iter().any(|f|f.choices.iter().any(|v|v=="i;octet")));
    }
    #[test]
    fn completion_option_save(){
        let src=r#"# preserve
if header "Subject" "x" { fileinto /* destination */ "Archive"; vacation :days 3 "Away"; }"#;
        let mut v=completion_editor(src);
        let preview=|v:&mut View|v.w.submit_server("Test rule",&v.ui).unwrap().unwrap()["body"]["script"].as_str().unwrap().to_string();
        assert_eq!(preview(&mut v),src);
        for (label,value) in [("Create missing folder","On"),("Copy","On"),("Comparator","i;octet"),("Interval unit","Seconds"),("Subject","Out"),("Addresses","a@b.com, c@d.com")] {
            v.w.fields.iter_mut().find(|f|f.label.trim()==label).unwrap_or_else(||panic!("missing {label}")).value=value.into();
        }
        let result=preview(&mut v);
        for item in ["# preserve","/* destination */",":create",":copy",":seconds 259200",":subject \"Out\"",":addresses [\"a@b.com\", \"c@d.com\"]",":comparator \"i;octet\"","require \"copy\"","require \"mailbox\"","require \"vacation-seconds\""]{assert!(result.contains(item),"missing {item} in {result}")}
        assert_eq!(preview(&mut completion_editor(&result)),result);
    }
    #[test]
    fn completion_message_menu_prefill(){
        let mut mail=message("Briefing","Ada","2026-12-09T09:00:00Z","<a@x>","");
        mail["listIdValue"]=json!("news.example");
        let mut v=View::new(false,&[("a",mail)]);
        v.ui.invoke_open_menu("More".into(),0.);
        assert!(v.ui.get_can_create_rule() && v.ui.get_flyout().row_count()>0);
        let cmd="Create rule from this message";
        assert!(v.ui.get_flyout().iter().any(|item| item == cmd), "More menu missing {cmd}");
        let req=v.command(cmd).unwrap().unwrap();
        assert_eq!(req["account"],"a");
        v.run(Lane::List);
        v.w.server_result("a",Ok(json!({"rules":[],"capabilities":{"sieve":"fileinto"}})),&v.ui);
        for s in ["ada@x.test","Briefing","news.example"]{assert!(v.w.fields.iter().any(|f|f.value==s),"missing {s}")}
    }
    #[test]
    fn completion_missing_body(){
        let mut v=View::new(false,&[]);
        v.w.server_result("a",Ok(json!({"preview":[],"total":1,"needsBody":1})),&v.ui);
        assert!(v.ui.get_status().contains("needs message body"),"{}",v.ui.get_status());
    }
    #[test]
    fn completion_arabic_editor_snapshot(){
        use slint::ComponentHandle;
        let mut shots=vec![];
        for rtl in [false,true]{
            let _lang=crate::i18n::test_support::ScopedLang::new(if rtl{crate::i18n::Lang::Ar}else{crate::i18n::Lang::En});
            let v=completion_localized_editor("if allof (header :contains \"Subject\" \"\u{0627}\u{0644}\u{0628}\u{0631}\u{064a}\u{062f}\",exists \"From\") { fileinto \"Archive\"; stop; }",rtl);
            let ui=&v.ui;
            ui.window().set_size(slint::PhysicalSize::new(1100,820));
            ui.show().unwrap();
            slint::platform::update_timers_and_animations();
            let shot=ui.window().take_snapshot().unwrap();
            if let Some(out)=std::env::var_os("BAREED_RULE_SHOTS"){
                image::save_buffer(std::path::PathBuf::from(out).join(if rtl{"ar.png"}else{"en.png"}),shot.as_bytes(),shot.width(),shot.height(),image::ColorType::Rgba8).unwrap();
            }
            shots.push(shot);
            ui.hide().unwrap();
        }
        // Look inside the dialog. A label-only alignment change leaves the
        // leading drag affordance and the picker arrow in their old positions.
        let changes=|x:usize,w:usize| (163..718).map(|y|{
            let i=y*1100+x;
            shots[0].as_slice()[i..i+w].iter().zip(&shots[1].as_slice()[i..i+w]).filter(|(l,r)|l!=r).count()
        }).sum::<usize>();
        assert!(changes(282,30)>60 && changes(776,30)>60,"leading and trailing controls must mirror");
        // The two six-dot grips and the two picker arrows move independently
        // of the translated text. Sample the dark ink inside each control.
        let ink=|shot:usize,x:usize,y:usize,w:usize,h:usize|{
            (y..y+h).flat_map(|row|row*1100+x..row*1100+x+w).filter(|&i|{
                let p=shots[shot].as_slice()[i];p.r<180 && p.g<180 && p.b<180
            }).count()
        };
        for y in [220,640] {
            assert!(ink(0,286,y,13,16)>18 && ink(1,792,y,13,16)>18,"grip at {y}");
        }
        for y in [281,346] {
            assert!(ink(0,785,y,17,16)>3 && ink(1,289,y,17,16)>3,"picker at {y}");
        }
        assert!(ink(0,787,220,19,18)>20 && ink(1,287,220,19,18)>20,"remove");

    }

    #[test]
    fn server_rules_sections_and_worker_dispatch() {
        let mut v = View::new(false, &[]);
        v.store.save_config("g", &json!({"id":"g","email":"g@gmail.com","provider":"imap","google":true})).unwrap();
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let rows = v.ui.get_rows();
        assert!(rows.iter().any(|r| r.title == "Bareed rules"));
        assert!(rows.iter().any(|r| r.subtitle == "Gmail filters: coming soon"));
        let i = rows.iter().position(|r| r.title.starts_with("Server rules") && r.title.contains("me@x.test")).unwrap();
        v.w.pick(i, &v.ui).unwrap();
        let job = v.command("Server rules").unwrap().unwrap();
        assert_eq!(job["op"], "server-rules");
        assert_eq!(job["account"], "a");
    }

    #[test]
    fn server_rules_edit_nested_sieve_and_preserve_unknown() {
        let mut v = View::new(false, &[]);
        v.command("Rules").unwrap();
        v.run(Lane::List);
        let source = "# leave me\nif header :contains \"Subject\" \"old\" { x-future :tag \"body\"; stop; }";
        v.w.server_result("a", Ok(json!({"capabilities":{"sieve":"fileinto","singleActive":true},
            "rules":[{"id":"main","enabled":true,"script":source,"structured":true}]})), &v.ui);
        v.run(Lane::List);
        let index = v.ui.get_rows().iter().position(|r|r.title=="main").unwrap();
        v.w.pick(index,&v.ui).unwrap();
        v.command("Edit").unwrap();
        assert_eq!(v.w.fields.iter().filter(|f|f.advanced).count(),1);
        let value=v.w.fields.iter_mut().find(|f|f.value=="old").unwrap();
        value.value="new".into();
        let req=v.w.submit("Save",&v.ui).unwrap().unwrap();
        assert_eq!(req["change"]["patch"]["script"],source.replace("old","new"));
        assert_eq!(req["change"]["before"]["script"],source);
        assert!(v.store.rules("a").unwrap().is_empty());
    }

    #[test]
    fn server_rules_graph_form_sends_id_and_only_edited_fields(){
        let mut v=View::new(false,&[]);
        v.store.save_config("a",&json!({"id":"a","provider":"outlook","email":"me@x.test",
            "folders":[{"id":"i","name":"Inbox","role":"inbox"},{"id":"x","name":"Reports","role":"archive"}]})).unwrap();
        v.command("Rules").unwrap(); v.run(Lane::List);
        v.w.server_result("a",Ok(json!({"capabilities":{"graph":true,"reorder":true},
            "rules":[{"id":"r","displayName":"Invoices","actions":{"moveToFolder":"i","future":"unknown"},"conditions":{"subjectContains":["Bill"]}}]})),&v.ui);
        v.run(Lane::List);
        let i=v.ui.get_rows().iter().position(|r|r.title=="Invoices").unwrap();
        v.w.pick(i,&v.ui).unwrap();
        v.command("Edit").unwrap();
        let folder=v.w.fields.iter_mut().find(|f|f.value=="Inbox").unwrap();
        assert!(folder.choices.iter().any(|s|s=="Reports"));
        folder.value="Reports".into();
        let req=v.w.submit("Save",&v.ui).unwrap().unwrap();
        assert_eq!(req["change"]["patch"],json!({"actions":{"moveToFolder":"x"}}));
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
            "Message details", "View message source", "New folder", "Run on folder",
            "Create rule from this message"]);
        let compact = open(900);
        assert_eq!(&compact[..2], ["Print", "Undo"]);
        assert_eq!(&compact[2..], &inbox[1..]);
        v.w.accounts[0].folders.push(("Work".into(), "Work".into(), "".into(), false));
        v.w.folder = "Work".into();
        v.w.sync_ribbon(ui);
        assert_eq!(open(1500), ["Print", "Mark read", "Categorize", "Toggle star", "Pin", "Move",
            "Junk", "Block sender", "Never block sender", "Junk email options…", "Ignore conversation",
            "Empty folder", "Message details", "View message source", "New folder", "Run on folder",
            "Create rule from this message"]);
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
        assert_eq!(text.row_data(0).unwrap().cells.row_data(0).unwrap().label, "Headline");
        let job = v.picture_job.take().unwrap();
        crate::pictures::render_granted_fixture(&mut v.w, &v.ui, job);
        let with_image = v.ui.get_body_blocks();
        assert_eq!(with_image.row_count(), 2);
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
    fn large_table_with_only_a_blocked_pixel_keeps_rich_or_paged_text() {
        let row = format!("<tr>{}</tr>", "<td>Price</td>".repeat(4));
        let html = format!(r#"<table>{}</table><img src="https://example.test/pixel">"#, row.repeat(70));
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
