//! Lay the box tree out the way a browser does and return a flat list of
//! positioned items. Slint only paints them: it takes no layout decisions.
//!
//! The subset is the one HTML mail uses: block flow with collapsing margins,
//! automatic table layout, lines of text, pictures and inline blocks, and
//! floated or aligned tables that sit side by side.
use super::text::{paragraphs, Font, Shaped, Shaper};
use super::tree::{Display, Element, Leading, Leaf, Len, Node, Style, Tree};
use std::collections::HashMap;

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Kind {
    #[default]
    Paint,
    Text,
    Image,
    Marker,
}

#[derive(Clone, Debug, Default)]
pub(crate) struct Item {
    pub(crate) kind: Kind,
    pub(crate) x: f32,
    pub(crate) y: f32,
    pub(crate) w: f32,
    pub(crate) h: f32,
    /// Text and pictures name their leaf. Zero for a painted box.
    pub(crate) leaf: usize,
    pub(crate) style: Style,
    pub(crate) border: [f32; 4],
    pub(crate) link: String,
    /// The link it is in, as the parser counted them. None: 0.
    pub(crate) anchor: usize,
    pub(crate) marker: String,
    /// Line height as the factor Slint applies.
    pub(crate) factor: f32,
    pub(crate) nowrap: bool,
    /// 0 left, 1 center, 2 right.
    pub(crate) align: i32,
    /// The rectangle the glyphs cover, for the browser comparison.
    pub(crate) ink: [f32; 4],
    /// The text lies over a background picture that is not painted.
    pub(crate) bare: bool,
}

/// What is known about a picture when the page is laid out.
#[derive(Clone, Copy, PartialEq, Debug)]
pub(crate) enum Picture {
    /// Not shown and takes no room, like a blocked picture of unknown size.
    Absent,
    /// Shown at its declared size, if it has one.
    Unknown,
    /// Its own width and height are known, decoded or not.
    Sized(f32, f32),
    /// It could not be loaded. It keeps a place that says so.
    Failed,
    /// Not shown, and a link: words stand in for it, in a room this wide
    /// and high, so that the link can be seen, pointed at and reached.
    Named(f32, f32),
}

/// The widest any box can ask to be. Sums of a few of these stay finite.
const BIG: f32 = 1_000_000.;

/// Room for the words that stand in for a picture that failed.
const FAILED: (f32, f32) = (160., 24.);

/// Width and height stored in a PNG, GIF or JPEG header.
pub(crate) fn data_size(src: &str) -> Option<(f32, f32)> {
    use base64::Engine;
    let (_, data) = src.strip_prefix("data:")?.split_once(',')?;
    let head = &data[..data.len().min(64 * 1024) / 4 * 4];
    let bytes = base64::engine::general_purpose::STANDARD.decode(head).ok()?;
    let be = |i: usize| Some(u32::from_be_bytes(bytes.get(i..i + 4)?.try_into().ok()?) as f32);
    if bytes.starts_with(b"\x89PNG") {
        return Some((be(16)?, be(20)?));
    }
    if bytes.starts_with(b"GIF8") {
        let le = |i: usize| Some(u16::from_le_bytes(bytes.get(i..i + 2)?.try_into().ok()?) as f32);
        return Some((le(6)?, le(8)?));
    }
    if bytes.starts_with(&[0xff, 0xd8]) {
        let mut i = 2;
        while i + 9 < bytes.len() {
            if bytes[i] != 0xff {
                return None;
            }
            let marker = bytes[i + 1];
            let len = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
            if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
                let h = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as f32;
                let w = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as f32;
                return Some((w, h));
            }
            i += 2 + len;
        }
    }
    None
}

pub(crate) struct Page {
    pub(crate) items: Vec<Item>,
    pub(crate) height: f32,
    /// Numbers that were not finite and were set to zero. Always zero,
    /// unless the engine has a mistake that a test should find.
    pub(crate) repaired: usize,
}

#[derive(Clone, Copy, Default, Debug)]
struct Placed {
    w: f32,
    h: f32,
    mt: Gap,
    mb: Gap,
    /// Distance from the top border edge to the last line's baseline.
    baseline: Option<f32>,
    /// Nothing inside: its margins collapse through it.
    empty: bool,
}

#[derive(Default)]
struct Flowed {
    h: f32,
    top: Gap,
    bottom: Gap,
    baseline: Option<f32>,
    empty: bool,
}

struct Atom {
    start: usize,
    end: usize,
    /// Margin box.
    w: f32,
    h: f32,
    left: f32,
    top: f32,
    asc: f32,
    valign: i32,
    /// Already placed by a wrapped paragraph: only its last line matters.
    ghost: bool,
    /// White space follows this text.
    trail: bool,
}

#[derive(Default)]
struct Line {
    atoms: Vec<Atom>,
    x: f32,
    space: bool,
    /// Atoms continue after wrapped text and keep its alignment.
    pinned: bool,
}

enum Slot<'n> {
    Cell(&'n Element),
    Loose(&'n [Node], &'n Style),
}

#[derive(Clone, Copy)]
enum Col {
    Auto,
    Px(f32),
    Pct(f32),
}

struct Columns {
    min: Vec<f32>,
    max: Vec<f32>,
    spec: Vec<Col>,
}

pub(crate) struct Engine<'a> {
    leaves: &'a [Leaf],
    shaper: &'a mut Shaper,
    natural: &'a dyn Fn(&Leaf) -> Picture,
    shaped: HashMap<usize, Shaped>,
    widths: HashMap<usize, (f32, f32)>,
    items: Vec<Item>,
}

pub(crate) fn font(s: &Style) -> Font {
    Font {
        family: s.family().to_string(),
        size: s.size,
        weight: s.weight,
        italic: s.italic,
        tracking: s.tracking,
        break_all: s.break_all,
    }
}

/// A run of text as it will be painted.
/// The paragraphs a run of text is shaped from and painted as. A plain run
/// is painted from its label with one weight. Rich text carries its own
/// bold spans.
pub(crate) fn paragraphs_of(leaf: &Leaf) -> Vec<i_slint_common::styled_text::StyledTextParagraph> {
    let rich = !leaf.plain();
    paragraphs(if rich { &leaf.text } else { &leaf.label }, rich)
}

pub(crate) fn shape(shaper: &mut Shaper, leaf: &Leaf) -> Shaped {
    let rich = !leaf.plain();
    let paragraphs = paragraphs_of(leaf);
    let mut f = font(&leaf.style);
    f.weight = if rich { 400 } else { leaf.weight() };
    // Rich text is painted by Slint, which breaks it at words.
    f.break_all &= !rich;
    let mut shaped = shaper.shape(&paragraphs, &f);
    // A sentence with a link that may break anywhere is painted as rich
    // text, which breaks a word too long for its line. It asks for no more
    // room than one letter, as in the browser, and does not widen a table.
    if rich && leaf.style.break_all {
        shaped.min = shaped.min.min(leaf.style.size.max(1.));
    }
    shaped
}

fn px(len: Len) -> f32 {
    match len {
        Len::Px(n) => n,
        _ => 0.,
    }
}

/// Margins that meet are one, however many of them meet: the largest of
/// those that push apart, less the deepest of those that pull together.
/// Both are carried until the box they stand before is placed, since a
/// margin met later may be larger than one already taken in.
#[derive(Clone, Copy, Default, Debug)]
struct Gap {
    push: f32,
    pull: f32,
}

