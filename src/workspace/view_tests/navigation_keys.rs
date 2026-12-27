use super::*;
use slint::platform::{Key, WindowEvent};

#[test]
fn schemes_dispatch_in_list_and_leave_search_and_editor_alone() {
    let mut v = parity_view();
    let ui = &v.ui;
    let weak = ui.as_weak();
    let calls = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let log = calls.clone();
    ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
        let ui = weak.unwrap();
        crate::handle_shortcut(
            &ui,
            &text,
            ctrl,
            shift,
            alt,
            typing,
            |_| {},
            |cmd| log.borrow_mut().push(cmd.to_owned()),
        )
    });
    let tap = |text: slint::SharedString| {
        ui.window()
            .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        ui.window()
            .dispatch_event(WindowEvent::KeyReleased { text });
    };
    ui.set_profile_loaded(true);
    ui.show().unwrap();
    ui.window().set_size(slint::PhysicalSize::new(1440, 900));
    ui.window()
        .dispatch_event(WindowEvent::WindowActiveChanged(true));
    settled(&v);
    for (scheme, letter, expected) in [
        (0, "r", None),
        (1, "n", Some("Compose")),
        (2, "c", Some("Compose")),
        (3, "m", Some("Compose")),
    ] {
        ui.set_shortcut_scheme(scheme);
        crate::set_shortcut_help(ui);
        calls.borrow_mut().clear();
        tap(letter.into());
        assert_eq!(calls.borrow().last().map(String::as_str), expected);
        tap(Key::F3.into());
        calls.borrow_mut().clear();
        tap(letter.into());
        assert!(calls.borrow().is_empty());
        assert!(ui.get_search().contains(letter));
        tap(Key::Escape.into());
        ui.set_search("".into());
        v.w.shortcut("Compose", ui).unwrap();
        assert_eq!(ui.get_form(), crate::shortcuts::COMPOSE);
        ui.set_form_focus_target("first-field".into());
        ui.set_form_focus_tick(ui.get_form_focus_tick() + 1);
        settled(&v);
        tap(letter.into());
        assert!(ui
            .invoke_shortcut(letter.into(), false, false, false, false)
            .is_empty());
        assert!(ui
            .invoke_shortcut(".".into(), true, false, false, false)
            .is_empty());
        assert!(calls.borrow().iter().all(|c| c == "Clear search"));
        v.w.close_form(ui);
        settled(&v);
    }
}

#[test]
fn cancel_permanent_delete_and_choose_folders_in_arabic() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    let mut v = parity_view();
    crate::i18n::apply_ui_lang(&v.ui);
    let key = |k: Key| char::from(k).to_string();
    let ui = v.ui.clone_strong();
    let cmd = |text: &str, ctrl, shift| {
        crate::handle_shortcut(&ui, text, ctrl, shift, false, false, |_| {}, |_| {})
    };
    assert_eq!(
        cmd(&key(Key::LeftArrow), false, false),
        "Expand conversation"
    );
    assert_eq!(
        cmd(&key(Key::RightArrow), false, false),
        "Collapse conversation"
    );
    let id = v.w.selected_id.clone();
    let before = v.store.record("a", "Mail", &id).unwrap();
    let delete = cmd(&key(Key::Delete), false, true);
    assert!(v.w.shortcut(&delete, &v.ui).unwrap().is_none());
    assert_eq!(v.ui.get_form(), "Delete permanently");
    assert_eq!(cmd(&key(Key::Escape), false, false), "Cancel");
    assert!(v.w.submit("Cancel", &v.ui).unwrap().is_none());
    assert_eq!(v.w.selected_id, id);
    assert_eq!(v.store.record("a", "Mail", &id).unwrap(), before);
    v.run(Lane::List);
    v.run(Lane::Detail);
    v.w.shortcut(&cmd("غ", true, true), &v.ui).unwrap();
    assert_eq!(v.ui.get_form(), "Copy to");
    let copy = v.w.submit("Apply", &v.ui).unwrap().unwrap();
    assert_eq!(copy["op"], "copy-message");
    v.w.close_form(&v.ui);
    v.w.shortcut(&cmd("غ", true, false), &v.ui).unwrap();
    assert_eq!(v.ui.get_form(), "Go to folder");
    let folder = &mut v.w.fields[0];
    folder.value_key = "Archive".into();
    folder.value = crate::i18n::format_folder_name("Archive", "Archive", "archive").into();
    let target = v.w.form_value(0);
    assert_eq!(target, "Archive");
    v.w.submit("Apply", &v.ui).unwrap();
    assert_eq!(v.w.folder, target);
    assert!(v.ui.get_form().is_empty());
    v.w.shortcut("Outbox", &v.ui).unwrap();
    assert_eq!(v.w.folder, "@outbox");
    v.w.shortcut("Inbox", &v.ui).unwrap();
    assert_eq!(v.w.folder, "Inbox");
}

