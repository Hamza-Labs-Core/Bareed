//! Calendar layouts, range queries, recurrence expansion and mini-month data.
//! Pure data: the reader thread builds `Month` / `CalendarRange` from stored
//! events and the UI thread only renders them.
use crate::{store::val, Result};
use chrono::{
    DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, NaiveTime, TimeZone, Utc, Weekday,
};
use serde_json::{json, Value};
use std::collections::{BTreeSet, HashMap, HashSet};

/// Profile key for calendar, task and contact records kept on this computer
/// when no mailbox is connected. Never stored as an account.
pub const LOCAL: &str = "local";
pub(crate) mod availability;
pub mod editor;
pub mod extras;
pub mod grid;
pub(crate) mod horizon;
pub mod ics;
pub mod meeting_link;
pub mod recurrence;
#[cfg(test)]
mod series_tests;
pub mod shared;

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
pub fn revision(v: &Value) -> Value {
    if let Some(tag) = v["@odata.etag"].as_str().filter(|s| !s.is_empty()) {
        return Value::String(tag.to_owned());
    }
    v["changeKey"].as_str().filter(|s| !s.is_empty()).map(|key| Value::String(format!("W/\"{key}\""))).unwrap_or_default()
}

pub fn supports_teams(v: &Value) -> bool {
    v["canEdit"] == true
        && v["allowedOnlineMeetingProviders"]
            .as_array()
            .is_some_and(|providers| providers.iter().any(|p| p == "teamsForBusiness"))
}

pub fn meeting_url(raw: &str) -> Option<String> {
    let link = crate::provider::net::link_allowed(raw).ok()?;
    link.starts_with("https://").then_some(link)
}

pub fn join_link(event: &Value) -> Option<String> {
    if event["isCancelled"] == true {
        return None;
    }
    meeting_link::find(event).map(|l| l.url)
}

