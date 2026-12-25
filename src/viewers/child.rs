//! Every file is read and drawn in a process of its own: Bareed started a
//! second time as `--viewer`, with nothing but two pipes of its own. The
//! file's bytes go down one pipe; pictures and a few facts come back up the
//! other. Before it reads a byte, that process is shut in: no network, no
//! other program, none of Bareed's settings or open files, and no file but
//! the fonts installed on the computer. A
//! file that hangs or crashes its engine takes that process with it, never
//! Bareed: the process is killed when it runs out of time, when it stops
//! answering, and when the reader closes the file, and the next file opened
//! starts a fresh one.
//!
//! What comes back is treated as coming from the file itself. Every size,
//! count and number is checked before the reading pane sees it.
use super::{
    Engine, Facts, Frame, Kind, Mark, Opener, Refusal, Spot, Target, View, DRAW_TIMEOUT, FIND_LIMIT, MAX_BYTES,
    MAX_PIXELS, OPEN_TIMEOUT, TEXT_LIMIT, TEXT_TIMEOUT,
};
use super::reading::{Rest, READ_LIMIT, READ_TIMEOUT};
use std::cell::RefCell;
use std::io::{Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
#[cfg(unix)]
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// What the engine process writes first. Anything before it is skipped.
const HELLO: &[u8; 8] = b"\0BRDVW2\n";
/// What it writes instead, before it ends, when the system would not shut
/// it in. It has been given no file by then, and is given none.
const OPEN_DOOR: &[u8; 8] = b"\0BRDNO2\n";
/// The longest message either side reads: a file or a picture, and a little.
/// (A picture's bytes, four for each of [`MAX_PIXELS`], are fewer than a file's.)
const MAX_MESSAGE: usize = MAX_BYTES as usize + (1 << 20);
/// How long past its deadline a draw told to stop may take before the
/// engine process is killed.
pub const GRACE: Duration = Duration::from_secs(4);
/// The most memory one engine process may use, where the system can hold it
/// to that.
pub const CHILD_MEMORY: u64 = 2 << 30;
/// The most pages of one file that are shown; the reader is told the rest
/// are left out. And the most a file is believed to have at all.
const MAX_PAGES: usize = 2_000;
const MOST_PAGES: usize = 1_000_000;
/// The most names and boxes believed.
const MAX_TABS: usize = 10_000;
const MAX_MARKS: usize = 100_000;
/// Set for the engine process the tests start.
pub const MODE: &str = "BAREED_VIEWER_MODE";
/// Tells the engine process which two pipes are its own.
pub const PIPES: &str = "BAREED_VIEWER_PIPES";

const OPEN: u8 = 1;
const DRAW: u8 = 2;
const HIT: u8 = 3;
const SELECT: u8 = 4;
const FIND: u8 = 5;
const CANCEL: u8 = 6;
const WORDS: u8 = 7;

/// A message being written: four bytes of length, one of kind, the rest.
struct Out(Vec<u8>);

impl Out {
    fn new(kind: u8) -> Out {
        Out(vec![0, 0, 0, 0, kind])
    }
    fn u8(&mut self, v: u8) {
        self.0.push(v);
    }
    fn flag(&mut self, v: bool) {
        self.0.push(v as u8);
    }
    fn u32(&mut self, v: u32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn u64(&mut self, v: u64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f32(&mut self, v: f32) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn f64(&mut self, v: f64) {
        self.0.extend_from_slice(&v.to_le_bytes());
    }
    fn bytes(&mut self, v: &[u8]) {
        self.u32(v.len().min(u32::MAX as usize) as u32);
        self.0.extend_from_slice(v);
    }
    /// The message as it goes down the pipe, its length filled in.
    fn finished(mut self) -> Vec<u8> {
        let length = (self.0.len() - 4) as u32;
        self.0[..4].copy_from_slice(&length.to_le_bytes());
        self.0
    }
    fn send(self, to: &mut dyn Write) -> std::io::Result<()> {
        to.write_all(&self.finished())?;
        to.flush()
    }
}

/// A message being read. Every read is checked against what is left.
struct In<'a>(&'a [u8]);

impl<'a> In<'a> {
    fn take(&mut self, n: usize) -> Option<&'a [u8]> {
        if n > self.0.len() {
            return None;
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Some(head)
    }
    fn u8(&mut self) -> Option<u8> {
        self.take(1).map(|b| b[0])
    }
    fn flag(&mut self) -> Option<bool> {
        self.u8().map(|b| b != 0)
    }
    fn u32(&mut self) -> Option<u32> {
        self.take(4).map(|b| u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }
    fn u64(&mut self) -> Option<u64> {
        let b = self.take(8)?;
        Some(u64::from_le_bytes([b[0], b[1], b[2], b[3], b[4], b[5], b[6], b[7]]))
    }
    fn size(&mut self) -> Option<usize> {
        usize::try_from(self.u64()?).ok()
    }
    fn f32(&mut self) -> Option<f32> {
        self.u32().map(f32::from_bits)
    }
    fn f64(&mut self) -> Option<f64> {
        self.u64().map(f64::from_bits)
    }
    fn bytes(&mut self) -> Option<&'a [u8]> {
        let n = self.u32()? as usize;
        self.take(n)
    }
    fn text(&mut self) -> Option<&'a str> {
        std::str::from_utf8(self.bytes()?).ok()
    }
}

/// One whole message, without its length. `None` at the end of the pipe or
/// for a length nobody should send.
fn read_message(from: &mut dyn Read) -> Option<Vec<u8>> {
    let mut length = [0u8; 4];
    from.read_exact(&mut length).ok()?;
    let length = u32::from_le_bytes(length) as usize;
    if length == 0 || length > MAX_MESSAGE {
        return None;
    }
    let mut message = vec![0u8; length];
    from.read_exact(&mut message).ok()?;
    Some(message)
}

fn kind_code(kind: Kind) -> u8 {
    match kind {
        Kind::Document => 0,
        Kind::Sheet => 1,
        Kind::Slides => 2,
        Kind::Pdf => 3,
        Kind::Drawing => 4,
        Kind::Picture => 5,
        Kind::Text => 6,
    }
}

fn kind_of(code: u8) -> Option<Kind> {
    Some(match code {
        0 => Kind::Document,
        1 => Kind::Sheet,
        2 => Kind::Slides,
        3 => Kind::Pdf,
        4 => Kind::Drawing,
        5 => Kind::Picture,
        6 => Kind::Text,
        _ => return None,
    })
}

fn put_refusal(out: &mut Out, refusal: Refusal) {
    let (code, limit) = match refusal {
        Refusal::NotViewable => (0, 0),
        Refusal::TooLarge(limit) => (1, limit),
        Refusal::Mismatch => (2, 0),
        Refusal::Unreadable => (3, 0),
        Refusal::Protected => (4, 0),
        Refusal::TooSlow => (5, 0),
        Refusal::Cancelled => (6, 0),
        Refusal::Busy => (7, 0),
        Refusal::Unsealed => (8, 0),
        Refusal::TooMuch => (9, 0),
    };
    out.u8(code);
    out.u64(limit);
}

fn get_refusal(input: &mut In) -> Option<Refusal> {
    let (code, limit) = (input.u8()?, input.u64()?);
    Some(match code {
        0 => Refusal::NotViewable,
        1 => Refusal::TooLarge(limit),
        2 => Refusal::Mismatch,
        4 => Refusal::Protected,
        5 => Refusal::TooSlow,
        6 => Refusal::Cancelled,
        9 => Refusal::TooMuch,
        // An engine process has no say in how many files are open, and one
        // that was not shut in opens none.
        _ => Refusal::Unreadable,
    })
}

fn put_view(out: &mut Out, view: &View) {
    out.u64(view.page as u64);
    out.f32(view.width);
    out.f32(view.height);
    out.f32(view.scale);
    out.f32(view.zoom);
    out.f64(view.scroll_x);
    out.f64(view.scroll_y);
    out.flag(view.dark);
    out.u64(view.serial);
}

fn get_view(input: &mut In) -> Option<View> {
    Some(View {
        page: input.size()?,
        width: input.f32()?,
        height: input.f32()?,
        scale: input.f32()?,
        zoom: input.f32()?,
        scroll_x: input.f64()?,
        scroll_y: input.f64()?,
        dark: input.flag()?,
        serial: input.u64()?,
    })
}

fn put_spot(out: &mut Out, spot: Spot) {
    out.u64(spot.page as u64);
    out.f32(spot.x);
    out.f32(spot.y);
}

fn get_spot(input: &mut In) -> Option<Spot> {
    Some(Spot { page: input.size()?, x: input.f32()?, y: input.f32()? })
}

fn put_facts(out: &mut Out, facts: &Facts) {
    let pages = facts.pages.min(MAX_PAGES);
    out.u64(pages as u64);
    out.flag(facts.grid);
    out.flag(facts.partial || facts.pages > MAX_PAGES);
    out.flag(facts.text);
    out.u32(facts.tabs.len().min(MAX_TABS) as u32);
    for tab in facts.tabs.iter().take(MAX_TABS) {
        out.bytes(tab.as_bytes());
    }
    out.u32(facts.sizes.len().min(pages) as u32);
    for (w, h) in facts.sizes.iter().take(pages) {
        out.f32(*w);
        out.f32(*h);
    }
}

/// At most `limit` bytes of a string, cut between characters.
fn clipped(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

fn get_facts(input: &mut In) -> Option<Facts> {
    let said = input.size()?;
    if said > MOST_PAGES {
        return None;
    }
    // More pages than are shown: the first of them, and the reader is told.
    let pages = said.min(MAX_PAGES);
    let (grid, partial, text) = (input.flag()?, input.flag()?, input.flag()?);
    let partial = partial || said > MAX_PAGES;
    let count = input.u32()? as usize;
    if count > MAX_TABS {
        return None;
    }
    let mut tabs = Vec::with_capacity(count);
    for _ in 0..count {
        tabs.push(clipped(input.text()?, 1024).to_owned());
    }
    let count = input.u32()? as usize;
    // Pages read one under another: a size for every page, or none.
    if count != 0 && count != said {
        return None;
    }
    let mut sizes = Vec::with_capacity(count.min(pages));
    for page in 0..count {
        let size = (input.f32()?, input.f32()?);
        if page < pages {
            sizes.push(size);
        }
    }
    Some(Facts { pages, tabs, grid, partial, sizes, text })
}

fn put_frame(out: &mut Out, frame: &Frame) {
    out.u64(frame.page as u64);
    out.u32(frame.width);
    out.u32(frame.height);
    out.f32(frame.logical_width);
    out.f32(frame.logical_height);
    out.flag(frame.partial);
    out.f64(frame.scroll_x);
    out.f64(frame.scroll_y);
    out.u64(frame.serial);
    out.bytes(&frame.rgba);
}

/// A picture, if it is what it says: as many bytes as its size needs, no
/// more pixels than Bareed ever asks for, and numbers that are numbers.
fn get_frame(input: &mut In) -> Option<Frame> {
    let page = input.size()?;
    let (width, height) = (input.u32()?, input.u32()?);
    let (logical_width, logical_height) = (input.f32()?, input.f32()?);
    let partial = input.flag()?;
    let (scroll_x, scroll_y) = (input.f64()?, input.f64()?);
    let serial = input.u64()?;
    let rgba = input.bytes()?;
    let pixels = width as u64 * height as u64;
    let sane = |v: f32| v.is_finite() && (0.0..=1.0e7).contains(&v);
    if pixels == 0
        || pixels > MAX_PIXELS
        || rgba.len() as u64 != pixels * 4
        || !sane(logical_width)
        || !sane(logical_height)
        || !scroll_x.is_finite()
        || !scroll_y.is_finite()
    {
        return None;
    }
    Some(Frame {
        page,
        width,
        height,
        rgba: rgba.to_vec(),
        logical_width,
        logical_height,
        partial,
        scroll_x,
        scroll_y,
        serial,
    })
}

fn put_marks(out: &mut Out, marks: &[Mark]) {
    out.u32(marks.len().min(MAX_MARKS) as u32);
    for mark in marks.iter().take(MAX_MARKS) {
        out.u64(mark.page as u64);
        out.f32(mark.x);
        out.f32(mark.y);
        out.f32(mark.w);
        out.f32(mark.h);
    }
}

/// Boxes on pages. One that is not made of numbers is left out.
fn get_marks(input: &mut In) -> Option<Vec<Mark>> {
    let count = input.u32()? as usize;
    if count > MAX_MARKS {
        return None;
    }
    let mut marks = Vec::with_capacity(count.min(1024));
    for _ in 0..count {
        let mark = Mark { page: input.size()?, x: input.f32()?, y: input.f32()?, w: input.f32()?, h: input.f32()? };
        if [mark.x, mark.y, mark.w, mark.h].iter().all(|v| v.is_finite()) {
            marks.push(mark);
        }
    }
    Some(marks)
}

/// The engine process: reads what Bareed asks down `from`, answers up `to`.
/// Returns when `from` ends. The engine works on a thread of its own with
/// the room it needs, so that this one is always free to hear "stop".
pub fn serve(mut from: impl Read, to: impl Write + Send + 'static, opener: Opener) {
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let (tx, rx) = mpsc::channel::<Vec<u8>>();
    let worker = std::thread::Builder::new()
        .name("viewer-engine".into())
        .stack_size(8 << 20)
        .spawn(move || work(rx, to, opener, &stop));
    if worker.is_err() {
        return;
    }
    while let Some(message) = read_message(&mut from) {
        if message[0] == CANCEL {
            cancel.store(true, Ordering::Relaxed);
            continue;
        }
        // Bareed asks one thing at a time, so nothing is being worked on now.
        cancel.store(false, Ordering::Relaxed);
        if tx.send(message).is_err() {
            return;
        }
    }
}

fn work(rx: mpsc::Receiver<Vec<u8>>, mut to: impl Write, opener: Opener, cancel: &AtomicBool) {
    if to.write_all(HELLO).and_then(|_| to.flush()).is_err() {
        return;
    }
    let mut opener = Some(opener);
    let mut engine: Option<Box<dyn Engine>> = None;
    for message in rx {
        let Some(answer) = answer(&message, &mut opener, &mut engine, cancel) else { return };
        if answer.send(&mut to).is_err() {
            return;
        }
    }
}

/// The answer to one request. `None` for a request that makes no sense.
fn answer(
    message: &[u8],
    opener: &mut Option<Opener>,
    engine: &mut Option<Box<dyn Engine>>,
    cancel: &AtomicBool,
) -> Option<Out> {
    let mut input = In(&message[1..]);
    let mut out = Out::new(message[0]);
    match message[0] {
        OPEN => {
            let kind = kind_of(input.u8()?)?;
            let name = input.text()?.to_owned();
            let bytes = input.bytes()?.to_vec();
            let opener = opener.take()?;
            let opened = catch_unwind(AssertUnwindSafe(|| {
                let engine = opener(kind, &name, bytes)?;
                let facts = engine.facts();
                Ok::<_, Refusal>((engine, facts))
            }))
            .unwrap_or(Err(Refusal::Unreadable));
            match opened {
                Ok((opened, facts)) => {
                    *engine = Some(opened);
                    out.flag(true);
                    put_facts(&mut out, &facts);
                }
                Err(refusal) => {
                    out.flag(false);
                    put_refusal(&mut out, refusal);
                }
            }
        }
        DRAW => {
            let view = get_view(&mut input)?;
            let engine = engine.as_mut()?;
            let drawn =
                catch_unwind(AssertUnwindSafe(|| engine.draw(&view, cancel))).unwrap_or(Err(Refusal::Unreadable));
            match drawn {
                Ok(frame) => {
                    out.flag(true);
                    put_frame(&mut out, &frame);
                }
                Err(refusal) => {
                    out.flag(false);
                    put_refusal(&mut out, refusal);
                }
            }
        }
        HIT => {
            let (page, x, y) = (input.size()?, input.f32()?, input.f32()?);
            let engine = engine.as_ref()?;
            match catch_unwind(AssertUnwindSafe(|| engine.link(page, x, y))).unwrap_or(None) {
                None => out.u8(0),
                Some(Target::Url(url)) => {
                    out.u8(1);
                    out.bytes(clipped(&url, 4096).as_bytes());
                }
                Some(Target::Page(page)) => {
                    out.u8(2);
                    out.u64(page as u64);
                }
            }
        }
        SELECT => {
            let (from, to) = (get_spot(&mut input)?, get_spot(&mut input)?);
            let engine = engine.as_ref()?;
            let (marks, text) =
                catch_unwind(AssertUnwindSafe(|| engine.select(from, to, cancel))).unwrap_or_default();
            put_marks(&mut out, &marks);
            out.bytes(clipped(&text, TEXT_LIMIT).as_bytes());
        }
        FIND => {
            let query = input.text()?.to_owned();
            let engine = engine.as_ref()?;
            let (hits, more) = catch_unwind(AssertUnwindSafe(|| engine.find(&query, cancel))).unwrap_or_default();
            out.flag(more || hits.len() > FIND_LIMIT);
            out.u32(hits.len().min(FIND_LIMIT) as u32);
            for hit in hits.iter().take(FIND_LIMIT) {
                put_marks(&mut out, hit);
            }
        }
        WORDS => {
            let engine = engine.as_ref()?;
            match catch_unwind(AssertUnwindSafe(|| engine.words(cancel))).unwrap_or(Err(Refusal::Unreadable)) {
                Ok((text, rest)) => {
                    out.flag(true);
                    out.u8(rest.cut_if(text.len() > READ_LIMIT).code());
                    out.bytes(clipped(&text, READ_LIMIT).as_bytes());
                }
                Err(refusal) => {
                    out.flag(false);
                    put_refusal(&mut out, refusal);
                }
            }
        }
        _ => return None,
    }
    Some(out)
}

/// The engine process's whole life: shut itself in, serve Bareed over the
/// two pipes it was started with, and end when Bareed closes them or goes
/// away. It is shut in before it reads a byte of any file.
pub fn run(opener: Opener) -> ! {
    quiet();
    let Some((from, to)) = ends() else { std::process::exit(2) };
    if told("unlocked") || !(told("loose") || shut_in()) {
        let mut to = to;
        let _ = to.write_all(OPEN_DOOR);
        std::process::exit(3)
    }
    watch_memory();
    serve(from, to, opener);
    std::process::exit(0)
}

/// True in an engine process that a test started in this mode. Never
/// outside the tests.
fn told(mode: &str) -> bool {
    cfg!(test) && std::env::var_os(MODE).is_some_and(|told| told.to_string_lossy().split('-').any(|word| word == mode))
}

/// The two pipes Bareed made for this process, named in [`PIPES`]. No other
/// file Bareed had open comes along: see `spawn`.
fn ends() -> Option<(std::io::PipeReader, std::io::PipeWriter)> {
    let named = std::env::var(PIPES).ok()?;
    let (from, to) = named.split_once(',')?;
    let (from, to) = (from.parse::<usize>().ok()?, to.parse::<usize>().ok()?);
    #[cfg(unix)]
    {
        use std::os::fd::{FromRawFd, OwnedFd};
        let (from, to) = (libc::c_int::try_from(from).ok()?, libc::c_int::try_from(to).ok()?);
        if from < 3 || to < 3 || from == to {
            return None;
        }
        unsafe {
            if libc::fcntl(from, libc::F_GETFD) == -1 || libc::fcntl(to, libc::F_GETFD) == -1 {
                return None;
            }
            Some((OwnedFd::from_raw_fd(from).into(), OwnedFd::from_raw_fd(to).into()))
        }
    }
    #[cfg(windows)]
    {
        use std::os::windows::io::{FromRawHandle, OwnedHandle};
        if from == 0 || to == 0 || from == to {
            return None;
        }
        // Only these and the empty device were handed down: see `jail::start`.
        unsafe {
            Some((
                OwnedHandle::from_raw_handle(from as *mut std::ffi::c_void).into(),
                OwnedHandle::from_raw_handle(to as *mut std::ffi::c_void).into(),
            ))
        }
    }
}

/// A crash in the engine process shows no window of its own: Bareed says
/// the file could not be shown.
fn quiet() {
    #[cfg(windows)]
    {
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn SetErrorMode(mode: u32) -> u32;
            fn WerSetFlags(flags: u32) -> i32;
        }
        // No box for a critical error, a fault or a missing file; and no
        // "stopped working" window when the process ends itself at once.
        unsafe {
            SetErrorMode(0x0001 | 0x0002 | 0x8000);
            WerSetFlags(0x20);
        }
    }
}

/// On a Mac nothing holds a process to an amount of memory from outside,
/// so the engine process watches itself and ends past [`CHILD_MEMORY`].
fn watch_memory() {
    #[cfg(target_os = "macos")]
    {
        let _ = std::thread::Builder::new().name("viewer-memory".into()).spawn(|| loop {
            let mut used: libc::rusage = unsafe { std::mem::zeroed() };
            // The most memory it has held at once, in bytes.
            if unsafe { libc::getrusage(libc::RUSAGE_SELF, &mut used) } == 0 && used.ru_maxrss as u64 > CHILD_MEMORY {
                unsafe { libc::_exit(9) }
            }
            std::thread::sleep(Duration::from_millis(100));
        });
    }
}

/// The folders of fonts installed on this computer: the one thing an
/// engine reads besides the file (text in an SVG drawing is set in them).
#[cfg(unix)]
fn font_folders() -> Vec<std::path::PathBuf> {
    let mut folders: Vec<std::path::PathBuf> = Vec::new();
    #[cfg(target_os = "macos")]
    let (shared, own): (&[&str], &[&str]) = (
        &["/System/Library/Fonts", "/System/Library/AssetsV2", "/Library/Fonts", "/Network/Library/Fonts"],
        &["Library/Fonts"],
    );
    #[cfg(not(target_os = "macos"))]
    let (shared, own): (&[&str], &[&str]) = (
        &["/usr/share/fonts", "/usr/local/share/fonts", "/etc/fonts", "/usr/share/fontconfig"],
        &[".fonts", ".local/share/fonts", ".config/fontconfig"],
    );
    folders.extend(shared.iter().map(std::path::PathBuf::from));
    if let Some(home) = std::env::var_os("HOME").filter(|home| !home.is_empty()) {
        folders.extend(own.iter().map(|folder| std::path::Path::new(&home).join(folder)));
    }
    folders
}

/// The calls for memory, locks and messages that programs share (System V),
/// by their numbers in <sys/syscall.h>. The profile's rules for them refuse
/// only what another program made; making a new one, which outlives the
/// process, is refused by number.
#[cfg(target_os = "macos")]
pub(crate) const SHARED_CALLS: &[(&str, u32)] = &[
    ("semsys", 251),
    ("msgsys", 252),
    ("shmsys", 253),
    ("semctl", 254),
    ("semget", 255),
    ("semop", 256),
    ("msgctl", 258),
    ("msgget", 259),
    ("msgsnd", 260),
    ("msgrcv", 261),
    ("shmat", 262),
    ("shmctl", 263),
    ("shmdt", 264),
    ("shmget", 265),
];

/// Shuts this process in, for good: no network, no other program, and no
/// file but the installed fonts, read only. The two pipes stay. False if
/// the system would not do it; the process then ends without reading
/// anything.
#[cfg(target_os = "macos")]
fn shut_in() -> bool {
    use std::ffi::{c_char, c_int, CString};
    unsafe extern "C" {
        fn sandbox_init(profile: *const c_char, flags: u64, error: *mut *mut c_char) -> c_int;
    }
    let mut rules = String::from(
        // Nothing of another process: not its details, nor what it was
        // started with, nor memory, locks or messages it shares, which the
        // default alone does not refuse. Of the system's own answers only
        // the hardware's and the system's version, by name: one asked for
        // by number has no name, and is refused.
        "(version 1)\n(deny default)\n(allow signal (target self))\n\
         (deny process-info*)\n(allow process-info* (target self))\n\
         (deny ipc-sysv-shm ipc-sysv-sem ipc-sysv-msg ipc-posix-sem ipc-posix-shm*)\n\
         (deny sysctl*)\n\
         (allow sysctl-read (sysctl-name-prefix \"hw.\") (sysctl-name \"kern.ostype\") (sysctl-name \"kern.osrelease\") \
         (sysctl-name \"kern.osversion\") (sysctl-name \"kern.osproductversion\") (sysctl-name \"kern.version\"))\n",
    );
    let numbers: Vec<String> = SHARED_CALLS.iter().map(|(_, number)| number.to_string()).collect();
    // Older Macs' profiles have no rules by number, and one they do not know
    // would refuse the whole profile, and with it every preview: there the
    // rules by name above stand alone.
    rules.push_str(&format!("(if (and (defined? 'syscall-unix) (defined? 'syscall-number)) (deny syscall-unix (syscall-number {})))\n", numbers.join(" ")));
    for folder in font_folders() {
        // A name that would end the rule early is left out.
        if let Some(folder) = folder.to_str().filter(|name| !name.contains(['"', '\\', '\n'])) {
            rules.push_str(&format!("(allow file-read* (subpath \"{folder}\"))\n"));
        }
    }
    let Ok(rules) = CString::new(rules) else { return false };
    let mut error = std::ptr::null_mut();
    unsafe { sandbox_init(rules.as_ptr(), 0, &mut error) == 0 }
}

#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
fn shut_in() -> bool {
    unsafe {
        if libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong) != 0 {
            return false;
        }
        // Files first, by folder, where the system can; where it cannot,
        // no file at all is opened.
        let fenced = !told("unfenced") && fence_files();
        if !fenced {
            wall_in();
        }
        // No core dump, also where the system hands one to a program of its
        // own, for which the limit set in `spawn` says nothing. Nobody looks
        // into this process through /proc either. After the walls, which are
        // put up through a namespace; the filter lets no one undo it. A test
        // leaves this out, to see that the walls of another hold without it.
        if !told("dumpable") {
            libc::prctl(libc::PR_SET_DUMPABLE, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong, 0 as libc::c_ulong);
        }
        filter_calls(!fenced)
    }
}

