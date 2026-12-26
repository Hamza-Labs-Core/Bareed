//! The Maktab engines behind [`super::Session`]: one small adapter each.
//! Only the engines' GUI-free `core` crates and CPU `render` crates are
//! used. Each parses bytes in memory under its own attachment limits, lays
//! pages out and paints them into pixels. None of them fetches anything,
//! runs a script or a macro, or opens a link: what a file refers to outside
//! itself stays a string nobody reads. The one thing they read besides the
//! file is fonts: the ones they carry and, for text in an SVG drawing
//! (Rosoom), the fonts installed on this computer.
use super::{
    raster, Engine, Facts, Frame, Kind, Mark, Refusal, Spot, Target, View, FIND_LIMIT, MAX_BYTES, MAX_PIXELS,
    TEXT_LIMIT, TEXT_TIMEOUT,
};
use super::reading::{Rest, Words};
use std::ops::Range;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

/// Opens a file of a kind with its engine.
pub fn open(kind: Kind, name: &str, bytes: Vec<u8>) -> Result<Box<dyn Engine>, Refusal> {
    // Macros are not read, let alone run: the file is read as the same
    // kind of file without them.
    let name = &super::plain_name(name);
    Ok(match kind {
        Kind::Document => Box::new(Document::open(&bytes)?),
        Kind::Sheet => Box::new(Sheets::open(name, &bytes)?),
        Kind::Slides => Box::new(Slides::open(&bytes)?),
        Kind::Pdf => Box::new(Pdf::open(bytes)?),
        Kind::Drawing => Box::new(Drawing::open(&bytes)?),
        Kind::Picture => Box::new(Picture::open(&bytes)?),
        Kind::Text => {
            let (document, partial) = super::text::open(name, &bytes)?;
            Box::new(Document::laid_out(&document, partial)?)
        }
    })
}

/// What a parser said goes to the log; the reader gets one plain sentence.
fn unreadable(engine: &str, error: impl std::fmt::Display) -> Refusal {
    tracing::debug!("{engine} could not show an attachment: {error}");
    Refusal::Unreadable
}

/// The same for an engine that names its limits only in words of its own:
/// a file past one of them is not damaged.
fn unreadable_or_too_much(engine: &str, error: impl std::fmt::Display) -> Refusal {
    let said = error.to_string();
    let refusal = unreadable(engine, &said);
    if ["limit", "too many", "too large", "exceed", "oversized"].iter().any(|word| said.contains(word)) {
        return Refusal::TooMuch;
    }
    refusal
}

/// A failed draw: cancelled if it was told to stop, unreadable otherwise.
fn failed(engine: &str, error: impl std::fmt::Display, cancel: &AtomicBool) -> Refusal {
    if cancel.load(Ordering::Relaxed) {
        Refusal::Cancelled
    } else {
        unreadable(engine, error)
    }
}

fn frame(view: &View, size: super::Raster, width: u32, height: u32, rgba: Vec<u8>, partial: bool) -> Frame {
    Frame {
        page: view.page,
        width,
        height,
        rgba,
        logical_width: size.logical_width,
        logical_height: size.logical_height,
        partial,
        scroll_x: 0.0,
        scroll_y: 0.0,
        serial: view.serial,
    }
}

/// A point given as fractions of a page, in the page's own units.
fn point(x: f32, y: f32, width: f32, height: f32) -> (f32, f32) {
    (x * width, y * height)
}

/// The text of an opened file, page by page: what selecting and searching
/// need from an engine.
trait Text {
    fn pages(&self) -> usize;
    /// A page's size, in its own units.
    fn size(&self, page: usize) -> Option<(f32, f32)>;
    /// A page's text. `None` when it cannot be read or was told to stop.
    fn text(&self, page: usize, cancel: &AtomicBool) -> Option<&str>;
    /// The place in a page's text nearest a point, in the page's units.
    fn caret(&self, page: usize, x: f32, y: f32) -> Option<usize>;
    /// The boxes that cover a stretch of a page's text, as x, y, width and
    /// height in the page's units.
    fn boxes(&self, page: usize, range: Range<usize>) -> Vec<[f32; 4]>;
}

