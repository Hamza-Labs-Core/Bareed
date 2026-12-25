//! The words inside attachments, for the search.
//!
//! A message with files the viewers can read waits in `filequeue` until a
//! background thread has read them (see `file_search`). Their text is then
//! kept, encrypted, in `filetext`, and joins the message's own index entry.
//! `filemark` tells which files were read, so that new ones are read again,
//! and whether they had any words. A message whose headers are not here yet
//! is noted in `fileunjudged` instead, with the time the server refused them,
//! or else when they were last asked for in vain (see `Asked`). Without
//! headers its files are not opened before Bareed knows whether it is suspicious.
use super::*;
use crate::viewers::Kind;

/// The most text kept from the files of one message, and the most files read.
pub const MESSAGE_TEXT: usize = 1 << 20;
const MESSAGE_FILES: usize = 20;
/// How often the files of a message are tried. Only a try that failed for the
/// file's own sake counts, never one that ended as Bareed was closed.
const TRIES: u8 = 2;
/// How long after one try the next may be: whatever kept the computer busy is
/// likely over by then.
const AGAIN: i64 = 4 * 60 * 60 * 1_000_000;
/// How long after the headers of a message did not come they are asked for again.
const ASK_AGAIN: i64 = 24 * 60 * 60 * 1_000_000;
/// How long the server may fail on one message, time after time, before it is
/// not asked about it any more, and how often it has to fail in that time.
const FAILING: i64 = 2 * ASK_AGAIN;
const FAILURES: u8 = 5;
/// How often Bareed may end without a word while the files of a message are
/// read, before they are left out: they may bring the whole computer down.
const UNFINISHED: u8 = 3;
/// The message whose files are being read now, for the next start to find
/// when this one ends without a word.
const READING: &str = "file-text-reading";
/// Set once `earlier_version_watch` was laid out.
const WATCH: &str = "file-text-watch";
/// How many of the messages that wait are put in order in one go.
const NEXT: usize = 20;
/// Summaries looked at in one go for mail stored by an earlier version.
const OLDER_AT_ONCE: usize = 500;
/// Up to where the mail of an earlier version was gone through; empty at the end.
const OLDER: &str = "file-text-queued";
/// The text of a result's preview line before the word found, and in all.
const BEFORE: usize = 32;
const SHOWN: usize = 160;

/// What the first byte of a `filemark` says: the files had no words, they
/// had some, or they had some and a slow one of them is tried once more.
const NO_WORDS: u8 = 0;
const WORDS: u8 = 1;
const SOME_WORDS: u8 = 2;

fn has_words(mark: &[u8]) -> bool {
    matches!(mark.first(), Some(&(WORDS | SOME_WORDS)))
}

/// What is noted about a message the server is asked about after a sync.
#[derive(Default)]
pub(super) struct Asked {
    /// In `fileunjudged`, when the server refused the headers; in
    /// `fileunlisted`, when the message came.
    pub at: i64,
    /// When it was last asked about in vain, and since when that goes on.
    pub tried: i64,
    pub since: i64,
    pub state: u8,
    /// How often the server failed on it.
    pub failures: u8,
}
impl Asked {
    /// The answer took too long: it is tried once more, with more time.
    pub const SLOW: u8 = 1;
    /// It is not asked about again, unless someone opens the message.
    pub const GIVEN_UP: u8 = 2;

    pub fn read(value: &[u8]) -> Self {
        let byte = |at: usize| value.get(at).copied().unwrap_or(0);
        Self { at: stamp(value, 0), tried: stamp(value, 8), since: stamp(value, 16), state: byte(24), failures: byte(25) }
    }
    pub fn value(&self) -> Vec<u8> {
        let mut out = [self.at.to_be_bytes(), self.tried.to_be_bytes(), self.since.to_be_bytes()].concat();
        out.extend([self.state, self.failures]);
        out
    }
    /// Others go first the next time. That the server was busy or refused the
    /// sign-in is no failure.
    pub fn passed_over(&mut self) {
        self.tried = chrono::Utc::now().timestamp_micros();
    }
    /// The server failed, maybe for no fault of the message: others go first.
    pub fn failed(&mut self) {
        self.passed_over();
        // It was not slow this time.
        if self.state == Self::SLOW {
            self.state = 0;
        }
        self.failures = self.failures.saturating_add(1);
        if self.since == 0 {
            self.since = self.tried;
        }
        if self.failures >= FAILURES && self.tried - self.since >= FAILING {
            self.state = Self::GIVEN_UP;
        }
    }
}

