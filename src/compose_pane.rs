//! Multi-draft non-blocking compose controller for Bareed.
//!
//! Manages drafts shown inline inside the reading pane (with a compact tab bar
//! for keeping multiple drafts open while reading other mail) and drafts popped
//! out into independent [`ComposeWindow`]s.
//!
//! Responsibilities:
//! - Bridges [`RichDocument`] + [`EditorLayout`] to `ComposePane` / `ComposeWindow`.
//! - Reuses [`crate::compose_recipients::ComposeRecipientState`] for per-draft
//!   recipient chips, debounced autocomplete, keyboard navigation, stale-suggestion
//!   protection, and avatar photo eligibility/provenance rules.
//! - Drives offline spell checking via [`SpellWorker`] with reliable commands,
//!   debounced lightweight snapshots, and revision-checked suggestion application.
//! - Implements a single unified [`DraftLifecycle`] state machine per draft so
//!   autosave, manual Save, Send, Schedule, uncertain outcomes, and attachment
//!   snapshots never race or drop edits.
//! - Prompts before discarding unsaved edits (never dismissing on repeated close).
//! - Handles OS drag-and-drop hit-tested against actual compose and body bounds.
//! - Handles OS IME composition events via winit without persisting preedit text.

mod review;
pub(crate) mod delegated;
mod microsoft;
pub mod signing;
mod unsaved_copy;

pub use unsaved_copy::{copy_changes, question_opens, remove_left_copies};

mod library;
mod mail_merge;
mod mail_tools;
mod quick_parts;
use crate::attachments::{self, Picked};
use crate::avatar::{self, ResolvedAvatar};
use crate::compose_recipients::{
    combine_committed_and_input, is_valid_recipient_entry, parse_recipient_entries,
    recipient_identity, split_committed_and_input, split_display_and_email, split_typed_recipients,
    trailing_autocomplete_query, ComposePrefilledInit, ComposeRecipientState, RecipientIdentity,
    RecipientPolicyEnv,
};
use crate::rich_editor::clipboard::ClipboardPayload;
use crate::rich_editor::layout::{BlockMisspelling, DecorKind, EditorLayout, SpellHitRect};
use crate::rich_editor::{
    Block, BlockDir, BlockKind, DocPos, DocSelection, RichDocument, TextAlign,
};
use crate::shortcuts::{compose_command, Press};
use crate::signature::{self, Signature};
use crate::spellcheck::{SpellLang, SpellWorker};
use crate::timed;
#[cfg(windows)]
use crate::window_theme;
use crate::{
    i18n, pictures, AutocompleteItem, ComposeDecor, ComposeFileRow, ComposeFormatState,
    ComposePicture, ComposeRect, ComposeRun, ComposeTab, ComposeView, ComposeWindow, Desktop,
    KeyChangeRow, RecipientChip,
};
use serde_json::{json, Value};
use slint::platform::Key;
use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::{
    Color, ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, Timer,
    TimerMode, VecModel,
};
use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// How often the autosave timer checks open drafts for pending edits.
const AUTOSAVE_INTERVAL: Duration = Duration::from_secs(5);
/// Minimum idle pause after the last edit before autosave writes.
const AUTOSAVE_IDLE: Duration = Duration::from_secs(3);
/// Someone who types without such a pause is not left unsaved for longer than this,
/// and the time to the next check: a crash takes about 15 seconds of typing at most.
const AUTOSAVE_LIMIT: Duration = Duration::from_secs(10);
/// The same for a draft with more than `LARGE_FILES` attached: each save writes them all again.
const AUTOSAVE_LIMIT_LARGE: Duration = Duration::from_secs(55);
const LARGE_FILES: u64 = 5 << 20;
/// Idle debounce window before queuing a background document spellcheck.
const SPELL_DEBOUNCE: Duration = Duration::from_millis(250);

/// 2D rectangle in logical window coordinates used for drop hit-testing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Rect2d {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect2d {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn is_valid(&self) -> bool {
        self.w > 1.0 && self.h > 1.0
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        self.is_valid()
            && px >= self.x
            && px <= self.x + self.w
            && py >= self.y
            && py <= self.y + self.h
    }
}

/// Result of hit-testing an OS file drop against a compose surface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DropTarget {
    /// Drop landed outside the compose pane (e.g. over the folder list or message list).
    Outside,
    /// Drop landed on the compose header/toolbar/attachments strip -> attach as file.
    HeaderOrAttachments,
    /// Drop landed on the message body editor -> images go inline, other files attach.
    Body,
}

/// Hit-tests `(x, y)` in logical window coordinates against the actual compose pane
/// and body editor rectangles in both dimensions.
pub fn hit_test_drop(x: f32, y: f32, pane: Rect2d, body: Rect2d, windowed: bool) -> DropTarget {
    if !windowed && (!pane.is_valid() || !pane.contains(x, y)) {
        return DropTarget::Outside;
    }
    if body.contains(x, y) {
        DropTarget::Body
    } else {
        DropTarget::HeaderOrAttachments
    }
}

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

/// Resolves the drop target for a file drop event.
///
/// When `cursor_is_live_drag` is true (e.g., Windows live `GetCursorPos` during drop),
/// hit-tests both `pane` and `body` rectangles in 2D. When `cursor_is_live_drag` is false
/// (e.g., Linux/macOS winit 0.30 where `HoveredFile`/`DroppedFile` lack drag coordinates
/// and `last_cursor` may be stale from before the drag), never guesses inline placement:
/// attaches normally when targeting an open compose surface.
pub fn resolve_drop_target(
    cursor: Option<(f32, f32)>,
    cursor_is_live_drag: bool,
    pane: Rect2d,
    body: Rect2d,
    windowed: bool,
) -> DropTarget {
    if cursor_is_live_drag {
        return match cursor {
            Some((x, y)) => hit_test_drop(x, y, pane, body, windowed),
            None if windowed => DropTarget::HeaderOrAttachments,
            None => DropTarget::Outside,
        };
    }
    if windowed {
        return DropTarget::HeaderOrAttachments;
    }
    if pane.is_valid() {
        DropTarget::HeaderOrAttachments
    } else {
        DropTarget::Outside
    }
}

/// Shared close-safety status checked by normal Exit, in-app update restart,
/// setup shutdown, and account removal so every shutdown path obeys one rule.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CloseSafety {
    Safe,
    /// A save, send, or background attachment/picture operation is currently running.
    ActiveWork,
    /// One or more open compose sessions have unsaved edits.
    UnsavedDrafts,
}

/// Explicit attachment kind stored on each [`SessionFile`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum AttachmentKind {
    #[default]
    Regular,
    InlineBody,
    QuotedInline,
}

/// Maximum total raw picture bytes retained in one draft's undo/redo picture vault (32 MiB).
const MAX_PICTURE_VAULT_BYTES: usize = 32 * 1024 * 1024;

/// Pending send operation queued when Send/Schedule is clicked while a save is in flight.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PendingSend {
    SendNow,
    Schedule,
}

/// Explicit I/O state for a single draft session.
///
/// Every manual save, automatic save, send, schedule, failure, and uncertain
/// outcome transitions through this single enum.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum DraftIoState {
    #[default]
    Idle,
    Moving {
        account: String,
        account_gen: u64,
        target: String,
    },
    Saving {
        autosave: bool,
        account: String,
        account_gen: u64,
        edit_gen: u64,
        new_file_ids: Vec<String>,
        queued_send: Option<PendingSend>,
        close_after_save: bool,
    },
    Sending {
        kind: PendingSend,
        account: String,
        account_gen: u64,
        edit_gen: u64,
        new_file_ids: Vec<String>,
    },
}

/// Outcome of requesting Send/Schedule against [`DraftLifecycle`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SendDecision {
    DispatchNow,
    WaitForSave,
    AlreadySending,
}

/// Next step returned when an in-flight save (manual or automatic) finishes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SaveCompletion {
    Idle,
    DispatchQueuedSend(PendingSend),
    WaitAttachThenSend(PendingSend),
    SaveAgainAndClose,
    WaitAttachThenClose,
    CloseSession,
}

/// Single explicit lifecycle state machine per draft coordinating edits,
/// autosave, manual save, Send, Schedule, attachment snapshot acknowledgement,
/// account-generation binding, and UI freezing during delivery or save-and-close.
#[derive(Clone, Debug, Default)]
pub struct DraftLifecycle {
    pub edit_gen: u64,
    pub saved_gen: u64,
    pub io: DraftIoState,
}

impl DraftLifecycle {
    pub fn mark_edited(&mut self) {
        self.edit_gen = self.edit_gen.wrapping_add(1);
    }

    pub fn is_dirty(&self) -> bool {
        self.edit_gen != self.saved_gen
    }

    /// True while a delivery (Send/Schedule) OR a Save-and-close is executing or queued.
    /// When frozen, all editing controls are read-only so no edits can disappear.
    pub fn is_frozen(&self) -> bool {
        matches!(
            self.io,
            DraftIoState::Moving { .. } | DraftIoState::Sending { .. }
                | DraftIoState::Saving {
                    queued_send: Some(_),
                    ..
                }
                | DraftIoState::Saving {
                    close_after_save: true,
                    ..
                }
        )
    }

    /// True while any save or send job is in flight for this draft.
    pub fn has_active_io(&self) -> bool {
        !matches!(self.io, DraftIoState::Idle)
    }

    /// Verifies that an incoming completion belongs to the session's current account
    /// and account-switch generation.
    pub fn matches_account(&self, account: &str, account_gen: u64) -> bool {
        match &self.io {
            DraftIoState::Moving { account: a, account_gen: g, .. }
            | DraftIoState::Saving {
                account: a,
                account_gen: g,
                ..
            }
            | DraftIoState::Sending {
                account: a,
                account_gen: g,
                ..
            } => a == account && *g == account_gen,
            DraftIoState::Idle => false,
        }
    }

    /// True when an automatic background draft save may safely begin.
    /// Note: having the unconfirmed Schedule bar open does NOT disable autosave.
    pub fn can_start_autosave(
        &self,
        attaching: usize,
        discard_confirm: bool,
        composing_ime: bool,
    ) -> bool {
        self.is_dirty()
            && matches!(self.io, DraftIoState::Idle)
            && attaching == 0
            && !discard_confirm
            && !composing_ime
    }

    /// Begins a manual or automatic save capturing the exact `new_file_ids`,
    /// `account`, and `account_gen` included in the submitted snapshot.
    pub fn begin_save(
        &mut self,
        autosave: bool,
        account: String,
        account_gen: u64,
        new_file_ids: Vec<String>,
        close_after_save: bool,
    ) -> bool {
        if !matches!(self.io, DraftIoState::Idle) {
            return false;
        }
        self.io = DraftIoState::Saving {
            autosave,
            account,
            account_gen,
            edit_gen: self.edit_gen,
            new_file_ids,
            queued_send: None,
            close_after_save,
        };
        true
    }

    /// Save-and-close was asked for while a save is still running, as on a slow
    /// drive: the draft closes after it. False when no such save is running.
    pub fn close_after_running_save(&mut self) -> bool {
        match &mut self.io {
            DraftIoState::Saving {
                queued_send: None,
                close_after_save,
                ..
            } => {
                *close_after_save = true;
                true
            }
            _ => false,
        }
    }

    /// Requests Send or Schedule. If a save (manual OR automatic) is already in
    /// flight, queues the send behind it and freezes edits immediately.
    pub fn request_send(
        &mut self,
        kind: PendingSend,
        account: String,
        account_gen: u64,
        new_file_ids: Vec<String>,
    ) -> SendDecision {
        match &mut self.io {
            DraftIoState::Idle => {
                self.io = DraftIoState::Sending {
                    kind,
                    account,
                    account_gen,
                    edit_gen: self.edit_gen,
                    new_file_ids,
                };
                SendDecision::DispatchNow
            }
            DraftIoState::Saving { queued_send, .. } if queued_send.is_none() => {
                *queued_send = Some(kind);
                SendDecision::WaitForSave
            }
            _ => SendDecision::AlreadySending,
        }
    }

    /// Completes any in-flight save (manual OR automatic) through one unified transition.
    /// Compares `edit_gen` and `attaching` before closing or sending so newer edits or
    /// in-flight attachments are never lost.
    pub fn finish_save(
        &mut self,
        succeeded: bool,
        attaching: usize,
    ) -> (Vec<String>, SaveCompletion) {
        let prev = std::mem::take(&mut self.io);
        let DraftIoState::Saving {
            autosave,
            edit_gen,
            new_file_ids,
            queued_send,
            close_after_save,
            ..
        } = prev
        else {
            self.io = prev;
            return (Vec::new(), SaveCompletion::Idle);
        };
        if !succeeded {
            return (Vec::new(), SaveCompletion::Idle);
        }
        self.saved_gen = edit_gen;
        if let Some(kind) = queued_send {
            if attaching > 0 {
                return (new_file_ids, SaveCompletion::WaitAttachThenSend(kind));
            }
            return (new_file_ids, SaveCompletion::DispatchQueuedSend(kind));
        }
        if close_after_save {
            if attaching > 0 {
                return (new_file_ids, SaveCompletion::WaitAttachThenClose);
            }
            // An automatic save is not the one the user asked for: only that
            // one also goes to Proton.
            if self.edit_gen != edit_gen || autosave {
                return (new_file_ids, SaveCompletion::SaveAgainAndClose);
            }
            return (new_file_ids, SaveCompletion::CloseSession);
        }
        (new_file_ids, SaveCompletion::Idle)
    }

    /// Transitions from `Idle` directly into `Sending` for a send that was just
    /// dequeued by `finish_save`, capturing the fresh `new_file_ids`.
    pub fn begin_queued_send(
        &mut self,
        kind: PendingSend,
        account: String,
        account_gen: u64,
        new_file_ids: Vec<String>,
    ) -> bool {
        if !matches!(self.io, DraftIoState::Idle) {
            return false;
        }
        self.io = DraftIoState::Sending {
            kind,
            account,
            account_gen,
            edit_gen: self.edit_gen,
            new_file_ids,
        };
        true
    }

    /// An automatic save came while Bareed asks, and stored nothing. What the user chose
    /// after it began goes on.
    fn save_held(&mut self, attaching: usize) -> SaveCompletion {
        match std::mem::take(&mut self.io) {
            DraftIoState::Saving {
                queued_send: Some(kind),
                ..
            } if attaching > 0 => SaveCompletion::WaitAttachThenSend(kind),
            DraftIoState::Saving {
                queued_send: Some(kind),
                ..
            } => SaveCompletion::DispatchQueuedSend(kind),
            DraftIoState::Saving {
                close_after_save: true,
                ..
            } if attaching > 0 => SaveCompletion::WaitAttachThenClose,
            DraftIoState::Saving {
                close_after_save: true,
                ..
            } => SaveCompletion::SaveAgainAndClose,
            DraftIoState::Saving { .. } => SaveCompletion::Idle,
            other => {
                self.io = other;
                SaveCompletion::Idle
            }
        }
    }

    /// Completes an in-flight Send/Schedule job. Returns the `new_file_ids`
    /// acknowledged by the store (if `persisted_draft` is true).
    pub fn finish_send(&mut self, persisted_draft: bool) -> Vec<String> {
        let prev = std::mem::take(&mut self.io);
        match prev {
            DraftIoState::Sending {
                edit_gen,
                new_file_ids,
                ..
            } => {
                if persisted_draft {
                    self.saved_gen = edit_gen;
                    new_file_ids
                } else {
                    Vec::new()
                }
            }
            other => {
                self.io = other;
                Vec::new()
            }
        }
    }
}

/// Account metadata available for in-compose `From` switching on new drafts.
#[derive(Clone, Debug)]
pub struct ComposeAccountChoice {
    pub id: String,
    pub senders: Vec<String>,
    #[allow(dead_code)]
    pub email: String,
    pub label: String,
    pub provider: String,
    pub signature: Signature,
    /// Shared mailboxes open beside it, which it may send for.
    pub shared: Vec<crate::store::mailboxes::SharedMailbox>,
    /// The provider's names for its senders, by address.
    pub alias_names: std::collections::BTreeMap<String, String>,
    /// A Microsoft work or school account.
    pub work: bool,
}

/// One attachment or inline picture held by a compose session.
#[derive(Clone)]
pub struct SessionFile {
    pub id: String,
    pub name: String,
    pub size: u64,
    pub kind: AttachmentKind,
    pub picked: Option<Arc<Picked>>,
    /// Retained raw bytes for inline pictures so undo and cross-draft rich paste
    /// can restore or clone picture data even after an earlier save cleared `picked`.
    pub raw_bytes: Option<Arc<Vec<u8>>>,
    pub preview: Option<(Image, u32, u32)>,
}

/// Initial seed used to open a new draft (Compose, Reply, Reply all, Forward, Edit draft).
#[derive(Clone)]
pub struct DraftInit {
    pub account: String,
    pub account_label: String,
    pub provider: String,
    pub accounts: Vec<ComposeAccountChoice>,
    pub can_switch_account: bool,
    pub draft_id: Option<String>,
    pub draft_base: Value,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub body: String,
    pub has_quote: bool,
    pub quote_summary: String,
    pub delivery_note: String,
    pub initial_status: String,
    pub files: Vec<SessionFile>,
    pub default_rtl: bool,
    pub prefilled_init: ComposePrefilledInit,
    pub receiving_provider: crate::pictures::ReceivingProvider,
    /// When reopening a cancelled "Send later" message from Undo Send, restores
    /// the schedule bar with this exact UTC timestamp.
    pub restored_schedule: Option<i64>,
}

/// Session-scoped Proton recipient key-change prompt awaiting Cancel or Trust.
#[derive(Clone, Debug)]
pub(crate) struct PendingKeyChange {
    prompt: String,
    rows: Vec<(String, String)>,
    accept_map: Value,
    send_kind: PendingSend,
}

/// One open draft session (either inline in the reading pane or popped out to its own window).
pub struct DraftSession {
    library: library::Library,
    merge: mail_merge::Merge,
    /// Whether the saved keys cover the recipients of a protected message.
    protection_note: String,
    /// The recipients and the saved keys that the note is about.
    protection_seen: Option<(u64, u64)>,
    file_link: Option<mail_tools::Review>,
    pub id: u64,
    pub account: String,
    // Quotes and forwarded files still belong to the receiving mailbox after a From change.
    source_account: String,
    last_inline_field: i32,
    pub account_gen: u64,
    pub account_label: String,
    pub provider: String,
    pub accounts: Vec<ComposeAccountChoice>,
    pub can_switch_account: bool,
    /// The draft was opened with a choice of accounts. Their row keeps its height when
    /// the choice ends, so that the text does not move under someone who types.
    from_row: bool,
    pub draft_id: Option<String>,
    pub draft_base: Value,
    pub committed_recipients: [Vec<String>; 3],
    pub recipient_inputs: [String; 3],
    pub recipients: ComposeRecipientState,
    pub pending_ac_gen: Option<u64>,
    pub subject: String,
    pub show_cc_bcc: bool,
    pub has_quote: bool,
    pub quote_summary: String,
    pub delivery_note: String,
    pub doc: RichDocument,
    pub layout: EditorLayout,
    pub last_layout_rev: u64,
    pub last_layout_width: f32,
    pub last_pic_sig: u64,
    pub scroll_y: f32,
    pub viewport_h: f32,
    pub chips_rev: u64,
    pub last_chips_rev: u64,
    pub files_rev: u64,
    pub last_files_rev: u64,
    pub static_models_rev: u64,
    pub last_static_models_rev: u64,
    pub a11y_tick: i32,
    pub cached_a11y_rev: u64,
    pub cached_a11y_text: SharedString,
    pub cached_a11y_words: i32,
    pub last_a11y_anchor: i32,
    pub last_a11y_focus: i32,
    pub last_painted_blocks: usize,
    pub files: Vec<SessionFile>,
    /// Retains removed inline pictures while undo/redo can still restore them
    /// (bounded to `MAX_PICTURE_VAULT_BYTES`, keyed with insertion sequence for LRU eviction).
    pub picture_vault: HashMap<String, (u64, SessionFile)>,
    pub vault_seq: u64,
    pub bytes: u64,
    pub attaching: usize,
    /// How many of these are still a window where nothing was chosen yet.
    pub picking: Arc<std::sync::atomic::AtomicUsize>,
    pub pending_close_after_attach: bool,
    /// Back to the main window, once no window for files is over this one.
    pub pending_dock_after_attach: bool,
    pub pending_send_after_attach: Option<PendingSend>,
    /// The last save or send of this draft failed.
    pub failed: bool,
    pub lifecycle: DraftLifecycle,
    /// Copies of the changes that the mailbox may have, the newest last, and which changes
    /// are surely in one; see `unsaved_copy`.
    copies: Vec<String>,
    copied: Option<u64>,
    /// The newest of them, if it could not be written.
    unwritten: Option<String>,
    /// The ID of the last automatic save.
    autosave: Option<String>,
    /// Grows with what the user does in this draft, not with a file that has arrived.
    own_work: u64,
    pub last_edit: Instant,
    /// Since when there are changes that no save has taken along.
    unsaved_since: Option<Instant>,
    /// A save was due while the input method had an unfinished word: it follows the word.
    save_after_word: bool,
    pub autosave_note: String,
    pub status: String,
    pub scheduling: bool,
    pub schedule_preset: String,
    pub schedule_custom: String,
    pub discard_confirm: bool,
    pub key_change: Option<PendingKeyChange>,
    pub key_change_focus_tick: i32,
    pub send_guard_warnings: Vec<String>,
    pub send_guard_fingerprint: Option<u64>,
    pub send_guard_approved: Option<u64>,
    pub send_guard_kind: PendingSend,
    pub last_send_kind: PendingSend,
    pub pending_accept_key_changes: Option<Value>,
    pub drop_hover: bool,
    pub pane_rect: Rect2d,
    pub body_rect: Rect2d,
    pub last_cursor: Option<(f32, f32)>,
    pub pointer_in_body: bool,
    pub editor_focused: bool,
    review: review::Review,
    pub link_open: bool,
    pub link_url: String,
    pub spell_lang: SpellLang,
    pub misspellings: Vec<BlockMisspelling>,
    pub spell_rects: Vec<SpellHitRect>,
    /// Active spell suggestion popup: `(hit_rect, doc_revision, suggestions)`.
    pub active_spell: Option<(SpellHitRect, u64, Vec<String>)>,
    pub spell_serial: u64,
    pub spell_due: Option<Instant>,
    pub window: Option<ComposeWindow>,
    pub drag_anchor: Option<DocPos>,
    pub initial_body: String,
    /// The paragraphs the message opened with.
    pub initial_blocks: Vec<Block>,
    /// The user wants this message without the signature of its account.
    pub unsigned: bool,
    /// The document and selection for which replacing a changed signature was
    /// asked: choosing again without touching either is the answer.
    pub replace_asked: Option<(u64, DocSelection)>,
    pub picture_sizes: HashMap<String, (u32, u32)>,
}

impl DraftSession {
    pub fn from_init(id: u64, mut init: DraftInit) -> Self {
        let mut doc = RichDocument::open_from_draft(&init.body, &init.draft_base);
        doc.default_rtl = init.default_rtl;
        if !init.draft_base["signatureEdit"].is_string() {
            doc.default_style = signing::typing_style();
        }
        let initial_blocks = doc.blocks().to_vec();
        let doc_pics = doc.pictures();
        let bytes: u64 = init.files.iter().map(|f| f.size).sum();
        let show_cc_bcc = !crate::provider::mime::trim_mailbox_edge(&init.cc).is_empty()
            || !crate::provider::mime::trim_mailbox_edge(&init.bcc).is_empty();
        let mut picture_sizes = HashMap::new();
        let mut picture_vault = HashMap::new();
        let mut vault_seq = 0u64;
        for f in &mut init.files {
            if f.kind == AttachmentKind::Regular && doc_pics.contains(&f.id) {
                f.kind = AttachmentKind::InlineBody;
            }
            if let Some((_, w, h)) = &f.preview {
                picture_sizes.insert(f.id.clone(), (*w, *h));
            }
            if f.kind == AttachmentKind::InlineBody {
                vault_seq += 1;
                picture_vault.insert(f.id.clone(), (vault_seq, f.clone()));
            }
        }
        let commit_prefilled = |raw: &str| -> (Vec<String>, String) {
            let mut committed = Vec::new();
            let mut seen: std::collections::HashSet<RecipientIdentity> =
                std::collections::HashSet::new();
            for seg in crate::provider::mime::split_mailbox_segments(raw) {
                let trimmed = crate::provider::mime::trim_mailbox_edge(&seg);
                if trimmed.is_empty() {
                    continue;
                }
                let key = recipient_identity(trimmed);
                if seen.insert(key) {
                    committed.push(trimmed.to_owned());
                }
            }
            (committed, String::new())
        };
        let (to_c, to_i) = commit_prefilled(&init.to);
        let (cc_c, cc_i) = commit_prefilled(&init.cc);
        let (bcc_c, bcc_i) = commit_prefilled(&init.bcc);

        let mut recipients = ComposeRecipientState::default();
        recipients.init_from_prefilled(
            [&init.to, &init.cc, &init.bcc],
            init.prefilled_init,
            init.receiving_provider,
        );

        let mut s = Self {
            id,
            source_account: init.account.clone(),
            last_inline_field: 0,
            account: init.account,
            account_gen: 0,
            account_label: init.account_label,
            provider: init.provider,
            accounts: init.accounts,
            can_switch_account: init.can_switch_account,
            from_row: init.can_switch_account,
            draft_id: init.draft_id,
            draft_base: init.draft_base,
            committed_recipients: [to_c, cc_c, bcc_c],
            recipient_inputs: [to_i, cc_i, bcc_i],
            recipients,
            pending_ac_gen: None,
            subject: init.subject,
            show_cc_bcc,
            has_quote: init.has_quote,
            library: Default::default(),
            merge: Default::default(),
            protection_note: String::new(),
            protection_seen: None,
            quote_summary: init.quote_summary,
            delivery_note: init.delivery_note,
            doc,
            layout: EditorLayout::new(),
            last_layout_rev: u64::MAX,
            last_layout_width: -1.0,
            last_pic_sig: u64::MAX,
            scroll_y: 0.0,
            viewport_h: 600.0,
            chips_rev: 1,
            last_chips_rev: 0,
            files_rev: 1,
            last_files_rev: 0,
            static_models_rev: 1,
            last_static_models_rev: 0,
            a11y_tick: 1,
            cached_a11y_rev: u64::MAX,
            cached_a11y_text: SharedString::default(),
            cached_a11y_words: 0,
            last_a11y_anchor: -1,
            last_a11y_focus: -1,
            last_painted_blocks: 0,
            files: init.files,
            picture_vault,
            vault_seq,
            bytes,
            attaching: 0,
            picking: Default::default(),
            pending_close_after_attach: false,
            pending_dock_after_attach: false,
            pending_send_after_attach: None,
            failed: false,
            lifecycle: DraftLifecycle::default(),
            copies: Vec::new(),
            copied: None,
            unwritten: None,
            autosave: None,
            own_work: 0,
            last_edit: Instant::now(),
            unsaved_since: None,
            save_after_word: false,
            autosave_note: String::new(),
            status: init.initial_status,
            scheduling: init.restored_schedule.is_some(),
            schedule_preset: if init.restored_schedule.is_some() {
                "Custom".to_owned()
            } else {
                timed::PRESETS[0].to_owned()
            },
            schedule_custom: init
                .restored_schedule
                .map(|at| timed::display(&json!(at)))
                .unwrap_or_default(),
            discard_confirm: false,
            key_change: None,
            file_link: None,
            key_change_focus_tick: 0,
            send_guard_warnings: Vec::new(),
            send_guard_fingerprint: None,
            send_guard_approved: None,
            send_guard_kind: PendingSend::SendNow,
            last_send_kind: PendingSend::SendNow,
            pending_accept_key_changes: None,
            drop_hover: false,
            pane_rect: Rect2d::default(),
            body_rect: Rect2d::default(),
            last_cursor: None,
            pointer_in_body: false,
            editor_focused: false,
            review: review::Review::default(),
            link_open: false,
            link_url: String::new(),
            spell_lang: SpellLang::Auto,
            misspellings: Vec::new(),
            spell_rects: Vec::new(),
            active_spell: None,
            spell_serial: 0,
            spell_due: None,
            window: None,
            drag_anchor: None,
            initial_body: init.body,
            initial_blocks,
            unsigned: false,
            replace_asked: None,
            picture_sizes,
        };
        s.ensure_layout(600.0);
        s
    }

