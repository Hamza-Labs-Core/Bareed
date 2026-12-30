//! Writes a whole calendar as one iCalendar file, an event at a time, so its
//! size never depends on memory. Everything the file leaves out is counted.
use super::render_event;
use crate::{store::val, Result};
use chrono::{DateTime, Utc};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{hash_map::DefaultHasher, HashSet},
    hash::{Hash, Hasher},
    io::Write,
};

/// What an export wrote and what it had to leave out.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct Exported {
    pub events: usize,
    /// Stored events that could not be read.
    pub unreadable: usize,
    /// Events without a usable start or end.
    pub unrendered: usize,
    /// Repeating events written as the one event that starts them.
    pub single: usize,
    pub bytes: usize,
}
impl Exported {
    pub fn left_out(&self) -> usize {
        self.unreadable + self.unrendered
    }
}

/// The event as its `VEVENT` lines. Untrusted bidi controls are stripped from
/// the text, and `seen` keeps every identifier in the file unique: calendar
/// programs merge or refuse events that share one.
fn component(event: &Value, seen: &mut HashSet<u64>, now: DateTime<Utc>) -> Option<String> {
    let mut clean = event.clone();
    if let Some(subject) = clean["subject"].as_str() {
        clean["subject"] = json!(crate::bidi::strip_bidi_controls(subject));
    }
    if let Some(place) = clean
        .pointer("/location/displayName")
        .and_then(Value::as_str)
    {
        clean["location"]["displayName"] = json!(crate::bidi::strip_bidi_controls(place));
    }
    let mut fresh = |uid: &str| {
        let mut hash = DefaultHasher::new();
        uid.hash(&mut hash);
        seen.insert(hash.finish())
    };
    let mut uid = val(event, "/iCalUId");
    uid.retain(|c| !c.is_control());
    if uid.trim().is_empty() || !fresh(&uid) {
        let id = Sha256::digest(val(event, "/id").as_bytes());
        uid = format!("{id:x}@bareed.localhost");
        fresh(&uid);
    }
    clean["iCalUId"] = json!(uid);
    let file = render_event(&clean, None, &[], event["isCancelled"] == true, now)?;
    let start = file.find("BEGIN:VEVENT\r\n")?;
    let end = file.rfind("END:VCALENDAR")?;
    file.get(start..end).map(str::to_owned)
}

/// Writes `events` to `out`. An event that could not be read comes as `None`
/// and is counted; an error stops the export, as the rest is then unknown.
pub(crate) fn calendar_export(
    events: impl Iterator<Item = Result<Option<Value>>>,
    out: &mut impl Write,
) -> Result<Exported> {
    let now = Utc::now();
    let mut done = Exported::default();
    let mut seen = HashSet::new();
    let mut put = |text: &str| -> Result<usize> {
        out.write_all(text.as_bytes())?;
        Ok(text.len())
    };
    done.bytes += put("BEGIN:VCALENDAR\r\nPRODID:-//Hamza Labs//Bareed//EN\r\nVERSION:2.0\r\nCALSCALE:GREGORIAN\r\n")?;
    for event in events {
        let Some(event) = event? else {
            done.unreadable += 1;
            continue;
        };
        let Some(text) = component(&event, &mut seen, now) else {
            done.unrendered += 1;
            continue;
        };
        done.bytes += put(&text)?;
        done.events += 1;
        done.single += usize::from(event["recurrence"].is_object() || event["repeats"] == true);
    }
    done.bytes += put("END:VCALENDAR\r\n")?;
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::invitation::calendar_items;

    #[test]
    fn a_calendar_of_several_events_reads_back() {
        let events = vec![
            json!({
                "iCalUId": "exp-1@example.test",
                "sequence": 0,
                "subject": "Sprint\u{202E} Planning",
                "isAllDay": false,
                "start": {"dateTime": "2026-12-20T09:00:00", "timeZone": "UTC"},
                "end": {"dateTime": "2026-12-20T10:00:00", "timeZone": "UTC"},
                "location": {"displayName": "Room A"}
            }),
            json!({
                "iCalUId": "exp-2@example.test",
                "sequence": 0,
                "subject": "مراجعة المشروع",
                "isAllDay": false,
                "start": {"dateTime": "2026-12-21T13:00:00", "timeZone": "UTC"},
                "end": {"dateTime": "2026-12-21T14:00:00", "timeZone": "UTC"}
            }),
        ];
        let mut file: Vec<u8> = vec![];
        let done = calendar_export(events.into_iter().map(|e| Ok(Some(e))), &mut file).unwrap();
        assert_eq!((done.events, done.left_out(), done.single), (2, 0, 0));
        assert_eq!(done.bytes, file.len());
        let text = std::str::from_utf8(&file).unwrap();
        assert!(!text.chars().any(crate::bidi::is_bidi_control));
        assert!(text.split("\r\n").all(|line| line.len() <= 75));
        let parsed = calendar_items(&file).unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].subject, "Sprint Planning");
        assert_eq!(parsed[1].subject, "مراجعة المشروع");
    }

    #[test]
    fn a_storage_error_stops_the_export() {
        let events = [Ok(None), Err("storage".into())];
        assert!(calendar_export(events.into_iter(), &mut Vec::<u8>::new()).is_err());
    }
}
