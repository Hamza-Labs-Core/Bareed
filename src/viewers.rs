//! Attachments shown inside Bareed: documents, spreadsheets, presentations,
//! PDFs and drawings, drawn by the Maktab engines (Nosos, Jadawel, Shara2e7,
//! Wathaeq, Rosoom) into pictures the reading pane shows, and pictures.
//!
//! Nothing here touches the disk, the network or the browser. A file's
//! bytes come from the stored message and go to an engine in a process of
//! its own ([`child`]), which Bareed can end at any moment; only finished
//! pictures and a few facts (page count, sheet names) come back. A file that is too large, too slow or unreadable is refused
//! with one plain sentence, and the reading pane offers Save instead.
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, Mutex, OnceLock};
use std::time::{Duration, Instant};

pub mod child;
pub mod engines;
#[cfg(windows)]
mod leftovers;
pub mod msg;
pub mod open_formats;
pub mod reading;
pub mod text;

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
/// The memory an open file is counted as using: this much for the engine
/// process itself, and this many times the file's size for what the engine
/// builds from it. There is no limit on how many files are open, only on
/// what they come to: see [`memory_limit`].
pub const ENGINE_WEIGHT: u64 = 48 << 20;
pub const FILE_WEIGHT: u64 = 6;
/// The least all open files together may be counted as using.
pub const MIN_MEMORY_LIMIT: u64 = 1 << 30;
/// The most text one selection copies, and the most places one search lists.
pub const TEXT_LIMIT: usize = 4 << 20;
pub const FIND_LIMIT: usize = 1000;
/// How long selecting or searching may take before it stops with what it has.
pub const TEXT_TIMEOUT: Duration = Duration::from_secs(5);

/// The families of file Bareed shows, one per engine.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Document,
    Sheet,
    Slides,
    Pdf,
    Drawing,
    Picture,
    /// Plain text, a web page or a saved message: shown as pages of text.
    Text,
}

/// The extensions Bareed shows. A macro-enabled Office file is shown as
/// the file it is without its macros, which are never run: Bareed has
/// nothing that could run them. Legacy Office files (.doc, .xls, .ppt) are
/// not here: they stay save-only.
const EXTENSIONS: &[(&str, Kind)] = &[
    ("docx", Kind::Document),
    ("docm", Kind::Document),
    ("odt", Kind::Document),
    ("ott", Kind::Text),
    ("fodt", Kind::Text),
    ("xlsx", Kind::Sheet),
    ("xlsm", Kind::Sheet),
    ("ods", Kind::Sheet),
    ("ots", Kind::Text),
    ("fods", Kind::Text),
    ("csv", Kind::Sheet),
    ("tsv", Kind::Sheet),
    ("pptx", Kind::Slides),
    ("pptm", Kind::Slides),
    ("odp", Kind::Slides),
    ("otp", Kind::Text),
    ("fodp", Kind::Text),
    ("pdf", Kind::Pdf),
    ("drawio", Kind::Drawing),
    ("vsdx", Kind::Drawing),
    ("odg", Kind::Drawing),
    ("otg", Kind::Text),
    ("fodg", Kind::Text),
    ("svg", Kind::Drawing),
    ("epub", Kind::Text),
    ("png", Kind::Picture),
    ("jpg", Kind::Picture),
    ("jpeg", Kind::Picture),
    ("gif", Kind::Picture),
    ("webp", Kind::Picture),
    ("txt", Kind::Text),
    ("md", Kind::Text),
    ("markdown", Kind::Text),
    ("html", Kind::Text),
    ("htm", Kind::Text),
    ("xfdf", Kind::Text),
    ("eml", Kind::Text),
    ("mbox", Kind::Text),
    ("ics", Kind::Text),
    ("vcf", Kind::Text),
    ("msg", Kind::Text),
    ("rtf", Kind::Text),
];

/// The extensions of Office files that may hold macros.
const WITH_MACROS: &[&str] = &["docm", "xlsm", "pptm"];

/// True for a file whose name says it may hold macros. Bareed shows such a
/// file without them, and says so.
pub fn has_macros(name: &str) -> bool {
    WITH_MACROS.contains(&crate::attachments::extension(name).as_str())
}

