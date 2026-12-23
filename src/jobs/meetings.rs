//! Meetings by mail, for every mailbox Microsoft doesn't answer for: what an
//! invitation says, the answer to it, and the user's own invitations. The
//! mail goes through the ordinary send, so it waits in the Outbox when
//! offline and keeps a copy in Sent. The calendar kept with the account
//! changes only once the mail is on its way.
use super::*;
use crate::invitation::{self as ics, Meeting, Person};

const FAR: usize = 3;

/// The calendar's own event for a meeting. The organizer has to be the same:
/// knowing a meeting's ID gives nobody else a say in it.
fn kept(s: &Store, account: &str, m: &Meeting) -> Result<Option<Value>> {
    if m.uid.is_empty() {
        return Ok(None);
    }
    let organizer = m.organizer.as_ref().map(|o| o.address.to_lowercase()).unwrap_or_default();
    let at = m.occurrence.as_ref().and_then(ics::Moment::instant);
    Ok(s.events(account)?.into_iter().find(|e| {
        val(e, "/iCalUId") == m.uid
            && val(e, "/organizer/emailAddress/address").to_lowercase() == organizer
            && match at {
                // An answer to one occurrence concerns that one only.
                Some(at) => val(e, "/occurrenceOf") == at.to_rfc3339(),
                None => val(e, "/occurrenceOf").is_empty() && val(e, "/seriesMasterId").is_empty(),
            }
    }))
}
fn master(s: &Store, account: &str, m: &Meeting) -> Result<Option<Value>> {
    kept(s, account, &Meeting { occurrence: None, ..m.clone() })
}

/// Adds what the reading pane shows about a message's meeting: when, where,
/// who, what clashes with it, and what the user already did about it.
pub(crate) fn describe(s: &Store, account: &str, record: &mut Value) -> Result<()> {
    let config = s.config(account)?;
    let mut meeting = record["meeting"].clone();
    if config["provider"] == "outlook" {
        if meeting["invitation"] != true {
            return Ok(());
        }
        // Checked before Bareed kept the details: the calendar has them.
        if let Some(event) = s.record_if_present(account, "calendar", &val(&meeting, "/event"))? {
            for field in ["start", "end", "isAllDay", "location", "organizer", "allowNewTimeProposals"] {
                if meeting[field].is_null() {
                    meeting[field] = event[field].clone();
                }
            }
            let response = val(&event, "/responseStatus/response");
            meeting["answered"] = json!(match response.as_str() {
                "accepted" => "accept",
                "tentativelyAccepted" => "tentativelyAccept",
                "declined" => "decline",
                _ => "",
            });
        }
    } else {
        let Some(m) = ics::file(&record["attachments"]).and_then(|f| ics::read(&f)) else { return Ok(()) };
        if m.uid.is_empty() || m.start.is_none() || !matches!(m.method.as_str(), "" | "REQUEST" | "CANCEL" | "REPLY" | "COUNTER") {
            return Ok(());
        }
        let own = s.own_addresses(account)?;
        let answered = meeting.clone();
        meeting = m.to_json();
        for field in ["answered", "proposed"] {
            if !answered[field].is_null() {
                meeting[field] = answered[field].clone();
            }
        }
        let kept = kept(s, account, &m)?;
        let newer = kept.as_ref().and_then(|e| e["sequence"].as_i64()).unwrap_or(-1);
        meeting["invitation"] = json!(m.invites(&own) && newer <= m.sequence);
        meeting["state"] = json!(match (m.method.as_str(), &kept) {
            ("REPLY", _) => "reply",
            ("COUNTER", _) => "counter",
            _ if newer > m.sequence => "outdated",
            _ if m.cancelled => "cancelled",
            (_, Some(_)) if newer < m.sequence => "update",
            _ => "",
        });
        meeting["kept"] = json!(kept.is_some() || m.occurrence.is_some() && master(s, account, &m)?.is_some());
        if m.method == "REPLY" || m.method == "COUNTER" {
            // Whoever sent the message answers for themselves only.
            let from = val(record, "/from/emailAddress/address");
            meeting["comment"] = json!(m.comment);
            match m.attendees.iter().find(|a| a.address.eq_ignore_ascii_case(&from)) {
                Some(a) => {
                    meeting["from"] = json!(if a.name.is_empty() { &a.address } else { &a.name });
                    meeting["response"] = json!(a.response);
                    let mine = own_event(s, account, &m)?;
                    meeting["unrecorded"] = json!(mine.is_some_and(|e| status_of(&e, &a.address).is_some_and(|r| r != a.response)));
                }
                None => return Ok(()),
            }
        }
    }
    if meeting["invitation"] == true {
        meeting["conflicts"] = json!(conflicts(s, account, &meeting)?);
    }
    record["meeting"] = meeting;
    Ok(())
}

