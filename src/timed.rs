use crate::{
    jobs,
    reminders::Clock,
    store::{val, Store},
    Result,
};
use chrono::{DateTime, Datelike, Days, NaiveDateTime, Utc};
use serde_json::{json, Value};

pub mod capability;

pub fn folder(config: &Value, key: &str, name: &str) -> Option<String> {
    config["folders"].as_array()?.iter().find(|f| {
        f[key].as_str().is_some_and(|n| {
            n.eq_ignore_ascii_case(name)
                || (key == "name"
                    && config["provider"] == "proton"
                    && n.strip_prefix("Folders/")
                        .is_some_and(|v| v.eq_ignore_ascii_case(name)))
        })
    })?["id"]
        .as_str()
        .map(str::to_owned)
}

pub fn display(at: &Value) -> String {
    at.as_i64()
        .and_then(|t| jiff::Timestamp::new(t, 0).ok())
        .and_then(|t| {
            Some(
                crate::zones::local()
                    .to_datetime(t)
                    .strftime("%Y-%m-%d %H:%M")
                    .to_string(),
            )
        })
        .unwrap_or_default()
}
pub fn future(at: &Value, now: DateTime<Utc>) -> Result<()> {
    if at
        .as_i64()
        .and_then(|t| DateTime::from_timestamp(t, 0))
        .is_none_or(|t| t <= now)
    {
        return Err(crate::i18n::tr("Choose a time in the future.").into());
    }
    Ok(())
}
pub const TOO_CLOSE: &str = "This message is too close to its send time to change. Check Sent in Outlook.";
pub const PRESETS: &[&str] = &["Tomorrow 08:00", "Monday 08:00", "Custom"];
pub fn when(
    choice: &str,
    custom: &str,
    now: DateTime<Utc>,
    zone: &jiff::tz::TimeZone,
) -> Result<i64> {
    let stamp = jiff::Timestamp::new(now.timestamp(), 0)?;
    let today = zone
        .to_datetime(stamp)
        .date()
        .to_string()
        .parse::<chrono::NaiveDate>()?;
    let local = if choice == "Custom" {
        NaiveDateTime::parse_from_str(custom.trim(), "%Y-%m-%d %H:%M")
            .map_err(|_| crate::i18n::tr("Enter a local date and time as YYYY-MM-DD HH:MM."))?
    } else {
        let days = if choice == PRESETS[0] {
            1
        } else {
            7 - u64::from(today.weekday().num_days_from_monday())
        };
        today
            .checked_add_days(Days::new(days))
            .and_then(|d| d.and_hms_opt(8, 0, 0))
            .ok_or(crate::i18n::tr("Date out of range"))?
    };
    let civil = local.to_string().parse::<jiff::civil::DateTime>()?;
    let at = zone.to_ambiguous_timestamp(civil).compatible()?.as_second();
    future(&json!(at), now)?;
    Ok(at)
}

/// Mailboxes whose server answered last time Bareed asked. One that isn't
/// here is offline, or hasn't been asked since Bareed started.
#[derive(Default)]
pub(crate) struct Online(std::sync::Mutex<std::collections::HashSet<String>>);
impl Online {
    /// The server answered. True when it hadn't before: the connection is back.
    pub(crate) fn came_back(&self, account: &str) -> bool {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).insert(account.to_owned())
    }
    pub(crate) fn lost(&self, account: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(account);
    }
}

#[derive(Default)]
pub(crate) struct Retries(std::sync::Mutex<std::collections::HashMap<(String, String), Failure>>);

struct Failure {
    next: i64,
    delay: i64,
    message: String,
}

