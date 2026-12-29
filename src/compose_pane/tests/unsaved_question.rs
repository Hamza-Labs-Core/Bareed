//! The question about unsaved changes: Save draft, Keep editing, Discard.

use super::empty_clicks::{body, desktop, draft, Writing};
use super::*;
use i_slint_backend_testing::{mock_elapsed_time, AccessibleRole, ElementHandle};
use slint::platform::{update_timers_and_animations, WindowEvent};

/// The three buttons, as they follow each other from the left.
fn buttons<W: Writing>(w: &W) -> Vec<(String, ElementHandle)> {
    let row = w.named("Keep editing").absolute_position().y;
    let mut found: Vec<_> = ["Save draft", "Keep editing", "Discard"]
        .into_iter()
        .flat_map(|label| {
            ElementHandle::find_by_accessible_label(w, label)
                .filter(|e| e.accessible_role() == Some(AccessibleRole::Button))
                .filter(|e| (e.absolute_position().y - row).abs() < 1.)
                .map(move |e| (label.to_owned(), e))
                .collect::<Vec<_>>()
        })
        .collect();
    found.sort_by(|a, b| {
        a.1.absolute_position()
            .x
            .total_cmp(&b.1.absolute_position().x)
    });
    found
}

fn asked(id: u64) -> bool {
    with_session(id, |s| s.discard_confirm).unwrap()
}

fn ask(id: u64) {
    handle_field_edited(id, "subject", "Do not lose me");
    handle_action(id, "discard", "");
    update_timers_and_animations();
    assert!(asked(id));
}

fn tap<W: Writing>(w: &W, key: impl Into<SharedString>) {
    let text = key.into();
    w.window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    w.window().dispatch_event(WindowEvent::KeyReleased { text });
    update_timers_and_animations();
}

fn hold<W: Writing>(w: &W, key: impl Into<SharedString>) {
    w.window()
        .dispatch_event(WindowEvent::KeyPressRepeated { text: key.into() });
    update_timers_and_animations();
}

/// The place of the button `at` this position, counted from the left.
fn middle_of<W: Writing>(w: &W, at: usize) -> slint::LogicalPosition {
    let (_, button) = buttons(w).remove(at);
    let (p, s) = (button.absolute_position(), button.size());
    slint::LogicalPosition::new(p.x + s.width / 2., p.y + s.height / 2.)
}

fn wait() {
    mock_elapsed_time(std::time::Duration::from_millis(600));
    update_timers_and_animations();
}

fn answers<W: Writing>(w: &W, id: u64) {
    w.click_in("Message body");
    ask(id);
    let names: Vec<_> = buttons(w).into_iter().map(|b| b.0).collect();
    assert_eq!(names, ["Save draft", "Keep editing", "Discard"]);

    // Escape goes on with the message, and typing with it.
    tap(w, Key::Escape);
    assert!(!asked(id));
    w.type_text("qz");
    assert!(body(id).contains("qz"), "{:?}", body(id));

    // An Escape still held down from something else does not answer.
    ask(id);
    hold(w, Key::Escape);
    assert!(asked(id));

    // The second click of a double-click answers nothing, on any button.
    for at in 0..3 {
        w.click(middle_of(w, at));
        assert!(asked(id), "button {at}");
    }

    // The button gives the keyboard back to the text.
    wait();
    w.click(middle_of(w, 1));
    assert!(!asked(id));
    w.type_text("xj");
    assert!(body(id).contains("xj"), "{:?}", body(id));
    assert_eq!(
        with_session(id, |s| s.subject.clone()).unwrap(),
        "Do not lose me"
    );
}

#[test]
fn the_question_goes_back_to_the_message_in_the_main_window() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    answers(&ui, id);
}

#[test]
fn the_question_goes_back_to_the_message_in_its_own_window() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    pop_out_session(id);
    let win = draft_window(id);
    win.window().set_size(slint::PhysicalSize::new(1000, 700));
    answers(&win, id);
}

/// The question about another message is a new one, also in the same place.
#[test]
fn a_click_does_not_answer_the_question_that_took_the_place_of_another() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let first = open_draft(draft(), None);
    ask(first);
    let second = open_draft(draft(), None);
    ask(second);
    wait();
    activate_inline(first);
    update_timers_and_animations();
    ui.click(middle_of(&ui, 1));
    assert!(asked(first) && asked(second));
    wait();
    ui.click(middle_of(&ui, 1));
    assert!(!asked(first) && asked(second));
}

#[test]
fn the_question_follows_the_language_while_it_is_open() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    ask(id);
    // `_lock` puts the language back.
    crate::i18n::set_lang(crate::i18n::Lang::Ar);
    crate::i18n::apply_ui_lang(&ui);
    ui.set_rtl(true);
    ui.global::<crate::Dir>().set_rtl(true);
    update_timers_and_animations();
    assert!(asked(id));
    let place = |label: &str| {
        let button = ElementHandle::find_by_accessible_label(&ui, label)
            .filter(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .max_by(|a, b| a.absolute_position().y.total_cmp(&b.absolute_position().y));
        button
            .unwrap_or_else(|| panic!("no {label}"))
            .absolute_position()
            .x
    };
    // From the right: save, go on, lose.
    assert!(place("حفظ المسودة") > place("متابعة التحرير"));
    assert!(place("متابعة التحرير") > place("تجاهل"));
}

