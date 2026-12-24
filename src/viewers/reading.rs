//! The words of an attachment, for the search. A file is opened as one
//! being shown is: in an engine process of its own, shut in and ended when
//! its words are out or its time is up.
use super::{child, engines_room, Engine, Kind, Opener, Refusal, OPEN_TIMEOUT};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};
use unicode_normalization::UnicodeNormalization;

/// The most text kept from one file.
pub const READ_LIMIT: usize = 1 << 20;
/// How long an engine may gather words before it stops with what it has.
pub const READ_TIMEOUT: Duration = Duration::from_secs(20);

/// What the words of a file lack.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rest {
    /// Nothing that Bareed knows of.
    All,
    /// There is more than is kept, or a part cannot be read.
    Cut,
    /// The time was up. On a busy computer that says nothing of the file.
    Late,
}

impl Rest {
    pub fn code(self) -> u8 {
        match self {
            Rest::All => 0,
            Rest::Cut => 1,
            Rest::Late => 2,
        }
    }

    pub fn of(code: u8) -> Option<Rest> {
        [Rest::All, Rest::Cut, Rest::Late].into_iter().find(|rest| rest.code() == code)
    }

    /// The same, of words that were cut besides.
    pub fn cut_if(self, cut: bool) -> Rest {
        if cut && self == Rest::All { Rest::Cut } else { self }
    }
}

/// Words being gathered, in one line, within the limits above.
pub struct Words<'a> {
    text: String,
    spaced: bool,
    rest: Rest,
    /// No other piece is taken.
    full: bool,
    until: Instant,
    cancel: &'a AtomicBool,
}

impl<'a> Words<'a> {
    pub fn new(cancel: &'a AtomicBool) -> Words<'a> {
        Words { text: String::new(), spaced: false, rest: Rest::All, full: false, until: Instant::now() + READ_TIMEOUT, cancel }
    }

    /// Adds a piece, apart from the one before it. False once there is no
    /// room or no time for another.
    pub fn add(&mut self, piece: &str) -> bool {
        if self.full {
            return false;
        }
        if self.cancel.load(Ordering::Relaxed) || Instant::now() > self.until {
            (self.rest, self.full) = (Rest::Late, true);
            return false;
        }
        // A PDF may hold Arabic letters in the forms they are drawn in, and
        // two Latin letters as one: both are searched as they are typed.
        for c in piece.nfkc() {
            if c.is_whitespace() {
                self.spaced = true;
            } else if !c.is_control() {
                let space = self.spaced && !self.text.is_empty();
                if self.text.len() + c.len_utf8() + usize::from(space) > READ_LIMIT {
                    (self.rest, self.full) = (Rest::Cut, true);
                    return false;
                }
                if space {
                    self.text.push(' ');
                }
                self.spaced = false;
                self.text.push(c);
            }
        }
        self.spaced = true;
        true
    }

    /// Part of the file could not be read. What comes after it still is.
    pub fn missed(&mut self) {
        self.rest = self.rest.cut_if(true);
    }

    /// The words, and what they lack.
    pub fn done(self) -> (String, Rest) {
        (self.text, self.rest)
    }
}

/// The words of a file, and what they lack. Waits its turn:
/// [`Refusal::Busy`] while a file is being shown or printed, and
/// [`Refusal::Cancelled`] once one is opened meanwhile, so that the reader
/// never waits for the search. `cancelled` is asked all along, and ends the
/// engine process. Call it off the UI thread.
pub fn read_words(
    kind: Kind,
    name: &str,
    bytes: Vec<u8>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(String, Rest), Refusal> {
    if engines_room().busy() {
        return Err(Refusal::Busy);
    }
    let closed = Arc::new(AtomicBool::new(false));
    let options = child::Options { background: true, ..child::Options::new(closed) };
    read_words_in(options, kind, name, bytes, &|| cancelled() || engines_room().busy())
}

/// As [`read_words`], in a process started with `options`. One that ended
/// before it answered counts as [`Refusal::TooSlow`] and not as a damaged
/// file: the end of the session may have ended it, so the file is worth
/// another try.
pub fn read_words_in(
    options: child::Options,
    kind: Kind,
    name: &str,
    bytes: Vec<u8>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(String, Rest), Refusal> {
    let (closed, died) = (options.closed.clone(), options.died.clone());
    match read_words_with(child::opener(options), closed, kind, name, bytes, cancelled) {
        Err(Refusal::Unreadable) if died.load(Ordering::Relaxed) => Err(Refusal::TooSlow),
        read => read,
    }
}

/// As [`read_words`], with the engine given. `closed` ends it.
/// [`Refusal::Cancelled`] is said only when `cancelled` was: an engine that
/// stops without being told to has not done its work, and is
/// [`Refusal::TooSlow`].
pub fn read_words_with(
    opener: Opener,
    closed: Arc<AtomicBool>,
    kind: Kind,
    name: &str,
    bytes: Vec<u8>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(String, Rest), Refusal> {
    let (name, stop) = (name.to_owned(), closed.clone());
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("viewer-words".into())
        .stack_size(8 << 20)
        .spawn(move || {
            let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let engine: Box<dyn Engine> = opener(kind, &name, bytes)?;
                let partial = engine.facts().partial;
                let (text, rest) = engine.words(&stop)?;
                Ok((text, rest.cut_if(partial)))
            }));
            let _ = tx.send(read.unwrap_or(Err(Refusal::Unreadable)));
        })
        .map_err(|_| Refusal::Busy)?;
    let until = Instant::now() + OPEN_TIMEOUT + READ_TIMEOUT + child::GRACE * 2;
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
            Ok(Err(Refusal::Cancelled)) => return Err(Refusal::TooSlow),
            Ok(read) => return read,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(Refusal::Unreadable),
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
        let refusal = if cancelled() {
            Refusal::Cancelled
        } else if Instant::now() > until {
            Refusal::TooSlow
        } else {
            continue;
        };
        closed.store(true, Ordering::Relaxed);
        return Err(refusal);
    }
}