impl Gap {
    fn of(margin: f32) -> Self {
        Gap {
            push: margin.max(0.),
            pull: margin.min(0.),
        }
    }

    fn with(self, other: Gap) -> Self {
        Gap {
            push: self.push.max(other.push),
            pull: self.pull.min(other.pull),
        }
    }

    fn size(self) -> f32 {
        self.push + self.pull
    }
}

/// The columns of a table that a cell of a row above still stands in.
#[derive(Default)]
struct Held(Vec<usize>);

impl Held {
    /// The first column from `c` on that no cell from above stands in.
    fn free(&self, mut c: usize) -> usize {
        while self.0.get(c).is_some_and(|rows| *rows > 0) {
            c += 1;
        }
        c
    }

    /// A cell in this row takes `span` columns from `c` for `rows` rows.
    fn hold(&mut self, c: usize, span: usize, rows: usize) {
        if rows > 1 {
            if self.0.len() < c + span {
                self.0.resize(c + span, 0);
            }
            for held in &mut self.0[c..c + span] {
                *held = (*held).max(rows);
            }
        }
    }

    /// The row is over.
    fn next(&mut self) {
        for held in &mut self.0 {
            *held = held.saturating_sub(1);
        }
    }
}

fn floated(node: &Node, leaves: &[Leaf]) -> bool {
    match node {
        Node::Box(el) => el.style.float != 0,
        Node::Leaf(id) => leaves[*id - 1].style.float != 0 && !leaves[*id - 1].src.is_empty(),
        _ => false,
    }
}

fn block_level(node: &Node, leaves: &[Leaf]) -> bool {
    match node {
        Node::Box(el) => el.style.display != Display::InlineBlock,
        Node::Leaf(id) => {
            let leaf = &leaves[*id - 1];
            !leaf.src.is_empty() && leaf.style.display == Display::Block
        }
        _ => false,
    }
}

impl<'a> Engine<'a> {
    pub(crate) fn new(
        leaves: &'a [Leaf],
        shaper: &'a mut Shaper,
        natural: &'a dyn Fn(&Leaf) -> Picture,
    ) -> Self {
        Self {
            leaves,
            shaper,
            natural,
            shaped: HashMap::new(),
            widths: HashMap::new(),
            items: Vec::new(),
        }
    }

    #[cfg(test)]
    pub(crate) fn page(self, tree: &Tree, width: f32) -> Page {
        self.run(tree, width).0
    }

    /// The page, and the shaped text to lay it out again at another width.
    fn run(mut self, tree: &Tree, width: f32) -> (Page, HashMap<usize, Shaped>) {
        let placed = self.element(&tree.root, width, None, false);
        let left = px(tree.root.style.margin[3]);
        self.shift(0, left, placed.mt.size());
        let height = placed.mt.size() + placed.h + placed.mb.size();
        // The body paints the whole canvas, as it does in a browser.
        if tree.root.style.own_bg.is_some() || tree.root.style.backdrop > 0 {
            if let Some(first) = self.items.first_mut().filter(|i| i.kind == Kind::Paint) {
                first.x = 0.;
                first.y = 0.;
                first.w = width;
                first.h = height;
            }
        }
        // Text over a background picture that is not painted is read
        // against whatever is painted there instead.
        for k in 0..self.items.len() {
            if self.items[k].kind == Kind::Text && self.items[k].style.over_image {
                let (x, y) = (self.items[k].x + self.items[k].w / 2., self.items[k].y + self.items[k].h / 2.);
                let behind = self.items[..k].iter().rev().find(|p| {
                    p.kind == Kind::Paint && p.style.backdrop > 0 && x >= p.x && x <= p.x + p.w && y >= p.y && y <= p.y + p.h
                });
                let painted = behind.is_some_and(|p| {
                    matches!((self.natural)(&self.leaves[p.style.backdrop - 1]), Picture::Sized(..))
                });
                self.items[k].bare = !painted;
            }
        }
        // Every number that reaches the screen is a number. Hostile markup
        // must not stop the reader, so nothing is asserted here: the count
        // is, by the tests that feed the engine random markup.
        let mut height = height;
        let mut repaired = 0;
        let mut sound = |v: &mut f32| {
            if !v.is_finite() {
                *v = 0.;
                repaired += 1;
            }
        };
        sound(&mut height);
        for item in &mut self.items {
            for v in [&mut item.x, &mut item.y, &mut item.w, &mut item.h, &mut item.factor] {
                sound(v);
            }
            item.ink.iter_mut().for_each(&mut sound);
            item.border.iter_mut().for_each(&mut sound);
        }
        (
            Page {
                items: self.items,
                height,
                repaired,
            },
            self.shaped,
        )
    }

    fn shift(&mut self, from: usize, dx: f32, dy: f32) {
        if dx == 0. && dy == 0. {
            return;
        }
        for item in &mut self.items[from..] {
            item.x += dx;
            item.y += dy;
            item.ink[0] += dx;
            item.ink[1] += dy;
        }
    }

    fn shift_range(&mut self, from: usize, to: usize, dx: f32, dy: f32) {
        for item in &mut self.items[from..to] {
            item.x += dx;
            item.y += dy;
            item.ink[0] += dx;
            item.ink[1] += dy;
        }
    }

    /// Ascent, descent and height of the line a style opens.
    fn strut(&mut self, s: &Style) -> (f32, f32, f32) {
        if s.size <= 0. {
            let l = match s.leading {
                Leading::Px(p) => p,
                _ => 0.,
            };
            return (l / 2., l / 2., l);
        }
        let m = self.shaper.metrics(&font(s));
        let l = match s.leading {
            Leading::Normal => m.normal(s.size),
            Leading::Px(p) => p,
            Leading::Factor(f) => f * s.size,
        };
        let content = (m.ascent + m.descent) * s.size;
        let a = m.ascent * s.size + (l - content) / 2.;
        (a, l - a, l)
    }

    fn shaped(&mut self, id: usize) -> &mut Shaped {
        if !self.shaped.contains_key(&id) {
            let shaped = shape(self.shaper, &self.leaves[id - 1]);
            self.shaped.insert(id, shaped);
        }
        self.shaped.get_mut(&id).unwrap()
    }

    fn picture(&self, leaf: &Leaf, cw: f32) -> (f32, f32) {
        let s = &leaf.style;
        let natural = match (self.natural)(leaf) {
            Picture::Absent => return (0., 0.),
            // The words are cut short rather than made to stick out.
            Picture::Named(w, h) => return (if cw > 0. { w.min(cw) } else { w }, h),
            Picture::Sized(w, h) => Some((w, h)),
            Picture::Unknown | Picture::Failed => None,
        }
        .or((s.attr_w > 0. && s.attr_h > 0.).then_some((s.attr_w, s.attr_h)))
        .filter(|n| n.0 > 0. && n.1 > 0.);
        let ratio = natural.map(|n| n.1 / n.0);
        let w = s.width.resolve(cw);
        let h = match s.height {
            Len::Px(n) => Some(n),
            _ => None,
        };
        let (mut w, mut h) = match (w, h) {
            (Some(w), Some(h)) => (w, h),
            (Some(w), None) => (w, ratio.map(|r| w * r).unwrap_or(0.)),
            (None, Some(h)) => (ratio.map(|r| h / r).unwrap_or(0.), h),
            (None, None) => natural.unwrap_or((s.attr_w, 0.)),
        };
        let fixed = matches!(s.height, Len::Px(_));
        if let Some(max) = s.max_width.resolve(cw) {
            if w > max {
                if !fixed && w > 0. {
                    h *= max / w;
                }
                w = max;
            }
        }
        if let Some(min) = s.min_width.resolve(cw) {
            if w < min {
                if !fixed && w > 0. {
                    h *= min / w;
                }
                w = min;
            }
        }
        if (self.natural)(leaf) == Picture::Failed && (w <= 0. || h <= 0.) {
            let w = if w > 0. { w } else { FAILED.0.min(cw.max(0.)) };
            return (w, if h > 0. { h } else { FAILED.1 });
        }
        (w.max(0.), h.max(0.))
    }

