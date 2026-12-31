//! Tables of the message editor. Every cell is one [`Block`], so a cell holds
//! the same formatted text, links and pictures as a paragraph. The place of a
//! cell follows from its neighbours: a row runs up to the next `row_start`, a
//! table up to the next `table_start` or the first paragraph that is no cell.

use super::*;
use std::ops::Range;

/// Widths are weights: only their proportions matter.
const DEFAULT_WEIGHT: u16 = 100;
/// The narrowest a column is drawn.
const MIN_CELL: f32 = 36.0;
/// Space between the edge of a cell and its text.
pub const CELL_PAD_X: f32 = 9.0;
pub const CELL_PAD_Y: f32 = 6.0;
/// The most rows or columns one command makes.
pub const MAX_SIDE: usize = 63;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct TableCell {
    #[serde(default, skip_serializing_if = "is_false")]
    pub table_start: bool,
    #[serde(default, skip_serializing_if = "is_false")]
    pub row_start: bool,
    /// The width of the column, against those of the other columns.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub width: Option<u16>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fill: Option<u32>,
    /// The side the columns of the whole table start on, the same in each of
    /// its cells. `Auto` leaves it to the text.
    #[serde(default, skip_serializing_if = "is_auto")]
    pub dir: BlockDir,
    /// The cell has no lines around it.
    #[serde(default, skip_serializing_if = "is_false")]
    pub borderless: bool,
}

fn is_auto(dir: &BlockDir) -> bool {
    *dir == BlockDir::Auto
}

impl TableCell {
    /// A cell in the same table and column as this one.
    fn like(&self) -> Self {
        Self {
            width: self.width,
            dir: self.dir,
            borderless: self.borderless,
            ..Default::default()
        }
    }
}

/// The direction chosen for the table that starts at `start`.
pub fn dir_at(blocks: &[Block], start: usize) -> BlockDir {
    blocks[start].cell.map_or(BlockDir::Auto, |c| c.dir)
}

/// Whether neutral text of a block starts on the right: in a table with a
/// direction of its own, that decides.
pub fn fallback_rtl(block: &Block, default_rtl: bool) -> bool {
    match block.cell.map(|c| c.dir) {
        Some(BlockDir::Rtl) => true,
        Some(BlockDir::Ltr) => false,
        _ => default_rtl,
    }
}

pub fn is_table_kind(kind: BlockKind) -> bool {
    matches!(kind, BlockKind::TableHeader | BlockKind::TableRow)
}

/// An empty cell of the given kind.
pub fn empty_cell(kind: BlockKind) -> Block {
    Block {
        kind,
        cell: Some(TableCell::default()),
        ..Default::default()
    }
}

/// The blocks of the table that holds the cell at `at`.
pub fn range_at(blocks: &[Block], at: usize) -> Option<Range<usize>> {
    blocks.get(at)?.cell?;
    let mut start = at;
    while start > 0
        && !blocks[start].cell.is_some_and(|c| c.table_start)
        && blocks[start - 1].cell.is_some()
    {
        start -= 1;
    }
    let mut end = at + 1;
    while blocks
        .get(end)
        .and_then(|b| b.cell)
        .is_some_and(|c| !c.table_start)
    {
        end += 1;
    }
    Some(start..end)
}

/// The rows of the table in `range`.
pub fn rows(blocks: &[Block], range: Range<usize>) -> Vec<Range<usize>> {
    let mut out: Vec<Range<usize>> = Vec::new();
    for i in range {
        let starts = blocks[i].cell.is_some_and(|c| c.row_start);
        match out.last_mut() {
            Some(row) if !starts => row.end = i + 1,
            _ => out.push(i..i + 1),
        }
    }
    out
}

/// The table around the cell at `at`, with its row and column in it.
pub fn position(blocks: &[Block], at: usize) -> Option<(Range<usize>, usize, usize)> {
    let table = range_at(blocks, at)?;
    let (row, cells) = rows(blocks, table.clone())
        .into_iter()
        .enumerate()
        .find(|(_, r)| r.contains(&at))?;
    Some((table, row, at - cells.start))
}

