//! Text measurement with the shaping stack Slint paints with, so a line the
//! engine breaks here breaks at the same place on screen.
use i_slint_common::styled_text::{self, Style as Span, StyledTextParagraph};
use parley::fontique;
use parley::style::{FontFamily, FontFamilyName, FontStyle, FontWeight, GenericFamily, OverflowWrap, WordBreak};
use parley::StyleProperty;
use std::borrow::Cow;
use std::collections::HashMap;

#[derive(Clone, PartialEq, Debug, Default)]
pub(crate) struct Font {
    pub(crate) family: String,
    pub(crate) size: f32,
    pub(crate) weight: i32,
    pub(crate) italic: bool,
    pub(crate) tracking: f32,
    /// A line may end between any two letters.
    pub(crate) break_all: bool,
}

/// A CSS generic family name.
fn generic(name: &str) -> Option<GenericFamily> {
    Some(match name.to_ascii_lowercase().as_str() {
        "monospace" => GenericFamily::Monospace,
        "serif" => GenericFamily::Serif,
        "sans-serif" => GenericFamily::SansSerif,
        "cursive" => GenericFamily::Cursive,
        "fantasy" => GenericFamily::Fantasy,
        "system-ui" => GenericFamily::SystemUi,
        _ => return None,
    })
}

/// The faces that stand for one a machine may not have: drawn to the same
/// widths, so that a line breaks where its author saw it break. A message
/// set in Helvetica is read in Arial on a machine that has no Helvetica,
/// as a browser reads it, and not in the face of the window.
fn stand_ins(family: &str) -> &'static [&'static str] {
    match family.to_ascii_lowercase().as_str() {
        "helvetica" | "helvetica neue" | "arimo" | "liberation sans" => &["Arial", "Helvetica", "Liberation Sans", "Arimo"],
        "times" | "tinos" | "liberation serif" => &["Times New Roman", "Liberation Serif", "Tinos"],
        "courier" | "cousine" | "liberation mono" => &["Courier New", "Liberation Mono", "Cousine"],
        _ => &[],
    }
}

/// Vertical metrics of the primary face as fractions of the font size.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Metrics {
    pub(crate) ascent: f32,
    pub(crate) descent: f32,
    pub(crate) gap: f32,
}

impl Metrics {
    /// The line height a browser uses for `line-height: normal`: each
    /// metric is rounded to a whole pixel before they are added.
    pub(crate) fn normal(&self, size: f32) -> f32 {
        (self.ascent * size).round() + (self.descent * size).round() + (self.gap * size).round()
    }
    /// The factor Slint multiplies its natural line height by.
    pub(crate) fn factor(&self, size: f32, leading: f32) -> f32 {
        let natural = (self.ascent + self.descent + self.gap) * size;
        if natural > 0. {
            leading / natural
        } else {
            1.
        }
    }
}

pub(crate) struct Shaper {
    fcx: parley::FontContext,
    lcx: parley::LayoutContext<()>,
    /// Families that replace every authored family. The browser gate pins
    /// both sides to the same bundled faces.
    forced: Vec<String>,
    scale: f32,
    metrics: HashMap<(String, i32, bool), Metrics>,
    /// Runs shaped so far.
    pub(crate) shapes: usize,
}

pub(crate) struct Shaped {
    layouts: Vec<parley::Layout<()>>,
    scale: f32,
    pub(crate) min: f32,
    pub(crate) max: f32,
}

#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Wrapped {
    pub(crate) lines: usize,
    /// The widest line.
    pub(crate) width: f32,
    /// Where the last line ends, for content that continues on it.
    pub(crate) last: f32,
}

/// A character of broken text: its line and its extent along that line.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Placed {
    pub(crate) c: char,
    pub(crate) line: usize,
    pub(crate) from: f32,
    pub(crate) to: f32,
    /// Its paragraph, and where it starts in the paragraph's text.
    pub(crate) para: usize,
    pub(crate) at: usize,
    /// It is read from right to left.
    pub(crate) rtl: bool,
    /// It starts a cluster. A letter and the marks on it are one cluster.
    pub(crate) start: bool,
}

