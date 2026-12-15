//! Native layout of HTML mail.
//!
//! The sanitized reader copy is parsed into a box tree (`tree`), laid out
//! like a browser would at the width of the reading pane (`engine`, with
//! text measured by `text`), and handed to Slint as a flat list of
//! positioned items. Slint paints the list and takes no layout decisions,
//! so what the browser gate measures is what the reader sees.
//!
//! Nothing here loads anything. Pictures arrive from the picture worker
//! after the policy has decided, attached to the blocks this module made.
pub(crate) mod css;
mod engine;
#[cfg(test)]
pub(crate) mod gate;
mod select;
#[cfg(test)]
mod tests;
mod text;
mod tree;

use super::{tokens, Block, CachedImage, StartTag, Token};
pub(crate) use css::{attribute, background, body, classes};
use engine::{Item, Kind, Picture};
use slint::{Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
pub(crate) use tree::{reader_tokens, Style};

/// One parsed message. Every block made from it shares it.
pub(crate) struct Document {
    tree: tree::Tree,
    leaves: Vec<tree::Leaf>,
}

pub(crate) fn structured(html: &str) -> bool {
    [
        "<table",
        " data-reader=",
        " dir=",
        " background=",
        " style=",
        " class=",
        " bgcolor=",
        " align=",
        " width=",
        " height=",
    ]
    .iter()
    .any(|s| html.contains(s))
}

/// A message of plain paragraphs needs no second copy: the ordinary rich
/// body shows it. Tables and authored presentation need the layout.
pub(crate) fn uses_layout(html: &str) -> bool {
    structured(html)
        && tree::parse(html).is_some_and(|(tree, leaves)| {
            tree.root.styled() || leaves.iter().any(|leaf| leaf.style.is_backdrop)
        })
}

/// Text and picture leaves of a message in document order, or None when the
/// message is over a budget and the reader should show rich text instead.
pub(crate) fn layout(html: &str) -> Option<Vec<Block>> {
    let (tree, leaves) = tree::parse(html)?;
    let doc = Arc::new(Document { tree, leaves });
    Some(
        doc.leaves
            .iter()
            .map(|leaf| Block {
                doc: Some(doc.clone()),
                style: leaf.style,
                link: leaf.link.clone(),
                text: leaf.text.clone(),
                is_markdown: leaf.is_markdown,
                src: leaf.src.clone(),
                pixels: None,
                font_px: leaf.style.size.round() as i32,
                failed: false,
                label: leaf.label.clone(),
                rtl: leaf.rtl,
            })
            .collect(),
    )
}

/// What the picture worker resolved for one leaf.
struct Seen {
    pixels: Option<CachedImage>,
    failed: bool,
}

struct Shown {
    doc: Arc<Document>,
    seen: HashMap<usize, Seen>,
    /// What each link is called: its words. Made once for the message.
    names: HashMap<String, String>,
    /// Its pictures are allowed or still being decided, so one that says
    /// only its width keeps a likely room. Not when they are blocked: a
    /// picture that will not come leaves no hole.
    room: std::cell::Cell<bool>,
    /// The text as shaped for one window scale. Shaping does not depend on
    /// the width, so a pane being resized only breaks the lines again.
    shaped: RefCell<(f32, HashMap<usize, text::Shaped>)>,
}

impl Shown {
    /// What a link box or a linked picture is called: the words of the
    /// link, or else where it leads.
    fn named(&self, link: &str) -> String {
        self.names.get(link).map(String::as_str).unwrap_or(link).chars().take(160).collect()
    }

    fn picture(&self, leaf: &tree::Leaf) -> Picture {
        match self.seen.get(&leaf.style.leaf) {
            // A tracking pixel is never worth a place on the page.
            _ if pixel(&leaf.style) => Picture::Absent,
            Some(Seen { pixels: Some(image), .. }) => {
                Picture::Sized(image.pixels.width() as f32, image.pixels.height() as f32)
            }
            // A picture that failed keeps a place and says so.
            Some(Seen { failed: true, .. }) => Picture::Failed,
            // Not loaded yet: a size learned earlier keeps the page from
            // jumping when the pixels arrive. Otherwise the picture keeps
            // the room it declared and no more.
            _ => match known(&leaf.src).or_else(|| carried(&leaf.src)) {
                Some((w, h)) if !leaf.style.is_backdrop => Picture::Sized(w, h),
                _ if self.seen.contains_key(&leaf.style.leaf) && leaf.style.reserve() => Picture::Unknown,
                // Only its width is said. It keeps room of a likely shape
                // until its own is known, so that what is under it moves
                // little when it arrives, and never by more than this.
                _ if self.room.get() && self.seen.contains_key(&leaf.style.leaf) => match provisional(&leaf.style) {
                    Some((w, h)) => Picture::Sized(w, h),
                    None => Picture::Absent,
                },
                _ => Picture::Absent,
            },
        }
    }
}

/// Room for a picture that says its width and not its height: twice as
/// wide as tall, the commonest shape of a picture in mail, and no taller
/// than `PROVISIONAL`.
fn provisional(style: &Style) -> Option<(f32, f32)> {
    let (w, h) = style.declared();
    (!style.is_backdrop && w >= 32. && h <= 0.).then(|| (w, (w / 2.).min(PROVISIONAL)))
}

const PROVISIONAL: f32 = 240.;

/// A picture that keeps room on the page before it is loaded.
pub(crate) fn roomy(style: &Style) -> bool {
    style.reserve() || provisional(style).is_some()
}

/// What each link of a message is called: the words of the link.
fn names(leaves: &[tree::Leaf]) -> HashMap<String, String> {
    let mut names: HashMap<String, String> = HashMap::new();
    for leaf in leaves.iter().filter(|leaf| !leaf.link.is_empty() && leaf.src.is_empty()) {
        let label = leaf.label.trim();
        if label.is_empty() {
            continue;
        }
        let name = names.entry(leaf.link.clone()).or_default();
        if name.len() < 640 {
            if !name.is_empty() {
                name.push(' ');
            }
            name.push_str(label);
        }
    }
    names
}

/// Declared as one pixel or less each way.
fn pixel(style: &Style) -> bool {
    let (w, h) = style.declared();
    !style.is_backdrop && (w > 0. || h > 0.) && w <= 1. && h <= 1.
}

/// Sizes of pictures decoded in this session, by source. A message opened
/// again reserves the room of its pictures before they are loaded again.
/// Nothing is fetched to learn a size.
static SIZES: std::sync::Mutex<Option<HashMap<[u8; 16], (u16, u16)>>> = std::sync::Mutex::new(None);
const SIZES_KEPT: usize = 4096;

fn key(src: &str) -> [u8; 16] {
    use sha2::{Digest, Sha256};
    let mut key = [0; 16];
    key.copy_from_slice(&Sha256::digest(src.as_bytes())[..16]);
    key
}

fn known(src: &str) -> Option<(f32, f32)> {
    let sizes = SIZES.lock().unwrap_or_else(|e| e.into_inner());
    let (w, h) = *sizes.as_ref()?.get(&key(src))?;
    Some((f32::from(w), f32::from(h)))
}

fn learn(src: &str, width: u32, height: u32) {
    let (Ok(w), Ok(h)) = (u16::try_from(width), u16::try_from(height)) else {
        return;
    };
    let mut sizes = SIZES.lock().unwrap_or_else(|e| e.into_inner());
    let sizes = sizes.get_or_insert_with(HashMap::new);
    if sizes.len() >= SIZES_KEPT {
        sizes.clear();
    }
    sizes.insert(key(src), (w, h));
}

/// A picture carried inside the message says its size in its first bytes.
fn carried(src: &str) -> Option<(f32, f32)> {
    src.starts_with("data:").then(|| engine::data_size(src)).flatten()
}

/// The messages on screen. A page is laid out again whenever its width
/// changes, so the parsed message has to outlive the call that showed it.
struct Screen {
    next: i32,
    shown: VecDeque<(i32, Rc<Shown>)>,
    shaper: Option<(f32, text::Shaper)>,
    /// Width of the reading pane and the window's scale, as last reported.
    width: f32,
    scale: f32,
    /// How far the top of the open message is above the top of the pane.
    offset: f32,
    pace: Pace,
    /// A width reported while a slow layout was resting.
    waiting: Option<f32>,
    /// The place of every character of the message the pointer is in, for
    /// one width and scale, with how much the page was shrunk to fit.
    map: Option<(i32, f32, f32, f32, Rc<select::Map>)>,
    /// The page last laid out, so that the pointer's first use of it does
    /// not lay it out a second time.
    laid: Option<(i32, f32, f32, Rc<engine::Page>, f32)>,
    chosen: Option<Chosen>,
    /// The last press of the button, whatever was under it.
    down: Option<Down>,
    /// The message the pointer last worked in. Zero: none.
    active: i32,
    /// The link the menu was opened on.
    menu_link: String,
    /// The link the keyboard is on: the message, and which of its stops.
    ring: Option<(i32, usize)>,
    /// How tall the reading pane is.
    view: f32,
    /// Pictures of the message being shown are expected, not blocked.
    expect: bool,
    /// How many times a message was laid out.
    layouts: usize,
}

/// What the reader has selected in a message, between two places. The
/// places are in the text of the message, not on one layout of it, so they
/// stay on the same words when the page is laid out again.
struct Chosen {
    doc: i32,
    anchor: select::Place,
    focus: select::Place,
    /// A second press chose a word. It stays chosen while the button is down.
    word: bool,
}

/// A press of the button in a message. It is kept apart from the selection:
/// a message of pictures has no text to select and its links still open.
struct Down {
    doc: i32,
    /// Where the button went down, on the page, and the link under it.
    at: (f32, f32),
    link: String,
    /// The pointer moved with the button down, or the press chose text:
    /// letting go follows no link.
    moved: bool,
    when: std::time::Instant,
}

/// A press this soon after another in the same spot chooses the word.
const TWICE: std::time::Duration = std::time::Duration::from_millis(500);
/// The pointer may shake this far during a click.
const SLOP: f32 = 4.;
/// The room the picture bar leaves, and the gap under it.
const STRIP: f32 = 45.;

/// A layout that takes long is not started again for every pixel of a
/// drag: the pane rests for a few times what the last one took, and then
/// lays out once for the newest width.
#[derive(Default)]
struct Pace {
    cost: std::time::Duration,
    at: Option<std::time::Instant>,
}

impl Pace {
    /// Layouts faster than this are done at once.
    const QUICK: std::time::Duration = std::time::Duration::from_millis(4);
    const LONGEST: std::time::Duration = std::time::Duration::from_millis(120);

    /// How long to rest before the next layout. Zero: now.
    fn rest(&self, now: std::time::Instant) -> std::time::Duration {
        let Some(at) = self.at.filter(|_| self.cost > Self::QUICK) else {
            return std::time::Duration::ZERO;
        };
        (at + (self.cost * 3).min(Self::LONGEST)).saturating_duration_since(now)
    }
}

thread_local! {
    static SCREEN: RefCell<Screen> = RefCell::new(Screen {
        next: 0,
        shown: VecDeque::new(),
        shaper: None,
        width: DEFAULT_WIDTH,
        scale: 1.,
        offset: 0.,
        pace: Pace::default(),
        waiting: None,
        map: None,
        laid: None,
        chosen: None,
        down: None,
        active: 0,
        menu_link: String::new(),
        ring: None,
        view: 0.,
        expect: true,
        layouts: 0,
    });
    static LATER: slint::Timer = slint::Timer::default();
}

/// Used until the reading pane has reported its width.
pub(crate) const DEFAULT_WIDTH: f32 = 680.;

/// Reading pane, compose preview and an interim copy can be alive together.
const KEPT: usize = 8;
/// How many of them keep their shaped text.
const SHAPED_KEPT: usize = 3;

/// Rows for the reading pane. A laid out message is one row: the page for
/// the pane's current width, and the document to lay out again when the
/// pane is resized.
pub(crate) fn rows(blocks: Vec<Block>) -> Vec<crate::BodyBlock> {
    let Some(doc) = blocks.iter().find_map(|b| b.doc.clone()) else {
        return blocks.into_iter().map(Block::display).collect();
    };
    let rtl = blocks.iter().find(|b| !b.text.is_empty()).is_some_and(|b| b.rtl);
    let seen = blocks
        .into_iter()
        .filter(|b| b.style.leaf > 0)
        .map(|b| {
            if let Some(image) = &b.pixels {
                learn(&b.src, image.pixels.width(), image.pixels.height());
            }
            (
                b.style.leaf,
                Seen {
                    pixels: b.pixels,
                    failed: b.failed,
                },
            )
        })
        .collect();
    let id = SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        screen.next = screen.next.wrapping_add(1).max(1);
        let id = screen.next;
        if screen.shown.len() >= KEPT {
            screen.shown.pop_front();
        }
        // Shaped text is the heavy part of a message, and only what is on
        // screen is laid out again: older copies shape theirs again if
        // they ever are.
        let old = screen.shown.len().saturating_sub(SHAPED_KEPT - 1);
        for (_, shown) in screen.shown.iter().take(old) {
            *shown.shaped.borrow_mut() = (0., HashMap::new());
        }
        let names = names(&doc.leaves);
        let room = std::cell::Cell::new(screen.expect);
        screen.shown.push_back((
            id,
            Rc::new(Shown {
                doc,
                seen,
                names,
                room,
                shaped: RefCell::new((0., HashMap::new())),
            }),
        ));
        id
    });
    let page = page(id);
    // Nothing to show, as when the only picture is blocked: no row at all.
    if page.items.row_count() == 0 {
        return Vec::new();
    }
    vec![crate::BodyBlock {
        doc: id,
        page,
        rtl,
        ..Default::default()
    }]
}

