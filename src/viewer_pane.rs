//! Files shown inside Bareed: the reading pane's and the file windows' side
//! of [`crate::viewers`], and the rest of an attachment's menu (quick print,
//! print, save all, copy).
//!
//! A preview reads the stored file on a background thread, hands its bytes
//! to a [`Session`] and shows the pictures that come back. A document's or
//! PDF's pages lie one under another: pictures are made for the pages in
//! view and one each side, and let go of when they scroll away. Everything
//! here runs on the UI thread except reading, printing and writing files.
//! The browser is reached in one place only: after the reader was shown
//! where a link goes, and its whole address, and chose to open it.
use crate::viewers::{self, Event, Facts, Frame, Kind, Leaf, Mark, Refusal, Session, View};
use crate::{attachments, i18n, spool, store, Desktop, FileMark, FilePage, FileView, FileWindow, SaveChoice, WorkQueues};
use serde_json::{json, Value};
use slint::winit_030::WinitWindowAccessor;
use slint::{ComponentHandle, Image, Model, ModelRc, Rgba8Pixel, SharedPixelBuffer, SharedString, VecModel};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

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

/// A page's picture, while the page is in view or next to it.
#[derive(Clone, Default)]
struct Pic {
    image: Option<Image>,
    /// Drawn for the zoom and the room there is now.
    fresh: bool,
    /// Could not be drawn: not asked for again until the zoom or the room changes.
    failed: bool,
}

/// The most marks drawn over the pages at once.
const MAX_MARKS: usize = 600;

/// One preview: the reading pane's (id 0) or a window's.
struct Surface {
    id: u32,
    window: Option<FileWindow>,
    /// "Save as" is open over this window, and whether it closes after that.
    panel: bool,
    closes: bool,
    source: Source,
    /// Which opening this is: answers from an earlier one are dropped.
    run: u64,
    kind: Option<Kind>,
    session: Option<Session>,
    facts: Option<Facts>,
    stage: Stage,
    message: String,
    note: String,
    /// The page, slide or sheet shown; where pages are scrolled through,
    /// the page the view is at.
    page: usize,
    zoom: f32,
    /// Where a sheet's view starts.
    scroll: (f64, f64),
    /// The room for the picture, in logical pixels.
    size: (f32, f32),
    /// The number of the newest view asked for.
    serial: u64,
    /// A sheet's picture, or the one page or slide shown.
    picture: Image,
    picture_size: (f32, f32),
    /// A link the reader clicked and has not answered for yet.
    ask: String,

    /// The pages as the pane lays them out, how tall they are together and
    /// how wide each is.
    leaves: Vec<Leaf>,
    content: f32,
    page_width: f32,
    /// A picture for each page scrolled through, most of them empty.
    pics: Vec<Pic>,
    rows: Rc<VecModel<FilePage>>,
    /// How far down the pages the view starts, and how tall it is.
    viewport: (f32, f32),
    /// The page a picture was last asked for.
    inflight: Option<usize>,
    /// Changes when the view should move to `jump_y`.
    jump: i32,
    jump_y: f32,

    /// Selected text, and where it is.
    selection: Vec<Mark>,
    selected: String,
    select_serial: u64,
    /// What is searched for, and where it was found.
    query: String,
    hits: Vec<Vec<Mark>>,
    hit: usize,
    more: bool,
    searching: bool,
    find_serial: u64,
    marks: Rc<VecModel<FileMark>>,
    /// The pages the marks shown were worked out for.
    marked: std::ops::Range<usize>,
}

const PANE: u32 = 0;

thread_local! {
    static MAIN: RefCell<Option<(slint::Weak<Desktop>, WorkQueues)>> = const { RefCell::new(None) };
    static SURFACES: RefCell<Vec<Surface>> = const { RefCell::new(Vec::new()) };
    static NEXT: Cell<u64> = const { Cell::new(1) };
    /// Kept alive: on X11 a copied file is offered by whoever copied it.
    static CLIPBOARD: RefCell<Option<arboard::Clipboard>> = const { RefCell::new(None) };
    /// The files "Save all attachments" offers, and whether each is ticked.
    static CHOICE: RefCell<Vec<(Source, bool)>> = const { RefCell::new(Vec::new()) };
    /// The file Bareed last put on the clipboard: whose account it is from,
    /// and where its copy lies.
    static COPIED: RefCell<Option<(String, PathBuf)>> = const { RefCell::new(None) };
}

/// One file is printed at a time.
static PRINTING: AtomicBool = AtomicBool::new(false);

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

/// Works on one preview. Nothing happens, and `None` comes back, when there
/// is no such preview or when this is reached from inside another call here.
fn with_surface<R>(id: u32, f: impl FnOnce(&mut Surface) -> R) -> Option<R> {
    SURFACES.with(|s| s.try_borrow_mut().ok()?.iter_mut().find(|s| s.id == id).map(f))
}

/// Connects the reading pane's preview to the window. Call once.
pub(crate) fn install(ui: &Desktop, send: WorkQueues) {
    MAIN.with(|m| *m.borrow_mut() = Some((ui.as_weak(), send)));
    ui.on_file_action(|name| action(PANE, name.as_str()));
    ui.on_file_tab(|i| tab(PANE, i));
    ui.on_file_scroll(|dx, dy| scroll(PANE, dx, dy));
    ui.on_file_click(|x, y| click(PANE, x, y));
    ui.on_file_drag(|x, y, to_x, to_y| drag(PANE, x, y, to_x, to_y));
    ui.on_file_viewport(|top, height| viewport(PANE, top, height));
    ui.on_file_find(|text| find(PANE, text.as_str()));
    ui.on_file_resized(|w, h| resized(PANE, w, h));
    ui.on_save_all_toggle(|i| {
        CHOICE.with(|c| tick(&mut c.borrow_mut(), i));
        show_choice();
    });
    ui.on_save_all_every(|picked| {
        CHOICE.with(|c| tick_every(&mut c.borrow_mut(), picked));
        show_choice();
    });
    ui.on_save_all_done(save_all_done);
}

/// Shows a file in the reading pane, in place of the message.
pub(crate) fn open(source: Source) {
    start(PANE, None, source);
}

