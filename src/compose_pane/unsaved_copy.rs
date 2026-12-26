//! While Bareed asks what becomes of unsaved drafts, it saves nothing in Drafts by itself:
//! Discard has to find them as they were. In that time a copy of the changes is in the
//! mailbox, for when nobody answers; see `store::unsaved_copy`.
use super::*;
use crate::store::Store;
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::sync::mpsc;

/// The end of the session asks a moment after the copies are written.
const UNTIL_ASKED: Duration = Duration::from_secs(2);

/// A copy that is being written.
struct Writing {
    session: u64,
    copy: String,
    /// The changes that it has.
    edit: u64,
    ended: mpsc::Receiver<bool>,
}

thread_local! {
    static WRITING: RefCell<Vec<Writing>> = const { RefCell::new(Vec::new()) };
    static PAUSED: Cell<bool> = const { Cell::new(false) };
    /// The copies are written, and the question comes until then or not at all.
    static ASKED_UNTIL: Cell<Option<Instant>> = const { Cell::new(None) };
    /// Copies of changes that were given up, and that could not be removed.
    static LEFT: RefCell<Vec<Left>> = const { RefCell::new(Vec::new()) };
}

struct Left {
    account: String,
    draft: Option<String>,
    copies: Vec<String>,
}

fn mailbox() -> Option<Arc<Store>> {
    crate::DB.with(|db| db.try_borrow().ok()?.clone())
}

/// Whether automatic saves wait for an answer.
pub(super) fn paused() -> bool {
    PAUSED.get()
}

/// One that runs already ends in a known way: it is in Drafts when this returns, or it
/// does not get there.
fn pause(on: bool) {
    let before = PAUSED.replace(on);
    if on || before {
        if let Some(store) = mailbox() {
            store.hold_autosave(on);
        }
    }
}

/// Looks whether a question is still open. However it was closed, automatic saves go on.
pub(super) fn still_asks() -> bool {
    hear();
    let soon = ASKED_UNTIL
        .get()
        .is_some_and(|until| Instant::now() < until);
    if !soon {
        ASKED_UNTIL.set(None);
    }
    let ui = main_ui();
    if ui
        .as_ref()
        .is_some_and(|ui| ui.get_leave_open() && ui.get_leave_waits())
    {
        // The question is whether to wait for what runs, so that is not stopped.
        PAUSED.set(true);
        return true;
    }
    let asks = soon || ui.is_some_and(|ui| crate::leaving::asks_now(&ui));
    pause(asks);
    asks
}

/// Copies the changes that nothing is saving, and leaves running saves alone.
pub fn copy_changes() {
    write(&mut Vec::new());
}

/// While a question is open, a draft in its own window can still be written in. What is
/// typed there gets a copy in the rhythm of the automatic saves, and so does what could not
/// be copied before. `asks`: the question is about leaving, not about one draft alone.
pub(super) fn copy_later_changes(asks: bool) {
    write_those(&mut Vec::new(), |d| {
        (asks || d.discard_confirm) && d.autosave_due()
    });
}

/// The question about this one draft opens: its automatic save is in Drafts by now, or it
/// does not get there.
pub(super) fn stop_autosave(save: &str) {
    if let Some(store) = mailbox() {
        store.stop_autosave(save);
    }
}

/// Tries again to remove copies of changes that were given up. Whether none is left.
pub fn remove_left_copies() -> bool {
    let left = LEFT.take();
    if left.is_empty() {
        return true;
    }
    let store = mailbox();
    let still: Vec<_> = left
        .into_iter()
        .filter(|one| {
            !store.as_ref().is_some_and(|s| {
                s.forget_copies(&one.account, one.draft.as_deref(), &one.copies)
                    .is_ok()
            })
        })
        .collect();
    let none = still.is_empty();
    LEFT.with(|l| l.borrow_mut().extend(still));
    none
}

/// An automatic save of this draft was refused: its changes are nowhere yet.
pub(super) fn copy_after_refused_save(id: u64) {
    write_those(&mut Vec::new(), |d| d.id == id);
}

/// A question about leaving opens.
pub fn question_opens() {
    ASKED_UNTIL.set(None);
    pause(true);
    copy_changes();
}

/// The session ends: what is unsaved is asked about right after this, if anybody can be.
pub(super) fn session_ends() {
    ASKED_UNTIL.set(Some(Instant::now() + UNTIL_ASKED));
    pause(true);
}

/// Bareed starts anew, in the same thread.
#[cfg(test)]
pub(super) fn starts_for_test() {
    WRITING.take();
    PAUSED.set(false);
    ASKED_UNTIL.set(None);
    LEFT.take();
}

#[cfg(test)]
pub(super) fn nobody_asked() {
    ASKED_UNTIL.set(None);
}

/// Begins a copy of each draft with changes that have none yet. `tried` has the states
/// that were sent before. Returns how many were begun.
pub(super) fn write(tried: &mut Vec<(u64, u64)>) -> usize {
    write_those(tried, |_| true)
}