/// A place in a text moved back to the start of the character it is in.
fn snap(text: &str, at: usize) -> usize {
    let mut at = at.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    at
}

/// Boxes in a page's units as marks in fractions of the page.
fn marks(page: usize, (width, height): (f32, f32), boxes: Vec<[f32; 4]>) -> impl Iterator<Item = Mark> {
    boxes.into_iter().filter(|b| b.iter().all(|v| v.is_finite())).map(move |[x, y, w, h]| Mark {
        page,
        x: x / width,
        y: y / height,
        w: w / width,
        h: h / height,
    })
}

/// The text between two points of a file and the boxes that cover it, in
/// reading order whichever point came first.
fn select(file: &dyn Text, from: Spot, to: Spot, cancel: &AtomicBool) -> (Vec<Mark>, String) {
    let until = Instant::now() + TEXT_TIMEOUT;
    let place = |spot: Spot| -> Option<(usize, usize)> {
        let (width, height) = file.size(spot.page)?;
        let text = file.text(spot.page, cancel)?;
        Some((spot.page, snap(text, file.caret(spot.page, spot.x * width, spot.y * height)?)))
    };
    let (Some(a), Some(b)) = (place(from), place(to)) else { return Default::default() };
    let (from, to) = if a <= b { (a, b) } else { (b, a) };
    let mut out = (Vec::new(), String::new());
    for page in from.0..=to.0 {
        if cancel.load(Ordering::Relaxed) || Instant::now() > until || out.1.len() >= TEXT_LIMIT || out.0.len() >= 4096 {
            break;
        }
        let (Some(text), Some(size)) = (file.text(page, cancel), file.size(page)) else { continue };
        let start = if page == from.0 { snap(text, from.1) } else { 0 };
        let end = if page == to.0 { snap(text, to.1) } else { text.len() };
        if start >= end {
            continue;
        }
        if !out.1.is_empty() {
            out.1.push('\n');
        }
        let room = snap(&text[start..end], TEXT_LIMIT.saturating_sub(out.1.len()));
        out.1.push_str(&text[start..start + room]);
        out.0.extend(marks(page, size, file.boxes(page, start..end)));
    }
    out
}

/// Every place the words are in a file. The matching is Wathaeq's: it
/// ignores case, accents and Arabic marks, and reads Arabic and Latin digits
/// as the same.
fn find(file: &dyn Text, query: &str, cancel: &AtomicBool) -> (Vec<Vec<Mark>>, bool) {
    let until = Instant::now() + TEXT_TIMEOUT;
    let query: String = query.trim().chars().take(200).collect();
    let mut hits = Vec::new();
    if query.is_empty() {
        return (hits, false);
    }
    for page in 0..file.pages() {
        if cancel.load(Ordering::Relaxed) || Instant::now() > until || hits.len() >= FIND_LIMIT {
            return (hits, true);
        }
        let (Some(text), Some(size)) = (file.text(page, cancel), file.size(page)) else { continue };
        let Ok((found, more)) =
            wathaeq_core::find_matches_bounded(page, text, &query, FIND_LIMIT - hits.len(), Some(cancel))
        else {
            return (hits, true);
        };
        for place in found {
            let boxes: Vec<Mark> = marks(page, size, file.boxes(page, place.start..place.end)).collect();
            if !boxes.is_empty() {
                hits.push(boxes);
            }
        }
        if more {
            return (hits, true);
        }
    }
    (hits, false)
}

/// All the words of a file, page after page.
fn read(file: &dyn Text, cancel: &AtomicBool) -> (String, Rest) {
    let mut words = Words::new(cancel);
    for page in 0..file.pages() {
        match file.text(page, cancel) {
            Some(text) if !words.add(text) => break,
            Some(_) => {}
            None => words.missed(),
        }
    }
    words.done()
}

