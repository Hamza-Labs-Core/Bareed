//! The repeat rules the event form offers, the same rules as iCalendar writes
//! them (RFC 5545), and what changing a part of a series makes of them.
use super::{editor::Boundary, nth_weekdays_of_month, parse_weekday, recurrence_rule};
use crate::{i18n::tr, store::val, zones, Result};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc, Weekday};
use serde_json::{json, Value};

/// The days of a week as iCalendar and as Microsoft name them.
pub const DAYS: [(&str, &str); 7] = [
    ("MO", "monday"),
    ("TU", "tuesday"),
    ("WE", "wednesday"),
    ("TH", "thursday"),
    ("FR", "friday"),
    ("SA", "saturday"),
    ("SU", "sunday"),
];
/// Where in a month a monthly or yearly event falls: on its date, or on one
/// of the picked weekdays.
pub const PLACES: [(&str, &str); 6] = [
    ("date", "On the same date"),
    ("first", "On the first picked weekday"),
    ("second", "On the second picked weekday"),
    ("third", "On the third picked weekday"),
    ("fourth", "On the fourth picked weekday"),
    ("last", "On the last picked weekday"),
];

/// The iCalendar name of a weekday.
pub fn code(day: Weekday) -> &'static str {
    DAYS[day.num_days_from_monday() as usize].0
}
/// `MO,WE` as Microsoft lists the days.
fn picked(days: &str) -> Vec<&'static str> {
    let chosen: Vec<_> = days.split(',').map(str::trim).collect();
    DAYS.iter()
        .filter(|(short, _)| chosen.contains(short))
        .map(|(_, name)| *name)
        .collect()
}
/// The days a rule names, as `MO,WE`.
pub fn picked_days(rule: &Value) -> String {
    let names = rule["pattern"]["daysOfWeek"].as_array();
    let days: Vec<_> = names
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str().and_then(parse_weekday))
        .map(code)
        .collect();
    days.join(",")
}

/// A repeat rule from the form: `days` are the picked weekdays (`MO,WE`) and
/// `place` one of `PLACES`. Without days it is the weekday of `day`.
pub fn rule(
    choice: &str,
    every: &str,
    day: NaiveDate,
    until: &str,
    days: &str,
    place: &str,
) -> Result<Value> {
    let mut rule = recurrence_rule(choice, every, day, until)?;
    let mut names = picked(days);
    if names.is_empty() {
        names = picked(code(day.weekday()));
    }
    let interval = rule["pattern"]["interval"].clone();
    match choice {
        "Weekly" => rule["pattern"]["daysOfWeek"] = json!(names),
        "Monthly" | "Yearly" if !matches!(place, "" | "date") => {
            if !PLACES.iter().any(|(key, _)| *key == place) {
                return Err(tr("Choose a repeat schedule.").into());
            }
            let mut pattern = json!({"type":"relativeMonthly","interval":interval,"daysOfWeek":names,"index":place});
            if choice == "Yearly" {
                pattern["type"] = json!("relativeYearly");
                pattern["month"] = json!(day.month());
            }
            rule["pattern"] = pattern;
        }
        _ => {}
    }
    Ok(rule)
}

fn falls_on(pattern: &Value, day: NaiveDate) -> bool {
    let days: Vec<Weekday> = pattern["daysOfWeek"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|d| d.as_str().and_then(parse_weekday))
        .collect();
    let nth = || {
        nth_weekdays_of_month(day.year(), day.month(), &days, &val(pattern, "/index")) == Some(day)
    };
    match val(pattern, "/type").as_str() {
        "weekly" => days.is_empty() || days.contains(&day.weekday()),
        "relativeMonthly" => nth(),
        "relativeYearly" => {
            pattern["month"]
                .as_u64()
                .is_none_or(|m| m == u64::from(day.month()))
                && nth()
        }
        _ => true,
    }
}
/// The first day on or after `day` the rule names, which is when the series
/// starts: a meeting on the last Friday entered on a Monday starts on a Friday.
pub fn first_day(rule: &Value, day: NaiveDate) -> Option<NaiveDate> {
    (0..=800)
        .filter_map(|n| day.checked_add_signed(Duration::days(n)))
        .find(|d| falls_on(&rule["pattern"], *d))
}
/// `at`, `days` later on the clock of `zone`, so a change of the clocks in
/// between leaves the hour alone.
pub fn later(at: &str, zone: &str, days: i64, all_day: bool) -> Option<String> {
    let at = DateTime::parse_from_rfc3339(at).ok()?;
    let by = Duration::days(days);
    if all_day {
        return Some(at.checked_add_signed(by)?.to_rfc3339());
    }
    let wall = zones::wall_clock(at.with_timezone(&Utc), zone)?.checked_add_signed(by)?;
    let moved = Boundary {
        wall,
        zone: zone.into(),
    };
    Some(moved.instant()?.to_rfc3339())
}

