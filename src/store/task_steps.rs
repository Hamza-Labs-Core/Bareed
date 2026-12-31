//! Tasks kept by Google or a CalDAV server: which fields each of them has a
//! place for, and what to write there when the steps of a task change.
use super::tasks::arrived;
use super::val;
use crate::Result;
use serde_json::{json, Value};
use std::collections::HashSet;

/// What the IDs of Google's tasks start with here.
pub const GOOGLE: &str = "gtask:";
/// What the IDs of a CalDAV server's tasks start with here.
pub const DAV: &str = "dav:";
/// The `provider` a queued change to Google Tasks names.
pub const GOOGLE_TASKS: &str = "gtasks";
/// The `provider` a queued change to a CalDAV task names.
pub const VTODO: &str = "vtodo";

/// The service that keeps a task, by its ID. None for one that is kept here
/// or by Microsoft.
pub fn keeper(id: &str) -> Option<&'static str> {
    if id.starts_with(GOOGLE) {
        Some(GOOGLE_TASKS)
    } else if id.starts_with(DAV) {
        Some(VTODO)
    } else {
        None
    }
}
const ALL: [&str; 7] = [
    "title",
    "status",
    "dueDateTime",
    "body",
    "importance",
    "categories",
    "steps",
];
/// The fields of a task its service keeps. All others stay on this computer.
pub fn synced(provider: &str) -> &'static [&'static str] {
    match provider {
        GOOGLE_TASKS => &["title", "status", "dueDateTime", "body", "steps"],
        _ => &ALL,
    }
}
/// The fields a refresh must not take from a task, for its service has no
/// place for them.
pub fn kept_here(id: &str) -> &'static [&'static str] {
    match keeper(id) {
        Some(GOOGLE_TASKS) => &[
            "importance",
            "categories",
            "reminderDateTime",
            "isReminderOn",
        ],
        Some(_) => &["reminderDateTime", "isReminderOn"],
        None => &[],
    }
}
fn same(field: &str, a: &Value, b: &Value) -> bool {
    let empty = |v: &Value| v.is_null() || *v == json!("") || *v == json!([]);
    match field {
        "body" => val(a, "/content") == val(b, "/content"),
        "importance" => {
            let level = |v: &Value| v.as_str().unwrap_or("normal").to_owned();
            level(a) == level(b)
        }
        _ => a == b || empty(a) && empty(b),
    }
}
/// What an edit changed of the fields the service keeps, without the steps.
/// For a new task, everything it has.
pub fn changes(provider: &str, now: &Value, before: &Value) -> Value {
    let mut out = json!({});
    for field in synced(provider).iter().filter(|f| **f != "steps") {
        if !same(field, &now[*field], &before[*field]) {
            out[*field] = now[*field].clone();
        }
    }
    out
}

fn list(steps: &Value) -> &[Value] {
    steps.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn with_id<'a>(steps: &'a [Value], id: &str) -> Option<&'a Value> {
    steps.iter().find(|s| !id.is_empty() && s["id"] == id)
}
fn done(step: &Value) -> bool {
    step["done"] == true
}

