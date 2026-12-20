//! Files shown inside Bareed: the reading pane's and the file windows' side
//! of [`crate::viewers`], and the rest of an attachment's menu (quick print,
//! save all, copy).
//!
//! A preview reads the stored file on a background thread, hands its bytes
//! to a [`Session`] and shows the pictures that come back. Everything here
//! runs on the UI thread except reading, printing and writing files. The
//! browser is reached in one place only: after the reader was shown a
//! link's whole address and chose to open it.
use crate::viewers::{self, Event, Facts, Frame, Kind, Refusal, Session, View};
use crate::{attachments, i18n, store, Desktop, FileView, FileWindow, WorkQueues};
use serde_json::{json, Value};
use slint::{ComponentHandle, Image, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;

/// A file of a stored message: enough to read it again later, whatever the
/// reading pane shows by then.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub account: String,
    pub kind: String,
    /// The message.
    pub id: String,
    /// The file in it.
    pub file: String,
    pub name: String,
    /// Bareed hands this kind of file to another app.
    pub can_open: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Stage {
    Loading,
    Ready,
    Failed,
}

/// One preview: the reading pane's (id 0) or a window's.
struct Surface {
    id: u32,
    window: Option<FileWindow>,
    source: Source,
    /// Which opening this is: answers from an earlier one are dropped.
    run: u64,
    kind: Option<Kind>,
    session: Option<Session>,
    facts: Option<Facts>,
    stage: Stage,
    message: String,
    note: String,
    page: usize,
    zoom: f32,
    scroll: (f64, f64),
    /// The room for the picture, in logical pixels.
    size: (f32, f32),
    /// The number of the newest view asked for.
    serial: u64,
    picture: Image,
    picture_size: (f32, f32),
    /// A link the reader clicked and has not answered for yet.
    ask: String,
}

const PANE: u32 = 0;

thread_local! {
    static MAIN: RefCell<Option<(slint::Weak<Desktop>, WorkQueues)>> = const { RefCell::new(None) };
    static SURFACES: RefCell<Vec<Surface>> = const { RefCell::new(Vec::new()) };
    static NEXT: Cell<u64> = const { Cell::new(1) };
    /// Kept alive: on X11 a copied file is offered by whoever copied it.
    static CLIPBOARD: RefCell<Option<arboard::Clipboard>> = const { RefCell::new(None) };
}

fn next() -> u64 {
    NEXT.with(|n| {
        let value = n.get();
        n.set(value + 1);
        value
    })
}

fn main_window() -> Option<(Desktop, WorkQueues)> {
    MAIN.with(|m| m.borrow().as_ref().and_then(|(ui, send)| Some((ui.upgrade()?, send.clone()))))
}

fn with_surface<R>(id: u32, f: impl FnOnce(&mut Surface) -> R) -> Option<R> {
    SURFACES.with(|s| s.borrow_mut().iter_mut().find(|s| s.id == id).map(f))
}

/// Connects the reading pane's preview to the window. Call once.
pub(crate) fn install(ui: &Desktop, send: WorkQueues) {
    MAIN.with(|m| *m.borrow_mut() = Some((ui.as_weak(), send)));
    ui.on_file_action(|name| action(PANE, name.as_str()));
    ui.on_file_tab(|i| tab(PANE, i));
    ui.on_file_scroll(|dx, dy| scroll(PANE, dx, dy));
    ui.on_file_click(|x, y| click(PANE, x, y));
    ui.on_file_resized(|w, h| resized(PANE, w, h));
}

/// Shows a file in the reading pane, in place of the message.
pub(crate) fn open(source: Source) {
    start(PANE, None, source);
}

/// Goes back to the message when the reading pane no longer shows the one
/// the previewed file belongs to.
pub(crate) fn follow_selection(still_shown: impl FnOnce(&Source) -> bool) {
    let gone = SURFACES.with(|s| s.borrow().iter().find(|s| s.id == PANE).is_some_and(|s| !still_shown(&s.source)));
    if gone {
        close(PANE);
    }
}

/// Closes every preview and file window, now. Bareed's window is closing,
/// or Bareed is: no file window is left for the end of the thread to drop.
pub(crate) fn close_all() {
    let all = SURFACES.with(|s| std::mem::take(&mut *s.borrow_mut()));
    for surface in &all {
        match &surface.window {
            Some(window) => {
                let _ = window.hide();
            }
            None => {
                if let Some((ui, _)) = main_window() {
                    ui.set_file_view(FileView::default());
                }
            }
        }
    }
    drop(all);
}

fn start(id: u32, window: Option<FileWindow>, source: Source) {
    let run = next();
    let surface = Surface {
        id,
        window,
        source: source.clone(),
        run,
        kind: None,
        session: None,
        facts: None,
        stage: Stage::Loading,
        message: String::new(),
        note: String::new(),
        page: 0,
        zoom: 1.0,
        scroll: (0.0, 0.0),
        size: (0.0, 0.0),
        serial: 0,
        picture: Image::default(),
        picture_size: (0.0, 0.0),
        ask: String::new(),
    };
    let replaced = SURFACES.with(|s| {
        let mut all = s.borrow_mut();
        let old = all.iter().position(|s| s.id == id).map(|at| all.remove(at));
        // The pane keeps the room it already measured.
        let mut surface = surface;
        if let Some(old) = &old {
            surface.size = old.size;
        }
        all.push(surface);
        old
    });
    drop(replaced);
    paint(id);
    let Some(store) = crate::DB.with(|d| d.borrow().clone()) else {
        loaded(id, run, Err(Refusal::Unreadable.message()));
        return;
    };
    std::thread::spawn(move || {
        let file = load(&store, &source).and_then(|(name, bytes)| {
            let kind = viewers::detect(&name, &bytes).map_err(Refusal::message)?;
            Ok((kind, name, bytes))
        });
        let _ = slint::invoke_from_event_loop(move || loaded(id, run, file));
    });
}

/// A stored file's safe name and bytes. Runs off the UI thread.
fn load(store: &store::Store, source: &Source) -> Result<(String, Vec<u8>), String> {
    let record = store.record(&source.account, &source.kind, &source.id).map_err(|e| e.to_string())?;
    let file = attachments::find(&record["attachments"], &source.file).ok_or(if record["attachments"].is_array() {
        i18n::tr("This attachment is no longer in the message. Select the message again.")
    } else {
        i18n::tr("This attachment isn't on this computer. Download the attachments first.")
    })?;
    attachments::decode(file).map_err(|e| e.to_string())
}

fn loaded(id: u32, run: u64, file: Result<(Kind, String, Vec<u8>), String>) {
    if with_surface(id, |s| s.run == run) != Some(true) {
        return;
    }
    match file {
        Err(message) => {
            with_surface(id, |s| {
                s.stage = Stage::Failed;
                s.message = message;
            });
        }
        Ok((kind, name, bytes)) => {
            let session = Session::start(kind, name, bytes, move |event| {
                let _ = slint::invoke_from_event_loop(move || on_event(id, run, event));
            });
            with_surface(id, |s| {
                s.kind = Some(kind);
                s.session = Some(session);
            });
        }
    }
    paint(id);
}

fn on_event(id: u32, run: u64, event: Event) {
    let mut draw = false;
    let live = with_surface(id, |s| {
        if s.run != run {
            return false;
        }
        match event {
            Event::Opened(facts) => {
                s.page = s.page.min(facts.pages.saturating_sub(1));
                s.facts = Some(facts);
                draw = true;
            }
            Event::Frame(frame) => s.show(frame),
            Event::Failed(refusal) => {
                s.stage = Stage::Failed;
                s.message = refusal.message();
                s.session = None;
            }
            Event::PageFailed(refusal) => {
                s.stage = Stage::Ready;
                s.picture = Image::default();
                s.picture_size = (0.0, 0.0);
                s.note = refusal.message();
            }
            Event::Link(url) => s.ask = url,
            Event::Goto(page) => {
                if s.facts.as_ref().is_some_and(|f| page < f.pages) && page != s.page {
                    s.page = page;
                    s.scroll = (0.0, 0.0);
                    draw = true;
                }
            }
        }
        true
    });
    if live != Some(true) {
        return;
    }
    if draw {
        request(id);
    }
    paint(id);
}

impl Surface {
    fn show(&mut self, frame: Frame) {
        let bytes = frame.width as usize * frame.height as usize * 4;
        if frame.width == 0 || frame.height == 0 || frame.rgba.len() != bytes {
            self.note = Refusal::Unreadable.message();
            return;
        }
        let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&frame.rgba, frame.width, frame.height);
        self.picture = Image::from_rgba8(pixels);
        self.picture_size = (frame.logical_width, frame.logical_height);
        self.stage = Stage::Ready;
        let partial = frame.partial || self.facts.as_ref().is_some_and(|f| f.partial);
        self.note = if partial { i18n::tr("Part of this file is not shown here. Open or save it to see all of it.").into() } else { String::new() };
        // Only the newest answer says where a sheet's view really is.
        if frame.serial == self.serial {
            self.scroll = (frame.scroll_x, frame.scroll_y);
        }
    }

    fn pages(&self) -> usize {
        self.facts.as_ref().map_or(1, |f| f.pages.max(1))
    }

    fn grid(&self) -> bool {
        self.facts.as_ref().is_some_and(|f| f.grid)
    }

    fn position(&self) -> String {
        let (at, of) = (self.page + 1, self.pages());
        match self.kind {
            Some(Kind::Picture) | None => String::new(),
            Some(Kind::Slides) => i18n::tr2("Slide {} of {}", &at, &of),
            Some(Kind::Sheet) => i18n::tr2("Sheet {} of {}", &at, &of),
            Some(_) => i18n::tr2("Page {} of {}", &at, &of),
        }
    }

    fn view(&self) -> FileView {
        let tabs: Vec<SharedString> =
            self.facts.iter().flat_map(|f| f.tabs.iter()).map(|t| crate::bidi::strip_bidi_controls(t).into()).collect();
        FileView {
            open: true,
            state: match self.stage {
                Stage::Loading => "loading",
                Stage::Ready => "ready",
                Stage::Failed => "failed",
            }
            .into(),
            name: self.source.name.as_str().into(),
            message: self.message.as_str().into(),
            note: self.note.as_str().into(),
            picture: self.picture.clone(),
            picture_width: self.picture_size.0,
            picture_height: self.picture_size.1,
            grid: self.grid(),
            page: self.page as i32,
            pages: self.pages() as i32,
            position: self.position().into(),
            tabs: ModelRc::new(VecModel::from(tabs)),
            zoom: format!("{}%", (self.zoom * 100.0).round() as i32).into(),
            ask: self.ask.as_str().into(),
            can_open: self.source.can_open,
        }
    }
}

