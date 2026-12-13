//! Calendar layouts, range queries, recurrence expansion and mini-month data.
//! Pure data: the reader thread builds `Month` / `CalendarRange` from stored
//! events and the UI thread only renders them.
use crate::{store::val, Result};
use chrono::{
    DateTime, Datelike, Duration, Local, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc, Weekday,
};
use serde_json::Value;
use std::collections::{BTreeSet, HashSet};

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
    let end = first + Duration::days(42);
    let r = range_in(tz, first, end, anchor, query, events)?;
    Ok(Month { anchor, days: r.days, calendars: r.calendars })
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
    pub categories: Vec<String>,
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
            bars.push(Bar {
                id: e.id.clone(),
                text,
                week,
                col,
                span,
                lane,
                starts,
                ends,
                calendar: e.calendar.clone(),
                categories: e.categories.clone(),
            });
        }
    }
    (bars, more)
}

/// Default number of days shown in the Agenda view before clicking "Load more".
pub const AGENDA_PAGE_DAYS: u32 = 30;
/// Maximum year allowed in the mini-month year picker.
pub const MIN_YEAR: i32 = 1900;
pub const MAX_YEAR: i32 = 2200;

/// Active calendar presentation mode, matching Outlook's calendar views.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum CalendarView {
    Day,
    WorkWeek,
    Week,
    #[default]
    Month,
    Agenda,
}

impl CalendarView {
    pub fn as_str(&self) -> &'static str {
        match self {
            Self::Day => "day",
            Self::WorkWeek => "work-week",
            Self::Week => "week",
            Self::Month => "month",
            Self::Agenda => "agenda",
        }
    }
    #[cfg_attr(not(test), allow(dead_code))]
    pub fn label(&self) -> &'static str {
        match self {
            Self::Day => "Day",
            Self::WorkWeek => "Work week",
            Self::Week => "Week",
            Self::Month => "Month",
            Self::Agenda => "Agenda",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s.trim().to_lowercase().as_str() {
            "day" => Self::Day,
            "work-week" | "work week" | "workweek" => Self::WorkWeek,
            "week" => Self::Week,
            "agenda" => Self::Agenda,
            _ => Self::Month,
        }
    }
    pub fn is_time_grid(&self) -> bool {
        matches!(self, Self::Day | Self::WorkWeek | Self::Week)
    }
    /// Half-open `[start, end)` date range loaded for this view.
    pub fn visible_range(&self, anchor: NaiveDate, agenda_days: u32) -> (NaiveDate, NaiveDate) {
        match self {
            Self::Day => (anchor, anchor + Duration::days(1)),
            Self::WorkWeek => {
                let mon = week_start(anchor);
                (mon, mon + Duration::days(5))
            }
            Self::Week => {
                let mon = week_start(anchor);
                (mon, mon + Duration::days(7))
            }
            Self::Month => {
                let first = grid_start(anchor);
                (first, first + Duration::days(42))
            }
            Self::Agenda => (anchor, anchor + Duration::days(agenda_days.max(1) as i64)),
        }
    }
    /// Half-open `[start, end)` range highlighted on the mini-month calendar.
    pub fn highlight_range(&self, anchor: NaiveDate, agenda_days: u32) -> (NaiveDate, NaiveDate) {
        match self {
            Self::Month => (first_of_month(anchor), shift_month(anchor, 1)),
            _ => self.visible_range(anchor, agenda_days),
        }
    }
    /// Shifts `anchor` by `delta` units of this view (negative = previous, positive = next).
    pub fn step(&self, anchor: NaiveDate, delta: i32, agenda_days: u32) -> NaiveDate {
        match self {
            Self::Day => anchor + Duration::days(delta as i64),
            Self::WorkWeek | Self::Week => anchor + Duration::days(delta as i64 * 7),
            Self::Month => shift_month(anchor, delta),
            Self::Agenda => anchor + Duration::days(delta as i64 * agenda_days.max(AGENDA_PAGE_DAYS) as i64),
        }
    }
    /// Human-readable toolbar title showing the visible date range.
    pub fn title(&self, anchor: NaiveDate, agenda_days: u32) -> String {
        match self {
            Self::Day => anchor.format("%-d %B %Y").to_string(),
            Self::WorkWeek => {
                let mon = week_start(anchor);
                format_range_title(mon, mon + Duration::days(4))
            }
            Self::Week => {
                let mon = week_start(anchor);
                format_range_title(mon, mon + Duration::days(6))
            }
            Self::Month => anchor.format("%B %Y").to_string(),
            Self::Agenda => {
                let end_inc = anchor + Duration::days(agenda_days.max(1) as i64 - 1);
                format_range_title(anchor, end_inc)
            }
        }
    }
}

/// Formats an inclusive date range such as `"7–13 December 2026"`,
/// `"30 November – 6 December 2026"`, or `"28 December 2026 – 3 January 2027"`.
pub fn format_range_title(start: NaiveDate, end_inclusive: NaiveDate) -> String {
    if start == end_inclusive {
        return start.format("%-d %B %Y").to_string();
    }
    if start.year() == end_inclusive.year() && start.month() == end_inclusive.month() {
        format!("{}–{} {}", start.day(), end_inclusive.day(), end_inclusive.format("%B %Y"))
    } else if start.year() == end_inclusive.year() {
        format!("{} – {}", start.format("%-d %B"), end_inclusive.format("%-d %B %Y"))
    } else {
        format!("{} – {}", start.format("%-d %B %Y"), end_inclusive.format("%-d %B %Y"))
    }
}

