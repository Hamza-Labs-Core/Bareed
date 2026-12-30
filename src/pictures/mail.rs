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
mod assist;
pub(crate) mod css;
mod engine;
#[cfg(test)]
pub(crate) mod gate;
mod select;
#[cfg(test)]
mod tests;
mod text;
pub(crate) mod tree;

use super::{tokens, Block, CachedImage, StartTag, Token};
pub(crate) use css::{attribute, background, body, classes};
use engine::{Item, Kind, Picture};
use slint::{Model, ModelRc, VecModel};
use std::cell::RefCell;
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
pub(crate) use tree::{reader_tokens, Anchor, Style};

/// One parsed message. Every block made from it shares it.
pub(crate) struct Document {
    tree: tree::Tree,
    leaves: Vec<tree::Leaf>,
    /// The same message as a pane no wider than this shows it, widest
    /// first: a message may keep rules for narrow panes, and with them it
    /// is another page. Each is read apart, as the reader reads it.
    narrow: Vec<(f32, Arc<Document>)>,
    /// The links of this page and then of every narrow one.
    judged: Vec<Anchor>,
}

/// How many narrow pages a message is read as. Its widest rules are kept.
const NARROW_KEPT: usize = 2;

impl Document {
    /// What every link of the page says, as the page shows it: in a wide
    /// pane, and in each narrow one where the message is another page.
    /// A link is judged by every way the reader may come to see it.
    pub(crate) fn anchors(&self) -> &[Anchor] {
        if self.narrow.is_empty() {
            &self.tree.anchors
        } else {
            &self.judged
        }
    }

    /// Read a message: once as it is in a wide pane, and once more for
    /// each of the widths it keeps other rules for.
    fn read(html: &str) -> Option<Self> {
        let (mut tree, leaves) = tree::parse(html)?;
        // Once for a message: every judging of it reads the same links.
        uncover(&mut tree, &leaves);
        let mut narrow = Vec::new();
        let mut judged = Vec::new();
        for width in tree.breaks.iter().copied().take(NARROW_KEPT) {
            // A narrow page over a budget is not shown: the wide one is,
            // made smaller, as it was before narrow pages were read.
            if let Some((mut tree, leaves)) = tree::parse_at(html, width) {
                uncover(&mut tree, &leaves);
                judged.extend(tree.anchors.iter().cloned());
                narrow.push((width, Arc::new(Document { tree, leaves, narrow: Vec::new(), judged: Vec::new() })));
            }
        }
        if !narrow.is_empty() {
            let mut all = tree.anchors.clone();
            all.append(&mut judged);
            judged = all;
        }
        Some(Document { tree, leaves, narrow, judged })
    }
}

/// Which of the narrow pages a pane of this width shows: the narrowest
/// one made for a pane at least as wide. None: the wide page.
fn narrowed<T>(narrow: &[(f32, T)], width: f32) -> Option<usize> {
    narrow.iter().rposition(|(made_for, _)| width <= *made_for)
}

/// A browser would lay this message out in quirks mode, and it matters:
/// it is a whole document, it has no doctype of the standard kind, and
/// it has a table, which is where quirks mode differs for mail. The
/// sanitizer says so in the copy it stores, since the doctype itself does
/// not survive it. A message that is only a piece of markup is no
/// document: it is shown inside whatever page shows it, by that page's
/// rules, which for every mail reader of today are the standard's.
pub(crate) fn quirky(html: &str) -> bool {
    let has = |needle: &str| {
        html.as_bytes().windows(needle.len()).any(|window| window.eq_ignore_ascii_case(needle.as_bytes()))
    };
    css::mode(html) == css::Mode::Quirks && has("<table") && (has("<html") || has("<body"))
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
    let doc = Arc::new(Document::read(html)?);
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
    names: HashMap<usize, String>,
    /// How much room the words take that stand in for a linked picture
    /// which is not shown, by leaf, for one window scale.
    stood: RefCell<HashMap<usize, (f32, f32)>>,
    /// Its remote pictures are allowed or still being decided, so one that
    /// says only its width keeps a likely room. Not when they are blocked:
    /// a picture that will not come leaves no hole. A picture carried in
    /// the message is never blocked and always keeps its room.
    room: std::cell::Cell<bool>,
    /// The links inside each run of rich text, as last broken into lines:
    /// by leaf, width and alignment, with places counted from the run.
    told: RefCell<HashMap<(usize, u32, bool, i32), Rc<Vec<select::Stop>>>>,
    /// The text as shaped for one window scale. Shaping does not depend on
    /// the width, so a pane being resized only breaks the lines again.
    shaped: RefCell<(f32, HashMap<usize, text::Shaped>)>,
    /// The message as narrow panes show it, widest first.
    narrow: Vec<(f32, Rc<Shown>)>,
}

impl Shown {
    /// The page a pane of this width shows.
    fn at(this: &Rc<Shown>, width: f32) -> Rc<Shown> {
        match narrowed(&this.narrow, width) {
            Some(index) => this.narrow[index].1.clone(),
            None => this.clone(),
        }
    }

    /// What a link box or a linked picture is called: the words of the
    /// link, or else where it leads.
    /// The link is known by which anchor it is, not by where it leads:
    /// two that lead to one address are each called by their own words.
    fn named(&self, anchor: usize, link: &str) -> String {
        self.names.get(&anchor).map(String::as_str).unwrap_or(link).chars().take(160).collect()
    }

    /// The picture is on its way or may be: it is carried in the message,
    /// or the remote pictures of the message are not blocked.
    fn expected(&self, leaf: &tree::Leaf) -> bool {
        self.room.get() || !remote(&leaf.src)
    }

    /// What a picture is called: what it says of itself. One that says
    /// nothing and is a link is called by the words of the link, or else
    /// by where it leads. Never by what another picture says.
    fn pictured(&self, leaf: &tree::Leaf) -> String {
        let own = leaf.label.trim();
        if !own.is_empty() || leaf.link.is_empty() {
            return leaf.label.clone();
        }
        if leaf.worded {
            return self.named(leaf.anchor, &leaf.link);
        }
        leaf.link.chars().take(160).collect()
    }

    /// Words stand in for this picture: it is a link, it is blocked and
    /// will not come, and it kept no room of its own. A reader with the
    /// keyboard can then reach the link, as one with a pointer can see
    /// it. Not for a tracking pixel, and not when the picture says nothing
    /// and its own anchor has words beside it that already are the link.
    /// Words of another anchor that leads to the same address are not
    /// beside this picture, and do not stand for it.
    fn stands(&self, leaf: &tree::Leaf) -> bool {
        !leaf.link.is_empty()
            && !leaf.src.is_empty()
            && !leaf.style.is_backdrop
            && !pixel(&leaf.style)
            && !self.expected(leaf)
            && (!leaf.label.trim().is_empty() || !leaf.worded)
    }

    /// The words that stand in for it: what the picture says, or else the
    /// host the link leads to, as the tip shows it: cut at its start when
    /// it is long, so that its end, which says whose it is, is there.
    fn standing(&self, leaf: &tree::Leaf) -> String {
        let own = leaf.label.trim();
        if !own.is_empty() {
            return own.chars().filter(|c| !c.is_control()).take(160).collect();
        }
        let (host, address) = tip(&leaf.link);
        if host.is_empty() {
            address
        } else {
            host
        }
    }

    fn picture(&self, leaf: &tree::Leaf) -> Picture {
        match self.shown(leaf) {
            Picture::Absent if self.stands(leaf) => match self.stood.borrow().get(&leaf.style.leaf) {
                Some((w, h)) => Picture::Named(*w, *h),
                None => Picture::Absent,
            },
            shown => shown,
        }
    }

    fn shown(&self, leaf: &tree::Leaf) -> Picture {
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
            // Nothing learned earlier is used for a picture that is blocked:
            // it will not come, and its room would be a hole.
            _ => match known(&leaf.src).or_else(|| carried(&leaf.src)).filter(|_| self.expected(leaf)) {
                Some((w, h)) if !leaf.style.is_backdrop => Picture::Sized(w, h),
                _ if self.seen.contains_key(&leaf.style.leaf) && leaf.style.reserve() => Picture::Unknown,
                // Only its width is said. It keeps room of a likely shape
                // until its own is known, so that what is under it moves
                // little when it arrives, and never by more than this.
                _ if self.expected(leaf) && self.seen.contains_key(&leaf.style.leaf) => match provisional(&leaf.style) {
                    Some((w, h)) => Picture::Sized(w, h),
                    None => Picture::Absent,
                },
                _ => Picture::Absent,
            },
        }
    }
}

/// The words that stand in for a picture are written as the text around
/// it is, and never too small to read.
fn standing_style(leaf: &tree::Leaf) -> Style {
    let mut style = leaf.style;
    if style.size < 11. {
        style.size = 14.;
    }
    style
}

/// The face the words are painted in: the one they were measured
/// in. A leaf that names no family was measured in the face of the system,
/// and Slint is asked for that face by name, not left to choose its own.
fn paint_family(shaper: &mut text::Shaper, style: &Style) -> String {
    [style.family(), "system-ui", "sans-serif"]
        .into_iter()
        .map(|family| shaper.concrete(family))
        .find(|family| !family.is_empty())
        .unwrap_or_default()
}

/// A picture that is fetched, and so can be blocked. One carried in the
/// message, as a part of it or as data, is not.
fn remote(src: &str) -> bool {
    let starts = |prefix: &str| src.get(..prefix.len()).is_some_and(|p| p.eq_ignore_ascii_case(prefix));
    !(starts("cid:") || starts("data:"))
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

/// What each link of a message is called: its own words, as the page
/// shows them, or else what the first picture in it says. By anchor,
/// counted from one as the parser counts them.
fn names(anchors: &[tree::Anchor]) -> HashMap<usize, String> {
    let mut names = HashMap::new();
    for (at, anchor) in anchors.iter().enumerate() {
        let words = anchor.words.trim();
        let name = if words.is_empty() { anchor.said.first().map(String::as_str).unwrap_or("") } else { words };
        if !name.is_empty() {
            names.insert(at + 1, name.chars().take(640).collect());
        }
    }
    names
}

#[cfg(test)]
thread_local! {
    /// Stops every layout of links on this thread, as a broken font does.
    pub(crate) static LAYOUT_PANICS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    /// Stops it later: while a page is tried at several widths.
    pub(crate) static UNCOVER_PANICS: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
/// Whether this thread keeps a shaper for the next page that is tried.
#[cfg(test)]
pub(crate) fn keeps_trial_shaper() -> bool {
    TRIAL.with_borrow(Option::is_some)
}

/// What every link of a message says, as the page shows it, for the check
/// of each against where it leads. None: the page is not laid out, and
/// the message is shown as rich text.
pub(crate) fn anchors(html: &str) -> Option<Vec<tree::Anchor>> {
    #[cfg(test)]
    if LAYOUT_PANICS.get() {
        panic!("no layout of {html}");
    }
    Document::read(html).map(|doc| doc.anchors().to_vec())
}

/// The picture says how wide and how high it is, in pixels, so that
/// nothing of its room follows from the picture itself: by its style, or
/// by the `width` and `height` of its tag where the style does not say
/// otherwise. A height or a width of nothing is not said: the picture, or
/// the sign that it failed, takes its own. A width that is a share of the
/// room is no width where a table, a float or a box in a line asks the
/// picture how wide it would be. Where the style leaves one of the two to
/// the picture, as `height:auto` does over a height in the tag, what the
/// tag says is a guess until the picture has come.
fn known_size(style: &Style) -> bool {
    matches!(style.width, tree::Len::Px(w) if w > 0.) && matches!(style.height, tree::Len::Px(h) if h > 0.)
}

/// The widths a page is laid out at to learn what lies over its links. A
/// reader's pane is as wide as the reader made it, which nobody who wrote
/// the message knows: these stand for narrow, middling and wide panes.
const TRIED: [f32; 5] = [320., 480., 680., 900., 1200.];
/// A painted thing this near the words of a link is taken to lie over
/// them: at a width between two of those tried it may.
const SLACK: f32 = 24.;

thread_local! {
    /// Shapes the text of the pages that are tried, on whatever thread asks.
    static TRIAL: RefCell<Option<text::Shaper>> = const { RefCell::new(None) };
}

/// Lends `work` the shaper of this thread. It is put back only when the work
/// is done: one that a panic interrupted is dropped, never used again.
fn with_trial_shaper<T>(work: impl FnOnce(&mut text::Shaper) -> T) -> T {
    let mut shaper = TRIAL
        .take()
        .unwrap_or_else(|| text::Shaper::new(slint::fontique_012::shared_collection(), &[], 1.));
    let done = work(&mut shaper);
    TRIAL.set(Some(shaper));
    done
}

/// Has the next page that is tried on this thread start with a new shaper.
pub(crate) fn reset_trial_shaper() {
    TRIAL.with(|trial| {
        if let Ok(mut kept) = trial.try_borrow_mut() {
            *kept = None;
        }
    });
}

/// The parser marked every link that something pulled out of its place
/// could lie over, without knowing where anything is. The layout knows:
/// the page is laid out as the pane lays it out, at several widths, and a
/// link stays marked only if something painted in a pulled box, and
/// painted after the link's words, lies over those words or within
/// [`SLACK`] of them at one of the widths. A marked link whose words are
/// drawn nowhere stays marked: nothing is passed over for not being found.
fn uncover(tree: &mut tree::Tree, leaves: &[tree::Leaf]) {
    if !tree.anchors.iter().any(|anchor| anchor.overlapped) {
        return;
    }
    for anchor in &mut tree.anchors {
        anchor.pulled = anchor.overlapped;
    }
    // A pulled picture that does not say both how wide and how high it
    // is can be any shape once it has come, and nothing laid out here
    // says where it will reach. Every link it could lie over stays marked.
    let shapeless = leaves
        .iter()
        .any(|leaf| !leaf.src.is_empty() && !leaf.style.is_backdrop && (leaf.style.drawn_out || leaf.style.shifted) && !speck(&leaf.style) && !known_size(&leaf.style));
    if shapeless || unsettled(tree, leaves) {
        return;
    }
    let mut drawn = std::collections::HashSet::new();
    let mut under = std::collections::HashSet::new();
    with_trial_shaper(|shaper| {
        let mut shaped = HashMap::new();
        let natural = |_: &tree::Leaf| Picture::Unknown;
        for width in TRIED {
            #[cfg(test)]
            if UNCOVER_PANICS.get() {
                panic!("no layout at {width}");
            }
            let page = engine::layout_again(tree, leaves, shaper, &natural, width, &mut shaped);
            let (seen, covered) = covered(&page, leaves, &mut shaped, SLACK, &tree.anchors);
            drawn.extend(seen);
            under.extend(covered);
        }
    });
    // A link is cleared for itself: another link to the same address that
    // nothing lies over does not clear it, and one that is covered does
    // not keep it marked.
    for (at, anchor) in tree.anchors.iter_mut().enumerate() {
        if anchor.overlapped && drawn.contains(&at) && !under.contains(&at) {
            anchor.overlapped = false;
        }
    }
}

/// A picture that is not pulled itself, and whose room is not known until
/// it has come, stands between a link and something painted in a pulled
/// box. Laid out here it takes no room, or the room its attributes guess;
/// loaded, it pushes the pulled box as far as it is high, which may be
/// onto the link. Where the box lands is then not known, and the links
/// stay marked. A picture knows its room when its style says its width
/// and its height in pixels: see [`known_size`].
///
/// A picture before the link pushes the link as far as it pushes the
/// box, and settles nothing, unless the link stands beside it and not
/// under it: in another cell of its table, in whatever row, for a cell
/// may stand in several rows and a picture makes its whole column wider;
/// or next to it in its line, or beside the box it floats in or that
/// stands in the line with it. The row, or the line, is then as high as
/// the picture, the link stays where it was in it, and the pulled box
/// after them moves. Such a picture, anywhere before the pulled box,
/// keeps the links marked as well. So does a picture that is itself
/// the first link, or in it.
fn unsettled(tree: &tree::Tree, leaves: &[tree::Leaf]) -> bool {
    #[derive(Default)]
    struct Order {
        at: usize,
        first_link: Option<usize>,
        last_cover: Option<usize>,
        links: usize,
        loose: Vec<usize>,
        beside: Vec<usize>,
        /// The cells of each table that is open, the innermost last: the
        /// pictures of unknown room in each, and whether a link is in it.
        tables: Vec<Vec<(usize, usize, bool)>>,
    }
    fn rows_in(nodes: &[tree::Node]) -> bool {
        nodes.iter().any(|node| matches!(node, tree::Node::Box(el) if el.style.display == tree::Display::Row))
    }
    /// The innermost table is over: every cell of it stands beside the
    /// others, in whatever row.
    fn settle(order: &mut Order) {
        let all = order.tables.pop().unwrap_or_default();
        let linked = all.iter().filter(|cell| cell.2).count();
        let cells = all.len();
        for (from, to, link) in all {
            // A link in another cell stands beside the picture. So does
            // the picture's own, when another cell may be the higher one:
            // the row is then as high as that cell, the link stays where
            // it was in its own, and the picture moves it there.
            if to > from && (linked > usize::from(link) || (link && cells > 1)) {
                let stretched = order.loose[from..to].to_vec();
                order.beside.extend(stretched);
            }
        }
    }
    /// `cells`: every one of `nodes` stands beside the others.
    fn walk(nodes: &[tree::Node], leaves: &[tree::Leaf], order: &mut Order, cells: bool) {
        // Of each node: the pictures of unknown room in it, whether a
        // link is in it, and whether it stands beside what is next to it.
        let mut each: Vec<(usize, usize, bool, bool)> = Vec::new();
        for node in nodes {
            order.at += 1;
            let (from, links) = (order.loose.len(), order.links);
            let mut aside = cells;
            match node {
                tree::Node::Leaf(id) => {
                    let Some(leaf) = id.checked_sub(1).and_then(|at| leaves.get(at)) else {
                        continue;
                    };
                    let s = &leaf.style;
                    if !leaf.link.is_empty() || leaf.text.contains("](") {
                        order.first_link.get_or_insert(order.at);
                        order.links += 1;
                    }
                    if s.is_backdrop {
                        continue;
                    }
                    if s.drawn_out || s.shifted {
                        order.last_cover = Some(order.at);
                    }
                    // A picture that only comes after a pull is laid out
                    // where the page puts it, and pushes what is after it.
                    if !s.drawn_out && !leaf.src.is_empty() && !speck(s) {
                        if !known_size(s) {
                            order.loose.push(order.at);
                            // In a line, or floated: beside what is next to it.
                            aside |= s.float != 0 || s.display == tree::Display::Inline;
                        }
                    }
                }
                tree::Node::Box(el) => {
                    if !el.link.is_empty() {
                        order.first_link.get_or_insert(order.at);
                        order.links += 1;
                    }
                    if (el.style.drawn_out || el.style.shifted) && el.style.paints() {
                        order.last_cover = Some(order.at);
                    }
                    // A table, or anything that holds rows without being
                    // one: the layout makes a table of those rows.
                    let table = el.style.display == tree::Display::Table || rows_in(&el.children);
                    if table {
                        order.tables.push(Vec::new());
                    }
                    walk(&el.children, leaves, order, el.style.display == tree::Display::Row);
                    if table {
                        settle(order);
                    }
                    aside |= el.style.float != 0 || el.style.display == tree::Display::InlineBlock;
                    // A box that says how high it is, or how high at
                    // least, may take the picture's growth into itself and
                    // move what is in it: the pulled box after it then
                    // does not move as far as the link does.
                    let held = matches!(el.style.height, tree::Len::Px(h) if h > 0.) || el.style.min_height > 0.;
                    if held && order.links > links && order.loose.len() > from {
                        let inside = order.loose[from..].to_vec();
                        order.beside.extend(inside);
                    }
                }
                _ => {}
            }
            let found = (from, order.loose.len(), order.links > links);
            if cells {
                if let Some(table) = order.tables.last_mut() {
                    table.push(found);
                }
            }
            each.push((found.0, found.1, found.2, aside));
        }
        let linked = each.iter().filter(|node| node.2).count();
        let beside = each.len();
        for (from, to, link, aside) in each {
            if aside && to > from && (linked > usize::from(link) || (link && beside > 1)) {
                let stretched = order.loose[from..to].to_vec();
                order.beside.extend(stretched);
            }
        }
    }
    let mut order = Order::default();
    // Rows at the top of the page are a table too.
    order.tables.push(Vec::new());
    walk(&tree.root.children, leaves, &mut order, false);
    settle(&mut order);
    match (order.first_link, order.last_cover) {
        (Some(first), Some(last)) => order.loose.iter().any(|at| *at >= first && *at < last) || order.beside.iter().any(|at| *at < last),
        _ => false,
    }
}

/// What is painted after a pull lies over the words of a link when it is
/// drawn this far into their room, and not when the two only meet.
const OVER: f32 = 1.;

/// More links times painted pulled boxes than this are not held against
/// each other: a message made to be slow to judge is judged as covered.
const MEETINGS: usize = 400_000;

/// The links whose words are drawn on a laid out page, and those of them
/// that something painted in a pulled box, and painted after the words,
/// lies over or within `slack` of. Each is a link of the message, by its
/// place among `anchors`, and not an address: two links may lead to one
/// address, and only one of them be covered.
///
/// Every run knows the links that have words in it, each by its place
/// among `anchors`. Nothing is guessed from how many links there are or
/// in what order: a link broken over two lines is two stretches, two
/// links side by side are one, and a link may be drawn as none. A
/// stretch of linked words is held against every link of its run that
/// leads where the stretch leads. Links to other addresses in the run,
/// and links in other runs, are not touched by it. Covered words that
/// lead where no link of their run leads are held against every link to
/// their address, and against every link when there is none.
fn covered(
    page: &engine::Page,
    leaves: &[tree::Leaf],
    shaped: &mut HashMap<usize, text::Shaped>,
    slack: f32,
    anchors: &[Anchor],
) -> (std::collections::HashSet<usize>, std::collections::HashSet<usize>) {
    let mut drawn = std::collections::HashSet::new();
    let mut under = std::collections::HashSet::new();
    let links = select::links_drawn(page, leaves, shaped);
    // What a pulled box paints, in the order painted, and what is painted
    // after a pull. A pulled box is taken to lie over what it is near. One
    // that only comes after a pull stands next to its neighbours as it
    // would without the pull, and is near them all: it lies over a link
    // where it is drawn over the link's words, and not where it touches.
    let covers: Vec<(usize, [f32; 4])> = page
        .items
        .iter()
        .enumerate()
        .filter_map(|(at, item)| {
            if !(item.style.drawn_out || item.style.shifted) {
                return None;
            }
            // Letters in lines too close to hold them are where they are
            // drawn, and not in the room of their lines, which may be none.
            let inked = item.kind == Kind::Text && item.style.cramped() && item.ink[2] > 0. && item.ink[3] > 0.;
            let [x, y, w, h] = if inked { item.ink } else { [item.x, item.y, item.w, item.h] };
            let paints = match item.kind {
                Kind::Paint => item.style.own_bg.is_some() || item.style.backdrop > 0 || item.border.iter().any(|b| *b > 0.),
                Kind::Text | Kind::Image => true,
                Kind::Marker => false,
            };
            if !(paints && w > 0. && h > 0.) {
                return None;
            }
            let slack = if item.style.drawn_out { slack } else { slack.min(-OVER) };
            Some((at, [x - slack, y - slack, w + 2. * slack, h + 2. * slack]))
        })
        .collect();
    // Too many to hold against each other: every link drawn is covered.
    let crowded = links.len().saturating_mul(covers.len()) > MEETINGS;
    let over = |at: usize, words: &[f32; 4]| {
        crowded || covers.iter().any(|(after, cover)| {
            *after > at && cover[0] < words[0] + words[2] && words[0] < cover[0] + cover[2] && cover[1] < words[1] + words[3] && words[1] < cover[1] + cover[3]
        })
    };
    let leads = |nth: usize, address: &str| anchors[nth].link == address || anchors[nth].href == address;
    for (at, address, words) in &links {
        // The words of a link in lines too close to hold them are drawn
        // out of their lines, above and below: that is where they are.
        let item = &page.items[*at];
        let pad = if item.style.cramped() && item.ink[3] > item.h { (item.ink[3] - item.h) / 2. } else { 0. };
        let words = &[words[0], words[1] - pad, words[2], words[3] + 2. * pad];
        let hidden = over(*at, words);
        let written: &[usize] = match page.items[*at].leaf.checked_sub(1).and_then(|leaf| leaves.get(leaf)) {
            Some(leaf) => &leaf.spans,
            None => &[],
        };
        let mut own: Vec<usize> = written
            .iter()
            .filter(|span| **span > 0 && **span <= anchors.len())
            .map(|span| span - 1)
            .filter(|span| leads(*span, address.as_str()))
            .collect();
        if own.is_empty() {
            // Words that lead where no link of the run leads. Not covered,
            // they clear nothing.
            if !hidden {
                continue;
            }
            own = (0..anchors.len()).filter(|nth| leads(*nth, address.as_str())).collect();
            if own.is_empty() {
                own = (0..anchors.len()).collect();
            }
        }
        for span in own {
            drawn.insert(span);
            if hidden {
                under.insert(span);
            }
        }
    }
    // A run that has words of a link and gave no stretch of them: it is
    // painted plain, and nothing in it says where its links are. Covered,
    // it covers every link that has words in it. Not covered, it clears
    // none: it is not counted as drawn.
    let told: std::collections::HashSet<usize> = links.iter().map(|link| link.0).collect();
    for (at, item) in page.items.iter().enumerate() {
        if item.kind != Kind::Text || told.contains(&at) {
            continue;
        }
        let Some(leaf) = item.leaf.checked_sub(1).and_then(|leaf| leaves.get(leaf)) else { continue };
        if leaf.spans.is_empty() {
            continue;
        }
        let words = if item.ink[2] > 0. && item.ink[3] > 0. { item.ink } else { [item.x, item.y, item.w, item.h] };
        if over(at, &words) {
            under.extend(leaf.spans.iter().filter(|span| **span > 0 && **span <= anchors.len()).map(|span| span - 1));
        }
    }
    (drawn, under)
}

/// The links whose words are drawn on the page as it is laid out for a
/// pane of this width, and those of them something lies over.
#[cfg(test)]
fn covered_at(html: &str, width: f32, slack: f32) -> (Vec<usize>, Vec<usize>) {
    let (tree, leaves) = tree::parse(html).expect("the page is read");
    with_trial_shaper(|shaper| {
        let mut shaped = HashMap::new();
        let natural = |_: &tree::Leaf| Picture::Unknown;
        let page = engine::layout_again(&tree, &leaves, shaper, &natural, width, &mut shaped);
        let (drawn, under) = covered(&page, &leaves, &mut shaped, slack, &tree.anchors);
        let sorted = |set: std::collections::HashSet<usize>| {
            let mut all: Vec<usize> = set.into_iter().collect();
            all.sort_unstable();
            all
        };
        (sorted(drawn), sorted(under))
    })
}

/// The pane has laid the page out at the width it has, which may be one
/// that was never tried. A link the parser marked and the tried widths
/// cleared is looked at again here: if something painted lies over its
/// words on this very page, it is read as a covered link is, and the
/// first that then shows one site and leads to another is given back,
/// for the page to warn of.
fn covered_here(shown: &Shown, page: &engine::Page) -> Option<(String, String)> {
    let anchors = &shown.doc.tree.anchors;
    if !anchors.iter().any(|anchor| anchor.pulled && !anchor.overlapped) {
        return None;
    }
    let mut kept = shown.shaped.borrow_mut();
    let (_, under) = covered(page, &shown.doc.leaves, &mut kept.1, HERE, anchors);
    anchors
        .iter()
        .enumerate()
        .filter(|(at, anchor)| anchor.pulled && !anchor.overlapped && under.contains(at))
        .find_map(|(_, anchor)| {
            let mut read = anchor.clone();
            read.overlapped = true;
            super::shown_mismatch_in(std::slice::from_ref(&read), None)
        })
        .map(|found| (crate::bidi::safe_address(&found.shown), crate::bidi::safe_address(&found.target)))
}

/// How near a link something painted has to be on the page the pane
/// shows to count as lying over it: the page is this one, and only what
/// a letter's own room could hide is allowed for.
const HERE: f32 = 2.;

/// Declared as one pixel or less each way. Such a picture is given no
/// place on the page, come or not.
fn pixel(style: &Style) -> bool {
    let (w, h) = style.declared();
    !style.is_backdrop && (w > 0. || h > 0.) && w <= 1. && h <= 1.
}

/// Declared as one pixel or less both ways, so that nothing of its room
/// follows from the picture itself. A picture that says one way only is
/// not taken for this where a link is judged: what it does not say is
/// not known.
fn speck(style: &Style) -> bool {
    let (w, h) = style.declared();
    !style.is_backdrop && w > 0. && h > 0. && w <= 1. && h <= 1.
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
const SCALED_CACHE_MAX_ITEMS: usize = 32;
const SCALED_CACHE_MAX_BYTES: usize = 32 * 1024 * 1024;

#[derive(Default)]
struct ScaledCache {
    entries: VecDeque<([u8; 32], u32, u32, super::Pixels)>,
    bytes: usize,
}

impl ScaledCache {
    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    fn get_or_resample(&mut self, image: &CachedImage, pw: u32, ph: u32) -> super::Pixels {
        let sw = image.pixels.width();
        let sh = image.pixels.height();
        if sw == 0 || sh == 0 {
            return image.pixels.clone();
        }
        let tw = pw.clamp(1, sw.min(super::MAX_DECODE_DIM));
        let th = ph.clamp(1, sh.min(super::MAX_DECODE_DIM));
        if tw == sw && th == sh {
            return image.pixels.clone();
        }
        if let Some((_, _, _, hit)) = self
            .entries
            .iter()
            .find(|(d, w, h, _)| *d == image.digest && *w == tw && *h == th)
        {
            return hit.clone();
        }
        let resampled = super::resample_pixels(&image.pixels, tw, th);
        let cost = resampled.as_bytes().len();
        if cost <= SCALED_CACHE_MAX_BYTES {
            while self.entries.len() >= SCALED_CACHE_MAX_ITEMS
                || self.bytes.saturating_add(cost) > SCALED_CACHE_MAX_BYTES
            {
                let Some((_, _, _, evicted)) = self.entries.pop_front() else {
                    break;
                };
                self.bytes = self.bytes.saturating_sub(evicted.as_bytes().len());
            }
            self.bytes = self.bytes.saturating_add(cost);
            self.entries
                .push_back((image.digest, tw, th, resampled.clone()));
        }
        resampled
    }
}

struct Screen {
    next: i32,
    shown: VecDeque<(i32, Rc<Shown>)>,
    shaper: Option<(f32, text::Shaper)>,
    /// Width of the reading pane and the window's scale, as last reported.
    width: f32,
    scale: f32,
    /// Reading-pane zoom factor (0.7..=2.0, default 1.0).
    zoom: f32,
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
    /// The words of the search shown, marked in the message.
    sought: Vec<String>,
    /// The last press of the button, whatever was under it.
    down: Option<Down>,
    /// The message the pointer last worked in. Zero: none.
    active: i32,
    /// The link the menu was opened on.
    menu_link: String,
    /// The full-resolution picture the menu was opened on (plus its label), if any.
    menu_picture: Option<(CachedImage, String)>,
    /// Full-resolution pictures for unstructured `BodyBlock` rows (`doc == 0`), indexed by row.
    unstructured_pictures: Vec<Option<(CachedImage, String)>>,
    /// Aggregate-byte-bounded cache of downsampled RGBA buffers keyed by `(digest, target_w, target_h)`.
    scaled: ScaledCache,
    /// The link the keyboard is on.
    ring: Option<Ring>,
    /// How tall the reading pane is.
    view: f32,
    /// Pictures of the message being shown are expected, not blocked.
    expect: bool,
    /// How many times a message was laid out.
    layouts: usize,
}

/// The link the keyboard is on: the message, which of its stops it is on
/// the page as laid out now, and what of the message it is. A page laid
/// out again, or a new copy of the message, has the same link where the
/// same part of the message is, even when other links lead to the same
/// address and even when stops came or went before it.
#[derive(Clone)]
struct Ring {
    doc: i32,
    at: usize,
    source: (usize, usize),
    link: String,
}

/// Where the keyboard's link is among the stops of a page.
fn again(map: &select::Map, ring: &Ring) -> Option<usize> {
    let same = |stop: &select::Stop| stop.source == ring.source && stop.link == ring.link;
    if map.stops().get(ring.at).is_some_and(same) {
        return Some(ring.at);
    }
    map.stops().iter().position(same)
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
        zoom: 1.,
        offset: 0.,
        pace: Pace::default(),
        waiting: None,
        map: None,
        laid: None,
        chosen: None,
        sought: Vec::new(),
        down: None,
        active: 0,
        menu_link: String::new(),
        menu_picture: None,
        unstructured_pictures: Vec::new(),
        scaled: ScaledCache::default(),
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
        let (width, scale) = SCREEN.with(|screen| {
            let s = screen.borrow();
            (s.width.max(240.), if s.scale > 0. { s.scale } else { 1. })
        });
        return blocks
            .into_iter()
            .map(|b| b.display_scaled(width, scale))
            .collect();
    };
    SCREEN.with(|screen| screen.borrow_mut().unstructured_pictures.clear());
    let rtl = blocks.iter().find(|b| !b.text.is_empty()).is_some_and(|b| b.rtl);
    // A narrow page has leaves of its own. Its pictures are those of the
    // wide page: the same address, counted in the order they come. One
    // that only the narrow page has was never fetched and takes no room.
    let mut fetched: HashMap<&str, Vec<(Option<CachedImage>, bool)>> = HashMap::new();
    if !doc.narrow.is_empty() {
        for b in blocks.iter().filter(|b| !b.src.is_empty()) {
            fetched.entry(b.src.as_str()).or_default().push((b.pixels.clone(), b.failed));
        }
    }
    let narrow_seen: Vec<HashMap<usize, Seen>> = doc
        .narrow
        .iter()
        .map(|(_, page)| {
            let mut met: HashMap<&str, usize> = HashMap::new();
            let mut seen = HashMap::new();
            for leaf in page.leaves.iter().filter(|leaf| !leaf.src.is_empty()) {
                let nth = met.entry(leaf.src.as_str()).or_default();
                let found = fetched.get(leaf.src.as_str()).and_then(|all| all.get(*nth).or(all.first()));
                *nth += 1;
                if let Some((pixels, failed)) = found {
                    seen.insert(leaf.style.leaf, Seen { pixels: pixels.clone(), failed: *failed });
                }
            }
            seen
        })
        .collect();
    drop(fetched);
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
            for (_, page) in &shown.narrow {
                *page.shaped.borrow_mut() = (0., HashMap::new());
            }
        }
        let names = names(&doc.tree.anchors);
        let room = std::cell::Cell::new(screen.expect);
        let narrow = doc
            .narrow
            .iter()
            .zip(narrow_seen)
            .map(|((width, page), seen)| {
                (
                    *width,
                    Rc::new(Shown {
                        doc: page.clone(),
                        seen,
                        names: self::names(&page.tree.anchors),
                        stood: RefCell::new(HashMap::new()),
                        room: std::cell::Cell::new(screen.expect),
                        told: RefCell::new(HashMap::new()),
                        shaped: RefCell::new((0., HashMap::new())),
                        narrow: Vec::new(),
                    }),
                )
            })
            .collect();
        screen.shown.push_back((
            id,
            Rc::new(Shown {
                doc,
                seen,
                names,
                stood: RefCell::new(HashMap::new()),
                room,
                told: RefCell::new(HashMap::new()),
                shaped: RefCell::new((0., HashMap::new())),
                narrow,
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

/// Record full-resolution pictures for displayed unstructured (`doc == 0`) body rows.
/// Called only when installing a displayed picture model so text-only refreshes never erase
/// Copy/Save Image targets for pictures that remain on screen.
pub(crate) fn install_unstructured_pictures(blocks: &[Block]) {
    let has_doc = blocks.iter().any(|b| b.doc.is_some());
    SCREEN.with(|screen| {
        let mut s = screen.borrow_mut();
        if has_doc {
            s.unstructured_pictures.clear();
        } else {
            s.unstructured_pictures = blocks
                .iter()
                .map(|b| b.pixels.as_ref().map(|img| (img.clone(), b.label.clone())))
                .collect();
        }
    });
}

/// Clear stashed unstructured pictures when pictures are hidden in favor of text-only blocks.
pub(crate) fn clear_unstructured_pictures() {
    SCREEN.with(|screen| screen.borrow_mut().unstructured_pictures.clear());
}

#[cfg(test)]
pub(crate) fn test_install_unstructured_png(ui: &crate::Desktop, width: u32, height: u32) {
    let img = image::RgbaImage::from_pixel(width, height, image::Rgba([0x33, 0x66, 0x99, 0xff]));
    let mut png = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let cached = CachedImage::new(png.get_ref()).expect("valid test png");
    let mut block = Block::plain_with_rtl(String::new(), false);
    block.src = "cid:test-unstructured".into();
    block.label = "Test".into();
    block.pixels = Some(cached);
    install_unstructured_pictures(&[block.clone()]);
    ui.set_body_blocks(ModelRc::from(Rc::new(VecModel::from(rows(vec![block])))));
}

#[cfg(test)]
pub(crate) fn test_stash_unstructured_png_only(width: u32, height: u32) {
    let img = image::RgbaImage::from_pixel(width, height, image::Rgba([0x33, 0x66, 0x99, 0xff]));
    let mut png = std::io::Cursor::new(Vec::new());
    img.write_to(&mut png, image::ImageFormat::Png).unwrap();
    let cached = CachedImage::new(png.get_ref()).expect("valid test png");
    let mut block = Block::plain_with_rtl(String::new(), false);
    block.src = "cid:test-unstructured".into();
    block.label = "Test".into();
    block.pixels = Some(cached);
    install_unstructured_pictures(&[block]);
}

#[cfg(test)]
pub(crate) fn test_unstructured_picture_count() -> usize {
    SCREEN.with(|screen| screen.borrow().unstructured_pictures.len())
}

/// Sets the reading-pane zoom factor (`70..=200` percent) and re-lays out
/// any shown structured HTML message so text reflows and scales smoothly.
pub(crate) fn set_zoom(ui: &crate::Desktop, percent: i32) {
    let zoom = (percent.clamp(70, 200) as f32) / 100.0;
    let changed = SCREEN.with(|screen| {
        let mut s = screen.borrow_mut();
        if (s.zoom - zoom).abs() < 0.001 {
            return false;
        }
        s.zoom = zoom;
        s.map = None;
        s.laid = None;
        s.chosen = None;
        s.down = None;
        true
    });
    if !changed {
        return;
    }
    for rows in [ui.get_body_blocks(), ui.get_preview_blocks()] {
        for index in 0..rows.row_count() {
            if let Some(mut row) = rows.row_data(index).filter(|row| row.doc > 0) {
                row.page = page(row.doc);
                rows.set_row_data(index, row);
            }
        }
    }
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
            // The pane crossed a width the message keeps other rules for:
            // it is another page now, and what was selected was selected
            // in the one that is gone.
            let was = screen.width;
            if screen.shown.iter().any(|(_, shown)| narrowed(&shown.narrow, was) != narrowed(&shown.narrow, width)) {
                screen.chosen = None;
                screen.down = None;
                screen.map = None;
            }
            screen.width = width;
            screen.scale = scale;
        }
        changed && width >= 1.
    });
    if !changed {
        return false;
    }
    let seen = in_view(ui);
    // What the reader is reading in the open message, before it is laid out again.
    let body = ui.get_body_blocks();
    let before: Vec<crate::BodyBlock> = body.iter().filter(|row| row.doc > 0).take(1).collect();
    for rows in [ui.get_body_blocks(), ui.get_preview_blocks()] {
        for index in 0..rows.row_count() {
            if let Some(mut row) = rows.row_data(index).filter(|row| row.doc > 0) {
                row.page = page(row.doc);
                rows.set_row_data(index, row);
            }
        }
    }
    // Re-resample displayed unstructured (`doc == 0`) image rows from retained full-resolution
    // originals whenever pane width or device scale changes so widening restores crisp detail.
    let (pane_w, pane_scale) = SCREEN.with(|screen| {
        let s = screen.borrow();
        (s.width.max(240.), if s.scale > 0. { s.scale } else { 1. })
    });
    let max_w = (pane_w * pane_scale).round().max(1.) as u32;
    let body_rows = ui.get_body_blocks();
    for index in 0..body_rows.row_count() {
        let Some(mut row) = body_rows
            .row_data(index)
            .filter(|row| row.doc == 0 && row.picture.size().width > 0)
        else {
            continue;
        };
        let resampled = SCREEN.with(|screen| {
            let mut s = screen.borrow_mut();
            let image = s
                .unstructured_pictures
                .get(index)
                .and_then(|entry| entry.as_ref())
                .map(|(img, _)| img.clone())?;
            let (sw, sh) = (image.pixels.width(), image.pixels.height());
            if sw == 0 || sh == 0 {
                return None;
            }
            let (tw, th) = if sw > max_w {
                let h = ((sh as f64) * (max_w as f64) / (sw as f64))
                    .round()
                    .max(1.0) as u32;
                (max_w, h)
            } else {
                (sw, sh)
            };
            Some(s.scaled.get_or_resample(&image, tw, th))
        });
        if let Some(pixels) = resampled {
            row.picture = slint::Image::from_rgba8(pixels);
            body_rows.set_row_data(index, row);
        }
    }
    // A pane of another width breaks the lines elsewhere, or shows the
    // whole page smaller: what was at the top of the pane is found again,
    // and the pane scrolls by as far as it moved, in this same update.
    let after: Vec<crate::BodyBlock> = body.iter().filter(|row| row.doc > 0).take(1).collect();
    if let (Some(old), Some(new)) = (before.first(), after.first()) {
        shift(ui, drift(old, new));
    }
    mark(ui);
    sought(ui);
    // The link the keyboard is on has moved with its line. It was in view
    // and stays in view.
    if let (Some(rect), true) = (ring(ui, false), seen) {
        reveal(ui, rect);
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
    let (Some(old), Some(new)) = (old.iter().find(|row| row.doc > 0), new.iter().find(|row| row.doc > 0)) else {
        return 0.;
    };
    drift(&old, new)
}

/// The same for one page and the page that takes its place. The place
/// kept is the point of the run that is at the top of the pane: a run
/// half out of view stays half out of view, whatever its new height.
fn drift(old: &crate::BodyBlock, new: &crate::BodyBlock) -> f32 {
    let offset = SCREEN.with(|screen| screen.borrow().offset);
    if offset <= 0. {
        return 0.;
    }
    let runs = |row: &crate::BodyBlock| -> Vec<crate::MailItem> {
        row.page.items.iter().filter(|i| (i.kind == 1 || i.kind == 2) && !i.label.is_empty()).collect()
    };
    let (before, after) = (runs(old), runs(new));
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
    let was = &before[place];
    // How far into the run the top of the pane is, as a share of its height.
    let into = if was.h > 0. { ((offset - was.y) / was.h).clamp(0., 1.) } else { 0. };
    let moved = (now.y + into * now.h) - (was.y + into * was.h);
    if moved.abs() < 0.5 {
        0.
    } else {
        moved
    }
}

/// Connect the reading pane's width to the layout.
pub(crate) fn wire(ui: &crate::Desktop) {
    use slint::ComponentHandle;
    assist::wire(ui);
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
            // The window scrolls the pane by as much as what stands above
            // the message changes, whatever that is: the room given back
            // here, or a bar that comes or goes later.
            ui.set_picture_room(false);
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
        let (host, tip) = tip(link);
        crate::MailUnder {
            link: link.into(),
            host: host.into(),
            tip: tip.into(),
            text: map.text_at(x / fit, y / fit),
        }
    });
    let weak = ui.as_weak();
    ui.on_mail_context(move |doc, x, y| {
        let mut items: Vec<slint::SharedString> = Vec::new();
        if let (Some(ui), Some((map, fit))) = (weak.upgrade(), mapped(doc)) {
            // Without a place the menu is for the link the keyboard is on.
            let (link, picture) = if x < 0. {
                let l = SCREEN
                    .with(|screen| screen.borrow().ring.clone())
                    .filter(|ring| ring.doc == doc)
                    .and_then(|ring| map.stops().get(ring.at))
                    .map_or(String::new(), |stop| stop.link.clone());
                (l, None)
            } else {
                unring(&ui);
                (
                    map.link_at(x / fit, y / fit).to_owned(),
                    picture_at(doc, x, y),
                )
            };
            if ui.get_mail_chosen() {
                items.push("Copy".into());
            }
            if picture.is_some() {
                items.push("Copy image".into());
                items.push("Save image as...".into());
            }
            if !link.is_empty() {
                items.push("Copy link address".into());
            }
            items.push("Select all message text".into());
            items.push("Copy message text".into());
            if !link.is_empty() && !ui.get_junk_message() {
                items.push("Open link".into());
            }
            items.push("Reading tools".into());
            if ui.get_mail_chosen() {
                items.extend(
                    [
                        "Translate selection",
                        "Print selection",
                        "Search selected text",
                    ]
                    .map(slint::SharedString::from),
                );
            }
            SCREEN.with(|screen| {
                let mut screen = screen.borrow_mut();
                screen.active = doc;
                screen.menu_link = link;
                screen.menu_picture = picture;
            });
            ui.set_mail_active(true);
        }
        ModelRc::from(Rc::new(VecModel::from(items)))
    });
    let weak = ui.as_weak();
    ui.on_mail_image_context(move |row_idx| {
        let mut items: Vec<slint::SharedString> = Vec::new();
        if let Some(ui) = weak.upgrade() {
            unring(&ui);
            let picture = usize::try_from(row_idx).ok().and_then(|idx| {
                SCREEN.with(|screen| {
                    screen
                        .borrow()
                        .unstructured_pictures
                        .get(idx)
                        .and_then(|entry| entry.clone())
                })
            });
            if picture.is_some() {
                items.push("Copy image".into());
                items.push("Save image as...".into());
            }
            SCREEN.with(|screen| {
                let mut screen = screen.borrow_mut();
                screen.menu_link.clear();
                screen.menu_picture = picture;
            });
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
    // The link the keyboard is on is brought into the pane, as before its
    // menu opens under it.
    let weak = ui.as_weak();
    ui.on_mail_reveal(move || {
        if let Some(ui) = weak.upgrade() {
            if let Some(rect) = ring(&ui, false) {
                reveal(&ui, rect);
            }
        }
    });
    let weak = ui.as_weak();
    ui.on_mail_viewed(move |view| {
        // A taller pane shows more of what is selected.
        let selecting = SCREEN.with(|screen| {
            let mut screen = screen.borrow_mut();
            screen.view = view;
            screen.chosen.as_ref().is_some_and(|c| c.anchor != c.focus)
        });
        if let (true, Some(ui)) = (selecting, weak.upgrade()) {
            mark(&ui);
        }
    });
}

/// How much is shown for a link, in letters of ordinary width. A wide
/// letter, as in Chinese or a full-width form, counts as two.
const TIP: usize = 66;
/// How much of that a host may take. A longer one loses its start.
const TIP_HOST: usize = 36;
/// The least that is shown of the address after a long host.
const TIP_LEAST: usize = 26;
/// How wide the host may be in the tip, in pixels as estimated by `heavy`.
/// The tip gives the host up to 432, so an estimate that is a third too
/// low still leaves the host whole.
const TIP_HOST_PX: f32 = 300.;

/// About how wide a letter of a host is in the tip, in pixels. A host of
/// heavy letters is as long in letters as another and much wider.
fn heavy(c: char) -> f32 {
    match c {
        'm' | 'w' | 'M' | 'W' | '@' | '%' => 11.,
        'i' | 'j' | 'l' | 't' | 'f' | 'r' | '.' | ':' | '-' | '[' | ']' => 5.,
        c if wide(c) == 2 => 13.,
        _ => 7.5,
    }
}

fn wide(c: char) -> usize {
    let wide = matches!(c as u32,
        0x1100..=0x115f | 0x2600..=0x27bf | 0x2e80..=0xa4cf | 0xa960..=0xa97f | 0xac00..=0xd7a3
        | 0xd7b0..=0xd7ff | 0xf900..=0xfaff | 0xfe30..=0xfe4f | 0xff00..=0xff60 | 0xffe0..=0xffe6
        | 0x1f300..=0x1faff | 0x20000..=0x3fffd);
    if wide {
        2
    } else {
        1
    }
}

fn units(text: &str) -> usize {
    text.chars().map(wide).sum()
}

/// The host an address leads to, as a browser resolves it: mapped and in
/// ASCII, so letters that only look like others are seen for what they
/// are. An IPv6 address is whole, in its brackets. For `mailto:` it is the
/// mail domain. Empty when the address has none.
fn host(link: &str) -> String {
    let Ok(url) = url::Url::parse(link) else {
        return String::new();
    };
    if let Some(host) = url.host_str() {
        return host.to_owned();
    }
    if url.scheme() != "mailto" {
        return String::new();
    }
    let domain = url.path().rsplit('@').next().unwrap_or("").split(',').next().unwrap_or("").trim();
    url::Url::parse(&format!("https://{domain}/")).ok().and_then(|u| u.host_str().map(str::to_owned)).unwrap_or_default()
}

/// The start and the end of a text that is too long, with the middle left out.
fn middle(text: &str, room: usize) -> String {
    if units(text) <= room {
        return text.to_owned();
    }
    let (head, tail) = (room * 3 / 5, room - room * 3 / 5 - 1);
    let mut out = String::new();
    let mut used = 0;
    for c in text.chars() {
        if used + wide(c) > head {
            break;
        }
        used += wide(c);
        out.push(c);
    }
    out.push('\u{2026}');
    let mut end: Vec<char> = Vec::new();
    let mut used = 0;
    for c in text.chars().rev() {
        if used + wide(c) > tail {
            break;
        }
        used += wide(c);
        end.push(c);
    }
    out.extend(end.into_iter().rev());
    out
}

/// What is shown for a link, under the pointer or the keyboard's ring: the
/// host it really leads to, and its address. The host comes first and is
/// shown on its own, so nothing written in the address can push it out of
/// sight or turn it around. A host too long loses its start, never its
/// end, which says whose it is. The address loses its middle.
pub(crate) fn tip(link: &str) -> (String, String) {
    let link = crate::bidi::strip_bidi_controls(link);
    if link.is_empty() {
        return Default::default();
    }
    let mut host = host(&link);
    // The tip never cuts the host at its end. So the host is cut here, at
    // its start, to what the tip has room for: by its letters, and by how
    // wide they are. An IPv6 address has no part that can be left out.
    let long = units(&host) > TIP_HOST || host.chars().map(heavy).sum::<f32>() > TIP_HOST_PX;
    if long && !host.starts_with('[') {
        let mut end: Vec<char> = Vec::new();
        let (mut used, mut width) = (1, heavy('m'));
        for c in host.chars().rev() {
            if used + wide(c) > TIP_HOST || width + heavy(c) > TIP_HOST_PX {
                break;
            }
            used += wide(c);
            width += heavy(c);
            end.push(c);
        }
        host = std::iter::once('\u{2026}').chain(end.into_iter().rev()).collect();
    }
    let room = TIP.saturating_sub(units(&host)).max(TIP_LEAST);
    let address = middle(&link, room);
    (host, address)
}

/// The place of every character of a shown message at the pane's width,
/// and how much the page was shrunk to fit. Made when the pointer first
/// needs it, from the page that was laid out to be painted, and kept for
/// one message.
fn mapped(doc: i32) -> Option<(Rc<select::Map>, f32)> {
    SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        let zoom = if screen.zoom > 0. { screen.zoom } else { 1. };
        let (width, scale) = (screen.width.max(240.), if screen.scale > 0. { screen.scale } else { 1. });
        let layout_w = (width / zoom).max(240.);
        if let Some((_, _, _, fit, map)) = screen.map.as_ref().filter(|m| (m.0, m.1, m.2) == (doc, layout_w, scale)) {
            return Some((map.clone(), *fit));
        }
        let pane = layout_w;
        let shown = screen.shown.iter().find(|(k, _)| *k == doc).map(|(_, s)| Shown::at(s, pane))?;
        let kept = screen.laid.as_ref().filter(|l| (l.0, l.1, l.2) == (doc, layout_w, scale)).map(|l| (l.3.clone(), l.4));
        let (page, fit) = match kept {
            Some(kept) => kept,
            None => {
                let page = engine_page(&mut screen, &shown, layout_w, scale);
                let fit = fit(&page, layout_w) * zoom;
                (Rc::new(page), fit)
            }
        };
        // The kept page may be older than the shaped text: break the lines
        // of every run at its own width again, which costs no shaping.
        let map = Rc::new(select::Map::new(&page, &shown.doc.leaves, &mut shown.shaped.borrow_mut().1));
        screen.map = Some((doc, layout_w, scale, fit, map.clone()));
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

/// Mark these words of a search in the message; none takes the marks away.
pub(crate) fn seek(ui: &crate::Desktop, words: &[String]) {
    let changed = SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        let changed = screen.sought != words;
        if changed {
            screen.sought = words.to_vec();
        }
        changed
    });
    if changed {
        sought(ui);
    }
}

fn sought(ui: &crate::Desktop) {
    let words = SCREEN.with(|screen| screen.borrow().sought.clone());
    let doc = if words.is_empty() { None } else { ui.get_body_blocks().iter().map(|row| row.doc).find(|doc| *doc > 0) };
    let marks: Vec<crate::MailMark> = doc
        .and_then(mapped)
        .map(|(map, fit)| {
            map.found(&words)
                .into_iter()
                .map(|m| crate::MailMark { x: m[0] * fit, y: m[1] * fit, w: m[2] * fit, h: m[3] * fit })
                .collect()
        })
        .unwrap_or_default();
    if marks.is_empty() && ui.get_mail_found().row_count() == 0 {
        return;
    }
    ui.set_mail_found_doc(doc.unwrap_or(0));
    ui.set_mail_found(ModelRc::from(Rc::new(VecModel::from(marks))));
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
        // The ring's tip is taken away while the ring still says which
        // tip is its own: one the pointer put up since is left alone.
        ui.invoke_mail_ring_hide();
        ui.set_mail_ring_doc(0);
        ui.set_mail_ring_link("".into());
        ui.set_mail_ring_host("".into());
        ui.set_mail_ring_tip("".into());
    }
}

/// Put the keyboard's ring around its link where the link is now, and say
/// beside it where the link leads, as is said under the pointer.
///
/// `taken`: the keyboard was just moved to the link, and its tip takes the
/// place of any other. Otherwise the page was only laid out again, and a
/// tip the pointer is showing stays.
fn ring(ui: &crate::Desktop, taken: bool) -> Option<[f32; 4]> {
    let ringed = SCREEN.with(|screen| screen.borrow().ring.clone())?;
    let doc = ringed.doc;
    // The page may have been laid out again: the link is found on it by
    // what it is in the message, not by where it was among the stops.
    let found = mapped(doc).and_then(|(map, fit)| {
        let at = again(&map, &ringed)?;
        let stop = &map.stops()[at];
        Some((at, stop.link.clone(), stop.rect.map(|n| n * fit)))
    });
    let Some((at, link, rect)) = found else {
        unring(ui);
        return None;
    };
    if at != ringed.at {
        SCREEN.with(|screen| {
            if let Some(ring) = screen.borrow_mut().ring.as_mut() {
                ring.at = at;
            }
        });
    }
    let (host, address) = tip(&link);
    ui.set_mail_ring(crate::MailMark {
        x: rect[0],
        y: rect[1],
        w: rect[2],
        h: rect[3],
    });
    ui.set_mail_ring_link(link.as_str().into());
    ui.set_mail_ring_host(host.into());
    ui.set_mail_ring_tip(address.into());
    ui.set_mail_ring_doc(doc);
    ui.invoke_mail_ring_show(taken);
    Some(rect)
}

/// The link the keyboard is on is in the pane, at least in part.
fn in_view(ui: &crate::Desktop) -> bool {
    if ui.get_mail_ring_doc() == 0 {
        return false;
    }
    let (offset, view) = SCREEN.with(|screen| {
        let screen = screen.borrow();
        (screen.offset, screen.view)
    });
    let ring = ui.get_mail_ring();
    view <= 0. || (ring.y + ring.h > offset && ring.y < offset + view)
}

/// Bring the link the keyboard is on into the pane, with a little room
/// around it. The pane may already have been asked to scroll, as when it
/// keeps the reader's place under a picture that arrived: the link is
/// looked for where the pane will be.
fn reveal(ui: &crate::Desktop, rect: [f32; 4]) {
    let (offset, view) = SCREEN.with(|screen| {
        let screen = screen.borrow();
        (screen.offset + ui.get_mail_shift(), screen.view)
    });
    let (top, bottom) = (rect[1], rect[1] + rect[3]);
    let by = if top < offset + 8. {
        top - offset - 24.
    } else if view > 0. && bottom > offset + view - 8. {
        bottom - offset - view + 24.
    } else {
        0.
    };
    shift(ui, by);
}

/// Tab and Shift+Tab move through the links of the open message, and only
/// through them. Tab comes in at the first link and Shift+Tab at the last.
/// True: the keyboard is on a link now. False: there is no link that way,
/// and the key goes on to the rest of the window.
fn step(ui: &crate::Desktop, by: i32) -> bool {
    let (active, ringed) = SCREEN.with(|screen| {
        let screen = screen.borrow();
        (screen.active, screen.ring.clone())
    });
    let doc = match &ringed {
        Some(ring) => ring.doc,
        None if active > 0 => active,
        None => ui.get_body_blocks().iter().find(|row| row.doc > 0).map_or(0, |row| row.doc),
    };
    let Some((map, _)) = mapped(doc) else {
        unring(ui);
        return false;
    };
    let count = map.stops().len() as i32;
    let next = match &ringed {
        Some(ring) => again(&map, ring).unwrap_or(ring.at) as i32 + by,
        None if by < 0 => count - 1,
        None => 0,
    };
    if next < 0 || next >= count {
        unring(ui);
        return false;
    }
    SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        let stop = &map.stops()[next as usize];
        screen.ring = Some(Ring {
            doc,
            at: next as usize,
            source: stop.source,
            link: stop.link.clone(),
        });
        screen.active = doc;
        screen.menu_link = stop.link.clone();
    });
    let Some(rect) = ring(ui, true) else {
        return false;
    };
    ui.set_mail_active(true);
    // The link is brought into view.
    reveal(ui, rect);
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

/// Returns the topmost loaded full-resolution picture under `(x, y)` in `doc`'s display coordinates.
fn picture_at(doc: i32, x: f32, y: f32) -> Option<(CachedImage, String)> {
    // Check whether foreground selectable text lies under `(x, y)` before mutably borrowing `SCREEN`.
    let over_text = mapped(doc).is_some_and(|(map, f)| f > 0. && map.text_at(x / f, y / f));
    SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        let zoom = if screen.zoom > 0. { screen.zoom } else { 1. };
        let width = (screen.width / zoom).max(240.);
        let shown = screen
            .shown
            .iter()
            .find(|(k, _)| *k == doc)
            .map(|(_, s)| Shown::at(s, width))?;
        let scale = if screen.scale > 0. { screen.scale } else { 1. };
        let (page, fit) = match &screen.laid {
            Some((id, w, s, p, f)) if *id == doc && (*w - width).abs() < 0.5 && *s == scale => {
                (Rc::clone(p), *f)
            }
            _ => {
                let p = Rc::new(engine_page(&mut screen, &shown, width, scale));
                let f = fit(&p, width) * zoom;
                screen.laid = Some((doc, width, scale, Rc::clone(&p), f));
                (p, f)
            }
        };
        if fit <= 0. {
            return None;
        }
        let (px, py) = (x / fit, y / fit);
        for item in page.items.iter().rev() {
            if item.w <= 0.
                || item.h <= 0.
                || px < item.x
                || px > item.x + item.w
                || py < item.y
                || py > item.y + item.h
            {
                continue;
            }
            match item.kind {
                Kind::Image if item.leaf > 0 => {
                    if let Some(image) = shown.seen.get(&item.leaf).and_then(|s| s.pixels.as_ref()) {
                        let label = shown
                            .doc
                            .leaves
                            .get(item.leaf - 1)
                            .map(|l| shown.pictured(l))
                            .unwrap_or_default();
                        return Some((image.clone(), label));
                    }
                }
                Kind::Paint => {
                    if !over_text && item.style.backdrop > 0 {
                        if let Some(image) =
                            shown.seen.get(&item.style.backdrop).and_then(|s| s.pixels.as_ref())
                        {
                            let nat = (image.pixels.width() as f32, image.pixels.height() as f32);
                            let [bx, by, bw, bh] =
                                pictured([item.x, item.y, item.w, item.h], &item.style, nat);
                            if bw > 0.
                                && bh > 0.
                                && px >= bx
                                && px <= bx + bw
                                && py >= by
                                && py <= by + bh
                            {
                                let label = shown
                                    .doc
                                    .leaves
                                    .get(item.style.backdrop - 1)
                                    .map(|l| shown.pictured(l))
                                    .unwrap_or_default();
                                return Some((image.clone(), label));
                            }
                        }
                    }
                    // An opaque painted surface (`own_bg`, including gradients which require `own_bg`)
                    // occludes anything beneath it even if this box also had a positioned backdrop
                    // that missed `(px, py)`.
                    if item.style.own_bg.is_some() {
                        return None;
                    }
                }
                _ => {}
            }
        }
        None
    })
}

