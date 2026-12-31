//! Repeating events and meetings on a CalDAV server. The server keeps one
//! file for a series and its changed occurrences; every change is made in
//! that file and leaves the rest of it alone.
use super::*;
use crate::calendar::{
    ics::{File, Form, Slot, Span},
    recurrence,
};
use crate::invitation::{escape, people, Person};
use chrono::{DateTime, NaiveDateTime, Utc};

/// The addresses that are the user's on this server: only their own meetings
/// can be changed here.
pub(super) fn own_addresses(s: &Store, account: &str, settings: &Value) -> Result<Vec<String>> {
    let config = s.try_config(account)?.unwrap_or_default();
    let mut own = vec![val(&config, "/email"), val(settings, "/user")];
    for list in ["aliases", "providerAliases"] {
        own.extend(
            config[list]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|a| a.as_str().map(str::to_owned)),
        );
    }
    own.retain(|a| a.contains('@'));
    Ok(own)
}

/// Whether an event is changed line by line, instead of written anew.
pub(super) fn applies(old: &Value, v: &Value) -> bool {
    let people = |v: &Value| v["attendees"].as_array().is_some_and(|a| !a.is_empty());
    v["recurrence"].is_object()
        || old["recurrence"].is_object()
        || people(v)
        || people(old)
        || old["organizer"].is_object()
}

/// The date of the series a request is about.
fn slot(request: &Value) -> Result<Slot> {
    let bad = || i18n::tr("Check the event's dates.");
    let part = &request["occurrence"];
    Ok(Slot {
        day: val(part, "/day").parse().map_err(|_| bad())?,
        at: val(part, "/at").parse::<DateTime<Utc>>().ok(),
    })
}

/// The file with the change `request` asks for, or none when nothing of the
/// series is left and the file itself should go.
pub(super) fn changed(
    old: &Value,
    request: &Value,
    changes: &Value,
    me: &Person,
) -> Result<Option<String>> {
    let mut file = File::read(old["davRaw"].as_str().ok_or_else(failed)?);
    let slot = slot(request)?;
    match request["occurrence"]["scope"].as_str() {
        Some("following") => {
            if !file.end_before(slot).ok_or_else(failed)? {
                return Ok(None);
            }
            let master = file.master("VEVENT").ok_or_else(failed)?;
            touch(&mut file, master);
        }
        _ if request["remove"] == true => {
            file.exclude(slot).ok_or_else(failed)?;
            let master = file.master("VEVENT").ok_or_else(failed)?;
            touch(&mut file, master);
        }
        _ => {
            let span = file.occurrence(slot).ok_or_else(failed)?;
            // What the occurrence shows now, to tell what the edit changes.
            let mut before = old.clone();
            if let Some(shown) = request["occurrence"]["shown"].as_object() {
                for (field, value) in shown {
                    before[field] = value.clone();
                }
            }
            let mut after = before.clone();
            for (field, value) in changes.as_object().into_iter().flatten() {
                after[field] = value.clone();
            }
            after["recurrence"] = Value::Null;
            before["recurrence"] = Value::Null;
            write_event(&mut file, span, &before, &after, me)?;
        }
    }
    Ok(Some(file.write()))
}

/// A whole event, new or in place of `old`.
pub(super) fn render(old: &Value, v: &mut Value, operation: &str, me: &Person) -> Result<String> {
    v["iCalUId"] = old
        .get("iCalUId")
        .cloned()
        .unwrap_or_else(|| json!(operation));
    let Some(raw) = old["davRaw"].as_str() else {
        // A plain event first, then what a plain event doesn't have.
        let mut plain = v.clone();
        plain["sequence"] = json!(0);
        let raw = crate::invitation::calendar_file(&plain).ok_or_else(failed)?;
        let mut file = File::read(&raw);
        let span = file.master("VEVENT").ok_or_else(failed)?;
        write_event(&mut file, span, &Value::Null, v, me)?;
        return Ok(file.write());
    };
    let mut file = File::read(raw);
    let span = file.master("VEVENT").ok_or_else(failed)?;
    let start = file
        .find(span, "DTSTART")
        .map(|i| file.rows[i].clone())
        .ok_or_else(failed)?;
    write_event(&mut file, span, old, v, me)?;
    file.follow_start(&start);
    Ok(file.write())
}

/// Marks the event as a newer version of itself.
fn touch(file: &mut File, span: Span) -> Span {
    let sequence = file
        .find(span, "SEQUENCE")
        .and_then(|i| file.rows[i].value().trim().parse::<i64>().ok())
        .map_or(0, |n| n.saturating_add(1));
    let span = file.set(span, &format!("SEQUENCE:{sequence}"));
    file.set(
        span,
        &format!("DTSTAMP:{}", Utc::now().format("%Y%m%dT%H%M%SZ")),
    )
}

