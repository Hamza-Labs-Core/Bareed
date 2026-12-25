//! People and file names in a search of plain words: the older index entries
//! that lack them, and the people shown above the mail found.
use super::*;

/// The people shown above the mail found.
const PEOPLE: usize = 3;

/// Recipients kept as `Name address, Name address`, without the mailbox's own
/// addresses: those are on nearly all of its mail. Both are normalized.
/// A name may have commas itself, as in `Dove, Dee dee@example.test`: what
/// has no address goes with the address after it.
pub(super) fn others(recipients: &str, own: &[String]) -> String {
    let (mut kept, mut name) = (vec![], vec![]);
    for part in recipients.split(", ") {
        name.push(part);
        let last = part.trim().rsplit(char::is_whitespace).next().unwrap_or("");
        if own.iter().any(|o| o == last) {
            name.clear();
        } else if last.contains('@') {
            kept.append(&mut name);
        }
    }
    kept.append(&mut name);
    kept.join(", ")
}

/// Whether each word is in the person's name or address.
pub(super) fn is_person(words: &[String], name: &str, address: &str) -> bool {
    let name = crate::search::normalize(name);
    !words.is_empty() && words.iter().all(|w| name.contains(w.as_str()) || address.contains(w.as_str()))
}

/// Where the words are that neither the headers shown nor the text of a
/// message have, as a line for its result: `To: Ann <ann@example.test>`.
/// Someone in Bcc is named only in the person's own mail and drafts, where
/// they put them there. `own` and `words` are normalized.
pub(super) fn where_found(msg: &Value, own: &[String], words: &[String]) -> String {
    use crate::bidi::{safe_address, safe_identity};
    use crate::i18n::tr1;
    use crate::search::normalize;
    if msg["pendingPurge"].is_string() {
        return String::new();
    }
    let body = normalize(&crate::body_index::extract_body_text(msg));
    let from = normalize(val(msg, "/from/emailAddress/address").trim());
    let mine = own.contains(&from) || from.is_empty() && msg["isDraft"] == true;
    // What is searched, and what is shown for it.
    let mut places: Vec<(String, String)> = vec![];
    for (list, shown) in [("toRecipients", true), ("ccRecipients", true), ("bccRecipients", mine)] {
        for one in msg[list].as_array().into_iter().flatten().filter(|_| shown) {
            let (name, address) = (val(one, "/emailAddress/name"), val(one, "/emailAddress/address"));
            let address = address.trim();
            if own.contains(&normalize(address)) {
                continue;
            }
            let who = match name.trim() {
                "" => safe_address(address),
                name => format!("{} <{}>", safe_identity(name), safe_address(address)),
            };
            let line = match list {
                "toRecipients" => tr1("To: {}", &who),
                "ccRecipients" => tr1("Cc: {}", &who),
                _ => tr1("Bcc: {}", &who),
            };
            places.push((normalize(&format!("{name}\n{address}")), line));
        }
    }
    // Pictures inside the text have names nobody gave them.
    for file in msg["attachments"].as_array().into_iter().flatten().filter(|f| f["isInline"] != true) {
        let name = val(file, "/name");
        places.push((normalize(&name), tr1("File: {}", &safe_identity(&name))));
    }
    let mut lines: Vec<&str> = vec![];
    for word in words.iter().filter(|w| !body.contains(w.as_str())) {
        if let Some((_, line)) = places.iter().find(|(text, _)| text.contains(word.as_str())) {
            if !lines.contains(&line.as_str()) {
                lines.push(line);
            }
        }
    }
    lines.join(" · ")
}

impl Store {
    /// Remembers the messages an earlier version indexed without their
    /// recipients and file names, as the audit of the index found them.
    pub(super) fn note_nameless(&self, found: BTreeSet<(String, String)>) {
        *self.nameless.lock().unwrap_or_else(|e| e.into_inner()) = found.into_iter().collect();
    }

