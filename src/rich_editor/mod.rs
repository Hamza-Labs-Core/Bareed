//! Rich text editor engine for Bareed compose.
//!
//! Slint has no built-in rich text editor, so this module provides a complete
//! headless document model, Parley-backed bidi/Arabic layout & caret engine,
//! undo/redo history, rich clipboard import/export, IME composition state,
//! accessibility snapshots, and sanitized outgoing HTML serialization.
//!
//! Everything here is tested directly without a window.

#![allow(dead_code)]

pub mod clipboard;
pub mod html;
pub mod layout;

#[cfg(test)]
mod tests;

use crate::bidi::{first_strong_dir, TextDir};
use crate::Result;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::Arc;
use unicode_segmentation::UnicodeSegmentation;

/// Default body font size in CSS pixels.
pub const DEFAULT_FONT_SIZE: u16 = 14;
/// Allowed stepped font sizes for increase/decrease shortcuts (`Ctrl+]` / `Ctrl+[`).
pub const FONT_SIZE_STEPS: &[u16] = &[10, 12, 14, 16, 18, 20, 24, 28, 36];
/// Maximum indentation depth.
pub const MAX_INDENT: u8 = 6;
/// Maximum number of undo history entries retained per draft.
const MAX_UNDO: usize = 200;
/// Maximum retained undo history heap bytes per draft (64 MiB; always keeps at least 1 step, T7).
pub const MAX_UNDO_BYTES: usize = 64 << 20;
/// Maximum number of blocks permitted in one document.
pub const MAX_BLOCKS: usize = 10_000;
/// Maximum total UTF-8 bytes permitted in one document (4 MiB, matching released draft limit, R3).
pub const MAX_DOC_BYTES: usize = 4 << 20;
/// Maximum serialized `richDoc` JSON bytes permitted at Save & Reopen (16 MiB, T4).
pub const MAX_RICH_JSON_BYTES: usize = 16 << 20;
/// Maximum serialized outgoing HTML bytes permitted for a 4 MiB rich document (R3/T4).
pub const MAX_HTML_BYTES: usize = 16 << 20;
/// Object Replacement Character used to anchor an inline picture inside a block's text.
pub const OBJECT_REPLACEMENT: char = '\u{FFFC}';

