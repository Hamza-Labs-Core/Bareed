//! Reads the words inside attachments in the background, one file at a
//! time, so that the search finds them. See `store::file_text` for what is
//! kept and `viewers::reading` for how a file is read. Only files already on
//! this computer are read: nothing is downloaded for it.
//!
//! It is not to be noticed: it stops while the person types, clicks or
//! scrolls, rests after each file as long as the work on it took, and its
//! process gives way to every other program. The newest mail comes first. A
//! file that hangs, or that its process ends on, is left out for good after
//! its second try, hours after the first: what is slow on a busy computer may
//! not be later. Closing Bareed meanwhile is no try (see
//! `store::file_text`). At the end of the session it stops at once, so that
//! open drafts have the time to themselves (see `make_way`).
use crate::holders::Holder;
use crate::store::{FileText, Store, Waiting, WaitingFile};
use crate::viewers::reading::Rest;
use crate::viewers::{Kind, Refusal};
use std::cell::Cell;
use std::collections::HashSet;
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, Weak};
use std::time::{Duration, Instant};

/// How a file is read: `viewers::reading::read_words`, or a test's own way.
type Read<'a> = &'a dyn Fn(Kind, &str, Vec<u8>) -> Words;
type Words = Result<(String, Rest), Refusal>;

/// How long to wait before looking for new files, and after a time when
/// none could be read.
const LOOK: Duration = Duration::from_secs(5);
const LATER: Duration = Duration::from_secs(60);
const LATEST: Duration = Duration::from_secs(30 * 60);
/// Older messages indexed again in one go.
const NAMES: usize = 16;
/// How long the person must have done nothing in Bareed.
const QUIET: Duration = Duration::from_secs(3);
/// The longest rest after a file.
const REST: Duration = Duration::from_secs(10);

/// How long nothing is read once the session is about to end. Another program
/// can still keep it from ending, so the reading goes on after that.
const ASIDE: Duration = Duration::from_secs(30);
/// How long to wait, after a process ended or hung, for the word that the
/// session ends: the system may have ended that process first.
const SETTLE: Duration = Duration::from_secs(2);

/// Until when nothing is read, in milliseconds since `begun`.
static MAKE_WAY: AtomicU64 = AtomicU64::new(0);

/// When the person last did something, in milliseconds since `begun`.
static ACTIVE: AtomicU64 = AtomicU64::new(0);

fn begun() -> Instant {
    static BEGUN: OnceLock<Instant> = OnceLock::new();
    *BEGUN.get_or_init(Instant::now)
}

/// The person typed, clicked or scrolled in one of Bareed's windows.
pub fn person_is_active() {
    ACTIVE.store(begun().elapsed().as_millis() as u64, Ordering::Relaxed);
}

fn person_is_quiet() -> bool {
    begun().elapsed().saturating_sub(Duration::from_millis(ACTIVE.load(Ordering::Relaxed))) >= QUIET
}

/// The session is about to end: a file being read is given up, which is no
/// try, and no other is begun for a while.
pub fn make_way() {
    let until = begun().elapsed().saturating_add(ASIDE);
    MAKE_WAY.store(until.as_millis() as u64, Ordering::Relaxed);
}

pub fn making_way() -> bool {
    begun().elapsed() < Duration::from_millis(MAKE_WAY.load(Ordering::Relaxed))
}