#[test]
fn scheme_round_trips_on_disk_and_maps_match_the_preset() {
    let tmp = tempfile::tempdir().unwrap();
    for scheme in [1, 2, 3, 0] {
        {
            let db = Store::open(tmp.path()).unwrap();
            db.set_shortcut_scheme(scheme).unwrap();
        }
        let db = Store::open(tmp.path()).unwrap();
        assert_eq!(db.shortcut_scheme().unwrap(), scheme);
        let map = crate::shortcuts::scheme_help(false, scheme);
        let alias = ["Ctrl+Shift+M", "N", "C", "M"][scheme as usize];
        assert!(map.iter().any(|(key, _)| key == alias));
    }
}

#[test]
fn confirm_only_stages_the_message_named_by_the_prompt() {
    let mut v = parity_view();
    let id = v.w.selected_id.clone();
    v.w.shortcut("Delete permanently", &v.ui).unwrap();
    assert_eq!(v.ui.get_form_focus_target(), "Cancel");
    assert!(v.w.submit("Apply", &v.ui).is_err());
    let job = v.w.submit("Permanently delete", &v.ui).unwrap().unwrap();
    assert_eq!(job["id"], id);
    assert_eq!(job["body"]["trash"], "Trash");
    assert_eq!(job["body"]["folder"], "Inbox");
    assert_eq!(job["body"]["empty"], false);
    assert_eq!(job["body"]["purge"], true);
}

#[test]
fn conversation_arrows_are_idempotent() {
    let mut v = View::new(
        true,
        &[
            (
                "a",
                message("Topic", "Ann", "2026-12-08T09:00:00Z", "<a@x>", ""),
            ),
            (
                "b",
                message("Re: Topic", "Bob", "2026-12-09T09:00:00Z", "<b@x>", "<a@x>"),
            ),
        ],
    );
    for (cmd, open) in [
        ("Expand conversation", true),
        ("Collapse conversation", false),
    ] {
        for _ in 0..2 {
            v.w.shortcut(cmd, &v.ui).unwrap();
            v.run(Lane::List);
            v.run(Lane::Detail);
            assert_eq!(!v.w.expanded.is_empty(), open);
        }
    }
}

#[test]
fn cross_section_creation_opens_the_requested_editor() {
    let mut v = parity_view();
    for (from, action, expected) in [
        ("Settings", "New event", "Event"),
        ("Calendar", "New contact", "Contact"),
        ("People", "New task", "Task"),
        ("Tasks", "Compose", "New message"),
    ] {
        v.w.navigate(from, &v.ui).unwrap();
        v.w.shortcut(action, &v.ui).unwrap();
        assert_eq!(v.ui.get_form(), expected);
        v.w.close_form(&v.ui);
    }
}

#[test]
fn shortcut_settings_are_keyboard_operable_in_both_directions() {
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _guard = crate::i18n::test_support::ScopedLang::new(lang);
        let mut v = parity_view();
        v.w.navigate("Settings", &v.ui).unwrap();
        crate::i18n::apply_ui_lang(&v.ui);
        let weak = v.ui.as_weak();
        v.ui.on_choose_shortcut_scheme(move |index| {
            let ui = weak.unwrap();
            ui.set_shortcut_scheme(index);
            crate::set_shortcut_help(&ui);
        });
        v.ui.show().unwrap();
        v.ui.window().set_size(slint::PhysicalSize::new(1440, 900));
        v.ui.window()
            .dispatch_event(WindowEvent::WindowActiveChanged(true));
        v.ui.set_help_open(true);
        settled(&v);
        let tap = |key: Key| {
            v.ui.window()
                .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            v.ui.window()
                .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
            settled(&v);
        };
        for scheme in 1..4 {
            tap(Key::DownArrow);
            assert_eq!(v.ui.get_shortcut_scheme(), scheme);
            assert!(v.ui.get_shortcut_help().row_count() > 10);
        }
        tap(Key::PageDown);
        tap(Key::Tab);
        tap(Key::Return);
        assert!(!v.ui.get_help_open());
    }
}
