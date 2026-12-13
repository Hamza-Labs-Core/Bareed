use crate::{
    jobs,
    reminders::Clock,
    store::{val, Store},
    Result,
};
use chrono::{DateTime, Datelike, Days, Local, NaiveDateTime, Utc};
use serde_json::{json, Value};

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
        .and_then(|t| DateTime::from_timestamp(t, 0))
        .map(|d| d.with_timezone(&Local).format("%Y-%m-%d %H:%M").to_string())
        .unwrap_or_default()
}
pub fn future(at: &Value, now: DateTime<Utc>) -> Result<()> {
    if at
        .as_i64()
        .and_then(|t| DateTime::from_timestamp(t, 0))
        .is_none_or(|t| t <= now)
    {
        return Err("Choose a time in the future.".into());
    }
    Ok(())
}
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
            .map_err(|_| "Enter a local date and time as YYYY-MM-DD HH:MM.")?
    } else {
        let days = if choice == PRESETS[0] {
            1
        } else {
            7 - u64::from(today.weekday().num_days_from_monday())
        };
        today
            .checked_add_days(Days::new(days))
            .and_then(|d| d.and_hms_opt(8, 0, 0))
            .ok_or("Date out of range")?
    };
    let civil = local.to_string().parse::<jiff::civil::DateTime>()?;
    let at = zone.to_ambiguous_timestamp(civil).compatible()?.as_second();
    future(&json!(at), now)?;
    Ok(at)
}

impl Clock {
    /// The same explicit UTC tick drives startup catch-up and subsequent passes.
    /// Only the small timer records are scanned. Each mutation checks its
    /// original deadline or revision again under the message lock.
    pub fn mail_due(s: &Store, account: &str, now: DateTime<Utc>) -> Result<Value> {
        let wake = s.due(account, "wake", now.timestamp())?;
        for item in &wake {
            s.mail_action(account,&val(item,"/id"),json!({"type":"wake","at":item["at"],"inbox":item["inbox"],"now":now.timestamp_micros()}))?;
        }
        if !wake.is_empty() {
            jobs::flush_moves(s, account);
        }
        let mut notices = vec![];
        for item in s.due(account, "outbox", now.timestamp())? {
            let id = val(&item, "/id");
            let mut d = s.record(account, "drafts", &id)?;
            if d["revision"] != item["revision"] {
                continue;
            }
            // Exchange owns the submission. Never submit a second time.
            if d["serverSchedule"].is_string() {
                s.expire_schedule(account, &id, &item["revision"])?;
                continue;
            }
            d.as_object_mut().unwrap().remove("sendAt");
            let result = jobs::run_at(s, account, json!({"op":"send","body":d}), now)?;
            if let Some(error) = result["error"].as_str() {
                notices.push(format!(
                    "Scheduled delivery failed. Check Drafts and Sent. {error}"
                ));
            } else if now.timestamp() - item["at"].as_i64().unwrap() > 30 {
                notices.push(format!(
                    "Sent overdue message scheduled for {} when Bareed resumed.",
                    display(&item["at"])
                ));
            } else {
                notices.push("Scheduled message submitted.".into());
            }
        }
        Ok(if notices.is_empty() {
            json!({})
        } else {
            json!({"notice":notices.join(" ")})
        })
    }
}
