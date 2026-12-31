//! Tasks of accounts other than Microsoft's: which service keeps a task, and
//! reading them all again. Google Tasks goes through the mail process, tasks
//! on a CalDAV server through `caldav::vtodo`.
use super::*;
use crate::store::organizer_queue::{OrganizerKind, OrganizerMutation};
use crate::store::task_steps::{self, GOOGLE, GOOGLE_TASKS, VTODO};

/// Why a change to Google Tasks waits, and what the user can do about it.
pub(crate) const NEEDS_CONSENT: &str = "Bareed needs your permission to sync Google Tasks. In Tasks, choose Sync Google Tasks and allow it in your browser. Your changes are kept on this computer.";

/// The service a change to a task goes to. None when the task stays on this
/// computer. A new one goes to the service that has the list it names.
pub(super) fn keeper(
    s: &Store,
    account: &str,
    config: Option<&Value>,
    id: &str,
    list: &str,
) -> Result<Option<&'static str>> {
    let Some(config) = config.filter(|c| c["provider"] != "outlook") else {
        return Ok(None);
    };
    if let Some(keeper) = task_steps::keeper(id) {
        return Ok(Some(keeper));
    }
    if !id.is_empty() {
        // Made here a moment ago and still on its way, or kept here for good.
        let waiting = s
            .organizer_queue(account)?
            .into_iter()
            .find(|m| m.collection == OrganizerKind::Tasks && m.local_id == id);
        return Ok(waiting.and_then(|m| named(&m.provider)));
    }
    let lists = s.task_lists(account)?;
    let dav = s.dav_settings(account)?.is_some()
        && lists
            .iter()
            .any(|l| l["provider"] == VTODO && l["canEdit"] == true);
    let google = crate::provider::google::has_tasks_scope(config);
    let on_dav = lists
        .iter()
        .any(|l| l["provider"] == VTODO && val(l, "/name").to_lowercase() == list.to_lowercase());
    Ok(match (google, dav) {
        (true, true) if !list.is_empty() && on_dav => Some(VTODO),
        (true, _) => Some(GOOGLE_TASKS),
        (false, true) => Some(VTODO),
        (false, false) => None,
    })
}
fn named(provider: &str) -> Option<&'static str> {
    [GOOGLE_TASKS, VTODO].into_iter().find(|p| *p == provider)
}
/// Whether an account's tasks are kept by a service that can be asked again.
pub(super) fn syncs(s: &Store, account: &str, config: &Value) -> Result<bool> {
    Ok(config["provider"] != "outlook"
        && (crate::provider::google::has_tasks_scope(config) || s.dav_settings(account)?.is_some()))
}

/// Sends what waits, then reads the tasks again from each service that keeps
/// some. One that fails takes nothing from the other.
pub(super) fn refresh(s: &Store, account: &str, config: &Value) -> Result<()> {
    let queue = organizer_queue::drain(s, account, &[OrganizerKind::Tasks]);
    let mut failed = None;
    if crate::provider::google::has_tasks_scope(config) {
        if let Err(e) = google(s, account, config) {
            failed = Some(e);
        }
    }
    if let Some(settings) = s.dav_settings(account)? {
        if let Err(e) = caldav::vtodo::refresh(s, account, &settings) {
            failed.get_or_insert(e);
        }
    }
    if let Some(e) = failed {
        tracing::warn!(event = "tasks.refresh_failed", offline = e.is::<Offline>());
        return Err(e);
    }
    match queue {
        Ok(Some(told)) => Err(told.into()),
        _ => Ok(()),
    }
}
fn google(s: &Store, account: &str, config: &Value) -> Result<()> {
    let started = std::time::Instant::now();
    let version = s.organizer_version(account, "tasks")?;
    let mut t = Transport::open(s, config, json!({"op":"list-organizer","kind":"tasks"}))?;
    let mut seen = HashSet::new();
    let mut lists = 0;
    loop {
        let event = checked(t.read()?)?;
        if event["ok"] == true {
            break;
        }
        if let Some(found) = event["taskLists"].as_array() {
            lists = found.len();
            s.set_task_lists(account, GOOGLE_TASKS, found)?;
            continue;
        }
        let item = &event["item"];
        let id = required(item, "/id")?;
        s.cache_organizer(account, "tasks", &version, &id, Some(item))?;
        seen.insert(id);
    }
    drop(t);
    s.prune_organizer(account, "tasks", &version, &seen, &|v| {
        val(v, "/id").starts_with(GOOGLE)
    })?;
    tracing::info!(
        event = "tasks.refreshed",
        provider = "google",
        lists,
        tasks = seen.len(),
        elapsed_ms = started.elapsed().as_millis() as u64
    );
    Ok(())
}
/// The request of a change to a task that one of these services keeps: only
/// what changed of the fields it has a place for.
pub(super) fn request(request: &mut Value, keeper: &str, now: &Value, before: &Value) {
    request["provider"] = json!(keeper);
    if request["remove"] != true {
        request["body"] = task_steps::changes(keeper, now, before);
    }
}
/// Whether an edit changed anything its service keeps.
pub(super) fn sends(keeper: &str, now: &Value, before: &Value) -> bool {
    use crate::store::tasks::{on_server, steps_to_send};
    task_steps::changes(keeper, now, before)
        .as_object()
        .is_some_and(|c| !c.is_empty())
        || steps_to_send(&now["steps"], on_server(before))
}
/// What a queued create needs to be looked for: when it was made.
pub(super) fn mark(request: &mut Value, m: &OrganizerMutation) {
    if m.provider == GOOGLE_TASKS && request["probe"] == true {
        // Clocks differ a little.
        request["since"] = json!(m.created_at - 300);
    }
}
