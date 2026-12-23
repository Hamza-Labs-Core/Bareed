//! Picking several messages with their check boxes, and dragging them all to
//! a folder. Ctrl, Shift and the keys pick through `pick_with` and
//! `shortcut`; a check box is the same selection, seen and changed row by row.
use super::*;

impl Workspace {
    /// A click on a row's check box. The boxes then stay on every row until
    /// one row is picked again. With Shift, every row from the one shown.
    /// The box of the row shown takes only that row out of the selection.
    pub fn tick_row(&mut self, i: usize, shift: bool, ui: &Desktop) -> Result<()> {
        if self.section != "Mail" || self.loading.rows_stale() {
            return Ok(());
        }
        let Some(row) = self.entries.get(i) else { return Ok(()) };
        ui.set_mail_active(false);
        match self.picked_row() {
            None => {
                // Nothing is shown here, though rows of other pages may be
                // picked: this one joins them.
                (self.row_id, self.row_child) = (row.id.clone(), row.child);
                self.anchor_off_page = false;
                self.checks = true;
                self.reconcile_extra_rows(ui);
                self.open_row(i, ui)?;
            }
            Some(anchor) if anchor == i && !shift => {
                if self.extra_rows.is_empty() {
                    self.checks = !self.checks;
                    self.sync_multi(ui);
                } else {
                    self.checks = true;
                    self.unpick_shown_row(ui)?;
                }
            }
            Some(_) => {
                self.checks = true;
                self.pick_with(i, !shift, shift, ui)?;
            }
        }
        self.sync_ribbon(ui);
        self.show_multi_status(ui);
        Ok(())
    }

    /// Takes the row shown out of a selection of several: the next picked row
    /// of this page is shown instead. With none here, the rest stay picked on
    /// their pages.
    pub(super) fn unpick_shown_row(&mut self, ui: &Desktop) -> Result<()> {
        if self.extra_rows.is_empty() {
            return Ok(());
        }
        let next = self.extra_rows.iter().enumerate().find_map(|(at, (id, child))| {
            self.entries.iter().position(|e| e.id == *id && e.child == *child).map(|row| (at, row))
        });
        if let Some((at, row)) = next {
            self.extra_rows.remove(at);
            self.open_row(row, ui)?;
        } else {
            self.anchor_off_page = true;
            self.row_id.clear();
            self.row_child = false;
            ui.set_picked(-1);
        }
        self.reconcile_extra_rows(ui);
        self.sync_ribbon(ui);
        self.show_multi_status(ui);
        Ok(())
    }

    /// The messages "Copy to" copies when they are more than the one the
    /// reading pane shows: every picked row's, or a whole conversation's.
    pub(super) fn copied_messages(&mut self, ui: &Desktop) -> Option<Vec<String>> {
        self.reconcile_extra_rows(ui);
        let target = self.list_target()?;
        let several = target.selection || (!target.conversation.is_empty() && self.focus.is_empty());
        (several && target.messages.len() > 1).then_some(target.messages)
    }

    /// A list row picked up to drag: what it stands for now is kept, so the
    /// drop moves these messages even if new mail shifts the list. A row of
    /// the selection takes the whole selection along; any other goes alone.
    pub fn begin_row_drag(&mut self, row: usize, ui: &Desktop) {
        let several = self.is_row_selected(row) && !self.extra_rows.is_empty();
        self.row_drag = self.entries.get(row).filter(|_| self.section == "Mail").and_then(|e| {
            let (target, folder) = if several {
                let target = self.list_target()?;
                // Rows of several folders: each message keeps its own.
                let folder = if target.cross_folder { String::new() } else { self.target_source(&target) };
                (target, folder)
            } else {
                let target = list_target(&self.section, &self.entries, &e.id, e.child, &self.selected_id, &self.selected)?;
                (target, if e.folder.is_empty() { self.folder.clone() } else { e.folder.clone() })
            };
            Some(RowDrag { target, folder })
        });
        self.drag_over("", false, ui);
    }

