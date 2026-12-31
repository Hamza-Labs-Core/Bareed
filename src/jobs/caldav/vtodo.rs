//! Tasks on a CalDAV server: one file for each (VTODO, RFC 5545), and one for
//! each step, which names its task with RELATED-TO. An edit writes only the
//! lines it is about, over the version it has just read.
use super::{failed, ok, refused, status_of, text, val, xml, Home, Refused};
use crate::calendar::ics::{File, Form, Span};
use crate::invitation::{escape, unescape};
use crate::store::task_steps::{self, steps_alone, write_steps, StepWrite, DAV, VTODO};
use crate::store::{tasks, Store};
use crate::{i18n, zones, Result};
use chrono::{NaiveDate, NaiveDateTime, Utc};
use serde_json::{json, Value};
use std::collections::{HashMap, HashSet};
use url::Url;

/// How far up a step's tasks are followed, so a loop in them ends.
const DEEP: usize = 20;

fn changed_remotely() -> &'static str {
    i18n::tr("This task changed remotely. Refresh the tasks and try again.")
}
fn line(file: &File, span: Span, name: &str) -> String {
    file.find(span, name)
        .map(|i| file.rows[i].value().trim().to_owned())
        .unwrap_or_default()
}
/// A task's file as it was read, before its place among the others is known.
struct Read {
    url: Url,
    uid: String,
    parent: String,
    order: (i64, String),
    item: Value,
}
fn wall(value: &str) -> Option<NaiveDateTime> {
    let value = value.trim().trim_end_matches(['Z', 'z']);
    NaiveDateTime::parse_from_str(value, "%Y%m%dT%H%M%S")
        .ok()
        .or_else(|| {
            NaiveDate::parse_from_str(value.get(..8)?, "%Y%m%d")
                .ok()?
                .and_hms_opt(0, 0, 0)
        })
}
fn due(file: &File, span: Span) -> Value {
    let Some(row) = file.find(span, "DUE").map(|i| &file.rows[i]) else {
        return Value::Null;
    };
    let Some(at) = wall(row.value()) else {
        return Value::Null;
    };
    let zone = match Form::of(row) {
        Form::Zoned(zone) if zones::zone(&zone).is_some() => zone,
        Form::Floating | Form::Zoned(_) => zones::local_name(),
        Form::Date | Form::Utc => "UTC".to_owned(),
    };
    json!({"dateTime":at.format("%Y-%m-%dT%H:%M:%S").to_string(),"timeZone":zone})
}
fn read(list: &Value, url: &Url, raw: &str, tag: &str) -> Option<Read> {
    let file = File::read(raw);
    let span = file.master("VTODO")?;
    let uid = line(&file, span, "UID");
    if uid.is_empty() {
        return None;
    }
    let status = line(&file, span, "STATUS").to_ascii_uppercase();
    let done = status == "COMPLETED" || status.is_empty() && file.find(span, "COMPLETED").is_some();
    let importance = match line(&file, span, "PRIORITY").parse::<u8>().unwrap_or(0) {
        1..=4 => "high",
        6..=9 => "low",
        _ => "normal",
    };
    let categories: Vec<String> = file
        .own(span)
        .into_iter()
        .filter(|i| file.rows[*i].name() == "CATEGORIES")
        .flat_map(|i| split(file.rows[i].value()))
        .collect();
    let parent = file
        .own(span)
        .into_iter()
        .map(|i| &file.rows[i])
        .find(|r| {
            r.name() == "RELATED-TO"
                && r.param("RELTYPE")
                    .is_none_or(|t| t.eq_ignore_ascii_case("PARENT"))
        })
        .map(|r| r.value().trim().to_owned())
        .unwrap_or_default();
    let order = line(&file, span, "X-APPLE-SORT-ORDER")
        .parse()
        .unwrap_or(i64::MAX);
    let item = json!({
        "id": format!("{DAV}{url}"),
        "listId": list["id"],
        "listName": list["name"],
        "title": unescape(&line(&file, span, "SUMMARY")),
        "status": if done { "completed" } else { "notStarted" },
        "body": {"contentType":"text","content":unescape(&line(&file, span, "DESCRIPTION"))},
        "dueDateTime": due(&file, span),
        "importance": importance,
        "categories": categories,
        "@odata.etag": tag,
    });
    Some(Read {
        url: url.clone(),
        uid,
        parent,
        order: (order, line(&file, span, "CREATED")),
        item,
    })
}
/// The names in a CATEGORIES line, whose commas may be escaped.
fn split(value: &str) -> Vec<String> {
    let mut out = vec![String::new()];
    let mut escaped = false;
    for c in value.chars() {
        if c == ',' && !escaped {
            out.push(String::new());
            continue;
        }
        escaped = c == '\\' && !escaped;
        if let Some(last) = out.last_mut() {
            last.push(c);
        }
    }
    out.iter()
        .map(|name| unescape(name).trim().to_owned())
        .filter(|name| !name.is_empty())
        .collect()
}
fn step(read: &Read) -> Value {
    json!({"id":read.item["id"],"title":read.item["title"],"done":read.item["status"] == "completed"})
}
/// The files of one list as tasks with their steps. A step of a step belongs
/// to the task above both; one whose task is not there stands on its own.
fn nested(mut all: Vec<Read>) -> Vec<Value> {
    all.sort_by(|a, b| (&a.order, a.url.as_str()).cmp(&(&b.order, b.url.as_str())));
    let parents: HashMap<&str, &str> = all
        .iter()
        .map(|r| (r.uid.as_str(), r.parent.as_str()))
        .collect();
    let above = |read: &Read| -> Option<String> {
        let mut at = parents.get_key_value(read.parent.as_str())?.0;
        for _ in 0..DEEP {
            match parents.get(at).and_then(|p| parents.get_key_value(p)) {
                Some((up, _)) => at = up,
                None => return Some((*at).to_owned()).filter(|up| *up != read.uid),
            }
        }
        None
    };
    let places: Vec<Option<String>> = all.iter().map(above).collect();
    all.iter()
        .zip(&places)
        .filter(|(_, place)| place.is_none())
        .map(|(task, _)| {
            let steps: Vec<Value> = all
                .iter()
                .zip(&places)
                .filter(|(_, place)| place.as_deref() == Some(task.uid.as_str()))
                .map(|(s, _)| step(s))
                .collect();
            let mut item = task.item.clone();
            item["steps"] = json!(steps);
            item
        })
        .collect()
}

