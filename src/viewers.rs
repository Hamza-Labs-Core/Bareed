//! Attachments shown inside Bareed: documents, spreadsheets, presentations,
//! PDFs and drawings, drawn by the Maktab engines (Nosos, Jadawel, Shara2e7,
//! Wathaeq, Rosoom) into pictures the reading pane shows, and pictures.
//!
//! Nothing here touches the disk, the network, the browser or another
//! program. A file's bytes come from the stored message and go to one engine
//! thread; only finished pictures and a few facts (page count, sheet names)
//! come back. A file that is too large, too slow or unreadable is refused
//! with one plain sentence, and the reading pane offers Save instead.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{Duration, Instant};

pub mod engines;

/// The largest file Bareed shows.
pub const MAX_BYTES: u64 = 32 << 20;
/// The largest drawing Bareed shows: what the drawing engine reads.
pub const MAX_DRAWING_BYTES: u64 = 8 << 20;
/// How long reading a file and laying it out may take.
pub const OPEN_TIMEOUT: Duration = Duration::from_secs(20);
/// How long drawing one page may take.
pub const DRAW_TIMEOUT: Duration = Duration::from_secs(10);
/// The most pixels in one picture, and the longest side.
pub const MAX_PIXELS: u64 = 8_000_000;
pub const MAX_SIDE: u32 = 4096;
/// The zoom range: 1.0 fits a page to the pane's width; in a sheet it is 100%.
pub const MIN_ZOOM: f32 = 0.5;
pub const MAX_ZOOM: f32 = 4.0;

/// The families of file Bareed shows, one per engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Document,
    Sheet,
    Slides,
    Pdf,
    Drawing,
    Picture,
}

/// The extensions Bareed shows. Macro-enabled and legacy Office files are
/// not here: they stay save-only.
const EXTENSIONS: &[(&str, Kind)] = &[
    ("docx", Kind::Document),
    ("odt", Kind::Document),
    ("xlsx", Kind::Sheet),
    ("ods", Kind::Sheet),
    ("csv", Kind::Sheet),
    ("tsv", Kind::Sheet),
    ("pptx", Kind::Slides),
    ("odp", Kind::Slides),
    ("pdf", Kind::Pdf),
    ("drawio", Kind::Drawing),
    ("vsdx", Kind::Drawing),
    ("odg", Kind::Drawing),
    ("svg", Kind::Drawing),
    ("png", Kind::Picture),
    ("jpg", Kind::Picture),
    ("jpeg", Kind::Picture),
    ("gif", Kind::Picture),
    ("webp", Kind::Picture),
];

impl Kind {
    /// The kind a file name promises, from its extension alone.
    pub fn of_name(name: &str) -> Option<Kind> {
        let ext = crate::attachments::extension(name);
        EXTENSIONS.iter().find(|(e, _)| *e == ext).map(|(_, k)| *k)
    }

    /// The largest file of this kind Bareed shows.
    pub fn max_bytes(self) -> u64 {
        match self {
            Kind::Drawing => MAX_DRAWING_BYTES,
            _ => MAX_BYTES,
        }
    }
}

/// True for a file name Bareed offers to show.
pub fn viewable(name: &str) -> bool {
    Kind::of_name(name).is_some()
}

/// Why a file is not shown. The reader sees [`Refusal::message`]; what a
/// parser said goes to the log only.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Refusal {
    /// Not a kind of file Bareed shows.
    NotViewable,
    /// Larger than [`Kind::max_bytes`].
    TooLarge(u64),
    /// The contents are not what the name says.
    Mismatch,
    /// Damaged, or more than the engine reads.
    Unreadable,
    /// Needs a password.
    Protected,
    /// Past [`OPEN_TIMEOUT`] or [`DRAW_TIMEOUT`].
    TooSlow,
    /// A newer request took its place. Never shown.
    Cancelled,
}