/// Whether the files of a message are read for the search.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Verdict {
    Read,
    Leave,
    /// Whether it is suspicious is not known before its headers are here.
    Unjudged,
}

/// A message whose files are to be read.
pub struct Waiting {
    pub account: String,
    pub id: String,
    mark: String,
    pub files: Vec<WaitingFile>,
    /// What an earlier try read of its other files.
    done: Vec<FileText>,
    /// The tries that failed before this one.
    failed: u8,
}

pub struct WaitingFile {
    /// Its place among the files of the message that can be read.
    pub at: usize,
    pub name: String,
    pub bytes: Vec<u8>,
}

/// The text of one file.
pub struct FileText {
    /// As in [`WaitingFile`].
    pub at: usize,
    pub name: String,
    pub text: String,
    /// The file has more than this.
    pub more: bool,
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

/// What `filequeue` keeps of a message: the tries that failed; when it was
/// received, as the newest mail is read first; how often its reading was left
/// unfinished; and before when it is not tried again.
const QUEUED: usize = 18;
const LEFT: usize = 9;

fn queued(failed: u8, received: i64) -> [u8; QUEUED] {
    let mut value = [0; QUEUED];
    value[0] = failed;
    value[1..LEFT].copy_from_slice(&received.max(0).to_be_bytes());
    value
}

/// The same after one more try that failed: it waits for hours.
fn queued_again(mut value: Vec<u8>, waiting: &Waiting) -> Vec<u8> {
    value.resize(QUEUED, 0);
    value[0] = waiting.failed + 1;
    let again = chrono::Utc::now().timestamp_micros() + AGAIN;
    value[LEFT + 1..].copy_from_slice(&again.to_be_bytes());
    value
}

fn stamp(value: &[u8], at: usize) -> i64 {
    value.get(at..at + 8).and_then(|v| v.try_into().ok()).map_or(0, i64::from_be_bytes)
}

/// Whether a message that waits is to wait longer. A clock set back does not
/// make that any longer than `AGAIN`.
fn is_for_later(value: &[u8], now: i64) -> bool {
    (1..=AGAIN).contains(&stamp(value, LEFT + 1).saturating_sub(now))
}

/// How much of each file is kept when all of them have only `room`: as much
/// for each, and what the short ones leave goes to the long ones.
fn shares(lengths: &[usize], room: usize) -> Vec<usize> {
    let mut order: Vec<usize> = (0..lengths.len()).collect();
    order.sort_by_key(|n| lengths[*n]);
    let (mut out, mut left) = (vec![0; lengths.len()], room);
    for (done, n) in order.into_iter().enumerate() {
        out[n] = lengths[n].min(left / (lengths.len() - done));
        left -= out[n];
    }
    out
}

/// The words a search looks for, without the ones it leaves out.
fn wanted(filter: &crate::search::Filter, out: &mut Vec<String>) {
    out.extend(filter.words.iter().cloned());
    for one in filter.any.iter().flatten() {
        wanted(one, out);
    }
}

/// Where the first of `words` is in `text`. Looked for a part at a time, as
/// telling the exact place in a long text takes far longer than finding out
/// whether it is there.
fn first(text: &str, words: &[String]) -> Option<usize> {
    // The parts overlap by more than a word with every mark it can have.
    let overlap = words.iter().map(|w| w.chars().count()).max()? * 4 + 64;
    let step = (overlap * 2).max(4096);
    let mut from = 0;
    loop {
        let rest = &text[from..];
        let end = rest.char_indices().nth(step).map_or(rest.len(), |(at, _)| at);
        let part = &rest[..end];
        let plain = crate::search::normalize(part);
        if words.iter().any(|w| plain.contains(w.as_str())) {
            if let Some(range) = crate::search::marks::found(part, words).first() {
                return Some(from + range.start);
            }
        }
        if end == rest.len() {
            return None;
        }
        from += part.char_indices().rev().nth(overlap).map_or(end, |(at, _)| at);
    }
}

/// The part of `text` around the first of `words`, in one line.
fn around(text: &str, words: &[String]) -> Option<String> {
    let at = first(text, words)?;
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
        let unjudged = key(&["fileunjudged", account, id]);
        let was_unjudged = tx.get(&unjudged)?.is_some();
        let Some(mark) = self.file_mark(msg) else {
            if kept.is_some() || was_unjudged {
                self.drop_file_text(tx, account, id)?;
            }
            return Ok(None);
        };
        let mut text = None;
        if let Some((state, _)) = kept.as_deref().and_then(<[u8]>::split_first).filter(|(_, m)| *m == mark.as_bytes()) {
            if *state == NO_WORDS {
                return Ok(None);
            }
            // Text that cannot be read any more is read from the files again.
            if let Some(files) = tx.get(key(&["filetext", account, id]))?.and_then(|b| self.unpack(&b).ok()) {
                text = Some(Self::texts_of(&files).into_iter().map(|(_, text)| text).collect::<Vec<_>>().join("\n"));
            }
            if *state == WORDS && text.is_some() {
                return Ok(text);
            }
        }
        if kept.is_some() && text.is_none() {
            self.drop_file_text(tx, account, id)?;
        }
        let queue = key(&["filequeue", account, id]);
        let waits = tx.get(&queue)?.is_some();
        let verdict = self.files_verdict(account, msg)?;
        if verdict == Verdict::Read && !waits {
            tx.put(queue, queued(0, received_micros(msg)))?;
        } else if verdict != Verdict::Read && waits {
            tx.delete(queue)?;
        }
        if verdict == Verdict::Unjudged {
            if !was_unjudged {
                tx.put(unjudged, b"")?;
            }
        } else if was_unjudged {
            tx.delete(unjudged)?;
        }
        Ok(text)
    }

