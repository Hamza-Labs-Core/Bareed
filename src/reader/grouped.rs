//! Search results and the inboxes together, as conversations like those of a
//! folder. A conversation's row stands for its results in one folder of one
//! mailbox, so whatever is done to it is done to messages of that folder.
use super::search::{self, Ask, MARK};
use crate::store::{Account, Cursor, Entry, Missing, Start, Store, PAGE};
use crate::Result;

/// What is wanted of the list, over what is read already.
pub struct Wanted<'a> {
    /// The rows read before, when the list goes on from them.
    pub prefix: Vec<Entry>,
    pub after: Option<Cursor>,
    pub pages: usize,
    /// Read on until a row is as old as this day.
    pub day: Option<chrono::NaiveDate>,
    /// The conversation whose messages are listed too, by its `group`.
    pub expanded: &'a str,
}

fn owner_and_id<'a>(row: &'a Entry, account: &'a str) -> (&'a str, &'a str) {
    if row.mailbox.is_empty() {
        (account, row.id.as_str())
    } else {
        (row.mailbox.as_str(), search::message_id(&row.id))
    }
}

/// Names a conversation in one folder of one mailbox. The same conversation
/// in another folder, or in another mailbox, is another row.
pub fn group(account: &str, folder: &str, tag: &str) -> String {
    format!("{account}\u{1}{folder}\u{1}{tag}")
}

impl Entry {
    /// What tells this row's conversation from the others of its list, and
    /// what says that it is expanded.
    pub fn group_key(&self) -> &str {
        if self.group.is_empty() {
            &self.conversation
        } else {
            &self.group
        }
    }
}

fn merge(row: &mut Entry, more: &Entry) {
    row.count += 1;
    row.members.push(more.id.clone());
    row.unread_count += usize::from(more.unread);
    row.unread |= more.unread;
    row.flagged |= more.flagged;
    row.pinned |= more.pinned;
    row.attach |= more.attach;
    row.importance = row.importance.max(more.importance);
    row.size = row.size.saturating_add(more.size);
    row.suspicious |= more.suspicious;
    row.verdict_known &= more.verdict_known;
    row.authorship = row.authorship.merge_conservative(more.authorship);
    let same = |a: &str, b: &str| {
        crate::junk::normalize_address(a)
            .is_some_and(|a| Some(a) == crate::junk::normalize_address(b))
    };
    row.mixed_senders |= !same(&row.address, &more.address);
    if !more.sender_name.is_empty() && !row.subtitle.ends_with('…') {
        let names: Vec<&str> = row.subtitle.split("; ").collect();
        if !names.contains(&more.sender_name.as_str()) {
            row.subtitle = if names.len() < 3 {
                format!("{}; {}", row.subtitle, more.sender_name)
            } else {
                format!("{}; …", row.subtitle)
            };
        }
    }
    for c in &more.categories {
        if !row
            .categories
            .iter()
            .any(|seen| crate::categories::same_name(seen, c))
        {
            row.categories.push(c.clone());
        }
    }
}

/// Puts `m` under its conversation's row. False when it starts a row.
fn joins(rows: &mut Vec<Entry>, m: &Entry, expanded: &str) -> bool {
    let Some(at) = rows.iter().position(|r| !r.child && r.group == m.group) else {
        return false;
    };
    // Read again after mail moved between two pages.
    if rows[at].members.contains(&m.id) {
        return true;
    }
    if m.group == expanded {
        let child = |e: &Entry| Entry {
            child: true,
            count: 1,
            unread_count: 0,
            members: vec![],
            ..e.clone()
        };
        let under = rows[at + 1..].iter().take_while(|r| r.child).count();
        if under == 0 {
            // The row still is its first message alone.
            let first = child(&rows[at]);
            rows.insert(at + 1, first);
        }
        rows.insert(at + 1 + under.max(1), child(m));
    }
    merge(&mut rows[at], m);
    true
}

pub fn mail(
    store: &Store,
    accounts: &[Account],
    ask: &Ask,
    wanted: Wanted,
    cancelled: &dyn Fn() -> bool,
) -> Result<(Vec<Entry>, Missing)> {
    let mut rows = wanted.prefix;
    let mut tops = rows.iter().filter(|r| !r.child).count();
    let mut target = tops + PAGE * wanted.pages.max(1);
    let mut after = wanted.after;
    let (mut missing, mut read) = (Missing::default(), 0usize);
    'pages: loop {
        let start = match &after {
            Some(cursor) => Start::After(cursor),
            None => Start::Page(ask.page),
        };
        let (batch, why) = search::mail(store, accounts, ask, start, cancelled)?;
        missing = missing.with(why);
        let last = batch.len() <= PAGE;
        for mut m in batch.into_iter().take(PAGE) {
            if cancelled() {
                break 'pages;
            }
            read += 1;
            let cursor = m.cursor.clone();
            let (owner, id) = owner_and_id(&m, ask.account);
            let (tag, folder) = store.conversation_place(owner, id)?;
            m.group = group(owner, &folder, &tag);
            m.conversation = tag;
            m.count = 1;
            m.unread_count = usize::from(m.unread);
            m.members = vec![m.id.clone()];
            if !joins(&mut rows, &m, wanted.expanded) {
                if tops >= target {
                    let seeking = wanted.day.is_some_and(|day| {
                        !rows
                            .iter()
                            .any(|e| crate::workspace::long_lists::reaches(e, day))
                    });
                    if !seeking {
                        // One row more tells that there is a next page, which
                        // starts after the last message read before it.
                        if let Some(row) = rows.last_mut() {
                            row.cursor = after;
                        }
                        rows.push(m);
                        break 'pages;
                    }
                    target += PAGE;
                }
                tops += 1;
                rows.push(m);
            }
            after = cursor;
        }
        if last || after.is_none() {
            break;
        }
    }
    tracing::debug!(
        messages = read,
        rows = rows.len(),
        everywhere = rows.iter().any(|r| r.id.starts_with(MARK)),
        "Grouped results into conversations"
    );
    Ok((rows, missing))
}