/// The rule as the value of an iCalendar `RRULE`; none when it has no such
/// form. `zone` is the time zone of the start, empty for an all-day series.
pub fn rrule(recurrence: &Value, all_day: bool, zone: &str) -> Option<String> {
    let (pattern, range) = (&recurrence["pattern"], &recurrence["range"]);
    let days = picked_days(recurrence);
    let place = || {
        Some(match val(pattern, "/index").as_str() {
            "first" | "" => 1,
            "second" => 2,
            "third" => 3,
            "fourth" => 4,
            "last" => -1,
            _ => return None,
        })
    };
    let relative = || -> Option<String> {
        let n = place()?;
        if days.is_empty() {
            return None;
        }
        Some(if days.contains(',') {
            format!("BYDAY={days};BYSETPOS={n}")
        } else {
            format!("BYDAY={n}{days}")
        })
    };
    let number = |key: &str| pattern[key].as_u64().filter(|n| (1..=31).contains(n));
    let mut parts = match val(pattern, "/type").as_str() {
        "daily" => vec!["FREQ=DAILY".to_owned()],
        "weekly" => {
            let mut parts = vec!["FREQ=WEEKLY".to_owned()];
            if !days.is_empty() {
                parts.push(format!("BYDAY={days}"));
            }
            let first = parse_weekday(&val(pattern, "/firstDayOfWeek")).unwrap_or(Weekday::Sun);
            parts.push(format!("WKST={}", code(first)));
            parts
        }
        "absoluteMonthly" => vec![
            "FREQ=MONTHLY".into(),
            format!("BYMONTHDAY={}", number("dayOfMonth")?),
        ],
        "relativeMonthly" => vec!["FREQ=MONTHLY".into(), relative()?],
        "absoluteYearly" => vec![
            "FREQ=YEARLY".into(),
            format!("BYMONTH={}", number("month").filter(|m| *m <= 12)?),
            format!("BYMONTHDAY={}", number("dayOfMonth")?),
        ],
        "relativeYearly" => vec![
            "FREQ=YEARLY".into(),
            format!("BYMONTH={}", number("month").filter(|m| *m <= 12)?),
            relative()?,
        ],
        _ => return None,
    };
    let interval = pattern["interval"].as_u64().unwrap_or(1).max(1);
    if interval > 1 {
        parts.insert(1, format!("INTERVAL={interval}"));
    }
    match val(range, "/type").as_str() {
        "numbered" => parts.push(format!(
            "COUNT={}",
            range["numberOfOccurrences"].as_u64()?.max(1)
        )),
        "endDate" => {
            let last = val(range, "/endDate").parse::<NaiveDate>().ok()?;
            parts.push(if all_day {
                format!("UNTIL={}", last.format("%Y%m%d"))
            } else {
                // The end of that day where the series is, written in UTC.
                let named = if zone.is_empty() { "UTC" } else { zone };
                let end = zones::instant(last.and_hms_opt(23, 59, 59)?, named)?;
                format!("UNTIL={}", end.format("%Y%m%dT%H%M%SZ"))
            });
        }
        _ => {}
    }
    Some(parts.join(";"))
}

/// The rule of a series that stops before `day`; none when nothing is left.
pub fn ended_before(recurrence: &Value, day: NaiveDate) -> Option<Value> {
    let last = day.pred_opt()?;
    let start = val(recurrence, "/range/startDate")
        .parse::<NaiveDate>()
        .ok();
    if start.is_some_and(|start| start > last) {
        return None;
    }
    let mut out = recurrence.clone();
    if let Some(range) = out["range"].as_object_mut() {
        range.remove("numberOfOccurrences");
        range.insert("type".into(), json!("endDate"));
        range.insert("endDate".into(), json!(last.to_string()));
    }
    Some(out)
}
/// The rule of the rest of a series from `day`, after `done` of its events.
pub fn continued_from(recurrence: &Value, day: NaiveDate, done: u64) -> Value {
    let mut out = recurrence.clone();
    out["range"]["startDate"] = json!(day.to_string());
    if out["range"]["type"] == "numbered" {
        let all = out["range"]["numberOfOccurrences"].as_u64().unwrap_or(1);
        out["range"]["numberOfOccurrences"] = json!(all.saturating_sub(done).max(1));
    }
    out
}

