//! The Maktab engines behind [`super::Session`]: one small adapter each.
//! Only the engines' GUI-free `core` crates and CPU `render` crates are
//! used. Each parses bytes in memory under its own attachment limits, lays
//! pages out and paints them into pixels. None of them fetches anything,
//! runs a script or a macro, or opens a link: what a file refers to outside
//! itself stays a string nobody reads.
use super::{raster, Engine, Facts, Frame, Kind, Refusal, Target, View, MAX_BYTES, MAX_PIXELS};
use std::sync::atomic::{AtomicBool, Ordering};

/// Opens a file of a kind with its engine.
pub fn open(kind: Kind, name: &str, bytes: Vec<u8>) -> Result<Box<dyn Engine>, Refusal> {
    Ok(match kind {
        Kind::Document => Box::new(Document::open(&bytes)?),
        Kind::Sheet => Box::new(Sheets::open(name, &bytes)?),
        Kind::Slides => Box::new(Slides::open(&bytes)?),
        Kind::Pdf => Box::new(Pdf::open(bytes)?),
        Kind::Drawing => Box::new(Drawing::open(&bytes)?),
        Kind::Picture => Box::new(Picture::open(&bytes)?),
    })
}

/// What a parser said goes to the log; the reader gets one plain sentence.
fn unreadable(engine: &str, error: impl std::fmt::Display) -> Refusal {
    tracing::debug!("{engine} could not show an attachment: {error}");
    Refusal::Unreadable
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

/// Nosos: DOCX and ODT, laid out into pages.
struct Document {
    pages: Vec<nosos_core::Page>,
    partial: bool,
}

impl Document {
    fn open(bytes: &[u8]) -> Result<Self, Refusal> {
        let document = nosos_core::parse(bytes).map_err(|e| unreadable("Nosos", e))?;
        let pages = nosos_core::layout(&document).map_err(|e| unreadable("Nosos", e))?;
        if pages.is_empty() {
            return Err(unreadable("Nosos", "no pages"));
        }
        Ok(Self { partial: document.truncated || pages.iter().any(|p| p.truncated), pages })
    }
}

impl Engine for Document {
    fn facts(&self) -> Facts {
        Facts { pages: self.pages.len(), partial: self.partial, ..Facts::default() }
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
}

/// Shara2e7: PPTX and ODP, one slide at a time.
struct Slides {
    deck: shara2e7_core::Deck,
}

impl Slides {
    fn open(bytes: &[u8]) -> Result<Self, Refusal> {
        let deck = shara2e7_core::open(bytes).map_err(|e| unreadable("Shara2e7", e))?;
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
}

/// Rosoom: diagrams.net, Visio, OpenDocument and SVG drawings.
struct Drawing {
    document: rosoom_core::Document,
}

impl Drawing {
    fn open(bytes: &[u8]) -> Result<Self, Refusal> {
        let document = rosoom_core::parse(bytes).map_err(|e| unreadable("Rosoom", e))?;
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
        let mut image = reader.decode().map_err(|e| unreadable("picture", e))?.into_rgba8();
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
        let book = jadawel_core::parse_bytes(bytes, Some(name), &limits).map_err(|e| unreadable("Jadawel", e))?;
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
}