/// The name an engine reads a file under: a macro-enabled Office file is
/// read as the same file without macros.
pub fn plain_name(name: &str) -> String {
    let ext = crate::attachments::extension(name);
    let plain = match ext.as_str() {
        "docm" => "docx",
        "xlsm" => "xlsx",
        "pptm" => "pptx",
        _ => return name.to_owned(),
    };
    // Only the extension changes; a name whose last letters are not the
    // extension itself (it was made safe) is read under a plain one.
    let dotted = format!(".{ext}");
    match name.len().checked_sub(dotted.len()).filter(|&at| name.is_char_boundary(at)) {
        Some(at) if name[at..].eq_ignore_ascii_case(&dotted) => format!("{}.{plain}", &name[..at]),
        _ => format!("file.{plain}"),
    }
}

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
    /// The files open already come to [`memory_limit`].
    Busy,
    /// The process that would read the file could not be started, or could
    /// not be shut in. It was not given the file.
    Unsealed,
    /// Not damaged, but there is more in it than the engine reads: too many
    /// rows, parts or layers.
    TooMuch,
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
            Refusal::Unsealed => crate::i18n::tr(
                "Bareed couldn't set up a safe place to open this file, so it didn't open it. Save it to use it.",
            )
            .into(),
            Refusal::TooMuch => {
                crate::i18n::tr("There is too much in this file to show it in Bareed. Save it to use it.").into()
            }
            Refusal::Busy => {
                crate::i18n::tr("There isn't enough memory to show another file. Close one of the open files first.").into()
            }
        }
    }
}

/// The kind of a file, from its name and its first bytes. The name chooses
/// the kind and the contents must agree with it: a ZIP for the Office and
/// OpenDocument formats, a PDF header for a PDF, a compound file for a
/// message saved by Outlook, text or XML for the rest.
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
        "docx" | "xlsx" | "pptx" | "docm" | "xlsm" | "pptm" | "vsdx" | "odt" | "ods" | "odp" | "odg" | "ott"
        | "ots" | "otp" | "otg" | "epub" => zip,
        "rtf" => bytes.starts_with(b"{\\rtf"),
        "csv" | "tsv" | "txt" | "md" | "markdown" | "html" | "htm" | "eml" => !zip && !pdf && text_like(bytes),
        "mbox" => !zip && !pdf && bytes.starts_with(b"From "),
        "ics" => !zip && !pdf && text_like(bytes) && starts_with_ascii_marker(bytes, b"BEGIN:VCALENDAR"),
        "vcf" => !zip && !pdf && text_like(bytes) && starts_with_ascii_marker(bytes, b"BEGIN:VCARD"),
        "msg" => msg::looks_like(bytes),
        "drawio" | "svg" | "fodt" | "fods" | "fodp" | "fodg" | "xfdf" => !zip && markup_like(bytes),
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
        if ext == "epub" {
            if zip_mimetype(bytes) != Some(Ok(b"application/epub+zip".as_slice())) {
                return Err(Refusal::Mismatch);
            }
            return Ok(Kind::Text);
        }
        match (open_document(bytes), ext.as_str()) {
            (Some(found), _) => kind = found?,
            // An OpenDocument name on a ZIP that does not say what it is.
            (None, "odt" | "ods" | "odp" | "odg" | "ott" | "ots" | "otp" | "otg") => return Err(Refusal::Mismatch),
            (None, _) => {}
        }
        if bytes.len() as u64 > kind.max_bytes() {
            return Err(Refusal::TooLarge(kind.max_bytes()));
        }
    }
    Ok(kind)
}

/// Reads the first stored `mimetype` entry of a ZIP package, if present.
fn zip_mimetype(bytes: &[u8]) -> Option<Result<&[u8], Refusal>> {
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
    Some(Ok(kind))
}

/// What an OpenDocument package says it is: its first entry is `mimetype`,
/// stored without compression. `None` for any other ZIP.
fn open_document(bytes: &[u8]) -> Option<Result<Kind, Refusal>> {
    let kind = match zip_mimetype(bytes)? {
        Ok(k) => k,
        Err(e) => return Some(Err(e)),
    };
    Some(match kind {
        b"application/vnd.oasis.opendocument.text" => Ok(Kind::Document),
        b"application/vnd.oasis.opendocument.spreadsheet" => Ok(Kind::Sheet),
        b"application/vnd.oasis.opendocument.presentation" => Ok(Kind::Slides),
        b"application/vnd.oasis.opendocument.graphics" => Ok(Kind::Drawing),
        b"application/vnd.oasis.opendocument.text-template"
        | b"application/vnd.oasis.opendocument.spreadsheet-template"
        | b"application/vnd.oasis.opendocument.presentation-template"
        | b"application/vnd.oasis.opendocument.graphics-template" => Ok(Kind::Text),
        _ => Err(Refusal::Mismatch),
    })
}

