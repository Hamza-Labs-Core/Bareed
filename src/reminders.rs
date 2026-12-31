//! Reminders for calendar events, tasks and flagged mail.
//! A background thread wakes when the next reminder is due or calendar data
//! changes, raises the notification and only then records it, so a restart
//! never loses a reminder and at worst shows one twice.
use crate::{calendar, store::val, Result};
use chrono::{DateTime, Duration, Local, TimeZone, Utc};
use serde_json::Value;
use std::collections::HashSet;

/// One scheduled reminder.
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
    pub event_id: String,
    pub link: String,
    pub subject: String,
    pub location: String,
    pub all_day: bool,
}
pub fn original_key(key: &str) -> &str {
    key.strip_prefix("snooze:")
        .and_then(|s| s.split_once(':'))
        .map_or(key, |(_, base)| base)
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
        event_id: val(v, "/id"),
        link: calendar::join_link(v).unwrap_or_default(),
        subject: val(v, "/subject"),
        location: val(v, "/location/displayName"),
        all_day,
    })
}
/// The reminders of one account's events, but for calendars whose reminders
/// were switched off. Hiding a calendar only hides it.
pub fn account_reminders<Tz: TimeZone>(tz: &Tz, account: &str, events: &[Value], silent: &HashSet<String>) -> Vec<Due> {
    events
        .iter()
        .filter(|e| !silent.contains(&val(e, "/calendarId")))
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
        .filter(|d| {
            d.at <= now
                && (d.key.starts_with("snooze:") || now < d.end.max(d.start + Duration::minutes(GRACE_MINUTES)))
                && !shown.contains(&d.key)
        })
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
    use crate::i18n::{format_short_weekday_date, tr, tr1, tr_n};
    let subject = if d.subject.trim().is_empty() {
        tr("(No title)").to_owned()
    } else {
        crate::bidi::safe_identity(d.subject.trim())
    };
    let local = d.start.with_timezone(tz);
    let when = if d.all_day {
        tr1("All day, {}", &format_short_weekday_date(local.date_naive()))
    } else {
        let left = (d.start - now).num_minutes();
        let relative = match left {
            l if l <= 0 && now < d.end => tr("now").to_owned(),
            l if l <= 0 => tr("started").to_owned(),
            1 => tr_n("in {} minute", "in {} minutes", 1),
            l if l < 60 => tr_n("in {} minute", "in {} minutes", l),
            l if l < 120 => tr_n("in {} hour", "in {} hours", 1),
            l if l < 1440 => tr_n("in {} hour", "in {} hours", l / 60),
            _ => format_short_weekday_date(local.date_naive()),
        };
        format!("{} ({relative})", local.format("%H:%M"))
    };
    let text = if d.location.trim().is_empty() {
        when
    } else {
        format!("{when} · {}", crate::bidi::safe_identity(d.location.trim()))
    };
    (tr1("Reminder: {}", &subject), text)
}

