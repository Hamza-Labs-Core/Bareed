//! What a renamed, moved or undone folder takes along in the store: the
//! mail cached in it, the Bareed rules that name it, and the folder change
//! Undo puts back.
use super::*;

/// The folder IDs a rule names: the folder it watches, the folders its
/// Move and Copy actions file into, "in folder" conditions, and automatic
/// Sweep source/destination folders.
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
    if let Some(sweep) = rule.get_mut("sweep").and_then(Value::as_object_mut) {
        for field in ["folder", "destination"] {
            if let Some(v) = sweep.get_mut(field) {
                swap(v);
            }
        }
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

/// Tokenizes one line into lowercase alphanumeric words, preserving word boundaries.
fn line_tokens(line: &str) -> Vec<String> {
    line.split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .map(|w| w.to_lowercase())
        .collect()
}

/// Plain text lines of a message body.
fn body_plain_text(msg: &Value) -> String {
    let content = val(msg, "/body/content");
    if val(msg, "/body/contentType").eq_ignore_ascii_case("html") || content.contains('<') {
        crate::rich::plain(&content)
    } else {
        content
    }
}

/// Non-empty tokenized lines of a message body.
fn message_lines(msg: &Value) -> Vec<Vec<String>> {
    body_plain_text(msg)
        .lines()
        .map(line_tokens)
        .filter(|t| !t.is_empty())
        .collect()
}

/// Extracts inner HTML of top-level `<blockquote>...</blockquote>` elements.
fn html_blockquotes(html: &str) -> Vec<String> {
    let lower = html.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    let mut out = Vec::new();
    let mut i = 0usize;
    let mut depth = 0usize;
    let mut content_start = 0usize;
    while i < bytes.len() {
        if bytes[i] == b'<' {
            let rest = &lower[i..];
            if rest.starts_with("<blockquote")
                && rest
                    .as_bytes()
                    .get(11)
                    .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>' || *b == b'/')
            {
                if let Some(close) = rest.find('>') {
                    if depth == 0 {
                        content_start = i + close + 1;
                    }
                    depth += 1;
                    i += close + 1;
                    continue;
                }
            } else if rest.starts_with("</blockquote")
                && rest
                    .as_bytes()
                    .get(12)
                    .is_some_and(|b| b.is_ascii_whitespace() || *b == b'>')
            {
                if let Some(close) = rest.find('>') {
                    if depth > 0 {
                        depth -= 1;
                        if depth == 0 && content_start <= i {
                            out.push(html[content_start..i].to_owned());
                        }
                    }
                    i += close + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// Strips leading reply quote markers (`>` / `> ` repeated) from one line and
/// returns `(had_quote_marker, stripped_text)`.
fn strip_quote_prefix(line: &str) -> (bool, &str) {
    let mut rest = line.trim_start();
    let mut quoted = false;
    while let Some(after) = rest.strip_prefix('>') {
        quoted = true;
        rest = after.trim_start();
    }
    (quoted, rest)
}

/// Whether a line inside a quoted block is a standard reply attribution header
/// (e.g. `On Monday Ann wrote:`, `From: ...`, `Sent: ...`, `Date: ...`, `To: ...`, `Subject: ...`).
fn is_quote_header_line(line: &str) -> bool {
    let trimmed = line.trim();
    let lower = trimmed.to_ascii_lowercase();
    (lower.starts_with("on ") && lower.ends_with("wrote:"))
        || lower.starts_with("from:")
        || lower.starts_with("sent:")
        || lower.starts_with("date:")
        || lower.starts_with("to:")
        || lower.starts_with("cc:")
        || lower.starts_with("subject:")
        || lower.contains("original message")
}

/// Extracts quoted blocks from a reply message: each block is a list of
/// `(raw_stripped_line, tokenized_words)` from an identifiable quotation
/// (`<blockquote>`, `>`-prefixed lines, or lines following a reply separator).
fn quoted_blocks(msg: &Value) -> Vec<Vec<(String, Vec<String>)>> {
    let mut blocks = Vec::new();
    let content = val(msg, "/body/content");
    let is_html = val(msg, "/body/contentType").eq_ignore_ascii_case("html") || content.contains('<');
    if is_html {
        for bq in html_blockquotes(&content) {
            let plain = crate::rich::plain(&bq);
            let lines: Vec<(String, Vec<String>)> = plain
                .lines()
                .map(|l| {
                    let (_, stripped) = strip_quote_prefix(l);
                    (stripped.trim().to_owned(), line_tokens(stripped))
                })
                .filter(|(_, t)| !t.is_empty())
                .collect();
            if !lines.is_empty() {
                blocks.push(lines);
            }
        }
    }
    // Also extract contiguous `>`-prefixed plain-text quote blocks and
    // explicit original-message separator blocks.
    let plain = body_plain_text(msg);
    let mut current_gt: Vec<(String, Vec<String>)> = Vec::new();
    let mut after_sep = false;
    let mut sep_block: Vec<(String, Vec<String>)> = Vec::new();
    for raw_line in plain.lines() {
        let (is_gt, stripped) = strip_quote_prefix(raw_line);
        if is_gt {
            let toks = line_tokens(stripped);
            if !toks.is_empty() {
                current_gt.push((stripped.trim().to_owned(), toks));
            }
        } else if !current_gt.is_empty() {
            blocks.push(std::mem::take(&mut current_gt));
        }
        let trimmed = raw_line.trim();
        let lower = trimmed.to_ascii_lowercase();
        if !after_sep
            && (lower.contains("-----original message-----")
                || lower.contains("--- original message ---")
                || (lower.starts_with("on ") && lower.ends_with("wrote:")))
        {
            after_sep = true;
            continue;
        }
        if after_sep {
            let toks = line_tokens(stripped);
            if !toks.is_empty() {
                sep_block.push((stripped.trim().to_owned(), toks));
            }
        }
    }
    if !current_gt.is_empty() {
        blocks.push(current_gt);
    }
    if !sep_block.is_empty() {
        blocks.push(sep_block);
    }
    blocks
}

/// Whether `later` quotes `earlier` whole inside an identifiable quotation
/// block, matching complete lines/blocks with proper word boundaries (never
/// raw substring matching inside another word or unquoted sentence).
fn quotes_whole(earlier: &Value, later: &Value) -> bool {
    let cand_lines = message_lines(earlier);
    if cand_lines.is_empty() {
        return false;
    }
    let cand_flat: Vec<&str> = cand_lines
        .iter()
        .flat_map(|l| l.iter().map(String::as_str))
        .collect();
    if cand_flat.is_empty() {
        return false;
    }
    for block in quoted_blocks(later) {
        // 1. Exact contiguous line-sequence match inside the quoted block.
        if block.len() >= cand_lines.len() {
            for start in 0..=(block.len() - cand_lines.len()) {
                if block[start..start + cand_lines.len()]
                    .iter()
                    .map(|(_, toks)| toks)
                    .eq(cand_lines.iter())
                {
                    return true;
                }
            }
        }
        // 2. Wrapped-line match: after skipping leading quote attribution
        // headers, the entire remaining quoted body (or a suffix starting at
        // a line boundary) equals the candidate's full token sequence.
        let mut first_body = 0usize;
        while first_body < block.len() && is_quote_header_line(&block[first_body].0) {
            first_body += 1;
        }
        if first_body < block.len() {
            let body_tokens: Vec<&str> = block[first_body..]
                .iter()
                .flat_map(|(_, toks)| toks.iter().map(String::as_str))
                .collect();
            if body_tokens == cand_flat {
                return true;
            }
        }
    }
    false
}

/// Whether `msg` is flagged in any provider representation: top-level IMAP
/// `flagged` boolean, Microsoft Graph `flag.flagStatus`, IMAP `flags` list,
/// or Proton/Gmail `labels`.
fn is_flagged_for_cleanup(msg: &Value) -> bool {
    msg["flagged"] == true
        || msg["flag"]["flagStatus"] == "flagged"
        || msg["flags"].as_array().is_some_and(|fs| {
            fs.iter().any(|f| {
                f.as_str().is_some_and(|s| {
                    s.eq_ignore_ascii_case("\\Flagged") || s.eq_ignore_ascii_case("flagged")
                })
            })
        })
        || msg["labels"].as_array().is_some_and(|ls| {
            ls.iter().any(|l| {
                l.as_str().is_some_and(|s| {
                    s.eq_ignore_ascii_case("\\Flagged")
                        || s.eq_ignore_ascii_case("starred")
                        || s == "10"
                })
            })
        })
}

/// Whether `msg` has an incomplete, partial, or undownloaded body.
fn is_incomplete_body(msg: &Value) -> bool {
    (msg["protonBody"] == true && !msg["body"].is_object())
        || msg["bodyPending"] == true
        || msg["bodyTruncated"] == true
        || msg["bodyIncomplete"] == true
        || msg["body"]["truncated"] == true
        || msg["moreText"] == true
        || msg["incomplete"] == true
        || !msg["body"].is_object()
        || val(msg, "/body/content").trim().is_empty()
}

/// Whether `msg` can act as a surviving superseding reply that quotes another message.
fn valid_superseder(msg: &Value) -> bool {
    !msg["pendingPurge"].is_string()
        && !msg["wakeAt"].is_number()
        && msg["isDraft"] != true
        && !is_incomplete_body(msg)
}

/// What Clean up never moves: unread, flagged (any representation), pinned,
/// categorized, draft, incomplete/partial body, mail with attachments (a
/// reply quotes no files), and mail Bareed is still working on.
fn kept_by_cleanup(msg: &Value) -> bool {
    msg["isRead"] != true
        || msg["hasAttachments"] == true
        || msg["attachments"].as_array().is_some_and(|a| !a.is_empty())
        || msg["pinned"] == true
        || is_flagged_for_cleanup(msg)
        || msg["categories"].as_array().is_some_and(|c| !c.is_empty())
        || msg["pendingPurge"].is_string()
        || msg["wakeAt"].is_number()
        || msg["isDraft"] == true
        || is_incomplete_body(msg)
}

/// Validates both source and destination Trash folders for Clean up: both must
/// be real physical folders (excluding Proton Bridge labels and views), and
/// Trash itself is never cleaned up.
fn cleanup_folders(config: &Value, folder: &str) -> Result<String> {
    let meta = config["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["id"] == folder);
    if !physical_id(config, folder) {
        if meta.is_some_and(|f| f["role"] == "label") {
            return Err(crate::i18n::tr("This is a label, not a folder of its own.").into());
        }
        return Err(crate::i18n::tr("This is a view, not a folder of its own.").into());
    }
    let trash = config["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|f| f["role"] == "trash" && physical_folder(&val(f, "/role"), f["virtual"] == true))
        .map(|f| val(f, "/id"))
        .filter(|id| physical_id(config, id))
        .ok_or(crate::i18n::tr("This mailbox has no Deleted Items folder."))?;
    if trash == folder {
        return Err(crate::i18n::tr("Deleted Items is not cleaned up.").into());
    }
    Ok(trash)
}

/// Remaps folder IDs inside a queued provider action (including compound
/// quick-step actions) when a folder is renamed or moved.
fn remap_queued_action(action: &mut Value, map: &std::collections::HashMap<String, String>) -> bool {
    let mut changed = false;
    let mut swap = |v: &mut Value| {
        if let Some(new) = v.as_str().and_then(|old| map.get(old)) {
            *v = json!(new);
            changed = true;
        }
    };
    if matches!(action["type"].as_str(), Some("move" | "snooze")) {
        if let Some(v) = action.get_mut("value") {
            swap(v);
        }
    }
    for field in ["source", "inbox", "originalFolder"] {
        if let Some(v) = action.get_mut(field) {
            swap(v);
        }
    }
    if let Some(parts) = action.get_mut("actions").and_then(Value::as_array_mut) {
        for part in parts {
            changed |= remap_queued_action(part, map);
        }
    }
    changed
}

const RELOCATE_BATCH: usize = 256;

impl Store {
    /// Outlook's Clean up folder: the messages of `folder` whose whole text
    /// a later message of the same conversation there quotes, newest first.
    /// A message with no text cached, incomplete body, attachments, or flags
    /// is kept. Both source and destination Trash must be physical folders.
    pub fn redundant_messages(&self, account: &str, folder: &str) -> Result<Vec<Value>> {
        let config = self.config(account)?;
        let _trash = cleanup_folders(&config, folder)?;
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
            list.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
            for (i, (at, id, msg)) in list.iter().enumerate() {
                if kept_by_cleanup(msg) {
                    continue;
                }
                if list[i + 1..]
                    .iter()
                    .any(|(_, _, later)| valid_superseder(later) && quotes_whole(msg, later))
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
    /// never deleting them, as one change Undo puts back. Revalidates BOTH
    /// every candidate and its surviving superseding/quoting message inside
    /// the write transaction under record locks before moving.
    pub fn clean_up(&self, account: &str, folder: &str, ids: &[String]) -> Result<usize> {
        let config = self.config(account)?;
        let trash = cleanup_folders(&config, folder)?;
        // Gather candidate + conversation peers to lock together inside the
        // write transaction.
        let picked_set: std::collections::HashSet<&str> = ids.iter().map(String::as_str).collect();
        if picked_set.is_empty() {
            return Ok(0);
        }
        let mut to_lock: Vec<String> = Vec::new();
        {
            let tx = self.tx();
            let mut by_conv: std::collections::BTreeMap<String, Vec<(String, String, Value)>> =
                Default::default();
            for id in self.folder_message_ids(account, folder)? {
                let Some(msg) = self.record_if_present(account, "Mail", &id)? else {
                    continue;
                };
                if msg["folder"] != folder {
                    continue;
                }
                let tag = self.group(&tx, account, &id, &msg)?;
                by_conv
                    .entry(tag)
                    .or_default()
                    .push((val(&msg, "/receivedDateTime"), id, msg));
            }
            for list in by_conv.values_mut().filter(|l| l.len() > 1) {
                list.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let mut conv_has_picked = false;
                for (i, (_, id, msg)) in list.iter().enumerate() {
                    if !picked_set.contains(id.as_str()) || kept_by_cleanup(msg) {
                        continue;
                    }
                    if list[i + 1..]
                        .iter()
                        .any(|(_, _, later)| valid_superseder(later) && quotes_whole(msg, later))
                    {
                        conv_has_picked = true;
                        break;
                    }
                }
                if conv_has_picked {
                    for (_, id, _) in list.iter() {
                        to_lock.push(id.clone());
                    }
                }
            }
        }
        if to_lock.is_empty() {
            return Ok(0);
        }
        #[cfg(test)]
        if let Some(hook) = self.cleanup_hook.lock().unwrap().take() {
            hook();
        }
        Self::sort_mail_ids_by_key(account, &mut to_lock);
        to_lock.dedup();
        let order = undo_order();
        let action = json!({"type":"move","value":trash});
        let history = self.history(account);
        let mut stack = history.lock().unwrap_or_else(|e| e.into_inner());
        let edits = self.retrying(|| {
            let tx = self.tx();
            // Lock every candidate and every potential superseding message up
            // front in encoded record_key order to prevent AB-BA deadlocks and
            // revalidate both sides atomically inside the write transaction.
            let mut locked: std::collections::HashMap<String, Value> = Default::default();
            let mut by_conv: std::collections::BTreeMap<String, Vec<(String, String)>> =
                Default::default();
            for id in &to_lock {
                let Some(bytes) = tx.get_for_update(Self::record_key(account, "Mail", id), true)?
                else {
                    continue;
                };
                let msg = self.unpack(&bytes)?;
                if msg["folder"] != folder {
                    continue;
                }
                let tag = self.group(&tx, account, id, &msg)?;
                let at = val(&msg, "/receivedDateTime");
                by_conv.entry(tag).or_default().push((at, id.clone()));
                locked.insert(id.clone(), msg);
            }
            // Decide which picked candidates can safely move, ensuring every
            // moved message retains at least one SURVIVING (unmoved) later
            // superseding message in the same conversation and folder that
            // still quotes it whole right now.
            let mut eligible: Vec<String> = Vec::new();
            for list in by_conv.values_mut().filter(|l| l.len() > 1) {
                list.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));
                let mut moving: std::collections::HashSet<&str> = Default::default();
                // Evaluate from newest to oldest so we know which later
                // messages actually survive in the folder.
                for i in (0..list.len()).rev() {
                    let id = list[i].1.as_str();
                    if !picked_set.contains(id) {
                        continue;
                    }
                    let Some(cand) = locked.get(id) else {
                        continue;
                    };
                    if kept_by_cleanup(cand) {
                        continue;
                    }
                    let has_surviving_quoter = list[i + 1..].iter().any(|(_, later_id)| {
                        !moving.contains(later_id.as_str())
                            && locked
                                .get(later_id)
                                .is_some_and(|later| valid_superseder(later) && quotes_whole(cand, later))
                    });
                    if has_surviving_quoter {
                        moving.insert(id);
                        eligible.push(id.to_owned());
                    }
                }
            }
            Self::sort_mail_ids_by_key(account, &mut eligible);
            let mut edits = vec![];
            let mut ctx = WriteBatchCtx::default();
            for id in &eligible {
                let Some(old) = locked.get(id) else { continue };
                let mut msg = old.clone();
                self.apply_with(&tx, account, id, &mut msg, &action, &mut ctx)?;
                if let Some(edit) = UndoEdit::capture(id, &action, old, &msg) {
                    self.write_mail_with(&tx, account, id, Some(old), &msg, &mut ctx)?;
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
                previous_rule: None,
                server: None,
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

    /// Pre-checks every message in `moves` (`old -> new`) for IMAP destination
    /// `remote` key collisions so we never partially relocate or commit a
    /// changed folder with a stale remote identity.
    fn check_relocation_collisions(
        &self,
        account: &str,
        moves: &[(String, String)],
    ) -> Result<()> {
        for (old, new) in moves {
            if old == new {
                continue;
            }
            for id in self.folder_message_ids(account, old)? {
                let Some(before) = self.record_if_present(account, "Mail", &id)? else {
                    continue;
                };
                if before["folder"] != old.as_str() {
                    continue;
                }
                let remote = val(&before, "/remote");
                let parts: Option<(u64, u64)> = serde_json::from_str::<Value>(&remote)
                    .ok()
                    .and_then(|v| match v.as_array().map(Vec::as_slice) {
                        Some([f, v, u]) if f == old.as_str() => Some((v.as_u64()?, u.as_u64()?)),
                        _ => None,
                    });
                if let Some((validity, uid)) = parts {
                    let fresh = crate::provider::imap::remote_key(new, validity, uid);
                    if let Some(owner) = self.db.get(key(&["remote", account, &fresh]))? {
                        if owner.as_slice() != id.as_bytes() {
                            return Err(crate::i18n::tr(
                                "Another message already uses the destination folder's server identity.",
                            )
                            .into());
                        }
                    }
                }
            }
        }
        Ok(())
    }

    /// Relocates a batch of messages from `old` to `new` inside a single
    /// transaction, rejecting destination remote-key collisions before commit.
    fn relocate_message_batch(
        &self,
        account: &str,
        old: &str,
        new: &str,
        batch: &[String],
    ) -> Result<usize> {
        let mut sorted = batch.to_vec();
        Self::sort_mail_ids_by_key(account, &mut sorted);
        sorted.dedup();
        self.retrying(|| {
            let tx = self.tx();
            let mut moved = 0usize;
            let mut ctx = WriteBatchCtx::default();
            for id in &sorted {
                let mk = Self::record_key(account, "Mail", id);
                let Some(raw) = tx.get_for_update(&mk, true)? else {
                    continue;
                };
                let before = self.unpack(&raw)?;
                if before["folder"] != old {
                    continue;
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
                    let new_rk = key(&["remote", account, &fresh]);
                    if let Some(existing) = tx.get_for_update(&new_rk, true)? {
                        if existing.as_slice() != id.as_bytes() {
                            return Err(terminal_err(crate::i18n::tr(
                                "Another message already uses the destination folder's server identity.",
                            )));
                        }
                    }
                    let old_rk = key(&["remote", account, &remote]);
                    if tx.get_for_update(&old_rk, true)?.as_deref() == Some(id.as_bytes()) {
                        tx.delete(old_rk)?;
                    }
                    tx.put(new_rk, id.as_bytes())?;
                    msg["remote"] = json!(fresh);
                }
                self.write_mail_with(&tx, account, id, Some(&before), &msg, &mut ctx)?;
                moved += 1;
            }
            self.flush_batch_ctx(&tx, &mut ctx)?;
            if moved > 0 {
                self.commit(tx)?;
            }
            Ok(moved)
        })
    }

    /// Migrates `cursor`, `sync-scan` (bumping generation to invalidate any
    /// stale in-flight sync), `folder-coverage`, and `pending`/`recheck` queue
    /// entries for every `(old, new)` inside the given write transaction.
    fn migrate_folder_state_in_tx(
        &self,
        tx: &Tx,
        account: &str,
        moves: &[(String, String)],
    ) -> Result<()> {
        let mut move_map: std::collections::HashMap<String, String> = Default::default();
        for (old, new) in moves {
            if old == new {
                continue;
            }
            move_map.insert(old.clone(), new.clone());
            // 1. Cursor
            let old_ck = key(&["cursor", account, old]);
            let new_ck = key(&["cursor", account, new]);
            if let Some(raw) = tx.get_for_update(&old_ck, true)? {
                let mut cursor = self.unpack(&raw)?;
                cursor["folder"] = json!(new);
                tx.put(new_ck, self.pack(&cursor))?;
                tx.delete(old_ck)?;
            }
            // 2. sync-scan checkpoint + generation bump so stale in-flight
            //    scans cannot overwrite either old or new folder state.
            let old_sk = key(&["sync-scan", account, old]);
            let new_sk = key(&["sync-scan", account, new]);
            let old_item = tx
                .get_for_update(&old_sk, true)?
                .map(|b| self.unpack(&b))
                .transpose()?;
            let new_item = tx
                .get_for_update(&new_sk, true)?
                .map(|b| self.unpack(&b))
                .transpose()?;
            let old_gen = old_item
                .as_ref()
                .and_then(|v| v["gen"].as_u64())
                .unwrap_or(0);
            let new_gen = new_item
                .as_ref()
                .and_then(|v| v["gen"].as_u64())
                .unwrap_or(0);
            if old_item.is_some() {
                tx.put(
                    &old_sk,
                    self.pack(&json!({"folder": old, "value": Value::Null, "gen": old_gen.saturating_add(1)})),
                )?;
            }
            if let Some(val_scan) = old_item.as_ref().and_then(|v| {
                if v["value"].is_null() {
                    None
                } else {
                    Some(v["value"].clone())
                }
            }) {
                tx.put(
                    &new_sk,
                    self.pack(&json!({
                        "folder": new,
                        "value": val_scan,
                        "gen": old_gen.max(new_gen).saturating_add(1),
                    })),
                )?;
            } else if new_item.is_some() {
                tx.put(
                    &new_sk,
                    self.pack(&json!({
                        "folder": new,
                        "value": Value::Null,
                        "gen": new_gen.saturating_add(1),
                    })),
                )?;
            }
            // 3. folder-coverage
            let old_cov = key(&["folder-coverage", account, old]);
            let new_cov = key(&["folder-coverage", account, new]);
            if let Some(raw) = tx.get_for_update(&old_cov, true)? {
                tx.put(new_cov, raw)?;
                tx.delete(old_cov)?;
            }
        }
        if move_map.is_empty() {
            return Ok(());
        }
        // 4. Queued provider operations (`pending/<account>/*`)
        let pending_keys: Vec<Vec<u8>> = self
            .rows(key(&["pending", account]))
            .map(|r| Ok(r?.0.to_vec()))
            .collect::<Result<_>>()?;
        for pk in pending_keys {
            let Some(raw) = tx.get_for_update(&pk, true)? else {
                continue;
            };
            let mut job = self.unpack(&raw)?;
            if remap_queued_action(&mut job["action"], &move_map) {
                tx.put(pk, self.pack(&job))?;
            }
        }
        // 5. Recheck destination hints (`recheck/<account>/*`)
        let recheck_keys: Vec<Vec<u8>> = self
            .rows(key(&["recheck", account]))
            .map(|r| Ok(r?.0.to_vec()))
            .collect::<Result<_>>()?;
        for rk in recheck_keys {
            let Some(raw) = tx.get_for_update(&rk, true)? else {
                continue;
            };
            let mut note = self.unpack(&raw)?;
            let mut changed = false;
            for field in ["dest", "folder"] {
                if let Some(new) = note[field].as_str().and_then(|old| move_map.get(old)) {
                    note[field] = json!(new);
                    changed = true;
                }
            }
            if changed {
                tx.put(rk, self.pack(&note))?;
            }
        }
        Ok(())
    }

    /// Journaled, crash-resumable folder relocation: updates cached messages,
    /// `config["folders"]`, favorites, folder sort, `cursor`, `sync-scan`,
    /// `folder-coverage`, and queued operations together without splitting
    /// state across crashes or committing destination remote-key collisions.
    pub fn relocate_folders(
        &self,
        account: &str,
        rows: &Value,
        pins: Option<Vec<String>>,
        sorted: Option<Vec<String>>,
        moves: &std::collections::HashMap<String, String>,
        renamed_only: &std::collections::HashMap<String, String>,
        gone: &[String],
    ) -> Result<()> {
        let mut move_list: Vec<(String, String)> = moves
            .iter()
            .filter(|(old, new)| old != new)
            .map(|(old, new)| (old.clone(), new.clone()))
            .collect();
        move_list.sort();
        self.check_relocation_collisions(account, &move_list)?;
        let map_ids = |ids: Vec<String>| -> Vec<String> {
            ids.into_iter()
                .map(|id| renamed_only.get(&id).cloned().unwrap_or(id))
                .collect()
        };
        let journal = json!({
            "rows": rows,
            "pins": pins.map(&map_ids),
            "sorted": sorted.map(&map_ids),
            "moves": move_list,
            "gone": gone,
        });
        self.retrying(|| {
            let tx = self.tx();
            tx.put(key(&["folder-relocate", account]), self.pack(&journal))?;
            self.commit(tx)
        })?;
        self.resume_folder_relocation(account)?;
        Ok(())
    }

    /// Finishes any in-progress folder relocation recorded in
    /// `folder-relocate/<account>` (called both right after journaling and on
    /// startup in `Store::open` / before sync for crash recovery).
    pub fn resume_folder_relocation(&self, account: &str) -> Result<bool> {
        let jk = key(&["folder-relocate", account]);
        let Some(raw) = self.db.get(&jk)? else {
            return Ok(false);
        };
        let journal = self.unpack(&raw)?;
        let moves: Vec<(String, String)> = journal["moves"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|pair| {
                let arr = pair.as_array()?;
                Some((arr.first()?.as_str()?.to_owned(), arr.get(1)?.as_str()?.to_owned()))
            })
            .collect();
        let gone: Vec<String> = journal["gone"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect();
        // Phase 1: relocate remaining messages in deterministic batches.
        for (old, new) in &moves {
            if old == new {
                continue;
            }
            loop {
                let ids = self.folder_message_ids(account, old)?;
                if ids.is_empty() {
                    break;
                }
                let batch_len = ids.len().min(RELOCATE_BATCH);
                let moved = self.relocate_message_batch(account, old, new, &ids[..batch_len])?;
                if moved == 0 {
                    break;
                }
            }
        }
        // Phase 2: commit config, favorites, folder-sort, cursors, sync-scan,
        // folder-coverage, queued ops, and clear the journal in ONE atomic TX.
        let rows = journal["rows"].clone();
        let pins: Option<Vec<String>> = journal["pins"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect());
        let sorted: Option<Vec<String>> = journal["sorted"]
            .as_array()
            .map(|a| a.iter().filter_map(|v| v.as_str().map(str::to_owned)).collect());
        let resolved_junk = self.retrying(|| {
            let tx = self.tx();
            let ak = key(&["account", account]);
            let Some(acc_raw) = tx.get_for_update(&ak, true)? else {
                tx.delete(&jk)?;
                self.commit(tx)?;
                return Ok(None);
            };
            let original = self.unpack(&acc_raw)?;
            let mut config = original.clone();
            let mut resolved_junk = None;
            let mut folders_changed = false;
            if rows.is_array() {
                let provider = val(&config, "/provider");
                let prior_folders = config["folders"].clone();
                let now = Utc::now().timestamp();
                if !config["knownFolders"].is_object() {
                    config["knownFolders"] = remember_folders(&Value::Null, &prior_folders, now);
                }
                let mut next = rows.clone();
                crate::junk::ensure_folder(&provider, &mut next);
                if config["folders"] != next {
                    let ids: BTreeSet<_> = next
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|r| r["id"].as_str())
                        .collect();
                    let moved_from: std::collections::HashSet<&str> =
                        moves.iter().map(|(o, _)| o.as_str()).collect();
                    for f in config["folders"].as_array().into_iter().flatten() {
                        if let Some(fid) = f["id"].as_str() {
                            if !ids.contains(fid) && !moved_from.contains(fid) {
                                tx.delete(key(&["folder-coverage", account, fid]))?;
                            }
                        }
                    }
                    config["folders"] = next;
                    config["foldersDiscovered"] = json!(false);
                    folders_changed = true;
                }
                let has_inbox = provider == "outlook"
                    || rows.as_array().into_iter().flatten().any(|f| {
                        f["synthetic"] != true
                            && f["role"] != "label"
                            && (f["role"] == "inbox" || val(f, "/id").eq_ignore_ascii_case("INBOX"))
                    });
                if has_inbox {
                    config["knownFolders"] =
                        remember_folders(&config["knownFolders"], &config["folders"], now);
                }
                if provider == "outlook" {
                    resolved_junk = config["folders"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .find(|f| f["role"] == crate::junk::ROLE)
                        .map(|f| val(f, "/id"))
                        .filter(|id| !id.is_empty() && !id.eq_ignore_ascii_case("junkemail"));
                }
            }
            if config != original {
                if folders_changed {
                    let layout_key = key(&["folder-layout", account]);
                    if let Some(lraw) = tx.get_for_update(&layout_key, true)? {
                        let mut layout: FolderLayout = self.folder_decode(&lraw)?;
                        layout.revision += 1;
                        tx.put(layout_key, self.pack(&json!(layout)))?;
                    }
                }
                tx.put(&ak, self.pack(&config))?;
            }
            let live_ids: BTreeSet<String> = config["folders"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|r| r["id"].as_str().map(str::to_owned))
                .collect();
            if let Some(ref p) = pins {
                let kept: Vec<String> = p
                    .iter()
                    .filter(|fid| fid.starts_with('@') || live_ids.is_empty() || live_ids.contains(*fid))
                    .cloned()
                    .collect();
                tx.put(key(&["favorite-folders", account]), self.pack(&json!(kept)))?;
            } else if !live_ids.is_empty() {
                let fav_key = key(&["favorite-folders", account]);
                if let Some(fraw) = tx.get_for_update(&fav_key, true)? {
                    if let Some(arr) = self.unpack(&fraw)?.as_array() {
                        let kept: Vec<Value> = arr
                            .iter()
                            .filter(|v| {
                                v.as_str()
                                    .is_some_and(|fid| fid.starts_with('@') || live_ids.contains(fid))
                            })
                            .cloned()
                            .collect();
                        if kept.len() != arr.len() {
                            tx.put(fav_key, self.pack(&Value::Array(kept)))?;
                        }
                    }
                }
            }
            if let Some(ref s) = sorted {
                tx.put(key(&["folder-sort", account]), self.pack(&json!(s)))?;
            }
            self.migrate_folder_state_in_tx(&tx, account, &moves)?;
            tx.delete(&jk)?;
            self.commit(tx)?;
            Ok(resolved_junk)
        })?;
        if let Some(real_junk) = resolved_junk {
            self.migrate_junkemail_alias(account, &real_junk)?;
        }
        let moved_from: std::collections::HashSet<&str> =
            moves.iter().map(|(o, _)| o.as_str()).collect();
        for g in &gone {
            if !moved_from.contains(g.as_str()) {
                self.prune(account, g, &Default::default())?;
            }
        }
        Ok(true)
    }

    /// Moves the mail cached in folder `old` to `new`, the same folder
    /// under its new name, so a renamed or moved IMAP folder is not
    /// downloaded again: each message keeps its record and its UID, and
    /// the folder's sync state (`cursor`, `sync-scan`, `folder-coverage`)
    /// and queued operations go along. Rejects destination remote-key
    /// collisions instead of committing a split folder/remote identity.
    pub fn move_folder_cache(&self, account: &str, old: &str, new: &str) -> Result<usize> {
        if old == new {
            return Ok(0);
        }
        let pair = vec![(old.to_owned(), new.to_owned())];
        self.check_relocation_collisions(account, &pair)?;
        let mut moved = 0;
        loop {
            let ids = self.folder_message_ids(account, old)?;
            if ids.is_empty() {
                break;
            }
            let batch_len = ids.len().min(RELOCATE_BATCH);
            let n = self.relocate_message_batch(account, old, new, &ids[..batch_len])?;
            if n == 0 {
                break;
            }
            moved += n;
        }
        self.retrying(|| {
            let tx = self.tx();
            self.migrate_folder_state_in_tx(&tx, account, &pair)?;
            self.commit(tx)
        })?;
        Ok(moved)
    }

    /// Seeds an unfinished relocation journal directly, for crash-recovery tests.
    #[cfg(test)]
    pub fn write_relocation_journal(&self, account: &str, journal: &Value) -> Result<()> {
        self.db
            .put(key(&["folder-relocate", account]), self.pack(journal))?;
        Ok(())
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
            previous_rule: None,
            server: None,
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
        let mut rule = json!({"folder":"Projects","sweep":{"folder":"Projects","destination":"Projects","sender":"a@x.test","scope":"All messages"},
            "conditions":[{"field":"subject","op":"contains","value":"Projects"},
            {"field":"folder","value":"Projects"}],"actions":[{"type":"move","value":"Projects"},{"type":"forward","value":"Projects"}]});
        assert!(remap_rule(&mut rule, &map));
        assert_eq!(rule["folder"], "Work/Projects");
        assert_eq!(rule["sweep"]["folder"], "Work/Projects");
        assert_eq!(rule["sweep"]["destination"], "Work/Projects");
        assert_eq!(rule["conditions"][0]["value"], "Projects");
        assert_eq!(rule["conditions"][1]["value"], "Work/Projects");
        assert_eq!(rule["actions"][0]["value"], "Work/Projects");
        assert_eq!(rule["actions"][1]["value"], "Projects");
        assert!(!remap_rule(&mut rule, &map));
    }

    #[test]
    fn automatic_sweep_rule_follows_renamed_source_and_destination() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        s.save_config(
            "a",
            &json!({"id":"a","provider":"sample","folders":[
                {"id":"Inbox","name":"Inbox","role":"inbox"},
                {"id":"Promo","name":"Promo","role":""},
                {"id":"OldDest","name":"OldDest","role":""}
            ]}),
        )
        .unwrap();
        s.ingest(
            "a",
            "m1",
            json!({"folder":"Promo","subject":"Deal","isRead":true,
                "receivedDateTime":"2026-12-01T09:00:00Z",
                "from":{"emailAddress":{"name":"Shop","address":"shop@x.test"}}}),
            &[],
        )
        .unwrap();
        // Create an automatic Sweep rule from Promo -> OldDest.
        let moved = s
            .sweep(
                "a",
                &json!({"folder":"Promo","destination":"OldDest","sender":"shop@x.test","scope":"All messages","always":true}),
                false,
                1_800_000_000_000_000,
            )
            .unwrap();
        assert_eq!(moved, 1);
        // Rename both Promo -> Deals and OldDest -> NewDest.
        s.save_config(
            "a",
            &json!({"id":"a","provider":"sample","folders":[
                {"id":"Inbox","name":"Inbox","role":"inbox"},
                {"id":"Deals","name":"Deals","role":""},
                {"id":"NewDest","name":"NewDest","role":""}
            ]}),
        )
        .unwrap();
        let map: std::collections::HashMap<String, String> = [
            ("Promo".to_owned(), "Deals".to_owned()),
            ("OldDest".to_owned(), "NewDest".to_owned()),
        ]
        .into_iter()
        .collect();
        assert_eq!(s.rename_rule_folders("a", &map).unwrap(), 1);
        let rules = s.rules("a").unwrap();
        assert_eq!(rules[0]["sweep"]["folder"], "Deals");
        assert_eq!(rules[0]["sweep"]["destination"], "NewDest");
        // Ingest a new message in renamed Deals and run_sweeps -> moves to renamed NewDest!
        s.ingest(
            "a",
            "m2",
            json!({"folder":"Deals","subject":"Deal 2","isRead":true,
                "receivedDateTime":"2026-12-02T09:00:00Z",
                "from":{"emailAddress":{"name":"Shop","address":"shop@x.test"}}}),
            &[],
        )
        .unwrap();
        s.run_sweeps("a", 1_800_000_000_000_000).unwrap();
        assert_eq!(s.record("a", "Mail", "m2").unwrap()["folder"], "NewDest");
    }

    #[test]
    fn cleanup_requires_complete_quotation_boundaries_and_protects_flags_and_incomplete_mail() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        s.save_config(
            "a",
            &json!({"id":"a","provider":"proton","folders":[
                {"id":"Inbox","name":"Inbox","role":"inbox"},
                {"id":"Trash","name":"Trash","role":"trash"},
                {"id":"Labels/Red","name":"Labels/Red","role":"label","virtual":true}
            ]}),
        )
        .unwrap();
        let put = |id: &str, at: &str, own: &str, parent: &str, mut msg: Value| {
            msg["folder"] = json!("Inbox");
            msg["subject"] = json!("Thread");
            msg["receivedDateTime"] = json!(at);
            msg["internetMessageId"] = json!(own);
            if !parent.is_empty() {
                msg["inReplyTo"] = json!(parent);
            }
            msg["from"] = json!({"emailAddress":{"name":"Ann","address":"ann@x.test"}});
            s.ingest("a", id, msg, &[]).unwrap();
        };
        // 1. "No" vs "Not yet." must NEVER be treated as redundant (substring / no quote).
        put(
            "no1",
            "2026-12-01T09:00:00Z",
            "<no1@x>",
            "",
            json!({"isRead":true,"body":{"contentType":"text","content":"No"}}),
        );
        put(
            "no2",
            "2026-12-01T10:00:00Z",
            "<no2@x>",
            "<no1@x>",
            json!({"isRead":true,"body":{"contentType":"text","content":"Not yet.\n> Not yet."}}),
        );
        // 2. Top-level IMAP `flagged: true` must be protected even when quoted whole.
        put(
            "fl1",
            "2026-12-02T09:00:00Z",
            "<fl1@x>",
            "",
            json!({"isRead":true,"flagged":true,"body":{"contentType":"text","content":"Flagged secret note"}}),
        );
        put(
            "fl2",
            "2026-12-02T10:00:00Z",
            "<fl2@x>",
            "<fl1@x>",
            json!({"isRead":true,"body":{"contentType":"text","content":"Thanks!\n> Flagged secret note"}}),
        );
        // 3. Attachments and partial/incomplete bodies must be protected.
        put(
            "att1",
            "2026-12-03T09:00:00Z",
            "<att1@x>",
            "",
            json!({"isRead":true,"attachments":[{"name":"doc.pdf"}],"body":{"contentType":"text","content":"See attached file"}}),
        );
        put(
            "att2",
            "2026-12-03T10:00:00Z",
            "<att2@x>",
            "<att1@x>",
            json!({"isRead":true,"body":{"contentType":"text","content":"Got it\n> See attached file"}}),
        );
        put(
            "inc1",
            "2026-12-04T09:00:00Z",
            "<inc1@x>",
            "",
            json!({"isRead":true,"bodyTruncated":true,"body":{"contentType":"text","content":"Partial body text"}}),
        );
        put(
            "inc2",
            "2026-12-04T10:00:00Z",
            "<inc2@x>",
            "<inc1@x>",
            json!({"isRead":true,"body":{"contentType":"text","content":"Reply\n> Partial body text"}}),
        );
        // 4. Proton Bridge label is rejected in backend preview AND execution (P2 #8).
        assert!(s.redundant_messages("a", "Labels/Red").is_err());
        assert!(s.clean_up("a", "Labels/Red", &["no1".into()]).is_err());

        let found = s.redundant_messages("a", "Inbox").unwrap();
        assert!(found.is_empty(), "none of these should be redundant: {found:?}");
    }

    #[test]
    fn cleanup_revalidates_superseding_message_inside_write_transaction() {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        s.save_config(
            "a",
            &json!({"id":"a","provider":"sample","folders":[
                {"id":"Inbox","name":"Inbox","role":"inbox"},
                {"id":"Trash","name":"Trash","role":"trash"}
            ]}),
        )
        .unwrap();
        let m1 = json!({
            "folder":"Inbox","subject":"Plan","isRead":true,
            "receivedDateTime":"2026-12-01T09:00:00Z","internetMessageId":"<1@x>",
            "from":{"emailAddress":{"name":"Ann","address":"ann@x.test"}},
            "body":{"contentType":"text","content":"Meet at five?"}
        });
        let m2 = json!({
            "folder":"Inbox","subject":"Plan","isRead":true,
            "receivedDateTime":"2026-12-01T10:00:00Z","internetMessageId":"<2@x>","inReplyTo":"<1@x>",
            "from":{"emailAddress":{"name":"Bob","address":"bob@x.test"}},
            "body":{"contentType":"text","content":"Sure!\n> Meet at five?"}
        });
        s.ingest("a", "m1", m1, &[]).unwrap();
        s.ingest("a", "m2", m2, &[]).unwrap();
        assert_eq!(s.redundant_messages("a", "Inbox").unwrap().len(), 1);
        // Simulate concurrent modification right before the write transaction locks:
        // superseding message `m2` moves out of Inbox!
        let s_clone_root = dir.path().to_path_buf();
        let _ = s_clone_root;
        // Use the hook to move m2 to Trash before clean_up commits.
        // We cannot capture `&s` in `'static`, so run the mutation via a raw helper or
        // test both candidate flagging and superseder removal via direct closure on Arc<Store>.
        let s = std::sync::Arc::new(s);
        let s2 = s.clone();
        *s.cleanup_hook.lock().unwrap() = Some(Box::new(move || {
            s2.mail_action("a", "m2", json!({"type":"move","value":"Trash"})).unwrap();
        }));
        let moved = s.clean_up("a", "Inbox", &["m1".into()]).unwrap();
        assert_eq!(moved, 0, "m1 must not move once its superseding reply left Inbox");
        assert_eq!(s.record("a", "Mail", "m1").unwrap()["folder"], "Inbox");
    }

    #[test]
    fn relocation_rejects_remote_collision_and_migrates_sync_scan_and_queue_and_resumes_after_crash() {
        let dir = tempfile::tempdir().unwrap();
        {
            let s = Store::open(dir.path()).unwrap();
            s.save_config(
                "a",
                &json!({"id":"a","provider":"imap","folders":[
                    {"id":"Inbox","name":"Inbox","role":"inbox"},
                    {"id":"Old","name":"Old","role":""},
                    {"id":"New","name":"New","role":""}
                ]}),
            )
            .unwrap();
            let old_rk = crate::provider::imap::remote_key("Old", 7, 10);
            let new_rk = crate::provider::imap::remote_key("New", 7, 10);
            s.ingest(
                "a",
                "m1",
                json!({"folder":"Old","subject":"One","isRead":true,"remote":old_rk,
                    "receivedDateTime":"2026-12-01T09:00:00Z",
                    "from":{"emailAddress":{"name":"Ann","address":"ann@x.test"}}}),
                &[],
            )
            .unwrap();
            s.bind_remote("a", &old_rk, "m1").unwrap();
            // Seed a DIFFERENT message owning the destination remote key: collision!
            s.ingest(
                "a",
                "other",
                json!({"folder":"New","subject":"Other","isRead":true,"remote":new_rk,
                    "receivedDateTime":"2026-12-01T09:05:00Z",
                    "from":{"emailAddress":{"name":"Bob","address":"bob@x.test"}}}),
                &[],
            )
            .unwrap();
            s.bind_remote("a", &new_rk, "other").unwrap();
            assert!(
                s.move_folder_cache("a", "Old", "New").is_err(),
                "destination remote-key collision must be rejected"
            );
            // m1 must still be in Old with its original remote key intact!
            assert_eq!(s.record("a", "Mail", "m1").unwrap()["folder"], "Old");
            assert_eq!(s.record("a", "Mail", "m1").unwrap()["remote"], old_rk);
            assert_eq!(s.remote_id("a", &old_rk).unwrap().as_deref(), Some("m1"));
            assert_eq!(s.remote_id("a", &new_rk).unwrap().as_deref(), Some("other"));

            // Now test sync-scan + queued op migration + crash-resumable journal!
            s.set_cursor("a", "Old", &json!({"validity":7,"uidNext":11})).unwrap();
            assert!(s.set_scan_if_gen("a", "Old", &json!({"uid":10}), 0).unwrap());
            // Enqueue a move targeting "Old" for `other`.
            s.mail_action("a", "other", json!({"type":"move","value":"Old"})).unwrap();
            // Write an unfinished relocation journal for Old -> Renamed (simulating crash mid-relocation).
            let rows = json!([
                {"id":"Inbox","name":"Inbox","role":"inbox"},
                {"id":"Renamed","name":"Renamed","role":""},
                {"id":"New","name":"New","role":""}
            ]);
            s.write_relocation_journal(
                "a",
                &json!({
                    "rows": rows,
                    "pins": ["Inbox", "Renamed"],
                    "sorted": ["Renamed"],
                    "moves": [["Old", "Renamed"]],
                    "gone": [],
                }),
            )
            .unwrap();
        }
        // Reopen Store: crash recovery must finish the journaled relocation!
        let s = Store::open(dir.path()).unwrap();
        assert_eq!(s.record("a", "Mail", "m1").unwrap()["folder"], "Renamed");
        let expected_rk = crate::provider::imap::remote_key("Renamed", 7, 10);
        assert_eq!(s.record("a", "Mail", "m1").unwrap()["remote"], expected_rk);
        assert_eq!(s.remote_id("a", &expected_rk).unwrap().as_deref(), Some("m1"));
        let (cursors, gens) = s.cursors_with_scan_gens("a").unwrap();
        assert_eq!(cursors["Renamed"]["uidNext"], 11);
        assert_eq!(cursors["Renamed"]["scan"]["uid"], 10);
        assert!(cursors["Old"].is_null());
        // Generation bumped so a stale sync holding gen 0 cannot overwrite Renamed or Old!
        assert!(gens.get("Old").copied().unwrap_or(0) >= 1);
        assert!(gens.get("Renamed").copied().unwrap_or(0) >= 1);
        assert!(!s.set_scan_if_gen("a", "Old", &json!({"uid":99}), 0).unwrap());
        assert!(!s.set_scan_if_gen("a", "Renamed", &json!({"uid":99}), 0).unwrap());
        // Queued move action remapped from "Old" -> "Renamed"!
        let pending = s.pending("a").unwrap();
        assert!(
            pending.iter().any(|(_, j)| j["action"]["type"] == "move" && j["action"]["value"] == "Renamed"),
            "pending queue should be remapped to Renamed: {pending:?}"
        );
    }
}