#[test]
fn a_file_dropped_behind_the_question_is_not_taken() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    ask(id);
    handle_dropped_file(id, "late.txt".into());
    assert_eq!(with_session(id, |s| s.attaching), Some(0));
    assert!(asked(id));
}

/// A slow drive: the draft is still being saved when Save draft is chosen.
#[test]
fn save_draft_waits_for_a_save_that_is_still_running() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    handle_field_edited(id, "subject", "First");
    handle_action(id, "save", "");
    assert_eq!(jobs.borrow().len(), 1);
    ask(id);
    handle_action(id, "discard-save", "");
    assert!(!asked(id));
    assert!(with_session(id, |s| s.is_frozen()).unwrap());
    // The newer change is saved as well before the draft closes.
    let saved = || Ok(json!({"id": "draft-1", "revision": 1}));
    on_job_done(id, "draft", false, saved());
    assert_eq!(jobs.borrow().len(), 2);
    assert_eq!(jobs.borrow()[1].2["body"]["subject"], "Do not lose me");
    // A save that fails goes back to the message.
    on_job_done(id, "draft", false, Err("disk busy".into()));
    assert!(!with_session(id, |s| s.is_frozen()).unwrap());
    assert_eq!(
        with_session(id, |s| s.subject.clone()).unwrap(),
        "Do not lose me"
    );
    handle_action(id, "discard-save", "");
    on_job_done(id, "draft", false, saved());
    assert!(with_session(id, |_| ()).is_none());
}

#[test]
fn an_automatic_save_does_not_stand_in_for_save_draft() {
    let mut draft = DraftLifecycle::default();
    draft.mark_edited();
    assert!(!draft.close_after_running_save(), "nothing is running");
    assert!(draft.begin_save(true, "a1".into(), 0, vec![], false));
    assert!(draft.close_after_running_save());
    assert!(draft.is_frozen());
    let (_, next) = draft.finish_save(true, 0);
    assert_eq!(next, SaveCompletion::SaveAgainAndClose);
}

/// Letters, Ctrl+S and Ctrl+Enter wait for the answer.
fn nothing_goes_past_the_question<W: Writing>(w: &W, id: u64, jobs: &CapturedJobList) {
    w.click_in("Message body");
    ask(id);
    let before = body(id);
    // Drawn, so the question has the keyboard.
    assert_eq!(buttons(w).len(), 3);
    update_timers_and_animations();
    w.type_text("lost");
    w.with_control("s");
    w.with_control(Key::Return);
    // The Send button of the toolbar and a click into the text do not either.
    handle_action(id, "send", "");
    w.click_in("Message body");
    w.type_text("lost");
    w.with_control(Key::Return);
    assert!(asked(id));
    assert_eq!(body(id), before);
    assert!(jobs.borrow().is_empty());

    // Tab goes back to the question, and Enter saves.
    tap(w, Key::Tab);
    hold(w, Key::Return);
    assert!(asked(id) && jobs.borrow().is_empty());
    tap(w, Key::Return);
    assert!(!asked(id));
    assert_eq!(jobs.borrow().len(), 1);
    assert_eq!(jobs.borrow()[0].2["op"], "draft");
    // A save that fails goes back to the message, and typing with it.
    on_job_done(id, "draft", false, Err("disk full".into()));
    update_timers_and_animations();
    w.type_text("qz");
    assert!(body(id).contains("qz"), "{:?}", body(id));
}

#[test]
fn nothing_goes_past_the_question_in_the_main_window() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    nothing_goes_past_the_question(&ui, id, &jobs);
}

#[test]
fn nothing_goes_past_the_question_in_its_own_window() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    pop_out_session(id);
    let win = draft_window(id);
    win.window().set_size(slint::PhysicalSize::new(1000, 700));
    nothing_goes_past_the_question(&win, id, &jobs);
}

#[test]
fn keep_editing_goes_back_to_the_subject() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    ui.click_in("Subject");
    ui.type_text("s");
    handle_action(id, "discard", "");
    assert_eq!(buttons(&ui).len(), 3);
    update_timers_and_animations();
    let subject = || with_session(id, |s| s.subject.clone()).unwrap();
    let before = subject();
    ui.type_text("lost");
    assert_eq!(subject(), before);
    tap(&ui, Key::Escape);
    ui.type_text("qz");
    assert!(subject().contains("qz"), "{:?}", subject());
    assert_eq!(body(id), "Hello");
}

/// The drop-down of that name, and whether its list is open.
fn list_is_open<W: Writing>(w: &W, label: &str) -> bool {
    let found = ElementHandle::find_by_accessible_label(w, label)
        .find(|e| e.accessible_role() == Some(AccessibleRole::Combobox));
    found.unwrap_or_else(|| panic!("no {label}")).accessible_expanded() == Some(true)
}

/// Enter answers with Save draft: it has the keyboard.
fn enter_saves<W: Writing>(w: &W, id: u64, jobs: &CapturedJobList) {
    assert!(asked(id) && jobs.borrow().is_empty());
    tap(w, Key::Return);
    assert!(!asked(id));
    assert_eq!(jobs.borrow().len(), 1);
    assert_eq!(jobs.borrow()[0].2["op"], "draft");
    // The draft stays for the next part of the test.
    on_job_done(id, "draft", false, Err("disk full".into()));
    jobs.borrow_mut().clear();
    update_timers_and_animations();
}