/// What the clock reads and writes. The store in Bareed; a stand-in in tests.
pub trait Backend: Send + Sync + 'static {
    /// Every calendar that can remind: each mailbox's and the local one.
    fn calendars(&self) -> Result<Vec<String>>;
    /// One account's reminders, leaving out calendars that do not remind.
    fn reminders(&self, account: &str) -> Result<Vec<Due>>;
    /// Reminders already shown for one account.
    fn reminded(&self, account: &str) -> Result<HashSet<String>>;
    fn mark_reminded(&self, account: &str, key: &str, end: DateTime<Utc>) -> Result<()>;
    fn forget_reminded(&self, before: DateTime<Utc>) -> Result<()>;
    fn signal(&self) -> &crate::store::Signal;
}
impl Backend for crate::store::Store {
    fn calendars(&self) -> Result<Vec<String>> {
        let mut accounts: Vec<String> = self.accounts()?.into_iter().map(|a| a.id).collect();
        accounts.push(calendar::LOCAL.to_owned());
        Ok(accounts)
    }
    fn reminders(&self, account: &str) -> Result<Vec<Due>> {
        let calendars = self.calendars(account)?;
        let lost = self.lost_calendars(account)?;
        let events: Vec<Value> = self
            .events(account)?
            .into_iter()
            .filter(|e| !lost.contains(&val(e, "/calendarId")))
            .filter(|e| !self.is_held_unknown_invite(account, e, &calendars))
            .collect();
        let silent = self.silent_calendars(account)?;
        // Events kept on this computer have no calendar of their own to name.
        let mut due = if account == calendar::LOCAL && silent.contains(crate::store::local::CALENDAR) {
            vec![]
        } else {
            account_reminders(&Local, account, &events, &silent)
        };
        due.extend(
            self.task_values(account, &|| false)?
                .iter()
                .filter_map(|v| crate::store::tasks::reminder(account, v)),
        );
        let pending = self.snoozes(account)?;
        for d in &mut due {
            if let Some((key, at)) = pending.get(&d.key) {
                d.key.clone_from(key);
                d.at = *at;
            }
        }
        Ok(due)
    }
    fn reminded(&self, account: &str) -> Result<HashSet<String>> {
        crate::store::Store::reminded(self, account)
    }
    fn mark_reminded(&self, account: &str, key: &str, end: DateTime<Utc>) -> Result<()> {
        crate::store::Store::mark_reminded(self, account, key, end)
    }
    fn forget_reminded(&self, before: DateTime<Utc>) -> Result<()> {
        crate::store::Store::forget_reminded(self, before)
    }
    fn signal(&self) -> &crate::store::Signal {
        &self.calendar
    }
}

/// How long the clock sleeps at most: a clock or time zone change is noticed
/// within this time. Calendar changes wake it at once.
const IDLE: std::time::Duration = std::time::Duration::from_secs(60);
/// How often the whole schedule is read again when nothing changed.
const RESCAN: std::time::Duration = std::time::Duration::from_secs(300);
/// How soon a reminder the system refused to show is tried again.
const RETRY: std::time::Duration = std::time::Duration::from_secs(2);
/// How often shown-reminder records of finished events are cleaned up.
const CLEANUP: std::time::Duration = std::time::Duration::from_secs(3600);
/// How long calendar changes must settle before the schedule is read again,
/// so a refresh writing many events costs one read, not one per event.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(250);
/// The longest settling may take while changes keep coming.
const SETTLE_MAX: std::time::Duration = std::time::Duration::from_secs(2);
/// How long stopping the clock waits for its thread before leaving it behind.
const STOP_WAIT: std::time::Duration = std::time::Duration::from_secs(1);

/// How soon an account whose calendar or history could not be read is tried
/// again: 10 s, doubling with each failure in a row, up to a minute.
pub fn backoff(failures: u32) -> std::time::Duration {
    std::time::Duration::from_secs((10u64 << failures.saturating_sub(1).min(3)).min(60))
}