impl Retries {
    // The caller holds the account's move or timer claim. Never hold the
    // shared map lock while contacting a provider.
    pub(crate) fn run<T: Default>(
        &self,
        account: &str,
        task: &str,
        now: i64,
        work: impl FnOnce() -> Result<T>,
    ) -> Result<T> {
        let key = (account.to_owned(), task.to_owned());
        if self.0.lock().unwrap_or_else(|e| e.into_inner()).get(&key).is_some_and(|f| now < f.next) {
            return Ok(T::default());
        }
        let started = std::time::Instant::now();
        let result = work();
        // Count the delay from when the attempt ended: a slow timeout must
        // not leave the next try already due.
        let ended = now.saturating_add(started.elapsed().as_secs() as i64);
        let mut retries = self.0.lock().unwrap_or_else(|e| e.into_inner());
        let previous = retries.remove(&key);
        if let Err(e) = &result {
            let message = e.to_string();
            let delay = previous.as_ref().map_or(30, |f| (2 * f.delay).min(3600));
            let repeated = previous.is_some_and(|f| f.message == message);
            retries.insert(
                key,
                Failure {
                    next: ended.saturating_add(delay),
                    delay,
                    message,
                },
            );
            if repeated {
                return Ok(T::default());
            }
        }
        result
    }

    pub(crate) fn reset(&self, account: &str, task: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).remove(&(account.to_owned(), task.to_owned()));
    }

    /// Forget every retry of a removed account.
    pub(crate) fn forget(&self, account: &str) {
        self.0.lock().unwrap_or_else(|e| e.into_inner()).retain(|(a, _), _| a != account);
    }
}

pub(crate) fn checking(draft: &Value) -> bool {
    draft["recovering"] == true || draft["cancelling"] == true
}

pub(crate) fn schedule_label(draft: &Value) -> String {
    if draft["undoSend"] == true {
        crate::i18n::tr("Sending…").into()
    } else if checking(draft) {
        crate::i18n::tr("Checking delivery...").into()
    } else {
        display(&draft["sendAt"])
    }
}

/// A message in the Outbox that Bareed will try to send again: it could
/// not reach the server, and nothing since says it failed for good or may
/// have gone.
pub(crate) fn outbox_waiting(draft: &Value) -> bool {
    draft["outbox"] == true && !draft["deliveryNote"].is_string() && !draft["sendAt"].is_number()
}

/// A message whose time came while the server couldn't be reached, waiting
/// for its next try. What Microsoft or a rule sends keeps its own pace.
pub(crate) fn overdue(draft: &Value, now: i64) -> bool {
    draft["sendAt"].as_i64().is_some_and(|at| at <= now)
        && draft["retryAt"].is_i64()
        && draft["delivery"].is_null()
        && draft["serverSchedule"].is_null()
        && draft["ruleSend"] != true
        && draft["undoSend"] != true
        && !checking(draft)
}

/// What the Outbox list says about a message, as Outlook's status column does.
pub(crate) fn outbox_label(draft: &Value) -> String {
    if draft["delivery"] == "sending" {
        crate::i18n::tr("Sending...").into()
    } else if let Some(note) = draft["deliveryNote"].as_str() {
        if draft["deliveryNeverSent"] == true {
            crate::i18n::tr1("Not sent. {}", &note)
        } else {
            crate::i18n::tr_str(note)
        }
    } else if draft["retryAt"].is_i64() {
        crate::i18n::tr1("Waiting to send · next try {}", &display(&draft["retryAt"]))
    } else {
        crate::i18n::tr("Waiting to send").into()
    }
}

pub(crate) fn clear_schedule(draft: &mut Value) {
    if let Some(fields) = draft.as_object_mut() {
        for key in [
            "serverSchedule",
            "sendAt",
            "cancelling",
            "recovering",
            "retryAt",
            "attempt",
            "deliveryNote",
            "deliveryNeverSent",
            "outbox",
            "outboxReason",
            "uncertainAt",
            "matchUntil",
            "sendStartedAt",
            "serverSent",
            "sentAs",
            "protonKeyChanges",
            "undoSend",
            "undoSendUntil",
            "undoScheduledAt",
            "undoReplyOrder",
        ] {
            fields.remove(key);
        }
    }
}

impl Clock {
    /// The same explicit UTC tick drives startup catch-up and subsequent passes.
    /// Only the small timer records are scanned. Each mutation checks its
    /// original deadline or revision again under the message lock.
    pub fn mail_due(s: &Store, account: &str, now: DateTime<Utc>) -> Result<Value> {
        Self::mail_due_with_clock(s, account, &|| now)
    }

