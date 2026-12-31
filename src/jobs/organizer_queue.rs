//! Sends the calendar, contact and task changes that waited for a connection.
//! Every write names the version it started from. When the server has a newer
//! one, both are kept and the user chooses; nothing is overwritten unasked.
use super::*;
use crate::store::organizer_queue::{
    revision as revision_of, MutationKind, MutationState, OrganizerKind, OrganizerMutation,
    Resolution,
};
use crate::store::task_steps::{GOOGLE_TASKS, VTODO};
use crate::store::tasks;

#[cfg(test)]
mod tests;

/// Seconds before a change the server refused is tried again.
const REFUSED_PAUSE: i64 = 6 * 3600;
/// Seconds before the steps of a task that was saved are tried again.
const STEPS_PAUSE: i64 = 60;
type Send<'a> = &'a mut dyn FnMut(Value) -> Result<Value>;

/// The server answered, but is too busy or broken to take the change now.
#[derive(Debug)]
struct Retryable {
    text: String,
    /// Whether the change may have been made all the same.
    unsettled: bool,
    /// Whether it waits for the user, who must be told what to do.
    permission: bool,
}
impl std::fmt::Display for Retryable {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.text)
    }
}
impl std::error::Error for Retryable {}
/// The answer to a change the user waits for. A refusal that may pass is
/// told apart from one that is final.
fn answered(answer: Value, tasks: bool) -> Result<Value> {
    // A task waits for the permission or sign-in it needs, and is not lost.
    let permission = tasks && matches!(answer["status"].as_u64(), Some(401 | 403));
    let status = answer["status"]
        .as_u64()
        .filter(|_| answer["unreachable"] != true)
        .filter(|status| permission || matches!(status, 408 | 429 | 500..=599));
    checked(answer).map_err(|e| -> Box<dyn std::error::Error> {
        match status {
            Some(status) => Box::new(Retryable {
                text: e.to_string(),
                unsettled: status != 429 && !permission,
                permission,
            }),
            None => e,
        }
    })
}
/// Whether the change may still go through later, so it is kept.
pub(super) fn may_wait(e: &(dyn std::error::Error + 'static)) -> bool {
    e.is::<Offline>() || e.is::<WorkerLost>() || e.is::<Retryable>()
}
/// What the user must do before a change that was kept can be sent.
pub(super) fn waits_for(e: &(dyn std::error::Error + 'static)) -> Option<String> {
    e.downcast_ref::<Retryable>()
        .filter(|r| r.permission)
        .map(|r| r.text.clone())
}
/// Whether a change that failed so may have reached the server. One turned
/// away by a rate limit has not.
pub(super) fn unsettles(e: &(dyn std::error::Error + 'static)) -> bool {
    e.downcast_ref::<Retryable>().is_none_or(|r| r.unsettled)
}
/// Whether a change can wait at all. A series' occurrences exist only on the
/// server, and a cancellation, a room, an online meeting or the rest of a
/// series that is split needs its answer now.
pub(super) fn deferrable(b: &Value, previous: &Value) -> bool {
    let series = |v: &Value| v["recurrence"].is_object() || v["seriesMasterId"].is_string();
    !series(b)
        && !series(previous)
        && !b["cancelNote"].is_string()
        && !b["room"].is_object()
        && b["teams"] != true
        && b["sendNow"] != true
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
    let service = val(&request, "/provider");
    if service == GOOGLE_TASKS || service == VTODO {
        let answer = if service == VTODO {
            caldav::vtodo::dispatch(s, account, &request)?
        } else {
            call_value(s, config, request)?
        };
        if answer["conflict"].is_number() {
            return Err(crate::i18n::tr(
                "This task changed remotely. Refresh the tasks and try again.",
            )
            .into());
        }
        return answered(answer, true);
    }
    if service != "caldav" {
        return answered(call_value(s, config, request)?, false);
    }
    let answer = caldav::dispatch(s, account, &request)?;
    if answer["conflict"].is_number() {
        return Err(crate::i18n::tr(
            "This event changed remotely. Refresh and reopen it before editing.",
        )
        .into());
    }
    answered(answer, false)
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
            // Kept whole, as the entry's own.
            "base",
        ] {
            fields.remove(field);
        }
    }
    if let Some(body) = kept["body"].as_object_mut() {
        body.remove("id");
    }
    let mut base = previous.clone();
    if collection == OrganizerKind::Tasks && base[tasks::REFUSED].is_array() {
        // It starts from what the server has, not from what it refused.
        base["steps"] = base[tasks::REFUSED].take();
    }
    let provider = request["provider"].as_str().unwrap_or("outlook");
    let mut m =
        OrganizerMutation::new(account, provider, collection, operation, &id, kept).based_on(&base);
    if let Some(operation) = request["operation"].as_str() {
        m.operation_id = operation.into();
    }
    if sent {
        m.state = MutationState::AwaitingReconciliation;
    }
    Ok(m)
}

/// What becomes of the steps of a task that was saved without them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum StepsLeft {
    Wait,
    Refused,
}
/// What to tell when Microsoft refuses the steps of a task it took.
pub(super) fn steps_refused() -> String {
    crate::i18n::tr(
        "Task saved, but Microsoft To Do didn't accept its steps. They stay on this computer.",
    )
    .to_owned()
}
/// Takes the word on a task's steps out of the server's answer. `sent` says
/// whether any were on their way. Those of `steps` that went all the same get
/// their IDs, and are added to what is `known` to be on the server.
pub(super) fn take_steps_left(
    answer: &mut Value,
    steps: &mut Value,
    known: &mut Value,
    sent: bool,
) -> Option<StepsLeft> {
    let mut take = |field: &str| answer.as_object_mut().and_then(|a| a.remove(field));
    let (left, made) = (take("stepsLeft"), take("stepsMade").unwrap_or_default());
    let left = match left {
        Some(left) if left == "refused" => StepsLeft::Refused,
        Some(_) => StepsLeft::Wait,
        None => {
            if sent {
                tracing::info!(
                    event = "tasks.steps_synced",
                    steps = answer["steps"].as_array().map_or(0, Vec::len)
                );
            }
            return None;
        }
    };
    tasks::note_made(steps, known, &made);
    tracing::warn!(
        event = "tasks.steps_left",
        outcome = ?left,
        made = made.as_array().map_or(0, Vec::len),
        "A task was saved without all of its steps"
    );
    Some(left)
}
/// The queue entry for `steps` of the task that was `saved` without them.
/// `before` are the steps the server was last known to have.
pub(super) fn steps_later(
    account: &str,
    saved: &Value,
    steps: &Value,
    before: &Value,
    now: i64,
) -> Result<OrganizerMutation> {
    let mut request = json!({"id":saved["id"],"listId":saved["listId"],"listName":saved["listName"],
        "body":{"steps":steps}});
    if let Some(keeper) = crate::store::task_steps::keeper(&val(saved, "/id")) {
        request["provider"] = json!(keeper);
    }
    let mut base = saved.clone();
    base[tasks::REFUSED] = Value::Null;
    base["steps"] = before.clone();
    let mut m = waiting(account, "tasks", &request, &base, false)?;
    m.retry_after = Some(now + STEPS_PAUSE);
    Ok(m)
}

