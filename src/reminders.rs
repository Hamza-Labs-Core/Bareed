//! Event reminders. The schedule is pure data worked out from stored events;
//! a background thread wakes when the next reminder is due or calendar data
//! changes, raises the notification and only then records it, so a restart
//! never loses a reminder and at worst shows one twice.
use crate::{calendar, store::val, Result};
use chrono::{DateTime, Duration, Local, TimeZone, Utc};
use serde_json::Value;
use std::collections::HashSet;

/// One event's reminder.
#[derive(Clone, Debug, PartialEq)]
pub struct Due {
    /// Names this reminder: account, event, start and lead time. Moving the
    /// event or changing its reminder makes a new one. A timed event's start
    /// is its UTC instant; an all-day event's is its written date, so a time
    /// zone change never makes it a new reminder.
    pub key: String,
    pub account: String,
    pub at: DateTime<Utc>,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub subject: String,
    pub location: String,
    pub all_day: bool,
}
/// The reminder an event asks for. Times Graph keeps as instants are used as
/// they are; all-day events (and times in a zone Bareed can't read) start at
/// that wall-clock time in `tz`. None when the reminder is off, the event is
/// cancelled or declined.
pub fn reminder<Tz: TimeZone>(tz: &Tz, account: &str, v: &Value) -> Option<Due> {
    if v["isReminderOn"] != true || v["isCancelled"] == true || val(v, "/responseStatus/response") == "declined" {
        return None;
    }
    let minutes = v["reminderMinutesBeforeStart"].as_i64().unwrap_or(0).clamp(0, 60 * 24 * 365);
    let (start, end) = calendar::instants(tz, v)?;
    let all_day = v["isAllDay"] == true;
    let when = if all_day {
        val(v, "/start/dateTime").chars().take(10).collect()
    } else {
        start.to_rfc3339()
    };
    Some(Due {
        key: format!("{account}\u{1f}{}\u{1f}{when}\u{1f}{minutes}", val(v, "/id")),
        account: account.to_owned(),
        at: start - Duration::minutes(minutes),
        start,
        end,
        subject: val(v, "/subject"),
        location: val(v, "/location/displayName"),
        all_day,
    })
}
/// The reminders of one account's events. Calendars switched off in the
/// calendar list never remind, as in Outlook.
pub fn account_reminders<Tz: TimeZone>(tz: &Tz, account: &str, events: &[Value], hidden: &HashSet<String>) -> Vec<Due> {
    events
        .iter()
        .filter(|e| !hidden.contains(&val(e, "/calendarId")))
        .filter_map(|e| reminder(tz, account, e))
        .collect()
}
/// How long after its start an event without a duration still gets a reminder.
const GRACE_MINUTES: i64 = 15;
/// The reminders to show now: due, not shown before, and for an event that
/// has not finished yet (a reminder missed while Bareed was closed still
/// shows while the meeting runs, as in Outlook).
pub fn to_fire<'a>(all: &'a [Due], shown: &HashSet<String>, now: DateTime<Utc>) -> Vec<&'a Due> {
    let mut due: Vec<&Due> = all
        .iter()
        .filter(|d| d.at <= now && now < d.end.max(d.start + Duration::minutes(GRACE_MINUTES)) && !shown.contains(&d.key))
        .collect();
    due.sort_by_key(|d| d.at);
    due.dedup_by(|a, b| a.key == b.key);
    due
}
/// When the next reminder after `now` is due.
pub fn next_due(all: &[Due], shown: &HashSet<String>, now: DateTime<Utc>) -> Option<DateTime<Utc>> {
    all.iter().filter(|d| d.at > now && !shown.contains(&d.key)).map(|d| d.at).min()
}
/// Notification title and text.
pub fn text<Tz: TimeZone>(tz: &Tz, d: &Due, now: DateTime<Utc>) -> (String, String)
where
    Tz::Offset: std::fmt::Display,
{
    let subject = if d.subject.trim().is_empty() { "(No title)" } else { d.subject.trim() };
    let local = d.start.with_timezone(tz);
    let when = if d.all_day {
        format!("All day, {}", local.format("%a %b %-d"))
    } else {
        let left = (d.start - now).num_minutes();
        let relative = match left {
            l if l <= 0 && now < d.end => "now".to_owned(),
            l if l <= 0 => "started".to_owned(),
            1 => "in 1 minute".to_owned(),
            l if l < 60 => format!("in {l} minutes"),
            l if l < 120 => "in 1 hour".to_owned(),
            l if l < 1440 => format!("in {} hours", l / 60),
            _ => local.format("%a %b %-d").to_string(),
        };
        format!("{} ({relative})", local.format("%H:%M"))
    };
    let text = if d.location.trim().is_empty() { when } else { format!("{when} · {}", d.location.trim()) };
    (format!("Reminder: {subject}"), text)
}