    pub fn is_frozen(&self) -> bool {
        self.lifecycle.is_frozen()
            || self.file_link.is_some()
            || self.key_change.is_some()
            || self.pending_close_after_attach
            || self.pending_send_after_attach.is_some()
            || is_account_removing(&self.account)
    }

    /// Nothing in the message may change now: it is on its way, or the question
    /// about unsaved changes is open.
    pub fn is_locked(&self) -> bool {
        self.is_frozen() || self.discard_confirm
    }

    /// True if any To/Cc/Bcc field holds an invalid committed chip or invalid non-empty input.
    /// Uses `mime::trim_mailbox_edge` so tabs and prohibited whitespace are never stripped (T9).
    pub fn has_invalid_recipients(&self) -> bool {
        for fi in 0..3 {
            if self.committed_recipients[fi]
                .iter()
                .any(|e| !is_valid_recipient_entry(e))
            {
                return true;
            }
            // Whatever is left in the input must be an address too, never quietly nothing.
            if split_typed_recipients(&self.recipient_inputs[fi])
                .iter()
                .any(|e| {
                    !crate::provider::mime::trim_mailbox_edge(e).is_empty()
                        && !is_valid_recipient_entry(e)
                })
            {
                return true;
            }
        }
        false
    }

    pub fn combined_recipient(&self, fi: usize) -> String {
        if fi >= 3 {
            return String::new();
        }
        combine_committed_and_input(&self.committed_recipients[fi], &self.recipient_inputs[fi])
    }

    pub fn display_title(&self) -> String {
        let subj = self.subject.trim();
        if !subj.is_empty() {
            subj.chars().take(32).collect()
        } else if self.is_signature() {
            i18n::tr("New signature").to_owned()
        } else {
            i18n::tr("New message").to_owned()
        }
    }

    /// True if something of the user is not stored yet: a change, a file that is still
    /// read, or what a running job or an open question about a key is about.
    fn has_unsaved_work(&self) -> bool {
        self.lifecycle.is_dirty()
            || self.lifecycle.has_active_io()
            || self.attaching > 0
            || self.key_change.is_some()
    }

    /// Why the end of the session leaves something of this draft behind, if it does.
    /// It goes to the log, so it says nothing about the message.
    fn left_behind(&self) -> Option<&'static str> {
        if !self.has_unsaved_work() {
            None
        } else if self.lifecycle.has_active_io() {
            Some("it was still being saved")
        } else if self.key_change.is_some() {
            Some("it waits for an answer about a changed key")
        } else if self.lifecycle.is_dirty() && self.is_signature() {
            Some("a signature is only saved by its author")
        } else if self.lifecycle.is_dirty() {
            Some("it could not be saved")
        } else {
            Some("a file was still being attached")
        }
    }

    /// True if discarding this draft would lose user input or attachments (including
    /// files currently being read/attached off-thread, Q5).
    pub fn would_lose_content(&self) -> bool {
        self.has_unsaved_work() || self.has_text_to_lose()
    }

    /// How many files that were chosen are being read.
    fn reading(&self) -> usize {
        self.attaching
            .saturating_sub(self.picking.load(std::sync::atomic::Ordering::Acquire))
    }

    /// The same without a window for files where nothing was chosen yet.
    fn has_changes(&self) -> bool {
        self.lifecycle.is_dirty()
            || self.lifecycle.has_active_io()
            || self.reading() > 0
            || self.key_change.is_some()
            || self.has_text_to_lose()
    }

    /// Whether a running save or send has all changes with it.
    fn changes_on_their_way(&self) -> bool {
        match &self.lifecycle.io {
            DraftIoState::Idle | DraftIoState::Moving { .. } => false,
            DraftIoState::Saving { edit_gen, .. } | DraftIoState::Sending { edit_gen, .. } => {
                *edit_gen == self.lifecycle.edit_gen
            }
        }
    }

    fn has_text_to_lose(&self) -> bool {
        if self.draft_id.is_some() || self.is_signature() {
            return false;
        }
        let plain = self.doc.to_plain_text();
        !crate::provider::mime::trim_mailbox_edge(&self.combined_recipient(0)).is_empty()
            || !crate::provider::mime::trim_mailbox_edge(&self.combined_recipient(1)).is_empty()
            || !crate::provider::mime::trim_mailbox_edge(&self.combined_recipient(2)).is_empty()
            || !self.subject.trim().is_empty()
            // The pictures of a signature nobody wrote over come back with it.
            || self.files.iter().any(|f| f.kind != AttachmentKind::InlineBody || !self.untouched())
            || (plain.trim() != self.initial_body.trim() && !plain.trim().is_empty())
    }

    pub fn mark_dirty(&mut self) {
        let now = Instant::now();
        if self.unsaved_since.is_none() || !self.lifecycle.is_dirty() {
            self.unsaved_since = Some(now);
        }
        self.lifecycle.mark_edited();
        self.own_work += 1;
        self.last_edit = now;
        self.autosave_note = i18n::tr("Unsaved changes").to_owned();
        self.discard_confirm = false;
    }

    /// A file that was chosen before has been read. That is a change, but the user may be
    /// doing something else by now.
    fn mark_arrived(&mut self) {
        let before = self.own_work;
        self.mark_dirty();
        self.own_work = before;
    }

    /// A save has just taken all changes along.
    fn changes_taken(&mut self) {
        self.unsaved_since = None;
        self.save_after_word = false;
    }

    /// Whether it is time to save by itself: after a pause, or when changes have waited long.
    fn autosave_due(&self) -> bool {
        let limit = if self.bytes > LARGE_FILES {
            AUTOSAVE_LIMIT_LARGE
        } else {
            AUTOSAVE_LIMIT
        };
        self.last_edit.elapsed() >= AUTOSAVE_IDLE
            || self
                .unsaved_since
                .is_some_and(|since| since.elapsed() >= limit)
    }

    /// Begins an automatic save, unless the draft waits for something else.
    fn begin_autosave(&mut self) -> Option<(u64, String, Value, Vec<Arc<Picked>>)> {
        if unsaved_copy::paused()
            || self.key_change.is_some()
            || self.is_signature()
            || self.pending_close_after_attach
            || self.pending_send_after_attach.is_some()
            || !self
                .lifecycle
                .can_start_autosave(self.attaching, self.discard_confirm, false)
        {
            return None;
        }
        if self.doc.is_composing() {
            self.save_after_word = true;
            return None;
        }
        // N3: always reconcile inline picture references before every attachment plan.
        self.sync_inline_pictures();
        let (mut req, new_file_ids) = self.build_job("draft", true, None);
        // The store refuses it if Bareed asks before it gets there.
        let save = crate::store::uid();
        req["byItself"] = json!(save);
        if !self.lifecycle.begin_save(
            true,
            self.account.clone(),
            self.account_gen,
            new_file_ids,
            false,
        ) {
            return None;
        }
        self.autosave = Some(save);
        self.changes_taken();
        self.autosave_note = i18n::tr("Saving…").to_owned();
        Some((self.id, self.account.clone(), req, self.held_files()))
    }

    pub fn held_files(&self) -> Vec<Arc<Picked>> {
        self.files.iter().filter_map(|f| f.picked.clone()).collect()
    }

    fn picture_signature(&self) -> u64 {
        let mut sig = (self.picture_sizes.len() as u64).wrapping_mul(0x9e3779b97f4a7c15);
        for (k, (w, h)) in &self.picture_sizes {
            let mut h_acc = 14695981039346656037u64;
            for b in k.as_bytes() {
                h_acc ^= u64::from(*b);
                h_acc = h_acc.wrapping_mul(1099511628211);
            }
            sig ^= h_acc ^ ((u64::from(*w) << 32) | u64::from(*h));
        }
        sig
    }

    /// Rebuilds Parley layout only when document revision, viewport width, or
    /// picture dimensions changed (avoiding full re-layout on unrelated refreshes).
    pub fn ensure_layout(&mut self, width: f32) -> bool {
        let rev = self.doc.revision();
        let pic_sig = self.picture_signature();
        let ime_active = self.doc.is_composing();
        if !ime_active
            && self.last_layout_rev == rev
            && (self.last_layout_width - width).abs() <= 0.5
            && self.last_pic_sig == pic_sig
        {
            return false;
        }
        self.layout.rebuild(&self.doc, width, &self.picture_sizes);
        self.last_layout_rev = rev;
        self.last_layout_width = width;
        self.last_pic_sig = pic_sig;
        true
    }

    /// Builds the `send` or `draft` job payload for `jobs::execute`, returning
    /// `(request_json, new_file_ids_in_snapshot)` so completion acknowledges ONLY
    /// the exact attachments that were part of this snapshot.
    pub fn build_job(
        &self,
        op: &str,
        autosave: bool,
        schedule_at: Option<i64>,
    ) -> (Value, Vec<String>) {
        let mut d = self.draft_base.clone();
        if !d.is_object() {
            d = json!({});
        }
        // Remember that a reopened draft started as a new message, even
        // after the source fields of a forward have been stripped.
        if self.can_switch_account && !self.has_quote
            && ["replySource", "forwardSource", "attachedMessage", "attachedMessages"]
                .iter().all(|key| d[*key].is_null())
        {
            d["localNewMessage"] = json!(true);
        }
        if let Some(fields) = d.as_object_mut() {
            for key in [
                "uncertainAt",
                "matchUntil",
                "sendStartedAt",
                "serverSent",
                "sentAs",
            ] {
                fields.remove(key);
            }
        }
        if let Some(at) = schedule_at {
            d["sendAt"] = json!(at);
        }
        let mut new_file_ids = Vec::new();
        let plan: Vec<Value> = self
            .files
            .iter()
            .map(|f| match f.picked {
                Some(_) => {
                    new_file_ids.push(f.id.clone());
                    json!({"new": f.id})
                }
                None => json!({"keep": f.id}),
            })
            .collect();
        d["attachmentPlan"] = json!(plan);
        d["to"] = json!(self.combined_recipient(0));
        d["cc"] = json!(self.combined_recipient(1));
        d["bcc"] = json!(self.combined_recipient(2));
        d["subject"] = json!(self.subject);
        // `to_plain_text()` and `save_to_draft()` always serialize `committed_blocks()`,
        // excluding any active uncommitted IME preedit text.
        d["body"] = json!(self.doc.to_plain_text());
        self.doc.save_to_draft(&mut d);
        d["quoted"] = json!(self.has_quote);
        if let Some(prov) = self.recipients.export_provenance() {
            d["avatarProvenance"] = prov;
        } else if let Some(obj) = d.as_object_mut() {
            obj.remove("avatarProvenance");
        }
        if let Some(id) = &self.draft_id {
            d["id"] = json!(id);
        }
        let mut req = json!({
            "op": op,
            "edited": self.draft_base["deliveryNote"].is_string(),
            "body": d,
        });
        if self.source_account != self.account
            && [
                "quoteSource",
                "forwardSource",
                "replySource",
                "attachedMessage",
                "attachedMessages",
            ]
            .iter()
            .any(|key| !self.draft_base[*key].is_null())
        {
            req["sourceAccount"] = json!(self.source_account);
        }
        if autosave {
            req["autosave"] = json!(true);
        }
        if !self.copies.is_empty() {
            req["copies"] = json!(self.copies);
        }
        (req, new_file_ids)
    }

    /// Synchronizes inline picture attachment entries when pictures are removed OR
    /// restored by Undo/Redo, keeping removed pictures alive in `picture_vault` ONLY
    /// while reachable from the document or its undo/redo history (and bounded in size).
    pub fn sync_inline_pictures(&mut self) {
        let active_pics = self.doc.pictures();
        let mut changed = false;

        // 1. Move deleted inline pictures out of `files` into `picture_vault` so they
        //    never leak into an attachment plan as ordinary attachments (N3).
        let mut kept = Vec::with_capacity(self.files.len());
        for f in std::mem::take(&mut self.files) {
            match f.kind {
                AttachmentKind::QuotedInline if !self.has_quote => {
                    changed = true;
                    continue;
                }
                AttachmentKind::InlineBody if !active_pics.contains(&f.id) => {
                    self.vault_seq += 1;
                    self.picture_vault.insert(f.id.clone(), (self.vault_seq, f));
                    changed = true;
                    continue;
                }
                _ => kept.push(f),
            }
        }
        self.files = kept;

        // 2. Restore any picture re-introduced by Undo/Redo from `picture_vault`.
        for pic_id in &active_pics {
            if !self.files.iter().any(|f| &f.id == pic_id) {
                if let Some((_, mut vaulted)) = self.picture_vault.get(pic_id).cloned() {
                    vaulted.kind = AttachmentKind::InlineBody;
                    if vaulted.picked.is_none() {
                        if let Some(raw) = &vaulted.raw_bytes {
                            vaulted.picked = Some(attachments::stage_with_id(
                                &vaulted.id,
                                &vaulted.name,
                                (**raw).clone(),
                            ));
                        }
                    }
                    if let Some((_, w, h)) = &vaulted.preview {
                        self.picture_sizes.insert(vaulted.id.clone(), (*w, *h));
                    }
                    self.files.push(vaulted);
                    changed = true;
                }
            }
        }

        // 3. Prune vault entries no longer reachable from the document OR undo/redo,
        //    and enforce `MAX_PICTURE_VAULT_BYTES` (N17).
        self.prune_picture_vault();

        if changed {
            self.bytes = self.files.iter().map(|f| f.size).sum();
            self.files_rev = self.files_rev.wrapping_add(1);
        }
    }

    /// Drops picture vault entries no longer reachable from `doc` or its undo/redo
    /// history, caps total retained vault bytes at `MAX_PICTURE_VAULT_BYTES`, and
    /// drops undo/redo history entries referencing any evicted picture so undo never
    /// restores a broken picture without bytes (N17 & Q2).
    pub fn prune_picture_vault(&mut self) {
        let reachable = self.doc.all_reachable_picture_ids();
        self.picture_vault.retain(|id, _| reachable.contains(id));

        let active_pics = self.doc.pictures();
        let mut total_bytes: usize = self
            .picture_vault
            .values()
            .map(|(_, f)| f.raw_bytes.as_ref().map_or(f.size as usize, |r| r.len()))
            .sum();
        if total_bytes > MAX_PICTURE_VAULT_BYTES {
            let mut evictable: Vec<(u64, String, usize)> = self
                .picture_vault
                .iter()
                .filter(|(id, _)| !active_pics.contains(*id))
                .map(|(id, (seq, f))| {
                    let sz = f.raw_bytes.as_ref().map_or(f.size as usize, |r| r.len());
                    (*seq, id.clone(), sz)
                })
                .collect();
            evictable.sort_by_key(|(seq, _, _)| *seq);
            let mut evicted = std::collections::HashSet::new();
            for (_, id, sz) in evictable {
                if total_bytes <= MAX_PICTURE_VAULT_BYTES {
                    break;
                }
                self.picture_vault.remove(&id);
                evicted.insert(id);
                total_bytes = total_bytes.saturating_sub(sz);
            }
            if !evicted.is_empty() {
                // Q2: drop undo/redo entries that need the evicted bytes so undo stops
                // cleanly instead of restoring a picture that can't be saved or sent.
                self.doc.drop_history_referencing_pictures(&evicted);
                let still_reachable = self.doc.all_reachable_picture_ids();
                self.picture_vault
                    .retain(|id, _| still_reachable.contains(id));
            }
        }
    }

    /// Commits any recipient text sitting in `recipient_inputs[fi]` into `committed_recipients[fi]`,
    /// keeping invalid entries as visible invalid chips rather than dropping them (R1 & R7).
    pub fn commit_recipient_input(&mut self, fi: usize) -> bool {
        if fi >= 3 {
            return false;
        }
        let raw = crate::provider::mime::trim_mailbox_edge(&self.recipient_inputs[fi]).to_owned();
        if raw.is_empty() {
            return false;
        }
        let mut added = false;
        for seg in split_typed_recipients(&raw) {
            let trimmed = crate::provider::mime::trim_mailbox_edge(&seg);
            if trimmed.is_empty() {
                continue;
            }
            let key = recipient_identity(trimmed);
            let dup = self.committed_recipients[fi]
                .iter()
                .any(|e| recipient_identity(e) == key);
            if !dup {
                self.committed_recipients[fi].push(trimmed.to_owned());
                added = true;
            }
        }
        self.recipient_inputs[fi].clear();
        let combined = self.combined_recipient(fi);
        self.recipients.note_recipient_edited(fi, &combined);
        self.recipients.clear_autocomplete();
        self.pending_ac_gen = None;
        self.chips_rev = self.chips_rev.wrapping_add(1);
        if added {
            self.mark_dirty();
        }
        added || !raw.is_empty()
    }

    /// Ends work in the recipient field that has the focus: what was typed becomes a recipient
    /// and its suggestions close. True if there was such a field.
    fn leave_recipient_field(&mut self) -> bool {
        let field = std::mem::replace(&mut self.recipients.focused_field, -1);
        if !(0..3).contains(&field) {
            return false;
        }
        if !self.is_frozen() {
            self.commit_recipient_input(field as usize);
        }
        self.close_suggestions();
        true
    }

    /// Opens the question about unsaved changes. It takes the keyboard: an
    /// address still being typed is finished first, not behind the question. An automatic
    /// save that still runs must not change Drafts behind it either.
    fn ask_about_changes(&mut self) {
        if let Some(save) = self.autosave.take() {
            unsaved_copy::stop_autosave(&save);
        }
        self.leave_recipient_field();
        self.discard_confirm = true;
    }

    fn close_suggestions(&mut self) {
        self.recipients.clear_autocomplete();
        self.pending_ac_gen = None;
        self.chips_rev = self.chips_rev.wrapping_add(1);
    }

    /// Shows Cc and Bcc, or hides them if nobody is in them: hidden recipients would still
    /// get the message.
    fn toggle_cc_bcc(&mut self) {
        if self.show_cc_bcc {
            let focused = self.recipients.focused_field;
            for fi in 1..3 {
                self.commit_recipient_input(fi);
            }
            self.close_suggestions();
            if (1..3).any(|fi| !self.combined_recipient(fi).is_empty()) {
                self.status =
                    i18n::tr("Remove the Cc and Bcc recipients to hide these fields.").to_owned();
                return;
            }
            if focused > 0 {
                self.recipients.focused_field = -1;
            }
        }
        self.show_cc_bcc = !self.show_cc_bcc;
    }

    /// Applies an edit to recipient input `fi`, committing any unquoted `,`/`;`/newline-delimited
    /// segments using [`split_typed_recipients`] (preserving quoted commas like
    /// `"Doe, Jane" <jane@x>`, preserving prohibited chars like `\t` before validation (R7),
    /// and keeping valid/invalid identity classes strictly separate (R1)).
    pub fn apply_recipient_input(&mut self, fi: usize, value: &str) -> Option<(String, String)> {
        if fi >= 3 {
            return None;
        }
        let segs = split_typed_recipients(value);
        if segs.len() > 1 {
            if let Some((tail, head)) = segs.split_last() {
                for seg in head {
                    let trimmed = crate::provider::mime::trim_mailbox_edge(seg);
                    if trimmed.is_empty() {
                        continue;
                    }
                    let key = recipient_identity(trimmed);
                    let dup = self.committed_recipients[fi]
                        .iter()
                        .any(|e| recipient_identity(e) == key);
                    if !dup {
                        self.committed_recipients[fi].push(trimmed.to_owned());
                    }
                }
                self.recipient_inputs[fi] = tail.trim_start_matches([' ', '\r', '\n']).to_owned();
            }
        } else {
            self.recipient_inputs[fi] = value.to_owned();
        }
        let combined = self.combined_recipient(fi);
        self.recipients.note_recipient_edited(fi, &combined);
        self.chips_rev = self.chips_rev.wrapping_add(1);
        self.mark_dirty();

        // Only for what is still being typed: a finished recipient is not up for replacement.
        if let Some(q) = trailing_autocomplete_query(&self.recipient_inputs[fi])
            .filter(|q| !q.chars().any(crate::avatar::is_confusable_email_char))
        {
            self.recipients.mark_stale_for_query(fi, &q);
            Some((self.account.clone(), q))
        } else {
            self.recipients.clear_autocomplete();
            self.pending_ac_gen = None;
            None
        }
    }

    /// Switches the `From` account on a local draft, locked during
    /// any active save/send (N2) or account removal (Q1), validating signature size
    /// through the unified projected-size gate (R6), and invalidating both layout
    /// and accessibility caches when swapping signature (N16 & Q7).
    pub fn switch_account(&mut self, idx: usize) -> bool {
        if self.attaching > 0 || !self.can_switch_account
            || !self.draft_base["protonDraft"].is_null()
            || self.is_locked()
            || self.lifecycle.has_active_io()
        {
            return false;
        }
        let Some(next) = self.accounts.get(idx).cloned() else {
            return false;
        };
        if next.id == self.account {
            return false;
        }
        // A shared mailbox belongs to this account: another one can't send for it.
        if self.delegated() {
            self.status = i18n::tr("This message is from a shared mailbox. Choose your own address in From before you change the account.").into();
            return false;
        }
        if crate::provider::protection::requested(&self.draft_base) && !matches!(next.provider.as_str(),"imap"|"outlook") {
            self.status = i18n::tr("Turn off message protection before switching to this account.").into();
            return false;
        }
        // Neither goes with the message to another account, and it must not
        // lose them without a word.
        if crate::provider::rights::asks(&self.draft_base) {
            self.status = i18n::tr("Remove the Microsoft protection and the sensitivity label before you change the account.").into();
            return false;
        }
        if self.merge.busy() {
            self.status =
                i18n::tr("Wait until the mail merge is in the Outbox, then try again.").into();
            return false;
        }
        if is_account_removing(&next.id) {
            self.status = i18n::tr(
                "This account is being removed, so the message stays with the one it had.",
            )
            .to_owned();
            return false;
        }
        if self.draft_id.is_some() {
            self.lifecycle.io = DraftIoState::Moving {
                account: self.account.clone(),
                account_gen: self.account_gen,
                target: next.id,
            };
            return true;
        }
        self.apply_account(next)
    }

    fn apply_account(&mut self, next: ComposeAccountChoice) -> bool {
        if self.signature_follows() {
            let signature = next.signature.chosen(self.signed_as());
            if let Err(msg) = self.put_signature(signature.as_ref()) {
                self.status = i18n::tr(msg).to_owned();
                // The stored draft has already moved. Keep the original
                // signature and show the size warning in that case.
                if self.draft_id.is_none() { return false; }
            }
        } else {
            // Nor does the account after this one bring its own.
            self.unsigned = true;
        }
        self.drop_copies();
        if let Some(fields) = self.draft_base.as_object_mut() {
            fields.remove("deliveryFrom");
            fields.remove("voting");
            fields.remove("voteResponse");
            fields.remove("mentionRecipients");
            fields.remove("messageReplyTo");
            if !matches!(next.provider.as_str(), "imap" | "outlook") {
                for key in ["messageImportance", "messageSensitivity", "isReadReceiptRequested", "isDeliveryReceiptRequested"] {
                    fields.remove(key);
                }
            }
        }
        if self.draft_id.is_some() {
            self.source_account.clone_from(&next.id);
            self.mark_dirty();
        }
        self.account = next.id;
        self.library = Default::default();
        self.merge.stop();
        self.merge = Default::default();
        self.account_gen = self.account_gen.wrapping_add(1);
        self.account_label = next.label;
        self.provider = next.provider;
        self.recipients.clear_autocomplete();
        self.pending_ac_gen = None;
        self.chips_rev = self.chips_rev.wrapping_add(1);
        self.static_models_rev = self.static_models_rev.wrapping_add(1);
        true
    }
}

