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
    /// One more than the place of its link in `Map::links`. Zero: no link.
    link: u32,
    rtl: bool,
}

struct Run {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    lines: usize,
    chars: Vec<Char>,
    /// The whole run is one link.
    link: u32,
    /// A space was trimmed off its end by the layout.
    spaced: bool,
}

/// A place between two characters: the run, and how many of its characters
/// come before.
pub(crate) type Place = (usize, usize);

/// Highlights are painted one rectangle a line. A page of them is plenty:
/// what is copied never depends on how many were painted.
const MARKS: usize = 4000;

#[derive(Default)]
pub(crate) struct Map {
    runs: Vec<Run>,
    /// Boxes and pictures that are links, in paint order.
    boxes: Vec<([f32; 4], u32)>,
    links: Vec<String>,
}

fn intern(links: &mut Vec<String>, link: &str) -> u32 {
    if link.is_empty() {
        return 0;
    }
    let at = links.iter().position(|l| l == link).unwrap_or_else(|| {
        links.push(link.to_owned());
        links.len() - 1
    });
    at as u32 + 1
}

impl Run {
    fn new(item: &Item, leaf: &Leaf, shaped: &mut Shaped, links: &mut Vec<String>) -> Self {
        let paragraphs = engine::paragraphs_of(leaf);
        let placed = shaped.placed(&paragraphs, if item.nowrap { None } else { Some(item.w) });
        let whole = if leaf.plain() && (leaf.native() || leaf.breaks()) { intern(links, &leaf.link) } else { 0 };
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
                    _ if item.nowrap || to < from => 0.,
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
                });
                para = p.para;
            }
            let link = if whole > 0 {
                whole
            } else {
                paragraphs
                    .get(p.para)
                    .and_then(|paragraph| paragraph.links.iter().find(|(range, _)| range.contains(&p.at)))
                    .map(|(_, link)| intern(links, link))
                    .unwrap_or(0)
            };
            chars.push(Char {
                c: p.c,
                line: p.line as u32,
                from: p.from + shift[p.line],
                to: p.to + shift[p.line],
                link,
                rtl: p.rtl,
            });
        }
        Self {
            x: item.x,
            y: item.y,
            w: item.w,
            h: item.h,
            lines,
            chars,
            link: whole,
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

    /// The character under a point of the run.
    fn char_at(&self, x: f32, y: f32) -> Option<usize> {
        let (line, x) = (self.line(y), x - self.x);
        self.chars.iter().position(|c| c.line == line && c.to > c.from && x >= c.from && x < c.to)
    }

    /// The place between characters nearest to a point.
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
                let after = x > (c.from + c.to) / 2.;
                k + usize::from(after != c.rtl)
            }
            // A line with nothing on it: where the next line starts.
            None => self.chars.iter().position(|c| c.line > line).unwrap_or(self.chars.len()),
        }
    }

    /// One rectangle for each stretch of chosen characters on a line.
    fn marks(&self, from: usize, to: usize, out: &mut Vec<[f32; 4]>) {
        let leading = self.leading();
        let mut spans: Vec<(u32, f32, f32)> = self.chars[from..to].iter().filter(|c| c.to > c.from).map(|c| (c.line, c.from, c.to)).collect();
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
}

impl Map {
    /// The runs of a laid out page with the place of every character.
    pub(crate) fn new(page: &Page, leaves: &[Leaf], shaped: &mut HashMap<usize, Shaped>) -> Self {
        let mut map = Map::default();
        for item in &page.items {
            match item.kind {
                Kind::Text => {
                    let Some(shaped) = shaped.get_mut(&item.leaf) else { continue };
                    map.runs.push(Run::new(item, &leaves[item.leaf - 1], shaped, &mut map.links));
                }
                Kind::Paint | Kind::Image if !item.link.is_empty() && item.w > 0. && item.h > 0. => {
                    let link = intern(&mut map.links, &item.link);
                    map.boxes.push(([item.x, item.y, item.w, item.h], link));
                }
                _ => {}
            }
        }
        map
    }

