//! Mail ribbon operations performed by the store worker.
use super::*;

impl Store {
    pub fn quick_steps(&self, account: &str) -> Result<Vec<Value>> {
        self.quick_steps_in(&self.db.snapshot(), account)
    }

    pub(super) fn quick_steps_in(&self, snapshot: &rocksdb::SnapshotWithThreadMode<'_, TransactionDB>, account: &str) -> Result<Vec<Value>> {
        let prefix = key(&["record", account, "QuickSteps"]);
        let mut bounds = ReadOptions::default();
        bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        snapshot.iterator_opt(IteratorMode::Start, bounds).map(|row| self.unpack(&row?.1)).collect()
    }

    pub(crate) fn validate_step(&self, account: &str, step: &Value) -> Result<()> {
        if !matches!(step["first"].as_str(), Some("Mark read" | "Mark unread" | "Flag" | "Reply")) {
            return Err(crate::i18n::tr("Unknown quick step.").into());
        }
        let config = self.config(account)?;
        if !physical_id(&config, &val(step, "/destination")) {
            return Err(crate::i18n::tr("Quick step destination is unavailable.").into());
        }
        Ok(())
    }

    pub fn run_quick_step(&self, account: &str, id: &str, step: &Value) -> Result<bool> {
        self.run_ordered_step(account, id, step, undo_order())
    }

    pub(crate) fn run_ordered_step(&self, account: &str, id: &str, step: &Value, order: u64) -> Result<bool> {
        let mut actions = vec![];
        match val(step, "/first").as_str() {
            "Mark read" => actions.push(json!({"type":"mark read"})),
            "Mark unread" => actions.push(json!({"type":"mark unread"})),
            "Flag" => actions.push(json!({"type":"flag"})),
            "Reply" => {}
            _ => return Err(crate::i18n::tr("Unknown quick step.").into()),
        }
        self.validate_step(account, step)?;
        let destination = val(step, "/destination");
        actions.push(json!({"type":"move","value":destination}));
        let mut action = json!({"type":"quick","actions":actions});
        if step["first"] == "Reply" {
            let folder = val(step, "/originalFolder");
            if folder.is_empty() { return Err(crate::i18n::tr("The original folder is unknown.").into()); }
            action["originalFolder"] = json!(folder);
        }
        self.edit_mail(account, None, &[id.to_owned()], &action, None, order).map(|(_, recorded)| recorded)
    }


    /// Select by the actual receipt date, independent of pin and snooze order.
    /// Recheck the sender and folder under record locks before applying a move.
    pub fn sweep(&self, account: &str, spec: &Value, automatic: bool, now: i64) -> Result<usize> {
        let source = val(spec, "/folder");
        let destination = val(spec, "/destination");
        let sender = val(spec, "/sender").trim().to_lowercase();
        if sender.is_empty() || source.is_empty() || destination.is_empty() || destination == source {
            return Err(crate::i18n::tr("Choose a sender and a different destination.").into());
        }
        let config = self.config(account)?;
        if !physical_id(&config, &source) || !physical_id(&config, &destination) {
            if automatic { return Ok(0); }
            return Err(crate::i18n::tr("Sweep folder no longer exists.").into());
        }
        let order = undo_order();
        let snapshot = self.db.snapshot();
        let mut bounds = ReadOptions::default();
        let prefix = key(&["list", account, &source]);
        bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
        let mut candidates = Vec::new();
        for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
            let (_, ptr) = hit?;
            let Some(bytes) = snapshot.get(ptr)? else { continue };
            let brief = self.unpack(&bytes)?;
            if val(&brief, "/address").trim().to_lowercase() != sender { continue; }
            candidates.push(val(&brief, "/id"));
        }
        Self::sort_mail_ids_by_key(account, &mut candidates);
        candidates.dedup();
        let scope = spec["scope"].as_str().ok_or(crate::i18n::tr("Missing Sweep option."))?;
        if !matches!(scope, "Keep latest" | "Older than 10 days" | "All messages") {
            return Err(crate::i18n::tr("Unknown Sweep option.").into());
        }
        let action = json!({"type":"move","value":destination});
        let rule = (!automatic && spec["always"] == true).then(|| json!({
            "id":latest_id(),"name":format!("Sweep: {} ({})",sender,val(spec,"/scope")),
            "enabled":true,"sweep":spec,"mode":"all","stop":false,"exceptions":[],
            "conditions":[{"field":"sender","op":"equals","value":sender}],"actions":[action]
        }));
        let history = self.history(account);
        let mut stack = (!automatic).then(|| history.lock().unwrap_or_else(|e| e.into_inner()));
        let edits = self.retrying(|| {
            let tx = self.tx();
            let mut edits = vec![];
            let mut ctx = WriteBatchCtx::default();
            let mut eligible = Vec::new();
            for id in &candidates {
                let Some(bytes) = tx.get_for_update(Self::record_key(account, "Mail", id), true)? else { continue };
                let msg = self.unpack(&bytes)?;
                if msg["folder"] != source || msg["pendingPurge"].is_string() || msg["wakeAt"].is_number()
                    || val(&msg,"/from/emailAddress/address").trim().to_lowercase() != sender { continue; }
                let date = DateTime::parse_from_rfc3339(&val(&msg, "/receivedDateTime")).ok().map(|t| t.timestamp_micros());
                if scope == "Older than 10 days" && !date.is_some_and(|d| d < now - 864_000_000_000) { continue; }
                eligible.push((date, id));
            }
            if scope == "Keep latest" {
                if let Some((index, _)) = eligible.iter().enumerate().max_by_key(|(_, entry)| **entry) {
                    eligible.remove(index);
                }
            }
            if automatic {
                let key = Self::record_key(account, "Rules", &val(spec, "/ruleId"));
                let Some(bytes) = tx.get_for_update(key, true)? else { return Ok(edits) };
                let current = self.unpack(&bytes)?;
                if current["enabled"] != true || current["sweep"] != spec["original"] { return Ok(edits); }
            }
            if let Some(saved) = &rule {
                tx.put(Self::record_key(account, "Rules", &val(saved, "/id")), self.pack(saved))?;
            }
            for (_, id) in eligible {
                let Some(bytes) = tx.get(Self::record_key(account, "Mail", id))? else { continue };
                let old = self.unpack(&bytes)?;
                let mut msg = old.clone();
                self.apply_with(&tx, account, id, &mut msg, &action, &mut ctx)?;
                if let Some(edit) = UndoEdit::capture(id, &action, &old, &msg) {
                    self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
                    edits.push(edit);
                }
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            if !edits.is_empty() || rule.is_some() { self.commit(tx)?; }
            Ok(edits)
        })?;
        let count = edits.len();
        if let Some(stack) = stack.as_mut() {
            if count > 0 || rule.is_some() {
                UndoGroup { order, edits, rule, folder: None }.record(stack);
            }
        }
        Ok(count)
    }

    pub fn run_sweeps(&self, account: &str, now: i64) -> Result<()> {
        for rule in self.rules(account)? {
            if rule["enabled"] != true || !rule["sweep"].is_object() { continue; }
            let mut spec = rule["sweep"].clone();
            spec["ruleId"] = rule["id"].clone();
            spec["original"] = rule["sweep"].clone();
            self.sweep(account, &spec, true, now)?;
        }
        Ok(())
    }
}
