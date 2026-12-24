//! Clicks on the empty places of a message being written (#180): they leave the
//! keyboard with the message, in the main window and in a window of its own.
//! Nothing is sent: the host of these tests only notes what it is asked to do.

use super::*;
use i_slint_backend_testing::{ElementHandle, ElementRoot};
use slint::platform::{update_timers_and_animations, PointerEventButton, WindowEvent};
use slint::LogicalPosition;

/// The window a message is written in, either of the two.
pub(super) trait Writing: ElementRoot + ComponentHandle + Sized {
    fn named(&self, label: &str) -> ElementHandle {
        // The widest: a field, not the word in front of it.
        ElementHandle::find_by_accessible_label(self, label)
            .max_by(|a, b| a.size().width.total_cmp(&b.size().width))
            .unwrap_or_else(|| panic!("no {label}"))
    }
    fn click(&self, position: LogicalPosition) {
        let button = PointerEventButton::Left;
        self.window().dispatch_event(WindowEvent::PointerMoved { position });
        self.window().dispatch_event(WindowEvent::PointerPressed { position, button });
        // The program goes on between the two, as it does with a real mouse.
        update_timers_and_animations();
        self.window().dispatch_event(WindowEvent::PointerReleased { position, button });
        update_timers_and_animations();
    }
    fn click_in(&self, label: &str) {
        let e = self.named(label);
        let (p, s) = (e.absolute_position(), e.size());
        self.click(LogicalPosition::new(p.x + s.width / 2., p.y + s.height / 2.));
    }
    fn type_text(&self, text: &str) {
        for c in text.chars() {
            let text = SharedString::from(c.to_string());
            self.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
            self.window().dispatch_event(WindowEvent::KeyReleased { text });
        }
        update_timers_and_animations();
    }
    fn with_control(&self, key: impl Into<SharedString>) {
        let (control, text) = (SharedString::from(Key::Control), key.into());
        self.window().dispatch_event(WindowEvent::KeyPressed { text: control.clone() });
        self.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
        self.window().dispatch_event(WindowEvent::KeyReleased { text });
        self.window().dispatch_event(WindowEvent::KeyReleased { text: control });
        update_timers_and_animations();
    }
    /// Beside the last button of the toolbar, and on the word "Subject" before its field.
    fn empty_places(&self) -> [LogicalPosition; 2] {
        let (last, subject) = (self.named("Discard draft"), self.named("Subject"));
        let (p, s) = (last.absolute_position(), last.size());
        let toolbar = LogicalPosition::new(p.x + s.width + 30., p.y + s.height / 2.);
        let (p, s) = (subject.absolute_position(), subject.size());
        [toolbar, LogicalPosition::new(p.x - 30., p.y + s.height / 2.)]
    }
}
impl Writing for Desktop {}
impl Writing for ComposeWindow {}

pub(super) fn draft() -> DraftInit {
    DraftInit {
        to: "bob@example.test".into(),
        subject: "Lunch".into(),
        body: "Hello".into(),
        ..sample_init("a1", "imap")
    }
}
pub(super) fn body(id: u64) -> String {
    with_session(id, |s| s.doc.to_plain_text()).unwrap()
}
pub(super) fn desktop() -> Desktop {
    let ui = Desktop::new().unwrap();
    ui.set_profile_loaded(true);
    ui.window().set_size(slint::PhysicalSize::new(1600, 900));
    ui
}

/// The first click used to stop the typing, the second also Ctrl+S and Ctrl+Enter.
fn typing_saving_and_sending_go_on<W: Writing>(w: &W, id: u64, place: usize, clicks: usize, jobs: &CapturedJobList) {
    let at = format!("place {place}, {clicks} clicks");
    jobs.borrow_mut().clear();
    w.click_in("Message body");
    w.type_text("qz");
    assert!(body(id).contains("qz"), "{at}: {:?}", body(id));
    let empty = w.empty_places()[place];
    for _ in 0..clicks {
        w.click(empty);
    }
    w.type_text("xj");
    assert!(body(id).contains("qzxj"), "{at}: typing stopped: {:?}", body(id));
    w.with_control("s");
    assert_eq!(jobs.borrow().len(), 1, "{at}: Ctrl+S");
    assert_eq!(jobs.borrow()[0].2["op"], "draft", "{at}");
    on_job_done(id, "draft", false, Ok(json!({"id": "draft-1", "revision": 1})));
    for _ in 0..clicks {
        w.click(empty);
    }
    w.with_control(Key::Return);
    assert_eq!(jobs.borrow().len(), 2, "{at}: Ctrl+Enter");
    assert_eq!(jobs.borrow()[1].2["op"], "send", "{at}");
    on_job_done(id, "send", false, Ok(json!({"ok": true})));
}

