#![cfg_attr(all(windows, not(test)), windows_subsystem = "windows")]
mod alerts;
mod archive;
mod attachments;
mod autoreply;
mod avatar;
mod backup;
mod bidi;
mod bimi;
mod body_index;
mod calendar;
mod categories;
mod compose;
mod compose_pane;
mod compose_recipients;
mod connectivity;
mod contacts;
mod diagnostics;
mod drop_down;
mod file_search;
mod focused;
#[cfg(test)]
mod fuzz_corpus_tests;
mod hijri;
mod holders;
mod i18n;
#[cfg(test)]
mod i18n_tests;
mod install_paths;
mod invitation;
mod jobs;
mod junk;
mod keyboard_layout;
mod leaving;
mod list_sort;
#[cfg(test)]
mod local_items_tests;
mod login;
mod lookalike;
mod mail_files;
mod message_view;
mod message_window;
mod physical_key;
mod pictures;
mod print;
mod privacy;
mod proton_keys;
mod proton_prompt;
mod provider;
mod reader;
mod reading;
mod reminders;
mod rich;
mod rich_editor;
mod rules;
mod search;
#[cfg(test)]
mod sec09_corpus_tests;
#[cfg(test)]
mod sec_b5_review_tests;
mod security;
mod send_guard;
mod server_rules;
mod shared_look;
mod shortcuts;
mod signature;
#[cfg(windows)]
mod snap;
mod spellcheck;
mod spool;
mod store;
#[cfg(windows)]
mod system_libraries;
#[cfg(test)]
mod tests;
mod timed;
#[cfg(windows)]
mod tray;
#[cfg(test)]
mod undo_send_tests;
#[cfg(unix)]
mod unix;
mod update;
mod vault;
#[cfg(windows)]
#[allow(dead_code)]
mod verified_file;
mod viewer_pane;
mod viewers;
mod window_theme;
mod workspace;
mod zones;
#[cfg(windows)]
use raw_window_handle::{HasWindowHandle, RawWindowHandle};
use serde_json::{json, Value};
use slint::{winit_030::WinitWindowAccessor, ComponentHandle, Timer, TimerMode};
use std::{
    cell::{Cell, RefCell},
    env,
    path::PathBuf,
    rc::Rc,
    sync::{mpsc, Arc, Mutex},
    time::Duration,
};
#[cfg(windows)]
use windows_sys::Win32::UI::{Input::KeyboardAndMouse::ReleaseCapture, WindowsAndMessaging::*};
use workspace::Workspace;
type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
// The generated window: src/fuzz_lib.rs compiles it, once for all that use it.
pub(crate) use bareed_fuzz_lib::*;

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn theme_hint(root: &std::path::Path) -> Option<String> {
    use std::io::Read;
    let path = root.join("theme.txt");
    if !security::plain(root.parent()?, true).ok()?
        || !security::plain(root, true).ok()?
        || !security::plain(&path, false).ok()?
    {
        return None;
    }
    let mut mode = String::new();
    let mut options = std::fs::File::options();
    security::nofollow(options.read(true), &path).ok()?;
    options
        .open(path)
        .ok()?
        .take(7)
        .read_to_string(&mut mode)
        .ok()?;
    matches!(mode.as_str(), "Light" | "Dark" | "System").then_some(mode)
}

fn save_theme_hint(root: &std::path::Path, mode: &str) -> Result<()> {
    use std::io::Write;
    if security::plain(root, true)?
        && security::plain(root.parent().ok_or("Missing profile directory")?, true)?
        && matches!(mode, "Light" | "Dark" | "System")
        && theme_hint(root).as_deref() != Some(mode)
    {
        let mut file = tempfile::NamedTempFile::new_in(root)?;
        file.write_all(mode.as_bytes())?;
        file.persist(root.join("theme.txt"))?;
    }
    Ok(())
}

// Convert the snapshot while the HWND is still hidden. Doing this after
// show leaves an unpainted interval on a busy machine at high DPI.
#[cfg(windows)]
fn first_frame(ui: &Desktop) -> (i32, i32, Vec<u32>) {
    let frame = ui.window().take_snapshot().ok();
    let paper = if ui.get_dark() { 0x17161c } else { 0xffffff };
    // A hidden window may not have an allocated surface or a size yet.
    match frame {
        Some(frame) if frame.width() > 0 && frame.height() > 0 => {
            let pixels = frame
                .as_slice()
                .iter()
                .map(|p| {
                    if p.a == 0 {
                        paper
                    } else {
                        u32::from_le_bytes([p.b, p.g, p.r, 255])
                    }
                })
                .collect::<Vec<_>>();
            (frame.width() as i32, frame.height() as i32, pixels)
        }
        _ => (1, 1, vec![paper]),
    }
}

// GDI discards drawing to unmapped surfaces. Blit immediately on show,
// before theme changes or other native calls can dispatch more messages.
#[cfg(windows)]
fn present_first_frame(ui: &Desktop, (w, h, pixels): (i32, i32, Vec<u32>)) {
    use windows_sys::Win32::{Foundation::RECT, Graphics::Gdi::*};
    let binding = ui.window().window_handle();
    let Ok(handle) = binding.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = handle.hwnd.get() as _;
    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = std::mem::size_of::<BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = w;
    info.bmiHeader.biHeight = -h;
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    let mut rect = RECT::default();
    // The window belongs to this thread. The top-down DIB has one u32 per
    // pixel and remains alive until the synchronous GDI operation completes.
    unsafe {
        if GetClientRect(hwnd, &mut rect) == 0 {
            return;
        }
        let dc = GetDC(hwnd);
        if dc.is_null() {
            return;
        }
        StretchDIBits(
            dc,
            0,
            0,
            rect.right,
            rect.bottom,
            0,
            0,
            w,
            h,
            pixels.as_ptr().cast(),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
        GdiFlush();
        ReleaseDC(hwnd, dc);
    }
    ui.window().request_redraw();
}

fn is_dark(mode: &str) -> bool {
    mode == "Dark" || (mode == "System" && SYSTEM_DARK.with(Cell::get))
}

fn apply_theme(ui: &Desktop, mode: &str) {
    ui.set_theme_mode(mode.into());
    if !ui.global::<Colors>().get_high_contrast() {
        ui.set_dark(is_dark(mode));
    }
    compose_pane::sync_theme(ui.get_dark(), ui.get_rtl());
    #[cfg(windows)]
    window_theme::apply(ui.window(), ui.get_dark());
    #[cfg(unix)]
    unix::sync_theme(ui);
    viewer_pane::sync_look();
}
fn set_shortcut_help(ui: &Desktop) {
    ui.set_shortcut_help(slint::ModelRc::new(slint::VecModel::from(
        shortcuts::scheme_help(cfg!(target_os = "macos"), ui.get_shortcut_scheme())
            .into_iter()
            .map(|(keys, action)| KeyHelp {
                keys: keys.into(),
                action: action.into(),
            })
            .collect::<Vec<_>>(),
    )));
}
/// The licences of the open-source software Bareed ships, written by
/// `cargo xtask notices` from Cargo.lock. Packages also carry it as a file.
pub const NOTICES: &str = include_str!("../THIRD-PARTY-NOTICES.txt");

/// Settings → About Bareed → Open-source licences: the notices, one row per line.
fn wire_notices(ui: &Desktop) {
    let weak = ui.as_weak();
    ui.on_open_notices(move || {
        let Some(ui) = weak.upgrade() else { return };
        use slint::Model;
        if ui.get_notices().row_count() == 0 {
            let lines: Vec<slint::SharedString> = NOTICES.lines().map(Into::into).collect();
            ui.set_notices(slint::ModelRc::new(slint::VecModel::from(lines)));
        }
        ui.set_notices_open(true);
    });
}
fn apply_language_live(ui: &Desktop, lang: i18n::Lang, cli_lang: Option<&str>) {
    i18n::set_lang(lang);
    i18n::apply_ui_lang(ui);
    compose_pane::sync_theme(ui.get_dark(), ui.get_rtl());
    compose_pane::refresh_language();
    viewer_pane::sync_look();
    ui.set_color_presets(workspace::color_presets());
    set_shortcut_help(ui);
    update::refresh_status(ui);
    ui.set_language_override_note(i18n::override_note(cli_lang).into());
    #[cfg(windows)]
    tray::refresh_lang();
}
/// Shows the shared theme and language `look` asks for. What is open stays:
/// under an editor or a dialog the list waits until that is closed.
fn show_look(ui: &Desktop, look: &maktab_kit::settings::Look, cli_lang: Option<&str>) {
    let mode = shared_look::theme_mode(look.theme);
    // The Kit's watch asks the system for its theme: its answer counts.
    if look.theme == maktab_kit::shared::Theme::System {
        SYSTEM_DARK.with(|c| c.set(look.dark));
    }
    if ui.get_theme_mode() != mode || ui.get_dark() != is_dark(mode) {
        apply_theme(ui, mode);
    }
    let (pref, next, overridden) =
        i18n::select_language_pref(cli_lang, shared_look::language_pref(look.language));
    ui.set_language_mode(pref.into());
    if overridden.is_some() || next == i18n::current_lang() {
        ui.set_language_override_note(i18n::override_note(cli_lang).into());
        return;
    }
    apply_language_live(ui, next, cli_lang);
    RETRANSLATE.set(true);
    retranslate_when_free(ui);
}
fn retranslate_when_free(ui: &Desktop) {
    if RETRANSLATE.get() && workspace_available(ui) {
        with_state(|w| {
            RETRANSLATE.set(false);
            if let Err(e) = w.retranslate(ui) {
                ui.set_status(e.to_string().into());
            }
        });
    }
}
/// Follow the shared theme and language, and keep a copy in the mailbox.
fn follow_look(
    ui: &Desktop,
    shared: Option<maktab_kit::shared::Store>,
    kept: shared_look::Kept,
    cli_lang: Option<String>,
    save: std::sync::Weak<SettingsSender>,
) {
    let weak = ui.as_weak();
    let kept = RefCell::new(kept);
    maktab_kit::settings::follow(move |look| {
        let (Some(ui), Some(save)) = (weak.upgrade(), save.upgrade()) else {
            return false;
        };
        show_look(&ui, look, cli_lang.as_deref());
        let mut kept = kept.borrow_mut();
        let (theme, language) = (
            shared_look::theme_mode(look.theme),
            shared_look::language_pref(look.language),
        );
        if kept.theme != theme {
            kept.theme = theme.into();
            let _ = save.send(theme.into());
        }
        if kept.language != language {
            kept.language = language.into();
            let _ = save.send(format!("language:{language}"));
        }
        let seen = shared_look::seen(shared.as_ref(), look);
        if let Some(seen) = seen.filter(|s| kept.seen.as_ref() != Some(s)) {
            let _ = save.send(format!("shared-seen:{seen}"));
            kept.seen = Some(seen);
        }
        true
    });
}
/// A choice made in Bareed's Settings, for every Maktab app.
fn share(
    ui: &Desktop,
    shared: Option<&maktab_kit::shared::Store>,
    choice: maktab_kit::shared::Choices,
) {
    if !shared_look::choose(shared, choice) {
        ui.set_status(
            i18n::tr(
                "This choice could not be saved for the other Maktab apps. It applies in Bareed.",
            )
            .into(),
        );
    }
}
#[cfg(windows)]
fn chrome(ui: &Desktop, action: &str) {
    if action == "close" {
        // Only our title bar requests the tray. Posting WM_CLOSE here would
        // make the button indistinguishable from CloseMainWindow.
        let weak = ui.as_weak();
        Timer::single_shot(Duration::ZERO, move || {
            if let Some(ui) = weak.upgrade() {
                leaving::user_closes();
                ui.window()
                    .dispatch_event(slint::platform::WindowEvent::CloseRequested);
            }
        });
        return;
    }
    let binding = ui.window().window_handle();
    let Ok(handle) = binding.window_handle() else {
        return;
    };
    let RawWindowHandle::Win32(handle) = handle.as_raw() else {
        return;
    };
    let hwnd = handle.hwnd.get() as _;
    match action {
        "minimize" => ui.window().set_minimized(true),
        "maximize" => snap::toggle_maximize(ui),
        name => {
            let mode = if name == "drag" {
                HTCAPTION
            } else {
                let edges = [
                    HTTOP,
                    HTBOTTOM,
                    HTLEFT,
                    HTRIGHT,
                    HTTOPLEFT,
                    HTTOPRIGHT,
                    HTBOTTOMLEFT,
                    HTBOTTOMRIGHT,
                ];
                let Some(index) = name
                    .strip_prefix("resize")
                    .and_then(|s| s.parse::<usize>().ok())
                    .and_then(|i| edges.get(i))
                else {
                    return;
                };
                *index
            };
            unsafe {
                // The native move/size loop consumes the physical button-up.
                // Finish the Slint press first, or the title/edge TouchArea
                // keeps the pointer grab and swallows the next control click.
                let position = GetMessagePos() as isize;
                PostMessageW(hwnd, WM_LBUTTONUP, 0, 0);
                ReleaseCapture();
                PostMessageW(hwnd, WM_NCLBUTTONDOWN, mode as usize, position);
            }
        }
    }
}
thread_local! {
    static SYSTEM_DARK: Cell<bool> = const {Cell::new(false)};
    /// The language changed while an editor or a dialog was open.
    static RETRANSLATE: Cell<bool> = const { Cell::new(false) };
    static STATE: RefCell<Option<Workspace>>=const {RefCell::new(None)};
    static RULE_CHECKER: RefCell<Option<(Rc<Timer>, WorkQueues)>> = const { RefCell::new(None) };
    /// The window, for server rules loads that couldn't be sent.
    static RULES_UI: RefCell<Option<slint::Weak<Desktop>>> = const { RefCell::new(None) };
}
fn with_state(f: impl FnOnce(&mut Workspace)) {
    STATE.with(|cell| {
        if let Some(w) = cell.borrow_mut().as_mut() {
            let ui = RULES_UI.with(|c| c.borrow().as_ref().and_then(|weak| weak.upgrade()));
            if let Some(ui) = &ui {
                w.before_work(ui);
            }
            f(w);
            if let Some(ui) = &ui {
                w.after_work(ui);
            }
            // Every command, pick, sign-in and refresh passes here: send the
            // server rules lists the Rules view queued to load by themselves.
            submit_server_rule_loads(w);
            // A file previewed in the reading pane goes with its message.
            viewer_pane::follow_selection(|file| {
                w.shows_message(&file.account, &file.kind, &file.id)
            });
        }
    })
}
/// `with_state` for what the user changes in the open form.
fn with_edit(f: impl FnOnce(&mut Workspace)) {
    with_state(|w| {
        w.form_edited();
        f(w);
    });
}
/// Sends the background server rules lists the workspace queued. A list
/// that can't be queued now is no longer shown as loading: Rules says so.
fn submit_server_rule_loads(w: &mut Workspace) {
    let queue = RULE_CHECKER.with(|c| c.borrow().clone()).map(|(_, q)| q);
    if let Some(q) = queue.as_ref() {
        if let Some(ui) = RULES_UI.with(|c| c.borrow().as_ref().and_then(|weak| weak.upgrade())) {
            if let Some(request) = w.take_calendar_request() {
                let work = Work {
                    pending: None,
                    saving: None,
                    sign_in: None,
                    account: w.current().id.clone(),
                    view: w.view_version,
                    form: w.form_version,
                    request: request.clone(),
                    category_toggle: None,
                    cancel: None,
                    sync_gen: 0,
                    _files: vec![],
                };
                if q.submit(work, &w.current().provider) {
                    ui.set_status(i18n::tr("Loading calendar range…").into());
                } else {
                    w.calendar_loaded(request, false, &ui);
                }
            }
        }
        if let Some(req) = w.take_pending_deferred_job() {
            if let Some(ui) = RULES_UI.with(|c| c.borrow().as_ref().and_then(|weak| weak.upgrade()))
            {
                dispatch(q, w, &ui, Ok(Some(req)));
            }
        }
        for req in [
            w.take_pending_sweep_preview(),
            w.take_pending_sweep_tab_save(),
            w.take_pending_local_rule_preview(),
        ]
        .into_iter()
        .flatten()
        {
            let account = {
                let a = store::val(&req, "/account");
                if a.is_empty() {
                    w.current().id.clone()
                } else {
                    a
                }
            };
            let provider = w
                .accounts
                .iter()
                .find(|a| a.id == account)
                .map(|a| a.provider.clone())
                .unwrap_or_default();
            let work = Work {
                pending: None,
                saving: None,
                sign_in: None,
                account,
                view: w.view_version,
                form: w.form_version,
                cancel: only_looks_up(&req).then(|| w.form_job()),
                request: req,
                category_toggle: None,
                sync_gen: 0,
                _files: vec![],
            };
            let _ = q.submit(work, &provider);
        }
    }
    if !w.has_pending_server_rule_loads() {
        return;
    }
    let ui = RULES_UI.with(|c| c.borrow().as_ref().and_then(|weak| weak.upgrade()));
    for request in w.take_pending_server_rule_loads() {
        let account = store::val(&request, "/account");
        let list_gen = request["listGen"].as_u64();
        let provider = w
            .accounts
            .iter()
            .find(|a| a.id == account)
            .map(|a| a.provider.clone())
            .unwrap_or_default();
        let work = Work {
            pending: None,
            saving: None,
            sign_in: None,
            account: account.clone(),
            view: w.view_version,
            form: w.form_version,
            request,
            category_toggle: None,
            cancel: None,
            sync_gen: 0,
            _files: vec![],
        };
        if !queue.as_ref().is_some_and(|q| q.submit(work, &provider)) {
            w.server_rule_load_not_dispatched(&account, list_gen, ui.as_ref());
        }
    }
}
// Count queued and executing user changes, including preferences on
// their separate FIFO. A failed enqueue drops its guard immediately.
static SAVE_FAILURES: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static PENDING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
static UPDATING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
fn updating() -> bool {
    UPDATING.load(std::sync::atomic::Ordering::Acquire)
}

/// Bareed is closing. Tests share one process, and one that closes Bareed must not stop
/// the others.
#[cfg(not(test))]
static CLOSING: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(not(test))]
fn closing() -> bool {
    CLOSING.load(std::sync::atomic::Ordering::Acquire)
}
#[cfg(not(test))]
fn set_closing(on: bool) {
    CLOSING.store(on, std::sync::atomic::Ordering::Release)
}
#[cfg(test)]
thread_local! {
    static CLOSING: RefCell<Arc<std::sync::atomic::AtomicBool>> = RefCell::default();
}
#[cfg(test)]
fn closing() -> bool {
    CLOSING.with_borrow(|on| on.load(std::sync::atomic::Ordering::Acquire))
}
#[cfg(test)]
fn set_closing(on: bool) {
    CLOSING.with_borrow(|now| now.store(on, std::sync::atomic::Ordering::Release));
}
/// This thread closes when the test sets `on`, whatever it is doing.
#[cfg(test)]
fn closes_with(on: Arc<std::sync::atomic::AtomicBool>) {
    CLOSING.set(on)
}
/// Bareed closes or restarts: background work gives up, and no new one starts.
fn stopping() -> bool {
    updating() || closing()
}

/// The folder of the open profile.
fn profile_root() -> Option<PathBuf> {
    DB.with(|db| db.try_borrow().ok()?.as_ref().map(|s| s.root.clone()))
}

/// Puts a change on the durable list, so that it survives a restart, and returns its ID there.
/// `None` for what only the server can do while the user works offline already: that fails at
/// once, and must not come back by surprise later.
fn list_durable(s: &store::Store, account: &str, request: &Value) -> Result<Option<String>> {
    if connectivity::POLICY.paused() && jobs::needs_connection(s, account, request)? {
        return Ok(None);
    }
    s.enqueue_pending_action(account, request).map(Some)
}

/// Whether a job for a form changes nothing yet, so that closing the form can stop it.
fn only_looks_up(request: &Value) -> bool {
    let body = &request["body"];
    match request["op"].as_str() {
        Some(
            "autoconfig" | "detect-bridge" | "auto-replies-read" | "rule-preview"
            | "local-rule-preview" | "sweep-preview" | "inspect-backup" | "recover-list"
            | "people-directory" | "directory-members",
        ) => true,
        // A sign-in in the browser has its own way to stop.
        Some("account") => body["google"] != true && body["provider"] != "outlook",
        Some("exchange") => matches!(
            body["action"].as_str(),
            Some("calendars" | "calendar" | "mailbox" | "read" | "groups" | "message" | "schedule")
        ),
        _ => false,
    }
}

fn mutates(op: &str) -> bool {
    !matches!(
        op,
        "sync"
            | "organizer-periodic"
            | "calendar-master"
            | "calendar-range"
            | "people-directory"
            | "directory-members"
            | "refresh-organizer"
            | "categories-sync"
            | "auto-replies-read"
            | "check-invitation"
            | "autoconfig"
            | "detect-bridge"
            | "download-attachments"
            | "open-attachment"
            | "message-source"
            | "message-details"
            | "sweep-preview"
            | "local-rule-preview"
            | "rule-check"
            | "save-attachment"
            | "print-message"
            | "print-conversation"
            | "print-calendar"
            | "export-markdown"
            | "folder-check"
            | "folder-properties"
    )
}
/// Whether the server rules are only listed, without anybody waiting for that.
fn refreshes_server_rules(request: &Value) -> bool {
    request["op"] == "server-rules" && request["backgroundRefresh"] == true
}
/// `mutates`, also for an operation that changes something only sometimes.
fn mutates_request(request: &Value) -> bool {
    let lists = request["op"] == "server-rules" && request["change"]["kind"] == "list";
    request["op"].as_str().is_some_and(mutates) && !lists && !refreshes_server_rules(request)
}

