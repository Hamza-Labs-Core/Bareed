//! Mail merge: one message for each of many people, with their own names in
//! it. All messages are written to the Outbox in one step, so closing Bareed
//! or losing the connection halfway loses none and sends none twice.
use super::*;
use crate::message_view::Cancellation;
use crate::provider::{delivery, graph::json_size, protection};
use crate::store::{val, MergeBatch, Store};
use crate::{ComposeMerge, ComposeMergeRow};
use chrono::{DateTime, Utc};
use std::collections::{BTreeMap, BTreeSet};
use std::ops::Range;

pub(crate) const MAX_PEOPLE: usize = 500;
/// The most that all messages of one merge may take together: they are made
/// in memory and written to the Outbox in one step.
pub(crate) const MAX_BATCH_BYTES: u64 = 64 << 20;
const MAX_CSV_BYTES: u64 = 10 << 20;
const MAX_VALUE: usize = 1000;
/// The list shows this many at once; the filter finds the others.
const MAX_ROWS: usize = 200;
/// A second between two messages keeps within what mail servers accept.
const PACE_SECONDS: i64 = 1;

/// The fields every source has, by key, as they are written in a message.
const FIELDS: [(&str, &str); 5] = [
    ("firstname", "FirstName"),
    ("lastname", "LastName"),
    ("name", "Name"),
    ("company", "Company"),
    ("email", "Email"),
];

/// What is known about someone, by [`key_of`] the field.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Person {
    pub fields: BTreeMap<String, String>,
}

/// "First Name", "first_name" and "FirstName" are one field.
fn key_of(name: &str) -> String {
    let plain: String = crate::bidi::strip_bidi_controls(name)
        .chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .collect();
    match plain.as_str() {
        "emailaddress" | "email1value" | "primaryemail" | "mail" | "البريدالإلكتروني" => {
            "email".into()
        }
        "givenname" | "الاسمالأول" => "firstname".into(),
        "surname" | "familyname" | "اسمالعائلة" => "lastname".into(),
        "displayname" | "fullname" | "الاسم" => "name".into(),
        "companyname" | "organization" | "organizationname" | "الشركة" => "company".into(),
        _ => plain,
    }
}

/// One line without control characters: a value can't add a header or a
/// paragraph.
fn clean(value: &str) -> String {
    let line: String = crate::bidi::strip_bidi_controls(value)
        .chars()
        .map(|c| if c.is_control() { ' ' } else { c })
        .take(MAX_VALUE)
        .collect();
    line.trim().to_owned()
}

impl Person {
    pub(crate) fn new<'a>(values: impl IntoIterator<Item = (&'a str, &'a str)>) -> Self {
        let mut fields = BTreeMap::new();
        for (name, value) in values {
            let (key, value) = (key_of(name), clean(value));
            if !key.is_empty() && !value.is_empty() {
                fields.entry(key).or_insert(value);
            }
        }
        let part = |key: &str| fields.get(key).cloned().unwrap_or_default();
        let (name, first, last) = (part("name"), part("firstname"), part("lastname"));
        if name.is_empty() {
            let whole = format!("{first} {last}").trim().to_owned();
            if !whole.is_empty() {
                fields.insert("name".into(), whole);
            }
        } else if first.is_empty() {
            if let Some(word) = name.split_whitespace().next().filter(|w| !w.contains('@')) {
                fields.insert("firstname".into(), word.to_owned());
            }
        }
        Self { fields }
    }

    fn get(&self, key: &str) -> &str {
        self.fields.get(key).map_or("", String::as_str)
    }

    pub(crate) fn address(&self) -> Option<String> {
        delivery::single(self.get("email"))
    }
}

/// The `{{Field}}` places in a text, and the field each one names.
fn places(text: &str) -> Vec<(Range<usize>, String)> {
    let mut found = vec![];
    let mut from = 0;
    while let Some(open) = text[from..].find("{{").map(|i| from + i) {
        let Some(close) = text[open..].find("}}").map(|i| open + i) else {
            break;
        };
        let name = &text[open + 2..close];
        if name.contains(['{', '\n']) || key_of(name).is_empty() || name.chars().count() > 64 {
            from = open + 1;
            continue;
        }
        found.push((open..close + 2, name.trim().to_owned()));
        from = close + 2;
    }
    found
}