/// `DTSTART` or `DTEND` for one of the event's times: in the zone its line
/// already names, in UTC for an event that doesn't repeat, else in its zone.
fn time_line(file: &mut File, span: Span, name: &str, before: &Value, v: &Value) -> Result<String> {
    let bad = || i18n::tr("Check the event's dates.");
    let field = if name == "DTSTART" { "start" } else { "end" };
    let zone = val(v, &format!("/{field}/timeZone"));
    let text = val(v, &format!("/{field}/dateTime"));
    let wall = NaiveDateTime::parse_from_str(text.get(..19).ok_or_else(bad)?, "%Y-%m-%dT%H:%M:%S")
        .map_err(|_| bad())?;
    if v["isAllDay"] == true {
        return Ok(format!("{name}{}", Form::Date.write(wall)));
    }
    // The end may have no line of its own, with a DURATION in its place.
    let row = file
        .find(span, name)
        .or_else(|| file.find(span, "DTSTART"))
        .map(|i| file.rows[i].clone());
    let form = row.as_ref().map(Form::of);
    if let Some(form @ Form::Zoned(_)) = &form {
        if before[field]["timeZone"] == v[field]["timeZone"] {
            return Ok(format!("{name}{}", form.write(wall)));
        }
    }
    let at = crate::zones::instant(wall, &zone).ok_or_else(bad)?;
    let series = v["recurrence"].is_object() || file.find(span, "RECURRENCE-ID").is_some();
    match crate::zones::iana(&zone).filter(|z| series && *z != "UTC") {
        Some(iana) => {
            file.name_zone(iana, wall.date());
            Ok(format!("{name}{}", Form::Zoned(iana.into()).write(wall)))
        }
        None => Ok(format!("{name}{}", Form::Utc.write(at.naive_utc()))),
    }
}

/// Where the event is after lines were put in before it.
fn again(file: &File, id: Option<&str>) -> Option<Span> {
    file.spans("VEVENT").into_iter().find(|s| {
        file.find(*s, "RECURRENCE-ID")
            .map(|i| file.rows[i].text.as_str())
            == id
    })
}

/// Writes the fields in which `v` differs from `before`.
fn write_event(file: &mut File, span: Span, before: &Value, v: &Value, me: &Person) -> Result<()> {
    let differs = |field: &str| before.is_null() || before[field] != v[field];
    let id = file
        .find(span, "RECURRENCE-ID")
        .map(|i| file.rows[i].text.clone());
    let mut span = span;
    if differs("start") || differs("end") || differs("isAllDay") || before.is_null() {
        for name in ["DTSTART", "DTEND"] {
            let line = time_line(file, span, name, before, v)?;
            span = again(file, id.as_deref()).ok_or_else(failed)?;
            if name == "DTEND" {
                span = file.remove(span, "DURATION");
            }
            span = file.set(span, &line);
        }
    }
    let text = |field: &str| escape(&val(v, field));
    if differs("subject") {
        span = file.set(span, &format!("SUMMARY:{}", text("/subject")));
    }
    if differs("location") {
        span = match text("/location/displayName") {
            place if place.trim().is_empty() => file.remove(span, "LOCATION"),
            place => file.set(span, &format!("LOCATION:{place}")),
        };
    }
    if differs("body") {
        // The same text in HTML would bring the old one back elsewhere.
        span = file.remove(span, "X-ALT-DESC");
        let agenda = escape(&crate::calendar::editor::agenda(v));
        span = if agenda.is_empty() {
            file.remove(span, "DESCRIPTION")
        } else {
            file.set(span, &format!("DESCRIPTION:{agenda}"))
        };
    }
    if differs("sensitivity") {
        span = match v["sensitivity"].as_str() {
            Some("private" | "personal") => file.set(span, "CLASS:PRIVATE"),
            Some("confidential") => file.set(span, "CLASS:CONFIDENTIAL"),
            _ => file.remove(span, "CLASS"),
        };
    }
    if differs("showAs") {
        span = file.remove(span, "X-MICROSOFT-CDO-BUSYSTATUS");
        span = file.set(
            span,
            if v["showAs"] == "free" {
                "TRANSP:TRANSPARENT"
            } else {
                "TRANSP:OPAQUE"
            },
        );
    }
    if differs("recurrence") {
        span = match &v["recurrence"] {
            Value::Null => {
                span = file.remove(span, "EXDATE");
                file.remove(span, "RRULE")
            }
            rule => {
                let zone = val(v, "/start/timeZone");
                let rule = recurrence::rrule(rule, v["isAllDay"] == true, &zone)
                    .ok_or(i18n::tr("Choose a repeat schedule."))?;
                file.set(span, &format!("RRULE:{rule}"))
            }
        };
    }
    if differs("attendees") {
        span = write_people(file, span, v, me)?;
    }
    touch(file, span);
    Ok(())
}

