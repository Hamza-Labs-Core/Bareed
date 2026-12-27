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
    assert_eq!(v.ui.get_status(), "2 messages selected.");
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
    assert_eq!(job["op"], "mail", "unselected right-click must not include stale extras");
    assert_eq!(job["id"], "b");
    assert!(picked(&v).iter().all(|p| !p), "extra_rows must be cleared");

    // 2. Select A (0), Ctrl-click C (2), right-click ALREADY selected C (2) -> Trash targets BOTH A and C!
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    let job = v.w.row_command(2, "Trash", &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "selection", "right-click on selected row must preserve multi-selection");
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
    // MinimalSoftwareWindow has no native size until the test supplies one.
    v.ui.window().set_size(slint::LogicalSize::new(1180., 740.));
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

#[test]
fn multi_selection_across_physical_folders_in_all_folders_search_acts_on_both() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut in_projects = message("Budget Q1", "Bob", "2026-12-08T09:00:00Z", "<b@x>", "");
    in_projects["folder"] = json!("Projects");
    let mut v = View::new(
        false,
        &[
            ("a", message("Budget Q2", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "")),
            ("b", in_projects),
        ],
    );
    let folders = json!([
        {"id":"Inbox","name":"Inbox","role":"inbox"},
        {"id":"Projects","name":"Projects","role":""},
        {"id":"Archive","name":"Archive","role":"archive"},
        {"id":"Trash","name":"Trash","role":"trash"}
    ]);
    v.store.change_folders("a", Some(&folders), None).unwrap();
    v.w.accounts = v.store.accounts().unwrap();
    // Search across All folders so rows from Inbox and Projects appear together.
    v.ui.set_search_scope("All folders".into());
    v.ui.set_search("Budget".into());
    v.w.search(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert_eq!(v.rows(), ["a", "b"]);

    // Select both rows (a in Inbox, b in Projects).
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    assert_eq!(picked(&v), [false, true]);

    // 1. Mark read acts on BOTH messages across physical folders.
    let read_job = v.command("Mark read").unwrap().unwrap();
    assert_eq!(read_job["op"], "selection");
    let read_done = run_job(&v, read_job);
    assert_eq!(read_done["messages"], 2);
    assert_eq!(v.store.record("a", "Mail", "a").unwrap()["isRead"], true);
    assert_eq!(v.store.record("a", "Mail", "b").unwrap()["isRead"], true);

    // 2. Archive moves BOTH messages across physical folders, and Undo restores each to its own folder!
    let arch_job = v.command("Archive").unwrap().unwrap();
    assert_eq!(arch_job["op"], "selection");
    let arch_done = run_job(&v, arch_job);
    assert_eq!(arch_done["messages"], 2);
    assert_eq!(v.store.record("a", "Mail", "a").unwrap()["folder"], "Archive");
    assert_eq!(v.store.record("a", "Mail", "b").unwrap()["folder"], "Archive");
    run_job(&v, json!({"op":"undo-mail"}));
    assert_eq!(v.store.record("a", "Mail", "a").unwrap()["folder"], "Inbox");
    assert_eq!(v.store.record("a", "Mail", "b").unwrap()["folder"], "Projects");

    // 3. Trash moves BOTH messages across physical folders.
    let trash_job = v.command("Trash").unwrap().unwrap();
    assert_eq!(trash_job["op"], "selection");
    let trash_done = run_job(&v, trash_job);
    assert_eq!(trash_done["messages"], 2);
    assert_eq!(v.store.record("a", "Mail", "a").unwrap()["folder"], "Trash");
    assert_eq!(v.store.record("a", "Mail", "b").unwrap()["folder"], "Trash");
}

