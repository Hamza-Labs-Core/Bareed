//! Several list rows picked with Ctrl or Shift, as in Outlook: the
//! toolbar's commands act on every message of them, and Undo puts them all
//! back at once.
use super::*;

fn three() -> View {
    View::new(
        false,
        &[
            (
                "a",
                message("First", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""),
            ),
            (
                "b",
                message("Second", "Bob", "2026-12-08T09:00:00Z", "<b@x>", ""),
            ),
            (
                "c",
                message("Third", "Cy", "2026-12-07T09:00:00Z", "<c@x>", ""),
            ),
        ],
    )
}
fn picked(v: &View) -> Vec<bool> {
    v.ui.get_row_multi().iter().collect()
}
fn run_job(v: &View, job: Value) -> Value {
    crate::jobs::execute(&v.store, "a", job).unwrap()
}

#[test]
fn ctrl_and_shift_pick_rows_and_the_toolbar_acts_on_all_of_them() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = three();
    assert_eq!(v.rows(), ["a", "b", "c"]);
    v.w.pick(0, &v.ui).unwrap();
    // Ctrl adds a row, and takes it out again.
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    assert_eq!(picked(&v), [false, false, true]);
    assert_eq!(v.ui.get_status(), "2 items selected.");
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    assert_eq!(picked(&v), [false, false, true]);
    // Mark read: both messages, as one job.
    let job = v.command("Mark read").unwrap().unwrap();
    assert_eq!(job["op"], "selection");
    assert_eq!(job["body"]["messages"], json!(["a", "c"]));
    let done = run_job(&v, job);
    assert_eq!(done["messages"], 2);
    assert_eq!(done["note"], "Changed 2 messages.");
    for (id, read) in [("a", true), ("b", false), ("c", true)] {
        assert_eq!(
            v.store.record("a", "Mail", id).unwrap()["isRead"],
            read,
            "{id}"
        );
    }
    // Shift picks every row from the shown one; Delete moves them all, and
    // Undo brings them all back.
    v.w.pick_with(2, false, true, &v.ui).unwrap();
    assert_eq!(picked(&v), [false, true, true]);
    let job = v.command("Trash").unwrap().unwrap();
    assert_eq!(job["body"]["messages"], json!(["a", "b", "c"]));
    assert_eq!(run_job(&v, job)["movedTo"], "Trash");
    for id in ["a", "b", "c"] {
        assert_eq!(
            v.store.record("a", "Mail", id).unwrap()["folder"],
            "Trash",
            "{id}"
        );
    }
    run_job(&v, json!({"op":"undo-mail"}));
    for id in ["a", "b", "c"] {
        assert_eq!(
            v.store.record("a", "Mail", id).unwrap()["folder"],
            "Inbox",
            "{id}"
        );
    }
    // A plain click picks one row again.
    v.w.pick(1, &v.ui).unwrap();
    assert!(picked(&v).iter().all(|p| !p));
    let job = v.command("Mark unread").unwrap().unwrap();
    assert_eq!(job["op"], "mail");
}

#[test]
fn a_category_goes_on_every_picked_message() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = three();
    v.w.pick(0, &v.ui).unwrap();
    v.run(Lane::Detail);
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    let job = v.w.toggle_category("Blue", true, &v.ui).unwrap().unwrap();
    assert_eq!(
        job,
        json!({"op":"selection","body":{"folder":"Inbox","messages":["a","b"],"action":{"type":"categorize","value":"Blue"}}})
    );
    run_job(&v, job);
    for id in ["a", "b"] {
        assert_eq!(
            crate::categories::names_of(&v.store.record("a", "Mail", id).unwrap()),
            ["Blue"],
            "{id}"
        );
    }
    // Only commands Undo can put back take several rows.
    assert!(crate::jobs::execute(&v.store, "a", json!({"op":"selection","body":{"folder":"Inbox","messages":["a"],"action":{"type":"purge"}}}))
        .is_err());
}

#[test]
fn right_click_unselected_clears_extras_while_right_click_selected_preserves_multi_selection() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = three();
    // Select A (0), Ctrl-click C (2) -> selection is {A, C}.
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    assert_eq!(picked(&v), [false, false, true]);

    // 1. Right-click unselected B (1) and choose Trash -> targets ONLY B!
    let job = v.w.row_command(1, "Trash", &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "mail", "unselected right-click must not include stale extras: {job}");
    assert_eq!(job["id"], "b");
    assert!(picked(&v).iter().all(|p| !p), "extra_rows must be cleared");

    // 2. Select A (0), Ctrl-click C (2), right-click ALREADY selected C (2) -> Trash targets BOTH A and C!
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    let job = v.w.row_command(2, "Trash", &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "selection", "right-click on selected row must preserve multi-selection: {job}");
    assert_eq!(job["body"]["messages"], json!(["a", "c"]));

    // 3. Plain keyboard navigation clears multi-selection extras.
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    assert_eq!(picked(&v), [false, false, true]);
    v.w.shortcut("Next item", &v.ui).unwrap();
    assert!(picked(&v).iter().all(|p| !p), "plain keyboard move must clear extras");
    let job = v.command("Trash").unwrap().unwrap();
    assert_eq!(job["op"], "mail");
    assert_eq!(job["id"], "b");

    // 4. Model refresh reconciles vanished extra rows, and clears extras when anchor vanishes.
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    assert_eq!(picked(&v), [false, false, true]);
    // Move C out of Inbox and refresh list: C disappears from extra_rows while A remains anchor.
    v.store.mail_action("a", "c", json!({"type":"move","value":"Trash"})).unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(v.rows(), ["a", "b"]);
    assert!(picked(&v).iter().all(|p| !p), "vanished extra row must be pruned on refresh");
    let job = v.command("Trash").unwrap().unwrap();
    assert_eq!(job["op"], "mail");
    assert_eq!(job["id"], "a");
}

