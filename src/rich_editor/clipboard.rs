//! Clipboard copy, cut, and safe rich/plain paste for `RichDocument`.

use super::{html, Block, BlockKind, DocPos, DocSelection, EditGroup, RichDocument, MAX_BLOCKS, MAX_DOC_BYTES};

/// A clipboard payload exported from or imported into a `RichDocument`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ClipboardPayload {
    pub plain: String,
    pub html: String,
    pub blocks: Vec<Block>,
}

impl ClipboardPayload {
    pub fn is_empty(&self) -> bool {
        self.plain.is_empty() && self.blocks.iter().all(|b| b.text.is_empty() && b.kind != BlockKind::HorizontalRule)
    }
}

impl RichDocument {
    /// Copies the active selection (returning an empty payload if collapsed).
    pub fn copy(&self) -> ClipboardPayload {
        if self.selection.is_collapsed() {
            return ClipboardPayload::default();
        }
        let (start, end) = self.selection.ordered();
        let mut blocks = Vec::new();
        for bi in start.block..=end.block.min(self.blocks.len() - 1) {
            let block = &self.blocks[bi];
            let a = if bi == start.block { start.offset } else { 0 };
            let b = if bi == end.block {
                end.offset
            } else {
                block.text.len()
            };
            blocks.push(block.slice(a, b));
        }
        let mut temp = RichDocument::new();
        temp.plain_text_mode = self.plain_text_mode;
        temp.blocks = blocks.clone();
        let plain = temp.to_plain_text();
        let html = temp.to_html().unwrap_or_default();
        ClipboardPayload { plain, html, blocks }
    }

    /// Cuts the active selection, pushing a single undo entry.
    pub fn cut(&mut self) -> ClipboardPayload {
        if self.selection.is_collapsed() {
            return ClipboardPayload::default();
        }
        let payload = self.copy();
        self.backspace();
        payload
    }

    /// Pastes plain text using the current typing style at the caret.
    pub fn paste_plain(&mut self, text: &str) {
        self.insert_text(text);
    }

    /// Pastes a rich clipboard payload (preserving formatting unless in plain-text mode).
    pub fn paste_rich(&mut self, payload: &ClipboardPayload) {
        if self.plain_text_mode || payload.blocks.is_empty() {
            self.paste_plain(&payload.plain);
            return;
        }
        self.insert_blocks(&payload.blocks);
    }

    /// Safely pastes untrusted external HTML (sanitized through `mime::outgoing` first).
    pub fn paste_html(&mut self, raw_html: &str) {
        if self.plain_text_mode {
            let blocks = html::parse_sanitized_html(raw_html);
            let mut temp = RichDocument::new();
            temp.plain_text_mode = true;
            temp.blocks = blocks;
            self.paste_plain(&temp.to_plain_text());
            return;
        }
        let blocks = html::parse_sanitized_html(raw_html);
        if blocks.is_empty() {
            return;
        }
        self.insert_blocks(&blocks);
    }

    fn insert_blocks(&mut self, incoming: &[Block]) {
        if self.ime.is_some() {
            self.ime_cancel();
        }
        if incoming.is_empty() {
            return;
        }
        let incoming_bytes: usize = incoming.iter().map(|b| b.text.len() + 1).sum();
        if self.total_bytes().saturating_add(incoming_bytes) > MAX_DOC_BYTES {
            return;
        }
        self.push_undo(EditGroup::None);
        let mut pos = self.delete_selection_raw();
        if self.blocks[pos.block].kind == BlockKind::HorizontalRule {
            let next_b = pos.block + 1;
            self.blocks.insert(next_b, Block::default());
            pos = DocPos::new(next_b, 0);
        }
        if incoming.len() == 1 && incoming[0].kind != BlockKind::HorizontalRule {
            let cur_len = self.blocks[pos.block].text.len();
            let tail = self.blocks[pos.block].slice(pos.offset, cur_len);
            self.blocks[pos.block].delete_range(pos.offset, cur_len);
            self.blocks[pos.block].append_block(&incoming[0]);
            let new_off = self.blocks[pos.block].text.len();
            self.blocks[pos.block].append_block(&tail);
            self.selection = DocSelection::collapsed(DocPos::new(pos.block, new_off));
        } else {
            let cur_len = self.blocks[pos.block].text.len();
            let tail = self.blocks[pos.block].slice(pos.offset, cur_len);
            self.blocks[pos.block].delete_range(pos.offset, cur_len);
            if incoming[0].kind == BlockKind::HorizontalRule {
                if self.blocks[pos.block].text.is_empty() {
                    self.blocks[pos.block] = incoming[0].clone();
                } else {
                    self.blocks.insert(pos.block + 1, incoming[0].clone());
                    pos.block += 1;
                }
            } else {
                if self.blocks[pos.block].text.is_empty()
                    && self.blocks[pos.block].kind == BlockKind::Paragraph
                {
                    self.blocks[pos.block].kind = incoming[0].kind;
                    self.blocks[pos.block].align = incoming[0].align;
                    self.blocks[pos.block].dir = incoming[0].dir;
                    self.blocks[pos.block].indent = incoming[0].indent;
                }
                self.blocks[pos.block].append_block(&incoming[0]);
            }
            let mut cur = pos.block;
            for b in &incoming[1..] {
                if self.blocks.len() >= MAX_BLOCKS {
                    break;
                }
                cur += 1;
                self.blocks.insert(cur, b.clone());
            }
            if self.blocks[cur].kind == BlockKind::HorizontalRule {
                cur += 1;
                self.blocks.insert(cur, tail);
                self.selection = DocSelection::collapsed(DocPos::new(cur, 0));
            } else {
                let caret_off = self.blocks[cur].text.len();
                self.blocks[cur].append_block(&tail);
                self.selection = DocSelection::collapsed(DocPos::new(cur, caret_off));
            }
        }
        self.pending_style = None;
        self.revision = self.revision.wrapping_add(1);
    }
}
