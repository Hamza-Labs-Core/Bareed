//! Bareed is told to close while something is still being saved or sent. It asks whether
//! to wait, and closes by itself once that is done. Only "Close now" cuts the work off.
use super::*;

const LOOK: Duration = Duration::from_millis(60);
/// Work that is over sooner needs no question.
const LOOKS_BEFORE_ASKING: u32 = 5;
/// A form shows what became of it a moment after the work ended.
const QUIET_LOOKS: u32 = 20;

struct Waits {
    /// Tells apart the looks for this one and for one before it.
    run: u64,
    way: Leave,
    /// The drafts that were being saved or sent.
    drafts: Vec<u64>,
    /// The form that was. The dialog of the categories has no name.
    form: Option<slint::SharedString>,
    looks: u32,
    quiet: u32,
    shown: bool,
    /// "Keep waiting" was the answer, and how Bareed was then.
    kept: Option<Work>,
    /// The question had to say that mail may be lost.
    unsure: bool,
    /// How many files could not be written before.
    files_failed: usize,
}

/// What the user has open and is writing.
struct Work {
    drafts: Vec<(u64, u64)>,
    /// Its name, and what tells a change in it.
    form: Option<(slint::SharedString, (u64, u64))>,
    /// The category in the dialog: which one, its name and its colour.
    category: Option<[slint::SharedString; 3]>,
}

impl Work {
    fn now(ui: &Desktop) -> Self {
        let name = ui.get_form();
        let mut form = None;
        if !name.is_empty() {
            with_state(|w| form = Some((name.clone(), w.form_mark(ui))));
        }
        Work {
            drafts: compose_pane::edit_marks(),
            form,
            category: ui.get_cat_manage_open().then(|| {
                [
                    ui.get_cat_edit_id(),
                    ui.get_cat_edit_name(),
                    ui.get_cat_edit_color(),
                ]
            }),
        }
    }
    /// Whether something was opened or changed since `before`. What only went away was
    /// saved or sent.
    fn went_on(&self, before: &Work) -> bool {
        let category = match (&self.category, &before.category) {
            (Some(now), Some(before)) => now != before && !now[1].is_empty(),
            (now, _) => now.is_some(),
        };
        // The work itself can lead to another form, or show the same one anew.
        let form = match (&self.form, &before.form) {
            (Some((name, (version, state))), Some((old, (old_version, old_state)))) => {
                name == old && version == old_version && state != old_state
            }
            (now, _) => now.is_some(),
        };
        category || form || self.drafts.iter().any(|d| !before.drafts.contains(d))
    }
}

thread_local! {
    /// The user opened something since "Keep waiting".
    static WORKED: Cell<bool> = const { Cell::new(false) };
    static WAITS: RefCell<Option<Waits>> = const { RefCell::new(None) };
    static RUN: Cell<u64> = const { Cell::new(0) };
}

/// Whether Bareed closes as soon as the running work is done.
pub fn waits() -> bool {
    WAITS.with(|w| w.borrow().is_some())
}

/// The user opens something in Bareed. After "Keep waiting" Bareed then stays open.
pub fn person_works() {
    WORKED.set(true);
}

/// What runs, as far as the question tells about it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Running {
    /// A draft, a signature or a form is being saved.
    pub saves: bool,
    pub sign_in: bool,
    /// A file that the user chose is being written.
    pub file: bool,
    /// Messages on their way that are stored: the next start finds them in the Outbox.
    pub stored: bool,
    /// Messages that the server took. Only their copy in Sent is missing.
    pub copies: bool,
    /// Messages of which that is not known.
    pub unsure: bool,
}

/// Whether the open form or the dialog of the categories is being saved or sent.
pub(super) fn form_works(ui: &Desktop) -> bool {
    let name = ui.get_form();
    let question = name == workspace::UNSAVED_DRAFTS || name == "Exit Bareed?";
    ui.get_busy()
        && !question
        && (!name.is_empty() || ui.get_cat_manage_open())
        && (form_unsaved(ui) || across(store::Store::sending_count) + saving_sent() > 0)
}