#[test]
fn the_question_closes_an_open_list_and_keeps_the_keyboard() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    handle_field_edited(id, "subject", "Do not lose me");
    pop_out_session(id);
    let win = draft_window(id);
    win.window().set_size(slint::PhysicalSize::new(1000, 700));
    win.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    let close = || {
        assert_eq!(
            handle_popout_close_request(id),
            slint::CloseRequestResponse::KeepWindowShown
        );
        update_timers_and_animations();
        assert_eq!(buttons(&win).len(), 3);
        update_timers_and_animations();
    };
    win.click_in("Font");
    assert!(list_is_open(&win, "Font"));
    close();
    assert!(!list_is_open(&win, "Font"));
    enter_saves(&win, id, &jobs);

    // From the box, Tab goes back to the question. Its list stays closed.
    close();
    win.click_in("Font");
    assert!(!list_is_open(&win, "Font"));
    tap(&win, Key::Tab);
    enter_saves(&win, id, &jobs);
    // So does Enter, which is no answer then.
    close();
    win.click_in("Font");
    tap(&win, Key::Return);
    enter_saves(&win, id, &jobs);

    // Tab goes round the three buttons, both ways.
    close();
    for _ in 0..3 {
        tap(&win, Key::Tab);
    }
    enter_saves(&win, id, &jobs);
    close();
    tap(&win, Key::Tab);
    tap(&win, Key::Return);
    assert!(!asked(id) && jobs.borrow().is_empty(), "Keep editing");
    close();
    tap(&win, Key::Backtab);
    tap(&win, Key::Return);
    assert!(with_session(id, |_| ()).is_none(), "Discard");
}

#[test]
fn the_message_stays_as_it_is_behind_the_question() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    let file = Arc::new(Picked {
        id: "f1".into(),
        name: "a.txt".into(),
        bytes: b"a".to_vec(),
    });
    with_session(id, |s| s.attaching += 1);
    finish_files_attach(id, vec![file], vec![]);
    ask(id);
    let state = || {
        with_session(id, |s| {
            let files: Vec<_> = s.files.iter().map(|f| f.id.clone()).collect();
            (
                (s.account.clone(), s.combined_recipient(0), s.subject.clone()),
                (files, s.doc.to_plain_text(), s.lifecycle.edit_gen),
            )
        })
        .unwrap()
    };
    let before = state();
    assert_eq!(before.1 .0.len(), 1);
    handle_switch_account(id, 1);
    handle_field_edited(id, "to", "eve@example.test, ");
    handle_field_edited(id, "subject", "Other");
    handle_remove_recipient(id, 0, "bob@example.test");
    handle_remove_file(id, &before.1 .0[0]);
    with_session(id, |s| {
        let hit = SpellHitRect {
            block: 0,
            start: 0,
            end: 5,
            word: "Hello".into(),
            x: 0.,
            y: 0.,
            w: 30.,
            h: 16.,
        };
        s.active_spell = Some((hit, s.doc.revision(), vec!["Help".into()]));
    });
    handle_apply_spell(id, "Help");
    paste_plain_text_into_session(id, "pasted");
    assert!(asked(id));
    assert_eq!(state(), before);
    // Afterwards they work again.
    handle_action(id, "discard-cancel", "");
    handle_apply_spell(id, "Help");
    handle_remove_file(id, &before.1 .0[0]);
    handle_remove_recipient(id, 0, "bob@example.test");
    handle_switch_account(id, 1);
    let after = state();
    assert_eq!((after.0 .0.as_str(), after.0 .1.as_str()), ("acct2", ""));
    assert!(after.1 .0.is_empty() && after.1 .1.starts_with("Help"));
}

fn left_alone(id: u64) {
    with_session(id, |s| s.last_edit = Instant::now() - Duration::from_secs(10));
}

#[test]
fn other_drafts_are_still_saved_while_a_question_is_open() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let other = open_draft(draft(), None);
    handle_field_edited(other, "subject", "Saved by itself");
    let id = open_draft(draft(), None);
    ask(id);
    left_alone(id);
    left_alone(other);
    tick_autosave();
    let saved: Vec<_> = jobs.borrow().iter().map(|j| j.2["body"]["subject"].clone()).collect();
    assert_eq!(saved, ["Saved by itself"]);
    assert!(asked(id));
}

