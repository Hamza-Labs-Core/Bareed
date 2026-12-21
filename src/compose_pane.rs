//! Multi-draft non-blocking compose controller for Bareed.
//!
//! Manages drafts shown inline inside the reading pane (with a compact tab bar
//! for keeping multiple drafts open while reading other mail) and drafts popped
//! out into independent [`ComposeWindow`]s.
//!
//! Responsibilities:
//! - Bridges [`RichDocument`] + [`EditorLayout`] to `ComposePane` / `ComposeWindow`.
//! - Drives offline spell checking via [`SpellWorker`].
//! - Implements race-safe autosave ([`AutosaveGuard`]) that never races with
//!   sending or the Outbox.
//! - Prompts before discarding unsaved edits.
//! - Handles OS drag-and-drop file attachments and inline picture drops.
//! - Handles OS IME composition events via winit.

use crate::attachments::{self, Picked};
use crate::rich_editor::clipboard::ClipboardPayload;
use crate::rich_editor::layout::{BlockMisspelling, DecorKind, EditorLayout, SpellHitRect};
use crate::rich_editor::{BlockDir, BlockKind, DocPos, DocSelection, RichDocument, TextAlign};
use crate::shortcuts::{compose_command, Press};
use crate::spellcheck::{SpellLang, SpellWorker};
use crate::{
    i18n, pictures, ComposeDecor, ComposeFileRow, ComposeFormatState, ComposePicture, ComposeRect,
    ComposeRun, ComposeTab, ComposeView, ComposeWindow, Desktop,
};
#[cfg(windows)]
use crate::window_theme;
use crate::timed;
use serde_json::{json, Value};
use slint::platform::Key;
use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::{Color, ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer, TimerMode, VecModel};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

/// How often the autosave timer checks open drafts for pending edits.
const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(5);
/// Minimum idle pause after the last edit before autosave writes.
const AUTOSAVE_IDLE: Duration = Duration::from_secs(3);

/// Where a dropped file should go in compose.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropKind {
    InlinePicture,
    Attachment,
}

/// Decides whether a dropped file goes inline as a picture (matching Outlook
/// when a picture is dropped onto the message body) or attaches as a file.
pub fn classify_drop(path: &Path, in_body: bool, plain_text_mode: bool) -> DropKind {
    if !in_body || plain_text_mode {
        return DropKind::Attachment;
    }
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .unwrap_or_default();
    if matches!(ext.as_str(), "png" | "jpg" | "jpeg" | "gif" | "webp") {
        DropKind::InlinePicture
    } else {
        DropKind::Attachment
    }
}

/// Pending send operation queued when Send/Schedule is clicked while an autosave is in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingSend {
    SendNow,
    Schedule,
}

/// Outcome of requesting Send/Schedule against [`AutosaveGuard`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendDecision {
    DispatchNow,
    WaitForAutosave,
    AlreadySending,
}

/// Race-free state machine coordinating autosave with manual Save, Send, Schedule, and Outbox.
///
/// Invariants:
/// 1. At most ONE write job (autosave OR send) is ever in flight per draft.
/// 2. Once `sending` is true, autosave can never start.
/// 3. If Send is requested while an autosave is in flight, Send waits for the autosave
///    to return the latest `(draft_id, revision)` and then fires exactly once.
/// 4. Edits made while an autosave is in flight keep `dirty == true` afterwards.
#[derive(Clone, Debug, Default)]
pub struct AutosaveGuard {
    pub edit_gen: u64,
    pub saved_gen: u64,
    pub autosave_inflight: bool,
    pub autosave_gen: u64,
    pub sending: bool,
    pub pending_send: Option<PendingSend>,
}

impl AutosaveGuard {
    pub fn mark_edited(&mut self) {
        self.edit_gen = self.edit_gen.wrapping_add(1);
    }

    pub fn is_dirty(&self) -> bool {
        self.edit_gen != self.saved_gen
    }

    /// True when an automatic background draft save may safely begin.
    pub fn can_start_autosave(
        &self,
        attaching: usize,
        scheduling: bool,
        discard_confirm: bool,
    ) -> bool {
        self.is_dirty()
            && !self.sending
            && !self.autosave_inflight
            && attaching == 0
            && !scheduling
            && !discard_confirm
    }

    /// Marks an autosave job as started and returns its generation tag.
    pub fn begin_autosave(&mut self) -> u64 {
        self.autosave_inflight = true;
        self.autosave_gen = self.edit_gen;
        self.autosave_gen
    }

    /// Completes an autosave job. Returns a queued [`PendingSend`] if Send was waiting on it.
    pub fn finish_autosave(&mut self, succeeded: bool) -> Option<PendingSend> {
        self.autosave_inflight = false;
        if succeeded {
            self.saved_gen = self.autosave_gen;
        }
        if let Some(pending) = self.pending_send.take() {
            if succeeded {
                return Some(pending);
            }
            // If autosave failed before send, release sending lock so user sees error and can retry.
            self.sending = false;
        }
        None
    }

    /// Requests Send or Schedule. Never starts a concurrent send while autosave is in flight.
    pub fn request_send(&mut self, kind: PendingSend) -> SendDecision {
        if self.sending {
            return SendDecision::AlreadySending;
        }
        self.sending = true;
        if self.autosave_inflight {
            self.pending_send = Some(kind);
            SendDecision::WaitForAutosave
        } else {
            SendDecision::DispatchNow
        }
    }

    /// Called if Send failed and the draft remains open for editing.
    pub fn send_failed(&mut self) {
        self.sending = false;
        self.pending_send = None;
    }

    /// Marks a manual Save draft as started and records the edit generation being saved.
    pub fn begin_manual_save(&mut self) -> u64 {
        self.autosave_inflight = true;
        self.autosave_gen = self.edit_gen;
        self.autosave_gen
    }

    /// Called when a manual Save draft succeeds.
    pub fn manual_save_succeeded(&mut self) {
        self.autosave_inflight = false;
        self.saved_gen = self.autosave_gen;
    }
}

/// One attachment or inline picture held by a compose session.
#[derive(Clone)]
pub struct SessionFile {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub quoted_picture: bool,
    pub picked: Option<Arc<Picked>>,
    pub preview: Option<(Image, u32, u32)>,
}

/// Initial seed used to open a new draft (Compose, Reply, Reply all, Forward, Edit draft).
#[derive(Clone)]
pub struct DraftInit {
    pub account: String,
    pub account_label: String,
    pub provider: String,
    pub draft_id: Option<String>,
    pub draft_base: Value,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub body: String,
    pub has_quote: bool,
    pub quote_summary: String,
    pub files: Vec<SessionFile>,
    pub default_rtl: bool,
}

/// One open draft session (either inline in the reading pane or popped out to its own window).
pub struct DraftSession {
    pub id: u64,
    pub account: String,
    pub account_label: String,
    pub provider: String,
    pub draft_id: Option<String>,
    pub draft_base: Value,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub show_cc_bcc: bool,
    pub has_quote: bool,
    pub quote_summary: String,
    pub doc: RichDocument,
    pub layout: EditorLayout,
    pub files: Vec<SessionFile>,
    pub bytes: u64,
    pub attaching: usize,
    pub guard: AutosaveGuard,
    pub last_edit: std::time::Instant,
    pub autosave_note: String,
    pub status: String,
    pub scheduling: bool,
    pub schedule_preset: String,
    pub schedule_custom: String,
    pub discard_confirm: bool,
    pub drop_hover: bool,
    pub pointer_in_body: bool,
    pub editor_focused: bool,
    pub link_open: bool,
    pub link_url: String,
    pub spell_lang: SpellLang,
    pub misspellings: Vec<BlockMisspelling>,
    pub spell_rects: Vec<SpellHitRect>,
    pub active_spell: Option<(SpellHitRect, Vec<String>)>,
    pub spell_serial: u64,
    pub window: Option<ComposeWindow>,
    pub drag_anchor: Option<DocPos>,
    pub initial_body: String,
    pub picture_sizes: HashMap<String, (u32, u32)>,
}

impl DraftSession {
    pub fn from_init(id: u64, init: DraftInit) -> Self {
        let mut doc = RichDocument::open_from_draft(&init.body, &init.draft_base);
        doc.default_rtl = init.default_rtl;
        let bytes: u64 = init.files.iter().map(|f| f.size).sum();
        let show_cc_bcc = !init.cc.trim().is_empty() || !init.bcc.trim().is_empty();
        let mut picture_sizes = HashMap::new();
        for f in &init.files {
            if let Some((_, w, h)) = &f.preview {
                picture_sizes.insert(f.id.clone(), (*w, *h));
            }
        }
        let mut s = Self {
            id,
            account: init.account,
            account_label: init.account_label,
            provider: init.provider,
            draft_id: init.draft_id,
            draft_base: init.draft_base,
            to: init.to,
            cc: init.cc,
            bcc: init.bcc,
            subject: init.subject,
            show_cc_bcc,
            has_quote: init.has_quote,
            quote_summary: init.quote_summary,
            doc,
            layout: EditorLayout::new(),
            files: init.files,
            bytes,
            attaching: 0,
            guard: AutosaveGuard::default(),
            last_edit: std::time::Instant::now(),
            autosave_note: String::new(),
            status: String::new(),
            scheduling: false,
            schedule_preset: timed::PRESETS[0].to_owned(),
            schedule_custom: String::new(),
            discard_confirm: false,
            drop_hover: false,
            pointer_in_body: false,
            editor_focused: false,
            link_open: false,
            link_url: String::new(),
            spell_lang: SpellLang::Auto,
            misspellings: Vec::new(),
            spell_rects: Vec::new(),
            active_spell: None,
            spell_serial: 0,
            window: None,
            drag_anchor: None,
            initial_body: init.body,
            picture_sizes,
        };
        s.layout.rebuild(&s.doc, 600.0, &s.picture_sizes);
        s
    }