/// Shows a surface's state where it lives.
fn paint(id: u32) {
    let Some((view, window)) = with_surface(id, |s| (s.view(), s.window.as_ref().map(|w| w.clone_strong()))) else {
        return;
    };
    let main = main_window();
    match window {
        Some(window) => {
            if let Some((ui, _)) = &main {
                window.set_dark(ui.get_dark());
                window.set_rtl(ui.get_rtl());
            }
            window.set_view(view);
        }
        None => {
            if let Some((ui, _)) = &main {
                ui.set_file_view(view);
            }
        }
    }
}

/// Asks for a picture of what the surface now looks at.
fn request(id: u32) {
    let main_scale = main_window().map(|(ui, _)| ui.window().scale_factor());
    with_surface(id, |s| {
        let (Some(session), Some(facts)) = (&s.session, &s.facts) else { return };
        if s.size.0 < 1.0 || s.size.1 < 1.0 {
            return;
        }
        let scale = s.window.as_ref().map(|w| w.window().scale_factor()).or(main_scale).unwrap_or(1.0);
        s.serial += 1;
        session.show(View {
            page: s.page,
            // A page leaves room for the scroll bar and a margin; a sheet fills the pane.
            width: if facts.grid { s.size.0 } else { (s.size.0 - 40.0).max(64.0) },
            height: s.size.1,
            scale,
            zoom: s.zoom,
            scroll_x: s.scroll.0,
            scroll_y: s.scroll.1,
            // As in Outlook, a file looks as its author made it in both themes.
            dark: false,
            serial: s.serial,
        });
    });
}

