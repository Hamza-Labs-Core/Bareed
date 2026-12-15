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
    /// The text as shaped for one window scale. Shaping does not depend on
    /// the width, so a pane being resized only breaks the lines again.
    shaped: RefCell<(f32, HashMap<usize, text::Shaped>)>,
}

impl Shown {
    /// What a link box or a linked picture is called: the words of the
    /// link, or else where it leads.
    fn named(&self, link: &str) -> String {
        let words: Vec<&str> = self
            .doc
            .leaves
            .iter()
            .filter(|leaf| leaf.link == link && leaf.src.is_empty())
            .map(|leaf| leaf.label.trim())
            .filter(|label| !label.is_empty())
            .collect();
        let name = if words.is_empty() { link.to_owned() } else { words.join(" ") };
        name.chars().take(160).collect()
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
                _ => Picture::Absent,
            },
        }
    }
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
}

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
    });
    static LATER: slint::Timer = slint::Timer::default();
}

/// Used until the reading pane has reported its width.
pub(crate) const DEFAULT_WIDTH: f32 = 680.;

/// Reading pane, compose preview and an interim copy can be alive together.
const KEPT: usize = 8;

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
        screen.shown.push_back((
            id,
            Rc::new(Shown {
                doc,
                seen,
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
    ui.on_mail_scrolled(|offset| SCREEN.with(|screen| screen.borrow_mut().offset = offset));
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
    let shaper = &mut screen.shaper.as_mut().unwrap().1;
    let natural = |leaf: &tree::Leaf| shown.picture(leaf);
    let mut kept = shown.shaped.borrow_mut();
    if kept.0 != scale {
        *kept = (scale, HashMap::new());
    }
    engine::layout_again(&shown.doc.tree, &shown.doc.leaves, shaper, &natural, width, &mut kept.1)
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
        crate::MailPage {
            height: page.height * fit,
            items: ModelRc::from(Rc::new(VecModel::from(items))),
        }
    })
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
        // First time: nothing is known about the picture, and nothing is fetched to find out.
        let first = rows(blocks.clone());
        let before = below(&first[0]);
        assert!(!items(&first[0]).iter().any(|i| i.kind == 3 && i.h > 0.));
        // The worker brings the pixels.
        let mut loaded = blocks.clone();
        for block in loaded.iter_mut().filter(|b| !b.src.is_empty()) {
            block.pixels = Some(png(600, 300));
        }
        let with = rows(loaded);
        let after = below(&with[0]);
        assert!((after - before - 300.).abs() < 1., "the picture takes 300 pixels: {before} then {after}");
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
            block.pixels = Some(png(600, 300));
        }
        let after = rows(loaded);
        // The top of the message is in view: nothing is above the reader.
        SCREEN.with(|screen| screen.borrow_mut().offset = -40.);
        assert_eq!(anchor(&before, &after), 0.);
        // Scrolled past the picture's place: what is read moved by its height.
        SCREEN.with(|screen| screen.borrow_mut().offset = 300.);
        assert_eq!(anchor(&before, &after), 180.);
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