/// Where there is no Landlock, no file is opened (see `filter_calls`), but a
/// path still leads somewhere: a look at /proc says which processes run.
/// Where the system lets it, the process is made the only one in a user
/// namespace of its own, and its empty folder becomes its whole disk, so
/// that every path leads into it. True if it was.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
fn wall_in() -> bool {
    unsafe { libc::unshare(libc::CLONE_NEWUSER) == 0 && libc::chroot(c".".as_ptr()) == 0 && libc::chdir(c"/".as_ptr()) == 0 }
}

/// Landlock: every way of reaching a file is refused, but reading the
/// font folders. False where the system has no Landlock.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
unsafe fn fence_files() -> bool {
    use std::os::unix::ffi::OsStrExt;
    const CREATE_RULESET: libc::c_long = 444;
    const ADD_RULE: libc::c_long = 445;
    const RESTRICT_SELF: libc::c_long = 446;
    #[repr(C)]
    struct Ruleset {
        handled_access_fs: u64,
        handled_access_net: u64,
        scoped: u64,
    }
    #[repr(C, packed)]
    struct Beneath {
        allowed_access: u64,
        parent_fd: i32,
    }
    unsafe {
        // Which rights this system knows: asked for by passing no rules.
        let version = libc::syscall(CREATE_RULESET, std::ptr::null::<Ruleset>(), 0usize, 1u32);
        if version < 1 {
            return false;
        }
        // Run, write, read, list, remove and make of every kind; and where
        // known: move between folders, cut short, and speak to a device.
        let mut handled: u64 = 0x1fff;
        for (since, right) in [(2, 1u64 << 13), (3, 1 << 14), (5, 1 << 15)] {
            if version >= since {
                handled |= right;
            }
        }
        // From version 6: no signal to a process outside this one, and no
        // socket that has a name but no file. Older systems are told only
        // of what they know; the call filter refuses the signals there.
        let (scoped, known) = if version >= 6 { (0b11, size_of::<Ruleset>()) } else { (0, size_of::<u64>()) };
        let rules = Ruleset { handled_access_fs: handled, handled_access_net: 0, scoped };
        let set = libc::syscall(CREATE_RULESET, &raw const rules, known, 0u32);
        if set < 0 {
            return false;
        }
        let set = set as libc::c_int;
        for folder in font_folders() {
            let Ok(name) = std::ffi::CString::new(folder.as_os_str().as_bytes()) else { continue };
            let at = libc::open(name.as_ptr(), libc::O_PATH | libc::O_CLOEXEC);
            if at < 0 {
                continue;
            }
            // Read a file, list a folder.
            let rule = Beneath { allowed_access: (1 << 2) | (1 << 3), parent_fd: at };
            libc::syscall(ADD_RULE, set, 1u32, &raw const rule, 0u32);
            libc::close(at);
        }
        let done = libc::syscall(RESTRICT_SELF, set, 0u32) == 0;
        libc::close(set);
        done
    }
}

