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

/// A Sweep as the dialog asks for it, checked against the folders.
struct SweepPlan {
    folder_scope: String,
    actions: Vec<Value>,
    sender: String,
    match_domain: bool,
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

/// Whether mail can be moved to `folder`: a folder of its own, or Gmail's All
/// Mail, where archiving puts it.
fn move_target(config: &Value, folder: &str) -> bool {
    physical_id(config, folder) || is_archive_all_folder(config, folder)
}

fn move_action_for(config: &Value, destination: &str) -> Value {
    let mut action = json!({"type": "move", "value": destination});
    if is_archive_all_folder(config, destination) {
        action["archiveAll"] = json!(true);
    }
    action
}

fn resolve_sweep_plan(config: &Value, spec: &Value) -> Result<SweepPlan> {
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
    if !move_target(config, &destination) || (folder_scope != "*" && !physical_id(config, &folder_scope)) {
        return Err(crate::i18n::tr("Sweep folder no longer exists.").into());
    }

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
    Ok(SweepPlan {
        folder_scope,
        actions,
        sender,
        match_domain,
        rule_name,
        conditions,
    })
}

/// The rule a Sweep makes, or `old` with the Sweep's sender, folder, how much
/// to keep and where the mail goes. Everything else `old` has stays: its name,
/// exceptions, other conditions and actions, order, and "stop".
fn sweep_rule(plan: &SweepPlan, old: Option<&Value>, now: i64) -> Value {
    let mut rule = match old {
        Some(old) => {
            let (conditions, actions) = crate::rules::sweep_extras(old);
            let mut rule = crate::rules::migrate_sweep_rule(old);
            rule["conditions"] = json!(plan.conditions.iter().cloned().chain(conditions).collect::<Vec<_>>());
            rule["actions"] = json!(actions.into_iter().chain(plan.actions.iter().cloned()).collect::<Vec<_>>());
            if crate::rules::rule_folder_scope(old) != plan.folder_scope {
                // Subfolders of another folder were never asked for.
                if let Some(fields) = rule.as_object_mut() {
                    fields.remove("includeSubfolders");
                }
            }
            if val(old, "/name").trim().is_empty() || val(old, "/name").starts_with("Sweep:") {
                rule["name"] = json!(plan.rule_name);
            }
            rule
        }
        None => json!({
            "id": latest_id(),
            "name": plan.rule_name,
            "stop": false,
            "exceptions": [],
            "conditions": plan.conditions,
            "actions": plan.actions,
        }),
    };
    rule["enabled"] = json!(true);
    rule["sweepRule"] = json!(true);
    rule["sweepSender"] = json!(plan.sender);
    rule["folder"] = json!(plan.folder_scope);
    // One sender only, so nothing is widened by asking for all conditions.
    rule["mode"] = json!("all");
    rule["activeSince"] = json!(now / 1_000_000);
    rule
}

/// Where and on what a rule goes over mail that is already there.
#[derive(Default)]
pub(crate) struct Pick<'a> {
    pub folders: Vec<String>,
    /// `"read"` or `"unread"`.
    pub read: Option<&'a str>,
    /// Only these messages: the ones a preview counted.
    pub only: Option<std::collections::HashSet<String>>,
    /// Set when Bareed runs the rule by itself: the rules before it, any of
    /// which may have stopped it, and no message a second time.
    pub earlier: Option<&'a [Value]>,
}

/// A message a rule acts on.
pub(crate) struct Found {
    pub id: String,
    date: Option<i64>,
    label: String,
}

/// What a rule does here besides sending.
struct Acts {
    actions: Vec<Value>,
    destination: String,
    sends: bool,
    senders: crate::junk::Senders,
    junk: String,
}

/// What the caller did in the transaction, before the mail is changed.
enum Before {
    /// Change nothing.
    Skip,
    Go,
    /// Something was written, so save even when no mail changes.
    Wrote,
}

impl Acts {
    /// The actions for `msg`: a trusted sender's mail never goes to Junk.
    fn on(&self, msg: &Value) -> Vec<Value> {
        let mut actions = self.actions.clone();
        crate::junk::spare_safe(&mut actions, msg, &self.senders, &self.junk);
        actions
    }
}

