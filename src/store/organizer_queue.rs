//! Calendar, contact and task changes made while the provider was out of
//! reach. Their shape only: nothing is kept in the queue yet.
use super::*;
use serde::{Deserialize, Serialize};

/// What the IDs of items the provider has not named yet start with.
pub const TEMPORARY: &str = "pending-";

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
    pub fn based_on(self, _record: &Value) -> Self {
        self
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

const MISSING: &str = "Offline changes are not kept yet";

impl Store {
    /// The ID the provider gave an item created offline, or `id` itself.
    pub fn organizer_id(&self, _account: &str, _kind: &str, id: &str) -> Result<String> {
        Ok(id.into())
    }
    pub fn queue_organizer(
        &self,
        _change: OrganizerMutation,
        _record: Option<Value>,
    ) -> Result<Value> {
        Err(MISSING.into())
    }
    pub fn organizer_queue(&self, _account: &str) -> Result<Vec<OrganizerMutation>> {
        Ok(vec![])
    }
    pub fn organizer_conflicts(&self, _account: &str) -> Result<Vec<OrganizerMutation>> {
        Ok(vec![])
    }
    pub fn begin_organizer(
        &self,
        _account: &str,
        _sequence: u64,
    ) -> Result<Option<OrganizerMutation>> {
        Ok(None)
    }
    pub fn conflict_organizer(
        &self,
        _account: &str,
        _sequence: u64,
        _server: Option<&Value>,
    ) -> Result<()> {
        Err(MISSING.into())
    }
    pub fn resolve_organizer(
        &self,
        _account: &str,
        _operation_id: &str,
        _choice: Resolution,
    ) -> Result<OrganizerKind> {
        Err(MISSING.into())
    }
}