    pub fn display_title(&self) -> String {
        let subj = self.subject.trim();
        if !subj.is_empty() {
            subj.chars().take(32).collect()
        } else {
            i18n::tr("New message").to_owned()
        }
    }

    /// True if discarding this draft would lose user input or attachments.
    pub fn would_lose_content(&self) -> bool {
        if self.guard.is_dirty() {
            return true;
        }
        if self.draft_id.is_some() {
            return false;
        }
        let plain = self.doc.to_plain_text();
        !self.to.trim().is_empty()
            || !self.cc.trim().is_empty()
            || !self.bcc.trim().is_empty()
            || !self.subject.trim().is_empty()
            || !self.files.is_empty()
            || (plain.trim() != self.initial_body.trim() && !plain.trim().is_empty())
    }

    pub fn mark_dirty(&mut self) {
        self.guard.mark_edited();
        self.last_edit = std::time::Instant::now();
        self.autosave_note = i18n::tr("Unsaved changes").to_owned();
        self.discard_confirm = false;
    }

    pub fn held_files(&self) -> Vec<Arc<Picked>> {
        self.files.iter().filter_map(|f| f.picked.clone()).collect()
    }

    /// Builds the `send` or `draft` job payload for `jobs::run`.
    pub fn build_job(&self, op: &str, autosave: bool, schedule_at: Option<i64>) -> Value {
        let mut d = self.draft_base.clone();
        if !d.is_object() {
            d = json!({});
        }
        if let Some(fields) = d.as_object_mut() {
            for key in ["uncertainAt", "matchUntil", "sendStartedAt", "serverSent", "sentAs"] {
                fields.remove(key);
            }
        }
        if let Some(at) = schedule_at {
            d["sendAt"] = json!(at);
        }
        d["attachmentPlan"] = json!(self
            .files
            .iter()
            .map(|f| match f.picked {
                Some(_) => json!({"new": f.id}),
                None => json!({"keep": f.id}),
            })
            .collect::<Vec<_>>());
        d["to"] = json!(self.to);
        d["cc"] = json!(self.cc);
        d["bcc"] = json!(self.bcc);
        d["subject"] = json!(self.subject);
        d["body"] = json!(self.doc.to_plain_text());
        self.doc.save_to_draft(&mut d);
        d["quoted"] = json!(self.has_quote);
        if let Some(id) = &self.draft_id {
            d["id"] = json!(id);
        }
        let mut req = json!({
            "op": op,
            "edited": self.draft_base["deliveryNote"].is_string(),
            "body": d,
        });
        if autosave {
            req["autosave"] = json!(true);
        }
        req
    }

    /// Synchronizes inline picture attachment entries when the user deletes a picture from text.
    pub fn sync_inline_pictures(&mut self) {
        let active_pics = self.doc.pictures();
        let mut changed = false;
        self.files.retain(|f| {
            let is_quoted_gone = f.quoted_picture && !self.has_quote;
            let keep = !is_quoted_gone
                && (f.preview.is_none() || active_pics.contains(&f.id));
            if !keep {
                changed = true;
            }
            keep
        });
        if changed {
            self.bytes = self.files.iter().map(|f| f.size).sum();
        }
    }
}

/// Callback invoked when a draft needs to execute a store/network `draft` or `send` job.
pub type JobRunner = Rc<dyn Fn(u64, String, Value, Vec<Arc<Picked>>, bool)>;

struct ComposeHost {
    ui: slint::Weak<Desktop>,
    runner: JobRunner,
    spell: SpellWorker,
    _autosave_timer: Timer,
}

thread_local! {
    static HOST: RefCell<Option<ComposeHost>> = const { RefCell::new(None) };
    static SESSIONS: RefCell<Vec<DraftSession>> = const { RefCell::new(Vec::new()) };
    static ACTIVE_INLINE: Cell<Option<u64>> = const { Cell::new(None) };
    static INLINE_VISIBLE: Cell<bool> = const { Cell::new(false) };
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    static RICH_CLIPBOARD: RefCell<Option<ClipboardPayload>> = const { RefCell::new(None) };
}

fn next_id() -> u64 {
    NEXT_ID.with(|n| {
        let v = n.get();
        n.set(v + 1);
        v
    })
}

fn with_session<R>(id: u64, f: impl FnOnce(&mut DraftSession) -> R) -> Option<R> {
    SESSIONS.with(|s| s.try_borrow_mut().ok()?.iter_mut().find(|d| d.id == id).map(f))
}

fn main_ui() -> Option<Desktop> {
    HOST.with(|h| h.borrow().as_ref().and_then(|host| host.ui.upgrade()))
}

/// True once `compose_pane::install` has bound the UI host.
pub fn is_installed() -> bool {
    HOST.with(|h| h.borrow().is_some())
}

/// True when the inline compose pane is currently shown in the reading pane.
#[allow(dead_code)]
pub fn is_inline_visible() -> bool {
    INLINE_VISIBLE.with(Cell::get)
}

/// Installs inline compose callbacks, drag-and-drop/IME hooks, and the autosave timer.
pub fn install(ui: &Desktop, runner: JobRunner) {
    let autosave_timer = Timer::default();
    autosave_timer.start(TimerMode::Repeated, AUTOSAVE_INTERVAL, tick_autosave);
    HOST.with(|h| {
        *h.borrow_mut() = Some(ComposeHost {
            ui: ui.as_weak(),
            runner,
            spell: SpellWorker::new(),
            _autosave_timer: autosave_timer,
        });
    });

    // Inline ComposePane callbacks on Desktop
    ui.on_compose_action(|name, arg| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_action(id, name.as_str(), arg.as_str());
        }
    });
    ui.on_compose_switch_tab(|id| {
        if id > 0 {
            focus_inline_session(id as u64);
        }
    });
    ui.on_compose_field_edited(|field, val| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_field_edited(id, field.as_str(), val.as_str());
        }
    });
    ui.on_compose_key_pressed(|text, ctrl, shift, alt| {
        ACTIVE_INLINE
            .with(Cell::get)
            .is_some_and(|id| handle_key_pressed(id, text.as_str(), ctrl, shift, alt))
    });
    ui.on_compose_pointer_down(|x, y, shift, clicks| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_pointer_down(id, x, y, shift, clicks);
        }
    });
    ui.on_compose_pointer_move(|x, y| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_pointer_move(id, x, y);
        }
    });
    ui.on_compose_pointer_up(|| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            with_session(id, |s| s.drag_anchor = None);
        }
    });
    ui.on_compose_hover_body(|hovered| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            with_session(id, |s| s.pointer_in_body = hovered);
        }
    });
    ui.on_compose_resized(|w| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_resized(id, w);
        }
    });
    ui.on_compose_focus_changed(|focused| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_focus_changed(id, focused);
        }
    });
    ui.on_compose_set_value(|v| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            with_session(id, |s| {
                s.doc.accessible_set_value(v.as_str());
                s.mark_dirty();
            });
            refresh_session(id);
            schedule_spell(id);
        }
    });
    ui.on_compose_set_selection(|a, f| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            with_session(id, |s| {
                s.doc.accessible_set_selection(a.max(0) as usize, f.max(0) as usize);
            });
            refresh_session(id);
        }
    });
    ui.on_compose_remove_file(|file_id| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_remove_file(id, file_id.as_str());
        }
    });
    ui.on_compose_apply_spell(|suggestion| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_apply_spell(id, suggestion.as_str());
        }
    });

    // Hook winit window events on Desktop for drag-and-drop and OS IME when inline compose is active.
    install_winit_hooks(ui.window(), None);
}

