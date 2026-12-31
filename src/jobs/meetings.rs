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
    kept(s, account, &m.about(None))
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
        meeting["kept"] = json!(match &kept {
            Some(e) => e["isCancelled"] != true,
            None => m.occurrence.is_some() && master(s, account, &m)?.is_some(),
        });
        let from = val(record, "/from/emailAddress/address");
        if m.repeats {
            meeting["recurrence"] = m.recurrence().unwrap_or_default();
            meeting["extraDates"] = json!(m.extra_dates);
        }
        for a in meeting["attendees"].as_array_mut().into_iter().flatten() {
            if ics::is_own(&val(a, "/emailAddress/address"), &own) {
                a["me"] = json!(true);
            }
        }
        meeting["changedDates"] = json!(m.changed.len());
        let organizer = m.organizer.as_ref().map(|o| o.address.as_str()).unwrap_or_default();
        if matches!(m.method.as_str(), "" | "REQUEST" | "CANCEL") && !organizer.is_empty() && !from.is_empty() && !organizer.eq_ignore_ascii_case(&from) && !ics::is_own(&from, &own) {
            meeting["sentBy"] = json!(from);
        }
        if let Some(me) = m.invited(&own).filter(|me| cannot_send_from(&config, &me.address)) {
            meeting["silent"] = json!(me.address);
            meeting["account"] = config["email"].clone();
        }
        if m.method == "REPLY" || m.method == "COUNTER" {
            // Whoever sent the message answers for themselves only.
            meeting["comment"] = json!(m.comment);
            match m.attendees.iter().find(|a| a.address.eq_ignore_ascii_case(&from)) {
                Some(a) => {
                    meeting["from"] = json!(if a.name.is_empty() { &a.address } else { &a.name });
                    meeting["response"] = json!(a.response);
                    let mine = own_event(s, account, &m)?;
                    meeting["unrecorded"] = json!(mine.is_some_and(|e| status_of(&e, &m, &a.address, written(&m, record)).is_some_and(|r| r != a.response)));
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
    let out_of_view = s.out_of_view(account)?;
    events.retain(|e| !out_of_view.hides(e));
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
    let at = written(&m, &message);
    if status_of(&event, &m, &who.address, at).is_none() {
        tracing::debug!("Ignoring an inapplicable or superseded meeting reply");
        return Ok(json!({"ok":true}));
    }
    for a in event["attendees"].as_array_mut().into_iter().flatten() {
        if val(a, "/emailAddress/address").eq_ignore_ascii_case(&who.address) {
            a["status"]["response"] = json!(who.response);
            a["status"]["time"] = json!(at.map(|t| t.to_rfc3339()));
            a["status"]["sequence"] = json!(m.sequence);
        }
    }
    s.save_item(account, "calendar", event)?;
    tracing::debug!("Recorded meeting reply");
    Ok(json!({"ok":true}))
}
/// When an answer was written; the mail's own date when it doesn't say.
fn written(m: &Meeting, message: &Value) -> Option<DateTime<Utc>> {
    m.stamp.or_else(|| Some(DateTime::parse_from_rfc3339(message["receivedDateTime"].as_str()?).ok()?.with_timezone(&Utc)))
}
/// The meeting the user organizes that an answer is about.
fn own_event(s: &Store, account: &str, m: &Meeting) -> Result<Option<Value>> {
    if m.occurrence.is_some() {
        // An answer to one date says nothing about the others.
        return Ok(None);
    }
    Ok(s.events(account)?.into_iter().find(|e| {
        e["isOrganizer"] == true
            && val(e, "/iCalUId") == m.uid
            && (m.method == "REPLY" || e["sequence"].as_i64().unwrap_or(0) == m.sequence)
    }))
}
/// Recheck the locked record too. A reply is current only for versions
/// since this guest was invited to this schedule. For legacy records the
/// current version is the earliest one we can safely establish.
fn status_of(
    event: &Value,
    m: &Meeting,
    address: &str,
    at: Option<DateTime<Utc>>,
) -> Option<String> {
    let current = event["sequence"].as_i64().unwrap_or(0);
    if event["isOrganizer"] != true || val(event, "/iCalUId") != m.uid || m.sequence > current {
        return None;
    }
    let a = event["attendees"]
        .as_array()?
        .iter()
        .find(|a| val(a, "/emailAddress/address").eq_ignore_ascii_case(address))?;
    let status = &a["status"];
    let first = status["firstSequence"].as_i64().unwrap_or(current);
    let noted = status["sequence"].as_i64().unwrap_or(first);
    if m.sequence < first || m.sequence < noted {
        return None;
    }
    // RFC 5546 orders by SEQUENCE first, then DTSTAMP within a version.
    if m.sequence == noted
        && status["time"]
            .as_str()
            .and_then(|t| DateTime::parse_from_rfc3339(t).ok())
            .is_some_and(|stamp| at.is_none_or(|at| at < stamp))
    {
        return None;
    }
    let response = val(a, "/status/response");
    Some(if response.is_empty() {
        "none".into()
    } else {
        response
    })
}

/// Proton sends from the account's first address only.
fn cannot_send_from(config: &Value, address: &str) -> bool {
    config["provider"] == "proton-native" && !address.eq_ignore_ascii_case(&val(config, "/email"))
}
/// Why a calendar message for `address` can't go through Proton.
pub(crate) fn proton_sender(proton: &str, address: &str) -> String {
    crate::i18n::tr2("Proton can only send from {}, but {} was invited. Answer without a response to the organizer, or answer in Proton Mail.", &crate::bidi::isolate_ltr(proton), &crate::bidi::isolate_ltr(address))
}

/// Sends a meeting message. An error means nothing went and nothing changes.
/// When it may have reached some people but not all, `warning` says so: the
/// calendar then changes as if it went, since somebody may know already.
fn send(s: &Store, account: &str, config: &Value, mut draft: Value, method: &str, text: String) -> Result<Value> {
    if config["provider"] == "proton-native" {
        // Proton builds the message itself: the calendar goes as its file.
        use base64::Engine;
        // Its type names what it asks, or other programs show a plain file.
        draft["attachments"] = json!([{"name":"invite.ics","contentType":format!("text/calendar; method={method}; charset=utf-8"),
            "contentBytes":base64::engine::general_purpose::STANDARD.encode(text)}]);
    } else {
        draft["calendar"] = json!({"method":method,"text":text});
    }
    // Inside a job already: its lock on the mailbox covers this too.
    let mut result = run(s, account, json!({"op":"send","body":draft}))?;
    if result["ok"] == true || result["queued"] == true {
        return Ok(result);
    }
    let error = val(&result, "/error");
    if result["uncertain"] == true {
        // The draft stays, marked as one that may have gone.
        result["warning"] = json!(crate::i18n::tr1("Saved, but the mail server didn't confirm that everyone was told. {}", &error));
        return Ok(result);
    }
    // Certainly not sent: a leftover draft would only send it twice.
    let id = val(&result, "/draftId");
    if !id.is_empty() {
        let _ = s.remove(account, "drafts", &id);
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
    let find = || -> Result<Value> {
        Ok(s.record_if_present(account, "Mail", &message_id)?
            .ok_or(crate::i18n::tr("The invitation is no longer in this mailbox, so Bareed can't answer it."))?)
    };
    let message = find()?;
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
        take_out(s, account, &m, old)?;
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
    let respond = b["sendResponse"] != false || proposed.is_some();
    // The same plain answer again, as from a second click that waited for the
    // first: the organizer has it, and so does the calendar.
    let done = find()?["meeting"].clone();
    let plain = proposed.is_none() && done["proposed"].is_null() && comment.trim().is_empty();
    if respond && plain && done["told"] == true && done["answered"] == json!(response) {
        let standing = old.as_ref().filter(|e| e["isCancelled"] != true).map(|e| val(e, "/responseStatus/response"));
        let wanted = match response.as_str() {
            "accept" => Some("accepted"),
            "tentativelyAccept" => Some("tentativelyAccepted"),
            _ => None,
        };
        if standing.as_deref() == wanted {
            return Ok(json!({"ok":true,"response":response}));
        }
    }
    if respond && cannot_send_from(config, &me.address) {
        return Err(proton_sender(&val(config, "/email"), &me.address).into());
    }
    let mut sent = json!({"ok":true});
    if respond {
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
    if respond && sent["warning"].is_null() {
        note["told"] = json!(true);
    }
    if let Some((start, end)) = proposed {
        note["proposed"] = json!({"start":start.to_rfc3339(),"end":end.to_rfc3339()});
    }
    s.note_meeting(account, &message_id, &note)?;
    if response == "decline" {
        take_out(s, account, &m, old)?;
    } else {
        let status = if response == "accept" { "accepted" } else { "tentativelyAccepted" };
        keep(s, account, &m, old, &message_id, status)?;
    }
    let told = if sent["warning"].is_null() { &sent["notice"] } else { &sent["warning"] };
    Ok(json!({"ok":true,"response":response,"queued":sent["queued"],"proposed":!note["proposed"].is_null(),"note":told}))
}

/// Takes a meeting out of the calendar: with all of its occurrences, or only
/// the occurrence it is about, whose place in the series then stays empty.
fn take_out(s: &Store, account: &str, m: &Meeting, old: Option<Value>) -> Result<()> {
    if m.occurrence.is_none() {
        if let Some(event) = old {
            let id = val(&event, "/id");
            drop_occurrences(s, account, &id)?;
            s.remove(account, "calendar", &id)?;
        }
        return Ok(());
    }
    let series = master(s, account, m)?;
    for (one, kept) in [(m, old)].into_iter().chain(m.changed.iter().map(|c| (c, None))) {
        let kept = match kept {
            Some(kept) => Some(kept),
            None => self::kept(s, account, one)?,
        };
        match (&series, kept) {
            (Some(series), kept) => {
                let mut gone = json!({"isCancelled":true});
                if let Some(kept) = kept {
                    gone["id"] = kept["id"].clone();
                }
                s.save_item(account, "calendar", exception(one, series, gone))?;
            }
            (None, Some(kept)) => {
                s.remove(account, "calendar", &val(&kept, "/id"))?;
            }
            (None, None) => {}
        }
    }
    Ok(())
}
/// Takes a changed date of a series out of the calendar. True when `id` is
/// one: it stays as an empty place, or the series would show its old time.
pub(super) fn leave_empty(s: &Store, account: &str, id: &str) -> Result<bool> {
    let mut event = s.record(account, "calendar", id)?;
    if val(&event, "/occurrenceOf").is_empty() || val(&event, "/seriesMasterId").is_empty() {
        return Ok(false);
    }
    event["isCancelled"] = json!(true);
    s.save_item(account, "calendar", event)?;
    Ok(true)
}
/// Removes what the calendar keeps for single dates of a series.
pub(super) fn drop_occurrences(s: &Store, account: &str, series: &str) -> Result<()> {
    for e in s.events(account)? {
        if !series.is_empty() && val(&e, "/seriesMasterId") == series {
            s.remove(account, "calendar", &val(&e, "/id"))?;
        }
    }
    Ok(())
}

/// Puts an answered meeting in the account's calendar, or its new version in
/// place of the old one, whose reminder and categories stay.
fn keep(s: &Store, account: &str, m: &Meeting, old: Option<Value>, message: &str, status: &str) -> Result<()> {
    let mut event = m.to_json();
    for field in ["method", "repeats", "originalStart"] {
        crate::store::remove_field(&mut event, field);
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
    // Moved to other times, the series has none of the dates changed before.
    // Only ending sooner or later, it keeps those it still has.
    let rule = |v: &Value| {
        let mut rule = v["recurrence"].clone();
        if let Some(range) = rule.get_mut("range").and_then(Value::as_object_mut) {
            for end in ["type", "endDate", "numberOfOccurrences"] {
                range.remove(end);
            }
        }
        rule
    };
    let moved = old.as_ref().is_some_and(|old| ["start", "isAllDay"].iter().any(|f| old[*f] != event[*f]) || rule(old) != rule(&event));
    let ends = old.as_ref().is_some_and(|old| old["recurrence"] != event["recurrence"]);
    let id = s.save_item(account, "calendar", event.clone())?;
    if m.occurrence.is_none() {
        let series = json!({"id":id,"subject":m.subject});
        for e in s.events(account)? {
            if val(&e, "/seriesMasterId") == id
                && (moved || e["leftOut"] == true || ends && !crate::calendar::has_date(&event, &e))
            {
                s.remove(account, "calendar", &val(&e, "/id"))?;
            }
        }
        // Occurrences the organizer took out of the series.
        for gone in m.left_out() {
            let one = m.about(Some(gone.clone()));
            s.save_item(account, "calendar", exception(&one, &series, json!({"isCancelled":true,"leftOut":true})))?;
        }
    }
    // And those the same file moves or cancels.
    for one in &m.changed {
        let old = kept(s, account, one)?;
        if old.as_ref().is_some_and(|e| e["sequence"].as_i64().unwrap_or(0) > one.sequence) {
            continue;
        }
        if one.cancelled {
            take_out(s, account, one, old)?;
        } else {
            keep(s, account, one, old, message, status)?;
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

fn schedule_changed(old: &Value, event: &Value) -> bool {
    [
        "start",
        "end",
        "isAllDay",
        "duration",
        "location",
        "recurrence",
        "rrule",
        "rdate",
        "exdate",
    ]
    .iter()
    .any(|field| old[*field] != event[*field])
}

/// Tells the people a user's own meeting invites about it before the
/// calendar kept with the account changes: an invitation, an update when
/// something they see changed, or a cancellation. `event` becomes the record
/// to keep. A warning says who may not have received the change.
pub(super) fn organize(s: &Store, account: &str, config: &Value, id: &str, remove: bool, event: &mut Value) -> Result<Option<String>> {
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
        return Ok(None);
    }
    // A successful replacement consumes the receipt with the old record.
    if let Some(fields) = event.as_object_mut() {
        fields.remove("pendingCancellation");
    }
    let (before, now) = (
        ics::people(&old),
        if remove { vec![] } else { ics::people(event) },
    );
    if before.is_empty() && now.is_empty() {
        return Ok(None);
    }
    let me = Person {
        name: val(config, "/displayName"),
        address: val(config, "/email"),
        ..Default::default()
    };
    let sequence = old["sequence"].as_i64().map_or(0, |n| n + 1);
    let named = |list: &[Person], p: &Person| {
        list.iter()
            .any(|o| o.address.eq_ignore_ascii_case(&p.address))
    };
    let pending = &old["pendingCancellation"];
    let mut cancelled: Vec<String> = pending["recipients"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .map(str::to_owned)
        .collect();
    let gone: Vec<Person> = before
        .iter()
        .filter(|p| {
            !named(&now, p)
                && !cancelled
                    .iter()
                    .any(|address| address.eq_ignore_ascii_case(&p.address))
        })
        .cloned()
        .collect();
    if !cancelled.is_empty() {
        tracing::debug!("Resuming calendar change after cancellation");
    }
    let rescheduled = schedule_changed(&old, event);
    let same = !rescheduled
        && ["subject", "body", "showAs", "sensitivity"]
            .iter()
            .all(|f| old[*f] == event[*f])
        && now.iter().all(|p| {
            before
                .iter()
                .any(|o| o.address.eq_ignore_ascii_case(&p.address) && o.kind == p.kind)
        });
    // Saved again after an unclear delivery, it goes to everyone once more.
    let news = !now.is_empty() && (old["unclear"] == true || !same || before.len() != now.len());
    // A guest removal can also send a REQUEST. Identify that exact edit
    // separately so retries skip both submissions, even after a restart.
    let update = if news && (!gone.is_empty() || !cancelled.is_empty()) {
        use sha2::{Digest, Sha256};
        Some(format!("{:x}", Sha256::digest(serde_json::to_vec(event)?)))
    } else {
        None
    };
    let note = if remove {
        val(event, "/cancelNote")
    } else {
        String::new()
    };
    let deliver = |event: &Value, people: &[Person], cancel: bool| -> Result<Option<String>> {
        let subject: String = val(event, "/subject").chars().map(|c| if c.is_control() { ' ' } else { c }).collect();
        let title = match (cancel, sequence) {
            (true, _) => crate::i18n::tr1("Cancelled: {}", &subject),
            (false, 0) => crate::i18n::tr1("Invitation: {}", &subject),
            _ => crate::i18n::tr1("Updated invitation: {}", &subject),
        };
        let text = ics::organize(event, &me, people, cancel, Utc::now()).ok_or(crate::i18n::tr("Check the event's dates."))?;
        let to = people.iter().map(|p| p.address.as_str()).collect::<Vec<_>>().join(", ");
        let draft = json!({"to":to,"cc":"","bcc":"","subject":title.clone(),"body":if note.is_empty() { title } else { format!("{title}\n\n{note}") },"fromAddress":me.address});
        let sent = send(s, account, config, draft, if cancel { "CANCEL" } else { "REQUEST" }, text)?;
        Ok(sent["warning"].as_str().map(str::to_owned))
    };
    // An address no server takes must not keep a meeting from being changed
    // or deleted; any other failure does, unless somebody already knows.
    let mut dismiss = |told: bool, warning: Option<&str>| -> Result<Option<String>> {
        let over = crate::calendar::instants(&Utc, &old).is_some_and(|(_, end)| end < Utc::now());
        if gone.is_empty() {
            return Ok(pending["cancelWarning"].as_str().map(str::to_owned));
        }
        if val(&old, "/iCalUId").is_empty() || remove && over {
            return Ok(None);
        }
        let mut last = old.clone();
        last["sequence"] = json!(sequence);
        last["cancelNote"] = json!(note);
        tracing::debug!("Submitting meeting cancellation");
        match deliver(&last, &gone, true) {
            Ok(result) => {
                cancelled.extend(gone.iter().map(|p| p.address.clone()));
                let mut checkpoint = old.clone();
                checkpoint["pendingCancellation"] = json!({"recipients": cancelled, "update": update,
                    "requestWarning": warning, "cancelWarning": result});
                s.save_item(account, "calendar", checkpoint)
                    .and_then(|_| s.sync_for_update())
                    .inspect_err(|_| {
                        tracing::error!("Could not persist meeting cancellation receipt")
                    })?;
                tracing::debug!("Saved meeting cancellation receipt");
                Ok(result)
            }
            Err(e) if told || e.to_string().contains(crate::provider::smtp::REFUSED_ALL) => {
                let names = gone
                    .iter()
                    .map(|p| crate::bidi::isolate_ltr(&p.address))
                    .collect::<Vec<_>>()
                    .join(crate::i18n::tr(", "));
                Ok(Some(crate::i18n::tr2(
                    "{} couldn't be told that the meeting is off. {}",
                    &names,
                    &e,
                )))
            }
            Err(e) => Err(e),
        }
    };
    if remove {
        return dismiss(false, None);
    }
    if val(event, "/iCalUId").is_empty() {
        let domain = val(config, "/email").rsplit_once('@').map(|(_, d)| d.to_owned()).filter(|d| !d.is_empty() && !d.contains(char::is_whitespace));
        event["iCalUId"] = json!(format!("{}@{}", crate::store::uid(), domain.unwrap_or_else(|| "bareed.localhost".into())));
    }
    event["isOrganizer"] = json!(true);
    event["organizer"] = json!({"emailAddress":{"name":me.name,"address":me.address}});
    if news {
        event["sequence"] = json!(sequence);
        tracing::debug!(rescheduled, "Preparing meeting update");
        for a in event["attendees"].as_array_mut().into_iter().flatten() {
            let address = val(a, "/emailAddress/address");
            if rescheduled
                || !before
                    .iter()
                    .any(|p| p.address.eq_ignore_ascii_case(&address))
            {
                a["status"] = json!({"response":"none", "firstSequence":sequence});
            } else if !a["status"]["firstSequence"].is_number() {
                a["status"]["firstSequence"] = json!(old["sequence"].as_i64().unwrap_or(0));
            }
        }
        let warning = if update.is_some() && pending["update"].as_str() == update.as_deref() {
            pending["requestWarning"].as_str().map(str::to_owned)
        } else {
            deliver(event, &ics::people(event), false)?
        };
        if warning.is_some() {
            event["unclear"] = json!(true);
        }
        let cancellation = dismiss(true, warning.as_deref())?;
        let all: Vec<String> = warning.into_iter().chain(cancellation).collect();
        return Ok((!all.is_empty()).then(|| all.join(" ")));
    }
    if now.is_empty() {
        event["sequence"] = json!(sequence);
    }
    dismiss(false, None)
}

#[cfg(test)]
mod tests;