/// What came of reading a file. When its process hung, ended or did not
/// start, that is the file's or the system's fault only if Bareed is not told
/// to stop within `wait`.
fn settled(
    read: Result<(String, Rest), Refusal>,
    stopped: &dyn Fn() -> bool,
    wait: Duration,
) -> Result<(String, Rest), Refusal> {
    if matches!(read, Err(Refusal::TooSlow | Refusal::Unsealed)) {
        let since = Instant::now();
        loop {
            if stopped() {
                return Err(Refusal::Cancelled);
            }
            if since.elapsed() >= wait {
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    }
    read
}

/// How a round of reading ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Round {
    /// Nothing waits any more, or only what is to be tried later.
    Done,
    /// A file is being shown or printed, which goes first.
    Later,
    /// The process that reads a file could not be started or shut in.
    Unable,
    /// Bareed is closing.
    Closed,
}

/// The mail that an earlier version indexed without recipients and file names.
/// It is indexed again a part at a time, in turn with the files that are read:
/// a large mailbox takes days, and new mail should not wait for that.
struct Older {
    more: Cell<bool>,
    /// After an error it is left alone until then, longer each time.
    until: Cell<Option<Instant>>,
    pause: Cell<Duration>,
}
impl Older {
    fn new() -> Self {
        Self { more: Cell::new(true), until: Cell::new(None), pause: Cell::new(LATER) }
    }
    fn is_due(&self, now: Instant) -> bool {
        self.more.get() && self.until.get().is_none_or(|until| now >= until)
    }
    /// `index` indexes one part, and tells whether more is left.
    fn turn(&self, now: Instant, index: impl FnOnce() -> crate::Result<bool>) {
        match index() {
            Ok(more) => {
                self.more.set(more);
                self.until.set(None);
                self.pause.set(LATER);
            }
            Err(error) => {
                tracing::warn!("older mail could not be indexed again yet: {error}");
                let pause = self.pause.get();
                self.until.set(Some(now + pause));
                self.pause.set((pause * 2).min(LATEST));
            }
        }
    }
}

/// Reads what waits until `cancelled`. Runs on the indexing thread, which
/// has nothing else left to do.
pub fn run(store: &Weak<Store>, cancelled: &dyn Fn() -> bool) {
    let stopped = || cancelled() || making_way();
    let read = |kind: Kind, name: &str, bytes: Vec<u8>| {
        settled(crate::viewers::reading::read_words(kind, name, bytes, &stopped), &stopped, SETTLE)
    };
    // All that is done from one rest to the next counts, also going through
    // the mail of an earlier version and adding text to the index.
    let begun_work = Cell::new(Instant::now());
    let rest = || {
        let since = Instant::now();
        let long = since.duration_since(begun_work.get()).min(REST);
        while !cancelled() && (since.elapsed() < long || !person_is_quiet() || making_way()) {
            std::thread::sleep(Duration::from_millis(100));
        }
        begun_work.set(Instant::now());
    };
    let nap = |long: Duration| {
        std::thread::sleep(long);
        begun_work.set(Instant::now());
    };
    let busy = || crate::viewers::any_open() || making_way();
    if let Some(db) = store.upgrade() {
        if let Err(error) = db.note_unfinished_reading() {
            tracing::warn!("a file whose reading never ended could not be noted: {error}");
        }
    }
    take_turns(store, &read, &rest, &nap, &busy, cancelled);
}

/// Reads files and indexes older mail in turn until `cancelled`. `rest`
/// returns when it is time for the next work, and `nap` waits when there is none.
fn take_turns(
    store: &Weak<Store>,
    read: Read,
    rest: &dyn Fn(),
    nap: &dyn Fn(Duration),
    busy: &dyn Fn() -> bool,
    cancelled: &dyn Fn() -> bool,
) {
    let older = Older::new();
    // Before each file, one part of the older mail.
    let quiet = || {
        rest();
        if cancelled() || !older.is_due(Instant::now()) {
            return;
        }
        let Some(db) = store.upgrade() else { return };
        let _hold = db.holders.hold(Holder::SearchIndex);
        older.turn(Instant::now(), || db.index_names(NAMES));
    };
    let mut later = LATER;
    loop {
        let pause = match round_beside(&|| store.upgrade(), read, &quiet, busy, cancelled) {
            Ok(Round::Closed) => return,
            Ok(Round::Done) => {
                later = LATER;
                LOOK
            }
            Ok(Round::Later) => LOOK * 2,
            failed => {
                match failed {
                    Err(error) => tracing::warn!("the text of attachments could not be kept: {error}"),
                    Ok(_) => tracing::warn!("attachments could not be read for the search"),
                }
                let pause = later;
                later = (later * 2).min(LATEST);
                pause
            }
        };
        let since = Instant::now();
        while since.elapsed() < pause {
            if cancelled() {
                return;
            }
            // No file is to be read now, which leaves the time to older mail.
            if older.is_due(Instant::now()) {
                quiet();
            } else {
                nap(Duration::from_millis(500));
            }
        }
    }
}

/// Reads everything that waits now. The store is held only between files,
/// never while one is read, so that closing Bareed waits for none; `store`
/// says None once it is closed. `quiet` returns when it is time for the
/// next file, and `busy` tells that a file is being shown, which goes first,
/// or that the session is about to end.
pub fn round_beside<S: Deref<Target = Store>>(
    store: &dyn Fn() -> Option<S>,
    read: Read,
    quiet: &dyn Fn(),
    busy: &dyn Fn() -> bool,
    cancelled: &dyn Fn() -> bool,
) -> crate::Result<Round> {
    let mut skip = HashSet::new();
    let mut kept = 0usize;
    // The next to read, the newest at the end.
    let mut next = vec![];
    let ended = loop {
        quiet();
        if cancelled() {
            break Round::Closed;
        }
        // Asked before a message is taken out with all its files.
        if busy() {
            break Round::Later;
        }
        let Some(db) = store() else { break Round::Closed };
        let hold = db.holders.hold(Holder::SearchIndex);
        // First all that an earlier version stored, to begin with the newest.
        if !db.queue_older_files()? {
            continue;
        }
        if next.is_empty() {
            next = db.newest_waiting_files(&skip)?;
            next.reverse();
        }
        let Some(place) = next.pop() else { break Round::Done };
        let waiting = db.waiting_files(&place)?;
        drop((hold, db));
        let Some(mut waiting) = waiting else { continue };
        // Asked again before each further file: None once Bareed closes.
        let wanted = |waiting: &Waiting| -> crate::Result<Option<bool>> {
            let Some(db) = store() else { return Ok(None) };
            let _hold = db.holders.hold(Holder::SearchIndex);
            db.files_still_wanted(waiting).map(Some)
        };
        // Noted only while the file is with its reader, not between two: what
        // ends Bareed then is not the file's doing.
        let noted = |kind: Kind, name: &str, bytes: Vec<u8>| -> crate::Result<Words> {
            let Some(db) = store() else { return Ok(Err(Refusal::Cancelled)) };
            let hold = db.holders.hold(Holder::SearchIndex);
            if !db.reading_begins(&place, &|| cancelled() || busy())? {
                return Ok(Err(Refusal::Cancelled));
            }
            drop((hold, db));
            let read = read(kind, name, bytes);
            if let Some(db) = store() {
                let _hold = db.holders.hold(Holder::SearchIndex);
                db.reading_ended()?;
            }
            Ok(read)
        };
        let found = read_files(&mut waiting, &noted, quiet, cancelled, &wanted)?;
        // Moved to Junk, blocked or deleted meanwhile. That is no try; the
        // store takes it off the queue when it is looked at again.
        if found.unwanted {
            continue;
        }
        let Some(db) = store() else { break Round::Closed };
        let _hold = db.holders.hold(Holder::SearchIndex);
        if let Some(ended) = found.ended {
            if ended == Round::Unable {
                db.set_files_unable(true);
            }
            break if cancelled() { Round::Closed } else { ended };
        }
        if !found.texts.is_empty() {
            db.set_files_unable(false);
        }
        // What was read is kept at once; only the slow files are tried again.
        let again: &[usize] = if waiting.may_try_again() { &found.slow } else { &[] };
        db.keep_file_text(&waiting, &found.texts, again)?;
        // One whose files changed while they were read waits again; it is
        // left for the next round.
        skip.insert(place);
        kept += usize::from(again.is_empty() || !found.texts.is_empty());
    };
    if kept > 0 {
        if let Some(db) = store() {
            db.files_were_read();
        }
    }
    Ok(ended)
}

/// As [`round_beside`], with no file being shown.
#[cfg(test)]
pub fn round<S: Deref<Target = Store>>(
    store: &dyn Fn() -> Option<S>,
    read: Read,
    quiet: &dyn Fn(),
    cancelled: &dyn Fn() -> bool,
) -> crate::Result<Round> {
    round_beside(store, read, quiet, &|| false, cancelled)
}

struct Found {
    texts: Vec<FileText>,
    /// The places of the files that took too long, were read only in part for
    /// want of time, or whose process ended before it answered.
    slow: Vec<usize>,
    /// The files are not to be read any more.
    unwanted: bool,
    /// Why the files were not read to the end.
    ended: Option<Round>,
}

/// `read` fails only when the store does.
fn read_files(
    waiting: &mut Waiting,
    read: &dyn Fn(Kind, &str, Vec<u8>) -> crate::Result<Words>,
    quiet: &dyn Fn(),
    cancelled: &dyn Fn() -> bool,
    wanted: &dyn Fn(&Waiting) -> crate::Result<Option<bool>>,
) -> crate::Result<Found> {
    let mut found = Found { texts: vec![], slow: vec![], unwanted: false, ended: None };
    for (n, WaitingFile { at, name, bytes }) in std::mem::take(&mut waiting.files).into_iter().enumerate() {
        if n > 0 {
            quiet();
        }
        if cancelled() {
            found.ended = Some(Round::Closed);
            break;
        }
        if n > 0 {
            match wanted(waiting)? {
                Some(true) => {}
                Some(false) => {
                    found.unwanted = true;
                    break;
                }
                None => {
                    found.ended = Some(Round::Closed);
                    break;
                }
            }
        }
        // Its contents may not be what its name says.
        let Ok(kind) = crate::viewers::detect(&name, &bytes) else { continue };
        match read(kind, &name, bytes)? {
            Ok((text, rest)) => {
                if rest == Rest::Late {
                    found.slow.push(at);
                }
                found.texts.push(FileText { at, name, text, more: rest != Rest::All });
            }
            Err(Refusal::Busy | Refusal::Cancelled) => found.ended = Some(Round::Later),
            Err(Refusal::Unsealed) => found.ended = Some(Round::Unable),
            Err(Refusal::TooSlow) => found.slow.push(at),
            // Damaged, locked with a password or too much for the engine:
            // it has no words to find, and is not tried again.
            Err(_) => {}
        }
        if found.ended.is_some() {
            break;
        }
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn it_waits_until_the_person_is_quiet() {
        person_is_active();
        assert!(!person_is_quiet());
        // Closing does not wait for that.
        let since = Instant::now();
        run(&Weak::new(), &|| true);
        assert!(since.elapsed() < QUIET);
    }

    #[test]
    fn a_reading_that_never_ended_is_counted_as_soon_as_reading_begins() {
        let tmp = tempfile::tempdir().unwrap();
        let place = ("a".to_owned(), "1".to_owned());
        let db = Store::open(tmp.path()).unwrap();
        db.ingest("a", "1", serde_json::json!({"folder":"Inbox","subject":"Plans","receivedDateTime":"2026-03-01T09:00:00Z",
            "policyEvidenceVersion":crate::pictures::POLICY_EVIDENCE_VERSION,"attachments":[{"name":"a.txt","contentBytes":"aGk="}],
            "from":{"emailAddress":{"address":"ann@x.test"}},"body":{"content":"See"}}), &[]).unwrap();
        assert!(db.reading_begins(&place, &|| false).unwrap());
        drop(db);
        let db = std::sync::Arc::new(Store::open(tmp.path()).unwrap());
        // This start ends before it reads anything: the note is not its own.
        db.reading_ended().unwrap();
        assert!(db.is_reading_noted());
        assert_eq!(db.unfinished_readings("a", "1"), 0);
        run(&std::sync::Arc::downgrade(&db), &|| true);
        assert_eq!((db.unfinished_readings("a", "1"), db.is_reading_noted()), (1, false));
        run(&std::sync::Arc::downgrade(&db), &|| true);
        assert_eq!(db.unfinished_readings("a", "1"), 1);
    }

    #[test]
    fn new_files_do_not_wait_for_all_of_the_older_mail() {
        let tmp = tempfile::tempdir().unwrap();
        let db = std::sync::Arc::new(Store::open(tmp.path()).unwrap());
        let ids: Vec<String> = (0..40).map(|n| format!("old{n}")).collect();
        for id in &ids {
            db.ingest("a", id, serde_json::json!({"folder":"Inbox","subject":"Plans","receivedDateTime":"2026-02-01T09:00:00Z",
                "from":{"emailAddress":{"address":"ann@x.test"}},"body":{"content":"See"}}), &[]).unwrap();
        }
        db.ingest("a", "new", serde_json::json!({"folder":"Inbox","subject":"Plans","receivedDateTime":"2026-03-01T09:00:00Z",
            "policyEvidenceVersion":crate::pictures::POLICY_EVIDENCE_VERSION,"attachments":[{"name":"a.txt","contentBytes":"aGk="}],
            "from":{"emailAddress":{"address":"ann@x.test"}},"body":{"content":"See"}}), &[]).unwrap();
        db.forget_names_for_test(&ids.iter().map(|id| ("a", id.as_str())).collect::<Vec<_>>());
        // How much of the older mail was left when the file was read.
        let left = Cell::new(None);
        let read = |_: Kind, _: &str, _: Vec<u8>| {
            left.set(Some(db.names_waiting()));
            Ok(("words".to_owned(), Rest::All))
        };
        let done = || left.get().is_some() && db.names_waiting() == 0;
        take_turns(&std::sync::Arc::downgrade(&db), &read, &|| (), &|_| (), &|| false, &done);
        assert_eq!(left.get(), Some(40 - NAMES));
        assert_eq!(db.names_waiting(), 0);
    }

    #[test]
    fn older_mail_that_could_not_be_indexed_is_tried_again_later() {
        let (older, now) = (Older::new(), Instant::now());
        let fails = || -> crate::Result<bool> { Err("disk full".into()) };
        assert!(older.is_due(now));
        older.turn(now, fails);
        assert!(!older.is_due(now + LATER / 2) && older.is_due(now + LATER));
        older.turn(now, fails);
        assert!(!older.is_due(now + LATER) && older.is_due(now + LATER * 2));
        for _ in 0..20 {
            older.turn(now, fails);
        }
        assert!(older.is_due(now + LATEST), "it never stops for good");
        // One that works starts the pauses again.
        older.turn(now, || Ok(true));
        assert!(older.is_due(now));
        older.turn(now, fails);
        assert!(older.is_due(now + LATER));
        older.turn(now, || Ok(false));
        assert!(!older.is_due(now + LATEST));
    }

    #[test]
    fn it_stops_when_the_session_ends_and_that_is_no_try() {
        let never = Duration::from_secs(600);
        make_way();
        assert!(making_way());
        for refusal in [Refusal::TooSlow, Refusal::Unsealed] {
            assert_eq!(settled(Err(refusal), &making_way, never), Err(Refusal::Cancelled));
            // Nothing ended: it was the file, or the system.
            assert_eq!(settled(Err(refusal), &|| false, Duration::ZERO), Err(refusal));
        }
        // The word can come a little after the process is gone.
        let asked = Cell::new(0);
        let later = || asked.replace(asked.get() + 1) == 2;
        assert_eq!(settled(Err(Refusal::TooSlow), &later, never), Err(Refusal::Cancelled));
        // What was read, or said by the engine, stands.
        assert_eq!(settled(Ok(("words".into(), Rest::All)), &making_way, never), Ok(("words".into(), Rest::All)));
        assert_eq!(settled(Err(Refusal::Unreadable), &making_way, never), Err(Refusal::Unreadable));
    }
}