/// A new file for a task called `uid`.
fn blank(uid: &str) -> String {
    let now = Utc::now().format("%Y%m%dT%H%M%SZ");
    [
        "BEGIN:VCALENDAR",
        "VERSION:2.0",
        "PRODID:-//Hamza Labs//Bareed//EN",
        "BEGIN:VTODO",
        &format!("UID:{uid}"),
        &format!("DTSTAMP:{now}"),
        &format!("CREATED:{now}"),
        "END:VTODO",
        "END:VCALENDAR",
        "",
    ]
    .join("\r\n")
}
/// The file with the changed fields written over their lines. None for a
/// repeating task that is ticked off: its next date is its own program's to
/// find.
fn render(raw: &str, change: &Value) -> Result<String> {
    let mut file = File::read(raw);
    let mut span = file.master("VTODO").ok_or_else(failed)?;
    let now = Utc::now().format("%Y%m%dT%H%M%SZ").to_string();
    let fields = change.as_object().ok_or_else(failed)?;
    let write = |file: &mut File, span: Span, name: &str, value: &str| {
        if value.is_empty() {
            file.remove(span, name)
        } else {
            file.set(span, &format!("{name}:{value}"))
        }
    };
    for (field, value) in fields {
        match field.as_str() {
            "title" => {
                let text = escape(value.as_str().unwrap_or_default());
                span = write(&mut file, span, "SUMMARY", &text);
            }
            "body" => {
                let text = escape(&val(value, "/content"));
                span = write(&mut file, span, "DESCRIPTION", &text);
            }
            "importance" => {
                let level = match value.as_str() {
                    Some("high") => "1",
                    Some("low") => "9",
                    _ => "",
                };
                span = write(&mut file, span, "PRIORITY", level);
            }
            "categories" => {
                span = file.remove(span, "CATEGORIES");
                let names: Vec<String> = value
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(|c| c.as_str().map(escape))
                    .collect();
                span = write(&mut file, span, "CATEGORIES", &names.join(","));
            }
            "status" => {
                let done = value == "completed";
                if done && file.find(span, "RRULE").is_some() {
                    return Err(i18n::tr(
                        "This task repeats. Complete it in the app that made it.",
                    )
                    .into());
                }
                span = file.set(
                    span,
                    if done {
                        "STATUS:COMPLETED"
                    } else {
                        "STATUS:NEEDS-ACTION"
                    },
                );
                if done {
                    span = file.set(span, &format!("COMPLETED:{now}"));
                    span = file.set(span, "PERCENT-COMPLETE:100");
                } else {
                    span = file.remove(span, "COMPLETED");
                    span = file.remove(span, "PERCENT-COMPLETE");
                }
            }
            "dueDateTime" => span = write_due(&mut file, span, value),
            _ => {}
        }
    }
    span = file.set(span, &format!("DTSTAMP:{now}"));
    span = file.set(span, &format!("LAST-MODIFIED:{now}"));
    let version = line(&file, span, "SEQUENCE").parse::<u32>().unwrap_or(0);
    file.set(span, &format!("SEQUENCE:{}", version.saturating_add(1)));
    Ok(file.write())
}
fn write_due(file: &mut File, span: Span, value: &Value) -> Span {
    // A task has an end or a length, never both.
    let span = file.remove(span, "DURATION");
    let at = NaiveDateTime::parse_from_str(
        val(value, "/dateTime").get(..19).unwrap_or_default(),
        "%Y-%m-%dT%H:%M:%S",
    );
    let Ok(at) = at else {
        return file.remove(span, "DUE");
    };
    let whole = at.time() == chrono::NaiveTime::MIN;
    let form = if whole { Form::Date } else { Form::Utc };
    let at = if whole {
        at
    } else {
        zones::instant(at, &val(value, "/timeZone")).map_or(at, |t| t.naive_utc())
    };
    let mut span = file.remove(span, "DUE");
    // The start must come before the end and be written like it.
    let start = file.find(span, "DTSTART").map(|i| &file.rows[i]);
    let fits = start.is_none_or(|row| {
        matches!(Form::of(row), Form::Date) == whole && wall(row.value()).is_some_and(|s| s < at)
    });
    if !fits {
        span = file.remove(span, "DTSTART");
    }
    file.add(span, &format!("DUE{}", form.write(at)))
}

