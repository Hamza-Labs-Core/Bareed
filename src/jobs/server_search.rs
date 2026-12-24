//! Looks on the mail server for mail that is not downloaded yet, when the
//! reader asks for it, and downloads the one message they open.
use super::*;
use crate::message_view::Cancellation;
use crate::reader::search::{unfinished, Ask};
use std::collections::BTreeMap;
use std::sync::atomic::{AtomicU64, Ordering};

/// A search on the server that is still of use: its results are on screen or
/// on their way.
struct Search {
    /// The store's place, the mailbox and the message, of each result.
    hits: Vec<(std::path::PathBuf, String, String)>,
    /// Those downloaded since.
    here: Vec<(String, String)>,
}
static NEXT: AtomicU64 = AtomicU64::new(1);
static SEARCHES: Mutex<BTreeMap<u64, Search>> = Mutex::new(BTreeMap::new());

/// What asks a mail server for one mailbox: a search, or the download of a
/// message. Removing the mailbox ends it.
struct Work {
    number: u64,
    root: std::path::PathBuf,
    account: String,
    /// The search it belongs to; 0 for none.
    search: u64,
    stop: Cancellation,
}
static WORK: Mutex<Vec<Work>> = Mutex::new(Vec::new());
fn work() -> std::sync::MutexGuard<'static, Vec<Work>> {
    WORK.lock().unwrap_or_else(|e| e.into_inner())
}
/// On the list for as long as it lives. It has to outlive the mailbox's lock:
/// what is off the list no longer holds that.
struct Listed {
    number: u64,
    stop: Cancellation,
}
impl Listed {
    fn new(s: &Store, account: &str, search: u64) -> Self {
        let (number, stop) = (NEXT.fetch_add(1, Ordering::Relaxed), Cancellation::default());
        work().push(Work { number, root: s.root.clone(), account: account.to_owned(), search, stop: stop.clone() });
        Self { number, stop }
    }
}
impl Drop for Listed {
    fn drop(&mut self) {
        work().retain(|w| w.number != self.number);
    }
}

/// Ends what still asks the server for a mailbox that is being removed, and
/// says whether there was any: it lets go of the mailbox in a moment.
pub(super) fn end_for(s: &Store, account: &str) -> bool {
    let work = work();
    let mut mine = work.iter().filter(|w| w.root == s.root && w.account == account).peekable();
    let any = mine.peek().is_some();
    mine.for_each(|w| w.stop.cancel());
    any
}

fn searches() -> std::sync::MutexGuard<'static, BTreeMap<u64, Search>> {
    SEARCHES.lock().unwrap_or_else(|e| e.into_inner())
}

/// Announces a search and gives it its number.
pub fn begin() -> u64 {
    let token = NEXT.fetch_add(1, Ordering::Relaxed);
    searches().insert(token, Search { hits: vec![], here: vec![] });
    token
}

/// Ends a search nobody waits for any more, and forgets its results.
pub fn stop(token: u64) {
    // First off the list of searches, so that none of its work starts now.
    if searches().remove(&token).is_some() {
        work().iter().filter(|w| w.search == token).for_each(|w| w.stop.cancel());
    }
}

/// Notes which results of searches on the server have been downloaded since.
pub fn look_again(s: &Store) -> Result<()> {
    let waiting: Vec<(u64, String, String)> = searches()
        .iter()
        .flat_map(|(token, search)| search.hits.iter().map(move |hit| (token, hit)))
        .filter(|(_, hit)| hit.0 == s.root)
        .map(|(token, hit)| (*token, hit.1.clone(), hit.2.clone()))
        .collect();
    for (token, account, remote) in waiting {
        if s.remote_id(&account, &remote)?.is_some() {
            if let Some(search) = searches().get_mut(&token) {
                search.hits.retain(|hit| (&hit.1, &hit.2) != (&account, &remote));
                search.here.push((account, remote));
            }
        }
    }
    Ok(())
}

/// The results of a search that are on this computer by now.
pub fn downloaded(token: u64) -> Vec<(String, String)> {
    searches().get(&token).map(|search| search.here.clone()).unwrap_or_default()
}

/// Searches the mailboxes of the request, each only in its folders that are
/// not downloaded whole. A mailbox that fails says why, and the others count.
pub fn search(s: &Store, req: &Value) -> Result<Value> {
    let token = req["token"].as_u64().unwrap_or_default();
    // Stopped before its turn came.
    if !searches().contains_key(&token) {
        return Ok(json!({"token":token}));
    }
    let accounts: Vec<&str> = req["accounts"].as_array().into_iter().flatten().filter_map(Value::as_str).collect();
    let refresh = REFRESH_WORKER.get();
    let one = &|account: &str| -> Value {
        set_refresh_worker(refresh);
        let listed = Listed::new(s, account, token);
        if !searches().contains_key(&token) {
            listed.stop.cancel();
        }
        match mailbox(s, account, req, &listed.stop) {
            Ok(found) => found,
            // The mailbox is being removed, or nobody waits any more.
            Err(_) if listed.stop.check().is_err() => json!({"account":account,"hits":[]}),
            Err(e) => json!({"account":account,"error":e.to_string(),"offline":e.is::<Offline>()}),
        }
    };
    let found: Vec<Value> = match accounts.as_slice() {
        [account] => vec![one(account)],
        // Each waits for a server of its own.
        accounts => std::thread::scope(|scope| {
            let running: Vec<_> = accounts.iter().map(|account| (account, scope.spawn(move || one(account)))).collect();
            running
                .into_iter()
                .map(|(account, run)| {
                    run.join().unwrap_or_else(|_| {
                        json!({"account":account,"error":crate::i18n::tr("Background task failed unexpectedly.")})
                    })
                })
                .collect()
        }),
    };
    if let Some(search) = searches().get_mut(&token) {
        search.hits = found
            .iter()
            .flat_map(|one| one["hits"].as_array().into_iter().flatten().map(move |hit| (val(one, "/account"), val(hit, "/remote"))))
            .map(|(account, remote)| (s.root.clone(), account, remote))
            .collect();
    }
    Ok(json!({"token":token,"found":found}))
}