impl Refusal {
    /// The sentence the reading pane shows.
    pub fn message(self) -> String {
        match self {
            Refusal::NotViewable => crate::i18n::tr("Bareed can't show this kind of file. Save it to use it.").into(),
            Refusal::TooLarge(limit) => crate::i18n::tr1(
                "This file is too large to show in Bareed. The limit is {}.",
                &crate::attachments::size_label(limit),
            ),
            Refusal::Mismatch => crate::i18n::tr("This file isn't what its name says, so Bareed won't show it.").into(),
            Refusal::Unreadable | Refusal::Cancelled => {
                crate::i18n::tr("Bareed couldn't read this file. It may be damaged.").into()
            }
            Refusal::Protected => crate::i18n::tr("This file needs a password, so Bareed can't show it.").into(),
            Refusal::TooSlow => crate::i18n::tr("This file took too long to show.").into(),
        }
    }
}

/// The kind of a file, from its name and its first bytes. The name chooses
/// the kind and the contents must agree with it: a ZIP for the Office and
/// OpenDocument formats, a PDF header for a PDF, text or XML for the rest.
/// An OpenDocument file says what it is in its `mimetype` entry, and that
/// is believed over the extension. Anything else is refused, never guessed.
pub fn detect(name: &str, bytes: &[u8]) -> Result<Kind, Refusal> {
    let mut kind = Kind::of_name(name).ok_or(Refusal::NotViewable)?;
    if bytes.len() as u64 > kind.max_bytes() {
        return Err(Refusal::TooLarge(kind.max_bytes()));
    }
    let ext = crate::attachments::extension(name);
    let zip = bytes.starts_with(b"PK\x03\x04");
    let pdf = bytes[..bytes.len().min(1024)].windows(5).any(|w| w == b"%PDF-");
    let agrees = match ext.as_str() {
        "pdf" => pdf,
        "docx" | "xlsx" | "pptx" | "vsdx" | "odt" | "ods" | "odp" | "odg" => zip,
        "csv" | "tsv" => !zip && !pdf && text_like(bytes),
        "drawio" | "svg" => !zip && markup_like(bytes),
        "png" => bytes.starts_with(b"\x89PNG\r\n\x1a\n"),
        "jpg" | "jpeg" => bytes.starts_with(&[0xFF, 0xD8, 0xFF]),
        "gif" => bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a"),
        "webp" => bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()),
        _ => false,
    };
    if !agrees {
        return Err(Refusal::Mismatch);
    }
    if zip {
        match (open_document(bytes), ext.as_str()) {
            (Some(found), _) => kind = found?,
            // An OpenDocument name on a ZIP that does not say what it is.
            (None, "odt" | "ods" | "odp" | "odg") => return Err(Refusal::Mismatch),
            (None, _) => {}
        }
        if bytes.len() as u64 > kind.max_bytes() {
            return Err(Refusal::TooLarge(kind.max_bytes()));
        }
    }
    Ok(kind)
}

/// What an OpenDocument package says it is: its first entry is `mimetype`,
/// stored without compression. `None` for any other ZIP.
fn open_document(bytes: &[u8]) -> Option<Result<Kind, Refusal>> {
    let header = bytes.get(..30)?;
    let method = u16::from_le_bytes([header[8], header[9]]);
    let size = u32::from_le_bytes([header[18], header[19], header[20], header[21]]) as usize;
    let name_len = u16::from_le_bytes([header[26], header[27]]) as usize;
    let extra_len = u16::from_le_bytes([header[28], header[29]]) as usize;
    if bytes.get(30..30 + name_len)? != b"mimetype" {
        return None;
    }
    if method != 0 || size > 128 {
        return Some(Err(Refusal::Mismatch));
    }
    let start = 30 + name_len + extra_len;
    let Some(kind) = bytes.get(start..start + size) else { return Some(Err(Refusal::Mismatch)) };
    Some(match kind {
        b"application/vnd.oasis.opendocument.text" => Ok(Kind::Document),
        b"application/vnd.oasis.opendocument.spreadsheet" => Ok(Kind::Sheet),
        b"application/vnd.oasis.opendocument.presentation" => Ok(Kind::Slides),
        b"application/vnd.oasis.opendocument.graphics" => Ok(Kind::Drawing),
        _ => Err(Refusal::Mismatch),
    })
}