/// Monday of the ISO week containing `date`.
pub fn week_start(date: NaiveDate) -> NaiveDate {
    date - Duration::days(date.weekday().num_days_from_monday() as i64)
}

/// Number of days in `(year, month)` (1..=12).
pub fn days_in_month(year: i32, month: u32) -> u32 {
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    let first = NaiveDate::from_ymd_opt(year, month, 1);
    match (first, next) {
        (Some(a), Some(b)) => (b - a).num_days().max(28) as u32,
        _ => 30,
    }
}

/// Builds a valid date in `(year, month)` clamping `desired_day` to the month length.
pub fn date_in_month(year: i32, month: u32, desired_day: u32) -> NaiveDate {
    let year = year.clamp(MIN_YEAR, MAX_YEAR);
    let month = month.clamp(1, 12);
    let day = desired_day.clamp(1, days_in_month(year, month));
    NaiveDate::from_ymd_opt(year, month, day)
        .unwrap_or_else(|| NaiveDate::from_ymd_opt(year, month, 1).unwrap())
}

/// Whether `e` is an all-day event.
pub fn is_all_day(e: &Event) -> bool {
    e.raw["isAllDay"] == true
        || (e.start.time() == NaiveTime::MIN && e.end.time() == NaiveTime::MIN && e.end > e.start)
}

/// Whether `e` should be shown in the all-day strip of a time-grid view
/// (all-day events and events lasting 24 hours or longer).
pub fn is_all_day_strip(e: &Event) -> bool {
    is_all_day(e) || (e.end - e.start) >= Duration::hours(24)
}

/// Events loaded for an arbitrary half-open date range `[start, end)` plus
/// mini-month event-day indicators around `mini_anchor`.
#[derive(Clone, Debug)]
pub struct CalendarRange {
    pub start: NaiveDate,
    pub end: NaiveDate,
    pub days: Vec<Day>,
    pub calendars: Vec<Source>,
    pub mini_anchor: NaiveDate,
    pub mini_event_days: BTreeSet<NaiveDate>,
}

impl CalendarRange {
    pub fn day(&self, date: NaiveDate) -> Option<&Day> {
        self.days.iter().find(|d| d.date == date)
    }
    pub fn to_month(&self, anchor: NaiveDate) -> Month {
        Month {
            anchor,
            days: self.days.clone(),
            calendars: self.calendars.clone(),
        }
    }
    pub fn find_event(&self, id: &str) -> Option<(NaiveDate, &Event)> {
        for d in &self.days {
            if let Some(e) = d.events.iter().find(|e| e.id == id) {
                return Some((d.date, e));
            }
        }
        None
    }
}

fn parse_weekday(name: &str) -> Option<Weekday> {
    match name.trim().to_lowercase().as_str() {
        "monday" | "mon" => Some(Weekday::Mon),
        "tuesday" | "tue" => Some(Weekday::Tue),
        "wednesday" | "wed" => Some(Weekday::Wed),
        "thursday" | "thu" => Some(Weekday::Thu),
        "friday" | "fri" => Some(Weekday::Fri),
        "saturday" | "sat" => Some(Weekday::Sat),
        "sunday" | "sun" => Some(Weekday::Sun),
        _ => None,
    }
}

fn nth_weekday_of_month(year: i32, month: u32, weekday: Weekday, index: &str) -> Option<NaiveDate> {
    let last_day = days_in_month(year, month);
    let matching: Vec<NaiveDate> = (1..=last_day)
        .filter_map(|d| NaiveDate::from_ymd_opt(year, month, d))
        .filter(|d| d.weekday() == weekday)
        .collect();
    match index.trim().to_lowercase().as_str() {
        "first" => matching.first().copied(),
        "second" => matching.get(1).copied(),
        "third" => matching.get(2).copied(),
        "fourth" => matching.get(3).copied(),
        "last" => matching.last().copied(),
        _ => matching.first().copied(),
    }
}

fn make_occurrence(base: &Event, occ_date: NaiveDate, duration: Duration) -> Event {
    let start = occ_date.and_time(base.start.time());
    let end = start + duration;
    let id = if occ_date == base.start.date() {
        base.id.clone()
    } else {
        format!("{}@{}", base.id, occ_date.format("%Y-%m-%d"))
    };
    let mut raw = base.raw.clone();
    if occ_date != base.start.date() {
        raw["id"] = Value::String(id.clone());
        raw["type"] = Value::String("occurrence".into());
        if raw["seriesMasterId"].is_null() && !base.id.is_empty() {
            raw["seriesMasterId"] = Value::String(base.id.clone());
        }
    }
    Event {
        id,
        subject: base.subject.clone(),
        location: base.location.clone(),
        start,
        end,
        calendar: base.calendar.clone(),
        categories: base.categories.clone(),
        raw,
    }
}