/// Sanitize an image label into a safe default `.png` filename for "Save image as...",
/// reusing `attachments::safe_name` so Windows reserved device names, bidi overrides, and
/// path separators are neutralized consistently.
fn image_filename(label: &str) -> String {
    let truncated: String = label.trim().chars().take(48).collect();
    let base = crate::attachments::safe_name(&truncated);
    if base.is_empty() || base == "attachment" {
        return "image.png".to_string();
    }
    let with_ext = if base.to_ascii_lowercase().ends_with(".png") {
        base
    } else {
        format!("{base}.png")
    };
    let safe = crate::attachments::safe_name(&with_ext);
    if safe.is_empty() || safe == "attachment" || safe == "png" {
        "image.png".to_string()
    } else {
        safe
    }
}

/// What the menu and the keys do with the message.
fn command(ui: &crate::Desktop, name: &str) {
    use slint::ComponentHandle;
    let copy = |text: String| {
        if !text.is_empty() {
            ui.invoke_copy_text(text.as_str().into(), text.len() as i32);
        }
    };
    let (active, chosen, link, picture) = SCREEN.with(|screen| {
        let screen = screen.borrow();
        (
            screen.active,
            screen.chosen.as_ref().map(|c| (c.doc, c.anchor, c.focus)),
            screen.menu_link.clone(),
            screen.menu_picture.clone(),
        )
    });
    match name {
        "Copy" => {
            if let Some((doc, a, b)) = chosen {
                if let Some((map, _)) = mapped(doc) {
                    copy(map.text(a, b));
                }
            }
        }
        "Copy image" => {
            if let Some((image, _)) = picture {
                #[cfg(windows)]
                let res = {
                    use raw_window_handle::{HasWindowHandle, RawWindowHandle};
                    let binding = ui.window().window_handle();
                    let owner = match binding.window_handle().map(|h| h.as_raw()) {
                        Ok(RawWindowHandle::Win32(handle)) => handle.hwnd.get() as _,
                        _ => std::ptr::null_mut(),
                    };
                    super::clipboard::write_rgba(
                        owner,
                        image.pixels.width(),
                        image.pixels.height(),
                        image.pixels.as_bytes(),
                    )
                };
                #[cfg(not(windows))]
                let res = super::clipboard::write_rgba(
                    image.pixels.width(),
                    image.pixels.height(),
                    image.pixels.as_bytes(),
                );
                match res {
                    Ok(()) => ui.set_status(crate::i18n::tr("Image copied").into()),
                    Err(_) => ui.set_status(crate::i18n::tr("Could not copy image.").into()),
                }
            }
        }
        "Save image as..." => {
            if let Some((image, label)) = picture {
                let png = match image.encode_png() {
                    Ok(bytes) => bytes,
                    Err(_) => {
                        ui.set_status(crate::i18n::tr("Could not save image.").into());
                        return;
                    }
                };
                let filename = image_filename(&label);
                let dialog = rfd::AsyncFileDialog::new()
                    .set_title(crate::i18n::tr("Save image"))
                    .set_file_name(&filename)
                    .add_filter("PNG", &["png"])
                    .set_parent(&ui.window().window_handle())
                    .save_file();
                let weak = ui.as_weak();
                let saving = crate::leaving::FileSave::begin();
                std::thread::spawn(move || {
                    let mut saving = saving;
                    let Some(file) = crate::attachments::block_on(dialog) else {
                        return;
                    };
                    saving.chosen();
                    let ok = crate::attachments::write(file.path(), &png).is_ok();
                    if !ok {
                        saving.failed();
                    }
                    let _ = weak.upgrade_in_event_loop(move |ui| {
                        ui.set_status(
                            crate::i18n::tr(if ok {
                                "Image saved"
                            } else {
                                "Could not save image."
                            })
                            .into(),
                        );
                    });
                });
            }
        }
        "Open link" if !ui.get_junk_message() => assist::open_link(ui, &link),
        "Reading tools" | "Translate selection" | "Print selection" | "Search selected text" => {
            let selected = chosen
                .and_then(|(doc, a, b)| Some(mapped(doc)?.0.text(a, b)))
                .unwrap_or_default();
            assist::open(ui, name, &selected);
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
    assist::close(ui);
    forget_inner(ui, false);
}

fn forget_inner(ui: &crate::Desktop, keep_unstructured: bool) {
    SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        screen.offset = 0.;
        screen.map = None;
        screen.laid = None;
        screen.chosen = None;
        screen.down = None;
        screen.active = 0;
        screen.menu_link.clear();
        screen.menu_picture = None;
        if !keep_unstructured {
            screen.unstructured_pictures.clear();
        }
        screen.scaled.clear();
        screen.expect = true;
    });
    unring(ui);
    ui.set_mail_toured(false);
    ui.set_mail_shift(0.);
    ui.set_mail_active(false);
    mark(ui);
}

