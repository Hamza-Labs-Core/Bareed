//! Every way out of Bareed asks about what is not saved (Maktab-Kit#121), and none asks
//! when there is nothing to lose. All names and mail are made up.

use super::empty_clicks::{desktop, Writing};
use super::unsaved_question::{session_ends, stored};
use super::*;
use crate::leaving::{self, GONE};
use crate::workspace::{Leave, UNSAVED_DRAFTS};
use i_slint_backend_testing::{mock_elapsed_time, ElementHandle};
use maktab_kit::session::Unsaved;
use slint::platform::{update_timers_and_animations, WindowEvent};
use slint::CloseRequestResponse::{HideWindow, KeepWindowShown};
use std::sync::atomic::AtomicBool;
use std::sync::mpsc;

mod copies;

/// Bareed with a mailbox, wired as far as these questions need it.
struct App {
    ui: Desktop,
    jobs: CapturedJobList,
    statuses: CapturedStatusList,
    queues: crate::WorkQueues,
    work: mpsc::Receiver<crate::Work>,
    store: std::sync::Arc<Store>,
    _tmp: tempfile::TempDir,
    _host: HostGuard,
    _lang: crate::i18n::test_support::ScopedLang,
}

impl Drop for App {
    fn drop(&mut self) {
        crate::STATE.with(|s| s.borrow_mut().take());
        crate::RULES_UI.with(|c| c.borrow_mut().take());
        crate::DB.with(|d| d.borrow_mut().take());
        leaving::stays();
        leaving::starts_for_test();
        unsaved_copy::starts_for_test();
        crate::EXIT_CONFIRMED.set(false);
        gone();
    }
}

/// What Bareed did since the last look.
fn gone() -> Vec<Leave> {
    GONE.with(|g| std::mem::take(&mut *g.borrow_mut()))
}

impl App {
    fn new() -> Self {
        Self::speaking(crate::i18n::Lang::En)
    }
    fn speaking(lang: crate::i18n::Lang) -> Self {
        let lang = crate::i18n::test_support::ScopedLang::new(lang);
        // Once for each thread, and some tests open Bareed more than once.
        thread_local!(static READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) });
        if !READY.replace(true) {
            ensure_headless_slint();
        }
        let tmp = tempfile::tempdir().unwrap();
        let store = std::sync::Arc::new(Store::open(tmp.path()).unwrap());
        store.seed().unwrap();
        let ui = desktop();
        crate::i18n::apply_ui_lang(&ui);
        let (host, jobs, statuses) = install_controlled_host(&ui);
        let ws =
            Workspace::new(crate::reader::Reader::manual(), store.accounts().unwrap()).unwrap();
        crate::STATE.with(|s| *s.borrow_mut() = Some(ws));
        crate::RULES_UI.with(|c| *c.borrow_mut() = Some(ui.as_weak()));
        crate::EXIT_CONFIRMED.set(false);
        gone();
        let (queue, work) = mpsc::sync_channel(16);
        let queues = crate::WorkQueues {
            sign_in: queue.clone(),
            local: queue.clone(),
            provider: queue.clone(),
            background: queue.clone(),
            inspect: queue.clone(),
            toggles: queue,
        };
        leaving::wire(&ui);
        ui.on_change_field({
            let weak = ui.as_weak();
            move |i, value| {
                let ui = weak.unwrap();
                crate::with_edit(|w| {
                    w.handle_compose_field_change(i as usize, value, &ui);
                });
            }
        });
        ui.on_submit({
            let (weak, queues) = (ui.as_weak(), queues.clone());
            move |action| {
                let ui = weak.unwrap();
                crate::with_state(|w| {
                    w.form_submitted(&action);
                    let result = w.submit(&action, &ui);
                    crate::dispatch(&queues, w, &ui, result);
                });
            }
        });
        ui.on_close_category_dialog({
            let weak = ui.as_weak();
            move || {
                let ui = weak.unwrap();
                crate::with_state(|w| w.close_category_dialog(&ui));
            }
        });
        Self {
            ui,
            jobs,
            statuses,
            queues,
            work,
            store,
            _tmp: tmp,
            _host: host,
            _lang: lang,
        }
    }
    fn command(&self, name: &str) {
        crate::with_state(|w| {
            let result = w.command(name, &self.ui);
            crate::dispatch(&self.queues, w, &self.ui, result);
        });
        self.settle();
    }
    /// The window shows what changed, and new parts of it take the keyboard.
    fn settle(&self) {
        for _ in 0..3 {
            update_timers_and_animations();
            let _ = ElementHandle::find_by_accessible_label(&self.ui, "Keep editing").count();
        }
    }
    fn pass(&self, milliseconds: u64) {
        for _ in 0..milliseconds.div_ceil(70) {
            mock_elapsed_time(Duration::from_millis(70));
            self.settle();
        }
    }
    fn press(&self, key: impl Into<SharedString>) {
        let text = key.into();
        self.ui
            .window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.ui
            .window()
            .dispatch_event(WindowEvent::KeyReleased { text });
        self.settle();
    }
    /// The question that is open came by itself: it takes a key only after a moment.
    fn answer(&self, keys: &[SharedString]) {
        self.pass(600);
        for key in keys {
            self.press(key.clone());
        }
    }
    fn close(&self) -> slint::CloseRequestResponse {
        leaving::user_closes();
        self.asked_to_close()
    }
    /// The request that the end of the session sends: nobody clicked anything.
    fn asked_to_close(&self) -> slint::CloseRequestResponse {
        let answer = leaving::close_requested(Some(&self.ui));
        self.settle();
        answer
    }
    /// A form that can be saved, with something typed.
    fn typed_folder(&self) {
        self.command("New folder");
        assert_eq!(self.ui.get_form(), "New folder", "{}", self.ui.get_status());
        self.ui.invoke_change_field(0, "Projects".into());
        self.settle();
    }
    fn typed(&self) -> String {
        let mut value = String::new();
        crate::with_state(|w| {
            value = w
                .fields
                .first()
                .map(|f| f.value.to_string())
                .unwrap_or_default()
        });
        value
    }
    fn unsaved_draft(&self, account: &str, subject: &str) -> u64 {
        let init = DraftInit {
            subject: "Lunch".into(),
            ..sample_init(account, "imap")
        };
        let id = open_draft(
            DraftInit {
                to: "bob@example.test".into(),
                ..init
            },
            None,
        );
        handle_field_edited(id, "subject", subject);
        self.settle();
        id
    }
}

fn is_open(id: u64) -> bool {
    with_session(id, |_| ()).is_some()
}

#[test]
fn explicit_exit_explains_local_work_in_both_languages() {
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let app = App::speaking(lang);
        app.ui.set_background_enabled(true);
        let weak = app.ui.as_weak();
        app.ui
            .window()
            .on_close_requested(move || leaving::close_requested(weak.upgrade().as_ref()));
        leaving::request_exit(&app.ui);
        assert_eq!(app.ui.get_form(), "Exit Bareed?");
        assert_eq!(app.ui.get_status(), crate::i18n::tr("Exit pauses reminders and local sends until restart. Review missed sends in Scheduled."));
        app.ui.invoke_submit("Cancel".into());
        assert!(app.ui.get_form().is_empty());
        assert!(gone().is_empty());
    }
}

// The locked update fixture calls CloseMainWindow after Setup has timed out.
// Its WM_CLOSE must release the mailbox even with background work enabled.
#[cfg(windows)]
#[test]
fn windows_close_main_window_exits_after_a_title_bar_close() {
    let app = App::new();
    app.ui.set_background_enabled(true);
    let kept = std::rc::Rc::new(std::cell::Cell::new(false));
    app.ui.window().on_close_requested({
        let weak = app.ui.as_weak();
        let kept = kept.clone();
        move || {
            let answer = leaving::close_requested(weak.upgrade().as_ref());
            kept.set(answer == KeepWindowShown);
            answer
        }
    });
    crate::chrome(&app.ui, "close");
    app.pass(70);
    assert!(kept.get());
    assert!(!leaving::still_leaving(&app.ui));

    note_main_window_event(&winit::event::WindowEvent::CloseRequested);
    assert_eq!(app.asked_to_close(), HideWindow);
    assert!(leaving::still_leaving(&app.ui));
}