/// The reading pane reports its width. Lay the shown messages out again
/// when it changed.
pub(crate) fn resize(ui: &crate::Desktop, width: f32) -> bool {
    use slint::ComponentHandle;
    let scale = ui.window().scale_factor();
    let changed = SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        let changed = (screen.width - width).abs() >= 0.5 || screen.scale != scale;
        if changed && width >= 1. {
            screen.width = width;
            screen.scale = scale;
        }
        changed && width >= 1.
    });
    if !changed {
        return false;
    }
    for rows in [ui.get_body_blocks(), ui.get_preview_blocks()] {
        for index in 0..rows.row_count() {
            if let Some(mut row) = rows.row_data(index).filter(|row| row.doc > 0) {
                row.page = page(row.doc);
                rows.set_row_data(index, row);
            }
        }
    }
    mark(ui);
    true
}

/// Lay out for the newest width, and remember what it cost.
fn settle(ui: &crate::Desktop) {
    let Some(width) = SCREEN.with(|screen| screen.borrow_mut().waiting.take()) else {
        return;
    };
    let start = std::time::Instant::now();
    if resize(ui, width) {
        let done = std::time::Instant::now();
        SCREEN.with(|screen| {
            screen.borrow_mut().pace = Pace {
                cost: done - start,
                at: Some(done),
            }
        });
    }
}

/// How far the pane has to scroll for the reader's place to stay where it
/// is when `new` replaces `old`: the first run of text in view is found
/// again, and the answer is how far it moved. Zero when the top of the
/// message is in view, where nothing above the reader can move.
pub(crate) fn anchor(old: &ModelRc<crate::BodyBlock>, new: &[crate::BodyBlock]) -> f32 {
    let offset = SCREEN.with(|screen| screen.borrow().offset);
    let (Some(old), Some(new)) = (old.iter().find(|row| row.doc > 0), new.iter().find(|row| row.doc > 0)) else {
        return 0.;
    };
    if offset <= 0. {
        return 0.;
    }
    let runs = |row: &crate::BodyBlock| -> Vec<crate::MailItem> {
        row.page.items.iter().filter(|i| (i.kind == 1 || i.kind == 2) && !i.label.is_empty()).collect()
    };
    let (before, after) = (runs(&old), runs(new));
    let Some(place) = (0..before.len())
        .filter(|k| before[*k].y + before[*k].h > offset)
        .min_by(|a, b| before[*a].y.total_cmp(&before[*b].y))
    else {
        return 0.;
    };
    // The same words may be said more than once: the nth is the nth.
    let nth = before[..place].iter().filter(|i| i.label == before[place].label).count();
    let Some(now) = after.iter().filter(|i| i.label == before[place].label).nth(nth) else {
        return 0.;
    };
    let moved = now.y - before[place].y;
    if moved.abs() < 0.5 {
        0.
    } else {
        moved
    }
}