    fn picture_widths(&self, leaf: &Leaf) -> (f32, f32) {
        let s = &leaf.style;
        let extra = s.border()[1] + s.border()[3] + s.padding[1] + s.padding[3] + px(s.margin[1]) + px(s.margin[3]);
        let (w, _) = self.picture(leaf, 0.);
        let natural = match (self.natural)(leaf) {
            Picture::Absent => return (0., 0.),
            Picture::Named(w, _) => return (extra, w + extra),
            Picture::Sized(w, _) => w,
            Picture::Unknown | Picture::Failed => s.attr_w,
        };
        match s.width {
            Len::Pct(_) => (extra, natural + extra),
            Len::Px(_) => (w + extra, w + extra),
            Len::Auto => match s.max_width {
                Len::Px(m) => (natural.min(m) + extra, natural.min(m) + extra),
                // A picture that may shrink with its container asks for no room.
                Len::Pct(_) => (extra, natural + extra),
                Len::Auto => (natural + extra, natural + extra),
            },
        }
    }

    /// Smallest and preferred border-box widths of an element.
    fn intrinsic(&mut self, el: &Element) -> (f32, f32) {
        if let Some(found) = self.widths.get(&el.id) {
            return *found;
        }
        let s = &el.style;
        if s.barrier() {
            return (0., 0.);
        }
        let b = s.border();
        let extra = b[1] + b[3] + s.padding[1] + s.padding[3];
        let found = if matches!(s.display, Display::Table | Display::Row) {
            let rows: Vec<&Element> = if s.display == Display::Row {
                vec![el]
            } else {
                Self::boxes(&el.children)
            };
            let (min, max) = self.table_widths(s, &rows);
            match s.width {
                Len::Px(w) => (w.max(min), w.max(min)),
                _ => (min, max),
            }
        } else {
            let (mut min, mut max) = self.flow_widths(&el.children, s);
            let inner = |w: f32| if s.border_box { (w - extra).max(0.) } else { w };
            if let Len::Px(w) = s.width {
                if s.display == Display::Cell {
                    max = max.max(inner(w));
                } else {
                    min = inner(w);
                    max = inner(w);
                }
            }
            if s.display != Display::Cell {
                if let Len::Px(w) = s.max_width {
                    min = min.min(inner(w));
                    max = max.min(inner(w));
                }
            }
            if let Len::Px(w) = s.min_width {
                min = min.max(inner(w));
                max = max.max(inner(w));
            }
            (min + extra, max + extra)
        };
        // Nothing is wider than this, whatever percentages ask for.
        let found = (found.0.min(BIG).max(0.), found.1.min(BIG).max(0.));
        self.widths.insert(el.id, found);
        found
    }

    fn flow_widths(&mut self, children: &[Node], style: &Style) -> (f32, f32) {
        let (mut min, mut max, mut line, mut space) = (0f32, 0f32, 0f32, false);
        let gap = self.space(style);
        for node in children {
            match node {
                Node::Space(_) => space = line > 0.,
                Node::Break(..) => {
                    max = max.max(line);
                    line = 0.;
                    space = false;
                }
                Node::Leaf(id) => {
                    let leaf = &self.leaves[*id - 1];
                    let (a, b) = if leaf.src.is_empty() {
                        // Preformatted lines wrap at the pane rather than widen the page.
                        let nowrap = leaf.style.nowrap && !leaf.style.pre;
                        let shaped = self.shaped(*id);
                        (if nowrap { shaped.max } else { shaped.min }, shaped.max)
                    } else {
                        self.picture_widths(leaf)
                    };
                    min = min.max(a);
                    if block_level(node, self.leaves) && !floated(node, self.leaves) {
                        max = max.max(line).max(b);
                        line = 0.;
                    } else {
                        line += b + if space { gap } else { 0. };
                    }
                    space = false;
                }
                Node::Box(el) => {
                    let (a, b) = self.intrinsic(el);
                    let m = px(el.style.margin[1]) + px(el.style.margin[3]);
                    min = min.max(a + m);
                    if block_level(node, self.leaves) && !floated(node, self.leaves) {
                        max = max.max(line).max(b + m);
                        line = 0.;
                    } else {
                        line += b + m + if space { gap } else { 0. };
                    }
                    space = false;
                }
            }
        }
        (min, max.max(line))
    }

    fn space(&mut self, style: &Style) -> f32 {
        if style.size <= 0. {
            return 0.;
        }
        let f = font(style);
        let key = usize::MAX - (style.size * 8.) as usize - if style.bold() { 1 << 20 } else { 0 };
        if !self.shaped.contains_key(&key) {
            let shaped = self.shaper.shape(&paragraphs("\u{a0}", false), &f);
            self.shaped.insert(key, shaped);
        }
        self.shaped[&key].max
    }

    /// Lay out one element. Items are relative to its border box.
    fn element(&mut self, el: &Element, cw: f32, forced: Option<f32>, bfc: bool) -> Placed {
        let s = &el.style;
        if s.barrier() {
            return Placed::default();
        }
        if s.display == Display::Table {
            let rows = Self::boxes(&el.children);
            return self.table(Some(el), s, &rows, cw, forced);
        }
        let b = s.border();
        let extra = b[1] + b[3] + s.padding[1] + s.padding[3];
        let vertical = b[0] + b[2] + s.padding[0] + s.padding[2];
        let inner = |w: f32| if s.border_box { (w - extra).max(0.) } else { w };
        let mut content = match forced {
            Some(w) => (w - extra).max(0.),
            None => match s.width.resolve(cw) {
                Some(w) => inner(w),
                None => (cw - px(s.margin[1]) - px(s.margin[3]) - extra).max(0.),
            },
        };
        {
            if let Some(max) = s.max_width.resolve(cw) {
                content = content.min(inner(max));
            }
            if let Some(min) = s.min_width.resolve(cw) {
                content = content.max(inner(min));
            }
        }
        let start = self.items.len();
        let painted = self.paint(el);
        let own = self.items.len();
        if !el.marker.is_empty() {
            let (a, _, l) = self.strut(s);
            let size = s.size;
            self.items.push(Item {
                kind: Kind::Marker,
                x: if s.rtl { content + size * 0.4 } else { -size * 2.5 },
                y: 0.,
                w: size * 2.1,
                h: l,
                style: *s,
                marker: el.marker.clone(),
                align: if s.rtl { 0 } else { 2 },
                ink: [0., 0., 0., a],
                ..Default::default()
            });
        }
        let fixed = matches!(s.height, Len::Px(_)) || s.min_height > 0.;
        let bfc = bfc || s.contains_margins();
        let top = !bfc && b[0] == 0. && s.padding[0] == 0.;
        let bottom = !bfc && b[2] == 0. && s.padding[2] == 0. && !fixed;
        let flowed = self.flow(&el.children, s, content, top, bottom);
        self.shift(own, b[3] + s.padding[3], b[0] + s.padding[0]);
        let mut height = flowed.h;
        if let Len::Px(h) = s.height {
            height = height.max(if s.border_box { (h - vertical).max(0.) } else { h });
        }
        height = height.max(if s.border_box {
            (s.min_height - vertical).max(0.)
        } else {
            s.min_height
        });
        let placed = Placed {
            w: content + extra,
            h: height + vertical,
            mt: Gap::of(px(s.margin[0])).with(flowed.top),
            mb: Gap::of(px(s.margin[2])).with(flowed.bottom),
            baseline: flowed.baseline.map(|y| y + b[0] + s.padding[0]),
            empty: flowed.empty && vertical == 0. && height == 0.,
        };
        if painted {
            let item = &mut self.items[start];
            item.w = placed.w;
            item.h = placed.h;
        }
        placed
    }