#[test]
fn no_tray_keeps_the_window_but_session_end_still_closes() {
    let app = App::new();
    app.ui.set_background_enabled(true);
    assert_eq!(app.close(), KeepWindowShown);
    assert!(!app.ui.get_in_tray());
    assert_eq!(app.asked_to_close(), HideWindow);
}

#[test]
fn a_form_that_was_only_opened_closes_without_a_question() {
    let app = App::new();
    assert!(!leaving::anything_unsaved(&app.ui));
    app.command("New folder");
    assert_eq!(app.ui.get_form(), "New folder");
    assert!(!leaving::anything_unsaved(&app.ui));
    // Typed and taken back is no change either.
    app.ui.invoke_change_field(0, "Projects".into());
    assert!(leaving::anything_unsaved(&app.ui));
    app.ui.invoke_change_field(0, "".into());
    assert!(!leaving::anything_unsaved(&app.ui));
    assert_eq!(app.close(), HideWindow);
    assert!(!app.ui.get_leave_open());
    assert!(
        leaving::still_leaving(&app.ui),
        "the window was told to close"
    );
}

/// What the end of the session asks: a running "Save as" counts like a save.
#[test]
fn an_open_save_window_counts_as_work() {
    let app = App::new();
    let saving = leaving::FileSave::begin();
    assert!(leaving::still_leaving(&app.ui));
    drop(saving);
    assert!(!leaving::anything_unsaved(&app.ui));
}

/// The end of the session asks the window to close, perhaps more than once. That is
/// never an answer, and opens no second question.
#[test]
fn a_request_to_close_from_the_system_is_never_an_answer() {
    let app = App::new();
    app.typed_folder();
    assert_eq!(app.close(), KeepWindowShown);
    let asked = app.ui.get_leave_asked();
    for _ in 0..3 {
        assert_eq!(app.asked_to_close(), KeepWindowShown);
    }
    assert!(app.ui.get_leave_open());
    assert_eq!(app.ui.get_leave_asked(), asked, "the same question");
    // Save was chosen, and it runs, or its answer is about to be shown.
    app.press(Key::Return);
    assert!(app.ui.get_busy());
    for busy in [true, true, false, false] {
        app.ui.set_busy(busy);
        assert_eq!(app.asked_to_close(), KeepWindowShown);
        assert!(!app.ui.get_leave_open(), "no second question");
        assert_eq!(app.ui.get_form(), "New folder");
    }
    // It could not be saved: Bareed stays, as after any other Save.
    app.pass(2100);
    assert!(gone().is_empty());
}

/// The same for the question about drafts.
#[test]
fn a_request_to_close_from_the_system_keeps_the_question_about_drafts() {
    let app = App::new();
    let id = app.unsaved_draft("sample", "One");
    for _ in 0..3 {
        assert_eq!(app.asked_to_close(), KeepWindowShown);
        assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS);
    }
    assert!(is_open(id) && gone().is_empty() && !app.ui.get_leave_open());
}

/// The question while something still runs, as `leaving::waiting` shows it.
fn waits_shown(app: &App) -> bool {
    app.ui.get_leave_open() && app.ui.get_leave_waits()
}

fn sending(app: &App, subject: &str) -> u64 {
    let id = app.unsaved_draft("sample", subject);
    with_session(id, |s| {
        let (account, gen) = (s.account.clone(), s.account_gen);
        s.lifecycle
            .request_send(PendingSend::SendNow, account, gen, vec![])
    });
    id
}

/// A message on its way: Bareed asks, waits, and closes by itself. No second request to
/// close is an answer, whoever sends it.
#[test]
fn closing_while_a_message_is_sent_asks_and_then_waits() {
    let app = App::new();
    let id = sending(&app, "One");
    assert_eq!(app.close(), KeepWindowShown);
    assert!(leaving::still_leaving(&app.ui));
    app.pass(700);
    assert!(waits_shown(&app));
    let text = app.ui.get_leave_text();
    // Nothing is stored of this one, and the question does not say that it is.
    assert!(text.contains("may not be sent"), "{text}");
    assert!(!text.contains("Outbox"), "{text}");
    let asked = app.ui.get_leave_asked();
    for _ in 0..3 {
        assert_eq!(app.close(), KeepWindowShown);
        assert_eq!(app.asked_to_close(), KeepWindowShown);
    }
    assert_eq!(app.ui.get_leave_asked(), asked, "the same question");
    assert!(waits_shown(&app) && gone().is_empty() && is_open(id));

    // Keep waiting has the keyboard.
    app.answer(&[Key::Return.into()]);
    assert!(!app.ui.get_leave_open());
    assert!(app.ui.get_status().contains("closes by itself"));
    app.pass(700);
    // The end of the session shows the same question again.
    assert!(!app.ui.get_leave_open());
    assert_eq!(app.asked_to_close(), KeepWindowShown);
    assert!(waits_shown(&app) && gone().is_empty());
    app.answer(&[Key::Escape.into()]);
    assert!(!app.ui.get_leave_open());
    // The user can change their mind.
    assert_eq!(app.close(), KeepWindowShown);
    assert!(waits_shown(&app) && gone().is_empty());
    app.press(Key::Escape);
    assert!(!app.ui.get_leave_open());

    on_job_done(id, "send", false, Ok(json!({})));
    app.pass(210);
    assert_eq!(gone(), [Leave::Close]);
}

/// The question goes away by itself when the work is done before anybody answers.
#[test]
fn bareed_closes_when_the_work_is_done_also_without_an_answer() {
    let app = App::new();
    let id = sending(&app, "One");
    app.close();
    app.pass(700);
    assert!(waits_shown(&app));
    on_job_done(id, "send", false, Ok(json!({})));
    app.pass(210);
    assert!(!app.ui.get_leave_open());
    assert_eq!(gone(), [Leave::Close]);
}

/// Work that is over at once does not flash a question.
#[test]
fn quick_work_is_waited_for_without_a_question() {
    let app = App::new();
    let id = sending(&app, "One");
    let asked = app.ui.get_leave_asked();
    assert_eq!(app.close(), KeepWindowShown);
    on_job_done(id, "send", false, Ok(json!({})));
    app.pass(210);
    assert_eq!(gone(), [Leave::Close]);
    assert_eq!(app.ui.get_leave_asked(), asked);
}

#[test]
fn a_send_that_fails_while_bareed_waits_keeps_it_open() {
    for answers in [false, true] {
        let app = App::new();
        let id = sending(&app, "One");
        app.close();
        app.pass(700);
        assert!(waits_shown(&app));
        if answers {
            app.answer(&[Key::Return.into()]);
            assert!(!app.ui.get_leave_open());
        }
        on_job_done(id, "send", false, Err("No connection".into()));
        app.pass(700);
        assert!(gone().is_empty() && is_open(id));
        assert!(!app.ui.get_leave_open());
        let status = app.ui.get_status();
        assert!(status.contains("No connection"), "{status}");
        // Closing after that is a new start: now the draft is what is unsaved.
        assert_eq!(app.close(), KeepWindowShown);
        assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS);
    }
}

/// Close now ends the running work, and nothing else that is unsaved.
#[test]
fn close_now_cuts_off_only_what_runs() {
    let app = App::new();
    sending(&app, "One");
    app.close();
    app.pass(700);
    app.answer(&[Key::Tab.into(), Key::Return.into()]);
    assert_eq!(gone(), [Leave::Close]);
    drop(app);

    let app = App::new();
    sending(&app, "One");
    let other = app.unsaved_draft("sample", "Two");
    app.close();
    app.pass(700);
    assert!(waits_shown(&app));
    app.answer(&[Key::Tab.into(), Key::Return.into()]);
    assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS);
    assert!(gone().is_empty() && is_open(other));
    assert!(leaving::cut_off());
    // Keep editing takes "Close now" back as well.
    app.ui.invoke_submit("Keep editing".into());
    app.settle();
    assert!(!leaving::cut_off());
    app.close();
    app.pass(700);
    assert!(waits_shown(&app) && gone().is_empty());
    app.answer(&[Key::Tab.into(), Key::Return.into()]);
    app.ui.invoke_submit("Discard".into());
    app.settle();
    assert_eq!(gone(), [Leave::Close]);
}

