//! What the queue of changes made offline asks of Microsoft: whether an item
//! is still the version a change started from, and whether a create whose
//! answer was lost went through.
//!
//! Microsoft checks `If-Match` for events. For contacts and tasks not every
//! mailbox does, so the version is also read just before the write; a change
//! made in between, within that one round trip, can still be overwritten.
use super::*;

/// Hidden property naming the change a contact was made by.
const CREATED_BY: &str = "String {4f2e8c1a-7b3d-4e92-9a15-6c8d3f2e1b04} Name BareedOperation";
/// Hidden extension naming the change a task was made by. Tasks take no
/// extended property, and a title may belong to another task.
const TASK_CREATED_BY: &str = "dev.hamzalabs.bareed.operation";
pub(super) const CONTACT_FIELDS: &str = "id,changeKey,displayName,companyName,emailAddresses,businessPhones,homePhones,mobilePhone,\
homeAddress,businessAddress,otherAddress,jobTitle,department,birthday,personalNotes,businessHomePage,categories";

/// The fields a deletion compares when it has no version to name.
fn compared(kind: &str) -> Vec<&'static str> {
    match kind {
        "people" => CONTACT_FIELDS
            .split(',')
            .filter(|f| !matches!(*f, "id" | "changeKey"))
            .collect(),
        "tasks" => vec![
            "title",
            "status",
            "dueDateTime",
            "reminderDateTime",
            "isReminderOn",
            "importance",
            "body",
            "categories",
            "recurrence",
        ],
        _ => vec![
            "subject",
            "start",
            "end",
            "location",
            "body",
            "isAllDay",
            "attendees",
            "showAs",
            "sensitivity",
            "categories",
            "recurrence",
        ],
    }
}
/// Whether a field holds nothing, in any of the ways Microsoft says so.
fn empty(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::String(text) => text.is_empty(),
        Value::Array(items) => items.is_empty(),
        Value::Object(parts) => parts.values().all(empty),
        _ => false,
    }
}
fn same(a: &Value, b: &Value) -> bool {
    a == b || empty(a) && empty(b)
}

/// Marks a new item so it can be found if the answer to its create is lost.
pub(super) fn mark_created(kind: &str, operation: &str, body: &mut Value) {
    if operation.is_empty() || !body.is_object() {
        return;
    }
    unmark(body);
    match kind {
        "calendar" => body["transactionId"] = json!(operation),
        "people" => add(
            body,
            "singleValueExtendedProperties",
            json!({"id":CREATED_BY,"value":operation}),
        ),
        "tasks" => add(
            body,
            "extensions",
            json!({"@odata.type":"#microsoft.graph.openTypeExtension",
                "extensionName":TASK_CREATED_BY,"operationId":operation}),
        ),
        _ => {}
    }
}
/// Adds an entry to a list that may hold those of other programs.
fn add(body: &mut Value, field: &str, entry: Value) {
    match body.get_mut(field).and_then(Value::as_array_mut) {
        Some(entries) => entries.push(entry),
        None => body[field] = json!([entry]),
    }
}
/// Whether a task's extension is Bareed's own mark. Microsoft may put the type
/// before the name in its ID. Another program's name may end in the same words.
fn is_task_mark(extension: &Value) -> bool {
    let id = extension["id"].as_str().unwrap_or_default();
    extension["extensionName"] == TASK_CREATED_BY
        || id == TASK_CREATED_BY
        || [
            "Microsoft.OutlookServices.OpenTypeExtension",
            "microsoft.graph.openTypeExtension",
        ]
        .iter()
        .any(|kind| id.eq_ignore_ascii_case(&format!("{kind}.{TASK_CREATED_BY}")))
}
/// Whether a contact's extended property is Bareed's own mark.
fn is_contact_mark(property: &Value) -> bool {
    property["id"]
        .as_str()
        .is_some_and(|id| id.eq_ignore_ascii_case(CREATED_BY))
}
/// Takes the mark off a contact or a task: it is not the user's to see, and an
/// edit never sends it. What other programs added stays.
pub(super) fn unmark(item: &mut Value) {
    let marks: [(&str, fn(&Value) -> bool); 2] = [
        ("extensions", is_task_mark),
        ("singleValueExtendedProperties", is_contact_mark),
    ];
    for (field, is_mark) in marks {
        let Some(entries) = item.get_mut(field).and_then(Value::as_array_mut) else {
            continue;
        };
        entries.retain(|entry| !is_mark(entry));
        if entries.is_empty() {
            if let Some(fields) = item.as_object_mut() {
                fields.remove(field);
            }
        }
    }
}
/// An item as Microsoft answered it, as Bareed keeps it.
pub(super) fn normalize(kind: &str, mut item: Value, list: &str, name: &str) -> Value {
    match kind {
        "tasks" => in_list(item, list, name),
        "people" => {
            unmark(&mut item);
            item
        }
        _ => item,
    }
}
fn made_by(task: &Value, operation: &str) -> bool {
    task["extensions"]
        .as_array()
        .into_iter()
        .flatten()
        .any(|e| {
            is_task_mark(e)
                && e["operationId"]
                    .as_str()
                    .is_some_and(|id| id.eq_ignore_ascii_case(operation))
        })
}
fn in_list(mut task: Value, list: &str, name: &str) -> Value {
    unmark(&mut task);
    if !list.is_empty() {
        task["listId"] = json!(list);
        task["listName"] = json!(name);
    }
    match task
        .pointer("/recurrence/pattern/type")
        .and_then(Value::as_str)
    {
        Some("daily") => task["repeat"] = json!("Daily"),
        Some("weekly") => task["repeat"] = json!("Weekly"),
        _ => {}
    }
    task
}

