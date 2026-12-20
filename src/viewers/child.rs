//! Every file is read and drawn in a process of its own: Bareed started a
//! second time as `--viewer`, with nothing but two pipes. The file's bytes
//! go down one pipe; pictures and a few facts come back up the other. A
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
use std::cell::RefCell;
use std::io::{Read, Write};
use std::panic::{catch_unwind, AssertUnwindSafe};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

/// What the engine process writes first. Anything before it is skipped.
const HELLO: &[u8; 8] = b"\0BRDVW1\n";
/// The longest message either side reads: a file or a picture, and a little.
/// (A picture's bytes, four for each of [`MAX_PIXELS`], are fewer than a file's.)
const MAX_MESSAGE: usize = MAX_BYTES as usize + (1 << 20);
/// How long past its deadline a draw told to stop may take before the
/// engine process is killed.
pub const GRACE: Duration = Duration::from_secs(4);
/// The most memory one engine process may use, where the system can hold it
/// to that.
pub const CHILD_MEMORY: u64 = 2 << 30;
/// The most pages, names and boxes believed.
const MAX_PAGES: usize = 1_000_000;
const MAX_TABS: usize = 10_000;
const MAX_MARKS: usize = 100_000;
/// Set for the engine process the tests start.
pub const MODE: &str = "BAREED_VIEWER_MODE";

const OPEN: u8 = 1;
const DRAW: u8 = 2;
const HIT: u8 = 3;
const SELECT: u8 = 4;
const FIND: u8 = 5;
const CANCEL: u8 = 6;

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
    fn send(mut self, to: &mut dyn Write) -> std::io::Result<()> {
        let length = (self.0.len() - 4) as u32;
        self.0[..4].copy_from_slice(&length.to_le_bytes());
        to.write_all(&self.0)?;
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
        // An engine process has no say in how many files are open.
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
    out.u64(facts.pages as u64);
    out.flag(facts.grid);
    out.flag(facts.partial);
    out.flag(facts.text);
    out.u32(facts.tabs.len().min(MAX_TABS) as u32);
    for tab in facts.tabs.iter().take(MAX_TABS) {
        out.bytes(tab.as_bytes());
    }
    out.u32(facts.sizes.len().min(MAX_PAGES) as u32);
    for (w, h) in facts.sizes.iter().take(MAX_PAGES) {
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
    let pages = input.size()?;
    if pages > MAX_PAGES {
        return None;
    }
    let (grid, partial, text) = (input.flag()?, input.flag()?, input.flag()?);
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
    if count > MAX_PAGES || (count != 0 && count != pages) {
        return None;
    }
    let mut sizes = Vec::with_capacity(count);
    for _ in 0..count {
        sizes.push((input.f32()?, input.f32()?));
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
        _ => return None,
    }
    Some(out)
}

/// The engine process's whole life: serve Bareed over the two pipes it was
/// started with, and end when Bareed closes them or goes away.
pub fn run(opener: Opener) -> ! {
    serve(std::io::stdin().lock(), std::io::stdout(), opener);
    std::process::exit(0)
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
    /// Which engines the process the tests start should have.
    pub mode: &'static str,
}

impl Options {
    pub fn new(closed: Arc<AtomicBool>) -> Options {
        Options { limits: Limits::default(), closed, gone: Arc::new(AtomicBool::new(false)), mode: "real" }
    }
}

/// Opens every file in an engine process of its own.
pub fn opener(options: Options) -> Opener {
    Box::new(move |kind, name, bytes| {
        let pipes = spawn(options.mode).map_err(|error| {
            tracing::warn!(kind = ?error.kind(), "the attachment viewer could not be started");
            Refusal::Unreadable
        })?;
        Remote::open(pipes, options, kind, name, bytes)
    })
}

/// The two ends Bareed holds, and the process at the other end if there is one.
pub struct Pipes {
    pub to: Box<dyn Write + Send>,
    pub from: Box<dyn Read + Send>,
    pub child: Option<Child>,
    #[cfg(windows)]
    job: Option<std::os::windows::io::OwnedHandle>,
}

impl Pipes {
    /// Two ends with no process behind them.
    #[cfg(test)]
    pub fn of(to: impl Write + Send + 'static, from: impl Read + Send + 'static) -> Pipes {
        Pipes {
            to: Box::new(to),
            from: Box::new(from),
            child: None,
            #[cfg(windows)]
            job: None,
        }
    }
}

#[cfg(not(test))]
fn command(_mode: &str) -> std::io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    // The language, for the few words a saved message is shown with.
    command.arg("--viewer").env("BAREED_LANG", crate::i18n::current_lang().code());
    Ok(command)
}