/// The clock's memory between passes.
#[derive(Default)]
pub struct Clock {
    /// Each account's reminders as last read. An account that fails to read
    /// keeps what was read before, so a passing error never drops its reminders.
    pub schedule: std::collections::BTreeMap<String, Vec<Due>>,
    /// Accounts whose last schedule read failed, with failures in a row.
    pub failed: std::collections::HashMap<String, u32>,
    /// Shown reminders: the stored history of each loaded account, plus
    /// every reminder shown since.
    pub shown: HashSet<String>,
    /// Accounts whose history is in `shown`.
    pub loaded: HashSet<String>,
    /// Accounts whose history could not be read, with failures in a row.
    /// Their reminders wait: an empty history would show every past one again.
    pub history_failed: std::collections::HashMap<String, u32>,
    /// Reminders shown but not yet recorded in the store: kept (and in
    /// `shown`) until a write succeeds, whatever cleanup does meanwhile.
    pub unsaved: Vec<(String, String, DateTime<Utc>)>,
    /// Failures in a row to list the accounts at all.
    pub list_failed: u32,
}
impl Clock {
    /// Reads every account's reminders. An account that fails keeps the
    /// reminders read before and is retried soon; one that is gone is dropped.
    pub fn rescan(&mut self, b: &dyn Backend) {
        let Ok(accounts) = b.calendars() else {
            // Nothing is known about which accounts exist: keep everything.
            self.list_failed += 1;
            return;
        };
        self.list_failed = 0;
        self.schedule.retain(|a, _| accounts.contains(a));
        self.failed.retain(|a, _| accounts.contains(a));
        for account in accounts {
            match b.reminders(&account) {
                Ok(list) => {
                    self.schedule.insert(account.clone(), list);
                    self.failed.remove(&account);
                }
                Err(_) => *self.failed.entry(account).or_default() += 1,
            }
        }
    }
    /// Loads the stored history of each scheduled account not loaded yet,
    /// one read per account per pass.
    pub fn load_history(&mut self, b: &dyn Backend) {
        for account in self.schedule.keys() {
            if self.loaded.contains(account) {
                continue;
            }
            match b.reminded(account) {
                Ok(history) => {
                    self.shown.extend(history);
                    self.loaded.insert(account.clone());
                    self.history_failed.remove(account);
                }
                Err(_) => *self.history_failed.entry(account.clone()).or_default() += 1,
            }
        }
    }
    /// Writes reminders shown earlier whose record failed to save.
    pub fn save_pending(&mut self, b: &dyn Backend) {
        self.unsaved.retain(|(account, key, end)| b.mark_reminded(account, key, *end).is_err());
    }
    /// Forgets shown reminders of finished events, in the store and here.
    /// Histories are read again afterwards; reminders not yet saved stay.
    pub fn cleanup(&mut self, b: &dyn Backend, now: DateTime<Utc>) {
        if b.forget_reminded(now - Duration::days(2)).is_ok() {
            self.shown.clear();
            self.loaded.clear();
            self.shown.extend(self.unsaved.iter().map(|u| u.1.clone()));
        }
    }
    /// Every reminder of an account whose history is loaded.
    pub fn ready(&self) -> Vec<Due> {
        self.schedule.iter().filter(|(a, _)| self.loaded.contains(*a)).flat_map(|(_, d)| d.iter().cloned()).collect()
    }
    /// Shows the reminders due now, stopping early when `stop` says so.
    /// Showing one can take a while, so the clock (`now`) is read again
    /// afterwards: a reminder that fell due meanwhile is shown in the same
    /// pass instead of after the next sleep. Returns whether one was refused
    /// and should be tried again soon; a refused one is not tried again in
    /// the same pass.
    pub fn deliver(
        &mut self,
        b: &dyn Backend,
        now: &dyn Fn() -> DateTime<Utc>,
        show: &dyn Fn(&Due, &str, &str) -> bool,
        stop: &dyn Fn() -> bool,
    ) -> bool {
        let mut refused: HashSet<String> = HashSet::new();
        loop {
            let at = now();
            let ready = self.ready();
            let due: Vec<Due> = to_fire(&ready, &self.shown, at).into_iter().filter(|d| !refused.contains(&d.key)).cloned().collect();
            if due.is_empty() {
                break;
            }
            for d in due {
                if stop() {
                    return !refused.is_empty();
                }
                let (title, text) = text(&Local, &d, at);
                if !show(&d, &title, &text) {
                    refused.insert(d.key);
                    continue;
                }
                // Recorded after showing: a crash in between shows it again after
                // a restart instead of losing it. A failed write is kept and retried.
                self.shown.insert(d.key.clone());
                let retain_until = d.end.max(at);
                if b.mark_reminded(&d.account, &d.key, retain_until).is_err() {
                    self.unsaved.push((d.account, d.key, retain_until));
                }
            }
        }
        !refused.is_empty()
    }
    /// How long until something needs doing, at most `IDLE`.
    pub fn wait(&self, now: DateTime<Utc>, refused: bool) -> std::time::Duration {
        let mut wait = next_due(&self.ready(), &self.shown, now)
            .map(|n| (n - now).to_std().unwrap_or_default())
            .unwrap_or(IDLE)
            .min(IDLE);
        if refused || !self.unsaved.is_empty() {
            wait = wait.min(RETRY);
        }
        if let Some(n) = self.history_failed.values().max() {
            wait = wait.min(backoff(*n));
        }
        wait
    }
    /// When to read the schedule again: soon after a failure, else in a while.
    pub fn rescan_in(&self) -> std::time::Duration {
        self.failed.values().copied().chain([self.list_failed]).max().filter(|n| *n > 0).map_or(RESCAN, backoff)
    }
}

