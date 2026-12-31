use super::*;
use crate::i18n::{test_support::ScopedLang, Lang};
use i_slint_backend_testing::{AccessibleRole, ElementHandle, ElementQuery};
use slint::platform::{Key, WindowEvent};

fn work_view() -> View {
    let mut v = View::new(false, &[]);
    let mut cfg = v.store.config("a").unwrap();
    cfg["provider"] = json!("outlook");
    cfg["homeId"] = json!("fixture.organization");
    v.store.save_config("a", &cfg).unwrap();
    v.w.accounts[0] = v.store.accounts().unwrap().remove(0);
    v.w.refresh(&v.ui).unwrap();
    crate::i18n::apply_ui_lang(&v.ui);
    v
}

#[test]
fn arabic_delegation_keeps_mailbox_and_focus_separate() {
    let _lang = ScopedLang::new(Lang::Ar);
    let mut v = work_view();
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1180, 800));
    v.ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    v.command("Microsoft resources").unwrap();
    assert!(v.ui.get_rtl());
    assert_eq!(v.ui.get_form_focus_target(), "first-field");
    assert_eq!(v.ui.get_form_title(), "موارد Microsoft");
    let actions = v.ui.get_form_actions();
    assert_eq!(actions.row_data(0).unwrap(), "Cancel");
    assert_eq!(actions.row_data(1).unwrap(), "Continue");
    settled(&v);
    let choices = ElementHandle::find_by_accessible_label(&v.ui, crate::i18n::tr("Action"))
        .find(|e| e.accessible_role() == Some(AccessibleRole::Combobox))
        .unwrap();
    assert!(choices.size().width > 0.);
    let changed = Rc::new(std::cell::RefCell::new(String::new()));
    let pick = changed.clone();
    v.ui.on_change_field(move |_, s| *pick.borrow_mut() = s.to_string());
    press_keys(&v, &[Key::Return.into()]);
    settled(&v);
    assert_eq!(choices.accessible_expanded(), Some(true));
    press_keys(&v, &[Key::DownArrow.into()]);
    press_keys(&v, &[Key::Return.into()]);
    settled(&v);
    assert_eq!(changed.borrow().as_str(), "publish");
    let calls = Rc::new(std::cell::RefCell::new(Vec::new()));
    let called = calls.clone();
    v.ui.on_submit(move |s| called.borrow_mut().push(s.to_string()));
    press_keys(&v, &[Key::Tab.into()]);
    press_keys(&v, &[Key::Backtab.into()]);
    press_keys(&v, &[Key::Escape.into()]);
    assert_eq!(calls.borrow().last().map(String::as_str), Some("Cancel"));
    v.w.edit_field(0, "mailbox".into(), &v.ui);
    v.w.submit("Continue", &v.ui).unwrap();
    v.w.edit_field(0, "team12@example.test".into(), &v.ui);
    let job = v.w.submit("Continue", &v.ui).unwrap().unwrap();
    assert_eq!(job["body"]["account"], "a");
    assert_eq!(job["body"]["owner"], "team12@example.test");
    v.w.finish_exchange(
        Ok(
            json!({"action":"mailbox","owner":"team12@example.test","items":[
        {"id":"m","subject":"طلب 12","from":{"emailAddress":{"address":"user1@example.test"}}}]}),
        ),
        &v.ui,
    );
    assert!(v
        .ui
        .get_form_message()
        .contains("\u{2066}team12@example.test\u{2069}"));
    assert!(v.w.fields[0]
        .value
        .contains("\u{2066}user1@example.test\u{2069}"));
    assert_eq!(v.w.current().email, "me@x.test");
    v.w.finish_exchange(Err("private@example.test".into()), &v.ui);
    assert!(!v.ui.get_form_message().contains('@'));
    assert_eq!(v.ui.get_form_message(), v.ui.get_status());
    v.ui.hide().unwrap();
}