/// Sends what is due, the oldest first. An item that can't go now holds back
/// no other; only a lost connection ends the round. Returns what the user
/// must be told: why a category change did not go, or that the steps of a task
/// were refused.
pub(super) fn drain(s: &Store, account: &str, kinds: &[OrganizerKind]) -> Result<Option<String>> {
    s.migrate_legacy_calendar_queue(account)?;
    if s.organizer_queue(account)?.is_empty() || crate::connectivity::POLICY.paused() {
        return Ok(None);
    }
    drain_with(s, account, kinds, Utc::now().timestamp(), &mut |request| {
        if request["provider"] == "caldav" {
            caldav::dispatch(s, account, &request)
        } else if request["provider"] == VTODO {
            caldav::vtodo::dispatch(s, account, &request)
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
                match send_one(s, account, &m, now, send) {
                    Ok(told) => refused = refused.or(told),
                    Err(e) => {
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
    let Some(fields) = body.as_object() else {
        return holds(item, body);
    };
    steps_held(m, item)
        && fields
            .iter()
            .all(|(field, v)| field == "steps" || holds(&item[field.as_str()], v))
}
/// Whether the server's task has the steps of a change, or the change has
/// none to send. One that says nothing of its steps may lack them.
fn steps_held(m: &OrganizerMutation, item: &Value) -> bool {
    let steps = &m.request["body"]["steps"];
    let base = m.base.as_ref().map_or(&Value::Null, |base| &base["steps"]);
    m.collection != OrganizerKind::Tasks
        || !steps.is_array()
        || !tasks::steps_to_send(steps, base)
        || item["steps"].is_array() && tasks::steps_held(steps, base, &item["steps"])
}
/// Whether nothing but its steps is left to send of a change to a task: the
/// server has the rest, or the user left it as it was.
fn only_steps_left(m: &OrganizerMutation, item: &Value) -> bool {
    let body = &m.request["body"];
    m.collection == OrganizerKind::Tasks
        && body["steps"].is_array()
        && body.as_object().into_iter().flatten().all(|(field, v)| {
            let field = field.as_str();
            field == "steps"
                || holds(&item[field], v)
                || m.base.as_ref().is_some_and(|base| holds(&base[field], v))
        })
}
/// Those of the steps found with a task that its own create must have put
/// there: the only one there, and the only one sent, with its title and
/// state. Any other may be someone else's, so it is left alone.
fn created_steps(found: &Value, sent: &Value) -> Value {
    let all = |steps: &Value| steps.as_array().cloned().unwrap_or_default();
    let (found, sent) = (all(found), all(sent));
    let one = |steps: &[Value], step: &Value| {
        let mut like = steps.iter().filter(|s| tasks::alike(s, step));
        like.next().is_some() && like.next().is_none()
    };
    let ours = |step: &&Value| one(&found, step) && one(&sent, step);
    json!(found.iter().filter(ours).collect::<Vec<_>>())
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

/// Takes the server's answer to a write. Steps it was too busy for wait in
/// line on their own; the task itself has gone. Steps it refused stay here,
/// and what to tell the user of them is returned.
fn finish(
    s: &Store,
    account: &str,
    m: &OrganizerMutation,
    mut answer: Value,
    base_steps: &Value,
    now: i64,
) -> Result<Option<String>> {
    let mut steps = m.request["body"]["steps"].clone();
    let mut known = base_steps.clone();
    let sent = steps.is_array();
    let Some(left) = take_steps_left(&mut answer, &mut steps, &mut known, sent) else {
        return confirm(s, account, m, &answer).map(|()| None);
    };
    if sent {
        answer["steps"] = steps.clone();
    }
    if left == StepsLeft::Refused {
        answer[tasks::REFUSED] = json!(known.as_array().cloned().unwrap_or_default());
        s.acknowledge_organizer(account, m.sequence, Some(&answer))?;
        return Ok(Some(steps_refused()));
    }
    let id = val(&answer, "/id");
    let later = steps_later(account, &answer, &steps, &known, now)?;
    // A task made just now goes by another name from here on.
    let _item = (id != m.local_id).then(|| s.lock_event(account, &id));
    s.acknowledge_and_queue_organizer(account, m.sequence, &answer, &later)?;
    Ok(None)
}

fn send_one(
    s: &Store,
    account: &str,
    m: &OrganizerMutation,
    now: i64,
    send: Send,
) -> Result<Option<String>> {
    // What is settled without a word to the user.
    let quiet = |done: Result<()>| done.map(|()| None);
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
        task_sync::mark(&mut request, m);
        request
    };
    let mut id = m.remote_id.clone().unwrap_or_default();
    let mut revision = json!(m.base_revision);
    let mut base = m.base.clone().unwrap_or_default();
    let mut list = m.request["listId"].clone();
    // Whether to write the steps and nothing else of a task.
    let mut alone = m.only_steps();
    if unsettled(m) && !alone {
        if id.is_empty() {
            // An earlier create may have gone through without an answer.
            let body = match &m.request["created"] {
                Value::Null => m.request["body"].clone(),
                first => first.clone(),
            };
            let first_steps = body["steps"].clone();
            let answer = ask(
                send,
                request("", json!({"probe":true,"remove":false,"body":body})),
                false,
            )?;
            if answer["ambiguous"] == true {
                // Any of them may be another's: none is touched, and none added.
                let next = Utc::now().timestamp() + REFUSED_PAUSE;
                return quiet(s.hold_ambiguous(account, m.sequence, next));
            }
            let found = answer["item"].clone();
            match (found.is_object(), m.operation) {
                (false, MutationKind::Delete) => {
                    return quiet(s.acknowledge_organizer(account, m.sequence, None))
                }
                (false, _) => s.create_anew(account, m.sequence)?,
                (true, MutationKind::Delete) => {}
                (true, _) if !m.edited && steps_held(m, &found) => {
                    return quiet(confirm(s, account, m, &found))
                }
                // The task went through before its steps did, or without a
                // word on them.
                (true, _) => alone = !m.edited,
            }
            if found.is_object() {
                id = val(&found, "/id");
                revision = revision_of(&found);
                if found["listId"].is_string() {
                    list = found["listId"].clone();
                }
                base = found;
                if base["steps"].is_array() {
                    base["steps"] = created_steps(&base["steps"], &first_steps);
                }
            }
        } else {
            let there = ask(send, request(&id, json!({"current":true})), false)?;
            if there["missing"] == true {
                return quiet(
                    if m.operation == MutationKind::Delete || m.only_categories() {
                        s.acknowledge_organizer(account, m.sequence, None)
                    } else {
                        s.conflict_organizer(account, m.sequence, None)
                    },
                );
            }
            if revision_of(&there["item"]) != revision {
                if m.operation != MutationKind::Delete && made(m, &there["item"]) {
                    return quiet(confirm(s, account, m, &there["item"]));
                }
                if m.operation == MutationKind::Delete || !only_steps_left(m, &there["item"]) {
                    let theirs = Some(&there["item"]);
                    return quiet(s.conflict_organizer(account, m.sequence, theirs));
                }
                alone = true;
            }
        }
    }
    let remove = m.operation == MutationKind::Delete;
    if remove && id.is_empty() {
        // Made and merged into another contact before it was ever sent.
        return quiet(s.acknowledge_organizer(account, m.sequence, None));
    }
    let base_steps = base["steps"].clone();
    // Written whatever the version: every step is compared on its own.
    let steps_alone = |list: &Value| {
        let body = json!({"steps":m.request["body"]["steps"]});
        request(
            &id,
            json!({"remove":false,"listId":list,"base":{"steps":base_steps},"body":body}),
        )
    };
    let mut write = request(&id, json!({"remove":remove}));
    if m.collection == OrganizerKind::Tasks {
        write["listId"] = list.clone();
    }
    if !id.is_empty() {
        write["conditional"] = json!(true);
        write["etag"] = revision;
        write["base"] = base;
    }
    if alone {
        write = steps_alone(&list);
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
            return quiet(s.acknowledge_organizer(account, m.sequence, None));
        }
        answer => answer?,
    };
    if let Some(status) = answer["conflict"].as_u64() {
        if remove && status == 404 {
            return quiet(s.acknowledge_organizer(account, m.sequence, None));
        }
        let there = ask(send, request(&id, json!({"current":true})), false)?;
        let server = Some(&there["item"]).filter(|_| there["missing"] != true);
        if server.is_none() && (remove || m.only_categories() || m.only_steps()) {
            return quiet(s.acknowledge_organizer(account, m.sequence, None));
        }
        if let Some(item) = server.filter(|item| !remove && made(m, item)) {
            // An earlier try went through, or the same was done elsewhere.
            return quiet(confirm(s, account, m, item));
        }
        if server.is_some_and(|item| !remove && only_steps_left(m, item)) {
            let answer = ask(send, steps_alone(&list), true)?;
            if answer["conflict"].is_number() {
                return quiet(s.conflict_organizer(account, m.sequence, None));
            }
            return finish(s, account, m, answer, &base_steps, now);
        }
        return quiet(s.conflict_organizer(account, m.sequence, server));
    }
    if remove {
        return quiet(s.acknowledge_organizer(account, m.sequence, None));
    }
    finish(s, account, m, answer, &base_steps, now)
}

/// Carries out the choice made on a conflict and sends what it leaves to send.
pub(super) fn resolve(s: &Store, account: &str, b: &Value) -> Result<Value> {
    let choice = Resolution::parse(&val(b, "/choice"))
        .ok_or(crate::i18n::tr("Choose which version to keep."))?;
    let kind = s.resolve_organizer(account, &required(b, "/operation")?, choice)?;
    let mut answer = json!({"ok":true,"resolved":true});
    match drain(s, account, &[kind]) {
        Ok(None) => {}
        Ok(Some(told)) => answer["note"] = json!(told),
        // The choice is saved; it goes with the next sync.
        Err(_) => tracing::debug!(event = "organizer.resolve_waits", kind = kind.name()),
    }
    Ok(answer)
}
