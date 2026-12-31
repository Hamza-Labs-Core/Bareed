//! Interpret the Graph availabilityView in five-minute intervals. Missing data
//! must never become an invitation, even when a different attendee is free.
use crate::{Result, i18n::tr, store::val};
use chrono::{DateTime, Duration, Utc};
use serde_json::{Value, json};

#[derive(Clone, Copy, Debug)]
pub(crate) struct Window {
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
}

impl Window {
    pub fn parse(value: &Value) -> Result<Self> {
        let parse = |name: &str| {
            value[name]
                .as_str()
                .and_then(|v| v.parse::<DateTime<Utc>>().ok())
                .ok_or(tr("Check the event's dates."))
        };
        let w = Self {
            start: parse("start")?,
            end: parse("end")?,
        };
        if w.end <= w.start || w.end - w.start > Duration::hours(24) {
            return Err(tr("Choose a timed meeting of up to 24 hours.").into());
        }
        Ok(w)
    }

    pub fn shifted(self, half_hours: usize) -> Self {
        let offset = Duration::minutes(30 * half_hours as i64);
        Self {
            start: self.start + offset,
            end: self.end + offset,
        }
    }

    pub fn query(self, schedules: &[String]) -> Value {
        let utc =
            |at: DateTime<Utc>| json!({"dateTime":at.format("%FT%T").to_string(),"timeZone":"UTC"});
        json!({"schedules":schedules,"startTime":utc(self.start),"endTime":utc(self.end),"availabilityViewInterval":5})
    }

    #[cfg_attr(not(test), allow(dead_code))]
    pub fn state(self, results: &[Value], address: &str, half_hours: usize) -> &'static str {
        self.state_from(results, address, half_hours * 6)
    }
    /// The same, `from` five-minute steps into what was asked for.
    pub fn state_from(self, results: &[Value], address: &str, from: usize) -> &'static str {
        match self.kind_from(results, address, from) {
            "tentative" | "busy" | "oof" => "busy",
            "free" => "free",
            _ => "unknown",
        }
    }
    /// What the calendar says of the time, as Microsoft tells it apart.
    pub fn kind_from(self, results: &[Value], address: &str, from: usize) -> &'static str {
        let mut matches = results.iter().filter(|r| {
            r["scheduleId"]
                .as_str()
                .is_some_and(|s| s.eq_ignore_ascii_case(address))
        });
        let Some(item) = matches.next() else {
            return "unknown";
        };
        if matches.next().is_some() || !item["error"].is_null() {
            return "unknown";
        }
        let size = ((self.end - self.start).num_seconds() + 299) / 300;
        let Some(bytes) = item["availabilityView"]
            .as_str()
            .and_then(|v| v.as_bytes().get(from..from + size as usize))
        else {
            return "unknown";
        };
        for (code, kind) in [(b'2', "busy"), (b'3', "oof"), (b'1', "tentative")] {
            if bytes.contains(&code) {
                return kind;
            }
        }
        if bytes.iter().all(|&v| v == b'0') {
            "free"
        } else if bytes.iter().all(|&v| matches!(v, b'0' | b'4')) {
            "workingElsewhere"
        } else {
            "unknown"
        }
    }
}

pub(crate) fn attach_room(event: &mut Value, old: &Value, room: &Value) -> Result<()> {
    let address = val(room, "/address");
    if address.is_empty()
        || crate::provider::delivery::single(&address).as_deref() != Some(address.as_str())
    {
        return Err(tr("Select an available room.").into());
    }
    if !event["attendees"].is_array() {
        event["attendees"] = json!(old["attendees"].as_array().cloned().unwrap_or_default());
    }
    let people = event["attendees"]
        .as_array_mut()
        .ok_or(tr("Select an available room."))?;
    let name = val(room, "/name");
    if let Some(found) = people
        .iter_mut()
        .find(|p| val(p, "/emailAddress/address").eq_ignore_ascii_case(&address))
    {
        found["type"] = json!("resource");
    } else {
        people.push(json!({"type":"resource","emailAddress":{"address":address,"name":name}}));
    }
    event["location"] =
        json!({"displayName":name,"locationEmailAddress":address,"locationType":"conferenceRoom"});
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_data_or_partial_coverage_is_not_free() {
        let w =
            Window::parse(&json!({"start":"2026-01-01T09:00:00Z","end":"2026-01-01T09:26:00Z"}))
                .unwrap();
        for (view, state) in [
            ("000000", "free"),
            ("00000", "unknown"),
            ("00000?", "unknown"),
            ("000100", "busy"),
        ] {
            assert_eq!(
                w.state(&[json!({"scheduleId":"A","availabilityView":view})], "a", 0),
                state
            );
        }
        let error = json!({"scheduleId":"a","availabilityView":"000000","error":{"responseCode":"unknown"}});
        assert_eq!(w.state(&[error], "a", 0), "unknown");
        assert_eq!(w.state(&[], "a", 0), "unknown");
    }
    #[test]
    fn booking_preserves_room_attendees_and_their_status() {
        let old = json!({"attendees":[{"type":"resource","emailAddress":{"address":"room@example.test"},"status":{"response":"accepted"}}]});
        let mut patch = json!({});
        for address in ["other@example.test", "ROOM@example.test"] {
            attach_room(&mut patch, &old, &json!({"address":address,"name":"Room"})).unwrap();
        }
        assert_eq!(patch["attendees"].as_array().unwrap().len(), 2);
        assert_eq!(patch["attendees"][0], old["attendees"][0]);
        assert_eq!(patch["attendees"][1]["type"], "resource");
    }
}
