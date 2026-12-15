//! A bounded subset of email layout. No CSS or HTML is evaluated by Slint.
use super::{tokens, Block, StartTag, Token};
use std::collections::HashMap;

mod boxes;
mod css;
pub(super) use css::background;
pub(crate) use css::{attribute, classes};
use css::{color, number};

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
    pub(super) spacer: bool,
    table: usize,
    table_fill: bool,
    table_column: i32,
    table_placement: i32,
    table_paper: Option<u32>,
    rtl: bool,
    zero_width: bool,
    repeat_set: bool,
    parent_backdrop: usize,
    align_set: bool,
    table_padding: i32,
    spacing: i32,
    surface: Option<Frame>,
    underlay: Option<u32>,
    own_bg: bool,
    auto_left: bool,
    auto_right: bool,
    button_align: i32,
    frame: Option<Frame>,
    column_frame: Option<Frame>,
    owner: usize,
    pad_bottom: i32,
    pad_right: i32,
    cell_border: i32,
    cell_stroke: Option<u32>,
    table_border: i32,
    table_stroke: Option<u32>,
    before: i32,
    after: i32,
    left: i32,
    right: i32,
    leading: i32,
    leading_pct: i32,
    column: i32,
    placement: i32,
    cell_width: i32,
    cell_height: i32,
    valign: i32,
    max_width: i32,
    hidden: bool,
    display_none: bool,
    zero_text: bool,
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
    pub(super) fn reserve(&self) -> bool {
        !self.is_backdrop
            && self.width > 0
            && self.height > 0
            && (self.width > 1 || self.height > 1)
    }

    fn set(&mut self, key: &str, value: &str, auto_dirs: &mut Vec<Option<bool>>, explicit_dir: &mut bool) {
        match key.trim().to_ascii_lowercase().as_str() {
            "align" | "text-align" => {
                self.align_set = true;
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
                    self.rtl = d == "rtl";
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
                    self.rtl = d == "rtl";
                    self.dir = Some(if d == "rtl" { HtmlDir::Rtl } else { HtmlDir::Ltr });
                }
            }
            "color" => self.fg = color(value),
            "background-color" | "bgcolor" => {
                self.bg = color(value);
                self.own_bg = self.bg.is_some()
            }
            "background" => {
                if let Some(rgb) = color(value) {
                    self.own_bg = true;
                    self.bg = Some(rgb)
                }
            }
            "cellpadding" => self.table_padding = number(value).unwrap_or(0),
            "cellspacing" => self.spacing = number(value).unwrap_or(0),
            "margin-top" => self.before = number(value).unwrap_or(0),
            "margin-bottom" => self.after = number(value).unwrap_or(0),
            "margin-left" => {
                self.auto_left = value == "auto";
                self.left = number(value).unwrap_or(0)
            }
            "margin-right" => {
                self.auto_right = value == "auto";
                self.right = number(value).unwrap_or(0)
            }
            "padding-top" => self.vertical = number(value).unwrap_or(0),
            "padding-bottom" => self.pad_bottom = number(value).unwrap_or(0),
            "padding-right" => self.pad_right = number(value).unwrap_or(0),
            "display" => {
                self.display_none = value == "none";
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
            "line-height" => {
                self.leading = number(value).unwrap_or(0);
                self.leading_pct = value.strip_suffix('%').and_then(number).unwrap_or(0);
            }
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
                self.repeat_set = true;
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
            "margin" => {
                let mut parts = value.split_ascii_whitespace();
                let top = parts.next().unwrap_or("0");
                let right = parts.next().unwrap_or(top);
                let bottom = parts.next().unwrap_or(top);
                let left = parts.next().unwrap_or(right);
                self.auto_left = left == "auto";
                self.auto_right = right == "auto";
                [self.before, self.right, self.after, self.left] =
                    [top, right, bottom, left].map(|v| number(v).unwrap_or(0));
            }
            "max-width" => self.max_width = number(value).unwrap_or(0),

            "padding-left" => self.horizontal = number(value).unwrap_or(0).min(48),
            "padding" => {
                let mut dims = value.split_ascii_whitespace();
                self.vertical = dims.next().and_then(number).unwrap_or(0).min(32);
                self.pad_right = dims
                    .next()
                    .and_then(number)
                    .unwrap_or(self.vertical)
                    .min(40);
                self.pad_bottom = dims.next().and_then(number).unwrap_or(self.vertical);
                self.horizontal = dims.next().and_then(number).unwrap_or(self.pad_right);
            }
            "width" if value.ends_with('%') => {
                self.percent = number(value.trim_end_matches('%')).unwrap_or(0).min(100);
                self.width = 0;
                self.zero_width = self.percent == 0
            }
            "width" => {
                self.width = number(value).unwrap_or(0).min(1200);
                self.percent = 0;
                self.zero_width = self.width == 0;
            }
            "height" => self.height = number(value).unwrap_or(0).min(1200),
            _ => (),
        }
    }

    fn child(mut self, tag: &html5ever::tokenizer::Tag, auto_dirs: &mut Vec<Option<bool>>) -> Self {
        let name = &*tag.name;
        let constrained = self.column > 0;
        self.button_align = self.align;
        if name == "th" {
            self.align = 1
        }
        // Width and clipping belong to the box. Keep the containing column
        // and cell dimensions separate from the image's intrinsic size.
        self.hidden |= self.collapsed && self.clipped;
        self.collapsed = false;
        self.clipped = false;
        self.display_none = false;
        self.zero_width = false;
        self.repeat_set = false;
        self.before = 0;
        self.after = 0;
        self.left = 0;
        self.right = 0;
        self.horizontal = 0;
        self.vertical = 0;
        self.pad_bottom = 0;
        self.pad_right = 0;
        self.authored_padding = false;
        self.radius = 0;
        self.button = false;
        self.border = 0;
        self.stroke = None;
        if name == "table" {
            self.table_padding = 0;
            self.spacing = 0;
        }
        if matches!(name, "td" | "th") && self.table_padding > 0 {
            self.vertical = self.table_padding;
            self.horizontal = self.table_padding;
            self.pad_right = self.table_padding;
            self.pad_bottom = self.table_padding;
        }
        self.max_width = 0;
        self.auto_left = false;
        self.auto_right = false;
        self.own_bg = false;
        self.parent_backdrop = self.backdrop;
        self.width = 0;
        self.height = 0;
        if matches!(name, "table" | "td" | "th") {
            self.percent = 0;
            self.valign = 0;
            self.cell_width = 0;
            self.cell_height = 0;
        }
        let parent_bg = self.bg;
        let parent_repeat = self.repeat;
        self.repeat = 0;
        if name != "img" {
            self.inline_box = false;
        }
        if name == "p" {
            self.vertical = 4;
            self.pad_bottom = 4;
        }
        if matches!(name, "h1" | "h2" | "h3") {
            self.zero_text = false;
            self.size = match name {
                "h1" => 26,
                "h2" => 22,
                _ => 18,
            };
        }
        if name == "blockquote" {
            self.horizontal = (self.horizontal + 16).min(48)
        }
        let mut box_align = None;
        let mut explicit_dir = false;
        for attr in &tag.attrs {
            if &*attr.name.local == "align" && matches!(name, "table" | "div") {
                box_align = Some(match &*attr.value {
                    "center" => 1,
                    "right" => 2,
                    _ => 0,
                });
                if name == "table" {
                    continue;
                }
            }
            self.set(&attr.name.local, &attr.value, auto_dirs, &mut explicit_dir);
        }
        css::cascade(tag, |k, v| self.set(k, v, auto_dirs, &mut explicit_dir));
        self.authored_padding = self.horizontal != 0
            || self.pad_right != 0
            || self.vertical != if name == "p" { 4 } else { 0 }
            || self.pad_bottom != if name == "p" { 4 } else { 0 };
        self.hidden |= self.display_none || self.zero_width;
        if self.own_bg {
            self.backdrop = 0;
        } else if self.backdrop != 0 && !self.repeat_set {
            self.repeat = parent_repeat;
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
            if self.auto_left && self.auto_right {
                self.placement = 1
            } else if let Some(align) = box_align {
                self.placement = align
            } else if self.percent != 100
                && !constrained
                && (name == "table" || limit.is_some() || self.rtl)
            {
                self.placement = if self.rtl { 2 } else { 0 }
            }
            if name == "table" {
                self.table_fill = limit.is_some() || self.percent > 0;
                self.table_column = self.column;
                self.table_placement = self.placement;
                self.table_border = self.border;
                self.table_stroke = self.stroke;
                self.percent = 0;
            }
        }
        if name == "tr" {
            self.table_paper = self.bg;
        }
        if matches!(name, "td" | "th") {
            self.cell_border = self.border;
            self.cell_stroke = self.stroke;
            self.cell_radius = self.radius;
            self.cell_width = self.width;
            self.cell_height = self.height;
        }
        self.hidden |= self.collapsed && self.clipped;
        if matches!(
            name,
            "td" | "th" | "div" | "span" | "a" | "img" | "p" | "h1" | "h2" | "h3"
        ) {
            self.outer = parent_bg;
        }
        if name == "a" || name == "span" {
            self.button |=
                self.inline_box || self.border > 0 || (self.bg != parent_bg && self.horizontal > 0);
        }
        if name == "img" {
            if self.radius == 0 {
                self.radius = self.cell_radius;
            }
            self.button = false;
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

/// A cell enclosing a nested table owns a single surface behind all its rows.
#[derive(Clone, Copy, Debug)]
pub(super) struct Frame {
    band: bool,
    first: bool,
    last: bool,
    owner: usize,
    margin: [i32; 4],
    radius: i32,
    border: i32,
    stroke: Option<u32>,
    cell: usize,
    row: usize,
    table: usize,
    fill: bool,
    rtl: bool,
    percent: i32,
    fixed: i32,
    spacing: i32,
    table_paper: Option<u32>,
    height: i32,
    backdrop: usize,
    repeat: i32,
    paper: Option<u32>,
    placement: i32,
    column: i32,
    padding: [i32; 4],
    valign: i32,
}

struct OpenBox {
    name: String,
    open: String,
    style: Style,
    boundary: bool,
    start: usize,
    hidden_at_open: usize,
}

// Close and reopen inline markup at block boundaries so an image inside
// a link cannot orphan the following text.
#[derive(Default)]
struct Flow {
    table: usize,
    run: Option<Style>,
    active_link: String,
    link: String,
    stack: Vec<OpenBox>,
    owner: usize,
    spacers: usize,
    auto_dirs: Vec<Option<bool>>,
    html: String,
    blocks: Vec<Block>,
    nodes: Vec<boxes::Node>,
    hidden_nodes: usize,
    bytes: usize,
    lines: usize,
    images: usize,
    row: usize,
    cell: usize,
}
impl Flow {
    fn current(&self) -> Style {
        self.stack.last().map(|f| f.style).unwrap_or_default()
    }
    fn flush(&mut self, image: Option<(&str, Style)>) -> Option<()> {
        for OpenBox { name, .. } in self.stack.iter().rev() {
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
            let style = if link.is_empty() || self.current().button {
                self.current()
            } else {
                run.unwrap_or_else(|| self.current())
            };
            // Inky uses th for layout. An explicit normal weight overrides
            // its default emphasis without discarding inline strong tags.
            let normal;
            let html = if (1..600).contains(&style.weight) && self.html.contains("<th>") {
                normal = self.html.replace("<th>", "<td>").replace("</th>", "</td>");
                &normal
            } else {
                &self.html
            };
            let md = crate::rich::weighted_markdown(html, style.weight >= 600 && !style.button);
            let is_markdown = md.is_some();
            let text = md.unwrap_or_else(|| label.clone());
            self.lines += 1 + text.matches('\n').count();
            if self.lines > crate::rich::MAX_LINES {
                return None;
            }
            self.nodes.push(boxes::Node::Run(self.blocks.len()));
            let rtl = match style.dir {
                Some(HtmlDir::Rtl) => true,
                Some(HtmlDir::Ltr) => false,
                // Auto(id) is finalized once tokenization completes in `layout`.
                Some(HtmlDir::Auto(_)) => false,
                None => crate::bidi::is_rtl_paragraph(&label, crate::i18n::is_rtl()),
            };
            self.blocks.push(Block {
                style,
                layers: Default::default(),
                font_px: if style.size == 0 { 14 } else { style.size },
                label,
                link,
                text,
                is_markdown,
                src: String::new(),
                pixels: None,
                failed: false,
                rtl,
            });
        }
        if let Some((src, style)) = image {
            self.nodes.push(boxes::Node::Run(self.blocks.len()));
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
        if self.blocks.len() - self.spacers > 256 {
            return None;
        }
        self.html.clear();
        for OpenBox { open, .. } in &self.stack {
            self.html.push_str(open)
        }
        Some(())
    }
    fn push(&mut self, token: Token) -> Option<()> {
        match token {
            Token::CharacterTokens(t) => {
                let style = self.current();
                if style.hidden || style.zero_text {
                    if !t.trim().is_empty() {
                        self.hidden_nodes += 1;
                    }
                    return Some(());
                }
                if let Some(HtmlDir::Auto(id)) = style.dir {
                    if self.auto_dirs[id].is_none() {
                        match crate::bidi::first_strong_dir(&t) {
                            crate::bidi::TextDir::Rtl => self.auto_dirs[id] = Some(true),
                            crate::bidi::TextDir::Ltr => self.auto_dirs[id] = Some(false),
                            crate::bidi::TextDir::Neutral => {}
                        }
                    }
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
                    let mut image = self.current().child(&tag, &mut self.auto_dirs);
                    self.owner += 1;
                    image.owner = self.owner;
                    if image.hidden {
                        self.hidden_nodes += 1;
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
                    let mut style = self.current().child(&tag, &mut self.auto_dirs);
                    self.owner += 1;
                    style.owner = self.owner;
                    if style.hidden {
                        self.hidden_nodes += 1;
                    }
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
                    if name == "table" {
                        self.table += 1;
                        style.table = self.table;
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
                    self.stack.push(OpenBox {
                        name: name.into(),
                        open,
                        style,
                        boundary,
                        start: self.nodes.len(),
                        hidden_at_open: self.hidden_nodes,
                    });
                } else {
                    if self.stack.last()?.boundary {
                        self.flush(None)?
                    }
                    if name == "a" {
                        self.active_link.clear()
                    }
                    let OpenBox {
                        style,
                        boundary,
                        start,
                        hidden_at_open,
                        ..
                    } = self.stack.pop()?;
                    let cell = matches!(name, "td" | "th");
                    if cell
                        && !style.hidden
                        && (style.cell_height > 0 || style.cell_width > 0)
                        && self.nodes.len() == start
                        && (self.hidden_nodes == hidden_at_open || style.cell_height > 0)
                        && self.spacers < 512
                    {
                        // Bound empty markup independently of real content.
                        self.spacers += 1;
                        self.nodes.push(boxes::Node::Run(self.blocks.len()));
                        self.blocks.push(Block {
                            style: Style {
                                spacer: true,
                                backdrop: 0,
                                repeat: 0,
                                ..style
                            },
                            ..Block::plain(String::new())
                        });
                    }
                    if boundary {
                        boxes::Node::close(&mut self.nodes, start, name, style);
                    }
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
/// A width on an ordinary div, or styling on an inline span that does
/// not create a run, needs no second copy. Inspect actual emitted runs so
/// unsupported and over-budget layouts use the ordinary rich body.
pub(crate) fn uses_layout(html: &str) -> bool {
    structured(html)
        && layout(html).is_some_and(|blocks| {
            [
                "display:none",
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
                        || style.before != 0
                        || style.after != 0
                        || style.left != 0
                        || style.right != 0
                        || style.horizontal != 0
                        || style.leading > 0
                        || style.leading_pct > 0
                        || style.authored_padding
                        || style.row_rtl
                        || b.font_px != 14
                })
        })
}

/// Resolve stored element rules only on matching tags. The layout worker
/// and CID collector must see the same background sources.
pub(super) fn reader_tokens(mut html: &str, mut visit: impl FnMut(Token)) {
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
    tokens(html, |mut token| {
        if let Token::TagToken(tag) = &mut token {
            if tag.kind == StartTag {
                if let Some(css) = elements.get(&*tag.name) {
                    tag.attrs.push(html5ever::Attribute {
                        name: html5ever::QualName::new(
                            None,
                            Default::default(),
                            "data-reader".into(),
                        ),
                        value: (*css).into(),
                    });
                }
            }
        }
        visit(token);
    });
}

pub(crate) fn layout(html: &str) -> Option<Vec<Block>> {
    let mut flow = Flow::default();
    let mut ok = Some(());
    reader_tokens(html, |t| {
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
    boxes::layout(&flow.nodes, &mut flow.blocks);
    let bytes: usize = flow.blocks.iter().map(|b| b.text.len()).sum();
    (!flow.blocks.is_empty() && bytes <= crate::rich::MAX_LEN).then_some(flow.blocks)
}

fn paint(rgb: Option<u32>) -> slint::Color {
    rgb.map(|c| slint::Color::from_argb_encoded(0xff000000 | c))
        .unwrap_or_default()
}

fn cell(b: Block, share: f32) -> crate::BodyCell {
    let style = b.style;
    let link = if style.undecorated || style.button {
        b.link.clone()
    } else {
        String::new()
    };
    let leading = if style.leading_pct > 0 {
        (b.font_px * style.leading_pct + 50) / 100
    } else {
        style.leading
    };
    let bold =
        b.text.strip_prefix("**").and_then(|t| t.strip_suffix("**")) == Some(b.label.as_str());
    let plain = leading > 0 && (b.text == b.label || bold);
    let lines = b.label.lines().count() as i32;
    let block = b.display();
    let size = block.picture.size();
    let w = size.width.max(1) as f32;
    let h = size.height.max(1) as f32;
    let (width, height) = match (style.width, style.height) {
        (0, 0) => {
            let width = w.min(900.);
            (width, width * h / w)
        }
        (0, height) => (height as f32 * w / h, height as f32),
        (width, 0) => (width as f32, width as f32 * h / w),
        (width, height) => (width as f32, height as f32),
    };
    crate::BodyCell {
        placeholder: style.reserve() && !block.has_text && size.width == 0 && !style.spacer,
        image_height: height,
        leading,
        plain,
        lines,
        before: style.before,
        after: style.after,
        left: style.left,
        right: style.right,
        link: link.into(),
        family: style
            .family
            .as_ref()
            .and_then(|b| std::str::from_utf8(b).ok())
            .unwrap_or("")
            .trim_end_matches('\0')
            .into(),
        weight: if bold {
            style.weight.max(700)
        } else {
            style.weight
        },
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
        rtl: block.rtl,
        align: if style.button {
            style.button_align
        } else {
            style.align
        },
        background: style
            .bg
            .filter(|bg| style.underlay != Some(*bg))
            .map(|rgb| slint::Color::from_argb_encoded(rgb | 0xff000000))
            .unwrap_or_default(),
        light: ink(style, 0xffffff),
        dark: ink(style, 0x17161c),
        tinted: style.bg.is_some(),
        button: style.button,
        pad_x: style.horizontal,
        pad_y: style.vertical,
        pad_bottom: style.pad_bottom,
        pad_right: style.pad_right,
        image_width: width,
        share,
    }
}

impl Frame {
    fn body(self, share: f32, backdrops: &HashMap<usize, slint::Image>) -> crate::BodyCell {
        crate::BodyCell {
            cell_height: self.height,
            fixed: self.fixed,
            share,
            valign: self.valign,
            radius: self.radius,
            border: self.border,
            stroke: paint(self.stroke),
            background: paint(self.paper),
            backdrop: backdrops.get(&self.backdrop).cloned().unwrap_or_default(),
            repeat: self.repeat,
            pad_y: self.padding[0],
            pad_right: self.padding[1],
            pad_bottom: self.padding[2],
            pad_x: self.padding[3],
            before: self.margin[0],
            right: self.margin[1],
            after: self.margin[2],
            left: self.margin[3],
            ..Default::default()
        }
    }
}

// Slint components cannot recursively instantiate themselves. Project the
// whole ancestor path into concentric rectangles behind each row. Shared
// edges are open on continuation rows, so only the first and last receive
// vertical padding, margins and strokes.
fn layers(path: &[Frame], images: &HashMap<usize, slint::Image>) -> crate::MailStack {
    let mut stack = crate::MailStack::default();
    if path.is_empty() {
        return stack;
    }
    let mut layers = vec![];
    for f in path {
        let mut c = f.body(1., images);
        if !f.first && matches!(f.repeat, 1 | 3) {
            c.backdrop = Default::default();
        }
        if f.column > 0 && (stack.column == 0 || f.column < stack.column) {
            stack.column = f.column;
            stack.placement = f.placement;
        }
        let cap = c.radius.max(c.border);
        c.left += stack.left;
        c.right += stack.right;
        c.before = if f.first { stack.top + c.before } else { -cap };
        c.after = if f.last { stack.bottom + c.after } else { -cap };
        stack.left = c.left + c.pad_x + c.border;
        stack.right = c.right + c.pad_right + c.border;
        if f.first {
            stack.top = c.before + c.pad_y + c.border;
        }
        if f.last {
            stack.bottom = c.after + c.pad_bottom + c.border;
        }
        if f.first && f.last {
            stack.minimum = stack.minimum.max(c.cell_height + c.before + c.after);
        }
        layers.push(c);
    }
    stack.layers = crate::workspace::model(layers);
    stack
}

fn render_column(
    col: Vec<Block>,
    share: f32,
    backdrops: &HashMap<usize, slint::Image>,
) -> (crate::BodyCell, crate::MailParts) {
    let s = col[0].style;
    let parent = s.column_frame.or(s.surface);
    // A direct text leaf may share its own element's surface. A surviving
    // child with independent styles still needs its parent after filtering.
    let direct = col.len() == 1
        && s.column_frame.is_none()
        && col[0].layers.iter().all(|f| f.band)
        && s.surface.is_none_or(|f| f.owner == s.owner);
    let mut runs = Vec::with_capacity(col.len());
    let mut segments: Vec<(Vec<Frame>, usize)> = vec![];
    for mut b in col {
        let run = b.style;
        b.layers.retain(|f| !f.band);
        let inner = b.layers.last().copied();
        if segments
            .last()
            .is_none_or(|(p, _)| p.last().map(|f| f.owner) != inner.map(|f| f.owner))
        {
            segments.push((b.layers, runs.len()));
            b.layers = vec![];
        } else if let Some((path, _)) = segments.last_mut() {
            for (a, z) in path.iter_mut().zip(&b.layers) {
                a.last = z.last;
            }
        }
        let mut value = cell(b, share);
        if direct {
            if let Some(f) = parent {
                let surface = f.body(share, backdrops);
                value.background = surface.background;
                value.pad_x = surface.pad_x;
                value.pad_y = surface.pad_y;
                value.pad_right = surface.pad_right;
                value.pad_bottom = surface.pad_bottom;
                value.before = surface.before;
                value.after = surface.after;
                value.left = surface.left;
                value.right = surface.right;
                value.backdrop = surface.backdrop;
            }
            if run.cell_border > 0 && value.border == 0 {
                value.border = run.cell_border;
                value.stroke = paint(run.cell_stroke);
            }
        } else if let Some(f) = inner.or(parent) {
            if run.owner == f.owner {
                value.radius = 0;
                value.border = 0;
            }
            if run.column_frame.is_none() && run.cell == f.cell
                || inner.is_some_and(|frame| frame.height > 0 && run.cell_height == frame.height)
            {
                value.cell_height = 0;
            }
        }
        // A backdrop shared by a surface is painted once. A row's own
        // image belongs to that row even if another run came before it.
        if let Some(image) = backdrops.get(&run.backdrop) {
            value.backdrop = image.clone();
        }
        runs.push(value);
    }
    if direct {
        return (runs.pop().unwrap(), crate::MailParts::default());
    }
    let mut groups = vec![];
    if segments.iter().any(|(path, _)| !path.is_empty()) {
        for (i, (path, start)) in segments.iter().enumerate() {
            let start = *start;
            let frame = path.last().copied();
            let end = segments.get(i + 1).map_or(runs.len(), |p| p.1);
            groups.push(crate::MailGroup {
                stack: layers(path, backdrops),
                surface: frame.map(|f| f.body(1., backdrops)).unwrap_or_default(),
                runs: crate::workspace::model(runs[start..end].to_vec()),
            });
        }
    }
    let head = parent
        .map(|f| f.body(share, backdrops))
        .unwrap_or_else(|| crate::BodyCell {
            share,
            ..Default::default()
        });
    (
        head,
        crate::MailParts {
            runs: crate::workspace::model(runs),
            groups: crate::workspace::model(groups),
            nested: s.column_frame.is_some(),
        },
    )
}

type ColumnWidths = HashMap<(usize, usize), Vec<i32>>;

fn render_line(
    mut row: Vec<Vec<Block>>,
    columns: &mut ColumnWidths,
    backdrops: &HashMap<usize, slint::Image>,
    omit_gap: bool,
    previous_bg: Option<u32>,
) -> (crate::BodyBlock, crate::MailLine) {
    let frame = row[0][0].style.frame;
    let mut path: Vec<_> = row[0][0]
        .layers
        .iter()
        .copied()
        .take_while(|f| f.band)
        .collect();
    for (f, end) in path
        .iter_mut()
        .zip(&row.last().unwrap().last().unwrap().layers)
    {
        f.last = end.last;
    }
    if row.len() == 1
        && !row[0][0].style.button
        && path.last().is_some_and(|f| f.first && f.last)
        && row[0][0].style.surface.is_none()
        && row[0][0].style.column_frame.is_none()
    {
        let f = path.pop().unwrap();
        for b in &mut row[0] {
            b.style.surface = Some(f);
        }
    }
    let style = row[0][0].style;
    let count = row.len();
    if count > 1 && style.table_fill {
        let widths = columns
            .entry((style.table, count))
            .or_insert_with(|| vec![0; count]);
        for (col, width) in row.iter_mut().zip(widths) {
            let percent = &mut col[0].style.percent;
            if *percent > 0 {
                *width = *percent;
            } else {
                *percent = *width;
            }
        }
    }
    let specified: i32 = row.iter().map(|c| c[0].style.percent).sum();
    let auto = row
        .iter()
        .filter(|c| c[0].style.percent == 0 && !c[0].style.spacer)
        .count();
    let mut heads = vec![];
    let mut parts = vec![];
    let mut single_stack = None;
    for col in row {
        let s = col[0].style;
        let share = if s.spacer && count > 1 {
            0.
        } else if specified > 0 && specified <= 100 && (auto == 0 || specified < 100) {
            if s.percent > 0 {
                s.percent as f32 / if auto == 0 { specified as f32 } else { 100. }
            } else {
                (100 - specified) as f32 / (100 * auto) as f32
            }
        } else {
            1. / count as f32
        };
        let (head, part) = render_column(col, share, backdrops);
        if count == 1 && slint::Model::row_count(&part.runs) > 0 && s.column_frame.is_none() {
            single_stack = Some(part.runs.clone());
        }
        heads.push(head);
        parts.push(part);
    }
    if style.row_rtl {
        heads.reverse();
        parts.reverse();
    }
    let placement = if count > 1 {
        style.table_placement
    } else {
        style.placement
    };
    let compact = if count > 1 {
        specified == 0 && !style.table_fill
    } else {
        style.column_frame.is_none()
            && (single_stack.is_none()
                || (style.button
                    && !style.table_fill
                    && style.table != 0
                    && single_stack
                        .as_ref()
                        .is_some_and(|runs| slint::Model::row_count(runs) == 1)))
            && (style.button || style.cell_width > 0)
    };
    let paper = if single_stack.is_some() {
        style.table_paper
    } else if style.frame.is_some() {
        None
    } else if count > 1 {
        style.table_paper
    } else if style.button || style.radius > 0 || style.before > 0 || style.after > 0 {
        style.outer
    } else {
        None
    };
    let gap = if style.row != 0 {
        style.spacing
    } else if omit_gap || style.before > 0 || (style.bg.is_some() && style.bg == previous_bg) {
        0
    } else {
        6
    };
    let frame_cell = frame.map(|f| f.body(1., backdrops));
    let heads = crate::workspace::model(heads);
    let summary = if let Some(c) = frame_cell {
        crate::workspace::model(vec![c])
    } else {
        single_stack
            .map(|runs| {
                // Preserve the legacy block summary for plain-text consumers.
                let mut summary = slint::Model::iter(&runs).collect::<Vec<_>>();
                if let Some(c) = summary.first_mut() {
                    c.cell_height = style.surface.map_or(0, |f| f.height);
                }
                crate::workspace::model(summary)
            })
            .unwrap_or_else(|| heads.clone())
    };
    let band = crate::BodyBlock {
        inset_x: frame.map_or(0, |f| f.padding[3]),
        inset_y: frame.map_or(0, |f| f.padding[0]),
        inset_bottom: frame.map_or(0, |f| f.padding[2]),
        inset_right: frame.map_or(0, |f| f.padding[1]),
        framed: frame.is_some(),
        border: frame.map_or(style.table_border, |f| f.border),
        stroke: paint(frame.map_or(style.table_stroke, |f| f.stroke)),
        radius: frame.map_or(0, |f| f.radius),
        margin_left: frame.map_or(0, |f| f.margin[3]),
        margin_right: frame.map_or(0, |f| f.margin[1]),
        margin_bottom: frame.map_or(0, |f| f.margin[2]),
        column: frame.map_or(
            if count > 1 {
                style.table_column
            } else {
                style.column
            },
            |f| f.column,
        ),
        placement: frame.map_or(placement, |f| f.placement),
        compact,
        paper: paint(frame.map_or(paper, |f| f.paper)),
        gap: gap + frame.map_or(0, |f| f.margin[0]),
        cells: summary,
        ..Default::default()
    };
    let line = crate::MailLine {
        stack: layers(&path, backdrops),
        cells: heads,
        parts: crate::workspace::model(parts),
        spacing: style.spacing,
        // The band stays in its containing column. Only the line positions
        // a compact button within the available width.
        placement: if compact
            && count == 1
            && style.button
            && !style.table_fill
            && style.table != 0
            && style.table_placement != 0
        {
            // The compact table positions the whole action. Its caption
            // may still use a different alignment inside that table.
            style.table_placement
        } else if compact && count == 1 && style.button {
            style.button_align
        } else {
            placement
        },
        compact,
    };
    (band, line)
}

/// A row owns columns. A column owns its runs, including multiline text,
/// and a nested table can share one enclosing background across rows.
pub(crate) fn rows(blocks: Vec<Block>) -> Vec<crate::BodyBlock> {
    let mut out = vec![];
    let mut previous_bg = None;
    let mut previous_margin = false;
    let mut columns = ColumnWidths::new();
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
    let mut blocks: Vec<_> = blocks
        .into_iter()
        .filter(|b| {
            !b.style.is_backdrop
                && !(b.style.width == 1 && b.style.height == 1 && !b.src.is_empty())
                && (b.style.spacer
                    || !b.text.is_empty()
                    || (b.style.reserve() && !b.src.is_empty())
                    || b.pixels.is_some()
                    || b.failed)
        })
        .collect();
    // A frame's margins live outside its rows. Collapse with adjacent
    // blocks only at a boundary between two distinct containers.
    fn margin(s: &mut Style, side: usize) -> &mut i32 {
        if let Some(f) = s
            .frame
            .as_mut()
            .or(s.surface.as_mut())
            .or(s.column_frame.as_mut())
        {
            &mut f.margin[side]
        } else if side == 0 {
            &mut s.before
        } else {
            &mut s.after
        }
    }
    let mut prev: Option<(usize, Option<usize>)> = None;
    for i in 0..blocks.len() {
        let (left, right) = blocks.split_at_mut(i);
        let cur = &mut right[0].style;
        let id = cur
            .frame
            .or(cur.column_frame)
            .or(cur.surface)
            .map(|f| f.owner);
        if let Some((j, key)) = prev {
            let prior: &mut Block = &mut left[j];
            let p = &mut prior.style;
            if id.is_some() && id == key {
                continue;
            }
            if !p.inline_box
                && !cur.inline_box
                && (p.row == 0 || p.row != cur.row || p.cell == cur.cell)
            {
                let a = margin(p, 2);
                let b = margin(cur, 0);
                if *a > 0 && *b > 0 {
                    *b = (*a).max(*b);
                    *a = 0;
                }
            }
        }
        prev = Some((i, id));
    }
    // Derive continuation edges after filtering. Frame identity, not the
    // first remaining run, decides whether a surface continues.
    let mut spans = HashMap::new();
    for (i, b) in blocks.iter().enumerate() {
        for f in &b.layers {
            spans.entry(f.owner).or_insert((i, i)).1 = i;
        }
    }
    for (i, b) in blocks.iter_mut().enumerate() {
        for f in &mut b.layers {
            let (a, z) = spans[&f.owner];
            f.first = i == a;
            f.last = i == z;
        }
    }
    let mut blocks = blocks.into_iter().peekable();
    while let Some(b) = blocks.next() {
        let frame = b.style.frame;
        let mut first = Some(b);
        let mut lines = vec![];
        let mut outer = None;
        while let Some(b) = first.take() {
            let row = b.style.row;
            let mut group = vec![b];
            while row != 0 && blocks.peek().is_some_and(|b| b.style.row == row) {
                group.push(blocks.next().unwrap());
            }
            let badges = group
                .iter()
                .all(|b| b.style.inline_box && !b.src.is_empty());
            let mut cols: Vec<Vec<Block>> = Vec::new();
            for b in group {
                if !badges {
                    if let Some(col) = cols
                        .last_mut()
                        .filter(|col| col[0].style.cell == b.style.cell)
                    {
                        col.push(b);
                        continue;
                    }
                }
                cols.push(vec![b]);
            }
            // Retain content before allocating any space to empty gutters.
            // On over-budget rows discard empty cells rather than allowing
            // hundreds of fixed widths to push the text out of view.
            if cols.len() > 32 {
                cols.retain(|col| !col[0].style.spacer);
            }
            let limit = if cols.iter().filter(|col| !col[0].style.spacer).count() > 12 {
                1
            } else {
                cols.len()
            };
            let mut remaining = cols.into_iter();
            while remaining.len() > 0 {
                let row: Vec<_> = remaining.by_ref().take(limit).collect();
                let style = row[0][0].style;
                let (band, line) = render_line(
                    row,
                    &mut columns,
                    &backdrops,
                    out.is_empty() || previous_margin,
                    previous_bg,
                );
                previous_margin = frame.map_or_else(
                    || style.surface.map_or(style.after, |f| f.margin[2]),
                    |f| f.margin[2],
                ) > 0;
                lines.push(line);
                if frame.is_none() {
                    out.push(crate::BodyBlock {
                        lines: crate::workspace::model(std::mem::take(&mut lines)),
                        ..band
                    });
                } else if outer.is_none() {
                    outer = Some(band);
                }
                previous_bg = style.bg;
            }
            if let Some(f) = frame {
                if blocks
                    .peek()
                    .is_some_and(|b| b.style.frame.is_some_and(|next| next.owner == f.owner))
                {
                    first = blocks.next();
                }
            }
        }
        if let Some(band) = outer {
            out.push(crate::BodyBlock {
                lines: crate::workspace::model(lines),
                ..band
            });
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
        let borders: Vec<_> = blocks
            .iter()
            .map(|b| (b.style.border, b.style.button))
            .collect();
        assert_eq!(borders, [(0, false), (0, false)]);
    }

    #[test]
    fn review_cell_height_once() {
        let html = r#"<table><tr><td height="300"><p>One</p><p>Two</p></td></tr></table>"#;
        let output = rows(layout(&picture_html(html)).unwrap());
        assert_eq!(
            output
                .iter()
                .map(|row| row.cells.row_data(0).unwrap().cell_height)
                .sum::<i32>(),
            300
        );
    }

    #[test]
    fn review_cell_backdrop_once() {
        let html = r#"<table><tr><td background="cid:bg"><h1>T</h1><p>S</p></td></tr></table>"#;
        let output = rows(layout(&picture_html(html)).unwrap());
        assert_eq!(
            output.len(),
            1,
            "each paragraph gets a separate background box"
        );
        assert_eq!(output[0].cells.row_count(), 2);
    }

    #[test]
    fn review_background_preserves_color() {
        let html = r##"<table><tr><td bgcolor="#123456" background="https://example.test/bg.png">Hi</td></tr></table>"##;
        let blocks = layout(&picture_html(html)).unwrap();
        assert_eq!(blocks.last().unwrap().style.bg, Some(0x123456));
    }

    #[test]
    fn review_css_prelude() {
        for prefix in [
            "@import url(https://fonts.googleapis.com/css?family=Roboto:400,700);",
            r#"@charset "UTF-8";"#,
        ] {
            let css = format!("<style>{prefix} .hide{{display:none}}</style>");
            assert_eq!(
                classes(&css).get("hide").map(String::as_str),
                Some("display:none"),
                "{prefix}"
            );
        }
    }

    #[test]
    fn review_media_rules() {
        let html = "<style>.dark{display:none}@media (prefers-color-scheme:dark){.light{display:none !important}.dark{display:block !important}}@media (width<=600px){.desktop{display:none}}@media screen and (min-width:5000px){.normal{display:none}}</style><table><tr><td><p class='light'>Light logo</p><p class='dark'>Dark logo</p><p class='desktop'>Desktop</p><p class='normal'>Normal</p><p>End</p></td></tr></table>";
        let blocks = layout(&picture_html(html)).unwrap();
        assert_eq!(
            blocks.iter().map(|b| b.label.as_str()).collect::<Vec<_>>(),
            ["Light logo", "Desktop", "Normal", "End"]
        );
    }

    #[test]
    fn review_comment_wrapped_style() {
        let rules = classes("<style><!-- .hide{display:none} --></style>");
        assert_eq!(rules.get("hide").map(String::as_str), Some("display:none"));
    }

    #[test]
    fn review_forward_recovers_only_surviving_images() {
        let reader = picture_html(
            r#"<table background="cid:bg"><tr><td><img src="cid:logo"></td></tr></table>"#,
        );
        let outgoing = crate::provider::mime::outgoing(&reader);
        assert_eq!(
            super::super::outgoing_references(&reader),
            super::super::references(&outgoing)
        );
    }

    #[test]
    fn review_failed_background_has_retry() {
        let html = r#"<table background="https://example.test/bg"><tr><td>Hi</td></tr></table>"#;
        let mut blocks = layout(&picture_html(html)).unwrap();
        blocks[0].failed = true;
        let had_failure = blocks.iter().any(|b| b.failed);
        let output = rows(blocks);
        assert!(
            had_failure && output.len() == 1 && !output[0].cells.row_data(0).unwrap().failed,
            "a background retry belongs to the message notice, not a second cell"
        );
    }

    #[test]
    fn review_rtl_column_and_mirrored_cells() {
        let html = r#"<table dir="rtl" width="400"><tr><td>First</td><td>Second</td></tr></table>"#;
        let output = rows(layout(&picture_html(html)).unwrap());
        let row = &output[0];
        assert_eq!(
            (
                row.placement,
                row.cells.row_data(0).unwrap().label.to_string()
            ),
            (2, "Second".to_string())
        );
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
        <div style="visibility:hidden">hidden</div><div style="display:none">hidden</div>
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
        let resets = ".reset{float:left}".repeat(128);
        let html = format!(
            "<style>.{{color:white}}{resets}.a{{float:left}}.b{{}}.ok{{color:black}}.ok{{float:right}}</style>"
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
        // The common padding belongs to the table band, once for both rows.
        let band = rows(blocks.clone());
        assert_eq!((band[0].inset_x, band[0].lines.row_count()), (16, 2));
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
