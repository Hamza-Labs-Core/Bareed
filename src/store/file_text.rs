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
/// How often the files of a message are tried. Each try is counted before it
/// begins, so that a file that takes Bareed down with it counts as well.
const TRIES: u8 = 2;
/// Summaries looked at in one go for mail stored by an earlier version.
const OLDER_AT_ONCE: usize = 500;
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
    /// This try, from 1.
    tried: u8,
}

impl Waiting {
    /// Whether files that took too long are read once more, later.
    pub fn may_try_again(&self) -> bool {
        self.tried < TRIES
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
        if tx.get(&queue)?.is_none() {
            tx.put(queue, [0u8])?;
        }
        Ok(None)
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

    /// Whether files of the mailbox wait to be read.
    pub(super) fn files_waiting(&self, account: &str) -> bool {
        self.rows(key(&["filequeue", account])).next().is_some()
    }

    /// Queues mail with files that an earlier version stored, a part at a
    /// time. True once all of it was gone through.
    pub fn queue_older_files(&self) -> Result<bool> {
        let place = key(&["settings", "file-text-queued"]);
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
                self.db.put(&place, &k)?;
                return Ok(false);
            }
            let parts = split_key(&k);
            let [_, account, id] = parts.as_slice() else { continue };
            // A summary that cannot tell is looked into with its message.
            if self.unpack(&bytes).is_ok_and(|brief| brief["attach"] == false) {
                continue;
            }
            let (account, id) = (String::from_utf8_lossy(account), String::from_utf8_lossy(id));
            self.retrying(|| {
                let tx = self.tx();
                // Locked, so that a message deleted meanwhile is not queued.
                if tx.get_for_update(Self::record_key(&account, "Mail", &id), true)?.is_some()
                    && tx.get(key(&["filemark", &account, &id]))?.is_none()
                    && tx.get(key(&["filequeue", &account, &id]))?.is_none()
                {
                    tx.put(key(&["filequeue", &account, &id]), [0u8])?;
                }
                Ok(tx.commit()?)
            })?;
        }
        // Empty: every mailbox was gone through.
        self.db.put(&place, b"")?;
        Ok(true)
    }

    /// The next message whose files wait to be read, past those in `skip`.
    /// One that was tried often enough without an end is left out for good.
    pub fn next_waiting_files(&self, skip: &std::collections::HashSet<(String, String)>) -> Result<Option<Waiting>> {
        for row in self.rows(key(&["filequeue"])) {
            let (k, _) = row?;
            let parts = split_key(&k);
            let [_, account, id] = parts.as_slice() else { continue };
            let (account, id) = (String::from_utf8_lossy(account).into_owned(), String::from_utf8_lossy(id).into_owned());
            if skip.contains(&(account.clone(), id.clone())) {
                continue;
            }
            let found = self.retrying(|| {
                let tx = self.tx();
                let msg = tx.get_for_update(Self::record_key(&account, "Mail", &id), true)?.and_then(|b| self.unpack(&b).ok());
                let mark = msg.as_ref().and_then(|m| self.file_mark(m));
                let read = tx.get(key(&["filemark", &account, &id]))?;
                match (msg, mark) {
                    (Some(msg), Some(mark)) if read.as_deref().and_then(|m| m.get(1..)) != Some(mark.as_bytes()) => {
                        let tried = tx.get(&k)?.and_then(|n| n.first().copied()).unwrap_or(0) + 1;
                        if tried > TRIES {
                            tx.put(key(&["filemark", &account, &id]), [&[0u8][..], mark.as_bytes()].concat())?;
                            tx.delete(&k)?;
                            tx.commit()?;
                            return Ok(None);
                        }
                        tx.put(&k, [tried])?;
                        tx.commit()?;
                        Ok(Some((msg, mark, tried)))
                    }
                    // It is gone, it has no such files, or they were read.
                    _ => {
                        tx.delete(&k)?;
                        tx.commit()?;
                        Ok(None)
                    }
                }
            })?;
            let Some((msg, mark, tried)) = found else { continue };
            let files = readable_files(&msg).filter_map(|file| crate::attachments::decode(file).ok()).collect();
            return Ok(Some(Waiting { account, id, mark, files, tried }));
        }
        Ok(None)
    }

    /// Something else came first: this try does not count.
    pub fn files_not_tried(&self, waiting: &Waiting) -> Result<()> {
        let queue = key(&["filequeue", &waiting.account, &waiting.id]);
        self.retrying(|| {
            let tx = self.tx();
            if tx.get_for_update(&queue, true)?.is_some() {
                tx.put(&queue, [waiting.tried - 1])?;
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
                    tx.put(key(&["filequeue", account, id]), [0u8])?;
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