/// Nosos: DOCX and ODT, laid out into pages; and text, web pages and saved
/// messages written out as documents by [`super::text`].
struct Document {
    pages: Vec<nosos_core::Page>,
    partial: bool,
}

impl Document {
    fn open(bytes: &[u8]) -> Result<Self, Refusal> {
        let document = nosos_core::parse(bytes).map_err(|e| unreadable_or_too_much("Nosos", e))?;
        Self::laid_out(&document, false)
    }

    /// A document laid out into pages. `partial` says part of the file was
    /// left out before this.
    fn laid_out(document: &nosos_core::Document, partial: bool) -> Result<Self, Refusal> {
        let pages = nosos_core::layout(document).map_err(|e| unreadable_or_too_much("Nosos", e))?;
        if pages.is_empty() {
            return Err(unreadable("Nosos", "no pages"));
        }
        Ok(Self { partial: partial || document.truncated || pages.iter().any(|p| p.truncated), pages })
    }
}

impl Engine for Document {
    fn facts(&self) -> Facts {
        Facts {
            pages: self.pages.len(),
            partial: self.partial,
            sizes: self.pages.iter().map(|p| (p.width, p.height)).collect(),
            text: true,
            ..Facts::default()
        }
    }

    fn draw(&mut self, view: &View, cancel: &AtomicBool) -> Result<Frame, Refusal> {
        let page = self.pages.get(view.page).ok_or(Refusal::Unreadable)?;
        let size = raster(page.width, page.height, view).ok_or(Refusal::Unreadable)?;
        // Pixels per point, within what the renderer takes.
        let scale = (size.width as f32 / page.width).clamp(0.02, 8.0);
        let drawn = nosos_render::render_checked(page, scale, cancel).map_err(|e| failed("Nosos", e, cancel))?;
        let (width, height) = (drawn.pixmap.width(), drawn.pixmap.height());
        Ok(frame(view, size, width, height, drawn.pixmap.data().to_vec(), drawn.partial || page.truncated))
    }

    fn link(&self, page: usize, x: f32, y: f32) -> Option<Target> {
        let page = self.pages.get(page)?;
        let (x, y) = point(x, y, page.width, page.height);
        page.link(x, y).map(|url| Target::Url(url.to_owned()))
    }

    fn select(&self, from: Spot, to: Spot, cancel: &AtomicBool) -> (Vec<Mark>, String) {
        select(self, from, to, cancel)
    }

    fn find(&self, query: &str, cancel: &AtomicBool) -> (Vec<Vec<Mark>>, bool) {
        find(self, query, cancel)
    }

    fn words(&self, cancel: &AtomicBool) -> Result<(String, Rest), Refusal> {
        Ok(read(self, cancel))
    }
}

impl Text for Document {
    fn pages(&self) -> usize {
        self.pages.len()
    }

    fn size(&self, page: usize) -> Option<(f32, f32)> {
        self.pages.get(page).map(|p| (p.width, p.height)).filter(|(w, h)| *w >= 1.0 && *h >= 1.0)
    }

    fn text(&self, page: usize, _cancel: &AtomicBool) -> Option<&str> {
        self.pages.get(page).map(|p| p.text.as_str())
    }

    fn caret(&self, page: usize, x: f32, y: f32) -> Option<usize> {
        self.pages.get(page).map(|p| p.hit(x, y).byte)
    }

    fn boxes(&self, page: usize, range: Range<usize>) -> Vec<[f32; 4]> {
        let Some(page) = self.pages.get(page) else { return Vec::new() };
        page.selection(range).into_iter().map(|b| [b.x, b.y, b.w, b.h]).collect()
    }
}

/// Shara2e7: PPTX and ODP, one slide at a time.
struct Slides {
    deck: shara2e7_core::Deck,
}

impl Slides {
    fn open(bytes: &[u8]) -> Result<Self, Refusal> {
        let deck = shara2e7_core::open(bytes).map_err(|e| unreadable_or_too_much("Shara2e7", e))?;
        if deck.is_empty() {
            return Err(unreadable("Shara2e7", "no slides"));
        }
        Ok(Self { deck })
    }
}

