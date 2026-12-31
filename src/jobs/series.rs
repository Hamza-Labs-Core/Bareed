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

fn on_outlook(s: &Store, account: &str) -> Result<bool> {
    Ok(account != crate::calendar::LOCAL && s.config(account)?["provider"] == "outlook")
}

/// The day in the ID this computer gave an occurrence of `master` that it
/// worked out itself. Microsoft knows no such ID.
fn own_day(master: &str, id: &str) -> Option<NaiveDate> {
    id.strip_prefix(master)?.strip_prefix('@')?.parse().ok()
}
/// Marks what stands for a date taken out of a series on the server.
const GAP: &str = "takenOut";

/// What keeps a date that was taken out on the server from showing again: a
/// series kept here still has it, and works out its dates itself. None where
/// no series here has that date.
pub(super) fn gap(s: &Store, account: &str, occurrence: &Value) -> Result<Option<Value>> {
    let master_id = val(occurrence, "/seriesMasterId");
    if master_id.is_empty() {
        return Ok(None);
    }
    let master = s.record_if_present(account, "calendar", &master_id)?;
    let Some(master) = master.filter(crate::calendar::is_series_master) else {
        return Ok(None);
    };
    let mut gone = recurrence::taken_out(occurrence);
    let day = recurrence::occurrence_day(&master, &gone);
    let Some(day) = day.filter(|_| crate::calendar::has_date(&master, &gone)) else {
        return Ok(None);
    };
    // Under the name this computer gives the date: the server's own may still
    // be listed there for a moment, and is pruned after that.
    gone["id"] = json!(format!("{master_id}@{day}"));
    gone["calendarId"] = master["calendarId"].clone();
    gone[GAP] = json!(true);
    Ok(Some(gone))
}
pub(super) fn is_gap(event: &Value) -> bool {
    event[GAP] == true
}
/// Whether a series here would still show the date without `gap`.
pub(super) fn fills_gap(s: &Store, account: &str, gap: &Value) -> bool {
    match s.record_if_present(account, "calendar", &val(gap, "/seriesMasterId")) {
        Ok(master) => master.is_some_and(|m| {
            crate::calendar::is_series_master(&m) && crate::calendar::has_date(&m, gap)
        }),
        Err(_) => true,
    }
}