/// Goes back to the message when the reading pane no longer shows the one
/// the previewed file belongs to.
pub(crate) fn follow_selection(still_shown: impl FnOnce(&Source) -> bool) {
    if pane_left(still_shown) {
        close(PANE);
    }
}

/// True when the reading pane previews a file of a message it no longer shows.
fn pane_left(still_shown: impl FnOnce(&Source) -> bool) -> bool {
    SURFACES.with(|s| {
        s.try_borrow().ok().is_some_and(|all| all.iter().find(|s| s.id == PANE).is_some_and(|s| !still_shown(&s.source)))
    })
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
            None => clear_pane(),
        }
    }
    drop(all);
}

/// Closes the previews and file windows of one account's files: the
/// account was removed, and its mail with it.
pub(crate) fn close_account(account: &str) {
    for id in ids_of(|source| source.account == account) {
        close(id);
    }
    // A file of that account still on the clipboard goes with it, unless
    // something else has been copied since.
    if let Some(path) = copy_of(account) {
        with_clipboard(|clipboard| {
            if clipboard.get().file_list().is_ok_and(|files| files.contains(&path)) {
                let _ = clipboard.clear();
            }
        });
    }
}

/// The copy Bareed last put on the clipboard, if it was a file of this
/// account. Asked once: it is forgotten here.
fn copy_of(account: &str) -> Option<PathBuf> {
    COPIED.with(|copied| {
        let mut copied = copied.borrow_mut();
        if copied.as_ref().is_some_and(|(owner, _)| owner == account) {
            copied.take().map(|(_, path)| path)
        } else {
            None
        }
    })
}

fn ids_of(wanted: impl Fn(&Source) -> bool) -> Vec<u32> {
    SURFACES.with(|s| s.borrow().iter().filter(|s| wanted(&s.source)).map(|s| s.id).collect())
}

fn clear_pane() {
    if let Some((ui, _)) = main_window() {
        ui.set_file_view(FileView::default());
        ui.set_file_leaves(ModelRc::default());
        ui.set_file_marks(ModelRc::default());
    }
}

impl Surface {
    fn new(id: u32, window: Option<FileWindow>, source: Source, run: u64) -> Surface {
        Surface {
            id,
            window,
            panel: false,
            closes: false,
            source,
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
            leaves: Vec::new(),
            content: 0.0,
            page_width: 0.0,
            pics: Vec::new(),
            rows: Rc::new(VecModel::default()),
            viewport: (0.0, 0.0),
            inflight: None,
            jump: 0,
            jump_y: 0.0,
            selection: Vec::new(),
            selected: String::new(),
            select_serial: 0,
            query: String::new(),
            hits: Vec::new(),
            hit: 0,
            more: false,
            searching: false,
            find_serial: 0,
            marks: Rc::new(VecModel::default()),
            marked: 0..0,
        }
    }
}