/// Installs OS drag-and-drop (`DroppedFile`, `HoveredFile`) and IME (`WindowEvent::Ime`)
/// hooks on either the main `Desktop` window (`session_override == None`) or a popped-out
/// `ComposeWindow` (`session_override == Some(id)`).
fn install_winit_hooks(window: &slint::Window, session_override: Option<u64>) {
    window.on_winit_window_event(move |_win, event| {
        let target_id = match session_override {
            Some(id) => Some(id),
            None => {
                if INLINE_VISIBLE.with(Cell::get) {
                    ACTIVE_INLINE.with(Cell::get)
                } else {
                    None
                }
            }
        };
        let Some(id) = target_id else {
            return EventResult::Propagate;
        };
        match event {
            winit::event::WindowEvent::CursorMoved { position, .. } => {
                let scale = _win.scale_factor().max(1.0);
                let logical_y = position.y as f32 / scale;
                let header_cutoff = if session_override.is_some() { 200.0 } else { 240.0 };
                with_session(id, |s| s.pointer_in_body = logical_y >= header_cutoff);
                EventResult::Propagate
            }
            winit::event::WindowEvent::HoveredFile(_) => {
                with_session(id, |s| s.drop_hover = true);
                refresh_session(id);
                EventResult::Propagate
            }
            winit::event::WindowEvent::HoveredFileCancelled => {
                with_session(id, |s| s.drop_hover = false);
                refresh_session(id);
                EventResult::Propagate
            }
            winit::event::WindowEvent::DroppedFile(path) => {
                let path = path.clone();
                #[cfg(windows)]
                if let Some(logical_y) = cursor_client_y(_win) {
                    let header_cutoff = if session_override.is_some() { 200.0 } else { 240.0 };
                    with_session(id, |s| s.pointer_in_body = logical_y >= header_cutoff);
                }
                with_session(id, |s| s.drop_hover = false);
                handle_dropped_file(id, path);
                EventResult::PreventDefault
            }
            winit::event::WindowEvent::Ime(ime) => {
                let focused = with_session(id, |s| s.editor_focused).unwrap_or(false);
                if !focused {
                    return EventResult::Propagate;
                }
                match ime {
                    winit::event::Ime::Preedit(text, cursor) => {
                        with_session(id, |s| s.doc.ime_preedit(text, *cursor));
                        refresh_session(id);
                        EventResult::PreventDefault
                    }
                    winit::event::Ime::Commit(text) => {
                        with_session(id, |s| {
                            s.doc.ime_commit(text);
                            s.mark_dirty();
                        });
                        refresh_session(id);
                        schedule_spell(id);
                        EventResult::PreventDefault
                    }
                    winit::event::Ime::Disabled => {
                        with_session(id, |s| s.doc.ime_cancel());
                        refresh_session(id);
                        EventResult::Propagate
                    }
                    winit::event::Ime::Enabled => EventResult::Propagate,
                }
            }
            _ => EventResult::Propagate,
        }
    });
}

/// Opens a new draft inline in the reading pane (keeping any existing drafts open as tabs).
pub fn open_draft(init: DraftInit) -> u64 {
    // If this stored draft ID is already open in a session, focus it instead of duplicating.
    if let Some(ref existing_id) = init.draft_id {
        let already = SESSIONS.with(|s| {
            s.borrow()
                .iter()
                .find(|d| d.account == init.account && d.draft_id.as_deref() == Some(existing_id.as_str()))
                .map(|d| (d.id, d.window.is_some()))
        });
        if let Some((sid, popped)) = already {
            if popped {
                with_session(sid, |s| {
                    if let Some(w) = &s.window {
                        let _ = w.show();
                    }
                });
            } else {
                focus_inline_session(sid);
            }
            return sid;
        }
    }

    let id = next_id();
    let session = DraftSession::from_init(id, init);
    SESSIONS.with(|s| s.borrow_mut().push(session));
    ACTIVE_INLINE.with(|a| a.set(Some(id)));
    INLINE_VISIBLE.with(|v| v.set(true));
    refresh_all();
    schedule_spell(id);
    id
}

/// Returns how many drafts are currently open (inline + popped out).
#[allow(dead_code)]
pub fn open_draft_count() -> usize {
    SESSIONS.with(|s| s.borrow().len())
}

/// True if any open draft has unsaved changes that would be lost on app exit.
pub fn has_unsaved_drafts() -> bool {
    SESSIONS.with(|s| s.borrow().iter().any(DraftSession::would_lose_content))
}

/// Shows the inline draft pane again if any inline drafts are open (e.g. from a pill).
pub fn show_inline_drafts() {
    let target = ACTIVE_INLINE.with(Cell::get).or_else(|| {
        SESSIONS.with(|s| {
            s.borrow()
                .iter()
                .find(|d| d.window.is_none())
                .map(|d| d.id)
        })
    });
    if let Some(id) = target {
        focus_inline_session(id);
    }
}

/// Hides the inline compose pane temporarily so the user can read mail while keeping drafts open.
pub fn hide_inline_temporarily() {
    INLINE_VISIBLE.with(|v| v.set(false));
    refresh_all();
}

/// Updates theme (dark/RTL) on all popped-out compose windows.
pub fn sync_theme(dark: bool, rtl: bool) {
    SESSIONS.with(|s| {
        for session in s.borrow().iter() {
            if let Some(win) = &session.window {
                win.set_dark(dark);
                win.set_rtl(rtl);
                #[cfg(windows)]
                window_theme::apply(win.window(), dark);
            }
        }
    });
}

/// Closes all popped-out compose windows and clears sessions on app shutdown.
pub fn close_all() {
    let sessions = SESSIONS.with(|s| std::mem::take(&mut *s.borrow_mut()));
    for s in &sessions {
        if let Some(win) = &s.window {
            let _ = win.hide();
        }
    }
    ACTIVE_INLINE.with(|a| a.set(None));
    INLINE_VISIBLE.with(|v| v.set(false));
    drop(sessions);
    if let Some(ui) = main_ui() {
        ui.set_compose_view(ComposeView::default());
        ui.set_compose_tabs(ModelRc::default());
        ui.set_open_drafts_count(0);
    }
}

/// Closes any open drafts belonging to a removed account.
pub fn close_account(account: &str) {
    let ids: Vec<u64> = SESSIONS.with(|s| {
        s.borrow()
            .iter()
            .filter(|d| d.account == account)
            .map(|d| d.id)
            .collect()
    });
    for id in ids {
        remove_session(id);
    }
}

/// Called by the job worker when a compose `draft` (manual or autosave) or `send` finishes.
pub fn on_job_done(
    session_id: u64,
    op: &str,
    autosave: bool,
    result: Result<Value, String>,
) {
    let mut next_send: Option<PendingSend> = None;
    let mut close_now = false;

    with_session(session_id, |s| match (op, result) {
        ("draft", Ok(v)) => {
            if let Some(id) = v["id"].as_str().or_else(|| v["draftId"].as_str()) {
                s.draft_id = Some(id.to_owned());
            }
            if let Some(rev) = v["revision"].as_u64() {
                s.draft_base["revision"] = json!(rev);
            }
            // Clear picked payloads now that the store holds them under their IDs.
            for f in &mut s.files {
                f.picked = None;
            }
            if let Some(obj) = s.draft_base.as_object_mut() {
                obj.remove("quoteSource");
                obj.remove("forwardSource");
                obj.remove("attachedMessage");
            }
            if autosave {
                next_send = s.guard.finish_autosave(true);
            } else {
                s.guard.manual_save_succeeded();
            }
            s.autosave_note = if s.guard.is_dirty() {
                i18n::tr("Unsaved changes").to_owned()
            } else {
                i18n::tr("Saved").to_owned()
            };
            if let Some(err) = v["error"].as_str() {
                s.status = err.to_owned();
            } else {
                s.status.clear();
            }
        }
        ("draft", Err(err)) => {
            if autosave {
                let _ = s.guard.finish_autosave(false);
                s.autosave_note = i18n::tr("Autosave paused").to_owned();
            } else {
                s.guard.autosave_inflight = false;
            }
            s.status = err;
        }
        ("send", Ok(v)) => {
            if let Some(err) = v["error"].as_str() {
                if let Some(id) = v["draftId"].as_str() {
                    s.draft_id = Some(id.to_owned());
                }
                if let Some(rev) = v["revision"].as_u64() {
                    s.draft_base["revision"] = json!(rev);
                }
                s.draft_base["retrySaved"] = json!(true);
                for f in &mut s.files {
                    f.picked = None;
                }
                s.guard.send_failed();
                s.status = err.to_owned();
            } else {
                close_now = true;
            }
        }
        ("send", Err(err)) => {
            s.guard.send_failed();
            s.status = err;
        }
        _ => {}
    });

    if close_now {
        remove_session(session_id);
        return;
    }
    refresh_session(session_id);
    if let Some(pending) = next_send {
        dispatch_send_now(session_id, pending);
    }
}

// ---------------------------------------------------------------------------
// Internal actions, keyboard/pointer handling, pop-out, autosave, drop files
// ---------------------------------------------------------------------------

fn focus_inline_session(id: u64) {
    ACTIVE_INLINE.with(|a| a.set(Some(id)));
    INLINE_VISIBLE.with(|v| v.set(true));
    refresh_all();
}

fn remove_session(id: u64) {
    let removed = SESSIONS.with(|s| {
        let mut list = s.borrow_mut();
        let idx = list.iter().position(|d| d.id == id)?;
        Some(list.remove(idx))
    });
    if let Some(mut s) = removed {
        if let Some(win) = s.window.take() {
            let _ = win.hide();
        }
    }
    if ACTIVE_INLINE.with(Cell::get) == Some(id) {
        let next = SESSIONS.with(|s| {
            s.borrow()
                .iter()
                .find(|d| d.window.is_none())
                .map(|d| d.id)
        });
        ACTIVE_INLINE.with(|a| a.set(next));
        if next.is_none() {
            INLINE_VISIBLE.with(|v| v.set(false));
        }
    }
    refresh_all();
}

