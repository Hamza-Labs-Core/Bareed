//! Taking a part of a repeating event away, or giving that part a life of its
//! own: one occurrence, everything from an occurrence on, or the whole series.
use super::*;
use crate::calendar::{recurrence, revision};

fn read_only() -> &'static str {
    crate::i18n::tr("This event is read-only.")
}
/// Which provider keeps the series, as the log names it.
fn keeper(outlook: bool, master: &str) -> &'static str {
    if outlook {
        "graph"
    } else if master.starts_with("dav:") {
        "caldav"
    } else {
        "local"
    }
}

/// `b` names the series (`seriesMasterId`, `calendar`), the occurrence as the
/// calendar shows it, and the `scope`: this, following or series.
pub(super) fn remove(s: &Store, account: &str, b: &Value) -> Result<Value> {
    let started = std::time::Instant::now();
    let scope = val(b, "/scope");
    if !matches!(scope.as_str(), "this" | "following" | "series") {
        return Err(crate::i18n::tr("Could not load the recurring series.").into());
    }
    let master_id = required(b, "/seriesMasterId")?;
    let outlook = account != crate::calendar::LOCAL && s.config(account)?["provider"] == "outlook";
    let result = if outlook {
        on_graph(s, account, b, &master_id, &scope)
    } else {
        in_store(s, account, b, &master_id, &scope)
    };
    tracing::info!(
        event = "calendar.series.removed",
        provider = keeper(outlook, &master_id),
        scope = scope.as_str(),
        success = result.is_ok(),
        elapsed_ms = started.elapsed().as_millis() as u64
    );
    result
}

/// Saves the rest of a series as a series of its own, then ends the old one.
/// In this order a failure leaves both, never neither.
pub(super) fn split(s: &Store, account: &str, b: &Value) -> Result<Value> {
    let saved = execute_now(
        s,
        account,
        json!({"op":"item","kind":"calendar","body":b["body"]}),
    )?;
    let mut old = b["split"].clone();
    old["scope"] = json!("following");
    remove(s, account, &old).map_err(|_| -> Box<dyn std::error::Error> {
        crate::i18n::tr("The new series was saved, but the old one still continues. Refresh the calendar, then delete the old events from that date on.").into()
    })?;
    if saved["note"].is_string() && saved["queued"] != true {
        return Ok(saved);
    }
    Ok(json!({"ok":true,"note":crate::i18n::tr("Recurring series saved.")}))
}

fn done(scope: &str) -> Value {
    json!({"ok":true,"note":match scope {
        "this" => crate::i18n::tr("Occurrence deleted."),
        "following" => crate::i18n::tr("This and the following occurrences were deleted."),
        _ => crate::i18n::tr("Recurring series deleted."),
    }})
}

fn on_graph(s: &Store, account: &str, b: &Value, id: &str, scope: &str) -> Result<Value> {
    let config = s.config(account)?;
    let calendar = &b["calendar"];
    let occurrence = &b["occurrence"];
    if s.calendars(account)?
        .iter()
        .any(|c| c["id"] == *calendar && c["canEdit"] == false)
    {
        return Err(read_only().into());
    }
    let mut request = json!({"op":"organizer","kind":"calendar","calendar":calendar,"remove":true});
    if b["cancelNote"].is_string() {
        request["body"] = json!({"cancelNote":b["cancelNote"]});
    }
    if scope == "this" {
        request["id"] = json!(required(occurrence, "/id")?);
        request["etag"] = revision(occurrence);
    } else {
        let master = calendar_master(s, account, id, calendar)?;
        request["id"] = json!(id);
        request["etag"] = revision(&master);
        if scope == "following" {
            if master["isOrganizer"] == false {
                return Err(read_only().into());
            }
            let day = recurrence::occurrence_day(&master, occurrence)
                .ok_or(crate::i18n::tr("Check the event's dates."))?;
            if let Some(rule) = recurrence::ended_before(&master["recurrence"], day) {
                request["remove"] = json!(false);
                request["body"] = json!({"recurrence":rule});
            }
        }
    }
    organizer_queue::ask_now(s, account, &config, request)?;
    if refresh_organizer_range(s, account, "calendar", b.get("visible")).is_err() {
        // Gone on the server: what this computer shows of it goes as well.
        if scope == "this" {
            s.remove(account, "calendar", &val(occurrence, "/id"))?;
        } else if scope == "series" {
            meetings::drop_occurrences(s, account, id)?;
        }
    }
    Ok(done(scope))
}

