//! Sends the calendar, contact and task changes that waited for a connection.
//! Every write names the version it started from. When the server has a newer
//! one, both are kept and the user chooses; nothing is overwritten unasked.
use super::*;
use crate::store::organizer_queue::{
    MutationKind, MutationState, OrganizerKind, OrganizerMutation, Resolution,
};

#[cfg(test)]
mod tests;

/// Seconds before a change the server refused is tried again.
const REFUSED_PAUSE: i64 = 6 * 3600;
type Send<'a> = &'a mut dyn FnMut(Value) -> Result<Value>;

/// Whether the change may still go through later, so it is kept.
pub(super) fn may_wait(e: &(dyn std::error::Error + 'static)) -> bool {
    e.is::<Offline>() || e.is::<WorkerLost>()
}
/// Whether a change can wait at all. Merges check the server between two
/// writes, a series' occurrences exist only there, and a cancellation, a room
/// or an online meeting needs its answer now.
pub(super) fn deferrable(b: &Value, previous: &Value) -> bool {
    let series = |v: &Value| v["recurrence"].is_object() || v["seriesMasterId"].is_string();
    !series(b)
        && !series(previous)
        && !b["cancelNote"].is_string()
        && !b["room"].is_object()
        && !b["mergeSource"].is_object()
        && b["teams"] != true
}
/// The request with temporary IDs replaced by those the server has given.
pub(super) fn follow(
    s: &Store,
    account: &str,
    kind: &str,
    b: &Value,
    id: &str,
) -> Result<(Value, String)> {
    let mut b = b.clone();
    let id = s.organizer_id(account, kind, id)?;
    if let Some(named) = b["id"]
        .as_str()
        .map(|i| s.organizer_id(account, kind, i))
        .transpose()?
    {
        b["id"] = json!(named);
    }
    Ok((b, id))
}
/// The queue entry for a change that could not be sent. `sent` when it may
/// have reached the server all the same.
pub(super) fn waiting(
    account: &str,
    kind: &str,
    request: &Value,
    previous: &Value,
    sent: bool,
) -> Result<OrganizerMutation> {
    let collection =
        OrganizerKind::parse(kind).ok_or(crate::i18n::tr("Unsupported collection."))?;
    let id = val(request, "/id");
    let operation = match (request["remove"] == true, id.is_empty()) {
        (true, _) => MutationKind::Delete,
        (false, true) => MutationKind::Create,
        (false, false) => MutationKind::Update,
    };
    let mut kept = request.clone();
    if let Some(fields) = kept.as_object_mut() {
        for field in ["etag", "operation", "op", "kind", "id", "remove"] {
            fields.remove(field);
        }
    }
    if let Some(body) = kept["body"].as_object_mut() {
        body.remove("id");
    }
    let mut m = OrganizerMutation::new(account, "outlook", collection, operation, &id, kept)
        .based_on(previous);
    if let Some(operation) = request["operation"].as_str() {
        m.operation_id = operation.into();
    }
    if sent {
        m.state = MutationState::AwaitingReconciliation;
    }
    Ok(m)
}

/// Sends what is due, the oldest first. An item that can't go now holds back
/// no other; only a lost connection ends the round.
pub(super) fn drain(s: &Store, account: &str, kinds: &[OrganizerKind]) -> Result<()> {
    if s.organizer_queue(account)?.is_empty() || crate::connectivity::POLICY.paused() {
        return Ok(());
    }
    drain_with(s, account, kinds, Utc::now().timestamp(), &mut |request| {
        Transport::open(s, &s.config(account)?, request)?.read()
    })
}
fn drain_with(
    s: &Store,
    account: &str,
    kinds: &[OrganizerKind],
    now: i64,
    send: Send,
) -> Result<()> {
    let mut tried = HashSet::new();
    for kind in kinds {
        // Again while something went: what waited for it may go now.
        loop {
            let due: Vec<_> = s
                .organizer_due(account, *kind, now)?
                .into_iter()
                .filter(|m| tried.insert(m.sequence))
                .collect();
            if due.is_empty() {
                break;
            }
            for m in due {
                let _item = s.lock_event(account, &m.local_id);
                let Some(m) = s.begin_organizer(account, m.sequence)? else {
                    continue;
                };
                if let Err(e) = send_one(s, account, &m, send) {
                    if !settle_failure(s, account, &m, now, e.as_ref())? {
                        return Err(e);
                    }
                }
            }
        }
    }
    Ok(())
}

/// The server's word on a request that failed.
#[derive(Debug)]
struct Failed {
    status: Option<u64>,
    unreachable: bool,
    /// Whether the request could have changed the item.
    write: bool,
}
impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "The change could not be sent.")
    }
}
impl std::error::Error for Failed {}

