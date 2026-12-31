//! Calendar, contact and task changes made while the provider was out of
//! reach. The changed record and the change to send are written together, so
//! a crash leaves both or neither. An item has one entry at most: later edits
//! fold into it. Callers hold the item's `lock_event` across a send, so an
//! edit never meets its own entry halfway out.
use super::*;
use serde::{Deserialize, Serialize};

/// What the IDs of items the provider has not named yet start with.
pub const TEMPORARY: &str = "pending-";
const FAMILIES: [&str; 3] = ["org-dirty", "org-tombstone", "org-conflict"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OrganizerKind {
    Calendar,
    People,
    Tasks,
}
impl OrganizerKind {
    pub const ALL: [Self; 3] = [Self::Calendar, Self::People, Self::Tasks];
    pub fn parse(kind: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.name() == kind)
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Calendar => "calendar",
            Self::People => "people",
            Self::Tasks => "tasks",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MutationKind {
    Create,
    Update,
    Delete,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum MutationState {
    Pending,
    /// On its way out. Found after a restart, its fate is unknown.
    InFlight,
    /// Sent, but no answer came: look on the server before sending again.
    AwaitingReconciliation,
    /// The server's copy changed too; the user chooses.
    Conflict,
    /// The server refused it. Tried again later, or after another edit.
    Blocked,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct OrganizerMutation {
    /// Also the marker a created item carries on the server.
    pub operation_id: String,
    pub account_id: String,
    pub provider: String,
    pub collection: OrganizerKind,
    pub container_id: String,
    pub local_id: String,
    pub remote_id: Option<String>,
    pub operation: MutationKind,
    pub base_revision: Option<String>,
    pub base: Option<Value>,
    pub local: Option<Value>,
    pub server: Option<Value>,
    pub server_deleted: bool,
    pub sequence: u64,
    pub state: MutationState,
    pub attempts: u32,
    pub retry_after: Option<i64>,
    /// An operation that must be acknowledged before this one is sent.
    pub depends_on: Option<String>,
    /// The provider request this becomes, without its revision.
    pub request: Value,
    pub created_at: i64,
    /// Edited after a send whose outcome is unknown: the server may hold the
    /// earlier version.
    #[serde(default)]
    pub edited: bool,
    /// The server has more than one item made by this change. It is looked
    /// for again, but never made a second time.
    #[serde(default)]
    pub ambiguous: bool,
}
/// The version of a record, as its server names it.
pub fn revision(record: &Value) -> Value {
    match crate::calendar::revision(record) {
        Value::Null => record["davEtag"]
            .as_str()
            .map(str::trim)
            .filter(|tag| !tag.is_empty())
            .map(|tag| json!(tag))
            .unwrap_or_default(),
        tag => tag,
    }
}
impl OrganizerMutation {
    pub fn new(
        account: &str,
        provider: &str,
        collection: OrganizerKind,
        operation: MutationKind,
        id: &str,
        request: Value,
    ) -> Self {
        let created = operation == MutationKind::Create;
        Self {
            operation_id: Uuid::new_v4().to_string(),
            account_id: account.into(),
            provider: provider.into(),
            collection,
            container_id: ["/calendar", "/listId"]
                .iter()
                .map(|p| val(&request, p))
                .find(|v| !v.is_empty())
                .unwrap_or_default(),
            local_id: if id.is_empty() {
                format!("{TEMPORARY}{}", uid())
            } else {
                id.into()
            },
            remote_id: (!created && !id.is_empty()).then(|| id.into()),
            operation,
            base_revision: None,
            base: None,
            local: None,
            server: None,
            server_deleted: false,
            sequence: 0,
            state: MutationState::Pending,
            attempts: 0,
            retry_after: None,
            depends_on: None,
            request,
            created_at: Utc::now().timestamp(),
            edited: false,
            ambiguous: false,
        }
    }
    /// Whether the change is of an event's categories alone. Those come from
    /// a renamed category, for many events at once: one the server refuses or
    /// no longer has is let go, as the next refresh brings its version.
    pub fn only_categories(&self) -> bool {
        self.collection == OrganizerKind::Calendar
            && self.operation == MutationKind::Update
            && self.request["body"]
                .as_object()
                .is_some_and(|fields| fields.len() == 1 && fields.contains_key("categories"))
    }
    /// Whether the change is of a task's steps alone. They are compared one
    /// by one with the server's, so the task's own version says nothing.
    pub fn only_steps(&self) -> bool {
        self.collection == OrganizerKind::Tasks
            && self.operation == MutationKind::Update
            && self.request["body"]
                .as_object()
                .is_some_and(|fields| fields.len() == 1 && fields.contains_key("steps"))
    }
    /// Whether there is a version of the user's to save beside the server's.
    pub fn can_copy(&self) -> bool {
        self.operation != MutationKind::Delete && self.local.is_some()
    }
    fn unsettled(&self) -> bool {
        self.ambiguous
            || matches!(
                self.state,
                MutationState::InFlight | MutationState::AwaitingReconciliation
            )
    }
    /// Starts from the record as it was before the change.
    pub fn based_on(mut self, record: &Value) -> Self {
        if !record.is_null() {
            self.base_revision = revision(record).as_str().map(str::to_owned);
            self.base = Some(record.clone());
        }
        self
    }
    /// Whether it may be sent now. One that waits for another is freed only
    /// when that one is acknowledged, not because it is nowhere to be found.
    fn runnable(&self, now: i64) -> bool {
        self.state != MutationState::Conflict
            && self.retry_after.is_none_or(|at| at <= now)
            && self.depends_on.is_none()
    }
}

/// How the user settles a conflict.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Resolution {
    Local,
    Server,
    /// The server's version stays; the user's becomes a new item beside it.
    Copy,
}
impl Resolution {
    pub fn parse(choice: &str) -> Option<Self> {
        match choice {
            "local" => Some(Self::Local),
            "server" => Some(Self::Server),
            "copy" => Some(Self::Copy),
            _ => None,
        }
    }
}

/// The fields a new item is made of, from the record Bareed keeps.
fn whole_body(provider: &str, kind: OrganizerKind, record: &Value) -> Value {
    let fields: &[&str] = match kind {
        OrganizerKind::Calendar => &[
            "subject",
            "body",
            "start",
            "end",
            "isAllDay",
            "location",
            "attendees",
            "reminderMinutesBeforeStart",
            "isReminderOn",
            "categories",
            "showAs",
            "sensitivity",
        ],
        OrganizerKind::People => &[
            "displayName",
            "companyName",
            "emailAddresses",
            "businessPhones",
            "homePhones",
            "mobilePhone",
            "homeAddress",
            "businessAddress",
            "otherAddress",
            "jobTitle",
            "department",
            "birthday",
            "personalNotes",
            "businessHomePage",
            "categories",
        ],
        OrganizerKind::Tasks => &[
            "title",
            "status",
            "dueDateTime",
            "reminderDateTime",
            "isReminderOn",
            "importance",
            "body",
            "categories",
            "recurrence",
            "steps",
        ],
    };
    let fields = if kind == OrganizerKind::Tasks && provider != "outlook" {
        super::task_steps::synced(provider)
    } else {
        fields
    };
    let mut out = json!({});
    // What only a CardDAV card holds.
    let more: &[&str] = if provider == "carddav" {
        &crate::contacts::KEPT
    } else {
        &[]
    };
    for field in fields.iter().chain(more) {
        if let Some(value) = record.get(*field).filter(|v| !v.is_null()) {
            out[*field] = value.clone();
        }
    }
    out
}
fn extend(into: &mut Value, from: &Value) {
    if !into.is_object() {
        *into = json!({});
    }
    if let (Some(into), Some(from)) = (into.as_object_mut(), from.as_object()) {
        into.extend(from.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
}
/// Replaces a temporary ID wherever a request names it.
fn rename_id(value: &mut Value, from: &str, to: &str) {
    match value {
        Value::String(s) if s == from => *s = to.to_owned(),
        Value::Array(items) => items.iter_mut().for_each(|v| rename_id(v, from, to)),
        Value::Object(fields) => fields.values_mut().for_each(|v| rename_id(v, from, to)),
        _ => {}
    }
}

impl Store {
    fn org_queue_key(account: &str, sequence: u64) -> Vec<u8> {
        key(&["org-queue", account, &format!("{sequence:016x}")])
    }
    fn org_marker(family: &str, account: &str, kind: OrganizerKind, id: &str) -> Vec<u8> {
        key(&[family, account, kind.name(), id])
    }
    fn org_entry_tx(
        &self,
        tx: &Tx,
        account: &str,
        kind: OrganizerKind,
        id: &str,
    ) -> Result<Option<OrganizerMutation>> {
        for family in ["org-dirty", "org-tombstone"] {
            if let Some(raw) =
                tx.get_for_update(Self::org_marker(family, account, kind, id), true)?
            {
                let sequence = u64::from_be_bytes(
                    raw.as_slice()
                        .try_into()
                        .map_err(|_| "Invalid queue sequence")?,
                );
                return tx
                    .get_for_update(Self::org_queue_key(account, sequence), true)?
                    .map(|v| Ok(serde_json::from_value(self.unpack(&v)?)?))
                    .transpose();
            }
        }
        Ok(None)
    }
    /// Writes an entry and the markers that keep a refresh off its item.
    fn put_org_tx(&self, tx: &Tx, m: &mut OrganizerMutation) -> Result<()> {
        if m.sequence == 0 {
            let k = key(&["org-seq", &m.account_id]);
            let last = match tx.get_for_update(&k, true)? {
                Some(raw) => u64::from_be_bytes(
                    raw.as_slice()
                        .try_into()
                        .map_err(|_| "Invalid queue sequence")?,
                ),
                None => 0,
            };
            m.sequence = last.checked_add(1).ok_or("Queue sequence overflow")?;
            tx.put(k, m.sequence.to_be_bytes())?;
        }
        let deleted = m.operation == MutationKind::Delete;
        let conflict = m.state == MutationState::Conflict;
        for (family, wanted) in FAMILIES.into_iter().zip([!deleted, deleted, conflict]) {
            let k = Self::org_marker(family, &m.account_id, m.collection, &m.local_id);
            if wanted {
                tx.put(k, m.sequence.to_be_bytes())?;
            } else {
                tx.delete(k)?;
            }
        }
        tx.put(
            Self::org_queue_key(&m.account_id, m.sequence),
            self.pack(&serde_json::to_value(&*m)?),
        )?;
        Ok(())
    }
    /// Whether an event's categories still wait to be sent.
    pub(super) fn org_sends_categories(&self, tx: &Tx, account: &str, id: &str) -> Result<bool> {
        let marker = Self::org_marker("org-dirty", account, OrganizerKind::Calendar, id);
        let Some(raw) = tx.get(marker)? else {
            return Ok(false);
        };
        let sequence = u64::from_be_bytes(
            raw.as_slice()
                .try_into()
                .map_err(|_| "Invalid queue sequence")?,
        );
        Ok(match tx.get(Self::org_queue_key(account, sequence))? {
            Some(raw) => self.unpack(&raw)?["request"]["body"]["categories"].is_array(),
            None => false,
        })
    }
    fn drop_org_tx(tx: &Tx, m: &OrganizerMutation) -> Result<()> {
        for family in FAMILIES {
            tx.delete(Self::org_marker(
                family,
                &m.account_id,
                m.collection,
                &m.local_id,
            ))?;
        }
        tx.delete(Self::org_queue_key(&m.account_id, m.sequence))?;
        Ok(())
    }
    fn put_org_record_tx(
        &self,
        tx: &Tx,
        account: &str,
        kind: OrganizerKind,
        id: &str,
        item: Option<&Value>,
    ) -> Result<()> {
        let k = Self::record_key(account, kind.name(), id);
        let old = tx
            .get_for_update(&k, true)?
            .map(|v| self.unpack(&v))
            .transpose()?;
        match item {
            Some(item) => {
                let mut item = item.clone();
                item["id"] = json!(id);
                tx.put(k, self.pack(&item))?;
                if kind == OrganizerKind::People {
                    self.update_contact_index_tx(tx, account, id, old.as_ref(), Some(&item))?;
                    self.invalidate_contact_avatars_tx(tx, account, old.as_ref(), Some(&item))?;
                }
            }
            None => {
                tx.delete(k)?;
                if kind == OrganizerKind::People {
                    self.update_contact_index_tx(tx, account, id, old.as_ref(), None)?;
                    self.invalidate_contact_avatars_tx(tx, account, old.as_ref(), None)?;
                }
            }
        }
        Self::mark_organizer_edit(tx, account, kind.name())
    }
    /// Whether a refresh must leave this item alone.
    pub(super) fn org_protected_tx(
        &self,
        tx: &Tx,
        account: &str,
        kind: &str,
        id: &str,
    ) -> Result<bool> {
        let Some(kind) = OrganizerKind::parse(kind) else {
            return Ok(false);
        };
        for family in FAMILIES {
            if tx
                .get(Self::org_marker(family, account, kind, id))?
                .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
    pub fn organizer_pending(&self, account: &str, kind: &str, id: &str) -> Result<bool> {
        let Some(kind) = OrganizerKind::parse(kind).filter(|_| !id.is_empty()) else {
            return Ok(false);
        };
        for family in FAMILIES {
            if self
                .db
                .get(Self::org_marker(family, account, kind, id))?
                .is_some()
            {
                return Ok(true);
            }
        }
        Ok(false)
    }
    /// The ID the provider gave an item created offline, or `id` itself.
    pub fn organizer_id(&self, account: &str, kind: &str, id: &str) -> Result<String> {
        if !id.starts_with(TEMPORARY) {
            return Ok(id.into());
        }
        Ok(
            match self.db.get(key(&["org-remapped", account, kind, id]))? {
                Some(raw) => val(&self.unpack(&raw)?, "/id"),
                None => id.into(),
            },
        )
    }

    /// Saves the user's change on this computer and queues it, in one
    /// durable write. `record` is the item as it now shows, none once deleted.
    pub fn queue_organizer(
        &self,
        change: OrganizerMutation,
        record: Option<Value>,
    ) -> Result<Value> {
        let (account, kind) = (change.account_id.clone(), change.collection);
        let saved = self.retrying(|| {
            let tx = self.synced_tx();
            // A mailbox removed meanwhile leaves nothing behind.
            tx.get_for_update(key(&["account", &account]), true)?
                .ok_or("Account missing")?;
            let saved = self.queue_org_tx(&tx, change.clone(), record.clone())?;
            self.commit(tx)?;
            Ok(saved)
        })?;
        self.changed(kind.name());
        let (m, record) = saved;
        tracing::info!(
            event = "organizer.queued",
            kind = kind.name(),
            operation = ?m.operation,
            state = ?m.state,
            "Saved a change to send later"
        );
        Ok(record.unwrap_or(Value::Null))
    }
    /// Queues a merge of two contacts: `keep` writes everything into one, and
    /// `delete` deletes the other. Both are saved in one write, and the second
    /// waits until the server is seen to have the first. `duplicate` is the
    /// record to be deleted, as the user saw it.
    pub fn queue_contact_merge(
        &self,
        keep: OrganizerMutation,
        record: Value,
        delete: OrganizerMutation,
        duplicate: &Value,
    ) -> Result<()> {
        let account = keep.account_id.clone();
        self.retrying(|| {
            let tx = self.synced_tx();
            tx.get_for_update(key(&["account", &account]), true)?
                .ok_or("Account missing")?;
            let stored = tx
                .get_for_update(Self::record_key(&account, "people", &delete.local_id), true)?
                .map(|raw| self.unpack(&raw))
                .transpose()?;
            if stored.as_ref() != Some(duplicate) {
                return Err(crate::i18n::tr("Contact changed. Review duplicates again.").into());
            }
            let waited =
                self.org_entry_tx(&tx, &account, OrganizerKind::People, &delete.local_id)?;
            let (first, _) = self.queue_org_tx(&tx, keep.clone(), Some(record.clone()))?;
            let mut second = delete.clone();
            second.depends_on = Some(first.operation_id);
            // What comes back if the user keeps the server's version instead.
            second.request["restore"] = json!({"record":duplicate,"change":waited});
            self.queue_org_tx(&tx, second, None)?;
            self.commit(tx)
        })?;
        self.changed("people");
        tracing::info!(
            event = "organizer.merge_queued",
            "Saved a contact merge to send later"
        );
        Ok(())
    }
    /// Adds a change to the queue, or folds it into the one its item has.
    fn queue_org_tx(
        &self,
        tx: &Tx,
        mut m: OrganizerMutation,
        mut record: Option<Value>,
    ) -> Result<(OrganizerMutation, Option<Value>)> {
        let (account, kind) = (m.account_id.clone(), m.collection);
        let id = m.local_id.clone();
        if let Some(record) = &mut record {
            record["id"] = json!(id);
        }
        m.local = record.clone();
        let mut cancelled = false;
        if let Some(old) = self.org_entry_tx(tx, &account, kind, &id)? {
            // One that may be on the server is looked for before anything else.
            let unsettled = old.unsettled();
            // A merged contact stays in line, to come back if the merge fails.
            cancelled = old.operation == MutationKind::Create
                && m.operation == MutationKind::Delete
                && !unsettled
                && old.state != MutationState::Conflict
                && m.depends_on.is_none();
            let mut next = old.clone();
            next.local = m.local.clone();
            next.retry_after = None;
            next.edited |= unsettled;
            if old.state == MutationState::Blocked {
                next.state = if unsettled {
                    MutationState::AwaitingReconciliation
                } else {
                    MutationState::Pending
                };
            }
            if m.depends_on.is_some() {
                next.depends_on = m.depends_on.clone();
            }
            // It may be on the server already, as it was first sent: that
            // is what to look for, not what it became since.
            let created = match &old.request["created"] {
                Value::Null => old.request["body"].clone(),
                first => first.clone(),
            };
            if m.operation == MutationKind::Delete {
                // What was merged into it is not in it on any server: its
                // duplicate comes back rather than go too.
                self.undo_merge_tx(tx, &account, &old.operation_id)?;
                next.operation = MutationKind::Delete;
                next.request = m.request.clone();
                if old.operation == MutationKind::Create {
                    next.request["created"] = created;
                }
            } else {
                if old.operation == MutationKind::Create && unsettled {
                    next.request["created"] = created;
                }
                if old.request["mergeExpected"].is_object() {
                    // What the server must hold follows the user's edits.
                    extend(&mut next.request["mergeExpected"], &m.request["body"]);
                }
                for field in ["verify", "mergeExpected"] {
                    if let Some(value) = m.request.get(field).filter(|v| !v.is_null()) {
                        next.request[field] = value.clone();
                    }
                }
                let mut body = old.request["body"].clone();
                extend(&mut body, &m.request["body"]);
                next.request["body"] = body;
            }
            if cancelled {
                Self::drop_org_tx(tx, &old)?;
            }
            m = next;
        }
        if !cancelled {
            self.put_org_tx(tx, &mut m)?;
        }
        self.put_org_record_tx(tx, &account, kind, &id, record.as_ref())?;
        Ok((m, record))
    }
    /// Every queued change of a mailbox, the oldest first.
    pub fn organizer_queue(&self, account: &str) -> Result<Vec<OrganizerMutation>> {
        self.rows(key(&["org-queue", account]))
            .map(|row| Ok(serde_json::from_value(self.unpack(&row?.1)?)?))
            .collect()
    }
    pub fn organizer_conflicts(&self, account: &str) -> Result<Vec<OrganizerMutation>> {
        Ok(self
            .organizer_queue(account)?
            .into_iter()
            .filter(|m| m.state == MutationState::Conflict)
            .collect())
    }
    /// What can be sent now. An item that waits holds back only itself and
    /// what depends on it.
    pub fn organizer_due(
        &self,
        account: &str,
        kind: OrganizerKind,
        now: i64,
    ) -> Result<Vec<OrganizerMutation>> {
        Ok(self
            .organizer_queue(account)?
            .into_iter()
            .filter(|m| m.collection == kind && m.runnable(now))
            .collect())
    }
    fn change_org(
        &self,
        account: &str,
        sequence: u64,
        change: impl Fn(&mut OrganizerMutation),
    ) -> Result<Option<OrganizerMutation>> {
        self.retrying(|| {
            let tx = self.synced_tx();
            let Some(raw) = tx.get_for_update(Self::org_queue_key(account, sequence), true)? else {
                return Ok(None);
            };
            let mut m: OrganizerMutation = serde_json::from_value(self.unpack(&raw)?)?;
            change(&mut m);
            self.put_org_tx(&tx, &mut m)?;
            self.commit(tx)?;
            Ok(Some(m))
        })
    }
    /// Claims an entry before it is sent. The claim is on disk first, so a
    /// crash is known to have left the outcome open. Returns the entry as it
    /// was, or none when it is gone or not to be sent now: since it was found
    /// due, it may have been deferred or made to wait for another.
    pub fn begin_organizer(
        &self,
        account: &str,
        sequence: u64,
        now: i64,
    ) -> Result<Option<OrganizerMutation>> {
        self.retrying(|| {
            let tx = self.synced_tx();
            let Some(raw) = tx.get_for_update(Self::org_queue_key(account, sequence), true)? else {
                return Ok(None);
            };
            let before: OrganizerMutation = serde_json::from_value(self.unpack(&raw)?)?;
            if !before.runnable(now) {
                return Ok(None);
            }
            let mut m = before.clone();
            m.state = MutationState::InFlight;
            m.attempts = m.attempts.saturating_add(1);
            self.put_org_tx(&tx, &mut m)?;
            self.commit(tx)?;
            Ok(Some(before))
        })
    }
    /// Puts an entry that did not go through back in line.
    pub fn defer_organizer(
        &self,
        account: &str,
        sequence: u64,
        state: MutationState,
        retry_after: Option<i64>,
    ) -> Result<()> {
        self.change_org(account, sequence, |m| {
            m.state = state;
            m.retry_after = retry_after;
        })?;
        Ok(())
    }
    /// Notes that an earlier create did not go through, so it is made now as
    /// it is now. From here on this is what to look for.
    pub fn create_anew(&self, account: &str, sequence: u64) -> Result<()> {
        self.change_org(account, sequence, |m| {
            m.edited = false;
            m.ambiguous = false;
            if let Some(fields) = m.request.as_object_mut() {
                fields.remove("created");
            }
        })?;
        Ok(())
    }
    /// Holds a change whose item can't be told apart on the server.
    pub fn hold_ambiguous(&self, account: &str, sequence: u64, retry_after: i64) -> Result<()> {
        self.change_org(account, sequence, |m| {
            m.ambiguous = true;
            m.state = MutationState::Blocked;
            m.retry_after = Some(retry_after);
        })?;
        tracing::warn!(
            event = "organizer.ambiguous",
            "More than one item on the server was made by one change"
        );
        Ok(())
    }
    /// Keeps what the change started from, the change, and the server's
    /// version side by side until the user chooses. `server` is none when the
    /// item was deleted there.
    pub fn conflict_organizer(
        &self,
        account: &str,
        sequence: u64,
        server: Option<&Value>,
    ) -> Result<()> {
        let kept = self.change_org(account, sequence, |m| {
            m.state = MutationState::Conflict;
            m.retry_after = None;
            m.server = server.cloned();
            m.server_deleted = server.is_none();
        })?;
        if let Some(m) = kept {
            self.changed(m.collection.name());
            tracing::warn!(
                event = "organizer.conflict",
                kind = m.collection.name(),
                operation = ?m.operation,
                server_deleted = m.server_deleted,
                "A queued change met a newer server version"
            );
        }
        Ok(())
    }
    /// The server has the change: its answer becomes the record, and an item
    /// it named takes that name wherever the temporary one was used.
    pub fn acknowledge_organizer(
        &self,
        account: &str,
        sequence: u64,
        answer: Option<&Value>,
    ) -> Result<()> {
        self.acknowledge(account, sequence, answer, None)
    }
    /// The server has the change, but still lacks what `later` holds. Both are
    /// noted in one write, so a crash can't forget what is left to send.
    pub fn acknowledge_and_queue_organizer(
        &self,
        account: &str,
        sequence: u64,
        answer: &Value,
        later: &OrganizerMutation,
    ) -> Result<()> {
        self.acknowledge(account, sequence, Some(answer), Some(later))
    }
    fn acknowledge(
        &self,
        account: &str,
        sequence: u64,
        answer: Option<&Value>,
        later: Option<&OrganizerMutation>,
    ) -> Result<()> {
        let done = self.retrying(|| {
            let tx = self.synced_tx();
            let Some((m, record)) = self.acknowledge_tx(&tx, account, sequence, answer)? else {
                return Ok(None);
            };
            if let Some(later) = later {
                self.queue_org_tx(&tx, later.clone(), record)?;
            }
            self.commit(tx)?;
            Ok(Some(m))
        })?;
        if let Some(m) = done {
            self.changed(m.collection.name());
            tracing::info!(
                event = "organizer.acknowledged",
                kind = m.collection.name(),
                operation = ?m.operation,
                attempts = m.attempts,
                more = later.is_some(),
                "A queued change reached the server"
            );
        }
        Ok(())
    }
    /// Takes an entry the server has out of the queue. Returns it with the
    /// record as it is now, or none when the entry was gone already.
    fn acknowledge_tx(
        &self,
        tx: &Tx,
        account: &str,
        sequence: u64,
        answer: Option<&Value>,
    ) -> Result<Option<(OrganizerMutation, Option<Value>)>> {
        let Some(raw) = tx.get_for_update(Self::org_queue_key(account, sequence), true)? else {
            return Ok(None);
        };
        let m: OrganizerMutation = serde_json::from_value(self.unpack(&raw)?)?;
        Self::drop_org_tx(tx, &m)?;
        let mut id = m.local_id.clone();
        if m.operation == MutationKind::Delete {
            self.put_org_record_tx(tx, account, m.collection, &id, None)?;
            // Nothing may go ahead on the strength of what is now gone.
            self.undo_merge_tx(tx, account, &m.operation_id)?;
            return Ok(Some((m, None)));
        }
        // The record as it is now: other work may have noted something on it.
        let mut record =
            match tx.get_for_update(Self::record_key(account, m.collection.name(), &id), true)? {
                Some(raw) => self.unpack(&raw)?,
                None => m.local.clone().unwrap_or_else(|| json!({})),
            };
        let mut answer = answer.cloned().unwrap_or_default();
        if m.collection == OrganizerKind::Tasks && answer["steps"].is_array() {
            if !m.request["body"]["steps"].is_array() {
                // This change was not about the steps: what was refused of
                // them earlier, or never sent, is still only here.
                tasks::refreshed(&mut answer, &record);
            }
            if let Some(fields) = record.as_object_mut() {
                fields.remove(tasks::REFUSED);
            }
        }
        extend(&mut record, &answer);
        let named = val(&answer, "/id");
        if !named.is_empty() && named != id {
            self.put_org_record_tx(tx, account, m.collection, &id, None)?;
            tx.put(
                key(&["org-remapped", account, m.collection.name(), &id]),
                self.pack(&json!({"id":named})),
            )?;
            self.remap_dependents_tx(tx, account, &m, &named)?;
            id = named;
        }
        self.put_org_record_tx(tx, account, m.collection, &id, Some(&record))?;
        // The server has it: what waited for it may go.
        for mut other in self.waiting_for_tx(tx, account, &m.operation_id)? {
            other.depends_on = None;
            self.put_org_tx(tx, &mut other)?;
        }
        Ok(Some((m, Some(record))))
    }
    fn remap_dependents_tx(
        &self,
        tx: &Tx,
        account: &str,
        done: &OrganizerMutation,
        named: &str,
    ) -> Result<()> {
        for row in self.rows(key(&["org-queue", account])) {
            let k = row?.0;
            let Some(raw) = tx.get_for_update(&k, true)? else {
                continue;
            };
            let mut other: OrganizerMutation = serde_json::from_value(self.unpack(&raw)?)?;
            if other.operation_id == done.operation_id {
                continue;
            }
            let before = other.clone();
            if other.container_id == done.local_id {
                other.container_id = named.into();
            }
            rename_id(&mut other.request, &done.local_id, named);
            for part in [&mut other.local, &mut other.base].into_iter().flatten() {
                rename_id(part, &done.local_id, named);
            }
            if other != before {
                self.put_org_tx(tx, &mut other)?;
                if let Some(local) = other.local.clone() {
                    self.put_org_record_tx(
                        tx,
                        account,
                        other.collection,
                        &other.local_id,
                        Some(&local),
                    )?;
                }
            }
        }
        Ok(())
    }
    /// Carries out the user's choice on one conflict; no other entry changes.
    pub fn resolve_organizer(
        &self,
        account: &str,
        operation_id: &str,
        choice: Resolution,
    ) -> Result<OrganizerKind> {
        let sequence = self
            .organizer_conflicts(account)?
            .into_iter()
            .find(|m| m.operation_id == operation_id)
            .map(|m| m.sequence)
            .ok_or_else(|| crate::i18n::tr("This conflict was already resolved."))?;
        let kind = self.retrying(|| {
            let tx = self.synced_tx();
            let raw = tx
                .get_for_update(Self::org_queue_key(account, sequence), true)?
                .ok_or_else(|| crate::i18n::tr("This conflict was already resolved."))?;
            let mut m: OrganizerMutation = serde_json::from_value(self.unpack(&raw)?)?;
            if m.state != MutationState::Conflict {
                return Err(crate::i18n::tr("This conflict was already resolved.").into());
            }
            let kind = m.collection;
            if choice == Resolution::Copy && !m.can_copy() {
                return Err(crate::i18n::tr("A deleted item cannot be saved as a copy.").into());
            }
            if choice == Resolution::Local {
                m.state = MutationState::Pending;
                m.attempts = 0;
                if m.server_deleted {
                    if m.operation != MutationKind::Delete {
                        // Gone from the server: the user's version is made anew.
                        m.operation = MutationKind::Create;
                        let before = std::mem::replace(&mut m.operation_id, Uuid::new_v4().to_string());
                        self.follow_org_tx(&tx, account, &before, &m.operation_id)?;
                        m.remote_id = None;
                        m.request["body"] = whole_body(&m.provider, kind, m.local.as_ref().unwrap_or(&Value::Null));
                        m.created_at = Utc::now().timestamp();
                    }
                    m.base = None;
                    m.base_revision = None;
                } else {
                    let server = m.server.take().unwrap_or_default();
                    m.base_revision = revision(&server).as_str().map(str::to_owned);
                    m.base = Some(server);
                }
                m.server = None;
                m.server_deleted = false;
                self.put_org_tx(&tx, &mut m)?;
            } else {
                Self::drop_org_tx(&tx, &m)?;
                self.undo_merge_tx(&tx, account, &m.operation_id)?;
                let server = m.server.clone().map(|server| {
                    // The server sends no colour or list names; keep them.
                    let mut record = m.base.clone().unwrap_or_else(|| json!({}));
                    extend(&mut record, &server);
                    record
                });
                self.put_org_record_tx(&tx, account, kind, &m.local_id, server.as_ref())?;
                if let Some(local) = m.local.as_ref().filter(|_| choice == Resolution::Copy) {
                    let mut request = json!({"op":"organizer","kind":kind.name(),"remove":false,"body":whole_body(&m.provider, kind, local)});
                    for field in ["calendar", "listId", "listName"] {
                        if let Some(value) = m.request.get(field) {
                            request[field] = value.clone();
                        }
                    }
                    // A second meeting would invite everyone again.
                    if let Some(body) = request["body"].as_object_mut() {
                        body.remove("attendees");
                    }
                    let mut copy = OrganizerMutation::new(account, &m.provider, kind, MutationKind::Create, "", request);
                    let mut record = local.clone();
                    if let Some(fields) = record.as_object_mut() {
                        for field in ["@odata.etag", "changeKey", "attendees", "davCard", "davEtag", "davRaw", "iCalUId"] {
                            fields.remove(field);
                        }
                    }
                    record["id"] = json!(copy.local_id);
                    copy.local = Some(record.clone());
                    self.put_org_tx(&tx, &mut copy)?;
                    self.put_org_record_tx(&tx, account, kind, &copy.local_id, Some(&record))?;
                }
            }
            self.commit(tx)?;
            Ok(kind)
        })?;
        self.changed(kind.name());
        tracing::info!(event = "organizer.resolved", kind = kind.name(), choice = ?choice, "Resolved a sync conflict");
        Ok(kind)
    }
    /// Has what waited for one operation wait for another.
    fn follow_org_tx(&self, tx: &Tx, account: &str, from: &str, to: &str) -> Result<()> {
        for mut other in self.waiting_for_tx(tx, account, from)? {
            other.depends_on = Some(to.to_owned());
            self.put_org_tx(tx, &mut other)?;
        }
        Ok(())
    }
    fn waiting_for_tx(
        &self,
        tx: &Tx,
        account: &str,
        operation_id: &str,
    ) -> Result<Vec<OrganizerMutation>> {
        let mut out = vec![];
        for row in self.rows(key(&["org-queue", account])) {
            let Some(raw) = tx.get_for_update(row?.0, true)? else {
                continue;
            };
            let other: OrganizerMutation = serde_json::from_value(self.unpack(&raw)?)?;
            if other.depends_on.as_deref() == Some(operation_id) {
                out.push(other);
            }
        }
        Ok(out)
    }
    /// The merged contact is not kept, so its duplicate comes back: deleting
    /// it now would lose what only it holds.
    fn undo_merge_tx(&self, tx: &Tx, account: &str, operation_id: &str) -> Result<()> {
        for other in self.waiting_for_tx(tx, account, operation_id)? {
            let restore = &other.request["restore"];
            if other.operation != MutationKind::Delete || !restore["record"].is_object() {
                continue;
            }
            Self::drop_org_tx(tx, &other)?;
            if restore["change"].is_object() {
                let mut before: OrganizerMutation =
                    serde_json::from_value(restore["change"].clone())?;
                self.put_org_tx(tx, &mut before)?;
            }
            self.put_org_record_tx(
                tx,
                account,
                other.collection,
                &other.local_id,
                Some(&restore["record"]),
            )?;
            tracing::info!(
                event = "organizer.merge_undone",
                "Kept a duplicate contact after its merge was given up"
            );
        }
        Ok(())
    }
    /// Queues the categories of `event`, which has them already. `before` is
    /// the event without the change. Joins a change that still waits.
    pub(super) fn queue_event_categories_tx(
        &self,
        tx: &Tx,
        account: &str,
        id: &str,
        calendar: &str,
        before: &Value,
        event: &Value,
    ) -> Result<()> {
        let categories = json!(crate::categories::names_of(event));
        if let Some(mut m) = self.org_entry_tx(tx, account, OrganizerKind::Calendar, id)? {
            if m.operation != MutationKind::Delete {
                extend(&mut m.request["body"], &json!({"categories":categories}));
                if let Some(local) = &mut m.local {
                    local["categories"] = categories;
                }
                self.put_org_tx(tx, &mut m)?;
            }
            return Ok(());
        }
        if !calendar.is_empty()
            && self
                .calendars(account)?
                .iter()
                .any(|c| c["id"] == calendar && c["canEdit"] == false)
        {
            return Ok(());
        }
        let mut request = json!({"body":{"categories":categories}});
        if !calendar.is_empty() {
            request["calendar"] = json!(calendar);
        }
        let mut m = OrganizerMutation::new(
            account,
            "outlook",
            OrganizerKind::Calendar,
            MutationKind::Update,
            id,
            request,
        )
        .based_on(before);
        m.local = Some(event.clone());
        self.put_org_tx(tx, &mut m)
    }
    /// Moves the category changes an earlier version queued on their own into
    /// this queue, where each names the version it started from. Safe to
    /// repeat: every change is moved and removed in one write.
    pub fn migrate_legacy_calendar_queue(&self, account: &str) -> Result<()> {
        let mut moved = 0_usize;
        for row in self.rows(key(&["cal-pending", account])) {
            let k = row?.0;
            self.retrying(|| {
                let tx = self.synced_tx();
                let Some(raw) = tx.get_for_update(&k, true)? else {
                    return Ok(());
                };
                let job = self.unpack(&raw)?;
                let id = val(&job, "/event");
                let record = tx.get_for_update(Self::record_key(account, "calendar", &id), true)?;
                if let Some(raw) = record {
                    let event = self.unpack(&raw)?;
                    let calendar = match val(&event, "/calendarId") {
                        named if named.is_empty() => val(&job, "/calendar"),
                        named => named,
                    };
                    let before = before_rename(&event, &job["action"]);
                    self.queue_event_categories_tx(&tx, account, &id, &calendar, &before, &event)?;
                }
                tx.delete(&k)?;
                tx.delete(key(&["cal-dirty", account, &id]))?;
                self.commit(tx)
            })?;
            moved += 1;
        }
        // Nothing counts these any more; one left over would hold an event's categories.
        for row in self.rows(key(&["cal-dirty", account])) {
            self.db.delete(row?.0)?;
        }
        if moved > 0 {
            tracing::info!(
                event = "organizer.legacy_moved",
                moved,
                "Moved queued category changes"
            );
        }
        Ok(())
    }
}
/// The event as it was before the category rename `action` tells of.
pub(super) fn before_rename(event: &Value, action: &Value) -> Value {
    let mut before = event.clone();
    let (old, new) = (val(action, "/old"), val(action, "/new"));
    if !old.is_empty() && !new.is_empty() {
        let names: Vec<String> = crate::categories::names_of(event)
            .into_iter()
            .map(|name| if name == new { old.clone() } else { name })
            .collect();
        before["categories"] = json!(names);
    }
    before
}
