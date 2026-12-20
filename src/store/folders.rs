//! What a renamed, moved or undone folder takes along in the store: the
//! mail cached in it, the Bareed rules that name it, and the folder change
//! Undo puts back.
use super::*;

/// The folder IDs a rule names: the folder it watches, the folders its
/// Move and Copy actions file into, and "in folder" conditions.
fn remap_rule(rule: &mut Value, map: &std::collections::HashMap<String, String>) -> bool {
    let mut changed = false;
    let mut swap = |v: &mut Value| {
        if let Some(new) = v.as_str().and_then(|old| map.get(old)) {
            *v = json!(new);
            changed = true;
        }
    };
    if let Some(folder) = rule.get_mut("folder") {
        swap(folder);
    }
    for action in rule["actions"].as_array_mut().into_iter().flatten() {
        if action["type"]
            .as_str()
            .is_some_and(|t| t.contains("move") || t.contains("copy"))
        {
            if let Some(v) = action.get_mut("value") {
                swap(v);
            }
        }
    }
    for side in ["conditions", "exceptions"] {
        for c in rule[side].as_array_mut().into_iter().flatten() {
            if c["field"] == "folder" {
                if let Some(v) = c.get_mut("value") {
                    swap(v);
                }
            }
        }
    }
    changed
}

/// A message's words, lowercase, without markup, quote marks or spacing:
/// what a later reply that quotes it whole also contains.
fn words(msg: &Value) -> String {
    let content = val(msg, "/body/content");
    let text =
        if val(msg, "/body/contentType").eq_ignore_ascii_case("html") || content.contains('<') {
            crate::rich::plain(&content)
        } else {
            content
        };
    let mut out = String::new();
    for w in text
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
    {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(&w.to_lowercase());
    }
    out
}

/// What Clean up never moves: unread, flagged, pinned or categorized mail,
/// mail with attachments (a reply quotes no files), and mail Bareed is
/// still working on.
fn kept_by_cleanup(msg: &Value) -> bool {
    msg["isRead"] != true
        || msg["hasAttachments"] == true
        || msg["pinned"] == true
        || msg["flag"]["flagStatus"] == "flagged"
        || msg["categories"].as_array().is_some_and(|c| !c.is_empty())
        || msg["pendingPurge"].is_string()
        || msg["wakeAt"].is_number()
}

impl Store {
    /// Outlook's Clean up folder: the messages of `folder` whose whole text
    /// a later message of the same conversation there quotes, newest first.
    /// A message with no text cached is kept.
    pub fn redundant_messages(&self, account: &str, folder: &str) -> Result<Vec<Value>> {
        let tx = self.tx();
        let mut conversations: std::collections::BTreeMap<String, Vec<(String, String, Value)>> =
            Default::default();
        for id in self.folder_message_ids(account, folder)? {
            let Some(msg) = self.record_if_present(account, "Mail", &id)? else {
                continue;
            };
            if msg["folder"] != folder {
                continue;
            }
            let tag = self.group(&tx, account, &id, &msg)?;
            conversations
                .entry(tag)
                .or_default()
                .push((val(&msg, "/receivedDateTime"), id, msg));
        }
        let mut out = vec![];
        for list in conversations.values_mut().filter(|l| l.len() > 1) {
            list.sort_by(|a, b| a.0.cmp(&b.0));
            let texts: Vec<String> = list.iter().map(|e| words(&e.2)).collect();
            for (i, (at, id, msg)) in list.iter().enumerate() {
                if kept_by_cleanup(msg) || texts[i].is_empty() {
                    continue;
                }
                if texts[i + 1..]
                    .iter()
                    .any(|later| later.len() > texts[i].len() && later.contains(texts[i].as_str()))
                {
                    out.push(json!({"id":id,"subject":val(msg, "/subject"),"from":val(msg, "/from/emailAddress/name"),
                        "address":val(msg, "/from/emailAddress/address"),"received":at}));
                }
            }
        }
        out.sort_by(|a, b| val(b, "/received").cmp(&val(a, "/received")));
        Ok(out)
    }

