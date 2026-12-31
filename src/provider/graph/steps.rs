//! The steps of a Microsoft To Do task (`checklistItems`), kept in Bareed as
//! `steps`: `{id, title, done}`, the oldest first.
//!
//! A task takes its steps one request at a time, apart from its own fields.
//! They are compared with what the user started from, so a step added or
//! ticked on another device meanwhile stays. A mailbox that can't tell the
//! steps leaves `steps` out, which means unknown, not none.
use super::*;
use crate::store::tasks::alike;
use std::collections::HashSet;

const STEPS: &str = "checklistItems";

fn steps_of(mut items: Vec<Value>) -> Vec<Value> {
    items.sort_by_cached_key(|item| val(item, "/createdDateTime"));
    items
        .iter()
        .map(|item| {
            kept(
                &val(item, "/id"),
                &val(item, "/displayName"),
                item["isChecked"] == true,
            )
        })
        .collect()
}
fn kept(id: &str, title: &str, done: bool) -> Value {
    json!({"id":id,"title":title,"done":done})
}
/// Drops the checklist from an answer that was not asked for it: it may not
/// be the whole of it.
pub(super) fn forget_checklist(task: &mut Value) {
    if let Some(fields) = task.as_object_mut() {
        fields.retain(|name, _| name != STEPS && !name.starts_with("checklistItems@"));
    }
}
/// Whether trying again would only fail again.
fn refused(e: &(dyn std::error::Error + 'static)) -> bool {
    !e.downcast_ref::<Status>()
        .is_some_and(|s| crate::provider::throttled(&s.1))
        && matches!(status_of(e), Some(400..=499))
        && !matches!(status_of(e), Some(401 | 408 | 409 | 412 | 423 | 429))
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

impl Graph {
    /// Turns the checklist that came with a task into its steps.
    fn take_steps(&self, task: &mut Value) -> Result<()> {
        let items = task.get_mut(STEPS).map(Value::take);
        let more = val(task, "/checklistItems@odata.nextLink");
        forget_checklist(task);
        let Some(Value::Array(mut items)) = items else {
            return Ok(());
        };
        if !more.is_empty() {
            self.pages(&more, &[], |item| {
                items.push(item);
                Ok(())
            })?;
        }
        task["steps"] = json!(steps_of(items));
        Ok(())
    }
    fn steps_at(&self, task: &str) -> Result<Vec<Value>> {
        let mut items = vec![];
        self.pages(&format!("{task}/{STEPS}"), &[], |item| {
            items.push(item);
            Ok(())
        })?;
        Ok(steps_of(items))
    }
    /// The tasks at `path` with their steps, and what else `expand` names.
    /// `known` turns false when the mailbox can't add the steps; its tasks
    /// then come without.
    pub(super) fn tasks_with_steps(
        &self,
        path: &str,
        fields: &[(&str, &str)],
        expand: &str,
        known: &mut bool,
        mut each: impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        if *known {
            let all = if expand.is_empty() {
                STEPS.to_owned()
            } else {
                format!("{expand},{STEPS}")
            };
            let mut query = fields.to_vec();
            query.push(("$expand", all.as_str()));
            let mut any = false;
            let read = self.pages(path, &query, |mut task| {
                any = true;
                self.take_steps(&mut task)?;
                each(task)
            });
            match read {
                Err(e) if !any && status_of(e.as_ref()) == Some(400) => *known = false,
                read => return read,
            }
        }
        let mut query = fields.to_vec();
        if !expand.is_empty() {
            query.push(("$expand", expand));
        }
        self.pages(path, &query, |mut task| {
            forget_checklist(&mut task);
            each(task)
        })
    }
    /// A task as Microsoft has it now, with its steps if it can tell them.
    pub(super) fn task_now(&self, path: &str) -> Result<Value> {
        match self.req("GET", path, &[("$expand", STEPS)], None) {
            Ok(mut task) => {
                self.take_steps(&mut task)?;
                Ok(task)
            }
            Err(e) if status_of(e.as_ref()) == Some(400) => {
                let mut task = self.req("GET", path, &[], None)?;
                forget_checklist(&mut task);
                match self.steps_at(path) {
                    Ok(steps) => task["steps"] = json!(steps),
                    Err(e) if crate::provider::unreachable(e.as_ref()) => return Err(e),
                    Err(_) => {}
                }
                Ok(task)
            }
            Err(e) => Err(e),
        }
    }

    /// Whether a request writes a task along with its steps.
    pub(super) fn writes_steps(data: &Value) -> bool {
        data["kind"] == "tasks"
            && data["body"]["steps"].is_array()
            && !["probe", "current", "remove"]
                .iter()
                .any(|k| data[*k] == true)
    }
    /// Writes a task, then its steps. `base.steps` are the ones the user
    /// started from. A task that was written stays written whatever becomes
    /// of its steps: when they did not all go, the answer has none, and
    /// `stepsLeft` says whether to `wait` and try them again or that they
    /// were `refused`. `stepsMade` then names those that did go, by their
    /// place in the request: `{at, id}`. A body of steps alone changes
    /// nothing else, whichever version the task is at.
    pub(super) fn task_with_steps(&self, data: &Value) -> Result<Value> {
        let mut rest = data.clone();
        let mut alone = false;
        if let Some(body) = rest["body"].as_object_mut() {
            body.remove("steps");
            alone = body.keys().all(|field| field == "id");
        }
        let mut id = val(data, "/id");
        let alone = alone && !id.is_empty();
        let mut task = if alone {
            json!({})
        } else {
            self.organizer(&rest)?
        };
        if task["conflict"].is_number() {
            return Ok(task);
        }
        let new = id.is_empty();
        let mut made = vec![];
        if new {
            id = val(&task, "/id");
            if id.is_empty() {
                // Made, but nowhere to put its steps.
                task["stepsLeft"] = json!("refused");
                return Ok(task);
            }
        }
        match self.save_steps(data, &id, new, alone, &mut task, &mut made) {
            Ok(()) => Ok(task),
            Err(e) if alone && made.is_empty() && !refused(e.as_ref()) => Err(e),
            Err(e) => {
                task["id"] = json!(id);
                task["stepsLeft"] = json!(if refused(e.as_ref()) {
                    "refused"
                } else {
                    "wait"
                });
                if !made.is_empty() {
                    task["stepsMade"] = json!(made);
                }
                if let Some(fields) = task.as_object_mut() {
                    fields.remove("steps");
                }
                Ok(task)
            }
        }
    }
    fn save_steps(
        &self,
        data: &Value,
        id: &str,
        new: bool,
        alone: bool,
        task: &mut Value,
        made: &mut Vec<Value>,
    ) -> Result<()> {
        let mut place = val(task, "/listId");
        if place.is_empty() {
            place = val(data, "/listId");
        }
        let tasks = if place.is_empty() {
            self.item_path("tasks")?
        } else {
            format!("/me/todo/lists/{}/tasks", quote(&place))
        };
        let path = format!("{tasks}/{}", quote(id));
        if alone {
            let found = self.current_item(
                "tasks",
                &path,
                &val(data, "/listId"),
                &val(data, "/listName"),
            )?;
            if found["missing"] == true {
                *task = json!({"conflict":404});
                return Ok(());
            }
            *task = found["item"].clone();
        }
        let there = match task["steps"].as_array() {
            Some(steps) => steps.clone(),
            None if new => vec![],
            None => self.steps_at(&path)?,
        };
        let wanted = list(&data["body"]["steps"]);
        let base = list(&data["base"]["steps"]);
        let written = self.write_steps(&path, wanted, base, &there, made);
        if !matches!(&written, Ok((_, false))) {
            // Every step makes a new version of its task. Without this the
            // next change here would look like a conflict with this one.
            if let Ok(now) = self.req("GET", &path, &[], None) {
                if now["@odata.etag"].is_string() {
                    task["@odata.etag"] = now["@odata.etag"].clone();
                }
            }
        }
        task["steps"] = json!(written?.0);
        Ok(())
    }
    /// Writes what differs between `wanted` and `base` to the steps that are
    /// `there`. Returns the steps as they are then, and whether any changed.
    /// `made` gets each new ID at once, so that none is lost to a failure.
    fn write_steps(
        &self,
        path: &str,
        wanted: &[Value],
        base: &[Value],
        there: &[Value],
        made: &mut Vec<Value>,
    ) -> Result<(Vec<Value>, bool)> {
        let one = |id: &str| format!("{path}/{STEPS}/{}", quote(id));
        // A step deleted on another device in the meantime has nothing to change.
        let gone = |answer: Result<Value>| match answer {
            Err(e) if matches!(status_of(e.as_ref()), Some(404 | 410)) => Ok(None),
            answer => answer.map(Some),
        };
        let mut found: Vec<Option<&Value>> = wanted
            .iter()
            .map(|step| with_id(there, &val(step, "/id")))
            .collect();
        let mut taken: HashSet<String> = found.iter().flatten().map(|s| val(s, "/id")).collect();
        let mut out = vec![];
        let mut wrote = false;
        for (at, (step, found)) in wanted.iter().zip(&mut found).enumerate() {
            let title = val(step, "/title");
            let id = val(step, "/id");
            let before = with_id(base, &id);
            if found.is_none() {
                if before.is_some_and(|b| b["title"] == step["title"] && done(b) == done(step)) {
                    // Deleted on another device, and not changed here.
                    continue;
                }
                if id.is_empty() {
                    // One that went through before its answer was lost, unless
                    // it could as well be another's, here or there.
                    let mut own = wanted
                        .iter()
                        .filter(|w| val(w, "/id").is_empty() && alike(w, step));
                    if own.next().is_some() && own.next().is_none() {
                        let mut like = there
                            .iter()
                            .filter(|s| alike(s, step) && !taken.contains(&val(s, "/id")));
                        *found = like.next().filter(|_| like.next().is_none());
                    }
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
                let body = json!({"displayName":title,"isChecked":done(step)});
                let new = self.req("POST", &format!("{path}/{STEPS}"), &[], Some(&body))?;
                wrote = true;
                made.push(json!({"at":at,"id":new["id"]}));
                out.push(kept(&val(&new, "/id"), &title, done(step)));
                continue;
            };
            let before = before.unwrap_or(now);
            let mut after = now.clone();
            let mut change = json!({});
            if step["title"] != before["title"]
                && step["title"] != now["title"]
                && !title.is_empty()
            {
                change["displayName"] = json!(title);
                after["title"] = json!(title);
            }
            if done(step) != done(before) && done(step) != done(now) {
                change["isChecked"] = json!(done(step));
                after["done"] = json!(done(step));
            }
            if change.as_object().is_some_and(|fields| !fields.is_empty()) {
                wrote = true;
                if gone(self.req("PATCH", &one(&val(now, "/id")), &[], Some(&change)))?.is_none() {
                    continue;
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
                gone(self.req("DELETE", &one(&id), &[], None))?;
                wrote = true;
            } else {
                // Added on another device: not the user's to lose.
                out.push(step.clone());
            }
        }
        Ok((out, wrote))
    }
}