/// What runs now, with the drafts and the form that it belongs to.
fn look_around(ui: &Desktop) -> Option<(Running, Vec<u64>, Option<slint::SharedString>)> {
    let jobs = compose_pane::running_jobs();
    let (stored, copies) = (across(store::Store::sending_count), saving_sent());
    let form = form_works(ui);
    let file = writing_file();
    if !form && !file && jobs.drafts.is_empty() {
        return None;
    }
    // What the Outbox sends by itself could be taken for the message of the user.
    let alone = crate::DUE_IN_FLIGHT.with(|due| due.borrow().is_empty());
    let form_sends = form && alone && stored + copies > jobs.sends;
    let sends = jobs.sends + usize::from(form_sends);
    let sure = alone && !jobs.schedules && stored + copies >= sends;
    let sign_in = form && !ui.get_sign_in_status().is_empty();
    let running = Running {
        saves: jobs.saves || form && !form_sends && !sign_in,
        sign_in,
        file,
        stored: sends > 0 && sure && stored > 0,
        copies: sends > 0 && sure && copies > 0,
        unsure: sends > 0 && !sure,
    };
    Some((running, jobs.drafts, form.then(|| ui.get_form())))
}

/// What runs and what closing now means for it. It promises only what holds: a message is
/// stored before it goes out, and `Store::open` looks after one that was cut off.
pub fn text(running: &Running) -> String {
    let mut lines = Vec::new();
    if running.unsure {
        lines.push(i18n::tr("Mail is still on its way out and may not be stored yet. If you close now, it may not be sent, and your latest changes to it may be lost."));
    }
    if running.stored {
        lines.push(i18n::tr("Mail is still being sent. If you close now, it stays in the Outbox. What has not left yet is sent when Bareed is open again. What may have left already is not sent again by itself."));
    }
    if running.copies {
        lines.push(i18n::tr("Your mail was sent, but its copy for Sent is still being saved. If you close now, that copy may be missing."));
    }
    if running.saves {
        lines.push(i18n::tr("Changes are still being saved. If you close now, they may be lost. What was saved before stays."));
    }
    if running.file {
        lines.push(i18n::tr(
            "A file is still being saved. If you close now, it may be missing or incomplete.",
        ));
    }
    if running.sign_in {
        lines.push(i18n::tr(
            "A sign-in is still running. If you close now, the account may not be connected.",
        ));
    }
    lines.push(closes_by_itself());
    lines.join("\n\n")
}

fn closes_by_itself() -> &'static str {
    i18n::tr("Bareed closes by itself when this is done, unless you go on working in it.")
}

/// Shows the question. The answer in place is to wait.
pub fn show(ui: &Desktop, running: &Running) {
    // Drafts beside the one that is being saved or sent.
    compose_pane::copy_changes();
    crate::drop_down::close_lists(ui.window());
    ui.set_leave_title(i18n::tr("Bareed is not finished yet").into());
    ui.set_leave_text(text(running).into());
    ui.set_leave_can_save(false);
    ui.set_leave_waits(true);
    ui.set_asked_by_itself(!BY_PERSON.get());
    ui.set_leave_asked(ui.get_leave_asked().wrapping_add(1));
    ui.set_leave_open(true);
}

/// Waits for what runs, and asks if that takes longer than a moment. False: nothing runs.
pub(super) fn begins(ui: &Desktop, way: &Leave) -> bool {
    let Some((running, drafts, form)) = look_around(ui) else {
        return false;
    };
    let run = RUN.get() + 1;
    RUN.set(run);
    WAITS.with(|w| {
        *w.borrow_mut() = Some(Waits {
            run,
            way: way.clone(),
            drafts,
            form,
            looks: 0,
            quiet: 0,
            shown: false,
            kept: None,
            unsure: running.unsure,
            files_failed: files_failed(),
        })
    });
    look_later(ui, run);
    true
}