/// True if `bytes` (after optional UTF-8 BOM and ASCII whitespace) starts with
/// `marker` (case-insensitive).
fn starts_with_ascii_marker(bytes: &[u8], marker: &[u8]) -> bool {
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(bytes);
    let pos = bytes.iter().take(4096).position(|b| !b.is_ascii_whitespace()).unwrap_or(bytes.len());
    bytes.get(pos..pos + marker.len()).is_some_and(|w| w.eq_ignore_ascii_case(marker))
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

/// A character that shows nothing or changes the order of what is shown:
/// control and format characters (the direction overrides and isolates, the
/// zero-width ones, the byte-order mark and the rest), and white space.
fn hidden(c: char) -> bool {
    c.is_control()
        || c.is_whitespace()
        || matches!(
            c as u32,
            0x00AD
                | 0x0600..=0x0605
                | 0x061C
                | 0x06DD
                | 0x070F
                | 0x0890..=0x0891
                | 0x08E2
                | 0x180E
                | 0x200B..=0x200F
                | 0x202A..=0x202E
                | 0x2060..=0x206F
                | 0xFEFF
                | 0xFFF9..=0xFFFB
                | 0x110BD
                | 0x110CD
                | 0x13430..=0x1343F
                | 0x1BCA0..=0x1BCA3
                | 0x1D173..=0x1D17A
                | 0xE0000..=0xE007F
        )
}

/// An address Bareed may offer to open: one that passes the check every link
/// in Bareed passes before it opens, written out again the way it would
/// open so that this is what the reader is shown. On top of that check,
/// nothing that hides or reorders text may be in it, and a mail address has
/// to say something. Everything else in a file (file paths, scripts, other
/// programs' schemes) is never offered.
pub fn safe_link(url: &str) -> Option<String> {
    let url = url.trim();
    if url.is_empty() || url.len() > crate::rich::MAX_LINK || url.chars().any(hidden) {
        return None;
    }
    // Written into files as they are, and refused by what opens a link.
    let encoded: String = url
        .chars()
        .map(|c| {
            if matches!(c, '"' | '<' | '>' | '\\' | '^' | '`' | '{' | '|' | '}') {
                format!("%{:02X}", c as u32)
            } else {
                c.into()
            }
        })
        .collect();
    let clean = crate::provider::net::clean_link(&encoded).ok()?;
    (clean != "mailto:" && clean.is_ascii() && !clean.chars().any(hidden)).then_some(clean)
}

/// Where a [`safe_link`] address goes, to show on a line of its own: the
/// site of a web address, the people of a mail address.
pub fn link_host(url: &str) -> String {
    let Ok(parsed) = url::Url::parse(url) else { return String::new() };
    match parsed.scheme() {
        "mailto" => parsed.path().to_owned(),
        _ => parsed.host_str().unwrap_or_default().to_owned(),
    }
}

/// A point of a page: `x` and `y` run from 0 to 1 across and down it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Spot {
    pub page: usize,
    pub x: f32,
    pub y: f32,
}

/// A box on a page, in the same fractions: a stretch of selected or found text.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Mark {
    pub page: usize,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

/// Text the reader selected: where it is, and the text itself.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Selection {
    pub marks: Vec<Mark>,
    pub text: String,
    /// The asker's number for this selection.
    pub serial: u64,
}

/// The places a search found, in reading order: the boxes of each.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Found {
    pub hits: Vec<Vec<Mark>>,
    /// There are more places than [`FIND_LIMIT`], or the search ran out of time.
    pub more: bool,
    /// The asker's number for this search.
    pub serial: u64,
}

/// The gap between pages stacked in the pane, and above the first.
pub const PAGE_GAP: f32 = 12.0;
/// The most pages pictures are kept for at once.
pub const MAX_LEAVES_IN_VIEW: usize = 12;

/// One page's place in the column the pane scrolls.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Leaf {
    pub page: usize,
    pub y: f32,
    pub height: f32,
}

