//! Event reminders. The schedule is pure data worked out from stored events;
//! a background thread wakes when the next reminder is due, raises the
//! notification on the UI thread and records it, so a restart never shows a
//! reminder twice.
use crate::{calendar, store::val, Result};
use chrono::{DateTime, Duration, Local, TimeZone, Utc};
use serde_json::Value;
use std::collections::HashSet;

/// One event's reminder.
#[derive(Clone, Debug, PartialEq)]
pub struct Due {
    /// Names this reminder: account, event, start and lead time. Moving the
    /// event or changing its reminder makes a new one.
    pub key: String,
    pub account: String,
    pub at: DateTime<Utc>,
    pub start: DateTime<Utc>,
    pub end: DateTime<Utc>,
    pub subject: String,
    pub location: String,
    pub all_day: bool,
}
/// A local wall-clock time as an instant; in a DST gap, the hour after.
fn instant<Tz: TimeZone>(tz: &Tz, t: chrono::NaiveDateTime) -> Option<DateTime<Utc>> {
    tz.from_local_datetime(&t)
        .earliest()
        .or_else(|| tz.from_local_datetime(&(t + Duration::hours(1))).earliest())
        .map(|t| t.with_timezone(&Utc))
}
/// The reminder an event asks for, read in time zone `tz` (all-day events and
/// events written in a named zone start at local midnight or local time).
/// None when the reminder is off, the event is cancelled or declined.
pub fn reminder<Tz: TimeZone>(tz: &Tz, account: &str, v: &Value) -> Option<Due> {
    if v["isReminderOn"] != true || v["isCancelled"] == true || val(v, "/responseStatus/response") == "declined" {
        return None;
    }
    let minutes = v["reminderMinutesBeforeStart"].as_i64().unwrap_or(0).clamp(0, 60 * 24 * 365);
    let e = calendar::event_in(tz, v.clone())?;
    let start = instant(tz, e.start)?;
    let end = instant(tz, e.end)?.max(start);
    let at = start - Duration::minutes(minutes);
    Some(Due {
        key: format!("{account}\u{1f}{}\u{1f}{}\u{1f}{minutes}", e.id, start.to_rfc3339()),
        account: account.to_owned(),
        at,
        start,
        end,
        subject: e.subject,
        location: e.location,
        all_day: v["isAllDay"] == true,
    })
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
fn schedule(store: &crate::store::Store) -> Result<Vec<Due>> {
    let mut accounts: Vec<String> = store.accounts()?.into_iter().map(|a| a.id).collect();
    accounts.push(calendar::LOCAL.to_owned());
    let mut all = vec![];
    for account in accounts {
        for event in store.events(&account)? {
            all.extend(reminder(&Local, &account, &event));
        }
    }
    Ok(all)
}
/// Runs the reminder clock on its own thread. `show` gets each reminder's
/// title and text and must hand them to the UI thread.
pub fn spawn(store: std::sync::Arc<crate::store::Store>, show: impl Fn(String, String) + Send + 'static) {
    std::thread::spawn(move || {
        let mut seen_revision = u64::MAX;
        let mut all = vec![];
        let mut rescan_at = Utc::now();
        loop {
            let now = Utc::now();
            let revision = store.revision.load(std::sync::atomic::Ordering::Acquire);
            // Re-read events after any change, and every few minutes so a
            // clock or time zone change is picked up.
            if revision != seen_revision || now >= rescan_at {
                if let Ok(fresh) = schedule(&store) {
                    all = fresh;
                    seen_revision = revision;
                    rescan_at = now + Duration::minutes(5);
                }
            }
            let accounts: HashSet<&str> = all.iter().map(|d| d.account.as_str()).collect();
            let mut shown = HashSet::new();
            for account in accounts {
                shown.extend(store.reminded(account).unwrap_or_default());
            }
            for d in to_fire(&all, &shown, now) {
                // Record first: a reminder is never shown twice, even if Bareed
                // closes right after showing it.
                if store.mark_reminded(&d.account, &d.key, d.end).is_ok() {
                    let (title, text) = text(&Local, d, now);
                    show(title, text);
                }
            }
            if now.timestamp() % 3600 < 20 {
                let _ = store.forget_reminded(now - Duration::days(2));
            }
            // Sleep until the next reminder, but look again often enough to
            // notice new events (cheap: only the revision counter is read).
            let next = next_due(&all, &shown, now).unwrap_or(now + Duration::minutes(5));
            let wait = (next - Utc::now()).num_milliseconds().clamp(250, 15_000);
            std::thread::sleep(std::time::Duration::from_millis(wait as u64));
        }
    });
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
}
