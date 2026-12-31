//! Whole paragraphs put in place of others, for the signature of a message.

use super::{Block, DocPos, DocSelection, EditGroup, RichDocument};
use std::ops::Range;

/// Whether `a` and `b` read the same, whatever ids their pictures have: every
/// message has its own copy of a signature's pictures.
pub fn same(a: &[Block], b: &[Block]) -> bool {
    a.len() == b.len()
        && a.iter().zip(b).all(|(a, b)| {
            (a.kind, a.align, a.dir, a.indent, a.cell) == (b.kind, b.align, b.dir, b.indent, b.cell)
                && a.text == b.text
                && a.spans.len() == b.spans.len()
                && a.spans.iter().zip(&b.spans).all(|(x, y)| {
                    if (x.start, x.end) != (y.start, y.end) {
                        return false;
                    }
                    let (mut x, mut y) = (x.style.clone(), y.style.clone());
                    x.picture.take().is_some() == y.picture.take().is_some() && x == y
                })
        })
}

impl RichDocument {
    /// A document that starts with `blocks`, as nothing the user did.
    pub fn from_blocks(blocks: Vec<Block>) -> Self {
        let mut doc = Self::new();
        doc.set_loaded_blocks(blocks);
        doc
    }

    /// Where `part` stands in the document, the last place if there are several.
    pub fn find_blocks(&self, part: &[Block]) -> Option<Range<usize>> {
        if part.is_empty() || part.len() > self.blocks.len() {
            return None;
        }
        let at = (0..=self.blocks.len() - part.len()).rev().find(|&i| same(&self.blocks[i..i + part.len()], part))?;
        Some(at..at + part.len())
    }

    /// Puts `with` in place of the paragraphs in `range`, as one step to undo.
    /// The caret stays in the text that is not replaced.
    pub fn replace_blocks(&mut self, range: Range<usize>, with: Vec<Block>) -> Result<(), &'static str> {
        if self.is_composing() {
            self.ime_cancel();
        }
        let range = range.start.min(self.blocks.len())..range.end.min(self.blocks.len());
        let bytes = |b: &[Block]| b.iter().map(|b| b.text.len()).sum::<usize>();
        let (gone, added) = (bytes(&self.blocks[range.clone()]), bytes(&with));
        let count = (self.blocks.len() - range.len() + with.len()).max(1);
        let text = self.cached_text_bytes - gone + added;
        self.commit_checked_edit(count, text + count - 1, EditGroup::None, |blocks, selection| {
            let len = with.len();
            blocks.splice(range.clone(), with);
            if blocks.is_empty() {
                blocks.push(Block::default());
            }
            for b in &mut blocks[range.start.min(count - 1)..(range.start + len).min(count)] {
                b.touch();
            }
            let moved = |pos: DocPos| {
                if pos.block < range.start {
                    pos
                } else if pos.block >= range.end {
                    DocPos::new(pos.block - range.len() + len, pos.offset)
                } else {
                    let block = range.start.saturating_sub(1).min(count - 1);
                    DocPos::new(block, blocks[block].text.len())
                }
            };
            *selection = DocSelection { anchor: moved(selection.anchor), focus: moved(selection.focus) };
            ((), added as isize - gone as isize)
        })
    }
}
