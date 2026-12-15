//! Compare the engine's box geometry with boxes captured once from a
//! browser. The references are committed, so the gate needs no browser.
//!
//! `docs/design/rendering/corpus/tools/capture.mjs` writes one JSON file per
//! template: every picture, every run of text and every painted box with its
//! rectangle at a 680 pixel viewport. Both sides use the bundled gate fonts.
use super::engine::{self, Item, Kind, Page};
use super::text::{Placed, Shaper};
use super::tree::{self, Leaf};
use parley::fontique;
use serde_json::Value;
use std::path::Path;

pub(crate) const WIDTH: f32 = 680.;

/// The reader's text colour on its light paper, where a browser has black.
/// The colour a browser gives a link nobody coloured.
const BROWSER_LINK: u32 = 0x0000ee;
const READER_INK: u32 = 0x2c2a31;

/// A rectangle edge may be off by four pixels or two percent.
fn tolerance(reference: f32) -> f32 {
    (reference.abs() * 0.02).max(4.)
}

pub(crate) struct Outcome {
    pub(crate) name: String,
    /// Largest distance between a reference edge and ours, in pixels.
    pub(crate) worst: f32,
    pub(crate) failed: usize,
    pub(crate) total: usize,
    pub(crate) notes: Vec<String>,
}

/// A shaper that sees only the gate fonts, never the machine's own.
pub(crate) fn shaper(root: &Path) -> Shaper {
    let mut collection = fontique::Collection::new(fontique::CollectionOptions {
        shared: false,
        system_fonts: false,
    });
    for file in [
        "docs/design/rendering/corpus/fonts/Arimo-Regular.ttf",
        "docs/design/rendering/corpus/fonts/Arimo-Bold.ttf",
        "assets/fonts/NotoSansArabic-Variable.ttf",
    ] {
        let bytes = std::fs::read(root.join(file)).unwrap_or_else(|e| panic!("{file}: {e}"));
        collection.register_fonts(fontique::Blob::new(std::sync::Arc::new(bytes)), None);
    }
    Shaper::new(collection, &["Arimo", "Noto Sans Arabic"], 1.)
}

pub(crate) fn page(html: &str, shaper: &mut Shaper, width: f32) -> Option<(Page, Vec<Leaf>)> {
    let copy = crate::provider::mime::picture_html(html);
    let (tree, leaves) = tree::parse(&copy)?;
    let natural = |leaf: &Leaf| match engine::data_size(&leaf.src) {
        Some((w, h)) => engine::Picture::Sized(w, h),
        None => engine::Picture::Unknown,
    };
    let page = engine::layout(&tree, &leaves, shaper, &natural, width);
    Some((page, leaves))
}

/// The browser joins an element's text nodes without the line breaks we keep.
fn normal(text: &str) -> Vec<char> {
    text.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}

fn rect(v: &Value) -> [f32; 4] {
    ["x", "y", "w", "h"].map(|k| v[k].as_f64().unwrap_or(0.) as f32)
}

/// The largest distance between matching edges, and whether every edge is
/// within tolerance. Edges are compared, not sizes: a box that moved four
/// pixels and grew four has a right edge eight pixels away.
fn distance(ours: [f32; 4], theirs: [f32; 4]) -> (f32, bool) {
    let edges = |r: [f32; 4]| [r[0], r[1], r[0] + r[2], r[1] + r[3]];
    let (a, b) = (edges(ours), edges(theirs));
    let mut worst = 0f32;
    let mut ok = true;
    for k in 0..4 {
        let d = (a[k] - b[k]).abs();
        worst = worst.max(d);
        // An edge is judged against the size along its own axis.
        ok &= d <= tolerance(theirs[2 + k % 2]);
    }
    (worst, ok)
}

fn hex(v: &Value) -> Option<u32> {
    u32::from_str_radix(v.as_str()?.trim_start_matches('#'), 16).ok()
}

/// One of our runs of text with the place of every character.
struct Run<'a> {
    item: &'a Item,
    chars: Vec<Placed>,
    taken: Vec<bool>,
    /// Where the ink of each line starts and how wide it is.
    lines: Vec<(f32, f32)>,
}