impl Graph {
    /// The item an earlier create made, as `{"item": …}`, or null when
    /// Microsoft has none. More than one is `{"ambiguous": true}`: which one
    /// the change is about can't be told, so none may be written. `path` is
    /// the collection it was created in.
    pub(super) fn find_created(
        &self,
        kind: &str,
        path: &str,
        list: &str,
        name: &str,
        data: &Value,
    ) -> Result<Value> {
        let operation = val(data, "/operation");
        if operation.is_empty()
            || !operation
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("Missing the change to look for.".into());
        }
        let mut found = vec![];
        match kind {
            "calendar" => {
                let day = |field: &str, days: i64| -> Result<String> {
                    let at = val(&data["body"], field);
                    let date = at
                        .get(..10)
                        .ok_or("The event has no date.")?
                        .parse::<chrono::NaiveDate>()?;
                    let date = date
                        .checked_add_signed(chrono::Duration::days(days))
                        .ok_or("The event has no date.")?;
                    Ok(format!("{date}T00:00:00Z"))
                };
                let (start, end) = (day("/start/dateTime", -2)?, day("/end/dateTime", 2)?);
                let view = format!("{}/calendarView", path.trim_end_matches("/events"));
                let fields = format!("{EVENT_FIELDS},transactionId");
                let query = [
                    ("$select", fields.as_str()),
                    ("startDateTime", start.as_str()),
                    ("endDateTime", end.as_str()),
                    ("$top", "200"),
                ];
                self.pages(&view, &query, |event| {
                    if val(&event, "/transactionId").eq_ignore_ascii_case(&operation) {
                        found.push(event);
                    }
                    Ok(())
                })?;
            }
            "people" => {
                let filter = format!("singleValueExtendedProperties/Any(ep: ep/id eq '{CREATED_BY}' and ep/value eq '{operation}')");
                self.pages(
                    path,
                    &[("$select", CONTACT_FIELDS), ("$filter", &filter)],
                    |contact| {
                        found.push(normalize(kind, contact, list, name));
                        Ok(())
                    },
                )?;
            }
            "tasks" => {
                // Never by title: another task may have the same one, and
                // this one may have a new one since.
                self.tasks_with_steps(path, &[], "extensions", &mut true, |task| {
                    if made_by(&task, &operation) {
                        found.push(normalize(kind, task, list, name));
                    }
                    Ok(())
                })?;
            }
            _ => return Err("Unknown collection.".into()),
        }
        // One listed on two pages is still one.
        found.sort_by_key(|item| val(item, "/id"));
        found.dedup_by_key(|item| val(item, "/id"));
        if found.len() > 1 {
            return Ok(json!({"ambiguous":true,"item":null}));
        }
        Ok(json!({"item":found.pop()}))
    }
    /// An item as Microsoft has it now, or `{"missing": true}`.
    pub(super) fn current_item(
        &self,
        kind: &str,
        path: &str,
        list: &str,
        name: &str,
    ) -> Result<Value> {
        let query: &[(&str, &str)] = match kind {
            "calendar" => &[("$select", EVENT_FIELDS)],
            "people" => &[("$select", CONTACT_FIELDS)],
            _ => &[],
        };
        let now = if kind == "tasks" {
            self.task_now(path)
        } else {
            self.req("GET", path, query, None)
        };
        match now {
            Ok(item) => Ok(json!({"item":normalize(kind, item, list, name)})),
            Err(e) if matches!(status_of(e.as_ref()), Some(404 | 410)) => {
                Ok(json!({"missing":true}))
            }
            Err(e) => Err(e),
        }
    }
    /// Writes only if the item is the version the change started from, and
    /// answers `{"conflict": status}` when it is not.
    pub(super) fn write_if_unchanged(
        &self,
        kind: &str,
        path: &str,
        list: &str,
        name: &str,
        data: &Value,
    ) -> Result<Value> {
        let found = self.current_item(kind, path, list, name)?;
        if found["missing"] == true {
            return Ok(json!({"conflict":404}));
        }
        let current = &found["item"];
        let now = crate::calendar::revision(current);
        let remove = data["remove"] == true;
        let base = &data["base"];
        let differs = |field: &str| !same(&base[field], &current[field]);
        let changed = match (data["etag"].as_str(), now.as_str()) {
            (Some(expected), Some(now)) => expected != now,
            // Without a version to compare, compare what the change replaces,
            // and everything a deletion would take.
            _ if !base.is_object() => true,
            _ if remove => compared(kind).into_iter().any(differs),
            _ => data["body"]
                .as_object()
                .into_iter()
                .flatten()
                .any(|(field, _)| field != "id" && differs(field)),
        };
        if changed {
            return Ok(json!({"conflict":412}));
        }
        let mut body = data["body"].clone();
        if let Some(fields) = body.as_object_mut() {
            fields.remove("id");
        }
        unmark(&mut body);
        let response = self.conditional_call(
            if remove { "DELETE" } else { "PATCH" },
            path,
            &[],
            (!remove).then_some(&body),
            now.as_str(),
        )??;
        let status = response.status().as_u16();
        if matches!(status, 404 | 409 | 412) {
            return Ok(json!({"conflict":status}));
        }
        let saved = Self::read(response)?;
        if remove {
            return Ok(json!({"ok":true}));
        }
        if saved["id"].is_string() && !crate::calendar::revision(&saved).is_null() {
            let mut saved = normalize(kind, saved, list, name);
            if kind == "tasks" {
                steps::forget_checklist(&mut saved);
            }
            return Ok(saved);
        }
        Ok(self.current_item(kind, path, list, name)?["item"].clone())
    }
}
