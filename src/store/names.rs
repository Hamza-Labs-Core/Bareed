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
        self.index_bodies_resilient(&batch)?;
        let mut left = self.nameless.lock().unwrap_or_else(|e| e.into_inner());
        let more = left.len() - batch.len();
        left.truncate(more);
        if more == 0 {
            self.revision.fetch_add(1, Ordering::Release);
        }
        Ok(more > 0)
    }

    /// The summaries of the newest mail in `folders`, each message once.
    pub(super) fn newest_briefs(&self, account: &str, folders: &[String], limit: usize) -> Result<Vec<Value>> {
        use std::{cmp::Reverse, collections::BinaryHeap};
        let mut lists: Vec<_> = folders.iter().map(|f| self.rows(key(&["list", account, f]))).collect();
        let (mut heads, mut seen, mut out) = (BinaryHeap::new(), std::collections::HashSet::new(), vec![]);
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
                out.push(self.unpack(&brief)?);
                if out.len() == limit {
                    break;
                }
            }
        }
        Ok(out)
    }

    /// The people a search of plain words may mean, as name and address:
    /// contacts, people who wrote, and the senders of the mail found. A row
    /// may be of another mailbox, which has its own folders and blocked senders.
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
        for (name, address, _) in self.autocomplete_people_with_eligibility(account, &f.words.join(" "), PEOPLE + own.len())? {
            add(name, address);
        }
        let mut others = std::collections::HashMap::<&str, Vec<String>>::new();
        for row in rows.iter().filter(|r| !r.suspicious && !is_junk_folder_in_config(&config, &r.folder)) {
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
