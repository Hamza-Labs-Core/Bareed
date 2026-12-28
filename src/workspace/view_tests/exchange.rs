use super::*;
use crate::i18n::{Lang, test_support::ScopedLang};
use i_slint_backend_testing::{AccessibleRole, ElementHandle};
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
    assert!(
        v.ui.get_form_message()
            .contains("\u{2066}team12@example.test\u{2069}")
    );
    assert!(
        v.w.fields[0]
            .value
            .contains("\u{2066}user1@example.test\u{2069}")
    );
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
    assert!(
        v.w.fields[field(&v, "Availability by time")]
            .value
            .contains("Unknown availability")
    );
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
    assert!(
        !v.w.fields[0]
            .choice_keys
            .iter()
            .any(|k| k == "react" || k == "remove")
    );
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
fn delegated_event_never_becomes_a_personal_calendar_job() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = work_view();
    v.command("Microsoft resources").unwrap();
    let mut calendar =
        json!({"action":"calendar","owner":"other@example.test","edit":false,"items":[]});
    v.w.finish_exchange(Ok(calendar.clone()), &v.ui);
    assert_eq!(v.ui.get_form_actions().row_count(), 1);
    calendar["edit"] = json!(true);
    v.w.finish_exchange(Ok(calendar), &v.ui);
    v.w.submit("New event", &v.ui).unwrap();
    assert!(v.ui.get_form_message().contains("other@example.test"));
    v.w.edit_field(0, "Planning".into(), &v.ui);
    let job = v.w.submit("Save", &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "exchange");
    assert_eq!(job["body"]["owner"], "other@example.test");
    assert_eq!(job["body"]["action"], "addEvent");
    v.w.finish_exchange(Ok(json!({"action":"addEvent"})), &v.ui);
    assert!(v.ui.get_form().is_empty());
    assert_eq!(v.w.current().id, "a");
}

#[test]
fn unconfirmed_send_restores_draft_and_requires_fresh_confirmation() {
    let _lang = ScopedLang::new(Lang::En);
    let mut v = work_view();
    v.command("Microsoft resources").unwrap();
    for value in ["send", "team@example.test"] {
        v.w.edit_field(0, value.into(), &v.ui);
        assert!(v.w.submit("Continue", &v.ui).unwrap().is_none());
    }
    for (i, value) in ["guest@example.test", "Plan", "Meeting notes"]
        .into_iter()
        .enumerate()
    {
        v.w.edit_field(i, value.into(), &v.ui);
    }
    assert!(v.w.submit("Continue", &v.ui).unwrap().is_none());
    let job = v.w.submit("Send", &v.ui).unwrap().unwrap();
    assert_eq!(job["body"]["owner"], "team@example.test");
    v.w.finish_exchange(Err("internal error".into()), &v.ui);
    assert_eq!(v.w.form_value(2), "Meeting notes");
    assert_eq!(v.ui.get_form_actions().row_data(1).unwrap(), "Continue");
    assert!(v.ui.get_form_message().contains("team@example.test"));
    assert!(!v.ui.get_form_message().contains("internal error"));
    assert!(v.w.submit("Continue", &v.ui).unwrap().is_none());
    assert!(v.ui.get_form_message().contains("guest@example.test"));
}
