//! Every way out of Bareed, and of a form, passes here: `anything_unsaved` tells whether
//! something would be lost, and `may_leave` asks. After the answer it goes on by itself.
use crate::{
    bring_forward, close_hint, compose_pane, i18n, store, viewer_pane, with_state,
    workspace::{self, Leave},
    Desktop, DB, EXIT_CONFIRMED,
};
use maktab_kit::session::Unsaved;
use slint::{CloseRequestResponse, ComponentHandle, Timer};
use std::{
    cell::{Cell, RefCell},
    sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    },
    time::{Duration, Instant},
};

pub mod waiting;
pub use waiting::{person_works, waits};

/// What became of a wish to leave.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Answer {
    /// Nothing stands in the way.
    Go,
    /// A question is open. Its answer goes on, or not.
    Asked,
    /// Something has to end first, and Bareed says so.
    Wait,
}

thread_local! {
    /// What the open question about a form stands in the way of.
    static ASKED_FOR: RefCell<Option<Leave>> = const { RefCell::new(None) };
    /// Save was the answer, and Bareed leaves when it is done.
    static SAVING_FIRST: Cell<bool> = const { Cell::new(false) };
    /// The user went on working, and the wish to close was dropped. What still runs has
    /// nothing to do with leaving any more, until Bareed is closed again.
    static DROPPED: Cell<Option<Instant>> = const { Cell::new(None) };
    /// The user knows that changes that were given up may come back.
    static TOLD: Cell<bool> = const { Cell::new(false) };
    /// The window was told to close.
    static LEFT: Cell<bool> = const { Cell::new(false) };
    /// What tests would have closed, started or removed.
    #[cfg(test)]
    pub static GONE: RefCell<Vec<Leave>> = const { RefCell::new(Vec::new()) };
}

thread_local! {
    /// How many there are of `FileSave`. Other threads give theirs back here.
    static FILES: Files = Files::default();
    /// Exit and Quit go through the normal draft and Outbox checks.
    static EXIT_MENU: Cell<bool> = const { Cell::new(false) };
    static USER_CLOSES: Cell<bool> = const { Cell::new(false) };
    /// "Close now" was the answer: running work holds nothing up on this way out.
    static CUT_OFF: Cell<bool> = const { Cell::new(false) };
    /// The drafts are being saved, and what the user wanted goes on after that.
    static DRAFTS_FIRST: Cell<bool> = const { Cell::new(false) };
    /// What happens now comes from a click or a key. Otherwise a question that opens may
    /// find somebody typing.
    static BY_PERSON: Cell<bool> = const { Cell::new(false) };
}

/// Does `work` as something that the user started, or that comes by itself.
fn by_person<T>(is: bool, work: impl FnOnce() -> T) -> T {
    let before = BY_PERSON.replace(is);
    let done = work();
    BY_PERSON.set(before);
    done
}

/// Whether the user chose to close although something still runs.
pub fn cut_off() -> bool {
    CUT_OFF.get()
}

/// Bareed stays open: "Close now" was for this way out only.
pub fn stays() {
    CUT_OFF.set(false);
    DRAFTS_FIRST.set(false);
}

/// The drafts are saved now, and Bareed leaves after that.
pub fn saves_drafts_first() {
    DRAFTS_FIRST.set(true);
}

#[derive(Clone, Default)]
struct Files {
    /// Windows of the system for files.
    choosing: Arc<AtomicUsize>,
    /// Those of them that only open a file, until one is chosen.
    opening: Arc<AtomicUsize>,
    /// Files that wait to be written, or are being written.
    writing: Arc<AtomicUsize>,
    /// How many times one could not be written.
    failed: Arc<AtomicUsize>,
}