impl Engine for Slides {
    fn facts(&self) -> Facts {
        Facts { pages: self.deck.len(), partial: self.deck.any_truncated(), ..Facts::default() }
    }

    fn draw(&mut self, view: &View, cancel: &AtomicBool) -> Result<Frame, Refusal> {
        let slide = self.deck.slide(view.page).ok_or(Refusal::Unreadable)?;
        let size = raster(slide.page.width, slide.page.height, view).ok_or(Refusal::Unreadable)?;
        let stop = || cancel.load(Ordering::Relaxed);
        let drawn = shara2e7_render::render_cancellable(&slide, size.width.max(size.height), &stop)
            .map_err(|e| failed("Shara2e7", e, cancel))?;
        let (width, height) = (drawn.width(), drawn.height());
        Ok(frame(view, size, width, height, drawn.data().to_vec(), slide.truncated))
    }

    fn link(&self, page: usize, x: f32, y: f32) -> Option<Target> {
        let slide = self.deck.slide(page)?;
        let (x, y) = point(x, y, slide.page.width, slide.page.height);
        slide.page.hit(x, y).map(|url| Target::Url(url.to_owned()))
    }

    /// What is written on the slides, and their notes.
    fn words(&self, cancel: &AtomicBool) -> Result<(String, Rest), Refusal> {
        let mut words = Words::new(cancel);
        'slides: for at in 0..self.deck.len() {
            let Some(slide) = self.deck.slide(at) else {
                words.missed();
                continue;
            };
            let written = slide.paragraphs.iter().map(|p| p.text.get(p.bullet_end..).unwrap_or(&p.text));
            for text in written.chain([slide.notes.as_str()]) {
                if !words.add(text) {
                    break 'slides;
                }
            }
        }
        Ok(words.done())
    }
}

/// Rosoom: diagrams.net, Visio, OpenDocument and SVG drawings.
struct Drawing {
    document: rosoom_core::Document,
}

impl Drawing {
    fn open(bytes: &[u8]) -> Result<Self, Refusal> {
        let document = rosoom_core::parse(bytes).map_err(|e| unreadable_or_too_much("Rosoom", e))?;
        if document.pages.is_empty() {
            return Err(unreadable("Rosoom", "no pages"));
        }
        Ok(Self { document })
    }
}

impl Engine for Drawing {
    fn facts(&self) -> Facts {
        let pages = &self.document.pages;
        let named = pages.len() > 1 && pages.iter().all(|p| !p.name.trim().is_empty());
        Facts {
            pages: pages.len(),
            tabs: if named { pages.iter().map(|p| p.name.clone()).collect() } else { Vec::new() },
            ..Facts::default()
        }
    }

    fn draw(&mut self, view: &View, cancel: &AtomicBool) -> Result<Frame, Refusal> {
        let page = self.document.pages.get(view.page).ok_or(Refusal::Unreadable)?;
        let size = raster(page.width, page.height, view).ok_or(Refusal::Unreadable)?;
        let scale = size.width as f32 / page.width;
        let place = rosoom_core::Transform::from_row(scale, 0.0, 0.0, scale, 0.0, 0.0);
        let stop = || cancel.load(Ordering::Relaxed);
        let drawn = rosoom_render::viewport_report(page, size.width, size.height, place, &rosoom_render::LocalText, &stop)
            .map_err(|e| failed("Rosoom", e, cancel))?;
        let (width, height) = (drawn.pixmap.width(), drawn.pixmap.height());
        Ok(frame(view, size, width, height, drawn.pixmap.data().to_vec(), drawn.partial))
    }

    fn link(&self, page: usize, x: f32, y: f32) -> Option<Target> {
        let page = self.document.pages.get(page)?;
        let (x, y) = point(x, y, page.width, page.height);
        page.hit(x, y).map(|url| Target::Url(url.to_owned()))
    }