/// A draft in its own window: its question stays, also when it was saved meanwhile.
#[test]
fn closing_a_draft_window_again_is_no_answer() {
    let app = App::new();
    let id = app.unsaved_draft("sample", "One");
    pop_out_session(id);
    assert_eq!(handle_popout_close_request(id), KeepWindowShown);
    with_session(id, |s| {
        s.draft_id = Some("d1".into());
        s.lifecycle.saved_gen = s.lifecycle.edit_gen;
        assert!(!s.would_lose_content());
    });
    assert_eq!(handle_popout_close_request(id), KeepWindowShown);
    assert_eq!(with_session(id, |s| s.discard_confirm), Some(true));
}

/// Bareed stays while a window for files is open, and goes on after an answer.
#[test]
fn bareed_waits_for_the_window_for_files() {
    let app = App::new();
    let panel = leaving::FileSave::begin();
    for _ in 0..2 {
        assert_eq!(app.close(), KeepWindowShown);
        assert!(app.ui.get_status().contains("choosing the file"));
    }
    leaving::leave(&app.ui, Leave::Update);
    leaving::go(&app.ui, Leave::Close);
    app.pass(700);
    assert!(gone().is_empty());
    drop(panel);
    app.pass(280);
    assert_eq!(gone(), [Leave::Close]);
}

/// On macOS a window for files is never heard of again when its own window is hidden.
#[test]
fn a_draft_goes_back_to_the_main_window_after_its_files() {
    let app = App::new();
    let id = app.unsaved_draft("sample", "One");
    pop_out_session(id);
    let own_window = || with_session(id, |s| s.window.is_some()).unwrap();
    with_session(id, |s| s.attaching = 2);
    handle_action(id, "dock", "");
    assert!(own_window());
    finish_files_attach(id, vec![], vec![]);
    assert!(own_window(), "another one is still open");
    finish_picture_insert(id, Ok(None));
    assert!(!own_window() && is_open(id));
    assert_eq!(with_session(id, |s| s.status.clone()), Some(String::new()));
    // Without files it goes back at once, and never by itself.
    pop_out_session(id);
    assert!(own_window());
    handle_action(id, "dock", "");
    assert!(!own_window());
}

/// After "Save as" the file waits in the queue of the jobs. It counts there as well,
/// until the job is done or thrown away.
#[test]
fn a_file_that_waits_to_be_written_counts_as_work() {
    let app = App::new();
    crate::with_state(|w| {
        let job =
            json!({"op": "save-attachment", "kind": "Mail", "id": "m1", "file": "f", "path": "x"});
        crate::dispatch(&app.queues, w, &app.ui, Ok(Some(job)));
    });
    // Only the job itself is looked at, not that the window is busy.
    app.ui.set_busy(false);
    let job = app.work.try_recv().unwrap();
    assert!(job.saving.is_some());
    assert!(job.pending.is_none(), "it changes no mail");
    assert!(leaving::at_work(&app.ui));
    assert!(leaving::still_leaving(&app.ui));
    assert!(!leaving::anything_unsaved(&app.ui));
}

/// The end of the session says which of the two it is: changes, or only running work.
#[test]
fn changes_and_running_work_are_told_apart() {
    let app = App::new();
    let id = app.unsaved_draft("sample", "One");
    assert!(leaving::anything_unsaved(&app.ui));

    let save = |s: &mut DraftSession| {
        s.lifecycle
            .begin_save(false, "sample".into(), 0, vec![], false)
    };
    assert_eq!(with_session(id, save), Some(true));
    assert!(leaving::at_work(&app.ui));
    assert!(!leaving::anything_unsaved(&app.ui), "the save has it all");

    with_session(id, |s| s.lifecycle.mark_edited());
    assert!(leaving::at_work(&app.ui));
    assert!(
        leaving::anything_unsaved(&app.ui),
        "typed after the save began"
    );

    with_session(id, |s| s.lifecycle.finish_save(false, 0));
    assert!(
        leaving::anything_unsaved(&app.ui),
        "a failed save saved nothing"
    );
}

#[test]
fn closing_over_a_changed_form_asks_and_keeps_it() {
    let app = App::new();
    app.typed_folder();
    assert_eq!(app.close(), KeepWindowShown);
    assert!(app.ui.get_leave_open() && app.ui.get_leave_can_save());
    assert_eq!(app.ui.get_leave_title(), "Save changes to “New folder”?");
    assert!(
        app.ui.get_leave_text().contains("about to close"),
        "{}",
        app.ui.get_leave_text()
    );
    assert_eq!(
        app.ui.get_form(),
        "New folder",
        "the form is still there, under the question"
    );
    // Closing once more is no answer.
    assert_eq!(app.close(), KeepWindowShown);
    assert!(app.ui.get_leave_open());

    app.press(Key::Escape);
    assert!(!app.ui.get_leave_open());
    assert_eq!(
        (app.ui.get_form().as_str(), app.typed().as_str()),
        ("New folder", "Projects")
    );
    assert!(gone().is_empty() && !crate::EXIT_CONFIRMED.get());

    // Save, Keep editing, Discard changes: Tab goes round them, both ways.
    app.close();
    for _ in 0..4 {
        app.press(Key::Tab);
    }
    app.press(Key::Return);
    assert!(!app.ui.get_leave_open(), "Keep editing");
    assert_eq!(app.typed(), "Projects");
    app.close();
    app.press(Key::Backtab);
    app.press(Key::Return);
    assert!(app.ui.get_form().is_empty());
    assert_eq!(gone(), [Leave::Close], "Discard changes goes on by itself");
    assert!(app.work.try_recv().is_err(), "nothing was saved");
}

#[test]
fn save_in_a_form_closes_bareed_only_when_it_is_saved() {
    let app = App::new();
    app.typed_folder();
    app.close();
    assert!(leaving::still_leaving(&app.ui), "a question is open");
    app.press(Key::Return);
    assert!(leaving::still_leaving(&app.ui), "it saves first");
    let job = app
        .work
        .try_recv()
        .expect("Save has the keyboard first")
        .request;
    assert_eq!(
        (job["op"].as_str(), job["body"]["name"].as_str()),
        (Some("folder"), Some("Projects"))
    );
    app.pass(700);
    assert!(
        app.ui.get_busy() && gone().is_empty(),
        "it is still being saved"
    );
    // It could not be saved: Bareed and the form stay.
    app.ui.set_busy(false);
    app.pass(2100);
    assert!(gone().is_empty());
    assert_eq!(
        (app.ui.get_form().as_str(), app.typed().as_str()),
        ("New folder", "Projects")
    );

    app.close();
    app.press(Key::Return);
    assert!(app.work.try_recv().is_ok());
    crate::with_state(|w| w.close_form(&app.ui));
    app.pass(200);
    assert_eq!(gone(), [Leave::Close]);
}

#[test]
fn closing_while_a_form_is_saved_asks_and_then_waits() {
    let app = App::new();
    app.typed_folder();
    app.ui.set_busy(true);
    assert_eq!(app.close(), KeepWindowShown);
    app.pass(700);
    assert!(waits_shown(&app));
    let text = app.ui.get_leave_text();
    assert!(text.contains("still being saved"), "{text}");
    for _ in 0..3 {
        assert_eq!(app.close(), KeepWindowShown);
        assert_eq!(app.asked_to_close(), KeepWindowShown);
    }
    assert_eq!(app.ui.get_form(), "New folder");
    // It could not be saved: the form stays, with what it says about that.
    app.ui.set_busy(false);
    app.ui.set_status("This name is taken.".into());
    app.pass(2100);
    assert!(!app.ui.get_leave_open() && gone().is_empty());
    assert_eq!(app.typed(), "Projects");
    assert_eq!(app.ui.get_status(), "This name is taken.");

    // This time it is saved.
    app.ui.set_busy(true);
    app.close();
    app.pass(700);
    app.answer(&[Key::Return.into()]);
    assert!(!app.ui.get_leave_open());
    crate::with_state(|w| w.close_form(&app.ui));
    app.ui.set_busy(false);
    app.pass(210);
    assert_eq!(gone(), [Leave::Close]);
}