#[test]
fn suggestions_exclude_unknown_and_expire_on_an_attendee_change() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = work_view();
    v.command("Calendar").unwrap();
    v.run(Lane::List);
    v.command("New event").unwrap();
    let field = |v: &View, key: &str| v.w.fields.iter().position(|f| f.key == key).unwrap();
    v.w.edit_field(0, "Meeting".into(), &v.ui);
    v.w.edit_field(field(&v, INVITE), "guest@example.test".into(), &v.ui);
    v.w.edit_field(field(&v, "Building"), "North".into(), &v.ui);
    let job = v.w.submit("Find times", &v.ui).unwrap().unwrap();
    assert_eq!(job["body"]["rooms"], true);
    assert_eq!(job["body"]["people"], json!(["guest@example.test"]));
    let result = json!({"action":"schedule","people":["guest@example.test","me@x.test"],
    "rooms":[{"name":"Oak","address":"oak@example.test","capacity":8,"building":"North"}],
    "slots":[
        {"start":"2026-12-28T10:00:00Z","end":"2026-12-28T10:30:00Z","states":["unknown","free","free"]},
        {"start":"2026-12-28T10:30:00Z","end":"2026-12-28T11:00:00Z","states":["free","free","free"]}
    ]});
    v.w.finish_exchange(Ok(result), &v.ui);
    let picks = field(&v, "Suggested time and room");
    assert_eq!(
        v.ui.get_form_focus_target().as_str(),
        format!("field-{picks}")
    );
    assert_eq!(v.w.fields[picks].choices.row_count(), 3);
    assert!(v.w.fields[field(&v, "Availability by time")]
        .value
        .contains("Unknown availability"));
    v.w.edit_field(picks, "1".into(), &v.ui);
    let mut event = v.w.event_data().unwrap();
    v.w.apply_slot(&mut event).unwrap();
    assert_eq!(event["start"], "2026-12-28T10:30:00Z");
    assert_eq!(event["room"]["address"], "oak@example.test");
    v.w.edit_field(field(&v, INVITE), "another@example.test".into(), &v.ui);
    assert!(v.w.submit("Save", &v.ui).is_err());
}

#[test]
fn received_votes_create_a_reviewable_reply_and_disallowed_reactions_are_absent() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = work_view();
    v.w.selected_id = "m".into();
    v.w.selected = json!({"remote":"m","from":{"emailAddress":{"address":"organizer@example.test"}},"subject":"Lunch"});
    v.command("Microsoft resources").unwrap();
    let message = json!({"action":"message","choices":["Yes","No"],"reactions":false});
    v.w.finish_exchange(Ok(message.clone()), &v.ui);
    assert!(!v.w.fields[0]
        .choice_keys
        .iter()
        .any(|k| k == "react" || k == "remove"));
    let mut enabled = message;
    enabled["reactions"] = json!(true);
    v.w.finish_exchange(Ok(enabled), &v.ui);
    for key in ["react", "remove"] {
        assert!(v.w.fields[0].choice_keys.iter().any(|k| k == key));
    }
    v.w.edit_field(0, "vote-1".into(), &v.ui);
    v.w.submit("Continue", &v.ui).unwrap();
    assert_eq!(v.w.draft_base["voteResponse"], "No");
    assert_eq!(v.w.draft_base["replySource"], "m");
    assert_eq!(v.w.form_value(0), "organizer@example.test");
}

#[test]
fn a_shared_calendar_is_added_to_the_calendar_list_by_its_owner() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = work_view();
    v.command("Microsoft resources").unwrap();
    v.w.edit_field(0, "mountCalendar".into(), &v.ui);
    assert!(v.w.submit("Continue", &v.ui).unwrap().is_none());
    v.w.edit_field(0, "other@example.test".into(), &v.ui);
    let job = v.w.submit("Continue", &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "exchange");
    assert_eq!(job["body"]["action"], "mountCalendar");
    assert_eq!(job["body"]["owner"], "other@example.test");
    assert!(job["body"]["visible"]["start"].is_string());
    v.w.finish_exchange(Ok(json!({"action":"mountCalendar","edit":false})), &v.ui);
    assert!(v.ui.get_form().is_empty());
    assert!(v.ui.get_status().contains("not change"));
    assert_eq!(v.w.current().id, "a");
}

#[test]
fn delegated_mail_is_written_in_the_full_editor() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = work_view();
    v.command("Microsoft resources").unwrap();
    for value in ["send", "team@example.test"] {
        v.w.edit_field(0, value.into(), &v.ui);
        assert!(v.w.submit("Continue", &v.ui).unwrap().is_none());
    }
    assert_eq!(v.ui.get_form(), "New message");
    let sender = &v.w.draft_base["delegatedSender"];
    assert_eq!(sender["owner"], "team@example.test");
    assert_eq!(sender["mode"], "as");
}

