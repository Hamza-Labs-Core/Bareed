//! The times a meeting could take over the coming days, and how each fits
//! everyone's calendar. A meeting that repeats is tried on all its days.
use super::availability::Window;
use crate::{i18n::tr, store::val, zones, Result};
use chrono::{DateTime, Datelike, Duration, NaiveDate, Utc, Weekday};
use serde_json::{json, Value};

/// How far the search may reach. Microsoft answers for up to 62 days at once.
pub const REACH: [(&str, i64); 5] = [("0", 0), ("1", 1), ("3", 3), ("7", 7), ("14", 14)];
const MAX_DAYS: i64 = 60;
/// How far ahead the dates of a repeating meeting are compared, and how many
/// of them at most. What lies beyond is said, never taken for free.
const HORIZON: i64 = 366;
pub const MAX_REPEATS: usize = 370;
const MAX_SLOTS: usize = 700;
/// The candidates of a search that names no days, as before: nine half hours.
const NEAR: usize = 9;

fn at(v: &Value, key: &str) -> Option<DateTime<Utc>> {
    v[key].as_str()?.parse().ok()
}

/// One candidate: the window of the meeting itself, and of each repeat.
#[derive(Clone)]
pub struct Candidate {
    pub window: Window,
    pub repeats: Vec<Window>,
}

/// What the search asks: the first window, and the ones after it.
pub struct Search {
    pub candidates: Vec<Candidate>,
}
impl Search {
    /// Reads the request of the form. `days` is how many days to look at,
    /// `workStart` and `workEnd` the hours to keep to on them, `zone` whose
    /// clock they are on, and `occurrences` the later days of a series.
    pub fn parse(b: &Value) -> Result<Self> {
        let first = Window::parse(b)?;
        let repeats = Self::repeats(b)?;
        let days = b["days"].as_i64().unwrap_or(0).clamp(0, 14);
        let mut starts: Vec<DateTime<Utc>> = if days == 0 {
            (0..NEAR).map(|i| first.shifted(i).start).collect()
        } else {
            Self::within(b, first, days)?
        };
        if !repeats.is_empty() {
            // On another day the meeting would no longer follow its rule.
            let zone = named(b);
            let day = |t: DateTime<Utc>| zones::wall_clock(t, &zone).map(|w| w.date());
            starts.retain(|s| day(*s) == day(first.start));
        }
        let candidates = starts
            .into_iter()
            .take(MAX_SLOTS)
            .map(|start| {
                let by = start - first.start;
                let moved = |w: &Window| Window {
                    start: w.start + by,
                    end: w.end + by,
                };
                Candidate {
                    window: moved(&first),
                    repeats: repeats.iter().map(moved).collect(),
                }
            })
            .collect::<Vec<_>>();
        if candidates.is_empty() {
            return Err(tr("No time fits those days and hours.").into());
        }
        Ok(Self { candidates })
    }
    /// The time as entered, with the later days of its series: what a room is
    /// checked for just before it is booked.
    pub fn exact(b: &Value) -> Result<Self> {
        let repeats = Self::repeats(b)?;
        let window = Window::parse(b)?;
        Ok(Self {
            candidates: vec![Candidate { window, repeats }],
        })
    }
    fn repeats(b: &Value) -> Result<Vec<Window>> {
        b["occurrences"]
            .as_array()
            .into_iter()
            .flatten()
            .take(MAX_REPEATS)
            .map(Window::parse)
            .collect()
    }
    fn within(b: &Value, first: Window, days: i64) -> Result<Vec<DateTime<Utc>>> {
        let bad = || tr("Check the event's dates.");
        let zone = named(b);
        let day = zones::wall_clock(first.start, &zone)
            .ok_or_else(bad)?
            .date();
        let hours = b["workEnd"].as_i64().zip(b["workStart"].as_i64());
        let (to, from) = hours
            .filter(|(to, from)| (0..24).contains(from) && *to <= 24 && to > from)
            .unwrap_or((24, 0));
        let length = first.end - first.start;
        let mut out = vec![];
        for n in 0..days {
            let day = day.checked_add_signed(Duration::days(n)).ok_or_else(bad)?;
            // Kept to working hours, it keeps to working days too.
            if hours.is_some() && days > 1 && !works(b, day) {
                continue;
            }
            let hour = |h: i64| -> Option<DateTime<Utc>> {
                let midnight = day.and_hms_opt(0, 0, 0)?;
                zones::instant(midnight + Duration::hours(h), &zone)
            };
            let (Some(open), Some(close)) = (hour(from), hour(to)) else {
                continue;
            };
            let mut start = open;
            while start + length <= close {
                // Nothing is suggested before the time that was entered.
                if start >= first.start {
                    out.push(start);
                }
                start += Duration::minutes(30);
            }
        }
        Ok(out)
    }
    /// The times to ask for, each no longer than Microsoft answers at once.
    pub fn spans(&self) -> Vec<Window> {
        let mut days: Vec<Window> = vec![];
        let mut all: Vec<Window> = self
            .candidates
            .iter()
            .flat_map(|c| std::iter::once(c.window).chain(c.repeats.iter().copied()))
            .collect();
        all.sort_by_key(|w| w.start);
        for w in all {
            match days.last_mut() {
                Some(last) if w.end - last.start <= Duration::days(MAX_DAYS) => {
                    last.end = last.end.max(w.end)
                }
                _ => days.push(w),
            }
        }
        days
    }
}
fn named(b: &Value) -> String {
    let zone = val(b, "/zone");
    if zones::zone(&zone).is_some() {
        zone
    } else {
        "UTC".into()
    }
}
fn works(b: &Value, day: NaiveDate) -> bool {
    let rest: Vec<_> = b["restDays"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    let code = super::recurrence::code(day.weekday());
    if rest.is_empty() {
        !matches!(day.weekday(), Weekday::Sat | Weekday::Sun)
    } else {
        !rest.contains(&code)
    }
}

/// What everyone's calendar said for one of the spans.
pub struct Answer {
    pub span: Window,
    pub results: Vec<Value>,
}
impl Answer {
    /// How many five-minute steps into the span the window starts.
    fn steps(&self, w: Window) -> Option<usize> {
        let offset = (w.start - self.span.start).num_minutes();
        (offset >= 0 && offset % 5 == 0 && w.end <= self.span.end).then_some((offset / 5) as usize)
    }
    fn state(&self, w: Window, address: &str) -> &'static str {
        self.steps(w)
            .map_or("unknown", |from| w.state_from(&self.results, address, from))
    }
}
/// What the calendar of `address` says of the candidate's own time: free,
/// tentative, busy, oof, workingElsewhere or unknown.
pub fn kind(c: &Candidate, answers: &[Answer], address: &str) -> &'static str {
    answers
        .iter()
        .find_map(|a| {
            let from = a.steps(c.window)?;
            Some(c.window.kind_from(&a.results, address, from))
        })
        .unwrap_or("unknown")
}
/// How the candidate fits `address`, and on how many days of it they are busy.
/// A day nothing is known of makes it unknown, never free.
pub fn state(c: &Candidate, answers: &[Answer], address: &str) -> (&'static str, usize) {
    let one = |w: Window| {
        answers
            .iter()
            .find(|a| a.span.start <= w.start && w.end <= a.span.end)
            .map_or("unknown", |a| a.state(w, address))
    };
    let states: Vec<_> = std::iter::once(c.window)
        .chain(c.repeats.iter().copied())
        .map(one)
        .collect();
    let busy = states.iter().filter(|s| **s == "busy").count();
    let state = if busy > 0 {
        "busy"
    } else if states.iter().all(|s| *s == "free") {
        "free"
    } else {
        "unknown"
    };
    (state, busy)
}