    /// Push the box an element paints. Its size is filled in afterwards.
    fn paint(&mut self, el: &Element) -> bool {
        let s = &el.style;
        let border = s.border();
        let visible = s.own_bg.is_some() || s.backdrop > 0 || border.iter().any(|b| *b > 0.) || !el.link.is_empty();
        if visible {
            self.items.push(Item {
                kind: Kind::Paint,
                style: *s,
                border,
                link: el.link.clone(),
                anchor: el.anchor,
                ..Default::default()
            });
        }
        visible
    }

    /// Stack block children and lines. Items are relative to the content box.
    fn flow(&mut self, children: &[Node], style: &Style, width: f32, top: bool, bottom: bool) -> Flowed {
        let mut out = Flowed {
            empty: true,
            ..Default::default()
        };
        let mut y = 0f32;
        let mut pending = Gap::default();
        let mut started = false;
        let mut i = 0;
        // Advance past a child and fold its margins into the flow.
        let mut place = |engine: &mut Self, from: usize, x: f32, p: Placed, y: &mut f32, out: &mut Flowed| {
            if p.empty {
                pending = pending.with(p.mt).with(p.mb);
                return;
            }
            // A margin below nothing pulls the box up over what is before it.
            let gap = pending.with(p.mt);
            if !started && top {
                out.top = gap;
            } else {
                *y += gap.size();
            }
            started = true;
            out.empty = false;
            engine.shift(from, x, *y);
            if let Some(base) = p.baseline {
                out.baseline = Some(*y + base);
            }
            *y += p.h;
            pending = p.mb;
        };
        while i < children.len() {
            let node = &children[i];
            let from = self.items.len();
            if floated(node, self.leaves) {
                let mut end = i;
                while end < children.len()
                    && (floated(&children[end], self.leaves) || matches!(children[end], Node::Space(_)))
                {
                    end += 1;
                }
                let h = self.floats(&children[i..end], style, width);
                place(
                    self,
                    from,
                    0.,
                    Placed {
                        w: width,
                        h,
                        empty: h == 0.,
                        ..Default::default()
                    },
                    &mut y,
                    &mut out,
                );
                i = end;
            } else if block_level(node, self.leaves) {
                match node {
                    Node::Box(el) if el.style.display == Display::Row => {
                        // Rows without a table form an anonymous one.
                        let mut end = i;
                        while end < children.len()
                            && matches!(&children[end], Node::Box(e) if e.style.display == Display::Row)
                        {
                            end += 1;
                        }
                        let rows = Self::boxes(&children[i..end]);
                        let mut anonymous = Style::default();
                        anonymous.display = Display::Table;
                        anonymous.rtl = style.rtl;
                        let _ = el;
                        let p = self.table(None, &anonymous, &rows, width, None);
                        place(self, from, 0., p, &mut y, &mut out);
                        i = end;
                    }
                    Node::Box(el) => {
                        let p = self.element(el, width, None, false);
                        let x = self.inset(&el.style, style, width, p.w);
                        place(self, from, x, p, &mut y, &mut out);
                        i += 1;
                    }
                    Node::Leaf(id) => {
                        let leaf = &self.leaves[*id - 1];
                        let (w, h, _) = self.image(leaf, width);
                        let s = leaf.style;
                        let x = self.inset(&s, style, width, w - px(s.margin[1]) - px(s.margin[3]));
                        let p = Placed {
                            w,
                            h: h - px(s.margin[0]) - px(s.margin[2]),
                            mt: Gap::of(px(s.margin[0])),
                            mb: Gap::of(px(s.margin[2])),
                            baseline: None,
                            empty: false,
                        };
                        // `image` already offset the box by its own margins.
                        self.shift(from, -px(s.margin[3]), -px(s.margin[0]));
                        place(self, from, x, p, &mut y, &mut out);
                        i += 1;
                    }
                    _ => i += 1,
                }
            } else {
                let mut end = i;
                while end < children.len()
                    && !block_level(&children[end], self.leaves)
                    && !floated(&children[end], self.leaves)
                {
                    end += 1;
                }
                let group = &children[i..end];
                i = end;
                if group.iter().all(|n| matches!(n, Node::Space(_))) {
                    continue;
                }
                let (h, baseline) = self.lines(group, style, width);
                place(
                    self,
                    from,
                    0.,
                    Placed {
                        w: width,
                        h,
                        baseline,
                        empty: h == 0. && baseline.is_none(),
                        ..Default::default()
                    },
                    &mut y,
                    &mut out,
                );
            }
        }
        if bottom && started {
            out.bottom = pending;
        } else if started {
            y += pending.size();
        } else if top && bottom {
            // Nothing but collapsed margins: hand them to the parent.
            out.top = pending;
        } else {
            y += pending.size();
        }
        // What is pulled up past the top of its box leaves the box no height below nothing.
        out.h = y.max(0.);
        out
    }

    /// Horizontal position of a block inside its container's content box.
    fn inset(&self, s: &Style, parent: &Style, width: f32, w: f32) -> f32 {
        let free = width - w - px(s.margin[1]) - px(s.margin[3]);
        let (left, right) = (s.margin[3] == Len::Auto, s.margin[1] == Len::Auto);
        if free <= 0. {
            return if parent.rtl && !left { free + px(s.margin[3]) } else { px(s.margin[3]) };
        }
        match (left, right) {
            (true, true) => free / 2.,
            (true, false) => free,
            (false, true) => px(s.margin[3]),
            (false, false) => {
                let place = if s.centered { 1 } else { parent.legacy };
                px(s.margin[3])
                    + match place {
                        1 => free / 2.,
                        2 => free,
                        _ if parent.rtl => free,
                        _ => 0.,
                    }
            }
        }
    }