/// The form of a new meeting that looks for a time and a room.
fn looking(v: &mut View) -> Value {
    v.command("Calendar").unwrap();
    v.run(Lane::List);
    v.command("New event").unwrap();
    let field = |v: &View, key: &str| v.w.fields.iter().position(|f| f.key == key).unwrap();
    v.w.edit_field(0, "Meeting".into(), &v.ui);
    v.w.edit_field(field(v, INVITE), "guest@example.test".into(), &v.ui);
    v.w.edit_field(field(v, "Building"), "North".into(), &v.ui);
    v.w.submit("Find times", &v.ui).unwrap().unwrap()["body"].clone()
}

#[test]
fn every_time_on_the_board_can_be_picked_however_many_rooms_there_are() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = work_view();
    let asked = looking(&mut v);
    // Which day a time is on depends on whose clock it is.
    assert!(asked["zone"].is_string(), "{asked}");
    let rooms: Vec<_> = (0..40)
        .map(|n| json!({"name":format!("Oak {n}"),"address":format!("oak{n}@example.test"),"capacity":8,"building":"North"}))
        .collect();
    let slots: Vec<_> = (0..10)
        .map(|n| {
            json!({"start":format!("2026-12-28T{:02}:00:00Z", n + 8),"end":format!("2026-12-28T{:02}:30:00Z", n + 8),
                "states":vec!["free"; 42]})
        })
        .collect();
    v.w.finish_exchange(
        Ok(
            json!({"action":"schedule","people":["guest@example.test","me@x.test"],
                "rooms":rooms,"moreRooms":true,"slots":slots}),
        ),
        &v.ui,
    );
    assert!(v.ui.get_form_message().contains("Only the first 40 rooms"));
    let picks =
        v.w.fields
            .iter()
            .position(|f| f.key == "Suggested time and room")
            .unwrap();
    let keys: Vec<_> = v.w.fields[picks].choice_keys.iter().collect();
    let board = v.ui.get_schedule_slots();
    assert_eq!(board.row_count(), 8);
    for (n, slot) in board.iter().enumerate() {
        assert!(slot.open && keys.contains(&slot.key), "{}", slot.key);
        v.w.pick_schedule(&slot.key, &v.ui);
        let mut event = v.w.event_data().unwrap();
        v.w.apply_slot(&mut event).unwrap();
        assert_eq!(event["start"], format!("2026-12-28T{:02}:00:00Z", n + 8));
        assert!(event["room"].is_null());
    }
}

/// Only what shows is found, and the board is below all the fields of the
/// event: the form gets the room to show them whole, without scrolling.
fn whole_form(v: &View) {
    v.ui.window().set_size(slint::PhysicalSize::new(1180, 4000));
    v.ui.set_form_height(3800.);
    settled(v);
}

/// What the window has of the board, for a cell that is not found.
fn board_as_shown(v: &View) -> String {
    let place = |e: &ElementHandle| (e.absolute_position(), e.size());
    let form = ElementHandle::find_by_element_id(&v.ui, "Desktop::form-scroll")
        .next()
        .map(|e| place(&e));
    let labels: Vec<_> = ElementQuery::from_root(&v.ui)
        .match_descendants()
        .match_predicate(|e| e.accessible_label().is_some())
        .find_all()
        .iter()
        .map(|e| (e.accessible_label(), e.accessible_role(), place(e)))
        .collect();
    let spoken: Vec<Vec<_>> =
        v.ui.get_schedule_rows()
            .iter()
            .map(|r| r.spoken.iter().collect())
            .collect();
    format!(
        "form {:?} at {form:?}, {} times, spoken {spoken:?}, labels {labels:#?}",
        v.ui.get_form(),
        v.ui.get_schedule_slots().row_count()
    )
}