/// The user's other events at the time of `meeting`, by title.
fn conflicts(s: &Store, account: &str, meeting: &Value) -> Result<Vec<String>> {
    const THIS: &str = "\u{1}this";
    if meeting["isAllDay"] == true {
        return Ok(vec![]);
    }
    let zone = crate::zones::local();
    let Some((from, to)) = crate::calendar::instants(&Utc, meeting) else { return Ok(vec![]) };
    if to < Utc::now() || to - from > chrono::Duration::days(31) {
        return Ok(vec![]);
    }
    let day = |t: DateTime<Utc>| crate::zones::wall_clock_in(t, &zone).map(|t| t.date());
    let (Some(first), Some(last)) = (day(from), day(to)) else { return Ok(vec![]) };
    let (uid, event) = (val(meeting, "/iCalUId"), val(meeting, "/event"));
    let mut events = s.events(account)?;
    if account != crate::calendar::LOCAL {
        events.extend(s.events(crate::calendar::LOCAL)?);
    }
    events.retain(|e| {
        (uid.is_empty() || val(e, "/iCalUId") != uid)
            && (event.is_empty() || val(e, "/id") != event && val(e, "/seriesMasterId") != event)
            && e["showAs"] != "free"
            && e["responseStatus"]["response"] != "declined"
    });
    events.push(json!({"id":THIS,"subject":"","start":meeting["start"],"end":meeting["end"]}));
    let range = crate::calendar::range(first, last + chrono::Duration::days(1), first, "", events.into_iter().map(Ok))?;
    let all: Vec<_> = range.days.iter().flat_map(|d| &d.events).collect();
    let Some(this) = all.iter().find(|e| e.id == THIS) else { return Ok(vec![]) };
    let mut seen = HashSet::new();
    Ok(all
        .iter()
        .filter(|e| e.id != THIS && e.start < this.end && e.end > this.start && e.raw["isCancelled"] != true)
        .filter(|e| !crate::calendar::is_all_day(e) || matches!(e.raw["showAs"].as_str(), Some("busy" | "oof")))
        .filter(|e| seen.insert(e.id.clone()))
        .take(FAR + 1)
        .map(|e| e.subject.clone())
        .collect())
}

/// Fetches the calendar file of a message that came without its files, and
/// notes on the user's own meeting what an attendee answered.
pub(super) fn check(s: &Store, account: &str, id: &str) -> Result<Value> {
    let mut message = s.record(account, "Mail", id)?;
    if !message["attachments"].is_array() {
        download_attachments(s, account, id)?;
        message = s.record(account, "Mail", id)?;
    }
    let Some(m) = ics::file(&message["attachments"]).and_then(|f| ics::read(&f)).filter(|m| m.method == "REPLY") else {
        return Ok(json!({"ok":true}));
    };
    let from = val(&message, "/from/emailAddress/address");
    let (Some(event), Some(who)) = (own_event(s, account, &m)?, m.attendees.iter().find(|a| a.address.eq_ignore_ascii_case(&from))) else {
        return Ok(json!({"ok":true}));
    };
    let id = val(&event, "/id");
    let _guard = s.lock_event(account, &id);
    let Some(mut event) = s.record_if_present(account, "calendar", &id)? else { return Ok(json!({"ok":true})) };
    for a in event["attendees"].as_array_mut().into_iter().flatten() {
        if val(a, "/emailAddress/address").eq_ignore_ascii_case(&who.address) {
            a["status"] = json!({"response":who.response});
        }
    }
    s.save_item(account, "calendar", event)?;
    Ok(json!({"ok":true}))
}
/// The meeting the user organizes that an answer is about.
fn own_event(s: &Store, account: &str, m: &Meeting) -> Result<Option<Value>> {
    Ok(s.events(account)?.into_iter().find(|e| {
        e["isOrganizer"] == true && val(e, "/iCalUId") == m.uid && e["sequence"].as_i64().unwrap_or(0) == m.sequence
    }))
}
fn status_of(event: &Value, address: &str) -> Option<String> {
    let a = event["attendees"].as_array()?.iter().find(|a| val(a, "/emailAddress/address").eq_ignore_ascii_case(address))?;
    let response = val(a, "/status/response");
    Some(if response.is_empty() { "none".into() } else { response })
}