struct Pending;
impl Pending {
    fn new() -> Self {
        PENDING.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self
    }
}
impl Drop for Pending {
    fn drop(&mut self) {
        PENDING.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}
/// Counts the jobs of drafts that run now.
static COMPOSE_RUNNING: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
struct ComposeRunning;
impl ComposeRunning {
    fn new() -> Self {
        COMPOSE_RUNNING.fetch_add(1, std::sync::atomic::Ordering::AcqRel);
        Self
    }
}
impl Drop for ComposeRunning {
    fn drop(&mut self) {
        COMPOSE_RUNNING.fetch_sub(1, std::sync::atomic::Ordering::AcqRel);
    }
}
/// A job of a draft that ended, and that the window does not know of yet.
struct ComposeDone {
    session_id: u64,
    op: String,
    account: String,
    autosave: bool,
    result: std::result::Result<Value, String>,
    pending: Pending,
}
static COMPOSE_DONE: Mutex<std::collections::VecDeque<ComposeDone>> =
    Mutex::new(std::collections::VecDeque::new());
fn compose_done() -> std::sync::MutexGuard<'static, std::collections::VecDeque<ComposeDone>> {
    COMPOSE_DONE
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner)
}
/// The window has gone, and the last save of the drafts is over: nobody hears of a job now.
static NOBODY_HEARS: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
/// Runs each job of a draft on a thread of its own, and tells the window when it ended.
fn compose_runner(ui: &Desktop) -> compose_pane::JobRunner {
    let weak = ui.as_weak();
    Rc::new(move |session_id, account, mut req, files, autosave| {
        let Some(store) = DB.with(|db| db.borrow().clone()) else {
            compose_pane::on_job_done(
                session_id,
                req["op"].as_str().unwrap_or("draft"),
                autosave,
                Err(i18n::tr("Mailbox store is not open yet.").to_owned()),
            );
            return;
        };
        let op = req["op"].as_str().unwrap_or("draft").to_owned();
        if op == "send" && req["body"]["afterReply"].is_object() {
            req["replyOrder"] = json!(store::undo_order());
        }
        // Include compose writes in main's pending-write accounting (Pending + writes_pending).
        let pending_guard = Pending::new();
        with_state(|w| w.writes_pending += 1);
        let weak = weak.clone();
        let running = ComposeRunning::new();
        std::thread::spawn(move || {
            let _held = files;
            let _hold = store.holders.hold(holders::Holder::BackgroundTask);
            let result = run_job(&op, || jobs::execute(&store, &account, req)).map_err(|e| {
                compose_pane::note(&format!(
                    "a save or send failed: {}",
                    failure_kind(e.as_ref())
                ));
                e.to_string()
            });
            compose_done().push_back(ComposeDone {
                session_id,
                op,
                account,
                autosave,
                result,
                pending: pending_guard,
            });
            drop(running);
            // Usually told by the event loop. At the end of the session it
            // stands still or is over, and `keep_drafts_now` tells it instead.
            if weak
                .upgrade_in_event_loop(|ui| tell_compose_done(&ui))
                .is_err()
                && NOBODY_HEARS.load(std::sync::atomic::Ordering::Acquire)
            {
                compose_done().clear();
            }
        });
    })
}
/// What went wrong with a job of a draft, for the log. The error itself can name a file or
/// an address, so only its kind and texts that are always the same are told.
fn failure_kind(error: &(dyn std::error::Error + 'static)) -> &'static str {
    if error.is::<rocksdb::Error>() {
        return "the mailbox database refused it";
    }
    if error.is::<std::io::Error>() {
        return "local storage refused it";
    }
    let text = error.to_string();
    for known in [
        "Account not found",
        "Draft no longer exists.",
        store::STALE_DRAFT,
        "Malformed draft.",
        "Background task failed unexpectedly.",
    ] {
        if text == i18n::tr_str(known) {
            return known;
        }
    }
    "another reason, which the window shows"
}
#[test]
fn the_log_tells_why_a_draft_was_not_saved_and_nothing_private() {
    let _lang = i18n::test_support::ScopedLang::new(i18n::Lang::Ar);
    let gone = store::terminal_err(i18n::tr("Account not found"));
    assert_eq!(failure_kind(gone.as_ref()), "Account not found");
    let private: Box<dyn std::error::Error> = "Cannot reach ann@example.test".into();
    assert!(!failure_kind(private.as_ref()).contains("ann"));
    let path: Box<dyn std::error::Error> = std::io::Error::other("/home/ann/mail").into();
    assert_eq!(failure_kind(path.as_ref()), "local storage refused it");
}
/// Tells the window about the jobs of drafts that ended, in their order.
fn tell_compose_done(ui: &Desktop) {
    loop {
        // The lock is not held while the window is told: that can start the next job.
        let next = compose_done().pop_front();
        let Some(ComposeDone {
            session_id,
            op,
            account,
            autosave,
            result,
            pending,
        }) = next
        else {
            return;
        };
        if result.as_ref().map_or(true, |v| v["error"].is_string()) {
            SAVE_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Release);
        }
        drop(pending);
        with_state(|w| {
            w.writes_pending = w.writes_pending.saturating_sub(1);
            if let Ok(v) = &result {
                if let (Some(id), Some(rev)) = (
                    v["id"].as_str().or_else(|| v["draftId"].as_str()),
                    v["revision"].as_u64(),
                ) {
                    w.draft_written(id, rev);
                }
                if op == "signature" {
                    w.account_setting_saved(&account, &op, v, ui);
                }
                if op == "send" && v["undoSend"] == true {
                    w.register_undo_send(v, chrono::Utc::now(), ui);
                }
            }
            if op == "send" || !autosave {
                let _ = w.refresh(ui);
            }
        });
        compose_pane::on_job_done(session_id, &op, autosave, result);
    }
}
/// The computer shuts down or the user signs out: every open draft goes to Drafts at
/// once, or gets a copy where the user is asked about it next. Whether nothing is missing
/// when this returns, after no longer than `left`.
fn keep_drafts_now(ui: &Desktop, left: Duration) -> bool {
    keep_drafts_in(ui, compose_pane::Keep::here(), left)
}
fn keep_drafts_in(ui: &Desktop, place: compose_pane::Keep, left: Duration) -> bool {
    file_search::make_way();
    // The thread that reads files may not come to say so itself. After
    // `make_way` it begins no other.
    if let Some(store) = DB.with(|db| db.try_borrow().ok().and_then(|db| db.clone())) {
        let _ = store.reading_ended();
    }
    // In the middle of a command, the last automatic save is what is left.
    // To wait does not help: that command is further down on this same thread, and goes on
    // only after this returns. Windows asks a second time.
    if STATE.with(|cell| cell.try_borrow_mut().is_err()) {
        compose_pane::note("a command of the app was still running");
        return false;
    }
    compose_pane::keep_for_shutdown(
        place,
        left,
        || COMPOSE_RUNNING.load(std::sync::atomic::Ordering::Acquire) != 0,
        || tell_compose_done(ui),
    )
}
/// Shows how the user likes to write in Settings, and uses it from now on.
fn show_writing(ui: &Desktop, w: signature::Writing) {
    ui.set_writing_font(w.font.as_str().into());
    ui.set_writing_size(i32::from(w.size));
    ui.set_writing_plain(w.plain);
    ui.set_writing_reply_all(w.reply_all);
    ui.set_writing_own_window(w.own_window);
    compose_pane::signing::set_writing(w);
}
/// `writing` with the one setting the Settings page changed.
fn changed_writing(mut writing: signature::Writing, key: &str, value: &str) -> signature::Writing {
    let on = value == "1";
    match key {
        "font" => writing.font = value.to_owned(),
        "size" => writing.size = value.parse().unwrap_or(0),
        "plain" => writing.plain = on,
        "reply-all" => writing.reply_all = on,
        "own-window" => writing.own_window = on,
        _ => {}
    }
    signature::Writing::parse(&serde_json::to_string(&writing).unwrap_or_default())
}
fn pending_writes() -> bool {
    PENDING.load(std::sync::atomic::Ordering::Acquire) != 0
        // In the middle of a command nobody can tell.
        || STATE.with(|c| c.try_borrow().map_or(true, |w| w.as_ref().is_some_and(|w| w.writes_pending != 0)))
}
#[derive(Clone)]
struct SettingsSender(mpsc::Sender<(String, Pending)>);
impl SettingsSender {
    fn send(&self, value: String) -> std::result::Result<(), mpsc::SendError<(String, Pending)>> {
        self.0.send((value, Pending::new()))
    }
}
struct Work {
    pending: Option<Pending>,
    /// Set while this job writes a file the user asked for with "Save as".
    saving: Option<leaving::FileSave>,
    sign_in: Option<jobs::SignIn>,
    account: String,
    view: u64,
    form: u64,
    request: Value,
    /// Optimistic category toggle to revert if the job is rejected or fails.
    category_toggle: Option<workspace::CategoryToggle>,
    /// Stops this job, also while it waits: a sync, or what an open form looks up.
    cancel: Option<message_view::Cancellation>,
    /// For a sync: `Workspace::sync_generation` when it started.
    sync_gen: u64,
    /// Files picked for the message being saved or sent: held until the job
    /// is done with them, even if the form closes first.
    _files: Vec<Arc<attachments::Picked>>,
}
#[derive(Clone)]
struct WorkQueues {
    sign_in: mpsc::SyncSender<Work>,
    local: mpsc::SyncSender<Work>,
    provider: mpsc::SyncSender<Work>,
    /// Syncs and what timers start. It can take minutes, and nobody waits for it.
    background: mpsc::SyncSender<Work>,
    inspect: mpsc::SyncSender<Work>,
    toggles: mpsc::SyncSender<Work>,
}
impl WorkQueues {
    fn submit(&self, mut work: Work, provider: &str) -> bool {
        // All queues, including the scheduler and follow-up moves, converge here.
        work.pending = mutates_request(&work.request).then(Pending::new);
        if work.pending.is_none() && stopping() {
            return false;
        }
        // It changes nothing in the mailbox, but closing now would lose the file.
        work.saving = (work.request["op"] == "save-attachment").then(leaving::FileSave::writing);
        if work.request["op"] == "send" && work.request["body"]["afterReply"].is_object() {
            work.request["replyOrder"] = json!(store::undo_order());
        }
        if work.cancel.is_none()
            && matches!(
                work.request["op"].as_str(),
                Some("sync" | "refresh-organizer")
            )
        {
            work.cancel = profile_root().map(|root| jobs::sync_token(&root, &work.account));
        }
        if work.sign_in.is_some() {
            return self.sign_in.try_send(work).is_ok();
        }
        // Sending takes the network, however long: it must not hold up clicks.
        let sends =
            work.request["op"] == "run-rule-now" && work.request["body"]["confirmSends"] == true;
        // Preserve click order even when provider workers finish out of order.
        if !sends
            && (work.category_toggle.is_some()
                || matches!(
                    work.request["op"].as_str(),
                    Some(
                        "mail"
                            | "conversation"
                            | "selection"
                            | "undo-mail"
                            | "sweep"
                            | "cleanup-folder"
                            | "run-rule-now"
                            | "ignore-conversation"
                            | "run-step"
                    )
                ))
        {
            return self.toggles.try_send(work).is_ok();
        }
        if matches!(
            work.request["op"].as_str(),
            Some("message-source" | "message-details")
        ) {
            return self.inspect.try_send(work).is_ok();
        }
        let network = match work.request["op"].as_str() {
            Some("organizer-periodic") => true,
            Some("organizer-tools") => matches!(
                work.request["body"]["action"].as_str(),
                Some("import" | "sync-notes" | "transfer")
            ),
            Some(
                "flush-moves" | "archive-inbox" | "due" | "undo-send-commit" | "schedule-change"
                | "outbox-retry" | "outbox-edit" | "account" | "autoconfig" | "detect-bridge"
                | "sync" | "refresh-organizer" | "calendar-source" | "exchange"
                | "resolve-conflict" | "server-rules" | "server-rules-batch" | "sweep-server"
                | "undo-server-rule" | "run-rule-now" | "rule-check" | "check-invitation"
                | "auto-replies-read" | "auto-replies" | "people-directory" | "directory-members",
            ) => true,
            // Copying server rules reads them from the server again first.
            Some("import-server-rules") => true,
            // Updating a linked copy reads its server rule again first.
            Some("update-rule-copy") => true,
            Some(
                "categories-create" | "categories-recolor" | "categories-rename"
                | "categories-delete" | "categories-sync" | "event-categories",
            ) => provider == "outlook",
            Some(
                "copy-message"
                | "proton-purge"
                | "ribbon-delete"
                | "remove-account"
                | "backup-and-remove-account"
                | "backup-account"
                | "inspect-backup"
                | "restore-backup"
                | "report-phishing"
                | "mark-folder-read"
                | "recover-deleted"
                | "recover-list",
            ) => true,
            Some("folder-rename" | "folder-delete" | "folder-move" | "folder-copy") => {
                provider != "local"
            }
            Some("draft" | "print-message" | "print-conversation" | "export-markdown") => {
                provider == "proton-native"
            }
            Some("classification-override") => provider == "outlook",
            Some(
                "send"
                | "folder"
                | "item"
                | "remove-item"
                | "series-remove"
                | "series-split"
                | "download-attachments"
                | "rsvp",
            ) => provider != "local",
            _ => false,
        };
        if work.request["op"] == "due" {
            // Submissions and completion callbacks both run on the UI thread.
            // A full channel leaves the request in the timer's local queue.
            return DUE_IN_FLIGHT.with(|pending| {
                let mut pending = pending.borrow_mut();
                if pending.contains(&work.account) {
                    return true;
                }
                let account = work.account.clone();
                if self.background.try_send(work).is_err() {
                    return false;
                }
                pending.insert(account);
                true
            });
        }
        let background = matches!(
            work.request["op"].as_str(),
            Some(
                "sync"
                    | "refresh-organizer"
                    | "organizer-periodic"
                    | "flush-moves"
                    | "check-invitation"
            )
        ) || refreshes_server_rules(&work.request)
            || network && work.view == u64::MAX && work.pending.is_none();
        let queue = if background {
            &self.background
        } else if network {
            &self.provider
        } else {
            &self.local
        };
        queue.try_send(work).is_ok()
    }
}
/// Checks the rule in the open editor. The check ends with the editor.
fn rule_check_work(w: &Workspace, request: Value, form: u64) -> Work {
    Work {
        pending: None,
        saving: None,
        sign_in: None,
        account: store::val(&request, "/account"),
        view: w.view_version,
        form,
        request,
        category_toggle: None,
        cancel: Some(w.form_job()),
        sync_gen: 0,
        _files: vec![],
    }
}
fn schedule_rule_check(
    timer: Rc<Timer>,
    weak: slint::Weak<Desktop>,
    queue: WorkQueues,
    form: u64,
    delay: Duration,
) {
    let timer_next = timer.clone();
    timer.start(TimerMode::SingleShot, delay, move || {
        if let Some(ui) = weak.upgrade() {
            let mut retry_delay = None;
            with_state(|w| {
                if form != w.form_version {
                    return;
                }
                if ui.get_busy() {
                    w.mark_pending_live_check();
                    retry_delay = Some(Duration::from_millis(500));
                    return;
                }
                let revision = w.rule_revision();
                match w.rule_check_step(revision, &ui) {
                    workspace::LiveCheck::Request(request) => {
                        queue.submit(rule_check_work(w, request, form), "imap");
                    }
                    workspace::LiveCheck::RetryAfter(wait) => {
                        retry_delay = Some(wait);
                    }
                    workspace::LiveCheck::Skip => {}
                }
            });
            if let Some(wait) = retry_delay {
                schedule_rule_check(timer_next.clone(), weak.clone(), queue.clone(), form, wait);
            }
        }
    });
}
thread_local! {
    static RECONCILE_TIMER: RefCell<Option<Rc<Timer>>> = const { RefCell::new(None) };
}
const CREATE_RECONCILE_TIMEOUT: Duration = Duration::from_secs(30);
fn schedule_reconcile_timeout(ui: &Desktop, account: String, token: u64) {
    let weak = ui.as_weak();
    let timer = RECONCILE_TIMER.with(|cell| {
        cell.borrow_mut()
            .get_or_insert_with(|| Rc::new(Timer::default()))
            .clone()
    });
    timer.start(TimerMode::SingleShot, CREATE_RECONCILE_TIMEOUT, move || {
        if let Some(ui) = weak.upgrade() {
            with_state(|w| {
                w.timeout_pending_create_reconcile(&account, token, &ui);
            });
        }
    });
}
const SERVER_RULE_STAYS: &str =
    "The messages are back, but the rule on the server stays on. Delete it in Rules.";
fn dispatch_server_refresh(
    ui: &Desktop,
    account: String,
    provider: String,
    view: u64,
    form: u64,
    request: Value,
) {
    let reconcile_token = request["reconcileToken"].as_u64();
    let undoes = request["op"] == "undo-server-rule";
    let submitted = if let Some((_, queue)) = RULE_CHECKER.with(|c| c.borrow().clone()) {
        queue.submit(
            Work {
                pending: None,
                saving: None,
                sign_in: None,
                account: account.clone(),
                view,
                form,
                request,
                category_toggle: None,
                cancel: None,
                sync_gen: 0,
                _files: vec![],
            },
            &provider,
        )
    } else {
        false
    };
    if !submitted {
        if undoes {
            ui.set_status(i18n::tr(SERVER_RULE_STAYS).into());
        }
        if let Some(tok) = reconcile_token {
            with_state(|w| {
                w.fail_pending_create_reconcile_for_token(&account, tok, "", ui);
            });
        }
    } else if let Some(token) = reconcile_token {
        schedule_reconcile_timeout(ui, account, token);
    }
}
fn reschedule_rule_check(ui: &Desktop, form: u64, delay: Duration) {
    let checker = RULE_CHECKER.with(|c| c.borrow().clone());
    if let Some((timer, queue)) = checker {
        schedule_rule_check(timer, ui.as_weak(), queue, form, delay);
    }
}
pub(crate) fn update_sign_in_countdown(ui: &Desktop, seconds: u64) {
    ui.set_sign_in_status(
        i18n::tr1(
            "Browser sign-in received. Checking your mailbox... {}s",
            &seconds,
        )
        .into(),
    );
    let once = i18n::tr("Browser sign-in received. Checking your mailbox...");
    if ui.get_sign_in_announcement().as_str() != once {
        ui.set_sign_in_announcement(once.into());
    }
}
fn form_hint(ui: &Desktop, editor: &'static str, sign_in: &'static str) {
    if ui.get_sign_in_status().is_empty() {
        ui.set_status(i18n::tr(editor).into());
    } else {
        ui.set_sign_in_status(i18n::tr(sign_in).into());
        ui.set_sign_in_announcement(i18n::tr(sign_in).into());
    }
}

fn close_hint(ui: &Desktop) {
    form_hint(
        ui,
        "Bareed is still saving the open form. Wait a moment.",
        "Choose Cancel to close the sign-in form before closing Bareed.",
    );
}

/// Quit in the app menu of macOS closes the main window as its close button
/// does, so the same questions are asked. A moment later: the menu is still in
/// use while it tells.
fn wire_quit(ui: &Desktop) {
    ui.set_app_menu(cfg!(target_os = "macos"));
    let weak = ui.as_weak();
    ui.on_ask_to_quit(move || {
        let weak = weak.clone();
        Timer::single_shot(Duration::ZERO, move || {
            if let Some(ui) = weak.upgrade() {
                leaving::request_exit(&ui);
            }
        });
    });
}

fn tray_ready() -> bool {
    #[cfg(windows)]
    {
        tray::ready()
    }
    #[cfg(unix)]
    {
        unix::TRAY_READY.load(std::sync::atomic::Ordering::Acquire)
    }
}

// Keep Slint's window and native handle alive for timers, shutdown and tray events.
fn close_to_tray(ui: &Desktop) {
    if tray_ready()
        && ui
            .window()
            .with_winit_window(|w| w.set_visible(false))
            .is_some()
    {
        ui.set_in_tray(true);
        tracing::debug!("window hidden in tray");
    } else {
        ui.set_status(
            i18n::tr("Tray unavailable. Bareed stays open. Choose Exit in Settings to quit.")
                .into(),
        );
    }
}

/// A question in the main window must not stay behind a draft's own window.
fn bring_forward(ui: &Desktop) {
    ui.set_in_tray(false);
    let _ = ui.window().with_winit_window(|w| w.set_visible(true));
    ui.window().set_minimized(false);
    let _ = ui.window().with_winit_window(|win| win.focus_window());
}

fn setup_hint(ui: &Desktop) {
    form_hint(
        ui,
        "Bareed Setup is waiting to update. Save or cancel the open editor.",
        "Bareed Setup is waiting to update. Finish sign-in or choose Cancel.",
    );
}

fn automatic_read(id: &str) -> Value {
    json!({"op":"mail","automatic":true,"id":id,"body":{"type":"mark read"}})
}

/// Shows the suggestions under the search box, and asks for the people that
/// fit what is typed.
fn look_up_people(w: &mut Workspace, ui: &Desktop) {
    let word = w.show_hints(ui);
    SEARCH_PEOPLE.with(|c| {
        if let Some(people) = c.borrow().as_ref() {
            match word {
                Some(word) => people.submit(w.current().id.clone(), 0, word),
                None => people.clear(),
            };
        }
    });
}

fn workspace_available(ui: &Desktop) -> bool {
    ui.get_form().is_empty() && !ui.get_cat_manage_open()
}

fn dispatch_held_invite_rsvp(
    send: &WorkQueues,
    w: &mut Workspace,
    ui: &Desktop,
    event_id: &str,
    response: &str,
) {
    if let Some((account, mut request)) = w.held_invite_rsvp_request(event_id, response) {
        request["account"] = json!(account);
        dispatch(send, w, ui, Ok(Some(request)));
    }
}

fn finish_exit_after_save(
    ui: &Desktop,
    way: workspace::Leave,
    failures: usize,
    started: std::time::Instant,
) {
    if leaving::waits() {
        // Closed once more meanwhile: that waits for the same, and goes on.
        leaving::stays();
        return;
    }
    if SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire) != failures
        || started.elapsed() > Duration::from_secs(30)
    {
        leaving::stays();
        compose_pane::surface_dirty_draft(way.account());
        ui.set_status(i18n::tr("Save failed").into());
        return;
    }
    match compose_pane::check_close_safety(way.account()) {
        // After "Close now" only the saves count.
        compose_pane::CloseSafety::ActiveWork
            if !leaving::cut_off() || compose_pane::running_jobs().saves =>
        {
            let weak = ui.as_weak();
            Timer::single_shot(Duration::from_millis(60), move || {
                if let Some(ui) = weak.upgrade() {
                    finish_exit_after_save(&ui, way, failures, started);
                }
            });
        }
        compose_pane::CloseSafety::ActiveWork | compose_pane::CloseSafety::Safe => {
            leaving::go_after_drafts(ui, way)
        }
        compose_pane::CloseSafety::UnsavedDrafts => {
            leaving::stays();
            compose_pane::surface_dirty_draft(way.account());
            ui.set_status(i18n::tr("Save or discard open drafts before closing Bareed.").into());
        }
    }
}

/// Asks for the certificate exported from Proton Mail Bridge. Only its place
/// is kept; the file is read when the account connects.
fn choose_bridge_certificate(ui: &Desktop) {
    if ui.get_busy() || ui.get_cat_manage_open() {
        return;
    }
    let mut form = None;
    with_state(|w| form = Some(w.form_version));
    let Some(form) = form else { return };
    let dialog = rfd::AsyncFileDialog::new()
        .set_title(i18n::tr("Choose the certificate exported from Bridge"))
        .add_filter(i18n::tr("Certificates"), &["pem", "cer", "crt"])
        .set_parent(&ui.window().window_handle())
        .pick_file();
    let weak = ui.as_weak();
    let mut panel = leaving::FileSave::opening();
    std::thread::spawn(move || {
        let file = attachments::block_on(dialog);
        panel.picked();
        tracing::info!(
            event = "bridge.certificate.choose",
            chosen = file.is_some(),
            "Certificate file window closed"
        );
        let Some(file) = file else { return };
        let path = file.path().display().to_string();
        let _ = weak.upgrade_in_event_loop(move |ui| {
            with_state(|w| w.bridge_certificate_picked(form, &path, &ui));
        });
    });
}

fn dispatch(sender: &WorkQueues, w: &mut Workspace, ui: &Desktop, req: Result<Option<Value>>) {
    let category_toggle = w.take_last_category_toggle();
    let asks_first = w.asks_first.take() == Some(w.form_version);
    match req {
        Ok(Some(request)) if request["op"] == "exit-save-drafts" => {
            let way = std::mem::take(&mut w.leaving);
            w.close_form(ui);
            let failures = SAVE_FAILURES.load(std::sync::atomic::Ordering::Acquire);
            compose_pane::save_all_dirty_for_close(way.account(), true);
            leaving::saves_drafts_first();
            // What comes next can ask again, and `w` is in use here.
            let (weak, started) = (ui.as_weak(), std::time::Instant::now());
            Timer::single_shot(Duration::ZERO, move || {
                if let Some(ui) = weak.upgrade() {
                    finish_exit_after_save(&ui, way, failures, started);
                }
            });
        }
        Ok(Some(request)) if request["op"] == "exit-app" => {
            // N12: recheck compose sessions right before final exit.
            let way = std::mem::take(&mut w.leaving);
            let safety = compose_pane::check_close_safety(way.account());
            if safety == compose_pane::CloseSafety::ActiveWork && !leaving::cut_off() {
                w.close_form(ui);
                compose_pane::surface_dirty_draft(way.account());
                ui.set_status(
                    i18n::tr(
                        "Wait for open drafts to finish saving or sending before closing Bareed.",
                    )
                    .into(),
                );
                return;
            }
            if safety == compose_pane::CloseSafety::UnsavedDrafts
                && request["allowUnsavedDrafts"] != true
            {
                w.close_form(ui);
                compose_pane::surface_dirty_draft(way.account());
                compose_pane::question_opens();
                w.leaving = way;
                w.confirm_exit_with_unsaved_drafts(ui);
                return;
            }
            w.close_form(ui);
            // The answer was to give the changes up.
            if way.account().is_none() {
                compose_pane::close_given_up();
                if !leaving::copies_are_gone(ui) {
                    return;
                }
            }
            match way.account() {
                Some(account) => compose_pane::close_account(account),
                None => compose_pane::close_all(),
            }
            leaving::go(ui, way);
        }
        Ok(Some(request)) => {
            let browser = request["op"] == "account"
                && (request["body"]["google"] == true || request["body"]["provider"] == "outlook");
            if browser && !w.begin_sign_in(ui) {
                return;
            }
            let form = w.form_version;
            let writes = matches!(
                request["op"].as_str(),
                Some("send" | "draft" | "schedule-change" | "outbox-edit" | "outbox-retry")
            );
            let saving_junk = request["op"] == "junk-senders";
            let saving_aliases = request["op"] == "aliases";
            let account = request["account"]
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| w.current().id.clone());
            if saving_junk && w.junk_saving.contains(&account) {
                ui.set_status(
                    i18n::tr("Wait for the previous Junk email settings save to finish.").into(),
                );
                return;
            }
            if saving_aliases && w.alias_saving.contains_key(&account) {
                ui.set_status(i18n::tr("Wait for the previous aliases save to finish.").into());
                return;
            }
            let pending_aliases: Option<Vec<String>> = saving_aliases.then(|| {
                request["body"]["aliases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect()
            });
            let work = Work {
                pending: None,
                saving: None,
                sign_in: w.sign_in.clone().filter(|_| browser),
                // A request may name another mailbox (Accounts page actions).
                account: account.clone(),
                view: w.view_version,
                form,
                category_toggle: category_toggle.clone(),
                cancel: (!ui.get_form().is_empty() && only_looks_up(&request))
                    .then(|| w.form_job()),
                sync_gen: w.sync_generation(&account),
                _files: if writes { w.held_files() } else { vec![] },
                request,
            };
            let category_account = work.request["op"]
                .as_str()
                .is_some_and(|op| op.starts_with("categories-"))
                .then(|| work.account.clone());
            let (sync_account, syncs) = (work.account.clone(), work.request["op"] == "sync");
            let cancelable = work.cancel.is_some();
            let bg_server_refresh = refreshes_server_rules(&work.request);
            let reconcile_token = work.request["reconcileToken"].as_u64();
            let resolves = work.request["op"] == "resolve-conflict";
            let server_list =
                work.request["op"] == "server-rules" && work.request["change"]["kind"] == "list";
            let list_gen = work.request["listGen"].as_u64();
            let lock_dismiss = (work.request["op"] == "exchange"
                && matches!(
                    work.request["body"]["action"].as_str(),
                    Some("send" | "mountCalendar" | "share" | "mount" | "unmount")
                ))
                || work.request["op"] == "server-rules"
                    && matches!(
                        work.request["change"]["kind"].as_str(),
                        Some("deactivate-and-delete" | "delete" | "toggle")
                    );
            let target_provider = w
                .accounts
                .iter()
                .find(|a| a.id == account)
                .map(|a| a.provider.clone())
                .unwrap_or_else(|| w.current().provider.clone());
            let mut work = work;
            if (work.request["op"]
                .as_str()
                .is_some_and(store::is_durable_action)
                || (work.request["op"] == "item" && work.request["kind"] == "calendar"))
                && work.request.get("_durableId").is_none()
            {
                let listed = DB.with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .and_then(|s| list_durable(s, &work.account, &work.request).ok())
                });
                match listed {
                    Some(Some(did)) => work.request["_durableId"] = serde_json::json!(did),
                    // Not listed, it could still run once the connection is back, and be lost.
                    Some(None) => {
                        if let Some(toggle) = &category_toggle {
                            w.revert_category_toggle(toggle, true, ui);
                        }
                        ui.set_status(i18n::tr("Working offline").into());
                        return;
                    }
                    None if work.request["kind"] == "calendar" => {
                        ui.set_status(i18n::tr("Could not queue the calendar change.").into());
                        return;
                    }
                    None => {}
                }
            }
            let is_remove_account = matches!(
                work.request["op"].as_str(),
                Some("remove-account" | "backup-and-remove-account")
            );
            let queued_calendar =
                work.request["kind"] == "calendar" && work.request["_durableId"].is_string();
            if !sender.submit(work, &target_provider) {
                if queued_calendar {
                    w.close_form(ui);
                    ui.set_status(i18n::tr("Calendar change queued.").into());
                    return;
                }
                if is_remove_account {
                    // Q1: unfreeze sessions if account-removal job failed to enqueue.
                    compose_pane::finish_account_removal(&account, false);
                }
                if let Some(toggle) = &category_toggle {
                    w.revert_category_toggle(toggle, true, ui);
                }
                if browser {
                    let _ = w.finish_sign_in(
                        form,
                        Err(i18n::tr("Could not start sign-in. Try again shortly.").to_owned()),
                        ui,
                    );
                } else if bg_server_refresh
                    && reconcile_token.is_some_and(|tok| {
                        w.fail_pending_create_reconcile_for_token(&account, tok, "", ui)
                    })
                {
                } else {
                    if server_list {
                        w.server_rule_load_not_dispatched(&account, list_gen, Some(ui));
                    }
                    if resolves {
                        ui.set_sync_resolving("".into());
                    }
                    ui.set_status(
                        i18n::tr("Background workers are busy. Try again shortly.").into(),
                    );
                }
            } else {
                if let Some(toggle) = category_toggle {
                    w.track_category_toggle(toggle);
                }
                if writes {
                    w.writes_pending += 1;
                }
                if saving_junk {
                    w.junk_saving.insert(account.clone());
                }
                if let Some(aliases) = pending_aliases {
                    w.begin_alias_save(&account, aliases);
                }
                if syncs {
                    w.sync_started(&sync_account, ui);
                }
                if let Some(account) = category_account {
                    w.category_ops.push(account);
                }
                if !bg_server_refresh {
                    if !ui.get_form().is_empty()
                        || (ui.get_cat_manage_open() && w.category_ops.contains(&w.current().id))
                    {
                        ui.set_busy(true);
                        ui.set_form_cancelable(cancelable);
                        if lock_dismiss && !ui.get_form().is_empty() {
                            ui.set_form_lock_dismiss(true);
                        }
                    }
                    if !browser {
                        ui.set_status(i18n::tr("Working...").into());
                    }
                } else if let Some(token) = reconcile_token {
                    schedule_reconcile_timeout(ui, account, token);
                }
            }
        }
        Err(e) => {
            if let Some(toggle) = &category_toggle {
                w.revert_category_toggle(toggle, true, ui);
            }
            if !asks_first || ui.get_form() != workspace::UNSAVED_DRAFTS {
                ui.set_status(e.to_string().into());
            }
        }
        _ => {}
    }
}
// One bounded job per account per turn. A restart picks up committed master
// edits even for local calendars and accounts without automatic sync.
fn rename_retry(
    error: &(dyn std::error::Error + 'static),
    attempts: u32,
) -> Option<std::time::Duration> {
    if error.downcast_ref::<store::TerminalError>().is_some() {
        return None;
    }
    Some(std::time::Duration::from_millis(250 << attempts.min(7)))
}

#[test]
fn rename_retry_is_bounded_and_stops_for_removed_accounts() {
    let transient: Box<dyn std::error::Error> = "busy".into();
    assert!(rename_retry(transient.as_ref(), 0) < rename_retry(transient.as_ref(), 1));
    assert_eq!(
        rename_retry(transient.as_ref(), 7),
        rename_retry(transient.as_ref(), u32::MAX)
    );
    for error in [
        "Account not found",
        categories::NEEDS_CONSENT,
        provider::oauth::EXPIRED,
    ] {
        let err = store::terminal_err(error);
        assert!(rename_retry(err.as_ref(), 0).is_none());
    }
}

fn wake_rename(
    pending: &mut std::collections::VecDeque<(String, std::time::Instant, u32)>,
    account: String,
) {
    pending.retain(|(a, _, _)| a != &account);
    pending.push_back((account, std::time::Instant::now(), 0));
}

#[test]
fn rename_trigger_wakes_backoff_without_duplicates() {
    let mut pending = std::collections::VecDeque::from([(
        "a".into(),
        std::time::Instant::now() + std::time::Duration::from_secs(30),
        7,
    )]);
    let connected = json!({"account":"a"});
    assert_eq!(reconnect_target("sync", &connected), None);
    assert_eq!(reconnect_target("account", &Value::Null), None);
    wake_rename(
        &mut pending,
        reconnect_target("account", &connected).unwrap().into(),
    );
    assert_eq!(pending.len(), 1);
    assert!(pending[0].1 <= std::time::Instant::now());
    assert_eq!(pending[0].2, 0);
}

fn rename_worker(store: Arc<store::Store>, weak: slint::Weak<Desktop>) -> mpsc::Sender<String> {
    let store = Arc::downgrade(&store);
    let (tx, rx) = mpsc::channel::<String>();
    std::thread::spawn(move || {
        use std::time::Instant;
        let mut pending = std::collections::VecDeque::<(String, Instant, u32)>::new();
        loop {
            for account in rx.try_iter() {
                wake_rename(&mut pending, account);
            }
            let now = Instant::now();
            let Some(index) = pending.iter().position(|(_, at, _)| *at <= now) else {
                let next = pending.iter().map(|(_, at, _)| *at).min();
                let account = match next {
                    Some(at) => match rx.recv_timeout(at.saturating_duration_since(now)) {
                        Ok(a) => a,
                        Err(mpsc::RecvTimeoutError::Timeout) => continue,
                        Err(_) => break,
                    },
                    None => match rx.recv() {
                        Ok(a) => a,
                        Err(_) => break,
                    },
                };
                wake_rename(&mut pending, account);
                continue;
            };
            let (account, _, attempts) = pending.remove(index).unwrap();
            let Some(store) = store.upgrade() else { break };
            let _hold = store.holders.hold(holders::Holder::CategoryRename);
            let _pending = Pending::new();
            if stopping() {
                pending.push_back((account, Instant::now() + Duration::from_secs(1), attempts));
                continue;
            }
            let result = jobs::execute(&store, &account, json!({"op":"continue-rename"}));
            if result.is_err() {
                SAVE_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Release);
            }
            let (status, done) = match result {
                Ok(v) if v.is_null() => continue,
                Ok(v) => {
                    let count = v["affected"].as_u64().unwrap_or(0);
                    if v["done"] == true {
                        (
                            i18n::tr_n(
                                "Category renamed. Updated {} message.",
                                "Category renamed. Updated {} messages.",
                                count as i64,
                            ),
                            true,
                        )
                    } else {
                        pending.push_back((account.clone(), Instant::now(), 0));
                        (
                            i18n::tr_n(
                                "Renaming category... Updated {} message.",
                                "Renaming category... Updated {} messages.",
                                count as i64,
                            ),
                            false,
                        )
                    }
                }
                Err(e) => {
                    let active = !matches!(store.category_rename_migration(&account), Ok(None));
                    let retry = active.then(|| rename_retry(e.as_ref(), attempts)).flatten();
                    if let Some(delay) = retry {
                        pending.push_back((
                            account.clone(),
                            Instant::now() + delay,
                            attempts.saturating_add(1),
                        ));
                    }
                    (
                        if active {
                            i18n::tr1("Category rename paused. {}", &e)
                        } else {
                            e.to_string()
                        },
                        retry.is_none(),
                    )
                }
            };
            let _ = weak.upgrade_in_event_loop(move |ui| {
                with_state(|w| {
                    if w.current().id == account && ui.get_form().is_empty() {
                        if done {
                            let _ = w.refresh(&ui);
                        }
                        ui.set_status(status.into());
                    }
                })
            });
        }
    });
    tx
}

fn reconnect_target<'a>(op: &str, result: &'a Value) -> Option<&'a str> {
    if op == "account" {
        result["account"].as_str()
    } else {
        None
    }
}

/// Parses a completed `"aliases"` worker reply into `(saved_aliases_and_version, error_message)`
/// so `workers` and tests share the exact same outcome logic on both normal and stale-form paths.
pub(crate) fn alias_save_outcome(
    result: &std::result::Result<Value, String>,
) -> (Option<(Vec<String>, u64)>, Option<&str>) {
    let saved = result
        .as_ref()
        .ok()
        .filter(|v| !v["error"].is_string())
        .and_then(|v| {
            let arr = v["aliases"].as_array()?;
            let aliases = arr
                .iter()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect::<Vec<_>>();
            let version = v["version"].as_u64().unwrap_or(0);
            Some((aliases, version))
        });
    let err_msg = match result {
        Err(e) => Some(e.as_str()),
        Ok(v) if v["error"].is_string() => v["error"].as_str(),
        _ => None,
    };
    (saved, err_msg)
}
// Account-scoped because removal can switch the visible mailbox mid-request.
fn finish_category_op(
    w: &mut Workspace,
    ui: &Desktop,
    account: &str,
    op: &str,
    failed: bool,
) -> bool {
    if !op.starts_with("categories-") {
        return !ui.get_cat_manage_open();
    }
    if let Some(i) = w.category_ops.iter().position(|a| a == account) {
        w.category_ops.swap_remove(i);
    }
    if w.current().id != account {
        return false;
    }
    if ui.get_cat_manage_open() {
        ui.set_busy(w.category_ops.contains(&w.current().id));
    }
    if failed {
        // Graph may have restored a different ID or removed the master.
        let _ = w.refresh(ui);
    }
    true
}

fn category_dialog_ready(ui: &Desktop) -> bool {
    ui.get_cat_manage_open() && !ui.get_busy()
}

