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

#[cfg(test)]
pub(super) fn nobody_asked() {
    ASKED_UNTIL.set(None);
}

/// Begins a copy of each draft with changes that have none yet. `tried` has the states
/// that were sent before. Returns how many were begun.
pub(super) fn write(tried: &mut Vec<(u64, u64)>) -> usize {
    let Some(store) = mailbox() else {
        return 0;
    };
    hear();
    let jobs: Vec<_> = SESSIONS.with(|s| {
        let Ok(mut list) = s.try_borrow_mut() else {
            return Vec::new();
        };
        let drafts = list.iter_mut();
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
        // It names the copies before this one, which it takes the place of.
        let (mut request, _) = self.build_job("keep", true, None);
        let copy = crate::store::uid();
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
            }
            !written
        });
        if failed == Some(true) {
            note("a copy of an unsaved draft could not be written");
        }
    }
}