/// Under test the program is the test runner. It is started again to run
/// the one test that turns into an engine process.
#[cfg(test)]
fn command(mode: &str) -> std::io::Result<Command> {
    let mut command = Command::new(std::env::current_exe()?);
    command.args(["viewers::tests::child_entry", "--exact", "--nocapture", "--test-threads=1"]).env(MODE, mode);
    Ok(command)
}

fn spawn(mode: &str) -> std::io::Result<Pipes> {
    let mut command = command(mode)?;
    command.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // No console window.
        command.creation_flags(0x0800_0000);
    }
    #[cfg(all(target_os = "linux", target_pointer_width = "64"))]
    {
        use std::os::unix::process::CommandExt;
        // Address space, not memory in use: fonts and files are mapped in,
        // so the ceiling is well above what the process may really use.
        let limit = libc::rlimit { rlim_cur: CHILD_MEMORY * 4, rlim_max: CHILD_MEMORY * 4 };
        unsafe {
            command.pre_exec(move || {
                libc::setrlimit(libc::RLIMIT_AS, &limit);
                Ok(())
            });
        }
    }
    let mut child = command.spawn()?;
    #[cfg(windows)]
    let job = job(&child);
    let (Some(to), Some(from)) = (child.stdin.take(), child.stdout.take()) else {
        let _ = child.kill();
        let _ = child.wait();
        return Err(std::io::ErrorKind::BrokenPipe.into());
    };
    Ok(Pipes {
        to: Box::new(to),
        from: Box::new(from),
        child: Some(child),
        #[cfg(windows)]
        job,
    })
}