impl<'a> Run<'a> {
    fn new(item: &'a Item, leaf: &Leaf, shaper: &mut Shaper) -> Self {
        let mut shaped = engine::shape(shaper, leaf);
        let placed = shaped.placed(&engine::paragraphs_of(leaf), if item.nowrap { None } else { Some(item.w) });
        let count = placed.iter().map(|p| p.line + 1).max().unwrap_or(1);
        let mut lines = vec![(f32::MAX, f32::MIN); count];
        let mut chars = Vec::new();
        // Preformatted lines keep the room of their spaces, as the browser's do.
        let verbatim = item.style.pre && item.nowrap;
        for p in placed {
            if verbatim {
                lines[p.line] = (0., lines[p.line].1.max(p.to));
            }
            if p.c.is_whitespace() {
                continue;
            }
            let line = &mut lines[p.line];
            *line = (line.0.min(p.from), line.1.max(p.to));
            chars.extend(p.c.to_lowercase().map(|c| Placed { c, ..p }));
        }
        let lines = lines.into_iter().map(|(from, to)| if to >= from { (from, to - from) } else { (0., 0.) }).collect();
        Self {
            item,
            taken: vec![false; chars.len()],
            chars,
            lines,
        }
    }

    fn says(&self, from: usize, wanted: &[char]) -> bool {
        self.chars.len() >= from + wanted.len()
            && (0..wanted.len()).all(|k| self.chars[from + k].c == wanted[k] && !self.taken[from + k])
    }

    /// The glyph box on each line of the characters `from..to`.
    fn boxes(&self, from: usize, to: usize) -> Vec<[f32; 4]> {
        let n = self.lines.len() as f32;
        let leading = self.item.h / n;
        let glyphs = self.item.ink[3] - (n - 1.) * leading;
        let mut out: Vec<(usize, f32, f32)> = Vec::new();
        for p in &self.chars[from..to] {
            let (start, width) = self.lines[p.line];
            let free = (self.item.w - width).max(0.);
            let x = self.item.x
                + match self.item.align {
                    _ if self.item.nowrap => 0.,
                    1 => free / 2.,
                    2 => free,
                    _ => 0.,
                }
                - start;
            let (from, to) = if self.item.style.pre && self.item.nowrap {
                (start, start + width)
            } else {
                (p.from, p.to)
            };
            match out.iter_mut().find(|l| l.0 == p.line) {
                Some(line) => *line = (p.line, line.1.min(x + from), line.2.max(x + to)),
                None => out.push((p.line, x + from, x + to)),
            }
        }
        out.sort_by_key(|l| l.0);
        out.into_iter()
            .map(|(line, from, to)| [from, self.item.ink[1] + line as f32 * leading, to - from, glyphs])
            .collect()
    }
}

/// Boxes on the same row of text become one, as the browser reports them.
fn rows(mut boxes: Vec<[f32; 4]>) -> Vec<[f32; 4]> {
    boxes.sort_by(|a, b| a[1].total_cmp(&b[1]).then(a[0].total_cmp(&b[0])));
    let mut out: Vec<[f32; 4]> = Vec::new();
    for b in boxes {
        let mid = b[1] + b[3] / 2.;
        match out.last_mut().filter(|l| mid > l[1] && mid < l[1] + l[3]) {
            Some(l) => {
                let (right, bottom) = ((l[0] + l[2]).max(b[0] + b[2]), (l[1] + l[3]).max(b[1] + b[3]));
                *l = [l[0].min(b[0]), l[1].min(b[1]), 0., 0.];
                l[2] = right - l[0];
                l[3] = bottom - l[1];
            }
            None => out.push(b),
        }
    }
    out
}

/// The body's own paint, which covers the whole page.
fn canvas(page: &Page, item: &Item) -> bool {
    std::ptr::eq(item, &page.items[0]) && item.x == 0. && item.y == 0. && item.w >= WIDTH - 1. && item.h >= page.height - 1.
}

