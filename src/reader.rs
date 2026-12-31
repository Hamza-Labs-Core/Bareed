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

mod grouped;
pub mod search;

/// A normal refresh re-reads all visible pages. A continuation carries the
/// displayed prefix and reads only the next page after its last cursor.
#[derive(Default)]
pub struct MailWindow {
    pub pages: usize,
    pub day: Option<chrono::NaiveDate>,
    pub prefix: Vec<Entry>,
}

pub enum Query {
    Alert(crate::alerts::Target),
    List {
        account: String,
        kind: String,
        folder: String,
        query: String,
        page: usize,
        window: MailWindow,
        label: bool,
        /// Group the folder into conversations (Show as conversations).
        conversations: bool,
        /// The conversation whose messages are listed under it.
        expanded: String,
        /// Optional Focused Inbox tab ("focused" or "other").
        tab: Option<String>,
        /// Inbox folder ID to read Focused/Other unread counts for, when in Inbox.
        inbox_folder: Option<String>,
        /// How far a search looks from `folder`.
        reach: crate::search::Reach,
        /// Where the page starts: after this row of the page before; None
        /// reads `page` by number.
        after: Option<crate::store::Cursor>,
        /// Active message-list sort field and direction.
        sort: crate::list_sort::MailSort,
        /// The messages picked, each with its folder: the answer names those
        /// that left the list since.
        picked: Vec<(String, String)>,
    },
    Detail {
        account: String,
        kind: String,
        id: String,
        index: usize,
        part: usize,
        consent: Option<(String, String)>,
        /// Monotonic selection lifetime; advances on every navigation so
        /// one-time picture consent never survives plain-text or coalesced visits.
        selection: u64,
        /// The conversation to list with the message; empty for none.
        thread: String,
    },
    /// Local mail for a row command, without rendering or fetching pictures.
    PeekDetail { account: String, id: String },
    /// Loads the full editable draft record (bounded to `MAX_EDITABLE_DRAFT_BYTES`)
    /// so drafts longer than the 8,192-character Detail preview page reopen intact.
    EditDraft {
        account: String,
        id: String,
    },
    #[cfg_attr(not(test), allow(dead_code))]
    Month {
        account: String,
        anchor: chrono::NaiveDate,
        query: String,
    },
    CalendarRange {
        account: String,
        view: crate::calendar::CalendarView,
        anchor: chrono::NaiveDate,
        start: chrono::NaiveDate,
        end: chrono::NaiveDate,
        mini_anchor: chrono::NaiveDate,
        query: String,
    },
}
pub enum Data {
    /// Last, the picked messages no longer in the list.
    List(
        Vec<Entry>,
        Vec<Account>,
        Vec<crate::categories::Category>,
        (u64, u64),
        search::Summary,
        Vec<String>,
    ),
    Detail(usize, Value, Option<Vec<crate::pictures::Block>>),
    PeekDetail(String, Value),
    EditDraft(Value),
    Month(String, crate::calendar::Month, Vec<Account>, Vec<crate::categories::Category>),
    CalendarRange(
        String,
        crate::calendar::CalendarView,
        chrono::NaiveDate,
        crate::calendar::CalendarRange,
        Vec<Account>,
        Vec<crate::categories::Category>,
    ),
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
            Query::Detail { .. } | Query::PeekDetail { .. } | Query::EditDraft { .. } => Lane::Detail,
            Query::Alert(_) | Query::List { .. } | Query::Month { .. } | Query::CalendarRange { .. } => Lane::List,
        }
    }
}
/// The newest request of each lane.
#[derive(Debug, Default)]
pub struct Generations {
    list: AtomicU64,
    detail: Arc<AtomicU64>,
    /// Separate picture cancellation counter so tightening Privacy cancels
    /// in-flight/queued picture loads without stranding a pending Detail read.
    pictures: Arc<AtomicU64>,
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
    /// Advances only the picture-cancellation generation, leaving pending
    /// `Lane::Detail` and `Lane::List` reads intact.
    pub fn cancel_pictures(&self) -> u64 {
        self.pictures.fetch_add(1, Ordering::AcqRel) + 1
    }
    pub fn picture_epoch(&self) -> Arc<AtomicU64> {
        self.pictures.clone()
    }
    /// Whether `generation` is still the newest request of `lane`.
    pub fn current(&self, lane: Lane, generation: u64) -> bool {
        let now = match lane {
            Lane::List => &self.list,
            Lane::Detail => self.detail.as_ref(),
        };
        now.load(Ordering::Acquire) == generation
    }
    /// The Detail lane's generation counter, shared with the picture worker
    /// so a newer detail read or list read cancels in-flight pictures too.
    pub fn detail_epoch(&self) -> Arc<AtomicU64> {
        self.detail.clone()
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
    pictures: Option<crate::pictures::Worker>,
    /// The lanes' and picture worker's threads, joined only by tests: the UI
    /// thread never waits for a read.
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
        let (pictures, picture_thread) = crate::pictures::Worker::new(
            store.clone(),
            ui.clone(),
            generations.detail_epoch(),
            generations.picture_epoch(),
        );
        let mut threads = vec![picture_thread];
        let mut lane = |lane: Lane, dispatcher: Option<crate::pictures::Worker>| {
            let (wake, rx) = mpsc::sync_channel(1);
            let latest: Latest = Default::default();
            let (requests, current, store, ui) =
                (latest.clone(), generations.clone(), store.clone(), ui.clone());
            threads.push(std::thread::spawn(move || {
                let _hold = store.holders.hold(crate::holders::Holder::MailReader);
                while rx.recv().is_ok() {
                    let job = requests.lock().unwrap_or_else(|e| e.into_inner()).take();
                    let Some((generation, request)) = job else { continue };
                    let picture_generation = current.pictures.load(Ordering::Acquire);
                    let mut picture_job = None;
                    let result = read_selected(
                        &store,
                        request,
                        generation,
                        picture_generation,
                        &mut picture_job,
                        Some(&current.detail),
                        || !current.current(lane, generation),
                    )
                    .map_err(|e| e.to_string());
                    if !current.current(lane, generation) {
                        continue;
                    }
                    let ok = result.is_ok();
                    let current = current.clone();
                    let _ = ui.upgrade_in_event_loop(move |ui| {
                        if current.current(lane, generation) {
                            crate::with_state(|w| answer(w, &ui, lane, generation, result));
                        }
                    });
                    if ok {
                        if let (Some(dispatcher), Some(picture_job)) = (&dispatcher, picture_job) {
                            dispatcher.request(picture_job);
                        }
                    }
                }
            }));
            Slot { latest, wake }
        };
        let (list, detail) = (lane(Lane::List, None), lane(Lane::Detail, Some(pictures.clone())));
        Self { generations, list, detail, pictures: Some(pictures), threads }
    }
    pub fn picture_permission(&self, account: String, sender: String, allow: bool) -> Result<()> {
        self.generations.next(Lane::Detail);
        match &self.pictures {
            Some(pictures) => pictures.permission(account, sender, allow),
            None => Ok(()),
        }
    }
    /// Cancels any in-flight or queued picture load (e.g. when privacy is tightened)
    /// without advancing `Lane::Detail`, so a pending detail read is never stranded.
    pub fn cancel_pictures(&self) {
        self.generations.cancel_pictures();
        if let Some(pictures) = &self.pictures {
            pictures.cancel();
        }
    }
    pub fn detail_epoch(&self) -> Arc<AtomicU64> {
        self.generations.detail_epoch()
    }
    pub fn detail_generation(&self) -> u64 {
        self.generations.detail.load(Ordering::Acquire)
    }
    pub fn picture_epoch(&self) -> Arc<AtomicU64> {
        self.generations.picture_epoch()
    }
    pub fn picture_generation(&self) -> u64 {
        self.generations.pictures.load(Ordering::Acquire)
    }
    /// Asks for a read; returns its generation, which the answer carries
    /// back to the workspace.
    pub fn request(&self, q: Query) -> u64 {
        let lane = q.lane();
        let token = self.generations.next(lane);
        let slot = if lane == Lane::List { &self.list } else { &self.detail };
        *slot.latest.lock().unwrap_or_else(|e| e.into_inner()) = Some((token, q));
        let _ = slot.wake.try_send(());
        token
    }
    /// A reader without threads: tests take its requests (`take`) and
    /// answer them as the threads would (`read`, then `answer`).
    #[cfg(test)]
    pub fn manual() -> Self {
        let slot = || Slot { latest: Default::default(), wake: mpsc::sync_channel(1).0 };
        Self { generations: Default::default(), list: slot(), detail: slot(), pictures: None, threads: vec![] }
    }
    /// A manual reader whose picture permission/fetch worker is live against `store`.
    #[cfg(test)]
    pub fn manual_with_pictures(store: Arc<Store>, ui: slint::Weak<Desktop>) -> Self {
        let generations = Arc::new(Generations::default());
        let (pictures, picture_thread) = crate::pictures::Worker::new(
            store,
            ui,
            generations.detail_epoch(),
            generations.picture_epoch(),
        );
        let slot = || Slot { latest: Default::default(), wake: mpsc::sync_channel(1).0 };
        Self {
            generations,
            list: slot(),
            detail: slot(),
            pictures: Some(pictures),
            threads: vec![picture_thread],
        }
    }
    /// The newest request of `lane` not yet taken, while it is current.
    #[cfg(test)]
    pub fn take(&self, lane: Lane) -> Option<(u64, Query)> {
        let slot = if lane == Lane::List { &self.list } else { &self.detail };
        slot.latest.lock().unwrap_or_else(|e| e.into_inner()).take().filter(|(generation, _)| self.generations.current(lane, *generation))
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
        (_, Ok(Data::List(entries, accounts, local, unread, missing, gone))) => {
            w.drop_gone(generation, &gone);
            w.present_list(generation, entries, accounts, local, unread, missing, ui)
        }
        (_, Ok(Data::Month(account, month, accounts, local))) => {
            w.present_month(generation, &account, month, accounts, local, ui)
        }
        (_, Ok(Data::CalendarRange(account, view, anchor, range, accounts, local))) => {
            w.present_calendar(generation, &account, view, anchor, range, accounts, local, ui)
        }
        (_, Ok(Data::PeekDetail(id, value))) => w.peek_detail_arrived(generation, id, value, ui),
        (_, Ok(Data::EditDraft(record))) => {
            w.open_loaded_draft_for_edit(generation, record, ui)
        }
        (_, Ok(Data::Detail(i, value, interim))) => {
            let blocked = value["pictureBlock"].as_str().map(str::to_owned);
            let expected = blocked.is_none();
            let sender = value.pointer("/from/emailAddress/address").and_then(Value::as_str).unwrap_or("").trim().to_owned();
            let result = w.detail_arrived(generation, i, value, ui);
            if result.is_ok() {
                // Pictures already shown were allowed: only the worker may take them back.
                if let Some(reason) = blocked.filter(|_| w.picture_version.is_none() && !w.detail_pending()) {
                    ui.set_blocked_pictures(true);
                    ui.set_picture_block_reason(reason.into());
                    ui.set_known_sender(!sender.is_empty());
                    ui.set_picture_sender(crate::bidi::safe_address(&sender).into());
                }
                if let Some(blocks) = interim {
                    // Pictures known to be blocked keep no room of unknown height.
                    crate::pictures::mail::expect_pictures(expected);
                    w.install_interim(ui, blocks);
                }
            }
            result
        }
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
#[cfg(test)]
pub(crate) fn read(
    store: &Store,
    q: Query,
    generation: u64,
    job: &mut Option<crate::pictures::Request>,
    cancelled: impl Fn() -> bool,
) -> Result<Data> {
    read_selected(store, q, generation, 0, job, None, cancelled)
}
/// Prepares a stored RocksDB draft record for the compose editor: validates
/// editable size, strips heavy quoted HTML/text (re-attached from RocksDB on
/// save/send), and summarizes `attachments` into `attachmentList`.
pub(crate) fn prepare_draft_for_editor(mut record: Value) -> Result<Value> {
    // T4: judge size on the editable document ONLY using the exact same
    // validation function used at Save (`compose::finish`), so derived text
    // (list markers, quotes, `[Picture]` expansions) never causes a refusal.
    crate::rich_editor::RichDocument::validate_draft_for_editor(&record)?;
    if let Some(fields) = record.as_object_mut() {
        fields.remove("quoteHtml");
        fields.remove("quoteText");
        let files = fields.remove("attachments");
        let loaded = files.as_ref().is_some_and(Value::is_array);
        fields.insert("attachmentsCached".into(), Value::Bool(loaded));
        let list = files
            .as_ref()
            .map(crate::attachments::summary)
            .unwrap_or_else(|| Value::Array(vec![]));
        fields.insert("attachmentList".into(), list);
    }
    Ok(record)
}

fn read_selected(
    store: &Store,
    q: Query,
    generation: u64,
    picture_generation: u64,
    job: &mut Option<crate::pictures::Request>,
    epoch: Option<&Arc<AtomicU64>>,
    cancelled: impl Fn() -> bool,
) -> Result<Data> {
    match q {
        Query::Alert(t) => {
            let row = store.alert_entry(&t.account, &t.id)?;
            if row.id != t.id || row.folder != t.folder {
                return Err(crate::i18n::tr("Message not found").into());
            }
            Ok(Data::List(
                vec![row],
                store.accounts()?,
                store.categories(crate::calendar::LOCAL)?,
                store.inbox_unread_counts_cancellable(&t.account, &t.folder, &cancelled)?,
                Default::default(),
                vec![],
            ))
        }
        Query::PeekDetail { account, id } => {
            let record = store.record(&account, "Mail", &id)?;
            Ok(Data::PeekDetail(id, record))
        }
        Query::EditDraft { account, id } => {
            let record = store.record(&account, "drafts", &id)?;
            Ok(Data::EditDraft(prepare_draft_for_editor(record)?))
        }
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
        Query::CalendarRange {
            account,
            view,
            anchor,
            start,
            end,
            mini_anchor,
            query,
        } => Ok(Data::CalendarRange(
            account.clone(),
            view,
            anchor,
            store.calendar_range(&account, start, end, mini_anchor, &query, &cancelled)?,
            store.accounts()?,
            store.categories(crate::calendar::LOCAL)?,
        )),
        Query::Detail {
            account,
            kind,
            id,
            index,
            part,
            consent,
            selection,
            thread,
        } => {
            let mut interim = None;
            let mut record = store.listed_record(&account, &kind, &id)?;
            // A rule is shown with the versions kept beside it.
            if kind == "Rules" {
                let versions = store.rule_versions(&account, &id)?;
                if !versions.is_empty() {
                    record["history"] = serde_json::json!(versions);
                }
            }
            if kind == "Mail" {
                crate::jobs::proton_body(
                    store,
                    &account,
                    &mut record,
                    epoch.map(|e| (e, generation)),
                )?;
            }
            if kind == "Mail" && !thread.is_empty() {
                let mut cards = store.thread_for(&account, &thread, Some(&id))?;
                if record["protonBody"] == true {
                    for card in &mut cards {
                        if cancelled() {
                            return Err("Selection changed.".into());
                        }
                        if card["text"] == "" {
                            let mut member =
                                store.record(&account, "Mail", &crate::store::val(card, "/id"))?;
                            if let Ok(()) = crate::jobs::proton_body(
                                store,
                                &account,
                                &mut member,
                                epoch.map(|e| (e, generation)),
                            ) {
                                let text = member["protonRefused"]
                                    .as_str()
                                    .filter(|s| !s.is_empty())
                                    .map(crate::i18n::tr_str)
                                    .unwrap_or_else(|| {
                                        crate::store::val(&member, "/body/content")
                                            .chars()
                                            .take(4000)
                                            .collect()
                                    });
                                card["text"] = serde_json::json!(text);
                            }
                        }
                    }
                }
                record["thread"] = Value::Array(cards);
            }
            // Where no conversation is shown, this still tells of a new reply.
            if kind == "Mail" && thread.is_empty() {
                let (count, newest) = store.conversation_size(&account, &id)?;
                record["conversationSize"] = serde_json::json!({"count":count,"newest":newest});
            }
            // When, where and what clashes: read from the message each time, so
            // it is right after an answer or a change in the calendar.
            if kind == "Mail" {
                let _ = crate::jobs::meetings::describe(store, &account, &mut record);
            }
            // A message the change queue couldn't place on the server yet.
            if kind == "Mail" {
                let note = store.recheck_note(&account, &id)?;
                if note["discarded"] != true && note["attempts"].as_u64().is_some_and(|a| a > 0) {
                    record["unplaced"] = note;
                }
            }
            if kind == "Mail" || kind == "drafts" {
                if let Some(fields) = record.as_object_mut() {
                    // The UI thread gets names and sizes; the files stay in the store.
                    fields.remove("quoteHtml");
                    fields.remove("quoteText");
                    // Only small, editable drafts cross the event-loop boundary in Detail previews.
                    if fields.get("editorText").and_then(Value::as_str).is_some_and(|s| s.chars().take(8193).count() > 8192) {
                        fields.remove("editorText");
                        fields.remove("formats");
                        fields.insert("editorTextTruncated".into(), Value::Bool(true));
                    }
                    let files = fields.remove("attachments");
                    let loaded = files.as_ref().is_some_and(Value::is_array);
                    fields.insert("attachmentsCached".into(), Value::Bool(loaded));
                    let list = files.as_ref().map(crate::attachments::summary).unwrap_or_else(|| Value::Array(vec![]));
                    fields.insert("attachmentList".into(), list);
                    // Formatting is worked out here, off the UI thread. A very long
                    // message stays plain text, read a page at a time.
                    let pictures = fields.remove("pictureHtml");
                    let cached = fields.remove("readerCache");
                    if kind == "Mail" && part == 0 {
                        let html = fields
                            .get("html")
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let html = html.as_str();
                        let pictures = match pictures {
                            Some(Value::String(s)) if !s.is_empty() => s,
                            _ if html.is_empty() => String::new(),
                            Some(_) if !html.contains("<table") && !html.contains("<img ") => String::new(),
                            _ => match cached {
                                Some(Value::Bool(true)) => html.to_owned(),
                                Some(Value::String(s)) => s,
                                _ => {
                                    let recovered = crate::provider::mime::picture_html(html);
                                    // A failed cache write must not prevent reading mail.
                                    if !cancelled() {
                                        let _ = store.cache_reader_html(&account, &id, html, &recovered);
                                    }
                                    recovered
                                }
                            },
                        };
                        // SEC-05: Compute store-backed look-alike finding before picture
                        // policy evaluation so `early_block` and `pictures::Worker` both
                        // hold pictures AND surface the compact info bar.
                        let sender_addr = fields
                            .get("from")
                            .and_then(|v| v.pointer("/emailAddress/address"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        let sender_name = fields
                            .get("from")
                            .and_then(|v| v.pointer("/emailAddress/name"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .trim()
                            .to_owned();
                        let link_html = if !pictures.is_empty() {
                            pictures.as_str()
                        } else {
                            html
                        };
                        let plain_body = fields
                            .get("body")
                            .and_then(|b| b.get("content"))
                            .and_then(Value::as_str)
                            .unwrap_or("")
                            .to_owned();
                        let domain_matcher = store.known_domain_matcher(&account);
                        let lookalike_hit = sender_addr
                            .rsplit_once('@')
                            .and_then(|(_, d)| {
                                crate::lookalike::lookalike_host(d, |s, a| {
                                    domain_matcher.matches(s, a)
                                })
                            })
                            .map(|h| ("sender", h.display))
                            .or_else(|| {
                                store
                                    .contact_name_lookalike(&account, &sender_name, &sender_addr)
                                    .map(|name| ("name", name))
                            })
                            .or_else(|| {
                                crate::lookalike::first_lookalike_link(link_html, &plain_body, |s, a| {
                                    domain_matcher.matches(s, a)
                                })
                                .map(|h| ("link", h.display))
                            });
                        if let Some((kind_code, target)) = lookalike_hit {
                            fields.insert(
                                "lookalikeNote".into(),
                                serde_json::json!({ "kind": kind_code, "target": target }),
                            );
                        }
                        if pictures.contains("<img ") || crate::pictures::mail::structured(&pictures) {
                            let check_html = if html.is_empty() { pictures.as_str() } else { html };
                            let folder = fields.get("folder").and_then(Value::as_str).unwrap_or("");
                            // Resolve folder role when available; an unresolved folder defaults to
                            // empty role "" so positive junk signals (names, flags, labels) still
                            // block while missing folder metadata does not block legitimate mail.
                            let folder_role = store.folder_role(&account, folder).ok().flatten();
                            let provider = store
                                .receiving_provider(&account)
                                .unwrap_or(crate::pictures::ReceivingProvider::Generic);
                            let mut policy = crate::pictures::policy_input_from_map(
                                &account,
                                fields,
                                folder_role.as_deref(),
                                provider,
                                check_html,
                            );
                            policy.picture_html = pictures.clone();
                            policy.own_domain =
                                store.account_domain(&account).ok().flatten().unwrap_or_default();
                            policy.own_tenant = store.account_tenant(&account).ok().flatten();
                            policy.own_addresses = store.own_addresses(&account).unwrap_or_default();
                            policy.own_sender =
                                crate::pictures::is_own_sender(&policy.sender, &policy.own_addresses);
                            if provider == crate::pictures::ReceivingProvider::Generic {
                                policy.trusted_auth_host = store
                                    .trusted_auth_host(&account)
                                    .ok()
                                    .flatten()
                                    .unwrap_or_default();
                            }
                            // T2: keep raw sender unmodified (never lowercase before trust/block
                            // decisions so Kelvin U+212A etc. can never fold into an allowed sender).
                            let sender = fields
                                .get("from")
                                .and_then(|v| v.pointer("/emailAddress/address"))
                                .and_then(Value::as_str)
                                .unwrap_or("")
                                .trim()
                                .to_owned();
                            let html = pictures.clone();
                            use sha2::{Digest, Sha256};
                            let permission = consent.is_some_and(|(message, from)| {
                                message == id
                                    && (from.trim() == sender
                                        || (crate::junk::RawSender::new(&sender).trust_key().is_some()
                                            && from.trim().eq_ignore_ascii_case(&sender)))
                            });
                            // Install the text in the same event-loop turn as the
                            // detail. Never wait for permission I/O or a decoder.
                            // Only mark `pictureJobPending = true` when `layout(&html)` actually
                            // produces a job so layout failures never hold avatars forever.
                            if let Some(prepared) = crate::pictures::layout(&html) {
                                // The links of this one layout serve every judging of the message.
                                policy.page = prepared.page();
                                fields.insert("pictureKey".into(), Value::String(format!("{:x}", Sha256::digest(html.as_bytes()))));
                                fields.insert("pictureJobPending".into(), Value::Bool(true));
                                interim = prepared.interim();
                                // The banner belongs to the first frame, not to the
                                // moment the worker has gone through the pictures.
                                if let Some(reason) =
                                    crate::pictures::early_block(store, &prepared, &policy, &account, &sender, &html, permission)
                                {
                                    fields.insert("pictureBlock".into(), Value::String(reason.into()));
                                }
                                *job = Some(crate::pictures::Request {
                                    prepared,
                                    account: account.clone(),
                                    id: id.clone(),
                                    sender,
                                    html,
                                    generation,
                                    picture_generation,
                                    selection,
                                    files: files.unwrap_or_default(),
                                    policy,
                                    once: permission,
                                });
                            } else {
                                fields.insert("pictureJobPending".into(), Value::Bool(false));
                            }
                        } else {
                            fields.insert("pictureJobPending".into(), Value::Bool(false));
                        }
                        // SEC-11: For messages without a picture worker job, surface the
                        // neutral "Not addressed to you" note directly in the reading pane.
                        if fields.get("pictureJobPending") != Some(&Value::Bool(true)) {
                            let folder = fields.get("folder").and_then(Value::as_str).unwrap_or("");
                            let folder_role = store.folder_role(&account, folder).ok().flatten();
                            let provider = store
                                .receiving_provider(&account)
                                .unwrap_or(crate::pictures::ReceivingProvider::Generic);
                            let mut pi = crate::pictures::policy_input_from_map(
                                &account,
                                fields,
                                folder_role.as_deref(),
                                provider,
                                html,
                            );
                            pi.own_domain =
                                store.account_domain(&account).ok().flatten().unwrap_or_default();
                            pi.own_tenant = store.account_tenant(&account).ok().flatten();
                            pi.own_addresses = store.own_addresses(&account).unwrap_or_default();
                            pi.own_sender =
                                crate::pictures::is_own_sender(&pi.sender, &pi.own_addresses);
                            if provider == crate::pictures::ReceivingProvider::Generic {
                                pi.trusted_auth_host = store
                                    .trusted_auth_host(&account)
                                    .ok()
                                    .flatten()
                                    .unwrap_or_default();
                            }
                            if matches!(
                                crate::pictures::authorship(&pi),
                                crate::pictures::Authorship::NotAddressedToYou { .. }
                            ) {
                                fields.insert("notAddressedToYou".into(), Value::Bool(true));
                            }
                        }
                    }
                    let html = fields.remove("html");
                    if kind == "Mail" && part == 0 {
                        if let Some(summary) = crate::message_window::preview("", html.as_ref().and_then(Value::as_str)) {
                            fields.insert("historyPreview".into(), Value::String(summary));
                        }
                    }
                    if let Some(html) = html.as_ref().and_then(Value::as_str).filter(|h| part == 0 && !h.trim().is_empty()) {
                        if let Some(blocks) = crate::pictures::bidi_blocks(html) {
                            if blocks.len() > 1 {
                                let serialized: Vec<Value> = blocks.iter().map(crate::pictures::Block::to_json).collect();
                                fields.insert("richBlocks".into(), Value::Array(serialized));
                            } else if let Some(only) = blocks.first() {
                                fields.insert("richRtl".into(), Value::Bool(only.is_rtl()));
                            }
                        }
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
            Ok(Data::Detail(index, record, interim))
        }
        Query::List {
            account,
            kind,
            folder,
            query,
            page,
            window,
            label,
            conversations,
            expanded,
            tab,
            inbox_folder,
            reach,
            after,
            sort,
            picked,
        } => {
            let accounts = store.accounts()?;
            let mut missing = Default::default();
            let mut rows = window.prefix;
            // A search lists conversations too, when it is in the order of dates.
            let grouped = kind == "Mail"
                && conversations
                && sort.is_default()
                && (!query.trim().is_empty() || reach == crate::search::Reach::Inboxes)
                && !folder.starts_with("@task-mail/")
                && store.conversations_ready()?;
            if grouped {
                let ask = search::Ask {
                    account: &account,
                    folder: &folder,
                    query: &query,
                    label,
                    reach,
                    page,
                    sort,
                };
                let wanted = grouped::Wanted {
                    after: rows
                        .last()
                        .and_then(|e| e.cursor.clone())
                        .or_else(|| after.clone()),
                    prefix: std::mem::take(&mut rows),
                    pages: window.pages,
                    day: window.day,
                    expanded: &expanded,
                };
                let (found, why) = grouped::mail(store, &accounts, &ask, wanted, &cancelled)?;
                rows = found;
                missing = search::summary(store, &accounts, &ask, why, &cancelled)?;
            }
            let retained = if grouped { 0 } else { rows.len() };
            let mut after = rows.last().and_then(|e| e.cursor.clone()).or(after);
            let mut page = page;
            // Re-read a coherent prefix on refresh. Never concatenate a new
            // numbered page with a stale prefix after inserts or removals.
            for depth in 1.. {
                if grouped {
                    break;
                }
                let start = match &after {
                    Some(cursor) => crate::store::Start::After(cursor),
                    None => crate::store::Start::Page(page),
                };
                let mut batch = match kind.as_str() {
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
                    "Mail" if folder.starts_with("@task-mail/") => {
                        vec![store.source_entry(&account, &folder["@task-mail/".len()..])?]
                    }
                    // Search, Starred and labels list single messages.
                    "Mail"
                        if conversations
                            && query.trim().is_empty()
                            && reach != crate::search::Reach::Inboxes
                            && folder != "@star"
                            && !label
                            && store.conversations_ready()? =>
                    {
                        store.conversations_sorted(&account, &folder, page, &expanded, tab.as_deref(), sort, &cancelled)?
                    }
                    // A search: filters like Outlook's, in this folder or all of them.
                    "Mail" if !query.trim().is_empty() || reach == crate::search::Reach::Inboxes => {
                        let ask = search::Ask { account: &account, folder: &folder, query: &query, label, reach, page, sort };
                        let (rows, why) = search::mail(store, &accounts, &ask, start, &cancelled)?;
                        missing = search::summary(store, &accounts, &ask, why, &cancelled)?;
                        rows
                    }
                    "Mail" => store.mail_sorted(
                        &account,
                        &folder,
                        &query,
                        start,
                        page,
                        folder == "@star",
                        label,
                        tab.as_deref(),
                        sort,
                        &cancelled,
                    )?,
                    "drafts" if folder == "@scheduled" => store.items(&account, "scheduled", &query, page, &cancelled)?,
                    "drafts" if folder == "@outbox" => store.items(&account, "waiting", &query, page, &cancelled)?,
                    "Rules" => {
                        let mut all_rules = Vec::new();
                        for a in &accounts {
                            if cancelled() {
                                break;
                            }
                            let mut acct_rules = store.rule_entries(&a.id, &query, &cancelled)?;
                            for entry in &mut acct_rules {
                                entry.folder = a.id.clone();
                            }
                            all_rules.extend(acct_rules);
                        }
                        if accounts.is_empty() {
                            let mut acct_rules = store.rule_entries(&account, &query, &cancelled)?;
                            for entry in &mut acct_rules {
                                entry.folder = account.clone();
                            }
                            all_rules.extend(acct_rules);
                        }
                        all_rules
                    }
                    k => store.listed_items(&account, k, &query, page, &cancelled)?,
                };
                if kind != "Mail" || cancelled() {
                    rows.extend(batch);
                    break;
                }
                let boundary = batch
                    .iter()
                    .enumerate()
                    .filter(|(_, e)| !e.child)
                    .nth(crate::store::PAGE)
                    .map(|(i, _)| i);
                let seeking = window.day.is_some_and(|day| {
                    !batch[..boundary.unwrap_or(batch.len())]
                        .iter()
                        .any(|e| crate::workspace::long_lists::reaches(e, day))
                });
                if boundary.is_none() || (depth >= window.pages && !seeking) {
                    rows.extend(batch);
                    break;
                }
                batch.truncate(boundary.unwrap_or_default());
                after = batch.last().and_then(|e| e.cursor.clone());
                rows.extend(batch);
                page += 1;
            }
            if kind == "Mail" {
                let _span = tracing::debug_span!("mail_list_metadata", rows = rows.len()).entered();
                let mut identities = std::collections::HashMap::new();
                for row in &mut rows[retained..] {
                    if cancelled() {
                        break;
                    }
                    let owner = if row.mailbox.is_empty() {
                        &account
                    } else {
                        &row.mailbox
                    };
                    let own = identities.entry(owner.clone()).or_insert_with(|| {
                        store
                            .own_addresses(owner)
                            .unwrap_or_default()
                            .iter()
                            .map(|a| crate::search::normalize(a))
                            .collect::<Vec<_>>()
                    });
                    let id = search::message_id(&row.id);
                    if let Ok(m) = store.record(owner, "Mail", id) {
                        row.mentioned = crate::search::mentions_me(
                            &crate::body_index::extract_body_text(&m),
                            own,
                        );
                        // The stored sort key flattens names and addresses. Keep the
                        // original boundary for quoting and bidi isolation in Sent.
                        if let Some(to) = m["toRecipients"].as_array().filter(|to| !to.is_empty()) {
                            row.to = to
                                .iter()
                                .map(|r| {
                                    let name = crate::store::val(r, "/emailAddress/name");
                                    let addr = crate::store::val(r, "/emailAddress/address");
                                    if name.is_empty() {
                                        addr
                                    } else {
                                        format!("{} <{addr}>", serde_json::Value::String(name))
                                    }
                                })
                                .collect::<Vec<_>>()
                                .join(", ");
                        }
                    }
                }
            }
            let unread = match inbox_folder.as_deref() {
                Some(f) if !cancelled() => store.inbox_unread_counts_cancellable(&account, f, &cancelled)?,
                _ => (0, 0),
            };
            // A search of more folders lists more than the folder shown.
            let view = if reach != crate::search::Reach::Folder && !query.trim().is_empty() { "" } else { &folder };
            let gone = store.left_the_list(&account, view, &picked)?;
            Ok(Data::List(rows, accounts, store.categories(crate::calendar::LOCAL)?, unread, missing, gone))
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
    let queues = crate::WorkQueues { inspect: tx.clone(), sign_in: tx.clone(), local: tx.clone(), provider: tx.clone(), background: tx.clone(), toggles: tx };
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
    let Data::Month(id, month, accounts, local) = read(&store, month, 0, &mut None, || false).unwrap() else { panic!() };
    w.present_month(u64::MAX, &id, month, accounts, local, &ui).unwrap();
    assert_eq!(w.current().categories[0].name, "Work");
    let list = Query::List {
        account: LOCAL.into(), kind: "none".into(), tab: None, inbox_folder: None, reach: Default::default(), after: None, page: 0, window: Default::default(), label: false, conversations: false,
        folder: String::new(), query: String::new(), expanded: String::new(),
        sort: crate::list_sort::MailSort::default(), picked: vec![],
    };
    let Data::List(_, _, local, ..) = read(&store, list, 0, &mut None, || false).unwrap() else { panic!() };
    assert_eq!(local[0].name, "Work");
    // A refused restore can remove the master while both confirmations are open.
    w.start_edit_category(&local[0].id, &ui);
    w.start_delete_category(&local[0].id, &ui);
    assert!(!ui.get_cat_edit_id().is_empty() && !ui.get_cat_delete_id().is_empty());
    w.present(vec![], vec![], vec![], (0, 0), &ui).unwrap();
    assert!(ui.get_cat_edit_id().is_empty() && ui.get_cat_delete_id().is_empty());
    w.category_ops.push(LOCAL.into());
    ui.set_busy(true);
    w.present(vec![], vec![Account { id: "new".into(), ..Default::default() }], vec![], (0, 0), &ui).unwrap();
    assert!(!ui.get_busy());
    assert!(!crate::finish_category_op(&mut w, &ui, LOCAL, "categories-delete", false));
    assert!(!ui.get_cat_manage_open() && crate::workspace_available(&ui));
}

#[cfg(test)]
mod tests {
    use super::*;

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
            index: 0, part: 0, consent: None, selection: 1, thread: String::new(),
        }, 42, &mut job, || false).unwrap();
        let job = job.unwrap();
        assert_eq!(job.generation, 42);
        assert!(job.html.contains("https://example.test/x"));
        assert!(!job.html.contains("onerror"));
        assert!(crate::pictures::references(&job.html).contains("x"));
        assert_eq!(job.files[0]["contentId"], "x");
        let Data::Detail(_, record, _) = result else { panic!("expected message") };
        assert!(record["html"].is_null() && record["attachments"].is_null());
    }

    #[test]
    fn an_empty_picture_copy_only_recovers_legacy_tables_or_images() {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        for (id, html, expected) in [
            ("plain", "<p>Text</p>", false),
            ("styled", r#"<p style="color:#000">Text</p>"#, false),
            ("image", r#"<img src="cid:logo">"#, true),
            ("table", "<table><tr><td>Total</td></tr></table>", true),
        ] {
            store.ingest("a", id, serde_json::json!({"html":html,"pictureHtml":""}), &[]).unwrap();
            let mut job = None;
            read(&store, Query::Detail {
                account: "a".into(), kind: "Mail".into(), id: id.into(),
                index: 0, part: 0, consent: None, selection: 1, thread: String::new(),
            }, 42, &mut job, || false).unwrap();
            assert_eq!(job.is_some(), expected, "{id}");
        }
    }

    #[test]
    fn legacy_layout_cache_survives_refresh_but_not_a_body_replacement() {
        use serde_json::json;
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let html = "<table><tr><td>Receipt</td></tr></table>";
        store.merge_remote("a", "remote", &json!({"html":html,"pictureHtml":"","folder":"Inbox"}), &[]).unwrap();
        let id = store.remote_id("a", "remote").unwrap().unwrap();
        let open = || {
            let mut job = None;
            let result = read(&store, Query::Detail {
                account: "a".into(), kind: "Mail".into(), id: id.clone(),
                index: 0, part: 0, consent: None, selection: 1, thread: String::new(),
            }, 42, &mut job, || false).unwrap();
            let Data::Detail(_, record, _) = result else { panic!("expected detail") };
            assert!(record.get("readerCache").is_none());
            job.map(|j| j.html)
        };
        let revision = store.revision.load(Ordering::Acquire);
        let recovered = open().unwrap();
        assert!(recovered.contains("Receipt"));
        let saved = store.record("a", "Mail", &id).unwrap();
        assert_eq!(saved["readerCache"], recovered);
        let first = store.raw_mail_record("a", &id).unwrap();
        assert_eq!(open(), Some(recovered.clone()));
        assert_eq!(store.raw_mail_record("a", &id).unwrap(), first);
        assert_eq!(store.revision.load(Ordering::Acquire), revision);
        store.merge_remote("a", "remote", &json!({"html":"<p>New</p>","pictureHtml":""}), &[]).unwrap();
        store.cache_reader_html("a", &id, html, &recovered).unwrap();
        assert!(store.record("a", "Mail", &id).unwrap().get("readerCache").is_none());
        assert!(open().is_none());
        store.remove("a", "Mail", &id).unwrap();
        store.cache_reader_html("a", &id, html, &recovered).unwrap();
        assert!(store.record_if_present("a", "Mail", &id).unwrap().is_none());
    }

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
        reader.request(Query::Detail { account: "a".into(), kind: "Mail".into(), id: "x".into(), index: 0, part: 0, consent: None, selection: 1, thread: String::new() });
        reader.request(Query::Month { account: "a".into(), anchor: chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(), query: String::new() });
        let threads = reader.take_threads();
        assert_eq!(threads.len(), 3);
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
            .expect("reader and picture threads end once the reader is dropped");
        assert_eq!(Arc::strong_count(&store), 1, "no thread keeps the store open");
    }

    #[test]
    fn poisoned_slot_still_accepts_and_delivers_the_latest_request() {
        let reader = Reader::manual();
        let latest = reader.list.latest.clone();
        assert!(std::thread::spawn(move || {
            let _guard = latest.lock().unwrap_or_else(|e| e.into_inner());
            panic!("simulate an interrupted reader");
        }).join().is_err());
        let generation = reader.request(Query::Month {
            account: "a".into(),
            anchor: chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            query: String::new(),
        });
        assert_eq!(reader.take(Lane::List).unwrap().0, generation);
    }

    #[test]
    fn picture_permission_cancels_detail_without_cancelling_list() {
        let reader = Reader::manual();
        let list_gen = reader.request(Query::Month {
            account: "a".into(),
            anchor: chrono::NaiveDate::from_ymd_opt(2026, 12, 1).unwrap(),
            query: String::new(),
        });
        let detail_gen = reader.request(Query::Detail {
            account: "a".into(),
            kind: "Mail".into(),
            id: "m1".into(),
            index: 0,
            part: 0,
            consent: None,
            selection: 1,
            thread: String::new(),
        });
        assert!(reader.generations.current(Lane::List, list_gen));
        assert!(reader.generations.current(Lane::Detail, detail_gen));
        reader.picture_permission("a".into(), "s@x.test".into(), true).unwrap();
        assert!(reader.generations.current(Lane::List, list_gen), "search/list keeps running");
        assert!(!reader.generations.current(Lane::Detail, detail_gen), "stale detail/pictures cancelled");
        assert!(reader.take(Lane::Detail).is_none());
        assert!(reader.take(Lane::List).is_some());
    }
}