/// Holds the engine process to [`CHILD_MEMORY`] and ends it with Bareed,
/// however Bareed ends.
#[cfg(windows)]
fn job(child: &Child) -> Option<std::os::windows::io::OwnedHandle> {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use windows_sys::Win32::System::JobObjects::*;
    unsafe {
        let raw = CreateJobObjectW(std::ptr::null(), std::ptr::null());
        if raw.is_null() {
            return None;
        }
        let handle = OwnedHandle::from_raw_handle(raw);
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE | JOB_OBJECT_LIMIT_PROCESS_MEMORY;
        info.ProcessMemoryLimit = CHILD_MEMORY as usize;
        let set = SetInformationJobObject(
            raw,
            JobObjectExtendedLimitInformation,
            (&raw const info).cast(),
            size_of_val(&info) as u32,
        );
        if set == 0 || AssignProcessToJobObject(handle.as_raw_handle(), child.as_raw_handle()) == 0 {
            tracing::warn!("the attachment viewer runs without its memory limit");
            return None;
        }
        Some(handle)
    }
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

/// Bareed's end of the pipes.
struct Wire {
    to: Box<dyn Write + Send>,
    answers: mpsc::Receiver<Vec<u8>>,
    child: Option<Child>,
    #[cfg(windows)]
    _job: Option<std::os::windows::io::OwnedHandle>,
    /// Why the process is gone, once it is.
    dead: Option<Refusal>,
    gone: Arc<AtomicBool>,
}

impl Wire {
    /// Ends the engine process, now.
    fn kill(&mut self, why: Refusal) {
        if self.dead.is_none() {
            self.dead = Some(why);
        }
        self.to = Box::new(std::io::sink());
        if let Some(mut child) = self.child.take() {
            let _ = child.kill();
            let _ = child.wait();
        }
        self.gone.store(true, Ordering::Relaxed);
    }

    /// Asks one thing and waits for its answer, no longer than `limit`.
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
        if request.send(&mut *self.to).is_err() {
            self.kill(Refusal::Unreadable);
            return Err(Refusal::Unreadable);
        }
        let hard = Instant::now() + limit;
        let mut told = false;
        loop {
            match self.answers.recv_timeout(Duration::from_millis(20)) {
                Ok(answer) if answer[0] == kind => return Ok(answer),
                // An answer to something else: the process is not to be believed.
                Ok(_) | Err(mpsc::RecvTimeoutError::Disconnected) => {
                    self.kill(Refusal::Unreadable);
                    return Err(Refusal::Unreadable);
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {}
            }
            let now = Instant::now();
            if closed.load(Ordering::Relaxed) {
                self.kill(Refusal::Cancelled);
                return Err(Refusal::Cancelled);
            }
            if !told && cancel.is_some_and(|cancel| cancel.load(Ordering::Relaxed)) {
                if Out::new(CANCEL).send(&mut *self.to).is_err() {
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

/// A file open in an engine process, seen from Bareed.
pub struct Remote {
    wire: RefCell<Wire>,
    facts: Facts,
    limits: Limits,
    closed: Arc<AtomicBool>,
}

impl Remote {
    /// Sends the file down the pipes and waits to hear what it is.
    pub fn open(pipes: Pipes, options: Options, kind: Kind, name: &str, bytes: Vec<u8>) -> Result<Box<dyn Engine>, Refusal> {
        let (tx, answers) = mpsc::channel();
        let mut from = pipes.from;
        let listening = std::thread::Builder::new().name("viewer-pipe".into()).spawn(move || {
            if !greeted(&mut *from) {
                return;
            }
            while let Some(message) = read_message(&mut *from) {
                if tx.send(message).is_err() {
                    return;
                }
            }
        });
        let mut wire = Wire {
            to: pipes.to,
            answers,
            child: pipes.child,
            #[cfg(windows)]
            _job: pipes.job,
            dead: None,
            gone: options.gone.clone(),
        };
        if listening.is_err() {
            wire.kill(Refusal::Unreadable);
            return Err(Refusal::Unreadable);
        }
        let mut request = Out::new(OPEN);
        request.u8(kind_code(kind));
        request.bytes(name.as_bytes());
        request.bytes(&bytes);
        drop(bytes);
        let limits = options.limits;
        let answer = wire.ask(request, limits.open, None, &options.closed)?;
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
        Ok(Box::new(Remote { wire: RefCell::new(wire), facts, limits, closed: options.closed }))
    }

    fn ask(&self, request: Out, limit: Duration, cancel: Option<&AtomicBool>) -> Result<Vec<u8>, Refusal> {
        self.wire.borrow_mut().ask(request, limit, cancel, &self.closed)
    }

    /// An answer that is not what was asked for: the process is ended.
    fn distrust<T>(&self) -> Result<T, Refusal> {
        self.wire.borrow_mut().kill(Refusal::Unreadable);
        Err(Refusal::Unreadable)
    }
}

/// Reads up to the engine process's first words, past anything before them.
fn greeted(from: &mut dyn Read) -> bool {
    let mut seen = Vec::with_capacity(HELLO.len());
    let mut byte = [0u8; 1];
    for _ in 0..(64 << 10) {
        if from.read_exact(&mut byte).is_err() {
            return false;
        }
        seen.push(byte[0]);
        if seen.len() > HELLO.len() {
            seen.remove(0);
        }
        if seen == HELLO {
            return true;
        }
    }
    false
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
        let endless: fn(&mut Out) = |out| put_facts(out, &Facts { pages: usize::MAX, ..Facts::default() });
        assert_eq!(opens(endless), Err(Refusal::Unreadable));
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
        // Gone at once.
        assert_eq!(against(quick(), drop).err(), Some(Refusal::Unreadable));
        // Never says its first words.
        let chatter = against(quick(), |(_from, mut to)| {
            let _ = to.write_all(&vec![b'x'; 100 << 10]);
        });
        assert_eq!(chatter.err(), Some(Refusal::Unreadable));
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
    fn a_request_that_makes_no_sense_ends_the_engine_process_side() {
        // Seen from the other end: the process stops answering, it does not
        // guess. Bareed's side then gives up on it.
        let (from_bareed, mut to_child) = std::io::pipe().unwrap();
        let (mut from_child, to_bareed) = std::io::pipe().unwrap();
        let served = std::thread::spawn(move || serve(from_bareed, to_bareed, tiny()));
        assert!(greeted(&mut from_child));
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