/// The people invited: those already in the event keep their line, with their
/// answer and whatever else it says.
fn write_people(file: &mut File, span: Span, v: &Value, me: &Person) -> Result<Span> {
    let address = |text: &str| {
        let text = text.trim();
        let bare = match text.get(..7) {
            Some(head) if head.eq_ignore_ascii_case("mailto:") => &text[7..],
            _ => text,
        };
        bare.to_lowercase()
    };
    let there: Vec<String> = file
        .own(span)
        .into_iter()
        .filter(|i| file.rows[*i].name() == "ATTENDEE")
        .map(|i| file.rows[i].text.clone())
        .collect();
    let invited = people(v);
    let mut span = file.remove(span, "ATTENDEE");
    if invited.is_empty() {
        return Ok(file.remove(span, "ORGANIZER"));
    }
    if file.find(span, "ORGANIZER").is_none() {
        if me.address.is_empty() {
            return Err(i18n::tr(
                "Inviting people needs a connected mailbox to send the invitations from.",
            )
            .into());
        }
        span = file.add(
            span,
            &format!("ORGANIZER{}:mailto:{}", named(me), me.address),
        );
    }
    for person in &invited {
        let role = if person.kind == "optional" {
            "OPT-PARTICIPANT"
        } else {
            "REQ-PARTICIPANT"
        };
        let kept = there
            .iter()
            .map(|text| crate::calendar::ics::Row::new(text))
            .find(|row| address(row.value()) == person.address.to_lowercase());
        let line = match kept {
            Some(row) => {
                let was = row
                    .param("ROLE")
                    .unwrap_or_else(|| "REQ-PARTICIPANT".into());
                let optional = matches!(
                    was.to_ascii_uppercase().as_str(),
                    "OPT-PARTICIPANT" | "NON-PARTICIPANT"
                );
                if optional == (person.kind == "optional") || person.kind == "resource" {
                    row.text
                } else if row.param("ROLE").is_some() {
                    row.text
                        .replacen(&format!("ROLE={was}"), &format!("ROLE={role}"), 1)
                } else {
                    row.text
                        .replacen("ATTENDEE", &format!("ATTENDEE;ROLE={role}"), 1)
                }
            }
            None => {
                let kind = if person.kind == "resource" {
                    ";CUTYPE=ROOM"
                } else {
                    ""
                };
                format!(
                    "ATTENDEE;ROLE={role}{kind};PARTSTAT=NEEDS-ACTION;RSVP=TRUE{}:mailto:{}",
                    named(person),
                    person.address
                )
            }
        };
        span = file.add(span, &line);
    }
    Ok(span)
}
fn named(person: &Person) -> String {
    let clean: String = person
        .name
        .chars()
        .filter(|c| !c.is_control() && *c != '"')
        .collect();
    if clean.trim().is_empty() {
        String::new()
    } else {
        format!(";CN=\"{}\"", clean.trim())
    }
}

/// The records of the occurrences a file changes or leaves out of `series`.
pub(super) fn occurrences(series: &Value, m: &crate::invitation::Meeting) -> Vec<Value> {
    if !series["recurrence"].is_object() {
        return vec![];
    }
    let id = val(series, "/id");
    let mut out = vec![];
    let mut one = |mut record: Value| {
        record["seriesMasterId"] = json!(id);
        record["type"] = json!("exception");
        record["recurrence"] = Value::Null;
        let Some(day) = recurrence::occurrence_day(series, &record) else {
            return;
        };
        record["id"] = json!(format!("{id}@{day}"));
        for field in [
            "calendarId",
            "calendarName",
            "calendarColor",
            "iCalUId",
            "@odata.etag",
            "davReadOnly",
            "isOrganizer",
            "responseRequested",
            "organizer",
        ] {
            if record[field].is_null() && !series[field].is_null() {
                record[field] = series[field].clone();
            }
        }
        out.push(record);
    };
    for changed in &m.changed {
        if changed.start.is_some() && changed.end.is_some() {
            one(changed.calendar_record());
        }
    }
    for at in m.left_out() {
        let at = at.to_json();
        one(
            json!({"subject":series["subject"],"isAllDay":series["isAllDay"],"isCancelled":true,
            "isReminderOn":false,"start":at,"end":at,"originalStart":at}),
        );
    }
    out
}
