//! Copies of open drafts whose changes are not saved. One is written when Bareed asks
//! about them on its way out, or when the session of the computer ends. Drafts stays as it
//! was until the user answers. If nobody can answer, the next start puts the copy in Drafts.
//!
//! They have a key family of their own, encrypted as everything else. A Bareed that does
//! not know it never reads it.
use super::*;

pub(super) const FAMILY: &str = "unsaved-draft";
/// An automatic save came while Bareed asks. Nothing of it was stored.
pub const HELD: &str = "Automatic saves wait for the answer.";

#[derive(Default)]
pub(super) struct Copies {
    /// Bareed asks what becomes of the changes: no automatic save goes into Drafts.
    held: bool,
    /// Copies that were saved, given up or replaced. One that is still being written is
    /// not stored after that. The same for automatic saves that a question overtook.
    over: std::collections::HashSet<String>,
    #[cfg(test)]
    refuses: bool,
    #[cfg(test)]
    refuses_removal: bool,
}

/// Whether a stored draft leaves by itself, or is leaving. One that failed is not.
fn on_its_way(d: &Value) -> bool {
    d["delivery"].is_string()
        || crate::timed::outbox_waiting(d)
        || d["sendAt"].is_number()
        || d["serverSchedule"].is_string()
        || crate::timed::checking(d)
}

fn copy_key(account: &str, draft: Option<&str>, copy: &str) -> Vec<u8> {
    key(&[FAMILY, account, draft.unwrap_or(""), copy])
}