fn fill_text(text: &str, person: &Person) -> String {
    let mut out = text.to_owned();
    for (at, name) in places(text).into_iter().rev() {
        out.replace_range(at, person.get(&key_of(&name)));
    }
    out
}

/// The message for one person. A value takes the formatting of its field.
fn fill_doc(doc: &RichDocument, person: &Person) -> RichDocument {
    let mut blocks = doc.committed_blocks();
    for block in &mut blocks {
        for (at, name) in places(&block.text).into_iter().rev() {
            let style = block.style_at(at.start + 1);
            block.delete_range(at.start, at.end);
            block.insert_styled(at.start, person.get(&key_of(&name)), style);
        }
    }
    let mut filled = RichDocument::from_blocks(blocks);
    filled.plain_text_mode = doc.plain_text_mode;
    filled
}

/// The fields a message uses, each once, as written.
fn used(subject: &str, doc: &RichDocument) -> Vec<String> {
    let mut seen = BTreeSet::new();
    let mut names = vec![];
    let texts = doc.blocks().iter().map(|b| b.text.as_str());
    for text in std::iter::once(subject).chain(texts) {
        for (_, name) in places(text) {
            if seen.insert(key_of(&name)) {
                names.push(name);
            }
        }
    }
    names
}

fn missing(person: &Person, used: &[String]) -> Vec<String> {
    used.iter()
        .filter(|name| person.get(&key_of(name)).is_empty())
        .cloned()
        .collect()
}

/// Why someone can't get their message; empty when they can.
fn problem(person: &Person, used: &[String]) -> String {
    if person.address().is_none() {
        return i18n::tr("No valid address").into();
    }
    let missing = missing(person, used);
    if missing.is_empty() {
        String::new()
    } else {
        i18n::tr1(
            "Missing: {}",
            &crate::bidi::safe_identity(&missing.join(", ")),
        )
    }
}

/// The people of a CSV file with a row of names above, and the columns it
/// has. Excel separates with semicolons or tabs in many regions.
pub(crate) fn csv(input: &str) -> crate::Result<(Vec<Person>, Vec<String>)> {
    let bad = || i18n::tr("Choose a UTF-8 CSV file with column names in its first row.");
    let input = input.trim_start_matches('\u{feff}');
    let first = input.lines().next().unwrap_or("");
    let separator = [',', ';', '\t']
        .into_iter()
        .max_by_key(|c| (first.matches(*c).count(), *c == ','))
        .unwrap_or(',');
    let mut rows: Vec<Vec<String>> = vec![];
    let (mut row, mut field, mut quoted) = (vec![], String::new(), false);
    let mut chars = input.chars().chain(['\n']).peekable();
    while let Some(c) = chars.next() {
        match c {
            '"' if quoted && chars.peek() == Some(&'"') => {
                chars.next();
                field.push('"');
            }
            '"' if quoted => quoted = false,
            '"' if field.is_empty() => quoted = true,
            '\r' if !quoted => (),
            c if c == separator && !quoted => row.push(std::mem::take(&mut field)),
            '\n' if !quoted => {
                row.push(std::mem::take(&mut field));
                let row = std::mem::take(&mut row);
                if row.iter().any(|v| !v.trim().is_empty()) {
                    rows.push(row);
                }
                if rows.len() > MAX_PEOPLE + 1 {
                    return Err(too_many().into());
                }
            }
            c => field.push(c),
        }
    }
    if quoted || rows.len() < 2 {
        return Err(bad().into());
    }
    let names = rows.remove(0);
    if !names.iter().any(|n| key_of(n) == "email") {
        return Err(i18n::tr("The CSV file needs an Email column.").into());
    }
    let people = rows
        .iter()
        .map(|row| {
            Person::new(
                names
                    .iter()
                    .map(String::as_str)
                    .zip(row.iter().map(String::as_str)),
            )
        })
        .collect();
    let columns = names
        .iter()
        .map(|n| clean(n))
        .filter(|n| !key_of(n).is_empty() && !n.contains(['{', '}']))
        .collect();
    Ok((once_each(people), columns))
}