pub(crate) fn compare(name: &str, page: &Page, leaves: &[Leaf], reference: &Value, shaper: &mut Shaper) -> Outcome {
    let mut out = Outcome {
        name: name.into(),
        worst: 0.,
        failed: 0,
        total: 0,
        notes: Vec::new(),
    };
    let show = |r: [f32; 4]| format!("{:.0},{:.0} {:.0}x{:.0}", r[0], r[1], r[2], r[3]);
    let judge = |out: &mut Outcome, what: String, ours: Option<[f32; 4]>, theirs: [f32; 4]| {
        out.total += 1;
        match ours {
            Some(ours) => {
                let (d, ok) = distance(ours, theirs);
                out.worst = out.worst.max(d);
                if !ok {
                    out.failed += 1;
                    out.notes.push(format!("{what}: ours {} browser {}", show(ours), show(theirs)));
                }
            }
            None => {
                out.failed += 1;
                out.worst = out.worst.max(theirs[2].max(theirs[3]));
                out.notes.push(format!("{what}: missing, browser {}", show(theirs)));
            }
        }
    };
    let wrong = |out: &mut Outcome, ok: bool, note: String| {
        out.total += 1;
        if !ok {
            out.failed += 1;
            out.notes.push(note);
        }
    };
    // Pictures keep their document order.
    let pictures: Vec<&Item> = page.items.iter().filter(|i| i.kind == Kind::Image && (i.w > 1.5 || i.h > 1.5)).collect();
    let theirs = reference["images"].as_array().cloned().unwrap_or_default();
    for (n, theirs) in theirs.iter().enumerate() {
        // The browser measures a picture with its own border and padding.
        let ours = pictures.get(n).map(|i| {
            let (b, p) = (i.style.border(), i.style.padding);
            [
                i.x - b[3] - p[3],
                i.y - b[0] - p[0],
                i.w + b[1] + b[3] + p[1] + p[3],
                i.h + b[0] + b[2] + p[0] + p[2],
            ]
        });
        judge(&mut out, format!("image {n}"), ours, rect(theirs));
    }
    for extra in pictures.iter().skip(theirs.len()) {
        wrong(&mut out, false, format!("a picture only we show: {}", show([extra.x, extra.y, extra.w, extra.h])));
    }
    // A run of text is found by what it says. Every character of ours can
    // answer for one character of the browser's, once.
    let mut runs: Vec<Run> = page
        .items
        .iter()
        .filter(|i| i.kind == Kind::Text && i.style.size > 0.)
        .map(|i| Run::new(i, &leaves[i.leaf - 1], shaper))
        .collect();
    for theirs in reference["texts"].as_array().into_iter().flatten() {
        let wanted = normal(theirs["text"].as_str().unwrap_or(""));
        if wanted.is_empty() {
            continue;
        }
        let label: String = wanted.iter().take(28).collect();
        // The whole of one run, a part of one run, or several whole runs in a row.
        let mut parts: Vec<(usize, usize, usize)> = Vec::new();
        if let Some(k) = (0..runs.len()).find(|k| runs[*k].chars.len() == wanted.len() && runs[*k].says(0, &wanted)) {
            parts.push((k, 0, wanted.len()));
        } else if let Some((k, at)) = (0..runs.len()).find_map(|k| {
            let last = runs[k].chars.len().checked_sub(wanted.len())?;
            (0..=last).find(|at| runs[k].says(*at, &wanted)).map(|at| (k, at))
        }) {
            parts.push((k, at, at + wanted.len()));
        } else {
            let mut at = 0;
            for k in 0..runs.len() {
                let n = runs[k].chars.len();
                if at < wanted.len() && n > 0 && n <= wanted.len() - at && runs[k].says(0, &wanted[at..at + n]) {
                    parts.push((k, 0, n));
                    at += n;
                }
            }
            if at != wanted.len() {
                parts.clear();
            }
        }
        let lines: Vec<[f32; 4]> = match theirs["lines"].as_array() {
            Some(lines) if !lines.is_empty() => lines.iter().map(rect).collect(),
            _ => vec![rect(theirs)],
        };
        let Some(first) = parts.first().map(|p| p.0) else {
            for line in &lines {
                judge(&mut out, format!("text {label:?}"), None, *line);
            }
            continue;
        };
        let mut boxes = Vec::new();
        for (k, from, to) in &parts {
            boxes.extend(runs[*k].boxes(*from, *to));
            runs[*k].taken[*from..*to].fill(true);
        }
        let ours = rows(boxes);
        if ours.len() != lines.len() {
            wrong(&mut out, false, format!("text {label:?}: {} lines, the browser has {}", ours.len(), lines.len()));
        }
        for (n, line) in lines.iter().enumerate().take(ours.len()) {
            judge(&mut out, format!("text {label:?} line {}", n + 1), Some(ours[n]), *line);
        }
        let item = runs[first].item;
        if let Some(size) = theirs["size"].as_f64() {
            let ours = item.style.size;
            wrong(&mut out, (ours - size as f32).abs() <= 0.5, format!("text {label:?}: {ours} px, the browser has {size} px"));
        }
        // A link without a colour of its own takes the reader's link colour.
        // That is only so where the browser used its own link colour too:
        // any other colour there is the author's, and the reader must show it.
        let reader_link = theirs["link"].as_bool() == Some(true)
            && item.style.link_fg.is_none()
            && hex(&theirs["color"]) == Some(BROWSER_LINK);
        // A run that is one link, coloured by nobody we know of, is painted
        // in the reader's link colour. If the browser shows another colour
        // there, an author's colour was lost.
        let leaf = &leaves[item.leaf - 1];
        let ours_is_reader_link = !leaf.link.is_empty() && item.style.link_fg.is_none() && !leaf.native();
        if let Some(colour) = hex(&theirs["color"]).filter(|c| ours_is_reader_link && *c != BROWSER_LINK) {
            wrong(&mut out, false, format!("text {label:?}: the reader's link colour, the browser has #{colour:06x}"));
        } else if let Some(colour) = hex(&theirs["color"]).filter(|_| !reader_link) {
            let ours = item.style.ink_on(tree::LIGHT_PAPER, !item.bare);
            // The reader replaces a colour only where it could not be read,
            // and text nobody coloured is written in the reader's own ink.
            let unreadable = match item.style.bg {
                // On a dark surface of the author's that is ordinary contrast.
                Some(bg) => tree::contrast(colour, bg) < if tree::luminance(bg) <= 0.179 { item.style.wanted() } else { 1.35 },
                None => tree::contrast(colour, tree::LIGHT_PAPER) < 3.,
            };
            let own_ink = item.style.fg.is_none() && item.style.bg.is_none() && colour == 0 && ours == READER_INK;
            if ours != colour && !unreadable && !own_ink {
                wrong(&mut out, false, format!("text {label:?}: #{ours:06x}, the browser has #{colour:06x}"));
            } else {
                out.total += 1;
            }
        }
    }
    for run in &runs {
        let left: String = run.chars.iter().zip(&run.taken).filter(|(_, t)| !**t).map(|(p, _)| p.c).take(28).collect();
        if !left.is_empty() {
            let i = run.item;
            wrong(&mut out, false, format!("text only we show: {left:?} at {}", show(i.ink)));
        }
    }
    // A painted box is found by its colour, then by the nearest rectangle.
    let paints: Vec<&Item> = page.items.iter().filter(|i| i.kind == Kind::Paint).collect();
    let mut used = vec![false; paints.len()];
    // The body paints the canvas. The browser reports it as the paper.
    // A wrapper in the paper's colour that fills the page may be the canvas too.
    let body = paints.first().is_some_and(|p| canvas(page, p));
    if let Some(p) = paints.first().filter(|_| body) {
        if let Some(paper) = hex(&reference["paper"]).filter(|_| p.style.own_bg.is_some()) {
            wrong(&mut out, p.style.own_bg == Some(paper), format!("paper {:06x?}, the browser has #{paper:06x}", p.style.own_bg));
        }
    }
    for theirs in reference["paints"].as_array().into_iter().flatten() {
        let r = rect(theirs);
        let bg = hex(&theirs["bg"]);
        let border: Vec<f32> = theirs["border"].as_array().into_iter().flatten().map(|w| w.as_f64().unwrap_or(0.) as f32).collect();
        let bordered = border.iter().any(|w| *w > 0.);
        let image = theirs["image"].as_bool() == Some(true);
        if bg.is_none() && !bordered && !image {
            continue;
        }
        let mut best: Option<(usize, f32)> = None;
        // The canvas comes last: a box of its own is the better answer.
        for (k, ours) in paints.iter().enumerate().skip(1).chain(paints.iter().enumerate().take(1)) {
            let same = match bg {
                Some(_) => ours.style.own_bg == bg,
                None if bordered => ours.style.own_bg.is_none() && ours.border.iter().any(|b| *b > 0.),
                None => ours.style.own_bg.is_none() && ours.style.backdrop > 0,
            };
            if used[k] || !same {
                continue;
            }
            let (d, _) = distance([ours.x, ours.y, ours.w, ours.h], r);
            if best.is_none_or(|b| d < b.1) {
                best = Some((k, d));
            }
        }
        let what = format!(
            "{} {}",
            theirs["tag"].as_str().unwrap_or("box"),
            theirs["bg"].as_str().unwrap_or(if bordered { "border" } else { "picture" })
        );
        let Some((k, _)) = best else {
            judge(&mut out, what, None, r);
            continue;
        };
        used[k] = true;
        let p = paints[k];
        judge(&mut out, what.clone(), Some([p.x, p.y, p.w, p.h]), r);
        if bordered {
            let same = (0..4).all(|side| (p.border[side] - border.get(side).copied().unwrap_or(0.)).abs() <= 0.6);
            wrong(&mut out, same, format!("{what}: borders {:?}, the browser has {border:?}", p.border));
            let side = border.iter().position(|w| *w > 0.).unwrap_or(0);
            let stroke = hex(&theirs["stroke"]);
            wrong(
                &mut out,
                stroke.is_none() || p.style.stroke[side] == stroke,
                format!("{what}: stroke {:06x?}, the browser has {stroke:06x?}", p.style.stroke[side]),
            );
        }
        let cap = r[2].min(r[3]) / 2.;
        let radius = (theirs["radius"].as_f64().unwrap_or(0.) as f32).min(cap);
        if radius > 0. || p.style.radius > 0. {
            let ours = p.style.radius.min(cap);
            wrong(&mut out, (ours - radius).abs() <= 1., format!("{what}: radius {ours}, the browser has {radius}"));
        }
    }
    for (k, p) in paints.iter().enumerate() {
        let visible = p.style.own_bg.is_some() || p.style.backdrop > 0 || p.border.iter().any(|b| *b > 0.);
        if used[k] || !visible || p.w < 1. || p.h < 1. || k == 0 && body {
            continue;
        }
        wrong(
            &mut out,
            false,
            format!("a box only we paint: {:06x?} at {}", p.style.own_bg, show([p.x, p.y, p.w, p.h])),
        );
    }
    // The page ends where its last content ends.
    if let Some(height) = reference["height"].as_f64() {
        let bottom = page
            .items
            .iter()
            .enumerate()
            .filter(|(k, i)| match i.kind {
                Kind::Text => i.style.size > 0.,
                Kind::Image => i.w > 1.5 || i.h > 1.5,
                Kind::Paint => !(*k == 0 && canvas(page, i)) && (i.style.own_bg.is_some() || i.style.backdrop > 0 || i.border.iter().any(|b| *b > 0.)),
                Kind::Marker => false,
            })
            .map(|(_, i)| if i.kind == Kind::Text { i.ink[1] + i.ink[3] } else { i.y + i.h })
            .fold(0f32, f32::max);
        let d = (bottom - height as f32).abs();
        out.worst = out.worst.max(d);
        wrong(&mut out, d <= tolerance(height as f32), format!("content ends at {bottom:.0}, the browser's at {height:.0}"));
    }
    out
}