    /// A picture with its own border and padding. Returns the margin box
    /// and the distance to its baseline.
    fn image(&mut self, leaf: &Leaf, cw: f32) -> (f32, f32, f32) {
        let s = &leaf.style;
        if (self.natural)(leaf) == Picture::Absent {
            // A picture that is not shown takes no room. The link around
            // it is still there to be told: a box of no size that carries
            // it. Not for a tracking pixel, which is nothing to follow.
            let (w, h) = s.declared();
            let pixel = (w > 0. || h > 0.) && w <= 1. && h <= 1.;
            if !leaf.link.is_empty() && !s.is_backdrop && !pixel {
                // It names its picture, so that it is told as that picture
                // and not as another one that leads to the same place.
                self.items.push(Item {
                    kind: Kind::Paint,
                    leaf: s.leaf,
                    link: leaf.link.clone(),
                anchor: leaf.anchor,
                    ..Default::default()
                });
            }
            return (0., 0., 0.);
        }
        let b = s.border();
        let (w, h) = self.picture(leaf, cw);
        let (ml, mt) = (px(s.margin[3]), px(s.margin[0]));
        let (bw, bh) = (
            w + b[1] + b[3] + s.padding[1] + s.padding[3],
            h + b[0] + b[2] + s.padding[0] + s.padding[2],
        );
        if s.own_bg.is_some() || b.iter().any(|b| *b > 0.) {
            self.items.push(Item {
                kind: Kind::Paint,
                x: ml,
                y: mt,
                w: bw,
                h: bh,
                style: *s,
                border: b,
                ..Default::default()
            });
        }
        self.items.push(Item {
            kind: Kind::Image,
            x: ml + b[3] + s.padding[3],
            y: mt + b[0] + s.padding[0],
            w,
            h,
            leaf: s.leaf,
            style: *s,
            link: leaf.link.clone(),
                anchor: leaf.anchor,
            ink: [ml + b[3] + s.padding[3], mt + b[0] + s.padding[0], w, h],
            ..Default::default()
        });
        let height = bh + mt + px(s.margin[2]);
        (bw + ml + px(s.margin[1]), height, height)
    }

    /// An inline block or a floated box, sized to its content when it has no width.
    fn atom(&mut self, el: &Element, cw: f32) -> Atom {
        let s = &el.style;
        let start = self.items.len();
        let (ml, mr) = (px(s.margin[3]), px(s.margin[1]));
        let forced = if s.width == Len::Auto && s.display != Display::Table {
            let (min, max) = self.intrinsic(el);
            let mut w = max.min((cw - ml - mr).max(min));
            let b = s.border();
            let extra = if s.border_box { 0. } else { b[1] + b[3] + s.padding[1] + s.padding[3] };
            if let Some(m) = s.max_width.resolve(cw) {
                w = w.min(m + extra);
            }
            if let Some(m) = s.min_width.resolve(cw) {
                w = w.max(m + extra);
            }
            Some(w)
        } else {
            None
        };
        let p = self.element(el, cw - ml - mr, forced, true);
        let mt = px(s.margin[0]);
        self.shift(start, ml, mt);
        let h = p.h + mt + px(s.margin[2]);
        Atom {
            start,
            end: self.items.len(),
            w: p.w + ml + mr,
            h,
            left: 0.,
            top: 0.,
            asc: p.baseline.map(|b| b + mt).unwrap_or(h),
            valign: s.valign,
            ghost: false,
                                trail: false,
        }
    }

    /// Floated and aligned boxes sit side by side and wrap like words.
    fn floats(&mut self, nodes: &[Node], style: &Style, width: f32) -> f32 {
        let mut atoms: Vec<(Atom, i32)> = Vec::new();
        for node in nodes {
            match node {
                Node::Box(el) => {
                    let atom = self.atom(el, width);
                    atoms.push((atom, el.style.float));
                }
                Node::Leaf(id) => {
                    let leaf = &self.leaves[*id - 1];
                    let start = self.items.len();
                    let (w, h, _) = self.image(leaf, width);
                    atoms.push((
                        Atom {
                            start,
                            end: self.items.len(),
                            w,
                            h,
                            left: 0.,
                            top: 0.,
                            asc: h,
                            valign: 1,
                            ghost: false,
                                trail: false,
                        },
                        leaf.style.float,
                    ));
                }
                _ => {}
            }
        }
        let _ = style;
        let (mut y, mut row, mut left, mut right, mut i) = (0f32, 0f32, 0f32, 0f32, 0);
        while i < atoms.len() {
            let (atom, side) = &atoms[i];
            if left + right > 0. && left + right + atom.w > width + 0.5 {
                y += row;
                row = 0.;
                left = 0.;
                right = 0.;
            }
            let x = if *side == 2 {
                right += atom.w;
                width - right
            } else {
                left += atom.w;
                left - atom.w
            };
            row = row.max(atom.h);
            let (start, end) = (atom.start, atom.end);
            self.shift_range(start, end, x, y);
            i += 1;
        }
        y + row
    }

    fn finish(&mut self, line: &mut Line, style: &Style, width: f32, y: &mut f32, strut: (f32, f32, f32)) -> f32 {
        let (mut asc, mut desc) = (strut.0, strut.1);
        for a in &line.atoms {
            if matches!(a.valign, 0 | 4) {
                asc = asc.max(a.asc);
                desc = desc.max(a.h - a.asc);
            }
        }
        let mut height = asc + desc;
        for a in &line.atoms {
            if !matches!(a.valign, 0 | 4) {
                height = height.max(a.h);
            }
        }
        let free = (width - line.x).max(0.);
        let offset = if line.pinned {
            0.
        } else {
            match style.align {
                1 => free / 2.,
                2 => free,
                3 => 0.,
                _ if style.rtl => free,
                _ => 0.,
            }
        };
        let used = line.x;
        for a in std::mem::take(&mut line.atoms) {
            if a.ghost {
                continue;
            }
            let x = if style.rtl && !line.pinned {
                offset + used - a.left - a.w
            } else {
                offset + a.left
            };
            // A short run has a pixel or two of room over what its letters
            // take. At the end of a line that is written from right to
            // left, or set to the right or the middle, that room would
            // reach past the line. It is then before the letters and not
            // after them, and the letters are where they were: set to
            // the right of their room. A line from the left that is full
            // is left as it was.
            if a.end == a.start + 1 && (style.rtl && !line.pinned || offset > 0.) {
                let item = &mut self.items[a.start];
                let extra = item.w - a.w;
                if item.kind == Kind::Text && item.nowrap && item.align == 0 && extra > 0. && x + item.w > width + 0.01 {
                    item.align = 2;
                    item.x -= extra;
                }
            }
            let top = match a.valign {
                1 => 0.,
                2 => height - a.h,
                3 => (height - a.h) / 2.,
                _ => asc - a.asc,
            };
            self.shift_range(a.start, a.end, x, *y + top + a.top);
        }
        let baseline = *y + asc;
        *y += height;
        *line = Line::default();
        baseline
    }

