//! The keys of the mail list beside a message being written: Backspace archives
//! there, Delete deletes, Insert flags. None of them may reach the list while the
//! draft has the keyboard, whichever part of it.

use super::empty_clicks::{body, desktop, draft, Writing};
use super::*;
use crate::rich_editor::DocPos;
use i_slint_backend_testing::{mock_elapsed_time, ElementHandle};
use slint::platform::{update_timers_and_animations, WindowEvent};
use slint::Model as _;

type Ran = Rc<RefCell<Vec<String>>>;

/// The window's keys go through the real `handle_shortcut`; what it runs is noted.
fn listening(ui: &Desktop) -> Ran {
    let ran = Ran::default();
    ui.on_shortcut({
        let (ran, ui) = (ran.clone(), ui.as_weak());
        move |text, ctrl, shift, alt, typing| {
            let note = |command: &str| ran.borrow_mut().push(command.to_owned());
            crate::handle_shortcut(&ui.unwrap(), &text, ctrl, shift, alt, typing, note, note)
        }
    });
    ran
}

fn press(ui: &Desktop, key: impl Into<SharedString>) {
    let text = key.into();
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    update_timers_and_animations();
}

fn wait() {
    mock_elapsed_time(std::time::Duration::from_millis(600));
    update_timers_and_animations();
}

fn subject(id: u64) -> String {
    with_session(id, |s| s.subject.clone()).unwrap()
}

fn caret(id: u64) -> DocPos {
    with_session(id, |s| s.doc.selection.focus).unwrap()
}

/// Every key that changes or opens mail in the list, and none of them does.
fn no_mail_command(ui: &Desktop, ran: &Ran, at: &str) {
    for key in [
        Key::Insert,
        Key::PageDown,
        Key::PageUp,
        Key::Delete,
        Key::Backspace,
    ] {
        press(ui, key);
    }
    for key in ["q", "u"] {
        ui.with_control(key);
    }
    ui.with_control(Key::Backspace);
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Shift.into(),
    });
    for key in ["V", "G"] {
        ui.with_control(key);
    }
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Shift.into(),
    });
    update_timers_and_animations();
    assert!(ran.borrow().is_empty(), "{at}: {:?}", ran.borrow());
}

/// The button with this name, whatever keys its tip adds.
fn button(ui: &Desktop, name: &str) -> String {
    [
        name.to_owned(),
        format!("{name} (Ctrl+S)"),
        format!("{name} (Cmd+S)"),
    ]
    .into_iter()
    .find(|label| {
        ElementHandle::find_by_accessible_label(ui, label)
            .next()
            .is_some()
    })
    .unwrap_or_else(|| panic!("no {name}"))
}

#[test]
fn a_message_being_sent_keeps_the_keys_of_the_list() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    for field in ["Subject", "Message body"] {
        let ui = desktop();
        let (_guard, jobs, _) = install_controlled_host(&ui);
        let ran = listening(&ui);
        let id = open_draft(draft(), None);
        update_timers_and_animations();
        ui.click_in(field);
        ui.with_control(Key::Return);
        assert_eq!(jobs.borrow().len(), 1, "{field}");
        assert_eq!(jobs.borrow()[0].2["op"], "send", "{field}");
        no_mail_command(&ui, &ran, field);
        assert_eq!((subject(id), body(id)), ("Lunch".into(), "Hello".into()));
    }
}

#[test]
fn the_keys_that_page_and_flag_stay_in_the_text() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let ran = listening(&ui);
    let lines: Vec<_> = (0..200).map(|n| format!("Line {n}")).collect();
    let id = open_draft(
        DraftInit {
            body: lines.join("\n"),
            ..draft()
        },
        None,
    );
    update_timers_and_animations();
    // Nobody clicked: a reply is written at the top of its text.
    assert_eq!(caret(id), DocPos::default());
    press(&ui, Key::PageDown);
    let first = caret(id);
    press(&ui, Key::PageDown);
    let second = caret(id);
    assert!(
        DocPos::default() < first && first < second,
        "{first:?} {second:?}"
    );
    assert!(second.block + 1 < 200, "a page, not to the end: {second:?}");
    wait();
    assert!(
        with_session(id, |s| s.scroll_y).unwrap() > 0.,
        "the text scrolls"
    );
    for _ in 0..3 {
        press(&ui, Key::PageUp);
    }
    assert_eq!(caret(id).block, 0);
    press(&ui, Key::Insert);
    assert!(ran.borrow().is_empty(), "{:?}", ran.borrow());
    ui.click_in("Subject");
    for key in [Key::PageUp, Key::PageDown, Key::Insert] {
        press(&ui, key);
    }
    assert!(ran.borrow().is_empty(), "{:?}", ran.borrow());
}