/// One write to the steps of a task.
#[derive(Debug, PartialEq)]
pub enum StepWrite<'a> {
    /// Answers with the ID of the new step.
    Create {
        title: &'a str,
        done: bool,
    },
    Change {
        id: &'a str,
        title: Option<&'a str>,
        done: Option<bool>,
    },
    Delete {
        id: &'a str,
    },
}
/// Makes the steps that are `there` into those `wanted`, which began as
/// `base`. Every step is compared on its own, so what another device did in
/// the meantime stays. `made` gets each new ID at once, by its place in
/// `wanted`, so that none is lost to a failure. `send` returns the ID of a
/// created step, and none for a step that is gone.
pub fn write_steps(
    wanted: &Value,
    base: &Value,
    there: &Value,
    made: &mut Vec<Value>,
    mut send: impl FnMut(StepWrite) -> Result<Option<String>>,
) -> Result<Vec<Value>> {
    let (wanted, base, there) = (list(wanted), list(base), list(there));
    let mut found: Vec<Option<&Value>> = wanted
        .iter()
        .map(|step| with_id(there, &val(step, "/id")))
        .collect();
    let mut taken: HashSet<String> = found.iter().flatten().map(|s| val(s, "/id")).collect();
    let mut out = vec![];
    for (at, (step, found)) in wanted.iter().zip(&mut found).enumerate() {
        let (title, id) = (val(step, "/title"), val(step, "/id"));
        let before = with_id(base, &id);
        if found.is_none() {
            if before.is_some_and(|b| b["title"] == step["title"] && done(b) == done(step)) {
                // Deleted on another device, and not changed here.
                continue;
            }
            if id.is_empty() {
                *found = arrived(step, wanted, base, there, &taken);
            }
            if let Some(now) = *found {
                taken.insert(val(now, "/id"));
                made.push(json!({"at":at,"id":now["id"]}));
            }
        }
        let Some(now) = *found else {
            if title.is_empty() {
                continue;
            }
            let new = send(StepWrite::Create {
                title: &title,
                done: done(step),
            })?
            .unwrap_or_default();
            made.push(json!({"at":at,"id":new}));
            out.push(json!({"id":new,"title":title,"done":done(step)}));
            continue;
        };
        let before = before.unwrap_or(now);
        let title = Some(title.as_str()).filter(|t| {
            !t.is_empty() && step["title"] != before["title"] && step["title"] != now["title"]
        });
        let state = (done(step) != done(before) && done(step) != done(now)).then_some(done(step));
        let mut after = now.clone();
        if title.is_some() || state.is_some() {
            let id = val(now, "/id");
            let change = StepWrite::Change {
                id: &id,
                title,
                done: state,
            };
            if send(change)?.is_none() {
                continue;
            }
            if let Some(title) = title {
                after["title"] = json!(title);
            }
            if let Some(state) = state {
                after["done"] = json!(state);
            }
        }
        out.push(after);
    }
    for step in there {
        let id = val(step, "/id");
        if taken.contains(&id) {
            continue;
        }
        if with_id(base, &id).is_some() {
            send(StepWrite::Delete { id: &id })?;
        } else {
            // Added on another device: not the user's to lose.
            out.push(step.clone());
        }
    }
    Ok(out)
}
/// The answer for a task that was saved, by what became of its steps: they
/// are in it, or wait to be sent again (see `organizer_queue`).
pub fn answer(mut task: Value, steps: Result<Vec<Value>>, made: Vec<Value>) -> Value {
    match steps {
        Ok(steps) => task["steps"] = json!(steps),
        Err(_) => {
            task["stepsLeft"] = json!("wait");
            if !made.is_empty() {
                task["stepsMade"] = json!(made);
            }
            if let Some(fields) = task.as_object_mut() {
                fields.remove("steps");
            }
        }
    }
    task
}
/// Whether a request writes the steps of a saved task and nothing else.
pub fn steps_alone(data: &Value) -> bool {
    data["body"]["steps"].is_array()
        && !val(data, "/id").is_empty()
        && data["body"]
            .as_object()
            .is_some_and(|b| b.keys().all(|k| k == "steps" || k == "id"))
}

/// The task lists of an account, as their service last told them.
impl super::Store {
    pub fn task_lists(&self, account: &str) -> Result<Vec<Value>> {
        Ok(
            match self.db.get(super::key(&["calendars", account, "tasks"]))? {
                Some(data) => self.unpack(&data)?.as_array().cloned().unwrap_or_default(),
                None => vec![],
            },
        )
    }
    /// Notes the lists of one service, and leaves those of the other.
    pub fn set_task_lists(&self, account: &str, provider: &str, lists: &[Value]) -> Result<()> {
        let k = super::key(&["calendars", account, "tasks"]);
        self.retrying(|| {
            let tx = self.tx();
            let mut all = match tx.get_for_update(&k, true)? {
                Some(data) => self.unpack(&data)?.as_array().cloned().unwrap_or_default(),
                None => vec![],
            };
            all.retain(|l| l["provider"] != provider);
            for l in lists {
                let mut l = l.clone();
                l["provider"] = json!(provider);
                all.push(l);
            }
            tx.put(&k, self.pack(&json!(all)))?;
            self.commit(tx)
        })
    }
}