fn next_block_ver() -> u64 {
    use std::sync::atomic::{AtomicU64, Ordering};
    static VER: AtomicU64 = AtomicU64::new(1);
    VER.fetch_add(1, Ordering::Relaxed)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BlockKind {
    #[default]
    Paragraph,
    Heading(u8),
    BulletItem,
    NumberedItem,
    Quote,
    CodeBlock,
    HorizontalRule,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TextAlign {
    #[default]
    Start,
    Left,
    Center,
    Right,
    Justify,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum BlockDir {
    #[default]
    Auto,
    Ltr,
    Rtl,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PictureSpan {
    pub id: String,
    #[serde(default)]
    pub alt: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub height: Option<u32>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InlineStyle {
    #[serde(default, skip_serializing_if = "is_false")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub italic: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub underline: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub strikethrough: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub code: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_family: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub font_size: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub highlight: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub picture: Option<PictureSpan>,
}

fn is_false(v: &bool) -> bool {
    !*v
}

impl InlineStyle {
    pub fn is_empty(&self) -> bool {
        !self.bold
            && !self.italic
            && !self.underline
            && !self.strikethrough
            && !self.code
            && self.font_family.is_none()
            && self.font_size.is_none()
            && self.color.is_none()
            && self.highlight.is_none()
            && self.link.is_none()
            && self.picture.is_none()
    }

    /// Style without any picture attachment (suitable for newly typed text).
    pub fn for_typing(&self) -> Self {
        let mut s = self.clone();
        s.picture = None;
        s
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TextSpan {
    pub start: usize,
    pub end: usize,
    pub style: InlineStyle,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Block {
    #[serde(default)]
    pub kind: BlockKind,
    #[serde(default)]
    pub align: TextAlign,
    #[serde(default)]
    pub dir: BlockDir,
    #[serde(default)]
    pub indent: u8,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub spans: Vec<TextSpan>,
    /// Monotonic per-block mutation version used by O(1) layout caching and
    /// copy-on-write undo snapshots without hashing or comparing untouched text (T7).
    #[serde(skip, default = "next_block_ver")]
    version: u64,
}

impl Default for Block {
    fn default() -> Self {
        Self {
            kind: BlockKind::default(),
            align: TextAlign::default(),
            dir: BlockDir::default(),
            indent: 0,
            text: String::new(),
            spans: Vec::new(),
            version: next_block_ver(),
        }
    }
}

impl PartialEq for Block {
    fn eq(&self, other: &Self) -> bool {
        self.kind == other.kind
            && self.align == other.align
            && self.dir == other.dir
            && self.indent == other.indent
            && self.text == other.text
            && self.spans == other.spans
    }
}

impl Eq for Block {}

impl Block {
    pub fn paragraph(text: impl Into<String>) -> Self {
        Self {
            kind: BlockKind::Paragraph,
            text: text.into(),
            ..Default::default()
        }
    }

    #[inline]
    pub(crate) fn version(&self) -> u64 {
        self.version
    }

    #[inline]
    pub(crate) fn touch(&mut self) {
        self.version = next_block_ver();
    }

    #[inline]
    pub(crate) fn approx_heap_bytes(&self) -> usize {
        let span_strings: usize = self
            .spans
            .iter()
            .map(|s| {
                s.style.font_family.as_deref().map_or(0, str::len)
                    + s.style.link.as_deref().map_or(0, str::len)
                    + s.style
                        .picture
                        .as_ref()
                        .map_or(0, |p| p.id.len() + p.alt.len())
            })
            .sum();
        self.text.len()
            + self.spans.len().saturating_mul(std::mem::size_of::<TextSpan>())
            + span_strings
            + std::mem::size_of::<Block>()
    }

    pub fn resolved_rtl(&self, fallback_rtl: bool) -> bool {
        match self.dir {
            BlockDir::Ltr => false,
            BlockDir::Rtl => true,
            BlockDir::Auto => match first_strong_dir(&self.text) {
                TextDir::Rtl => true,
                TextDir::Ltr => false,
                TextDir::Neutral => fallback_rtl,
            },
        }
    }

    /// Returns the inline style at byte offset `offset`. When `inside` is true
    /// (for the start of a non-collapsed selection), probes the character starting
    /// at `offset`; otherwise probes the preceding character at a collapsed caret.
    pub fn style_at(&self, offset: usize) -> InlineStyle {
        self.style_at_probe(offset, false)
    }

    pub fn style_at_probe(&self, offset: usize, inside: bool) -> InlineStyle {
        if self.text.is_empty() {
            return InlineStyle::default();
        }
        let probe = if inside {
            offset.min(prev_char_boundary(&self.text, self.text.len()))
        } else if offset > 0 {
            prev_char_boundary(&self.text, offset.min(self.text.len()))
        } else {
            0
        };
        for span in &self.spans {
            if span.start <= probe && probe < span.end {
                return span.style.for_typing();
            }
        }
        InlineStyle::default()
    }

    /// Normalizes spans: clamps to valid char boundaries, removes empty/default spans,
    /// ensures non-overlapping sorted ranges, and merges adjacent spans with equal style.
    pub fn normalize_spans(&mut self) {
        let len = self.text.len();
        let mut cuts = Vec::with_capacity(self.spans.len() * 2 + 2);
        cuts.push(0);
        cuts.push(len);
        let valid: Vec<TextSpan> = self
            .spans
            .drain(..)
            .filter_map(|mut s| {
                if s.start >= len || s.start >= s.end {
                    return None;
                }
                s.end = s.end.min(len);
                if !self.text.is_char_boundary(s.start) || !self.text.is_char_boundary(s.end) {
                    return None;
                }
                if s.style.is_empty() {
                    return None;
                }
                if s.style.picture.is_some() {
                    // Picture spans must match an Object Replacement Character.
                    if self.text.get(s.start..s.end) != Some("\u{FFFC}") {
                        return None;
                    }
                }
                cuts.push(s.start);
                cuts.push(s.end);
                Some(s)
            })
            .collect();
        if valid.is_empty() {
            self.touch();
            return;
        }
        cuts.sort_unstable();
        cuts.dedup();
        let mut out: Vec<TextSpan> = Vec::new();
        for pair in cuts.windows(2) {
            let (start, end) = (pair[0], pair[1]);
            if start >= end {
                continue;
            }
            // Later span wins for conflicting properties; combine non-empty spans covering this slice.
            let mut merged: Option<InlineStyle> = None;
            for s in &valid {
                if s.start <= start && s.end >= end {
                    merged = Some(s.style.clone());
                }
            }
            let Some(style) = merged else { continue };
            if style.is_empty() {
                continue;
            }
            if let Some(last) = out.last_mut() {
                if last.end == start && last.style == style && style.picture.is_none() {
                    last.end = end;
                    continue;
                }
            }
            out.push(TextSpan { start, end, style });
        }
        self.spans = out;
        self.touch();
    }

    /// Applies `f` to every sub-slice of `range` within this block.
    pub fn map_style(&mut self, range: std::ops::Range<usize>, mut f: impl FnMut(&mut InlineStyle)) {
        let start = range.start.min(self.text.len());
        let end = range.end.min(self.text.len());
        if start >= end || !self.text.is_char_boundary(start) || !self.text.is_char_boundary(end) {
            return;
        }
        let mut cuts = vec![0, self.text.len(), start, end];
        for s in &self.spans {
            cuts.push(s.start);
            cuts.push(s.end);
        }
        cuts.sort_unstable();
        cuts.dedup();
        let old = std::mem::take(&mut self.spans);
        let mut next = Vec::new();
        for pair in cuts.windows(2) {
            let (a, b) = (pair[0], pair[1]);
            if a >= b {
                continue;
            }
            let mut style = old
                .iter()
                .find(|s| s.start <= a && s.end >= b)
                .map(|s| s.style.clone())
                .unwrap_or_default();
            if a >= start && b <= end && style.picture.is_none() {
                f(&mut style);
            }
            if !style.is_empty() {
                next.push(TextSpan {
                    start: a,
                    end: b,
                    style,
                });
            }
        }
        self.spans = next;
        self.normalize_spans();
    }

    /// Inserts `text` with `style` at byte offset `at`.
    pub fn insert_styled(&mut self, at: usize, text: &str, style: InlineStyle) {
        if text.is_empty() {
            return;
        }
        let at = clamp_char_boundary(&self.text, at);
        let delta = text.len();
        self.text.insert_str(at, text);
        let mut next = Vec::with_capacity(self.spans.len() + 2);
        for s in self.spans.drain(..) {
            if s.end <= at {
                next.push(s);
            } else if s.start >= at {
                next.push(TextSpan {
                    start: s.start + delta,
                    end: s.end + delta,
                    style: s.style,
                });
            } else {
                // Split span around the insertion point.
                next.push(TextSpan {
                    start: s.start,
                    end: at,
                    style: s.style.clone(),
                });
                next.push(TextSpan {
                    start: at + delta,
                    end: s.end + delta,
                    style: s.style,
                });
            }
        }
        if !style.is_empty() {
            next.push(TextSpan {
                start: at,
                end: at + delta,
                style,
            });
        }
        self.spans = next;
        self.normalize_spans();
    }

    /// Deletes byte range `start..end` and adjusts span offsets.
    pub fn delete_range(&mut self, start: usize, end: usize) {
        let start = clamp_char_boundary(&self.text, start);
        let end = clamp_char_boundary(&self.text, end);
        if start >= end {
            return;
        }
        let removed = end - start;
        self.text.replace_range(start..end, "");
        let mut next = Vec::with_capacity(self.spans.len());
        for s in self.spans.drain(..) {
            if s.end <= start {
                next.push(s);
            } else if s.start >= end {
                next.push(TextSpan {
                    start: s.start - removed,
                    end: s.end - removed,
                    style: s.style,
                });
            } else {
                let ns = s.start.min(start);
                let ne = if s.end > end {
                    start + (s.end - end)
                } else {
                    start
                };
                if ns < ne && s.style.picture.is_none() {
                    next.push(TextSpan {
                        start: ns,
                        end: ne,
                        style: s.style,
                    });
                }
            }
        }
        self.spans = next;
        self.normalize_spans();
    }

    /// Extracts a sliced clone of `start..end` as a new `Block` keeping metadata and spans.
    pub fn slice(&self, start: usize, end: usize) -> Block {
        let start = clamp_char_boundary(&self.text, start);
        let end = clamp_char_boundary(&self.text, end);
        let text = if start < end {
            self.text[start..end].to_owned()
        } else {
            String::new()
        };
        let mut spans = Vec::new();
        for s in &self.spans {
            let a = s.start.max(start);
            let b = s.end.min(end);
            if a < b {
                spans.push(TextSpan {
                    start: a - start,
                    end: b - start,
                    style: s.style.clone(),
                });
            }
        }
        let mut out = Block {
            kind: self.kind,
            align: self.align,
            dir: self.dir,
            indent: self.indent,
            text,
            spans,
            version: next_block_ver(),
        };
        out.normalize_spans();
        out
    }

    /// Appends another block's text and spans onto this block.
    pub fn append_block(&mut self, other: &Block) {
        let base = self.text.len();
        self.text.push_str(&other.text);
        for s in &other.spans {
            self.spans.push(TextSpan {
                start: s.start + base,
                end: s.end + base,
                style: s.style.clone(),
            });
        }
        self.normalize_spans();
    }
}

/// Logical position inside a `RichDocument`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct DocPos {
    pub block: usize,
    pub offset: usize,
}

impl DocPos {
    pub const fn new(block: usize, offset: usize) -> Self {
        Self { block, offset }
    }
}

/// Document selection with `anchor` (fixed end) and `focus` (caret end).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DocSelection {
    pub anchor: DocPos,
    pub focus: DocPos,
}

impl DocSelection {
    pub const fn collapsed(pos: DocPos) -> Self {
        Self {
            anchor: pos,
            focus: pos,
        }
    }

    pub fn is_collapsed(&self) -> bool {
        self.anchor == self.focus
    }

    pub fn ordered(&self) -> (DocPos, DocPos) {
        if self.anchor <= self.focus {
            (self.anchor, self.focus)
        } else {
            (self.focus, self.anchor)
        }
    }
}

/// Active formatting state at the caret/selection for toolbar reflection.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ActiveFormat {
    pub bold: bool,
    pub italic: bool,
    pub underline: bool,
    pub strikethrough: bool,
    pub code: bool,
    pub font_family: String,
    pub font_size: u16,
    pub color: Option<u32>,
    pub highlight: Option<u32>,
    pub link: String,
    pub kind: BlockKind,
    pub align: TextAlign,
    pub dir: BlockDir,
    pub indent: u8,
    pub can_undo: bool,
    pub can_redo: bool,
    pub plain_text_mode: bool,
}

/// Accessibility state exported to screen readers and platform accessibility bridges.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AccessibleSnapshot {
    pub value: String,
    pub anchor_byte: usize,
    pub focus_byte: usize,
    pub word_count: usize,
    pub char_count: usize,
    pub active_format_summary: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum UndoBlocks {
    /// Compact range diff: `blocks[start..start + after_len]` replaced `before_blocks`.
    /// Editing 1 paragraph in a long quoted reply stores ONLY that 1 block instead of
    /// copying the entire document per keystroke (X4).
    Patch {
        start: usize,
        after_len: usize,
        before_blocks: Vec<Arc<Block>>,
    },
    /// Full-document snapshot fallback (used only for synthetic oversized-redo tests).
    #[cfg_attr(not(test), allow(dead_code))]
    Full(Vec<Arc<Block>>),
}

impl UndoBlocks {
    fn arc_slice(&self) -> &[Arc<Block>] {
        match self {
            Self::Patch { before_blocks, .. } | Self::Full(before_blocks) => before_blocks,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct DocumentState {
    blocks: UndoBlocks,
    selection: DocSelection,
    plain_text_mode: bool,
    total_text_bytes: usize,
    total_blocks: usize,
}

/// Lightweight text-only snapshot of one block for background spell checking
/// (avoids cloning undo/redo history or rich formatting structures).
#[derive(Clone, Debug)]
pub struct SpellBlockSnapshot {
    pub block: usize,
    pub text: String,
    pub skip_ranges: Vec<(usize, usize)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum EditGroup {
    None,
    TypingWord,
    Deleting,
}

#[derive(Clone, Debug)]
struct ImeState {
    /// Start block index of the pre-composition slice replaced by the active composition.
    start_block: usize,
    /// Number of blocks currently occupied in `self.blocks` starting at `start_block`
    /// (normally 1; 2 if composition started on a HorizontalRule).
    cur_len: usize,
    /// Only the pre-composition blocks in `start_block..start_block + pre_blocks.len()`,
    /// avoiding a full-document snapshot when starting IME in a long quoted reply (X4).
    pre_blocks: Vec<Arc<Block>>,
    pre_selection: DocSelection,
    pre_total_text_bytes: usize,
    pre_total_blocks: usize,
    anchor: DocPos,
    text: String,
    cursor_range: Option<(usize, usize)>,
}

impl ImeState {
    /// Looks up block `idx` in the pre-composition document in O(1) without cloning.
    fn pre_block<'a>(&'a self, cur: &'a [Block], idx: usize) -> Option<&'a Block> {
        if idx < self.start_block {
            cur.get(idx)
        } else if idx < self.start_block + self.pre_blocks.len() {
            self.pre_blocks.get(idx - self.start_block).map(Arc::as_ref)
        } else {
            let tail_offset = idx - (self.start_block + self.pre_blocks.len());
            cur.get(self.start_block + self.cur_len + tail_offset)
        }
    }
}

/// Snapshot of post-selection-delete document geometry used by the unified
/// projected-size gate before mutating `RichDocument` (R4 & R6 & T10).
#[derive(Clone, Copy, Debug)]
pub(super) struct PostDeleteGeometry {
    pub blocks_after_del: usize,
    pub bytes_after_del: usize,
    pub start_kind: BlockKind,
    pub caret_is_hr: bool,
    pub before_len: usize,
    pub after_len: usize,
    pub next_after_del_is_hr_or_end: bool,
}

/// Full rich-text document with selection, undo/redo, IME composition, and formatting APIs.
/// `blocks` is private so every document mutation passes through this module's single
/// checked commit path (T5 & T7).
#[derive(Clone, Debug)]
pub struct RichDocument {
    blocks: Vec<Block>,
    /// Cached sum of `b.text.len()` across `self.blocks` so `total_bytes()` is O(1) (T7).
    cached_text_bytes: usize,
    pub selection: DocSelection,
    pub pending_style: Option<InlineStyle>,
    pub plain_text_mode: bool,
    pub default_rtl: bool,
    undo_stack: VecDeque<DocumentState>,
    redo_stack: VecDeque<DocumentState>,
    /// Reference-counted unique block heap bytes in `undo_stack` keyed by `Block::version`,
    /// maintained incrementally in O(changed blocks) on push, eviction, undo, and redo (X4).
    undo_block_refs: HashMap<u64, (usize, usize)>,
    undo_unique_block_bytes: usize,
    undo_slot_bytes: usize,
    /// Exact total retained heap bytes across `undo_stack` (capped at `MAX_UNDO_BYTES`, T7/X4).
    undo_retained_bytes: usize,
    last_snapshot_cloned_blocks: usize,
    last_undo_touched_blocks: usize,
    total_blocks_cloned: usize,
    last_group: EditGroup,
    ime: Option<ImeState>,
    revision: u64,
    /// True when loaded from a legacy draft that has not yet been edited in the rich editor.
    pub legacy_unmodified: bool,
}

impl Default for RichDocument {
    fn default() -> Self {
        Self::new()
    }
}

impl RichDocument {
    pub fn new() -> Self {
        Self {
            blocks: vec![Block::default()],
            cached_text_bytes: 0,
            selection: DocSelection::default(),
            pending_style: None,
            plain_text_mode: false,
            default_rtl: false,
            undo_stack: VecDeque::new(),
            redo_stack: VecDeque::new(),
            undo_block_refs: HashMap::new(),
            undo_unique_block_bytes: 0,
            undo_slot_bytes: 0,
            undo_retained_bytes: 0,
            last_snapshot_cloned_blocks: 0,
            last_undo_touched_blocks: 0,
            total_blocks_cloned: 0,
            last_group: EditGroup::None,
            ime: None,
            revision: 0,
            legacy_unmodified: false,
        }
    }

    pub fn from_plain_text(text: &str) -> Self {
        let mut doc = Self::new();
        let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
        let blocks: Vec<Block> = normalized.split('\n').map(Block::paragraph).collect();
        doc.set_loaded_blocks(blocks);
        doc.selection = DocSelection::collapsed(DocPos::new(0, 0));
        doc
    }

    /// Read-only view of all blocks in the document (T5: external code cannot bypass commit checks).
    #[inline]
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// Read-only view of a single block by index.
    #[inline]
    pub fn block(&self, idx: usize) -> Option<&Block> {
        self.blocks.get(idx)
    }

    /// Installs newly loaded/deserialized blocks (used by `html.rs` on draft open)
    /// and synchronizes `cached_text_bytes`.
    pub(super) fn set_loaded_blocks(&mut self, mut blocks: Vec<Block>) {
        if blocks.is_empty() {
            blocks.push(Block::default());
        }
        self.cached_text_bytes = blocks.iter().map(|b| b.text.len()).sum();
        self.blocks = blocks;
    }

    /// Mutable access for legacy draft span hydration inside `html.rs` immediately after open,
    /// keeping `cached_text_bytes` synchronized when done.
    pub(super) fn with_loaded_blocks_mut(&mut self, f: impl FnOnce(&mut Vec<Block>)) {
        f(&mut self.blocks);
        if self.blocks.is_empty() {
            self.blocks.push(Block::default());
        }
        self.cached_text_bytes = self.blocks.iter().map(|b| b.text.len()).sum();
    }

    /// Asserts structural and byte-cache invariants on `self` (X1).
    fn assert_invariants(&self) {
        let exact_text_bytes: usize = self.blocks.iter().map(|b| b.text.len()).sum();
        debug_assert_eq!(
            self.cached_text_bytes, exact_text_bytes,
            "X1: cached_text_bytes ({}) != full recount ({exact_text_bytes})",
            self.cached_text_bytes
        );
        debug_assert!(
            Self::check_projected_size(self.blocks.len(), self.total_bytes()).is_ok(),
            "document exceeded projected size limit"
        );
        for b in &self.blocks {
            if b.kind == BlockKind::HorizontalRule {
                debug_assert!(
                    b.text.is_empty() && b.spans.is_empty(),
                    "X1: HorizontalRule block must hold no text or spans"
                );
            }
            for s in &b.spans {
                if s.style.picture.is_some() {
                    debug_assert!(
                        b.text.get(s.start..s.end) == Some("\u{FFFC}"),
                        "X1: picture span must anchor strictly to U+FFFC"
                    );
                }
            }
        }
    }

    /// Single checked commit choke-point for every edit that mutates document blocks (T5 & T10):
    /// 1. Validates `(projected_blocks, projected_bytes)` BEFORE touching IME or state (T10).
    /// 2. Only when valid, cancels any active IME (restoring pre-composition state in O(1)),
    ///    records a compact block-range undo patch (bounded by `MAX_UNDO_BYTES`), runs `apply`,
    ///    updates `cached_text_bytes` and `revision`, enforces divider/picture-only block
    ///    invariants (X1), and asserts the size & byte-cache invariants.
    pub(super) fn commit_checked_edit<R>(
        &mut self,
        projected_blocks: usize,
        projected_bytes: usize,
        group: EditGroup,
        apply: impl FnOnce(&mut Vec<Block>, &mut DocSelection) -> (R, isize),
    ) -> std::result::Result<R, &'static str> {
        self.commit_checked_edit_range(None, projected_blocks, projected_bytes, group, apply)
    }

    fn commit_checked_edit_range<R>(
        &mut self,
        explicit_range: Option<std::ops::Range<usize>>,
        projected_blocks: usize,
        projected_bytes: usize,
        group: EditGroup,
        apply: impl FnOnce(&mut Vec<Block>, &mut DocSelection) -> (R, isize),
    ) -> std::result::Result<R, &'static str> {
        Self::check_projected_size(projected_blocks, projected_bytes)?;
        if self.ime.is_some() {
            self.ime_cancel();
        }
        let range = explicit_range.unwrap_or_else(|| {
            let (start, end) = self.selection.ordered();
            let last = end.block.min(self.blocks.len().saturating_sub(1));
            start.block.min(last)..last + 1
        });
        let edit_start = range.start;
        let out = self.with_undo_patch(range, group, |doc| {
            let (out, text_delta) = apply(&mut doc.blocks, &mut doc.selection);
            doc.cached_text_bytes = if text_delta >= 0 {
                doc.cached_text_bytes.saturating_add(text_delta as usize)
            } else {
                doc.cached_text_bytes.saturating_sub(text_delta.unsigned_abs())
            };
            out
        });
        // X1: Enforce that any touched divider (HorizontalRule) block retains no text or spans.
        let check_end = self
            .undo_stack
            .back()
            .and_then(|s| match &s.blocks {
                UndoBlocks::Patch { start, after_len, .. } if *start == edit_start => {
                    Some(start.saturating_add(*after_len).min(self.blocks.len()))
                }
                _ => None,
            })
            .unwrap_or_else(|| (edit_start + 1).min(self.blocks.len()));
        let check_start = edit_start.min(self.blocks.len());
        for b in &mut self.blocks[check_start..check_end] {
            if b.kind == BlockKind::HorizontalRule && (!b.text.is_empty() || !b.spans.is_empty()) {
                debug_assert!(
                    false,
                    "X1 invariant violated: HorizontalRule block must hold no text or spans"
                );
                self.cached_text_bytes = self.cached_text_bytes.saturating_sub(b.text.len());
                b.text.clear();
                b.spans.clear();
                b.touch();
            }
        }
        self.pending_style = None;
        self.revision = self.revision.wrapping_add(1);
        self.assert_invariants();
        Ok(out)
    }

    /// Exposes `delete_selection_raw` to `clipboard.rs` while keeping `blocks` private.
    pub(super) fn delete_selection_in_blocks(
        blocks: &mut Vec<Block>,
        selection: &mut DocSelection,
    ) -> (DocPos, usize) {
        if selection.is_collapsed() {
            return (selection.focus, 0);
        }
        let (start, end) = selection.ordered();
        let removed_text_bytes = if start.block == end.block {
            let del = end.offset.saturating_sub(start.offset);
            blocks[start.block].delete_range(start.offset, end.offset);
            del
        } else {
            let start_tail = blocks[start.block].text.len().saturating_sub(start.offset);
            let mut mid_bytes = 0usize;
            for b in &blocks[start.block + 1..end.block] {
                mid_bytes += b.text.len();
            }
            let tail = blocks[end.block].slice(end.offset, blocks[end.block].text.len());
            if blocks[start.block].kind == BlockKind::HorizontalRule {
                // X1: Never append surviving paragraph text onto a divider block;
                // replace the divider with the surviving normal text block (or keep
                // an empty divider if the selection also ended on a divider).
                blocks.drain(start.block + 1..=end.block);
                if tail.kind == BlockKind::HorizontalRule {
                    blocks[start.block] = Block {
                        kind: BlockKind::HorizontalRule,
                        ..Block::default()
                    };
                } else {
                    let mut kept = tail;
                    kept.touch();
                    blocks[start.block] = kept;
                }
            } else {
                let cur_len = blocks[start.block].text.len();
                blocks[start.block].delete_range(start.offset, cur_len);
                blocks.drain(start.block + 1..=end.block);
                if tail.kind != BlockKind::HorizontalRule {
                    blocks[start.block].append_block(&tail);
                }
            }
            start_tail + mid_bytes + end.offset
        };
        *selection = DocSelection::collapsed(start);
        (start, removed_text_bytes)
    }

    pub fn revision(&self) -> u64 {
        self.revision
    }

    pub fn can_undo(&self) -> bool {
        !self.undo_stack.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.redo_stack.is_empty()
    }

    pub fn is_composing(&self) -> bool {
        self.ime.is_some()
    }

    /// Returns the active IME composition byte range `(block, start..end)` and inner cursor range, if any.
    #[allow(clippy::type_complexity)]
    pub fn ime_composition(&self) -> Option<(usize, std::ops::Range<usize>, Option<(usize, usize)>)> {
        let ime = self.ime.as_ref()?;
        let start = ime.anchor.offset;
        let end = start + ime.text.len();
        Some((ime.anchor.block, start..end, ime.cursor_range))
    }

    /// Exact document byte count: sum of all block UTF-8 text lengths plus one
    /// `\n` separator byte between adjacent blocks (R3/R4/R6).
    pub fn blocks_total_bytes(blocks: &[Block]) -> usize {
        let text_bytes: usize = blocks.iter().map(|b| b.text.len()).sum();
        text_bytes.saturating_add(blocks.len().saturating_sub(1))
    }

    /// Single unified projected-size gate enforced before every edit that can grow
    /// the document (typing, Enter, divider, paste, picture, link, list/block ops,
    /// drop, undo/redo, signature insertion) (R4 & R6).
    pub fn check_projected_size(
        resulting_blocks: usize,
        resulting_bytes: usize,
    ) -> std::result::Result<(), &'static str> {
        if resulting_blocks > MAX_BLOCKS {
            return Err("This message has reached the maximum paragraph limit.");
        }
        if resulting_bytes > MAX_DOC_BYTES {
            return Err("This message is too large.");
        }
        Ok(())
    }

    /// O(1) total document byte count (cached text bytes + inter-block `\n` separators, T7).
    #[inline]
    pub fn total_bytes(&self) -> usize {
        self.cached_text_bytes
            .saturating_add(self.blocks.len().saturating_sub(1))
    }

    /// Computes exact post-selection-delete geometry WITHOUT mutating `self` and
    /// WITHOUT cancelling active IME composition (reads compact `ime` pre-composition slice)
    /// so refused edits preserve active Arabic/CJK IME preedit text (T10 & X4).
    pub(super) fn post_delete_geometry(&self) -> PostDeleteGeometry {
        if let Some(ime) = &self.ime {
            let (start, end) = ime.pre_selection.ordered();
            let sel_block_span = end.block.saturating_sub(start.block);
            let start_block = ime.pre_block(&self.blocks, start.block).unwrap();
            let end_block = ime.pre_block(&self.blocks, end.block).unwrap();
            let sel_bytes = if ime.pre_selection.is_collapsed() {
                0
            } else if start.block == end.block {
                end.offset.saturating_sub(start.offset)
            } else {
                let mut total = start_block.text.len().saturating_sub(start.offset) + 1;
                for bi in start.block + 1..end.block {
                    if let Some(b) = ime.pre_block(&self.blocks, bi) {
                        total += b.text.len() + 1;
                    }
                }
                total + end.offset
            };
            let pre_total_bytes = ime
                .pre_total_text_bytes
                .saturating_add(ime.pre_total_blocks.saturating_sub(1));
            let blocks_after_del = ime.pre_total_blocks.saturating_sub(sel_block_span);
            let bytes_after_del = pre_total_bytes.saturating_sub(sel_bytes);
            // X1: when a cross-block selection starts on a divider, deletion replaces the
            // divider with the tail of `end.block`, so the resulting block has `end.block`'s kind.
            let start_kind = if start.block != end.block
                && start_block.kind == BlockKind::HorizontalRule
            {
                end_block.kind
            } else {
                start_block.kind
            };
            let caret_is_hr = start_kind == BlockKind::HorizontalRule;
            let before_len = start.offset;
            let after_len = end_block.text.len().saturating_sub(end.offset);
            let next_after_del_is_hr_or_end = end.block + 1 >= ime.pre_total_blocks
                || ime
                    .pre_block(&self.blocks, end.block + 1)
                    .is_none_or(|b| b.kind == BlockKind::HorizontalRule);
            return PostDeleteGeometry {
                blocks_after_del,
                bytes_after_del,
                start_kind,
                caret_is_hr,
                before_len,
                after_len,
                next_after_del_is_hr_or_end,
            };
        }
        let (start, end) = self.selection.ordered();
        let blocks_after_del = self.blocks.len().saturating_sub(self.selected_block_span());
        let bytes_after_del = self.total_bytes().saturating_sub(self.selected_bytes());
        let start_kind = if start.block != end.block
            && self.blocks[start.block].kind == BlockKind::HorizontalRule
        {
            self.blocks[end.block].kind
        } else {
            self.blocks[start.block].kind
        };
        let caret_is_hr = start_kind == BlockKind::HorizontalRule;
        let before_len = start.offset;
        let after_len = self.blocks[end.block].text.len().saturating_sub(end.offset);
        let next_after_del_is_hr_or_end = end.block + 1 >= self.blocks.len()
            || self.blocks[end.block + 1].kind == BlockKind::HorizontalRule;
        PostDeleteGeometry {
            blocks_after_del,
            bytes_after_del,
            start_kind,
            caret_is_hr,
            before_len,
            after_len,
            next_after_del_is_hr_or_end,
        }
    }

    /// UTF-8 byte length currently covered by the active selection.
    pub fn selected_bytes(&self) -> usize {
        if self.selection.is_collapsed() {
            return 0;
        }
        let (start, end) = self.selection.ordered();
        if start.block == end.block {
            return end.offset.saturating_sub(start.offset);
        }
        let mut total = self.blocks[start.block].text.len().saturating_sub(start.offset) + 1;
        for b in &self.blocks[start.block + 1..end.block] {
            total += b.text.len() + 1;
        }
        total + end.offset
    }

    /// Number of whole blocks that would be collapsed when deleting the active selection.
    pub fn selected_block_span(&self) -> usize {
        let (start, end) = self.selection.ordered();
        end.block.saturating_sub(start.block)
    }

    /// All picture IDs currently referenced by the document OR any undo/redo/IME snapshot.
    pub fn all_reachable_picture_ids(&self) -> HashSet<String> {
        let mut ids = HashSet::new();
        for b in &self.blocks {
            for s in &b.spans {
                if let Some(p) = &s.style.picture {
                    ids.insert(p.id.clone());
                }
            }
        }
        for st in self.undo_stack.iter().chain(self.redo_stack.iter()) {
            for b in st.blocks.arc_slice() {
                for s in &b.spans {
                    if let Some(p) = &s.style.picture {
                        ids.insert(p.id.clone());
                    }
                }
            }
        }
        if let Some(ime) = &self.ime {
            for b in &ime.pre_blocks {
                for s in &b.spans {
                    if let Some(p) = &s.style.picture {
                        ids.insert(p.id.clone());
                    }
                }
            }
        }
        ids
    }

    pub fn is_empty(&self) -> bool {
        self.blocks.len() == 1
            && self.blocks[0].kind == BlockKind::Paragraph
            && self.blocks[0].text.trim().is_empty()
            && self.blocks[0].spans.is_empty()
    }

    /// Returns the committed blocks, excluding any in-progress uncommitted IME
    /// preedit composition so autosave/save/send never persist cancelled IME text.
    pub fn committed_blocks(&self) -> Vec<Block> {
        match &self.ime {
            Some(ime) => {
                let mut out = Vec::with_capacity(ime.pre_total_blocks);
                out.extend_from_slice(&self.blocks[..ime.start_block]);
                out.extend(ime.pre_blocks.iter().map(|b| (**b).clone()));
                out.extend_from_slice(&self.blocks[ime.start_block + ime.cur_len..]);
                out
            }
            None => self.blocks.clone(),
        }
    }

    /// Extracts a lightweight text snapshot for background spell checking without
    /// cloning undo/redo history or full rich-style metadata.
    pub fn spell_snapshot(&self) -> Vec<SpellBlockSnapshot> {
        let map_block = |(bi, b): (usize, &Block)| {
            (!matches!(b.kind, BlockKind::CodeBlock | BlockKind::HorizontalRule)
                && !b.text.is_empty())
            .then(|| SpellBlockSnapshot {
                block: bi,
                text: b.text.clone(),
                skip_ranges: b
                    .spans
                    .iter()
                    .filter(|s| s.style.code || s.style.link.is_some() || s.style.picture.is_some())
                    .map(|s| (s.start, s.end))
                    .collect(),
            })
        };
        match &self.ime {
            Some(ime) => (0..ime.pre_total_blocks)
                .filter_map(|i| ime.pre_block(&self.blocks, i).and_then(|b| map_block((i, b))))
                .collect(),
            None => self
                .blocks
                .iter()
                .enumerate()
                .filter_map(map_block)
                .collect(),
        }
    }

    /// Recounts exact retained heap memory across `undo_stack`, counting each unique
    /// shared `Arc<Block>` once (including span style strings) plus per-snapshot Vec pointers.
    #[cfg(test)]
    fn recount_undo_retained_bytes(&self) -> usize {
        let mut seen: HashSet<u64> = HashSet::new();
        let mut total = 0usize;
        for snap in &self.undo_stack {
            let slice = snap.blocks.arc_slice();
            total = total.saturating_add(slice.len().saturating_mul(std::mem::size_of::<Arc<Block>>()));
            for b in slice {
                if seen.insert(b.version) {
                    total = total.saturating_add(b.approx_heap_bytes());
                }
            }
        }
        total
    }

    /// Incrementally accounts for `state` entering `undo_stack` in O(changed blocks) (X4).
    fn track_undo_state(&mut self, state: &DocumentState) -> usize {
        let slice = state.blocks.arc_slice();
        self.undo_slot_bytes = self
            .undo_slot_bytes
            .saturating_add(slice.len().saturating_mul(std::mem::size_of::<Arc<Block>>()));
        for b in slice {
            let entry = self
                .undo_block_refs
                .entry(b.version)
                .or_insert_with(|| (0, b.approx_heap_bytes()));
            if entry.0 == 0 {
                self.undo_unique_block_bytes =
                    self.undo_unique_block_bytes.saturating_add(entry.1);
            }
            entry.0 += 1;
        }
        self.undo_retained_bytes = self
            .undo_unique_block_bytes
            .saturating_add(self.undo_slot_bytes);
        slice.len()
    }

    /// Incrementally removes `state` from `undo_stack` memory tracking in O(changed blocks) (X4).
    fn untrack_undo_state(&mut self, state: &DocumentState) -> usize {
        let slice = state.blocks.arc_slice();
        self.undo_slot_bytes = self
            .undo_slot_bytes
            .saturating_sub(slice.len().saturating_mul(std::mem::size_of::<Arc<Block>>()));
        for b in slice {
            if let Some(entry) = self.undo_block_refs.get_mut(&b.version) {
                entry.0 = entry.0.saturating_sub(1);
                if entry.0 == 0 {
                    let bytes = entry.1;
                    self.undo_block_refs.remove(&b.version);
                    self.undo_unique_block_bytes =
                        self.undo_unique_block_bytes.saturating_sub(bytes);
                }
            }
        }
        self.undo_retained_bytes = self
            .undo_unique_block_bytes
            .saturating_add(self.undo_slot_bytes);
        slice.len()
    }

    /// Pushes `state` onto `undo_stack` and evicts oldest entries until both `MAX_UNDO`
    /// and `MAX_UNDO_BYTES` hold, in O(changed + evicted blocks) (X4).
    fn push_undo_state(&mut self, state: DocumentState) -> usize {
        let mut touched = self.track_undo_state(&state);
        self.undo_stack.push_back(state);
        while self.undo_stack.len() > 1
            && (self.undo_stack.len() > MAX_UNDO || self.undo_retained_bytes > MAX_UNDO_BYTES)
        {
            if let Some(dropped) = self.undo_stack.pop_front() {
                touched = touched.saturating_add(self.untrack_undo_state(&dropped));
            }
        }
        #[cfg(test)]
        debug_assert_eq!(self.undo_retained_bytes, self.recount_undo_retained_bytes());
        touched
    }

    /// Wraps any document mutation affecting `range` in `self.blocks` with a compact
    /// `UndoBlocks::Patch` entry so typing in a long quoted reply clones and tracks ONLY
    /// the edited block(s), never copying the whole document per keystroke (X4).
    fn with_undo_patch<R>(
        &mut self,
        range: std::ops::Range<usize>,
        group: EditGroup,
        apply: impl FnOnce(&mut Self) -> R,
    ) -> R {
        let start = range.start.min(self.blocks.len());
        let end = range.end.min(self.blocks.len()).max(start);
        let coalesce = matches!(
            (self.last_group, group),
            (EditGroup::TypingWord, EditGroup::TypingWord)
                | (EditGroup::Deleting, EditGroup::Deleting)
        ) && self.undo_stack.back().is_some_and(|top| {
            matches!(
                &top.blocks,
                UndoBlocks::Patch {
                    start: s,
                    after_len: 1,
                    ..
                } if *s == start && end == start + 1
            )
        });
        let before_doc_len = self.blocks.len();
        let before_text_bytes = self.cached_text_bytes;
        let before_sel = self.selection;
        let before_plain = self.plain_text_mode;
        let saved = if !coalesce {
            let before_blocks: Vec<Arc<Block>> = self.blocks[start..end]
                .iter()
                .map(|b| Arc::new(b.clone()))
                .collect();
            self.last_snapshot_cloned_blocks = before_blocks.len();
            self.total_blocks_cloned = self.total_blocks_cloned.saturating_add(before_blocks.len());
            Some(before_blocks)
        } else {
            self.last_snapshot_cloned_blocks = 0;
            self.last_undo_touched_blocks = 0;
            None
        };
        let out = apply(self);
        if let Some(before_blocks) = saved {
            let after_doc_len = self.blocks.len();
            let before_span = end - start;
            let after_len = (before_span as isize + after_doc_len as isize - before_doc_len as isize)
                .max(0) as usize;
            let touched = self.push_undo_state(DocumentState {
                blocks: UndoBlocks::Patch {
                    start,
                    after_len,
                    before_blocks,
                },
                selection: before_sel,
                plain_text_mode: before_plain,
                total_text_bytes: before_text_bytes,
                total_blocks: before_doc_len,
            });
            self.last_undo_touched_blocks = touched;
        } else {
            debug_assert_eq!(self.blocks.len(), before_doc_len);
        }
        self.redo_stack.clear();
        self.last_group = group;
        self.legacy_unmodified = false;
        out
    }

    pub fn break_undo_group(&mut self) {
        self.last_group = EditGroup::None;
    }

    pub fn undo(&mut self) -> bool {
        if self.ime.is_some() {
            self.ime_cancel();
            return true;
        }
        // T5: check size BEFORE popping so a refused undo never drops the entry.
        let Some(prev) = self.undo_stack.back() else {
            return false;
        };
        if Self::check_projected_size(
            prev.total_blocks,
            prev.total_text_bytes
                .saturating_add(prev.total_blocks.saturating_sub(1)),
        )
        .is_err()
        {
            return false;
        }
        let prev = self.undo_stack.pop_back().unwrap();
        let mut touched = self.untrack_undo_state(&prev);
        let cur_doc_len = self.blocks.len();
        let cur_text_bytes = self.cached_text_bytes;
        let cur_sel = self.selection;
        let cur_plain = self.plain_text_mode;
        let (redo_blocks, cloned) = match prev.blocks {
            UndoBlocks::Patch {
                start,
                after_len,
                before_blocks,
            } => {
                let end = start.saturating_add(after_len).min(self.blocks.len());
                let cur_slice: Vec<Arc<Block>> = self.blocks[start..end]
                    .iter()
                    .map(|b| Arc::new(b.clone()))
                    .collect();
                let new_after_len = before_blocks.len();
                let mut restored = Vec::with_capacity(before_blocks.len());
                for b in before_blocks {
                    restored.push(Arc::try_unwrap(b).unwrap_or_else(|a| (*a).clone()));
                }
                let c = cur_slice.len().saturating_add(restored.len());
                self.blocks.splice(start..end, restored);
                touched = touched.saturating_add(cur_slice.len());
                (
                    UndoBlocks::Patch {
                        start,
                        after_len: new_after_len,
                        before_blocks: cur_slice,
                    },
                    c,
                )
            }
            UndoBlocks::Full(full) => {
                let cur_full: Vec<Arc<Block>> =
                    self.blocks.iter().map(|b| Arc::new(b.clone())).collect();
                let c = cur_full.len().saturating_add(full.len());
                self.blocks = full
                    .into_iter()
                    .map(|b| Arc::try_unwrap(b).unwrap_or_else(|a| (*a).clone()))
                    .collect();
                touched = touched.saturating_add(cur_full.len());
                (UndoBlocks::Full(cur_full), c)
            }
        };
        self.last_snapshot_cloned_blocks = cloned;
        self.last_undo_touched_blocks = touched;
        self.total_blocks_cloned = self.total_blocks_cloned.saturating_add(cloned);
        self.redo_stack.push_back(DocumentState {
            blocks: redo_blocks,
            selection: cur_sel,
            plain_text_mode: cur_plain,
            total_text_bytes: cur_text_bytes,
            total_blocks: cur_doc_len,
        });
        while self.redo_stack.len() > MAX_UNDO {
            self.redo_stack.pop_front();
        }
        self.cached_text_bytes = prev.total_text_bytes;
        self.selection = prev.selection;
        self.plain_text_mode = prev.plain_text_mode;
        self.pending_style = None;
        self.last_group = EditGroup::None;
        self.revision = self.revision.wrapping_add(1);
        self.clamp_selection();
        self.assert_invariants();
        true
    }

    pub fn redo(&mut self) -> bool {
        // T5 & T10: check size BEFORE popping or cancelling IME so a refused redo never
        // loses the redo entry or cancels active IME composition.
        let Some(next) = self.redo_stack.back() else {
            return false;
        };
        if Self::check_projected_size(
            next.total_blocks,
            next.total_text_bytes
                .saturating_add(next.total_blocks.saturating_sub(1)),
        )
        .is_err()
        {
            return false;
        }
        if self.ime.is_some() {
            self.ime_cancel();
        }
        let next = self.redo_stack.pop_back().unwrap();
        let cur_doc_len = self.blocks.len();
        let cur_text_bytes = self.cached_text_bytes;
        let cur_sel = self.selection;
        let cur_plain = self.plain_text_mode;
        let (undo_blocks, cloned) = match next.blocks {
            UndoBlocks::Patch {
                start,
                after_len,
                before_blocks,
            } => {
                let end = start.saturating_add(after_len).min(self.blocks.len());
                let cur_slice: Vec<Arc<Block>> = self.blocks[start..end]
                    .iter()
                    .map(|b| Arc::new(b.clone()))
                    .collect();
                let new_after_len = before_blocks.len();
                let mut restored = Vec::with_capacity(before_blocks.len());
                for b in before_blocks {
                    restored.push(Arc::try_unwrap(b).unwrap_or_else(|a| (*a).clone()));
                }
                let c = cur_slice.len().saturating_add(restored.len());
                self.blocks.splice(start..end, restored);
                (
                    UndoBlocks::Patch {
                        start,
                        after_len: new_after_len,
                        before_blocks: cur_slice,
                    },
                    c,
                )
            }
            UndoBlocks::Full(full) => {
                let cur_full: Vec<Arc<Block>> =
                    self.blocks.iter().map(|b| Arc::new(b.clone())).collect();
                let c = cur_full.len().saturating_add(full.len());
                self.blocks = full
                    .into_iter()
                    .map(|b| Arc::try_unwrap(b).unwrap_or_else(|a| (*a).clone()))
                    .collect();
                (UndoBlocks::Full(cur_full), c)
            }
        };
        let touched = self.push_undo_state(DocumentState {
            blocks: undo_blocks,
            selection: cur_sel,
            plain_text_mode: cur_plain,
            total_text_bytes: cur_text_bytes,
            total_blocks: cur_doc_len,
        });
        self.last_snapshot_cloned_blocks = cloned;
        self.last_undo_touched_blocks = touched;
        self.total_blocks_cloned = self.total_blocks_cloned.saturating_add(cloned);
        self.cached_text_bytes = next.total_text_bytes;
        self.selection = next.selection;
        self.plain_text_mode = next.plain_text_mode;
        self.pending_style = None;
        self.last_group = EditGroup::None;
        self.revision = self.revision.wrapping_add(1);
        self.clamp_selection();
        self.assert_invariants();
        true
    }

    pub fn clamp_pos(&self, pos: DocPos) -> DocPos {
        if self.blocks.is_empty() {
            return DocPos::new(0, 0);
        }
        let block = pos.block.min(self.blocks.len() - 1);
        let text = &self.blocks[block].text;
        let offset = clamp_char_boundary(text, pos.offset);
        DocPos::new(block, offset)
    }

    fn clamp_selection(&mut self) {
        if self.blocks.is_empty() {
            self.blocks.push(Block::default());
        }
        self.selection.anchor = self.clamp_pos(self.selection.anchor);
        self.selection.focus = self.clamp_pos(self.selection.focus);
    }

    pub fn set_selection(&mut self, selection: DocSelection) {
        if self.ime.is_some() {
            self.ime_cancel();
        }
        let anchor = self.clamp_pos(selection.anchor);
        let focus = self.clamp_pos(selection.focus);
        if self.selection.anchor != anchor || self.selection.focus != focus {
            self.selection = DocSelection { anchor, focus };
            self.pending_style = None;
            self.last_group = EditGroup::None;
        }
    }

    pub fn select_all(&mut self) {
        let last = self.blocks.len().saturating_sub(1);
        let end = self.blocks.get(last).map_or(0, |b| b.text.len());
        self.set_selection(DocSelection {
            anchor: DocPos::new(0, 0),
            focus: DocPos::new(last, end),
        });
    }

    /// Logical caret movement (previous/next grapheme cluster) — independent of visual layout.
    pub fn move_logical(&mut self, forward: bool, extend: bool) {
        if self.ime.is_some() {
            self.ime_cancel();
        }
        if !extend && !self.selection.is_collapsed() {
            let (start, end) = self.selection.ordered();
            let target = if forward { end } else { start };
            self.set_selection(DocSelection::collapsed(target));
            return;
        }
        let pos = self.selection.focus;
        let next = if forward {
            self.next_grapheme_pos(pos)
        } else {
            self.prev_grapheme_pos(pos)
        };
        let anchor = if extend { self.selection.anchor } else { next };
        self.set_selection(DocSelection { anchor, focus: next });
    }

    /// Logical word movement (`Ctrl+Left` / `Ctrl+Right` in LTR, flipped visually in RTL).
    pub fn move_word_logical(&mut self, forward: bool, extend: bool) {
        if self.ime.is_some() {
            self.ime_cancel();
        }
        let pos = self.selection.focus;
        let next = if forward {
            self.next_word_pos(pos)
        } else {
            self.prev_word_pos(pos)
        };
        let anchor = if extend { self.selection.anchor } else { next };
        self.set_selection(DocSelection { anchor, focus: next });
    }

    pub fn move_block_start(&mut self, extend: bool) {
        let pos = DocPos::new(self.selection.focus.block, 0);
        let anchor = if extend { self.selection.anchor } else { pos };
        self.set_selection(DocSelection { anchor, focus: pos });
    }

    pub fn move_block_end(&mut self, extend: bool) {
        let b = self.selection.focus.block.min(self.blocks.len() - 1);
        let pos = DocPos::new(b, self.blocks[b].text.len());
        let anchor = if extend { self.selection.anchor } else { pos };
        self.set_selection(DocSelection { anchor, focus: pos });
    }

    pub fn move_doc_start(&mut self, extend: bool) {
        let pos = DocPos::new(0, 0);
        let anchor = if extend { self.selection.anchor } else { pos };
        self.set_selection(DocSelection { anchor, focus: pos });
    }

    pub fn move_doc_end(&mut self, extend: bool) {
        let last = self.blocks.len() - 1;
        let pos = DocPos::new(last, self.blocks[last].text.len());
        let anchor = if extend { self.selection.anchor } else { pos };
        self.set_selection(DocSelection { anchor, focus: pos });
    }

    pub fn prev_grapheme_pos(&self, pos: DocPos) -> DocPos {
        let pos = self.clamp_pos(pos);
        if pos.offset > 0 {
            let text = &self.blocks[pos.block].text[..pos.offset];
            let prev = text
                .grapheme_indices(true)
                .next_back()
                .map_or(0, |(idx, _)| idx);
            DocPos::new(pos.block, prev)
        } else if pos.block > 0 {
            let prev_b = pos.block - 1;
            DocPos::new(prev_b, self.blocks[prev_b].text.len())
        } else {
            pos
        }
    }

    pub fn next_grapheme_pos(&self, pos: DocPos) -> DocPos {
        let pos = self.clamp_pos(pos);
        let text = &self.blocks[pos.block].text;
        if pos.offset < text.len() {
            let step = text[pos.offset..]
                .graphemes(true)
                .next()
                .map_or(0, str::len);
            DocPos::new(pos.block, pos.offset + step)
        } else if pos.block + 1 < self.blocks.len() {
            DocPos::new(pos.block + 1, 0)
        } else {
            pos
        }
    }

    pub fn prev_word_pos(&self, pos: DocPos) -> DocPos {
        let pos = self.clamp_pos(pos);
        if pos.offset == 0 {
            return if pos.block > 0 {
                let prev_b = pos.block - 1;
                DocPos::new(prev_b, self.blocks[prev_b].text.len())
            } else {
                pos
            };
        }
        let text = &self.blocks[pos.block].text[..pos.offset];
        let mut target = 0;
        for (idx, seg) in text.split_word_bound_indices().rev() {
            if seg.chars().all(char::is_whitespace) {
                continue;
            }
            target = idx;
            break;
        }
        DocPos::new(pos.block, target)
    }

    pub fn next_word_pos(&self, pos: DocPos) -> DocPos {
        let pos = self.clamp_pos(pos);
        let text = &self.blocks[pos.block].text;
        if pos.offset >= text.len() {
            return if pos.block + 1 < self.blocks.len() {
                DocPos::new(pos.block + 1, 0)
            } else {
                pos
            };
        }
        let tail = &text[pos.offset..];
        let mut target = text.len();
        let mut skipped_first = false;
        for (idx, seg) in tail.split_word_bound_indices() {
            let end = pos.offset + idx + seg.len();
            let is_ws = seg.chars().all(char::is_whitespace);
            if !skipped_first {
                skipped_first = true;
                target = end;
                if !is_ws {
                    break;
                }
            } else if !is_ws {
                target = pos.offset + idx;
                break;
            } else {
                target = end;
            }
        }
        DocPos::new(pos.block, target)
    }

    /// Selects the word containing `pos`.
    pub fn select_word_at(&mut self, pos: DocPos) {
        let pos = self.clamp_pos(pos);
        let text = &self.blocks[pos.block].text;
        if text.is_empty() {
            self.set_selection(DocSelection::collapsed(pos));
            return;
        }
        let mut best = (pos.offset, pos.offset);
        for (idx, seg) in text.split_word_bound_indices() {
            let end = idx + seg.len();
            if pos.offset >= idx && pos.offset < end {
                best = (idx, end);
                break;
            }
            if pos.offset == end {
                best = (idx, end);
            }
        }
        self.set_selection(DocSelection {
            anchor: DocPos::new(pos.block, best.0),
            focus: DocPos::new(pos.block, best.1),
        });
    }

    /// Selects the entire paragraph containing `pos`.
    pub fn select_block_at(&mut self, pos: DocPos) {
        let pos = self.clamp_pos(pos);
        let end = self.blocks[pos.block].text.len();
        self.set_selection(DocSelection {
            anchor: DocPos::new(pos.block, 0),
            focus: DocPos::new(pos.block, end),
        });
    }

    /// Deletes the active selection without pushing undo (internal helper).
    fn delete_selection_raw(&mut self) -> DocPos {
        let (pos, removed_text) =
            Self::delete_selection_in_blocks(&mut self.blocks, &mut self.selection);
        self.cached_text_bytes = self.cached_text_bytes.saturating_sub(removed_text);
        self.clamp_selection();
        pos
    }

    fn current_typing_style(&self) -> InlineStyle {
        if self.plain_text_mode {
            return InlineStyle::default();
        }
        if let Some(style) = &self.pending_style {
            return style.for_typing();
        }
        let (start, end) = self.selection.ordered();
        let b = start.block.min(self.blocks.len() - 1);
        self.blocks[b].style_at_probe(start.offset, start < end)
    }

    /// Inserts plain text (possibly multi-line) at the caret/selection.
    /// Rejects oversized replacements atomically (all-or-nothing) BEFORE cancelling
    /// any active IME composition or mutating the document (T5 & T10).
    pub fn try_insert_text(&mut self, raw: &str) -> std::result::Result<(), &'static str> {
        if raw.is_empty() {
            return Ok(());
        }
        let text = raw.replace("\r\n", "\n").replace('\r', "\n");
        let lines: Vec<&str> = text.split('\n').collect();
        let geom = self.post_delete_geometry();
        let hr_extra = usize::from(geom.caret_is_hr);
        let added_blocks = hr_extra.saturating_add(lines.len().saturating_sub(1));
        let resulting_blocks = geom.blocks_after_del.saturating_add(added_blocks);
        // `text.len()` already includes one `\n` byte per internal line break, plus `hr_extra`
        // for the new paragraph separator inserted after a HorizontalRule.
        let resulting_bytes = geom
            .bytes_after_del
            .saturating_add(text.len())
            .saturating_add(hr_extra);
        let is_single_non_ws = !text.contains('\n')
            && text.graphemes(true).count() == 1
            && !text.chars().all(char::is_whitespace);
        let collapsed_after_ime = self
            .ime
            .as_ref()
            .map_or(self.selection.is_collapsed(), |i| {
                i.pre_selection.is_collapsed()
            });
        let group = if is_single_non_ws && collapsed_after_ime && !geom.caret_is_hr {
            EditGroup::TypingWord
        } else {
            EditGroup::None
        };
        let style = self.current_typing_style();
        let inserted_text_bytes: usize = lines.iter().map(|l| l.len()).sum();
        self.commit_checked_edit(resulting_blocks, resulting_bytes, group, |blocks, selection| {
            let (mut pos, removed_text) = Self::delete_selection_in_blocks(blocks, selection);
            if blocks[pos.block].kind == BlockKind::HorizontalRule {
                let next_block = pos.block + 1;
                blocks.insert(next_block, Block::default());
                pos = DocPos::new(next_block, 0);
            }
            if lines.len() == 1 {
                blocks[pos.block].insert_styled(pos.offset, lines[0], style);
                *selection = DocSelection::collapsed(DocPos::new(pos.block, pos.offset + lines[0].len()));
            } else {
                let cur_len = blocks[pos.block].text.len();
                let tail = blocks[pos.block].slice(pos.offset, cur_len);
                blocks[pos.block].delete_range(pos.offset, cur_len);
                blocks[pos.block].insert_styled(pos.offset, lines[0], style.clone());
                let mut cur_block = pos.block;
                let template_kind = blocks[pos.block].kind;
                let template_align = blocks[pos.block].align;
                let template_dir = blocks[pos.block].dir;
                let template_indent = blocks[pos.block].indent;
                for line in &lines[1..] {
                    cur_block += 1;
                    let mut nb = Block {
                        kind: match template_kind {
                            BlockKind::Heading(_) | BlockKind::HorizontalRule => BlockKind::Paragraph,
                            other => other,
                        },
                        align: template_align,
                        dir: template_dir,
                        indent: template_indent,
                        text: String::new(),
                        spans: Vec::new(),
                        version: next_block_ver(),
                    };
                    nb.insert_styled(0, line, style.clone());
                    blocks.insert(cur_block, nb);
                }
                let caret_off = blocks[cur_block].text.len();
                blocks[cur_block].append_block(&tail);
                *selection = DocSelection::collapsed(DocPos::new(cur_block, caret_off));
            }
            ((), inserted_text_bytes as isize - removed_text as isize)
        })
    }

    /// Inserts plain text (possibly multi-line) at the caret/selection.
    pub fn insert_text(&mut self, raw: &str) {
        let _ = self.try_insert_text(raw);
    }

    /// Inserts a paragraph break (Enter). In an empty list item, exits the list (or outdents).
    /// Checks projected size BEFORE cancelling any active IME composition (R6 & T10).
    pub fn try_insert_newline(&mut self) -> std::result::Result<(), &'static str> {
        let geom = self.post_delete_geometry();
        let exiting_empty_list = matches!(
            geom.start_kind,
            BlockKind::BulletItem | BlockKind::NumberedItem
        ) && geom.before_len == 0
            && geom.after_len == 0;
        let added = usize::from(!exiting_empty_list);
        self.commit_checked_edit(
            geom.blocks_after_del.saturating_add(added),
            geom.bytes_after_del.saturating_add(added),
            EditGroup::None,
            |blocks, selection| {
                let (pos, removed_text) = Self::delete_selection_in_blocks(blocks, selection);
                let cur = &blocks[pos.block];
                if matches!(cur.kind, BlockKind::BulletItem | BlockKind::NumberedItem)
                    && cur.text.is_empty()
                {
                    if blocks[pos.block].indent > 0 {
                        blocks[pos.block].indent -= 1;
                    } else {
                        blocks[pos.block].kind = BlockKind::Paragraph;
                    }
                    blocks[pos.block].touch();
                    return ((), -(removed_text as isize));
                }
                if cur.kind == BlockKind::HorizontalRule {
                    let next_b = pos.block + 1;
                    blocks.insert(next_b, Block::default());
                    *selection = DocSelection::collapsed(DocPos::new(next_b, 0));
                    return ((), -(removed_text as isize));
                }
                let tail = blocks[pos.block].slice(pos.offset, blocks[pos.block].text.len());
                let next_kind = match blocks[pos.block].kind {
                    BlockKind::Heading(_) => BlockKind::Paragraph,
                    other => other,
                };
                let cur_len = blocks[pos.block].text.len();
                blocks[pos.block].delete_range(pos.offset, cur_len);
                let mut new_block = tail;
                new_block.kind = next_kind;
                new_block.touch();
                blocks.insert(pos.block + 1, new_block);
                *selection = DocSelection::collapsed(DocPos::new(pos.block + 1, 0));
                ((), -(removed_text as isize))
            },
        )
    }

    /// Inserts a paragraph break (Enter). In an empty list item, exits the list (or outdents).
    pub fn insert_newline(&mut self) {
        let _ = self.try_insert_newline();
    }

    /// Backspace: deletes selection, or previous codepoint (so Arabic harakat delete
    /// cleanly one mark at a time), or outdents/exits list at column 0, or merges blocks.
    pub fn backspace(&mut self) {
        if self.ime.is_some() {
            self.ime_cancel();
        }
        if !self.selection.is_collapsed() {
            let (start, end) = self.selection.ordered();
            self.with_undo_patch(start.block..end.block + 1, EditGroup::None, |doc| {
                doc.delete_selection_raw();
            });
            self.pending_style = None;
            self.revision = self.revision.wrapping_add(1);
            self.assert_invariants();
            return;
        }
        let pos = self.selection.focus;
        if self.blocks[pos.block].kind == BlockKind::HorizontalRule {
            self.with_undo_patch(pos.block..pos.block + 1, EditGroup::None, |doc| {
                if doc.blocks.len() == 1 {
                    doc.blocks[0] = Block::default();
                    doc.selection = DocSelection::collapsed(DocPos::new(0, 0));
                } else {
                    doc.blocks.remove(pos.block);
                    let prev = pos.block.saturating_sub(1);
                    let off = doc.blocks[prev].text.len();
                    doc.selection = DocSelection::collapsed(DocPos::new(prev, off));
                }
            });
            self.revision = self.revision.wrapping_add(1);
            self.assert_invariants();
            return;
        }
        if pos.offset > 0 {
            self.with_undo_patch(pos.block..pos.block + 1, EditGroup::Deleting, |doc| {
                let text = &doc.blocks[pos.block].text;
                let prev = prev_backspace_boundary(text, pos.offset);
                let del = pos.offset.saturating_sub(prev);
                doc.blocks[pos.block].delete_range(prev, pos.offset);
                doc.cached_text_bytes = doc.cached_text_bytes.saturating_sub(del);
                doc.selection = DocSelection::collapsed(DocPos::new(pos.block, prev));
            });
            self.pending_style = None;
            self.revision = self.revision.wrapping_add(1);
            self.assert_invariants();
            return;
        }
        // At column 0: first exit list/quote or outdent before merging into previous block.
        if matches!(
            self.blocks[pos.block].kind,
            BlockKind::BulletItem | BlockKind::NumberedItem | BlockKind::Quote | BlockKind::CodeBlock
        ) {
            self.with_undo_patch(pos.block..pos.block + 1, EditGroup::None, |doc| {
                if doc.blocks[pos.block].indent > 0 {
                    doc.blocks[pos.block].indent -= 1;
                } else {
                    doc.blocks[pos.block].kind = BlockKind::Paragraph;
                }
                doc.blocks[pos.block].touch();
            });
            self.revision = self.revision.wrapping_add(1);
            return;
        }
        if self.blocks[pos.block].indent > 0 {
            self.with_undo_patch(pos.block..pos.block + 1, EditGroup::None, |doc| {
                doc.blocks[pos.block].indent -= 1;
                doc.blocks[pos.block].touch();
            });
            self.revision = self.revision.wrapping_add(1);
            return;
        }
        if pos.block > 0 {
            self.with_undo_patch(pos.block - 1..pos.block + 1, EditGroup::None, |doc| {
                if doc.blocks[pos.block - 1].kind == BlockKind::HorizontalRule {
                    doc.blocks.remove(pos.block - 1);
                    doc.selection = DocSelection::collapsed(DocPos::new(pos.block - 1, 0));
                } else {
                    let removed = doc.blocks.remove(pos.block);
                    let prev = pos.block - 1;
                    let join_at = doc.blocks[prev].text.len();
                    doc.blocks[prev].append_block(&removed);
                    doc.selection = DocSelection::collapsed(DocPos::new(prev, join_at));
                }
            });
            self.pending_style = None;
            self.revision = self.revision.wrapping_add(1);
            self.assert_invariants();
        }
    }

    /// Delete forward: deletes selection, or next grapheme cluster, or merges next block.
    pub fn delete_forward(&mut self) {
        if self.ime.is_some() {
            self.ime_cancel();
        }
        if !self.selection.is_collapsed() {
            let (start, end) = self.selection.ordered();
            self.with_undo_patch(start.block..end.block + 1, EditGroup::None, |doc| {
                doc.delete_selection_raw();
            });
            self.pending_style = None;
            self.revision = self.revision.wrapping_add(1);
            self.assert_invariants();
            return;
        }
        let pos = self.selection.focus;
        if self.blocks[pos.block].kind == BlockKind::HorizontalRule {
            self.backspace();
            return;
        }
        let len = self.blocks[pos.block].text.len();
        if pos.offset < len {
            self.with_undo_patch(pos.block..pos.block + 1, EditGroup::Deleting, |doc| {
                let next = doc.next_grapheme_pos(pos);
                let del = next.offset.saturating_sub(pos.offset);
                doc.blocks[pos.block].delete_range(pos.offset, next.offset);
                doc.cached_text_bytes = doc.cached_text_bytes.saturating_sub(del);
            });
            self.pending_style = None;
            self.revision = self.revision.wrapping_add(1);
            self.assert_invariants();
        } else if pos.block + 1 < self.blocks.len() {
            self.with_undo_patch(pos.block..pos.block + 2, EditGroup::None, |doc| {
                if doc.blocks[pos.block + 1].kind == BlockKind::HorizontalRule {
                    doc.blocks.remove(pos.block + 1);
                } else {
                    let next_block = doc.blocks.remove(pos.block + 1);
                    doc.blocks[pos.block].append_block(&next_block);
                }
            });
            self.pending_style = None;
            self.revision = self.revision.wrapping_add(1);
            self.assert_invariants();
        }
    }

    pub fn delete_word_backward(&mut self) {
        if !self.selection.is_collapsed() {
            self.backspace();
            return;
        }
        let start = self.prev_word_pos(self.selection.focus);
        if start != self.selection.focus {
            self.selection = DocSelection {
                anchor: start,
                focus: self.selection.focus,
            };
            self.backspace();
        }
    }

    pub fn delete_word_forward(&mut self) {
        if !self.selection.is_collapsed() {
            self.delete_forward();
            return;
        }
        let end = self.next_word_pos(self.selection.focus);
        if end != self.selection.focus {
            self.selection = DocSelection {
                anchor: self.selection.focus,
                focus: end,
            };
            self.delete_forward();
        }
    }

    /// Inserts an inline picture anchored by `\u{FFFC}` at the caret, checking
    /// projected block and byte limits BEFORE cancelling IME or mutating (R4, R6, T10).
    pub fn try_insert_picture(
        &mut self,
        id: &str,
        alt: &str,
        width: Option<u32>,
        height: Option<u32>,
    ) -> std::result::Result<(), &'static str> {
        let geom = self.post_delete_geometry();
        let hr_extra = usize::from(geom.caret_is_hr);
        let marker_bytes = OBJECT_REPLACEMENT.len_utf8();
        let style = InlineStyle {
            picture: Some(PictureSpan {
                id: id.to_owned(),
                alt: alt.trim().chars().filter(|c| !c.is_control()).take(512).collect(),
                width,
                height,
            }),
            ..Default::default()
        };
        let marker = OBJECT_REPLACEMENT.to_string();
        self.commit_checked_edit(
            geom.blocks_after_del.saturating_add(hr_extra),
            geom.bytes_after_del
                .saturating_add(marker_bytes)
                .saturating_add(hr_extra),
            EditGroup::None,
            |blocks, selection| {
                let (mut pos, removed_text) = Self::delete_selection_in_blocks(blocks, selection);
                if blocks[pos.block].kind == BlockKind::HorizontalRule {
                    let next_b = pos.block + 1;
                    blocks.insert(next_b, Block::default());
                    pos = DocPos::new(next_b, 0);
                }
                blocks[pos.block].insert_styled(pos.offset, &marker, style);
                *selection =
                    DocSelection::collapsed(DocPos::new(pos.block, pos.offset + marker.len()));
                ((), marker_bytes as isize - removed_text as isize)
            },
        )
    }

    /// Inserts an inline picture anchored by `\u{FFFC}` at the caret.
    pub fn insert_picture(
        &mut self,
        id: &str,
        alt: &str,
        width: Option<u32>,
        height: Option<u32>,
    ) {
        let _ = self.try_insert_picture(id, alt, width, height);
    }

    /// Removes the inline picture matching `id`, if present.
    pub fn remove_picture(&mut self, id: &str) -> bool {
        let mut found = None;
        for (bi, block) in self.blocks.iter().enumerate() {
            if let Some(span) = block
                .spans
                .iter()
                .find(|s| s.style.picture.as_ref().is_some_and(|p| p.id == id))
            {
                found = Some((bi, span.start, span.end));
                break;
            }
        }
        let Some((bi, start, end)) = found else {
            return false;
        };
        self.with_undo_patch(bi..bi + 1, EditGroup::None, |doc| {
            let del = end.saturating_sub(start);
            doc.blocks[bi].delete_range(start, end);
            doc.cached_text_bytes = doc.cached_text_bytes.saturating_sub(del);
            doc.selection = DocSelection::collapsed(DocPos::new(bi, start));
            doc.clamp_selection();
        });
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Updates the alt text for an inline picture by `id`.
    pub fn set_picture_alt(&mut self, id: &str, alt: &str) -> bool {
        let clean: String = alt.trim().chars().filter(|c| !c.is_control()).take(512).collect();
        let Some(bi) = self.blocks.iter().position(|block| {
            block
                .spans
                .iter()
                .any(|span| span.style.picture.as_ref().is_some_and(|p| p.id == id))
        }) else {
            return false;
        };
        self.with_undo_patch(bi..bi + 1, EditGroup::None, |doc| {
            for span in &mut doc.blocks[bi].spans {
                if let Some(pic) = span.style.picture.as_mut() {
                    if pic.id == id {
                        pic.alt = clean;
                        doc.blocks[bi].touch();
                        return true;
                    }
                }
            }
            false
        });
        self.revision = self.revision.wrapping_add(1);
        true
    }

    /// Returns all inline picture IDs currently referenced in document order.
    pub fn pictures(&self) -> Vec<String> {
        let mut out = Vec::new();
        for block in self.committed_blocks() {
            for span in &block.spans {
                if let Some(pic) = &span.style.picture {
                    out.push(pic.id.clone());
                }
            }
        }
        out
    }

    /// Inserts a horizontal divider line and places the caret in a new paragraph below it.
    /// Computes exact projected block and separator-byte counts BEFORE cancelling IME (R4, R6, T10).
    pub fn try_insert_horizontal_rule(&mut self) -> std::result::Result<(), &'static str> {
        let geom = self.post_delete_geometry();
        let added_blocks = if geom.before_len == 0
            && geom.after_len == 0
            && geom.start_kind == BlockKind::Paragraph
        {
            usize::from(geom.next_after_del_is_hr_or_end)
        } else if geom.after_len > 0 || geom.next_after_del_is_hr_or_end {
            2
        } else {
            1
        };
        self.commit_checked_edit(
            geom.blocks_after_del.saturating_add(added_blocks),
            geom.bytes_after_del.saturating_add(added_blocks),
            EditGroup::None,
            |blocks, selection| {
                let (pos, removed_text) = Self::delete_selection_in_blocks(blocks, selection);
                let insert_at = if blocks[pos.block].text.is_empty()
                    && blocks[pos.block].kind == BlockKind::Paragraph
                {
                    blocks[pos.block].kind = BlockKind::HorizontalRule;
                    blocks[pos.block].touch();
                    pos.block
                } else {
                    let cur_len = blocks[pos.block].text.len();
                    let tail = blocks[pos.block].slice(pos.offset, cur_len);
                    blocks[pos.block].delete_range(pos.offset, cur_len);
                    let hr_idx = pos.block + 1;
                    blocks.insert(
                        hr_idx,
                        Block {
                            kind: BlockKind::HorizontalRule,
                            ..Default::default()
                        },
                    );
                    if !tail.text.is_empty() {
                        blocks.insert(hr_idx + 1, tail);
                        *selection = DocSelection::collapsed(DocPos::new(hr_idx + 1, 0));
                        return ((), -(removed_text as isize));
                    }
                    hr_idx
                };
                if insert_at + 1 >= blocks.len()
                    || blocks[insert_at + 1].kind == BlockKind::HorizontalRule
                {
                    blocks.insert(insert_at + 1, Block::default());
                }
                *selection = DocSelection::collapsed(DocPos::new(insert_at + 1, 0));
                ((), -(removed_text as isize))
            },
        )
    }

    /// Inserts a horizontal divider line and places the caret in a new paragraph below it.
    pub fn insert_horizontal_rule(&mut self) {
        let _ = self.try_insert_horizontal_rule();
    }

    // -----------------------------------------------------------------------
    // Formatting APIs
    // -----------------------------------------------------------------------

    fn selected_block_range(&self) -> std::ops::RangeInclusive<usize> {
        let (start, end) = self.selection.ordered();
        start.block..=end.block.min(self.blocks.len() - 1)
    }

    fn apply_inline(&mut self, mut f: impl FnMut(&mut InlineStyle)) {
        if self.plain_text_mode {
            return;
        }
        if self.selection.is_collapsed() {
            let mut style = self.current_typing_style();
            f(&mut style);
            self.pending_style = Some(style);
            return;
        }
        let (start, end) = self.selection.ordered();
        let last = end.block.min(self.blocks.len() - 1);
        self.with_undo_patch(start.block..last + 1, EditGroup::None, |doc| {
            for bi in start.block..=last {
                if doc.blocks[bi].kind == BlockKind::HorizontalRule {
                    continue;
                }
                let a = if bi == start.block { start.offset } else { 0 };
                let b = if bi == end.block {
                    end.offset
                } else {
                    doc.blocks[bi].text.len()
                };
                if a < b {
                    doc.blocks[bi].map_style(a..b, &mut f);
                }
            }
        });
        self.revision = self.revision.wrapping_add(1);
    }

    /// True if every non-picture character in the selection satisfies `pred`.
    fn selection_all_style(&self, pred: impl Fn(&InlineStyle) -> bool) -> bool {
        if self.selection.is_collapsed() {
            return pred(&self.current_typing_style());
        }
        let (start, end) = self.selection.ordered();
        let mut saw_any = false;
        let end_block = end.block.min(self.blocks.len() - 1);
        for (bi, block) in self.blocks.iter().enumerate().take(end_block + 1).skip(start.block) {
            let a = if bi == start.block { start.offset } else { 0 };
            let b = if bi == end.block {
                end.offset
            } else {
                block.text.len()
            };
            if a >= b {
                continue;
            }
            // Check every sub-slice in a..b.
            let mut cursor = a;
            while cursor < b {
                if let Some(span) = block.spans.iter().find(|s| s.start <= cursor && cursor < s.end) {
                    let next = span.end.min(b);
                    if span.style.picture.is_none() {
                        saw_any = true;
                        if !pred(&span.style) {
                            return false;
                        }
                    }
                    cursor = next;
                } else {
                    let next = block
                        .spans
                        .iter()
                        .filter(|s| s.start > cursor && s.start < b)
                        .map(|s| s.start)
                        .min()
                        .unwrap_or(b);
                    saw_any = true;
                    if !pred(&InlineStyle::default()) {
                        return false;
                    }
                    cursor = next;
                }
            }
        }
        saw_any
    }

    pub fn toggle_bold(&mut self) {
        let next = !self.selection_all_style(|s| s.bold);
        self.apply_inline(|s| s.bold = next);
    }

    pub fn toggle_italic(&mut self) {
        let next = !self.selection_all_style(|s| s.italic);
        self.apply_inline(|s| s.italic = next);
    }

    pub fn toggle_underline(&mut self) {
        let next = !self.selection_all_style(|s| s.underline);
        self.apply_inline(|s| s.underline = next);
    }

    pub fn toggle_strikethrough(&mut self) {
        let next = !self.selection_all_style(|s| s.strikethrough);
        self.apply_inline(|s| s.strikethrough = next);
    }

    pub fn toggle_code(&mut self) {
        let next = !self.selection_all_style(|s| s.code);
        self.apply_inline(|s| s.code = next);
    }

    pub fn set_font_family(&mut self, family: Option<String>) {
        let clean = family.and_then(|f| sanitize_font_family(&f));
        self.apply_inline(|s| s.font_family = clean.clone());
    }

    pub fn set_font_size(&mut self, size: Option<u16>) {
        let clamped = size.map(|n| n.clamp(8, 72));
        self.apply_inline(|s| s.font_size = clamped);
    }

    pub fn step_font_size(&mut self, delta: i8) {
        let cur = self.active_format().font_size;
        let next = if delta > 0 {
            FONT_SIZE_STEPS
                .iter()
                .copied()
                .find(|&s| s > cur)
                .unwrap_or(*FONT_SIZE_STEPS.last().unwrap())
        } else {
            FONT_SIZE_STEPS
                .iter()
                .rev()
                .copied()
                .find(|&s| s < cur)
                .unwrap_or(FONT_SIZE_STEPS[0])
        };
        let target = if next == DEFAULT_FONT_SIZE {
            None
        } else {
            Some(next)
        };
        self.set_font_size(target);
    }

    pub fn set_color(&mut self, color: Option<u32>) {
        let masked = color.map(|c| c & 0x00FF_FFFF);
        self.apply_inline(|s| s.color = masked);
    }

    pub fn set_highlight(&mut self, color: Option<u32>) {
        let masked = color.map(|c| c & 0x00FF_FFFF);
        self.apply_inline(|s| s.highlight = masked);
    }

    /// Validates and applies a hyperlink to the selection (or inserts the URL if collapsed).
    pub fn set_link(&mut self, raw_url: &str) -> Result<()> {
        if self.plain_text_mode {
            return Err("Switch to rich formatting to insert links.".into());
        }
        let typed = raw_url.trim();
        let clean = (!typed.chars().any(char::is_control))
            .then(|| crate::rich::url(typed))
            .flatten()
            .and_then(|link| crate::provider::net::clean_link(&link).ok())
            .ok_or("Enter an https://, http:// or mailto: link.")?;
        if self.selection.is_collapsed() {
            // Insert the link text itself with the link style, like Outlook, routed
            // through the unified checked commit choke-point (R4, R6, T5, T10).
            let geom = self.post_delete_geometry();
            let hr_extra = usize::from(geom.caret_is_hr);
            let mut style = self.current_typing_style();
            style.link = Some(clean.clone());
            let clean_len = clean.len();
            self.commit_checked_edit(
                geom.blocks_after_del.saturating_add(hr_extra),
                geom.bytes_after_del
                    .saturating_add(clean_len)
                    .saturating_add(hr_extra),
                EditGroup::None,
                |blocks, selection| {
                    let mut pos = selection.focus;
                    if blocks[pos.block].kind == BlockKind::HorizontalRule {
                        let next_b = pos.block + 1;
                        blocks.insert(next_b, Block::default());
                        pos = DocPos::new(next_b, 0);
                    }
                    blocks[pos.block].insert_styled(pos.offset, &clean, style);
                    *selection = DocSelection::collapsed(DocPos::new(pos.block, pos.offset + clean_len));
                    ((), clean_len as isize)
                },
            )?;
            return Ok(());
        }
        self.apply_inline(|s| s.link = Some(clean.clone()));
        Ok(())
    }

    pub fn remove_link(&mut self) {
        self.apply_inline(|s| s.link = None);
    }

    pub fn toggle_list(&mut self, kind: BlockKind) {
        if self.plain_text_mode || !matches!(kind, BlockKind::BulletItem | BlockKind::NumberedItem) {
            return;
        }
        let range = self.selected_block_range();
        let patch_range = *range.start()..*range.end() + 1;
        self.with_undo_patch(patch_range, EditGroup::None, |doc| {
            let all_same = range
                .clone()
                .all(|i| doc.blocks[i].kind == kind || doc.blocks[i].kind == BlockKind::HorizontalRule);
            let target = if all_same { BlockKind::Paragraph } else { kind };
            for i in range {
                if doc.blocks[i].kind != BlockKind::HorizontalRule {
                    doc.blocks[i].kind = target;
                    doc.blocks[i].touch();
                }
            }
        });
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn set_block_kind(&mut self, kind: BlockKind) {
        if self.plain_text_mode || kind == BlockKind::HorizontalRule {
            return;
        }
        let range = self.selected_block_range();
        let patch_range = *range.start()..*range.end() + 1;
        self.with_undo_patch(patch_range, EditGroup::None, |doc| {
            for i in range {
                if doc.blocks[i].kind != BlockKind::HorizontalRule {
                    doc.blocks[i].kind = kind;
                    doc.blocks[i].touch();
                }
            }
        });
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn indent(&mut self) {
        if self.plain_text_mode {
            return;
        }
        let range = self.selected_block_range();
        let patch_range = *range.start()..*range.end() + 1;
        self.with_undo_patch(patch_range, EditGroup::None, |doc| {
            for i in range {
                if doc.blocks[i].kind != BlockKind::HorizontalRule {
                    doc.blocks[i].indent = (doc.blocks[i].indent + 1).min(MAX_INDENT);
                    doc.blocks[i].touch();
                }
            }
        });
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn outdent(&mut self) {
        if self.plain_text_mode {
            return;
        }
        let range = self.selected_block_range();
        let patch_range = *range.start()..*range.end() + 1;
        self.with_undo_patch(patch_range, EditGroup::None, |doc| {
            for i in range {
                if doc.blocks[i].kind != BlockKind::HorizontalRule {
                    doc.blocks[i].indent = doc.blocks[i].indent.saturating_sub(1);
                    doc.blocks[i].touch();
                }
            }
        });
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn set_align(&mut self, align: TextAlign) {
        if self.plain_text_mode {
            return;
        }
        let range = self.selected_block_range();
        let patch_range = *range.start()..*range.end() + 1;
        self.with_undo_patch(patch_range, EditGroup::None, |doc| {
            for i in range {
                if doc.blocks[i].kind != BlockKind::HorizontalRule {
                    doc.blocks[i].align = align;
                    doc.blocks[i].touch();
                }
            }
        });
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn set_dir(&mut self, dir: BlockDir) {
        let range = self.selected_block_range();
        let patch_range = *range.start()..*range.end() + 1;
        self.with_undo_patch(patch_range, EditGroup::None, |doc| {
            for i in range {
                if doc.blocks[i].kind != BlockKind::HorizontalRule {
                    doc.blocks[i].dir = dir;
                    doc.blocks[i].touch();
                }
            }
        });
        self.revision = self.revision.wrapping_add(1);
    }

    pub fn clear_formatting(&mut self) {
        let (start, end) = self.selection.ordered();
        let last = end.block.min(self.blocks.len() - 1);
        let collapsed = self.selection.is_collapsed();
        self.with_undo_patch(start.block..last + 1, EditGroup::None, |doc| {
            doc.pending_style = Some(InlineStyle::default());
            for bi in start.block..=last {
                if doc.blocks[bi].kind == BlockKind::HorizontalRule {
                    continue;
                }
                if !collapsed {
                    let a = if bi == start.block { start.offset } else { 0 };
                    let b = if bi == end.block {
                        end.offset
                    } else {
                        doc.blocks[bi].text.len()
                    };
                    if a < b {
                        doc.blocks[bi].map_style(a..b, |s| *s = InlineStyle::default());
                    }
                }
                doc.blocks[bi].kind = BlockKind::Paragraph;
                doc.blocks[bi].align = TextAlign::Start;
                doc.blocks[bi].indent = 0;
                doc.blocks[bi].touch();
            }
        });
        self.revision = self.revision.wrapping_add(1);
    }

    /// Switches between rich HTML mode and plain-text mode.
    pub fn set_plain_text_mode(&mut self, plain: bool) {
        if self.plain_text_mode == plain {
            return;
        }
        self.with_undo_patch(0..0, EditGroup::None, |doc| {
            doc.plain_text_mode = plain;
            doc.pending_style = None;
        });
        self.revision = self.revision.wrapping_add(1);
    }

    /// Computes active formatting state for the toolbar.
    pub fn active_format(&self) -> ActiveFormat {
        let style = self.current_typing_style();
        let b = self.selection.focus.block.min(self.blocks.len() - 1);
        let block = &self.blocks[b];
        ActiveFormat {
            bold: self.selection_all_style(|s| s.bold),
            italic: self.selection_all_style(|s| s.italic),
            underline: self.selection_all_style(|s| s.underline),
            strikethrough: self.selection_all_style(|s| s.strikethrough),
            code: self.selection_all_style(|s| s.code),
            font_family: style.font_family.unwrap_or_default(),
            font_size: style.font_size.unwrap_or(DEFAULT_FONT_SIZE),
            color: style.color,
            highlight: style.highlight,
            link: style.link.unwrap_or_default(),
            kind: block.kind,
            align: block.align,
            dir: block.dir,
            indent: block.indent,
            can_undo: self.can_undo(),
            can_redo: self.can_redo(),
            plain_text_mode: self.plain_text_mode,
        }
    }

    // -----------------------------------------------------------------------
    // Input Method (IME) composition
    // -----------------------------------------------------------------------

    /// Updates or starts an active IME preedit composition without pushing undo.
    pub fn ime_preedit(&mut self, preedit: &str, cursor: Option<(usize, usize)>) {
        if preedit.is_empty() {
            self.ime_cancel();
            return;
        }
        let clean: String = preedit.chars().filter(|&c| c != '\r' && c != '\n').collect();
        if self.ime.is_none() {
            let geom = self.post_delete_geometry();
            let hr_extra = usize::from(geom.caret_is_hr);
            if Self::check_projected_size(
                geom.blocks_after_del.saturating_add(hr_extra),
                geom.bytes_after_del
                    .saturating_add(clean.len())
                    .saturating_add(hr_extra),
            )
            .is_err()
            {
                return;
            }
            // X4: capture ONLY the selection's block range instead of snapshotting
            // the entire document when starting IME in a long quoted reply.
            let pre_selection = self.selection;
            let pre_total_text_bytes = self.cached_text_bytes;
            let pre_total_blocks = self.blocks.len();
            let (sel_start, sel_end) = pre_selection.ordered();
            let start_block = sel_start.block;
            let end_block = sel_end.block.min(self.blocks.len() - 1);
            let pre_blocks: Vec<Arc<Block>> = self.blocks[start_block..=end_block]
                .iter()
                .map(|b| Arc::new(b.clone()))
                .collect();
            self.last_snapshot_cloned_blocks = pre_blocks.len();
            self.last_undo_touched_blocks = pre_blocks.len();
            self.total_blocks_cloned = self.total_blocks_cloned.saturating_add(pre_blocks.len());
            let style = self.current_typing_style();
            let mut pos = self.delete_selection_raw();
            let mut cur_len = 1usize;
            if self.blocks[pos.block].kind == BlockKind::HorizontalRule {
                let next_b = pos.block + 1;
                self.blocks.insert(next_b, Block::default());
                pos = DocPos::new(next_b, 0);
                cur_len = 2;
            }
            self.blocks[pos.block].insert_styled(pos.offset, &clean, style);
            self.cached_text_bytes = self.cached_text_bytes.saturating_add(clean.len());
            let caret = cursor
                .map(|(_, b)| clamp_char_boundary(&clean, b))
                .unwrap_or(clean.len());
            self.selection = DocSelection::collapsed(DocPos::new(pos.block, pos.offset + caret));
            self.ime = Some(ImeState {
                start_block,
                cur_len,
                pre_blocks,
                pre_selection,
                pre_total_text_bytes,
                pre_total_blocks,
                anchor: pos,
                text: clean,
                cursor_range: cursor,
            });
        } else if let Some(ime) = self.ime.as_mut() {
            let old_len = ime.text.len();
            let projected_bytes = self
                .cached_text_bytes
                .saturating_add(self.blocks.len().saturating_sub(1))
                .saturating_sub(old_len)
                .saturating_add(clean.len());
            if Self::check_projected_size(self.blocks.len(), projected_bytes).is_err() {
                return;
            }
            let anchor = ime.anchor;
            let style = self.blocks[anchor.block].style_at(anchor.offset);
            self.blocks[anchor.block].delete_range(anchor.offset, anchor.offset + old_len);
            self.blocks[anchor.block].insert_styled(anchor.offset, &clean, style);
            self.cached_text_bytes = self
                .cached_text_bytes
                .saturating_sub(old_len)
                .saturating_add(clean.len());
            let caret = cursor
                .map(|(_, b)| clamp_char_boundary(&clean, b))
                .unwrap_or(clean.len());
            self.selection = DocSelection::collapsed(DocPos::new(anchor.block, anchor.offset + caret));
            ime.text = clean;
            ime.cursor_range = cursor;
        }
    }

    /// Drops all undo/redo history entries at or beyond any snapshot referencing
    /// an evicted picture ID so undo/redo stops cleanly before any missing-bytes picture (Q2).
    pub fn drop_history_referencing_pictures(&mut self, evicted: &std::collections::HashSet<String>) {
        if evicted.is_empty() {
            return;
        }
        let state_uses_evicted = |state: &DocumentState| {
            state.blocks.arc_slice().iter().any(|b| {
                b.spans.iter().any(|s| {
                    s.style
                        .picture
                        .as_ref()
                        .is_some_and(|p| evicted.contains(&p.id))
                })
            })
        };
        if let Some(last_bad) = self.undo_stack.iter().rposition(state_uses_evicted) {
            let drained: Vec<DocumentState> = self.undo_stack.drain(..=last_bad).collect();
            for st in &drained {
                self.untrack_undo_state(st);
            }
        }
        if let Some(last_bad) = self.redo_stack.iter().rposition(state_uses_evicted) {
            self.redo_stack.drain(..=last_bad);
        }
    }

    /// Commits IME text as a single undoable edit, returning an error if it exceeds limits.
    /// X5: checks projected size BEFORE cancelling `self.ime` so an oversized commit
    /// preserves the active composition intact instead of dropping it.
    pub fn try_ime_commit(&mut self, committed: &str) -> std::result::Result<(), &'static str> {
        if !committed.is_empty() {
            // `try_insert_text` computes projected size against `ime` pre-composition state
            // and only cancels `self.ime` inside `commit_checked_edit` once the size check passes.
            self.try_insert_text(committed)
        } else {
            if self.ime.is_some() {
                self.ime_cancel();
            }
            Ok(())
        }
    }

    /// Commits IME text as a single undoable edit.
    pub fn ime_commit(&mut self, committed: &str) {
        let _ = self.try_ime_commit(committed);
    }

    /// Cancels an active IME composition and restores ONLY the pre-composition slice
    /// in O(1) without cloning untouched paragraphs, bumping `revision` so cached layout
    /// and accessibility text immediately repaint (Q6 & X4).
    pub fn ime_cancel(&mut self) {
        if let Some(ime) = self.ime.take() {
            let end = ime
                .start_block
                .saturating_add(ime.cur_len)
                .min(self.blocks.len());
            let mut restored = Vec::with_capacity(ime.pre_blocks.len());
            for b in ime.pre_blocks {
                restored.push(Arc::try_unwrap(b).unwrap_or_else(|a| (*a).clone()));
            }
            self.blocks.splice(ime.start_block..end, restored);
            self.cached_text_bytes = ime.pre_total_text_bytes;
            self.selection = ime.pre_selection;
            self.clamp_selection();
            self.revision = self.revision.wrapping_add(1);
        }
    }

    // -----------------------------------------------------------------------
    // Accessibility & global offset mapping
    // -----------------------------------------------------------------------

    /// Converts a `DocPos` into a global UTF-8 byte offset across the plain text representation.
    pub fn pos_to_global_byte(&self, pos: DocPos) -> usize {
        let pos = self.clamp_pos(pos);
        let mut total = 0usize;
        for (bi, block) in self.blocks.iter().enumerate() {
            if bi == pos.block {
                total += block_offset_to_accessible_bytes(block, pos.offset);
                break;
            }
            total += block_to_accessible_text(block).len() + 1; // + '\n'
        }
        total
    }

    /// Converts a global UTF-8 byte offset in `accessible_snapshot().value` back to a `DocPos`.
    pub fn global_byte_to_pos(&self, mut byte: usize) -> DocPos {
        for (bi, block) in self.blocks.iter().enumerate() {
            let acc = block_to_accessible_text(block);
            if byte <= acc.len() {
                let off = accessible_bytes_to_block_offset(block, byte);
                return DocPos::new(bi, off);
            }
            byte = byte.saturating_sub(acc.len() + 1);
        }
        let last = self.blocks.len().saturating_sub(1);
        DocPos::new(last, self.blocks[last].text.len())
    }

    /// Produces a complete accessibility snapshot for screen readers.
    pub fn accessible_snapshot(&self) -> AccessibleSnapshot {
        let value = self
            .blocks
            .iter()
            .map(block_to_accessible_text)
            .collect::<Vec<_>>()
            .join("\n");
        let anchor_byte = self.pos_to_global_byte(self.selection.anchor);
        let focus_byte = self.pos_to_global_byte(self.selection.focus);
        let word_count = value.split_whitespace().count();
        let char_count = value.chars().count();
        let fmt = self.active_format();
        let mut parts = Vec::new();
        if fmt.bold {
            parts.push("Bold");
        }
        if fmt.italic {
            parts.push("Italic");
        }
        if fmt.underline {
            parts.push("Underline");
        }
        if fmt.strikethrough {
            parts.push("Strikethrough");
        }
        if fmt.code {
            parts.push("Code");
        }
        match fmt.kind {
            BlockKind::BulletItem => parts.push("Bulleted list"),
            BlockKind::NumberedItem => parts.push("Numbered list"),
            BlockKind::Quote => parts.push("Quote"),
            BlockKind::Heading(1) => parts.push("Heading 1"),
            BlockKind::Heading(2) => parts.push("Heading 2"),
            BlockKind::Heading(_) => parts.push("Heading 3"),
            BlockKind::CodeBlock => parts.push("Code block"),
            BlockKind::HorizontalRule => parts.push("Horizontal line"),
            BlockKind::Paragraph => {}
        }
        AccessibleSnapshot {
            value,
            anchor_byte,
            focus_byte,
            word_count,
            char_count,
            active_format_summary: parts.join(", "),
        }
    }

    pub fn accessible_set_selection(&mut self, anchor_byte: usize, focus_byte: usize) {
        let anchor = self.global_byte_to_pos(anchor_byte);
        let focus = self.global_byte_to_pos(focus_byte);
        self.set_selection(DocSelection { anchor, focus });
    }

    pub fn try_accessible_set_value(&mut self, value: &str) -> std::result::Result<(), &'static str> {
        let prev_sel = self.selection;
        self.select_all();
        if value.is_empty() {
            self.backspace();
            Ok(())
        } else {
            let res = self.try_insert_text(value);
            if res.is_err() {
                self.selection = prev_sel;
            }
            res
        }
    }

    pub fn accessible_set_value(&mut self, value: &str) {
        let _ = self.try_accessible_set_value(value);
    }

    /// Returns the numbered-list ordinal (1-based) for `block_idx` if it is a `NumberedItem`.
    pub fn list_ordinal(&self, block_idx: usize) -> Option<usize> {
        let block = self.blocks.get(block_idx)?;
        if block.kind != BlockKind::NumberedItem {
            return None;
        }
        let target_indent = block.indent;
        let mut count = 1usize;
        for prev in self.blocks[..block_idx].iter().rev() {
            if prev.kind == BlockKind::NumberedItem && prev.indent == target_indent {
                count += 1;
            } else if prev.indent > target_indent
                && matches!(prev.kind, BlockKind::BulletItem | BlockKind::NumberedItem)
            {
                continue;
            } else {
                break;
            }
        }
        Some(count)
    }

    /// Replaces a byte range within `block_idx` (e.g. applying a spell-check suggestion),
    /// routed through the single checked commit choke-point (T5 & T10).
    pub fn try_replace_range_in_block(
        &mut self,
        block_idx: usize,
        start: usize,
        end: usize,
        replacement: &str,
    ) -> std::result::Result<bool, &'static str> {
        let clean: String = replacement
            .chars()
            .filter(|&c| c != '\r' && c != '\n')
            .collect();
        let (base_blocks, base_total_bytes, style) = if let Some(ime) = &self.ime {
            let Some(block) = ime.pre_block(&self.blocks, block_idx) else {
                return Ok(false);
            };
            if start > end
                || end > block.text.len()
                || !block.text.is_char_boundary(start)
                || !block.text.is_char_boundary(end)
            {
                return Ok(false);
            }
            let total = ime
                .pre_total_text_bytes
                .saturating_add(ime.pre_total_blocks.saturating_sub(1));
            (ime.pre_total_blocks, total, block.style_at(start))
        } else {
            let Some(block) = self.blocks.get(block_idx) else {
                return Ok(false);
            };
            if start > end
                || end > block.text.len()
                || !block.text.is_char_boundary(start)
                || !block.text.is_char_boundary(end)
            {
                return Ok(false);
            }
            (self.blocks.len(), self.total_bytes(), block.style_at(start))
        };
        let removed = end - start;
        let projected_bytes = base_total_bytes
            .saturating_sub(removed)
            .saturating_add(clean.len());
        self.commit_checked_edit_range(
            Some(block_idx..block_idx + 1),
            base_blocks,
            projected_bytes,
            EditGroup::None,
            |blocks, selection| {
                blocks[block_idx].delete_range(start, end);
                blocks[block_idx].insert_styled(start, &clean, style);
                *selection = DocSelection::collapsed(DocPos::new(block_idx, start + clean.len()));
                (true, clean.len() as isize - removed as isize)
            },
        )
    }

    /// Replaces a byte range within `block_idx` (convenience wrapper).
    pub fn replace_range_in_block(
        &mut self,
        block_idx: usize,
        start: usize,
        end: usize,
        replacement: &str,
    ) -> bool {
        self.try_replace_range_in_block(block_idx, start, end, replacement)
            .unwrap_or(false)
    }

    /// Returns true if replacing the current selection with `add_bytes` bytes
    /// and `add_blocks` blocks stays within `MAX_DOC_BYTES` and `MAX_BLOCKS`.
    pub fn can_replace_selection_with(&self, add_bytes: usize, add_blocks: usize) -> bool {
        let removed_bytes = self.selected_bytes();
        let projected_bytes = self
            .total_bytes()
            .saturating_sub(removed_bytes)
            .saturating_add(add_bytes);
        if projected_bytes > MAX_DOC_BYTES {
            return false;
        }
        let extra_blocks = add_blocks.saturating_sub(1);
        let removed_blocks = self.selected_block_span();
        let projected_blocks = self
            .blocks
            .len()
            .saturating_sub(removed_blocks)
            .saturating_add(extra_blocks);
        projected_blocks <= MAX_BLOCKS
    }

    #[cfg(test)]
    pub fn undo_depth_for_test(&self) -> usize {
        self.undo_stack.len()
    }

    #[cfg(test)]
    pub fn redo_depth_for_test(&self) -> usize {
        self.redo_stack.len()
    }

    #[cfg(test)]
    pub fn undo_retained_bytes_for_test(&self) -> usize {
        self.undo_retained_bytes
    }

    #[cfg(test)]
    pub fn undo_len_for_test(&self) -> usize {
        self.undo_stack.len()
    }

    #[cfg(test)]
    pub fn last_snapshot_cloned_blocks_for_test(&self) -> usize {
        self.last_snapshot_cloned_blocks
    }

    #[cfg(test)]
    pub fn last_undo_touched_blocks_for_test(&self) -> usize {
        self.last_undo_touched_blocks
    }

    #[cfg(test)]
    pub fn total_blocks_cloned_for_test(&self) -> usize {
        self.total_blocks_cloned
    }

    #[cfg(test)]
    pub fn reset_work_counters_for_test(&mut self) {
        self.last_snapshot_cloned_blocks = 0;
        self.last_undo_touched_blocks = 0;
        self.total_blocks_cloned = 0;
    }

    #[cfg(test)]
    pub fn recount_undo_retained_bytes_for_test(&self) -> usize {
        self.recount_undo_retained_bytes()
    }

    #[cfg(test)]
    pub fn push_oversized_redo_for_test(&mut self) {
        let b = Block::paragraph(&"z".repeat(MAX_DOC_BYTES + 10));
        let text_len = b.text.len();
        self.redo_stack.push_back(DocumentState {
            blocks: UndoBlocks::Full(vec![Arc::new(b)]),
            selection: DocSelection::default(),
            plain_text_mode: false,
            total_text_bytes: text_len,
            total_blocks: 1,
        });
    }

    /// Fraction of document block slots across undo entries that avoided deep copies
    /// (untouched blocks omitted by compact range patches plus shared `Arc<Block>`s).
    #[cfg(test)]
    pub fn shared_undo_block_ratio_for_test(&self) -> f64 {
        let mut total = 0usize;
        let mut shared = 0usize;
        for snap in &self.undo_stack {
            match &snap.blocks {
                UndoBlocks::Patch { before_blocks, .. } => {
                    let doc_blocks = snap.total_blocks.max(before_blocks.len());
                    total += doc_blocks;
                    let untouched = doc_blocks.saturating_sub(before_blocks.len());
                    let shared_in_patch = before_blocks
                        .iter()
                        .filter(|b| Arc::strong_count(b) > 1)
                        .count();
                    shared += untouched + shared_in_patch;
                }
                UndoBlocks::Full(blocks) => {
                    total += blocks.len();
                    shared += blocks.iter().filter(|b| Arc::strong_count(b) > 1).count();
                }
            }
        }
        if total == 0 {
            1.0
        } else {
            shared as f64 / total as f64
        }
    }
}

/// Known-safe compose font families allowed in outgoing HTML styles and `<font face>`.
pub const SAFE_FONT_FAMILIES: &[&str] = &[
    "Segoe UI",
    "Arial",
    "Calibri",
    "Georgia",
    "Times New Roman",
    "Verdana",
    "Tahoma",
    "Trebuchet MS",
    "Courier New",
    "Consolas",
    "Amiri",
    "Cairo",
    "Noto Naskh Arabic",
    "Noto Sans Arabic",
    "IBM Plex Sans Arabic",
    "Geeza Pro",
    "SF Pro",
    "Helvetica Neue",
    "Helvetica",
    "Roboto",
    "system-ui",
    "sans-serif",
    "serif",
    "monospace",
];

/// Validates an authored CSS font-family against the closed allowlist of known-safe
/// compose font families, returning the canonical spelling.
pub fn sanitize_font_family(raw: &str) -> Option<String> {
    let trimmed = raw.trim().trim_matches(['"', '\'']).trim();
    if trimmed.is_empty()
        || trimmed.len() > 64
        || trimmed
            .chars()
            .any(|c| c.is_control() || crate::bidi::is_bidi_control(c))
    {
        return None;
    }
    for candidate in trimmed.split(',') {
        let name = candidate.trim().trim_matches(['"', '\'']).trim();
        if let Some(&canonical) = SAFE_FONT_FAMILIES
            .iter()
            .find(|&&allowed| allowed.eq_ignore_ascii_case(name))
        {
            return Some(canonical.to_owned());
        }
    }
    None
}

fn clamp_char_boundary(text: &str, offset: usize) -> usize {
    let mut i = offset.min(text.len());
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn prev_char_boundary(text: &str, offset: usize) -> usize {
    let mut i = offset.min(text.len());
    if i == 0 {
        return 0;
    }
    i -= 1;
    while i > 0 && !text.is_char_boundary(i) {
        i -= 1;
    }
    i
}

/// Backspace boundary: removes one trailing Arabic/Unicode combining mark if present
/// (so users can correct harakat without retyping the base Arabic letter), otherwise
/// removes one full grapheme cluster (so emoji ZWJ sequences delete atomically).
fn prev_backspace_boundary(text: &str, offset: usize) -> usize {
    let prefix = &text[..offset.min(text.len())];
    let Some((g_start, grapheme)) = prefix.grapheme_indices(true).next_back() else {
        return 0;
    };
    if grapheme.chars().count() > 1 {
        if let Some((last_idx, last_ch)) = grapheme.char_indices().next_back() {
            if is_combining_diacritic(last_ch) {
                return g_start + last_idx;
            }
        }
    }
    g_start
}

fn is_combining_diacritic(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x0300..=0x036F   // Combining Diacritical Marks
        | 0x0610..=0x061A // Arabic honorific marks
        | 0x064B..=0x065F // Arabic harakat (fatha, damma, kasra, shadda, sukun, etc.)
        | 0x0670          // Arabic superscript alef
        | 0x06D6..=0x06ED // Arabic small high/low marks
        | 0x08D3..=0x08FF // Arabic extended combining marks
    )
}

fn picture_label(pic: &PictureSpan) -> String {
    if pic.alt.is_empty() {
        "[Picture]".to_owned()
    } else {
        format!("[{}]", pic.alt)
    }
}

fn block_to_accessible_text(block: &Block) -> String {
    if !block.text.contains(OBJECT_REPLACEMENT) {
        return block.text.clone();
    }
    let mut out = String::with_capacity(block.text.len());
    for (idx, ch) in block.text.char_indices() {
        if ch == OBJECT_REPLACEMENT {
            let label = block
                .spans
                .iter()
                .find(|s| s.start == idx && s.style.picture.is_some())
                .and_then(|s| s.style.picture.as_ref())
                .map(picture_label)
                .unwrap_or_else(|| "[Picture]".to_owned());
            out.push_str(&label);
        } else {
            out.push(ch);
        }
    }
    out
}

fn block_offset_to_accessible_bytes(block: &Block, offset: usize) -> usize {
    let offset = clamp_char_boundary(&block.text, offset);
    if !block.text[..offset].contains(OBJECT_REPLACEMENT) {
        return offset;
    }
    let mut acc = 0usize;
    for (idx, ch) in block.text[..offset].char_indices() {
        if ch == OBJECT_REPLACEMENT {
            let len = block
                .spans
                .iter()
                .find(|s| s.start == idx && s.style.picture.is_some())
                .and_then(|s| s.style.picture.as_ref())
                .map(|p| picture_label(p).len())
                .unwrap_or(9);
            acc += len;
        } else {
            acc += ch.len_utf8();
        }
    }
    acc
}

fn accessible_bytes_to_block_offset(block: &Block, target_acc: usize) -> usize {
    if !block.text.contains(OBJECT_REPLACEMENT) {
        return clamp_char_boundary(&block.text, target_acc);
    }
    let mut acc = 0usize;
    for (idx, ch) in block.text.char_indices() {
        if acc >= target_acc {
            return idx;
        }
        let step = if ch == OBJECT_REPLACEMENT {
            block
                .spans
                .iter()
                .find(|s| s.start == idx && s.style.picture.is_some())
                .and_then(|s| s.style.picture.as_ref())
                .map(|p| picture_label(p).len())
                .unwrap_or(9)
        } else {
            ch.len_utf8()
        };
        if acc + step > target_acc {
            return idx;
        }
        acc += step;
    }
    block.text.len()
}
