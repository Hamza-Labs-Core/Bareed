//! What the reader points at in a laid out message, and what they select.
//!
//! Slint paints the runs of text and takes no pointer events for them. The
//! pane says where the pointer is, and the place of every character is
//! worked out here from the shaping that broke the lines. One selection
//! covers the whole message, across runs, and no run is a focusable input.
use super::engine::{self, Item, Kind, Page};
use super::text::Shaped;
use super::tree::Leaf;
use std::collections::HashMap;

struct Char {
    c: char,
    line: u32,
    /// Extent along the line, from the left edge of the run.
    from: f32,
    to: f32,
    /// One more than the place of its link in `Links::list`. Zero: no link.
    link: u32,
    rtl: bool,
    /// It starts a cluster: a letter with the marks written on it is one
    /// cluster, and a selection never ends inside one.
    start: bool,
}

struct Run {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    lines: usize,
    chars: Vec<Char>,
    /// The leaf of the message this run paints.
    leaf: usize,
    /// A space was trimmed off its end by the layout.
    spaced: bool,
}

/// A place between two characters that stays the same however the message
/// is laid out: the leaf, and how many characters of it come before.
pub(crate) type Place = (usize, usize);

/// The same place on this page: the run, and the characters before.
type Spot = (usize, usize);

/// Highlights are painted one rectangle a line, for the part of the page
/// in view. This many is far more than a view holds.
const MARKS: usize = 4000;
/// Matches of a search are painted for the whole message, up to this many.
const FOUND: usize = 500;

/// The links of a page, each named once.
#[derive(Default)]
struct Links {
    ids: HashMap<String, u32>,
    list: Vec<String>,
}

impl Links {
    fn id(&mut self, link: &str) -> u32 {
        if link.is_empty() {
            return 0;
        }
        if let Some(id) = self.ids.get(link) {
            return *id;
        }
        self.list.push(link.to_owned());
        let id = self.list.len() as u32;
        self.ids.insert(link.to_owned(), id);
        id
    }

    fn get(&self, id: u32) -> &str {
        id.checked_sub(1).and_then(|k| self.list.get(k as usize)).map(String::as_str).unwrap_or("")
    }
}