impl Store {
    pub(super) fn copies(&self) -> std::sync::MutexGuard<'_, Copies> {
        self.unsaved_copies
            .lock()
            .unwrap_or_else(|e| e.into_inner())
    }
    /// Whether automatic saves wait. One that is being stored right now is stored when
    /// this returns, and one that comes later is refused with `HELD`.
    pub fn hold_autosave(&self, on: bool) {
        self.copies().held = on;
    }
    /// The same for one automatic save, as only its draft is asked about.
    pub fn stop_autosave(&self, save: &str) {
        self.copies().over.insert(save.to_owned());
    }
    /// All attachment bytes, including embedded pictures, are inside the
    /// encrypted draft record. Never expose a draft under both accounts.
    pub fn move_local_draft(&self, from: &str, to: &str, id: &str, revision: u64) -> Result<u64> {
        let next = self.retrying(|| {
            let tx = self.synced_tx();
            for account in [from, to] {
                if tx.get_for_update(key(&["account", account]), true)?.is_none() {
                    return Err(terminal_err(crate::i18n::tr("Account not found")));
                }
            }
            let source = Self::record_key(from, "drafts", id);
            let target = Self::record_key(to, "drafts", id);
            let bytes = tx.get_for_update(&source, true)?
                .ok_or_else(|| terminal_err(crate::i18n::tr("Draft no longer exists.")))?;
            let mut draft = self.unpack(&bytes)?;
            if draft["revision"].as_u64().unwrap_or(0) != revision
                || tx.get_for_update(&target, true)?.is_some()
                || on_its_way(&draft) || draft["outbox"] == true || draft["quoted"] == true
                || ["protonDraft", "replySource", "forwardSource", "protonParent", "replyMethod", "attachedMessage", "attachedMessages"]
                    .iter().any(|field| !draft[*field].is_null())
            {
                return Err(terminal_err(crate::i18n::tr(STALE_DRAFT)));
            }
            // Another account can't send for that mailbox, and without it the
            // draft would go out in the user's own name.
            if draft.get("delegatedSender").is_some() || draft.get("senderKind").is_some_and(|kind| kind != "personal") {
                tracing::warn!(event = "delegated.move_refused", "Kept a delegated draft in its account");
                return Err(terminal_err(crate::i18n::tr("Choose your own address in From before you move this draft to another account.")));
            }
            let next = revision.saturating_add(1);
            draft["revision"] = json!(next);
            if let Some(fields) = draft.as_object_mut() {
                for name in ["deliveryFrom", "senderKind", "voting", "voteResponse", "mentionRecipients", "messageReplyTo"] {
                    fields.remove(name);
                }
            }
            tx.put(target, self.pack(&draft))?;
            #[cfg(test)]
            if self.copies().refuses_removal {
                return Err("disk full".into());
            }
            self.drop_copies(&tx, from, id)?;
            tx.delete(source)?;
            self.commit(tx)?;
            Ok(next)
        })?;
        tracing::info!("Moved a local draft between accounts");
        self.changed("drafts");
        Ok(next)
    }

    /// Stores a draft as `store_item` does, and removes its `copies` with the same write.
    /// `by_itself`: the ID of the automatic save, if it is one.
    pub fn store_draft(
        &self,
        account: &str,
        draft: Value,
        claim: bool,
        copies: &[String],
        by_itself: Option<&str>,
    ) -> Result<Value> {
        let mut state = (by_itself.is_some() || !copies.is_empty()).then(|| self.copies());
        if let (Some(save), Some(state)) = (by_itself, &state) {
            if state.held || state.over.contains(save) {
                return Err(HELD.into());
            }
        }
        let stored = self.store_with(account, "drafts", draft, claim, copies)?;
        if let Some(state) = &mut state {
            state.over.extend(copies.iter().cloned());
        }
        Ok(stored)
    }
    /// Writes the copy of a draft instead of those it `replaces`. The draft is whole, with
    /// its files, and names the stored one and the revision that it started from.
    pub fn keep_copy(
        &self,
        account: &str,
        copy: &str,
        replaces: &[String],
        draft: &Value,
    ) -> Result<()> {
        let mut state = self.copies();
        if state.over.contains(copy) {
            return Err("The changes were saved or given up.".into());
        }
        #[cfg(test)]
        if state.refuses {
            return Err("disk full".into());
        }
        let id = draft["id"].as_str();
        self.retrying(|| {
            // On the disk before the computer goes off.
            let tx = self.synced_tx();
            if tx
                .get_for_update(key(&["account", account]), true)?
                .is_none()
            {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            }
            if let Some(id) = id {
                let stored = tx
                    .get_for_update(Self::record_key(account, "drafts", id), true)?
                    .ok_or_else(|| terminal_err(crate::i18n::tr("Draft no longer exists.")))?;
                if on_its_way(&self.unpack(&stored)?) {
                    return Err(crate::i18n::tr(
                        "This draft is already being sent or scheduled.",
                    )
                    .into());
                }
            }
            Self::forget_in(&tx, account, id, replaces)?;
            let kept = json!({"account": account, "id": id, "revision": draft["revision"], "draft": draft});
            tx.put(copy_key(account, id, copy), self.pack(&kept))?;
            tx.commit()?;
            Ok(())
        })?;
        state.over.extend(replaces.iter().cloned());
        Ok(())
    }
    /// The changes were given up.
    pub fn forget_copies(&self, account: &str, id: Option<&str>, copies: &[String]) -> Result<()> {
        let mut state = self.copies();
        state.over.extend(copies.iter().cloned());
        #[cfg(test)]
        if state.refuses_removal {
            return Err("disk full".into());
        }
        self.retrying(|| {
            let tx = self.synced_tx();
            Self::forget_in(&tx, account, id, copies)?;
            tx.commit()?;
            Ok(())
        })
    }
    /// A copy can be older than the first save of its draft, and has no ID of it then.
    pub(super) fn forget_in(
        tx: &Tx,
        account: &str,
        id: Option<&str>,
        copies: &[String],
    ) -> Result<()> {
        for copy in copies {
            tx.delete(copy_key(account, None, copy))?;
            tx.delete(copy_key(account, id, copy))?;
        }
        Ok(())
    }
    /// The draft is sent, on its way or deleted: no copy may bring it back. The caller has
    /// locked its record, so none is being written.
    pub(super) fn drop_copies(&self, tx: &Tx, account: &str, id: &str) -> Result<()> {
        for row in self.rows(key(&[FAMILY, account, id])) {
            tx.delete(row?.0)?;
        }
        Ok(())
    }
    /// Bareed starts: what was kept when it ended goes into Drafts, once. How many.
    pub fn restore_copies(&self) -> Result<usize> {
        let mut keys = vec![];
        for row in self.rows(key(&[FAMILY])) {
            keys.push(row?.0);
        }
        let mut restored = 0;
        for k in keys {
            // One that cannot be read does not keep the others back.
            restored += usize::from(self.restore_copy(&k).unwrap_or(false));
        }
        if restored > 0 {
            self.changed("drafts");
        }
        Ok(restored)
    }
    fn restore_copy(&self, k: &[u8]) -> Result<bool> {
        self.retrying(|| {
            let tx = self.synced_tx();
            let Some(bytes) = tx.get_for_update(k, true)? else {
                return Ok(false);
            };
            let kept = self.unpack(&bytes)?;
            let account = val(&kept, "/account");
            tx.delete(k)?;
            let mut item = kept["draft"].clone();
            let there = tx
                .get_for_update(key(&["account", &account]), true)?
                .is_some();
            let Some(id) = there
                .then(|| self.place_for(&tx, &account, &kept, &mut item))
                .transpose()?
                .flatten()
            else {
                self.commit(tx)?;
                return Ok(false);
            };
            item["id"] = json!(id);
            // Nothing that comes back leaves by itself.
            if let Some(fields) = item.as_object_mut() {
                for field in ["outbox", "outboxReason", "sendAt", "retryAt", "attempt"] {
                    fields.remove(field);
                }
            }
            self.index_send(&tx, &account, &id, &item, false)?;
            tx.delete(Self::record_key(&account, "submitting", &id))?;
            if !Self::is_uncertain_draft(&item) {
                tx.delete(Self::record_key(&account, "uncertain", &id))?;
            }
            tx.put(Self::record_key(&account, "drafts", &id), self.pack(&item))?;
            self.commit(tx)?;
            Ok(true)
        })
    }
    /// The ID that the copy goes to, and `item` as it is stored there. None: the draft was
    /// sent or deleted in the meantime, perhaps by a Bareed that does not know of copies.
    fn place_for(
        &self,
        tx: &Tx,
        account: &str,
        kept: &Value,
        item: &mut Value,
    ) -> Result<Option<String>> {
        if let Some(id) = kept["id"].as_str() {
            let Some(bytes) = tx.get_for_update(Self::record_key(account, "drafts", id), true)?
            else {
                return Ok(None);
            };
            let stored = self.unpack(&bytes)?;
            if on_its_way(&stored) {
                return Ok(None);
            }
            let revision = stored["revision"].as_u64().unwrap_or(0);
            if kept["revision"].as_u64().unwrap_or(0) == revision {
                item["revision"] = json!(revision + 1);
                for field in ["attachments", "html"] {
                    if item.get(field).is_none() {
                        if let Some(v) = stored.get(field) {
                            item[field] = v.clone();
                        }
                    }
                }
                return Ok(Some(id.to_owned()));
            }
            // It was sent after the copy, and may have arrived.
            if Self::is_uncertain_draft(&stored) {
                return Ok(None);
            }
            // Saved again since: both stay, and only one belongs to the draft of the server.
            if let Some(fields) = item.as_object_mut() {
                for field in [
                    "protonDraft",
                    "serverDrafts",
                    "serverDraftTags",
                    "deliveryNote",
                    "deliveryNeverSent",
                    "messageId",
                ] {
                    fields.remove(field);
                }
            }
        }
        item["revision"] = json!(1);
        Ok(Some(latest_id()))
    }
    #[cfg(test)]
    pub fn copies_count(&self) -> usize {
        self.rows(key(&[FAMILY])).count()
    }
    /// As if the disk were full.
    #[cfg(test)]
    pub fn refuse_copies_for_test(&self, on: bool) {
        self.copies().refuses = on;
    }
    #[cfg(test)]
    pub fn refuse_removal_for_test(&self, on: bool) {
        self.copies().refuses_removal = on;
    }
    /// Another Bareed changed the draft, one that does not know of copies.
    #[cfg(test)]
    pub fn put_draft_for_test(&self, account: &str, draft: &Value) {
        let k = Self::record_key(account, "drafts", draft["id"].as_str().unwrap());
        self.db.put(k, self.pack(draft)).unwrap();
    }
    #[cfg(test)]
    fn all_keys_for_test(&self) -> BTreeSet<Vec<u8>> {
        let rows = self.db.iterator(IteratorMode::Start);
        rows.map(|row| row.unwrap().0.into_vec()).collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const A: &str = "sample";

    fn store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        store.seed().unwrap();
        (dir, store)
    }
    /// An account that is still there when the mailbox is opened again: `Store::open`
    /// removes the sample one.
    const B: &str = "own";

    fn own_store() -> (tempfile::TempDir, Store) {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(dir.path()).unwrap();
        let config =
            json!({"id": B, "email": "ann@example.test", "provider": "sample", "folders": []});
        store.save_config(B, &config).unwrap();
        (dir, store)
    }
    fn saved(store: &Store, subject: &str) -> Value {
        let draft = json!({"to": "bob@example.test", "subject": subject});
        store.store_item(A, "drafts", draft, false).unwrap()
    }
    /// A copy of `draft` with another subject.
    fn copy_of(store: &Store, draft: &Value, name: &str, subject: &str) {
        let mut changed = draft.clone();
        changed["subject"] = json!(subject);
        store.keep_copy(A, name, &[], &changed).unwrap();
    }
    fn subjects(store: &Store) -> Vec<String> {
        subjects_of(store, A)
    }
    fn subjects_of(store: &Store, account: &str) -> Vec<String> {
        let drafts = store.items(account, "drafts", "", 0, &|| false).unwrap();
        let mut found: Vec<_> = drafts
            .iter()
            .map(|d| val(&store.record(account, "drafts", &d.id).unwrap(), "/subject"))
            .collect();
        found.sort();
        found
    }

    #[test]
    fn move_local_draft_is_atomic_and_keeps_all_files() {
        let (dir, store) = own_store();
        store.save_config("target", &json!({"provider":"sample","email":"other@example.test"})).unwrap();
        let original = store.store_item(B, "drafts", json!({
            "subject":"Example","attachments":[{"id":"a","data":"YWJj"},{"id":"b","inline":true,"data":"ZGVm"}]
        }), false).unwrap();
        let id = val(&original, "/id");
        assert!(store.move_local_draft(B, "target", &id, 0).is_err());
        assert_eq!(store.record(B, "drafts", &id).unwrap(), original);
        assert!(store.record("target", "drafts", &id).is_err());
        // Fail after the destination was staged and before the source can be deleted.
        store.refuse_removal_for_test(true);
        assert!(store.move_local_draft(B, "target", &id, 1).is_err());
        store.refuse_removal_for_test(false);
        assert_eq!(store.record(B, "drafts", &id).unwrap(), original);
        assert!(store.record("target", "drafts", &id).is_err());
        store.move_local_draft(B, "target", &id, 1).unwrap();
        assert!(store.store_item(B, "drafts", original.clone(), false).is_err());
        drop(store);
        let store = Store::open(dir.path()).unwrap();
        assert!(store.record(B, "drafts", &id).is_err());
        let mut moved = store.record("target", "drafts", &id).unwrap();
        assert_eq!(moved["attachments"], original["attachments"]);
        moved["protonDraft"] = json!("remote");
        let locked = store.store_item("target", "drafts", moved, false).unwrap();
        assert!(store.move_local_draft("target", B, &id, locked["revision"].as_u64().unwrap()).is_err());
        assert_eq!(store.record("target", "drafts", &id).unwrap(), locked);
    }

    #[test]
    fn a_draft_for_a_shared_mailbox_stays_in_its_account() {
        let (_dir, store) = own_store();
        store.save_config("target", &json!({"provider":"sample","email":"other@example.test"})).unwrap();
        let sender = json!({"owner":"sales@example.test","name":"Sales","mode":"as"});
        for lost in [
            json!({"delegatedSender":sender}),
            json!({"delegatedSender":null}),
            json!({"senderKind":"delegated"}),
        ] {
            let mut draft = lost.clone();
            draft["subject"] = json!("Example");
            let saved = store.store_item(B, "drafts", draft, false).unwrap();
            let id = val(&saved, "/id");
            let revision = saved["revision"].as_u64().unwrap();
            assert!(store.move_local_draft(B, "target", &id, revision).is_err(), "{lost}");
            assert_eq!(store.record(B, "drafts", &id).unwrap(), saved);
            assert!(store.record("target", "drafts", &id).is_err());
        }
    }

    #[test]
    fn a_copy_goes_into_drafts_once() {
        let (_dir, store) = store();
        let old = saved(&store, "Old");
        copy_of(&store, &old, "c1", "New");
        copy_of(&store, &json!({}), "c2", "Never saved");
        assert_eq!(subjects(&store), ["Old"], "Drafts stays as it was");
        assert_eq!(store.restore_copies().unwrap(), 2);
        assert_eq!(subjects(&store), ["Never saved", "New"]);
        let new = store.record(A, "drafts", &val(&old, "/id")).unwrap();
        assert_eq!(new["revision"], 2);
        assert_eq!(store.copies_count(), 0);
        assert_eq!(store.restore_copies().unwrap(), 0);
        assert_eq!(subjects(&store), ["Never saved", "New"]);
    }

    #[test]
    fn a_draft_that_was_saved_again_is_not_overwritten() {
        let (_dir, store) = store();
        let mut old = saved(&store, "Old");
        old["serverDrafts"] = json!(["server"]);
        copy_of(&store, &old, "c1", "Copy");
        let mut other = store.record(A, "drafts", &val(&old, "/id")).unwrap();
        other["subject"] = json!("Other");
        store.store_item(A, "drafts", other, false).unwrap();
        assert_eq!(store.restore_copies().unwrap(), 1);
        assert_eq!(subjects(&store), ["Copy", "Other"]);
        for draft in store.items(A, "drafts", "", 0, &|| false).unwrap() {
            let draft = store.record(A, "drafts", &draft.id).unwrap();
            assert!(draft["serverDrafts"].is_null(), "that is the other one's");
        }
    }

    /// Whatever ends a draft ends its copy with it.
    #[test]
    fn nothing_that_was_sent_or_deleted_comes_back() {
        type End = fn(&Store, &str, Value);
        let ends: [(&str, End); 6] = [
            ("deleted", |s, id, _| s.remove(A, "drafts", id).unwrap()),
            ("being sent", |s, _, d| {
                s.store_item(A, "drafts", d, true).unwrap();
            }),
            ("sent", |s, id, d| {
                s.store_item(A, "drafts", d, true).unwrap();
                s.finish_send(A, id, "ok", json!({})).unwrap();
            }),
            ("perhaps sent", |s, id, d| {
                s.store_item(A, "drafts", d, true).unwrap();
                s.finish_send(A, id, "uncertain", json!({"now": 1_800_000_000}))
                    .unwrap();
            }),
            ("scheduled", |s, _, mut d| {
                d["sendAt"] = json!(1_900_000_000);
                s.store_item(A, "drafts", d, false).unwrap();
            }),
            ("in the Outbox", |s, _, mut d| {
                d["outbox"] = json!(true);
                s.store_item(A, "drafts", d, false).unwrap();
            }),
        ];
        for (what, end) in ends {
            let (_dir, store) = store();
            let draft = saved(&store, "Old");
            copy_of(&store, &draft, "c1", "New");
            end(&store, draft["id"].as_str().unwrap(), draft.clone());
            assert_eq!(store.copies_count(), 0, "{what}");
            assert_eq!(store.restore_copies().unwrap(), 0, "{what}");
            assert!(!subjects(&store).contains(&"New".to_owned()), "{what}");
        }
    }

    /// The same when a Bareed did it that leaves the copy where it is.
    #[test]
    fn a_copy_that_an_older_bareed_left_does_not_bring_back_a_sent_message() {
        for state in [
            json!({"delivery": "sending"}),
            json!({"outbox": true}),
            json!({"sendAt": 1_900_000_000}),
            json!({"serverSchedule": "server"}),
            json!({"uncertainAt": 1_800_000_000, "deliveryNote": "May have been sent."}),
        ] {
            let (_dir, store) = store();
            let mut draft = saved(&store, "Old");
            copy_of(&store, &draft, "c1", "New");
            draft["revision"] = json!(2);
            for (field, value) in state.as_object().unwrap() {
                draft[field] = value.clone();
            }
            store.put_draft_for_test(A, &draft);
            assert_eq!(store.restore_copies().unwrap(), 0, "{state}");
            assert_eq!(store.copies_count(), 0, "{state}");
            assert_eq!(
                store.record(A, "drafts", &val(&draft, "/id")).unwrap(),
                draft
            );
        }
    }

    /// A message that was never saved is sent, and what became of it cannot be stored.
    /// There is one draft of it, and the next start says that it may have been sent.
    #[test]
    fn a_send_without_a_stored_result_leaves_one_draft_that_says_so() {
        let (dir, store) = own_store();
        let body = json!({"to": "bob@example.test", "subject": "Once", "body": "Hello"});
        store.keep_copy(B, "c1", &[], &body).unwrap();
        REFUSE_SEND_RESULTS.set(true);
        let request = json!({"op": "send", "body": body, "copies": ["c1"]});
        let answer = crate::jobs::execute(&store, B, request).unwrap();
        REFUSE_SEND_RESULTS.set(false);
        assert_eq!(answer["uncertain"], true, "{answer}");
        assert!(answer["draftId"].is_string() && answer["error"].is_string());
        assert_eq!(store.copies_count(), 0);
        drop(store);
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(store.restore_copies().unwrap(), 0);
        let drafts = key(&["record", B, "drafts"]);
        let all = store.all_keys_for_test();
        assert_eq!(all.iter().filter(|k| k.starts_with(&drafts)).count(), 1);
        let draft = store
            .record(B, "drafts", &val(&answer, "/draftId"))
            .unwrap();
        assert!(val(&draft, "/deliveryNote").contains("May have been sent"));
    }

    /// What the person hears then: a message that never left must not be written again.
    #[test]
    fn a_send_without_a_stored_result_says_what_is_known() {
        let cases = [
            ("imap", json!({}), "was not sent", true),
            // What a rule sends is looked at again, and does not go by itself.
            (
                "imap",
                json!({"ruleSend": true}),
                "may have been sent",
                false,
            ),
            ("sample", json!({}), "may have been sent", false),
            (
                "outlook",
                json!({"sendAt": Utc::now().timestamp() + 86_400}),
                "may have been scheduled",
                false,
            ),
        ];
        let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        for (provider, more, says, never_left) in cases {
            let dir = tempfile::tempdir().unwrap();
            let store = Store::open(dir.path()).unwrap();
            let config = json!({"id": "a", "email": "ann@example.test", "provider": provider,
                "testOffline": true, "folders": []});
            store.save_config("a", &config).unwrap();
            let mut body = json!({"to": "bob@example.test", "subject": "Once", "body": "Hello"});
            for (field, value) in more.as_object().unwrap() {
                body[field] = value.clone();
            }
            REFUSE_SEND_RESULTS.set(true);
            let answer = crate::jobs::execute(&store, "a", json!({"op": "send", "body": body}));
            REFUSE_SEND_RESULTS.set(false);
            let answer = answer.unwrap();
            assert!(val(&answer, "/error").contains(says), "{answer}");
            assert_eq!(answer["neverLeft"], never_left, "{answer}");
            assert_eq!(answer["uncertain"], true, "the form closes: {answer}");
            drop(store);
            // What was said is what the next start does.
            let store = Store::open(dir.path()).unwrap();
            let draft = store
                .record("a", "drafts", &val(&answer, "/draftId"))
                .unwrap();
            let goes = crate::timed::outbox_waiting(&draft) && draft["retryAt"].is_number();
            assert_eq!(goes, never_left, "{draft}");
        }
    }

    /// No copy of a message on its way is written, whoever asks for one.
    #[test]
    fn a_message_on_its_way_gets_no_copy() {
        let (_dir, store) = store();
        let draft = saved(&store, "Old");
        store.store_item(A, "drafts", draft.clone(), true).unwrap();
        assert!(store.keep_copy(A, "c1", &[], &draft).is_err());
        assert_eq!(store.copies_count(), 0);
    }

    /// A copy can still be on its way to the disk when its changes are saved or given up.
    #[test]
    fn a_copy_that_comes_too_late_is_not_stored() {
        let (_dir, store) = store();
        let draft = saved(&store, "Old");
        let late = ["c1".to_owned()];
        store
            .store_draft(A, draft.clone(), false, &late, None)
            .unwrap();
        assert!(store.keep_copy(A, "c1", &[], &draft).is_err());
        store.forget_copies(A, None, &["c2".into()]).unwrap();
        assert!(store.keep_copy(A, "c2", &[], &draft).is_err());
        copy_of(&store, &draft, "c4", "Newer");
        store
            .keep_copy(A, "c5", &["c3".into(), "c4".into()], &draft)
            .unwrap();
        assert!(store.keep_copy(A, "c3", &[], &draft).is_err());
        assert_eq!(store.copies_count(), 1, "one for each draft");
        // A save that is refused leaves the copy where it is.
        let old = json!({"id": draft["id"], "revision": 1});
        assert!(store
            .store_draft(A, old, false, &["c5".into()], None)
            .is_err());
        assert_eq!(store.copies_count(), 1);
    }

    #[test]
    fn an_automatic_save_does_not_touch_drafts_while_it_is_held() {
        let (_dir, store) = store();
        let mut draft = saved(&store, "Old");
        draft["subject"] = json!("New");
        store.hold_autosave(true);
        let held = store.store_draft(A, draft.clone(), false, &[], Some("s1"));
        assert_eq!(held.unwrap_err().to_string(), HELD);
        assert_eq!(subjects(&store), ["Old"]);
        // Only those that come by themselves.
        let stored = store.store_draft(A, draft, false, &[], None).unwrap();
        store.hold_autosave(false);
        // One that a question about its draft overtook stays out.
        store.stop_autosave("s1");
        let held = store.store_draft(A, stored.clone(), false, &[], Some("s1"));
        assert_eq!(held.unwrap_err().to_string(), HELD);
        store
            .store_draft(A, stored, false, &[], Some("s2"))
            .unwrap();
        assert_eq!(subjects(&store), ["New"]);
    }

    /// It is one key more, of a family that nothing else reads. So a Bareed that does not
    /// know it opens the mailbox as before.
    #[test]
    fn the_mailbox_stays_the_same_for_an_older_bareed() {
        let (dir, store) = own_store();
        let draft = json!({"to": "bob@example.test", "subject": "Old"});
        let draft = store.store_item(B, "drafts", draft, false).unwrap();
        let before = store.all_keys_for_test();
        let mut changed = draft.clone();
        changed["subject"] = json!("New");
        store.keep_copy(B, "c1", &[], &changed).unwrap();
        let after = store.all_keys_for_test();
        let new: Vec<_> = after.difference(&before).collect();
        assert_eq!(new, [&copy_key(B, draft["id"].as_str(), "c1")]);
        assert!(before.is_subset(&after));
        assert!(new[0].starts_with(&key(&[FAMILY])));
        drop(store);
        // Opening alone does nothing with it: this is all that an older one does.
        let store = Store::open(dir.path()).unwrap();
        assert_eq!(subjects_of(&store, B), ["Old"]);
        assert_eq!(store.copies_count(), 1);
        assert_eq!(store.restore_copies().unwrap(), 1);
        assert_eq!(subjects_of(&store, B), ["New"]);
    }

    #[test]
    fn a_copy_goes_with_its_account() {
        let (_dir, store) = store();
        let draft = saved(&store, "Old");
        copy_of(&store, &draft, "c1", "New");
        copy_of(&store, &json!({}), "c2", "Never saved");
        store.remove_account(A).unwrap();
        assert_eq!(store.copies_count(), 0);
        assert!(store.keep_copy(A, "c3", &[], &json!({})).is_err());
        assert_eq!(store.copies_count(), 0);
    }
}
