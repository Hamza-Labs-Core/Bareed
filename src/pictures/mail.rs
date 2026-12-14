//! A bounded subset of email layout. No CSS or HTML is evaluated by Slint.
use super::{tokens, Block, StartTag, Token};
use std::collections::HashMap;

mod css;
pub(super) use css::background;
pub(crate) use css::{attribute, classes};
use css::{color, number};

#[derive(Clone, Copy, Default, Debug)]
pub(super) struct Style {
    column: i32,
    placement: i32,
    cell_width: i32,
    cell_height: i32,
    valign: i32,
    max_width: i32,
    centered: bool,
    hidden: bool,
    zero_text: bool,
    zero_line: bool,
    clipped: bool,
    collapsed: bool,
    weight: i32,
    family: Option<[u8; 64]>,
    pub(super) undecorated: bool,
    backdrop: usize,
    is_backdrop: bool,
    repeat: i32,
    inline_box: bool,
    border: i32,
    stroke: Option<u32>,
    radius: i32,
    outer: Option<u32>,
    cell_radius: i32,
    cell_bg: Option<u32>,
    pub size: i32,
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
}

impl Style {
    fn set(&mut self, key: &str, value: &str) {
        match key {
            "align" | "text-align" => {
                self.align = match value {
                    "center" => 1,
                    "right" => 2,
                    _ => 0,
                }
            }
            "color" => self.fg = color(value),
            "background" | "background-color" | "bgcolor" => self.bg = color(value),
            "display" => {
                self.hidden |= value == "none";
                self.inline_box = value == "inline-block";
            }
            "border" => {
                self.border = value
                    .split_ascii_whitespace()
                    .next()
                    .and_then(number)
                    .unwrap_or(0);
                self.stroke = value.split_ascii_whitespace().find_map(color);
            }
            "border-radius" => self.radius = number(value).unwrap_or(0),
            "visibility" => self.hidden |= value == "hidden",
            "mso-hide" => self.hidden |= value == "all",
            "line-height" => self.zero_line = number(value) == Some(0),
            "overflow" => self.clipped = value == "hidden",
            "max-height" => self.collapsed = number(value) == Some(0),
            "font-size" => {
                self.zero_text = number(value) == Some(0);
                self.size = number(value).unwrap_or(14).clamp(11, 32);
            }
            "font-family" if value.len() <= 64 => {
                let mut family = [0; 64];
                family[..value.len()].copy_from_slice(value.as_bytes());
                self.family = Some(family);
            }
            "font-weight" => {
                self.weight = match value {
                    "bold" | "bolder" => 700,
                    _ => number(value).unwrap_or(400),
                }
            }
            "background-repeat" => {
                self.repeat = match value {
                    "repeat-x" => 1,
                    "repeat-y" => 2,
                    "no-repeat" => 3,
                    _ => 0,
                }
            }
            "text-decoration" => self.undecorated = value == "none",
            "valign" | "vertical-align" => {
                self.valign = match value {
                    "top" => 1,
                    "bottom" => 2,
                    _ => 0,
                }
            }
            "margin" => self.centered = value == "auto",
            "max-width" => self.max_width = number(value).unwrap_or(0),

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
                self.percent = number(value.trim_end_matches('%')).unwrap_or(0).min(100);
                self.width = 0;
                self.hidden |= self.percent == 0
            }
            "width" => {
                self.width = number(value).unwrap_or(0).min(1200);
                self.percent = 0;
                self.hidden |= self.width == 0;
            }
            "height" => self.height = number(value).unwrap_or(0).min(1200),
            _ => (),
        }
    }

    fn child(mut self, tag: &html5ever::tokenizer::Tag) -> Self {
        let name = &*tag.name;
        if name == "th" {
            self.align = 1
        }
        // Width and clipping belong to the box. Keep the containing column
        // and cell dimensions separate from the image's intrinsic size.
        self.hidden |= self.collapsed && self.clipped;
        self.collapsed = false;
        self.clipped = false;
        self.max_width = 0;
        self.centered = false;
        self.width = 0;
        self.height = 0;
        if matches!(name, "table" | "td" | "th") {
            self.percent = 0;
            self.cell_width = 0;
            self.cell_height = 0;
        }
        let parent_bg = self.bg;
        self.inline_box = false;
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
        for attr in &tag.attrs {
            self.set(&attr.name.local, &attr.value);
        }
        for key in ["data-reader", "class", "style"] {
            if let Some(a) = tag.attrs.iter().find(|a| &*a.name.local == key) {
                for rule in a.value.split(';') {
                    if let Some((k, v)) = rule.split_once(':') {
                        self.set(k, v)
                    }
                }
            }
        }
        if matches!(name, "table" | "div") {
            let limit = [self.width, self.max_width]
                .into_iter()
                .filter(|&n| n > 0)
                .min();
            if let Some(limit) = limit {
                self.column = if self.column > 0 {
                    self.column.min(limit)
                } else {
                    limit
                };
            }
            if self.centered || self.align == 1 {
                self.placement = 1;
            } else if self.align == 2 {
                self.placement = 2;
            }
            if name == "table" {
                self.percent = 0;
            }
        }
        if matches!(name, "td" | "th") {
            self.cell_radius = self.radius;
            self.cell_bg = self.bg;
            self.cell_width = self.width;
            self.cell_height = self.height;
        }
        self.hidden |= self.collapsed && self.clipped;
        if matches!(name, "td" | "th" | "div" | "span" | "a" | "img") {
            self.outer = parent_bg;
        }
        if name == "a" || name == "span" {
            self.button |=
                self.inline_box || self.border > 0 || (self.bg != parent_bg && self.horizontal > 0);
        }
        if name == "img" && self.radius > 0 && self.cell_width == 0 {
            self.cell_radius = self.radius;
            self.cell_bg = self.bg;
            self.cell_width = self.width;
        }
        if self.button && self.align == 1 {
            self.placement = 1;
        }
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
    run: Option<Style>,
    active_link: String,
    link: String,
    stack: Vec<(String, String, Style, bool)>,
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
        let label = crate::rich::caption(&self.html);
        let link = std::mem::take(&mut self.link);
        let run = self.run.take();
        if !label.trim().is_empty() {
            let md = crate::rich::markdown(&self.html);
            let style = if link.is_empty() {
                self.current()
            } else {
                run.unwrap_or_else(|| self.current())
            };
            let is_markdown = md.is_some();
            let mut text = md.unwrap_or_else(|| label.clone());
            if is_markdown && style.weight >= 600 && !text.starts_with("**") && !text.contains('\n')
            {
                text = format!("**{text}**");
            }
            self.lines += 1 + text.matches('\n').count();
            if self.lines > crate::rich::MAX_LINES {
                return None;
            }
            self.blocks.push(Block {
                style,
                font_px: if style.size == 0 { 14 } else { style.size },
                label,
                link,
                text,
                is_markdown,
                src: String::new(),
                pixels: None,
                failed: false,
            });
        }
        if let Some((src, style)) = image {
            self.blocks.push(Block {
                src: src.to_owned(),
                style,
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
                let style = self.current();
                if style.hidden || (style.zero_text && style.zero_line) {
                    return Some(());
                }
                if !t.trim().is_empty() {
                    if self.run.is_none() {
                        self.run = Some(style);
                        self.link = self.active_link.clone();
                    } else if self.link != self.active_link {
                        self.link.clear();
                        self.run = Some(self.current());
                    }
                }
                self.html
                    .push_str(&t.replace('&', "&amp;").replace('<', "&lt;"))
            }
            Token::TagToken(tag) => {
                let name = &*tag.name;
                if name == "img" {
                    let image = self.current().child(&tag);
                    if image.hidden {
                        return Some(());
                    }
                    if let Some(src) = super::source(&tag).filter(|_| self.images < super::COUNT) {
                        self.images += 1;
                        self.flush(Some((src, image)))?;
                        if let Some(alt) = tag.attrs.iter().find(|a| &*a.name.local == "alt") {
                            self.blocks.last_mut()?.label = alt.value.to_string();
                        }
                    }
                } else if matches!(name, "br" | "hr") {
                    if !self.current().hidden {
                        self.html.push_str(&format!("<{name}>"))
                    }
                } else if tag.kind == StartTag {
                    if self.stack.len() >= 96 {
                        return None;
                    }
                    let mut style = self.current().child(&tag);
                    if !style.hidden && self.images < super::COUNT {
                        if let Some(src) = background(&tag) {
                            self.images += 1;
                            style.backdrop = self.images;
                            self.blocks.push(Block {
                                style: Style {
                                    is_backdrop: true,
                                    ..style
                                },
                                src,
                                ..Block::plain(String::new())
                            });
                        }
                    }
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
                        self.active_link = crate::rich::url(&a.value).unwrap_or_default();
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
                    if name == "a" {
                        self.active_link.clear()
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
        " data-reader=",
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
/// A width on an ordinary div, or styling on an inline span that does
/// not create a run, needs no second copy. Inspect actual emitted runs so
/// unsupported and over-budget layouts use the ordinary rich body.
pub(crate) fn uses_layout(html: &str) -> bool {
    structured(html)
        && layout(html).is_some_and(|blocks| {
            [
                "display:none",
                "mso-hide:all",
                "visibility:hidden",
                "max-height:0",
                "font-size:0",
                "width:0",
            ]
            .iter()
            .any(|rule| html.contains(rule))
                || blocks.iter().any(|b| {
                    let style = b.style;
                    style.row != 0
                        || style.is_backdrop
                        || style.placement != 0
                        || style.border > 0
                        || style.radius > 0
                        || style.button
                        || style.weight > 0
                        || style.family.is_some()
                        || style.undecorated
                        || style.bg.is_some()
                        || style.fg.is_some()
                        || style.align != 0
                        || style.horizontal != 0
                        || style.authored_padding
                        || b.font_px != 14
                })
        })
}

pub(super) fn layout(html: &str) -> Option<Vec<Block>> {
    let mut flow = Flow::default();
    let mut ok = Some(());
    tokens(html, |t| {
        if ok.is_some() {
            ok = flow.push(t)
        }
    });
    ok?;
    flow.flush(None)?;
    let bytes: usize = flow.blocks.iter().map(|b| b.text.len()).sum();
    (!flow.blocks.is_empty() && bytes <= crate::rich::MAX_LEN).then_some(flow.blocks)
}

fn cell(b: Block, share: f32) -> crate::BodyCell {
    let style = b.style;
    let link = if style.undecorated || style.button {
        b.link.clone()
    } else {
        String::new()
    };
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
        link: link.into(),
        family: style
            .family
            .as_ref()
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or("")
            .trim_end_matches('\0')
            .into(),
        weight: style.weight,
        radius: style.radius,
        stroke: style
            .stroke
            .map(|c| slint::Color::from_argb_encoded(0xff000000 | c))
            .unwrap_or_default(),
        border: style.border,
        authored_ink: style.fg.is_some(),
        fixed: style.cell_width,
        cell_height: style.cell_height,
        valign: style.valign,
        backdrop: Default::default(),
        repeat: style.repeat,
        text: block.text,
        label: block.label,
        has_text: block.has_text,
        picture: block.picture,
        failed: block.failed,
        font_px: block.font_px,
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
    // Backdrops go through the same worker, budget and permission checks as img.
    let mut backdrops = HashMap::new();
    for b in blocks.iter().filter(|b| b.style.is_backdrop) {
        if let Some(pixels) = &b.pixels {
            backdrops.insert(
                b.style.backdrop,
                slint::Image::from_rgba8(pixels.pixels.clone()),
            );
        }
    }
    // Discard invisible images before counting columns or assigning gaps.
    let mut blocks = blocks
        .into_iter()
        .filter(|b| !b.style.is_backdrop && (!b.text.is_empty() || b.pixels.is_some() || b.failed))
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
        let mut cells = vec![];
        // Keep multiple runs (such as a pill and a paragraph) inside one
        // rounded cell. Only the first and last run have exposed corners.
        let joined = count > 1
            && group.iter().all(|b| b.style.cell == group[0].style.cell)
            && group[0].style.cell_radius > 0;
        for (index, b) in group.into_iter().enumerate() {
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
            let style = b.style;
            let bg = style.bg;
            let mut value = cell(b, share);
            if joined && !style.button && value.picture.size().width == 0 {
                value.radius = 0;
                value.background = Default::default();
            }
            if let Some(image) = backdrops.get(&style.backdrop) {
                value.backdrop = image.clone()
            }
            cells.push(value);
            if !simple || cells.len() == count {
                out.push(crate::BodyBlock {
                    column: style.column,
                    placement: style.placement,
                    compact: style.button
                        || (simple && specified == 0 && (count > 1 || style.cell_width > 0)),
                    round_top: if joined && index == 0 {
                        style.cell_radius
                    } else {
                        0
                    },
                    round_bottom: if joined && index + 1 == count {
                        style.cell_radius
                    } else {
                        0
                    },
                    paper: if joined {
                        style.cell_bg
                    } else if style.button || style.radius > 0 || count > 1 {
                        style.outer
                    } else {
                        None
                    }
                    .map(|c| slint::Color::from_argb_encoded(0xff000000 | c))
                    .unwrap_or_default(),
                    gap: if style.row != 0 || out.is_empty() || (bg.is_some() && bg == previous_bg)
                    {
                        0
                    } else {
                        6
                    },
                    cells: crate::workspace::model(std::mem::take(&mut cells)),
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
    fn review_border_is_not_inherited() {
        let html = r#"<table style="border:1px solid #cccccc"><tr><td><p>Hello</p><p><a href="https://example.test/x">Read more</a></p></td></tr></table>"#;
        let blocks = layout(&picture_html(html)).unwrap();
        let borders:Vec<_> = blocks.iter().map(|b| (b.style.border,b.style.button)).collect();
        assert_eq!(borders, [(0,false),(0,false)]);
    }

    #[test]
    fn review_cell_height_once() {
        let html = r#"<table><tr><td height="300"><p>One</p><p>Two</p></td></tr></table>"#;
        let output=rows(layout(&picture_html(html)).unwrap());
        assert_eq!(output.iter().map(|row|row.cells.row_data(0).unwrap().cell_height).sum::<i32>(),300);
    }

    #[test]
    fn review_cell_backdrop_once() {
        let html = r#"<table><tr><td background="cid:bg"><h1>T</h1><p>S</p></td></tr></table>"#;
        let output=rows(layout(&picture_html(html)).unwrap());
        assert_eq!(output.len(),1,"each paragraph gets a separate background box");
        assert_eq!(output[0].cells.row_count(),2);
    }

    #[test]
    fn review_background_preserves_color() {
        let html = r##"<table><tr><td bgcolor="#123456" background="https://example.test/bg.png">Hi</td></tr></table>"##;
        let blocks=layout(&picture_html(html)).unwrap();
        assert_eq!(blocks.last().unwrap().style.bg,Some(0x123456));
    }

    #[test]
    fn review_css_prelude() {
        for prefix in ["@import url(https://fonts.googleapis.com/css?family=Roboto:400,700);",r#"@charset "UTF-8";"#] {
            let css=format!("<style>{prefix} .hide{{display:none}}</style>");
            assert_eq!(classes(&css).get("hide").map(String::as_str),Some("display:none"),"{prefix}");
        }
    }

    #[test]
    fn review_media_rules() {
        let html = "<style>.dark{display:none}@media (prefers-color-scheme:dark){.light{display:none !important}.dark{display:block !important}}@media (width<=600px){.desktop{display:none}}@media screen and (min-width:5000px){.normal{display:none}}</style><table><tr><td><p class='light'>Light logo</p><p class='dark'>Dark logo</p><p class='desktop'>Desktop</p><p class='normal'>Normal</p><p>End</p></td></tr></table>";
        let blocks=layout(&picture_html(html)).unwrap();
        assert_eq!(blocks.iter().map(|b|b.label.as_str()).collect::<Vec<_>>(),["Light logo","Desktop","Normal","End"]);
    }

    #[test]
    fn review_comment_wrapped_style() {
        let rules=classes("<style><!-- .hide{display:none} --></style>");
        assert_eq!(rules.get("hide").map(String::as_str),Some("display:none"));
    }

    #[test]
    fn review_forward_recovers_only_surviving_images() {
        let reader=picture_html(r#"<table background="cid:bg"><tr><td><img src="cid:logo"></td></tr></table>"#);
        let outgoing=crate::provider::mime::outgoing(&reader);
        assert_eq!(super::super::references(&reader),super::super::references(&outgoing));
    }

    #[test]
    fn review_failed_background_has_retry() {
        let html = r#"<table background="https://example.test/bg"><tr><td>Hi</td></tr></table>"#;
        let mut blocks=layout(&picture_html(html)).unwrap();
        blocks[0].failed=true;
        let had_failure=blocks.iter().any(|b|b.failed);
        let output=rows(blocks);
        assert!(had_failure && output.len()==1 && !output[0].cells.row_data(0).unwrap().failed,
            "a background retry belongs to the message notice, not a second cell");
    }

    #[test]
    fn review_rtl_column_and_mirrored_cells() {
        let html=r#"<table dir="rtl" width="400"><tr><td>First</td><td>Second</td></tr></table>"#;
        let output=rows(layout(&picture_html(html)).unwrap());
        let row=&output[0];
        assert_eq!((row.placement,row.cells.row_data(0).unwrap().label.to_string()),(2,"Second".to_string()));
    }

    #[test]
    fn fidelity_safe_links() {
        let blocks = fixture("14-weekly");
        let link = blocks
            .into_iter()
            .find(|b| b.label.contains("Unlock"))
            .unwrap();
        assert!(link.text.contains("_utm_medium_") && link.text.contains("%3D"));
        let native = cell(link.clone(), 1.);
        assert_eq!(native.link,"https://na01.safelinks.protection.outlook.com/?url=https%3A%2F%2Fexample.test%2F%3Fa%3D_utm_medium_*mail*&data=abc%3D");
        let displayed = link.display();
        assert_eq!(displayed.label, "Unlock the Hidden Job Market");
        assert_eq!(
            displayed.text,
            slint::StyledText::from_plain_text("Unlock the Hidden Job Market")
        );
        let mut rejected = Block::plain("Readable _literal_ *label*".into());
        rejected.is_markdown = true;
        rejected.text = "# [label](https://example.test/_utm_medium_%3D)".into();
        assert_eq!(
            rejected.display().text,
            slint::StyledText::from_plain_text("Readable _literal_ *label*")
        );
    }

    #[test]
    fn literal_characters_and_mixed_links_survive() {
        let html = r#"<table><tr><td>Some _literal_ and *plain* text</td></tr></table>"#;
        let cell = layout(html).unwrap().remove(0).display();
        assert_eq!(
            cell.text,
            slint::StyledText::from_plain_text("Some _literal_ and *plain* text")
        );
        let html =
            r#"<p>Read <a href="https://example.test/_utm_medium_%3D*mail*">more</a> today</p>"#;
        let mixed = layout(html).unwrap().remove(0);
        assert!(mixed.link.is_empty());
        assert_eq!(mixed.label, "Read more today");
        assert_eq!(
            mixed.display().text,
            slint::StyledText::from_markdown(
                "Read [more](https://example.test/_utm_medium_%3D*mail*) today"
            )
            .unwrap()
        );
    }

    #[test]
    fn fidelity_heading() {
        let blocks = fixture("14-weekly");
        let h = blocks
            .iter()
            .find(|b| b.label.contains("everyone"))
            .unwrap();
        assert_eq!(
            (h.style.align, h.style.fg, h.font_px),
            (1, Some(0x0050e0), 23)
        );
        assert_eq!(
            blocks
                .iter()
                .find(|b| b.label.contains("weekly"))
                .unwrap()
                .style
                .align,
            1
        );
    }

    #[test]
    fn fidelity_button() {
        let blocks = fixture("14-weekly");
        let cta = blocks.iter().find(|b| b.label.contains("Unlock")).unwrap();
        assert!(
            cta.style.button && cta.style.horizontal == 20 && cta.style.vertical == 10,
            "missing padded button"
        );
    }

    #[test]
    fn fidelity_cards() {
        let blocks = fixture("14-weekly");
        assert!(
            blocks
                .iter()
                .any(|b| b.label == "Career" && b.style.bg == Some(0x002a73)),
            "missing pill"
        );
        assert!(blocks.iter().any(|b| b.label == "Grow Your Career"
            && b.style.bg == Some(0x0050e0)
            && b.style.align == 1));
    }

    #[test]
    fn fidelity_rounded_images() {
        let copy = picture_html(r#"<img src="cid:hero" style="border-radius:18px">"#);
        assert!(copy.contains("border-radius:18"), "{copy}");
        assert_eq!(layout(&copy).unwrap()[0].style.radius, 18);
    }

    #[test]
    fn fidelity_retry() {
        let html = r#"<table><tr><td><img src="https://example.test/hero" alt="Career guide"></td></tr></table>"#;
        let mut b = layout(&picture_html(html)).unwrap().remove(0);
        b.failed = true;
        let retry = rows(vec![b]);
        assert_eq!(retry[0].cells.row_data(0).unwrap().label, "Career guide");
    }

    #[test]
    fn fidelity_navigation() {
        let blocks = fixture("13-shipping");
        let link = blocks.iter().find(|b| b.label.contains("Nuts")).unwrap();
        assert_eq!((link.style.fg, link.font_px), (Some(0xffffff), 16));
        assert!(link.text.contains("https://example.test/nuts"));
        let nav = cell(link.clone(), 1.);
        assert_eq!(nav.weight, 700);
        assert_eq!(nav.family, "Arial");
        assert_eq!(nav.link, "https://example.test/nuts");
        assert!(
            blocks
                .iter()
                .find(|b| b.label == "Gifts")
                .unwrap()
                .style
                .undecorated
        );
    }

    #[test]
    fn fidelity_css() {
        let copy = picture_html(
            r#"<style>a{font-family:Arial}</style><table><tr><td>
            <a href="https://example.test" style="font-weight:700;text-decoration:none">Visit</a>
            </td></tr></table>"#,
        );
        assert!(
            copy.contains("font-weight:700")
                && copy.contains("text-decoration:none")
                && copy.contains("font-family:Arial"),
            "{copy}"
        );
    }

    #[test]
    fn desktop_hidden_subtrees_and_backgrounds_obey_picture_policy() {
        let html = r#"<style>@media screen and (min-width:600px){.mobile{display:none}}</style>
        <table background="https://example.test/A.png"><tr><td>
        <div class="mobile"><img src="https://example.test/hidden"></div>
        <div style="visibility:hidden">hidden</div><div style="mso-hide:all">hidden</div>
        <div style="width:0">hidden</div><div style="font-size:0;line-height:0">hidden</div>
        <div style="background-image:url(cid:panel)">Visible</div></td></tr></table>"#;
        let safe = picture_html(html);
        assert!(super::super::references(&safe).contains("panel"));
        let blocks = layout(&safe).unwrap();
        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].src, "https://example.test/A.png");
        assert_eq!(blocks[1].src, "cid:panel");
        assert_eq!(blocks[2].label, "Visible");
        assert!(super::super::Cache::default()
            .load_with(
                &serde_json::Value::Null,
                &blocks[0].src,
                false,
                "",
                || panic!("network")
            )
            .is_none());
    }

    #[test]
    fn fidelity_hidden() {
        for (name, hidden) in [
            ("13-shipping", "Mobile menu"),
            ("14-weekly", "Preview only"),
        ] {
            assert!(
                !fixture(name).iter().any(|b| b.label.contains(hidden)),
                "{hidden} emitted"
            );
        }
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

#[cfg(test)]
mod review;