/// The open message was laid out again as a new copy, as when its pictures
/// arrive. What was selected in the old copy is selected in the new one:
/// the places are in the text of the message, so they are on the same words.
pub(crate) fn carry(ui: &crate::Desktop, new: &[crate::BodyBlock]) {
    let Some(now) = new.iter().find(|row| row.doc > 0).map(|row| row.doc) else {
        return forget_inner(ui, true);
    };
    // The keyboard stays on its link: the same part of the message in the
    // new copy. Two links may lead to the same address, and a picture
    // that arrived may have become a stop between them, so the link is
    // not found by counting. Only a link that has no part of its own to
    // go by, a box around other things, is counted among its like.
    let ringed = SCREEN.with(|screen| screen.borrow().ring.clone());
    let seen = in_view(ui);
    let kept = ringed.and_then(|ring| {
        let nth = mapped(ring.doc)
            .and_then(|(old, _)| Some(old.stops().get(..ring.at)?.iter().filter(|stop| stop.link == ring.link).count()));
        let (new, _) = mapped(now)?;
        let same = |stop: &select::Stop| stop.source == ring.source && stop.link == ring.link;
        let at = match new.stops().iter().position(same) {
            Some(at) => at,
            None => new.stops().iter().enumerate().filter(|(_, stop)| stop.link == ring.link).nth(nth?)?.0,
        };
        Some(Ring {
            doc: now,
            at,
            source: new.stops()[at].source,
            link: ring.link,
        })
    });
    let keeping = kept.is_some();
    SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        if screen.active > 0 {
            screen.active = now;
        }
        if let Some(c) = screen.chosen.as_mut() {
            c.doc = now;
        }
        screen.down = None;
        if keeping {
            screen.ring = kept;
        }
    });
    mark(ui);
    sought(ui);
    if !keeping {
        unring(ui);
    } else if let (Some(rect), true) = (ring(ui, false), seen) {
        // A link that was in view is in view in the new copy, wherever
        // what arrived above it has pushed it.
        reveal(ui, rect);
    }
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
    let mut seen = None;
    for index in 0..rows.row_count() {
        let Some(mut row) = rows.row_data(index).filter(|row| row.doc > 0) else {
            continue;
        };
        seen.get_or_insert_with(|| in_view(ui));
        let changed = SCREEN.with(|screen| {
            let screen = screen.borrow();
            screen.shown.iter().find(|(k, _)| *k == row.doc).is_some_and(|(_, shown)| {
                // Only a remote picture is blocked, and only one whose room
                // depends on it: a likely room, a size learned earlier, or
                // the words that stand in for a linked picture while it is
                // blocked.
                let roomy = shown.doc.leaves.iter().any(|leaf| {
                    !leaf.src.is_empty()
                        && remote(&leaf.src)
                        && !leaf.style.is_backdrop
                        && (provisional(&leaf.style).is_some() || known(&leaf.src).is_some() || !leaf.link.is_empty())
                });
                for (_, page) in &shown.narrow {
                    page.room.set(keep);
                }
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
    sought(ui);
    if let (Some(rect), Some(true)) = (ring(ui, false), seen) {
        reveal(ui, rect);
    }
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

/// The links inside a run of rich text, with places counted from the run.
/// The lines are broken for it once for each width, not on every paint.
fn told(shown: &Shown, item: &Item, leaf: &tree::Leaf) -> Rc<Vec<select::Stop>> {
    let key = (item.leaf, item.w.to_bits(), item.nowrap, item.align);
    if let Some(known) = shown.told.borrow().get(&key) {
        return known.clone();
    }
    let mut made = Vec::new();
    if let Some(shaped) = shown.shaped.borrow_mut().1.get_mut(&item.leaf) {
        made = select::Map::inside(item, leaf, shaped);
        for stop in &mut made {
            stop.rect[0] -= item.x;
            stop.rect[1] -= item.y;
        }
    }
    let made = Rc::new(made);
    let mut told = shown.told.borrow_mut();
    // A pane being dragged asks for many widths.
    if told.len() >= 512 {
        told.clear();
    }
    told.insert(key, made.clone());
    made
}

/// A surface of the page: a box that paints a colour of its own.
struct Surface {
    /// Its place among the items, which is the order painted.
    at: usize,
    rect: [f32; 4],
    /// The author's colour, and what the dark theme paints for it.
    own: u32,
    dark: u32,
    /// A sweep of colours over it: its ends as written and as painted.
    sweep: Option<[u32; 4]>,
}

/// How many surfaces are looked through for what is behind the items of
/// one page. A page of very many boxes inside each other is painted
/// without knowing the rest: against what the style says of them.
const LOOKS: usize = 2_000_000;

/// The part of a box that the picture behind it paints: all of it when
/// the picture covers or is stretched over the box or is laid side by
/// side both ways, and otherwise where it stands at its size.
fn pictured(rect: [f32; 4], s: &tree::Style, picture: (f32, f32)) -> [f32; 4] {
    let [x, y, w, h] = rect;
    let (pw, ph) = picture;
    if s.fit == 1 || s.fit == 3 || pw <= 0. || ph <= 0. {
        return rect;
    }
    let (pw, ph) = if s.fit == 2 {
        let ratio = (w / pw).min(h / ph);
        (pw * ratio, ph * ratio)
    } else {
        (pw, ph)
    };
    let across = s.fit == 0 && matches!(s.repeat, 0 | 1);
    let down = s.fit == 0 && matches!(s.repeat, 0 | 2);
    let (left, wide) = if across { (x, w) } else { (x + (w - pw) * s.spot[0] + s.nudge[0], pw) };
    let (top, high) = if down { (y, h) } else { (y + (h - ph) * s.spot[1] + s.nudge[1], ph) };
    [left, top, wide, high]
}

/// The part of a picture behind a box that is painted under `words`, in
/// the picture's own pixels. Only where the picture is painted once, at
/// its size, whole inside the box or stretched over it: each place of it
/// is then at one place of the box. Of a picture laid side by side, or
/// cut to cover the box, it is not said here.
fn part_under(rect: [f32; 4], s: &tree::Style, picture: (f32, f32), words: [f32; 4]) -> Option<[f32; 4]> {
    let (pw, ph) = picture;
    let once = s.fit == 2 || s.fit == 3 || s.fit == 0 && s.repeat == 3;
    if !once || pw <= 0. || ph <= 0. {
        return None;
    }
    let [x, y, w, h] = pictured(rect, s, picture);
    if w <= 0. || h <= 0. {
        return None;
    }
    Some([(words[0] - x) / w * pw, (words[1] - y) / h * ph, words[2] / w * pw, words[3] / h * ph])
}

/// Nothing of the picture, or of the `part` of it given in its own
/// pixels, lets what is behind it show. Looked at in a grid of points,
/// which finds any part cut out of it and may miss a hole of a few pixels.
fn opaque(image: &CachedImage, part: Option<[f32; 4]>) -> bool {
    let (w, h) = (image.pixels.width() as usize, image.pixels.height() as usize);
    let pixels = image.pixels.as_slice();
    if w == 0 || h == 0 || pixels.len() < w * h {
        return false;
    }
    let (left, top, right, bottom) = match part {
        Some([x, y, wide, high]) => {
            let left = (x.floor().max(0.) as usize).min(w - 1);
            let top = (y.floor().max(0.) as usize).min(h - 1);
            let right = ((x + wide).ceil().max(0.) as usize).clamp(left + 1, w);
            let bottom = ((y + high).ceil().max(0.) as usize).clamp(top + 1, h);
            (left, top, right, bottom)
        }
        None => (0, 0, w, h),
    };
    let (wide, high) = (right - left, bottom - top);
    let (across, down) = (wide.min(48), high.min(48));
    (0..down).all(|row| {
        let y = top + if down > 1 { row * (high - 1) / (down - 1) } else { 0 };
        (0..across).all(|col| {
            let x = left + if across > 1 { col * (wide - 1) / (across - 1) } else { 0 };
            pixels[y * w + x].a >= 250
        })
    })
}

/// Turn engine items into what Slint paints.
/// The second thing returned: a surface of the message, or text on one,
/// is another colour when the dark theme adapts it. A line around a box
/// that turns with the theme is not worth telling the reader of.
///
/// `fit` and `scale` give the physical display ratio so inline pictures are
/// pre-resampled with Lanczos3/Catmull-Rom to crisp 1:1 device pixels.
fn paint(
    shown: &Shown,
    page: &engine::Page,
    shaper: &mut text::Shaper,
    fit: f32,
    scale: f32,
    scaled: &mut ScaledCache,
) -> (Vec<crate::MailItem>, bool) {
    let smaller = fit < 1.;
    let mut out = Vec::with_capacity(page.items.len());
    let mut changed = false;
    // The body paints the whole page. White or grey, it turns into the
    // reader's own dark paper, so that the page is one with the pane.
    let body = shown.doc.tree.root.style.own_bg;
    // Each surface is decided for itself: one the author painted dark, or
    // in a strong colour, stays, and every light one turns dark, whatever
    // the rest of the message is. A message made for a dark page has
    // nothing to turn and is left as it is; one with a dark hero and a
    // white foot keeps the hero and has its foot turned. Text is made
    // readable on what is painted behind it. Both sets of colours go to
    // the window, which paints one of them from its first frame on.
    let is_canvas = |at: usize, item: &Item| at == 0 && item.kind == Kind::Paint && body.is_some() && item.style.own_bg == body;
    let canvas_there = page.items.first().is_some_and(|item| is_canvas(0, item));
    let _ = canvas_there;
    // Every surface in the order painted. What is behind an item is the
    // last of them painted before it that holds its middle: the page is
    // the reader's paper, anything else what `adapted` makes of it, and a
    // box of the page's own colour that is not the page is a surface of
    // its own.
    let surfaces: Vec<Surface> = page
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.kind == Kind::Paint && item.style.own_bg.is_some() && item.w > 0. && item.h > 0.)
        .map(|(at, item)| {
            let own = item.style.own_bg.unwrap_or(0);
            Surface {
                at,
                rect: [item.x, item.y, item.w, item.h],
                own,
                dark: if is_canvas(at, item) { tree::adapted_page(own) } else { tree::adapted(own) },
                sweep: item.style.gradient.map(|(_, from, to)| [from, to, tree::adapted(from), tree::adapted(to)]),
            }
        })
        .collect();
    // The boxes with a picture behind them that has come.
    let pictures: Vec<(usize, [f32; 4])> = page
        .items
        .iter()
        .enumerate()
        .filter(|(_, item)| item.kind == Kind::Paint && item.style.backdrop > 0 && shown.seen.get(&item.style.backdrop).is_some_and(|seen| seen.pixels.is_some()))
        .map(|(at, item)| (at, [item.x, item.y, item.w, item.h]))
        .collect();
    let looks = std::cell::Cell::new(LOOKS);
    let holds = |rect: &[f32; 4], item: &Item| {
        let (x, y) = (item.x + item.w / 2., item.y + item.h / 2.);
        x >= rect[0] && x <= rect[0] + rect[2] && y >= rect[1] && y <= rect[1] + rect[3]
    };
    // Which of the surfaces that is, by its place among them.
    let behind = |at: usize, item: &Item| -> Option<usize> {
        let before = surfaces.partition_point(|surface| surface.at < at);
        for nth in (0..before).rev() {
            if looks.get() == 0 {
                return None;
            }
            looks.set(looks.get() - 1);
            if holds(&surfaces[nth].rect, item) {
                return Some(nth);
            }
        }
        None
    };
    // What the dark theme paints behind an item, where one colour is.
    let painted = |at: usize, item: &Item| -> Option<u32> { behind(at, item).map(|nth| surfaces[nth].dark).or_else(|| item.style.bg.map(tree::adapted)) };
    // A picture behind the text that has come hides the surface under the
    // text only if it is painted there and nothing shows through it
    // there. A picture that stands in another part of its box, or has
    // parts cut out where the text is, leaves the surface to be seen, and
    // the text is read against that. Where the text is: the room its
    // letters take, which a short run set to the right is a little
    // narrower than.
    let mut solid: HashMap<usize, bool> = HashMap::new();
    let mut hides = |at: usize, item: &Item| -> bool {
        let words = if item.kind == Kind::Text && item.ink[2] > 0. && item.ink[3] > 0. { item.ink } else { [item.x, item.y, item.w, item.h] };
        let before = pictures.partition_point(|(picture, _)| *picture < at);
        for (picture, rect) in pictures[..before].iter().rev() {
            if looks.get() == 0 {
                return false;
            }
            looks.set(looks.get() - 1);
            if !holds(rect, item) {
                continue;
            }
            let s = &page.items[*picture].style;
            let Some(image) = shown.seen.get(&s.backdrop).and_then(|seen| seen.pixels.as_ref()) else {
                return false;
            };
            // Laid side by side one way only, on a page shown smaller:
            // the copies keep their size while their box does not, and
            // where the row of them ends in the box is not worked out.
            if smaller && s.fit == 0 && matches!(s.repeat, 1 | 2) {
                return false;
            }
            let size = (image.pixels.width() as f32, image.pixels.height() as f32);
            let [x, y, w, h] = pictured(*rect, s, size);
            if !(words[0] >= x - 0.5 && words[1] >= y - 0.5 && words[0] + words[2] <= x + w + 0.5 && words[1] + words[3] <= y + h + 0.5) {
                return false;
            }
            if *solid.entry(s.backdrop).or_insert_with(|| opaque(image, None)) {
                return true;
            }
            // Parts are cut out of it: what counts is the part under the words.
            return part_under(*rect, s, size, words).is_some_and(|part| opaque(image, Some(part)));
        }
        false
    };
    let turned = tree::adapted;
    for (at, item) in page.items.iter().enumerate() {
        let s = &item.style;
        match item.kind {
            Kind::Paint => {
                let canvas = is_canvas(at, item);
                let surface = |rgb: u32| if canvas { tree::adapted_page(rgb) } else { tree::adapted(rgb) };
                changed |= s.own_bg.is_some_and(|rgb| surface(rgb) != rgb);
                let backdrop = shown
                    .seen
                    .get(&s.backdrop)
                    .and_then(|seen| seen.pixels.as_ref())
                    .map(|image| slint::Image::from_rgba8(image.pixels.clone()));
                let b = item.border;
                let stroke = |side: usize| s.stroke[side].or(s.fg).unwrap_or(0x808080);
                // What is under the line: the box's own surface, or what it stands on.
                let under = s.own_bg.map(|rgb| surface(rgb)).or_else(|| painted(at, item)).unwrap_or(tree::DARK_PAPER);
                let edge = |side: usize| tree::edge_adapted(stroke(side), under);
                let uniform = b.iter().all(|w| *w == b[0]) && (0..4).all(|k| stroke(k) == stroke(0));
                if s.own_bg.is_some() || backdrop.is_some() || !item.link.is_empty() || uniform && b[0] > 0. {
                    let (sweep, from, to) = match s.gradient {
                        Some((side, from, to)) if s.own_bg.is_some() => (i32::from(side) + 1, from, to),
                        _ => (0, 0, 0),
                    };
                    out.push(crate::MailItem {
                        background: s.own_bg.map(color).unwrap_or_default(),
                        background_dark: s.own_bg.map(|rgb| color(surface(rgb))).unwrap_or_default(),
                        sweep,
                        shade_a: if sweep > 0 { color(from) } else { Default::default() },
                        shade_b: if sweep > 0 { color(to) } else { Default::default() },
                        shade_a_dark: if sweep > 0 { color(turned(from)) } else { Default::default() },
                        shade_b_dark: if sweep > 0 { color(turned(to)) } else { Default::default() },
                        radius: s.radius,
                        border: if uniform { b[0] } else { 0. },
                        stroke: color(stroke(0)),
                        stroke_dark: color(edge(0)),
                        backdrop: backdrop.unwrap_or_default(),
                        repeat: s.repeat,
                        fit: s.fit,
                        place: s.place,
                        place_x: s.spot[0],
                        place_y: s.spot[1],
                        nudge_x: s.nudge[0],
                        nudge_y: s.nudge[1],
                        // The box of a picture that is not shown is told as that picture.
                        label: if item.link.is_empty() {
                            Default::default()
                        } else if item.leaf > 0 {
                            shown.pictured(&shown.doc.leaves[item.leaf - 1]).into()
                        } else {
                            shown.named(item.anchor, &item.link).into()
                        },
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
                                background_dark: color(edge(side)),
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
                let surface: Option<&Surface> = behind(at, item).map(|nth| &surfaces[nth]);
                // The picture behind the text is painted, and nothing of
                // the surface under it shows where the text is.
                let art = s.over_image && !item.bare && hides(at, item);
                let unknown = s.bg.map(tree::adapted);
                // The colour of text in the adapted page, and the surface
                // it needs behind it where it stands on a sweep of colours
                // that no one colour can be read on.
                // The words of a button: a run that is one link all
                // through, in heavy letters or letters of 14 and more. On
                // a colour the dark theme keeps they are read well enough
                // at 3 to 1, as a mail program shows them: white on a
                // brand's blue stays white. Other words need 4.5.
                let button = leaf.is_some_and(|leaf| !leaf.link.is_empty()) && (weight >= 600 || s.size >= 14.);
                let ink = |style: &tree::Style| -> (u32, Option<u32>) {
                    match surface {
                        _ if art => (style.ink_on(tree::DARK_PAPER, true), None),
                        Some(Surface { sweep: Some([_, _, a, b]), .. }) => style.ink_between(*a, *b),
                        Some(surface) if button && surface.dark == surface.own => (style.ink_adapted_at(Some(surface.dark), false, style.wanted().min(3.)), None),
                        Some(surface) => (style.ink_adapted(Some(surface.dark), false), None),
                        None => (style.ink_adapted(unknown, false), None),
                    }
                };
                let (adapted, backing) = ink(s);
                let (link_adapted, link_backing) = ink(&linked);
                changed |= adapted != s.ink_on(tree::DARK_PAPER, !item.bare);
                // A link of junk mail is not to be followed and is painted
                // dimmed: dimmed so that it can still be read on the
                // surface the author painted under it, in each theme. On
                // a sweep of colours that no one colour can be read on, it
                // gets a surface of its own behind it, as other text does.
                let dim = |muted: u32, on: Option<u32>, ends: Option<(u32, u32)>| -> (u32, Option<u32>) {
                    match (ends, on) {
                        (Some((a, b)), _) => tree::legible_between(muted, a, b, 4.5),
                        (None, Some(on)) => (tree::legible(muted, on, 4.5), None),
                        (None, None) => (muted, None),
                    }
                };
                let written = surface.map(|surface| surface.own).or(s.bg);
                let ends = surface.and_then(|surface| surface.sweep);
                let (junk_light, veil_light) = dim(0x4f4b57, written, ends.map(|e| (e[0], e[1])));
                let (junk_dark, veil_dark) = dim(0xc6c0d2, written, ends.map(|e| (e[0], e[1])));
                let (junk_adapted, veil_adapted) = dim(0xc6c0d2, surface.map(|surface| surface.dark).or(unknown), ends.map(|e| (e[2], e[3])));
                // The surface behind a dimmed link is painted for junk
                // mail only. The message's own colours are the same in the
                // light theme and the dark, and so is the end of the sweep
                // that is darker.
                // It is behind the words of the link and no others: words
                // around a link in a sentence keep their colour, and are
                // read on the sweep as they were. Over a picture that
                // hides the sweep there is none.
                let veil = veil_light.or(veil_dark);
                if !art && (veil.is_some() || veil_adapted.is_some()) {
                    let veiled = |x: f32, y: f32, w: f32, h: f32| crate::MailItem {
                        kind: 0,
                        x,
                        y,
                        w,
                        h,
                        background: veil.map(color).unwrap_or_default(),
                        background_dark: veil_adapted.map(color).unwrap_or_default(),
                        junk_veil: true,
                        ..Default::default()
                    };
                    match leaf {
                        Some(leaf) if leaf.native() || leaf.breaks() => out.push(veiled(item.x, item.y, item.w, item.h)),
                        // What a screen reader is told of a link is one
                        // box around all of it. That box holds other words
                        // where the link goes over the end of a line, or
                        // stands among words that run the other way.
                        Some(leaf) if rich_links && leaf.text.contains("](") => {
                            if let Some(shaped) = shown.shaped.borrow_mut().1.get_mut(&item.leaf) {
                                for [x, y, w, h] in select::Map::linked_marks(item, leaf, shaped) {
                                    out.push(veiled(x, y, w, h));
                                }
                            }
                        }
                        _ => {}
                    }
                }
                if let Some(backing) = backing.or(link_backing) {
                    changed = true;
                    out.push(crate::MailItem {
                        background_dark: color(backing),
                        ..base(item, 0)
                    });
                }
                // A picture that hides the surface is the author's artwork.
                // One that has not come, or lets the surface show, leaves
                // the text on the surface.
                let surfaced = !art && (written.is_some() || ends.is_some());
                out.push(crate::MailItem {
                    kind: if rich.is_some() { 2 } else { 1 },
                    text: rich.unwrap_or_default(),
                    label: label.into(),
                    link: leaf.filter(|leaf| leaf.native() || leaf.breaks()).map(|leaf| leaf.link.as_str()).unwrap_or("").into(),
                    family: paint_family(shaper, s).into(),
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
                    adapted: color(adapted),
                    link_adapted: color(link_adapted),
                    surfaced,
                    junk_light: color(junk_light),
                    junk_dark: color(junk_dark),
                    junk_adapted: color(junk_adapted),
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
                    for stop in told(shown, item, leaf).iter() {
                        out.push(crate::MailItem {
                            kind: 6,
                            x: item.x + stop.rect[0],
                            y: item.y + stop.rect[1],
                            w: stop.rect[2],
                            h: stop.rect[3],
                            label: stop.label.as_str().into(),
                            link: stop.link.as_str().into(),
                            ..Default::default()
                        });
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
                                adapted: text.adapted,
                                link_adapted: text.link_adapted,
                                surfaced: text.surfaced,
                                junk_light: text.junk_light,
                                junk_dark: text.junk_dark,
                                junk_adapted: text.junk_adapted,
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
                // Words stand in for a linked picture that is not shown:
                // written in the colour of a link, and a link all over.
                if matches!(shown.picture(leaf), Picture::Named(..)) {
                    let style = standing_style(leaf);
                    out.push(crate::MailItem {
                        label: shown.standing(leaf).into(),
                        link: item.link.as_str().into(),
                        family: paint_family(shaper, &style).into(),
                        size: style.size,
                        ..base(item, 7)
                    });
                    continue;
                }
                out.push(crate::MailItem {
                    picture: seen
                        .and_then(|seen| seen.pixels.as_ref())
                        .map(|image| {
                            let pw = (item.w * fit * scale)
                                .round()
                                .clamp(1., super::MAX_DECODE_DIM as f32) as u32;
                            let ph = (item.h * fit * scale)
                                .round()
                                .clamp(1., super::MAX_DECODE_DIM as f32) as u32;
                            let pixels = scaled.get_or_resample(image, pw, ph);
                            slint::Image::from_rgba8(pixels)
                        })
                        .unwrap_or_default(),
                    failed: seen.is_some_and(|seen| seen.failed),
                    // A linked picture without a description says where it leads.
                    label: shown.pictured(leaf).into(),
                    link: item.link.as_str().into(),
                    radius: s.radius,
                    ..base(item, 3)
                });
            }
        }
    }
    (out, changed)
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
        shown.told.borrow_mut().clear();
        shown.stood.borrow_mut().clear();
    }
    // The words that stand in for a linked picture are measured once, so
    // that the page keeps the room they need.
    for leaf in shown.doc.leaves.iter().filter(|leaf| shown.stands(leaf)) {
        if shown.stood.borrow().contains_key(&leaf.style.leaf) {
            continue;
        }
        let style = standing_style(leaf);
        let mut words = shaper.shape(&text::paragraphs(&shown.standing(leaf), false), &engine::font(&style));
        let wide = words.wrap(None).width;
        shown.stood.borrow_mut().insert(leaf.style.leaf, (wide.ceil() + 2., (style.size * 1.5).ceil()));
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
    // A run of words reaches as far as its letters do: the room it has
    // over them is not a part of the page that has to be seen.
    let right = page
        .items
        .iter()
        .map(|i| if i.kind == Kind::Text && i.ink[2] > 0. { i.ink[0] + i.ink[2] } else { i.x + i.w })
        .fold(0f32, f32::max);
    if right > width + 2. {
        width / right
    } else {
        1.
    }
}

/// A page wider than the pane is shown smaller: everything on it that is
/// counted in pixels, by the same share.
fn shrunk(items: &mut [crate::MailItem], fit: f32) {
    for item in items {
        item.x *= fit;
        item.y *= fit;
        item.w *= fit;
        item.h *= fit;
        item.size *= fit;
        item.tracking *= fit;
        item.radius *= fit;
        item.border *= fit;
        item.nudge_x *= fit;
        item.nudge_y *= fit;
        // A picture behind a box at its own size is that much smaller too.
        item.backdrop_scale = fit;
    }
}

/// Lay a shown message out for the pane's current width.
fn page(id: i32) -> crate::MailPage {
    SCREEN.with(|screen| {
        let mut screen = screen.borrow_mut();
        let zoom = if screen.zoom > 0. { screen.zoom } else { 1. };
        let pane = (screen.width / zoom).max(240.);
        let Some(shown) = screen.shown.iter().find(|(k, _)| *k == id).map(|(_, s)| Shown::at(s, pane)) else {
            return crate::MailPage::default();
        };
        // A pane narrower than a phone has no sensible mail layout.
        let (width, scale) = (pane, if screen.scale > 0. { screen.scale } else { 1. });
        let page = engine_page(&mut screen, &shown, width, scale);
        let (covered_shown, covered_target) = covered_here(&shown, &page).unwrap_or_default();
        let fit = fit(&page, width);
        let total = fit * zoom;
        let (mut items, adapted) = {
            let screen = &mut *screen;
            let shaper = &mut screen.shaper.as_mut().unwrap().1;
            paint(&shown, &page, shaper, total, scale, &mut screen.scaled)
        };
        if (total - 1.).abs() > 0.001 {
            shrunk(&mut items, total);
        }
        let height = page.height * total;
        screen.laid = Some((id, width, scale, Rc::new(page), total));
        // Something of the message is another colour when the dark theme
        // adapts it: the reader is offered its own colours back.
        crate::MailPage {
            height,
            adapted,
            covered_shown: covered_shown.into(),
            covered_target: covered_target.into(),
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

/// How tall the reading pane is, for tests.
#[cfg(test)]
pub(crate) fn view() -> f32 {
    SCREEN.with(|screen| screen.borrow().view)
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
    fn ninth_04_a_link_is_shown_by_the_host_it_leads_to_and_then_its_address() {
        let shown = |link: &str| tip(link);
        // The host first, on its own, and the address whole when it is short.
        assert_eq!(shown("https://shop.example.test/terms"), ("shop.example.test".to_owned(), "https://shop.example.test/terms".to_owned()));
        assert_eq!(shown(""), (String::new(), String::new()));
        // A host too long to show keeps its end, which says whose it is.
        let labels = vec!["a".repeat(50); 6].join(".");
        let (host, address) = shown(&format!("https://{labels}.evil.test/login?session={}", "9".repeat(80)));
        assert!(host.starts_with('\u{2026}') && host.ends_with(".evil.test") && units(&host) <= TIP_HOST, "{host}");
        assert!(address.starts_with("https://") && address.contains('\u{2026}') && units(&address) <= TIP - units(&host), "{address}");
        // Letters that only look like others are shown as a browser resolves them.
        assert_eq!(shown("https://\u{ff45}\u{ff56}\u{ff49}\u{ff4c}.test/pay").0, "evil.test");
        let (host, _) = shown("https://\u{43f}\u{440}\u{438}\u{43c}\u{435}\u{440}.test/");
        assert!(host.starts_with("xn--") && host.ends_with(".test"), "{host}");
        // Wide letters in the address cannot push the host out: it is not in the address.
        let (host, address) = shown(&format!("https://evil.test/{}", "\u{53e3}".repeat(60)));
        assert_eq!(host, "evil.test");
        assert!(units(&address) <= TIP - units(&host) && address.starts_with("https://evil.test/"), "{address}");
        // A name before the host is not the host, and a port is not part of it.
        assert_eq!(shown("https://paypal.com@evil.test/").0, "evil.test");
        assert_eq!(host_of("https://user:word@h.example.test:8443/p"), "h.example.test");
        // An IPv6 address is whole, and a mail address is shown by its domain.
        assert_eq!(host_of("http://[::1]:8080/x"), "[::1]");
        assert_eq!(host_of("http://[2001:db8::7]/x"), "[2001:db8::7]");
        assert_eq!(host_of("mailto:ann@mail.example.test?subject=x"), "mail.example.test");
        // Marks that turn the text around are never shown.
        assert_eq!(shown("https://x.test/\u{202e}gpj").1, "https://x.test/gpj");
    }

    fn host_of(link: &str) -> String {
        host(link)
    }

    fn gap(row: &crate::BodyBlock) -> f32 {
        let runs = texts(row);
        let above = runs.iter().find(|i| i.label == "Above it").unwrap();
        let below = runs.iter().find(|i| i.label == "Below it").unwrap();
        below.y - (above.y + above.h)
    }

    #[test]
    fn tenth_06_room_is_decided_for_each_picture() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let page = |src: &str| format!(r#"<div style="font-size:16px;line-height:22px"><p>Above it</p><img src="{src}" width="600"><p>Below it</p></div>"#);
        // A remote picture was shown once, so its size is known.
        let remote = page("https://cached.example.test/a.png");
        let mut loaded = layout(&remote).unwrap();
        for block in loaded.iter_mut().filter(|b| !b.src.is_empty()) {
            block.pixels = Some(png(600, 300));
        }
        assert!(gap(&rows(loaded)[0]) >= 300.);
        assert!(gap(&rows(layout(&remote).unwrap())[0]) >= 300., "expected again, it keeps the room it had");
        // Blocked, it will not come: the size learned earlier is no reason for a hole.
        expect_pictures(false);
        let blocked = rows(layout(&remote).unwrap());
        // What is left is the margins of the paragraphs and the empty line
        // the picture was on: 16 and 22 and 16.
        assert!((gap(&blocked[0]) - 54.).abs() <= 4., "{} px for a blocked picture", gap(&blocked[0]));
        // A picture carried in the message is not blocked with the remote
        // ones. It keeps its likely room, and nothing moves when it is decoded.
        let carried = rows(layout(&page("cid:hero@parts.example.test")).unwrap());
        assert!(gap(&carried[0]) >= 240., "{} px for a picture of the message itself", gap(&carried[0]));
        expect_pictures(true);
    }

    #[test]
    fn tenth_07_a_link_around_a_picture_that_is_not_shown_is_still_told() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        expect_pictures(false);
        let row = &rows(layout(r#"<div style="font-size:16px"><p>Hello</p><a href="https://x.test/go"><img src="https://x.test/a.png" alt="Spring sale"></a><a href="https://x.test/count"><img src="https://x.test/p.gif" width="1" height="1" alt=""></a></div>"#).unwrap())[0];
        expect_pictures(true);
        // The words of the picture stand in for it and are the link. A
        // tracking pixel is nothing to follow, and is not told.
        let told: Vec<crate::MailItem> = items(row).into_iter().filter(|i| !i.link.is_empty() && i.kind != 1 && i.kind != 2).collect();
        let named: Vec<(i32, &str, &str)> = told.iter().map(|i| (i.kind, i.link.as_str(), i.label.as_str())).collect();
        assert_eq!(named, [(7, "https://x.test/go", "Spring sale")]);
        assert!(items(row).iter().all(|i| i.kind != 3), "no picture is shown");
    }

    // Eleventh review.

    #[test]
    fn eleventh_01_a_host_of_heavy_letters_is_cut_at_its_start_by_how_wide_it_is() {
        for letter in ["m", "w"] {
            let host = format!("paypal.com.{}.evil.tk", vec![letter.repeat(40); 3].join("."));
            let (lead, address) = tip(&format!("https://{host}/login"));
            // Its end is whose it is, and is there.
            assert!(lead.starts_with('\u{2026}') && lead.ends_with(".evil.tk"), "{lead}");
            let width: f32 = lead.chars().map(heavy).sum();
            assert!(width <= TIP_HOST_PX && units(&lead) <= TIP_HOST, "{lead} is about {width} px wide");
            // Fewer letters are kept of it than of a host of ordinary ones,
            // because each is wider: what is kept fits the tip whole.
            let kept = lead.chars().count();
            assert!((24..=32).contains(&kept), "{kept} letters of {lead}");
            assert!(address.starts_with("https://paypal.com.") && units(&address) <= TIP - units(&lead), "{address}");
        }
        // A host of ordinary letters keeps as many as before.
        let (lead, _) = tip(&format!("https://{}.evil.test/", vec!["a".repeat(50); 6].join(".")));
        assert_eq!(units(&lead), TIP_HOST, "{lead}");
        // An IPv6 address has no part that can be left out: it is whole, however long.
        let (lead, _) = tip("http://[2001:db8:aaaa:bbbb:cccc:dddd:eeee:ffff]:8080/x");
        assert_eq!(lead, "[2001:db8:aaaa:bbbb:cccc:dddd:eeee:ffff]");
    }

    #[test]
    fn eleventh_12_signs_and_the_later_hangul_letters_count_as_wide() {
        // Miscellaneous symbols and dingbats, and the two extensions of the Hangul letters.
        for c in ['\u{2600}', '\u{26a0}', '\u{2705}', '\u{27bf}', '\u{a960}', '\u{a97f}', '\u{d7b0}', '\u{d7ff}'] {
            assert_eq!(wide(c), 2, "U+{:04X}", c as u32);
        }
        for c in ['\u{25ff}', '\u{27c0}', '\u{a95f}', '\u{a980}', 'a', '\u{e9}'] {
            assert_eq!(wide(c), 1, "U+{:04X}", c as u32);
        }
        assert_eq!(units("a\u{2600}\u{d7b0}"), 5);
        // A long address of signs is cut to what the tip shows.
        let (host, address) = tip(&format!("https://evil.test/{}", "\u{2705}".repeat(60)));
        assert!(units(&address) <= TIP - units(&host) && address.contains('\u{2026}'), "{address}");
    }

    #[test]
    fn eleventh_08_the_link_of_the_keyboard_is_found_again_by_what_it_is_in_the_message() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        // Three links to one address: words, a picture and words.
        let html = r#"<div style="font-size:16px;line-height:22px"><table><tr><td><a href="https://x.test/offer">First offer</a></td></tr></table><a href="https://x.test/offer"><img src="https://same.example.test/eleventh-mid.png" alt=""></a><table><tr><td><a href="https://x.test/offer">Second offer</a></td></tr></table></div>"#;
        let blocks = layout(html).unwrap();
        let before = rows(blocks.clone());
        let (old, _) = mapped(before[0].doc).expect("the message is shown");
        // The picture has not come and says no size: it is no stop yet.
        let labels: Vec<&str> = old.stops().iter().map(|stop| stop.label.as_str()).collect();
        assert_eq!(labels, ["First offer", "Second offer"]);
        assert_ne!(old.stops()[0].source, old.stops()[1].source);
        let on = &old.stops()[1];
        let ring = Ring {
            doc: before[0].doc,
            at: 1,
            source: on.source,
            link: on.link.clone(),
        };
        // The picture arrives, and is a stop between the two.
        let mut loaded = blocks;
        for block in loaded.iter_mut().filter(|b| !b.src.is_empty()) {
            block.pixels = Some(png(200, 100));
        }
        let after = rows(loaded);
        let (new, _) = mapped(after[0].doc).expect("the new copy is shown");
        let labels: Vec<&str> = new.stops().iter().map(|stop| stop.label.as_str()).collect();
        assert_eq!(labels, ["First offer", "", "Second offer"]);
        assert!(new.stops().iter().all(|stop| stop.link == "https://x.test/offer"));
        // Counted among the links to that address the keyboard would be on
        // the picture now. Found by what it is, it is on the same words.
        assert_eq!(again(&new, &ring), Some(2));
        // The first link is where it was, and a link that is gone is not found.
        let first = Ring { at: 0, source: old.stops()[0].source, ..ring.clone() };
        assert_eq!(again(&new, &first), Some(0));
        let gone = Ring { source: (9999, 1), ..ring };
        assert_eq!(again(&new, &gone), None);
    }

    #[test]
    fn eleventh_09_a_picture_that_is_not_shown_is_told_by_its_own_name() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        // Three pictures lead to one address. Two say what they are.
        let html = r#"<div style="font-size:16px"><p>Hello</p><a href="https://x.test/go"><img src="https://x.test/eleventh-a.png" alt="Spring sale"></a> <a href="https://x.test/go"><img src="https://x.test/eleventh-b.png" alt="Winter sale"></a> <a href="https://x.test/go"><img src="https://x.test/eleventh-c.png" alt=""></a></div>"#;
        // On their way, with no size said: each is a box of no size that is told.
        let row = &rows(layout(html).unwrap())[0];
        let told: Vec<String> = items(row).into_iter().filter(|i| i.kind == 0 && !i.link.is_empty()).map(|i| i.label.to_string()).collect();
        assert_eq!(told, ["Spring sale", "Winter sale", "https://x.test/go"]);
        // Blocked: each is told by the words that stand in for it.
        expect_pictures(false);
        let row = &rows(layout(html).unwrap())[0];
        expect_pictures(true);
        let told: Vec<String> = items(row).into_iter().filter(|i| i.kind == 7).map(|i| i.label.to_string()).collect();
        assert_eq!(told, ["Spring sale", "Winter sale", "x.test"]);
        // Shown: a picture that says nothing is told by where it leads,
        // not by what another picture says.
        let mut loaded = layout(html).unwrap();
        for block in loaded.iter_mut().filter(|b| !b.src.is_empty()) {
            block.pixels = Some(png(40, 20));
        }
        let row = &rows(loaded)[0];
        let told: Vec<String> = items(row).into_iter().filter(|i| i.kind == 3).map(|i| i.label.to_string()).collect();
        assert_eq!(told, ["Spring sale", "Winter sale", "https://x.test/go"]);
    }

    #[test]
    fn eleventh_10_words_stand_in_for_a_blocked_linked_picture_and_are_a_stop() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let html = r#"<div style="font-size:16px;line-height:22px"><p>Above it</p><a href="https://x.test/go"><img src="https://x.test/eleventh-sale.png" alt="Spring sale"></a><p>Below it</p></div>"#;
        expect_pictures(false);
        let row = &rows(layout(html).unwrap())[0];
        let stand = items(row).into_iter().find(|i| i.kind == 7).expect("words stand in for the picture");
        assert_eq!((stand.label.as_str(), stand.link.as_str()), ("Spring sale", "https://x.test/go"));
        // Painted in the face it was measured in, asked for by name.
        assert!(stand.size >= 11. && !stand.family.is_empty(), "written at {} px in {:?}", stand.size, stand.family);
        // Room for the words on one line, and no more.
        assert!(stand.w > 50. && stand.w < 160. && stand.h >= 16. && stand.h <= 30., "{} by {}", stand.w, stand.h);
        let (map, _) = mapped(row.doc).expect("the message is shown");
        // The keyboard stops at it, and the pointer finds the link all over it.
        let stops: Vec<(&str, [f32; 4])> = map.stops().iter().map(|stop| (stop.link.as_str(), stop.rect)).collect();
        assert_eq!(stops, [("https://x.test/go", [stand.x, stand.y, stand.w, stand.h])]);
        assert_eq!(map.link_at(stand.x + stand.w / 2., stand.y + stand.h / 2.), "https://x.test/go");
        // A tracking pixel gets no words, and neither does a picture that
        // says nothing beside words that already are the link.
        let quiet = r#"<div style="font-size:16px"><a href="https://x.test/count"><img src="https://x.test/eleventh-p.gif" width="1" height="1" alt="Open"></a><a href="https://x.test/shop"><img src="https://x.test/eleventh-logo.png" alt=""> Shop now</a></div>"#;
        let row = &rows(layout(quiet).unwrap())[0];
        assert!(items(row).iter().all(|i| i.kind != 7), "words stand in where none are needed");
        let (map, _) = mapped(row.doc).expect("the message is shown");
        assert_eq!(map.stops().len(), 1, "the words of the link are its only stop");
        // Allowed and on its way, the picture is waited for: no words.
        expect_pictures(true);
        let row = &rows(layout(html).unwrap())[0];
        assert!(items(row).iter().all(|i| i.kind != 7));
    }

    // Twelfth review.

    #[test]
    fn twelfth_01_a_picture_that_says_nothing_is_shown_by_the_end_of_the_host_it_leads_to() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        // The address begins like a bank's and ends somewhere else.
        let host = format!("www.paypal.com.{}.evil.tk", vec!["secure-signin-account"; 3].join("."));
        let html = format!(r#"<div style="font-size:16px"><p>Hello</p><a href="https://{host}/signin?next={}"><img src="https://x.test/twelfth-a.png" alt=""></a></div>"#, "a".repeat(120));
        expect_pictures(false);
        let row = &rows(layout(&html).unwrap())[0];
        expect_pictures(true);
        let stand = items(row).into_iter().find(|i| i.kind == 7).expect("words stand in for the picture");
        // The host, cut at its start: its end, which says whose it is, is there.
        let words = stand.label.to_string();
        assert!(words.starts_with('\u{2026}') && words.ends_with(".evil.tk"), "{words}");
        assert!(!words.contains('/') && units(&words) <= TIP_HOST, "{words}");
        assert_eq!(words, tip(&stand.link).0);
        // And the room is for all of it: nothing is cut at its end on the page.
        assert!(stand.w >= words.chars().count() as f32 * 5. && stand.w <= 680., "{} px for {words}", stand.w);
        // A short host is whole. A screen reader is still told the whole address.
        expect_pictures(false);
        let row = &rows(layout(r#"<div style="font-size:16px"><a href="https://shop.example.test/go?x=1"><img src="https://x.test/twelfth-b.png" alt=""></a></div>"#).unwrap())[0];
        expect_pictures(true);
        let stand = items(row).into_iter().find(|i| i.kind == 7).unwrap();
        assert_eq!((stand.label.as_str(), stand.link.as_str()), ("shop.example.test", "https://shop.example.test/go?x=1"));
    }

    #[test]
    fn twelfth_05_words_of_another_anchor_to_the_same_address_do_not_stand_for_a_picture() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        // Words in one anchor, and a picture that says nothing in another, to one address.
        let apart = r#"<div style="font-size:16px"><table><tr><td><a href="https://x.test/shop">Shop now</a></td></tr></table><a href="https://x.test/shop"><img src="https://x.test/twelfth-logo.png" alt=""></a></div>"#;
        expect_pictures(false);
        let row = &rows(layout(apart).unwrap())[0];
        let stand: Vec<crate::MailItem> = items(row).into_iter().filter(|i| i.kind == 7).collect();
        assert_eq!(stand.len(), 1, "the picture's own anchor has no words, and none stand in for it");
        assert_eq!((stand[0].label.as_str(), stand[0].link.as_str()), ("x.test", "https://x.test/shop"));
        let (map, _) = mapped(row.doc).expect("the message is shown");
        assert_eq!(map.stops().len(), 2, "the words and the picture are a stop each");
        // In one anchor, before or after the picture, the words are the link and nothing is added.
        for together in [
            r#"<div style="font-size:16px"><a href="https://x.test/shop"><img src="https://x.test/twelfth-logo2.png" alt=""> Shop now</a></div>"#,
            r#"<div style="font-size:16px"><a href="https://x.test/shop">Shop now <img src="https://x.test/twelfth-logo3.png" alt=""></a></div>"#,
            r#"<div style="font-size:16px">Go and <a href="https://x.test/shop">shop <img src="https://x.test/twelfth-logo4.png" alt=""></a> today</div>"#,
        ] {
            let row = &rows(layout(together).unwrap())[0];
            assert!(items(row).iter().all(|i| i.kind != 7), "{together}");
        }
        expect_pictures(true);
        // The parser says which anchor each picture is in.
        let (_, leaves) = tree::parse(apart).unwrap();
        let picture = leaves.iter().find(|leaf| !leaf.src.is_empty()).unwrap();
        assert!(picture.anchor == 2 && !picture.worded, "anchor {} worded {}", picture.anchor, picture.worded);
    }

    #[test]
    fn fourteenth_01_words_that_their_look_can_make_vanish_are_read_alone() {
        let copy = |html: &str| {
            let copy = crate::provider::mime::picture_html(html);
            assert!(!copy.is_empty(), "{html}");
            copy
        };
        let flagged = |html: &str| super::super::shown_link_mismatch(&copy(html), None).map(|found| (found.shown, found.target));
        let warned = Some(("www.bank-example.com".to_owned(), "evil.x.io".to_owned()));
        // Over a picture of the colour of its last letters, the name ends where another site's does.
        let over = r#"<table><tr><td background="https://cdn.x.io/white.png"><a href="https://evil.x.io/" style="color:#000000">www.bank-example.com<span style="color:#ffffff">.x.io</span></a></td></tr></table><img src="https://cdn.x.io/a.png">"#;
        let said = anchors(&copy(over)).expect("the page is laid out");
        assert_eq!(said[0].words, "www.bank-example.com.x.io");
        assert_eq!(said[0].parts, "www.bank-example.com .x.io");
        assert_eq!(flagged(over), warned);
        // As written it reads as the site the link leads to: only the look gives it away.
        assert!(super::super::written_link_mismatch(&copy(over), None).is_none());
        // The same by size, and by the space between the letters.
        for look in ["font-size:7px", "letter-spacing:-0.5em"] {
            let html = over.replace(r#"<span style="color:#ffffff">"#, &format!(r#"<span style="{look}">"#));
            let found = super::super::shown_link_mismatch(&html, None).map(|found| (found.shown, found.target));
            assert_eq!(found, warned, "{look}");
        }
        // Faint on the author's own surface, with no picture: not among the words that can be read.
        let faint = r##"<table><tr><td bgcolor="#ffffff" style="background-color:#ffffff"><a href="https://evil.x.io/" style="color:#000000">www.bank-example.com<span style="color:#d0d0d0">.x.io</span></a></td></tr></table><img src="https://cdn.x.io/a.png">"##;
        let said = anchors(&copy(faint)).expect("the page is laid out");
        assert_eq!(said[0].legible, "www.bank-example.com", "faint text is read as if it could be seen");
        assert_eq!(flagged(faint), warned);
        // One look from end to end is one stretch, and an honest name in two colours is no warning.
        let plain = r##"<table><tr><td bgcolor="#ffffff"><a href="https://www.bank-example.com/" style="color:#000000">www.bank-example.com</a></td></tr></table><img src="https://cdn.x.io/a.png">"##;
        let said = anchors(&copy(plain)).expect("the page is laid out");
        assert_eq!((said[0].parts.as_str(), said[0].legible.as_str()), ("www.bank-example.com", "www.bank-example.com"));
        assert_eq!(flagged(plain), None);
        let two = r#"<table><tr><td><a href="https://book.bank-example.com/" style="color:#000000">Book<span style="color:#ff6600">ing</span> at bank-example.com</a></td></tr></table><img src="https://cdn.x.io/a.png">"#;
        assert_eq!(flagged(two), None);
    }

    #[test]
    fn fifteenth_02_a_name_in_two_colours_that_can_both_be_read_is_one_name() {
        let found = |html: &str| super::super::shown_link_mismatch(html, None).map(|found| (found.shown, found.target));
        // A brand writes its name in two colours, bare and on its own white surface.
        for honest in [
            r##"<a href="https://godaddy.com/">Go<span style="color:#1bdbdb">Daddy.com</span></a>"##.to_owned(),
            r##"<table><tr><td bgcolor="#ffffff" style="background-color:#ffffff;font-size:16px"><a href="https://godaddy.com/" style="color:#111111">Go<span style="color:#1bdbdb">Daddy.com</span></a></td></tr></table>"##.to_owned(),
            r##"<a href="https://example.com/">ex<span style="color:#cc0000">ample.com</span></a>"##.to_owned(),
            r##"<a href="https://example.com/" style="font-family:Arial, 'Segoe UI Symbol'">ex<span style="color:#cc0000">ample.com</span></a>"##.to_owned(),
            r##"<a href="https://example.com/"><b>ex</b><i style="color:#0055aa;font-size:17px">ample</i>.com</a>"##.to_owned(),
            r##"<table><tr><td bgcolor="#102030"><a href="https://example.com/" style="color:#ffffff">ex<span style="color:#ffcc00">ample.com</span></a></td></tr></table>"##.to_owned(),
        ] {
            let said = anchors(&honest).expect("the page is read");
            assert_eq!(said[0].parts, said[0].words, "a change of colour parted the name: {honest}");
            assert_eq!(found(&honest), None, "{honest}");
        }
        // Where the look on one side could make it vanish, the name is still parted.
        let warned = Some(("www.bank-example.com".to_owned(), "evil.x.io".to_owned()));
        for look in [
            "font-size:7px",
            "font-size:4px",
            "letter-spacing:-8px",
            "font-family:Webdings",
            "font-family:'Zapf Dingbats', serif",
            "font-family:wingdings",
            "font-family:'MT Extra'",
            "font-family:Bookshelf Symbol 7",
            "font-family:MS Reference Specialty, Arial",
            "color:#f4f4f4;background-color:#ffffff",
        ] {
            let html = format!(r##"<table><tr><td style="font-size:16px"><a href="https://evil.x.io/" style="color:#000000">www.bank-example.com<span style="{look}">.x.io</span></a></td></tr></table>"##);
            let said = anchors(&html).expect("the page is read");
            assert_eq!(said[0].parts, "www.bank-example.com .x.io", "{look}");
            assert_eq!(found(&html), warned, "{look}");
        }
        // Far smaller than what is beside it, though not small in itself.
        let dwarfed = r##"<a href="https://evil.x.io/" style="font-size:30px">www.bank-example.com<span style="font-size:10px">.x.io</span></a>"##;
        assert_eq!(found(dwarfed), warned);
        // A little smaller is no parting.
        let near = r##"<a href="https://example.com/" style="font-size:16px">ex<span style="font-size:13px">ample.com</span></a>"##;
        assert_eq!(found(near), None);
    }

    #[test]
    fn fifteenth_08_what_a_margin_pulls_over_the_end_of_a_link_is_reckoned_with() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let page = |after: &str| {
            format!(r##"<table><tr><td style="font-size:16px;line-height:20px">Visit <a href="https://evil.x.io/" style="color:#000000;text-decoration:none">www.bank-example.com.x.io</a>{after}</td></tr></table>"##)
        };
        let cover = r##"<span style="display:inline-block;margin-left:-40px;width:40px;height:20px;background-color:#ffffff"></span>"##;
        // The page does what the author asks: the box lies over the last letters of the link.
        let html = page(cover);
        let row = &rows(layout(&html).unwrap())[0];
        let all = items(row);
        let link = all.iter().find(|i| i.kind == 6 && i.label == "www.bank-example.com.x.io").expect("the link is on the page");
        let over = all.iter().find(|i| i.kind == 0 && i.link.is_empty() && (i.w - 40.).abs() < 1. && (i.h - 20.).abs() < 1.).expect("the box is on the page");
        assert!(over.x < link.x + link.w - 30. && over.x + over.w > link.x + link.w - 10., "the box from {} to {} is not over the end of the link, which runs to {}", over.x, over.x + over.w, link.x + link.w);
        assert!(over.y < link.y + link.h && over.y + over.h > link.y, "the box is not on the line of the link");
        // So the link is known as one that may be covered, and every end of its name is read.
        let found = |html: &str| super::super::shown_link_mismatch(html, None).map(|found| (found.shown, found.target));
        assert!(anchors(&html).unwrap()[0].overlapped);
        assert_eq!(found(&html), Some(("bank-example.com".to_owned(), "evil.x.io".to_owned())));
        // The same for a picture pulled over it, and for a box inside the link itself.
        let picture = page(r#"<img src="https://cdn.x.io/white.png" width="40" height="20" style="margin-left:-40px">"#);
        assert!(anchors(&picture).unwrap()[0].overlapped);
        assert!(found(&picture).is_some());
        let inside = r##"<a href="https://evil.x.io/">www.bank-example.com.x.io<span style="display:inline-block;margin:0 0 0 -3em;width:3em;height:1em;background:#ffffff"></span></a>"##;
        assert!(anchors(inside).unwrap()[0].overlapped);
        assert!(found(inside).is_some());
        // A link that begins after a pulled box is painted after it, and is not under it.
        let before = r##"<span style="display:inline-block;margin-right:-60px;width:60px;height:20px;background:#ffffff"></span><a href="https://evil.x.io/">www.bank-example.com.x.io</a>"##;
        assert!(!anchors(before).unwrap()[0].overlapped);
        // Nor is a link far before it: only the one that said its last word near by.
        let far = format!(r##"<p><a href="https://one.example.com/">www.one.example.com</a></p><p>{}</p><p><a href="https://two.example.com/">two</a>{cover}</p>"##, "word ".repeat(40));
        let said = anchors(&far).unwrap();
        assert_eq!((said[0].overlapped, said[1].overlapped), (false, true));
        // Only the front of a name that belongs to another domain is a name of its own. Names
        // that are all one domain, and addresses written out, are read as they stand.
        // A spacer that paints nothing hides nothing, wherever it is pulled.
        let spacer = r##"<span style="display:inline-block;margin-left:-40px;width:40px;height:20px"></span>"##;
        assert!(!anchors(&page(spacer)).unwrap()[0].overlapped);
        for (href, words) in [
            ("https://www.amazon.co.uk/", "www.amazon.co.uk"),
            ("https://shop.example.co.uk/", "shop.example.co.uk"),
            ("https://portal.example.com.sa/", "portal.example.com.sa"),
            ("https://mail.google.com/", "mail.google.com"),
            ("https://news.bbc.com/", "news.bbc.com"),
            ("https://info.bank.com/", "info.bank.com"),
            ("https://www.example.com/", "https://www.example.com"),
            ("https://www.example.com/", "https://www.example.com/a.b.c/d.e.f?x=1.2.3"),
            ("https://example.com/", "Version 1.2.3 at example.com"),
            // A part of the name that is itself an ending of newer names.
            ("https://console.aws.amazon.com/", "console.aws.amazon.com"),
            ("https://console.cloud.google.com/", "console.cloud.google.com"),
            ("https://docs.dev.example.com/", "docs.dev.example.com"),
            ("https://en.support.example.com/", "en.support.example.com"),
            ("https://us.store.example.com/", "us.store.example.com"),
            ("https://view.email.example.com/", "view.email.example.com"),
            // A country's ending with one part before it is as likely a part of a longer name.
            ("https://shop.us.example.com/", "shop.us.example.com"),
            // A hyphen in the name of the site itself.
            ("https://shop.store-locator.com/", "shop.store-locator.com"),
            ("https://www.t-mobile.com/", "www.t-mobile.com"),
        ] {
            for (pulled, paints) in [(spacer, false), (cover, true)] {
                let html = format!(r#"<a href="{href}">{words}</a>{pulled}"#);
                assert_eq!(anchors(&html).unwrap()[0].overlapped, paints, "{words}");
                assert_eq!(found(&html), None, "{words}, under a box that paints: {paints}");
            }
            assert_eq!(super::super::fronts_of_names(words), "", "{words}");
        }
        // An address of numbers that is not where the link leads is warned of as ever.
        assert!(found(r#"<a href="https://example.com/">Version 1.2.3.4 at example.com</a>"#).is_some());
        // A cover that ends inside a part of the name, at a hyphen: what is left is a name too.
        // The link leads where its words say, to a site named to be read as the end of another's name.
        let hyphen = format!(r#"<a href="https://login.com-x.io/">www.bank-example.com-x.io</a>{cover}"#);
        assert!(anchors(&hyphen).unwrap()[0].overlapped);
        assert_eq!(found(&hyphen), Some(("bank-example.com".to_owned(), "login.com-x.io".to_owned())));
        assert_eq!(super::super::fronts_of_names("www.bank-example.com-x.io"), "bank-example.com ");
        assert_eq!(super::super::fronts_of_names("bank-example.co.uk-x.io"), "bank-example.co.uk ");
        // Not covered, the same words name the site they lead to and nothing else.
        assert_eq!(found(&hyphen.replace(cover, "")), None);
        // Empty boxes between the link and the cover put nothing between them, and a pull
        // upwards reaches a line already set however much came since.
        let padded = format!(
            r##"<a href="https://evil.x.io/">www.bank-example.com.x.io</a>{}<span style="display:inline-block;margin-top:-20px;margin-left:170px;width:40px;height:20px;background:#fff"></span>"##,
            "<div></div>".repeat(4)
        );
        assert!(anchors(&padded).unwrap()[0].overlapped, "empty boxes hid the link from the cover");
        assert_eq!(found(&padded), Some(("bank-example.com".to_owned(), "evil.x.io".to_owned())));
        let many = padded.replace(&"<div></div>".repeat(4), &"<div></div>".repeat(40)).replace("margin-top:-20px;margin-left:170px", "margin-left:-40px");
        assert!(anchors(&many).unwrap()[0].overlapped, "forty empty boxes hid the link from the cover");
        // The same boxes with a pull sideways only, which is near enough to reach.
        let beside = padded.replace("margin-top:-20px;margin-left:170px", "margin-left:-40px");
        assert!(beside.contains("margin-left:-40px") && anchors(&beside).unwrap()[0].overlapped, "empty boxes hid the link from a cover pulled sideways");
        // A paragraph between them is a line and more of room. A pull upwards reaches the link
        // only if it is as high as that.
        let above = padded.replace(&"<div></div>".repeat(4), &format!("<p>{}</p>", "word ".repeat(60)));
        assert!(!anchors(&above).unwrap()[0].overlapped, "a pull of 20 upwards reached over a paragraph");
        // Pictures of one pixel take a pixel each: four of them put nothing out of reach.
        let pixels = r#"<img width="1" height="1" src="https://t.x.io/p.gif">"#.repeat(4);
        let dotted = format!(
            r##"<a href="https://evil.x.io/">www.bank-example.com.x.io</a>{}{pixels}<span style="display:inline-block;margin-left:-44px;width:44px;height:20px;background:#fff"></span>"##,
            "word ".repeat(100)
        );
        assert!(!anchors(&dotted).unwrap()[0].overlapped, "a pull of 44 reached over a hundred words");
        let dotted = dotted.replace(&"word ".repeat(100), "");
        assert!(anchors(&dotted).unwrap()[0].overlapped, "four pictures of one pixel hid the link from the cover");
        assert_eq!(found(&dotted), Some(("bank-example.com".to_owned(), "evil.x.io".to_owned())));
        // A pulled box that paints nothing itself hides the link by what is in it: a box that
        // paints, a picture, or letters. So does one whose border paints.
        let wrapped = |inside: &str| page(&format!(r#"<span style="display:inline-block;margin-left:-40px">{inside}</span>"#));
        for inside in [
            r##"<span style="display:inline-block;width:40px;height:20px;background:#fff"></span>"##,
            r##"<img width="40" height="20" src="cid:white">"##,
            r##"<span style="color:#ffffff">&#9608;&#9608;&#9608;&#9608;&#9608;</span>"##,
            r##"<span><b><span style="display:inline-block;width:40px;height:20px;background-color:#ffffff"></span></b></span>"##,
        ] {
            let html = wrapped(inside);
            assert!(anchors(&html).unwrap()[0].overlapped, "{inside}");
            assert_eq!(found(&html), Some(("bank-example.com".to_owned(), "evil.x.io".to_owned())), "{inside}");
        }
        // As the stored copy writes a border: its width, at most 32, and its colour.
        let edged = page(r##"<span style="display:inline-block;margin-left:-32px;border-left:32 #ffffff;height:20px"></span>"##);
        assert!(anchors(&edged).unwrap()[0].overlapped, "a border paints");
        assert!(found(&edged).is_some());
        // With nothing in it, or nothing that paints, it hides nothing; and what paints after it has closed is not in it.
        for inside in ["", " ", "&nbsp;", r#"<span style="display:inline-block;width:40px;height:20px"></span>"#] {
            let html = wrapped(inside);
            assert!(!anchors(&html).unwrap()[0].overlapped, "{inside:?}");
            assert_eq!(found(&html), None, "{inside:?}");
        }
        let after = format!("{}{}", wrapped(""), r##"<p style="background:#eeeeee">Painted, and not pulled</p>"##);
        assert!(!anchors(&after).unwrap()[0].overlapped);
        // Names of sites on a country's ending, with another site's name after them.
        for (brand, words) in [("paypal.de", "paypal.de.x.io"), ("amazon.de", "www.amazon.de.x.io"), ("du.ae", "du.ae.x.io"), ("absher.sa", "absher.sa.x.io"), ("mail.ru", "mail.ru.x.io"), ("web.de", "web.de.x.io")] {
            let html = format!(r#"<a href="https://evil.x.io/">{words}</a>{cover}"#);
            assert_eq!(found(&html), Some((brand.to_owned(), "evil.x.io".to_owned())), "{words}");
            assert_eq!(found(&html.replace(cover, "")), None, "{words}, not covered");
        }
        // An honest site with a hyphen after `info`, and something painted three paragraphs on
        // with a small margin of its own: nothing reaches the link, and its name has no front.
        let far = r##"<p><a href="https://secure.info-center.com/">secure.info-center.com</a></p><p>One</p><p>Two</p><p>Three</p><div style="margin-top:-10px;background:#eeeeee;height:30px">Footer</div>"##;
        assert!(!anchors(far).unwrap()[0].overlapped, "a small pull three paragraphs on reached the link");
        assert_eq!(found(far), None);
        assert_eq!(super::super::fronts_of_names("secure.info-center.com"), "");
        assert_eq!(found(&format!(r#"<a href="https://secure.info-center.com/">secure.info-center.com</a>{cover}"#)), None);
        // A second link on a line between the first and the cover hides nothing: a cover
        // pulled up over both lines reaches both, and one pulled less reaches the nearer only.
        let decoy = r##"<a href="https://evil.x.io/">www.bank-example.com.x.io</a><br><br><a href="https://evil.x.io/x">.</a><span style="display:inline-block;margin-top:-40px;width:300px;height:60px;background:#fff"></span>"##;
        let both = anchors(decoy).unwrap();
        assert_eq!((both[0].overlapped, both[1].overlapped), (true, true));
        assert_eq!(found(decoy), Some(("bank-example.com".to_owned(), "evil.x.io".to_owned())));
        // What the page draws is what is reckoned with. Each of these is laid out as the pane
        // lays it out, and wherever the cover is drawn over the words of the link, the link is
        // known as covered: a cover at the end of a long paragraph pulled back up to its first
        // line, cells side by side between the link and a cover pulled up past them, lines one
        // pixel high, letters one pixel wide or drawn over each other, a picture with only a
        // height, and a box no wider than its `max-width`.
        let cover_of = |pull: &str| format!(r##"<div style="{pull};width:300px;height:26px;background:#ffffff"></div>"##);
        let inline = r##"<span style="display:inline-block;margin-left:-60px;width:60px;height:20px;background:#ffffff"></span>"##;
        let cells = |n: usize| format!(r#"<table cellpadding="0" cellspacing="0"><tr>{}</tr></table>"#, r#"<td width="150" height="300" style="width:150px;height:300px">&nbsp;</td>"#.repeat(n));
        let shapes = [
            // The paragraph ends 240 to 300 under the line of the link, by the font of the
            // machine: a cover as high as 400, pulled up by its own height, reaches from its
            // end to past its first line on every one of them.
            ("a long paragraph", format!(r##"{} <div style="margin-top:-400px;width:300px;height:400px;background:#ffffff"></div>"##, "word ".repeat(200))),
            ("two cells side by side", format!("{}{}", cells(2), cover_of("margin-top:-330px"))),
            ("four cells side by side", format!("{}{}", cells(4), cover_of("margin-top:-330px"))),
            // Twenty lines of one pixel are boxes of that height. A line break in a cell
            // whose lines are 20 high is a line of 20, whatever the span around it says.
            ("lines one pixel high", format!("{}{}", r#"<div style="height:1px;font-size:1px;line-height:1px"></div>"#.repeat(20), cover_of("margin-top:-40px"))),
            // Forty letters at one pixel are some 30 wide, and the cover is pulled back 60.
            ("letters one pixel wide", format!(r#"<span style="font-size:1px">{}</span>{inline}"#, "w".repeat(40))),
            // Six letters, each drawn 6 nearer the one before it, are some 40 wide. They are
            // a box of their own: the space between letters is that of the run they are in.
            ("letters over each other", format!(r#"<span style="display:inline-block;letter-spacing:-6px">{}</span>{inline}"#, "w".repeat(6))),
            ("a picture with only a height", r##"<img height="20" src="cid:none"><span style="display:inline-block;margin-left:-60px;width:60px;height:20px;background:#ffffff"></span>"##.to_owned()),
            ("a box no wider than its max-width", r##"<span style="display:inline-block;width:400px;max-width:4px;height:20px"></span><span style="display:inline-block;margin-left:-60px;width:60px;height:20px;background:#ffffff"></span>"##.to_owned()),
        ];
        let mut missed = Vec::new();
        for (what, after) in &shapes {
            let html = page(after);
            let row = &rows(layout(&html).unwrap())[0];
            let all = items(row);
            let link = all.iter().find(|i| i.kind == 6 && i.label == "www.bank-example.com.x.io").unwrap_or_else(|| panic!("{what}: the link is on the page"));
            // The painted boxes that are no link, as the pane draws them at this width.
            let over = all.iter().any(|i| {
                i.kind == 0 && i.link.is_empty() && i.w >= 20. && i.w <= 300.5 && i.h >= 13.5 && i.h <= 400.5 && i.x < link.x + link.w && link.x < i.x + i.w && i.y < link.y + link.h && link.y < i.y + i.h
            });
            let known = anchors(&html).unwrap()[0].overlapped;
            // The fixture has to do what it is there for: a shape whose cover is drawn
            // elsewhere would pass whatever the check made of it.
            let boxes: Vec<String> = all.iter().filter(|i| i.kind == 0 && i.link.is_empty()).map(|i| format!("{}x{} at {},{}", i.w, i.h, i.x, i.y)).collect();
            // Every shape is tried before any is complained of.
            if !over {
                missed.push(format!("{what}: the fixture does not cover the link, which is {}x{} at {},{}; the boxes are {boxes:?}", link.w, link.h, link.x, link.y));
            } else if !known {
                missed.push(format!("{what}: the cover is drawn over the link, and the link is not known as covered"));
            } else if found(&html) != Some(("bank-example.com".to_owned(), "evil.x.io".to_owned())) {
                missed.push(format!("{what}: the covered link is read as {:?}", found(&html)));
            }
        }
        assert!(missed.is_empty(), "{missed:#?}");
        // Honest mail: a site with a hyphen in its name, words after it, and a badge further
        // down with a small margin of its own that is drawn nowhere near the link.
        let badge = r##"<p>Visit <a href="https://shop.net-a-porter.com/">shop.net-a-porter.com</a> for the new season.</p><p>One</p><p>Two</p><p>Three</p><div style="margin-top:-6px;margin-left:200px;width:60px;height:18px;background:#cc0000;color:#ffffff">NEW</div>"##;
        assert!(!anchors(badge).unwrap()[0].overlapped, "a badge three paragraphs down is over the link");
        assert_eq!(found(badge), None);
        // A newsletter with painted boxes pulled over each other elsewhere, and links of every honest shape.
        let letter = format!(
            r##"<table width="100%"><tr><td style="padding:20px"><p>Read on <a href="https://console.aws.amazon.com/">console.aws.amazon.com</a>, <a href="https://secure.info-center.com/">secure.info-center.com</a> and <a href="https://shop.net-a-porter.com/">shop.net-a-porter.com</a>.</p>{}</td></tr><tr><td style="background:#222222;padding:30px"><div style="margin-top:-12px;background:#444444;height:40px;color:#ffffff">Footer</div><div style="margin:-8px 0 0 -4px;border:2px solid #666666;height:20px"></div></td></tr></table>"##,
            "<p>News of the week, in a paragraph of its own.</p>".repeat(6)
        );
        let honest = anchors(&letter).unwrap();
        assert_eq!(honest.iter().map(|a| a.overlapped).collect::<Vec<_>>(), [false, false, false]);
        assert_eq!(found(&letter), None);
        assert_eq!(super::super::fronts_of_names("www.bank-example.com.x.io"), "bank-example.com ");
        assert_eq!(super::super::fronts_of_names("https://www.bank-example.com.x.io/login"), "bank-example.com ");
        // Nothing pulled: the link is read as it stands, and it names the site it leads to.
        let plain = page(r##"<span style="display:inline-block;width:40px;height:20px;background-color:#ffffff"></span>"##);
        assert!(!anchors(&plain).unwrap()[0].overlapped);
        assert_eq!(found(&plain), None);
        // A pulled box beside an honest link is no warning.
        let honest = format!(r#"<a href="https://www.bank-example.com/">www.bank-example.com</a>{cover}"#);
        assert!(anchors(&honest).unwrap()[0].overlapped);
        assert_eq!(found(&honest), None);
    }

    #[test]
    fn fourteenth_02_the_check_reads_a_right_to_left_link_in_the_order_it_is_drawn_too() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        // A Hebrew mark, and an Arabic-Indic digit: a letter and a number that run from right to left.
        for words in ["x.io/\u{5f3}www.bank-example.com", "x.io/\u{660}www.bank-example.com"] {
            let html = format!(r#"<table><tr><td style="font-size:16px"><a href="https://x.io/" dir="rtl" style="text-align:left">{words}</a></td></tr></table><img src="https://cdn.x.io/a.png" width="40" height="20">"#);
            let copy = crate::provider::mime::picture_html(&html);
            let row = &rows(layout(&copy).unwrap())[0];
            let (map, _) = mapped(row.doc).expect("the message is shown");
            // The line as it is drawn, its letters from left to right.
            let drawn = map.drawn().into_iter().find(|line| line.contains("bank-example")).expect("the link is drawn");
            assert!(drawn.contains("www.bank-example.com") && drawn.contains("x.io"), "{drawn:?}");
            // Whichever order that is here, the other site is read in it, as it is in the order written.
            for reading in [words, drawn.as_str()] {
                let found = super::super::link_text_mismatch("x.io".into(), reading, None).unwrap_or_else(|| panic!("no warning for {reading:?}"));
                assert_eq!(found.shown, "www.bank-example.com", "{reading:?}");
            }
            let found = super::super::shown_link_mismatch(&copy, None).expect("the page is not warned of");
            assert_eq!((found.shown.as_str(), found.target.as_str()), ("www.bank-example.com", "x.io"));
        }
    }

    #[test]
    fn thirteenth_05_two_links_to_one_address_are_each_called_by_their_own_words() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let html = r#"<div style="font-size:16px"><a href="https://x.test/shop" style="display:block;background:#123456;padding:10px;color:#ffffff">Shop now</a><a href="https://x.test/shop" style="display:block;background:#654321;padding:10px;color:#ffffff">Read the story</a><p>Or <a href="https://x.test/shop">look around</a> first.</p></div>"#;
        let row = &rows(layout(html).unwrap())[0];
        let boxes: Vec<String> = items(row).into_iter().filter(|i| i.kind == 0 && !i.link.is_empty()).map(|i| i.label.to_string()).collect();
        // Each box is told by the words in it, and not by all the words that lead where it leads.
        assert_eq!(boxes, ["Shop now", "Read the story"]);
        // The parser says which link each run of words and each box is.
        let (tree, leaves) = tree::parse(html).unwrap();
        let said: Vec<&str> = tree.anchors.iter().map(|anchor| anchor.words.trim()).collect();
        assert_eq!(said, ["Shop now", "Read the story", "look around"]);
        let of = |words: &str| leaves.iter().find(|leaf| leaf.label.contains(words)).map(|leaf| leaf.anchor);
        assert_eq!((of("Shop now"), of("Read the story")), (Some(1), Some(2)));
        // A run with words outside the link is no one link.
        assert_eq!(of("look around"), Some(0));
        let mut linked = Vec::new();
        fn walk(nodes: &[tree::Node], out: &mut Vec<usize>) {
            for node in nodes {
                if let tree::Node::Box(el) = node {
                    if el.anchor > 0 {
                        out.push(el.anchor);
                    }
                    walk(&el.children, out);
                }
            }
        }
        walk(&tree.root.children, &mut linked);
        assert_eq!(linked, [1, 2]);
    }

    #[test]
    fn tenth_13_the_links_of_a_run_are_found_once_for_a_width() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let row = &rows(layout(r#"<table><tr><td style="font-size:14px;line-height:20px">Read <a href="https://shop.example.test/terms">the terms</a> first.</td></tr></table>"#).unwrap())[0];
        let kept = || SCREEN.with(|screen| screen.borrow().shown.back().unwrap().1.told.borrow().len());
        let told = |page: &crate::MailPage| page.items.iter().filter(|i| i.kind == 6).map(|i| (i.x, i.y, i.w, i.h)).collect::<Vec<_>>();
        assert_eq!(kept(), 1);
        let first = told(&row.page);
        // Painted again at the same width: the same places, and nothing found again.
        let again = page(row.doc);
        assert_eq!((told(&again), kept()), (first, 1));
    }

    #[test]
    fn ninth_05_a_blocked_picture_of_unknown_height_leaves_no_hole() {
        i_slint_backend_testing::init_no_event_loop();
        SCREEN.with(|screen| screen.borrow_mut().width = 680.);
        let html = r#"<div style="font-size:16px;line-height:22px"><p>Above it</p><img src="https://hole.example.test/a.png" width="600"><p>Below it</p></div>"#;
        // Blocked: the picture will not come, and keeps no room.
        expect_pictures(false);
        let blocked = rows(layout(html).unwrap());
        // What is left is the margins of the paragraphs and the empty line
        // the picture was on: 16 and 22 and 16.
        assert!((gap(&blocked[0]) - 54.).abs() <= 4., "{} px between the paragraphs", gap(&blocked[0]));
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

/// A newsletter of the kind a social network sends, as its markup comes:
/// no doctype, preheaders hidden four ways, a column 600 wide in the
/// middle of the page, a cell that centres its text around a table of
/// paragraphs, padding, and a foot of two columns that a narrow pane
/// stacks. Every name and address in it is made up.
#[cfg(test)]
pub(crate) const SOCIAL: &str = r##"<html><head><title>Changes to message requests</title><style>
.pre{display:none!important;mso-hide:all}
.foot{font-family:Helvetica,Arial,sans-serif;font-size:12px;line-height:16px;color:#65676b}
@media only screen and (max-width:620px){.col{display:block!important;width:100%!important}}
</style></head><body style="margin:0;padding:0" bgcolor="#ffffff">
<div class="pre">Preview one: your requests are moving</div>
<div style="max-width:0;overflow:hidden">Preview two: hidden by its box</div>
<span style="color:#ffffff;font-size:1px;line-height:1px">Preview three: hidden by its colour</span>
<div style="mso-hide:all;font-size:1px;line-height:1px">Preview four: hidden from Word</div>
<center>
<table width="600" align="center" cellpadding="0" cellspacing="0" bgcolor="#ffffff" style="max-width:600px">
<tr><td style="padding:24px 32px 8px 32px"><h1 style="font-family:Helvetica,Arial,sans-serif;font-size:24px;line-height:28px;margin:0;color:#1c1e21">Changes to message requests</h1></td></tr>
<tr><td style="padding:8px 32px 16px 32px;text-align:center"><table width="100%" cellpadding="0" cellspacing="0">
<tr><td style="font-family:Helvetica,Arial,sans-serif;font-size:15px;line-height:21px;color:#1c1e21;padding-bottom:12px">Hi Sam, message requests now live in one place.</td></tr>
<tr><td style="font-family:Helvetica,Arial,sans-serif;font-size:15px;line-height:21px;color:#1c1e21">Chats about listings move to the market tab next month.</td></tr>
</table></td></tr>
<tr><td style="padding:16px 32px;border-top:1px solid #dadde1"><table width="100%" cellpadding="0" cellspacing="0"><tr>
<td class="col foot" width="50%" valign="top">Example Social, 1 Placeholder Way</td>
<td class="col foot" width="50%" valign="top">Sent to sam at example.test</td>
</tr></table></td></tr>
</table></center></body></html>"##;

/// A newsletter of the kind a games shop sends: made for a dark page, no
/// doctype, a hero with a picture behind it that covers it, headings in
/// capitals, and a foot inside a bold cell and a `<b>` that a table in a
/// quirks document does not hand down. Every name in it is made up.
#[cfg(test)]
pub(crate) const GAMES: &str = r##"<html><head><style>
.h{font-family:Arial,Helvetica,sans-serif;text-transform:uppercase;font-weight:bold;letter-spacing:2px;color:#ffffff}
@media (max-width:600px){.half{display:block!important;width:100%!important}}
</style></head><body bgcolor="#171a21" style="margin:0;padding:0">
<div style="display:none;font-size:1px;color:#171a21;line-height:1px;max-height:0;max-width:0;opacity:0;overflow:hidden;mso-hide:all">Your year of play is ready</div>
<table width="100%" cellpadding="0" cellspacing="0" bgcolor="#171a21"><tr><td align="center">
<table width="600" cellpadding="0" cellspacing="0" bgcolor="#1b2838" style="max-width:600px">
<tr><td bgcolor="#2a475e" height="220" valign="middle" style="background-image:url(https://img.example.test/replay-hero.png);background-size:cover;background-position:center;padding:40px 30px"><div class="h" style="font-size:36px;line-height:40px">Your replay 2026 is here</div></td></tr>
<tr><td style="padding:30px;color:#c7d5e0;font-family:Arial,Helvetica,sans-serif;font-size:16px;line-height:24px">Hello Player One, see what you played this year.</td></tr>
<tr><td style="padding:20px 30px;font-weight:bold"><b><table width="100%" cellpadding="0" cellspacing="0"><tr>
<td class="half" width="50%" valign="top" style="color:#8f98a0;font-family:Arial,Helvetica,sans-serif;font-size:12px;line-height:18px">Example Games Corp, PO Box 0000</td>
<td class="half" width="50%" valign="top" style="color:#8f98a0;font-family:Arial,Helvetica,sans-serif;font-size:12px;line-height:18px">You get this as player one</td>
</tr></table></b></td></tr>
</table></td></tr></table></body></html>"##;

/// Round 20: a newsletter is shown as a browser shows it. Each test reads
/// the message the way it comes in: through the sanitizer, then the page.
#[cfg(test)]
mod twentieth {
    use super::*;

    pub(super) fn rgb(c: slint::Color) -> u32 {
        c.as_argb_encoded() & 0xffffff
    }

    /// A thread of tests has one platform, set up once however many
    /// pages the test lays out.
    pub(super) fn ready() {
        thread_local! {
            static READY: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
        }
        if !READY.with(|ready| ready.replace(true)) {
            i_slint_backend_testing::init_no_event_loop();
        }
    }

    /// The row of a message in a pane of this width.
    pub(super) fn row_at(html: &str, width: f32) -> crate::BodyBlock {
        ready();
        SCREEN.with(|screen| screen.borrow_mut().width = width);
        expect_pictures(true);
        let copy = crate::provider::mime::picture_html(html);
        rows(layout(&copy).expect("the message is laid out")).remove(0)
    }

    pub(super) fn text(shown: &[crate::MailItem], says: &str) -> crate::MailItem {
        shown
            .iter()
            .find(|i| (i.kind == 1 || i.kind == 2) && i.label.contains(says))
            .unwrap_or_else(|| panic!("no text says {says:?}"))
            .clone()
    }

    #[test]
    fn twentieth_01_a_hidden_preheader_is_not_laid_out_and_takes_no_room() {
        for (name, html, hidden) in [("social", SOCIAL, "Preview"), ("games", GAMES, "year of play")] {
            let shown = items(&row_at(html, 900.));
            let said: Vec<String> = shown.iter().filter(|i| i.label.contains(hidden)).map(|i| i.label.to_string()).collect();
            assert!(said.is_empty(), "{name}: a preheader is on the page: {said:?}");
        }
        // Nothing of them is left above the column: its heading starts
        // under the padding of its cell, 24 pixels from the top.
        let shown = items(&row_at(SOCIAL, 900.));
        let heading = text(&shown, "Changes to message requests");
        assert!((20. ..=30.).contains(&heading.y), "the heading is at {}", heading.y);
        // Each way of hiding alone, and the ways that hide nothing.
        let page = |style: &str| {
            let html = format!(
                r##"<html><body bgcolor="#ffffff"><div style="{style}">Hidden words</div><p style="font-size:14px">Shown words</p></body></html>"##
            );
            let (_, leaves) = tree::parse(&crate::provider::mime::picture_html(&html)).expect("the page is laid out");
            leaves.iter().any(|leaf| leaf.label.contains("Hidden words"))
        };
        for style in [
            "display:none",
            "max-height:0;overflow:hidden",
            "max-width:0;overflow:hidden",
            "width:0;overflow:hidden",
            "font-size:0;line-height:0",
            "opacity:0",
            "visibility:hidden",
            "color:#ffffff;font-size:1px;line-height:1px",
            "color:#fefefe;font-size:2px",
            "mso-hide:all;font-size:1px",
            "mso-hide:all;color:#ffffff",
        ] {
            assert!(!page(style), "{style:?} hides its text");
        }
        // Word hides what says `mso-hide`. A browser does not, and what a
        // browser shows is not taken away: one sign alone hides nothing.
        for style in ["mso-hide:all", "font-size:1px", "line-height:1px", "color:#ffffff;font-size:14px", "overflow:hidden", "max-height:0"] {
            assert!(page(style), "{style:?} alone hides nothing");
        }
    }

    #[test]
    fn twentieth_02_the_doctype_says_how_a_table_takes_its_text() {
        use css::Mode;
        for (doctype, mode) in [
            ("", Mode::Quirks),
            ("<html>", Mode::Quirks),
            ("<!DOCTYPE html>", Mode::NoQuirks),
            ("\u{feff}  <!-- kept --><?xml version=\"1.0\"?>\n<!doctype HTML>", Mode::NoQuirks),
            ("<!DOCTYPE html SYSTEM \"about:legacy-compat\">", Mode::NoQuirks),
            ("<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Strict//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-strict.dtd\">", Mode::NoQuirks),
            ("<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">", Mode::Limited),
            ("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\" \"http://www.w3.org/TR/html4/loose.dtd\">", Mode::Limited),
            ("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 4.01 Transitional//EN\">", Mode::Quirks),
            ("<!DOCTYPE HTML PUBLIC \"-//W3C//DTD HTML 3.2 Final//EN\">", Mode::Quirks),
            ("<!DOCTYPE HTML PUBLIC '-//IETF//DTD HTML//EN'>", Mode::Quirks),
            ("<!DOCTYPE note>", Mode::Quirks),
            ("<!DOCTYPE html PUBLIC>", Mode::Quirks),
            ("<!DOCTYPE html public >", Mode::Quirks),
            ("<!DOCTYPE html SYSTEM>", Mode::Quirks),
            ("<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Strict//EN>", Mode::Quirks),
            ("<!DOCTYPE html bogus>", Mode::Quirks),
            ("<!DOCTYPE", Mode::Quirks),
        ] {
            assert_eq!(css::mode(&format!("{doctype}<body><table><tr><td>x</td></tr></table></body>")), mode, "{doctype:?}");
        }
        // Only a whole document with a table is marked: a piece of markup
        // is shown by the rules of the page that shows it.
        assert!(quirky(SOCIAL) && quirky(GAMES));
        assert!(!quirky(&format!("<!DOCTYPE html>{SOCIAL}")));
        assert!(!quirky("<table><tr><td>A piece of markup</td></tr></table>"));
        assert!(!quirky("<html><body><p>No table</p></body></html>"));
        assert!(crate::provider::mime::picture_html(SOCIAL).contains(r#"<span data-reader="!quirks:1"></span>"#));
        // A sender's rule for an element named `quirks` is not that mark, and no rule is stored under its key.
        let forged = crate::provider::mime::picture_html("<!DOCTYPE html><html><head><style>quirks{color:#ff0000} table{color:#00ff00}</style></head><body><table><tr><td>x</td></tr></table></body></html>");
        assert!(!forged.contains("!quirks"), "{forged}");
        assert!(!tree::prelude(&forged).0.contains_key("!quirks"));
        assert!(!crate::provider::mime::picture_html(&format!("<!DOCTYPE html>{SOCIAL}")).contains("quirks"));
    }

    #[test]
    fn twentieth_03_a_table_in_a_quirks_document_starts_its_text_over() {
        // The cell around the paragraphs centres its text. Without a
        // doctype the table inside it does not take that: the paragraphs
        // start at the left edge of the column, inside its padding.
        let shown = items(&row_at(SOCIAL, 900.));
        for says in ["Hi Sam", "Chats about listings"] {
            let paragraph = text(&shown, says);
            assert_eq!(paragraph.align, 0, "{says:?} is not centred");
            assert!((paragraph.x - 182.).abs() <= 2., "{says:?} starts at {}", paragraph.x);
        }
        // With a doctype the same markup is centred, as in a browser.
        let standard = items(&row_at(&format!("<!DOCTYPE html>{SOCIAL}"), 900.));
        // A run that fits on one line is a word on a line that is centred: it is in the
        // middle of the column, which runs from 182 to 718, and is not told as centred text.
        let centred = text(&standard, "Hi Sam");
        assert!(((centred.x + centred.w / 2.) - 450.).abs() <= 3. && centred.x > 200., "by the standard the table takes the alignment: the words are {} wide at {}", centred.w, centred.x);
        // The foot is in a bold cell and in a `<b>`. Neither reaches into
        // the table, and its own cells say nothing of weight.
        let shown = items(&row_at(GAMES, 900.));
        for says in ["Example Games Corp", "You get this as player one"] {
            let foot = text(&shown, says);
            assert!(foot.weight < 600, "{says:?} is drawn at {}", foot.weight);
            assert_eq!(foot.kind, 1, "{says:?} carries no markup");
            assert_eq!(foot.size, 12.);
        }
        let standard = items(&row_at(&format!("<!DOCTYPE html>{GAMES}"), 900.));
        assert!(text(&standard, "Example Games Corp").weight >= 700, "by the standard the foot is bold");
        // Bold markup is open again after the table.
        let html = r#"<html><body><b>Before <table><tr><td>Inside</td></tr></table> after</b></body></html>"#;
        let (_, leaves) = tree::parse(&crate::provider::mime::picture_html(html)).unwrap();
        let leaf = |says: &str| leaves.iter().find(|l| l.label.contains(says)).unwrap_or_else(|| panic!("no {says:?}"));
        assert!(leaf("Before").text.contains("**") && leaf("after").text.contains("**"), "{:?} {:?}", leaf("Before").text, leaf("after").text);
        assert_eq!(leaf("Inside").text, "Inside");
    }

    #[test]
    fn twentieth_04_a_column_of_fixed_width_is_as_wide_as_it_says_in_the_middle_of_the_pane() {
        for (pane, left) in [(900., 150.), (1200., 300.)] {
            let shown = items(&row_at(SOCIAL, pane));
            // Its padding insets the text: 32 from the edge of the column.
            let heading = text(&shown, "Changes to message requests");
            assert!((heading.x - (left + 32.)).abs() <= 2., "{pane} wide: the heading starts at {}", heading.x);
            let reach = shown.iter().filter(|i| i.kind == 1 || i.kind == 2).map(|i| i.x + i.w).fold(0f32, f32::max);
            assert!(reach <= left + 600. - 32. + 1., "{pane} wide: text reaches {reach}");
            let shown = items(&row_at(GAMES, pane));
            let column = shown.iter().find(|i| i.kind == 0 && rgb(i.background) == 0x1b2838).expect("the column is painted");
            assert!((column.x - left).abs() <= 1. && (column.w - 600.).abs() <= 1., "{pane} wide: the column is {} wide at {}", column.w, column.x);
            let body = text(&shown, "Hello Player One");
            assert!((body.x - (left + 30.)).abs() <= 2., "{pane} wide: the text starts at {}", body.x);
        }
    }

    #[test]
    fn twentieth_05_two_columns_stand_side_by_side_until_a_rule_for_narrow_panes_stacks_them() {
        for (html, first, second) in [
            (SOCIAL, "Example Social", "Sent to sam"),
            (GAMES, "Example Games Corp", "You get this as player one"),
        ] {
            let shown = items(&row_at(html, 900.));
            let (a, b) = (text(&shown, first), text(&shown, second));
            assert!((a.y - b.y).abs() <= 1., "{first:?} at {} and {second:?} at {}", a.y, b.y);
            assert!(b.x - a.x >= 250., "{second:?} starts {} after {first:?}", b.x - a.x);
            // A pane no wider than the rule says: one under the other.
            let shown = items(&row_at(html, 560.));
            let (a, b) = (text(&shown, first), text(&shown, second));
            assert!(b.y >= a.y + a.h - 1., "{second:?} at {} is not under {first:?} at {} and {} high", b.y, a.y, a.h);
            assert!((a.x - b.x).abs() <= 2., "stacked, they start together: {} and {}", a.x, b.x);
            // The same message without the rule keeps its columns there,
            // and is shown smaller to fit.
            let plain = html.replace("@media", "@media print and");
            let shown = items(&row_at(&plain, 560.));
            let (a, b) = (text(&shown, first), text(&shown, second));
            assert!((a.y - b.y).abs() <= 1. && b.x - a.x >= 100., "without a rule the columns stay: {},{} and {},{}", a.x, a.y, b.x, b.y);
        }
    }

    #[test]
    fn twentieth_05_a_link_is_judged_by_what_a_narrow_pane_shows_of_it_too() {
        let html = r#"<html><head><style>.n{display:none} @media (max-width:600px){.w{display:none!important}.n{display:inline!important}}</style></head><body><p style="font-size:14px"><a href="https://login.evil-example.test/x"><span class="w">Open the page</span><span class="n">https://signin.bank-example.test/</span></a></p></body></html>"#;
        let copy = crate::provider::mime::picture_html(html);
        let links = anchors(&copy).expect("the page is laid out");
        // The wide page and the narrow one: each says something else.
        assert_eq!(links.len(), 2, "{links:?}");
        assert!(links[0].words.contains("Open the page") && !links[0].words.contains("bank-example"), "{:?}", links[0].words);
        assert!(links[1].words.contains("signin.bank-example.test") && !links[1].words.contains("Open"), "{:?}", links[1].words);
        // And the narrow pane does show the other words.
        let shown = items(&row_at(html, 500.));
        assert!(shown.iter().any(|i| i.label.contains("signin.bank-example.test")), "the narrow page is not shown");
        let shown = items(&row_at(html, 900.));
        assert!(shown.iter().any(|i| i.label.contains("Open the page")) && !shown.iter().any(|i| i.label.contains("bank-example")));
        // A message with no such rule is read once, as before.
        let plain = crate::provider::mime::picture_html(r#"<p style="font-size:14px"><a href="https://shop.example.test/">The shop</a></p>"#);
        assert_eq!(anchors(&plain).map(|links| links.len()), Some(1));
    }

    #[test]
    fn twentieth_06_a_hero_has_its_picture_behind_it_and_its_colour_until_then() {
        ready();
        SCREEN.with(|screen| screen.borrow_mut().width = 900.);
        expect_pictures(true);
        let blocks = layout(&crate::provider::mime::picture_html(GAMES)).expect("the message is laid out");
        assert!(blocks.iter().any(|b| b.style.is_backdrop && b.src == "https://img.example.test/replay-hero.png"), "the picture is a leaf the policy decides about");
        let hero = |row: &crate::BodyBlock| items(row).into_iter().find(|i| i.kind == 0 && rgb(i.background) == 0x2a475e).expect("the hero is painted");
        // Not there yet, or blocked: the colour of the cell.
        let waiting = hero(&rows(blocks.clone())[0]);
        assert_eq!(waiting.backdrop.size().width, 0);
        assert!(waiting.h >= 220. && (waiting.w - 600.).abs() <= 1., "{}x{}", waiting.w, waiting.h);
        // Arrived: the picture covers the cell from its middle.
        let mut loaded = blocks;
        for block in loaded.iter_mut().filter(|b| !b.src.is_empty()) {
            let mut bytes = std::io::Cursor::new(Vec::new());
            image::RgbaImage::from_pixel(300, 100, image::Rgba([20, 90, 160, 255])).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            block.pixels = Some(CachedImage::new(bytes.get_ref()).unwrap());
        }
        let painted = hero(&rows(loaded)[0]);
        assert_eq!(painted.backdrop.size().width, 300);
        assert_eq!((painted.fit, painted.place), (1, 1), "the picture covers its box");
        // A gradient is painted as one, over the colour between its ends.
        let html = r#"<html><body><div style="background:linear-gradient(to right, #102030 0%, rgb(48, 64, 80) 100%);padding:20px;color:#ffffff">Banner</div><div style="background-image:linear-gradient(#000000,#222222);padding:20px;color:#ffffff">Second</div></body></html>"#;
        let shown = items(&row_at(html, 900.));
        let banner = shown.iter().find(|i| i.kind == 0 && i.sweep == 2).expect("a gradient to the right");
        assert_eq!((rgb(banner.shade_a), rgb(banner.shade_b), rgb(banner.background)), (0x102030, 0x304050, 0x203040));
        let second = shown.iter().find(|i| i.kind == 0 && i.sweep == 1).expect("a gradient downwards");
        assert_eq!((rgb(second.shade_a), rgb(second.shade_b)), (0, 0x222222));
    }

    #[test]
    fn twentieth_07_a_heading_is_in_capitals_bold_and_spaced_as_written() {
        let shown = items(&row_at(GAMES, 900.));
        let heading = text(&shown, "YOUR REPLAY 2026 IS HERE");
        assert!(heading.weight >= 700, "{}", heading.weight);
        assert_eq!((heading.size, heading.tracking), (36., 2.));
        assert!(!shown.iter().any(|i| i.label.contains("Your replay")), "the heading is not in capitals");
        let shown = items(&row_at(SOCIAL, 900.));
        let heading = text(&shown, "Changes to message requests");
        assert!(heading.weight >= 700 && heading.size == 24., "{} at {}", heading.weight, heading.size);
    }

    #[test]
    fn twentieth_08_the_dark_theme_turns_a_light_message_dark_and_leaves_a_dark_one() {
        let row = row_at(SOCIAL, 900.);
        assert!(row.page.adapted, "the reader is told the colours were adapted");
        let shown = items(&row);
        let surfaces: Vec<&crate::MailItem> = shown.iter().filter(|i| i.kind == 0 && i.background.alpha() == 255).collect();
        assert!(surfaces.len() >= 3, "the body, the column and the line over the foot are painted");
        for surface in &surfaces {
            let dark = rgb(surface.background_dark);
            assert!(tree::luminance(dark) < 0.05, "#{:06x} is painted #{dark:06x} in the dark theme", rgb(surface.background));
        }
        // White is the reader's own dark paper: the column and the page
        // around it are one with the pane.
        for surface in surfaces.iter().filter(|i| rgb(i.background) == 0xffffff) {
            assert_eq!(rgb(surface.background_dark), tree::DARK_PAPER);
        }
        // In the light theme nothing changed.
        assert!(surfaces.iter().any(|i| rgb(i.background) == 0xffffff && i.w >= 899.), "the body is white in the light theme");
        for says in ["Changes to message requests", "Hi Sam", "Example Social"] {
            let run = text(&shown, says);
            let wanted = if run.size >= 24. { 3. } else { 4.5 };
            assert!(tree::contrast(rgb(run.adapted), tree::DARK_PAPER) >= wanted, "{says:?} is #{:06x} on the dark page", rgb(run.adapted));
            assert!(tree::contrast(rgb(run.light), 0xffffff) >= 4.5, "{says:?} is #{:06x} on white", rgb(run.light));
        }
        assert_eq!(rgb(text(&shown, "Hi Sam").light), 0x1c1e21, "the light theme paints the author's colour");
        // What the author painted is what the window paints when the
        // reader asks for the original colours.
        assert_eq!(rgb(text(&shown, "Hi Sam").dark), 0x1c1e21);
        // A message made for a dark page is left as it is.
        let row = row_at(GAMES, 900.);
        assert!(!row.page.adapted, "nothing of a dark message is adapted");
        for item in items(&row) {
            assert_eq!(item.background_dark, item.background);
            assert_eq!(item.adapted, item.dark);
            assert_eq!(item.link_adapted, item.link_dark);
        }
        // The rule itself.
        assert_eq!(tree::adapted(0xffffff), tree::DARK_PAPER);
        for kept in [0x000000, 0x171a21, 0x1b2838, 0x2a475e, 0x1877f2, 0xff6600, 0xd13438] {
            assert_eq!(tree::adapted(kept), kept, "#{kept:06x} stays");
        }
        for light in [0xf0f2f5, 0xe7f3ff, 0xfff4dd, 0xdadde1, 0xc0c0c0] {
            let dark = tree::adapted(light);
            assert!(tree::luminance(dark) < 0.08 && tree::luminance(dark) >= tree::luminance(tree::DARK_PAPER), "#{light:06x} becomes #{dark:06x}");
        }
        assert_eq!(tree::adapted_page(0xf0f2f5), tree::DARK_PAPER, "a grey page is the pane");
    }
}

/// A newsletter made for a dark page that ends in a white foot: a dark
/// hero with a picture behind it, dark copy, and a foot on white with a
/// link. Every name in it is made up.
#[cfg(test)]
pub(crate) const MIXED: &str = r##"<!DOCTYPE html><html><body bgcolor="#0b0e14" style="margin:0;padding:0">
<table width="600" align="center" cellpadding="0" cellspacing="0">
<tr><td bgcolor="#101820" height="200" style="background-image:url(https://img.example.test/night.png);background-size:cover;padding:30px;color:#ffffff;font-family:Arial,sans-serif;font-size:28px;line-height:32px">Night sale</td></tr>
<tr><td bgcolor="#141c26" style="padding:24px 30px;color:#c7d5e0;font-family:Arial,sans-serif;font-size:16px;line-height:24px">Everything dark is on offer this week.</td></tr>
<tr><td bgcolor="#ffffff" style="padding:20px 30px;color:#333333;font-family:Arial,sans-serif;font-size:12px;line-height:18px">Example Shop, 1 Placeholder Way. <a href="https://shop.example.test/out" style="color:#0645ad">Leave the list</a></td></tr>
</table></body></html>"##;

/// A newsletter composed as a games shop composes its review of a year:
/// a tall green hero with artwork behind it, a logo in the middle over a
/// line to the reader by name, a title of three lines in large capitals,
/// a few words under it, a button set in from the edges, and a foot of a
/// logo and words side by side. Every name in it is made up, and the
/// artwork is a picture that is never fetched here.
#[cfg(test)]
pub(crate) const REPLAY: &str = r##"<!DOCTYPE html><html><head><style>
.title{font-family:Arial,Helvetica,sans-serif;font-size:56px;line-height:60px;font-weight:bold;text-transform:uppercase;color:#ffffff;text-align:center}
@media (max-width:600px){.half{display:block!important;width:100%!important}}
</style></head><body bgcolor="#0f1a12" style="margin:0;padding:0">
<table width="100%" cellpadding="0" cellspacing="0" bgcolor="#0f1a12"><tr><td align="center">
<table width="600" cellpadding="0" cellspacing="0" style="max-width:600px">
<tr><td bgcolor="#1f7a3a" height="520" align="center" valign="top" style="background-image:url(https://img.example.test/replay-art.png);background-size:cover;background-position:top;padding:36px 40px 44px 40px">
<img src="https://img.example.test/logo.png" width="120" height="36" alt="Example Games">
<div style="font-family:Arial,Helvetica,sans-serif;font-size:18px;line-height:26px;color:#d7f5df;padding-top:28px;text-align:center">Player One, your year is ready</div>
<div class="title" style="padding-top:16px">Your<br>replay<br>2026</div>
<div style="font-family:Arial,Helvetica,sans-serif;font-size:16px;line-height:24px;color:#eafff0;padding:20px 60px 28px 60px;text-align:center">See the games you played most this year.</div>
<table cellpadding="0" cellspacing="0" align="center"><tr><td bgcolor="#0b3d1c" style="padding:14px 36px;border-radius:4px"><a href="https://games.example.test/replay" style="font-family:Arial,Helvetica,sans-serif;font-size:16px;line-height:20px;font-weight:bold;color:#ffffff;text-decoration:none;text-transform:uppercase;letter-spacing:1px">View your replay</a></td></tr></table>
</td></tr>
<tr><td bgcolor="#171d25" style="padding:24px 40px"><table width="100%" cellpadding="0" cellspacing="0"><tr>
<td class="half" width="140" valign="middle"><img src="https://img.example.test/logo-small.png" width="96" height="28" alt="Example Games small"></td>
<td class="half" valign="middle" style="font-family:Arial,Helvetica,sans-serif;font-size:12px;line-height:18px;color:#8f98a0">Example Games Corp, PO Box 0000.</td>
</tr></table></td></tr>
</table></td></tr></table></body></html>"##;

/// A notice of the kind a social network sends: a logo, a heading,
/// paragraphs set well apart with blue links inside their sentences, and
/// a foot in one column. Every name and address in it is made up.
#[cfg(test)]
pub(crate) const NOTICE: &str = r##"<!DOCTYPE html><html><body bgcolor="#ffffff" style="margin:0;padding:0">
<table width="600" align="center" cellpadding="0" cellspacing="0" style="max-width:600px">
<tr><td style="padding:24px 32px 0 32px"><img src="https://img.example.test/social-logo.png" width="40" height="40" alt="Example Social"></td></tr>
<tr><td style="padding:16px 32px 0 32px"><h1 style="font-family:Helvetica,Arial,sans-serif;font-size:24px;line-height:28px;margin:0;color:#1c1e21">Changes to message requests</h1></td></tr>
<tr><td style="padding:0 32px;font-family:Helvetica,Arial,sans-serif;font-size:15px;line-height:21px;color:#1c1e21">
<p style="margin:20px 0">Hi Sam, message requests from people you may know and from people you do not know now live in one place, so that nothing you would want to answer is out of sight. <a href="https://social.example.test/requests" style="color:#1877f2;text-decoration:none">See your requests</a> whenever you like.</p>
<p style="margin:20px 0">Chats about listings move to the market tab next month. <a href="https://social.example.test/market" style="color:#1877f2;text-decoration:none">Learn more</a></p>
</td></tr>
<tr><td style="padding:16px 32px 24px 32px;border-top:1px solid #dadde1;font-family:Helvetica,Arial,sans-serif;font-size:12px;line-height:16px;color:#65676b">
<div>Example Social, 1 Placeholder Way</div><div>This notice was sent to sam at example.test</div>
</td></tr>
</table></body></html>"##;

/// Round 21.
#[cfg(test)]
mod twenty_first {
    use super::twentieth::{ready, rgb, row_at, text};
    use super::*;

    pub(super) fn found(html: &str) -> Option<(String, String)> {
        super::super::shown_link_mismatch(html, None).map(|found| (found.shown, found.target))
    }

    fn png(width: u32, height: u32) -> CachedImage {
        let mut bytes = std::io::Cursor::new(Vec::new());
        image::RgbaImage::from_pixel(width, height, image::Rgba([20, 90, 60, 255])).write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        CachedImage::new(bytes.get_ref()).unwrap()
    }

    /// The surface painted behind the middle of an item: the last box
    /// painted before it that holds that point.
    pub(super) fn behind(shown: &[crate::MailItem], run: &crate::MailItem) -> crate::MailItem {
        let (x, y) = (run.x + run.w / 2., run.y + run.h / 2.);
        let at = shown.iter().position(|i| i == run).expect("the run is on the page");
        shown[..at]
            .iter()
            .filter(|i| i.kind == 0 && !i.junk_veil && i.background.alpha() == 255 && x >= i.x && x <= i.x + i.w && y >= i.y && y <= i.y + i.h)
            .last()
            .unwrap_or_else(|| panic!("nothing is painted behind {:?}", run.label))
            .clone()
    }

    /// A picture pulled over the end of a link that says only how wide
    /// it is, or only how high, or neither, has no shape until it has
    /// come. Laid out without one it took no room, covered nothing, and
    /// the link was cleared; the picture then loaded over the link.
    #[test]
    fn twenty_first_01_a_pulled_picture_of_unknown_shape_keeps_the_link_marked() {
        ready();
        let page = |after: &str| {
            format!(r##"<table><tr><td style="font-size:16px;line-height:20px">Visit <a href="https://evil.x.io/" style="color:#000000;text-decoration:none">www.bank-example.com.x.io</a>{after}</td></tr></table>"##)
        };
        for cover in [
            r#"<img src="https://cdn.x.io/w.png" width="60" style="margin-left:-60px">"#,
            r#"<img src="https://cdn.x.io/w.png" height="20" style="margin-left:-60px">"#,
            r#"<img src="https://cdn.x.io/w.png" style="margin-left:-60px">"#,
            r#"<img src="https://cdn.x.io/w.png" style="width:60px;margin-left:-60px">"#,
            r#"<span style="display:inline-block;margin-left:-60px"><img src="https://cdn.x.io/w.png" width="60"></span>"#,
        ] {
            let html = page(cover);
            let links = anchors(&html).unwrap();
            assert!(links[0].overlapped, "{cover}: the link is cleared");
            assert_eq!(found(&html), Some(("bank-example.com".to_owned(), "evil.x.io".to_owned())), "{cover}");
        }
        // A pulled picture beside an honest link is no warning.
        let honest = r#"<p style="font-size:16px"><a href="https://www.bank-example.com/">www.bank-example.com</a><img src="https://cdn.x.io/w.png" width="60" style="margin-left:-60px"></p>"#;
        assert_eq!(found(honest), None);
    }

    /// Two links lead to one address and something lies over the second.
    /// They were told apart by their address only, so the first stayed
    /// marked with the second. Each is cleared, or kept, for itself.
    #[test]
    fn twenty_first_p3_a_link_is_cleared_for_itself_and_not_for_its_address() {
        ready();
        let cover = r##"<span style="display:inline-block;margin-left:-40px;width:40px;height:20px;background-color:#ffffff"></span>"##;
        let link = |words: &str| format!(r##"<a href="https://evil.x.io/" style="color:#000000;text-decoration:none">{words}</a>"##);
        for (what, first, second) in [
            ("a link alone and a link in a sentence", format!("<p>{}</p>", link("Open the page")), format!("<p>Visit {}{cover}</p>", link("www.bank-example.com.x.io"))),
            ("two links alone", format!("<p>{}</p>", link("Open the page")), format!("<p>{}{cover}</p>", link("www.bank-example.com.x.io"))),
            ("two links in sentences", format!("<p>Now {} here.</p>", link("open the page")), format!("<p>Visit {}{cover}</p>", link("www.bank-example.com.x.io"))),
        ] {
            let html = format!(r##"<table><tr><td style="font-size:16px;line-height:20px">{first}<p>One</p><p>Two</p>{second}</td></tr></table>"##);
            let links = anchors(&html).unwrap();
            assert_eq!(links.len(), 2, "{what}");
            assert!(links[0].pulled && links[1].pulled, "{what}: the parser marks both");
            assert_eq!((links[0].overlapped, links[1].overlapped), (false, true), "{what}");
            assert_eq!(found(&html), Some(("bank-example.com".to_owned(), "evil.x.io".to_owned())), "{what}");
        }
    }

    /// A message of dark surfaces with a white foot was taken for one
    /// made for a dark page and left alone: the foot stayed white, and
    /// nothing offered the reader other colours.
    #[test]
    fn twenty_first_02_a_white_foot_under_a_dark_hero_is_turned_and_the_hero_is_not() {
        ready();
        SCREEN.with(|screen| screen.borrow_mut().width = 900.);
        for loaded in [false, true] {
            expect_pictures(loaded);
            let mut blocks = layout(&crate::provider::mime::picture_html(MIXED)).expect("the message is laid out");
            if loaded {
                for block in blocks.iter_mut().filter(|b| !b.src.is_empty()) {
                    block.pixels = Some(png(300, 100));
                }
            }
            let row = rows(blocks).remove(0);
            assert!(row.page.adapted, "artwork loaded {loaded}: the reader is told the colours were adapted");
            let shown = items(&row);
            let surface = |rgb_of: u32| shown.iter().find(|i| i.kind == 0 && rgb(i.background) == rgb_of && i.w >= 590.).unwrap_or_else(|| panic!("artwork loaded {loaded}: #{rgb_of:06x} is not painted"));
            for kept in [0x101820, 0x141c26] {
                assert_eq!(rgb(surface(kept).background_dark), kept, "artwork loaded {loaded}: a dark surface stays");
            }
            assert_eq!(rgb(surface(0xffffff).background_dark), tree::DARK_PAPER, "artwork loaded {loaded}: the white foot is the reader's paper");
            for item in shown.iter().filter(|i| i.kind == 0 && i.background.alpha() == 255) {
                let dark = rgb(item.background_dark);
                assert!(tree::luminance(dark) < 0.08, "artwork loaded {loaded}: #{:06x} is painted #{dark:06x}", rgb(item.background));
            }
            let foot = text(&shown, "Example Shop");
            assert!(tree::contrast(rgb(foot.adapted), tree::DARK_PAPER) >= 4.5, "artwork loaded {loaded}: the foot is #{:06x}", rgb(foot.adapted));
            assert!(tree::contrast(rgb(foot.link_adapted), tree::DARK_PAPER) >= 4.5, "artwork loaded {loaded}: its link is #{:06x}", rgb(foot.link_adapted));
            assert_eq!(rgb(foot.light), 0x333333, "the light theme paints the author's colour");
            // What stands on the dark surfaces is as the author made it.
            for says in ["Night sale", "Everything dark"] {
                let run = text(&shown, says);
                assert_eq!(run.adapted, run.dark, "artwork loaded {loaded}: {says:?}");
            }
            assert_eq!(rgb(text(&shown, "Night sale").adapted), 0xffffff);
        }
        expect_pictures(true);
    }

    /// Text was made readable against a surface that was not the one
    /// painted: a grey page is painted as the reader's dark paper, and
    /// black text on it was held against the grey. And a middling grey
    /// was made lighter than its author made it, under white text.
    #[test]
    fn twenty_first_03_text_is_read_against_the_surface_that_is_painted() {
        let page = |surface: &str, ink: &str| format!(r##"<html><body bgcolor="{surface}" style="color:{ink}"><p style="font-size:14px;color:{ink}">Words on it</p></body></html>"##);
        let card = |surface: &str, ink: &str| {
            format!(r##"<html><body bgcolor="#ffffff"><div style="background:{surface};color:{ink};padding:10px;font-size:14px">Words on it</div></body></html>"##)
        };
        for (what, html, surface) in [
            ("a grey page under black", page("#777777", "#000000"), 0x777777),
            ("a grey card under black", card("#777777", "#000000"), 0x777777),
            ("a dark grey page under white", page("#5c5c5c", "#ffffff"), 0x5c5c5c),
            ("a dark grey card under white", card("#5c5c5c", "#ffffff"), 0x5c5c5c),
            ("a light grey card under grey", card("#eeeeee", "#777777"), 0xeeeeee),
        ] {
            let shown = items(&row_at(&html, 900.));
            let run = text(&shown, "Words on it");
            let under = behind(&shown, &run);
            assert_eq!(rgb(under.background), surface, "{what}: the surface behind the words");
            let painted = rgb(under.background_dark);
            assert!(tree::luminance(painted) <= tree::luminance(surface) + 1e-9, "{what}: #{surface:06x} is painted lighter, as #{painted:06x}");
            let ink = rgb(run.adapted);
            assert!(tree::contrast(ink, painted) >= 4.5, "{what}: #{ink:06x} on #{painted:06x} is {:.2} to 1", tree::contrast(ink, painted));
        }
        // The page is the reader's paper, and the card is not.
        let shown = items(&row_at(&page("#777777", "#000000"), 900.));
        assert_eq!(rgb(behind(&shown, &text(&shown, "Words on it")).background_dark), tree::DARK_PAPER);
        // The rule: never lighter, and always something that can be read.
        assert_eq!(tree::adapted(0x5c5c5c), 0x5c5c5c);
        for surface in [0x000000, 0x17161c, 0x404040, 0x5c5c5c, 0x767676, 0x777777, 0x808080, 0x999999, 0xc0c0c0, 0xffffff, 0x1877f2, 0xff6600] {
            assert!(tree::luminance(tree::adapted(surface)) <= tree::luminance(surface) + 1e-9, "#{surface:06x} becomes #{:06x}", tree::adapted(surface));
            for ink in [0x000000, 0x333333, 0x777777, 0xffffff, 0x1877f2, 0xd13438] {
                let read = tree::legible(ink, surface, 4.5);
                assert!(tree::contrast(read, surface) >= 4.5, "#{ink:06x} on #{surface:06x} is painted #{read:06x}");
            }
        }
    }

    /// A cover that lies over a link only in a pane about 800 wide, and
    /// far from it at every width that is tried when the message is
    /// judged. The pane looks at the page it has laid out, and says so.
    #[test]
    fn twenty_first_05_a_cover_that_lands_on_a_link_only_at_the_panes_own_width_is_found_there() {
        ready();
        expect_pictures(true);
        // The link is at the right edge of the pane, wherever that is; the cover is 712 from the left.
        let html = r##"<html><body style="margin:0"><div style="text-align:right;font-size:8px;line-height:10px"><a href="https://evil.x.io/" style="color:#000000;text-decoration:none">www.bank-example.com.x.io</a></div><div style="margin-top:-10px;margin-left:712px;width:20px;height:10px;background:#ffffff"></div></body></html>"##;
        let links = anchors(html).unwrap();
        assert!(links[0].pulled, "the parser marks the link");
        assert!(!links[0].overlapped, "at the widths tried nothing is near the link, and the test tests nothing otherwise");
        assert_eq!(found(html), None);
        let at = |width: f32| {
            SCREEN.with(|screen| screen.borrow_mut().width = width);
            let row = rows(layout(html).unwrap()).remove(0);
            (row.page.covered_shown.to_string(), row.page.covered_target.to_string())
        };
        // Where the link and the cover are at 800, for whoever reads a failure.
        SCREEN.with(|screen| screen.borrow_mut().width = 800.);
        let placed: Vec<String> = items(&rows(layout(html).unwrap()).remove(0)).iter().map(|i| format!("kind {} {}x{} at {},{}", i.kind, i.w, i.h, i.x, i.y)).collect();
        assert_eq!(at(800.), (crate::bidi::safe_address("bank-example.com"), crate::bidi::safe_address("evil.x.io")), "{placed:?}");
        for width in [680., 900., 1200.] {
            assert_eq!(at(width), (String::new(), String::new()), "{width} wide");
        }
        // An honest link under the same cover is no warning at any width.
        let honest = html.replace("https://evil.x.io/", "https://www.bank-example.com/").replace("www.bank-example.com.x.io", "www.bank-example.com");
        SCREEN.with(|screen| screen.borrow_mut().width = 800.);
        let row = rows(layout(&honest).unwrap()).remove(0);
        assert_eq!(row.page.covered_shown.as_str(), "");
    }

    /// The composition of a games shop's review of the year, measured.
    #[test]
    fn twenty_first_06_a_tall_hero_with_a_logo_a_title_of_three_lines_and_an_inset_button() {
        let (left, middle) = (150., 450.);
        let shown = items(&row_at(REPLAY, 900.));
        let placed = |i: &crate::MailItem| format!("{}x{} at {},{}", i.w, i.h, i.x, i.y);
        let hero = shown.iter().find(|i| i.kind == 0 && rgb(i.background) == 0x1f7a3a).expect("the hero is painted");
        assert!((hero.x - left).abs() <= 1. && (hero.w - 600.).abs() <= 1., "the hero is {}", placed(hero));
        assert!(hero.h >= 520., "the hero is tall: {}", placed(hero));
        assert_eq!((hero.fit, hero.place), (1, 2), "its artwork covers it from the top");
        let centred = |i: &crate::MailItem| ((i.x + i.w / 2.) - middle).abs() <= 3.;
        // The logo, in the middle under the padding of the hero.
        let logo = shown.iter().find(|i| i.kind == 3 && i.label == "Example Games").expect("the logo keeps its room");
        assert!((logo.w - 120.).abs() <= 1. && (logo.h - 36.).abs() <= 1. && centred(logo), "the logo is {}", placed(logo));
        assert!((logo.y - (hero.y + 36.)).abs() <= 3., "the logo is {} in a hero at {}", placed(logo), hero.y);
        // The line to the reader by name.
        let hello = text(&shown, "Player One, your year is ready");
        assert!(centred(&hello) && hello.size == 18. && hello.weight < 600, "the heading is {} at size {} and weight {}", placed(&hello), hello.size, hello.weight);
        // The title: three lines of large capitals, bold, in the middle.
        let title: Vec<&crate::MailItem> = shown.iter().filter(|i| (i.kind == 1 || i.kind == 2) && i.size == 56.).collect();
        assert!(!title.is_empty(), "the title is on the page");
        let said: String = title.iter().map(|i| i.label.as_str()).collect::<Vec<_>>().join(" ");
        assert_eq!(said.split_whitespace().collect::<Vec<_>>(), ["YOUR", "REPLAY", "2026"], "{said:?}");
        let (top, bottom) = (title.iter().map(|i| i.y).fold(f32::MAX, f32::min), title.iter().map(|i| i.y + i.h).fold(0f32, f32::max));
        assert!((bottom - top - 180.).abs() <= 4., "three lines of 60 are {} high", bottom - top);
        for line in &title {
            assert!(line.weight >= 700 && centred(*line), "{:?} is {} at weight {}", line.label, placed(*line), line.weight);
        }
        // The words under it are set in from both sides.
        let copy = text(&shown, "See the games you played");
        assert!(copy.size == 16. && centred(&copy), "the copy is {}", placed(&copy));
        assert!(copy.x >= left + 100. - 2. && copy.x + copy.w <= left + 500. + 2., "the copy is {}", placed(&copy));
        // The button: a box of its own colour, far narrower than the column, in the middle, inside the hero.
        let button = shown.iter().find(|i| i.kind == 0 && rgb(i.background) == 0x0b3d1c).expect("the button is painted");
        assert!(centred(button) && button.w <= 320. && button.w >= 150., "the button is {}", placed(button));
        assert!((button.h - 48.).abs() <= 3., "the button is {}", placed(button));
        assert!(button.radius == 4., "its corners are round");
        assert!(button.y + button.h <= hero.y + hero.h - 40., "the button is {} in a hero that ends at {}", placed(button), hero.y + hero.h);
        let label = shown.iter().find(|i| matches!(i.kind, 1 | 2 | 6) && i.label.to_uppercase().contains("VIEW YOUR REPLAY")).expect("the button has its words");
        assert!(label.x >= button.x + 30. && label.x + label.w <= button.x + button.w - 30. && label.y >= button.y + 10. && label.y + label.h <= button.y + button.h - 10., "the words are {} in a button {}", placed(label), placed(button));
        let words = shown.iter().find(|i| (i.kind == 1 || i.kind == 2) && i.label.to_uppercase().contains("VIEW YOUR REPLAY")).expect("the words are a run");
        assert!(words.weight >= 700 && words.size == 16. && words.tracking == 1., "weight {} size {} tracking {}", words.weight, words.size, words.tracking);
        // One under the other, in the order written.
        let order = [logo.y, hello.y, top, copy.y, button.y];
        assert!(order.windows(2).all(|pair| pair[0] < pair[1]), "{order:?}");
        // The foot: a logo and words beside it, under the hero.
        let foot = shown.iter().find(|i| i.kind == 0 && rgb(i.background) == 0x171d25).expect("the foot is painted");
        assert!(foot.y >= hero.y + hero.h - 1. && (foot.w - 600.).abs() <= 1., "the foot is {}", placed(foot));
        let small = shown.iter().find(|i| i.kind == 3 && i.label == "Example Games small").expect("the small logo keeps its room");
        let line = text(&shown, "Example Games Corp");
        assert!((small.x - (left + 40.)).abs() <= 2. && (small.w - 96.).abs() <= 1., "the small logo is {}", placed(small));
        assert!(line.x >= left + 40. + 140. - 2., "the words are {} beside a logo {}", placed(&line), placed(small));
        assert!(line.y < small.y + small.h && small.y < line.y + line.h, "the words {} are not beside the logo {}", placed(&line), placed(small));
        assert!(line.size == 12. && line.weight < 600);
        // Made for a dark page: nothing of it is turned.
        assert!(!row_at(REPLAY, 900.).page.adapted);
    }

    /// The notice of a social network: its logo, its paragraphs set
    /// apart, its links in their own blue inside the sentences, and a
    /// foot in one column.
    #[test]
    fn twenty_first_p3_a_notice_has_its_logo_its_spacing_its_blue_links_and_a_foot_in_one_column() {
        let shown = items(&row_at(NOTICE, 900.));
        let placed = |i: &crate::MailItem| format!("{}x{} at {},{}", i.w, i.h, i.x, i.y);
        let logo = shown.iter().find(|i| i.kind == 3 && i.label == "Example Social").expect("the logo keeps its room");
        assert!((logo.x - 182.).abs() <= 2. && (logo.y - 24.).abs() <= 2. && logo.w == 40., "the logo is {}", placed(logo));
        let heading = text(&shown, "Changes to message requests");
        assert!((heading.y - (logo.y + logo.h + 16.)).abs() <= 6., "the heading is {} under a logo {}", placed(&heading), placed(logo));
        let (first, second) = (text(&shown, "Hi Sam"), text(&shown, "Chats about listings"));
        // The first paragraph is longer than its column is wide, and breaks.
        assert!(first.h >= 2. * 21. - 1. && first.w <= 536. + 1., "the first paragraph is {}", placed(&first));
        assert!((first.x - 182.).abs() <= 2. && (second.x - 182.).abs() <= 2.);
        // Twenty pixels between paragraphs, and as much under the heading.
        let gap = second.y - (first.y + first.h);
        assert!((gap - 20.).abs() <= 3., "the paragraphs are {gap} apart");
        assert!((first.y - (heading.y + heading.h) - 20.).abs() <= 6., "the first paragraph is {} under a heading {}", placed(&first), placed(&heading));
        // The links are the author's blue in the light theme, and can be read in the dark one.
        for run in [&first, &second] {
            assert!(run.authored && rgb(run.link_light) == 0x1877f2, "{:?}: the link is #{:06x}", run.label, rgb(run.link_light));
            assert!(tree::contrast(rgb(run.link_adapted), tree::DARK_PAPER) >= 4.5, "{:?}: the link is #{:06x} in the dark theme", run.label, rgb(run.link_adapted));
        }
        let told: Vec<&str> = shown.iter().filter(|i| i.kind == 6).map(|i| i.link.as_str()).collect();
        assert_eq!(told, ["https://social.example.test/requests", "https://social.example.test/market"]);
        // One face for the whole notice, and it is one the system has.
        assert_eq!(first.family, second.family);
        assert_eq!(first.family, heading.family);
        // The foot: two lines, one under the other, starting together.
        let (a, b) = (text(&shown, "Example Social, 1 Placeholder Way"), text(&shown, "This notice was sent"));
        assert!(b.y >= a.y + a.h - 1. && (a.x - b.x).abs() <= 1. && (a.x - 182.).abs() <= 2., "the foot is {} and {}", placed(&a), placed(&b));
        assert!(a.size == 12. && a.y > second.y + second.h);
    }
}

/// Round 22.
#[cfg(test)]
mod twenty_second {
    use super::twentieth::{ready, rgb, row_at, text};
    use super::twenty_first::{behind, found};
    use super::*;

    const COVER: &str = r##"<span style="display:inline-block;margin-left:-40px;width:40px;height:20px;background-color:#ffffff"></span>"##;

    /// A link whose words are drawn in two runs, the first all its own
    /// and the second shared with words after it, was known by the first
    /// and its second run was given to no link: a cover over the second
    /// cleared it. So was the first of two links to one address when the
    /// second had words in a sentence.
    #[test]
    fn twenty_second_a_a_covered_piece_of_a_link_drawn_in_two_runs_keeps_it_marked() {
        ready();
        // The size changes inside the link, which parts the run there; the
        // words after the link are of the second size and join its end.
        let split = r##"<a href="https://evil.x.io/" style="color:#000000;text-decoration:none">www.bank-<span style="font-size:19px">example.com.x.io</span></a><span style="font-size:19px"> .</span>"##;
        let html = format!(r##"<table><tr><td style="font-size:16px;line-height:24px">{split}{COVER}</td></tr></table>"##);
        let links = anchors(&html).unwrap();
        assert_eq!(links.len(), 1);
        assert!(links[0].pulled, "the parser marks the link");
        assert!(links[0].overlapped, "a cover over the second run of a link cleared it");
        assert!(found(&html).is_some(), "the covered link is not warned of");
        // The same link, and after it another to the same address whose
        // words are in a sentence and under nothing.
        let html = format!(
            r##"<table><tr><td style="font-size:16px;line-height:24px"><p>{split}{COVER}</p><p>One</p><p>Two</p><p>Then see <a href="https://evil.x.io/" style="color:#000000;text-decoration:none">the page</a> again.</p></td></tr></table>"##
        );
        let links = anchors(&html).unwrap();
        assert_eq!(links.len(), 2);
        assert!(links[0].overlapped, "the link that is covered was cleared for the one that is not");
        assert!(found(&html).is_some());
    }

    /// A picture that does not say how high it is took no room when the
    /// message was judged, so a box pulled up past it was far from the
    /// link; loaded, it pushed the box down onto the link.
    #[test]
    fn twenty_second_b_a_picture_of_unknown_height_before_a_pulled_box_keeps_the_link_marked() {
        ready();
        let page = |picture: &str| {
            format!(
                r##"<div style="font-size:16px;line-height:20px"><a href="https://evil.x.io/" style="color:#000000;text-decoration:none">www.bank-example.com.x.io</a></div>{picture}<div style="margin-top:-400px;width:300px;height:300px;background:#ffffff"></div>"##
            )
        };
        for picture in [
            r#"<img src="https://cdn.x.io/spacer.png" style="display:block">"#,
            r#"<img src="https://cdn.x.io/spacer.png" width="300" style="display:block;height:auto">"#,
            r#"<div><img src="https://cdn.x.io/spacer.png"></div>"#,
        ] {
            let html = page(picture);
            let links = anchors(&html).unwrap();
            assert!(links[0].overlapped, "{picture}: the link was cleared");
            assert_eq!(found(&html), Some(("bank-example.com".to_owned(), "evil.x.io".to_owned())), "{picture}");
        }
        // A picture that says how wide and how high it is has its room
        // whatever comes: the box pulled up 400 past its 600 stays under
        // the link, and the link is cleared.
        let html = page(r#"<img src="https://cdn.x.io/spacer.png" width="300" height="600" style="display:block;width:300px;height:600px">"#);
        assert!(!anchors(&html).unwrap()[0].overlapped, "a picture of known room kept the link marked");
        // So is it with no picture at all and more than 400 of words between.
        let html = page(&"<p>A paragraph of its own.</p>".repeat(20));
        assert!(!anchors(&html).unwrap()[0].overlapped, "twenty paragraphs are more than 400 high");
    }

    /// More links and pulled boxes than are held against each other: the
    /// message is judged as covered, and not for as long as it likes.
    #[test]
    fn twenty_second_p3_a_message_of_very_many_links_and_covers_is_judged_as_covered() {
        ready();
        let link = r##"<p><a href="https://evil.x.io/">www.bank-example.com.x.io</a></p>"##;
        let cover = r##"<div style="margin-top:-4px;width:2px;height:2px;background:#ffffff"></div>"##;
        // No more than the parser reads, 512 runs and 1024 empty boxes,
        // and more than are held against each other: sixty links to a
        // paragraph, 480 of them, and 900 covers.
        let many = |links: usize| format!("<p>{}</p>", r##"<a href="https://evil.x.io/">www.bank-example.com.x.io</a>, "##.repeat(links));
        let html = format!("{}<p>End</p>{}", many(60).repeat(8), cover.repeat(900));
        let said = anchors(&html).expect("the page is read");
        assert_eq!(said.len(), 480);
        assert!(said[0].overlapped, "the first link, far above every cover, was cleared");
        // A long newsletter is under the bound and is judged link by
        // link: 150 links and 700 boxes pulled up by their own height at
        // its foot. The first link is far above them all.
        let still = r##"<div style="margin-top:-2px;width:2px;height:2px;background:#ffffff"></div>"##;
        let long = format!("{}<p>One</p><p>Two</p><p>End</p>{}", many(50).repeat(3), still.repeat(700));
        let said = anchors(&long).expect("the long page is read");
        assert_eq!(said.len(), 150);
        assert!(!said[0].overlapped, "150 links and 700 boxes were taken for too many");
        // A few of each are held against each other, and the far link is cleared.
        let few = format!("{link}<p>One</p><p>Two</p><p>Three</p><p>End</p>{}", cover.repeat(3));
        assert!(!anchors(&few).unwrap()[0].overlapped);
    }

    pub(super) const HERO: &str = r##"<!DOCTYPE html><html><body bgcolor="#ffffff" style="margin:0"><table width="600" cellpadding="0" cellspacing="0"><tr><td bgcolor="#ffffff" width="600" height="200" valign="top" style="width:600px;height:200px;background-image:url(https://img.example.test/mark.png);HOW;padding:20px;color:#000000;font-family:Arial,sans-serif;font-size:16px;line-height:24px">Words over art</td></tr></table></body></html>"##;

    /// The words of a hero with a picture behind it, the picture not come
    /// and come: the colour the dark theme paints them in and the surface
    /// it paints behind them.
    fn over_art(how: &str, art: Option<image::RgbaImage>) -> (u32, u32) {
        let (run, under) = over(&HERO.replace("HOW", how), "Words over art", art);
        (rgb(run.adapted), rgb(under.background_dark))
    }

    /// The same of any page with one picture behind a box: the run that
    /// says `says`, and the surface painted behind it.
    pub(super) fn over(page: &str, says: &str, art: Option<image::RgbaImage>) -> (crate::MailItem, crate::MailItem) {
        let shown = shown_over(page, art);
        let run = text(&shown, says);
        let under = behind(&shown, &run);
        (run, under)
    }

    /// Everything painted of such a page.
    pub(super) fn shown_over(page: &str, art: Option<image::RgbaImage>) -> Vec<crate::MailItem> {
        ready();
        SCREEN.with(|screen| screen.borrow_mut().width = 900.);
        expect_pictures(true);
        let mut blocks = layout(&crate::provider::mime::picture_html(page)).expect("the message is laid out");
        if let Some(art) = art {
            let mut bytes = std::io::Cursor::new(Vec::new());
            art.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
            for block in blocks.iter_mut().filter(|b| !b.src.is_empty()) {
                block.pixels = Some(CachedImage::new(bytes.get_ref()).unwrap());
            }
        }
        items(&rows(blocks).remove(0))
    }

    /// Black words on a white hero with a picture behind them. The hero
    /// turns dark. While the picture had not come the words were made
    /// light; once it had, they were the author's black again, whatever
    /// the picture left to be seen of the dark surface.
    #[test]
    fn twenty_second_c_words_over_a_picture_that_shows_the_surface_stay_readable_on_it() {
        let clear = || image::RgbaImage::from_pixel(120, 40, image::Rgba([0, 0, 0, 0]));
        // A mark at one end of nothing: most of it lets the surface show.
        let holed = || image::RgbaImage::from_fn(120, 40, |x, _| if x < 30 { image::Rgba([200, 30, 30, 255]) } else { image::Rgba([0, 0, 0, 0]) });
        let solid = || image::RgbaImage::from_pixel(50, 50, image::Rgba([230, 230, 230, 255]));
        for (what, how, art) in [
            ("a picture of nothing over all of the box", "background-size:cover", clear()),
            ("a picture with parts cut out over all of the box", "background-size:cover", holed()),
            ("a whole picture at the far end of the box", "background-size:contain;background-repeat:no-repeat;background-position:right center", solid()),
            ("a picture at its own size at the far end", "background-repeat:no-repeat;background-position:right bottom", solid()),
        ] {
            let (before, surface) = over_art(how, None);
            assert_eq!(surface, tree::DARK_PAPER, "{what}: the white hero is the reader's paper");
            assert!(tree::contrast(before, surface) >= 4.5, "{what}, not come: #{before:06x} on #{surface:06x}");
            let (after, surface) = over_art(how, Some(art));
            assert!(tree::contrast(after, surface) >= 4.5, "{what}, come: #{after:06x} on #{surface:06x} is {:.2} to 1", tree::contrast(after, surface));
        }
        // A picture that hides the surface under the words is the
        // author's artwork, and the words on it are the author's.
        let (after, _) = over_art("background-size:cover", Some(solid()));
        assert_eq!(after, 0, "words on artwork that covers the box");
        let (after, _) = over_art("background-repeat:repeat", Some(solid()));
        assert_eq!(after, 0, "words on artwork laid side by side over the box");
    }

    /// A button in a strong colour keeps its colour in the dark theme,
    /// and its white words were kept with it: white on orange, which is
    /// under 3 to 1. Through the whole way from the message to the page.
    /// The same surfaces under the dimmed links of junk mail.
    #[test]
    fn twenty_second_d_words_on_a_colour_that_is_kept_can_be_read_on_it() {
        for (name, colour) in [("orange", 0xff6600u32), ("blue", 0x1877f2), ("grey", 0x808080)] {
            let html = format!(
                r##"<!DOCTYPE html><html><body bgcolor="#ffffff"><table cellpadding="0" cellspacing="0"><tr><td bgcolor="#{colour:06x}" style="padding:12px 24px"><a href="https://shop.example.test/a" style="color:#ffffff;font-family:Arial,sans-serif;font-size:16px;line-height:20px;text-decoration:none">Buy now</a></td></tr></table><div style="background:#{colour:06x};color:#ffffff;font-size:16px;padding:10px">Words in a band, and <a href="https://shop.example.test/b" style="color:#ffffff">a link in it</a></div></body></html>"##
            );
            let shown = items(&row_at(&html, 900.));
            for says in ["Buy now", "Words in a band"] {
                let run = text(&shown, says);
                let under = behind(&shown, &run);
                assert_eq!(rgb(under.background), colour, "{name}, {says:?}: the surface behind the words");
                let painted = rgb(under.background_dark);
                // The words of a button on a colour that is kept are held
                // to 3 to 1, and other words to 4.5.
                let kept = painted == colour;
                let wanted = if says == "Buy now" && kept { 3. } else { 4.5 };
                for (which, ink) in [("its words", rgb(run.adapted)), ("its link", rgb(run.link_adapted))] {
                    assert!(tree::contrast(ink, painted) >= wanted, "{name}, {says:?}: {which} are #{ink:06x} on #{painted:06x}, {:.2} to 1", tree::contrast(ink, painted));
                }
                // White on the blue is 4.23 to 1: it stays white on the
                // button and is black in the band. On orange it is 2.94,
                // and black on both.
                let read = rgb(run.adapted);
                match (name, says) {
                    ("blue", "Buy now") => assert_eq!(read, 0xffffff, "the words of a blue button stay white"),
                    ("blue", _) => assert_eq!(read, 0, "ordinary words on the blue"),
                    ("orange", _) => assert_eq!(read, 0, "{says:?} on orange"),
                    _ => {}
                }
                // In the light theme, and when the reader asks for the
                // colours of the message, they are the author's.
                assert_eq!((rgb(run.light), rgb(run.dark)), (0xffffff, 0xffffff), "{name}, {says:?}");
                // Junk: the link is dimmed, and can be read where it is.
                assert!(run.surfaced, "{name}, {says:?}: the words are on a surface of the author's");
                for (theme, ink, on) in [("light", rgb(run.junk_light), colour), ("dark", rgb(run.junk_dark), colour), ("adapted", rgb(run.junk_adapted), painted)] {
                    assert!(tree::contrast(ink, on) >= 4.5, "{name}, {says:?}, junk in the {theme} theme: #{ink:06x} on #{on:06x}");
                }
            }
        }
        // Words on the pane itself are on no surface of the author's. A
        // message of a paragraph has no page of its own in the copy the
        // pane keeps, so it is laid out as written.
        let shown = items(&rows(layout(r#"<p><a href="https://shop.example.test/">A link on the pane</a></p>"#).expect("the paragraph is laid out")).remove(0));
        assert!(!text(&shown, "A link on the pane").surfaced);
    }

    /// Words on a sweep of colours were read against the colour half way
    /// between its ends, and the ends were painted each as the dark theme
    /// makes it: words made light for the middle of a sweep from orange
    /// to white stood on orange at one end.
    #[test]
    fn twenty_second_e_words_on_a_sweep_of_colours_can_be_read_at_both_its_ends() {
        for (what, sweep, ink, backed) in [
            ("two light colours", "#ffffff, #ffe9a8", "#222222", false),
            // White is read all along this one. On the sweep from #1877f2
            // to #ff6600 that stood here black was read at both ends, 4.96
            // and 7.15 to 1, and a quarter of the way along, on #5273b6,
            // at 4.49: that sweep is held against in the next round's test.
            ("two strong colours", "#1565c0, #c2410c", "#ffffff", false),
            ("a strong colour and white", "#ff6600, #ffffff", "#222222", true),
        ] {
            let html = format!(r##"<!DOCTYPE html><html><body bgcolor="#ffffff"><div style="background:linear-gradient(to right, {sweep});color:{ink};padding:20px;font-size:16px">Words on a sweep</div></body></html>"##);
            let shown = items(&row_at(&html, 900.));
            let band = shown.iter().find(|i| i.kind == 0 && i.sweep > 0).unwrap_or_else(|| panic!("{what}: the sweep is painted"));
            let (a, b) = (rgb(band.shade_a_dark), rgb(band.shade_b_dark));
            let at = shown.iter().position(|i| (i.kind == 1 || i.kind == 2) && i.label.contains("Words on a sweep")).unwrap_or_else(|| panic!("{what}: the words are on the page"));
            let run = &shown[at];
            let backing = Some(&shown[at - 1]).filter(|i| i.kind == 0 && !i.junk_veil && i.background.alpha() == 0 && i.background_dark.alpha() == 255 && (i.x, i.y, i.w, i.h) == (run.x, run.y, run.w, run.h));
            assert_eq!(backing.is_some(), backed, "{what}: a surface of their own behind the words, on a sweep from #{a:06x} to #{b:06x}");
            let read = rgb(run.adapted);
            match backing {
                Some(backing) => {
                    let on = rgb(backing.background_dark);
                    assert!(tree::contrast(read, on) >= 4.5, "{what}: #{read:06x} on its own #{on:06x}");
                    assert!(on == a || on == b, "{what}: the surface behind the words is an end of the sweep");
                }
                None => {
                    for stop in tree::sweep(a, b) {
                        assert!(tree::contrast(read, stop) >= 4.5, "{what}: #{read:06x} on #{stop:06x} of a sweep from #{a:06x} to #{b:06x}, {:.2} to 1", tree::contrast(read, stop));
                    }
                }
            }
        }
        // The rule.
        assert_eq!(tree::legible_between(0xffffff, 0x102030, 0x304050, 4.5), (0xffffff, None));
        let (ink, backing) = tree::legible_between(0x222222, 0xff6600, tree::DARK_PAPER, 4.5);
        assert_eq!(backing, Some(tree::DARK_PAPER));
        assert!(tree::contrast(ink, tree::DARK_PAPER) >= 4.5);
    }

    pub(super) fn boxed(shown: &[crate::MailItem], colour: u32) -> crate::MailItem {
        shown.iter().find(|i| i.kind == 0 && rgb(i.background) == colour).unwrap_or_else(|| panic!("#{colour:06x} is not painted")).clone()
    }

    /// Margins that meet were joined two at a time, so a margin taken in
    /// early could hide a larger one met later: 20, then 15 below nothing,
    /// then 10 came to 15 and not to 5.
    #[test]
    fn twenty_second_g_margins_that_meet_are_one_however_many_meet() {
        ready();
        SCREEN.with(|screen| screen.borrow_mut().width = 900.);
        let page = |between: &str| {
            format!(r##"<html><body style="margin:0"><div style="margin-bottom:20px;height:30px;background-color:#111111;font-size:12px;line-height:14px">First</div>{between}</body></html>"##)
        };
        // The page as it is written: the copy the pane keeps has no
        // margin below nothing, and the link check reads the message itself.
        let apart = |between: &str| {
            let shown = items(&rows(layout(&page(between)).expect("the page is laid out")).remove(0));
            boxed(&shown, 0x222222).y - (boxed(&shown, 0x111111).y + 30.)
        };
        // 20 under the first box, 15 below nothing on the box around the second, 10 over the second.
        let gap = apart(r##"<div style="margin-top:-15px"><div style="margin-top:10px;height:30px;background-color:#222222;font-size:12px;line-height:14px">Second</div></div>"##);
        assert!((gap - 5.).abs() < 0.01, "20, 15 below nothing and 10 are {gap} apart");
        // 20, 10 below nothing, 16.
        let gap = apart(r##"<div style="margin-top:-10px"><p style="margin-top:16px;margin-bottom:0px;height:30px;background-color:#222222;font-size:12px;line-height:14px">Second</p></div>"##);
        assert!((gap - 10.).abs() < 0.01, "20, 10 below nothing and 16 are {gap} apart");
        // Margins that all push are the largest of them, as before.
        let gap = apart(r##"<div style="margin-top:12px"><div style="margin-top:34px;height:30px;background-color:#222222;font-size:12px;line-height:14px">Second</div></div>"##);
        assert!((gap - 34.).abs() < 0.01, "20, 12 and 34 are {gap} apart");
    }

    /// Where a picture behind a box sits was read as one of three places.
    /// Each way is kept for itself: sideways and downwards, as a share of
    /// the room left over or as pixels.
    #[test]
    fn twenty_second_h_a_picture_behind_a_box_sits_where_each_way_says() {
        for (position, across, down, right, under) in [
            ("left top", 0., 0., 0., 0.),
            ("center top", 0.5, 0., 0., 0.),
            ("right top", 1., 0., 0., 0.),
            ("left center", 0., 0.5, 0., 0.),
            ("center center", 0.5, 0.5, 0., 0.),
            ("right center", 1., 0.5, 0., 0.),
            ("left bottom", 0., 1., 0., 0.),
            ("center bottom", 0.5, 1., 0., 0.),
            ("right bottom", 1., 1., 0., 0.),
            // One word: the other way is the middle.
            ("center", 0.5, 0.5, 0., 0.),
            ("top", 0.5, 0., 0., 0.),
            ("bottom", 0.5, 1., 0., 0.),
            ("left", 0., 0.5, 0., 0.),
            ("right", 1., 0.5, 0., 0.),
            // Written the other way round.
            ("top right", 1., 0., 0., 0.),
            ("bottom center", 0.5, 1., 0., 0.),
            // Shares and pixels.
            ("50% 100%", 0.5, 1., 0., 0.),
            ("25% 75%", 0.25, 0.75, 0., 0.),
            ("100%", 1., 0.5, 0., 0.),
            ("12px 8px", 0., 0., 12., 8.),
            ("right 8px", 1., 0., 0., 8.),
            // A nought needs no unit.
            ("0 100%", 0., 1., 0., 0.),
        ] {
            for shorthand in [false, true] {
                // The short way is read for words and shares.
                if shorthand && position.contains("px") {
                    continue;
                }
                let style = if shorthand {
                    format!("background:#222222 url(https://img.example.test/art.png) no-repeat {position}")
                } else {
                    format!("background-image:url(https://img.example.test/art.png);background-repeat:no-repeat;background-position:{position}")
                };
                let html = format!(
                    r##"<!DOCTYPE html><html><body style="margin:0"><table width="300" cellpadding="0" cellspacing="0"><tr><td width="300" height="100" bgcolor="#222222" style="width:300px;height:100px;{style}">&nbsp;</td></tr></table></body></html>"##
                );
                let shown = items(&row_at(&html, 900.));
                let cell = boxed(&shown, 0x222222);
                assert_eq!((cell.place_x, cell.place_y, cell.nudge_x, cell.nudge_y), (across, down, right, under), "{position:?}, written the short way: {shorthand}");
            }
        }
        // The short way says how large after a stroke, written against
        // the words or apart from them. What is before it is where.
        for (written, fit) in [("right bottom/cover", 1), ("right bottom / contain", 2), ("right bottom/100% 100%", 3)] {
            let html = format!(
                r##"<!DOCTYPE html><html><body style="margin:0"><table width="300" cellpadding="0" cellspacing="0"><tr><td width="300" height="100" bgcolor="#222222" style="width:300px;height:100px;background:#222222 url(https://img.example.test/art.png) no-repeat {written}">&nbsp;</td></tr></table></body></html>"##
            );
            let cell = boxed(&items(&row_at(&html, 900.)), 0x222222);
            assert_eq!((cell.place_x, cell.place_y, cell.fit), (1., 1., fit), "{written:?}");
        }
        // Nothing said: the top left corner.
        let html = r##"<!DOCTYPE html><html><body style="margin:0"><table width="300"><tr><td bgcolor="#222222" style="background-image:url(https://img.example.test/art.png)">&nbsp;</td></tr></table></body></html>"##;
        let cell = boxed(&items(&row_at(html, 900.)), 0x222222);
        assert_eq!((cell.place_x, cell.place_y), (0., 0.));
        // A copy stored before both ways were kept says it in one word.
        for (stored, spot) in [("center", (0.5, 0.5)), ("top", (0.5, 0.)), ("start", (0., 0.))] {
            let copy = format!(r##"<div style="background-color:#222222;background-position:{stored};height:20px">Stored</div>"##);
            let shown = items(&rows(layout(&copy).expect("the copy is laid out")).remove(0));
            let cell = boxed(&shown, 0x222222);
            assert_eq!((cell.place_x, cell.place_y), spot, "{stored}");
        }
    }

    /// A cell that stands in two rows took its column in the first only:
    /// the cell of the second row was drawn under it and not beside it.
    #[test]
    fn twenty_second_i_a_cell_in_two_rows_keeps_its_column_in_both() {
        for rtl in [false, true] {
            let dir = if rtl { r#" dir="rtl""# } else { "" };
            let html = format!(
                r##"<!DOCTYPE html><html><body style="margin:0"><table{dir} width="400" cellpadding="0" cellspacing="0"><tr><td rowspan="2" width="100" bgcolor="#111111" style="width:100px;height:80px"><img src="https://img.example.test/logo.png" width="60" height="60" alt="Example Mark"></td><td bgcolor="#222222" style="font-size:14px;line-height:20px">Example Shop Ltd</td></tr><tr style="background-color:#666666"><td bgcolor="#333333" style="font-size:14px;line-height:20px">1 Placeholder Way</td></tr><tr><td bgcolor="#444444" style="font-size:14px;line-height:20px">Under</td><td bgcolor="#555555" style="font-size:14px;line-height:20px">Both</td></tr></table></body></html>"##
            );
            let shown = items(&row_at(&html, 900.));
            let placed = |i: &crate::MailItem| format!("{}x{} at {},{}", i.w, i.h, i.x, i.y);
            let (logo, first, second) = (boxed(&shown, 0x111111), boxed(&shown, 0x222222), boxed(&shown, 0x333333));
            let (under, both) = (boxed(&shown, 0x444444), boxed(&shown, 0x555555));
            assert!(
                (logo.w - 100.).abs() <= 1. && (first.w - 300.).abs() <= 1. && (second.w - 300.).abs() <= 1.,
                "right to left {rtl}: {} beside {} and {}",
                placed(&logo),
                placed(&first),
                placed(&second)
            );
            assert!((second.x - first.x).abs() <= 0.5, "right to left {rtl}: the second line {} is not under the first {}", placed(&second), placed(&first));
            assert!((second.y - (first.y + first.h)).abs() <= 0.5, "right to left {rtl}: {} under {}", placed(&second), placed(&first));
            assert!(
                (logo.y - first.y).abs() <= 0.5 && (logo.h - (first.h + second.h)).abs() <= 0.5 && (logo.h - 80.).abs() <= 0.5,
                "right to left {rtl}: the mark {} is as high as both rows, {} and {}",
                placed(&logo),
                placed(&first),
                placed(&second)
            );
            if rtl {
                assert!((logo.x - (first.x + first.w)).abs() <= 0.5, "the mark {} is after the lines {}", placed(&logo), placed(&first));
            } else {
                assert!((first.x - (logo.x + logo.w)).abs() <= 0.5, "the lines {} are after the mark {}", placed(&first), placed(&logo));
            }
            // The row after them has its two columns again.
            assert!(
                (under.x - logo.x).abs() <= 0.5 && (both.x - first.x).abs() <= 0.5 && (under.y - (logo.y + logo.h)).abs() <= 0.5,
                "right to left {rtl}: {} and {} under {}",
                placed(&under),
                placed(&both),
                placed(&logo)
            );
            // The second row paints a colour of its own, all its width.
            // It is painted before the cell that stands in both rows, and
            // not over the lower half of it.
            let painted = |colour: u32| shown.iter().position(|i| i.kind == 0 && rgb(i.background) == colour).unwrap_or_else(|| panic!("#{colour:06x} is not painted"));
            let band = boxed(&shown, 0x666666);
            assert!(band.x <= logo.x + 0.5 && band.x + band.w >= logo.x + logo.w - 0.5 && band.y < logo.y + logo.h, "right to left {rtl}: the row {} is not behind the mark {}", placed(&band), placed(&logo));
            assert!(painted(0x666666) < painted(0x111111), "right to left {rtl}: the second row is painted over the cell that stands in it");
            assert!(painted(0x666666) < painted(0x333333), "right to left {rtl}: the second row is painted over its own cell");
            // The words of both lines are in their cells: the room of
            // each run, to half a pixel.
            for (says, cell) in [("Example Shop Ltd", &first), ("1 Placeholder Way", &second)] {
                let run = text(&shown, says);
                assert!(
                    run.x >= cell.x - 0.5 && run.x + run.w <= cell.x + cell.w + 0.5 && run.y >= cell.y - 0.5 && run.y + run.h <= cell.y + cell.h + 0.5,
                    "right to left {rtl}: {says:?} is {} in a cell {}",
                    placed(&run),
                    placed(cell)
                );
            }
        }
    }

    /// The games shop's review and the notice in narrow panes, where the
    /// rule for narrow panes puts the foot of the first in one column,
    /// and both as a reader of Arabic gets them.
    #[test]
    fn twenty_second_p3_the_review_and_the_notice_in_narrow_panes_and_from_right_to_left() {
        let placed = |i: &crate::MailItem| format!("{}x{} at {},{}", i.w, i.h, i.x, i.y);
        for width in [360f32, 480., 560.] {
            let shown = items(&row_at(REPLAY, width));
            let right = shown.iter().map(|i| i.x + i.w).fold(0f32, f32::max);
            assert!(right <= width + 1., "{width} wide: the page reaches {right}");
            let hero = shown.iter().find(|i| i.kind == 0 && rgb(i.background) == 0x1f7a3a).expect("the hero is painted");
            let middle = hero.x + hero.w / 2.;
            let logo = shown.iter().find(|i| i.kind == 3 && i.label == "Example Games").expect("the logo keeps its room");
            assert!(((logo.x + logo.w / 2.) - middle).abs() <= 3., "{width} wide: the logo is {} in a hero {}", placed(logo), placed(hero));
            let title: Vec<&crate::MailItem> = shown
                .iter()
                .filter(|i| (i.kind == 1 || i.kind == 2) && i.weight >= 700 && i.size > 30. && ["YOUR", "REPLAY", "2026"].iter().any(|word| i.label.contains(word)))
                .collect();
            let said: String = title.iter().map(|i| i.label.as_str()).collect::<Vec<_>>().join(" ");
            assert_eq!(said.split_whitespace().collect::<Vec<_>>(), ["YOUR", "REPLAY", "2026"], "{width} wide: {said:?}");
            let button = shown.iter().find(|i| i.kind == 0 && rgb(i.background) == 0x0b3d1c).expect("the button is painted");
            assert!(
                ((button.x + button.w / 2.) - middle).abs() <= 3. && button.y + button.h <= hero.y + hero.h,
                "{width} wide: the button is {} in a hero {}",
                placed(button),
                placed(hero)
            );
            // The foot in one column: the words under the small logo.
            let small = shown.iter().find(|i| i.kind == 3 && i.label == "Example Games small").expect("the small logo keeps its room");
            let line = text(&shown, "Example Games Corp");
            assert!(line.y >= small.y + small.h - 1., "{width} wide: the words {} are not under the logo {}", placed(&line), placed(small));
            assert!(line.x < small.x + small.w, "{width} wide: the words {} are still beside the logo {}", placed(&line), placed(small));
        }
        for width in [360f32, 480.] {
            let shown = items(&row_at(NOTICE, width));
            let right = shown.iter().map(|i| i.x + i.w).fold(0f32, f32::max);
            assert!(right <= width + 1., "{width} wide: the page reaches {right}");
            let (heading, first, second) = (text(&shown, "Changes to message requests"), text(&shown, "Hi Sam"), text(&shown, "Chats about listings"));
            assert!(
                heading.y < first.y && first.y + first.h <= second.y + 0.5,
                "{width} wide: {} then {} then {}",
                placed(&heading),
                placed(&first),
                placed(&second)
            );
            assert!((first.x - second.x).abs() <= 1. && (first.x - heading.x).abs() <= 1., "{width} wide: one column");
            let foot = text(&shown, "Example Social, 1 Placeholder Way");
            assert!(foot.y >= second.y + second.h, "{width} wide: the foot {} is under the paragraphs {}", placed(&foot), placed(&second));
        }
        // From right to left: the same pages for a reader of Arabic, with
        // words of Arabic. What was at the left is at the right.
        let arabic = |html: &str| html.replace("<body ", r#"<body dir="rtl" "#);
        const HEADING: &str = "\u{62a}\u{63a}\u{64a}\u{64a}\u{631}\u{627}\u{62a} \u{641}\u{64a} \u{637}\u{644}\u{628}\u{627}\u{62a} \u{627}\u{644}\u{645}\u{631}\u{627}\u{633}\u{644}\u{629}";
        const COMPANY: &str = "\u{634}\u{631}\u{643}\u{629} \u{627}\u{644}\u{623}\u{644}\u{639}\u{627}\u{628}";
        let notice = arabic(NOTICE).replace("Changes to message requests", HEADING);
        for width in [900f32, 360.] {
            let shown = items(&row_at(&notice, width));
            let right = shown.iter().map(|i| i.x + i.w).fold(0f32, f32::max);
            assert!(right <= width + 1., "Arabic, {width} wide: the page reaches {right}");
            let heading = text(&shown, HEADING);
            let logo = shown.iter().find(|i| i.kind == 3 && i.label == "Example Social").expect("the logo keeps its room");
            let column = shown.iter().filter(|i| i.kind == 1 || i.kind == 2).map(|i| i.x + i.w).fold(0f32, f32::max);
            // The logo and the heading start at the right of the column.
            assert!(logo.x + logo.w >= column - 4., "Arabic, {width} wide: the logo is {} in a column that ends at {column}", placed(logo));
            assert!(heading.align == 2 || heading.x + heading.w >= column - 4., "Arabic, {width} wide: the heading is {} in a column that ends at {column}", placed(&heading));
            assert!(heading.y >= logo.y + logo.h, "Arabic, {width} wide: the heading {} is under the logo {}", placed(&heading), placed(logo));
        }
        let review = arabic(REPLAY).replace("Example Games Corp, PO Box 0000.", COMPANY);
        let shown = items(&row_at(&review, 900.));
        let small = shown.iter().find(|i| i.kind == 3 && i.label == "Example Games small").expect("the small logo keeps its room");
        let line = text(&shown, COMPANY);
        assert!(line.x + line.w <= small.x + 1., "Arabic: the words {} are after the logo {}, to its left", placed(&line), placed(small));
        assert!(line.y < small.y + small.h && small.y < line.y + line.h, "Arabic: the words {} are beside the logo {}", placed(&line), placed(small));
        let shown = items(&row_at(&review, 360.));
        let small = shown.iter().find(|i| i.kind == 3 && i.label == "Example Games small").expect("the small logo keeps its room");
        let line = text(&shown, COMPANY);
        assert!(line.y >= small.y + small.h - 1., "Arabic, narrow: the words {} are under the logo {}", placed(&line), placed(small));
    }
}

#[cfg(test)]
mod twenty_third {
    use super::twentieth::{ready, rgb, row_at, text};
    use super::twenty_first::{behind, found};
    use super::twenty_second::{boxed, over, HERO};
    use super::*;

    const COVER: &str = r##"<span style="display:inline-block;margin-left:-40px;width:40px;height:20px;background-color:#ffffff"></span>"##;
    const LINK: &str = r##"href="https://evil.x.io/" style="color:#000000;text-decoration:none""##;

    /// The words of links in sentences were given to the links of their
    /// address by counting: as many stretches of words as links, so the
    /// first stretch is the first link. A link with no words drawn, two
    /// links drawn as one stretch, or one link drawn as two, made the
    /// count come out with every stretch one link off, and what lay over
    /// the words of one link was held against another. Each run now
    /// knows its links.
    #[test]
    fn twenty_third_1_words_are_held_against_their_own_link_and_no_other() {
        ready();
        let page = |inside: &str| format!(r##"<table><tr><td style="font-size:16px;line-height:24px">{inside}</td></tr></table>"##);
        // A link in a sentence whose words are in two runs, the end of
        // the second covered: two stretches of one link.
        let phish = format!(r##"Visit <a {LINK}>www.bank-<span style="font-size:19px">example.com.x.io</span></a><span style="font-size:19px"> .</span>{COVER}"##);
        // After it a link to the same address that shows nothing: two
        // stretches and two links, and the covered one was the second.
        let html = page(&format!("<p>{phish}</p><p>One</p><p>Two</p><p><a {LINK}>&nbsp;</a></p>"));
        let links = anchors(&html).unwrap();
        assert_eq!(links.len(), 2);
        assert!(links[0].pulled, "the parser marks the link");
        assert!(links[0].overlapped, "a link that shows nothing took the cover from the link it lies over");
        assert!(found(&html).is_some(), "the covered link is not warned of");
        // After it two links to the same address side by side, drawn as
        // one stretch: three stretches and three links.
        let html = page(&format!("<p>{phish}</p><p>One</p><p>Two</p><p>See <a {LINK}>a</a><a {LINK}>b</a> too.</p>"));
        let links = anchors(&html).unwrap();
        assert_eq!(links.len(), 3);
        assert!(links[0].overlapped, "two links side by side took the cover from the link it lies over");
        assert!(found(&html).is_some(), "the covered link is not warned of");
        // A link that shows nothing, then the covered link in one
        // stretch, then a link in two stretches that nothing lies over:
        // three stretches and three links, and the cover was the first's.
        let whole = format!(r##"Visit <a {LINK}>www.bank-example.com.x.io</a>{COVER}"##);
        let split = format!(r##"Then <a {LINK}>the <span style="font-size:19px">page</span></a><span style="font-size:19px"> again.</span>"##);
        let html = page(&format!("<p><a {LINK}>&nbsp;</a></p><p>{whole}</p><p>One</p><p>Two</p><p>{split}</p>"));
        let links = anchors(&html).unwrap();
        assert_eq!(links.len(), 3);
        assert!(links[1].overlapped, "a link that shows nothing took the cover from the link it lies over");
        assert!(!links[2].overlapped, "a link in two runs that nothing lies over stayed marked");
        assert!(found(&html).is_some(), "the covered link is not warned of");
    }

    /// The links that have words in a run, as the parser leaves them.
    #[test]
    fn twenty_third_1_a_run_knows_the_links_that_have_words_in_it() {
        ready();
        let read = |html: &str| {
            let (_, leaves) = tree::parse(html).expect("the page is read");
            leaves.iter().filter(|leaf| leaf.src.is_empty()).map(|leaf| (leaf.label.clone(), leaf.anchor, leaf.spans.clone())).collect::<Vec<_>>()
        };
        let a = r#"href="https://one.example.test/""#;
        // Two links to one address side by side: the run leads there all
        // through, is neither of them, and holds both.
        let runs = read(&format!("<p><a {a}>a</a><a {a}>b</a></p>"));
        assert_eq!(runs.len(), 1);
        assert_eq!((runs[0].1, runs[0].2.as_slice()), (0, &[1usize, 2][..]), "{runs:?}");
        // One link alone is its run; a link that shows nothing is in none.
        let runs = read(&format!("<p><a {a}>&nbsp;</a></p><p><a {a}>Open</a></p><p>See <a {a}>this</a> and <a {a}>that</a>.</p>"));
        assert_eq!(runs.len(), 2, "{runs:?}");
        assert_eq!((runs[0].1, runs[0].2.as_slice()), (2, &[2usize][..]), "{runs:?}");
        assert_eq!((runs[1].1, runs[1].2.as_slice()), (0, &[3usize, 4][..]), "{runs:?}");
    }

    /// A picture one pixel wide that does not say how high it is was
    /// taken for a picture of no size, and a picture of unknown height
    /// beside the link, in the cell before it, for one that moves the
    /// link as far as the box pulled up after them.
    #[test]
    fn twenty_third_2_a_picture_of_unknown_height_before_or_beside_the_link_keeps_it_marked() {
        ready();
        let link = r##"<a href="https://evil.x.io/" style="color:#000000;text-decoration:none">www.bank-example.com.x.io</a>"##;
        let warned = Some(("bank-example.com".to_owned(), "evil.x.io".to_owned()));
        let under = |picture: &str| {
            format!(r##"<div style="font-size:16px;line-height:20px">{link}</div>{picture}<div style="margin-top:-400px;width:300px;height:300px;background:#ffffff"></div>"##)
        };
        let html = under(r#"<img src="https://cdn.x.io/spacer.png" width="1" style="display:block">"#);
        assert!(anchors(&html).unwrap()[0].overlapped, "a picture one pixel wide and of unknown height cleared the link");
        assert_eq!(found(&html), warned);
        // One pixel both ways is of no size whatever comes.
        let html = under(r#"<img src="https://cdn.x.io/spacer.png" width="1" height="1" style="display:block">"#);
        assert!(!anchors(&html).unwrap()[0].overlapped, "a picture of one pixel each way kept the link marked");
        // The picture in the cell before the link's: the row is as high
        // as the picture, the link stays at its top, and the box pulled
        // up 200 after the table comes down with the row.
        let beside = |picture: &str| {
            format!(
                r##"<table cellpadding="0" cellspacing="0"><tr><td valign="top">{picture}</td><td valign="top" style="font-size:16px;line-height:20px">{link}</td></tr></table><div style="margin-top:-200px;width:400px;height:100px;background:#ffffff"></div>"##
            )
        };
        let html = beside(r#"<img src="https://cdn.x.io/logo.png" width="100" style="display:block">"#);
        assert!(anchors(&html).unwrap()[0].overlapped, "a picture of unknown height beside the link cleared it");
        assert_eq!(found(&html), warned);
        // Its room known, the box is where it will be: 200 under the link.
        let html = beside(r#"<img src="https://cdn.x.io/logo.png" width="100" height="400" style="display:block;width:100px;height:400px">"#);
        assert!(!anchors(&html).unwrap()[0].overlapped, "a picture of known room beside the link kept it marked");
    }

    /// A cell that stands in more rows than a wider cell that comes to
    /// lie over its column later keeps the column for all its rows.
    #[test]
    fn twenty_third_10_a_column_is_held_for_the_longest_of_the_cells_that_hold_it() {
        let html = r##"<!DOCTYPE html><html><body style="margin:0"><table width="300" cellpadding="0" cellspacing="0"><tr><td width="100" bgcolor="#111111" style="height:20px">A</td><td width="100" rowspan="4" bgcolor="#222222">B</td><td width="100" bgcolor="#333333">C</td></tr><tr><td colspan="2" rowspan="2" bgcolor="#444444" style="height:20px">D</td><td bgcolor="#555555">E</td></tr><tr><td bgcolor="#666666" style="height:20px">F</td></tr><tr><td bgcolor="#777777" style="height:20px">G</td><td bgcolor="#888888">H</td></tr></table></body></html>"##;
        let shown = items(&row_at(html, 900.));
        let placed = |i: &crate::MailItem| format!("{}x{} at {},{}", i.w, i.h, i.x, i.y);
        let (third, last) = (boxed(&shown, 0x333333), boxed(&shown, 0x888888));
        assert!((last.x - third.x).abs() <= 0.5, "the last cell {} is not in the third column {}", placed(&last), placed(&third));
    }

    /// Words on a sweep were held against its two ends only. A grey
    /// between black and yellow is read on each end and is lost where
    /// the sweep is as light as it is.
    #[test]
    fn twenty_third_4_words_on_a_sweep_are_read_all_the_way_along_it() {
        let (ink, backing) = tree::legible_between(0x606060, 0x000000, 0xffff00, 3.);
        assert_eq!(backing, Some(0), "a grey between black and yellow was kept on the sweep, as #{ink:06x}");
        assert!(tree::contrast(ink, 0) >= 3.);
        // Black on the sweep from blue to orange: read at both ends, and
        // a quarter of the way along at less than 4.5 to 1.
        let stops = tree::sweep(0x1877f2, 0xff6600);
        assert_eq!((stops[0], stops[8]), (0x1877f2, 0xff6600));
        let (ink, backing) = tree::legible_between(0xffffff, 0x1877f2, 0xff6600, 4.5);
        match backing {
            Some(on) => assert!(tree::contrast(ink, on) >= 4.5),
            None => assert!(stops.iter().all(|stop| tree::contrast(ink, *stop) >= 4.5), "#{ink:06x} is not read all along the sweep"),
        }
        // Through the whole way from the message to the page.
        let html = r##"<!DOCTYPE html><html><body bgcolor="#ffffff"><div style="background:linear-gradient(to right, #000000, #ffff00);color:#606060;padding:20px;font-size:26px;font-weight:bold">Words on a sweep</div></body></html>"##;
        let shown = items(&row_at(html, 900.));
        let band = shown.iter().find(|i| i.kind == 0 && i.sweep > 0).expect("the sweep is painted");
        let (a, b) = (rgb(band.shade_a_dark), rgb(band.shade_b_dark));
        let at = shown.iter().position(|i| (i.kind == 1 || i.kind == 2) && i.label.contains("Words on a sweep")).expect("the words are on the page");
        let run = &shown[at];
        let read = rgb(run.adapted);
        let backing = Some(&shown[at - 1]).filter(|i| i.kind == 0 && !i.junk_veil && i.background_dark.alpha() == 255 && (i.x, i.y, i.w, i.h) == (run.x, run.y, run.w, run.h));
        match backing {
            Some(backing) => assert!(tree::contrast(read, rgb(backing.background_dark)) >= 3., "#{read:06x} on its own #{:06x}", rgb(backing.background_dark)),
            None => {
                for stop in tree::sweep(a, b) {
                    assert!(tree::contrast(read, stop) >= 3., "#{read:06x} on #{stop:06x} of a sweep from #{a:06x} to #{b:06x}, {:.2} to 1", tree::contrast(read, stop));
                }
            }
        }
    }

    /// A short run has a pixel or two of room over its letters. Set to
    /// the right, or written from right to left, that room reached past
    /// the end of its line: the run was taken to stand partly off the
    /// picture behind its box, and its words were coloured for the
    /// surface under the picture and not for the picture.
    #[test]
    fn twenty_third_5_words_at_the_end_of_their_line_are_on_the_art_behind_them() {
        const ARABIC: &str = "\u{634}\u{631}\u{643}\u{629} \u{627}\u{644}\u{623}\u{644}\u{639}\u{627}\u{628}";
        let solid = || image::RgbaImage::from_pixel(50, 50, image::Rgba([230, 230, 230, 255]));
        let placed = |i: &crate::MailItem| format!("{}x{} at {},{}", i.w, i.h, i.x, i.y);
        let covered = HERO.replace("HOW", "background-size:cover");
        for (what, page, says) in [
            ("set to the right", covered.replace("padding:20px", "padding:0;text-align:right"), "Words over art"),
            ("from right to left", covered.replace("padding:20px", "padding:0").replace("<td ", r#"<td dir="rtl" "#).replace("Words over art", ARABIC), ARABIC),
        ] {
            let (run, under) = over(&page, says, Some(solid()));
            assert!(run.x >= under.x - 0.5 && run.x + run.w <= under.x + under.w + 0.5, "{what}: the words {} reach out of their box {}", placed(&run), placed(&under));
            assert!(run.x + run.w >= under.x + under.w - 0.5, "{what}: the words {} are not at the end of their box {}", placed(&run), placed(&under));
            assert_eq!(rgb(run.adapted), 0, "{what}: words on artwork that covers the box");
        }
    }

    /// Whether a picture behind the words hides the surface was asked of
    /// the whole picture. It is asked of the part under the words, where
    /// that is known. And words on a surface with a picture behind them
    /// that has not come, or lets the surface show, are on that surface:
    /// a dimmed link of junk mail is read against it.
    #[test]
    fn twenty_third_8_the_part_of_a_picture_under_the_words_says_whether_it_hides_the_surface() {
        // Painted in its left half, nothing in its right.
        let half = || image::RgbaImage::from_fn(120, 40, |x, _| if x < 60 { image::Rgba([20, 90, 60, 255]) } else { image::Rgba([0, 0, 0, 0]) });
        let clear = || image::RgbaImage::from_pixel(120, 40, image::Rgba([0, 0, 0, 0]));
        let solid = || image::RgbaImage::from_pixel(50, 50, image::Rgba([230, 230, 230, 255]));
        let stretched = HERO.replace("HOW", "background-size:100% 100%");
        let (run, _) = over(&stretched, "Words over art", Some(half()));
        assert_eq!(rgb(run.adapted), 0, "words on the half of the picture that is painted");
        assert!(!run.surfaced, "the picture is what the words are on");
        let (run, under) = over(&stretched.replace("padding:20px", "padding:20px;text-align:right"), "Words over art", Some(half()));
        let (read, surface) = (rgb(run.adapted), rgb(under.background_dark));
        assert!(tree::contrast(read, surface) >= 4.5, "words on the half that is cut out: #{read:06x} on #{surface:06x}");
        assert!(run.surfaced);
        // The surface, for junk mail.
        let covered = HERO.replace("HOW", "background-size:cover");
        assert!(over(&covered, "Words over art", None).0.surfaced, "the picture has not come: the words are on the surface");
        assert!(over(&covered, "Words over art", Some(clear())).0.surfaced, "a picture of nothing: the words are on the surface");
        assert!(!over(&covered, "Words over art", Some(solid())).0.surfaced, "a picture that hides the surface");
    }

    /// Where the words of a button begin: letters of 14 and more, or
    /// heavy ones. White on the blue that is kept is 4.23 to 1.
    #[test]
    fn twenty_third_9_the_words_of_a_button_on_a_kept_blue_by_their_size_and_weight() {
        for (how, white) in [
            ("font-size:13px", false),
            ("font-size:14px", true),
            ("font-size:13px;font-weight:600", true),
            ("font-size:13px;font-weight:500", false),
        ] {
            let html = format!(
                r##"<!DOCTYPE html><html><body bgcolor="#ffffff"><table cellpadding="0" cellspacing="0"><tr><td bgcolor="#1877f2" style="padding:12px 24px"><a href="https://shop.example.test/a" style="color:#ffffff;font-family:Arial,sans-serif;{how};line-height:20px;text-decoration:none">Buy now</a></td></tr></table></body></html>"##
            );
            let shown = items(&row_at(&html, 900.));
            let run = text(&shown, "Buy now");
            let painted = rgb(behind(&shown, &run).background_dark);
            assert_eq!(painted, 0x1877f2, "{how}: the blue is kept");
            let read = rgb(run.adapted);
            if white {
                assert_eq!(read, 0xffffff, "{how}: the words of a button stay white");
            } else {
                assert!(read != 0xffffff && tree::contrast(read, painted) >= 4.5, "{how}: #{read:06x} on #{painted:06x}, {:.2} to 1", tree::contrast(read, painted));
            }
        }
    }

    /// The margins of `twenty_second_g`, between boxes that hold no words.
    #[test]
    fn twenty_third_9_margins_that_meet_between_boxes_that_hold_no_words() {
        ready();
        SCREEN.with(|screen| screen.borrow_mut().width = 900.);
        let page = |between: &str| {
            format!(r##"<html><body style="margin:0"><div style="margin-bottom:20px;height:30px;background-color:#111111">&nbsp;</div>{between}<p style="margin:0">End</p></body></html>"##)
        };
        let apart = |between: &str| {
            let shown = items(&rows(layout(&page(between)).expect("the page is laid out")).remove(0));
            boxed(&shown, 0x222222).y - (boxed(&shown, 0x111111).y + 30.)
        };
        let gap = apart(r##"<div style="margin-top:-15px"><div style="margin-top:10px;height:30px;background-color:#222222">&nbsp;</div></div>"##);
        assert!((gap - 5.).abs() < 0.01, "20, 15 below nothing and 10 are {gap} apart");
        let gap = apart(r##"<div style="margin-top:-10px"><p style="margin-top:16px;margin-bottom:0px;height:30px;background-color:#222222">&nbsp;</p></div>"##);
        assert!((gap - 10.).abs() < 0.01, "20, 10 below nothing and 16 are {gap} apart");
        let gap = apart(r##"<div style="margin-top:12px"><div style="margin-top:34px;height:30px;background-color:#222222">&nbsp;</div></div>"##);
        assert!((gap - 34.).abs() < 0.01, "20, 12 and 34 are {gap} apart");
    }

    /// A dimmed link of junk mail on a sweep that no one colour is read
    /// on had the colour for its darker end, and nothing behind it.
    #[test]
    fn twenty_third_10_a_dimmed_link_on_a_sweep_no_colour_is_read_on_has_a_surface_of_its_own() {
        let html = r##"<!DOCTYPE html><html><body bgcolor="#ffffff"><div style="background:linear-gradient(to right, #000000, #ffffff);color:#888888;padding:20px;font-size:16px">See <a href="https://shop.example.test/" style="color:#888888">a link on a sweep</a> here</div></body></html>"##;
        let shown = items(&row_at(html, 900.));
        let band = shown.iter().find(|i| i.kind == 0 && i.sweep > 0).expect("the sweep is painted");
        let at = shown.iter().position(|i| (i.kind == 1 || i.kind == 2) && i.label.contains("a link on a sweep")).expect("the words are on the page");
        let run = &shown[at];
        let veil = shown[..at]
            .iter()
            .rev()
            .find(|i| i.kind == 0 && i.junk_veil && i.x >= run.x - 1. && i.x + i.w <= run.x + run.w + 1. && i.y >= run.y - 1. && i.y + i.h <= run.y + run.h + 1.)
            .expect("nothing is painted behind the dimmed link");
        assert_eq!(veil.background.alpha(), 255, "in the message's own colours");
        let on = rgb(veil.background);
        for (theme, ink) in [("light", rgb(run.junk_light)), ("dark", rgb(run.junk_dark))] {
            assert!(tree::contrast(ink, on) >= 4.5, "junk in the {theme} theme: #{ink:06x} on #{on:06x}");
        }
        let ink = rgb(run.junk_adapted);
        if veil.background_dark.alpha() == 255 {
            let on = rgb(veil.background_dark);
            assert!(tree::contrast(ink, on) >= 4.5, "junk in the adapted page: #{ink:06x} on #{on:06x}");
        } else {
            for stop in tree::sweep(rgb(band.shade_a_dark), rgb(band.shade_b_dark)) {
                assert!(tree::contrast(ink, stop) >= 4.5, "junk in the adapted page: #{ink:06x} on #{stop:06x}");
            }
        }
        // A link on one colour needs none.
        let html = r##"<!DOCTYPE html><html><body bgcolor="#ffffff"><div style="background:#1877f2;color:#ffffff;padding:20px;font-size:16px">See <a href="https://shop.example.test/" style="color:#ffffff">a link on a colour</a> here</div></body></html>"##;
        assert!(items(&row_at(html, 900.)).iter().all(|i| !i.junk_veil));
    }

    /// A page shown smaller moves a picture behind a box by the same share.
    #[test]
    fn twenty_third_10_a_page_shown_smaller_keeps_a_picture_where_its_box_is() {
        ready();
        let mut items = vec![crate::MailItem {
            x: 10.,
            w: 100.,
            nudge_x: 12.,
            nudge_y: 8.,
            ..Default::default()
        }];
        shrunk(&mut items, 0.5);
        assert_eq!((items[0].x, items[0].w, items[0].nudge_x, items[0].nudge_y), (5., 50., 6., 4.));
        // And a picture at its own size is drawn at that share of it.
        assert_eq!(items[0].backdrop_scale, 0.5);
    }
}

#[cfg(test)]
mod twenty_fourth {
    use super::twentieth::{ready, rgb, row_at, text};
    use super::twenty_second::shown_over;
    use super::*;

    const COVER: &str = r##"<span style="display:inline-block;margin-left:-40px;width:40px;height:20px;background-color:#ffffff"></span>"##;
    const LINK: &str = r##"href="https://evil.x.io/" style="color:#000000;text-decoration:none""##;

    /// Inside one run the stretches of linked words were still given to
    /// the run's links in order, when there were as many of the one as of
    /// the other. A link broken over two lines is two stretches, two
    /// links side by side are one, and a link of a mark that takes no
    /// room is none: the count came out even with every stretch one link
    /// off, and the covered end of the first link was held against
    /// another. A stretch is now held against every link of its run that
    /// leads where it leads.
    #[test]
    fn twenty_fourth_1_a_stretch_is_held_against_every_link_of_its_run_that_leads_there() {
        ready();
        let page = |after: &str| {
            format!(r##"<table><tr><td style="font-size:16px;line-height:24px"><a {LINK}>Visit<br>www.bank-example.com.x.io</a> {after}{COVER}</td></tr></table>"##)
        };
        for (what, after, count) in [
            ("two links side by side", format!("<a {LINK}>a</a><a {LINK}>b</a>"), 3),
            ("a link of a mark that takes no room", format!("<a {LINK}>&#8206;</a>"), 2),
        ] {
            let html = page(&after);
            let links = anchors(&html).unwrap();
            assert_eq!(links.len(), count, "{what}");
            assert!(links[0].pulled, "{what}: the parser marks the link");
            assert!(links[0].overlapped, "{what}: the link whose end is covered was cleared");
            // And on the page as the pane lays it out, at its own width.
            for width in [680., 900.] {
                let (drawn, under) = covered_at(&html, width, HERE);
                assert!(under.contains(&0), "{what}, {width} wide: of the links drawn {drawn:?}, {under:?} are covered");
            }
        }
        // A link to another address in the same run is not held against it.
        let html = page(r##"<a href="https://www.example.org/" style="color:#000000">a</a>"##);
        let (drawn, under) = covered_at(&html, 680., HERE);
        assert!(under.contains(&1), "the link under the cover: of {drawn:?}, {under:?} are covered");
        let html = format!(
            r##"<table><tr><td style="font-size:16px;line-height:24px"><a href="https://www.example.org/" style="color:#000000">An honest link far before it</a>, and then a great many words to fill the line, <a {LINK}>www.bank-example.com.x.io</a>{COVER}</td></tr></table>"##
        );
        let (drawn, under) = covered_at(&html, 1200., HERE);
        assert_eq!((drawn.as_slice(), under.as_slice()), (&[0usize, 1][..], &[1usize][..]), "a link to another address in the run of a covered link");
    }

    /// A mark that takes no room is no word: a link of nothing else has
    /// no words in any run, and it puts no space between two words.
    #[test]
    fn twenty_fourth_1_marks_that_take_no_room_are_not_words() {
        let a = r#"href="https://one.example.test/""#;
        let (_, leaves) = tree::parse(&format!("<p>See <a {a}>this</a> <a {a}>&#8206;</a><a {a}>&#8203;&#8288;</a> now</p>")).expect("the page is read");
        assert_eq!(leaves.len(), 1);
        assert_eq!(leaves[0].spans, [1], "{:?}", leaves[0].label);
        assert!(!tree::shows('\u{200e}') && !tree::shows('\u{202e}') && !tree::shows('\u{2066}') && !tree::shows('\u{feff}') && !tree::shows(' '));
        assert!(tree::shows('a') && tree::shows('\u{627}'));
        // A joiner written by its name between two halves of a word.
        let (_, leaves) = tree::parse("<p><span>foo</span>&zwnj;<span>bar</span></p>").expect("the page is read");
        assert_eq!(leaves[0].label.chars().filter(|c| c.is_whitespace()).count(), 0, "{:?}", leaves[0].label);
    }

    /// A picture of unknown height that stands in the line before the
    /// link, in a cell of two rows beside the link's row, or in the link
    /// itself before its words, was taken to move the link as far as the
    /// box pulled up after them.
    #[test]
    fn twenty_fourth_2_a_picture_of_unknown_height_in_the_line_the_table_or_the_link_keeps_it_marked() {
        ready();
        let link = format!("<a {LINK}>www.bank-example.com.x.io</a>");
        let cover = r##"<div style="margin-top:-200px;width:400px;height:100px;background:#ffffff"></div>"##;
        let picture = |how: &str| format!(r#"<img src="https://cdn.x.io/badge.png" width="40"{how}>"#);
        for (what, html) in [
            (
                "in the line before the link, at its top",
                format!(r##"<div style="font-size:16px;line-height:20px">{} {link}</div>{cover}"##, picture(r#" style="vertical-align:top""#)),
            ),
            (
                "in a cell of two rows, beside the link in the second",
                format!(
                    r##"<table cellpadding="0" cellspacing="0"><tr><td rowspan="2" valign="top">{}</td><td valign="top" style="font-size:16px;line-height:20px">A line</td></tr><tr><td valign="top" style="font-size:16px;line-height:20px">{link}</td></tr></table>{cover}"##,
                    picture(r#" style="display:block""#)
                ),
            ),
            (
                "in the link, before its words",
                format!(r##"<div style="font-size:16px;line-height:20px"><a {LINK}>{}www.bank-example.com.x.io</a></div>{cover}"##, picture(r#" style="display:block""#)),
            ),
        ] {
            let links = anchors(&html).unwrap();
            assert!(links[0].pulled, "{what}: the parser marks the link");
            assert!(links[0].overlapped, "{what}: the link was cleared");
        }
        // With the room of the picture known the link is cleared: the
        // rows are 200 each, the link is at the top of the second, and
        // the box is where it will be, from 320 to 380.
        let cover = r##"<div style="margin-top:-80px;width:400px;height:60px;background:#ffffff"></div>"##;
        let known = r#" height="400" style="display:block;width:40px;height:400px""#;
        let html = format!(
            r##"<table cellpadding="0" cellspacing="0"><tr><td rowspan="2" valign="top">{}</td><td valign="top" style="font-size:16px;line-height:20px">A line</td></tr><tr><td valign="top" style="font-size:16px;line-height:20px">{link}</td></tr></table>{cover}"##,
            picture(known)
        );
        assert!(!anchors(&html).unwrap()[0].overlapped, "a picture of known room in a cell of two rows kept the link marked");
    }

    /// The surface behind a dimmed link of junk mail was behind its whole
    /// run: black, behind the black words around the link. And it was
    /// painted over a picture that hides the sweep.
    #[test]
    fn twenty_fourth_3_the_surface_behind_a_dimmed_link_is_behind_the_link_only() {
        let html = r##"<!DOCTYPE html><html><body bgcolor="#ffffff"><div style="background:linear-gradient(to right, #000000, #ffffff);color:#000000;padding:20px;font-size:16px">Words before <a href="https://shop.example.test/" style="color:#888888">a link on a sweep</a> and words after it</div></body></html>"##;
        let shown = items(&row_at(html, 900.));
        let placed = |i: &crate::MailItem| format!("{}x{} at {},{}", i.w, i.h, i.x, i.y);
        let run = text(&shown, "a link on a sweep");
        let veils: Vec<&crate::MailItem> = shown.iter().filter(|i| i.junk_veil).collect();
        assert_eq!(veils.len(), 1, "one surface, behind the one link");
        let veil = veils[0];
        assert!(
            veil.x > run.x + 20. && veil.x + veil.w < run.x + run.w - 20. && veil.y >= run.y - 1. && veil.y + veil.h <= run.y + run.h + 1.,
            "the surface {} is behind more than the link, in a run {}",
            placed(veil),
            placed(&run)
        );
        // The link is read on its surface, in the message's own colours
        // and in the adapted page.
        assert_eq!(veil.background.alpha(), 255);
        let on = rgb(veil.background);
        for (theme, ink) in [("light", rgb(run.junk_light)), ("dark", rgb(run.junk_dark))] {
            assert!(tree::contrast(ink, on) >= 4.5, "junk in the {theme} theme: #{ink:06x} on #{on:06x}");
        }
        if veil.background_dark.alpha() == 255 {
            let (ink, on) = (rgb(run.junk_adapted), rgb(veil.background_dark));
            assert!(tree::contrast(ink, on) >= 4.5, "junk in the adapted page: #{ink:06x} on #{on:06x}");
        }
        // A picture over the sweep. Until it has come the link is on the
        // sweep and has its surface; once it hides the sweep there is none.
        let art = r##"<!DOCTYPE html><html><body bgcolor="#ffffff" style="margin:0"><div style="background:linear-gradient(to right, #000000, #ffffff)"><table width="600" cellpadding="0" cellspacing="0"><tr><td width="600" height="200" valign="top" style="width:600px;height:200px;background-image:url(https://img.example.test/mark.png);background-size:cover;padding:20px;font-size:16px;line-height:24px"><a href="https://shop.example.test/" style="color:#888888;text-decoration:none">A link over art</a></td></tr></table></div></body></html>"##;
        let solid = image::RgbaImage::from_pixel(50, 50, image::Rgba([230, 230, 230, 255]));
        assert!(shown_over(art, None).iter().any(|i| i.junk_veil), "the picture has not come: the link is on the sweep");
        assert!(shown_over(art, Some(solid)).iter().all(|i| !i.junk_veil), "a surface is painted over the picture that hides the sweep");
    }

    /// A preformatted run that began in a link was that link all
    /// through, whatever came after the link in it.
    #[test]
    fn twenty_fourth_4_a_preformatted_run_is_a_link_only_when_all_of_it_is() {
        let read = |html: &str| {
            let (_, leaves) = tree::parse(html).expect("the page is read");
            leaves.iter().map(|leaf| (leaf.label.clone(), leaf.link.clone(), leaf.anchor, leaf.spans.clone())).collect::<Vec<_>>()
        };
        let runs = read(r#"<pre><a href="https://evil.x.io/">first</a> unlinked <a href="https://other.example/">second</a></pre>"#);
        assert_eq!(runs.len(), 1, "{runs:?}");
        assert!(runs[0].0.contains("unlinked") && runs[0].0.contains("second"), "{runs:?}");
        assert_eq!((runs[0].1.as_str(), runs[0].2, runs[0].3.as_slice()), ("", 0, &[1usize, 2][..]), "{runs:?}");
        // Two links to one address: the run leads there and is neither.
        let runs = read(r#"<pre><a href="https://one.example.test/">first</a><a href="https://one.example.test/">second</a></pre>"#);
        assert_eq!((runs[0].1.is_empty(), runs[0].2, runs[0].3.as_slice()), (false, 0, &[1usize, 2][..]), "{runs:?}");
        // One link and nothing else is that link.
        let runs = read(r#"<pre><a href="https://one.example.test/">only</a></pre>"#);
        assert_eq!((runs[0].1.is_empty(), runs[0].2), (false, 1), "{runs:?}");
    }
}

#[cfg(test)]
mod twenty_fifth {
    use super::twentieth::{ready, row_at, text};
    use super::*;

    const COVER: &str = r##"<span style="display:inline-block;margin-left:-40px;width:40px;height:20px;background-color:#ffffff"></span>"##;
    const LINK: &str = r##"href="https://evil.x.io/" style="color:#000000;text-decoration:none""##;

    /// A link with words in two runs, the first drawn as a link and
    /// under nothing, the second painted plain and covered: the plain run
    /// gave no stretch of linked words, was passed over, and the first
    /// run cleared the link.
    #[test]
    fn twenty_fifth_1_a_covered_run_that_is_painted_plain_covers_the_links_in_it() {
        ready();
        for (what, html) in [
            (
                "a link that is a box, with an anchor that only names a place around its second line",
                format!(
                    r##"<table><tr><td style="font-size:16px;line-height:24px"><a {LINK};display:block"><div>Click</div><div><a name="x">www.bank-example.com.x.io</a>{COVER}</div></a></td></tr></table>"##,
                    LINK = LINK.trim_end_matches('"')
                ),
            ),
            (
                "a link whose end is written as it stands",
                format!(r##"<table><tr><td style="font-size:16px;line-height:24px"><a {LINK}>Sign in: <span style="white-space:pre">www.bank-example.com.x.io</span></a>{COVER}</td></tr></table>"##),
            ),
        ] {
            let links = anchors(&html).unwrap();
            assert_eq!(links.len(), 1, "{what}");
            assert!(links[0].pulled, "{what}: the parser marks the link");
            assert!(links[0].overlapped, "{what}: the link whose end is covered was cleared");
            for width in [680., 900.] {
                let (drawn, under) = covered_at(&html, width, HERE);
                assert!(under.contains(&0), "{what}, {width} wide: of the links drawn {drawn:?}, {under:?} are covered");
            }
        }
        // An anchor that only names a place ends nothing of the link it is in.
        let (_, leaves) = tree::parse(r##"<a href="https://one.example.test/" style="display:block;padding:8px;background:#1877f2"><a name="x">Open</a></a>"##).expect("the page is read");
        assert!(leaves[0].style.button && !leaves[0].link.is_empty(), "the words of a button that is a link");
    }

    /// Three more pictures of unknown height that were passed over: one
    /// in a box that says how high it is, which takes the picture into
    /// itself and moves the link in it; one in a table that is laid out
    /// as a block, whose rows are a table all the same; one that says a
    /// height of nothing.
    #[test]
    fn twenty_fifth_2_a_picture_in_a_box_of_set_height_in_rows_without_a_table_or_of_no_height_keeps_the_link_marked() {
        ready();
        let link = format!("<a {LINK}>www.bank-example.com.x.io</a>");
        let cover = r##"<div style="margin-top:-200px;width:400px;height:100px;background:#ffffff"></div>"##;
        let picture = r#"<img src="https://cdn.x.io/badge.png" width="40" style="display:block">"#;
        let held = |how: &str| format!(r##"<div style="{how}">{picture}<div style="font-size:16px;line-height:20px">{link}</div></div>{cover}"##);
        for (what, html) in [
            ("in a box 300 high, before the link", held("height:300px")),
            ("in a box at least 300 high, before the link", held("min-height:300px")),
            (
                "in a cell of two rows of a table laid out as a block",
                format!(
                    r##"<table style="display:block" cellpadding="0" cellspacing="0"><tr><td rowspan="2" valign="top">{picture}</td><td valign="top" style="font-size:16px;line-height:20px">A line</td></tr><tr><td valign="top" style="font-size:16px;line-height:20px">{link}</td></tr></table>{cover}"##
                ),
            ),
            (
                "that says a height of nothing, after the link",
                format!(
                    r##"<div style="font-size:16px;line-height:20px">{link}</div><img src="https://cdn.x.io/badge.png" style="display:block;width:40px;height:0px"><div style="margin-top:-400px;width:300px;height:300px;background:#ffffff"></div>"##
                ),
            ),
        ] {
            let links = anchors(&html).unwrap();
            assert!(links[0].pulled, "{what}: the parser marks the link");
            assert!(links[0].overlapped, "{what}: the link was cleared");
        }
        // A box of set height with no picture in it settles as it is: the
        // link at its top, the pulled box 100 under it.
        let html = format!(r##"<div style="height:300px"><div style="font-size:16px;line-height:20px">{link}</div></div>{cover}"##);
        assert!(!anchors(&html).unwrap()[0].overlapped, "a box of set height kept the link marked");
    }

    /// The surface behind a dimmed link was one box around all its
    /// words. Around a link that goes over the end of a line, or that
    /// stands among words running the other way, that box holds words
    /// that are not the link's.
    #[test]
    fn twenty_fifth_3_the_surface_behind_a_dimmed_link_follows_its_lines() {
        let placed = |i: &crate::MailItem| format!("{}x{} at {},{}", i.w, i.h, i.x, i.y);
        let html = r##"<!DOCTYPE html><html><body bgcolor="#ffffff"><div style="background:linear-gradient(to right, #000000, #ffffff);color:#000000;padding:20px;font-size:16px;line-height:24px">Words before <a href="https://shop.example.test/" style="color:#888888">a link that is long enough to go over the end of its line and some way into the next one</a> and words after it</div></body></html>"##;
        let shown = items(&row_at(html, 380.));
        let run = text(&shown, "a link that is long enough");
        assert!(run.h >= 47., "the run {} is on two lines or more", placed(&run));
        let veils: Vec<&crate::MailItem> = shown.iter().filter(|i| i.junk_veil).collect();
        assert!(veils.len() >= 2, "one surface for each line of the link: {:?}", veils.iter().map(|i| placed(i)).collect::<Vec<_>>());
        for veil in &veils {
            assert!(veil.h <= 25., "a surface {} is higher than a line, in a run {}", placed(veil), placed(&run));
            assert!(veil.x >= run.x - 1. && veil.x + veil.w <= run.x + run.w + 1. && veil.y >= run.y - 1. && veil.y + veil.h <= run.y + run.h + 1., "a surface {} is out of its run {}", placed(veil), placed(&run));
        }
        // The first line begins with words that are not the link's.
        let first = veils.iter().min_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
        assert!(first.x > run.x + 20., "the surface {} of the first line is behind the words before the link, in a run {}", placed(first), placed(&run));
        // The last line ends with words that are not the link's.
        let last = veils.iter().max_by(|a, b| a.y.total_cmp(&b.y)).unwrap();
        assert!(last.y + last.h < run.y + run.h - 20. || last.x + last.w < run.x + run.w - 20., "the surface {} of the last line is behind the words after the link, in a run {}", placed(last), placed(&run));
        // From right to left, a link of Arabic words and then English
        // ones, with more English words after it: the English words of
        // the link and those after it are one stretch from left to right,
        // and the Arabic words of the link are on its other side.
        const ONE: &str = "\u{634}\u{631}\u{643}\u{629}";
        const TWO: &str = "\u{627}\u{644}\u{623}\u{644}\u{639}\u{627}\u{628}";
        let html = format!(
            r##"<!DOCTYPE html><html><body bgcolor="#ffffff"><div dir="rtl" style="background:linear-gradient(to right, #000000, #ffffff);color:#000000;padding:20px;font-size:16px;line-height:24px">{ONE} <a href="https://shop.example.test/" style="color:#888888">{TWO} linked</a> words that are not linked {ONE}</div></body></html>"##
        );
        let shown = items(&row_at(&html, 900.));
        let run = text(&shown, "words that are not linked");
        let veils: Vec<&crate::MailItem> = shown.iter().filter(|i| i.junk_veil).collect();
        let said: Vec<String> = veils.iter().map(|i| placed(i)).collect();
        assert_eq!(veils.len(), 2, "one surface for each side of the link: {said:?} in a run {}", placed(&run));
        let (left, right) = (veils.iter().map(|i| i.x).fold(f32::MAX, f32::min), veils.iter().map(|i| i.x + i.w).fold(f32::MIN, f32::max));
        let wide: f32 = veils.iter().map(|i| i.w).sum();
        assert!(right - left > wide + 40., "the words between the two sides of the link are behind its surface: {said:?}");
    }

    /// Space before the first words of a preformatted run is of no link:
    /// the run is the link its words are in.
    #[test]
    fn twenty_fifth_5_a_preformatted_link_after_space_is_still_a_link() {
        for html in [
            "<pre>  <a href=\"https://one.example.test/\">only</a></pre>",
            "<div style=\"white-space:pre\">  <a href=\"https://one.example.test/\">only</a>  </div>",
        ] {
            let (_, leaves) = tree::parse(html).expect("the page is read");
            assert_eq!(leaves.len(), 1, "{html}");
            assert_eq!((leaves[0].link.is_empty(), leaves[0].anchor, leaves[0].spans.as_slice()), (false, 1, &[1usize][..]), "{html}: {:?}", leaves[0].label);
        }
        // Words before it are of no link, and then the run is none.
        let (_, leaves) = tree::parse("<pre>See <a href=\"https://one.example.test/\">this</a></pre>").expect("the page is read");
        assert_eq!((leaves[0].link.as_str(), leaves[0].anchor), ("", 0));
    }
}

#[cfg(test)]
mod twenty_sixth {
    use super::twentieth::ready;
    use super::twenty_first::found;
    use super::*;

    const LINK: &str = r##"href="https://evil.x.io/" style="color:#000000;text-decoration:none""##;
    const WHITE: &str = r##"<div style="width:400px;height:20px;background:#ffffff"></div>"##;

    fn warned() -> Option<(String, String)> {
        Some(("bank-example.com".to_owned(), "evil.x.io".to_owned()))
    }

    fn line() -> String {
        format!(r##"<div style="font-size:16px;line-height:20px"><a {LINK}>www.bank-example.com.x.io</a></div>"##)
    }

    /// The margin under a box pulls the box after it, and the margin
    /// beside a box in a line pulls the next in the line. The box that
    /// is moved has no such margin itself, and was not held against the
    /// link it is moved over.
    #[test]
    fn twenty_sixth_1_a_box_moved_by_the_margin_of_the_one_before_it_covers_the_link() {
        ready();
        let line = line();
        for (what, html, honest) in [
            (
                "after a box that paints nothing and has a margin below nothing under it",
                format!(r##"{line}<div style="margin-bottom:-20px"></div>{WHITE}"##),
                format!(r##"{line}<div></div>{WHITE}"##),
            ),
            (
                "after the paragraph of the link, which has that margin itself",
                format!(r##"<p style="margin:0 0 -20px 0;font-size:16px;line-height:20px"><a {LINK}>www.bank-example.com.x.io</a></p>{WHITE}"##),
                format!(r##"<p style="margin:0;font-size:16px;line-height:20px"><a {LINK}>www.bank-example.com.x.io</a></p>{WHITE}"##),
            ),
            (
                "in the line after a link with that margin beside it",
                format!(
                    r##"<div style="font-size:16px;line-height:20px"><a href="https://evil.x.io/" style="display:inline-block;margin-right:-100px;color:#000000;text-decoration:none">www.bank-example.com.x.io</a><span style="display:inline-block;width:100px;height:20px;background:#ffffff"></span></div>"##
                ),
                format!(
                    r##"<div style="font-size:16px;line-height:20px"><a href="https://evil.x.io/" style="display:inline-block;color:#000000;text-decoration:none">www.bank-example.com.x.io</a><span style="display:inline-block;width:100px;height:20px;background:#ffffff"></span></div>"##
                ),
            ),
        ] {
            let links = anchors(&html).unwrap();
            assert!(links[0].overlapped, "{what}: the link was not marked, or was cleared");
            assert_eq!(found(&html), warned(), "{what}");
            // Nothing pulled, the same boxes lie beside the link and not over it.
            assert!(!anchors(&honest).unwrap()[0].overlapped, "{what}: marked with no margin below nothing");
            assert_eq!(found(&honest), None, "{what}");
        }
        // After a pull that reaches nothing, a painted box next to a link
        // is next to it as it would be without the pull: the two meet,
        // and the box is not over the words.
        let html = format!(r##"<div style="margin-bottom:-1px;height:10px"></div><p>Above</p>{line}<div style="height:20px;background:#eeeeee"></div>"##);
        let links = anchors(&html).unwrap();
        assert!(links[0].pulled, "the parser marks every link that something painted after a pull could lie over");
        assert!(!links[0].overlapped, "a box that only meets the link was taken to lie over it");
        assert_eq!(found(&html), None);
    }

    /// Pulls too small to count, one in another or one after another:
    /// each was passed over, and together they move a box a line up.
    #[test]
    fn twenty_sixth_2_small_pulls_that_add_up_cover_the_link() {
        ready();
        let line = line();
        let nested = |how: &str, deep: usize| format!("{line}{}{WHITE}{}", format!(r##"<div style="{how}">"##).repeat(deep), "</div>".repeat(deep));
        for (what, html) in [
            ("ten boxes one in another, each two up", nested("padding-top:1px;margin-top:-3px", 10)),
            ("seven boxes that clip, one in another, each three up", nested("overflow:hidden;margin-top:-3px", 7)),
            ("ten boxes one after another, each two up", format!("{line}{}{WHITE}", r##"<div style="padding-top:1px;margin-bottom:-3px"></div>"##.repeat(10))),
            ("eleven boxes one after another, each 1.9 up", format!("{line}{}{WHITE}", r##"<div style="padding-top:1px;margin-bottom:-2.9px"></div>"##.repeat(11))),
        ] {
            let links = anchors(&html).unwrap();
            assert!(links[0].overlapped, "{what}: the link was not marked, or was cleared");
            assert_eq!(found(&html), warned(), "{what}");
        }
    }

    /// A picture of unknown height above the link in its own cell, and
    /// another cell that is the higher one: the row is as high as that
    /// cell, the box pulled up after the table stays where it is, and
    /// the picture, come, moves the link down to it. The same of two
    /// boxes in a line and of two that float.
    #[test]
    fn twenty_sixth_3_a_picture_above_the_link_in_its_own_cell_keeps_it_marked_beside_a_higher_cell() {
        ready();
        let line = line();
        let cover = r##"<div style="margin-top:-200px;width:400px;height:100px;background:#ffffff"></div>"##;
        let loose = r#"<img src="https://cdn.x.io/logo.png" width="100" style="display:block">"#;
        let known = r#"<img src="https://cdn.x.io/logo.png" width="100" height="40" style="display:block;width:100px;height:40px">"#;
        let table = |picture: &str| {
            format!(
                r##"<table cellpadding="0" cellspacing="0"><tr><td valign="top">{picture}{line}</td><td valign="top"><div style="width:50px;height:300px"></div></td></tr></table>{cover}"##
            )
        };
        let in_line = |picture: &str| {
            format!(
                r##"<div><div style="display:inline-block;vertical-align:top;width:300px">{picture}{line}</div><div style="display:inline-block;vertical-align:top;width:50px;height:300px"></div></div>{cover}"##
            )
        };
        let floated = |picture: &str| {
            format!(
                r##"<div style="float:left;width:300px">{picture}{line}</div><div style="float:left;width:50px;height:300px"></div><div style="clear:both"></div>{cover}"##
            )
        };
        for (what, html) in [("two cells", table(loose)), ("two boxes in a line", in_line(loose)), ("two boxes that float", floated(loose))] {
            let links = anchors(&html).unwrap();
            assert!(links[0].pulled, "{what}: the parser marks the link");
            assert!(links[0].overlapped, "{what}: the link was cleared");
            assert_eq!(found(&html), warned(), "{what}");
        }
        // Its room known, the link is where it will be: 40 down, and the
        // box from 100 to 200.
        assert!(!anchors(&table(known)).unwrap()[0].overlapped, "a picture of known room kept the link marked");
    }

    /// A picture as wide as its room and ten high, with no width said
    /// in its tag: a table asks it how wide it would be, and the answer
    /// is the picture's own once it has come. The cell of the link
    /// beside it is then narrower, and its words go where they were not.
    #[test]
    fn twenty_sixth_4_a_picture_as_wide_as_its_room_is_of_unknown_room_in_a_table() {
        ready();
        let line = line();
        let cover = r##"<div style="margin-top:-200px;width:400px;height:100px;background:#ffffff"></div>"##;
        let beside = |picture: &str| {
            format!(
                r##"<div style="height:300px"></div><table cellpadding="0" cellspacing="0"><tr><td valign="top">{picture}</td><td valign="top">{line}</td></tr></table>{cover}"##
            )
        };
        let html = beside(r#"<img src="https://cdn.x.io/wide.png" style="display:block;width:100%;height:10px">"#);
        let links = anchors(&html).unwrap();
        assert!(links[0].pulled, "the parser marks the link");
        assert!(links[0].overlapped, "a picture that says a share for its width cleared the link");
        assert_eq!(found(&html), warned());
        // Its width said in pixels in its style, nothing of its room
        // follows from the picture: the box is from 120 to 220, a hundred
        // above the link.
        let html = beside(r#"<img src="https://cdn.x.io/wide.png" style="display:block;width:100px;height:10px">"#);
        assert!(!anchors(&html).unwrap()[0].overlapped, "a picture that says its width and its height kept the link marked");
    }

    /// Space before the first words of a preformatted run gave the run
    /// the look of the space: a link that says it is not underlined was
    /// then drawn as a link among words, underlined.
    #[test]
    fn twenty_sixth_8_a_preformatted_link_after_space_has_the_look_of_the_link() {
        let (_, leaves) = tree::parse("<pre>  <a href=\"https://one.example.test/\" style=\"text-decoration:none\">only</a></pre>").expect("the page is read");
        assert_eq!(leaves.len(), 1);
        assert!(!leaves[0].link.is_empty() && leaves[0].style.undecorated, "{:?}", leaves[0].label);
        assert!(leaves[0].native(), "the link is not one the reader can follow as a whole");
    }
}

#[cfg(test)]
mod twenty_seventh {
    use super::twentieth::ready;
    use super::twenty_first::found;
    use super::*;

    const LINK: &str = r##"href="https://evil.x.io/" style="color:#000000;text-decoration:none""##;

    fn warned() -> Option<(String, String)> {
        Some(("bank-example.com".to_owned(), "evil.x.io".to_owned()))
    }

    fn line() -> String {
        format!(r##"<div style="font-size:16px;line-height:20px"><a {LINK}>www.bank-example.com.x.io</a></div>"##)
    }

    /// A rule paints as a box does, and was not told to the links before
    /// it: pulled over one, or moved over one by the margin of the box
    /// before it, it left the link unmarked.
    #[test]
    fn twenty_seventh_1_a_rule_that_is_pulled_or_moved_over_a_link_covers_it() {
        ready();
        let line = line();
        let rule = |margin: &str| format!(r##"<hr style="margin:{margin};height:20px;border:0;background:#ffffff">"##);
        for (what, html) in [
            ("a rule pulled up a line", format!("{line}{}", rule("-20px 0 0 0"))),
            ("a rule after a box with a margin below nothing under it", format!(r##"{line}<div style="margin-bottom:-20px"></div>{}"##, rule("0"))),
        ] {
            let links = anchors(&html).unwrap();
            assert!(links[0].pulled, "{what}: the parser does not mark the link");
            assert!(links[0].overlapped, "{what}: the link was cleared");
            assert_eq!(found(&html), warned(), "{what}");
        }
        // The same rule under the link, with nothing pulled.
        let html = format!("{line}{}", rule("0"));
        let links = anchors(&html).unwrap();
        assert!(!links[0].pulled && !links[0].overlapped, "a rule under a link marked it");
        assert_eq!(found(&html), None);
    }

    /// What the tag of a picture says of its size is a guess until the
    /// picture has come: wherever the style leaves the width or the
    /// height to the picture, the picture's own takes the place of it.
    #[test]
    fn twenty_seventh_2_a_picture_whose_style_leaves_a_side_to_it_is_of_unknown_room() {
        ready();
        let line = line();
        let cover = r##"<div style="margin-top:-200px;width:400px;height:100px;background:#ffffff"></div>"##;
        // As wide as its room, in a table, with a width of ten in its
        // tag: come 5000 wide, it takes the room of the cell beside it.
        let beside = |picture: &str| {
            format!(
                r##"<div style="height:300px"></div><table cellpadding="0" cellspacing="0"><tr><td valign="top">{picture}</td><td valign="top">{line}</td></tr></table>{cover}"##
            )
        };
        let html = beside(r#"<img src="https://cdn.x.io/wide.png" width="10" style="display:block;width:100%;height:10px">"#);
        let links = anchors(&html).unwrap();
        assert!(links[0].pulled, "the parser marks the link");
        assert!(links[0].overlapped, "a picture as wide as its room, with a width in its tag, cleared the link");
        assert_eq!(found(&html), warned());
        // A hundred wide and ten high by its tag, a hundred wide and as
        // high as it likes by its style, and pulled up thirty: come 200
        // high, it is over what its tag kept it from.
        let pulled = |how: &str| {
            format!(
                r##"{line}<p>One</p><p>Two</p><p>Three</p><img src="https://cdn.x.io/tall.png" width="100" height="10" style="display:block;margin-top:-30px;{how}">"##
            )
        };
        let html = pulled("width:100px;height:auto");
        assert!(anchors(&html).unwrap()[0].overlapped, "a pulled picture whose height is left to it cleared the link");
        assert_eq!(found(&html), warned());
        // The same after a pull that is not its own.
        let html = format!(
            r##"{line}<p>One</p><p>Two</p><p>Three</p><div style="margin-bottom:-2px;height:2px"></div><img src="https://cdn.x.io/tall.png" width="100" height="10" style="display:block;width:100px;height:auto">"##
        );
        assert!(anchors(&html).unwrap()[0].overlapped, "a picture after a pull whose height is left to it cleared the link");
        // Both said in its style, it is where it will be: three paragraphs under the link.
        let html = pulled("width:100px;height:10px");
        let links = anchors(&html).unwrap();
        assert!(links[0].pulled, "the parser marks the link");
        assert!(!links[0].overlapped, "a pulled picture of known room, three paragraphs down, kept the link marked");
        assert_eq!(found(&html), None);
    }

    /// Letters in a line of no height are drawn over the line before
    /// them, with no margin below nothing anywhere in the message.
    #[test]
    fn twenty_seventh_3_letters_in_lines_too_close_to_hold_them_cover_the_link_before_them() {
        ready();
        let line = line();
        let over = |leading: &str| format!(r##"{line}<div style="height:1px;font-size:24px;line-height:{leading};color:#ffffff">MMMMMMMMMMMMMMMM</div>"##);
        let html = over("0px");
        let links = anchors(&html).unwrap();
        assert!(links[0].pulled, "the parser does not mark the link");
        assert!(links[0].overlapped, "letters drawn over the link cleared it");
        assert_eq!(found(&html), warned());
        // In a line that holds them they are under the link, and nothing is marked.
        let html = over("28px");
        let links = anchors(&html).unwrap();
        assert!(!links[0].pulled && !links[0].overlapped, "letters in a line of their own marked the link before them");
        assert_eq!(found(&html), None);
        // Text of no size in a line of no height, as a spacer or a hidden
        // opening line has it, is nothing drawn: it marks nothing.
        let html = format!(r##"<div style="font-size:0;line-height:0">Opening words</div>{line}<table><tr><td style="font-size:0;line-height:0">&nbsp;</td></tr></table><div style="background:#eeeeee;height:20px"></div>"##);
        let links = anchors(&html).unwrap();
        assert!(!links[0].pulled && !links[0].overlapped, "a spacer of no size marked the link");
    }
}

#[cfg(test)]
mod twenty_eighth {
    use super::twentieth::ready;
    use super::twenty_first::found;
    use super::*;

    const LINK: &str = r##"href="https://evil.x.io/" style="color:#000000;text-decoration:none""##;

    fn warned() -> Option<(String, String)> {
        Some(("bank-example.com".to_owned(), "evil.x.io".to_owned()))
    }

    /// The link itself in lines too close to hold its letters: they are
    /// drawn above and below a line of no height, or of four, and the
    /// box after it, which is where any box after it would be, is drawn
    /// over the lower half of them. The room of the line was held
    /// against the box, and the two only meet.
    #[test]
    fn twenty_eighth_1_a_link_in_lines_too_close_to_hold_it_is_under_the_box_after_it() {
        ready();
        let link = |leading: &str| format!(r##"<div style="font-size:24px;line-height:{leading}"><a {LINK}>www.bank-example.com.x.io</a></div>"##);
        let boxed = r##"<div style="width:400px;height:20px;background:#ffffff"></div>"##;
        let rule = r##"<hr style="margin:0;height:20px;border:0;background:#ffffff">"##;
        for leading in ["0px", "4px"] {
            for (what, after) in [("a painted box", boxed), ("a rule", rule)] {
                let html = format!("{}{after}", link(leading));
                let links = anchors(&html).unwrap();
                assert!(links[0].pulled, "{leading}, {what}: the parser does not mark the link");
                assert!(links[0].overlapped, "{leading}, {what}: the link was cleared");
                assert_eq!(found(&html), warned(), "{leading}, {what}");
            }
        }
        // In lines that hold it, the same boxes are under it.
        for after in [boxed, rule] {
            let html = format!("{}{after}", link("28px"));
            let links = anchors(&html).unwrap();
            assert!(!links[0].pulled && !links[0].overlapped, "a link in lines of its own was marked");
            assert_eq!(found(&html), None);
        }
    }

    /// Space that does not break opens a run with the look of its box,
    /// lines of no height and all. Words after it, in a box of their own
    /// whose lines would hold them, join that run and are set in its
    /// lines: over the link before, and nothing said so.
    #[test]
    fn twenty_eighth_2_words_that_join_a_run_in_lines_too_close_cover_the_link_before_them() {
        ready();
        let line = format!(r##"<div style="font-size:16px;line-height:20px"><a {LINK}>www.bank-example.com.x.io</a></div>"##);
        let over = |before: &str| format!(r##"{line}<div style="height:1px;font-size:24px;line-height:0px">{before}<span style="line-height:24px;color:#ffffff">MMMMMMMMMMMMMMMM</span></div>"##);
        let html = over("&nbsp;");
        let links = anchors(&html).unwrap();
        assert!(links[0].pulled, "the parser does not mark the link");
        assert!(links[0].overlapped, "letters drawn over the link cleared it");
        assert_eq!(found(&html), warned());
        // With no such space the words open a run of their own, in lines that hold them.
        let html = over("");
        let links = anchors(&html).unwrap();
        assert!(!links[0].pulled && !links[0].overlapped, "words in lines of their own marked the link before them");
        assert_eq!(found(&html), None);
    }

    /// An end tag of a picture is nothing: no picture, and no margin of one.
    #[test]
    fn twenty_eighth_3_the_end_tag_of_a_picture_is_no_picture() {
        let (_, leaves) = tree::parse(r#"<p>Words</p></img style="margin-top:-20px" src="https://cdn.x.io/a.png"><p style="background:#eeeeee">More</p>"#).expect("the page is read");
        assert!(leaves.iter().all(|leaf| leaf.src.is_empty() && !leaf.style.shifted), "an end tag made a picture or a pull");
    }

    /// High-resolution pictures stay crisp up to 2560px and pre-resample to exact physical device pixels
    /// on HiDPI screens, while right-clicking an image offers Copy image and Save image as...
    #[test]
    fn high_dpi_image_resampling_and_image_context_menu() {
        use slint::Model;
        ready();
        let make_png = |width: u32, height: u32| -> CachedImage {
            let mut bytes = std::io::Cursor::new(Vec::new());
            image::RgbaImage::from_pixel(width, height, image::Rgba([20, 90, 160, 255]))
                .write_to(&mut bytes, image::ImageFormat::Png)
                .unwrap();
            CachedImage::new(bytes.get_ref()).unwrap()
        };
        // 1. High-resolution decode preserves 1600x1200 instead of crushing to 1024x768.
        let big = make_png(1600, 1200);
        assert_eq!((big.pixels.width(), big.pixels.height()), (1600, 1200));

        // 2. A 1600x800 image laid out at 400x200 at DPR 1.5 paints at exact 600x300 physical pixels!
        let html = r#"<p>Hello</p><img alt="Chart" width="400" height="200" src="https://cdn.x.io/chart.png">"#;
        let mut blocks = layout(html).unwrap();
        let high = make_png(1600, 800);
        for b in blocks.iter_mut().filter(|b| !b.src.is_empty()) {
            b.pixels = Some(high.clone());
        }
        SCREEN.with(|s| {
            let mut s = s.borrow_mut();
            s.width = 700.;
            s.scale = 1.5;
        });
        let shown_rows = rows(blocks);
        let doc_id = shown_rows[0].doc;
        let img_item = shown_rows[0]
            .page
            .items
            .iter()
            .find(|i| i.kind == 3)
            .expect("image item painted");
        assert_eq!(
            (img_item.picture.size().width, img_item.picture.size().height),
            (600, 300),
            "400x200 logical image at 1.5 DPR must resample cleanly to 600x300 physical pixels"
        );

        // 3. Hit-testing inside the painted image returns the FULL-RESOLUTION 1600x800 image!
        let hit = picture_at(doc_id, img_item.x + 20., img_item.y + 20.)
            .expect("picture_at hits loaded image");
        assert_eq!((hit.0.pixels.width(), hit.0.pixels.height()), (1600, 800));
        assert_eq!(hit.1, "Chart");
        assert_eq!(image_filename(&hit.1), "Chart.png");
        // Outside the image returns None.
        assert!(picture_at(doc_id, 0., 0.).is_none());

        // 4. ScaledCache never upscales small sources and strictly enforces its 32 MiB aggregate ceiling.
        let tiny = make_png(16, 16);
        let mut cache = ScaledCache::default();
        let no_upscale = cache.get_or_resample(&tiny, 2560, 2560);
        assert_eq!((no_upscale.width(), no_upscale.height()), (16, 16));
        assert_eq!(cache.bytes, 0, "un-downscaled natural image must not consume scaled cache bytes");
        // Push repeated 2048x1024 downscaled buffers (8 MiB each) from 2560x1280 sources:
        // cache must evict so total bytes never exceed 32 MiB!
        for i in 0..8u8 {
            let mut src = make_png(2560, 1280);
            src.digest = [i; 32];
            let out = cache.get_or_resample(&src, 2048, 1024);
            assert_eq!((out.width(), out.height()), (2048, 1024));
            assert!(
                cache.bytes <= SCALED_CACHE_MAX_BYTES,
                "scaled cache bytes {} exceeded 32 MiB ceiling",
                cache.bytes
            );
        }
        // Verify 32-item ceiling and FIFO eviction independently of byte ceiling.
        let mut fifo_cache = ScaledCache::default();
        for i in 0..34u8 {
            let mut src = make_png(16, 16);
            src.digest = [i; 32];
            let out = fifo_cache.get_or_resample(&src, 8, 8);
            assert_eq!((out.width(), out.height()), (8, 8));
        }
        assert_eq!(fifo_cache.entries.len(), SCALED_CACHE_MAX_ITEMS);
        assert_eq!(
            fifo_cache.entries.front().unwrap().0,
            [2u8; 32],
            "oldest entries 0 and 1 must be evicted FIFO"
        );
        assert_eq!(fifo_cache.entries.back().unwrap().0, [33u8; 32]);

        // 5. image_filename neutralizes Windows reserved device names, traversal, and bidi controls.
        assert_eq!(image_filename("CON"), "_CON.png");
        assert_eq!(image_filename("..\\..\\NUL"), "_NUL.png");
        assert_eq!(image_filename("..."), "image.png");
        assert!(!image_filename("hero\u{202E}exe").contains('\u{202E}'));

        // 6. Unstructured `<img src="cid:photo">` downsamples to pane width, retains full-res original
        //    via `install_unstructured_pictures`, and is NOT wiped by text-only `rows()` refreshes.
        let mut unstruct_block = Block::plain_with_rtl(String::new(), false);
        unstruct_block.src = "cid:photo".into();
        unstruct_block.label = "Photo".into();
        unstruct_block.pixels = Some(make_png(1600, 800));
        SCREEN.with(|s| {
            let mut s = s.borrow_mut();
            s.width = 400.;
            s.scale = 1.0;
        });
        install_unstructured_pictures(&[unstruct_block.clone()]);
        let unstruct_rows = rows(vec![unstruct_block]);
        assert_eq!(unstruct_rows.len(), 1);
        assert_eq!(unstruct_rows[0].doc, 0);
        assert_eq!(
            (unstruct_rows[0].picture.size().width, unstruct_rows[0].picture.size().height),
            (400, 200),
            "unstructured image must downsample cleanly to pane width"
        );
        // Calling `rows()` with text-only fallback blocks (as `workspace.rs` does on detail refresh)
        // must NOT wipe `unstructured_pictures` while existing pictures remain displayed.
        let _ = rows(vec![Block::plain_with_rtl("Text refresh".into(), false)]);
        SCREEN.with(|s| {
            let s = s.borrow();
            let entry = s.unstructured_pictures[0]
                .as_ref()
                .expect("full-res stash must survive text-only rows() refresh");
            assert_eq!((entry.0.pixels.width(), entry.0.pixels.height()), (1600, 800));
            assert_eq!(entry.1, "Photo");
        });

        // 7. Positioned non-repeating background image hit-tests only inside its painted rect,
        //    and an opaque box (`own_bg`) with a positioned backdrop occludes any underlying image!
        let bg_html = r##"<!DOCTYPE html><html><body style="margin:0"><table width="400" cellpadding="0" cellspacing="0"><tr><td bgcolor="#ffffff" width="400" height="200" style="width:400px;height:200px;background-image:url(https://cdn.x.io/icon.png);background-repeat:no-repeat;background-position:left top">&nbsp;</td></tr></table></body></html>"##;
        let mut bg_blocks = layout(&crate::provider::mime::picture_html(bg_html))
            .expect("structured table layout for backdrop test");
        let icon = make_png(40, 40);
        for b in bg_blocks.iter_mut().filter(|b| !b.src.is_empty()) {
            b.pixels = Some(icon.clone());
        }
        SCREEN.with(|s| {
            let mut s = s.borrow_mut();
            s.width = 700.;
            s.scale = 1.0;
        });
        let bg_rows = rows(bg_blocks);
        let bg_doc = bg_rows[0].doc;
        let paint_item = bg_rows[0]
            .page
            .items
            .iter()
            .find(|i| i.kind == 0 && i.backdrop.size().width > 0)
            .expect("painted backdrop item must exist");
        assert!(
            picture_at(bg_doc, paint_item.x + 10., paint_item.y + 10.).is_some(),
            "clicking inside painted backdrop rect must hit"
        );
        assert!(
            picture_at(bg_doc, paint_item.x + 250., paint_item.y + 150.).is_none(),
            "clicking container blank space outside positioned backdrop must NOT hit"
        );

        // Nested opaque box with its own positioned backdrop on top of a full-bleed background image:
        // clicking the inner opaque box outside its small top-left backdrop must NOT leak through
        // to the outer obscured background image!
        let nested_html = r##"<!DOCTYPE html><html><body style="margin:0"><table width="400" cellpadding="0" cellspacing="0"><tr><td width="400" height="200" style="width:400px;height:200px;background-image:url(https://cdn.x.io/outer.png);background-size:cover"><table width="400" cellpadding="0" cellspacing="0"><tr><td bgcolor="#eeeeee" width="400" height="200" style="width:400px;height:200px;background-image:url(https://cdn.x.io/inner.png);background-repeat:no-repeat;background-position:left top">&nbsp;</td></tr></table></td></tr></table></body></html>"##;
        let mut nested_blocks = layout(&crate::provider::mime::picture_html(nested_html))
            .expect("nested opaque backdrop layout");
        let outer_img = make_png(400, 200);
        let inner_img = make_png(30, 30);
        let mut saw_outer = false;
        let mut saw_inner = false;
        for b in nested_blocks.iter_mut().filter(|b| !b.src.is_empty()) {
            if b.src.contains("outer") {
                b.pixels = Some(outer_img.clone());
                saw_outer = true;
            } else if b.src.contains("inner") {
                b.pixels = Some(inner_img.clone());
                saw_inner = true;
            }
        }
        assert!(saw_outer && saw_inner, "both outer and inner backdrops must be extracted");
        let nested_rows = rows(nested_blocks);
        let nested_doc = nested_rows[0].doc;
        let inner_paint = nested_rows[0]
            .page
            .items
            .iter()
            .filter(|i| i.kind == 0 && i.backdrop.size().width > 0)
            .last()
            .expect("inner opaque backdrop paint item must exist");
        let inner_hit = picture_at(nested_doc, inner_paint.x + 10., inner_paint.y + 10.)
            .expect("clicking inside inner backdrop hits inner image");
        assert_eq!((inner_hit.0.pixels.width(), inner_hit.0.pixels.height()), (30, 30));
        assert!(
            picture_at(nested_doc, inner_paint.x + 250., inner_paint.y + 150.).is_none(),
            "opaque inner box must occlude outer background image even when inner positioned backdrop misses"
        );

        // Reset screen test state so later tests see default values.
        SCREEN.with(|s| {
            let mut s = s.borrow_mut();
            s.scale = 1.;
            s.width = 0.;
            s.unstructured_pictures.clear();
        });
    }

    #[test]
    fn r6_picture_at_200_percent_zoom_targets_zoomed_picture_coordinates() {
        i_slint_backend_testing::init_no_event_loop();
        // Two stacked images: top 120x60 (red) and bottom 120x60 (blue).
        // At 200% zoom, the top image occupies y=[0..120], bottom occupies y=[120..240].
        // Clicking at y=150 must hit the bottom (blue) image, NOT miss or hit the wrong area!
        let make_solid = |w: u32, h: u32, r: u8, b: u8| {
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for _ in 0..(w * h) {
                rgba.extend_from_slice(&[r, 40, b, 255]);
            }
            CachedImage {
                pixels: slint::SharedPixelBuffer::<slint::Rgba8Pixel>::clone_from_slice(&rgba, w, h),
                digest: [r; 32],
            }
        };
        let html = r#"<!DOCTYPE html><html><body style="margin:0"><div><img src="https://cdn.x.io/top.png" width="120" height="60" alt="TopImg" style="display:block"></div><div><img src="https://cdn.x.io/bot.png" width="120" height="60" alt="BotImg" style="display:block"></div></body></html>"#;
        let mut blocks = layout(&crate::provider::mime::picture_html(html)).expect("zoomed layout");
        let top_img = make_solid(120, 60, 220, 10);
        let bot_img = make_solid(120, 60, 10, 220);
        for b in blocks.iter_mut().filter(|b| !b.src.is_empty()) {
            if b.src.contains("top.png") {
                b.pixels = Some(top_img.clone());
            } else if b.src.contains("bot.png") {
                b.pixels = Some(bot_img.clone());
            }
        }
        SCREEN.with(|s| {
            let mut s = s.borrow_mut();
            s.width = 700.;
            s.scale = 1.0;
            s.zoom = 2.0;
            s.laid = None;
        });
        let doc_rows = rows(blocks);
        let doc = doc_rows[0].doc;
        let imgs: Vec<_> = doc_rows[0]
            .page
            .items
            .iter()
            .filter(|i| i.kind == 3)
            .collect();
        assert_eq!(imgs.len(), 2, "expected 2 painted image items");
        // Verify painted bottom image is actually at zoomed coordinates (y >= 110, width ~ 240).
        let bot = &imgs[1];
        assert!(bot.w > 200. && bot.y >= 100., "expected 200% zoomed geometry, got {bot:?}");
        // Right-clicking the center of the zoomed bottom image must return BotImg (blue)!
        let hit = picture_at(doc, bot.x + bot.w * 0.5, bot.y + bot.h * 0.5)
            .expect("picture_at must hit zoomed bottom image");
        assert_eq!(hit.1, "BotImg", "right-click at 200% zoom hit wrong picture: {:?}", hit.1);
        assert_eq!(hit.0.pixels.as_bytes()[2], 220);
        // Reset screen state.
        SCREEN.with(|s| {
            let mut s = s.borrow_mut();
            s.zoom = 1.0;
            s.scale = 1.0;
            s.width = 0.0;
            s.laid = None;
        });
    }
}