fn action(id: u32, name: &str) {
    match name {
        "back" => close(id),
        "prev" | "next" | "first" | "last" => {
            let to = with_surface(id, |s| match name {
                "prev" => s.page.saturating_sub(1),
                "next" => (s.page + 1).min(s.pages() - 1),
                "first" => 0,
                _ => s.pages() - 1,
            });
            if let Some(to) = to {
                turn(id, to);
            }
        }
        "zoom-in" | "zoom-out" | "fit" => {
            with_surface(id, |s| {
                s.zoom = match name {
                    "zoom-in" => s.zoom * 1.25,
                    "zoom-out" => s.zoom / 1.25,
                    _ => 1.0,
                }
                .clamp(viewers::MIN_ZOOM, viewers::MAX_ZOOM);
            });
            request(id);
            paint(id);
        }
        "window" => pop_out(id),
        "save" => save(id),
        "open" => {
            if let Some(source) = with_surface(id, |s| s.source.clone()) {
                run_job(job("open-attachment", &source));
            }
        }
        "link-open" => {
            let url = with_surface(id, |s| std::mem::take(&mut s.ask)).unwrap_or_default();
            paint(id);
            // The one way out to the browser: the address the reader was shown and accepted.
            if let (Some(url), Some((ui, _))) = (viewers::safe_link(&url), main_window()) {
                ui.invoke_open_link(url.into());
            }
        }
        "link-cancel" => {
            with_surface(id, |s| s.ask.clear());
            paint(id);
        }
        _ => {}
    }
}

