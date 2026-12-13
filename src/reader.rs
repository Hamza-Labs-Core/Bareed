use crate::{
    store::{Account, Entry, Store},
    Desktop, Result,
};
use serde_json::Value;
use std::sync::{
    atomic::{AtomicU64, Ordering},
    mpsc::{self, SyncSender},
    Arc, Mutex,
};

pub enum Query {
    List {
        account: String,
        kind: String,
        folder: String,
        query: String,
        page: usize,
        label: bool,
        /// Group the folder into conversations (Show as conversations).
        conversations: bool,
        /// The conversation whose messages are listed under it.
        expanded: String,
        /// Search every folder, not only `folder` (the search scope).
        all_folders: bool,
        /// Where the page starts: after this row of the page before; None
        /// reads `page` by number.
        after: Option<crate::store::Cursor>,
    },
    Detail {
        account: String,
        kind: String,
        id: String,
        index: usize,
        part: usize,
        /// The conversation to list with the message; empty for none.
        thread: String,
    },
    Month {
        account: String,
        anchor: chrono::NaiveDate,
        query: String,
    },
}
pub enum Data {
    List(Vec<Entry>, Vec<Account>),
    Detail(usize, Value),
    Month(String, crate::calendar::Month, Vec<Account>),
}
/// Reads come in two lanes, each with its own generation and thread: lists
/// (and the calendar's month) and details. A newer request in a lane
/// supersedes and cancels the older one. A list request also supersedes any
/// detail, since the rows it will show are new; a detail request never
/// cancels a list, so moving through the list while a search runs leaves
/// the search running, and a slow search never holds up the reading pane.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    List,
    Detail,
}
impl Query {
    pub fn lane(&self) -> Lane {
        match self {
            Query::Detail { .. } => Lane::Detail,
            Query::List { .. } | Query::Month { .. } => Lane::List,
        }
    }
}
/// The newest request of each lane.
#[derive(Debug, Default)]
pub struct Generations {
    list: AtomicU64,
    detail: AtomicU64,
}
impl Generations {
    /// The generation of a new request in `lane`, superseding older ones.
    pub fn next(&self, lane: Lane) -> u64 {
        let detail = self.detail.fetch_add(1, Ordering::AcqRel) + 1;
        match lane {
            Lane::Detail => detail,
            Lane::List => self.list.fetch_add(1, Ordering::AcqRel) + 1,
        }
    }
    /// Whether `generation` is still the newest request of `lane`.
    pub fn current(&self, lane: Lane, generation: u64) -> bool {
        let now = match lane {
            Lane::List => &self.list,
            Lane::Detail => &self.detail,
        };
        now.load(Ordering::Acquire) == generation
    }
}
struct Slot {
    latest: Mutex<Option<(u64, Query)>>,
    wake: SyncSender<()>,
}
pub struct Reader {
    generations: Arc<Generations>,
    list: Arc<Slot>,
    detail: Arc<Slot>,
}
impl Reader {
    pub fn new(store: Arc<Store>, ui: slint::Weak<Desktop>) -> Self {
        let generations = Arc::new(Generations::default());
        let lane = |lane: Lane| {
            let (wake, rx) = mpsc::sync_channel(1);
            let slot = Arc::new(Slot { latest: Mutex::new(None), wake });
            let (requests, current, store, ui) = (slot.clone(), generations.clone(), store.clone(), ui.clone());
            std::thread::spawn(move || {
                while rx.recv().is_ok() {
                    let job = requests.latest.lock().unwrap().take();
                    let Some((generation, request)) = job else { continue };
                    let result = read(&store, request, || !current.current(lane, generation)).map_err(|e| e.to_string());
                    if !current.current(lane, generation) {
                        continue;
                    }
                    let current = current.clone();
                    let _ = ui.upgrade_in_event_loop(move |ui| {
                        // A dialog keeps the view as it is; the workspace asks
                        // again for a read it still waits on (see `Loading`).
                        if !current.current(lane, generation) {
                            return;
                        }
                        if !ui.get_form().is_empty() {
                            crate::with_state(|w| w.read_dropped(lane, generation));
                            return;
                        }
                        crate::with_state(|w| {
                            let shown = match (lane, result) {
                                (_, Ok(Data::List(entries, accounts))) => w.present_list(generation, entries, accounts, &ui),
                                (_, Ok(Data::Month(account, month, accounts))) => {
                                    w.present_month(&account, month, accounts, &ui).map(|()| w.list_arrived(generation, &ui))
                                }
                                (_, Ok(Data::Detail(i, value))) => w.detail_arrived(generation, i, value, &ui),
                                (Lane::List, Err(error)) => {
                                    w.list_failed(generation, error, &ui);
                                    Ok(())
                                }
                                (Lane::Detail, Err(error)) => {
                                    w.detail_failed(generation, &ui);
                                    ui.set_status(error.into());
                                    Ok(())
                                }
                            };
                            if let Err(e) = shown {
                                ui.set_status(e.to_string().into());
                            }
                        });
                    });
                }
            });
            slot
        };
        let (list, detail) = (lane(Lane::List), lane(Lane::Detail));
        Self { generations, list, detail }
    }
    /// Asks for a read; returns its generation, which the answer carries
    /// back to the workspace.
    pub fn request(&self, q: Query) -> u64 {
        let lane = q.lane();
        let token = self.generations.next(lane);
        let slot = if lane == Lane::List { &self.list } else { &self.detail };
        *slot.latest.lock().unwrap() = Some((token, q));
        let _ = slot.wake.try_send(());
        token
    }
}
fn read(store: &Store, q: Query, cancelled: impl Fn() -> bool) -> Result<Data> {
    match q {
        Query::Month {
            account,
            anchor,
            query,
        } => Ok(Data::Month(
            account.clone(),
            store.month(&account, anchor, &query, &cancelled)?,
            store.accounts()?,
        )),
        Query::Detail {
            account,
            kind,
            id,
            index,
            part,
            thread,
        } => {
            let mut record = store.record(&account, &kind, &id)?;
            if kind == "Mail" && !thread.is_empty() {
                record["thread"] = Value::Array(store.thread(&account, &thread)?);
            }
            if kind == "Mail" || kind == "drafts" {
                if let Some(fields) = record.as_object_mut() {
                    // The UI thread gets names and sizes; the files stay in the store.
                    let files = fields.remove("attachments");
                    let loaded = files.as_ref().is_some_and(Value::is_array);
                    fields.insert("attachmentsCached".into(), Value::Bool(loaded));
                    let list = files.map(|f| crate::attachments::summary(&f)).unwrap_or_else(|| Value::Array(vec![]));
                    fields.insert("attachmentList".into(), list);
                    // Formatting is worked out here, off the UI thread. A very long
                    // message stays plain text, read a page at a time.
                    let html = fields.remove("html");
                    if let Some(html) = html.as_ref().and_then(Value::as_str).filter(|h| part == 0 && !h.trim().is_empty()) {
                        if let Some(rich) = crate::rich::markdown(html) {
                            fields.insert("richBody".into(), Value::String(rich));
                        }
                    }
                }
                let path = if kind == "Mail" {
                    "/body/content"
                } else {
                    "/body"
                };
                if let Some(body) = record.pointer_mut(path) {
                    if let Some(text) = body.as_str() {
                        let mut chars = text.chars().skip(part.saturating_mul(8192));
                        let page: String = chars.by_ref().take(8192).collect();
                        let more = chars.next().is_some();
                        *body = Value::String(page);
                        record["moreText"] = Value::Bool(more);
                        record["textPart"] = part.into();
                    }
                }
            }
            Ok(Data::Detail(index, record))
        }
        Query::List {
            account,
            kind,
            folder,
            query,
            page,
            label,
            conversations,
            expanded,
            all_folders,
            after,
        } => {
            let start = match &after {
                Some(cursor) => crate::store::Start::After(cursor),
                None => crate::store::Start::Page(page),
            };
            let accounts = store.accounts()?;
            let rows = match kind.as_str() {
                "Settings" | "none" => vec![],
                "Accounts" => accounts
                    .iter()
                    .filter(|a| a.email.to_lowercase().contains(&query.to_lowercase()))
                    .map(|a| Entry {
                        id: a.id.clone(),
                        title: a.email.clone(),
                        subtitle: a.provider.clone(),
                        ..Default::default()
                    })
                    .collect(),
                // Search, Starred and labels list single messages.
                "Mail"
                    if conversations
                        && query.trim().is_empty()
                        && folder != "@star"
                        && !label
                        && store.conversations_ready()? =>
                {
                    store.conversations(&account, &folder, page, &expanded, &cancelled)?
                }
                // A search: filters like Outlook's, in this folder or all of them.
                "Mail" if !query.trim().is_empty() => {
                    let filter = crate::search::parse(&query)?;
                    let scope = if all_folders {
                        crate::store::Scope::All
                    } else if label {
                        crate::store::Scope::Label(folder.clone())
                    } else {
                        crate::store::Scope::Folder(folder.clone())
                    };
                    let mut rows = store.search_mail(&account, &scope, &filter, start, &cancelled)?;
                    // Name each result's folder in a search of all of them.
                    let names = accounts.iter().find(|a| a.id == account).map(|a| a.folders.clone()).unwrap_or_default();
                    for row in rows.iter_mut().filter(|r| !r.folder.is_empty()) {
                        let name = names.iter().find(|f| f.0 == row.folder).map_or(row.folder.as_str(), |f| f.1.as_str());
                        row.preview = format!("In {name} · {}", row.preview);
                    }
                    rows
                }
                "Mail" => store.mail_from(
                    &account,
                    &folder,
                    &query,
                    start,
                    folder == "@star",
                    label,
                    &cancelled,
                )?,
                k => store.items(&account, k, &query, page, &cancelled)?,
            };
            Ok(Data::List(rows, accounts))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn moving_through_the_list_never_cancels_a_search() {
        let g = Generations::default();
        let search = g.next(Lane::List);
        let first = g.next(Lane::Detail);
        let second = g.next(Lane::Detail);
        assert!(g.current(Lane::List, search), "details leave the search running");
        assert!(!g.current(Lane::Detail, first) && g.current(Lane::Detail, second), "a newer detail supersedes");
        // A new list (another folder, query or page) supersedes both lanes:
        // a detail asked for the old rows is never shown over the new ones.
        let refreshed = g.next(Lane::List);
        assert!(!g.current(Lane::List, search) && g.current(Lane::List, refreshed));
        assert!(!g.current(Lane::Detail, second));
        let detail = g.next(Lane::Detail);
        assert!(g.current(Lane::Detail, detail) && g.current(Lane::List, refreshed));
    }
}