impl Home {
    /// The tasks of a list, and the IDs of those that could not be read; an
    /// ID is empty where the server did not even name the file.
    fn todos(&self, list: &Value) -> Result<(Vec<Read>, Vec<String>)> {
        let url = self.collection(&val(list, "/id"))?;
        let (raw, _) = self.request(
            "REPORT",
            &url,
            r#"<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VTODO"/></c:comp-filter></c:filter></c:calendar-query>"#,
            None,
        )?;
        let doc = xml(&raw)?;
        let (mut out, mut unread) = (vec![], vec![]);
        for n in doc
            .descendants()
            .filter(|e| e.has_tag_name(("DAV:", "response")))
        {
            if n.children()
                .any(|e| e.has_tag_name("status") && !ok(e.text().unwrap_or_default()))
            {
                let named = self.child(&url, &text(n, "href"));
                unread.push(named.map_or_else(|_| String::new(), |href| format!("{DAV}{href}")));
                continue;
            }
            let href = self.child(&url, &text(n, "href"))?;
            match read(list, &href, &text(n, "calendar-data"), &text(n, "getetag")) {
                Some(one) => out.push(one),
                None => unread.push(format!("{DAV}{href}")),
            }
        }
        Ok((out, unread))
    }
    /// The file as it is there now, with its version.
    fn file(&self, url: &Url) -> Result<Option<(String, String)>> {
        match self.request("GET", url, "", None) {
            Err(e) if matches!(status_of(e.as_ref()), Some(404 | 410)) => Ok(None),
            Err(e) => Err(e),
            Ok(found) => Ok(Some(found)),
        }
    }
}
/// A version a write can be bound to.
fn strong(tag: &str) -> Result<&str> {
    Some(tag)
        .filter(|t| t.starts_with('"'))
        .ok_or_else(|| refused(Some(412), changed_remotely()))
}