/// A window of the system for files is open, or a file that was chosen in one waits to
/// be written or is being written. Begun on the thread of the windows, over any of them.
pub struct FileSave {
    files: Files,
    writes: bool,
    opens: bool,
}
impl FileSave {
    /// The window for files opens.
    pub fn begin() -> Self {
        Self::count(false)
    }
    /// The window only opens a file. It must not hold up the end of the session when
    /// nothing is unsaved.
    pub fn opening() -> Self {
        let mut save = Self::count(false);
        save.files.opening.fetch_add(1, Ordering::AcqRel);
        save.opens = true;
        save
    }
    /// The window is closed. What was chosen in it is read next, which is work.
    pub fn picked(&mut self) {
        if std::mem::take(&mut self.opens) {
            self.files.opening.fetch_sub(1, Ordering::AcqRel);
        }
    }
    /// The file was chosen before.
    pub fn writing() -> Self {
        Self::count(true)
    }
    fn count(writes: bool) -> Self {
        let save = FileSave {
            files: FILES.with(Files::clone),
            writes,
            opens: false,
        };
        save.counter().fetch_add(1, Ordering::AcqRel);
        save
    }
    fn counter(&self) -> &AtomicUsize {
        if self.writes {
            &self.files.writing
        } else {
            &self.files.choosing
        }
    }
    /// The window for files is closed, and the file is written next.
    pub fn chosen(&mut self) {
        if !self.writes {
            self.files.writing.fetch_add(1, Ordering::AcqRel);
            self.files.choosing.fetch_sub(1, Ordering::AcqRel);
            self.writes = true;
        }
    }
    pub fn failed(&self) {
        self.files.failed.fetch_add(1, Ordering::AcqRel);
    }
}
impl Drop for FileSave {
    fn drop(&mut self) {
        self.picked();
        self.counter().fetch_sub(1, Ordering::AcqRel);
    }
}

/// Whether a window for files is open. No window may be hidden under it: macOS would
/// never tell that it closed, and everything would wait for it forever.
pub fn choosing_file() -> bool {
    FILES.with(|files| files.choosing.load(Ordering::Acquire) != 0)
}

/// Whether a file that was chosen is not written yet.
pub fn writing_file() -> bool {
    FILES.with(|files| files.writing.load(Ordering::Acquire) != 0)
}

/// Whether a window for files is open that is more than one for opening a file, or a
/// file that was chosen in one is being read.
fn file_at_work() -> bool {
    FILES.with(|files| {
        files.choosing.load(Ordering::Acquire) > files.opening.load(Ordering::Acquire)
    })
}

fn files_failed() -> usize {
    FILES.with(|files| files.failed.load(Ordering::Acquire))
}

/// Distinguish explicit Exit from the window close gesture and session end.
pub fn request_exit(ui: &Desktop) {
    bring_forward(ui);
    EXIT_MENU.set(true);
    user_closes();
    ui.window()
        .dispatch_event(slint::platform::WindowEvent::CloseRequested);
    EXIT_MENU.set(false);
}

pub fn user_closes() {
    USER_CLOSES.set(true);
}

/// Whether a draft or a form is being saved or sent, a file is read or written, or a
/// "Save as" window is open. A window that only opens a file counts while something is
/// unsaved: the question about that comes after it.
///
/// Only what Bareed can ask about. Other jobs, such as the look at the Outbox every ten
/// seconds, can wait behind a slow sync: they would stop a shutdown without a reason that
/// anybody can see.
pub fn at_work(ui: &Desktop) -> bool {
    let unsaved = anything_unsaved(ui);
    waiting::form_works(ui)
        || file_at_work()
        || unsaved && choosing_file()
        || writing_file()
        || compose_pane::at_work(unsaved)
}

/// Whether Bareed waits for something before it goes on with closing.
fn waits_for_work(ui: &Desktop) -> bool {
    SAVING_FIRST.get() || DRAFTS_FIRST.get() || waits() || at_work(ui)
}

/// What the end of the session would lose or cut off. All that runs and counts in
/// `still_leaving` counts here as well. `updating`: Bareed agreed to restart, and its
/// changes are saved or given up.
pub fn unsaved(ui: &Desktop, updating: bool) -> Unsaved {
    let agreed = LEFT.get() || EXIT_CONFIRMED.with(Cell::get);
    if updating || agreed || ui.get_restarting() {
        return Unsaved::NOTHING;
    }
    // The Kit looks ten times a second. It asks once more by itself when what ran has
    // ended by the time it hears that Bareed stays open.
    let just_dropped = DROPPED
        .get()
        .is_some_and(|at| at.elapsed() < Duration::from_millis(500));
    Unsaved::of(anything_unsaved(ui), waits_for_work(ui) || just_dropped)
}

