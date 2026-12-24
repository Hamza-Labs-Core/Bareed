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
    assert_eq!(v.ui.get_selection_summary(), "2 messages selected.");
    // The box of the message shown takes it out; the next picked one is shown.
    v.w.tick_row(0, false, &v.ui).unwrap();
    assert_eq!(ticked(&v), ["c"]);
    assert_eq!(v.ui.get_picked(), 2);
    assert!(v.ui.get_list_checks(), "the boxes stay while one is ticked");
    assert_eq!(v.ui.get_selection_summary(), "1 message selected.");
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
    let copy = json!({"op":"copy-message","body":{"folder":"Inbox","messages":["a","b"],"value":"Trash"}});
    v.w.begin_row_drag(0, &v.ui);
    v.w.drag_over(&trash, true, &v.ui);
    assert!(v.ui.get_drop_text().starts_with("Copy 2 messages to "), "{}", v.ui.get_drop_text());
    assert_eq!(v.w.drop_rows(0, &trash, true, &v.ui).unwrap().unwrap(), copy);
    assert!(v.w.row_context(1).contains(&"Copy to"));
    v.command("Copy to").unwrap();
    v.w.fields[0].value = "Trash".into();
    v.w.fields[0].value_key = "Trash".into();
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

/// More messages than one page holds, the newest (m64) first.
fn long_list() -> View {
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    let owned: Vec<(String, Value)> = (0..65usize)
        .map(|i| {
            let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
            (format!("m{i:02}"), message(&format!("Item {i:02}"), "Ann", &at, &format!("<m{i}@x>"), ""))
        })
        .collect();
    let refs: Vec<(&str, Value)> = owned.iter().map(|(id, m)| (id.as_str(), m.clone())).collect();
    let mut v = View::new(false, &refs);
    v.w.accounts[0].provider = "imap".into();
    v.w.accounts[0].quick_steps = vec![json!({"id":"file","name":"File","first":"Mark read","destination":"Archive"})];
    assert!(v.ui.get_has_next());
    v
}
fn again(v: &mut View) {
    v.w.refresh(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    v.run(Lane::Detail);
}

#[test]
fn mail_deleted_together_leaves_the_selection_and_is_never_moved_again() {
    let _l = english();
    for more in [false, true] {
        let mut v = long_list();
        v.w.pick(0, &v.ui).unwrap();
        v.w.pick_with(1, true, false, &v.ui).unwrap();
        let job = v.command("Trash").unwrap().unwrap();
        run_job(&v, job);
        again(&mut v);
        assert_eq!(v.rows()[0], "m62");
        assert_eq!(v.ui.get_selection_summary(), "", "nothing is picked but the row shown");
        v.w.tick_row(0, false, &v.ui).unwrap();
        if more {
            v.w.tick_row(1, false, &v.ui).unwrap();
        }
        assert_eq!(v.ui.get_selection_summary(), if more { "2 messages selected." } else { "1 message selected." });
        v.command("Copy to").unwrap();
        assert!(!["m64", "m63"].iter().any(|id| v.w.draft_base.to_string().contains(id)), "{}", v.w.draft_base);
        v.w.submit("Cancel", &v.ui).unwrap();
        let job = v.command("Quick step file").unwrap().unwrap();
        run_job(&v, job);
        assert_eq!(["m64", "m63", "m62"].map(|id| folder_of(&v, id)), ["Trash", "Trash", "Archive"]);
        assert_eq!(folder_of(&v, "m61"), if more { "Archive" } else { "Inbox" });
    }
}

/// The list is not read again yet, or never was: a job on several messages
/// says where they were, and leaves alone what is elsewhere by now.
#[test]
fn a_command_on_several_leaves_alone_what_moved_since_they_were_picked() {
    let _l = english();
    for action in ["Quick step file", "Archive", "Mark read", "Flag today", "Junk", "Pin"] {
        let mut v = long_list();
        let folders = json!([{"id":"Inbox","name":"Inbox","role":"inbox"},{"id":"Trash","name":"Trash","role":"trash"},
            {"id":"Archive","name":"Archive","role":"archive"},{"id":"Spam","name":"Spam","role":"junk"}]);
        v.store.change_folders("a", Some(&folders), None).unwrap();
        let steps = std::mem::take(&mut v.w.accounts[0].quick_steps);
        v.w.accounts = v.store.accounts().unwrap();
        v.w.accounts[0].quick_steps = steps;
        v.w.pick(0, &v.ui).unwrap();
        v.w.pick_with(1, true, false, &v.ui).unwrap();
        let job = v.command(action).unwrap_or_else(|e| panic!("{action}: {e}")).unwrap();
        v.store.mail_action("a", "m64", json!({"type":"move","value":"Trash"})).unwrap();
        let before = v.store.record("a", "Mail", "m64").unwrap();
        assert_eq!(run_job(&v, job)["messages"], 1, "{action}");
        assert_eq!(v.store.record("a", "Mail", "m64").unwrap(), before, "{action} changed the message in Trash");
    }
}

#[test]
fn a_picked_message_moved_elsewhere_leaves_the_selection_and_the_rest_stay() {
    let _l = english();
    let mut v = long_list();
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    assert_eq!(v.ui.get_selection_summary(), "3 messages selected.");
    // Moved on another computer, say.
    v.store.mail_action("a", "m63", json!({"type":"move","value":"Trash"})).unwrap();
    again(&mut v);
    assert_eq!(v.ui.get_selection_summary(), "2 messages selected.");
    assert_eq!(ticked(&v), ["m64", "m62"]);
    // The one shown goes: the other stays picked and is shown.
    v.store.mail_action("a", "m64", json!({"type":"move","value":"Trash"})).unwrap();
    again(&mut v);
    assert_eq!(ticked(&v), ["m62"]);
    assert_eq!(v.w.selected_messages(), (1, 0));
}

/// Starred lists what is flagged, a search of all folders whatever matches:
/// a picked message leaves the selection when it is unflagged, or moved.
#[test]
fn picked_mail_leaves_the_selection_in_starred_and_in_a_search_of_all_folders() {
    let _l = english();
    for starred in [true, false] {
        let mut v = long_list();
        if starred {
            for i in 0..65 {
                v.store.mail_action("a", &format!("m{i:02}"), json!({"type":"flag"})).unwrap();
            }
            v.w.set_test_folder("@star");
        } else {
            v.ui.set_search_scope("All folders".into());
            v.ui.set_search("Item".into());
            v.w.search(&v.ui).unwrap();
        }
        again(&mut v);
        assert_eq!(v.rows()[..3], ["m64", "m63", "m62"], "starred {starred}");
        v.w.pick(0, &v.ui).unwrap();
        v.w.pick_with(1, true, false, &v.ui).unwrap();
        v.w.pick_with(2, true, false, &v.ui).unwrap();
        // Read again with nothing changed, they all stay.
        again(&mut v);
        assert_eq!(v.w.selected_messages().0, 3, "starred {starred}");
        let change = if starred { json!({"type":"unflag"}) } else { json!({"type":"move","value":"Trash"}) };
        v.store.mail_action("a", "m63", change).unwrap();
        again(&mut v);
        assert_eq!(v.w.selected_messages().0, 2, "starred {starred}");
        assert_eq!(ticked(&v), ["m64", "m62"], "starred {starred}");
    }
}

/// The message shown is unticked while the other one picked is on another
/// page: nothing may act on the one taken out.
#[test]
fn a_message_taken_out_is_never_acted_on_when_the_rest_are_on_another_page() {
    let _l = english();
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    let owned: Vec<(String, Value)> = (0..65usize)
        .map(|i| {
            let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
            let mut m = message(&format!("Item {i:02}"), "Ann", &at, &format!("<m{i}@x>"), "");
            m["size"] = json!(match i { 64 => 10u64, 63 => 90_000, _ => 1_000 + (i as u64) * 100 });
            (format!("m{i:02}"), m)
        })
        .collect();
    let refs: Vec<(&str, Value)> = owned.iter().map(|(id, m)| (id.as_str(), m.clone())).collect();
    // Whether the message shown had arrived when it was unticked.
    for arrived in [true, false] {
        let mut v = View::new(false, &refs);
        v.w.accounts[0].provider = "imap".into();
        let step = json!({"id":"file","name":"File","first":"Mark read","destination":"Trash"});
        v.w.accounts[0].quick_steps = vec![step];
        v.w.pick(1, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        v.w.pick_with(0, true, false, &v.ui).unwrap();
        v.command("Mail sort:size").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.rows()[0], "m63");
        assert!(!v.rows().contains(&"m64".to_owned()));
        if arrived {
            v.run(Lane::Detail);
        }
        v.w.tick_row(0, false, &v.ui).unwrap();
        if !arrived {
            v.run(Lane::Detail);
        }
        assert_eq!(v.ui.get_selection_summary(), "1 selected, 1 not on this page");
        assert_eq!((v.w.selected_id(), v.ui.get_subject().as_str()), (String::new(), ""), "arrived {arrived}");
        v.command("Copy to").unwrap();
        assert_eq!(v.w.draft_base["messages"], json!(["m64"]));
        v.w.submit("Cancel", &v.ui).unwrap();
        let job = v.command("Quick step file").unwrap().unwrap();
        assert_eq!((&job["op"], &job["body"]["messages"]), (&json!("run-step"), &json!(["m64"])));
        assert!(job["id"].is_null());
        v.w.draft_base = Value::Null;
        for action in ["Reply", "Print", "Ignore conversation", "Delete permanently", "Report phishing", "Sweep"] {
            if let Ok(Some(job)) = v.command(action) {
                assert!(!job.to_string().contains("m63"), "{action} acted on the message taken out: {job}");
            }
            assert!(!v.w.draft_base.to_string().contains("m63"), "{action} is about the message taken out");
            if !v.ui.get_form().is_empty() {
                let _ = v.w.submit("Cancel", &v.ui);
            }
        }
    }
}

#[test]
fn a_quick_step_takes_every_picked_message_and_undo_brings_them_all_back() {
    let _l = english();
    let mut v = list();
    v.w.accounts[0].quick_steps = vec![
        json!({"id":"file","name":"File","first":"Mark read","destination":"Trash"}),
        json!({"id":"answer","name":"Answer","first":"Reply","destination":"Trash"}),
    ];
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    assert!(v.command("Quick step answer").is_err(), "a reply needs one message");
    let job = v.command("Quick step file").unwrap().unwrap();
    assert_eq!(run_job(&v, job)["undoable"], true);
    assert_eq!(["a", "b", "c"].map(|id| folder_of(&v, id)), ["Trash", "Inbox", "Trash"]);
    run_job(&v, json!({"op":"undo-mail"}));
    assert_eq!(["a", "b", "c"].map(|id| folder_of(&v, id)), ["Inbox", "Inbox", "Inbox"]);
}

#[test]
fn undo_after_a_copy_that_cannot_be_undone_says_so_before_it_goes_further_back() {
    let _l = english();
    let v = list();
    run_job(&v, json!({"op":"mail","id":"a","body":{"type":"move","value":"Trash"}}));
    v.store.record_final_copy("a");
    let undo = || crate::jobs::execute(&v.store, "a", json!({"op":"undo-mail"}));
    assert!(undo().unwrap_err().to_string().contains("can't be undone. Undo again"));
    assert_eq!(folder_of(&v, "a"), "Trash", "the move before it stays");
    undo().unwrap();
    assert_eq!(folder_of(&v, "a"), "Inbox");
    v.store.record_final_copy("a");
    assert_eq!(undo().unwrap_err().to_string(), "The last copy can't be undone.");
}

/// The bar and the label beside the pointer count the same: messages.
#[test]
fn a_picked_conversation_counts_with_all_its_messages() {
    let _l = english();
    let mut v = View::new(
        true,
        &[
            ("a", message("Trip", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "")),
            ("b", message("Re: Trip", "Bob", "2026-12-08T09:00:00Z", "<b@x>", "<a@x>")),
            ("c", message("Third", "Cy", "2026-12-07T09:00:00Z", "<c@x>", "")),
        ],
    );
    // The conversation, on top, is shown.
    let other = v.w.entries.iter().position(|e| e.id == "c").unwrap();
    v.w.tick_row(other, false, &v.ui).unwrap();
    assert_eq!(v.ui.get_selection_summary(), "3 messages selected.");
    assert_eq!(v.ui.get_status(), "3 messages selected.");
    v.w.begin_row_drag(0, &v.ui);
    assert_eq!(v.ui.get_drop_text(), "Move 3 messages");
}