impl Store {
    fn acts(&self, account: &str, config: &Value, rule: &Value) -> Result<Acts> {
        let all = rule["actions"].as_array().cloned().unwrap_or_default();
        let sends = all.iter().any(crate::rules::is_send_action);
        let actions: Vec<Value> = all
            .into_iter()
            .filter(|a| !crate::rules::is_send_action(a))
            .map(|mut a| {
                if a["type"] == "move" && is_archive_all_folder(config, &val(&a, "/value")) {
                    a["archiveAll"] = json!(true);
                }
                a
            })
            .collect();
        let destination = crate::rules::move_destination(rule).unwrap_or("").to_owned();
        Ok(Acts {
            actions,
            destination,
            sends,
            senders: self.junk_senders(account)?,
            junk: self.junk_folder(account)?.unwrap_or_default(),
        })
    }

    /// The folders `rule` goes over: `folder`, or its own. Every folder means
    /// the inbox alone when the mail is archived to Gmail's All Mail: in any
    /// other folder there it would lose that label.
    pub(crate) fn rule_folders(config: &Value, rule: &Value, folder: Option<&str>, subfolders: Option<bool>) -> Vec<String> {
        let scope = folder.map(str::to_owned).unwrap_or_else(|| crate::rules::rule_folder_scope(rule));
        let destination = crate::rules::move_destination(rule).unwrap_or("");
        let (scope, subfolders) = if scope == "*" && is_archive_all_folder(config, destination) {
            ("", false)
        } else {
            (scope.as_str(), subfolders.unwrap_or(rule["includeSubfolders"] == true))
        };
        let mut folders = crate::rules::scope_folders(config, scope, subfolders);
        folders.retain(|f| f != destination);
        folders
    }