#[test]
fn ctrl_up_down_shows_visual_cursor_and_announces_target_before_ctrl_space() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = three();
    v.w.pick(0, &v.ui).unwrap();
    assert_eq!(v.ui.get_selection_cursor(), -1);
    assert_eq!(v.ui.get_selection_cursor_announcement(), "");

    // Press Ctrl+Down BEFORE Ctrl+Space: cursor moves to row 1 (Bob / Second),
    // visibly exposed via selection-cursor and announced via live region & row accessible-label.
    v.w.shortcut("Move selection cursor down", &v.ui).unwrap();
    assert_eq!(v.ui.get_selection_cursor(), 1);
    assert!(picked(&v).iter().all(|p| !p), "Ctrl+Down alone does not toggle selection");
    let ann = v.ui.get_selection_cursor_announcement().to_string();
    assert!(
        ann.contains("Second") && ann.contains("not selected"),
        "expected cursor announcement for unselected row 1, got: {ann:?}"
    );

    v.ui.show().unwrap();
    // MinimalSoftwareWindow has no native size until the test supplies one.
    v.ui.window().set_size(slint::LogicalSize::new(1180., 740.));
    slint::platform::update_timers_and_animations();
    let rows: Vec<_> = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow").collect();
    assert_eq!(rows.len(), 3);
    assert!(
        rows[1].accessible_label().unwrap_or_default().contains("focus cursor"),
        "cursor target row must expose focus cursor in accessible-label: {:?}",
        rows[1].accessible_label()
    );
    let live: Vec<_> =
        i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::selection-cursor-live").collect();
    assert_eq!(live.len(), 1);
    assert_eq!(live[0].accessible_label().unwrap_or_default(), ann);

    // Now press Ctrl+Space: row 1 becomes selected, cursor remains on row 1, and announcement updates.
    v.w.shortcut("Toggle row selection", &v.ui).unwrap();
    assert_eq!(picked(&v), [false, true, false]);
    assert_eq!(v.ui.get_selection_cursor(), 1);
    let ann_selected = v.ui.get_selection_cursor_announcement().to_string();
    assert!(
        ann_selected.contains("Second") && ann_selected.contains("selected") && !ann_selected.contains("not selected"),
        "expected selected cursor announcement, got: {ann_selected:?}"
    );
    slint::platform::update_timers_and_animations();
    let rows_after: Vec<_> =
        i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow").collect();
    let lbl = rows_after[1].accessible_label().unwrap_or_default();
    assert!(
        lbl.contains("selected") && lbl.contains("focus cursor"),
        "selected cursor row should announce both selected and focus cursor: {lbl:?}"
    );

    // Plain keyboard navigation clears the selection cursor and announcement.
    v.w.shortcut("Next item", &v.ui).unwrap();
    assert_eq!(v.ui.get_selection_cursor(), -1);
    assert_eq!(v.ui.get_selection_cursor_announcement(), "");
    v.ui.hide().unwrap();
}