fn start(id: u32, window: Option<FileWindow>, source: Source) {
    let run = next();
    let mut surface = Surface::new(id, window, source.clone(), run);
    let replaced = SURFACES.with(|s| {
        let mut all = s.borrow_mut();
        let old = all.iter().position(|s| s.id == id).map(|at| all.remove(at));
        // The pane keeps the room it already measured.
        if let Some(old) = &old {
            surface.size = old.size;
        }
        all.push(surface);
        old
    });
    drop(replaced);
    attach(id);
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

/// Hands a preview's pages and marks to where it is shown. They are then
/// changed in place: the pane does not build its pages again for every picture.
fn attach(id: u32) {
    let Some((rows, marks, window)) =
        with_surface(id, |s| (s.rows.clone(), s.marks.clone(), s.window.as_ref().map(|w| w.clone_strong())))
    else {
        return;
    };
    match window {
        Some(window) => {
            window.set_leaves(ModelRc::from(rows));
            window.set_marks(ModelRc::from(marks));
        }
        None => {
            if let Some((ui, _)) = main_window() {
                ui.set_file_leaves(ModelRc::from(rows));
                ui.set_file_marks(ModelRc::from(marks));
            }
        }
    }
}

/// A stored file's safe name and bytes. Runs off the UI thread.
fn load(store: &store::Store, source: &Source) -> Result<(String, Vec<u8>), String> {
    if source.kind == "external" {
        return crate::mail_files::read(std::path::Path::new(&source.file))
            .map(|bytes| (source.name.clone(), bytes))
            .map_err(|_| Refusal::Unreadable.message());
    }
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
    let scale = scale_of(id);
    let live = with_surface(id, |s| {
        if s.run != run {
            return false;
        }
        s.take(event, scale);
        true
    });
    if live == Some(true) {
        paint(id);
    }
}

impl Surface {
    /// What the session said: the file opened, a picture came, text was found.
    fn take(&mut self, event: Event, scale: f32) {
        match event {
            Event::Opened(facts) => {
                self.page = self.page.min(facts.pages.saturating_sub(1));
                self.pics = vec![Pic::default(); facts.pages];
                self.facts = Some(facts);
                self.lay();
                self.settle();
                self.ask_pictures(scale);
            }
            Event::Frame(frame) => {
                self.show(frame);
                // Pages scrolled through: on to the next one in view. A
                // sheet or a slide has its picture and asks for no more.
                if self.continuous() {
                    self.ask_pictures(scale);
                }
            }
            Event::Failed(refusal) => {
                self.stage = Stage::Failed;
                self.message = refusal.message();
                self.session = None;
            }
            Event::PageFailed(refusal) => {
                self.stage = Stage::Ready;
                self.note = refusal.message();
                if self.continuous() {
                    // That page stays blank; the others are still drawn.
                    if let Some(page) = self.inflight.take() {
                        if let Some(pic) = self.pics.get_mut(page) {
                            pic.failed = true;
                        }
                    }
                    self.ask_pictures(scale);
                } else {
                    self.picture = Image::default();
                    self.picture_size = (0.0, 0.0);
                    self.lay();
                }
            }
            Event::Link(url) => self.ask = url,
            Event::Goto(page) => self.turn(page, scale),
            Event::Selected(selection) => {
                if selection.serial == self.select_serial {
                    self.selection = selection.marks;
                    self.selected = selection.text;
                    self.mark();
                }
            }
            Event::Found(found) => {
                if found.serial == self.find_serial {
                    self.searching = false;
                    self.more = found.more;
                    self.hits = found.hits;
                    // Start at the first place on or after the page in view.
                    let page = self.page;
                    self.hit = self.hits.iter().position(|hit| hit.first().is_some_and(|m| m.page >= page)).unwrap_or(0);
                    self.reveal_hit();
                    self.mark();
                    self.ask_pictures(scale);
                }
            }
        }
    }

    fn pages(&self) -> usize {
        self.facts.as_ref().map_or(1, |f| f.pages.max(1))
    }

    fn grid(&self) -> bool {
        self.facts.as_ref().is_some_and(|f| f.grid)
    }

    /// The pages lie one under another and are scrolled through.
    fn continuous(&self) -> bool {
        self.facts.as_ref().is_some_and(|f| !f.grid && !f.sizes.is_empty() && f.sizes.len() == f.pages)
    }

    fn has_text(&self) -> bool {
        self.continuous() && self.facts.as_ref().is_some_and(|f| f.text)
    }

    /// The room a page fits at zoom 1: the pane's width less the scroll bar and a margin.
    fn base_width(&self) -> f32 {
        (self.size.0 - 40.0).max(64.0)
    }

    fn window_now(&self) -> (f32, f32) {
        (self.viewport.0, if self.viewport.1 > 0.0 { self.viewport.1 } else { self.size.1 })
    }

    fn in_view(&self) -> std::ops::Range<usize> {
        let (top, height) = self.window_now();
        viewers::in_view(&self.leaves, top, height)
    }

    /// Pages scrolled through show at once, white, and fill in as their
    /// pictures come; the rest wait for their first picture.
    fn settle(&mut self) {
        if self.stage == Stage::Loading && self.continuous() && self.size.0 >= 1.0 && self.size.1 >= 1.0 {
            self.stage = Stage::Ready;
        }
    }

    /// Lays the pages out for the room and the zoom there are now.
    fn lay(&mut self) {
        if self.continuous() {
            self.page_width = (self.base_width() * self.zoom.clamp(viewers::MIN_ZOOM, viewers::MAX_ZOOM)).max(16.0);
            let sizes = self.facts.as_ref().map(|f| f.sizes.clone()).unwrap_or_default();
            let (leaves, content) = viewers::stack(&sizes, self.page_width);
            self.leaves = leaves;
            self.content = content;
        } else if self.grid() || self.picture_size.1 < 1.0 {
            self.page_width = 0.0;
            self.leaves.clear();
            self.content = 0.0;
        } else {
            self.page_width = self.picture_size.0;
            self.leaves = vec![Leaf { page: self.page, y: viewers::PAGE_GAP, height: self.picture_size.1 }];
            self.content = self.picture_size.1 + 2.0 * viewers::PAGE_GAP;
        }
        let rows: Vec<FilePage> = self.leaves.iter().map(|leaf| self.row(leaf)).collect();
        self.rows.set_vec(rows);
        self.mark();
    }

    fn row(&self, leaf: &Leaf) -> FilePage {
        let picture = if self.continuous() {
            self.pics.get(leaf.page).and_then(|pic| pic.image.clone()).unwrap_or_default()
        } else {
            self.picture.clone()
        };
        FilePage { y: leaf.y, height: leaf.height, picture, label: self.label(leaf.page).into() }
    }

    fn label(&self, page: usize) -> String {
        let (at, of) = (page + 1, self.pages());
        match self.kind {
            Some(Kind::Picture) | None => String::new(),
            Some(Kind::Slides) => i18n::tr2("Slide {} of {}", &at, &of),
            Some(Kind::Sheet) => i18n::tr2("Sheet {} of {}", &at, &of),
            Some(_) => i18n::tr2("Page {} of {}", &at, &of),
        }
    }

    /// The room or the zoom changed: every picture is stale, and the pages
    /// are laid out again with the reader's place kept.
    fn relay(&mut self) {
        let mut place = None;
        if self.continuous() && self.viewport.0 > viewers::PAGE_GAP {
            let at = viewers::leaf_at(&self.leaves, self.viewport.0);
            if let Some(leaf) = self.leaves.get(at) {
                place = Some((at, ((self.viewport.0 - leaf.y) / leaf.height.max(1.0)).clamp(0.0, 1.0)));
            }
        }
        for pic in &mut self.pics {
            pic.fresh = false;
            pic.failed = false;
        }
        self.inflight = None;
        self.lay();
        if let Some((at, part)) = place {
            if let Some(leaf) = self.leaves.get(at).copied() {
                self.jump_to(leaf.y + part * leaf.height);
            }
        }
    }

    fn jump_to(&mut self, y: f32) {
        let most = (self.content - self.window_now().1).max(0.0);
        self.jump_y = if y.is_finite() { y.clamp(0.0, most) } else { 0.0 };
        self.jump = self.jump.wrapping_add(1);
        // Pictures are asked for there at once, before the pane says it moved.
        self.viewport.0 = self.jump_y;
        self.follow();
    }

    /// The page the view is at, where pages are scrolled through.
    fn follow(&mut self) {
        if self.continuous() {
            let (top, height) = self.window_now();
            self.page = self.leaves.get(viewers::leaf_at(&self.leaves, top + height * 0.3)).map_or(0, |leaf| leaf.page);
        }
    }

    /// Asks for a picture of what the reader looks at now.
    fn ask_pictures(&mut self, scale: f32) {
        if self.facts.is_none() || self.size.0 < 1.0 || self.size.1 < 1.0 {
            return;
        }
        let page = if self.continuous() {
            let wanted = self.in_view();
            // Pictures of pages out of view are let go.
            for at in 0..self.pics.len() {
                if !wanted.contains(&at) && self.pics[at].image.is_some() {
                    self.pics[at] = Pic::default();
                    if let Some(leaf) = self.leaves.get(at) {
                        self.rows.set_row_data(at, self.row(leaf));
                    }
                }
            }
            // One page at a time, the nearest to the middle of the view first.
            if self.inflight.is_some_and(|page| wanted.contains(&page)) {
                return;
            }
            let (top, height) = self.window_now();
            let middle = viewers::leaf_at(&self.leaves, top + height / 2.0);
            let next = wanted
                .filter(|at| self.pics.get(*at).is_some_and(|pic| !pic.fresh && !pic.failed))
                .min_by_key(|at| at.abs_diff(middle));
            let Some(page) = next else { return };
            self.inflight = Some(page);
            page
        } else {
            self.page
        };
        self.serial += 1;
        let grid = self.grid();
        let view = View {
            page,
            // A sheet fills the pane; a page leaves room for the scroll bar and a margin.
            width: if grid { self.size.0 } else { self.base_width() },
            height: self.size.1,
            scale,
            zoom: self.zoom,
            scroll_x: self.scroll.0,
            scroll_y: self.scroll.1,
            // As in Outlook, a file looks as its author made it in both themes.
            dark: false,
            serial: self.serial,
        };
        if let Some(session) = &self.session {
            session.show(view);
        }
    }

    fn show(&mut self, frame: Frame) {
        let bytes = frame.width as usize * frame.height as usize * 4;
        if frame.width == 0 || frame.height == 0 || frame.rgba.len() != bytes {
            self.note = Refusal::Unreadable.message();
            return;
        }
        let pixels = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&frame.rgba, frame.width, frame.height);
        let image = Image::from_rgba8(pixels);
        self.stage = Stage::Ready;
        let partial = frame.partial || self.facts.as_ref().is_some_and(|f| f.partial);
        let mut notes: Vec<String> = Vec::new();
        if viewers::has_macros(&self.source.name) {
            notes.push(i18n::tr("This file contains macros, which were not run.").into());
        }
        if partial {
            notes.push(i18n::tr("Part of this file is not shown here. Open or save it to see all of it.").into());
        }
        self.note = notes.join(" ");
        if self.continuous() {
            if frame.serial == self.serial {
                self.inflight = None;
            }
            // A picture for a page that has scrolled away by now is not kept.
            if self.in_view().contains(&frame.page) && frame.page < self.pics.len() {
                let fresh = (frame.logical_width - self.page_width).abs() < 0.5;
                self.pics[frame.page] = Pic { image: Some(image), fresh, failed: false };
                if let Some(leaf) = self.leaves.get(frame.page) {
                    self.rows.set_row_data(frame.page, self.row(leaf));
                }
            }
            return;
        }
        self.picture = image;
        self.picture_size = (frame.logical_width, frame.logical_height);
        if self.grid() {
            // Only the newest answer says where a sheet's view really is.
            if frame.serial == self.serial {
                self.scroll = (frame.scroll_x, frame.scroll_y);
            }
        } else {
            self.lay();
        }
    }

    /// Goes to a page, slide or sheet.
    fn turn(&mut self, to: usize, scale: f32) {
        if to >= self.pages() {
            return;
        }
        self.ask.clear();
        if self.continuous() {
            let Some(leaf) = self.leaves.get(to).copied() else { return };
            self.jump_to(leaf.y - viewers::PAGE_GAP);
            self.page = to;
        } else if to != self.page {
            self.page = to;
            self.scroll = (0.0, 0.0);
            self.jump_to(0.0);
        } else {
            return;
        }
        self.mark();
        self.ask_pictures(scale);
    }

    /// The marks to draw: what was found and what is selected, on the pages in view.
    fn mark(&mut self) {
        let wanted = self.in_view();
        let mut out = Vec::new();
        if self.continuous() {
            let found = self.hits.iter().enumerate().flat_map(|(at, hit)| {
                let kind = if at == self.hit { 2 } else { 1 };
                hit.iter().map(move |mark| (mark, kind))
            });
            for (mark, kind) in found.chain(self.selection.iter().map(|mark| (mark, 0))) {
                if out.len() >= MAX_MARKS {
                    break;
                }
                let Some(leaf) = self.leaves.get(mark.page) else { continue };
                if wanted.contains(&mark.page) {
                    out.push(FileMark {
                        x: mark.x * self.page_width,
                        y: leaf.y + mark.y * leaf.height,
                        width: mark.w * self.page_width,
                        height: mark.h * leaf.height,
                        kind,
                    });
                }
            }
        }
        self.marks.set_vec(out);
        self.marked = wanted;
    }

    /// Moves the view to the found place the reader is at, if it is out of view.
    fn reveal_hit(&mut self) {
        let Some(mark) = self.hits.get(self.hit).and_then(|hit| hit.first()).copied() else { return };
        let Some(leaf) = self.leaves.get(mark.page).copied() else { return };
        let (top, height) = self.window_now();
        let y = leaf.y + mark.y * leaf.height;
        if y < top + 16.0 || y > top + height - 48.0 {
            self.jump_to(y - height * 0.3);
        }
    }

    fn found(&self) -> String {
        if self.query.is_empty() {
            String::new()
        } else if self.searching {
            i18n::tr("Searching…").into()
        } else if self.hits.is_empty() {
            i18n::tr("No results").into()
        } else if self.more {
            i18n::tr2("{} of the first {}", &(self.hit + 1), &self.hits.len())
        } else {
            i18n::tr2("{} of {}", &(self.hit + 1), &self.hits.len())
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
            picture: if self.grid() { self.picture.clone() } else { Image::default() },
            picture_width: if self.grid() { self.picture_size.0 } else { self.page_width },
            picture_height: self.picture_size.1,
            grid: self.grid(),
            page: self.page as i32,
            pages: self.pages() as i32,
            position: self.label(self.page).into(),
            tabs: ModelRc::new(VecModel::from(tabs)),
            zoom: format!("{}%", (self.zoom * 100.0).round() as i32).into(),
            // The address reads left to right whatever surrounds it.
            ask: if self.ask.is_empty() { SharedString::new() } else { crate::bidi::isolate_ltr(&self.ask).into() },
            ask_host: viewers::link_host(&self.ask).into(),
            can_open: self.source.can_open,
            continuous: self.continuous(),
            content_height: self.content,
            jump: self.jump,
            jump_y: self.jump_y,
            text: self.has_text(),
            selected: !self.selected.is_empty(),
            found: self.found().into(),
        }
    }

    /// A click on the pages lets go of a selection. It follows nothing: a
    /// link under it is only asked about. True when a selection was let go.
    fn click(&mut self, x: f32, y: f32) -> bool {
        let had = !self.selection.is_empty() || !self.selected.is_empty() || !self.ask.is_empty();
        // A link asked about by an earlier click is let go: the session
        // answers only the newest click.
        self.ask.clear();
        self.select_serial += 1;
        self.selection.clear();
        self.selected.clear();
        if had {
            self.mark();
        }
        // Only a point on a page: the desk between pages has no links.
        let on_page = (0.0..=self.page_width).contains(&x)
            && self.leaves.get(viewers::leaf_at(&self.leaves, y)).is_some_and(|leaf| (leaf.y..=leaf.y + leaf.height).contains(&y));
        if on_page {
            if let (Some(spot), Some(session)) = (viewers::spot(&self.leaves, self.page_width, x, y), &self.session) {
                session.hit(spot.page, spot.x, spot.y);
            }
        }
        had
    }

    /// Find: every place the words are; the view goes to the first when
    /// the answer comes.
    fn find(&mut self, text: &str) {
        self.query = text.trim().chars().take(200).collect();
        self.find_serial += 1;
        self.hits.clear();
        self.hit = 0;
        self.more = false;
        self.searching = !self.query.is_empty() && self.has_text() && self.session.is_some();
        if self.searching {
            if let Some(session) = &self.session {
                session.find(self.query.clone(), self.find_serial);
            }
        }
        self.mark();
    }

    /// The pane was given this much room.
    fn resize(&mut self, width: f32, height: f32, scale: f32) -> bool {
        if !width.is_finite() || !height.is_finite() || ((self.size.0 - width).abs() < 0.5 && (self.size.1 - height).abs() < 0.5) {
            return false;
        }
        let wider = (self.size.0 - width).abs() >= 0.5;
        self.size = (width, height);
        if self.facts.is_some() {
            // A sheet is drawn for the whole pane; pages only care how wide it is.
            if wider && !self.grid() {
                self.relay();
            }
            self.settle();
            self.ask_pictures(scale);
        }
        true
    }

    /// The pane scrolled its pages, or its height changed. True when the
    /// page the view is at changed.
    fn scrolled(&mut self, top: f32, height: f32, scale: f32) -> bool {
        if !top.is_finite() || !height.is_finite() {
            return false;
        }
        self.viewport = (top.max(0.0), height.max(0.0));
        if !self.continuous() {
            return false;
        }
        let before = self.page;
        self.follow();
        if self.in_view() != self.marked {
            self.mark();
        }
        self.ask_pictures(scale);
        before != self.page
    }
}

