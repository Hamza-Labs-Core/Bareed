//! The words inside attachments, for the search.
//!
//! A message with files the viewers can read waits in `filequeue` until a
//! background thread has read them (see `file_search`). Their text is then
//! kept, encrypted, in `filetext`, and joins the message's own index entry.
//! `filemark` tells which files were read, so that new ones are read again,
//! and whether they had any words.
use super::*;
use crate::viewers::Kind;

/// The most text kept from the files of one message, and the most files read.
pub const MESSAGE_TEXT: usize = 1 << 20;
const MESSAGE_FILES: usize = 20;
/// How often the files of a message are tried. Only a try that failed for the
/// file's own sake counts, never one that ended as Bareed was closed.
const TRIES: u8 = 2;
/// How many of the messages that wait are put in order in one go.
const NEXT: usize = 20;
/// Summaries looked at in one go for mail stored by an earlier version.
const OLDER_AT_ONCE: usize = 500;
/// Up to where the mail of an earlier version was gone through; empty at the end.
const OLDER: &str = "file-text-queued";
/// The text of a result's preview line before the word found, and in all.
const BEFORE: usize = 32;
const SHOWN: usize = 160;

/// A message whose files are to be read.
pub struct Waiting {
    pub account: String,
    pub id: String,
    mark: String,
    /// The name and contents of each.
    pub files: Vec<(String, Vec<u8>)>,
    /// The tries that failed before this one.
    failed: u8,
}

impl Waiting {
    /// Whether files that took too long are read once more, later.
    pub fn may_try_again(&self) -> bool {
        self.failed + 1 < TRIES
    }
}

/// Whether a file is here and of a kind that has words.
fn readable(file: &Value) -> bool {
    let Some(kind) = Kind::of_name(&val(file, "/name")).filter(|k| *k != Kind::Picture) else { return false };
    let size = crate::attachments::decoded_size(file["contentBytes"].as_str().unwrap_or(""));
    size > 0 && size <= kind.max_bytes()
}

fn readable_files(msg: &Value) -> impl Iterator<Item = &Value> {
    let files = msg["attachments"].as_array().map(Vec::as_slice).unwrap_or_default();
    files.iter().filter(|f| readable(f)).take(MESSAGE_FILES)
}

/// What `filequeue` keeps of a message: the tries that failed, and when it
/// was received, as the newest mail is read first.
fn queued(failed: u8, received: i64) -> [u8; 9] {
    let mut value = [failed; 9];
    value[1..].copy_from_slice(&received.max(0).to_be_bytes());
    value
}

/// The words a search looks for, without the ones it leaves out.
fn wanted(filter: &crate::search::Filter, out: &mut Vec<String>) {
    out.extend(filter.words.iter().cloned());
    for one in filter.any.iter().flatten() {
        wanted(one, out);
    }
}

/// The part of `text` around the first of `words`, in one line.
fn around(text: &str, words: &[String]) -> Option<String> {
    let at = crate::search::marks::found(text, words).first()?.start;
    let mut start = text[..at].char_indices().rev().take(BEFORE).last().map_or(at, |(i, _)| i);
    if start > 0 {
        // From the start of a word, when there is one before the match.
        start = text[start..at].find(' ').map_or(start, |space| start + space + 1);
    }
    let end = text[start..].char_indices().nth(SHOWN).map_or(text.len(), |(i, _)| start + i);
    let (before, after) = (if start > 0 { "…" } else { "" }, if end < text.len() { "…" } else { "" });
    Some(format!("{before}{}{after}", &text[start..end]))
}

impl Store {
    /// Which files of a message can be read, as one keyed tag; None when
    /// none can. Told by name, size and a part of each: a file is never
    /// changed in its middle alone.
    fn file_mark(&self, msg: &Value) -> Option<String> {
        if msg["pendingPurge"].is_string() {
            return None;
        }
        let mut told = String::new();
        for file in readable_files(msg) {
            let content = file["contentBytes"].as_str().unwrap_or("").as_bytes();
            told.push_str(&format!("{}\0{}\0", val(file, "/name"), content.len()));
            for at in [0, content.len() / 2, content.len().saturating_sub(256)] {
                told.push_str(&String::from_utf8_lossy(&content[at..content.len().min(at + 256)]));
            }
            told.push('\0');
        }
        (!told.is_empty()).then(|| self.keyed_tag(b"file-mark", &told))
    }