/// Text in some encoding: UTF-16 with its mark, or no NUL bytes at the start.
fn text_like(bytes: &[u8]) -> bool {
    bytes.starts_with(&[0xFF, 0xFE]) || bytes.starts_with(&[0xFE, 0xFF]) || !bytes.iter().take(4096).any(|b| *b == 0)
}

/// XML: after an optional UTF-8 mark and white space, a `<`.
fn markup_like(bytes: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    bytes.iter().take(4096).find(|b| !b.is_ascii_whitespace()) == Some(&b'<')
}

/// What the reader is looking at, and how: the engine draws this.
#[derive(Clone, Debug, PartialEq)]
pub struct View {
    /// The page, slide or sheet, from 0.
    pub page: usize,
    /// The room the pane has, in logical pixels.
    pub width: f32,
    pub height: f32,
    /// Device pixels per logical pixel.
    pub scale: f32,
    /// See [`MIN_ZOOM`].
    pub zoom: f32,
    /// How far into a sheet the view starts, in the sheet's own pixels.
    /// Pages are scrolled by the pane, not here.
    pub scroll_x: f64,
    pub scroll_y: f64,
    /// Bareed's dark theme: a sheet's grid follows it; paper stays white.
    pub dark: bool,
    /// The asker's number for this view, handed back in its [`Frame`].
    pub serial: u64,
}

/// One drawn picture.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub page: usize,
    /// The picture: `width` × `height` RGBA pixels, opaque.
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
    /// The size to show it at, in logical pixels.
    pub logical_width: f32,
    pub logical_height: f32,
    /// Part of the page was left out to keep the work bounded.
    pub partial: bool,
    /// Where the view of a sheet really starts, after the engine kept it
    /// inside the sheet.
    pub scroll_x: f64,
    pub scroll_y: f64,
    /// The [`View::serial`] this picture answers.
    pub serial: u64,
}

/// Where a link in a file goes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// An address outside the file. Bareed never follows it by itself: the
    /// reader is shown the whole address and asked first.
    Url(String),
    /// Another page of the same file, from 0.
    Page(usize),
}

/// An address Bareed may offer to open: a web or mail address of a sane
/// length with nothing hidden in it. Everything else in a file (file paths,
/// scripts, other programs' schemes) is never offered.
pub fn safe_link(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() || url.len() > 2048 || url.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let lower = url.to_ascii_lowercase();
    ["http://", "https://", "mailto:"].iter().any(|scheme| lower.starts_with(scheme)).then(|| url.to_owned())
}

/// What an opened file is.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Facts {
    /// Pages, slides or sheets.
    pub pages: usize,
    /// Their names, where they have names (sheets, drawing pages).
    pub tabs: Vec<String>,
    /// A grid the engine scrolls (a sheet), not a page the pane scrolls.
    pub grid: bool,
    /// Part of the file was left out while reading it.
    pub partial: bool,
}

/// An opened file, on the engine thread.
pub trait Engine {
    fn facts(&self) -> Facts;
    /// Draws one view, stopping early with [`Refusal::Cancelled`] once
    /// `cancel` is set, where the engine can.
    fn draw(&mut self, view: &View, cancel: &AtomicBool) -> Result<Frame, Refusal>;
    /// The link at a point of a page, where `x` and `y` run from 0 to 1
    /// across and down the page. Only read, never followed.
    fn link(&self, _page: usize, _x: f32, _y: f32) -> Option<Target> {
        None
    }
}

/// Opens a file of a kind. Runs on the engine thread.
pub type Opener = Box<dyn FnOnce(Kind, &str, Vec<u8>) -> Result<Box<dyn Engine>, Refusal> + Send>;

/// The pixel and logical size of a page drawn to fit `view`: the page as
/// wide as the pane at zoom 1, never past [`MAX_PIXELS`] or [`MAX_SIDE`].
/// Past the caps the picture is smaller than the room it is shown in, so a
/// deep zoom gets softer instead of being refused.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Raster {
    pub width: u32,
    pub height: u32,
    pub logical_width: f32,
    pub logical_height: f32,
}