    /// Moves the picked redundant messages of `folder` to Deleted Items,
    /// never deleting them, as one change Undo puts back. Only messages
    /// still redundant now move. Returns how many moved.
    pub fn clean_up(&self, account: &str, folder: &str, ids: &[String]) -> Result<usize> {
        let config = self.config(account)?;
        let trash = config["folders"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|f| f["role"] == "trash")
            .map(|f| val(f, "/id"))
            .ok_or(crate::i18n::tr("This mailbox has no Deleted Items folder."))?;
        if trash == folder {
            return Err(crate::i18n::tr("Deleted Items is not cleaned up.").into());
        }
        let redundant: std::collections::HashSet<String> = self
            .redundant_messages(account, folder)?
            .iter()
            .map(|m| val(m, "/id"))
            .collect();
        let mut picked: Vec<String> = ids
            .iter()
            .filter(|id| redundant.contains(*id))
            .cloned()
            .collect();
        Self::sort_mail_ids_by_key(account, &mut picked);
        picked.dedup();
        let order = undo_order();
        let action = json!({"type":"move","value":trash});
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        let edits = self.retrying(|| {
            let tx = self.tx();
            let mut edits = vec![];
            let mut ctx = WriteBatchCtx::default();
            for id in &picked {
                let Some(bytes) = tx.get_for_update(Self::record_key(account, "Mail", id), true)?
                else {
                    continue;
                };
                let old = self.unpack(&bytes)?;
                if old["folder"] != folder || kept_by_cleanup(&old) {
                    continue;
                }
                let mut msg = old.clone();
                self.apply_with(&tx, account, id, &mut msg, &action, &mut ctx)?;
                if let Some(edit) = UndoEdit::capture(id, &action, &old, &msg) {
                    self.write_mail_with(&tx, account, id, Some(&old), &msg, &mut ctx)?;
                    edits.push(edit);
                }
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            if !edits.is_empty() {
                self.commit(tx)?;
            }
            Ok(edits)
        })?;
        let count = edits.len();
        if count > 0 {
            UndoGroup {
                order,
                edits,
                rule: None,
                folder: None,
            }
            .record(&mut stack);
        }
        Ok(count)
    }

    /// Points every Bareed rule of the account that names a folder of
    /// `map` (old ID to new) at the new ID, keeping each rule's versions.
    /// Returns how many rules changed.
    pub fn rename_rule_folders(
        &self,
        account: &str,
        map: &std::collections::HashMap<String, String>,
    ) -> Result<usize> {
        if map.is_empty() {
            return Ok(0);
        }
        let mut count = 0;
        for rule in self.rules(account)? {
            let id = val(&rule, "/id");
            if id.is_empty() || !remap_rule(&mut rule.clone(), map) {
                continue;
            }
            if self
                .change_rule(account, &id, |r| Ok(remap_rule(r, map)))?
                .is_some()
            {
                count += 1;
            }
        }
        Ok(count)
    }

    /// Moves the mail cached in folder `old` to `new`, the same folder
    /// under its new name, so a renamed or moved IMAP folder is not
    /// downloaded again: each message keeps its record and its UID, and
    /// the folder's sync state goes along. Returns how many moved.
    pub fn move_folder_cache(&self, account: &str, old: &str, new: &str) -> Result<usize> {
        let mut moved = 0;
        for id in self.folder_message_ids(account, old)? {
            let done = self.retrying(|| {
                let tx = self.tx();
                let mk = Self::record_key(account, "Mail", &id);
                let Some(raw) = tx.get_for_update(&mk, true)? else {
                    return Ok(false);
                };
                let before = self.unpack(&raw)?;
                if before["folder"] != old {
                    return Ok(false);
                }
                let mut msg = before.clone();
                msg["folder"] = json!(new);
                let remote = val(&before, "/remote");
                let parts: Option<(u64, u64)> = serde_json::from_str::<Value>(&remote)
                    .ok()
                    .and_then(|v| match v.as_array().map(Vec::as_slice) {
                        Some([f, v, u]) if f == old => Some((v.as_u64()?, u.as_u64()?)),
                        _ => None,
                    });
                if let Some((validity, uid)) = parts {
                    let fresh = crate::provider::imap::remote_key(new, validity, uid);
                    let old_rk = key(&["remote", account, &remote]);
                    if tx.get_for_update(&old_rk, true)?.as_deref() == Some(id.as_bytes()) {
                        tx.delete(old_rk)?;
                    }
                    let new_rk = key(&["remote", account, &fresh]);
                    if tx
                        .get_for_update(&new_rk, true)?
                        .is_none_or(|p| p == id.as_bytes())
                    {
                        tx.put(new_rk, id.as_bytes())?;
                        msg["remote"] = json!(fresh);
                    }
                }
                let mut ctx = WriteBatchCtx::default();
                self.write_mail_with(&tx, account, &id, Some(&before), &msg, &mut ctx)?;
                self.flush_batch_ctx(&tx, &mut ctx)?;
                self.commit(tx)?;
                Ok(true)
            })?;
            moved += usize::from(done);
        }
        let ck = key(&["cursor", account, old]);
        if let Some(raw) = self.db.get(&ck)? {
            let mut cursor = self.unpack(&raw)?;
            cursor["folder"] = json!(new);
            self.db
                .put(key(&["cursor", account, new]), self.pack(&cursor))?;
            self.db.delete(ck)?;
        }
        Ok(moved)
    }

    /// Keeps a folder change for Undo: `inverse` is the folder job that
    /// puts it back. It takes its turn with the mail changes.
    pub fn record_folder_undo(&self, account: &str, inverse: Value) {
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        UndoGroup {
            order: undo_order(),
            edits: vec![],
            rule: None,
            folder: Some(inverse),
        }
        .record(&mut stack);
    }

    /// The folder job that undoes the last change, when that change was a
    /// folder change; it leaves the history.
    pub fn take_folder_undo(&self, account: &str) -> Option<Value> {
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        if stack.back().is_some_and(|g| g.folder.is_some()) {
            return stack.pop_back().and_then(|g| g.folder);
        }
        None
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_rule_follows_its_folders_and_nothing_else() {
        let map: std::collections::HashMap<String, String> =
            [("Projects".to_owned(), "Work/Projects".to_owned())]
                .into_iter()
                .collect();
        let mut rule = json!({"folder":"Projects","conditions":[{"field":"subject","op":"contains","value":"Projects"},
            {"field":"folder","value":"Projects"}],"actions":[{"type":"move","value":"Projects"},{"type":"forward","value":"Projects"}]});
        assert!(remap_rule(&mut rule, &map));
        assert_eq!(rule["folder"], "Work/Projects");
        assert_eq!(rule["conditions"][0]["value"], "Projects");
        assert_eq!(rule["conditions"][1]["value"], "Work/Projects");
        assert_eq!(rule["actions"][0]["value"], "Work/Projects");
        assert_eq!(rule["actions"][1]["value"], "Projects");
        assert!(!remap_rule(&mut rule, &map));
    }
}