/// Expands a recurring event (Microsoft Graph `recurrence` shape) over the
/// half-open local date range `[range_start, range_end)`.
/// Events without a `recurrence` object, or already-expanded occurrences, yield
/// themselves if they overlap `[range_start, range_end)`.
pub fn expand_recurrence(
    base: &Event,
    range_start: NaiveDate,
    range_end: NaiveDate,
) -> Vec<Event> {
    if range_end <= range_start {
        return vec![];
    }
    let rec = &base.raw["recurrence"];
    let kind = val(&base.raw, "/type");
    let is_master = rec.is_object() && !matches!(kind.as_str(), "occurrence" | "exception");
    let range_start_dt = range_start.and_time(NaiveTime::MIN);
    let range_end_dt = range_end.and_time(NaiveTime::MIN);
    let overlaps = |s: NaiveDateTime, e: NaiveDateTime| {
        if e == s {
            s >= range_start_dt && s < range_end_dt
        } else {
            s < range_end_dt && e > range_start_dt
        }
    };
    if !is_master {
        return if overlaps(base.start, base.end) {
            vec![base.clone()]
        } else {
            vec![]
        };
    }

    let pattern = &rec["pattern"];
    let range = &rec["range"];
    let pat_type = val(pattern, "/type");
    let interval = pattern["interval"].as_i64().unwrap_or(1).max(1);
    let series_start = NaiveDate::parse_from_str(&val(range, "/startDate"), "%Y-%m-%d")
        .unwrap_or_else(|_| base.start.date());
    let range_type = val(range, "/type");
    let end_date_limit = if range_type.eq_ignore_ascii_case("endDate") {
        NaiveDate::parse_from_str(&val(range, "/endDate"), "%Y-%m-%d").ok()
    } else {
        None
    };
    let count_limit = if range_type.eq_ignore_ascii_case("numbered") {
        range["numberOfOccurrences"].as_u64().map(|n| n.max(1) as usize)
    } else {
        None
    };

    let duration = (base.end - base.start).max(Duration::zero());
    let dur_days = (duration.num_days().max(0)) + 1;
    let scan_lo = range_start - Duration::days(dur_days);
    let scan_hi = end_date_limit.map_or(range_end - Duration::days(1), |ed| ed.min(range_end - Duration::days(1)));
    if scan_hi < series_start {
        return vec![];
    }

    let mut out = vec![];
    let mut emit = |occ_date: NaiveDate, count: &mut usize| -> bool {
        if occ_date < series_start {
            return true;
        }
        if let Some(ed) = end_date_limit {
            if occ_date > ed {
                return false;
            }
        }
        if occ_date >= range_end {
            return false;
        }
        *count += 1;
        let occ = make_occurrence(base, occ_date, duration);
        if overlaps(occ.start, occ.end) {
            out.push(occ);
        }
        if let Some(limit) = count_limit {
            if *count >= limit {
                return false;
            }
        }
        true
    };

    let mut count = 0usize;
    let max_steps = 40_000usize;
    match pat_type.as_str() {
        "daily" => {
            let mut d = if count_limit.is_none() && scan_lo > series_start {
                let diff = (scan_lo - series_start).num_days();
                let skips = diff / interval;
                series_start + Duration::days(skips * interval)
            } else {
                series_start
            };
            for _ in 0..max_steps {
                if !emit(d, &mut count) {
                    break;
                }
                d += Duration::days(interval);
            }
        }
        "weekly" => {
            let mut weekdays: Vec<Weekday> = pattern["daysOfWeek"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|w| w.as_str().and_then(parse_weekday))
                .collect();
            if weekdays.is_empty() {
                weekdays.push(base.start.date().weekday());
            }
            weekdays.sort_by_key(|w| w.num_days_from_monday());
            weekdays.dedup();
            let base_week = week_start(series_start);
            let mut wk = if count_limit.is_none() && scan_lo > base_week {
                let weeks_diff = (week_start(scan_lo) - base_week).num_days() / 7;
                let skips = (weeks_diff / interval).max(0);
                base_week + Duration::days(skips * interval * 7)
            } else {
                base_week
            };
            'weeks: for _ in 0..max_steps {
                if wk >= range_end {
                    break;
                }
                for &wd in &weekdays {
                    let d = wk + Duration::days(wd.num_days_from_monday() as i64);
                    if !emit(d, &mut count) {
                        break 'weeks;
                    }
                }
                wk += Duration::days(interval * 7);
            }
        }
        "absoluteMonthly" | "relativeMonthly" => {
            let start_idx = series_start.year() * 12 + series_start.month0() as i32;
            let mut idx = if count_limit.is_none() && scan_lo > series_start {
                let target_idx = scan_lo.year() * 12 + scan_lo.month0() as i32;
                let skips = ((target_idx - start_idx) / interval as i32).max(0);
                start_idx + skips * interval as i32
            } else {
                start_idx
            };
            let dom = pattern["dayOfMonth"].as_u64().map(|n| n as u32).unwrap_or_else(|| series_start.day());
            let rel_wd = pattern["daysOfWeek"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .and_then(parse_weekday)
                .unwrap_or_else(|| series_start.weekday());
            let rel_index = val(pattern, "/index");
            for _ in 0..max_steps {
                let y = idx.div_euclid(12);
                let m = idx.rem_euclid(12) as u32 + 1;
                if y > MAX_YEAR + 5 {
                    break;
                }
                let occ_date = if pat_type == "relativeMonthly" {
                    nth_weekday_of_month(y, m, rel_wd, &rel_index)
                } else {
                    Some(date_in_month(y, m, dom))
                };
                if let Some(d) = occ_date {
                    if !emit(d, &mut count) {
                        break;
                    }
                }
                idx += interval as i32;
            }
        }
        "absoluteYearly" | "relativeYearly" => {
            let mut y = if count_limit.is_none() && scan_lo.year() > series_start.year() {
                let skips = ((scan_lo.year() - series_start.year()) / interval as i32).max(0);
                series_start.year() + skips * interval as i32
            } else {
                series_start.year()
            };
            let month = pattern["month"].as_u64().map(|n| n as u32).unwrap_or_else(|| series_start.month()).clamp(1, 12);
            let dom = pattern["dayOfMonth"].as_u64().map(|n| n as u32).unwrap_or_else(|| series_start.day());
            let rel_wd = pattern["daysOfWeek"]
                .as_array()
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .and_then(parse_weekday)
                .unwrap_or_else(|| series_start.weekday());
            let rel_index = val(pattern, "/index");
            for _ in 0..max_steps {
                if y > MAX_YEAR + 5 {
                    break;
                }
                let occ_date = if pat_type == "relativeYearly" {
                    nth_weekday_of_month(y, month, rel_wd, &rel_index)
                } else {
                    Some(date_in_month(y, month, dom))
                };
                if let Some(d) = occ_date {
                    if !emit(d, &mut count) {
                        break;
                    }
                }
                y += interval as i32;
            }
        }
        _ => {
            if overlaps(base.start, base.end) {
                out.push(base.clone());
            }
        }
    }
    out
}