/// Device pixels per logical pixel where a preview is shown.
fn scale_of(id: u32) -> f32 {
    let main = main_window().map(|(ui, _)| ui.window().scale_factor());
    with_surface(id, |s| s.window.as_ref().map(|w| w.window().scale_factor())).flatten().or(main).unwrap_or(1.0)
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

/// Shows every preview in the main window's theme, language and direction.
pub(crate) fn sync_look() {
    for id in ids_of(|_| true) {
        paint(id);
        #[cfg(windows)]
        if let Some(window) = with_surface(id, |s| s.window.as_ref().map(|w| w.clone_strong())).flatten() {
            crate::window_theme::apply(window.window(), window.get_dark());
        }
    }
}

fn action(id: u32, name: &str) {
    let scale = scale_of(id);
    match name {
        "back" => {
            close(id);
        }
        "prev" | "next" | "first" | "last" => {
            with_surface(id, |s| {
                let to = match name {
                    "prev" => s.page.saturating_sub(1),
                    "next" => (s.page + 1).min(s.pages() - 1),
                    "first" => 0,
                    _ => s.pages() - 1,
                };
                s.turn(to, scale);
            });
            paint(id);
        }
        "zoom-in" | "zoom-out" | "fit" => {
            with_surface(id, |s| {
                s.zoom = match name {
                    "zoom-in" => s.zoom * 1.25,
                    "zoom-out" => s.zoom / 1.25,
                    _ => 1.0,
                }
                .clamp(viewers::MIN_ZOOM, viewers::MAX_ZOOM);
                s.relay();
                s.ask_pictures(scale);
            });
            paint(id);
        }
        "find-next" | "find-prev" => {
            with_surface(id, |s| {
                if s.hits.is_empty() {
                    return;
                }
                let count = s.hits.len();
                s.hit = if name == "find-next" { (s.hit + 1) % count } else { (s.hit + count - 1) % count };
                s.reveal_hit();
                s.mark();
                s.ask_pictures(scale);
            });
            paint(id);
        }
        "copy-text" => {
            let text = with_surface(id, |s| s.selected.clone()).unwrap_or_default();
            if !text.is_empty() {
                let copied = with_clipboard(|clipboard| clipboard.set_text(text).is_ok());
                status(if copied { i18n::tr("Copied the selected text.") } else { i18n::tr("Couldn't copy the text.") });
            }
        }
        "window" => pop_out(id),
        "save" => save(id),
        "print" => {
            if let Some(source) = with_surface(id, |s| s.source.clone()) {
                print(source);
            }
        }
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

fn tab(id: u32, i: i32) {
    if i >= 0 {
        let scale = scale_of(id);
        with_surface(id, |s| s.turn(i as usize, scale));
        paint(id);
    }
}

/// The wheel or the arrow keys over a sheet: the engine scrolls, not the pane.
fn scroll(id: u32, dx: f32, dy: f32) {
    let scale = scale_of(id);
    with_surface(id, |s| {
        if !s.grid() || !dx.is_finite() || !dy.is_finite() {
            return;
        }
        let zoom = s.zoom.max(viewers::MIN_ZOOM) as f64;
        s.scroll = ((s.scroll.0 - dx as f64 / zoom).max(0.0), (s.scroll.1 - dy as f64 / zoom).max(0.0));
        s.ask_pictures(scale);
    });
}

fn viewport(id: u32, top: f32, height: f32) {
    let scale = scale_of(id);
    if with_surface(id, |s| s.scrolled(top, height, scale)) == Some(true) {
        paint(id);
    }
}

fn click(id: u32, x: f32, y: f32) {
    if with_surface(id, |s| s.click(x, y)) == Some(true) {
        paint(id);
    }
}

/// A drag over the pages selects the text between its ends.
fn drag(id: u32, x: f32, y: f32, to_x: f32, to_y: f32) {
    with_surface(id, |s| {
        if !s.has_text() {
            return;
        }
        let (Some(from), Some(to)) =
            (viewers::spot(&s.leaves, s.page_width, x, y), viewers::spot(&s.leaves, s.page_width, to_x, to_y))
        else {
            return;
        };
        s.select_serial += 1;
        if let Some(session) = &s.session {
            session.select(from, to, s.select_serial);
        }
    });
}

fn find(id: u32, text: &str) {
    with_surface(id, |s| s.find(text));
    paint(id);
}

fn resized(id: u32, width: f32, height: f32) {
    let scale = scale_of(id);
    if with_surface(id, |s| s.resize(width, height, scale)) == Some(true) {
        paint(id);
    }
}

/// Closes one preview. A window under an open "Save as" waits for it: on macOS nobody
/// would hear from that any more. Returns false then.
fn close(id: u32) -> bool {
    let waits = with_surface(id, |s| {
        s.closes = s.panel;
        s.panel
    });
    if waits == Some(true) {
        return false;
    }
    let Some(surface) = SURFACES.with(|s| {
        let mut all = s.try_borrow_mut().ok()?;
        all.iter().position(|s| s.id == id).map(|at| all.remove(at))
    }) else {
        return true;
    };
    if let Some(window) = &surface.window {
        let _ = window.hide();
        // This may run inside one of the window's own callbacks: let it
        // return before the window is dropped.
        slint::Timer::single_shot(std::time::Duration::from_millis(0), move || drop(surface));
    } else {
        clear_pane();
    }
    true
}

/// "Save as" over this window was answered or cancelled.
fn panel_ended(id: u32) {
    let closes = with_surface(id, |s| {
        s.panel = false;
        s.closes
    });
    if closes == Some(true) {
        close(id);
    }
}

/// Moves the reading pane's preview to a window of its own.
fn pop_out(id: u32) {
    let Some(source) = with_surface(id, |s| s.source.clone()) else { return };
    show_window(source, Some(id));
}

pub(crate) fn open_message(source: Source) {
    show_window(source, None);
}

pub(crate) fn external(path: std::path::PathBuf) {
    let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
        return;
    };
    show_window(
        Source {
            account: String::new(),
            kind: "external".into(),
            id: String::new(),
            file: path.to_string_lossy().into_owned(),
            name: name.to_owned(),
            can_open: false,
        },
        None,
    );
}

fn show_window(source: Source, previous: Option<u32>) {
    let Ok(window) = FileWindow::new() else { return };
    window.global::<crate::Keys>().on_latin(|text| crate::keyboard_layout::normalize_shortcut_key(&text).into());
    window.window().on_winit_window_event(|_, event| {
        crate::physical_key::note(event);
        slint::winit_030::EventResult::Propagate
    });
    if let Some(id) = previous {
        close(id);
    }
    let id = next() as u32;
    window.on_action(move |name| action(id, name.as_str()));
    window.set_app_menu(cfg!(target_os = "macos"));
    window.on_ask_to_quit(|| {
        if let Some((ui, _)) = main_window() {
            ui.invoke_ask_to_quit();
        }
    });
    window.on_tab(move |i| tab(id, i));
    window.on_scroll(move |dx, dy| scroll(id, dx, dy));
    window.on_click(move |x, y| click(id, x, y));
    window.on_drag(move |x, y, to_x, to_y| drag(id, x, y, to_x, to_y));
    window.on_viewport(move |top, height| viewport(id, top, height));
    window.on_find(move |text| find(id, text.as_str()));
    window.on_resized(move |w, h| resized(id, w, h));
    window.window().on_close_requested(move || {
        if close(id) {
            slint::CloseRequestResponse::HideWindow
        } else {
            slint::CloseRequestResponse::KeepWindowShown
        }
    });
    if let Some((ui, _)) = main_window() {
        window.set_dark(ui.get_dark());
        window.set_rtl(ui.get_rtl());
    }
    let shown = window.show();
    if shown.is_ok() {
        #[cfg(windows)]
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
    // Said before asking for a place; the job refuses it too.
    if let Some(why) = attachments::unsafe_to_save(&source.name) {
        status(&why);
        return;
    }
    let Some((ui, _)) = main_window() else { return };
    if window.is_some() && with_surface(id, |s| std::mem::replace(&mut s.panel, true)) != Some(false) {
        return; // It is open already.
    }
    let dialog = rfd::AsyncFileDialog::new().set_title(i18n::tr("Save attachment")).set_file_name(&source.name);
    // Started here, on the UI thread (macOS needs that), and awaited on another.
    let dialog = match &window {
        Some(window) => dialog.set_parent(&window.window().window_handle()).save_file(),
        None => dialog.set_parent(&ui.window().window_handle()).save_file(),
    };
    let saving = crate::leaving::FileSave::begin();
    std::thread::spawn(move || {
        let file = attachments::block_on(dialog);
        if source.kind == "external" {
            use std::io::Write;
            let mut saving = saving;
            let failed = file.is_some_and(|file| {
                saving.chosen();
                let result = crate::mail_files::read(std::path::Path::new(&source.file)).and_then(|bytes| {
                    crate::message_view::atomic_save(file.path(), &Default::default(), |f| Ok(f.write_all(&bytes)?))
                });
                if result.is_err() {
                    saving.failed();
                }
                result.is_err()
            });
            let _ = slint::invoke_from_event_loop(move || {
                panel_ended(id);
                if failed {
                    status(crate::i18n::tr("Cannot save message."));
                }
            });
            return;
        }
        let _ = slint::invoke_from_event_loop(move || {
            // Until the job in the queue counts by itself.
            let _saving = saving;
            panel_ended(id);
            let Some(file) = file else { return };
            let path = file.path().to_string_lossy().into_owned();
            let mut job = job("save-attachment", &source);
            job["path"] = path.into();
            run_job(job);
        });
    });
}

/// Save all attachments: first the reader chooses which, every file ticked
/// to begin with; then the one folder they all go to. A file already there
/// is never replaced; the new one gets a number.
pub(crate) fn save_all(sources: Vec<Source>) {
    let Some((ui, _)) = main_window() else { return };
    if sources.is_empty() {
        return;
    }
    CHOICE.with(|c| *c.borrow_mut() = sources.into_iter().map(|source| (source, true)).collect());
    show_choice();
    ui.set_save_all_open(true);
}

/// Ticks or unticks one of the files offered.
fn tick(files: &mut [(Source, bool)], i: i32) {
    if let Some((_, picked)) = usize::try_from(i).ok().and_then(|i| files.get_mut(i)) {
        *picked = !*picked;
    }
}

fn tick_every(files: &mut [(Source, bool)], picked: bool) {
    for file in files {
        file.1 = picked;
    }
}

/// The dialog's rows, and how many are ticked.
fn choice_rows(files: &[(Source, bool)]) -> (Vec<SaveChoice>, i32) {
    let rows = files.iter().map(|(source, picked)| SaveChoice { name: source.name.as_str().into(), picked: *picked });
    (rows.collect(), files.iter().filter(|(_, picked)| *picked).count() as i32)
}

/// The ticked files, in the order they were offered.
fn ticked(files: Vec<(Source, bool)>) -> Vec<Source> {
    files.into_iter().filter(|(_, picked)| *picked).map(|(source, _)| source).collect()
}

fn show_choice() {
    let Some((ui, _)) = main_window() else { return };
    let (rows, picked) = CHOICE.with(|c| choice_rows(&c.borrow()));
    ui.set_save_all_files(ModelRc::new(VecModel::from(rows)));
    ui.set_save_all_picked(picked);
}

/// The dialog is closed: with Save, the ticked files go where the reader says.
fn save_all_done(save: bool) {
    let Some((ui, _)) = main_window() else { return };
    let sources = ticked(CHOICE.with(|c| std::mem::take(&mut *c.borrow_mut())));
    ui.set_save_all_open(false);
    show_choice();
    let Some(store) = crate::DB.with(|d| d.borrow().clone()) else { return };
    if !save || sources.is_empty() {
        return;
    }
    let dialog = rfd::AsyncFileDialog::new()
        .set_title(i18n::tr("Save all attachments"))
        .set_parent(&ui.window().window_handle())
        .pick_folder();
    let saving = crate::leaving::FileSave::begin();
    std::thread::spawn(move || {
        let mut saving = saving;
        let Some(folder) = attachments::block_on(dialog) else { return };
        saving.chosen();
        let folder = folder.path().to_owned();
        let (missed, marked) = save_files(&sources, &folder, |source| load(&store, source));
        if !missed.is_empty() {
            saving.failed();
        }
        let message = save_report(&folder, sources.len(), &missed, marked);
        let _ = slint::invoke_from_event_loop(move || status(&message));
    });
}

/// Writes every file it can and gives the names of the ones it could not:
/// one file that fails does not stop the rest, and leaves no part of itself.
/// Also whether every file written was marked as downloaded.
fn save_files(
    sources: &[Source],
    folder: &std::path::Path,
    read: impl Fn(&Source) -> Result<(String, Vec<u8>), String>,
) -> (Vec<String>, bool) {
    let mut missed = Vec::new();
    let mut marked = true;
    for source in sources {
        let written = read(source)
            .and_then(|(name, bytes)| attachments::write_new(folder, &name, &bytes).map_err(|e| e.to_string()));
        match written {
            Ok((_, mark)) => marked &= mark,
            Err(_) => missed.push(source.name.clone()),
        }
    }
    (missed, marked)
}

fn save_report(folder: &std::path::Path, all: usize, missed: &[String], marked: bool) -> String {
    let place = crate::bidi::isolate_ltr(&folder.display().to_string());
    let names = missed.iter().map(|name| crate::bidi::isolate_auto(name)).collect::<Vec<_>>().join(", ");
    let mut report = if missed.is_empty() {
        i18n::tr1("Saved the attachments to {}.", &place)
    } else if missed.len() >= all {
        i18n::tr1("Couldn't save the attachments to {}.", &place)
    } else {
        i18n::tr2("Saved the other attachments to {}. Couldn't save: {}", &place, &names)
    };
    // Why, for the first file Bareed never saves, and a disk that keeps no mark.
    let why = missed.iter().find_map(|name| attachments::unsafe_to_save(name));
    for note in why.into_iter().chain((!marked).then(|| attachments::unmarked_note().to_owned())) {
        report.push(' ');
        report.push_str(&note);
    }
    report
}

fn with_clipboard<R: Default>(f: impl FnOnce(&mut arboard::Clipboard) -> R) -> R {
    CLIPBOARD.with(|slot| {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = arboard::Clipboard::new().ok();
        }
        slot.as_mut().map(f).unwrap_or_default()
    })
}

/// Copy: the file goes on the clipboard under its own name, to paste into a
/// folder or another message. Only kinds of file Bareed would also open in
/// another app: a program is never put where one paste runs it.
pub(crate) fn copy(source: Source) {
    let Some(store) = crate::DB.with(|d| d.borrow().clone()) else { return };
    std::thread::spawn(move || {
        let copied = copy_file(&source, |source| load(&store, source), |name, bytes| {
            crate::security::handoff::write_named(&store.root, &source.account, name, bytes).map_err(|e| e.to_string())
        });
        let account = source.account.clone();
        let _ = slint::invoke_from_event_loop(move || {
            let message = copied.and_then(|(name, path)| {
                if with_clipboard(|clipboard| clipboard.set().file_list(&[&path]).is_ok()) {
                    COPIED.with(|copied| *copied.borrow_mut() = Some((account, path)));
                    Ok(i18n::tr1("Copied {}. Paste it where you want it.", &crate::bidi::isolate_auto(&name)))
                } else {
                    Err(i18n::tr("Couldn't copy the file.").to_owned())
                }
            });
            status(&match message {
                Ok(message) | Err(message) => message,
            });
        });
    });
}

/// The copy that goes on the clipboard: the file's name, and where its
/// copy lies. A kind of file Bareed does not hand to other apps is refused
/// before anything is written.
fn copy_file(
    source: &Source,
    read: impl FnOnce(&Source) -> Result<(String, Vec<u8>), String>,
    write: impl FnOnce(&str, &[u8]) -> Result<PathBuf, String>,
) -> Result<(String, PathBuf), String> {
    let (name, bytes) = read(source)?;
    if !attachments::openable(&name) {
        return Err(i18n::tr1(
            "Bareed copies only documents, pictures and media, so it won't copy {}. Use Save as if you trust the sender.",
            &crate::bidi::isolate_auto(&name),
        ));
    }
    let path = write(&name, &bytes)?;
    Ok((name, path))
}

/// Takes the one place there is for printing. False while a file is being
/// printed, and while an earlier print that was given up on is still
/// stuck drawing: prints never pile up.
fn may_print() -> Option<PrintPlace> {
    (!viewers::printing() && !PRINTING.swap(true, Ordering::SeqCst)).then_some(PrintPlace)
}

/// The one place there is for printing, given back when this is dropped:
/// when the print is over, however it ends.
struct PrintPlace;

impl Drop for PrintPlace {
    fn drop(&mut self) {
        PRINTING.store(false, Ordering::SeqCst);
    }
}

/// Quick print: the whole file goes straight to this computer's default
/// printer, a page at a time, with no window on the way. The printer gets
/// pictures Bareed drew: nothing in the file runs.
pub(crate) fn quick_print(source: Source) {
    let Some(store) = crate::DB.with(|d| d.borrow().clone()) else { return };
    let Some(place) = may_print() else {
        status(i18n::tr("Bareed is still printing another file. Try again when it is done."));
        return;
    };
    status(i18n::tr("Preparing the file to print…"));
    std::thread::spawn(move || {
        let message = match quick_print_file(&store, &source) {
            Ok(message) | Err(message) => message,
        };
        drop(place);
        let _ = slint::invoke_from_event_loop(move || status(&message));
    });
}

fn fault(fault: spool::Fault) -> String {
    match fault {
        spool::Fault::NoPrinter => i18n::tr("Bareed found no default printer. Choose Print… to pick a printer.").into(),
        spool::Fault::Failed | spool::Fault::NoDialog => {
            i18n::tr("The printer didn't take the file. Choose Print… to try another way.").into()
        }
        spool::Fault::Cancelled => i18n::tr("Nothing was printed.").into(),
    }
}

fn quick_print_file(store: &store::Store, source: &Source) -> Result<String, String> {
    let (name, bytes) = load(store, source)?;
    let kind = viewers::detect(&name, &bytes).map_err(Refusal::message)?;
    let job = spool::Job::start(&name).map_err(fault)?;
    let (pages, left_out) = print_to(job, |each| viewers::print_each(kind, &name, bytes, each))?;
    Ok(sent(&name, pages, left_out))
}

/// What the reader is told once a job has gone to the printer.
fn sent(name: &str, pages: usize, left_out: bool) -> String {
    let shown = crate::bidi::isolate_auto(name);
    if left_out {
        i18n::tr2("Sent the first {} pages of {} to the printer. Open or save it to print all of it.", &pages, &shown)
    } else {
        i18n::tr1("Sent {} to the printer.", &shown)
    }
}

/// Feeds a print job the pages `draw` makes, one at a time, and sends it.
/// The job is called off if a page cannot be drawn or the printer refuses one.
fn print_to(
    job: spool::Job,
    draw: impl FnOnce(Box<dyn FnMut(Frame) -> bool + Send>) -> Result<(usize, bool), Refusal>,
) -> Result<(usize, bool), String> {
    let job = Arc::new(Mutex::new(Some(job)));
    let refused = Arc::new(Mutex::new(None));
    let (pages, said) = (job.clone(), refused.clone());
    let drawn = draw(Box::new(move |frame| {
        let mut job = pages.lock().unwrap_or_else(|e| e.into_inner());
        let Some(job) = job.as_mut() else { return false };
        match job.page(&frame) {
            Ok(()) => true,
            Err(fault) => {
                *said.lock().unwrap_or_else(|e| e.into_inner()) = Some(fault);
                false
            }
        }
    }));
    // Taken back here: a page drawn after this is not printed, and a job
    // dropped without being sent is called off.
    let job = job.lock().unwrap_or_else(|e| e.into_inner()).take();
    if let Some(refusal) = refused.lock().unwrap_or_else(|e| e.into_inner()).take() {
        return Err(fault(refusal));
    }
    let done = drawn.map_err(Refusal::message)?;
    match job {
        Some(job) => job.finish().map_err(fault)?,
        None => return Err(fault(spool::Fault::Failed)),
    }
    Ok(done)
}

/// Print…: the system's print dialog, for choosing a printer and its
/// settings, then every page sent there as a picture. Where there is no
/// such dialog, the pictures go into a print view, as Bareed prints
/// messages. Nothing in the file runs on the way.
pub(crate) fn print(source: Source) {
    let Some(store) = crate::DB.with(|d| d.borrow().clone()) else { return };
    let Some(place) = may_print() else {
        status(i18n::tr("Bareed is still printing another file. Try again when it is done."));
        return;
    };
    status(i18n::tr("Preparing the file to print…"));
    std::thread::spawn(move || {
        let message = match print_file(&store, &source) {
            Ok(message) | Err(message) => message,
        };
        drop(place);
        let _ = slint::invoke_from_event_loop(move || status(&message));
    });
}

fn print_file(store: &store::Store, source: &Source) -> Result<String, String> {
    let (name, bytes) = load(store, source)?;
    let kind = viewers::detect(&name, &bytes).map_err(Refusal::message)?;
    match spool::Job::choose(&name) {
        Ok(job) => {
            let (pages, left_out) = print_to(job, |each| viewers::print_each(kind, &name, bytes, each))?;
            return Ok(sent(&name, pages, left_out));
        }
        // No system dialog here: the print view.
        Err(spool::Fault::NoDialog) => {}
        Err(other) => return Err(fault(other)),
    }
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
img:last-of-type{{break-after:auto;page-break-after:auto}}@media print{{p.screen{{display:none}}}}</style>\n</head>\n<body>\n<p class=\"screen\">{}</p>\n",
        lang.code(),
        lang.html_dir(),
        crate::print::escape_html(name),
        crate::print::escape_html(i18n::tr("Use Ctrl+P / ⌘P to print or save as PDF")),
    );
    if left_out {
        // Printed too: the paper says it is not the whole file.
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
mod tests;
