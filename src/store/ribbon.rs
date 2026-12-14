//! Mail ribbon operations performed by the store worker.
use super::*;

impl Store {
    pub fn quick_steps(&self, account: &str) -> Result<Vec<Value>> {
        self.rows(key(&["record", account, "QuickSteps"])).map(|row| self.unpack(&row?.1)).collect()
    }

    pub fn run_quick_step(&self, account: &str, id: &str, step: &Value) -> Result<bool> {
        let mut actions = vec![];
        match val(step, "/first").as_str() {
            "Mark read" => actions.push(json!({"type":"mark read"})),
            "Mark unread" => actions.push(json!({"type":"mark unread"})),
            "Flag" => actions.push(json!({"type":"flag"})),
            "Reply" => {}
            _ => return Err("Unknown quick step.".into()),
        }
        let destination = val(step, "/destination");
        let config = self.config(account)?;
        if !config["folders"].as_array().is_some_and(|folders| folders.iter().any(|f| f["id"] == destination)) {
            return Err("Quick step destination is unavailable.".into());
        }
        actions.push(json!({"type":"move","value":destination}));
        self.user_mail_action(account, id, &json!({"type":"quick","actions":actions}))
    }


    /// Select by the actual receipt date, independent of pin and snooze order.
    /// Recheck the sender and folder under record locks before applying a move.
    pub fn sweep(&self, account: &str, spec: &Value, automatic: bool, now: i64) -> Result<usize> {
        let source = val(spec, "/folder");
        let destination = val(spec, "/destination");
        let sender = val(spec, "/sender").trim().to_lowercase();
        if sender.is_empty() || source.is_empty() || destination.is_empty() || destination == source {
            return Err("Choose a sender and a different destination.".into());
        }
        let config = self.config(account)?;
        if !config["folders"].as_array().is_some_and(|fs| fs.iter().any(|f| f["id"] == destination)) {
            return Err("Sweep destination no longer exists.".into());
        }
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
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
            let date = DateTime::parse_from_rfc3339(&val(&brief, "/date")).ok().map(|t| t.timestamp_micros());
            candidates.push((date, val(&brief, "/id")));
        }
        match spec["scope"].as_str() {
            Some("Keep latest") => {
                candidates.sort_unstable();
                candidates.pop();
            }
            Some("Older than 10 days") => candidates.retain(|(date, _)| date.is_some_and(|d| d < now - 864_000_000_000)),
            Some("All messages") => {}
            _ => return Err("Unknown Sweep option.".into()),
        }
        candidates.sort_unstable_by(|a, b| a.1.cmp(&b.1));
        let action = json!({"type":"move","value":destination});
        let rule = (!automatic && spec["always"] == true).then(|| json!({
            "id":latest_id(),"name":format!("Sweep: {} ({})",sender,val(spec,"/scope")),
            "enabled":true,"sweep":spec,"mode":"all","stop":false,"exceptions":[],
            "conditions":[{"field":"sender","op":"equals","value":sender}],"actions":[action]
        }));
        let edits = self.retrying(|| {
            let tx = self.tx();
            let mut edits = vec![];
            let mut ctx = WriteBatchCtx::default();
            for (_, id) in &candidates {
                tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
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
            for (_, id) in &candidates {
                let Some(bytes) = tx.get(Self::record_key(account, "Mail", id))? else { continue };
                let old = self.unpack(&bytes)?;
                if old["folder"] != source || old["pendingPurge"].is_string() || old["wakeAt"].is_number()
                    || val(&old,"/from/emailAddress/address").trim().to_lowercase() != sender { continue; }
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
        if !automatic && (count > 0 || rule.is_some()) {
            if stack.len() == 32 { stack.pop_front(); }
            stack.push_back(UndoGroup { edits, rule });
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