    /// The text of a message's files as the index takes it, as the message
    /// is written. Files not read yet are queued, and the text of files it
    /// no longer has is deleted. The message's record is locked by the caller.
    pub(super) fn indexed_file_text(&self, tx: &Tx, account: &str, id: &str, msg: &Value) -> Result<Option<String>> {
        let kept = tx.get(key(&["filemark", account, id]))?;
        let Some(mark) = self.file_mark(msg) else {
            if kept.is_some() {
                self.drop_file_text(tx, account, id)?;
            }
            return Ok(None);
        };
        if let Some((has_text, _)) = kept.as_deref().and_then(<[u8]>::split_first).filter(|(_, m)| *m == mark.as_bytes()) {
            if *has_text == 0 {
                return Ok(None);
            }
            // Text that cannot be read any more is read from the files again.
            if let Some(files) = tx.get(key(&["filetext", account, id]))?.and_then(|b| self.unpack(&b).ok()) {
                return Ok(Some(Self::texts_of(&files).into_iter().map(|(_, text)| text).collect::<Vec<_>>().join("\n")));
            }
        }
        if kept.is_some() {
            self.drop_file_text(tx, account, id)?;
        }
        let queue = key(&["filequeue", account, id]);
        let waits = tx.get(&queue)?.is_some();
        if !self.files_may_be_read(account, msg)? {
            if waits {
                tx.delete(queue)?;
            }
        } else if !waits {
            tx.put(queue, queued(0, received_micros(msg)))?;
        }
        Ok(None)
    }

    /// Whether the files of a message are read for the search at all: nobody
    /// asked for those in Junk, of suspicious mail or from a blocked sender.
    /// They wait again once the message is moved out or marked as not junk,
    /// as that writes it, or the sender is let through again.
    fn files_may_be_read(&self, account: &str, msg: &Value) -> Result<bool> {
        let mut ctx = WriteBatchCtx::default();
        let meta = self.account_meta(&mut ctx, account);
        let (folder, address) = (val(msg, "/folder"), val(msg, "/from/emailAddress/address"));
        if meta.is_junk_folder(&folder) || crate::pictures::record_is_hard_junk(msg, "", meta.receiving_provider) {
            return Ok(false);
        }
        let (suspicious, _, _) = Self::classify_mail_policy(
            account,
            msg,
            false,
            meta.is_own_mail(&folder, &address),
            meta.receiving_provider,
            meta.trusted_auth_host.as_deref(),
            &meta.own_domain,
            meta.own_tenant.as_ref(),
            &meta.own_addresses,
        );
        Ok(!suspicious && !self.is_blocked_sender(account, &address)?)
    }

    /// A sender is no longer blocked: the mailbox is gone through once more
    /// for files that were passed over.
    pub(super) fn queue_files_let_through(&self, account: &str, old: &crate::junk::Senders, new: &crate::junk::Senders) -> Result<()> {
        let freed = old.blocked.iter().any(|b| !new.blocked.contains(b))
            || new.safe.iter().any(|a| !old.safe.contains(a) && old.is_blocked(a));
        if !freed {
            return Ok(());
        }
        let (place, from) = (key(&["settings", OLDER]), key(&["brief", account]));
        self.retrying(|| {
            let tx = self.tx();
            // Nothing noted yet: all of it is still to be gone through.
            if tx.get_for_update(&place, true)?.is_some_and(|at| at.is_empty() || at > from) {
                tx.put(&place, &from)?;
            }
            Ok(tx.commit()?)
        })
    }

    /// A profile without mail has none of an earlier version.
    pub(super) fn note_no_older_files(&self) -> Result<()> {
        let place = key(&["settings", OLDER]);
        if self.db.get(&place)?.is_none() && self.rows(key(&["brief"])).next().is_none() {
            self.db.put(place, b"")?;
        }
        Ok(())
    }

    /// The index entry of a message whose text and files stay as they are:
    /// going through long files again for every flag would be slow. None
    /// when it has no file text, or anything in it changed.
    pub(super) fn reusable_bloom(&self, tx: &Tx, account: &str, id: &str, old: &Value, msg: &Value) -> Result<Option<Vec<u8>>> {
        if old["pendingPurge"].is_string()
            || msg["pendingPurge"].is_string()
            || !old["attachments"].is_array()
            || ["body", "html", "attachments", "toRecipients", "ccRecipients", "bccRecipients"].iter().any(|field| old[*field] != msg[*field])
        {
            return Ok(None);
        }
        let Some(k) = self.body_search_keys(account, id, old).into_iter().next() else { return Ok(None) };
        Ok(tx.get(k)?.filter(|bloom| crate::body_index::covers_files(bloom) && crate::body_index::covers_names(bloom)))
    }

