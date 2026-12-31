//! Parley 0.12 rich text layout, Arabic/BiDi visual caret movement,
//! pointer hit-testing, selection geometry, and Slint paint list generation.

use super::table::{self, Frame, CELL_PAD_X, CELL_PAD_Y};
use super::{
    BlockDir, BlockKind, DocPos, DocSelection, InlineStyle, RichDocument, TextAlign,
    DEFAULT_FONT_SIZE, OBJECT_REPLACEMENT,
};
use crate::window_theme;
use parley::editing::{Cursor, Selection};
use parley::fontique::{Blob, Collection, CollectionOptions};
use parley::layout::{Affinity, Alignment, AlignmentOptions, PositionedLayoutItem};
use parley::style::{FontFamily, FontFamilyName, FontStyle, FontWeight, GenericFamily, StyleProperty};
use parley::{BaseDirection, FontContext, InlineBox, InlineBoxKind, Layout, LayoutContext, VerticalAlign};
use std::borrow::Cow;
use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

/// Horizontal padding inside the editor viewport.
pub const PAD_X: f32 = 12.0;
/// Top and bottom padding inside the editor viewport.
pub const PAD_Y: f32 = 10.0;
/// Gap between consecutive paragraphs/blocks.
pub const BLOCK_GAP: f32 = 6.0;
/// Pixels per indentation level.
pub const INDENT_PX: f32 = 24.0;
/// Gutter reserved for bullet or number markers.
pub const LIST_GUTTER: f32 = 24.0;
/// Gutter reserved for blockquote accent bar + padding.
pub const QUOTE_GUTTER: f32 = 16.0;