/// The cells of `rows` in order, each marked with where it stands.
fn flatten(rows: Vec<Vec<Block>>) -> Vec<Block> {
    let mut out = Vec::new();
    // Added cells take the direction of the others.
    let dir = rows
        .iter()
        .flatten()
        .filter_map(|b| b.cell.map(|c| c.dir))
        .find(|dir| *dir != BlockDir::Auto)
        .unwrap_or_default();
    for (r, row) in rows.into_iter().enumerate() {
        for (c, mut block) in row.into_iter().enumerate() {
            let cell = block.cell.get_or_insert_with(TableCell::default);
            cell.row_start = c == 0;
            cell.table_start = r == 0 && c == 0;
            cell.dir = dir;
            if !is_table_kind(block.kind) {
                block.kind = BlockKind::TableRow;
            }
            block.indent = 0;
            block.touch();
            out.push(block);
        }
    }
    out
}

/// The cells written in one paragraph with `|` between them, as Bareed kept a
/// table row before cells had blocks of their own.
fn split_row(block: &Block, kind: BlockKind) -> Vec<Block> {
    let mut start = 0;
    block
        .text
        .split('|')
        .map(|part| {
            let lead = part.len() - part.trim_start().len();
            let text = part.trim();
            let mut cell = block.slice(start + lead, start + lead + text.len());
            start += part.len() + 1;
            cell.kind = kind;
            cell.indent = 0;
            cell.cell = Some(TableCell::default());
            cell
        })
        .collect()
}

/// Brings stored or pasted tables into shape: rows kept as text become cells
/// and every row of a table gets as many cells as the longest one. What would
/// not fit in a message is left as it was.
pub fn normalize(blocks: Vec<Block>) -> Vec<Block> {
    if !blocks
        .iter()
        .any(|b| b.cell.is_some() || is_table_kind(b.kind))
    {
        return blocks;
    }
    let before = blocks.len();
    let mut out: Vec<Block> = Vec::with_capacity(before);
    let mut table: Vec<Vec<Block>> = Vec::new();
    let mut room = MAX_BLOCKS.saturating_sub(before);
    let flush = |table: &mut Vec<Vec<Block>>, out: &mut Vec<Block>, room: &mut usize| {
        let mut rows = std::mem::take(table);
        let columns = rows.iter().map(Vec::len).max().unwrap_or_default();
        let missing: usize = rows.iter().map(|r| columns - r.len()).sum();
        if missing <= *room {
            *room -= missing;
            for row in &mut rows {
                let kind = row.first().map_or(BlockKind::TableRow, |b| b.kind);
                let borderless = row
                    .last()
                    .is_some_and(|b| b.cell.is_some_and(|c| c.borderless));
                row.resize_with(columns, || {
                    let mut empty = empty_cell(kind);
                    if let Some(cell) = &mut empty.cell {
                        cell.borderless = borderless;
                    }
                    empty
                });
            }
        }
        out.extend(flatten(rows));
    };
    for mut block in blocks {
        if let Some(cell) = block.cell {
            if !is_table_kind(block.kind) {
                block.kind = BlockKind::TableRow;
            }
            if cell.table_start {
                flush(&mut table, &mut out, &mut room);
            }
            match table.last_mut() {
                Some(row) if !cell.row_start => row.push(block),
                _ => table.push(vec![block]),
            }
            continue;
        }
        if is_table_kind(block.kind) {
            let extra = block.text.matches('|').count();
            if extra <= room {
                room -= extra;
                // A header after rows began a table of its own.
                if block.kind == BlockKind::TableHeader && !table.is_empty() {
                    flush(&mut table, &mut out, &mut room);
                }
                table.push(split_row(&block, block.kind));
                continue;
            }
        }
        flush(&mut table, &mut out, &mut room);
        out.push(block);
    }
    flush(&mut table, &mut out, &mut room);
    out
}

/// The text of `blocks` as the content of one cell, a line for each.
fn joined(blocks: &[Block]) -> Block {
    let mut out = Block::default();
    for (i, block) in blocks.iter().enumerate() {
        if i > 0 {
            let same_row = block.cell.is_some_and(|c| !c.row_start);
            let end = out.text.len();
            out.insert_styled(
                end,
                if same_row { " " } else { "\n" },
                InlineStyle::default(),
            );
        }
        out.append_block(block);
    }
    out
}

/// Where a cell is drawn, against the left edge of the message.
#[derive(Clone, Debug, PartialEq)]
pub struct Frame {
    pub x: f32,
    pub w: f32,
    /// The cells of its row.
    pub row: Range<usize>,
    pub last_row: bool,
}