/// Reads events overlapping `[start, end)` in the local time zone and computes
/// mini-month event-day dots around `mini_anchor`.
pub fn range(
    start: NaiveDate,
    end: NaiveDate,
    mini_anchor: NaiveDate,
    query: &str,
    events: impl Iterator<Item = Result<Value>>,
) -> Result<CalendarRange> {
    range_in(&Local, start, end, mini_anchor, query, events)
}

/// Time-zone-parameterized range query: returns every event overlapping
/// `[start, end)` grouped into sorted per-day buckets, expanding recurring
/// series masters over both `[start, end)` and the 42-day mini-month around
/// `mini_anchor`.
pub fn range_in<Tz: TimeZone>(
    tz: &Tz,
    start: NaiveDate,
    end: NaiveDate,
    mini_anchor: NaiveDate,
    query: &str,
    events: impl Iterator<Item = Result<Value>>,
) -> Result<CalendarRange> {
    let day_count = (end - start).num_days().max(0) as usize;
    let mut days: Vec<Day> = (0..day_count)
        .map(|i| Day {
            date: start + Duration::days(i as i64),
            events: vec![],
        })
        .collect();
    let mini_start = grid_start(mini_anchor);
    let mini_end = mini_start + Duration::days(42);
    let mut mini_event_days = BTreeSet::new();

    let query = query.trim().to_lowercase();
    let mut parsed = vec![];
    let mut explicit_occurrences: HashSet<(String, NaiveDate)> = HashSet::new();
    for v in events {
        let Some(e) = event_in(tz, v?) else { continue };
        if !query.is_empty()
            && !format!("{} {}", e.subject, e.location)
                .to_lowercase()
                .contains(&query)
        {
            continue;
        }
        let kind = val(&e.raw, "/type");
        let master = val(&e.raw, "/seriesMasterId");
        if !master.is_empty() && matches!(kind.as_str(), "occurrence" | "exception") {
            explicit_occurrences.insert((master, e.start.date()));
        }
        parsed.push(e);
    }

    let place_in_days = |e: &Event, days: &mut [Day]| {
        if days.is_empty() {
            return;
        }
        let range_start = days[0].date.and_time(NaiveTime::MIN);
        let range_end = (days[days.len() - 1].date + Duration::days(1)).and_time(NaiveTime::MIN);
        if e.end < range_start || e.start >= range_end {
            return;
        }
        let lo_day = e.start.date().max(days[0].date);
        let hi_day = last_day(e).min(days[days.len() - 1].date);
        if hi_day < lo_day {
            return;
        }
        let first_idx = (lo_day - days[0].date).num_days() as usize;
        let last_idx = (hi_day - days[0].date).num_days() as usize;
        for day in &mut days[first_idx..=last_idx] {
            let lo = day.date.and_time(NaiveTime::MIN);
            let hi = lo + Duration::days(1);
            let overlaps = if e.end == e.start {
                e.start >= lo && e.start < hi
            } else {
                e.start < hi && e.end > lo
            };
            if overlaps {
                day.events.push(e.clone());
            }
        }
    };

    let mark_mini = |e: &Event, mini_event_days: &mut BTreeSet<NaiveDate>| {
        let lo_dt = mini_start.and_time(NaiveTime::MIN);
        let hi_dt = mini_end.and_time(NaiveTime::MIN);
        let overlaps = if e.end == e.start {
            e.start >= lo_dt && e.start < hi_dt
        } else {
            e.start < hi_dt && e.end > lo_dt
        };
        if !overlaps {
            return;
        }
        let lo_day = e.start.date().max(mini_start);
        let hi_day = last_day(e).min(mini_end - Duration::days(1));
        let mut d = lo_day;
        while d <= hi_day {
            mini_event_days.insert(d);
            d += Duration::days(1);
        }
    };

    for e in &parsed {
        let is_master = e.raw["recurrence"].is_object()
            && !matches!(val(&e.raw, "/type").as_str(), "occurrence" | "exception");
        if is_master {
            for occ in expand_recurrence(e, start, end) {
                if explicit_occurrences.contains(&(e.id.clone(), occ.start.date())) {
                    continue;
                }
                place_in_days(&occ, &mut days);
            }
            for occ in expand_recurrence(e, mini_start, mini_end) {
                if explicit_occurrences.contains(&(e.id.clone(), occ.start.date())) {
                    continue;
                }
                mark_mini(&occ, &mut mini_event_days);
            }
        } else {
            place_in_days(e, &mut days);
            mark_mini(e, &mut mini_event_days);
        }
    }

    for day in &mut days {
        day.events
            .sort_by(|a, b| a.start.cmp(&b.start).then(a.subject.cmp(&b.subject)).then(a.id.cmp(&b.id)));
    }
    Ok(CalendarRange {
        start,
        end,
        days,
        calendars: vec![],
        mini_anchor,
        mini_event_days,
    })
}