fn in_store(s: &Store, account: &str, b: &Value, id: &str, scope: &str) -> Result<Value> {
    if scope == "series" {
        execute_now(
            s,
            account,
            json!({"op":"remove-item","kind":"calendar","id":id,"body":{}}),
        )?;
        meetings::drop_occurrences(s, account, id)?;
        return Ok(done(scope));
    }
    let occurrence = &b["occurrence"];
    let master = calendar_master(s, account, id, &b["calendar"])?;
    if master["davReadOnly"] == true
        || master["isOrganizer"] == false && scope == "following"
        || s.calendars(account)?
            .iter()
            .any(|c| c["id"] == master["calendarId"] && c["canEdit"] == false)
    {
        return Err(read_only().into());
    }
    let day = recurrence::occurrence_day(&master, occurrence)
        .ok_or(crate::i18n::tr("Check the event's dates."))?;
    let rest = recurrence::ended_before(&master["recurrence"], day);
    if scope == "following" && rest.is_none() {
        return in_store(s, account, b, id, "series");
    }
    let name = format!("{id}@{day}");
    if id.starts_with("dav:") {
        let config = s.config(account)?;
        let request = json!({"op":"organizer","provider":"caldav","kind":"calendar","id":name,
            "calendar":master["calendarId"],"etag":revision(&master),"remove":true,
            "occurrence":part(&master, occurrence, scope)?});
        organizer_queue::ask_now(s, account, &config, request)?;
        return Ok(done(scope));
    }
    let config = if account == crate::calendar::LOCAL {
        Value::Null
    } else {
        s.config(account)?
    };
    let _lock = s.lock_event(account, &name);
    let mut warning = None;
    if scope == "this" {
        let stored = s.record_if_present(account, "calendar", &name)?;
        let mut gone = recurrence::taken_out(stored.as_ref().unwrap_or(occurrence));
        gone["id"] = json!(name);
        gone["seriesMasterId"] = json!(id);
        if account != crate::calendar::LOCAL && !crate::invitation::people(&master).is_empty() {
            if stored.is_none() {
                // The people invited are told about this date alone.
                let mut one = occurrence.clone();
                one["id"] = json!(name);
                one["type"] = json!("exception");
                one["recurrence"] = Value::Null;
                one["originalStart"] = gone["originalStart"].clone();
                if let Some(fields) = one.as_object_mut() {
                    fields.remove(crate::calendar::EXPANDED_MARKER);
                }
                s.save_item(account, "calendar", one)?;
            }
            gone["cancelNote"] = b["cancelNote"].clone();
            match meetings::organize(s, account, &config, &name, true, &mut gone) {
                Ok(told) => warning = told,
                Err(e) => {
                    if stored.is_none() {
                        s.remove(account, "calendar", &name)?;
                    }
                    return Err(e);
                }
            }
        }
        if let Some(fields) = gone.as_object_mut() {
            fields.remove("cancelNote");
        }
        s.save_item(account, "calendar", gone)?;
    } else {
        let mut ended = master.clone();
        ended["recurrence"] = rest.unwrap_or_default();
        if account != crate::calendar::LOCAL {
            warning = meetings::organize(s, account, &config, id, false, &mut ended)?;
        }
        s.save_item(account, "calendar", ended)?;
        for e in s.events(account)? {
            let later = recurrence::occurrence_day(&master, &e).is_some_and(|d| d >= day);
            if val(&e, "/seriesMasterId") == id && later {
                s.remove(account, "calendar", &val(&e, "/id"))?;
            }
        }
    }
    let mut answer = done(scope);
    if let Some(warning) = warning {
        answer["note"] = json!(warning);
    }
    Ok(answer)
}

/// The occurrence a CalDAV change is about, by its place in the series.
pub(super) fn part(master: &Value, occurrence: &Value, scope: &str) -> Result<Value> {
    let bad = || crate::i18n::tr("Check the event's dates.");
    let day = recurrence::occurrence_day(master, occurrence).ok_or_else(bad)?;
    let mut original = occurrence.clone();
    if !occurrence["originalStart"].is_null() {
        original["start"] = occurrence["originalStart"].clone();
    }
    let at = crate::calendar::event_in(
        &Utc,
        json!({"id":"at","isAllDay":master["isAllDay"],
        "start":original["start"],"end":original["start"]}),
    )
    .map(|e| e.start.and_utc().to_rfc3339());
    Ok(json!({"master":master["id"],"day":day.to_string(),"at":at,"scope":scope}))
}