/// The place of every cell in a message `width` wide; empty without tables.
pub fn frames(blocks: &[Block], width: f32, default_rtl: bool) -> Vec<Option<Frame>> {
    if blocks.iter().all(|b| b.cell.is_none()) {
        return Vec::new();
    }
    let mut out = vec![None; blocks.len()];
    let mut at = 0;
    while at < blocks.len() {
        let Some(table) = range_at(blocks, at) else {
            at += 1;
            continue;
        };
        at = table.end;
        let rtl = match dir_at(blocks, table.start) {
            BlockDir::Rtl => true,
            BlockDir::Ltr => false,
            BlockDir::Auto => blocks[table.start].resolved_rtl(default_rtl),
        };
        let rows = rows(blocks, table);
        let widths = column_widths(blocks, &rows, width);
        for (r, row) in rows.iter().enumerate() {
            let mut from = 0.0;
            for (i, w) in row.clone().zip(&widths) {
                out[i] = Some(Frame {
                    x: if rtl { width - from - w } else { from },
                    w: *w,
                    row: row.clone(),
                    last_row: r + 1 == rows.len(),
                });
                from += w;
            }
        }
    }
    out
}

fn weights(blocks: &[Block], rows: &[Range<usize>]) -> Vec<u16> {
    let columns = rows.iter().map(|r| r.len()).max().unwrap_or_default();
    let given: Vec<Option<u16>> = (0..columns)
        .map(|c| {
            rows.iter()
                .filter(|r| c < r.len())
                .filter_map(|r| blocks[r.start + c].cell?.width)
                .max()
        })
        .collect();
    let known: Vec<u32> = given.iter().flatten().map(|w| u32::from(*w)).collect();
    let average = match known.len() {
        0 => DEFAULT_WEIGHT,
        n => (known.iter().sum::<u32>() / n as u32).clamp(1, 10_000) as u16,
    };
    given
        .into_iter()
        .map(|w| w.unwrap_or(average).max(1))
        .collect()
}

fn column_widths(blocks: &[Block], rows: &[Range<usize>], width: f32) -> Vec<f32> {
    let weights = weights(blocks, rows);
    let total: f32 = weights.iter().map(|w| f32::from(*w)).sum();
    let mut out: Vec<f32> = weights
        .iter()
        .map(|w| (width * f32::from(*w) / total.max(1.0)).max(MIN_CELL))
        .collect();
    let sum: f32 = out.iter().sum();
    if sum > width {
        for w in &mut out {
            *w *= width / sum;
        }
    }
    out
}

/// Each column's share of the table in whole percent, or nothing when no width
/// was ever chosen.
pub fn percents(blocks: &[Block], rows: &[Range<usize>]) -> Option<Vec<u16>> {
    if !rows
        .iter()
        .flat_map(|r| &blocks[r.clone()])
        .any(|b| b.cell.is_some_and(|c| c.width.is_some()))
    {
        return None;
    }
    let weights = weights(blocks, rows);
    let total: u32 = weights.iter().map(|w| u32::from(*w)).sum();
    Some(
        weights
            .iter()
            .map(|w| ((u32::from(*w) * 100 + total / 2) / total.max(1)).clamp(1, 100) as u16)
            .collect(),
    )
}

impl RichDocument {
    /// Whether the caret is in a cell.
    pub fn in_table(&self) -> bool {
        self.blocks
            .get(self.selection.focus.block)
            .is_some_and(|b| b.cell.is_some())
    }

    /// Whether deleting from `start` to `end` keeps the cells it passes.
    pub(super) fn keeps_cells(start: DocPos, first: &Block, end: DocPos, last: &Block) -> bool {
        start.block != end.block && (first.cell.is_some() || last.cell.is_some())
    }

    /// What is left after `delete_across_cells`, for the size check before it.
    /// `total` is the number of blocks and bytes now, `first` the first block of
    /// the selection with the length of the last.
    pub(super) fn geometry_across_cells(
        (start, end): (DocPos, DocPos),
        total: (usize, usize),
        selected_text: usize,
        (first, last_len): (&Block, usize),
        next_is_hr_or_end: bool,
    ) -> PostDeleteGeometry {
        let whole = start == DocPos::new(0, 0) && end == DocPos::new(total.0 - 1, last_len);
        PostDeleteGeometry {
            blocks_after_del: if whole { 1 } else { total.0 },
            bytes_after_del: if whole {
                0
            } else {
                total.1.saturating_sub(selected_text)
            },
            start_kind: if whole {
                BlockKind::Paragraph
            } else {
                first.kind
            },
            caret_is_hr: !whole && first.kind == BlockKind::HorizontalRule,
            before_len: start.offset,
            after_len: 0,
            next_after_del_is_hr_or_end: whole || next_is_hr_or_end,
            in_cell: !whole && first.cell.is_some(),
        }
    }