    /// The names of the pages, and what is written on them.
    fn words(&self, cancel: &AtomicBool) -> Result<(String, Rest), Refusal> {
        let mut words = Words::new(cancel);
        for page in &self.document.pages {
            if !words.add(&page.name) || !drawn_words(&page.items, 0, &mut words) {
                break;
            }
        }
        Ok(words.done())
    }
}

/// The deepest groups of a drawing are followed.
const MAX_GROUPS: usize = 64;

/// The words among the parts of a drawing. False once there is no room for more.
fn drawn_words(items: &[rosoom_core::Item], depth: usize, words: &mut Words) -> bool {
    if depth > MAX_GROUPS {
        words.missed();
        return true;
    }
    items.iter().all(|item| match item {
        rosoom_core::Item::Text(text) => words.add(&text.text),
        rosoom_core::Item::Group { items, .. } => drawn_words(items, depth + 1, words),
        rosoom_core::Item::Svg(tree) => svg_words(tree.root(), depth + 1, words),
        _ => true,
    })
}

fn svg_words(group: &rosoom_core::usvg::Group, depth: usize, words: &mut Words) -> bool {
    use rosoom_core::usvg::Node;
    if depth > MAX_GROUPS {
        words.missed();
        return true;
    }
    group.children().iter().all(|node| match node {
        Node::Text(text) => text.chunks().iter().all(|chunk| words.add(chunk.text())),
        Node::Group(group) => svg_words(group, depth + 1, words),
        _ => true,
    })
}

/// Wathaeq: PDF, under its profile for untrusted attachments.
struct Pdf {
    document: wathaeq_core::Document,
}

impl Pdf {
    fn open(bytes: Vec<u8>) -> Result<Self, Refusal> {
        let document = wathaeq_core::Document::open(bytes, wathaeq_core::Limits::attachment()).map_err(|e| match e {
            wathaeq_core::Error::PasswordRequired => Refusal::Protected,
            wathaeq_core::Error::InputTooLarge { .. } => Refusal::TooLarge(MAX_BYTES),
            wathaeq_core::Error::BudgetExceeded(_) => Refusal::TooMuch,
            other => unreadable("Wathaeq", other),
        })?;
        if document.page_count() == 0 {
            return Err(unreadable("Wathaeq", "no pages"));
        }
        Ok(Self { document })
    }
}

impl Engine for Pdf {
    fn facts(&self) -> Facts {
        Facts {
            pages: self.document.page_count(),
            partial: self.document.truncated() || self.document.has_unexposed_pages(),
            sizes: self.document.pages().iter().map(|p| (p.width, p.height)).collect(),
            text: true,
            ..Facts::default()
        }
    }

    fn draw(&mut self, view: &View, cancel: &AtomicBool) -> Result<Frame, Refusal> {
        let info = self.document.page_info(view.page).map_err(|e| unreadable("Wathaeq", e))?;
        let size = raster(info.width, info.height, view).ok_or(Refusal::Unreadable)?;
        let scale = size.width as f32 / info.width;
        let options = wathaeq_render::RenderOptions::default();
        let drawn = wathaeq_render::render_checked(&self.document, view.page, scale, options, cancel)
            .map_err(|e| failed("Wathaeq", e, cancel))?;
        Ok(frame(view, size, drawn.width, drawn.height, drawn.rgba, drawn.partial))
    }

    fn link(&self, page: usize, x: f32, y: f32) -> Option<Target> {
        let info = self.document.page_info(page).ok()?;
        let (x, y) = point(x, y, info.width, info.height);
        match &self.document.link_at(page, x, y).ok()??.target {
            wathaeq_core::LinkTarget::ExternalUri(url) => Some(Target::Url(url.clone())),
            wathaeq_core::LinkTarget::InternalPage(page) => Some(Target::Page(*page)),
            _ => None,
        }
    }

    fn select(&self, from: Spot, to: Spot, cancel: &AtomicBool) -> (Vec<Mark>, String) {
        select(self, from, to, cancel)
    }

    fn find(&self, query: &str, cancel: &AtomicBool) -> (Vec<Vec<Mark>>, bool) {
        find(self, query, cancel)
    }