/// Whether Bareed is on its way out: it was told to close, a question is open, or
/// something is still being saved or sent. The system then waits for it.
pub fn still_leaving(ui: &Desktop) -> bool {
    LEFT.get()
        || EXIT_CONFIRMED.with(Cell::get)
        || ui.get_leave_open()
        // The Outbox has a question of its own.
        || ui.get_form() == workspace::UNSAVED_DRAFTS
        || ui.get_form() == "Exit Bareed?"
        || waits()
        || DROPPED.get().is_none() && waits_for_work(ui)
}

/// Whether something in Bareed has changes that nothing is saving or sending yet.
/// What a running save or send takes with it is `at_work`, until that fails.
pub fn anything_unsaved(ui: &Desktop) -> bool {
    form_unsaved(ui) || compose_pane::has_changes()
}

/// The same for the open form or the dialog of the categories.
fn form_unsaved(ui: &Desktop) -> bool {
    // The end of the session can ask in the middle of a command, and then nobody can tell.
    crate::STATE.with(|state| {
        state
            .try_borrow()
            .map_or(true, |w| w.as_ref().is_some_and(|w| w.form_changed(ui)))
    })
}

/// The close button, Alt+F4, the tray and Quit in the app menu.
pub fn close_requested(ui: Option<&Desktop>) -> CloseRequestResponse {
    DROPPED.set(None);
    let by_user = USER_CLOSES.take();
    if ui.is_some_and(|ui| ui.get_restarting() && ui.get_update_can_cancel()) {
        crate::update::cancel_install();
        return CloseRequestResponse::KeepWindowShown;
    }
    if let Some(ui) = ui.filter(|ui| {
        by_user
            && !EXIT_MENU.get()
            && ui.get_background_enabled()
            && !EXIT_CONFIRMED.get()
            && !ui.get_restarting()
            && !waits()
            && !question_open(ui)
    }) {
        tracing::info!(
            event = "app.close_requested",
            outcome = "tray",
            by_user,
            "Bareed was closed"
        );
        crate::close_to_tray(ui);
        return CloseRequestResponse::KeepWindowShown;
    }
    let asked_in = compose_pane::quit_asked_in();
    if let Some(ui) = ui.filter(|_| waits() && !EXIT_CONFIRMED.with(Cell::get)) {
        by_person(by_user, || waiting::again(ui));
        return CloseRequestResponse::KeepWindowShown;
    }
    CUT_OFF.set(false);
    let asks = |ui| may_leave(ui, &Leave::Close, asked_in) != Answer::Go;
    if ui.is_some_and(|ui| by_person(by_user, || asks(ui))) {
        return CloseRequestResponse::KeepWindowShown;
    }
    // File, message and compose windows belong to this one: they do not outlive it.
    ends(by_user);
    compose_pane::close_all();
    LEFT.set(true);
    // A window that hides ends the event loop only when it was the last one.
    #[cfg(not(test))]
    let _ = slint::quit_event_loop();
    CloseRequestResponse::HideWindow
}

/// Nothing holds Bareed open any more. The windows without unsaved work go, and what runs
/// in the background gives up.
fn ends(by_user: bool) {
    tracing::info!(
        event = "app.close_requested",
        outcome = "exit",
        by_user,
        "Bareed was closed"
    );
    crate::set_closing(true);
    if let Some(root) = crate::profile_root() {
        crate::jobs::cancel_all_syncs(&root);
    }
    viewer_pane::close_all();
    crate::message_window::close(None);
}

/// Before the update restarts Bareed. False: it goes on by itself after the answer.
pub fn for_update(ui: &Desktop) -> bool {
    CUT_OFF.set(false);
    by_person(true, || may_leave(ui, &Leave::Update, None)) == Answer::Go
}

/// Leaves, or asks first and leaves then.
pub fn leave(ui: &Desktop, way: Leave) {
    CUT_OFF.set(false);
    // Setup asks by itself.
    let chosen = matches!(way, Leave::ChooseProfile(_));
    by_person(chosen, || proceed(ui, way));
}

/// The drafts are saved. A form that was opened meanwhile has a question of its own, and
/// so has the Outbox.
pub fn go_after_drafts(ui: &Desktop, way: Leave) {
    DRAFTS_FIRST.set(false);
    if ends_bareed(&way) && choosing_file() {
        wait_for_file(ui);
        return go_after_file(ui, way);
    }
    proceed(ui, way);
}