impl Shaped {
    /// Every character in reading order with its place once the text is
    /// broken at `width`. The gate compares these with a browser's lines,
    /// and the reader's pointer is matched against them. `paragraphs` are
    /// the ones this was shaped from: their text is not kept twice.
    pub(crate) fn placed(&mut self, paragraphs: &[StyledTextParagraph], width: Option<f32>) -> Vec<Placed> {
        let mut out = Vec::new();
        let mut base = 0;
        for (para, (layout, text)) in self.layouts.iter_mut().zip(paragraphs.iter().map(|p| p.text.as_str())).enumerate() {
            layout.break_all_lines(width.map(|w| (w + 0.5) * self.scale));
            let mut found: Vec<(usize, Placed)> = Vec::new();
            let mut lines = 0;
            for (k, line) in layout.lines().enumerate() {
                lines = k + 1;
                let mut x = 0f32;
                for run in line.runs() {
                    let rtl = run.is_rtl();
                    for cluster in run.visual_clusters() {
                        let range = cluster.text_range();
                        let to = x + cluster.advance();
                        for (at, c) in text.get(range.clone()).unwrap_or("").char_indices() {
                            found.push((
                                range.start + at,
                                Placed {
                                    c,
                                    line: base + k,
                                    from: x / self.scale,
                                    to: to / self.scale,
                                    para,
                                    at: range.start + at,
                                    rtl,
                                    start: at == 0,
                                },
                            ));
                        }
                        x = to;
                    }
                }
            }
            found.sort_by_key(|f| f.0);
            out.extend(found.into_iter().map(|f| f.1));
            base += lines.max(1);
        }
        out
    }

    pub(crate) fn wrap(&mut self, width: Option<f32>) -> Wrapped {
        let mut out = Wrapped::default();
        for layout in &mut self.layouts {
            // Half a pixel of slack keeps a line that fits exactly from breaking on rounding.
            layout.break_all_lines(width.map(|w| (w + 0.5) * self.scale));
            let mut lines = 0;
            for line in layout.lines() {
                let m = line.metrics();
                out.last = (m.advance - m.hanging_advance).max(0.) / self.scale;
                out.width = out.width.max(out.last);
                lines += 1;
            }
            if lines == 0 {
                out.last = 0.;
            }
            out.lines += lines.max(1);
        }
        out
    }
}

/// Paragraphs of a text leaf as Slint will see them.
pub(crate) fn paragraphs(text: &str, markdown: bool) -> Vec<StyledTextParagraph> {
    if markdown {
        let (paragraphs, errors) = styled_text::parse_interpolated::<Vec<StyledTextParagraph>>(text, &[]);
        if errors.is_empty() && !paragraphs.is_empty() {
            return paragraphs;
        }
    }
    text.split('\n')
        .map(|line| styled_text::paragraph_from_plain_text(line.into()))
        .collect()
}

impl Shaper {
    pub(crate) fn new(collection: fontique::Collection, forced: &[&str], scale: f32) -> Self {
        Self {
            fcx: parley::FontContext {
                collection,
                source_cache: Default::default(),
            },
            lcx: parley::LayoutContext::new(),
            forced: forced.iter().map(|f| f.to_string()).collect(),
            scale: if scale > 0. { scale } else { 1. },
            metrics: HashMap::new(),
            shapes: 0,
        }
    }

