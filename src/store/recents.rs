//! The searches made lately in each mailbox, kept on this computer only.
use super::*;

impl Store {
    /// The latest searches of `account`, newest first.
    pub fn recent_searches(&self, account: &str) -> Result<Vec<String>> {
        let Some(raw) = self.db.get(key(&["recent-searches", account]))? else {
            return Ok(vec![]);
        };
        Ok(serde_json::from_value(self.unpack(&raw)?).unwrap_or_default())
    }

    /// Saves [`Self::recent_searches`], never for an account already removed.
    pub fn save_recent_searches(&self, account: &str, searches: &[String]) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            let at = key(&["recent-searches", account]);
            if searches.is_empty() {
                tx.delete(at)?;
            } else {
                tx.put(at, self.pack(&json!(searches)))?;
            }
            self.commit(tx)
        })
    }
}