    fn words(&self, cancel: &AtomicBool) -> Result<(String, Rest), Refusal> {
        Ok(read(self, cancel))
    }
}

impl Text for Pdf {
    fn pages(&self) -> usize {
        self.document.page_count()
    }

    fn size(&self, page: usize) -> Option<(f32, f32)> {
        self.document.page_info(page).ok().map(|p| (p.width, p.height)).filter(|(w, h)| *w >= 1.0 && *h >= 1.0)
    }

    fn text(&self, page: usize, cancel: &AtomicBool) -> Option<&str> {
        self.document.page_text_cancellable(page, cancel).ok().map(|t| t.text.as_str())
    }

    fn caret(&self, page: usize, x: f32, y: f32) -> Option<usize> {
        self.document.page_text(page).ok()?.hit(x, y).map(|caret| caret.byte)
    }

    fn boxes(&self, page: usize, range: Range<usize>) -> Vec<[f32; 4]> {
        let Ok(text) = self.document.page_text(page) else { return Vec::new() };
        text.selection_rects(range).into_iter().map(|b| [b.x, b.y, b.w, b.h]).collect()
    }
}

/// A picture: PNG, JPEG, GIF (its first frame) or WebP, decoded under limits
/// and laid on white.
struct Picture {
    image: image::RgbaImage,
}

impl Picture {
    fn open(bytes: &[u8]) -> Result<Self, Refusal> {
        let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
            .with_guessed_format()
            .map_err(|e| unreadable("picture", e))?;
        let mut limits = image::Limits::default();
        limits.max_image_width = Some(16384);
        limits.max_image_height = Some(16384);
        limits.max_alloc = Some(256 << 20);
        reader.limits(limits);
        let mut image = reader
            .decode()
            .map_err(|e| match e {
                image::ImageError::Limits(_) => Refusal::TooMuch,
                other => unreadable("picture", other),
            })?
            .into_rgba8();
        if image.width() == 0 || image.height() == 0 {
            return Err(unreadable("picture", "no pixels"));
        }
        for pixel in image.pixels_mut() {
            let alpha = pixel.0[3] as u32;
            for channel in &mut pixel.0[..3] {
                *channel = ((*channel as u32 * alpha + 255 * (255 - alpha)) / 255) as u8;
            }
            pixel.0[3] = 255;
        }
        Ok(Self { image })
    }
}

impl Engine for Picture {
    fn facts(&self) -> Facts {
        Facts { pages: 1, ..Facts::default() }
    }

    fn draw(&mut self, view: &View, cancel: &AtomicBool) -> Result<Frame, Refusal> {
        if view.page != 0 {
            return Err(Refusal::Unreadable);
        }
        let (width, height) = (self.image.width() as f32, self.image.height() as f32);
        // At "fit" a small picture keeps its own size: it is not blown up to the pane's width.
        let fitted = View { width: view.width.min(width.max(16.0)), ..view.clone() };
        let size = raster(width, height, &fitted).ok_or(Refusal::Unreadable)?;
        if cancel.load(Ordering::Relaxed) {
            return Err(Refusal::Cancelled);
        }
        let drawn = if (size.width, size.height) == self.image.dimensions() {
            self.image.clone()
        } else {
            image::imageops::resize(&self.image, size.width, size.height, image::imageops::FilterType::Triangle)
        };
        Ok(frame(view, size, drawn.width(), drawn.height(), drawn.into_raw(), false))
    }
}

/// Jadawel: XLSX, ODS, CSV and TSV. A sheet is a grid far larger than any
/// picture, so the engine draws only the cells in view and scrolls itself.
struct Sheets {
    book: jadawel_core::Workbook,
    /// The layout of the sheet last drawn.
    layout: Option<(usize, jadawel_core::GridLayout)>,
    renderer: jadawel_render::Renderer,
}