#[test]
fn the_buttons_and_lists_of_a_draft_keep_the_keys_of_the_list() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let ran = listening(&ui);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    for list in ["From account", "Font"] {
        ui.click_in(list);
        press(&ui, Key::Escape);
        no_mail_command(&ui, &ran, list);
    }
    ui.click_in(&button(&ui, "Save draft"));
    assert_eq!(jobs.borrow().len(), 1);
    no_mail_command(&ui, &ran, "saving");
    on_job_done(
        id,
        "draft",
        false,
        Ok(json!({"id": "draft-1", "revision": 1})),
    );
    update_timers_and_animations();
    no_mail_command(&ui, &ran, "saved");
    // The next button is Attach. A click on it opens a dialog of the system; when
    // that is cancelled, the keyboard is on the button, as here.
    press(&ui, Key::Tab);
    no_mail_command(&ui, &ran, "Attach");
    assert_eq!((subject(id), body(id)), ("Lunch".into(), "Hello".into()));
}

#[test]
fn a_draft_has_the_keyboard_when_it_opens_and_when_its_tab_is_chosen() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let ran = listening(&ui);
    // A reply: in the text, above what is there. No click, and Backspace at once.
    let reply = open_draft(draft(), None);
    press(&ui, Key::Backspace);
    ui.type_text("qz");
    assert_eq!(body(reply), "qzHello");
    press(&ui, Key::Backspace);
    assert_eq!(body(reply), "qHello");
    assert!(ran.borrow().is_empty(), "{:?}", ran.borrow());

    // A new message: in To.
    let new = open_draft(sample_init("a1", "imap"), None);
    update_timers_and_animations();
    ui.type_text("bo");
    let to = with_session(new, |s| s.recipient_inputs[0].clone()).unwrap();
    assert_eq!(to, "bo", "subject {:?}, text {:?}", subject(new), body(new));
    no_mail_command(&ui, &ran, "a new message");

    // A forward has nobody to go to yet: in To as well.
    let forward = open_draft(
        DraftInit {
            subject: "Fwd: Lunch".into(),
            body: "Hello".into(),
            has_quote: true,
            quote_summary: "Ann wrote".into(),
            ..sample_init("a1", "imap")
        },
        None,
    );
    update_timers_and_animations();
    ui.type_text("cy");
    let to = with_session(forward, |s| s.recipient_inputs[0].clone()).unwrap();
    assert_eq!((to.as_str(), body(forward).as_str()), ("cy", "Hello"));
    assert_eq!(subject(forward), "Fwd: Lunch");
    no_mail_command(&ui, &ran, "a forward");

    // The other tab, chosen after a search.
    ui.click_in("Search current view");
    ui.invoke_compose_switch_tab(reply as i32);
    update_timers_and_animations();
    let before = body(reply);
    ui.type_text("w");
    assert_eq!(body(reply).len(), before.len() + 1);
    assert!(ui.get_search().is_empty(), "{:?}", ui.get_search());
    assert!(ran.borrow().is_empty(), "{:?}", ran.borrow());
}

#[test]
fn a_menu_or_a_dialog_gives_the_keyboard_back_to_the_field() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let ran = listening(&ui);
    ui.set_has_account(true);
    ui.set_tools(crate::workspace::strings(&["Reply", "Move"]));
    ui.on_menu_items(|_| crate::workspace::strings(&["Inbox", "Move"]));
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    ui.click_in("Subject");
    press(&ui, Key::LeftArrow);
    ui.invoke_open_menu("Move".into(), 100.);
    update_timers_and_animations();
    assert!(ui.get_flyout().row_count() > 0);
    press(&ui, Key::Escape);
    assert_eq!(ui.get_flyout().row_count(), 0);
    press(&ui, Key::Backspace);
    ui.type_text("x");
    assert_eq!(subject(id), "Lunxh", "text {:?}", body(id));

    ui.set_form("Move".into());
    wait();
    ui.set_form("".into());
    wait();
    press(&ui, Key::Backspace);
    ui.type_text("y");
    assert_eq!(subject(id), "Lunyh", "text {:?}", body(id));
    no_mail_command(&ui, &ran, "after a menu and a dialog");
}

/// A mail in the list, and the buttons that work on it. What they run is noted.
fn a_mail_behind(ui: &Desktop) -> Ran {
    ui.set_has_account(true);
    ui.set_rows(crate::workspace::model(vec![crate::Row {
        title: "Trip".into(),
        subtitle: "Ann".into(),
        mailbox: -1,
        ..Default::default()
    }]));
    ui.set_tools(crate::workspace::strings(&["Reply", "Trash", "Archive"]));
    ui.on_menu_items(|_| crate::workspace::strings(&["Inbox", "Move"]));
    crate::workspace::ribbon_letters(ui);
    let cmds = Ran::default();
    let noted = cmds.clone();
    ui.on_cmd(move |name| noted.borrow_mut().push(name.to_string()));
    cmds
}

