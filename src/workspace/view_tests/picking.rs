//! Check boxes in the message list, and dragging every picked message to a
//! folder or copying them there.
use super::*;
use i_slint_backend_testing::ElementHandle;
use slint::platform::{PointerEventButton, WindowEvent};
use slint::ComponentHandle;

fn english() -> crate::i18n::test_support::ScopedLang {
    crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En)
}
fn list() -> View {
    let v = View::new(
        false,
        &[
            ("a", message("First", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "")),
            ("b", message("Second", "Bob", "2026-12-08T09:00:00Z", "<b@x>", "")),
            ("c", message("Third", "Cy", "2026-12-07T09:00:00Z", "<c@x>", "")),
        ],
    );
    assert_eq!(v.rows(), ["a", "b", "c"]);
    v
}
/// The rows picked, the one shown among them.
fn ticked(v: &View) -> Vec<String> {
    (0..v.w.entries.len()).filter(|i| v.w.is_row_selected(*i)).map(|i| v.w.entries[i].id.clone()).collect()
}
fn folder(v: &View, id: &str) -> String {
    format!("folder:{}", v.w.sidebar().iter().position(|f| f.0 == id).unwrap_or_else(|| panic!("no {id}")))
}
fn run_job(v: &View, job: Value) -> Value {
    crate::jobs::execute(&v.store, "a", job).unwrap()
}
fn folder_of(v: &View, id: &str) -> String {
    val(&v.store.record("a", "Mail", id).unwrap(), "/folder")
}

#[test]
fn boxes_pick_and_unpick_any_row_the_one_shown_too() {
    let _l = english();
    let mut v = list();
    v.w.pick(0, &v.ui).unwrap();
    assert!(!v.ui.get_list_checks(), "one message open is not a selection");
    v.w.tick_row(2, false, &v.ui).unwrap();
    assert_eq!(ticked(&v), ["a", "c"]);
    assert!(v.ui.get_list_checks());
    assert_eq!(v.ui.get_selection_summary(), "2 items selected.");
    // The box of the message shown takes it out; the next picked one is shown.
    v.w.tick_row(0, false, &v.ui).unwrap();
    assert_eq!(ticked(&v), ["c"]);
    assert_eq!(v.ui.get_picked(), 2);
    assert!(v.ui.get_list_checks(), "the boxes stay while one is ticked");
    assert_eq!(v.ui.get_selection_summary(), "1 item selected.");
    // Shift takes every row between.
    v.w.tick_row(0, true, &v.ui).unwrap();
    assert_eq!(ticked(&v), ["a", "b", "c"]);
    assert!(v.ui.get_all_checked());
    // A plain click ends it.
    v.w.pick(1, &v.ui).unwrap();
    assert_eq!(ticked(&v), ["b"]);
    assert!(!v.ui.get_list_checks());
    assert_eq!(v.ui.get_selection_summary(), "");
    // The box of the only message picked turns the boxes on, and off again.
    v.w.tick_row(1, false, &v.ui).unwrap();
    assert!(v.ui.get_list_checks());
    v.w.tick_row(1, false, &v.ui).unwrap();
    assert!(!v.ui.get_list_checks());
}

#[test]
fn ctrl_click_takes_the_shown_message_out_and_escape_ends_the_selection() {
    let _l = english();
    let mut v = list();
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    v.w.pick_with(0, true, false, &v.ui).unwrap();
    assert_eq!(ticked(&v), ["b", "c"]);
    let job = v.command("Trash").unwrap().unwrap();
    assert_eq!(job["body"]["messages"], json!(["b", "c"]), "the message taken out stays");
    let escape = char::from(slint::platform::Key::Escape).to_string();
    let press = crate::shortcuts::Press { text: &escape, ..Default::default() };
    let context = crate::shortcuts::Context { mode: "Mail", selecting: true, searching: true, ..Default::default() };
    assert_eq!(crate::shortcuts::command(press, &context), Some("Clear selection"));
    v.w.shortcut("Clear selection", &v.ui).unwrap();
    assert_eq!(ticked(&v), ["b"]);
    assert!(!v.ui.get_list_checks());
}

#[test]
fn leaving_the_folder_or_losing_the_picked_mail_puts_the_boxes_away() {
    let _l = english();
    let mut v = list();
    v.w.pick(0, &v.ui).unwrap();
    v.w.tick_row(1, false, &v.ui).unwrap();
    let job = v.command("Trash").unwrap().unwrap();
    run_job(&v, job);
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(v.rows(), ["c"]);
    assert!(!v.ui.get_list_checks(), "the message shown next was not picked by anyone");
    assert_eq!(v.ui.get_selection_summary(), "");
}