/// The later days of the series the form describes, for the search.
pub fn occurrences(event: &Value) -> Vec<Value> {
    compared(event).0
}
/// The last date that is compared of a series that goes on after it, or none
/// when every date is.
pub fn checked_until(event: &Value) -> Option<NaiveDate> {
    compared(event).1
}
fn compared(event: &Value) -> (Vec<Value>, Option<NaiveDate>) {
    if !event["recurrence"].is_object() {
        return (vec![], None);
    }
    let (Some(start), Some(end)) = (at(event, "start"), at(event, "end")) else {
        return (vec![], None);
    };
    let utc = |t: DateTime<Utc>| json!({"dateTime":t.format("%Y-%m-%dT%H:%M:%S").to_string(),"timeZone":"UTC"});
    let mut series = json!({"id":"series","start":utc(start),"end":utc(end),"isAllDay":false,
        "recurrence":event["recurrence"]});
    let zone = &mut series["recurrence"]["range"]["recurrenceTimeZone"];
    if zone.is_null() {
        // The hour stays the same where the meeting is when the clocks change.
        *zone = event["startZone"].clone();
    }
    let zone = val(&series, "/recurrence/range/recurrenceTimeZone");
    let Some(series) = super::event_in(&Utc, series) else {
        return (vec![], None);
    };
    let day = start.date_naive();
    let until = day + Duration::days(HORIZON);
    let mut dates: Vec<_> = super::expand_recurrence_in(&Utc, &series, day, until)
        .into_iter()
        .map(|e| (e.start.and_utc(), e.end.and_utc()))
        .filter(|(from, _)| *from > start)
        .collect();
    let range = &event["recurrence"]["range"];
    let beyond = match val(range, "/type").as_str() {
        "numbered" => range["numberOfOccurrences"]
            .as_u64()
            .is_none_or(|all| all > dates.len() as u64 + 1),
        "endDate" => val(range, "/endDate")
            .parse::<NaiveDate>()
            .map_or(true, |last| last >= until),
        _ => true,
    };
    let more = beyond || dates.len() > MAX_REPEATS;
    dates.truncate(MAX_REPEATS);
    let last = dates.last().map_or(start, |(from, _)| *from);
    let last = zones::wall_clock(last, &zone).map_or(last.date_naive(), |wall| wall.date());
    let dates = dates
        .iter()
        .map(|(from, to)| json!({"start":from.to_rfc3339(),"end":to.to_rfc3339()}))
        .collect();
    (dates, more.then_some(last))
}
