//! Month layout for the calendar view. Pure data: the reader thread builds a
//! `Month` from stored events and the UI thread only renders it.
use crate::{store::val, Result};
use chrono::{
    DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc,
};
use serde_json::Value;

/// Profile key for calendar, task and contact records kept on this computer
/// when no mailbox is connected. Never stored as an account.
pub const LOCAL: &str = "local";

#[derive(Clone, Debug)]
pub struct Event {
    pub id: String,
    pub subject: String,
    pub location: String,
    pub start: NaiveDateTime,
    pub end: NaiveDateTime,
    /// The provider calendar holding the event; empty for local events.
    pub calendar: String,
    pub categories: Vec<String>,
    pub raw: Value,
}
/// One of the account's calendars, as the calendar list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub color: Option<(u8, u8, u8)>,
    pub shown: bool,
    pub can_edit: bool,
    pub default: bool,
}
impl Source {
    pub fn from(v: &Value, hidden: &std::collections::HashSet<String>) -> Self {
        let id = val(v, "/id");
        Self {
            shown: !hidden.contains(&id),
            id,
            name: val(v, "/name"),
            color: color(&val(v, "/color"), &val(v, "/hexColor")),
            can_edit: v["canEdit"] != false,
            default: v["isDefaultCalendar"] == true,
        }
    }
}
/// A calendar's colour: Outlook's own hex colour when set, else its named
/// preset. "auto" and unknown names have none; the view uses its accent.
pub fn color(name: &str, hex: &str) -> Option<(u8, u8, u8)> {
    let hex = hex.trim().trim_start_matches('#');
    if hex.len() == 6 && hex.is_ascii() {
        if let Ok(n) = u32::from_str_radix(hex, 16) {
            return Some(((n >> 16) as u8, (n >> 8) as u8, n as u8));
        }
    }
    Some(match name {
        "lightBlue" => (0x3a, 0x7b, 0xd5),
        "lightGreen" => (0x3f, 0xa3, 0x4d),
        "lightOrange" => (0xe8, 0x83, 0x3a),
        "lightGray" => (0x8a, 0x8a, 0x8a),
        "lightYellow" => (0xc9, 0xa2, 0x00),
        "lightTeal" => (0x1a, 0xa3, 0xa3),
        "lightPink" => (0xd6, 0x53, 0x8a),
        "lightBrown" => (0x9c, 0x6b, 0x3e),
        "lightRed" => (0xd6, 0x45, 0x45),
        _ => return None,
    })
}
pub fn hex((r, g, b): (u8, u8, u8)) -> String {
    format!("#{r:02x}{g:02x}{b:02x}")
}
fn response_label(r: &str) -> &'static str {
    match r {
        "accepted" => "Accepted",
        "tentativelyAccepted" => "Tentative",
        "declined" => "Declined",
        "organizer" => "Organizer",
        _ => "No response yet",
    }
}
fn person(v: &Value) -> String {
    let (name, address) = (val(v, "/emailAddress/name"), val(v, "/emailAddress/address"));
    match (name.trim().is_empty() || name.eq_ignore_ascii_case(&address), address.is_empty()) {
        (true, _) => address,
        (false, true) => name,
        (false, false) => format!("{name} <{address}>"),
    }
}
/// An invitation the signed-in user can answer: someone else organizes it
/// and asked for responses. Local events never qualify.
pub fn is_invite(v: &Value) -> bool {
    v["isOrganizer"] == false && v["responseRequested"] != false && v["isCancelled"] != true
}
/// Organizer, the user's own response, attendees and reminder, one per line.
pub fn details(v: &Value) -> String {
    let mut lines = vec![];
    let calendar = val(v, "/calendarName");
    if !calendar.is_empty() {
        lines.push(format!("Calendar: {calendar}"));
    }
    if v["isCancelled"] == true {
        lines.push("This meeting was cancelled.".into());
    }
    if v["organizer"].is_object() {
        lines.push(format!("Organizer: {}", person(&v["organizer"])));
    }
    if v["isOrganizer"] == false {
        lines.push(format!("Your response: {}", response_label(&val(v, "/responseStatus/response"))));
    }
    let attendees = v["attendees"].as_array().cloned().unwrap_or_default();
    if !attendees.is_empty() {
        lines.push(format!("Attendees ({}):", attendees.len()));
        for a in &attendees {
            let optional = if a["type"] == "optional" { ", optional" } else { "" };
            lines.push(format!("  {} · {}{optional}", person(a), response_label(&val(a, "/status/response"))));
        }
    }
    if v["isReminderOn"] == true {
        lines.push(format!("Reminder: {}", reminder_label(v["reminderMinutesBeforeStart"].as_i64().unwrap_or(0))));
    }
    lines.join("\n")
}
/// The reminder choices of the event form, in minutes before the start.
pub const REMINDERS: [(&str, i64); 8] = [
    ("None", -1),
    ("At start time", 0),
    ("5 minutes before", 5),
    ("15 minutes before", 15),
    ("30 minutes before", 30),
    ("1 hour before", 60),
    ("2 hours before", 120),
    ("1 day before", 1440),
];
pub fn reminder_label(minutes: i64) -> String {
    REMINDERS
        .iter()
        .find(|r| r.1 == minutes)
        .map(|r| r.0.to_owned())
        .unwrap_or_else(|| format!("{minutes} minutes before"))
}
/// The form's reminder choice for an event: its own setting when it has one.
pub fn reminder_choice(v: &Value) -> String {
    match (v["isReminderOn"].as_bool(), v["reminderMinutesBeforeStart"].as_i64()) {
        (Some(false), _) => "None".into(),
        (Some(true), Some(m)) => reminder_label(m),
        _ if v.is_null() => "15 minutes before".into(),
        _ => "None".into(),
    }
}
/// The attendees of an event as one editable line of addresses.
pub fn attendee_line(v: &Value) -> String {
    v["attendees"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|a| {
            let address = val(a, "/emailAddress/address");
            (!address.is_empty()).then(|| {
                let name = val(a, "/emailAddress/name");
                if name.is_empty() || name.eq_ignore_ascii_case(&address) || name.contains([',', ';', '<', '>', '"', '@']) {
                    address
                } else {
                    format!("{name} <{address}>")
                }
            })
        })
        .collect::<Vec<_>>()
        .join(", ")
}
/// The attendee list to send for an edited event: the typed addresses, in
/// the typed order. Someone already invited keeps their attendee type
/// (optional, resource) and response, matched by address ignoring case; a
/// newly typed address is a required attendee. `typed` is the list
/// `graph_recipients` builds; `existing` is the stored event.
pub fn merge_attendees(typed: &Value, existing: &Value) -> Value {
    let key = |a: &Value| val(a, "/emailAddress/address").trim().to_lowercase();
    let old = existing["attendees"].as_array().cloned().unwrap_or_default();
    let merged: Vec<Value> = typed
        .as_array()
        .into_iter()
        .flatten()
        .map(|p| {
            let mut a = p.clone();
            match old.iter().find(|o| !key(o).is_empty() && key(o) == key(p)) {
                Some(o) => {
                    a["type"] = if o["type"].is_string() { o["type"].clone() } else { "required".into() };
                    if o["status"].is_object() {
                        a["status"] = o["status"].clone();
                    }
                    // A name typed without one keeps the name Outlook had.
                    if val(&a, "/emailAddress/name").trim().is_empty() && !val(o, "/emailAddress/name").is_empty() {
                        a["emailAddress"]["name"] = o["emailAddress"]["name"].clone();
                    }
                }
                None => a["type"] = "required".into(),
            }
            a
        })
        .collect();
    Value::from(merged)
}
/// Names for a calendar picker that never repeat: a name shared by several
/// calendars gets " 2", " 3" and so on after its first use, skipping any
/// label another calendar already has.
pub fn labels(sources: &[Source]) -> Vec<String> {
    let mut used: std::collections::HashSet<String> = std::collections::HashSet::new();
    let names: std::collections::HashSet<String> = sources.iter().map(|c| c.name.to_lowercase()).collect();
    let mut out = vec![];
    for c in sources {
        let base = if c.name.trim().is_empty() { "Calendar".to_owned() } else { c.name.clone() };
        let mut label = base.clone();
        let mut n = 1;
        while used.contains(&label.to_lowercase()) || (n > 1 && names.contains(&label.to_lowercase())) {
            n += 1;
            label = format!("{base} {n}");
        }
        used.insert(label.to_lowercase());
        out.push(label);
    }
    out
}
/// The calendars a new event can go to, with the labels the sidebar shows:
/// labels are worked out over every calendar and then filtered, so a label
/// always names the same calendar in the sidebar and in the event form.
pub fn writable_labels(sources: &[Source]) -> Vec<(Source, String)> {
    sources.iter().cloned().zip(labels(sources)).filter(|(c, _)| c.can_edit).collect()
}
#[derive(Clone, Debug)]
pub struct Day {
    pub date: NaiveDate,
    /// Events overlapping this local day, ordered by start.
    pub events: Vec<Event>,
}
#[derive(Clone, Debug)]
pub struct Month {
    /// Any date in the displayed month.
    pub anchor: NaiveDate,
    /// Six full weeks starting on the Monday on or before the 1st.
    pub days: Vec<Day>,
    /// The account's calendars; empty when it keeps only local events.
    pub calendars: Vec<Source>,
}
impl Month {
    pub fn day(&self, date: NaiveDate) -> Option<&Day> {
        self.days.iter().find(|d| d.date == date)
    }
}
pub fn first_of_month(date: NaiveDate) -> NaiveDate {
    date.with_day(1).unwrap_or(date)
}
pub fn shift_month(date: NaiveDate, months: i32) -> NaiveDate {
    let index = date.year() * 12 + date.month0() as i32 + months;
    NaiveDate::from_ymd_opt(index.div_euclid(12), index.rem_euclid(12) as u32 + 1, 1)
        .unwrap_or(date)
}
pub fn grid_start(anchor: NaiveDate) -> NaiveDate {
    let first = first_of_month(anchor);
    first - Duration::days(first.weekday().num_days_from_monday() as i64)
}
/// Reads an event boundary as (wall-clock time in `tz`, absolute instant when
/// known). Stored times are UTC unless they carry their own offset; all-day
/// events and unknown zone names keep the date and time as written.
fn boundary<Tz: TimeZone>(
    tz: &Tz,
    v: &Value,
    key: &str,
) -> Option<(NaiveDateTime, Option<DateTime<Utc>>)> {
    let text = val(v, &format!("/{key}/dateTime"));
    if text.is_empty() {
        return None;
    }
    if let Ok(t) = DateTime::parse_from_rfc3339(&text) {
        return Some((t.with_timezone(tz).naive_local(), Some(t.with_timezone(&Utc))));
    }
    let naive = NaiveDateTime::parse_from_str(text.trim_end_matches('Z'), "%Y-%m-%dT%H:%M:%S%.f")
        .or_else(|_| NaiveDateTime::parse_from_str(&text, "%Y-%m-%dT%H:%M"))
        .ok()?;
    if v["isAllDay"] == true {
        return Some((naive, None));
    }
    let zone = val(v, &format!("/{key}/timeZone"));
    if zone.is_empty() || zone.eq_ignore_ascii_case("UTC") || text.ends_with('Z') {
        let utc = Utc.from_utc_datetime(&naive);
        Some((utc.with_timezone(tz).naive_local(), Some(utc)))
    } else {
        Some((naive, None))
    }
}
/// A wall-clock time in `tz` as an instant. In a DST gap it is the hour
/// after; in a repeated hour, the first of the two.
pub fn resolve<Tz: TimeZone>(tz: &Tz, t: NaiveDateTime) -> Option<DateTime<Utc>> {
    tz.from_local_datetime(&t)
        .earliest()
        .or_else(|| tz.from_local_datetime(&(t + Duration::hours(1))).earliest())
        .map(|t| t.with_timezone(&Utc))
}
/// An event's start and end as instants. Times Graph stores in UTC (or with
/// an offset) are used as they are, so a repeated hour at a DST change never
/// moves them; only all-day events and times in an unknown named zone are
/// read as wall-clock time in `tz`. The end is never before the start.
pub fn instants<Tz: TimeZone>(tz: &Tz, v: &Value) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let (start_local, start_at) = boundary(tz, v, "start")?;
    let start = match start_at {
        Some(t) => t,
        None => resolve(tz, start_local)?,
    };
    let end = match boundary(tz, v, "end") {
        Some((_, Some(t))) => t,
        Some((local, None)) => resolve(tz, local).unwrap_or(start),
        None => start,
    };
    Some((start, end.max(start)))
}
pub fn event_in<Tz: TimeZone>(tz: &Tz, v: Value) -> Option<Event> {
    let (start, start_at) = boundary(tz, &v, "start")?;
    // Compare absolute instants when both are known: across a DST fall-back the
    // wall-clock end can read earlier than the start for a valid event.
    let end = match (boundary(tz, &v, "end"), start_at) {
        (Some((end, Some(end_at))), Some(start_at)) if end_at > start_at => end.max(start),
        (Some((end, _)), _) if end > start => end,
        _ => start,
    };
    Some(Event {
        id: val(&v, "/id"),
        subject: val(&v, "/subject"),
        location: val(&v, "/location/displayName"),
        start,
        end,
        calendar: val(&v, "/calendarId"),
        categories: crate::categories::names_of(&v),
        raw: v,
    })
}
pub fn month(
    anchor: NaiveDate,
    query: &str,
    events: impl Iterator<Item = Result<Value>>,
) -> Result<Month> {
    month_in(&Local, anchor, query, events)
}
pub fn month_in<Tz: TimeZone>(
    tz: &Tz,
    anchor: NaiveDate,
    query: &str,
    events: impl Iterator<Item = Result<Value>>,
) -> Result<Month> {
    let first = grid_start(anchor);
    let mut days: Vec<Day> = (0..42)
        .map(|i| Day {
            date: first + Duration::days(i),
            events: vec![],
        })
        .collect();
    let range_start = first.and_time(NaiveTime::MIN);
    let range_end = range_start + Duration::days(42);
    let query = query.trim().to_lowercase();
    for v in events {
        let Some(e) = event_in(tz, v?) else { continue };
        if !query.is_empty()
            && !format!("{} {}", e.subject, e.location)
                .to_lowercase()
                .contains(&query)
        {
            continue;
        }
        if e.end < range_start || e.start >= range_end {
            continue;
        }
        for day in &mut days {
            let lo = day.date.and_time(NaiveTime::MIN);
            let hi = lo + Duration::days(1);
            // Half-open overlap; an instant event still belongs to its start day.
            let overlaps = if e.end == e.start {
                e.start >= lo && e.start < hi
            } else {
                e.start < hi && e.end > lo
            };
            if overlaps {
                day.events.push(e.clone());
            }
        }
    }
    for day in &mut days {
        day.events
            .sort_by(|a, b| a.start.cmp(&b.start).then(a.subject.cmp(&b.subject)));
    }
    Ok(Month { anchor, days, calendars: vec![] })
}
/// "09:00 – 10:30", or how a multi-day event looks on one of its days.
pub fn time_label(e: &Event, day: NaiveDate) -> String {
    let starts = e.start.date() == day;
    let ends = e.end.date() == day || (e.end.time() == NaiveTime::MIN && e.end.date() == day + Duration::days(1));
    match (starts, ends) {
        _ if e.start.time() == NaiveTime::MIN
            && e.end.time() == NaiveTime::MIN
            && e.end > e.start =>
        {
            "All day".into()
        }
        (true, true) if e.end == e.start => e.start.format("%H:%M").to_string(),
        (true, true) => format!("{} – {}", e.start.format("%H:%M"), e.end.format("%H:%M")),
        (true, false) => format!("{} – {}", e.start.format("%H:%M"), e.end.format("%a %H:%M")),
        (false, true) => format!("Until {}", e.end.format("%H:%M")),
        (false, false) => "All day (continues)".into(),
    }
}
/// Visible event rows in one day cell; the rest are counted as "+N more".
pub const LANES: usize = 3;
/// One piece of an event drawn across consecutive days of one grid week.
#[derive(Clone, Debug, PartialEq)]
pub struct Bar {
    pub id: String,
    pub text: String,
    /// Grid week (0–5), first column (0–6), columns covered and row in the cell.
    pub week: usize,
    pub col: usize,
    pub span: usize,
    pub lane: usize,
    /// False when the event carries on before or after this piece.
    pub starts: bool,
    pub ends: bool,
    /// The calendar holding the event, for its colour.
    pub calendar: String,
}
/// The last local day an event occupies; its end instant is exclusive.
fn last_day(e: &Event) -> NaiveDate {
    if e.end > e.start {
        (e.end - Duration::nanoseconds(1)).date()
    } else {
        e.start.date()
    }
}
/// Lays a month's events out as week bars: each event keeps one row for every
/// day it covers within a week, so a multi-day event reads as one continuous
/// bar. Returns the bars that fit in `LANES` rows and the hidden count per day.
pub fn layout(month: &Month) -> (Vec<Bar>, Vec<usize>) {
    let mut bars = vec![];
    let mut more = vec![0; month.days.len()];
    for (week, days) in month.days.chunks(7).enumerate() {
        let (Some(first), Some(last)) = (days.first(), days.last()) else { continue };
        let mut seen = std::collections::HashSet::new();
        let mut pieces = vec![];
        for day in days {
            for e in &day.events {
                // Ids can be empty for unsynced local drafts: fall back to identity.
                let key = (e.id.clone(), e.start, e.end, e.subject.clone());
                if !seen.insert(key) {
                    continue;
                }
                let lo = e.start.date().max(first.date);
                let hi = last_day(e).min(last.date);
                if hi < lo {
                    continue;
                }
                let col = (lo - first.date).num_days() as usize;
                let span = (hi - lo).num_days() as usize + 1;
                pieces.push((col, span, e, e.start.date() >= first.date, last_day(e) <= last.date));
            }
        }
        // Earlier first; carried-over events keep the top rows, then longer
        // bars, then by time.
        pieces.sort_by(|a, b| {
            a.0.cmp(&b.0)
                .then(a.3.cmp(&b.3))
                .then(b.1.cmp(&a.1))
                .then(a.2.start.cmp(&b.2.start))
        });
        let mut used: Vec<[bool; 7]> = vec![];
        for (col, span, e, starts, ends) in pieces {
            let lane = (0..)
                .find(|&l| used.get(l).is_none_or(|row: &[bool; 7]| row[col..col + span].iter().all(|u| !u)))
                .unwrap_or(0);
            if used.len() <= lane {
                used.resize(lane + 1, [false; 7]);
            }
            used[lane][col..col + span].iter_mut().for_each(|u| *u = true);
            if lane >= LANES {
                for c in col..col + span {
                    more[week * 7 + c] += 1;
                }
                continue;
            }
            let title = if e.subject.is_empty() { "(No title)" } else { &e.subject };
            let timed = starts && e.start != e.end && time_label(e, e.start.date()) != "All day";
            let text = if timed {
                format!("{} {title}", e.start.format("%H:%M"))
            } else if !starts {
                format!("… {title}")
            } else {
                title.to_string()
            };
            bars.push(Bar { id: e.id.clone(), text, week, col, span, lane, starts, ends, calendar: e.calendar.clone() });
        }
    }
    (bars, more)
}