#[cfg(test)]
thread_local! {
    /// How many link ranges were looked at to find the links of characters.
    pub(crate) static PROBES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The link a character of a paragraph is in: `ranges` are the links of
/// the paragraph in the order written, each from, to and its name. Zero:
/// none. A paragraph of many links is searched by halves, not walked.
pub(crate) fn link_of(ranges: &[(usize, usize, u32)], at: usize) -> u32 {
    let k = ranges.partition_point(|range| {
        #[cfg(test)]
        PROBES.with(|probes| probes.set(probes.get() + 1));
        range.1 <= at
    });
    ranges.get(k).filter(|range| range.0 <= at).map_or(0, |range| range.2)
}

/// Something a link covers on the page: where the keyboard stops, and what
/// a screen reader is told.
pub(crate) struct Stop {
    pub(crate) link: String,
    /// The words of the link. Empty for a box or a picture.
    pub(crate) label: String,
    pub(crate) rect: [f32; 4],
    /// What of the message it is, which no layout changes: the leaf and
    /// one more than the character its words start at, a picture's leaf
    /// and zero, or no leaf and which linked box of the page it is. Two
    /// links to one address are told apart by it.
    pub(crate) source: (usize, usize),
}

#[derive(Default)]
pub(crate) struct Map {
    runs: Vec<Run>,
    by_leaf: HashMap<usize, usize>,
    /// Boxes and pictures that are links, in paint order.
    boxes: Vec<([f32; 4], u32)>,
    links: Links,
    stops: Vec<Stop>,
}

impl Run {
    fn new(item: &Item, leaf: &Leaf, shaped: &mut Shaped, links: &mut Links) -> Self {
        let paragraphs = engine::paragraphs_of(leaf);
        let placed = shaped.placed(&paragraphs, if item.nowrap { None } else { Some(item.w) });
        let whole = if leaf.plain() && (leaf.native() || leaf.breaks()) { links.id(&leaf.link) } else { 0 };
        // The links of each paragraph, named once and in the order they are written.
        let ranges: Vec<Vec<(usize, usize, u32)>> = paragraphs
            .iter()
            .map(|paragraph| {
                let mut ranges: Vec<(usize, usize, u32)> =
                    paragraph.links.iter().map(|(range, link)| (range.start, range.end, links.id(link))).collect();
                ranges.sort_by_key(|range| range.0);
                ranges
            })
            .collect();
        let lines = placed.iter().map(|p| p.line + 1).max().unwrap_or(1);
        // Where the ink of each line starts and ends, to align it as Slint does.
        let mut ink = vec![(f32::MAX, f32::MIN); lines];
        for p in placed.iter().filter(|p| !p.c.is_whitespace()) {
            ink[p.line] = (ink[p.line].0.min(p.from), ink[p.line].1.max(p.to));
        }
        let shift: Vec<f32> = ink
            .iter()
            .map(|(from, to)| {
                let free = (item.w - (to - from)).max(0.);
                match item.align {
                    _ if to < from => 0.,
                    // A short run whose room is before its letters.
                    2 if item.nowrap => free - from,
                    _ if item.nowrap => 0.,
                    1 => free / 2. - from,
                    2 => free - from,
                    _ => 0.,
                }
            })
            .collect();
        let mut chars = Vec::with_capacity(placed.len() + paragraphs.len());
        let mut para = 0;
        for p in &placed {
            if p.para != para {
                // Paragraphs of one run are lines of their own.
                let (line, at) = chars.last().map(|c: &Char| (c.line, c.to)).unwrap_or((0, 0.));
                chars.push(Char {
                    c: '\n',
                    line,
                    from: at,
                    to: at,
                    link: 0,
                    rtl: false,
                    start: true,
                });
                para = p.para;
            }
            let link = if whole > 0 {
                whole
            } else {
                ranges.get(p.para).map_or(0, |ranges| link_of(ranges, p.at))
            };
            chars.push(Char {
                c: p.c,
                line: p.line as u32,
                from: p.from + shift[p.line],
                to: p.to + shift[p.line],
                link,
                rtl: p.rtl,
                start: p.start,
            });
        }
        Self {
            x: item.x,
            y: item.y,
            w: item.w,
            h: item.h,
            lines,
            chars,
            leaf: item.leaf,
            spaced: item.style.space_after,
        }
    }

    fn holds(&self, x: f32, y: f32) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }

    fn leading(&self) -> f32 {
        self.h / self.lines.max(1) as f32
    }

    fn line(&self, y: f32) -> u32 {
        let leading = self.leading();
        if leading <= 0. {
            return 0;
        }
        ((y - self.y) / leading).floor().clamp(0., (self.lines.max(1) - 1) as f32) as u32
    }

    /// The character under a point of the run: on its line, and within
    /// the room it takes on that line.
    fn char_at(&self, x: f32, y: f32) -> Option<usize> {
        let (line, x) = (self.line(y), x - self.x);
        self.chars.iter().position(|c| c.line == line && c.to > c.from && x >= c.from && x < c.to)
    }

    /// The nearest place at or after `k` where a cluster starts.
    fn after(&self, mut k: usize) -> usize {
        while k < self.chars.len() && !self.chars[k].start {
            k += 1;
        }
        k.min(self.chars.len())
    }

    /// The nearest place at or before `k` where a cluster starts.
    fn before(&self, mut k: usize) -> usize {
        k = k.min(self.chars.len());
        while k > 0 && k < self.chars.len() && !self.chars[k].start {
            k -= 1;
        }
        k
    }

    /// The place between characters nearest to a point. It is never
    /// inside a cluster.
    fn place(&self, x: f32, y: f32) -> usize {
        if y < self.y {
            return 0;
        }
        if y >= self.y + self.h {
            return self.chars.len();
        }
        let (line, x) = (self.line(y), x - self.x);
        let near = self
            .chars
            .iter()
            .enumerate()
            .filter(|(_, c)| c.line == line && c.to > c.from)
            .min_by(|(_, a), (_, b)| {
                let far = |c: &Char| (c.from - x).max(x - c.to).max(0.);
                far(a).total_cmp(&far(b))
            });
        match near {
            Some((k, c)) => {
                let k = self.before(k);
                let after = x > (c.from + c.to) / 2.;
                if after != c.rtl {
                    self.after(k + 1)
                } else {
                    k
                }
            }
            // A line with nothing on it: where the next line starts.
            None => self.chars.iter().position(|c| c.line > line).unwrap_or(self.chars.len()),
        }
    }

    /// One rectangle for each stretch of chosen characters on a line whose
    /// line is between `top` and `bottom` of the page.
    fn marks(&self, from: usize, to: usize, top: f32, bottom: f32, out: &mut Vec<[f32; 4]>) {
        let leading = self.leading();
        let seen = |line: u32| {
            let y = self.y + line as f32 * leading;
            y + leading >= top && y <= bottom
        };
        let mut spans: Vec<(u32, f32, f32)> =
            self.chars[from..to].iter().filter(|c| c.to > c.from && seen(c.line)).map(|c| (c.line, c.from, c.to)).collect();
        spans.sort_by(|a, b| a.0.cmp(&b.0).then(a.1.total_cmp(&b.1)));
        let start = out.len();
        for (line, from, to) in spans {
            let y = self.y + line as f32 * leading;
            match out[start..].last_mut().filter(|last| last[1] == y && from <= last[0] + last[2] - self.x + 0.75) {
                Some(last) => last[2] = last[2].max(self.x + to - last[0]),
                None => out.push([self.x + from, y, to - from, leading]),
            }
        }
    }

    /// The box around the characters `from..to`.
    fn bounds(&self, from: usize, to: usize) -> Option<[f32; 4]> {
        let leading = self.leading();
        let mut found: Option<[f32; 4]> = None;
        for c in self.chars[from..to].iter().filter(|c| c.to > c.from) {
            let (left, top, right, bottom) = (self.x + c.from, self.y + c.line as f32 * leading, self.x + c.to, self.y + (c.line + 1) as f32 * leading);
            found = Some(match found {
                Some(b) => [b[0].min(left), b[1].min(top), b[2].max(right), b[3].max(bottom)],
                None => [left, top, right, bottom],
            });
        }
        found.map(|b| [b[0], b[1], b[2] - b[0], b[3] - b[1]])
    }

    /// Each stretch of characters that is one link, in the order written:
    /// the link, the first character and one past the last.
    fn linked(&self) -> Vec<(u32, usize, usize)> {
        let mut out: Vec<(u32, usize, usize)> = Vec::new();
        for (k, c) in self.chars.iter().enumerate() {
            if c.link == 0 {
                continue;
            }
            if let Some(last) = out.last_mut().filter(|last| last.0 == c.link && last.2 == k) {
                last.2 = k + 1;
                continue;
            }
            out.push((c.link, k, k + 1));
        }
        out
    }

    fn words(&self, from: usize, to: usize) -> String {
        self.chars[from..to].iter().map(|c| if c.c == '\n' { ' ' } else { c.c }).collect::<String>().trim().to_owned()
    }
}

