//! A Microsoft To Do list for tests: tasks, the steps inside them, and the
//! ways a mailbox can fail to take or tell them.
use serde_json::{json, Value};

pub const LISTS: &str = "/me/todo/lists";
pub const TASKS: &str = "/me/todo/lists/L/tasks";

#[derive(Default)]
pub struct Todo {
    pub tasks: Vec<Value>,
    /// Answers 400 to a request for the tasks with their steps, and knows no
    /// steps on their own either.
    pub old_tenant: bool,
    /// Answers every write of a step with this status, unless it is 0.
    pub refuse_steps: u16,
    /// How many writes of a step are taken before that.
    pub take_first: usize,
    /// Takes the next edit of a task, then loses the connection.
    pub lose_edit: bool,
    made: usize,
}
fn error(status: u16, code: &str) -> (u16, Value) {
    (status, json!({"error":{"code":code}}))
}
/// A step as Microsoft keeps it, made at the `at`th second.
pub fn step(id: &str, title: &str, done: bool, at: usize) -> Value {
    json!({"id":id,"displayName":title,"isChecked":done,"createdDateTime":format!("2027-01-01T00:00:{at:02}Z")})
}
/// A task as Microsoft keeps it, at its first version.
pub fn task(id: &str, title: &str, steps: Vec<Value>) -> Value {
    json!({"id":id,"title":title,"status":"notStarted","@odata.etag":"W/\"1\"","checklistItems":steps})
}
/// Titles of a list of steps as Bareed keeps it, "x " before those done.
pub fn told(steps: &Value) -> Vec<String> {
    steps
        .as_array()
        .into_iter()
        .flatten()
        .map(|s| {
            let done = if s["done"] == true { "x " } else { "" };
            format!("{done}{}", s["title"].as_str().unwrap_or("?"))
        })
        .collect()
}

impl Todo {
    pub fn with(tasks: Vec<Value>) -> Self {
        Self {
            tasks,
            ..Default::default()
        }
    }
    /// The steps of a task as Microsoft has them, "x " before those done.
    pub fn steps(&self, id: &str) -> Vec<String> {
        let task = self.tasks.iter().find(|t| t["id"] == id).unwrap();
        task["checklistItems"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let done = if s["isChecked"] == true { "x " } else { "" };
                format!("{done}{}", s["displayName"].as_str().unwrap())
            })
            .collect()
    }
    fn changed(task: &mut Value) {
        let now: u32 = task["@odata.etag"]
            .as_str()
            .and_then(|t| t.trim_matches(|c: char| !c.is_ascii_digit()).parse().ok())
            .unwrap();
        task["@odata.etag"] = json!(format!("W/\"{}\"", now + 1));
    }
    fn shown(task: &Value, query: &str) -> Value {
        let mut task = task.clone();
        if !query.contains("checklistItems") {
            task.as_object_mut().unwrap().remove("checklistItems");
        }
        task
    }
    /// Answers one request. `path` comes without `/v1.0`; status 0 is a lost
    /// connection.
    pub fn answer(&mut self, method: &str, path: &str, query: &str, body: &Value) -> (u16, Value) {
        if (method, path) == ("GET", LISTS) {
            return (
                200,
                json!({"value":[{"id":"L","displayName":"Tasks","wellknownListName":"defaultList"}]}),
            );
        }
        let Some(rest) = path.strip_prefix(TASKS) else {
            return error(404, "ErrorItemNotFound");
        };
        if method == "GET" && self.old_tenant && query.contains("checklistItems") {
            return error(400, "BadRequest");
        }
        self.made += 1;
        let made = self.made;
        let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
        let Some(id) = parts.first() else {
            return match method {
                "GET" => {
                    let tasks: Vec<_> = self.tasks.iter().map(|t| Self::shown(t, query)).collect();
                    (200, json!({"value":tasks}))
                }
                _ => {
                    assert!(body.get("steps").is_none(), "{body}");
                    let mut task = body.clone();
                    task["id"] = json!(format!("made-{made}"));
                    task["@odata.etag"] = json!("W/\"1\"");
                    task["checklistItems"] = json!([]);
                    self.tasks.push(task.clone());
                    (201, Self::shown(&task, ""))
                }
            };
        };
        let Some(at) = self.tasks.iter().position(|t| t["id"] == *id) else {
            return error(404, "ErrorItemNotFound");
        };
        let task = &mut self.tasks[at];
        if parts.len() == 1 {
            return match method {
                "GET" => (200, Self::shown(task, query)),
                "PATCH" => {
                    assert!(body.get("steps").is_none(), "{body}");
                    for (field, value) in body.as_object().unwrap() {
                        task[field.as_str()] = value.clone();
                    }
                    Self::changed(task);
                    if std::mem::take(&mut self.lose_edit) {
                        return (0, Value::Null);
                    }
                    (200, Self::shown(task, ""))
                }
                _ => {
                    self.tasks.remove(at);
                    (204, Value::Null)
                }
            };
        }
        if self.old_tenant || parts[1] != "checklistItems" {
            return error(404, "ErrorItemNotFound");
        }
        if method == "GET" {
            return (200, json!({"value":task["checklistItems"]}));
        }
        if self.refuse_steps != 0 {
            if self.take_first == 0 {
                return error(self.refuse_steps, "Refused");
            }
            self.take_first -= 1;
        }
        let steps = task["checklistItems"].as_array_mut().unwrap();
        let answer = if method == "POST" {
            steps.push(step(
                &format!("step-{made}"),
                body["displayName"].as_str().unwrap(),
                body["isChecked"] == true,
                made,
            ));
            (201, steps.last().unwrap().clone())
        } else {
            let Some(at) = steps.iter().position(|s| s["id"] == parts[2]) else {
                return error(404, "ErrorItemNotFound");
            };
            if method == "DELETE" {
                steps.remove(at);
                (204, Value::Null)
            } else {
                for (field, value) in body.as_object().unwrap() {
                    steps[at][field.as_str()] = value.clone();
                }
                (200, steps[at].clone())
            }
        };
        Self::changed(task);
        answer
    }
}