#[test]
fn closing_bareed_asks_about_all_drafts_with_the_same_buttons() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let mut ws = Workspace::new(crate::reader::Reader::manual(), store.accounts().unwrap()).unwrap();
    let [first, second] = ["One", "Two"].map(|subject| {
        let id = open_draft(draft(), None);
        handle_field_edited(id, "subject", subject);
        id
    });
    assert!(ws.confirm_exit_with_unsaved_drafts(&ui));
    assert_eq!(ui.get_form_title(), "Save 2 drafts before closing Bareed?");
    let actions: Vec<_> = slint::Model::iter(&ui.get_form_actions()).collect();
    assert_eq!(actions, ["Save draft", "Keep editing", "Discard"]);

    let (told, answers) = (Rc::new(RefCell::new(vec![])), Rc::new(RefCell::new(vec![])));
    ui.on_submit({
        let answers = answers.clone();
        move |answer| answers.borrow_mut().push(answer)
    });
    ui.on_shortcut({
        let told = told.clone();
        move |key, _, _, _, _| {
            told.borrow_mut().push(key);
            "".into()
        }
    });
    let place = |label: &str| {
        let found = ElementHandle::find_by_accessible_label(&ui, label)
            .filter(|e| e.accessible_role() == Some(AccessibleRole::Button))
            .max_by(|a, b| a.absolute_position().y.total_cmp(&b.absolute_position().y));
        let button = found.unwrap_or_else(|| panic!("no {label}"));
        let (p, s) = (button.absolute_position(), button.size());
        slint::LogicalPosition::new(p.x + s.width / 2., p.y + s.height / 2.)
    };
    assert!(place("Save draft").x < place("Keep editing").x);
    assert!(place("Keep editing").x < place("Discard").x);
    update_timers_and_animations();
    // Nobody has read it yet, and keys held down are no answer.
    ui.click(place("Discard"));
    hold(&ui, Key::Return);
    hold(&ui, Key::Escape);
    ui.with_control(Key::Return);
    assert!(answers.borrow().is_empty(), "{:?}", answers.borrow());
    wait();
    ui.click(place("Discard"));
    tap(&ui, Key::Escape);
    assert_eq!(*answers.borrow(), ["Discard", "Cancel"]);

    // Keep editing leaves everything as it was.
    assert_eq!(ws.submit("Keep editing", &ui).unwrap(), None);
    assert!(ui.get_form().is_empty());
    assert_eq!(unsaved_counts(None), (2, 0));

    // A draft saved by itself meanwhile is no reason to ask again.
    assert!(ws.confirm_exit_with_unsaved_drafts(&ui));
    with_session(first, |s| {
        s.draft_id = Some("saved-1".into());
        s.lifecycle.saved_gen = s.lifecycle.edit_gen;
    });
    assert_eq!(unsaved_counts(None), (1, 0));
    let leave = json!({"op":"exit-app","allowUnsavedDrafts":true});
    assert_eq!(ws.submit("Discard", &ui).unwrap(), Some(leave));
    // One that was written in is.
    handle_field_edited(second, "subject", "Two and more");
    assert!(ws.submit("Discard", &ui).is_err());
    assert_eq!(ui.get_form(), crate::workspace::UNSAVED_DRAFTS);
    assert_eq!(ui.get_form_title(), "Save 1 draft before closing Bareed?");
    ws.close_form(&ui);
}

/// Keep editing on the question about closing Bareed goes back to the field, or
/// to the message in its own window.
#[test]
fn keep_editing_instead_of_closing_bareed_goes_back_to_where_it_was() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let mut ws = Workspace::new(crate::reader::Reader::manual(), store.accounts().unwrap()).unwrap();
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    ui.click_in("Subject");
    ui.type_text("s");
    assert!(ws.confirm_exit_with_unsaved_drafts(&ui));
    wait();
    assert_eq!(ws.submit("Keep editing", &ui).unwrap(), None);
    wait();
    ui.type_text("qz");
    let subject = with_session(id, |s| s.subject.clone()).unwrap();
    assert!(subject.contains("qz"), "{subject:?}, text {:?}", body(id));
    assert_eq!(body(id), "Hello");

    // A list of the main window does not stay on top of the question.
    ui.click_in("Font");
    assert!(list_is_open(&ui, "Font"));
    assert!(ws.confirm_exit_with_unsaved_drafts(&ui));
    wait();
    assert!(!list_is_open(&ui, "Font"));
    ws.submit("Keep editing", &ui).unwrap();
    wait();

    // Quit in a window of its own, with another draft in the main window.
    let other = open_draft(draft(), None);
    pop_out_session(other);
    crate::wire_quit(&ui);
    ui.window()
        .on_close_requested(|| slint::CloseRequestResponse::KeepWindowShown);
    draft_window(other).invoke_ask_to_quit();
    wait();
    ws.exit_asked_in = quit_asked_in();
    assert_eq!(ws.exit_asked_in, Some(other));
    assert_eq!(quit_asked_in(), None, "told once");
    assert!(ws.confirm_exit_with_unsaved_drafts(&ui));
    ws.submit("Keep editing", &ui).unwrap();
    assert!(!ui.get_back_to_draft());
    assert_eq!(ws.exit_asked_in, None);
}