// A Mac has no ribbon letters.
#[cfg(not(target_os = "macos"))]
#[test]
fn the_ribbon_letters_leave_the_mail_behind_a_draft_alone() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let ran = listening(&ui);
    let cmds = a_mail_behind(&ui);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    // Trash, Archive, Move, star, Undo and More.
    for letter in ["d", "e", "m", "g", "b", "y"] {
        press(&ui, Key::Alt);
        assert!(ui.get_key_tips(), "{letter}");
        press(&ui, letter);
        assert!(!ui.get_key_tips(), "{letter}");
        assert!(cmds.borrow().is_empty(), "{letter}: {:?}", cmds.borrow());
        assert_eq!(ui.get_flyout().row_count(), 0, "{letter}");
    }
    // The draft still has the keyboard, and no letter got into it.
    assert_eq!(body(id), "Hello");
    ui.type_text("x");
    assert_eq!(body(id), "xHello");
    // An answer leaves the mail as it is.
    press(&ui, Key::Alt);
    press(&ui, "r");
    assert_eq!(*cmds.borrow(), ["Reply"]);
    // In the list the same letters work as before.
    ui.click_in("Ann Trip");
    press(&ui, Key::Alt);
    press(&ui, "d");
    assert_eq!(*cmds.borrow(), ["Reply", "Trash"]);
    assert!(ran.borrow().is_empty(), "{:?}", ran.borrow());
}

#[cfg(not(target_os = "macos"))]
#[test]
fn alt_with_a_letter_the_draft_uses_shows_no_ribbon_letters() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let ran = listening(&ui);
    let cmds = a_mail_behind(&ui);
    open_draft(draft(), None);
    update_timers_and_animations();
    ui.window().dispatch_event(WindowEvent::KeyPressed {
        text: Key::Alt.into(),
    });
    press(&ui, "s");
    ui.window().dispatch_event(WindowEvent::KeyReleased {
        text: Key::Alt.into(),
    });
    update_timers_and_animations();
    assert!(!ui.get_key_tips());
    press(&ui, "d");
    assert!(cmds.borrow().is_empty(), "{:?}", cmds.borrow());
    assert!(ran.borrow().is_empty(), "{:?}", ran.borrow());
}

#[test]
fn a_click_on_a_button_beside_a_draft_leaves_the_keyboard_with_the_draft() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let ran = listening(&ui);
    let cmds = a_mail_behind(&ui);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    ui.click_in("Delete (Del)");
    assert_eq!(*cmds.borrow(), ["Trash"]);
    ui.type_text("a b");
    press(&ui, Key::Return);
    assert_eq!(*cmds.borrow(), ["Trash"]);
    assert!(body(id).contains("a b"), "{:?}", body(id));

    // A button above the list, and one that opens a menu.
    let sync = if cfg!(target_os = "macos") {
        "Sync this mailbox now (Cmd+K)"
    } else {
        "Sync this mailbox now (F9)"
    };
    ui.click_in(sync);
    ui.type_text("c d");
    press(&ui, Key::Return);
    assert_eq!(*cmds.borrow(), ["Trash", "Refresh"]);
    assert!(body(id).contains("c d"), "{:?}", body(id));
    ui.click_in("More actions");
    assert!(ui.get_flyout().row_count() > 0);
    press(&ui, Key::Escape);
    assert_eq!(ui.get_flyout().row_count(), 0);
    ui.type_text("e f");
    press(&ui, Key::Return);
    assert_eq!(ui.get_flyout().row_count(), 0);
    assert!(body(id).contains("e f"), "{:?}", body(id));

    // Printing with its letter.
    #[cfg(not(target_os = "macos"))]
    {
        press(&ui, Key::Alt);
        press(&ui, "p");
        ui.type_text("g h");
        assert_eq!(*cmds.borrow(), ["Trash", "Refresh", "Print"]);
        assert!(body(id).contains("g h"), "{:?}", body(id));
    }
    assert!(ran.borrow().is_empty(), "{:?}", ran.borrow());
}

#[test]
fn a_button_pressed_by_a_screen_reader_leaves_the_keyboard_with_the_draft() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let ran = listening(&ui);
    let cmds = a_mail_behind(&ui);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    ElementHandle::find_by_accessible_label(&ui, "Delete (Del)")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    update_timers_and_animations();
    assert_eq!(*cmds.borrow(), ["Trash"]);
    ui.type_text("a b");
    assert_eq!(*cmds.borrow(), ["Trash"]);
    assert!(body(id).contains("a b"), "{:?}", body(id));
    assert!(ran.borrow().is_empty(), "{:?}", ran.borrow());
}