/// Whether a question about leaving Bareed is open. The answer to it comes first.
pub fn question_open(ui: &Desktop) -> bool {
    let form = ui.get_form();
    if form == workspace::UNSAVED_DRAFTS || form == "Exit Bareed?" {
        let mut one_account = false;
        with_state(|w| one_account = w.leaving.account().is_some());
        return !one_account;
    }
    ui.get_leave_open() && !about_the_form()
}

/// Whether a question about leaving is open, also about one account. Automatic saves wait
/// for the answer.
pub fn asks_now(ui: &Desktop) -> bool {
    let form = ui.get_form();
    form == workspace::UNSAVED_DRAFTS
        || form == "Exit Bareed?"
        || ui.get_leave_open() && !about_the_form()
}

/// Whether the open question is about the form alone.
fn about_the_form() -> bool {
    ASKED_FOR.with(|a| a.borrow().as_ref().is_some_and(Leave::stays_inside))
}

/// The same after an answer: "Close now" still holds.
fn proceed(ui: &Desktop, way: Leave) {
    if may_leave(ui, &way, None) == Answer::Go {
        go(ui, way);
    }
}

/// Counts something in the store over all accounts.
fn across(count: fn(&store::Store, &str) -> usize) -> usize {
    let mut total = 0;
    with_state(|w| {
        total = DB.with(|db| {
            db.borrow().as_ref().map_or(0, |s| {
                w.accounts.iter().map(|a| count(s, &a.id)).sum::<usize>()
            })
        });
    });
    total
}

fn saving_sent() -> usize {
    DB.with(|db| db.borrow().as_ref().map_or(0, |s| s.saving_sent_count()))
}

/// Closes a form that has nothing to lose, or whose changes were given up.
fn close_form(ui: &Desktop) {
    ui.set_leave_open(false);
    with_state(|w| {
        if ui.get_cat_manage_open() {
            w.drop_category_dialog(ui);
        }
        if !ui.get_form().is_empty() {
            w.close_form(ui);
        }
    });
}

