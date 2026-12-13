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
        consent: Option<(String, String)>,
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
    pictures: crate::pictures::Worker,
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
        let pictures = crate::pictures::Worker::new(store.clone(), ui.clone(), epoch.clone());
        let dispatcher = pictures.clone();
        std::thread::spawn(move || {
            while rx.recv().is_ok() {
                let job = requests.lock().unwrap().take();
                if let Some((generation, request)) = job {
                    let mut job = None;
                    let result = read(&store, request, generation, &mut job, || {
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
                    if let Some(job) = job { dispatcher.request(job); }
                }
            }
        });
        Self {
            epoch,
            latest,
            pictures,
            wake,
        }
    }
    pub fn picture_permission(&self, account: String, sender: String, allow: bool) -> Result<()> {
        self.epoch.fetch_add(1, Ordering::AcqRel);
        self.pictures.permission(account, sender, allow)
    }
    pub fn request(&self, q: Query) {
        let token = self.epoch.fetch_add(1, Ordering::AcqRel) + 1;
        *self.latest.lock().unwrap() = Some((token, q));
        let _ = self.wake.try_send(());
    }
}
fn read(store: &Store, q: Query, generation: u64, job: &mut Option<crate::pictures::Request>, cancelled: impl Fn() -> bool) -> Result<Data> {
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
            consent,
            thread,
        } => {
            let mut record = store.record(&account, &kind, &id)?;
            if kind == "Mail" && !thread.is_empty() {
                record["thread"] = Value::Array(store.thread(&account, &thread)?);
            }
            if kind == "Mail" || kind == "drafts" {
                if let Some(fields) = record.as_object_mut() {
                    // The UI thread gets names and sizes; the files stay in the store.
                    fields.remove("quoteHtml");
                    fields.remove("quoteText");
                    // Only small, editable drafts cross the event-loop boundary.
                    if fields.get("editorText").and_then(Value::as_str).is_some_and(|s| s.chars().take(8193).count() > 8192) {
                        fields.remove("editorText");
                        fields.remove("formats");
                    }
                    let files = fields.remove("attachments");
                    let loaded = files.as_ref().is_some_and(Value::is_array);
                    fields.insert("attachmentsCached".into(), Value::Bool(loaded));
                    let list = files.as_ref().map(crate::attachments::summary).unwrap_or_else(|| Value::Array(vec![]));
                    fields.insert("attachmentList".into(), list);
                    // Formatting is worked out here, off the UI thread. A very long
                    // message stays plain text, read a page at a time.
                    let pictures = fields.remove("pictureHtml").unwrap_or_else(|| {
                        Value::String(crate::provider::mime::picture_html(
                            fields.get("html").and_then(Value::as_str).unwrap_or("")))
                    });
                    if kind == "Mail" && part == 0 {
                        if let Value::String(html) = pictures {
                            if html.contains("<img ") {
                                let sender = fields.get("from").and_then(|v| v.pointer("/emailAddress/address"))
                                    .and_then(Value::as_str).unwrap_or("").trim().to_lowercase();
                                let permission = consent.is_some_and(|(message, from)| message == id && from == sender);
                                *job = Some(crate::pictures::Request {
                                    account, id, sender, html, generation, files: files.unwrap_or_default(),
                                    once: permission,
                                });
                            }
                        }
                    }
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
            Ok(Data::List(rows, accounts))
        }
    }
}

#[test]
fn legacy_mail_recovers_only_sanitized_picture_sources_off_thread() {
    use serde_json::json;
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.ingest("a", "m", json!({
        "html": r#"<img src="cid:x"><img src="https://example.test/x" onerror="bad()">"#,
        "attachments":[{"isInline":true,"contentId":"x","contentBytes":"AQID"}]
    }), &[]).unwrap();
    let mut job = None;
    let result = read(&store, Query::Detail {
        account: "a".into(), kind: "Mail".into(), id: "m".into(),
        index: 0, part: 0, consent: None, thread: String::new(),
    }, 42, &mut job, || false).unwrap();
    let job = job.unwrap();
    assert_eq!(job.generation,42);
    assert!(job.html.contains("https://example.test/x"));
    assert!(!job.html.contains("onerror"));
    assert!(crate::pictures::references(&job.html).contains("x"));
    assert_eq!(job.files[0]["contentId"],"x");
    let Data::Detail(_, record) = result else { panic!("expected message") };
    assert!(record["html"].is_null() && record["attachments"].is_null());
}
