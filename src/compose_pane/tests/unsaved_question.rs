//! The question about unsaved changes: Save draft, Keep editing, Discard.

use super::empty_clicks::{body, desktop, draft, Writing};
use super::*;
use i_slint_backend_testing::{AccessibleRole, ElementHandle};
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

fn keep_with_the_mouse<W: Writing>(w: &W) {
    let (_, keep) = buttons(w).remove(1);
    let (p, s) = (keep.absolute_position(), keep.size());
    w.click(slint::LogicalPosition::new(
        p.x + s.width / 2.,
        p.y + s.height / 2.,
    ));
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

    // The button gives the keyboard back to the text.
    keep_with_the_mouse(w);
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
