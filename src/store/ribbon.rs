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
}

/// Parsed local sweep plan used by `sweep`, `preview_sweep`, and `run_sweeps`.
struct SweepPlan {
    source_folders: Vec<String>,
    folder_scope: String,
    destination: String,
    actions: Vec<Value>,
    sender: String,
    match_domain: bool,
    keep_latest: Option<usize>,
    older_than_days: Option<u64>,
    rule_name: String,
    conditions: Vec<Value>,
}

fn folder_by_role(config: &Value, role: &str) -> Option<String> {
    config["folders"]
        .as_array()?
        .iter()
        .find(|f| f["role"] == role && physical_folder(&val(f, "/role"), f["virtual"] == true))
        .map(|f| val(f, "/id"))
        .filter(|id| !id.is_empty())
}

fn is_archive_all_folder(config: &Value, folder_id: &str) -> bool {
    config["provider"] == "imap"
        && config["folders"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|f| f["id"] == folder_id && f["role"] == "all")
}

fn move_action_for(config: &Value, destination: &str) -> Value {
    let mut action = json!({"type": "move", "value": destination});
    if is_archive_all_folder(config, destination) {
        action["archiveAll"] = json!(true);
    }
    action
}

fn all_physical_sweep_folders(config: &Value, exclude_dest: &str) -> Vec<String> {
    config["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| {
            let role = val(f, "/role");
            let id = val(f, "/id");
            !id.is_empty()
                && id != exclude_dest
                && physical_folder(&role, f["virtual"] == true)
                && !matches!(role.as_str(), "sent" | "drafts")
        })
        .map(|f| val(f, "/id"))
        .collect()
}

fn resolve_sweep_plan(config: &Value, spec: &Value, automatic: bool) -> Result<Option<SweepPlan>> {
    let folder_scope = val(spec, "/folder").trim().to_owned();
    let match_domain = spec["matchDomain"] == true;
    let raw_sender = val(spec, "/sender").trim().to_lowercase();
    let sender = if match_domain {
        crate::rules::sender_domain(&raw_sender).unwrap_or_default()
    } else {
        raw_sender
    };
    let action_kind = spec["action"].as_str().unwrap_or("move");
    let destination = match action_kind {
        "delete" => {
            let explicit = val(spec, "/destination");
            if !explicit.is_empty() {
                explicit
            } else {
                folder_by_role(config, "trash")
                    .ok_or_else(|| crate::i18n::tr("This mailbox has no Trash folder."))?
            }
        }
        "archive" => {
            let explicit = val(spec, "/destination");
            if !explicit.is_empty() {
                explicit
            } else {
                folder_by_role(config, "archive")
                    .or_else(|| {
                        (config["provider"] == "imap")
                            .then(|| folder_by_role(config, "all"))
                            .flatten()
                    })
                    .ok_or_else(|| crate::i18n::tr("This mailbox has no Archive folder."))?
            }
        }
        "move" | "mark-read-move" | "mark read and move" => val(spec, "/destination"),
        _ => return Err(crate::i18n::tr("Unknown Sweep action.").into()),
    };
    if sender.is_empty() || folder_scope.is_empty() || destination.is_empty() || destination == folder_scope {
        return Err(crate::i18n::tr("Choose a sender and a different destination.").into());
    }
    if !physical_id(config, &destination) {
        if automatic {
            return Ok(None);
        }
        return Err(crate::i18n::tr("Sweep folder no longer exists.").into());
    }
    let source_folders = if folder_scope == "*" {
        all_physical_sweep_folders(config, &destination)
    } else {
        if !physical_id(config, &folder_scope) {
            if automatic {
                return Ok(None);
            }
            return Err(crate::i18n::tr("Sweep folder no longer exists.").into());
        }
        vec![folder_scope.clone()]
    };

    let (keep_latest, older_than_days, scope_label) = if let Some(n) = spec["keepLatest"]
        .as_u64()
        .or_else(|| spec["keepLatest"].as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|&n| n > 0)
    {
        (Some(n as usize), None, format!("Keep latest {n}"))
    } else if let Some(days) = spec["olderThanDays"]
        .as_u64()
        .or_else(|| spec["olderThanDays"].as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|&d| d > 0)
    {
        (None, Some(days), format!("Older than {days} days"))
    } else {
        let scope = spec["scope"].as_str().ok_or(crate::i18n::tr("Missing Sweep option."))?;
        match scope {
            "All messages" => (None, None, "All messages".to_owned()),
            "Keep latest" => (Some(1), None, "Keep latest".to_owned()),
            "Older than 10 days" => (None, Some(10), "Older than 10 days".to_owned()),
            _ => return Err(crate::i18n::tr("Unknown Sweep option.").into()),
        }
    };

    let mut actions = vec![];
    if matches!(action_kind, "mark-read-move" | "mark read and move") {
        actions.push(json!({"type": "mark read"}));
    }
    actions.push(move_action_for(config, &destination));

    let mut conditions = vec![json!({
        "field": "sender",
        "op": if match_domain { "domain" } else { "equals" },
        "value": sender,
    })];
    if let Some(n) = keep_latest {
        conditions.push(json!({
            "field": "keepLatest",
            "op": "keep",
            "value": n.to_string(),
        }));
    }
    if let Some(days) = older_than_days {
        conditions.push(json!({
            "field": "age",
            "op": "older than",
            "value": days.to_string(),
        }));
    }
    let display_target = if match_domain {
        format!("@{sender}")
    } else {
        sender.clone()
    };
    let rule_name = format!("Sweep: {display_target} ({scope_label})");
    Ok(Some(SweepPlan {
        source_folders,
        folder_scope,
        destination,
        actions,
        sender,
        match_domain,
        keep_latest,
        older_than_days,
        rule_name,
        conditions,
    }))
}