/// The occurrence of `master` on `day` as Microsoft has it, with its own ID.
/// `shown` is when this computer shows it, if that is known.
fn occurrence_there(
    s: &Store,
    account: &str,
    config: &Value,
    master: &Value,
    calendar: &Value,
    day: NaiveDate,
    shown: &Value,
) -> Result<Value> {
    let unknown = || {
        crate::i18n::tr(
            "This occurrence isn't synced yet. Connect and refresh the calendar, then try again.",
        )
    };
    let start = |v: &Value| crate::calendar::instants(&Utc, &json!({"start":v})).map(|at| at.0);
    let shown = start(&recurrence::moment(shown));
    // One that was moved is listed where it is now.
    let near = shown.map_or(day, |at| at.date_naive());
    let around = |days: i64| {
        let date = near + chrono::Duration::days(days);
        format!("{date}T00:00:00Z")
    };
    let master_id = val(master, "/id");
    if master_id.is_empty() {
        return Err(unknown().into());
    }
    // Wide enough for every time zone the series may be in.
    let answer = require_connection().and_then(|()| {
        call_value(
            s,
            config,
            json!({"op":"organizer","kind":"calendar","instances":true,"id":master_id,
                "calendar":calendar,"start":around(-1),"end":around(2)}),
        )
    });
    let answer = answer.and_then(|answer| {
        if matches!(answer["status"].as_u64(), Some(404 | 410)) {
            // The whole series is unknown there.
            return Err(unknown().into());
        }
        checked(answer)
    });
    let answer = match answer {
        Err(e) if organizer_queue::may_wait(e.as_ref()) => return Err(unknown().into()),
        answer => answer?,
    };
    let all = answer["instances"].as_array();
    let mut found = all.into_iter().flatten().filter(|one| {
        !val(one, "/id").is_empty()
            && recurrence::occurrence_day(master, one) == Some(day)
            // One that moved there is not the one the user sees.
            && (master["isAllDay"] == true || shown.is_none() || start(&one["start"]) == shown)
    });
    let one = found.next().filter(|_| found.next().is_none()).cloned();
    tracing::info!(
        event = "calendar.occurrence.resolved",
        provider = "graph",
        instances = all.map_or(0, Vec::len),
        found = one.is_some()
    );
    let mut one = one.ok_or_else(unknown)?;
    if one["seriesMasterId"].is_null() {
        one["seriesMasterId"] = json!(master_id);
    }
    for field in ["calendarId", "calendarName", "calendarColor"] {
        one[field] = master[field].clone();
    }
    shared_calendars::discreet(s, account, &mut one)?;
    Ok(one)
}
/// Gives an edit of an occurrence that this computer worked out itself the ID
/// and version Microsoft has for it, and keeps that occurrence here.
pub(super) fn name_occurrence(s: &Store, account: &str, b: &mut Value) -> Result<()> {
    let (id, master) = (val(b, "/id"), val(b, "/seriesMasterId"));
    let Some(day) = own_day(&master, &id).filter(|_| !master.is_empty()) else {
        return Ok(());
    };
    if !on_outlook(s, account)? {
        return Ok(());
    }
    let known = s
        .record_if_present(account, "calendar", &master)?
        .unwrap_or_default();
    if b["etag"].is_string() && b["etag"] != revision(&known) {
        return Err(crate::i18n::tr(
            "This event changed remotely. Refresh and reopen it before editing.",
        )
        .into());
    }
    let config = s.config(account)?;
    let calendar = &known["calendarId"];
    let one = occurrence_there(
        s,
        account,
        &config,
        &known,
        calendar,
        day,
        &b["originalStart"],
    )?;
    b["id"] = one["id"].clone();
    b["etag"] = revision(&one);
    s.save_item(account, "calendar", one)?;
    Ok(())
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
    let outlook = on_outlook(s, account)?;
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

/// Makes sure that Microsoft still has the occurrence a series is split at, and
/// that the series may be ended there, before anything is written: a new series
/// from a date that is gone would stand for nothing.
fn still_there(s: &Store, account: &str, split: &Value) -> Result<()> {
    let config = s.config(account)?;
    let master_id = required(split, "/seriesMasterId")?;
    let (calendar, occurrence) = (&split["calendar"], &split["occurrence"]);
    let locked = s
        .calendars(account)?
        .iter()
        .any(|c| c["id"] == *calendar && c["canEdit"] == false);
    if locked {
        return Err(read_only().into());
    }
    let master = calendar_master(s, account, &master_id, calendar)?;
    if master["isOrganizer"] == false {
        return Err(read_only().into());
    }
    let day = own_day(&master_id, &val(occurrence, "/id"))
        .or_else(|| recurrence::occurrence_day(&master, occurrence))
        .ok_or(crate::i18n::tr("Check the event's dates."))?;
    let shown = &occurrence["start"];
    let one = occurrence_there(s, account, &config, &master, calendar, day, shown)?;
    if one["davReadOnly"] == true {
        return Err(read_only().into());
    }
    Ok(())
}

/// Saves the rest of a series as a series of its own, then ends the old one.
/// In this order a failure leaves both, never neither.
pub(super) fn split(s: &Store, account: &str, b: &Value) -> Result<Value> {
    let mut body = b["body"].clone();
    let remote = on_outlook(s, account)? || val(&b["split"], "/seriesMasterId").starts_with("dav:");
    if remote {
        // Both halves are written on the server or neither is: a new series
        // that waited for a connection would stand beside the whole old one.
        require_connection()?;
        body["sendNow"] = json!(true);
    }
    if on_outlook(s, account)? {
        still_there(s, account, &b["split"])?;
    }
    let saved = execute_now(
        s,
        account,
        json!({"op":"item","kind":"calendar","body":body}),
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

/// Takes out of a series kept here what Microsoft ended or deleted: this
/// computer works out the dates of such a series itself, and a refresh reads
/// only the days in view. What is left of it ends before a day by a new rule;
/// without one all of it goes. `left` is the series as it was, that day and
/// that rule; `answer` is what Microsoft said of the change.
fn ended_here(
    s: &Store,
    account: &str,
    id: &str,
    left: Option<&(Value, NaiveDate, Value)>,
    answer: &Value,
) -> Result<()> {
    let kept = s.record_if_present(account, "calendar", id)?;
    let was_here = kept.is_some();
    let Some((master, day, rule)) = left else {
        meetings::drop_occurrences(s, account, id)?;
        if was_here {
            s.remove(account, "calendar", id)?;
        }
        log_kept("removed", was_here);
        return Ok(());
    };
    if let Some(mut kept) = kept.filter(crate::calendar::is_series_master) {
        kept["recurrence"] = rule.clone();
        if val(answer, "/id") == id {
            for version in ["@odata.etag", "changeKey"] {
                if !answer[version].is_null() {
                    kept[version] = answer[version].clone();
                }
            }
        }
        s.save_item(account, "calendar", kept)?;
    }
    for e in s.events(account)? {
        let later = recurrence::occurrence_day(master, &e).is_some_and(|d| d >= *day);
        if val(&e, "/seriesMasterId") == id && later {
            s.remove(account, "calendar", &val(&e, "/id"))?;
        }
    }
    log_kept("ended", was_here);
    Ok(())
}

/// Brings a series kept here in line with the whole series as it was just
/// saved: left as it was, it would go on showing its old dates. `same_dates`
/// when neither its rule nor its time changed: Microsoft then keeps the dates
/// that were changed or deleted one by one, and so does this computer.
pub(super) fn saved_here(
    s: &Store,
    account: &str,
    id: &str,
    answer: &Value,
    same_dates: bool,
) -> Result<()> {
    let kept = s.record_if_present(account, "calendar", id)?;
    let Some(mut kept) = kept.filter(crate::calendar::is_series_master) else {
        return Ok(());
    };
    for e in s.events(account)? {
        let own = same_dates && e["type"] == "exception";
        if val(&e, "/seriesMasterId") == id && !own {
            s.remove(account, "calendar", &val(&e, "/id"))?;
        }
    }
    let whole = val(answer, "/id") == id && crate::calendar::is_series_master(answer);
    match (kept.as_object_mut(), answer.as_object()) {
        (Some(kept), Some(answer)) if whole => kept.extend(answer.clone()),
        // Not told what it is now: a refresh lists its dates.
        _ => {
            s.remove(account, "calendar", id)?;
            log_kept("removed", true);
            return Ok(());
        }
    }
    shared_calendars::discreet(s, account, &mut kept)?;
    s.save_item(account, "calendar", kept)?;
    log_kept("updated", true);
    Ok(())
}
fn log_kept(change: &str, was_here: bool) {
    tracing::debug!(
        event = "calendar.series.kept_copy",
        provider = "graph",
        change,
        was_here
    );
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
    let mut occurrence = b["occurrence"].clone();
    if s.calendars(account)?
        .iter()
        .any(|c| c["id"] == *calendar && c["canEdit"] == false)
    {
        return Err(read_only().into());
    }
    let own = own_day(id, &val(&occurrence, "/id"));
    if let Some(day) = own.filter(|_| scope == "this") {
        let master = s
            .record_if_present(account, "calendar", id)?
            .unwrap_or_default();
        let shown = &occurrence["start"];
        occurrence = occurrence_there(s, account, &config, &master, calendar, day, shown)?;
        if occurrence["davReadOnly"] == true {
            return Err(read_only().into());
        }
    }
    let mut request = json!({"op":"organizer","kind":"calendar","calendar":calendar,"remove":true});
    if b["cancelNote"].is_string() {
        request["body"] = json!({"cancelNote":b["cancelNote"]});
    }
    // Where a series that goes on until then ends, and its new rule.
    let mut left = None;
    if scope == "this" {
        request["id"] = json!(required(&occurrence, "/id")?);
        request["etag"] = revision(&occurrence);
    } else {
        let master = calendar_master(s, account, id, calendar)?;
        request["id"] = json!(id);
        request["etag"] = revision(&master);
        if scope == "following" {
            if master["isOrganizer"] == false {
                return Err(read_only().into());
            }
            let day = recurrence::occurrence_day(&master, &occurrence)
                .ok_or(crate::i18n::tr("Check the event's dates."))?;
            if let Some(rule) = recurrence::ended_before(&master["recurrence"], day) {
                request["remove"] = json!(false);
                request["body"] = json!({"recurrence":rule});
                left = Some((master, day, rule));
            }
        }
    }
    let answer = organizer_queue::ask_now(s, account, &config, request)?;
    // Before the refresh, which may fail and reads only the days in view: a
    // series that is here too would show again what is gone.
    if scope != "this" {
        ended_here(s, account, id, left.as_ref(), &answer)?;
    } else if let Some(gap) = gap(s, account, &occurrence)? {
        s.save_item(account, "calendar", gap)?;
    }
    let refreshed = refresh_organizer_range(s, account, "calendar", b.get("visible"));
    if refreshed.is_err() && scope == "this" {
        // Gone on the server: what this computer shows of it goes as well.
        let one = val(&occurrence, "/id");
        if s.record_if_present(account, "calendar", &one)?.is_some() {
            s.remove(account, "calendar", &one)?;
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
    let start = recurrence::original_start(occurrence);
    let at = crate::calendar::event_in(
        &Utc,
        json!({"id":"at","isAllDay":master["isAllDay"],"start":start,"end":start}),
    )
    .map(|e| e.start.and_utc().to_rfc3339());
    Ok(json!({"master":master["id"],"day":day.to_string(),"at":at,"scope":scope}))
}