/// The message behind the draft goes away, deleted on a phone, or its mailbox gets
/// another name: no menu was open, so the draft keeps the keyboard.
#[test]
fn typing_goes_on_in_the_draft_when_the_message_behind_it_goes_away() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    let menu = |items: &[&str]| crate::workspace::strings(items);
    let ran = Rc::new(RefCell::new(Vec::<String>::new()));
    ui.on_shortcut({
        let (ran, ui) = (ran.clone(), ui.as_weak());
        move |text, ctrl, shift, alt, typing| {
            let note = |command: &str| ran.borrow_mut().push(command.to_owned());
            crate::handle_shortcut(&ui.unwrap(), &text, ctrl, shift, alt, typing, note, note)
        }
    });
    ui.set_tools(menu(&["Reply"]));
    ui.set_mail_menu(menu(&[]));
    update_timers_and_animations();
    ui.click_in("Subject");
    ui.type_text("q");
    ui.set_tools(menu(&[]));
    ui.type_text("z");
    wait();
    ui.type_text("j");
    ui.set_flyout(menu(&[]));
    ui.set_mail_menu(menu(&[]));
    ui.set_account_name("me@example.test".into());
    wait();
    ui.type_text("x");
    let subject = with_session(id, |s| s.subject.clone()).unwrap();
    assert!(subject.contains("qzjx"), "{subject:?}, text {:?}", body(id));
    // Backspace takes a letter away, and never the mail in the list.
    tap(&ui, Key::Backspace);
    let subject = with_session(id, |s| s.subject.clone()).unwrap();
    assert!(subject.contains("qzj") && !subject.contains('x'), "{subject:?}");
    assert!(ran.borrow().is_empty(), "{:?}", ran.borrow());
    assert_eq!(body(id), "Hello");
}

#[test]
fn each_inline_tab_remembers_its_own_field() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let first = open_draft(draft(), None);
    wait();
    ui.click_in("Subject");
    ui.type_text("q");
    wait();
    let second = open_draft(draft(), None);
    wait();
    give_keys("text");
    wait();
    focus_inline_session(first);
    wait();
    ui.type_text("z");
    assert!(with_session(first, |s| s.subject.contains("qz")).unwrap());
    focus_inline_session(second);
    wait();
    ui.type_text("x");
    assert!(body(second).contains('x'));
}

/// Cmd+Q on macOS ends in `ask-to-quit`, from the app menu of any window.
#[test]
fn quitting_from_any_window_goes_through_the_close_question() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    crate::wire_quit(&ui);
    let closes = Rc::new(Cell::new(0));
    ui.window().on_close_requested({
        let closes = closes.clone();
        move || {
            closes.set(closes.get() + 1);
            slint::CloseRequestResponse::KeepWindowShown
        }
    });
    let id = open_draft(draft(), None);
    ui.invoke_ask_to_quit();
    wait();
    assert_eq!(closes.get(), 1);
    pop_out_session(id);
    draft_window(id).invoke_ask_to_quit();
    wait();
    assert_eq!(closes.get(), 2);
}

/// The end of the session where nobody is asked, with a store that answers each job by `answer`.
pub(super) fn session_ends(jobs: &CapturedJobList, answer: impl Fn(&Value) -> std::result::Result<Value, String>) -> bool {
    let heard = Cell::new(0);
    keep_for_shutdown(
        Keep::Drafts,
        Duration::from_secs(30),
        || jobs.borrow().len() > heard.get(),
        || loop {
            let next = jobs.borrow().get(heard.get()).map(|j| (j.0, j.2.clone(), j.4));
            let Some((id, request, autosave)) = next else {
                break;
            };
            heard.set(heard.get() + 1);
            on_job_done(id, "draft", autosave, answer(&request));
        },
    )
}

pub(super) fn stored(_: &Value) -> std::result::Result<Value, String> {
    Ok(json!({"id": "draft-1", "revision": 1}))
}

/// The same with a store so fast that every job has ended when anyone asks: none ever
/// seems to run, and one that starts while others are heard is told in the next round.
fn session_ends_with_a_fast_store(jobs: &CapturedJobList) -> bool {
    let heard = Cell::new(0);
    keep_for_shutdown(
        Keep::Drafts,
        Duration::from_secs(30),
        || false,
        || {
            let ended = jobs.borrow().len();
            while heard.get() < ended {
                let (id, request, autosave) = {
                    let jobs = jobs.borrow();
                    let job = &jobs[heard.get()];
                    (job.0, job.2.clone(), job.4)
                };
                heard.set(heard.get() + 1);
                on_job_done(id, request["op"].as_str().unwrap(), autosave, stored(&request));
            }
        },
    )
}

/// Send was chosen while the draft was still being saved.
#[test]
fn a_waiting_send_goes_out_when_the_session_ends() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    handle_field_edited(id, "subject", "On its way");
    handle_action(id, "save", "");
    handle_action(id, "send", "");
    assert_eq!(jobs.borrow().len(), 1, "it waits for the save");
    assert!(session_ends_with_a_fast_store(&jobs));
    let ops: Vec<_> = jobs.borrow().iter().map(|j| j.2["op"].clone()).collect();
    assert_eq!(ops, ["draft", "send"]);
    assert!(with_session(id, |_| ()).is_none(), "the end of the send was heard too");
}

/// Save draft on the question, while an automatic save with older text still runs.
#[test]
fn the_last_save_before_closing_is_done_when_the_session_ends() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    handle_field_edited(id, "subject", "Early");
    left_alone(id);
    tick_autosave();
    handle_field_edited(id, "subject", "Latest");
    handle_action(id, "discard", "");
    handle_action(id, "discard-save", "");
    assert_eq!(jobs.borrow().len(), 1, "it waits for the running save");
    assert!(session_ends_with_a_fast_store(&jobs));
    let subjects: Vec<_> = jobs.borrow().iter().map(|j| j.2["body"]["subject"].clone()).collect();
    assert_eq!(subjects, ["Early", "Latest"]);
    assert!(with_session(id, |_| ()).is_none(), "the end of the last save was heard too");
}