#[test]
fn multi_selection_snooze_and_unsnooze_work_without_conversation_id() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = three();
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    let job = v.command("Tomorrow 08:00").unwrap().unwrap();
    assert_eq!(job["op"], "snooze");
    assert_eq!(job["body"]["messages"], json!(["a", "c"]));
    assert_eq!(job["body"]["selection"], true);
    let res = run_job(&v, job);
    assert_eq!(res["messages"], 2);
    assert!(v.store.record("a", "Mail", "a").unwrap()["wakeAt"].is_number());
    assert!(v.store.record("a", "Mail", "c").unwrap()["wakeAt"].is_number());
    assert!(v.store.record("a", "Mail", "b").unwrap()["wakeAt"].is_null());

    // Unsnooze multiple selected rows from @snoozed view wakes all of them.
    v.w.set_test_folder("@snoozed");
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(v.rows().len(), 2);
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    let wake = v.command("Unsnooze").unwrap().unwrap();
    assert_eq!(wake["op"], "wake");
    let woke = run_job(&v, wake);
    assert_eq!(woke["messages"], 2);
    assert_eq!(v.store.record("a", "Mail", "a").unwrap()["folder"], "Inbox");
    assert_eq!(v.store.record("a", "Mail", "c").unwrap()["folder"], "Inbox");
}

#[test]
fn keyboard_multi_selection_and_accessibility_state_work_in_mail() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = three();
    v.w.pick(0, &v.ui).unwrap();
    // Shortcut table maps Shift+Down/Up and Ctrl+Down/Up/Space in Mail.
    let ctx = crate::shortcuts::Context { mode: "Mail", ..Default::default() };
    let key_str = |k: slint::platform::Key| char::from(k).to_string();
    assert_eq!(
        crate::shortcuts::command(crate::shortcuts::Press { text: &key_str(slint::platform::Key::DownArrow), shift: true, ..Default::default() }, &ctx),
        Some("Extend selection down")
    );
    assert_eq!(
        crate::shortcuts::command(crate::shortcuts::Press { text: &key_str(slint::platform::Key::UpArrow), shift: true, ..Default::default() }, &ctx),
        Some("Extend selection up")
    );
    assert_eq!(
        crate::shortcuts::command(crate::shortcuts::Press { text: " ", ctrl: true, ..Default::default() }, &ctx),
        Some("Toggle row selection")
    );

    // Shift+Down extends selection from A (0) to B (1), then C (2); Shift+Up shrinks back to B (1).
    v.w.shortcut("Extend selection down", &v.ui).unwrap();
    assert_eq!(picked(&v), [false, true, false]);
    v.w.shortcut("Extend selection down", &v.ui).unwrap();
    assert_eq!(picked(&v), [false, true, true]);
    v.w.shortcut("Extend selection up", &v.ui).unwrap();
    assert_eq!(picked(&v), [false, true, false]);

    // Ctrl+Down + Ctrl+Space toggles non-contiguous row C (2) while keeping A (0) and B (1).
    v.w.shortcut("Move selection cursor down", &v.ui).unwrap();
    v.w.shortcut("Toggle row selection", &v.ui).unwrap();
    assert_eq!(picked(&v), [false, true, true]);
    // Toggle B (1) off with Ctrl+Up + Ctrl+Space -> leaves {A, C}.
    v.w.shortcut("Move selection cursor up", &v.ui).unwrap();
    v.w.shortcut("Toggle row selection", &v.ui).unwrap();
    assert_eq!(picked(&v), [false, false, true]);

    // Accessibility: anchor A and multi-selected C report accessible_checked == Some(true),
    // unselected B reports Some(false), and multi-selected C announces selected state in label.
    v.ui.show().unwrap();
    slint::platform::update_timers_and_animations();
    let rows: Vec<_> = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow").collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0].accessible_checked(), Some(true), "anchor row A must be checked");
    assert_eq!(rows[1].accessible_checked(), Some(false), "unselected row B must not be checked");
    assert_eq!(rows[2].accessible_checked(), Some(true), "multi-selected row C must be checked");
    assert!(
        rows[2].accessible_label().unwrap_or_default().contains("selected"),
        "multi-selected row label should announce selected state: {:?}",
        rows[2].accessible_label()
    );
    v.ui.hide().unwrap();
}

#[test]
fn persisted_ribbon_hidden_deduplicates_and_guarantees_at_least_one_visible_button() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let v = three();
    let all: Vec<String> = v.ui.get_ribbon_all().iter().map(|s| s.to_string()).collect();
    assert!(!all.is_empty());
    // Attempt to hide EVERY single button, with duplicates, aliases, whitespace, and unknown names.
    let mut crafted = all.join(",");
    crafted.push_str(",Archive, Archive ,Mark unread,UnknownButton");
    crate::workspace::set_ribbon_hidden(&v.ui, &crafted);
    let hidden: Vec<String> = v.ui.get_ribbon_hidden().iter().map(|s| s.to_string()).collect();
    // Deduplicated!
    let unique: std::collections::HashSet<&String> = hidden.iter().collect();
    assert_eq!(hidden.len(), unique.len(), "hidden slots must be deduplicated: {hidden:?}");
    assert!(!hidden.contains(&"UnknownButton".to_owned()));
    assert!(!hidden.contains(&"Mark unread".to_owned()), "alias must normalize to Mark read");
    // Guaranteed at least one visible ribbon command!
    assert!(
        v.ui.get_ribbon_commands().row_count() >= 1,
        "ribbon must always keep at least one visible button"
    );
    assert!(hidden.len() < all.len());
}