fn turn(id: u32, to: usize) {
    let turned = with_surface(id, |s| {
        if to == s.page || to >= s.pages() {
            return false;
        }
        s.page = to;
        s.scroll = (0.0, 0.0);
        s.ask.clear();
        true
    });
    if turned == Some(true) {
        request(id);
        paint(id);
    }
}

fn tab(id: u32, i: i32) {
    if i >= 0 {
        turn(id, i as usize);
    }
}

/// The wheel or the arrow keys over a sheet: the engine scrolls, not the pane.
fn scroll(id: u32, dx: f32, dy: f32) {
    let moved = with_surface(id, |s| {
        if !s.grid() || !dx.is_finite() || !dy.is_finite() {
            return false;
        }
        let zoom = s.zoom.max(viewers::MIN_ZOOM) as f64;
        s.scroll = ((s.scroll.0 - dx as f64 / zoom).max(0.0), (s.scroll.1 - dy as f64 / zoom).max(0.0));
        true
    });
    if moved == Some(true) {
        request(id);
    }
}

fn click(id: u32, x: f32, y: f32) {
    with_surface(id, |s| {
        if let Some(session) = &s.session {
            session.hit(s.page, x, y);
        }
    });
}

fn resized(id: u32, width: f32, height: f32) {
    let changed = with_surface(id, |s| {
        if !width.is_finite() || !height.is_finite() || ((s.size.0 - width).abs() < 0.5 && (s.size.1 - height).abs() < 0.5) {
            return false;
        }
        s.size = (width, height);
        true
    });
    if changed == Some(true) {
        request(id);
    }
}

fn close(id: u32) {
    let Some(surface) = SURFACES.with(|s| {
        let mut all = s.borrow_mut();
        all.iter().position(|s| s.id == id).map(|at| all.remove(at))
    }) else {
        return;
    };
    if let Some(window) = &surface.window {
        let _ = window.hide();
        // This may run inside one of the window's own callbacks: let it
        // return before the window is dropped.
        slint::Timer::single_shot(std::time::Duration::from_millis(0), move || drop(surface));
    } else if let Some((ui, _)) = main_window() {
        ui.set_file_view(FileView::default());
    }
}

/// Moves the reading pane's preview to a window of its own.
fn pop_out(id: u32) {
    let Some(source) = with_surface(id, |s| s.source.clone()) else { return };
    let Ok(window) = FileWindow::new() else { return };
    close(id);
    let id = next() as u32;
    window.on_action(move |name| action(id, name.as_str()));
    window.on_tab(move |i| tab(id, i));
    window.on_scroll(move |dx, dy| scroll(id, dx, dy));
    window.on_click(move |x, y| click(id, x, y));
    window.on_resized(move |w, h| resized(id, w, h));
    window.window().on_close_requested(move || {
        close(id);
        slint::CloseRequestResponse::HideWindow
    });
    if let Some((ui, _)) = main_window() {
        window.set_dark(ui.get_dark());
        window.set_rtl(ui.get_rtl());
    }
    let shown = window.show();
    if shown.is_ok() {
        crate::window_theme::apply(window.window(), window.get_dark());
    }
    start(id, Some(window), source);
}

fn job(op: &str, source: &Source) -> Value {
    json!({"op": op, "account": source.account, "kind": source.kind, "id": source.id, "file": source.file})
}

