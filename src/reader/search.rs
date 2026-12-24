//! Mail searches: where they look, and the results of several mailboxes as
//! one list.
use crate::search::Reach;
use crate::store::{Account, Entry, Missing, Scope, Start, Store, PAGE};
use crate::Result;

/// Never in a message ID. A result of another mailbox has an ID with it, which
/// no message has: an action that reached such a row would find nothing.
const MARK: char = '\u{1}';

pub struct Ask<'a> {
    /// The mailbox and folder shown.
    pub account: &'a str,
    pub folder: &'a str,
    pub query: &'a str,
    pub label: bool,
    pub reach: Reach,
    pub page: usize,
    pub sort: crate::list_sort::MailSort,
}

/// The message ID behind the row ID of a result in another mailbox.
pub fn message_id(row: &str) -> &str {
    row.rsplit(MARK).next().unwrap_or(row)
}

/// The results, and why some may be missing.
pub fn mail(
    store: &Store,
    accounts: &[Account],
    ask: &Ask,
    start: Start,
    cancelled: &dyn Fn() -> bool,
) -> Result<(Vec<Entry>, Missing)> {
    let filter = crate::search::parse(ask.query)?;
    let no_folder = || crate::i18n::tr1("There is no folder named \"{}\".", &filter.folder.as_deref().unwrap_or(""));
    if ask.reach != Reach::Everywhere {
        return Ok(one(store, accounts, ask.account, ask, &filter, start, ask.page, ask.sort, cancelled)?.ok_or_else(no_folder)?);
    }
    // Each mailbox gives its page after the same place in the order of dates,
    // so the first of them together are the page of the whole.
    let mut after = match start {
        Start::After(cursor) => Some(cursor.clone()),
        Start::Page(_) => None,
    };
    let mut skip = if after.is_some() { 0 } else { ask.page };
    loop {
        let (mut all, mut missing, mut found) = (vec![], Missing::default(), false);
        for a in accounts {
            if cancelled() {
                return Ok((vec![], Missing::default()));
            }
            let start = after.as_ref().map_or(Start::Page(0), Start::After);
            let Some((mut rows, partial)) = one(store, accounts, &a.id, ask, &filter, start, 0, Default::default(), cancelled)? else {
                continue;
            };
            found = true;
            missing = missing.with(partial);
            for row in &mut rows {
                row.preview = crate::i18n::tr_fmt("{} · {}", &[&crate::bidi::safe_address(&a.email), &row.preview]);
                if a.id != ask.account {
                    row.mailbox = a.id.clone();
                    row.id = format!("{MARK}{}{MARK}{}", a.id, row.id);
                    row.folder.clear();
                    // Pictures and logos of senders follow the mailbox shown.
                    row.verdict_known = false;
                }
            }
            all.append(&mut rows);
        }
        if !found && !accounts.is_empty() {
            return Err(no_folder().into());
        }
        all.sort_by(|x, y| x.cursor.cmp(&y.cursor));
        all.truncate(PAGE + 1);
        if skip == 0 || all.len() <= PAGE {
            return Ok((if skip == 0 { all } else { vec![] }, missing));
        }
        skip -= 1;
        after = all[PAGE - 1].cursor.clone();
    }
}