/// A reply has a recipient and a subject before anyone writes in it.
#[test]
fn a_reply_nobody_wrote_in_is_no_draft_when_the_session_ends() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    assert!(session_ends(&jobs, stored), "nothing of the user is missing");
    assert!(jobs.borrow().is_empty());
    handle_field_edited(id, "subject", "Written in");
    assert!(session_ends(&jobs, stored));
    assert_eq!(jobs.borrow().len(), 1);
}

#[test]
fn the_question_stays_open_when_an_unfinished_word_is_saved() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    with_session(id, |s| {
        s.doc.move_doc_end(false);
        s.doc.ime_preedit(" مؤقت", None);
    });
    ask(id);
    assert!(with_session(id, |s| s.doc.is_composing()).unwrap());
    assert!(session_ends(&jobs, stored));
    assert_eq!(jobs.borrow().last().unwrap().2["body"]["body"], "Hello مؤقت");
    assert!(asked(id), "the shutdown was called off, and nobody has answered");
}

fn unsaved_for_long(id: u64) {
    with_session(id, |s| s.unsaved_since = Some(Instant::now() - AUTOSAVE_LIMIT * 2));
}

/// Someone types on and on. The save takes neither the caret nor the keyboard away.
fn typing_on_is_saved<W: Writing>(w: &W, id: u64, jobs: &CapturedJobList) {
    jobs.borrow_mut().clear();
    w.click_in("Message body");
    w.type_text("qz");
    tick_autosave();
    assert!(jobs.borrow().is_empty(), "not after every key");
    unsaved_for_long(id);
    w.type_text("xj");
    // The input method is not interrupted.
    with_session(id, |s| s.doc.ime_preedit("vv", None));
    tick_autosave();
    assert!(jobs.borrow().is_empty());
    assert!(with_session(id, |s| s.doc.is_composing()).unwrap());
    with_session(id, |s| s.doc.ime_cancel());

    tick_autosave();
    assert_eq!(jobs.borrow().len(), 1);
    assert!(jobs.borrow()[0].4, "an automatic save");
    let saved = jobs.borrow()[0].2["body"]["body"].clone();
    assert!(saved.as_str().unwrap().contains("qzxj"), "{saved}");
    w.type_text("kw");
    on_job_done(id, "draft", true, stored(&json!({})));
    w.type_text("bn");
    assert!(body(id).contains("qzxjkwbn"), "{:?}", body(id));

    // The next one counts from the first change after that save.
    tick_autosave();
    assert_eq!(jobs.borrow().len(), 1);
    unsaved_for_long(id);
    w.type_text("m");
    tick_autosave();
    assert_eq!(jobs.borrow().len(), 2);
    on_job_done(id, "draft", true, stored(&json!({})));

    // The same in the subject.
    w.click_in("Subject");
    w.type_text("qz");
    unsaved_for_long(id);
    w.type_text("xj");
    tick_autosave();
    assert_eq!(jobs.borrow().len(), 3);
    on_job_done(id, "draft", true, stored(&json!({})));
    w.type_text("kw");
    let subject = with_session(id, |s| s.subject.clone()).unwrap();
    assert!(subject.contains("qzxjkw"), "{subject:?}");
}

#[test]
fn typing_without_a_pause_is_saved_in_the_main_window() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    typing_on_is_saved(&ui, id, &jobs);
}

#[test]
fn typing_without_a_pause_is_saved_in_its_own_window() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    pop_out_session(id);
    let win = draft_window(id);
    win.window().set_size(slint::PhysicalSize::new(1000, 700));
    typing_on_is_saved(&win, id, &jobs);
}

/// Shutdown and sign-out do not wait for a pause in the typing.
#[test]
fn drafts_are_saved_at_once_when_the_session_ends() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    assert!(session_ends(&jobs, stored), "nothing is open");
    let first = open_draft(draft(), None);
    let second = open_draft(draft(), None);
    handle_field_edited(first, "subject", "One");
    handle_field_edited(second, "subject", "Two");
    assert!(jobs.borrow().is_empty());
    assert!(session_ends(&jobs, stored));
    let subjects: Vec<_> = jobs
        .borrow()
        .iter()
        .map(|job| job.2["body"]["subject"].as_str().unwrap().to_owned())
        .collect();
    assert_eq!(subjects.len(), 2, "{subjects:?}");
    assert!(subjects.contains(&"One".into()) && subjects.contains(&"Two".into()));
    assert!(!asked(first) && !asked(second), "nobody is there to answer");
    assert!(!has_unsaved_drafts());
    // The shutdown was called off: the drafts are still open, and a second one is quiet.
    assert!(session_ends(&jobs, stored));
    assert_eq!(jobs.borrow().len(), 2);
}

/// Discard with the mouse, once the question can be read.
fn discard_with_a_click<W: Writing>(w: &W, id: u64) {
    ask(id);
    // The question is on the screen from here on, and its time to be read begins. In a
    // test nothing draws the window: it is made when someone looks for it.
    let names: Vec<_> = buttons(w).into_iter().map(|b| b.0).collect();
    assert_eq!(names, ["Save draft", "Keep editing", "Discard"]);
    w.click(middle_of(w, 2));
    assert!(asked(id), "nobody has read it yet");
    wait();
    w.click(middle_of(w, 2));
    assert!(with_session(id, |_| ()).is_none(), "Discard was the answer");
}