/// Where the words of every link are drawn on a laid out page: which item
/// of the page they are in, where the link leads as the run names it, and
/// the box around the words. The stretches of one run follow each other,
/// in the order written.
pub(crate) fn links_drawn(page: &Page, leaves: &[Leaf], shaped: &mut HashMap<usize, Shaped>) -> Vec<(usize, String, [f32; 4])> {
    let mut links = Links::default();
    let mut drawn = Vec::new();
    for (at, item) in page.items.iter().enumerate() {
        if item.kind != Kind::Text {
            continue;
        }
        let (Some(shaped), Some(leaf)) = (shaped.get_mut(&item.leaf), item.leaf.checked_sub(1).and_then(|k| leaves.get(k))) else { continue };
        let run = Run::new(item, leaf, shaped, &mut links);
        for (link, from, to) in run.linked() {
            if let Some(rect) = run.bounds(from, to) {
                drawn.push((at, links.get(link).to_owned(), rect));
            }
        }
    }
    drawn
}

impl Map {
    /// The runs of a laid out page with the place of every character.
    pub(crate) fn new(page: &Page, leaves: &[Leaf], shaped: &mut HashMap<usize, Shaped>) -> Self {
        let mut map = Map::default();
        let mut boxed = 0;
        for item in &page.items {
            match item.kind {
                Kind::Text => {
                    let Some(shaped) = shaped.get_mut(&item.leaf) else { continue };
                    let run = Run::new(item, &leaves[item.leaf - 1], shaped, &mut map.links);
                    for (link, from, to) in run.linked() {
                        if let Some(rect) = run.bounds(from, to) {
                            let stop = Stop {
                                link: map.links.get(link).to_owned(),
                                label: run.words(from, to),
                                rect,
                                source: (item.leaf, from + 1),
                            };
                            map.stop(stop);
                        }
                    }
                    map.by_leaf.entry(item.leaf).or_insert(map.runs.len());
                    map.runs.push(run);
                }
                Kind::Paint | Kind::Image if !item.link.is_empty() && item.w > 0. && item.h > 0. => {
                    let link = map.links.id(&item.link);
                    map.boxes.push(([item.x, item.y, item.w, item.h], link));
                    if item.leaf == 0 {
                        boxed += 1;
                    }
                    map.stop(Stop {
                        link: item.link.clone(),
                        label: String::new(),
                        rect: [item.x, item.y, item.w, item.h],
                        source: (item.leaf, if item.leaf == 0 { boxed } else { 0 }),
                    });
                }
                _ => {}
            }
        }
        map
    }