pub fn raster(page_width: f32, page_height: f32, view: &View) -> Option<Raster> {
    let sane = |v: f32| v.is_finite() && v >= 1.0;
    if !sane(page_width) || !sane(page_height) || !sane(view.width) || !view.scale.is_finite() {
        return None;
    }
    let zoom = if view.zoom.is_finite() { view.zoom.clamp(MIN_ZOOM, MAX_ZOOM) } else { 1.0 };
    let logical_width = (view.width * zoom).max(16.0);
    let logical_height = logical_width * page_height / page_width;
    let scale = view.scale.clamp(0.5, 4.0);
    let (mut w, mut h) = ((logical_width * scale) as f64, (logical_height * scale) as f64);
    let fit = (MAX_PIXELS as f64 / (w * h)).sqrt().min(MAX_SIDE as f64 / w).min(MAX_SIDE as f64 / h).min(1.0);
    w *= fit;
    h *= fit;
    let (width, height) = ((w.floor() as u32).max(1), (h.floor() as u32).max(1));
    Some(Raster { width, height, logical_width, logical_height })
}

/// What a session tells the reading pane.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    /// The file is open: pictures can be asked for.
    Opened(Facts),
    /// A picture for the newest view asked for.
    Frame(Frame),
    /// The file could not be opened. The session is over.
    Failed(Refusal),
    /// This view could not be drawn. Another can be asked for.
    PageFailed(Refusal),
    /// The reader clicked a link to this address. It passed [`safe_link`];
    /// nothing has been opened.
    Link(String),
    /// The reader clicked a link to this page of the file.
    Goto(usize),
}

enum Msg {
    Show(View),
    Hit(usize, f32, f32),
    Close,
    Opened(Result<Facts, Refusal>),
    Drawn(u64, Result<Frame, Refusal>),
    Found(Option<Target>),
}

/// What the engine thread is asked to do.
enum Task {
    Draw(u64, View, Arc<AtomicBool>),
    Hit(usize, f32, f32),
}

/// How long opening and drawing may take.
#[derive(Clone, Copy, Debug)]
pub struct Deadlines {
    pub open: Duration,
    pub draw: Duration,
}

impl Default for Deadlines {
    fn default() -> Self {
        Self { open: OPEN_TIMEOUT, draw: DRAW_TIMEOUT }
    }
}

/// One file being shown. The parsed file lives on an engine thread; a
/// second thread hands it the newest view asked for, one at a time, and
/// watches the clock. Dropping the session ends both: a draw in progress is
/// told to stop, and its thread ends when it does. No thread is killed.
pub struct Session {
    tx: mpsc::Sender<Msg>,
}

impl Session {
    /// Opens `bytes` as `kind` with the Maktab engines. `sink` is called on
    /// a background thread with what happens.
    pub fn start(kind: Kind, name: String, bytes: Vec<u8>, sink: impl Fn(Event) + Send + 'static) -> Session {
        Self::start_with(Box::new(engines::open), Deadlines::default(), kind, name, bytes, sink)
    }