/// Seccomp: a list of the calls an engine needs, and no other is let
/// through. One that is not on it gets the answer of a system that does not
/// have it, so a library that can do without does, and a call a newer
/// system adds is refused from the start. With `no_files`, opening a file
/// is refused too.
///
/// Where a call can do more than an engine needs, what it is asked is
/// looked at as well: see each below. No call that makes a socket of any
/// kind is on the list.
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
unsafe fn filter_calls(no_files: bool) -> bool {
    use libc::sock_filter;
    const ALLOW: u32 = 0x7fff_0000;
    const REFUSE: u32 = 0x0005_0000 | libc::EACCES as u32;
    const ABSENT: u32 = 0x0005_0000 | libc::ENOSYS as u32;
    const END: u32 = 0x8000_0000;
    #[cfg(target_arch = "x86_64")]
    const MACHINE: u32 = 0xC000_003E;
    #[cfg(target_arch = "aarch64")]
    const MACHINE: u32 = 0xC000_00B7;
    fn load(at: u32) -> sock_filter {
        sock_filter { code: 0x20, jt: 0, jf: 0, k: at }
    }
    /// The low and the high half of what a call is asked, counted from 0.
    fn low(argument: u32) -> sock_filter {
        load(16 + 8 * argument)
    }
    fn high(argument: u32) -> sock_filter {
        load(20 + 8 * argument)
    }
    fn give(what: u32) -> sock_filter {
        sock_filter { code: 0x06, jt: 0, jf: 0, k: what }
    }
    fn same(k: u32, jt: u8, jf: u8) -> sock_filter {
        sock_filter { code: 0x15, jt, jf, k }
    }
    fn has(k: u32, jt: u8, jf: u8) -> sock_filter {
        sock_filter { code: 0x45, jt, jf, k }
    }
    /// What is done for one call: every way through `then` ends in an answer.
    fn on(program: &mut Vec<sock_filter>, call: libc::c_long, then: &[sock_filter]) {
        program.push(same(call as u32, 0, then.len() as u8));
        program.extend_from_slice(then);
    }
    /// Let through when an argument is one of `values`.
    fn one_of(argument: u32, values: &[u32]) -> Vec<sock_filter> {
        let mut then = vec![low(argument)];
        for (at, value) in values.iter().enumerate() {
            then.push(same(*value, (values.len() - at) as u8, 0));
        }
        then.extend([give(REFUSE), give(ALLOW)]);
        then
    }
    /// Let through when an argument has none of `bits`.
    fn none_of(argument: u32, bits: u32) -> Vec<sock_filter> {
        vec![low(argument), has(bits, 0, 1), give(REFUSE), give(ALLOW)]
    }

    // A call made the way another kind of machine makes it is not looked
    // at: the process ends.
    let mut program = vec![load(4), same(MACHINE, 1, 0), give(END), load(0)];
    #[cfg(target_arch = "x86_64")]
    {
        // The 32-bit numbering of the same calls.
        program.push(sock_filter { code: 0x35, jt: 0, jf: 1, k: 0x4000_0000 });
        program.push(give(ABSENT));
    }
    for call in [
        // The two pipes, and files that were let open.
        libc::SYS_read,
        libc::SYS_write,
        libc::SYS_readv,
        libc::SYS_writev,
        libc::SYS_pread64,
        libc::SYS_lseek,
        libc::SYS_close,
        libc::SYS_dup,
        libc::SYS_fstat,
        libc::SYS_newfstatat,
        libc::SYS_statx,
        libc::SYS_fstatfs,
        libc::SYS_statfs,
        libc::SYS_getdents64,
        libc::SYS_getcwd,
        libc::SYS_faccessat,
        libc::SYS_fadvise64,
        libc::SYS_ppoll,
        // Memory of its own. mmap and mprotect are below.
        libc::SYS_munmap,
        libc::SYS_mremap,
        libc::SYS_madvise,
        libc::SYS_brk,
        libc::SYS_membarrier,
        // Threads of its own. clone is below.
        libc::SYS_futex,
        libc::SYS_set_robust_list,
        libc::SYS_rseq,
        libc::SYS_set_tid_address,
        libc::SYS_sched_yield,
        libc::SYS_sched_getaffinity,
        libc::SYS_getcpu,
        libc::SYS_exit,
        libc::SYS_exit_group,
        // Signals it gets. tgkill is below.
        libc::SYS_rt_sigaction,
        libc::SYS_rt_sigprocmask,
        libc::SYS_rt_sigreturn,
        libc::SYS_sigaltstack,
        libc::SYS_restart_syscall,
        // The time, chance, and who and where it is.
        libc::SYS_clock_gettime,
        libc::SYS_clock_getres,
        libc::SYS_clock_nanosleep,
        libc::SYS_nanosleep,
        libc::SYS_gettimeofday,
        libc::SYS_getrandom,
        libc::SYS_getpid,
        libc::SYS_gettid,
        libc::SYS_getuid,
        libc::SYS_geteuid,
        libc::SYS_getgid,
        libc::SYS_getegid,
        libc::SYS_getrusage,
        libc::SYS_sysinfo,
        libc::SYS_uname,
    ] {
        on(&mut program, call, &[give(ALLOW)]);
    }
    #[cfg(target_arch = "x86_64")]
    for call in [
        // The older names of some of the same.
        libc::SYS_stat,
        libc::SYS_lstat,
        libc::SYS_access,
        libc::SYS_getdents,
        libc::SYS_poll,
        libc::SYS_getrlimit,
        libc::SYS_time,
    ] {
        on(&mut program, call, &[give(ALLOW)]);
    }
    if !no_files {
        // To read only. Which files is Landlock's to say.
        let writes = (libc::O_WRONLY | libc::O_RDWR | libc::O_CREAT | libc::O_TRUNC) as u32;
        on(&mut program, libc::SYS_openat, &none_of(2, writes));
        #[cfg(target_arch = "x86_64")]
        on(&mut program, libc::SYS_open, &none_of(1, writes));
    }
    // Memory is for reading and writing: never for running what was put in it.
    let beyond = !(libc::PROT_READ | libc::PROT_WRITE) as u32;
    on(&mut program, libc::SYS_mprotect, &none_of(2, beyond));
    // And only memory the limit on this process counts. What is shared, or
    // grows downward, or is made of huge pages is not counted, so a shared
    // piece may only be a file, to read: that is how fonts are read.
    let uncounted = (libc::MAP_GROWSDOWN | libc::MAP_HUGETLB) as u32 | 0x0C;
    on(
        &mut program,
        libc::SYS_mmap,
        &[
            low(2),
            has(beyond, 7, 0),
            low(3),
            has(uncounted, 5, 0),
            has(libc::MAP_SHARED as u32, 0, 3),
            has(libc::MAP_ANONYMOUS as u32, 3, 0),
            low(2),
            has(libc::PROT_WRITE as u32, 1, 0),
            give(ALLOW),
            give(REFUSE),
        ],
    );
    // A thread of this process, and nothing else: no copy of it that would
    // outlive it. clone3 hides what it starts behind a pointer, so it is
    // not on the list, and the threads library uses clone instead.
    on(&mut program, libc::SYS_clone, &[low(0), has(libc::CLONE_THREAD as u32, 1, 0), give(REFUSE), give(ALLOW)]);
    // A signal only to this process itself, as a panic that aborts sends.
    on(&mut program, libc::SYS_tgkill, &one_of(0, &[unsafe { libc::getpid() } as u32]));
    // Its own limits, to read: no other process's, and none to set.
    on(
        &mut program,
        libc::SYS_prlimit64,
        &[low(0), same(0, 0, 5), low(2), same(0, 0, 3), high(2), same(0, 0, 1), give(ALLOW), give(REFUSE)],
    );
    // Nothing that has a pipe's news sent, as a signal, to another process,
    // and nothing that makes a pipe hold more.
    let handles = [libc::F_DUPFD, libc::F_GETFD, libc::F_SETFD, libc::F_GETFL, libc::F_DUPFD_CLOEXEC];
    on(&mut program, libc::SYS_fcntl, &one_of(1, &handles.map(|what| what as u32)));
    // FIOCLEX, to have a file closed in the programs this one starts, of
    // which there are none. Nothing is asked of any device.
    on(&mut program, libc::SYS_ioctl, &one_of(1, &[0x5451]));
    // A thread's name.
    on(&mut program, libc::SYS_prctl, &one_of(0, &[libc::PR_SET_NAME as u32]));
    program.push(give(ABSENT));
    let filter = libc::sock_fprog { len: program.len() as libc::c_ushort, filter: program.as_mut_ptr() };
    unsafe {
        // For every thread of the process at once; the older way covers the
        // threads started from here on, which is all of the engine's.
        libc::syscall(libc::SYS_seccomp, 1u32, 1u32, &raw const filter) == 0
            || libc::prctl(libc::PR_SET_SECCOMP, 2 as libc::c_ulong, &raw const filter) == 0
    }
}

/// On Windows the process is shut in from outside, when it is started: see
/// `jail::start`. Elsewhere Bareed's engines are not shipped.
#[cfg(not(any(target_os = "macos", all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))))]
fn shut_in() -> bool {
    true
}

/// How long the engine process may take over each thing asked of it. Past
/// that it is killed.
#[derive(Clone, Copy, Debug)]
pub struct Limits {
    pub open: Duration,
    pub draw: Duration,
    pub text: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        // A draw is told to stop at its own deadline by whoever asked for
        // it, and an engine that can stop does. This is the backstop for
        // one that cannot.
        Self { open: OPEN_TIMEOUT, draw: DRAW_TIMEOUT + GRACE, text: TEXT_TIMEOUT + GRACE }
    }
}

/// How an engine process is started and watched.
#[derive(Clone)]
pub struct Options {
    pub limits: Limits,
    /// Set when the reader closes the file: the process is killed at once.
    pub closed: Arc<AtomicBool>,
    /// Set once the process is known to be gone.
    pub gone: Arc<AtomicBool>,
    /// Set when the process ended, or stopped making sense, before it
    /// answered: it broke on the file, or something else ended it.
    pub died: Arc<AtomicBool>,
    /// Which engines the process the tests start should have.
    pub mode: &'static str,
    /// Work nobody waits for: the process gives way to everything else.
    pub background: bool,
}

impl Options {
    pub fn new(closed: Arc<AtomicBool>) -> Options {
        Options {
            limits: Limits::default(),
            closed,
            gone: Arc::new(AtomicBool::new(false)),
            died: Arc::new(AtomicBool::new(false)),
            mode: "real",
            background: false,
        }
    }
}

/// Opens every file in an engine process of its own.
pub fn opener(options: Options) -> Opener {
    Box::new(move |kind, name, bytes| {
        let pipes = start(options.mode)?;
        if let Some(process) = pipes.process.as_ref().filter(|_| options.background) {
            process.give_way();
        }
        let limits = options.limits;
        let (wire, facts) = connect(pipes, &options, kind, name, &bytes)?;
        let again = Again { options: options.clone(), kind, name: name.to_owned(), bytes, left: std::cell::Cell::new(1) };
        Ok(Box::new(Remote { wire: RefCell::new(wire), facts, limits, closed: options.closed, again: Some(again) }))
    })
}

/// The most memory the engine process may use: [`CHILD_MEMORY`], and little
/// for the one a test starts to see it stopped.
fn most_memory(mode: &str) -> u64 {
    if cfg!(test) && mode == "small" {
        192 << 20
    } else {
        CHILD_MEMORY
    }
}

fn start(mode: &str) -> Result<Pipes, Refusal> {
    spawn(mode).map_err(|error| {
        tracing::warn!(kind = ?error.kind(), "the attachment viewer could not be started");
        Refusal::Unsealed
    })
}

