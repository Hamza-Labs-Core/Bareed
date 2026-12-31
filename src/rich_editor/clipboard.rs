//! Clipboard copy, cut, and safe rich/plain paste for `RichDocument`.

use super::{html, Block, BlockKind, DocPos, DocSelection, EditGroup, RichDocument};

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
        // Text copied out of one cell is text, not a table.
        if let [only] = blocks.as_mut_slice() {
            if only.cell.take().is_some() {
                only.kind = BlockKind::Paragraph;
            }
        }
        let mut temp = RichDocument::new();
        temp.plain_text_mode = self.plain_text_mode;
        temp.set_loaded_blocks(blocks.clone());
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
            temp.set_loaded_blocks(blocks);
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
            temp.set_loaded_blocks(blocks);
            return self.try_paste_plain(&temp.to_plain_text());
        }
        self.try_insert_blocks(&blocks)
    }

    /// Safely pastes untrusted HTML (sanitized through `mime::outgoing` first).
    pub fn paste_html(&mut self, raw_html: &str) {
        let _ = self.try_paste_html(raw_html);
    }

    fn try_insert_blocks(&mut self, incoming: &[Block]) -> std::result::Result<(), &'static str> {
        if incoming.is_empty() {
            return Ok(());
        }
        if self.post_delete_geometry().in_cell || incoming.iter().any(|b| b.cell.is_some()) {
            return self.try_insert_cells(incoming);
        }
        // R4, R6, T5 & T10: Compute exact resulting block count and byte count BEFORE
        // cancelling active IME or mutating `self`, and commit through `commit_checked_edit`.
        let geom = self.post_delete_geometry();
        let hr_extra = usize::from(geom.caret_is_hr);
        let eff_before_len = if geom.caret_is_hr { 0 } else { geom.before_len };
        let case_added_blocks = if incoming.len() == 1 && incoming[0].kind != BlockKind::HorizontalRule
        {
            0usize
        } else {
            let first_extra = usize::from(
                incoming[0].kind == BlockKind::HorizontalRule && eff_before_len > 0,
            );
            let middle_blocks = incoming.len().saturating_sub(1);
            let trailing_extra = usize::from(
                incoming
                    .last()
                    .is_some_and(|b| b.kind == BlockKind::HorizontalRule),
            );
            first_extra
                .saturating_add(middle_blocks)
                .saturating_add(trailing_extra)
        };
        let added_blocks = hr_extra.saturating_add(case_added_blocks);
        let incoming_text_bytes: usize = incoming.iter().map(|b| b.text.len()).sum();
        let resulting_blocks = geom.blocks_after_del.saturating_add(added_blocks);
        let resulting_bytes = geom
            .bytes_after_del
            .saturating_add(incoming_text_bytes)
            .saturating_add(added_blocks);
        self.commit_checked_edit(resulting_blocks, resulting_bytes, EditGroup::None, |blocks, selection| {
            let (mut pos, removed_text) = Self::delete_selection_in_blocks(blocks, selection);
            if blocks[pos.block].kind == BlockKind::HorizontalRule {
                let next_b = pos.block + 1;
                blocks.insert(next_b, Block::default());
                pos = DocPos::new(next_b, 0);
            }
            if incoming.len() == 1 && incoming[0].kind != BlockKind::HorizontalRule {
                let cur_len = blocks[pos.block].text.len();
                let tail = blocks[pos.block].slice(pos.offset, cur_len);
                blocks[pos.block].delete_range(pos.offset, cur_len);
                blocks[pos.block].append_block(&incoming[0]);
                let new_off = blocks[pos.block].text.len();
                blocks[pos.block].append_block(&tail);
                *selection = DocSelection::collapsed(DocPos::new(pos.block, new_off));
            } else {
                let cur_len = blocks[pos.block].text.len();
                let tail = blocks[pos.block].slice(pos.offset, cur_len);
                blocks[pos.block].delete_range(pos.offset, cur_len);
                if incoming[0].kind == BlockKind::HorizontalRule {
                    if blocks[pos.block].text.is_empty() {
                        let mut nb = incoming[0].clone();
                        nb.touch();
                        blocks[pos.block] = nb;
                    } else {
                        let mut nb = incoming[0].clone();
                        nb.touch();
                        blocks.insert(pos.block + 1, nb);
                        pos.block += 1;
                    }
                } else {
                    if blocks[pos.block].text.is_empty()
                        && blocks[pos.block].kind == BlockKind::Paragraph
                    {
                        blocks[pos.block].kind = incoming[0].kind;
                        blocks[pos.block].align = incoming[0].align;
                        blocks[pos.block].dir = incoming[0].dir;
                        blocks[pos.block].indent = incoming[0].indent;
                        blocks[pos.block].touch();
                    }
                    blocks[pos.block].append_block(&incoming[0]);
                }
                let mut cur = pos.block;
                for b in &incoming[1..] {
                    cur += 1;
                    let mut nb = b.clone();
                    nb.touch();
                    blocks.insert(cur, nb);
                }
                if blocks[cur].kind == BlockKind::HorizontalRule {
                    cur += 1;
                    blocks.insert(cur, tail);
                    *selection = DocSelection::collapsed(DocPos::new(cur, 0));
                } else {
                    let caret_off = blocks[cur].text.len();
                    blocks[cur].append_block(&tail);
                    *selection = DocSelection::collapsed(DocPos::new(cur, caret_off));
                }
            }
            ((), incoming_text_bytes as isize - removed_text as isize)
        })
    }
}