/// One of the account's calendars, as the calendar list shows it.
#[derive(Clone, Debug, PartialEq)]
pub struct Source {
    pub id: String,
    pub name: String,
    pub color: Option<(u8, u8, u8)>,
    pub shown: bool,
    /// Its events remind, whether the calendar is shown or not.
    pub reminds: bool,
    pub teams: bool,
    pub can_edit: bool,
    pub default: bool,
}
impl Source {
    pub fn from(v: &Value, hidden: &std::collections::HashSet<String>, silent: &std::collections::HashSet<String>) -> Self {
        let id = val(v, "/id");
        Self {
            shown: !hidden.contains(&id),
            reminds: !silent.contains(&id),
            id,
            name: val(v, "/name"),
            color: color(&val(v, "/color"), &val(v, "/hexColor")),
            teams: supports_teams(v),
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
    use crate::i18n::tr;
    match r {
        "accepted" => tr("Accepted"),
        "tentativelyAccepted" => tr("Tentative"),
        "declined" => tr("Declined"),
        "organizer" => tr("Organizer"),
        _ => tr("No response yet"),
    }
}
fn person(v: &Value) -> String {
    let (name, address) = (val(v, "/emailAddress/name"), val(v, "/emailAddress/address"));
    crate::bidi::format_person(&name, &address, crate::i18n::is_rtl())
}
#[cfg(test)]
#[test]
fn recurrence_patterns_use_the_selected_day_and_interval() {
    let date = NaiveDate::from_ymd_opt(2028, 2, 29).unwrap();
    for (choice, kind) in [
        ("Daily", "daily"),
        ("Weekly", "weekly"),
        ("Monthly", "absoluteMonthly"),
        ("Yearly", "absoluteYearly"),
    ] {
        let rule = recurrence_rule(choice, "2", date, "2028-12-31").unwrap();
        assert_eq!(rule["pattern"]["type"], kind);
        assert_eq!(rule["pattern"]["interval"], 2);
        assert_eq!(rule["range"]["type"], "endDate");
    }
    assert_eq!(
        recurrence_rule("Weekly", "3", date, "").unwrap()["pattern"]["daysOfWeek"],
        json!(["tuesday"])
    );
    assert!(recurrence_rule("Daily", "0", date, "").is_err());
    assert!(recurrence_rule("Monthly", "1", date, "2028-01-01").is_err());
}

/// An interval greater than one gives a custom schedule in the chosen unit.
pub fn recurrence_rule(choice: &str, every: &str, day: NaiveDate, until: &str) -> Result<Value> {
    let interval = every
        .trim()
        .parse::<u16>()
        .ok()
        .filter(|n| (1..=999).contains(n))
        .ok_or(crate::i18n::tr("Enter a repeat interval from 1 to 999."))?;
    let mut pattern = match choice {
        "Daily" => json!({"type":"daily"}),
        "Weekly" => {
            let weekday = day.format("%A").to_string().to_ascii_lowercase();
            json!({"type":"weekly","daysOfWeek":[weekday],"firstDayOfWeek":"monday"})
        }
        "Monthly" => json!({"type":"absoluteMonthly","dayOfMonth":day.day()}),
        "Yearly" => json!({"type":"absoluteYearly","month":day.month(),"dayOfMonth":day.day()}),
        _ => return Err(crate::i18n::tr("Choose a repeat schedule.").into()),
    };
    pattern["interval"] = json!(interval);
    let mut range = json!({"type":"noEnd","startDate":day.to_string()});
    if !until.trim().is_empty() {
        let end = until
            .trim()
            .parse::<NaiveDate>()
            .ok()
            .filter(|end| *end >= day)
            .ok_or(crate::i18n::tr("Enter a repeat end date on or after the start date."))?;
        range["type"] = json!("endDate");
        range["endDate"] = json!(end.to_string());
    }
    Ok(json!({"pattern":pattern,"range":range}))
}

/// JSON marker set on occurrences synthesized locally from a recurring master.
pub const EXPANDED_MARKER: &str = "bareedExpanded";

/// Whether `v` is a locally expanded occurrence of a recurring series rather
/// than a stored record or provider-expanded occurrence.
pub fn is_expanded_occurrence(v: &Value) -> bool {
    v[EXPANDED_MARKER] == true
}

/// Whether `v` is a recurring series master (not an occurrence or exception).
pub fn is_series_master(v: &Value) -> bool {
    v["recurrence"].is_object()
        && val(v, "/seriesMasterId").is_empty()
        && !matches!(val(v, "/type").as_str(), "occurrence" | "exception")
        && !is_expanded_occurrence(v)
}

/// An invitation the signed-in user can answer: someone else organizes it
/// and asked for responses. Local events and locally expanded occurrences
/// never qualify.
pub fn is_invite(v: &Value) -> bool {
    !is_expanded_occurrence(v)
        && v["isOrganizer"] == false
        && v["responseRequested"] != false
        && v["isCancelled"] != true
}
/// Organizer, the user's own response, attendees and reminder, one per line.
pub fn details(v: &Value) -> String {
    use crate::i18n::{tr, tr1, tr2};
    let mut lines = vec![];
    let calendar = val(v, "/calendarName");
    if !calendar.is_empty() {
        lines.push(tr1("Calendar: {}", &crate::bidi::safe_identity(&calendar)));
    }
    if v["isCancelled"] == true {
        lines.push(tr("This meeting was cancelled.").into());
    }
    if v["organizer"].is_object() {
        lines.push(tr1("Organizer: {}", &person(&v["organizer"])));
    }
    if let Some(name) = meeting_link::find(v).map(|l| l.service.name()).filter(|n| !n.is_empty()) {
        lines.push(tr1("Online meeting: {}", &name));
    }
    if v["isOrganizer"] == false {
        lines.push(tr1("Your response: {}", &response_label(&val(v, "/responseStatus/response"))));
    }
    let attendees = v["attendees"].as_array().cloned().unwrap_or_default();
    if !attendees.is_empty() {
        lines.push(tr1("Attendees ({}):", &attendees.len()));
        for a in &attendees {
            let optional = if a["type"] == "optional" { tr(", optional") } else { "" };
            lines.push(format!(
                "  {}{}",
                tr2("{} · {}", &person(a), &response_label(&val(a, "/status/response"))),
                optional
            ));
        }
    }
    if v["isReminderOn"] == true {
        lines.push(tr1(
            "Reminder: {}",
            &reminder_label(v["reminderMinutesBeforeStart"].as_i64().unwrap_or(0)),
        ));
    }
    let agenda = editor::agenda(v);
    if !agenda.is_empty() {
        lines.push(crate::bidi::strip_bidi_controls(&agenda));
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
        .map(|r| crate::i18n::tr(r.0).to_owned())
        .unwrap_or_else(|| crate::i18n::tr1("{} minutes before", &minutes))
}
/// Addresses for one role. Resources stay in the required group.
pub fn attendee_group(v: &Value, optional: bool) -> String {
    v["attendees"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|a| (a["type"] == "optional") == optional)
        .filter_map(|a| {
            let address = crate::bidi::strip_bidi_controls(&val(a, "/emailAddress/address"));
            let address = address.trim().to_owned();
            (!address.is_empty()).then(|| {
                let name = crate::bidi::strip_bidi_controls(&val(a, "/emailAddress/name"));
                let name = name.trim();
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
        let base = if c.name.trim().is_empty() { crate::i18n::tr("Calendar").to_owned() } else { c.name.clone() };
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
/// An unanswered calendar invitation from an unknown organizer held out of
/// calendar views, Today views, counts and reminders until accepted (SEC-21).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HeldInvite {
    pub id: String,
    pub subject: String,
    pub when: String,
    /// Raw RFC 3339 start timestamp for chronological sorting independent of locale formatting.
    pub start_ts: Option<i64>,
    pub start_raw: String,
    pub organizer_name: String,
    pub organizer_address: String,
    pub location: String,
}

impl HeldInvite {
    pub fn from_event(v: &Value) -> Self {
        let subject = val(v, "/subject");
        let start_raw = val(v, "/start/dateTime");
        let (start_ts, when) = match boundary_viewer(&chrono::Local, v, "start") {
            Some((_local_naive, Some(utc))) => (
                Some(utc.timestamp()),
                crate::i18n::format_mail_datetime(&utc.with_timezone(&chrono::Local)),
            ),
            Some((local_naive, None)) => {
                let resolved = resolve(&chrono::Local, local_naive);
                let ts = resolved
                    .map(|u| u.timestamp())
                    .unwrap_or_else(|| local_naive.and_utc().timestamp());
                let when = resolved
                    .map(|u| crate::i18n::format_mail_datetime(&u.with_timezone(&chrono::Local)))
                    .unwrap_or_else(|| local_naive.format("%Y-%m-%d %H:%M").to_string());
                (Some(ts), when)
            }
            None => (None, start_raw.chars().take(16).collect()),
        };
        Self {
            id: val(v, "/id"),
            subject: if subject.trim().is_empty() {
                crate::i18n::tr("(No title)").to_owned()
            } else {
                crate::bidi::strip_bidi_controls(&subject)
            },
            when,
            start_ts,
            start_raw,
            organizer_name: crate::bidi::strip_bidi_controls(&val(v, "/organizer/emailAddress/name")),
            organizer_address: val(v, "/organizer/emailAddress/address").trim().to_owned(),
            location: crate::bidi::strip_bidi_controls(&val(v, "/location/displayName")),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Month {
    /// Any date in the displayed month.
    pub anchor: NaiveDate,
    /// Six full weeks starting on the Monday on or before the 1st.
    pub days: Vec<Day>,
    /// The account's calendars; empty when it keeps only local events.
    pub calendars: Vec<Source>,
    /// Unanswered invitations from unknown organizers held out of the calendar (SEC-21).
    pub held_invites: Vec<HeldInvite>,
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
    week_start(first_of_month(anchor))
}
/// A viewer time zone able to convert between UTC instants and wall-clock times.
trait ViewerTz {
    fn to_local(&self, at: DateTime<Utc>) -> NaiveDateTime;
    fn to_utc(&self, local: NaiveDateTime) -> Option<DateTime<Utc>>;
}
impl<Tz: TimeZone> ViewerTz for Tz {
    fn to_local(&self, at: DateTime<Utc>) -> NaiveDateTime {
        at.with_timezone(self).naive_local()
    }
    fn to_utc(&self, local: NaiveDateTime) -> Option<DateTime<Utc>> {
        resolve(self, local)
    }
}
struct JiffTz<'a>(&'a jiff::tz::TimeZone);
impl ViewerTz for JiffTz<'_> {
    fn to_local(&self, at: DateTime<Utc>) -> NaiveDateTime {
        crate::zones::wall_clock_in(at, self.0).unwrap_or_else(|| at.naive_utc())
    }
    fn to_utc(&self, local: NaiveDateTime) -> Option<DateTime<Utc>> {
        crate::zones::instant_in(local, self.0)
    }
}

/// Reads an event boundary as (wall-clock time in `tz`, absolute instant when
/// known). Stored times are UTC unless they carry their own offset or a known
/// Windows/IANA zone; all-day events and unknown zone names keep the date and
/// time as written.
fn boundary_viewer<V: ViewerTz>(
    tz: &V,
    v: &Value,
    key: &str,
) -> Option<(NaiveDateTime, Option<DateTime<Utc>>)> {
    let text = val(v, &format!("/{key}/dateTime"));
    if text.is_empty() {
        return None;
    }
    if let Ok(t) = DateTime::parse_from_rfc3339(&text) {
        let utc = t.with_timezone(&Utc);
        return Some((tz.to_local(utc), Some(utc)));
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
        Some((tz.to_local(utc), Some(utc)))
    } else if let Some(utc) = crate::zones::instant(naive, &zone) {
        Some((tz.to_local(utc), Some(utc)))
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
fn instants_viewer<V: ViewerTz>(tz: &V, v: &Value) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    let (start_local, start_at) = boundary_viewer(tz, v, "start")?;
    let start = match start_at {
        Some(t) => t,
        None => tz.to_utc(start_local)?,
    };
    let end = match boundary_viewer(tz, v, "end") {
        Some((_, Some(t))) => t,
        Some((local, None)) => tz.to_utc(local).unwrap_or(start),
        None => start,
    };
    Some((start, end.max(start)))
}
/// An event's start and end as instants. Times Graph stores in UTC (or with
/// an offset) are used as they are, so a repeated hour at a DST change never
/// moves them; only all-day events and times in an unknown named zone are
/// read as wall-clock time in `tz`. The end is never before the start.
pub fn instants<Tz: TimeZone>(tz: &Tz, v: &Value) -> Option<(DateTime<Utc>, DateTime<Utc>)> {
    instants_viewer(tz, v)
}
fn event_in_viewer<V: ViewerTz>(tz: &V, v: Value) -> Option<Event> {
    let (start, start_at) = boundary_viewer(tz, &v, "start")?;
    // Compare absolute instants when both are known: across a DST fall-back the
    // wall-clock end can read earlier than the start for a valid event.
    let end = match (boundary_viewer(tz, &v, "end"), start_at) {
        (Some((end, Some(end_at))), Some(start_at)) if end_at > start_at => end.max(start),
        (Some((end, _)), _) if end > start => end,
        _ => start,
    };
    Some(Event {
        id: val(&v, "/id"),
        subject: crate::bidi::strip_bidi_controls(&val(&v, "/subject")),
        location: crate::bidi::strip_bidi_controls(&val(&v, "/location/displayName")),
        start,
        end,
        calendar: val(&v, "/calendarId"),
        categories: crate::categories::names_of(&v),
        raw: v,
    })
}
pub fn event_in<Tz: TimeZone>(tz: &Tz, v: Value) -> Option<Event> {
    event_in_viewer(tz, v)
}
pub fn month(
    anchor: NaiveDate,
    query: &str,
    events: impl Iterator<Item = Result<Value>>,
) -> Result<Month> {
    let first = grid_start(anchor);
    let end = first + Duration::days(42);
    let local = editor::viewer();
    let r = range_in_viewer(&JiffTz(&local), first, end, anchor, query, events)?;
    Ok(Month { anchor, days: r.days, calendars: r.calendars, held_invites: r.held_invites })
}
#[cfg_attr(not(test), allow(dead_code))]
pub fn month_in<Tz: TimeZone>(
    tz: &Tz,
    anchor: NaiveDate,
    query: &str,
    events: impl Iterator<Item = Result<Value>>,
) -> Result<Month> {
    let first = grid_start(anchor);
    let end = first + Duration::days(42);
    let r = range_in(tz, first, end, anchor, query, events)?;
    Ok(Month { anchor, days: r.days, calendars: r.calendars, held_invites: r.held_invites })
}
/// "09:00 – 10:30", or how a multi-day event looks on one of its days.
pub fn time_label(e: &Event, day: NaiveDate) -> String {
    let prefs = editor::preferences();
    let starts = e.start.date() == day;
    let ends = e.end.date() == day || (e.end.time() == NaiveTime::MIN && e.end.date() == day + Duration::days(1));
    match (starts, ends) {
        _ if is_all_day(e) => {
            crate::i18n::tr("All day").into()
        }
        (true, true) if e.end == e.start => prefs.clock(e.start),
        (true, true) => format!("{} – {}", prefs.clock(e.start), prefs.clock(e.end)),
        (true, false) => format!(
            "{} – {} {}",
            prefs.clock(e.start),
            crate::i18n::weekday_short(e.end.weekday()),
            prefs.clock(e.end)
        ),
        (false, true) => crate::i18n::tr1("Until {}", &prefs.clock(e.end)),
        (false, false) => crate::i18n::tr("All day (continues)").into(),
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
            let title = if e.subject.is_empty() { crate::i18n::tr("(No title)") } else { &e.subject };
            let timed = starts && e.start != e.end && !is_all_day(e);
            let text = if timed {
                format!("{} {title}", editor::preferences().clock(e.start))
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
    /// Steps `date` by `delta_days` for keyboard arrow navigation. In Work week
    /// view, single-day steps skip weekends (`Fri + 1 -> Mon` / `Mon - 1 -> Fri`
    /// in English; `Thu + 1 -> Sun` / `Sun - 1 -> Thu` in Arabic) and multi-day
    /// steps snap into the active language's 5-day work week.
    pub fn step_day(&self, date: NaiveDate, delta_days: i64) -> NaiveDate {
        if *self != Self::WorkWeek {
            return date + Duration::days(delta_days);
        }
        let base = snap_work_week(date);
        let first = crate::i18n::first_weekday();
        let last_work = if first == Weekday::Sun { Weekday::Thu } else { Weekday::Fri };
        match delta_days {
            1 => {
                if base.weekday() == last_work {
                    base + Duration::days(3)
                } else {
                    base + Duration::days(1)
                }
            }
            -1 => {
                if base.weekday() == first {
                    base - Duration::days(3)
                } else {
                    base - Duration::days(1)
                }
            }
            d => snap_work_week(base + Duration::days(d)),
        }
    }
    /// Human-readable toolbar title showing the visible date range.
    pub fn title(&self, anchor: NaiveDate, agenda_days: u32) -> String {
        let prefs = editor::preferences();
        if prefs.date != "YYYY-MM-DD" && *self != Self::Month {
            let (from, until) = self.visible_range(anchor, agenda_days);
            return if *self == Self::Day {
                prefs.date_label(from)
            } else {
                format!("{} – {}", prefs.date_label(from), prefs.date_label(until - Duration::days(1)))
            };
        }
        match self {
            Self::Day => crate::i18n::format_dmy(anchor),
            Self::WorkWeek => {
                let mon = week_start(anchor);
                format_range_title(mon, mon + Duration::days(4))
            }
            Self::Week => {
                let mon = week_start(anchor);
                format_range_title(mon, mon + Duration::days(6))
            }
            Self::Month => crate::i18n::format_month_year(anchor),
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
        return crate::i18n::format_dmy(start);
    }
    if start.year() == end_inclusive.year() && start.month() == end_inclusive.month() {
        format!(
            "{}–{} {}",
            start.day(),
            end_inclusive.day(),
            crate::i18n::format_month_year(end_inclusive)
        )
    } else if start.year() == end_inclusive.year() {
        format!(
            "{} {} – {}",
            start.day(),
            crate::i18n::month_name(start.month()),
            crate::i18n::format_dmy(end_inclusive)
        )
    } else {
        format!(
            "{} – {}",
            crate::i18n::format_dmy(start),
            crate::i18n::format_dmy(end_inclusive)
        )
    }
}

/// Outlook calendar sync fetches events from this many days in the past...
pub const SYNC_WINDOW_BACK_DAYS: i64 = 120;
/// ...to this many days in the future.
pub const SYNC_WINDOW_AHEAD_DAYS: i64 = 400;

/// Returns a human-readable notice when `[vis_start, vis_end)` falls partly or
/// completely outside Outlook's synced window (`today - 120d .. today + 400d`).
pub fn sync_window_note(
    today: NaiveDate,
    vis_start: NaiveDate,
    vis_end: NaiveDate,
) -> Option<String> {
    if vis_end <= vis_start {
        return None;
    }
    let sync_start = today - Duration::days(SYNC_WINDOW_BACK_DAYS);
    let sync_end_inc = today + Duration::days(SYNC_WINDOW_AHEAD_DAYS);
    let sync_end_exc = sync_end_inc + Duration::days(1);
    let fmt = |d: NaiveDate| format!("{} {} {}", d.day(), crate::i18n::month_short(d.month()), d.year());
    if vis_end <= sync_start || vis_start >= sync_end_exc {
        Some(crate::i18n::tr2(
            "Outside Outlook's synced window ({} – {}). Only recurring series and previously cached events are shown.",
            &fmt(sync_start),
            &fmt(sync_end_inc),
        ))
    } else if vis_start < sync_start || vis_end > sync_end_exc {
        Some(crate::i18n::tr2(
            "Part of this range is outside Outlook's synced window ({} – {}). Events outside that window may not be shown.",
            &fmt(sync_start),
            &fmt(sync_end_inc),
        ))
    } else {
        None
    }
}

/// First day of the week containing `date` (Sunday in Arabic, Monday in English).
pub fn week_start(date: NaiveDate) -> NaiveDate {
    week_start_on(date, crate::i18n::first_weekday())
}

/// Snaps weekend days into the last workday of the same 5-day work week
/// (Sat/Sun -> Fri in English; Fri/Sat -> Thu in Arabic).
pub fn snap_work_week(date: NaiveDate) -> NaiveDate {
    let offset = day_offset_from(date.weekday(), crate::i18n::first_weekday());
    if offset >= 5 {
        date - Duration::days(offset - 4)
    } else {
        date
    }
}

/// Start of the 7-day week containing `date` when weeks begin on `first_dow`.
fn week_start_on(date: NaiveDate, first_dow: Weekday) -> NaiveDate {
    let offset = day_offset_from(date.weekday(), first_dow);
    date - Duration::days(offset)
}

/// Number of days (0..=6) from `first_dow` forward to `wd`.
fn day_offset_from(wd: Weekday, first_dow: Weekday) -> i64 {
    (wd.num_days_from_monday() as i64 - first_dow.num_days_from_monday() as i64).rem_euclid(7)
}

/// Number of days in `(year, month)` (1..=12).
pub fn days_in_month(year: i32, month: u32) -> u32 {
    let next = if month == 12 {
        year.checked_add(1).and_then(|y| NaiveDate::from_ymd_opt(y, 1, 1))
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)
    };
    let first = NaiveDate::from_ymd_opt(year, month, 1);
    match (first, next) {
        (Some(a), Some(b)) => (b - a).num_days().max(28) as u32,
        _ => 30,
    }
}

/// Builds a valid date in `(year, month)` clamping `desired_day` to the month
/// length, without clamping `year` (used during recurrence expansion so months
/// bordering `MAX_YEAR`, such as Dec 2200 -> Jan 2201, never duplicate).
fn day_in_month_opt(year: i32, month: u32, desired_day: u32) -> Option<NaiveDate> {
    if !(1..=12).contains(&month) {
        return None;
    }
    let day = desired_day.clamp(1, days_in_month(year, month));
    NaiveDate::from_ymd_opt(year, month, day)
}

/// Builds a valid date in `(year, month)` clamping `desired_day` to the month length
/// and `year` to the mini-month picker bounds `MIN_YEAR..=MAX_YEAR`.
pub fn date_in_month(year: i32, month: u32, desired_day: u32) -> NaiveDate {
    let year = year.clamp(MIN_YEAR, MAX_YEAR);
    let month = month.clamp(1, 12);
    let day = desired_day.clamp(1, days_in_month(year, month));
    NaiveDate::from_ymd_opt(year, month, day)
        .unwrap_or_else(|| NaiveDate::from_ymd_opt(year, month, 1).unwrap())
}

/// Whether `e` is an all-day event.
/// Respects explicit `isAllDay` metadata (`true` or `false`), and only infers
/// all-day from midnight-to-midnight boundaries when `isAllDay` is missing.
pub fn is_all_day(e: &Event) -> bool {
    match e.raw["isAllDay"].as_bool() {
        Some(flag) => flag,
        None => e.start.time() == NaiveTime::MIN && e.end.time() == NaiveTime::MIN && e.end > e.start,
    }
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
    /// Unanswered invitations from unknown organizers held out of the calendar (SEC-21).
    pub held_invites: Vec<HeldInvite>,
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
            held_invites: self.held_invites.clone(),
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

fn parse_days_of_week(pattern: &Value, fallback: Weekday) -> Vec<Weekday> {
    let mut days: Vec<Weekday> = pattern["daysOfWeek"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w.as_str().and_then(parse_weekday))
        .collect();
    if days.is_empty() {
        days.push(fallback);
    }
    days
}

fn nth_weekdays_of_month(
    year: i32,
    month: u32,
    weekdays: &[Weekday],
    index: &str,
) -> Option<NaiveDate> {
    let last_day = days_in_month(year, month);
    let matching: Vec<NaiveDate> = (1..=last_day)
        .filter_map(|d| NaiveDate::from_ymd_opt(year, month, d))
        .filter(|d| weekdays.contains(&d.weekday()))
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

/// Resolves the named recurrence time zone for a recurring series master:
/// `recurrence.range.recurrenceTimeZone`, falling back to `start.timeZone`,
/// or `None` to use the viewer's time zone.
fn recurrence_tz_name(v: &Value) -> Option<String> {
    for ptr in ["/recurrence/range/recurrenceTimeZone", "/start/timeZone"] {
        let name = val(v, ptr);
        if !name.is_empty() && crate::zones::zone(&name).is_some() {
            return Some(name);
        }
    }
    None
}

fn make_occurrence(
    base: &Event,
    occ_rec_date: NaiveDate,
    start: NaiveDateTime,
    end: NaiveDateTime,
    raw_start: Value,
    raw_end: Value,
) -> Event {
    let id = format!("{}@{}", base.id, occ_rec_date.format("%Y-%m-%d"));
    let mut raw = base.raw.clone();
    raw["id"] = Value::String(id.clone());
    raw["type"] = Value::String("occurrence".into());
    raw[EXPANDED_MARKER] = Value::Bool(true);
    // Expansion stores UTC instants. Keep the source clocks for editing.
    for (original, boundary) in [("originalStartTimeZone", "start"), ("originalEndTimeZone", "end")] {
        if raw[original].is_null() {
            raw[original] = base.raw[boundary]["timeZone"].clone();
        }
    }
    raw["start"] = raw_start;
    raw["end"] = raw_end;
    if !base.id.is_empty() {
        raw["seriesMasterId"] = Value::String(base.id.clone());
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
/// half-open viewer local date range `[range_start, range_end)` using `viewer`
/// as the viewer time zone. Returns `(recurrence_zone_date, occurrence)` pairs.
fn expand_recurrence_viewer<V: ViewerTz>(
    viewer: &V,
    base: &Event,
    range_start: NaiveDate,
    range_end: NaiveDate,
) -> Vec<(NaiveDate, Event)> {
    if range_end <= range_start {
        return vec![];
    }
    let range_start_dt = range_start.and_time(NaiveTime::MIN);
    let range_end_dt = range_end.and_time(NaiveTime::MIN);
    let overlaps = |s: NaiveDateTime, e: NaiveDateTime| {
        if e == s {
            s >= range_start_dt && s < range_end_dt
        } else {
            s < range_end_dt && e > range_start_dt
        }
    };
    if !is_series_master(&base.raw) {
        return if overlaps(base.start, base.end) {
            vec![(base.start.date(), base.clone())]
        } else {
            vec![]
        };
    }

    let rec = &base.raw["recurrence"];
    let pattern = &rec["pattern"];
    let range = &rec["range"];
    let pat_type = val(pattern, "/type");
    // Bound interval before any i32 / Duration multiplication to avoid overflow.
    let interval = pattern["interval"].as_i64().unwrap_or(1).clamp(1, 10_000);
    let interval_i32 = interval as i32;
    let range_type = val(range, "/type");
    let end_date_limit = if range_type.eq_ignore_ascii_case("endDate") {
        NaiveDate::parse_from_str(&val(range, "/endDate"), "%Y-%m-%d").ok()
    } else {
        None
    };
    let max_steps = 40_000usize;
    let count_limit = if range_type.eq_ignore_ascii_case("numbered") {
        range["numberOfOccurrences"]
            .as_u64()
            .map(|n| n.clamp(1, max_steps as u64) as usize)
    } else {
        None
    };

    let all_day = is_all_day(base);
    let rec_tz_name = if all_day { None } else { recurrence_tz_name(&base.raw) };

    // Compute exact duration from absolute instants (not naive wall-clock diff)
    // and determine the wall-clock time-of-day in the recurrence time zone.
    let (span_days, abs_duration, occ_wall_time, fallback_start_date) = if all_day {
        let span = (base.end.date() - base.start.date()).num_days().max(1);
        (span, Duration::days(span), NaiveTime::MIN, base.start.date())
    } else if let Some((master_start_utc, master_end_utc)) = instants_viewer(viewer, &base.raw) {
        let dur = (master_end_utc - master_start_utc).max(Duration::zero());
        let master_rec_wall = rec_tz_name
            .as_deref()
            .and_then(|tz| crate::zones::wall_clock(master_start_utc, tz))
            .unwrap_or_else(|| viewer.to_local(master_start_utc));
        (dur.num_days().max(0), dur, master_rec_wall.time(), master_rec_wall.date())
    } else {
        let dur = (base.end - base.start).max(Duration::zero());
        (dur.num_days().max(0), dur, base.start.time(), base.start.date())
    };

    let series_start = NaiveDate::parse_from_str(&val(range, "/startDate"), "%Y-%m-%d")
        .unwrap_or(fallback_start_date);

    // Pad recurrence-zone scan window by ±2 days so cross-zone day shifts
    // (e.g., UTC 01:00 Tuesday viewed in EST as Monday 20:00) are never missed.
    let tz_pad_days: i64 = if all_day { 0 } else { 2 };
    let dur_days = span_days.max(0) + 1;
    let scan_lo = range_start
        .checked_sub_signed(Duration::days(dur_days + tz_pad_days))
        .unwrap_or(NaiveDate::MIN);
    let scan_hi_range = range_end
        .checked_add_signed(Duration::days(tz_pad_days))
        .unwrap_or(NaiveDate::MAX);
    let scan_hi = end_date_limit.map_or(
        scan_hi_range.checked_sub_signed(Duration::days(1)).unwrap_or(NaiveDate::MAX),
        |ed| ed.min(scan_hi_range.checked_sub_signed(Duration::days(1)).unwrap_or(NaiveDate::MAX)),
    );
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
        if occ_date >= scan_hi_range {
            return false;
        }
        *count += 1;
        let built = if all_day {
            let start = occ_date.and_time(NaiveTime::MIN);
            let end_date = occ_date
                .checked_add_signed(Duration::days(span_days))
                .unwrap_or(occ_date);
            let end = end_date.and_time(NaiveTime::MIN);
            let raw_start = json!({"dateTime": start.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": "UTC"});
            let raw_end = json!({"dateTime": end.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": "UTC"});
            Some((start, end, raw_start, raw_end))
        } else {
            let occ_rec_dt = occ_date.and_time(occ_wall_time);
            let occ_start_utc = match rec_tz_name.as_deref() {
                Some(tz_name) => crate::zones::instant(occ_rec_dt, tz_name),
                None => viewer.to_utc(occ_rec_dt),
            };
            if let Some(start_utc) = occ_start_utc {
                let end_utc = start_utc + abs_duration;
                let start_local = viewer.to_local(start_utc);
                let end_local = viewer.to_local(end_utc).max(start_local);
                let raw_start = json!({"dateTime": start_utc.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": "UTC"});
                let raw_end = json!({"dateTime": end_utc.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": "UTC"});
                Some((start_local, end_local, raw_start, raw_end))
            } else {
                let start_local = occ_rec_dt;
                let end_local = start_local + abs_duration;
                let orig_tz = val(&base.raw, "/start/timeZone");
                let tz_label = if orig_tz.is_empty() { "UTC" } else { orig_tz.as_str() };
                let raw_start = json!({"dateTime": start_local.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": tz_label});
                let raw_end = json!({"dateTime": end_local.format("%Y-%m-%dT%H:%M:%S").to_string(), "timeZone": tz_label});
                Some((start_local, end_local, raw_start, raw_end))
            }
        };
        if let Some((start_local, end_local, raw_start, raw_end)) = built {
            if overlaps(start_local, end_local) {
                let occ = make_occurrence(base, occ_date, start_local, end_local, raw_start, raw_end);
                out.push((occ_date, occ));
            }
        }
        if let Some(limit) = count_limit {
            if *count >= limit {
                return false;
            }
        }
        true
    };

    let mut count = 0usize;
    let max_year_stop = scan_hi_range.year().saturating_add(1);
    match pat_type.as_str() {
        "daily" => {
            let mut d = if count_limit.is_none() && scan_lo > series_start {
                let diff = (scan_lo - series_start).num_days();
                let skips = diff / interval;
                series_start
                    .checked_add_signed(Duration::days(skips.saturating_mul(interval)))
                    .unwrap_or(series_start)
            } else {
                series_start
            };
            for _ in 0..max_steps {
                if !emit(d, &mut count) {
                    break;
                }
                let Some(next) = d.checked_add_signed(Duration::days(interval)) else {
                    break;
                };
                d = next;
            }
        }
        "weekly" => {
            // Microsoft Graph defaults firstDayOfWeek to Sunday.
            let first_dow =
                parse_weekday(&val(pattern, "/firstDayOfWeek")).unwrap_or(Weekday::Sun);
            let mut weekdays = parse_days_of_week(pattern, series_start.weekday());
            weekdays.sort_by_key(|&w| day_offset_from(w, first_dow));
            weekdays.dedup();
            let base_week = week_start_on(series_start, first_dow);
            let mut wk = if count_limit.is_none() && scan_lo > base_week {
                let weeks_diff = (week_start_on(scan_lo, first_dow) - base_week).num_days() / 7;
                let skips = (weeks_diff / interval).max(0);
                base_week
                    .checked_add_signed(Duration::days(skips.saturating_mul(interval).saturating_mul(7)))
                    .unwrap_or(base_week)
            } else {
                base_week
            };
            'weeks: for _ in 0..max_steps {
                if wk >= scan_hi_range {
                    break;
                }
                for &wd in &weekdays {
                    let Some(d) = wk.checked_add_signed(Duration::days(day_offset_from(wd, first_dow))) else {
                        break 'weeks;
                    };
                    if !emit(d, &mut count) {
                        break 'weeks;
                    }
                }
                let Some(next_wk) = wk.checked_add_signed(Duration::days(interval * 7)) else {
                    break;
                };
                wk = next_wk;
            }
        }
        "absoluteMonthly" | "relativeMonthly" => {
            let start_idx = series_start.year() * 12 + series_start.month0() as i32;
            let mut idx = if count_limit.is_none() && scan_lo > series_start {
                let target_idx = scan_lo.year() * 12 + scan_lo.month0() as i32;
                let skips = ((target_idx - start_idx) / interval_i32).max(0);
                start_idx.saturating_add(skips.saturating_mul(interval_i32))
            } else {
                start_idx
            };
            let dom = pattern["dayOfMonth"]
                .as_u64()
                .map(|n| n.clamp(1, 31) as u32)
                .unwrap_or_else(|| series_start.day());
            let rel_wds = parse_days_of_week(pattern, series_start.weekday());
            let rel_index = val(pattern, "/index");
            for _ in 0..max_steps {
                let y = idx.div_euclid(12);
                let m = idx.rem_euclid(12) as u32 + 1;
                if y > max_year_stop {
                    break;
                }
                let occ_date = if pat_type == "relativeMonthly" {
                    nth_weekdays_of_month(y, m, &rel_wds, &rel_index)
                } else {
                    day_in_month_opt(y, m, dom)
                };
                if let Some(d) = occ_date {
                    if !emit(d, &mut count) {
                        break;
                    }
                }
                let Some(next_idx) = idx.checked_add(interval_i32) else {
                    break;
                };
                idx = next_idx;
            }
        }
        "absoluteYearly" | "relativeYearly" => {
            let mut y = if count_limit.is_none() && scan_lo.year() > series_start.year() {
                let skips = ((scan_lo.year() - series_start.year()) / interval_i32).max(0);
                series_start.year().saturating_add(skips.saturating_mul(interval_i32))
            } else {
                series_start.year()
            };
            let month = pattern["month"]
                .as_u64()
                .map(|n| n.clamp(1, 12) as u32)
                .unwrap_or_else(|| series_start.month());
            let dom = pattern["dayOfMonth"]
                .as_u64()
                .map(|n| n.clamp(1, 31) as u32)
                .unwrap_or_else(|| series_start.day());
            let rel_wds = parse_days_of_week(pattern, series_start.weekday());
            let rel_index = val(pattern, "/index");
            for _ in 0..max_steps {
                if y > max_year_stop {
                    break;
                }
                let occ_date = if pat_type == "relativeYearly" {
                    nth_weekdays_of_month(y, month, &rel_wds, &rel_index)
                } else {
                    day_in_month_opt(y, month, dom)
                };
                if let Some(d) = occ_date {
                    if !emit(d, &mut count) {
                        break;
                    }
                }
                let Some(next_y) = y.checked_add(interval_i32) else {
                    break;
                };
                y = next_y;
            }
        }
        _ => {
            if overlaps(base.start, base.end) {
                out.push((base.start.date(), base.clone()));
            }
        }
    }
    out
}

/// Expands a recurring event (Microsoft Graph `recurrence` shape) over the
/// half-open local date range `[range_start, range_end)` in the local time zone.
#[cfg_attr(not(test), allow(dead_code))]
pub fn expand_recurrence(
    base: &Event,
    range_start: NaiveDate,
    range_end: NaiveDate,
) -> Vec<Event> {
    let local = editor::viewer();
    expand_recurrence_viewer(&JiffTz(&local), base, range_start, range_end)
        .into_iter()
        .map(|(_, e)| e)
        .collect()
}

/// Expands a recurring event over `[range_start, range_end)` in the given viewer time zone.
#[cfg_attr(not(test), allow(dead_code))]
pub fn expand_recurrence_in<Tz: TimeZone>(
    tz: &Tz,
    base: &Event,
    range_start: NaiveDate,
    range_end: NaiveDate,
) -> Vec<Event> {
    expand_recurrence_viewer(tz, base, range_start, range_end)
        .into_iter()
        .map(|(_, e)| e)
        .collect()
}

/// Key extracted from an explicit stored occurrence or exception (any event
/// with a non-empty `seriesMasterId`) so the series master suppresses that slot.
#[derive(Clone, Debug)]
struct ExplicitOccurrence {
    viewer_date: NaiveDate,
    instant: Option<DateTime<Utc>>,
}

fn explicit_occurrence_key<V: ViewerTz>(viewer: &V, e: &Event) -> ExplicitOccurrence {
    let all_day = is_all_day(e);
    let orig = &e.raw["originalStart"];
    if let Some(s) = orig.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(t) = DateTime::parse_from_rfc3339(s) {
            let utc = t.with_timezone(&Utc);
            return ExplicitOccurrence {
                viewer_date: viewer.to_local(utc).date(),
                instant: Some(utc),
            };
        }
        let has_z = s.ends_with(['Z', 'z']);
        let trimmed = s.trim_end_matches(['Z', 'z']);
        if let Ok(naive) = NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M:%S%.f")
            .or_else(|_| NaiveDateTime::parse_from_str(trimmed, "%Y-%m-%dT%H:%M"))
        {
            let orig_tz = val(&e.raw, "/originalStartTimeZone");
            let utc = if !orig_tz.is_empty() && !orig_tz.eq_ignore_ascii_case("UTC") {
                crate::zones::instant(naive, &orig_tz)
                    .or_else(|| if all_day { None } else { viewer.to_utc(naive) })
            } else if has_z || orig_tz.eq_ignore_ascii_case("UTC") || (!all_day && orig_tz.is_empty()) {
                Some(Utc.from_utc_datetime(&naive))
            } else {
                None
            };
            let viewer_date = utc.map_or(naive.date(), |u| viewer.to_local(u).date());
            return ExplicitOccurrence {
                viewer_date,
                instant: utc,
            };
        }
        if let Ok(d) = NaiveDate::parse_from_str(s, "%Y-%m-%d") {
            return ExplicitOccurrence { viewer_date: d, instant: None };
        }
    } else if orig.is_object() {
        if let Some((local, inst)) = boundary_viewer(viewer, &e.raw, "originalStart") {
            return ExplicitOccurrence {
                viewer_date: local.date(),
                instant: inst,
            };
        }
    }
    // Fallback to the event's own start date/instant when originalStart is absent.
    let start_inst = boundary_viewer(viewer, &e.raw, "start").and_then(|(_, inst)| inst);
    ExplicitOccurrence {
        viewer_date: e.start.date(),
        instant: start_inst,
    }
}

fn is_suppressed_occurrence(
    explicit_list: &[ExplicitOccurrence],
    occ_rec_date: NaiveDate,
    occ_viewer_date: NaiveDate,
    rec_tz_name: Option<&str>,
) -> bool {
    explicit_list.iter().any(|ex| {
        if let (Some(inst), Some(tz_name)) = (ex.instant, rec_tz_name) {
            if let Some(ex_rec_dt) = crate::zones::wall_clock(inst, tz_name) {
                return ex_rec_dt.date() == occ_rec_date;
            }
        }
        ex.viewer_date == occ_viewer_date
    })
}

/// Whether the rule of `series` still has the date `one` stands in for, by
/// the same match that hides it in the calendar.
pub fn has_date(series: &Value, one: &Value) -> bool {
    let (Some(series), Some(one)) = (event_in(&Utc, series.clone()), event_in(&Utc, one.clone())) else { return false };
    let zone = if is_all_day(&series) { None } else { recurrence_tz_name(&series.raw) };
    let key = [explicit_occurrence_key(&Utc, &one)];
    let day = key[0].viewer_date;
    let near = |days| day.checked_add_signed(Duration::days(days)).unwrap_or(day);
    expand_recurrence_viewer(&Utc, &series, near(-2), near(3))
        .iter()
        .any(|(date, e)| is_suppressed_occurrence(&key, *date, e.start.date(), zone.as_deref()))
}

/// Reads events overlapping `[start, end)` in the local time zone (using the
/// bundled IANA tzdb via `crate::zones::local`) and computes mini-month
/// event-day dots around `mini_anchor`.
pub fn range(
    start: NaiveDate,
    end: NaiveDate,
    mini_anchor: NaiveDate,
    query: &str,
    events: impl Iterator<Item = Result<Value>>,
) -> Result<CalendarRange> {
    let local = editor::viewer();
    range_in_viewer(&JiffTz(&local), start, end, mini_anchor, query, events)
}

/// Time-zone-parameterized range query using a named Windows or IANA time zone
/// (resolved through the bundled tzdb, so DST transitions work identically on
/// every platform).
#[cfg_attr(not(test), allow(dead_code))]
pub fn range_in_zone(
    zone_name: &str,
    start: NaiveDate,
    end: NaiveDate,
    mini_anchor: NaiveDate,
    query: &str,
    events: impl Iterator<Item = Result<Value>>,
) -> Result<CalendarRange> {
    let tz = crate::zones::zone(zone_name).unwrap_or(jiff::tz::TimeZone::UTC);
    range_in_viewer(&JiffTz(&tz), start, end, mini_anchor, query, events)
}

/// Time-zone-parameterized range query: returns every event overlapping
/// `[start, end)` grouped into sorted per-day buckets, expanding recurring
/// series masters over both `[start, end)` and the 42-day mini-month around
/// `mini_anchor`.
#[cfg_attr(not(test), allow(dead_code))]
pub fn range_in<Tz: TimeZone>(
    tz: &Tz,
    start: NaiveDate,
    end: NaiveDate,
    mini_anchor: NaiveDate,
    query: &str,
    events: impl Iterator<Item = Result<Value>>,
) -> Result<CalendarRange> {
    range_in_viewer(tz, start, end, mini_anchor, query, events)
}

fn range_in_viewer<V: ViewerTz>(
    viewer: &V,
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

    let query = crate::search::normalize(query.trim());
    let mut parsed = vec![];
    let mut explicit_occurrences: HashMap<String, Vec<ExplicitOccurrence>> = HashMap::new();
    for v in events {
        let Some(e) = event_in_viewer(viewer, v?) else { continue };
        let master = val(&e.raw, "/seriesMasterId");
        // Build the explicit occurrence set BEFORE applying the search query
        // or skipping cancelled occurrences, and treat any event with a
        // non-empty seriesMasterId as an explicit occurrence even if `type` is absent.
        if !master.is_empty() {
            let key = explicit_occurrence_key(viewer, &e);
            explicit_occurrences.entry(master).or_default().push(key);
            if e.raw["isCancelled"] == true {
                continue;
            }
        }
        if !query.is_empty()
            && !crate::search::normalize(&format!("{} {}", e.subject, e.location))
                .contains(&query)
        {
            continue;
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
        if is_series_master(&e.raw) {
            if e.raw["isCancelled"] == true {
                continue;
            }
            let rec_tz = recurrence_tz_name(&e.raw);
            let explicit_list = explicit_occurrences.get(&e.id).map(Vec::as_slice).unwrap_or(&[]);
            for (occ_rec_date, occ) in expand_recurrence_viewer(viewer, e, start, end) {
                if is_suppressed_occurrence(explicit_list, occ_rec_date, occ.start.date(), rec_tz.as_deref()) {
                    continue;
                }
                place_in_days(&occ, &mut days);
            }
            for (occ_rec_date, occ) in expand_recurrence_viewer(viewer, e, mini_start, mini_end) {
                if is_suppressed_occurrence(explicit_list, occ_rec_date, occ.start.date(), rec_tz.as_deref()) {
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
        held_invites: vec![],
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
    let footprint = 1440_u32.div_ceil(editor::preferences().hour_height() as u32) as i32;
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
        let title = if e.subject.is_empty() { crate::i18n::tr("(No title)") } else { &e.subject };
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
        // (event, start_min, end_min, vis_start, vis_end)
        let mut items: Vec<(&Event, i32, i32, i32, i32)> = vec![];
        for e in &day.events {
            if is_all_day_strip(e) {
                continue;
            }
            let s = e.start.max(day_lo);
            let en = e.end.min(day_hi);
            let start_min = (s - day_lo).num_minutes().clamp(0, 1439) as i32;
            let raw_end = (en - day_lo).num_minutes().clamp(0, 1440) as i32;
            // Cluster using the rendered minimum vertical footprint (22px floor
            // + 2px spacing at 52px/h ≈ 28 min) and clamped bottom so short
            // back-to-back or late-night blocks never overlap visually.
            let vis_start = start_min.min(1440 - footprint);
            let vis_end = raw_end.max((vis_start + footprint).min(1440));
            let end_min = raw_end.max((start_min + 15).min(1440));
            items.push((e, start_min, end_min, vis_start, vis_end));
        }
        // Sort by visual start ascending, longer visual span first, then subject & id for stability.
        items.sort_by(|a, b| {
            a.3.cmp(&b.3)
                .then(b.4.cmp(&a.4))
                .then(a.1.cmp(&b.1))
                .then(a.0.subject.cmp(&b.0.subject))
                .then(a.0.id.cmp(&b.0.id))
        });

        // Partition into connected overlap clusters using visual footprints.
        let mut idx = 0;
        while idx < items.len() {
            let mut cluster_end = items[idx].4;
            let mut end_idx = idx + 1;
            while end_idx < items.len() && items[end_idx].3 < cluster_end {
                cluster_end = cluster_end.max(items[end_idx].4);
                end_idx += 1;
            }
            let cluster = &items[idx..end_idx];
            // Greedy column assignment within the cluster.
            let mut col_ends: Vec<i32> = vec![];
            let mut assigned: Vec<usize> = Vec::with_capacity(cluster.len());
            for &(_, _, _, vis_start, vis_end) in cluster {
                let col = match col_ends.iter().position(|&ce| ce <= vis_start) {
                    Some(c) => {
                        col_ends[c] = vis_end;
                        c
                    }
                    None => {
                        col_ends.push(vis_end);
                        col_ends.len() - 1
                    }
                };
                assigned.push(col);
            }
            let cols = col_ends.len().max(1);
            // Expand each block rightward into adjacent free columns.
            for (i, &(e, start_min, end_min, vis_start, vis_end)) in cluster.iter().enumerate() {
                let col = assigned[i];
                let mut span = 1;
                while col + span < cols {
                    let next_col = col + span;
                    let blocked = cluster.iter().enumerate().any(|(j, &(_, _, _, s2, oe2))| {
                        assigned[j] == next_col && s2 < vis_end && oe2 > vis_start
                    });
                    if blocked {
                        break;
                    }
                    span += 1;
                }
                let title = if e.subject.is_empty() {
                    crate::i18n::tr("(No title)").to_owned()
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
            header: crate::i18n::format_accessible_date(d.date),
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

    #[test]
    fn recurrence_patterns_cover_daily_relative_multi_day_feb29_weekly_first_day_and_dec_2200() {
        let utc = FixedOffset::east_opt(0).unwrap();

        // 1. Daily with interval 2, endDate, and huge bounded interval (no overflow/panic)
        let daily_master = json!({
            "id": "d1",
            "subject": "Daily check",
            "start": {"dateTime": "2026-12-01T09:00:00Z"},
            "end": {"dateTime": "2026-12-01T09:30:00Z"},
            "recurrence": {
                "pattern": {"type": "daily", "interval": 2},
                "range": {"type": "endDate", "startDate": "2026-12-01", "endDate": "2026-12-07"}
            }
        });
        let r_daily = range_in(&utc, d(2026, 12, 1), d(2026, 12, 10), d(2026, 12, 1), "", [Ok(daily_master.clone())].into_iter()).unwrap();
        let daily_dates: Vec<NaiveDate> = r_daily.days.iter().filter(|day| !day.events.is_empty()).map(|day| day.date).collect();
        assert_eq!(daily_dates, vec![d(2026, 12, 1), d(2026, 12, 3), d(2026, 12, 5), d(2026, 12, 7)]);
        // First occurrence must NOT carry the raw master ID silently, and must carry raw start/end + expanded marker.
        let first_occ = &r_daily.day(d(2026, 12, 1)).unwrap().events[0];
        assert_eq!(first_occ.id, "d1@2026-12-01");
        assert!(is_expanded_occurrence(&first_occ.raw));
        assert_eq!(val(&first_occ.raw, "/seriesMasterId"), "d1");
        assert_eq!(val(&first_occ.raw, "/start/dateTime"), "2026-12-01T09:00:00");
        let second_occ = &r_daily.day(d(2026, 12, 3)).unwrap().events[0];
        assert_eq!(second_occ.id, "d1@2026-12-03");
        assert_eq!(val(&second_occ.raw, "/start/dateTime"), "2026-12-03T09:00:00");
        assert_eq!(val(&second_occ.raw, "/end/dateTime"), "2026-12-03T09:30:00");

        // Huge interval is bounded before casting to i32 (must not wrap negative or panic).
        let huge_interval = json!({
            "id": "huge",
            "subject": "Huge",
            "start": {"dateTime": "2026-12-01T09:00:00Z"},
            "end": {"dateTime": "2026-12-01T10:00:00Z"},
            "recurrence": {
                "pattern": {"type": "absoluteMonthly", "interval": i64::MAX, "dayOfMonth": 1},
                "range": {"type": "noEnd", "startDate": "2026-12-01"}
            }
        });
        let base_huge = event_in(&utc, huge_interval).unwrap();
        let expanded_huge = expand_recurrence_in(&utc, &base_huge, d(2026, 12, 1), d(2027, 1, 1));
        assert_eq!(expanded_huge.len(), 1);
        assert_eq!(expanded_huge[0].start.date(), d(2026, 12, 1));

        // 2. relativeMonthly & relativeYearly with `last` and multi-day weekday sets (Mon-Fri)
        // May 2026 ends on Sunday May 31 -> last weekday (Mon-Fri) is Friday May 29, 2026.
        // Aug 2026 starts on Saturday Aug 1 -> first weekday (Mon-Fri) is Monday Aug 3, 2026.
        let rel_month_last_weekday = json!({
            "id": "rm1",
            "subject": "Month-end weekday",
            "start": {"dateTime": "2026-01-30T16:00:00Z"},
            "end": {"dateTime": "2026-01-30T17:00:00Z"},
            "recurrence": {
                "pattern": {
                    "type": "relativeMonthly",
                    "interval": 1,
                    "index": "last",
                    "daysOfWeek": ["monday", "tuesday", "wednesday", "thursday", "friday"]
                },
                "range": {"type": "noEnd", "startDate": "2026-01-30"}
            }
        });
        let r_may = range_in(&utc, d(2026, 5, 1), d(2026, 6, 1), d(2026, 5, 1), "", [Ok(rel_month_last_weekday)].into_iter()).unwrap();
        let may_dates: Vec<NaiveDate> = r_may.days.iter().filter(|day| !day.events.is_empty()).map(|day| day.date).collect();
        assert_eq!(may_dates, vec![d(2026, 5, 29)], "May 31 is Sunday, so last weekday is Fri May 29");

        let rel_year_last_weekday = json!({
            "id": "ry1",
            "subject": "Annual May last weekday",
            "start": {"dateTime": "2026-05-29T10:00:00Z"},
            "end": {"dateTime": "2026-05-29T11:00:00Z"},
            "recurrence": {
                "pattern": {
                    "type": "relativeYearly",
                    "interval": 1,
                    "month": 5,
                    "index": "last",
                    "daysOfWeek": ["monday", "tuesday", "wednesday", "thursday", "friday"]
                },
                "range": {"type": "noEnd", "startDate": "2026-05-01"}
            }
        });
        // May 2027 ends on Monday May 31 -> last weekday is May 31, 2027.
        let r_ry = range_in(&utc, d(2027, 5, 1), d(2027, 6, 1), d(2027, 5, 1), "", [Ok(rel_year_last_weekday)].into_iter()).unwrap();
        let ry_dates: Vec<NaiveDate> = r_ry.days.iter().filter(|day| !day.events.is_empty()).map(|day| day.date).collect();
        assert_eq!(ry_dates, vec![d(2027, 5, 31)]);

        // 3. absoluteYearly Feb 29 across leap (2024, 2028) and non-leap (2025, 2026, 2027) years
        let feb29 = json!({
            "id": "leap",
            "subject": "Leap day",
            "isAllDay": true,
            "start": {"dateTime": "2024-02-29T00:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2024-03-01T00:00:00", "timeZone": "UTC"},
            "recurrence": {
                "pattern": {"type": "absoluteYearly", "interval": 1, "month": 2, "dayOfMonth": 29},
                "range": {"type": "noEnd", "startDate": "2024-02-29"}
            }
        });
        let r_feb25 = range_in(&utc, d(2025, 2, 1), d(2025, 3, 2), d(2025, 2, 1), "", [Ok(feb29.clone())].into_iter()).unwrap();
        assert_eq!(
            r_feb25.days.iter().filter(|day| !day.events.is_empty()).map(|day| day.date).collect::<Vec<_>>(),
            vec![d(2025, 2, 28)]
        );
        let r_feb28 = range_in(&utc, d(2028, 2, 1), d(2028, 3, 2), d(2028, 2, 1), "", [Ok(feb29)].into_iter()).unwrap();
        assert_eq!(
            r_feb28.days.iter().filter(|day| !day.events.is_empty()).map(|day| day.date).collect::<Vec<_>>(),
            vec![d(2028, 2, 29)]
        );

        // 4. Weekly interval 2 with firstDayOfWeek: sunday (and default omitted = sunday)
        // Start Mon 2026-12-07 with daysOfWeek [sunday, monday]:
        // Sun-Sat Week 0 is Dec 6..Dec 12 -> emits Mon Dec 7 (NOT Sun Dec 13, which is Week 1!)
        // Sun-Sat Week +2 is Dec 20..Dec 26 -> emits Sun Dec 20 and Mon Dec 21.
        for first_dow in [Some("sunday"), None] {
            let mut pat = json!({"type": "weekly", "interval": 2, "daysOfWeek": ["monday", "sunday"]});
            if let Some(fd) = first_dow {
                pat["firstDayOfWeek"] = json!(fd);
            }
            let wk = json!({
                "id": "wk2",
                "subject": "Biweekly",
                "start": {"dateTime": "2026-12-07T09:00:00Z"},
                "end": {"dateTime": "2026-12-07T10:00:00Z"},
                "recurrence": {
                    "pattern": pat,
                    "range": {"type": "noEnd", "startDate": "2026-12-07"}
                }
            });
            let r_wk = range_in(&utc, d(2026, 12, 6), d(2026, 12, 28), d(2026, 12, 1), "", [Ok(wk)].into_iter()).unwrap();
            let got: Vec<NaiveDate> = r_wk.days.iter().filter(|day| !day.events.is_empty()).map(|day| day.date).collect();
            assert_eq!(got, vec![d(2026, 12, 7), d(2026, 12, 20), d(2026, 12, 21)], "firstDayOfWeek={first_dow:?}");
        }

        // 5. Dec 2200 -> Jan 2201 month view must NOT clamp years or duplicate Dec 2200
        let dec_monthly = json!({
            "id": "m2200",
            "subject": "Monthly 2200",
            "start": {"dateTime": "2200-12-05T10:00:00Z"},
            "end": {"dateTime": "2200-12-05T11:00:00Z"},
            "recurrence": {
                "pattern": {"type": "absoluteMonthly", "interval": 1, "dayOfMonth": 5},
                "range": {"type": "noEnd", "startDate": "2200-12-05"}
            }
        });
        let dec_yearly = json!({
            "id": "y2200",
            "subject": "Yearly 2200",
            "start": {"dateTime": "2200-12-10T10:00:00Z"},
            "end": {"dateTime": "2200-12-10T11:00:00Z"},
            "recurrence": {
                "pattern": {"type": "absoluteYearly", "interval": 1, "month": 12, "dayOfMonth": 10},
                "range": {"type": "noEnd", "startDate": "2200-12-10"}
            }
        });
        let (m_start, m_end) = CalendarView::Month.visible_range(d(2200, 12, 1), 30);
        assert!(m_end > d(2201, 1, 5), "Dec 2200 month grid spans into Jan 2201");
        let r_2200 = range_in(&utc, m_start, m_end, d(2200, 12, 1), "", [Ok(dec_monthly), Ok(dec_yearly)].into_iter()).unwrap();
        assert_eq!(r_2200.day(d(2200, 12, 5)).unwrap().events.len(), 1);
        assert_eq!(r_2200.day(d(2201, 1, 5)).unwrap().events.len(), 1, "Jan 5 2201 lands in 2201");
        assert_eq!(r_2200.day(d(2200, 12, 10)).unwrap().events.len(), 1, "yearly must not duplicate Dec 2200");
        // Verify expand_recurrence wrapper also works without panic.
        let base_e = event_in(&utc, daily_master).unwrap();
        assert!(!expand_recurrence(&base_e, d(2026, 12, 1), d(2026, 12, 5)).is_empty());
    }

    #[test]
    fn exceptions_dedup_without_type_moved_search_and_cancelled_occurrences() {
        let utc = FixedOffset::east_opt(0).unwrap();
        let master = json!({
            "id": "series-1",
            "subject": "Standup",
            "start": {"dateTime": "2026-12-14T09:00:00Z"},
            "end": {"dateTime": "2026-12-14T09:30:00Z"},
            "recurrence": {
                "pattern": {"type": "daily", "interval": 1},
                "range": {"type": "endDate", "startDate": "2026-12-14", "endDate": "2026-12-18"}
            }
        });
        // Dec 14: stored Graph occurrence WITHOUT `type` field (legacy EVENT_FIELDS)
        let occ_no_type = json!({
            "id": "occ-14",
            "seriesMasterId": "series-1",
            "subject": "Standup",
            "start": {"dateTime": "2026-12-14T09:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-14T09:30:00", "timeZone": "UTC"}
        });
        // Dec 15: moved to Dec 17 15:00 and renamed "Special Review" with originalStart on Dec 15
        let moved_exception = json!({
            "id": "exc-15",
            "type": "exception",
            "seriesMasterId": "series-1",
            "originalStart": "2026-12-15T09:00:00Z",
            "subject": "Special Review",
            "start": {"dateTime": "2026-12-17T15:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-17T16:00:00", "timeZone": "UTC"}
        });
        // Dec 16: cancelled occurrence
        let cancelled_occ = json!({
            "id": "can-16",
            "seriesMasterId": "series-1",
            "originalStart": "2026-12-16T09:00:00Z",
            "isCancelled": true,
            "subject": "Canceled: Standup",
            "start": {"dateTime": "2026-12-16T09:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-16T09:30:00", "timeZone": "UTC"}
        });
        let all = vec![master, occ_no_type, moved_exception, cancelled_occ];

        let r = range_in(&utc, d(2026, 12, 14), d(2026, 12, 19), d(2026, 12, 1), "", all.clone().into_iter().map(Ok)).unwrap();
        // Dec 14: exactly 1 event (the real stored occurrence, not duplicated by master)
        assert_eq!(r.day(d(2026, 12, 14)).unwrap().events.len(), 1);
        assert_eq!(r.day(d(2026, 12, 14)).unwrap().events[0].id, "occ-14");
        assert!(!is_expanded_occurrence(&r.day(d(2026, 12, 14)).unwrap().events[0].raw));
        // Dec 15: moved exception leaves NO ghost on Dec 15 (neither in days nor mini_event_days)
        assert!(r.day(d(2026, 12, 15)).unwrap().events.is_empty(), "moved exception must not leave a ghost");
        assert!(!r.mini_event_days.contains(&d(2026, 12, 15)), "mini-month dot must not appear on moved-from day");
        // Dec 16: cancelled occurrence suppresses master and is not shown (no mini dot either)
        assert!(r.day(d(2026, 12, 16)).unwrap().events.is_empty(), "cancelled occurrence must not appear");
        assert!(!r.mini_event_days.contains(&d(2026, 12, 16)), "mini-month dot must not appear on cancelled day");
        // Dec 17: has both regular Standup (09:00) and moved Special Review (15:00)
        let d17: Vec<&str> = r.day(d(2026, 12, 17)).unwrap().events.iter().map(|e| e.subject.as_str()).collect();
        assert_eq!(d17, vec!["Standup", "Special Review"]);
        // Dec 18: regular expanded Standup
        assert_eq!(r.day(d(2026, 12, 18)).unwrap().events.len(), 1);
        assert!(r.mini_event_days.contains(&d(2026, 12, 14)));
        assert!(r.mini_event_days.contains(&d(2026, 12, 17)));
        assert!(r.mini_event_days.contains(&d(2026, 12, 18)));

        // Search for "Standup": explicit set built BEFORE query so Dec 15 (renamed "Special Review")
        // and Dec 16 (cancelled) STILL suppress master ghosts in both days and mini_event_days!
        let r_search = range_in(&utc, d(2026, 12, 14), d(2026, 12, 19), d(2026, 12, 1), "standup", all.into_iter().map(Ok)).unwrap();
        assert_eq!(r_search.day(d(2026, 12, 14)).unwrap().events.len(), 1);
        assert!(r_search.day(d(2026, 12, 15)).unwrap().events.is_empty(), "search must not resurrect moved exception ghost");
        assert!(!r_search.mini_event_days.contains(&d(2026, 12, 15)));
        assert!(r_search.day(d(2026, 12, 16)).unwrap().events.is_empty());
        assert!(!r_search.mini_event_days.contains(&d(2026, 12, 16)));
        assert_eq!(r_search.day(d(2026, 12, 17)).unwrap().events.len(), 1);
        assert_eq!(r_search.day(d(2026, 12, 17)).unwrap().events[0].subject, "Standup");
    }

    #[test]
    fn recurrence_respects_dst_spring_fall_absolute_duration_and_cross_zone_day_shifts() {
        use chrono::Timelike;

        // 1. DST spring-forward (2026-03-08) and fall-back (2026-11-01) in America/New_York:
        // Daily 09:00 Eastern stays 09:00 Eastern across both transitions (UTC shifts 14:00Z <-> 13:00Z).
        let eastern_daily = json!({
            "id": "ny-daily",
            "subject": "Morning sync",
            "start": {"dateTime": "2026-03-07T09:00:00", "timeZone": "Eastern Standard Time"},
            "end": {"dateTime": "2026-03-07T10:00:00", "timeZone": "Eastern Standard Time"},
            "recurrence": {
                "pattern": {"type": "daily", "interval": 1},
                "range": {"type": "noEnd", "startDate": "2026-03-07", "recurrenceTimeZone": "Eastern Standard Time"}
            }
        });
        let r_spring_ny = range_in_zone("America/New_York", d(2026, 3, 7), d(2026, 3, 10), d(2026, 3, 1), "", [Ok(eastern_daily.clone())].into_iter()).unwrap();
        for day in [d(2026, 3, 7), d(2026, 3, 8), d(2026, 3, 9)] {
            let ev = &r_spring_ny.day(day).unwrap().events[0];
            assert_eq!((ev.start.hour(), ev.end.hour()), (9, 10), "stays 09:00-10:00 NY on {day}");
        }
        // Viewed in UTC, Mar 7 is 14:00Z (EST) while Mar 8 is 13:00Z (EDT)!
        let r_spring_utc = range_in_zone("UTC", d(2026, 3, 7), d(2026, 3, 10), d(2026, 3, 1), "", [Ok(eastern_daily.clone())].into_iter()).unwrap();
        assert_eq!(r_spring_utc.day(d(2026, 3, 7)).unwrap().events[0].start.hour(), 14);
        assert_eq!(r_spring_utc.day(d(2026, 3, 8)).unwrap().events[0].start.hour(), 13);

        // Fall-back: Oct 31 is 13:00Z (EDT), Nov 1 is 14:00Z (EST), both 09:00 in NY!
        let r_fall_ny = range_in_zone("America/New_York", d(2026, 10, 31), d(2026, 11, 3), d(2026, 11, 1), "", [Ok(eastern_daily.clone())].into_iter()).unwrap();
        for day in [d(2026, 10, 31), d(2026, 11, 1), d(2026, 11, 2)] {
            let ev = &r_fall_ny.day(day).unwrap().events[0];
            assert_eq!((ev.start.hour(), ev.end.hour()), (9, 10), "stays 09:00-10:00 NY on {day}");
        }
        let r_fall_utc = range_in_zone("UTC", d(2026, 10, 31), d(2026, 11, 3), d(2026, 11, 1), "", [Ok(eastern_daily)].into_iter()).unwrap();
        assert_eq!(r_fall_utc.day(d(2026, 10, 31)).unwrap().events[0].start.hour(), 13);
        assert_eq!(r_fall_utc.day(d(2026, 11, 1)).unwrap().events[0].start.hour(), 14);

        // 2. Duration computed from absolute instants across DST fall-back (01:45 EDT -> 01:15 EST = 30 min)
        let fallback_master = json!({
            "id": "fb-dur",
            "subject": "Nightly check",
            "start": {"dateTime": "2026-11-01T01:45:00-04:00"},
            "end": {"dateTime": "2026-11-01T01:15:00-05:00"},
            "recurrence": {
                "pattern": {"type": "daily", "interval": 1},
                "range": {"type": "endDate", "startDate": "2026-11-01", "endDate": "2026-11-03", "recurrenceTimeZone": "America/New_York"}
            }
        });
        let r_fb = range_in_zone("America/New_York", d(2026, 11, 2), d(2026, 11, 3), d(2026, 11, 1), "", [Ok(fallback_master)].into_iter()).unwrap();
        let nov2 = &r_fb.day(d(2026, 11, 2)).unwrap().events[0];
        assert_eq!((nov2.end - nov2.start).num_minutes(), 30, "absolute 30-min duration preserved");

        // 3. Cross-zone day shift: UTC 01:00 Tuesday viewed in EST (UTC-5) is Monday 20:00!
        let utc_tue = json!({
            "id": "utc-tue",
            "subject": "Global call",
            "start": {"dateTime": "2026-12-15T01:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-15T02:00:00", "timeZone": "UTC"},
            "recurrence": {
                "pattern": {"type": "weekly", "interval": 1, "daysOfWeek": ["tuesday"]},
                "range": {"type": "noEnd", "startDate": "2026-12-15", "recurrenceTimeZone": "UTC"}
            }
        });
        // Query ONLY Monday Dec 14 in EST (FixedOffset -05:00) AND America/New_York!
        let est = FixedOffset::west_opt(5 * 3600).unwrap();
        let r_est = range_in(&est, d(2026, 12, 14), d(2026, 12, 15), d(2026, 12, 1), "", [Ok(utc_tue.clone())].into_iter()).unwrap();
        assert_eq!(r_est.day(d(2026, 12, 14)).unwrap().events.len(), 1);
        let mon_ev = &r_est.day(d(2026, 12, 14)).unwrap().events[0];
        assert_eq!((mon_ev.start.date(), mon_ev.start.hour(), mon_ev.end.hour()), (d(2026, 12, 14), 20, 21));

        let r_ny = range_in_zone("America/New_York", d(2026, 12, 14), d(2026, 12, 15), d(2026, 12, 1), "", [Ok(utc_tue)].into_iter()).unwrap();
        assert_eq!(r_ny.day(d(2026, 12, 14)).unwrap().events.len(), 1);
        assert_eq!(r_ny.day(d(2026, 12, 14)).unwrap().events[0].start.hour(), 20);

        // 4. All-day recurrence stays date-only regardless of viewer offset
        let allday_rec = json!({
            "id": "ad-rec",
            "subject": "Payday",
            "isAllDay": true,
            "start": {"dateTime": "2026-12-15T00:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-16T00:00:00", "timeZone": "UTC"},
            "recurrence": {
                "pattern": {"type": "daily", "interval": 1},
                "range": {"type": "endDate", "startDate": "2026-12-15", "endDate": "2026-12-16"}
            }
        });
        let r_ad = range_in(&est, d(2026, 12, 14), d(2026, 12, 17), d(2026, 12, 1), "", [Ok(allday_rec)].into_iter()).unwrap();
        assert!(r_ad.day(d(2026, 12, 14)).unwrap().events.is_empty(), "all-day must not shift to Dec 14 in EST");
        assert_eq!(r_ad.day(d(2026, 12, 15)).unwrap().events.len(), 1);
        assert_eq!(r_ad.day(d(2026, 12, 16)).unwrap().events.len(), 1);
    }

    #[test]
    fn all_day_cancellation_converts_original_start_instant_into_master_recurrence_timezone() {
        // Tokyo daily all-day series (Dec 14..Dec 15) with Dec 15 cancelled:
        // Dec 15 00:00 in Asia/Tokyo (UTC+9) is 2026-12-14T15:00:00Z.
        // Must keep Dec 14 and suppress Dec 15 (counts [1, 0]) in every viewer timezone.
        let tokyo_master = json!({
            "id": "tokyo-ad",
            "subject": "Tokyo Daily",
            "isAllDay": true,
            "start": {"dateTime": "2026-12-14T00:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-15T00:00:00", "timeZone": "UTC"},
            "recurrence": {
                "pattern": {"type": "daily", "interval": 1},
                "range": {
                    "type": "endDate",
                    "startDate": "2026-12-14",
                    "endDate": "2026-12-15",
                    "recurrenceTimeZone": "Tokyo Standard Time"
                }
            }
        });
        let cancelled_dec15 = json!({
            "id": "tokyo-can-15",
            "type": "exception",
            "seriesMasterId": "tokyo-ad",
            "isAllDay": true,
            "isCancelled": true,
            "originalStart": "2026-12-14T15:00:00Z",
            "subject": "Canceled: Tokyo Daily",
            "start": {"dateTime": "2026-12-15T00:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-16T00:00:00", "timeZone": "UTC"}
        });
        let items = vec![tokyo_master, cancelled_dec15];

        for viewer_zone in ["UTC", "America/New_York", "Asia/Tokyo"] {
            let r = range_in_zone(
                viewer_zone,
                d(2026, 12, 14),
                d(2026, 12, 16),
                d(2026, 12, 1),
                "",
                items.clone().into_iter().map(Ok),
            )
            .unwrap();
            let counts: Vec<usize> = [d(2026, 12, 14), d(2026, 12, 15)]
                .iter()
                .map(|day| r.day(*day).unwrap().events.len())
                .collect();
            assert_eq!(counts, vec![1, 0], "viewer={viewer_zone}: Dec 14 kept, Dec 15 cancelled");
            assert!(r.mini_event_days.contains(&d(2026, 12, 14)), "viewer={viewer_zone}: Dec 14 dot kept");
            assert!(!r.mini_event_days.contains(&d(2026, 12, 15)), "viewer={viewer_zone}: Dec 15 dot suppressed");
        }

        // Negative-offset zone (New York, UTC-5): Dec 15 00:00 EST is 2026-12-15T05:00:00Z;
        // also check floating naive originalStart without Z keeps its written date.
        let ny_master = json!({
            "id": "ny-ad",
            "subject": "NY Daily",
            "isAllDay": true,
            "start": {"dateTime": "2026-12-14T00:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-15T00:00:00", "timeZone": "UTC"},
            "recurrence": {
                "pattern": {"type": "daily", "interval": 1},
                "range": {
                    "type": "endDate",
                    "startDate": "2026-12-14",
                    "endDate": "2026-12-16",
                    "recurrenceTimeZone": "Eastern Standard Time"
                }
            }
        });
        let ny_can_15 = json!({
            "id": "ny-can-15",
            "seriesMasterId": "ny-ad",
            "isAllDay": true,
            "isCancelled": true,
            "originalStart": "2026-12-15T05:00:00Z",
            "start": {"dateTime": "2026-12-15T00:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-16T00:00:00", "timeZone": "UTC"}
        });
        let ny_can_16_floating = json!({
            "id": "ny-can-16",
            "seriesMasterId": "ny-ad",
            "isAllDay": true,
            "isCancelled": true,
            "originalStart": "2026-12-16T00:00:00",
            "start": {"dateTime": "2026-12-16T00:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-12-17T00:00:00", "timeZone": "UTC"}
        });
        let r_ny = range_in_zone(
            "Asia/Tokyo",
            d(2026, 12, 14),
            d(2026, 12, 17),
            d(2026, 12, 1),
            "",
            [Ok(ny_master), Ok(ny_can_15), Ok(ny_can_16_floating)].into_iter(),
        )
        .unwrap();
        let ny_counts: Vec<usize> = [d(2026, 12, 14), d(2026, 12, 15), d(2026, 12, 16)]
            .iter()
            .map(|day| r_ny.day(*day).unwrap().events.len())
            .collect();
        assert_eq!(ny_counts, vec![1, 0, 0]);
    }

    #[test]
    fn timed_midnight_to_midnight_series_respects_explicit_is_all_day_false_across_dst() {
        use chrono::Timelike;

        // Daily UTC 05:00-05:00 series with explicit `isAllDay: false`.
        // In America/New_York before spring-forward (2026-03-08 02:00 EST -> 03:00 EDT),
        // the master starts at 00:00 EST and ends at 00:00 EST, which must NOT be
        // reclassified as all-day.
        let timed_utc_24h = json!({
            "id": "utc-05-05",
            "subject": "UTC 24h Shift",
            "isAllDay": false,
            "start": {"dateTime": "2026-03-07T05:00:00", "timeZone": "UTC"},
            "end": {"dateTime": "2026-03-08T05:00:00", "timeZone": "UTC"},
            "recurrence": {
                "pattern": {"type": "daily", "interval": 1},
                "range": {
                    "type": "endDate",
                    "startDate": "2026-03-07",
                    "endDate": "2026-03-09",
                    "recurrenceTimeZone": "UTC"
                }
            }
        });
        let ny = crate::zones::zone("America/New_York").unwrap();
        let base_ev = event_in_viewer(&JiffTz(&ny), timed_utc_24h.clone()).unwrap();
        assert!(!is_all_day(&base_ev), "explicit isAllDay: false must not be overridden by midnight boundaries");

        // When isAllDay metadata is missing, midnight-to-midnight still infers all-day.
        let mut missing_flag = timed_utc_24h.clone();
        missing_flag.as_object_mut().unwrap().remove("isAllDay");
        let inferred_ev = event_in_viewer(&JiffTz(&ny), missing_flag).unwrap();
        assert!(is_all_day(&inferred_ev), "missing isAllDay falls back to midnight boundary inference");

        // On March 9 in New York (EDT, UTC-4):
        // - March 8's occurrence (05:00Z Mar 8 -> 05:00Z Mar 9) is Mar 8 00:00 EST -> Mar 9 01:00 EDT (final hour on Mar 9)
        // - March 9's occurrence (05:00Z Mar 9 -> 05:00Z Mar 10) is Mar 9 01:00 EDT -> Mar 10 01:00 EDT
        for (q_start, q_end) in [(d(2026, 3, 7), d(2026, 3, 10)), (d(2026, 3, 9), d(2026, 3, 10))] {
            let r = range_in_zone(
                "America/New_York",
                q_start,
                q_end,
                d(2026, 3, 1),
                "",
                [Ok(timed_utc_24h.clone())].into_iter(),
            )
            .unwrap();
            let mar9 = &r.day(d(2026, 3, 9)).unwrap().events;
            assert_eq!(mar9.len(), 2, "March 9 must include previous occurrence's final hour AND Mar 9 01:00 start");
            assert_eq!(mar9[0].id, "utc-05-05@2026-03-08");
            assert_eq!((mar9[0].start.date(), mar9[0].start.hour()), (d(2026, 3, 8), 0));
            assert_eq!((mar9[0].end.date(), mar9[0].end.hour()), (d(2026, 3, 9), 1));
            assert_eq!(mar9[1].id, "utc-05-05@2026-03-09");
            assert_eq!((mar9[1].start.date(), mar9[1].start.hour()), (d(2026, 3, 9), 1));
            assert_eq!((mar9[1].end.date(), mar9[1].end.hour()), (d(2026, 3, 10), 1));
        }
    }

    #[test]
    fn short_back_to_back_and_late_night_events_do_not_overlap_visually() {
        let utc = FixedOffset::east_opt(0).unwrap();
        let ev = |id: &str, s: &str, e: &str| {
            json!({
                "id": id,
                "subject": id,
                "start": {"dateTime": format!("2026-12-14T{s}:00Z")},
                "end": {"dateTime": format!("2026-12-14T{e}:00Z")}
            })
        };
        let events = vec![
            // Short 10-minute back-to-back events (within 28-min visual floor): must sit side-by-side
            ev("S1", "09:00", "09:10"),
            ev("S2", "09:10", "09:20"),
            // 30 minutes later: separate cluster, full width
            ev("S3", "09:40", "09:50"),
            // Near midnight: 23:30-23:45 and 23:50-23:59 both clamped inside 24h bottom, side-by-side
            ev("L1", "23:30", "23:45"),
            ev("L2", "23:50", "23:59"),
        ];
        let r = range_in(&utc, d(2026, 12, 14), d(2026, 12, 15), d(2026, 12, 14), "", events.into_iter().map(Ok)).unwrap();
        let grid = time_grid_layout(&r.days);
        let by_id = |id: &str| grid.blocks.iter().find(|b| b.id == id).unwrap().clone();
        let (s1, s2, s3, l1, l2) = (by_id("S1"), by_id("S2"), by_id("S3"), by_id("L1"), by_id("L2"));
        assert_eq!((s1.cols, s2.cols), (2, 2), "short back-to-back events must share columns, not stack vertically");
        assert_ne!(s1.col, s2.col);
        assert_eq!((s3.col, s3.cols, s3.span), (0, 1, 1));
        assert_eq!((l1.cols, l2.cols), (2, 2), "late-night clamped events must sit side-by-side");
        assert_ne!(l1.col, l2.col);
        assert!(l2.end_min <= 1440);
    }

    #[test]
    fn work_week_snaps_weekends_and_sync_window_note_detects_out_of_window_ranges() {
        let fri = d(2026, 12, 11);
        let sat = d(2026, 12, 12);
        let sun = d(2026, 12, 13);
        let mon = d(2026, 12, 14);
        assert_eq!(snap_work_week(sat), fri);
        assert_eq!(snap_work_week(sun), fri);
        assert_eq!(snap_work_week(fri), fri);
        assert_eq!(snap_work_week(mon), mon);
        assert_eq!(CalendarView::WorkWeek.step_day(fri, 1), mon);
        assert_eq!(CalendarView::WorkWeek.step_day(mon, -1), fri);
        assert_eq!(CalendarView::WorkWeek.step_day(sat, 1), mon);

        let today = d(2026, 12, 13);
        assert!(sync_window_note(today, d(2026, 12, 1), d(2027, 1, 1)).is_none());
        let far_future = sync_window_note(today, d(2030, 7, 1), d(2030, 8, 1)).unwrap();
        assert!(far_future.contains("Outside Outlook's synced window"));
        let partial = sync_window_note(today, d(2026, 8, 1), d(2026, 9, 1)).unwrap();
        assert!(partial.contains("Part of this range"));
    }

    #[test]
    fn event_block_contrast_meets_wcag_aa_for_all_calendar_colors_category_presets_and_custom_hex() {
        fn srgb_channel(c: u8) -> f64 {
            let v = c as f64 / 255.0;
            if v <= 0.04045 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) }
        }
        fn luminance((r, g, b): (u8, u8, u8)) -> f64 {
            0.2126 * srgb_channel(r) + 0.7152 * srgb_channel(g) + 0.0722 * srgb_channel(b)
        }
        fn contrast(a: (u8, u8, u8), b: (u8, u8, u8)) -> f64 {
            let (l1, l2) = (luminance(a), luminance(b));
            let (hi, lo) = if l1 > l2 { (l1, l2) } else { (l2, l1) };
            (hi + 0.05) / (lo + 0.05)
        }
        // Slint `tint.transparentize(t)` composites `tint` with `alpha = 1 - t` over `base`.
        fn composite(base: (u8, u8, u8), tint: (u8, u8, u8), transparentize: f64) -> (u8, u8, u8) {
            let a = 1.0 - transparentize;
            let mix = |b: u8, f: u8| ((f as f64) * a + (b as f64) * (1.0 - a)).round().clamp(0.0, 255.0) as u8;
            (mix(base.0, tint.0), mix(base.1, tint.1), mix(base.2, tint.2))
        }

        // Exact desktop.slint Colors palette (from f2a4977 high-contrast palette).
        let dark_paper = (0x17, 0x16, 0x1c);
        let dark_ink = (0xf8, 0xf6, 0xfc);
        let dark_body = (0xe0, 0xdc, 0xe8);
        let dark_chip = (0x40, 0x36, 0x6a);
        let dark_hover = (0x3c, 0x36, 0x47);
        let dark_accent = (0xb3, 0xa2, 0xff);
        let dark_chip_ink = (0xeb, 0xe5, 0xff);

        let light_paper = (0xff, 0xff, 0xff);
        let light_ink = (0x0a, 0x09, 0x0d);
        let light_body = (0x2c, 0x2a, 0x31);
        let light_chip = (0xdd, 0xd4, 0xff);
        let light_hover = (0xdf, 0xd9, 0xee);
        let light_accent = (0x2a, 0x00, 0xe0);
        let light_chip_ink = (0x22, 0x12, 0x7a);

        // Built-in named calendar colors + all 25 category presets + custom light/dark hexColors.
        let mut swatches: Vec<(String, (u8, u8, u8))> = vec![];
        for name in [
            "lightBlue", "lightGreen", "lightOrange", "lightGray", "lightYellow",
            "lightTeal", "lightPink", "lightBrown", "lightRed",
        ] {
            swatches.push((format!("cal:{name}"), color(name, "").unwrap()));
        }
        for p in crate::categories::PRESETS {
            swatches.push((format!("cat:{}:{}", p.code, p.label), p.rgb));
        }
        for hex_str in ["#ffffff", "#ffff00", "#fff8b0", "#e6ffe6", "#000000", "#111111"] {
            swatches.push((format!("hex:{hex_str}"), color("auto", hex_str).unwrap()));
        }

        // Exact desktop.slint wash factors: dark normal 0.80 / hover 0.75 / picked 0.70,
        // light normal 0.86 / hover 0.82 / picked 0.76, always composited over Colors.paper.
        for (label, rgb) in &swatches {
            for (state, t) in [("normal", 0.80), ("hover", 0.75), ("picked", 0.70)] {
                let bg = composite(dark_paper, *rgb, t);
                let c_ink = contrast(dark_ink, bg);
                let c_body = contrast(dark_body, bg);
                assert!(c_ink >= 4.5, "dark {state} ink contrast for {label}: {c_ink:.2}");
                assert!(c_body >= 4.5, "dark {state} body contrast for {label}: {c_body:.2}");
            }
            for (state, t) in [("normal", 0.86), ("hover", 0.82), ("picked", 0.76)] {
                let bg = composite(light_paper, *rgb, t);
                let c_ink = contrast(light_ink, bg);
                let c_body = contrast(light_body, bg);
                assert!(c_ink >= 4.5, "light {state} ink contrast for {label}: {c_ink:.2}");
                assert!(c_body >= 4.5, "light {state} body contrast for {label}: {c_body:.2}");
            }
        }
        // Untinted event states (chip / hover / picked accent wash)
        for (name, fg, bg) in [
            ("dark chip/chip-ink", dark_chip_ink, dark_chip),
            ("dark chip/body", dark_body, dark_chip),
            ("dark hover/chip-ink", dark_chip_ink, dark_hover),
            ("dark hover/body", dark_body, dark_hover),
            ("dark picked/chip-ink", dark_chip_ink, composite(dark_paper, dark_accent, 0.70)),
            ("dark picked/body", dark_body, composite(dark_paper, dark_accent, 0.70)),
            ("light chip/chip-ink", light_chip_ink, light_chip),
            ("light chip/body", light_body, light_chip),
            ("light hover/chip-ink", light_chip_ink, light_hover),
            ("light hover/body", light_body, light_hover),
            ("light picked/chip-ink", light_chip_ink, composite(light_paper, light_accent, 0.76)),
            ("light picked/body", light_body, composite(light_paper, light_accent, 0.76)),
        ] {
            let ratio = contrast(fg, bg);
            assert!(ratio >= 4.5, "{name} contrast {ratio:.2} < 4.5");
        }
    }
}