fn finish_inspection(
    w: &Workspace,
    ui: &Desktop,
    account: &str,
    view: u64,
    form: u64,
    result: std::result::Result<Value, String>,
    source: Option<message_view::Source>,
) {
    if w.current().id != account || w.view_version != view || w.form_version != form {
        return;
    }
    ui.set_busy(false);
    match (result, source) {
        (Err(e), _) => ui.set_status(e.into()),
        (Ok(_), Some(source)) => {
            source.show(ui);
            if ui.get_export_source() {
                ui.set_export_source(false);
                ui.invoke_save_source(i18n::tr("Save as").into());
            }
        }
        (Ok(details), None) => message_view::show_details(ui, &details),
    }
}

/// What became of a mail sync, apart from what it found.
#[derive(Clone, Copy, PartialEq)]
enum SyncEnding {
    Cancelled,
    Offline,
    /// Another one held the mailbox.
    Busy,
    Done,
}
/// Shows how a sync ended. False: there is nothing more to say of it.
fn sync_ended(
    w: &mut Workspace,
    ui: &Desktop,
    account: &str,
    sync_gen: u64,
    ending: SyncEnding,
    result: &std::result::Result<Value, String>,
) -> bool {
    if w.sync_generation(account) != sync_gen {
        // It was stopped, and the title bar said so at once. What it shows by now is about
        // a newer sync. Only new mail that came all the same is worth telling.
        if let Ok(v) = result {
            announce(ui, w, account, &v["newMail"]);
        }
        return false;
    }
    match ending {
        SyncEnding::Cancelled => {
            w.sync_cancelled(account, ui);
            return false;
        }
        SyncEnding::Offline => {
            tracing::warn!(event = "sync.offline", "Mailbox sync went offline");
            w.sync_offline(account, ui);
            return false;
        }
        SyncEnding::Busy | SyncEnding::Done => {}
    }
    let busy = ending == SyncEnding::Busy;
    let sync_err = match result {
        Err(e) => Some(e.as_str()),
        Ok(v) => v["error"].as_str(),
    };
    if !busy {
        match sync_err {
            Some(err) => tracing::warn!(event = "sync.failed", error = err, "Mailbox sync failed"),
            None => tracing::info!(event = "sync.completed", "Mailbox sync completed"),
        }
    }
    w.sync_finished_with_error(account, (!busy).then_some(sync_err.is_none()), sync_err, ui);
    if !busy && w.current().id == account {
        if let Some(err) = sync_err {
            // Surface the failure reason even if the user clicked
            // another message or folder while foreground sync ran.
            if !ui.get_work_offline() && ui.get_form().is_empty() {
                ui.set_status(i18n::tr_str(err).into());
            }
        } else if ui.get_status().as_str() == i18n::tr("Reconnecting…")
            || ui.get_status().as_str() == i18n::tr("Offline. Choose Reconnect to retry sync.")
        {
            ui.set_status(ui.get_sync_state());
        }
    }
    true
}
/// The connection is paused: every sync ends, also those that wait for their turn.
fn pause_syncs(ui: &Desktop) {
    if let Some(root) = profile_root() {
        jobs::cancel_all_syncs(&root);
    }
    with_state(|w| w.stop_all_syncs(ui));
}

fn workers(
    renames: mpsc::Sender<String>,
    store: Arc<store::Store>,
    rx: mpsc::Receiver<Work>,
    weak: slint::Weak<Desktop>,
    count: usize,
) {
    let rx = Arc::new(Mutex::new(rx));
    for _ in 0..count {
        let renames = renames.clone();
        let rx = rx.clone();
        let store = Arc::downgrade(&store);
        let weak = weak.clone();
        std::thread::spawn(move || loop {
            let work = { rx.lock().unwrap_or_else(|e| e.into_inner()).recv() };
            let Ok(mut work) = work else { break };
            let Some(store) = store.upgrade() else { break };
            let _hold = store.holders.hold(match work.request["op"].as_str() {
                Some("sync") => holders::Holder::AccountSync,
                Some("server-rules" | "rule-check") => holders::Holder::ServerRules,
                _ => holders::Holder::BackgroundTask,
            });
            jobs::set_refresh_worker(work.pending.is_none());
            let scope = jobs::JobScope::enter(work.cancel.take());
            let op = store::val(&work.request, "/op");
            let request_id = store::val(&work.request, "/id");
            let reader_token = work
                .request
                .as_object_mut()
                .and_then(|fields| fields.remove("_readerToken"))
                .and_then(|token| token.as_u64());
            let auto_read_id = (op == "mail" && work.request["automatic"] == true)
                .then(|| store::val(&work.request, "/id"));
            let check_revision = work.request["revision"].as_u64();
            let server_op = (op == "server-rules").then(|| {
                let kind = store::val(&work.request, "/change/kind");
                let before = &work.request["change"]["before"];
                let source = if kind == "create" {
                    &work.request["change"]["patch"]
                } else {
                    before
                };
                // A Gmail filter is named by what it matches, never its ID.
                let label = workspace::server_rule_op_label(source);
                workspace::ServerRuleOp {
                    kind,
                    enabled: work.request["change"]["enabled"].as_bool(),
                    id: before["id"]
                        .as_str()
                        .or_else(|| before["ID"].as_str())
                        .unwrap_or_default()
                        .to_owned(),
                    label,
                    single_active: work.request["singleActive"] == true,
                    background: work.request["backgroundRefresh"] == true,
                    token: work.request["token"].as_u64(),
                    reconcile_token: work.request["reconcileToken"].as_u64(),
                    reconcile_gen: work.request["reconcileGen"].as_u64(),
                    list_gen: work.request["listGen"].as_u64(),
                }
            });
            let archive = work.request["body"]["archiveAll"] == true
                || work.request["body"]["action"]["archiveAll"] == true;
            let checked_message = store::val(&work.request, "/body/message");
            let range_request = (op == "calendar-range").then(|| work.request.clone());
            let calendar_save = op == "item" && work.request["kind"] == "calendar";
            let cancelled_meeting =
                op == "remove-item" && work.request["body"]["cancelNote"].is_string();
            let calendar_refresh = op == "refresh-organizer" && work.request["kind"] == "calendar";
            let people_change = matches!(
                op.as_str(),
                "import-contacts" | "item" | "remove-item" | "refresh-organizer"
            ) && work.request["kind"] == "people";
            // A panicking job still reports back, so its in-flight marks
            // (due timers, pending draft writes) are always released.
            let mut source = None;
            let result = run_job(&op, || {
                if op == "message-source" {
                    source = Some(jobs::message_source(
                        &store,
                        &work.account,
                        &store::val(&work.request, "/id"),
                    )?);
                    return Ok(Value::Null);
                }
                if let Some(attempt) = &work.sign_in {
                    let form = work.form;
                    return jobs::browser_connect(
                        &store,
                        work.request["body"].take(),
                        attempt,
                        |seconds| {
                            let _ = weak.upgrade_in_event_loop(move |ui| {
                                with_state(|w| {
                                    if w.form_version == form && w.sign_in.is_some() {
                                        update_sign_in_countdown(&ui, seconds);
                                    }
                                })
                            });
                        },
                    );
                }
                jobs::execute(&store, &work.account, work.request)
            });
            // Nothing is left to stop.
            drop(scope);
            let cancelled = result
                .as_ref()
                .is_err_and(|e| e.is::<jobs::SyncCancelled>());
            let resume = (op == "sync" || op.starts_with("categories-"))
                && store
                    .category_rename_migration(&work.account)
                    .ok()
                    .flatten()
                    .is_some();
            let reconnect = result.as_ref().ok().and_then(|v| reconnect_target(&op, v));
            let resume_account = reconnect
                .map(str::to_owned)
                .or_else(|| resume.then(|| work.account.clone()));
            // The job is done with the picked files, and with the file it wrote.
            drop(work._files);
            if let Some(saving) = work.saving {
                if result.as_ref().map_or(true, |v| v["error"].is_string()) {
                    saving.failed();
                }
            }
            // Which calendars failed a calendar refresh (none when it worked).
            let failing: Option<Vec<String>> = match &result {
                _ if !calendar_refresh => None,
                Ok(_) => Some(vec![]),
                Err(e) => e
                    .downcast_ref::<jobs::CalendarsFailed>()
                    .map(|f| f.ids.clone()),
            };
            let sync_busy = op == "sync"
                && (result
                    .as_ref()
                    .is_err_and(|e| e.downcast_ref::<jobs::SyncBusy>().is_some())
                    || result.as_ref().is_ok_and(|v| v["busy"] == true));
            #[cfg(windows)]
            if matches!(
                op.as_str(),
                "mail" | "sync" | "folder-step" | "ribbon-delete" | "remove-account"
            ) {
                // A background action may belong to a mailbox that is no longer visible.
                if let Ok(accounts) = store.accounts() {
                    tray::unread(
                        accounts
                            .iter()
                            .filter_map(|a| {
                                let inbox = a.folders.iter().find(|f| f.2 == "inbox")?;
                                a.folder_unread.get(&inbox.0).copied()
                            })
                            .sum(),
                    );
                }
            }
            let ending = if cancelled {
                SyncEnding::Cancelled
            } else if result.as_ref().is_err_and(|e| e.is::<jobs::Offline>()) {
                SyncEnding::Offline
            } else if sync_busy {
                SyncEnding::Busy
            } else {
                SyncEnding::Done
            };
            let result = result.map_err(|e| e.to_string());
            let (account, view, form, category_toggle) =
                (work.account, work.view, work.form, work.category_toggle);
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if work.pending.is_some() && !cancelled && result.as_ref().map_or(true, |v| v["error"].is_string()) {
                    SAVE_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Release);
                }
                drop(work.pending);
                if op == "due" {
                    due_finished(&account);
                }
                let mut resume_check: Option<(u64, Duration)> = None;
                let mut follow_up_refresh: Option<(String, String, u64, u64, Value)> = None;
                with_state(|w| {
                    if let Some(token) = reader_token {
                        let success = result.as_ref().is_ok_and(|v| !v["error"].is_string());
                        message_window::finished(token, success);
                        if success && workspace_available(&ui) && w.current().id == account && w.section == "Mail" {
                            let _ = w.refresh(&ui);
                        }
                        return;
                    }
                    if matches!(op.as_str(), "organizer-tools" | "organizer-periodic") {
                        if let Ok(v) = &result {
                            if let Some(display) = v["forecast"].as_str() {
                                ui.set_cal_forecast(display.into());
                            }
                            if !ui.get_work_offline() && (v["refreshSources"] == true || v["syncNotes"] == true) {
                                let target = if v["refreshSources"] == true { calendar::LOCAL } else { &account };
                                background(target, json!({"op":"organizer-periodic"}));
                            }
                            if v["conflicts"].as_u64().unwrap_or(0) > 0 && account == w.current().id {
                                ui.set_status(i18n::tr("Both versions of the note were saved.").into());
                            }
                        }
                        if op == "organizer-periodic" { return; }
                    }
                    if let Some(request) = range_request {
                        w.calendar_loaded(request, result.as_ref().is_ok_and(|v| !v["error"].is_string()), &ui);
                        return;
                    }
                    if let Some(read_id) = auto_read_id {
                        // A late completion must never close a form, clear Undo,
                        // or replace the status of a subsequent user command.
                        tracing::debug!(ok = result.is_ok(), "Automatic read completed");
                        let ok = result.as_ref().is_ok_and(|v| !v["error"].is_string());
                        let refresh_now = workspace_available(&ui)
                            && w.current().id == account
                            && w.section == "Mail";
                        let _ = w.finish_auto_read(&account, &read_id, ok, refresh_now, &ui);
                        if refresh_now {
                            if let Err(error) = result {
                                ui.set_status(error.into());
                            }
                        }
                        return;
                    }
                    if op == "rule-check" {
                        if w.form_version == form && w.view_version == view {
                            if w.rule_checked(check_revision, result, &ui) {
                                resume_check = Some((form, Duration::from_millis(500)));
                            }
                        }
                        return;
                    }
                    if work.sign_in.is_some() {
                        if let Some((acc, req)) = w.finish_sign_in(form, result, &ui) {
                            let provider = w
                                .accounts
                                .iter()
                                .find(|a| a.id == acc)
                                .map(|a| a.provider.clone())
                                .unwrap_or_default();
                            follow_up_refresh = Some((
                                acc,
                                provider,
                                w.view_version,
                                w.form_version,
                                req,
                            ));
                        }
                        return;
                    }
                    if cancelled && op == "refresh-organizer" {
                        if view != u64::MAX {
                            w.tell_sync_cancelled(&account, &ui);
                        }
                        return;
                    }
                    if op == "sync" && !sync_ended(w, &ui, &account, work.sync_gen, ending, &result) {
                        return;
                    }
                    if op == "check-invitation" {
                        // Quiet either way; a failed check is tried again next time
                        // the message is opened.
                        if result.is_err() {
                            w.invitation_checks.remove(&checked_message);
                        }
                        return;
                    }
                    if op == "junk-senders" {
                        w.junk_saving.remove(&account);
                    }
                    if op == "aliases" {
                        let (saved, err_msg) = alias_save_outcome(&result);
                        let stale_form = w.view_version != view || w.form_version != form;
                        w.finish_alias_save(
                            &account,
                            saved.as_ref().map(|(a, ver)| (a.as_slice(), *ver)),
                            stale_form,
                            err_msg,
                            &ui,
                        );
                    }
                    // The banner follows the saved or read setting at once.
                    if let Ok(v) = &result {
                        if people_change && !v["error"].is_string() {
                            w.purge_account_avatars(&account);
                            w.request_visible_avatars();
                            if w.current().id == account && w.section == "Calendar" {
                                let _ = w.refresh(&ui);
                            }
                        }
                        if matches!(op.as_str(), "remove-account" | "backup-and-remove-account") && !v["error"].is_string() && v["outboxChanged"] != true {
                            w.purge_account_avatars(&account);
                            // Its mail is gone: so are the previews of its files.
                            viewer_pane::close_account(&account);
                            message_window::close(Some(&account));
                            compose_pane::finish_account_removal(&account, true);
                            w.drop_undo_sends_for_account(&account, &ui);
                        } else if matches!(op.as_str(), "remove-account" | "backup-and-remove-account") {
                            // Q1: unfreeze compose sessions when removal failed or outbox changed.
                            compose_pane::finish_account_removal(&account, false);
                        }
                        if let Some(folder) = v["movedTo"].as_str() { w.remember_move(&account, folder); }
                        w.account_setting_saved(&account, &op, v, &ui);
                    } else if matches!(op.as_str(), "remove-account" | "backup-and-remove-account") {
                        // Q1: unfreeze compose sessions when remove-account returned Err.
                        compose_pane::finish_account_removal(&account, false);
                    }
                    // A background check that fails (offline, or a mailbox signed
                    // in before Bareed asked to manage automatic replies) stays quiet.
                    if op == "auto-replies-read" && view == u64::MAX {
                        return;
                    }
                    if matches!(op.as_str(), "send" | "draft" | "schedule-change" | "outbox-edit" | "outbox-retry") {
                        w.writes_pending = w.writes_pending.saturating_sub(1);
                        // The shown copy of this draft is stale from now on, even
                        // before the refreshed one arrives.
                        if let Ok(v) = &result {
                            let id = v["id"].as_str().or(v["draftId"].as_str()).unwrap_or("");
                            if let (false, Some(revision)) = (id.is_empty(), v["revision"].as_u64()) {
                                w.draft_written(id, revision);
                            }
                        }
                        // The form was cancelled while this save ran: show what was
                        // stored, so the next Edit starts from it.
                        if w.form_version != form && ui.get_form().is_empty() && w.current().id == account {
                            let _ = w.refresh(&ui);
                        }
                    }
                    if (matches!(op.as_str(), "snooze" | "wake") || archive
                        || op == "archive-inbox" && result.as_ref().is_ok_and(|v| v["messages"] != 0))
                        && result.is_ok() {
                        background(&account, json!({"op":"flush-moves"}));
                    }
                    if op == "undo-send-cancel" {
                        w.finish_undo_send_cancel(&account, result, &ui);
                        return;
                    }
                    if op == "undo-send-commit" {
                        w.finish_undo_send_commit(&account, &request_id, result, &ui);
                        return;
                    }
                    if op == "due" {
                        if let Ok(v) = &result {
                            if let Some(line) = v["notice"].as_str() {
                                with_banners(&ui, |list| {
                                    queue_banner(
                                        list,
                                        ReminderBanner {
                                            key: line.into(),
                                            line: line.into(),
                                            ..Default::default()
                                        },
                                    )
                                });
                            }
                            return;
                        }
                    }
                    if op == "sync" {
                        if let Ok(v) = &result {
                            announce(&ui, w, &account, &v["newMail"]);
                            // A background sync tells how many messages wait to
                            // be placed only when that changes, and only where
                            // the line is free; it's told again otherwise.
                            let quiet_view = view == u64::MAX && w.current().id == account && ui.get_form().is_empty();
                            if view != u64::MAX || quiet_view {
                                let unplaced = workspace::unplaced_changed(&mut w.unplaced_shown, &account, v);
                                if quiet_view {
                                    let rule_note = workspace::rule_sync_notice(v);
                                    let combined = match (unplaced, rule_note) {
                                        (Some(u), Some(r)) => Some(format!("{u} {r}")),
                                        (Some(u), None) => Some(u),
                                        (None, Some(r)) => Some(r),
                                        (None, None) => None,
                                    };
                                    if let Some(line) = combined {
                                        ui.set_status(line.into());
                                    }
                                }
                            }
                        }
                    }
                    let fresh_failure = failing.as_ref().is_none_or(|ids| {
                        WARNED.with(|warned| new_calendar_failures(&mut warned.borrow_mut(), &account, ids))
                    });
                    if view == u64::MAX {
                        if op == "mail" && workspace_available(&ui) {
                            if w.current().id == account && w.section == "Mail" {
                                let _ = w.refresh(&ui);
                            }
                            if let Ok(v) = &result {
                                if let Some(error) = v["error"].as_str() {
                                    ui.set_status(error.into());
                                }
                            }
                        }
                        if let Err(message) = result {
                            // A calendar that keeps failing warns once; Refresh shows it again.
                            let warn = op == "mail"
                                || (fresh_failure && !ui.get_work_offline() && w.current().id == account);
                            if warn && ui.get_form().is_empty() {
                                ui.set_status(i18n::tr_str(&message).into());
                            }
                        }
                        return;
                    }
                    if let Some(toggle) = &category_toggle {
                        let confirmed = result.as_ref().ok().filter(|v| !v["error"].is_string());
                        w.finish_category_toggle(&account, op == "event-categories", toggle, confirmed, &ui);
                    }
                    // A list dropped below is no longer loading; it loads again later.
                    if op == "server-rules" && ui.get_cat_manage_open() {
                        w.server_rule_load_not_started(
                            &account,
                            server_op.as_ref().and_then(|o| o.list_gen),
                        );
                    }
                    // Settle modal ownership before discarding stale view/form results.
                    if !finish_category_op(w, &ui, &account, &op, result.is_err()) {
                        return;
                    }
                    if matches!(op.as_str(), "rules-batch" | "server-rules-batch") {
                        w.finish_rule_batch(&account, result.map_err(|e| e.to_string()), &ui);
                        return;
                    }
                    if op == "import-server-rules" {
                        w.finish_rule_copy(&account, result.map_err(|e| e.to_string()), &ui);
                        return;
                    }
                    if matches!(op.as_str(), "update-rule-copy" | "rule-link") {
                        w.finish_rule_link(&account, result.map_err(|e| e.to_string()), &ui);
                        return;
                    }
                    if op == "server-rules" {
                        if let Some(refresh_req) = complete_server_rules_job(
                            w,
                            &ui,
                            &account,
                            view,
                            form,
                            server_op.as_ref(),
                            result,
                        ) {
                            let provider = w
                                .accounts
                                .iter()
                                .find(|a| a.id == account)
                                .map(|a| a.provider.clone())
                                .unwrap_or_default();
                            follow_up_refresh = Some((
                                account.clone(),
                                provider,
                                w.view_version,
                                w.form_version,
                                refresh_req,
                            ));
                        }
                        if !ui.get_busy() {
                            if let Some((_, f)) = w.take_pending_live_check() {
                                resume_check = Some((f, Duration::from_millis(250)));
                            }
                        }
                        return;
                    }
                    // The mail is back; the server rule of the same action goes
                    // next, whatever is on screen by now.
                    if let Some(change) = result.as_ref().ok().filter(|_| op == "undo-mail").map(|v| &v["serverUndo"]).filter(|c| c.is_object()) {
                        let provider = w.accounts.iter().find(|a| a.id == account).map(|a| a.provider.clone()).unwrap_or_default();
                        let request = json!({"op":"undo-server-rule","account":account,"change":change});
                        follow_up_refresh = Some((account.clone(), provider, w.view_version, w.form_version, request));
                    }
                    if op == "undo-server-rule" {
                        match result {
                            Ok(v) => {
                                w.undo_server_rule_done(&account, &v["serverRules"], &ui);
                                ui.set_status(store::val(&v, "/note").into());
                            }
                            Err(e) => ui.set_status(i18n::tr_fmt("The messages are back, but the rule on the server stays on. Delete it in Rules. {0}", &[&e]).into()),
                        }
                        return;
                    }
                    if let Ok(v) = &result {
                        if op != "organizer-tools" && v["folders"].is_array() {
                            w.folders_changed(&account, v);
                        }
                    }
                    if matches!(op.as_str(), "message-source" | "message-details") {
                        finish_inspection(w, &ui, &account, view, form, result, source);
                        return;
                    }
                    // The panel shows every mailbox, and stays while the view changes.
                    if op == "resolve-conflict" {
                        w.conflict_resolved(result, &ui);
                        let _ = w.refresh(&ui);
                        return;
                    }
                    // Removing a mailbox other than the one shown is still this view's action.
                    let other_account = matches!(op.as_str(), "organizer-tools" | "rule-preview" | "remove-account" | "backup-and-remove-account" | "backup-account" | "inspect-backup" | "restore-backup" | "signature" | "aliases" | "auto-replies" | "auto-replies-read" | "junk-senders");
                    if (w.current().id != account && !other_account)
                        || w.view_version != view
                        || w.form_version != form
                    {
                        return;
                    }
                    if !ui.get_cat_manage_open() {
                        ui.set_busy(false);
                    }
                    ui.set_form_cancelable(false);
                    if op == "exchange" {
                        w.finish_exchange(result, &ui);
                        return;
                    }
                    if op == "sweep-tab" {
                        return;
                    }
                    if op == "sweep-preview" {
                        if let Ok(v) = result {
                            w.finish_sweep_preview(v, &ui);
                        }
                        return;
                    }
                    if op == "local-rule-preview" {
                        if !ui.get_cat_manage_open() {
                            ui.set_busy(false);
                        }
                        match result {
                            Ok(v) => w.finish_local_rule_preview(v, &ui),
                            Err(e) => ui.set_status(e.into()),
                        }
                        return;
                    }
                    if op == "sweep-server" {
                        if !ui.get_cat_manage_open() {
                            ui.set_busy(false);
                        }
                        w.finish_sweep_server(&account, result, &ui);
                        return;
                    }
                    if op == "rule-preview" {
                        w.server_result(&account, result, &ui);
                        if !ui.get_busy() {
                            if let Some((_, f)) = w.take_pending_live_check() {
                                resume_check = Some((f, Duration::from_millis(250)));
                            }
                        }
                        return;
                    }
                    if !ui.get_busy() {
                        if let Some((_, f)) = w.take_pending_live_check() {
                            resume_check = Some((f, Duration::from_millis(250)));
                        }
                    }
                    if op == "schedule-change" || op == "outbox-edit" {
                        if result.as_ref().map_or(true, |v| v["error"].is_string()) {
                            w.close_form(&ui);
                            let _ = w.refresh(&ui);
                        } else if let Ok(v) = &result {
                            if v["edit"] == true && v["id"] == w.selected_id() {
                                timed::clear_schedule(&mut w.selected);
                                w.selected["revision"] = v["revision"].clone();
                                match w.command("Edit", &ui) {
                                    Ok(_) => {
                                        let msg = if op == "outbox-edit" {
                                            i18n::tr("Moved out of the Outbox. Bareed won't send it until you choose Send.")
                                        } else {
                                            i18n::tr("Schedule cancelled. Choose Send later to reschedule.")
                                        };
                                        compose_pane::set_active_status(msg);
                                        ui.set_status(msg.into());
                                    }
                                    Err(e) => ui.set_status(e.to_string().into()),
                                }
                                return;
                            }
                        }
                    }
                    if op == "autoconfig" {
                        w.autoconfig_done(result, &ui);
                        return;
                    }
                    if op == "detect-bridge" {
                        w.bridge_detected(result, &ui);
                        return;
                    }
                    if op == "account" {
                        match &result {
                            Ok(v) if v["bridgeCertificatePrompt"].is_object() => {
                                w.bridge_certificate_prompt(v, &ui);
                                return;
                            }
                            Err(e) if w.proton_refused(e, &ui) => return,
                            _ => {}
                        }
                    }
                    if op == "auto-replies" {
                        if let Ok(v) = &result {
                            if v["preview"].is_array() {
                                w.vacation_preview(&account, v, &ui);
                                return;
                            }
                        }
                    }
                    // Google may have taken the permission back since the sign-in was
                    // stored: only its answer tells, and only Reconnect helps.
                    if matches!(op.as_str(), "auto-replies" | "auto-replies-read")
                        && result.as_ref().is_err_and(|e| e == i18n::tr(autoreply::GMAIL_NEEDS_CONSENT))
                    {
                        w.offer_gmail_auto_replies_reconnect(&account, &ui);
                        return;
                    }
                    // Read before the form opens, so it shows the current setting.
                    if op == "auto-replies-read" {
                        match result {
                            Ok(v) => w.auto_replies_form(&account, &v["autoReplies"], &ui),
                            Err(e) => ui.set_status(e.into()),
                        }
                        return;
                    }
                    match result {
                        Err(e) => {
                            if op == "refresh-organizer" {
                                // What could be read was saved all the same.
                                let _ = w.refresh(&ui);
                            }
                            ui.set_status(e.into());
                        }
                        Ok(v) if v["error"].is_string() => {
                            if op == "outbox-retry" {
                                // The message stays in the Outbox; show what it says now.
                                let _ = w.refresh(&ui);
                                if v["protonKeyChanged"] == true {
                                    w.confirm_proton_key_change(&v, true, &ui);
                                    return;
                                }
                                let error = store::val(&v, "/error");
                                let line = if v["retry"] == true {
                                    i18n::tr1("Still can't send. The message stays in the Outbox and Bareed will try again. {}", &error)
                                } else {
                                    error
                                };
                                ui.set_status(line.into());
                                return;
                            }
                            if op == "send" && v["protonKeyChanged"] == true {
                                if let Some(id) = v["draftId"].as_str() {
                                    w.failed_draft(id, v["revision"].as_u64());
                                }
                                let _ = w.refresh(&ui);
                                w.confirm_proton_key_change(&v, false, &ui);
                                return;
                            }
                            if op == "send" && v["uncertain"] == true {
                                w.close_form(&ui);
                                let _ = w.refresh(&ui);
                            } else if let Some(id) = v["draftId"]
                                .as_str()
                                .filter(|_| matches!(op.as_str(),"send"|"draft") && !ui.get_form().is_empty())
                            {
                                w.failed_draft(id, v["revision"].as_u64());
                            }
                            ui.set_status(store::val(&v, "/error").into());
                        }
                        // Opening, saving and downloading files leave any open form alone.
                        Ok(v) if v["message"].is_string() => {
                            ui.set_status(store::val(&v, "/message").into());
                            if op == "download-attachments" {
                                let _ = w.refresh(&ui);
                            }
                        }
                        Ok(v) if matches!(op.as_str(), "remove-account" | "backup-and-remove-account") && v["outboxChanged"] == true => {
                            w.confirm_remove_account(&account, v["outbox"].as_u64().unwrap_or(0), &ui);
                        }
                        Ok(v) if op == "run" && v["needsConfirm"] == true => {
                            w.confirm_rule_sends(
                                &store::val(&v, "/folder"),
                                v["sendCount"].as_u64().unwrap_or(0) as usize,
                                v["alreadySent"].as_u64().unwrap_or(0) as usize,
                                &ui,
                            );
                        }
                        Ok(v) if op == "organizer-tools" && v["panel"].is_string() => w.organizer_panel(&account, v, &ui),
                        Ok(v) if op == "calendar-master" => w.edit_calendar_master(v, &ui),
                        Ok(v) if op == "people-directory" => w.show_directory(v, &ui),
                        Ok(v) if op == "directory-members" => w.show_members(&v, &ui),
                        Ok(v) if matches!(op.as_str(), "run-rule-now" | "rule") && v["confirmSends"] == true => {
                            w.confirm_rule_sends_for_rule(
                                &store::val(&v, "/ruleId"),
                                &store::val(&v, "/folder"),
                                v["includeSubfolders"] == true,
                                &store::val(&v, "/readFilter"),
                                &v["ids"],
                                v["sendCount"].as_u64().unwrap_or(0) as usize,
                                v["alreadySent"].as_u64().unwrap_or(0) as usize,
                                &ui,
                            );
                        }
                        Ok(v) => {
                            if v["continuing"] == true {
                                w.close_category_dialog(&ui);
                            }
                            if !op.starts_with("categories-") {
                                w.close_form(&ui);
                            }
                            if op == "recover-list"
                                || (op == "recover-deleted"
                                    && v["items"].as_array().is_some_and(|a| !a.is_empty()))
                            {
                                w.recover_choices(&v, &ui);
                            }
                            if op == "cleanup-preview" {
                                w.cleanup_choices(&v, &ui);
                            }
                            if op == "send" && v["undoSend"] == true {
                                w.register_undo_send(&v, chrono::Utc::now(), &ui);
                            }
                            ui.set_show_undo(v["undoable"] == true);
                            if v["undoable"] == true {
                                w.deleted_search = None;
                            }
                            let result = w.refresh(&ui);
                            let note = v["note"].as_str().filter(|s| !s.is_empty());
                            let status = if matches!(op.as_str(), "send" | "draft" | "schedule-change" | "outbox-edit" | "outbox-retry") {
                                format_submit_status(&op, &w.current().provider, &v)
                            } else if let Some(note) = note {
                                note.to_owned()
                            } else {
                                match op.as_str() {
                                    "read-receipt" => i18n::tr("Read receipt submitted.").to_owned(),
                                    "mailbox-preferences" => i18n::tr("Mailbox settings saved.").to_owned(),
                                    "sender-identity" => i18n::tr("Sender name saved.").to_owned(),
                                    "sync" => workspace::sync_status(&v),
                                    "refresh-organizer" => i18n::tr("Sync complete.").to_owned(),
                                    "account" => i18n::tr("Account connected.").to_owned(),
                                    "remove-account" => {
                                        let base = v["notice"]
                                            .as_str()
                                            .map(i18n::tr_str)
                                            .unwrap_or_else(|| i18n::tr("Account removed from this computer.").to_owned());
                                        let note = security::handoff::notice(v["kept"] == true);
                                        format!("{base} {note}").trim_end().to_owned()
                                    }
                                    "backup-and-remove-account" => {
                                        let base = v["notice"]
                                            .as_str()
                                            .map(i18n::tr_str)
                                            .unwrap_or_else(|| i18n::tr("Backup verified and account removed from this computer.").to_owned());
                                        let note = security::handoff::notice(v["kept"] == true);
                                        format!("{base} {note}").trim_end().to_owned()
                                    }
                                    "backup-account" => i18n::tr("Backup verified and saved.").to_owned(),
                                    "restore-backup" => {
                                        let outbox = v["outbox_to_drafts_count"].as_u64().unwrap_or(0);
                                        if outbox > 0 {
                                            i18n::tr("Backup restored. Unsent Outbox messages were restored as Drafts and were not sent.").to_owned()
                                        } else {
                                            i18n::tr("Backup restored.").to_owned()
                                        }
                                    }
                                    "proton-purge" => i18n::tr("Deleted permanently from Proton Mail.").to_owned(),
                                    "run" => {
                                        let matched = v["matched"].as_i64().unwrap_or(0);
                                        let sent = v["sent"].as_i64().unwrap_or(0);
                                        let paused = v["paused"].as_u64().unwrap_or(0);
                                        let skipped = v["skipped"].as_u64().unwrap_or(0);
                                        let retrying = v["retrying"].as_u64().unwrap_or(0);
                                        let mut line = i18n::tr_n(
                                            "{} message matched.",
                                            "{} messages matched.",
                                            matched,
                                        );
                                        if sent > 0 {
                                            line.push(' ');
                                            line.push_str(&i18n::tr_n(
                                                "Sent {} message.",
                                                "Sent {} messages.",
                                                sent,
                                            ));
                                        }
                                        if paused > 0 {
                                            line.push(' ');
                                            line.push_str(i18n::tr(
                                                "A rule was paused after reaching the hourly send limit.",
                                            ));
                                        }
                                        if skipped > 0 {
                                            line.push(' ');
                                            line.push_str(&i18n::tr_n(
                                                "{} rule send was skipped.",
                                                "{} rule sends were skipped.",
                                                skipped as i64,
                                            ));
                                        }
                                        if retrying > 0 {
                                            line.push(' ');
                                            line.push_str(&i18n::tr_n(
                                                "{} rule send is waiting to retry.",
                                                "{} rule sends are waiting to retry.",
                                                retrying as i64,
                                            ));
                                        }
                                        line
                                    }
                                    "resume-rule" => i18n::tr("Rule resumed.").to_owned(),
                                    "report-phishing" => i18n::tr("Phishing reported to Microsoft.").to_owned(),
                                    "undo-mail" => i18n::tr("Action undone.").to_owned(),
                                    "conversation" if v["undoable"] == true => i18n::tr("Saved.").to_owned(),
                                    "conversation" | "event-categories" => String::new(),
                                    "categories-create" => i18n::tr("Category created.").to_owned(),
                                    "categories-recolor" => i18n::tr("Category updated.").to_owned(),
                                    "categories-rename" if v["continuing"] == true => i18n::tr("Renaming category...").to_owned(),
                                    "categories-rename" => match v["affected"].as_u64().unwrap_or(0) {
                                        0 => i18n::tr("Category saved.").to_owned(),
                                        n => i18n::tr_n(
                                            "Category renamed and updated {} message.",
                                            "Category renamed and updated {} messages.",
                                            n as i64,
                                        ),
                                    },
                                    "categories-delete" => i18n::tr("Category deleted.").to_owned(),
                                    "categories-sync" => String::new(),
                                    "item" if calendar_save => i18n::tr("Event saved.").to_owned(),
                                    "remove-item" if cancelled_meeting => i18n::tr("Meeting cancelled.").to_owned(),
                                    "rsvp" => match v["response"].as_str() {
                                        _ if v["queued"] == true => i18n::tr("Your response is in the Outbox and goes when you're back online.").to_owned(),
                                        _ if v["proposed"] == true => i18n::tr("New time proposed to the organizer.").to_owned(),
                                        Some("remove") => i18n::tr("Removed from your calendar.").to_owned(),
                                        Some("decline") => i18n::tr("Meeting declined.").to_owned(),
                                        Some("tentativelyAccept") => i18n::tr("Answered tentatively.").to_owned(),
                                        _ => i18n::tr("Meeting accepted.").to_owned(),
                                    },
                                    "calendar-visibility" | "calendar-reminders" => String::new(),
                                    "signature" if v["removed"] == true => i18n::tr("Signature deleted.").to_owned(),
                                    "signature" => i18n::tr("Signature saved.").to_owned(),
                                    "aliases" => i18n::tr("Aliases saved.").to_owned(),
                                    "unsubscribe" | "junk-senders" | "sender" | "placement" => i18n::tr_str(&store::val(&v, "/status")),
                                    "auto-replies" if v["autoReplies"]["calendarIncomplete"] == true => i18n::tr("Replies were saved, but calendar changes may be incomplete. Check your calendar before trying again.").to_owned(),
                                    "auto-replies" => match v["autoReplies"]["status"].as_str() {
                                        Some("disabled") => i18n::tr("Automatic replies are off.").to_owned(),
                                        _ => i18n::tr("Automatic replies saved.").to_owned(),
                                    },
                                    "print-calendar" => store::val(&v, "/status"),
                                    "classification-override" => i18n::tr2(
                                        "Always moving {} to {}.",
                                        &bidi::safe_address(&store::val(&v, "/address")),
                                        &i18n::tr(if store::val(&v, "/classifyAs") == "other" { "Other" } else { "Focused" }),
                                    ),
                                    _ => i18n::tr("Saved.").to_owned(),
                                }
                            };
                            ui.set_status(
                                result.err().map(|e| e.to_string()).unwrap_or(status).into(),
                            );
                        }
                    }
                });
                if let Some((f, delay)) = resume_check {
                    reschedule_rule_check(&ui, f, delay);
                }
                if let Some((acc, prov, v, f, req)) = follow_up_refresh {
                    dispatch_server_refresh(&ui, acc, prov, v, f, req);
                }
            });
            if let Some(resume_account) = resume_account {
                let _ = renames.send(resume_account);
            }
        });
    }
}
pub(crate) fn complete_server_rules_job(
    w: &mut Workspace,
    ui: &Desktop,
    account: &str,
    view: u64,
    form: u64,
    server_op: Option<&workspace::ServerRuleOp>,
    result: std::result::Result<Value, String>,
) -> Option<Value> {
    let same_context = w.view_version == view && w.form_version == form;
    let is_bg = server_op.is_some_and(|o| o.background);
    let clearing_pending_create = is_bg
        && same_context
        && match &result {
            Ok(v) if v["notApplied"] != true && v["outcomeUnknown"] != true => {
                w.accepts_pending_create_reconcile_missing(account, server_op)
                    || w.pending_create_list_finds_rule(account, v)
            }
            _ => w.accepts_pending_create_reconcile_failure(account, server_op),
        };
    if (!is_bg || clearing_pending_create) && same_context && !ui.get_cat_manage_open() {
        ui.set_busy(false);
    }
    w.finish_server_rule(account, server_op, same_context, result, ui)
}
#[cfg(test)]
pub(crate) fn dispatch_for_test(
    w: &mut Workspace,
    ui: &Desktop,
    req: Result<Option<Value>>,
) -> Option<Value> {
    let (sign_in_tx, _) = mpsc::sync_channel(4);
    let (local_tx, _) = mpsc::sync_channel(4);
    let (provider_tx, provider_rx) = mpsc::sync_channel(4);
    let (background_tx, background_rx) = mpsc::sync_channel(4);
    let (inspect_tx, _) = mpsc::sync_channel(4);
    let (toggles_tx, _) = mpsc::sync_channel(4);
    let queues = WorkQueues {
        sign_in: sign_in_tx,
        local: local_tx,
        provider: provider_tx,
        background: background_tx,
        inspect: inspect_tx,
        toggles: toggles_tx,
    };
    dispatch(&queues, w, ui, req);
    provider_rx
        .try_recv()
        .or_else(|_| background_rx.try_recv())
        .ok()
        .map(|work| work.request)
}
fn shortcut_ignores_busy(ui: &Desktop, command: &str) -> bool {
    if !ui.get_busy() {
        return false;
    }
    if command != "Cancel" {
        return true;
    }
    if ui.get_mode() == "Rules" || ui.get_form_cancelable() {
        ui.get_form_lock_dismiss()
    } else {
        ui.get_sign_in_status().is_empty()
    }
}
pub(crate) fn handle_shortcut(
    ui: &Desktop,
    text: &str,
    ctrl: bool,
    shift: bool,
    alt: bool,
    typing: bool,
    on_submit: impl FnOnce(&str),
    on_shortcut: impl FnOnce(&str),
) -> slint::SharedString {
    let (mode, form, search) = (ui.get_mode(), ui.get_form(), ui.get_search());
    if ui.get_undo_send_visible()
        && form.is_empty()
        && !typing
        && !ui.get_help_open()
        && ctrl
        && !shift
        && !alt
        && shortcuts::arabic_key_to_latin(text) == "z"
    {
        on_shortcut("Undo");
        return "Undo".into();
    }
    use slint::Model;
    let reading = ui.get_mail_active()
        || ui.get_mail_chosen()
        || ui.get_mail_ring_doc() != 0
        || ui.get_compose_view().open
        || ui.get_cat_menu_open()
        || ui.get_mail_menu().row_count() > 0
        || ui.get_flyout().row_count() > 0
        || ui.get_folder_menu().row_count() > 0;
    let context = shortcuts::Context {
        mode: &mode,
        form: &form,
        typing,
        searching: !search.is_empty(),
        selecting: ui.get_list_checks(),
        help: ui.get_help_open(),
        mac: cfg!(target_os = "macos"),
    };
    let press = shortcuts::Press {
        text,
        ctrl,
        shift,
        alt,
    };
    let hours = matches!(ui.get_cal_view().as_str(), "day" | "work-week" | "week");
    let slot = hours
        .then(|| shortcuts::in_grid(&press, &context))
        .flatten();
    let Some(command) =
        slot.or_else(|| shortcuts::for_scheme(ui.get_shortcut_scheme(), press, &context, reading))
    else {
        return "".into();
    };
    // The draft pane keeps such keys itself. This holds when one gets past it.
    if ui.get_keys_in_draft() && !shortcuts::fits_a_draft(command) {
        return "".into();
    }
    match command {
        "Help" => ui.set_help_open(true),
        "Close help" => ui.set_help_open(false),
        "Zoom in" => {
            let next = (ui.get_mail_zoom() + 10).clamp(70, 200);
            ui.set_mail_zoom(next);
            pictures::mail::set_zoom(ui, next);
            ui.invoke_set_mail_zoom(next);
        }
        "Zoom out" => {
            let next = (ui.get_mail_zoom() - 10).clamp(70, 200);
            ui.set_mail_zoom(next);
            pictures::mail::set_zoom(ui, next);
            ui.invoke_set_mail_zoom(next);
        }
        "Reset zoom" => {
            ui.set_mail_zoom(100);
            pictures::mail::set_zoom(ui, 100);
            ui.invoke_set_mail_zoom(100);
        }
        // The window moves the focus to the search box, and opens its own account list.
        "Search" | "Switch account" => {}
        "Next pane" | "Previous pane" => {
            tracing::debug!(
                event = "a11y.pane_focus",
                reverse = command == "Previous pane"
            );
        }
        // A dialog busy with its last action ignores the keys, as its buttons do.
        // In Rules mode, and while the form only looks something up, Cancel remains
        // allowed unless form_lock_dismiss is set.
        "Cancel" | "Send" if shortcut_ignores_busy(ui, command) => {}
        "Cancel" | "Send" => on_submit(command),
        _ => on_shortcut(command),
    }
    command.into()
}
/// Tells the user about new mail when Bareed is not the window they are using.
fn announce(ui: &Desktop, w: &Workspace, account: &str, fresh: &Value) {
    let Some(fresh) = fresh.as_array().filter(|f| !f.is_empty()) else {
        return;
    };
    let focused = ui
        .window()
        .with_winit_window(|win| win.has_focus())
        .unwrap_or(false);
    if focused && !ui.window().is_minimized() {
        return;
    }
    let mailbox = w
        .accounts
        .iter()
        .find(|a| a.id == account)
        .map(|a| a.email.clone())
        .unwrap_or_default();
    let weak = ui.as_weak();
    let account = account.to_owned();
    let fresh = fresh.clone();
    std::thread::spawn(move || {
        for m in fresh {
            let target = alerts::target(&account, &m);
            let prefs = alerts::PREFS.read().unwrap_or_else(|e| e.into_inner());
            if prefs.quiet_now() || !prefs.enabled(&account, &target.folder, m["inbox"] == true) {
                continue;
            }
            let sound = prefs.mail_sound(&account);
            drop(prefs);
            let (from, text) = new_mail_text(&[m], &mailbox);
            let title = format!("{} · {}", from, bidi::safe_identity(&mailbox));
            let weak = weak.clone();
            let activate = move |action: String| {
                let target = target.clone();
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if matches!(action.as_str(), "open" | "reply" | "") {
                        bring_forward(&ui);
                    }
                    target.activate(&action, &ui);
                });
            };
            #[cfg(windows)]
            tray::mail(title, text, sound, activate);
            #[cfg(unix)]
            unix::mail(&title, &text, sound, activate);
        }
    });
}

