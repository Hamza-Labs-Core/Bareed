//! Answering invitations by mail against a local SMTP server.
use super::*;
use crate::provider::{fixtures, mime};
use std::sync::Arc;

struct Mailbox {
    _tmp: tempfile::TempDir,
    s: Store,
    id: String,
    smtp: Arc<Mutex<fixtures::SmtpState>>,
}
fn mailbox() -> Mailbox {
    let cert = fixtures::cert();
    let smtp = Arc::new(Mutex::new(fixtures::SmtpState::default()));
    let port = fixtures::smtp(cert.server.clone(), smtp.clone());
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let id = s
        .connect_account(json!({"provider":"proton","email":"sam@example.test","username":"x","password":"fixture","displayName":"Sam",
            "imapHost":"127.0.0.1","imapPort":1,"smtpHost":"127.0.0.1","smtpPort":port,"smtpTls":"STARTTLS","imapTls":"STARTTLS",
            "certificate":cert.pem,"folders":[]}))
        .unwrap();
    s.set_aliases_versioned(&id, &["sam.work@example.test".into()]).unwrap();
    Mailbox { _tmp: tmp, s, id, smtp }
}
/// Tomorrow at this hour, UTC, as a calendar file writes it in Berlin.
fn at(days: i64, hour: u32) -> String {
    (Utc::now().date_naive() + chrono::Duration::days(days)).and_hms_opt(hour, 0, 0).unwrap().format("%Y%m%dT%H%M%S").to_string()
}
fn invite(method: &str, sequence: i64, start: &str, end: &str, to: &str) -> String {
    format!(
        "BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:{method}\r\nBEGIN:VEVENT\r\nUID:plan@example.test\r\nSEQUENCE:{sequence}\r\n\
         DTSTAMP:20261201T080000Z\r\nDTSTART;TZID=Europe/Berlin:{start}\r\nDTEND;TZID=Europe/Berlin:{end}\r\nSUMMARY:Plan\r\nLOCATION:Room 4\r\n\
         ORGANIZER;CN=Ann:mailto:ann@example.test\r\nATTENDEE;RSVP=TRUE:mailto:{to}\r\nATTENDEE;PARTSTAT=ACCEPTED:mailto:kim@example.test\r\n\
         END:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}
impl Mailbox {
    fn receive(&self, remote: &str, from: &str, calendar: &str) -> String {
        let raw = format!(
            "From: {from}\r\nTo: sam@example.test\r\nSubject: Plan\r\nMessage-ID: <{remote}@example.test>\r\nMIME-Version: 1.0\r\n\
             Content-Type: multipart/alternative; boundary=b\r\n\r\n--b\r\nContent-Type: text/plain\r\n\r\nPlease come.\r\n\
             --b\r\nContent-Type: text/calendar; method=REQUEST; charset=utf-8\r\n\r\n{calendar}\r\n--b--\r\n"
        );
        let mut mail = mime::read(raw.as_bytes(), Utc::now().fixed_offset());
        mail["folder"] = json!("INBOX");
        self.s.merge_remote(&self.id, remote, &mail, &[]).unwrap();
        self.s.remote_id(&self.id, remote).unwrap().unwrap()
    }
    fn meeting(&self, message: &str) -> Value {
        let mut v = self.s.record(&self.id, "Mail", message).unwrap();
        describe(&self.s, &self.id, &mut v).unwrap();
        v["meeting"].clone()
    }
    fn answer(&self, body: Value) -> Result<Value> {
        execute(&self.s, &self.id, json!({"op":"rsvp","body":body}))
    }
    fn sent(&self) -> (Value, Meeting) {
        let raw = self.smtp.lock().unwrap().message.clone();
        let mail = mime::read(&raw, Utc::now().fixed_offset());
        let meeting = ics::read(&ics::file(&mail["attachments"]).expect("a calendar part")).unwrap();
        (mail, meeting)
    }
    fn count(&self) -> usize {
        self.smtp.lock().unwrap().submissions
    }
}

#[test]
fn an_answer_goes_to_the_organizer_from_the_invited_address_and_lands_in_the_calendar() {
    let b = mailbox();
    let mail = b.receive("m1", "ann@example.test", &invite("REQUEST", 0, &at(2, 10), &at(2, 11), "sam.work@example.test"));
    assert_eq!(b.meeting(&mail)["invitation"], true);
    let done = b.answer(json!({"message":mail,"response":"accept","comment":"See you","sendResponse":true})).unwrap();
    assert_eq!(done["response"], "accept");
    let (sent, m) = b.sent();
    assert_eq!(b.count(), 1);
    assert_eq!(val(&sent, "/from/emailAddress/address"), "sam.work@example.test");
    assert_eq!(val(&sent, "/toRecipients/0/emailAddress/address"), "ann@example.test");
    assert!(val(&sent, "/subject").contains("Plan") && val(&sent, "/body/content").contains("See you"));
    assert_eq!((m.method.as_str(), m.uid.as_str(), m.attendees.len()), ("REPLY", "plan@example.test", 1));
    assert_eq!((m.attendees[0].address.as_str(), m.attendees[0].response), ("sam.work@example.test", "accepted"));
    assert_eq!(m.start.unwrap().zone, "Europe/Berlin");
    let events = b.s.events(&b.id).unwrap();
    assert_eq!(events.len(), 1);
    assert_eq!((val(&events[0], "/subject"), val(&events[0], "/start/timeZone")), ("Plan".into(), "Europe/Berlin".into()));
    assert_eq!(b.meeting(&mail)["answered"], "accept");
    // Changing one's mind from the calendar: one more answer, and it is gone.
    b.answer(json!({"event":val(&events[0], "/id"),"response":"decline"})).unwrap();
    assert_eq!((b.count(), b.sent().1.attendees[0].response), (2, "declined"));
    assert!(b.s.events(&b.id).unwrap().is_empty());
}

#[test]
fn an_update_and_a_cancellation_change_the_same_event_only_when_asked() {
    let b = mailbox();
    let first = b.receive("m1", "ann@example.test", &invite("REQUEST", 0, &at(2, 10), &at(2, 11), "sam@example.test"));
    b.answer(json!({"message":first,"response":"accept"})).unwrap();
    let id = val(&b.s.events(&b.id).unwrap()[0], "/id");
    let moved = b.receive("m2", "ann@example.test", &invite("REQUEST", 1, &at(3, 14), &at(3, 15), "sam@example.test"));
    assert_eq!(b.meeting(&moved)["state"], "update");
    assert!(val(&b.s.events(&b.id).unwrap()[0], "/start/dateTime").contains("T10:"), "opening an update changes nothing");
    b.answer(json!({"message":moved,"response":"tentativelyAccept"})).unwrap();
    let events = b.s.events(&b.id).unwrap();
    assert_eq!((events.len(), val(&events[0], "/id")), (1, id));
    assert!(val(&events[0], "/start/dateTime").contains("T14:"));
    // The older invitation can't undo the newer one.
    assert_eq!((b.meeting(&first)["state"].clone(), b.meeting(&first)["invitation"].clone()), (json!("outdated"), json!(false)));
    assert!(b.answer(json!({"message":first,"response":"accept"})).is_err());
    // Someone else can't cancel Ann's meeting.
    let forged = b.receive("m3", "eve@example.test", &invite("CANCEL", 9, &at(3, 14), &at(3, 15), "sam@example.test").replace("ann@", "eve@"));
    assert_eq!(b.meeting(&forged)["kept"], false);
    let gone = b.receive("m4", "ann@example.test", &invite("CANCEL", 2, &at(3, 14), &at(3, 15), "sam@example.test"));
    let m = b.meeting(&gone);
    assert_eq!((m["state"].clone(), m["kept"].clone(), m["invitation"].clone()), (json!("cancelled"), json!(true), json!(false)));
    let count = b.count();
    b.answer(json!({"message":gone,"response":"remove"})).unwrap();
    assert!(b.s.events(&b.id).unwrap().is_empty());
    assert_eq!(b.count(), count, "removing a cancelled meeting sends nothing");
}

#[test]
fn a_refused_answer_changes_nothing_and_leaves_no_draft_to_send_twice() {
    let b = mailbox();
    let mail = b.receive("m1", "ann@example.test", &invite("REQUEST", 0, &at(2, 10), &at(2, 11), "sam@example.test"));
    b.smtp.lock().unwrap().reject_data = true;
    assert!(b.answer(json!({"message":mail,"response":"accept"})).is_err());
    assert!(b.s.events(&b.id).unwrap().is_empty());
    assert!(b.meeting(&mail)["answered"].is_null());
    assert!(b.s.items(&b.id, "drafts", "", 0, &|| false).unwrap().is_empty());
    b.smtp.lock().unwrap().reject_data = false;
    // Without a response to the organizer, only the calendar changes.
    let before = b.count();
    b.answer(json!({"message":mail,"response":"accept","sendResponse":false})).unwrap();
    assert_eq!((b.count(), b.s.events(&b.id).unwrap().len()), (before, 1));
}

#[test]
fn a_proposed_time_keeps_the_organizer_and_everyone_invited() {
    let b = mailbox();
    let mail = b.receive("m1", "ann@example.test", &invite("REQUEST", 0, &at(2, 10), &at(2, 11), "sam@example.test"));
    let start = (Utc::now() + chrono::Duration::days(4)).to_rfc3339();
    let end = (Utc::now() + chrono::Duration::days(4) + chrono::Duration::hours(1)).to_rfc3339();
    b.answer(json!({"message":mail,"response":"tentativelyAccept","proposed":{"start":start,"end":end}})).unwrap();
    let (_, m) = b.sent();
    assert_eq!((m.method.as_str(), m.organizer.unwrap().address.as_str()), ("COUNTER", "ann@example.test"));
    let people: HashSet<_> = m.attendees.iter().map(|a| a.address.clone()).collect();
    assert_eq!(people, HashSet::from(["sam@example.test".to_owned(), "kim@example.test".to_owned()]));
    assert_eq!(m.start.unwrap().zone, "Europe/Berlin");
    assert!(b.meeting(&mail)["proposed"].is_object());
}

#[test]
fn conflicts_name_what_is_in_the_calendar_at_that_time() {
    let b = mailbox();
    let mail = b.receive("m1", "ann@example.test", &invite("REQUEST", 0, &at(2, 10), &at(2, 12), "sam@example.test"));
    let event = |title: &str, start: String, end: String| {
        let utc = |t: &str| format!("{}-{}-{}T{}:00:00", &t[..4], &t[4..6], &t[6..8], &t[9..11]);
        json!({"subject":title,"isAllDay":false,"start":{"dateTime":utc(&start),"timeZone":"Europe/Berlin"},"end":{"dateTime":utc(&end),"timeZone":"Europe/Berlin"}})
    };
    b.s.save_item(&b.id, "calendar", event("Dentist", at(2, 11), at(2, 13))).unwrap();
    b.s.save_item(&b.id, "calendar", event("After", at(2, 12), at(2, 13))).unwrap();
    b.s.save_item(crate::calendar::LOCAL, "calendar", event("Pick up", at(2, 9), at(2, 11))).unwrap();
    let mut found: Vec<String> = serde_json::from_value(b.meeting(&mail)["conflicts"].clone()).unwrap();
    found.sort();
    assert_eq!(found, ["Dentist", "Pick up"]);
}

#[test]
fn an_own_meeting_invites_updates_and_cancels_by_mail() {
    let b = mailbox();
    let day = (Utc::now() + chrono::Duration::days(3)).format("%Y-%m-%d").to_string();
    let body = |hour: u32, people: &str| json!({"title":"Review","start":format!("{day}T{hour:02}:00:00Z"),"end":format!("{day}T{:02}:00:00Z", hour + 1),
        "location":"","allDay":false,"reminder":15,"attendees":people});
    let item = |body: Value| execute(&b.s, &b.id, json!({"op":"item","kind":"calendar","body":body})).unwrap();
    item(body(9, "ann@example.test, kim@example.test"));
    let (_, m) = b.sent();
    assert_eq!((m.method.as_str(), m.sequence, m.attendees.len(), b.count()), ("REQUEST", 0, 2, 1));
    let event = b.s.events(&b.id).unwrap().remove(0);
    assert_eq!(val(&event, "/iCalUId"), m.uid);
    // Ann accepts: the meeting shows it once the answer is opened.
    let me = m.attendees.iter().find(|a| a.address == "ann@example.test").unwrap().clone();
    let reply = b.receive("r1", "ann@example.test", &m.reply(&me, "accept", "", Utc::now()));
    assert_eq!(b.meeting(&reply)["unrecorded"], true);
    execute(&b.s, &b.id, json!({"op":"check-invitation","body":{"message":reply}})).unwrap();
    assert_eq!(b.meeting(&reply)["unrecorded"], false);
    // A change of the reminder alone tells nobody.
    let id = val(&event, "/id");
    let mut same = body(9, "");
    same.as_object_mut().unwrap().remove("attendees");
    same["id"] = json!(id);
    same["reminder"] = json!(30);
    item(same.clone());
    assert_eq!(b.count(), 1);
    assert_eq!(b.s.events(&b.id).unwrap()[0]["attendees"].as_array().unwrap().len(), 2, "an edit keeps the people");
    // A new time does, and Kim is told they are no longer asked.
    let mut moved = body(11, "ann@example.test");
    moved["id"] = json!(id);
    item(moved);
    let (mail, off) = b.sent();
    assert_eq!((b.count(), off.method.as_str(), off.sequence, off.uid == m.uid), (3, "CANCEL", 1, true));
    assert_eq!(val(&mail, "/toRecipients/0/emailAddress/address"), "kim@example.test");
    assert_eq!(b.s.events(&b.id).unwrap()[0]["sequence"], 1);
    let cancel = json!({"op":"remove-item","kind":"calendar","id":id,"body":{"cancelNote":"Room closed, sorry!"}});
    execute(&b.s, &b.id, cancel.clone()).unwrap();
    let (_, gone) = b.sent();
    assert_eq!(gone.comment, "Room closed, sorry!");
    assert!(execute(&b.s, &b.id, cancel).is_err());
    assert_eq!(b.count(), 4);
    assert_eq!((gone.method.as_str(), gone.uid == m.uid, gone.sequence), ("CANCEL", true, 2));
    assert!(b.s.events(&b.id).unwrap().is_empty());
}

fn item(b: &Mailbox, body: Value) -> Result<Value> {
    execute(&b.s, &b.id, json!({"op":"item","kind":"calendar","body":body}))
}
fn review(hour: u32, people: &str) -> Value {
    let day = (Utc::now() + chrono::Duration::days(3)).format("%Y-%m-%d").to_string();
    json!({"title":"Review","start":format!("{day}T{hour:02}:00:00Z"),"end":format!("{day}T{:02}:00:00Z", hour + 1),
        "location":"","allDay":false,"reminder":15,"attendees":people})
}

#[test]
fn an_invitation_one_address_refuses_is_kept_with_the_id_the_others_got() {
    let b = mailbox();
    let done = item(&b, review(9, "ann@example.test, refused@example.test")).unwrap();
    assert!(!val(&done, "/note").is_empty(), "{done}");
    let (_, first) = b.sent();
    let events = b.s.events(&b.id).unwrap();
    assert_eq!((events.len(), b.count(), val(&events[0], "/iCalUId")), (1, 1, first.uid.clone()));
    // Saved again as it is, it goes out again as the same meeting.
    let mut same = review(9, "ann@example.test, refused@example.test");
    same["id"] = events[0]["id"].clone();
    item(&b, same).unwrap();
    assert_eq!((b.count(), b.sent().1.uid == first.uid, b.sent().1.sequence), (2, true, 1));
    // The address no server takes can be left out of the next one.
    let mut again = review(11, "ann@example.test");
    again["id"] = events[0]["id"].clone();
    let done = item(&b, again.clone()).unwrap();
    assert!(val(&done, "/note").contains("refused@example.test"), "{done}");
    let (_, update) = b.sent();
    assert_eq!((update.method.as_str(), update.uid == first.uid, update.sequence), ("REQUEST", true, 2));
    let events = b.s.events(&b.id).unwrap();
    assert_eq!((events.len(), val(&events[0], "/iCalUId") == first.uid, events[0]["sequence"].clone()), (1, true, json!(2)));
    assert!(events[0]["unclear"].is_null());
    assert_eq!(events[0]["attendees"].as_array().unwrap().len(), 1);

    // Once the remaining attendee has been notified, a plain save must not resend.
    let sent = b.count();
    item(&b, again).unwrap();
    assert_eq!(b.count(), sent);
}

#[test]
fn an_invitation_nobody_took_is_not_kept() {
    let b = mailbox();
    assert!(item(&b, review(9, "refused@example.test")).is_err());
    assert!(b.s.events(&b.id).unwrap().is_empty());
    assert!(b.s.items(&b.id, "drafts", "", 0, &|| false).unwrap().is_empty());
}

#[test]
fn an_unclear_delivery_keeps_the_answer_and_says_so() {
    let b = mailbox();
    let mail = b.receive("m1", "ann@example.test", &invite("REQUEST", 0, &at(2, 10), &at(2, 11), "sam@example.test"));
    b.smtp.lock().unwrap().drop_after_data = true;
    let done = b.answer(json!({"message":mail,"response":"accept"})).unwrap();
    assert!(!val(&done, "/note").is_empty(), "{done}");
    assert_eq!((b.s.events(&b.id).unwrap().len(), b.meeting(&mail)["answered"].clone()), (1, json!("accept")));
}

#[test]
fn an_answer_given_offline_waits_in_the_outbox_and_is_in_the_calendar() {
    let b = mailbox();
    let mail = b.receive("m1", "ann@example.test", &invite("REQUEST", 0, &at(2, 10), &at(2, 11), "sam@example.test"));
    // Nothing listens there, as without a network.
    let mut config = b.s.config(&b.id).unwrap();
    config["smtpPort"] = json!(1);
    b.s.connect_account(config).unwrap();
    let done = b.answer(json!({"message":mail,"response":"accept"})).unwrap();
    assert_eq!((done["queued"].clone(), b.count()), (json!(true), 0));
    assert_eq!(b.s.events(&b.id).unwrap().len(), 1);
    assert_eq!(b.meeting(&mail)["answered"], "accept");
    assert_eq!(b.s.outbox_count(&b.id), 1, "one answer waits");
    // Answering the same again doesn't put a second one there.
    b.answer(json!({"message":mail,"response":"accept"})).unwrap();
    assert_eq!(b.s.outbox_count(&b.id), 1);
}

#[test]
fn the_same_answer_twice_goes_once_and_another_one_goes_again() {
    let b = mailbox();
    let mail = b.receive("m1", "ann@example.test", &invite("REQUEST", 0, &at(2, 10), &at(2, 11), "sam@example.test"));
    let say = |response: &str| b.answer(json!({"message":mail,"response":response})).unwrap();
    say("accept");
    say("accept");
    assert_eq!(b.count(), 1);
    say("decline");
    say("decline");
    assert_eq!((b.count(), b.s.events(&b.id).unwrap().len()), (2, 0));
    say("accept");
    assert_eq!((b.count(), b.s.events(&b.id).unwrap().len()), (3, 1));
}

#[test]
fn an_older_answer_never_replaces_a_later_one() {
    let b = mailbox();
    item(&b, review(9, "ann@example.test")).unwrap();
    let (_, m) = b.sent();
    let ann = m.attendees[0].clone();
    let now = Utc::now();
    let later = b.receive("r2", "ann@example.test", &m.reply(&ann, "decline", "", now));
    let older = b.receive("r1", "ann@example.test", &m.reply(&ann, "accept", "", now - chrono::Duration::hours(1)));
    let check = |id: &str| execute(&b.s, &b.id, json!({"op":"check-invitation","body":{"message":id}})).unwrap();
    let noted = || val(&b.s.events(&b.id).unwrap()[0], "/attendees/0/status/response");
    check(&later);
    assert_eq!(noted(), "declined");
    assert_eq!(b.meeting(&older)["unrecorded"], false);
    check(&older);
    assert_eq!(noted(), "declined");
}

/// Ann's weekly meeting in a zone only her file knows, with one date moved.
fn series(sequence: i64) -> String {
    weekly("REQUEST", sequence, &[("20270309T100000", "RRULE:FREQ=WEEKLY;COUNT=6\r\n"),
        ("20270317T150000", "RECURRENCE-ID;TZID=Ann's own:20270316T100000\r\n")])
}
/// A file about that meeting: the start of each part, and its own lines.
fn weekly(method: &str, sequence: i64, parts: &[(&str, &str)]) -> String {
    let zone = "BEGIN:VTIMEZONE\r\nTZID:Ann's own\r\nBEGIN:STANDARD\r\nDTSTART:19701025T030000\r\nTZOFFSETFROM:+0200\r\nTZOFFSETTO:+0100\r\nRRULE:FREQ=YEARLY;BYMONTH=10;BYDAY=-1SU\r\nEND:STANDARD\r\n\
        BEGIN:DAYLIGHT\r\nDTSTART:19700329T020000\r\nTZOFFSETFROM:+0100\r\nTZOFFSETTO:+0200\r\nRRULE:FREQ=YEARLY;BYMONTH=3;BYDAY=-1SU\r\nEND:DAYLIGHT\r\nEND:VTIMEZONE\r\n";
    let part = |start: &str, more: &str| {
        format!("BEGIN:VEVENT\r\nUID:weekly@example.test\r\nSEQUENCE:{sequence}\r\nDTSTART;TZID=Ann's own:{start}\r\nDURATION:PT1H\r\nSUMMARY:Weekly\r\n{more}\
            ORGANIZER:mailto:ann@example.test\r\nATTENDEE:mailto:sam@example.test\r\nEND:VEVENT\r\n")
    };
    let parts: String = parts.iter().map(|(start, more)| part(start, more)).collect();
    format!("BEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:{method}\r\n{zone}{parts}END:VCALENDAR\r\n")
}
/// The starts of what the calendar shows in March and April 2027, UTC.
fn shown(b: &Mailbox) -> Vec<String> {
    let day = |t: &str| t.parse::<NaiveDate>().unwrap();
    let events = b.s.events(&b.id).unwrap();
    let range = crate::calendar::range_in_zone("UTC", day("2027-03-01"), day("2027-05-01"), day("2027-03-01"), "", events.into_iter().map(Ok)).unwrap();
    let mut starts: Vec<String> = range.days.iter().flat_map(|d| &d.events).filter(|e| e.raw["isCancelled"] != true).map(|e| e.start.format("%m-%d %H:%M").to_string()).collect();
    starts.sort();
    starts.dedup();
    starts
}

#[test]
fn a_series_keeps_its_hour_across_a_clock_change_and_its_moved_date() {
    let b = mailbox();
    let mail = b.receive("m1", "ann@example.test", &series(0));
    let m = b.meeting(&mail);
    assert_eq!((m["changedDates"].clone(), m["recurrence"]["range"]["numberOfOccurrences"].clone()), (json!(1), json!(6)));
    b.answer(json!({"message":mail,"response":"accept"})).unwrap();
    // Summer time starts there on 28 March: 10:00 is then 08:00 UTC.
    assert_eq!(shown(&b), ["03-09 09:00", "03-17 14:00", "03-23 09:00", "03-30 08:00", "04-06 08:00", "04-13 08:00"]);
    // The same file again changes nothing, and declining takes all of it out.
    let update = b.receive("m2", "ann@example.test", &series(1));
    b.answer(json!({"message":update,"response":"accept"})).unwrap();
    assert_eq!((shown(&b).len(), b.s.events(&b.id).unwrap().len()), (6, 2));
    b.answer(json!({"message":update,"response":"decline"})).unwrap();
    assert!(b.s.events(&b.id).unwrap().is_empty());
}

/// The series with one date moved to the next day and one cancelled.
fn changed_series() -> Mailbox {
    let b = mailbox();
    let mail = b.receive("m1", "ann@example.test", &series(0));
    b.answer(json!({"message":mail,"response":"accept"})).unwrap();
    let off = weekly("CANCEL", 0, &[("20270323T100000", "RECURRENCE-ID;TZID=Ann's own:20270323T100000\r\n")]);
    let mail = b.receive("m2", "ann@example.test", &off);
    b.answer(json!({"message":mail,"response":"remove"})).unwrap();
    assert_eq!(shown(&b), ["03-09 09:00", "03-17 14:00", "03-30 08:00", "04-06 08:00", "04-13 08:00"]);
    b
}

#[test]
fn a_series_that_only_ends_at_another_time_keeps_its_changed_dates() {
    let b = changed_series();
    let update = |sequence: i64, end: &str| {
        let file = weekly("REQUEST", sequence, &[("20270309T100000", &format!("RRULE:FREQ=WEEKLY;{end}\r\n"))]);
        let mail = b.receive(&format!("u{sequence}"), "ann@example.test", &file);
        b.answer(json!({"message":mail,"response":"accept"})).unwrap();
        shown(&b)
    };
    assert_eq!(update(1, "COUNT=4"), ["03-09 09:00", "03-17 14:00", "03-30 08:00"]);
    assert_eq!(update(2, "UNTIL=20270406T080000Z"), ["03-09 09:00", "03-17 14:00", "03-30 08:00", "04-06 08:00"]);
    // Ending before them, the series has neither any more.
    assert_eq!(update(3, "UNTIL=20270312T090000Z"), ["03-09 09:00"]);
    assert_eq!(b.s.events(&b.id).unwrap().len(), 1);
}

#[test]
fn a_series_moved_to_another_hour_drops_its_changed_dates() {
    let b = changed_series();
    let file = weekly("REQUEST", 1, &[("20270309T110000", "RRULE:FREQ=WEEKLY;COUNT=4\r\n")]);
    let mail = b.receive("u1", "ann@example.test", &file);
    b.answer(json!({"message":mail,"response":"accept"})).unwrap();
    assert_eq!(shown(&b), ["03-09 10:00", "03-16 10:00", "03-23 10:00", "03-30 09:00"]);
}

#[test]
fn deleting_a_moved_date_leaves_its_place_empty_and_the_series_goes_whole() {
    let b = mailbox();
    let mail = b.receive("m1", "ann@example.test", &series(0));
    b.answer(json!({"message":mail,"response":"accept"})).unwrap();
    let find = |moved: bool| val(b.s.events(&b.id).unwrap().iter().find(|e| val(e, "/seriesMasterId").is_empty() != moved).unwrap(), "/id");
    let remove = |id: String| execute(&b.s, &b.id, json!({"op":"remove-item","kind":"calendar","id":id})).unwrap();
    remove(find(true));
    assert_eq!(shown(&b), ["03-09 09:00", "03-23 09:00", "03-30 08:00", "04-06 08:00", "04-13 08:00"]);
    remove(find(false));
    assert!(b.s.events(&b.id).unwrap().is_empty());
}

#[test]
fn a_meeting_someone_else_sent_or_that_repeats_oddly_says_so() {
    let b = mailbox();
    let odd = invite("REQUEST", 0, &at(2, 10), &at(2, 11), "sam@example.test").replace("SUMMARY", "RRULE:FREQ=MONTHLY;BYMONTHDAY=1,15\r\nSUMMARY");
    let mail = b.receive("m1", "eve@example.test", &odd);
    let m = b.meeting(&mail);
    assert_eq!((m["sentBy"].clone(), m["repeats"].clone(), m["recurrence"].is_null()), (json!("eve@example.test"), json!(true), true));
    b.answer(json!({"message":mail,"response":"accept"})).unwrap();
    assert!(b.s.events(&b.id).unwrap()[0]["recurrence"].is_null());
}

#[test]
fn proton_answers_only_for_the_address_it_sends_from() {
    let c = json!({"provider":"proton-native","email":"sam@example.test"});
    assert!(!cannot_send_from(&c, "SAM@example.test") && cannot_send_from(&c, "sam.work@example.test"));
    assert!(!cannot_send_from(&json!({"provider":"proton","email":"sam@example.test"}), "sam.work@example.test"));
}

#[test]
fn cancellation_survives_a_failed_calendar_delete() {
    let b = mailbox();
    item(&b, review(9, "ann@example.test")).unwrap();
    let mut event = b.s.events(&b.id).unwrap().remove(0);
    let cancel = json!({"op":"remove-item","kind":"calendar","id":event["id"]});
    // The store refuses to delete scheduled records. Exercise the real
    // failure after SMTP accepts the cancellation, then lift that guard.
    event["sendAt"] = json!(1);
    b.s.save_item(&b.id, "calendar", event).unwrap();
    assert!(execute(&b.s, &b.id, cancel.clone()).is_err());
    assert_eq!(b.sent().1.method, "CANCEL");
    assert_eq!(b.count(), 2);
    let mut pending = b.s.events(&b.id).unwrap().remove(0);
    pending.as_object_mut().unwrap().remove("sendAt");
    b.s.save_item(&b.id, "calendar", pending).unwrap();
    execute(&b.s, &b.id, cancel).unwrap();
    assert_eq!(b.count(), 2);
    assert!(b.s.events(&b.id).unwrap().is_empty());
}

fn record_reply(b: &Mailbox, message: &str) {
    execute(
        &b.s,
        &b.id,
        json!({"op":"check-invitation","body":{"message":message}}),
    )
    .unwrap();
}

#[test]
fn minor_edits_keep_answers_and_allow_delayed_replies_in_version_order() {
    let b = mailbox();
    item(&b, review(9, "ann@example.test, kim@example.test")).unwrap();
    let (_, first) = b.sent();
    let now = Utc::now();
    let ann = b.receive(
        "ann",
        "ann@example.test",
        &first.reply(&first.attendees[0], "accept", "", now),
    );
    let kim = b.receive(
        "kim",
        "kim@example.test",
        &first.reply(&first.attendees[1], "accept", "", now),
    );
    record_reply(&b, &ann);
    let event = || b.s.events(&b.id).unwrap().remove(0);
    let mut edit = review(9, "ann@example.test, kim@example.test, jo@example.test");
    edit["id"] = event()["id"].clone();
    item(&b, edit.clone()).unwrap();
    edit["agenda"] = json!("New agenda");
    item(&b, edit).unwrap();
    assert_eq!(event()["sequence"], 2);
    assert_eq!(event()["attendees"][0]["status"]["response"], "accepted");
    assert_eq!(b.meeting(&kim)["unrecorded"], true);
    record_reply(&b, &kim);
    assert_eq!(event()["attendees"][1]["status"]["response"], "accepted");
    let (_, current) = b.sent();
    assert_eq!(current.attendees[0].response, "accepted");
    assert_eq!(current.attendees[2].response, "none");
    // Jo was not invited to the first version. Future versions are also invalid.
    let mut invalid = current.clone();
    for sequence in [0, 3] {
        invalid.sequence = sequence;
        assert!(status_of(&event(), &invalid, "jo@example.test", Some(now)).is_none());
    }
    let newer = b.receive(
        "new",
        "kim@example.test",
        &current.reply(
            &current.attendees[1],
            "decline",
            "",
            now - chrono::Duration::hours(1),
        ),
    );
    record_reply(&b, &newer);
    assert_eq!(b.meeting(&kim)["unrecorded"], false);
    record_reply(&b, &kim);
    assert_eq!(event()["attendees"][1]["status"]["response"], "declined");
}

#[test]
fn rescheduling_resets_answers_and_blocks_old_replies_even_after_a_minor_edit() {
    for field in ["time", "location", "recurrence"] {
        let b = mailbox();
        item(&b, review(9, "ann@example.test")).unwrap();
        let (_, first) = b.sent();
        let answer = b.receive(
            "yes",
            "ann@example.test",
            &first.reply(&first.attendees[0], "accept", "", Utc::now()),
        );
        record_reply(&b, &answer);
        let event = || b.s.events(&b.id).unwrap().remove(0);
        let mut edit = review(if field == "time" { 10 } else { 9 }, "ann@example.test");
        edit["id"] = event()["id"].clone();
        if field == "location" {
            edit["location"] = json!("Room 2");
        } else if field == "recurrence" {
            edit["recurrence"] = json!({"pattern":{"type":"daily","interval":1},"range":{"type":"noEnd","recurrenceTimeZone":"UTC","startDate":&edit["start"].as_str().unwrap()[..10]}});
        }
        item(&b, edit.clone()).unwrap();
        assert_eq!(
            event()["attendees"][0]["status"]["response"],
            "none",
            "{field}"
        );
        edit["title"] = json!("Revised");
        item(&b, edit).unwrap();
        assert_eq!(event()["sequence"], 2);
        assert_eq!(b.meeting(&answer)["unrecorded"], false);
        record_reply(&b, &answer);
        assert_eq!(
            event()["attendees"][0]["status"]["response"],
            "none",
            "{field}"
        );
    }
}

#[test]
fn retry_after_guest_removal_finishes_the_edit_without_repeating_either_message() {
    let b = mailbox();
    item(&b, review(9, "ann@example.test, kim@example.test")).unwrap();
    let old = b.s.events(&b.id).unwrap().remove(0);
    let mut body = review(9, "ann@example.test");
    body["id"] = old["id"].clone();
    let mut edit = crate::calendar::editor::patch(&body, &old, false).unwrap();
    // Stop between delivery and the caller's final save.
    organize(
        &b.s,
        &b.id,
        &b.s.config(&b.id).unwrap(),
        &val(&old, "/id"),
        false,
        &mut edit,
    )
    .unwrap();
    assert_eq!(b.count(), 3);
    assert_eq!(b.sent().1.method, "CANCEL");
    item(&b, body).unwrap();
    assert_eq!(b.count(), 3);
    let saved = b.s.events(&b.id).unwrap().remove(0);
    assert_eq!(saved["sequence"], 1);
    assert_eq!(ics::people(&saved).len(), 1);
    assert!(saved.get("pendingCancellation").is_none());
}

#[test]
fn schedule_boundaries_include_duration_and_explicit_recurrence_dates() {
    let old = json!({"duration":"PT1H","rrule":"FREQ=DAILY","rdate":[],"exdate":[]});
    for field in ["duration", "rrule", "rdate", "exdate"] {
        let mut changed = old.clone();
        changed[field] = Value::Null;
        assert!(schedule_changed(&old, &changed), "{field}");
    }
}