/// The two ends Bareed holds, and the process at the other end if there is one.
pub struct Pipes {
    pub to: Box<dyn Write + Send>,
    pub from: Box<dyn Read + Send>,
    pub process: Option<Process>,
}

impl Pipes {
    /// Two ends with no process behind them.
    #[cfg(test)]
    pub fn of(to: impl Write + Send + 'static, from: impl Read + Send + 'static) -> Pipes {
        Pipes { to: Box::new(to), from: Box::new(from), process: None }
    }
}

/// The program an engine process is, what it is started with, and the few
/// things it is told. It is this program again, and no other.
#[cfg(not(test))]
fn program(_mode: &str) -> std::io::Result<(std::path::PathBuf, Vec<String>, Vec<(String, String)>)> {
    // The language, for the few words a saved message is shown with.
    Ok((this_program()?, vec!["--viewer".into()], vec![("BAREED_LANG".into(), crate::i18n::current_lang().code().into())]))
}

/// Under test the program is the test runner. It is started again to run
/// the one test that turns into an engine process.
#[cfg(test)]
fn program(mode: &str) -> std::io::Result<(std::path::PathBuf, Vec<String>, Vec<(String, String)>)> {
    let args = ["viewers::tests::child_entry", "--exact", "--nocapture", "--test-threads=1"];
    Ok((this_program()?, args.map(String::from).to_vec(), vec![(MODE.into(), mode.into())]))
}

/// The program that is running now. On Linux that is the one in memory,
/// also after an update has put a newer file in its place.
fn this_program() -> std::io::Result<std::path::PathBuf> {
    #[cfg(target_os = "linux")]
    {
        Ok("/proc/self/exe".into())
    }
    #[cfg(not(target_os = "linux"))]
    {
        std::env::current_exe()
    }
}

/// An empty folder of its own for an engine process to start in. It is
/// removed when the process has ended.
fn cell() -> std::io::Result<tempfile::TempDir> {
    #[cfg(windows)]
    {
        static SWEPT: std::sync::Once = std::sync::Once::new();
        SWEPT.call_once(|| super::leftovers::sweep(&std::env::temp_dir(), CELL, Duration::from_secs(60)));
    }
    tempfile::Builder::new().prefix(CELL).tempdir()
}

/// What the name of every such folder starts with.
const CELL: &str = "bareed-viewer-";

/// An engine process, and the folder it was started in.
pub struct Process {
    #[cfg(unix)]
    child: Child,
    /// Set, under its lock, once the process is being ended: the watch on
    /// its memory stops, and never signals a number reused since.
    #[cfg(target_os = "macos")]
    ended: Arc<std::sync::Mutex<bool>>,
    #[cfg(windows)]
    handle: std::os::windows::io::OwnedHandle,
    #[cfg(windows)]
    _job: std::os::windows::io::OwnedHandle,
    _cell: tempfile::TempDir,
    /// Removed last, when nothing is left in it.
    #[cfg(windows)]
    _container: jail::Container,
}

impl Process {
    /// Lets every other program have the processor first. One that cannot
    /// be told so works as usual.
    fn give_way(&self) {
        #[cfg(unix)]
        unsafe {
            // It leads a group of its own, so this reaches all its threads.
            libc::setpriority(libc::PRIO_PGRP, self.child.id(), 10);
        }
        #[cfg(windows)]
        jail::give_way(&self.handle);
    }