/// Callback invoked when a draft needs to execute a store/network `draft` or `send` job.
pub type JobRunner = Rc<dyn Fn(u64, String, Value, Vec<Arc<Picked>>, bool)>;
/// Callback invoked to submit a debounced recipient autocomplete query, returning its generation.
pub type AutocompleteSubmit = Rc<dyn Fn(u64, String, i32, String) -> Option<u64>>;
/// Callback invoked to cancel a session's in-flight autocomplete query.
pub type AutocompleteCancel = Rc<dyn Fn(u64)>;
/// Callback invoked to resolve an avatar using Workspace's cache & policy environment.
pub type AvatarResolver = Rc<dyn Fn(&str, &str, &str, &avatar::AvatarPolicy) -> ResolvedAvatar>;
/// Callback invoked to check Workspace's `RecipientPolicyEnv` (blocked / folder role / provider).
pub type PolicyResolver =
    Rc<dyn Fn(&str, &ComposeRecipientState, Option<usize>, &str, bool) -> avatar::AvatarPolicy>;
/// Callback invoked to trigger `Workspace::request_visible_avatars()`.
pub type VisibleAvatarNotifier = Rc<dyn Fn()>;
/// Callback invoked to load stored inline picture bytes for a reopened draft off-thread.
pub type SavedPictureLoader = Rc<dyn Fn(u64, String, String, Vec<String>)>;
/// Callback invoked to display a status message on the main window (e.g. after send/uncertain/outbox).
pub type StatusNotifier = Rc<dyn Fn(&str, bool)>;
/// Callback invoked by Check Names (`Ctrl+K`) to look up local contacts/correspondents.
pub type CheckNamesLookup = Rc<dyn Fn(&str, &str) -> Vec<crate::send_guard::NameCandidate>>;

/// Complete set of host hooks wired into [`install_with_callbacks`].
pub struct ComposeHostCallbacks {
    pub run_job: JobRunner,
    pub submit_autocomplete: AutocompleteSubmit,
    pub cancel_autocomplete: AutocompleteCancel,
    pub resolve_avatar: AvatarResolver,
    pub resolve_policy: PolicyResolver,
    pub request_visible_avatars: VisibleAvatarNotifier,
    pub load_saved_pictures: SavedPictureLoader,
    pub notify_status: StatusNotifier,
    pub check_names: CheckNamesLookup,
}

impl ComposeHostCallbacks {
    /// Minimal host callbacks using only a `JobRunner` (convenient for tests).
    #[cfg(test)]
    pub fn simple(run_job: JobRunner) -> Self {
        Self {
            run_job,
            submit_autocomplete: Rc::new(|_, _, _, _| None),
            cancel_autocomplete: Rc::new(|_| {}),
            resolve_avatar: Rc::new(|_, name, addr, _| ResolvedAvatar::initials_only(name, addr)),
            resolve_policy: Rc::new(|_, _, _, _, _| avatar::AvatarPolicy::trusted_surface()),
            request_visible_avatars: Rc::new(|| {}),
            load_saved_pictures: Rc::new(|_, _, _, _| {}),
            notify_status: Rc::new(|_, _| {}),
            check_names: Rc::new(|_, _| Vec::new()),
        }
    }
}

struct ComposeHost {
    ui: slint::Weak<Desktop>,
    cb: ComposeHostCallbacks,
    spell: SpellWorker,
    _autosave_timer: Timer,
    _spell_timer: Timer,
}

/// System clipboard abstraction (defaults to OS `arboard` HTML + text; injectable in tests).
pub trait ClipboardPort {
    fn write_html_and_text(&self, html: &str, plain: &str);
    fn read_html(&self) -> Option<String>;
    fn read_text(&self) -> Option<String>;
}

struct OsClipboardPort;
impl ClipboardPort for OsClipboardPort {
    fn write_html_and_text(&self, html: &str, plain: &str) {
        if let Ok(mut cb) = arboard::Clipboard::new() {
            if cb.set_html(html, Some(plain)).is_err() {
                let _ = cb.set_text(plain);
            }
        }
    }
    fn read_html(&self) -> Option<String> {
        arboard::Clipboard::new().ok()?.get().html().ok()
    }
    fn read_text(&self) -> Option<String> {
        arboard::Clipboard::new().ok()?.get_text().ok()
    }
}

#[derive(Clone, Default)]
pub(crate) struct RichClipboardEntry {
    account: String,
    token: String,
    payload: ClipboardPayload,
    pictures: HashMap<String, SessionFile>,
}

thread_local! {
    static HOST: RefCell<Option<ComposeHost>> = const { RefCell::new(None) };
    static SESSIONS: RefCell<Vec<DraftSession>> = const { RefCell::new(Vec::new()) };
    static ACTIVE_INLINE: Cell<Option<u64>> = const { Cell::new(None) };
    static INLINE_VISIBLE: Cell<bool> = const { Cell::new(false) };
    static NEXT_ID: Cell<u64> = const { Cell::new(1) };
    static RICH_CLIPBOARD: RefCell<Option<RichClipboardEntry>> = const { RefCell::new(None) };
    static CLIPBOARD_PORT: RefCell<Rc<dyn ClipboardPort>> = RefCell::new(Rc::new(OsClipboardPort));
    static REMOVING_ACCOUNTS: RefCell<std::collections::HashSet<String>> = RefCell::new(std::collections::HashSet::new());
}

/// True while a `remove-account` job is currently in flight for `account` (Q1).
pub fn is_account_removing(account: &str) -> bool {
    REMOVING_ACCOUNTS.with(|r| r.borrow().contains(account))
}

/// Keep open From pickers in sync without changing a draft's chosen identity.
pub(crate) fn update_mailboxes(choices: &[ComposeAccountChoice]) {
    let ids = SESSIONS.with(|sessions| {
        let mut ids = vec![];
        for draft in sessions
            .borrow_mut()
            .iter_mut()
            .filter(|d| !d.accounts.is_empty())
        {
            draft.accounts.sort_by_key(|a| {
                choices
                    .iter()
                    .position(|c| c.id == a.id)
                    .unwrap_or(usize::MAX)
            });
            for account in &mut draft.accounts {
                if let Some(choice) = choices.iter().find(|c| c.id == account.id) {
                    account.label.clone_from(&choice.label);
                    account.shared.clone_from(&choice.shared);
                    if account.id == draft.account {
                        draft.account_label.clone_from(&choice.label);
                    }
                }
            }
            draft.static_models_rev = draft.static_models_rev.wrapping_add(1);
            ids.push(draft.id);
        }
        ids
    });
    for id in ids {
        refresh_session(id);
    }
}

/// Freezes all open compose sessions for `account` before dispatching `remove-account`
/// and blocks switching `From` into `account` while removal runs (Q1).
/// Returns `false` if any session for `account` currently has active work or unsaved edits.
pub fn begin_account_removal(account: &str) -> bool {
    if check_close_safety(Some(account)) != CloseSafety::Safe {
        return false;
    }
    REMOVING_ACCOUNTS.with(|r| {
        r.borrow_mut().insert(account.to_owned());
    });
    let affected: Vec<u64> = SESSIONS.with(|s| {
        s.borrow()
            .iter()
            .filter(|d| d.account == account)
            .map(|d| d.id)
            .collect()
    });
    for id in affected {
        refresh_session(id);
    }
    true
}

/// Finishes an in-flight `remove-account` operation for `account` (Q1):
/// on success, closes all sessions and clears cached rich clipboard data for `account`;
/// on failure or cancellation, unfreezes all sessions for `account`.
pub fn finish_account_removal(account: &str, succeeded: bool) {
    REMOVING_ACCOUNTS.with(|r| {
        r.borrow_mut().remove(account);
    });
    if succeeded {
        close_account(account);
    } else {
        let affected: Vec<u64> = SESSIONS.with(|s| {
            s.borrow()
                .iter()
                .filter(|d| d.account == account)
                .map(|d| d.id)
                .collect()
        });
        for id in affected {
            refresh_session(id);
        }
    }
}

#[cfg(test)]
pub(crate) fn set_clipboard_port_for_test(port: Rc<dyn ClipboardPort>) {
    CLIPBOARD_PORT.with(|c| *c.borrow_mut() = port);
}

#[cfg(test)]
pub struct ActiveSessionSnapshot {
    pub account: String,
    pub draft_id: Option<String>,
    pub draft_base: Value,
    pub to: String,
    pub cc: String,
    pub bcc: String,
    pub subject: String,
    pub has_quote: bool,
    pub scheduling: bool,
    pub schedule_custom: String,
    pub rich_doc: Value,
    pub regular_files: Vec<String>,
    pub inline_files: Vec<String>,
}

#[cfg(test)]
pub fn active_session_snapshot_for_test() -> Option<ActiveSessionSnapshot> {
    let id = ACTIVE_INLINE.with(Cell::get).or_else(|| {
        SESSIONS.with(|s| s.borrow().last().map(|d| d.id))
    })?;
    SESSIONS.with(|s| {
        let list = s.borrow();
        let d = list.iter().find(|d| d.id == id)?;
        let mut rich_holder = json!({});
        d.doc.save_to_draft(&mut rich_holder);
        Some(ActiveSessionSnapshot {
            account: d.account.clone(),
            draft_id: d.draft_id.clone(),
            draft_base: d.draft_base.clone(),
            to: d.combined_recipient(0),
            cc: d.combined_recipient(1),
            bcc: d.combined_recipient(2),
            subject: d.subject.clone(),
            has_quote: d.has_quote,
            scheduling: d.scheduling,
            schedule_custom: d.schedule_custom.clone(),
            rich_doc: rich_holder["richDoc"].clone(),
            regular_files: d
                .files
                .iter()
                .filter(|f| f.kind == AttachmentKind::Regular)
                .map(|f| f.name.clone())
                .collect(),
            inline_files: d
                .files
                .iter()
                .filter(|f| f.kind == AttachmentKind::InlineBody)
                .map(|f| f.id.clone())
                .collect(),
        })
    })
}

#[cfg(test)]
pub fn pop_out_session_for_test(id: u64) {
    pop_out_session(id);
}

#[cfg(test)]
pub fn trigger_send_for_test(id: u64) {
    handle_action(id, "send", "");
}

#[cfg(test)]
pub fn uninstall() {
    close_all();
    HOST.with(|h| *h.borrow_mut() = None);
}

fn next_id() -> u64 {
    NEXT_ID.with(|n| {
        let v = n.get();
        n.set(v + 1);
        v
    })
}

fn with_session<R>(id: u64, f: impl FnOnce(&mut DraftSession) -> R) -> Option<R> {
    SESSIONS.with(|s| {
        s.try_borrow_mut()
            .ok()?
            .iter_mut()
            .find(|d| d.id == id)
            .map(f)
    })
}