/// One bar in the all-day / multi-day strip above Day, Work week and Week grids.
#[derive(Clone, Debug, PartialEq)]
pub struct AllDayBar {
    pub id: String,
    pub date: NaiveDate,
    pub text: String,
    pub col: usize,
    pub span: usize,
    pub lane: usize,
    pub starts: bool,
    pub ends: bool,
    pub calendar: String,
    pub categories: Vec<String>,
}

/// One timed event block positioned inside a day column of Day/Work week/Week.
#[derive(Clone, Debug, PartialEq)]
pub struct TimeBlock {
    pub id: String,
    pub date: NaiveDate,
    pub day_col: usize,
    pub start_min: i32,
    pub end_min: i32,
    pub col: usize,
    pub cols: usize,
    pub span: usize,
    pub title: String,
    pub time: String,
    pub location: String,
    pub calendar: String,
    pub categories: Vec<String>,
}

#[derive(Clone, Debug, Default)]
pub struct TimeGridLayout {
    pub all_day: Vec<AllDayBar>,
    pub all_day_lanes: usize,
    pub blocks: Vec<TimeBlock>,
}

/// Lays out all-day strip bars and overlapping timed event blocks for 1, 5, or 7 day columns.
pub fn time_grid_layout(days: &[Day]) -> TimeGridLayout {
    let (Some(first), Some(last)) = (days.first(), days.last()) else {
        return TimeGridLayout::default();
    };
    let n_cols = days.len();
    // 1. All-day and >=24h multi-day events go in the top strip.
    let mut seen_allday = HashSet::new();
    let mut all_day_pieces = vec![];
    for day in days {
        for e in &day.events {
            if !is_all_day_strip(e) {
                continue;
            }
            let key = (e.id.clone(), e.start, e.end, e.subject.clone());
            if !seen_allday.insert(key) {
                continue;
            }
            let lo = e.start.date().max(first.date);
            let hi = last_day(e).min(last.date);
            if hi < lo {
                continue;
            }
            let col = (lo - first.date).num_days() as usize;
            let span = (hi - lo).num_days() as usize + 1;
            all_day_pieces.push((col, span, lo, e, e.start.date() >= first.date, last_day(e) <= last.date));
        }
    }
    all_day_pieces.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then(a.4.cmp(&b.4))
            .then(b.1.cmp(&a.1))
            .then(a.3.start.cmp(&b.3.start))
    });
    let mut used: Vec<Vec<bool>> = vec![];
    let mut all_day = vec![];
    for (col, span, lo, e, starts, ends) in all_day_pieces {
        let lane = (0..)
            .find(|&l| used.get(l).is_none_or(|row| row[col..col + span].iter().all(|u| !u)))
            .unwrap_or(0);
        if used.len() <= lane {
            used.resize_with(lane + 1, || vec![false; n_cols]);
        }
        used[lane][col..col + span].iter_mut().for_each(|u| *u = true);
        let title = if e.subject.is_empty() { "(No title)" } else { &e.subject };
        let text = if !starts { format!("… {title}") } else { title.to_string() };
        all_day.push(AllDayBar {
            id: e.id.clone(),
            date: lo,
            text,
            col,
            span,
            lane,
            starts,
            ends,
            calendar: e.calendar.clone(),
            categories: e.categories.clone(),
        });
    }
    let all_day_lanes = used.len();

    // 2. Timed events (<24h and not all-day) laid out per column with overlap packing.
    let mut blocks = vec![];
    for (day_col, day) in days.iter().enumerate() {
        let day_lo = day.date.and_time(NaiveTime::MIN);
        let day_hi = day_lo + Duration::days(1);
        let mut items: Vec<(&Event, i32, i32, i32)> = vec![];
        for e in &day.events {
            if is_all_day_strip(e) {
                continue;
            }
            let s = e.start.max(day_lo);
            let en = e.end.min(day_hi);
            let start_min = (s - day_lo).num_minutes().clamp(0, 1439) as i32;
            let raw_end = (en - day_lo).num_minutes().clamp(0, 1440) as i32;
            let overlap_end = if raw_end > start_min { raw_end } else { (start_min + 1).min(1440) };
            let end_min = raw_end.max((start_min + 15).min(1440));
            items.push((e, start_min, end_min, overlap_end));
        }
        // Sort by start ascending, longer events first, then subject & id for stability.
        items.sort_by(|a, b| {
            a.1.cmp(&b.1)
                .then(b.3.cmp(&a.3))
                .then(a.0.subject.cmp(&b.0.subject))
                .then(a.0.id.cmp(&b.0.id))
        });

        // Partition into connected overlap clusters.
        let mut idx = 0;
        while idx < items.len() {
            let mut cluster_end = items[idx].3;
            let mut end_idx = idx + 1;
            while end_idx < items.len() && items[end_idx].1 < cluster_end {
                cluster_end = cluster_end.max(items[end_idx].3);
                end_idx += 1;
            }
            let cluster = &items[idx..end_idx];
            // Greedy column assignment within the cluster.
            let mut col_ends: Vec<i32> = vec![];
            let mut assigned: Vec<usize> = Vec::with_capacity(cluster.len());
            for &(_, start_min, _, overlap_end) in cluster {
                let col = match col_ends.iter().position(|&ce| ce <= start_min) {
                    Some(c) => {
                        col_ends[c] = overlap_end;
                        c
                    }
                    None => {
                        col_ends.push(overlap_end);
                        col_ends.len() - 1
                    }
                };
                assigned.push(col);
            }
            let cols = col_ends.len().max(1);
            // Expand each block rightward into adjacent free columns.
            for (i, &(e, start_min, end_min, overlap_end)) in cluster.iter().enumerate() {
                let col = assigned[i];
                let mut span = 1;
                while col + span < cols {
                    let next_col = col + span;
                    let blocked = cluster.iter().enumerate().any(|(j, &(_, s2, _, oe2))| {
                        assigned[j] == next_col && s2 < overlap_end && oe2 > start_min
                    });
                    if blocked {
                        break;
                    }
                    span += 1;
                }
                let title = if e.subject.is_empty() {
                    "(No title)".to_owned()
                } else {
                    e.subject.clone()
                };
                blocks.push(TimeBlock {
                    id: e.id.clone(),
                    date: day.date,
                    day_col,
                    start_min,
                    end_min,
                    col,
                    cols,
                    span,
                    title,
                    time: time_label(e, day.date),
                    location: e.location.clone(),
                    calendar: e.calendar.clone(),
                    categories: e.categories.clone(),
                });
            }
            idx = end_idx;
        }
    }

    TimeGridLayout {
        all_day,
        all_day_lanes,
        blocks,
    }
}