fn too_many() -> String {
    i18n::tr1(
        "Mail merge takes up to {} recipients at a time.",
        &MAX_PEOPLE,
    )
}

/// Nobody gets a message twice because two rows have one address.
fn once_each(people: Vec<Person>) -> Vec<Person> {
    let mut seen = BTreeSet::new();
    people
        .into_iter()
        .filter(|p| p.address().is_none_or(|a| seen.insert(a.to_lowercase())))
        .collect()
}

/// A saved contact, once for its first address.
fn of_contact(contact: &Value, address: Option<&str>) -> Option<Person> {
    let address = match address {
        Some(a) => a.to_owned(),
        None => contact["emailAddresses"]
            .as_array()?
            .iter()
            .map(|e| val(e, "/address"))
            .find(|a| !a.is_empty())?,
    };
    let text = |key: &str| val(contact, &format!("/{key}"));
    Some(Person::new([
        ("email", address.as_str()),
        ("name", text("displayName").as_str()),
        ("firstname", text("givenName").as_str()),
        ("lastname", text("surname").as_str()),
        ("company", text("companyName").as_str()),
        ("jobtitle", text("jobTitle").as_str()),
        ("department", text("department").as_str()),
    ]))
}

/// Everyone in Contacts, and the lists with their members.
type Sources = (Vec<Person>, Vec<(String, Vec<Person>)>);
pub(crate) fn sources(store: &Store, account: &str) -> crate::Result<Sources> {
    let mut everyone: Vec<Person> = store
        .merge_contacts(account)?
        .iter()
        .filter_map(|c| of_contact(c, None))
        .collect();
    everyone.sort_by_key(|p| (p.get("name").to_lowercase(), p.get("email").to_lowercase()));
    let mut lists = vec![];
    for list in store.contact_lists(account)? {
        let mut members = vec![];
        for (name, address) in
            crate::provider::mime::recipients(&val(&list, "/members")).unwrap_or_default()
        {
            let known = store.contact_for_email(account, &address)?;
            members.push(
                known
                    .and_then(|(c, _)| of_contact(&c, Some(&address)))
                    .unwrap_or_else(|| {
                        Person::new([("email", address.as_str()), ("name", name.as_str())])
                    }),
            );
        }
        lists.push((val(&list, "/displayName"), once_each(members)));
    }
    Ok((once_each(everyone), lists))
}

fn too_large() -> &'static str {
    i18n::tr(
        "These messages are too large to send together. Remove files or choose fewer recipients.",
    )
}

