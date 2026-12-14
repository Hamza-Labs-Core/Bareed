//! A bounded subset of email layout. No CSS or HTML is evaluated by Slint.
use super::{tokens, Block, StartTag, Token};
use std::collections::HashMap;

fn color(value: &str) -> Option<u32> {
    match value {
        "white" => Some(0xffffff),
        "black" => Some(0),
        s => {
            let hex = s.strip_prefix('#')?;
            if !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
                return None;
            }
            match hex.len() {
                6 => u32::from_str_radix(hex, 16).ok(),
                3 => u32::from_str_radix(&hex.chars().flat_map(|c| [c, c]).collect::<String>(), 16)
                    .ok(),
                _ => None,
            }
        }
    }
}

fn number(value: &str) -> Option<i32> {
    value
        .strip_suffix("px")
        .unwrap_or(value)
        .parse::<u16>()
        .ok()
        .map(i32::from)
}

fn property(name: &str, value: &str) -> Option<String> {
    let value = value.trim().to_ascii_lowercase();
    let v = value.as_str();
    match name {
        "color" | "bgcolor" | "background" | "background-color" => {
            Some(format!("#{:06x}", color(v)?))
        }
        "align" | "text-align" if matches!(v, "left" | "right" | "center") => Some(value),
        "padding-left" => Some(format!("{}px", number(v)?.min(48))),
        "padding" => {
            let mut sizes = v.split_ascii_whitespace();
            let vertical = number(sizes.next()?)?.min(32);
            let horizontal = sizes.next().and_then(number).unwrap_or(vertical).min(40);
            Some(format!("{vertical}px {horizontal}px"))
        }
        "width" if v.ends_with('%') => Some(format!("{}%", number(v.strip_suffix('%')?)?.min(100))),
        "width" | "height" => Some(number(v)?.min(1200).to_string()),
        "font-size" => Some(format!("{}px", number(v)?.clamp(11, 32))),
        _ => None,
    }
}
fn declarations(css: &str) -> String {
    css.split(';')
        .filter_map(|rule| {
            let (key, value) = rule.split_once(':')?;
            let key = key.trim().to_ascii_lowercase();
            Some(format!("{key}:{}", property(&key, value)?))
        })
        .take(12)
        .collect::<Vec<_>>()
        .join(";")
}

// Reduce simple class rules to the same allowlist as inline styles. Never
// retain selector text, imports, URLs, arbitrary strings, or the style element.
pub(crate) fn classes(html: &str) -> HashMap<String, String> {
    const CSS_LIMIT: usize = 32 * 1024;
    let mut css = String::new();
    let mut inside = false;
    let mut remaining = CSS_LIMIT;
    tokens(html, |t| match t {
        Token::TagToken(t) if &*t.name == "style" => inside = t.kind == StartTag,
        Token::CharacterTokens(t) if inside && remaining > 0 => {
            css.push_str(&t[..t.floor_char_boundary(remaining)]);
            remaining = remaining.saturating_sub(t.len());
        }
        _ => (),
    });
    css.split_inclusive('}')
        .filter_map(|rule| {
            let (selector, body) = rule.strip_suffix('}')?.split_once('{')?;
            let class = selector.trim().strip_prefix('.')?;
            if class.is_empty()
                || class.len() > 64
                || !class
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
            {
                return None;
            }
            let supported = declarations(body);
            (!supported.is_empty()).then(|| (class.to_owned(), supported))
        })
        .take(128)
        .collect()
}