/// Keeps what is known of files that could not be read now. A step whose own
/// file is one of them stays with its task, and a step whose task is one of
/// them does not become a task of its own.
fn keep_unread(
    s: &Store,
    account: &str,
    mut found: Vec<Value>,
    unread: &[String],
) -> Result<Vec<Value>> {
    if unread.is_empty() {
        return Ok(found);
    }
    let known = |id: &str| -> Result<Vec<Value>> {
        let old = s
            .record_if_present(account, "tasks", id)?
            .unwrap_or_default();
        Ok(tasks::on_server(&old)
            .as_array()
            .cloned()
            .unwrap_or_default())
    };
    let mut held = HashSet::new();
    for id in unread.iter().filter(|id| !id.is_empty()) {
        held.extend(known(id)?.iter().map(|step| val(step, "/id")));
    }
    found.retain(|v| !held.contains(&val(v, "/id")));
    let unnamed = unread.iter().any(String::is_empty);
    let there: HashSet<String> = found
        .iter()
        .flat_map(|v| {
            let steps = v["steps"].as_array().into_iter().flatten();
            std::iter::once(val(v, "/id")).chain(steps.map(|step| val(step, "/id")))
        })
        .collect();
    for v in &mut found {
        let lost = known(&val(v, "/id"))?.into_iter().filter(|step| {
            let id = val(step, "/id");
            !id.is_empty() && !there.contains(&id) && (unnamed || unread.contains(&id))
        });
        let lost: Vec<Value> = lost.collect();
        if let Some(steps) = v["steps"].as_array_mut() {
            steps.extend(lost);
        }
    }
    Ok(found)
}
/// Reads every task of the lists that hold tasks.
pub(in crate::jobs) fn refresh(s: &Store, account: &str, settings: &Value) -> Result<()> {
    super::checkpoint()?;
    let started = std::time::Instant::now();
    let home = Home::new(settings)?;
    let version = s.organizer_version(account, "tasks")?;
    let mut lists = home.list()?;
    // A server that names no calendar at all has not told everything.
    let named = !lists.is_empty();
    // The lists read to the end, and how much of the others was not. Each
    // counts on its own: one that is never read keeps none in the others.
    let (mut complete, mut unread) = (HashSet::new(), 0);
    lists.retain(|l| l["tasks"] == true);
    let mut seen = HashSet::new();
    let mut without = HashSet::new();
    for list in &lists {
        super::checkpoint()?;
        let (found, skipped) = match home.todos(list) {
            // It never said that it keeps tasks, and it does not.
            Err(e)
                if list["assumed"] == true
                    && matches!(
                        status_of(e.as_ref()),
                        Some(400 | 403 | 404 | 405 | 415 | 501)
                    ) =>
            {
                unread += 1;
                without.insert(val(list, "/id"));
                continue;
            }
            found => found?,
        };
        unread += skipped.len();
        if skipped.is_empty() {
            complete.insert(val(list, "/id"));
        }
        for v in keep_unread(s, account, nested(found), &skipped)? {
            let id = val(&v, "/id");
            s.cache_organizer(account, "tasks", &version, &id, Some(&v))?;
            seen.insert(id);
        }
    }
    let shown: Vec<Value> = lists
        .iter()
        .filter(|l| !without.contains(&val(l, "/id")))
        .map(|l| json!({"id":l["id"],"name":l["name"],"canEdit":l["canEdit"]}))
        .collect();
    s.set_task_lists(account, VTODO, &shown)?;
    // One file that could not be read says nothing of whether it is gone. A
    // list that is no longer there takes its tasks with it.
    if named {
        let there: HashSet<String> = lists.iter().map(|l| val(l, "/id")).collect();
        s.prune_organizer(account, "tasks", &version, &seen, &|v| {
            let list = val(v, "/listId");
            val(v, "/id").starts_with(DAV) && (complete.contains(&list) || !there.contains(&list))
        })?;
    }
    tracing::info!(
        event = "tasks.refreshed",
        provider = "caldav",
        lists = lists.len(),
        complete = complete.len(),
        tasks = seen.len(),
        unread,
        elapsed_ms = started.elapsed().as_millis() as u64
    );
    Ok(())
}