/// The question promises only what holds, in both languages.
#[test]
fn the_question_tells_what_closing_now_means() {
    use leaving::waiting::{text, Running};
    let none = Running::default();
    let kinds = [
        (
            Running {
                stored: true,
                ..none
            },
            "stays in the Outbox",
        ),
        (
            Running {
                copies: true,
                ..none
            },
            "copy may be missing",
        ),
        (
            Running {
                unsure: true,
                ..none
            },
            "may not be sent",
        ),
        (
            Running {
                saves: true,
                ..none
            },
            "they may be lost",
        ),
        (
            Running {
                sign_in: true,
                ..none
            },
            "may not be connected",
        ),
        (Running { file: true, ..none }, "missing or incomplete"),
    ];
    {
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        for (running, says) in kinds {
            let text = text(&running);
            assert!(text.contains(says), "{text}");
            assert!(
                text.ends_with(
                    "closes by itself when this is done, unless you go on working in it."
                ),
                "{text}"
            );
            assert_eq!(text.split("\n\n").count(), 2, "{text}");
        }
    }
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    for (running, _) in kinds {
        let text = text(&running);
        assert!(!text.contains(|c: char| c.is_ascii_alphabetic()), "{text}");
    }
}

/// A sign-in cannot be kept half way: there is no Save, and Enter is the safe answer.
#[test]
fn a_form_that_cannot_be_saved_has_two_answers() {
    let app = App::new();
    app.command("Add account");
    assert!(!app.ui.get_form().is_empty());
    let form = app.ui.get_form();
    app.ui.invoke_change_field(0, "ann@example.test".into());
    app.close();
    assert!(app.ui.get_leave_open() && !app.ui.get_leave_can_save());
    assert!(
        app.ui.get_leave_title().starts_with("Discard changes to"),
        "{}",
        app.ui.get_leave_title()
    );
    app.press(Key::Return);
    assert!(!app.ui.get_leave_open());
    assert_eq!(
        (app.ui.get_form(), app.typed().as_str()),
        (form, "ann@example.test")
    );
    assert!(gone().is_empty());
    app.close();
    app.press(Key::Tab);
    app.press(Key::Return);
    assert_eq!(gone(), [Leave::Close]);
}

#[test]
fn escape_in_a_form_asks_only_about_changes() {
    let app = App::new();
    app.command("New folder");
    app.press(Key::Escape);
    assert!(app.ui.get_form().is_empty() && !app.ui.get_leave_open());

    app.typed_folder();
    app.press(Key::Escape);
    assert!(app.ui.get_leave_open());
    assert_eq!(app.ui.get_form(), "New folder");
    app.press(Key::Escape);
    assert!(!app.ui.get_leave_open());
    // Still held down from that answer.
    app.ui
        .window()
        .dispatch_event(WindowEvent::KeyPressRepeated {
            text: Key::Escape.into(),
        });
    app.settle();
    assert!(!app.ui.get_leave_open());
    assert_eq!(app.typed(), "Projects");

    // The window is closed while that question is open: now it is about Bareed.
    app.press(Key::Escape);
    let before = app.ui.get_leave_text();
    app.close();
    assert!(app.ui.get_leave_open());
    assert_ne!(app.ui.get_leave_text(), before);
    app.press(Key::Escape);

    app.press(Key::Escape);
    app.press(Key::Backtab);
    app.press(Key::Return);
    assert!(app.ui.get_form().is_empty(), "the form closes");
    assert!(gone().is_empty(), "and Bareed does not");
}

#[test]
fn a_double_click_does_not_answer() {
    let app = App::new();
    app.typed_folder();
    app.close();
    app.ui.click_in("Discard changes");
    assert!(app.ui.get_leave_open());
    app.pass(600);
    app.ui.click_in("Discard changes");
    assert_eq!(gone(), [Leave::Close]);
}

#[test]
fn every_way_out_asks_about_unsaved_drafts() {
    let app = App::new();
    let ways = [
        (Leave::Close, "Save 2 drafts before closing Bareed?"),
        (Leave::Setup, "Save 2 drafts before Bareed updates?"),
        (Leave::Update, "Save 2 drafts before Bareed updates?"),
        (
            Leave::ChooseProfile("other".into()),
            "Save 2 drafts before closing Bareed?",
        ),
    ];
    for (way, title) in ways {
        crate::EXIT_CONFIRMED.set(false);
        leaving::leave(&app.ui, way.clone());
        app.settle();
        assert_eq!(gone(), [way.clone()], "nothing is unsaved");
        crate::EXIT_CONFIRMED.set(false);

        let drafts = [
            app.unsaved_draft("sample", "One"),
            app.unsaved_draft("a1", "Two"),
        ];
        assert!(leaving::anything_unsaved(&app.ui));
        leaving::leave(&app.ui, way.clone());
        app.settle();
        assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS, "{way:?}");
        assert_eq!(app.ui.get_form_title(), title);
        app.ui.invoke_submit("Keep editing".into());
        app.settle();
        assert!(
            gone().is_empty() && drafts.iter().all(|d| is_open(*d)),
            "{way:?}"
        );
        let waits = app.ui.get_status().contains("Setup goes on");
        assert_eq!(waits, way == Leave::Setup, "{}", app.ui.get_status());

        leaving::leave(&app.ui, way.clone());
        app.settle();
        app.ui.invoke_submit("Discard".into());
        app.settle();
        assert_eq!(gone(), [way.clone()]);
        assert!(!drafts.iter().any(|d| is_open(*d)), "{way:?}");
    }
    assert!(app.jobs.borrow().is_empty());
}

#[test]
fn an_update_goes_on_when_the_drafts_are_saved() {
    let app = App::new();
    assert!(leaving::for_update(&app.ui));
    let id = app.unsaved_draft("sample", "One");
    assert!(!leaving::for_update(&app.ui));
    app.settle();
    assert!(!app.ui.get_update_busy(), "the question can be answered");
    app.ui.invoke_submit("Save draft".into());
    assert_eq!(app.jobs.borrow()[0].2["op"], "draft");
    app.pass(200);
    assert!(gone().is_empty());
    on_job_done(id, "draft", false, Err("disk full".into()));
    app.pass(200);
    assert!(
        gone().is_empty() && is_open(id),
        "what could not be saved stays"
    );

    assert!(!leaving::for_update(&app.ui));
    app.ui.invoke_submit("Save draft".into());
    on_job_done(id, "draft", false, Ok(json!({"id": "d1", "revision": 1})));
    app.pass(200);
    assert_eq!(gone(), [Leave::Update]);
}

#[test]
fn removing_an_account_asks_about_its_own_drafts_only() {
    let app = App::new();
    let own = app.unsaved_draft("sample", "One");
    let other = app.unsaved_draft("a1", "Two");
    app.command("Accounts");
    crate::with_state(|w| pump_reader(w, &app.ui, &app.store));
    app.command("Remove account");
    assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS, "{}", app.ui.get_status());
    let why = app.ui.get_status();
    assert!(why.contains("Unsaved changes will be lost"), "{why}");
    assert_eq!(
        app.ui.get_form_title(),
        "Save 1 draft before removing this account?"
    );
    app.ui.invoke_submit("Discard".into());
    app.settle();
    assert!(!is_open(own) && is_open(other));
    assert_eq!(
        app.ui.get_form(),
        "Remove account",
        "the usual question follows"
    );
    assert_eq!(gone(), [Leave::RemoveAccount("sample".into())]);
}