/// Every corpus template and reading-pane fixture that has a reference.
pub(crate) fn cases(root: &Path) -> Vec<(String, std::path::PathBuf, std::path::PathBuf)> {
    let rendering = root.join("docs/design/rendering");
    let mut cases = Vec::new();
    for (pages, references, prefix) in [
        (rendering.join("corpus"), rendering.join("corpus/reference"), ""),
        (rendering.join("fixtures"), rendering.join("corpus/reference/fixtures"), "fixture-"),
    ] {
        let mut names: Vec<_> = std::fs::read_dir(&pages)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|e| e == "html"))
            .collect();
        names.sort();
        for path in names {
            let stem = path.file_stem().unwrap().to_string_lossy().to_string();
            let reference = references.join(format!("{stem}.json"));
            if reference.exists() {
                cases.push((format!("{prefix}{stem}"), path, reference));
            }
        }
    }
    cases
}

pub(crate) fn run(root: &Path, only: Option<&str>) -> Vec<Outcome> {
    let mut shaper = shaper(root);
    let mut outcomes = Vec::new();
    for (name, path, reference) in cases(root) {
        if only.is_some_and(|o| !name.contains(o)) {
            continue;
        }
        let html = std::fs::read_to_string(&path).unwrap();
        let reference: Value = serde_json::from_str(&std::fs::read_to_string(&reference).unwrap()).unwrap();
        outcomes.push(match page(&html, &mut shaper, WIDTH) {
            Some((page, leaves)) => compare(&name, &page, &leaves, &reference, &mut shaper),
            None => Outcome {
                name,
                worst: f32::MAX,
                failed: 1,
                total: 1,
                notes: vec!["not laid out: the reader falls back to rich text".into()],
            },
        });
    }
    outcomes
}