/// Carries out one change to a task, and answers like `caldav::dispatch`.
pub(in crate::jobs) fn dispatch(s: &Store, account: &str, request: &Value) -> Result<Value> {
    let started = std::time::Instant::now();
    let answer = match carry_out(s, account, request) {
        Err(e) if !e.is::<crate::jobs::Offline>() => {
            let mut answer = json!({"error":e.to_string()});
            match e.downcast_ref::<Refused>() {
                Some(Refused { status: None, .. }) => answer["unreachable"] = json!(true),
                Some(r) => answer["status"] = json!(r.status),
                None => answer["status"] = json!(422),
            }
            Ok(answer)
        }
        answer => answer,
    };
    if let Ok(answer) = &answer {
        tracing::info!(
            event = "tasks.written",
            provider = "caldav",
            remove = request["remove"] == true,
            status = answer["status"].as_u64(),
            conflict = answer["conflict"].is_number(),
            elapsed_ms = started.elapsed().as_millis() as u64
        );
    }
    answer
}
/// The list a new task goes to: the one named, or the first that can be
/// written to.
fn list_for(home: &Home, request: &Value) -> Result<Value> {
    let name = val(request, "/listName").to_lowercase();
    let mut lists = home.list()?;
    // One that says it keeps tasks comes before one that says nothing.
    lists.sort_by_key(|l| l["assumed"] == true);
    let mut able = lists
        .iter()
        .filter(|l| l["tasks"] == true && l["canEdit"] == true);
    let found = if name.is_empty() {
        able.next()
    } else {
        able.find(|l| val(l, "/name").to_lowercase() == name)
    };
    found.cloned().ok_or_else(|| {
        i18n::tr("There is no task list with that name that you can change. Use one of the lists of this account.").into()
    })
}
fn carry_out(s: &Store, account: &str, request: &Value) -> Result<Value> {
    crate::jobs::require_connection()?;
    let settings = s
        .dav_settings(account)?
        .ok_or(i18n::tr("Connect CalDAV first."))?;
    let home = Home::new(&settings)?;
    let id = val(request, "/id");
    let known = val(request, "/listId");
    let list = if known.is_empty() {
        list_for(&home, request)?
    } else {
        json!({"id":known,"name":request["listName"]})
    };
    let parent = home.collection(&val(&list, "/id"))?;
    let new = id.is_empty();
    let url = if new {
        let operation = val(request, "/operation");
        uuid::Uuid::parse_str(&operation).map_err(|_| failed())?;
        home.child(&parent, &format!("{operation}.ics"))?
    } else {
        home.child(&parent, id.strip_prefix(DAV).ok_or_else(failed)?)?
    };
    let whole = |raw: &str, tag: &str| -> Result<Value> {
        let mut item = read(&list, &url, raw, tag).ok_or_else(failed)?.item;
        // Left out unless every file was read and the task was among them:
        // then nothing is written twice, and those known here stay.
        if let Ok((all, unread)) = home.todos(&list) {
            let there = nested(all).into_iter().find(|t| t["id"] == item["id"]);
            if let Some(mut there) = there.filter(|_| unread.is_empty()) {
                item["steps"] = there["steps"].take();
            }
        }
        Ok(item)
    };
    // A task made just now has no steps yet.
    let made_now = |raw: &str, tag: &str| -> Result<Value> {
        let mut item = read(&list, &url, raw, tag).ok_or_else(failed)?.item;
        item["steps"] = json!([]);
        Ok(item)
    };
    if request["probe"] == true {
        return Ok(match home.file(&url)? {
            Some((raw, tag)) => json!({"item":whole(&raw, &tag)?}),
            None => json!({"item":null}),
        });
    }
    if request["current"] == true {
        return Ok(match home.file(&url)? {
            Some((raw, tag)) => json!({"item":whole(&raw, &tag)?}),
            None => json!({"missing":true}),
        });
    }
    let alone = steps_alone(request);
    let guarded = request["conditional"] == true && !new && !alone;
    let conflicted = |e: Box<dyn std::error::Error>| match status_of(e.as_ref()) {
        Some(status @ (404 | 409 | 412)) if !new => Ok(json!({"conflict":status})),
        _ => Err(e),
    };
    let (raw, tag) = if new {
        let operation = val(request, "/operation");
        (blank(&operation), "*".to_owned())
    } else {
        let Some((raw, tag)) = home.file(&url)? else {
            return Ok(if request["remove"] == true {
                json!({"ok":true})
            } else {
                json!({"conflict":404})
            });
        };
        if guarded && request["etag"] != tag.as_str() {
            return Ok(json!({"conflict":412}));
        }
        (raw, strong(&tag)?.to_owned())
    };
    if request["remove"] == true {
        // Those that can be read go with it.
        let own = format!("{DAV}{url}");
        let steps = home.todos(&list).ok().and_then(|(all, _)| {
            let mut there = nested(all).into_iter().find(|t| t["id"] == own.as_str())?;
            Some(there["steps"].take())
        });
        let steps = steps.unwrap_or_default();
        if let Err(e) = home.request("DELETE", &url, "", Some(&tag)) {
            return conflicted(e);
        }
        for step in steps.as_array().into_iter().flatten() {
            let write = StepWrite::Delete {
                id: &val(step, "/id"),
            };
            // One left behind shows as a task of its own.
            let _ = write_step(&home, &parent, "", write);
        }
        return Ok(json!({"ok":true}));
    }
    let empty = request["body"]
        .as_object()
        .is_none_or(|b| b.keys().all(|k| k == "id" || k == "steps"));
    let mut saved = if empty && !new {
        whole(&raw, &tag)?
    } else {
        let data = render(&raw, &request["body"])?;
        match home.request("PUT", &url, &data, Some(&tag)) {
            Ok((_, now)) => {
                let (raw, tag) = match home.file(&url) {
                    Ok(Some(there)) => there,
                    _ if now.starts_with('"') => (data, now),
                    _ => return Err(refused(None, changed_remotely())),
                };
                if new {
                    made_now(&raw, &tag)?
                } else {
                    whole(&raw, &tag)?
                }
            }
            // It is there already: an earlier try went through.
            Err(e) if new && status_of(e.as_ref()) == Some(412) => match home.file(&url)? {
                Some((raw, tag)) => whole(&raw, &tag)?,
                None => return Err(e),
            },
            Err(e) => return conflicted(e),
        }
    };
    if !request["body"]["steps"].is_array() {
        return Ok(saved);
    }
    let uid = {
        let file = File::read(&raw);
        let span = file.master("VTODO").ok_or_else(failed)?;
        line(&file, span, "UID")
    };
    let there = saved["steps"].take();
    if !there.is_array() {
        return Ok(task_steps::answer(saved, Err(failed().into()), vec![]));
    }
    let mut made = vec![];
    let steps = write_steps(
        &request["body"]["steps"],
        &request["base"]["steps"],
        &there,
        &mut made,
        |write| write_step(&home, &parent, &uid, write),
    );
    if alone && made.is_empty() {
        saved["steps"] = json!(steps?);
        return Ok(saved);
    }
    Ok(task_steps::answer(saved, steps, made))
}
fn write_step(home: &Home, list: &Url, task: &str, write: StepWrite) -> Result<Option<String>> {
    let state = |done: bool| if done { "completed" } else { "notStarted" };
    match write {
        StepWrite::Create { title, done } => {
            let uid = uuid::Uuid::new_v4().to_string();
            let url = home.child(list, &format!("{uid}.ics"))?;
            let mut file = File::read(&blank(&uid));
            let span = file.master("VTODO").ok_or_else(failed)?;
            file.add(span, &format!("RELATED-TO:{task}"));
            let data = render(&file.write(), &json!({"title":title,"status":state(done)}))?;
            home.request("PUT", &url, &data, Some("*"))?;
            Ok(Some(format!("{DAV}{url}")))
        }
        StepWrite::Change { id, title, done } => {
            let url = home.child(list, id.strip_prefix(DAV).ok_or_else(failed)?)?;
            let Some((raw, tag)) = home.file(&url)? else {
                return Ok(None);
            };
            let mut change = json!({});
            if let Some(title) = title {
                change["title"] = json!(title);
            }
            if let Some(done) = done {
                change["status"] = json!(state(done));
            }
            home.request("PUT", &url, &render(&raw, &change)?, Some(strong(&tag)?))?;
            Ok(Some(id.to_owned()))
        }
        StepWrite::Delete { id } => {
            let url = home.child(list, id.strip_prefix(DAV).ok_or_else(failed)?)?;
            let Some((_, tag)) = home.file(&url)? else {
                return Ok(None);
            };
            home.request("DELETE", &url, "", Some(strong(&tag)?))?;
            Ok(None)
        }
    }
}
