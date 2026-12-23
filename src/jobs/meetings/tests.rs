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
    let (_, update) = b.sent();
    assert_eq!((b.count(), update.method.as_str(), update.sequence, update.uid == m.uid), (3, "REQUEST", 1, true));
    execute(&b.s, &b.id, json!({"op":"remove-item","kind":"calendar","id":id})).unwrap();
    let (_, gone) = b.sent();
    assert_eq!((gone.method.as_str(), gone.uid == m.uid, gone.sequence), ("CANCEL", true, 2));
    assert!(b.s.events(&b.id).unwrap().is_empty());
}