/// Asks about everything unsaved that stands in the way, one question at a time.
/// `asked_in`: the draft in whose own window Quit was chosen.
pub fn may_leave(ui: &Desktop, way: &Leave, asked_in: Option<u64>) -> Answer {
    if ui.get_restarting() {
        return Answer::Wait;
    }
    if EXIT_CONFIRMED.with(Cell::get) {
        return Answer::Go;
    }
    // A question about the form alone becomes the one about leaving Bareed.
    if ui.get_leave_open() && !about_the_form() {
        bring_forward(ui);
        return Answer::Asked;
    }
    let form = ui.get_form();
    if form == workspace::UNSAVED_DRAFTS || form == "Exit Bareed?" {
        // Already asked, unless that was about the drafts of one account.
        let mut narrower = false;
        with_state(|w| {
            narrower = w.leaving.account().is_some() && w.leaving != *way;
            if narrower {
                w.close_form(ui);
            }
        });
        if !narrower {
            bring_forward(ui);
            return Answer::Asked;
        }
    }
    if ends_bareed(way) && waits() {
        return Answer::Wait;
    }
    // Save was the answer, and what comes of it is not known yet.
    if SAVING_FIRST.get() && !ui.get_busy() {
        return Answer::Wait;
    }
    // An update can wait for this without a question: it closes nothing before that.
    let closes = matches!(way, Leave::Close | Leave::ChooseProfile(_));
    if ends_bareed(way) && (choosing_file() || !closes && writing_file()) {
        wait_for_file(ui);
        return Answer::Wait;
    }
    if closes && !cut_off() && waiting::begins(ui, way) {
        return Answer::Asked;
    }
    if !ui.get_form().is_empty() || ui.get_cat_manage_open() {
        if ui.get_busy() {
            if *way != Leave::Close && !cut_off() {
                close_hint(ui);
                ui.window().set_minimized(false);
                return Answer::Wait;
            }
        } else if form_unsaved(ui) {
            ask_about_form(ui, way);
            bring_forward(ui);
            return Answer::Asked;
        }
        close_form(ui);
    }
    let account = way.account();
    let safety = match compose_pane::check_close_safety(account) {
        compose_pane::CloseSafety::ActiveWork if cut_off() => {
            // That was about the running work, not about changes beside it.
            if compose_pane::has_changes() {
                compose_pane::CloseSafety::UnsavedDrafts
            } else {
                compose_pane::CloseSafety::Safe
            }
        }
        safety => safety,
    };
    match safety {
        compose_pane::CloseSafety::ActiveWork => {
            compose_pane::surface_dirty_draft(account);
            ui.set_status(
                i18n::tr("Wait for open drafts to finish saving or sending before closing Bareed.")
                    .into(),
            );
            ui.window().set_minimized(false);
            return Answer::Wait;
        }
        compose_pane::CloseSafety::UnsavedDrafts => {
            compose_pane::surface_dirty_draft(account);
            compose_pane::question_opens();
            with_state(|w| {
                w.leaving = way.clone();
                w.exit_asked_in = asked_in;
                w.confirm_exit_with_unsaved_drafts(ui);
            });
            ui.set_asked_by_itself(!BY_PERSON.get());
            bring_forward(ui);
            return Answer::Asked;
        }
        compose_pane::CloseSafety::Safe => {}
    }
    // Like Outlook: closing with mail still waiting in the Outbox asks first. After an
    // update Bareed is back at once, and sends it then.
    if matches!(way, Leave::Close | Leave::ChooseProfile(_)) {
        let (waiting, saving) = if cut_off() {
            // The question before told what becomes of the mail that is being sent.
            (across(store::Store::outbox_count), 0)
        } else {
            (across(store::Store::unsent_count), saving_sent())
        };
        let mut asked = false;
        with_state(|w| {
            asked = w.confirm_exit_with_outbox(waiting, ui)
                || w.confirm_exit_while_saving_sent(saving, ui);
            if !asked && EXIT_MENU.get() && *way == Leave::Close && ui.get_form().is_empty() {
                w.confirm_background_exit(ui);
                asked = true;
            }
            if asked {
                w.leaving = way.clone();
            }
        });
        if asked {
            ui.set_asked_by_itself(!BY_PERSON.get());
            ui.window().set_minimized(false);
            return Answer::Asked;
        }
    }
    if ends_bareed(way) && !copies_are_gone(ui) {
        return Answer::Wait;
    }
    Answer::Go
}

/// Bareed starts anew, in the same thread.
#[cfg(test)]
pub fn starts_for_test() {
    LEFT.set(false);
    TOLD.set(false);
    DROPPED.set(None);
    crate::set_closing(false);
}

/// Whether no copy is left of changes that were given up. The first time one cannot be
/// removed, Bareed says so and stays open; after that nothing holds the user up.
pub fn copies_are_gone(ui: &Desktop) -> bool {
    if compose_pane::remove_left_copies() {
        TOLD.set(false);
        return true;
    }
    if TOLD.replace(true) {
        return true;
    }
    stays();
    ui.set_status(
        i18n::tr("Bareed could not remove its copy of the changes you discarded, so they may come back in Drafts. Try again to go on anyway.")
            .into(),
    );
    ui.window().set_minimized(false);
    false
}

/// A moment later, when the work that led here is done.
fn later(ui: &Desktop, then: impl FnOnce(&Desktop) + 'static) {
    let weak = ui.as_weak();
    Timer::single_shot(Duration::ZERO, move || {
        if let Some(ui) = weak.upgrade() {
            then(&ui);
        }
    });
}

fn ends_bareed(way: &Leave) -> bool {
    !way.stays_inside() && way.account().is_none()
}

fn wait_for_file(ui: &Desktop) {
    ui.set_status(
        i18n::tr("Finish choosing the file, or wait until it is saved, before closing Bareed.")
            .into(),
    );
    ui.window().set_minimized(false);
}

/// The answer was given while a window for files was open: goes on after it.
fn go_after_file(ui: &Desktop, way: Leave) {
    let weak = ui.as_weak();
    Timer::single_shot(Duration::from_millis(100), move || {
        let Some(ui) = weak.upgrade() else { return };
        if choosing_file() || writing_file() && !cut_off() {
            go_after_file(&ui, way);
        } else if form_unsaved(&ui)
            || compose_pane::check_close_safety(None) != compose_pane::CloseSafety::Safe
        {
            // Something was written in the meantime.
            proceed(&ui, way);
        } else {
            go(&ui, way);
        }
    });
}