/// Connect the reading pane's width to the layout.
pub(crate) fn wire(ui: &crate::Desktop) {
    use slint::ComponentHandle;
    let weak = ui.as_weak();
    ui.on_mail_width(move |width| {
        let Some(ui) = weak.upgrade() else { return };
        let rest = SCREEN.with(|screen| {
            let mut screen = screen.borrow_mut();
            screen.waiting = Some(width);
            screen.pace.rest(std::time::Instant::now())
        });
        // Tests look at the page right after they size the window.
        if rest.is_zero() || cfg!(test) {
            settle(&ui);
        } else {
            let weak = ui.as_weak();
            LATER.with(|later| {
                if !later.running() {
                    later.start(slint::TimerMode::SingleShot, rest, move || {
                        if let Some(ui) = weak.upgrade() {
                            settle(&ui);
                        }
                    });
                }
            });
        }
    });
    let weak = ui.as_weak();
    ui.on_mail_scrolled(move |offset, view| {
        let selecting = SCREEN.with(|screen| {
            let mut screen = screen.borrow_mut();
            screen.offset = offset;
            screen.view = view;
            screen.chosen.as_ref().is_some_and(|c| c.anchor != c.focus)
        });
        let Some(ui) = weak.upgrade() else { return };
        // The room the picture bar left is given back once the reader has
        // scrolled past it. The pane scrolls by as much in the same
        // update, so nothing in view moves.
        if offset > 0. && ui.get_picture_room() {
            ui.set_picture_room(false);
            shift(&ui, -STRIP);
        }
        // A selection is painted for what is in view, and follows the view.
        if selecting {
            mark(&ui);
        }
    });
    let weak = ui.as_weak();
    ui.on_mail_press(move |doc, x, y, shift| {
        if let Some(ui) = weak.upgrade() {
            press(&ui, doc, x, y, shift);
        }
    });
    let weak = ui.as_weak();
    ui.on_mail_drag(move |doc, x, y| {
        if let Some(ui) = weak.upgrade() {
            drag(&ui, doc, x, y);
        }
    });
    ui.on_mail_release(|doc, x, y| release(doc, x, y).into());
    ui.on_mail_under(|doc, x, y| {
        let Some((map, fit)) = mapped(doc) else {
            return Default::default();
        };
        let link = map.link_at(x / fit, y / fit);
        crate::MailUnder {
            link: link.into(),
            tip: tip(link).into(),
            text: map.text_at(x / fit, y / fit),
        }
    });
    let weak = ui.as_weak();
    ui.on_mail_context(move |doc, x, y| {
        let mut items: Vec<slint::SharedString> = Vec::new();
        if let (Some(ui), Some((map, fit))) = (weak.upgrade(), mapped(doc)) {
            // Without a place the menu is for the link the keyboard is on.
            let link = if x < 0. {
                SCREEN
                    .with(|screen| screen.borrow().ring)
                    .filter(|ring| ring.0 == doc)
                    .and_then(|ring| map.stops().get(ring.1))
                    .map_or(String::new(), |stop| stop.link.clone())
            } else {
                unring(&ui);
                map.link_at(x / fit, y / fit).to_owned()
            };
            if ui.get_mail_chosen() {
                items.push("Copy".into());
            }
            if !link.is_empty() {
                items.push("Copy link address".into());
            }
            items.push("Select all message text".into());
            items.push("Copy message text".into());
            SCREEN.with(|screen| {
                let mut screen = screen.borrow_mut();
                screen.active = doc;
                screen.menu_link = link;
            });
            ui.set_mail_active(true);
        }
        ModelRc::from(Rc::new(VecModel::from(items)))
    });
    let weak = ui.as_weak();
    ui.on_mail_command(move |name| {
        if let Some(ui) = weak.upgrade() {
            command(&ui, &name);
        }
    });
    let weak = ui.as_weak();
    ui.on_mail_step(move |by| weak.upgrade().is_some_and(|ui| step(&ui, by)));
}

/// The longest address shown whole under the pointer.
const TIP: usize = 64;
/// How much of a long host is shown: its end, which says whose it is.
const TIP_HOST: usize = 40;
/// How much of each end of a long address is shown after the host.
const TIP_SIDE: usize = 12;

/// The host of an address: what comes after any name and password, and
/// before the port and the path. For `mailto:` it is the mail domain.
fn host(link: &str) -> &str {
    let authority = match link.split_once("://") {
        Some((_, rest)) => rest.split(['/', '?', '#']).next().unwrap_or(""),
        None => link.split_once(':').map_or("", |p| p.1).split('?').next().unwrap_or(""),
    };
    let host = authority.rsplit('@').next().unwrap_or(authority);
    host.split(':').next().unwrap_or(host)
}

/// What is shown for a link under the pointer. A short address is shown as
/// it is. A long one, or one that names somebody else before its host,
/// starts with the host it really leads to, cut from the left if it must
/// be, so that the end of the host is always there to read.
fn tip(link: &str) -> String {
    let link = crate::bidi::strip_bidi_controls(link);
    let count = link.chars().count();
    let named = link.split_once("://").is_some_and(|(_, rest)| rest.split(['/', '?', '#']).next().unwrap_or("").contains('@'));
    if link.is_empty() || count <= TIP && !named {
        return link;
    }
    let host = host(&link);
    let length = host.chars().count();
    let host: String = if length > TIP_HOST {
        std::iter::once('\u{2026}').chain(host.chars().skip(length + 1 - TIP_HOST)).collect()
    } else {
        host.to_owned()
    };
    let address: String = if count <= TIP {
        link.clone()
    } else {
        link.chars().take(TIP_SIDE).chain(std::iter::once('\u{2026}')).chain(link.chars().skip(count - TIP_SIDE)).collect()
    };
    format!("{host} \u{2014} {address}")
}

/// The place of every character of a shown message at the pane's width,
/// and how much the page was shrunk to fit. Made when the pointer first
/// needs it, from the page that was laid out to be painted, and kept for
/// one message.
fn mapped(doc: i32) -> Option<(Rc<select::Map>, f32)> {
    SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        let (width, scale) = (screen.width.max(240.), if screen.scale > 0. { screen.scale } else { 1. });
        if let Some((_, _, _, fit, map)) = screen.map.as_ref().filter(|m| (m.0, m.1, m.2) == (doc, width, scale)) {
            return Some((map.clone(), *fit));
        }
        let shown = screen.shown.iter().find(|(k, _)| *k == doc).map(|(_, s)| s.clone())?;
        let kept = screen.laid.as_ref().filter(|l| (l.0, l.1, l.2) == (doc, width, scale)).map(|l| (l.3.clone(), l.4));
        let (page, fit) = match kept {
            Some(kept) => kept,
            None => {
                let page = engine_page(&mut screen, &shown, width, scale);
                let fit = fit(&page, width);
                (Rc::new(page), fit)
            }
        };
        // The kept page may be older than the shaped text: break the lines
        // of every run at its own width again, which costs no shaping.
        let map = Rc::new(select::Map::new(&page, &shown.doc.leaves, &mut shown.shaped.borrow_mut().1));
        screen.map = Some((doc, width, scale, fit, map.clone()));
        Some((map, fit))
    })
}

/// Paint what is selected: the part of it that is in view, and a margin.
fn mark(ui: &crate::Desktop) {
    let (chosen, offset, view) = SCREEN.with(|screen| {
        let screen = screen.borrow();
        (screen.chosen.as_ref().map(|c| (c.doc, c.anchor, c.focus)), screen.offset, screen.view)
    });
    let mut doc = 0;
    let mut marks = Vec::new();
    // A press that selected nothing needs no map and no layout.
    if let Some((chosen, a, b)) = chosen.filter(|c| c.1 != c.2) {
        if let Some((map, fit)) = mapped(chosen) {
            doc = chosen;
            // Before the pane has said how tall it is, a tall one is assumed.
            let view = if view > 0. { view } else { 4000. };
            let (top, bottom) = ((offset - view) / fit, (offset + 2. * view) / fit);
            marks = map
                .marks(a, b, top, bottom)
                .into_iter()
                .map(|m| crate::MailMark {
                    x: m[0] * fit,
                    y: m[1] * fit,
                    w: m[2] * fit,
                    h: m[3] * fit,
                })
                .collect();
        }
    }
    // Text can be selected and out of view: what is copied is not what is painted.
    let selected = doc > 0 && chosen.is_some_and(|c| mapped(c.0).is_some_and(|(map, _)| !map.empty(c.1, c.2)));
    ui.set_mail_chosen(selected);
    if marks.is_empty() && ui.get_mail_marks().row_count() == 0 {
        return;
    }
    ui.set_mail_marks_doc(doc);
    ui.set_mail_marks(ModelRc::from(Rc::new(VecModel::from(marks))));
}