    /// Makes the sender entries of mail stored before Bareed kept them. Runs
    /// once for each account, the first time a Sweep needs them.
    fn index_senders(&self, account: &str) -> Result<()> {
        let ready = key(&["from-ready", account]);
        if self.db.get(&ready)?.is_some() {
            return Ok(());
        }
        let mut ids: Vec<String> = self
            .rows(key(&["brief", account]))
            .map(|row| Ok(split_key(&row?.0).last().map(|id| String::from_utf8_lossy(id).into_owned()).unwrap_or_default()))
            .collect::<Result<_>>()?;
        Self::sort_mail_ids_by_key(account, &mut ids);
        for batch in ids.chunks(200) {
            self.retrying(|| {
                let tx = self.tx();
                for id in batch {
                    // Held so the message can't move between the read and the write.
                    if tx.get_for_update(Self::record_key(account, "Mail", id), true)?.is_none() {
                        continue;
                    }
                    let summary = key(&["brief", account, id]);
                    let Some(bytes) = tx.get(&summary)? else { continue };
                    let brief = self.unpack(&bytes)?;
                    for k in self.sender_keys(account, &val(&brief, "/folder"), &val(&brief, "/address"), id) {
                        tx.put(k, &summary)?;
                    }
                }
                tx.commit()?;
                Ok(())
            })?;
        }
        self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(key(&["account", account]), false)?.is_some() {
                tx.put(&ready, b"1")?;
                tx.commit()?;
            }
            Ok(())
        })
    }

    /// The messages in `folders` that `rule` might match, read from the index:
    /// one sender's alone when the rule names one.
    fn rule_candidates(&self, account: &str, rule: &Value, folders: &[String]) -> Result<Vec<String>> {
        let tag = match crate::rules::only_sender(rule) {
            Some((sender, domain)) => {
                self.index_senders(account)?;
                Some(self.sender_tag(&sender, domain))
            }
            None => None,
        };
        let snapshot = self.db.snapshot();
        let mut ids = Vec::new();
        for folder in folders {
            let prefix = match &tag {
                Some(tag) => key(&["from", account, tag, folder]),
                None => key(&["list", account, folder]),
            };
            let mut bounds = ReadOptions::default();
            bounds.set_iterate_range(rocksdb::PrefixRange(prefix.as_slice()));
            for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
                if let Some(id) = split_key(&hit?.0).last() {
                    ids.push(String::from_utf8_lossy(id).into_owned());
                }
            }
        }
        Self::sort_mail_ids_by_key(account, &mut ids);
        Ok(ids)
    }

    /// Whether `rule` acts on `msg` as it is now, before keeping the latest.
    fn rule_fits(config: &Value, rule: &Value, acts: &Acts, pick: &Pick, id: &str, msg: &Value, now: i64) -> bool {
        let folder = val(msg, "/folder");
        pick.only.as_ref().is_none_or(|ids| ids.contains(id))
            && pick.folders.contains(&folder)
            && folder != acts.destination
            && !msg["pendingPurge"].is_string()
            && msg["pendingPurge"] != true
            && !msg["wakeAt"].is_number()
            && match pick.read {
                Some("read") => msg["isRead"] == true,
                Some("unread") => msg["isRead"] != true,
                _ => true,
            }
            && crate::rules::meets_conditions(rule, msg, now)
            && (acts.sends || acts.actions.is_empty() || !acts.on(msg).is_empty())
            && pick.earlier.is_none_or(|earlier| {
                !crate::rules::already_ran(rule, msg) && !crate::rules::stopped_before(config, earlier, rule, msg, now)
            })
    }

    /// The messages `rule` acts on now, and the latest ones it keeps. Every
    /// preview, Sweep, "run now" and automatic pass asks here, so what is
    /// counted is what is changed.
    fn rule_picks(&self, account: &str, config: &Value, rule: &Value, acts: &Acts, pick: &Pick, now: i64) -> Result<(Vec<Found>, Vec<String>)> {
        // Which ones are the latest is asked of all the mail, not only of
        // what a preview counted.
        let every = Pick { folders: pick.folders.clone(), read: pick.read, only: None, earlier: pick.earlier };
        let ids = self.rule_candidates(account, rule, &pick.folders)?;
        let keep = crate::rules::keep_latest_count(rule);
        let snapshot = self.db.snapshot();
        let mut found = Vec::new();
        for id in ids {
            let Some(bytes) = snapshot.get(Self::record_key(account, "Mail", &id))? else { continue };
            let msg = self.unpack(&bytes)?;
            if !Self::rule_fits(config, rule, acts, &every, &id, &msg, now) {
                continue;
            }
            let date = DateTime::parse_from_rfc3339(&val(&msg, "/receivedDateTime")).ok().map(|t| t.timestamp_micros());
            if keep.is_some() && date.is_none() {
                // It can't be told from the latest, so it stays.
                continue;
            }
            let (subject, from) = (val(&msg, "/subject"), val(&msg, "/from/emailAddress/address"));
            let label = match (subject.trim().is_empty(), from.trim().is_empty()) {
                (true, _) => from,
                (_, true) => subject,
                _ => format!("{subject} — {from}"),
            };
            found.push(Found { id, date, label });
        }
        found.sort_by(|a, b| (b.date, &b.id).cmp(&(a.date, &a.id)));
        let kept = keep.map_or(vec![], |n| found.drain(..n.min(found.len())).map(|f| f.id).collect());
        if let Some(only) = &pick.only {
            found.retain(|f| only.contains(&f.id));
        }
        Ok((found, kept))
    }

    /// Applies `rule` to the mail it picks, in one transaction. Only that mail
    /// and the latest it keeps are locked, and each is checked again once it
    /// is. `before` runs after the locks and before any mail is changed.
    fn apply_rule(
        &self,
        account: &str,
        config: &Value,
        rule: &Value,
        pick: &Pick,
        now: i64,
        mut before: impl FnMut(&Tx) -> Result<Before>,
    ) -> Result<(Vec<UndoEdit>, usize)> {
        let acts = self.acts(account, config, rule)?;
        let remembers = crate::rules::needs_sweep_pass(rule);
        self.retrying(|| {
            let (found, kept) = if acts.actions.is_empty() {
                Default::default()
            } else {
                self.rule_picks(account, config, rule, &acts, pick, now)?
            };
            let tx = self.tx();
            let mut locks: Vec<(String, bool)> =
                found.into_iter().map(|f| (f.id, true)).chain(kept.into_iter().map(|id| (id, false))).collect();
            Self::sort_by_mail_key(account, &mut locks, |l| l.0.as_str());
            let every = Pick { folders: pick.folders.clone(), read: pick.read, only: None, earlier: pick.earlier };
            let mut picked = Vec::new();
            for (id, act) in locks {
                let msg = tx
                    .get_for_update(Self::record_key(account, "Mail", &id), true)?
                    .map(|b| self.unpack(&b))
                    .transpose()?;
                let fits = msg.as_ref().is_some_and(|m| Self::rule_fits(config, rule, &acts, &every, &id, m, now));
                match msg {
                    Some(msg) if fits && act => picked.push((id, msg)),
                    _ if fits || act => {}
                    // A message kept as one of the latest has gone, so
                    // another takes its place: choose again.
                    _ => return Err(Box::new(RemoteChanged)),
                }
            }
            let wrote = match before(&tx)? {
                Before::Skip => return Ok((vec![], 0)),
                Before::Go => false,
                Before::Wrote => true,
            };
            let mut ctx = WriteBatchCtx::default();
            let mut edits = vec![];
            let mut count = 0usize;
            let mut dirty = false;
            for (id, old) in picked {
                let mut msg = old.clone();
                for action in &acts.on(&old) {
                    let step = msg.clone();
                    self.apply_with(&tx, account, &id, &mut msg, action, &mut ctx)?;
                    edits.extend(UndoEdit::capture(&id, action, &step, &msg));
                }
                count += usize::from(msg != old);
                if remembers {
                    crate::rules::mark_ran(rule, &mut msg);
                }
                if msg != old {
                    self.write_mail_with(&tx, account, &id, Some(&old), &msg, &mut ctx)?;
                    dirty = true;
                }
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            if dirty || wrote {
                self.commit(tx)?;
            }
            Ok((edits, count))
        })
    }

    /// The rule a Sweep `spec` runs, and the stored one it updates.
    fn swept_rule(&self, account: &str, plan: &SweepPlan, spec: &Value, now: i64) -> Result<(Value, Option<Value>)> {
        let old = match spec["updateRuleId"].as_str().map(str::trim).filter(|id| !id.is_empty()) {
            Some(id) if spec["always"] == true => self.record_if_present(account, "Rules", id)?,
            _ => None,
        };
        Ok((sweep_rule(plan, old.as_ref(), now), old))
    }

    /// Dry-run preview for the Sweep dialog: how many messages would be
    /// affected right now and which (`ids`), plus any existing local Sweep rule
    /// for the same sender (or domain) so the UI can offer to update it instead
    /// of making a duplicate.
    pub fn preview_sweep(&self, account: &str, spec: &Value, now: i64) -> Result<Value> {
        let config = self.config(account)?;
        let plan = resolve_sweep_plan(&config, spec)?;
        let (rule, _) = self.swept_rule(account, &plan, spec, now)?;
        let pick = Pick { folders: Self::rule_folders(&config, &rule, None, None), ..Default::default() };
        let acts = self.acts(account, &config, &rule)?;
        let (found, _) = self.rule_picks(account, &config, &rule, &acts, &pick, now)?;
        let mut out = json!({"count": found.len(), "ids": found.iter().map(|f| &f.id).collect::<Vec<_>>()});
        let rules = self.rules(account)?;
        if let Some(existing) = crate::rules::find_existing_sweep_rule(&rules, &plan.sender, plan.match_domain, &plan.folder_scope) {
            let (conditions, actions) = crate::rules::sweep_extras(existing);
            out["existingRuleId"] = existing["id"].clone();
            out["existingRuleName"] = json!(display_rule_name(existing));
            out["existingRuleFolder"] = json!(crate::rules::rule_folder_scope(existing));
            // Updating it is the obvious choice only when the dialog shows
            // all there is to it.
            out["existingRuleSame"] = json!(crate::rules::rule_folder_scope(existing) == plan.folder_scope
                && conditions.is_empty()
                && actions.is_empty()
                && existing["exceptions"].as_array().is_none_or(|e| e.is_empty())
                && existing["includeSubfolders"] != true
                && existing["stop"] != true);
        }
        Ok(out)
    }

    /// The messages one rule acts on when run by hand. `folder` and
    /// `subfolders` replace the rule's own.
    pub(crate) fn rule_matches(
        &self,
        account: &str,
        rule: &Value,
        folder: Option<&str>,
        subfolders: Option<bool>,
        read: Option<&str>,
        only: Option<std::collections::HashSet<String>>,
        now: i64,
    ) -> Result<Vec<Found>> {
        let config = self.config(account)?;
        let rule = crate::rules::migrate_sweep_rule(rule);
        let pick = Pick { folders: Self::rule_folders(&config, &rule, folder, subfolders), read, only, earlier: None };
        let acts = self.acts(account, &config, &rule)?;
        Ok(self.rule_picks(account, &config, &rule, &acts, &pick, now)?.0)
    }

    /// Dry-run preview for any local rule (used by the local rule editor's
    /// "Test rule" preview and the "Run rule now" dialog): the count, every
    /// message (`ids`), and up to 10 recent titles (`matches`).
    pub fn preview_local_rule_details(
        &self,
        account: &str,
        rule: &Value,
        folder_override: Option<&str>,
        include_subfolders_override: Option<bool>,
        read_filter: Option<&str>,
        now: i64,
    ) -> Result<Value> {
        let found = self.rule_matches(account, rule, folder_override, include_subfolders_override, read_filter, None, now)?;
        Ok(json!({
            "count": found.len(),
            "matches": found.iter().take(10).map(|f| &f.label).collect::<Vec<_>>(),
            "ids": found.iter().map(|f| &f.id).collect::<Vec<_>>(),
        }))
    }

    /// Refuses a rule that moves mail to a folder that is gone, before any of
    /// it runs.
    pub(crate) fn check_destination(&self, account: &str, rule: &Value) -> Result<()> {
        let rule = crate::rules::migrate_sweep_rule(rule);
        let config = self.config(account)?;
        if crate::rules::move_destination(&rule).is_some_and(|d| !move_target(&config, d)) {
            return Err(crate::i18n::tr("Destination folder no longer exists.").into());
        }
        Ok(())
    }

    /// Runs a single local rule immediately ("Run rule now") on `folder` (with
    /// optional subfolders and read/unread filter), or only on the `only`
    /// messages there, and records an `UndoGroup` so the user can undo the run.
    #[allow(clippy::too_many_arguments)]
    pub fn run_rule_now(
        &self,
        account: &str,
        rule: &Value,
        folder_override: Option<&str>,
        include_subfolders_override: Option<bool>,
        read_filter: Option<&str>,
        only: Option<std::collections::HashSet<String>>,
        now: i64,
    ) -> Result<usize> {
        self.check_destination(account, rule)?;
        let config = self.config(account)?;
        let rule = crate::rules::migrate_sweep_rule(rule);
        let pick = Pick {
            folders: Self::rule_folders(&config, &rule, folder_override, include_subfolders_override),
            read: read_filter,
            only,
            earlier: None,
        };
        let order = undo_order();
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        let (edits, count) = self.apply_rule(account, &config, &rule, &pick, now, |_| Ok(Before::Go))?;
        if !edits.is_empty() {
            UndoGroup { order, edits, rule: None, previous_rule: None, server: None }.record(&mut stack);
        }
        Ok(count)
    }

    /// Moves a sender's mail now and, with `always`, saves the rule that keeps
    /// doing it. `ids` limits it to the messages the preview counted;
    /// `serverUndo` is how to take back a server rule made just before, for
    /// the same Undo.
    pub fn sweep(&self, account: &str, spec: &Value, now: i64) -> Result<usize> {
        let config = self.config(account)?;
        let plan = resolve_sweep_plan(&config, spec)?;
        let always = spec["always"] == true;
        let (mut rule, previous) = self.swept_rule(account, &plan, spec, now)?;
        if let Some(previous) = &previous {
            crate::server_rules::linked::record(previous, &mut rule, "edit", now / 1_000_000);
        } else if always {
            let existing = self.rules(account)?;
            let last = existing.iter().filter_map(|r| r["order"].as_u64()).max().unwrap_or(existing.len() as u64);
            rule["order"] = json!(last + 1);
            crate::server_rules::linked::made(&mut rule, "new", now / 1_000_000);
        } else if let Some(fields) = rule.as_object_mut() {
            // No rule is saved, so no message remembers one.
            fields.remove("id");
        }
        let pick = Pick {
            folders: Self::rule_folders(&config, &rule, None, None),
            only: spec["ids"].as_array().map(|ids| ids.iter().filter_map(Value::as_str).map(str::to_owned).collect()),
            ..Default::default()
        };
        let order = undo_order();
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        let (edits, count) = self.apply_rule(account, &config, &rule, &pick, now, |tx| {
            if !always {
                return Ok(Before::Go);
            }
            let at = Self::record_key(account, "Rules", &val(&rule, "/id"));
            let current = tx.get_for_update(&at, true)?.map(|b| self.unpack(&b)).transpose()?;
            if current != previous {
                return Err(crate::i18n::tr("This rule changed. Open Sweep again.").into());
            }
            tx.put(&at, self.pack(&rule))?;
            Ok(Before::Wrote)
        })?;
        if always {
            self.changed("Rules");
        }
        let server = spec.get("serverUndo").filter(|u| u.is_object()).cloned();
        if !edits.is_empty() || always || server.is_some() {
            UndoGroup { order, edits, rule: always.then_some(rule), previous_rule: previous, server }.record(&mut stack);
        }
        Ok(count)
    }

    /// Makes the next Undo take back a server rule made without moving mail.
    pub(crate) fn record_server_undo(&self, account: &str, change: Value) {
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        UndoGroup { order: undo_order(), edits: vec![], rule: None, previous_rule: None, server: Some(change) }.record(&mut stack);
    }

    /// Runs the rules that go over mail already there (Sweep, older than, keep
    /// the latest) after a sync, in their order among all the rules: one that
    /// says to stop holds here too. Each goes over a message once, so mail the
    /// reader moves back stays back.
    pub fn run_sweeps(&self, account: &str, now: i64) -> Result<()> {
        let rules = self.rules(account)?;
        if !rules.iter().any(|r| r["enabled"] == true && crate::rules::needs_sweep_pass(r)) {
            return Ok(());
        }
        let config = self.config(account)?;
        for (i, stored) in rules.iter().enumerate() {
            if stored["enabled"] != true || !crate::rules::needs_sweep_pass(stored) {
                continue;
            }
            let rule = crate::rules::migrate_sweep_rule(stored);
            if crate::rules::move_destination(&rule).is_some_and(|d| !move_target(&config, d)) {
                continue;
            }
            let pick = Pick {
                folders: Self::rule_folders(&config, &rule, None, None),
                earlier: Some(&rules[..i]),
                ..Default::default()
            };
            self.apply_rule(account, &config, &rule, &pick, now, |tx| {
                // Changed, turned off or removed since the rules were read.
                let current = tx.get_for_update(Self::record_key(account, "Rules", &val(stored, "/id")), true)?;
                let same = current.map(|b| self.unpack(&b)).transpose()?.as_ref() == Some(stored);
                Ok(if same { Before::Go } else { Before::Skip })
            })?;
        }
        Ok(())
    }

    /// For each rule that keeps the latest, the messages in `folder` past the
    /// ones it keeps. Mail an earlier rule stops or moves away isn't counted.
    pub(super) fn past_kept(&self, account: &str, config: &Value, rules: &[Value], folder: &str, now: i64) -> Result<crate::rules::PastKept> {
        let mut past = crate::rules::PastKept::new();
        for (i, rule) in rules.iter().enumerate() {
            let Some(keep) = crate::rules::keep_latest_count(rule).filter(|_| rule["enabled"] == true && !rule["sweep"].is_object()) else {
                continue;
            };
            if !crate::rules::applies_in(config, rule, folder) {
                continue;
            }
            let snapshot = self.db.snapshot();
            let mut dated = vec![];
            for id in self.rule_candidates(account, rule, &[folder.to_owned()])? {
                let Some(bytes) = snapshot.get(Self::record_key(account, "Mail", &id))? else { continue };
                let msg = self.unpack(&bytes)?;
                if msg["folder"] != folder || !crate::rules::meets_conditions(rule, &msg, now) {
                    continue;
                }
                let (before, stopped) = crate::rules::rules_for(config, &rules[..i], &msg, now, &past);
                let leaves = before.iter().flat_map(|m| &m.actions).any(|a| a["type"] == "move" && a["value"] != folder);
                let date = DateTime::parse_from_rfc3339(&val(&msg, "/receivedDateTime")).ok();
                if let Some(date) = date.filter(|_| !stopped && !leaves) {
                    dated.push((date.timestamp_micros(), id));
                }
            }
            dated.sort_by(|a, b| b.cmp(a));
            past.insert(val(rule, "/id"), dated.into_iter().skip(keep).map(|(_, id)| id).collect());
        }
        Ok(past)
    }
}
