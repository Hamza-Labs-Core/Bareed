//! Events, contacts and tasks kept on this computer, shown beside those of
//! the mailbox in view. They stay where they were made: a list marks their
//! ids, and a change to a marked item goes back to this computer's own.
use super::*;
use crate::calendar::LOCAL;

/// Marks the id of an item kept on this computer in a mailbox's lists.
const MARK: &str = "@here/";
/// This computer's calendar, in a mailbox's calendar list.
pub const CALENDAR: &str = "@here/calendar";

/// The item's own id when `id` is marked as kept on this computer.
pub fn own_id(id: &str) -> Option<&str> {
    id.strip_prefix(MARK)
}
fn marked(mut item: Value) -> Value {
    item["id"] = json!(format!("{MARK}{}", val(&item, "/id")));
    item
}
fn marked_event(event: Value) -> Value {
    let mut event = marked(event);
    if let Some(master) = event["seriesMasterId"].as_str().filter(|s| !s.is_empty()) {
        event["seriesMasterId"] = json!(format!("{MARK}{master}"));
    }
    event["calendarId"] = json!(CALENDAR);
    event
}

/// Sends a change of an item kept on this computer to this computer's own
/// items, whichever mailbox was in view.
pub fn route(account: &str, mut req: Value) -> (&str, Value) {
    let new_here = req["op"] == "item" && req["body"]["calendar"] == CALENDAR;
    let mut here = new_here;
    if matches!(
        req["op"].as_str(),
        Some("item" | "remove-item" | "event-categories" | "calendar-master")
    ) {
        for at in ["/id", "/body/id", "/body/seriesMasterId"] {
            if let Some(id) = req.pointer_mut(at) {
                if let Some(own) = id.as_str().and_then(own_id).map(str::to_owned) {
                    *id = json!(own);
                    here = true;
                }
            }
        }
    }
    if req["op"] == "calendar-reminders" && req["body"]["id"] == CALENDAR {
        here = true;
    }
    if new_here {
        if let Some(body) = req["body"].as_object_mut() {
            body.remove("calendar");
        }
    }
    (if here { LOCAL } else { account }, req)
}

impl Store {
    /// A listed item in full, wherever it is kept.
    pub fn listed_record(&self, account: &str, kind: &str, id: &str) -> Result<Value> {
        if kind == "tasks" && id.starts_with(tasks::FLAG) {
            return self.flag_task(account, id);
        }
        match own_id(id) {
            Some(own) if kind == "calendar" => Ok(marked_event(self.record(LOCAL, kind, own)?)),
            Some(own) => Ok(marked(self.record(LOCAL, kind, own)?)),
            None => self.record(account, kind, id),
        }
    }

    /// The events kept on this computer, as the calendar of `account` shows
    /// them; none when they are that calendar's own.
    pub(super) fn events_here(&self, account: &str) -> Result<Vec<Value>> {
        if account == LOCAL {
            return Ok(vec![]);
        }
        Ok(self.events(LOCAL)?.into_iter().map(marked_event).collect())
    }

    /// This computer's calendar in the calendar list of a mailbox.
    pub(super) fn calendar_here(&self, shown: bool, reminds: bool) -> crate::calendar::Source {
        crate::calendar::Source {
            id: CALENDAR.into(),
            name: crate::i18n::tr("On this computer").into(),
            color: None,
            shown,
            reminds,
            teams: false,
            can_edit: true,
            default: false,
        }
    }

    /// Like [`Store::items`], with those kept on this computer after the mailbox's.
    pub fn listed_items(&self, account: &str, kind: &str, query: &str, page: usize, cancelled: &dyn Fn() -> bool) -> Result<Vec<Entry>> {
        if kind == "tasks" {
            return self.task_page(account, query, page, cancelled);
        }
        if account == LOCAL || !matches!(kind, "calendar" | "people" | "tasks") {
            return self.items(account, kind, query, page, cancelled);
        }
        self.items_of(&[account, LOCAL], kind, query, page, cancelled)
    }

    /// The entry id of an item of `owner` in a list of `shown`.
    pub(crate) fn entry_id(owner: &str, shown: &str, id: String) -> String {
        if owner == LOCAL && shown != LOCAL { format!("{MARK}{id}") } else { id }
    }

    /// Before reminders had a switch of their own, a hidden calendar did not
    /// remind. Once, the calendars hidden then have their reminders switched
    /// off, so none starts to remind by itself after an update.
    pub(super) fn keep_hidden_calendars_silent(&self) -> Result<()> {
        let done = key(&["settings", "calendar-reminders-apart"]);
        if self.db.get(&done)?.is_some() {
            return Ok(());
        }
        for row in self.rows(key(&["calendars"])) {
            let (k, hidden) = row?;
            let parts = split_key(&k);
            if parts.len() != 3 || parts[2] != b"hidden" {
                continue;
            }
            let silent = key(&["calendars", &String::from_utf8_lossy(parts[1]), "silent"]);
            if self.db.get(&silent)?.is_none() {
                self.db.put(silent, hidden)?;
            }
        }
        self.db.put(done, b"1")?;
        Ok(())
    }

    /// The calendars whose reminders were switched off.
    pub fn silent_calendars(&self, account: &str) -> Result<std::collections::HashSet<String>> {
        Ok(match self.db.get(key(&["calendars", account, "silent"]))? {
            Some(data) => serde_json::from_slice::<Vec<String>>(&data)?.into_iter().collect(),
            None => Default::default(),
        })
    }

    /// Switches one calendar's reminders on or off, shown or not.
    pub fn remind_of_calendar(&self, account: &str, id: &str, on: bool) -> Result<()> {
        self.retrying(|| {
            let tx = self.tx();
            let k = key(&["calendars", account, "silent"]);
            let mut silent: BTreeSet<String> = match tx.get_for_update(&k, true)? {
                Some(data) => serde_json::from_slice(&data)?,
                None => BTreeSet::new(),
            };
            if on {
                silent.remove(id);
            } else {
                silent.insert(id.to_owned());
            }
            tx.put(k, serde_json::to_vec(&silent)?)?;
            self.commit(tx)
        })?;
        self.calendar.bump();
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_calendar_hidden_before_the_update_stays_silent() {
        let dir = tempfile::tempdir().unwrap();
        let hidden = |s: &Store, id: &str| s.show_calendar("a@example.test", id, false).unwrap();
        let silent = |s: &Store| s.silent_calendars("a@example.test").unwrap().into_iter().collect::<Vec<_>>();
        {
            let s = Store::open(dir.path()).unwrap();
            hidden(&s, "old");
            assert!(silent(&s).is_empty());
            // As a profile of the version before.
            s.db.delete(key(&["settings", "calendar-reminders-apart"])).unwrap();
        }
        {
            let s = Store::open(dir.path()).unwrap();
            assert_eq!(silent(&s), ["old"]);
            // From here on, hiding is only hiding, and the choice is the person's.
            hidden(&s, "new");
            s.remind_of_calendar("a@example.test", "old", true).unwrap();
        }
        assert!(silent(&Store::open(dir.path()).unwrap()).is_empty());
    }
}
