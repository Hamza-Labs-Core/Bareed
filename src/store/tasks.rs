//! Mail flags stay authoritative. Only extra task fields live in a side record.
use super::*;
use crate::calendar::LOCAL;
use chrono::{DateTime, Local, Utc};

pub const FLAG: &str = "@flag/";
pub const EXTRA: [&str; 3] = ["myDay", "steps", "repeat"];
pub fn restore_local(item: &mut Value, old: &Value) {
    for k in EXTRA {
        if let Some(x) = old.get(k) {
            item[k] = x.clone();
        }
    }
}
/// What a refresh keeps of the task here: the fields Microsoft has no word
/// for, the order of its steps, and steps it was never sent.
pub fn refreshed(item: &mut Value, old: &Value) {
    let theirs = item.get("steps").filter(|s| s.is_array()).cloned();
    restore_local(item, old);
    if let Some(theirs) = theirs {
        item["steps"] = merged(&theirs, &old["steps"]);
    }
}
fn steps(v: &Value) -> &[Value] {
    v.as_array().map(Vec::as_slice).unwrap_or_default()
}
fn merged(theirs: &Value, ours: &Value) -> Value {
    let named = |id: &Value| id.as_str().is_some_and(|id| !id.is_empty());
    let mut left = steps(theirs).to_vec();
    let mut out = vec![];
    for step in steps(ours) {
        let at = left.iter().position(|s| {
            if named(&step["id"]) {
                s["id"] == step["id"]
            } else {
                s["title"] == step["title"] && !steps(ours).iter().any(|o| o["id"] == s["id"])
            }
        });
        match at {
            Some(at) => out.push(left.remove(at)),
            None if named(&step["id"]) => {}
            None => out.push(step.clone()),
        }
    }
    out.append(&mut left);
    json!(out)
}
/// The form's steps with the IDs of the ones they were before: by title, or
/// where the title is new, by place, as a step renamed.
pub fn identified(new: &Value, before: &Value) -> Value {
    let mut out = steps(new).to_vec();
    let mut left: Vec<_> = steps(before).iter().map(Some).collect();
    for step in &mut out {
        let same = left
            .iter()
            .position(|b| b.is_some_and(|b| b["title"] == step["title"]));
        if let Some(before) = same.and_then(|at| left[at].take()) {
            step["id"] = before["id"].clone();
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
        key: format!("{account}\u{1f}task\u{1f}{}\u{1f}{}", val(v, "/id"), at.timestamp()),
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
        let source = id.strip_prefix(FLAG).ok_or(crate::i18n::tr("This item is no longer available."))?;
        let mail = self.record(account, "Mail", source)?;
        if mail["flagged"] != true {
            return Err(crate::i18n::tr("This item is no longer available.").into());
        }
        let mut v = self.record_if_present(account, "flag-details", id)?.unwrap_or_else(|| json!({}));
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
    pub fn task_page(&self, account: &str, query: &str, page: usize, cancel: &dyn Fn() -> bool) -> Result<Vec<Entry>> {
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
                if !crate::search::normalize(&format!("{title} {subtitle} {} {}", v["categories"], val(&v, "/body/content"))).contains(&q) {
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
        Ok(rows.into_iter().skip(page * PAGE).take(PAGE + 1).map(|r| r.2).collect())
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
            v[field] = json!({"dateTime":next.format("%Y-%m-%dT%H:%M:%S").to_string(),"timeZone":"UTC"});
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