#[test]
fn the_dialog_of_the_categories_asks_too() {
    let app = App::new();
    let open = || crate::with_state(|w| w.open_category_dialog(false, &app.ui));
    open();
    assert_eq!(app.close(), HideWindow, "nothing was typed");
    open();
    app.ui.set_cat_edit_name("Journeys".into());
    app.settle();
    assert_eq!(app.close(), KeepWindowShown);
    assert!(app.ui.get_leave_can_save());
    app.press(Key::Escape);
    assert_eq!(app.ui.get_cat_edit_name(), "Journeys");
    // Another one is chosen for editing.
    assert!(leaving::asks_before_category(&app.ui, "other"));
    app.settle();
    app.press(Key::Escape);
    assert!(app.ui.get_cat_manage_open());

    app.ui.on_save_category({
        let weak = app.ui.as_weak();
        move || weak.unwrap().set_cat_edit_name("".into())
    });
    app.close();
    app.press(Key::Return);
    app.pass(200);
    assert_eq!(gone(), [Leave::Close]);
    assert!(!app.ui.get_cat_manage_open());
}

#[test]
fn a_waiting_setup_asks_once_and_goes_on_when_nothing_is_unsaved() {
    let app = App::new();
    app.ui.set_background_enabled(true);
    app.typed_folder();
    let asked = AtomicBool::new(false);
    let look = || {
        crate::setup_asks(&app.ui, &asked, false, false);
        app.settle();
    };
    look();
    assert!(app.ui.get_leave_open());
    assert!(
        app.ui.get_leave_text().contains("Setup"),
        "{}",
        app.ui.get_leave_text()
    );
    app.answer(&[Key::Escape.into()]);
    assert!(
        app.ui.get_status().contains("Setup goes on"),
        "{}",
        app.ui.get_status()
    );
    look();
    assert!(!app.ui.get_leave_open(), "not again and again");
    assert!(gone().is_empty());
    app.ui.invoke_submit("Cancel".into());
    look();
    assert_eq!(gone(), [Leave::Setup]);
}

/// The button of the title bar, and Quit in the tray menu.
#[cfg(unix)]
#[test]
fn the_close_button_asks_on_macos_and_linux() {
    let app = App::new();
    app.ui.window().on_close_requested({
        let weak = app.ui.as_weak();
        move || leaving::close_requested(weak.upgrade().as_ref())
    });
    app.unsaved_draft("sample", "One");
    crate::unix::chrome(&app.ui, "close");
    app.pass(70);
    assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS);
}

#[test]
fn the_question_is_in_arabic_too() {
    let app = App::speaking(crate::i18n::Lang::Ar);
    app.typed_folder();
    app.close();
    assert!(
        app.ui.get_leave_title().contains('«'),
        "{}",
        app.ui.get_leave_title()
    );
    let place = |name: &str| {
        let mut found = ElementHandle::find_by_accessible_label(&app.ui, name);
        found
            .next()
            .unwrap_or_else(|| panic!("no {name}"))
            .absolute_position()
            .x
    };
    let (keep, discard) = (place("متابعة التحرير"), place("تجاهل التغييرات"));
    assert!(keep > discard, "from right to left");
}

/// Saving the drafts takes a while, and the user goes on in a form meanwhile.
#[test]
fn a_form_typed_while_the_drafts_are_saved_is_asked_about() {
    let app = App::new();
    let id = app.unsaved_draft("sample", "One");
    app.close();
    app.ui.invoke_submit("Save draft".into());
    app.settle();
    assert!(leaving::still_leaving(&app.ui));
    app.typed_folder();
    app.pass(200);
    assert!(gone().is_empty() && !app.ui.get_leave_open());
    on_job_done(id, "draft", false, Ok(json!({"id": "d1", "revision": 1})));
    app.pass(200);
    assert!(gone().is_empty(), "the form is not saved");
    assert!(app.ui.get_leave_open());
    assert_eq!(app.ui.get_leave_title(), "Save changes to “New folder”?");
    assert_eq!(app.typed(), "Projects");
    app.answer(&[Key::Backtab.into(), Key::Return.into()]);
    assert_eq!(gone(), [Leave::Close]);
}

/// A key that is stuck, held down or types nothing holds the answer up no longer than half
/// a second, and typing never holds up the mouse.
#[test]
fn a_stuck_key_does_not_block_the_question() {
    let app = App::new();
    let stuck = |app: &App, key: SharedString| {
        app.ui
            .window()
            .dispatch_event(WindowEvent::KeyPressRepeated { text: key });
        app.settle();
    };
    let ask: [fn(&App); 2] = [
        |app| {
            app.typed_folder();
            leaving::leave(&app.ui, Leave::Setup);
        },
        |app| {
            app.unsaved_draft("sample", "One");
            app.asked_to_close();
        },
    ];
    for (at, ask) in ask.into_iter().enumerate() {
        let asks = || app.ui.get_leave_open() || app.ui.get_form() == UNSAVED_DRAFTS;
        ask(&app);
        app.settle();
        assert!(asks(), "{at}");
        for _ in 0..10 {
            stuck(&app, "a".into());
            app.press(Key::Shift);
            app.pass(70);
        }
        stuck(&app, Key::Return.into());
        assert!(asks(), "{at}: a key held down is no answer");
        app.press(Key::Escape);
        assert!(!asks(), "{at}");
        app.ui.invoke_submit("Cancel".into());
        app.settle();

        // Somebody types on and on, and somebody clicks.
        ask(&app);
        app.settle();
        for _ in 0..10 {
            app.press("a");
            app.pass(70);
        }
        app.press(Key::Escape);
        assert!(asks(), "{at}: too soon after the last word");
        app.ui.click_in("Keep editing");
        app.settle();
        assert!(!asks(), "{at}");
        app.ui.invoke_submit("Cancel".into());
        app.settle();
        assert!(gone().is_empty(), "{at}");
    }
}

/// Somebody is typing when a question opens by itself. No key of that answers it.
#[test]
fn typing_does_not_answer_a_question_that_opens_by_itself() {
    let app = App::new();
    app.typed_folder();
    leaving::leave(&app.ui, Leave::Setup);
    app.settle();
    let typing = || {
        for key in [" ", "a", " "] {
            app.press(key);
            app.pass(210);
        }
        app.press(Key::Return);
        app.press(Key::Escape);
    };
    typing();
    assert!(app.ui.get_leave_open());
    assert!(app.work.try_recv().is_err(), "nothing was saved");
    assert_eq!(app.typed(), "Projects");
    app.answer(&[Key::Escape.into()]);
    assert!(!app.ui.get_leave_open(), "after a moment without a key");
    app.ui.invoke_submit("Cancel".into());
    app.settle();

    // The same for the question about drafts, which is a form.
    let id = app.unsaved_draft("sample", "One");
    assert_eq!(app.asked_to_close(), KeepWindowShown);
    assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS);
    typing();
    assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS);
    assert!(app.jobs.borrow().is_empty() && is_open(id));
    app.answer(&[Key::Escape.into()]);
    assert!(app.ui.get_form().is_empty());

    // Closed by the user: the keyboard answers at once, but not with a key that was
    // held down before.
    app.close();
    app.ui
        .window()
        .dispatch_event(WindowEvent::KeyPressRepeated {
            text: Key::Return.into(),
        });
    app.ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Return.into(),
    });
    app.settle();
    assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS);
    app.press(Key::Escape);
    assert!(app.ui.get_form().is_empty() && gone().is_empty());
}

/// Whoever works on after "Keep waiting" keeps Bareed.
#[test]
fn working_on_after_keep_waiting_keeps_bareed_open() {
    let ways: [fn(&App, u64); 4] = [
        |app, _| {
            app.unsaved_draft("sample", "Three");
        },
        |_, other| handle_field_edited(other, "subject", "Changed"),
        |app, _| app.command("New folder"),
        // A message, a folder or a file is opened.
        |_, _| leaving::person_works(),
    ];
    for (at, works) in ways.into_iter().enumerate() {
        let app = App::new();
        let id = sending(&app, "One");
        let other = app.unsaved_draft("sample", "Two");
        app.close();
        app.pass(700);
        assert!(waits_shown(&app));
        // What was done before the answer does not count.
        leaving::person_works();
        app.answer(&[Key::Return.into()]);
        app.pass(210);
        assert!(leaving::waits(), "{at}");
        works(&app, other);
        app.pass(210);
        assert!(!leaving::waits(), "{at}");
        let status = app.ui.get_status();
        assert!(status.contains("stays open"), "{at}: {status}");
        on_job_done(id, "send", false, Ok(json!({})));
        app.pass(2100);
        assert!(gone().is_empty(), "{at}");
        assert!(!app.ui.get_leave_open(), "{at}");
    }
}