    /// A button and the words on it are one stop, not two.
    fn stop(&mut self, stop: Stop) {
        let (x, y) = (stop.rect[0] + stop.rect[2] / 2., stop.rect[1] + stop.rect[3] / 2.);
        let within = |r: &[f32; 4]| x >= r[0] && x <= r[0] + r[2] && y >= r[1] && y <= r[1] + r[3];
        if let Some(last) = self.stops.last_mut().filter(|last| last.link == stop.link && within(&last.rect)) {
            if last.label.is_empty() {
                last.label = stop.label;
            }
            return;
        }
        self.stops.push(stop);
    }

    /// The text of every line as it is drawn: its letters from left to
    /// right, whatever order they were written in.
    #[cfg(test)]
    pub(crate) fn drawn(&self) -> Vec<String> {
        let mut lines = Vec::new();
        for run in &self.runs {
            for line in 0..run.lines as u32 {
                let mut letters: Vec<&Char> = run.chars.iter().filter(|c| c.line == line).collect();
                letters.sort_by(|a, b| a.from.total_cmp(&b.from));
                lines.push(letters.into_iter().map(|c| c.c).collect());
            }
        }
        lines
    }

    /// Where the keyboard stops: every link of the page, in reading order.
    pub(crate) fn stops(&self) -> &[Stop] {
        &self.stops
    }

    /// Where a click at this point leads. Empty: nowhere. The words of a
    /// link are the link, on the lines they are on and no wider. A box or
    /// a picture that is a link is one all over.
    pub(crate) fn link_at(&self, x: f32, y: f32) -> &str {
        for run in self.runs.iter().rev().filter(|run| run.holds(x, y)) {
            if let Some(link) = run.char_at(x, y).map(|k| run.chars[k].link).filter(|link| *link > 0) {
                return self.links.get(link);
            }
        }
        self.boxes
            .iter()
            .rev()
            .find(|(b, _)| x >= b[0] && x < b[0] + b[2] && y >= b[1] && y < b[1] + b[3])
            .map(|(_, link)| self.links.get(*link))
            .unwrap_or("")
    }

    /// Text is under the point.
    pub(crate) fn text_at(&self, x: f32, y: f32) -> bool {
        self.runs.iter().any(|run| run.holds(x, y))
    }

    fn logical(&self, spot: Spot) -> Place {
        (self.runs[spot.0].leaf, spot.1)
    }

    /// Where a place of the message is on this page. A leaf this page does
    /// not show stands for the start of the next one it does.
    fn spot(&self, place: Place) -> Option<Spot> {
        if let Some(run) = self.by_leaf.get(&place.0) {
            return Some((*run, place.1.min(self.runs[*run].chars.len())));
        }
        let last = self.runs.len().checked_sub(1)?;
        Some(match self.runs.iter().position(|run| run.leaf > place.0) {
            Some(run) => (run, 0),
            None => (last, self.runs[last].chars.len()),
        })
    }