    pub fn mail_due_with_clock(
        s: &Store,
        account: &str,
        clock: &(impl Fn() -> DateTime<Utc> + ?Sized),
    ) -> Result<Value> {
        let batch_now = clock();
        let mut notices = vec![];
        let mut woke = false;
        for item in s.due(account, "wake", batch_now.timestamp())? {
            let id = val(&item, "/id");
            let action = json!({"type":"wake","at":item["at"],"inbox":item["inbox"],"now":clock().timestamp_micros()});
            match s.mail_action(account, &id, action) {
                Ok(_) => woke = true,
                Err(e) => notices.push(crate::i18n::tr1("Could not wake message. {}", &e)),
            }
        }
        for item in s.due(account, "outbox", batch_now.timestamp())? {
            match deliver(s, account, &item, clock) {
                Ok(Some(line)) => notices.push(line),
                Ok(None) => (),
                Err(e) => notices.push(crate::i18n::tr1("Could not process scheduled delivery. {}", &e)),
            }
        }
        if woke {
            // A fresh wake is a new move: try it now, not after a backoff.
            s.mail_retries.reset(account, "");
        }
        // A previous replay may have lost the account claim to sync, even
        // when automatic sync is disabled and no new wakes are due.
        if let Err(e) = jobs::flush_moves_at(s, account, clock().timestamp()) {
            notices.push(crate::i18n::tr1("Could not sync pending changes. {}", &e));
        }
        Ok(if notices.is_empty() {
            json!({})
        } else {
            json!({"notice":notices.join(" ")})
        })
    }
}

// Keep the original revision and timer intact. Send now, reschedule and cancel
// already serialize against the timer and recheck the revision under the claim.
pub(crate) fn needs_review(d: &Value, cutoff: i64) -> bool {
    d["sendAt"].as_i64().is_some_and(|at| at <= cutoff)
        && !d["serverSchedule"].is_string()
        && d["undoSend"] != true
        && d["outbox"] != true
        && d["ruleSend"] != true
        && !checking(d)
}

pub(crate) fn missed(s: &Store, account: &str) -> Result<bool> {
    let Some(&cutoff) = s.review_before.get() else {
        return Ok(false);
    };
    for item in s.due(account, "outbox", i64::MAX)? {
        if s.timer_draft(account, &val(&item, "/id"), &item)?
            .is_some_and(|d| needs_review(&d, cutoff))
        {
            return Ok(true);
        }
    }
    Ok(false)
}