    /// Lines of text, pictures and inline blocks.
    fn lines(&mut self, nodes: &[Node], style: &Style, width: f32) -> (f32, Option<f32>) {
        let strut = self.strut(style);
        let gap = self.space(style);
        let mut line = Line::default();
        let mut y = 0f32;
        let mut baseline = None;
        for node in nodes {
            let atom = match node {
                Node::Space(_) => {
                    line.space = !line.atoms.is_empty();
                    continue;
                }
                Node::Break(s, n) => {
                    let s = *s;
                    for k in 0..*n {
                        if k == 0 && !line.atoms.is_empty() {
                            baseline = Some(self.finish(&mut line, style, width, &mut y, strut));
                        } else {
                            let empty = self.strut(&s);
                            baseline = Some(self.finish(&mut line, style, width, &mut y, empty));
                        }
                    }
                    continue;
                }
                Node::Box(el) => self.atom(el, width),
                Node::Leaf(id) => {
                    let leaf = &self.leaves[*id - 1];
                    if !leaf.src.is_empty() {
                        let start = self.items.len();
                        let (w, h, asc) = self.image(leaf, width);
                        Atom {
                            start,
                            end: self.items.len(),
                            w,
                            h,
                            left: 0.,
                            top: 0.,
                            asc,
                            valign: leaf.style.valign,
                            ghost: false,
                                trail: false,
                        }
                    } else {
                        let s = leaf.style;
                        let (a, _, l) = self.strut(&s);
                        // A line is never shorter than its container's strut.
                        let (a, l) = if strut.2 > l { (a + (strut.2 - l) / 2., strut.2) } else { (a, l) };
                        let m = self.shaper.metrics(&font(&s));
                        let glyphs = (m.ascent + m.descent) * s.size;
                        let factor = m.factor(s.size, l);
                        // White space that opens the run separates it from what came before.
                        line.space |= s.space_before && !line.atoms.is_empty();
                        let lead = if line.space { gap } else { 0. };
                        let room = width - line.x - lead;
                        let max = self.shaped(*id).max;
                        let start = self.items.len();
                        let align = match s.align {
                            1 => 1,
                            2 => 2,
                            3 => 0,
                            _ if leaf.rtl || style.rtl => 2,
                            _ => 0,
                        };
                        let own_side = leaf.rtl != style.rtl && s.align == 0 && line.atoms.is_empty();
                        let verbatim = s.pre && s.nowrap;
                        if s.nowrap && !verbatim || !own_side && max <= room + 0.5 && (!line.atoms.is_empty() || max <= width + 0.5) && self.shaped(*id).wrap(None).lines <= 1 {
                            // A short run sits on the line like a word.
                            let w = max.ceil() + 1.;
                            self.items.push(Item {
                                kind: Kind::Text,
                                w,
                                h: l,
                                leaf: s.leaf,
                                style: s,
                                link: leaf.link.clone(),
                anchor: leaf.anchor,
                                factor,
                                nowrap: true,
                                align: 0,
                                ink: [0., (l - glyphs) / 2., max, glyphs],
                                ..Default::default()
                            });
                            Atom {
                                start,
                                end: self.items.len(),
                                w: max,
                                h: l,
                                left: 0.,
                                top: 0.,
                                asc: a,
                                valign: 0,
                                ghost: false,
                                trail: s.space_after,
                            }
                        } else {
                            if !line.atoms.is_empty() {
                                baseline = Some(self.finish(&mut line, style, width, &mut y, strut));
                            }
                            // Preformatted lines end where the author ended
                            // them, while they fit in the pane.
                            let verbatim = verbatim && max <= width + 0.5;
                            let wrapped = self.shaped(*id).wrap(if verbatim { None } else { Some(width) });
                            let align = if s.pre && s.nowrap { 0 } else { align };
                            let n = wrapped.lines.max(1);
                            let free = (width - wrapped.width).max(0.);
                            let x = match align {
                                1 => free / 2.,
                                2 => free,
                                _ => 0.,
                            };
                            self.items.push(Item {
                                kind: Kind::Text,
                                x: 0.,
                                y,
                                w: if verbatim { width.max(wrapped.width.ceil() + 1.) } else { width },
                                h: n as f32 * l,
                                leaf: s.leaf,
                                style: s,
                                link: leaf.link.clone(),
                anchor: leaf.anchor,
                                factor,
                                nowrap: verbatim,
                                align,
                                ink: [x, y + (l - glyphs) / 2., wrapped.width, (n - 1) as f32 * l + glyphs],
                                ..Default::default()
                            });
                            // Everything but the last line is settled. Later
                            // content continues after the last one.
                            y += (n - 1) as f32 * l;
                            let last_free = (width - wrapped.last).max(0.);
                            line.x = match align {
                                1 => last_free / 2. + wrapped.last,
                                2 => width,
                                _ => wrapped.last,
                            };
                            line.pinned = true;
                            line.space = s.space_after;
                            line.atoms.push(Atom {
                                start,
                                end: start,
                                w: 0.,
                                h: l,
                                left: 0.,
                                top: 0.,
                                asc: a,
                                valign: 0,
                                ghost: true,
                                trail: false,
                            });
                            continue;
                        }
                    }
                }
            };
            let mut atom = atom;
            let lead = if line.space && !line.atoms.is_empty() { gap } else { 0. };
            if !line.atoms.is_empty() && line.x + lead + atom.w > width + 0.5 {
                baseline = Some(self.finish(&mut line, style, width, &mut y, strut));
            } else {
                line.x += lead;
            }
            atom.left = line.x;
            line.x += atom.w;
            line.space = atom.trail;
            line.atoms.push(atom);
        }
        if !line.atoms.is_empty() {
            baseline = Some(self.finish(&mut line, style, width, &mut y, strut));
        }
        (y, baseline)
    }

    fn boxes(nodes: &[Node]) -> Vec<&Element> {
        nodes
            .iter()
            .filter_map(|n| match n {
                Node::Box(el) => Some(&**el),
                _ => None,
            })
            .collect()
    }

