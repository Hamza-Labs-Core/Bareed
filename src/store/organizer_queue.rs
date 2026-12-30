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
        }
    }
    #[cfg(test)]
    pub fn can_copy(&self) -> bool {
        self.local.is_some()
    }
    /// Starts from the record as it was before the change.
    pub fn based_on(mut self, record: &Value) -> Self {
        if !record.is_null() {
            self.base_revision = crate::calendar::revision(record)
                .as_str()
                .map(str::to_owned);
            self.base = Some(record.clone());
        }
        self
    }
    fn runnable(&self, now: i64, waiting: &BTreeSet<String>) -> bool {
        self.state != MutationState::Conflict
            && self.retry_after.is_none_or(|at| at <= now)
            && self
                .depends_on
                .as_ref()
                .is_none_or(|id| !waiting.contains(id))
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
fn whole_body(kind: OrganizerKind, record: &Value) -> Value {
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
        ],
    };
    let mut out = json!({});
    for field in fields {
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
            let mut m = change.clone();
            let id = m.local_id.clone();
            let mut record = record.clone();
            if let Some(record) = &mut record {
                record["id"] = json!(id);
            }
            m.local = record.clone();
            let tx = self.synced_tx();
            // A mailbox removed meanwhile leaves nothing behind.
            tx.get_for_update(key(&["account", &account]), true)?
                .ok_or("Account missing")?;
            let mut cancelled = false;
            if let Some(old) = self.org_entry_tx(&tx, &account, kind, &id)? {
                let known =
                    old.state == MutationState::Pending || old.state == MutationState::Blocked;
                cancelled = old.operation == MutationKind::Create
                    && m.operation == MutationKind::Delete
                    && known;
                let mut next = old.clone();
                next.local = m.local.clone();
                next.retry_after = None;
                next.edited |= matches!(
                    old.state,
                    MutationState::InFlight | MutationState::AwaitingReconciliation
                );
                if old.state == MutationState::Blocked {
                    next.state = MutationState::Pending;
                }
                if m.operation == MutationKind::Delete {
                    next.operation = MutationKind::Delete;
                    next.request = m.request.clone();
                    if old.operation == MutationKind::Create {
                        // It may be on the server already: what to look for.
                        next.request["created"] = old.request["body"].clone();
                    }
                } else {
                    let mut body = old.request["body"].clone();
                    extend(&mut body, &m.request["body"]);
                    next.request["body"] = body;
                }
                if cancelled {
                    Self::drop_org_tx(&tx, &old)?;
                }
                m = next;
            }
            if !cancelled {
                self.put_org_tx(&tx, &mut m)?;
            }
            self.put_org_record_tx(&tx, &account, kind, &id, record.as_ref())?;
            self.commit(tx)?;
            Ok((m, record))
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
    #[cfg(test)]
    pub fn migrate_legacy_calendar_queue(&self, _account: &str) -> Result<()> {
        Ok(())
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
        let all = self.organizer_queue(account)?;
        let waiting: BTreeSet<_> = all.iter().map(|m| m.operation_id.clone()).collect();
        Ok(all
            .into_iter()
            .filter(|m| m.collection == kind && m.runnable(now, &waiting))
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
    /// was, or none when it is gone or no longer to be sent.
    pub fn begin_organizer(
        &self,
        account: &str,
        sequence: u64,
    ) -> Result<Option<OrganizerMutation>> {
        let before = std::cell::RefCell::new(None);
        self.change_org(account, sequence, |m| {
            *before.borrow_mut() = Some(m.clone());
            if m.state != MutationState::Conflict {
                m.state = MutationState::InFlight;
                m.attempts = m.attempts.saturating_add(1);
            }
        })?;
        Ok(before
            .into_inner()
            .filter(|m: &OrganizerMutation| m.state != MutationState::Conflict))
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
        let done = self.retrying(|| {
            let tx = self.synced_tx();
            let Some(raw) = tx.get_for_update(Self::org_queue_key(account, sequence), true)? else {
                return Ok(None);
            };
            let m: OrganizerMutation = serde_json::from_value(self.unpack(&raw)?)?;
            Self::drop_org_tx(&tx, &m)?;
            let mut id = m.local_id.clone();
            if m.operation == MutationKind::Delete {
                self.put_org_record_tx(&tx, account, m.collection, &id, None)?;
            } else {
                let mut record = m.local.clone().unwrap_or_else(|| json!({}));
                let answer = answer.cloned().unwrap_or_default();
                let categories = record["categories"].clone();
                extend(&mut record, &answer);
                // A category change still in its own queue is newer.
                if m.collection == OrganizerKind::Calendar
                    && tx.get(key(&["cal-dirty", account, &id]))?.is_some()
                {
                    record["categories"] = categories;
                }
                let named = val(&answer, "/id");
                if !named.is_empty() && named != id {
                    self.put_org_record_tx(&tx, account, m.collection, &id, None)?;
                    tx.put(
                        key(&["org-remapped", account, m.collection.name(), &id]),
                        self.pack(&json!({"id":named})),
                    )?;
                    self.remap_dependents_tx(&tx, account, &m, &named)?;
                    id = named;
                }
                self.put_org_record_tx(&tx, account, m.collection, &id, Some(&record))?;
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
                "A queued change reached the server"
            );
        }
        Ok(())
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
            if other.depends_on.as_deref() == Some(done.operation_id.as_str()) {
                other.depends_on = None;
            }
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
            if choice == Resolution::Local {
                m.state = MutationState::Pending;
                m.attempts = 0;
                if m.server_deleted {
                    if m.operation != MutationKind::Delete {
                        // Gone from the server: the user's version is made anew.
                        m.operation = MutationKind::Create;
                        m.operation_id = Uuid::new_v4().to_string();
                        m.remote_id = None;
                        m.request["body"] = whole_body(kind, m.local.as_ref().unwrap_or(&Value::Null));
                        m.created_at = Utc::now().timestamp();
                    }
                    m.base = None;
                    m.base_revision = None;
                } else {
                    let server = m.server.take().unwrap_or_default();
                    m.base_revision = crate::calendar::revision(&server).as_str().map(str::to_owned);
                    m.base = Some(server);
                }
                m.server = None;
                m.server_deleted = false;
                self.put_org_tx(&tx, &mut m)?;
            } else {
                Self::drop_org_tx(&tx, &m)?;
                let server = m.server.clone().map(|server| {
                    // The server sends no colour or list names; keep them.
                    let mut record = m.base.clone().unwrap_or_else(|| json!({}));
                    extend(&mut record, &server);
                    record
                });
                self.put_org_record_tx(&tx, account, kind, &m.local_id, server.as_ref())?;
                if let Some(local) = m.local.as_ref().filter(|_| choice == Resolution::Copy) {
                    let mut request = json!({"op":"organizer","kind":kind.name(),"remove":false,"body":whole_body(kind, local)});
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
                        for field in ["@odata.etag", "changeKey", "attendees"] {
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
    /// Folds a category change into an event that still waits to be sent.
    pub(super) fn fold_event_categories_tx(
        &self,
        tx: &Tx,
        account: &str,
        id: &str,
    ) -> Result<bool> {
        let Some(mut m) = self.org_entry_tx(tx, account, OrganizerKind::Calendar, id)? else {
            return Ok(false);
        };
        if m.operation == MutationKind::Delete {
            return Ok(false);
        }
        let Some(raw) = tx.get_for_update(Self::record_key(account, "calendar", id), true)? else {
            return Ok(false);
        };
        let categories = json!(crate::categories::names_of(&self.unpack(&raw)?));
        extend(&mut m.request["body"], &json!({"categories":categories}));
        if let Some(local) = &mut m.local {
            local["categories"] = categories;
        }
        self.put_org_tx(tx, &mut m)?;
        Ok(true)
    }
}