    /// Whether the files of a message are read for the search at all: nobody
    /// asked for those in Junk, of suspicious mail or from a blocked sender,
    /// and whether mail is suspicious is not known before its headers are.
    /// They wait again once the message is moved out, marked as not junk or
    /// judged, as that writes it, or the sender is let through again.
    fn files_verdict(&self, account: &str, msg: &Value) -> Result<Verdict> {
        let mut ctx = WriteBatchCtx::default();
        let meta = self.account_meta(&mut ctx, account);
        let (folder, address) = (val(msg, "/folder"), val(msg, "/from/emailAddress/address"));
        if meta.is_junk_folder(&folder) || crate::pictures::record_is_hard_junk(msg, "", meta.receiving_provider) {
            return Ok(Verdict::Leave);
        }
        let (suspicious, judged, _) = Self::classify_mail_policy(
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
        if self.is_blocked_sender(account, &address)? {
            return Ok(Verdict::Leave);
        }
        Ok(if !judged {
            Verdict::Unjudged
        } else if suspicious {
            Verdict::Leave
        } else {
            Verdict::Read
        })
    }

    /// Whether any of these files, once kept, would be read for the search.
    pub fn has_readable_files(files: &[Value]) -> bool {
        files.iter().any(readable)
    }

    /// Whether files of a message wait for its headers, or may do so.
    pub fn files_await_headers(&self, account: &str, id: &str) -> bool {
        ["fileunjudged", "filequeue"].into_iter().any(|ns| matches!(self.db.get(key(&[ns, account, id])), Ok(Some(_))))
    }

    /// Some of the messages whose files wait for their headers. Those for
    /// which they lately did not come are left out.
    pub fn unjudged_mail(&self, account: &str, limit: usize) -> Result<Vec<String>> {
        let now = chrono::Utc::now().timestamp_micros();
        let mut found = vec![];
        for row in self.rows(key(&["fileunjudged", account])) {
            let (k, value) = row?;
            let asked = Asked::read(&value);
            // A clock set back makes nobody wait longer.
            if asked.state != 0 || asked.at > 0 && (0..ASK_AGAIN).contains(&now.saturating_sub(asked.at)) {
                continue;
            }
            if let [_, _, id] = split_key(&k).as_slice() {
                found.push((asked.at.max(asked.tried), String::from_utf8_lossy(id).into_owned()));
            }
        }
        found.sort_by_key(|f| f.0);
        found.truncate(limit);
        Ok(found.into_iter().map(|f| f.1).collect())
    }

    /// The server does not give the headers of a message whose files wait
    /// for them: it is asked again a day later, and then no more.
    pub fn headers_did_not_come(&self, account: &str, id: &str) -> Result<()> {
        self.note_asked("fileunjudged", account, id, |asked| {
            asked.state = if asked.at > 0 { Asked::GIVEN_UP } else { 0 };
            asked.at = chrono::Utc::now().timestamp_micros();
        })
    }

    /// The headers did not come, maybe for no fault of the message: others
    /// are asked for first the next time.
    pub fn ask_for_headers_last(&self, account: &str, id: &str) -> Result<()> {
        self.note_asked("fileunjudged", account, id, Asked::failed)
    }

    /// The server was busy, or refused the sign-in: the message is only asked
    /// for after the others.
    pub fn headers_not_now(&self, account: &str, id: &str) -> Result<()> {
        self.note_asked("fileunjudged", account, id, Asked::passed_over)
    }

    /// The headers took too long: `slow_one` finds the message, once.
    pub fn headers_are_slow(&self, account: &str, id: &str) -> Result<()> {
        self.note_asked("fileunjudged", account, id, |asked| asked.state = Asked::SLOW)
    }

    /// They took too long again: its files are not searched, and no note says so.
    pub fn give_up_headers(&self, account: &str, id: &str) -> Result<()> {
        self.note_asked("fileunjudged", account, id, |asked| asked.state = Asked::GIVEN_UP)
    }

    /// A message to be asked about once more, with more time.
    pub(super) fn slow_one(&self, ns: &str, account: &str) -> Result<Option<String>> {
        for row in self.rows(key(&[ns, account])) {
            let (k, value) = row?;
            if let ([_, _, id], Asked::SLOW) = (split_key(&k).as_slice(), Asked::read(&value).state) {
                return Ok(Some(String::from_utf8_lossy(id).into_owned()));
            }
        }
        Ok(None)
    }

    /// A message whose headers took too long once.
    pub fn slow_unjudged(&self, account: &str) -> Result<Option<String>> {
        self.slow_one("fileunjudged", account)
    }

    /// Changes what is noted about a message, if it still waits.
    pub(super) fn note_asked(&self, ns: &str, account: &str, id: &str, change: impl Fn(&mut Asked)) -> Result<()> {
        let k = key(&[ns, account, id]);
        self.retrying(|| {
            let tx = self.tx();
            if let Some(value) = tx.get_for_update(&k, true)? {
                let mut asked = Asked::read(&value);
                change(&mut asked);
                tx.put(&k, asked.value())?;
            }
            Ok(tx.commit()?)
        })
    }

    /// Senders were blocked: messages that waited for their headers are
    /// looked at again, as those of a blocked sender wait for nothing.
    fn queue_unjudged_files(&self, account: &str) -> Result<()> {
        for row in self.rows(key(&["fileunjudged", account])) {
            let (k, _) = row?;
            let parts = split_key(&k);
            let [_, _, id] = parts.as_slice() else { continue };
            let id = String::from_utf8_lossy(id);
            self.retrying(|| {
                let tx = self.tx();
                let msg = tx.get_for_update(Self::record_key(account, "Mail", &id), true)?.and_then(|b| self.unpack(&b).ok());
                if tx.get_for_update(&k, true)?.is_some() {
                    tx.delete(&k)?;
                    if let Some(msg) = msg {
                        tx.put(key(&["filequeue", account, &id]), queued(0, received_micros(&msg)))?;
                    }
                }
                Ok(tx.commit()?)
            })?;
        }
        Ok(())
    }

    /// A sender is no longer blocked: the mailbox is gone through once more
    /// for files that were passed over.
    pub(super) fn queue_files_let_through(&self, account: &str, old: &crate::junk::Senders, new: &crate::junk::Senders) -> Result<()> {
        if new.blocked.iter().any(|b| !old.blocked.contains(b)) || old.safe.iter().any(|a| !new.safe.contains(a)) {
            self.queue_unjudged_files(account)?;
        }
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
            || ["body", "html", "attachments", "fileNames", "toRecipients", "ccRecipients", "bccRecipients"].iter().any(|field| old[*field] != msg[*field])
        {
            return Ok(None);
        }
        // Whether a slow file is still to be tried is decided with the text.
        if tx.get(key(&["filemark", account, id]))?.is_some_and(|m| m.first() == Some(&SOME_WORDS)) {
            return Ok(None);
        }
        let Some(k) = self.body_search_keys(account, id, old).into_iter().next() else { return Ok(None) };
        Ok(tx.get(k)?.filter(|bloom| crate::body_index::covers_files(bloom) && crate::body_index::covers_names(bloom)))
    }

    pub(super) fn drop_file_text(&self, tx: &Tx, account: &str, id: &str) -> Result<()> {
        for ns in ["filemark", "filetext", "filequeue", "fileunjudged", "fileunlisted"] {
            tx.delete(key(&[ns, account, id]))?;
        }
        Ok(())
    }

    /// Whether the index entry of a message must say it covers its files.
    pub(super) fn has_file_text(&self, tx: &Tx, account: &str, id: &str) -> Result<bool> {
        Ok(tx.get(key(&["filemark", account, id]))?.is_some_and(|m| has_words(&m)))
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
        if get(key(&["filemark", account, id]))?.is_none_or(|m| !has_words(&m)) {
            return Ok(vec![]);
        }
        let stored = get(key(&["filetext", account, id]))?.and_then(|b| self.unpack(&b).ok());
        Ok(stored.map(|v| Self::texts_of(&v)).unwrap_or_default())
    }

    /// Shows in a result's preview line where a word was found, when the line
    /// and the headers do not have the word themselves: the place in a file,
    /// or else the recipient or the name of the file.
    pub(super) fn show_file_found(
        &self,
        get: &dyn Fn(Vec<u8>) -> Result<Option<Vec<u8>>>,
        account: &str,
        filter: &crate::search::Filter,
        entry: &mut Entry,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<()> {
        let mut words = vec![];
        wanted(filter, &mut words);
        let seen = [&entry.title, &entry.sender_name, &entry.address, &entry.preview].map(|t| crate::search::normalize(t));
        words.retain(|w| !seen.iter().any(|t| t.contains(w)));
        if words.is_empty() {
            return Ok(());
        }
        let plain = words.clone();
        let forms: Vec<String> = words.iter().map(|w| crate::search::in_files(w)).collect();
        words.extend(forms.into_iter().filter(|w| !w.is_empty()));
        for (name, text) in self.file_texts(get, account, &entry.id)? {
            if cancelled() {
                break;
            }
            if let Some(part) = around(&text, &words) {
                entry.preview = crate::i18n::tr2("In {}: {}", &crate::bidi::safe_identity(&name), &part);
                entry.found = true;
                return Ok(());
            }
        }
        if cancelled() {
            return Ok(());
        }
        let Some(msg) = get(Self::record_key(account, "Mail", &entry.id))?.and_then(|b| self.unpack(&b).ok()) else {
            return Ok(());
        };
        let shown = names::where_found(&msg, &filter.own, &plain);
        if !shown.is_empty() {
            entry.preview = shown;
            entry.found = true;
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
    /// not read yet, those that cannot be read safely on this computer, or
    /// those of messages whose headers are not here.
    pub(super) fn files_missing(&self, account: &str) -> (bool, bool, bool) {
        let waiting = self.files_waiting(account);
        let unable = self.files_unable.load(Ordering::Acquire);
        let unjudged = self
            .rows(key(&["fileunjudged", account]))
            .any(|row| row.map_or(true, |(_, value)| Asked::read(&value).state != Asked::GIVEN_UP));
        (waiting && !unable, waiting && unable, unjudged)
    }

    /// Whether files can be read at all: the process that does has to be shut
    /// in first, and not every system lets Bareed do that.
    pub fn set_files_unable(&self, unable: bool) {
        if self.files_unable.swap(unable, Ordering::AcqRel) != unable {
            self.revision.fetch_add(1, Ordering::Release);
        }
    }

    /// A key that an earlier version takes for the index entry of a deleted
    /// message, and deletes when it starts.
    pub(super) fn earlier_version_watch() -> Vec<u8> {
        key(&["searchb", "", "", "", ""])
    }

    /// Mail that came while an earlier version was used again has files that
    /// nobody queued. When one was, the mail is gone through once more.
    pub(super) fn notice_earlier_version(&self) -> Result<()> {
        let (watch, laid) = (Self::earlier_version_watch(), key(&["settings", WATCH]));
        let was_laid = self.db.get(&laid)?.is_some();
        if was_laid && self.db.get(&watch)?.is_some() {
            return Ok(());
        }
        let tx = self.tx();
        if was_laid {
            tx.delete(key(&["settings", OLDER]))?;
        }
        tx.put(watch, b"")?;
        tx.put(laid, b"")?;
        Ok(tx.commit()?)
    }

    /// Notes that a file of a message is being read, on the disk before it is
    /// opened: it may stop the computer. False, and nothing is noted, when
    /// `stopped`: asked under the lock that `reading_ended` takes, so that no
    /// note is made after the end of the session cleared it.
    ///
    /// One write to the disk for each file: starting the process that reads
    /// it takes longer, and the reader rests after each as long as both took.
    pub fn reading_begins(&self, (account, id): &(String, String), stopped: &dyn Fn() -> bool) -> Result<bool> {
        let mut noted = self.reading_noted.lock().unwrap_or_else(|e| e.into_inner());
        if stopped() {
            return Ok(false);
        }
        *noted = true;
        let tx = self.synced_tx();
        tx.put(key(&["settings", READING]), key(&[account.as_str(), id.as_str()]))?;
        tx.commit()?;
        Ok(true)
    }

    /// The reading ended, however it did, or Bareed is closing. A note that
    /// is not of this start stays for `note_unfinished_reading`.
    pub fn reading_ended(&self) -> Result<()> {
        let mut noted = self.reading_noted.lock().unwrap_or_else(|e| e.into_inner());
        if *noted {
            self.db.delete(key(&["settings", READING]))?;
            *noted = false;
        }
        Ok(())
    }

    /// Whether a file is noted as being read.
    #[cfg(test)]
    pub fn is_reading_noted(&self) -> bool {
        self.db.get(key(&["settings", READING])).unwrap().is_some()
    }

    /// How often the reading of a message that waits was left unfinished.
    #[cfg(test)]
    pub fn unfinished_readings(&self, account: &str, id: &str) -> u8 {
        self.db.get(key(&["filequeue", account, id])).unwrap().map_or(0, |v| v.get(LEFT).copied().unwrap_or(0))
    }

    /// Counts a reading that never ended, because Bareed or the computer went
    /// down with it. After several, the files are left out as unreadable, but
    /// for those whose text was kept before.
    pub fn note_unfinished_reading(&self) -> Result<()> {
        let place = key(&["settings", READING]);
        let Some(at) = self.db.get(&place)? else { return Ok(()) };
        let parts = split_key(&at);
        let [account, id] = parts.as_slice() else { return Ok(self.db.delete(place)?) };
        let (account, id) = (String::from_utf8_lossy(account), String::from_utf8_lossy(id));
        let queue = key(&["filequeue", &account, &id]);
        self.retrying(|| {
            let tx = self.tx();
            let msg = tx.get_for_update(Self::record_key(&account, "Mail", &id), true)?.and_then(|b| self.unpack(&b).ok());
            if let Some(mut value) = tx.get_for_update(&queue, true)? {
                value.resize(QUEUED, 0);
                value[LEFT] = value[LEFT].saturating_add(1);
                if value[LEFT] < UNFINISHED {
                    tx.put(&queue, value)?;
                } else {
                    if let Some(mark) = msg.as_ref().and_then(|m| self.file_mark(m)) {
                        let place = key(&["filemark", &account, &id]);
                        let some = [&[SOME_WORDS][..], mark.as_bytes()].concat();
                        let state = if tx.get(&place)?.is_some_and(|m| *m == *some) { WORDS } else { NO_WORDS };
                        tx.put(place, [&[state][..], mark.as_bytes()].concat())?;
                        if state == NO_WORDS {
                            tx.delete(key(&["filetext", &account, &id]))?;
                        }
                    }
                    tx.delete(&queue)?;
                }
            }
            tx.delete(&place)?;
            Ok(tx.commit()?)
        })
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
            if brief["attach"] == false || (brief["suspicious"] == true && brief["verdictKnown"] == true) {
                continue;
            }
            let received = DateTime::parse_from_rfc3339(&val(&brief, "/date")).map_or(0, |d| d.timestamp_micros());
            let (account, id) = (String::from_utf8_lossy(account), String::from_utf8_lossy(id));
            self.retrying(|| {
                let tx = self.tx();
                // Locked, so that a message deleted meanwhile is not queued.
                if tx.get_for_update(Self::record_key(&account, "Mail", &id), true)?.is_some()
                    && tx.get(key(&["filemark", &account, &id]))?.is_none_or(|m| m.first() == Some(&SOME_WORDS))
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
    /// `skip` and those to be tried later: the newest, as mailbox and ID.
    pub fn newest_waiting_files(&self, skip: &std::collections::HashSet<(String, String)>) -> Result<Vec<(String, String)>> {
        let mut newest: Vec<(i64, (String, String))> = vec![];
        let sort = |newest: &mut Vec<(i64, (String, String))>| {
            newest.sort_by(|a, b| b.0.cmp(&a.0));
            newest.truncate(NEXT);
        };
        let now = chrono::Utc::now().timestamp_micros();
        for row in self.rows(key(&["filequeue"])) {
            let (k, value) = row?;
            let received = stamp(&value, 1);
            if is_for_later(&value, now) {
                continue;
            }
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
        let unjudged = key(&["fileunjudged", account, id]);
        let found = self.retrying(|| {
            let tx = self.tx();
            let msg = tx.get_for_update(Self::record_key(account, "Mail", id), true)?.and_then(|b| self.unpack(&b).ok());
            let Some(value) = tx.get_for_update(&k, true)? else { return Ok(None) };
            let mark = msg.as_ref().and_then(|m| self.file_mark(m));
            let read = tx.get(key(&["filemark", account, id]))?;
            let mut verdict = Verdict::Leave;
            if let (Some(msg), Some(mark)) = (msg, mark) {
                let state = read.as_deref().and_then(<[u8]>::split_first).filter(|(_, m)| *m == mark.as_bytes()).map(|(s, _)| *s);
                if state.is_none_or(|s| s == SOME_WORDS) {
                    verdict = self.files_verdict(account, &msg)?;
                }
                if verdict == Verdict::Read {
                    let stored = match state {
                        Some(_) => tx.get(key(&["filetext", account, id]))?.and_then(|b| self.unpack(&b).ok()),
                        None => None,
                    };
                    return Ok(Some((msg, mark, stored, value.first().copied().unwrap_or(0))));
                }
            }
            // It is gone, it has no such files, they were read or are not to
            // be, or not before its headers are here.
            tx.delete(&k)?;
            if verdict != Verdict::Unjudged {
                tx.delete(&unjudged)?;
            } else if tx.get(&unjudged)?.is_none() {
                tx.put(&unjudged, b"")?;
            }
            tx.commit()?;
            Ok(None)
        })?;
        Ok(found.map(|(msg, mark, stored, failed)| {
            let place = |v: &Value| v.as_u64().and_then(|n| usize::try_from(n).ok());
            // Only the slow ones, when the others were read before.
            let again: Option<Vec<usize>> = stored.as_ref().map(|s| s["again"].as_array().into_iter().flatten().filter_map(place).collect());
            let files = readable_files(&msg)
                .enumerate()
                .filter(|(at, _)| again.as_ref().is_none_or(|again| again.contains(at)))
                .filter_map(|(at, file)| crate::attachments::decode(file).ok().map(|(name, bytes)| WaitingFile { at, name, bytes }))
                .collect();
            let done = stored.iter().flat_map(|s| s["files"].as_array().into_iter().flatten()).filter_map(|f| {
                Some(FileText { at: place(&f["at"])?, name: val(f, "/name"), text: val(f, "/text"), more: f["more"] == true })
            });
            Waiting { account: account.clone(), id: id.clone(), mark, files, done: done.collect(), failed }
        }))
    }

    /// Whether the files of a message being read may still be: it can move to
    /// Junk, be deleted or have its sender blocked between two of them.
    pub fn files_still_wanted(&self, waiting: &Waiting) -> Result<bool> {
        match self.mail_record(&waiting.account, &waiting.id)? {
            Some(msg) => Ok(self.files_verdict(&waiting.account, &msg)? == Verdict::Read),
            None => Ok(false),
        }
    }

    /// Reading the files gave nothing, and is tried again hours later.
    fn files_failed(&self, waiting: &Waiting) -> Result<()> {
        let queue = key(&["filequeue", &waiting.account, &waiting.id]);
        self.retrying(|| {
            let tx = self.tx();
            if let Some(value) = tx.get_for_update(&queue, true)?.filter(|v| !v.is_empty()) {
                tx.put(&queue, queued_again(value, waiting))?;
            }
            Ok(tx.commit()?)
        })
    }

    /// Keeps the text of a message's files and adds it to the index, unless
    /// the message or its files changed meanwhile: then they wait again. The
    /// files at the places in `again` were too slow, and only they are read
    /// once more, hours later.
    pub fn keep_file_text(&self, waiting: &Waiting, texts: &[FileText], again: &[usize]) -> Result<()> {
        let (account, id) = (waiting.account.as_str(), waiting.id.as_str());
        let earlier = waiting.done.iter().filter(|d| texts.iter().all(|t| t.at != d.at));
        let mut texts: Vec<&FileText> = texts.iter().chain(earlier).collect();
        texts.sort_by_key(|f| f.at);
        let lengths: Vec<usize> = texts.iter().map(|f| f.text.len()).collect();
        let (mut files, mut kept) = (vec![], vec![]);
        for (FileText { at, name, text, more }, mut end) in texts.iter().copied().zip(shares(&lengths, MESSAGE_TEXT)) {
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            if end > 0 {
                kept.push(&text[..end]);
                files.push(json!({"at":at,"name":name,"text":&text[..end],"more":*more || end < text.len()}));
            }
        }
        if files.is_empty() && !again.is_empty() {
            return self.files_failed(waiting);
        }
        let kept = kept.join("\n");
        let state = match (files.is_empty(), again.is_empty()) {
            (true, _) => NO_WORDS,
            (false, true) => WORDS,
            (false, false) => SOME_WORDS,
        };
        let mark = [&[state][..], waiting.mark.as_bytes()].concat();
        let packed = (!files.is_empty()).then(|| self.pack(&json!({"files":files,"again":again})));
        let base = crate::body_index::base_hmac(&self.search_key);
        let own = self.account_meta(&mut WriteBatchCtx::default(), account).own_addresses.clone();
        let lock = crate::jobs::account_lock(&self.root, account);
        let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
        // Made before the message is locked, as it takes long for long files.
        let before = if packed.is_some() { self.mail_record(account, id)? } else { None };
        let ready = before.map(|msg| {
            let bloom = crate::body_index::build_mail_bloom(&base, account, id, &msg, Some(&kept), &own, Default::default());
            (msg["body"].clone(), msg["html"].clone(), crate::body_index::names_text(&msg, &own), bloom)
        });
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
            let queue = key(&["filequeue", account, id]);
            if again.is_empty() {
                tx.delete(queue)?;
            } else if let Some(value) = tx.get_for_update(&queue, true)? {
                tx.put(queue, queued_again(value, waiting))?;
            }
            if let Some(packed) = &packed {
                tx.put(key(&["filetext", account, id]), packed)?;
                if let Some(brief) = tx.get(key(&["brief", account, id]))? {
                    let tag = crate::body_index::brief_fingerprint(&brief);
                    let same = ready.as_ref().filter(|(body, html, names, _)| {
                        *body == msg["body"] && *html == msg["html"] && *names == crate::body_index::names_text(&msg, &own)
                    });
                    let bloom = same.and_then(|(_, _, _, bloom)| crate::body_index::retag(bloom.clone(), tag));
                    let bloom = bloom.unwrap_or_else(|| {
                        crate::body_index::build_mail_bloom(&base, account, id, &msg, Some(&kept), &own, tag)
                    });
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
        for (prefix, row) in ["filemark", "fileunjudged", "fileunlisted"].into_iter().flat_map(|ns| {
            let prefix = key(&[ns]);
            self.rows(prefix.clone()).map(move |row| (prefix.clone(), row))
        }) {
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
