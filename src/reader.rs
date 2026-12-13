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
    List(Vec<Entry>, Vec<Account>, Vec<crate::categories::Category>),
    Detail(usize, Value),
    Month(String, crate::calendar::Month, Vec<Account>, Vec<crate::categories::Category>),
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
/// A lane's newest request, shared with the lane's thread. Only the
/// `Reader` holds the sender that wakes the thread: dropping the `Reader`
/// disconnects the channel, so the thread ends (after any read it is
/// running) and lets go of the store.
type Latest = Arc<Mutex<Option<(u64, Query)>>>;
struct Slot {
    latest: Latest,
    wake: SyncSender<()>,
}
pub struct Reader {
    generations: Arc<Generations>,
    list: Slot,
    detail: Slot,
    /// The lanes' threads, joined only by tests: the UI thread never waits
    /// for a read.
    #[cfg_attr(not(test), allow(dead_code))]
    threads: Vec<std::thread::JoinHandle<()>>,
}
impl Drop for Reader {
    /// Cancels the reads running, so the threads end soon after.
    fn drop(&mut self) {
        self.generations.next(Lane::List);
    }
}
impl Reader {
    pub fn new(store: Arc<Store>, ui: slint::Weak<Desktop>) -> Self {
        let generations = Arc::new(Generations::default());
        let mut threads = vec![];
        let mut lane = |lane: Lane| {
            let (wake, rx) = mpsc::sync_channel(1);
            let latest: Latest = Default::default();
            let (requests, current, store, ui) = (latest.clone(), generations.clone(), store.clone(), ui.clone());
            threads.push(std::thread::spawn(move || {
                while rx.recv().is_ok() {
                    let job = requests.lock().unwrap().take();
                    let Some((generation, request)) = job else { continue };
                    let result = read(&store, request, || !current.current(lane, generation)).map_err(|e| e.to_string());
                    if !current.current(lane, generation) {
                        continue;
                    }
                    let current = current.clone();
                    let _ = ui.upgrade_in_event_loop(move |ui| {
                        if current.current(lane, generation) {
                            crate::with_state(|w| answer(w, &ui, lane, generation, result));
                        }
                    });
                }
            }));
            Slot { latest, wake }
        };
        let (list, detail) = (lane(Lane::List), lane(Lane::Detail));
        Self { generations, list, detail, threads }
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
    /// A reader without threads: tests take its requests (`take`) and
    /// answer them as the threads would (`read`, then `answer`).
    #[cfg(test)]
    pub fn manual() -> Self {
        let slot = || Slot { latest: Default::default(), wake: mpsc::sync_channel(1).0 };
        Self { generations: Default::default(), list: slot(), detail: slot(), threads: vec![] }
    }
    /// The newest request of `lane` not yet taken, while it is current.
    #[cfg(test)]
    pub fn take(&self, lane: Lane) -> Option<(u64, Query)> {
        let slot = if lane == Lane::List { &self.list } else { &self.detail };
        slot.latest.lock().unwrap().take().filter(|(generation, _)| self.generations.current(lane, *generation))
    }
    #[cfg(test)]
    pub fn take_threads(&mut self) -> Vec<std::thread::JoinHandle<()>> {
        std::mem::take(&mut self.threads)
    }
}
/// Shows a read's answer, on the UI thread. A dialog keeps the view as it
/// is; the workspace asks again for a read it still waits on (see
/// `Loading`).
pub(crate) fn answer(w: &mut crate::workspace::Workspace, ui: &Desktop, lane: Lane, generation: u64, result: std::result::Result<Data, String>) {
    if !ui.get_form().is_empty() {
        w.read_dropped(lane, generation);
        return;
    }
    let shown = match (lane, result) {
        (_, Ok(Data::List(entries, accounts, local))) => w.present_list(generation, entries, accounts, local, ui),
        (_, Ok(Data::Month(account, month, accounts, local))) => {
            w.present_month(&account, month, accounts, local, ui).map(|()| w.list_arrived(generation, ui))
        }
        (_, Ok(Data::Detail(i, value))) => w.detail_arrived(generation, i, value, ui),
        (Lane::List, Err(error)) => {
            w.list_failed(generation, error, ui);
            Ok(())
        }
        (Lane::Detail, Err(error)) => {
            w.detail_failed(generation, ui);
            ui.set_status(error.into());
            Ok(())
        }
    };
    if let Err(e) = shown {
        ui.set_status(e.to_string().into());
    }
}
pub(crate) fn read(store: &Store, q: Query, cancelled: impl Fn() -> bool) -> Result<Data> {
    match q {
        Query::Month {
            account,
            anchor,
            query,
        } => Ok(Data::Month(
            account.clone(),
            store.month(&account, anchor, &query, &cancelled)?,
            store.accounts()?,
            store.categories(crate::calendar::LOCAL)?,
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
                        let name = match names.iter().find(|f| f.0 == row.folder) {
                            Some(f) => f.1.as_str(),
                            // Waiting for the server's Snoozed folder.
                            None if row.folder == "@snoozed" => "Snoozed",
                            None => row.folder.as_str(),
                        };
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
                "drafts" if folder == "@scheduled" => store.items(&account, "scheduled", &query, page, &cancelled)?,
                k => store.items(&account, k, &query, page, &cancelled)?,
            };
            Ok(Data::List(rows, accounts, store.categories(crate::calendar::LOCAL)?))
        }
    }
}

#[test]
fn resumed_local_rename_refreshes_both_readers_and_modal_state() {
    use crate::{calendar::LOCAL, workspace::Workspace};
    use slint::platform::{software_renderer::{MinimalSoftwareWindow, RepaintBufferType}, Platform, WindowAdapter};
    struct Headless;
    impl Platform for Headless {
        fn create_window_adapter(&self) -> std::result::Result<std::rc::Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer))
        }
    }
    slint::platform::set_platform(Box::new(Headless)).unwrap();
    let ui = Desktop::new().unwrap();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    let (wake, requests) = mpsc::sync_channel(1);
    let mut reader = Reader::manual();
    reader.list.wake = wake;
    let mut w = Workspace::new(reader, vec![]).unwrap();
    let old = store.create_category(LOCAL, "work", "preset0", Some("old")).unwrap();
    w.set_local_categories(vec![old]);
    w.open_category_dialog(false, &ui);
    assert!(!crate::workspace_available(&ui));
    w.start_edit_category("old", &ui);
    w.start_delete_category("old", &ui);
    let (tx, rx) = mpsc::sync_channel(1);
    let queues = crate::WorkQueues { local: tx.clone(), provider: tx.clone(), toggles: tx };
    let request = w.save_category(&ui);
    crate::dispatch(&queues, &mut w, &ui, request);
    let work = rx.try_recv().unwrap();
    assert_eq!(work.request["op"], "categories-rename");
    assert!(ui.get_busy());
    w.close_category_dialog(&ui);
    assert!(!ui.get_busy());
    assert_eq!(w.category_ops.len(), 1);
    w.open_category_dialog(false, &ui);
    assert!(ui.get_busy());
    w.view_version += 1;
    w.form_version += 1;
    assert!(!crate::finish_category_op(&mut w, &ui, LOCAL, "event-categories", false));
    assert!(!crate::category_dialog_ready(&ui));
    assert!(crate::finish_category_op(&mut w, &ui, LOCAL, "categories-rename", true));
    assert!(crate::category_dialog_ready(&ui));
    assert!(requests.try_recv().is_ok(), "failed rename must request a refresh");

    store.save_category_rename_migration(LOCAL, &crate::tests::case_checkpoint()).unwrap();
    crate::jobs::execute(&store, LOCAL, serde_json::json!({"op":"continue-rename"})).unwrap();
    let month = Query::Month { account: LOCAL.into(), anchor: chrono::Local::now().date_naive(), query: String::new() };
    let Data::Month(id, month, accounts, local) = read(&store, month, || false).unwrap() else { panic!() };
    w.present_month(&id, month, accounts, local, &ui).unwrap();
    assert_eq!(w.current().categories[0].name, "Work");
    let list = Query::List {
        account: LOCAL.into(), kind: "none".into(), all_folders: false, after: None, page: 0, label: false, conversations: false,
        folder: String::new(), query: String::new(), expanded: String::new(),
    };
    let Data::List(_, _, local) = read(&store, list, || false).unwrap() else { panic!() };
    assert_eq!(local[0].name, "Work");
    // A refused restore can remove the master while both confirmations are open.
    w.start_edit_category(&local[0].id, &ui);
    w.start_delete_category(&local[0].id, &ui);
    assert!(!ui.get_cat_edit_id().is_empty() && !ui.get_cat_delete_id().is_empty());
    w.present(vec![], vec![], vec![], &ui).unwrap();
    assert!(ui.get_cat_edit_id().is_empty() && ui.get_cat_delete_id().is_empty());
    w.category_ops.push(LOCAL.into());
    ui.set_busy(true);
    w.present(vec![], vec![Account { id: "new".into(), ..Default::default() }], vec![], &ui).unwrap();
    assert!(!ui.get_busy());
    assert!(!crate::finish_category_op(&mut w, &ui, LOCAL, "categories-delete", false));
    assert!(!ui.get_cat_manage_open() && crate::workspace_available(&ui));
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

    #[test]
    fn dropping_the_reader_ends_both_threads_and_lets_go_of_the_store() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(tmp.path()).unwrap());
        let mut reader = Reader::new(store.clone(), slint::Weak::default());
        // Both lanes have run a read (answered to no window).
        reader.request(Query::Detail { account: "a".into(), kind: "Mail".into(), id: "x".into(), index: 0, part: 0, thread: String::new() });
        reader.request(Query::Month { account: "a".into(), anchor: chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(), query: String::new() });
        let threads = reader.take_threads();
        assert_eq!(threads.len(), 2);
        drop(reader);
        let (done, ended) = mpsc::channel();
        std::thread::spawn(move || {
            for t in threads {
                t.join().unwrap();
            }
            let _ = done.send(());
        });
        ended
            .recv_timeout(std::time::Duration::from_secs(10))
            .expect("both reader threads end once the reader is dropped");
        assert_eq!(Arc::strong_count(&store), 1, "no thread keeps the store open");
    }
}
