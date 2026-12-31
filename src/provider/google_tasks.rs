//! Google Tasks (`tasks/v1`). A task's subtasks are its steps here, the notes
//! its text, and the due date is a day without a time, which is all Google
//! keeps. Permission is asked for on its own, on top of mail access.
use super::{google, net, oauth, Env, Io};
use crate::store::task_steps::{answer, steps_alone, write_steps, StepWrite, GOOGLE};
use crate::{store::val, Result};
use serde_json::{json, Value};

const API: &str = "https://tasks.googleapis.com/tasks/v1";
const MAX_REPLY: u64 = 16 << 20;
/// Pages of one list. Far more than Google keeps in one.
const MAX_PAGES: usize = 1000;
/// Stands for an answer that ended before its list did.
const INCOMPLETE: u16 = 502;

/// Google's word on a request that failed: its status, told in Bareed's words.
#[derive(Debug)]
pub(super) struct Refused(pub(super) u16, &'static str);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.1)
    }
}
impl std::error::Error for Refused {}
pub(super) fn status_of(e: &(dyn std::error::Error + 'static)) -> Option<u16> {
    e.downcast_ref::<Refused>().map(|r| r.0)
}
fn refused(status: u16) -> Box<dyn std::error::Error> {
    Box::new(Refused(
        status,
        match status {
            401 | 403 => crate::jobs::task_sync::NEEDS_CONSENT,
            404 | 410 => "This task or list is no longer in Google Tasks. Refresh the tasks.",
            INCOMPLETE => "Google Tasks sent only part of a list. Try again later.",
            _ => "Google Tasks didn't take the request. Try again later.",
        },
    ))
}
fn gone(status: Option<u16>) -> bool {
    matches!(status, Some(404 | 410))
}

struct Tasks {
    agent: ureq::Agent,
    base: String,
    token: String,
}
/// A new sign-in for the same account, or why there is none. Google saying no
/// is told as a missing permission, so that no change is lost to it.
fn renew(io: &mut Io, config: &mut Value, env: &Env) -> Result<()> {
    io.refresh(config, false, |c| google::refresh(c, env))
        .map_err(|e| {
            if super::transient(e.as_ref()) || super::unreachable(e.as_ref()) {
                e
            } else {
                refused(401)
            }
        })?;
    if google::has_tasks_scope(config) {
        Ok(())
    } else {
        Err(refused(403))
    }
}
/// Reads the lists and tasks (`list-organizer`), or carries out one change
/// (`organizer`), as the other providers do.
pub(super) fn run(
    io: &mut Io,
    config: &mut Value,
    env: &Env,
    op: &str,
    data: &Value,
) -> Result<()> {
    if !google::has_tasks_scope(config) {
        return Err(refused(403));
    }
    if !oauth::usable(&config["oauth"]) {
        renew(io, config, env)?;
    }
    let once = |config: &Value| -> Result<Vec<Value>> {
        let g = Tasks::new(config, env);
        if op == "list-organizer" {
            g.all()
        } else {
            Ok(vec![g.change(data)?])
        }
    };
    let out = match once(config) {
        // Turned away before anything was read or written.
        Err(e) if status_of(e.as_ref()) == Some(401) => {
            renew(io, config, env)?;
            once(config)?
        }
        out => out?,
    };
    for line in &out {
        io.emit(line)?;
    }
    if op == "list-organizer" {
        io.emit(&json!({"ok":true}))?;
    }
    Ok(())
}

/// Google's task as Bareed keeps tasks, without its steps.
fn task(raw: &Value, list: &Value) -> Value {
    let due = val(raw, "/due");
    json!({
        "id": format!("{GOOGLE}{}", val(raw, "/id")),
        "listId": list["id"],
        "listName": list["name"],
        "title": val(raw, "/title"),
        "status": if raw["status"] == "completed" { "completed" } else { "notStarted" },
        "body": {"contentType":"text","content":val(raw, "/notes")},
        "dueDateTime": due.get(..10).map_or(Value::Null, |day| {
            json!({"dateTime":format!("{day}T00:00:00"),"timeZone":"UTC"})
        }),
        "@odata.etag": val(raw, "/etag"),
    })
}
fn step(raw: &Value) -> Value {
    json!({"id":val(raw, "/id"),"title":val(raw, "/title"),"done":raw["status"] == "completed"})
}
/// The tasks of one list with their subtasks as steps, in Google's order.
fn nested(raw: &[Value], list: &Value) -> Vec<Value> {
    let mut raw: Vec<&Value> = raw.iter().filter(|t| t["deleted"] != true).collect();
    raw.sort_by_cached_key(|t| val(t, "/position"));
    let has = |id: &str| {
        raw.iter()
            .any(|t| t["id"] == id && val(t, "/parent").is_empty())
    };
    raw.iter()
        // A subtask whose task is gone is shown on its own rather than lost.
        .filter(|t| !has(&val(t, "/parent")))
        .map(|t| {
            let mut out = task(t, list);
            let steps = raw
                .iter()
                .filter(|s| !val(s, "/parent").is_empty() && s["parent"] == t["id"])
                .map(|s| step(s))
                .collect::<Vec<_>>();
            out["steps"] = json!(steps);
            out
        })
        .collect()
}
/// The fields of a change in Google's words. Only what changed is sent.
fn body(change: &Value) -> Value {
    let mut out = json!({});
    let Some(fields) = change.as_object() else {
        return out;
    };
    if let Some(title) = fields.get("title") {
        out["title"] = title.clone();
    }
    if let Some(notes) = fields.get("body") {
        out["notes"] = json!(val(notes, "/content"));
    }
    if let Some(due) = fields.get("dueDateTime") {
        out["due"] = val(due, "/dateTime")
            .get(..10)
            .map_or(Value::Null, |day| json!(format!("{day}T00:00:00.000Z")));
    }
    if let Some(status) = fields.get("status") {
        if status == "completed" {
            out["status"] = json!("completed");
        } else {
            out["status"] = json!("needsAction");
            out["completed"] = Value::Null;
        }
    }
    out
}

impl Tasks {
    fn new(config: &Value, env: &Env) -> Self {
        let test = Some(&config["testEnv"]["tasks"])
            .filter(|_| cfg!(test) && !env.https_only)
            .and_then(Value::as_str);
        Self {
            agent: net::http(30, env.https_only),
            base: test.unwrap_or(API).trim_end_matches('/').to_owned(),
            token: val(config, "/oauth/accessToken"),
        }
    }
    fn call(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        send: Option<&Value>,
        tag: &str,
    ) -> Result<Value> {
        let mut url = url::Url::parse(&format!("{}{path}", self.base))?;
        if !query.is_empty() {
            url.query_pairs_mut().extend_pairs(query);
        }
        let mut request = ureq::http::Request::builder()
            .method(method)
            .uri(url.as_str())
            .header("Authorization", format!("Bearer {}", self.token))
            .header("Content-Type", "application/json; charset=utf-8");
        if !tag.is_empty() {
            request = request.header("If-Match", tag);
        }
        let mut reply = match send {
            Some(body) => {
                let text = body.to_string();
                self.agent.run(request.body(text.as_bytes())?)?
            }
            None => self.agent.run(request.body(())?)?,
        };
        let status = reply.status().as_u16();
        let bytes = reply
            .body_mut()
            .with_config()
            .limit(MAX_REPLY)
            .read_to_vec()?;
        if !(200..300).contains(&status) {
            let limited = status == 403
                && serde_json::from_slice::<Value>(&bytes).is_ok_and(|v| {
                    let why = v["error"]["errors"][0]["reason"]
                        .as_str()
                        .unwrap_or_default();
                    matches!(
                        why,
                        "rateLimitExceeded" | "userRateLimitExceeded" | "quotaExceeded"
                    )
                });
            return Err(refused(if limited { 429 } else { status }));
        }
        if bytes.is_empty() {
            return Ok(Value::Null);
        }
        serde_json::from_slice(&bytes).map_err(|_| refused(502))
    }
    /// Every page of a list, or an error: part of one must never pass for the
    /// whole, or what it lacks would be deleted here.
    fn pages(&self, path: &str, query: &[(&str, &str)]) -> Result<Vec<Value>> {
        let mut out = vec![];
        let mut told = std::collections::HashSet::new();
        let mut next = String::new();
        for _ in 0..MAX_PAGES {
            let mut query = query.to_vec();
            query.push(("maxResults", "100"));
            if !next.is_empty() {
                query.push(("pageToken", &next));
            }
            let mut page = self.call("GET", path, &query, None, "")?;
            if let Some(Value::Array(items)) = page.get_mut("items").map(Value::take) {
                out.extend(items);
            }
            let token = val(&page, "/nextPageToken");
            if token.is_empty() {
                return Ok(out);
            }
            if !told.insert(token.clone()) {
                break;
            }
            next = token;
        }
        tracing::warn!(
            event = "tasks.list_incomplete",
            provider = "google",
            pages = told.len(),
            items = out.len()
        );
        Err(refused(INCOMPLETE))
    }
    fn lists(&self) -> Result<Vec<Value>> {
        Ok(self
            .pages("/users/@me/lists", &[])?
            .iter()
            .map(|l| json!({"id":val(l, "/id"),"name":val(l, "/title")}))
            .collect())
    }
    fn tasks_path(list: &str) -> String {
        format!("/lists/{}/tasks", super::graph::quote(list))
    }
    fn raw(&self, list: &str) -> Result<Vec<Value>> {
        self.pages(
            &Self::tasks_path(list),
            &[("showCompleted", "true"), ("showHidden", "true")],
        )
    }
    fn all(&self) -> Result<Vec<Value>> {
        let lists = self.lists()?;
        let mut out = vec![json!({"taskLists":lists,"provider":"gtasks"})];
        for list in &lists {
            let raw = self.raw(&val(list, "/id"))?;
            out.extend(nested(&raw, list).into_iter().map(|t| json!({"item":t})));
        }
        Ok(out)
    }
    /// The list a new task goes to: the one named, made when there is none,
    /// or the first, which is Google's own default.
    fn list_for(&self, data: &Value) -> Result<Value> {
        let name = val(data, "/listName");
        let id = val(data, "/listId");
        if !id.is_empty() {
            return Ok(json!({"id":id,"name":name}));
        }
        let lists = self.lists()?;
        let found = lists
            .iter()
            .find(|l| name.is_empty() || val(l, "/name").to_lowercase() == name.to_lowercase());
        if let Some(found) = found {
            return Ok(found.clone());
        }
        let title = if name.is_empty() { "Tasks" } else { &name };
        let new = self.call(
            "POST",
            "/users/@me/lists",
            &[],
            Some(&json!({"title":title})),
            "",
        )?;
        Ok(json!({"id":val(&new, "/id"),"name":val(&new, "/title")}))
    }
    fn now(&self, path: &str) -> Result<Option<Value>> {
        match self.call("GET", path, &[], None, "") {
            Err(e) if gone(status_of(e.as_ref())) => Ok(None),
            Err(e) => Err(e),
            Ok(raw) if raw["deleted"] == true => Ok(None),
            Ok(raw) => Ok(Some(raw)),
        }
    }
    fn steps(&self, list: &str, id: &str) -> Result<Vec<Value>> {
        let mut raw = self.raw(list)?;
        raw.retain(|t| t["parent"] == id && t["deleted"] != true);
        raw.sort_by_cached_key(|t| val(t, "/position"));
        Ok(raw.iter().map(step).collect())
    }
    fn change(&self, data: &Value) -> Result<Value> {
        let list = self.list_for(data)?;
        let list_id = val(&list, "/id");
        let tasks = Self::tasks_path(&list_id);
        if data["probe"] == true {
            return self.created_before(data, &list);
        }
        let id = val(data, "/id");
        let id = id.strip_prefix(GOOGLE).unwrap_or(&id).to_owned();
        let path = format!("{tasks}/{}", super::graph::quote(&id));
        if data["current"] == true {
            let Some(raw) = self.now(&path)? else {
                return Ok(json!({"missing":true}));
            };
            let mut item = task(&raw, &list);
            item["steps"] = json!(self.steps(&list_id, &id)?);
            return Ok(json!({"item":item}));
        }
        let guarded = data["conditional"] == true && !id.is_empty() && !steps_alone(data);
        let mut tag = String::new();
        if guarded {
            let Some(raw) = self.now(&path)? else {
                return Ok(json!({"conflict":404}));
            };
            let (there, base) = (task(&raw, &list), &data["base"]);
            // Google gives a task a new version when another one moves. Only
            // a change the user would see counts as one.
            let same = there["@odata.etag"] == data["etag"]
                || base["title"].is_string()
                    && crate::store::task_steps::changes("gtasks", &there, base)
                        .as_object()
                        .is_some_and(|c| c.is_empty());
            if !same {
                return Ok(json!({"conflict":412}));
            }
            tag = val(&raw, "/etag");
        }
        let conflicted = |e: Box<dyn std::error::Error>| match status_of(e.as_ref()) {
            Some(status @ (404 | 409 | 410 | 412)) if guarded => {
                Ok(json!({"conflict":if status == 410 { 404 } else { status }}))
            }
            _ => Err(e),
        };
        if data["remove"] == true {
            let steps = self.steps(&list_id, &id).unwrap_or_default();
            if let Err(e) = self.call("DELETE", &path, &[], None, &tag) {
                if guarded || !gone(status_of(e.as_ref())) {
                    return conflicted(e);
                }
            }
            for step in steps {
                // Google takes most of them along with their task.
                let one = format!("{tasks}/{}", super::graph::quote(&val(&step, "/id")));
                let _ = self.call("DELETE", &one, &[], None, "");
            }
            return Ok(json!({"ok":true}));
        }
        let new = id.is_empty();
        let change = body(&data["body"]);
        let raw = if new {
            self.call("POST", &tasks, &[], Some(&change), "")
        } else if change.as_object().is_some_and(|c| c.is_empty()) {
            self.call("GET", &path, &[], None, "")
        } else {
            self.call("PATCH", &path, &[], Some(&change), &tag)
        };
        let raw = match raw {
            Err(e) if steps_alone(data) && gone(status_of(e.as_ref())) => {
                return Ok(json!({"conflict":404}))
            }
            Err(e) => return conflicted(e),
            // Google still answers for a task that was deleted.
            Ok(raw) if !new && raw["deleted"] == true => return Ok(json!({"conflict":404})),
            Ok(raw) => raw,
        };
        let id = val(&raw, "/id");
        let mut saved = task(&raw, &list);
        let there = if new {
            Ok(vec![])
        } else {
            self.steps(&list_id, &id)
        };
        if !data["body"]["steps"].is_array() {
            // Left out when unknown, which keeps those there are.
            if let Ok(steps) = there {
                saved["steps"] = json!(steps);
            }
            return Ok(saved);
        }
        let mut made = vec![];
        let steps = there.and_then(|there| {
            // Google puts a new subtask first unless told what it follows.
            let mut last = there.last().map(|s| val(s, "/id")).unwrap_or_default();
            write_steps(
                &data["body"]["steps"],
                &data["base"]["steps"],
                &json!(there),
                &mut made,
                |write| self.write_step(&tasks, &id, &mut last, write),
            )
        });
        if steps_alone(data) && made.is_empty() {
            saved["steps"] = json!(steps?);
            return Ok(saved);
        }
        Ok(answer(saved, steps, made))
    }
    fn write_step(
        &self,
        tasks: &str,
        parent: &str,
        last: &mut String,
        write: StepWrite,
    ) -> Result<Option<String>> {
        let state = |done: bool| json!({"status":if done { "completed" } else { "notStarted" }});
        match write {
            StepWrite::Create { title, done } => {
                let mut change = body(&state(done));
                change["title"] = json!(title);
                if let Some(fields) = change.as_object_mut() {
                    fields.remove("completed");
                }
                let mut query = vec![("parent", parent)];
                if !last.is_empty() {
                    query.push(("previous", last.as_str()));
                }
                let new = self.call("POST", tasks, &query, Some(&change), "")?;
                *last = val(&new, "/id");
                Ok(Some(last.clone()))
            }
            StepWrite::Change { id, title, done } => {
                let mut change = done.map_or_else(|| json!({}), |done| body(&state(done)));
                if let Some(title) = title {
                    change["title"] = json!(title);
                }
                let path = format!("{tasks}/{}", super::graph::quote(id));
                match self.call("PATCH", &path, &[], Some(&change), "") {
                    Err(e) if gone(status_of(e.as_ref())) => Ok(None),
                    Err(e) => Err(e),
                    Ok(_) => Ok(Some(id.to_owned())),
                }
            }
            StepWrite::Delete { id } => {
                let path = format!("{tasks}/{}", super::graph::quote(id));
                match self.call("DELETE", &path, &[], None, "") {
                    Err(e) if !gone(status_of(e.as_ref())) => Err(e),
                    _ => Ok(None),
                }
            }
        }
    }
    /// Looks for a task whose create got no answer. Google keeps no mark of
    /// who made a task, so it must say the same and be no older than the
    /// change; with two of those, neither is touched.
    fn created_before(&self, data: &Value, list: &Value) -> Result<Value> {
        let since = data["since"].as_i64().unwrap_or(0);
        let wanted = &data["body"];
        let raw = self.raw(&val(list, "/id"))?;
        let mut found: Vec<Value> = nested(&raw, list)
            .into_iter()
            .filter(|t| {
                let made = raw
                    .iter()
                    .find(|r| t["id"] == format!("{GOOGLE}{}", val(r, "/id")))
                    .and_then(|r| chrono::DateTime::parse_from_rfc3339(&val(r, "/updated")).ok())
                    .map_or(0, |at| at.timestamp());
                made >= since
                    && ["title", "body", "dueDateTime"].iter().all(|field| {
                        let one = |v: &Value| match *field {
                            "title" => val(v, "/title").trim().to_owned(),
                            "body" => val(v, "/body/content").trim().to_owned(),
                            _ => val(v, "/dueDateTime/dateTime").chars().take(10).collect(),
                        };
                        one(t) == one(wanted)
                    })
            })
            .collect();
        if found.len() > 1 {
            return Ok(json!({"ambiguous":true,"item":null}));
        }
        Ok(json!({"item":found.pop()}))
    }
}