    /// As [`Session::start`], with the engine and the deadlines given.
    pub fn start_with(
        opener: Opener,
        deadlines: Deadlines,
        kind: Kind,
        name: String,
        bytes: Vec<u8>,
        sink: impl Fn(Event) + Send + 'static,
    ) -> Session {
        let (tx, rx) = mpsc::channel::<Msg>();
        let (to_engine, from_session) = mpsc::channel::<Task>();
        let engine_tx = tx.clone();
        let spawned = std::thread::Builder::new().name("viewer-engine".into()).stack_size(8 << 20).spawn(move || {
            let opened = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| opener(kind, &name, bytes)));
            let mut engine = match opened {
                Ok(Ok(engine)) => engine,
                Ok(Err(refusal)) => {
                    let _ = engine_tx.send(Msg::Opened(Err(refusal)));
                    return;
                }
                Err(_) => {
                    tracing::warn!("an attachment engine panicked while opening a file");
                    let _ = engine_tx.send(Msg::Opened(Err(Refusal::Unreadable)));
                    return;
                }
            };
            let facts = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.facts()));
            if engine_tx.send(Msg::Opened(facts.map_err(|_| Refusal::Unreadable))).is_err() {
                return;
            }
            while let Ok(task) = from_session.recv() {
                let answer = match task {
                    Task::Draw(id, view, cancel) => {
                        let drawn =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.draw(&view, &cancel)))
                                .unwrap_or_else(|_| {
                                    tracing::warn!("an attachment engine panicked while drawing a page");
                                    Err(Refusal::Unreadable)
                                });
                        Msg::Drawn(id, drawn)
                    }
                    Task::Hit(page, x, y) => Msg::Found(
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.link(page, x, y)))
                            .unwrap_or(None),
                    ),
                };
                if engine_tx.send(answer).is_err() {
                    return;
                }
            }
        });
        if spawned.is_err() {
            let _ = tx.send(Msg::Opened(Err(Refusal::Unreadable)));
        }
        let _ = std::thread::Builder::new()
            .name("viewer-session".into())
            .spawn(move || conduct(rx, to_engine, deadlines, sink));
        Session { tx }
    }

    /// Asks for a picture of `view`. Only the newest view asked for is
    /// drawn; a draw it replaces is told to stop and its picture dropped.
    pub fn show(&self, view: View) {
        let _ = self.tx.send(Msg::Show(view));
    }

    /// Asks what link, if any, is at a point of a page (`x` and `y` from 0
    /// to 1). The answer comes as [`Event::Link`] or [`Event::Goto`]; no
    /// answer means no link. Nothing is opened.
    pub fn hit(&self, page: usize, x: f32, y: f32) {
        let _ = self.tx.send(Msg::Hit(page, x, y));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        let _ = self.tx.send(Msg::Close);
    }
}

struct Draw {
    id: u64,
    cancel: Arc<AtomicBool>,
    /// `None` once the draw ran out of time and was told to stop.
    deadline: Option<Instant>,
    /// A newer view took its place, or it ran out of time: its result is dropped.
    dropped: bool,
}

fn conduct(
    rx: mpsc::Receiver<Msg>,
    to_engine: mpsc::Sender<Task>,
    deadlines: Deadlines,
    sink: impl Fn(Event),
) {
    let open_by = Instant::now() + deadlines.open;
    let mut opened = false;
    let mut pending: Option<View> = None;
    let mut drawing: Option<Draw> = None;
    let mut next_id = 0u64;
    loop {
        let deadline = if opened { drawing.as_ref().and_then(|d| d.deadline) } else { Some(open_by) };
        let msg = match deadline {
            Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(msg) => msg,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if !opened {
                        // The engine thread is left to finish within its own
                        // budgets; what it opens is dropped with this session.
                        sink(Event::Failed(Refusal::TooSlow));
                        return;
                    }
                    if let Some(draw) = drawing.as_mut() {
                        draw.cancel.store(true, Ordering::Relaxed);
                        draw.deadline = None;
                        draw.dropped = true;
                        // Also when a newer view waits behind it: the engine
                        // is busy, and the reader should not wait unanswered.
                        sink(Event::PageFailed(Refusal::TooSlow));
                    }
                    continue;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            },
            None => match rx.recv() {
                Ok(msg) => msg,
                Err(_) => return,
            },
        };
        match msg {
            Msg::Close => {
                if let Some(draw) = &drawing {
                    draw.cancel.store(true, Ordering::Relaxed);
                }
                return;
            }
            Msg::Show(view) => {
                pending = Some(view);
                if let Some(draw) = drawing.as_mut() {
                    draw.cancel.store(true, Ordering::Relaxed);
                    draw.dropped = true;
                }
            }
            Msg::Hit(page, x, y) => {
                let inside = |v: f32| v.is_finite() && (0.0..=1.0).contains(&v);
                if opened && inside(x) && inside(y) {
                    let _ = to_engine.send(Task::Hit(page, x, y));
                }
            }
            Msg::Found(target) => match target {
                Some(Target::Url(url)) => {
                    if let Some(url) = safe_link(&url) {
                        sink(Event::Link(url));
                    }
                }
                Some(Target::Page(page)) => sink(Event::Goto(page)),
                None => {}
            },
            Msg::Opened(Ok(facts)) => {
                opened = true;
                sink(Event::Opened(facts));
            }
            Msg::Opened(Err(refusal)) => {
                sink(Event::Failed(refusal));
                return;
            }
            Msg::Drawn(id, result) => {
                if drawing.as_ref().is_some_and(|d| d.id == id) {
                    let draw = drawing.take().expect("checked above");
                    if !draw.dropped {
                        match result {
                            Ok(frame) => sink(Event::Frame(frame)),
                            Err(Refusal::Cancelled) => {}
                            Err(refusal) => sink(Event::PageFailed(refusal)),
                        }
                    }
                }
            }
        }
        if opened && drawing.is_none() {
            if let Some(view) = pending.take() {
                next_id += 1;
                let cancel = Arc::new(AtomicBool::new(false));
                if to_engine.send(Task::Draw(next_id, view, cancel.clone())).is_err() {
                    sink(Event::Failed(Refusal::Unreadable));
                    return;
                }
                drawing = Some(Draw { id: next_id, cancel, deadline: Some(Instant::now() + deadlines.draw), dropped: false });
            }
        }
    }
}

