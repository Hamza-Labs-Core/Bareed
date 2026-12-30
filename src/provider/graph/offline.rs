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
const CONTACT_FIELDS: &str = "id,changeKey,displayName,companyName,emailAddresses,businessPhones,homePhones,mobilePhone,\
homeAddress,businessAddress,otherAddress,jobTitle,department,birthday,personalNotes,businessHomePage,categories";

/// Marks a new item so it can be found if the answer to its create is lost.
/// Tasks take no such mark; they are found by title and time.
pub(super) fn mark_created(kind: &str, operation: &str, body: &mut Value) {
    if operation.is_empty() || !body.is_object() {
        return;
    }
    match kind {
        "calendar" => body["transactionId"] = json!(operation),
        "people" => {
            body["singleValueExtendedProperties"] = json!([{"id":CREATED_BY,"value":operation}])
        }
        _ => {}
    }
}
fn in_list(mut task: Value, list: &str, name: &str) -> Value {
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
    /// Microsoft has none. `path` is the collection it was created in.
    pub(super) fn find_created(&self, kind: &str, path: &str, data: &Value) -> Result<Value> {
        let operation = val(data, "/operation");
        if operation.is_empty()
            || !operation
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err("Missing the change to look for.".into());
        }
        let mut found = Value::Null;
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
                        found = event;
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
                        found = contact;
                        Ok(())
                    },
                )?;
            }
            "tasks" => {
                let title = val(data, "/body/title");
                let since = data["since"]
                    .as_i64()
                    .ok_or("Missing the change to look for.")?;
                let filter = format!("title eq '{}'", title.replace('\'', "''"));
                self.pages(path, &[("$filter", &filter)], |task| {
                    let made =
                        chrono::DateTime::parse_from_rfc3339(&val(&task, "/createdDateTime")).ok();
                    // Two clocks rarely agree to the minute.
                    if task["title"] == title.as_str()
                        && made.is_some_and(|at| at.timestamp() >= since - 120)
                    {
                        found = in_list(task, &val(data, "/listId"), &val(data, "/listName"));
                    }
                    Ok(())
                })?;
            }
            _ => return Err("Unknown collection.".into()),
        }
        Ok(json!({"item":found}))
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
        match self.req("GET", path, query, None) {
            Ok(item) if kind == "tasks" => Ok(json!({"item":in_list(item, list, name)})),
            Ok(item) => Ok(json!({"item":item})),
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
        let changed = match (data["etag"].as_str(), now.as_str()) {
            (Some(expected), Some(now)) => expected != now,
            // Without a version to compare, compare what the change replaces.
            _ => data["body"]
                .as_object()
                .into_iter()
                .flatten()
                .any(|(field, _)| {
                    field != "id"
                        && data["base"]
                            .get(field)
                            .is_some_and(|old| !old.is_null() && *old != current[field.as_str()])
                }),
        };
        if changed {
            return Ok(json!({"conflict":412}));
        }
        let remove = data["remove"] == true;
        let mut body = data["body"].clone();
        if let Some(fields) = body.as_object_mut() {
            fields.remove("id");
        }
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
            return Ok(if kind == "tasks" {
                in_list(saved, list, name)
            } else {
                saved
            });
        }
        Ok(self.current_item(kind, path, list, name)?["item"].clone())
    }
}