    fn link(&self, link: u32) -> &str {
        link.checked_sub(1).and_then(|k| self.links.get(k as usize)).map(String::as_str).unwrap_or("")
    }

    /// Where a click at this point leads. Empty: nowhere.
    pub(crate) fn link_at(&self, x: f32, y: f32) -> &str {
        for run in self.runs.iter().rev().filter(|run| run.holds(x, y)) {
            if run.link > 0 {
                return self.link(run.link);
            }
            if let Some(link) = run.char_at(x, y).map(|k| run.chars[k].link).filter(|link| *link > 0) {
                return self.link(link);
            }
        }
        self.boxes
            .iter()
            .rev()
            .find(|(b, _)| x >= b[0] && x < b[0] + b[2] && y >= b[1] && y < b[1] + b[3])
            .map(|(_, link)| self.link(*link))
            .unwrap_or("")
    }

    /// Text is under the point.
    pub(crate) fn text_at(&self, x: f32, y: f32) -> bool {
        self.runs.iter().any(|run| run.holds(x, y))
    }

    /// The place between characters nearest to a point, in the run under
    /// it or else the run nearest to it.
    pub(crate) fn place(&self, x: f32, y: f32) -> Option<Place> {
        let far = |run: &Run| {
            let dx = (run.x - x).max(x - (run.x + run.w)).max(0.);
            let dy = (run.y - y).max(y - (run.y + run.h)).max(0.);
            // A run on the pointer's line is nearer than one above or below.
            dx + dy * 8.
        };
        let run = (0..self.runs.len()).rev().min_by(|a, b| far(&self.runs[*a]).total_cmp(&far(&self.runs[*b])))?;
        Some((run, self.runs[run].place(x, y)))
    }

    /// The word under a point, as two places.
    pub(crate) fn word(&self, x: f32, y: f32) -> Option<(Place, Place)> {
        let run = (0..self.runs.len()).rev().find(|k| self.runs[*k].holds(x, y))?;
        let chars = &self.runs[run].chars;
        let at = self.runs[run].char_at(x, y)?;
        let word = |c: &Char| c.c.is_alphanumeric() || c.c == '_' || c.c == '\'';
        if !word(&chars[at]) {
            return Some(((run, at), (run, at + 1)));
        }
        let from = (0..at).rev().find(|k| !word(&chars[*k])).map_or(0, |k| k + 1);
        let to = (at..chars.len()).find(|k| !word(&chars[*k])).unwrap_or(chars.len());
        Some(((run, from), (run, to)))
    }

    /// The first and the last place of the message.
    pub(crate) fn all(&self) -> Option<(Place, Place)> {
        let last = self.runs.len().checked_sub(1)?;
        Some(((0, 0), (last, self.runs[last].chars.len())))
    }

    fn parts(&self, a: Place, b: Place) -> impl Iterator<Item = (usize, usize, usize)> + '_ {
        let (a, b) = if a <= b { (a, b) } else { (b, a) };
        let last = b.0.min(self.runs.len().saturating_sub(1));
        (a.0..=last).filter(move |_| !self.runs.is_empty()).map(move |k| {
            let n = self.runs[k].chars.len();
            let from = if k == a.0 { a.1.min(n) } else { 0 };
            let to = if k == b.0 { b.1.min(n) } else { n };
            (k, from, to.max(from))
        })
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

    /// What to paint behind the text between two places.
    pub(crate) fn marks(&self, a: Place, b: Place) -> Vec<[f32; 4]> {
        let mut out = Vec::new();
        for (k, from, to) in self.parts(a, b) {
            if out.len() >= MARKS {
                break;
            }
            self.runs[k].marks(from, to, &mut out);
        }
        out.truncate(MARKS);
        out
    }

    /// Where each line of a run is underlined: one rule under the ink of
    /// every line. `leaf` names the run.
    pub(crate) fn rules(item: &Item, leaf: &Leaf, shaped: &mut Shaped, metrics: super::text::Metrics) -> Vec<[f32; 4]> {
        let run = Run::new(item, leaf, shaped, &mut Vec::new());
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