    /// Whether some mail of the mailbox is not found by them yet.
    pub(super) fn has_nameless(&self, account: &str) -> bool {
        self.nameless.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|(a, _)| a == account)
    }

    /// Indexes up to `size` of those messages again. True while more wait.
    pub fn index_names(&self, size: usize) -> Result<bool> {
        let batch = {
            let left = self.nameless.lock().unwrap_or_else(|e| e.into_inner());
            left[left.len().saturating_sub(size)..].to_vec()
        };
        if batch.is_empty() {
            return Ok(false);
        }
        if let Err(error) = self.index_bodies_resilient(&batch) {
            // The others go first the next time.
            self.nameless.lock().unwrap_or_else(|e| e.into_inner()).rotate_right(batch.len());
            return Err(error);
        }
        let mut left = self.nameless.lock().unwrap_or_else(|e| e.into_inner());
        let more = left.len() - batch.len();
        left.truncate(more);
        if more == 0 {
            self.revision.fetch_add(1, Ordering::Release);
        }
        Ok(more > 0)
    }

    /// How many wait to be indexed again.
    #[cfg(test)]
    pub fn names_waiting(&self) -> usize {
        self.nameless.lock().unwrap().len()
    }

    /// As if an earlier version had indexed these messages.
    #[cfg(test)]
    pub fn forget_names_for_test(&self, messages: &[(&str, &str)]) {
        self.note_nameless(messages.iter().map(|(a, id)| ((*a).to_owned(), (*id).to_owned())).collect());
    }

    /// The summaries of the newest mail in `folders`, each message once.
    /// One that cannot be read is passed over.
    pub(super) fn newest_briefs(&self, account: &str, folders: &[String], limit: usize) -> Result<Vec<Value>> {
        use std::{cmp::Reverse, collections::BinaryHeap};
        let mut lists: Vec<_> = folders.iter().map(|f| self.rows(key(&["list", account, f]))).collect();
        let (mut heads, mut seen, mut out) = (BinaryHeap::new(), std::collections::HashSet::new(), vec![]);
        let mut unreadable = 0usize;
        for (n, list) in lists.iter_mut().enumerate() {
            if let Some((k, pointer)) = list.next().transpose()? {
                heads.push(Reverse((tail(&k), n, pointer)));
            }
        }
        while let Some(Reverse((_, n, pointer))) = heads.pop() {
            if let Some((k, next)) = lists[n].next().transpose()? {
                heads.push(Reverse((tail(&k), n, next)));
            }
            // All Mail and labels list messages of other folders again.
            if !seen.insert(pointer.clone()) {
                continue;
            }
            if let Some(brief) = self.db.get(&pointer)? {
                let Ok(brief) = self.unpack(&brief) else {
                    unreadable += 1;
                    continue;
                };
                out.push(brief);
                if out.len() == limit {
                    break;
                }
            }
        }
        if unreadable > 0 {
            tracing::warn!("{unreadable} message summaries could not be read and suggest nobody");
        }
        Ok(out)
    }

    /// Notes which results are in Junk, before they lose their folder in a
    /// list of several mailboxes. `folder` is the one searched, if only one was.
    pub fn mark_junk(&self, account: &str, folder: &str, rows: &mut [Entry]) -> Result<()> {
        let config = self.try_config(account)?.unwrap_or(Value::Null);
        for row in rows {
            let place = if row.folder.is_empty() { folder } else { row.folder.as_str() };
            row.junk = is_junk_folder_in_config(&config, place);
        }
        Ok(())
    }

    /// As [`Self::people_found`], and nobody when that fails: the mail found
    /// is shown all the same.
    pub fn people_beside(&self, account: &str, query: &str, rows: &[Entry]) -> Vec<(String, String)> {
        self.people_found(account, query, rows).unwrap_or_else(|_| {
            tracing::warn!("the people a search may mean could not be looked up");
            vec![]
        })
    }

    /// The people a search of plain words may mean, as name and address:
    /// contacts, people who wrote, and the senders of the mail found, but
    /// nobody who is blocked. A row may be of another mailbox, which has its
    /// own folders and blocked senders.
    pub fn people_found(&self, account: &str, query: &str, rows: &[Entry]) -> Result<Vec<(String, String)>> {
        let Ok(f) = crate::search::parse(query) else { return Ok(vec![]) };
        let asked = [&f.from, &f.to, &f.cc, &f.bcc, &f.participants].iter().any(|p| !p.is_empty()) || f.to_me;
        if asked || !f.any.is_empty() || f.words.iter().map(|w| w.chars().count()).sum::<usize>() < 2 {
            return Ok(vec![]);
        }
        let config = self.try_config(account)?.unwrap_or(Value::Null);
        let own = crate::pictures::own_addresses_from_config(&config);
        let mut seen = std::collections::HashSet::<String>::new();
        let mut out = vec![];
        let mut add = |name: String, address: String| {
            let plain = crate::avatar::normalize_email(&address);
            if out.len() < PEOPLE && !plain.is_empty() && !own.contains(&plain) && seen.insert(plain) {
                out.push((name, address));
            }
        };
        let senders = self.junk_senders(account)?;
        let left_out =
            |a: &str| own.iter().any(|o| o == a) || senders.sender_is_blocked(crate::junk::RawSender::new(a));
        for (name, address, _) in self.people_like(account, &f.words.join(" "), PEOPLE, &left_out)? {
            add(name, address);
        }
        let mut others = std::collections::HashMap::<&str, Vec<String>>::new();
        for row in rows.iter().filter(|r| !r.suspicious && !r.junk && !is_junk_folder_in_config(&config, &r.folder)) {
            let address = crate::avatar::normalize_email(&row.address);
            if !is_person(&f.words, &row.sender_name, &address) {
                continue;
            }
            let owner = if row.mailbox.is_empty() { account } else { row.mailbox.as_str() };
            if owner != account {
                let own = others.entry(owner).or_insert_with(|| self.own_addresses(owner).unwrap_or_default());
                if own.contains(&address) {
                    continue;
                }
            }
            if !self.is_blocked_sender(owner, &address).unwrap_or(true) {
                add(row.sender_name.clone(), row.address.clone());
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
