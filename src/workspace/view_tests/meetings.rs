//! An invitation in the reading pane of a mailbox without a calendar
//! service: its card, its answers and the form that proposes another time.
use super::*;

fn calendar_file(method: &str, days: i64) -> String {
    let day = (chrono::Utc::now().date_naive() + chrono::Duration::days(days)).format("%Y%m%d");
    format!(
        "BEGIN:VCALENDAR\r\nMETHOD:{method}\r\nBEGIN:VEVENT\r\nUID:plan@x.test\r\nSEQUENCE:1\r\nDTSTART:{day}T100000Z\r\nDTEND:{day}T110000Z\r\n\
         SUMMARY:Plan\r\nLOCATION:Room 4\r\nORGANIZER;CN=Ann:mailto:ann@x.test\r\nATTENDEE;RSVP=TRUE:mailto:me@x.test\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n"
    )
}
fn invited(method: &str, days: i64) -> View {
    with_file(calendar_file(method, days))
}
fn with_file(file: String) -> View {
    use base64::Engine;
    let mut m = message("Plan", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "");
    m["hasAttachments"] = json!(true);
    m["attachments"] = json!([{"name":"invite.ics","contentType":"text/calendar",
        "contentBytes":base64::engine::general_purpose::STANDARD.encode(file)}]);
    View::new(false, &[("a", m)])
}
fn english() -> crate::i18n::test_support::ScopedLang {
    crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En)
}

#[test]
fn an_invitation_shows_its_card_and_can_be_answered() {
    let _lang = english();
    let mut v = invited("REQUEST", 3);
    assert_eq!(v.tools()[..3], ["Accept", "Tentative", "Decline"]);
    let card = v.ui.get_meeting();
    assert!(card.shown && card.can_propose && !card.can_remove);
    assert!(card.place.contains("Room 4") && card.organizer.contains("ann@x.test"), "{card:?}");
    assert!(card.conflict.contains("free"), "{card:?}");
    assert!(v.command("Accept").unwrap().is_none());
    assert_eq!(v.ui.get_form(), "Respond to invitation");
    let job = v.w.submit("Send", &v.ui).unwrap().unwrap();
    assert_eq!((job["op"].clone(), job["body"]["message"].clone(), job["body"]["response"].clone()), (json!("rsvp"), json!("a"), json!("accept")));
}

#[test]
fn another_time_is_proposed_from_the_card() {
    let _lang = english();
    let mut v = invited("REQUEST", 3);
    assert!(v.command("Propose new time").unwrap().is_none());
    assert_eq!(v.ui.get_form(), "Propose new time");
    let (start, end) = (v.w.fields[1].value.to_string(), v.w.fields[3].value.to_string());
    assert_ne!(start, end);
    v.w.fields[1].value = "08:15".into();
    v.w.fields[3].value = "09:00".into();
    let job = v.w.submit("Send", &v.ui).unwrap().unwrap();
    assert_eq!((job["op"].clone(), job["body"]["response"].clone(), job["body"]["message"].clone()), (json!("rsvp"), json!("tentativelyAccept"), json!("a")));
    let at = |f: &str| chrono::DateTime::parse_from_rfc3339(job["body"]["proposed"][f].as_str().unwrap()).unwrap();
    assert_eq!((at("end") - at("start")).num_minutes(), 45);
}

#[test]
fn a_past_cancelled_or_junk_invitation_offers_no_answer_it_cannot_give() {
    let _lang = english();
    let v = invited("CANCEL", 3);
    let card = v.ui.get_meeting();
    assert!(card.shown && !card.can_propose && !card.can_remove && card.note.contains("cancelled"), "{card:?}");
    assert_ne!(v.tools()[0], "Accept");
    let mut v = invited("REQUEST", -3);
    assert!(!v.ui.get_meeting().can_propose);
    assert!(v.command("Propose new time").is_err());
    // An ordinary message shows no card, also after one that did.
    v.store.ingest("a", "b", message("Second", "Bob", "2026-12-10T09:00:00Z", "<b@x>", ""), &[]).unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    let at = v.rows().iter().position(|r| r == "b").unwrap();
    v.w.pick(at, &v.ui).unwrap();
    v.run(Lane::Detail);
    assert!(!v.ui.get_meeting().shown);
}

#[test]
fn the_card_says_how_it_repeats_who_else_is_asked_and_what_to_watch_for() {
    let series = |rule: &str| {
        let people: String = (1..=8).map(|n| format!("ATTENDEE;CN=Guest {n}:mailto:g{n}@x.test\r\n")).collect();
        let v = with_file(calendar_file("REQUEST", 3).replace("SUMMARY", &format!("RRULE:{rule}\r\n{people}SUMMARY")).replace("mailto:ann@x.test", "mailto:boss@x.test"));
        v.ui.get_meeting()
    };
    {
        let _lang = english();
        let card = series("FREQ=WEEKLY;INTERVAL=2;BYDAY=TU,TH;COUNT=5");
        assert!(card.zone.contains("Every 2 weeks: Tuesday, Thursday, 5 times"), "{card:?}");
        assert!(card.people.contains("Guest 6") && card.people.contains("and 2 more") && !card.people.contains("me@x.test"), "{card:?}");
        assert_eq!(crate::bidi::first_strong_dir(&card.people), crate::bidi::TextDir::Ltr, "{card:?}");
        assert!(card.warning.contains("not by the organizer") && !card.warning.contains("repeats"), "{card:?}");
        assert!(series("FREQ=MONTHLY;BYDAY=2TU").zone.contains("Every month: the second Tuesday"));
        assert!(series("FREQ=MONTHLY;BYMONTHDAY=1,15").warning.contains("Only its first date"));
    }
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    let card = series("FREQ=MONTHLY;INTERVAL=2;BYDAY=-1FR");
    assert!(card.zone.contains("كل شهرين: يوم الجمعة الأخير"), "{card:?}");
    assert_eq!(crate::bidi::first_strong_dir(&card.people), crate::bidi::TextDir::Rtl, "{card:?}");
    // The hours stay one piece that reads from the earlier to the later.
    assert!(card.when.contains('\u{2066}') && card.when.contains(" – "), "{card:?}");
}

#[test]
fn the_card_speaks_arabic() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    let v = invited("REQUEST", 3);
    let card = v.ui.get_meeting();
    assert!(card.shown && card.conflict.contains("متفرغ"), "{card:?}");
    assert!(card.organizer.contains("ann@x.test"));
    // The name comes first, on the right.
    assert_eq!(crate::bidi::first_strong_dir(&card.organizer), crate::bidi::TextDir::Rtl);
}