/// Writes one Outbox message for each person, all of them or none: none too
/// when the account changes, or `wanted` no longer holds, before they are
/// written. Gives the ID of the batch, which each message carries.
pub(crate) fn queue(
    store: &Store,
    account: &str,
    body: &Value,
    people: &[Person],
    now: DateTime<Utc>,
    wanted: &dyn Fn() -> bool,
) -> crate::Result<String> {
    if people.is_empty() || people.len() > MAX_PEOPLE {
        return Err(too_many().into());
    }
    let config = store.config(account)?;
    let mut model = body.clone();
    let base = match body["id"].as_str() {
        Some(id) => store.record(account, "drafts", id)?["attachments"]
            .as_array()
            .cloned()
            .unwrap_or_default(),
        None => vec![],
    };
    let plan = body["attachmentPlan"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    let files = attachments::resolve(&plan, base)?;
    let size: u64 = files
        .iter()
        .map(|f| f["contentBytes"].as_str().map_or(0, |b| b.len() as u64))
        .sum();
    // Known before a single message is made.
    if size.saturating_mul(people.len() as u64) > MAX_BATCH_BYTES {
        return Err(too_large().into());
    }
    timed::clear_schedule(&mut model);
    if let Some(fields) = model.as_object_mut() {
        for key in [
            "id",
            "revision",
            "attachmentPlan",
            "cc",
            "bcc",
            "messageId",
            "protonDraft",
            "serverDrafts",
            "serverDraftTags",
            "avatarProvenance",
            "handover",
            "delivery",
        ] {
            fields.remove(key);
        }
    }
    let subject = val(body, "/subject");
    let doc = RichDocument::try_open_from_draft(&val(body, "/body"), body)?;
    let used = used(&subject, &doc);
    let ring = protection::requested(&model)
        .then(|| store.protection_keys(account))
        .transpose()?;
    let domain = val(&config, "/email");
    let domain = domain
        .rsplit_once('@')
        .map(|(_, d)| d)
        .filter(|d| !d.is_empty() && !d.contains(['<', '>', '\r', '\n', ' ']))
        .unwrap_or("bareed.localhost");
    let batch = crate::store::uid();
    let mut bytes = 0u64;
    let start = now.timestamp() + i64::from(store.undo_send_seconds());
    let mut drafts = Vec::with_capacity(people.len());
    for (i, person) in people.iter().enumerate() {
        if !wanted() {
            return Err(i18n::tr("The account changed. Nothing was sent.").into());
        }
        let address = person
            .address()
            .filter(|_| missing(person, &used).is_empty())
            .ok_or(i18n::tr(
                "A recipient has missing fields. Nothing was sent.",
            ))?;
        let mut draft = model.clone();
        draft["to"] = json!(address);
        draft["cc"] = json!("");
        draft["bcc"] = json!("");
        draft["subject"] = json!(fill_text(&subject, person));
        let filled = fill_doc(&doc, person);
        draft["body"] = json!(filled.to_plain_text());
        filled.save_to_draft(&mut draft);
        draft["attachments"] = json!(files);
        crate::compose::finish(&mut draft)?;
        delivery::validate(&config, &draft)?;
        if let Some(ring) = &ring {
            // Finds a missing key now, not when the message is due.
            protection::protect(&config, &draft, &ring.0)?;
        }
        draft["messageId"] = json!(format!("<{}@{domain}>", crate::store::uid()));
        draft["mergeBatchId"] = json!(batch);
        draft["outbox"] = json!(true);
        draft["retryAt"] = json!(start + i as i64 * PACE_SECONDS);
        bytes = bytes.saturating_add(json_size(&draft));
        if bytes > MAX_BATCH_BYTES {
            return Err(too_large().into());
        }
        drafts.push(draft);
    }
    store.queue_drafts(account, &config, &batch, &drafts, wanted)?;
    tracing::info!(
        event = "merge.queued",
        messages = drafts.len(),
        fields = used.len(),
        files = files.len(),
        bytes,
        "Queued a mail merge"
    );
    Ok(batch)
}

/// Holds the messages being made for one form. They are not wanted any more
/// once it is gone, however it went.
#[derive(Default)]
struct Preparing(Cancellation);
impl Drop for Preparing {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

/// Seconds between two counts of a merge that is still going out, and of one
/// that only waits for a message to show up in Sent.
const COUNT_SECONDS: i32 = 5;
const SETTLE_SECONDS: i32 = 30;

/// Mail merge in one message form.
#[derive(Default)]
pub(super) struct Merge {
    open: bool,
    busy: bool,
    everyone: Vec<Person>,
    lists: Vec<(String, Vec<Person>)>,
    /// 0 is Contacts, then the lists; `None` is a file, or nothing yet.
    source: Option<usize>,
    people: Vec<(Person, bool)>,
    columns: Vec<String>,
    filter: String,
    shown: usize,
    /// Stops the messages being made now from getting into the Outbox.
    cancel: Preparing,
    /// Whom the messages being made now are from.
    sender: Value,
    /// The merge whose messages are followed, and where they stand.
    batch: Option<(String, MergeBatch)>,
    /// They are being counted; the next count waits for this one.
    counting: bool,
}

impl Merge {
    pub(super) fn busy(&self) -> bool {
        self.busy
    }

    /// The message is another account's now, or gone.
    pub(super) fn stop(&self) {
        self.cancel.0.cancel();
    }

    /// Shows where the messages of a merge stand, and follows them.
    pub(super) fn watch(&mut self, batch: Option<(String, MergeBatch)>) {
        self.batch = batch;
    }
    /// Seconds until they are counted again; 0 when nothing can change.
    pub(super) fn recount(&self) -> i32 {
        match &self.batch {
            Some((_, state)) if state.waiting + state.sending > 0 => COUNT_SECONDS,
            Some((_, state)) if state.uncertain > 0 => SETTLE_SECONDS,
            _ => 0,
        }
    }

    fn take(&mut self, people: Vec<Person>, columns: Vec<String>, chosen: bool) {
        self.people = people.into_iter().map(|p| (p, chosen)).collect();
        self.columns = columns;
        self.filter.clear();
        self.shown = 0;
    }

    pub(super) fn view(&self, subject: &str, doc: &RichDocument) -> ComposeMerge {
        if !self.open {
            return ComposeMerge {
                shown: -1,
                ..Default::default()
            };
        }
        let used = used(subject, doc);
        let filter = crate::search::normalize(&self.filter);
        let (mut rows, mut hidden, mut ready, mut skipped) = (vec![], 0, 0, 0);
        for (at, (person, chosen)) in self.people.iter().enumerate() {
            let problem = problem(person, &used);
            if *chosen {
                if problem.is_empty() {
                    ready += 1
                } else {
                    skipped += 1
                }
            }
            let text = format!("{} {}", person.get("name"), person.get("email"));
            if !crate::search::normalize(&text).contains(filter.trim()) {
                continue;
            }
            if rows.len() >= MAX_ROWS {
                hidden += 1;
                continue;
            }
            rows.push(ComposeMergeRow {
                at: at as i32,
                name: crate::bidi::safe_identity(person.get("name")).into(),
                address: crate::bidi::safe_address(person.get("email")).into(),
                chosen: *chosen,
                problem: problem.into(),
            });
        }
        let mut sources: Vec<SharedString> = vec![i18n::tr("Contacts").into()];
        sources.extend(
            self.lists
                .iter()
                .map(|(name, _)| SharedString::from(crate::bidi::safe_identity(name))),
        );
        let mut fields: Vec<SharedString> = FIELDS
            .iter()
            .map(|(_, name)| SharedString::from(*name))
            .collect();
        fields.extend(
            self.columns
                .iter()
                .filter(|c| FIELDS.iter().all(|(key, _)| key_of(c) != *key))
                .take(20)
                .map(|c| SharedString::from(c.as_str())),
        );
        let mut view = ComposeMerge {
            open: true,
            busy: self.busy,
            sources: ModelRc::new(VecModel::from(sources)),
            source: self.source.map_or(-1, |i| i as i32),
            rows: ModelRc::new(VecModel::from(rows)),
            hidden,
            fields: ModelRc::new(VecModel::from(fields)),
            shown: -1,
            ready,
            skipped,
            ..Default::default()
        };
        if let Some((_, state)) = &self.batch {
            let waiting = state.waiting + state.sending;
            view.progress = i18n::tr_fmt(
                "Waiting: {} · Sent: {} · Failed: {} · Canceled: {}",
                &[&waiting, &state.sent, &state.failed, &state.cancelled],
            )
            .into();
            if state.uncertain > 0 {
                view.uncertain = i18n::tr1(
                    "May have been sent: {}. Check Sent before you send them again.",
                    &state.uncertain,
                )
                .into();
            }
            view.recount = self.recount();
            view.stoppable = state.waiting > 0;
        }
        if let Some((person, _)) = self.people.get(self.shown) {
            view.shown = self.shown as i32;
            view.preview_to = crate::bidi::safe_address(person.get("email")).into();
            view.preview_subject = fill_text(subject, person).into();
            let text = fill_doc(doc, person).to_plain_text();
            view.preview_body = text.chars().take(600).collect::<String>().into();
        }
        view
    }

    /// Those chosen whose message is complete.
    fn ready(&self, used: &[String]) -> Vec<Person> {
        self.people
            .iter()
            .filter(|(p, chosen)| *chosen && problem(p, used).is_empty())
            .map(|(p, _)| p.clone())
            .collect()
    }
}

/// Whom a message is from: the account, its address, or a shared mailbox.
fn sender_of(s: &DraftSession) -> Value {
    let base = &s.draft_base;
    json!([
        s.account,
        base["deliveryFrom"].as_str().unwrap_or_default(),
        base[delegated::FIELD],
        base[delegated::KIND],
    ])
}

impl DraftSession {
    /// Marks that the messages of a merge are being made, for the sender of
    /// now. What it gives says when they are not wanted any more; one that
    /// was stopped says nothing about the next.
    pub(super) fn begin_merge(&mut self) -> Cancellation {
        self.merge.busy = true;
        self.merge.cancel = Preparing::default();
        self.merge.sender = sender_of(self);
        self.merge.cancel.0.clone()
    }
    /// Stops the merge being prepared when the message is from someone else
    /// than when it began.
    pub(super) fn follow_merge_sender(&self) {
        if self.merge.busy && !self.merge.sender.is_null() && self.merge.sender != sender_of(self) {
            self.merge.stop();
        }
    }
}

/// Why this message can't be merged now.
fn refusal(s: &DraftSession) -> Option<String> {
    if s.is_locked() || s.attaching > 0 || s.lifecycle.has_active_io() {
        return Some(i18n::tr("Wait until the message is saved, then try again.").into());
    }
    let from = s.draft_base["deliveryFrom"].as_str().unwrap_or_default();
    let known = s
        .accounts
        .iter()
        .filter(|a| a.id == s.account)
        .flat_map(|a| &a.senders)
        .any(|v| v.eq_ignore_ascii_case(from));
    if !from.is_empty() && !known {
        return Some(i18n::tr("Choose an authorized From address.").into());
    }
    if let Some(problem) = s.sender_problem() {
        return Some(problem);
    }
    let answers = [
        "replySource",
        "forwardSource",
        "attachedMessage",
        "attachedMessages",
    ];
    if s.has_quote || answers.iter().any(|k| !s.draft_base[*k].is_null()) {
        return Some(i18n::tr("Mail merge needs a new message, not a reply or a forward.").into());
    }
    if (0..3).any(|i| !s.combined_recipient(i).trim().is_empty()) {
        return Some(
            i18n::tr("Clear To, Cc and Bcc first. Each merged message goes to one recipient.")
                .into(),
        );
    }
    None
}

pub(super) fn action(id: u64, name: &str, arg: &str) {
    match name {
        "merge-open" => return open(id, arg == "yes"),
        "merge-csv" => return pick_csv(id),
        "merge-send" => return send(id),
        "merge-status" => return follow(id, false),
        "merge-cancel" => return follow(id, true),
        _ => {}
    }
    with_session(id, |s| {
        if s.is_locked() || s.merge.busy {
            return;
        }
        let at = arg.parse::<usize>().ok();
        match name {
            "merge-source" => {
                let people = match at {
                    Some(0) => s.merge.everyone.clone(),
                    Some(i) => match s.merge.lists.get(i - 1) {
                        Some((_, members)) => members.clone(),
                        None => return,
                    },
                    None => return,
                };
                // A list is a choice of people already; all contacts are not.
                s.merge.take(people, vec![], at != Some(0));
                s.merge.source = at;
            }
            "merge-filter" => s.merge.filter = arg.to_owned(),
            "merge-all" => {
                let filter = crate::search::normalize(&s.merge.filter);
                for (p, chosen) in &mut s.merge.people {
                    let text = format!("{} {}", p.get("name"), p.get("email"));
                    if crate::search::normalize(&text).contains(filter.trim()) {
                        *chosen = arg == "yes";
                    }
                }
            }
            "merge-toggle" => {
                if let Some(one) = at.and_then(|i| s.merge.people.get_mut(i)) {
                    one.1 = !one.1;
                }
            }
            "merge-show" => s.merge.shown = at.unwrap_or(0),
            "merge-field" => {
                let field = format!("{{{{{arg}}}}}");
                match s.doc.try_insert_text(&field) {
                    Ok(()) => s.mark_dirty(),
                    Err(e) => s.status = i18n::tr(e).into(),
                }
            }
            _ => {}
        }
    });
    refresh_session(id);
}

/// Counts the messages of the merge again, after canceling the unsent ones if
/// asked to.
fn follow(id: u64, cancel: bool) {
    let Some(db) = crate::DB.with(|c| c.borrow().clone()) else {
        return;
    };
    let work: Option<(String, u64, String)> = with_session(id, |s| {
        if s.merge.counting && !cancel {
            return None;
        }
        let batch = s.merge.batch.as_ref()?.0.clone();
        s.merge.counting = true;
        Some((s.account.clone(), s.account_gen, batch))
    })
    .flatten();
    let Some((account, generation, batch)) = work else {
        return;
    };
    std::thread::spawn(move || {
        let _hold = db.holders.hold(crate::holders::Holder::BackgroundTask);
        let cancelled = cancel.then(|| db.cancel_merge(&account, &batch).ok());
        let state = db.merge_batch(&account, &batch).ok();
        if let (Some(done), Some(state)) = (cancelled, state) {
            tracing::info!(
                event = "merge.cancelled",
                success = done.is_some(),
                messages = done.unwrap_or(0),
                sent = state.sent,
                failed = state.failed,
                uncertain = state.uncertain,
                sending = state.sending,
                "Canceled the unsent messages of a mail merge"
            );
        }
        let _ = slint::invoke_from_event_loop(move || {
            let changed = with_session(id, |s| {
                s.merge.counting = false;
                if s.account_gen != generation {
                    return false;
                }
                match cancelled {
                    Some(Some(count)) => {
                        s.status = i18n::tr1("Messages canceled: {}", &count);
                    }
                    Some(None) => {
                        s.status = i18n::tr("Could not cancel the messages. Try again.").into();
                    }
                    None => {}
                }
                let Some((shown, kept)) = &mut s.merge.batch else {
                    return cancel;
                };
                match state {
                    Some(state) if *shown == batch && *kept != state => {
                        *kept = state;
                        true
                    }
                    _ => cancel,
                }
            });
            if changed == Some(true) {
                refresh_session(id);
            }
        });
    });
}

fn open(id: u64, wanted: bool) {
    let Some(db) = crate::DB.with(|c| c.borrow().clone()) else {
        return;
    };
    let work = with_session(id, |s| {
        if s.is_signature() || s.merge.busy {
            return None;
        }
        s.merge = Merge {
            open: wanted,
            busy: wanted,
            ..Default::default()
        };
        wanted.then(|| (s.account.clone(), s.account_gen))
    })
    .flatten();
    refresh_session(id);
    let Some((account, generation)) = work else {
        return;
    };
    std::thread::spawn(move || {
        let found = sources(&db, &account).map_err(|e| e.to_string());
        let batch = db.open_merge(&account).unwrap_or_default();
        if let Ok((everyone, lists)) = &found {
            tracing::info!(
                contacts = everyone.len(),
                lists = lists.len(),
                "Loaded mail merge sources"
            );
        }
        let _ = slint::invoke_from_event_loop(move || {
            with_session(id, |s| {
                if s.account_gen != generation {
                    return;
                }
                s.merge.busy = false;
                s.merge.watch(batch);
                match found {
                    Ok((everyone, lists)) => {
                        s.merge.everyone = everyone;
                        s.merge.lists = lists;
                    }
                    Err(_) => s.status = i18n::tr("Could not load your contacts.").into(),
                }
            });
            refresh_session(id);
        });
    });
}

fn pick_csv(id: u64) {
    let work = with_session(id, |s| {
        if s.is_locked() || s.merge.busy || !s.merge.open {
            return None;
        }
        let mut picker = rfd::AsyncFileDialog::new()
            .set_title(i18n::tr("Choose a CSV file of recipients"))
            .add_filter("CSV", &["csv", "txt"]);
        if let Some(h) = s
            .window
            .as_ref()
            .map(|w| w.window().window_handle())
            .or_else(|| main_ui().map(|u| u.window().window_handle()))
        {
            picker = picker.set_parent(&h);
        }
        Some((s.account_gen, picker.pick_file(), Picking::begin(s)))
    })
    .flatten();
    let Some((generation, picker, picking)) = work else {
        return;
    };
    std::thread::spawn(move || {
        let Some(file) = attachments::block_on(picker) else {
            return;
        };
        drop(picking);
        let read = || -> crate::Result<_> {
            use std::io::Read;
            let mut text = String::new();
            let mut bytes = vec![];
            std::fs::File::open(file.path())?
                .take(MAX_CSV_BYTES + 1)
                .read_to_end(&mut bytes)?;
            if bytes.len() as u64 <= MAX_CSV_BYTES {
                text = String::from_utf8(bytes).unwrap_or_default();
            }
            csv(&text)
        };
        let result = read().map_err(|e| e.to_string());
        tracing::info!(
            success = result.is_ok(),
            rows = result.as_ref().map_or(0, |r| r.0.len()),
            columns = result.as_ref().map_or(0, |r| r.1.len()),
            "Read a mail merge file"
        );
        let _ = slint::invoke_from_event_loop(move || {
            with_session(id, |s| {
                if s.account_gen != generation || !s.merge.open {
                    return;
                }
                match result {
                    Ok((people, columns)) => {
                        s.merge.take(people, columns, true);
                        s.merge.source = None;
                        s.status.clear();
                    }
                    Err(e) => s.status = e,
                }
            });
            refresh_session(id);
        });
    });
}

fn send(id: u64) {
    let Some(db) = crate::DB.with(|c| c.borrow().clone()) else {
        return;
    };
    let work = with_session(id, |s| {
        if s.merge.busy || !s.merge.open {
            return None;
        }
        if let Some(why) = refusal(s) {
            s.status = why;
            return None;
        }
        if s.doc.is_composing() {
            s.doc.ime_cancel();
        }
        s.sync_inline_pictures();
        let people = s.merge.ready(&used(&s.subject, &s.doc));
        if people.is_empty() {
            return None;
        }
        if people.len() > MAX_PEOPLE {
            s.status = too_many();
            return None;
        }
        let cancel = s.begin_merge();
        s.status = i18n::tr("Preparing the messages…").into();
        let (req, _) = s.build_job("send", false, None);
        Some((
            s.account.clone(),
            s.account_gen,
            req["body"].clone(),
            people,
            s.held_files(),
            cancel,
        ))
    })
    .flatten();
    refresh_session(id);
    let Some((account, generation, body, people, files, cancel)) = work else {
        return;
    };
    std::thread::spawn(move || {
        let _hold = db.holders.hold(crate::holders::Holder::BackgroundTask);
        // The plan names these files; they have to stay until it is resolved.
        let _files = files;
        let wanted = || !cancel.is_cancelled();
        let result = queue(&db, &account, &body, &people, Utc::now(), &wanted)
            .map(|batch| {
                // They are in the Outbox, whether they can be counted or not.
                let all = MergeBatch {
                    total: people.len(),
                    waiting: people.len(),
                    ..Default::default()
                };
                (db.merge_batch(&account, &batch).unwrap_or(all), batch)
            })
            .map_err(|e| e.to_string());
        if result.is_err() {
            tracing::warn!(
                event = "merge.refused",
                people = people.len(),
                "Mail merge not queued"
            );
        }
        let _ = slint::invoke_from_event_loop(move || {
            with_session(id, |s| {
                if s.account_gen != generation {
                    return;
                }
                s.merge.busy = false;
                s.merge.sender = Value::Null;
                match result {
                    Ok((state, batch)) => {
                        // The same people are not chosen for a second time.
                        s.merge.people.iter_mut().for_each(|p| p.1 = false);
                        s.status = i18n::tr1("Messages waiting in the Outbox: {}", &state.total);
                        s.merge.watch(Some((batch, state)));
                    }
                    Err(e) => s.status = e,
                }
            });
            refresh_session(id);
        });
    });
}