/// Every reminder in the profile: each mailbox's calendar and the local one.
/// An account whose events or calendar choices can't be read is left out
/// this round rather than reminding for calendars the user switched off.
fn schedule(store: &crate::store::Store) -> Result<Vec<Due>> {
    let mut accounts: Vec<String> = store.accounts()?.into_iter().map(|a| a.id).collect();
    accounts.push(calendar::LOCAL.to_owned());
    let mut all = vec![];
    for account in accounts {
        let (Ok(events), Ok(hidden)) = (store.events(&account), store.hidden_calendars(&account)) else {
            continue;
        };
        all.extend(account_reminders(&Local, &account, &events, &hidden));
    }
    Ok(all)
}
/// How long the clock sleeps at most: a clock or time zone change is noticed
/// within this time. Calendar changes wake it at once.
const IDLE: std::time::Duration = std::time::Duration::from_secs(60);
/// How soon a reminder the system refused to show is tried again.
const RETRY: std::time::Duration = std::time::Duration::from_secs(2);
/// How often shown-reminder records of finished events are cleaned up.
const CLEANUP: std::time::Duration = std::time::Duration::from_secs(3600);

/// The running reminder clock. Stopping it (or dropping it) ends the thread.
pub struct Clock {
    store: std::sync::Arc<crate::store::Store>,
    thread: Option<std::thread::JoinHandle<()>>,
}
impl Clock {
    pub fn stop(mut self) {
        self.halt();
    }
    fn halt(&mut self) {
        self.store.calendar.close();
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}
impl Drop for Clock {
    fn drop(&mut self) {
        self.halt();
    }
}
/// Runs the reminder clock on its own thread. `show` gets each reminder's
/// title and text and returns whether the notification was handed to the
/// system; a reminder is recorded as shown only then. `show` runs on the
/// clock's thread, never on the UI thread.
pub fn spawn(store: std::sync::Arc<crate::store::Store>, show: impl Fn(&str, &str) -> bool + Send + 'static) -> Clock {
    let shared = store.clone();
    let thread = std::thread::spawn(move || {
        let store = shared;
        let mut seen = None;
        let mut all: Vec<Due> = vec![];
        let mut rescan_at = std::time::Instant::now();
        // Cleanup runs at startup, then on an elapsed interval.
        let mut cleanup_at = std::time::Instant::now();
        // Shown reminders, read once per account and kept up to date here.
        let mut shown: HashSet<String> = HashSet::new();
        let mut loaded: HashSet<String> = HashSet::new();
        loop {
            let change = store.calendar.current();
            if seen != Some(change) || std::time::Instant::now() >= rescan_at {
                // A failed read is tried again shortly; the old schedule stays.
                rescan_at = std::time::Instant::now() + if let Ok(fresh) = schedule(&store) {
                    all = fresh;
                    IDLE * 5
                } else {
                    IDLE / 2
                };
                seen = Some(change);
            }
            let now = Utc::now();
            if std::time::Instant::now() >= cleanup_at {
                if store.forget_reminded(now - Duration::days(2)).is_ok() {
                    // Re-read the trimmed history so the cache doesn't grow.
                    shown.clear();
                    loaded.clear();
                }
                cleanup_at = std::time::Instant::now() + CLEANUP;
            }
            for d in &all {
                if !loaded.contains(&d.account) {
                    // An account whose history can't be read is skipped: an
                    // empty history would show every past reminder again.
                    if let Ok(history) = store.reminded(&d.account) {
                        shown.extend(history);
                        loaded.insert(d.account.clone());
                    }
                }
            }
            let ready: Vec<Due> = all.iter().filter(|d| loaded.contains(&d.account)).cloned().collect();
            let mut refused = false;
            for d in to_fire(&ready, &shown, now) {
                let (title, text) = text(&Local, d, now);
                if show(&title, &text) {
                    // Recorded after showing: a crash in between shows it again
                    // after a restart instead of losing it.
                    let _ = store.mark_reminded(&d.account, &d.key, d.end);
                    shown.insert(d.key.clone());
                } else {
                    refused = true;
                }
            }
            let next = next_due(&ready, &shown, now)
                .map(|n| (n - Utc::now()).to_std().unwrap_or_default())
                .unwrap_or(IDLE);
            let mut wait = next.min(IDLE).min(rescan_at.saturating_duration_since(std::time::Instant::now()));
            if refused || loaded.len() < all.iter().map(|d| &d.account).collect::<HashSet<_>>().len() {
                wait = wait.min(RETRY);
            }
            let (_, closed) = store.calendar.wait(change, wait.max(std::time::Duration::from_millis(50)));
            if closed {
                break;
            }
        }
    });
    Clock { store, thread: Some(thread) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::FixedOffset;
    use serde_json::json;

    fn at(s: &str) -> DateTime<Utc> {
        DateTime::parse_from_rfc3339(s).unwrap().with_timezone(&Utc)
    }
    fn event(id: &str, start: &str, end: &str, minutes: Option<i64>) -> Value {
        let mut v = json!({"id":id,"subject":"Review","location":{"displayName":"Room 5"},
            "start":{"dateTime":start,"timeZone":"UTC"},"end":{"dateTime":end,"timeZone":"UTC"}});
        if let Some(m) = minutes {
            v["isReminderOn"] = json!(true);
            v["reminderMinutesBeforeStart"] = json!(m);
        }
        v
    }

    #[test]
    fn reminders_fall_due_the_set_time_before_the_start() {
        let utc = FixedOffset::east_opt(0).unwrap();
        let d = reminder(&utc, "a", &event("e1", "2026-12-14T09:00:00.0000000", "2026-12-14T10:00:00.0000000", Some(15))).unwrap();
        assert_eq!((d.at, d.start, d.end), (at("2026-12-14T08:45:00Z"), at("2026-12-14T09:00:00Z"), at("2026-12-14T10:00:00Z")));
        let zero = reminder(&utc, "a", &event("e1", "2026-12-14T09:00:00", "2026-12-14T10:00:00", Some(0))).unwrap();
        assert_eq!(zero.at, zero.start);
        // Off, missing, cancelled or declined: no reminder.
        assert!(reminder(&utc, "a", &event("e1", "2026-12-14T09:00:00", "2026-12-14T10:00:00", None)).is_none());
        let mut off = event("e1", "2026-12-14T09:00:00", "2026-12-14T10:00:00", Some(15));
        off["isReminderOn"] = json!(false);
        assert!(reminder(&utc, "a", &off).is_none());
        let mut cancelled = event("e1", "2026-12-14T09:00:00", "2026-12-14T10:00:00", Some(15));
        cancelled["isCancelled"] = json!(true);
        assert!(reminder(&utc, "a", &cancelled).is_none());
        let mut declined = event("e1", "2026-12-14T09:00:00", "2026-12-14T10:00:00", Some(15));
        declined["responseStatus"] = json!({"response":"declined"});
        assert!(reminder(&utc, "a", &declined).is_none());
        assert!(reminder(&utc, "a", &json!({"id":"x","isReminderOn":true})).is_none(), "no start, no reminder");
    }

    #[test]
    fn reminders_follow_the_events_time_zone() {
        let riyadh = FixedOffset::east_opt(3 * 3600).unwrap();
        let new_york = FixedOffset::west_opt(5 * 3600).unwrap();
        // A UTC-stored meeting is the same instant everywhere.
        let v = event("m", "2026-12-14T06:00:00", "2026-12-14T07:00:00", Some(30));
        assert_eq!(reminder(&riyadh, "a", &v).unwrap().at, at("2026-12-14T05:30:00Z"));
        assert_eq!(reminder(&new_york, "a", &v).unwrap().at, at("2026-12-14T05:30:00Z"));
        // An explicit offset is honoured.
        let mut offset = v.clone();
        offset["start"] = json!({"dateTime":"2026-12-14T09:00:00+03:00"});
        offset["end"] = json!({"dateTime":"2026-12-14T10:00:00+03:00"});
        assert_eq!(reminder(&new_york, "a", &offset).unwrap().at, at("2026-12-14T05:30:00Z"));
        // An all-day event starts at local midnight wherever the user is.
        let mut all_day = event("h", "2026-12-24T00:00:00.0000000", "2026-12-25T00:00:00.0000000", Some(1440));
        all_day["isAllDay"] = json!(true);
        assert_eq!(reminder(&riyadh, "a", &all_day).unwrap().at, at("2026-12-22T21:00:00Z"));
        assert_eq!(reminder(&new_york, "a", &all_day).unwrap().at, at("2026-12-23T05:00:00Z"));
        let (title, body) = text(&riyadh, &reminder(&riyadh, "a", &all_day).unwrap(), at("2026-12-23T00:00:00Z"));
        assert_eq!((title.as_str(), body.as_str()), ("Reminder: Review", "All day, Thu Dec 24 · Room 5"));
        let d = reminder(&riyadh, "a", &v).unwrap();
        assert_eq!(text(&riyadh, &d, d.at).1, "09:00 (in 30 minutes) · Room 5");
    }

    #[test]
    fn a_reminder_fires_once_and_again_only_when_the_event_moves() {
        let utc = FixedOffset::east_opt(0).unwrap();
        let v = event("e1", "2026-12-14T09:00:00", "2026-12-14T10:00:00", Some(15));
        let all = vec![reminder(&utc, "a", &v).unwrap(), reminder(&utc, "a", &event("e2", "2026-12-14T12:00:00", "2026-12-14T12:30:00", Some(5))).unwrap()];
        let mut shown = HashSet::new();
        assert!(to_fire(&all, &shown, at("2026-12-14T08:44:59Z")).is_empty(), "not yet");
        assert_eq!(next_due(&all, &shown, at("2026-12-14T08:00:00Z")), Some(at("2026-12-14T08:45:00Z")));
        let now = at("2026-12-14T08:45:00Z");
        let due = to_fire(&all, &shown, now);
        assert_eq!(due.iter().map(|d| d.key.clone()).collect::<Vec<_>>(), [all[0].key.clone()]);
        shown.insert(due[0].key.clone());
        // The record survives a restart: the same reminder is never due again.
        assert!(to_fire(&all, &shown, at("2026-12-14T08:50:00Z")).is_empty());
        assert_eq!(next_due(&all, &shown, now), Some(at("2026-12-14T11:55:00Z")));
        // Rescheduling makes a new reminder; changing the lead time does too.
        let moved = reminder(&utc, "a", &event("e1", "2026-12-14T09:30:00", "2026-12-14T10:30:00", Some(15))).unwrap();
        assert!(!shown.contains(&moved.key));
        assert_eq!(to_fire(std::slice::from_ref(&moved), &shown, at("2026-12-14T09:16:00Z")).len(), 1);
        // A reminder missed while Bareed was closed shows while the event runs, not after it ends.
        assert_eq!(to_fire(&all[1..], &shown, at("2026-12-14T12:10:00Z")).len(), 1);
        assert!(to_fire(&all[1..], &shown, at("2026-12-14T12:31:00Z")).is_empty());
        // The same event in two accounts is two reminders.
        assert_ne!(reminder(&utc, "b", &v).unwrap().key, all[0].key);
    }

    /// A zone that leaves summer time at 01:00 UTC on 2026-10-25: local
    /// 01:00-02:00 happens twice that night, as in London.
    #[derive(Clone, Copy, Debug)]
    struct Fall;
    fn switch() -> chrono::NaiveDateTime {
        at("2026-10-25T01:00:00Z").naive_utc()
    }
    impl TimeZone for Fall {
        type Offset = FixedOffset;
        fn from_offset(_: &FixedOffset) -> Self {
            Fall
        }
        fn offset_from_local_date(&self, d: &chrono::NaiveDate) -> chrono::LocalResult<FixedOffset> {
            self.offset_from_local_datetime(&d.and_hms_opt(12, 0, 0).unwrap())
        }
        fn offset_from_local_datetime(&self, t: &chrono::NaiveDateTime) -> chrono::LocalResult<FixedOffset> {
            let (summer, winter) = (FixedOffset::east_opt(3600).unwrap(), FixedOffset::east_opt(0).unwrap());
            match (*t - Duration::hours(1) < switch(), *t >= switch()) {
                (true, true) => chrono::LocalResult::Ambiguous(summer, winter),
                (true, false) => chrono::LocalResult::Single(summer),
                (false, true) => chrono::LocalResult::Single(winter),
                _ => chrono::LocalResult::None,
            }
        }
        fn offset_from_utc_date(&self, d: &chrono::NaiveDate) -> FixedOffset {
            self.offset_from_utc_datetime(&d.and_hms_opt(0, 0, 0).unwrap())
        }
        fn offset_from_utc_datetime(&self, t: &chrono::NaiveDateTime) -> FixedOffset {
            FixedOffset::east_opt(if *t < switch() { 3600 } else { 0 }).unwrap()
        }
    }

    #[test]
    fn a_meeting_in_the_repeated_hour_reminds_on_time() {
        // 01:30 UTC is the second 01:30 local that night; 00:30 UTC the first.
        let late = event("late", "2026-10-25T01:30:00.0000000", "2026-10-25T02:30:00.0000000", Some(0));
        let d = reminder(&Fall, "a", &late).unwrap();
        assert_eq!((d.at, d.start, d.end), (at("2026-10-25T01:30:00Z"), at("2026-10-25T01:30:00Z"), at("2026-10-25T02:30:00Z")));
        let early = event("early", "2026-10-25T00:30:00", "2026-10-25T01:15:00", Some(10));
        assert_eq!(reminder(&Fall, "a", &early).unwrap().at, at("2026-10-25T00:20:00Z"));
        // Nothing fires an hour early.
        assert!(to_fire(std::slice::from_ref(&d), &HashSet::new(), at("2026-10-25T00:31:00Z")).is_empty());
        // An all-day event is keyed by its written date, whatever the zone.
        let mut holiday = event("h", "2026-10-25T00:00:00.0000000", "2026-10-26T00:00:00.0000000", Some(0));
        holiday["isAllDay"] = json!(true);
        let here = reminder(&Fall, "a", &holiday).unwrap();
        assert_eq!(here.at, at("2026-10-24T23:00:00Z"), "local midnight, still summer time");
        let away = reminder(&FixedOffset::east_opt(9 * 3600).unwrap(), "a", &holiday).unwrap();
        assert_eq!(here.key, away.key);
        assert!(here.key.contains("2026-10-25"), "{}", here.key);
    }

    #[test]
    fn calendars_switched_off_never_remind() {
        let utc = FixedOffset::east_opt(0).unwrap();
        let mut work = event("w", "2026-12-14T09:00:00", "2026-12-14T10:00:00", Some(15));
        work["calendarId"] = json!("work");
        let mut birthdays = event("b", "2026-12-14T09:00:00", "2026-12-14T10:00:00", Some(15));
        birthdays["calendarId"] = json!("birthdays");
        let local = event("l", "2026-12-14T09:00:00", "2026-12-14T10:00:00", Some(15));
        let events = [work, birthdays, local];
        let ids = |hidden: &[&str]| {
            let hidden: HashSet<String> = hidden.iter().map(|h| h.to_string()).collect();
            account_reminders(&utc, "a", &events, &hidden).iter().map(|d| d.key.split('\u{1f}').nth(1).unwrap().to_owned()).collect::<Vec<_>>()
        };
        assert_eq!(ids(&[]), ["w", "b", "l"]);
        assert_eq!(ids(&["birthdays"]), ["w", "l"]);
    }
}