/// Bareed is closed once more after "Keep waiting", by the user or by the end of the
/// session: the same question again. That is no answer.
pub(super) fn again(ui: &Desktop) {
    let kept = WAITS.with(|w| w.borrow().as_ref().is_some_and(|w| w.kept.is_some()));
    if !kept || ui.get_leave_open() {
        return bring_forward(ui);
    }
    let Some((running, ..)) = look_around(ui) else {
        return;
    };
    WAITS.with(|w| {
        if let Some(w) = w.borrow_mut().as_mut() {
            (w.kept, w.shown, w.unsure) = (None, true, running.unsure);
        }
    });
    show(ui, &running);
    bring_forward(ui);
}

/// The answer to the question, if it is this one that was open.
pub(super) fn answered(ui: &Desktop, answer: &str) -> bool {
    if !ui.get_leave_waits() {
        return false;
    }
    ui.set_leave_waits(false);
    if answer == "discard" {
        if let Some(waits) = WAITS.with(|w| w.borrow_mut().take()) {
            CUT_OFF.set(true);
            proceed(ui, waits.way);
        }
        return true;
    }
    WORKED.set(false);
    let work = Work::now(ui);
    WAITS.with(|w| {
        if let Some(w) = w.borrow_mut().as_mut() {
            (w.kept, w.shown) = (Some(work), false);
        }
    });
    ui.set_status(closes_by_itself().into());
    true
}

fn look_later(ui: &Desktop, run: u64) {
    let weak = ui.as_weak();
    Timer::single_shot(LOOK, move || {
        if let Some(ui) = weak.upgrade() {
            look(&ui, run);
        }
    });
}

fn look(ui: &Desktop, run: u64) {
    let mine = WAITS.with(|w| {
        let mut w = w.borrow_mut();
        if w.as_ref().is_some_and(|w| w.run == run) {
            w.take()
        } else {
            None
        }
    });
    let Some(mut waits) = mine else { return };
    if let Some(before) = &waits.kept {
        if WORKED.get() || Work::now(ui).went_on(before) {
            // Whoever works in Bareed again does not want it to go away.
            DROPPED.set(Some(Instant::now()));
            ui.set_status(
                i18n::tr("Bareed stays open, because you are working in it again.").into(),
            );
            return;
        }
    }
    if let Some((running, drafts, form)) = look_around(ui) {
        waits.quiet = 0;
        waits.looks += 1;
        for id in drafts {
            if !waits.drafts.contains(&id) {
                waits.drafts.push(id);
            }
        }
        if form.is_some() {
            waits.form = form;
        }
        if waits.shown {
            // A message leaves the Outbox a moment before Bareed hears that it went.
            if waits.unsure || !running.unsure {
                waits.unsure = running.unsure;
                let text = text(&running);
                if ui.get_leave_text() != text.as_str() {
                    ui.set_leave_text(text.into());
                }
            }
        } else if waits.kept.is_none() && waits.looks >= LOOKS_BEFORE_ASKING && !ui.get_leave_open()
        {
            (waits.shown, waits.unsure) = (true, running.unsure);
            show(ui, &running);
            bring_forward(ui);
        }
        WAITS.with(|w| *w.borrow_mut() = Some(waits));
        return look_later(ui, run);
    }
    let form_stays = waits.form.as_ref().is_some_and(|form| {
        ui.get_form() == *form && (!form.is_empty() || ui.get_cat_manage_open() && form_unsaved(ui))
    });
    if form_stays && waits.quiet < QUIET_LOOKS {
        waits.quiet += 1;
        WAITS.with(|w| *w.borrow_mut() = Some(waits));
        return look_later(ui, run);
    }
    if waits.shown {
        ui.set_leave_open(false);
        ui.set_leave_waits(false);
    }
    // What failed stays open and says why, and Bareed with it.
    let failed = compose_pane::show_failed(&waits.drafts);
    if form_stays || failed.is_some() || files_failed() != waits.files_failed {
        if let Some(why) = failed.filter(|why| !why.is_empty()) {
            ui.set_status(why.into());
        }
        return bring_forward(ui);
    }
    // Anything written in the meantime has a question of its own.
    CUT_OFF.set(false);
    proceed(ui, waits.way);
}
