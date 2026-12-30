//! Parse the sanitized reader copy into a box tree with computed styles.
//!
//! Every styled element owns one box. Text between boxes becomes a leaf that
//! carries its inline formatting as Markdown. Pictures are leaves as well, so
//! the picture worker can resolve them without knowing the tree.
use super::super::{tokens, StartTag, Token};
use super::css::{self, color, unit, Unit};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum HtmlDir {
    Ltr,
    Rtl,
    /// `dir="auto"` referencing an index in the parser's table so every
    /// fragment inside the same element shares one resolved direction.
    Auto(usize),
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(crate) enum Len {
    #[default]
    Auto,
    Px(f32),
    Pct(f32),
}

impl Len {
    pub(crate) fn resolve(self, base: f32) -> Option<f32> {
        match self {
            Len::Auto => None,
            Len::Px(n) => Some(n),
            Len::Pct(p) => Some(base * p / 100.),
        }
    }
    pub(crate) fn px(self) -> f32 {
        match self {
            Len::Px(n) => n,
            _ => 0.,
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub(crate) enum Display {
    #[default]
    Inline,
    Block,
    InlineBlock,
    Table,
    Row,
    Cell,
    None,
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub(crate) enum Leading {
    #[default]
    Normal,
    Px(f32),
    Factor(f32),
}

pub(crate) const DEFAULT_SIZE: f32 = 16.;
const MIN_SIZE: f32 = 1.;
const MAX_SIZE: f32 = 160.;

#[derive(Clone, Copy, Debug)]
pub(crate) struct Style {
    /// Stable identifier of the leaf this style belongs to. Zero for boxes.
    pub(crate) leaf: usize,
    pub(crate) display: Display,
    // Box properties. None of these is inherited.
    pub(crate) width: Len,
    pub(crate) height: Len,
    pub(crate) min_width: Len,
    pub(crate) max_width: Len,
    pub(crate) min_height: f32,
    pub(crate) margin: [Len; 4],
    pub(crate) padding: [f32; 4],
    widths: [f32; 4],
    lines: [bool; 4],
    pub(crate) stroke: [Option<u32>; 4],
    pub(crate) radius: f32,
    pub(crate) own_bg: Option<u32>,
    pub(crate) backdrop: usize,
    pub(crate) repeat: i32,
    /// How the picture behind the box fills it: 0 at its own size, 1 so
    /// that it covers the box, 2 so that all of it shows, 3 stretched.
    pub(crate) fit: i32,
    /// Where it sits: 0 at the top left corner, 1 in the middle, 2 in the
    /// middle of the top edge.
    pub(crate) place: i32,
    /// Where it sits, sideways and then downwards: how much of the room
    /// left over is before it, from none to all of it, and how many
    /// pixels further on it is moved.
    pub(crate) spot: [f32; 2],
    pub(crate) nudge: [f32; 2],
    /// A gradient behind the box: the side it runs to, counted from down
    /// through right and up to left, and its first and last colours.
    pub(crate) gradient: Option<(u8, u32, u32)>,
    /// The author hides this from Word. Alone that hides nothing here.
    mso: bool,
    pub(crate) is_backdrop: bool,
    pub(crate) border_box: bool,
    /// 1 left, 2 right. Set by `float` and by `align` on tables and images.
    pub(crate) float: i32,
    /// 0 unset, 1 top, 2 bottom, 3 middle, 4 baseline.
    pub(crate) valign: i32,
    pub(crate) centered: bool,
    pub(crate) colspan: u16,
    /// How many rows a cell stands in, from its own down.
    pub(crate) rowspan: u16,
    pub(crate) attr_w: f32,
    pub(crate) attr_h: f32,
    pub(crate) spacer: bool,
    hidden: bool,
    /// The element, or one it is in, is pulled out of its place by a
    /// margin below nothing: what it paints may lie over what came before.
    pub(crate) drawn_out: bool,
    /// A margin below nothing, however small, is on the element, on one
    /// before it in the page, or on one in it: the layout may have moved
    /// it out of the place it would have, over what came before. The
    /// margin under a box pulls the next one, the margin beside a box in
    /// a line pulls the next in the line, and the margin above a first
    /// child is its parent's.
    pub(crate) shifted: bool,
    clipped: bool,
    collapsed: bool,
    // Table context: a table hands these to its own cells.
    pub(crate) spacing: f32,
    cell_pad: f32,
    pub(crate) fixed: bool,
    // Inherited text properties.
    pub fg: Option<u32>,
    /// The nearest authored surface colour behind this box, for contrast.
    pub bg: Option<u32>,
    pub(crate) over_image: bool,
    pub(crate) size: f32,
    pub(crate) family: Option<[u8; 64]>,
    pub(crate) weight: i32,
    pub(crate) italic: bool,
    pub(crate) undecorated: bool,
    pub(crate) underline: bool,
    pub(crate) leading: Leading,
    pub(crate) tracking: f32,
    /// 0 = start, 1 = center, 2 = right, 3 = explicit left.
    pub align: i32,
    /// Block-level alignment from an `align` attribute: 1 center, 2 right.
    pub(crate) legacy: i32,
    /// The alignment came from an attribute. A table does not inherit it.
    attributed: bool,
    /// The author styled this element: it needs the layout, not plain rich text.
    pub(crate) authored: bool,
    pub(crate) upper: bool,
    pub(crate) nowrap: bool,
    /// White space and line breaks are kept as written.
    pub(crate) pre: bool,
    /// `word-break: break-all`: a line may end between any two letters.
    pub(crate) break_all: bool,
    /// Inherited explicit HTML `dir` attribute or CSS `direction`.
    pub dir: Option<HtmlDir>,
    pub(crate) rtl: bool,
    /// Enclosing `<table>`/`<tr>` direction, resolved after tokenization.
    pub row_dir: Option<HtmlDir>,
    pub row_rtl: bool,
    pub button: bool,
    pub(crate) link_fg: Option<u32>,
    /// This element's own style or attributes set a colour.
    pub(crate) colored: bool,
    /// A font size was set somewhere above, or here.
    pub(crate) sized: bool,
    pub(crate) space_before: bool,
    pub(crate) space_after: bool,
}

impl Default for Style {
    fn default() -> Self {
        Self {
            leaf: 0,
            display: Display::Inline,
            width: Len::Auto,
            height: Len::Auto,
            min_width: Len::Auto,
            max_width: Len::Auto,
            min_height: 0.,
            margin: [Len::Px(0.); 4],
            padding: [0.; 4],
            widths: [3.; 4],
            lines: [false; 4],
            stroke: [None; 4],
            radius: 0.,
            own_bg: None,
            backdrop: 0,
            repeat: 0,
            fit: 0,
            place: 0,
            spot: [0.; 2],
            nudge: [0.; 2],
            gradient: None,
            mso: false,
            is_backdrop: false,
            border_box: false,
            float: 0,
            valign: 0,
            centered: false,
            colspan: 1,
            rowspan: 1,
            attr_w: 0.,
            attr_h: 0.,
            spacer: false,
            hidden: false,
            drawn_out: false,
            shifted: false,
            clipped: false,
            collapsed: false,
            spacing: 0.,
            cell_pad: 1.,
            fixed: false,
            fg: None,
            bg: None,
            over_image: false,
            size: DEFAULT_SIZE,
            family: None,
            weight: 0,
            italic: false,
            undecorated: false,
            underline: false,
            leading: Leading::Normal,
            tracking: 0.,
            align: 0,
            legacy: 0,
            attributed: false,
            authored: false,
            upper: false,
            nowrap: false,
            pre: false,
            break_all: false,
            dir: None,
            rtl: false,
            row_dir: None,
            row_rtl: false,
            button: false,
            link_fg: None,
            colored: false,
            sized: false,
            space_before: false,
            space_after: false,
        }
    }
}

const SIDES: [&str; 4] = ["top", "right", "bottom", "left"];

/// The reader's own paper in the light and in the dark theme.
pub(crate) const LIGHT_PAPER: u32 = 0xffffff;
pub(crate) const DARK_PAPER: u32 = 0x17161c;

pub(crate) fn luminance(rgb: u32) -> f64 {
    let channel = |shift: u32| {
        let v = f64::from((rgb >> shift) & 255) / 255.;
        if v <= 0.04045 {
            v / 12.92
        } else {
            ((v + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * channel(16) + 0.7152 * channel(8) + 0.0722 * channel(0)
}

/// `fg` if it can be read on dark `paper`, or else the same hue lighter.
/// A dark colour becomes as light as it was dark, so that what the author
/// made quieter stays quieter; then it is lightened until it can be read.
fn readable(fg: u32, paper: u32, wanted: f64) -> u32 {
    if contrast(fg, paper) >= wanted {
        return fg;
    }
    // A page asks for the same few colours on the same few surfaces at
    // every paint and every width: each is worked out once.
    thread_local! {
        static MADE: std::cell::RefCell<std::collections::HashMap<(u32, u32, u64), u32>> = std::cell::RefCell::new(std::collections::HashMap::new());
    }
    let key = (fg, paper, wanted.to_bits());
    if let Some(known) = MADE.with(|made| made.borrow().get(&key).copied()) {
        return known;
    }
    let made = lightened(fg, paper, wanted);
    MADE.with(|made_before| {
        let mut all = made_before.borrow_mut();
        if all.len() >= 4096 {
            all.clear();
        }
        all.insert(key, made);
    });
    made
}

fn lightened(fg: u32, paper: u32, wanted: f64) -> u32 {
    let [r, g, b] = [16, 8, 0].map(|shift| f64::from((fg >> shift) & 255) / 255.);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let light = (max + min) / 2.;
    let spread = max - min;
    let saturation = if spread == 0. { 0. } else { spread / (1. - (2. * light - 1.).abs()) };
    let hue = if spread == 0. {
        0.
    } else if max == r {
        ((g - b) / spread).rem_euclid(6.)
    } else if max == g {
        (b - r) / spread + 2.
    } else {
        (r - g) / spread + 4.
    };
    let colour = |light: f64| {
        let chroma = (1. - (2. * light - 1.).abs()) * saturation;
        let x = chroma * (1. - (hue.rem_euclid(2.) - 1.).abs());
        let (r, g, b) = match hue as u32 {
            0 => (chroma, x, 0.),
            1 => (x, chroma, 0.),
            2 => (0., chroma, x),
            3 => (0., x, chroma),
            4 => (x, 0., chroma),
            _ => (chroma, 0., x),
        };
        let m = light - chroma / 2.;
        [r, g, b].iter().fold(0u32, |rgb, v| rgb << 8 | ((v + m).clamp(0., 1.) * 255.).round() as u32)
    };
    let mut light = light.max(1. - light);
    while contrast(colour(light), paper) < wanted && light < 1. {
        light = (light + 0.02).min(1.);
    }
    colour(light)
}

pub(crate) fn contrast(a: u32, b: u32) -> f64 {
    let (a, b) = (luminance(a), luminance(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

/// A surface the author painted, as the dark theme shows it. A light one
/// becomes as dark as it was light: white is the reader's own dark paper,
/// so that a white page is one with the pane around it, and a light grey
/// is a little lighter than that. A surface that is dark already stays,
/// and so does one of a strong colour, which is the sender's own mark.
pub(crate) fn adapted(bg: u32) -> u32 {
    let turned = turned(bg);
    // Never lighter than the author made it: a middling grey that the
    // rule would lift stays the grey it is, and the text on it stays read.
    if luminance(turned) > luminance(bg) {
        bg
    } else {
        turned
    }
}

/// `fg` as it can be read on `surface`, which is what is painted behind
/// it: itself if it can be, else the same hue made lighter, and if no
/// lighter colour can be read there, black or white, whichever is read
/// better. One of the two reaches 4.5 to 1 on any surface.
pub(crate) fn legible(fg: u32, surface: u32, wanted: f64) -> u32 {
    let lighter = readable(fg, surface, wanted);
    if contrast(lighter, surface) >= wanted {
        lighter
    } else if contrast(0xffffff, surface) >= contrast(0, surface) {
        0xffffff
    } else {
        0
    }
}

fn turned(bg: u32) -> u32 {
    let [r, g, b] = [16, 8, 0].map(|shift| f64::from((bg >> shift) & 255) / 255.);
    let (max, min) = (r.max(g).max(b), r.min(g).min(b));
    let light = (max + min) / 2.;
    let spread = max - min;
    let saturation = if spread == 0. { 0. } else { spread / (1. - (2. * light - 1.).abs()).max(1e-6) };
    if light <= 0.35 || saturation >= 0.45 && spread >= 0.25 && light <= 0.62 {
        return bg;
    }
    let [pr, pg, pb] = [16, 8, 0].map(|shift| f64::from((DARK_PAPER >> shift) & 255) / 255.);
    let paper = (pr.max(pg).max(pb) + pr.min(pg).min(pb)) / 2.;
    // How far over the paper it stands: as far as it was under white.
    let lift = (1. - light) * 0.7;
    let byte = |v: f64| (v.clamp(0., 1.) * 255.).round() as u32;
    if spread < 0.06 {
        // No colour to speak of: the paper itself, lifted.
        return byte(pr + lift) << 16 | byte(pg + lift) << 8 | byte(pb + lift);
    }
    let hue = if max == r {
        ((g - b) / spread).rem_euclid(6.)
    } else if max == g {
        (b - r) / spread + 2.
    } else {
        (r - g) / spread + 4.
    };
    let light = paper + lift;
    let chroma = (1. - (2. * light - 1.).abs()) * saturation.min(1.) * 0.6;
    let x = chroma * (1. - (hue.rem_euclid(2.) - 1.).abs());
    let (r, g, b) = match hue as u32 {
        0 => (chroma, x, 0.),
        1 => (x, chroma, 0.),
        2 => (0., chroma, x),
        3 => (0., x, chroma),
        4 => (x, 0., chroma),
        _ => (chroma, 0., x),
    };
    let m = light - chroma / 2.;
    byte(r + m) << 16 | byte(g + m) << 8 | byte(b + m)
}

/// The colours of a sweep from one colour to another: its two ends and
/// seven between them, each of red, green and blue going evenly from the
/// one to the other, as the sweep is painted.
pub(crate) fn sweep(a: u32, b: u32) -> [u32; 9] {
    std::array::from_fn(|k| {
        [16, 8, 0].iter().fold(0, |rgb, shift| {
            let (from, to) = (((a >> shift) & 255) as f32, ((b >> shift) & 255) as f32);
            rgb << 8 | ((from + (to - from) * k as f32 / 8.).round() as u32).min(255)
        })
    })
}

/// Text on a sweep from one colour to another, as the dark theme paints
/// its two ends. A colour that is read on both ends is not yet read all
/// the way: a grey between black and yellow is read on each and is lost
/// where the sweep passes it, and a sweep between two colours can be
/// darker in its middle than at either end. So the colour is held
/// against the sweep all along, and it is not one whose own lightness is
/// between the darkest and the lightest of the sweep. The author's is
/// kept if it is read so, then what can be read on either end, then white
/// and black. Where none of these is, the text gets a surface of its own
/// behind it, the darker end, which is the second thing given back.
pub(crate) fn legible_between(fg: u32, a: u32, b: u32, wanted: f64) -> (u32, Option<u32>) {
    let stops = sweep(a, b);
    let (darkest, lightest) = stops.iter().map(|stop| luminance(*stop)).fold((f64::MAX, f64::MIN), |(low, high), l| (low.min(l), high.max(l)));
    let read = |ink: u32| {
        let own = luminance(ink);
        (own >= lightest || own <= darkest) && stops.iter().all(|stop| contrast(ink, *stop) >= wanted)
    };
    for ink in [fg, legible(fg, a, wanted), legible(fg, b, wanted), 0xffffff, 0] {
        if read(ink) {
            return (ink, None);
        }
    }
    let backing = if luminance(a) <= luminance(b) { a } else { b };
    (legible(fg, backing, wanted), Some(backing))
}

/// The same for the body, which paints the whole page: a light body with
/// no colour to speak of is the reader's dark paper itself, whatever grey
/// it was, so that the page around a column of fixed width is the pane.
pub(crate) fn adapted_page(bg: u32) -> u32 {
    let [r, g, b] = [16, 8, 0].map(|shift| (bg >> shift) & 255);
    let spread = r.max(g).max(b) - r.min(g).min(b);
    if adapted(bg) != bg && spread < 16 {
        DARK_PAPER
    } else {
        adapted(bg)
    }
}

/// The line around a box in the dark theme. A light line turns dark with
/// the surface it is on. A dark one stays unless it can no longer be told
/// from that surface, and then it turns light. `surface` is what is
/// painted under the line.
pub(crate) fn edge_adapted(stroke: u32, surface: u32) -> u32 {
    let turned = adapted(stroke);
    if turned != stroke || contrast(stroke, surface) >= 1.25 {
        turned
    } else {
        readable(stroke, surface, 1.6)
    }
}

impl Style {
    /// The colour text is painted in. An author's colour on the author's own
    /// surface stands unless it cannot be read at all. On the reader's own
    /// paper a colour has to be readable in the current theme.
    #[cfg(test)]
    pub(crate) fn ink(&self, paper: u32) -> u32 {
        self.ink_on(paper, true)
    }

    /// The contrast text of this size needs on a dark surface: 4.5 to 1,
    /// or 3 to 1 for large text.
    pub(crate) fn wanted(&self) -> f64 {
        if self.size >= 24. || self.size >= 18.66 && self.bold() {
            3.
        } else {
            4.5
        }
    }

    /// The same, knowing whether the picture behind the text is painted.
    pub(crate) fn ink_on(&self, paper: u32, picture: bool) -> u32 {
        let style = self;
        let themed = if paper == LIGHT_PAPER { 0x2c2a31 } else { 0xe0dce8 };
        match (style.bg, style.over_image && picture) {
            // Nobody can measure contrast against a picture.
            (_, true) => style.fg.unwrap_or(0),
            (Some(bg), _) => {
                let fg = style.fg.unwrap_or(0);
                let dark = luminance(bg) <= 0.179;
                if contrast(fg, bg) < 1.35 {
                    // Text nobody could see at all.
                    if dark {
                        0xffffff
                    } else {
                        0
                    }
                } else if dark && paper == DARK_PAPER {
                    // In the dark theme text on the author's own dark
                    // surface has to be read as well as text on the dark
                    // pane. A colour short of that keeps its hue and is
                    // made lighter. In the light theme the author's
                    // colours are the author's, as in the browser.
                    readable(fg, bg, style.wanted())
                } else {
                    fg
                }
            }
            (None, _) => match style.fg {
                // On the light pane a colour that can be read is the author's.
                Some(fg) if paper == LIGHT_PAPER => {
                    if contrast(fg, paper) >= 3. {
                        fg
                    } else {
                        themed
                    }
                }
                // The author chose it for white paper. On the dark pane
                // it is kept if it can be read there, and otherwise made
                // light enough: ordinary text needs 4.5 to 1, large text 3.
                Some(fg) => readable(fg, paper, style.wanted()),
                None => themed,
            },
        }
    }

    /// The colour text is painted in when the dark theme adapts the
    /// message. `painted` is the surface as it is painted behind the text,
    /// which is not always what [`adapted`] makes of the author's colour:
    /// the page itself turns into the reader's paper. On a surface that
    /// was changed the author's colour is kept if it can be read on what
    /// is painted, 4.5 to 1 or 3 to 1 for large text, and is otherwise
    /// made so. On a surface that stayed as it was, and on the pane, it
    /// is what the dark theme paints anyway.
    pub(crate) fn ink_adapted(&self, painted: Option<u32>, picture: bool) -> u32 {
        self.ink_adapted_at(painted, picture, self.wanted())
    }

    /// The same, saying how well the text has to be read: the words of a
    /// button on a strong colour that is kept are held to 3 to 1, as
    /// large text is, so that white on a brand's blue stays white.
    pub(crate) fn ink_adapted_at(&self, painted: Option<u32>, picture: bool, wanted: f64) -> u32 {
        match (self.bg, painted) {
            // Every solid surface that is known, changed or kept: a strong
            // colour the dark theme leaves as it is can be as poor under
            // its text as a light one, and the text is made readable there
            // too.
            (Some(bg), Some(surface)) if !(self.over_image && picture) => legible(self.seen(bg, surface), surface, wanted),
            _ => self.ink_on(DARK_PAPER, picture),
        }
    }

    /// The author's colour, or one that shows where the author's could
    /// not be seen at all on the author's own surface, as the light theme
    /// shows it.
    fn seen(&self, bg: u32, surface: u32) -> u32 {
        let fg = self.fg.unwrap_or(0);
        if contrast(fg, bg) >= UNSEEN {
            fg
        } else if surface != bg {
            0xe0dce8
        } else if luminance(bg) <= 0.179 {
            0xffffff
        } else {
            0
        }
    }

    /// The same on a sweep of colours, of which `a` and `b` are the ends
    /// as painted, with the surface the text needs behind it if no one
    /// colour can be read on both.
    pub(crate) fn ink_between(&self, a: u32, b: u32) -> (u32, Option<u32>) {
        let fg = match self.bg {
            Some(bg) => self.seen(bg, a),
            None => self.fg.unwrap_or(0xe0dce8),
        };
        legible_between(fg, a, b, self.wanted())
    }

    /// A picture whose size is known before it has been decoded.
    pub(crate) fn reserve(&self) -> bool {
        let (w, h) = self.declared();
        !self.is_backdrop && w > 0. && h > 0. && (w > 1. || h > 1.)
    }

    /// Width and height an image declares without its pixels.
    pub(crate) fn declared(&self) -> (f32, f32) {
        let w = self.width.px().max(0.);
        let h = self.height.px().max(0.);
        match (w > 0., h > 0.) {
            (true, true) => (w, h),
            (true, false) if self.attr_w > 0. && self.attr_h > 0. => (w, w * self.attr_h / self.attr_w),
            (false, true) if self.attr_w > 0. && self.attr_h > 0. => (h * self.attr_w / self.attr_h, h),
            (false, false) => (self.attr_w, self.attr_h),
            _ => (w, h),
        }
    }

    pub(crate) fn border(&self) -> [f32; 4] {
        std::array::from_fn(|i| if self.lines[i] { self.widths[i] } else { 0. })
    }

    fn monospace(&mut self) {
        let mut family = [0; 64];
        family[..9].copy_from_slice(b"monospace");
        self.family = Some(family);
    }

    pub(crate) fn family(&self) -> &str {
        self.family
            .as_ref()
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or("")
            .trim_end_matches('\0')
    }

    /// A box hidden by clipping still takes its place in the flow: the
    /// margins on either side of it do not meet.
    pub(crate) fn barrier(&self) -> bool {
        self.hidden && self.clipped && self.display != Display::None
    }

    /// Clipped overflow keeps child margins inside the box.
    pub(crate) fn contains_margins(&self) -> bool {
        self.clipped
    }

    pub(crate) fn bold(&self) -> bool {
        self.weight >= 600
    }

    fn px(&self, value: &str) -> Option<f32> {
        match unit(value)? {
            Unit::Px(n) => Some(n),
            Unit::Em(n) => Some(n * self.size),
            Unit::Pct(_) => None,
        }
    }

    fn len(&self, value: &str) -> Len {
        match unit(value) {
            Some(Unit::Pct(n)) => Len::Pct(n),
            Some(Unit::Px(n)) => Len::Px(n),
            Some(Unit::Em(n)) => Len::Px(n * self.size),
            None => Len::Auto,
        }
    }

    fn edge(&mut self, side: usize, value: &str) {
        let mut parts = value.split_ascii_whitespace();
        let width = parts.next().and_then(|w| w.parse::<f32>().ok()).unwrap_or(0.);
        self.lines[side] = width > 0.;
        if width > 0. {
            self.widths[side] = width;
            self.stroke[side] = parts.next().and_then(color);
        }
    }

    fn four(value: &str) -> [&str; 4] {
        let mut parts = value.split_ascii_whitespace();
        let top = parts.next().unwrap_or("0");
        let right = parts.next().unwrap_or(top);
        let bottom = parts.next().unwrap_or(top);
        let left = parts.next().unwrap_or(right);
        [top, right, bottom, left]
    }

    fn set(&mut self, key: &str, value: &str, name: &str, dirs: &mut Dirs) {
        let key = key.trim().to_ascii_lowercase();
        let key = key.as_str();
        let value = value.trim();
        match key {
            "text-align" | "align" => {
                let v = value.to_ascii_lowercase();
                let attribute = key == "align";
                if attribute && name == "table" {
                    match v.as_str() {
                        "center" => self.centered = true,
                        "left" => self.float = 1,
                        "right" => self.float = 2,
                        _ => {}
                    }
                    return;
                }
                if attribute && name == "img" {
                    match v.as_str() {
                        "left" => self.float = 1,
                        "right" => self.float = 2,
                        _ => {}
                    }
                    return;
                }
                self.align = match v.as_str() {
                    "center" => 1,
                    "right" => 2,
                    "left" => 3,
                    "end" => {
                        if self.rtl {
                            3
                        } else {
                            2
                        }
                    }
                    _ => 0,
                };
                // Paragraphs and headings map the attribute to plain text
                // alignment. Containers also align the blocks inside them.
                let container = attribute && !matches!(name, "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6");
                self.attributed = container;
                self.legacy = match (container, self.align) {
                    (true, 1) => 1,
                    (true, 2) => 2,
                    _ => 0,
                };
            }
            "dir" => {
                if let Some(d) = crate::bidi::parse_html_dir(value) {
                    dirs.explicit = true;
                    self.rtl = d == "rtl";
                    self.dir = Some(match d {
                        "rtl" => HtmlDir::Rtl,
                        "ltr" => HtmlDir::Ltr,
                        _ => {
                            dirs.auto.push(None);
                            HtmlDir::Auto(dirs.auto.len() - 1)
                        }
                    });
                }
            }
            "direction" => {
                if let Some(d) = crate::bidi::parse_css_direction_value(value) {
                    dirs.explicit = true;
                    self.rtl = d == "rtl";
                    self.dir = Some(if self.rtl { HtmlDir::Rtl } else { HtmlDir::Ltr });
                }
            }
            "color" | "text" => {
                if let Some(rgb) = color(value) {
                    self.fg = Some(rgb);
                    self.colored = true;
                }
            }
            "background-color" | "bgcolor" | "background" => {
                if value == "none" {
                    self.own_bg = None;
                    self.gradient = None;
                } else if let Some(rgb) = color(value) {
                    self.own_bg = Some(rgb);
                }
            }
            "cellpadding" => self.cell_pad = self.px(value).unwrap_or(1.),
            "cellspacing" | "border-spacing" => self.spacing = self.px(value).unwrap_or(0.),
            "border-collapse" => {
                if value == "collapse" {
                    self.spacing = 0.
                }
            }
            "margin" => {
                self.margin = Self::four(value).map(|v| if v == "auto" { Len::Auto } else { Len::Px(self.px(v).unwrap_or(0.)) })
            }
            "padding" => self.padding = Self::four(value).map(|v| self.px(v).unwrap_or(0.)),
            "border" => {
                for side in 0..4 {
                    self.edge(side, value)
                }
            }
            "border-width" => {
                let w = Self::four(value).map(|v| v.parse::<f32>().unwrap_or(0.));
                self.widths = w;
            }
            "border-color" => self.stroke = Self::four(value).map(color),
            "border-style" => self.lines = Self::four(value).map(|v| v != "none"),
            "border-radius" => self.radius = self.px(value).unwrap_or(0.),
            "display" => {
                self.display = match value {
                    "none" => Display::None,
                    "block" | "table" | "table-row" | "table-cell" => match name {
                        // Structural table elements keep their role unless the
                        // author turns them into plain blocks.
                        "table" if value != "block" => Display::Table,
                        "tr" if value != "block" => Display::Row,
                        "td" | "th" if value != "block" => Display::Cell,
                        _ => Display::Block,
                    },
                    "inline-block" => Display::InlineBlock,
                    "inline" => match name {
                        "table" => Display::InlineBlock,
                        "tr" => Display::Row,
                        "td" | "th" => Display::Cell,
                        _ => Display::Inline,
                    },
                    _ => self.display,
                }
            }
            "visibility" => self.hidden = value == "hidden",
            "opacity" => self.hidden |= value == "0",
            "overflow" | "overflow-x" | "overflow-y" => self.clipped = value == "hidden",
            "max-height" => self.collapsed = self.px(value) == Some(0.),
            "float" => {
                self.float = match value {
                    "left" => 1,
                    "right" => 2,
                    _ => 0,
                }
            }
            "box-sizing" => self.border_box = value == "border-box",
            "table-layout" => self.fixed = value == "fixed",
            "white-space" => {
                self.nowrap = matches!(value, "nowrap" | "pre");
                self.pre = matches!(value, "pre" | "pre-wrap");
            }
            "word-break" => self.break_all = value == "break-all",
            "text-transform" => self.upper = value == "uppercase",
            "font-style" => self.italic = value == "italic",
            "line-height" => {
                self.leading = if value == "normal" {
                    Leading::Normal
                } else {
                    match unit(value) {
                        Some(Unit::Pct(n)) => Leading::Factor(n / 100.),
                        Some(Unit::Px(n)) => Leading::Px(n),
                        Some(Unit::Em(n)) => Leading::Factor(n),
                        None => self.leading,
                    }
                }
            }
            "letter-spacing" => self.tracking = self.px(value).unwrap_or(0.),
            "font-family" | "face" if value.len() <= 64 => {
                let mut family = [0; 64];
                family[..value.len()].copy_from_slice(value.as_bytes());
                self.family = Some(family);
            }
            "font-weight" => {
                self.weight = match value {
                    "bold" | "bolder" => 700,
                    "normal" | "lighter" => 400,
                    _ => value.parse().unwrap_or(400),
                }
            }
            "background-size" => {
                self.fit = match value {
                    "cover" => 1,
                    "contain" => 2,
                    "fill" => 3,
                    _ => 0,
                }
            }
            "background-position" => {
                let (mut spot, mut nudge) = ([0f32; 2], [0f32; 2]);
                match value {
                    // As copies stored before both ways were kept say it.
                    "center" => spot = [0.5, 0.5],
                    "top" => spot = [0.5, 0.],
                    "start" => {}
                    _ => {
                        for (way, part) in value.split_ascii_whitespace().take(2).enumerate() {
                            let number = |text: &str| text.parse::<f32>().ok().filter(|n| n.is_finite());
                            if let Some(share) = part.strip_suffix('%').and_then(number) {
                                spot[way] = (share / 100.).clamp(0., 1.);
                            } else if let Some(pixels) = part.strip_suffix("px").and_then(number) {
                                nudge[way] = pixels.clamp(-4096., 4096.);
                            }
                        }
                    }
                }
                self.spot = spot;
                self.nudge = nudge;
                let moved = nudge[0] != 0. || nudge[1] != 0.;
                self.place = if moved || spot[0] != 0.5 {
                    0
                } else if spot[1] == 0.5 {
                    1
                } else if spot[1] == 0. {
                    2
                } else {
                    0
                };
            }
            "gradient" => {
                let mut parts = value.split_ascii_whitespace();
                let side = parts.next().and_then(|s| s.parse::<u8>().ok()).filter(|s| *s < 4);
                if let (Some(side), Some(from), Some(to)) = (side, parts.next().and_then(color), parts.next().and_then(color)) {
                    self.gradient = Some((side, from, to));
                }
            }
            "mso-hide" => self.mso = value == "all",
            "background-repeat" => {
                self.repeat = match value {
                    "repeat-x" => 1,
                    "repeat-y" => 2,
                    "no-repeat" => 3,
                    _ => 0,
                }
            }
            "text-decoration" | "text-decoration-line" => {
                self.undecorated = value == "none";
                self.underline = value == "underline";
            }
            "valign" | "vertical-align" => {
                self.valign = match value {
                    "top" => 1,
                    "bottom" => 2,
                    "middle" => 3,
                    "baseline" => 4,
                    _ => 0,
                }
            }
            "width" => self.width = self.len(value),
            "height" => self.height = self.len(value),
            "min-width" => self.min_width = self.len(value),
            "max-width" => self.max_width = self.len(value),
            "min-height" => self.min_height = self.px(value).unwrap_or(0.),
            "colspan" => self.colspan = value.parse().unwrap_or(1).clamp(1, 64),
            "rowspan" => self.rowspan = value.parse().unwrap_or(1).clamp(1, 64),
            _ => {
                for (side, label) in SIDES.iter().enumerate() {
                    let Some(rest) = key.strip_suffix(label).or_else(|| {
                        key.strip_prefix("border-")
                            .and_then(|k| k.strip_prefix(label))
                            .map(|_| "border-part")
                    }) else {
                        continue;
                    };
                    match rest {
                        "margin-" => {
                            self.margin[side] =
                                if value == "auto" { Len::Auto } else { Len::Px(self.px(value).unwrap_or(0.)) }
                        }
                        "padding-" => self.padding[side] = self.px(value).unwrap_or(0.),
                        "border-" => self.edge(side, value),
                        "border-part" => {
                            if key.ends_with("-width") {
                                self.widths[side] = value.parse().unwrap_or(0.)
                            } else if key.ends_with("-color") {
                                self.stroke[side] = color(value)
                            } else if key.ends_with("-style") {
                                self.lines[side] = value != "none"
                            }
                        }
                        _ => {}
                    }
                }
            }
        }
    }

    fn child(mut self, tag: &html5ever::tokenizer::Tag, dirs: &mut Dirs) -> Self {
        let name = &*tag.name;
        let mut parent = self;
        // In a document without a doctype a table starts its text over:
        // weight, slant, size, line height, white space and alignment are
        // not handed down into it. The colour and the face are.
        if name == "table" && dirs.quirks {
            parent.weight = 0;
            parent.italic = false;
            parent.size = DEFAULT_SIZE;
            parent.sized = false;
            parent.leading = Leading::Normal;
            parent.nowrap = false;
            parent.pre = false;
            parent.align = 0;
            parent.legacy = 0;
            parent.attributed = false;
        }
        self = Self {
            // Inherited.
            fg: parent.fg,
            bg: parent.bg,
            over_image: parent.over_image,
            size: parent.size,
            family: parent.family,
            weight: parent.weight,
            italic: parent.italic,
            undecorated: parent.undecorated,
            underline: parent.underline,
            leading: parent.leading,
            tracking: parent.tracking,
            align: parent.align,
            legacy: parent.legacy,
            attributed: parent.attributed,
            upper: parent.upper,
            nowrap: parent.nowrap,
            pre: parent.pre,
            break_all: parent.break_all,
            dir: parent.dir,
            rtl: parent.rtl,
            row_dir: parent.row_dir,
            row_rtl: parent.row_rtl,
            button: parent.button,
            link_fg: parent.link_fg,
            sized: parent.sized,
            hidden: parent.hidden,
            drawn_out: parent.drawn_out,
            cell_pad: parent.cell_pad,
            ..Self::default()
        };
        // Font size first: `em` margins and lengths are relative to it.
        self.size = parent.size
            * match name {
                "h1" => 2.,
                "h2" => 1.5,
                "h3" => 1.17,
                "h5" => 0.83,
                "h6" => 0.67,
                "small" | "sub" | "sup" => 0.83,
                // A browser's fixed-pitch default is 13 px beside 16 px text.
                // It gives way as soon as an author sets a size in a length.
                "pre" if !parent.pre && !parent.sized => 0.8125,
                _ => 1.,
            };
        dirs.explicit = false;
        // A relative length needs the element's own font size first.
        // A size in `em` or percent is taken from what the element would
        // have had: for `<pre>` that is its smaller default. Only a length
        // makes the size a set one. A relative size leaves that as it was
        // above, as in the browser.
        let relative_to = if name == "pre" { self.size } else { parent.size };
        let font = |style: &mut Self, value: &str| {
            let length = value.starts_with(|c: char| c.is_ascii_digit() || c == '.');
            match unit(value) {
                Some(Unit::Px(n)) => {
                    style.size = n;
                    style.sized |= length;
                }
                Some(Unit::Em(n)) => style.size = relative_to * n,
                Some(Unit::Pct(n)) => style.size = relative_to * n / 100.,
                _ => {}
            }
        };
        if name == "font" {
            if let Some(a) = tag.attrs.iter().find(|a| &*a.name.local == "size") {
                font(&mut self, &a.value)
            }
        }
        css::cascade(tag, |k, v| {
            if k.trim() == "font-size" {
                font(&mut self, v.trim())
            }
        });
        // Relative sizes multiply through nesting. A size of nothing hides
        // text, as authors intend; anything else stays in a sane range.
        self.size = if self.size < 0.5 { 0. } else { self.size.clamp(MIN_SIZE, MAX_SIZE) };
        let size = self.size;
        let em = |n: f32| Len::Px(n * size);
        self.display = match name {
            "div" | "p" | "h1" | "h2" | "h3" | "h4" | "h5" | "h6" | "blockquote" | "center" | "ul" | "ol" | "li"
            | "dl" | "dt" | "dd" | "hr" | "pre" => Display::Block,
            "table" => Display::Table,
            "tr" => Display::Row,
            "td" | "th" => Display::Cell,
            _ => Display::Inline,
        };
        match name {
            "p" | "dl" => self.margin = [em(1.), Len::Px(0.), em(1.), Len::Px(0.)],
            "ul" | "ol" => {
                self.margin = [em(1.), Len::Px(0.), em(1.), Len::Px(0.)];
                self.padding[if self.rtl { 1 } else { 3 }] = 40.;
            }
            "dd" => self.margin[3] = Len::Px(40.),
            "blockquote" => self.margin = [em(1.), Len::Px(40.), em(1.), Len::Px(40.)],
            "center" => {
                self.align = 1;
                self.legacy = 1;
                self.attributed = true;
            }
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let (_, gap) = match name {
                    "h1" => (2., 0.67),
                    "h2" => (1.5, 0.83),
                    "h3" => (1.17, 1.),
                    "h4" => (1., 1.33),
                    "h5" => (0.83, 1.67),
                    _ => (0.67, 2.33),
                };
                self.weight = 700;
                let m = Len::Px(self.size * gap);
                self.margin = [m, Len::Px(0.), m, Len::Px(0.)];
            }
            "table" => {
                self.spacing = 2.;
                self.cell_pad = 1.;
                // Alignment from an `align` attribute or `<center>` stops at
                // a table. Alignment from CSS passes through it.
                if self.attributed {
                    self.align = 0;
                    self.legacy = 0;
                    self.attributed = false;
                }
            }
            "td" | "th" => {
                self.padding = [self.cell_pad; 4];
                if name == "th" {
                    self.weight = 700;
                    self.align = 1;
                }
            }
            "hr" => {
                self.margin = [Len::Px(8.), Len::Auto, Len::Px(8.), Len::Auto];
                self.widths = [1.; 4];
                self.lines = [true; 4];
                self.stroke = [Some(0x808080); 4];
            }
            // An anchor that is a link starts over. One that only names a
            // place in the page is no link and ends nothing of the link
            // it stands in.
            "a" if tag.attrs.iter().any(|a| &*a.name.local == "href") => self.button = false,
            "pre" => {
                self.pre = true;
                self.nowrap = true;
                self.margin = [em(1.), Len::Px(0.), em(1.), Len::Px(0.)];
                self.monospace();
            }
            _ => {}
        }
        for attr in &tag.attrs {
            let key = &*attr.name.local;
            match key {
                // Browsers size only tables, their cells and pictures from these.
                "width" | "height" if !matches!(name, "table" | "tr" | "td" | "th" | "img" | "hr") => {}
                "width" | "height" => {
                    self.authored = true;
                    let len = self.len(&attr.value);
                    if key == "width" {
                        self.width = len;
                        self.attr_w = len.px();
                    } else {
                        self.height = len;
                        self.attr_h = len.px();
                    }
                }
                "style" | "class" | "data-reader" | "background" | "size" => self.authored = true,
                "src" | "href" | "alt" | "target" | "rel" | "title" | "start" => {}
                _ => {
                    self.authored |= key != "dir";
                    self.set(key, &attr.value, name, dirs)
                }
            }
        }
        css::cascade(tag, |k, v| {
            if k.trim() != "font-size" {
                self.set(k, v, name, dirs)
            }
        });
        // A clipped box with no room is the usual way to hide a preheader.
        if self.display == Display::None
            || self.clipped
                && (self.collapsed
                    || self.width == Len::Px(0.)
                    || self.height == Len::Px(0.)
                    || self.max_width == Len::Px(0.))
        {
            self.hidden = true;
        }
        if name == "bdi" && !dirs.explicit {
            dirs.auto.push(None);
            self.dir = Some(HtmlDir::Auto(dirs.auto.len() - 1));
        }
        if matches!(name, "table" | "tr") {
            self.row_dir = self.dir;
            self.row_rtl = matches!(self.dir, Some(HtmlDir::Rtl));
        }
        if let Some(rgb) = self.own_bg {
            self.bg = Some(rgb);
            self.over_image = false;
        }
        // The other way to hide a preheader: text too small to read, in
        // the colour of what it is on. Either sign alone hides nothing, as
        // neither does in a browser, unless the author also hides the box
        // from Word, which says what was meant. Only a loose box of text
        // is taken away so: a cell or a box of a set height holds a place
        // in the page whatever is written in it.
        if matches!(name, "div" | "span" | "p" | "font") && self.height == Len::Auto && self.min_height == 0. {
            let tiny = self.size <= TINY || matches!(self.leading, Leading::Px(n) if n <= 1.);
            let surface = self.bg.unwrap_or(LIGHT_PAPER);
            let unseen = !self.over_image && self.fg.is_some_and(|fg| contrast(fg, surface) < SAME);
            if tiny && unseen || self.mso && (tiny || unseen) {
                self.hidden = true;
            }
        }
        if matches!(name, "a" | "span")
            && self.display == Display::Inline
            && (self.padding.iter().any(|p| *p > 0.) || self.border().iter().any(|b| *b > 0.))
            && (self.own_bg.is_some() || self.border().iter().any(|b| *b > 0.))
        {
            self.display = Display::InlineBlock;
        }
        if name == "a" && self.display != Display::Inline {
            self.button = true;
        }
        if name == "img" && self.display != Display::Block {
            self.display = Display::Inline;
        }
        self.drawn_out |= self.pulled();
        // A margin below nothing moves the box it is on and all that is
        // laid out after it, by however little: two of them, or seven, add
        // up. From the first one on, whatever paints may lie over what
        // came before, and the layout says whether it does.
        dirs.pulling |= self.margin.iter().any(|m| matches!(m, Len::Px(n) if *n < 0.));
        self.shifted = dirs.pulling;
        self
    }
}

/// Text no larger than this is not there to be read.
const TINY: f32 = 2.;
/// Text this close to the colour of what it is on cannot be told from it.
const SAME: f64 = 1.08;

#[derive(Default)]
struct Dirs {
    auto: Vec<Option<bool>>,
    explicit: bool,
    /// The document has no doctype a browser would lay out by the standard.
    quirks: bool,
    /// A margin below nothing has been met: see [`Style::shifted`].
    pulling: bool,
}

pub(crate) enum Node {
    Leaf(usize),
    /// Collapsible white space between two inline boxes.
    Space(Style),
    /// Forced line breaks with no text of their own.
    Break(Style, usize),
    Box(Box<Element>),
}

pub(crate) struct Element {
    pub(crate) style: Style,
    pub(crate) children: Vec<Node>,
    pub(crate) link: String,
    /// The link it is, counted from one as the links open. None: 0.
    pub(crate) anchor: usize,
    pub(crate) marker: String,
    pub(crate) id: usize,
}

pub(crate) struct Leaf {
    pub(crate) style: Style,
    pub(crate) text: String,
    pub(crate) is_markdown: bool,
    pub(crate) label: String,
    pub(crate) link: String,
    pub(crate) src: String,
    pub(crate) rtl: bool,
    /// Which `<a>` of the message a picture is in, counted from one. Zero:
    /// none. Two anchors may lead to one address and are still two.
    pub(crate) anchor: usize,
    /// That anchor has words of its own beside the picture.
    pub(crate) worded: bool,
    /// The links that have words in this run, each as the parser counted
    /// it, from one, in the order their words are written. A link whose
    /// words are in two runs is in both.
    pub(crate) spans: Vec<usize>,
}

impl Leaf {
    /// A standalone button or undecorated link has a native click target.
    /// Its address never reaches the Markdown parser.
    pub(crate) fn native(&self) -> bool {
        !self.link.is_empty() && (self.style.button || self.style.undecorated)
    }

    /// The whole run is bold through markup rather than through its style.
    fn strong(&self) -> bool {
        self.text.strip_prefix("**").and_then(|t| t.strip_suffix("**")) == Some(self.label.as_str())
    }

    /// Painted as one plain run rather than as rich text. Only a plain run
    /// can follow an authored line height exactly.
    pub(crate) fn plain(&self) -> bool {
        let unformatted = self.text == self.label || self.strong();
        self.native() || self.breaks() || self.style.break_all && self.text == self.label || !self.is_markdown || self.style.leading != Leading::Normal && unformatted
    }

    /// A link that may break anywhere. Only a plain run breaks where the
    /// layout broke it.
    pub(crate) fn breaks(&self) -> bool {
        !self.link.is_empty() && self.style.break_all
    }

    /// Weight of a plain run.
    pub(crate) fn weight(&self) -> i32 {
        if self.strong() || self.native() && self.style.bold() {
            self.style.weight.max(700)
        } else {
            self.style.weight
        }
    }
}

pub(crate) struct Tree {
    pub(crate) root: Element,
    /// What each link of the page says, in the order they open.
    pub(crate) anchors: Vec<Anchor>,
    /// The pane widths the message has rules for, widest first: in a pane
    /// no wider than one of them the message is another page.
    pub(crate) breaks: Vec<f32>,
}

/// A link as the page shows it: where it leads and what it says there.
/// This is what the reader sees, and so what is checked against the
/// address before the reader is told the link is what it says.
#[derive(Default, Clone, Debug)]
pub(crate) struct Anchor {
    /// The address as written, and as the page opens it.
    pub(crate) href: String,
    pub(crate) link: String,
    /// The words shown in it, with runs of space as one. Hidden text is
    /// not in them. Boxes and pictures part the words.
    pub(crate) words: String,
    /// The same without text too small or too faint to read, which is as
    /// good as hidden.
    pub(crate) legible: String,
    /// The same parted wherever the look of the text changes and the look
    /// on one side could make it vanish: over a picture, faint on a known
    /// surface, tiny or far smaller than its neighbour, its letters drawn
    /// over each other, or in a font of signs. What is left is then read
    /// as it stands, so each such stretch is also read alone. A change
    /// between two looks that are both plain to read parts nothing.
    pub(crate) parts: String,
    /// The look of the last text added, and whether it could make it vanish.
    look: Option<((Option<u32>, Option<u32>, u32, u32, bool, bool), bool)>,
    /// Something pulled out of its place by a negative margin may lie over
    /// its words: any end of a name in it may be what is left to read.
    pub(crate) overlapped: bool,
    /// The parser marked it so, whatever the layout then said of it at
    /// the widths it tried: the pane looks again at the width it has.
    pub(crate) pulled: bool,
    /// What each picture in it says, which stands for a blocked picture.
    pub(crate) said: Vec<String>,
}

/// Text under this size is not read: it can only be there to be scanned.
const LEGIBLE: f32 = 6.;
/// Nor is text this faint on the author's own surface. Fainter than
/// `UNSEEN` it is painted in black or white instead, and is read.
const FAINT: f64 = 1.6;
const UNSEEN: f64 = 1.35;

impl Style {
    /// Text of this style can be read where it is painted.
    fn legible(&self) -> bool {
        if self.size < LEGIBLE {
            return false;
        }
        match self.bg {
            Some(bg) => {
                let seen = contrast(self.fg.unwrap_or(0), bg);
                !(UNSEEN..FAINT).contains(&seen)
            }
            None => true,
        }
    }
}

/// A stretch under this share of the size of the one beside it is lost.
const DWARFED: f32 = 0.6;
/// Text under this size beside larger text is passed over.
const SMALL: f32 = 9.;
/// A margin pulls a box this far out of its place before the box counts
/// as pulled, and whatever it paints as lying over what is near it. A
/// smaller pull, and the pull of a box on those after it, counts too, by
/// what the layout then finds lying over a link: see [`Style::shifted`].
const PULL: f32 = -3.;
/// A line under this share of the size of its letters does not hold them.
const CRAMPED: f32 = 0.8;
impl Style {
    /// Fonts of signs: their letters are not drawn as letters. Only the
    /// font asked for first counts: `Segoe UI Symbol` at the end of a list
    /// of ordinary fonts draws letters as letters.
    fn symbols(&self) -> bool {
        let first = self.family().split(',').next().unwrap_or("").trim().trim_matches(|c| c == '"' || c == '\'').trim().to_ascii_lowercase();
        matches!(first.as_str(), "symbol" | "marlett" | "webdings" | "mt extra" | "ms reference specialty")
            || first.starts_with("wingdings")
            || first.starts_with("bookshelf symbol")
            || first.contains("dingbats")
    }

    /// The look of this text could make it vanish, or be passed over,
    /// where it is painted: over a picture, faint on a known surface,
    /// tiny, its letters drawn over each other, or drawn as signs.
    fn vanishing(&self) -> bool {
        self.over_image
            || self.size < SMALL
            || self.tracking < 0.
            || self.symbols()
            || self.bg.is_some_and(|bg| contrast(self.fg.unwrap_or(0), bg) < FAINT)
    }

    /// The lines of this text are set closer than its letters are high:
    /// the letters are drawn out of their line, over the line before.
    pub(crate) fn cramped(&self) -> bool {
        match self.leading {
            Leading::Px(p) => p < self.size * CRAMPED,
            Leading::Factor(f) => f < CRAMPED,
            Leading::Normal => false,
        }
    }

    /// A margin pulls this box over what is beside it.
    fn pulled(&self) -> bool {
        self.margin.iter().any(|m| matches!(m, Len::Px(n) if *n < PULL))
    }

    /// The box paints something of its own that can hide what it lies
    /// over: a colour or a picture behind it, or a border. A spacer with nothing
    /// painted hides nothing, wherever a margin pulls it.
    pub(crate) fn paints(&self) -> bool {
        self.own_bg.is_some() || self.backdrop > 0 || self.border().iter().any(|b| *b > 0.)
    }
}

/// Add shown text to the words of a link the way the page sets it: any
/// run of space is one space, and marks that take no room are not there.
fn say(words: &mut String, text: &str) {
    for c in text.chars() {
        if c.is_whitespace() {
            if !words.is_empty() && !words.ends_with(' ') {
                words.push(' ');
            }
        } else if !matches!(c, '\u{ad}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2069}' | '\u{feff}') {
            words.push(c);
        }
    }
}

struct Open {
    name: String,
    open: String,
    style: Style,
    boxed: bool,
    start: usize,
    link: String,
    /// The link this element opened, counted from one. None: 0.
    anchor: usize,
    marker: String,
    skipped: bool,
    wrap_link: bool,
    id: usize,
}

// Close and reopen inline markup at box boundaries so an image inside
// a link cannot orphan the following text.
#[derive(Default)]
struct Flow {
    run: Option<Style>,
    active_link: String,
    /// The `<a>` that is open, counted from one, and those that hold words.
    anchor: usize,
    anchors: usize,
    worded: std::collections::HashSet<usize>,
    said: Vec<Anchor>,
    link: String,
    /// The link the whole run is in, as `link` says where it leads.
    run_anchor: usize,
    /// The links that have words in the run, in the order written.
    spans: Vec<usize>,
    /// How many of the links, from the first, are already known as ones
    /// that something pulled out of its place may lie over.
    under: usize,
    link_fg: Option<u32>,
    /// The run is preformatted: `raw` holds it as written.
    verbatim: bool,
    raw: String,
    stack: Vec<Open>,
    dirs: Dirs,
    html: String,
    leaves: Vec<Leaf>,
    nodes: Vec<Node>,
    lists: Vec<Option<i64>>,
    breaks: usize,
    /// The run holds visible text, and this many line breaks follow it.
    inked: bool,
    trail: usize,
    blank: bool,
    space: bool,
    lead: bool,
    bytes: usize,
    lines: usize,
    images: usize,
    boxes: usize,
    spacers: usize,
    body: Style,
    /// When asked for, the markup of what is shown, without its styles.
    shown: Option<String>,
}

/// Empty lines in a row. Nobody writes more; a flood of them is a
/// mistake or an attack and would only make an endless page.
const MAX_BREAKS: usize = 24;

/// Preformatted text as written: its line breaks and its spaces, with tabs
/// taken to the next multiple of eight columns.
fn preformatted(raw: &str) -> String {
    let raw = crate::bidi::strip_bidi_controls(raw).replace("\r\n", "\n").replace('\r', "\n");
    // The line break after `<pre>` is markup, as are those before `</pre>`.
    let raw = raw.strip_prefix('\n').unwrap_or(&raw).trim_end_matches('\n');
    let mut out = String::with_capacity(raw.len().min(1 << 16));
    let mut blank = 0;
    for (n, line) in raw.split('\n').enumerate() {
        // A flood of empty lines is not kept: it would be a page of nothing.
        // A line of nothing but spaces is as empty as one with nothing on it.
        let empty = line.chars().all(|c| c.is_whitespace() || c.is_control());
        blank = if empty { blank + 1 } else { 0 };
        if blank >= MAX_BREAKS {
            continue;
        }
        if n > 0 {
            out.push('\n');
        }
        if empty {
            continue;
        }
        let mut column = 0;
        for c in line.chars() {
            match c {
                '\t' => {
                    let n = 8 - column % 8;
                    out.extend(std::iter::repeat_n(' ', n));
                    column += n;
                }
                c if c.is_control() => {}
                _ => {
                    out.push(c);
                    column += 1;
                }
            }
        }
    }
    out
}

/// A character that is seen: not space, not a control, and not one of
/// the marks that take no room or only turn the way the text runs. A
/// link of nothing but these shows nothing.
pub(crate) fn shows(c: char) -> bool {
    !c.is_whitespace()
        && !c.is_control()
        && !matches!(c, '\u{ad}' | '\u{34f}' | '\u{61c}' | '\u{180e}' | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2060}'..='\u{2064}' | '\u{2066}'..='\u{206f}' | '\u{feff}')
}

const INLINE: &[&str] = &[
    "a", "b", "strong", "i", "em", "u", "s", "strike", "del", "sub", "sup", "code", "small", "bdi",
];

impl Flow {
    fn current(&self) -> Style {
        self.stack.last().map(|f| f.style).unwrap_or(self.body)
    }

    /// In a document laid out in quirks mode a table starts its text
    /// over: bold and slanted markup around it does not reach into it.
    /// This is where the innermost such table is among the open elements.
    fn cut(&self) -> Option<usize> {
        if !self.dirs.quirks {
            return None;
        }
        self.stack.iter().rposition(|open| open.name == "table" && open.boxed && !open.skipped)
    }

    /// The markup of this open element is carried into the run: it is
    /// markup at all, and no table has cut it off.
    fn carried(open: &Open, at: usize, cut: Option<usize>) -> bool {
        !open.open.is_empty()
            && !(cut.is_some_and(|table| at < table) && matches!(open.name.as_str(), "b" | "strong" | "i" | "em"))
    }

    /// Start a run with the markup that is open around it.
    fn reopen(&mut self) {
        let cut = self.cut();
        for (at, open) in self.stack.iter().enumerate() {
            if Self::carried(open, at, cut) {
                self.html.push_str(&open.open)
            }
        }
    }

    fn flush(&mut self, image: Option<(&str, Style, String)>) -> Option<()> {
        let cut = self.cut();
        for (at, open) in self.stack.iter().enumerate().rev() {
            if Self::carried(open, at, cut) {
                self.html.push_str(&format!("</{}>", open.name))
            }
        }
        self.bytes += self.html.len();
        if self.bytes > super::super::HTML_LIMIT * 2 {
            return None;
        }
        // Direction overrides can make a link or a file name read as
        // something else. None reaches the screen.
        let verbatim = std::mem::take(&mut self.verbatim);
        let raw = std::mem::take(&mut self.raw);
        let label = if verbatim {
            preformatted(&raw)
        } else {
            crate::bidi::strip_bidi_controls(&crate::rich::caption(&self.html))
        };
        let link = std::mem::take(&mut self.link);
        let run_anchor = std::mem::take(&mut self.run_anchor);
        let spans = std::mem::take(&mut self.spans);
        let link_fg = self.link_fg.take();
        let run = self.run.take();
        let current = self.current();
        if !label.trim().is_empty() {
            let mut style = run.unwrap_or(current);
            style.button = current.button;
            // The whole run is one link only if no other text preceded it.
            style.link_fg = link_fg;
            style.space_before = self.lead && !verbatim;
            style.space_after = self.space && !verbatim;
            let md = if verbatim {
                None
            } else {
                crate::rich::weighted_markdown(&self.html, style.bold())
            };
            let is_markdown = md.is_some();
            let mut text = md
                .map(|md| crate::bidi::strip_bidi_controls(&md))
                .unwrap_or_else(|| label.clone());
            let mut label = label;
            if style.upper {
                // Markup and link targets must survive: only plain runs change case.
                if !text.contains(['<', '(']) {
                    text = text.to_uppercase();
                }
                label = label.to_uppercase();
            }
            self.lines += 1 + text.matches('\n').count();
            if self.lines > crate::rich::MAX_LINES {
                return None;
            }
            let rtl = match style.dir {
                Some(HtmlDir::Rtl) => true,
                Some(HtmlDir::Ltr) => false,
                // Auto(id) is finalized once tokenization completes.
                Some(HtmlDir::Auto(_)) => false,
                None => crate::bidi::is_rtl_paragraph(&label, crate::i18n::is_rtl()),
            };
            // Breaks around the text are not part of it: they end lines.
            if self.breaks > 0 {
                self.nodes.push(Node::Break(style, self.breaks.min(MAX_BREAKS)));
            }
            style.leaf = self.leaves.len() + 1;
            self.nodes.push(Node::Leaf(style.leaf));
            self.leaves.push(Leaf {
                style,
                label,
                text,
                is_markdown,
                src: String::new(),
                rtl,
                anchor: if link.is_empty() { 0 } else { run_anchor },
                worded: false,
                spans,
                link,
            });
            if self.trail > 0 {
                self.nodes.push(Node::Break(style, self.trail));
            }
        } else if self.breaks > 0 || self.blank {
            self.nodes.push(Node::Break(run.unwrap_or(current), self.breaks.clamp(1, MAX_BREAKS)));
        } else if self.space {
            self.nodes.push(Node::Space(current));
        }
        if let Some((src, mut style, alt)) = image {
            let rtl = matches!(style.dir, Some(HtmlDir::Rtl));
            style.leaf = self.leaves.len() + 1;
            self.nodes.push(Node::Leaf(style.leaf));
            self.leaves.push(Leaf {
                style,
                label: alt,
                link: self.active_link.clone(),
                text: String::new(),
                is_markdown: false,
                src: src.to_owned(),
                rtl,
                anchor: self.anchor,
                worded: false,
                spans: Vec::new(),
            });
        }
        // Enough for a long newsletter with pictures, still bounded
        // independently of the aggregate text and image decode limits.
        if self.leaves.len() > 512 {
            return None;
        }
        self.html.clear();
        self.breaks = 0;
        self.inked = false;
        self.trail = 0;
        self.blank = false;
        self.space = false;
        self.lead = false;
        self.reopen();
        Some(())
    }

    fn line_break(&mut self) -> Option<()> {
        if self.current().hidden {
        } else if self.verbatim {
            self.raw.push('\n');
        } else if self.inked {
            // One break stays inside the text. A second one
            // leaves an empty line, which the text cannot hold.
            self.html.push_str("<br>");
            self.trail += 1;
            if self.trail == 2 {
                self.flush(None)?;
            }
        } else {
            self.breaks += 1;
        }
        Some(())
    }

    fn push(&mut self, token: Token) -> Option<()> {
        match token {
            Token::CharacterTokens(t) => {
                let mut style = self.current();
                // Text of no size shows nothing and takes no room.
                if style.hidden || style.size <= 0. {
                    return Some(());
                }
                self.keep(|| t.replace('&', "&amp;").replace('<', "&lt;"));
                // Letters in lines too close to hold them are drawn over
                // the line before, with no margin that says so: they are
                // held against the links before them as what comes after
                // a pull is.
                // The run they join may be the one in such lines: space
                // that does not break opened it with the look of its box,
                // and words in a box of their own with lines that would
                // hold them are set in the lines of the run.
                if !self.dirs.pulling && (style.cramped() || self.run.is_some_and(|run| run.cramped())) && t.chars().any(shows) {
                    self.dirs.pulling = true;
                    self.pulled_first();
                    style.shifted = true;
                }
                // Words inside an anchor are that anchor's own.
                if self.anchor > 0 && t.chars().any(shows) {
                    self.worded.insert(self.anchor);
                }
                if style.pre && style.nowrap {
                    if !self.verbatim && self.run.is_some() {
                        self.flush(None)?;
                    }
                    if self.run.is_none() {
                        self.run = Some(style);
                    }
                    if t.chars().any(shows) {
                        if !self.inked {
                            // The first words of the run say what link it
                            // is: space before them is of no link.
                            self.link = self.active_link.clone();
                            self.run_anchor = self.anchor;
                            self.inked = true;
                            // And how it looks: the run began with the
                            // look of the space, which is not the link's.
                            self.run = Some(style);
                        } else if self.link != self.active_link {
                            // Words of another link, or of none, in a run
                            // that began in a link: the run is not that link.
                            self.link.clear();
                            self.run_anchor = 0;
                        } else if self.run_anchor != self.anchor {
                            self.run_anchor = 0;
                        }
                        self.spanned();
                    }
                    self.verbatim = true;
                    self.tell(&t, &style);
                    self.raw.push_str(&t);
                    return Some(());
                }
                if self.verbatim {
                    self.flush(None)?;
                }
                if style.pre && t.contains('\n') {
                    // `pre-wrap` keeps the author's line breaks and still wraps.
                    for (n, line) in t.split('\n').enumerate() {
                        if n > 0 {
                            self.part();
                            self.line_break()?;
                        }
                        if !line.is_empty() {
                            self.push(Token::CharacterTokens(line.replace('\r', "").into()))?;
                        }
                    }
                    return Some(());
                }
                if let Some(HtmlDir::Auto(id)) = style.dir {
                    if self.dirs.auto[id].is_none() {
                        match crate::bidi::first_strong_dir(&t) {
                            crate::bidi::TextDir::Rtl => self.dirs.auto[id] = Some(true),
                            crate::bidi::TextDir::Ltr => self.dirs.auto[id] = Some(false),
                            crate::bidi::TextDir::Neutral => {}
                        }
                    }
                }
                let visible = t.chars().any(shows);
                if visible {
                    // A different size cannot share one text item. Start a new run.
                    if let Some(run) = self.run {
                        if (run.size - style.size).abs() > run.size.max(style.size) * 0.12 {
                            self.flush(None)?;
                        }
                    }
                    if self.run.is_none() {
                        self.run = Some(style);
                        self.link = self.active_link.clone();
                        self.run_anchor = self.anchor;
                        self.lead = self.space || t.starts_with(char::is_whitespace);
                    } else if self.link != self.active_link {
                        self.link.clear();
                        self.run_anchor = 0;
                    } else if self.run_anchor != self.anchor {
                        // Two links to one address, one after the other:
                        // the run leads there all through and is neither.
                        self.run_anchor = 0;
                    }
                    self.spanned();
                    // A link has a colour of its own when the link, or
                    // something inside it, set one. The same colour as the
                    // words around it is still the author's choice.
                    if !self.active_link.is_empty() && self.link_fg.is_none() {
                        let inside = self.stack.iter().rposition(|open| open.name == "a").unwrap_or(self.stack.len());
                        if self.stack[inside..].iter().any(|open| open.style.colored) {
                            self.link_fg = style.fg;
                        }
                    }
                    self.inked = true;
                    self.trail = 0;
                    self.space = t.ends_with(|c: char| c.is_whitespace() && c != '\u{a0}');
                } else if t.contains('\u{a0}') {
                    self.blank = true;
                    if self.run.is_none() {
                        self.run = Some(style);
                    }
                } else if t.chars().any(char::is_whitespace) {
                    // Marks that take no room are no space between words.
                    self.space = true;
                }
                self.tell(&t, &style);
                self.html
                    .push_str(&t.replace('&', "&amp;").replace('<', "&lt;"))
            }
            Token::TagToken(tag) => {
                let name = &*tag.name;
                if name == "img" {
                    // A picture has no end tag: one that is written is nothing.
                    if tag.kind != StartTag {
                        return Some(());
                    }
                    let image = self.styled(&tag);
                    if image.hidden {
                        return Some(());
                    }
                    // A picture paints, in whatever pulled box it stands, and where it is pulled itself.
                    self.painted(&image);
                    // What the picture says is checked whether or not it is
                    // one of the pictures the page has room for.
                    if let Some(anchor) = self.anchor.checked_sub(1).and_then(|at| self.said.get_mut(at)) {
                        if let Some(alt) = tag.attrs.iter().find(|a| &*a.name.local == "alt") {
                            let mut said = String::new();
                            say(&mut said, &alt.value);
                            if !said.is_empty() {
                                anchor.said.push(said);
                            }
                        }
                        say(&mut anchor.words, " ");
                        say(&mut anchor.legible, " ");
                        say(&mut anchor.parts, " ");
                    }
                    if let Some(src) = super::super::source(&tag).filter(|_| self.images < super::super::COUNT) {
                        self.images += 1;
                        let alt = tag
                            .attrs
                            .iter()
                            .find(|a| &*a.name.local == "alt")
                            .map(|a| crate::bidi::strip_bidi_controls(&a.value))
                            .unwrap_or_default();
                        self.flush(Some((src, image, alt)))?;
                    }
                } else if name == "br" {
                    self.part();
                    if !self.current().hidden {
                        self.keep(|| "<br>".into());
                    }
                    self.line_break()?;
                } else if name == "hr" {
                    // A rule has no end tag and no content.
                    if tag.kind != StartTag {
                        return Some(());
                    }
                    let style = self.styled(&tag);
                    if !style.hidden {
                        self.keep(|| "<hr>".into());
                        // A rule paints as any box does, wherever it is pulled.
                        if style.paints() {
                            self.painted(&style);
                        }
                        self.flush(None)?;
                        self.boxes += 1;
                        self.spacers += 1;
                        if self.boxes > 4096 || self.spacers > 1024 {
                            return None;
                        }
                        self.nodes.push(Node::Box(Box::new(Element {
                            style,
                            children: Vec::new(),
                            link: String::new(),
                            anchor: 0,
                            marker: String::new(),
                            id: self.boxes,
                        })));
                    }
                } else if tag.kind == StartTag {
                    if self.stack.len() >= 96 {
                        return None;
                    }
                    let mut style = self.styled(&tag);
                    if !style.hidden && self.images < super::super::COUNT {
                        if let Some(src) = css::background(&tag) {
                            self.images += 1;
                            style.backdrop = self.leaves.len() + 1;
                            style.over_image = true;
                            let mut leaf = Style {
                                is_backdrop: true,
                                ..style
                            };
                            leaf.leaf = self.leaves.len() + 1;
                            self.leaves.push(Leaf {
                                style: leaf,
                                label: String::new(),
                                link: String::new(),
                                text: String::new(),
                                is_markdown: false,
                                src,
                                rtl: false,
                                anchor: 0,
                                worded: false,
                                spans: Vec::new(),
                            });
                        }
                    }
                    if !style.hidden {
                        let has_href = tag.attrs.iter().any(|a| &*a.name.local == "href");
                        if !has_href {
                            if let Some(pos) = self.stack.iter().rposition(|open| open.anchor > 0) {
                                if self.stack[pos].skipped
                                    && !self.stack[pos].link.is_empty()
                                    && !self.stack[pos].wrap_link
                                {
                                    let href = self.stack[pos]
                                        .link
                                        .replace('&', "&amp;")
                                        .replace('"', "&quot;")
                                        .replace('>', "&gt;");
                                    self.keep(|| format!("<a href=\"{href}\">"));
                                    self.stack[pos].wrap_link = true;
                                }
                            }
                        }
                        self.keep(|| {
                            let mut open = format!("<{name}");
                            for attr in tag.attrs.iter().filter(|a| matches!(&*a.name.local, "href" | "start")) {
                                let value = attr.value.replace('&', "&amp;").replace('"', "&quot;").replace('>', "&gt;");
                                open.push_str(&format!(" {}=\"{value}\"", attr.name.local));
                            }
                            open + ">"
                        });
                    }
                    let boxed = style.display != Display::Inline;
                    // A box that is shown parts the words. One that is not
                    // shown is not there, and the words on its two sides meet.
                    if boxed && !style.hidden {
                        self.part();
                    }
                    if style.barrier() && !self.current().hidden {
                        self.flush(None)?;
                        self.boxes += 1;
                        self.spacers += 1;
                        if self.boxes > 4096 || self.spacers > 1024 {
                            return None;
                        }
                        self.nodes.push(Node::Box(Box::new(Element {
                            style,
                            children: Vec::new(),
                            link: String::new(),
                            anchor: 0,
                            marker: String::new(),
                            id: self.boxes,
                        })));
                    }
                    if boxed && !style.hidden {
                        self.flush(None)?;
                        self.boxes += 1;
                        if self.boxes > 4096 {
                            return None;
                        }
                    }
                    let mut marker = String::new();
                    match name {
                        "ul" => self.lists.push(None),
                        "ol" => self.lists.push(Some(
                            tag.attrs
                                .iter()
                                .find(|a| &*a.name.local == "start")
                                .and_then(|a| a.value.parse().ok())
                                .unwrap_or(1),
                        )),
                        "li" => {
                            marker = match self.lists.last_mut() {
                                Some(Some(n)) => {
                                    let current = *n;
                                    *n = current.saturating_add(1);
                                    // In a right-to-left list the full stop follows the
                                    // digits on their left. The mark gives the run that direction.
                                    format!("{}{current}.", if style.rtl { "\u{200f}" } else { "" })
                                }
                                _ => "\u{2022}".into(),
                            }
                        }
                        _ => {}
                    }
                    let mut open = String::new();
                    let mut link = String::new();
                    let mut opened = 0;
                    if let Some(a) = tag.attrs.iter().find(|a| &*a.name.local == "href") {
                        link = crate::rich::url(&a.value).unwrap_or_default();
                        self.active_link = link.clone();
                        self.anchors += 1;
                        self.anchor = self.anchors;
                        opened = self.anchor;
                        self.said.push(Anchor { href: a.value.to_string(), link: link.clone(), ..Default::default() });
                        if !boxed {
                            open = format!(
                                "<a href=\"{}\">",
                                a.value
                                    .replace('&', "&amp;")
                                    .replace('"', "&quot;")
                                    .replace('>', "&gt;")
                            );
                        }
                    } else if !boxed && INLINE.contains(&name) {
                        open = format!("<{name}>");
                    }
                    // What paints here paints for every pulled box it is in.
                    if !style.hidden && style.paints() {
                        self.painted(&style);
                    }
                    self.html.push_str(&open);
                    self.stack.push(Open {
                        name: name.into(),
                        open,
                        style,
                        boxed,
                        start: self.nodes.len(),
                        anchor: opened,
                        link,
                        marker,
                        skipped: style.hidden,
                        wrap_link: false,
                        id: self.boxes,
                    });
                    // The run that starts in a table of a quirks document
                    // starts without the bold and the slant around the
                    // table. Nothing is in the run yet but that markup.
                    if name == "table" && self.dirs.quirks && boxed && !style.hidden {
                        self.html.clear();
                        self.reopen();
                    }
                } else {
                    // An end tag closes its own element. A stray one closes nothing.
                    if !self.stack.iter().any(|open| open.name == name) {
                        return Some(());
                    }
                    while self.stack.last().is_some_and(|open| open.name != name) {
                        self.close()?;
                    }
                    self.close()?;
                }
            }
            _ => (),
        }
        Some(())
    }

    /// Adds to the markup of what is shown.
    fn keep(&mut self, markup: impl FnOnce() -> String) {
        if let Some(shown) = &mut self.shown {
            shown.push_str(&markup());
        }
    }

    /// The style of an element that opens here. The first margin below
    /// nothing of the page also moves every box it is in: the margin
    /// above a first child is its parent's, and so on outward. Those boxes
    /// are open, and what they paint is painted already: they are marked
    /// now, and so are the links before them.
    fn styled(&mut self, tag: &html5ever::tokenizer::Tag) -> Style {
        let before = self.dirs.pulling;
        let style = self.current().child(tag, &mut self.dirs);
        if self.dirs.pulling && !before {
            self.pulled_first();
        }
        style
    }

    /// The first thing of the page that moves what is laid out out of its
    /// place has been met: every box that is open may be moved by it.
    fn pulled_first(&mut self) {
        let mut paints = false;
        for open in &mut self.stack {
            open.style.shifted = true;
            paints |= !open.style.hidden && open.style.paints();
        }
        self.body.shifted = true;
        if let Some(run) = &mut self.run {
            run.shifted = true;
        }
        if paints {
            for anchor in self.said.iter_mut().skip(self.under) {
                anchor.overlapped = true;
            }
            self.under = self.said.len();
        }
    }

    /// Words of the link that is open are in the run.
    fn spanned(&mut self) {
        if self.anchor > 0 && self.spans.last() != Some(&self.anchor) {
            self.spans.push(self.anchor);
        }
    }

    /// Shown text is among the words of the link it is in.
    fn tell(&mut self, text: &str, style: &Style) {
        // Letters paint, in whatever pulled box they stand.
        if !style.hidden && text.chars().any(|c| !c.is_whitespace()) {
            self.painted(style);
        }
        if let Some(anchor) = self.anchor.checked_sub(1).and_then(|at| self.said.get_mut(at)) {
            say(&mut anchor.words, text);
            if style.legible() {
                say(&mut anchor.legible, text);
            }
            if text.chars().any(|c| !c.is_whitespace()) {
                let look = (style.fg, style.bg, style.size.to_bits(), style.tracking.to_bits(), style.over_image, style.symbols());
                let risky = style.vanishing();
                if let Some((last, was)) = anchor.look.replace((look, risky)) {
                    // A stretch far smaller than the one beside it is lost beside it.
                    let (a, b) = (f32::from_bits(last.2), style.size);
                    let dwarfed = a.min(b) < DWARFED * a.max(b);
                    // A change of look that leaves both sides plain to read
                    // parts nothing: a name in two colours is one name.
                    if last != look && (was || risky || dwarfed) {
                        say(&mut anchor.parts, " ");
                    }
                }
            }
            say(&mut anchor.parts, text);
        }
    }

    /// Something painted. If it is in a box pulled out of its place by a
    /// margin below nothing, it may lie over the words of any link that
    /// opened before it: it is painted after them. A link that opens later
    /// is painted after it, and is not under it. Whether it does lie over
    /// a link is for the layout to say, which knows where both are; here
    /// every link it could lie over is marked, and none is passed over.
    fn painted(&mut self, style: &Style) {
        if style.drawn_out || self.dirs.pulling {
            for anchor in self.said.iter_mut().skip(self.under) {
                anchor.overlapped = true;
            }
            self.under = self.said.len();
        }
    }

    /// A box or a line break parts the words of the link it is in.
    fn part(&mut self) {
        if let Some(anchor) = self.anchor.checked_sub(1).and_then(|at| self.said.get_mut(at)) {
            say(&mut anchor.words, " ");
            say(&mut anchor.legible, " ");
            say(&mut anchor.parts, " ");
        }
    }

    /// Close the innermost open element.
    fn close(&mut self) -> Option<()> {
        let top = self.stack.last()?;
        if top.boxed && !top.skipped {
            self.flush(None)?
        }
        let Open {
            name,
            open,
            mut style,
            boxed,
            start,
            link,
            anchor,
            marker,
            skipped,
            wrap_link,
            id,
        } = self.stack.pop()?;
        if !skipped {
            self.keep(|| format!("</{name}>"));
        }
        if wrap_link {
            self.keep(|| "</a>".into());
        }
        // The markup a table of a quirks document cut off is open again
        // after it. Nothing is in the run yet but markup.
        if name == "table" && self.dirs.quirks && boxed && !skipped {
            self.html.clear();
            self.reopen();
        }
        if boxed && !skipped {
            self.part();
        }
        if name == "a" {
            // An anchor that is no link, inside one that is, ends nothing:
            // what follows it is still in the link around it.
            match self.stack.iter().rev().find(|open| open.anchor > 0) {
                Some(around) => {
                    self.active_link = around.link.clone();
                    self.anchor = around.anchor;
                }
                None => {
                    self.active_link.clear();
                    self.anchor = 0;
                }
            }
        }
        if matches!(name.as_str(), "ul" | "ol") {
            self.lists.pop();
        }
        if !open.is_empty() {
            self.html.push_str(&format!("</{name}>"));
        }
        if boxed && !skipped {
            let children = self.nodes.split_off(start);
            if children.is_empty() {
                // Bound empty markup independently of real content.
                self.spacers += 1;
                if self.spacers > 1024 {
                    return Some(());
                }
                style.spacer = true;
            }
            self.nodes.push(Node::Box(Box::new(Element {
                style,
                children,
                link,
                anchor,
                marker,
                id,
            })));
        }
        Some(())
    }
}

/// Split the element rules stored ahead of the reader copy from its markup.
pub(crate) fn prelude(mut html: &str) -> (HashMap<&str, &str>, &str) {
    let mut elements = HashMap::new();
    while let Some(header) = html.strip_prefix(r#"<span data-reader=""#) {
        let Some((rule, rest)) = header.split_once(r#""></span>"#) else {
            break;
        };
        let Some((tag, value)) = rule.split_once(':') else {
            break;
        };
        elements.insert(tag, value);
        html = rest;
    }
    (elements, html)
}

fn attribute(name: &str, value: &str) -> html5ever::Attribute {
    html5ever::Attribute {
        name: html5ever::QualName::new(None, Default::default(), name.into()),
        value: value.into(),
    }
}

/// Resolve stored element rules only on matching tags. The layout worker
/// and CID collector must see the same background sources.
pub(crate) fn reader_tokens(html: &str, mut visit: impl FnMut(Token)) {
    let (elements, html) = prelude(html);
    if let Some(css) = elements.get("body") {
        visit(Token::TagToken(html5ever::tokenizer::Tag {
            kind: StartTag,
            name: "body".into(),
            self_closing: false,
            had_duplicate_attributes: false,
            attrs: vec![attribute("data-reader", css)],
        }));
    }
    tokens(html, |mut token| {
        if let Token::TagToken(tag) = &mut token {
            if tag.kind == StartTag {
                if let Some(css) = elements.get(&*tag.name) {
                    tag.attrs.push(attribute("data-reader", css));
                }
            }
        }
        visit(token);
    });
}

fn finish(nodes: &mut [Node], auto: &[Option<bool>]) {
    let resolve = |s: &mut Style| {
        if let Some(HtmlDir::Auto(id)) = s.row_dir {
            s.row_rtl = auto.get(id).copied().flatten().unwrap_or(false);
        }
        if let Some(HtmlDir::Auto(id)) = s.dir {
            s.rtl = auto.get(id).copied().flatten().unwrap_or(false);
        }
    };
    for node in nodes {
        match node {
            Node::Box(el) => {
                resolve(&mut el.style);
                finish(&mut el.children, auto);
            }
            Node::Space(s) | Node::Break(s, _) => resolve(s),
            Node::Leaf(_) => {}
        }
    }
}

impl Element {
    /// The message uses tables or authored presentation somewhere.
    pub(crate) fn styled(&self) -> bool {
        self.style.authored
            || self.style.display == Display::Table
            || self.children.iter().any(|n| matches!(n, Node::Box(el) if el.styled()))
    }
}

/// None when the message is over a budget. The caller shows rich text.
pub(crate) fn parse(html: &str) -> Option<(Tree, Vec<Leaf>)> {
    parse_at(html, f32::INFINITY)
}

/// The same for a pane of one width: the rules the message keeps for
/// narrow panes take hold in a pane no wider than they say.
pub(crate) fn parse_at(html: &str, pane: f32) -> Option<(Tree, Vec<Leaf>)> {
    read(html, pane, None).map(|(tree, leaves, _)| (tree, leaves))
}

/// The markup of what the page shows, without its styles and what they hide.
/// Mirrors `Document::read` by also evaluating up to `NARROW_KEPT` breakpoints
/// from `@media (max-width: ...)` rules so narrow-only text and links stay in
/// `shown_text()`. None when the caller shows rich text instead, which hides nothing.
pub(crate) fn shown(html: &str) -> Option<String> {
    let (tree, _, wide) = read(html, f32::INFINITY, Some(String::new()))?;
    let mut out = wide?;
    if tree.breaks.is_empty() {
        return Some(out);
    }
    let wide_plain = crate::rich::plain(&out);
    let mut text_bytes = wide_plain.len();
    let mut seen: HashSet<String> = wide_plain
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(str::to_owned)
        .collect();
    let mut previous = out.clone();
    for width in tree.breaks.iter().copied().take(super::NARROW_KEPT) {
        if text_bytes >= crate::rich::MAX_LEN {
            break;
        }
        let Some((_, _, Some(narrow))) = read(html, width, Some(String::new())) else {
            continue;
        };
        if narrow == previous || narrow.is_empty() {
            continue;
        }
        previous = narrow.clone();
        for line in crate::rich::plain(&narrow).lines().map(str::trim).filter(|line| !line.is_empty()) {
            if seen.contains(line) {
                continue;
            }
            let need = line.len().saturating_add(2);
            if text_bytes.saturating_add(need) > crate::rich::MAX_LEN {
                continue;
            }
            seen.insert(line.to_owned());
            text_bytes += need;
            out.push_str("<p>");
            out.push_str(&line.replace('&', "&amp;").replace('<', "&lt;"));
            out.push_str("</p>");
        }
    }
    Some(out)
}

fn read(html: &str, pane: f32, shown: Option<String>) -> Option<(Tree, Vec<Leaf>, Option<String>)> {
    let read = css::Pane::of(pane);
    let mut flow = Flow { shown, ..Flow::default() };
    flow.dirs.quirks = prelude(html).0.contains_key("!quirks");
    // Browsers give the body an eight pixel margin unless the author resets it.
    flow.body.display = Display::Block;
    flow.body.margin = [Len::Px(8.); 4];
    let mut ok = Some(());
    reader_tokens(html, |t| {
        if ok.is_none() {
            return;
        }
        if let Token::TagToken(tag) = &t {
            if &*tag.name == "body" {
                let mut style = Style::default().child(tag, &mut flow.dirs);
                style.display = Display::Block;
                if !tag.attrs.iter().any(|a| a.value.contains("margin")) {
                    style.margin = [Len::Px(8.); 4];
                }
                if flow.images < super::super::COUNT {
                    if let Some(src) = css::background(tag) {
                        flow.images += 1;
                        style.backdrop = flow.leaves.len() + 1;
                        style.over_image = true;
                        let mut leaf = Style { is_backdrop: true, ..style };
                        leaf.leaf = flow.leaves.len() + 1;
                        flow.leaves.push(Leaf {
                            style: leaf,
                            label: String::new(),
                            link: String::new(),
                            text: String::new(),
                            is_markdown: false,
                            src,
                            rtl: false,
                            anchor: 0,
                            worded: false,
                            spans: Vec::new(),
                        });
                    }
                }
                flow.body = style;
                return;
            }
        }
        ok = flow.push(t)
    });
    ok?;
    flow.flush(None)?;
    let auto = std::mem::take(&mut flow.dirs.auto);
    finish(&mut flow.nodes, &auto);
    // 1. Finalize once-per-element `dir="auto"` directions (neutral falls back
    //    to LTR per the HTML spec) for both row direction and block direction.
    for leaf in &mut flow.leaves {
        if let Some(HtmlDir::Auto(id)) = leaf.style.row_dir {
            leaf.style.row_rtl = auto.get(id).copied().flatten().unwrap_or(false);
        }
        if let Some(HtmlDir::Auto(id)) = leaf.style.dir {
            leaf.rtl = auto.get(id).copied().flatten().unwrap_or(false);
            leaf.style.rtl = leaf.rtl;
        }
    }
    // 2. Finalize images with no explicit `dir`: inherit an RTL row, else the
    //    preceding text, else the first following text (for header logos),
    //    else the UI language.
    let text = |l: &Leaf| l.src.is_empty() && !l.label.trim().is_empty();
    let first_text_rtl = flow.leaves.iter().find(|l| text(l)).map(|l| l.rtl);
    let mut last_text_rtl: Option<bool> = None;
    for leaf in &mut flow.leaves {
        if text(leaf) {
            last_text_rtl = Some(leaf.rtl);
        } else if !leaf.src.is_empty() && leaf.style.dir.is_none() {
            leaf.rtl = if leaf.style.row_rtl {
                true
            } else {
                last_text_rtl
                    .or(first_text_rtl)
                    .unwrap_or_else(crate::i18n::is_rtl)
            };
        }
    }
    for leaf in &mut flow.leaves {
        leaf.worded = leaf.anchor > 0 && flow.worded.contains(&leaf.anchor);
    }
    let bytes: usize = flow.leaves.iter().map(|l| l.text.len()).sum();
    if flow.leaves.is_empty() || bytes > crate::rich::MAX_LEN {
        return None;
    }
    let root = Element {
        style: flow.body,
        children: flow.nodes,
        link: String::new(),
        anchor: 0,
        marker: String::new(),
        id: 0,
    };
    let breaks = read.breaks().into_iter().map(|width| width as f32).collect();
    Some((Tree { root, anchors: flow.said, breaks }, flow.leaves, flow.shown))
}