pub(crate) fn attribute(
    classes: &HashMap<String, String>,
    name: &str,
    value: &str,
) -> Option<String> {
    let attr = match name {
        "style" => declarations(value),
        "class" => value
            .split_ascii_whitespace()
            .take(8)
            .filter_map(|c| classes.get(c))
            .map(String::as_str)
            .collect::<Vec<_>>()
            .join(";"),
        _ => property(name, value)?,
    };
    (!attr.is_empty() && attr.len() <= 384).then_some(attr)
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum HtmlDir {
    Ltr,
    Rtl,
    /// `dir="auto"` referencing an index in `Flow::auto_dirs` so every fragment
    /// (text and pictures) inside the same auto element shares one resolved direction.
    Auto(usize),
}

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Style {
    pub size: i32,
    /// 0 = auto (unspecified), 1 = center, 2 = right, 3 = explicit left.
    pub align: i32,
    pub bg: Option<u32>,
    pub fg: Option<u32>,
    pub vertical: i32,
    authored_padding: bool,
    pub horizontal: i32,
    pub width: i32,
    pub height: i32,
    pub percent: i32,
    pub row: usize,
    pub cell: usize,
    pub button: bool,
    /// Inherited explicit HTML `dir` attribute or CSS `direction` (`Ltr`, `Rtl`, or `Auto(id)`).
    pub dir: Option<HtmlDir>,
    /// Enclosing `<table>`/`<tr>` direction (resolved after tokenization for `Auto`).
    pub row_dir: Option<HtmlDir>,
    /// True when the enclosing `<table>`/`<tr>` direction is RTL.
    pub row_rtl: bool,
}

impl Style {
    fn set(&mut self, key: &str, value: &str, auto_dirs: &mut Vec<Option<bool>>, explicit_dir: &mut bool) {
        match key.trim().to_ascii_lowercase().as_str() {
            "align" | "text-align" => {
                self.align = match value.trim().to_ascii_lowercase().as_str() {
                    "center" => 1,
                    "right" => 2,
                    "left" => 3,
                    _ => 0,
                }
            }
            "dir" => {
                if let Some(d) = crate::bidi::parse_html_dir(value) {
                    *explicit_dir = true;
                    self.dir = Some(match d {
                        "rtl" => HtmlDir::Rtl,
                        "ltr" => HtmlDir::Ltr,
                        _ => {
                            let id = auto_dirs.len();
                            auto_dirs.push(None);
                            HtmlDir::Auto(id)
                        }
                    });
                }
            }
            "direction" => {
                if let Some(d) = crate::bidi::parse_css_direction_value(value) {
                    *explicit_dir = true;
                    self.dir = Some(if d == "rtl" { HtmlDir::Rtl } else { HtmlDir::Ltr });
                }
            }
            "color" => self.fg = color(value),
            "background" | "background-color" | "bgcolor" => self.bg = color(value),
            "font-size" => self.size = number(value).unwrap_or(14).clamp(11, 32),
            "padding-left" => self.horizontal = number(value).unwrap_or(0).min(48),
            "padding" => {
                let mut dims = value.split_ascii_whitespace();
                self.vertical = dims.next().and_then(number).unwrap_or(0).min(32);
                self.authored_padding = self.vertical != 0;
                self.horizontal = dims
                    .next()
                    .and_then(number)
                    .unwrap_or(self.vertical)
                    .min(40);
            }
            "width" if value.ends_with('%') => {
                self.percent = number(value.trim_end_matches('%')).unwrap_or(0).min(100)
            }
            "width" => self.width = number(value).unwrap_or(0).min(1200),
            "height" => self.height = number(value).unwrap_or(0).min(1200),
            _ => (),
        }
    }

    fn child(mut self, tag: &html5ever::tokenizer::Tag, auto_dirs: &mut Vec<Option<bool>>) -> Self {
        let name = &*tag.name;
        if name == "th" {
            self.align = 1
        }
        if matches!(name, "td" | "th" | "img") {
            self.width = 0;
            self.height = 0;
            self.percent = 0;
        }
        if name == "p" {
            self.vertical = self.vertical.max(4)
        }
        if matches!(name, "h1" | "h2" | "h3") {
            self.size = match name {
                "h1" => 26,
                "h2" => 22,
                _ => 18,
            };
        }
        if name == "blockquote" {
            self.horizontal = (self.horizontal + 16).min(48)
        }
        let mut explicit_dir = false;
        for attr in &tag.attrs {
            self.set(&attr.name.local, &attr.value, auto_dirs, &mut explicit_dir);
        }
        for key in ["class", "style"] {
            if let Some(a) = tag.attrs.iter().find(|a| &*a.name.local == key) {
                for rule in a.value.split(';') {
                    if let Some((k, v)) = rule.split_once(':') {
                        self.set(k, v, auto_dirs, &mut explicit_dir)
                    }
                }
            }
        }
        if name == "bdi" && !explicit_dir {
            let id = auto_dirs.len();
            auto_dirs.push(None);
            self.dir = Some(HtmlDir::Auto(id));
        }
        if matches!(name, "table" | "tr") {
            self.row_dir = self.dir;
            self.row_rtl = matches!(self.dir, Some(HtmlDir::Rtl));
        }
        self.button = name == "a"
            && self.bg.is_some()
            && self.horizontal > 0
            && tag.attrs.iter().any(|a| {
                matches!(&*a.name.local, "class" | "style") && a.value.contains("background")
            });
        self
    }
}

fn luminance(rgb: u32) -> f64 {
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

fn ink(style: Style, paper: u32) -> slint::Color {
    let bg = luminance(style.bg.unwrap_or(paper));
    let default = if paper == 0xffffff {
        0x2c2a31
    } else {
        0xe0dce8
    };
    let fg = style.fg.unwrap_or(default);
    let l = luminance(fg);
    let rgb = if (l.max(bg) + 0.05) / (l.min(bg) + 0.05) >= 4.5 {
        fg
    } else if bg > 0.179 {
        0
    } else {
        0xffffff
    };
    slint::Color::from_argb_encoded(rgb | 0xff000000)
}

// Keep inline markup together. At block boundaries close and reopen the
// ancestors so an image inside a link cannot orphan the following text.
#[derive(Default)]
struct Flow {
    stack: Vec<(String, String, Style, bool)>,
    auto_dirs: Vec<Option<bool>>,
    html: String,
    blocks: Vec<Block>,
    bytes: usize,
    lines: usize,
    images: usize,
    row: usize,
    cell: usize,
}
impl Flow {
    fn current(&self) -> Style {
        self.stack.last().map(|f| f.2).unwrap_or_default()
    }
    fn flush(&mut self, image: Option<(&str, Style)>) -> Option<()> {
        for (name, _, _, _) in self.stack.iter().rev() {
            self.html.push_str(&format!("</{name}>"))
        }
        self.bytes += self.html.len();
        if self.bytes > super::HTML_LIMIT * 2 {
            return None;
        }
        let label = crate::rich::plain(&self.html);
        if !label.trim().is_empty() {
            let md = crate::rich::markdown(&self.html);
            let style = self.current();
            let is_markdown = md.is_some();
            let text = md.unwrap_or_else(|| label.clone());
            self.lines += 1 + text.matches('\n').count();
            if self.lines > crate::rich::MAX_LINES {
                return None;
            }
            let rtl = match style.dir {
                Some(HtmlDir::Rtl) => true,
                Some(HtmlDir::Ltr) => false,
                // Auto(id) is finalized once tokenization completes in `layout`.
                Some(HtmlDir::Auto(_)) => false,
                None => crate::bidi::is_rtl_paragraph(&label, crate::i18n::is_rtl()),
            };
            self.blocks.push(Block {
                style,
                font_px: if style.size == 0 { 14 } else { style.size },
                label,
                text,
                is_markdown,
                src: String::new(),
                pixels: None,
                failed: false,
                rtl,
            });
        }
        if let Some((src, style)) = image {
            let rtl = match style.dir {
                Some(HtmlDir::Rtl) => true,
                Some(HtmlDir::Ltr) => false,
                // Auto(id) and None images are finalized in `layout` after all
                // enclosing auto elements and text blocks have been resolved.
                Some(HtmlDir::Auto(_)) | None => false,
            };
            self.blocks.push(Block {
                src: src.to_owned(),
                style,
                rtl,
                ..Block::plain(String::new())
            });
        }
        // Enough for a 35 x 4 newsletter with pictures, still bounded
        // independently of the aggregate text and image decode limits.
        if self.blocks.len() > 256 {
            return None;
        }
        self.html.clear();
        for (_, open, _, _) in &self.stack {
            self.html.push_str(open)
        }
        Some(())
    }
    fn push(&mut self, token: Token) -> Option<()> {
        match token {
            Token::CharacterTokens(t) => {
                if let Some(HtmlDir::Auto(id)) = self.current().dir {
                    if self.auto_dirs[id].is_none() {
                        match crate::bidi::first_strong_dir(&t) {
                            crate::bidi::TextDir::Rtl => self.auto_dirs[id] = Some(true),
                            crate::bidi::TextDir::Ltr => self.auto_dirs[id] = Some(false),
                            crate::bidi::TextDir::Neutral => {}
                        }
                    }
                }
                self.html
                    .push_str(&t.replace('&', "&amp;").replace('<', "&lt;"));
            }
            Token::TagToken(tag) => {
                let name = &*tag.name;
                if name == "img" {
                    if let Some(src) = super::source(&tag).filter(|_| self.images < super::COUNT) {
                        self.images += 1;
                        let style = self.current().child(&tag, &mut self.auto_dirs);
                        self.flush(Some((src, style)))?;
                    }
                } else if matches!(name, "br" | "hr") {
                    self.html.push_str(&format!("<{name}>"))
                } else if tag.kind == StartTag {
                    if self.stack.len() >= 96 {
                        return None;
                    }
                    let mut style = self.current().child(&tag, &mut self.auto_dirs);
                    if style.size == 0 {
                        style.size = 14
                    }
                    if name == "tr" {
                        self.row += 1;
                        style.row = self.row;
                    }
                    if matches!(name, "td" | "th") {
                        self.cell += 1;
                        style.cell = self.cell;
                    }
                    let boundary = matches!(
                        name,
                        "table"
                            | "tr"
                            | "td"
                            | "th"
                            | "p"
                            | "div"
                            | "blockquote"
                            | "h1"
                            | "h2"
                            | "h3"
                            | "h4"
                            | "h5"
                            | "h6"
                    ) || style.button;
                    if boundary {
                        self.flush(None)?
                    }
                    let mut open = format!("<{name}");
                    if let Some(a) = tag.attrs.iter().find(|a| &*a.name.local == "href") {
                        open.push_str(&format!(
                            " href=\"{}\"",
                            a.value
                                .replace('&', "&amp;")
                                .replace('"', "&quot;")
                                .replace('>', "&gt;")
                        ));
                    }
                    open.push('>');
                    self.html.push_str(&open);
                    self.stack.push((name.into(), open, style, boundary));
                } else {
                    if self.stack.last()?.3 {
                        self.flush(None)?
                    }
                    self.stack.pop()?;
                    self.html.push_str(&format!("</{name}>"));
                }
            }
            _ => (),
        }
        Some(())
    }
}
pub(crate) fn structured(html: &str) -> bool {
    [
        "<table",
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
/// A width on an ordinary div, or styling on an inline span that does
/// not create a run, needs no second copy. Inspect actual emitted runs so
/// unsupported and over-budget layouts use the ordinary rich body.
pub(crate) fn uses_layout(html: &str) -> bool {
    structured(html)
        && layout(html).is_some_and(|blocks| {
            blocks.iter().any(|b| {
                let style = b.style;
                style.row != 0
                    || style.bg.is_some()
                    || style.fg.is_some()
                    || style.align != 0
                    || style.horizontal != 0
                    || style.authored_padding
                    || style.row_rtl
                    || b.font_px != 14
            })
        })
}

pub(crate) fn layout(html: &str) -> Option<Vec<Block>> {
    let mut flow = Flow::default();
    let mut ok = Some(());
    tokens(html, |t| {
        if ok.is_some() {
            ok = flow.push(t)
        }
    });
    ok?;
    flow.flush(None)?;
    // 1. Finalize once-per-element `dir="auto"` directions (neutral falls back
    //    to LTR per the HTML spec) for both row direction and block direction.
    for b in &mut flow.blocks {
        if let Some(HtmlDir::Auto(id)) = b.style.row_dir {
            b.style.row_rtl = flow.auto_dirs.get(id).copied().flatten().unwrap_or(false);
        }
        if let Some(HtmlDir::Auto(id)) = b.style.dir {
            b.rtl = flow.auto_dirs.get(id).copied().flatten().unwrap_or(false);
        }
    }
    // 2. Finalize images with no explicit `dir` (not Ltr/Rtl/Auto): inherit an
    //    RTL row, else the preceding text block, else the first subsequent text
    //    block (for header logos), else the UI language.
    let first_text_rtl = flow
        .blocks
        .iter()
        .find(|b| !b.label.trim().is_empty())
        .map(|b| b.rtl);
    let mut last_text_rtl: Option<bool> = None;
    for b in &mut flow.blocks {
        if !b.label.trim().is_empty() {
            last_text_rtl = Some(b.rtl);
        } else if !b.src.is_empty() && b.style.dir.is_none() {
            b.rtl = if b.style.row != 0 && b.style.row_rtl {
                true
            } else {
                last_text_rtl
                    .or(first_text_rtl)
                    .unwrap_or_else(crate::i18n::is_rtl)
            };
        }
    }
    let bytes: usize = flow.blocks.iter().map(|b| b.text.len()).sum();
    (!flow.blocks.is_empty() && bytes <= crate::rich::MAX_LEN).then_some(flow.blocks)
}

fn cell(b: Block, share: f32) -> crate::BodyCell {
    let style = b.style;
    let block = b.display();
    let size = block.picture.size();
    let w = size.width.max(1) as f32;
    let h = size.height.max(1) as f32;
    let mut width = w.min(900.);
    if style.width > 0 {
        width = width.min(style.width as f32)
    }
    if style.height > 0 {
        width = width.min(style.height as f32 * w / h)
    }
    crate::BodyCell {
        text: block.text,
        label: block.label,
        has_text: block.has_text,
        picture: block.picture,
        failed: block.failed,
        font_px: block.font_px,
        rtl: block.rtl,
        align: style.align,
        background: style
            .bg
            .map(|rgb| slint::Color::from_argb_encoded(rgb | 0xff000000))
            .unwrap_or_default(),
        light: ink(style, 0xffffff),
        dark: ink(style, 0x17161c),
        tinted: style.bg.is_some(),
        button: style.button,
        pad_x: style.horizontal,
        pad_y: style.vertical,
        image_width: width,
        share,
    }
}

// Only combine simple cells. Multi-paragraph or nested cells stay in
// document order at full width rather than squeezing content into columns.
pub(crate) fn rows(blocks: Vec<Block>) -> Vec<crate::BodyBlock> {
    let mut out = vec![];
    let mut previous_bg = None;
    // Discard invisible images before counting columns or assigning gaps.
    let mut blocks = blocks
        .into_iter()
        .filter(|b| !b.text.is_empty() || b.pixels.is_some() || b.failed)
        .peekable();
    while let Some(b) = blocks.next() {
        let row = b.style.row;
        let mut group = vec![b];
        while row != 0 && blocks.peek().is_some_and(|b| b.style.row == row) {
            group.push(blocks.next().unwrap());
        }
        let simple =
            group.len() <= 6 && group.windows(2).all(|p| p[0].style.cell != p[1].style.cell);
        let count = group.len();
        let specified: i32 = group.iter().map(|b| b.style.percent).sum();
        let auto = group.iter().filter(|b| b.style.percent == 0).count();
        let row_rtl = simple && group.first().is_some_and(|b| b.style.row_rtl);
        let mut cells = vec![];
        for b in group {
            let share = if !simple {
                1.
            } else if specified > 0 && specified <= 100 && (auto == 0 || specified < 100) {
                if b.style.percent > 0 {
                    b.style.percent as f32 / if auto == 0 { specified as f32 } else { 100. }
                } else {
                    (100 - specified) as f32 / (100 * auto) as f32
                }
            } else {
                1. / count as f32
            };
            let bg = b.style.bg;
            let cell_rtl = b.rtl;
            cells.push(cell(b, share));
            if !simple || cells.len() == count {
                if row_rtl {
                    cells.reverse();
                }
                out.push(crate::BodyBlock {
                    gap: if out.is_empty() || (bg.is_some() && bg == previous_bg) {
                        0
                    } else {
                        6
                    },
                    cells: crate::workspace::model(std::mem::take(&mut cells)),
                    rtl: if simple { row_rtl || cell_rtl } else { cell_rtl },
                    ..Default::default()
                });
                previous_bg = bg;
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::mime::picture_html;
    use slint::Model;

    fn fixture(name: &str) -> Vec<Block> {
        let html =
            std::fs::read_to_string(format!("docs/design/rendering/fixtures/{name}.html")).unwrap();
        let safe = picture_html(&html);
        layout(&safe).unwrap_or_else(|| panic!("{name}: {safe}"))
    }

    #[test]
    fn class_budget_counts_only_usable_rules_and_stops_at_a_utf8_boundary() {
        let resets = ".reset{margin:0}".repeat(128);
        let html = format!(
            "<style>.{{color:white}}{resets}.a{{float:left}}.b{{}}.ok{{color:black}}.ok{{display:block}}</style>"
        );
        let rules = classes(&html);
        assert_eq!(rules.len(), 1);
        assert_eq!(rules["ok"], "color:#000000");
        assert_eq!(attribute(&rules, "class", "a b"), None);

        let prefix = ".ok{color:black}";
        let fill = " ".repeat(32767 - prefix.len());
        let html = format!("<style>{prefix}{fill}\u{e9}{{}}.late{{color:white}}</style>");
        assert_eq!(classes(&html), rules);
        assert!(classes(&format!(
            "<style>{}.late{{color:white}}</style>",
            " ".repeat(40000)
        ))
        .is_empty());
    }

    #[test]
    fn invisible_images_have_no_cell_or_spacing_but_retries_survive() {
        let html = r#"<table><tr><td><img src="https://example.test/pixel"></td><td>Only</td></tr></table>
            <div style="background:#123456;padding:20px"><img src="cid:missing"></div><p>Next</p>"#;
        let visible = rows(layout(html).unwrap());
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].cells.row_count(), 1);
        assert_eq!(visible[0].cells.row_data(0).unwrap().share, 1.);
        assert_eq!(visible[1].gap, 6);
        let mut retry = layout(html).unwrap().remove(0);
        assert!(retry.src.starts_with("https:"));
        retry.failed = true;
        assert!(rows(vec![retry])[0].cells.row_data(0).unwrap().failed);
        assert_eq!(rows(fixture("11-privacy")).len(), 2);
    }

    #[test]
    fn newsletter_inherits_table_color_and_cell_alignment() {
        let blocks = fixture("01-newsletter");
        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].style.bg, Some(0xe4f4ed));
        assert_eq!(blocks[0].style.fg, Some(0x145846));
        assert_eq!(blocks[0].font_px, 24);
        assert_eq!(blocks[0].style.align, 1);
        assert_eq!(blocks[1].style.horizontal, 16);
        assert!(blocks[1].label.contains("swifts"));
        let invite = fixture("02-invite");
        assert_eq!(invite[0].style.vertical, 18);
        assert_eq!(invite[1].style.align, 1);
        assert_eq!(rows(invite)[1].gap, 0);
        let notice = fixture("12-alert");
        assert_eq!(notice[0].style.bg, Some(0xfff4dd));
        assert_eq!(notice[1].style.bg, None);
    }

    #[test]
    fn word_and_gmail_keep_paragraphs_and_quotes_without_office_markup() {
        let blocks = fixture("03-word");
        assert_eq!(blocks[0].font_px, 16);
        assert_eq!(blocks.len(), 3);
        assert!(blocks
            .iter()
            .all(|b| !b.label.contains("Office") && !b.label.contains("o:p")));
        let reply = fixture("04-reply");
        assert!(reply.iter().any(|b| b.label.contains("Central")));
        assert!(reply
            .iter()
            .any(|b| b.label.contains("maps") && b.style.horizontal >= 28));
    }

    #[test]
    fn receipt_and_timetable_keep_columns() {
        let receipt = rows(fixture("05-receipt"));
        assert_eq!(receipt.len(), 4);
        assert_eq!(receipt[1].cells.row_count(), 2);
        assert_eq!(receipt[1].cells.row_data(0).unwrap().share, 0.7);
        assert_eq!(receipt[3].cells.row_data(1).unwrap().align, 2);
        let table = rows(fixture("10-columns"));
        assert_eq!(table.len(), 2);
        assert!(table.iter().all(|row| row.cells.row_count() == 3));
    }

    #[test]
    fn button_remains_a_link_and_picture_respects_both_dimensions() {
        let button = fixture("06-button");
        assert!(button[1].style.button && button[1].text.contains("https://example.test/proof"));
        assert_eq!(button[1].style.horizontal, 20);
        let mut image = fixture("07-image").remove(0);
        assert_eq!((image.style.width, image.style.height), (120, 60));
        image.resolve(|src| {
            super::super::Cache::default().load(&serde_json::Value::Null, src, false, "")
        });
        assert_eq!(cell(image, 1.).image_width, 120.);
    }

    #[test]
    fn classes_and_dark_paper_have_contrasting_ink() {
        let banner = fixture("08-classes");
        assert_eq!(banner[0].style.bg, Some(0x452969));
        assert_eq!(banner[0].font_px, 22);
        assert_eq!(banner[1].font_px, 12);
        let dark = fixture("09-dark");
        assert_eq!(dark[0].style.bg, Some(0x132139));
        let last = dark.last().unwrap().style;
        assert_eq!(
            ink(last, 0x17161c),
            slint::Color::from_rgb_u8(255, 255, 255)
        );
        assert_eq!(ink(last, 0xffffff), slint::Color::from_rgb_u8(17, 17, 17));
    }

    #[test]
    fn css_is_data_only_and_remote_images_stay_blocked() {
        let blocks = fixture("11-privacy");
        assert_eq!(blocks[0].font_px, 20);
        assert!(blocks.iter().all(|b| !b.label.contains("marker")
            && !b.label.contains("internal")
            && !b.label.contains("void")));
        let url = &blocks.iter().find(|b| !b.src.is_empty()).unwrap().src;
        assert!(super::super::Cache::default()
            .load_with(&serde_json::Value::Null, url, false, "", || panic!(
                "network"
            ))
            .is_none());
        let safe = picture_html(
            r#"<style>.x{background:url(https://evil);font-size:999px}</style><p class="x" style="color:expression(evil);padding:999px;position:absolute" onclick="evil">Hi</p>"#,
        );
        assert!(!safe.contains("evil") && !safe.contains("absolute"));
        let b = layout(&safe).unwrap().remove(0);
        assert_eq!(b.font_px, 32);
        assert_eq!(b.style.vertical, 32);
    }
}