/// Sends a meeting message. An error means nothing went and nothing changes.
fn send(s: &Store, account: &str, config: &Value, mut draft: Value, method: &str, text: String) -> Result<Value> {
    if config["provider"] == "proton-native" {
        // Proton builds the message itself: the calendar goes as its file.
        use base64::Engine;
        draft["attachments"] = json!([{"name":"invite.ics","contentType":"text/calendar",
            "contentBytes":base64::engine::general_purpose::STANDARD.encode(text)}]);
    } else {
        draft["calendar"] = json!({"method":method,"text":text});
    }
    // Inside a job already: its lock on the mailbox covers this too.
    let result = run(s, account, json!({"op":"send","body":draft}))?;
    if result["ok"] == true || result["queued"] == true {
        return Ok(result);
    }
    let error = val(&result, "/error");
    if result["uncertain"] != true {
        // Certainly not sent: a leftover draft would only send it twice.
        let id = val(&result, "/draftId");
        if !id.is_empty() {
            let _ = s.remove(account, "drafts", &id);
        }
    }
    Err(if error.is_empty() { crate::i18n::tr("The response could not be sent.").into() } else { error.into() })
}

/// Answers an invitation of a mailbox that has no calendar service: the
/// answer goes to the organizer as mail, then the meeting is put in, changed
/// in, or taken out of the calendar kept with the account.
pub(super) fn answer(s: &Store, account: &str, config: &Value, b: &Value) -> Result<Value> {
    let response = val(b, "/response");
    let message_id = match val(b, "/message") {
        id if !id.is_empty() => id,
        _ => val(&s.record(account, "calendar", &required(b, "/event")?)?, "/invitationMessage"),
    };
    let message = s
        .record_if_present(account, "Mail", &message_id)?
        .ok_or(crate::i18n::tr("The invitation is no longer in this mailbox, so Bareed can't answer it."))?;
    let m = ics::file(&message["attachments"])
        .and_then(|f| ics::read(&f))
        .ok_or(crate::i18n::tr("This message has no meeting Bareed can answer."))?;
    let own = s.own_addresses(account)?;
    // One answer at a time, so two quick clicks can't send two.
    let _guard = s.lock_event(account, &format!("meeting/{}", m.uid));
    let old = kept(s, account, &m)?;
    if response == "remove" {
        if !m.cancelled {
            return Err(crate::i18n::tr("This meeting wasn't cancelled.").into());
        }
        match (&m.occurrence, old) {
            (_, Some(event)) => {
                s.remove(account, "calendar", &val(&event, "/id"))?;
            }
            (Some(_), None) => {
                if let Some(series) = master(s, account, &m)? {
                    s.save_item(account, "calendar", exception(&m, &series, json!({"isCancelled":true})))?;
                }
            }
            _ => {}
        }
        return Ok(json!({"ok":true,"response":response}));
    }
    if !m.invites(&own) {
        return Err(crate::i18n::tr("This message has no meeting Bareed can answer.").into());
    }
    if old.as_ref().is_some_and(|e| e["sequence"].as_i64().unwrap_or(0) > m.sequence) {
        return Err(crate::i18n::tr("This invitation is out of date. Answer the newer one.").into());
    }
    let organizer = m.organizer.clone().unwrap_or_default();
    // Asked through a list or a forward: the account answers for itself.
    let me = m.invited(&own).cloned().unwrap_or_else(|| Person { address: val(config, "/email"), ..Default::default() });
    let me = Person { name: if me.name.is_empty() { val(config, "/displayName") } else { me.name.clone() }, ..me };
    let proposed = match (val(b, "/proposed/start"), val(b, "/proposed/end")) {
        (a, b) if a.is_empty() || b.is_empty() => None,
        (start, end) => {
            let (start, end) = (DateTime::parse_from_rfc3339(&start)?.with_timezone(&Utc), DateTime::parse_from_rfc3339(&end)?.with_timezone(&Utc));
            if end <= start {
                return Err(crate::i18n::tr("End must follow start.").into());
            }
            Some((start, end))
        }
    };
    let comment = val(b, "/comment");
    let mut sent = json!({"ok":true});
    if b["sendResponse"] != false || proposed.is_some() {
        let subject = if m.subject.is_empty() { crate::i18n::tr("(No title)").to_owned() } else { m.subject.clone() };
        let title = match (&proposed, response.as_str()) {
            (Some(_), _) => crate::i18n::tr1("New time proposed: {}", &subject),
            (_, "accept") => crate::i18n::tr1("Accepted: {}", &subject),
            (_, "tentativelyAccept") => crate::i18n::tr1("Tentative: {}", &subject),
            _ => crate::i18n::tr1("Declined: {}", &subject),
        };
        let title: String = title.chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let (method, text) = match proposed {
            Some((start, end)) => ("COUNTER", m.counter(&me, &response, start, end, &comment, Utc::now())),
            None => ("REPLY", m.reply(&me, &response, &comment, Utc::now())),
        };
        let draft = json!({"to":organizer.address,"cc":"","bcc":"","subject":title,
            "body":if comment.trim().is_empty() { title.clone() } else { comment.clone() },
            "replySource":message_id,"fromAddress":me.address});
        sent = send(s, account, config, draft, method, text)?;
    }
    let mut note = json!({"answered":response});
    if let Some((start, end)) = proposed {
        note["proposed"] = json!({"start":start.to_rfc3339(),"end":end.to_rfc3339()});
    }
    s.note_meeting(account, &message_id, &note)?;
    if response == "decline" {
        if let Some(event) = old {
            s.remove(account, "calendar", &val(&event, "/id"))?;
        } else if m.occurrence.is_some() {
            if let Some(series) = master(s, account, &m)? {
                s.save_item(account, "calendar", exception(&m, &series, json!({"isCancelled":true})))?;
            }
        }
    } else {
        let status = if response == "accept" { "accepted" } else { "tentativelyAccepted" };
        keep(s, account, &m, old, &message_id, status)?;
    }
    Ok(json!({"ok":true,"response":response,"queued":sent["queued"],"proposed":!note["proposed"].is_null(),"notice":sent["notice"]}))
}

