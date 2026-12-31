use super::*;

impl RichDocument {
    pub fn copy_format(&self) -> InlineStyle {
        let (start, end) = self.selection.ordered();
        let mut style = if start == end {
            self.current_typing_style()
        } else {
            self.blocks[start.block].style_at_probe(start.offset, true)
        };
        style.link = None;
        style.picture = None;
        style
    }

    pub fn paint_format(&mut self, style: &InlineStyle) {
        self.apply_inline(|target| {
            if target.picture.is_none() {
                let link = target.link.take();
                *target = style.clone();
                target.link = link;
                target.picture = None;
            }
        });
    }

    pub fn insert_table(&mut self) -> std::result::Result<(), &'static str> {
        self.insert_table_sized(2, 2)
    }

    pub fn set_selected_alt(&mut self, alt: &str) -> bool {
        let (a, b) = self.selection.ordered();
        if a.block != b.block || self.plain_text_mode {
            return false;
        }
        let Some(index) = self.blocks[a.block]
            .spans
            .iter()
            .position(|s| s.start == a.offset && s.end == b.offset && s.style.picture.is_some())
        else {
            return false;
        };
        self.push_undo(EditGroup::None);
        let block = &mut self.blocks[a.block];
        if let Some(pic) = &mut block.spans[index].style.picture {
            pic.alt = alt
                .trim()
                .chars()
                .filter(|c| !c.is_control() && !crate::bidi::is_bidi_control(*c))
                .take(512)
                .collect();
        }
        block.touch();
        self.revision = self.revision.wrapping_add(1);
        true
    }
}