    fn build(&mut self, text: &str, spans: &[styled_text::FormattedSpan], font: &Font, anywhere: bool) -> parley::Layout<()> {
        let mut names: Vec<FontFamilyName> = Vec::new();
        if self.forced.is_empty() {
            match generic(&font.family) {
                Some(family) => names.push(FontFamilyName::Generic(family)),
                None if !font.family.is_empty() => {
                    names.push(FontFamilyName::named(font.family.as_str()));
                    names.extend(stand_ins(&font.family).iter().copied().map(FontFamilyName::named));
                }
                None => {}
            }
        } else {
            names.extend(self.forced.iter().map(|f| FontFamilyName::named(f.as_str())));
        }
        names.push(FontFamilyName::Generic(GenericFamily::SystemUi));
        names.push(FontFamilyName::Generic(GenericFamily::SansSerif));
        let mut builder = self.lcx.ranged_builder(&mut self.fcx, text, self.scale, false);
        builder.push_default(FontFamily::List(Cow::Borrowed(&names)));
        builder.push_default(StyleProperty::FontWeight(FontWeight::new(if font.weight > 0 {
            font.weight as f32
        } else {
            400.
        })));
        if font.tracking != 0. {
            builder.push_default(StyleProperty::LetterSpacing(font.tracking));
        }
        builder.push_default(StyleProperty::FontStyle(if font.italic {
            FontStyle::Italic
        } else {
            FontStyle::Normal
        }));
        builder.push_default(StyleProperty::FontSize(font.size));
        builder.push_default(StyleProperty::WordBreak(if font.break_all {
            WordBreak::BreakAll
        } else {
            WordBreak::Normal
        }));
        builder.push_default(StyleProperty::OverflowWrap(if anywhere {
            OverflowWrap::Anywhere
        } else {
            OverflowWrap::Normal
        }));
        for span in spans {
            match span.style {
                Span::Emphasis => builder.push(StyleProperty::FontStyle(FontStyle::Italic), span.range.clone()),
                Span::Strong => builder.push(StyleProperty::FontWeight(FontWeight::BOLD), span.range.clone()),
                Span::Code => {
                    builder.push(
                        StyleProperty::FontFamily(FontFamily::Single(FontFamilyName::Generic(GenericFamily::Monospace))),
                        span.range.clone(),
                    );
                    builder.push(StyleProperty::FontSize(font.size * 0.85), span.range.clone());
                }
                _ => {}
            }
        }
        builder.build(text)
    }

    pub(crate) fn shape(&mut self, paragraphs: &[StyledTextParagraph], font: &Font) -> Shaped {
        self.shapes += 1;
        let mut shaped = Shaped {
            layouts: Vec::with_capacity(paragraphs.len()),
            scale: self.scale,
            min: 0.,
            max: 0.,
        };
        for p in paragraphs {
            let layout = self.build(&p.text, &p.formatting, font, true);
            let widths = layout.calculate_content_widths();
            shaped.max = shaped.max.max(widths.max / self.scale);
            // A long word is painted broken, but it still asks for its full
            // width when a table sizes its columns, as it does in a browser.
            let whole = self.build(&p.text, &p.formatting, font, false).calculate_content_widths();
            shaped.min = shaped.min.max(whole.min / self.scale);
            shaped.layouts.push(layout);
        }
        shaped
    }

    /// The family Slint is asked for. It takes a family by name only, so a
    /// generic family is named as the face this machine uses for it.
    pub(crate) fn concrete(&mut self, family: &str) -> String {
        let Some(wanted) = generic(family) else {
            // A face this machine does not have is asked for as the one
            // that stood in for it when the text was measured.
            if !family.is_empty() && self.forced.is_empty() && self.fcx.collection.family_id(family).is_none() {
                for stand_in in stand_ins(family) {
                    if self.fcx.collection.family_id(stand_in).is_some() {
                        return (*stand_in).to_string();
                    }
                }
            }
            return family.to_string();
        };
        let found = self.fcx.collection.generic_families(wanted).next();
        found
            .and_then(|id| self.fcx.collection.family_name(id).map(str::to_owned))
            .unwrap_or_default()
    }

    pub(crate) fn metrics(&mut self, font: &Font) -> Metrics {
        // The face depends on the exact weight: Arial at 900 is Arial Black,
        // whose metrics are not those of Arial Bold.
        let key = (font.family.clone(), font.weight, font.italic);
        if let Some(m) = self.metrics.get(&key) {
            return *m;
        }
        let probe = Font { size: 16., ..font.clone() };
        let mut layout = self.build("x", &[], &probe, true);
        layout.break_all_lines(None);
        let mut found = Metrics {
            ascent: 0.905,
            descent: 0.212,
            gap: 0.033,
        };
        if let Some(run) = layout.lines().next().and_then(|line| line.runs().next()) {
            use skrifa::MetadataProvider;
            let data = run.font();
            if let Ok(face) = skrifa::FontRef::from_index(data.data.data(), data.index) {
                let m = face.metrics(skrifa::instance::Size::unscaled(), skrifa::instance::LocationRef::default());
                let upm = m.units_per_em as f32;
                if upm > 0. {
                    found = Metrics {
                        ascent: m.ascent / upm,
                        descent: -m.descent / upm,
                        gap: m.leading / upm,
                    };
                }
            }
        }
        self.metrics.insert(key, found);
        found
    }
}