fn deliver(
    s: &Store,
    account: &str,
    item: &Value,
    clock: &(impl Fn() -> DateTime<Utc> + ?Sized),
) -> Result<Option<String>> {
    let id = val(item, "/id");
    let Some(d) = s.timer_draft(account, &id, item)? else {
        return Ok(None);
    };
    if s.review_before.get().is_some_and(|&t| needs_review(&d, t)) {
        return Ok(None);
    }
    if d["undoSend"] == true {
        return deliver_undo_send_notice(s, account, d, clock);
    }
    if d["serverSchedule"].is_string() {
        return s.mail_retries.run(account, &id, clock().timestamp(), || {
            jobs::reconcile_schedule(s, account, d)
        });
    }
    if d["outbox"] == true {
        return outbox_send(s, account, d, clock);
    }
    let at = d["sendAt"].as_i64().ok_or(crate::i18n::tr("Invalid scheduled time"))?;
    let started = clock();
    let result = jobs::run_with_clock(s, account, json!({"op":"send","body":d,"due":true}), clock)?;
    let notice = if d["ruleSend"] == true {
        if let Some(error) = result["error"].as_str() {
            if result["certificate"] == true {
                error.to_owned()
            } else if result["permanent"] == true
                && d["ruleAction"] == "redirect"
                && d["rawMime"].is_string()
            {
                match jobs::send_redirect_attachment_fallback(s, account, &d, &result, None, clock())? {
                    jobs::RedirectFallbackOutcome::Sent => return Ok(None),
                    jobs::RedirectFallbackOutcome::Paused => {
                        crate::i18n::tr("Automatic rule send paused after reaching the hourly limit.")
                            .into()
                    }
                    jobs::RedirectFallbackOutcome::Failed(fb) => {
                        let err = val(&fb, "/error");
                        if fb["certificate"] == true {
                            err
                        } else if fb["permanent"] == true {
                            crate::i18n::tr1("Automatic rule send rejected. Check Drafts. {}", &err)
                        } else if fb["retry"] == true {
                            crate::i18n::tr1("Automatic rule send delayed. Bareed will retry. {}", &err)
                        } else {
                            crate::i18n::tr1(
                                "Automatic rule send may have been delivered. Check Drafts and Sent. {}",
                                &err,
                            )
                        }
                    }
                }
            } else if result["permanent"] == true {
                crate::i18n::tr1("Automatic rule send rejected. Check Drafts. {}", &error)
            } else if result["retry"] == true {
                crate::i18n::tr1("Automatic rule send delayed. Bareed will retry. {}", &error)
            } else {
                crate::i18n::tr1("Automatic rule send may have been delivered. Check Drafts and Sent. {}", &error)
            }
        } else if let Some(note) = result["notice"].as_str() {
            note.to_owned()
        } else {
            return Ok(None);
        }
    } else if let Some(error) = result["error"].as_str() {
        if result["protonKeyChanged"] == true {
            let subject = crate::bidi::safe_identity(&val(&d, "/subject"));
            crate::i18n::tr1(
                "Scheduled message \"{}\" is waiting in the Outbox because a recipient's Proton key changed. Open Outbox to review and send.",
                &subject,
            )
        } else if result["certificate"] == true {
            error.to_owned()
        } else if result["permanent"] == true {
            crate::i18n::tr1("Scheduled delivery rejected. Check Drafts. {}", &error)
        } else if result["retry"] == true || result["neverLeft"] == true {
            crate::i18n::tr1("Scheduled delivery delayed. Bareed will retry. {}", &error)
        } else {
            crate::i18n::tr1("Scheduled message may have been sent. Check Drafts and Sent. {}", &error)
        }
    } else if let Some(note) = result["notice"].as_str() {
        note.to_owned()
    } else if started.timestamp().saturating_sub(at) > 30 {
        crate::i18n::tr1(
            "Sent overdue message scheduled for {} when Bareed resumed.",
            &display(&json!(at)),
        )
    } else {
        crate::i18n::tr("Scheduled message submitted.").into()
    };
    Ok(Some(notice))
}

/// Executes a pending Undo Send draft once its countdown expires.
/// Shared by both `undo-send-commit` (UI countdown expiry) and `Clock::mail_due`
/// (background timer / crash-restart recovery) under the same `timed/{account}` lock.
pub(crate) fn deliver_undo_send(
    s: &Store,
    account: &str,
    mut d: Value,
    clock: &(impl Fn() -> DateTime<Utc> + ?Sized),
) -> Result<Value> {
    let scheduled_at = d["undoScheduledAt"].as_i64();
    let reply_order = d["undoReplyOrder"].as_u64();
    if let Some(fields) = d.as_object_mut() {
        for key in ["undoSend", "undoSendUntil", "undoScheduledAt", "undoReplyOrder"] {
            fields.remove(key);
        }
    }
    if let Some(sched_at) = scheduled_at {
        d["sendAt"] = json!(sched_at);
        let req = if sched_at > clock().timestamp() {
            json!({"op": "send", "body": d, "bypassUndo": true})
        } else {
            json!({"op": "send", "body": d, "due": true, "bypassUndo": true, "outboxOnTransient": true})
        };
        jobs::run_with_clock(s, account, req, clock)
    } else {
        if let Some(fields) = d.as_object_mut() {
            fields.remove("sendAt");
        }
        let mut req = json!({
            "op": "send",
            "body": d,
            "due": true,
            "bypassUndo": true,
            "outboxOnTransient": true,
        });
        if let Some(order) = reply_order {
            req["replyOrder"] = json!(order);
        }
        jobs::run_with_clock(s, account, req, clock)
    }
}

