//! Mail whose attachments the server has not listed yet. It waits in
//! `fileunlisted`, and the names are asked for after a sync, a part at a
//! time and the newest first, so that plain words find them. They are kept in
//! the message's `fileNames`, apart from `attachments`, which are downloaded.
use super::file_text::Asked;
use super::*;

/// How long a message the server failed on lets others go first.
const LET_OTHERS: i64 = 60 * 60 * 1_000_000;

impl Store {
    /// Notes whether the names of a message's files are still to come, as the
    /// message joins the index. To be called after `indexed_file_text`. Other
    /// providers send whole messages: there is nothing more to ask them for.
    pub(super) fn note_unlisted(&self, tx: &Tx, account: &str, id: &str, msg: &Value, provider: Option<&str>) -> Result<()> {
        let k = key(&["fileunlisted", account, id]);
        let noted = tx.get(&k)?.is_some();
        let waits = matches!(provider, Some("outlook" | "proton-native"))
            && !val(msg, "/remote").is_empty()
            && !msg["pendingPurge"].is_string()
            && search_more::has_unlisted_files(msg);
        if waits && !noted {
            tx.put(k, Asked { at: received_micros(msg), ..Default::default() }.value())?;
        } else if !waits && noted {
            tx.delete(k)?;
        }
        Ok(())
    }

    /// How many messages plain words may miss for the names of their files.
    pub(super) fn unlisted_count(&self, account: &str) -> usize {
        self.rows(key(&["fileunlisted", account])).count()
    }

    /// Up to `limit` messages whose files are to be listed, the newest first,
    /// as (ID, remote ID). Those that took too long are left out.
    pub fn unlisted_mail(&self, account: &str, limit: usize) -> Result<Vec<(String, String)>> {
        let now = chrono::Utc::now().timestamp_micros();
        let mut found = vec![];
        for row in self.rows(key(&["fileunlisted", account])) {
            let (k, value) = row?;
            let asked = Asked::read(&value);
            if asked.state != 0 || asked.tried > 0 && (0..LET_OTHERS).contains(&now.saturating_sub(asked.tried)) {
                continue;
            }
            if let [_, _, id] = split_key(&k).as_slice() {
                found.push((asked.tried, std::cmp::Reverse(asked.at), String::from_utf8_lossy(id).into_owned()));
            }
        }
        found.sort_unstable();
        let mut out = vec![];
        for (_, _, id) in found {
            if out.len() >= limit {
                break;
            }
            if let Some(remote) = self.unlisted_remote(account, &id)? {
                out.push((id, remote));
            }
        }
        Ok(out)
    }

    /// A message whose list of files took too long once, as (ID, remote ID).
    pub fn slow_unlisted(&self, account: &str) -> Result<Option<(String, String)>> {
        let Some(id) = self.slow_one("fileunlisted", account)? else { return Ok(None) };
        Ok(self.unlisted_remote(account, &id)?.map(|remote| (id, remote)))
    }

    fn unlisted_remote(&self, account: &str, id: &str) -> Result<Option<String>> {
        let msg = self.db.get(Self::record_key(account, "Mail", id))?.and_then(|b| self.unpack(&b).ok());
        let remote = msg.filter(search_more::has_unlisted_files).map(|m| val(&m, "/remote")).filter(|r| !r.is_empty());
        if remote.is_none() {
            // It is gone, or its files were downloaded.
            self.db.delete(key(&["fileunlisted", account, id]))?;
        }
        Ok(remote)
    }

