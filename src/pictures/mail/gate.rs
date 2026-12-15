//! Compare the engine's box geometry with boxes captured once from a
//! browser. The references are committed, so the gate needs no browser.
//!
//! `docs/design/rendering/corpus/tools/capture.mjs` writes one JSON file per
//! template: every picture, every run of text and every painted box with its
//! rectangle at a 680 pixel viewport. Both sides use the bundled gate fonts.
use super::engine::{self, Item, Kind, Page};
use super::text::Shaper;
use super::tree::{self, Leaf};
use parley::fontique;
use serde_json::Value;
use std::path::Path;

pub(crate) const WIDTH: f32 = 680.;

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
fn normal(text: &str) -> String {
    text.chars().filter(|c| !c.is_whitespace()).flat_map(char::to_lowercase).collect()
}

fn rect(v: &Value) -> [f32; 4] {
    ["x", "y", "w", "h"].map(|k| v[k].as_f64().unwrap_or(0.) as f32)
}

/// Distance between rectangles and whether every edge is within tolerance.
fn distance(ours: [f32; 4], theirs: [f32; 4]) -> (f32, bool) {
    let mut worst = 0f32;
    let mut ok = true;
    for k in 0..4 {
        let d = (ours[k] - theirs[k]).abs();
        worst = worst.max(d);
        // Positions are judged against the size along the same axis.
        ok &= d <= tolerance(theirs[2 + k % 2]);
    }
    (worst, ok)
}

fn hex(v: &Value) -> Option<u32> {
    u32::from_str_radix(v.as_str()?.trim_start_matches('#'), 16).ok()
}

pub(crate) fn compare(name: &str, page: &Page, leaves: &[Leaf], reference: &Value) -> Outcome {
    let mut out = Outcome {
        name: name.into(),
        worst: 0.,
        failed: 0,
        total: 0,
        notes: Vec::new(),
    };
    let judge = |out: &mut Outcome, what: String, ours: Option<[f32; 4]>, theirs: [f32; 4]| {
        out.total += 1;
        match ours {
            Some(ours) => {
                let (d, ok) = distance(ours, theirs);
                out.worst = out.worst.max(d);
                if !ok {
                    out.failed += 1;
                    out.notes.push(format!(
                        "{what}: ours {:.0},{:.0} {:.0}x{:.0} browser {:.0},{:.0} {:.0}x{:.0}",
                        ours[0], ours[1], ours[2], ours[3], theirs[0], theirs[1], theirs[2], theirs[3]
                    ));
                }
            }
            None => {
                out.failed += 1;
                out.worst = out.worst.max(theirs[2].max(theirs[3]));
                out.notes.push(format!(
                    "{what}: missing, browser {:.0},{:.0} {:.0}x{:.0}",
                    theirs[0], theirs[1], theirs[2], theirs[3]
                ));
            }
        }
    };
    // Pictures keep their document order.
    let pictures: Vec<&Item> = page.items.iter().filter(|i| i.kind == Kind::Image).collect();
    for (n, theirs) in reference["images"].as_array().into_iter().flatten().enumerate() {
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
    // A run of text is found by what it says.
    let texts: Vec<(&Item, String)> = page
        .items
        .iter()
        .filter(|i| i.kind == Kind::Text)
        .map(|i| (i, normal(&leaves[i.leaf - 1].label)))
        .collect();
    let mut used = vec![false; texts.len()];
    for theirs in reference["texts"].as_array().into_iter().flatten() {
        let wanted = normal(theirs["text"].as_str().unwrap_or(""));
        if wanted.is_empty() {
            continue;
        }
        let r = rect(theirs);
        let label: String = wanted.chars().take(28).collect();
        let exact = (0..texts.len()).find(|k| !used[*k] && texts[*k].1.eq_ignore_ascii_case(&wanted));
        if let Some(k) = exact {
            used[k] = true;
            judge(&mut out, format!("text {label:?}"), Some(texts[k].0.ink), r);
            continue;
        }
        // The browser reports each element's text. One of our runs may hold several.
        let part = (0..texts.len()).find(|k| texts[*k].1.to_lowercase().contains(&wanted.to_lowercase()));
        match part {
            Some(k) => {
                used[k] = true;
                let ink = texts[k].0.ink;
                let inside = r[0] + tolerance(r[2]) >= ink[0]
                    && r[0] + r[2] <= ink[0] + ink[2] + tolerance(r[2])
                    && r[1] + tolerance(r[3]) >= ink[1]
                    && r[1] + r[3] <= ink[1] + ink[3] + tolerance(r[3]);
                out.total += 1;
                if !inside {
                    out.failed += 1;
                    let d = (r[0] - ink[0]).abs().max((r[1] - ink[1]).abs());
                    out.worst = out.worst.max(d);
                    out.notes.push(format!(
                        "text {label:?}: ours {:.0},{:.0} {:.0}x{:.0} does not hold browser {:.0},{:.0} {:.0}x{:.0}",
                        ink[0], ink[1], ink[2], ink[3], r[0], r[1], r[2], r[3]
                    ));
                }
            }
            None => {
                // Or the browser's element spans several of our runs.
                let parts: Vec<usize> = (0..texts.len())
                    .filter(|k| !used[*k] && !texts[*k].1.is_empty() && wanted.contains(&texts[*k].1))
                    .collect();
                let covered: usize = parts.iter().map(|k| texts[*k].1.len()).sum();
                if covered * 10 < wanted.len() * 9 {
                    judge(&mut out, format!("text {label:?}"), None, r);
                    continue;
                }
                let mut union = [f32::MAX, f32::MAX, f32::MIN, f32::MIN];
                for k in parts {
                    used[k] = true;
                    let ink = texts[k].0.ink;
                    union = [
                        union[0].min(ink[0]),
                        union[1].min(ink[1]),
                        union[2].max(ink[0] + ink[2]),
                        union[3].max(ink[1] + ink[3]),
                    ];
                }
                let ours = [union[0], union[1], union[2] - union[0], union[3] - union[1]];
                judge(&mut out, format!("text {label:?}"), Some(ours), r);
            }
        }
    }
    // A painted box is found by its colour, then by the nearest rectangle.
    let paints: Vec<&Item> = page.items.iter().filter(|i| i.kind == Kind::Paint).collect();
    let mut used = vec![false; paints.len()];
    for theirs in reference["paints"].as_array().into_iter().flatten() {
        let r = rect(theirs);
        let bg = hex(&theirs["bg"]);
        let bordered = theirs["border"].as_array().is_some_and(|b| b.iter().any(|w| w.as_f64().unwrap_or(0.) > 0.));
        if bg.is_none() && !bordered {
            continue;
        }
        let mut best: Option<(usize, f32)> = None;
        for (k, ours) in paints.iter().enumerate() {
            if used[k] || bg.is_some() && ours.style.own_bg != bg || bg.is_none() && !ours.border.iter().any(|b| *b > 0.) {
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
            theirs["bg"].as_str().unwrap_or("border")
        );
        match best {
            Some((k, _)) => {
                used[k] = true;
                let p = paints[k];
                judge(&mut out, what, Some([p.x, p.y, p.w, p.h]), r);
            }
            None => judge(&mut out, what, None, r),
        }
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
            Some((page, leaves)) => compare(&name, &page, &leaves, &reference),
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
