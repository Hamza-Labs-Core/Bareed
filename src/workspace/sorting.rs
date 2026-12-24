//! The order of the message list, which each folder remembers for itself.
use super::*;
use crate::list_sort::MailSort;

/// "Use this order in every folder" of the sort menu.
const EVERY: &str = "Mail sort:every";

impl Workspace {
    /// The order of the folder shown: its own, or the one for every folder.
    fn folder_mail_sort(&self) -> MailSort {
        self.folder_mail_sorts
            .get(&self.current().id)
            .and_then(|folders| folders.get(&self.folder))
            .copied()
            .unwrap_or(self.default_mail_sort)
    }

    /// Takes up the order of the folder shown, before its list is read.
    pub(super) fn take_folder_sort(&mut self, ui: &Desktop) {
        self.mail_sort = self.folder_mail_sort();
        for (now, next, set) in [
            (ui.get_mail_sort_field(), self.mail_sort.field.as_str(), Desktop::set_mail_sort_field as fn(&Desktop, SharedString)),
            (ui.get_mail_sort_dir(), self.mail_sort.dir.as_str(), Desktop::set_mail_sort_dir),
        ] {
            if now != next {
                set(ui, next.into());
            }
        }
    }

    /// Applies a choice of the sort menu (such as `"Mail sort:from"` or
    /// `"Mail sort:asc"`) to the folder shown and reads its list again. What
    /// to save is left in `sort_save`.
    pub fn set_mail_sort(&mut self, choice: &str, ui: &Desktop) -> Result<bool> {
        if choice == EVERY {
            self.default_mail_sort = self.mail_sort;
            self.folder_mail_sorts.clear();
            self.sort_save = Some(format!("mail-sort:{}", self.mail_sort.encode()));
            ui.set_status(crate::i18n::tr("Every folder now uses this order.").into());
            return Ok(true);
        }
        let Some(next) = self.mail_sort.apply(choice) else {
            return Ok(false);
        };
        if self.section != "Mail" || !self.connected() || next == self.mail_sort {
            return Ok(true);
        }
        let account = self.current().id.clone();
        self.sort_save = serde_json::to_string(&(&account, &self.folder, next.encode()))
            .ok()
            .map(|saved| format!("folder-mail-sort:{saved}"));
        self.folder_mail_sorts.entry(account).or_default().insert(self.folder.clone(), next);
        self.refresh(ui)?;
        Ok(true)
    }

    /// Folders renamed or moved keep their order.
    pub(super) fn move_folder_sorts(&mut self, account: &str, renamed: &Value) {
        let Some(sorts) = self.folder_mail_sorts.get_mut(account) else { return };
        let (moved, mut kept): (Vec<_>, crate::store::FolderSorts) = {
            let (moved, kept): (Vec<_>, Vec<_>) =
                std::mem::take(sorts).into_iter().partition(|(folder, _)| renamed[folder.as_str()].is_string());
            (moved, kept.into_iter().collect())
        };
        kept.extend(moved.into_iter().filter_map(|(folder, sort)| Some((renamed[folder.as_str()].as_str()?.to_owned(), sort))));
        *sorts = kept;
    }
}