/// Setup looks twice a second. While another question is open it does not touch it, and
/// it asks after that.
#[test]
fn a_waiting_setup_leaves_an_open_question_alone() {
    let app = App::new();
    crate::with_state(|w| assert!(w.confirm_exit_with_outbox(1, &app.ui)));
    app.settle();
    assert!(leaving::question_open(&app.ui));
    let id = app.unsaved_draft("sample", "One");
    let asked = AtomicBool::new(false);
    let status = app.ui.get_status();
    for look in 0..3 {
        crate::setup_asks(&app.ui, &asked, look == 0, false);
        app.settle();
        assert_eq!(app.ui.get_form(), "Exit Bareed?");
        assert_eq!(app.ui.get_status(), status);
        assert!(!asked.load(std::sync::atomic::Ordering::Relaxed));
    }
    app.ui.invoke_submit("Cancel".into());
    app.settle();
    crate::setup_asks(&app.ui, &asked, false, false);
    app.settle();
    assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS);
    assert!(asked.load(std::sync::atomic::Ordering::Relaxed));
    assert!(is_open(id) && gone().is_empty());
}

#[test]
fn escape_does_not_throw_away_a_form_that_is_being_saved() {
    let app = App::new();
    app.typed_folder();
    app.ui.set_busy(true);
    app.press(Key::Escape);
    assert_eq!(app.ui.get_form(), "New folder");
    assert_eq!(app.typed(), "Projects");
    assert!(!app.ui.get_leave_open());
    let status = app.ui.get_status();
    assert!(status.contains("still saving the open form"), "{status}");
    // A sign-in is given up with this key.
    app.ui.set_sign_in_status("Waiting".into());
    assert!(!app.ui.invoke_leave_asks());
    app.ui.set_sign_in_status("".into());
    app.ui.set_busy(false);
    // This question goes back to its message, which is all still there.
    assert!(leaving::anything_unsaved(&app.ui));
    app.ui.set_form("Recipient key changed".into());
    assert!(!app.ui.invoke_leave_asks());
    assert!(!app.ui.get_leave_open());
}

/// A picture or a file arrives a while after it was chosen, as the answer of a job.
#[test]
fn a_file_put_in_a_form_is_a_change() {
    let app = App::new();
    app.command("New folder");
    let file = crate::attachments::stage("map.png", vec![1, 2, 3]);
    crate::with_state(|w| {
        let form = w.form_version;
        w.add_files(form, vec![file], vec![], &app.ui)
    });
    assert!(leaving::anything_unsaved(&app.ui));
}

/// A drive that does not answer must not hold Bareed for ever.
#[test]
fn a_file_that_is_being_written_can_be_cut_off() {
    let app = App::new();
    let mut file = leaving::FileSave::begin();
    file.chosen();
    assert!(!leaving::choosing_file() && leaving::writing_file());
    assert!(leaving::at_work(&app.ui));
    app.close();
    app.pass(700);
    assert!(waits_shown(&app));
    let text = app.ui.get_leave_text();
    assert!(text.contains("missing or incomplete"), "{text}");
    app.answer(&[Key::Tab.into(), Key::Return.into()]);
    assert_eq!(gone(), [Leave::Close]);
    drop(file);
    assert!(!leaving::writing_file());
}

#[test]
fn bareed_closes_after_a_file_only_when_it_was_written() {
    for fails in [true, false] {
        let app = App::new();
        let file = leaving::FileSave::writing();
        app.close();
        app.pass(700);
        assert!(waits_shown(&app));
        if fails {
            file.failed();
        }
        drop(file);
        app.pass(210);
        assert!(!app.ui.get_leave_open());
        assert_eq!(gone().is_empty(), fails);
    }
}

/// The message is stored as `sending`, as it is before it leaves.
#[test]
fn a_stored_message_stays_in_the_outbox() {
    let app = App::new();
    crate::DB.with(|d| *d.borrow_mut() = Some(app.store.clone()));
    let id = sending(&app, "One");
    let message = json!({"to": "bob@example.test", "subject": "One", "delivery": "sending"});
    let stored = app
        .store
        .store_item("sample", "drafts", message, true)
        .unwrap();
    assert_eq!(app.store.sending_count("sample"), 1);
    app.close();
    app.pass(700);
    assert!(waits_shown(&app));
    let text = app.ui.get_leave_text();
    assert!(text.contains("it stays in the Outbox"), "{text}");
    assert!(!text.contains("may not be sent"), "{text}");

    let item = stored["id"].as_str().unwrap();
    app.store
        .finish_send("sample", item, "ok", json!({}))
        .unwrap();
    assert_eq!(app.store.sending_count("sample"), 0);
    on_job_done(id, "send", false, Ok(json!({})));
    app.pass(210);
    assert_eq!(gone(), [Leave::Close]);
}

/// What the Kit hears at the end of the session, after `keep_for_shutdown`.
fn unsaved(app: &App) -> Unsaved {
    leaving::unsaved(&app.ui, false)
}

fn on_its_way(app: &App) -> bool {
    leaving::still_leaving(&app.ui)
}

/// A look at the Outbox is queued every ten seconds, and can wait behind a slow sync. It
/// is no reason to stop a shutdown, nor to ask again after "Keep editing".
#[test]
fn jobs_that_nobody_can_be_asked_about_hold_nothing_up() {
    let app = App::new();
    let _due = crate::Pending::new();
    crate::with_state(|w| w.writes_pending = 1);
    assert!(crate::pending_writes());
    assert_eq!(unsaved(&app), Unsaved::NOTHING);
    assert!(!on_its_way(&app));
    // Bareed is busy with something that is no form.
    app.ui.set_busy(true);
    assert_eq!(unsaved(&app), Unsaved::NOTHING);
    app.ui.set_busy(false);
    app.typed_folder();
    assert_eq!(app.asked_to_close(), KeepWindowShown);
    app.answer(&[Key::Escape.into()]);
    assert_eq!(unsaved(&app), Unsaved::of(true, false));
    assert!(!on_its_way(&app), "the Kit lets go");
    app.ui.set_busy(true);
    assert_eq!(unsaved(&app), Unsaved::of(true, true), "a form is saved");
}

/// A file that was chosen before "Keep waiting" is read a while later. Nobody did that.
#[test]
fn a_file_that_arrives_does_not_keep_bareed_open() {
    let app = App::new();
    let id = sending(&app, "One");
    let other = app.unsaved_draft("sample", "Two");
    with_session(other, |s| s.attaching = 2);
    app.close();
    app.pass(700);
    app.answer(&[Key::Return.into()]);
    let file = crate::attachments::stage("map.txt", vec![1]);
    finish_files_attach(other, vec![file], vec![]);
    finish_picture_insert(other, Ok(None));
    app.pass(210);
    assert!(leaving::waits());
    assert!(!app.ui.get_status().contains("stays open"));
    on_job_done(id, "send", false, Ok(json!({})));
    app.pass(210);
    // The file is a change, and that is asked about.
    assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS);
    assert!(gone().is_empty());
}

/// The Kit asks once more when the work that it was told of has ended, unless Bareed is
/// not on its way any more before that.
#[test]
fn a_wish_that_was_dropped_does_not_come_back_with_the_end_of_the_work() {
    let app = App::new();
    sending(&app, "One");
    let other = app.unsaved_draft("sample", "Two");
    app.asked_to_close();
    app.pass(700);
    app.answer(&[Key::Return.into()]);
    assert!(on_its_way(&app));
    handle_field_edited(other, "subject", "Changed");
    app.pass(70);
    assert!(!leaving::waits());
    // The message is still being sent. The Kit hears both, and lets go.
    assert!(!on_its_way(&app));
    assert!(unsaved(&app).running);
    // The next end of the session starts anew.
    assert_eq!(app.asked_to_close(), KeepWindowShown);
    assert!(on_its_way(&app));
}