impl Sheets {
    fn open(name: &str, bytes: &[u8]) -> Result<Self, Refusal> {
        let limits = jadawel_core::SecurityLimits { max_input_bytes: MAX_BYTES, ..Default::default() };
        let book = jadawel_core::parse_bytes(bytes, Some(name), &limits).map_err(|e| match e {
            jadawel_core::JadawelError::SecurityLimit(_) => Refusal::TooMuch,
            other => unreadable("Jadawel", other),
        })?;
        if book.sheets.is_empty() {
            return Err(unreadable("Jadawel", "no sheets"));
        }
        Ok(Self { book, layout: None, renderer: jadawel_render::Renderer::new() })
    }
}

impl Engine for Sheets {
    fn facts(&self) -> Facts {
        Facts {
            pages: self.book.sheets.len(),
            tabs: self.book.sheets.iter().map(|s| s.name.clone()).collect(),
            grid: true,
            partial: !self.book.truncation_warnings.is_empty() || self.book.sheets.iter().any(|s| s.truncated),
            ..Facts::default()
        }
    }

    fn draw(&mut self, view: &View, cancel: &AtomicBool) -> Result<Frame, Refusal> {
        let sheet = self.book.sheets.get(view.page).ok_or(Refusal::Unreadable)?;
        if self.layout.as_ref().map(|(page, _)| *page) != Some(view.page) {
            self.layout = Some((view.page, jadawel_core::GridLayout::for_sheet(sheet)));
        }
        let Some((_, layout)) = self.layout.as_ref() else { return Err(Refusal::Unreadable) };
        if cancel.load(Ordering::Relaxed) {
            return Err(Refusal::Cancelled);
        }
        let finite = |v: f32, fallback: f32| if v.is_finite() { v } else { fallback };
        let width = finite(view.width, 640.0).clamp(64.0, 4096.0);
        let height = finite(view.height, 480.0).clamp(64.0, 4096.0);
        let zoom = finite(view.zoom, 1.0).clamp(super::MIN_ZOOM, super::MAX_ZOOM);
        // The view stays inside the sheet, as in Jadawel's own viewer.
        let room = |size: f32, header: f32| ((size - header).max(1.0) / zoom) as f64;
        let max_x = (layout.total_width() - room(width, layout.header_col_width())).max(0.0);
        let max_y = (layout.total_height() - room(height, layout.header_row_height())).max(0.0);
        let inside = |v: f64, max: f64| if v.is_finite() { v.clamp(0.0, max) } else { 0.0 };
        let (scroll_x, scroll_y) = (inside(view.scroll_x, max_x), inside(view.scroll_y, max_y));
        let viewport = jadawel_core::Viewport {
            width,
            height,
            scroll_x,
            scroll_y,
            zoom,
            show_headers: true,
            selection: None,
            ..Default::default()
        };
        let list = layout.build_display_list(&self.book, sheet, &viewport, self.renderer.shaper());
        let theme = if view.dark { jadawel_render::RenderTheme::dark() } else { jadawel_render::RenderTheme::light() };
        let cap = (MAX_PIXELS as f32 / (width * height)).sqrt();
        let scale = finite(view.scale, 1.0).min(cap).clamp(0.5, 3.0);
        let drawn = self.renderer.render(&list, &theme, scale);
        Ok(Frame {
            page: view.page,
            width: drawn.width(),
            height: drawn.height(),
            rgba: drawn.data().to_vec(),
            logical_width: width,
            logical_height: height,
            partial: list.cells_truncated || sheet.truncated,
            scroll_x,
            scroll_y,
            serial: view.serial,
        })
    }

    /// The names of the sheets, and their cells as they are shown.
    fn words(&self, cancel: &AtomicBool) -> Result<(String, Rest), Refusal> {
        let mut words = Words::new(cancel);
        'sheets: for sheet in &self.book.sheets {
            if !words.add(&sheet.name) {
                break;
            }
            for cell in sheet.cells.values().filter(|c| !c.value.is_empty()) {
                if !words.add(&self.book.format_cell_value(&cell.value, cell.style_id)) {
                    break 'sheets;
                }
            }
        }
        Ok(words.done())
    }
}