#[test]
fn clicks_on_an_empty_place_leave_the_keys_to_the_message_in_the_main_window() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    for place in 0..2 {
        for clicks in 0..4 {
            let id = open_draft(draft(), None);
            typing_saving_and_sending_go_on(&ui, id, place, clicks, &jobs);
        }
    }
}

#[test]
fn clicks_on_an_empty_place_leave_the_keys_to_the_message_in_its_own_window() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, jobs, _) = install_controlled_host(&ui);
    for place in 0..2 {
        for clicks in 0..4 {
            let id = open_draft(draft(), None);
            pop_out_session(id);
            let win = draft_window(id);
            win.window().set_size(slint::PhysicalSize::new(1000, 700));
            typing_saving_and_sending_go_on(&win, id, place, clicks, &jobs);
        }
    }
}

/// A field being typed in keeps the keyboard; from anywhere else it goes to the text.
#[test]
fn a_click_on_an_empty_place_leaves_the_subject_and_takes_the_keys_from_the_mail_list() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    let empty = ui.empty_places()[0];
    ui.click_in("Subject");
    for _ in 0..3 {
        ui.click(empty);
        ui.type_text("x");
    }
    let subject = with_session(id, |s| s.subject.clone()).unwrap();
    assert_eq!(subject.matches('x').count(), 3, "{subject:?}");
    assert_eq!(body(id), "Hello");

    // The search field of the main window has the keyboard, then the message.
    ui.click_in("Search current view");
    ui.type_text("w");
    assert_eq!(ui.get_search(), "w");
    ui.click(empty);
    ui.type_text("k");
    assert_eq!(ui.get_search(), "w");
    assert!(body(id).contains('k'), "{:?}", body(id));
}

/// The window is left while a field is typed in; the click that brings it back
/// falls on an empty place.
#[test]
fn coming_back_to_the_window_with_a_click_leaves_the_keys_to_the_field() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    let id = open_draft(draft(), None);
    pop_out_session(id);
    let win = draft_window(id);
    win.window().set_size(slint::PhysicalSize::new(1000, 700));
    win.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    win.click_in("Subject");
    for place in win.empty_places() {
        win.window().dispatch_event(WindowEvent::WindowActiveChanged(false));
        update_timers_and_animations();
        // The click comes right after, before anything else is done.
        win.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
        win.click(place);
        win.type_text("x");
    }
    let subject = with_session(id, |s| s.subject.clone()).unwrap();
    assert_eq!(subject.matches('x').count(), 2, "{subject:?}");
    assert_eq!(body(id), "Hello");
}

#[test]
fn a_click_on_an_empty_place_leaves_the_other_fields_the_keyboard() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = desktop();
    let (_guard, _jobs, _) = install_controlled_host(&ui);
    type Typed = fn(&DraftSession) -> String;
    let fields: [(&str, &str, Typed); 3] = [
        ("To", "", |s| s.recipient_inputs[0].clone()),
        ("Link address", "toggle-link", |s| s.link_url.clone()),
        ("Custom date and time (YYYY-MM-DD HH:MM)", "toggle-schedule", |s| s.schedule_custom.clone()),
    ];
    for (label, opened_by, typed) in fields {
        let id = open_draft(draft(), None);
        if !opened_by.is_empty() {
            handle_action(id, opened_by, "");
            update_timers_and_animations();
        }
        ui.click_in(label);
        for place in ui.empty_places() {
            for _ in 0..2 {
                ui.click(place);
                ui.type_text("q");
            }
        }
        let typed = with_session(id, |s| typed(s)).unwrap();
        assert_eq!(typed.matches('q').count(), 4, "{label}: {typed:?}");
        assert_eq!(body(id), "Hello", "{label}");
    }
}
