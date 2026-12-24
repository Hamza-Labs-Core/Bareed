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