/// How long a reminder waits for the system to take its notification. A
/// notification service that takes longer counts as not having shown it;
/// the window's banner shows the reminder either way.
pub const SYSTEM_NOTIFY_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

type Notice = (String, String, std::sync::mpsc::SyncSender<bool>);
/// Hands system notifications to a worker thread of their own and waits for
/// each a bounded time, so a stalled notification service never holds up
/// the reminder clock. While the worker is still stuck on an earlier
/// notification, later ones are not queued behind it: they count as not
/// shown at once.
pub struct Courier {
    jobs: std::sync::Mutex<std::sync::mpsc::Sender<Notice>>,
    busy: std::sync::Arc<std::sync::atomic::AtomicBool>,
}
impl Courier {
    /// Starts the worker; `send` shows one notification and returns whether
    /// the system took it. The worker ends when the courier is dropped (or,
    /// if `send` never returns, is left behind).
    pub fn new(send: impl Fn(&str, &str) -> bool + Send + 'static) -> Self {
        let (jobs, inbox) = std::sync::mpsc::channel::<Notice>();
        let busy = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let done = busy.clone();
        std::thread::spawn(move || {
            for (title, text, reply) in inbox {
                let shown = send(&title, &text);
                done.store(false, std::sync::atomic::Ordering::SeqCst);
                let _ = reply.send(shown);
            }
        });
        Self { jobs: std::sync::Mutex::new(jobs), busy }
    }
    /// Shows a notification and returns whether the system took it within `wait`.
    pub fn notify(&self, title: &str, text: &str, wait: std::time::Duration) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        if self.busy.swap(true, SeqCst) {
            return false;
        }
        let (reply, answer) = std::sync::mpsc::sync_channel(1);
        let sent = self.jobs.lock().map(|j| j.send((title.to_owned(), text.to_owned(), reply)).is_ok()).unwrap_or(false);
        if !sent {
            self.busy.store(false, SeqCst);
            return false;
        }
        answer.recv_timeout(wait).unwrap_or(false)
    }
}