    /// Keeps the names the server told, as (ID, remote ID, names). Null means
    /// that it has none to tell, as the message is gone or refused: nothing
    /// is missing then that could still come.
    pub fn save_file_names(&self, account: &str, told: &[(String, String, Value)]) -> Result<()> {
        if told.is_empty() {
            return Ok(());
        }
        let mut told: Vec<_> = told.iter().collect();
        Self::sort_by_mail_key(account, &mut told, |t| t.0.as_str());
        self.retrying(|| {
            let tx = self.tx();
            let mut ctx = WriteBatchCtx { skip_rule_touch: true, ..Default::default() };
            for (id, remote, names) in &told {
                let bytes = tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
                let Some(old) = bytes.map(|b| self.unpack(&b)).transpose()? else {
                    tx.delete(key(&["fileunlisted", account, id]))?;
                    continue;
                };
                // Told for a copy the message no longer is.
                if val(&old, "/remote") != *remote {
                    continue;
                }
                let mut msg = old.clone();
                msg["fileNames"] = if names.is_array() { names.clone() } else { json!([]) };
                self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            self.commit(tx)
        })
    }

    /// The list of files took too long: `slow_unlisted` finds the message, once.
    pub fn file_names_are_slow(&self, account: &str, id: &str) -> Result<()> {
        self.note_asked("fileunlisted", account, id, |asked| asked.state = Asked::SLOW)
    }

    /// The server failed on this message. When it does so for days, it is
    /// not asked again.
    pub fn file_names_failed(&self, account: &str, id: &str, remote: &str) -> Result<()> {
        let given_up = std::cell::Cell::new(false);
        self.note_asked("fileunlisted", account, id, |asked| {
            asked.failed();
            given_up.set(asked.state == Asked::GIVEN_UP);
        })?;
        if given_up.get() {
            self.save_file_names(account, &[(id.to_owned(), remote.to_owned(), Value::Null)])?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::parse;

    fn outlook() -> (tempfile::TempDir, Store) {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        let folders = json!([{"id":"Inbox","name":"Inbox","role":"inbox"}]);
        s.save_config("a", &json!({"id":"a","provider":"outlook","email":"me@x.test","folders":folders})).unwrap();
        (tmp, s)
    }
    fn listed(remote: &str, day: u32) -> Value {
        json!({"remote":remote,"folder":"Inbox","subject":"Plans","receivedDateTime":format!("2026-03-{day:02}T09:00:00Z"),
            "hasAttachments":true,"from":{"emailAddress":{"name":"Ann","address":"ann@x.test"}},"body":{"content":"See the file"}})
    }
    fn find(s: &Store, query: &str) -> (Vec<String>, Missing) {
        let (rows, missing) = s
            .search_mail_sorted("a", &Scope::All, &parse(query).unwrap(), 0, 0, Default::default(), &|| false)
            .unwrap();
        (rows.into_iter().map(|e| e.id).collect(), missing)
    }
    fn read(s: &Store, id: &str) {
        let old = s.mail_record("a", id).unwrap().unwrap();
        let mut new = old.clone();
        new["isRead"] = json!(true);
        let tx = s.tx();
        s.write_mail(&tx, "a", id, Some(&old), &new).unwrap();
        s.commit(tx).unwrap();
    }
    fn waiting(s: &Store) -> Vec<String> {
        s.unlisted_mail("a", 9).unwrap().into_iter().map(|w| w.0).collect()
    }
    fn told(id: &str, names: Value) -> (String, String, Value) {
        (id.to_owned(), format!("r{id}"), names)
    }

    #[test]
    fn listed_names_are_found_and_are_not_taken_for_downloaded_files() {
        let (_tmp, s) = outlook();
        for (id, day) in [("1", 1), ("2", 9), ("3", 5)] {
            s.ingest("a", id, listed(&format!("r{id}"), day), &[]).unwrap();
        }
        assert_eq!((waiting(&s), find(&s, "roof").1.listing), (vec!["2".to_owned(), "3".into(), "1".into()], 3));
        let names = json!([{"name":"Roof.pdf","size":9,"isInline":false},{"name":"logo.png","size":9,"isInline":true}]);
        // One was told for another copy, and one is gone from the server.
        s.save_file_names("a", &[told("1", names.clone()), told("2", Value::Null), ("3".into(), "old".into(), names)]).unwrap();
        assert_eq!(waiting(&s), ["3"]);
        assert!(s.mail_record("a", "1").unwrap().unwrap()["attachments"].is_null());
        for query in ["roof", "filename:roof"] {
            assert_eq!(find(&s, query).0, ["1"], "{query}");
        }
        assert!(find(&s, "logo").0.is_empty());
        s.save_file_names("a", &[told("3", json!([]))]).unwrap();
        for query in ["roof", "filename:floor"] {
            assert_eq!(find(&s, query).1, Missing::default(), "{query}");
        }
        // The names stay when the message is written again.
        read(&s, "1");
        assert_eq!((find(&s, "roof").0, waiting(&s)), (vec!["1".to_owned()], vec![]));
        // The files of a draft may have changed with it.
        let mut draft = listed("r4", 4);
        draft["isDraft"] = json!(true);
        s.merge_remote("a", "r4", &draft, &[]).unwrap();
        let id = s.remote_id("a", "r4").unwrap().unwrap();
        s.save_file_names("a", &[(id.clone(), "r4".into(), json!([{"name":"Attic.pdf"}]))]).unwrap();
        assert_eq!((find(&s, "attic").0, waiting(&s)), (vec![id.clone()], vec![]));
        s.merge_remote("a", "r4", &draft, &[]).unwrap();
        assert!(waiting(&s).is_empty(), "nothing changed");
        s.merge_remote("a", "r4", &json!({"subject":"Plans again"}), &[]).unwrap();
        assert_eq!(waiting(&s), [id]);
    }

    #[test]
    fn a_message_the_server_fails_on_lets_others_go_first_and_is_given_up_after_days() {
        let (_tmp, s) = outlook();
        s.ingest("a", "1", listed("r1", 1), &[]).unwrap();
        s.ingest("a", "2", listed("r2", 2), &[]).unwrap();
        s.file_names_failed("a", "2", "r2").unwrap();
        assert_eq!(waiting(&s), ["1"]);
        // Writing the message changes nothing about that.
        read(&s, "2");
        assert_eq!((waiting(&s), find(&s, "roof").1.listing), (vec!["1".to_owned()], 2));
        let hours = |n: i64| (chrono::Utc::now().timestamp_micros() - n * 60 * 60 * 1_000_000).to_be_bytes();
        for (since, left) in [(47, 2), (49, 1)] {
            let value = [0i64.to_be_bytes(), hours(2), hours(since)].concat();
            s.db.put(key(&["fileunlisted", "a", "2"]), value).unwrap();
            assert_eq!(waiting(&s), ["1", "2"], "an hour later, but last");
            s.file_names_failed("a", "2", "r2").unwrap();
            assert_eq!(find(&s, "roof").1.listing, left, "{since}");
        }
        s.file_names_are_slow("a", "1").unwrap();
        assert!(waiting(&s).is_empty());
        assert_eq!(s.slow_unlisted("a").unwrap(), Some(("1".to_owned(), "r1".to_owned())));
    }

    #[test]
    fn only_servers_that_list_files_apart_are_waited_for() {
        let (_tmp, s) = outlook();
        s.save_config("b", &json!({"id":"b","provider":"imap","email":"b@x.test","folders":[]})).unwrap();
        s.ingest("b", "1", listed("r1", 1), &[]).unwrap();
        assert_eq!(s.unlisted_count("b"), 0);
        s.ingest("a", "1", listed("", 1), &[]).unwrap();
        assert_eq!(s.unlisted_count("a"), 0);
    }
}