fn tick_autosave() {
    let candidates: Vec<(u64, String, Value, Vec<Arc<Picked>>, u64)> = SESSIONS.with(|s| {
        let mut list = s.borrow_mut();
        let mut jobs = Vec::new();
        for session in list.iter_mut() {
            if session.guard.can_start_autosave(
                session.attaching,
                session.scheduling,
                session.discard_confirm,
            ) && session.last_edit.elapsed() >= AUTOSAVE_IDLE
            {
                let gen = session.guard.begin_autosave();
                session.autosave_note = i18n::tr("Saving…").to_owned();
                let req = session.build_job("draft", true, None);
                jobs.push((
                    session.id,
                    session.account.clone(),
                    req,
                    session.held_files(),
                    gen,
                ));
            }
        }
        jobs
    });

    for (id, account, req, files, gen) in candidates {
        refresh_session(id);
        let _ = gen;
        run_job(id, account, req, files, true);
    }
}

fn run_job(session_id: u64, account: String, req: Value, files: Vec<Arc<Picked>>, autosave: bool) {
    let runner = HOST.with(|h| h.borrow().as_ref().map(|host| host.runner.clone()));
    if let Some(runner) = runner {
        runner(session_id, account, req, files, autosave);
    }
}

fn dispatch_send_now(session_id: u64, kind: PendingSend) {
    let prepared = with_session(session_id, |s| {
        let schedule_at = if kind == PendingSend::Schedule {
            match timed::when(
                &s.schedule_preset,
                &s.schedule_custom,
                chrono::Utc::now(),
                &crate::zones::local(),
            ) {
                Ok(at) => Some(at),
                Err(e) => {
                    s.guard.send_failed();
                    s.status = e.to_string();
                    return None;
                }
            }
        } else {
            None
        };
        s.sync_inline_pictures();
        s.status = i18n::tr("Sending…").to_owned();
        let req = s.build_job("send", false, schedule_at);
        Some((s.account.clone(), req, s.held_files()))
    })
    .flatten();

    refresh_session(session_id);
    if let Some((account, req, files)) = prepared {
        run_job(session_id, account, req, files, false);
    }
}

fn handle_action(id: u64, name: &str, arg: &str) {
    match name {
        "hide-inline" => {
            hide_inline_temporarily();
            return;
        }
        "new-draft" => {
            if let Some(ui) = main_ui() {
                ui.invoke_cmd("Compose".into());
            }
            return;
        }
        "popout" => {
            pop_out_session(id);
            return;
        }
        "dock" => {
            dock_session(id);
            return;
        }
        "discard" => {
            let should_confirm = with_session(id, |s| {
                if s.would_lose_content() {
                    s.discard_confirm = true;
                    true
                } else {
                    false
                }
            })
            .unwrap_or(false);
            if should_confirm {
                refresh_session(id);
            } else {
                remove_session(id);
            }
            return;
        }
        "discard-cancel" => {
            with_session(id, |s| s.discard_confirm = false);
            refresh_session(id);
            return;
        }
        "discard-confirm" => {
            remove_session(id);
            return;
        }
        "discard-save" => {
            handle_action(id, "save", "");
            with_session(id, |s| s.discard_confirm = false);
            refresh_session(id);
            return;
        }
        "send" | "schedule" => {
            let kind = if name == "schedule" {
                PendingSend::Schedule
            } else {
                PendingSend::SendNow
            };
            let decision = with_session(id, |s| {
                if s.attaching > 0 {
                    s.status = i18n::tr("Wait for the files to finish attaching.").to_owned();
                    return SendDecision::AlreadySending;
                }
                s.guard.request_send(kind)
            })
            .unwrap_or(SendDecision::AlreadySending);
            match decision {
                SendDecision::DispatchNow => dispatch_send_now(id, kind),
                SendDecision::WaitForAutosave => {
                    with_session(id, |s| s.status = i18n::tr("Finishing draft save before sending…").to_owned());
                    refresh_session(id);
                }
                SendDecision::AlreadySending => refresh_session(id),
            }
            return;
        }
        "save" => {
            let job = with_session(id, |s| {
                if s.attaching > 0 || s.guard.sending || s.guard.autosave_inflight {
                    return None;
                }
                s.guard.begin_manual_save();
                s.autosave_note = i18n::tr("Saving…").to_owned();
                let req = s.build_job("draft", false, None);
                Some((s.account.clone(), req, s.held_files()))
            })
            .flatten();
            refresh_session(id);
            if let Some((account, req, files)) = job {
                run_job(id, account, req, files, false);
            }
            return;
        }
        "attach" => {
            pick_files_for_session(id);
            return;
        }
        "insert-picture" => {
            pick_picture_for_session(id, false);
            return;
        }
        "paste-picture" => {
            pick_picture_for_session(id, true);
            return;
        }
        _ => {}
    }

    let mut need_spell = false;
    with_session(id, |s| {
        s.active_spell = None;
        match name {
            "toggle-cc-bcc" => s.show_cc_bcc = !s.show_cc_bcc,
            "toggle-schedule" => s.scheduling = !s.scheduling,
            "remove-quote" => {
                s.has_quote = false;
                s.sync_inline_pictures();
                s.mark_dirty();
            }
            "undo" => {
                if s.doc.undo() {
                    s.sync_inline_pictures();
                    s.mark_dirty();
                    need_spell = true;
                }
            }
            "redo" => {
                if s.doc.redo() {
                    s.sync_inline_pictures();
                    s.mark_dirty();
                    need_spell = true;
                }
            }
            "bold" => { s.doc.toggle_bold(); s.mark_dirty(); }
            "italic" => { s.doc.toggle_italic(); s.mark_dirty(); }
            "underline" => { s.doc.toggle_underline(); s.mark_dirty(); }
            "strike" => { s.doc.toggle_strikethrough(); s.mark_dirty(); }
            "code" => { s.doc.toggle_code(); s.mark_dirty(); need_spell = true; }
            "font" => {
                s.doc.set_font_family((!arg.is_empty()).then(|| arg.to_owned()));
                s.mark_dirty();
            }
            "size" => {
                if let Ok(n) = arg.parse::<u16>() {
                    s.doc.set_font_size(Some(n));
                    s.mark_dirty();
                }
            }
            "grow-font" => { s.doc.step_font_size(1); s.mark_dirty(); }
            "shrink-font" => { s.doc.step_font_size(-1); s.mark_dirty(); }
            "color" => {
                s.doc.set_color(parse_hex(arg));
                s.mark_dirty();
            }
            "highlight" => {
                s.doc.set_highlight(parse_hex(arg));
                s.mark_dirty();
            }
            "bullets" => { s.doc.toggle_list(BlockKind::BulletItem); s.mark_dirty(); }
            "numbers" => { s.doc.toggle_list(BlockKind::NumberedItem); s.mark_dirty(); }
            "indent" => { s.doc.indent(); s.mark_dirty(); }
            "outdent" => { s.doc.outdent(); s.mark_dirty(); }
            "align-left" => { s.doc.set_align(TextAlign::Left); s.mark_dirty(); }
            "align-center" => { s.doc.set_align(TextAlign::Center); s.mark_dirty(); }
            "align-right" => { s.doc.set_align(TextAlign::Right); s.mark_dirty(); }
            "align-justify" => { s.doc.set_align(TextAlign::Justify); s.mark_dirty(); }
            "dir-ltr" => { s.doc.set_dir(BlockDir::Ltr); s.mark_dirty(); }
            "dir-rtl" => { s.doc.set_dir(BlockDir::Rtl); s.mark_dirty(); }
            "quote" => {
                let next = if s.doc.active_format().kind == BlockKind::Quote {
                    BlockKind::Paragraph
                } else {
                    BlockKind::Quote
                };
                s.doc.set_block_kind(next);
                s.mark_dirty();
            }
            "hr" => { s.doc.insert_horizontal_rule(); s.mark_dirty(); }
            "clear" => { s.doc.clear_formatting(); s.mark_dirty(); }
            "toggle-plain" => {
                let next = !s.doc.plain_text_mode;
                s.doc.set_plain_text_mode(next);
                s.mark_dirty();
            }
            "toggle-link" => {
                s.link_open = !s.link_open;
                if s.link_open {
                    s.link_url = s.doc.active_format().link;
                }
            }
            "apply-link" => {
                match s.doc.set_link(arg) {
                    Ok(()) => {
                        s.link_open = false;
                        s.link_url.clear();
                        s.status.clear();
                        s.mark_dirty();
                        need_spell = true;
                    }
                    Err(e) => s.status = e.to_string(),
                }
            }
            "remove-link" => {
                s.doc.remove_link();
                s.link_open = false;
                s.link_url.clear();
                s.mark_dirty();
            }
            "spell-lang" => {
                s.spell_lang = SpellLang::from_key(arg);
                need_spell = true;
            }
            "spell-ignore" => {
                let w = arg.to_owned();
                HOST.with(|h| {
                    if let Some(host) = h.borrow().as_ref() {
                        host.spell.request(move |engine| engine.ignore_word(&w));
                    }
                });
                need_spell = true;
            }
            "spell-add" => {
                let w = arg.to_owned();
                let lang = s.spell_lang;
                HOST.with(|h| {
                    if let Some(host) = h.borrow().as_ref() {
                        host.spell.request(move |engine| engine.add_word(&w, lang));
                    }
                });
                need_spell = true;
            }
            "spell-close" => {
                s.active_spell = None;
            }
            _ => {}
        }
    });
    refresh_session(id);
    if need_spell {
        schedule_spell(id);
    }
}