    pub(super) fn drop_file_text(&self, tx: &Tx, account: &str, id: &str) -> Result<()> {
        for ns in ["filemark", "filetext", "filequeue"] {
            tx.delete(key(&[ns, account, id]))?;
        }
        Ok(())
    }

    /// Whether the index entry of a message must say it covers its files.
    pub(super) fn has_file_text(&self, tx: &Tx, account: &str, id: &str) -> Result<bool> {
        Ok(tx.get(key(&["filemark", account, id]))?.is_some_and(|m| m.first() == Some(&1)))
    }

    fn texts_of(stored: &Value) -> Vec<(String, String)> {
        stored["files"].as_array().into_iter().flatten().map(|f| (val(f, "/name"), val(f, "/text"))).collect()
    }

    /// The names and texts of a message's files, read through `get`.
    pub(super) fn file_texts(
        &self,
        get: &dyn Fn(Vec<u8>) -> Result<Option<Vec<u8>>>,
        account: &str,
        id: &str,
    ) -> Result<Vec<(String, String)>> {
        if get(key(&["filemark", account, id]))?.is_none_or(|m| m.first() != Some(&1)) {
            return Ok(vec![]);
        }
        let stored = get(key(&["filetext", account, id]))?.and_then(|b| self.unpack(&b).ok());
        Ok(stored.map(|v| Self::texts_of(&v)).unwrap_or_default())
    }

    /// Shows in a result's preview line the place in a file that a word was
    /// found, when the line and the headers do not have the word themselves.
    pub(super) fn show_file_found(
        &self,
        get: &dyn Fn(Vec<u8>) -> Result<Option<Vec<u8>>>,
        account: &str,
        filter: &crate::search::Filter,
        entry: &mut Entry,
    ) -> Result<()> {
        let mut words = vec![];
        wanted(filter, &mut words);
        let seen = [&entry.title, &entry.sender_name, &entry.address, &entry.preview].map(|t| crate::search::normalize(t));
        words.retain(|w| !seen.iter().any(|t| t.contains(w)));
        if words.is_empty() {
            return Ok(());
        }
        for (name, text) in self.file_texts(get, account, &entry.id)? {
            if let Some(part) = around(&text, &words) {
                entry.preview = crate::i18n::tr2("In {}: {}", &crate::bidi::safe_identity(&name), &part);
                break;
            }
        }
        Ok(())
    }

    /// Whether files of the mailbox wait to be read, or mail of an earlier
    /// version in it was not gone through yet.
    fn files_waiting(&self, account: &str) -> bool {
        let older = match self.db.get(key(&["settings", OLDER])) {
            Ok(Some(at)) => !at.is_empty() && prefix_end(&key(&["brief", account])).is_none_or(|end| at < end),
            _ => true,
        };
        older || self.rows(key(&["filequeue", account])).next().is_some()
    }

    /// Whether a search in the mailbox lacks the text of some files: those
    /// not read yet, or those that cannot be read safely on this computer.
    pub(super) fn files_missing(&self, account: &str) -> (bool, bool) {
        let waiting = self.files_waiting(account);
        let unable = self.files_unable.load(Ordering::Acquire);
        (waiting && !unable, waiting && unable)
    }

    /// Whether files can be read at all: the process that does has to be shut
    /// in first, and not every system lets Bareed do that.
    pub fn set_files_unable(&self, unable: bool) {
        if self.files_unable.swap(unable, Ordering::AcqRel) != unable {
            self.revision.fetch_add(1, Ordering::Release);
        }
    }

