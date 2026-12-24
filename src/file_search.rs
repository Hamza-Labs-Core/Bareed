//! Reads the words inside attachments in the background, one file at a
//! time, so that the search finds them. See `store::file_text` for what is
//! kept and `viewers::reading` for how a file is read. Only files already on
//! this computer are read: nothing is downloaded for it.
//!
//! It is not to be noticed: it stops while the person types, clicks or
//! scrolls, rests after each file as long as the file took, and its process
//! gives way to every other program. The newest mail comes first. A file that
//! hangs is left out for good after its second try; closing Bareed meanwhile
//! is no try (see `store::file_text`).
use crate::holders::Holder;
use crate::store::{Store, Waiting};
use crate::viewers::{Kind, Refusal};
use std::cell::Cell;
use std::collections::HashSet;
use std::ops::Deref;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{OnceLock, Weak};
use std::time::{Duration, Instant};

/// How a file is read: `viewers::reading::read_words`, or a test's own way.
type Read<'a> = &'a dyn Fn(Kind, &str, Vec<u8>) -> Result<(String, bool), Refusal>;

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

/// Reads what waits until `cancelled`. Runs on the indexing thread, which
/// has nothing else left to do.
pub fn run(store: &Weak<Store>, cancelled: &dyn Fn() -> bool) {
    let took = Cell::new(Duration::ZERO);
    let read = |kind: Kind, name: &str, bytes: Vec<u8>| {
        let since = Instant::now();
        let words = crate::viewers::reading::read_words(kind, name, bytes, cancelled);
        took.set(took.get() + since.elapsed());
        words
    };
    let quiet = || {
        let (since, rest) = (Instant::now(), took.take().min(REST));
        while !cancelled() && (since.elapsed() < rest || !person_is_quiet()) {
            std::thread::sleep(Duration::from_millis(100));
        }
    };
    // First what is known already: recipients and file names in mail that an
    // earlier version indexed without them.
    loop {
        quiet();
        let Some(db) = store.upgrade().filter(|_| !cancelled()) else { return };
        let _hold = db.holders.hold(Holder::SearchIndex);
        let since = Instant::now();
        match db.index_names(NAMES) {
            Ok(true) => took.set(since.elapsed()),
            Ok(false) => break,
            Err(error) => {
                tracing::warn!("older mail could not be indexed again: {error}");
                break;
            }
        }
    }
    let mut later = LATER;
    loop {
        let pause = match round(&|| store.upgrade(), &read, &quiet, cancelled) {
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
            std::thread::sleep(Duration::from_millis(500));
        }
    }
}

/// Reads everything that waits now. The store is held only between files,
/// never while one is read, so that closing Bareed waits for none; `store`
/// says None once it is closed. `quiet` returns when it is time for the
/// next file.
pub fn round<S: Deref<Target = Store>>(
    store: &dyn Fn() -> Option<S>,
    read: Read,
    quiet: &dyn Fn(),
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
        let found = read_files(&mut waiting, read, quiet, cancelled, &wanted)?;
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
        if found.slow && waiting.may_try_again() {
            db.files_failed(&waiting)?;
            skip.insert(place);
            continue;
        }
        db.keep_file_text(&waiting, &found.texts)?;
        // One whose files changed while they were read waits again; it is
        // left for the next round.
        skip.insert(place);
        kept += 1;
    };
    if kept > 0 {
        if let Some(db) = store() {
            db.files_were_read();
        }
    }
    Ok(ended)
}

struct Found {
    texts: Vec<(String, String)>,
    /// A file took too long.
    slow: bool,
    /// The files are not to be read any more.
    unwanted: bool,
    /// Why the files were not read to the end.
    ended: Option<Round>,
}

fn read_files(
    waiting: &mut Waiting,
    read: Read,
    quiet: &dyn Fn(),
    cancelled: &dyn Fn() -> bool,
    wanted: &dyn Fn(&Waiting) -> crate::Result<Option<bool>>,
) -> crate::Result<Found> {
    let mut found = Found { texts: vec![], slow: false, unwanted: false, ended: None };
    for (n, (name, bytes)) in std::mem::take(&mut waiting.files).into_iter().enumerate() {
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
        match read(kind, &name, bytes) {
            Ok((text, _)) => found.texts.push((name, text)),
            Err(Refusal::Busy | Refusal::Cancelled) => found.ended = Some(Round::Later),
            Err(Refusal::Unsealed) => found.ended = Some(Round::Unable),
            Err(Refusal::TooSlow) => found.slow = true,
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
}