/// Pages of the given sizes, each `width` wide, stacked down a column; and
/// the column's height.
pub fn stack(sizes: &[(f32, f32)], width: f32) -> (Vec<Leaf>, f32) {
    let mut y = PAGE_GAP;
    let mut leaves = Vec::with_capacity(sizes.len());
    for (page, (w, h)) in sizes.iter().enumerate() {
        let sane = w.is_finite() && h.is_finite() && *w >= 1.0 && *h >= 1.0 && width.is_finite();
        let height = if sane { (width * h / w).max(1.0) } else { width.max(1.0) };
        leaves.push(Leaf { page, y, height });
        y += height + PAGE_GAP;
    }
    (leaves, y)
}

/// The leaf at a height in the column: the one it falls in or, in a gap,
/// the one above the gap.
pub fn leaf_at(leaves: &[Leaf], y: f32) -> usize {
    leaves.partition_point(|leaf| leaf.y + leaf.height + PAGE_GAP <= y).min(leaves.len().saturating_sub(1))
}

/// The leaves worth having pictures of: those in view and one on each side,
/// never more than [`MAX_LEAVES_IN_VIEW`]. Pictures of the rest are let go.
pub fn in_view(leaves: &[Leaf], top: f32, height: f32) -> std::ops::Range<usize> {
    if leaves.is_empty() || !top.is_finite() || !height.is_finite() {
        return 0..0;
    }
    let first = leaf_at(leaves, top).saturating_sub(1);
    let last = (leaf_at(leaves, top + height.max(1.0)) + 2).min(leaves.len());
    first..last.min(first + MAX_LEAVES_IN_VIEW)
}

/// The point of a page under a point of the column, where `x` runs from the
/// pages' left edge. A point off the pages is the nearest point on one.
pub fn spot(leaves: &[Leaf], width: f32, x: f32, y: f32) -> Option<Spot> {
    if !x.is_finite() || !y.is_finite() || !width.is_finite() || width < 1.0 {
        return None;
    }
    let leaf = leaves.get(leaf_at(leaves, y))?;
    Some(Spot {
        page: leaf.page,
        x: (x / width).clamp(0.0, 1.0),
        y: ((y - leaf.y) / leaf.height.max(1.0)).clamp(0.0, 1.0),
    })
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
    /// The size of every page, in its own units, where the pages are read
    /// one under another (a document, a PDF). Empty where one page, slide
    /// or sheet is shown at a time.
    pub sizes: Vec<(f32, f32)>,
    /// Text in the file can be selected and searched.
    pub text: bool,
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
    /// The text between two points, and the boxes that cover it. Stops
    /// early, with what it has, once `cancel` is set or past its limits.
    fn select(&self, _from: Spot, _to: Spot, _cancel: &AtomicBool) -> (Vec<Mark>, String) {
        (Vec::new(), String::new())
    }
    /// Every place the words are found, in reading order, and whether
    /// there are more than it lists.
    fn find(&self, _query: &str, _cancel: &AtomicBool) -> (Vec<Vec<Mark>>, bool) {
        (Vec::new(), false)
    }
    /// All the words of the file, for the search, and what they lack. See
    /// [`reading`].
    fn words(&self, _cancel: &AtomicBool) -> Result<(String, reading::Rest), Refusal> {
        Ok((String::new(), reading::Rest::All))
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
    /// The text of the newest selection asked for.
    Selected(Selection),
    /// What the newest search asked for found.
    Found(Found),
}

enum Msg {
    Show(View),
    Hit(usize, f32, f32),
    Select(Spot, Spot, u64),
    Find(String, u64),
    Close,
    Opened(Result<Facts, Refusal>),
    /// The engine has started on this draw: its clock runs from now.
    Begun(u64),
    Drawn(u64, Result<Frame, Refusal>),
    /// What is at the point asked about, and which asking this answers.
    Linked(u64, Option<Target>),
    Selected(Selection),
    Found(Found),
}

/// Something asked of the file's text.
enum Ask {
    Select(Spot, Spot, u64),
    Find(String, u64),
}

/// What the engine thread is asked to do.
enum Task {
    Draw(u64, View, Arc<AtomicBool>),
    Hit(u64, usize, f32, f32),
    Text(Ask, Arc<AtomicBool>),
}

/// What an open file of this size is counted as using.
pub fn weight(bytes: u64) -> u64 {
    ENGINE_WEIGHT.saturating_add(bytes.saturating_mul(FILE_WEIGHT))
}

/// What all open files together may be counted as using on a computer with
/// this much memory: a quarter of it, and never less than
/// [`MIN_MEMORY_LIMIT`].
pub fn memory_limit(physical: Option<u64>) -> u64 {
    physical.map_or(MIN_MEMORY_LIMIT, |all| (all / 4).max(MIN_MEMORY_LIMIT))
}

/// Room for open files, by what they are counted as using. A file that does
/// not fit waits a moment for room, then is refused. One file alone always
/// fits.
pub struct Room {
    limit: u64,
    wait: Duration,
    used: Mutex<u64>,
    freed: Condvar,
}

static ENGINES: OnceLock<Room> = OnceLock::new();

fn engines_room() -> &'static Room {
    ENGINES.get_or_init(|| Room::new(memory_limit(child::physical_memory()), Duration::from_secs(2)))
}