    /// The place between characters nearest to a point, in the run under
    /// it or else the run nearest to it. None: the page has no text.
    pub(crate) fn place(&self, x: f32, y: f32) -> Option<Place> {
        let far = |run: &Run| {
            let dx = (run.x - x).max(x - (run.x + run.w)).max(0.);
            let dy = (run.y - y).max(y - (run.y + run.h)).max(0.);
            // A run on the pointer's line is nearer than one above or below.
            dx + dy * 8.
        };
        let run = (0..self.runs.len()).rev().min_by(|a, b| far(&self.runs[*a]).total_cmp(&far(&self.runs[*b])))?;
        Some(self.logical((run, self.runs[run].place(x, y))))
    }

    /// The word under a point, as two places. Words are told apart as
    /// Unicode tells them, so marks written on a letter belong to its word
    /// and a word of any script is one word.
    pub(crate) fn word(&self, x: f32, y: f32) -> Option<(Place, Place)> {
        use unicode_segmentation::UnicodeSegmentation;
        let k = (0..self.runs.len()).rev().find(|k| self.runs[*k].holds(x, y))?;
        let run = &self.runs[k];
        let at = run.before(run.char_at(x, y)?);
        // Where each character starts in the text of the run.
        let mut starts = Vec::with_capacity(run.chars.len() + 1);
        let mut text = String::with_capacity(run.chars.len());
        for c in &run.chars {
            starts.push(text.len());
            text.push(c.c);
        }
        starts.push(text.len());
        let (from, word) = text.split_word_bound_indices().find(|(from, word)| *from <= starts[at] && starts[at] < from + word.len())?;
        let first = starts.partition_point(|start| *start < from);
        let last = starts.partition_point(|start| *start < from + word.len());
        Some((self.logical((k, run.before(first))), self.logical((k, run.after(last)))))
    }

    /// The first and the last place of the message.
    pub(crate) fn all(&self) -> Option<(Place, Place)> {
        let last = self.runs.len().checked_sub(1)?;
        Some((self.logical((0, 0)), self.logical((last, self.runs[last].chars.len()))))
    }

    /// The runs between two places, each with the characters chosen in it.
    fn parts(&self, a: Place, b: Place) -> Vec<(usize, usize, usize)> {
        let (Some(a), Some(b)) = (self.spot(a), self.spot(b)) else {
            return Vec::new();
        };
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        (a.0..=b.0)
            .map(|k| {
                let n = self.runs[k].chars.len();
                let from = if k == a.0 { a.1.min(n) } else { 0 };
                let to = if k == b.0 { b.1.min(n) } else { n };
                (k, from, to.max(from))
            })
            .collect()
    }

    /// Nothing is between the two places.
    pub(crate) fn empty(&self, a: Place, b: Place) -> bool {
        self.parts(a, b).iter().all(|(_, from, to)| from == to)
    }

    /// The text between two places, in reading order. Runs on a line of
    /// their own are lines, and cells of one row are set apart by tabs.
    pub(crate) fn text(&self, a: Place, b: Place) -> String {
        let mut out = String::new();
        let mut before: Option<usize> = None;
        for (k, from, to) in self.parts(a, b) {
            let run = &self.runs[k];
            if let Some(prev) = before.map(|p| &self.runs[p]) {
                if run.y + run.h / 2. >= prev.y + prev.h || run.y + run.h <= prev.y {
                    out.push('\n');
                } else if prev.spaced {
                    out.push(' ');
                } else if run.x >= prev.x + prev.w + 4. || run.x + run.w + 4. <= prev.x {
                    out.push('\t');
                }
            }
            out.extend(run.chars[from..to].iter().map(|c| c.c));
            before = Some(k);
        }
        out
    }

    /// What to paint behind the text between two places, for the part of
    /// the page from `top` to `bottom`. The rest is painted when it comes
    /// into view.
    pub(crate) fn marks(&self, a: Place, b: Place, top: f32, bottom: f32) -> Vec<[f32; 4]> {
        let mut out = Vec::new();
        for (k, from, to) in self.parts(a, b) {
            let run = &self.runs[k];
            if run.y + run.h < top || run.y > bottom {
                continue;
            }
            if out.len() >= MARKS {
                break;
            }
            run.marks(from, to, top, bottom, &mut out);
        }
        out.truncate(MARKS);
        out
    }