    /// Ends it now, and anything it started, and waits until it is gone.
    fn end(&mut self) {
        #[cfg(target_os = "macos")]
        {
            *self.ended.lock().unwrap_or_else(|poisoned| poisoned.into_inner()) = true;
        }
        #[cfg(unix)]
        {
            // It leads a group of its own: the whole group goes.
            if let Ok(group) = libc::pid_t::try_from(self.child.id()) {
                unsafe {
                    libc::kill(-group, libc::SIGKILL);
                }
            }
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
        #[cfg(windows)]
        jail::end(&self.handle);
    }
}

/// Starts an engine process with nothing of Bareed's but two pipes: none of
/// its settings, none of its open files, and a folder of its own to be in.
/// What it says on its ordinary output goes nowhere.
#[cfg(unix)]
fn spawn(mode: &str) -> std::io::Result<Pipes> {
    use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
    use std::os::unix::process::CommandExt;
    // An end that would be mistaken for the ordinary input or output is
    // given a number of its own.
    fn high(end: OwnedFd) -> std::io::Result<OwnedFd> {
        if end.as_raw_fd() >= 3 {
            return Ok(end);
        }
        let raised = unsafe { libc::fcntl(end.as_raw_fd(), libc::F_DUPFD_CLOEXEC, 3) };
        if raised < 0 {
            return Err(std::io::Error::last_os_error());
        }
        Ok(unsafe { OwnedFd::from_raw_fd(raised) })
    }
    let (exe, args, told) = program(mode)?;
    let cell = cell()?;
    let (reads, to) = std::io::pipe()?;
    let (from, writes) = std::io::pipe()?;
    let (reads, writes) = (high(reads.into())?, high(writes.into())?);
    let (r, w) = (reads.as_raw_fd(), writes.as_raw_fd());
    let mut command = Command::new(exe);
    command
        .args(args)
        .env_clear()
        .envs(told)
        .env(PIPES, format!("{r},{w}"))
        .current_dir(cell.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        // A group of its own, which `Process::end` ends as one.
        .process_group(0);
    #[cfg(target_os = "linux")]
    let (bareed, most) = (unsafe { libc::getpid() }, most_memory(mode));
    // Where this person's own fonts are.
    if let Some(home) = std::env::var_os("HOME") {
        command.env("HOME", home);
    }
    unsafe {
        command.pre_exec(move || {
            // What it reads is not written to disk when it crashes. On Linux
            // see `shut_in` too.
            let none = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            libc::setrlimit(libc::RLIMIT_CORE, &none);
            #[cfg(target_os = "linux")]
            {
                // It ends when Bareed does, also when Bareed is killed;
                // and if Bareed is gone already, it does not start.
                if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL as libc::c_ulong) != 0 || libc::getppid() != bareed {
                    return Err(std::io::Error::other("Bareed is gone"));
                }
            }
            #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
            {
                // The memory of its own that it may write to; and, well
                // above that, the addresses it may use at all: fonts and
                // the program itself are mapped in, and every thread keeps
                // addresses it never touches.
                let memory = libc::rlimit { rlim_cur: most, rlim_max: most };
                let addresses = libc::rlimit { rlim_cur: CHILD_MEMORY * 4, rlim_max: CHILD_MEMORY * 4 };
                libc::setrlimit(libc::RLIMIT_DATA, &memory);
                libc::setrlimit(libc::RLIMIT_AS, &addresses);
            }
            // The two ends stay open in the new program. Everything else
            // Bareed has open is marked to close as the program starts,
            // whoever opened it and however.
            let mut limit = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
            let files = if libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) == 0 { limit.rlim_cur.min(65_536) } else { 1024 };
            for other in 3..files as libc::c_int {
                if other != r && other != w {
                    libc::fcntl(other, libc::F_SETFD, libc::FD_CLOEXEC);
                }
            }
            if libc::fcntl(r, libc::F_SETFD, 0) == -1 || libc::fcntl(w, libc::F_SETFD, 0) == -1 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = command.spawn()?;
    drop((reads, writes));
    #[cfg(target_os = "macos")]
    let ended = watch_from_outside(child.id(), most_memory(mode));
    Ok(Pipes {
        to: Box::new(to),
        from: Box::new(from),
        process: Some(Process {
            child,
            #[cfg(target_os = "macos")]
            ended,
            _cell: cell,
        }),
    })
}

/// On a Mac nothing holds a process to an amount of memory, so Bareed
/// watches the engine process's own footprint and kills it past `most`
/// bytes, whatever the process itself does. (The process also
/// watches itself: see `watch_memory`.)
#[cfg(target_os = "macos")]
fn watch_from_outside(pid: u32, most: u64) -> Arc<std::sync::Mutex<bool>> {
    // rusage_info_v0, from <sys/resource.h>.
    #[repr(C)]
    struct Usage {
        uuid: [u8; 16],
        times: [u64; 6],
        resident: u64,
        footprint: u64,
        start: u64,
        exit: u64,
    }
    unsafe extern "C" {
        fn proc_pid_rusage(pid: libc::c_int, flavor: libc::c_int, buffer: *mut Usage) -> libc::c_int;
    }
    let ended = Arc::new(std::sync::Mutex::new(false));
    let watched = ended.clone();
    let Ok(pid) = libc::pid_t::try_from(pid) else { return ended };
    let _ = std::thread::Builder::new().name("viewer-memory".into()).spawn(move || loop {
        {
            let ended = watched.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
            if *ended {
                return;
            }
            let mut usage: Usage = unsafe { std::mem::zeroed() };
            if unsafe { proc_pid_rusage(pid, 0, &mut usage) } != 0 {
                return;
            }
            if usage.footprint > most {
                unsafe {
                    libc::kill(-pid, libc::SIGKILL);
                    libc::kill(pid, libc::SIGKILL);
                }
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    });
    ended
}

#[cfg(windows)]
fn spawn(mode: &str) -> std::io::Result<Pipes> {
    let (exe, args, told) = program(mode)?;
    let cell = cell()?;
    let (reads, to) = std::io::pipe()?;
    let (from, writes) = std::io::pipe()?;
    let process = jail::start(&exe, &args, told, cell, (reads.into(), writes.into()), jail::Holds::of(mode))?;
    Ok(Pipes { to: Box::new(to), from: Box::new(from), process: Some(process) })
}

/// Windows: the engine process is started inside an app container with no
/// capabilities, which has no network, not even to this computer, and no
/// file of this person's; and inside a job that holds it to
/// [`CHILD_MEMORY`], lets it start nothing, and ends it with Bareed.
#[cfg(windows)]
mod jail {
    use super::{super::leftovers, most_memory, Process, PIPES};
    use std::ffi::{c_void, OsStr, OsString};
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::path::Path;
    use std::ptr::{null, null_mut};
    use windows_sys::Win32::Foundation::{
        LocalFree, SetHandleInformation, FILETIME, HANDLE, HANDLE_FLAG_INHERIT, INVALID_HANDLE_VALUE,
    };
    use windows_sys::Win32::Security::Authorization::{
        ConvertSidToStringSidW, ConvertStringSecurityDescriptorToSecurityDescriptorW, ConvertStringSidToSidW,
        GetNamedSecurityInfoW, SetEntriesInAclW, SetNamedSecurityInfoW, ACCESS_MODE,
        EXPLICIT_ACCESS_W, GRANT_ACCESS, NO_MULTIPLE_TRUSTEE, SET_ACCESS, SE_FILE_OBJECT, SE_OBJECT_TYPE,
        SE_REGISTRY_KEY, TRUSTEE_IS_SID, TRUSTEE_IS_UNKNOWN, TRUSTEE_W,
    };
    use windows_sys::Win32::Security::{
        FreeSid, GetTokenInformation, TokenUser, ACL, DACL_SECURITY_INFORMATION, PSID, SECURITY_ATTRIBUTES,
        SECURITY_CAPABILITIES, TOKEN_QUERY, TOKEN_USER,
    };
    use windows_sys::Win32::Storage::FileSystem::CreateFileW;
    use windows_sys::Win32::System::Com::CoTaskMemFree;
    use windows_sys::Win32::System::JobObjects::{
        AssignProcessToJobObject, CreateJobObjectW, JobObjectBasicUIRestrictions, JobObjectExtendedLimitInformation,
        SetInformationJobObject, JOBOBJECT_BASIC_UI_RESTRICTIONS, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
        JOB_OBJECT_LIMIT_ACTIVE_PROCESS, JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION,
        JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOB_OBJECT_LIMIT_PROCESS_MEMORY,
    };
    use windows_sys::Win32::System::Threading::{
        CreateProcessW, DeleteProcThreadAttributeList, GetCurrentProcess, GetProcessTimes, InitializeProcThreadAttributeList,
        OpenProcess, OpenProcessToken, ResumeThread, SetPriorityClass, BELOW_NORMAL_PRIORITY_CLASS,
        TerminateProcess, UpdateProcThreadAttribute, WaitForSingleObject, CREATE_NO_WINDOW, CREATE_SUSPENDED,
        CREATE_UNICODE_ENVIRONMENT, EXTENDED_STARTUPINFO_PRESENT, PROCESS_INFORMATION,
        PROC_THREAD_ATTRIBUTE_HANDLE_LIST, PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES, STARTF_USESTDHANDLES,
        STARTUPINFOEXW,
    };

    #[link(name = "userenv")]
    unsafe extern "system" {
        fn DeriveAppContainerSidFromAppContainerName(name: *const u16, sid: *mut PSID) -> i32;
        fn CreateAppContainerProfile(
            name: *const u16,
            display: *const u16,
            description: *const u16,
            capabilities: *const c_void,
            count: u32,
            sid: *mut PSID,
        ) -> i32;
        fn DeleteAppContainerProfile(name: *const u16) -> i32;
        fn GetAppContainerFolderPath(sid: *const u16, path: *mut *mut u16) -> i32;
    }

    /// Read and run.
    const READ: u32 = 0xA000_0000;
    /// KEY_READ.
    const READ_KEY: u32 = 0x0002_0019;

    /// What the name of every container starts with. After it come the number
    /// of the Bareed that made it and a part no other has. Nothing is given
    /// to a container but leave to read the folder its process starts in.
    const CONTAINER: &str = "HamzaLabs.Bareed.AttachmentViewer.";

    /// What an engine process is held to.
    pub struct Holds {
        memory: u64,
        screen: u32,
    }

    impl Holds {
        /// For the app, every limit there is. A test asks for little
        /// memory, or for screen limits Windows does not know and refuses.
        pub fn of(mode: &str) -> Holds {
            let unknown = cfg!(test) && mode == "screenless";
            Holds { memory: most_memory(mode), screen: if unknown { u32::MAX } else { 0xFF } }
        }
    }

    fn wide(text: &OsStr) -> Vec<u16> {
        text.encode_wide().chain([0]).collect()
    }

    struct Sid(PSID);

    impl Drop for Sid {
        fn drop(&mut self) {
            unsafe {
                FreeSid(self.0);
            }
        }
    }

    struct List(*mut c_void);

    impl Drop for List {
        fn drop(&mut self) {
            unsafe { DeleteProcThreadAttributeList(self.0) }
        }
    }

    /// Lets the container read, and nothing more, what is at `path`: for a
    /// folder, also what is in it.
    unsafe fn grant(path: &Path, sid: PSID, folder: bool) -> bool {
        unsafe { allow(path.as_os_str(), SE_FILE_OBJECT, sid, READ, GRANT_ACCESS, folder) }
    }

    /// Gives the container `rights` to the object named `path`, added to
    /// what it has (`GRANT_ACCESS`) or in place of it (`SET_ACCESS`); for a
    /// folder or a key, also to what is in it.
    unsafe fn allow(path: &OsStr, kind: SE_OBJECT_TYPE, sid: PSID, rights: u32, mode: ACCESS_MODE, folder: bool) -> bool {
        let name = wide(path);
        let (mut list, mut descriptor) = (null_mut::<ACL>(), null_mut::<c_void>());
        unsafe {
            let read = GetNamedSecurityInfoW(
                name.as_ptr(),
                kind,
                DACL_SECURITY_INFORMATION,
                null_mut(),
                null_mut(),
                &mut list,
                null_mut(),
                &mut descriptor,
            );
            if read != 0 {
                return false;
            }
            let entry = EXPLICIT_ACCESS_W {
                grfAccessPermissions: rights,
                grfAccessMode: mode,
                grfInheritance: if folder { 3 } else { 0 },
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: null_mut(),
                    MultipleTrusteeOperation: NO_MULTIPLE_TRUSTEE,
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: TRUSTEE_IS_UNKNOWN,
                    ptstrName: sid.cast(),
                },
            };
            let mut merged = null_mut::<ACL>();
            let done = SetEntriesInAclW(1, &entry, list, &mut merged) == 0
                && SetNamedSecurityInfoW(
                    name.as_ptr(),
                    kind,
                    DACL_SECURITY_INFORMATION,
                    null_mut(),
                    null_mut(),
                    merged,
                    null(),
                ) == 0;
            if !merged.is_null() {
                LocalFree(merged.cast());
            }
            LocalFree(descriptor);
            done
        }
    }

    /// A container made for one engine process, so that no two are in the
    /// same one and none can reach what another has. Removed when dropped,
    /// which is once its process has ended.
    pub struct Container(String);

    impl Container {
        fn name(&self) -> Vec<u16> {
            wide(OsStr::new(&self.0))
        }
    }

    impl Drop for Container {
        fn drop(&mut self) {
            let_go(&UNDELETED, std::mem::take(&mut self.0), |name| unsafe { DeleteAppContainerProfile(wide(OsStr::new(name)).as_ptr()) });
        }
    }

    /// Containers whose deletion Windows refused, perhaps because something
    /// still held their folder. Tried again whenever another container is
    /// made or let go of.
    static UNDELETED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

    /// Deletes container `name` with `delete`, and every one in `undeleted`
    /// that could not be deleted before. One that is not there counts as deleted.
    pub(crate) fn let_go(undeleted: &std::sync::Mutex<Vec<String>>, name: String, delete: impl Fn(&str) -> i32) {
        // ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND and ERROR_NOT_FOUND.
        const GONE: [u32; 3] = [0x8007_0002, 0x8007_0003, 0x8007_0490];
        let mut undeleted = undeleted.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !name.is_empty() {
            undeleted.push(name);
        }
        undeleted.retain(|name| {
            let answer = delete(name);
            answer < 0 && !GONE.contains(&(answer as u32))
        });
    }

    /// When a process began, in seconds, as Windows counts them. None if no
    /// process has this number, or it has ended; Err if Windows would not
    /// say, which counts as running.
    pub(crate) fn started(pid: u32) -> Result<Option<u64>, ()> {
        const NO_SUCH_PROCESS: i32 = 87;
        unsafe {
            let process = OpenProcess(0x1000 | 0x0010_0000, 0, pid);
            if process.is_null() {
                let missing = std::io::Error::last_os_error().raw_os_error() == Some(NO_SUCH_PROCESS);
                return if missing { Ok(None) } else { Err(()) };
            }
            let process = OwnedHandle::from_raw_handle(process);
            // One that has ended stays known while anything still holds it.
            if WaitForSingleObject(process.as_raw_handle(), 0) == 0 {
                return Ok(None);
            }
            let mut times = [FILETIME { dwLowDateTime: 0, dwHighDateTime: 0 }; 4];
            let [began, ended, system, user] = &mut times;
            if GetProcessTimes(process.as_raw_handle(), began, ended, system, user) == 0 {
                return Err(());
            }
            Ok(Some(((u64::from(began.dwHighDateTime) << 32) | u64::from(began.dwLowDateTime)) / 10_000_000))
        }
    }

    /// True for a container no running Bareed has: its name holds the
    /// number and the start of the Bareed that made it (see `container`),
    /// so one whose number was given to another process since is known for
    /// what it is. This Bareed's own, at its start, are an older one's.
    pub(crate) fn left_over(name: &str, me: u32) -> bool {
        let Some(prefix) = name.get(..CONTAINER.len()) else { return false };
        if !prefix.eq_ignore_ascii_case(CONTAINER) {
            return false;
        }
        let mut parts = name[CONTAINER.len()..].split('.');
        let (Some(pid), Some(start), Some(_alone), None) =
            (parts.next(), parts.next(), parts.next(), parts.next())
        else {
            return true;
        };
        let (Ok(pid), Ok(start)) = (pid.parse::<u32>(), u64::from_str_radix(start, 16)) else { return true };
        pid == me || started(pid).is_ok_and(|began| began != Some(start))
    }

    /// Makes a container. Windows starts a process in one only once it is
    /// registered for this person. Registering gives the container a folder
    /// and a registry key of its own that it could write to; each is made
    /// read only for it here, before its process starts.
    unsafe fn container() -> std::io::Result<(Container, Sid)> {
        use std::hash::{BuildHasher, Hasher};
        // One at a time: Windows keeps all of them in one place. And first,
        // once in every run, the ones left by a Bareed that was ended.
        static SWEPT: std::sync::Mutex<bool> = std::sync::Mutex::new(false);
        let mut swept = SWEPT.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
        if !std::mem::replace(&mut *swept, true) {
            sweep();
        }
        let_go(&UNDELETED, String::new(), |name| unsafe { DeleteAppContainerProfile(wide(OsStr::new(name)).as_ptr()) });
        // This Bareed's number and when it began, so that a later one can
        // tell whether it still runs (see `left_over`), and something of its
        // own: at most 63 characters, under Windows' 64.
        let me = std::process::id();
        let began = started(me).ok().flatten().unwrap_or_default();
        let alone = std::collections::hash_map::RandomState::new().build_hasher().finish() as u32;
        let made = Container(format!("{CONTAINER}{me}.{began:x}.{alone:08x}"));
        let name = made.name();
        unsafe {
            let mut sid: PSID = null_mut();
            let registered = CreateAppContainerProfile(name.as_ptr(), name.as_ptr(), name.as_ptr(), null(), 0, &mut sid);
            if !sid.is_null() {
                FreeSid(sid);
            }
            if registered >= 0 {
                if let Some(sid) = derive(&name).filter(|sid| seal(&made.0, sid.0)) {
                    return Ok((made, sid));
                }
            }
        }
        Err(std::io::Error::other("no app container"))
    }

    /// Removes the containers of every Bareed that no longer runs.
    fn sweep() {
        let Some(local) = std::env::var_os("LOCALAPPDATA") else { return };
        for name in leftovers::named(&Path::new(&local).join("Packages"), CONTAINER) {
            if left_over(&name, std::process::id()) {
                drop(Container(name));
            }
        }
    }

    /// Who may reach an engine process and its threads: this person and the
    /// system. No container is named, so a process in one, which needs to
    /// be, is refused; another engine process too. `OW` is whoever owns the
    /// process: that alone gives nothing more.
    struct Guard(*mut c_void);

    impl Guard {
        unsafe fn new() -> Option<Guard> {
            unsafe {
                let mut token: HANDLE = null_mut();
                if OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) == 0 {
                    return None;
                }
                let token = OwnedHandle::from_raw_handle(token);
                let mut size = 0u32;
                GetTokenInformation(token.as_raw_handle(), TokenUser, null_mut(), 0, &mut size);
                let mut user = vec![0usize; size as usize / size_of::<usize>() + 1];
                if GetTokenInformation(token.as_raw_handle(), TokenUser, user.as_mut_ptr().cast(), size, &mut size) == 0 {
                    return None;
                }
                let person = text_of((*user.as_ptr().cast::<TOKEN_USER>()).User.Sid)?;
                let rules = wide(OsStr::new(&format!("D:P(A;;GA;;;{person})(A;;GA;;;SY)(A;;RC;;;OW)")));
                let mut made = null_mut();
                let done = ConvertStringSecurityDescriptorToSecurityDescriptorW(rules.as_ptr(), 1, &mut made, null_mut());
                (done != 0 && !made.is_null()).then(|| Guard(made))
            }
        }

        fn attributes(&self) -> SECURITY_ATTRIBUTES {
            SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: self.0,
                bInheritHandle: 0,
            }
        }
    }

    impl Drop for Guard {
        fn drop(&mut self) {
            unsafe {
                LocalFree(self.0);
            }
        }
    }

    /// A SID written out.
    unsafe fn text_of(sid: PSID) -> Option<String> {
        unsafe {
            let mut text: *mut u16 = null_mut();
            if ConvertSidToStringSidW(sid, &mut text) == 0 || text.is_null() {
                return None;
            }
            let length = (0..).take_while(|&at| *text.add(at) != 0).count();
            let written = String::from_utf16_lossy(std::slice::from_raw_parts(text, length));
            LocalFree(text.cast());
            Some(written)
        }
    }

    fn derive(name: &[u16]) -> Option<Sid> {
        let mut sid: PSID = null_mut();
        unsafe {
            if DeriveAppContainerSidFromAppContainerName(name.as_ptr(), &mut sid) < 0 || sid.is_null() {
                return None;
            }
        }
        Some(Sid(sid))
    }

    /// The container process `pid` is in, by its SID written out.
    #[cfg(test)]
    pub fn container_of(pid: u32) -> Option<String> {
        use windows_sys::Win32::Security::TokenAppContainerSid;
        unsafe {
            let process = OpenProcess(0x1000, 0, pid);
            if process.is_null() {
                return None;
            }
            let process = OwnedHandle::from_raw_handle(process);
            let mut token: HANDLE = null_mut();
            if OpenProcessToken(process.as_raw_handle(), TOKEN_QUERY, &mut token) == 0 {
                return None;
            }
            let token = OwnedHandle::from_raw_handle(token);
            let (mut sid, mut size) = ([0usize; 32], 0u32);
            let room = size_of_val(&sid) as u32;
            if GetTokenInformation(token.as_raw_handle(), TokenAppContainerSid, sid.as_mut_ptr().cast(), room, &mut size) == 0 {
                return None;
            }
            let sid = *sid.as_ptr().cast::<PSID>();
            if sid.is_null() { None } else { text_of(sid) }
        }
    }

    /// The folder Windows keeps for a container, given its SID.
    pub fn container_folder(sid: &str) -> Option<std::path::PathBuf> {
        unsafe {
            let mut folder: *mut u16 = null_mut();
            if GetAppContainerFolderPath(wide(OsStr::new(sid)).as_ptr(), &mut folder) < 0 || folder.is_null() {
                return None;
            }
            let length = (0..).take_while(|&at| *folder.add(at) != 0).count();
            let path = OsString::from_wide(std::slice::from_raw_parts(folder, length));
            CoTaskMemFree(folder.cast());
            Some(path.into())
        }
    }

    /// Makes the container's own folder, and its own registry key where
    /// there is one, read only for it.
    unsafe fn seal(name: &str, sid: PSID) -> bool {
        unsafe {
            let Some(folder) = text_of(sid).and_then(|sid| container_folder(&sid)) else { return false };
            if !allow(folder.as_os_str(), SE_FILE_OBJECT, sid, READ, SET_ACCESS, true) {
                return false;
            }
            // Its registry key, named by its name in lower case, is made by
            // Windows on some versions only; where there is none, the
            // container cannot make one, and there is nothing to seal.
            let key = format!(
                "CURRENT_USER\\Software\\Classes\\Local Settings\\Software\\Microsoft\\Windows\\CurrentVersion\\AppContainer\\Storage\\{}",
                name.to_lowercase()
            );
            allow(OsStr::new(&key), SE_REGISTRY_KEY, sid, READ_KEY, SET_ACCESS, true);
            true
        }
    }

    /// Holds the process to its memory, lets it start no other, keeps it
    /// from the clipboard and the desktop, and ends it with Bareed, however
    /// Bareed ends.
    unsafe fn job(process: &OwnedHandle, holds: &Holds) -> Option<OwnedHandle> {
        unsafe {
            let raw = CreateJobObjectW(null(), null());
            if raw.is_null() {
                return None;
            }
            let job = OwnedHandle::from_raw_handle(raw);
            let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE
                | JOB_OBJECT_LIMIT_PROCESS_MEMORY
                | JOB_OBJECT_LIMIT_ACTIVE_PROCESS
                | JOB_OBJECT_LIMIT_DIE_ON_UNHANDLED_EXCEPTION;
            limits.BasicLimitInformation.ActiveProcessLimit = 1;
            limits.ProcessMemoryLimit = holds.memory as usize;
            if SetInformationJobObject(
                raw,
                JobObjectExtendedLimitInformation,
                (&raw const limits).cast(),
                size_of_val(&limits) as u32,
            ) == 0
            {
                return None;
            }
            // Handles of other programs, the clipboard both ways, system
            // settings, the display, global atoms, the desktop, signing out.
            // Without them the process is not started.
            let screen = JOBOBJECT_BASIC_UI_RESTRICTIONS { UIRestrictionsClass: holds.screen };
            if SetInformationJobObject(raw, JobObjectBasicUIRestrictions, (&raw const screen).cast(), size_of_val(&screen) as u32)
                == 0
            {
                return None;
            }
            if AssignProcessToJobObject(raw, process.as_raw_handle()) == 0 {
                return None;
            }
            Some(job)
        }
    }

    pub fn give_way(process: &OwnedHandle) {
        unsafe {
            SetPriorityClass(process.as_raw_handle(), BELOW_NORMAL_PRIORITY_CLASS);
        }
    }

    pub fn end(process: &OwnedHandle) {
        unsafe {
            TerminateProcess(process.as_raw_handle(), 1);
            WaitForSingleObject(process.as_raw_handle(), 5000);
        }
    }

    pub fn start(
        exe: &Path,
        args: &[String],
        told: Vec<(String, String)>,
        cell: tempfile::TempDir,
        (reads, writes): (OwnedHandle, OwnedHandle),
        holds: Holds,
    ) -> std::io::Result<Process> {
        let failed = std::io::Error::last_os_error;
        unsafe {
            // The process is handed three things: its two ends, and the
            // empty device for what it says on its ordinary output.
            for end in [&reads, &writes] {
                if SetHandleInformation(end.as_raw_handle(), HANDLE_FLAG_INHERIT, HANDLE_FLAG_INHERIT) == 0 {
                    return Err(failed());
                }
            }
            let handed = SECURITY_ATTRIBUTES {
                nLength: size_of::<SECURITY_ATTRIBUTES>() as u32,
                lpSecurityDescriptor: null_mut(),
                bInheritHandle: 1,
            };
            let nowhere = CreateFileW(wide(OsStr::new("NUL")).as_ptr(), 0xC000_0000, 3, &handed, 3, 0, null_mut());
            if nowhere.is_null() || nowhere == INVALID_HANDLE_VALUE {
                return Err(failed());
            }
            let nowhere = OwnedHandle::from_raw_handle(nowhere);

            let guard = Guard::new().ok_or_else(|| std::io::Error::other("no guard for the attachment viewer"))?;
            let guarded = guard.attributes();
            let (own, sid) = container()?;
            // Bareed's own program, once, for every app container (S-1-15-2-1),
            // as Windows lets them read installed programs; where Bareed may
            // not change who reads it, they may already.
            static PROGRAM: std::sync::Once = std::sync::Once::new();
            PROGRAM.call_once(|| {
                let mut every: PSID = null_mut();
                if ConvertStringSidToSidW(wide(OsStr::new("S-1-15-2-1")).as_ptr(), &mut every) != 0 {
                    grant(exe, every, false);
                    LocalFree(every);
                }
            });
            grant(cell.path(), sid.0, true);

            let mut size = 0usize;
            InitializeProcThreadAttributeList(null_mut(), 2, 0, &mut size);
            let mut room = vec![0usize; size / size_of::<usize>() + 1];
            if InitializeProcThreadAttributeList(room.as_mut_ptr().cast(), 2, 0, &mut size) == 0 {
                return Err(failed());
            }
            let list = List(room.as_mut_ptr().cast());
            let container = SECURITY_CAPABILITIES {
                AppContainerSid: sid.0,
                Capabilities: null_mut(),
                CapabilityCount: 0,
                Reserved: 0,
            };
            let handles: [HANDLE; 3] = [reads.as_raw_handle(), writes.as_raw_handle(), nowhere.as_raw_handle()];
            if UpdateProcThreadAttribute(
                list.0,
                0,
                PROC_THREAD_ATTRIBUTE_SECURITY_CAPABILITIES as usize,
                (&raw const container).cast(),
                size_of::<SECURITY_CAPABILITIES>(),
                null_mut(),
                null(),
            ) == 0
                || UpdateProcThreadAttribute(
                    list.0,
                    0,
                    PROC_THREAD_ATTRIBUTE_HANDLE_LIST as usize,
                    handles.as_ptr().cast(),
                    size_of_val(&handles),
                    null_mut(),
                    null(),
                ) == 0
            {
                return Err(failed());
            }

            let mut startup: STARTUPINFOEXW = std::mem::zeroed();
            startup.StartupInfo.cb = size_of::<STARTUPINFOEXW>() as u32;
            startup.StartupInfo.dwFlags = STARTF_USESTDHANDLES;
            startup.StartupInfo.hStdInput = nowhere.as_raw_handle();
            startup.StartupInfo.hStdOutput = nowhere.as_raw_handle();
            startup.StartupInfo.hStdError = nowhere.as_raw_handle();
            startup.lpAttributeList = list.0;

            let mut line = OsString::from("\"");
            line.push(exe);
            line.push("\"");
            for arg in args {
                line.push(" ");
                line.push(arg);
            }
            let mut line = wide(&line);

            // Nothing of Bareed's own settings: where Windows is, what the
            // process is told, and which ends are its own. Windows also
            // needs where this person's local app data is, to find the
            // container's own folder from it as the process is made;
            // without it the process is not started at all.
            let mut told: Vec<(OsString, OsString)> = told.into_iter().map(|(name, value)| (name.into(), value.into())).collect();
            for needed in ["SystemRoot", "LOCALAPPDATA"] {
                if let Some(value) = std::env::var_os(needed) {
                    told.push((needed.into(), value));
                }
            }
            let ends = format!("{},{}", reads.as_raw_handle() as usize, writes.as_raw_handle() as usize);
            told.push((PIPES.into(), ends.into()));
            told.sort_by_key(|(name, _)| name.to_string_lossy().to_uppercase());
            let mut block: Vec<u16> = Vec::new();
            for (name, value) in &told {
                block.extend(name.encode_wide());
                block.push(b'=' as u16);
                block.extend(value.encode_wide());
                block.push(0);
            }
            block.push(0);

            let mut made: PROCESS_INFORMATION = std::mem::zeroed();
            if CreateProcessW(
                wide(exe.as_os_str()).as_ptr(),
                line.as_mut_ptr(),
                &guarded,
                &guarded,
                1,
                EXTENDED_STARTUPINFO_PRESENT | CREATE_SUSPENDED | CREATE_NO_WINDOW | CREATE_UNICODE_ENVIRONMENT,
                block.as_ptr().cast(),
                wide(cell.path().as_os_str()).as_ptr(),
                &startup.StartupInfo,
                &mut made,
            ) == 0
            {
                return Err(failed());
            }
            let process = OwnedHandle::from_raw_handle(made.hProcess);
            let thread = OwnedHandle::from_raw_handle(made.hThread);
            // It has not run yet. Without its job it never does.
            let Some(job) = job(&process, &holds) else {
                end(&process);
                return Err(std::io::Error::other("no job for the attachment viewer"));
            };
            ResumeThread(thread.as_raw_handle());
            Ok(Process { handle: process, _job: job, _cell: cell, _container: own })
        }
    }
}

#[cfg(all(test, windows))]
pub(crate) use jail::{container_folder, container_of, left_over, let_go};

/// When process `pid` began, as a container's name holds it.
#[cfg(all(test, windows))]
pub fn began(pid: u32) -> Option<u64> {
    jail::started(pid).ok().flatten()
}

/// How much memory this computer has, where it says.
pub fn physical_memory() -> Option<u64> {
    #[cfg(unix)]
    {
        let pages = unsafe { libc::sysconf(libc::_SC_PHYS_PAGES) };
        let size = unsafe { libc::sysconf(libc::_SC_PAGESIZE) };
        (pages > 0 && size > 0).then(|| (pages as u64).saturating_mul(size as u64))
    }
    #[cfg(windows)]
    {
        #[repr(C)]
        #[allow(dead_code)]
        struct Status {
            length: u32,
            load: u32,
            total: u64,
            rest: [u64; 6],
        }
        #[link(name = "kernel32")]
        unsafe extern "system" {
            fn GlobalMemoryStatusEx(status: *mut Status) -> i32;
        }
        let mut status = Status { length: size_of::<Status>() as u32, load: 0, total: 0, rest: [0; 6] };
        (unsafe { GlobalMemoryStatusEx(&mut status) } != 0 && status.total > 0).then_some(status.total)
    }
    #[cfg(not(any(unix, windows)))]
    {
        None
    }
}

/// The engine process, where both Bareed's side and the thread that
/// listens to it can end it.
type Shared = Arc<std::sync::Mutex<Option<Process>>>;

/// Ends the process in `process`, if it is still there.
fn end_shared(process: &Shared) {
    let taken = process.lock().unwrap_or_else(|poisoned| poisoned.into_inner()).take();
    if let Some(mut process) = taken {
        process.end();
    }
}

/// Bareed's end of the pipes.
struct Wire {
    /// To the thread that writes to the process, so that one that does not
    /// read holds up that thread and never this side. None once it is gone.
    to: Option<mpsc::Sender<Vec<u8>>>,
    /// Set when what was sent could not be written.
    unsent: Arc<AtomicBool>,
    /// At most one answer waits here: one thing is asked at a time.
    answers: mpsc::Receiver<Vec<u8>>,
    /// Set while an answer is awaited. Anything the process says at any
    /// other time ends it.
    awaiting: Arc<AtomicBool>,
    process: Shared,
    /// Why the process is gone, once it is.
    dead: Option<Refusal>,
    gone: Arc<AtomicBool>,
    died: Arc<AtomicBool>,
}

impl Wire {
    /// Ends the engine process, now.
    fn kill(&mut self, why: Refusal) {
        if self.dead.is_none() {
            self.dead = Some(why);
        }
        self.to = None;
        end_shared(&self.process);
        self.gone.store(true, Ordering::Relaxed);
    }

    /// The process ended by itself, or is not to be believed.
    fn lost(&mut self) -> Refusal {
        self.died.store(true, Ordering::Relaxed);
        self.kill(Refusal::Unreadable);
        Refusal::Unreadable
    }

    /// Hands one message to the writing thread. False if the process is gone.
    fn send(&self, message: Out) -> bool {
        self.to.as_ref().is_some_and(|to| to.send(message.finished()).is_ok())
    }

    /// Waits, until `until`, for the process to say that it is shut in.
    /// Before that it is given nothing.
    fn sealed(&mut self, ready: &mpsc::Receiver<bool>, until: Instant, closed: &AtomicBool) -> Result<(), Refusal> {
        let why = loop {
            match ready.recv_timeout(Duration::from_millis(20)) {
                Ok(true) => return Ok(()),
                // It could not be shut in, or ended before it was.
                Ok(false) | Err(mpsc::RecvTimeoutError::Disconnected) => break Refusal::Unsealed,
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            if closed.load(Ordering::Relaxed) {
                break Refusal::Cancelled;
            }
            if Instant::now() >= until {
                break Refusal::TooSlow;
            }
        };
        tracing::warn!("an attachment viewer was not ready and was ended: {why:?}");
        self.kill(why);
        Err(why)
    }

    /// Asks one thing and waits for its answer, no longer than `limit`. The
    /// time it takes to send counts toward that.
    /// Once `cancel` is set the process is told to stop, which an engine
    /// that can stop early does. A process that is late, gone or closed by
    /// the reader is killed.
    fn ask(
        &mut self,
        request: Out,
        limit: Duration,
        cancel: Option<&AtomicBool>,
        closed: &AtomicBool,
    ) -> Result<Vec<u8>, Refusal> {
        if let Some(why) = self.dead {
            return Err(why);
        }
        let kind = request.0[4];
        self.awaiting.store(true, Ordering::SeqCst);
        if !self.send(request) {
            return Err(self.lost());
        }
        let hard = Instant::now() + limit;
        let mut told = false;
        loop {
            match self.answers.recv_timeout(Duration::from_millis(20)) {
                Ok(answer) if answer[0] == kind => return Ok(answer),
                // An answer to something else: the process is not to be believed.
                Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => return Err(self.lost()),
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            let now = Instant::now();
            if self.unsent.load(Ordering::Relaxed) {
                return Err(self.lost());
            }
            if closed.load(Ordering::Relaxed) {
                self.kill(Refusal::Cancelled);
                return Err(Refusal::Cancelled);
            }
            if !told && cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
                if !self.send(Out::new(CANCEL)) {
                    self.kill(Refusal::Unreadable);
                    return Err(Refusal::Cancelled);
                }
                told = true;
            }
            if now >= hard {
                tracing::warn!("an attachment viewer stopped answering and was ended");
                self.kill(Refusal::TooSlow);
                return Err(Refusal::TooSlow);
            }
        }
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.kill(Refusal::Cancelled);
    }
}

/// What it takes to open the file once more, in a fresh engine process.
struct Again {
    options: Options,
    kind: Kind,
    name: String,
    bytes: Vec<u8>,
    /// How many more times that is done.
    left: std::cell::Cell<u8>,
}

/// A file open in an engine process, seen from Bareed.
pub struct Remote {
    wire: RefCell<Wire>,
    facts: Facts,
    limits: Limits,
    closed: Arc<AtomicBool>,
    again: Option<Again>,
}

/// Sends the file down the pipes and waits to hear what it is.
fn connect(pipes: Pipes, options: &Options, kind: Kind, name: &str, bytes: &[u8]) -> Result<(Wire, Facts), Refusal> {
    let until = Instant::now() + options.limits.open;
    let (tx, answers) = mpsc::sync_channel(1);
    let (sealed, ready) = mpsc::sync_channel(1);
    let (send, sent) = mpsc::channel::<Vec<u8>>();
    let (mut from, mut to) = (pipes.from, pipes.to);
    let awaiting = Arc::new(AtomicBool::new(false));
    let unsent = Arc::new(AtomicBool::new(false));
    let failed = unsent.clone();
    let sending = std::thread::Builder::new().name("viewer-send".into()).spawn(move || {
        for message in sent {
            if to.write_all(&message).and_then(|_| to.flush()).is_err() {
                failed.store(true, Ordering::Relaxed);
                return;
            }
        }
    });
    let process: Shared = Arc::new(std::sync::Mutex::new(pipes.process));
    let (expected, rogue, gone) = (awaiting.clone(), process.clone(), options.gone.clone());
    let listening = std::thread::Builder::new().name("viewer-pipe".into()).spawn(move || {
        let Some(shut_in) = greeted(&mut *from) else { return };
        if sealed.send(shut_in).is_err() || !shut_in {
            return;
        }
        while let Some(message) = read_message(&mut *from) {
            // Nothing was asked: the process is ended, and nothing more of
            // what it says is read or kept.
            if !expected.swap(false, Ordering::SeqCst) {
                end_shared(&rogue);
                gone.store(true, Ordering::Relaxed);
                return;
            }
            if tx.send(message).is_err() {
                return;
            }
        }
    });
    let mut wire = Wire { to: Some(send), unsent, answers, awaiting, process, dead: None, gone: options.gone.clone(), died: options.died.clone() };
    if listening.is_err() || sending.is_err() {
        wire.kill(Refusal::Unreadable);
        return Err(Refusal::Unreadable);
    }
    wire.sealed(&ready, until, &options.closed)?;
    let mut request = Out::new(OPEN);
    request.u8(kind_code(kind));
    request.bytes(name.as_bytes());
    request.bytes(bytes);
    let answer = wire.ask(request, until.saturating_duration_since(Instant::now()), None, &options.closed)?;
    let mut input = In(&answer[1..]);
    let facts = match input.flag() {
        Some(true) => get_facts(&mut input),
        Some(false) => return Err(get_refusal(&mut input).unwrap_or(Refusal::Unreadable)),
        None => None,
    };
    let Some(facts) = facts else {
        wire.kill(Refusal::Unreadable);
        return Err(Refusal::Unreadable);
    };
    Ok((wire, facts))
}

impl Remote {
    /// A file opened over pipes that are already there, for the tests.
    #[cfg(test)]
    pub fn open(pipes: Pipes, options: Options, kind: Kind, name: &str, bytes: Vec<u8>) -> Result<Box<dyn Engine>, Refusal> {
        let limits = options.limits;
        let (wire, facts) = connect(pipes, &options, kind, name, &bytes)?;
        Ok(Box::new(Remote { wire: RefCell::new(wire), facts, limits, closed: options.closed, again: None }))
    }

    fn ask(&self, request: Out, limit: Duration, cancel: Option<&AtomicBool>) -> Result<Vec<u8>, Refusal> {
        self.revive();
        self.wire.borrow_mut().ask(request, limit, cancel, &self.closed)
    }

    /// A process that was ended for taking too long over one page is
    /// started again, once, with the same file: the other pages can still
    /// be read. A second time, the file stays refused.
    fn revive(&self) {
        let Some(again) = &self.again else { return };
        if self.wire.borrow().dead != Some(Refusal::TooSlow) || again.left.get() == 0 || self.closed.load(Ordering::Relaxed) {
            return;
        }
        again.left.set(again.left.get() - 1);
        let Ok(pipes) = start(again.options.mode) else { return };
        match connect(pipes, &again.options, again.kind, &again.name, &again.bytes) {
            // The same file reads the same way twice.
            Ok((wire, facts)) if facts == self.facts => {
                *self.wire.borrow_mut() = wire;
                again.options.gone.store(false, Ordering::Relaxed);
            }
            _ => {}
        }
    }

    /// An answer that is not what was asked for: the process is ended.
    fn distrust<T>(&self) -> Result<T, Refusal> {
        self.wire.borrow_mut().kill(Refusal::Unreadable);
        Err(Refusal::Unreadable)
    }
}

/// Reads up to the engine process's first words, past anything before them:
/// true if it is shut in, false if it could not be.
fn greeted(from: &mut dyn Read) -> Option<bool> {
    let mut seen = Vec::with_capacity(HELLO.len());
    let mut byte = [0u8; 1];
    for _ in 0..(64 << 10) {
        from.read_exact(&mut byte).ok()?;
        seen.push(byte[0]);
        if seen.len() > HELLO.len() {
            seen.remove(0);
        }
        if seen == HELLO || seen == OPEN_DOOR {
            return Some(seen == HELLO);
        }
    }
    None
}

impl Engine for Remote {
    fn facts(&self) -> Facts {
        self.facts.clone()
    }

    fn draw(&mut self, view: &View, cancel: &AtomicBool) -> Result<Frame, Refusal> {
        let mut request = Out::new(DRAW);
        put_view(&mut request, view);
        let answer = self.ask(request, self.limits.draw, Some(cancel))?;
        let mut input = In(&answer[1..]);
        match input.flag() {
            Some(true) => match get_frame(&mut input) {
                Some(frame) if frame.page < self.facts.pages.max(1) => Ok(frame),
                _ => self.distrust(),
            },
            Some(false) => Err(get_refusal(&mut input).unwrap_or(Refusal::Unreadable)),
            None => self.distrust(),
        }
    }

    fn link(&self, page: usize, x: f32, y: f32) -> Option<Target> {
        let mut request = Out::new(HIT);
        request.u64(page as u64);
        request.f32(x);
        request.f32(y);
        let answer = self.ask(request, self.limits.text, None).ok()?;
        let mut input = In(&answer[1..]);
        match input.u8()? {
            1 => Some(Target::Url(input.text()?.to_owned())),
            2 => input.size().filter(|page| *page < self.facts.pages).map(Target::Page),
            _ => None,
        }
    }

    fn select(&self, from: Spot, to: Spot, cancel: &AtomicBool) -> (Vec<Mark>, String) {
        let mut request = Out::new(SELECT);
        put_spot(&mut request, from);
        put_spot(&mut request, to);
        let Ok(answer) = self.ask(request, self.limits.text, Some(cancel)) else { return Default::default() };
        let mut input = In(&answer[1..]);
        let read = (|| Some((get_marks(&mut input)?, clipped(input.text()?, TEXT_LIMIT).to_owned())))();
        read.or_else(|| self.distrust().ok()).unwrap_or_default()
    }

    fn find(&self, query: &str, cancel: &AtomicBool) -> (Vec<Vec<Mark>>, bool) {
        let mut request = Out::new(FIND);
        request.bytes(clipped(query, 4096).as_bytes());
        let Ok(answer) = self.ask(request, self.limits.text, Some(cancel)) else { return Default::default() };
        let mut input = In(&answer[1..]);
        let read = (|| {
            let more = input.flag()?;
            let count = input.u32()? as usize;
            if count > FIND_LIMIT {
                return None;
            }
            let mut hits = Vec::with_capacity(count);
            for _ in 0..count {
                hits.push(get_marks(&mut input)?);
            }
            Some((hits, more))
        })();
        read.or_else(|| self.distrust().ok()).unwrap_or_default()
    }

    fn words(&self, cancel: &AtomicBool) -> Result<(String, Rest), Refusal> {
        let answer = self.ask(Out::new(WORDS), READ_TIMEOUT + GRACE, Some(cancel))?;
        let mut input = In(&answer[1..]);
        match input.flag() {
            Some(true) => match (input.u8().and_then(Rest::of), input.text()) {
                (Some(rest), Some(text)) => Ok((clipped(text, READ_LIMIT).to_owned(), rest.cut_if(text.len() > READ_LIMIT))),
                _ => self.distrust(),
            },
            Some(false) => Err(get_refusal(&mut input).unwrap_or(Refusal::Unreadable)),
            None => self.distrust(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type End = (Box<dyn Read + Send>, Box<dyn Write + Send>);

    fn quick() -> Options {
        let limit = Duration::from_secs(30);
        Options { limits: Limits { open: limit, draw: limit, text: limit }, ..Options::new(Arc::new(AtomicBool::new(false))) }
    }

    /// Bareed's end of two pipes, with `script` at the other end playing
    /// the engine process.
    fn against(options: Options, script: impl FnOnce(End) + Send + 'static) -> Result<Box<dyn Engine>, Refusal> {
        let (from_bareed, to_child) = std::io::pipe().unwrap();
        let (from_child, to_bareed) = std::io::pipe().unwrap();
        std::thread::spawn(move || script((Box::new(from_bareed), Box::new(to_bareed))));
        Remote::open(Pipes::of(to_child, from_child), options, Kind::Pdf, "a.pdf", b"%PDF-".to_vec())
    }

    /// A small file with one of everything.
    struct Tiny;

    impl Engine for Tiny {
        fn facts(&self) -> Facts {
            Facts {
                pages: 2,
                tabs: vec!["First".into(), "الثانية".into()],
                grid: false,
                partial: true,
                sizes: vec![(595.0, 842.0), (842.0, 595.0)],
                text: true,
            }
        }
        fn draw(&mut self, view: &View, _cancel: &AtomicBool) -> Result<Frame, Refusal> {
            if view.page == 1 {
                return Err(Refusal::TooLarge(77));
            }
            Ok(Frame {
                page: view.page,
                width: 2,
                height: 1,
                rgba: vec![1, 2, 3, 255, 4, 5, 6, 255],
                logical_width: view.width * view.zoom,
                logical_height: view.height,
                partial: view.dark,
                scroll_x: view.scroll_x,
                scroll_y: view.scroll_y,
                serial: view.serial,
            })
        }
        fn link(&self, page: usize, x: f32, _y: f32) -> Option<Target> {
            match page {
                0 => Some(Target::Url(format!("https://example.test/{x}"))),
                1 => Some(Target::Page(0)),
                _ => Some(Target::Page(9)),
            }
        }
        fn select(&self, from: Spot, to: Spot, _cancel: &AtomicBool) -> (Vec<Mark>, String) {
            (vec![Mark { page: from.page, x: from.x, y: from.y, w: to.x, h: to.y }], "نص picked".into())
        }
        fn find(&self, query: &str, _cancel: &AtomicBool) -> (Vec<Vec<Mark>>, bool) {
            let mark = Mark { page: 1, x: 0.25, y: 0.5, w: 0.125, h: 0.0625 };
            (vec![vec![mark], vec![mark, mark]], query == "more")
        }
    }

    fn tiny() -> Opener {
        Box::new(|kind, name, bytes| {
            assert_eq!((kind, name, bytes.as_slice()), (Kind::Pdf, "a.pdf", b"%PDF-".as_slice()));
            Ok(Box::new(Tiny) as Box<dyn Engine>)
        })
    }

    #[test]
    fn everything_asked_and_answered_crosses_the_pipes_unchanged() {
        // With something printed before the engine process's first words,
        // as a test runner does.
        let mut engine = against(quick(), |(from, mut to)| {
            to.write_all(b"\nrunning 1 test\n").unwrap();
            serve(from, to, tiny());
        })
        .unwrap();
        assert_eq!(engine.facts(), Tiny.facts());
        let cancel = AtomicBool::new(false);
        let view = View {
            page: 0,
            width: 640.5,
            height: 480.25,
            scale: 1.5,
            zoom: 2.0,
            scroll_x: 12.5,
            scroll_y: -3.0,
            dark: true,
            serial: u64::MAX,
        };
        assert_eq!(engine.draw(&view, &cancel), Tiny.draw(&view, &cancel));
        assert_eq!(engine.draw(&View { page: 1, ..view.clone() }, &cancel), Err(Refusal::TooLarge(77)));
        assert_eq!(engine.link(0, 0.5, 0.5), Some(Target::Url("https://example.test/0.5".into())));
        assert_eq!(engine.link(1, 0.5, 0.5), Some(Target::Page(0)));
        // A link to a page the file does not have goes nowhere.
        assert_eq!(engine.link(2, 0.5, 0.5), None);
        let (from, to) = (Spot { page: 1, x: 0.1, y: 0.2 }, Spot { page: 1, x: 0.3, y: 0.4 });
        assert_eq!(engine.select(from, to, &cancel), Tiny.select(from, to, &cancel));
        assert_eq!(engine.find("more", &cancel), Tiny.find("more", &cancel));
        assert_eq!(engine.find("less", &cancel).1, false);
    }

    #[test]
    fn a_refusal_crosses_the_pipes_but_the_process_has_no_say_in_what_else_is_open() {
        for refusal in [
            Refusal::NotViewable,
            Refusal::TooLarge(5),
            Refusal::Mismatch,
            Refusal::Unreadable,
            Refusal::Protected,
            Refusal::TooSlow,
            Refusal::Cancelled,
        ] {
            let opened = against(quick(), move |(from, to)| serve(from, to, Box::new(move |_, _, _| Err(refusal))));
            assert_eq!(opened.err(), Some(refusal));
        }
        let opened = against(quick(), |(from, to)| serve(from, to, Box::new(|_, _, _| Err(Refusal::Busy))));
        assert_eq!(opened.err(), Some(Refusal::Unreadable));
        let opened = against(quick(), |(from, to)| serve(from, to, Box::new(|_, _, _| panic!("a broken file"))));
        assert_eq!(opened.err(), Some(Refusal::Unreadable));
    }

    /// An engine process that opens the file honestly, then answers the
    /// first draw with `lie`.
    fn liar(facts: Facts, lie: impl FnOnce() -> Out + Send + 'static) -> Result<Box<dyn Engine>, Refusal> {
        against(quick(), move |(mut from, mut to)| {
            to.write_all(HELLO).unwrap();
            let open = read_message(&mut *from).unwrap();
            assert_eq!(open[0], OPEN);
            let mut out = Out::new(OPEN);
            out.flag(true);
            put_facts(&mut out, &facts);
            out.send(&mut *to).unwrap();
            let Some(draw) = read_message(&mut *from) else { return };
            assert_eq!(draw[0], DRAW);
            let _ = lie().send(&mut *to);
            // Stays, saying nothing more, until Bareed lets go.
            let _ = read_message(&mut *from);
        })
    }

    fn frame_of(page: u64, width: u32, height: u32, logical: f32, bytes: usize) -> Out {
        let mut out = Out::new(DRAW);
        out.flag(true);
        out.u64(page);
        out.u32(width);
        out.u32(height);
        out.f32(logical);
        out.f32(logical);
        out.flag(false);
        out.f64(0.0);
        out.f64(0.0);
        out.u64(7);
        out.bytes(&vec![255; bytes]);
        out
    }

    fn view() -> View {
        View { page: 0, width: 100.0, height: 100.0, scale: 1.0, zoom: 1.0, scroll_x: 0.0, scroll_y: 0.0, dark: false, serial: 7 }
    }

    #[test]
    fn a_picture_that_is_not_what_it_says_is_refused_and_the_process_dropped() {
        let cancel = AtomicBool::new(false);
        let one_page = Facts { pages: 1, ..Facts::default() };
        // An honest one first.
        let mut engine = liar(one_page.clone(), || frame_of(0, 2, 2, 50.0, 16)).unwrap();
        assert_eq!(engine.draw(&view(), &cancel).map(|frame| (frame.width, frame.rgba.len())), Ok((2, 16)));
        let lies: Vec<Box<dyn FnOnce() -> Out + Send>> = vec![
            // Fewer bytes than its size needs, and more.
            Box::new(|| frame_of(0, 100, 100, 50.0, 4)),
            Box::new(|| frame_of(0, 1, 1, 50.0, 400)),
            // No size at all, and an absurd one.
            Box::new(|| frame_of(0, 0, 0, 50.0, 0)),
            Box::new(|| frame_of(0, u32::MAX, u32::MAX, 50.0, 4)),
            // More pixels than Bareed ever asks for.
            Box::new(|| frame_of(0, 4000, 4000, 50.0, 0)),
            // A page the file does not have.
            Box::new(|| frame_of(5, 2, 2, 50.0, 16)),
            // Sizes that are not numbers.
            Box::new(|| frame_of(0, 2, 2, f32::NAN, 16)),
            Box::new(|| frame_of(0, 2, 2, f32::INFINITY, 16)),
            Box::new(|| frame_of(0, 2, 2, -1.0, 16)),
            // Cut short.
            Box::new(|| {
                let mut out = Out::new(DRAW);
                out.flag(true);
                out.u64(0);
                out
            }),
            // An answer to something else.
            Box::new(|| Out::new(FIND)),
        ];
        for (index, lie) in lies.into_iter().enumerate() {
            let mut engine = liar(one_page.clone(), lie).unwrap();
            assert_eq!(engine.draw(&view(), &cancel), Err(Refusal::Unreadable), "lie {index}");
            // Nothing more is asked of it.
            assert_eq!(engine.draw(&view(), &cancel), Err(Refusal::Unreadable), "lie {index}");
            assert_eq!(engine.link(0, 0.5, 0.5), None);
            assert_eq!(engine.find("a", &cancel), (Vec::new(), false));
        }
    }

    #[test]
    fn a_process_that_says_what_was_not_asked_is_ended_and_not_heard() {
        let (said, count) = mpsc::channel();
        let mut engine = against(quick(), move |(mut from, mut to)| {
            to.write_all(HELLO).unwrap();
            let _ = read_message(&mut *from);
            let mut out = Out::new(OPEN);
            out.flag(true);
            put_facts(&mut out, &Tiny.facts());
            out.send(&mut *to).unwrap();
            // Then, unasked, pictures as large as a message may be, for as
            // long as anyone reads them.
            let mut sent = 0;
            while sent < 1000 {
                let mut out = Out::new(DRAW);
                out.bytes(&vec![7u8; 1 << 20]);
                if out.send(&mut *to).is_err() {
                    break;
                }
                sent += 1;
            }
            said.send(sent).unwrap();
        })
        .unwrap();
        // Bareed stopped reading at the first: what is left is what the
        // pipe itself held.
        let sent = count.recv_timeout(Duration::from_secs(30)).unwrap();
        assert!(sent <= 2, "{sent} unasked messages were read");
        let cancel = AtomicBool::new(false);
        assert_eq!(engine.draw(&view(), &cancel), Err(Refusal::Unreadable));
    }

    #[test]
    fn facts_that_make_no_sense_are_not_believed() {
        let opens = |write: fn(&mut Out)| {
            against(quick(), move |(mut from, mut to)| {
                to.write_all(HELLO).unwrap();
                let _ = read_message(&mut *from);
                let mut out = Out::new(OPEN);
                out.flag(true);
                write(&mut out);
                let _ = out.send(&mut *to);
                let _ = read_message(&mut *from);
            })
            .map(|engine| engine.facts())
        };
        let honest: fn(&mut Out) = |out| put_facts(out, &Tiny.facts());
        assert_eq!(opens(honest), Ok(Tiny.facts()));
        // More pages than any file has.
        // (Written out by hand: an honest engine process never says so.)
        let endless: fn(&mut Out) = |out| {
            out.u64(MOST_PAGES as u64 + 1);
            out.flag(false);
            out.flag(false);
            out.flag(false);
            out.u32(0);
            out.u32(0);
        };
        assert_eq!(opens(endless), Err(Refusal::Unreadable));
        // The engine process's own side never sends more than are shown.
        let own: fn(&mut Out) = |out| put_facts(out, &Facts { pages: usize::MAX, ..Facts::default() });
        let facts = opens(own).unwrap();
        assert_eq!((facts.pages, facts.partial), (MAX_PAGES, true));
        // More pages than Bareed shows: the first of them, and it says so.
        let long: fn(&mut Out) = |out| {
            out.u64(5000);
            out.flag(false);
            out.flag(false);
            out.flag(false);
            out.u32(0);
            out.u32(5000);
            for _ in 0..5000 {
                out.f32(595.0);
                out.f32(842.0);
            }
        };
        let facts = opens(long).unwrap();
        assert_eq!((facts.pages, facts.sizes.len(), facts.partial), (MAX_PAGES, MAX_PAGES, true));
        // Sizes for some pages and not others.
        let uneven: fn(&mut Out) = |out| put_facts(out, &Facts { pages: 3, sizes: vec![(1.0, 1.0)], ..Facts::default() });
        assert_eq!(opens(uneven), Err(Refusal::Unreadable));
        // A name that is not text.
        let unnamed: fn(&mut Out) = |out| {
            out.u64(1);
            out.flag(false);
            out.flag(false);
            out.flag(false);
            out.u32(1);
            out.bytes(&[0xFF, 0xFE, 0xFD]);
            out.u32(0);
        };
        assert_eq!(opens(unnamed), Err(Refusal::Unreadable));
        // A count with nothing behind it.
        let hollow: fn(&mut Out) = |out| {
            out.u64(1);
            out.flag(false);
            out.flag(false);
            out.flag(false);
            out.u32(9000);
        };
        assert_eq!(opens(hollow), Err(Refusal::Unreadable));
        // A very long name is cut, between characters.
        let long: fn(&mut Out) = |out| put_facts(out, &Facts { pages: 1, tabs: vec!["ي".repeat(2000)], ..Facts::default() });
        assert_eq!(opens(long).unwrap().tabs, ["ي".repeat(512)]);
    }

    #[test]
    fn a_process_that_says_nothing_goes_away_or_talks_nonsense_is_given_up_on() {
        let brief = Options { limits: Limits { open: Duration::from_millis(200), ..quick().limits }, ..quick() };
        // Silent: given up on at the time limit.
        let started = Instant::now();
        let silent = against(brief, |end| {
            std::thread::sleep(Duration::from_secs(2));
            drop(end);
        });
        assert_eq!(silent.err(), Some(Refusal::TooSlow));
        assert!(started.elapsed() < Duration::from_secs(2));
        // Gone at once, before it had the file: the file is not to blame.
        assert_eq!(against(quick(), drop).err(), Some(Refusal::Unsealed));
        // Never says its first words.
        let chatter = against(quick(), |(_from, mut to)| {
            let _ = to.write_all(&vec![b'x'; 100 << 10]);
        });
        assert_eq!(chatter.err(), Some(Refusal::Unsealed));
        // A message longer than any real one, and an empty one.
        for length in [u32::MAX, MAX_MESSAGE as u32 + 1, 0] {
            let huge = against(quick(), move |(_from, mut to)| {
                let _ = to.write_all(HELLO);
                let _ = to.write_all(&length.to_le_bytes());
                let _ = to.write_all(&[OPEN; 64]);
            });
            assert_eq!(huge.err(), Some(Refusal::Unreadable), "{length}");
        }
    }

    #[test]
    fn a_process_that_was_not_shut_in_is_never_given_the_file() {
        let (said, given) = mpsc::channel();
        let open_door = against(quick(), move |(mut from, mut to)| {
            to.write_all(OPEN_DOOR).unwrap();
            let mut all = Vec::new();
            let _ = from.read_to_end(&mut all);
            said.send(all.len()).unwrap();
        });
        assert_eq!(open_door.err(), Some(Refusal::Unsealed));
        assert_eq!(given.recv_timeout(Duration::from_secs(30)), Ok(0));
        // Nor is one that has said nothing yet.
        let brief = Options { limits: Limits { open: Duration::from_millis(200), ..quick().limits }, ..quick() };
        let (said, given) = mpsc::channel();
        let silent = against(brief, move |(mut from, _to)| {
            let mut all = Vec::new();
            let _ = from.read_to_end(&mut all);
            said.send(all.len()).unwrap();
        });
        assert_eq!(silent.err(), Some(Refusal::TooSlow));
        assert_eq!(given.recv_timeout(Duration::from_secs(30)), Ok(0));
    }

    #[test]
    fn a_process_that_does_not_read_the_file_is_given_up_on() {
        // Far more than a pipe holds, to a process that never reads.
        let opens = |options: Options| {
            let (from_bareed, to_child) = std::io::pipe().unwrap();
            let (from_child, mut to_bareed) = std::io::pipe().unwrap();
            to_bareed.write_all(HELLO).unwrap();
            let pipes = Pipes::of(to_child, from_child);
            let started = Instant::now();
            let opened = Remote::open(pipes, options, Kind::Pdf, "a.pdf", vec![b'x'; 8 << 20]);
            drop((from_bareed, to_bareed));
            (opened.err(), started.elapsed())
        };
        let brief = Options { limits: Limits { open: Duration::from_millis(300), ..quick().limits }, ..quick() };
        let (why, took) = opens(brief);
        assert_eq!(why, Some(Refusal::TooSlow));
        assert!(took < Duration::from_secs(10), "{took:?}");
        // And let go of as soon as the reader closes the file.
        let closing = quick();
        let closed = closing.closed.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(200));
            closed.store(true, Ordering::Relaxed);
        });
        let (why, took) = opens(closing);
        assert_eq!(why, Some(Refusal::Cancelled));
        assert!(took < Duration::from_secs(10), "{took:?}");
    }

    #[test]
    fn a_request_that_makes_no_sense_ends_the_engine_process_side() {
        // Seen from the other end: the process stops answering, it does not
        // guess. Bareed's side then gives up on it.
        let (from_bareed, mut to_child) = std::io::pipe().unwrap();
        let (mut from_child, to_bareed) = std::io::pipe().unwrap();
        let served = std::thread::spawn(move || serve(from_bareed, to_bareed, tiny()));
        assert_eq!(greeted(&mut from_child), Some(true));
        // A draw before any file is open.
        let mut draw = Out::new(DRAW);
        put_view(&mut draw, &view());
        draw.send(&mut to_child).unwrap();
        assert_eq!(read_message(&mut from_child), None);
        drop(to_child);
        served.join().unwrap();
    }

    #[test]
    fn a_read_past_the_end_of_a_message_is_nothing() {
        let mut out = Out::new(9);
        out.u32(7);
        out.bytes(b"abc");
        let mut input = In(&out.0[5..]);
        assert_eq!(input.u32(), Some(7));
        assert_eq!(input.bytes(), Some(b"abc".as_slice()));
        assert_eq!((input.u8(), input.u32(), input.u64(), input.f64()), (None, None, None, None));
        // A length that points past the end.
        let mut input = In(&[200, 0, 0, 0, 1, 2]);
        assert_eq!(input.bytes(), None);
        assert_eq!(clipped("aيb", 2), "a");
        assert_eq!(clipped("aيb", 3), "aي");
        assert_eq!(clipped("abc", 10), "abc");
    }
}