/// Puts an answered meeting in the account's calendar, or its new version in
/// place of the old one, whose reminder and categories stay.
fn keep(s: &Store, account: &str, m: &Meeting, old: Option<Value>, message: &str, status: &str) -> Result<()> {
    let mut event = m.to_json();
    for field in ["method", "repeats", "originalStart"] {
        event.as_object_mut().unwrap().remove(field);
    }
    event["isOrganizer"] = json!(false);
    event["responseRequested"] = json!(true);
    event["responseStatus"] = json!({"response":status,"time":Utc::now().to_rfc3339()});
    event["invitationMessage"] = json!(message);
    event["showAs"] = json!(if status == "accepted" { "busy" } else { "tentative" });
    event["isReminderOn"] = json!(true);
    event["reminderMinutesBeforeStart"] = json!(15);
    if let Some(rule) = m.recurrence() {
        event["recurrence"] = rule;
    }
    if let Some(old) = &old {
        for field in ["id", "categories", "isReminderOn", "reminderMinutesBeforeStart"] {
            if !old[field].is_null() {
                event[field] = old[field].clone();
            }
        }
    }
    if m.occurrence.is_some() {
        if let Some(series) = master(s, account, m)? {
            event = exception(m, &series, event);
        } else if let Some(at) = m.occurrence.as_ref().and_then(ics::Moment::instant) {
            event["occurrenceOf"] = json!(at.to_rfc3339());
        }
    }
    let id = s.save_item(account, "calendar", event)?;
    // Occurrences the organizer took out of the series.
    if m.occurrence.is_none() {
        let series = json!({"id":id,"subject":m.subject});
        for e in s.events(account)? {
            if val(&e, "/seriesMasterId") == id && e["leftOut"] == true {
                s.remove(account, "calendar", &val(&e, "/id"))?;
            }
        }
        for gone in m.left_out() {
            let one = Meeting { occurrence: Some(gone.clone()), ..m.clone() };
            s.save_item(account, "calendar", exception(&one, &series, json!({"isCancelled":true,"leftOut":true})))?;
        }
    }
    Ok(())
}
/// One occurrence of a kept series, in place of the one the rule draws.
fn exception(m: &Meeting, series: &Value, mut event: Value) -> Value {
    let info = m.to_json();
    for field in ["iCalUId", "sequence", "subject", "location", "isAllDay", "organizer"] {
        if event[field].is_null() {
            event[field] = info[field].clone();
        }
    }
    let at = m.occurrence.as_ref().and_then(ics::Moment::instant);
    let whole = m.occurrence.as_ref().is_some_and(|o| o.all_day);
    if event["isCancelled"] == true {
        // Its own time says nothing; the one it replaces does.
        event["start"] = info["originalStart"].clone();
        event["end"] = info["originalStart"].clone();
    }
    event["type"] = json!("exception");
    event["seriesMasterId"] = series["id"].clone();
    if let Some(at) = at {
        event["occurrenceOf"] = json!(at.to_rfc3339());
        event["originalStart"] = if whole {
            json!(val(&info, "/originalStart/dateTime").chars().take(10).collect::<String>())
        } else {
            json!(at.to_rfc3339())
        };
    }
    event
}

