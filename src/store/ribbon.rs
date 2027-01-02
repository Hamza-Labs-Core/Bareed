//! Mail ribbon operations performed by the store worker.
use super::*;
use std::collections::{HashMap, HashSet};

/// What a sender index finished by the fill that reads each message holds.
const SENDERS_READY: &[u8] = b"2";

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

    /// Remembers copies the server just made, by what it calls them, so Undo
    /// moves them to Trash. Nothing is recorded, and `false` returned, when a
    /// copy is not here as a message of its own (it may be an `original`),
    /// or the mailbox has no Trash to move it to.
    pub fn record_copy_undo(&self, account: &str, folder: &str, remotes: &[String], originals: &[String]) -> Result<bool> {
        let config = self.config(account)?;
        let trash = config["folders"].as_array().into_iter().flatten()
            .find(|f| f["role"] == "trash").map(|f| val(f, "/id")).unwrap_or_default();
        if trash.is_empty() || trash == folder { return Ok(false); }
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        let mut ids = Vec::with_capacity(remotes.len());
        for remote in remotes {
            let Some(id) = self.remote_id(account, remote)? else { return Ok(false) };
            if originals.contains(&id) || self.record(account, "Mail", &id)?["folder"] != folder { return Ok(false); }
            ids.push(id);
        }
        Self::sort_mail_ids_by_key(account, &mut ids);
        ids.dedup();
        if ids.is_empty() { return Ok(false); }
        let edits = ids.into_iter().map(|id| UndoEdit {
            id, field: "folder", expected: json!(folder), inverse: json!({"type":"move","value":trash}),
        }).collect();
        UndoGroup { order: undo_order(), edits, rule: None, previous_rule: None, server: None, folder: None }.record(&mut stack);
        Ok(true)
    }

    /// Notes a copy Undo can't take back: the next Undo says so.
    pub fn record_final_copy(&self, account: &str) {
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        UndoGroup::final_copy().record(&mut stack);
    }

    pub fn run_quick_step(&self, account: &str, id: &str, step: &Value) -> Result<bool> {
        self.run_ordered_step(account, id, step, undo_order())
    }

    pub(crate) fn run_ordered_step(&self, account: &str, id: &str, step: &Value, order: u64) -> Result<bool> {
        self.run_step_on(account, &[id.to_owned()], None, step, order).map(|(_, recorded)| recorded)
    }

    /// A quick step on several messages, undone as one change. With `picked`,
    /// messages no longer in the folder they were picked in are left alone.
    /// Gives how many it took, and whether Undo can put them back.
    pub(crate) fn run_step_on(&self, account: &str, ids: &[String], picked: Option<&PickedIn>, step: &Value, order: u64) -> Result<(usize, bool)> {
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
        self.edit_mail_with_folders(account, picked.map(|p| (p.folder.as_str(), "")), picked.and_then(|p| p.folders.as_ref()),
            ids, &action, None, order)
    }
}