#[test]
fn each_time_on_the_board_says_who_when_and_how() {
    for lang in [Lang::En, Lang::Ar] {
        let _lang = ScopedLang::new(lang);
        let mut v = work_view();
        v.ui.show().unwrap();
        v.ui.window().set_size(slint::PhysicalSize::new(1180, 1400));
        looking(&mut v);
        v.w.finish_exchange(
            Ok(json!({"action":"schedule","people":["guest@example.test"],"rooms":[],"slots":[
                {"start":"2026-12-28T10:00:00Z","end":"2026-12-28T10:30:00Z","states":["busy"],"kinds":["tentative"]},
                {"start":"2026-12-28T10:30:00Z","end":"2026-12-28T11:00:00Z","states":["busy"],"kinds":["oof"]},
                {"start":"2026-12-28T11:00:00Z","end":"2026-12-28T11:30:00Z","states":["unknown"],"kinds":["unknown"]}]})),
            &v.ui,
        );
        dressed(&v, false, matches!(lang, Lang::Ar));
        whole_form(&v);
        let board = v.w.draft_base["board"].clone();
        // An address and a pair of times read left to right in Arabic too.
        let name = val(&board, "/rows/0/name");
        assert_eq!(name, crate::bidi::isolate_ltr("guest@example.test"));
        for (n, said) in ["Tentative", "Out of office", "Unknown availability"]
            .into_iter()
            .enumerate()
        {
            let when = val(&board, &format!("/times/{n}/when"));
            assert!(when.contains(" – "), "{when}");
            assert_eq!(when, crate::bidi::isolate_ltr(&when));
            let label = format!("{name}, {when}, {}", crate::i18n::tr(said));
            let cell = ElementHandle::find_by_accessible_label(&v.ui, &label).next();
            assert_eq!(
                cell.unwrap_or_else(|| panic!("no cell {label}: {}", board_as_shown(&v)))
                    .accessible_role(),
                Some(AccessibleRole::Text)
            );
        }
        v.ui.hide().unwrap();
    }
}

#[test]
fn a_check_with_old_keys_says_nothing_about_the_new_ones() {
    use super::super::security::{evidence, stamp, Shown};
    let key = ("a".to_owned(), "1".to_owned());
    let mut shown = Shown::default();
    shown.open(&key);
    shown.trust_asked = Some((1, 4));
    let untrusted = json!({"state":"untrusted"});
    // The keys changed while the message was read with the old ones.
    assert!(!shown.keep_trust(key.clone(), 1, 2, &untrusted));
    assert_eq!(shown.trusted(&key, 2), None);
    let valid = json!({"state":"valid"});
    assert!(shown.keep_trust(key.clone(), 2, 2, &valid));
    assert_eq!(shown.trusted(&key, 2), Some(valid));
    assert_eq!(shown.trusted(&key, 3), None, "the next change checks again");
    // A message that could not be read is asked about again.
    assert!(shown.keep_trust(("a".into(), "2".into()), 3, 3, &Value::Null));
    assert_eq!(shown.trusted(&("a".into(), "2".into()), 3), None);
    shown.open(&key);
    assert!(
        shown.trust_asked.is_some(),
        "the same message is still open"
    );
    shown.open(&("a".into(), "2".into()));
    assert!(shown.trust_asked.is_none());

    // Files that arrive for the open message start the check.
    let bare = json!({"remote":"r"});
    let signed = json!({"remote":"r","attachments":[{"name":"smime.p7s"}]});
    assert_ne!(evidence(&bare), evidence(&signed));
    assert_eq!(evidence(&signed), evidence(&signed.clone()));

    // A new reply makes an earlier count of votes old.
    let thread = |dates: &[&str]| {
        let all: Vec<Value> = dates.iter().map(|d| json!({"date":d})).collect();
        stamp(&json!({"thread":all}))
    };
    let first = thread(&["2026-05-01"]);
    assert_eq!(first, thread(&["2026-05-01"]));
    assert_ne!(first, thread(&["2026-05-02", "2026-05-01"]));
    assert_ne!(first, thread(&["2026-05-02"]));
    // So it does where the list shows no conversations.
    let alone = |count: usize, newest: &str| {
        stamp(&json!({"conversationSize":{"count":count,"newest":newest}}))
    };
    assert_eq!(alone(1, "a"), alone(1, "a"));
    assert_ne!(alone(1, "a"), alone(2, "b"));
    assert_ne!(alone(2, "a"), alone(2, "b"));
}

#[test]
fn a_reply_changes_an_open_message_that_is_shown_without_its_conversation() {
    use super::super::security::stamp;
    let mut v = View::new(
        false,
        &[(
            "p",
            message("Poll", "Ann", "2026-05-01T09:00:00Z", "<p@x>", ""),
        )],
    );
    v.store.index_conversations().unwrap();
    v.w.pick(0, &v.ui).unwrap();
    v.run(Lane::Detail);
    assert!(v.w.selected["thread"].is_null());
    let before = stamp(&v.w.selected);
    assert_eq!(before.0, 1);
    v.store
        .ingest(
            "a",
            "q",
            message("Yes: Poll", "Bob", "2026-05-02T09:00:00Z", "<q@x>", "<p@x>"),
            &[],
        )
        .unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.w.selected_id(), "p");
    assert_eq!(stamp(&v.w.selected), (2, "q".to_owned()));
}