/// Nothing is unsaved any more: does what the user wanted.
pub fn go(ui: &Desktop, way: Leave) {
    // One that hangs is asked about when Bareed is closed again.
    if ends_bareed(&way) && (choosing_file() || writing_file() && !cut_off()) {
        wait_for_file(ui);
        return go_after_file(ui, way);
    }
    #[cfg(test)]
    {
        GONE.with(|g| g.borrow_mut().push(way.clone()));
        if matches!(way, Leave::Update | Leave::ChooseProfile(_)) {
            return;
        }
    }
    match way {
        Leave::Close | Leave::Setup => {
            EXIT_CONFIRMED.with(|c| c.set(true));
            ends(true);
            compose_pane::close_all();
            let _ = ui.hide();
            let _ = slint::quit_event_loop();
        }
        Leave::Update => later(ui, crate::update::install_now),
        Leave::ChooseProfile(path) => later(ui, move |ui| {
            let started = std::env::current_exe().and_then(|exe| {
                maktab_kit::update::command_without_console(exe)
                    .arg("--data-dir")
                    .arg(path)
                    .spawn()
            });
            match started {
                Ok(_) => go(ui, Leave::Close),
                Err(e) => ui.set_status(e.to_string().into()),
            }
        }),
        Leave::RemoveAccount(account) => later(ui, move |ui| {
            if crate::workspace_available(ui) {
                with_state(|w| w.ask_to_remove(&account, ui));
            }
        }),
        Leave::Form | Leave::EditCategory(_) => {}
    }
}

/// What the question about unsaved drafts leaves behind when setup asked.
pub fn setup_still_waits() -> &'static str {
    i18n::tr("Bareed stays open. Setup goes on when your changes are saved or discarded, or cancel it there.")
}

/// The action of the open form that keeps what is typed. None: it can only be done
/// or given up, as a sign-in or a move.
fn saving_action(ui: &Desktop) -> Option<slint::SharedString> {
    use slint::Model;
    let actions = ui.get_form_actions();
    ["Save", "Save draft", "Create"]
        .into_iter()
        .find_map(|name| actions.iter().find(|a| a == name))
}

fn ask_about_form(ui: &Desktop, way: &Leave) {
    let categories = ui.get_cat_manage_open();
    let name = if categories {
        i18n::tr("Manage categories").to_owned()
    } else if ui.get_form_title().is_empty() {
        i18n::tr_str(&ui.get_form())
    } else {
        ui.get_form_title().to_string()
    };
    show(ui, way, &name, categories || saving_action(ui).is_some());
}

/// Shows the question over the form called `name`.
pub fn show(ui: &Desktop, way: &Leave, name: &str, can_save: bool) {
    // An open list would stay on top of the question.
    crate::drop_down::close_lists(ui.window());
    let title = if can_save {
        i18n::tr1("Save changes to “{}”?", &name)
    } else {
        i18n::tr1("Discard changes to “{}”?", &name)
    };
    let text = match way {
        Leave::Setup => i18n::tr("Bareed Setup is waiting to update Bareed, which closes for it. Unsaved changes will be lost if you discard them."),
        Leave::Update => i18n::tr("Bareed restarts for the update. Unsaved changes will be lost if you discard them."),
        Leave::Close | Leave::ChooseProfile(_) => i18n::tr("Bareed is about to close. Unsaved changes will be lost if you discard them."),
        Leave::RemoveAccount(_) | Leave::Form | Leave::EditCategory(_) => i18n::tr("Unsaved changes will be lost if you discard them."),
    };
    if !way.stays_inside() {
        compose_pane::question_opens();
    }
    ASKED_FOR.with(|a| *a.borrow_mut() = Some(way.clone()));
    ui.set_leave_title(title.into());
    ui.set_leave_text(text.into());
    ui.set_leave_can_save(can_save);
    ui.set_leave_waits(false);
    ui.set_asked_by_itself(!BY_PERSON.get());
    ui.set_leave_asked(ui.get_leave_asked().wrapping_add(1));
    ui.set_leave_open(true);
}

