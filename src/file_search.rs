//! Reads the words inside attachments in the background, one file at a
//! time, so that the search finds them. See `store::file_text` for what is
//! kept and `viewers::reading` for how a file is read. Only files already on
//! this computer are read: nothing is downloaded for it.
use crate::holders::Holder;
use crate::store::{Store, Waiting};
use crate::viewers::{Kind, Refusal};
use std::collections::HashSet;
use std::ops::Deref;
use std::sync::Weak;
use std::time::{Duration, Instant};

/// How a file is read: `viewers::reading::read_words`, or a test's own way.
type Read<'a> = &'a dyn Fn(Kind, &str, Vec<u8>) -> Result<(String, bool), Refusal>;

/// How long to wait before looking for new files, and after a time when
/// none could be read.
const LOOK: Duration = Duration::from_secs(5);
const LATER: Duration = Duration::from_secs(60);
const LATEST: Duration = Duration::from_secs(30 * 60);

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
    let read = |kind: Kind, name: &str, bytes: Vec<u8>| {
        crate::viewers::reading::read_words(kind, name, bytes, cancelled)
    };
    let mut later = LATER;
    loop {
        let pause = match round(&|| store.upgrade(), &read, cancelled) {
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
/// says None once it is closed.
pub fn round<S: Deref<Target = Store>>(store: &dyn Fn() -> Option<S>, read: Read, cancelled: &dyn Fn() -> bool) -> crate::Result<Round> {
    let mut skip = HashSet::new();
    let mut kept = 0usize;
    let ended = loop {
        if cancelled() {
            break Round::Closed;
        }
        let Some(db) = store() else { break Round::Closed };
        let hold = db.holders.hold(Holder::SearchIndex);
        let queued = db.queue_older_files()?;
        let waiting = db.next_waiting_files(&skip)?;
        drop((hold, db));
        let Some(mut waiting) = waiting else {
            if queued {
                break Round::Done;
            }
            continue;
        };
        let place = (waiting.account.clone(), waiting.id.clone());
        let found = match read_files(&mut waiting, read) {
            Ok(found) => found,
            Err(ended) => break if cancelled() { Round::Closed } else { ended },
        };
        let Some(db) = store() else { break Round::Closed };
        let _hold = db.holders.hold(Holder::SearchIndex);
        if found.slow && db.try_files_again(&waiting)? {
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
}

fn read_files(waiting: &mut Waiting, read: Read) -> Result<Found, Round> {
    let mut found = Found { texts: vec![], slow: false };
    for (name, bytes) in std::mem::take(&mut waiting.files) {
        // Its contents may not be what its name says.
        let Ok(kind) = crate::viewers::detect(&name, &bytes) else { continue };
        match read(kind, &name, bytes) {
            Ok((text, _)) => found.texts.push((name, text)),
            Err(Refusal::Busy | Refusal::Cancelled) => return Err(Round::Later),
            Err(Refusal::Unsealed) => return Err(Round::Unable),
            Err(Refusal::TooSlow) => found.slow = true,
            // Damaged, locked with a password or too much for the engine:
            // it has no words to find, and is not tried again.
            Err(_) => {}
        }
    }
    Ok(found)
}
