//! Many outgoing messages written at once, and the contacts they go to.
use super::*;

/// The store as it was at one moment.
type Moment<'a> = rocksdb::SnapshotWithThreadMode<'a, rocksdb::TransactionDB>;

/// How long the count of a mail merge is kept.
const BATCH_KEPT_SECONDS: i64 = 30 * 86400;

/// Where the messages of one mail merge stand. The rest of `total` left the
/// Outbox in another way: edited or deleted by the user.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct MergeBatch {
    pub total: usize,
    pub waiting: usize,
    pub sending: usize,
    pub sent: usize,
    pub failed: usize,
    /// The connection was lost while they were sent: they may have arrived.
    pub uncertain: usize,
    pub cancelled: usize,
}

/// What a mail merge was written for. When any of it changes before the
/// messages are in the Outbox, they are not from whom the user chose.
fn sender_of(config: &Value) -> [&Value; 4] {
    ["email", "provider", "aliases", "providerAliases"].map(|key| &config[key])
}

/// A message of a merge that nothing has begun to send.
fn unsent(draft: &Value) -> bool {
    crate::timed::outbox_waiting(draft)
        && draft["delivery"].is_null()
        && draft["serverSchedule"].is_null()
        && !crate::timed::checking(draft)
}

impl Store {
    /// Whether a folder keeps marks of our own on its server. Only what the
    /// server said counts: a folder not synced yet is not known to.
    pub(crate) fn keeps_marks(&self, account: &str, folder: &str) -> bool {
        self.db
            .get(key(&["cursor", account, folder]))
            .ok()
            .flatten()
            .and_then(|raw| self.unpack(&raw).ok())
            .is_some_and(|c| c["value"]["keywords"] == true)
    }
    pub(crate) fn notice_closed(&self, name: &str) -> bool {
        matches!(self.db.get(key(&["settings", "notice", name])), Ok(Some(_)))
    }
    pub(crate) fn close_notice(&self, name: &str) -> Result<()> {
        Ok(self.db.put(key(&["settings", "notice", name]), b"1")?)
    }
    /// New messages for the Outbox, on disk together or not at all. They are
    /// written as `sender` only, the account as it was when they were made,
    /// and only while `wanted` says so.
    pub(crate) fn queue_drafts(
        &self,
        account: &str,
        sender: &Value,
        batch: &str,
        drafts: &[Value],
        wanted: &dyn Fn() -> bool,
    ) -> Result<()> {
        self.retrying(|| {
            let tx = self.synced_tx();
            let Some(raw) = tx.get_for_update(key(&["account", account]), true)? else {
                return Err(terminal_err(crate::i18n::tr("Account not found")));
            };
            if sender_of(&self.unpack(&raw)?) != sender_of(sender) {
                return Err(terminal_err(crate::i18n::tr(
                    "The account changed. Nothing was sent.",
                )));
            }
            for draft in drafts {
                let id = latest_id();
                let mut draft = draft.clone();
                draft["id"] = json!(id);
                draft["revision"] = json!(1);
                self.index_send(&tx, account, &id, &draft, false)?;
                tx.put(Self::record_key(account, "drafts", &id), self.pack(&draft))?;
            }
            let now = Utc::now().timestamp();
            for row in self.rows(key(&["record", account, "merge-batch"])) {
                let (k, old) = row?;
                if self.unpack(&old)?["at"].as_i64().unwrap_or(0) < now - BATCH_KEPT_SECONDS {
                    tx.delete(k)?;
                }
            }
            tx.put(
                Self::record_key(account, "merge-batch", batch),
                self.pack(
                    &json!({"id":batch,"at":now,"total":drafts.len(),"sent":0,"cancelled":0}),
                ),
            )?;
            if !wanted() {
                return Err(terminal_err(crate::i18n::tr(
                    "The account changed. Nothing was sent.",
                )));
            }
            self.commit(tx)?;
            self.changed("drafts");
            Ok(())
        })
    }

    /// Adds to a count of the mail merge that `draft` is of, if it is of one.
    pub(super) fn count_merged(
        &self,
        tx: &Tx,
        account: &str,
        draft: &Value,
        what: &str,
        more: usize,
    ) -> Result<()> {
        let Some(batch) = draft["mergeBatchId"].as_str() else {
            return Ok(());
        };
        let k = Self::record_key(account, "merge-batch", batch);
        if let Some(raw) = tx.get_for_update(&k, true)? {
            let mut kept = self.unpack(&raw)?;
            kept[what] = json!(kept[what].as_u64().unwrap_or(0) + more as u64);
            tx.put(k, self.pack(&kept))?;
        }
        Ok(())
    }

