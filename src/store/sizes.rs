//! Sizes Microsoft does not tell while mail is listed. Messages without one
//! wait in `sizeless`, and are asked about after a sync.
use super::file_text::Asked;
use super::*;

/// Summaries looked at in one go for mail stored by an earlier version.
const OLDER_AT_ONCE: usize = 2_000;

impl Store {
    /// Up to `limit` messages whose size is not known, as (ID, remote ID).
    pub fn unsized_mail(&self, account: &str, limit: usize) -> Result<Vec<(String, String)>> {
        self.queue_older_mail(account)?;
        let now = chrono::Utc::now().timestamp_micros();
        let mut out = vec![];
        for row in self.rows(key(&["sizeless", account])) {
            let (k, value) = row?;
            let tried = Asked::read(&value).tried;
            if tried > 0 && (0..super::unlisted::LET_OTHERS).contains(&now.saturating_sub(tried)) {
                continue;
            }
            let parts = split_key(&k);
            let Some(id) = parts.get(2).and_then(|id| std::str::from_utf8(id).ok()) else { continue };
            let msg = self.db.get(Self::record_key(account, "Mail", id))?.and_then(|b| self.unpack(&b).ok());
            match msg.map(|m| (crate::body_index::knows_size(&m), val(&m, "/remote"))) {
                Some((false, remote)) if !remote.is_empty() => out.push((id.to_owned(), remote)),
                // It is gone, or its size came with its files.
                _ => self.db.delete(&k)?,
            }
            if out.len() >= limit {
                break;
            }
        }
        Ok(out)
    }

    /// Queues mail of an earlier version, a part of the mailbox at a time.
    fn queue_older_mail(&self, account: &str) -> Result<()> {
        let place = key(&["sizes-queued", account]);
        let prefix = key(&["brief", account]);
        let begin = match self.db.get(&place)? {
            Some(at) if at.is_empty() => return Ok(()),
            Some(at) => at,
            None => prefix.clone(),
        };
        let mut opts = ReadOptions::default();
        if let Some(end) = prefix_end(&prefix) {
            opts.set_iterate_upper_bound(end);
        }
        for (n, row) in self.db.iterator_opt(IteratorMode::From(&begin, Direction::Forward), opts).enumerate() {
            let (k, bytes) = row?;
            if n >= OLDER_AT_ONCE {
                return Ok(self.db.put(&place, &k)?);
            }
            let Ok(brief) = self.unpack(&bytes) else { continue };
            if brief.get("sized").is_some() {
                continue;
            }
            let id = val(&brief, "/id");
            let known = brief["attach"] != true
                && self
                    .db
                    .get(Self::record_key(account, "Mail", &id))?
                    .and_then(|b| self.unpack(&b).ok())
                    .is_none_or(|m| crate::body_index::knows_size(&m));
            if !known {
                self.db.put(key(&["sizeless", account, &id]), b"")?;
            }
        }
        // Empty: the whole mailbox was gone through.
        Ok(self.db.put(&place, b"")?)
    }