/// How long the reminder thread waits for the window to confirm it showed a reminder.
const REMINDER_ACK: Duration = Duration::from_secs(5);
/// The window's reminder banners: one per reminder, oldest first, each
/// dismissed on its own (or all at once). Runs `f` on the list, on the UI thread.
fn with_banners<R>(
    ui: &Desktop,
    f: impl FnOnce(&slint::VecModel<ReminderBanner>) -> R,
) -> Option<R> {
    use slint::Model;
    let list = ui.get_reminders();
    list.as_any()
        .downcast_ref::<slint::VecModel<ReminderBanner>>()
        .map(f)
}
/// Retry the same delivery in place, even if its relative time changed.
fn queue_banner(list: &slint::VecModel<ReminderBanner>, banner: ReminderBanner) {
    use slint::Model;
    match list.iter().position(|row| row.key == banner.key) {
        Some(i) => list.set_row_data(i, banner),
        None => list.push(banner),
    }
}
/// Dismisses one banner; an index no longer shown changes nothing.
fn dismiss_banner(list: &slint::VecModel<ReminderBanner>, index: i32) {
    use slint::Model;
    if let Some(i) = usize::try_from(index)
        .ok()
        .filter(|i| *i < list.row_count())
    {
        list.remove(i);
    }
}
/// Dismisses every banner.
fn dismiss_banners(list: &slint::VecModel<ReminderBanner>) {
    list.set_vec(Vec::new());
}
/// Shows a reminder in the window's reminder banners, which stay visible over
/// open editors and dialogs, and returns only once the UI thread has added it
/// to the list (or false when the window is gone or did not answer within
/// `wait`). Call from a background thread: it waits for the UI thread.
fn show_reminder(
    ui: &slint::Weak<Desktop>,
    due: &reminders::Due,
    line: String,
    wait: Duration,
) -> bool {
    let due = due.clone();
    let (shown, ack) = mpsc::sync_channel(1);
    if ui
        .upgrade_in_event_loop(move |ui| {
            let banner = ReminderBanner {
                line: line.into(),
                key: due.key.into(),
                account: due.account.into(),
                event_id: due.event_id.into(),
                date: due
                    .start
                    .with_timezone(&chrono::Local)
                    .date_naive()
                    .to_string()
                    .into(),
                link: due.link.into(),
            };
            if with_banners(&ui, |list| queue_banner(list, banner)).is_some() {
                let _ = shown.send(());
            }
        })
        .is_err()
    {
        return false;
    }
    ack.recv_timeout(wait).is_ok()
}

/// Timer ticks (2 s each) between background calendar refreshes at least:
/// a calendar refresh reads every calendar, so it runs with the mail sync but
/// no more than every five minutes.
const CALENDAR_TICKS: u32 = 150;
/// The background work due at timer tick `clock`: every mailbox's mail sync
/// on the user's interval (`every` ticks, 0 for Refresh only), and each
/// Outlook mailbox's calendars as soon as Bareed first sees the mailbox (at
/// startup or when it is connected) and then with the mail sync, so
/// reminders follow meetings made, moved or cancelled elsewhere. Each is its
/// own job: a failing calendar never holds up mail. `accounts` are
/// (id, provider); `last_calendar` holds each mailbox's last calendar refresh
/// tick, so one mailbox's refresh never delays another's.
fn background_work(
    accounts: &[(String, String)],
    clock: u32,
    every: u32,
    last_calendar: &mut std::collections::HashMap<String, u32>,
) -> Vec<(String, Value)> {
    let mail = every > 0 && clock % every == 0;
    last_calendar.retain(|id, _| accounts.iter().any(|(a, _)| a == id));
    let mut work = vec![];
    if mail {
        work.extend(
            accounts
                .iter()
                .map(|(id, _)| (id.clone(), json!({"op":"sync"}))),
        );
    }
    for (id, _) in accounts
        .iter()
        .filter(|(_, provider)| provider == "outlook")
    {
        let due = match last_calendar.get(id) {
            None => true,
            Some(&last) => mail && clock.wrapping_sub(last) >= CALENDAR_TICKS,
        };
        if due {
            last_calendar.insert(id.clone(), clock);
            work.push((
                id.clone(),
                json!({"op":"refresh-organizer","kind":"calendar"}),
            ));
        }
    }
    work
}

/// Remembers which calendars of each mailbox failed their last background
/// refresh and says whether `failing` names one not reported yet, so a
/// calendar that stays unreachable warns once, not on every refresh. A
/// calendar that recovers is forgotten and warns again if it fails later.
fn new_calendar_failures(
    warned: &mut std::collections::HashMap<String, std::collections::HashSet<String>>,
    account: &str,
    failing: &[String],
) -> bool {
    let known = warned.entry(account.to_owned()).or_default();
    let fresh = failing.iter().any(|id| !known.contains(id));
    *known = failing.iter().cloned().collect();
    fresh
}

/// One message names its sender and subject; several are summed up.
fn new_mail_text(fresh: &[Value], mailbox: &str) -> (String, String) {
    let line = |m: &Value| {
        let from = store::val(m, "/from");
        let subject = store::val(m, "/subject");
        let subject = if bidi::strip_bidi_controls(&subject).trim().is_empty() {
            i18n::tr("(no subject)").to_owned()
        } else {
            bidi::safe_identity(&subject)
        };
        let from = if bidi::strip_bidi_controls(&from).trim().is_empty() {
            i18n::tr("Unknown sender").to_owned()
        } else {
            bidi::safe_sender_list(&from)
        };
        (from, subject)
    };
    if let [one] = fresh {
        return line(one);
    }
    let mut senders: Vec<String> = vec![];
    for m in fresh {
        let from = line(m).0;
        if !senders.contains(&from) {
            senders.push(from);
        }
    }
    let shown = senders.len().min(3);
    let joined = senders[..shown].join(i18n::tr(", "));
    let extra = senders.len() - shown;
    let text = if extra > 0 {
        let more = i18n::tr_n("and {} more", "and {} more", extra as i64);
        i18n::tr2("From {} {}", &joined, &more)
    } else {
        i18n::tr1("From {}", &joined)
    };
    let count = i18n::tr_n("{} new message", "{} new messages", fresh.len() as i64);
    let safe_mailbox = bidi::safe_address(mailbox);
    let title = if safe_mailbox.is_empty() {
        count
    } else {
        i18n::tr2("{} in {}", &count, &safe_mailbox)
    };
    (title, text)
}

/// Resolves the profile directory off the UI thread and opens the store at the
/// canonical path, returning both so callers (such as `update::bind`) receive
/// the resolved path without touching the filesystem before the window appears.
fn open_profile(raw_root: &std::path::Path, custom: bool) -> Result<(PathBuf, Arc<store::Store>)> {
    // The default profile has two managed components below the OS base.
    if !custom {
        security::checked(raw_root.parent().ok_or("Missing profile directory")?)?;
    }
    let resolved = attachments::canonical_path(&security::checked(raw_root)?)?;
    let store = Arc::new(store::Store::open_profile(&resolved, custom)?);
    jobs::recover_local_actions(&store)?;
    // What was unsaved when Bareed was ended by force, before anything shows the drafts.
    if store.restore_copies().is_err() {
        compose_pane::note("copies of unsaved drafts could not be read");
    }
    Ok((resolved, store))
}

fn wire_formatting(ui: &Desktop, database: impl Fn() -> Option<Arc<store::Store>> + 'static) {
    ui.on_selection(|a, b| with_state(|w| w.editor.selected(a, b)));
    ui.on_body_edited({
        let weak = ui.as_weak();
        move |text| {
            if let Some(ui) = weak.upgrade() {
                with_state(|w| {
                    w.edit_body(&text, &ui);
                    w.preview_version += 1;
                    ui.set_preview_blocks(workspace::model(vec![]));
                });
            }
        }
    });
    ui.on_format_text({
        let preview = compose::PreviewWorker::new();
        let weak = ui.as_weak();
        move |style, a, b, value| {
            let Some(ui) = weak.upgrade() else { return };
            with_state(|w| {
                if ui.get_busy() {
                    return;
                }
                w.preview_version += 1;
                w.edit_body(ui.get_editor_body().as_str(), &ui);
                ui.set_preview_blocks(workspace::model(vec![]));
                if style != "Preview" {
                    if let Err(e) = w.editor.format(&style, a, b, &value) {
                        ui.set_status(e.to_string().into());
                        return;
                    }
                }
                let Some(store) = database() else { return };
                let (form, version) = (w.form_version, w.preview_version);
                let draft = w.preview_draft(&ui);
                let files = w.held_files();
                let account = w.current().id.clone();
                let weak = ui.as_weak();
                preview.request(move || {
                    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                        compose::preview(&store, &account, draft, files).map_err(|e| e.to_string())
                    }))
                    .unwrap_or_else(|_| Err(i18n::tr("Could not prepare preview.").into()));
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        with_state(|w| {
                            if w.form_version != form || w.preview_version != version {
                                return;
                            }
                            match result {
                                Ok(blocks) => ui.set_preview_blocks(workspace::model(
                                    blocks.into_iter().map(pictures::Block::display).collect(),
                                )),
                                Err(e) => ui.set_preview_blocks(workspace::model(vec![
                                    pictures::Block::plain(e).display(),
                                ])),
                            }
                        })
                    });
                });
            });
        }
    });
}

fn launch_options(
    mut root: PathBuf,
    mut args: impl Iterator<Item = std::ffi::OsString>,
) -> Result<(PathBuf, bool, Option<String>, bool, Option<String>)> {
    let mut update_failed = false;
    let mut custom = false;
    let mut target = None;
    let mut cli_lang: Option<String> = None;
    while let Some(arg) = args.next() {
        if arg == "--open-mail" {
            let value = args.next().ok_or(crate::i18n::tr("Missing mail request"))?;
            if args.next().is_some() || target.is_some() || value.to_string_lossy().starts_with('-')
            {
                return Err(crate::i18n::tr("Invalid mail request").into());
            }
            target = launch_options(PathBuf::new(), std::iter::once(value))?.4;
            break;
        } else if arg == install_paths::UPDATE_FAILED {
            update_failed = true;
        } else if arg == "--data-dir" {
            custom = true;
            root = PathBuf::from(args.next().ok_or("Missing profile directory")?);
        } else if arg == "--lang" {
            cli_lang = Some(
                args.next()
                    .ok_or("Missing language code after --lang")?
                    .to_string_lossy()
                    .into_owned(),
            );
        } else if let Some(v) = arg.to_str().and_then(|s| s.strip_prefix("--lang=")) {
            cli_lang = Some(v.to_owned());
        } else {
            let value = arg
                .to_str()
                .ok_or(crate::i18n::tr("Invalid mail request"))?;
            if target.is_some() || value.starts_with('-') || value.len() > 65536 {
                return Err(crate::i18n::tr("Invalid mail request").into());
            }
            target = Some(if mail_files::is_link(value) {
                value.to_owned()
            } else {
                let path = std::path::absolute(value)?;
                if !path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("eml") || e.eq_ignore_ascii_case("msg"))
                {
                    return Err(crate::i18n::tr("Invalid mail request").into());
                }
                path.to_str()
                    .ok_or(crate::i18n::tr("Invalid mail file"))?
                    .to_owned()
            });
        }
    }
    Ok((root, custom, cli_lang, update_failed, target))
}

#[test]
fn update_failure_flag_is_not_a_profile_or_a_command() {
    let parse =
        |args: &[&str]| launch_options(PathBuf::new(), args.iter().map(std::ffi::OsString::from));
    assert_eq!(
        parse(&["--update-failed", "--data-dir", "test", "--lang=ar"]).unwrap(),
        (PathBuf::from("test"), true, Some("ar".into()), true, None)
    );
    assert!(!parse(&["--data-dir", "--update-failed"]).unwrap().3);
    assert!(parse(&["--update"]).is_err());
    assert_eq!(
        parse(&["--open-mail", "MAILTO:x@example.org"])
            .unwrap()
            .4
            .as_deref(),
        Some("MAILTO:x@example.org")
    );
    assert!(parse(&["--open-mail", "--viewer"]).is_err());
    assert!(parse(&["--open-mail", "x.eml", "--data-dir", "x"]).is_err());
    assert!(parse(&["x.msg.exe"]).is_err());
    assert!(parse(&["x.MSG"]).unwrap().4.unwrap().ends_with("x.MSG"));
}

#[test]
fn theme_hint_is_bounded_and_profile_specific() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    assert_eq!(theme_hint(root), None);
    for mode in ["Dark", "Light", "System"] {
        save_theme_hint(root, mode).unwrap();
        assert_eq!(theme_hint(root).as_deref(), Some(mode));
    }
    std::fs::write(root.join("theme.txt"), "System!").unwrap();
    assert_eq!(theme_hint(root), None);
}

fn open_after_update(
    root: &std::path::Path,
    custom: bool,
    failed: bool,
) -> Result<(PathBuf, Arc<store::Store>)> {
    let started = std::time::Instant::now();
    loop {
        match open_profile(root, custom) {
            Err(e)
                if failed
                    && started.elapsed() < Duration::from_secs(6)
                    && e.is::<rocksdb::Error>()
                    && e.to_string().to_ascii_lowercase().contains("lock") =>
            {
                std::thread::sleep(Duration::from_millis(100))
            }
            result => return result,
        }
    }
}

fn guard_open<T>(
    open: impl FnOnce() -> Result<T> + std::panic::UnwindSafe,
) -> std::result::Result<T, &'static str> {
    std::panic::catch_unwind(open)
        .map_err(|_| i18n::tr("Cannot open the mailbox database."))?
        .map_err(|e| {
            #[cfg(unix)]
            eprintln!("{}", startup_message(e.as_ref()));
            profile_message(e.as_ref())
        })
}

fn reveal_profile(ui: &Desktop) {
    if ui.window().is_visible() {
        return;
    }
    #[cfg(windows)]
    let frame = first_frame(ui);
    if ui.show().is_err() {
        let _ = slint::quit_event_loop();
        return;
    }
    #[cfg(windows)]
    {
        present_first_frame(ui, frame);
        window_theme::apply(ui.window(), ui.get_dark());
    }
    #[cfg(unix)]
    unix::sync_theme(ui);
}

fn can_close_for_setup(idle: bool, restarting: bool) -> bool {
    idle && !restarting
}

fn index_pause(delay: Duration, cancelled: &dyn Fn() -> bool) {
    let start = std::time::Instant::now();
    while start.elapsed() < delay && !cancelled() {
        std::thread::sleep(Duration::from_millis(50));
    }
}

fn start() -> Result<()> {
    start_with_args(env::args_os().skip(1))
}