/// The last save, after the event loop, must not bring back what was given up.
#[test]
fn a_discarded_draft_is_not_saved_at_the_end() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let kept = open_draft(draft(), None);
    handle_field_edited(kept, "subject", "Kept");
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    discard_with_a_click(&ui, id);
    let id = open_draft(draft(), None);
    pop_out_session(id);
    let win = draft_window(id);
    win.window().set_size(slint::PhysicalSize::new(1000, 700));
    update_timers_and_animations();
    discard_with_a_click(&win, id);
    assert!(session_ends(&jobs, stored));
    let subjects: Vec<_> = jobs.borrow().iter().map(|j| j.2["body"]["subject"].clone()).collect();
    assert_eq!(subjects, ["Kept"]);
}

#[test]
fn what_was_written_during_a_save_is_saved_when_the_session_ends() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    handle_field_edited(id, "subject", "Early");
    handle_action(id, "save", "");
    handle_field_edited(id, "subject", "Late");
    assert_eq!(jobs.borrow().len(), 1);
    assert!(session_ends(&jobs, stored));
    let last = jobs.borrow().last().unwrap().2["body"]["subject"].clone();
    assert_eq!(last, "Late");
    assert!(!has_unsaved_drafts());
}

#[test]
fn an_unfinished_word_is_saved_when_the_session_ends() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    with_session(id, |s| {
        s.doc.move_doc_end(false);
        s.doc.ime_preedit(" مؤقت", None);
    });
    assert!(session_ends(&jobs, stored));
    assert_eq!(jobs.borrow().len(), 1);
    assert_eq!(jobs.borrow()[0].2["body"]["body"], "Hello مؤقت");
    assert!(!with_session(id, |s| s.doc.is_composing()).unwrap());
    assert_eq!(body(id), "Hello مؤقت");
}

#[test]
fn a_draft_that_cannot_be_saved_is_missing_when_the_session_ends() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    handle_field_edited(id, "subject", "Kept here");
    assert!(!session_ends(&jobs, |_| Err("disk full".into())));
    assert_eq!(jobs.borrow().len(), 1, "it is not tried again and again");
    assert_eq!(with_session(id, |s| s.left_behind()).unwrap(), Some("it could not be saved"));
    assert_eq!(with_session(id, |s| s.subject.clone()).unwrap(), "Kept here");
    assert!(has_unsaved_drafts());
}

/// The composition the input method has in the field with the keyboard, or its end.
fn compose_in_field<W: Writing>(w: &W, unfinished: &str, finished: &str) {
    use i_slint_core::input::{InternalKeyEvent, KeyEventType};
    let mut e = InternalKeyEvent::default();
    e.event_type = if finished.is_empty() { KeyEventType::UpdateComposition } else { KeyEventType::CommitComposition };
    e.preedit_text = unfinished.into();
    e.key_event.text = finished.into();
    w.window().dispatch_event(WindowEvent::internal(e));
    update_timers_and_animations();
}

/// The unfinished word in the field that has the keyboard.
fn unfinished<W: Writing>(w: &W) -> String {
    let field = i_slint_core::window::WindowInner::from_pub(w.window()).focus_item.borrow().upgrade();
    let input = field.and_then(|item| item.downcast::<i_slint_core::items::TextInput>());
    input.expect("a field has the keyboard").as_pin_ref().preedit_text().to_string()
}

/// With the first save the account cannot be changed any more. The fields and the text
/// stay where they are, as someone may be typing.
fn nothing_moves_with_the_first_save<W: Writing>(w: &W, id: u64, jobs: &CapturedJobList) {
    jobs.borrow_mut().clear();
    w.click_in("Message body");
    w.type_text("qz");
    let places = || ["To", "Subject", "Message body"].map(|label| w.named(label).absolute_position().y);
    let before = places();
    assert!(with_session(id, |s| s.can_switch_account && s.draft_id.is_none()).unwrap());
    left_alone(id);
    tick_autosave();
    update_timers_and_animations();
    assert_eq!(jobs.borrow().len(), 1);
    assert_eq!(places(), before, "while it is saved");
    on_job_done(id, "draft", true, stored(&json!({})));
    update_timers_and_animations();
    assert!(!with_session(id, |s| s.can_switch_account).unwrap());
    assert_eq!(places(), before, "after it");
}

#[test]
fn the_text_does_not_move_when_the_first_save_begins() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    nothing_moves_with_the_first_save(&ui, id, &jobs);
    remove_session(id);

    let id = open_draft(draft(), None);
    pop_out_session(id);
    let win = draft_window(id);
    win.window().set_size(slint::PhysicalSize::new(1000, 700));
    update_timers_and_animations();
    nothing_moves_with_the_first_save(&win, id, &jobs);
}