fn mailbox(s: &Store, account: &str, req: &Value, stop: &Cancellation) -> Result<Value> {
    let lock = lifecycle(&format!("{}\0{account}", s.root.display()));
    let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
    let nothing = json!({"account":account,"hits":[]});
    // The mailbox may have been removed since.
    let Some(config) = s.try_config(account)? else { return Ok(nothing) };
    let query = val(req, "/query");
    let ask = Ask {
        account,
        folder: &val(req, "/folder"),
        query: &query,
        label: req["label"] == true,
        reach: crate::search::reach(&val(req, "/scope"), &query),
        page: 0,
        sort: Default::default(),
    };
    let folders = unfinished(s, &s.accounts()?, account, &ask)?;
    if folders.is_empty() || !searchable(&val(&config, "/provider")) {
        return Ok(nothing);
    }
    let own: Vec<String> = s.own_addresses(account)?.iter().map(|a| crate::search::normalize(a)).collect();
    let mut transport = Transport::open(s, &config, json!({"op":"server-search","query":query,"own":own,"folders":folders}))?;
    loop {
        let event = checked(transport.read_cancelable(Some(stop))?)?;
        let missing = |remote: &str| -> Result<bool> { Ok(s.remote_id(account, remote)?.is_none()) };
        if let Some(found) = event["found"].as_array() {
            let mut new = vec![];
            for remote in found.iter().filter_map(Value::as_str) {
                if missing(remote)? {
                    new.push(remote);
                }
            }
            transport.write(&json!(new))?;
            continue;
        }
        let mut hits = vec![];
        for hit in event["hits"].as_array().ok_or(crate::i18n::tr("Missing provider output"))? {
            if missing(&required(hit, "/remote")?)? {
                hits.push(hit.clone());
            }
        }
        return Ok(json!({"account":account,"hits":hits,"more":event["more"],"partly":event["partly"]}));
    }
}

/// Whether a provider's server can search. Proton's has only mail it can't read.
pub fn searchable(provider: &str) -> bool {
    matches!(provider, "outlook" | "imap" | "proton")
}

/// Downloads one result and keeps it like a sync does. Answers with its ID.
/// Removing the mailbox ends it.
pub fn open(s: &Store, account: &str, req: &Value) -> Result<Value> {
    let listed = Listed::new(s, account, 0);
    let lock = lifecycle(&format!("{}\0{account}", s.root.display()));
    let _shared = lock.read().unwrap_or_else(|e| e.into_inner());
    let gone = || crate::store::terminal_err(crate::i18n::tr("Account not found"));
    if s.try_config(account)?.is_none() {
        return Err(gone());
    }
    download(s, account, req, &listed.stop).map_err(|e| if listed.stop.check().is_err() { gone() } else { e })
}

fn download(s: &Store, account: &str, req: &Value, stop: &Cancellation) -> Result<Value> {
    let remote = required(req, "/remote")?;
    let answer = |id: String| json!({"account":account,"remote":remote,"opened":id});
    // Downloaded since the search.
    if let Some(id) = s.remote_id(account, &remote)? {
        return Ok(answer(id));
    }
    let config = s.config(account)?;
    let cursors = s.cursors_with_scan_gens(account)?.0;
    let cursor = &cursors[val(req, "/folder")];
    let mut transport = Transport::open(s, &config, json!({"op":"server-open","remote":remote,"cursor":cursor}))?;
    let mut event = checked(transport.read_cancelable(Some(stop))?)?;
    drop(transport);
    let msg = event.get_mut("message").ok_or(crate::i18n::tr("Message source is unavailable."))?;
    let folder = required(msg, "/folder")?;
    let role = config["folders"].as_array().into_iter().flatten().find(|f| f["id"] == *folder).map(|f| val(f, "/role"));
    let labels = label_folder_ids(&config["folders"]);
    if config["provider"] == "proton" {
        msg["categories"] = s.bridge_categories(account, &labels, &required(msg, "/bridgeKey")?)?;
    }
    let meta = s.sync_meta(account);
    let remote_now = required(msg, "/remote")?;
    let inbox = role.as_deref() == Some("inbox");
    let id = if inbox {
        let (rules, junk) = (s.rules(account)?, s.junk_folder(account)?);
        s.merge_incoming_synced(account, &remote_now, msg, &rules, junk.as_deref(), &labels, &meta)?
    } else {
        s.merge_synced(account, &remote_now, msg, &[], &labels, &meta)?
    };
    // A sync now going through this folder has seen it, too: it is not one
    // the server no longer has.
    s.mark_seen(account, &folder, std::slice::from_ref(&id))?;
    // The next sync finds this message known, so what it does for new mail
    // is done here.
    if inbox && !cursor.is_null() {
        let sent = send_for_rules(s, account, std::slice::from_ref(&id), SendFor::Folder(Some(&folder)), Utc::now(), false, false);
        if let Err(e) = sent {
            tracing::warn!(account, error = %e, "rule send execution failed after opening a message from the server");
        }
    }
    Ok(answer(id))
}

#[cfg(test)]
mod tests;