/// Whether a file is being shown or printed now.
pub fn any_open() -> bool {
    engines_room().busy()
}

impl Room {
    pub const fn new(limit: u64, wait: Duration) -> Room {
        Room { limit, wait, used: Mutex::new(0), freed: Condvar::new() }
    }

    /// Takes room for a file, waiting up to `wait` for it to come free: a
    /// preview that was just closed gives its room up a moment later.
    fn enter(&'static self, weight: u64) -> Option<Pass> {
        let until = Instant::now() + self.wait;
        let mut used = self.used.lock().unwrap_or_else(|e| e.into_inner());
        while *used > 0 && used.saturating_add(weight) > self.limit {
            let left = until.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return None;
            }
            used = self.freed.wait_timeout(used, left).unwrap_or_else(|e| e.into_inner()).0;
        }
        *used = used.saturating_add(weight);
        Some(Pass { room: self, weight })
    }

    /// Whether any file is open now.
    fn busy(&self) -> bool {
        *self.used.lock().unwrap_or_else(|e| e.into_inner()) > 0
    }

    /// What the files open now are counted as using.
    #[cfg(test)]
    pub fn used(&self) -> u64 {
        *self.used.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// A file's room, given back when its engine has ended.
struct Pass {
    room: &'static Room,
    weight: u64,
}

impl Drop for Pass {
    fn drop(&mut self) {
        let mut used = self.room.used.lock().unwrap_or_else(|e| e.into_inner());
        *used = used.saturating_sub(self.weight);
        self.room.freed.notify_all();
    }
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

/// One file being shown. The parsed file lives in an engine process, with
/// a thread here that speaks to it; a second thread hands over the newest
/// view asked for, one at a time, and watches the clock. Dropping the
/// session ends all three: the engine process is killed, whatever it is
/// doing.
pub struct Session {
    tx: mpsc::Sender<Msg>,
    /// Set when the reader closes the file, also while it is still waiting
    /// for a place or being opened.
    closed: Arc<AtomicBool>,
}

impl Session {
    /// Opens `bytes` as `kind` with the Maktab engines, in an engine process
    /// of its own. `sink` is called on a background thread with what happens.
    pub fn start(kind: Kind, name: String, bytes: Vec<u8>, sink: impl Fn(Event) + Send + 'static) -> Session {
        let closed = Arc::new(AtomicBool::new(false));
        let opener = child::opener(child::Options::new(closed.clone()));
        Self::start_in(Some(engines_room()), opener, Deadlines::default(), closed, kind, name, bytes, sink)
    }

    /// As [`Session::start`], with the engine and the deadlines given, and
    /// no limit on how many files are open.
    pub fn start_with(
        opener: Opener,
        deadlines: Deadlines,
        kind: Kind,
        name: String,
        bytes: Vec<u8>,
        sink: impl Fn(Event) + Send + 'static,
    ) -> Session {
        Self::start_in(None, opener, deadlines, Arc::new(AtomicBool::new(false)), kind, name, bytes, sink)
    }

    /// As [`Session::start_with`], taking room in `room` first. `closed` is
    /// set when the session is dropped, for an opener that watches it.
    #[allow(clippy::too_many_arguments)]
    pub fn start_in(
        room: Option<&'static Room>,
        opener: Opener,
        deadlines: Deadlines,
        closed: Arc<AtomicBool>,
        kind: Kind,
        name: String,
        bytes: Vec<u8>,
        sink: impl Fn(Event) + Send + 'static,
    ) -> Session {
        let (tx, rx) = mpsc::channel::<Msg>();
        let (to_engine, from_session) = mpsc::channel::<Task>();
        let engine_tx = tx.clone();
        let shut = closed.clone();
        let spawned = std::thread::Builder::new().name("viewer-engine".into()).stack_size(8 << 20).spawn(move || {
            // Declared before the engine, so given back after the engine has ended.
            let _pass = match room {
                None => None,
                Some(room) => {
                    let Some(pass) = room.enter(weight(bytes.len() as u64)) else {
                        let _ = engine_tx.send(Msg::Opened(Err(Refusal::Busy)));
                        return;
                    };
                    // Closed while it waited: the room goes straight back.
                    if shut.load(Ordering::Relaxed) {
                        return;
                    }
                    Some(pass)
                }
            };
            // Closed before the engine was asked: nothing is opened.
            if shut.load(Ordering::Relaxed) {
                return;
            }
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
                        if engine_tx.send(Msg::Begun(id)).is_err() {
                            return;
                        }
                        let drawn =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.draw(&view, &cancel)))
                                .unwrap_or_else(|_| {
                                    tracing::warn!("an attachment engine panicked while drawing a page");
                                    Err(Refusal::Unreadable)
                                });
                        Msg::Drawn(id, drawn)
                    }
                    Task::Hit(id, page, x, y) => Msg::Linked(
                        id,
                        std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.link(page, x, y)))
                            .unwrap_or(None),
                    ),
                    Task::Text(Ask::Select(from, to, serial), cancel) => {
                        let (marks, text) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.select(from, to, &cancel)))
                                .unwrap_or_default();
                        Msg::Selected(Selection { marks, text, serial })
                    }
                    Task::Text(Ask::Find(query, serial), cancel) => {
                        let (hits, more) =
                            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| engine.find(&query, &cancel)))
                                .unwrap_or_default();
                        Msg::Found(Found { hits, more, serial })
                    }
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
        Session { tx, closed }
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

    /// Asks for the text between two points. Only the newest selection
    /// asked for is answered, as [`Event::Selected`] with this `serial`.
    pub fn select(&self, from: Spot, to: Spot, serial: u64) {
        let _ = self.tx.send(Msg::Select(from, to, serial));
    }

    /// Asks where the words are in the file. Only the newest search asked
    /// for is answered, as [`Event::Found`] with this `serial`.
    pub fn find(&self, query: String, serial: u64) {
        let _ = self.tx.send(Msg::Find(query, serial));
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        self.closed.store(true, Ordering::Relaxed);
        let _ = self.tx.send(Msg::Close);
    }
}