/// Each save writes the attached files again, so with large ones fewer are made while
/// someone types. The save after a pause comes as soon as ever.
#[test]
fn large_files_are_saved_less_often_while_typing_goes_on() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let unsaved_for = |id: u64, seconds: u64| {
        handle_field_edited(id, "subject", &format!("After {seconds} seconds"));
        with_session(id, |s| s.unsaved_since = Some(Instant::now() - Duration::from_secs(seconds)));
        tick_autosave();
    };
    for (size, large) in [(LARGE_FILES, false), (LARGE_FILES + 1, true)] {
        jobs.borrow_mut().clear();
        let id = open_draft(draft(), None);
        let file = Arc::new(Picked { id: "f1".into(), name: "a.txt".into(), bytes: vec![b'a'; size as usize] });
        with_session(id, |s| s.attaching += 1);
        finish_files_attach(id, vec![file], vec![]);
        assert_eq!(with_session(id, |s| s.bytes), Some(size));

        unsaved_for(id, 20);
        assert_eq!(jobs.borrow().len(), usize::from(!large), "{size} bytes");
        if large {
            unsaved_for(id, 50);
            assert!(jobs.borrow().is_empty());
            unsaved_for(id, 56);
            assert_eq!(jobs.borrow().len(), 1);
        }
        on_job_done(id, "draft", true, stored(&json!({})));

        handle_field_edited(id, "subject", "A pause");
        tick_autosave();
        assert_eq!(jobs.borrow().len(), 1);
        left_alone(id);
        tick_autosave();
        assert_eq!(jobs.borrow().len(), 2);
        on_job_done(id, "draft", true, stored(&json!({})));
    }
}

/// With an input method one word follows the other, and every look at the drafts can
/// fall into one of them.
#[test]
fn a_save_that_waited_for_a_word_follows_it_at_once() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    let word = |text: &str| with_session(id, |s| s.doc.ime_preedit(text, None));
    with_session(id, |s| s.doc.move_doc_end(false));
    handle_field_edited(id, "subject", "Words");

    // Nothing was due: the word is no reason to save.
    word(" one");
    tick_autosave();
    ime_committed(id, " one");
    assert!(jobs.borrow().is_empty());

    unsaved_for_long(id);
    word(" tw");
    tick_autosave();
    assert!(jobs.borrow().is_empty());
    assert!(with_session(id, |s| s.doc.is_composing()).unwrap());
    // The input method takes the unfinished word away just before it hands over the word.
    word("");
    ime_committed(id, " two");
    assert_eq!(jobs.borrow().len(), 1);
    assert!(jobs.borrow()[0].4, "an automatic save");
    assert_eq!(jobs.borrow()[0].2["body"]["body"], "Hello one two");
    word(" thr");
    on_job_done(id, "draft", true, stored(&json!({})));
    assert!(with_session(id, |s| s.doc.is_composing()).unwrap(), "the next word goes on");

    // It was one save, not one after every word.
    ime_committed(id, " three");
    assert_eq!(jobs.borrow().len(), 1);
    assert_eq!(body(id), "Hello one two three");

    // A word that was given up leaves the save to the next look.
    unsaved_for_long(id);
    word(" fo");
    tick_autosave();
    word("");
    assert_eq!(jobs.borrow().len(), 1);
    tick_autosave();
    assert_eq!(jobs.borrow().len(), 2);
    on_job_done(id, "draft", true, stored(&json!({})));
    ime_committed(id, " four");
    assert_eq!(jobs.borrow().len(), 2);
}

/// The subject and the addresses are fields of their own, with their own unfinished word.
fn a_word_in_a_field_is_left_alone<W: Writing>(w: &W, id: u64, jobs: &CapturedJobList) {
    for (label, at) in [("Subject", 0), ("To", 1)] {
        jobs.borrow_mut().clear();
        w.click_in(label);
        w.type_text("q");
        compose_in_field(w, "سار", "");
        assert_eq!(unfinished(w), "سار", "{label}");
        unsaved_for_long(id);
        tick_autosave();
        update_timers_and_animations();
        assert_eq!(jobs.borrow().len(), 1, "{label}");
        // To look for the field also brings the rows around it up to date.
        w.named(label);
        assert_eq!(unfinished(w), "سار", "{label}, while it is saved");
        on_job_done(id, "draft", true, stored(&json!({})));
        update_timers_and_animations();
        w.named(label);
        assert_eq!(unfinished(w), "سار", "{label}, after it");
        compose_in_field(w, "", "سارة");
        w.type_text("k");
        assert_eq!(unfinished(w), "", "{label}");
        let typed = with_session(id, |s| [s.subject.clone(), s.recipient_inputs[0].clone()][at].clone()).unwrap();
        assert_eq!(typed.matches("qسارةk").count(), 1, "{label}: {typed:?}");
        assert_eq!(typed.matches("سار").count(), 1, "{label}: {typed:?}");
    }
    assert_eq!(body(id), "Hello");
}

#[test]
fn a_save_leaves_the_unfinished_word_of_a_field_alone_in_both_windows() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    update_timers_and_animations();
    a_word_in_a_field_is_left_alone(&ui, id, &jobs);
    remove_session(id);

    let id = open_draft(draft(), None);
    pop_out_session(id);
    let win = draft_window(id);
    win.window().set_size(slint::PhysicalSize::new(1000, 700));
    a_word_in_a_field_is_left_alone(&win, id, &jobs);
}
