//! Sends the calendar, contact and task changes that waited for a connection.
//! Every write names the version it started from. When the server has a newer
//! one, both are kept and the user chooses; nothing is overwritten unasked.
use super::*;
use crate::store::organizer_queue::{
    revision as revision_of, MutationKind, MutationState, OrganizerKind, OrganizerMutation,
    Resolution,
};

#[cfg(test)]
mod tests;

/// Seconds before a change the server refused is tried again.
const REFUSED_PAUSE: i64 = 6 * 3600;
type Send<'a> = &'a mut dyn FnMut(Value) -> Result<Value>;

/// The server answered, but is too busy or broken to take the change now.
#[derive(Debug)]
struct Retryable {
    text: String,
    /// Whether the change may have been made all the same.
    unsettled: bool,
}
impl std::fmt::Display for Retryable {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}
impl std::error::Error for Retryable {}
/// The answer to a change the user waits for. A refusal that may pass is
/// told apart from one that is final.
fn answered(answer: Value) -> Result<Value> {
    let status = answer["status"]
        .as_u64()
        .filter(|_| answer["unreachable"] != true)
        .filter(|status| matches!(status, 408 | 429 | 500..=599));
    checked(answer).map_err(|e| -> Box<dyn std::error::Error> {
        match status {
            Some(status) => Box::new(Retryable {
                text: e.to_string(),
                unsettled: status != 429,
            }),
            None => e,
        }
    })
}
/// Whether the change may still go through later, so it is kept.
pub(super) fn may_wait(e: &(dyn std::error::Error + 'static)) -> bool {
    e.is::<Offline>() || e.is::<WorkerLost>() || e.is::<Retryable>()
}
/// Whether a change that failed so may have reached the server. One turned
/// away by a rate limit has not.
pub(super) fn unsettles(e: &(dyn std::error::Error + 'static)) -> bool {
    e.downcast_ref::<Retryable>().is_none_or(|r| r.unsettled)
}
/// Whether a change can wait at all. A series' occurrences exist only on the
/// server, and a cancellation, a room or an online meeting needs its answer
/// now.
pub(super) fn deferrable(b: &Value, previous: &Value) -> bool {
    let series = |v: &Value| v["recurrence"].is_object() || v["seriesMasterId"].is_string();
    !series(b)
        && !series(previous)
        && !b["cancelNote"].is_string()
        && !b["room"].is_object()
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
/// Asks a calendar or address book for what the user waits for.
pub(super) fn ask_now(s: &Store, account: &str, config: &Value, request: Value) -> Result<Value> {
    if request["provider"] != "caldav" {
        return answered(call_value(s, config, request)?);
    }
    let answer = caldav::dispatch(s, account, &request)?;
    if answer["conflict"].is_number() {
        return Err(crate::i18n::tr(
            "This event changed remotely. Refresh and reopen it before editing.",
        )
        .into());
    }
    answered(answer)
}
/// The queue entry for a change that could not be sent. The request names its
/// `provider`, `caldav` or `carddav`, unless it is Microsoft; `sent` when it
/// may have reached the server all the same.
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
        for field in [
            "etag",
            "provider",
            "operation",
            "op",
            "kind",
            "id",
            "remove",
        ] {
            fields.remove(field);
        }
    }
    if let Some(body) = kept["body"].as_object_mut() {
        body.remove("id");
    }
    let provider = request["provider"].as_str().unwrap_or("outlook");
    let mut m = OrganizerMutation::new(account, provider, collection, operation, &id, kept)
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
/// no other; only a lost connection ends the round. Returns why a category
/// change did not go, if one did not.
pub(super) fn drain(s: &Store, account: &str, kinds: &[OrganizerKind]) -> Result<Option<String>> {
    s.migrate_legacy_calendar_queue(account)?;
    if s.organizer_queue(account)?.is_empty() || crate::connectivity::POLICY.paused() {
        return Ok(None);
    }
    drain_with(s, account, kinds, Utc::now().timestamp(), &mut |request| {
        if request["provider"] == "caldav" {
            caldav::dispatch(s, account, &request)
        } else {
            call_value(s, &s.config(account)?, request)
        }
    })
}
fn drain_with(
    s: &Store,
    account: &str,
    kinds: &[OrganizerKind],
    now: i64,
    send: Send,
) -> Result<Option<String>> {
    let mut tried = HashSet::new();
    let mut refused = None;
    for kind in kinds {
        // Again while something went: what waited for it may go now.
        loop {
            let due: Vec<_> = s
                .organizer_due(account, *kind, now)?
                .into_iter()
                .filter(|m| !tried.contains(&m.sequence))
                .collect();
            if due.is_empty() {
                break;
            }
            for m in due {
                checkpoint()?;
                let _item = s.lock_event(account, &m.local_id);
                // Not to be sent now after all: a later round may find it due.
                let Some(m) = s.begin_organizer(account, m.sequence, now)? else {
                    continue;
                };
                tried.insert(m.sequence);
                if let Err(e) = send_one(s, account, &m, send) {
                    if m.only_categories() {
                        refused.get_or_insert_with(|| e.to_string());
                    }
                    if !settle_failure(s, account, &m, now, e.as_ref())? {
                        return Err(e);
                    }
                }
            }
        }
    }
    Ok(refused)
}

/// The server's word on a request that failed.
#[derive(Debug)]
struct Failed {
    text: String,
    status: Option<u64>,
    unreachable: bool,
    /// Whether the request could have changed the item.
    write: bool,
}
impl std::fmt::Display for Failed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.text)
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
        // Cut off by the user: the next round asks the server what became of it.
        None if e.is::<SyncCancelled>() => (MutationState::AwaitingReconciliation, None, false),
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
    // Setting categories twice does no harm, so nothing has to be looked up
    // first, and they are tried with every sync.
    let limited = e
        .downcast_ref::<Failed>()
        .is_some_and(|f| f.status == Some(429));
    let (state, retry) = if m.only_categories() && !limited {
        (MutationState::Pending, None)
    } else {
        (state, retry)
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
    m.ambiguous
        || matches!(
            m.state,
            MutationState::InFlight | MutationState::AwaitingReconciliation
        )
}
fn ask(send: Send, request: Value, write: bool) -> Result<Value> {
    let answer = send(request)?;
    if answer["error"].is_string() {
        return Err(Box::new(Failed {
            text: crate::i18n::tr_str(&val(&answer, "/error")).to_string(),
            status: answer["status"].as_u64(),
            unreachable: answer["unreachable"] == true,
            write,
        }));
    }
    if answer["refused"].is_string() {
        // The address book's own reason not to delete a duplicate: it is still there.
        return Err(Box::new(Failed {
            text: crate::i18n::tr(
                "CardDAV sync failed. Check the address book URL and refresh before editing.",
            )
            .into(),
            status: answer["status"].as_u64().filter(|status| *status >= 400),
            unreachable: false,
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

/// Whether the server's item is already what the change makes of it.
fn made(m: &OrganizerMutation, item: &Value) -> bool {
    use crate::contacts::Contact;
    let body = &m.request["body"];
    if m.collection == OrganizerKind::People {
        // A card says the same in its own words.
        let (mine, theirs) = (Contact::from_item(body), Contact::from_item(item));
        if mine.kept_in(&theirs) && theirs.kept_in(&mine) {
            return true;
        }
    }
    holds(item, body)
}
/// Whether the server's contact has everything of the two merged into it.
fn holds_both(m: &OrganizerMutation, item: &Value) -> bool {
    use crate::contacts::Contact;
    let expected = &m.request["mergeExpected"];
    !expected.is_object() || Contact::from_item(expected).kept_in(&Contact::from_item(item))
}
/// Takes the server's answer as the item, unless it lost part of a merge:
/// then the user chooses, and the duplicate stays until they have.
fn confirm(s: &Store, account: &str, m: &OrganizerMutation, answer: &Value) -> Result<()> {
    if holds_both(m, answer) {
        return s.acknowledge_organizer(account, m.sequence, Some(answer));
    }
    tracing::warn!(
        event = "contacts.merge_refused",
        reason = "incomplete",
        "The server kept only part of a merged contact"
    );
    s.conflict_organizer(account, m.sequence, Some(answer))
}

fn send_one(s: &Store, account: &str, m: &OrganizerMutation, send: Send) -> Result<()> {
    let request = |id: &str, more: Value| {
        let mut request = m.request.clone();
        request["op"] = json!("organizer");
        request["kind"] = json!(m.collection.name());
        request["id"] = json!(id);
        request["operation"] = json!(m.operation_id);
        request["provider"] = json!(m.provider);
        if let Some(fields) = request.as_object_mut() {
            // For the queue alone.
            for field in ["created", "restore", "mergeExpected"] {
                fields.remove(field);
            }
        }
        for (field, value) in more.as_object().into_iter().flatten() {
            request[field.as_str()] = value.clone();
        }
        request
    };
    let mut id = m.remote_id.clone().unwrap_or_default();
    let mut revision = json!(m.base_revision);
    let mut base = m.base.clone().unwrap_or_default();
    let mut list = m.request["listId"].clone();
    if unsettled(m) {
        if id.is_empty() {
            // An earlier create may have gone through without an answer.
            let body = match &m.request["created"] {
                Value::Null => m.request["body"].clone(),
                first => first.clone(),
            };
            let answer = ask(
                send,
                request("", json!({"probe":true,"remove":false,"body":body})),
                false,
            )?;
            if answer["ambiguous"] == true {
                // Any of them may be another's: none is touched, and none added.
                let next = Utc::now().timestamp() + REFUSED_PAUSE;
                return s.hold_ambiguous(account, m.sequence, next);
            }
            let found = answer["item"].clone();
            match (found.is_object(), m.operation) {
                (false, MutationKind::Delete) => {
                    return s.acknowledge_organizer(account, m.sequence, None)
                }
                (false, _) => s.create_anew(account, m.sequence)?,
                (true, MutationKind::Delete) => {}
                (true, _) if !m.edited => return confirm(s, account, m, &found),
                (true, _) => {}
            }
            if found.is_object() {
                id = val(&found, "/id");
                revision = revision_of(&found);
                if found["listId"].is_string() {
                    list = found["listId"].clone();
                }
                base = found;
            }
        } else {
            let now = ask(send, request(&id, json!({"current":true})), false)?;
            if now["missing"] == true {
                return if m.operation == MutationKind::Delete || m.only_categories() {
                    s.acknowledge_organizer(account, m.sequence, None)
                } else {
                    s.conflict_organizer(account, m.sequence, None)
                };
            }
            if revision_of(&now["item"]) != revision {
                if m.operation != MutationKind::Delete && made(m, &now["item"]) {
                    return confirm(s, account, m, &now["item"]);
                }
                return s.conflict_organizer(account, m.sequence, Some(&now["item"]));
            }
        }
    }
    let remove = m.operation == MutationKind::Delete;
    if remove && id.is_empty() {
        // Made and merged into another contact before it was ever sent.
        return s.acknowledge_organizer(account, m.sequence, None);
    }
    let mut write = request(&id, json!({"remove":remove}));
    if m.collection == OrganizerKind::Tasks {
        write["listId"] = list;
    }
    if !id.is_empty() {
        write["conditional"] = json!(true);
        write["etag"] = revision;
        write["base"] = base;
    }
    let answer = match ask(send, write, true) {
        Err(e)
            if m.only_categories()
                && e.downcast_ref::<Failed>()
                    .is_some_and(|f| matches!(f.status, Some(403 | 404))) =>
        {
            tracing::warn!(
                event = "organizer.categories_refused",
                "The server refused an event's categories"
            );
            return s.acknowledge_organizer(account, m.sequence, None);
        }
        answer => answer?,
    };
    if let Some(status) = answer["conflict"].as_u64() {
        if remove && status == 404 {
            return s.acknowledge_organizer(account, m.sequence, None);
        }
        let now = ask(send, request(&id, json!({"current":true})), false)?;
        let server = Some(&now["item"]).filter(|_| now["missing"] != true);
        if server.is_none() && (remove || m.only_categories()) {
            return s.acknowledge_organizer(account, m.sequence, None);
        }
        if let Some(now) = server.filter(|now| !remove && made(m, now)) {
            // An earlier try went through, or the same was done elsewhere.
            return confirm(s, account, m, now);
        }
        return s.conflict_organizer(account, m.sequence, server);
    }
    if remove {
        return s.acknowledge_organizer(account, m.sequence, None);
    }
    confirm(s, account, m, &answer)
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
