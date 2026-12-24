//! The order of each folder's message list. A folder without one of its own
//! uses the order chosen for every folder.
use super::*;
use crate::list_sort::MailSort;
use std::collections::HashMap;

/// `folder id -> order` of one account.
pub type FolderSorts = HashMap<String, MailSort>;

impl Store {
    /// The folders of `account` with an order of their own.
    pub fn folder_mail_sorts(&self, account: &str) -> Result<FolderSorts> {
        let Some(raw) = self.db.get(key(&["mail-sorts", account]))? else {
            return Ok(FolderSorts::new());
        };
        Ok(self
            .unpack(&raw)?
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(folder, sort)| Some((folder.clone(), MailSort::parse(sort.as_str()?))))
            .collect())
    }

    /// Saves one folder's order, never for an account already removed.
    pub fn save_folder_mail_sort(&self, account: &str, folder: &str, sort: MailSort) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            let at = key(&["mail-sorts", account]);
            let mut all = match tx.get_for_update(&at, true)? {
                Some(raw) => self.unpack(&raw)?,
                None => json!({}),
            };
            if !all.is_object() {
                all = json!({});
            }
            all[folder] = json!(sort.encode());
            tx.put(at, self.pack(&all))?;
            self.commit(tx)
        })
    }

    /// One order for every folder of every account: folders lose their own.
    pub fn set_mail_sort_everywhere(&self, sort: MailSort) -> Result<()> {
        self.set_mail_sort(sort)?;
        for account in self.accounts()? {
            self.db.delete(key(&["mail-sorts", &account.id]))?;
        }
        Ok(())
    }

    /// Renamed and moved folders keep their order.
    pub(super) fn move_mail_sorts_in_tx(
        &self,
        tx: &Tx,
        account: &str,
        moves: &HashMap<String, String>,
    ) -> Result<()> {
        let at = key(&["mail-sorts", account]);
        let Some(raw) = tx.get_for_update(&at, true)? else { return Ok(()) };
        let all = self.unpack(&raw)?;
        let Some(old) = all.as_object() else { return Ok(()) };
        // Folders that moved are written last: one that took the name of
        // another folder that moved away keeps its own order.
        let (moved, kept): (Vec<_>, Vec<_>) = old.iter().partition(|(folder, _)| moves.contains_key(*folder));
        if moved.is_empty() {
            return Ok(());
        }
        let mut new = serde_json::Map::new();
        for (folder, sort) in kept.into_iter().chain(moved) {
            new.insert(moves.get(folder).unwrap_or(folder).clone(), sort.clone());
        }
        tx.put(at, self.pack(&Value::Object(new)))?;
        Ok(())
    }
}