fn run_job(job: Value) {
    let Some((ui, send)) = main_window() else { return };
    crate::with_state(|w| crate::dispatch(&send, w, &ui, Ok(Some(job))));
}

fn status(message: &str) {
    if let Some((ui, _)) = main_window() {
        ui.set_status(message.into());
    }
}

/// Save as, from a preview: the file the preview shows, wherever the
/// reading pane is by the time a place is chosen.
fn save(id: u32) {
    let Some((source, window)) = with_surface(id, |s| (s.source.clone(), s.window.as_ref().map(|w| w.clone_strong())))
    else {
        return;
    };
    let Some((ui, _)) = main_window() else { return };
    let dialog = rfd::AsyncFileDialog::new().set_title(i18n::tr("Save attachment")).set_file_name(&source.name);
    // Started here, on the UI thread (macOS needs that), and awaited on another.
    let dialog = match &window {
        Some(window) => dialog.set_parent(&window.window().window_handle()).save_file(),
        None => dialog.set_parent(&ui.window().window_handle()).save_file(),
    };
    std::thread::spawn(move || {
        let Some(file) = attachments::block_on(dialog) else { return };
        let path = file.path().to_string_lossy().into_owned();
        let _ = slint::invoke_from_event_loop(move || {
            let mut job = job("save-attachment", &source);
            job["path"] = path.into();
            run_job(job);
        });
    });
}

/// Save all attachments: one folder for every file of the message. A file
/// already there is never replaced; the new one gets a number.
pub(crate) fn save_all(sources: Vec<Source>) {
    let Some((ui, _)) = main_window() else { return };
    let Some(store) = crate::DB.with(|d| d.borrow().clone()) else { return };
    if sources.is_empty() {
        return;
    }
    let dialog = rfd::AsyncFileDialog::new()
        .set_title(i18n::tr("Save all attachments"))
        .set_parent(&ui.window().window_handle())
        .pick_folder();
    std::thread::spawn(move || {
        let Some(folder) = attachments::block_on(dialog) else { return };
        let folder = folder.path().to_owned();
        let done = save_files(&store, &sources, &folder);
        let message = match done {
            Ok(()) => i18n::tr1("Saved the attachments to {}.", &crate::bidi::isolate_ltr(&folder.display().to_string())),
            Err(message) => message,
        };
        let _ = slint::invoke_from_event_loop(move || status(&message));
    });
}

fn save_files(store: &store::Store, sources: &[Source], folder: &std::path::Path) -> Result<(), String> {
    for source in sources {
        let (name, bytes) = load(store, source)?;
        attachments::write_new(folder, &name, &bytes).map_err(|e| e.to_string())?;
    }
    Ok(())
}

/// Copy: the file goes on the clipboard, to paste into a folder or another
/// message. Only kinds of file Bareed would also open in another app.
pub(crate) fn copy(source: Source) {
    let Some(store) = crate::DB.with(|d| d.borrow().clone()) else { return };
    std::thread::spawn(move || {
        let copied = copy_file(&store, &source);
        let _ = slint::invoke_from_event_loop(move || {
            let message = copied.and_then(|(name, path)| {
                CLIPBOARD.with(|slot| {
                    let mut slot = slot.borrow_mut();
                    if slot.is_none() {
                        *slot = arboard::Clipboard::new().ok();
                    }
                    slot.as_mut()
                        .and_then(|clipboard| clipboard.set().file_list(&[path]).ok())
                        .map(|()| i18n::tr1("Copied {}. Paste it where you want it.", &crate::bidi::isolate_auto(&name)))
                        .ok_or_else(|| i18n::tr("Couldn't copy the file.").to_owned())
                })
            });
            status(&match message {
                Ok(message) | Err(message) => message,
            });
        });
    });
}

fn copy_file(store: &store::Store, source: &Source) -> Result<(String, PathBuf), String> {
    let (name, bytes) = load(store, source)?;
    if !attachments::openable(&name) {
        return Err(i18n::tr1(
            "Bareed copies only documents, pictures and media, so it won't copy {}. Use Save as if you trust the sender.",
            &name,
        ));
    }
    let path = crate::security::handoff::write(&store.root, &source.account, &attachments::extension(&name), &bytes)
        .map_err(|e| e.to_string())?;
    Ok((name, path))
}