fn write_those(tried: &mut Vec<(u64, u64)>, which: impl Fn(&DraftSession) -> bool) -> usize {
    let Some(store) = mailbox() else {
        return 0;
    };
    hear();
    let jobs: Vec<_> = SESSIONS.with(|s| {
        let Ok(mut list) = s.try_borrow_mut() else {
            return Vec::new();
        };
        let drafts = list.iter_mut().filter(|d| which(d));
        drafts.filter_map(|draft| draft.new_copy(tried)).collect()
    });
    let begun = jobs.len();
    for (writing, tell, account, request, files) in jobs {
        let store = store.clone();
        let work = move || {
            let _files = files;
            let hold = store.holders.hold(crate::holders::Holder::BackgroundTask);
            let done = catch_unwind(AssertUnwindSafe(|| {
                crate::jobs::execute(&store, &account, request).is_ok()
            }));
            drop(hold);
            drop(store);
            let _ = tell.send(done.unwrap_or(false));
        };
        // One that does not start drops `tell`, which is heard as a failure.
        let _ = std::thread::Builder::new().spawn(work);
        WRITING.with(|w| w.borrow_mut().push(writing));
    }
    begun
}

type NewCopy = (Writing, mpsc::Sender<bool>, String, Value, Vec<Arc<Picked>>);

impl DraftSession {
    /// A signature is in use as soon as it is stored: only its author does that. What is
    /// being saved or sent is not copied either.
    fn new_copy(&mut self, tried: &mut Vec<(u64, u64)>) -> Option<NewCopy> {
        let state = (self.id, self.lifecycle.edit_gen);
        if self.is_signature()
            || self.lifecycle.has_active_io()
            || !self.lifecycle.is_dirty()
            || self.copied == Some(state.1)
            || tried.contains(&state)
            || WRITING.with(|w| w.borrow().iter().any(|w| (w.session, w.edit) == state))
        {
            return None;
        }
        tried.push(state);
        self.sync_inline_pictures();
        // One that could not be written is tried again under its name.
        let again = self.unwritten.take().filter(|c| self.copies.contains(c));
        let copy = again.unwrap_or_else(crate::store::uid);
        self.copies.retain(|c| *c != copy);
        // It names the copies before this one, which it takes the place of.
        let (mut request, _) = self.build_job("keep", true, None);
        request["copy"] = json!(copy);
        self.copies.push(copy.clone());
        let (tell, ended) = mpsc::channel();
        let writing = Writing {
            session: self.id,
            copy,
            edit: state.1,
            ended,
        };
        Some((
            writing,
            tell,
            self.account.clone(),
            request,
            self.held_files(),
        ))
    }

    /// Whether all changes are in Drafts or in a copy.
    pub(super) fn is_kept(&self) -> bool {
        let changes = self.lifecycle.is_dirty() && self.copied != Some(self.lifecycle.edit_gen);
        !changes && !self.lifecycle.has_active_io() && self.attaching == 0
    }

    /// The changes are given up, or go to another account.
    pub(super) fn drop_copies(&mut self) {
        self.copied = None;
        let copies = std::mem::take(&mut self.copies);
        if copies.is_empty() {
            return;
        }
        let gone = mailbox().is_some_and(|s| {
            s.forget_copies(&self.account, self.draft_id.as_deref(), &copies)
                .is_ok()
        });
        if !gone {
            note("a copy of given up changes could not be removed");
            let (account, draft) = (self.account.clone(), self.draft_id.clone());
            LEFT.with(|l| {
                l.borrow_mut().push(Left {
                    account,
                    draft,
                    copies,
                })
            });
        }
    }

    /// They are in Drafts now, and the copies went with the same write.
    pub(super) fn copies_were_saved(&mut self) {
        self.copied = None;
        self.copies.clear();
    }
}

/// Whether a copy is still being written.
pub(super) fn writing() -> bool {
    WRITING.with(|w| !w.borrow().is_empty())
}

/// Tells the drafts about the copies that are written.
pub(super) fn hear() {
    let mut ended = Vec::new();
    WRITING.with(|w| {
        w.borrow_mut().retain(|one| match one.ended.try_recv() {
            Err(mpsc::TryRecvError::Empty) => true,
            answer => {
                ended.push((one.session, one.copy.clone(), one.edit, answer == Ok(true)));
                false
            }
        });
    });
    for (session, copy, edit, written) in ended {
        // One that is not in the list was saved or given up while it was being written.
        let failed = with_session(session, |s| {
            let Some(at) = s.copies.iter().position(|c| *c == copy) else {
                return false;
            };
            if written {
                s.copies.drain(..at);
                s.copied = Some(edit);
            } else {
                s.unwritten = Some(copy);
            }
            !written
        });
        if failed == Some(true) {
            note("a copy of an unsaved draft could not be written");
        }
    }
}