/// Puts a change that failed back in line. False when the connection is down.
fn settle_failure(
    s: &Store,
    account: &str,
    m: &OrganizerMutation,
    now: i64,
    e: &(dyn std::error::Error + 'static),
) -> Result<bool> {
    let pause = now + (30_i64 << m.attempts.min(7)).min(3600);
    let (state, retry, online) = match e.downcast_ref::<Failed>() {
        Some(f) if f.unreachable => (
            if f.write {
                MutationState::AwaitingReconciliation
            } else {
                m.state
            },
            None,
            false,
        ),
        Some(f) => match f.status {
            // A new sign-in or permission may come at any time.
            Some(401 | 403) => (MutationState::Blocked, Some(pause), true),
            Some(408) | None => (
                if f.write {
                    MutationState::AwaitingReconciliation
                } else {
                    m.state
                },
                Some(pause),
                true,
            ),
            Some(429) => (m.state, Some(pause), true),
            Some(400..=499) => (MutationState::Blocked, Some(now + REFUSED_PAUSE), true),
            Some(_) => (
                if f.write {
                    MutationState::AwaitingReconciliation
                } else {
                    m.state
                },
                Some(pause),
                true,
            ),
        },
        // Paused before anything was sent, or the mail process was lost.
        None if e.is::<Offline>() => (m.state, None, false),
        None => (
            MutationState::AwaitingReconciliation,
            Some(pause),
            !e.is::<WorkerLost>(),
        ),
    };
    // An open outcome stays open until the server is asked.
    let state = if unsettled(m) {
        MutationState::AwaitingReconciliation
    } else {
        state
    };
    s.defer_organizer(account, m.sequence, state, retry)?;
    tracing::warn!(
        event = "organizer.deferred",
        kind = m.collection.name(),
        state = ?state,
        status = e.downcast_ref::<Failed>().and_then(|f| f.status),
        attempts = m.attempts,
        "A queued change waits"
    );
    Ok(online)
}
fn unsettled(m: &OrganizerMutation) -> bool {
    matches!(
        m.state,
        MutationState::InFlight | MutationState::AwaitingReconciliation
    )
}
fn ask(send: Send, request: Value, write: bool) -> Result<Value> {
    let answer = send(request)?;
    if answer["error"].is_string() {
        return Err(Box::new(Failed {
            status: answer["status"].as_u64(),
            unreachable: answer["unreachable"] == true,
            write,
        }));
    }
    Ok(answer)
}
/// Whether the server's item has every field a change set. Servers add
/// fields and write times with more digits.
fn holds(item: &Value, expected: &Value) -> bool {
    match (item, expected) {
        (_, Value::Null) => item.is_null() || *item == json!("") || *item == json!([]),
        (Value::Object(_), Value::Object(fields)) => {
            fields.iter().all(|(k, v)| holds(&item[k.as_str()], v))
        }
        (Value::Array(a), Value::Array(b)) => {
            a.len() == b.len() && a.iter().zip(b).all(|(a, b)| holds(a, b))
        }
        (Value::String(a), Value::String(b)) => {
            let plain = |s: &str| {
                s.split_once('.')
                    .filter(|(_, d)| d.bytes().all(|c| c == b'0'))
                    .map_or(s, |(t, _)| t)
                    .to_owned()
            };
            plain(a) == plain(b)
        }
        _ => item == expected,
    }
}

fn send_one(s: &Store, account: &str, m: &OrganizerMutation, send: Send) -> Result<()> {
    let request = |id: &str, more: Value| {
        let mut request = m.request.clone();
        request["op"] = json!("organizer");
        request["kind"] = json!(m.collection.name());
        request["id"] = json!(id);
        request["operation"] = json!(m.operation_id);
        request["since"] = json!(m.created_at);
        for (field, value) in more.as_object().into_iter().flatten() {
            request[field.as_str()] = value.clone();
        }
        request
    };
    let mut id = m.remote_id.clone().unwrap_or_default();
    let mut revision = json!(m.base_revision);
    let mut base = m.base.clone().unwrap_or_default();
    if unsettled(m) {
        if id.is_empty() {
            // An earlier create may have gone through without an answer.
            let body = if m.operation == MutationKind::Delete {
                m.request["created"].clone()
            } else {
                m.request["body"].clone()
            };
            let found = ask(
                send,
                request("", json!({"probe":true,"remove":false,"body":body})),
                false,
            )?["item"]
                .clone();
            match (found.is_object(), m.operation) {
                (false, MutationKind::Delete) => {
                    return s.acknowledge_organizer(account, m.sequence, None)
                }
                (false, _) => {}
                (true, MutationKind::Delete) => {}
                (true, _) if !m.edited => {
                    return s.acknowledge_organizer(account, m.sequence, Some(&found))
                }
                (true, _) => {}
            }
            if found.is_object() {
                id = val(&found, "/id");
                revision = crate::calendar::revision(&found);
                base = found;
            }
        } else {
            let now = ask(send, request(&id, json!({"current":true})), false)?;
            if now["missing"] == true {
                return if m.operation == MutationKind::Delete {
                    s.acknowledge_organizer(account, m.sequence, None)
                } else {
                    s.conflict_organizer(account, m.sequence, None)
                };
            }
            if crate::calendar::revision(&now["item"]) != revision {
                if m.operation != MutationKind::Delete && holds(&now["item"], &m.request["body"]) {
                    return s.acknowledge_organizer(account, m.sequence, Some(&now["item"]));
                }
                return s.conflict_organizer(account, m.sequence, Some(&now["item"]));
            }
        }
    }
    let remove = m.operation == MutationKind::Delete;
    let mut write = request(&id, json!({"remove":remove}));
    if !id.is_empty() {
        write["conditional"] = json!(true);
        write["etag"] = revision;
        write["base"] = base;
    }
    let answer = ask(send, write, true)?;
    if let Some(status) = answer["conflict"].as_u64() {
        if remove && status == 404 {
            return s.acknowledge_organizer(account, m.sequence, None);
        }
        let now = ask(send, request(&id, json!({"current":true})), false)?;
        let server = Some(&now["item"]).filter(|_| now["missing"] != true);
        if remove && server.is_none() {
            return s.acknowledge_organizer(account, m.sequence, None);
        }
        return s.conflict_organizer(account, m.sequence, server);
    }
    s.acknowledge_organizer(account, m.sequence, (!remove).then_some(&answer))
}

/// Carries out the choice made on a conflict and sends what it leaves to send.
pub(super) fn resolve(s: &Store, account: &str, b: &Value) -> Result<Value> {
    let choice = Resolution::parse(&val(b, "/choice"))
        .ok_or(crate::i18n::tr("Choose which version to keep."))?;
    let kind = s.resolve_organizer(account, &required(b, "/operation")?, choice)?;
    if drain(s, account, &[kind]).is_err() {
        // The choice is saved; it goes with the next sync.
        tracing::debug!(event = "organizer.resolve_waits", kind = kind.name());
    }
    Ok(json!({"ok":true,"resolved":true}))
}