/// Where the messages of a selection were when they were picked: all in one
/// folder, or each in its own.
pub(crate) struct PickedIn {
    pub folder: String,
    pub folders: Option<std::collections::HashMap<String, String>>,
}
impl PickedIn {
    /// As a job of several messages carries it.
    pub fn of(body: &Value) -> Self {
        let folders = body["folders"].as_object().map(|m| {
            m.iter().filter_map(|(id, f)| f.as_str().filter(|f| !f.is_empty()).map(|f| (id.clone(), f.to_owned()))).collect()
        });
        Self { folder: val(body, "/folder"), folders }
    }
    /// Whether the message `id`, as it is now, is still there to act on.
    pub fn still_holds(&self, id: &str, message: &Value) -> bool {
        let folder = self.folders.as_ref().and_then(|m| m.get(id)).unwrap_or(&self.folder);
        !folder.is_empty() && message["folder"] == folder.as_str() && !message["pendingPurge"].is_string()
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
/// Mail, where archiving puts it; never one inside Trash or Deleted Items.
fn move_target(config: &Value, folder: &str) -> bool {
    (physical_id(config, folder) || is_archive_all_folder(config, folder)) && !crate::rules::in_deleted(config, folder)
}

fn move_action_for(config: &Value, destination: &str) -> Value {
    let mut action = json!({"type": "move", "value": destination});
    if is_archive_all_folder(config, destination) {
        action["archiveAll"] = json!(true);
    }
    action
}

fn resolve_sweep_plan(config: &Value, spec: &Value) -> Result<SweepPlan> {
    let raw_folder = val(spec, "/folder");
    if !raw_folder.is_empty() && raw_folder.trim().is_empty() {
        return Err(crate::i18n::tr("Choose a sender and a different destination.").into());
    }
    if raw_folder != "*" && raw_folder.trim() == "*" {
        return Err(crate::i18n::tr(
            "A folder literally named * can't be used as a rule scope because * means All folders. Choose another folder or All folders.",
        )
        .into());
    }
    let folder_scope = raw_folder;
    if folder_scope == "*" && spec["allFolders"] != true && physical_id(config, "*") {
        return Err(crate::i18n::tr(
            "A folder literally named * can't be used as a rule scope because * means All folders. Choose another folder or All folders.",
        )
        .into());
    }
    let match_domain = spec["matchDomain"] == true;
    let raw_sender_str = val(spec, "/sender");
    let raw_sender = crate::junk::RawSender::new(&raw_sender_str);
    let sender = if match_domain {
        crate::rules::sender_domain(raw_sender.as_raw()).unwrap_or_default()
    } else {
        crate::rules::fold_address_raw(raw_sender.as_raw())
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
    if crate::rules::in_deleted(config, &destination) || crate::rules::in_deleted(config, &folder_scope) {
        return Err(crate::i18n::tr(crate::rules::IN_DELETED).into());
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
    pub only: Option<HashSet<String>>,
    /// Set when Bareed runs the rule by itself: all the rules, made ready,
    /// and this rule's place among them. Any rule before it may stop it, and
    /// it goes over no message a second time.
    pub earlier: Option<(&'a crate::rules::Prepared<'a>, usize)>,
    /// Only these messages need a look: the ones changed since the last
    /// pass, and those that have just grown old enough.
    pub look: Option<Vec<String>>,
}

/// Messages a rule changes in one transaction.
const RULE_BATCH: usize = 500;

/// A message a rule acts on.
pub(crate) struct Found {
    pub id: String,
    pub folder: String,
    date: Option<i64>,
    label: String,
    /// The record as it was when chosen: unchanged, it needs no second look.
    seen: u64,
}

/// What a rule does here besides sending.
struct Acts<'a> {
    store: &'a Store,
    account: &'a str,
    actions: Vec<Value>,
    destination: String,
    sends: bool,
    senders: crate::junk::Senders,
    junk: String,
    conditions: crate::rules::Conditions,
}

/// What the caller did in the transaction, before the mail is changed.
enum Before {
    /// Change nothing.
    Skip,
    Go,
    /// Something was written, so save even when no mail changes.
    Wrote,
}

/// How one batch of a rule's work ended.
enum Step {
    Done(Vec<UndoEdit>, usize, Vec<String>),
    /// The caller chose to change nothing.
    Skipped,
    /// A message kept as one of the latest is gone or changed: choose again.
    Again,
}

impl Acts<'_> {
    /// The actions for `msg`: a trusted sender's mail never goes to Junk.
    fn on(&self, msg: &Value) -> Vec<Value> {
        let mut actions = self.actions.clone();
        let contact = self.senders.policy.contacts
            && self
                .store
                .is_contact(
                    self.account,
                    crate::junk::RawSender::from_message(msg).as_raw(),
                )
                .unwrap_or(false);
        crate::junk::spare_known(&mut actions, msg, &self.senders, &self.junk, contact);
        actions
    }
}

fn seen(bytes: &[u8]) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    bytes.hash(&mut h);
    h.finish()
}

impl Store {
    fn acts<'a>(&'a self, account: &'a str, config: &Value, rule: &Value) -> Result<Acts<'a>> {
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
            store: self,
            account,
            actions,
            destination,
            sends,
            senders: self.junk_senders(account)?,
            junk: self.junk_folder(account)?.unwrap_or_default(),
            conditions: crate::rules::Conditions::of(rule),
        })
    }

    /// The folders `rule` goes over: `folder`, or its own. Every folder means
    /// the inbox alone when the mail is archived to Gmail's All Mail: in any
    /// other folder there it would lose that label. A folder inside Trash or
    /// Deleted Items is never one.
    pub(crate) fn rule_folders(config: &Value, rule: &Value, folder: Option<&str>, subfolders: Option<bool>) -> Vec<String> {
        if crate::rules::has_malformed_folder_spec(rule) {
            return vec![];
        }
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

    /// Makes the sender entries of mail stored before Bareed kept them, or
    /// before they were made from the message itself. Runs once for each
    /// account, the first time a Sweep needs them.
    fn index_senders(&self, account: &str) -> Result<()> {
        let ready = key(&["from-ready", account]);
        if self.db.get(&ready)?.as_deref() == Some(SENDERS_READY) {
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
                    // Held so the message can't move between the read and
                    // the write. Its folder and sender come from the message
                    // itself: a summary from before 2026-12-12 has no folder.
                    let Some(bytes) = tx.get_for_update(Self::record_key(account, "Mail", id), true)? else {
                        continue;
                    };
                    let summary = key(&["brief", account, id]);
                    let Some(brief_bytes) = tx.get(&summary)? else {
                        continue;
                    };
                    // Fall back to the summary if the cached message itself can't
                    // be read, so one corrupt record doesn't block indexing the rest.
                    let (folder, address) = match self.unpack(&bytes) {
                        Ok(msg) => (val(&msg, "/folder"), val(&msg, "/from/emailAddress/address")),
                        Err(_) => match self.unpack(&brief_bytes) {
                            Ok(brief) => (val(&brief, "/folder"), val(&brief, "/address")),
                            Err(_) => continue,
                        },
                    };
                    // What an earlier fill put under no folder.
                    for k in self.sender_keys(account, "", &address, id) {
                        tx.delete(k)?;
                    }
                    for k in self.sender_keys(account, &folder, &address, id) {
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
                tx.put(&ready, SENDERS_READY)?;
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
        Ok(ids)
    }

    /// The messages a rule may act on, each once: those `pick` names to look
    /// at, or every candidate; with `only`, of those the ones it counted.
    fn rule_todo(&self, account: &str, rule: &Value, pick: &Pick, only: bool) -> Result<Vec<String>> {
        let mut ids = match &pick.look {
            Some(ids) => ids.clone(),
            None => self.rule_candidates(account, rule, &pick.folders)?,
        };
        if let Some(counted) = pick.only.as_ref().filter(|_| only) {
            ids.retain(|id| counted.contains(id));
        }
        Self::sort_mail_ids_by_key(account, &mut ids);
        ids.dedup();
        Ok(ids)
    }

    /// Whether `rule` acts on `msg` as it is now, before keeping the latest.
    fn rule_fits(
        rule: &Value,
        acts: &Acts<'_>,
        pick: &Pick,
        folders: &HashSet<String>,
        id: &str,
        msg: &Value,
        now: i64,
    ) -> bool {
        pick.only.as_ref().is_none_or(|ids| ids.contains(id))
            && msg["folder"].as_str().is_some_and(|f| folders.contains(f))
            && msg["folder"] != acts.destination.as_str()
            && !msg["pendingPurge"].is_string()
            && msg["pendingPurge"] != true
            && !msg["wakeAt"].is_number()
            && match pick.read {
                Some("read") => msg["isRead"] == true,
                Some("unread") => msg["isRead"] != true,
                _ => true,
            }
            && acts.conditions.meets(msg, now)
            && (acts.sends || acts.actions.is_empty() || !acts.on(msg).is_empty())
            && pick.earlier.is_none_or(|(rules, i)| {
                !crate::rules::already_ran(rule, msg) && !rules.stopped_before(i, msg, now)
            })
    }

    /// The messages `rule` acts on now, and the latest ones it keeps. Every
    /// preview, Sweep, "run now" and automatic pass asks here or in
    /// [`Self::apply_rule`], by the same checks, so what is counted is what
    /// is changed.
    fn rule_picks(
        &self,
        account: &str,
        rule: &Value,
        acts: &Acts<'_>,
        pick: &Pick,
        now: i64,
    ) -> Result<(Vec<Found>, Vec<Found>)> {
        // Which ones are the latest is asked of all the mail, not only of
        // what a preview counted.
        let every = Pick { folders: vec![], read: pick.read, only: None, earlier: pick.earlier, look: None };
        let folders: HashSet<String> = pick.folders.iter().cloned().collect();
        let ids = self.rule_todo(account, rule, pick, false)?;
        let keep = crate::rules::keep_latest_count(rule);
        let snapshot = self.db.snapshot();
        let mut found = Vec::new();
        for id in ids {
            let Some(bytes) = snapshot.get(Self::record_key(account, "Mail", &id))? else { continue };
            let msg = self.unpack(&bytes)?;
            if !Self::rule_fits(rule, acts, &every, &folders, &id, &msg, now) {
                continue;
            }
            let date = DateTime::parse_from_rfc3339(&val(&msg, "/receivedDateTime")).ok().map(|t| t.timestamp_micros());
            if keep.is_some() && date.is_none() {
                // It can't be told from the latest, so it stays.
                continue;
            }
            let (subject, from, folder) = (
                val(&msg, "/subject"),
                val(&msg, "/from/emailAddress/address"),
                val(&msg, "/folder"),
            );
            let label = match (subject.trim().is_empty(), from.trim().is_empty()) {
                (true, _) => from,
                (_, true) => subject,
                _ => format!("{subject} — {from}"),
            };
            found.push(Found { id, folder, date, label, seen: seen(&bytes) });
        }
        found.sort_by(|a, b| (b.date, &b.id).cmp(&(a.date, &a.id)));
        let kept = keep.map_or(vec![], |n| found.drain(..n.min(found.len())).collect());
        if let Some(only) = &pick.only {
            found.retain(|f| only.contains(&f.id));
        }
        Ok((found, kept))
    }

    /// Applies `rule` to the mail it picks, a batch of messages to a
    /// transaction. Each message is checked once, under its lock; one that
    /// was chosen among the latest and hasn't changed since needs no second
    /// look. `before` runs in the first transaction, before any mail is
    /// changed. What each batch did is added to `edits` as it commits, so an
    /// error part way leaves what was done there to undo. Returns how many
    /// messages changed and which ones the rule acted on.
    fn apply_rule(
        &self,
        account: &str,
        config: &Value,
        rule: &Value,
        pick: &Pick,
        now: i64,
        mut before: impl FnMut(&Tx) -> Result<Before>,
        edits: &mut Vec<UndoEdit>,
    ) -> Result<(usize, Vec<String>)> {
        if crate::rules::has_malformed_folder_spec(rule) {
            return Ok((0, vec![]));
        }
        let acts = self.acts(account, config, rule)?;
        let remembers = crate::rules::needs_sweep_pass(rule);
        let folders: HashSet<String> = pick.folders.iter().cloned().collect();
        let every = Pick { folders: vec![], read: pick.read, only: None, earlier: pick.earlier, look: None };
        let (mut count, mut acted, mut began) = (0usize, Vec::new(), false);
        for _ in 0..WRITE_ATTEMPTS {
            // What to go over: the id, and the record as it was if chosen
            // among the latest. The ones kept must still be there.
            let (todo, kept): (Vec<(String, Option<u64>)>, Vec<(String, u64)>) = if acts.actions.is_empty() {
                Default::default()
            } else if crate::rules::keep_latest_count(rule).is_some() {
                let (found, kept) = self.rule_picks(account, rule, &acts, pick, now)?;
                let mut todo: Vec<_> = found.into_iter().map(|f| (f.id, Some(f.seen))).collect();
                Self::sort_by_mail_key(account, &mut todo, |t| t.0.as_str());
                (todo, kept.into_iter().map(|f| (f.id, f.seen)).collect())
            } else {
                (self.rule_todo(account, rule, pick, true)?.into_iter().map(|id| (id, None)).collect(), vec![])
            };
            let mut batches: Vec<&[(String, Option<u64>)]> = todo.chunks(RULE_BATCH).collect();
            if batches.is_empty() {
                batches.push(&[]);
            }
            let mut again = false;
            for (n, batch) in batches.into_iter().enumerate() {
                let step = self.retrying(|| {
                    let tx = self.tx();
                    let mut locks: Vec<(&str, Option<u64>, bool)> = batch.iter().map(|(id, s)| (id.as_str(), *s, true)).collect();
                    if n == 0 {
                        locks.extend(kept.iter().map(|(id, s)| (id.as_str(), Some(*s), false)));
                        Self::sort_by_mail_key(account, &mut locks, |l| l.0);
                    }
                    let mut picked = Vec::new();
                    for (id, chosen, act) in locks {
                        let bytes = tx.get_for_update(Self::record_key(account, "Mail", id), true)?;
                        let same = bytes.as_deref().is_some_and(|b| chosen == Some(seen(b)));
                        let msg = bytes.as_deref().map(|b| self.unpack(b)).transpose()?;
                        let fits = same || msg.as_ref().is_some_and(|m| Self::rule_fits(rule, &acts, &every, &folders, id, m, now));
                        match msg {
                            Some(msg) if fits && act && pick.only.as_ref().is_none_or(|o| o.contains(id)) => {
                                picked.push((id.to_owned(), msg))
                            }
                            _ if fits || act || same => {}
                            // A message kept as one of the latest has gone,
                            // so another takes its place.
                            _ => return Ok(Step::Again),
                        }
                    }
                    let wrote = if began {
                        false
                    } else {
                        match before(&tx)? {
                            Before::Skip => return Ok(Step::Skipped),
                            Before::Go => false,
                            Before::Wrote => true,
                        }
                    };
                    let mut ctx = WriteBatchCtx::default();
                    let (mut done, mut changed, mut ids) = (Vec::new(), 0usize, Vec::new());
                    let mut dirty = false;
                    for (id, old) in picked {
                        let mut msg = old.clone();
                        for action in &acts.on(&old) {
                            let step = msg.clone();
                            self.apply_with(&tx, account, &id, &mut msg, action, &mut ctx)?;
                            done.extend(UndoEdit::capture(&id, action, &step, &msg));
                        }
                        let did_change = msg != old;
                        changed += usize::from(did_change);
                        if remembers {
                            crate::rules::mark_ran(rule, &mut msg);
                        }
                        if msg != old {
                            if let Some((prepared, idx)) = pick.earlier {
                                ctx.skip_rule_touch = !did_change || !prepared.other_sweep_applies(idx, &val(&msg, "/folder"));
                            }
                            self.write_mail_with(&tx, account, &id, Some(&old), &msg, &mut ctx)?;
                            ctx.skip_rule_touch = false;
                            dirty = true;
                        }
                        ids.push(id);
                    }
                    self.flush_batch_ctx(&tx, &mut ctx)?;
                    if dirty || wrote {
                        self.commit(tx)?;
                    }
                    Ok(Step::Done(done, changed, ids))
                })?;
                match step {
                    Step::Done(done, changed, ids) => {
                        began = true;
                        edits.extend(done);
                        count += changed;
                        acted.extend(ids);
                    }
                    Step::Skipped => return Ok((count, acted)),
                    Step::Again => {
                        again = true;
                        break;
                    }
                }
            }
            if !again {
                return Ok((count, acted));
            }
        }
        Err(Box::new(RemoteChanged))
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
        let (found, _) = self.rule_picks(account, &rule, &acts, &pick, now)?;
        let mut out = json!({"count": found.len(), "ids": found.iter().map(|f| &f.id).collect::<Vec<_>>()});
        let rules = self.rules(account)?;
        if let Some(existing) = crate::rules::find_existing_sweep_rule(&rules, crate::junk::RawSender::new(&plan.sender), plan.match_domain, &plan.folder_scope) {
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
        only: Option<HashSet<String>>,
        now: i64,
    ) -> Result<Vec<Found>> {
        if crate::rules::has_malformed_folder_spec(rule) {
            return Ok(vec![]);
        }
        let config = self.config(account)?;
        let rule = crate::rules::migrate_sweep_rule(rule);
        let pick = Pick { folders: Self::rule_folders(&config, &rule, folder, subfolders), read, only, ..Default::default() };
        let acts = self.acts(account, &config, &rule)?;
        Ok(self.rule_picks(account, &rule, &acts, &pick, now)?.0)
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

    /// Refuses a rule that moves mail to a folder that is gone, or into one
    /// inside Trash or Deleted Items, before any of it runs.
    pub(crate) fn check_destination(&self, account: &str, rule: &Value) -> Result<()> {
        let rule = crate::rules::migrate_sweep_rule(rule);
        let config = self.config(account)?;
        for action in rule["actions"].as_array().into_iter().flatten() {
            let Some(d) = action["value"].as_str().filter(|d| !d.is_empty()) else {
                continue;
            };
            if !matches!(action["type"].as_str(), Some("move" | "copy")) {
                continue;
            }
            if crate::rules::in_deleted(&config, d) {
                return Err(crate::i18n::tr(crate::rules::IN_DELETED).into());
            }
            if !move_target(&config, d) || (action["type"] == "copy" && !physical_id(&config, d)) {
                return Err(crate::i18n::tr("Destination folder no longer exists.").into());
            }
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
        only: Option<HashSet<String>>,
        now: i64,
    ) -> Result<usize> {
        self.run_rule_on(account, rule, folder_override, include_subfolders_override, read_filter, only, now).map(|(count, _)| count)
    }

    /// [`Self::run_rule_now`], also saying which messages the rule acted on.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn run_rule_on(
        &self,
        account: &str,
        rule: &Value,
        folder_override: Option<&str>,
        include_subfolders_override: Option<bool>,
        read_filter: Option<&str>,
        only: Option<HashSet<String>>,
        now: i64,
    ) -> Result<(usize, Vec<String>)> {
        if crate::rules::has_malformed_folder_spec(rule) {
            return Ok((0, vec![]));
        }
        self.check_destination(account, rule)?;
        let config = self.config(account)?;
        let rule = crate::rules::migrate_sweep_rule(rule);
        let pick = Pick {
            folders: Self::rule_folders(&config, &rule, folder_override, include_subfolders_override),
            read: read_filter,
            only,
            ..Default::default()
        };
        let order = undo_order();
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        let mut edits = Vec::new();
        let result = self.apply_rule(account, &config, &rule, &pick, now, |_| Ok(Before::Go), &mut edits);
        if !edits.is_empty() {
            UndoGroup { order, edits, rule: None, previous_rule: None, server: None, folder: None }.record(&mut stack);
        }
        result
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
        let mut edits = Vec::new();
        let mut saved = false;
        let result = self.apply_rule(
            account,
            &config,
            &rule,
            &pick,
            now,
            |tx| {
                if !always {
                    return Ok(Before::Go);
                }
                let at = Self::record_key(account, "Rules", &val(&rule, "/id"));
                let current = tx.get_for_update(&at, true)?.map(|b| self.unpack(&b)).transpose()?;
                if current != previous {
                    return Err(crate::i18n::tr("This rule changed. Open Sweep again.").into());
                }
                tx.put(&at, self.pack(&rule))?;
                saved = true;
                Ok(Before::Wrote)
            },
            &mut edits,
        );
        if saved {
            self.changed("Rules");
        }
        let server = spec.get("serverUndo").filter(|u| u.is_object()).cloned();
        if !edits.is_empty() || saved || server.is_some() {
            UndoGroup { order, edits, rule: saved.then(|| rule.clone()), previous_rule: if saved { previous } else { None }, server, folder: None }
                .record(&mut stack);
        }
        result.map(|(count, _)| count)
    }

    /// Makes the next Undo take back a server rule made without moving mail.
    pub(crate) fn record_server_undo(&self, account: &str, change: Value) {
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        UndoGroup { order: undo_order(), edits: vec![], rule: None, previous_rule: None, server: Some(change), folder: None }.record(&mut stack);
    }

    /// The messages changed since the rules last went over the mail: each
    /// note as read, the message, and the folders it changed in.
    fn rule_touches(&self, account: &str) -> Result<Vec<(Vec<u8>, Vec<u8>, String, Vec<String>)>> {
        let mut out = Vec::new();
        for row in self.rows(key(&["rule-touch", account])) {
            let (k, v) = row?;
            let id = split_key(&k).last().map(|id| String::from_utf8_lossy(id).into_owned()).unwrap_or_default();
            let text = String::from_utf8_lossy(&v).into_owned();
            let folders = text.split('\n').skip(1).map(str::to_owned).collect();
            out.push((k.to_vec(), v.to_vec(), id, folders));
        }
        Ok(out)
    }

    /// Forgets the markers a pass has seen, unless the message changed again
    /// since: that change waits for the next pass.
    fn forget_touches(&self, touches: &[(Vec<u8>, Vec<u8>, String, Vec<String>)]) -> Result<()> {
        for batch in touches.chunks(RULE_BATCH) {
            self.retrying(|| {
                let tx = self.tx();
                for (k, v, _, _) in batch {
                    if tx.get_for_update(k, true)?.as_deref() == Some(v.as_slice()) {
                        tx.delete(k)?;
                    }
                }
                tx.commit()?;
                Ok(())
            })?;
        }
        Ok(())
    }

    /// The messages in `folders` received from `from` up to `to` (in
    /// microseconds), read from the date-ordered list, and every message
    /// that sorts by a snooze or a pin instead of its date.
    fn received_between(&self, account: &str, folders: &[String], from: i64, to: i64) -> Result<Vec<String>> {
        let mut ids = Vec::new();
        if from >= to {
            return Ok(ids);
        }
        let snapshot = self.db.snapshot();
        let mut read = |lower: Vec<u8>, upper: Vec<u8>| -> Result<()> {
            let mut bounds = ReadOptions::default();
            bounds.set_iterate_range(lower..upper);
            for hit in snapshot.iterator_opt(IteratorMode::Start, bounds) {
                if let Some(id) = split_key(&hit?.0).last() {
                    ids.push(String::from_utf8_lossy(id).into_owned());
                }
            }
            Ok(())
        };
        for folder in folders {
            // Newest first: `to` sorts before `from`.
            read(
                key(&["list", account, folder, &sort_key(to.saturating_sub(1))]),
                key(&["list", account, folder, &sort_key(from.saturating_sub(1))]),
            )?;
        }
        let woke = key(&["woke", account]);
        read(woke.clone(), prefix_upper(&woke).unwrap_or_default())?;
        Ok(ids)
    }

    /// Runs the rules that go over mail already there (Sweep, older than, keep
    /// the latest) after a sync, in their order among all the rules: one that
    /// says to stop holds here too. Each goes over a message once, so mail the
    /// reader moves back stays back.
    ///
    /// Once a pass has gone over everything, the next looks only at mail
    /// changed since and mail that has just grown old enough; a rule that
    /// keeps the latest goes over its folders again only when mail there
    /// changed. A change to any rule or folder starts over.
    pub fn run_sweeps(&self, account: &str, now: i64) -> Result<()> {
        let touches = self.rule_touches(account)?;
        let rules = self.rules(account)?;
        if !rules.iter().any(|r| {
            r["enabled"] == true
                && !crate::rules::has_malformed_folder_spec(r)
                && crate::rules::needs_sweep_pass(r)
        }) {
            return self.forget_touches(&touches);
        }
        let config = self.config(account)?;
        let prepared = crate::rules::Prepared::new(&config, &rules);
        let signature = {
            use std::hash::{Hash, Hasher};
            let mut h = std::collections::hash_map::DefaultHasher::new();
            serde_json::to_string(&rules)?.hash(&mut h);
            serde_json::to_string(&config["folders"])?.hash(&mut h);
            format!("{:016x}", h.finish())
        };
        let state_key = key(&["rule-pass", account]);
        let last = self
            .db
            .get(&state_key)?
            .map(|b| self.unpack(&b))
            .transpose()?
            .filter(|state| state["signature"] == signature.as_str())
            .and_then(|state| state["at"].as_i64())
            .filter(|&at| at <= now);
        let touched_in: HashSet<&str> = touches.iter().flat_map(|t| t.3.iter().map(String::as_str)).collect();
        // Pre-index touched IDs by sender/domain from lightweight `brief`
        // metadata once per pass so sender-scoped rules never unpack unrelated
        // messages (and a corrupt unrelated message never aborts a pass).
        // Touches whose `brief` cannot be unpacked are tracked separately and
        // checked against the existing `"from"` index per sender rule so valid
        // full Mail records are never silently dropped.
        let mut touched_by_sender: HashMap<String, Vec<usize>> = HashMap::new();
        let mut touched_by_domain: HashMap<String, Vec<usize>> = HashMap::new();
        let mut unreadable_brief_touches: Vec<usize> = Vec::new();
        let mut deleted_touched_in: HashSet<&str> = HashSet::new();
        if last.is_some() && !touches.is_empty() {
            use unicode_casefold::UnicodeCaseFold;
            let snapshot = self.db.snapshot();
            for (idx, (_, _, id, folders)) in touches.iter().enumerate() {
                match snapshot.get(key(&["brief", account, id]))? {
                    None => {
                        for f in folders {
                            deleted_touched_in.insert(f.as_str());
                        }
                    }
                    Some(raw) => match self.unpack(&raw) {
                        Ok(brief) => {
                            let addr: String = val(&brief, "/address").trim().case_fold().collect();
                            if !addr.is_empty() {
                                if let Some((_, domain)) =
                                    addr.rsplit_once('@').filter(|(_, d)| !d.trim().is_empty())
                                {
                                    touched_by_domain
                                        .entry(domain.trim().to_owned())
                                        .or_default()
                                        .push(idx);
                                }
                                touched_by_sender.entry(addr).or_default().push(idx);
                            }
                        }
                        Err(_) => {
                            unreadable_brief_touches.push(idx);
                        }
                    },
                }
            }
        }
        for (i, stored) in rules.iter().enumerate() {
            if stored["enabled"] != true
                || crate::rules::has_malformed_folder_spec(stored)
                || !crate::rules::needs_sweep_pass(stored)
            {
                continue;
            }
            let rule = crate::rules::migrate_sweep_rule(stored);
            if crate::rules::move_destination(&rule).is_some_and(|d| !move_target(&config, d)) {
                continue;
            }
            let folders = Self::rule_folders(&config, &rule, None, None);
            let only_sender = crate::rules::only_sender(&rule);
            let crossed = |days: u64| -> Result<Vec<String>> {
                let span = crate::rules::days_to_micros(days);
                let mut ids = self.received_between(
                    account,
                    &folders,
                    last.unwrap_or(now).saturating_sub(span),
                    now.saturating_sub(span),
                )?;
                if let Some((sender, domain)) = &only_sender {
                    if !ids.is_empty() {
                        self.index_senders(account)?;
                        let tag = self.sender_tag(sender, *domain);
                        let snapshot = self.db.snapshot();
                        let mut matched = Vec::new();
                        for id in ids {
                            let mut belongs = false;
                            for f in &folders {
                                if snapshot.get(key(&["from", account, &tag, f, &id]))?.is_some() {
                                    belongs = true;
                                    break;
                                }
                            }
                            if belongs {
                                matched.push(id);
                            }
                        }
                        ids = matched;
                    }
                }
                Ok(ids)
            };
            let folder_set: HashSet<&str> = folders.iter().map(String::as_str).collect();
            let sender_touches = |sender: &str, domain: bool| -> Result<Vec<String>> {
                let list = if domain {
                    touched_by_domain.get(sender)
                } else {
                    touched_by_sender.get(sender)
                };
                let mut ids: Vec<String> = list
                    .into_iter()
                    .flatten()
                    .filter(|&&idx| touches[idx].3.iter().any(|f| folder_set.contains(f.as_str())))
                    .map(|&idx| touches[idx].2.clone())
                    .collect();
                if !unreadable_brief_touches.is_empty() {
                    self.index_senders(account)?;
                    let tag = self.sender_tag(sender, domain);
                    let snapshot = self.db.snapshot();
                    for &idx in &unreadable_brief_touches {
                        let (_, _, id, touch_folders) = &touches[idx];
                        if touch_folders.iter().any(|f| {
                            folder_set.contains(f.as_str())
                                && snapshot
                                    .get(key(&["from", account, &tag, f, id]))
                                    .ok()
                                    .flatten()
                                    .is_some()
                        }) {
                            ids.push(id.clone());
                        }
                    }
                }
                Ok(ids)
            };
            let look = match last {
                None => None,
                Some(_) if crate::rules::keep_latest_count(&rule).is_some() => {
                    let changed = match &only_sender {
                        Some((sender, domain)) => {
                            !sender_touches(sender, *domain)?.is_empty()
                                || folders.iter().any(|f| deleted_touched_in.contains(f.as_str()))
                        }
                        None => folders.iter().any(|f| touched_in.contains(f.as_str())),
                    } || crate::rules::older_than_days(&rule)
                        .map(crossed)
                        .transpose()?
                        .is_some_and(|ids| !ids.is_empty());
                    if !changed {
                        continue;
                    }
                    None
                }
                Some(_) => {
                    let mut ids: Vec<String> = match &only_sender {
                        Some((sender, domain)) => sender_touches(sender, *domain)?,
                        None => touches
                            .iter()
                            .filter(|t| t.3.iter().any(|f| folder_set.contains(f.as_str())))
                            .map(|t| t.2.clone())
                            .collect(),
                    };
                    if let Some(days) = crate::rules::older_than_days(&rule) {
                        ids.extend(crossed(days)?);
                    }
                    if ids.is_empty() {
                        continue;
                    }
                    Some(ids)
                }
            };
            let pick = Pick { folders, earlier: Some((&prepared, i)), look, ..Default::default() };
            self.apply_rule(
                account,
                &config,
                &rule,
                &pick,
                now,
                |tx| {
                    // Changed, turned off or removed since the rules were read.
                    let current = tx.get_for_update(Self::record_key(account, "Rules", &val(stored, "/id")), true)?;
                    let same = current.map(|b| self.unpack(&b)).transpose()?.as_ref() == Some(stored);
                    Ok(if same { Before::Go } else { Before::Skip })
                },
                &mut Vec::new(),
            )?;
        }
        self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(key(&["account", account]), false)?.is_some() {
                tx.put(&state_key, self.pack(&json!({"signature": signature, "at": now})))?;
                tx.commit()?;
            }
            Ok(())
        })?;
        self.forget_touches(&touches)
    }

    /// For each rule that keeps the latest, the messages in `folder` past the
    /// ones it keeps. Mail an earlier rule stops or moves away isn't counted.
    pub(super) fn past_kept(&self, account: &str, prepared: &crate::rules::Prepared, rules: &[Value], folder: &str, now: i64) -> Result<crate::rules::PastKept> {
        let mut past = crate::rules::PastKept::new();
        for (i, rule) in rules.iter().enumerate() {
            let Some(keep) = crate::rules::keep_latest_count(rule).filter(|_| rule["enabled"] == true && !rule["sweep"].is_object()) else {
                continue;
            };
            let snapshot = self.db.snapshot();
            let mut dated = vec![];
            for id in self.rule_candidates(account, rule, &[folder.to_owned()])? {
                let Some(bytes) = snapshot.get(Self::record_key(account, "Mail", &id))? else { continue };
                let msg = self.unpack(&bytes)?;
                if msg["folder"] != folder || !prepared.matches(i, &msg, now) {
                    continue;
                }
                let (before, stopped) = prepared.rules_before(i, &msg, now, &past);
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