/// Scroll the pane by this much with its next update. Asked twice before
/// the pane has moved, it moves by both.
pub(crate) fn shift(ui: &crate::Desktop, by: f32) {
    if by != 0. {
        ui.set_mail_shift(ui.get_mail_shift() + by);
        ui.set_mail_shift_tick(ui.get_mail_shift_tick().wrapping_add(1));
    }
}

/// Take the keyboard's ring off the link it was on.
fn unring(ui: &crate::Desktop) {
    let had = SCREEN.with(|screen| screen.borrow_mut().ring.take().is_some());
    if had || ui.get_mail_ring_doc() != 0 {
        ui.set_mail_ring_doc(0);
        ui.set_mail_ring_link("".into());
    }
}

/// Tab and Shift+Tab move through the links of the open message, and only
/// through them. True: the keyboard is on a link now. False: there is no
/// link that way, and the key goes on to the rest of the window.
fn step(ui: &crate::Desktop, by: i32) -> bool {
    let (active, ring, offset, view) = SCREEN.with(|screen| {
        let screen = screen.borrow();
        (screen.active, screen.ring, screen.offset, screen.view)
    });
    // Shift+Tab does not go into a message the keyboard is not in.
    if ring.is_none() && by < 0 {
        return false;
    }
    let doc = match ring {
        Some((doc, _)) => doc,
        None if active > 0 => active,
        None => ui.get_body_blocks().iter().find(|row| row.doc > 0).map_or(0, |row| row.doc),
    };
    let Some((map, fit)) = mapped(doc) else {
        unring(ui);
        return false;
    };
    let count = map.stops().len() as i32;
    let next = ring.map_or(0, |(_, at)| at as i32 + by);
    if next < 0 || next >= count {
        unring(ui);
        return false;
    }
    let stop = &map.stops()[next as usize];
    SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        screen.ring = Some((doc, next as usize));
        screen.active = doc;
        screen.menu_link = stop.link.clone();
    });
    ui.set_mail_ring(crate::MailMark {
        x: stop.rect[0] * fit,
        y: stop.rect[1] * fit,
        w: stop.rect[2] * fit,
        h: stop.rect[3] * fit,
    });
    ui.set_mail_ring_link(stop.link.as_str().into());
    ui.set_mail_ring_doc(doc);
    ui.set_mail_active(true);
    // The link is brought into view.
    let (top, bottom) = (stop.rect[1] * fit, (stop.rect[1] + stop.rect[3]) * fit);
    let by = if top < offset + 8. {
        top - offset - 24.
    } else if view > 0. && bottom > offset + view - 8. {
        bottom - offset - view + 24.
    } else {
        0.
    };
    shift(ui, by);
    true
}

fn press(ui: &crate::Desktop, doc: i32, x: f32, y: f32, shift: bool) {
    let Some((map, fit)) = mapped(doc) else { return };
    let (x, y) = (x / fit, y / fit);
    let now = std::time::Instant::now();
    unring(ui);
    SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        screen.active = doc;
        let again = screen.down.take().is_some_and(|d| {
            d.doc == doc && !d.moved && now.duration_since(d.when) < TWICE && (d.at.0 - x).hypot(d.at.1 - y) < SLOP
        });
        let before = screen.chosen.take();
        let place = map.place(x, y);
        let mut quiet = false;
        screen.chosen = match (place, before) {
            // Shift and a press stretch the selection to the pointer.
            (Some(place), Some(c)) if shift && c.doc == doc => {
                quiet = true;
                Some(Chosen {
                    focus: place,
                    word: false,
                    ..c
                })
            }
            (Some(place), _) => {
                let word = if again { map.word(x, y) } else { None };
                quiet = word.is_some();
                Some(Chosen {
                    doc,
                    anchor: word.map_or(place, |w| w.0),
                    focus: word.map_or(place, |w| w.1),
                    word: word.is_some(),
                })
            }
            // A message with no text has nothing to select. Its links
            // are still pressed.
            (None, _) => None,
        };
        screen.down = Some(Down {
            doc,
            at: (x, y),
            link: map.link_at(x, y).to_owned(),
            moved: quiet,
            when: now,
        });
    });
    ui.set_mail_active(true);
    mark(ui);
}

fn drag(ui: &crate::Desktop, doc: i32, x: f32, y: f32) {
    let Some((map, fit)) = mapped(doc) else { return };
    let (x, y) = (x / fit, y / fit);
    let changed = SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        let Some(down) = screen.down.as_mut().filter(|d| d.doc == doc) else {
            return false;
        };
        if !down.moved && (down.at.0 - x).hypot(down.at.1 - y) < SLOP {
            return false;
        }
        down.moved = true;
        let Some(c) = screen.chosen.as_mut().filter(|c| c.doc == doc && !c.word) else {
            return false;
        };
        match map.place(x, y) {
            Some(place) if place != c.focus => {
                c.focus = place;
                true
            }
            _ => false,
        }
    });
    if changed {
        mark(ui);
    }
}

/// The button is let go. The link to follow, when this was a click on one:
/// pressed and let go on the same link, without a drag between.
fn release(doc: i32, x: f32, y: f32) -> String {
    let Some((map, fit)) = mapped(doc) else {
        return String::new();
    };
    let link = map.link_at(x / fit, y / fit);
    SCREEN.with(|screen| {
        let screen = screen.borrow();
        match screen.down.as_ref() {
            Some(d) if d.doc == doc && !d.moved && !link.is_empty() && d.link == link => link.to_owned(),
            _ => String::new(),
        }
    })
}

/// What the menu and the keys do with the message.
fn command(ui: &crate::Desktop, name: &str) {
    let copy = |text: String| {
        if !text.is_empty() {
            ui.invoke_copy_text(text.as_str().into(), text.len() as i32);
        }
    };
    let (active, chosen, link) = SCREEN.with(|screen| {
        let screen = screen.borrow();
        (screen.active, screen.chosen.as_ref().map(|c| (c.doc, c.anchor, c.focus)), screen.menu_link.clone())
    });
    match name {
        "Copy" => {
            if let Some((doc, a, b)) = chosen {
                if let Some((map, _)) = mapped(doc) {
                    copy(map.text(a, b));
                }
            }
        }
        "Copy link address" => copy(link),
        "Leave links" => unring(ui),
        "Select all message text" | "Copy message text" => {
            let Some((map, _)) = mapped(active) else { return };
            let Some((a, b)) = map.all() else { return };
            if name == "Copy message text" {
                return copy(map.text(a, b));
            }
            SCREEN.with(|screen| {
                screen.borrow_mut().chosen = Some(Chosen {
                    doc: active,
                    anchor: a,
                    focus: b,
                    word: false,
                })
            });
            mark(ui);
        }
        _ => {}
    }
}

/// Another message is opened, or none: nothing of the last one is kept.
/// Not its place in the pane, and not what was selected in it.
pub(crate) fn forget(ui: &crate::Desktop) {
    SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        screen.offset = 0.;
        screen.map = None;
        screen.laid = None;
        screen.chosen = None;
        screen.down = None;
        screen.active = 0;
        screen.menu_link.clear();
        screen.expect = true;
    });
    unring(ui);
    ui.set_mail_shift(0.);
    ui.set_mail_active(false);
    mark(ui);
}

/// The open message was laid out again as a new copy, as when its pictures
/// arrive. What was selected in the old copy is selected in the new one:
/// the places are in the text of the message, so they are on the same words.
pub(crate) fn carry(ui: &crate::Desktop, new: &[crate::BodyBlock]) {
    let Some(now) = new.iter().find(|row| row.doc > 0).map(|row| row.doc) else {
        return forget(ui);
    };
    unring(ui);
    SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        if screen.active > 0 {
            screen.active = now;
        }
        if let Some(c) = screen.chosen.as_mut() {
            c.doc = now;
        }
        screen.down = None;
    });
    mark(ui);
}

