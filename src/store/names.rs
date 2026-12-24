//! People and file names in a search of plain words: the older index entries
//! that lack them, and the people shown above the mail found.
use super::*;

/// The people shown above the mail found.
const PEOPLE: usize = 3;

/// Recipients kept as `Name address, Name address`, without the mailbox's own
/// addresses: those are on nearly all of its mail. Both are normalized.
pub(super) fn others(recipients: &str, own: &[String]) -> String {
    let mine = |one: &&str| one.trim().rsplit(char::is_whitespace).next().is_some_and(|a| own.iter().any(|o| o == a));
    recipients.split(", ").filter(|one| !mine(one)).collect::<Vec<_>>().join(", ")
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

    /// The people a search of plain words may mean, as name and address:
    /// contacts, people who wrote, and the senders of the mail found.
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
        for row in rows.iter().filter(|r| !r.suspicious && !is_junk_folder_in_config(&config, &r.folder)) {
            let address = crate::avatar::normalize_email(&row.address);
            if is_person(&f.words, &row.sender_name, &address) && !self.is_blocked_sender(account, &address).unwrap_or(false) {
                add(row.sender_name.clone(), row.address.clone());
            }
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests;