    /// Cancels an active row drag without performing any move or copy.
    pub fn cancel_row_drag(&mut self) {
        self.row_drag = None;
    }

    /// Says beside the pointer what letting go here does: how many messages
    /// go where, or why none can.
    pub fn drag_over(&self, onto: &str, copy: bool, ui: &Desktop) {
        let Some(drag) = &self.row_drag else { return };
        let n = drag.target.messages.len();
        let dest = self.folder_target(onto).filter(|f| !f.is_empty());
        let (text, ok) = match dest {
            None => (
                if copy {
                    crate::i18n::tr_n("Copy {} message", "Copy {} messages", n as i64)
                } else {
                    crate::i18n::tr_n("Move {} message", "Move {} messages", n as i64)
                },
                false,
            ),
            Some(dest) => match drag.refused(self, &dest, copy) {
                Some(why) => (crate::i18n::tr(why).to_owned(), false),
                None => {
                    let name = self.current().folders.iter().find(|f| f.0 == dest)
                        .map(|f| crate::i18n::format_folder_name(&f.0, &f.1, &f.2)).unwrap_or_default();
                    let n = drag.away_from(&dest).len();
                    let text = if copy {
                        crate::i18n::tr_n_fmt("Copy {0} message to {1}", "Copy {0} messages to {1}", n as i64, &[&n, &name])
                    } else {
                        crate::i18n::tr_n_fmt("Move {0} message to {1}", "Move {0} messages to {1}", n as i64, &[&n, &name])
                    };
                    (text, true)
                }
            },
        };
        ui.set_drop_text(text.into());
        ui.set_drop_ok(ok);
    }

    /// The messages picked up by [`Self::begin_row_drag`] dropped onto a
    /// folder of the pane: moved there, as the Move command moves them (and
    /// undone in the same way), or copied with Ctrl. The row is not opened.
    pub fn drop_rows(&mut self, _row: usize, onto: &str, copy: bool, _ui: &Desktop) -> Result<Option<Value>> {
        let Some(mut drag) = self.row_drag.take() else { return Ok(None) };
        if self.section != "Mail" {
            return Ok(None);
        }
        let Some(dest) = self.folder_target(onto).filter(|f| !f.is_empty()) else { return Ok(None) };
        match drag.refused(self, &dest, copy) {
            Some(ALREADY_HERE) => return Ok(None),
            Some(why) => return Err(crate::i18n::tr(why).into()),
            None => {}
        }
        // Of rows from several folders, those there already stay.
        drag.target.messages = drag.away_from(&dest);
        if copy {
            return Ok(Some(match &drag.target.messages[..] {
                [one] => json!({"op":"copy-message","id":one,"body":{"value":dest}}),
                all => json!({"op":"copy-message","body":{"messages":all,"value":dest}}),
            }));
        }
        Ok(Some(drag.target.job(&drag.folder, move_action(self.current(), &dest))))
    }
}

const ALREADY_HERE: &str = "Already in this folder";

/// What is being dragged from the list.
pub(super) struct RowDrag {
    target: ListTarget,
    /// The folder the messages were in; empty when they come from several.
    folder: String,
}
impl RowDrag {
    /// The messages not in `dest` yet.
    fn away_from(&self, dest: &str) -> Vec<String> {
        let folder = |id: &String| self.target.message_folders.get(id).unwrap_or(&self.folder);
        self.target.messages.iter().filter(|id| folder(id) != dest).cloned().collect()
    }
    /// Why `dest` can't take these messages, if it can't.
    fn refused(&self, w: &Workspace, dest: &str, copy: bool) -> Option<&'static str> {
        if self.away_from(dest).is_empty() {
            Some(ALREADY_HERE)
        } else if copy && !matches!(w.current().provider.as_str(), "outlook" | "imap") {
            Some("Copying needs a Microsoft or IMAP account.")
        } else if !w.destinations(if copy { "Copy to" } else { "Move" }).iter().any(|f| f.0 == dest) {
            Some("Choose an available folder.")
        } else {
            None
        }
    }
}