/// The running reminder clock. Stopping it (or dropping it) ends the thread.
pub struct Running {
    signal: std::sync::Arc<dyn Backend>,
    thread: Option<(std::thread::JoinHandle<()>, std::sync::mpsc::Receiver<()>)>,
}
impl Running {
    pub fn stop(mut self) {
        self.halt();
    }
    /// Asks the thread to stop and waits for it a short while. A thread held
    /// up by a stalled notification is left behind; it stops by itself.
    fn halt(&mut self) {
        self.signal.signal().close();
        if let Some((thread, done)) = self.thread.take() {
            if done.recv_timeout(STOP_WAIT).is_ok() {
                let _ = thread.join();
            }
        }
    }
}
impl Drop for Running {
    fn drop(&mut self) {
        self.halt();
    }
}
/// Runs the reminder clock on its own thread. `show` gets each reminder's
/// title and text and returns whether the notification was delivered; a
/// reminder is recorded as shown only then. `show` runs on the clock's
/// thread, never on the UI thread, and may wait.
pub fn spawn(store: std::sync::Arc<dyn Backend>, show: impl Fn(&Due, &str, &str) -> bool + Send + 'static) -> Running {
    let b = store.clone();
    let (finished, done) = std::sync::mpsc::sync_channel(1);
    let thread = std::thread::spawn(move || {
        let signal = b.signal();
        let mut clock = Clock::default();
        let mut seen = None;
        let mut rescan_at = std::time::Instant::now();
        // Cleanup runs at startup, then on an elapsed interval.
        let mut cleanup_at = std::time::Instant::now();
        let stop = || signal.closed();
        while !stop() {
            let mut change = signal.current();
            if seen.is_some_and(|s| s != change) {
                // Let a burst of changes settle before reading everything again.
                let until = std::time::Instant::now() + SETTLE_MAX;
                loop {
                    let (now, closed) = signal.wait(change, SETTLE.min(until.saturating_duration_since(std::time::Instant::now())));
                    if closed || now == change || std::time::Instant::now() >= until {
                        change = now;
                        break;
                    }
                    change = now;
                }
                if stop() {
                    break;
                }
            }
            if seen != Some(change) || std::time::Instant::now() >= rescan_at {
                seen = Some(change);
                clock.rescan(&*b);
                rescan_at = std::time::Instant::now() + clock.rescan_in();
            }
            let now = Utc::now();
            clock.save_pending(&*b);
            if std::time::Instant::now() >= cleanup_at {
                clock.cleanup(&*b, now);
                cleanup_at = std::time::Instant::now() + CLEANUP;
            }
            clock.load_history(&*b);
            let refused = clock.deliver(&*b, &Utc::now, &show, &stop);
            let wait = clock
                .wait(Utc::now(), refused)
                .min(rescan_at.saturating_duration_since(std::time::Instant::now()));
            let (_, closed) = signal.wait(change, wait.max(std::time::Duration::from_millis(50)));
            if closed {
                break;
            }
        }
        let _ = finished.send(());
    });
    Running { signal: store, thread: Some((thread, done)) }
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
        assert_eq!(
            (title.as_str(), body.as_str()),
            ("Reminder: \u{2068}Review\u{2069}", "All day, Thu Dec 24 · \u{2068}Room 5\u{2069}")
        );
        let d = reminder(&riyadh, "a", &v).unwrap();
        assert_eq!(text(&riyadh, &d, d.at).1, "09:00 (in 30 minutes) · \u{2068}Room 5\u{2069}");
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
    fn calendars_with_reminders_off_never_remind() {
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

    /// A store stand-in whose reads and writes can be made to fail.
    #[derive(Default)]
    struct Fake {
        accounts: std::sync::Mutex<Option<Vec<String>>>,
        events: std::sync::Mutex<std::collections::HashMap<String, Option<Vec<Due>>>>,
        history: std::sync::Mutex<std::collections::HashMap<String, Option<HashSet<String>>>>,
        history_reads: std::sync::Mutex<Vec<String>>,
        marks_fail: std::sync::atomic::AtomicBool,
        marked: std::sync::Mutex<Vec<String>>,
        signal: crate::store::Signal,
    }
    impl Backend for Fake {
        fn calendars(&self) -> Result<Vec<String>> {
            self.accounts.lock().unwrap().clone().ok_or_else(|| "locked".into())
        }
        fn reminders(&self, account: &str) -> Result<Vec<Due>> {
            self.events.lock().unwrap().get(account).cloned().flatten().ok_or_else(|| "busy".into())
        }
        fn reminded(&self, account: &str) -> Result<HashSet<String>> {
            self.history_reads.lock().unwrap().push(account.to_owned());
            self.history.lock().unwrap().get(account).cloned().unwrap_or(Some(HashSet::new())).ok_or_else(|| "busy".into())
        }
        fn mark_reminded(&self, _: &str, key: &str, _: DateTime<Utc>) -> Result<()> {
            if self.marks_fail.load(std::sync::atomic::Ordering::SeqCst) {
                return Err("disk full".into());
            }
            self.marked.lock().unwrap().push(key.to_owned());
            Ok(())
        }
        fn forget_reminded(&self, _: DateTime<Utc>) -> Result<()> {
            Ok(())
        }
        fn signal(&self) -> &crate::store::Signal {
            &self.signal
        }
    }
    fn due(account: &str, id: &str) -> Due {
        reminder(&FixedOffset::east_opt(0).unwrap(), account, &event(id, "2026-12-14T09:00:00", "2026-12-14T10:00:00", Some(15))).unwrap()
    }
    fn fake(accounts: &[&str]) -> Fake {
        let f = Fake::default();
        *f.accounts.lock().unwrap() = Some(accounts.iter().map(|a| a.to_string()).collect());
        for a in accounts {
            f.events.lock().unwrap().insert(a.to_string(), Some(vec![due(a, "e1"), due(a, "e2"), due(a, "e3")]));
        }
        f
    }
    const SECS: fn(u64) -> std::time::Duration = std::time::Duration::from_secs;

    #[test]
    fn an_account_that_fails_to_read_keeps_its_reminders_and_is_retried_soon() {
        assert_eq!([1, 2, 3, 4, 9].map(backoff), [SECS(10), SECS(20), SECS(40), SECS(60), SECS(60)]);
        let b = fake(&["a", "b"]);
        let mut clock = Clock::default();
        clock.rescan(&b);
        assert_eq!(clock.rescan_in(), RESCAN);
        assert_eq!(clock.schedule["a"].len(), 3);
        // A passing error for one account: its reminders stay scheduled, the
        // other account still refreshes, and the retry comes in seconds.
        b.events.lock().unwrap().insert("a".into(), None);
        b.events.lock().unwrap().insert("b".into(), Some(vec![due("b", "e9")]));
        clock.rescan(&b);
        assert_eq!(clock.schedule["a"].len(), 3, "kept, not dropped");
        assert_eq!(clock.schedule["b"], [due("b", "e9")]);
        assert_eq!(clock.rescan_in(), SECS(10));
        clock.rescan(&b);
        assert_eq!(clock.rescan_in(), SECS(20), "backs off while it keeps failing");
        b.events.lock().unwrap().insert("a".into(), Some(vec![due("a", "e1")]));
        clock.rescan(&b);
        assert_eq!((clock.schedule["a"].len(), clock.rescan_in()), (1, RESCAN));
        // Not knowing the accounts at all keeps everything and retries soon.
        *b.accounts.lock().unwrap() = None;
        clock.rescan(&b);
        assert_eq!((clock.schedule.len(), clock.rescan_in()), (2, SECS(10)));
        // A removed account is dropped.
        *b.accounts.lock().unwrap() = Some(vec!["b".into()]);
        clock.rescan(&b);
        assert_eq!(clock.schedule.keys().collect::<Vec<_>>(), ["b"]);
    }

    #[test]
    fn history_is_read_once_per_account_and_a_failed_read_holds_only_that_account() {
        let b = fake(&["a", "b", "c"]);
        b.history.lock().unwrap().insert("c".into(), None);
        let mut clock = Clock::default();
        clock.rescan(&b);
        clock.load_history(&b);
        assert_eq!(*b.history_reads.lock().unwrap(), ["a", "b", "c"], "one read per account, not per reminder");
        assert_eq!(clock.history_failed.get("c"), Some(&1));
        assert!(clock.ready().iter().all(|d| d.account != "c"), "c waits: it could show old reminders again");
        assert_eq!(clock.ready().len(), 6);
        assert!(clock.wait(at("2026-12-14T08:00:00Z"), false) <= SECS(10), "retried soon");
        // Loaded accounts are not read again; c is, and recovers.
        b.history.lock().unwrap().insert("c".into(), Some(HashSet::new()));
        clock.load_history(&b);
        assert_eq!(*b.history_reads.lock().unwrap(), ["a", "b", "c", "c"]);
        assert!(clock.history_failed.is_empty() && clock.ready().len() == 9);
    }

    #[test]
    fn only_delivered_reminders_are_recorded_and_unsaved_records_are_never_forgotten() {
        let b = fake(&["a"]);
        b.events.lock().unwrap().insert("a".into(), Some(vec![due("a", "e1")]));
        let mut clock = Clock::default();
        clock.rescan(&b);
        clock.load_history(&b);
        let now = at("2026-12-14T08:50:00Z");
        let never = || false;
        // Not delivered: not recorded, tried again shortly.
        assert!(clock.deliver(&b, &|| now, &|_, _, _| false, &never));
        assert!(clock.shown.is_empty() && b.marked.lock().unwrap().is_empty());
        assert_eq!(clock.wait(now, true), RETRY);
        // Stopping: nothing more is shown.
        assert!(!clock.deliver(&b, &|| now, &|_, _, _| panic!("shown while stopping"), &|| true));
        // Delivered while the store can't write: shown once, kept to save.
        b.marks_fail.store(true, std::sync::atomic::Ordering::SeqCst);
        let shown = std::sync::atomic::AtomicUsize::new(0);
        let show = |_: &Due, _: &str, _: &str| {
            shown.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            true
        };
        assert!(!clock.deliver(&b, &|| now, &show, &never));
        assert_eq!(clock.unsaved.len(), 1);
        clock.save_pending(&b);
        assert_eq!(clock.unsaved.len(), 1, "still failing, still kept");
        // Cleanup re-reads histories but keeps what is not saved yet.
        clock.cleanup(&b, now);
        clock.load_history(&b);
        assert!(!clock.deliver(&b, &|| now, &show, &never));
        assert_eq!(shown.load(std::sync::atomic::Ordering::SeqCst), 1, "never shown twice");
        assert_eq!(clock.wait(now, false), RETRY, "the write is retried soon");
        b.marks_fail.store(false, std::sync::atomic::Ordering::SeqCst);
        clock.save_pending(&b);
        assert!(clock.unsaved.is_empty());
        assert_eq!(b.marked.lock().unwrap().len(), 1);
    }

    #[test]
    fn a_reminder_due_while_another_is_shown_follows_at_once_but_a_refusal_waits() {
        let utc = FixedOffset::east_opt(0).unwrap();
        let b = fake(&["a"]);
        let make = |id: &str, minutes: i64| {
            let mut v = event(id, "2026-12-14T09:00:00", "2026-12-14T10:00:00", Some(minutes));
            v["subject"] = json!(id);
            reminder(&utc, "a", &v).unwrap()
        };
        let (first, second, refused) = (make("first", 15), make("second", 5), make("refused", 10));
        b.events.lock().unwrap().insert("a".into(), Some(vec![first.clone(), second.clone(), refused.clone()]));
        let mut clock = Clock::default();
        clock.rescan(&b);
        clock.load_history(&b);
        // Only the first is due when the pass starts; showing it takes until
        // after the others fall due (08:50 and 08:55).
        let time = std::sync::Mutex::new(at("2026-12-14T08:46:00Z"));
        let shown = std::sync::Mutex::new(vec![]);
        let show = |_: &Due, title: &str, _: &str| {
            shown.lock().unwrap().push(title.to_owned());
            *time.lock().unwrap() = at("2026-12-14T08:56:00Z");
            title != "Reminder: \u{2068}refused\u{2069}"
        };
        let refusal = clock.deliver(&b, &|| *time.lock().unwrap(), &show, &|| false);
        assert!(refusal, "the refused one is retried soon");
        assert_eq!(shown.lock().unwrap().len(), 3, "both later reminders tried in the same pass, the refused one only once");
        assert!(clock.shown.contains(&first.key) && clock.shown.contains(&second.key));
        assert!(!clock.shown.contains(&refused.key));
        assert_eq!(clock.wait(at("2026-12-14T08:56:00Z"), refusal), RETRY);
        // Nothing left but the refused one: without a refusal the wait is the idle one.
        assert_eq!(clock.wait(at("2026-12-14T08:56:00Z"), false), IDLE);
    }

    #[test]
    fn a_stalled_notification_service_costs_a_bounded_wait_and_never_queues_reminders() {
        let (release, gate) = std::sync::mpsc::channel::<()>();
        let gate = std::sync::Mutex::new(gate);
        let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let c2 = calls.clone();
        let courier = Courier::new(move |title, _| {
            c2.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if title == "hang" {
                // The notification daemon stalls until released.
                let _ = gate.lock().unwrap().recv();
            }
            title != "refuse"
        });
        let wait = std::time::Duration::from_millis(200);
        assert!(courier.notify("ok", "", wait));
        assert!(!courier.notify("refuse", "", wait));
        let started = std::time::Instant::now();
        assert!(!courier.notify("hang", "", wait), "a timeout is not delivered");
        assert!(started.elapsed() < SECS(2), "{:?}", started.elapsed());
        // Still stuck: the next one is not queued behind it and fails at once.
        let started = std::time::Instant::now();
        assert!(!courier.notify("ok", "", SECS(5)));
        assert!(started.elapsed() < std::time::Duration::from_millis(100), "{:?}", started.elapsed());
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 3, "never handed to the stuck worker");
        // Once the service recovers, notifications go through again.
        release.send(()).unwrap();
        let until = std::time::Instant::now() + SECS(5);
        while !courier.notify("ok", "", wait) {
            assert!(std::time::Instant::now() < until, "the worker recovers");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
    }

    #[test]
    fn the_banner_confirms_a_reminder_while_the_system_notification_hangs() {
        let b = fake(&["a"]);
        let start = (Utc::now() - Duration::minutes(1)).format("%Y-%m-%dT%H:%M:00").to_string();
        let end = (Utc::now() + Duration::minutes(30)).format("%Y-%m-%dT%H:%M:00").to_string();
        let utc = FixedOffset::east_opt(0).unwrap();
        b.events.lock().unwrap().insert(
            "a".into(),
            Some(["one", "two"].iter().map(|id| reminder(&utc, "a", &event(id, &start, &end, Some(0))).unwrap()).collect()),
        );
        let b = std::sync::Arc::new(b);
        // The system notification never returns; the banner always takes it.
        let courier = Courier::new(|_, _| loop {
            std::thread::sleep(SECS(60));
        });
        let banners = std::sync::Arc::new(std::sync::Mutex::new(vec![]));
        let b2 = banners.clone();
        let started = std::time::Instant::now();
        let clock = spawn(b.clone(), move |_, title, text| {
            b2.lock().unwrap().push(format!("{title} · {text}"));
            // As in Bareed: the banner shows it, so it counts as delivered
            // whatever the system notification does.
            let _ = courier.notify(title, text, std::time::Duration::from_millis(300));
            true
        });
        let until = std::time::Instant::now() + SECS(5);
        while b.marked.lock().unwrap().len() < 2 {
            assert!(std::time::Instant::now() < until, "both reminders recorded despite the hung service");
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert!(started.elapsed() < SECS(3), "{:?}", started.elapsed());
        assert_eq!(banners.lock().unwrap().len(), 2, "one banner each, none lost");
        clock.stop();
    }

    #[test]
    fn stopping_never_waits_long_for_a_stalled_notification() {
        let b = fake(&["a"]);
        let start = (Utc::now() - Duration::minutes(1)).format("%Y-%m-%dT%H:%M:00").to_string();
        let end = (Utc::now() + Duration::minutes(30)).format("%Y-%m-%dT%H:%M:00").to_string();
        let utc = FixedOffset::east_opt(0).unwrap();
        b.events.lock().unwrap().insert("a".into(), Some(vec![reminder(&utc, "a", &event("now", &start, &end, Some(0))).unwrap()]));
        let (entered, inside) = std::sync::mpsc::channel();
        let clock = spawn(std::sync::Arc::new(b), move |_, _, _| {
            let _ = entered.send(());
            // The notification service hangs.
            std::thread::sleep(SECS(30));
            true
        });
        inside.recv_timeout(SECS(5)).unwrap();
        let stopping = std::time::Instant::now();
        clock.stop();
        assert!(stopping.elapsed() < SECS(2), "{:?}", stopping.elapsed());
    }
}