fn deliver_undo_send_notice(
    s: &Store,
    account: &str,
    d: Value,
    clock: &(impl Fn() -> DateTime<Utc> + ?Sized),
) -> Result<Option<String>> {
    let subject = crate::bidi::safe_identity(&val(&d, "/subject"));
    let result = deliver_undo_send(s, account, d, clock)?;
    if result["scheduled"] == true {
        return Ok(None);
    }
    if result["queued"] == true {
        return Ok(Some(crate::i18n::tr(
            "Can't reach the mail server. The message is waiting in the Outbox and Bareed will send it when the connection returns.",
        )
        .into()));
    }
    if let Some(error) = result["error"].as_str() {
        return Ok(Some(if result["protonKeyChanged"] == true {
            crate::i18n::tr1(
                "\"{}\" is waiting in the Outbox because a recipient's Proton key changed. Open Outbox to review and send.",
                &subject,
            )
        } else if result["certificate"] == true {
            error.to_owned()
        } else if result["uncertain"] == true {
            crate::i18n::tr2(
                "\"{}\" may have been sent. It stays in the Outbox: check Sent before resending. {}",
                &subject,
                &error,
            )
        } else if result["retry"] == true {
            crate::i18n::tr1("Delivery delayed. Bareed will retry. {}", &error)
        } else {
            crate::i18n::tr2("Couldn't send \"{}\". It stays in the Outbox. {}", &subject, &error)
        }));
    }
    Ok(result["notice"].as_str().filter(|n| !n.is_empty()).map(str::to_owned))
}

/// Tries a message waiting in the Outbox again. A failure that may clear up
/// keeps it waiting without a word; the user hears once when it goes, stops
/// for good, or may have gone.
fn outbox_send(
    s: &Store,
    account: &str,
    d: Value,
    clock: &(impl Fn() -> DateTime<Utc> + ?Sized),
) -> Result<Option<String>> {
    let subject = crate::bidi::safe_identity(&val(&d, "/subject"));
    let result = jobs::run_with_clock(s, account, json!({"op":"send","body":d,"due":true}), clock)?;
    let Some(error) = result["error"].as_str() else {
        let sent = crate::i18n::tr1("Sent \"{}\" from the Outbox.", &subject);
        return Ok(Some(match result["notice"].as_str().filter(|n| !n.is_empty()) {
            Some(note) => format!("{sent} {note}"),
            None => sent,
        }));
    };
    Ok(if result["protonKeyChanged"] == true {
        Some(crate::i18n::tr1(
            "\"{}\" is waiting in the Outbox because a recipient's Proton key changed. Open Outbox to review and send.",
            &subject,
        ))
    } else if result["retry"] == true {
        None
    } else if result["uncertain"] == true && result["neverLeft"] != true {
        Some(crate::i18n::tr2("\"{}\" may have been sent. It stays in the Outbox: check Sent before resending. {}", &subject, &error))
    } else {
        Some(crate::i18n::tr2("Couldn't send \"{}\". It stays in the Outbox. {}", &subject, &error))
    })
}

#[test]
fn retry_delay_caps_and_resets_after_success() {
    let retries = Retries::default();
    let mut now = 0;
    for delay in [30, 60, 120, 240, 480, 960, 1920, 3600, 3600] {
        let mut ran = false;
        let result = retries.run::<()>("a", "draft", now, || {
            ran = true;
            Err("offline".into())
        });
        assert!(ran);
        assert_eq!(result.is_err(), now == 0);
        now += delay;
        retries
            .run::<()>("a", "draft", now - 1, || panic!("early retry"))
            .unwrap();
    }
    retries.run("a", "draft", now, || Ok(())).unwrap();
    assert!(retries.run::<()>("a", "draft", now, || Err("offline".into())).is_err());
    assert!(retries.run("a", "draft", now + 30, || Ok(true)).unwrap());
}
