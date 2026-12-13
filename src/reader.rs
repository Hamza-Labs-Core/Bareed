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
                let job = requests.lock().unwrap().take();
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
                            Ok(Data::List(entries, accounts)) => {
                                if let Err(e) = w.present(entries, accounts, &ui) {
                                    ui.set_status(e.to_string().into());
                                }
                            }
                            Ok(Data::Month(account, month, accounts)) => {
                                if let Err(e) = w.present_month(&account, month, accounts, &ui) {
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
        *self.latest.lock().unwrap() = Some((token, q));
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
                    let mut rows = store.search_mail(&account, &scope, &filter, page, &cancelled)?;
                    // Name each result's folder in a search of all of them.
                    let names = accounts.iter().find(|a| a.id == account).map(|a| a.folders.clone()).unwrap_or_default();
                    for row in rows.iter_mut().filter(|r| !r.folder.is_empty()) {
                        let name = names.iter().find(|f| f.0 == row.folder).map_or(row.folder.as_str(), |f| f.1.as_str());
                        row.preview = format!("In {name} · {}", row.preview);
                    }
                    rows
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
            Ok(Data::List(rows, accounts))
        }
    }
}