/// From the form to the server and back, with a server that keeps automatic
/// replies over JMAP.
#[test]
fn a_reply_with_only_an_end_is_shown_changed_and_saved_as_it_is() {
    use std::sync::{Arc, Mutex};
    let _lang = ScopedLang::new(Lang::En);
    let held = Arc::new(Mutex::new(json!({"id":"singleton","isEnabled":true,
        "textBody":"Away until Monday","fromDate":null,"toDate":"2100-01-08T17:00:00Z"})));
    let inside = held.clone();
    let (url, _) = crate::provider::fixtures::http(move |r| {
        let vacation = "urn:ietf:params:jmap:vacationresponse";
        if r.path == "/.well-known/jmap" {
            let session = json!({"capabilities":{"urn:ietf:params:jmap:core":{},(vacation):{}},
                "primaryAccounts":{(vacation):"u1"},
                "accounts":{"u1":{"accountCapabilities":{(vacation):{}}}},
                "apiUrl":"/api","uploadUrl":"/up/{accountId}/",
                "downloadUrl":"/down/{accountId}/{blobId}/{name}?type={type}"});
            return (200, session.to_string());
        }
        if r.path != "/api" {
            return (404, "{}".into());
        }
        let body: Value = serde_json::from_str(&r.body).unwrap();
        let call = &body["methodCalls"][0];
        let mut held = inside.lock().unwrap();
        let answer = if call[0] == "VacationResponse/get" {
            json!({"list":[held.clone()]})
        } else {
            let change = &call[1]["update"]["singleton"];
            for (key, value) in change.as_object().unwrap() {
                held[key] = value.clone();
            }
            json!({"updated":{"singleton":null}})
        };
        let answer = json!({"methodResponses":[[call[0],answer,"0"]]});
        (200, answer.to_string())
    });
    // Nothing answers where ManageSieve would be.
    let port = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let mut v = View::new(false, &[]);
    v.store
        .save_config(
            "a",
            &json!({"id":"a","email":"me@x.test","provider":"imap","username":"me",
                "password":"fixture","imapHost":"127.0.0.1","imapPort":port,"imapTls":"STARTTLS",
                "smtpHost":"127.0.0.1","smtpPort":port,"smtpTls":"STARTTLS","folders":[],
                "testEnv":{"sievePort":port,"jmap":url}}),
        )
        .unwrap();
    v.w.accounts = v.store.accounts().unwrap();
    let read = crate::jobs::execute(
        &v.store,
        "a",
        json!({"op":"auto-replies-read","account":"a"}),
    );
    let setting = read.unwrap()["autoReplies"].clone();
    v.w.auto_replies_form("a", &setting, &v.ui);
    let at = |v: &View, key: &str| v.w.fields.iter().position(|f| f.key == key).unwrap();
    let (start, end) = (at(&v, AUTO_START), at(&v, AUTO_END));
    assert_eq!(v.w.fields[start].value, "", "no start is made up");
    assert_eq!(v.w.fields[end].value, "2100-01-08 17:00");
    // Only the end is changed: the server still gets the text.
    v.w.fields[end].value = "2100-02-08 17:00".into();
    let job = v.w.submit("Save", &v.ui).unwrap().unwrap();
    assert_eq!(job["body"]["internalReplyMessage"], "Away until Monday");
    assert_eq!(job["body"]["scheduledStartDateTime"], Value::Null);
    let saved = crate::jobs::execute(&v.store, "a", job).unwrap();
    assert_eq!(saved["autoReplies"]["status"], "scheduled");
    {
        let held = held.lock().unwrap();
        assert_eq!(held["isEnabled"], true);
        assert_eq!(held["textBody"], "Away until Monday");
        assert_eq!(held["fromDate"], Value::Null);
        assert_eq!(held["toDate"], "2100-02-08T17:00:00Z");
    }
    // Neither time is no schedule.
    v.w.auto_replies_form("a", &saved["autoReplies"], &v.ui);
    v.w.fields[end].value = "".into();
    assert!(v.w.submit("Save", &v.ui).is_err());
}