fn handle_field_edited(id: u64, field: &str, value: &str) {
    with_session(id, |s| match field {
        "to" => { s.to = value.to_owned(); s.mark_dirty(); }
        "cc" => { s.cc = value.to_owned(); s.mark_dirty(); }
        "bcc" => { s.bcc = value.to_owned(); s.mark_dirty(); }
        "subject" => { s.subject = value.to_owned(); s.mark_dirty(); }
        "link-url" => { s.link_url = value.to_owned(); }
        "schedule-preset" => { s.schedule_preset = value.to_owned(); }
        "schedule-custom" => {
            s.schedule_custom = value.to_owned();
            s.schedule_preset = "Custom".to_owned();
        }
        _ => {}
    });
    refresh_session(id);
}

fn handle_key_pressed(id: u64, text: &str, ctrl: bool, shift: bool, alt: bool) -> bool {
    let mac = cfg!(target_os = "macos");
    // Check compose formatting / send / save shortcuts first.
    if let Some(cmd) = compose_command(Press { text, ctrl, shift, alt }, mac) {
        match cmd {
            "Bold" => handle_action(id, "bold", ""),
            "Italic" => handle_action(id, "italic", ""),
            "Underline" => handle_action(id, "underline", ""),
            "Link" => handle_action(id, "toggle-link", ""),
            "Bullets" => handle_action(id, "bullets", ""),
            "Numbers" => handle_action(id, "numbers", ""),
            "Grow font" => handle_action(id, "grow-font", ""),
            "Shrink font" => handle_action(id, "shrink-font", ""),
            "Clear" => handle_action(id, "clear", ""),
            "Align left" => handle_action(id, "align-left", ""),
            "Align center" => handle_action(id, "align-center", ""),
            "Align right" => handle_action(id, "align-right", ""),
            "Justify" => handle_action(id, "align-justify", ""),
            "Editor undo" => handle_action(id, "undo", ""),
            "Editor redo" => handle_action(id, "redo", ""),
            "Save draft" => handle_action(id, "save", ""),
            "Send" => {
                let scheduling = with_session(id, |s| s.scheduling).unwrap_or(false);
                handle_action(id, if scheduling { "schedule" } else { "send" }, "");
            }
            "Paste plain" => {
                paste_from_clipboard(id, true);
            }
            _ => {}
        }
        return true;
    }

    // Standard clipboard / select-all shortcuts.
    if ctrl && !alt {
        let lower = text.to_lowercase();
        match (lower.as_str(), shift) {
            ("a" | "ش", false) => {
                with_session(id, |s| s.doc.select_all());
                refresh_session(id);
                return true;
            }
            ("c" | "ؤ", false) => {
                copy_to_clipboard(id, false);
                return true;
            }
            ("x" | "ء", false) => {
                copy_to_clipboard(id, true);
                return true;
            }
            ("v" | "ر", false) => {
                paste_from_clipboard(id, false);
                return true;
            }
            _ => {}
        }
    }

    let is_key = |k: Key| text.chars().eq(std::iter::once(char::from(k)));
    if is_key(Key::Escape) {
        let had_popup = with_session(id, |s| {
            if s.active_spell.is_some() {
                s.active_spell = None;
                true
            } else if s.link_open {
                s.link_open = false;
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
        if had_popup {
            refresh_session(id);
            return true;
        }
        return false;
    }

    let mut edited = false;
    let handled = with_session(id, |s| {
        s.active_spell = None;
        if is_key(Key::LeftArrow) && !alt {
            if ctrl {
                s.layout.move_visual_word_left(&mut s.doc, shift);
            } else {
                s.layout.move_visual_left(&mut s.doc, shift);
            }
            return true;
        }
        if is_key(Key::RightArrow) && !alt {
            if ctrl {
                s.layout.move_visual_word_right(&mut s.doc, shift);
            } else {
                s.layout.move_visual_right(&mut s.doc, shift);
            }
            return true;
        }
        if is_key(Key::UpArrow) && !ctrl && !alt {
            s.layout.move_vertical(&mut s.doc, false, shift);
            return true;
        }
        if is_key(Key::DownArrow) && !ctrl && !alt {
            s.layout.move_vertical(&mut s.doc, true, shift);
            return true;
        }
        if is_key(Key::Home) && !alt {
            if ctrl {
                s.doc.move_doc_start(shift);
            } else {
                s.layout.move_line_edge(&mut s.doc, false, shift);
            }
            return true;
        }
        if is_key(Key::End) && !alt {
            if ctrl {
                s.doc.move_doc_end(shift);
            } else {
                s.layout.move_line_edge(&mut s.doc, true, shift);
            }
            return true;
        }
        if is_key(Key::Backspace) && !alt {
            if ctrl {
                s.doc.delete_word_backward();
            } else {
                s.doc.backspace();
            }
            s.sync_inline_pictures();
            s.mark_dirty();
            edited = true;
            return true;
        }
        if is_key(Key::Delete) && !alt {
            if ctrl {
                s.doc.delete_word_forward();
            } else {
                s.doc.delete_forward();
            }
            s.sync_inline_pictures();
            s.mark_dirty();
            edited = true;
            return true;
        }
        if is_key(Key::Return) && !ctrl && !alt {
            s.doc.insert_newline();
            s.mark_dirty();
            edited = true;
            return true;
        }
        if is_key(Key::Tab) && !ctrl && !alt {
            let in_list = matches!(
                s.doc.active_format().kind,
                BlockKind::BulletItem | BlockKind::NumberedItem
            );
            if in_list {
                if shift {
                    s.doc.outdent();
                } else {
                    s.doc.indent();
                }
            } else if !shift {
                s.doc.insert_text("    ");
            } else {
                s.doc.outdent();
            }
            s.mark_dirty();
            edited = true;
            return true;
        }
        // Printable character input
        if !ctrl && !alt && !text.is_empty() && !text.chars().all(char::is_control) {
            // Skip Slint private-use key codes (U+F700..U+F8FF).
            if text.chars().any(|c| ('\u{F700}'..='\u{F8FF}').contains(&c)) {
                return false;
            }
            s.doc.insert_text(text);
            s.mark_dirty();
            edited = true;
            return true;
        }
        false
    })
    .unwrap_or(false);

    if handled {
        refresh_session(id);
        if edited {
            schedule_spell(id);
        }
    }
    handled
}

fn handle_pointer_down(id: u64, x: f32, y: f32, shift: bool, clicks: i32) {
    let mut spell_lookup: Option<(SpellHitRect, SpellLang)> = None;
    with_session(id, |s| {
        s.active_spell = None;
        s.layout.clear_preferred_x();
        if clicks >= 3 {
            let sel = s.layout.block_selection_at(&s.doc, x, y);
            s.doc.set_selection(sel);
            s.drag_anchor = None;
            return;
        }
        if clicks == 2 {
            let sel = s.layout.word_selection_at(&s.doc, x, y);
            s.doc.set_selection(sel);
            s.drag_anchor = None;
            return;
        }
        let pos = s.layout.hit_test(x, y);
        let anchor = if shift { s.doc.selection.anchor } else { pos };
        s.doc.set_selection(DocSelection { anchor, focus: pos });
        s.drag_anchor = Some(anchor);

        // If user clicked directly on a misspelled word, fetch offline suggestions.
        if !shift {
            if let Some(hit) = s
                .spell_rects
                .iter()
                .find(|r| x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h)
                .cloned()
            {
                spell_lookup = Some((hit, s.spell_lang));
            }
        }
    });
    refresh_session(id);

    if let Some((hit, lang)) = spell_lookup {
        let word = hit.word.clone();
        HOST.with(|h| {
            if let Some(host) = h.borrow().as_ref() {
                host.spell.request(move |engine| {
                    let suggestions = engine.suggest(&word, lang, 6);
                    let _ = slint::invoke_from_event_loop(move || {
                        with_session(id, |s| {
                            s.active_spell = Some((hit, suggestions));
                        });
                        refresh_session(id);
                    });
                });
            }
        });
    }
}

fn handle_pointer_move(id: u64, x: f32, y: f32) {
    let moved = with_session(id, |s| {
        let anchor = s.drag_anchor?;
        let focus = s.layout.hit_test(x, y);
        s.doc.set_selection(DocSelection { anchor, focus });
        Some(())
    })
    .flatten()
    .is_some();
    if moved {
        refresh_session(id);
    }
}

fn handle_resized(id: u64, width: f32) {
    if width < 80.0 {
        return;
    }
    let changed = with_session(id, |s| {
        if (s.layout.viewport_width() - width).abs() > 1.0 {
            s.layout.rebuild(&s.doc, width, &s.picture_sizes);
            true
        } else {
            false
        }
    })
    .unwrap_or(false);
    if changed {
        refresh_session(id);
    }
}

fn handle_focus_changed(id: u64, focused: bool) {
    with_session(id, |s| {
        s.editor_focused = focused;
        if !focused && s.doc.is_composing() {
            s.doc.ime_cancel();
        }
        // Enable OS IME on the active window while the custom rich editor has focus.
        let win_opt: Option<&slint::Window> = s.window.as_ref().map(|w| w.window());
        if let Some(win) = win_opt {
            let _ = win.with_winit_window(|ww| ww.set_ime_allowed(focused));
        } else if let Some(ui) = main_ui() {
            let _ = ui.window().with_winit_window(|ww| ww.set_ime_allowed(focused));
        }
    });
    refresh_session(id);
}

fn handle_remove_file(id: u64, file_id: &str) {
    with_session(id, |s| {
        s.files.retain(|f| f.id != file_id);
        s.picture_sizes.remove(file_id);
        s.doc.remove_picture(file_id);
        s.bytes = s.files.iter().map(|f| f.size).sum();
        s.mark_dirty();
    });
    refresh_session(id);
}

fn handle_apply_spell(id: u64, suggestion: &str) {
    let applied = with_session(id, |s| {
        let (hit, _) = s.active_spell.take()?;
        if s.doc
            .replace_range_in_block(hit.block, hit.start, hit.end, suggestion)
        {
            s.mark_dirty();
            Some(())
        } else {
            None
        }
    })
    .flatten()
    .is_some();
    if applied {
        refresh_session(id);
        schedule_spell(id);
    }
}

fn copy_to_clipboard(id: u64, is_cut: bool) {
    let payload = with_session(id, |s| {
        let p = if is_cut {
            let p = s.doc.cut();
            if !p.is_empty() {
                s.sync_inline_pictures();
                s.mark_dirty();
            }
            p
        } else {
            s.doc.copy()
        };
        p
    })
    .unwrap_or_default();
    if payload.is_empty() {
        return;
    }
    let plain = payload.plain.clone();
    RICH_CLIPBOARD.with(|c| *c.borrow_mut() = Some(payload));
    if let Ok(mut cb) = arboard::Clipboard::new() {
        let _ = cb.set_text(plain);
    }
    if is_cut {
        refresh_session(id);
        schedule_spell(id);
    }
}

fn paste_from_clipboard(id: u64, plain_only: bool) {
    let sys_text = arboard::Clipboard::new()
        .ok()
        .and_then(|mut cb| cb.get_text().ok());
    if let Some(text) = sys_text {
        let internal = RICH_CLIPBOARD.with(|c| c.borrow().clone());
        with_session(id, |s| {
            if !plain_only {
                if let Some(rich) = internal.filter(|r| r.plain == text) {
                    s.doc.paste_rich(&rich);
                } else if text.contains("<") && (text.contains("</") || text.contains("<br")) {
                    // Only treat as plain text unless it came from our rich clipboard;
                    // typed/copied plain HTML snippets stay literal text unless rich!
                    s.doc.paste_plain(&text);
                } else {
                    s.doc.paste_plain(&text);
                }
            } else {
                s.doc.paste_plain(&text);
            }
            s.mark_dirty();
        });
        refresh_session(id);
        schedule_spell(id);
    } else if !plain_only {
        // No text on clipboard: check if clipboard holds a picture!
        pick_picture_for_session(id, true);
    }
}

fn handle_dropped_file(id: u64, path: PathBuf) {
    let Some((in_body, plain_text, used, count)) = with_session(id, |s| {
        s.attaching += 1;
        (s.pointer_in_body, s.doc.plain_text_mode, s.bytes, s.files.len())
    }) else {
        return;
    };
    let kind = classify_drop(&path, in_body, plain_text);
    std::thread::spawn(move || match kind {
        DropKind::InlinePicture => {
            let res = pictures::guard_insert(|| pictures::insert(Some(path.clone())).map(Some));
            let _ = slint::invoke_from_event_loop(move || {
                finish_picture_insert(id, res);
            });
        }
        DropKind::Attachment => {
            let (files, problems) = attachments::read_picked(&[path], used, count);
            let _ = slint::invoke_from_event_loop(move || {
                finish_files_attach(id, files, problems);
            });
        }
    });
}

fn pick_files_for_session(id: u64) {
    let Some((used, count, dialog)) = with_session(id, |s| {
        let handle = s
            .window
            .as_ref()
            .map(|w| w.window().window_handle())
            .or_else(|| main_ui().map(|u| u.window().window_handle()));
        let mut d = rfd::AsyncFileDialog::new().set_title(i18n::tr("Attach files"));
        if let Some(h) = &handle {
            d = d.set_parent(h);
        }
        s.attaching += 1;
        (s.bytes, s.files.len(), d.pick_files())
    }) else {
        return;
    };
    std::thread::spawn(move || {
        let picked = attachments::block_on(dialog).unwrap_or_default();
        let paths: Vec<PathBuf> = picked.iter().map(|f| f.path().to_owned()).collect();
        let (files, problems) = attachments::read_picked(&paths, used, count);
        let _ = slint::invoke_from_event_loop(move || {
            finish_files_attach(id, files, problems);
        });
    });
}

fn pick_picture_for_session(id: u64, paste: bool) {
    let Some(dialog) = with_session(id, |s| {
        let dialog = (!paste).then(|| {
            let handle = s
                .window
                .as_ref()
                .map(|w| w.window().window_handle())
                .or_else(|| main_ui().map(|u| u.window().window_handle()));
            let mut d = rfd::AsyncFileDialog::new()
                .set_title(i18n::tr("Insert picture"))
                .add_filter(i18n::tr("Pictures"), &["png", "jpg", "jpeg", "gif", "webp"]);
            if let Some(h) = &handle {
                d = d.set_parent(h);
            }
            d.pick_file()
        });
        s.attaching += 1;
        dialog
    }) else {
        return;
    };
    std::thread::spawn(move || {
        let res = pictures::guard_insert(|| match dialog {
            None => pictures::insert(None).map(Some),
            Some(d) => attachments::block_on(d)
                .map(|file| pictures::insert(Some(file.path().to_owned())))
                .transpose(),
        });
        let _ = slint::invoke_from_event_loop(move || {
            finish_picture_insert(id, res);
        });
    });
}

fn finish_files_attach(id: u64, files: Vec<Arc<Picked>>, mut problems: Vec<String>) {
    with_session(id, |s| {
        s.attaching = s.attaching.saturating_sub(1);
        for f in files {
            let size = f.bytes.len() as u64;
            if s.files.len() >= attachments::MAX_FILES {
                problems.push(i18n::tr("Too many attachments.").to_owned());
                break;
            }
            if s.bytes + size > attachments::SEND_LIMIT {
                let safe = crate::bidi::safe_identity(&f.name);
                problems.push(i18n::tr2(
                    "{} would take this message past the {} limit.",
                    &safe,
                    &attachments::size_label(attachments::SEND_LIMIT),
                ));
                continue;
            }
            s.bytes += size;
            s.files.push(SessionFile {
                id: f.id.clone(),
                name: f.name.clone(),
                size,
                quoted_picture: false,
                picked: Some(f),
                preview: None,
            });
            s.mark_dirty();
        }
        if !problems.is_empty() {
            s.status = problems.join(" ");
        }
    });
    refresh_session(id);
}

fn finish_picture_insert(id: u64, result: std::result::Result<Option<Arc<Picked>>, String>) {
    with_session(id, |s| {
        s.attaching = s.attaching.saturating_sub(1);
        match result {
            Ok(Some(file)) => {
                let size = file.bytes.len() as u64;
                if s.files.len() >= attachments::MAX_FILES || s.bytes + size > attachments::SEND_LIMIT
                {
                    s.status = i18n::tr("This picture would take the message past the attachment size limit.").to_owned();
                    return;
                }
                let decoded = decode_slint_preview(&file.bytes);
                let (w, h) = decoded.as_ref().map(|(_, w, h)| (*w, *h)).unwrap_or((180, 120));
                let fid = file.id.clone();
                let alt = Path::new(&file.name)
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("")
                    .to_owned();
                s.bytes += size;
                s.picture_sizes.insert(fid.clone(), (w, h));
                s.files.push(SessionFile {
                    id: fid.clone(),
                    name: file.name.clone(),
                    size,
                    quoted_picture: false,
                    picked: Some(file),
                    preview: decoded,
                });
                s.doc.insert_picture(&fid, &alt, Some(w), Some(h));
                s.mark_dirty();
            }
            Ok(None) => {}
            Err(e) => s.status = e,
        }
    });
    refresh_session(id);
}

fn decode_slint_preview(bytes: &[u8]) -> Option<(Image, u32, u32)> {
    let img = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (w, h) = (img.width(), img.height());
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(img.as_raw(), w, h);
    Some((Image::from_rgba8(buf), w, h))
}

fn pop_out_session(id: u64) {
    let already = with_session(id, |s| s.window.is_some()).unwrap_or(true);
    if already {
        return;
    }
    let Ok(win) = ComposeWindow::new() else { return };
    if let Some(ui) = main_ui() {
        win.set_dark(ui.get_dark());
        win.set_rtl(ui.get_rtl());
    }

    win.on_action(move |name, arg| handle_action(id, name.as_str(), arg.as_str()));
    win.on_field_edited(move |field, val| handle_field_edited(id, field.as_str(), val.as_str()));
    win.on_key_pressed(move |t, c, s, a| handle_key_pressed(id, t.as_str(), c, s, a));
    win.on_editor_pointer_down(move |x, y, s, n| handle_pointer_down(id, x, y, s, n));
    win.on_editor_pointer_move(move |x, y| handle_pointer_move(id, x, y));
    win.on_editor_pointer_up(move || {
        with_session(id, |s| s.drag_anchor = None);
    });
    win.on_editor_hover_body(move |h| {
        with_session(id, |s| s.pointer_in_body = h);
    });
    win.on_editor_resized(move |w| handle_resized(id, w));
    win.on_editor_focus_changed(move |f| handle_focus_changed(id, f));
    win.on_editor_set_value(move |v| {
        with_session(id, |s| {
            s.doc.accessible_set_value(v.as_str());
            s.mark_dirty();
        });
        refresh_session(id);
        schedule_spell(id);
    });
    win.on_editor_set_selection(move |a, f| {
        with_session(id, |s| {
            s.doc.accessible_set_selection(a.max(0) as usize, f.max(0) as usize);
        });
        refresh_session(id);
    });
    win.on_remove_file(move |fid| handle_remove_file(id, fid.as_str()));
    win.on_apply_spell(move |sug| handle_apply_spell(id, sug.as_str()));

    win.window().on_close_requested(move || {
        let confirm = with_session(id, |s| {
            if s.would_lose_content() && !s.discard_confirm {
                s.discard_confirm = true;
                true
            } else {
                false
            }
        })
        .unwrap_or(false);
        if confirm {
            refresh_session(id);
            return slint::CloseRequestResponse::KeepWindowShown;
        }
        remove_session(id);
        slint::CloseRequestResponse::HideWindow
    });

    install_winit_hooks(win.window(), Some(id));
    let _ = win.show();
    #[cfg(windows)]
    window_theme::apply(win.window(), win.get_dark());

    with_session(id, |s| s.window = Some(win));
    if ACTIVE_INLINE.with(Cell::get) == Some(id) {
        let next = SESSIONS.with(|s| {
            s.borrow()
                .iter()
                .find(|d| d.window.is_none())
                .map(|d| d.id)
        });
        ACTIVE_INLINE.with(|a| a.set(next));
        if next.is_none() {
            INLINE_VISIBLE.with(|v| v.set(false));
        }
    }
    refresh_all();
}

fn dock_session(id: u64) {
    with_session(id, |s| {
        if let Some(win) = s.window.take() {
            let _ = win.hide();
        }
    });
    ACTIVE_INLINE.with(|a| a.set(Some(id)));
    INLINE_VISIBLE.with(|v| v.set(true));
    refresh_all();
}

fn schedule_spell(id: u64) {
    let Some((doc, lang, serial)) = with_session(id, |s| {
        s.spell_serial = s.spell_serial.wrapping_add(1);
        (s.doc.clone(), s.spell_lang, s.spell_serial)
    }) else {
        return;
    };
    if lang == SpellLang::Off {
        with_session(id, |s| s.misspellings.clear());
        refresh_session(id);
        return;
    }
    HOST.with(|h| {
        if let Some(host) = h.borrow().as_ref() {
            host.spell.request(move |engine| {
                let hits = engine.check_document(&doc, lang);
                let _ = slint::invoke_from_event_loop(move || {
                    let updated = with_session(id, |s| {
                        if s.spell_serial == serial {
                            s.misspellings = hits;
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                    if updated {
                        refresh_session(id);
                    }
                });
            });
        }
    });
}

fn refresh_all() {
    let ids: Vec<u64> = SESSIONS.with(|s| s.borrow().iter().map(|d| d.id).collect());
    for id in ids {
        refresh_session(id);
    }
    sync_inline_chrome();
}

fn sync_inline_chrome() {
    let Some(ui) = main_ui() else { return };
    let active = ACTIVE_INLINE.with(Cell::get);
    let visible = INLINE_VISIBLE.with(Cell::get);
    let (tabs, total_count) = SESSIONS.with(|s| {
        let list = s.borrow();
        let tabs: Vec<ComposeTab> = list
            .iter()
            .filter(|d| d.window.is_none())
            .map(|d| ComposeTab {
                id: d.id as i32,
                title: d.display_title().into(),
                active: Some(d.id) == active,
                dirty: d.guard.is_dirty(),
                popped: false,
            })
            .collect();
        (tabs, list.len() as i32)
    });
    ui.set_open_drafts_count(total_count);
    ui.set_compose_tabs(ModelRc::new(VecModel::from(tabs)));
    if !visible || active.is_none() {
        let mut view = ui.get_compose_view();
        view.open = false;
        ui.set_compose_view(view);
    }
}

fn refresh_session(id: u64) {
    let active_inline = ACTIVE_INLINE.with(Cell::get);
    let inline_visible = INLINE_VISIBLE.with(Cell::get);

    let built = with_session(id, |s| {
        let w = s.layout.viewport_width();
        s.layout.rebuild(&s.doc, w, &s.picture_sizes);
        let paint = s.layout.paint(&s.doc, &s.misspellings);
        s.spell_rects = paint.spell_rects.clone();
        let fmt = s.doc.active_format();
        let acc = s.doc.accessible_snapshot();

        let (spell_word, spell_block, spell_start, spell_end, sp_x, sp_y, spell_sug) =
            match &s.active_spell {
                Some((hit, sugs)) => (
                    hit.word.clone(),
                    hit.block as i32,
                    hit.start as i32,
                    hit.end as i32,
                    hit.x,
                    hit.y + hit.h + 4.0,
                    sugs.iter().map(SharedString::from).collect::<Vec<_>>(),
                ),
                None => (String::new(), 0, 0, 0, 0.0, 0.0, Vec::new()),
            };

        let view = ComposeView {
            open: s.window.is_some() || (inline_visible && active_inline == Some(s.id)),
            session_id: s.id as i32,
            windowed: s.window.is_some(),
            title: s.display_title().into(),
            account_label: s.account_label.as_str().into(),
            to: s.to.as_str().into(),
            cc: s.cc.as_str().into(),
            bcc: s.bcc.as_str().into(),
            subject: s.subject.as_str().into(),
            show_cc_bcc: s.show_cc_bcc,
            has_quote: s.has_quote,
            quote_summary: s.quote_summary.as_str().into(),
            scheduling: s.scheduling,
            schedule_preset: s.schedule_preset.as_str().into(),
            schedule_custom: s.schedule_custom.as_str().into(),
            schedule_note: if s.scheduling && s.provider != "outlook" {
                i18n::tr("Keep Bareed open to send on time. Otherwise it sends on next start.").into()
            } else {
                SharedString::default()
            },
            autosave_note: s.autosave_note.as_str().into(),
            status: s.status.as_str().into(),
            busy: s.guard.sending,
            dirty: s.guard.is_dirty(),
            discard_confirm: s.discard_confirm,
            drop_hover: s.drop_hover,
            link_open: s.link_open,
            link_url: s.link_url.as_str().into(),
            spell_word: spell_word.into(),
            spell_block,
            spell_start,
            spell_end,
            spell_popup_x: sp_x,
            spell_popup_y: sp_y,
            caret_x: paint.caret.x,
            caret_y: paint.caret.y,
            caret_h: paint.caret.height,
            caret_visible: !s.guard.sending,
            content_height: paint.content_height,
            accessible_text: acc.value.into(),
            accessible_anchor: acc.anchor_byte as i32,
            accessible_focus: acc.focus_byte as i32,
            accessible_format: acc.active_format_summary.into(),
            fmt: ComposeFormatState {
                bold: fmt.bold,
                italic: fmt.italic,
                underline: fmt.underline,
                strikethrough: fmt.strikethrough,
                code: fmt.code,
                bullets: fmt.kind == BlockKind::BulletItem,
                numbers: fmt.kind == BlockKind::NumberedItem,
                quote: fmt.kind == BlockKind::Quote,
                heading: match fmt.kind {
                    BlockKind::Heading(n) => i32::from(n),
                    _ => 0,
                },
                align: match fmt.align {
                    TextAlign::Left => "left",
                    TextAlign::Center => "center",
                    TextAlign::Right => "right",
                    TextAlign::Justify => "justify",
                    TextAlign::Start => "start",
                }
                .into(),
                dir: match fmt.dir {
                    BlockDir::Ltr => "ltr",
                    BlockDir::Rtl => "rtl",
                    BlockDir::Auto => "auto",
                }
                .into(),
                font_family: fmt.font_family.into(),
                font_size: i32::from(fmt.font_size),
                has_color: fmt.color.is_some(),
                color: fmt.color.map(rgb_to_color).unwrap_or_default(),
                has_highlight: fmt.highlight.is_some(),
                highlight: fmt.highlight.map(rgb_to_color).unwrap_or_default(),
                can_undo: fmt.can_undo,
                can_redo: fmt.can_redo,
                plain_text: fmt.plain_text_mode,
                spell_lang: s.spell_lang.as_key().into(),
                word_count: acc.word_count as i32,
            },
        };

        let runs: Vec<ComposeRun> = paint
            .runs
            .into_iter()
            .map(|r| ComposeRun {
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
                text: r.text.into(),
                font_family: r.font_family.into(),
                font_size: r.font_size,
                bold: r.bold,
                italic: r.italic,
                code: r.code,
                is_link: r.is_link,
                has_color: r.color.is_some(),
                color: r.color.map(rgb_to_color).unwrap_or_default(),
                rtl: r.rtl,
            })
            .collect();

        let decor: Vec<ComposeDecor> = paint
            .decor
            .into_iter()
            .map(|d| ComposeDecor {
                kind: match d.kind {
                    DecorKind::ListMarker => 0,
                    DecorKind::QuoteBar => 1,
                    DecorKind::CodeBg => 2,
                    DecorKind::HorizontalRule => 3,
                    DecorKind::TextHighlight => 4,
                    DecorKind::Underline => 5,
                    DecorKind::Strikethrough => 6,
                    DecorKind::ImePreedit => 7,
                    DecorKind::SpellWave => 8,
                },
                x: d.x,
                y: d.y,
                w: d.w,
                h: d.h,
                text: d.text.into(),
                has_color: d.color.is_some(),
                color: d.color.map(rgb_to_color).unwrap_or_default(),
                rtl: d.rtl,
            })
            .collect();

        let sels: Vec<ComposeRect> = paint
            .selection_rects
            .into_iter()
            .map(|r| ComposeRect {
                x: r.x,
                y: r.y,
                w: r.w,
                h: r.h,
            })
            .collect();

        let pics: Vec<ComposePicture> = paint
            .pictures
            .into_iter()
            .map(|p| {
                let image = s
                    .files
                    .iter()
                    .find(|f| f.id == p.id)
                    .and_then(|f| f.preview.as_ref().map(|(img, _, _)| img.clone()))
                    .unwrap_or_default();
                ComposePicture {
                    x: p.x,
                    y: p.y,
                    w: p.w,
                    h: p.h,
                    id: p.id.into(),
                    alt: p.alt.into(),
                    image,
                }
            })
            .collect();

        let active_pics = s.doc.pictures();
        let files: Vec<ComposeFileRow> = s
            .files
            .iter()
            .filter(|f| !f.quoted_picture)
            .map(|f| ComposeFileRow {
                id: f.id.as_str().into(),
                name: f.name.as_str().into(),
                size: if f.id == "original-eml" && f.size == 0 {
                    SharedString::default()
                } else {
                    attachments::size_label(f.size).into()
                },
                inline: active_pics.contains(&f.id),
            })
            .collect();

        let is_windowed = s.window.is_some();
        if let Some(win) = &s.window {
            win.set_view(view.clone());
            win.set_runs(ModelRc::new(VecModel::from(runs.clone())));
            win.set_decor(ModelRc::new(VecModel::from(decor.clone())));
            win.set_selection_rects(ModelRc::new(VecModel::from(sels.clone())));
            win.set_pictures(ModelRc::new(VecModel::from(pics.clone())));
            win.set_files(ModelRc::new(VecModel::from(files.clone())));
            win.set_spell_suggestions(ModelRc::new(VecModel::from(spell_sug.clone())));
        }
        (is_windowed, view, runs, decor, sels, pics, files, spell_sug)
    });

    if let Some((is_windowed, view, runs, decor, sels, pics, files, spell_sug)) = built {
        if !is_windowed && inline_visible && active_inline == Some(id) {
            if let Some(ui) = main_ui() {
                ui.set_compose_view(view);
                ui.set_compose_runs(ModelRc::new(VecModel::from(runs)));
                ui.set_compose_decor(ModelRc::new(VecModel::from(decor)));
                ui.set_compose_selection_rects(ModelRc::new(VecModel::from(sels)));
                ui.set_compose_pictures(ModelRc::new(VecModel::from(pics)));
                ui.set_compose_files(ModelRc::new(VecModel::from(files)));
                ui.set_compose_spell_suggestions(ModelRc::new(VecModel::from(spell_sug)));
            }
        }
    }
    sync_inline_chrome();
}

fn rgb_to_color(rgb: u32) -> Color {
    Color::from_rgb_u8(
        ((rgb >> 16) & 0xFF) as u8,
        ((rgb >> 8) & 0xFF) as u8,
        (rgb & 0xFF) as u8,
    )
}

#[cfg(windows)]
fn cursor_client_y(window: &slint::Window) -> Option<f32> {
    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;

    let binding = window.window_handle();
    let handle = binding.window_handle().ok()?;
    let RawWindowHandle::Win32(h) = handle.as_raw() else {
        return None;
    };
    let mut pt = POINT { x: 0, y: 0 };
    unsafe {
        if GetCursorPos(&mut pt) == 0 {
            return None;
        }
        if ScreenToClient(h.hwnd.get() as _, &mut pt) == 0 {
            return None;
        }
    }
    let scale = window.scale_factor().max(1.0);
    Some(pt.y as f32 / scale)
}

fn parse_hex(raw: &str) -> Option<u32> {
    let hex = raw.trim().strip_prefix('#')?;
    if hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        u32::from_str_radix(hex, 16).ok()
    } else {
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn autosave_guard_never_races_with_send_or_outbox() {
        let mut g = AutosaveGuard::default();
        assert!(!g.is_dirty());
        assert!(!g.can_start_autosave(0, false, false));

        // User edits -> autosave is eligible.
        g.mark_edited();
        assert!(g.can_start_autosave(0, false, false));
        assert!(!g.can_start_autosave(1, false, false), "blocked while attaching");
        assert!(!g.can_start_autosave(0, true, false), "blocked while scheduling");
        assert!(!g.can_start_autosave(0, false, true), "blocked during discard prompt");

        // Start autosave; user clicks Send while autosave is in flight.
        let _gen = g.begin_autosave();
        assert!(!g.can_start_autosave(0, false, false), "never two concurrent autosaves");
        assert_eq!(g.request_send(PendingSend::SendNow), SendDecision::WaitForAutosave);
        assert_eq!(g.request_send(PendingSend::SendNow), SendDecision::AlreadySending);

        // Autosave finishes -> returns the queued Send exactly once, keeping sending=true.
        assert_eq!(g.finish_autosave(true), Some(PendingSend::SendNow));
        assert!(!g.can_start_autosave(0, false, false), "autosave stays off while sending");
        assert_eq!(g.finish_autosave(true), None);

        // If Send fails, user can edit again and autosave resumes safely.
        g.send_failed();
        g.mark_edited();
        assert!(g.can_start_autosave(0, false, false));

        // Edit during an in-flight autosave keeps dirty=true after the old autosave returns.
        let _gen2 = g.begin_autosave();
        g.mark_edited();
        assert_eq!(g.finish_autosave(true), None);
        assert!(g.is_dirty(), "new edit during inflight autosave must remain dirty");
    }

    #[test]
    fn classify_drop_routes_pictures_in_body_inline_and_other_files_as_attachments() {
        for pic in ["photo.png", "photo.JPG", "clip.jpeg", "anim.gif", "hero.webp"] {
            assert_eq!(classify_drop(Path::new(pic), true, false), DropKind::InlinePicture);
            assert_eq!(classify_drop(Path::new(pic), false, false), DropKind::Attachment);
            assert_eq!(classify_drop(Path::new(pic), true, true), DropKind::Attachment);
        }
        for file in ["report.pdf", "notes.txt", "deck.pptx", "archive.zip", "diagram.svg"] {
            assert_eq!(classify_drop(Path::new(file), true, false), DropKind::Attachment);
            assert_eq!(classify_drop(Path::new(file), false, false), DropKind::Attachment);
        }
    }

    #[test]
    fn draft_session_tracks_dirty_and_discard_loss_detection() {
        let blank = DraftSession::from_init(
            1,
            DraftInit {
                account: "a".into(),
                account_label: "user@example.test".into(),
                provider: "imap".into(),
                draft_id: None,
                draft_base: json!({}),
                to: String::new(),
                cc: String::new(),
                bcc: String::new(),
                subject: String::new(),
                body: "\n\n-- \nPat".into(),
                has_quote: false,
                quote_summary: String::new(),
                files: vec![],
                default_rtl: false,
            },
        );
        assert!(!blank.would_lose_content(), "untouched signature-only blank draft closes cleanly");

        let mut edited = blank;
        edited.doc.insert_text("Important update");
        edited.mark_dirty();
        assert!(edited.would_lose_content(), "unsaved typed text must prompt before discarding");

        let job = edited.build_job("draft", true, None);
        assert_eq!(job["op"], "draft");
        assert_eq!(job["autosave"], true);
        assert!(job["body"]["richDoc"].is_object());
        assert!(job["body"]["body"].as_str().unwrap().contains("Important update"));
    }

    #[test]
    fn jobs_refuse_autosave_when_draft_is_in_outbox_or_sending() {
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path()).unwrap();
        store.seed().unwrap();
        let saved = store
            .store_item(
                "sample",
                "drafts",
                json!({"to":"b@example.test","subject":"Hi","body":"Hello","outbox":true}),
                false,
            )
            .unwrap();
        let res = crate::jobs::execute(
            &store,
            "sample",
            json!({
                "op": "draft",
                "autosave": true,
                "body": {
                    "id": saved["id"],
                    "revision": saved["revision"],
                    "to": "b@example.test",
                    "subject": "Hi",
                    "body": "Overwritten"
                }
            }),
        );
        assert!(res.is_err(), "autosave must be refused for Outbox drafts");
        let after = store.record("sample", "drafts", saved["id"].as_str().unwrap()).unwrap();
        assert_eq!(after["body"], "Hello");
    }
}