    /// Clears a selection that begins or ends in a cell. The cells stay, unless
    /// the whole message was selected.
    pub(super) fn delete_across_cells(
        blocks: &mut Vec<Block>,
        selection: &mut DocSelection,
        start: DocPos,
        end: DocPos,
    ) -> (DocPos, usize) {
        let bytes = |b: &[Block]| b.iter().map(|b| b.text.len()).sum::<usize>();
        let before = bytes(&blocks[start.block..=end.block]);
        let whole = start == DocPos::new(0, 0)
            && end.block + 1 == blocks.len()
            && end.offset == blocks[end.block].text.len();
        if whole {
            *blocks = vec![Block::default()];
            *selection = DocSelection::default();
            return (DocPos::default(), before);
        }
        for i in start.block..=end.block {
            let len = blocks[i].text.len();
            let from = if i == start.block { start.offset } else { 0 };
            let to = if i == end.block { end.offset } else { len };
            blocks[i].delete_range(from, to);
        }
        let after = bytes(&blocks[start.block..=end.block]);
        *selection = DocSelection::collapsed(start);
        (start, before - after)
    }

    /// Backspace at the start of a cell, or right below a table: the caret goes
    /// to the text before it and no cell is merged. Backspace in the first cell
    /// of an empty table removes the table.
    pub(super) fn backspace_at_table(&mut self) -> bool {
        let at = self.selection.focus.block;
        let before = at.checked_sub(1);
        let above = before.is_some_and(|i| self.blocks[i].cell.is_some());
        match self.blocks[at].cell {
            None if !above => return false,
            None => {
                let empty =
                    self.blocks[at].text.is_empty() && self.blocks[at].kind == BlockKind::Paragraph;
                let followed = self
                    .blocks
                    .get(at + 1)
                    .is_some_and(|next| next.cell.is_none());
                if empty && followed {
                    let _ = self.replace_blocks(at..at + 1, Vec::new());
                }
            }
            Some(_) => {
                let table = range_at(&self.blocks, at).unwrap_or(at..at + 1);
                if at == table.start {
                    if self.blocks[table].iter().all(|b| b.text.is_empty()) {
                        let _ = self.delete_table();
                    }
                    return true;
                }
            }
        }
        if let Some(before) = before {
            let end = self.blocks[before].text.len();
            self.set_selection(DocSelection::collapsed(DocPos::new(before, end)));
        }
        true
    }

    /// Whether Delete at the end of the block at `at` would merge a cell.
    pub(super) fn cell_follows(&self, at: usize) -> bool {
        self.blocks[at].cell.is_some() || self.blocks.get(at + 1).is_some_and(|b| b.cell.is_some())
    }