#[test]
fn dragging_a_picked_row_moves_the_whole_selection_and_undo_brings_it_back() {
    let _l = english();
    let mut v = list();
    let trash = folder(&v, "Trash");
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    v.w.begin_row_drag(2, &v.ui);
    assert_eq!(v.ui.get_drop_text(), "Move 2 messages");
    v.w.drag_over(&trash, false, &v.ui);
    assert!(v.ui.get_drop_ok());
    assert!(v.ui.get_drop_text().starts_with("Move 2 messages to "), "{}", v.ui.get_drop_text());
    // Where they are already: said, and nothing happens.
    let inbox = folder(&v, "Inbox");
    v.w.drag_over(&inbox, false, &v.ui);
    assert!(!v.ui.get_drop_ok());
    assert_eq!(v.ui.get_drop_text(), "Already in this folder");
    let job = v.w.drop_rows(2, &trash, false, &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "selection");
    assert_eq!(job["body"]["messages"], json!(["a", "c"]));
    assert_eq!(run_job(&v, job)["undoable"], true);
    assert_eq!(["a", "b", "c"].map(|id| folder_of(&v, id)), ["Trash", "Inbox", "Trash"]);
    run_job(&v, json!({"op":"undo-mail"}));
    assert_eq!(["a", "b", "c"].map(|id| folder_of(&v, id)), ["Inbox", "Inbox", "Inbox"]);
    // A row outside the selection goes alone, and leaves the selection.
    v.w.begin_row_drag(1, &v.ui);
    let job = v.w.drop_rows(1, &trash, false, &v.ui).unwrap().unwrap();
    assert_eq!((&job["op"], &job["id"]), (&json!("mail"), &json!("b")));
    assert_eq!(ticked(&v), ["a", "c"]);
}

#[test]
fn a_selection_is_copied_from_the_menu_and_by_dragging_with_ctrl() {
    let _l = english();
    let mut v = list();
    v.w.accounts[0].provider = "imap".into();
    let trash = folder(&v, "Trash");
    v.w.pick(0, &v.ui).unwrap();
    v.run(Lane::Detail);
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    let copy = json!({"op":"copy-message","body":{"messages":["a","b"],"value":"Trash"}});
    v.w.begin_row_drag(0, &v.ui);
    v.w.drag_over(&trash, true, &v.ui);
    assert!(v.ui.get_drop_text().starts_with("Copy 2 messages to "), "{}", v.ui.get_drop_text());
    assert_eq!(v.w.drop_rows(0, &trash, true, &v.ui).unwrap().unwrap(), copy);
    assert!(v.w.row_context(1).contains(&"Copy to"));
    v.command("Copy to").unwrap();
    let mut fields = v.w.fields.clone();
    fields[0].value = "Trash".into();
    fields[0].value_key = "Trash".into();
    v.ui.set_fields(model(fields));
    // What was picked when the dialog opened, not what is picked now.
    v.w.pick(2, &v.ui).unwrap();
    assert_eq!(v.w.submit("Apply", &v.ui).unwrap().unwrap(), copy);
    // A mailbox that can't copy says so beside the pointer.
    v.w.accounts[0].provider = "proton-native".into();
    v.w.begin_row_drag(0, &v.ui);
    v.w.drag_over(&trash, true, &v.ui);
    assert!(!v.ui.get_drop_ok());
    assert_eq!(v.ui.get_drop_text(), "Copying needs a Microsoft or IMAP account.");
}

#[test]
fn undoing_a_copy_moves_the_copies_to_trash_and_never_an_original() {
    let v = list();
    v.store.bind_remote_for_test("a", "copy-of-a", "b").unwrap();
    v.store.bind_remote_for_test("a", "itself", "a").unwrap();
    let copy = |remote: &str, to: &str| v.store.record_copy_undo("a", to, &[remote.to_owned()], &["a".to_owned()]).unwrap();
    assert!(!copy("not-here-yet", "Inbox"));
    assert!(!copy("itself", "Inbox"), "a copy that is the original itself");
    assert!(!copy("copy-of-a", "Archive"), "a copy that is elsewhere by now");
    assert!(crate::jobs::execute(&v.store, "a", json!({"op":"undo-mail"})).is_err(), "nothing was recorded");
    assert!(copy("copy-of-a", "Inbox"));
    run_job(&v, json!({"op":"undo-mail"}));
    assert_eq!((folder_of(&v, "a"), folder_of(&v, "b")), ("Inbox".into(), "Trash".into()));
}

/// The box is on a corner of the sender's picture, on the side the text
/// starts, and takes the click there; the rest of the row still opens it.
#[test]
fn the_box_takes_the_pointer_in_both_directions() {
    let _l = english();
    for rtl in [false, true] {
        let v = list();
        let log = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
        let to = log.clone();
        v.ui.on_tick_row(move |i, shift| to.borrow_mut().push(format!("tick {i} {shift}")));
        let to = log.clone();
        v.ui.on_select_row(move |i| to.borrow_mut().push(format!("open {i}")));
        v.ui.show().unwrap();
        v.ui.window().set_size(slint::PhysicalSize::new(1400, 900));
        dressed(&v, false, rtl);
        let row = ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow").nth(1).unwrap();
        let tick = ElementHandle::find_by_element_id(&v.ui, "Desktop::tick").nth(1).unwrap();
        let (r, t) = (row.absolute_position(), tick.absolute_position());
        let from_edge = if rtl { r.x + row.size().width - t.x - tick.size().width } else { t.x - r.x };
        assert!((0. ..20.).contains(&from_edge), "rtl {rtl}: the box is {from_edge} from the start");
        assert_eq!(tick.accessible_checked(), Some(false));
        let click = |x: f32, y: f32| {
            let (position, button) = (slint::LogicalPosition::new(x, y), PointerEventButton::Left);
            for event in [
                WindowEvent::PointerMoved { position },
                WindowEvent::PointerPressed { position, button },
                WindowEvent::PointerReleased { position, button },
            ] {
                v.ui.window().dispatch_event(event);
            }
            slint::platform::update_timers_and_animations();
        };
        click(t.x + 9., t.y + 9.);
        click(r.x + row.size().width / 2., r.y + 12.);
        assert_eq!(*log.borrow(), ["tick 1 false", "open 1"], "rtl {rtl}");
        v.ui.hide().unwrap();
    }
}
