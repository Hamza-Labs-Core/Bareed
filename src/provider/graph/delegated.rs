//! Calendars other people share with the user. They are read and changed in
//! their owner's mailbox; nothing here falls back to the user's own.
use super::*;
use crate::{calendar::shared, i18n::tr};

/// What Microsoft said, with words for what it means to a shared calendar.
#[derive(Debug)]
struct Explained {
    status: Status,
    text: &'static str,
}
impl std::fmt::Display for Explained {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.text)
    }
}
impl std::error::Error for Explained {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.status)
    }
}

/// The address of one calendar: the user's own, or one in another mailbox.
pub(super) fn root(calendar: &str) -> String {
    match shared::parts(calendar) {
        Some((owner, id)) => format!("/users/{}/calendars/{}", quote(owner), quote(id)),
        None => format!("/me/calendars/{}", quote(calendar)),
    }
}

/// Whether Microsoft said that a calendar of someone else may no longer be
/// read, and not only that it can't be read now.
pub(super) fn access_lost(calendar: &str, e: &(dyn std::error::Error + 'static)) -> bool {
    shared::is_shared(calendar) && matches!(status_of(e), Some(403 | 404))
}

/// Says what a refusal means when `calendar` is someone else's.
pub(super) fn explained<T>(calendar: &str, result: Result<T>) -> Result<T> {
    result.map_err(|e| {
        let status = status_of(e.as_ref());
        match status {
            Some(code @ (403 | 404)) if shared::is_shared(calendar) => {
                tracing::warn!(
                    event = "calendar.shared.refused",
                    provider = "graph",
                    status = code
                );
                Box::new(Explained {
                    status: Status(code, String::new()),
                    text: if code == 403 {
                        tr("You don't have permission for this shared calendar. Ask its owner for access, then refresh.")
                    } else {
                        tr("This event or shared calendar is no longer there. Refresh the calendar.")
                    },
                })
            }
            _ => e,
        }
    })
}

/// A mounted calendar's record, and the error that kept it from being read.
pub(super) type Mounted = (Value, Option<Box<dyn std::error::Error>>);

impl Graph {
    /// The mounted calendars as their mailboxes describe them now. `config`
    /// tells whether the user let Bareed change shared calendars at all.
    pub(super) fn mounted_calendars(&self, config: &Value, mounts: &Value) -> Result<Vec<Mounted>> {
        let may_write =
            crate::provider::oauth::has_exchange_scope(config, "Calendars.ReadWrite.Shared");
        let mut out = vec![];
        for mount in mounts.as_array().into_iter().flatten() {
            let id = val(mount, "/id");
            if shared::parts(&id).is_none() {
                continue;
            }
            let found = self.req("GET", &root(&id), &[("$select", CALENDAR_FIELDS)], None);
            let (mut record, failed) = match found {
                Ok(record) => (record, None),
                Err(e) if status_of(e.as_ref()) == Some(401) => return Err(e),
                Err(e) => (json!({}), Some(e)),
            };
            if let Some(failed) = &failed {
                // Out of reach for a moment, it can still be changed offline.
                let lost = access_lost(&id, failed.as_ref());
                record["canEdit"] = json!(mount["canEdit"] == true && !lost);
                if lost || mount["accessLost"] == true {
                    record["accessLost"] = json!(true);
                }
            } else {
                record["canEdit"] = json!(record["canEdit"] == true && may_write);
            }
            record["id"] = json!(id);
            record["isDefaultCalendar"] = json!(false);
            if val(&record, "/name").is_empty() {
                record["name"] = mount["lastName"].clone();
            }
            for field in ["name", "color"] {
                if !val(mount, &format!("/{field}")).is_empty() {
                    record[field] = mount[field].clone();
                    if field == "color" {
                        record["hexColor"] = json!("");
                    }
                }
            }
            out.push((record, failed));
        }
        Ok(out)
    }

    /// The calendar of `owner` this account was given, for mounting it.
    pub(super) fn shared_calendar(&self, owner: &str) -> Result<Value> {
        let path = format!("/users/{}/calendar", quote(owner));
        let found = self.req("GET", &path, &[("$select", "id,name,canEdit")], None);
        explained(&shared::id(owner, "calendar"), found)
    }
}
