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

/// Words being gathered, in one line, within the limits above.
pub struct Words<'a> {
    text: String,
    spaced: bool,
    more: bool,
    until: Instant,
    cancel: &'a AtomicBool,
}

impl<'a> Words<'a> {
    pub fn new(cancel: &'a AtomicBool) -> Words<'a> {
        Words { text: String::new(), spaced: false, more: false, until: Instant::now() + READ_TIMEOUT, cancel }
    }

    /// Adds a piece, apart from the one before it. False once there is no
    /// room or no time for another.
    pub fn add(&mut self, piece: &str) -> bool {
        if self.more || self.cancel.load(Ordering::Relaxed) || Instant::now() > self.until {
            self.more = true;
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
                    self.more = true;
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

    /// Part of the file could not be read.
    pub fn missed(&mut self) {
        self.more = true;
    }

    /// The words, and whether the file has more.
    pub fn done(self) -> (String, bool) {
        (self.text, self.more)
    }
}

/// The words of a file, and whether it has more than these. Waits its turn:
/// [`Refusal::Busy`] while a file is being shown or printed, and
/// [`Refusal::Cancelled`] once one is opened meanwhile, so that the reader
/// never waits for the search. `cancelled` is asked all along, and ends the
/// engine process. Call it off the UI thread.
pub fn read_words(
    kind: Kind,
    name: &str,
    bytes: Vec<u8>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(String, bool), Refusal> {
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
) -> Result<(String, bool), Refusal> {
    let (closed, died) = (options.closed.clone(), options.died.clone());
    match read_words_with(child::opener(options), closed, kind, name, bytes, cancelled) {
        Err(Refusal::Unreadable) if died.load(Ordering::Relaxed) => Err(Refusal::TooSlow),
        read => read,
    }
}

/// As [`read_words`], with the engine given. `closed` ends it.
pub fn read_words_with(
    opener: Opener,
    closed: Arc<AtomicBool>,
    kind: Kind,
    name: &str,
    bytes: Vec<u8>,
    cancelled: &dyn Fn() -> bool,
) -> Result<(String, bool), Refusal> {
    let (name, stop) = (name.to_owned(), closed.clone());
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("viewer-words".into())
        .stack_size(8 << 20)
        .spawn(move || {
            let read = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let engine: Box<dyn Engine> = opener(kind, &name, bytes)?;
                let partial = engine.facts().partial;
                let (text, more) = engine.words(&stop)?;
                Ok((text, more || partial))
            }));
            let _ = tx.send(read.unwrap_or(Err(Refusal::Unreadable)));
        })
        .map_err(|_| Refusal::Busy)?;
    let until = Instant::now() + OPEN_TIMEOUT + READ_TIMEOUT + child::GRACE * 2;
    loop {
        match rx.recv_timeout(Duration::from_millis(100)) {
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