struct Draw {
    id: u64,
    cancel: Arc<AtomicBool>,
    /// `None` until the engine starts on it, and again once it ran out of
    /// time and was told to stop. Time spent waiting behind a search or a
    /// selection is not the page's.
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
    let inside = |v: f32| v.is_finite() && (0.0..=1.0).contains(&v);
    let open_by = Instant::now() + deadlines.open;
    let mut opened = false;
    let mut pending: Option<View> = None;
    let mut drawing: Option<Draw> = None;
    let mut next_id = 0u64;
    // The newest point asked about. An answer to an older one is dropped:
    // the reader has clicked somewhere else since.
    let mut asked = 0u64;
    // The text task the engine has, if any (and whether it is a search),
    // and the newest selection and search that wait behind it.
    let mut reading: Option<(bool, Arc<AtomicBool>)> = None;
    let mut select: Option<Ask> = None;
    let mut find: Option<Ask> = None;
    loop {
        let deadline = if opened { drawing.as_ref().and_then(|d| d.deadline) } else { Some(open_by) };
        let msg = match deadline {
            Some(at) => match rx.recv_timeout(at.saturating_duration_since(Instant::now())) {
                Ok(msg) => msg,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if !opened {
                        // The engine process is ended by its own clock, and
                        // with this session.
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
                if let Some((_, cancel)) = &reading {
                    cancel.store(true, Ordering::Relaxed);
                }
                return;
            }
            Msg::Select(from, to, serial) => {
                if inside(from.x) && inside(from.y) && inside(to.x) && inside(to.y) {
                    select = Some(Ask::Select(from, to, serial));
                    if let Some((false, cancel)) = &reading {
                        cancel.store(true, Ordering::Relaxed);
                    }
                }
            }
            Msg::Find(query, serial) => {
                find = Some(Ask::Find(query, serial));
                if let Some((true, cancel)) = &reading {
                    cancel.store(true, Ordering::Relaxed);
                }
            }
            Msg::Selected(selection) => {
                if reading.take().is_some_and(|(_, cancel)| !cancel.load(Ordering::Relaxed)) {
                    sink(Event::Selected(selection));
                }
            }
            Msg::Found(found) => {
                if reading.take().is_some_and(|(_, cancel)| !cancel.load(Ordering::Relaxed)) {
                    sink(Event::Found(found));
                }
            }
            Msg::Show(view) => {
                pending = Some(view);
                if let Some(draw) = drawing.as_mut() {
                    draw.cancel.store(true, Ordering::Relaxed);
                    draw.dropped = true;
                }
            }
            Msg::Hit(page, x, y) => {
                asked += 1;
                if opened && inside(x) && inside(y) {
                    let _ = to_engine.send(Task::Hit(asked, page, x, y));
                }
            }
            Msg::Begun(id) => {
                if let Some(draw) = drawing.as_mut().filter(|draw| draw.id == id) {
                    draw.deadline = Some(Instant::now() + deadlines.draw);
                }
            }
            Msg::Linked(id, _) if id != asked => {}
            Msg::Linked(_, target) => match target {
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
                drawing = Some(Draw { id: next_id, cancel, deadline: None, dropped: false });
            }
        }
        if opened && reading.is_none() {
            if let Some(ask) = select.take().or_else(|| find.take()) {
                let search = matches!(ask, Ask::Find(..));
                let cancel = Arc::new(AtomicBool::new(false));
                if to_engine.send(Task::Text(ask, cancel.clone())).is_ok() {
                    reading = Some((search, cancel));
                }
            }
        }
    }
}

/// The most pictures a print view of a file gets, and how long making them
/// may take.
pub const PRINT_PAGES: usize = 30;
pub const PRINT_TIMEOUT: Duration = Duration::from_secs(60);
/// The same for a file sent straight to the printer, a page at a time.
pub const QUICK_PRINT_PAGES: usize = 500;
pub const QUICK_PRINT_TIMEOUT: Duration = Duration::from_secs(600);

/// An opener for a file nobody can close: it is drawn in an engine process
/// of its own all the same, ended when the drawing is done or out of time.
fn own_process() -> Opener {
    child::opener(child::Options::new(Arc::new(AtomicBool::new(false))))
}

/// Every page of a file as a picture, for a print view: pages at paper
/// width, a sheet as the screens that cover its rows. Stops at
/// [`PRINT_PAGES`] pictures or [`PRINT_TIMEOUT`]; the flag says pages were
/// left out. Call it off the UI thread.
pub fn print_pictures(kind: Kind, name: &str, bytes: Vec<u8>) -> Result<(Vec<Frame>, bool), Refusal> {
    pictures_in(Some(engines_room()), own_process(), kind, name, bytes)
}

pub fn print_pictures_with(
    opener: Opener,
    kind: Kind,
    name: &str,
    bytes: Vec<u8>,
) -> Result<(Vec<Frame>, bool), Refusal> {
    pictures_in(None, opener, kind, name, bytes)
}

fn pictures_in(
    room: Option<&'static Room>,
    opener: Opener,
    kind: Kind,
    name: &str,
    bytes: Vec<u8>,
) -> Result<(Vec<Frame>, bool), Refusal> {
    let pages = Arc::new(Mutex::new(Vec::new()));
    let kept = pages.clone();
    let (_, left_out) = print_in(room, opener, kind, name, bytes, PRINT_PAGES, PRINT_TIMEOUT, move |frame| {
        kept.lock().unwrap_or_else(|e| e.into_inner()).push(frame);
        true
    })?;
    let pages = std::mem::take(&mut *pages.lock().unwrap_or_else(|e| e.into_inner()));
    Ok((pages, left_out))
}

/// Draws a file a page at a time and hands each picture to `each` as soon
/// as it is made, so that only one page is held at once. `each` says
/// whether to go on. Gives the number of pictures made and whether pages
/// were left out: past the page limit or the time allowed, or because
/// `each` stopped. Runs on a thread of its own with the room the engines
/// need; call it off the UI thread. The file takes room among the open
/// files like one being shown, and is refused as [`Refusal::Busy`] if
/// there is none.
pub fn print_each(
    kind: Kind,
    name: &str,
    bytes: Vec<u8>,
    each: impl FnMut(Frame) -> bool + Send + 'static,
) -> Result<(usize, bool), Refusal> {
    print_in(Some(engines_room()), own_process(), kind, name, bytes, QUICK_PRINT_PAGES, QUICK_PRINT_TIMEOUT, each)
}

/// Print threads that have not ended. One that is stuck in an engine is
/// still counted after its caller has given up on it.
static PRINT_RUNS: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);