/// Whether the pictures of the message shown next are expected. A message
/// whose pictures are blocked keeps no room for a picture of unknown height.
pub(crate) fn expect_pictures(expected: bool) {
    SCREEN.with(|screen| screen.borrow_mut().expect = expected);
}

/// The pictures of the open message are blocked, or allowed and on their
/// way. A picture of unknown height keeps a likely room only while it is
/// expected. The reader's place is kept when room comes or goes above it.
pub(crate) fn keep_room(ui: &crate::Desktop, keep: bool) {
    expect_pictures(keep);
    let rows = ui.get_body_blocks();
    let mut moved = 0.;
    for index in 0..rows.row_count() {
        let Some(mut row) = rows.row_data(index).filter(|row| row.doc > 0) else {
            continue;
        };
        let changed = SCREEN.with(|screen| {
            let screen = screen.borrow();
            screen.shown.iter().find(|(k, _)| *k == row.doc).is_some_and(|(_, shown)| {
                let roomy = shown.doc.leaves.iter().any(|leaf| !leaf.src.is_empty() && provisional(&leaf.style).is_some());
                shown.room.replace(keep) != keep && roomy
            })
        });
        if changed {
            SCREEN.with(|screen| screen.borrow_mut().map = None);
            row.page = page(row.doc);
            moved += anchor(&rows, std::slice::from_ref(&row));
            rows.set_row_data(index, row);
        }
    }
    shift(ui, moved);
    mark(ui);
}

fn color(rgb: u32) -> slint::Color {
    slint::Color::from_argb_encoded(rgb | 0xff000000)
}

fn base(item: &Item, kind: i32) -> crate::MailItem {
    crate::MailItem {
        kind,
        x: item.x,
        y: item.y,
        w: item.w,
        h: item.h,
        ..Default::default()
    }
}

/// Turn engine items into what Slint paints.
fn paint(shown: &Shown, page: &engine::Page, shaper: &mut text::Shaper) -> Vec<crate::MailItem> {
    let mut out = Vec::with_capacity(page.items.len());
    for item in &page.items {
        let s = &item.style;
        match item.kind {
            Kind::Paint => {
                let backdrop = shown
                    .seen
                    .get(&s.backdrop)
                    .and_then(|seen| seen.pixels.as_ref())
                    .map(|image| slint::Image::from_rgba8(image.pixels.clone()));
                let b = item.border;
                let stroke = |side: usize| s.stroke[side].or(s.fg).unwrap_or(0x808080);
                let uniform = b.iter().all(|w| *w == b[0]) && (0..4).all(|k| stroke(k) == stroke(0));
                if s.own_bg.is_some() || backdrop.is_some() || !item.link.is_empty() || uniform && b[0] > 0. {
                    out.push(crate::MailItem {
                        background: s.own_bg.map(color).unwrap_or_default(),
                        radius: s.radius,
                        border: if uniform { b[0] } else { 0. },
                        stroke: color(stroke(0)),
                        backdrop: backdrop.unwrap_or_default(),
                        repeat: s.repeat,
                        label: if item.link.is_empty() { Default::default() } else { shown.named(&item.link).into() },
                        link: item.link.as_str().into(),
                        ..base(item, 0)
                    });
                }
                if !uniform {
                    // Slint draws one border width. Unequal sides are four bars.
                    let bars = [
                        (item.x, item.y, item.w, b[0]),
                        (item.x + item.w - b[1], item.y, b[1], item.h),
                        (item.x, item.y + item.h - b[2], item.w, b[2]),
                        (item.x, item.y, b[3], item.h),
                    ];
                    for (side, (x, y, w, h)) in bars.into_iter().enumerate() {
                        if b[side] > 0. {
                            out.push(crate::MailItem {
                                kind: 0,
                                x,
                                y,
                                w,
                                h,
                                background: color(stroke(side)),
                                ..Default::default()
                            });
                        }
                    }
                }
            }
            Kind::Text | Kind::Marker => {
                let leaf = (item.kind == Kind::Text).then(|| &shown.doc.leaves[item.leaf - 1]);
                let rich = leaf
                    .filter(|leaf| !leaf.plain())
                    .and_then(|leaf| slint::StyledText::from_markdown(&leaf.text).ok());
                let rich_links = rich.is_some();
                let label = leaf.map(|leaf| leaf.label.as_str()).unwrap_or(&item.marker);
                let weight = leaf.map(|leaf| leaf.weight()).unwrap_or(s.weight);
                let mut linked = *s;
                linked.fg = s.link_fg.or(s.fg);
                out.push(crate::MailItem {
                    kind: if rich.is_some() { 2 } else { 1 },
                    text: rich.unwrap_or_default(),
                    label: label.into(),
                    link: leaf.filter(|leaf| leaf.native() || leaf.breaks()).map(|leaf| leaf.link.as_str()).unwrap_or("").into(),
                    family: shaper.concrete(s.family()).into(),
                    size: s.size,
                    weight: if weight > 0 { weight } else { 400 },
                    italic: s.italic,
                    tracking: s.tracking,
                    factor: if item.factor > 0. { item.factor } else { 1. },
                    nowrap: item.nowrap,
                    align: item.align,
                    charwrap: s.break_all,
                    // The picture behind the text is only a backdrop while
                    // it is painted.
                    light: color(s.ink_on(tree::LIGHT_PAPER, !item.bare)),
                    dark: color(s.ink_on(tree::DARK_PAPER, !item.bare)),
                    // A link keeps the reader's link colour unless the
                    // author coloured the link itself or the paper under it.
                    authored: s.link_fg.is_some() || s.bg.is_some() || s.over_image && !item.bare,
                    link_light: color(linked.ink_on(tree::LIGHT_PAPER, !item.bare)),
                    link_dark: color(linked.ink_on(tree::DARK_PAPER, !item.bare)),
                    ..base(item, 1)
                });
                // Each link inside a run of rich text is told to a screen
                // reader on its own: its words, and where it leads.
                if let Some(leaf) = leaf.filter(|leaf| rich_links && leaf.text.contains("](")) {
                    if let Some(shaped) = shown.shaped.borrow_mut().1.get_mut(&item.leaf) {
                        for stop in select::Map::inside(item, leaf, shaped) {
                            out.push(crate::MailItem {
                                kind: 6,
                                x: stop.rect[0],
                                y: stop.rect[1],
                                w: stop.rect[2],
                                h: stop.rect[3],
                                label: stop.label.as_str().into(),
                                link: stop.link.as_str().into(),
                                ..Default::default()
                            });
                        }
                    }
                }
                // A link painted as plain text so that it breaks where the
                // layout broke it gets its underline here, line by line.
                if let Some(leaf) = leaf.filter(|leaf| leaf.breaks() && !s.undecorated) {
                    let metrics = shaper.metrics(&engine::font(s));
                    let text = out.last().cloned().unwrap_or_default();
                    if let Some(shaped) = shown.shaped.borrow_mut().1.get_mut(&item.leaf) {
                        for [x, y, w, h] in select::Map::rules(item, leaf, shaped, metrics) {
                            out.push(crate::MailItem {
                                kind: 5,
                                x,
                                y,
                                w,
                                h,
                                light: text.light,
                                dark: text.dark,
                                authored: text.authored,
                                link_light: text.link_light,
                                link_dark: text.link_dark,
                                ..Default::default()
                            });
                        }
                    }
                }
            }
            Kind::Image => {
                let leaf = &shown.doc.leaves[item.leaf - 1];
                let seen = shown.seen.get(&item.leaf);
                out.push(crate::MailItem {
                    picture: seen
                        .and_then(|seen| seen.pixels.as_ref())
                        .map(|image| slint::Image::from_rgba8(image.pixels.clone()))
                        .unwrap_or_default(),
                    failed: seen.is_some_and(|seen| seen.failed),
                    // A linked picture without a description says where it leads.
                    label: if leaf.label.trim().is_empty() && !item.link.is_empty() {
                        shown.named(&item.link).into()
                    } else {
                        leaf.label.as_str().into()
                    },
                    link: item.link.as_str().into(),
                    radius: s.radius,
                    ..base(item, 3)
                });
            }
        }
    }
    out
}