    /// What to paint behind every place `words` are found in the message.
    pub(crate) fn found(&self, words: &[String]) -> Vec<[f32; 4]> {
        let mut out = Vec::new();
        for run in &self.runs {
            let (mut text, mut starts) = (String::with_capacity(run.chars.len()), Vec::with_capacity(run.chars.len()));
            for c in &run.chars {
                starts.push(text.len());
                text.push(c.c);
            }
            for range in crate::search::marks::found(&text, words) {
                let from = run.before(starts.partition_point(|at| *at < range.start));
                let to = run.after(starts.partition_point(|at| *at < range.end));
                run.marks(from, to, f32::MIN, f32::MAX, &mut out);
            }
            if out.len() >= FOUND {
                out.truncate(FOUND);
                break;
            }
        }
        out
    }

    /// The links inside a run of rich text: for each, its words, where it
    /// leads and the box around it. A screen reader is told of each.
    pub(crate) fn inside(item: &Item, leaf: &Leaf, shaped: &mut Shaped) -> Vec<Stop> {
        let mut links = Links::default();
        let run = Run::new(item, leaf, shaped, &mut links);
        run.linked()
            .into_iter()
            .filter_map(|(link, from, to)| {
                Some(Stop {
                    link: links.get(link).to_owned(),
                    label: run.words(from, to),
                    rect: run.bounds(from, to)?,
                    source: (item.leaf, from + 1),
                })
            })
            .collect()
    }

    /// The room the words of the links in a run take, in the page: one
    /// box for each line a link is on, and on a line one for each stretch
    /// where words that run the other way stand between its words. No
    /// box holds words that are not of a link.
    pub(crate) fn linked_marks(item: &Item, leaf: &Leaf, shaped: &mut Shaped) -> Vec<[f32; 4]> {
        let run = Run::new(item, leaf, shaped, &mut Links::default());
        // The space a line is broken at hangs past the end of the line,
        // and so past the box of the run: it is no word of the link.
        let mut hangs = vec![false; run.chars.len()];
        let mut next: Option<u32> = None;
        for (k, c) in run.chars.iter().enumerate().rev() {
            if c.c.is_whitespace() {
                hangs[k] = next != Some(c.line);
            } else {
                next = Some(c.line);
            }
        }
        let mut out = Vec::new();
        for (_, from, to) in run.linked() {
            let mut k = from;
            while k < to {
                if hangs[k] {
                    k += 1;
                    continue;
                }
                let end = (k..to).find(|&e| hangs[e]).unwrap_or(to);
                run.marks(k, end, f32::NEG_INFINITY, f32::INFINITY, &mut out);
                k = end;
            }
        }
        out
    }

    /// Where each line of a run is underlined: one rule under the ink of
    /// every line.
    pub(crate) fn rules(item: &Item, leaf: &Leaf, shaped: &mut Shaped, metrics: super::text::Metrics) -> Vec<[f32; 4]> {
        let run = Run::new(item, leaf, shaped, &mut Links::default());
        let leading = run.leading();
        let size = item.style.size;
        // The baseline of a line: its ascent under half of the leading.
        let ascent = metrics.ascent * size + (leading - (metrics.ascent + metrics.descent) * size) / 2.;
        let thick = (size / 14.).round().max(1.);
        let mut lines: Vec<(u32, f32, f32)> = Vec::new();
        for c in run.chars.iter().filter(|c| !c.c.is_whitespace() && c.to > c.from) {
            match lines.iter_mut().find(|l| l.0 == c.line) {
                Some(l) => *l = (c.line, l.1.min(c.from), l.2.max(c.to)),
                None => lines.push((c.line, c.from, c.to)),
            }
        }
        lines
            .into_iter()
            .map(|(line, from, to)| [run.x + from, run.y + line as f32 * leading + ascent + (size / 10.).max(1.), to - from, thick])
            .collect()
    }
}
