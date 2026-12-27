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

/// A search kept in the folder pane.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct SavedSearch {
    pub name: String,
    pub query: String,
    /// One of `search::SCOPES`.
    pub scope: String,
    /// The folder searched, when the scope starts from one; empty otherwise.
    #[serde(default)]
    pub folder: String,
}

impl Store {
    pub fn saved_searches(&self, account: &str) -> Result<Vec<SavedSearch>> {
        let Some(raw) = self.db.get(key(&["saved-searches", account]))? else {
            return Ok(vec![]);
        };
        Ok(serde_json::from_value(self.unpack(&raw)?).unwrap_or_default())
    }

    /// Saves [`Self::saved_searches`], never for an account already removed.
    pub fn save_searches(&self, account: &str, searches: &[SavedSearch]) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(key(&["account", account]), true)?.is_none() {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            tx.put(key(&["saved-searches", account]), self.pack(&json!(searches)))?;
            self.commit(tx)
        })
    }
}

impl Store {
    /// A Graph delta link completes a round. IMAP writes coverage only after
    /// the last batch, and keeps a scan checkpoint across interruptions.
    pub(crate) fn folder_search_partial(&self, account: &str, provider: &str, folder: &str) -> Result<bool> {
        let state = |kind: &str| -> Result<Value> {
            self.db
                .get(key(&[kind, account, folder]))?
                .map(|raw| self.unpack(&raw))
                .transpose()
                .map(Option::unwrap_or_default)
        };
        Ok(match provider {
            "outlook" => {
                let cursor = state("cursor")?;
                !cursor["value"].is_string()
                    || cursor["schema"].as_u64() != Some(crate::provider::graph::SYNC_SCHEMA_VERSION as u64)
            }
            "imap" | "proton" => {
                state("sync-scan")?["value"]["remaining"].is_number() || state("folder-coverage")?.is_null()
            }
            _ => false,
        })
    }
}

#[test]
fn only_unfinished_provider_rounds_need_server_mail() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let partial = |provider| store.folder_search_partial("a", provider, "Inbox").unwrap();
    assert!(!partial("local"));
    assert!(partial("outlook"));
    store.set_cursor("a", "Inbox", &json!({"next":"page2"})).unwrap();
    assert!(partial("outlook"));
    store.set_cursor("a", "Inbox", &json!("delta")).unwrap();
    assert!(!partial("outlook"));
    store.folder_coverage("a", "Inbox", &json!({"read":true})).unwrap();
    store.set_scan_if_gen("a", "Inbox", &json!({"modseq":99}), 0).unwrap();
    assert!(!partial("imap"));
    store
        .set_scan_if_gen("a", "Inbox", &json!({"remaining":10}), 0)
        .unwrap();
    assert!(partial("imap"));
}
