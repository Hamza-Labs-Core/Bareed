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