/// A moment as Bareed keeps it. Microsoft writes the original start as one
/// string, in UTC.
pub fn moment(at: &Value) -> Value {
    match at.as_str() {
        Some(text) => json!({"dateTime":text.trim_end_matches('Z'),"timeZone":"UTC"}),
        None => at.clone(),
    }
}
/// When the series has an occurrence, wherever that was moved to since.
pub fn original_start(occurrence: &Value) -> Value {
    if occurrence["originalStart"].is_null() {
        occurrence["start"].clone()
    } else {
        moment(&occurrence["originalStart"])
    }
}
/// The start and end an occurrence has in its series, when it was moved from
/// there. The rest of a series goes on from its own place, not from where one
/// of its events was moved to.
pub fn unmoved(series: &Value, occurrence: &Value) -> Option<(Value, Value)> {
    let all_day = series["isAllDay"] == true;
    let event = |start: &Value, end: &Value| {
        super::event_in(&Utc, json!({"isAllDay":all_day,"start":start,"end":end}))
    };
    let (own, now) = (original_start(occurrence), moment(&occurrence["start"]));
    let own = event(&own, &own)?;
    if own.start == event(&now, &now)?.start {
        return None;
    }
    let whole = event(&series["start"], &series["end"])?;
    let zone = if all_day {
        series["start"]["timeZone"].clone()
    } else {
        json!("UTC")
    };
    let write = |at: chrono::NaiveDateTime| json!({"dateTime":at.format("%Y-%m-%dT%H:%M:%S").to_string(),"timeZone":zone});
    Some((
        write(own.start),
        write(own.start + (whole.end - whole.start)),
    ))
}

/// How many events of the series come before `occurrence`, by its place in
/// the series and not by where it was moved to.
pub fn before(series: &Value, occurrence: &Value) -> u64 {
    let start = original_start(occurrence);
    let one = json!({"isAllDay":series["isAllDay"],"start":start,"end":start});
    let moment = |v: &Value| super::event_in(&Utc, v.clone());
    let (Some(first), Some(one)) = (moment(series), moment(&one)) else {
        return 0;
    };
    let until = one.start.date() + Duration::days(1);
    super::expand_recurrence_in(&Utc, &first, first.start.date(), until)
        .iter()
        .filter(|e| e.start < one.start)
        .count() as u64
}

/// The day of a series an occurrence stands for, on the clock of the series.
pub fn occurrence_day(series: &Value, occurrence: &Value) -> Option<NaiveDate> {
    let at = if occurrence["originalStart"].is_null() {
        &occurrence["start"]
    } else {
        &occurrence["originalStart"]
    };
    // Microsoft writes the original start as one string, in UTC.
    let (text, zone) = match at.as_str() {
        Some(text) => (text.to_owned(), "UTC".to_owned()),
        None => (val(at, "/dateTime"), val(at, "/timeZone")),
    };
    let day = text.get(..10)?.parse::<NaiveDate>().ok()?;
    if series["isAllDay"] == true || occurrence["isAllDay"] == true {
        return Some(day);
    }
    let wall = chrono::NaiveDateTime::parse_from_str(text.get(..19)?, "%Y-%m-%dT%H:%M:%S").ok()?;
    let zone = if zone.is_empty() { "UTC" } else { &zone };
    let series_zone = super::recurrence_tz_name(series).unwrap_or_else(|| zone.to_owned());
    Some(zones::wall_clock(zones::instant(wall, zone)?, &series_zone)?.date())
}

/// What stands for an occurrence taken out of its series: the calendar shows
/// nothing in its place.
pub fn taken_out(occurrence: &Value) -> Value {
    let mut out = occurrence.clone();
    if out["originalStart"].is_null() {
        out["originalStart"] = occurrence["start"].clone();
    }
    if let Some(fields) = out.as_object_mut() {
        for field in [super::EXPANDED_MARKER, "attendees", "body", "unclear"] {
            fields.remove(field);
        }
    }
    out["type"] = json!("exception");
    out["recurrence"] = Value::Null;
    out["isCancelled"] = json!(true);
    out["isReminderOn"] = json!(false);
    out
}