fn start_with_args(args: impl Iterator<Item = std::ffi::OsString>) -> Result<()> {
    #[cfg(unix)]
    let root = unix::profile()?;
    #[cfg(windows)]
    let root = PathBuf::from(env::var_os("LOCALAPPDATA").ok_or("Missing Windows profile")?)
        .join("Bareed")
        .join("Desktop");
    let (root, custom, cli_lang, update_failed, mut target) = launch_options(root, args)?;
    let inbox = mail_files::connect(&root, custom, target.as_deref());
    if target.is_some() {
        match &inbox {
            Ok(None) => return Ok(()),
            Err(_) => return Err(crate::i18n::tr("Cannot deliver mail request").into()),
            _ => {}
        }
    }
    let inbox = inbox.ok().flatten();
    let shared = shared_look::store(custom);
    let (shared_for_theme, shared_for_language) = (shared.clone(), shared.clone());
    let chosen = shared
        .as_ref()
        .and_then(|s| s.read().ok())
        .unwrap_or_default();
    let pref = chosen.language.map_or("system", shared_look::language_pref);
    i18n::set_lang(i18n::resolve_lang_with_pref(cli_lang.as_deref(), pref));
    maktab_kit::settings::start_in(shared.clone(), Default::default());
    let dark = window_theme::system_dark();
    SYSTEM_DARK.with(|c| c.set(dark));
    let hint = chosen
        .theme
        .map(|t| shared_look::theme_mode(t).to_owned())
        .or_else(|| theme_hint(&root));
    // Existing profiles from before the hint was introduced may override
    // the system. Keep the window hidden until their first store read.
    let defer_show =
        hint.is_none() && matches!(security::plain(&root.join("vault"), false), Ok(true));
    let initial = hint.as_deref().unwrap_or("System");
    window_theme::select(is_dark(initial)).map_err(|_| "Cannot initialize display")?;
    i18n::register_bundled_fonts();
    window_theme::share_fonts();
    let guard = match install_paths::installed_lock() {
        // Setup may have given up on an unresponsive lock holder. Give the
        // holder a moment to release the lock as the progress window closes.
        Err(_) if update_failed => {
            let mut guard = install_paths::installed_lock();
            for _ in 0..50 {
                if guard.is_ok() {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
                guard = install_paths::installed_lock();
            }
            guard?
        }
        other => other?,
    };
    let installed = guard.is_some() && !custom;
    #[cfg(any(windows, target_os = "linux"))]
    if installed {
        std::thread::spawn(|| {
            if mail_files::register().is_err() {
                compose_pane::note("mail handler registration unavailable")
            }
        });
    }
    let ui = Desktop::new().map_err(|_| "Cannot initialize display")?;
    pictures::mail::wire(&ui);
    #[cfg(windows)]
    window_theme::apply_contrast(&ui, window_theme::system_contrast());
    apply_theme(&ui, initial);
    workspace::install_ribbon_menus(&ui);
    message_view::install_clipboard(&ui);
    i18n::apply_ui_lang(&ui);
    ui.global::<Toolbar>().set_mac(cfg!(target_os = "macos"));
    wire_quit(&ui);
    ui.set_color_presets(workspace::color_presets());
    ui.set_reminders(slint::ModelRc::new(
        slint::VecModel::<ReminderBanner>::default(),
    ));
    ui.on_join_meeting({
        let weak = ui.as_weak();
        move |raw| {
            let Some(ui) = weak.upgrade() else { return };
            let opened = calendar::meeting_url(&raw).is_some_and(|link| {
                provider::net::open_link(&link, provider::net::open_browser).is_ok()
            });
            tracing::debug!(opened, "Meeting link launch");
            ui.set_status(
                if opened {
                    i18n::tr("Meeting opened in your browser.")
                } else {
                    i18n::tr("Could not open the meeting link.")
                }
                .into(),
            );
        }
    });
    ui.on_open_reminder({
        let weak = ui.as_weak();
        move |row| {
            let Some(ui) = weak.upgrade() else { return };
            if !workspace_available(&ui) {
                ui.set_status(i18n::tr("Close the editor before opening an event.").into());
                return;
            }
            with_state(|w| {
                if w.open_reminder(&row.account, &row.event_id, &row.date, &ui)
                    .is_err()
                {
                    ui.set_status(i18n::tr("This event is no longer available.").into());
                }
            });
        }
    });
    ui.on_snooze_reminder({
        let weak = ui.as_weak();
        move |i, choice| {
            use slint::Model;
            let Some(ui) = weak.upgrade() else { return };
            let Some(&minutes) = [5, 15, 30, 60, 240, 1440, 10080].get(choice as usize) else {
                return;
            };
            with_banners(&ui, |list| {
                let Some(row) = list.row_data(i as usize) else {
                    return;
                };
                let at = chrono::Utc::now() + chrono::Duration::minutes(minutes);
                let saved = DB.with(|db| {
                    db.borrow()
                        .as_ref()
                        .is_some_and(|s| s.snooze(&row.account, &row.key, at).is_ok())
                });
                tracing::debug!(saved, minutes, "Reminder snooze");
                if saved {
                    dismiss_banner(list, i);
                    ui.set_status(i18n::tr("Reminder snoozed.").into());
                } else {
                    ui.set_status(i18n::tr("Could not snooze the reminder.").into());
                }
            });
        }
    });
    ui.on_dismiss_reminder({
        let weak = ui.as_weak();
        move |i| {
            if let Some(ui) = weak.upgrade() {
                with_banners(&ui, |list| dismiss_banner(list, i));
            }
        }
    });
    ui.on_dismiss_reminders({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                with_banners(&ui, dismiss_banners);
            }
        }
    });
    let (local, rx) = mpsc::sync_channel::<Work>(16);
    let (provider, provider_rx) = mpsc::sync_channel::<Work>(16);
    let (background, background_rx) = mpsc::sync_channel::<Work>(16);
    let (toggles, toggle_rx) = mpsc::sync_channel::<Work>(16);
    // Browser waits never occupy mail workers or queue behind a long sync.
    let (sign_in, sign_in_rx) = mpsc::sync_channel::<Work>(16);
    let (inspect, inspect_rx) = mpsc::sync_channel::<Work>(2);
    let send = WorkQueues {
        local,
        provider,
        background,
        toggles,
        sign_in,
        inspect,
    };
    QUEUES.with(|q| *q.borrow_mut() = Some(send.clone()));
    let (theme_tx, theme_rx) = mpsc::channel();
    let theme_tx = SettingsSender(theme_tx);
    ui.set_status(i18n::tr("Opening mailbox...").into());
    let weak = ui.as_weak();
    let closing = Arc::new(std::sync::atomic::AtomicBool::new(false));
    if guard.is_some() {
        watch_for_setup(&ui, closing.clone());
    }
    let stop_indexing = closing.clone();
    // The window owns it. The Kit's follower lives until the program ends and
    // must not keep the settings worker, and with it the mailbox, open.
    let look_tx = Arc::new(theme_tx.clone());
    let follower_tx = Arc::downgrade(&look_tx);
    let cli_lang_for_open = cli_lang.clone();
    let cli_lang_for_cb = cli_lang.clone();
    ui.set_language_override_note(i18n::override_note(cli_lang.as_deref()).into());
    if defer_show {
        let fallback = ui.as_weak();
        Timer::single_shot(Duration::from_secs(2), move || {
            if let Some(ui) = fallback
                .upgrade()
                .filter(|u| !u.get_profile_loaded() && u.get_profile_error().is_empty())
            {
                reveal_profile(&ui);
            }
        });
    }
    // Native controls are already available while the background thread resolves
    // the profile path and unlocks storage.
    std::thread::spawn(move || {
        let open = guard_open(|| -> Result<_> {
            let (resolved_root, store) = open_after_update(&root, custom, update_failed)?;
            diagnostics::enable_profile_log(&resolved_root);
            let accounts = store.accounts()?;
            tracing::info!(
                event = "app.profile_opened",
                accounts = accounts.len(),
                "Unlocked Bareed profile"
            );
            let local_categories = store.categories(calendar::LOCAL)?;
            let theme = store.theme()?;
            let _ = save_theme_hint(&resolved_root, &theme);
            let seen = store.shared_seen()?;
            let _ = store.review_before.set(chrono::Utc::now().timestamp());
            let mut missed = Vec::new();
            for account in &accounts {
                match timed::missed(&store, &account.id) {
                    Ok(true) => missed.push(account.id.clone()),
                    Ok(false) => (),
                    Err(_) => tracing::warn!("could not inspect scheduled mail at startup"),
                }
            }
            let startup = (
                store.sync_minutes()?,
                store.connection_policy()?,
                store.startup_folder().unwrap_or_default(),
                login::enabled(),
                missed,
                store.background_enabled()?,
            );
            let conversations = store.conversations_view()?;
            let focused = store.focused_inbox()?;
            let recent_searches: std::collections::HashMap<_, _> = accounts
                .iter()
                .filter_map(|a| Some((a.id.clone(), store.recent_searches(&a.id).ok()?)))
                .collect();
            let saved_searches: std::collections::HashMap<_, _> = accounts
                .iter()
                .filter_map(|a| Some((a.id.clone(), store.saved_searches(&a.id).ok()?)))
                .collect();
            let folder_mail_sorts: std::collections::HashMap<_, _> = accounts
                .iter()
                .filter_map(|a| Some((a.id.clone(), store.folder_mail_sorts(&a.id).ok()?)))
                .collect();
            calendar::editor::apply(store.calendar_preferences()?);
            let cal_view = (
                store.calendar_view()?,
                store.classic_ribbon()?,
                store.ribbon_hidden()?,
                store.mail_zoom()?,
                store.shortcut_scheme()?,
                (
                    store.mail_sort()?,
                    folder_mail_sorts,
                    recent_searches,
                    saved_searches,
                ),
            );
            let show_contact_photos = store.show_contact_photos()?;
            let language = (store.language()?, seen);
            let hijri = store.hijri_dates()?;
            let ask_pictures = store.ask_before_pictures()?;
            let ask_unknown_pictures = store.ask_pictures_unknown_senders()?;
            let block_tracking_pictures = store.block_tracking_pictures()?;
            let picture_proxy = store.picture_proxy()?;
            let adapt_mail = store.adapt_mail()?;
            let auto_read = (store.auto_read()?, store.reading_preferences()?);
            *alerts::PREFS.write().unwrap_or_else(|e| e.into_inner()) =
                store.alert_preferences()?;
            let writing = store.writing()?;
            let show_logos = store.show_sender_logos()?;
            let bimi_use_doh = store.bimi_use_doh()?;
            let undo_send_seconds = store.undo_send_seconds();
            let pending_undo_sends = store.pending_undo_sends().unwrap_or_default();
            let mut favorite_folders = std::collections::HashMap::new();
            let mut folder_sort = std::collections::HashMap::new();
            for acc in &accounts {
                if let Ok(Some(favs)) = store.favorite_folders(&acc.id) {
                    favorite_folders.insert(acc.id.clone(), favs);
                }
                if let Ok(Some(sorted)) = store.folder_sort(&acc.id) {
                    folder_sort.insert(acc.id.clone(), sorted);
                }
            }
            Ok((
                resolved_root,
                store,
                accounts,
                local_categories,
                theme,
                dark,
                (
                    startup,
                    conversations,
                    focused,
                    cal_view,
                    show_contact_photos,
                    language,
                    hijri,
                    (ask_pictures, ask_unknown_pictures, block_tracking_pictures),
                    picture_proxy,
                    adapt_mail,
                    auto_read,
                    show_logos,
                    bimi_use_doh,
                    (undo_send_seconds, pending_undo_sends),
                    (favorite_folders, folder_sort, writing),
                ),
            ))
        });
        let reveal = move |ui: &Desktop| {
            if defer_show {
                reveal_profile(ui);
            }
        };
        let _ = weak.upgrade_in_event_loop(move |ui| match open {
            Err(e) => {
                ui.set_profile_error(e.into());
                reveal(&ui);
            }
            Ok((
                resolved_root,
                store,
                accounts,
                local_categories,
                theme,
                system_dark,
                (
                    startup,
                    conversations,
                    focused,
                    (cal_view, classic_ribbon, ribbon_hidden, mail_zoom, shortcut_scheme, (mail_sort, folder_mail_sorts, recent_searches, saved_searches)),
                    show_contact_photos,
                    (language, seen),
                    hijri,
                    (ask_pictures, ask_unknown_pictures, block_tracking_pictures),
                    picture_proxy,
                    adapt_mail,
                    auto_read,
                    show_logos,
                    bimi_use_doh,
                    (undo_send_seconds, pending_undo_sends),
                    (favorite_folders, folder_sort, writing),
                ),
            )) => {
                if defer_show && !ui.window().is_visible() { SYSTEM_DARK.with(|c| c.set(system_dark)); }
                let kept = shared_look::Kept { theme, language, seen };
                shared_look::hand_over(shared.as_ref(), &kept);
                // On the first mailbox paint too, for the system's theme.
                apply_theme(&ui, &maktab_kit::settings::look().map_or(kept.theme.clone(), |l| shared_look::theme_mode(l.theme).into()));
                follow_look(&ui, shared, kept, cli_lang_for_open.clone(), follower_tx);
                // Nothing is listed yet that has to be drawn again.
                RETRANSLATE.set(false);
                let (sync, policy, startup, login, missed, background_enabled) = startup;
                ui.set_launch_at_login(login);
                ui.set_sync_minutes(sync);
                connectivity::POLICY.set(policy);
                ui.set_work_offline(policy & 1 != 0);
                ui.set_reduced_data(policy & 2 != 0);
                ui.set_history_months(i32::from(policy >> 2));
                ui.set_conversations(conversations);
                ui.set_focused_enabled(focused);
                ui.set_cal_view(cal_view.as_str().into());
                ui.set_classic_ribbon(classic_ribbon);
                workspace::set_ribbon_hidden(&ui, &ribbon_hidden);
                ui.set_shortcut_scheme(shortcut_scheme);
                set_shortcut_help(&ui);
                ui.set_mail_zoom(mail_zoom);
                pictures::mail::set_zoom(&ui, mail_zoom);
                ui.set_mail_sort_field(mail_sort.field.as_str().into());
                ui.set_mail_sort_dir(mail_sort.dir.as_str().into());
                ui.set_show_contact_photos(show_contact_photos);
                ui.set_hijri_dates(hijri);
                ui.set_adapt_mail(adapt_mail);
                ui.set_auto_read(auto_read.0);
                auto_read.1.apply(&ui);
                show_writing(&ui, writing);
                ui.set_ask_before_pictures(ask_pictures);
                ui.set_ask_unknown_pictures(ask_unknown_pictures);
                ui.set_block_tracking_pictures(block_tracking_pictures);
                ui.set_picture_proxy(picture_proxy.into());
                ui.set_show_sender_logos(show_logos);
                ui.set_bimi_use_doh(bimi_use_doh);
                ui.set_undo_send_seconds(i32::from(undo_send_seconds));
                ui.set_search_indexing(!store.search_v2_ready() || !store.search_body_ready());
                // Mail stored before conversations were kept joins the index
                // once, off the UI thread; lists group as soon as it is done.
                let indexer = Arc::downgrade(&store);
                let indexer_ui = ui.as_weak();
                // It resumes where it stopped, so a failed run is tried again
                // after a pause, a few times, before the error is shown.
                std::thread::spawn(move || {
                    let cancelled = || stopping() || stop_indexing.load(std::sync::atomic::Ordering::Relaxed);
                    let mut pause = Duration::from_secs(2);
                    for attempt in 1..=4 {
                        if cancelled() { return; }
                        let Some(db) = indexer.upgrade() else { return };
                        let hold = db.holders.hold(holders::Holder::SearchIndex);
                        let result = db.complete_focused_tag_migration();
                        drop((db, hold));
                        match result {
                            Ok(_) => break,
                            Err(e) if attempt == 4 => {
                                let message = e.to_string();
                                let _ = indexer_ui.upgrade_in_event_loop(move |ui| ui.set_status(message.into()));
                            }
                            Err(_) => {
                                index_pause(pause, &cancelled);
                                pause *= 3;
                            }
                        }
                    }
                    let mut pause = Duration::from_secs(2);
                    for attempt in 1..=4 {
                        if cancelled() {
                            return;
                        }
                        let Some(db) = indexer.upgrade() else { return };
                        let hold = db.holders.hold(holders::Holder::SearchIndex);
                        let result = db.migrate_pending_purge_briefs(&cancelled);
                        drop((db, hold));
                        match result {
                            Ok(_) => break,
                            Err(e) if attempt == 4 => {
                                let message = e.to_string();
                                let _ = indexer_ui.upgrade_in_event_loop(move |ui| ui.set_status(message.into()));
                            }
                            Err(_) => {
                                index_pause(pause, &cancelled);
                                pause *= 3;
                            }
                        }
                    }
                    let mut pause = Duration::from_millis(500);
                    for attempt in 1..=4 {
                        if cancelled() {
                            break;
                        }
                        let Some(db) = indexer.upgrade() else { return };
                        let hold = db.holders.hold(holders::Holder::SearchIndex);
                        let result = db
                            .index_conversations()
                            .and_then(|_| db.index_search(&cancelled))
                            .and_then(|_| db.index_bodies(&cancelled));
                        let ready = db.search_v2_ready() && db.search_body_ready();
                        drop((db, hold));
                        match result {
                            Ok(_) if ready => break,
                            Ok(_) if attempt < 4 => {
                                index_pause(pause, &cancelled);
                                pause *= 2;
                            }
                            Ok(_) => break,
                            Err(e) if attempt == 4 => {
                                let message = e.to_string();
                                let _ = indexer_ui.upgrade_in_event_loop(move |ui| ui.set_status(message.into()));
                            }
                            Err(_) => {
                                index_pause(pause, &cancelled);
                                pause *= 2;
                            }
                        }
                    }
                    if cancelled() { return; }
                    let v2_ready = indexer
                        .upgrade()
                        .is_some_and(|db| db.search_v2_ready() && db.search_body_ready());
                    let _ = indexer_ui.upgrade_in_event_loop(move |ui| {
                        ui.set_search_indexing(false);
                        if v2_ready {
                            let mut handled = false;
                            with_state(|w| {
                                handled = true;
                                w.search_index_ready(&ui);
                            });
                            if !handled {
                                workspace::show_missing(Default::default(), &ui);
                            }
                        }
                    });
                    let mut pause = Duration::from_secs(2);
                    for attempt in 1..=4 {
                        if cancelled() {
                            return;
                        }
                        let Some(db) = indexer.upgrade() else { return };
                        let hold = db.holders.hold(holders::Holder::SearchIndex);
                        let result = db
                            .index_focused()
                            .and_then(|_| db.index_brief_policy(&cancelled));
                        drop((db, hold));
                        match result {
                            Ok(_) => break,
                            Err(e) if attempt == 4 => {
                                let message = e.to_string();
                                let _ = indexer_ui.upgrade_in_event_loop(move |ui| ui.set_status(message.into()));
                            }
                            Err(_) => {
                                index_pause(pause, &cancelled);
                                pause *= 3;
                            }
                        }
                    }
                    file_search::run(&indexer, &cancelled);
                });
                let settings_store = Arc::downgrade(&store);
                let settings_ui = ui.as_weak();
                std::thread::spawn(move || {
                    #[cfg(windows)]
                    let mut previous = system_dark;
                    #[cfg(windows)]
                    let mut previous_contrast = None;
                    let mut last_print_sweep = std::time::Instant::now();
                    let print_sweep_interval = Duration::from_secs(10 * 60);
                    loop {
                        let next = theme_rx.recv_timeout(Duration::from_secs(3));
                        let Some(settings_store) = settings_store.upgrade() else { break };
                        let _hold = settings_store.holders.hold(holders::Holder::Settings);
                        match next {
                            Ok((mode, _pending)) => {
                                // Settings writes stay off the UI thread; prefixed keys name specific settings.
                                let saved = if let Some(value) = mode.strip_prefix("startup-folder:") {
                                    serde_json::from_str::<(String, String)>(value)
                                        .map_err(|_| i18n::tr("Could not save the startup folder.").into())
                                        .and_then(|(a, f)| settings_store.set_startup_folder(&a, &f))
                                } else if let Some(value) = mode.strip_prefix("login:") {
                                    let on = value == "true";
                                    let result = login::set(on);
                                    let enabled = login::enabled();
                                    let _ = settings_ui.upgrade_in_event_loop(move |ui| {
                                        ui.set_launch_at_login(enabled);
                                        ui.set_login_pending(false);
                                    });
                                    result
                                } else if let Some(raw) = mode.strip_prefix("alerts:") {
                                    settings_store.save_alert_preferences(raw)
                                } else if let Some(n) = mode.strip_prefix("connection:") {
                                    n.parse()
                                        .map_err(|_| i18n::tr("Invalid connection settings").into())
                                        .and_then(|n| settings_store.set_connection_policy(n))
                                } else if let Some(n) = mode.strip_prefix("sync:") {
                                    n.parse()
                                        .map_err(|_| i18n::tr("Unsupported sync interval").into())
                                        .and_then(|n| settings_store.set_sync_minutes(n))
                                } else if let Some(on) = mode.strip_prefix("conversations:") {
                                    settings_store.set_conversations_view(on == "1")
                                } else if let Some(on) = mode.strip_prefix("focused:") {
                                    settings_store.set_focused_inbox(on == "1")
                                } else if let Some(v) = mode.strip_prefix("cal-view:") {
                                    settings_store.set_calendar_view(calendar::CalendarView::parse(v))
                                } else if let Some(v) = mode.strip_prefix("classic-ribbon:") {
                                    settings_store.set_classic_ribbon(v == "1").map_err(|_| {
                                        tracing::warn!("Ribbon layout save failed");
                                        i18n::tr("Could not save the ribbon layout.").into()
                                    })
                                } else if let Some(v) = mode.strip_prefix("ribbon-hidden:") {
                                    settings_store.set_ribbon_hidden(v)
                                } else if let Some(v) = mode.strip_prefix("shortcut-scheme:") {
                                    settings_store.set_shortcut_scheme(v.parse().unwrap_or_default())
                                } else if let Some(v) = mode.strip_prefix("reading:") {
                                    serde_json::from_str(v)
                                        .map_err(Into::into)
                                        .and_then(|prefs| settings_store.set_reading_preferences(&prefs))
                                } else if let Some(v) = mode.strip_prefix("mail-zoom:") {
                                    v.parse::<i32>()
                                        .map_err(|_| i18n::tr("Unsupported zoom level").into())
                                        .and_then(|pct| settings_store.set_mail_zoom(pct))
                                } else if let Some(v) = mode.strip_prefix("mail-sort:") {
                                    settings_store.set_mail_sort_everywhere(list_sort::MailSort::parse(v))
                                } else if let Some(v) = mode.strip_prefix("language:") {
                                    settings_store.set_language(v)
                                } else if let Some(v) = mode.strip_prefix("shared-seen:") {
                                    settings_store.set_shared_seen(v)
                                } else if let Some(on) = mode.strip_prefix("hijri:") {
                                    settings_store.set_hijri_dates(on == "1")
                                } else if let Some(on) = mode.strip_prefix("auto-read:") {
                                    settings_store.set_auto_read(on == "1")
                                } else if let Some(on) = mode.strip_prefix("background:") {
                                    settings_store.set_background_enabled(on == "1")
                                } else if let Some(v) = mode.strip_prefix("writing:") {
                                    settings_store.set_writing(&signature::Writing::parse(v))
                                } else if let Some(on) = mode.strip_prefix("adapt-mail:") {
                                    settings_store.set_adapt_mail(on == "1")
                                } else if let Some(rest) = mode.strip_prefix("contact-photos:") {
                                    let mut parts = rest.splitn(2, ':');
                                    let on = parts.next() == Some("1");
                                    let rev = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                                    settings_store.persist_show_contact_photos(on, rev)
                                } else if let Some(rest) = mode.strip_prefix("undo-send:") {
                                    let mut parts = rest.splitn(2, ':');
                                    let secs = parts.next().and_then(|s| s.parse::<u8>().ok()).unwrap_or(0);
                                    let rev = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                                    settings_store.persist_undo_send_seconds(secs, rev)
                                } else if let Some(rest) = mode.strip_prefix("ask-pictures:") {
                                    let mut parts = rest.splitn(2, ':');
                                    let on = parts.next() == Some("1");
                                    let rev = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                                    settings_store.persist_ask_before_pictures(on, rev)
                                } else if let Some(rest) = mode.strip_prefix("ask-unknown-pictures:") {
                                    let mut parts = rest.splitn(2, ':');
                                    let on = parts.next() == Some("1");
                                    let rev = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                                    settings_store.persist_ask_pictures_unknown_senders(on, rev)
                                } else if let Some(rest) = mode.strip_prefix("block-tracking-pictures:") {
                                    let mut parts = rest.splitn(2, ':');
                                    let on = parts.next() == Some("1");
                                    let rev = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                                    settings_store.persist_block_tracking_pictures(on, rev)
                                } else if let Some(rest) = mode.strip_prefix("picture-proxy:") {
                                    let mut parts = rest.splitn(2, ':');
                                    let rev = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                                    let val = parts.next().unwrap_or("");
                                    settings_store.persist_picture_proxy(val, rev)
                                } else if let Some(rest) = mode.strip_prefix("sender-logos:") {
                                    let mut parts = rest.splitn(2, ':');
                                    let on = parts.next() == Some("1");
                                    let rev = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                                    settings_store.persist_show_sender_logos(on, rev)
                                } else if let Some(rest) = mode.strip_prefix("bimi-doh:") {
                                    let mut parts = rest.splitn(2, ':');
                                    let on = parts.next() == Some("1");
                                    let rev = parts.next().and_then(|s| s.parse::<u64>().ok()).unwrap_or(0);
                                    settings_store.persist_bimi_use_doh(on, rev)
                                } else if let Some(rest) = mode.strip_prefix("favorite-folders:") {
                                    serde_json::from_str::<(String, Vec<String>)>(rest)
                                        .map_err(|e| -> Box<dyn std::error::Error> { Box::new(e) })
                                        .and_then(|(acct, ids)| settings_store.save_favorite_folders(&acct, &ids))
                                } else if let Some(rest) = mode.strip_prefix("recent-searches:") {
                                    serde_json::from_str::<(String, Vec<String>)>(rest)
                                        .map_err(|e| -> Box<dyn std::error::Error> { Box::new(e) })
                                        .and_then(|(acct, list)| settings_store.save_recent_searches(&acct, &list))
                                } else if let Some(rest) = mode.strip_prefix("saved-searches:") {
                                    serde_json::from_str::<(String, Vec<store::SavedSearch>)>(rest)
                                        .map_err(|e| -> Box<dyn std::error::Error> { Box::new(e) })
                                        .and_then(|(acct, list)| settings_store.save_searches(&acct, &list))
                                } else if let Some(rest) = mode.strip_prefix("folder-mail-sort:") {
                                    serde_json::from_str::<(String, String, String)>(rest)
                                        .map_err(|e| -> Box<dyn std::error::Error> { Box::new(e) })
                                        .and_then(|(acct, folder, sort)| {
                                            settings_store.save_folder_mail_sort(&acct, &folder, list_sort::MailSort::parse(&sort))
                                        })
                                } else if let Some(rest) = mode.strip_prefix("folder-sort:") {
                                    serde_json::from_str::<(String, Vec<String>)>(rest)
                                        .map_err(|e| -> Box<dyn std::error::Error> { Box::new(e) })
                                        .and_then(|(acct, ids)| settings_store.save_folder_sort(&acct, &ids))
                                } else {
                                    settings_store.set_theme(&mode).and_then(|_| save_theme_hint(&settings_store.root, &mode))
                                };
                                if let Err(error) = saved {
                                    SAVE_FAILURES.fetch_add(1, std::sync::atomic::Ordering::Release);
                                    let message = error.to_string();
                                    let _ = settings_ui.upgrade_in_event_loop(move |ui| {
                                        ui.set_status(message.into())
                                    });
                                }
                            }
                            Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            Err(mpsc::RecvTimeoutError::Timeout) => {
                                if last_print_sweep.elapsed() >= print_sweep_interval {
                                    last_print_sweep = std::time::Instant::now();
                                    let kept = print::sweep_root(&settings_store.root, print::PRINT_LIFETIME);
                                    let note = security::handoff::notice(kept);
                                    if !note.is_empty() {
                                        let _ = settings_ui.upgrade_in_event_loop(move |ui| ui.set_status(note.into()));
                                    }
                                }
                                #[cfg(windows)]
                                let dark = window_theme::system_dark();
                                #[cfg(windows)]
                                let contrast = window_theme::system_contrast();
                                #[cfg(windows)]
                                if dark != previous || previous_contrast != Some(contrast) {
                                    let changed = previous_contrast != Some(contrast);
                                    previous_contrast = Some(contrast);
                                    previous = dark;
                                    let _ = settings_ui.upgrade_in_event_loop(move |ui| {
                                        SYSTEM_DARK.with(|c| c.set(dark));
                                        if changed {
                                            window_theme::apply_contrast(&ui, contrast);
                                        }
                                        if changed || ui.get_theme_mode() == "System" {
                                            apply_theme(&ui, ui.get_theme_mode().as_str())
                                        }
                                    });
                                }
                            }
                        }
                    }
                });
                let reminder_ui = ui.as_weak();
                // The system call can wait on Explorer or the notification
                // service: it runs on a worker of its own, waited for a while.
                #[cfg(windows)]
                let courier = reminders::Courier::new(tray::notify);
                #[cfg(unix)]
                let courier = reminders::Courier::new(unix::notify);
                let reminder_hold = store.holders.hold(holders::Holder::Reminders);
                let clock = reminders::spawn(store.clone(), move |due, title, text| {
                    let _ = &reminder_hold;
                    if alerts::PREFS
                        .read()
                        .unwrap_or_else(|e| e.into_inner())
                        .quiet_now()
                    {
                        return false;
                    }
                    // Runs on the reminder thread. The window shows the reminder
                    // first, even over an open editor, whatever the system
                    // notification does; with no tray icon or notification
                    // service that is the reminder.
                    let shown = show_reminder(&reminder_ui, due, format!("{title} · {text}"), REMINDER_ACK);
                    if shown {
                        // The banner is the delivery: record it at once and
                        // let the system notification go out on its own, so a
                        // hanging notification service never delays (or, at
                        // exit, loses) the record of a reminder already seen.
                        courier.notify(title, text, Duration::ZERO);
                        return true;
                    }
                    courier.notify(title, text, reminders::SYSTEM_NOTIFY_WAIT)
                });
                CLOCK.with(|c| *c.borrow_mut() = Some(clock));
                let renames = rename_worker(store.clone(), ui.as_weak());
                for a in &accounts {
                    let _ = renames.send(a.id.clone());
                }
                let _ = renames.send(calendar::LOCAL.to_owned());
                workers(renames.clone(), store.clone(), sign_in_rx, ui.as_weak(), 1);
                workers(renames.clone(), store.clone(), provider_rx, ui.as_weak(), 2);
                workers(renames.clone(), store.clone(), background_rx, ui.as_weak(), 2);
                workers(renames.clone(), store.clone(), toggle_rx, ui.as_weak(), 1);
                workers(renames.clone(), store.clone(), inspect_rx, ui.as_weak(), 1);
                workers(renames, store.clone(), rx, ui.as_weak(), 2);
                let reader = reader::Reader::new(store.clone(), ui.as_weak());
                let bimi_ui = ui.as_weak();
                let bimi_worker = Arc::new(bimi::Worker::new(
                    store.clone(),
                    Arc::new(move |updates, rev| {
                        let _ = bimi_ui.upgrade_in_event_loop(move |ui| {
                            with_state(|w| w.apply_bimi_updates(updates, rev, &ui));
                        });
                    }),
                ));
                let avatar_ui = ui.as_weak();
                let avatars = Arc::new(avatar::AvatarLoader::with_brand_logo_stamped(
                    store.clone(),
                    show_contact_photos,
                    Some(avatar::bimi_brand_logo_lookup(bimi_worker.clone())),
                    move |acct, addr, resolved, fetched_at, gen, purge_ver, policy_rev, evict_cache| {
                        let _ = avatar_ui.upgrade_in_event_loop(move |ui| {
                            with_state(|w| {
                                w.apply_avatar_stamped(
                                    &acct,
                                    &addr,
                                    resolved,
                                    fetched_at,
                                    gen,
                                    purge_ver,
                                    policy_rev,
                                    evict_cache,
                                    &ui,
                                )
                            });
                        });
                    },
                ));
                let ac_ui = ui.as_weak();
                let ac_worker = Arc::new(avatar::AutocompleteWorker::new(
                    store.clone(),
                    Duration::from_millis(45),
                    move |gen, acct, field, query, items| {
                        let _ = ac_ui.upgrade_in_event_loop(move |ui| {
                            let cur_gen = AUTOCOMPLETE
                                .with(|c| c.borrow().as_ref().map(|w| w.current_gen()));
                            if cur_gen != Some(gen) {
                                return;
                            }
                            with_state(|w| {
                                if compose_pane::is_installed() {
                                    compose_pane::on_autocomplete_results(
                                        gen,
                                        &acct,
                                        field,
                                        &query,
                                        items.clone(),
                                        Some(w),
                                    );
                                }
                                if w.current().id != acct
                                    || ui.get_form() != "New message"
                                    || !ui.get_recipient_focused()
                                    || ui.get_focused_recipient_field() != field
                                    || w.compose_autocomplete_query(field.max(0) as usize, &ui)
                                        .as_deref()
                                        != Some(query.as_str())
                                {
                                    return;
                                }
                                w.set_autocomplete_with_eligibility(field, items, &ui);
                            });
                        });
                    },
                ));
                AUTOCOMPLETE.with(|c| *c.borrow_mut() = Some(ac_worker));
                let people_ui = ui.as_weak();
                let people = avatar::AutocompleteWorker::new(
                    store.clone(),
                    Duration::from_millis(120),
                    move |_, account, _, word, items| {
                        let _ = people_ui.upgrade_in_event_loop(move |ui| {
                            let items = items.into_iter().map(|(name, address, _)| (name, address)).collect();
                            with_state(|w| w.hint_people(&account, &word, items, &ui));
                        });
                    },
                );
                SEARCH_PEOPLE.with(|c| *c.borrow_mut() = Some(people));
                match Workspace::new(reader, accounts) {
                    Ok(mut w) => {
                        w.set_bimi(bimi_worker);
                        w.contact_store = Some(store.clone());
                        w.set_avatars(avatars, show_contact_photos, &ui);
                        w.set_local_categories(local_categories);
                        w.conversations = conversations;
                        w.focused_enabled = focused;
                        w.cal_view = cal_view;
                        w.mail_sort = mail_sort;
                        w.recent_searches = recent_searches;
                        w.saved_searches = saved_searches;
                        w.default_mail_sort = mail_sort;
                        w.folder_mail_sorts = folder_mail_sorts;
                        w.hijri_dates = hijri;
                        w.favorite_folders = favorite_folders;
                        for acct in &w.accounts {
                            if let Ok(Some(tab)) = store.sweep_tab(&acct.id) {
                                w.sweep_tabs.insert(acct.id.clone(), tab);
                            }
                        }
                        w.folder_sort = folder_sort;
                        if let Some((account, folder)) = startup {
                            if let Some(name) = w.startup_folder(&account, &folder) {
                                ui.set_startup_folder(name.into());
                            }
                        }
                        w.load_pending_undo_sends(pending_undo_sends, chrono::Utc::now(), &ui);
                        ui.set_status(security::handoff::notice(store.kept_at_startup).into());
                        if let Some(account) = missed.first() {
                            tracing::info!(accounts = missed.len(), "holding missed local schedules for review");
                            let _ = w.startup_folder(account, "@scheduled");
                            ui.set_status(i18n::tr1("Review missed sends in Scheduled before sending. Mailboxes affected: {}.", &missed.len()).into());
                        }
                        let _ = w.refresh(&ui);
                        ui.set_background_enabled(background_enabled);
                        STATE.with(|s| *s.borrow_mut() = Some(w));
                        DB.with(|s| *s.borrow_mut() = Some(store));
                        update::bind(&ui, installed, resolved_root, update_failed);
                    }
                    Err(e) => ui.set_profile_error(e.to_string().into()),
                }
                reveal(&ui);
            }
        });
    });
    leaving::wire(&ui);
    ui.on_choose_profile({
        let weak = ui.as_weak();
        move || {
            let panel = leaving::FileSave::opening();
            let picked = rfd::FileDialog::new().pick_folder();
            drop(panel);
            let Some(path) = picked else { return };
            if let Some(ui) = weak.upgrade() {
                leaving::leave(&ui, workspace::Leave::ChooseProfile(path));
            }
        }
    });
    ui.on_chrome({
        let weak = ui.as_weak();
        move |s| {
            if let Some(ui) = weak.upgrade() {
                #[cfg(windows)]
                chrome(&ui, &s);
                #[cfg(unix)]
                unix::chrome(&ui, &s);
            }
        }
    });
    // The colours are both in the page already: the window paints the
    // other set at once, and the choice is kept for the next start.
    ui.on_toggle_adapt_mail({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |on| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                ui.set_adapt_mail(on);
                let _ = theme_tx.send(format!("adapt-mail:{}", u8::from(on)));
            }
        }
    });
    ui.on_dialog_drag(|active| tracing::trace!(active, "Dialog drag changed"));
    ui.on_change_writing({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |key, value| {
            let Some(ui) = weak.upgrade().filter(workspace_available) else {
                return;
            };
            let writing = changed_writing(compose_pane::signing::writing(), &key, &value);
            let _ = theme_tx.send(format!(
                "writing:{}",
                serde_json::to_string(&writing).unwrap_or_default()
            ));
            show_writing(&ui, writing);
            with_state(|w| {
                // The toolbar offers the chosen way to reply first.
                if let Err(e) = w.writing_changed(&ui) {
                    ui.set_status(e.to_string().into());
                }
            });
        }
    });
    ui.on_read_due({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| w.read_due(&ui));
            }
        }
    });
    ui.on_save_reading({
        let weak = ui.as_weak();
        let theme_tx = theme_tx.clone();
        move || {
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    w.cancel_read();
                    w.update_list_metrics(&ui);
                });
                let prefs = reading::Preferences::capture(&ui);
                tracing::debug!(
                    layout = ui.get_reading_layout(),
                    width = ui.get_list_width(),
                    density = ui.get_row_density(),
                    app_density = ui.get_app_density(),
                    text = ui.get_text_percent(),
                    seconds = ui.get_read_seconds(),
                    on_change = ui.get_read_on_change(),
                    "Reading preferences changed"
                );
                if let Ok(data) = serde_json::to_string(&prefs) {
                    let _ = theme_tx.send(format!("reading:{data}"));
                }
            }
        }
    });
    ui.on_change_alert({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |key| {
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    if let Some(raw) = alerts::change(&ui, w.current(), &key) {
                        let _ = theme_tx.send(format!("alerts:{raw}"));
                    }
                });
            }
        }
    });
    ui.on_toggle_auto_read({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |on| {
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| w.cancel_read());
                ui.set_auto_read(on);
                let _ = theme_tx.send(format!("auto-read:{}", u8::from(on)));
            }
        }
    });
    ui.on_queue_read({
        let send = send.clone();
        let weak = ui.as_weak();
        move |account, id| {
            let work = Work {
                account: account.to_string(),
                request: automatic_read(&id),
                pending: None,
                saving: None,
                sign_in: None,
                category_toggle: None,
                cancel: None,
                sync_gen: 0,
                view: 0,
                form: 0,
                _files: vec![],
            };
            // All mail actions share the ordered toggle queue.
            let queued = send.submit(work, "");
            if !queued {
                if let Some(ui) = weak.upgrade() {
                    ui.set_status(
                        i18n::tr("Background workers are busy. Try again shortly.").into(),
                    );
                }
            }
            queued
        }
    });
    ui.on_toggle_background({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |on| {
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                ui.set_background_enabled(on);
                let _ = theme_tx.send(format!("background:{}", u8::from(on)));
            }
        }
    });
    ui.on_toggle_login({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                if theme_tx
                    .send(format!("login:{}", !ui.get_launch_at_login()))
                    .is_ok()
                {
                    ui.set_login_pending(true);
                } else {
                    ui.set_status(i18n::tr("Could not change launch at sign-in.").into());
                }
            }
        }
    });
    ui.on_use_current_folder({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move || {
            use slint::Model;
            let Some(ui) = weak.upgrade() else { return };
            let id = ui.get_current_folder();
            let Some(folder) = ui.get_folders().iter().find(|f| f.id == id) else {
                ui.set_status(i18n::tr("Choose a mail folder first.").into());
                return;
            };
            with_state(|w| {
                let value = json!([w.current().id, id.as_str()]);
                if theme_tx.send(format!("startup-folder:{value}")).is_ok() {
                    ui.set_startup_folder(folder.name.clone());
                    ui.set_status(i18n::tr1("Startup folder: {}", &folder.name).into());
                } else {
                    ui.set_status(i18n::tr("Could not save the startup folder.").into());
                }
            });
        }
    });
    let reconnect = Rc::new(Cell::new(false));
    ui.on_connection_settings({
        let reconnect = reconnect.clone();
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |paused, reduced, months, retry| {
            let Some(ui) = weak.upgrade() else { return };
            if !workspace_available(&ui) || !matches!(months, 0 | 1 | 3 | 12) {
                return;
            }
            let value = u8::from(paused) | (u8::from(reduced) << 1) | ((months as u8) << 2);
            let resumed = connectivity::POLICY.set(value);
            tracing::info!(paused, reduced, months, "Connection preferences changed");
            ui.set_work_offline(paused);
            ui.set_reduced_data(reduced);
            ui.set_history_months(months);
            let _ = theme_tx.send(format!("connection:{value}"));
            with_state(|w| w.show_sync_state(&ui));
            if paused {
                pause_syncs(&ui);
                reconnect.set(false);
                ui.set_status(i18n::tr("Working offline").into());
            } else if resumed || retry {
                reconnect.set(true);
                ui.set_status(i18n::tr("Reconnecting…").into());
            }
        }
    });
    ui.on_sync_every({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |n| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                ui.set_sync_minutes(n);
                let _ = theme_tx.send(format!("sync:{n}"));
            }
        }
    });
    ui.on_toggle_ask_pictures({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |on| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                ui.set_ask_before_pictures(on);
                let rev = DB.with(|db| {
                    db.borrow()
                        .as_ref()
                        .map(|store| store.publish_ask_before_pictures(on))
                        .unwrap_or(0)
                });
                if on {
                    with_state(|w| w.cancel_pending_pictures());
                }
                with_state(|w| w.on_ask_before_pictures_changed(on, &ui));
                let _ = theme_tx.send(format!("ask-pictures:{}:{rev}", u8::from(on)));
            }
        }
    });
    ui.on_toggle_ask_unknown_pictures({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |on| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                ui.set_ask_unknown_pictures(on);
                let rev = DB.with(|db| {
                    db.borrow()
                        .as_ref()
                        .map(|store| store.publish_ask_pictures_unknown_senders(on))
                        .unwrap_or(0)
                });
                if on {
                    with_state(|w| w.cancel_pending_pictures());
                }
                let _ = theme_tx.send(format!("ask-unknown-pictures:{}:{rev}", u8::from(on)));
            }
        }
    });
    ui.on_toggle_block_tracking_pictures({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |on| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                ui.set_block_tracking_pictures(on);
                let rev = DB.with(|db| {
                    db.borrow()
                        .as_ref()
                        .map(|store| store.publish_block_tracking_pictures(on))
                        .unwrap_or(0)
                });
                if on {
                    with_state(|w| w.cancel_pending_pictures());
                }
                with_state(|w| w.rejudge_pictures(&ui));
                let _ = theme_tx.send(format!("block-tracking-pictures:{}:{rev}", u8::from(on)));
            }
        }
    });
    ui.on_save_picture_proxy({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |raw| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                let published = DB.with(|db| {
                    db.borrow()
                        .as_ref()
                        .map(|store| store.publish_picture_proxy(raw.as_str()))
                });
                match published {
                    Some(Ok((norm, rev))) => {
                        ui.set_picture_proxy(norm.clone().into());
                        ui.set_picture_proxy_error("".into());
                        let note = if norm.is_empty() {
                            i18n::tr("Picture proxy turned off.")
                        } else {
                            i18n::tr("Picture proxy saved.")
                        };
                        ui.set_picture_proxy_status(note.into());
                        let _ = theme_tx.send(format!("picture-proxy:{rev}:{norm}"));
                    }
                    Some(Err(e)) => {
                        ui.set_picture_proxy_status("".into());
                        ui.set_picture_proxy_error(e.to_string().into());
                    }
                    None => {}
                }
            }
        }
    });
    ui.on_respond_held_invite({
        let send = send.clone();
        let weak = ui.as_weak();
        move |event_id, response| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                let id = event_id.to_string();
                let resp = response.to_string();
                with_state(|w| dispatch_held_invite_rsvp(&send, w, &ui, &id, &resp));
            }
        }
    });
    ui.on_toggle_sender_logos({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |on| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                ui.set_show_sender_logos(on);
                let rev = DB.with(|db| {
                    db.borrow()
                        .as_ref()
                        .map(|store| store.publish_show_sender_logos(on))
                        .unwrap_or(0)
                });
                with_state(|w| w.set_show_sender_logos(on, &ui));
                let _ = theme_tx.send(format!("sender-logos:{}:{rev}", u8::from(on)));
            }
        }
    });
    ui.on_toggle_bimi_doh({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |on| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                ui.set_bimi_use_doh(on);
                let rev = DB.with(|db| {
                    db.borrow()
                        .as_ref()
                        .map(|store| store.publish_bimi_use_doh(on))
                        .unwrap_or(0)
                });
                let _ = theme_tx.send(format!("bimi-doh:{}:{rev}", u8::from(on)));
            }
        }
    });
    ui.on_show_conversations({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |on| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                ui.set_conversations(on);
                with_state(|w| {
                    if let Err(e) = w.show_conversations(on, &ui) {
                        ui.set_status(e.to_string().into());
                    }
                });
                let _ = theme_tx.send(format!("conversations:{}", u8::from(on)));
            }
        }
    });
    ui.on_toggle_focused({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |on| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                ui.set_focused_enabled(on);
                with_state(|w| {
                    if let Err(e) = w.toggle_focused(on, &ui) {
                        ui.set_status(e.to_string().into());
                    }
                });
                let _ = theme_tx.send(format!("focused:{}", u8::from(on)));
            }
        }
    });
    ui.on_select_inbox_tab({
        let weak = ui.as_weak();
        move |tab| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| {
                        if let Err(e) = w.select_inbox_tab(&tab, &ui) {
                            ui.set_status(e.to_string().into());
                        }
                    });
                }
            }
        }
    });
    ui.on_theme({
        let weak = ui.as_weak();
        let shared = shared_for_theme;
        move |s| {
            let _owner = &look_tx;
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                share(
                    &ui,
                    shared.as_ref(),
                    maktab_kit::shared::Choices {
                        theme: Some(shared_look::theme(&s)),
                        ..Default::default()
                    },
                );
            }
        }
    });
    ui.on_toggle_contact_photos({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |on| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                let rev = DB.with(|s| {
                    s.borrow()
                        .as_ref()
                        .map(|store| store.publish_show_contact_photos(on))
                        .unwrap_or(0)
                });
                with_state(|w| w.set_show_contact_photos(on, &ui));
                let _ = theme_tx.send(format!("contact-photos:{}:{rev}", u8::from(on)));
            }
        }
    });
    ui.on_set_undo_send_seconds({
        let theme_tx = theme_tx.clone();
        let weak = ui.as_weak();
        move |secs| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                let clamped = secs.clamp(0, 10) as u8;
                ui.set_undo_send_seconds(i32::from(clamped));
                let rev = DB.with(|s| {
                    s.borrow()
                        .as_ref()
                        .map(|store| store.publish_undo_send_seconds(clamped))
                        .unwrap_or(0)
                });
                let _ = theme_tx.send(format!("undo-send:{clamped}:{rev}"));
            }
        }
    });
    ui.on_undo_send({
        let weak = ui.as_weak();
        let send = send.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                with_state(|w| {
                    if !workspace_available(&ui) {
                        return;
                    }
                    if let Some(req) = w.cancel_latest_undo_send(&ui) {
                        dispatch(&send, w, &ui, Ok(Some(req)));
                    }
                });
            }
        }
    });
    ui.on_list_viewport({
        let weak = ui.as_weak();
        move |top, height| {
            with_state(|w| {
                if let Some(ui) = weak.upgrade() {
                    w.update_list_metrics(&ui);
                }
                w.set_list_viewport(top, height);
            });
        }
    });
    ui.on_remove_recipient({
        let weak = ui.as_weak();
        move |field_idx, addr| {
            if let Some(ui) = weak.upgrade() {
                AUTOCOMPLETE.with(|c| {
                    if let Some(worker) = c.borrow().as_ref() {
                        worker.clear();
                    }
                });
                with_edit(|w| w.remove_recipient(field_idx.max(0) as usize, &addr, &ui));
            }
        }
    });
    ui.on_add_alias({
        let weak = ui.as_weak();
        move |addr| {
            if let Some(ui) = weak.upgrade() {
                if !ui.get_busy() {
                    with_edit(|w| {
                        w.add_alias(&addr, &ui);
                    });
                }
            }
        }
    });
    ui.on_remove_alias({
        let weak = ui.as_weak();
        move |addr| {
            if let Some(ui) = weak.upgrade() {
                if !ui.get_busy() {
                    with_edit(|w| w.remove_alias(&addr, &ui));
                }
            }
        }
    });
    ui.on_pick_autocomplete({
        let weak = ui.as_weak();
        move |field_idx, addr| {
            if let Some(ui) = weak.upgrade() {
                with_edit(|w| w.pick_autocomplete(field_idx.max(0) as usize, &addr, &ui));
            }
        }
    });
    ui.on_dismiss_autocomplete({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                AUTOCOMPLETE.with(|c| {
                    if let Some(worker) = c.borrow().as_ref() {
                        worker.clear();
                    }
                });
                with_state(|w| w.set_autocomplete(-1, vec![], &ui));
            }
        }
    });
    ui.on_pick_contact_photo({
        let weak = ui.as_weak();
        move |choose| {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_busy() {
                return;
            }
            if !choose {
                with_edit(|w| w.set_contact_photo(None, &ui));
                return;
            }
            let mut pick_token = None;
            with_edit(|w| {
                pick_token = w.begin_contact_photo_pick(&ui);
            });
            let Some((form_ver, photo_gen)) = pick_token else {
                return;
            };
            let dialog = rfd::AsyncFileDialog::new()
                .set_title(i18n::tr("Choose contact photo"))
                .add_filter("Images", &["png", "jpg", "jpeg"])
                .set_parent(&ui.window().window_handle())
                .pick_file();
            let weak = ui.as_weak();
            let panel = leaving::FileSave::opening();
            std::thread::spawn(move || {
                let mut panel = panel;
                use base64::Engine;
                use std::io::Read;
                let file = attachments::block_on(dialog);
                panel.picked();
                let Some(file) = file else {
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        with_state(|w| w.cancel_contact_photo_pick(form_ver, photo_gen, &ui));
                    });
                    return;
                };
                let mut bytes = Vec::new();
                let encoded = std::fs::File::open(file.path()).ok().and_then(|f| {
                    f.take((avatar::MAX_PHOTO_BYTES + 1) as u64)
                        .read_to_end(&mut bytes)
                        .ok()?;
                    let decoded = avatar::decode_photo(&bytes).ok()?;
                    let png = avatar::encode_png(&decoded).ok()?;
                    Some(base64::engine::general_purpose::STANDARD.encode(png))
                });
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    with_state(|w| {
                        w.finish_contact_photo_pick(form_ver, photo_gen, encoded, &ui);
                    });
                });
            });
        }
    });
    ui.on_language({
        let weak = ui.as_weak();
        let shared = shared_for_language;
        move |s| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) { return; }
                let (pref, _, override_src) = i18n::select_language_pref(cli_lang_for_cb.as_deref(), &s);
                share(&ui, shared.as_ref(), maktab_kit::shared::Choices { language: Some(shared_look::language(pref)), ..Default::default() });
                if let Some(src) = override_src {
                    ui.set_status(
                        i18n::tr1("Saved language preference. {} overrides the language for this session.", &src).into(),
                    );
                }
            }
        }
    });
    ui.on_toggle_hijri({
        let weak = ui.as_weak();
        let theme_tx = theme_tx.clone();
        move |on| {
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                with_state(|w| w.set_hijri_dates(on, &ui));
                let _ = theme_tx.send(format!("hijri:{}", if on { "1" } else { "0" }));
            }
        }
    });
    let fields_ui = ui.as_weak();
    let rule_timer = std::rc::Rc::new(Timer::default());
    let check_queue = send.clone();
    RULE_CHECKER.with(|c| *c.borrow_mut() = Some((rule_timer.clone(), check_queue.clone())));
    RULES_UI.with(|c| *c.borrow_mut() = Some(ui.as_weak()));
    let sweep_ui = ui.as_weak();
    ui.on_sweep_change(move |kind, val| {
        tracing::debug!("Sweep selection changed");
        if let Some(ui) = sweep_ui.upgrade() {
            with_edit(|w| {
                w.sweep_change(kind.as_str(), val.as_str(), &ui);
            });
        }
    });
    let rule_opt_ui = ui.as_weak();
    ui.on_rule_option_changed(move || {
        if let Some(ui) = rule_opt_ui.upgrade() {
            with_edit(|w| {
                w.rule_option_changed(&ui);
            });
        }
    });
    ui.on_change_field(move |i, v| {
        if let Some(ui) = fields_ui.upgrade() {
            let idx = i.max(0) as usize;
            let mut query_job: Option<(String, String)> = None;
            let mut next = None;
            with_edit(|w| {
                query_job = w.handle_compose_field_change(idx, v, &ui);
                if w.rule_edited(i, &ui).is_some() {
                    next = Some(w.form_version);
                }
            });
            AUTOCOMPLETE.with(|c| {
                if let Some(worker) = c.borrow().as_ref() {
                    if let Some((acct, query)) = query_job {
                        worker.submit(acct, i, query);
                    } else {
                        worker.clear();
                    }
                }
            });
            if let Some(form) = next {
                schedule_rule_check(
                    rule_timer.clone(),
                    ui.as_weak(),
                    check_queue.clone(),
                    form,
                    Duration::from_millis(3500),
                );
            }
        }
    });
    ui.on_highlight_sieve(|s| server_rules::highlight(&s));
    ui.on_rule_suggestions(|values, query| {
        use slint::Model;
        let (prefix, tail) = query
            .rsplit_once(';')
            .map_or((String::new(), query.as_str()), |(prefix, s)| {
                (format!("{prefix}; "), s)
            });
        let q = tail.trim().to_lowercase();
        workspace::model(
            values
                .iter()
                .filter(|v| v.to_lowercase().contains(&q))
                .take(4)
                .map(|v| format!("{prefix}{v}").into())
                .collect(),
        )
    });
    // Provider settings are fixed destinations selected by the account editor.
    // Keep the modal open so unsaved list edits survive switching to webmail.
    let settings_ui = ui.as_weak();
    ui.on_open_provider_settings(move |url| {
        let weak = settings_ui.clone();
        let url = url.to_string();
        std::thread::spawn(move || {
            if provider::net::open_link(&url, provider::net::open_browser).is_err() {
                let _ = weak.upgrade_in_event_loop(|ui| {
                    if ui.get_form() == "Junk email" {
                        ui.set_status(i18n::tr("Could not open provider settings.").into());
                    }
                });
            }
        });
    });
    let link_ui = ui.as_weak();
    ui.on_open_link(move |url| {
        let Some(ui) = link_ui.upgrade().filter(workspace_available) else {
            return;
        };
        if mail_files::is_link(&url) {
            with_state(|w| {
                if w.mail_link(&url, &ui).is_err() {
                    ui.set_status(i18n::tr("Invalid mail link.").into())
                }
            });
            return;
        }
        match provider::net::link_allowed(&url) {
            Ok(url) => {
                let weak = ui.as_weak();
                // Starting a browser can take a moment; never on the UI thread.
                std::thread::spawn(move || {
                    if provider::net::open_link(&url, provider::net::open_browser).is_err() {
                        tracing::warn!("Browser launch failed");
                        let _ = weak.upgrade_in_event_loop(|ui| {
                            ui.set_status(i18n::tr("Could not open the link.").into());
                        });
                    }
                });
            }
            Err(why) => ui.set_status(why.message().into()),
        }
    });
    viewer_pane::install(&ui, send.clone());
    ui.global::<Keys>()
        .on_latin(|text| keyboard_layout::normalize_shortcut_key(&text).into());
    compose_pane::install(
        &ui,
        compose_pane::ComposeHostCallbacks {
            run_job: compose_runner(&ui),
            submit_autocomplete: Rc::new(move |session_id, acct, field, query| {
                LAST_COMPOSE_AC_SESSION.with(|c| c.set(Some(session_id)));
                AUTOCOMPLETE.with(|c| {
                    c.borrow()
                        .as_ref()
                        .map(|worker| worker.submit(acct, field, query))
                })
            }),
            cancel_autocomplete: Rc::new(move |session_id| {
                let should_clear = LAST_COMPOSE_AC_SESSION.with(|c| {
                    if c.get() == Some(session_id) {
                        c.set(None);
                        true
                    } else {
                        false
                    }
                });
                if should_clear {
                    AUTOCOMPLETE.with(|c| {
                        if let Some(worker) = c.borrow().as_ref() {
                            worker.clear();
                        }
                    });
                }
            }),
            resolve_avatar: Rc::new(move |account, name, addr, policy| {
                STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|b| {
                            b.as_ref()
                                .map(|w| w.resolve_ui_avatar(account, name, addr, policy))
                        })
                        .unwrap_or_else(|| avatar::ResolvedAvatar::initials_only(name, addr))
                })
            }),
            resolve_policy: Rc::new(move |account, recipients, field_opt, addr, eligible| {
                STATE.with(|cell| {
                    cell.try_borrow()
                        .ok()
                        .and_then(|b| {
                            b.as_ref().map(|w| match field_opt {
                                Some(fi) => {
                                    recipients.recipient_chip_avatar_policy(account, fi, addr, w)
                                }
                                None => recipients
                                    .autocomplete_avatar_policy(account, addr, eligible, w),
                            })
                        })
                        .unwrap_or_else(avatar::AvatarPolicy::trusted_surface)
                })
            }),
            request_visible_avatars: Rc::new(move || {
                STATE.with(|cell| {
                    if let Ok(b) = cell.try_borrow() {
                        if let Some(w) = b.as_ref() {
                            w.request_visible_avatars();
                        }
                    }
                });
            }),
            load_saved_pictures: Rc::new(move |session_id, account, draft_id, pic_ids| {
                let Some(store) = DB.with(|db| db.borrow().clone()) else {
                    return;
                };
                std::thread::spawn(move || {
                    use base64::Engine;
                    let Ok(rec) = store.record(&account, "drafts", &draft_id) else {
                        return;
                    };
                    let mut decoded = Vec::new();
                    for att in rec["attachments"].as_array().into_iter().flatten() {
                        let fid = store::val(att, "/fileId");
                        if !pic_ids.iter().any(|p| p == &fid) {
                            continue;
                        }
                        let Some(b64) = att["contentBytes"].as_str().filter(|s| !s.is_empty())
                        else {
                            continue;
                        };
                        let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(b64) else {
                            continue;
                        };
                        let Ok(img) = image::load_from_memory(&raw) else {
                            continue;
                        };
                        let rgba = img.into_rgba8();
                        let (w, h) = (rgba.width(), rgba.height());
                        decoded.push((fid, rgba.into_raw(), w, h, raw));
                    }
                    if !decoded.is_empty() {
                        let _ = slint::invoke_from_event_loop(move || {
                            compose_pane::apply_saved_picture_previews(session_id, decoded);
                        });
                    }
                });
            }),
            notify_status: {
                let weak = ui.as_weak();
                Rc::new(move |msg, undoable| {
                    if let Some(ui) = weak.upgrade() {
                        if undoable {
                            ui.set_show_undo(true);
                        }
                        if !msg.is_empty() {
                            ui.set_status(msg.into());
                        }
                    }
                })
            },
            check_names: Rc::new(move |account, token| {
                DB.with(|cell| {
                    cell.borrow()
                        .as_ref()
                        .and_then(|s| {
                            s.autocomplete_people_with_eligibility(account, token, 10)
                                .ok()
                        })
                        .unwrap_or_default()
                        .into_iter()
                        .map(
                            |(display_name, email, _eligible)| send_guard::NameCandidate {
                                display_name,
                                email,
                            },
                        )
                        .collect()
                })
            }),
        },
    );
    ui.on_compose_show_inline(|| {
        leaving::person_works();
        compose_pane::show_inline_drafts()
    });
    ui.on_attachment({
        let weak = ui.as_weak();
        let send = send.clone();
        move |action, i| {
            leaving::person_works();
            let Some(ui) = weak.upgrade() else { return };
            if !workspace_available(&ui) {
                return;
            }
            let i = i.max(0) as usize;
            // What Bareed does with the file itself: show it, print it, copy it, save them all.
            if matches!(
                action.as_str(),
                "Preview" | "Quick print" | "Print" | "Copy" | "Save all"
            ) {
                let mut file = None;
                let mut files = Vec::new();
                with_state(|w| {
                    file = w.attachment_source(i);
                    files = w.attachment_sources();
                });
                match (action.as_str(), file) {
                    ("Save all", _) => viewer_pane::save_all(files),
                    ("Preview", Some(file)) => viewer_pane::open(file),
                    ("Quick print", Some(file)) => viewer_pane::quick_print(file),
                    ("Print", Some(file)) => viewer_pane::print(file),
                    ("Copy", Some(file)) => viewer_pane::copy(file),
                    _ => {}
                }
                return;
            }
            with_state(|w| {
                if action == "Open" {
                    if let Some(mut file) = w.attachment_source(i).filter(|file| {
                        matches!(attachments::extension(&file.name).as_str(), "eml" | "msg")
                    }) {
                        file.can_open = false;
                        viewer_pane::open_message(file);
                        return;
                    }
                    let job = w
                        .attachment_job(i, None)
                        .ok_or(i18n::tr("Select an attachment."));
                    dispatch(&send, w, &ui, job.map(Some).map_err(Into::into));
                    return;
                }
                let Some(name) = w.attachment_name(i) else {
                    return;
                };
                // Said before asking for a place; the job refuses it too.
                if let Some(why) = attachments::unsafe_to_save(&name) {
                    ui.set_status(why.into());
                    return;
                }
                // The job names the file by id now, so the dialog saves this file.
                let Some(mut job) = w.attachment_job(i, Some(String::new())) else {
                    return;
                };
                // The dialog is started here, on the UI thread (macOS needs that),
                // and awaited on another thread so the window keeps responding.
                let dialog = rfd::AsyncFileDialog::new()
                    .set_title(i18n::tr("Save attachment"))
                    .set_file_name(&name)
                    .set_parent(&ui.window().window_handle())
                    .save_file();
                let weak = ui.as_weak();
                let send = send.clone();
                let (view, id) = (w.view_version, w.selected_id());
                let saving = leaving::FileSave::begin();
                std::thread::spawn(move || {
                    let Some(file) = attachments::block_on(dialog) else {
                        return;
                    };
                    let path = file.path().to_string_lossy().into_owned();
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        // Until the job in the queue counts by itself.
                        let _saving = saving;
                        with_state(|w| {
                            // Save the file the dialog was opened for, not whatever is shown now.
                            if !workspace_available(&ui) {
                                return;
                            }
                            if w.view_version != view || w.selected_id() != id {
                                ui.set_status(
                                    i18n::tr(
                                        "The message changed before the file was saved. Try again.",
                                    )
                                    .into(),
                                );
                                return;
                            }
                            job["path"] = path.into();
                            dispatch(&send, w, &ui, Ok(Some(job)));
                        })
                    });
                });
            })
        }
    });
    wire_formatting(&ui, || DB.with(|db| db.borrow().clone()));
    ui.on_picture({
        let weak = ui.as_weak();
        move |paste, at| {
            let Some(ui) = weak.upgrade() else { return };
            with_state(|w| {
                if ui.get_busy() || w.attaching > 0 {
                    return;
                }
                let dialog = (!paste).then(|| {
                    rfd::AsyncFileDialog::new()
                        .set_title(i18n::tr("Insert picture"))
                        .add_filter(i18n::tr("Pictures"), &["png", "jpg", "jpeg", "gif", "webp"])
                        .set_parent(&ui.window().window_handle())
                        .pick_file()
                });
                let form = w.form_version;
                w.attaching += 1;
                let weak = ui.as_weak();
                let panel = if paste {
                    leaving::FileSave::begin()
                } else {
                    leaving::FileSave::opening()
                };
                std::thread::spawn(move || {
                    let mut panel = panel;
                    let result = pictures::guard_insert(|| match dialog {
                        None => pictures::insert(None).map(Some),
                        Some(dialog) => {
                            let file = attachments::block_on(dialog);
                            panel.picked();
                            file.map(|file| pictures::insert(Some(file.path().to_owned())))
                                .transpose()
                        }
                    });
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        let mut inserted = false;
                        with_state(|w| {
                            let previous = w.preview_version;
                            w.add_picture(form, at.max(0) as usize, result, &ui);
                            inserted = previous != w.preview_version;
                        });
                        if inserted {
                            ui.invoke_format_text("Preview".into(), 0, 0, "".into());
                        }
                    });
                });
            });
        }
    });
    ui.on_attach_files({
        let weak = ui.as_weak();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if ui.get_form().is_empty() || ui.get_cat_manage_open() {
                return;
            }
            with_edit(|w| {
                let dialog = rfd::AsyncFileDialog::new()
                    .set_title(i18n::tr("Attach files"))
                    .set_parent(&ui.window().window_handle())
                    .pick_files();
                w.attaching += 1;
                let (form, (used, count)) = (w.form_version, w.compose_size());
                let weak = ui.as_weak();
                let panel = leaving::FileSave::opening();
                // Files are read here, off the UI thread.
                std::thread::spawn(move || {
                    let mut panel = panel;
                    let picked = attachments::block_on(dialog).unwrap_or_default();
                    panel.picked();
                    let paths: Vec<PathBuf> = picked.iter().map(|f| f.path().to_owned()).collect();
                    let (files, problems) = attachments::read_picked(&paths, used, count);
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        with_state(|w| w.add_files(form, files, problems, &ui))
                    });
                });
            })
        }
    });
    ui.on_account_setting({
        let weak = ui.as_weak();
        let send = send.clone();
        move |action, i| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                with_state(|w| {
                    if workspace_available(&ui) {
                        let result = w.account_setting(&action, i.max(0) as usize, &ui);
                        dispatch(&send, w, &ui, result);
                    }
                })
            }
        }
    });
    ui.on_remove_file({
        let weak = ui.as_weak();
        move |i| {
            if let Some(ui) = weak.upgrade() {
                with_edit(|w| w.remove_file(i.max(0) as usize, &ui))
            }
        }
    });
    ui.on_drag_rule({
        let weak = ui.as_weak();
        let send = send.clone();
        move |index, delta| {
            if let Some(ui) = weak.upgrade() {
                with_state(|w| {
                    if workspace_available(&ui) {
                        let result = w.drag_server_rule(index as usize, delta as isize);
                        dispatch(&send, w, &ui, result);
                    }
                });
            }
        }
    });
    ui.on_toggle_rule_row({
        let weak = ui.as_weak();
        let send = send.clone();
        move |index| {
            if let Some(ui) = weak.upgrade() {
                with_state(|w| {
                    if workspace_available(&ui) {
                        let result = w.toggle_rule_row(index.max(0) as usize, &ui);
                        dispatch(&send, w, &ui, result);
                    }
                });
            }
        }
    });
    ui.on_rule_click({
        let weak = ui.as_weak();
        move |index, ctrl, shift| {
            if let Some(ui) = weak.upgrade() {
                with_state(|w| {
                    if workspace_available(&ui) {
                        if let Err(e) = w.rule_click(index.max(0) as usize, ctrl, shift, &ui) {
                            ui.set_status(e.to_string().into());
                        }
                    }
                });
            }
        }
    });
    ui.on_rule_group({
        let weak = ui.as_weak();
        move |index, how| {
            if let Some(ui) = weak.upgrade() {
                with_state(|w| {
                    if workspace_available(&ui) {
                        if let Err(e) = w.rule_group(index.max(0) as usize, &how, &ui) {
                            ui.set_status(e.to_string().into());
                        }
                    }
                });
            }
        }
    });
    ui.on_open_rule({
        let weak = ui.as_weak();
        let send = send.clone();
        move |index| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                with_state(|w| {
                    if workspace_available(&ui) {
                        let result = w.open_rule(index.max(0) as usize, &ui);
                        dispatch(&send, w, &ui, result);
                    }
                });
            }
        }
    });
    ui.on_row_context({
        let weak = ui.as_weak();
        move |i| {
            let mut menu = Default::default();
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| menu = w.begin_message_menu(i as usize, false, &ui));
            }
            menu
        }
    });
    ui.on_card_context({
        let weak = ui.as_weak();
        move |i| {
            let mut menu = Default::default();
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| menu = w.begin_message_menu(i as usize, true, &ui));
            }
            menu
        }
    });
    ui.on_message_children(move |group| {
        let mut items = Default::default();
        with_state(|w| items = w.message_children(&group));
        items
    });
    ui.on_row_command({
        let weak = ui.as_weak();
        let send = send.clone();
        move |i, action| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    let result = w.take_message_action(i as usize, &action, &ui);
                    dispatch(&send, w, &ui, result);
                });
            }
        }
    });
    ui.on_row_quick_action({
        let weak = ui.as_weak();
        let send = send.clone();
        move |i, action| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    let result = w.row_quick_action(i as usize, &action, &ui);
                    dispatch(&send, w, &ui, result);
                });
            }
        }
    });
    ui.on_set_mail_zoom({
        let weak = ui.as_weak();
        let theme_tx = theme_tx.clone();
        move |pct| {
            let Some(ui) = weak.upgrade() else { return };
            let clamped = pct.clamp(70, 200);
            ui.set_mail_zoom(clamped);
            pictures::mail::set_zoom(&ui, clamped);
            let _ = theme_tx.send(format!("mail-zoom:{clamped}"));
        }
    });
    ui.on_cmd({
        let weak = ui.as_weak();
        let send = send.clone();
        let theme_tx = theme_tx.clone();
        move |s| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                with_state(|w| {
                    if workspace_available(&ui) {
                        let result = w.command(&s, &ui);
                        if let Some(saved) = w.sort_save.take() {
                            let _ = theme_tx.send(saved);
                        }
                        dispatch(&send, w, &ui, result);
                    }
                })
            }
        }
    });
    ui.on_submit({
        let weak = ui.as_weak();
        let send = send.clone();
        move |s| {
            if let Some(ui) = weak.upgrade() {
                if s == workspace::CHOOSE_CERTIFICATE {
                    choose_bridge_certificate(&ui);
                    return;
                }
                with_state(|w| {
                    let retry = w.sign_in.is_some()
                        && matches!(s.as_str(), "Sign in with Google" | "Continue");
                    if !ui.get_cat_manage_open()
                        && (!ui.get_busy()
                            || (s == "Cancel" && !ui.get_form_lock_dismiss())
                            || retry)
                    {
                        w.form_submitted(&s);
                        let result = w.submit(&s, &ui);
                        dispatch(&send, w, &ui, result);
                    }
                })
            }
        }
    });
    macro_rules! nav {
        ($callback:ident,$method:ident) => {
            ui.$callback({
                let weak = ui.as_weak();
                move |i| {
                    leaving::person_works();
                    if let Some(ui) = weak.upgrade() {
                        if workspace_available(&ui) {
                            with_state(|w| {
                                if let Err(e) = w.$method(i as usize, &ui) {
                                    ui.set_status(e.to_string().into());
                                }
                            })
                        }
                    }
                }
            });
        };
    }
    nav!(on_select_account, switch_account);
    ui.on_resolve_conflict({
        let weak = ui.as_weak();
        let send = send.clone();
        move |account, operation, choice| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    let result = w.resolve_conflict(&account, &operation, &choice, &ui);
                    dispatch(&send, w, &ui, result);
                });
            }
        }
    });
    ui.on_switcher_opened(|source| with_state(|w| w.switcher_opened(&source)));
    ui.on_add_account_provider({
        let weak = ui.as_weak();
        let send = send.clone();
        move |provider| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    let result = w.add_account_provider(&provider, &ui);
                    dispatch(&send, w, &ui, result);
                });
            }
        }
    });
    ui.on_pick_row({
        let weak = ui.as_weak();
        move |i, ctrl, shift| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| {
                        if let Err(e) = w.pick_with(i.max(0) as usize, ctrl, shift, &ui) {
                            ui.set_status(e.to_string().into());
                        }
                    })
                }
            }
        }
    });
    ui.on_tick_row({
        let weak = ui.as_weak();
        move |i, shift| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    if let Err(e) = w.tick_row(i.max(0) as usize, shift, &ui) {
                        ui.set_status(e.to_string().into());
                    }
                });
            }
        }
    });
    nav!(on_select_folder, pick_folder);
    nav!(on_select_favorite_folder, pick_favorite_folder);
    nav!(on_select_saved_search, open_saved_search);
    ui.on_toggle_favorite_folder({
        let weak = ui.as_weak();
        let theme_tx = theme_tx.clone();
        move |i| {
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| match w.toggle_favorite_folder(i.max(0) as usize, &ui) {
                        Ok(Some((acct, ids))) => {
                            if let Ok(payload) = serde_json::to_string(&(acct, ids)) {
                                let _ = theme_tx.send(format!("favorite-folders:{payload}"));
                            }
                        }
                        Ok(None) => {}
                        Err(e) => ui.set_status(e.to_string().into()),
                    });
                }
            }
        }
    });
    ui.on_remove_favorite_folder({
        let weak = ui.as_weak();
        let theme_tx = theme_tx.clone();
        move |i| {
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| match w.remove_favorite_folder(i.max(0) as usize, &ui) {
                        Ok(Some((acct, ids))) => {
                            if let Ok(payload) = serde_json::to_string(&(acct, ids)) {
                                let _ = theme_tx.send(format!("favorite-folders:{payload}"));
                            }
                        }
                        Ok(None) => {}
                        Err(e) => ui.set_status(e.to_string().into()),
                    });
                }
            }
        }
    });
    // The folder pane's menus, keys and drops (see workspace::folders).
    fn folder_outcome(
        send: &WorkQueues,
        theme_tx: &SettingsSender,
        w: &mut Workspace,
        ui: &Desktop,
        result: Result<workspace::FolderOutcome>,
    ) {
        match result {
            Ok(out) => {
                if let Some(save) = out.save {
                    let _ = theme_tx.send(save);
                }
                if out.job.is_some() {
                    dispatch(send, w, ui, Ok(out.job));
                }
            }
            Err(e) => ui.set_status(e.to_string().into()),
        }
    }
    ui.on_folder_context({
        let weak = ui.as_weak();
        move |target| {
            let mut menu = Vec::new();
            if weak.upgrade().is_some_and(|ui| workspace_available(&ui)) {
                with_state(|w| menu = w.folder_context(&target));
            }
            slint::ModelRc::new(slint::VecModel::from(menu))
        }
    });
    ui.on_folder_command({
        let weak = ui.as_weak();
        let send = send.clone();
        let theme_tx = theme_tx.clone();
        move |action| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    let result = w.folder_command(&action, &ui);
                    folder_outcome(&send, &theme_tx, w, &ui, result);
                });
            }
        }
    });
    ui.on_folder_key({
        let weak = ui.as_weak();
        let send = send.clone();
        let theme_tx = theme_tx.clone();
        move |target, key| {
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    let result = w.folder_key(&target, &key, &ui);
                    folder_outcome(&send, &theme_tx, w, &ui, result);
                });
            }
        }
    });
    ui.on_drop_folder({
        let weak = ui.as_weak();
        let send = send.clone();
        let theme_tx = theme_tx.clone();
        move |from, onto| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    let result = w.drop_folder(&from, &onto, &ui);
                    folder_outcome(&send, &theme_tx, w, &ui, result);
                });
            }
        }
    });
    #[cfg(windows)]
    {
        ui.set_can_drag_files(true);
        ui.on_export_row_drag({
            let weak = ui.as_weak();
            move || {
                let Some(store) = DB.with(|c| c.borrow().clone()) else {
                    return;
                };
                let weak = weak.clone();
                with_state(|w| {
                    let ids = w.drag_ids();
                    if ids.is_empty() {
                        return;
                    }
                    let account = w.current().id.clone();
                    std::thread::spawn(move || {
                        let prepare = || -> Result<_> {
                            let dir = tempfile::tempdir()?;
                            let mut files = vec![];
                            for (i, id) in ids.iter().enumerate() {
                                let path = dir.path().join(format!("Message {}.eml", i + 1));
                                jobs::message_source(&store, &account, id)?.drag_copy(&path)?;
                                files.push(path);
                            }
                            Ok((dir, files))
                        };
                        let prepared = prepare().ok();
                        let _ = weak.upgrade_in_event_loop(move |ui| {
                            if let Some((_dir, files)) = prepared {
                                // Don't start a delayed drag after the button has been released.
                                if unsafe { windows_sys::Win32::UI::Input::KeyboardAndMouse::GetAsyncKeyState(1) } < 0
                                    && mail_files::drag(&files).is_ok()
                                {
                                    return;
                                }
                            }
                            ui.set_status(i18n::tr("Cannot save message.").into());
                        });
                    });
                });
            }
        });
    }
    ui.on_begin_row_drag({
        let weak = ui.as_weak();
        move |row| {
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| w.begin_row_drag(row.max(0) as usize, &ui));
            }
        }
    });
    ui.on_row_drag_over({
        let weak = ui.as_weak();
        move |onto, copy| {
            if let Some(ui) = weak.upgrade() {
                with_state(|w| w.drag_over(&onto, copy, &ui));
            }
        }
    });
    ui.on_cancel_row_drag({
        move || {
            with_state(|w| w.cancel_row_drag());
        }
    });
    ui.on_drop_rows({
        let weak = ui.as_weak();
        let send = send.clone();
        move |row, onto, copy| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    let result = w.drop_rows(row.max(0) as usize, &onto, copy, &ui);
                    dispatch(&send, w, &ui, result);
                });
            }
        }
    });
    nav!(on_select_row, pick);
    nav!(on_detach_row, detach_row);
    nav!(on_thread_pick, thread_pick);
    ui.on_conversation_action({
        let weak = ui.as_weak();
        move |action| {
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| w.conversation_action(&action, &ui));
            }
        }
    });
    nav!(on_sender_card, sender_card);
    nav!(on_pick_day, pick_day);
    nav!(on_pick_event, pick_event);
    ui.on_pick_bar({
        let weak = ui.as_weak();
        move |id, i| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| {
                        if let Err(e) = w.pick_bar(&id, i.max(0) as usize, &ui) {
                            ui.set_status(e.to_string().into());
                        }
                    })
                }
            }
        }
    });
    ui.on_toggle_calendar({
        let weak = ui.as_weak();
        let send = send.clone();
        move |id| {
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| {
                        let result = w.toggle_calendar(&id, &ui);
                        dispatch(&send, w, &ui, result);
                    })
                }
            }
        }
    });
    ui.on_toggle_calendar_reminders({
        let weak = ui.as_weak();
        let send = send.clone();
        move |id| {
            let Some(ui) = weak.upgrade() else { return };
            if workspace_available(&ui) {
                with_state(|w| {
                    let result = w.toggle_calendar_reminders(&id, &ui);
                    dispatch(&send, w, &ui, result);
                })
            }
        }
    });
    ui.on_set_calendar_view({
        let weak = ui.as_weak();
        let theme_tx = theme_tx.clone();
        move |view_str| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                if !workspace_available(&ui) {
                    return;
                }
                let view = calendar::CalendarView::parse(&view_str);
                with_state(|w| {
                    if let Err(e) = w.set_calendar_view(view, &ui) {
                        ui.set_status(e.to_string().into());
                    }
                });
                let _ = theme_tx.send(format!("cal-view:{}", view.as_str()));
            }
        }
    });
    ui.on_pick_calendar_event({
        let weak = ui.as_weak();
        move |id, date| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| {
                        if let Err(e) = w.pick_calendar_event(&id, &date, &ui) {
                            ui.set_status(e.to_string().into());
                        }
                    });
                }
            }
        }
    });
    ui.on_drag_event({
        let weak = ui.as_weak();
        move |id, date, days, minutes| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    if let Err(e) = w.drag_event(&id, &date, days, minutes, &ui) {
                        ui.set_status(e.to_string().into());
                    }
                });
            }
        }
    });
    ui.on_move_event({
        let weak = ui.as_weak();
        let send = send.clone();
        move |id, date, days, minutes, resize| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    let result = w.move_event(&id, &date, days, minutes, resize, &ui);
                    dispatch(&send, w, &ui, result);
                });
            }
        }
    });
    ui.on_directory_command({
        let weak = ui.as_weak();
        let send = send.clone();
        move |command, id| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| {
                    let result = w.directory_command(&command, &id, &ui);
                    dispatch(&send, w, &ui, result);
                });
            }
        }
    });
    ui.on_pick_schedule({
        let weak = ui.as_weak();
        move |key| {
            if let Some(ui) = weak.upgrade().filter(workspace_available) {
                with_state(|w| w.pick_schedule(&key, &ui));
            }
        }
    });
    ui.on_create_event_at({
        let weak = ui.as_weak();
        move |col, hour| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| {
                        if let Err(e) =
                            w.create_event_at(col.max(0) as usize, hour.max(0) as u32, &ui)
                        {
                            ui.set_status(e.to_string().into());
                        }
                    });
                }
            }
        }
    });
    ui.on_pick_grid_day({
        let weak = ui.as_weak();
        move |col| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| {
                        if let Err(e) = w.pick_grid_day(col.max(0) as usize, &ui) {
                            ui.set_status(e.to_string().into());
                        }
                    });
                }
            }
        }
    });
    ui.on_load_more_agenda({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| {
                        if let Err(e) = w.load_more_agenda(&ui) {
                            ui.set_status(e.to_string().into());
                        }
                    });
                }
            }
        }
    });
    ui.on_mini_shift_month({
        let weak = ui.as_weak();
        move |delta| {
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| {
                        if let Err(e) = w.mini_shift_month(delta, &ui) {
                            ui.set_status(e.to_string().into());
                        }
                    });
                }
            }
        }
    });
    ui.on_mini_pick_day({
        let weak = ui.as_weak();
        move |i| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| {
                        if let Err(e) = w.mini_pick_day(i.max(0) as usize, &ui) {
                            ui.set_status(e.to_string().into());
                        }
                    });
                }
            }
        }
    });
    ui.on_mini_toggle_picker({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| w.mini_toggle_picker(&ui));
                }
            }
        }
    });
    ui.on_mini_shift_year({
        let weak = ui.as_weak();
        move |delta| {
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| w.mini_shift_year(delta, &ui));
                }
            }
        }
    });
    ui.on_mini_jump_year({
        let weak = ui.as_weak();
        move |year| {
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| {
                        if let Err(e) = w.mini_jump_year(&year, &ui) {
                            ui.set_status(e.to_string().into());
                        }
                    });
                }
            }
        }
    });
    ui.on_mini_pick_month({
        let weak = ui.as_weak();
        move |month| {
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| {
                        if let Err(e) = w.mini_pick_month(month.max(1) as u32, &ui) {
                            ui.set_status(e.to_string().into());
                        }
                    });
                }
            }
        }
    });
    ui.on_toggle_category({
        let weak = ui.as_weak();
        let send = send.clone();
        move |name, add| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| {
                        let result = w.toggle_category(&name, add, &ui);
                        dispatch(&send, w, &ui, result);
                    })
                }
            }
        }
    });
    ui.on_open_category_dialog({
        let weak = ui.as_weak();
        move |new_only| {
            leaving::person_works();
            if let Some(ui) = weak.upgrade() {
                if workspace_available(&ui) {
                    with_state(|w| w.open_category_dialog(new_only, &ui));
                }
            }
        }
    });
    ui.on_close_category_dialog({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade().filter(|ui| ui.get_cat_manage_open()) {
                with_state(|w| w.close_category_dialog(&ui));
            }
        }
    });
    ui.on_pick_category_color({
        let weak = ui.as_weak();
        move |code| {
            if let Some(ui) = weak.upgrade().filter(category_dialog_ready) {
                with_state(|w| w.pick_category_color(&code, &ui));
            }
        }
    });
    ui.on_start_edit_category({
        let weak = ui.as_weak();
        move |id| {
            if let Some(ui) = weak.upgrade().filter(category_dialog_ready) {
                if !leaving::asks_before_category(&ui, &id) {
                    with_state(|w| w.start_edit_category(&id, &ui));
                }
            }
        }
    });
    ui.on_cancel_edit_category({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade().filter(category_dialog_ready) {
                with_state(|w| w.cancel_edit_category(&ui));
            }
        }
    });
    ui.on_save_category({
        let weak = ui.as_weak();
        let send = send.clone();
        move || {
            if let Some(ui) = weak.upgrade().filter(category_dialog_ready) {
                with_state(|w| {
                    let result = w.save_category(&ui);
                    dispatch(&send, w, &ui, result);
                });
            }
        }
    });
    ui.on_start_delete_category({
        let weak = ui.as_weak();
        move |id| {
            if let Some(ui) = weak.upgrade().filter(category_dialog_ready) {
                with_state(|w| w.start_delete_category(&id, &ui));
            }
        }
    });
    ui.on_cancel_delete_category({
        let weak = ui.as_weak();
        move || {
            if let Some(ui) = weak.upgrade().filter(category_dialog_ready) {
                with_state(|w| w.cancel_delete_category(&ui));
            }
        }
    });
    ui.on_delete_category({
        let weak = ui.as_weak();
        let send = send.clone();
        move |id| {
            if let Some(ui) = weak.upgrade().filter(category_dialog_ready) {
                with_state(|w| {
                    let result = w.delete_category(&id, &ui);
                    dispatch(&send, w, &ui, result);
                });
            }
        }
    });
    let search_timer = Rc::new(Timer::default());
    ui.on_search_now({
        let weak = ui.as_weak();
        move |_| {
            leaving::person_works();
            if !weak.upgrade().is_some_and(|ui| workspace_available(&ui)) {
                return;
            }
            // The rows shown stop being actionable at once; the search
            // itself waits for a pause in typing, and for a dialog open
            // then to close (see `Workspace::search_due`).
            with_state(|w| w.search_edited());
            if let Some(ui) = weak.upgrade() {
                with_state(|w| look_up_people(w, &ui));
            }
            let weak = weak.clone();
            search_timer.start(
                TimerMode::SingleShot,
                Duration::from_millis(160),
                move || {
                    if let Some(ui) = weak.upgrade() {
                        with_state(|w| {
                            if let Err(e) = w.search_due(&ui) {
                                ui.set_status(e.to_string().into());
                            }
                        })
                    }
                },
            );
        }
    });
    ui.on_save_ribbon_mode({
        let weak = ui.as_weak();
        let theme_tx = theme_tx.clone();
        move |classic| {
            tracing::info!(classic = classic, "Ribbon layout changed");
            if theme_tx
                .send(format!("classic-ribbon:{}", u8::from(classic)))
                .is_err()
            {
                if let Some(ui) = weak.upgrade() {
                    ui.set_status(i18n::tr("Could not save the ribbon layout.").into());
                }
            }
        }
    });
    ui.on_ribbon_hidden_changed({
        let weak = ui.as_weak();
        let theme_tx = theme_tx.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            let _ = theme_tx.send(format!("ribbon-hidden:{}", workspace::ribbon_hidden(&ui)));
        }
    });
    // Keyboard shortcuts like Outlook's (see shortcuts.rs) and the filter row.
    set_shortcut_help(&ui);
    wire_notices(&ui);
    ui.on_choose_shortcut_scheme({
        let weak = ui.as_weak();
        let tx = theme_tx.clone();
        move |scheme| {
            let Some(ui) = weak.upgrade() else { return };
            if (0..4).contains(&scheme) && scheme != ui.get_shortcut_scheme() {
                ui.set_shortcut_scheme(scheme);
                set_shortcut_help(&ui);
                tracing::info!(event = "shortcuts.scheme_changed", scheme);
                let _ = tx.send(format!("shortcut-scheme:{scheme}"));
            }
        }
    });
    ui.on_shortcut({
        let weak = ui.as_weak();
        let send = send.clone();
        let theme_tx = theme_tx.clone();
        move |text, ctrl, shift, alt, typing| {
            let Some(ui) = weak.upgrade() else {
                return "".into();
            };
            let out = handle_shortcut(
                &ui,
                &text,
                ctrl,
                shift,
                alt,
                typing,
                |command| {
                    leaving::person_works();
                    with_state(|w| {
                        let result = w.submit(command, &ui);
                        dispatch(&send, w, &ui, result);
                    });
                },
                |command| {
                    leaving::person_works();
                    with_state(|w| {
                        let result = w.shortcut(command, &ui);
                        dispatch(&send, w, &ui, result);
                    });
                    if matches!(
                        command,
                        "Calendar day"
                            | "Calendar work week"
                            | "Calendar week"
                            | "Calendar month"
                            | "Calendar agenda"
                    ) {
                        let _ = theme_tx.send(format!("cal-view:{}", ui.get_cal_view()));
                    }
                },
            );
            if matches!(out.as_str(), "Zoom in" | "Zoom out" | "Reset zoom") {
                let _ = theme_tx.send(format!("mail-zoom:{}", ui.get_mail_zoom()));
            }
            out
        }
    });
    ui.on_search_filter({
        let weak = ui.as_weak();
        move |choice| {
            let Some(ui) = weak.upgrade() else { return };
            if !workspace_available(&ui) {
                return;
            }
            with_state(|w| {
                if let Err(e) = w.filter_choice(&choice, &ui) {
                    ui.set_status(e.to_string().into());
                }
            });
        }
    });
    ui.on_search_hint({
        let weak = ui.as_weak();
        let recents_tx = theme_tx.clone();
        move |what, i| {
            let Some(ui) = weak.upgrade() else { return };
            if !workspace_available(&ui) {
                return;
            }
            with_state(|w| match what.as_str() {
                "show" => look_up_people(w, &ui),
                "pick" => {
                    if let Err(e) = w.pick_hint(i.max(0) as usize, &ui) {
                        ui.set_status(e.to_string().into());
                    }
                }
                "forget" => w.forget_hint(i.max(0) as usize, &ui),
                "used" => {
                    w.remember_search(&ui);
                    w.hide_hints(&ui);
                }
                _ => w.hide_hints(&ui),
            });
            // At once: what was just cleared must not come back after a quick exit.
            with_state(|w| {
                for saved in w.recents_save.drain(..) {
                    let _ = recents_tx.send(saved);
                }
            });
        }
    });
    let version = Cell::new(u64::MAX);
    let undo_send_timer = Timer::default();
    undo_send_timer.start(TimerMode::Repeated, Duration::from_secs(1), {
        let weak = ui.as_weak();
        let send = send.clone();
        move || {
            let Some(ui) = weak.upgrade() else { return };
            if stopping() {
                return;
            }
            with_state(|w| {
                let due = w.tick_undo_sends(chrono::Utc::now(), &ui);
                for (account, req) in due {
                    let provider = w
                        .accounts
                        .iter()
                        .find(|a| a.id == account)
                        .map(|a| a.provider.as_str())
                        .unwrap_or("outlook");
                    let _ = send.submit(
                        Work {
                            pending: None,
                            saving: None,
                            sign_in: None,
                            account,
                            view: u64::MAX,
                            form: u64::MAX,
                            request: req,
                            category_toggle: None,
                            cancel: None,
                            sync_gen: 0,
                            _files: vec![],
                        },
                        provider,
                    );
                }
            });
        }
    });
    let updates = Timer::default();
    let tick = Cell::new(0u32);
    let scheduled = RefCell::new(std::collections::VecDeque::<(String, Value)>::new());
    let last_calendar = RefCell::new(std::collections::HashMap::new());
    let last_auto_reply = RefCell::new(std::collections::HashMap::new());
    updates.start(TimerMode::Repeated, Duration::from_secs(2), {
        let weak = ui.as_weak();
        let send = send.clone();
        let recents_tx = theme_tx.clone();
        move || {
            if let Some(ui) = weak.upgrade() {
                if ui.get_in_tray() && !tray_ready() {
                    bring_forward(&ui);
                }
                DB.with(|d| {
                    let db = d.borrow();
                    let Some(store) = db.as_ref() else { return };
                    if stopping() {
                        return;
                    }
                    let revision = store.revision.load(std::sync::atomic::Ordering::Acquire);
                    let clock = tick.get();
                    tick.set(clock.wrapping_add(1));
                    retranslate_when_free(&ui);
                    with_state(|w| {
                        for saved in w.recents_save.drain(..).chain(w.searches_save.drain(..)) {
                            let _ = recents_tx.send(saved);
                        }
                        if ui.get_form().is_empty() && version.replace(revision) != revision {
                            let _ = w.refresh(&ui);
                        }
                        // Never wait for the worker or read RocksDB on the UI thread.
                        let id = &w.current().id;
                        if !ui.get_work_offline() && w.is_syncing(id) {
                            if let Ok(progress) = store.sync_progress.try_lock() {
                                if let Some((folder, count)) = progress.get(id) {
                                    let name = w
                                        .current()
                                        .folders
                                        .iter()
                                        .find(|f| &f.0 == folder)
                                        .map(|f| {
                                            bidi::safe_identity(&i18n::format_folder_name(
                                                &f.0, &f.1, &f.2,
                                            ))
                                        })
                                        .unwrap_or_else(|| i18n::tr("mail").to_owned());
                                    ui.set_sync_state(
                                        i18n::tr2("Syncing {}… {} messages", &name, count).into(),
                                    );
                                }
                            }
                        }
                        w.auto_reply_tick(&ui);
                        w.check_bimi_expiry(&ui);
                        if clock % 15 == 0 {
                            w.update_now_line(&ui);
                        }
                        let mut queue = scheduled.borrow_mut();
                        if ui.get_work_offline() {
                            return;
                        }
                        // The timer ticks every 2 s; 0 minutes means sync only on Refresh.
                        let every = ui.get_sync_minutes().max(0) as u32 * 30;
                        let accounts: Vec<(String, String)> = w
                            .accounts
                            .iter()
                            .filter(|a| a.provider != "local")
                            .map(|a| (a.id.clone(), a.provider.clone()))
                            .collect();
                        let idle = queue.is_empty();
                        let resumed = reconnect.replace(false);
                        if resumed || clock % 150 == 0 {
                            for id in std::iter::once(calendar::LOCAL).chain(
                                accounts
                                    .iter()
                                    .map(|(a, _)| a.as_str())
                                    .filter(|a| *a != calendar::LOCAL),
                            ) {
                                if (id != calendar::LOCAL || resumed || clock % 1800 == 0)
                                    && !queue
                                        .iter()
                                        .any(|(a, r)| a == id && r["op"] == "organizer-periodic")
                                {
                                    queue.push_back((
                                        id.to_owned(),
                                        json!({"op":"organizer-periodic"}),
                                    ));
                                }
                            }
                        }
                        if resumed {
                            queue.retain(|(_, request)| request["op"] != "sync");
                            for (id, _) in &accounts {
                                if id != calendar::LOCAL {
                                    store.online.lost(id);
                                    queue.push_back((
                                        id.clone(),
                                        json!({"op":"sync","reconnect":true}),
                                    ));
                                }
                            }
                        }
                        // Each queued due request is also the pending flag for its
                        // mailbox. Keep it across full channels and coalesce ticks.
                        if clock % 5 == 0 {
                            for (id, _) in &accounts {
                                if id != calendar::LOCAL
                                    && !queue.iter().any(|(a, r)| a == id && r["op"] == "due")
                                {
                                    queue.push_back((id.clone(), json!({"op":"due"})));
                                }
                            }
                        }
                        if idle {
                            queue.extend(background_work(
                                &accounts,
                                clock,
                                every,
                                &mut last_calendar.borrow_mut(),
                            ));
                            queue.extend(autoreply::checks(
                                &accounts,
                                clock,
                                &mut last_auto_reply.borrow_mut(),
                            ));
                        }
                        LIVE_WATCHERS.with(|live| {
                            live.borrow_mut()
                                .get_or_insert_with(jobs::live::Watchers::default)
                                .tick(store, &accounts, every != 0, |id| {
                                    if w.is_syncing(id) {
                                        return false;
                                    }
                                    if !queue.iter().any(|(a, r)| a == id && r["op"] == "sync") {
                                        queue.push_back((id.to_owned(), json!({"op":"sync"})));
                                    }
                                    true
                                });
                        });
                        while let Some((account, request)) = queue.front() {
                            let syncs = request["op"] == "sync";
                            if syncs && w.is_syncing(account) {
                                if request["reconnect"] == true {
                                    break;
                                }
                                // The last sync of this mailbox is still running.
                                queue.pop_front();
                                continue;
                            }
                            if !send.submit(
                                Work {
                                    pending: None,
                                    saving: None,
                                    sign_in: None,
                                    account: account.clone(),
                                    view: u64::MAX,
                                    form: u64::MAX,
                                    request: request.clone(),
                                    category_toggle: None,
                                    cancel: None,
                                    sync_gen: w.sync_generation(account),
                                    _files: vec![],
                                },
                                "outlook",
                            ) {
                                break;
                            }
                            if syncs {
                                w.sync_started(account, &ui);
                            }
                            queue.pop_front();
                        }
                    });
                });
            }
        }
    });
    ui.window().on_close_requested({
        let weak = ui.as_weak();
        move || leaving::close_requested(weak.upgrade().as_ref())
    });
    #[cfg(windows)]
    let _tray = {
        snap::install(&ui);
        // Startup can take several event turns under load. Wait for a native handle
        // without delaying the first paint or making the tray a startup requirement.
        let tray = Rc::new(RefCell::new(None));
        let slot = tray.clone();
        let attach = Rc::new(Timer::default());
        let timer = Rc::downgrade(&attach);
        let weak = ui.as_weak();
        let attempts = Cell::new(0);
        attach.start(TimerMode::Repeated, Duration::from_millis(100), move || {
            let Some(ui) = weak.upgrade() else { return };
            attempts.set(attempts.get() + 1);
            match tray::Tray::install(&ui) {
                Ok(icon) => *slot.borrow_mut() = Some(icon),
                Err(_) if attempts.get() < 50 => return,
                Err(error) => ui.set_status(i18n::tr1("Tray unavailable: {}", &error).into()),
            }
            if let Some(timer) = timer.upgrade() {
                timer.stop();
            }
        });
        (attach, tray)
    };
    #[cfg(unix)]
    let _platform = unix::install(&ui);
    if !defer_show {
        ui.show()?;
        #[cfg(unix)]
        unix::sync_theme(&ui);
    }
    // Shutdown, sign-out and Quit from the Dock do not close the window.
    maktab_kit::session::install(
        &ui,
        keep_drafts_now,
        |ui| leaving::unsaved(ui, updating()),
        leaving::still_leaving,
    );
    let mail_timer = Timer::default();
    let weak = ui.as_weak();
    mail_timer.start(TimerMode::Repeated, Duration::from_millis(250), move || {
        let Some(ui) = weak.upgrade().filter(workspace_available) else {
            return;
        };
        if target.is_none() {
            target = inbox.as_ref().and_then(|i| i.requests.try_recv().ok())
        }
        if target.is_none() {
            return;
        }
        with_state(|w| {
            let Some(request) = target.take() else { return };
            bring_forward(&ui);
            if mail_files::is_link(&request) {
                compose_pane::note("opening a mail link for review");
                if w.mail_link(&request, &ui).is_err() {
                    ui.set_status(i18n::tr("Invalid mail link.").into())
                }
            } else {
                compose_pane::note("opening a local message");
                viewer_pane::external(request.into());
            }
        });
    });
    let ran = slint::run_event_loop();
    // However it ended: also when nobody closed the window.
    set_closing(true);
    if let Some(root) = profile_root() {
        jobs::cancel_all_syncs(&root);
    }
    // The window can end by itself, for example when a Wayland desktop takes the display
    // away. On X11 its library ends the app at once, and nothing after this line runs.
    // Every way out of the app closes the drafts first, so what is open here is not saved.
    keep_drafts_now(&ui, Duration::from_secs(10));
    NOBODY_HEARS.store(true, std::sync::atomic::Ordering::Release);
    compose_done().clear();
    viewer_pane::close_all();
    message_window::close(None);
    // Whoever gave changes up did that before the loop ended.
    compose_pane::close_all_at_the_end();
    closing.store(true, std::sync::atomic::Ordering::Relaxed);
    // Stop the reminder clock and the other background parts before the
    // window and tray go away.
    if let Some(store) = stop_background() {
        if ran.is_ok() && !updating() && store.cleanup_exit().is_err() {
            tracing::warn!(event = "retention.exit_failed");
        }
        // Syncs give up within a moment, and end the mail processes that they started. A
        // sign-in that is being renewed is saved first, and what a rule sends goes out.
        background_ends(
            || Arc::strong_count(&store) == 1,
            jobs::must_finish,
            Duration::from_millis(500),
            Duration::from_secs(10),
        );
    }
    ran?;
    Ok(())
}
/// Waits until `ended`: for `soon`, and for `at_most` as long as something runs that
/// `must_finish`.
fn background_ends(
    ended: impl Fn() -> bool,
    must_finish: impl Fn() -> bool,
    soon: Duration,
    at_most: Duration,
) {
    let started = std::time::Instant::now();
    while !ended() && (started.elapsed() < soon || must_finish() && started.elapsed() < at_most) {
        std::thread::sleep(Duration::from_millis(10));
    }
}
/// Setup asks the installed copy to close so it can replace it. Close as if
/// the user had. What is not saved is asked about, once for each time setup
/// waits: a setup that the user keeps waiting goes on when nothing is unsaved.
fn watch_for_setup(ui: &Desktop, closing: Arc<std::sync::atomic::AtomicBool>) {
    use std::sync::atomic::{AtomicBool, Ordering::Relaxed};
    let Ok(request) = install_paths::destination().map(|d| install_paths::quit_request(&d)) else {
        return;
    };
    let weak = ui.as_weak();
    std::thread::spawn(move || {
        let mut told = false;
        let asked = Arc::new(AtomicBool::new(false));
        while !closing.load(Relaxed) {
            std::thread::sleep(Duration::from_millis(500));
            if !setup_waiting(&request) {
                told = false;
                asked.store(false, Relaxed);
                continue;
            }
            let tell = !told;
            told = true;
            let (request, asked) = (request.clone(), asked.clone());
            let _ = weak.upgrade_in_event_loop(move |ui| {
                if setup_waiting(&request) {
                    setup_asks(&ui, &asked, tell, pending_writes());
                }
            });
        }
    });
}
/// One look at a waiting setup. `asked`: the user knows of this one.
fn setup_asks(ui: &Desktop, asked: &std::sync::atomic::AtomicBool, tell: bool, pending: bool) {
    use std::sync::atomic::Ordering::Relaxed;
    // Wait for saves, sends, and any dirty or active compose sessions before setup shutdown (N4).
    let safety = compose_pane::check_close_safety(None);
    let busy = ui.get_busy() || leaving::choosing_file() || leaving::writing_file();
    let idle = app_idle_for_setup(workspace_available(ui), busy, pending, safety);
    if can_close_for_setup(idle, updating()) {
        leaving::go(ui, workspace::Leave::Setup);
    } else if updating() || asked.load(Relaxed) {
        // It goes on by itself once nothing is unsaved.
    } else if busy || pending || safety == compose_pane::CloseSafety::ActiveWork {
        if tell {
            setup_hint(ui);
        }
    } else if leaving::question_open(ui) {
        // The answer to that comes first. Bareed must not come forward at each look.
        if tell {
            bring_forward(ui);
        }
    } else {
        asked.store(leaving::anything_unsaved(ui), Relaxed);
        leaving::leave(ui, workspace::Leave::Setup);
    }
}
/// A waiting setup holds an exclusive lock on the request file. The file
/// itself may be left over; only a live lock means a setup is waiting now.
/// Probing shares the lock, so probes never mistake each other for setup.
fn setup_waiting(request: &std::path::Path) -> bool {
    std::fs::OpenOptions::new()
        .read(true)
        .open(request)
        .is_ok_and(|f| matches!(f.try_lock_shared(), Err(std::fs::TryLockError::WouldBlock)))
}
/// Queues background work for a mailbox: it reports only failures, and
/// only while that mailbox is shown. False when the queue is full or Bareed
/// is still starting.
pub(crate) fn background(account: &str, request: Value) -> bool {
    QUEUES.with(|q| {
        q.borrow().as_ref().is_some_and(|q| {
            q.submit(
                Work {
                    pending: None,
                    saving: None,
                    sign_in: None,
                    account: account.to_owned(),
                    view: u64::MAX,
                    form: u64::MAX,
                    request,
                    category_toggle: None,
                    cancel: None,
                    sync_gen: 0,
                    _files: vec![],
                },
                "outlook",
            )
        })
    })
}
pub(crate) fn app_idle_for_setup(
    workspace_avail: bool,
    busy: bool,
    pending: bool,
    compose_safety: compose_pane::CloseSafety,
) -> bool {
    workspace_avail && !busy && !pending && compose_safety == compose_pane::CloseSafety::Safe
}