fn address_matches_sweep(addr: &str, sender: &str, match_domain: bool) -> bool {
    if match_domain {
        crate::rules::address_matches_domain(addr, sender)
    } else {
        addr.trim().to_lowercase() == sender
    }
}

/// Removes the newest `keep_n` entries from `eligible` (sorted by `(date, id)`).
fn retain_non_kept<T>(eligible: &mut Vec<(Option<i64>, String, T)>, keep_n: usize) {
    if keep_n == 0 || eligible.is_empty() {
        return;
    }
    if eligible.len() <= keep_n {
        eligible.clear();
        return;
    }
    // Sort ascending by (date, id); keep the largest `keep_n` entries at the end.
    eligible.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
    let move_count = eligible.len().saturating_sub(keep_n);
    eligible.truncate(move_count);
}

impl Store {
    fn sweep_candidates_for_folders(
        &self,
        account: &str,
        folders: &[String],
        sender: &str,
        match_domain: bool,
    ) -> Result<Vec<String>> {
        let snapshot = self.db.snapshot();
        let mut candidates = Vec::new();
        for folder in folders {
            let mut bounds = ReadOptions::default();
            let prefix = key(&["list", account, folder]);
            bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
                let (_, ptr) = hit?;
                let Some(bytes) = snapshot.get(ptr)? else { continue };
                let brief = self.unpack(&bytes)?;
                let addr = val(&brief, "/address");
                if !address_matches_sweep(&addr, sender, match_domain) {
                    continue;
                }
                candidates.push(val(&brief, "/id"));
            }
        }
        Self::sort_mail_ids_by_key(account, &mut candidates);
        candidates.dedup();
        Ok(candidates)
    }

    /// Dry-run preview for the Sweep dialog: returns how many messages would be
    /// affected right now, plus any existing local Sweep rule for the same
    /// sender (or domain) so the UI can offer to update it instead of making a
    /// duplicate.
    pub fn preview_sweep(&self, account: &str, spec: &Value, now: i64) -> Result<Value> {
        let config = self.config(account)?;
        let Some(plan) = resolve_sweep_plan(&config, spec, false)? else {
            return Ok(json!({"count": 0}));
        };
        let candidates = self.sweep_candidates_for_folders(
            account,
            &plan.source_folders,
            &plan.sender,
            plan.match_domain,
        )?;
        let snapshot = self.db.snapshot();
        let mut eligible: Vec<(Option<i64>, String, ())> = Vec::new();
        for id in &candidates {
            let Some(bytes) = snapshot.get(Self::record_key(account, "Mail", id))? else {
                continue;
            };
            let msg = self.unpack(&bytes)?;
            let msg_folder = val(&msg, "/folder");
            if !plan.source_folders.iter().any(|f| f == &msg_folder)
                || msg_folder == plan.destination
                || msg["pendingPurge"].is_string()
                || msg["pendingPurge"] == true
                || msg["wakeAt"].is_number()
                || !address_matches_sweep(
                    &val(&msg, "/from/emailAddress/address"),
                    &plan.sender,
                    plan.match_domain,
                )
            {
                continue;
            }
            let date = DateTime::parse_from_rfc3339(&val(&msg, "/receivedDateTime"))
                .ok()
                .map(|t| t.timestamp_micros());
            if let Some(days) = plan.older_than_days {
                let cutoff = now.saturating_sub((days as i64).saturating_mul(86_400_000_000));
                if !date.is_some_and(|d| d < cutoff) {
                    continue;
                }
            }
            eligible.push((date, id.clone(), ()));
        }
        if let Some(keep_n) = plan.keep_latest {
            retain_non_kept(&mut eligible, keep_n);
        }
        let existing = self.rules(account)?;
        let dup = crate::rules::find_existing_sweep_rule(
            &existing,
            &plan.sender,
            plan.match_domain,
        );
        let mut out = json!({"count": eligible.len()});
        if let Some(existing_rule) = dup {
            out["existingRuleId"] = existing_rule["id"].clone();
            out["existingRuleName"] = json!(display_rule_name(existing_rule));
        }
        Ok(out)
    }

    /// Dry-run preview for any local rule (used by the local rule editor's
    /// "Test rule" preview and the "Run rule now" dialog).
    /// Returns `{"count": usize, "matches": [String, ...]}` (up to 10 recent matching titles).
    pub fn preview_local_rule_details(
        &self,
        account: &str,
        rule: &Value,
        folder_override: Option<&str>,
        include_subfolders_override: Option<bool>,
        read_filter: Option<&str>,
        now: i64,
    ) -> Result<Value> {
        let config = self.config(account)?;
        let normalized = crate::rules::migrate_sweep_rule(rule);
        let dest = normalized["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|a| a["type"] == "move")
            .and_then(|a| a["value"].as_str())
            .unwrap_or("");
        let folder_scope = folder_override
            .map(str::to_owned)
            .unwrap_or_else(|| crate::rules::rule_folder_scope(&normalized));
        let include_sub = include_subfolders_override
            .unwrap_or_else(|| normalized["includeSubfolders"] == true);
        let mut folders = if folder_scope == "*" {
            all_physical_sweep_folders(&config, dest)
        } else if folder_scope.is_empty() {
            if let Some(inbox) = folder_by_role(&config, "inbox") {
                crate::rules::resolve_folder_with_subfolders(&config, &inbox, include_sub)
            } else {
                all_physical_sweep_folders(&config, dest)
            }
        } else {
            crate::rules::resolve_folder_with_subfolders(&config, &folder_scope, include_sub)
        };
        if !dest.is_empty() {
            folders.retain(|f| f != dest);
        }
        if folders.is_empty() {
            return Ok(json!({"count": 0, "matches": []}));
        }
        let snapshot = self.db.snapshot();
        let mut ids = Vec::new();
        for folder in &folders {
            let mut bounds = ReadOptions::default();
            let prefix = key(&["list", account, folder]);
            bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
                let (_, ptr) = hit?;
                let Some(bytes) = snapshot.get(ptr)? else { continue };
                let brief = self.unpack(&bytes)?;
                ids.push(val(&brief, "/id"));
            }
        }
        Self::sort_mail_ids_by_key(account, &mut ids);
        ids.dedup();
        let mut eligible: Vec<(Option<i64>, String, String)> = Vec::new();
        for id in &ids {
            let Some(bytes) = snapshot.get(Self::record_key(account, "Mail", id))? else {
                continue;
            };
            let msg = self.unpack(&bytes)?;
            let msg_folder = val(&msg, "/folder");
            if !folders.iter().any(|f| f == &msg_folder)
                || (!dest.is_empty() && msg_folder == dest)
                || msg["pendingPurge"].is_string()
                || msg["pendingPurge"] == true
                || msg["wakeAt"].is_number()
            {
                continue;
            }
            match read_filter {
                Some("read") if msg["isRead"] != true => continue,
                Some("unread") if msg["isRead"] == true => continue,
                _ => {}
            }
            if !crate::rules::matches_rule_for_sweep(&normalized, &msg, now) {
                continue;
            }
            let date = DateTime::parse_from_rfc3339(&val(&msg, "/receivedDateTime"))
                .ok()
                .map(|t| t.timestamp_micros());
            let subj = val(&msg, "/subject");
            let from = val(&msg, "/from/emailAddress/address");
            let label = if subj.trim().is_empty() {
                from
            } else if from.trim().is_empty() {
                subj
            } else {
                format!("{subj} — {from}")
            };
            eligible.push((date, id.clone(), label));
        }
        if let Some(keep_n) = crate::rules::keep_latest_count(&normalized) {
            retain_non_kept(&mut eligible, keep_n);
        }
        let count = eligible.len();
        eligible.sort_by(|a, b| (b.0, &b.1).cmp(&(a.0, &a.1)));
        let matches: Vec<String> = eligible.into_iter().take(10).map(|(_, _, l)| l).collect();
        Ok(json!({"count": count, "matches": matches}))
    }

    /// Runs a single local rule immediately ("Run rule now") on `folder` (with
    /// optional subfolders and read/unread filter) and records an `UndoGroup`
    /// so the user can undo the run.
    pub fn run_rule_now(
        &self,
        account: &str,
        rule: &Value,
        folder_override: Option<&str>,
        include_subfolders_override: Option<bool>,
        read_filter: Option<&str>,
        now: i64,
    ) -> Result<usize> {
        let config = self.config(account)?;
        let normalized = crate::rules::migrate_sweep_rule(rule);
        let actions: Vec<Value> = normalized["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|a| !crate::rules::is_send_action(a))
            .cloned()
            .collect();
        if actions.is_empty() {
            return Ok(0);
        }
        let dest = actions
            .iter()
            .find(|a| a["type"] == "move")
            .and_then(|a| a["value"].as_str())
            .unwrap_or("");
        if !dest.is_empty() && !physical_id(&config, dest) {
            return Err(crate::i18n::tr("Destination folder no longer exists.").into());
        }
        let folder_scope = folder_override
            .map(str::to_owned)
            .unwrap_or_else(|| crate::rules::rule_folder_scope(&normalized));
        let include_sub = include_subfolders_override
            .unwrap_or_else(|| normalized["includeSubfolders"] == true);
        let mut folders = if folder_scope == "*" {
            all_physical_sweep_folders(&config, dest)
        } else if folder_scope.is_empty() {
            if let Some(inbox) = folder_by_role(&config, "inbox") {
                crate::rules::resolve_folder_with_subfolders(&config, &inbox, include_sub)
            } else {
                all_physical_sweep_folders(&config, dest)
            }
        } else {
            crate::rules::resolve_folder_with_subfolders(&config, &folder_scope, include_sub)
        };
        if !dest.is_empty() {
            folders.retain(|f| f != dest);
        }
        if folders.is_empty() {
            return Ok(0);
        }
        let order = undo_order();
        let snapshot = self.db.snapshot();
        let mut candidates = Vec::new();
        for folder in &folders {
            let mut bounds = ReadOptions::default();
            let prefix = key(&["list", account, folder]);
            bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
                let (_, ptr) = hit?;
                let Some(bytes) = snapshot.get(ptr)? else { continue };
                let brief = self.unpack(&bytes)?;
                candidates.push(val(&brief, "/id"));
            }
        }
        Self::sort_mail_ids_by_key(account, &mut candidates);
        candidates.dedup();
        let keep_n = crate::rules::keep_latest_count(&normalized);
        let safe = (
            self.junk_senders(account)?,
            self.junk_folder(account)?.unwrap_or_default(),
        );
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        let (edits, count) = self.retrying(|| {
            let tx = self.tx();
            let mut edits = vec![];
            let mut ctx = WriteBatchCtx::default();
            let mut eligible: Vec<(Option<i64>, String, ())> = Vec::new();
            for id in &candidates {
                let Some(bytes) = tx.get_for_update(Self::record_key(account, "Mail", id), true)? else {
                    continue;
                };
                let msg = self.unpack(&bytes)?;
                let msg_folder = val(&msg, "/folder");
                if !folders.iter().any(|f| f == &msg_folder)
                    || (!dest.is_empty() && msg_folder == dest)
                    || msg["pendingPurge"].is_string()
                    || msg["pendingPurge"] == true
                    || msg["wakeAt"].is_number()
                {
                    continue;
                }
                match read_filter {
                    Some("read") if msg["isRead"] != true => continue,
                    Some("unread") if msg["isRead"] == true => continue,
                    _ => {}
                }
                if !crate::rules::matches_rule_for_sweep(&normalized, &msg, now) {
                    continue;
                }
                let date = DateTime::parse_from_rfc3339(&val(&msg, "/receivedDateTime"))
                    .ok()
                    .map(|t| t.timestamp_micros());
                eligible.push((date, id.clone(), ()));
            }
            if let Some(n) = keep_n {
                retain_non_kept(&mut eligible, n);
            }
            let mut touched = 0usize;
            for (_, id, _) in eligible {
                let Some(bytes) = tx.get(Self::record_key(account, "Mail", &id))? else {
                    continue;
                };
                let old = self.unpack(&bytes)?;
                let mut msg = old.clone();
                let mut step_actions = actions.clone();
                crate::junk::spare_safe(&mut step_actions, &msg, &safe.0, &safe.1);
                if step_actions.is_empty() {
                    continue;
                }
                let mut changed_any = false;
                for action in &step_actions {
                    let before_step = msg.clone();
                    self.apply_with(&tx, account, &id, &mut msg, action, &mut ctx)?;
                    if let Some(edit) = UndoEdit::capture(&id, action, &before_step, &msg) {
                        edits.push(edit);
                        changed_any = true;
                    }
                }
                if changed_any || old != msg {
                    self.write_mail_with(&tx, account, &id, Some(&old), &msg, &mut ctx)?;
                    touched += 1;
                }
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            if touched > 0 {
                self.commit(tx)?;
            }
            Ok((edits, touched))
        })?;
        if !edits.is_empty() {
            UndoGroup {
                order,
                edits,
                rule: None,
                previous_rule: None,
            }
            .record(&mut stack);
        }
        Ok(count)
    }

    /// Select by the actual receipt date, independent of pin and snooze order.
    /// Recheck the sender and folder under record locks before applying actions.
    pub fn sweep(&self, account: &str, spec: &Value, automatic: bool, now: i64) -> Result<usize> {
        let config = self.config(account)?;
        let Some(plan) = resolve_sweep_plan(&config, spec, automatic)? else {
            return Ok(0);
        };
        let order = undo_order();
        let candidates = self.sweep_candidates_for_folders(
            account,
            &plan.source_folders,
            &plan.sender,
            plan.match_domain,
        )?;
        let update_rule_id = (!automatic && spec["always"] == true)
            .then(|| spec["updateRuleId"].as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
            .flatten();
        let next_order = if !automatic && spec["always"] == true && update_rule_id.is_none() {
            let existing = self.rules(account)?;
            existing
                .iter()
                .filter_map(|r| r["order"].as_u64())
                .max()
                .unwrap_or(existing.len() as u64)
                + 1
        } else {
            0
        };
        let new_rule_template = (!automatic && spec["always"] == true).then(|| {
            let mut r = json!({
                "id": update_rule_id.clone().unwrap_or_else(latest_id),
                "name": plan.rule_name,
                "enabled": true,
                "sweepRule": true,
                "sweepSender": plan.sender,
                "folder": plan.folder_scope,
                "mode": "all",
                "stop": false,
                "exceptions": [],
                "conditions": plan.conditions,
                "actions": plan.actions,
            });
            if update_rule_id.is_none() {
                r["order"] = json!(next_order);
                crate::server_rules::linked::made(&mut r, "new", now / 1_000_000);
            }
            r
        });
        let safe = (
            self.junk_senders(account)?,
            self.junk_folder(account)?.unwrap_or_default(),
        );
        let history = self.history(account);
        let mut stack = (!automatic).then(|| history.lock().unwrap_or_else(|e| e.into_inner()));
        let (edits, saved_rule, previous_rule) = self.retrying(|| {
            let tx = self.tx();
            let mut edits = vec![];
            let mut ctx = WriteBatchCtx::default();
            let mut eligible: Vec<(Option<i64>, String, ())> = Vec::new();
            for id in &candidates {
                let Some(bytes) = tx.get_for_update(Self::record_key(account, "Mail", id), true)? else {
                    continue;
                };
                let msg = self.unpack(&bytes)?;
                let msg_folder = val(&msg, "/folder");
                if !plan.source_folders.iter().any(|f| f == &msg_folder)
                    || msg_folder == plan.destination
                    || msg["pendingPurge"].is_string()
                    || msg["pendingPurge"] == true
                    || msg["wakeAt"].is_number()
                    || !address_matches_sweep(
                        &val(&msg, "/from/emailAddress/address"),
                        &plan.sender,
                        plan.match_domain,
                    )
                {
                    continue;
                }
                let date = DateTime::parse_from_rfc3339(&val(&msg, "/receivedDateTime"))
                    .ok()
                    .map(|t| t.timestamp_micros());
                if let Some(days) = plan.older_than_days {
                    let cutoff = now.saturating_sub((days as i64).saturating_mul(86_400_000_000));
                    if !date.is_some_and(|d| d < cutoff) {
                        continue;
                    }
                }
                eligible.push((date, id.clone(), ()));
            }
            if let Some(keep_n) = plan.keep_latest {
                retain_non_kept(&mut eligible, keep_n);
            }
            if automatic {
                let key = Self::record_key(account, "Rules", &val(spec, "/ruleId"));
                let Some(bytes) = tx.get_for_update(key, true)? else {
                    return Ok((edits, None, None));
                };
                let current = self.unpack(&bytes)?;
                if current["enabled"] != true || current["sweep"] != spec["original"] {
                    return Ok((edits, None, None));
                }
            }
            let mut saved_rule = None;
            let mut previous_rule = None;
            if let Some(template) = &new_rule_template {
                let rid = val(template, "/id");
                let rkey = Self::record_key(account, "Rules", &rid);
                let mut to_save = template.clone();
                if update_rule_id.is_some() {
                    if let Some(raw_old) = tx.get_for_update(&rkey, true)? {
                        let old_rule = self.unpack(&raw_old)?;
                        if old_rule["order"].is_u64() {
                            to_save["order"] = old_rule["order"].clone();
                        }
                        if old_rule["source"].is_object() {
                            to_save["source"] = old_rule["source"].clone();
                        }
                        crate::server_rules::linked::record(
                            &old_rule,
                            &mut to_save,
                            "edit",
                            now / 1_000_000,
                        );
                        previous_rule = Some(old_rule);
                    }
                }
                tx.put(&rkey, self.pack(&to_save))?;
                saved_rule = Some(to_save);
            }
            for (_, id, _) in eligible {
                let Some(bytes) = tx.get(Self::record_key(account, "Mail", &id))? else {
                    continue;
                };
                let old = self.unpack(&bytes)?;
                let mut msg = old.clone();
                let mut actions = plan.actions.clone();
                crate::junk::spare_safe(&mut actions, &msg, &safe.0, &safe.1);
                if actions.is_empty() {
                    continue;
                }
                let mut changed_any = false;
                for action in &actions {
                    let before_step = msg.clone();
                    self.apply_with(&tx, account, &id, &mut msg, action, &mut ctx)?;
                    if let Some(edit) = UndoEdit::capture(&id, action, &before_step, &msg) {
                        edits.push(edit);
                        changed_any = true;
                    }
                }
                if changed_any {
                    self.write_mail_with(&tx, account, &id, Some(&old), &msg, &mut ctx)?;
                }
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            if !edits.is_empty() || saved_rule.is_some() {
                self.commit(tx)?;
                if saved_rule.is_some() {
                    self.changed("Rules");
                }
            }
            Ok((edits, saved_rule, previous_rule))
        })?;
        let count = {
            let mut moved_ids: Vec<&str> = edits.iter().map(|e| e.id.as_str()).collect();
            moved_ids.sort_unstable();
            moved_ids.dedup();
            moved_ids.len()
        };
        if let Some(stack) = stack.as_mut() {
            if count > 0 || saved_rule.is_some() {
                UndoGroup {
                    order,
                    edits,
                    rule: saved_rule,
                    previous_rule,
                }
                .record(stack);
            }
        }
        Ok(count)
    }

    /// Runs one folder-level local rule (Sweep, `keepLatest`, or `age`) on
    /// `folder_override` (if Some) or on the rule's configured folder scope.
    /// Honors `includeSubfolders` and `stopped_ids` (from earlier rules with
    /// `stop: true`), recording matched IDs into `stopped_ids` when `rule["stop"] == true`.
    pub(crate) fn run_folder_rule_with_stop(
        &self,
        account: &str,
        rule: &Value,
        folder_override: Option<&str>,
        now: i64,
        stopped_ids: &mut std::collections::HashSet<String>,
    ) -> Result<usize> {
        let config = self.config(account)?;
        let normalized = crate::rules::migrate_sweep_rule(rule);
        let actions: Vec<Value> = normalized["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|a| !crate::rules::is_send_action(a))
            .cloned()
            .collect();
        if actions.is_empty() {
            return Ok(0);
        }
        let dest = actions
            .iter()
            .find(|a| a["type"] == "move")
            .and_then(|a| a["value"].as_str())
            .unwrap_or("");
        if !dest.is_empty() && !physical_id(&config, dest) {
            return Ok(0);
        }
        let include_sub = normalized["includeSubfolders"] == true;
        let folders = if let Some(f) = folder_override {
            let scope = crate::rules::rule_folder_scope(&normalized);
            let allowed = if scope.is_empty() || scope == "*" {
                true
            } else {
                crate::rules::resolve_folder_with_subfolders(&config, &scope, include_sub)
                    .iter()
                    .any(|id| id == f)
            };
            if !allowed || !physical_id(&config, f) || (!dest.is_empty() && f == dest) {
                return Ok(0);
            }
            vec![f.to_owned()]
        } else {
            let scope = crate::rules::rule_folder_scope(&normalized);
            let mut list = if scope == "*" {
                all_physical_sweep_folders(&config, dest)
            } else if scope.is_empty() {
                if let Some(inbox) = folder_by_role(&config, "inbox") {
                    crate::rules::resolve_folder_with_subfolders(&config, &inbox, include_sub)
                } else {
                    all_physical_sweep_folders(&config, dest)
                }
            } else {
                crate::rules::resolve_folder_with_subfolders(&config, &scope, include_sub)
            };
            if !dest.is_empty() {
                list.retain(|f| f != dest);
            }
            if list.is_empty() {
                return Ok(0);
            }
            list
        };
        let snapshot = self.db.snapshot();
        let mut candidates = Vec::new();
        for folder in &folders {
            let mut bounds = ReadOptions::default();
            let prefix = key(&["list", account, folder]);
            bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
                let (_, ptr) = hit?;
                let Some(bytes) = snapshot.get(ptr)? else { continue };
                let brief = self.unpack(&bytes)?;
                let id = val(&brief, "/id");
                if !stopped_ids.contains(&id) {
                    candidates.push(id);
                }
            }
        }
        Self::sort_mail_ids_by_key(account, &mut candidates);
        candidates.dedup();
        let keep_n = crate::rules::keep_latest_count(&normalized);
        let rule_id = val(rule, "/id");
        let stops = normalized["stop"] == true;
        let safe = (
            self.junk_senders(account)?,
            self.junk_folder(account)?.unwrap_or_default(),
        );
        let (count, matched_ids) = self.retrying(|| {
            let tx = self.tx();
            let mut ctx = WriteBatchCtx::default();
            let mut eligible: Vec<(Option<i64>, String, ())> = Vec::new();
            for id in &candidates {
                if stopped_ids.contains(id) {
                    continue;
                }
                let Some(bytes) = tx.get_for_update(Self::record_key(account, "Mail", id), true)? else {
                    continue;
                };
                let msg = self.unpack(&bytes)?;
                let msg_folder = val(&msg, "/folder");
                if !folders.iter().any(|f| f == &msg_folder)
                    || (!dest.is_empty() && msg_folder == dest)
                    || msg["pendingPurge"].is_string()
                    || msg["pendingPurge"] == true
                    || msg["wakeAt"].is_number()
                {
                    continue;
                }
                if !crate::rules::matches_rule_for_sweep(&normalized, &msg, now) {
                    continue;
                }
                let date = DateTime::parse_from_rfc3339(&val(&msg, "/receivedDateTime"))
                    .ok()
                    .map(|t| t.timestamp_micros());
                eligible.push((date, id.clone(), ()));
            }
            if let Some(n) = keep_n {
                retain_non_kept(&mut eligible, n);
            }
            if !rule_id.is_empty() {
                let rkey = Self::record_key(account, "Rules", &rule_id);
                let Some(bytes) = tx.get_for_update(rkey, true)? else {
                    return Ok((0, vec![]));
                };
                let current = self.unpack(&bytes)?;
                if current["enabled"] != true {
                    return Ok((0, vec![]));
                }
            }
            let mut count = 0usize;
            let mut matched_ids = vec![];
            for (_, id, _) in eligible {
                let Some(bytes) = tx.get(Self::record_key(account, "Mail", &id))? else {
                    continue;
                };
                let old = self.unpack(&bytes)?;
                let mut msg = old.clone();
                let mut step_actions = actions.clone();
                crate::junk::spare_safe(&mut step_actions, &msg, &safe.0, &safe.1);
                if step_actions.is_empty() {
                    continue;
                }
                for action in &step_actions {
                    self.apply_with(&tx, account, &id, &mut msg, action, &mut ctx)?;
                }
                matched_ids.push(id.clone());
                if old != msg {
                    self.write_mail_with(&tx, account, &id, Some(&old), &msg, &mut ctx)?;
                    count += 1;
                }
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            if count > 0 {
                self.commit(tx)?;
            }
            Ok((count, matched_ids))
        })?;
        if stops {
            stopped_ids.extend(matched_ids);
        }
        Ok(count)
    }

    pub(crate) fn run_folder_rule(
        &self,
        account: &str,
        rule: &Value,
        folder_override: Option<&str>,
        now: i64,
    ) -> Result<usize> {
        let mut stopped = std::collections::HashSet::new();
        self.run_folder_rule_with_stop(account, rule, folder_override, now, &mut stopped)
    }

    pub fn run_sweeps(&self, account: &str, now: i64) -> Result<()> {
        let mut stopped = std::collections::HashSet::new();
        for rule in self.rules(account)? {
            if rule["enabled"] != true || !crate::rules::needs_sweep_pass(&rule) {
                continue;
            }
            self.run_folder_rule_with_stop(account, &rule, None, now, &mut stopped)?;
        }
        Ok(())
    }
}