fn engine_page(screen: &mut Screen, shown: &Shown, width: f32, scale: f32) -> engine::Page {
    if screen.shaper.as_ref().is_none_or(|(s, _)| *s != scale) {
        let collection = slint::fontique_012::shared_collection();
        screen.shaper = Some((scale, text::Shaper::new(collection, &[], scale)));
    }
    screen.layouts += 1;
    let shaper = &mut screen.shaper.as_mut().unwrap().1;
    let natural = |leaf: &tree::Leaf| shown.picture(leaf);
    let mut kept = shown.shaped.borrow_mut();
    if kept.0 != scale {
        *kept = (scale, HashMap::new());
    }
    let page = engine::layout_again(&shown.doc.tree, &shown.doc.leaves, shaper, &natural, width, &mut kept.1);
    // Hostile markup must not stop the reader. What had to be repaired is
    // said on the error stream, with nothing of the message in it.
    if page.repaired > 0 {
        eprintln!("mail layout: {} numbers were not finite and were set to zero", page.repaired);
    }
    page
}

/// A message of fixed width that is wider than the pane is shown smaller
/// and whole, the way a phone shows it, rather than cut off at the edge.
fn fit(page: &engine::Page, width: f32) -> f32 {
    let right = page.items.iter().map(|i| i.x + i.w).fold(0f32, f32::max);
    if right > width + 2. {
        width / right
    } else {
        1.
    }
}

/// Lay a shown message out for the pane's current width.
fn page(id: i32) -> crate::MailPage {
    SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        let Some(shown) = screen.shown.iter().find(|(k, _)| *k == id).map(|(_, s)| s.clone()) else {
            return crate::MailPage::default();
        };
        // A pane narrower than a phone has no sensible mail layout.
        let (width, scale) = (screen.width.max(240.), if screen.scale > 0. { screen.scale } else { 1. });
        let page = engine_page(&mut screen, &shown, width, scale);
        let mut items = paint(&shown, &page, &mut screen.shaper.as_mut().unwrap().1);
        let fit = fit(&page, width);
        if fit < 1. {
            for item in &mut items {
                item.x *= fit;
                item.y *= fit;
                item.w *= fit;
                item.h *= fit;
                item.size *= fit;
                item.tracking *= fit;
                item.radius *= fit;
                item.border *= fit;
            }
        }
        let height = page.height * fit;
        screen.laid = Some((id, width, scale, Rc::new(page), fit));
        crate::MailPage {
            height,
            items: ModelRc::from(Rc::new(VecModel::from(items))),
        }
    })
}

/// How many times a message was laid out, for tests.
#[cfg(test)]
pub(crate) fn layouts() -> usize {
    SCREEN.with(|screen| screen.borrow().layouts)
}

/// How far the open message is scrolled, for tests.
#[cfg(test)]
pub(crate) fn offset() -> f32 {
    SCREEN.with(|screen| screen.borrow().offset)
}

/// Items of a shown message, for tests.
#[cfg(test)]
pub(crate) fn items(row: &crate::BodyBlock) -> Vec<crate::MailItem> {
    row.page.items.iter().collect()
}

/// Runs of text of a shown message as the reader sees them: top to bottom,
/// and left to right within a line.
#[cfg(test)]
pub(crate) fn texts(row: &crate::BodyBlock) -> Vec<crate::MailItem> {
    let mut texts: Vec<_> = items(row).into_iter().filter(|i| i.kind == 1 || i.kind == 2).collect();
    texts.sort_by(|a, b| (a.y + a.h / 2.).total_cmp(&(b.y + b.h / 2.)).then(a.x.total_cmp(&b.x)));
    texts
}

#[cfg(test)]
mod shown {
    use super::*;

