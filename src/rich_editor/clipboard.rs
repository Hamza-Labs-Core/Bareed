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

    /// Returns all inline picture IDs referenced inside this clipboard payload.
    pub fn picture_ids(&self) -> Vec<String> {
        let mut out = Vec::new();
        for b in &self.blocks {
            for s in &b.spans {
                if let Some(p) = &s.style.picture {
                    if !out.contains(&p.id) {
                        out.push(p.id.clone());
                    }
                }
            }
        }
        out
    }

    /// Clones this payload, remapping each inline picture ID via `remap`.
    /// Aborts atomically on the first error so a rich paste near the attachment
    /// limit never drops a picture while still inserting text (Q4).
    pub fn try_with_remapped_pictures(
        &self,
        mut remap: impl FnMut(&str) -> std::result::Result<String, &'static str>,
    ) -> std::result::Result<Self, &'static str> {
        let mut cloned = self.clone();
        let mut id_map = std::collections::HashMap::<String, String>::new();
        for b in &mut cloned.blocks {
            for s in &mut b.spans {
                if let Some(pic) = &mut s.style.picture {
                    let mapped = if let Some(existing) = id_map.get(&pic.id) {
                        existing.clone()
                    } else {
                        let new_id = remap(&pic.id)?;
                        id_map.insert(pic.id.clone(), new_id.clone());
                        new_id
                    };
                    pic.id = mapped;
                }
            }
        }
        Ok(cloned)
    }

    /// Clones this payload, remapping each inline picture ID via `remap`.
    /// Any picture for which `remap` returns `None` is stripped cleanly so paste
    /// never inserts a dangling picture reference without bytes.
    #[allow(dead_code)]
    pub fn with_remapped_pictures(
        &self,
        mut remap: impl FnMut(&str) -> Option<String>,
    ) -> Self {
        let mut cloned = self.clone();
        let mut id_map = std::collections::HashMap::<String, Option<String>>::new();
        for b in &mut cloned.blocks {
            let mut drop_ranges = Vec::new();
            for s in &mut b.spans {
                if let Some(pic) = &mut s.style.picture {
                    let mapped = id_map
                        .entry(pic.id.clone())
                        .or_insert_with(|| remap(&pic.id))
                        .clone();
                    match mapped {
                        Some(new_id) => pic.id = new_id,
                        None => drop_ranges.push((s.start, s.end)),
                    }
                }
            }
            drop_ranges.sort_by_key(|r| std::cmp::Reverse(r.0));
            for (start, end) in drop_ranges {
                b.delete_range(start, end);
            }
        }
        cloned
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
        let end_block = end.block.min(self.blocks.len() - 1);
        for (bi, block) in self.blocks.iter().enumerate().take(end_block + 1).skip(start.block) {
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
    /// Rejects oversized pastes atomically without modifying the document.
    pub fn try_paste_plain(&mut self, text: &str) -> std::result::Result<(), &'static str> {
        self.try_insert_text(text)
    }

    /// Pastes plain text using the current typing style at the caret.
    pub fn paste_plain(&mut self, text: &str) {
        let _ = self.try_paste_plain(text);
    }

    /// Pastes a rich clipboard payload atomically (preserving formatting unless in plain-text mode).
    pub fn try_paste_rich(
        &mut self,
        payload: &ClipboardPayload,
    ) -> std::result::Result<(), &'static str> {
        if self.plain_text_mode || payload.blocks.is_empty() {
            return self.try_paste_plain(&payload.plain);
        }
        self.try_insert_blocks(&payload.blocks)
    }

    /// Pastes a rich clipboard payload (preserving formatting unless in plain-text mode).
    pub fn paste_rich(&mut self, payload: &ClipboardPayload) {
        let _ = self.try_paste_rich(payload);
    }

    /// Safely pastes untrusted external HTML (from Word, Outlook, or browsers) atomically.
    /// Strips remote images, unowned `cid:` images, and `file://` links.
    /// Returns an overflow error if the pasted HTML exceeds `MAX_BLOCKS` or `MAX_DOC_BYTES` (Q8).
    pub fn try_paste_external_html(
        &mut self,
        raw_html: &str,
    ) -> std::result::Result<bool, &'static str> {
        let blocks = html::try_parse_sanitized_external_html(raw_html)?;
        if blocks.is_empty()
            || (blocks.len() == 1 && blocks[0].text.is_empty() && blocks[0].kind == BlockKind::Paragraph)
        {
            return Ok(false);
        }
        if self.plain_text_mode {
            let mut temp = RichDocument::new();
            temp.plain_text_mode = true;
            temp.blocks = blocks;
            self.try_paste_plain(&temp.to_plain_text())?;
            return Ok(true);
        }
        self.try_insert_blocks(&blocks)?;
        Ok(true)
    }

    /// Safely pastes untrusted HTML (sanitized through `mime::outgoing` first).
    pub fn try_paste_html(&mut self, raw_html: &str) -> std::result::Result<(), &'static str> {
        let blocks = html::try_parse_sanitized_html(raw_html)?;
        if blocks.is_empty() {
            return Ok(());
        }
        if self.plain_text_mode {
            let mut temp = RichDocument::new();
            temp.plain_text_mode = true;
            temp.blocks = blocks;
            return self.try_paste_plain(&temp.to_plain_text());
        }
        self.try_insert_blocks(&blocks)
    }

    /// Safely pastes untrusted HTML (sanitized through `mime::outgoing` first).
    pub fn paste_html(&mut self, raw_html: &str) {
        let _ = self.try_paste_html(raw_html);
    }

    fn try_insert_blocks(&mut self, incoming: &[Block]) -> std::result::Result<(), &'static str> {
        if self.ime.is_some() {
            self.ime_cancel();
        }
        if incoming.is_empty() {
            return Ok(());
        }
        let incoming_bytes: usize = incoming.iter().map(|b| b.text.len() + 1).sum();
        let added_blocks = incoming.len().saturating_sub(1);
        let resulting_bytes = self
            .total_bytes()
            .saturating_sub(self.selected_bytes())
            .saturating_add(incoming_bytes);
        let resulting_blocks = self
            .blocks
            .len()
            .saturating_sub(self.selected_block_span())
            .saturating_add(added_blocks);
        if resulting_bytes > MAX_DOC_BYTES || resulting_blocks > MAX_BLOCKS {
            return Err("Paste is too large for this message.");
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
        Ok(())
    }
}