/// True while a file is being drawn for the printer, also by a thread
/// whose caller stopped waiting: a new print would only add to it.
pub fn printing() -> bool {
    PRINT_RUNS.load(Ordering::SeqCst) > 0
}

/// One print thread's time: counted from before it starts until it ends,
/// however it ends.
pub(crate) struct PrintRun;

impl PrintRun {
    pub(crate) fn begin() -> PrintRun {
        PRINT_RUNS.fetch_add(1, Ordering::SeqCst);
        PrintRun
    }
}

impl Drop for PrintRun {
    fn drop(&mut self) {
        PRINT_RUNS.fetch_sub(1, Ordering::SeqCst);
    }
}

pub fn print_each_with(
    opener: Opener,
    kind: Kind,
    name: &str,
    bytes: Vec<u8>,
    limit: usize,
    budget: Duration,
    each: impl FnMut(Frame) -> bool + Send + 'static,
) -> Result<(usize, bool), Refusal> {
    print_in(None, opener, kind, name, bytes, limit, budget, each)
}

#[allow(clippy::too_many_arguments)]
fn print_in(
    room: Option<&'static Room>,
    opener: Opener,
    kind: Kind,
    name: &str,
    bytes: Vec<u8>,
    limit: usize,
    budget: Duration,
    mut each: impl FnMut(Frame) -> bool + Send + 'static,
) -> Result<(usize, bool), Refusal> {
    let name = name.to_owned();
    let cancel = Arc::new(AtomicBool::new(false));
    let stop = cancel.clone();
    let (tx, rx) = mpsc::channel();
    let run = PrintRun::begin();
    std::thread::Builder::new()
        .name("viewer-print".into())
        .stack_size(8 << 20)
        .spawn(move || {
            let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                // Declared before the engine, so given back after it has ended.
                let _pass = match room {
                    None => None,
                    Some(room) => Some(room.enter(weight(bytes.len() as u64)).ok_or(Refusal::Busy)?),
                };
                let mut engine = opener(kind, &name, bytes)?;
                paint_all(engine.as_mut(), &stop, limit, budget, &mut each)
            }))
            .unwrap_or(Err(Refusal::Unreadable));
            // Over before the caller hears: its next print is not turned away.
            drop(run);
            let _ = tx.send(done);
        })
        .map_err(|_| Refusal::Unreadable)?;
    match rx.recv_timeout(budget + OPEN_TIMEOUT + DRAW_TIMEOUT) {
        Ok(done) => done,
        Err(_) => {
            cancel.store(true, Ordering::Relaxed);
            Err(Refusal::TooSlow)
        }
    }
}