#[test]
fn starred_and_label_multi_selection_skips_message_moved_out_of_physical_folder() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut a_msg = message("Starred Inbox", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "");
    a_msg["flagged"] = json!(true);
    a_msg["categories"] = json!(["Red"]);
    let mut b_msg = message("Starred Projects", "Bob", "2026-12-08T09:00:00Z", "<b@x>", "");
    b_msg["folder"] = json!("Projects");
    b_msg["flagged"] = json!(true);
    b_msg["categories"] = json!(["Red"]);

    let mut v = View::new(false, &[("a", a_msg), ("b", b_msg)]);
    let folders = json!([
        {"id":"Inbox","name":"Inbox","role":"inbox"},
        {"id":"Projects","name":"Projects","role":""},
        {"id":"Work","name":"Work","role":""},
        {"id":"Archive","name":"Archive","role":"archive"},
        {"id":"Trash","name":"Trash","role":"trash"},
        {"id":"Red","name":"Red","role":"label","virtual":true}
    ]);
    v.store.change_folders("a", Some(&folders), None).unwrap();
    v.w.accounts = v.store.accounts().unwrap();

    // 1. Starred view (`@star`): entries must carry each message's physical folder.
    v.w.set_test_folder("@star");
    v.w.refresh(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert_eq!(v.rows(), ["a", "b"]);
    assert_eq!(v.w.entries[0].folder, "Inbox");
    assert_eq!(v.w.entries[1].folder, "Projects");

    // Select both rows in @star, then move `b` out of Projects BEFORE executing Archive.
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    let arch_req = v.command("Archive").unwrap().unwrap();
    assert_eq!(arch_req["op"], "selection");
    assert_eq!(arch_req["body"]["folder"], "");
    assert_eq!(arch_req["body"]["folders"]["a"], "Inbox");
    assert_eq!(arch_req["body"]["folders"]["b"], "Projects");

    v.store
        .mail_action("a", "b", json!({"type":"move","value":"Work"}))
        .unwrap();
    let done = run_job(&v, arch_req);
    assert_eq!(done["messages"], 1, "moved message b must be skipped while unmoved a is archived");
    assert_eq!(v.store.record("a", "Mail", "a").unwrap()["folder"], "Archive");
    assert_eq!(v.store.record("a", "Mail", "b").unwrap()["folder"], "Work");

    // Restore `a` -> Inbox and `b` -> Projects for label view test.
    v.store
        .mail_action("a", "a", json!({"type":"move","value":"Inbox"}))
        .unwrap();
    v.store
        .mail_action("a", "b", json!({"type":"move","value":"Projects"}))
        .unwrap();

    // 2. Label view (`Red`): entries must carry physical folders, and moving `b`
    //    before Trash skips `b` while trashing `a`.
    v.w.set_test_folder("Red");
    v.w.refresh(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert_eq!(v.rows(), ["a", "b"]);
    assert_eq!(v.w.entries[0].folder, "Inbox");
    assert_eq!(v.w.entries[1].folder, "Projects");

    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    let trash_req = v.command("Trash").unwrap().unwrap();
    assert_eq!(trash_req["op"], "selection");
    assert_eq!(trash_req["body"]["folders"]["a"], "Inbox");
    assert_eq!(trash_req["body"]["folders"]["b"], "Projects");

    v.store
        .mail_action("a", "b", json!({"type":"move","value":"Work"}))
        .unwrap();
    let done = run_job(&v, trash_req);
    assert_eq!(done["messages"], 1, "moved message b must not be trashed from label view");
    assert_eq!(v.store.record("a", "Mail", "a").unwrap()["folder"], "Trash");
    assert_eq!(v.store.record("a", "Mail", "b").unwrap()["folder"], "Work");

    // 3. Backend guard: cross-folder selection (`folder: ""`) without per-message
    //    expected folders must refuse/skip messages rather than accepting any folder.
    let unguarded = run_job(
        &v,
        json!({"op":"selection","body":{"folder":"","messages":["b"],"action":{"type":"move","value":"Trash"}}}),
    );
    assert_eq!(unguarded["messages"], 0);
    assert_eq!(v.store.record("a", "Mail", "b").unwrap()["folder"], "Work");
}

#[test]
fn selection_cursor_tracks_message_across_reorder_and_clears_on_removal() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = three();
    assert_eq!(v.rows(), ["a", "b", "c"]);
    v.w.pick(0, &v.ui).unwrap();

    // Move keyboard cursor via Ctrl+Down to `b` (row 1).
    v.w.shortcut("Move selection cursor down", &v.ui).unwrap();
    assert_eq!(v.ui.get_selection_cursor(), 1);
    let ann_before = v.ui.get_selection_cursor_announcement().to_string();
    assert!(ann_before.contains("Second") && ann_before.contains("not selected"), "{ann_before:?}");

    // Refresh with a newly arrived top message `z`: rows reorder to ["z", "a", "b", "c"].
    // Cursor MUST follow `b` to its new index (2), keeping announcement and Ctrl+Space consistent!
    v.store
        .ingest(
            "a",
            "z",
            message("Newest", "Zoe", "2026-12-10T09:00:00Z", "<z@x>", ""),
            &[],
        )
        .unwrap();
    v.w.refresh(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert_eq!(v.rows(), ["z", "a", "b", "c"]);
    assert_eq!(v.ui.get_selection_cursor(), 2, "selection cursor must track `b` to index 2");
    let ann_after_reorder = v.ui.get_selection_cursor_announcement().to_string();
    assert!(
        ann_after_reorder.contains("Second") && ann_after_reorder.contains("not selected"),
        "announcement must still match `b`: {ann_after_reorder:?}"
    );

    // Ctrl+Space must toggle `b` (row 2), NOT `a` (old index 1).
    v.w.shortcut("Toggle row selection", &v.ui).unwrap();
    assert_eq!(picked(&v), [false, false, true, false]);
    let ann_selected = v.ui.get_selection_cursor_announcement().to_string();
    assert!(
        ann_selected.contains("Second") && ann_selected.contains("selected") && !ann_selected.contains("not selected"),
        "expected selected announcement for `b`, got: {ann_selected:?}"
    );

    // Now remove `b` from Inbox and refresh: rows become ["z", "a", "c"].
    // Cursor and live announcement MUST clear cleanly, and Ctrl+Space must NOT toggle `c`.
    v.store
        .mail_action("a", "b", json!({"type":"move","value":"Trash"}))
        .unwrap();
    v.w.refresh(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert_eq!(v.rows(), ["z", "a", "c"]);
    assert_eq!(v.ui.get_selection_cursor(), -1, "vanished cursor target must clear selection-cursor");
    assert_eq!(
        v.ui.get_selection_cursor_announcement(),
        "",
        "vanished cursor target must clear live announcement"
    );
    v.w.shortcut("Toggle row selection", &v.ui).unwrap();
    assert_eq!(picked(&v), [false, false, false], "Ctrl+Space after cursor vanished must not toggle `c`");
}

#[test]
fn multi_selection_acts_on_gmail_virtual_imap_folder_copies() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut all_copy = message("Status A", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "");
    all_copy["folder"] = json!("[Gmail]/All Mail");
    all_copy["flagged"] = json!(true);
    let mut starred_copy = message("Status B", "Bob", "2026-12-08T09:00:00Z", "<b@x>", "");
    starred_copy["folder"] = json!("[Gmail]/Starred");
    starred_copy["flagged"] = json!(true);
    let mut v = View::new(false, &[("a", all_copy), ("b", starred_copy)]);
    let folders = json!([
        {"id":"INBOX","name":"Inbox","role":"inbox"},
        {"id":"[Gmail]/All Mail","name":"All Mail","role":"all","virtual":true},
        {"id":"[Gmail]/Starred","name":"Starred","virtual":true},
        {"id":"[Gmail]/Trash","name":"Trash","role":"trash"}
    ]);
    v.store.change_folders("a", Some(&folders), None).unwrap();
    v.w.accounts = v.store.accounts().unwrap();
    v.w.folder = "@star".into();
    v.w.refresh(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert_eq!(v.rows(), ["a", "b"]);

    // Select both virtual-IMAP copies in @star and Mark read -> BOTH must be updated (never skipped).
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    assert_eq!(picked(&v), [false, true]);
    let req = v.command("Mark read").unwrap().unwrap();
    assert_eq!(req["op"], "selection");
    assert_eq!(req["body"]["folders"]["a"], "[Gmail]/All Mail");
    assert_eq!(req["body"]["folders"]["b"], "[Gmail]/Starred");
    let done = run_job(&v, req);
    assert_eq!(done["messages"], 2);
    assert_eq!(v.store.record("a", "Mail", "a").unwrap()["isRead"], true);
    assert_eq!(v.store.record("a", "Mail", "b").unwrap()["isRead"], true);

    // Mixed selection in @star including a real IMAP folder whose name begins with `@` (`@Work`).
    let mut inbox_msg = message("Inbox item", "Ann", "2026-12-09T09:00:00Z", "<i@x>", "");
    inbox_msg["folder"] = json!("INBOX");
    inbox_msg["flagged"] = json!(true);
    let mut at_work_msg = message("AtWork item", "Bob", "2026-12-08T09:00:00Z", "<w@x>", "");
    at_work_msg["folder"] = json!("@Work");
    at_work_msg["flagged"] = json!(true);
    let mut v2 = View::new(false, &[("i", inbox_msg), ("w", at_work_msg)]);
    let folders2 = json!([
        {"id":"INBOX","name":"Inbox","role":"inbox"},
        {"id":"@Work","name":"@Work","role":""},
        {"id":"Trash","name":"Trash","role":"trash"}
    ]);
    v2.store.change_folders("a", Some(&folders2), None).unwrap();
    v2.w.accounts = v2.store.accounts().unwrap();
    v2.w.folder = "@star".into();
    v2.w.refresh(&v2.ui).unwrap();
    assert!(v2.run(Lane::List));
    assert_eq!(v2.rows(), ["i", "w"]);
    v2.w.pick(0, &v2.ui).unwrap();
    v2.w.pick_with(1, true, false, &v2.ui).unwrap();
    let req2 = v2.command("Mark read").unwrap().unwrap();
    assert_eq!(req2["op"], "selection");
    assert_eq!(req2["body"]["folders"]["i"], "INBOX");
    assert_eq!(req2["body"]["folders"]["w"], "@Work");
    let done2 = run_job(&v2, req2);
    assert_eq!(done2["messages"], 2);
    assert_eq!(v2.store.record("a", "Mail", "i").unwrap()["isRead"], true);
    assert_eq!(v2.store.record("a", "Mail", "w").unwrap()["isRead"], true);
}