/// Quick print: every page as a picture in a print view, as Bareed prints
/// messages. Nothing in the file runs on the way.
pub(crate) fn print(source: Source) {
    let Some(store) = crate::DB.with(|d| d.borrow().clone()) else { return };
    status(i18n::tr("Preparing the file to print…"));
    std::thread::spawn(move || {
        let message = match print_file(&store, &source) {
            Ok(message) | Err(message) => message,
        };
        let _ = slint::invoke_from_event_loop(move || status(&message));
    });
}

fn print_file(store: &store::Store, source: &Source) -> Result<String, String> {
    let (name, bytes) = load(store, source)?;
    let kind = viewers::detect(&name, &bytes).map_err(Refusal::message)?;
    let (pages, left_out) = viewers::print_pictures(kind, &name, bytes).map_err(Refusal::message)?;
    let html = print_document(&name, &pages, left_out)?;
    let path = crate::print::write_document(&store.root, &source.account, &html).map_err(|e| e.to_string())?;
    crate::print::launch(&path).map(str::to_owned).map_err(|e| e.to_string())
}

/// A print view of pictures only: no script, no link, nothing fetched.
pub(crate) fn print_document(name: &str, pages: &[Frame], left_out: bool) -> Result<String, String> {
    use base64::Engine as _;
    use image::ImageEncoder as _;
    let lang = i18n::current_lang();
    let mut html = format!(
        "<!DOCTYPE html>\n<html lang=\"{}\" dir=\"{}\">\n<head>\n<meta charset=\"utf-8\">\n\
<meta http-equiv=\"Content-Security-Policy\" content=\"default-src 'none'; img-src data:; style-src 'unsafe-inline'; base-uri 'none'; form-action 'none';\">\n\
<title>{}</title>\n<style>body{{margin:0;background:#fff;color:#111;font:13px sans-serif}}p{{margin:8px 12px}}\
img{{display:block;width:100%;height:auto;break-after:page;page-break-after:always}}\
img:last-of-type{{break-after:auto;page-break-after:auto}}@media print{{p{{display:none}}}}</style>\n</head>\n<body>\n<p>{}</p>\n",
        lang.code(),
        lang.html_dir(),
        crate::print::escape_html(name),
        crate::print::escape_html(i18n::tr("Use Ctrl+P / ⌘P to print or save as PDF")),
    );
    if left_out {
        html.push_str(&format!(
            "<p>{}</p>\n",
            crate::print::escape_html(i18n::tr("Part of this file is not in this print view. Open or save it to print all of it."))
        ));
    }
    for page in pages {
        if page.width == 0 || page.height == 0 || page.rgba.len() as u64 != page.width as u64 * page.height as u64 * 4 {
            return Err(Refusal::Unreadable.message());
        }
        let mut png = Vec::new();
        image::codecs::png::PngEncoder::new(&mut png)
            .write_image(&page.rgba, page.width, page.height, image::ExtendedColorType::Rgba8)
            .map_err(|_| Refusal::Unreadable.message())?;
        html.push_str("<img alt=\"\" src=\"data:image/png;base64,");
        html.push_str(&base64::engine::general_purpose::STANDARD.encode(&png));
        html.push_str("\">\n");
    }
    html.push_str("</body>\n</html>\n");
    Ok(html)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn page(width: u32, height: u32) -> Frame {
        Frame {
            page: 0,
            width,
            height,
            rgba: vec![255; (width * height * 4) as usize],
            logical_width: width as f32,
            logical_height: height as f32,
            partial: false,
            scroll_x: 0.0,
            scroll_y: 0.0,
            serial: 0,
        }
    }

    #[test]
    fn a_print_view_is_pictures_and_nothing_that_runs_or_fetches() {
        let html = print_document("a <b>\"report\"</b>.pdf", &[page(4, 2), page(2, 2)], true).unwrap();
        assert!(html.contains("default-src 'none'; img-src data:;"));
        assert!(html.contains("a &lt;b&gt;"));
        assert!(!html.contains("<b>"));
        assert_eq!(html.matches("<img alt=\"\" src=\"data:image/png;base64,").count(), 2);
        for banned in ["<script", "http://", "https://", "href=", "onload", "<iframe", "<link", "url("] {
            assert!(!html.contains(banned), "{banned}");
        }
        // A picture whose bytes do not match its size is refused, not printed wrong.
        let mut broken = page(4, 4);
        broken.rgba.truncate(5);
        assert!(print_document("a.pdf", &[broken], false).is_err());
    }
}