fn paint_all(
    engine: &mut dyn Engine,
    cancel: &AtomicBool,
    limit: usize,
    budget: Duration,
    each: &mut dyn FnMut(Frame) -> bool,
) -> Result<(usize, bool), Refusal> {
    let facts = engine.facts();
    let started = Instant::now();
    let mut made = 0usize;
    let mut left_out = facts.partial;
    // A page 1240 pixels wide: A4 at 150 dots to the inch.
    let mut view =
        View { page: 0, width: 1240.0, height: 1754.0, scale: 1.0, zoom: 1.0, scroll_x: 0.0, scroll_y: 0.0, dark: false, serial: 0 };
    'pages: for page in 0..facts.pages {
        view.page = page;
        view.scroll_y = 0.0;
        let mut last = -1.0f64;
        loop {
            if made >= limit || started.elapsed() > budget || cancel.load(Ordering::Relaxed) {
                left_out = true;
                break 'pages;
            }
            let frame = engine.draw(&view, cancel)?;
            if !facts.grid {
                left_out |= frame.partial;
                made += 1;
                if !each(frame) {
                    left_out = true;
                    break 'pages;
                }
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
            made += 1;
            if !each(frame) {
                left_out = true;
                break 'pages;
            }
            if reached_end {
                break;
            }
            view.scroll_y = last + (view.height as f64 - 120.0);
        }
    }
    if made == 0 {
        return Err(Refusal::Unreadable);
    }
    Ok((made, left_out))
}

#[cfg(test)]
mod tests;