/// The most pictures one printed file gets, and how long making them may take.
pub const PRINT_PAGES: usize = 30;
pub const PRINT_TIMEOUT: Duration = Duration::from_secs(60);

/// Every page of a file as a picture, for printing: pages at paper width,
/// a sheet as the screens that cover its rows. Stops at [`PRINT_PAGES`]
/// pictures or [`PRINT_TIMEOUT`]; the flag says pages were left out. Runs on
/// a thread of its own with the room the engines need; call it off the UI
/// thread.
pub fn print_pictures(kind: Kind, name: &str, bytes: Vec<u8>) -> Result<(Vec<Frame>, bool), Refusal> {
    print_pictures_with(Box::new(engines::open), kind, name, bytes)
}

pub fn print_pictures_with(
    opener: Opener,
    kind: Kind,
    name: &str,
    bytes: Vec<u8>,
) -> Result<(Vec<Frame>, bool), Refusal> {
    let name = name.to_owned();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let (tx, rx) = mpsc::channel();
    std::thread::Builder::new()
        .name("viewer-print".into())
        .stack_size(8 << 20)
        .spawn(move || {
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                let mut engine = opener(kind, &name, bytes)?;
                paint_all(engine.as_mut(), &stop)
            }))
            .unwrap_or(Err(Refusal::Unreadable));
            let _ = tx.send(done);
        })
        .map_err(|_| Refusal::Unreadable)?;
    match rx.recv_timeout(PRINT_TIMEOUT + OPEN_TIMEOUT) {
        Ok(done) => done,
        Err(_) => {
            cancel.store(true, Ordering::Relaxed);
            Err(Refusal::TooSlow)
        }
    }
}

fn paint_all(engine: &mut dyn Engine, cancel: &AtomicBool) -> Result<(Vec<Frame>, bool), Refusal> {
    let facts = engine.facts();
    let started = Instant::now();
    let mut out = Vec::new();
    let mut left_out = facts.partial;
    // A page 1240 pixels wide: A4 at 150 dots to the inch.
    let mut view =
        View { page: 0, width: 1240.0, height: 1754.0, scale: 1.0, zoom: 1.0, scroll_x: 0.0, scroll_y: 0.0, dark: false, serial: 0 };
    'pages: for page in 0..facts.pages {
        view.page = page;
        view.scroll_y = 0.0;
        let mut last = -1.0f64;
        loop {
            if out.len() >= PRINT_PAGES || started.elapsed() > PRINT_TIMEOUT || cancel.load(Ordering::Relaxed) {
                left_out = true;
                break 'pages;
            }
            let frame = engine.draw(&view, cancel)?;
            if !facts.grid {
                left_out |= frame.partial;
                out.push(frame);
                break;
            }
            // A sheet: one screen after another down its rows, until the
            // engine stops moving because the last row is in view.
            if frame.scroll_y <= last + 0.5 {
                break;
            }
            last = frame.scroll_y;
            let reached_end = frame.scroll_y + 0.5 < view.scroll_y;
            left_out |= frame.partial;
            out.push(frame);
            if reached_end {
                break;
            }
            view.scroll_y = last + (view.height as f64 - 120.0);
        }
    }
    if out.is_empty() {
        return Err(Refusal::Unreadable);
    }
    Ok((out, left_out))
}

#[cfg(test)]
mod tests;