/// One mailbox's results; None when it has no folder of the name asked for.
#[allow(clippy::too_many_arguments)]
fn one(
    store: &Store,
    accounts: &[Account],
    account: &str,
    ask: &Ask,
    filter: &crate::search::Filter,
    start: Start,
    page: usize,
    sort: crate::list_sort::MailSort,
    cancelled: &dyn Fn() -> bool,
) -> Result<Option<(Vec<Entry>, Missing)>> {
    let mailbox = accounts.iter().find(|a| a.id == account);
    let mut filter = filter.clone();
    let own: Vec<String> = store.own_addresses(account)?.iter().map(|a| crate::search::normalize(a)).collect();
    filter.sent_from(&own);
    let Some((scope, named)) = place(store, mailbox, account, ask, &filter)? else { return Ok(None) };
    let (mut rows, missing) = store.search_mail_sorted(account, &scope, &filter, start, page, sort, cancelled)?;
    // What is still on the server only is missing, too.
    let partial = !unfinished_in(store, account, &scope)?.is_empty();
    let server = partial && mailbox.is_some_and(|a| crate::jobs::server_search::searchable(&a.provider));
    let missing = missing.with(Missing { partial, server, ..Default::default() });
    if let Some(folder) = named {
        for row in rows.iter_mut().filter(|r| r.folder.is_empty()) {
            row.folder = folder.clone();
        }
    }
    if ask.reach != Reach::Folder {
        // Name each result's folder in a search of several.
        let names = mailbox.map(|a| a.folders.as_slice()).unwrap_or_default();
        for row in rows.iter_mut().filter(|r| !r.folder.is_empty()) {
            let name = match names.iter().find(|f| f.0 == row.folder) {
                Some(f) => crate::i18n::format_folder_name(&f.0, &f.1, &f.2),
                // Waiting for the server's Snoozed folder.
                None if row.folder == "@snoozed" => crate::i18n::tr("Snoozed").to_owned(),
                None => row.folder.clone(),
            };
            row.preview = crate::i18n::tr2("In {} · {}", &crate::bidi::safe_identity(&name), &row.preview);
        }
    }
    Ok(Some((rows, missing)))
}

/// Where a search looks in a mailbox, and the folder when the query names it;
/// None when the mailbox has no folder of that name.
fn place(
    store: &Store,
    mailbox: Option<&Account>,
    account: &str,
    ask: &Ask,
    filter: &crate::search::Filter,
) -> Result<Option<(Scope, Option<String>)>> {
    // A folder named in the query is searched whatever is shown.
    let named = match &filter.folder {
        Some(name) => match mailbox.and_then(|a| crate::search::folder_named(&a.folders, name)) {
            Some(id) => Some(id.to_owned()),
            None => return Ok(None),
        },
        None => None,
    };
    let shown = ask.folder.to_owned();
    let scope = match (&named, ask.reach) {
        (Some(folder), _) => Scope::Folder(folder.clone()),
        (None, Reach::Mailbox | Reach::Everywhere) => Scope::All,
        (None, Reach::Below) if ask.label => {
            let config = store.config(account)?;
            let is_label = |id: &String| {
                *id == shown || config["folders"].as_array().into_iter().flatten().any(|f| f["id"] == **id && f["role"] == "label")
            };
            Scope::Labels(crate::rules::folder_and_below(&config, &shown).into_iter().filter(is_label).collect())
        }
        (None, _) if ask.label => Scope::Label(shown),
        // Views such as Starred have no folders under them.
        (None, Reach::Below) if !shown.starts_with('@') => {
            Scope::Folders(crate::rules::folder_and_below(&store.config(account)?, &shown))
        }
        (None, _) => Scope::Folder(shown),
    };
    Ok(Some((scope, named)))
}

/// The folders of a scope that are not downloaded whole. A label and a view
/// such as Starred show mail of any folder.
fn unfinished_in(store: &Store, account: &str, scope: &Scope) -> Result<Vec<String>> {
    let mut left = store.unfinished_folders(account)?;
    match scope {
        Scope::Folder(id) if !id.starts_with('@') => left.retain(|f| f == id),
        Scope::Folders(ids) => left.retain(|f| ids.contains(f)),
        _ => {}
    }
    Ok(left)
}

/// The folders a search has to look for on the server.
pub fn unfinished(store: &Store, accounts: &[Account], account: &str, ask: &Ask) -> Result<Vec<String>> {
    let filter = crate::search::parse(ask.query)?;
    let mailbox = accounts.iter().find(|a| a.id == account);
    match place(store, mailbox, account, ask, &filter)? {
        Some((scope, _)) => unfinished_in(store, account, &scope),
        None => Ok(vec![]),
    }
}