/// Nothing to lose holds nothing up: also with a form that was only opened, an untouched
/// draft, and a window over them that only opens a file.
#[test]
fn the_end_of_the_session_goes_on_when_nothing_is_unsaved() {
    let app = App::new();
    assert!(session_ends(&app.jobs, stored));
    assert_eq!(unsaved(&app), Unsaved::NOTHING);
    assert!(!on_its_way(&app));

    app.command("New folder");
    let blank = DraftInit {
        to: String::new(),
        subject: String::new(),
        ..sample_init("sample", "imap")
    };
    let id = open_draft(blank, None);
    app.settle();
    assert_eq!(unsaved(&app), Unsaved::NOTHING);
    // "Attach files" over the draft, and "Insert picture" over the form.
    let picking = with_session(id, |s| {
        s.attaching = 1;
        Picking::begin(s)
    });
    let mut panel = leaving::FileSave::opening();
    assert_eq!(unsaved(&app), Unsaved::NOTHING);
    assert!(!on_its_way(&app));
    assert!(leaving::choosing_file(), "no window is hidden under it");
    // A file that was chosen there is read: that is work.
    panel.picked();
    assert_eq!(unsaved(&app), Unsaved::of(false, true));
    assert!(on_its_way(&app));
    drop(panel);
    assert_eq!(unsaved(&app), Unsaved::NOTHING);
    drop(picking);
    assert!(unsaved(&app).running && on_its_way(&app));
}

/// With something unsaved a window for files counts in both answers, whatever it is for.
#[test]
fn a_window_for_files_counts_at_the_end_of_the_session_beside_changes() {
    let app = App::new();
    let saves = leaving::FileSave::begin();
    assert_eq!(unsaved(&app), Unsaved::of(false, true));
    drop(saves);
    app.typed_folder();
    assert_eq!(unsaved(&app), Unsaved::of(true, false));
    assert!(!on_its_way(&app));
    let opens = leaving::FileSave::opening();
    assert_eq!(unsaved(&app), Unsaved::of(true, true));
    assert!(on_its_way(&app));
    drop(opens);
    assert_eq!(unsaved(&app), Unsaved::of(true, false));
}

#[test]
fn the_end_of_the_session_asks_about_a_changed_form() {
    let app = App::new();
    app.typed_folder();
    session_ends(&app.jobs, stored);
    assert_eq!(unsaved(&app), Unsaved::of(true, false));
    assert_eq!(app.asked_to_close(), KeepWindowShown);
    assert!(app.ui.get_leave_open() && on_its_way(&app));
    app.answer(&[Key::Escape.into()]);
    // The user goes on working, and the change is still there.
    assert!(!on_its_way(&app));
    assert_eq!(unsaved(&app), Unsaved::of(true, false));
    // The next time they give it up.
    app.asked_to_close();
    app.answer(&[Key::Backtab.into(), Key::Return.into()]);
    assert_eq!(gone(), [Leave::Close]);
    assert_eq!(unsaved(&app), Unsaved::NOTHING);
}

/// On Linux nobody asks: a draft is in Drafts, and then nothing is unsaved. One that could
/// not be saved still is. For Windows and macOS see `copies`.
#[test]
fn the_end_of_the_session_asks_about_a_draft_that_could_not_be_saved() {
    let app = App::new();
    let id = app.unsaved_draft("sample", "One");
    assert_eq!(unsaved(&app), Unsaved::of(true, false));
    assert!(!session_ends(&app.jobs, |_| Err("disk full".into())));
    assert_eq!(unsaved(&app), Unsaved::of(true, false));
    assert_eq!(app.asked_to_close(), KeepWindowShown);
    assert_eq!(app.ui.get_form(), UNSAVED_DRAFTS);
    assert!(on_its_way(&app) && is_open(id));
    drop(app);

    let app = App::new();
    app.unsaved_draft("sample", "One");
    assert!(session_ends(&app.jobs, stored));
    assert_eq!(unsaved(&app), Unsaved::NOTHING);
    assert_eq!(app.asked_to_close(), HideWindow);
}

#[test]
fn the_end_of_the_session_waits_for_a_message_that_is_sent() {
    let app = App::new();
    let id = sending(&app, "One");
    assert_eq!(unsaved(&app), Unsaved::of(false, true));
    assert_eq!(app.asked_to_close(), KeepWindowShown);
    assert!(on_its_way(&app));
    app.pass(700);
    assert!(waits_shown(&app));
    app.answer(&[Key::Return.into()]);
    // Waiting for it is on the way out, and something that runs.
    assert!(on_its_way(&app) && unsaved(&app).running);
    app.asked_to_close();
    assert!(waits_shown(&app), "the same question again");
    on_job_done(id, "send", false, Ok(json!({})));
    app.pass(210);
    assert_eq!(gone(), [Leave::Close]);
    assert_eq!(unsaved(&app), Unsaved::NOTHING);
}

/// Its changes are saved or given up, and a window that takes no input asks nothing.
#[test]
fn an_agreed_update_does_not_hold_up_the_end_of_the_session() {
    let app = App::new();
    app.typed_folder();
    assert_eq!(leaving::unsaved(&app.ui, true), Unsaved::NOTHING);
    app.ui.set_update_busy(true);
    app.ui.set_available("9.9.9".into());
    assert!(app.ui.get_restarting());
    assert_eq!(unsaved(&app), Unsaved::NOTHING);
}

/// It can ask in the middle of a command, when nobody can tell.
#[test]
fn the_end_of_the_session_can_ask_in_the_middle_of_a_command() {
    let app = App::new();
    crate::with_state(|_| assert!(unsaved(&app).changes));
    assert_eq!(unsaved(&app), Unsaved::NOTHING);
}

/// A message in a window of its own, as "Open in a new window" shows it.
fn reading_window() -> crate::MessageWindow {
    let window = crate::MessageWindow::new().unwrap();
    window.show().unwrap();
    crate::message_window::shown_for_test("sample", &window);
    window
}

/// Unless the user chose to keep Bareed in the tray, its close button ends it, with every
/// window that belongs to it.
#[test]
fn the_close_button_ends_bareed_unless_the_tray_was_chosen() {
    let app = App::new();
    assert!(!app.ui.get_background_enabled());
    assert!(!crate::stopping());
    let reader = reading_window();
    assert!(reader.window().is_visible());
    assert_eq!(app.close(), HideWindow);
    assert!(!app.ui.get_in_tray());
    assert!(
        !reader.window().is_visible(),
        "it would keep Bareed running"
    );
    assert!(leaving::still_leaving(&app.ui));
    assert!(crate::stopping(), "background work gives up");
    leaving::starts_for_test();
    assert!(!crate::stopping());
}

#[test]
fn leaving_after_an_answer_closes_the_reading_windows_too() {
    let app = App::new();
    let reader = reading_window();
    leaving::go(&app.ui, Leave::Close);
    assert_eq!(gone(), [Leave::Close]);
    assert!(!reader.window().is_visible());
    assert!(crate::stopping());
}

/// A close that was refused stops nothing.
#[test]
fn a_question_about_changes_stops_no_background_work() {
    let app = App::new();
    let reader = reading_window();
    app.typed_folder();
    assert_eq!(app.close(), KeepWindowShown);
    assert!(app.ui.get_leave_open());
    assert!(!crate::stopping());
    assert!(reader.window().is_visible());
    let _ = reader.hide();
}

/// Closing Bareed stops the syncs that run or wait.
#[test]
fn closing_bareed_stops_the_syncs() {
    let app = App::new();
    crate::DB.with(|d| *d.borrow_mut() = Some(app.store.clone()));
    crate::with_state(|w| crate::dispatch(&app.queues, w, &app.ui, Ok(Some(json!({"op":"sync"})))));
    let token = app.work.try_recv().unwrap().cancel.unwrap();
    assert!(!token.is_cancelled());
    assert_eq!(app.close(), HideWindow);
    assert!(token.is_cancelled());
}