    fn png(width: u32, height: u32) -> CachedImage {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, height, image::Rgba([20, 90, 160, 255]))
            .write_to(&mut bytes, image::ImageFormat::Png)
            .unwrap();
        CachedImage::new(bytes.get_ref()).unwrap()
    }

    const PAGE: &str = r#"<table width="600" cellpadding="0" cellspacing="0"><tr><td><img src="https://sizes.example.test/hero.png" width="600" height="" alt="" style="display:block;width:100%;max-width:600px;height:auto"></td></tr><tr><td style="font-size:14px;line-height:20px">Below the picture</td></tr></table>"#;

    fn below(row: &crate::BodyBlock) -> f32 {
        texts(row).iter().find(|t| t.label == "Below the picture").unwrap().y
    }

    #[test]
    fn a_message_opened_again_reserves_the_room_of_its_pictures() {
        i_slint_backend_testing::init_no_event_loop();
        let blocks = layout(PAGE).unwrap();
        // First time: only the width of the picture is known, and nothing
        // is fetched to find out more. It keeps a likely room.
        let first = rows(blocks.clone());
        let before = below(&first[0]);
        let likely = items(&first[0]).into_iter().find(|i| i.kind == 3).unwrap();
        assert_eq!((likely.w, likely.h), (600., 240.));
        // The worker brings the pixels.
        let mut loaded = blocks.clone();
        for block in loaded.iter_mut().filter(|b| !b.src.is_empty()) {
            block.pixels = Some(png(600, 300));
        }
        let with = rows(loaded);
        let after = below(&with[0]);
        assert!((after - before - 60.).abs() < 1., "the picture takes 300 pixels, 240 were kept: {before} then {after}");
        // Opened again: the text is where it will stay before any pixel is back.
        let again = rows(blocks);
        assert_eq!(below(&again[0]), after);
        let place = items(&again[0]).into_iter().find(|i| i.kind == 3).unwrap();
        assert_eq!((place.w, place.h), (600., 300.));
        assert_eq!(place.picture.size().width, 0, "room, not pixels");
    }

    #[test]
    fn seventh_01_a_run_with_a_line_height_is_text_the_reader_can_select() {
        i_slint_backend_testing::init_no_event_loop();
        let row = &rows(layout(r#"<table><tr><td style="font-size:14px;line-height:22px">Ethiopia Guji, 250 g <a href="https://shop.example.test/order">order</a></td></tr><tr><td style="line-height:22px">Shipping</td></tr></table>"#).unwrap())[0];
        let runs = texts(row);
        // Selectable either way: read-only text, or rich text.
        let plain = runs.iter().find(|i| i.label == "Shipping").unwrap();
        assert_eq!((plain.kind, plain.link.as_str()), (1, ""));
        assert!(runs.iter().all(|i| i.kind == 2 || i.link.is_empty()), "only a button is not selectable");
    }

    #[test]
    fn seventh_04_preformatted_text_is_painted_in_a_fixed_pitch_face_line_by_line() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let code = "<pre>def send(job):\n    if job.ready:\n        return \"ok\"</pre>";
        let row = &rows(layout(&format!(r#"<div style="padding:8px">{code}</div>"#)).unwrap())[0];
        let run = texts(row).into_iter().find(|i| i.label.contains("job.ready")).unwrap();
        assert_eq!(run.label.as_str(), "def send(job):\n    if job.ready:\n        return \"ok\"");
        assert!(run.kind == 1 && run.nowrap, "painted as written, line by line");
        // Slint takes a family by name: the generic one is named.
        assert!(!run.family.is_empty() && run.family != "monospace", "{:?}", run.family);
        // A line longer than the pane wraps. The message is not shrunk to fit it.
        let long = format!(r#"<div style="font-size:14px"><p style="font-size:14px">Log</p><pre>{}</pre></div>"#, "request=accepted ".repeat(30));
        let row = &rows(layout(&long).unwrap())[0];
        let shown = texts(row);
        assert_eq!(shown.iter().find(|i| i.label == "Log").unwrap().size, 14.);
        let run = shown.iter().find(|i| i.label.contains("request")).unwrap();
        assert!(!run.nowrap && run.x + run.w <= 680.5 && run.h > 30., "{} wide, {} high", run.w, run.h);
    }

    #[test]
    fn seventh_05_text_over_a_picture_that_is_not_painted_is_readable_on_the_pane() {
        i_slint_backend_testing::init_no_event_loop();
        let html = r#"<table width="400" background="https://img.example.test/night.png"><tr><td style="font-size:20px;line-height:28px">Night sale</td></tr></table>"#;
        // The reader copy: the sanitizer names the picture for the policy.
        let blocks = layout(&crate::provider::mime::picture_html(html)).unwrap();
        assert!(blocks.iter().any(|b| b.style.is_backdrop), "the picture behind the table is a leaf");
        let ink = |row: &crate::BodyBlock| {
            let run = texts(row).into_iter().find(|i| i.label == "Night sale").unwrap();
            (run.light, run.dark)
        };
        // The picture is blocked: the text is on the pane, light or dark.
        let (light, dark) = ink(&rows(blocks.clone())[0]);
        assert!(tree::contrast(light.as_argb_encoded() & 0xffffff, tree::LIGHT_PAPER) >= 4.5, "{light:?}");
        assert!(tree::contrast(dark.as_argb_encoded() & 0xffffff, tree::DARK_PAPER) >= 4.5, "{dark:?} on the dark pane");
        // The picture is painted: the author's colour, which here is the default black.
        let mut loaded = blocks;
        for block in loaded.iter_mut().filter(|b| !b.src.is_empty()) {
            block.pixels = Some(png(400, 60));
        }
        let (light, dark) = ink(&rows(loaded)[0]);
        assert_eq!((light.as_argb_encoded() & 0xffffff, dark.as_argb_encoded() & 0xffffff), (0, 0));
    }

    #[test]
    fn seventh_05_a_footer_link_keeps_the_link_colour_unless_the_link_is_coloured() {
        i_slint_backend_testing::init_no_event_loop();
        let legal = std::fs::read_to_string("docs/design/rendering/corpus/seventh-10-legal.html").unwrap();
        let row = &rows(layout(&legal).unwrap())[0];
        let footer = texts(row).into_iter().find(|i| i.label.contains("Unsubscribe")).unwrap();
        assert!(footer.kind == 2 && !footer.authored, "grey text around a link does not colour the link");
        let own = legal.replace(r#"<a href"#, r##"<a style="color:#cc0000" href"##);
        let row = &rows(layout(&own).unwrap())[0];
        let footer = texts(row).into_iter().find(|i| i.label.contains("Unsubscribe")).unwrap();
        assert!(footer.authored);
        assert_eq!(footer.link_light.as_argb_encoded() & 0xffffff, 0xcc0000);
        // On the dark pane the author's red is kept or lifted, never lost to grey.
        assert_ne!(footer.link_dark, footer.dark);
    }

    #[test]
    fn seventh_07_a_pane_being_resized_shapes_no_text_again() {
        i_slint_backend_testing::init_no_event_loop();
        let shapes = || SCREEN.with(|screen| screen.borrow().shaper.as_ref().map_or(0, |(_, shaper)| shaper.shapes));
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let body: String = (0..40).map(|n| format!("<p>Paragraph {n} with a few words that wrap when the pane is narrow enough.</p>")).collect();
        let row = &rows(layout(&format!(r#"<div style="padding:8px">{body}</div>"#)).unwrap())[0];
        let (first, tall) = (shapes(), row.page.height);
        assert!(first >= 40, "{first}");
        let mut last = tall;
        for width in [600., 520.5, 440., 300.] {
            SCREEN.with(|screen| screen.borrow_mut().width = width);
            last = page(row.doc).height;
        }
        assert!(last > tall * 1.5, "the lines were broken again: {tall} then {last}");
        assert_eq!(shapes(), first, "four widths, nothing shaped again");
    }

    #[test]
    fn seventh_07_a_slow_layout_rests_between_widths_and_a_quick_one_does_not() {
        use std::time::{Duration, Instant};
        let now = Instant::now();
        let quick = Pace { cost: Duration::from_millis(2), at: Some(now) };
        assert_eq!(quick.rest(now), Duration::ZERO);
        let slow = Pace { cost: Duration::from_millis(37), at: Some(now) };
        assert_eq!(slow.rest(now), Duration::from_millis(111));
        assert_eq!(slow.rest(now + Duration::from_millis(100)), Duration::from_millis(11));
        assert_eq!(slow.rest(now + Duration::from_millis(200)), Duration::ZERO);
        // However slow, the pane follows within an eighth of a second.
        let slower = Pace { cost: Duration::from_millis(309), at: Some(now) };
        assert_eq!(slower.rest(now), Duration::from_millis(120));
        assert_eq!(Pace::default().rest(now), Duration::ZERO);
    }

    #[test]
    fn seventh_08_the_readers_place_is_found_again_when_a_picture_arrives_above_it() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let rest: String = (1..=30).map(|n| format!("<p>Paragraph number {n}</p>")).collect();
        let html = format!(r#"<div style="font-size:16px;line-height:22px"><p>Studio news</p><img width="360" style="display:block" src="https://jump.example.test/hero.png">{rest}</div>"#);
        let blocks = layout(&html).unwrap();
        let before = crate::workspace::model(rows(blocks.clone()));
        let mut loaded = blocks;
        for block in loaded.iter_mut().filter(|b| !b.src.is_empty()) {
            block.pixels = Some(png(600, 400));
        }
        let after = rows(loaded);
        // The top of the message is in view: nothing is above the reader.
        SCREEN.with(|screen| screen.borrow_mut().offset = -40.);
        assert_eq!(anchor(&before, &after), 0.);
        // Scrolled past the picture's place: what is read moved by what
        // the picture needed beyond the room kept for it, 240 less 180.
        SCREEN.with(|screen| screen.borrow_mut().offset = 300.);
        assert_eq!(anchor(&before, &after), 60.);
        // The same page again moves nothing.
        assert_eq!(anchor(&before, &before.iter().collect::<Vec<_>>()), 0.);
        SCREEN.with(|screen| screen.borrow_mut().offset = 0.);
    }

    #[test]
    fn seventh_09_a_long_address_breaks_where_the_layout_broke_it() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let html = std::fs::read_to_string("docs/design/rendering/corpus/seventh-06-url.html").unwrap();
        let row = &rows(layout(&html).unwrap())[0];
        let run = texts(row).into_iter().find(|i| i.label.starts_with("https://files.example.test/share/")).unwrap();
        // One plain run that may break anywhere, and still a link.
        assert!(run.kind == 1 && run.charwrap && !run.nowrap);
        assert_eq!(run.link.as_str(), run.label.as_str());
        assert!(!run.authored, "the reader's link colour");
        assert_eq!(run.h, 66., "three lines of 22, as in the browser");
    }

    #[test]
    fn eighth_01_a_link_in_a_sentence_that_may_break_anywhere_can_still_be_followed() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let row = &rows(layout(r#"<div style="word-break:break-all;font-size:16px;line-height:22px">Download <a href="https://files.example.test/invoice">your invoice</a> today</div>"#).unwrap())[0];
        let run = texts(row).into_iter().find(|i| i.label.starts_with("Download")).unwrap();
        assert_eq!(run.kind, 2, "rich text keeps the link");
        let rich = format!("{:?}", run.text);
        assert!(rich.contains("https://files.example.test/invoice"), "{rich}");
    }

    #[test]
    fn eighth_10_a_picture_that_says_only_its_width_keeps_a_likely_room_until_it_arrives() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let page = |name: &str, img: &str| {
            format!(r#"<div style="font-size:16px;line-height:22px"><p>Studio news</p><img {img} style="display:block" src="https://room.example.test/{name}.png"><p>Below the picture</p></div>"#)
        };
        let place = |name: &str, img: &str| {
            let row = rows(layout(&page(name, img)).unwrap());
            items(&row[0]).into_iter().find(|i| i.kind == 3 && i.h > 0.).map(|i| (i.w, i.h, i.picture.size().width))
        };
        // Half as tall as wide, and never taller than 240: room, not pixels.
        assert_eq!(place("narrow", r#"width="360""#), Some((360., 180., 0)));
        assert_eq!(place("wide", r#"width="600""#), Some((600., 240., 0)));
        // Both said: as said. Nothing said, or a tracking pixel: no room.
        assert_eq!(place("both", r#"width="360" height="90""#), Some((360., 90., 0)));
        assert_eq!(place("neither", ""), None);
        assert_eq!(place("pixel", r#"width="1""#), None);
        // A picture of the likely shape arrives, and nothing under it moves.
        let blocks = layout(&page("arrives", r#"width="360""#)).unwrap();
        let before = below(&rows(blocks.clone())[0]);
        let mut loaded = blocks;
        for block in loaded.iter_mut().filter(|b| !b.src.is_empty()) {
            block.pixels = Some(png(600, 300));
        }
        assert_eq!(below(&rows(loaded)[0]), before);
    }

    #[test]
    fn eighth_12_a_link_is_named_from_a_list_made_once() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let html = r#"<a href="https://named.example.test/go" style="display:block;background:#123456;padding:10px"><span style="color:#ffffff;font-size:18px">Shop</span> <span style="color:#eeeeee;font-size:12px">the sale</span></a><a href="https://named.example.test/bare" style="display:block;background:#654321;height:20px"></a>"#;
        let row = &rows(layout(html).unwrap())[0];
        let boxes: Vec<(String, String)> = items(row).into_iter().filter(|i| i.kind == 0 && !i.link.is_empty()).map(|i| (i.label.to_string(), i.link.to_string())).collect();
        // The words of the link, joined. A link with no words is named by where it leads.
        assert!(boxes.contains(&("Shop the sale".into(), "https://named.example.test/go".into())), "{boxes:?}");
        assert!(boxes.iter().any(|b| b.0 == "https://named.example.test/bare"), "{boxes:?}");
        let names = SCREEN.with(|screen| screen.borrow().shown.back().unwrap().1.names.clone());
        assert_eq!(names.len(), 1);
    }

    #[test]
    fn eighth_14_a_long_address_is_underlined_on_each_of_its_lines() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let html = std::fs::read_to_string("docs/design/rendering/corpus/seventh-06-url.html").unwrap();
        let row = &rows(layout(&html).unwrap())[0];
        let run = texts(row).into_iter().find(|i| i.label.starts_with("https://files.example.test/share/")).unwrap();
        let mut lines: Vec<crate::MailItem> = items(row).into_iter().filter(|i| i.kind == 5).collect();
        lines.sort_by(|a, b| a.y.total_cmp(&b.y));
        assert_eq!(lines.len(), 3, "one underline for each line");
        for (n, line) in lines.iter().enumerate() {
            let top = run.y + n as f32 * 22.;
            assert!(line.y > top + 11. && line.y < top + 22., "line {n} is underlined at {} in a row from {top}", line.y);
            assert!(line.h >= 1. && line.h <= 2. && line.x >= run.x - 0.5 && line.x + line.w <= run.x + run.w + 0.5);
        }
        // The first two lines are full, the last one is not.
        assert!(lines[0].w > 600. && lines[1].w > 600. && lines[2].w < lines[0].w - 100., "{} {} {}", lines[0].w, lines[1].w, lines[2].w);
    }

    // Ninth review.

    #[test]
    fn ninth_03_each_link_inside_a_sentence_is_told_on_its_own() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let row = &rows(layout(r#"<table><tr><td style="font-size:14px;line-height:20px">Read <a href="https://shop.example.test/terms">the terms</a> and <a href="https://shop.example.test/privacy">the privacy note</a> first.</td></tr></table>"#).unwrap())[0];
        let run = texts(row).into_iter().find(|i| i.label.starts_with("Read")).unwrap();
        assert_eq!(run.kind, 2);
        let told: Vec<crate::MailItem> = items(row).into_iter().filter(|i| i.kind == 6).collect();
        let named: Vec<(&str, &str)> = told.iter().map(|i| (i.label.as_str(), i.link.as_str())).collect();
        assert_eq!(named, [("the terms", "https://shop.example.test/terms"), ("the privacy note", "https://shop.example.test/privacy")]);
        for link in &told {
            assert!(link.w > 20. && link.w < 160. && (link.h - 20.).abs() < 0.5, "{} by {}", link.w, link.h);
            assert!(link.x >= run.x - 0.5 && link.x + link.w <= run.x + run.w + 0.5 && link.y >= run.y - 0.5 && link.y + link.h <= run.y + run.h + 0.5);
        }
        assert!(told[0].x + told[0].w <= told[1].x, "in the order they are read");
    }

    #[test]
    fn ninth_04_a_long_address_is_shown_by_the_host_it_leads_to() {
        // A short address is shown as it is.
        assert_eq!(tip("https://shop.example.test/terms"), "https://shop.example.test/terms");
        assert_eq!(tip(""), "");
        // A host too long to show: its end, which says whose it is, comes first.
        let long = format!("https://{}.evil.test/login?session={}", "a".repeat(290), "9".repeat(80));
        let shown = tip(&long);
        assert!(shown.starts_with('\u{2026}') && shown.contains("evil.test \u{2014} https://"), "{shown}");
        assert!(shown.chars().count() <= 72, "{} characters", shown.chars().count());
        // A long path: the host, then both ends of the address.
        let deep = format!("https://shop.example.test/{}/end", "p".repeat(100));
        let shown = tip(&deep);
        assert!(shown.starts_with("shop.example.test \u{2014} https://shop") && shown.ends_with("/end"), "{shown}");
        // A name before the host is not the host.
        assert_eq!(tip("https://paypal.com@evil.test/"), "evil.test \u{2014} https://paypal.com@evil.test/");
        assert_eq!(host("https://user:word@h.example.test:8443/p"), "h.example.test");
        assert_eq!(host("mailto:ann@mail.example.test?subject=x"), "mail.example.test");
        // Marks that turn the text around are never shown.
        assert_eq!(tip("https://x.test/\u{202e}gpj"), "https://x.test/gpj");
    }

    #[test]
    fn ninth_05_a_blocked_picture_of_unknown_height_leaves_no_hole() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let html = r#"<div style="font-size:16px;line-height:22px"><p>Above it</p><img src="https://hole.example.test/a.png" width="600"><p>Below it</p></div>"#;
        let gap = |row: &crate::BodyBlock| {
            let runs = texts(row);
            let above = runs.iter().find(|i| i.label == "Above it").unwrap();
            let below = runs.iter().find(|i| i.label == "Below it").unwrap();
            below.y - (above.y + above.h)
        };
        // Blocked: the picture will not come, and keeps no room.
        expect_pictures(false);
        let blocked = rows(layout(html).unwrap());
        assert!(gap(&blocked[0]) < 30., "{} px between the paragraphs", gap(&blocked[0]));
        assert!(items(&blocked[0]).iter().all(|i| i.kind != 3 || i.h == 0.));
        // Allowed and on its way: a likely room, so that little moves when it arrives.
        expect_pictures(true);
        let expected = rows(layout(html).unwrap());
        assert!(gap(&expected[0]) >= 240., "{}", gap(&expected[0]));
    }

    #[test]
    fn ninth_06_the_pointer_uses_the_page_that_was_laid_out_to_be_painted() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let row = &rows(layout(r#"<table><tr><td style="font-size:14px;line-height:20px">Read <a href="https://shop.example.test/terms">the terms</a> first.</td></tr></table>"#).unwrap())[0];
        let before = layouts();
        let (map, fit) = mapped(row.doc).expect("the message is shown");
        assert_eq!(fit, 1.);
        assert_eq!(map.stops().len(), 1);
        assert!(mapped(row.doc).is_some());
        assert_eq!(layouts(), before, "the pointer laid the message out again");
        // Another width is another page: laid out once, and mapped from that.
        SCREEN.with(|screen| screen.borrow_mut().width = 500.);
        page(row.doc);
        assert!(mapped(row.doc).is_some());
        assert_eq!(layouts(), before + 1);
    }

    #[test]
    fn a_failed_picture_keeps_a_place_that_says_so() {
        i_slint_backend_testing::init_no_event_loop();
        let mut blocks = layout(&PAGE.replace("sizes.example", "failed.example")).unwrap();
        for block in blocks.iter_mut().filter(|b| !b.src.is_empty()) {
            block.failed = true;
        }
        let row = &rows(blocks)[0];
        let place = items(row).into_iter().find(|i| i.kind == 3).unwrap();
        assert!(place.failed && place.w >= 100. && place.h >= 20., "{}x{}", place.w, place.h);
    }

    #[test]
    fn a_fixed_message_wider_than_the_pane_is_shown_whole() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 420.);
        let row = &rows(layout(&PAGE.replace("<table ", r##"<table bgcolor="#ddeeff" "##)).unwrap())[0];
        let shown = items(row);
        let reach = shown.iter().map(|i| i.x + i.w).fold(0f32, f32::max);
        assert!(reach <= 420.5, "{reach}");
        let text = shown.iter().find(|i| i.label == "Below the picture").unwrap();
        assert!((text.size - 14. * 420. / 600.).abs() < 0.2, "{}", text.size);
    }
}