    /// Queues mail with files that an earlier version stored, a part at a
    /// time. True once all of it was gone through.
    pub fn queue_older_files(&self) -> Result<bool> {
        let place = key(&["settings", OLDER]);
        let prefix = key(&["brief"]);
        let begin = match self.db.get(&place)? {
            Some(at) if at.is_empty() => return Ok(true),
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
                self.older_queued_to(&place, &begin, &k)?;
                return Ok(false);
            }
            let parts = split_key(&k);
            let [_, account, id] = parts.as_slice() else { continue };
            // A summary that cannot tell is looked into with its message.
            let brief = self.unpack(&bytes).unwrap_or(Value::Null);
            if brief["attach"] == false || brief["suspicious"] == true {
                continue;
            }
            let received = DateTime::parse_from_rfc3339(&val(&brief, "/date")).map_or(0, |d| d.timestamp_micros());
            let (account, id) = (String::from_utf8_lossy(account), String::from_utf8_lossy(id));
            self.retrying(|| {
                let tx = self.tx();
                // Locked, so that a message deleted meanwhile is not queued.
                if tx.get_for_update(Self::record_key(&account, "Mail", &id), true)?.is_some()
                    && tx.get(key(&["filemark", &account, &id]))?.is_none()
                    && tx.get(key(&["filequeue", &account, &id]))?.is_none()
                {
                    tx.put(key(&["filequeue", &account, &id]), queued(0, received))?;
                }
                Ok(tx.commit()?)
            })?;
        }
        // Empty: every mailbox was gone through.
        self.older_queued_to(&place, &begin, b"")
    }

    /// Notes how far `queue_older_files` came, unless a mailbox is to be gone
    /// through again since `begin`. True once it is at the end.
    fn older_queued_to(&self, place: &[u8], begin: &[u8], at: &[u8]) -> Result<bool> {
        self.retrying(|| {
            let tx = self.tx();
            let same = tx.get_for_update(place, true)?.is_none_or(|now| now == begin);
            if same {
                tx.put(place, at)?;
            }
            tx.commit()?;
            Ok(same && at.is_empty())
        })
    }

    /// Some of the messages whose files wait to be read, past those in
    /// `skip`: the newest, as mailbox and ID.
    pub fn newest_waiting_files(&self, skip: &std::collections::HashSet<(String, String)>) -> Result<Vec<(String, String)>> {
        let mut newest: Vec<(i64, (String, String))> = vec![];
        let sort = |newest: &mut Vec<(i64, (String, String))>| {
            newest.sort_by(|a, b| b.0.cmp(&a.0));
            newest.truncate(NEXT);
        };
        for row in self.rows(key(&["filequeue"])) {
            let (k, value) = row?;
            let received = value.get(1..9).and_then(|v| v.try_into().ok()).map_or(0, i64::from_be_bytes);
            if newest.len() >= NEXT && newest[..NEXT].iter().all(|n| n.0 >= received) {
                continue;
            }
            let parts = split_key(&k);
            let [_, account, id] = parts.as_slice() else { continue };
            let place = (String::from_utf8_lossy(account).into_owned(), String::from_utf8_lossy(id).into_owned());
            if skip.contains(&place) {
                continue;
            }
            newest.push((received, place));
            sort(&mut newest);
        }
        Ok(newest.into_iter().map(|n| n.1).collect())
    }

    /// The files of a message that waits. None when it does not any more.
    pub fn waiting_files(&self, (account, id): &(String, String)) -> Result<Option<Waiting>> {
        let k = key(&["filequeue", account, id]);
        let found = self.retrying(|| {
            let tx = self.tx();
            let msg = tx.get_for_update(Self::record_key(account, "Mail", id), true)?.and_then(|b| self.unpack(&b).ok());
            let Some(value) = tx.get_for_update(&k, true)? else { return Ok(None) };
            let mark = msg.as_ref().and_then(|m| self.file_mark(m));
            let read = tx.get(key(&["filemark", account, id]))?;
            if let (Some(msg), Some(mark)) = (msg, mark) {
                if read.as_deref().and_then(|m| m.get(1..)) != Some(mark.as_bytes()) && self.files_may_be_read(account, &msg)? {
                    return Ok(Some((msg, mark, value.first().copied().unwrap_or(0))));
                }
            }
            // It is gone, it has no such files, they were read or are not to be.
            tx.delete(&k)?;
            tx.commit()?;
            Ok(None)
        })?;
        Ok(found.map(|(msg, mark, failed)| {
            let files = readable_files(&msg).filter_map(|file| crate::attachments::decode(file).ok()).collect();
            Waiting { account: account.clone(), id: id.clone(), mark, files, failed }
        }))
    }

    /// Whether the files of a message being read may still be: it can move to
    /// Junk, be deleted or have its sender blocked between two of them.
    pub fn files_still_wanted(&self, waiting: &Waiting) -> Result<bool> {
        match self.mail_record(&waiting.account, &waiting.id)? {
            Some(msg) => self.files_may_be_read(&waiting.account, &msg),
            None => Ok(false),
        }
    }

    /// Reading the files failed, and is tried again later.
    pub fn files_failed(&self, waiting: &Waiting) -> Result<()> {
        let queue = key(&["filequeue", &waiting.account, &waiting.id]);
        self.retrying(|| {
            let tx = self.tx();
            if let Some(mut value) = tx.get_for_update(&queue, true)?.filter(|v| !v.is_empty()) {
                value[0] = waiting.failed + 1;
                tx.put(&queue, value)?;
            }
            Ok(tx.commit()?)
        })
    }

    /// Keeps the text of a message's files and adds it to the index, unless
    /// the message or its files changed meanwhile: then they wait again.
    pub fn keep_file_text(&self, waiting: &Waiting, texts: &[(String, String)]) -> Result<()> {
        let (account, id) = (waiting.account.as_str(), waiting.id.as_str());
        let mut room = MESSAGE_TEXT;
        let mut files = vec![];
        for (name, text) in texts {
            let mut end = text.len().min(room);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            room -= end;
            if end > 0 {
                files.push(json!({"name":name,"text":&text[..end]}));
            }
        }
        let mark = [&[u8::from(!files.is_empty())][..], waiting.mark.as_bytes()].concat();
        let packed = (!files.is_empty()).then(|| self.pack(&json!({"files":files})));
        let base = crate::body_index::base_hmac(&self.search_key);
        let own = self.account_meta(&mut WriteBatchCtx::default(), account).own_addresses.clone();
        let lock = crate::jobs::account_lock(&self.root, account);
        let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
        self.retrying(|| {
            let tx = self.tx();
            let msg = tx.get_for_update(Self::record_key(account, "Mail", id), true)?.map(|b| self.unpack(&b)).transpose()?;
            let Some(msg) = msg else {
                self.drop_file_text(&tx, account, id)?;
                return Ok(tx.commit()?);
            };
            if self.file_mark(&msg).as_deref() != Some(waiting.mark.as_str()) {
                // Nothing was wrong with the files: the tries start again.
                if tx.get_for_update(key(&["filequeue", account, id]), true)?.is_some() {
                    tx.put(key(&["filequeue", account, id]), queued(0, received_micros(&msg)))?;
                }
                return Ok(tx.commit()?);
            }
            tx.put(key(&["filemark", account, id]), &mark)?;
            tx.delete(key(&["filequeue", account, id]))?;
            if let Some(packed) = &packed {
                tx.put(key(&["filetext", account, id]), packed)?;
                if let Some(brief) = tx.get(key(&["brief", account, id]))? {
                    let tag = crate::body_index::brief_fingerprint(&brief);
                    let text = self.indexed_file_text(&tx, account, id, &msg)?;
                    let bloom = crate::body_index::build_mail_bloom(&base, account, id, &msg, text.as_deref(), &own, tag);
                    for k in self.body_search_keys(account, id, &msg) {
                        tx.put(k, &bloom)?;
                    }
                }
            } else {
                tx.delete(key(&["filetext", account, id]))?;
            }
            Ok(tx.commit()?)
        })
    }

    /// Lists read again once files were added to the index.
    pub fn files_were_read(&self) {
        self.revision.fetch_add(1, Ordering::Release);
    }

    /// Deletes file text whose message an earlier version deleted. `known`
    /// tells whether a message, by the end of its keys, is still there.
    pub(super) fn drop_lost_file_text(&self, known: &dyn Fn(&[u8]) -> bool) -> Result<()> {
        let prefix = key(&["filemark"]);
        for row in self.rows(prefix.clone()) {
            let (k, _) = row?;
            if known(&k[prefix.len()..]) {
                continue;
            }
            let parts = split_key(&k);
            let [_, account, id] = parts.as_slice() else { continue };
            let (account, id) = (String::from_utf8_lossy(account), String::from_utf8_lossy(id));
            self.retrying(|| {
                let tx = self.tx();
                if tx.get_for_update(Self::record_key(&account, "Mail", &id), true)?.is_none() {
                    self.drop_file_text(&tx, &account, &id)?;
                }
                Ok(tx.commit()?)
            })?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