pub(crate) fn format_submit_status(op: &str, provider: &str, v: &Value) -> String {
    let note = v["note"].as_str().filter(|s| !s.is_empty());
    if op == "send" && note.is_some() {
        return submission_status(v);
    }
    if let Some(note) = note {
        return note.to_owned();
    }
    match op {
        "send" if v["undoSend"] == true => {
            let secs = v["delaySeconds"].as_i64().unwrap_or(5).max(1);
            if v["scheduledAt"].is_i64() {
                i18n::tr_n("Scheduling in {} second…", "Scheduling in {} seconds…", secs)
            } else {
                i18n::tr_n("Sending in {} second…", "Sending in {} seconds…", secs)
            }
        }
        "send" if v["queued"] == true => i18n::tr(
            "Can't reach the mail server. The message is waiting in the Outbox and Bareed will send it when the connection returns.",
        )
        .to_owned(),
        "send" | "schedule-change" if v["scheduled"] == true => {
            if provider == "outlook" {
                i18n::tr("Scheduled with Microsoft.").to_owned()
            } else {
                i18n::tr("Keep Bareed running on this device. Missed sends wait for review in Scheduled.").to_owned()
            }
        }
        "schedule-change" if v["sent"] == true => {
            i18n::tr("Message already sent. Check Sent.").to_owned()
        }
        // A timer pass did it first, and only that one knows how it went.
        "schedule-change" | "outbox-retry" if v["alreadyRan"] == true => String::new(),
        "send" | "schedule-change" | "outbox-edit" | "outbox-retry" => submission_status(v),
        "draft" => i18n::tr("Draft saved.").to_owned(),
        _ => i18n::tr("Saved.").to_owned(),
    }
}

