//! Many outgoing messages written at once, and the contacts they go to.
use super::*;

impl Store {
    /// Whether a folder keeps marks of our own on its server, as far as known.
    pub(crate) fn keeps_marks(&self, account: &str, folder: &str) -> bool {
        self.db
            .get(key(&["cursor", account, folder]))
            .ok()
            .flatten()
            .and_then(|raw| self.unpack(&raw).ok())
            .is_none_or(|c| c["value"]["keywords"] != false)
    }
    pub(crate) fn notice_closed(&self, name: &str) -> bool {
        matches!(self.db.get(key(&["settings", "notice", name])), Ok(Some(_)))
    }
    pub(crate) fn close_notice(&self, name: &str) -> Result<()> {
        Ok(self.db.put(key(&["settings", "notice", name]), b"1")?)
    }
    /// New messages for the Outbox, on disk together or not at all.
    pub(crate) fn queue_drafts(&self, account: &str, drafts: &[Value]) -> Result<()> {
        self.retrying(|| {
            let tx = self.synced_tx();
            if tx
                .get_for_update(key(&["account", account]), true)?
                .is_none()
            {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            for draft in drafts {
                let id = latest_id();
                let mut draft = draft.clone();
                draft["id"] = json!(id);
                draft["revision"] = json!(1);
                self.index_send(&tx, account, &id, &draft, false)?;
                tx.put(Self::record_key(account, "drafts", &id), self.pack(&draft))?;
            }
            self.commit(tx)?;
            self.changed("drafts");
            Ok(())
        })
    }

    /// The contacts of the account and the ones kept only in Bareed.
    pub(crate) fn merge_contacts(&self, account: &str) -> Result<Vec<Value>> {
        let mut all = vec![];
        for scope in [account, crate::calendar::LOCAL] {
            for hit in self.rows(key(&["record", scope, "people"])) {
                all.push(self.unpack(&hit?.1)?);
            }
        }
        Ok(all)
    }
}