/// Tells the people a user's own meeting invites about it before the
/// calendar kept with the account changes: an invitation, an update when
/// something they see changed, or a cancellation. `event` becomes the record
/// to keep.
pub(super) fn organize(s: &Store, account: &str, config: &Value, id: &str, remove: bool, event: &mut Value) -> Result<()> {
    let old = if id.is_empty() { Value::Null } else { s.record_if_present(account, "calendar", id)?.unwrap_or_default() };
    if !remove {
        // An edit replaces the whole record: what the form has no field for stays.
        for field in [
            "iCalUId", "sequence", "organizer", "isOrganizer", "attendees", "responseStatus", "responseRequested",
            "invitationMessage", "occurrenceOf", "showAs", "isReminderOn", "reminderMinutesBeforeStart",
        ] {
            if event[field].is_null() && !old[field].is_null() {
                event[field] = old[field].clone();
            }
        }
    }
    if old["isOrganizer"] == false {
        return Ok(());
    }
    let (before, now) = (ics::people(&old), if remove { vec![] } else { ics::people(event) });
    if before.is_empty() && now.is_empty() {
        return Ok(());
    }
    let me = Person { name: val(config, "/displayName"), address: val(config, "/email"), ..Default::default() };
    let sequence = old["sequence"].as_i64().map_or(0, |n| n + 1);
    let named = |list: &[Person], p: &Person| list.iter().any(|o| o.address.eq_ignore_ascii_case(&p.address));
    let gone: Vec<Person> = before.iter().filter(|p| !named(&now, p)).cloned().collect();
    let same = ["subject", "start", "end", "isAllDay", "location"].iter().all(|f| old[*f] == event[*f]);
    let news = !now.is_empty() && !(same && gone.is_empty() && now.iter().all(|p| named(&before, p)));
    let deliver = |event: &Value, people: &[Person], cancel: bool| -> Result<()> {
        let subject: String = val(event, "/subject").chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let title = match (cancel, sequence) {
            (true, _) => crate::i18n::tr1("Cancelled: {}", &subject),
            (false, 0) => crate::i18n::tr1("Invitation: {}", &subject),
            _ => crate::i18n::tr1("Updated invitation: {}", &subject),
        };
        let text = ics::organize(event, &me, people, cancel, Utc::now()).ok_or(crate::i18n::tr("Check the event's dates."))?;
        let to = people.iter().map(|p| p.address.as_str()).collect::<Vec<_>>().join(", ");
        let draft = json!({"to":to,"cc":"","bcc":"","subject":title.clone(),"body":title});
        send(s, account, config, draft, if cancel { "CANCEL" } else { "REQUEST" }, text).map(|_| ())
    };
    if !gone.is_empty() && !val(&old, "/iCalUId").is_empty() {
        let over = crate::calendar::instants(&Utc, &old).is_some_and(|(_, end)| end < Utc::now());
        if !(remove && over) {
            let mut last = old.clone();
            last["sequence"] = json!(sequence);
            deliver(&last, &gone, true)?;
        }
    }
    if remove {
        return Ok(());
    }
    if val(event, "/iCalUId").is_empty() {
        let domain = val(config, "/email").rsplit_once('@').map(|(_, d)| d.to_owned()).filter(|d| !d.is_empty() && !d.contains(char::is_whitespace));
        event["iCalUId"] = json!(format!("{}@{}", crate::store::uid(), domain.unwrap_or_else(|| "bareed.localhost".into())));
    }
    event["isOrganizer"] = json!(true);
    event["organizer"] = json!({"emailAddress":{"name":me.name,"address":me.address}});
    if news {
        event["sequence"] = json!(sequence);
        if old["start"] != event["start"] || old["end"] != event["end"] {
            // A new time is a new question.
            for a in event["attendees"].as_array_mut().into_iter().flatten() {
                a["status"] = json!({"response":"none"});
            }
        }
        let record = event.clone();
        deliver(&record, &now, false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests;