    /// The server failed on these messages: others are asked about first. When
    /// it does so for days, they are not asked about again until they change.
    pub fn sizes_failed(&self, account: &str, ids: &[String]) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            for id in ids {
                let k = key(&["sizeless", account, id]);
                let Some(value) = tx.get_for_update(&k, true)? else { continue };
                let mut asked = Asked::read(&value);
                asked.failed();
                if asked.state == Asked::GIVEN_UP {
                    tx.delete(k)?;
                } else {
                    tx.put(k, asked.value())?;
                }
            }
            Ok(tx.commit()?)
        })
    }

    /// Keeps the sizes the server told. A message it told nothing about
    /// (None) is not asked for again until it changes.
    pub fn save_sizes(&self, account: &str, sizes: &[(String, String, Option<u64>)]) -> Result<()> {
        let mut sizes: Vec<_> = sizes.iter().collect();
        Self::sort_by_mail_key(account, &mut sizes, |s| s.0.as_str());
        self.retrying(|| {
            let tx = self.tx();
            let mut ctx = WriteBatchCtx { skip_rule_touch: true, ..Default::default() };
            let mut wrote = false;
            for (id, remote, size) in &sizes {
                let bytes = tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
                let old = bytes.map(|b| self.unpack(&b)).transpose()?;
                if let (Some(old), Some(size)) = (old.filter(|m| val(m, "/remote") == *remote), size) {
                    let mut msg = old.clone();
                    msg["size"] = json!(size);
                    self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
                    wrote = true;
                } else {
                    tx.delete(key(&["sizeless", account, id]))?;
                }
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            if wrote { self.commit(tx) } else { Ok(tx.commit()?) }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::search::parse;

    const FILE: &str = "2026-03-01T09:00:00Z";

    fn outlook() -> (tempfile::TempDir, Store) {
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        let folders = json!([{"id":"Inbox","name":"Inbox","role":"inbox"}]);
        s.save_config("a", &json!({"id":"a","provider":"outlook","email":"me@x.test","folders":folders})).unwrap();
        (tmp, s)
    }
    /// As Microsoft lists it: there are files, and not how many or how large.
    fn listed(remote: &str) -> Value {
        json!({"remote":remote,"folder":"Inbox","subject":"Plans","receivedDateTime":FILE,"hasAttachments":true,
            "from":{"emailAddress":{"name":"Ann","address":"ann@x.test"}},"body":{"content":"See the file"}})
    }
    fn find(s: &Store, query: &str) -> (Vec<String>, Missing) {
        let (rows, missing) = s
            .search_mail_sorted("a", &Scope::All, &parse(query).unwrap(), 0, 0, Default::default(), &|| false)
            .unwrap();
        (rows.into_iter().map(|e| e.id).collect(), missing)
    }
    const NO_SIZE: Missing =
        Missing { indexing: false, sizes: true, files: false, reading: false, unreadable: false, unjudged: false, listing: 0 };

    #[test]
    fn mail_of_an_unknown_size_is_told_about_until_the_server_says_it() {
        let (_tmp, s) = outlook();
        s.ingest("a", "1", listed("r1"), &[]).unwrap();
        // Neither found nor silently left out, whichever way it is asked.
        for query in ["size:>5mb", "size:<100kb", "-size:>5mb", "lunch OR size:>5mb", "-size:>5mb size:<100kb"] {
            // A plain word also looks at the names of files, which are not here.
            let missing = Missing { listing: usize::from(query.contains("lunch")), ..NO_SIZE };
            assert_eq!(find(&s, query), (vec![], missing), "{query}");
        }
        // What the size cannot change is not held up by it.
        let no_files = Missing { listing: 1, ..Default::default() };
        assert_eq!(find(&s, "plans OR size:>5mb"), (vec!["1".to_owned()], no_files));
        assert_eq!(find(&s, "from:bo size:>5mb"), (vec![], Missing::default()));

        assert_eq!(s.unsized_mail("a", 9).unwrap(), [("1".to_owned(), "r1".to_owned())]);
        let version = s.revision.load(Ordering::Acquire);
        s.save_sizes("a", &[("1".into(), "r1".into(), Some(6 << 20))]).unwrap();
        assert!(s.revision.load(Ordering::Acquire) > version, "the list is read again");
        assert_eq!(find(&s, "size:>5mb"), (vec!["1".to_owned()], Missing::default()));
        assert_eq!(find(&s, "size:<100kb"), (vec![], Missing::default()));
        assert!(s.unsized_mail("a", 9).unwrap().is_empty());
    }

    #[test]
    fn a_size_the_server_does_not_tell_is_asked_for_once() {
        let (_tmp, s) = outlook();
        s.ingest("a", "1", listed("r1"), &[]).unwrap();
        // Told for a copy the message no longer is.
        s.save_sizes("a", &[("1".into(), "old".into(), Some(10))]).unwrap();
        assert_eq!(find(&s, "size:>5mb").1, NO_SIZE);
        s.ingest("a", "2", listed("r2"), &[]).unwrap();
        s.save_sizes("a", &[("2".into(), "r2".into(), None)]).unwrap();
        assert!(s.unsized_mail("a", 9).unwrap().is_empty());
        assert_eq!(find(&s, "size:>5mb"), (vec![], NO_SIZE));
    }

    #[test]
    fn mail_stored_before_the_update_gets_its_size_too() {
        let (_tmp, s) = outlook();
        let mut picture = listed("r2");
        picture["hasAttachments"] = json!(false);
        picture["html"] = json!("<img src=\"cid:logo\">");
        let mut plain = listed("r3");
        plain["hasAttachments"] = json!(false);
        for (id, m) in [("1", listed("r1")), ("2", picture), ("3", plain)] {
            s.ingest("a", id, m, &[]).unwrap();
            // As an earlier version left it.
            let at = key(&["brief", "a", id]);
            let mut brief = s.unpack(&s.db.get(&at).unwrap().unwrap()).unwrap();
            brief.as_object_mut().unwrap().remove("sized");
            s.db.put(&at, s.pack(&brief)).unwrap();
            s.db.delete(key(&["sizeless", "a", id])).unwrap();
        }
        assert_eq!(find(&s, "size:>5mb"), (vec![], NO_SIZE));
        assert_eq!(find(&s, "size:<100kb").1, NO_SIZE);
        let waiting: Vec<String> = s.unsized_mail("a", 9).unwrap().into_iter().map(|w| w.0).collect();
        assert_eq!(waiting, ["1", "2"]);
        s.save_sizes("a", &[("1".into(), "r1".into(), Some(6 << 20)), ("2".into(), "r2".into(), Some(7 << 20))]).unwrap();
        let (mut found, missing) = find(&s, "size:>5mb");
        found.sort();
        assert_eq!((found, missing), (vec!["1".to_owned(), "2".to_owned()], Missing::default()));
        assert_eq!(find(&s, "size:<100kb").0, ["3"]);
    }

    #[test]
    fn a_file_name_is_told_about_until_the_files_are_listed() {
        let (_tmp, s) = outlook();
        s.ingest("a", "1", listed("r1"), &[]).unwrap();
        let no_files = Missing { files: true, ..Default::default() };
        assert_eq!(find(&s, "filename:roof"), (vec![], no_files));
        assert_eq!(find(&s, "from:bo filename:roof"), (vec![], Missing::default()));
        let files = json!([{"id":"f1","name":"Roof.pdf","size":900}]);
        s.set_attachments("a", "1", "r1", files, Value::Null).unwrap();
        assert_eq!(find(&s, "filename:roof"), (vec!["1".to_owned()], Missing::default()));
        assert_eq!(find(&s, "filename:floor"), (vec![], Missing::default()));
        assert!(s.unsized_mail("a", 9).unwrap().is_empty(), "the size came with the files");
    }
}