/// Cancel in the title bar: no error, and the mailbox can sync again.
#[test]
fn a_cancelled_sync_is_no_failure() {
    let app = App::new();
    crate::DB.with(|d| *d.borrow_mut() = Some(app.store.clone()));
    crate::with_state(|w| crate::dispatch(&app.queues, w, &app.ui, Ok(Some(json!({"op":"sync"})))));
    let token = app.work.try_recv().unwrap().cancel.unwrap();
    assert!(app.ui.get_syncing());
    app.command("Cancel sync");
    assert!(token.is_cancelled());
    crate::with_state(|w| {
        w.sync_cancelled("sample", &app.ui);
        assert!(!w.is_syncing("sample"));
    });
    assert!(!app.ui.get_syncing());
    assert_eq!(app.ui.get_sync_error(), "");
    assert_eq!(app.ui.get_sync_state(), "Sync canceled.");
    assert_eq!(app.ui.get_status(), "Sync canceled.");
}

/// Cancel stops what a form only looks up. What it asked the server to change goes on.
#[test]
fn cancel_in_a_form_stops_what_it_looks_up() {
    let app = App::new();
    let submit = |request: &Value| {
        app.typed_folder();
        crate::with_state(|w| crate::dispatch(&app.queues, w, &app.ui, Ok(Some(request.clone()))));
        app.work.try_recv().unwrap().cancel
    };
    for request in [
        json!({"op":"autoconfig","body":{"email":"bob@example.test"}}),
        json!({"op":"detect-bridge","body":{}}),
        json!({"op":"account","body":{"provider":"imap","email":"bob@example.test"}}),
        json!({"op":"auto-replies-read"}),
        json!({"op":"rule-preview","body":{}}),
        json!({"op":"inspect-backup","body":{}}),
        json!({"op":"recover-list"}),
        json!({"op":"exchange","body":{"action":"calendars"}}),
    ] {
        let token = submit(&request).unwrap_or_else(|| panic!("{request}"));
        assert!(app.ui.get_busy());
        assert!(!token.is_cancelled());
        app.ui.invoke_submit("Cancel".into());
        assert!(app.ui.get_form().is_empty(), "{request}");
        assert!(!app.ui.get_busy());
        assert!(token.is_cancelled(), "{request}");
    }
    for request in [
        json!({"op":"folder","name":"Projects"}),
        json!({"op":"exchange","body":{"action":"share"}}),
        json!({"op":"exchange","body":{"action":"send"}}),
    ] {
        assert!(submit(&request).is_none(), "{request}");
        app.ui.set_form_lock_dismiss(false);
        app.ui.invoke_submit("Cancel".into());
    }
}

/// Opening and closing a shared mailbox changes the account: it goes on, and its form stays
/// until it is done.
#[test]
fn a_shared_mailbox_that_opens_is_not_cut_off() {
    for action in ["mount", "unmount"] {
        let app = App::new();
        app.typed_folder();
        let request = json!({"op":"exchange","body":{"action":action}});
        crate::with_state(|w| crate::dispatch(&app.queues, w, &app.ui, Ok(Some(request))));
        assert!(app.work.try_recv().unwrap().cancel.is_none(), "{action}");
        assert!(
            app.ui.get_busy() && app.ui.get_form_lock_dismiss(),
            "{action}"
        );
        assert!(!app.ui.get_form_cancelable(), "{action}");
        app.ui.set_form_lock_dismiss(false);
        app.ui.invoke_submit("Cancel".into());
    }
}

/// Escape does what Cancel does while a form looks something up. A form that saves stays
/// open, with what was typed.
#[test]
fn escape_stops_what_a_form_looks_up() {
    let app = App::new();
    app.ui.on_shortcut({
        let (weak, queues) = (app.ui.as_weak(), app.queues.clone());
        move |text, ctrl, shift, alt, typing| {
            let ui = weak.unwrap();
            let submit = |command: &str| {
                crate::with_state(|w| {
                    let result = w.submit(command, &ui);
                    crate::dispatch(&queues, w, &ui, result);
                });
            };
            crate::handle_shortcut(&ui, &text, ctrl, shift, alt, typing, submit, |_| {})
        }
    });
    let look_up = |request: Value| {
        crate::with_state(|w| crate::dispatch(&app.queues, w, &app.ui, Ok(Some(request))));
        app.settle();
        assert!(app.ui.get_busy());
        app.work.try_recv().unwrap().cancel
    };
    for request in [
        json!({"op":"autoconfig","body":{"email":"bob@example.test"}}),
        json!({"op":"detect-bridge","body":{}}),
        json!({"op":"account","body":{"provider":"imap","email":"bob@example.test"}}),
    ] {
        app.command("Add account");
        assert_eq!(app.ui.get_form(), "Add account");
        let token = look_up(request.clone()).unwrap();
        assert!(app.ui.get_form_cancelable());
        app.press(Key::Escape);
        assert!(token.is_cancelled(), "{request}");
        assert!(app.ui.get_form().is_empty(), "{request}");
        assert!(!app.ui.get_busy() && !app.ui.get_form_cancelable());
    }
    app.typed_folder();
    assert!(look_up(json!({"op":"folder","name":"Projects"})).is_none());
    assert!(!app.ui.get_form_cancelable());
    app.press(Key::Escape);
    assert_eq!(app.ui.get_form(), "New folder");
    assert_eq!(app.typed(), "Projects");
}

/// Both workers can be busy with other mailboxes for minutes. Cancel shows at once all the
/// same, a new sync can start, and the old one says nothing when it ends at last.
#[test]
fn a_cancelled_sync_that_still_waits_is_forgotten() {
    let app = App::new();
    crate::DB.with(|d| *d.borrow_mut() = Some(app.store.clone()));
    let sync = || {
        crate::with_state(|w| {
            crate::dispatch(&app.queues, w, &app.ui, Ok(Some(json!({"op":"sync"}))))
        });
        assert!(app.ui.get_syncing());
        app.work.try_recv().unwrap()
    };
    let old = sync();
    app.command("Cancel sync");
    assert!(old.cancel.as_ref().unwrap().is_cancelled());
    assert!(!app.ui.get_syncing());
    assert_eq!(app.ui.get_sync_state(), "Sync canceled.");
    assert_eq!(app.ui.get_status(), "Sync canceled.");
    crate::with_state(|w| assert!(!w.is_syncing("sample")));

    let new = sync();
    assert!(!new.cancel.as_ref().unwrap().is_cancelled());
    let shown = app.ui.get_sync_state();
    app.ui.set_status("Something else".into());
    let ends = |work: &crate::Work, ending, result| {
        let mut goes_on = false;
        crate::with_state(|w| {
            goes_on = crate::sync_ended(w, &app.ui, "sample", work.sync_gen, ending, &result);
        });
        goes_on
    };
    for (ending, result) in [
        (
            crate::SyncEnding::Cancelled,
            Err("Sync canceled.".to_owned()),
        ),
        (
            crate::SyncEnding::Offline,
            Err("Working offline".to_owned()),
        ),
        (
            crate::SyncEnding::Done,
            Err("The server is away.".to_owned()),
        ),
        (crate::SyncEnding::Done, Ok(json!({}))),
    ] {
        assert!(!ends(&old, ending, result));
        assert!(app.ui.get_syncing());
        assert_eq!(app.ui.get_sync_state(), shown);
        assert_eq!(app.ui.get_sync_error(), "");
        assert_eq!(app.ui.get_status(), "Something else");
    }
    assert!(ends(&new, crate::SyncEnding::Done, Ok(json!({}))));
    assert!(!app.ui.get_syncing());
    assert!(
        app.ui.get_sync_state().starts_with("Synced"),
        "{}",
        app.ui.get_sync_state()
    );
}

/// Reconnect right after Work offline syncs again, whatever still waits for its turn.
#[test]
fn working_offline_frees_the_mailbox_at_once() {
    let app = App::new();
    crate::DB.with(|d| *d.borrow_mut() = Some(app.store.clone()));
    crate::with_state(|w| crate::dispatch(&app.queues, w, &app.ui, Ok(Some(json!({"op":"sync"})))));
    let token = app.work.try_recv().unwrap().cancel.unwrap();
    app.ui.set_work_offline(true);
    crate::pause_syncs(&app.ui);
    assert!(token.is_cancelled());
    assert_eq!(app.ui.get_sync_state(), "Working offline");
    crate::with_state(|w| assert!(!w.is_syncing("sample")));
    app.ui.set_work_offline(false);
}