    /// Cells of a row. Children that are not cells share an anonymous one.
    fn cells(row: &Element) -> Vec<Slot<'_>> {
        let mut slots = Vec::new();
        if row.style.display != Display::Row {
            return slots;
        }
        let mut loose: Option<usize> = None;
        fn close<'n>(row: &'n Element, slots: &mut Vec<Slot<'n>>, loose: &mut Option<usize>, end: usize) {
            if let Some(start) = loose.take() {
                let nodes = &row.children[start..end];
                if nodes.iter().any(|n| !matches!(n, Node::Space(_))) {
                    slots.push(Slot::Loose(nodes, &row.style));
                }
            }
        }
        for (k, node) in row.children.iter().enumerate() {
            match node {
                Node::Box(cell) if cell.style.display == Display::Cell => {
                    close(row, &mut slots, &mut loose, k);
                    slots.push(Slot::Cell(cell));
                }
                _ => {
                    loose.get_or_insert(k);
                }
            }
        }
        close(row, &mut slots, &mut loose, row.children.len());
        slots
    }

    fn columns(&mut self, rows: &[&Element], spacing: f32) -> Columns {
        let mut cols = Columns {
            min: Vec::new(),
            max: Vec::new(),
            spec: Vec::new(),
        };
        let mut spans = Vec::new();
        // A cell that stands in more rows than its own takes its columns
        // in the rows under it too: their cells begin beside it.
        let mut held = Held::default();
        for (at, row) in rows.iter().enumerate() {
            let mut c = 0;
            if at > 0 {
                held.next();
            }
            for slot in Self::cells(row) {
                c = held.free(c);
                let cell = match slot {
                    Slot::Cell(cell) => cell,
                    Slot::Loose(nodes, style) => {
                        while cols.min.len() <= c {
                            cols.min.push(0.);
                            cols.max.push(0.);
                            cols.spec.push(Col::Auto);
                        }
                        let (min, max) = self.flow_widths(nodes, style);
                        cols.min[c] = cols.min[c].max(min);
                        cols.max[c] = cols.max[c].max(max);
                        c += 1;
                        continue;
                    }
                };
                let span = (cell.style.colspan as usize).min(64);
                held.hold(c, span, (cell.style.rowspan as usize).min(rows.len() - at));
                while cols.min.len() < c + span {
                    cols.min.push(0.);
                    cols.max.push(0.);
                    cols.spec.push(Col::Auto);
                }
                let (min, max) = self.intrinsic(cell);
                let s = &cell.style;
                let b = s.border();
                let extra = if s.border_box { 0. } else { b[1] + b[3] + s.padding[1] + s.padding[3] };
                if span == 1 {
                    cols.min[c] = cols.min[c].max(min);
                    cols.max[c] = cols.max[c].max(max);
                    match (s.width, cols.spec[c]) {
                        (Len::Pct(p), Col::Pct(q)) => cols.spec[c] = Col::Pct(p.max(q)),
                        (Len::Pct(p), _) => cols.spec[c] = Col::Pct(p),
                        (Len::Px(w), Col::Px(v)) => cols.spec[c] = Col::Px(v.max(w + extra)),
                        (Len::Px(w), Col::Auto) => cols.spec[c] = Col::Px(w + extra),
                        _ => {}
                    }
                } else {
                    spans.push((c, span, min, max));
                }
                c += span;
            }
        }
        for (c, span, min, max) in spans {
            let gaps = spacing * (span - 1) as f32;
            let have: f32 = cols.min[c..c + span].iter().sum::<f32>() + gaps;
            for k in c..c + span {
                cols.max[k] = cols.max[k].max(cols.min[k]);
            }
            if min > have {
                // The spanned columns first grow towards what they prefer.
                // Only what is still missing widens them further.
                let mut missing = min - have;
                let room: f32 = (c..c + span).map(|k| cols.max[k] - cols.min[k]).sum();
                let taken = missing.min(room);
                if room > 0. {
                    for k in c..c + span {
                        cols.min[k] += taken * (cols.max[k] - cols.min[k]) / room;
                    }
                }
                missing -= taken;
                let weight: f32 = cols.max[c..c + span].iter().sum();
                for k in c..c + span {
                    cols.min[k] += if weight > 0. {
                        missing * cols.max[k] / weight
                    } else {
                        missing / span as f32
                    };
                    cols.max[k] = cols.max[k].max(cols.min[k]);
                }
            }
            let have: f32 = cols.max[c..c + span].iter().sum::<f32>() + gaps;
            if max > have {
                let weight = have - gaps;
                for k in c..c + span {
                    cols.max[k] += if weight > 0. {
                        (max - have) * cols.max[k] / weight
                    } else {
                        (max - have) / span as f32
                    };
                }
            }
        }
        for k in 0..cols.min.len() {
            cols.max[k] = cols.max[k].max(cols.min[k]);
        }
        cols
    }

    fn table_widths(&mut self, s: &Style, rows: &[&Element]) -> (f32, f32) {
        let b = s.border();
        let cols = self.columns(rows, s.spacing);
        let n = cols.min.len();
        let fixed = b[1] + b[3] + s.padding[1] + s.padding[3] + if n > 0 { s.spacing * (n + 1) as f32 } else { 0. };
        let min: f32 = cols.min.iter().sum();
        let mut max = 0f32;
        let mut rest = 0f32;
        let mut percent = 0f32;
        let mut scaled = 0f32;
        for k in 0..n {
            let preferred = match cols.spec[k] {
                Col::Px(w) => w.max(cols.min[k]),
                _ => cols.max[k],
            };
            max += preferred;
            match cols.spec[k] {
                Col::Pct(p) if p > 0. => {
                    percent += p;
                    scaled = scaled.max(preferred * 100. / p);
                }
                _ => rest += preferred,
            }
        }
        // A percentage column asks the table to be wide enough to honour it.
        if percent > 0. {
            if percent < 100. && rest > 0. {
                scaled = scaled.max(rest * 100. / (100. - percent));
            } else if rest > 0. {
                scaled = BIG;
            }
            max = max.max(scaled);
        }
        // Blocks that are not rows widen the table like one spanning cell.
        let (mut min, mut max) = (min, max);
        for el in rows {
            if el.style.display != Display::Row {
                let (a, b) = self.intrinsic(el);
                min = min.max(a);
                max = max.max(b);
            }
        }
        (min + fixed, max + fixed)
    }

    fn distribute(cols: &Columns, available: f32) -> Vec<f32> {
        let n = cols.min.len();
        let mut target = vec![0f32; n];
        let mut percent = 0f32;
        for k in 0..n {
            target[k] = match cols.spec[k] {
                Col::Pct(p) => {
                    let p = p.min((100. - percent).max(0.));
                    percent += p;
                    cols.min[k].max(available * p / 100.)
                }
                Col::Px(w) => cols.min[k].max(w),
                Col::Auto => cols.max[k],
            };
        }
        let total: f32 = target.iter().sum();
        if total <= available {
            let extra = available - total;
            let tier = |want: fn(&Col) -> bool| -> Vec<usize> { (0..n).filter(|k| want(&cols.spec[*k])).collect() };
            let mut chosen = tier(|c| matches!(c, Col::Auto));
            if chosen.is_empty() {
                chosen = tier(|c| matches!(c, Col::Px(_)));
            }
            if chosen.is_empty() {
                chosen = (0..n).collect();
            }
            let weight: f32 = chosen.iter().map(|k| target[*k]).sum();
            for k in &chosen {
                target[*k] += if weight > 0. {
                    extra * target[*k] / weight
                } else {
                    extra / chosen.len() as f32
                };
            }
            return target;
        }
        // Too narrow: percentages are honoured first, then fixed widths,
        // and text columns give way first.
        let mut w = cols.min.clone();
        let mut left = (available - w.iter().sum::<f32>()).max(0.);
        for tier in 0..3 {
            let chosen: Vec<usize> = (0..n)
                .filter(|k| match cols.spec[*k] {
                    Col::Pct(_) => tier == 0,
                    Col::Px(_) => tier == 1,
                    Col::Auto => tier == 2,
                })
                .collect();
            let want: f32 = chosen.iter().map(|k| target[*k] - w[*k]).sum();
            if want <= 0. {
                continue;
            }
            let give = want.min(left);
            for k in chosen {
                w[k] += give * (target[k] - w[k]) / want;
            }
            left -= give;
        }
        w
    }

    fn table(&mut self, el: Option<&Element>, s: &Style, rows: &[&Element], cw: f32, forced: Option<f32>) -> Placed {
        let b = s.border();
        let cols = self.columns(rows, s.spacing);
        let n = cols.min.len();
        let (min, max) = self.table_widths(s, rows);
        let room = (cw - px(s.margin[1]) - px(s.margin[3])).max(0.);
        let mut width = match forced {
            Some(w) => w,
            None => match s.width.resolve(cw) {
                Some(w) => w.max(min),
                None => max.min(room.max(min)),
            },
        };
        if forced.is_none() {
            if let Some(m) = s.max_width.resolve(cw) {
                width = width.min(m.max(min));
            }
            if let Some(m) = s.min_width.resolve(cw) {
                width = width.max(m);
            }
        }
        let fixed = b[1] + b[3] + s.padding[1] + s.padding[3] + if n > 0 { s.spacing * (n + 1) as f32 } else { 0. };
        let inner = (width - b[1] - b[3] - s.padding[1] - s.padding[3]).max(0.);
        let w = Self::distribute(&cols, (width - fixed).max(0.));
        let start = self.items.len();
        let painted = el.is_some_and(|el| self.paint(el));
        let origin = (b[3] + s.padding[3], b[0] + s.padding[0]);
        struct Cell {
            from: usize,
            to: usize,
            x: f32,
            w: f32,
            content: f32,
            painted: bool,
            valign: i32,
            left: f32,
            top: f32,
            /// The rows it stands in, and how high it is by itself.
            rows: usize,
            natural: f32,
        }
        // Every row paints before any cell does: a cell that stands in
        // two rows is over the second of them, and not under it.
        let bands: Vec<Option<usize>> = rows
            .iter()
            .map(|row| {
                let at = self.items.len();
                (row.style.display == Display::Row && self.paint(row)).then_some(at)
            })
            .collect();
        let mut laid: Vec<(f32, Vec<Cell>, Option<usize>)> = Vec::new();
        let mut held = Held::default();
        for (at, row) in rows.iter().enumerate() {
            if at > 0 {
                held.next();
            }
            let mut cells = Vec::new();
            let mut height = 0f32;
            match row {
                tr if tr.style.display == Display::Row => {
                    if let Len::Px(h) = tr.style.height {
                        height = h;
                    }
                    let mut c = 0;
                    for slot in Self::cells(row) {
                        c = held.free(c);
                        if c >= n {
                            break;
                        }
                        let cell = match slot {
                            Slot::Cell(cell) => cell,
                            Slot::Loose(nodes, style) => {
                                let before: f32 = w[..c].iter().sum::<f32>() + s.spacing * (c + 1) as f32;
                                let x = if s.rtl { inner - before - w[c] } else { before };
                                let first = self.items.len();
                                let flowed = self.flow(nodes, style, w[c], false, false);
                                height = height.max(flowed.h);
                                cells.push(Cell {
                                    from: first,
                                    to: self.items.len(),
                                    x,
                                    w: w[c],
                                    content: flowed.h,
                                    painted: false,
                                    valign: 1,
                                    left: 0.,
                                    top: 0.,
                                    rows: 1,
                                    natural: flowed.h,
                                });
                                c += 1;
                                continue;
                            }
                        };
                        let span = (cell.style.colspan as usize).clamp(1, n - c);
                        let tall = (cell.style.rowspan as usize).clamp(1, rows.len() - at);
                        held.hold(c, span, tall);
                        let cell_w = w[c..c + span].iter().sum::<f32>() + s.spacing * (span - 1) as f32;
                        let before: f32 = w[..c].iter().sum::<f32>() + s.spacing * (c + 1) as f32;
                        let x = if s.rtl { inner - before - cell_w } else { before };
                        let cs = &cell.style;
                        let cb = cs.border();
                        let extra_w = cb[1] + cb[3] + cs.padding[1] + cs.padding[3];
                        let extra_h = cb[0] + cb[2] + cs.padding[0] + cs.padding[2];
                        let first = self.items.len();
                        let cell_painted = self.paint(cell);
                        let flowed = self.flow(&cell.children, cs, (cell_w - extra_w).max(0.), false, false);
                        let mut natural = flowed.h + extra_h;
                        if let Len::Px(h) = cs.height {
                            natural = natural.max(if cs.border_box { h } else { h + extra_h });
                        }
                        natural = natural.max(cs.min_height + if cs.border_box { 0. } else { extra_h });
                        // A cell in several rows asks nothing of its own row alone.
                        if tall == 1 {
                            height = height.max(natural);
                        }
                        cells.push(Cell {
                            from: first,
                            to: self.items.len(),
                            x,
                            w: cell_w,
                            content: flowed.h + extra_h,
                            painted: cell_painted,
                            valign: cs.valign,
                            left: cb[3] + cs.padding[3],
                            top: cb[0] + cs.padding[0],
                            rows: tall,
                            natural,
                        });
                        c += span;
                    }
                }
                block => {
                    let first = self.items.len();
                    let p = self.element(block, inner, None, true);
                    height = p.h + p.mt.size() + p.mb.size();
                    self.shift(first, 0., p.mt.size());
                    cells.push(Cell {
                        from: first,
                        to: self.items.len(),
                        x: 0.,
                        w: inner,
                        content: height,
                        painted: false,
                        valign: 1,
                        left: 0.,
                        top: 0.,
                        rows: 1,
                        natural: height,
                    });
                }
            }
            laid.push((height, cells, bands[at]));
        }
        // The rows a tall cell stands in are together as high as it is:
        // what they lack is shared between them.
        for at in 0..laid.len() {
            let tall: Vec<(usize, f32)> = laid[at].1.iter().filter(|cell| cell.rows > 1).map(|cell| (cell.rows, cell.natural)).collect();
            for (span, natural) in tall {
                let end = (at + span).min(laid.len());
                let have: f32 = laid[at..end].iter().map(|r| r.0).sum::<f32>() + s.spacing * (end - at - 1) as f32;
                if natural > have {
                    let each = (natural - have) / (end - at) as f32;
                    laid[at..end].iter_mut().for_each(|r| r.0 += each);
                }
            }
        }
        // Extra height a table asks for is shared between its rows.
        let rows_h: f32 = laid.iter().map(|r| r.0).sum::<f32>() + if laid.is_empty() { 0. } else { s.spacing * (laid.len() + 1) as f32 };
        let vertical = b[0] + b[2] + s.padding[0] + s.padding[2];
        let mut wanted = match s.height {
            Len::Px(h) => (h - vertical).max(rows_h),
            _ => rows_h,
        };
        wanted = wanted.max(s.min_height - vertical);
        if wanted > rows_h && !laid.is_empty() {
            let each = (wanted - rows_h) / laid.len() as f32;
            laid.iter_mut().for_each(|r| r.0 += each);
        }
        let mut y = if laid.is_empty() { 0. } else { s.spacing };
        let heights: Vec<f32> = laid.iter().map(|r| r.0).collect();
        for (at, (height, cells, band)) in laid.iter().enumerate() {
            if let Some(band) = band {
                let item = &mut self.items[*band];
                item.x = origin.0 + s.spacing;
                item.y = origin.1 + y;
                item.w = (inner - 2. * s.spacing).max(0.);
                item.h = *height;
            }
            for cell in cells {
                // A cell is as high as the rows it stands in, and what is between them.
                let end = (at + cell.rows).min(heights.len());
                let height = &(heights[at..end].iter().sum::<f32>() + s.spacing * (end - at - 1) as f32);
                let slack = height - cell.content;
                let dy = match cell.valign {
                    1 | 4 => 0.,
                    2 => slack,
                    _ => slack / 2.,
                };
                let own = cell.from + usize::from(cell.painted);
                if cell.painted {
                    let item = &mut self.items[cell.from];
                    item.x = origin.0 + cell.x;
                    item.y = origin.1 + y;
                    item.w = cell.w;
                    item.h = *height;
                }
                self.shift_range(own, cell.to, origin.0 + cell.x + cell.left, origin.1 + y + dy + cell.top);
            }
            y += height + s.spacing;
        }
        let total = y + vertical;
        if painted {
            let item = &mut self.items[start];
            item.w = width;
            item.h = total;
        }
        Placed {
            w: width,
            h: total,
            mt: Gap::of(px(s.margin[0])),
            mb: Gap::of(px(s.margin[2])),
            baseline: None,
            empty: false,
        }
    }

}

#[cfg(test)]
pub(crate) fn layout(
    tree: &Tree,
    leaves: &[Leaf],
    shaper: &mut Shaper,
    natural: &dyn Fn(&Leaf) -> Picture,
    width: f32,
) -> Page {
    Engine::new(leaves, shaper, natural).page(tree, width)
}

/// The same, keeping the shaped text between calls. Shaping is most of the
/// cost of a layout and does not depend on the width, so a pane that is
/// being resized shapes nothing again.
pub(crate) fn layout_again(
    tree: &Tree,
    leaves: &[Leaf],
    shaper: &mut Shaper,
    natural: &dyn Fn(&Leaf) -> Picture,
    width: f32,
    shaped: &mut HashMap<usize, Shaped>,
) -> Page {
    let mut engine = Engine::new(leaves, shaper, natural);
    engine.shaped = std::mem::take(shaped);
    let (page, kept) = engine.run(tree, width);
    *shaped = kept;
    page
}
