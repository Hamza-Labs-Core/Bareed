//! Calendar preferences, editable wall clocks and provider conversions.
use super::{boundary_viewer, merge_attendees};
use crate::{i18n::tr, store::val, zones, Result};
use chrono::{DateTime, Duration, NaiveDateTime, Timelike, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

pub const AVAILABILITY: &[(&str, &str)] = &[
    ("free", "Free"),
    ("tentative", "Tentative"),
    ("busy", "Busy"),
    ("oof", "Away"),
    ("workingElsewhere", "Working elsewhere"),
];

pub const PRIVACY: &[(&str, &str)] = &[
    ("normal", "Normal"),
    ("private", "Private"),
    ("personal", "Personal"),
    ("confidential", "Confidential"),
];

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Preferences {
    pub week: String,
    pub work_start: u32,
    pub work_end: u32,
    pub numbers: bool,
    pub reminder: i64,
    pub duration: i64,
    pub scale: u32,
    pub twelve: bool,
    pub date: String,
    pub zone: String,
    pub second: String,
    /// The names of the time zone columns; without one the city names it.
    pub label: String,
    pub second_label: String,
    pub third: String,
    pub third_label: String,
    pub fourth: String,
    pub fourth_label: String,
}
impl Default for Preferences {
    fn default() -> Self {
        Self {
            week: "Automatic".into(),
            work_start: 8,
            work_end: 17,
            numbers: false,
            reminder: 15,
            duration: 60,
            scale: 30,
            twelve: false,
            date: "YYYY-MM-DD".into(),
            zone: String::new(),
            second: String::new(),
            label: String::new(),
            second_label: String::new(),
            third: String::new(),
            third_label: String::new(),
            fourth: String::new(),
            fourth_label: String::new(),
        }
    }
}

#[cfg(not(test))]
static PREFS: std::sync::LazyLock<std::sync::RwLock<Preferences>> =
    std::sync::LazyLock::new(Default::default);
#[cfg(test)]
thread_local! {
    static PREFS: std::cell::RefCell<Preferences> = Default::default();
}
pub fn preferences() -> Preferences {
    #[cfg(test)]
    {
        PREFS.with_borrow(Clone::clone)
    }
    #[cfg(not(test))]
    {
        PREFS.read().unwrap_or_else(|e| e.into_inner()).clone()
    }
}
pub fn apply(p: Preferences) {
    #[cfg(test)]
    PREFS.with_borrow_mut(|current| *current = p);
    #[cfg(not(test))]
    {
        *PREFS.write().unwrap_or_else(|e| e.into_inner()) = p;
    }
}
impl Preferences {
    pub fn zone_name(&self) -> String {
        if self.zone.is_empty() {
            iana_time_zone::get_timezone()
                .ok()
                .filter(|s| zones::zone(s).is_some())
                .unwrap_or_else(|| "UTC".into())
        } else {
            self.zone.clone()
        }
    }
    pub fn hour_height(&self) -> i32 {
        match self.scale {
            15 => 104,
            60 => 36,
            _ => 52,
        }
    }
    pub fn clock(&self, t: NaiveDateTime) -> String {
        if self.twelve {
            format!(
                "{} {}",
                t.format("%-I:%M"),
                if t.hour() < 12 { tr("AM") } else { tr("PM") }
            )
        } else {
            t.format("%H:%M").to_string()
        }
    }
    pub fn date_label(&self, date: chrono::NaiveDate) -> String {
        date.format(match self.date.as_str() {
            "DD/MM/YYYY" => "%d/%m/%Y",
            "MM/DD/YYYY" => "%m/%d/%Y",
            _ => "%Y-%m-%d",
        })
        .to_string()
    }
}
pub fn viewer() -> jiff::tz::TimeZone {
    zones::zone(&preferences().zone).unwrap_or_else(zones::local)
}
pub fn now() -> NaiveDateTime {
    zones::wall_clock_in(Utc::now(), &viewer())
        .unwrap_or_else(|| chrono::Local::now().naive_local())
}

#[derive(Clone)]
pub struct Boundary {
    pub wall: NaiveDateTime,
    pub zone: String,
}
impl Boundary {
    pub fn instant(&self) -> Option<DateTime<Utc>> {
        zones::instant(self.wall, &self.zone)
    }
    pub fn shifted(&self, delta: Duration, zone: &str) -> Option<Self> {
        let wall = zones::wall_clock(self.instant()?.checked_add_signed(delta)?, zone)?;
        Some(Self {
            wall,
            zone: zone.into(),
        })
    }
}
pub fn boundaries(v: &Value) -> Option<(Boundary, Boundary)> {
    let read = |key: &str, original: &str| {
        let (wall, instant) = boundary_viewer(&Utc, v, key)?;
        let zone = [val(v, original), val(v, &format!("/{key}/timeZone"))]
            .into_iter()
            .find(|name| zones::zone(name).is_some())
            .unwrap_or_else(|| preferences().zone_name());
        let wall = if v["isAllDay"] == true {
            wall
        } else {
            instant
                .and_then(|at| zones::wall_clock(at, &zone))
                .unwrap_or(wall)
        };
        Some(Boundary { wall, zone })
    };
    Some((
        read("start", "/originalStartTimeZone")?,
        read("end", "/originalEndTimeZone")?,
    ))
}

pub fn agenda(v: &Value) -> String {
    let text = val(v, "/body/content");
    if val(v, "/body/contentType").eq_ignore_ascii_case("html") {
        let safe = crate::provider::mime::safe_html(&text);
        crate::rich::markdown(&safe).unwrap_or_else(|| crate::rich::plain(&safe))
    } else {
        text
    }
}
/// Only emit supported formatting. Raw HTML is literal and destinations go
/// through the same allowlist as links in received mail.
fn agenda_html(text: &str) -> String {
    use crate::print::escape_html;
    use pulldown_cmark::{Event, Parser, Tag, TagEnd};
    let mut out = String::new();
    for token in Parser::new(text) {
        match token {
            Event::Start(Tag::Strong) => out.push_str("<strong>"),
            Event::End(TagEnd::Strong) => out.push_str("</strong>"),
            Event::Start(Tag::Emphasis) => out.push_str("<em>"),
            Event::End(TagEnd::Emphasis) => out.push_str("</em>"),
            Event::Start(Tag::Link { dest_url, .. }) => {
                out.push_str(&format!("<a href=\"{}\">", escape_html(&dest_url)))
            }
            Event::End(TagEnd::Link) => out.push_str("</a>"),
            Event::Start(Tag::Item) => out.push_str("• "),
            Event::End(TagEnd::Item | TagEnd::Paragraph | TagEnd::Heading(_))
            | Event::SoftBreak
            | Event::HardBreak => out.push_str("<br>"),
            Event::Text(t) | Event::Code(t) | Event::InlineHtml(t) | Event::Html(t) => {
                out.push_str(&escape_html(&t))
            }
            _ => {}
        }
    }
    crate::provider::mime::safe_html(&out)
}

pub fn attendees(required: &str, optional: Option<&str>, existing: &Value) -> Result<Value> {
    let parse = |line: &str| {
        crate::provider::mime::graph_recipients(line)
            .map_err(|e| crate::i18n::tr1("Check the invited addresses. {}", &e))
    };
    let mut people = merge_attendees(&parse(required)?, existing);
    if let Some(line) = optional {
        let mut seen = std::collections::HashSet::new();
        let mut result = Vec::new();
        let mut others = merge_attendees(&parse(line)?, existing);
        for (list, role) in [(&mut people, "required"), (&mut others, "optional")] {
            for a in list.as_array_mut().into_iter().flatten() {
                if !seen.insert(val(a, "/emailAddress/address").to_lowercase()) {
                    return Err(tr("List each attendee only once.").into());
                }
                if a["type"] != "resource" {
                    a["type"] = json!(role);
                }
                result.push(a.take());
            }
        }
        people = Value::Array(result);
    }
    Ok(people)
}

/// Graph PATCH omits untouched content (including provider-specific markup).
/// Local stores replace records, so merge the patch over the saved record.
pub fn patch(b: &Value, old: &Value, outlook: bool) -> Result<Value> {
    let start = DateTime::parse_from_rfc3339(&val(b, "/start"))?;
    let end = DateTime::parse_from_rfc3339(&val(b, "/end"))?;
    if end <= start {
        return Err(tr("End must follow start.").into());
    }
    let all_day = b["allDay"] == true;
    // Legacy series requests omit the zone. New forms supply each boundary
    // independently, with the start zone defining the recurrence clock.
    let recurring = b["recurrence"].is_object();
    let fallback =
        if recurring && !all_day && b["recurrence"]["range"]["recurrenceTimeZone"].is_null() {
            preferences().zone_name()
        } else {
            "UTC".to_owned()
        };
    let at = |t: DateTime<chrono::FixedOffset>, key: &str| -> Result<Value> {
        let zone = if all_day {
            "UTC"
        } else {
            b[key].as_str().unwrap_or(&fallback)
        };
        let time = if all_day {
            t.naive_local()
        } else {
            zones::wall_clock(t.with_timezone(&Utc), zone).ok_or(tr("Choose a valid time zone."))?
        };
        Ok(json!({"dateTime":time.format("%Y-%m-%dT%H:%M:%S").to_string(),"timeZone":zone}))
    };
    let mut value = json!({"subject": b["title"]});
    // The first exception borrows metadata from its master, never its dates.
    let first_exception = b["seriesMasterId"].is_string() && super::is_series_master(old);
    if b["keepTimes"] != true || !old.is_object() || first_exception {
        value["isAllDay"] = json!(all_day);
        value["start"] = at(start, "startZone")?;
        value["end"] = at(end, "endZone")?;
    }
    if recurring {
        if !outlook || b["keepSchedule"] != true {
            value["recurrence"] = b["recurrence"].clone();
            if !all_day
                && b["keepSchedule"] != true
                && value["recurrence"]["range"]["recurrenceTimeZone"].is_null()
            {
                value["recurrence"]["range"]["recurrenceTimeZone"] =
                    json!(b["startZone"].as_str().unwrap_or(&fallback));
            }
        }
        if !outlook {
            value["type"] = json!("seriesMaster");
        }
    } else if !outlook && b["seriesMasterId"].is_string() {
        value["type"] = json!("exception");
        value["seriesMasterId"] = b["seriesMasterId"].clone();
        value["originalStart"] = b["originalStart"].clone();
        value["recurrence"] = Value::Null;
    }
    if old.is_null() || val(old, "/location/displayName") != val(b, "/location") {
        value["location"] = json!({"displayName":b["location"]});
    }
    if let Some(text) = b["agenda"].as_str() {
        value["body"] = json!({"contentType":"html","content":agenda_html(text)});
        super::meeting_link::keep(&mut value, old);
    }
    if let Some(link) = b["meetingLink"].as_str() {
        super::meeting_link::attach(&mut value, old, link)?;
    }
    for (key, allowed) in [("showAs", AVAILABILITY), ("sensitivity", PRIVACY)] {
        if b[key]
            .as_str()
            .is_some_and(|s| allowed.iter().any(|a| a.0 == s))
        {
            value[key] = b[key].clone();
        }
    }
    if let Some(m) = b["reminder"].as_i64() {
        value["isReminderOn"] = json!(m >= 0);
        if m >= 0 {
            value["reminderMinutesBeforeStart"] = json!(m);
        }
    }
    if let Some(line) = b["attendees"].as_str() {
        value["attendees"] = attendees(line, b["optional"].as_str(), old)?;
    }
    if outlook && b["room"].is_object() {
        super::availability::attach_room(&mut value, old, &b["room"])?;
    }
    if !outlook {
        if let Some(record) = old.as_object() {
            for (key, field) in record {
                // The organizer reads the old delivery flag to decide whether to
                // retry and sets it again only if the new delivery is uncertain.
                if key != "unclear" && value.get(key).is_none() {
                    value[key] = field.clone();
                }
            }
        }
        for (key, source) in [
            ("originalStartTimeZone", "start"),
            ("originalEndTimeZone", "end"),
        ] {
            if b["keepTimes"] != true && old.get(key).is_some() {
                value[key] = value[source]["timeZone"].clone();
            }
        }
    }
    tracing::debug!(
        event = "calendar.event.prepared",
        editing = old.is_object(),
        all_day,
        outlook
    );
    Ok(value)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graph_utc_response_reopens_in_original_zones() {
        let event = json!({"start":{"dateTime":"2026-03-08T06:30:00","timeZone":"UTC"},
            "end":{"dateTime":"2026-03-08T07:30:00","timeZone":"UTC"},
            "originalStartTimeZone":"Eastern Standard Time","originalEndTimeZone":"Europe/London"});
        let (start, end) = boundaries(&event).unwrap();
        assert_eq!(start.wall.hour(), 1);
        assert_eq!(end.wall.hour(), 7);
        let moved = start.instant().unwrap() + Duration::hours(1);
        assert_eq!(
            crate::zones::wall_clock(moved, &start.zone).unwrap().hour(),
            3
        );
    }

    #[test]
    fn changing_role_keeps_response_and_name() {
        let event = json!({"attendees":[{"type":"optional","status":{"response":"accepted"},
            "emailAddress":{"name":"Sam","address":"sam@example.org"}}]});
        let people = attendees("sam@example.org", Some(""), &event).unwrap();
        assert_eq!(people[0]["type"], "required");
        assert_eq!(people[0]["status"]["response"], "accepted");
        assert_eq!(people[0]["emailAddress"]["name"], "Sam");
        assert!(attendees("sam@example.org", Some("SAM@example.org"), &event).is_err());
    }
}