/// Brush index referencing a style inside a block (0 = block default, i+1 = `block.spans[i]`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RunBrush(pub u32);

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct CaretRect {
    pub x: f32,
    pub y: f32,
    pub height: f32,
    pub rtl: bool,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct HighlightRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PaintTextRun {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub text: String,
    pub font_family: String,
    pub font_size: f32,
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub code: bool,
    pub is_link: bool,
    pub color: Option<u32>,
    pub highlight: Option<u32>,
    pub rtl: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PaintPicture {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub id: String,
    pub alt: String,
    pub block: usize,
    pub offset: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct PaintDecor {
    pub kind: DecorKind,
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub text: String,
    pub color: Option<u32>,
    pub rtl: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DecorKind {
    ListMarker,
    QuoteBar,
    CodeBg,
    HorizontalRule,
    TextHighlight,
    Underline,
    Strikethrough,
    ImePreedit,
    SpellWave,
    TableCell,
    TableHeader,
    /// The same without lines around them: only the editor shows where they are.
    TableCellBare,
    TableHeaderBare,
    /// The cell with the caret.
    TableFocus,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpellHitRect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    pub block: usize,
    pub start: usize,
    pub end: usize,
    pub word: String,
}

/// Complete positioned paint output for one editor frame.
#[derive(Clone, Debug, Default)]
pub struct EditorPaintList {
    pub content_height: f32,
    pub caret: CaretRect,
    pub selection_rects: Vec<HighlightRect>,
    pub decor: Vec<PaintDecor>,
    pub runs: Vec<PaintTextRun>,
    pub pictures: Vec<PaintPicture>,
    pub spell_rects: Vec<SpellHitRect>,
    /// Number of document blocks that intersected the visible viewport in this pass (Q9).
    pub painted_blocks: usize,
}

/// Misspelling span in a specific block (supplied by the spell checker).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlockMisspelling {
    pub block: usize,
    pub start: usize,
    pub end: usize,
    pub word: String,
}

struct BlockLayout {
    cache_key: u64,
    y: f32,
    height: f32,
    /// The height of its text alone; a cell is as tall as its row.
    own_height: f32,
    content_x: f32,
    content_w: f32,
    rtl: bool,
    kind: BlockKind,
    /// Set for a cell: its place in the table.
    frame: Option<Frame>,
    marker: String,
    layout: Layout<RunBrush>,
    /// Picture spans indexed by `InlineBox.id` -> `(offset, id, alt)`.
    inline_pics: Vec<(usize, String, String)>,
}

impl BlockLayout {
    /// Where the block below begins to be nearer than this one.
    fn bottom(&self) -> f32 {
        self.y
            + self.height
            + if self.frame.is_some() {
                CELL_PAD_Y
            } else {
                BLOCK_GAP * 0.5
            }
    }
}

fn fnv_u64(h: &mut u64, bytes: &[u8]) {
    for &b in bytes {
        *h ^= u64::from(b);
        *h = h.wrapping_mul(1099511628211);
    }
}

/// O(1) per-block layout cache key using the block's monotonic mutation version
/// instead of hashing paragraph text on every keystroke (T7).
fn block_layout_cache_key(
    block: &super::Block,
    plain_text_mode: bool,
    rtl: bool,
    marker: &str,
    content_w: f32,
    picture_sizes: &HashMap<String, (u32, u32)>,
) -> u64 {
    let mut h = 14695981039346656037u64;
    fnv_u64(&mut h, &block.version().to_le_bytes());
    fnv_u64(&mut h, &[u8::from(plain_text_mode), u8::from(rtl)]);
    fnv_u64(&mut h, &content_w.to_bits().to_le_bytes());
    fnv_u64(&mut h, marker.as_bytes());
    // Include live decoded picture dimensions only when this block actually contains pictures.
    if !plain_text_mode && !picture_sizes.is_empty() && block.text.contains(super::OBJECT_REPLACEMENT) {
        for s in &block.spans {
            if let Some(p) = &s.style.picture {
                if let Some((w, ht)) = picture_sizes.get(&p.id) {
                    fnv_u64(&mut h, &w.to_le_bytes());
                    fnv_u64(&mut h, &ht.to_le_bytes());
                }
            }
        }
    }
    h
}

/// The fonts of the system and those Bareed brings, for one more editor. Finding
/// those of the system takes longer than laying out a draft, so it is done once.
fn editor_fonts() -> Collection {
    static FONTS: OnceLock<Mutex<Collection>> = OnceLock::new();
    FONTS
        .get_or_init(|| {
            let mut fonts = Collection::new(CollectionOptions::default());
            // Shaping and metrics are then the same on a computer without them.
            for bundled in [window_theme::NOTO_ARABIC, window_theme::ALEXANDRIA] {
                fonts.register_fonts(Blob::new(Arc::new(bundled)), None);
            }
            tracing::debug!("Editor fonts loaded");
            Mutex::new(fonts)
        })
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
}

/// Stateful Parley layout cache for a `RichDocument`.
pub struct EditorLayout {
    fcx: FontContext,
    lcx: LayoutContext<RunBrush>,
    blocks: Vec<BlockLayout>,
    viewport_width: f32,
    content_height: f32,
    /// Horizontal target coordinate preserved across vertical Up/Down cursor steps.
    preferred_x: Option<f32>,
    /// Last visual affinity used for the focus cursor.
    affinity: Affinity,
    /// Number of blocks actually shaped (cache misses) during the most recent `rebuild` (Q9).
    last_rebuilt_blocks: usize,
    /// Number of paragraph text bytes hashed during the most recent `rebuild` (0 with version keys, T7).
    last_hashed_text_bytes: usize,
}

impl Default for EditorLayout {
    fn default() -> Self {
        Self::new()
    }
}

impl EditorLayout {
    pub fn new() -> Self {
        Self {
            fcx: FontContext {
                collection: editor_fonts(),
                source_cache: Default::default(),
            },
            lcx: LayoutContext::new(),
            blocks: Vec::new(),
            viewport_width: 600.0,
            content_height: 0.0,
            preferred_x: None,
            affinity: Affinity::Downstream,
            last_rebuilt_blocks: 0,
            last_hashed_text_bytes: 0,
        }
    }

    pub fn last_rebuilt_blocks(&self) -> usize {
        self.last_rebuilt_blocks
    }

    pub fn last_hashed_text_bytes(&self) -> usize {
        self.last_hashed_text_bytes
    }

    pub fn viewport_width(&self) -> f32 {
        self.viewport_width
    }

    pub fn content_height(&self) -> f32 {
        self.content_height
    }

    pub fn clear_preferred_x(&mut self) {
        self.preferred_x = None;
    }

    /// Rebuilds the Parley layouts for all blocks in `doc` at `viewport_width`,
    /// reusing cached per-block Parley layouts for every unchanged paragraph so
    /// typing in a long draft shapes only the modified paragraph.
    pub fn rebuild(
        &mut self,
        doc: &RichDocument,
        viewport_width: f32,
        picture_sizes: &HashMap<String, (u32, u32)>,
    ) {
        self.viewport_width = viewport_width.max(120.0);
        let mut reusable: HashMap<u64, Vec<BlockLayout>> = HashMap::with_capacity(self.blocks.len());
        for bl in self.blocks.drain(..) {
            reusable.entry(bl.cache_key).or_default().push(bl);
        }
        let mut y = PAD_Y;
        let mut rebuilt_count = 0usize;
        let frames = table::frames(
            doc.blocks(),
            self.viewport_width - 2.0 * PAD_X,
            doc.default_rtl,
        );

        for (bi, block) in doc.blocks().iter().enumerate() {
            let rtl = block.resolved_rtl(table::fallback_rtl(block, doc.default_rtl));
            let frame = frames.get(bi).cloned().flatten();
            if block.kind == BlockKind::HorizontalRule {
                let hr_h = 18.0;
                self.blocks.push(BlockLayout {
                    cache_key: 0,
                    y,
                    height: hr_h,
                    own_height: hr_h,
                    content_x: PAD_X,
                    content_w: (self.viewport_width - 2.0 * PAD_X).max(40.0),
                    rtl,
                    kind: BlockKind::HorizontalRule,
                    frame: None,
                    marker: String::new(),
                    layout: Layout::default(),
                    inline_pics: Vec::new(),
                });
                y += hr_h + BLOCK_GAP;
                continue;
            }

            let indent_px = f32::from(block.indent) * INDENT_PX;
            let extra_start = match block.kind {
                BlockKind::BulletItem | BlockKind::NumberedItem => LIST_GUTTER,
                BlockKind::Quote => QUOTE_GUTTER,
                BlockKind::CodeBlock => 10.0,
                _ => 0.0,
            };
            let extra_end = if block.kind == BlockKind::CodeBlock { 10.0 } else { 0.0 };
            let (left_pad, right_pad) = if rtl {
                (PAD_X + extra_end, PAD_X + indent_px + extra_start)
            } else {
                (PAD_X + indent_px + extra_start, PAD_X + extra_end)
            };
            let (content_x, content_w) = match &frame {
                Some(f) => (PAD_X + f.x + CELL_PAD_X, (f.w - 2.0 * CELL_PAD_X).max(12.0)),
                None => (
                    left_pad,
                    (self.viewport_width - left_pad - right_pad).max(60.0),
                ),
            };

            let marker = match block.kind {
                BlockKind::BulletItem => match block.indent % 3 {
                    0 => "•".to_owned(),
                    1 => "◦".to_owned(),
                    _ => "▪".to_owned(),
                },
                BlockKind::NumberedItem => {
                    let n = doc.list_ordinal(bi).unwrap_or(1);
                    format!("{n}.")
                }
                _ => String::new(),
            };

            let cache_key = block_layout_cache_key(
                block,
                doc.plain_text_mode,
                rtl,
                &marker,
                content_w,
                picture_sizes,
            );
            if let Some(bucket) = reusable.get_mut(&cache_key) {
                if let Some(mut cached) = bucket.pop() {
                    cached.y = y;
                    cached.height = cached.own_height;
                    cached.content_x = content_x;
                    cached.content_w = content_w;
                    cached.frame = frame;
                    self.blocks.push(cached);
                    self.finish_block(&mut y);
                    continue;
                }
            }

            let (base_size, base_bold, base_mono) = match block.kind {
                BlockKind::Heading(1) => (22.0, true, false),
                BlockKind::Heading(2) => (18.0, true, false),
                BlockKind::Heading(3) => (16.0, true, false),
                BlockKind::TableHeader => (14.0, true, false),
                BlockKind::CodeBlock => (13.0, false, true),
                _ => (f32::from(DEFAULT_FONT_SIZE), false, false),
            };
            rebuilt_count += 1;

            let mut builder = self.lcx.ranged_builder(&mut self.fcx, &block.text, 1.0, true);
            let base_dir = match block.dir {
                BlockDir::Ltr => BaseDirection::Ltr,
                BlockDir::Rtl => BaseDirection::Rtl,
                BlockDir::Auto => {
                    if rtl {
                        BaseDirection::Rtl
                    } else {
                        BaseDirection::Ltr
                    }
                }
            };
            builder.set_base_direction(base_dir);
            builder.push_default(StyleProperty::FontSize(base_size));
            builder.push_default(StyleProperty::Brush(RunBrush(0)));
            if base_bold {
                builder.push_default(StyleProperty::FontWeight(FontWeight::BOLD));
            }
            if base_mono {
                builder.push_default(StyleProperty::FontFamily(FontFamily::from(
                    GenericFamily::Monospace,
                )));
            } else {
                builder.push_default(StyleProperty::FontFamily(FontFamily::from(
                    GenericFamily::SansSerif,
                )));
            }

            let mut inline_pics = Vec::new();
            if !doc.plain_text_mode {
                for (si, span) in block.spans.iter().enumerate() {
                    if let Some(pic) = &span.style.picture {
                        let (nat_w, nat_h) = picture_sizes
                            .get(&pic.id)
                            .copied()
                            .or_else(|| Some((pic.width?, pic.height?)))
                            .unwrap_or((180, 120));
                        let max_w = (content_w - 8.0).clamp(48.0, 420.0);
                        let max_h = 240.0f32;
                        let scale = (max_w / nat_w.max(1) as f32)
                            .min(max_h / nat_h.max(1) as f32)
                            .min(1.0);
                        let w = (nat_w as f32 * scale).max(32.0);
                        let h = (nat_h as f32 * scale).max(24.0);
                        let box_id = inline_pics.len() as u64;
                        inline_pics.push((span.start, pic.id.clone(), pic.alt.clone()));
                        builder.push_inline_box(InlineBox {
                            id: box_id,
                            kind: InlineBoxKind::InFlow,
                            index: span.start,
                            width: w,
                            height: h,
                            baseline: None,
                            vertical_align: VerticalAlign::BASELINE,
                        });
                        continue;
                    }
                    let range = span.start..span.end;
                    builder.push(StyleProperty::Brush(RunBrush((si + 1) as u32)), range.clone());
                    if span.style.bold {
                        builder.push(StyleProperty::FontWeight(FontWeight::BOLD), range.clone());
                    }
                    if span.style.italic {
                        builder.push(StyleProperty::FontStyle(FontStyle::Italic), range.clone());
                    }
                    if let Some(sz) = span.style.font_size {
                        builder.push(StyleProperty::FontSize(f32::from(sz)), range.clone());
                    }
                    if span.style.code {
                        builder.push(
                            StyleProperty::FontFamily(FontFamily::from(GenericFamily::Monospace)),
                            range.clone(),
                        );
                    } else if let Some(fam) = &span.style.font_family {
                        let names: Vec<FontFamilyName<'_>> = fam
                            .split(',')
                            .map(str::trim)
                            .filter(|s| !s.is_empty())
                            .map(|n| match n.to_ascii_lowercase().as_str() {
                                "serif" => FontFamilyName::Generic(GenericFamily::Serif),
                                "sans-serif" => FontFamilyName::Generic(GenericFamily::SansSerif),
                                "monospace" => FontFamilyName::Generic(GenericFamily::Monospace),
                                _ => FontFamilyName::Named(Cow::Borrowed(n)),
                            })
                            .collect();
                        if !names.is_empty() {
                            builder.push(
                                StyleProperty::FontFamily(FontFamily::List(Cow::Owned(names))),
                                range.clone(),
                            );
                        }
                    }
                }
            }

            let mut layout = builder.build(&block.text);
            layout.break_all_lines(Some(content_w));
            let align = match block.align {
                TextAlign::Start => Alignment::Start,
                TextAlign::Left => Alignment::Left,
                TextAlign::Center => Alignment::Center,
                TextAlign::Right => Alignment::Right,
                TextAlign::Justify => Alignment::Justify,
            };
            layout.align(align, AlignmentOptions::default());

            let min_line_h = (base_size * 1.4).round();
            let raw_h = layout.height();
            let code_pad = if block.kind == BlockKind::CodeBlock { 12.0 } else { 0.0 };
            let height = raw_h.max(min_line_h) + code_pad;

            self.blocks.push(BlockLayout {
                cache_key,
                y,
                height,
                own_height: height,
                content_x,
                content_w,
                rtl,
                kind: block.kind,
                frame,
                marker,
                layout,
                inline_pics,
            });
            self.finish_block(&mut y);
        }

        self.last_rebuilt_blocks = rebuilt_count;
        // Compose expands the canvas to the visible viewport. A second minimum
        // here makes even an empty body scroll when the toolbars wrap.
        self.content_height = y + PAD_Y;
    }

    /// Moves `y` below the block just added. The cells of a row stand side by
    /// side: only the last one moves it, below the tallest of them.
    fn finish_block(&mut self, y: &mut f32) {
        let Some(last) = self.blocks.last() else {
            return;
        };
        let Some(frame) = &last.frame else {
            *y += last.height + BLOCK_GAP;
            return;
        };
        if self.blocks.len() < frame.row.end {
            return;
        }
        let (row, last_row) = (frame.row.clone(), frame.last_row);
        let cells = &mut self.blocks[row];
        let height = cells.iter().map(|c| c.own_height).fold(0.0, f32::max);
        for cell in cells {
            cell.y = *y + CELL_PAD_Y;
            cell.height = height;
        }
        *y += height + 2.0 * CELL_PAD_Y + if last_row { BLOCK_GAP } else { 0.0 };
    }

    /// The cell at `x` in the row of the cell at `at`.
    fn cell_at_x(&self, at: usize, x: f32) -> usize {
        let Some(frame) = &self.blocks[at].frame else {
            return at;
        };
        let away = |i: &usize| {
            self.blocks[*i].frame.as_ref().map_or(f32::MAX, |f| {
                let left = PAD_X + f.x;
                (left - x).max(x - left - f.w).max(0.0)
            })
        };
        frame
            .row
            .clone()
            .min_by(|a, b| away(a).total_cmp(&away(b)))
            .unwrap_or(at)
    }

    // -----------------------------------------------------------------------
    // Caret geometry & Visual BiDi navigation
    // -----------------------------------------------------------------------

    /// Returns the visual caret rectangle for `pos` in document coordinates.
    pub fn caret_rect(&self, pos: DocPos) -> CaretRect {
        let Some(bl) = self.blocks.get(pos.block) else {
            return CaretRect {
                x: PAD_X,
                y: PAD_Y,
                height: 20.0,
                rtl: false,
            };
        };
        if bl.kind == BlockKind::HorizontalRule {
            return CaretRect {
                x: bl.content_x,
                y: bl.y + 2.0,
                height: bl.height - 4.0,
                rtl: bl.rtl,
            };
        }
        let code_top = if bl.kind == BlockKind::CodeBlock { 6.0 } else { 0.0 };
        if bl.layout.is_empty() {
            let x = if bl.rtl {
                bl.content_x + bl.content_w - 2.0
            } else {
                bl.content_x
            };
            return CaretRect {
                x,
                y: bl.y + code_top,
                height: (bl.height - code_top * 2.0).max(18.0),
                rtl: bl.rtl,
            };
        }
        let cursor = Cursor::from_byte_index(&bl.layout, pos.offset, self.affinity);
        let geom = cursor.geometry(&bl.layout, 2.0);
        let x = bl.content_x + geom.x0 as f32;
        let y = bl.y + code_top + geom.y0 as f32;
        let h = ((geom.y1 - geom.y0) as f32).max(16.0);
        CaretRect {
            x,
            y,
            height: h,
            rtl: bl.rtl,
        }
    }

    /// Maps a point `(x, y)` in document coordinates to the closest `DocPos`.
    pub fn hit_test(&self, x: f32, y: f32) -> DocPos {
        if self.blocks.is_empty() {
            return DocPos::new(0, 0);
        }
        let bi = self.cell_at_x(self.block_index_at_y(y), x);
        let bl = &self.blocks[bi];
        if bl.kind == BlockKind::HorizontalRule || bl.layout.is_empty() {
            return DocPos::new(bi, 0);
        }
        let code_top = if bl.kind == BlockKind::CodeBlock { 6.0 } else { 0.0 };
        let local_x = x - bl.content_x;
        let local_y = (y - bl.y - code_top).clamp(0.0, bl.layout.height());
        let cursor = Cursor::from_point(&bl.layout, local_x, local_y);
        DocPos::new(bi, cursor.index())
    }

    /// Double-click word selection at `(x, y)`.
    pub fn word_selection_at(&self, doc: &RichDocument, x: f32, y: f32) -> DocSelection {
        let pos = self.hit_test(x, y);
        let Some(bl) = self.blocks.get(pos.block) else {
            return DocSelection::collapsed(pos);
        };
        if bl.kind == BlockKind::HorizontalRule || bl.layout.is_empty() {
            return DocSelection::collapsed(pos);
        }
        let code_top = if bl.kind == BlockKind::CodeBlock { 6.0 } else { 0.0 };
        let sel = Selection::word_from_point(
            &bl.layout,
            x - bl.content_x,
            (y - bl.y - code_top).clamp(0.0, bl.layout.height()),
        );
        let r = sel.text_range();
        if r.start < r.end {
            DocSelection {
                anchor: doc.clamp_pos(DocPos::new(pos.block, r.start)),
                focus: doc.clamp_pos(DocPos::new(pos.block, r.end)),
            }
        } else {
            let mut copy = doc.clone();
            copy.select_word_at(pos);
            copy.selection
        }
    }

    /// Triple-click paragraph selection at `(x, y)`.
    pub fn block_selection_at(&self, doc: &RichDocument, x: f32, y: f32) -> DocSelection {
        let pos = self.hit_test(x, y);
        let end = doc.blocks().get(pos.block).map_or(0, |b| b.text.len());
        DocSelection {
            anchor: DocPos::new(pos.block, 0),
            focus: DocPos::new(pos.block, end),
        }
    }

    /// Moves the caret one visual cluster left (correct in LTR, RTL Arabic, and mixed bidi lines!).
    pub fn move_visual_left(&mut self, doc: &mut RichDocument, extend: bool) {
        self.move_visual_horizontal(doc, false, false, extend);
    }

    /// Moves the caret one visual cluster right (correct in LTR, RTL Arabic, and mixed bidi lines!).
    pub fn move_visual_right(&mut self, doc: &mut RichDocument, extend: bool) {
        self.move_visual_horizontal(doc, true, false, extend);
    }

    /// Moves the caret one visual word left (`Ctrl+Left`).
    pub fn move_visual_word_left(&mut self, doc: &mut RichDocument, extend: bool) {
        self.move_visual_horizontal(doc, false, true, extend);
    }

    /// Moves the caret one visual word right (`Ctrl+Right`).
    pub fn move_visual_word_right(&mut self, doc: &mut RichDocument, extend: bool) {
        self.move_visual_horizontal(doc, true, true, extend);
    }

    fn move_visual_horizontal(
        &mut self,
        doc: &mut RichDocument,
        right: bool,
        by_word: bool,
        extend: bool,
    ) {
        self.preferred_x = None;
        if !extend && !doc.selection.is_collapsed() {
            let (start, end) = doc.selection.ordered();
            let focus_rtl = self
                .blocks
                .get(doc.selection.focus.block)
                .is_some_and(|b| b.rtl);
            // Moving visually right collapses to the visually rightmost end; left to leftmost.
            let target = if right ^ focus_rtl { end } else { start };
            doc.set_selection(DocSelection::collapsed(target));
            return;
        }
        let pos = doc.selection.focus;
        let Some(bl) = self.blocks.get(pos.block) else {
            return;
        };
        if bl.kind != BlockKind::HorizontalRule && !bl.layout.is_empty() {
            let cur = Cursor::from_byte_index(&bl.layout, pos.offset, self.affinity);
            let next_cur = match (right, by_word) {
                (false, false) => cur.previous_visual(&bl.layout),
                (true, false) => cur.next_visual(&bl.layout),
                (false, true) => cur.previous_visual_word(&bl.layout),
                (true, true) => cur.next_visual_word(&bl.layout),
            };
            if next_cur.index() != cur.index() || next_cur.affinity() != cur.affinity() {
                self.affinity = next_cur.affinity();
                let target = doc.clamp_pos(DocPos::new(pos.block, next_cur.index()));
                let anchor = if extend { doc.selection.anchor } else { target };
                doc.set_selection(DocSelection {
                    anchor,
                    focus: target,
                });
                return;
            }
        }
        // Cross block boundary: in an RTL paragraph, moving visually left advances to the
        // next paragraph and moving visually right retreats to the previous paragraph.
        let forward_block = right ^ bl.rtl;
        let target = if forward_block {
            if pos.block + 1 < doc.blocks().len() {
                DocPos::new(pos.block + 1, 0)
            } else {
                pos
            }
        } else if pos.block > 0 {
            let prev = pos.block - 1;
            DocPos::new(prev, doc.blocks()[prev].text.len())
        } else {
            pos
        };
        self.affinity = Affinity::Downstream;
        let anchor = if extend { doc.selection.anchor } else { target };
        doc.set_selection(DocSelection {
            anchor,
            focus: target,
        });
    }

    /// Moves the caret vertically up (`delta = -1`) or down (`delta = 1`), preserving `preferred_x`.
    pub fn move_vertical(&mut self, doc: &mut RichDocument, down: bool, extend: bool) {
        let pos = doc.selection.focus;
        let Some(bl) = self.blocks.get(pos.block) else {
            return;
        };
        let caret = self.caret_rect(pos);
        let target_x = *self.preferred_x.get_or_insert(caret.x);

        // Try moving within the current wrapped paragraph first.
        if bl.kind != BlockKind::HorizontalRule && bl.layout.len() > 1 {
            let cur = Cursor::from_byte_index(&bl.layout, pos.offset, self.affinity);
            let geom = cur.geometry(&bl.layout, 0.0);
            let cur_y = ((geom.y0 + geom.y1) * 0.5) as f32;
            let cur_line = bl
                .layout
                .lines()
                .enumerate()
                .find(|(_, l)| {
                    cur_y >= l.metrics().block_min_coord && cur_y <= l.metrics().block_max_coord
                })
                .map(|(i, _)| i)
                .unwrap_or(0);
            if (!down && cur_line > 0) || (down && cur_line + 1 < bl.layout.len()) {
                let next_line_idx = if down { cur_line + 1 } else { cur_line - 1 };
                if let Some(line) = bl.layout.get(next_line_idx) {
                    let mid_y = (line.metrics().block_min_coord + line.metrics().block_max_coord) * 0.5;
                    let next_cur = Cursor::from_point(&bl.layout, target_x - bl.content_x, mid_y);
                    self.affinity = next_cur.affinity();
                    let target = doc.clamp_pos(DocPos::new(pos.block, next_cur.index()));
                    let anchor = if extend { doc.selection.anchor } else { target };
                    doc.set_selection(DocSelection {
                        anchor,
                        focus: target,
                    });
                    return;
                }
            }
        }

        // Cross into adjacent block at `target_x`.
        // From a cell, the row above or below.
        let row = bl
            .frame
            .as_ref()
            .map_or(pos.block..pos.block + 1, |f| f.row.clone());
        let next_bi = if down {
            if row.end < self.blocks.len() {
                self.cell_at_x(row.end, target_x)
            } else {
                // Already on the last block: jump to document end.
                let last = doc.blocks().len() - 1;
                let target = DocPos::new(last, doc.blocks()[last].text.len());
                let anchor = if extend { doc.selection.anchor } else { target };
                doc.set_selection(DocSelection {
                    anchor,
                    focus: target,
                });
                return;
            }
        } else if row.start > 0 {
            self.cell_at_x(row.start - 1, target_x)
        } else {
            let target = DocPos::new(0, 0);
            let anchor = if extend { doc.selection.anchor } else { target };
            doc.set_selection(DocSelection {
                anchor,
                focus: target,
            });
            return;
        };

        let next_bl = &self.blocks[next_bi];
        let target = if next_bl.kind == BlockKind::HorizontalRule || next_bl.layout.is_empty() {
            DocPos::new(next_bi, 0)
        } else {
            let line_idx = if down {
                0
            } else {
                next_bl.layout.len().saturating_sub(1)
            };
            if let Some(line) = next_bl.layout.get(line_idx) {
                let mid_y = (line.metrics().block_min_coord + line.metrics().block_max_coord) * 0.5;
                let cur = Cursor::from_point(&next_bl.layout, target_x - next_bl.content_x, mid_y);
                self.affinity = cur.affinity();
                doc.clamp_pos(DocPos::new(next_bi, cur.index()))
            } else {
                DocPos::new(next_bi, 0)
            }
        };
        let anchor = if extend { doc.selection.anchor } else { target };
        doc.set_selection(DocSelection {
            anchor,
            focus: target,
        });
    }

    /// Moves the caret line by line until it is `height` further up or down, or at the
    /// first or last line (`Page Up` / `Page Down`).
    pub fn move_page(&mut self, doc: &mut RichDocument, down: bool, height: f32, extend: bool) {
        let from = self.caret_rect(doc.selection.focus).y;
        // The bound is only for a layout that would go round in circles.
        for _ in 0..1000 {
            let before = doc.selection.focus;
            self.move_vertical(doc, down, extend);
            let moved = (self.caret_rect(doc.selection.focus).y - from).abs();
            if doc.selection.focus == before || moved >= height {
                return;
            }
        }
    }

    /// Moves to the visual start or end of the current wrapped line (`Home` / `End`).
    pub fn move_line_edge(&mut self, doc: &mut RichDocument, end: bool, extend: bool) {
        self.preferred_x = None;
        let pos = doc.selection.focus;
        let Some(bl) = self.blocks.get(pos.block) else {
            return;
        };
        let target = if bl.kind == BlockKind::HorizontalRule || bl.layout.is_empty() {
            DocPos::new(pos.block, 0)
        } else {
            let cur = Cursor::from_byte_index(&bl.layout, pos.offset, self.affinity);
            let sel = Selection::new(cur, cur);
            let moved = if end {
                sel.line_end(&bl.layout, false)
            } else {
                sel.line_start(&bl.layout, false)
            };
            self.affinity = moved.focus().affinity();
            doc.clamp_pos(DocPos::new(pos.block, moved.focus().index()))
        };
        let anchor = if extend { doc.selection.anchor } else { target };
        doc.set_selection(DocSelection {
            anchor,
            focus: target,
        });
    }

    // -----------------------------------------------------------------------
    // Paint list generation for Slint
    // -----------------------------------------------------------------------

    /// Builds the complete positioned paint list for rendering in Slint.
    pub fn paint(
        &self,
        doc: &RichDocument,
        misspellings: &[BlockMisspelling],
    ) -> EditorPaintList {
        self.paint_visible(doc, misspellings, f32::NEG_INFINITY, f32::INFINITY)
    }

    /// Builds the positioned paint list culled to blocks intersecting `[view_top, view_bottom]`.
    pub fn paint_visible(
        &self,
        doc: &RichDocument,
        misspellings: &[BlockMisspelling],
        view_top: f32,
        view_bottom: f32,
    ) -> EditorPaintList {
        let mut out = EditorPaintList {
            content_height: self.content_height,
            caret: self.caret_rect(doc.selection.focus),
            ..Default::default()
        };

        let (sel_start, sel_end) = doc.selection.ordered();
        let has_selection = sel_start != sel_end;
        let ime_comp = doc.ime_composition();

        for (bi, bl) in self.blocks.iter().enumerate() {
            if bl.bottom() < view_top {
                continue;
            }
            if bl.y - CELL_PAD_Y > view_bottom {
                break;
            }
            let Some(block) = doc.blocks().get(bi) else {
                continue;
            };
            out.painted_blocks += 1;
            if bl.kind == BlockKind::HorizontalRule {
                out.decor.push(PaintDecor {
                    kind: DecorKind::HorizontalRule,
                    x: bl.content_x,
                    y: bl.y + bl.height * 0.5,
                    w: bl.content_w,
                    h: 1.5,
                    text: String::new(),
                    color: None,
                    rtl: bl.rtl,
                });
                continue;
            }

            if let Some(frame) = &bl.frame {
                let mut edge = |kind, color| {
                    out.decor.push(PaintDecor {
                        kind,
                        x: PAD_X + frame.x,
                        y: bl.y - CELL_PAD_Y,
                        w: frame.w,
                        h: bl.height + 2.0 * CELL_PAD_Y,
                        text: String::new(),
                        color,
                        rtl: bl.rtl,
                    });
                };
                let bare = block.cell.is_some_and(|c| c.borderless);
                edge(
                    match (bl.kind == BlockKind::TableHeader, bare) {
                        (true, false) => DecorKind::TableHeader,
                        (true, true) => DecorKind::TableHeaderBare,
                        (false, false) => DecorKind::TableCell,
                        (false, true) => DecorKind::TableCellBare,
                    },
                    block.cell.and_then(|c| c.fill),
                );
                if doc.selection.focus.block == bi {
                    edge(DecorKind::TableFocus, None);
                }
            }

            // Block chrome: quote vertical bar, code block background, list bullet/number.
            if bl.kind == BlockKind::Quote {
                let bar_x = if bl.rtl {
                    bl.content_x + bl.content_w + 6.0
                } else {
                    bl.content_x - QUOTE_GUTTER + 4.0
                };
                out.decor.push(PaintDecor {
                    kind: DecorKind::QuoteBar,
                    x: bar_x,
                    y: bl.y,
                    w: 3.0,
                    h: bl.height,
                    text: String::new(),
                    color: None,
                    rtl: bl.rtl,
                });
            } else if bl.kind == BlockKind::CodeBlock {
                out.decor.push(PaintDecor {
                    kind: DecorKind::CodeBg,
                    x: bl.content_x - 8.0,
                    y: bl.y,
                    w: bl.content_w + 16.0,
                    h: bl.height,
                    text: String::new(),
                    color: None,
                    rtl: bl.rtl,
                });
            } else if !bl.marker.is_empty() {
                let marker_x = if bl.rtl {
                    bl.content_x + bl.content_w + 4.0
                } else {
                    bl.content_x - LIST_GUTTER
                };
                let (top, height) = bl.layout.lines().next().map_or((0.0, bl.height), |line| {
                    let m = line.metrics();
                    (m.block_min_coord, (m.block_max_coord - m.block_min_coord).max(16.0))
                });
                out.decor.push(PaintDecor {
                    kind: DecorKind::ListMarker,
                    x: marker_x,
                    y: bl.y + top,
                    w: LIST_GUTTER - 4.0,
                    h: height,
                    text: bl.marker.clone(),
                    color: None,
                    rtl: bl.rtl,
                });
            }

            let code_top = if bl.kind == BlockKind::CodeBlock { 6.0 } else { 0.0 };

            // Selection rectangles for this block.
            if has_selection && bi >= sel_start.block && bi <= sel_end.block {
                let a = if bi == sel_start.block { sel_start.offset } else { 0 };
                let b = if bi == sel_end.block {
                    sel_end.offset
                } else {
                    block.text.len()
                };
                if a < b && !bl.layout.is_empty() {
                    let c1 = Cursor::from_byte_index(&bl.layout, a, Affinity::Downstream);
                    let c2 = Cursor::from_byte_index(&bl.layout, b, Affinity::Upstream);
                    Selection::new(c1, c2).geometry_with(&bl.layout, |rect, _| {
                        let w = (rect.x1 - rect.x0) as f32;
                        let h = (rect.y1 - rect.y0) as f32;
                        if w > 0.2 && h > 0.2 {
                            out.selection_rects.push(HighlightRect {
                                x: bl.content_x + rect.x0 as f32,
                                y: bl.y + code_top + rect.y0 as f32,
                                w,
                                h,
                            });
                        }
                    });
                } else if a == b && bi < sel_end.block {
                    // Empty selected line shows a small selection indicator.
                    let x = if bl.rtl {
                        bl.content_x + bl.content_w - 8.0
                    } else {
                        bl.content_x
                    };
                    out.selection_rects.push(HighlightRect {
                        x,
                        y: bl.y + code_top,
                        w: 8.0,
                        h: (bl.height - code_top * 2.0).max(16.0),
                    });
                }
            }

            // IME preedit underline rectangles.
            if let Some((ime_b, ref range, _)) = ime_comp {
                if ime_b == bi && range.start < range.end && !bl.layout.is_empty() {
                    let c1 = Cursor::from_byte_index(&bl.layout, range.start, Affinity::Downstream);
                    let c2 = Cursor::from_byte_index(&bl.layout, range.end, Affinity::Upstream);
                    Selection::new(c1, c2).geometry_with(&bl.layout, |rect, _| {
                        out.decor.push(PaintDecor {
                            kind: DecorKind::ImePreedit,
                            x: bl.content_x + rect.x0 as f32,
                            y: bl.y + code_top + rect.y1 as f32 - 2.0,
                            w: ((rect.x1 - rect.x0) as f32).max(2.0),
                            h: 2.0,
                            text: String::new(),
                            color: None,
                            rtl: bl.rtl,
                        });
                    });
                }
            }

            // Spellcheck wavy underlines for misspellings in this block.
            for miss in misspellings.iter().filter(|m| m.block == bi) {
                if miss.start < miss.end
                    && miss.end <= block.text.len()
                    && !bl.layout.is_empty()
                {
                    let c1 = Cursor::from_byte_index(&bl.layout, miss.start, Affinity::Downstream);
                    let c2 = Cursor::from_byte_index(&bl.layout, miss.end, Affinity::Upstream);
                    Selection::new(c1, c2).geometry_with(&bl.layout, |rect, _| {
                        let rx = bl.content_x + rect.x0 as f32;
                        let ry = bl.y + code_top + rect.y0 as f32;
                        let rw = ((rect.x1 - rect.x0) as f32).max(4.0);
                        let rh = ((rect.y1 - rect.y0) as f32).max(14.0);
                        out.decor.push(PaintDecor {
                            kind: DecorKind::SpellWave,
                            x: rx,
                            y: ry + rh - 2.0,
                            w: rw,
                            h: 2.0,
                            text: String::new(),
                            color: Some(0xD13438),
                            rtl: bl.rtl,
                        });
                        out.spell_rects.push(SpellHitRect {
                            x: rx,
                            y: ry,
                            w: rw,
                            h: rh,
                            block: bi,
                            start: miss.start,
                            end: miss.end,
                            word: miss.word.clone(),
                        });
                    });
                }
            }

            // Text runs and inline pictures positioned by Parley.
            for line in bl.layout.lines() {
                let lm = line.metrics();
                let line_y = bl.y + code_top + lm.block_min_coord;
                let line_h = (lm.block_max_coord - lm.block_min_coord).max(16.0);
                let mut previous = None;
                let mut clusters = None;
                for item in line.items() {
                    match item {
                        PositionedLayoutItem::InlineBox(ibox) => {
                            if let Some((off, id, alt)) = bl.inline_pics.get(ibox.id as usize) {
                                out.pictures.push(PaintPicture {
                                    x: bl.content_x + ibox.x,
                                    y: bl.y + code_top + ibox.y,
                                    w: ibox.width,
                                    h: ibox.height,
                                    id: id.clone(),
                                    alt: alt.clone(),
                                    block: bi,
                                    offset: *off,
                                });
                            }
                        }
                        PositionedLayoutItem::GlyphRun(grun) => {
                            let run = grun.run();
                            // A shaped run can span several brushes. Consume its clusters in
                            // visual order once, retaining Parley's advances for spaces. Slint
                            // reshapes each Text independently and otherwise reorders neutral
                            // spaces at bidi boundaries (for example on either side of "10").
                            if previous.as_ref() != Some(&run.text_range()) {
                                previous = Some(run.text_range());
                                clusters = Some(run_clusters(run).into_iter().peekable());
                            }
                            let clusters = clusters.as_mut().unwrap();
                            let mut x = bl.content_x + grun.offset();
                            let mut text_x = None;
                            let mut text_end = x;
                            let mut start = run.text_range().end;
                            let mut end = run.text_range().start;
                            while let Some((cluster, _)) = clusters
                                .next_if(|(_, style)| style.is_none_or(|s| s == grun.style_index()))
                            {
                                let bytes = cluster.text_range();
                                let slice = &block.text[bytes.clone()];
                                if !slice.trim().is_empty() && !slice.starts_with(OBJECT_REPLACEMENT) {
                                    text_x.get_or_insert(x);
                                    text_end = x + cluster.advance();
                                    start = start.min(bytes.start);
                                    end = end.max(bytes.end);
                                }
                                x += cluster.advance();
                            }
                            let brush_id = grun.style().brush.0;
                            let style: InlineStyle = if doc.plain_text_mode || brush_id == 0 {
                                InlineStyle::default()
                            } else {
                                block
                                    .spans
                                    .get((brush_id - 1) as usize)
                                    .map(|s| s.style.clone())
                                    .unwrap_or_default()
                            };
                            let run_x = bl.content_x + grun.offset();
                            let run_w = grun.advance().max(1.0);
                            let run_rtl = run.is_rtl();
                            let font_size = grun.run().font_size();
                            let bold = style.bold
                                || matches!(
                                    bl.kind,
                                    BlockKind::Heading(_) | BlockKind::TableHeader
                                );
                            let code = style.code || bl.kind == BlockKind::CodeBlock;
                            let is_link = style.link.is_some();
                            let underline = style.underline || is_link;
                            let strikethrough = style.strikethrough;

                            if let Some(bg) = style.highlight {
                                out.decor.push(PaintDecor {
                                    kind: DecorKind::TextHighlight,
                                    x: run_x,
                                    y: line_y,
                                    w: run_w,
                                    h: line_h,
                                    text: String::new(),
                                    color: Some(bg),
                                    rtl: run_rtl,
                                });
                            }
                            if underline {
                                out.decor.push(PaintDecor {
                                    kind: DecorKind::Underline,
                                    x: run_x,
                                    y: bl.y + code_top + grun.baseline() + 2.0,
                                    w: run_w,
                                    h: 1.0,
                                    text: String::new(),
                                    color: if is_link { None } else { style.color },
                                    rtl: run_rtl,
                                });
                            }
                            if strikethrough {
                                out.decor.push(PaintDecor {
                                    kind: DecorKind::Strikethrough,
                                    x: run_x,
                                    y: bl.y + code_top + grun.baseline() - font_size * 0.32,
                                    w: run_w,
                                    h: 1.0,
                                    text: String::new(),
                                    color: style.color,
                                    rtl: run_rtl,
                                });
                            }

                            let Some(text_x) = text_x else { continue };
                            let display_text = preserve_arabic_joining(&block.text, start, end);
                            out.runs.push(PaintTextRun {
                                x: text_x,
                                y: line_y,
                                w: (text_end - text_x).max(1.0),
                                h: line_h,
                                text: display_text,
                                // Slint otherwise inherits the UI font, whose wider glyphs
                                // can be clipped inside the run measured by Parley.
                                font_family: {
                                    use skrifa::{string::StringId, MetadataProvider};
                                    let font = run.font();
                                    skrifa::FontRef::from_index(font.data.data(), font.index)
                                        .ok()
                                        .and_then(|face| face.localized_strings(StringId::FAMILY_NAME).english_or_first())
                                        .map(|name| name.to_string())
                                        .unwrap_or_else(|| style.font_family.unwrap_or_default())
                                },
                                font_size,
                                bold,
                                italic: style.italic,
                                underline,
                                strikethrough,
                                code,
                                is_link,
                                color: style.color,
                                highlight: style.highlight,
                                rtl: run_rtl,
                            });
                        }
                    }
                }
            }
        }

        out
    }

    fn block_index_at_y(&self, y: f32) -> usize {
        for (i, bl) in self.blocks.iter().enumerate() {
            if y < bl.bottom() {
                return i;
            }
        }
        self.blocks.len().saturating_sub(1)
    }
}

/// The clusters of `run` in visual order, each with the style its glyphs are drawn in, as
/// Parley splits a run into glyph runs: joined letters («لا», "ffi") are one glyph and take
/// the first letter's style even where a style boundary falls inside them. `None` is for
/// text without glyphs, which belongs to no glyph run and goes with whichever is being read.
fn run_clusters<'a, B: parley::Brush>(run: &parley::Run<'a, B>) -> Vec<(parley::Cluster<'a, B>, Option<u16>)> {
    let mut style = None;
    let mut out: Vec<_> = run
        .clusters()
        .map(|c| {
            if !c.is_ligature_continuation() {
                style = c.glyphs().next().map(|_| c.style_index());
            }
            (c, style)
        })
        .collect();
    if run.is_rtl() {
        out.reverse();
    }
    out
}

/// Inserts U+200D (ZWJ) at the edges of a visual run if a style boundary split
/// directly between two Arabic cursive-joining letters, so isolated Slint `Text`
/// runs keep their contextual medial/initial/final glyph shapes.
fn preserve_arabic_joining(full: &str, start: usize, end: usize) -> String {
    let slice = &full[start..end];
    let clean = slice.replace(OBJECT_REPLACEMENT, "");
    let need_leading_zwj = start > 0
        && full[..start].chars().next_back().is_some_and(is_arabic_dual_joining)
        && clean.chars().next().is_some_and(is_arabic_letter);
    let need_trailing_zwj = end < full.len()
        && clean.chars().next_back().is_some_and(is_arabic_dual_joining)
        && full[end..].chars().next().is_some_and(is_arabic_letter);
    if !need_leading_zwj && !need_trailing_zwj {
        return clean;
    }
    let mut out = String::with_capacity(clean.len() + 6);
    if need_leading_zwj {
        out.push('\u{200D}');
    }
    out.push_str(&clean);
    if need_trailing_zwj {
        out.push('\u{200D}');
    }
    out
}

fn is_arabic_letter(c: char) -> bool {
    matches!(c as u32, 0x0621..=0x064A | 0x0671..=0x06D3)
}

/// True for Arabic letters that join to the following letter (dual-joining).
/// Excludes right-joining-only letters (ا أ إ آ د ذ ر ز و ؤ ة ى).
fn is_arabic_dual_joining(c: char) -> bool {
    is_arabic_letter(c)
        && !matches!(
            c,
            'ء' | 'آ' | 'أ' | 'ؤ' | 'إ' | 'ا' | 'ة' | 'د' | 'ذ' | 'ر' | 'ز' | 'و' | 'ى' | 'ٱ'
        )
}