fn submission_status(v: &Value) -> String {
    let status = v["note"]
        .as_str()
        .filter(|text| !text.is_empty())
        .unwrap_or(if v["cancelled"] == true {
            i18n::tr("Returned to Drafts.")
        } else {
            i18n::tr("Message submitted.")
        });
    match v["notice"].as_str().filter(|text| !text.is_empty()) {
        Some(note) => format!("{status} {note}"),
        None => status.into(),
    }
}

fn due_finished(account: &str) {
    DUE_IN_FLIGHT.with(|pending| pending.borrow_mut().remove(account));
}

thread_local! {
    static DUE_IN_FLIGHT: RefCell<std::collections::HashSet<String>> = RefCell::new(Default::default());
    static QUEUES: RefCell<Option<WorkQueues>> = const { RefCell::new(None) };
    /// Calendars whose background refresh failure was already reported, by mailbox.
    static WARNED: RefCell<std::collections::HashMap<String, std::collections::HashSet<String>>> = RefCell::new(Default::default());
    static DB:RefCell<Option<Arc<store::Store>>>=const{RefCell::new(None)};
    /// The user chose Exit while mail waited in the Outbox.
    static EXIT_CONFIRMED: Cell<bool> = const { Cell::new(false) };
    static CLOCK: RefCell<Option<reminders::Running>> = const { RefCell::new(None) };
    static AUTOCOMPLETE: RefCell<Option<Arc<avatar::AutocompleteWorker>>> = const { RefCell::new(None) };
    /// Finds the people suggested under the search box.
    static SEARCH_PEOPLE: RefCell<Option<avatar::AutocompleteWorker>> = const { RefCell::new(None) };
    static LIVE_WATCHERS: RefCell<Option<jobs::live::Watchers>> = const { RefCell::new(None) };
    static LAST_COMPOSE_AC_SESSION: Cell<Option<u64>> = const { Cell::new(None) };
}
/// Ends helper subprocesses (`--provider` live watchers and attachment viewer
/// engines) before `UpdateController::install` scans running copies of `Bareed`.
fn stop_update_children() {
    LIVE_WATCHERS.with(|live| {
        if let Some(mut watchers) = live.borrow_mut().take() {
            watchers.stop();
        }
    });
    viewer_pane::close_all();
}
/// Stops every background part that keeps the mailbox open, and lets go of
/// the window's own handles on it. An update calls this before it waits for
/// the mailbox to close, and Bareed calls it when it quits. Returns the
/// window's handle on the mailbox, if it had one.
///
/// What each part does once stopped: the reminder clock ends at once; the
/// recipient suggestions worker ends after the lookup it is running; dropping
/// the workspace stops the avatar loader, sender logos and the message reader,
/// which end after their current lookup; account sync and other jobs already
/// running give up at their next check of `stopping()`, and no new background
/// job is accepted.
fn stop_background() -> Option<Arc<store::Store>> {
    stop_update_children();
    if let Some(clock) = CLOCK.with(|c| c.borrow_mut().take()) {
        clock.stop();
    }
    let autocomplete = AUTOCOMPLETE.with(|c| c.borrow_mut().take());
    drop(autocomplete);
    // Left running, it holds the mailbox open: an update would wait for it in
    // vain, and at exit it could close the mailbox after main is gone.
    drop(SEARCH_PEOPLE.with(|c| c.borrow_mut().take()));
    let workspace = STATE.with(|s| s.borrow_mut().take());
    drop(workspace);
    let queues = QUEUES.with(|q| q.borrow_mut().take());
    drop(queues);
    if let Some((timer, _)) = RULE_CHECKER.with(|c| c.borrow_mut().take()) {
        timer.stop();
    }
    diagnostics::close_profile_log();
    DB.with(|d| d.borrow_mut().take())
}
fn install_diagnostics() {
    std::panic::set_hook(Box::new(|info| {
        diagnostics::record_panic_hook(info);
        eprintln!("Bareed E_PANIC: Unexpected application failure.");
    }));
}
/// Runs one background job. One that panics ends as a failed job, and the log
/// tells where it happened, never what the panic said.
pub(crate) fn run_job<T>(op: &str, work: impl FnOnce() -> Result<T>) -> Result<T> {
    diagnostics::begin_job_diagnostics();
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(work)) {
        Ok(result) => {
            // A panic the job recovered from is not one of the next job.
            diagnostics::clear_thread_panic();
            result
        }
        Err(_) => {
            diagnostics::report_job_panic(op);
            Err(i18n::tr("Background task failed unexpectedly.").into())
        }
    }
}

