//! Another Maktab app changes the theme and the language while a message is
//! being written in the main window: the message keeps the keyboard, in the
//! same field, and no key reaches the mail behind it.

use super::empty_clicks::{body, desktop, draft, Writing};
use super::*;
use i_slint_backend_testing::mock_elapsed_time;
use maktab_kit::{
    settings::Look,
    shared::{Language, Theme},
};
use slint::platform::{update_timers_and_animations, WindowEvent};

type Ran = Rc<RefCell<Vec<String>>>;

/// Shows a mailbox in `ui`. What the keys of its list run is noted.
fn mailbox(ui: &Desktop) -> (tempfile::TempDir, Ran) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let mut ws =
        Workspace::new(crate::reader::Reader::manual(), store.accounts().unwrap()).unwrap();
    ws.refresh(ui).unwrap();
    crate::STATE.with(|s| *s.borrow_mut() = Some(ws));
    let ran = Ran::default();
    ui.on_shortcut({
        let (ran, ui) = (ran.clone(), ui.as_weak());
        move |text, ctrl, shift, alt, typing| {
            let note = |command: &str| ran.borrow_mut().push(command.to_owned());
            crate::handle_shortcut(&ui.unwrap(), &text, ctrl, shift, alt, typing, note, note)
        }
    });
    (dir, ran)
}

fn with_mailbox<T>(f: impl FnOnce(&mut Workspace) -> T) -> T {
    crate::STATE.with(|s| f(s.borrow_mut().as_mut().unwrap()))
}

fn show(ui: &Desktop, theme: Theme, language: Language) {
    let look = Look {
        dark: theme == Theme::Dark,
        rtl: language == Language::Arabic,
        page: 1,
        language,
        theme,
        saved: true,
    };
    crate::show_look(ui, &look, None);
    wait();
    assert_eq!(ui.get_dark(), look.dark);
}

fn wait() {
    mock_elapsed_time(Duration::from_millis(600));
    update_timers_and_animations();
}

fn tap(ui: &Desktop, key: Key) {
    let text = SharedString::from(key);
    ui.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    ui.window()
        .dispatch_event(WindowEvent::KeyReleased { text });
    update_timers_and_animations();
}

fn subject(id: u64) -> String {
    with_session(id, |s| s.subject.clone()).unwrap()
}

#[test]
fn a_new_look_leaves_the_keyboard_with_the_draft_and_with_its_question() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let (_dir, ran) = mailbox(&ui);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    ui.click_in("Subject");
    tap(&ui, Key::End);
    ui.type_text("q");
    show(&ui, Theme::Dark, Language::Arabic);
    ui.type_text("zx");
    // A letter of the message, not the mail in the list.
    tap(&ui, Key::Backspace);
    assert_eq!(subject(id), "Lunchqz", "text {:?}", body(id));

    // Its own question stays, and nothing changes behind it.
    handle_action(id, "discard", "");
    wait();
    show(&ui, Theme::Light, Language::English);
    assert!(with_session(id, |s| s.discard_confirm && s.is_locked()).unwrap());
    // Drawn, so the question has the keyboard.
    ui.named("Keep editing");
    wait();
    ui.type_text("lost");
    tap(&ui, Key::Backspace);
    assert_eq!(subject(id), "Lunchqz");
    tap(&ui, Key::Escape);
    assert!(!with_session(id, |s| s.is_locked()).unwrap());
    ui.type_text("k");
    assert_eq!(subject(id), "Lunchqzk", "text {:?}", body(id));

    // So does the question about closing Bareed.
    assert!(with_mailbox(|w| w.confirm_exit_with_unsaved_drafts(&ui)));
    wait();
    show(&ui, Theme::Dark, Language::Arabic);
    assert_eq!(ui.get_form(), crate::workspace::UNSAVED_DRAFTS);
    with_mailbox(|w| w.submit("Keep editing", &ui)).unwrap();
    wait();
    // The list is drawn again now.
    crate::retranslate_when_free(&ui);
    wait();
    ui.type_text("j");
    assert_eq!(subject(id), "Lunchqzkj", "text {:?}", body(id));
    assert_eq!(body(id), "Hello");
    assert!(ran.borrow().is_empty(), "{:?}", ran.borrow());
    crate::STATE.with(|s| s.borrow_mut().take());
}

#[test]
fn a_new_look_in_settings_does_not_lose_the_place_in_the_draft() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let (_dir, ran) = mailbox(&ui);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    ui.click_in("Subject");
    tap(&ui, Key::End);
    ui.type_text("q");
    let go = |section: &str| {
        with_mailbox(|w| {
            w.section = section.into();
            w.refresh(&ui).unwrap();
        });
        wait();
    };
    go("Settings");
    show(&ui, Theme::Dark, Language::Arabic);
    show(&ui, Theme::Light, Language::English);
    assert_eq!(ui.get_mode(), "Settings");
    assert_eq!(subject(id), "Lunchq");
    // The keys are the window's there.
    ui.with_control("1");
    assert_eq!(*ran.borrow(), ["Mail"]);
    go("Mail");
    ui.named("Subject");
    wait();
    tap(&ui, Key::End);
    ui.type_text("z");
    assert_eq!(subject(id), "Lunchqz", "text {:?}", body(id));
    crate::STATE.with(|s| s.borrow_mut().take());
}
