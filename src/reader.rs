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
pub struct Reader {
    epoch: Arc<AtomicU64>,
    latest: Arc<Mutex<Option<(u64, Query)>>>,
    wake: SyncSender<()>,
}
impl Reader {
    pub fn new(store: Arc<Store>, ui: slint::Weak<Desktop>) -> Self {
        let (epoch, latest) = (
            Arc::new(AtomicU64::new(0)),
            Arc::new(Mutex::new(None::<(u64, Query)>)),
        );
        let (wake, rx) = mpsc::sync_channel(1);
        let current = epoch.clone();
        let requests = latest.clone();
        std::thread::spawn(move || {
            while rx.recv().is_ok() {
                let job = requests.lock().unwrap_or_else(|e| e.into_inner()).take();
                if let Some((generation, request)) = job {
                    let result = read(&store, request, || {
                        current.load(Ordering::Acquire) != generation
                    })
                    .map_err(|e| e.to_string());
                    if current.load(Ordering::Acquire) != generation {
                        continue;
                    }
                    let epoch = current.clone();
                    let _ = ui.upgrade_in_event_loop(move |ui| {
                        if epoch.load(Ordering::Acquire) != generation || !ui.get_form().is_empty()
                        {
                            return;
                        }
                        crate::with_state(|w| match result {
                            Ok(Data::List(entries, accounts, local)) => {
                                if let Err(e) = w.present(entries, accounts, local, &ui) {
                                    ui.set_status(e.to_string().into());
                                }
                            }
                            Ok(Data::Month(account, month, accounts, local)) => {
                                if let Err(e) = w.present_month(&account, month, accounts, local, &ui) {
                                    ui.set_status(e.to_string().into());
                                }
                            }
                            Ok(Data::Detail(i, value)) => {
                                if let Err(e) = w.show_detail(i, value, &ui) {
                                    ui.set_status(e.to_string().into());
                                }
                            }
                            Err(error) => ui.set_status(error.into()),
                        });
                    });
                }
            }
        });
        Self {
            epoch,
            latest,
            wake,
        }
    }
    pub fn request(&self, q: Query) {
        let token = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        *self.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some((token, q));
        let _ = self.wake.try_send(());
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
        } => {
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
                "Mail" => store.mail(
                    &account,
                    &folder,
                    &query,
                    page,
                    folder == "@star",
                    label,
                    &cancelled,
                )?,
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
    let reader = Reader { epoch: Default::default(), latest: Default::default(), wake };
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
        account: LOCAL.into(), kind: "none".into(), page: 0, label: false, conversations: false,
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