    /// The Outbox messages that a mail merge had at `moment`, by ID.
    fn merged(&self, moment: &Moment, account: &str, batch: &str) -> Result<Vec<(String, Value)>> {
        let prefix = key(&["record", account, "outboxed"]);
        let mut only = ReadOptions::default();
        only.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let mut found = vec![];
        for row in moment.iterator_opt(IteratorMode::Start, only) {
            let (k, _) = row?;
            // The rest of each key is the draft's ID, length first.
            let Some(Ok(id)) = k.get(prefix.len() + 4..).map(std::str::from_utf8) else {
                continue;
            };
            if let Some(raw) = moment.get(Self::record_key(account, "drafts", id))? {
                let draft = self.unpack(&raw)?;
                if draft["mergeBatchId"] == batch {
                    found.push((id.to_owned(), draft));
                }
            }
        }
        Ok(found)
    }

    /// Where the messages of a mail merge stand. The counts and the messages
    /// are of one moment, so one that is sent meanwhile is never missing.
    pub(crate) fn merge_batch(&self, account: &str, batch: &str) -> Result<MergeBatch> {
        let moment = self.db.snapshot();
        let raw = moment
            .get(Self::record_key(account, "merge-batch", batch))?
            .ok_or(crate::i18n::tr("This item is no longer available."))?;
        let kept = self.unpack(&raw)?;
        let of = |what: &str| kept[what].as_u64().unwrap_or(0) as usize;
        let mut state = MergeBatch {
            total: of("total"),
            sent: of("sent"),
            cancelled: of("cancelled"),
            ..Default::default()
        };
        for (_, draft) in self.merged(&moment, account, batch)? {
            if draft["delivery"] == "sending" {
                state.sending += 1;
            } else if Self::is_uncertain_draft(&draft) {
                state.uncertain += 1;
            } else if draft["deliveryNote"].is_string() {
                state.failed += 1;
            } else {
                state.waiting += 1;
            }
        }
        Ok(state)
    }

    /// The newest mail merge that still has messages in the Outbox.
    pub(crate) fn open_merge(&self, account: &str) -> Result<Option<(String, MergeBatch)>> {
        let mut all = vec![];
        for row in self.rows(key(&["record", account, "merge-batch"])) {
            let kept = self.unpack(&row?.1)?;
            all.push((kept["at"].as_i64().unwrap_or(0), val(&kept, "/id")));
        }
        all.sort();
        for (_, id) in all.into_iter().rev() {
            let state = self.merge_batch(account, &id)?;
            if state.waiting + state.sending + state.failed + state.uncertain > 0 {
                return Ok(Some((id, state)));
            }
        }
        Ok(None)
    }

    /// Takes the messages of a mail merge that nothing has begun to send out
    /// of the Outbox. One that is being sent, or may have gone, stays.
    pub(crate) fn cancel_merge(&self, account: &str, batch: &str) -> Result<usize> {
        self.retrying(|| {
            let tx = self.synced_tx();
            let mut cancelled = 0;
            for (id, seen) in self.merged(&self.db.snapshot(), account, batch)? {
                if !unsent(&seen) {
                    continue;
                }
                let k = Self::record_key(account, "drafts", &id);
                let Some(raw) = tx.get_for_update(&k, true)? else {
                    continue;
                };
                // The timer may have begun to send it since it was listed.
                if !unsent(&self.unpack(&raw)?) {
                    continue;
                }
                tx.delete(k)?;
                self.drop_copies(&tx, account, &id)?;
                tx.delete(Self::record_key(account, "outbox", &id))?;
                Self::mark_outbox(&tx, account, &id, None)?;
                Self::mark_undo_pending(&tx, account, &id, None)?;
                cancelled += 1;
            }
            self.count_merged(
                &tx,
                account,
                &json!({"mergeBatchId":batch}),
                "cancelled",
                cancelled,
            )?;
            self.commit(tx)?;
            self.changed("drafts");
            Ok(cancelled)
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