/// Another category is chosen for editing. True: the one in the dialog is changed,
/// and the question comes first.
pub fn asks_before_category(ui: &Desktop, id: &str) -> bool {
    if ui.get_cat_edit_id() == id || !form_unsaved(ui) {
        return false;
    }
    by_person(true, || {
        ask_about_form(ui, &Leave::EditCategory(id.to_owned()))
    });
    true
}

pub fn wire(ui: &Desktop) {
    let weak = ui.as_weak();
    // Escape in a form, and Close in the dialog of the categories.
    ui.on_leave_asks(move || {
        let Some(ui) = weak.upgrade() else {
            return false;
        };
        // Cancel goes back to the message behind this one, and loses nothing.
        if ui.get_form() == "Recipient key changed" || !form_unsaved(&ui) {
            return false;
        }
        if ui.get_busy() {
            // It is not known yet whether what is typed can be saved. A sign-in is
            // given up with this key.
            let saves = ui.get_sign_in_status().is_empty();
            if saves {
                close_hint(&ui);
            }
            return saves;
        }
        by_person(true, || ask_about_form(&ui, &Leave::Form));
        true
    });
    let weak = ui.as_weak();
    ui.on_leave_answer(move |answer| {
        if let Some(ui) = weak.upgrade() {
            by_person(true, || answered(&ui, &answer));
        }
    });
}

fn answered(ui: &Desktop, answer: &str) {
    if waiting::answered(ui, answer) {
        return;
    }
    let Some(way) = ASKED_FOR.with(|a| a.borrow_mut().take()) else {
        return;
    };
    match answer {
        "save" => save_form(ui, way),
        "discard" => {
            discard_form(ui, &way);
            go_on(ui, way);
        }
        _ => {
            stays();
            if way == Leave::Setup {
                ui.set_status(setup_still_waits().into());
            }
        }
    }
}

fn discard_form(ui: &Desktop, way: &Leave) {
    match way {
        Leave::EditCategory(_) => with_state(|w| w.cancel_edit_category(ui)),
        Leave::Form if ui.get_cat_manage_open() => ui.invoke_close_category_dialog(),
        Leave::Form => ui.invoke_submit("Cancel".into()),
        _ => close_form(ui),
    }
}

/// The form is dealt with: looks for what else is unsaved, and leaves.
fn go_on(ui: &Desktop, way: Leave) {
    match way {
        Leave::Form => {}
        Leave::EditCategory(id) => with_state(|w| w.start_edit_category(&id, ui)),
        way => proceed(ui, way),
    }
}

fn save_form(ui: &Desktop, way: Leave) {
    let form = ui.get_form();
    if ui.get_cat_manage_open() {
        ui.invoke_save_category();
    } else if let Some(action) = saving_action(ui) {
        ui.invoke_submit(action);
    }
    // The form closes itself when it is saved, or says why not.
    if way != Leave::Form {
        SAVING_FIRST.set(true);
        go_on_when_saved(ui, way, form, Instant::now(), 0);
    }
}

/// Waits for the answer to Save. A form that could not be saved stays open, and Bareed
/// with it. `quiet`: how many looks in a row found nobody at work.
fn go_on_when_saved(
    ui: &Desktop,
    way: Leave,
    form: slint::SharedString,
    started: Instant,
    quiet: u32,
) {
    if waits() {
        // Closed once more meanwhile: that waits for the same, and goes on.
        SAVING_FIRST.set(false);
        return;
    }
    let open = ui.get_form();
    let saved = if form.is_empty() {
        !ui.get_busy() && !form_unsaved(ui)
    } else {
        open.is_empty()
    };
    if saved {
        SAVING_FIRST.set(false);
        return go_on(ui, way);
    }
    // Another form took its place: it has a question of its own.
    let replaced = open != form;
    let quiet = if ui.get_busy() { 0 } else { quiet + 1 };
    // The list of the categories is read again a moment after one is saved.
    if replaced || quiet > 20 || started.elapsed() > Duration::from_secs(30) {
        SAVING_FIRST.set(false);
        stays();
        return bring_forward(ui);
    }
    let weak = ui.as_weak();
    Timer::single_shot(Duration::from_millis(60), move || {
        if let Some(ui) = weak.upgrade() {
            go_on_when_saved(&ui, way, form, started, quiet);
        }
    });
}