pub(crate) fn main_ui() -> Option<Desktop> {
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

/// Installs inline compose callbacks, drag-and-drop/IME hooks, and timers.
pub fn install(ui: &Desktop, cb: ComposeHostCallbacks) {
    let autosave_timer = Timer::default();
    autosave_timer.start(TimerMode::Repeated, AUTOSAVE_INTERVAL, tick_autosave);
    let spell_timer = Timer::default();
    spell_timer.start(
        TimerMode::Repeated,
        Duration::from_millis(120),
        tick_spell_debounce,
    );

    HOST.with(|h| {
        *h.borrow_mut() = Some(ComposeHost {
            ui: ui.as_weak(),
            cb,
            spell: SpellWorker::new(),
            _autosave_timer: autosave_timer,
            _spell_timer: spell_timer,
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
    ui.on_compose_switch_account(|idx| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            if idx >= 0 {
                handle_switch_account(id, idx as usize);
            }
        }
    });
    ui.on_compose_field_edited(|field, val| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_field_edited(id, field.as_str(), val.as_str());
        }
    });
    ui.on_compose_recipient_focus(|fi, focused| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_recipient_focus(id, fi, focused);
        }
    });
    ui.on_compose_remove_recipient(|fi, addr| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_remove_recipient(id, fi.max(0) as usize, addr.as_str());
        }
    });
    ui.on_compose_pick_autocomplete(|fi, addr| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_pick_autocomplete(id, fi.max(0) as usize, addr.as_str());
        }
    });
    ui.on_compose_dismiss_autocomplete(|| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_dismiss_autocomplete(id);
        }
    });
    ui.on_compose_hover_autocomplete(|idx| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_hover_autocomplete(id, idx);
        }
    });
    ui.on_compose_recipient_key(|fi, text, ctrl, shift, alt| {
        ACTIVE_INLINE.with(Cell::get).is_some_and(|id| {
            handle_recipient_key(id, fi.max(0) as usize, text.as_str(), ctrl, shift, alt)
        })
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
    ui.on_compose_viewport_scrolled(|sy, vh| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_viewport_scrolled(id, sy, vh);
        }
    });
    ui.on_compose_bounds(|px, py, pw, ph, bx, by, bw, bh| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            with_session(id, |s| {
                s.pane_rect = Rect2d::new(px, py, pw, ph);
                s.body_rect = Rect2d::new(bx, by, bw, bh);
            });
        }
    });
    ui.on_compose_focus_changed(|focused| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            handle_focus_changed(id, focused);
        }
    });
    ui.on_compose_set_value(|v| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            let changed = with_session(id, |s| {
                if s.is_locked() {
                    return false;
                }
                match s.doc.try_accessible_set_value(v.as_str()) {
                    Ok(()) => {
                        s.sync_inline_pictures();
                        s.mark_dirty();
                        true
                    }
                    Err(e) => {
                        s.status = i18n::tr(e).to_owned();
                        true
                    }
                }
            })
            .unwrap_or(false);
            if changed {
                refresh_session(id);
                queue_spell_debounced(id);
            }
        }
    });
    ui.on_compose_set_selection(|a, f| {
        if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
            with_session(id, |s| {
                s.doc
                    .accessible_set_selection(a.max(0) as usize, f.max(0) as usize);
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

/// Stops the compose timers and the spell checker's thread. Bareed calls this
/// before it exits: left to the end of the process, Windows has already ended
/// that thread, and waiting for it then is a crash.
pub fn stop() {
    let host = HOST.with(|h| h.borrow_mut().take());
    drop(host);
}

/// Uninstalls the compose host and clears all sessions (used for clean test teardown).
#[cfg(test)]
pub fn uninstall_for_test() {
    close_all();
    stop();
    RICH_CLIPBOARD.with(|c| *c.borrow_mut() = None);
    CLIPBOARD_PORT.with(|c| *c.borrow_mut() = Rc::new(OsClipboardPort));
    REMOVING_ACCOUNTS.with(|r| r.borrow_mut().clear());
}

fn note_main_window_event(event: &winit::event::WindowEvent) {
    // Windows delivers WM_CLOSE here, including CloseMainWindow from
    // update automation. Leave it on the ordinary shutdown path.
    #[cfg(unix)]
    if matches!(event, winit::event::WindowEvent::CloseRequested) {
        crate::leaving::user_closes();
    }
    // Alt+Tab takes the Tab, so the ribbon may see only Alt being released.
    if matches!(event, winit::event::WindowEvent::Focused(false)) {
        if let Some(ui) = main_ui() {
            ui.set_key_tips(false);
        }
    }
}

/// Installs OS drag-and-drop (`DroppedFile`, `HoveredFile`) and IME (`WindowEvent::Ime`)
/// hooks on either the main `Desktop` window (`session_override == None`) or a popped-out
/// `ComposeWindow` (`session_override == Some(id)`).
fn install_winit_hooks(window: &slint::Window, session_override: Option<u64>) {
    window.on_winit_window_event(move |_win, event| {
        crate::physical_key::note(event);
        if session_override.is_none() {
            note_main_window_event(event);
        }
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
            if let winit::event::WindowEvent::DroppedFile(path) = event {
                if let Some(ui) = main_ui().filter(|ui| ui.get_form().is_empty()) {
                    if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("eml")) {
                        crate::with_state(|w| w.import_mail(path.clone(), &ui));
                    } else if path.extension().is_some_and(|e| e.eq_ignore_ascii_case("msg")) {
                        crate::viewer_pane::external(path.clone());
                    }
                }
            }
            return EventResult::Propagate;
        };
        let windowed = session_override.is_some();
        match event {
            winit::event::WindowEvent::CursorMoved { position, .. } => {
                let scale = _win.scale_factor().max(1.0);
                let lx = position.x as f32 / scale;
                let ly = position.y as f32 / scale;
                with_session(id, |s| {
                    s.last_cursor = Some((lx, ly));
                    let target = hit_test_drop(lx, ly, s.pane_rect, s.body_rect, windowed);
                    s.pointer_in_body = target == DropTarget::Body;
                });
                EventResult::Propagate
            }
            winit::event::WindowEvent::CursorLeft { .. } => {
                with_session(id, |s| {
                    s.last_cursor = None;
                    s.pointer_in_body = false;
                });
                EventResult::Propagate
            }
            winit::event::WindowEvent::HoveredFile(_) => {
                #[cfg(windows)]
                let live_drag = {
                    if let Some((lx, ly)) = cursor_client_pos(_win) {
                        with_session(id, |s| s.last_cursor = Some((lx, ly)));
                        true
                    } else {
                        false
                    }
                };
                #[cfg(not(windows))]
                let live_drag = false;
                let inside = with_session(id, |s| {
                    if s.is_frozen() || s.discard_confirm {
                        s.drop_hover = false;
                        return false;
                    }
                    let target = resolve_drop_target(
                        s.last_cursor,
                        live_drag,
                        s.pane_rect,
                        s.body_rect,
                        windowed,
                    );
                    let hit = target != DropTarget::Outside;
                    s.drop_hover = hit;
                    s.pointer_in_body = target == DropTarget::Body;
                    hit
                })
                .unwrap_or(false);
                if inside {
                    refresh_session(id);
                }
                EventResult::Propagate
            }
            winit::event::WindowEvent::HoveredFileCancelled => {
                let changed = with_session(id, |s| {
                    let was = s.drop_hover;
                    s.drop_hover = false;
                    s.last_cursor = None;
                    s.pointer_in_body = false;
                    was
                })
                .unwrap_or(false);
                if changed {
                    refresh_session(id);
                }
                EventResult::Propagate
            }
            winit::event::WindowEvent::DroppedFile(path) => {
                let path = path.clone();
                #[cfg(windows)]
                let live_drag = {
                    if let Some((lx, ly)) = cursor_client_pos(_win) {
                        with_session(id, |s| s.last_cursor = Some((lx, ly)));
                        true
                    } else {
                        false
                    }
                };
                #[cfg(not(windows))]
                let live_drag = false;
                let target = with_session(id, |s| {
                    s.drop_hover = false;
                    if s.is_frozen() {
                        return DropTarget::Outside;
                    }
                    let t = resolve_drop_target(
                        s.last_cursor,
                        live_drag,
                        s.pane_rect,
                        s.body_rect,
                        windowed,
                    );
                    s.pointer_in_body = t == DropTarget::Body;
                    t
                })
                .unwrap_or(DropTarget::Outside);
                if target == DropTarget::Outside {
                    refresh_session(id);
                    return EventResult::Propagate;
                }
                handle_dropped_file(id, path);
                EventResult::PreventDefault
            }
            winit::event::WindowEvent::Ime(ime) => {
                let allowed = with_session(id, |s| {
                    s.editor_focused && !s.is_frozen() && !s.discard_confirm
                })
                .unwrap_or(false);
                if !allowed {
                    return EventResult::Propagate;
                }
                match ime {
                    winit::event::Ime::Preedit(text, cursor) => {
                        with_session(id, |s| s.doc.ime_preedit(text, *cursor));
                        refresh_session(id);
                        EventResult::PreventDefault
                    }
                    winit::event::Ime::Commit(text) => {
                        ime_committed(id, text);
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

/// The input method has finished a word. A save that waited for it follows at once: the
/// next word may have begun before the next look at the drafts.
fn ime_committed(id: u64, text: &str) {
    let save_now = with_session(id, |s| match s.doc.try_ime_commit(text) {
        Ok(()) => {
            s.sync_inline_pictures();
            s.mark_dirty();
            Some(std::mem::take(&mut s.save_after_word))
        }
        Err(e) => {
            s.status = i18n::tr(e).to_owned();
            None
        }
    })
    .flatten();
    refresh_session(id);
    if save_now.is_some() {
        queue_spell_debounced(id);
    }
    if save_now == Some(true) {
        if let Some((id, account, req, files)) = with_session(id, |s| s.begin_autosave()).flatten()
        {
            refresh_session(id);
            run_job(id, account, req, files, true);
        }
    }
}

/// Opens a new draft inline in the reading pane (keeping any existing drafts open as tabs).
/// Pass `workspace` when called from inside a `Workspace` method so avatars and policies
/// resolve immediately without re-borrowing `STATE`.
pub fn open_draft(init: DraftInit, workspace: Option<&crate::workspace::Workspace>) -> u64 {
    // If this stored draft ID is already open in a session, focus it instead of duplicating.
    if let Some(ref existing_id) = init.draft_id {
        let already = SESSIONS.with(|s| {
            s.borrow()
                .iter()
                .find(|d| {
                    d.account == init.account && d.draft_id.as_deref() == Some(existing_id.as_str())
                })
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
                focus_inline_session_with(sid, workspace);
            }
            return sid;
        }
    }

    let leave_search = init.draft_base["replySource"].is_string()
        && main_ui().is_some_and(|ui| ui.get_search_focused());
    let blank = |text: &str| text.trim().is_empty();
    // A new message or a forward: it has nobody to go to yet.
    let needs_recipient = init.draft_id.is_none()
        && [&init.to, &init.cc, &init.bcc]
            .into_iter()
            .all(|field| blank(field));
    let load_pics_args = init.draft_id.clone().and_then(|did| {
        let doc = RichDocument::open_from_draft(&init.body, &init.draft_base);
        let pics = doc.pictures();
        (!pics.is_empty()).then(|| (init.account.clone(), did, pics))
    });

    let id = next_id();
    let session = DraftSession::from_init(id, init);
    let own_window = session.is_signature() || signing::writing().own_window;
    SESSIONS.with(|s| s.borrow_mut().push(session));
    if own_window {
        pop_out_session(id);
        // Without the workspace the window could not show who the recipients are.
        with_session(id, |s| s.chips_rev = s.chips_rev.wrapping_add(1));
    }
    if with_session(id, |s| s.window.is_none()).unwrap_or(false) {
        activate_inline(id);
        refresh_all_with(workspace);
        tracing::debug!(leave_search, "Opening inline draft");
        if !leave_search {
            give_keys(if needs_recipient { "to" } else { "text" });
        }
    } else {
        refresh_session_with(id, workspace);
    }
    queue_spell_debounced(id);

    if let Some((account, did, pic_ids)) = load_pics_args {
        let loader = HOST.with(|h| {
            h.borrow()
                .as_ref()
                .map(|host| host.cb.load_saved_pictures.clone())
        });
        if let Some(loader) = loader {
            loader(id, account, did, pic_ids);
        }
    }
    id
}

/// Sets a status message on the active inline draft (e.g. after `outbox-edit` or `Cancel & edit`).
pub fn set_active_status(message: &str) {
    if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
        with_session(id, |s| s.status = message.to_owned());
        refresh_session(id);
    }
}

/// Decoded saved inline picture preview: `(file_id, rgba_pixels, width, height, raw_bytes)`.
pub type DecodedPicturePreview = (String, Vec<u8>, u32, u32, Vec<u8>);

/// Installs off-thread decoded inline picture previews for a reopened saved draft.
pub fn apply_saved_picture_previews(session_id: u64, decoded: Vec<DecodedPicturePreview>) {
    if decoded.is_empty() {
        return;
    }
    let updated = with_session(session_id, |s| {
        let mut any = false;
        for (fid, rgba, w, h, raw_bytes) in decoded {
            if w == 0 || h == 0 || rgba.len() != (w as usize) * (h as usize) * 4 {
                continue;
            }
            let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h);
            let img = Image::from_rgba8(buf);
            let raw = Arc::new(raw_bytes);
            s.picture_sizes.insert(fid.clone(), (w, h));
            if let Some(f) = s.files.iter_mut().find(|f| f.id == fid) {
                f.preview = Some((img.clone(), w, h));
                f.raw_bytes = Some(raw.clone());
                s.vault_seq += 1;
                s.picture_vault
                    .insert(fid.clone(), (s.vault_seq, f.clone()));
                any = true;
            } else if let Some((_, v)) = s.picture_vault.get_mut(&fid) {
                v.preview = Some((img, w, h));
                v.raw_bytes = Some(raw);
                any = true;
            }
        }
        any
    })
    .unwrap_or(false);
    if updated {
        refresh_session(session_id);
    }
}

/// Returns how many drafts are currently open (inline + popped out).
#[allow(dead_code)]
pub fn open_draft_count() -> usize {
    SESSIONS.with(|s| s.borrow().len())
}

/// Single shared close-safety check used by normal Exit, in-app update restart,
/// setup shutdown, and account removal (N4 & N12).
/// Checks ALL open sessions (inline + popped-out): active I/O OR in-flight
/// attachment reads (`attaching > 0`) report `ActiveWork`; unsaved edits report `UnsavedDrafts`.
pub fn check_close_safety(account: Option<&str>) -> CloseSafety {
    SESSIONS.with(|s| {
        let list = s.borrow();
        let any_active = list.iter().any(|d| {
            account.is_none_or(|a| d.account == a
                || matches!(&d.lifecycle.io, DraftIoState::Moving { target, .. } if target == a))
                && (d.lifecycle.has_active_io()
                    || d.attaching > 0
                    || d.pending_close_after_attach
                    || d.pending_send_after_attach.is_some())
        });
        if any_active {
            return CloseSafety::ActiveWork;
        }
        let any_unsaved = list
            .iter()
            .any(|d| account.is_none_or(|a| d.account == a) && d.would_lose_content());
        if any_unsaved {
            CloseSafety::UnsavedDrafts
        } else {
            CloseSafety::Safe
        }
    })
}

/// Returns a deterministic snapshot of all currently dirty compose sessions
/// `(session_id, edit_gen)` so Exit confirmation can detect edits made in a
/// pop-out window while the main window's exit prompt was open (N12).
/// Only the drafts of `account`, if there is one.
pub fn dirty_fingerprint(account: Option<&str>) -> Vec<(u64, u64)> {
    SESSIONS.with(|s| {
        let mut out: Vec<(u64, u64)> = s
            .borrow()
            .iter()
            .filter(|d| account.is_none_or(|a| d.account == a) && d.would_lose_content())
            .map(|d| (d.id, d.lifecycle.edit_gen))
            .collect();
        out.sort_unstable();
        out
    })
}

/// The drafts and signatures that are being saved or sent.
#[derive(Default)]
pub struct RunningJobs {
    pub drafts: Vec<u64>,
    pub saves: bool,
    pub sends: usize,
    /// One of the sends is for a later time.
    pub schedules: bool,
}

pub fn running_jobs() -> RunningJobs {
    let mut jobs = RunningJobs::default();
    SESSIONS.with(|s| {
        for d in s.borrow().iter() {
            let send = match &d.lifecycle.io {
                DraftIoState::Idle => continue,
                DraftIoState::Moving { .. } => None,
                DraftIoState::Saving { queued_send, .. } => *queued_send,
                DraftIoState::Sending { kind, .. } => Some(*kind),
            };
            jobs.drafts.push(d.id);
            match send {
                Some(kind) => {
                    jobs.sends += 1;
                    jobs.schedules |= kind == PendingSend::Schedule;
                }
                None => jobs.saves = true,
            }
        }
    });
    jobs
}

/// The open drafts, with a number that grows with what the user does in them.
pub fn edit_marks() -> Vec<(u64, u64)> {
    SESSIONS.with(|s| s.borrow().iter().map(|d| (d.id, d.own_work)).collect())
}

/// Shows the first of these drafts whose last save or send failed, and gives what it says
/// about that. None: none of them failed.
pub fn show_failed(drafts: &[u64]) -> Option<String> {
    let id = *drafts
        .iter()
        .find(|id| with_session(**id, |s| s.failed) == Some(true))?;
    let window = with_session(id, |s| s.window.as_ref().map(|w| w.clone_strong())).flatten();
    match window {
        Some(window) => {
            let _ = window.show();
        }
        None => focus_inline_session(id),
    }
    with_session(id, |s| s.status.clone())
}

/// Whether a draft is being saved or sent, or a file is read for one. A window for
/// choosing a file counts only when something in Bareed is `unsaved`.
pub fn at_work(unsaved: bool) -> bool {
    let works = |d: &DraftSession| {
        d.lifecycle.has_active_io()
            || d.reading() > 0
            || unsaved && d.attaching > 0
            || d.pending_close_after_attach
            || d.pending_send_after_attach.is_some()
    };
    // In the middle of a command nobody can tell.
    SESSIONS.with(|s| s.try_borrow().map_or(true, |list| list.iter().any(works)))
}

/// A window for files that is open over a draft, until something is chosen there.
struct Picking(Arc<std::sync::atomic::AtomicUsize>);
impl Picking {
    fn begin(s: &DraftSession) -> Self {
        s.picking.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Picking(s.picking.clone())
    }
}
impl Drop for Picking {
    fn drop(&mut self) {
        self.0.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}

/// Whether an open draft has changes that no running save or send takes with it.
pub fn has_changes() -> bool {
    SESSIONS.with(|s| {
        let Ok(list) = s.try_borrow() else {
            return true;
        };
        list.iter()
            .any(|d| !d.changes_on_their_way() && d.has_changes())
    })
}

/// How many drafts, and how many signatures, have unsaved changes.
pub fn unsaved_counts(account: Option<&str>) -> (usize, usize) {
    SESSIONS.with(|s| {
        let list = s.borrow();
        let unsaved = || {
            list.iter()
                .filter(|d| account.is_none_or(|a| d.account == a) && d.would_lose_content())
        };
        let signatures = unsaved().filter(|d| d.is_signature()).count();
        (unsaved().count() - signatures, signatures)
    })
}

/// Triggers a manual save on every dirty idle compose session (used by update
/// restart and Exit "Save draft"). Returns the number of saves started.
pub fn save_all_dirty_for_close(account: Option<&str>, close_after_save: bool) -> usize {
    let ids: Vec<u64> = SESSIONS.with(|s| {
        s.borrow()
            .iter()
            .filter(|d| account.is_none_or(|a| d.account == a))
            .filter(|d| d.would_lose_content() && !d.lifecycle.has_active_io() && d.attaching == 0)
            .map(|d| d.id)
            .collect()
    });
    let mut started = 0usize;
    for id in ids {
        trigger_save(id, close_after_save);
        if with_session(id, |s| s.lifecycle.has_active_io()).unwrap_or(false) {
            started += 1;
        }
    }
    started
}

/// The word that the input method has not finished is typed text too. False if one does
/// not fit in its draft any more. `signatures`: those as well, as they are saved next.
pub(crate) fn finish_compositions(signatures: bool) -> bool {
    let mut fits = true;
    let mut finished = Vec::new();
    SESSIONS.with(|s| {
        for session in s.borrow_mut().iter_mut() {
            if session.is_signature() && !signatures || session.is_frozen() {
                continue;
            }
            match session.doc.ime_finish() {
                Ok(true) => {
                    session.sync_inline_pictures();
                    // An open question about unsaved changes stays open.
                    let asked = session.discard_confirm;
                    session.mark_arrived();
                    session.discard_confirm = asked;
                    finished.push((
                        session.id,
                        session.window.as_ref().map(|w| w.clone_strong()),
                    ));
                }
                Ok(false) => {}
                Err(_) => fits = false,
            }
        }
    });
    for (id, window) in finished {
        // The input method starts anew. Else it types the word a second time when the
        // shutdown is called off.
        let restart = |w: &slint::Window| {
            let _ = w.with_winit_window(|ww| {
                ww.set_ime_allowed(false);
                ww.set_ime_allowed(true);
            });
        };
        match window {
            Some(window) => restart(window.window()),
            None => {
                if let Some(ui) = main_ui() {
                    restart(ui.window());
                }
            }
        }
        refresh_session(id);
    }
    fits
}

/// Starts an automatic save of every draft whose changes are nowhere yet, without
/// waiting for a pause in the typing. `tried` has the states that were sent before,
/// so that one that fails is not sent again. Returns how many were started.
fn save_unsaved_now(tried: &mut Vec<(u64, u64)>) -> usize {
    let jobs: Vec<_> = SESSIONS.with(|s| {
        let Ok(mut list) = s.try_borrow_mut() else {
            return Vec::new();
        };
        let mut jobs = Vec::new();
        for session in list.iter_mut() {
            let state = (session.id, session.lifecycle.edit_gen);
            // A signature is in use as soon as it is saved: only its author saves it.
            // A draft that waits for an answer about a key is not touched either, and
            // a reply or forward that nobody wrote in is no draft yet.
            if session.is_signature()
                || session.key_change.is_some()
                || session.lifecycle.has_active_io()
                || !session.lifecycle.is_dirty()
                || tried.contains(&state)
            {
                continue;
            }
            tried.push(state);
            session.sync_inline_pictures();
            let (req, new_file_ids) = session.build_job("draft", true, None);
            if session.lifecycle.begin_save(
                true,
                session.account.clone(),
                session.account_gen,
                new_file_ids,
                false,
            ) {
                session.changes_taken();
                jobs.push((
                    session.id,
                    session.account.clone(),
                    req,
                    session.held_files(),
                ));
            }
        }
        jobs
    });
    let started = jobs.len();
    for (id, account, req, files) in jobs {
        refresh_session(id);
        run_job(id, account, req, files, true);
    }
    started
}

/// Where the end of the session puts unsaved drafts.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keep {
    /// In Drafts, as nobody is asked.
    Drafts,
    /// In copies beside Drafts, as the user is asked next.
    Copies,
}
impl Keep {
    /// The Kit asks on Windows and macOS only.
    pub fn here() -> Self {
        if cfg!(any(windows, target_os = "macos")) {
            Keep::Copies
        } else {
            Keep::Drafts
        }
    }
}

/// The session of the computer ends: every draft is in Drafts, or has a copy, when this
/// returns, or `left` is over. Whether nothing is missing. It asks nothing, and the window
/// can go on after it. `running` says whether a job of a draft still runs; `hear` tells the
/// drafts about those that ended, which the event loop does at other times.
pub fn keep_for_shutdown(
    place: Keep,
    left: Duration,
    running: impl Fn() -> bool,
    hear: impl Fn(),
) -> bool {
    let start = Instant::now();
    // In the middle of a command, the last automatic save is what is left.
    if SESSIONS.with(|s| s.try_borrow_mut().is_err()) {
        note("the open drafts were in use");
        return false;
    }
    let fits = finish_compositions(false);
    if place == Keep::Copies {
        unsaved_copy::session_ends();
    }
    let mut in_time = true;
    let mut tried = Vec::new();
    loop {
        // Asked first: a job that ends after this is heard in the next round.
        let busy = running() || unsaved_copy::writing();
        hear();
        unsaved_copy::hear();
        // A draft that was being saved may have newer changes.
        let started = match place {
            Keep::Drafts => save_unsaved_now(&mut tried),
            Keep::Copies => unsaved_copy::write(&mut tried),
        };
        // To hear of a save can start the next job: a Send that waited for it, or the
        // last save before a draft closes.
        if !busy && started == 0 && !any_job_open() {
            break;
        }
        if start.elapsed() >= left {
            note(&format!(
                "the time was over after {} ms",
                start.elapsed().as_millis()
            ));
            in_time = false;
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    if !fits {
        note("an unfinished word made a draft too large");
    }
    let behind: Vec<_> = SESSIONS.with(|s| {
        let list = s.borrow();
        let missing = list
            .iter()
            .filter(|d| place == Keep::Drafts || !d.is_kept());
        missing.filter_map(DraftSession::left_behind).collect()
    });
    for why in &behind {
        note(&format!("a draft is not kept: {why}"));
    }
    fits && in_time && behind.is_empty()
}

/// Writes to standard error, for whoever looks into a draft that was lost. Never what is
/// in a message, an address or a path. Standard error may be closed, and `eprintln!`
/// would panic then.
pub fn note(what: &str) {
    use std::io::Write as _;
    let _ = writeln!(std::io::stderr(), "Bareed E_DRAFT: {what}.");
}

/// Whether a draft has a job whose end it has not heard of.
fn any_job_open() -> bool {
    SESSIONS.with(|s| s.borrow().iter().any(|d| d.lifecycle.has_active_io()))
}

/// True if any open draft has unsaved changes that would be lost on app exit.
pub fn has_unsaved_drafts() -> bool {
    check_close_safety(None) == CloseSafety::UnsavedDrafts
}

/// True if any open draft currently has a save, send, or attachment job in flight.
pub fn has_active_io() -> bool {
    check_close_safety(None) == CloseSafety::ActiveWork
}

/// True if `account` has any open draft with unsaved content.
pub fn has_unsaved_drafts_for_account(account: &str) -> bool {
    check_close_safety(Some(account)) == CloseSafety::UnsavedDrafts
}

/// True if `account` has any open draft with an in-flight save, send, or attachment job.
pub fn has_active_io_for_account(account: &str) -> bool {
    check_close_safety(Some(account)) == CloseSafety::ActiveWork
}

/// Surfaces the first dirty/active draft (either showing the inline pane or bringing
/// a dirty popped-out window forward) when exit or account removal is blocked.
pub fn surface_dirty_draft(account: Option<&str>) {
    let target = SESSIONS.with(|s| {
        s.borrow()
            .iter()
            .find(|d| {
                account.is_none_or(|a| d.account == a)
                    && (d.would_lose_content() || d.lifecycle.has_active_io() || d.attaching > 0)
            })
            .map(|d| (d.id, d.window.is_some()))
    });
    if let Some((sid, popped)) = target {
        if popped {
            with_session(sid, |s| {
                if let Some(w) = &s.window {
                    let _ = w.show();
                }
            });
        } else {
            focus_inline_session(sid);
        }
    }
}

thread_local! {
    /// The draft whose own window was asked to quit Bareed just now.
    static QUIT_ASKED_IN: Cell<Option<u64>> = const { Cell::new(None) };
}

/// The draft in whose own window Quit was chosen, told once.
pub fn quit_asked_in() -> Option<u64> {
    QUIT_ASKED_IN.with(Cell::take)
}

/// After Keep editing on the question about closing Bareed: brings back the
/// window of the draft `asked_in`, where the keyboard still is in its place.
/// When no draft is open in the main window, that of an unsaved one. False when
/// writing goes on in the main window.
pub fn back_to_own_window(asked_in: Option<u64>) -> bool {
    let main = INLINE_VISIBLE.with(Cell::get) && ACTIVE_INLINE.with(Cell::get).is_some();
    let window = SESSIONS.with(|s| {
        let list = s.borrow();
        let own = |d: &&DraftSession| d.window.is_some();
        list.iter()
            .filter(own)
            .find(|d| Some(d.id) == asked_in)
            .or_else(|| {
                list.iter()
                    .filter(own)
                    .find(|d| !main && d.would_lose_content())
            })
            .and_then(|d| d.window.as_ref().map(|w| w.clone_strong()))
    });
    let Some(window) = window else { return false };
    let _ = window.show();
    window.window().set_minimized(false);
    let _ = window.window().with_winit_window(|win| win.focus_window());
    true
}

/// Shows the inline draft pane again if any inline drafts are open (e.g. from a pill).
pub fn show_inline_drafts() {
    let target = ACTIVE_INLINE.with(Cell::get).or_else(|| {
        SESSIONS.with(|s| s.borrow().iter().find(|d| d.window.is_none()).map(|d| d.id))
    });
    if let Some(id) = target {
        focus_inline_session(id);
    }
}

/// Hides the inline compose pane temporarily so the user can read mail while keeping drafts open.
pub fn hide_inline_temporarily() {
    if let Some(id) = ACTIVE_INLINE.with(Cell::get) {
        leave_recipient_field(id);
    }
    INLINE_VISIBLE.with(|v| v.set(false));
    refresh_all();
    give_keys("");
}

/// Re-translates dynamic labels (schedule presets, spell language labels) on all open compose surfaces.
pub fn refresh_language() {
    SESSIONS.with(|s| {
        for d in s.borrow_mut().iter_mut() {
            d.static_models_rev = d.static_models_rev.wrapping_add(1);
        }
    });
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

fn close_compose_window(win: ComposeWindow) {
    // Unmount all conditional children (e.g. schedule/account ComboBoxes) before
    // destroying the secondary Slint window so global translation switches never
    // touch stale widget bindings.
    win.set_view(ComposeView::default());
    win.set_account_choices(ModelRc::default());
    win.set_schedule_preset_labels(ModelRc::default());
    win.set_spell_lang_labels(ModelRc::default());
    win.set_to_chips(ModelRc::default());
    win.set_cc_chips(ModelRc::default());
    win.set_bcc_chips(ModelRc::default());
    win.set_autocomplete_items(ModelRc::default());
    win.set_key_change_rows(ModelRc::default());
    let _ = win.hide();
    drop(win);
}

/// The input method has begun a word in the text, and not finished it.
#[cfg(test)]
pub fn compose_word_for_test(id: u64, word: &str) {
    with_session(id, |s| {
        s.doc.move_doc_end(false);
        s.doc.ime_preedit(word, None);
    });
}

/// Closes all popped-out compose windows and clears sessions on app shutdown. What was
/// unsaved is given up, and its copies with it.
pub fn close_all() {
    SESSIONS.with(|s| {
        s.borrow_mut()
            .iter_mut()
            .for_each(DraftSession::drop_copies)
    });
    close_all_at_the_end();
}

/// Discard was the answer: closes the drafts that it was about, so that nothing saves them
/// any more. One that has no changes, or whose changes a running job has with it, was not
/// asked about.
pub fn close_given_up() {
    let ids: Vec<u64> = SESSIONS.with(|s| {
        let list = s.borrow();
        list.iter()
            .filter(|d| !d.changes_on_their_way() && d.would_lose_content())
            .map(|d| d.id)
            .collect()
    });
    for id in ids {
        remove_session(id);
    }
}

/// The same when nobody was asked: the next start brings the copies back.
pub fn close_all_at_the_end() {
    REMOVING_ACCOUNTS.with(|r| r.borrow_mut().clear());
    let sessions = SESSIONS.with(|s| std::mem::take(&mut *s.borrow_mut()));
    // First of all: nothing being prepared may still get into the Outbox.
    for s in &sessions {
        s.merge.stop();
    }
    HOST.with(|h| {
        if let Some(host) = h.borrow().as_ref() {
            for s in &sessions {
                host.spell.cancel_session(s.id);
            }
        }
    });
    for mut s in sessions {
        if let Some(win) = s.window.take() {
            close_compose_window(win);
        }
    }
    ACTIVE_INLINE.with(|a| a.set(None));
    INLINE_VISIBLE.with(|v| v.set(false));
    if let Some(ui) = main_ui() {
        ui.set_compose_view(ComposeView::default());
        ui.set_compose_tabs(ModelRc::default());
        ui.set_compose_to_chips(ModelRc::default());
        ui.set_compose_cc_chips(ModelRc::default());
        ui.set_compose_bcc_chips(ModelRc::default());
        ui.set_compose_autocomplete_items(ModelRc::default());
        ui.set_compose_key_changes(ModelRc::default());
        ui.set_open_drafts_count(0);
    }
}

/// Closes any open drafts belonging to a removed account, drops any cached
/// rich clipboard entry originating from that account (N5), and removes the
/// deleted account from every surviving session's `From` picker (R5).
pub fn close_account(account: &str) {
    RICH_CLIPBOARD.with(|c| {
        let drop_it = c.borrow().as_ref().is_some_and(|e| e.account == account);
        if drop_it {
            *c.borrow_mut() = None;
        }
    });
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
    let surviving: Vec<u64> = SESSIONS.with(|s| {
        let mut list = s.borrow_mut();
        let mut touched = Vec::new();
        for d in list.iter_mut() {
            let before = d.accounts.len();
            d.accounts.retain(|a| a.id != account);
            if d.accounts.len() != before {
                if d.accounts.len() <= 1 {
                    d.can_switch_account = false;
                }
                d.static_models_rev = d.static_models_rev.wrapping_add(1);
                touched.push(d.id);
            }
        }
        touched
    });
    for id in surviving {
        refresh_session(id);
    }
}

/// Collects avatar fetch requests for all visible compose sessions belonging to `account`
/// so `Workspace::request_visible_avatars()` queues them in the same pass without wiping
/// any other surface's pending queue.
pub fn collect_avatar_requests(
    workspace: &crate::workspace::Workspace,
    account: &str,
    targets: &mut Vec<avatar::AvatarRequest>,
) {
    let active_inline = ACTIVE_INLINE.with(Cell::get);
    let inline_visible = INLINE_VISIBLE.with(Cell::get);
    SESSIONS.with(|s| {
        let Ok(list) = s.try_borrow() else { return };
        for session in list.iter() {
            if session.account != account {
                continue;
            }
            let visible =
                session.window.is_some() || (inline_visible && active_inline == Some(session.id));
            if !visible {
                continue;
            }
            for fi in 0..3 {
                let raw = session.combined_recipient(fi);
                for (name, addr) in parse_recipient_entries(&raw) {
                    if !addr.is_empty() {
                        let policy = session.recipients.recipient_chip_avatar_policy(
                            &session.account,
                            fi,
                            &addr,
                            workspace,
                        );
                        targets.push(avatar::AvatarRequest {
                            account: session.account.clone(),
                            name,
                            address: addr,
                            policy,
                        });
                    }
                }
            }
            if session.recipients.autocomplete_field >= 0 {
                for (name, addr, eligible) in &session.recipients.autocomplete_candidates {
                    if !addr.is_empty() {
                        let policy = session.recipients.autocomplete_avatar_policy(
                            &session.account,
                            addr,
                            *eligible,
                            workspace,
                        );
                        targets.push(avatar::AvatarRequest {
                            account: session.account.clone(),
                            name: name.clone(),
                            address: addr.clone(),
                            policy,
                        });
                    }
                }
            }
        }
    });
}

/// Reconciles prefilled Reply/Forward recipient policies across all open compose
/// sessions when an asynchronous verdict settles on their source message.
pub fn reconcile_source_policy(
    account: &str,
    message_id: &str,
    new_policy: &avatar::AvatarPolicy,
    workspace: &crate::workspace::Workspace,
) {
    let provider = workspace.receiving_provider(account);
    let changed_ids: Vec<u64> = SESSIONS.with(|s| {
        let Ok(mut list) = s.try_borrow_mut() else {
            return Vec::new();
        };
        let mut out = Vec::new();
        for session in list.iter_mut() {
            if session
                .recipients
                .reconcile_for_source(account, message_id, new_policy, provider)
            {
                out.push(session.id);
            }
        }
        out
    });
    for id in changed_ids {
        refresh_session_with(id, Some(workspace));
    }
}

/// Re-renders chips and autocomplete avatars for all open compose sessions after
/// an avatar photo arrives or `show_contact_photos` changes.
pub fn refresh_avatars_with(workspace: &crate::workspace::Workspace) {
    SESSIONS.with(|s| {
        if let Ok(mut list) = s.try_borrow_mut() {
            for d in list.iter_mut() {
                d.chips_rev = d.chips_rev.wrapping_add(1);
            }
        }
    });
    refresh_all_with(Some(workspace));
}

/// Delivers debounced autocomplete results from `AutocompleteWorker` strictly to
/// the draft session that requested `gen` (protecting against stale results and
/// keeping suggestions completely separate across open drafts).
pub fn on_autocomplete_results(
    gen: u64,
    account: &str,
    field: i32,
    query: &str,
    items: Vec<(String, String, bool)>,
    workspace: Option<&crate::workspace::Workspace>,
) {
    let target = SESSIONS.with(|s| {
        let Ok(mut list) = s.try_borrow_mut() else {
            return None;
        };
        for session in list.iter_mut() {
            if session.pending_ac_gen != Some(gen) {
                continue;
            }
            if session.account != account
                || session.is_frozen()
                || session.recipients.focused_field != field
            {
                return None;
            }
            let Some(input) = usize::try_from(field)
                .ok()
                .and_then(|fi| session.recipient_inputs.get(fi))
            else {
                return None;
            };
            if trailing_autocomplete_query(input).as_deref() != Some(query) {
                return None;
            }
            session
                .recipients
                .set_autocomplete(field, query.to_owned(), items);
            session.chips_rev = session.chips_rev.wrapping_add(1);
            return Some(session.id);
        }
        None
    });
    if let Some(id) = target {
        refresh_session_with(id, workspace);
        request_visible_avatars_now(workspace);
    }
}

/// Called by the job runner when a compose `draft` (manual or autosave) or `send` finishes.
/// Routes every completion through the single [`DraftLifecycle`] state machine,
/// enforcing account/generation binding (N2), generation-checked save-and-close (N1),
/// and unconditional forward/quote source cleanup after successful saves (N8).
pub fn on_job_done(session_id: u64, op: &str, autosave: bool, result: Result<Value, String>) {
    let mut next_send: Option<PendingSend> = None;
    let mut save_again_and_close = false;
    let mut close_now = false;
    let mut held = false;
    let mut main_status: Option<(String, bool)> = None;

    with_session(session_id, |s| {
        // N2: bind every completion to the exact (account, account_gen) that started it.
        if !s.lifecycle.matches_account(&s.account, s.account_gen) {
            return;
        }
        s.failed = result.as_ref().map_or(true, |v| v["error"].is_string());
        match (op, result) {
            ("move-draft", result) => {
                let DraftIoState::Moving { target, .. } = &s.lifecycle.io else { return };
                let next = s.accounts.iter().find(|choice| choice.id == *target).cloned();
                s.lifecycle.io = DraftIoState::Idle;
                match (result, next) {
                    (Ok(saved), Some(next)) => {
                        s.draft_base["revision"] = saved["revision"].clone();
                        s.apply_account(next);
                    }
                    (Err(error), _) => {
                        tracing::warn!("Local draft transfer failed");
                        s.status = error;
                    }
                    _ => s.status = i18n::tr("Account not found").into(),
                }
            }
            ("draft", Ok(v)) if v["held"] == true => {
                held = true;
                s.unsaved_since.get_or_insert_with(Instant::now);
                s.autosave_note = i18n::tr("Unsaved changes").to_owned();
                match s.lifecycle.save_held(s.attaching) {
                    SaveCompletion::DispatchQueuedSend(kind) => next_send = Some(kind),
                    SaveCompletion::WaitAttachThenSend(kind) => {
                        s.pending_send_after_attach = Some(kind)
                    }
                    SaveCompletion::SaveAgainAndClose => save_again_and_close = true,
                    SaveCompletion::WaitAttachThenClose => s.pending_close_after_attach = true,
                    SaveCompletion::CloseSession | SaveCompletion::Idle => {}
                }
            }
            ("draft", Ok(v)) => {
                let had_error = v["error"].is_string();
                if had_error {
                    crate::SAVE_FAILURES.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                }
                if let Some(id) = v["id"].as_str().or_else(|| v["draftId"].as_str()) {
                    s.draft_id = Some(id.to_owned());
                    s.can_switch_account &= v["protonSaved"] != true && !s.has_quote
                        && ["replySource", "forwardSource", "attachedMessage", "attachedMessages", "protonDraft"]
                            .iter().all(|field| s.draft_base[*field].is_null());
                    s.copies_were_saved();
                }
                if let Some(rev) = v["revision"].as_u64() {
                    s.draft_base["revision"] = json!(rev);
                }
                // Release `.picked` ONLY for the exact attachment IDs included in the
                // submitted snapshot; any file added concurrently while saving keeps its bytes!
                let (acked_ids, step) = s.lifecycle.finish_save(!had_error, s.attaching);
                if !acked_ids.is_empty() {
                    for f in &mut s.files {
                        if acked_ids.iter().any(|id| id == &f.id) {
                            f.picked = None;
                        }
                    }
                }
                // N8: clear forwardSource/quoteSource/attachedMessage after EVERY successful
                // save that stored the draft (even when no new files were added).
                if !had_error {
                    if let Some(obj) = s.draft_base.as_object_mut() {
                        obj.remove("quoteSource");
                        obj.remove("forwardSource");
                        obj.remove("attachedMessage");
                        obj.remove("attachedMessages");
                    }
                }
                if let Some(err) = v["error"].as_str() {
                    s.status = err.to_owned();
                    s.autosave_note = if autosave {
                        i18n::tr("Autosave paused").to_owned()
                    } else {
                        i18n::tr("Save failed").to_owned()
                    };
                } else {
                    s.status.clear();
                    s.autosave_note = if s.lifecycle.is_dirty() {
                        i18n::tr("Unsaved changes").to_owned()
                    } else {
                        i18n::tr("Saved").to_owned()
                    };
                    if !autosave
                        && matches!(step, SaveCompletion::Idle | SaveCompletion::CloseSession)
                    {
                        main_status = Some((i18n::tr("Draft saved.").to_owned(), false));
                    }
                }
                match step {
                    SaveCompletion::DispatchQueuedSend(kind) => next_send = Some(kind),
                    SaveCompletion::WaitAttachThenSend(kind) => {
                        s.pending_send_after_attach = Some(kind);
                    }
                    SaveCompletion::SaveAgainAndClose => save_again_and_close = true,
                    SaveCompletion::WaitAttachThenClose => s.pending_close_after_attach = true,
                    SaveCompletion::CloseSession => close_now = true,
                    SaveCompletion::Idle => {}
                }
            }
            ("signature", Ok(v)) => {
                let (_, step) = s.lifecycle.finish_save(true, s.attaching);
                s.draft_base["signatureEdit"] = v["id"].clone();
                s.status.clear();
                s.autosave_note = i18n::tr("Saved").to_owned();
                match step {
                    SaveCompletion::SaveAgainAndClose => save_again_and_close = true,
                    SaveCompletion::WaitAttachThenClose => s.pending_close_after_attach = true,
                    SaveCompletion::CloseSession => close_now = true,
                    _ => {}
                }
                main_status = Some((i18n::tr("Signature saved.").to_owned(), false));
            }
            ("signature", Err(err)) => {
                let _ = s.lifecycle.finish_save(false, s.attaching);
                s.autosave_note = i18n::tr("Save failed").to_owned();
                s.status = err;
            }
            ("draft", Err(err)) => {
                crate::SAVE_FAILURES.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
                let _ = s.lifecycle.finish_save(false, s.attaching);
                s.autosave_note = if autosave {
                    i18n::tr("Autosave paused").to_owned()
                } else {
                    i18n::tr("Save failed").to_owned()
                };
                s.status = err;
            }
            ("send", Ok(v)) => {
                if let Some(err) = v["error"].as_str() {
                    if v["uncertain"] == true {
                        // Match main.rs: uncertain delivery closes the form and refreshes
                        // delivery status so the user cannot accidentally send twice.
                        let _ = s.lifecycle.finish_send(true);
                        main_status = Some((err.to_owned(), false));
                        close_now = true;
                    } else {
                        let persisted = v["draftId"].is_string();
                        let acked_ids = s.lifecycle.finish_send(persisted);
                        if let Some(id) = v["draftId"].as_str() {
                            s.draft_id = Some(id.to_owned());
                            s.can_switch_account = false;
                            s.copies_were_saved();
                            s.draft_base["retrySaved"] = json!(true);
                            if let Some(obj) = s.draft_base.as_object_mut() {
                                obj.remove("quoteSource");
                                obj.remove("forwardSource");
                                obj.remove("attachedMessage");
                                obj.remove("attachedMessages");
                            }
                        }
                        if let Some(rev) = v["revision"].as_u64() {
                            s.draft_base["revision"] = json!(rev);
                        }
                        for f in &mut s.files {
                            if acked_ids.iter().any(|id| id == &f.id) {
                                f.picked = None;
                            }
                        }
                        if v["protonKeyChanged"] == true {
                            let changes = crate::proton_keys::parse_changes(&v["keyChanges"]);
                            if !changes.is_empty() {
                                let prompt = crate::proton_keys::change_prompt(&changes);
                                let rows = crate::proton_keys::change_rows(&changes);
                                let accept_map =
                                    crate::proton_keys::accept_map_from_changes(&changes);
                                s.key_change = Some(PendingKeyChange {
                                    prompt: prompt.clone(),
                                    rows,
                                    accept_map,
                                    send_kind: s.last_send_kind,
                                });
                                s.key_change_focus_tick = s.key_change_focus_tick.saturating_add(1);
                                s.status.clear();
                                main_status = Some((prompt, false));
                            } else {
                                s.status = err.to_owned();
                                main_status = Some((err.to_owned(), false));
                            }
                        } else {
                            s.status = err.to_owned();
                            main_status = Some((err.to_owned(), false));
                        }
                    }
                } else {
                    let _ = s.lifecycle.finish_send(true);
                    let msg = crate::format_submit_status("send", &s.provider, &v);
                    main_status = Some((msg, v["undoable"] == true));
                    close_now = true;
                }
            }
            ("send", Err(err)) => {
                let _ = s.lifecycle.finish_send(false);
                s.status = err.clone();
                main_status = Some((err, false));
            }
            _ => {}
        }
    });

    if let Some((msg, undoable)) = main_status {
        let notify = HOST.with(|h| {
            h.borrow()
                .as_ref()
                .map(|host| host.cb.notify_status.clone())
        });
        if let Some(notify) = notify {
            notify(&msg, undoable);
        }
    }

    if close_now {
        remove_session(session_id);
        return;
    }
    refresh_session(session_id);
    if save_again_and_close {
        trigger_save(session_id, true);
    } else if let Some(pending) = next_send {
        dispatch_queued_send_now(session_id, pending);
    }
    if held {
        // Unless that is being saved or sent by now.
        unsaved_copy::copy_after_refused_save(session_id);
    }
}

/// Routes a Proton key-change response from `Workspace::confirm_proton_key_change`
/// strictly to the open compose session matching exact `(account, draftId, revision)` (N18).
/// Never falls back to an unrelated active inline draft.
pub fn prompt_proton_key_change_for_draft(account: &str, result: &Value) -> bool {
    let changes = crate::proton_keys::parse_changes(&result["keyChanges"]);
    if changes.is_empty() {
        return false;
    }
    let draft_id = result["draftId"].as_str().unwrap_or("");
    let expected_rev = result["revision"].as_u64();
    if account.is_empty() || draft_id.is_empty() || expected_rev.is_none() {
        return false;
    }
    let target = SESSIONS.with(|s| {
        s.borrow()
            .iter()
            .find(|d| {
                d.account == account
                    && d.draft_id.as_deref() == Some(draft_id)
                    && d.draft_base["revision"].as_u64() == expected_rev
            })
            .map(|d| d.id)
    });
    let Some(session_id) = target else {
        return false;
    };
    let prompt = crate::proton_keys::change_prompt(&changes);
    let rows = crate::proton_keys::change_rows(&changes);
    let accept_map = crate::proton_keys::accept_map_from_changes(&changes);
    with_session(session_id, |s| {
        s.draft_base["retrySaved"] = json!(true);
        s.key_change = Some(PendingKeyChange {
            prompt: prompt.clone(),
            rows,
            accept_map,
            send_kind: s.last_send_kind,
        });
        s.key_change_focus_tick = s.key_change_focus_tick.saturating_add(1);
        s.status.clear();
    });
    refresh_session(session_id);
    true
}

/// Closes the open lists of the window that shows the draft: they would stay on
/// top of a question, and keep the keyboard.
fn close_lists(id: u64) {
    let own = with_session(id, |s| s.window.as_ref().map(|w| w.clone_strong())).flatten();
    if let Some(win) = own {
        crate::drop_down::close_lists(win.window());
    } else if let Some(ui) = main_ui() {
        crate::drop_down::close_lists(ui.window());
    }
}

/// Handles a pop-out window's OS close request (`X` button or `Alt+F4`).
/// Always keeps the window open while sending, attaching files (Q5), removing the
/// account (Q1), or while unsaved changes exist — a second close click NEVER silently
/// discards unsaved work!
pub fn handle_popout_close_request(id: u64) -> slint::CloseRequestResponse {
    let keep = with_session(id, |s| {
        // Already asked. Closing again is no answer, also when the draft was
        // saved in the meantime.
        if s.discard_confirm {
            return true;
        }
        if s.is_frozen() {
            s.status = i18n::tr("Wait for this message to finish sending.").to_owned();
            return true;
        }
        if s.attaching > 0 {
            s.status = i18n::tr("Wait for the files to finish attaching.").to_owned();
            return true;
        }
        if s.would_lose_content() {
            s.ask_about_changes();
            return true;
        }
        false
    })
    .unwrap_or(false);
    if keep {
        close_lists(id);
        refresh_session(id);
        slint::CloseRequestResponse::KeepWindowShown
    } else {
        remove_session(id);
        slint::CloseRequestResponse::HideWindow
    }
}

// ---------------------------------------------------------------------------
// Internal actions, keyboard/pointer handling, pop-out, autosave, drop files
// ---------------------------------------------------------------------------

fn focus_inline_session(id: u64) {
    focus_inline_session_with(id, None);
}

fn focus_inline_session_with(id: u64, workspace: Option<&crate::workspace::Workspace>) {
    let same_tab = ACTIVE_INLINE.with(|active| active.get() == Some(id));
    activate_inline(id);
    with_session(id, |s| {
        s.last_chips_rev = 0;
        s.last_files_rev = 0;
        s.last_static_models_rev = 0;
    });
    refresh_all_with(workspace);
    if same_tab {
        give_keys("last");
        return;
    }
    if let Some(ui) = main_ui() {
        ui.set_compose_last_field(with_session(id, |s| s.last_inline_field).unwrap_or_default());
    }
    give_keys("back");
}

/// The draft in the main window gets the keyboard: in "to", in the "text" or
/// where it was "last". Its pane takes it as soon as it is there and no dialog
/// or menu has it.
fn give_keys(field: &str) {
    if let Some(ui) = main_ui() {
        ui.set_compose_focus_ask(field.into());
    }
}

fn remove_session(id: u64) {
    HOST.with(|h| {
        if let Some(host) = h.borrow().as_ref() {
            host.spell.cancel_session(id);
            (host.cb.cancel_autocomplete)(id);
        }
    });
    let removed = SESSIONS.with(|s| {
        let mut list = s.borrow_mut();
        let idx = list.iter().position(|d| d.id == id)?;
        Some(list.remove(idx))
    });
    if let Some(mut s) = removed {
        // A mail merge still being prepared ends with its message.
        s.merge.stop();
        s.drop_copies();
        if let Some(win) = s.window.take() {
            close_compose_window(win);
        }
    }
    if ACTIVE_INLINE.with(Cell::get) == Some(id) {
        let next = SESSIONS.with(|s| s.borrow().iter().find(|d| d.window.is_none()).map(|d| d.id));
        ACTIVE_INLINE.with(|a| a.set(next));
        if let Some(next_id) = next {
            with_session(next_id, |s| {
                s.last_chips_rev = 0;
                s.last_files_rev = 0;
                s.last_static_models_rev = 0;
            });
        } else {
            INLINE_VISIBLE.with(|v| v.set(false));
        }
    }
    refresh_all();
}

pub(crate) fn tick_autosave() {
    let asks = unsaved_copy::still_asks();
    unsaved_copy::copy_later_changes(asks);
    remove_left_copies();
    if asks {
        return;
    }
    let candidates: Vec<(u64, String, Value, Vec<Arc<Picked>>)> = SESSIONS.with(|s| {
        let mut list = s.borrow_mut();
        list.iter_mut()
            .filter(|s| s.autosave_due())
            .filter_map(DraftSession::begin_autosave)
            .collect()
    });

    for (id, account, req, files) in candidates {
        refresh_session(id);
        run_job(id, account, req, files, true);
    }
}

fn tick_spell_debounce() {
    let now = Instant::now();
    let due_ids: Vec<u64> = SESSIONS.with(|s| {
        let Ok(mut list) = s.try_borrow_mut() else {
            return Vec::new();
        };
        let mut ids = Vec::new();
        for session in list.iter_mut() {
            if session.spell_due.is_some_and(|due| now >= due) {
                session.spell_due = None;
                ids.push(session.id);
            }
        }
        ids
    });
    for id in due_ids {
        dispatch_spell_check(id);
    }
}

fn run_job(session_id: u64, account: String, req: Value, files: Vec<Arc<Picked>>, autosave: bool) {
    let runner = HOST.with(|h| h.borrow().as_ref().map(|host| host.cb.run_job.clone()));
    if let Some(runner) = runner {
        runner(session_id, account, req, files, autosave);
    }
}

fn dispatch_queued_send_now(session_id: u64, kind: PendingSend) {
    let prepared = with_session(session_id, |s| {
        if s.doc.is_composing() {
            s.doc.ime_cancel();
        }
        if s.has_invalid_recipients() {
            s.status = i18n::tr("Check the recipients and subject.").to_owned();
            return None;
        }
        let schedule_at = if kind == PendingSend::Schedule {
            match timed::when(
                &s.schedule_preset,
                &s.schedule_custom,
                chrono::Utc::now(),
                &crate::zones::local(),
            ) {
                Ok(at) => Some(at),
                Err(e) => {
                    s.status = e.to_string();
                    return None;
                }
            }
        } else {
            None
        };
        s.sync_inline_pictures();
        let (mut req, new_file_ids) = s.build_job("send", false, schedule_at);
        if let Some(accept) = s.pending_accept_key_changes.take() {
            req["acceptKeyChanges"] = accept;
        }
        if !s
            .lifecycle
            .begin_queued_send(kind, s.account.clone(), s.account_gen, new_file_ids)
        {
            return None;
        }
        s.last_send_kind = kind;
        s.status = i18n::tr("Sending…").to_owned();
        Some((s.account.clone(), req, s.held_files()))
    })
    .flatten();

    refresh_session(session_id);
    if let Some((account, req, files)) = prepared {
        run_job(session_id, account, req, files, false);
    }
}

fn trigger_save(id: u64, close_after_save: bool) {
    if with_session(id, |s| s.is_signature()).unwrap_or(false) {
        return signing::save(id, close_after_save);
    }
    let job = with_session(id, |s| {
        if s.attaching > 0 {
            if close_after_save {
                s.pending_close_after_attach = true;
                s.discard_confirm = false;
                s.autosave_note = i18n::tr("Saving…").to_owned();
            } else {
                s.status = i18n::tr("Wait for the files to finish attaching.").to_owned();
            }
            return None;
        }
        if s.lifecycle.has_active_io() {
            if close_after_save && s.lifecycle.close_after_running_save() {
                s.discard_confirm = false;
            }
            return None;
        }
        if s.doc.is_composing() {
            s.doc.ime_cancel();
        }
        s.sync_inline_pictures();
        let (req, new_file_ids) = s.build_job("draft", false, None);
        if !s.lifecycle.begin_save(
            false,
            s.account.clone(),
            s.account_gen,
            new_file_ids,
            close_after_save,
        ) {
            return None;
        }
        s.changes_taken();
        s.autosave_note = i18n::tr("Saving…").to_owned();
        s.discard_confirm = false;
        Some((s.account.clone(), req, s.held_files()))
    })
    .flatten();
    refresh_session(id);
    if let Some((account, req, files)) = job {
        run_job(id, account, req, files, false);
    }
}

fn submit_send_action(id: u64, kind: PendingSend, accept_key_changes: Option<Value>) {
    if with_session(id, |s| s.is_signature()).unwrap_or(false) {
        return signing::save(id, true);
    }
    let prepared = with_session(id, |s| {
        if s.attaching > 0 {
            s.status = i18n::tr("Wait for the files to finish attaching.").to_owned();
            return (SendDecision::AlreadySending, None);
        }
        if s.doc.is_composing() {
            s.doc.ime_cancel();
        }
        if s.has_invalid_recipients() {
            s.status = i18n::tr("Check the recipients and subject.").to_owned();
            return (SendDecision::AlreadySending, None);
        }
        if s.provider == "outlook" {
            if let Err(error) = crate::provider::graph::votes::parse(s.draft_base["voting"].as_str().unwrap_or_default()) {
                s.status = error.to_string();
                return (SendDecision::AlreadySending, None);
            }
        }
        if let Some(reply) = s.draft_base["messageReplyTo"].as_str().filter(|v| !v.trim().is_empty()) {
            if crate::provider::delivery::single(reply).is_none() {
                s.status = i18n::tr("Enter one reply-to address.").to_owned();
                return (SendDecision::AlreadySending, None);
            }
        }
        if let Some(from) = s.draft_base["deliveryFrom"].as_str().filter(|v| !v.is_empty()) {
            if !s.accounts.iter().any(|a| a.id == s.account && a.senders.iter().any(|v| v.eq_ignore_ascii_case(from))) {
                s.status = i18n::tr("Choose an authorized From address.").to_owned();
                return (SendDecision::AlreadySending, None);
            }
        }
        if let Some(problem) = s.sender_problem() {
            s.status = problem;
            return (SendDecision::AlreadySending, None);
        }
        // Pre-send risky-reply / external / missing-attachment guard (#77).
        let split_addrs = |raw: &str| -> Vec<String> {
            raw.split([',', ';'])
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .collect()
        };
        let is_reply_all = s.draft_base["replyAll"].as_bool().unwrap_or(false)
            || s.draft_base["afterReply"]["kind"].as_str() == Some("replyAll");
        let guard_report =
            crate::send_guard::evaluate_send_warnings(&crate::send_guard::SendGuardInput {
                sender_email: s.account.clone(),
                to: split_addrs(&s.combined_recipient(0)),
                cc: split_addrs(&s.combined_recipient(1)),
                bcc: split_addrs(&s.combined_recipient(2)),
                subject: s.subject.clone(),
                body: s.doc.to_plain_text(),
                attachment_count: s.files.len(),
                inline_picture_count: s.doc.pictures().len(),
                is_reply_all,
            });
        if !guard_report.is_empty() && s.send_guard_approved != Some(guard_report.fingerprint) {
            s.send_guard_warnings = guard_report.formatted_lines();
            s.send_guard_fingerprint = Some(guard_report.fingerprint);
            s.send_guard_kind = kind;
            return (SendDecision::AlreadySending, None);
        }
        s.send_guard_warnings.clear();
        s.send_guard_fingerprint = None;
        // Validate schedule time up front before freezing/queuing.
        let schedule_at = if kind == PendingSend::Schedule {
            match timed::when(
                &s.schedule_preset,
                &s.schedule_custom,
                chrono::Utc::now(),
                &crate::zones::local(),
            ) {
                Ok(at) => Some(at),
                Err(e) => {
                    s.status = e.to_string();
                    return (SendDecision::AlreadySending, None);
                }
            }
        } else {
            None
        };
        s.sync_inline_pictures();
        let (mut req, new_file_ids) = s.build_job("send", false, schedule_at);
        let decision =
            s.lifecycle
                .request_send(kind, s.account.clone(), s.account_gen, new_file_ids);
        match decision {
            SendDecision::DispatchNow => {
                if let Some(accept) = accept_key_changes {
                    req["acceptKeyChanges"] = accept;
                }
                s.last_send_kind = kind;
                s.pending_accept_key_changes = None;
                s.status = i18n::tr("Sending…").to_owned();
                (decision, Some((s.account.clone(), req, s.held_files())))
            }
            SendDecision::WaitForSave => {
                s.last_send_kind = kind;
                s.pending_accept_key_changes = accept_key_changes;
                s.status = i18n::tr("Finishing draft save before sending…").to_owned();
                (decision, None)
            }
            SendDecision::AlreadySending => (decision, None),
        }
    });
    refresh_session(id);
    if let Some((SendDecision::DispatchNow, Some((account, req, files)))) = prepared {
        run_job(id, account, req, files, false);
    }
}

fn handle_action(id: u64, name: &str, arg: &str) {
    if with_session(id, |s| s.file_link.is_some()).unwrap_or(false) {
        match name {
            "file-link-cancel" => mail_tools::cancel(id),
            "file-link-upload" => mail_tools::upload(id),
            _ => {}
        }
        return;
    }
    if name == "import-protection" { return mail_tools::import(id); }
    // Nothing is sent, saved or changed behind the question about unsaved
    // changes: it is answered first.
    let beside_it = name.starts_with("discard")
        || matches!(name, "hide-inline" | "new-draft" | "popout" | "dock");
    if !beside_it && with_session(id, |s| s.discard_confirm).unwrap_or(false) {
        return;
    }
    match name {
        "merge-open" | "merge-source" | "merge-csv" | "merge-filter" | "merge-all"
        | "merge-toggle" | "merge-show" | "merge-field" | "merge-send" | "merge-status"
        | "merge-cancel" => {
            mail_merge::action(id, name, arg);
            return;
        }
        "templates" | "filter-templates" | "save-template" | "delete-template"
        | "insert-template" | "find-message" | "next-message" | "previous-message"
        | "attach-message" | "edit-quote" => {
            library::action(id, name, arg);
            return;
        }
        "next-spelling" => {
            let lookup = with_session(id, |s| {
                if s.is_frozen() {
                    return None;
                }
                s.active_spell = None;
                let pos = s.doc.selection.focus;
                let mut hits = s.misspellings.iter().filter(|m| {
                    s.doc
                        .blocks()
                        .get(m.block)
                        .and_then(|b| b.text.get(m.start..m.end))
                        == Some(m.word.as_str())
                });
                let Some(m) = hits
                    .clone()
                    .find(|m| (m.block, m.start) >= (pos.block, pos.offset))
                    .or_else(|| hits.next())
                else {
                    s.status = i18n::tr("No spelling suggestions.").into();
                    return None;
                };
                let caret = s.layout.caret_rect(DocPos::new(m.block, m.start));
                let hit = SpellHitRect {
                    block: m.block,
                    start: m.start,
                    end: m.end,
                    word: m.word.clone(),
                    x: caret.x,
                    y: caret.y,
                    w: 0.,
                    h: caret.height,
                };
                s.doc.set_selection(DocSelection {
                    anchor: DocPos::new(hit.block, hit.start),
                    focus: DocPos::new(hit.block, hit.end),
                });
                Some((hit, s.doc.revision(), s.spell_lang))
            })
            .flatten();
            refresh_session(id);
            request_spelling(id, lookup);
            return;
        }
        "key-change-cancel" => {
            with_session(id, |s| {
                s.key_change = None;
                s.status.clear();
            });
            refresh_session(id);
            return;
        }
        "key-change-trust" => {
            let pending = with_session(id, |s| s.key_change.take()).flatten();
            if let Some(pending) = pending {
                submit_send_action(id, pending.send_kind, Some(pending.accept_map));
            }
            return;
        }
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
            // A signature stays in its own window: it is not one of the drafts.
            if !with_session(id, |s| s.is_signature()).unwrap_or(true) {
                dock_session(id);
            }
            return;
        }
        "discard" => {
            let outcome = with_session(id, |s| {
                if s.is_frozen() {
                    s.status = i18n::tr("Wait for this message to finish sending.").to_owned();
                    return (true, true);
                }
                if s.attaching > 0 {
                    s.status = i18n::tr("Wait for the files to finish attaching.").to_owned();
                    return (true, true);
                }
                if s.would_lose_content() {
                    s.ask_about_changes();
                    (true, true)
                } else {
                    (false, false)
                }
            })
            .unwrap_or((false, false));
            if outcome.0 {
                close_lists(id);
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
            let blocked = with_session(id, |s| {
                if s.is_frozen() {
                    return true;
                }
                if s.attaching > 0 {
                    s.status = i18n::tr("Wait for the files to finish attaching.").to_owned();
                    return true;
                }
                false
            })
            .unwrap_or(false);
            if blocked {
                refresh_session(id);
            } else {
                remove_session(id);
                if !remove_left_copies() {
                    let notify = HOST.with(|h| {
                        h.borrow()
                            .as_ref()
                            .map(|host| host.cb.notify_status.clone())
                    });
                    if let Some(notify) = notify {
                        notify(i18n::tr("Bareed could not remove its copy of the changes you discarded, so they may come back in Drafts. It keeps trying while it is open."), false);
                    }
                }
            }
            return;
        }
        "discard-save" => {
            trigger_save(id, true);
            return;
        }
        "send-guard-cancel" => {
            with_session(id, |s| {
                s.send_guard_warnings.clear();
                s.send_guard_fingerprint = None;
            });
            tracing::info!(event = "send_guard.decision", action = "edit");
            refresh_session(id);
            return;
        }
        "send-guard-confirm" => {
            let kind = with_session(id, |s| {
                s.send_guard_approved = s.send_guard_fingerprint.take();
                s.send_guard_warnings.clear();
                s.send_guard_kind
            });
            tracing::info!(event = "send_guard.decision", action = "send_anyway");
            if let Some(kind) = kind {
                submit_send_action(id, kind, None);
            } else {
                refresh_session(id);
            }
            return;
        }
        "send" | "schedule" => {
            let kind = if name == "schedule" {
                PendingSend::Schedule
            } else {
                PendingSend::SendNow
            };
            let blocked = with_session(id, |s| {
                s.key_change.is_some() || !s.send_guard_warnings.is_empty()
            })
            .unwrap_or(false);
            if !blocked {
                submit_send_action(id, kind, None);
            }
            return;
        }
        "save" => {
            trigger_save(id, false);
            return;
        }
        "attach" => {
            let frozen = with_session(id, |s| s.is_frozen()).unwrap_or(true);
            if !frozen {
                pick_files_for_session(id);
            }
            return;
        }
        "insert-picture" => {
            let frozen = with_session(id, |s| s.is_frozen()).unwrap_or(true);
            if !frozen {
                pick_picture_for_session(id, false);
            }
            return;
        }
        "paste-picture" => {
            let frozen = with_session(id, |s| s.is_frozen()).unwrap_or(true);
            if !frozen {
                pick_picture_for_session(id, true);
            }
            return;
        }
        _ => {}
    }

    let mut need_spell = false;
    let mut spell_immediate = false;
    let mut cancel_ac = false;
    with_session(id, |s| {
        if s.is_frozen() {
            return;
        }
        s.active_spell = None;
        match name {
            "toggle-cc-bcc" => {
                s.toggle_cc_bcc();
                cancel_ac = true;
            }
            "toggle-schedule" => s.scheduling = !s.scheduling,
            // 0 takes the signature away; the others stand in the order of the list.
            "signature" => {
                let saved = s.signatures();
                let pick = arg.parse::<usize>().ok().filter(|n| *n <= saved.len());
                if let Some(n) = pick.filter(|_| !s.asks_to_replace_signature()) {
                    match s.put_signature(n.checked_sub(1).map(|i| &saved[i])) {
                        Ok(()) => s.unsigned = n == 0,
                        Err(why) => s.status = i18n::tr(why).to_owned(),
                    }
                    need_spell = true;
                }
            }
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
            "bold" => {
                s.doc.toggle_bold();
                s.mark_dirty();
            }
            "italic" => {
                s.doc.toggle_italic();
                s.mark_dirty();
            }
            "underline" => {
                s.doc.toggle_underline();
                s.mark_dirty();
            }
            "strike" => {
                s.doc.toggle_strikethrough();
                s.mark_dirty();
            }
            "code" => {
                s.doc.toggle_code();
                s.mark_dirty();
                need_spell = true;
            }
            "font" => {
                s.doc
                    .set_font_family((!arg.is_empty()).then(|| arg.to_owned()));
                s.mark_dirty();
            }
            "size" => {
                if let Ok(n) = arg.parse::<u16>() {
                    s.doc.set_font_size(Some(n));
                    s.mark_dirty();
                }
            }
            "grow-font" => {
                s.doc.step_font_size(1);
                s.mark_dirty();
            }
            "shrink-font" => {
                s.doc.step_font_size(-1);
                s.mark_dirty();
            }
            "color" => {
                s.doc.set_color(parse_hex(arg));
                s.mark_dirty();
            }
            "highlight" => {
                s.doc.set_highlight(parse_hex(arg));
                s.mark_dirty();
            }
            "bullets" => {
                s.doc.toggle_list(BlockKind::BulletItem);
                s.mark_dirty();
            }
            "numbers" => {
                s.doc.toggle_list(BlockKind::NumberedItem);
                s.mark_dirty();
            }
            "indent" => {
                s.doc.indent();
                s.mark_dirty();
            }
            "outdent" => {
                s.doc.outdent();
                s.mark_dirty();
            }
            "align-left" => {
                s.doc.set_align(TextAlign::Left);
                s.mark_dirty();
            }
            "align-center" => {
                s.doc.set_align(TextAlign::Center);
                s.mark_dirty();
            }
            "align-right" => {
                s.doc.set_align(TextAlign::Right);
                s.mark_dirty();
            }
            "align-justify" => {
                s.doc.set_align(TextAlign::Justify);
                s.mark_dirty();
            }
            "dir-ltr" => {
                s.doc.set_dir(BlockDir::Ltr);
                s.mark_dirty();
            }
            "dir-rtl" => {
                s.doc.set_dir(BlockDir::Rtl);
                s.mark_dirty();
            }
            "quote" => {
                let next = if s.doc.active_format().kind == BlockKind::Quote {
                    BlockKind::Paragraph
                } else {
                    BlockKind::Quote
                };
                s.doc.set_block_kind(next);
                s.mark_dirty();
            }
            "hr" => match s.doc.try_insert_horizontal_rule() {
                Ok(()) => s.mark_dirty(),
                Err(e) => s.status = i18n::tr(e).to_owned(),
            },
            "clear" => {
                s.doc.clear_formatting();
                s.mark_dirty();
            }
            "toggle-plain" => {
                let next = !s.doc.plain_text_mode;
                s.doc.set_plain_text_mode(next);
                if next {
                    // N7: tell the user clearly what will be left out on send while keeping
                    // inline pictures intact in the editable draft.
                    if !s.doc.pictures().is_empty() {
                        s.status = i18n::tr(
                            "Plain text mode: formatting and inline pictures will be left out when sending.",
                        )
                        .to_owned();
                    } else {
                        s.status =
                            i18n::tr("Plain text mode: formatting will be left out when sending.")
                                .to_owned();
                    }
                } else {
                    s.status.clear();
                }
                s.mark_dirty();
            }
            "toggle-link" => {
                s.link_open = !s.link_open;
                if s.link_open {
                    s.link_url = s.doc.active_format().link;
                }
            }
            "apply-link" => match s.doc.set_link(arg) {
                Ok(()) => {
                    s.link_open = false;
                    s.link_url.clear();
                    s.status.clear();
                    s.mark_dirty();
                    need_spell = true;
                }
                Err(e) => s.status = e.to_string(),
            },
            "remove-link" => {
                s.doc.remove_link();
                s.link_open = false;
                s.link_url.clear();
                s.mark_dirty();
            }
            "style" | "copy-format" | "apply-format" | "insert-table" | "table" | "grammar"
            | "grammar-ignore" | "check-access" | "review-fix" | "edit-alt" | "save-alt" => {
                let revision = s.doc.revision();
                s.review_action(name, arg);
                need_spell = revision != s.doc.revision();
            }
            "close-alt" => s.review.alt = None,
            "spell-lang" => {
                s.review.reset_proofing();
                s.spell_lang = SpellLang::from_key(arg);
                need_spell = true;
                spell_immediate = true;
            }
            "spell-ignore" => {
                let w = arg.to_owned();
                HOST.with(|h| {
                    if let Some(host) = h.borrow().as_ref() {
                        host.spell
                            .enqueue_command(move |engine| engine.ignore_word(&w));
                    }
                });
                need_spell = true;
                spell_immediate = true;
            }
            "spell-add" => {
                let w = arg.to_owned();
                let lang = s.spell_lang;
                HOST.with(|h| {
                    if let Some(host) = h.borrow().as_ref() {
                        host.spell
                            .enqueue_command(move |engine| engine.add_word(&w, lang));
                    }
                });
                need_spell = true;
                spell_immediate = true;
            }
            "spell-close" => {
                s.active_spell = None;
            }
            _ => {}
        }
    });
    if cancel_ac {
        cancel_suggestions(id);
    }
    refresh_session(id);
    if need_spell {
        if spell_immediate {
            dispatch_spell_check(id);
        } else {
            queue_spell_debounced(id);
        }
    }
}

fn handle_switch_account(id: u64, idx: usize) {
    let switched = with_session(id, |s| s.switch_account(idx)).unwrap_or(false);
    if switched {
        if let Some((account, request)) = with_session(id, |s| {
            let DraftIoState::Moving { target, .. } = &s.lifecycle.io else { return None };
            Some((s.account.clone(), json!({"op":"move-draft", "target":target,
                "id":s.draft_id, "revision":s.draft_base["revision"].as_u64().unwrap_or(0)})))
        }).flatten() {
            tracing::info!("Starting local draft transfer");
            refresh_session(id);
            run_job(id, account, request, vec![], false);
        }
        let cancel = HOST.with(|h| {
            h.borrow()
                .as_ref()
                .map(|host| host.cb.cancel_autocomplete.clone())
        });
        if let Some(cancel) = cancel {
            cancel(id);
        }
        refresh_session(id);
        request_visible_avatars_now(None);
    } else {
        // The reason, when there is one, is in the draft's status.
        refresh_session(id);
    }
}

fn handle_field_edited(id: u64, field: &str, value: &str) {
    let mut ac_query: Option<(String, i32, String)> = None;
    let mut cancel_ac = false;
    let mut refresh_avatars = false;

    with_session(id, |s| {
        if s.is_locked() {
            return;
        }
        // Its messages are being made for the sender chosen before.
        if s.merge.busy() && matches!(field, "deliveryFrom" | "delegate" | "delegateMode") {
            s.status =
                i18n::tr("Wait until the mail merge is in the Outbox, then try again.").into();
            return;
        }
        match field {
            "to" | "cc" | "bcc" => {
                let fi = match field {
                    "to" => 0,
                    "cc" => 1,
                    _ => 2,
                };
                if let Some((acct, q)) = s.apply_recipient_input(fi, value) {
                    ac_query = Some((acct, fi as i32, q));
                } else {
                    cancel_ac = true;
                }
                refresh_avatars = true;
            }
            "mention" if s.provider == "outlook" => {
                if let Err(error) = s.insert_mention(value) {
                    s.status = error.to_string();
                } else {
                    cancel_ac = true;
                    refresh_avatars = true;
                }
            }
            "voting" if s.provider == "outlook" && !s.draft_base["voteResponse"].is_string() => {
                if !s.draft_base.is_object() {
                    s.draft_base = json!({});
                }
                s.draft_base["voting"] = json!(value);
                s.mark_dirty();
                tracing::debug!("Edited Outlook voting choices");
            }
            "rightsPolicy" => {
                let Some(policy) = value
                    .parse::<usize>()
                    .ok()
                    .and_then(|i| crate::provider::rights::POLICIES.get(i))
                else {
                    return;
                };
                if !s.draft_base.is_object() {
                    s.draft_base = json!({});
                }
                if let Some(fields) = s.draft_base.as_object_mut() {
                    fields.remove("doNotForward");
                    fields.remove("microsoftProtection");
                    fields.remove("rightsPolicy");
                }
                if !policy.is_empty() {
                    s.draft_base["rightsPolicy"] = json!(policy);
                }
                s.mark_dirty();
                tracing::debug!("Message rights changed");
            }
            "sensitivityLabel" => {
                if !s.draft_base.is_object() {
                    s.draft_base = json!({});
                }
                let label = value.trim();
                if !label.is_empty() {
                    s.draft_base["sensitivityLabel"] = json!(label);
                } else if let Some(fields) = s.draft_base.as_object_mut() {
                    fields.remove("sensitivityLabel");
                }
                s.mark_dirty();
            }
            "mailProtection" | "messageReplyTo" | "deliveryFrom" | "messageImportance" | "messageSensitivity" | "isReadReceiptRequested" | "isDeliveryReceiptRequested" => {
                let index = value.parse::<usize>().unwrap_or_default();
                let selected = match field {
                    "deliveryFrom" => {
                        let Some(address) = s.accounts.iter().find(|a| a.id == s.account).and_then(|a| a.senders.get(index)) else {return};
                        json!(if index == 0 { "" } else { address.as_str() })
                    }
                    "mailProtection" => {
                        let Ok(i) = value.parse::<usize>() else {return};
                        let Some(mode) = crate::provider::protection::OPTIONS.get(i) else {return};
                        json!(mode)
                    }
                    "messageImportance" => json!(["normal","high","low"].get(index)),
                    "messageSensitivity" => json!(["Normal","Personal","Private","Company-Confidential"].get(index)),
                    "messageReplyTo" => json!(value),
                    _ => json!(index == 1),
                };
                if !s.draft_base.is_object() {s.draft_base=json!({});}
                s.draft_base[field] = selected;
                if field == "mailProtection" {
                    s.note_protection();
                }
                s.mark_dirty();
                tracing::debug!("Message delivery option changed");
            }
            "delegate" => s.choose_sender(value),
            "delegateMode" => s.choose_mode(value),
            "subject" => {
                s.subject = value.to_owned();
                s.mark_dirty();
                if s.recipients.autocomplete_field >= 0 {
                    s.recipients.clear_autocomplete();
                    s.pending_ac_gen = None;
                    s.chips_rev = s.chips_rev.wrapping_add(1);
                    cancel_ac = true;
                }
            }
            "link-url" => {
                s.link_url = value.to_owned();
            }
            "schedule-preset" => {
                s.schedule_preset = value.to_owned();
            }
            "schedule-custom" => {
                s.schedule_custom = value.to_owned();
                s.schedule_preset = "Custom".to_owned();
            }
            _ => {}
        }
    });

    if let Some((acct, fi, q)) = ac_query {
        let submit = HOST.with(|h| {
            h.borrow()
                .as_ref()
                .map(|host| host.cb.submit_autocomplete.clone())
        });
        if let Some(submit) = submit {
            if let Some(gen) = submit(id, acct, fi, q) {
                with_session(id, |s| s.pending_ac_gen = Some(gen));
            }
        }
    } else if cancel_ac {
        let cancel = HOST.with(|h| {
            h.borrow()
                .as_ref()
                .map(|host| host.cb.cancel_autocomplete.clone())
        });
        if let Some(cancel) = cancel {
            cancel(id);
        }
    }

    refresh_session(id);
    if refresh_avatars {
        request_visible_avatars_now(None);
    }
}

fn cancel_suggestions(id: u64) {
    let cancel = HOST.with(|h| {
        h.borrow()
            .as_ref()
            .map(|host| host.cb.cancel_autocomplete.clone())
    });
    if let Some(cancel) = cancel {
        cancel(id);
    }
}

/// Draft `id` goes out of sight while one of its recipient fields may have the focus. The
/// caller refreshes.
fn leave_recipient_field(id: u64) {
    if with_session(id, DraftSession::leave_recipient_field).unwrap_or(false) {
        cancel_suggestions(id);
    }
}

/// Puts draft `id` in the inline pane.
fn activate_inline(id: u64) {
    if let Some(before) = ACTIVE_INLINE
        .with(|a| a.replace(Some(id)))
        .filter(|before| *before != id)
    {
        if let Some(ui) = main_ui() {
            with_session(before, |s| s.last_inline_field = ui.get_compose_last_field());
        }
        leave_recipient_field(before);
    }
    INLINE_VISIBLE.with(|v| v.set(true));
}

fn handle_recipient_focus(id: u64, field_idx: i32, focused: bool) {
    let mut dismiss = false;
    with_session(id, |s| {
        if focused {
            // The field that had it may only say so afterwards.
            if s.recipients.focused_field != field_idx {
                dismiss = s.leave_recipient_field();
            }
            s.recipients.focused_field = field_idx;
        } else if s.recipients.focused_field == field_idx {
            dismiss = s.leave_recipient_field();
        }
    });
    if dismiss {
        cancel_suggestions(id);
        refresh_session(id);
        request_visible_avatars_now(None);
    }
}

fn handle_remove_recipient(id: u64, field_idx: usize, address: &str) {
    let removed = with_session(id, |s| {
        if s.is_locked() || field_idx >= 3 {
            return false;
        }
        // R1: match valid chips by normalized address and invalid chips verbatim as two
        // strictly separate identity classes so removing an invalid chip never drops a valid one.
        let target_id = recipient_identity(address);
        let before_len = s.committed_recipients[field_idx].len();
        s.committed_recipients[field_idx].retain(|entry| recipient_identity(entry) != target_id);
        if s.committed_recipients[field_idx].len() == before_len {
            let combined = s.combined_recipient(field_idx);
            let next = s.recipients.remove_recipient(field_idx, &combined, address);
            let (c, i) = split_committed_and_input(&next);
            s.committed_recipients[field_idx] = c;
            s.recipient_inputs[field_idx] = i;
        } else {
            let combined = s.combined_recipient(field_idx);
            s.recipients.note_recipient_edited(field_idx, &combined);
            s.recipients.clear_autocomplete();
        }
        s.pending_ac_gen = None;
        s.chips_rev = s.chips_rev.wrapping_add(1);
        s.mark_dirty();
        true
    })
    .unwrap_or(false);
    if removed {
        let cancel = HOST.with(|h| {
            h.borrow()
                .as_ref()
                .map(|host| host.cb.cancel_autocomplete.clone())
        });
        if let Some(cancel) = cancel {
            cancel(id);
        }
        refresh_session(id);
        request_visible_avatars_now(None);
    }
}

fn handle_pick_autocomplete(id: u64, field_idx: usize, address: &str) {
    let picked = with_session(id, |s| {
        if s.is_locked() || field_idx >= 3 {
            return false;
        }
        // The suggestions are for the text being typed, never for a finished recipient.
        let typed = trailing_autocomplete_query(&s.recipient_inputs[field_idx]).unwrap_or_default();
        if !s.recipients.autocomplete_stale
            && !s.recipients.autocomplete_query.is_empty()
            && typed.to_lowercase() != s.recipients.autocomplete_query.to_lowercase()
        {
            s.close_suggestions();
            return false;
        }
        let combined = s.combined_recipient(field_idx);
        let peers: Vec<_> = (0..3)
            .filter(|i| *i != field_idx)
            .map(|i| s.combined_recipient(i))
            .collect();
        let Some(next) = s
            .recipients
            .pick_autocomplete(field_idx, &combined, address, &peers)
        else {
            return false;
        };
        let (c, i) = split_committed_and_input(&next);
        s.committed_recipients[field_idx] = c;
        s.recipient_inputs[field_idx] = i;
        s.pending_ac_gen = None;
        s.chips_rev = s.chips_rev.wrapping_add(1);
        s.mark_dirty();
        true
    })
    .unwrap_or(false);
    if picked {
        let cancel = HOST.with(|h| {
            h.borrow()
                .as_ref()
                .map(|host| host.cb.cancel_autocomplete.clone())
        });
        if let Some(cancel) = cancel {
            cancel(id);
        }
    }
    refresh_session(id);
    if picked {
        request_visible_avatars_now(None);
    }
}

fn handle_dismiss_autocomplete(id: u64) {
    with_session(id, |s| {
        s.recipients.clear_autocomplete();
        s.pending_ac_gen = None;
        s.chips_rev = s.chips_rev.wrapping_add(1);
    });
    let cancel = HOST.with(|h| {
        h.borrow()
            .as_ref()
            .map(|host| host.cb.cancel_autocomplete.clone())
    });
    if let Some(cancel) = cancel {
        cancel(id);
    }
    refresh_session(id);
}

/// Resolves typed tokens in recipient field `field_idx` (`0=To, 1=Cc, 2=Bcc`) via
/// [`crate::send_guard::check_names`].
/// - Unambiguous matches & valid addresses commit immediately as recipient chips.
/// - Ambiguous tokens open the disambiguation picker right below the field.
/// - Unresolved tokens remain in the input box and show a localized error banner.
pub(crate) fn handle_check_names(id: u64, field_idx: usize) -> bool {
    if field_idx >= 3 {
        return false;
    }
    let Some((account, raw)) = with_session(id, |s| {
        if s.is_locked() {
            return None;
        }
        Some((s.account.clone(), s.recipient_inputs[field_idx].clone()))
    })
    .flatten() else {
        return false;
    };
    if raw.trim().is_empty() {
        return false;
    }
    let lookup = HOST.with(|h| {
        h.borrow()
            .as_ref()
            .map(|host| host.cb.check_names.clone())
    });
    let Some(lookup) = lookup else {
        return false;
    };
    let result = crate::send_guard::check_names(&raw, |token| lookup(&account, token));
    let mut changed = false;
    with_session(id, |s| {
        let mut remaining: Vec<String> = Vec::new();
        let mut first_ambiguous: Option<(String, Vec<crate::send_guard::NameCandidate>)> = None;
        let mut first_unresolved: Option<String> = None;

        for item in result.items {
            match item {
                crate::send_guard::TokenResolution::ValidAddress(addr) => {
                    let key = recipient_identity(&addr);
                    if !s.committed_recipients[field_idx]
                        .iter()
                        .any(|e| recipient_identity(e) == key)
                    {
                        s.committed_recipients[field_idx].push(addr);
                    }
                    changed = true;
                }
                crate::send_guard::TokenResolution::Resolved(cand) => {
                    let formatted = if cand.display_name.trim().is_empty() {
                        cand.email.clone()
                    } else {
                        format!("{} <{}>", cand.display_name.trim(), cand.email.trim())
                    };
                    let key = recipient_identity(&formatted);
                    if !s.committed_recipients[field_idx]
                        .iter()
                        .any(|e| recipient_identity(e) == key)
                    {
                        s.committed_recipients[field_idx].push(formatted);
                    }
                    changed = true;
                }
                crate::send_guard::TokenResolution::Ambiguous { token, candidates } => {
                    if first_ambiguous.is_none() {
                        first_ambiguous = Some((token.clone(), candidates));
                    }
                    remaining.push(token);
                }
                crate::send_guard::TokenResolution::Unresolved(token) => {
                    if first_unresolved.is_none() {
                        first_unresolved = Some(token.clone());
                    }
                    remaining.push(token);
                }
            }
        }

        s.recipient_inputs[field_idx] = remaining.join(", ");
        s.pending_ac_gen = None;
        if let Some((token, candidates)) = first_ambiguous {
            s.recipients.autocomplete_field = field_idx as i32;
            s.recipients.autocomplete_query = token;
            s.recipients.autocomplete_stale = false;
            s.recipients.autocomplete_candidates = candidates
                .into_iter()
                .map(|c| (c.display_name, c.email, true))
                .collect();
            s.recipients.autocomplete_index = 0;
            s.status.clear();
        } else {
            s.recipients.clear_autocomplete();
            if let Some(token) = first_unresolved {
                s.status = crate::i18n::tr1("Could not resolve recipient: {}", &token);
            } else {
                s.status.clear();
            }
        }
        s.chips_rev = s.chips_rev.wrapping_add(1);
        if changed {
            s.mark_dirty();
        }
    });
    refresh_session(id);
    if changed {
        request_visible_avatars_now(None);
    }
    true
}

fn handle_hover_autocomplete(id: u64, idx: i32) {
    let changed = with_session(id, |s| {
        // The list can open under a resting pointer: that alone never puts a suggestion in
        // line to replace a complete address.
        let typed = usize::try_from(s.recipients.autocomplete_field)
            .ok()
            .and_then(|fi| s.recipient_inputs.get(fi));
        if !s.recipients.autocomplete_stale
            && !typed.is_some_and(|t| is_valid_recipient_entry(t))
            && idx >= 0
            && (idx as usize) < s.recipients.autocomplete_candidates.len()
        {
            s.recipients.autocomplete_index = idx;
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

/// Handles keyboard navigation inside `To` / `Cc` / `Bcc`:
/// - `DownArrow` / `UpArrow`: cycle open suggestions (when not stale)
/// - `Enter` / `Tab`: accept highlighted suggestion (when open and not stale),
///   or commit a typed valid address as a chip (`Tab` returns `false` when closed so focus advances)
/// - `Escape`: dismiss open suggestions without closing compose
/// - `Backspace`: when the input box is empty, remove the last committed chip
fn handle_recipient_key(
    id: u64,
    field_idx: usize,
    text: &str,
    ctrl: bool,
    shift: bool,
    alt: bool,
) -> bool {
    // Enter, Tab and the rest mean recipients only while that field has the focus.
    if field_idx >= 3
        || alt
        || with_session(id, |s| s.recipients.focused_field) != Some(field_idx as i32)
    {
        return false;
    }
    let is_key = |k: Key| text.chars().eq(std::iter::once(char::from(k)));

    // Ctrl+K (or Cmd+K on macOS) in a recipient field runs Check Names.
    if ctrl && !shift && !alt && text.eq_ignore_ascii_case("k") {
        return handle_check_names(id, field_idx);
    }

    if is_key(Key::Escape) {
        let open = with_session(id, |s| {
            s.recipients.autocomplete_field == field_idx as i32
                && !s.recipients.autocomplete_candidates.is_empty()
        })
        .unwrap_or(false);
        if open {
            handle_dismiss_autocomplete(id);
            return true;
        }
        return false;
    }

    if is_key(Key::DownArrow) && !ctrl {
        let moved = with_session(id, |s| {
            s.recipients.autocomplete_field == field_idx as i32 && s.recipients.move_highlight(1)
        })
        .unwrap_or(false);
        if moved {
            refresh_session(id);
            return true;
        }
        return false;
    }

    if is_key(Key::UpArrow) && !ctrl {
        let moved = with_session(id, |s| {
            s.recipients.autocomplete_field == field_idx as i32 && s.recipients.move_highlight(-1)
        })
        .unwrap_or(false);
        if moved {
            refresh_session(id);
            return true;
        }
        return false;
    }

    if is_key(Key::Return) && !ctrl {
        let action = with_session(id, |s| {
            if s.is_locked() {
                return (None, false, false);
            }
            if s.recipients.autocomplete_field == field_idx as i32
                && !s.recipients.autocomplete_candidates.is_empty()
            {
                if let Some(addr) = s.recipients.highlighted_address() {
                    return (Some(addr), false, true);
                }
                // Never pick a stale suggestion; a complete address goes in as typed.
                if !is_valid_recipient_entry(&s.recipient_inputs[field_idx]) {
                    return (None, false, false);
                }
            }
            let committed = s.commit_recipient_input(field_idx);
            (None, committed, committed)
        })
        .unwrap_or((None, false, false));

        if let Some(addr) = action.0 {
            handle_pick_autocomplete(id, field_idx, &addr);
            return true;
        }
        if action.1 {
            refresh_session(id);
            request_visible_avatars_now(None);
        }
        return action.2;
    }

    if is_key(Key::Tab) && !ctrl && !shift {
        let action = with_session(id, |s| {
            if s.is_locked() {
                return (None, false);
            }
            if s.recipients.autocomplete_field == field_idx as i32
                && !s.recipients.autocomplete_candidates.is_empty()
            {
                if let Some(addr) = s.recipients.highlighted_address() {
                    return (Some(addr), false);
                }
                if !is_valid_recipient_entry(&s.recipient_inputs[field_idx]) {
                    return (None, false);
                }
            }
            // Commit any complete typed email, then let Tab move focus naturally.
            let committed = s.commit_recipient_input(field_idx);
            (None, committed)
        })
        .unwrap_or((None, false));

        if let Some(addr) = action.0 {
            handle_pick_autocomplete(id, field_idx, &addr);
            return true;
        }
        if action.1 {
            refresh_session(id);
            request_visible_avatars_now(None);
        }
        return false;
    }

    if is_key(Key::Backspace) && !ctrl && !shift {
        let removed = with_session(id, |s| {
            if s.is_locked()
                || !s.recipient_inputs[field_idx].is_empty()
                || s.committed_recipients[field_idx].is_empty()
            {
                return false;
            }
            s.committed_recipients[field_idx].pop();
            let combined = s.combined_recipient(field_idx);
            s.recipients.note_recipient_edited(field_idx, &combined);
            s.recipients.clear_autocomplete();
            s.pending_ac_gen = None;
            s.chips_rev = s.chips_rev.wrapping_add(1);
            s.mark_dirty();
            true
        })
        .unwrap_or(false);
        if removed {
            let cancel = HOST.with(|h| {
                h.borrow()
                    .as_ref()
                    .map(|host| host.cb.cancel_autocomplete.clone())
            });
            if let Some(cancel) = cancel {
                cancel(id);
            }
            refresh_session(id);
            request_visible_avatars_now(None);
            return true;
        }
    }

    false
}

fn handle_key_pressed(id: u64, text: &str, ctrl: bool, shift: bool, alt: bool) -> bool {
    if with_session(id, |s| s.discard_confirm).unwrap_or(false) {
        return true;
    }
    let frozen = with_session(id, |s| s.is_frozen()).unwrap_or(true);
    let mac = cfg!(target_os = "macos");

    // Check compose formatting / send / save shortcuts first.
    if let Some(cmd) = compose_command(
        Press {
            text,
            ctrl,
            shift,
            alt,
        },
        mac,
    ) {
        if frozen {
            return true;
        }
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
                if !frozen {
                    copy_to_clipboard(id, true);
                }
                return true;
            }
            ("v" | "ر", false) => {
                if !frozen {
                    paste_from_clipboard(id, false);
                }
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
        // Let focus reach the suggestion buttons even inside a list.
        if is_key(Key::Tab) && s.active_spell.is_some() {
            return false;
        }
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
        if (is_key(Key::PageUp) || is_key(Key::PageDown)) && !ctrl && !alt {
            // A line of the page before stays in view.
            let page = (s.viewport_h - 40.0).max(40.0);
            s.layout
                .move_page(&mut s.doc, is_key(Key::PageDown), page, shift);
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
        if is_key(Key::Tab) && !ctrl && !alt && s.doc.in_table() && !s.is_frozen() {
            let revision = s.doc.revision();
            if let Err(e) = s.doc.go_to_cell(shift) {
                s.status = i18n::tr(e).to_owned();
            }
            // Tab in the last cell adds a row.
            if revision != s.doc.revision() {
                s.mark_dirty();
                edited = true;
            }
            return true;
        }
        if is_key(Key::Tab) && !ctrl && !alt {
            // Only intercept Tab / Shift+Tab inside lists to indent/outdent;
            // in ordinary paragraphs reject so keyboard focus traverses cleanly!
            let in_list = matches!(
                s.doc.active_format().kind,
                BlockKind::BulletItem | BlockKind::NumberedItem
            );
            if in_list && !s.is_frozen() {
                if shift {
                    s.doc.outdent();
                } else {
                    s.doc.indent();
                }
                s.mark_dirty();
                edited = true;
                return true;
            }
            return false;
        }
        if s.is_frozen() {
            return false;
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
            let had_sel = !s.doc.selection.is_collapsed();
            match s.doc.try_insert_newline() {
                Ok(()) => {
                    if had_sel {
                        s.sync_inline_pictures();
                    }
                    s.mark_dirty();
                    edited = true;
                }
                Err(e) => {
                    s.status = i18n::tr(e).to_owned();
                }
            }
            return true;
        }
        // Printable character input
        if !ctrl && !alt && !text.is_empty() && !text.chars().all(char::is_control) {
            // Skip Slint private-use key codes (U+F700..U+F8FF).
            if text.chars().any(|c| ('\u{F700}'..='\u{F8FF}').contains(&c)) {
                return false;
            }
            let had_sel = !s.doc.selection.is_collapsed();
            match s.doc.try_insert_text(text) {
                Ok(()) => {
                    if had_sel {
                        s.sync_inline_pictures();
                    }
                    s.mark_dirty();
                    edited = true;
                }
                Err(e) => {
                    s.status = e.to_string();
                }
            }
            return true;
        }
        false
    })
    .unwrap_or(false);

    if handled {
        refresh_session(id);
        if edited {
            queue_spell_debounced(id);
        }
    }
    handled
}

fn handle_pointer_down(id: u64, x: f32, y: f32, shift: bool, clicks: i32) {
    let mut spell_lookup: Option<(SpellHitRect, u64, SpellLang)> = None;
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

        // If user clicked directly on a misspelled word, fetch offline suggestions
        // tagged with the exact document revision so stale callbacks can never apply.
        if !shift && !s.is_frozen() {
            if let Some(hit) = s
                .spell_rects
                .iter()
                .find(|r| x >= r.x && x <= r.x + r.w && y >= r.y && y <= r.y + r.h)
                .cloned()
            {
                spell_lookup = Some((hit, s.doc.revision(), s.spell_lang));
            }
        }
    });
    refresh_session(id);

    request_spelling(id, spell_lookup);
}

fn request_spelling(id: u64, spell_lookup: Option<(SpellHitRect, u64, SpellLang)>) {
    if let Some((hit, expected_rev, lang)) = spell_lookup {
        let word = hit.word.clone();
        HOST.with(|h| {
            if let Some(host) = h.borrow().as_ref() {
                host.spell.enqueue_command(move |engine| {
                    let suggestions = engine.suggest(&word, lang, 6);
                    let _ = slint::invoke_from_event_loop(move || {
                        let shown = with_session(id, |s| {
                            if s.is_frozen() || s.doc.revision() != expected_rev {
                                return false;
                            }
                            let current_word = s
                                .doc
                                .blocks()
                                .get(hit.block)
                                .and_then(|b| b.text.get(hit.start..hit.end));
                            if current_word != Some(hit.word.as_str()) {
                                return false;
                            }
                            s.status = i18n::tr_fmt(
                                "Spelling: {}",
                                &[&format!("\u{2068}{}\u{2069}", hit.word)],
                            );
                            s.active_spell = Some((hit, expected_rev, suggestions));
                            true
                        })
                        .unwrap_or(false);
                        if shown {
                            refresh_session(id);
                        }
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
    let changed = with_session(id, |s| s.ensure_layout(width)).unwrap_or(false);
    if changed {
        refresh_session(id);
    }
}

fn handle_viewport_scrolled(id: u64, scroll_y: f32, viewport_h: f32) {
    let changed = with_session(id, |s| {
        let sy = scroll_y.max(0.0);
        let vh = viewport_h.max(120.0);
        if (s.scroll_y - sy).abs() > 16.0 || (s.viewport_h - vh).abs() > 16.0 {
            s.scroll_y = sy;
            s.viewport_h = vh;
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
            let _ = ui
                .window()
                .with_winit_window(|ww| ww.set_ime_allowed(focused));
        }
    });
    refresh_session(id);
}

fn handle_remove_file(id: u64, file_id: &str) {
    let changed = with_session(id, |s| {
        if s.is_locked() {
            return false;
        }
        if let Some(pos) = s.files.iter().position(|f| f.id == file_id) {
            let removed = s.files.remove(pos);
            if removed.kind == AttachmentKind::InlineBody
                || removed.preview.is_some()
                || s.doc.pictures().contains(&removed.id)
            {
                s.vault_seq += 1;
                s.picture_vault
                    .insert(removed.id.clone(), (s.vault_seq, removed));
            }
        }
        s.doc.remove_picture(file_id);
        s.prune_picture_vault();
        s.bytes = s.files.iter().map(|f| f.size).sum();
        s.files_rev = s.files_rev.wrapping_add(1);
        s.mark_dirty();
        true
    })
    .unwrap_or(false);
    if changed {
        refresh_session(id);
    }
}

fn handle_apply_spell(id: u64, suggestion: &str) {
    let outcome = with_session(id, |s| {
        if s.is_locked() {
            return (false, false);
        }
        let Some((hit, expected_rev, _)) = s.active_spell.take() else {
            return (false, false);
        };
        if s.doc.revision() != expected_rev {
            return (false, true);
        }
        let current_word = s
            .doc
            .blocks()
            .get(hit.block)
            .and_then(|b| b.text.get(hit.start..hit.end));
        if current_word != Some(hit.word.as_str()) {
            return (false, true);
        }
        match s
            .doc
            .try_replace_range_in_block(hit.block, hit.start, hit.end, suggestion)
        {
            Ok(true) => {
                s.mark_dirty();
                (true, true)
            }
            Ok(false) => (false, true),
            Err(msg) => {
                // T5: tell the user plainly when a spelling correction is refused by size limits.
                s.status = i18n::tr(msg).to_owned();
                (false, true)
            }
        }
    })
    .unwrap_or((false, false));
    if outcome.1 {
        refresh_session(id);
    }
    if outcome.0 {
        queue_spell_debounced(id);
    }
}

fn copy_to_clipboard(id: u64, is_cut: bool) {
    let token = format!("bareed-clip-{}-{}", std::process::id(), next_id());
    let entry = with_session(id, |s| {
        let payload = if is_cut {
            let p = s.doc.cut();
            if !p.is_empty() {
                s.sync_inline_pictures();
                s.mark_dirty();
            }
            p
        } else {
            s.doc.copy()
        };
        let mut pics = HashMap::new();
        for pid in payload.picture_ids() {
            if let Some(f) = s
                .files
                .iter()
                .find(|f| f.id == pid)
                .or_else(|| s.picture_vault.get(&pid).map(|(_, f)| f))
            {
                pics.insert(pid, f.clone());
            }
        }
        RichClipboardEntry {
            account: s.account.clone(),
            token: token.clone(),
            payload,
            pictures: pics,
        }
    })
    .unwrap_or_default();
    if entry.payload.is_empty() {
        return;
    }
    let plain = entry.payload.plain.clone();
    let marked_html = format!("<!--bareed-clip:{}-->{}", entry.token, entry.payload.html);
    RICH_CLIPBOARD.with(|c| *c.borrow_mut() = Some(entry));
    CLIPBOARD_PORT.with(|port| port.borrow().write_html_and_text(&marked_html, &plain));
    if is_cut {
        refresh_session(id);
        queue_spell_debounced(id);
    }
}

/// Atomically pastes plain text into session `id`, reporting a clear status if
/// the replacement exceeds the document limit (N10).
pub(crate) fn paste_plain_text_into_session(id: u64, text: &str) -> bool {
    let ok = with_session(id, |s| {
        if s.is_locked() {
            return false;
        }
        match s.doc.try_paste_plain(text) {
            Ok(()) => {
                s.sync_inline_pictures();
                s.mark_dirty();
                true
            }
            Err(_) => {
                s.status = i18n::tr("Paste is too large for this message.").to_owned();
                false
            }
        }
    })
    .unwrap_or(false);
    refresh_session(id);
    if ok {
        queue_spell_debounced(id);
    }
    ok
}

/// Pastes `entry` (rich blocks + any inline picture bytes) into session `id`,
/// remapping picture IDs to fresh unique attachment IDs so cross-draft paste
/// owns independent bytes and respects `MAX_FILES` / `SEND_LIMIT`, and checking
/// document size atomically before staging any pictures (N10).
pub(crate) fn paste_rich_entry_into_session(id: u64, entry: &RichClipboardEntry) -> bool {
    with_session(id, |s| {
        if s.is_locked() {
            return false;
        }
        if s.doc.plain_text_mode || entry.payload.blocks.is_empty() {
            return match s.doc.try_paste_plain(&entry.payload.plain) {
                Ok(()) => {
                    s.sync_inline_pictures();
                    s.mark_dirty();
                    true
                }
                Err(_) => {
                    s.status = i18n::tr("Paste is too large for this message.").to_owned();
                    false
                }
            };
        }
        // Pre-check document size atomically before allocating/staging any picture attachments.
        if !s.doc.can_replace_selection_with(
            entry.payload.blocks.iter().map(|b| b.text.len()).sum(),
            entry.payload.blocks.len(),
        ) {
            s.status = i18n::tr("Paste is too large for this message.").to_owned();
            return false;
        }
        let mut staged_files = Vec::new();
        let mut projected_bytes = s.bytes;
        let mut projected_count = s.files.len();
        let remapped = match entry.payload.try_with_remapped_pictures(|old_id| {
            let src = entry
                .pictures
                .get(old_id)
                .or_else(|| s.files.iter().find(|f| f.id == old_id))
                .or_else(|| s.picture_vault.get(old_id).map(|(_, f)| f))
                .ok_or("Paste is too large for this message.")?;
            let raw = src
                .raw_bytes
                .clone()
                .or_else(|| src.picked.as_ref().map(|p| Arc::new(p.bytes.clone())))
                .ok_or("Paste is too large for this message.")?;
            let size = raw.len() as u64;
            if projected_count >= attachments::MAX_FILES
                || projected_bytes + size > attachments::SEND_LIMIT
            {
                return Err("Paste is too large for this message.");
            }
            let picked = attachments::stage(&src.name, (*raw).clone());
            let new_id = picked.id.clone();
            let new_file = SessionFile {
                id: new_id.clone(),
                name: src.name.clone(),
                size,
                kind: AttachmentKind::InlineBody,
                picked: Some(picked),
                raw_bytes: Some(raw),
                preview: src.preview.clone(),
            };
            projected_bytes += size;
            projected_count += 1;
            staged_files.push(new_file);
            Ok(new_id)
        }) {
            Ok(r) => r,
            Err(msg) => {
                // Q4: All-or-nothing when any pasted picture exceeds attachment limits
                // (leave document, selection, and files completely untouched).
                s.status = i18n::tr(msg).to_owned();
                return false;
            }
        };
        match s.doc.try_paste_rich(&remapped) {
            Ok(()) => {
                for nf in staged_files {
                    if let Some((_, w, h)) = &nf.preview {
                        s.picture_sizes.insert(nf.id.clone(), (*w, *h));
                    }
                    s.bytes += nf.size;
                    s.vault_seq += 1;
                    s.picture_vault
                        .insert(nf.id.clone(), (s.vault_seq, nf.clone()));
                    s.files.push(nf);
                }
                s.files_rev = s.files_rev.wrapping_add(1);
                s.sync_inline_pictures();
                s.mark_dirty();
                true
            }
            Err(_) => {
                s.status = i18n::tr("Paste is too large for this message.").to_owned();
                false
            }
        }
    })
    .unwrap_or(false)
}

fn paste_from_clipboard(id: u64, plain_only: bool) {
    let (sys_html, sys_text) = CLIPBOARD_PORT.with(|port| {
        let p = port.borrow();
        (p.read_html(), p.read_text())
    });

    if !plain_only {
        // N5: use the internal rich clipboard cache ONLY when our exact per-copy
        // HTML token is still on the system clipboard and the plain text matches.
        // If the clipboard changed hands, drop the cache immediately.
        let matched_internal = RICH_CLIPBOARD.with(|c| {
            let guard = c.borrow();
            let Some(entry) = guard.as_ref() else {
                return None;
            };
            let marker = format!("<!--bareed-clip:{}-->", entry.token);
            let token_live = sys_html.as_deref().is_some_and(|h| h.contains(&marker));
            let text_live = sys_text.as_deref() == Some(entry.payload.plain.as_str());
            if token_live && text_live {
                Some(entry.clone())
            } else {
                None
            }
        });
        if let Some(rich) = matched_internal {
            let pasted = paste_rich_entry_into_session(id, &rich);
            refresh_session(id);
            if pasted {
                queue_spell_debounced(id);
            }
            return;
        }
        // Clipboard changed hands (or no longer holds our marker): drop cache.
        RICH_CLIPBOARD.with(|c| *c.borrow_mut() = None);

        // N11: paste sanitized HTML from external apps (Word, Outlook, browsers).
        if let Some(html) = sys_html.as_deref().filter(|h| !h.trim().is_empty()) {
            let outcome = with_session(id, |s| {
                if s.is_locked() {
                    return Some(Ok(false));
                }
                let res = s.doc.try_paste_external_html(html);
                match &res {
                    Ok(true) => {
                        s.sync_inline_pictures();
                        s.mark_dirty();
                    }
                    Err(_) => {
                        s.status = i18n::tr("Paste is too large for this message.").to_owned();
                    }
                    Ok(false) => {}
                }
                Some(res)
            })
            .flatten();
            match outcome {
                Some(Ok(true)) => {
                    refresh_session(id);
                    queue_spell_debounced(id);
                    return;
                }
                Some(Err(_)) => {
                    refresh_session(id);
                    return;
                }
                _ => {}
            }
        }
    }

    if let Some(text) = sys_text {
        paste_plain_text_into_session(id, &text);
    } else if !plain_only {
        // No text/HTML on clipboard: check if clipboard holds a picture!
        pick_picture_for_session(id, true);
    }
}

fn handle_dropped_file(id: u64, path: PathBuf) {
    let Some((in_body, plain_text, used, count)) = with_session(id, |s| {
        // Nothing changes behind the question about unsaved changes.
        if s.is_locked() {
            return None;
        }
        s.attaching += 1;
        s.own_work += 1;
        Some((
            s.pointer_in_body,
            s.doc.plain_text_mode,
            s.bytes,
            s.files.len(),
        ))
    })
    .flatten() else {
        return;
    };
    let kind = classify_drop(&path, in_body, plain_text);
    std::thread::spawn(move || match kind {
        DropKind::InlinePicture => {
            let res = pictures::guard_insert(|| pictures::insert(Some(path.clone())).map(Some));
            let decoded = res
                .as_ref()
                .ok()
                .and_then(|o| o.as_ref())
                .and_then(|f| decode_rgba_off_thread(&f.bytes));
            let _ = slint::invoke_from_event_loop(move || {
                finish_picture_insert_decoded(id, res, decoded);
            });
        }
        DropKind::Attachment => {
            mail_tools::attach(id, vec![path], used, count);
        }
    });
}

fn pick_files_for_session(id: u64) {
    let Some((used, count, dialog, picking)) = with_session(id, |s| {
        if s.is_locked() {
            return None;
        }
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
        s.own_work += 1;
        Some((s.bytes, s.files.len(), d.pick_files(), Picking::begin(s)))
    })
    .flatten() else {
        return;
    };
    std::thread::spawn(move || {
        let picked = attachments::block_on(dialog).unwrap_or_default();
        drop(picking);
        let paths: Vec<PathBuf> = picked.iter().map(|f| f.path().to_owned()).collect();
        mail_tools::attach(id, paths, used, count);
    });
}

fn pick_picture_for_session(id: u64, paste: bool) {
    let Some(dialog) = with_session(id, |s| {
        if s.is_locked() {
            return None;
        }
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
        s.own_work += 1;
        Some(dialog.map(|dialog| (dialog, Picking::begin(s))))
    })
    .flatten() else {
        return;
    };
    std::thread::spawn(move || {
        let res = pictures::guard_insert(|| match dialog {
            None => pictures::insert(None).map(Some),
            Some((dialog, picking)) => {
                let file = attachments::block_on(dialog);
                drop(picking);
                file.map(|file| pictures::insert(Some(file.path().to_owned())))
                    .transpose()
            }
        });
        let decoded = res
            .as_ref()
            .ok()
            .and_then(|o| o.as_ref())
            .and_then(|f| decode_rgba_off_thread(&f.bytes));
        let _ = slint::invoke_from_event_loop(move || {
            finish_picture_insert_decoded(id, res, decoded);
        });
    });
}

/// The way back to the main window that waited for the files.
fn dock_after_attach(id: u64) {
    let docks = with_session(id, |s| {
        let docks = s.attaching == 0 && s.pending_dock_after_attach;
        if docks {
            s.pending_dock_after_attach = false;
            // Said while it waited, unless something else was said since.
            if s.status == i18n::tr("Wait for the files to finish attaching.") {
                s.status.clear();
            }
        }
        docks
    });
    if docks == Some(true) {
        dock_session(id);
    }
}

fn finish_files_attach(id: u64, files: Vec<Arc<Picked>>, mut problems: Vec<String>) {
    let mut resume_close = false;
    let mut resume_send: Option<PendingSend> = None;
    with_session(id, |s| {
        s.attaching = s.attaching.saturating_sub(1);
        let can_attach = !s.lifecycle.is_frozen() && s.key_change.is_none();
        if can_attach {
            let mut refused = 0usize;
            for f in files {
                if s.is_signature() {
                    problems.push(
                        i18n::tr("A signature can hold pictures, but no other files.").to_owned(),
                    );
                    break;
                }
                let size = f.bytes.len() as u64;
                if s.files.len() >= attachments::MAX_FILES {
                    refused += 1;
                    continue;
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
                    kind: AttachmentKind::Regular,
                    picked: Some(f),
                    raw_bytes: None,
                    preview: None,
                });
                s.files_rev = s.files_rev.wrapping_add(1);
                s.mark_arrived();
            }
            if refused > 0 {
                problems.push(i18n::tr2(
                    "{} {} not attached.",
                    &attachments::too_many(),
                    &refused,
                ));
            }
            if !problems.is_empty() {
                s.status = problems.join(" ");
            }
        }
        if s.attaching == 0 {
            if s.pending_close_after_attach {
                s.pending_close_after_attach = false;
                resume_close = true;
            } else if let Some(kind) = s.pending_send_after_attach.take() {
                resume_send = Some(kind);
            }
        }
    });
    refresh_session(id);
    dock_after_attach(id);
    if resume_close {
        trigger_save(id, true);
    } else if let Some(kind) = resume_send {
        dispatch_queued_send_now(id, kind);
    }
}

fn finish_picture_insert(id: u64, result: std::result::Result<Option<Arc<Picked>>, String>) {
    let decoded = result
        .as_ref()
        .ok()
        .and_then(|o| o.as_ref())
        .and_then(|f| decode_rgba_off_thread(&f.bytes));
    finish_picture_insert_decoded(id, result, decoded);
}

fn finish_picture_insert_decoded(
    id: u64,
    result: std::result::Result<Option<Arc<Picked>>, String>,
    decoded_rgba: Option<(Vec<u8>, u32, u32)>,
) {
    let mut resume_close = false;
    let mut resume_send: Option<PendingSend> = None;
    with_session(id, |s| {
        s.attaching = s.attaching.saturating_sub(1);
        let can_attach = !s.lifecycle.is_frozen() && s.key_change.is_none();
        if can_attach {
            match result {
                Ok(Some(file)) => {
                    let size = file.bytes.len() as u64;
                    if s.files.len() >= attachments::MAX_FILES
                        || s.bytes + size > attachments::SEND_LIMIT
                    {
                        s.status = i18n::tr(
                            "This picture would take the message past the attachment size limit.",
                        )
                        .to_owned();
                    } else {
                        let decoded = decoded_rgba.map(|(rgba, w, h)| {
                            let buf =
                                SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&rgba, w, h);
                            (Image::from_rgba8(buf), w, h)
                        });
                        let (w, h) = decoded
                            .as_ref()
                            .map(|(_, w, h)| (*w, *h))
                            .unwrap_or((180, 120));
                        let fid = file.id.clone();
                        let raw = Arc::new(file.bytes.clone());
                        let entry = SessionFile {
                            id: fid.clone(),
                            name: file.name.clone(),
                            size,
                            kind: AttachmentKind::InlineBody,
                            picked: Some(file),
                            raw_bytes: Some(raw),
                            preview: decoded,
                        };
                        if let Err(msg) = s.doc.try_insert_picture(&fid, "", Some(w), Some(h)) {
                            s.status = i18n::tr(msg).to_owned();
                        } else {
                            s.bytes += size;
                            s.picture_sizes.insert(fid.clone(), (w, h));
                            s.vault_seq += 1;
                            s.picture_vault
                                .insert(fid.clone(), (s.vault_seq, entry.clone()));
                            s.files.push(entry);
                            s.files_rev = s.files_rev.wrapping_add(1);
                            s.prune_picture_vault();
                            s.mark_arrived();
                        }
                    }
                }
                Ok(None) => {}
                Err(e) => s.status = e,
            }
        }
        if s.attaching == 0 {
            if s.pending_close_after_attach {
                s.pending_close_after_attach = false;
                resume_close = true;
            } else if let Some(kind) = s.pending_send_after_attach.take() {
                resume_send = Some(kind);
            }
        }
    });
    refresh_session(id);
    dock_after_attach(id);
    if resume_close {
        trigger_save(id, true);
    } else if let Some(kind) = resume_send {
        dispatch_queued_send_now(id, kind);
    }
}

fn decode_rgba_off_thread(bytes: &[u8]) -> Option<(Vec<u8>, u32, u32)> {
    let img = image::load_from_memory(bytes).ok()?.into_rgba8();
    let (w, h) = (img.width(), img.height());
    Some((img.into_raw(), w, h))
}

#[cfg(test)]
pub(crate) fn draft_window(id: u64) -> ComposeWindow {
    with_session(id, |s| s.window.as_ref().unwrap().clone_strong()).unwrap()
}

pub(crate) fn pop_out_session(id: u64) {
    let already = with_session(id, |s| s.window.is_some()).unwrap_or(true);
    if already {
        return;
    }
    let Ok(win) = ComposeWindow::new() else {
        return;
    };
    leave_recipient_field(id);
    if let Some(ui) = main_ui() {
        win.set_dark(ui.get_dark());
        win.set_rtl(ui.get_rtl());
    }
    win.global::<crate::Keys>().on_latin(|text| crate::keyboard_layout::normalize_shortcut_key(&text).into());
    crate::drop_down::install(&win.global::<crate::DropDownKeys>());
    // Quit closes the main window, which asks about every draft.
    win.set_app_menu(cfg!(target_os = "macos"));
    win.on_ask_to_quit(move || {
        QUIT_ASKED_IN.with(|q| q.set(Some(id)));
        if let Some(ui) = main_ui() {
            ui.invoke_ask_to_quit();
        }
    });

    win.on_action(move |name, arg| handle_action(id, name.as_str(), arg.as_str()));
    win.on_switch_account(move |idx| {
        if idx >= 0 {
            handle_switch_account(id, idx as usize);
        }
    });
    win.on_field_edited(move |field, val| handle_field_edited(id, field.as_str(), val.as_str()));
    win.on_recipient_focus(move |fi, foc| handle_recipient_focus(id, fi, foc));
    win.on_remove_recipient(move |fi, addr| {
        handle_remove_recipient(id, fi.max(0) as usize, addr.as_str());
    });
    win.on_pick_autocomplete(move |fi, addr| {
        handle_pick_autocomplete(id, fi.max(0) as usize, addr.as_str());
    });
    win.on_dismiss_autocomplete(move || handle_dismiss_autocomplete(id));
    win.on_hover_autocomplete(move |idx| handle_hover_autocomplete(id, idx));
    win.on_recipient_key(move |fi, t, c, s, a| {
        handle_recipient_key(id, fi.max(0) as usize, t.as_str(), c, s, a)
    });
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
    win.on_viewport_scrolled(move |sy, vh| handle_viewport_scrolled(id, sy, vh));
    win.on_bounds_changed(move |px, py, pw, ph, bx, by, bw, bh| {
        with_session(id, |s| {
            s.pane_rect = Rect2d::new(px, py, pw, ph);
            s.body_rect = Rect2d::new(bx, by, bw, bh);
        });
    });
    win.on_editor_focus_changed(move |f| handle_focus_changed(id, f));
    win.on_editor_set_value(move |v| {
        let changed = with_session(id, |s| {
            if s.is_locked() {
                return false;
            }
            match s.doc.try_accessible_set_value(v.as_str()) {
                Ok(()) => {
                    s.sync_inline_pictures();
                    s.mark_dirty();
                    true
                }
                Err(e) => {
                    s.status = i18n::tr(e).to_owned();
                    true
                }
            }
        })
        .unwrap_or(false);
        if changed {
            refresh_session(id);
            queue_spell_debounced(id);
        }
    });
    win.on_editor_set_selection(move |a, f| {
        with_session(id, |s| {
            s.doc
                .accessible_set_selection(a.max(0) as usize, f.max(0) as usize);
        });
        refresh_session(id);
    });
    win.on_remove_file(move |fid| handle_remove_file(id, fid.as_str()));
    win.on_apply_spell(move |sug| handle_apply_spell(id, sug.as_str()));

    win.window()
        .on_close_requested(move || handle_popout_close_request(id));

    install_winit_hooks(win.window(), Some(id));
    let _ = win.show();
    #[cfg(windows)]
    window_theme::apply(win.window(), win.get_dark());

    with_session(id, |s| {
        s.window = Some(win);
        s.last_chips_rev = 0;
        s.last_files_rev = 0;
        s.last_static_models_rev = 0;
    });
    if ACTIVE_INLINE.with(Cell::get) == Some(id) {
        let next = SESSIONS.with(|s| s.borrow().iter().find(|d| d.window.is_none()).map(|d| d.id));
        ACTIVE_INLINE.with(|a| a.set(next));
        if let Some(next_id) = next {
            with_session(next_id, |s| {
                s.last_chips_rev = 0;
                s.last_files_rev = 0;
                s.last_static_models_rev = 0;
            });
        } else {
            INLINE_VISIBLE.with(|v| v.set(false));
        }
    }
    refresh_all();
}

fn dock_session(id: u64) {
    let waits = with_session(id, |s| {
        // On macOS nobody would hear from a window for files whose own window
        // is gone, and the draft would wait for its files forever.
        s.pending_dock_after_attach = s.window.is_some() && s.attaching > 0;
        if s.pending_dock_after_attach {
            s.status = i18n::tr("Wait for the files to finish attaching.").to_owned();
        }
        s.pending_dock_after_attach
    })
    .unwrap_or(false);
    if waits {
        return refresh_session(id);
    }
    leave_recipient_field(id);
    let win = with_session(id, |s| {
        s.last_chips_rev = 0;
        s.last_files_rev = 0;
        s.last_static_models_rev = 0;
        s.window.take()
    })
    .flatten();
    if let Some(win) = win {
        close_compose_window(win);
    }
    activate_inline(id);
    refresh_all();
    give_keys("last");
}

/// Schedules a debounced lightweight spellcheck for session `id` (never clones undo history).
fn queue_spell_debounced(id: u64) {
    let off = with_session(id, |s| {
        if s.spell_lang == SpellLang::Off {
            s.spell_due = None;
            s.misspellings.clear();
            true
        } else {
            s.spell_due = Some(Instant::now() + SPELL_DEBOUNCE);
            false
        }
    })
    .unwrap_or(false);
    if off {
        refresh_session(id);
    }
}

fn dispatch_spell_check(id: u64) {
    let Some(req) = with_session(id, |s| {
        s.spell_due = None;
        if s.spell_lang == SpellLang::Off {
            s.misspellings.clear();
            return None;
        }
        s.spell_serial = s.spell_serial.wrapping_add(1);
        Some((s.doc.spell_snapshot(), s.spell_lang, s.spell_serial))
    })
    .flatten() else {
        refresh_session(id);
        return;
    };
    let (snapshot, lang, serial) = req;
    HOST.with(|h| {
        if let Some(host) = h.borrow().as_ref() {
            host.spell.enqueue_doc_check(id, move |engine| {
                let hits = engine.check_snapshot(&snapshot, lang);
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

fn request_visible_avatars_now(workspace: Option<&crate::workspace::Workspace>) {
    if let Some(ws) = workspace {
        ws.request_visible_avatars();
        return;
    }
    let notify = HOST.with(|h| {
        h.borrow()
            .as_ref()
            .map(|host| host.cb.request_visible_avatars.clone())
    });
    if let Some(notify) = notify {
        notify();
    }
}

fn refresh_all() {
    refresh_all_with(None);
}

fn refresh_all_with(workspace: Option<&crate::workspace::Workspace>) {
    let ids: Vec<u64> = SESSIONS.with(|s| s.borrow().iter().map(|d| d.id).collect());
    for id in ids {
        refresh_session_with(id, workspace);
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
                dirty: d.lifecycle.is_dirty(),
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

fn build_chips_and_ac(
    s: &DraftSession,
    workspace: Option<&crate::workspace::Workspace>,
) -> (
    Vec<RecipientChip>,
    Vec<RecipientChip>,
    Vec<RecipientChip>,
    Vec<AutocompleteItem>,
) {
    let host_resolvers = if workspace.is_none() {
        HOST.with(|h| {
            h.borrow().as_ref().map(|host| {
                (
                    host.cb.resolve_policy.clone(),
                    host.cb.resolve_avatar.clone(),
                )
            })
        })
    } else {
        None
    };

    let resolve_chip = |fi: usize, name: &str, addr: &str, invalid: bool| -> RecipientChip {
        let av = if invalid {
            ResolvedAvatar::initials_only("", addr)
        } else {
            let pol = if let Some(ws) = workspace {
                s.recipients
                    .recipient_chip_avatar_policy(&s.account, fi, addr, ws)
            } else if let Some((ref rp, _)) = host_resolvers {
                rp(&s.account, &s.recipients, Some(fi), addr, true)
            } else {
                avatar::AvatarPolicy::trusted_surface()
            };
            if let Some(ws) = workspace {
                ws.resolve_ui_avatar(&s.account, name, addr, &pol)
            } else if let Some((_, ref ra)) = host_resolvers {
                ra(&s.account, name, addr, &pol)
            } else {
                ResolvedAvatar::initials_only(name, addr)
            }
        };
        RecipientChip {
            field_index: fi as i32,
            name: name.into(),
            address: addr.into(),
            avatar_photo: av.slint_image(),
            has_avatar_photo: av.photo.is_some(),
            avatar_initials: av.initials.as_str().into(),
            avatar_bg: av.slint_bg(),
            avatar_fg: av.slint_fg(),
            invalid,
        }
    };

    let mut to_chips = Vec::new();
    let mut cc_chips = Vec::new();
    let mut bcc_chips = Vec::new();
    for (fi, list) in s.committed_recipients.iter().enumerate() {
        for entry in list {
            let trimmed = crate::provider::mime::trim_mailbox_edge(entry);
            if trimmed.is_empty() {
                continue;
            }
            let valid = is_valid_recipient_entry(trimmed);
            let (name, addr) = if valid {
                split_display_and_email(trimmed)
            } else {
                (String::new(), trimmed.to_owned())
            };
            if addr.is_empty() {
                continue;
            }
            let chip = resolve_chip(fi, &name, &addr, !valid);
            match fi {
                0 => to_chips.push(chip),
                1 => cc_chips.push(chip),
                _ => bcc_chips.push(chip),
            }
        }
    }

    let ac_items: Vec<AutocompleteItem> = s
        .recipients
        .autocomplete_candidates
        .iter()
        .map(|(name, addr, eligible)| {
            let pol = if let Some(ws) = workspace {
                s.recipients
                    .autocomplete_avatar_policy(&s.account, addr, *eligible, ws)
            } else if let Some((ref rp, _)) = host_resolvers {
                rp(&s.account, &s.recipients, None, addr, *eligible)
            } else {
                avatar::AvatarPolicy::trusted_surface()
            };
            let av = if let Some(ws) = workspace {
                ws.resolve_ui_avatar(&s.account, name, addr, &pol)
            } else if let Some((_, ref ra)) = host_resolvers {
                ra(&s.account, name, addr, &pol)
            } else {
                ResolvedAvatar::initials_only(name, addr)
            };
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

    (to_chips, cc_chips, bcc_chips, ac_items)
}

fn refresh_session(id: u64) {
    refresh_session_with(id, None);
}

fn refresh_session_with(id: u64, workspace: Option<&crate::workspace::Workspace>) {
    let active_inline = ACTIVE_INLINE.with(Cell::get);
    let inline_visible = INLINE_VISIBLE.with(Cell::get);

    let built = with_session(id, |s| {
        s.follow_protection();
        s.follow_merge_sender();
        let w = s.layout.viewport_width();
        s.ensure_layout(w);
        // N14: paint only blocks intersecting the visible viewport (+400px overscan).
        let overscan = 400.0;
        let view_top = (s.scroll_y - overscan).max(0.0);
        let view_bottom = s.scroll_y + s.viewport_h.max(300.0) + overscan;
        let paint = s
            .layout
            .paint_visible(&s.doc, &s.misspellings, view_top, view_bottom);
        s.last_painted_blocks = paint.painted_blocks;
        s.spell_rects = paint.spell_rects.clone();
        let fmt = s.doc.active_format();

        // N14 & N15: cache accessible text & word count by doc revision; always publish exact
        // UTF-8 byte offsets and bump accessible_tick whenever text or selection changes.
        let doc_rev = s.doc.revision();
        let anchor_byte = s.doc.pos_to_global_byte(s.doc.selection.anchor) as i32;
        let focus_byte = s.doc.pos_to_global_byte(s.doc.selection.focus) as i32;
        let rev_changed = s.cached_a11y_rev != doc_rev;
        let acc_format = if rev_changed {
            let snap = s.doc.accessible_snapshot();
            s.cached_a11y_rev = doc_rev;
            s.cached_a11y_text = SharedString::from(snap.value);
            s.cached_a11y_words = snap.word_count as i32;
            snap.active_format_summary
        } else {
            let mut parts = Vec::new();
            if fmt.bold {
                parts.push("Bold");
            }
            if fmt.italic {
                parts.push("Italic");
            }
            if fmt.underline {
                parts.push("Underline");
            }
            if fmt.strikethrough {
                parts.push("Strikethrough");
            }
            if fmt.code {
                parts.push("Code");
            }
            match fmt.kind {
                BlockKind::BulletItem => parts.push("Bulleted list"),
                BlockKind::NumberedItem => parts.push("Numbered list"),
                BlockKind::Quote => parts.push(crate::i18n::tr("Quote")),
                BlockKind::Heading(1) => parts.push(crate::i18n::tr("Heading 1")),
                BlockKind::Heading(2) => parts.push(crate::i18n::tr("Heading 2")),
                BlockKind::Heading(_) => parts.push(crate::i18n::tr("Heading 3")),
                BlockKind::CodeBlock => parts.push("Code block"),
                BlockKind::HorizontalRule => parts.push("Horizontal line"),
                BlockKind::TableHeader => parts.push(crate::i18n::tr("Table header")),
                BlockKind::TableRow => parts.push(crate::i18n::tr("Table row")),
                BlockKind::Paragraph => {}
            }
            parts.join(", ")
        };
        if rev_changed || s.last_a11y_anchor != anchor_byte || s.last_a11y_focus != focus_byte {
            s.last_a11y_anchor = anchor_byte;
            s.last_a11y_focus = focus_byte;
            s.a11y_tick = s.a11y_tick.wrapping_add(1);
        }

        // N14: only rebuild chips/autocomplete, files, or static dropdown models when changed.
        let chips_updated = s.chips_rev != s.last_chips_rev;
        let chips_ac = if chips_updated {
            s.last_chips_rev = s.chips_rev;
            Some(build_chips_and_ac(s, workspace))
        } else {
            None
        };
        let static_updated = s.static_models_rev != s.last_static_models_rev;
        let static_models = if static_updated {
            s.last_static_models_rev = s.static_models_rev;
            let account_choices: Vec<SharedString> = s
                .accounts
                .iter()
                .map(|a| SharedString::from(a.label.as_str()))
                .collect();
            let sched_labels: Vec<SharedString> = vec![
                i18n::tr("Tomorrow 08:00").into(),
                i18n::tr("Monday 08:00").into(),
                i18n::tr("Custom").into(),
            ];
            let spell_labels: Vec<SharedString> = vec![
                i18n::tr("Auto").into(),
                i18n::tr("English").into(),
                i18n::tr("Arabic").into(),
                i18n::tr("Spelling off").into(),
            ];
            let signatures = s.signatures();
            let mut signature_labels: Vec<SharedString> = vec![];
            if !signatures.is_empty() {
                signature_labels.push(i18n::tr("No signature").into());
                signature_labels.extend(
                    signatures
                        .iter()
                        .map(|s| SharedString::from(crate::bidi::safe_identity(&s.name))),
                );
            }
            Some((
                account_choices,
                sched_labels,
                spell_labels,
                signature_labels,
            ))
        } else {
            None
        };
        let account_index = s
            .accounts
            .iter()
            .position(|a| a.id == s.account)
            .unwrap_or(0) as i32;

        let (spell_word, spell_block, spell_start, spell_end, sp_x, sp_y, spell_sug) =
            match &s.active_spell {
                Some((hit, _, sugs)) => (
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

        let d = &s.draft_base;
        let senders = s.accounts.iter().find(|a| a.id == s.account).map(|a| a.senders.as_slice()).unwrap_or_default();
        let chosen = d["deliveryFrom"].as_str().unwrap_or_default();
        let sender_index = if chosen.is_empty() {0} else {senders.iter().position(|v| v.eq_ignore_ascii_case(chosen)).map_or(-1, |v| v as i32)};
        let (identities, identity_index, preview) = s.identities();
        let view = ComposeView {
            identities: ModelRc::new(VecModel::from(identities)),
            identity_index,
            on_behalf: d[delegated::FIELD]["mode"] == "onBehalf",
            sender_preview: preview.into(),
            open: s.window.is_some() || (inline_visible && active_inline == Some(s.id)),
            session_id: s.id as i32,
            windowed: s.window.is_some(),
            signature: s.is_signature(),
            title: s.display_title().into(),
            microsoft: s.provider == "outlook",
            voting: d["voting"].as_str().unwrap_or_default().into(),
            vote_response: d["voteResponse"].as_str().unwrap_or_default().into(),
            mention_preview: s.mention_preview().into(),
            microsoft_mail: s.provider == "outlook",
            protection_index: crate::provider::protection::OPTIONS.iter().position(|v|d["mailProtection"] == *v).unwrap_or(0) as i32,
            file_link_prompt: s.file_link.as_ref().map_or("",|r|r.prompt.as_str()).into(),
            file_uploading: s.file_link.as_ref().is_some_and(|r|r.uploading),
            file_sharing: s.file_link.as_ref().is_some_and(|r|r.sharing),
            delivery_supported: matches!(s.provider.as_str(), "imap" | "outlook"),
            senders: ModelRc::new(VecModel::from(
                senders
                    .iter()
                    .map(|a| s.sender_label(a))
                    .collect::<Vec<_>>(),
            )),
            sender_choice: matches!(s.provider.as_str(), "imap" | "outlook" | "proton-native"),
            rights_supported: s.accounts.iter().any(|a| a.id == s.account && a.work),
            rights_index: crate::provider::rights::POLICIES
                .iter()
                .position(|p| Some(*p) == crate::provider::rights::requested(d))
                .unwrap_or(0) as i32,
            sensitivity_label: d["sensitivityLabel"].as_str().unwrap_or_default().into(),
            protection_note: s.protection_note.as_str().into(),
            sender_index,
            message_reply_to: d["messageReplyTo"].as_str().unwrap_or_default().into(),
            importance_index: match d["messageImportance"].as_str(){Some("high")=>1,Some("low")=>2,_=>0},
            sensitivity_index: match d["messageSensitivity"].as_str(){Some("Personal")=>1,Some("Private")=>2,Some("Company-Confidential")=>3,_=>0},
            read_receipt: d["isReadReceiptRequested"]==true,
            delivery_receipt: d["isDeliveryReceiptRequested"]==true,
            account_label: s.account_label.as_str().into(),
            can_switch_account: s.can_switch_account
                && s.draft_base["protonDraft"].is_null()
                && !s.lifecycle.has_active_io() && s.attaching == 0,
            from_row: s.from_row,
            account_index,
            to: s.recipient_inputs[0].as_str().into(),
            cc: s.recipient_inputs[1].as_str().into(),
            bcc: s.recipient_inputs[2].as_str().into(),
            subject: s.subject.as_str().into(),
            show_cc_bcc: s.show_cc_bcc,
            focused_recipient_field: s.recipients.focused_field,
            autocomplete_field: s.recipients.autocomplete_field,
            autocomplete_index: s.recipients.autocomplete_index,
            autocomplete_stale: s.recipients.autocomplete_stale,
            has_quote: s.has_quote,
            library_busy: s.library.busy,
            parts: s.library.parts.clone(),
            part_categories: s.library.categories.clone(),
            part_category: s.library.category as i32,
            merge: s.merge.view(&s.subject, &s.doc),
            messages: s.library.messages.clone(),
            next_messages: s.library.more,
            previous_messages: s.library.page > 0,
            quote_summary: s.quote_summary.as_str().into(),
            delivery_note: s.delivery_note.as_str().into(),
            scheduling: s.scheduling,
            schedule_preset: s.schedule_preset.as_str().into(),
            schedule_custom: s.schedule_custom.as_str().into(),
            schedule_note: if s.scheduling && s.provider != "outlook" {
                i18n::tr("Keep Bareed running on this device. Missed sends wait for review in Scheduled.")
                    .into()
            } else {
                SharedString::default()
            },
            autosave_note: s.autosave_note.as_str().into(),
            status: s.status.as_str().into(),
            detailed_status: s.status.chars().count() > 64 || s.status.contains('\n'),
            busy: s.is_frozen(),
            dirty: s.lifecycle.is_dirty(),
            discard_confirm: s.discard_confirm,
            key_change_open: s.key_change.is_some(),
            key_change_prompt: s
                .key_change
                .as_ref()
                .map(|kc| kc.prompt.as_str())
                .unwrap_or("")
                .into(),
            key_change_focus_tick: s.key_change_focus_tick,
            send_guard_open: !s.send_guard_warnings.is_empty(),
            send_guard_prompt: s
                .send_guard_warnings
                .iter()
                .map(|line| format!("• {line}"))
                .collect::<Vec<_>>()
                .join("\n")
                .into(),
            drop_hover: s.drop_hover,
            review_subject: s.review.subject,
            can_apply_fix: s.review.can_apply(&s.doc),
            can_ignore_grammar: s.review.can_ignore(&s.doc),
            alt_open: s.review.alt.is_some(),
            image_alt: s.review.alt.as_deref().unwrap_or_default().into(),
            table_style: match fmt.kind {
                BlockKind::TableHeader => 5,
                BlockKind::TableRow => 6,
                _ => 0,
            },
            in_table: s.doc.in_table() && !fmt.plain_text_mode,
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
            caret_visible: !s.is_frozen(),
            content_height: paint.content_height,
            accessible_text: s.cached_a11y_text.clone(),
            accessible_anchor: anchor_byte,
            accessible_focus: focus_byte,
            accessible_tick: s.a11y_tick,
            accessible_format: acc_format.into(),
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
                word_count: s.cached_a11y_words,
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
                    DecorKind::TableCell => 9,
                    DecorKind::TableHeader => 10,
                    DecorKind::TableFocus => 11,
                    DecorKind::TableCellBare => 12,
                    DecorKind::TableHeaderBare => 13,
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

        let files_opt: Option<Vec<ComposeFileRow>> = if s.files_rev != s.last_files_rev {
            s.last_files_rev = s.files_rev;
            let active_pics = s.doc.pictures();
            Some(
                s.files
                    .iter()
                    .filter(|f| f.kind != AttachmentKind::QuotedInline)
                    .map(|f| ComposeFileRow {
                        id: f.id.as_str().into(),
                        name: f.name.as_str().into(),
                        size: if (f.id == "original-eml" || f.id.starts_with("original-eml-"))
                            && f.size == 0
                        {
                            SharedString::default()
                        } else {
                            attachments::size_label(f.size).into()
                        },
                        inline: f.kind == AttachmentKind::InlineBody || active_pics.contains(&f.id),
                    })
                    .collect(),
            )
        } else {
            None
        };

        let is_windowed = s.window.is_some();
        let kc_rows: Vec<KeyChangeRow> = s
            .key_change
            .as_ref()
            .map(|kc| {
                kc.rows
                    .iter()
                    .map(|(recipient, detail)| KeyChangeRow {
                        recipient: recipient.as_str().into(),
                        detail: detail.as_str().into(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        if let Some(win) = &s.window {
            win.set_view(view.clone());
            if let Some((ref ac, ref sl, ref spl, ref sig)) = static_models {
                win.set_account_choices(ModelRc::new(VecModel::from(ac.clone())));
                win.set_schedule_preset_labels(ModelRc::new(VecModel::from(sl.clone())));
                win.set_spell_lang_labels(ModelRc::new(VecModel::from(spl.clone())));
                win.set_signature_choices(ModelRc::new(VecModel::from(sig.clone())));
            }
            if let Some((ref tc, ref cc, ref bc, ref aci)) = chips_ac {
                win.set_to_chips(ModelRc::new(VecModel::from(tc.clone())));
                win.set_cc_chips(ModelRc::new(VecModel::from(cc.clone())));
                win.set_bcc_chips(ModelRc::new(VecModel::from(bc.clone())));
                win.set_autocomplete_items(ModelRc::new(VecModel::from(aci.clone())));
            }
            win.set_runs(ModelRc::new(VecModel::from(runs.clone())));
            win.set_decor(ModelRc::new(VecModel::from(decor.clone())));
            win.set_selection_rects(ModelRc::new(VecModel::from(sels.clone())));
            win.set_pictures(ModelRc::new(VecModel::from(pics.clone())));
            if let Some(ref fl) = files_opt {
                win.set_files(ModelRc::new(VecModel::from(fl.clone())));
            }
            win.set_spell_suggestions(ModelRc::new(VecModel::from(spell_sug.clone())));
            win.set_key_change_rows(ModelRc::new(VecModel::from(kc_rows.clone())));
        }
        (
            is_windowed,
            view,
            static_models,
            chips_ac,
            runs,
            decor,
            sels,
            pics,
            files_opt,
            spell_sug,
            kc_rows,
        )
    });

    if let Some((
        is_windowed,
        view,
        static_models,
        chips_ac,
        runs,
        decor,
        sels,
        pics,
        files_opt,
        spell_sug,
        kc_rows,
    )) = built
    {
        if !is_windowed && inline_visible && active_inline == Some(id) {
            if let Some(ui) = main_ui() {
                ui.set_compose_view(view);
                if let Some((account_choices, sched_labels, spell_labels, signature_labels)) =
                    static_models
                {
                    ui.set_compose_account_choices(ModelRc::new(VecModel::from(account_choices)));
                    ui.set_compose_schedule_preset_labels(ModelRc::new(VecModel::from(
                        sched_labels,
                    )));
                    ui.set_compose_spell_lang_labels(ModelRc::new(VecModel::from(spell_labels)));
                    ui.set_compose_signature_choices(ModelRc::new(VecModel::from(
                        signature_labels,
                    )));
                }
                if let Some((to_chips, cc_chips, bcc_chips, ac_items)) = chips_ac {
                    ui.set_compose_to_chips(ModelRc::new(VecModel::from(to_chips)));
                    ui.set_compose_cc_chips(ModelRc::new(VecModel::from(cc_chips)));
                    ui.set_compose_bcc_chips(ModelRc::new(VecModel::from(bcc_chips)));
                    ui.set_compose_autocomplete_items(ModelRc::new(VecModel::from(ac_items)));
                }
                ui.set_compose_runs(ModelRc::new(VecModel::from(runs)));
                ui.set_compose_decor(ModelRc::new(VecModel::from(decor)));
                ui.set_compose_selection_rects(ModelRc::new(VecModel::from(sels)));
                ui.set_compose_pictures(ModelRc::new(VecModel::from(pics)));
                if let Some(files) = files_opt {
                    ui.set_compose_files(ModelRc::new(VecModel::from(files)));
                }
                ui.set_compose_spell_suggestions(ModelRc::new(VecModel::from(spell_sug)));
                ui.set_compose_key_changes(ModelRc::new(VecModel::from(kc_rows)));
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
fn cursor_client_pos(window: &slint::Window) -> Option<(f32, f32)> {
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
    Some((pt.x as f32 / scale, pt.y as f32 / scale))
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
mod tests;