/// One non-empty day group in the Agenda view.
#[derive(Clone, Debug)]
pub struct AgendaGroup {
    pub date: NaiveDate,
    pub header: String,
    pub is_today: bool,
    pub events: Vec<Event>,
}

/// Groups events by day in chronological order, omitting empty days.
pub fn agenda_groups(range: &CalendarRange, today: NaiveDate) -> Vec<AgendaGroup> {
    range
        .days
        .iter()
        .filter(|d| !d.events.is_empty())
        .map(|d| AgendaGroup {
            date: d.date,
            header: d.date.format("%A, %-d %B %Y").to_string(),
            is_today: d.date == today,
            events: d.events.clone(),
        })
        .collect()
}

/// One cell of the 42-day mini-month calendar.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MiniDayData {
    pub date: NaiveDate,
    pub in_month: bool,
    pub today: bool,
    pub selected: bool,
    pub in_range: bool,
    pub has_events: bool,
}

/// Builds the 42 day cells for the mini-month calendar.
pub fn mini_month_days(
    mini_anchor: NaiveDate,
    selected: NaiveDate,
    today: NaiveDate,
    highlight_start: NaiveDate,
    highlight_end: NaiveDate,
    event_days: &BTreeSet<NaiveDate>,
) -> Vec<MiniDayData> {
    let first = grid_start(mini_anchor);
    (0..42)
        .map(|i| {
            let date = first + Duration::days(i);
            MiniDayData {
                date,
                in_month: date.month() == mini_anchor.month() && date.year() == mini_anchor.year(),
                today: date == today,
                selected: date == selected,
                in_range: date >= highlight_start && date < highlight_end,
                has_events: event_days.contains(&date),
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;
    use serde_json::json;

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    #[test]
    fn view_ranges_steps_and_titles_match_outlook_conventions() {
        let sun = d(2026, 12, 13);
        assert_eq!(CalendarView::Day.title(sun, 30), "13 December 2026");
        assert_eq!(CalendarView::Week.title(sun, 30), "7–13 December 2026");
        assert_eq!(CalendarView::WorkWeek.title(sun, 30), "7–11 December 2026");
        assert_eq!(CalendarView::Month.title(sun, 30), "December 2026");
        assert_eq!(CalendarView::Agenda.title(sun, 30), "13 December 2026 – 11 January 2027");

        // Cross-month and cross-year week titles
        assert_eq!(CalendarView::Week.title(d(2026, 12, 2), 30), "30 November – 6 December 2026");
        assert_eq!(CalendarView::Week.title(d(2026, 12, 30), 30), "28 December 2026 – 3 January 2027");
        assert_eq!(CalendarView::WorkWeek.title(d(2026, 12, 30), 30), "28 December 2026 – 1 January 2027");

        // Visible ranges
        assert_eq!(CalendarView::Day.visible_range(sun, 30), (d(2026, 12, 13), d(2026, 12, 14)));
        assert_eq!(CalendarView::WorkWeek.visible_range(sun, 30), (d(2026, 12, 7), d(2026, 12, 12)));
        assert_eq!(CalendarView::Week.visible_range(sun, 30), (d(2026, 12, 7), d(2026, 12, 14)));
        assert_eq!(CalendarView::Agenda.visible_range(sun, 30), (d(2026, 12, 13), d(2027, 1, 12)));

        // Stepping
        assert_eq!(CalendarView::Day.step(sun, 1, 30), d(2026, 12, 14));
        assert_eq!(CalendarView::Day.step(sun, -1, 30), d(2026, 12, 12));
        assert_eq!(CalendarView::WorkWeek.step(sun, 1, 30), d(2026, 12, 20));
        assert_eq!(CalendarView::Week.step(sun, -1, 30), d(2026, 12, 6));
        assert_eq!(CalendarView::Month.step(sun, 1, 30), d(2027, 1, 1));
        assert_eq!(CalendarView::Agenda.step(sun, 1, 30), d(2027, 1, 12));

        // Parse & round-trip
        for v in [CalendarView::Day, CalendarView::WorkWeek, CalendarView::Week, CalendarView::Month, CalendarView::Agenda] {
            assert_eq!(CalendarView::parse(v.as_str()), v);
            assert_eq!(CalendarView::parse(v.label()), v);
        }
        assert_eq!(CalendarView::parse("unknown"), CalendarView::Month);
    }

    #[test]
    fn range_query_handles_all_day_multi_day_and_recurring_across_month_and_year_boundaries() {
        let tz = FixedOffset::east_opt(0).unwrap();
        let events = vec![
            // All-day event spanning Dec 31 – Jan 2 (exclusive end Jan 3)
            json!({
                "id": "ny",
                "subject": "New Year Break",
                "isAllDay": true,
                "start": {"dateTime": "2026-12-31T00:00:00", "timeZone": "UTC"},
                "end": {"dateTime": "2027-01-03T00:00:00", "timeZone": "UTC"}
            }),
            // Timed multi-day event crossing midnight Dec 31 -> Jan 1
            json!({
                "id": "party",
                "subject": "Countdown",
                "start": {"dateTime": "2026-12-31T22:00:00Z"},
                "end": {"dateTime": "2027-01-01T02:00:00Z"}
            }),
            // Weekly recurring Mon/Wed/Fri crossing from Dec 2026 into Jan 2027
            json!({
                "id": "standup",
                "subject": "Standup",
                "start": {"dateTime": "2026-12-28T09:00:00Z"},
                "end": {"dateTime": "2026-12-28T09:30:00Z"},
                "recurrence": {
                    "pattern": {"type": "weekly", "interval": 1, "daysOfWeek": ["monday", "wednesday", "friday"]},
                    "range": {"type": "endDate", "startDate": "2026-12-28", "endDate": "2027-01-08"}
                }
            }),
            // Monthly recurring on the 31st (clamps to 28 Feb in 2027)
            json!({
                "id": "close",
                "subject": "Month close",
                "start": {"dateTime": "2026-12-31T15:00:00Z"},
                "end": {"dateTime": "2026-12-31T16:00:00Z"},
                "recurrence": {
                    "pattern": {"type": "absoluteMonthly", "interval": 1, "dayOfMonth": 31},
                    "range": {"type": "numbered", "startDate": "2026-12-31", "numberOfOccurrences": 3}
                }
            }),
            // Yearly recurring event jumping across years
            json!({
                "id": "anniv",
                "subject": "Anniversary",
                "isAllDay": true,
                "start": {"dateTime": "2024-07-04T00:00:00", "timeZone": "UTC"},
                "end": {"dateTime": "2024-07-05T00:00:00", "timeZone": "UTC"},
                "recurrence": {
                    "pattern": {"type": "absoluteYearly", "interval": 1, "month": 7, "dayOfMonth": 4},
                    "range": {"type": "noEnd", "startDate": "2024-07-04"}
                }
            }),
        ];

        // Week crossing Dec 2026 -> Jan 2027 (Mon Dec 28 .. Sun Jan 3)
        let r = range_in(&tz, d(2026, 12, 28), d(2027, 1, 4), d(2027, 1, 1), "", events.clone().into_iter().map(Ok)).unwrap();
        assert_eq!(r.days.len(), 7);
        let subjects_on = |date: NaiveDate| -> Vec<String> {
            r.day(date).unwrap().events.iter().map(|e| e.subject.clone()).collect()
        };
        assert!(subjects_on(d(2026, 12, 28)).contains(&"Standup".into()));
        assert!(subjects_on(d(2026, 12, 30)).contains(&"Standup".into()));
        assert!(subjects_on(d(2027, 1, 1)).contains(&"Standup".into()), "Fri Jan 1 recurring instance");
        assert!(subjects_on(d(2026, 12, 31)).contains(&"New Year Break".into()));
        assert!(subjects_on(d(2027, 1, 1)).contains(&"New Year Break".into()));
        assert!(subjects_on(d(2027, 1, 2)).contains(&"New Year Break".into()));
        assert!(!subjects_on(d(2027, 1, 3)).contains(&"New Year Break".into()), "exclusive end Jan 3");
        assert!(subjects_on(d(2026, 12, 31)).contains(&"Countdown".into()));
        assert!(subjects_on(d(2027, 1, 1)).contains(&"Countdown".into()));
        assert!(subjects_on(d(2026, 12, 31)).contains(&"Month close".into()));

        // Mini-month dots for Jan 2027 include Jan 1, Jan 2, Jan 4 (Mon standup), Jan 6 (Wed), Jan 8 (Fri), Jan 31 (Month close)
        assert!(r.mini_event_days.contains(&d(2027, 1, 1)));
        assert!(r.mini_event_days.contains(&d(2027, 1, 8)));
        assert!(r.mini_event_days.contains(&d(2027, 1, 31)));

        // Far-future year jump (2035): yearly anniversary expands cleanly without scanning every day
        let r2035 = range_in(&tz, d(2035, 7, 1), d(2035, 7, 8), d(2035, 7, 1), "", events.clone().into_iter().map(Ok)).unwrap();
        assert_eq!(r2035.day(d(2035, 7, 4)).unwrap().events.len(), 1);
        assert_eq!(r2035.day(d(2035, 7, 4)).unwrap().events[0].subject, "Anniversary");

        // Feb 2027 has 3rd numbered occurrence of Month close clamped to Feb 28; Mar 2027 has none (count=3 exhausted)
        let r_feb = range_in(&tz, d(2027, 2, 27), d(2027, 3, 2), d(2027, 2, 1), "", events.clone().into_iter().map(Ok)).unwrap();
        assert!(r_feb.day(d(2027, 2, 28)).unwrap().events.iter().any(|e| e.subject == "Month close"));
        let r_mar = range_in(&tz, d(2027, 3, 30), d(2027, 4, 2), d(2027, 3, 1), "", events.into_iter().map(Ok)).unwrap();
        assert!(r_mar.day(d(2027, 3, 31)).unwrap().events.is_empty());
    }

    #[test]
    fn overlap_layout_assigns_columns_and_expands_free_spans() {
        let tz = FixedOffset::east_opt(0).unwrap();
        let ev = |id: &str, s: &str, e: &str| {
            json!({
                "id": id,
                "subject": id,
                "start": {"dateTime": format!("2026-12-14T{s}:00Z")},
                "end": {"dateTime": format!("2026-12-14T{e}:00Z")}
            })
        };
        let events = vec![
            // Cluster 1: A(09:00-11:00) overlaps B(09:30-10:00) and C(10:15-10:45) and D(09:45-10:30)
            // A->col 0, B->col 1, D->col 2, C->col 1 (since B ended at 10:00 <= 10:15!)
            ev("A", "09:00", "11:00"),
            ev("B", "09:30", "10:00"),
            ev("D", "09:45", "10:30"),
            ev("C", "10:15", "10:45"),
            // Cluster 2: back-to-back afternoon meetings (no overlap!)
            ev("E", "13:00", "14:00"),
            ev("F", "14:00", "15:00"),
            // All-day event goes to strip, not timed blocks
            json!({
                "id": "AD",
                "subject": "Offsite",
                "isAllDay": true,
                "start": {"dateTime": "2026-12-14T00:00:00", "timeZone": "UTC"},
                "end": {"dateTime": "2026-12-15T00:00:00", "timeZone": "UTC"}
            }),
        ];
        let r = range_in(&tz, d(2026, 12, 14), d(2026, 12, 15), d(2026, 12, 14), "", events.into_iter().map(Ok)).unwrap();
        let grid = time_grid_layout(&r.days);
        assert_eq!(grid.all_day.len(), 1);
        assert_eq!(grid.all_day[0].id, "AD");
        assert_eq!(grid.all_day_lanes, 1);

        let by_id = |id: &str| grid.blocks.iter().find(|b| b.id == id).unwrap().clone();
        let (a, b, d_blk, c, e, f) = (by_id("A"), by_id("B"), by_id("D"), by_id("C"), by_id("E"), by_id("F"));
        assert_eq!((a.col, a.cols), (0, 3));
        assert_eq!((b.col, b.cols), (1, 3));
        assert_eq!((d_blk.col, d_blk.cols), (2, 3));
        assert_eq!((c.col, c.cols), (1, 3));
        // Back-to-back events each occupy full width (cols == 1)
        assert_eq!((e.col, e.cols, e.span), (0, 1, 1));
        assert_eq!((f.col, f.cols, f.span), (0, 1, 1));
    }

    #[test]
    fn agenda_groups_omit_empty_days_and_order_chronologically() {
        let tz = FixedOffset::east_opt(0).unwrap();
        let events = vec![
            json!({"id":"e2","subject":"Later","start":{"dateTime":"2026-12-20T14:00:00Z"},"end":{"dateTime":"2026-12-20T15:00:00Z"}}),
            json!({"id":"e1","subject":"First","start":{"dateTime":"2026-12-13T09:00:00Z"},"end":{"dateTime":"2026-12-13T10:00:00Z"}}),
            json!({"id":"e3","subject":"Page2","start":{"dateTime":"2027-01-20T09:00:00Z"},"end":{"dateTime":"2027-01-20T10:00:00Z"}}),
        ];
        // First 30-day page from Dec 13 -> Jan 12
        let r1 = range_in(&tz, d(2026, 12, 13), d(2027, 1, 12), d(2026, 12, 13), "", events.clone().into_iter().map(Ok)).unwrap();
        let g1 = agenda_groups(&r1, d(2026, 12, 13));
        assert_eq!(g1.len(), 2, "empty days omitted");
        assert_eq!(g1[0].date, d(2026, 12, 13));
        assert!(g1[0].is_today);
        assert_eq!(g1[1].date, d(2026, 12, 20));
        assert!(!g1[1].is_today);

        // After "Load more" (+30 days -> 60 days), Page2 appears
        let r2 = range_in(&tz, d(2026, 12, 13), d(2027, 2, 11), d(2026, 12, 13), "", events.into_iter().map(Ok)).unwrap();
        let g2 = agenda_groups(&r2, d(2026, 12, 13));
        assert_eq!(g2.len(), 3);
        assert_eq!(g2[2].date, d(2027, 1, 20));
        assert_eq!(g2[2].events[0].subject, "Page2");
    }

    #[test]
    fn mini_month_highlights_visible_range_today_and_event_dots() {
        let mut dots = BTreeSet::new();
        dots.insert(d(2026, 12, 9));
        dots.insert(d(2026, 12, 13));
        let (hi_s, hi_e) = CalendarView::WorkWeek.highlight_range(d(2026, 12, 9), 30);
        let cells = mini_month_days(d(2026, 12, 1), d(2026, 12, 9), d(2026, 12, 13), hi_s, hi_e, &dots);
        assert_eq!(cells.len(), 42);
        let cell = |date| cells.iter().find(|c| c.date == date).unwrap();
        assert!(cell(d(2026, 12, 7)).in_range);
        assert!(cell(d(2026, 12, 11)).in_range);
        assert!(!cell(d(2026, 12, 12)).in_range, "Saturday outside Mon-Fri work week");
        assert!(cell(d(2026, 12, 9)).selected && cell(d(2026, 12, 9)).has_events);
        assert!(cell(d(2026, 12, 13)).today && cell(d(2026, 12, 13)).has_events);
        assert!(!cell(d(2026, 12, 10)).has_events);

        // Date clamping across leap and non-leap years
        assert_eq!(date_in_month(2027, 2, 31), d(2027, 2, 28));
        assert_eq!(date_in_month(2028, 2, 31), d(2028, 2, 29));
    }
}