#[test]
fn a_click_on_an_empty_place_of_the_folders_leaves_the_keyboard_with_the_draft() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let _ran = listening(&ui);
    let _cmds = a_mail_behind(&ui);
    let keys = Ran::default();
    let noted = keys.clone();
    ui.on_folder_key(move |_, key| noted.borrow_mut().push(key.to_string()));
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    let folders = ElementHandle::find_by_element_id(&ui, "Desktop::fkeys")
        .next()
        .unwrap();
    let (p, s) = (folders.absolute_position(), folders.size());
    let empty = slint::LogicalPosition::new(p.x + 60., p.y + s.height - 12.);
    ui.click(empty);
    press(&ui, Key::Delete);
    assert!(keys.borrow().is_empty(), "{:?}", keys.borrow());
    assert_eq!(body(id), "ello");
    // From the list, the same click gives the folders the keyboard, as before.
    ui.click_in("Ann Trip");
    ui.click(empty);
    press(&ui, Key::Delete);
    assert_eq!(*keys.borrow(), ["Delete"]);
    assert_eq!(body(id), "ello");
}

#[test]
fn the_settings_have_the_keys_of_the_window_while_a_draft_is_open() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let ran = listening(&ui);
    ui.set_has_account(true);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    ui.type_text("x");
    assert_eq!(body(id), "xHello");
    ui.click_in("Settings");
    ui.set_mode("Settings".into());
    wait();
    ui.with_control("1");
    assert_eq!(*ran.borrow(), ["Mail"]);
    // Back at the mail, the draft goes on.
    ui.set_mode("Mail".into());
    wait();
    ui.named("Subject");
    wait();
    ui.type_text("y");
    assert_eq!(body(id), "xyHello");
}

#[test]
fn the_calendar_has_its_keys_while_a_draft_is_open() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let ran = listening(&ui);
    ui.set_has_account(true);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    ui.click_in("Subject");
    press(&ui, Key::End);
    ui.type_text("x");
    assert_eq!(subject(id), "Lunchx");

    // With Ctrl+2: nobody clicked.
    ui.set_mode("Calendar".into());
    wait();
    press(&ui, Key::RightArrow);
    assert_eq!(*ran.borrow(), ["Next day"]);
    // With its button.
    let name = if cfg!(target_os = "macos") {
        "Calendar (Cmd+2)"
    } else {
        "Calendar (Ctrl+2)"
    };
    ui.click_in(name);
    press(&ui, Key::RightArrow);
    assert_eq!(ran.borrow().len(), 2, "{:?}", ran.borrow());
    // After a dialog.
    ui.set_form("Move".into());
    wait();
    ui.set_form("".into());
    wait();
    press(&ui, Key::RightArrow);
    assert_eq!(*ran.borrow(), ["Next day", "Next day", "Next day"]);
    assert_eq!((subject(id), body(id)), ("Lunchx".into(), "Hello".into()));

    // Back at the mail, the draft goes on in the same field.
    ran.borrow_mut().clear();
    ui.set_mode("Mail".into());
    wait();
    ui.named("Subject");
    wait();
    press(&ui, Key::End);
    ui.type_text("y");
    assert_eq!(subject(id), "Lunchxy", "text {:?}", body(id));
    no_mail_command(&ui, &ran, "back from the calendar");
}

#[test]
fn a_click_in_the_list_beside_a_draft_brings_its_keys_back() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let ran = listening(&ui);
    ui.set_has_account(true);
    ui.set_rows(crate::workspace::model(vec![crate::Row {
        title: "Trip".into(),
        subtitle: "Ann".into(),
        mailbox: -1,
        ..Default::default()
    }]));
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    press(&ui, Key::Delete);
    assert_eq!(body(id), "ello");
    assert!(ran.borrow().is_empty(), "{:?}", ran.borrow());
    ui.click_in("Ann Trip");
    press(&ui, Key::Delete);
    assert_eq!(*ran.borrow(), ["Trash"]);
    // A menu closed there leaves the keyboard there.
    ui.set_tools(crate::workspace::strings(&["Reply", "Move"]));
    ui.on_menu_items(|_| crate::workspace::strings(&["Inbox", "Move"]));
    ui.invoke_open_menu("Move".into(), 100.);
    update_timers_and_animations();
    press(&ui, Key::Escape);
    press(&ui, Key::Delete);
    assert_eq!(*ran.borrow(), ["Trash", "Trash"]);
    assert_eq!(body(id), "ello");
}