fn profile_message(error: &(dyn std::error::Error + 'static)) -> &'static str {
    let diagnostic = startup_message(error);
    match diagnostic.split_once(": ").map(|(code, _)| code) {
        Some("Bareed E_IO") => i18n::tr("Cannot access local storage."),
        Some("Bareed E_KEY") => i18n::tr("Cannot unlock the mailbox key."),
        Some("Bareed E_DATABASE") => i18n::tr("Cannot open the mailbox database."),
        Some("Bareed E_DIRECTORY") => i18n::tr("Choose a dedicated empty profile directory."),
        Some("Bareed E_PATH" | "Bareed E_OWNER" | "Bareed E_PRIVATE") => {
            i18n::tr("Check the profile folder and its permissions.")
        }
        _ => diagnostic,
    }
}

fn startup_message(error: &(dyn std::error::Error + 'static)) -> &'static str {
    match error.to_string().as_str() {
        "Usage: bareed-desktop [--data-dir DIRECTORY]"
        | "Usage: bareed-desktop [--data-dir DIRECTORY] [--lang en|ar|system]"
        | "Missing language code after --lang" => {
            "Bareed E_USAGE: Usage: bareed-desktop [--data-dir DIRECTORY] [--lang en|ar|system]"
        }
        "Missing profile directory"
        | "Missing Windows profile"
        | "Missing home directory"
        | "Missing HOME directory"
        | "Missing LOCALAPPDATA directory" => "Bareed E_PROFILE: Missing profile directory.",
        "Bareed Setup is updating the app. Try again when it finishes." => {
            "Bareed E_UPDATE: Bareed Setup is updating the app. Try again when it finishes."
        }
        "Missing mailbox encryption key" => "Bareed E_KEY: Missing mailbox encryption key.",
        "Invalid mailbox key" | "Cannot verify mailbox key" | "Cannot open search key" => {
            "Bareed E_KEY: Cannot unlock the mailbox key."
        }
        #[cfg(unix)]
        _ if error.is::<keyring::Error>() => "Bareed E_KEY: Cannot access the system keyring.",
        "Foreign storage owner" | "Unverified storage owner or file" => {
            "Bareed E_OWNER: Foreign storage owner."
        }
        "Private permissions unavailable"
        | "Cannot verify private permissions"
        | "Unverified private object"
        | "Cannot clear storage ACL" => {
            "Bareed E_PRIVATE: Private permissions unavailable. Check storage permissions and ACLs."
        }
        "Choose a dedicated empty profile directory" => {
            "Bareed E_DIRECTORY: Choose a dedicated empty profile directory."
        }
        "Cannot initialize display" => "Bareed E_DISPLAY: Cannot initialize display.",
        "Unsafe storage object"
        | "Unsafe storage path"
        | "Unverifiable storage file"
        | "Invalid storage root"
        | "Invalid storage path" => "Bareed E_PATH: Unsafe storage path.",
        _ if error.is::<rocksdb::Error>() => "Bareed E_DATABASE: Cannot open the mailbox database.",
        _ if error.is::<std::io::Error>() || error.is::<tempfile::PersistError>() => {
            "Bareed E_IO: Cannot access local storage."
        }
        _ => "Bareed E_START: Unable to start the application.",
    }
}
fn fatal(error: &(dyn std::error::Error + 'static)) {
    eprintln!("{}", startup_message(error));
}

#[test]
fn startup_classes_are_specific_and_path_free() {
    for (input, code) in [
        ("Usage: bareed-desktop [--data-dir DIRECTORY]", "E_USAGE"),
        ("Missing language code after --lang", "E_USAGE"),
        ("Missing profile directory", "E_PROFILE"),
        (
            "Bareed Setup is updating the app. Try again when it finishes.",
            "E_UPDATE",
        ),
        ("Missing mailbox encryption key", "E_KEY"),
        ("Invalid mailbox key", "E_KEY"),
        ("Cannot verify mailbox key", "E_KEY"),
        ("Cannot open search key", "E_KEY"),
        ("Foreign storage owner", "E_OWNER"),
        ("Private permissions unavailable", "E_PRIVATE"),
        ("Choose a dedicated empty profile directory", "E_DIRECTORY"),
        ("Cannot initialize display", "E_DISPLAY"),
        ("secret/path", "E_START"),
    ] {
        let e: Box<dyn std::error::Error> = input.into();
        let msg = startup_message(e.as_ref());
        assert!(msg.contains(code) && !msg.contains("secret"));
    }
    let tmp = tempfile::tempdir().unwrap();
    let error = rocksdb::DB::open_for_read_only(
        &rocksdb::Options::default(),
        tmp.path().join("secret"),
        false,
    )
    .err()
    .unwrap();
    assert_eq!(
        startup_message(&error),
        "Bareed E_DATABASE: Cannot open the mailbox database."
    );
}

#[test]
fn job_panic_logs_redacted_location_kind_stage_and_ignores_recovered_inner_panic() {
    const TEST: &str =
        "job_panic_logs_redacted_location_kind_stage_and_ignores_recovered_inner_panic";
    const SECRET: &str = "https://graph.microsoft.com/v1.0/me?token=secret&user=alice@contoso.com";
    let Some(log) = diagnostics::logged_in_child(TEST, || {
        // This job recovers from a panic of its own: it did not fail.
        let recovered = run_job("mail", || {
            let _ = std::panic::catch_unwind(|| panic!("{SECRET}"));
            Ok(7)
        });
        assert_eq!(recovered.unwrap(), 7);
        let failed = run_job("sync", || {
            diagnostics::set_job_provider("outlook");
            diagnostics::set_job_stage("load_rules_cursors");
            let mut cursors = json!({ "inbox": SECRET });
            cursors["inbox"]["scan"] = json!({ "next": SECRET });
            Ok(cursors)
        });
        assert_eq!(
            failed.unwrap_err().to_string(),
            i18n::tr("Background task failed unexpectedly.")
        );
        // The hook does not see this one. Nothing of the jobs before may be told as its own.
        let _ = run_job("mail", || {
            let _ = std::panic::catch_unwind(|| panic!("{SECRET}"));
            Ok(())
        });
        let _ = run_job(SECRET, || -> Result<()> {
            std::panic::resume_unwind(Box::new(SECRET))
        });
    }) else {
        return;
    };
    let told: Vec<&str> = log
        .lines()
        .filter(|l| l.contains("event=job.panic"))
        .collect();
    assert_eq!(told.len(), 2, "{log}");
    for part in [
        "ERROR",
        "op=\"sync\"",
        "provider=\"outlook\"",
        "stage=\"load_rules_cursors\"",
        "kind=\"json_index_mut\"",
        "panic_site=\"serde_json-",
        "/src/value/index.rs\"",
        " line=\"",
        " col=\"",
    ] {
        assert!(told[0].contains(part), "{part}: {}", told[0]);
    }
    assert!(!told[0].contains(" line=\"0\""), "{}", told[0]);
    for part in [
        "op=\"other\"",
        "provider=\"unknown\"",
        "stage=\"init\"",
        "kind=\"other\"",
        "panic_site=\"unknown\"",
    ] {
        assert!(told[1].contains(part), "{part}: {}", told[1]);
    }
    for leaked in ["graph.microsoft.com", "secret", "alice@contoso.com"] {
        assert!(!log.contains(leaked), "log leaked {leaked:?}: {log}");
    }
}

#[test]
fn diagnostics_omit_sensitive_payloads() {
    const SECRET: &str = "subject body user@example.com https://example.com/?token=secret";
    if env::var_os("BAREED_DIAGNOSTIC_CHILD").is_some() {
        install_diagnostics();
        fatal(&std::io::Error::other(SECRET));
        let _ = std::panic::catch_unwind(|| panic!("{SECRET}"));
        return;
    }
    let output = maktab_kit::update::command_without_console(env::current_exe().unwrap())
        .args([
            "--exact",
            "diagnostics_omit_sensitive_payloads",
            "--nocapture",
        ])
        .env("BAREED_DIAGNOSTIC_CHILD", "1")
        .output()
        .unwrap();
    assert!(output.status.success());
    let stderr = String::from_utf8(output.stderr).unwrap();
    assert_eq!(
        stderr.lines().collect::<Vec<_>>(),
        [
            "Bareed E_IO: Cannot access local storage.",
            "Bareed E_PANIC: Unexpected application failure."
        ]
    );
}

fn main() {
    // Before anything else can load a library.
    #[cfg(windows)]
    security::windows::system_libraries_only();
    // The process that reads and draws one attachment. It gets the file down
    // a pipe and does nothing else: no profile, no log, no window.
    if env::args_os().nth(1).is_some_and(|mode| mode == "--viewer") {
        i18n::set_lang(i18n::resolve_lang(None));
        viewers::child::run(Box::new(viewers::engines::open));
    }
    install_diagnostics();
    #[cfg(unix)]
    {
        unsafe {
            libc::umask(0o077);
        }
        let _ = unix::raise_nofile_limit();
    }
    #[cfg(target_os = "macos")]
    unix::start_without_reopen_question();
    #[cfg(target_os = "linux")]
    if env::args_os().nth(1).is_some_and(|mode| mode == "--launch") {
        let result = install_paths::destination()
            .map_err(Into::into)
            .and_then(|dir| install_paths::launch_managed(&dir));
        if let Err(error) = result {
            fatal(error.as_ref());
            std::process::exit(1);
        }
        return;
    }
    if env::args().nth(1).as_deref() == Some("--proton-prompt") {
        if proton_prompt::run().is_err() {
            std::process::exit(1)
        }
        return;
    }
    if env::args().nth(1).as_deref() == Some("--provider") {
        i18n::set_lang(i18n::resolve_lang(None));
        provider::main();
    }
    let result = start();
    // On every way out, also when Bareed could not start.
    compose_pane::stop();
    let _ = std::thread::spawn(security::handoff::shutdown).join();
    if let Err(error) = result {
        fatal(error.as_ref());
        #[cfg(windows)]
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                wide(startup_message(error.as_ref())).as_ptr(),
                wide("Bareed").as_ptr(),
                MB_ICONERROR | MB_OK,
            );
        }
    }
}

#[test]
fn failed_update_waits_for_mailbox_unlock() {
    let temp = tempfile::tempdir().unwrap();
    let (_, store) = open_profile(temp.path(), true).unwrap();
    let release = std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(300));
        drop(store);
    });
    let reopened = open_after_update(temp.path(), true, true);
    release.join().unwrap();
    assert!(reopened.is_ok(), "{:?}", reopened.err());
}

#[test]
fn startup_panic_becomes_visible_error() {
    assert!(guard_open(|| -> Result<()> { panic!("open failed") }).is_err());
}

#[test]
fn setup_close_respects_restart() {
    assert!(!can_close_for_setup(true, true));
    assert!(can_close_for_setup(true, false));
}

#[test]
fn sec21_held_invite_rsvp_dispatches_in_foreground_not_background() {
    i_slint_backend_testing::init_no_event_loop();
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(store::Store::open(dir.path()).unwrap());
    store
        .save_config(
            "a",
            &json!({"id": "a", "provider": "outlook", "email": "me@outlook.com"}),
        )
        .unwrap();
    let ui = Desktop::new().unwrap();
    let reader = reader::Reader::new(store.clone(), ui.as_weak());
    let mut w = Workspace::new(reader, store.accounts().unwrap()).unwrap();
    let (sign_in, _) = mpsc::sync_channel(4);
    let (local, _) = mpsc::sync_channel(4);
    let (provider, provider_rx) = mpsc::sync_channel(4);
    let (inspect, _) = mpsc::sync_channel(4);
    let (toggles, _) = mpsc::sync_channel(4);
    let queues = WorkQueues {
        sign_in,
        local,
        background: provider.clone(),
        provider,
        inspect,
        toggles,
    };

    dispatch_held_invite_rsvp(&queues, &mut w, &ui, "ev-held-1", "decline");
    let work = provider_rx
        .try_recv()
        .expect("held-invite RSVP must be submitted to the provider queue");
    assert_ne!(
        work.view,
        u64::MAX,
        "held-invite RSVP must dispatch in foreground so completion refreshes UI and modal"
    );
    assert_eq!(work.view, w.view_version);
    assert_eq!(work.form, w.form_version);
    assert_eq!(work.account, "a");
    assert_eq!(work.request["op"], "rsvp");
    assert_eq!(work.request["body"]["event"], "ev-held-1");
    assert_eq!(work.request["body"]["response"], "decline");
    assert_eq!(work.request["body"]["sendResponse"], false);
    assert_eq!(ui.get_status().as_str(), i18n::tr("Working..."));
}
