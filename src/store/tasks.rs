//! Mail flags stay authoritative. Only extra task fields live in a side record.
use super::*;
use crate::calendar::LOCAL;
use chrono::{DateTime, Local, Utc};
use std::collections::HashSet;

pub const FLAG: &str = "@flag/";
/// Set while Microsoft refuses the steps kept here: the steps it has, as last
/// known. What differs from them is the user's own, and no refresh takes it.
pub const REFUSED: &str = "stepsLocal";
pub const EXTRA: [&str; 4] = ["myDay", "steps", "repeat", REFUSED];
pub fn restore_local(item: &mut Value, old: &Value) {
    for k in EXTRA {
        if let Some(x) = old.get(k) {
            item[k] = x.clone();
        }
    }
    // What the task's own service has no place for.
    for k in super::task_steps::kept_here(&val(item, "/id")) {
        if let Some(x) = old.get(k) {
            item[*k] = x.clone();
        }
    }
}
/// What a refresh keeps of the task here: the fields Microsoft has no word
/// for, the order of its steps, steps it was never sent, and every change to
/// its steps that it refused.
pub fn refreshed(item: &mut Value, old: &Value) {
    let theirs = item.get("steps").filter(|s| s.is_array()).cloned();
    restore_local(item, old);
    let Some(theirs) = theirs else {
        return;
    };
    if !old[REFUSED].is_array() {
        item["steps"] = merged(&theirs, &old["steps"]);
        return;
    }
    item["steps"] = rebased(&old["steps"], &old[REFUSED], &theirs);
    if steps_to_send(&item["steps"], &theirs) {
        item[REFUSED] = theirs;
    } else if let Some(fields) = item.as_object_mut() {
        // Made elsewhere in the meantime: nothing is only here any more.
        fields.remove(REFUSED);
    }
}
/// The steps Microsoft has of a task, as far as they are known here.
pub fn on_server(task: &Value) -> &Value {
    if task[REFUSED].is_array() {
        &task[REFUSED]
    } else {
        &task["steps"]
    }
}
fn steps(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn named(id: &Value) -> bool {
    id.as_str().is_some_and(|id| !id.is_empty())
}
fn with_id<'a>(all: &'a [Value], id: &Value) -> Option<&'a Value> {
    all.iter().find(|s| named(id) && s["id"] == *id)
}
/// Whether both steps say the same.
pub fn alike(a: &Value, b: &Value) -> bool {
    a["title"] == b["title"] && (a["done"] == true) == (b["done"] == true)
}
/// The place in `all` of the one step that must be `step`, which has no ID
/// yet: with its title and state, not in `known`, and no other like it.
fn only_one(all: &[Value], step: &Value, known: &[&Value]) -> Option<usize> {
    let known = |id: &Value| known.iter().any(|k| with_id(steps(k), id).is_some());
    let mut like = all
        .iter()
        .enumerate()
        .filter(|(_, s)| named(&s["id"]) && alike(s, step) && !known(&s["id"]));
    like.next()
        .filter(|_| like.next().is_none())
        .map(|(at, _)| at)
}
/// The place in `theirs` of the step that must be `step`, one of `ours`
/// without an ID: neither side has another like it, with an ID or without.
/// `known` has the others, as they are or as they were.
fn counterpart(theirs: &[Value], step: &Value, ours: &Value, known: &[&Value]) -> Option<usize> {
    let mut same = steps(ours).iter().filter(|s| alike(s, step));
    same.next().filter(|_| same.next().is_none())?;
    let other = |s: &Value| named(&s["id"]) && alike(s, step);
    if known.iter().any(|k| steps(k).iter().any(other)) {
        return None;
    }
    only_one(theirs, step, known)
}
/// The step `there` that must be `step`, one of `wanted` without an ID: it
/// went before its answer was lost. None if it could as well be another's:
/// if either side has a second one like it, or `base` knew one by another ID,
/// as after a try that went halfway. The IDs in `taken` belong to others.
pub fn arrived<'a>(
    step: &Value,
    wanted: &[Value],
    base: &[Value],
    there: &'a [Value],
    taken: &HashSet<String>,
) -> Option<&'a Value> {
    let mut own = wanted.iter().filter(|w| alike(w, step));
    own.next().filter(|_| own.next().is_none())?;
    let mut like = there
        .iter()
        .filter(|s| alike(s, step) && !taken.contains(&val(s, "/id")));
    let found = like.next().filter(|_| like.next().is_none())?;
    let other = |b: &Value| named(&b["id"]) && b["id"] != found["id"] && alike(b, step);
    (!base.iter().any(other)).then_some(found)
}
/// Whether `there` already has what makes `wanted` of `base`, each step on
/// its own, so that writing them would change nothing. Equal lists are not
/// enough: two steps of one name here and two there may be four.
pub fn steps_held(wanted: &Value, base: &Value, there: &Value) -> bool {
    let (wanted, base, there) = (steps(wanted), steps(base), steps(there));
    let mut taken: HashSet<String> = wanted
        .iter()
        .filter(|s| named(&s["id"]))
        .map(|s| val(s, "/id"))
        .collect();
    for step in wanted {
        if named(&step["id"]) {
            // One deleted there stays so, unless it was changed here.
            let now = with_id(there, &step["id"]).or_else(|| with_id(base, &step["id"]));
            if !now.is_some_and(|now| alike(now, step)) {
                return false;
            }
        } else if !val(step, "/title").is_empty() {
            let Some(found) = arrived(step, wanted, base, there, &taken) else {
                return false;
            };
            taken.insert(val(found, "/id"));
        }
    }
    // What was taken away here is gone there.
    !there
        .iter()
        .any(|s| with_id(base, &s["id"]).is_some() && !taken.contains(&val(s, "/id")))
}
/// `shown`, with the IDs its steps were given since by `now`.
pub fn recognized(shown: &Value, now: &Value) -> Value {
    let mut out = steps(shown).to_vec();
    let mut left = steps(now).to_vec();
    left.retain(|s| with_id(steps(shown), &s["id"]).is_none());
    for step in &mut out {
        let same = |s: &Value| s["title"] == step["title"];
        if named(&step["id"]) || left.iter().any(|s| !named(&s["id"]) && same(s)) {
            // Known already, or still on its way.
            continue;
        }
        if let Some(at) = counterpart(&left, step, shown, &[shown]) {
            step["id"] = left.remove(at)["id"].take();
        }
    }
    json!(out)
}
/// The changes that made `ours` of `base`, made to `theirs` instead: what was
/// added, changed or deleted on either side since stays so. Where both
/// changed the same thing of a step, ours counts.
pub fn rebased(ours: &Value, base: &Value, theirs: &Value) -> Value {
    if !theirs.is_array() {
        return json!(steps(ours));
    }
    let mut left = steps(theirs).to_vec();
    let mut out = vec![];
    for step in steps(ours) {
        if !named(&step["id"]) {
            // One of ours that arrived there before its answer was lost.
            let same = counterpart(&left, step, ours, &[base, ours]);
            out.push(same.map_or_else(|| step.clone(), |at| left.remove(at)));
            continue;
        }
        let before = with_id(steps(base), &step["id"]);
        match left.iter().position(|s| s["id"] == step["id"]) {
            Some(at) => {
                let mut now = left.remove(at);
                if let Some(before) = before {
                    for field in ["title", "done"] {
                        if step[field] != before[field] {
                            now[field] = step[field].clone();
                        }
                    }
                }
                out.push(now);
            }
            // Deleted there, and not changed here.
            None if before.is_some_and(|before| alike(before, step)) => {}
            None => out.push(step.clone()),
        }
    }
    let new = |s: &Value| named(&s["id"]) && with_id(steps(base), &s["id"]).is_none();
    out.extend(left.into_iter().filter(new));
    json!(out)
}
/// Notes in `steps`, and in what is `known` of the server's, the IDs in
/// `made`: `{at, id}` for each step that went before another one failed.
pub fn note_made(steps: &mut Value, known: &mut Value, made: &Value) {
    for new in made.as_array().into_iter().flatten() {
        let at = new["at"].as_u64().and_then(|at| usize::try_from(at).ok());
        let Some(step) = at.and_then(|at| steps.as_array_mut()?.get_mut(at)) else {
            continue;
        };
        if !step.is_object() || !named(&new["id"]) {
            continue;
        }
        step["id"] = new["id"].clone();
        if !known.is_array() {
            *known = json!([]);
        }
        if let Some(known) = known.as_array_mut() {
            known.push(step.clone());
        }
    }
}
fn merged(theirs: &Value, ours: &Value) -> Value {
    let mut left = steps(theirs).to_vec();
    let mut out = vec![];
    for step in steps(ours) {
        let at = if named(&step["id"]) {
            left.iter().position(|s| s["id"] == step["id"])
        } else {
            counterpart(&left, step, ours, &[ours])
        };
        match at {
            Some(at) => out.push(left.remove(at)),
            None if named(&step["id"]) => {}
            None => out.push(step.clone()),
        }
    }
    out.append(&mut left);
    json!(out)
}
/// The form's steps with the IDs of the ones they were before: by title and
/// state, by title, or where the title is new, by place, as a step renamed.
pub fn identified(new: &Value, before: &Value) -> Value {
    let mut out = steps(new).to_vec();
    let mut left: Vec<_> = steps(before).iter().map(Some).collect();
    for state in [true, false] {
        for step in &mut out {
            if step.get("id").is_some() {
                continue;
            }
            let same = left.iter().position(|b| {
                b.is_some_and(|b| b["title"] == step["title"] && (!state || alike(b, step)))
            });
            if let Some(before) = same.and_then(|at| left[at].take()) {
                step["id"] = before["id"].clone();
            }
        }
    }
    for (step, before) in out.iter_mut().zip(left) {
        if let Some(before) = before.filter(|_| step.get("id").is_none()) {
            step["id"] = before["id"].clone();
        }
    }
    for step in &mut out {
        if step["id"].is_null() {
            if let Some(fields) = step.as_object_mut() {
                fields.remove("id");
            }
        }
    }
    json!(out)
}
/// Whether both lists have the same steps, in any order: Microsoft keeps none.
pub fn same_steps(a: &Value, b: &Value) -> bool {
    let sorted = |v: &Value| {
        let mut all: Vec<_> = steps(v)
            .iter()
            .map(|s| (val(s, "/title"), s["done"] == true))
            .collect();
        all.sort();
        all
    };
    sorted(a) == sorted(b)
}
/// Whether steps have to be sent: they changed, or some never went.
pub fn steps_to_send(now: &Value, before: &Value) -> bool {
    !same_steps(now, before) || steps(now).iter().any(|s| s["id"].is_null())
}
pub fn instant(v: &Value) -> Option<DateTime<Utc>> {
    crate::calendar::instants(&Local, &json!({"start":v})).map(|p| p.0)
}
pub fn date(v: &Value) -> String {
    val(v, "/dueDateTime/dateTime").chars().take(10).collect()
}
pub fn today() -> String {
    Local::now().date_naive().to_string()
}
pub fn reminder(account: &str, v: &Value) -> Option<crate::reminders::Due> {
    if v["status"] == "completed" {
        return None;
    }
    let at = instant(if v["isReminderOn"] == true {
        &v["reminderDateTime"]
    } else {
        &v["dueDateTime"]
    })?;
    Some(crate::reminders::Due {
        key: format!(
            "{account}\u{1f}task\u{1f}{}\u{1f}{}",
            val(v, "/id"),
            at.timestamp()
        ),
        at,
        start: at,
        end: at.checked_add_signed(chrono::Duration::days(1))?,
        account: account.into(),
        // Only calendar reminders have an event to open or a meeting to join.
        event_id: String::new(),
        link: String::new(),
        subject: val(v, "/title"),
        location: String::new(),
        all_day: false,
    })
}
impl Store {
    pub(crate) fn source_entry(&self, account: &str, id: &str) -> Result<Entry> {
        let raw = self
            .db
            .get(key(&["brief", account, id]))?
            .ok_or(crate::i18n::tr("This item is no longer available."))?;
        Ok(Self::entry(&self.unpack(&raw)?))
    }
    pub fn flag_task(&self, account: &str, id: &str) -> Result<Value> {
        let source = id
            .strip_prefix(FLAG)
            .ok_or(crate::i18n::tr("This item is no longer available."))?;
        let mail = self.record(account, "Mail", source)?;
        if mail["flagged"] != true {
            return Err(crate::i18n::tr("This item is no longer available.").into());
        }
        let mut v = self
            .record_if_present(account, "flag-details", id)?
            .unwrap_or_else(|| json!({}));
        v["id"] = json!(id);
        v["source"] = json!(source);
        v["status"] = json!("notStarted");
        v["dueDateTime"] = mail["flag"]["dueDateTime"].clone();
        if !v["title"].is_string() {
            let title = val(&mail, "/subject");
            v["title"] = json!(if title.trim().is_empty() {
                crate::i18n::tr("(No title)").to_string()
            } else {
                title
            });
        }
        Ok(v)
    }
    pub fn task_values(&self, account: &str, cancel: &dyn Fn() -> bool) -> Result<Vec<Value>> {
        let mut rows = vec![];
        for hit in self.rows(key(&["record", account, "tasks"])) {
            if cancel() {
                return Ok(vec![]);
            }
            rows.push(self.unpack(&hit?.1)?);
        }
        for hit in self.rows(key(&["list", account, "@star"])) {
            if cancel() {
                return Ok(vec![]);
            }
            let (k, _) = hit?;
            if let Some(raw) = split_key(&k).get(4) {
                let id = format!("{FLAG}{}", String::from_utf8_lossy(raw));
                if let Ok(task) = self.flag_task(account, &id) {
                    rows.push(task);
                }
            }
        }
        Ok(rows)
    }
    pub fn task_page(
        &self,
        account: &str,
        query: &str,
        page: usize,
        cancel: &dyn Fn() -> bool,
    ) -> Result<Vec<Entry>> {
        let parts: Vec<_> = query.splitn(4, '\u{1f}').collect();
        let (view, list, sort, q) = match parts.as_slice() {
            [a, b, c, d] => (*a, *b, *c, *d),
            _ => ("", "", "", query),
        };
        let q = crate::search::normalize(q);
        let today = today();
        let mut rows = vec![];
        for owner in std::iter::once(account).chain((account != LOCAL).then_some(LOCAL)) {
            for v in self.task_values(owner, cancel)? {
                let done = v["status"] == "completed";
                let due = date(&v);
                let name = val(&v, "/listName");
                if !list.is_empty() && !name.eq_ignore_ascii_case(list) {
                    continue;
                }
                if !match view {
                    "My Day" => !done && v["myDay"] == today,
                    "Planned" => !done && !due.is_empty(),
                    "Flagged mail" => v["source"].is_string(),
                    "Important" => !done && v["importance"] == "high",
                    "Completed" => done,
                    "Active" => !done,
                    _ => true,
                } {
                    continue;
                }
                let title = val(&v, "/title");
                let state = crate::i18n::tr(if done {
                    "Completed"
                } else if v["source"].is_string() {
                    "Flagged mail"
                } else {
                    "Active"
                });
                let subtitle = [state.to_string(), name, due.clone()]
                    .into_iter()
                    .filter(|s| !s.is_empty())
                    .collect::<Vec<_>>()
                    .join(" · ");
                if !crate::search::normalize(&format!(
                    "{title} {subtitle} {} {}",
                    v["categories"],
                    val(&v, "/body/content")
                ))
                .contains(&q)
                {
                    continue;
                }
                rows.push((
                    due,
                    v["importance"] != "high",
                    Entry {
                        id: Self::entry_id(owner, account, val(&v, "/id")),
                        title,
                        subtitle,
                        ..Default::default()
                    },
                ));
            }
        }
        match sort {
            "Due date" => rows.sort_by(|a, b| (a.0.is_empty(), &a.0).cmp(&(b.0.is_empty(), &b.0))),
            "Title" => rows.sort_by_cached_key(|r| crate::search::normalize(&r.2.title)),
            "Importance" => rows.sort_by_key(|r| r.1),
            _ => {}
        }
        tracing::debug!(count = rows.len(), "task view loaded");
        Ok(rows
            .into_iter()
            .skip(page * PAGE)
            .take(PAGE + 1)
            .map(|r| r.2)
            .collect())
    }
}

pub fn advance(v: &mut Value) -> Result<()> {
    let days = match v["repeat"].as_str() {
        Some("Daily") => 1,
        Some("Weekly") => 7,
        _ => return Ok(()),
    };
    for field in ["dueDateTime", "reminderDateTime"] {
        if let Some(at) = instant(&v[field]) {
            let next = at
                .checked_add_signed(chrono::Duration::days(days))
                .ok_or(crate::i18n::tr("Choose a follow-up date."))?;
            v[field] =
                json!({"dateTime":next.format("%Y-%m-%dT%H:%M:%S").to_string(),"timeZone":"UTC"});
        }
    }
    v["status"] = json!("notStarted");
    if let Some(steps) = v["steps"].as_array_mut() {
        for step in steps {
            step["done"] = json!(false);
        }
    }
    Ok(())
}