    /// Puts pasted blocks into a cell, or a pasted table into the message.
    pub(super) fn try_insert_cells(
        &mut self,
        incoming: &[Block],
    ) -> std::result::Result<(), &'static str> {
        let geom = self.post_delete_geometry();
        if geom.in_cell {
            let content = joined(incoming);
            let added = content.text.len();
            return self.commit_checked_edit(
                geom.blocks_after_del,
                geom.bytes_after_del.saturating_add(added),
                EditGroup::None,
                |blocks, selection| {
                    let (pos, removed) = Self::delete_selection_in_blocks(blocks, selection);
                    let block = &mut blocks[pos.block];
                    let tail = block.slice(pos.offset, block.text.len());
                    block.delete_range(pos.offset, block.text.len());
                    block.append_block(&content);
                    let caret = block.text.len();
                    block.append_block(&tail);
                    *selection = DocSelection::collapsed(DocPos::new(pos.block, caret));
                    ((), added as isize - removed as isize)
                },
            );
        }
        let mut with = incoming.to_vec();
        if let Some(cell) = with.first_mut().and_then(|b| b.cell.as_mut()) {
            cell.table_start = true;
            cell.row_start = true;
        }
        let with = normalize(with);
        let added: usize = with.iter().map(|b| b.text.len()).sum();
        let count = with.len() + 2;
        self.commit_checked_edit(
            geom.blocks_after_del.saturating_add(count),
            geom.bytes_after_del
                .saturating_add(added)
                .saturating_add(count),
            EditGroup::None,
            |blocks, selection| {
                let (pos, removed) = Self::delete_selection_in_blocks(blocks, selection);
                let current = &blocks[pos.block];
                let head = current.slice(0, pos.offset);
                let mut tail = current.slice(pos.offset, current.text.len());
                if tail.kind == BlockKind::HorizontalRule {
                    tail = Block::default();
                }
                let mut put = Vec::with_capacity(count);
                if !head.text.is_empty() || head.kind == BlockKind::HorizontalRule {
                    put.push(head);
                }
                put.extend(with);
                for block in &mut put {
                    block.touch();
                }
                let caret = pos.block + put.len();
                put.push(tail);
                blocks.splice(pos.block..pos.block + 1, put);
                *selection = DocSelection::collapsed(DocPos::new(caret, 0));
                ((), added as isize - removed as isize)
            },
        )
    }

    /// Puts an empty table with a header row at the caret, below the text there.
    pub fn insert_table_sized(
        &mut self,
        rows: usize,
        columns: usize,
    ) -> std::result::Result<(), &'static str> {
        let (rows, columns) = (rows.clamp(1, MAX_SIDE), columns.clamp(1, MAX_SIDE));
        let focus = self.selection.focus.block;
        let at = match range_at(&self.blocks, focus) {
            Some(table) => table.end,
            None => focus + usize::from(!self.blocks[focus].text.is_empty()),
        };
        let mut with = flatten(
            (0..rows)
                .map(|r| {
                    let kind = if r == 0 {
                        BlockKind::TableHeader
                    } else {
                        BlockKind::TableRow
                    };
                    (0..columns).map(|_| empty_cell(kind)).collect()
                })
                .collect(),
        );
        with.push(Block::default());
        self.replace_blocks(at..at, with)?;
        self.set_selection(DocSelection::collapsed(DocPos::new(at, 0)));
        tracing::debug!(event = "compose.table", action = "insert", rows, columns);
        Ok(())
    }

    /// Changes the table around the caret in one step to undo. `change` gets its
    /// rows with the row and column of the caret, and answers the cell to go to.
    fn edit_table(
        &mut self,
        action: &'static str,
        change: impl FnOnce(&mut Vec<Vec<Block>>, usize, usize) -> Option<(usize, usize)>,
    ) -> std::result::Result<bool, &'static str> {
        if self.is_composing() {
            self.ime_cancel();
        }
        let Some((table, row, column)) = position(&self.blocks, self.selection.focus.block) else {
            return Ok(false);
        };
        let mut cells: Vec<Vec<Block>> = rows(&self.blocks, table.clone())
            .into_iter()
            .map(|r| self.blocks[r].to_vec())
            .collect();
        let Some((row, column)) = change(&mut cells, row, column) else {
            return Ok(false);
        };
        cells.retain(|r| !r.is_empty());
        let caret = cells.iter().take(row).map(Vec::len).sum::<usize>() + column;
        let (rows, columns) = (cells.len(), cells.first().map_or(0, Vec::len));
        let gone = cells.is_empty();
        let mut with = flatten(cells);
        // The caret needs a paragraph of its own where nothing follows.
        if gone && self.blocks.get(table.end).is_none_or(|b| b.cell.is_some()) {
            with.push(Block::default());
        }
        let start = table.start;
        self.replace_blocks(table, with)?;
        let at = (start + if gone { 0 } else { caret }).min(self.blocks.len() - 1);
        self.set_selection(DocSelection::collapsed(DocPos::new(at, 0)));
        tracing::debug!(event = "compose.table", action, rows, columns);
        Ok(true)
    }

    pub fn insert_row(&mut self, below: bool) -> std::result::Result<bool, &'static str> {
        self.edit_table("insert-row", |rows, row, column| {
            let at = row + usize::from(below);
            let new = rows[row]
                .iter()
                .map(|model| {
                    let mut cell = empty_cell(BlockKind::TableRow);
                    cell.align = model.align;
                    cell.dir = model.dir;
                    if let Some(old) = model.cell {
                        cell.cell = Some(old.like());
                    }
                    cell
                })
                .collect();
            rows.insert(at, new);
            Some((at, column))
        })
    }

    pub fn delete_row(&mut self) -> std::result::Result<bool, &'static str> {
        self.edit_table("delete-row", |rows, row, column| {
            rows.remove(row);
            Some((row.min(rows.len().saturating_sub(1)), column))
        })
    }

    pub fn insert_column(&mut self, after: bool) -> std::result::Result<bool, &'static str> {
        self.edit_table("insert-column", |rows, row, column| {
            let at = column + usize::from(after);
            for cells in rows.iter_mut() {
                let mut cell = empty_cell(cells.first().map_or(BlockKind::TableRow, |b| b.kind));
                if let Some(old) = cells.get(column).and_then(|model| model.cell) {
                    cell.cell = Some(old.like());
                }
                cell.dir = cells.first().map_or(BlockDir::Auto, |b| b.dir);
                cells.insert(at.min(cells.len()), cell);
            }
            Some((row, at))
        })
    }

    pub fn delete_column(&mut self) -> std::result::Result<bool, &'static str> {
        self.edit_table("delete-column", |rows, row, column| {
            for cells in rows.iter_mut() {
                if column < cells.len() {
                    cells.remove(column);
                }
            }
            let last = rows
                .get(row)
                .map_or(0, |cells| cells.len().saturating_sub(1));
            Some((row, column.min(last)))
        })
    }

    pub fn delete_table(&mut self) -> std::result::Result<bool, &'static str> {
        self.edit_table("delete", |rows, _, _| {
            rows.clear();
            Some((0, 0))
        })
    }

    /// Aligns every cell of the column with the caret.
    pub fn align_column(&mut self, align: TextAlign) -> std::result::Result<bool, &'static str> {
        self.edit_table("align-column", |rows, row, column| {
            for cell in rows.iter_mut().filter_map(|cells| cells.get_mut(column)) {
                cell.align = align;
            }
            Some((row, column))
        })
    }

    /// Makes the column with the caret wider or narrower against the others.
    pub fn resize_column(&mut self, wider: bool) -> std::result::Result<bool, &'static str> {
        let Some((table, _, _)) = position(&self.blocks, self.selection.focus.block) else {
            return Ok(false);
        };
        let mut widths = weights(&self.blocks, &rows(&self.blocks, table));
        self.edit_table("resize-column", |rows, row, column| {
            let width = widths.get_mut(column)?;
            let scaled = f32::from(*width) * if wider { 1.25 } else { 0.8 };
            *width = scaled.round().clamp(10.0, 10_000.0) as u16;
            for cells in rows.iter_mut() {
                for (block, width) in cells.iter_mut().zip(&widths) {
                    if let Some(cell) = &mut block.cell {
                        cell.width = Some(*width);
                    }
                }
            }
            Some((row, column))
        })
    }

    /// Goes to the next cell, or the one before, with its text selected. A Tab
    /// in the last cell adds a row. False outside a table.
    pub fn go_to_cell(&mut self, back: bool) -> std::result::Result<bool, &'static str> {
        let at = self.selection.focus.block;
        let Some(table) = range_at(&self.blocks, at) else {
            return Ok(false);
        };
        let next = if back {
            at.max(table.start + 1) - 1
        } else if at + 1 < table.end {
            at + 1
        } else {
            self.insert_row(true)?;
            table.end
        };
        let end = self.blocks[next].text.len();
        self.set_selection(DocSelection {
            anchor: DocPos::new(next, 0),
            focus: DocPos::new(next, end),
        });
        Ok(true)
    }

    /// Makes the selected rows header or ordinary rows. Paragraphs become rows,
    /// with a cell for each part between `|`.
    pub(super) fn set_row_kind(
        &mut self,
        kind: BlockKind,
    ) -> std::result::Result<(), &'static str> {
        let selection = self.selection;
        let (a, b) = selection.ordered();
        let row_of = |at: usize| {
            range_at(&self.blocks, at)
                .and_then(|t| rows(&self.blocks, t).into_iter().find(|r| r.contains(&at)))
                .unwrap_or(at..at + 1)
        };
        let range = row_of(a.block).start..row_of(b.block).end;
        let all_cells = self.blocks[range.clone()].iter().all(|b| b.cell.is_some());
        let mut with = Vec::new();
        for block in &self.blocks[range.clone()] {
            if block.cell.is_some() {
                with.push(Block {
                    kind,
                    ..block.clone()
                });
            } else if block.kind == BlockKind::HorizontalRule {
                with.push(block.clone());
            } else {
                let mut cells = split_row(block, kind);
                if let Some(cell) = cells.first_mut().and_then(|b| b.cell.as_mut()) {
                    cell.row_start = true;
                }
                with.extend(cells);
            }
        }
        if range.end == self.blocks.len() {
            with.push(Block::default());
        }
        let start = range.start;
        self.replace_blocks(range, with)?;
        self.set_selection(if all_cells {
            selection
        } else {
            DocSelection::collapsed(DocPos::new(start, 0))
        });
        Ok(())
    }
}
