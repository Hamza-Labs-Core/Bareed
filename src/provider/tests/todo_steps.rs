//! The steps of a task against Microsoft To Do: read with the task, written
//! one by one, and never at the cost of a step nobody here has seen.
use super::shared_mailboxes::{mounted, server};
use super::*;
use crate::provider::todo_fixture::{step, task, told, Todo, LISTS, TASKS};

type Log = Arc<Mutex<Vec<Request>>>;
fn todo(todo: Todo) -> (String, Log, Arc<Mutex<Todo>>) {
    let there = Arc::new(Mutex::new(todo));
    let answers = there.clone();
    let (url, log) = server(move |method, path, query, body, _| {
        answers.lock().unwrap().answer(method, path, query, body)
    });
    (url, log, there)
}
fn ask(url: &str, more: Value) -> Value {
    let mut request = json!({"op":"organizer","kind":"tasks","listId":"L","config":mounted(url)});
    for (field, value) in more.as_object().unwrap() {
        request[field.as_str()] = value.clone();
    }
    let (events, result) = run_with(request, &[]);
    result.unwrap();
    events.last().unwrap().clone()
}
fn list(url: &str) -> Vec<Value> {
    let (events, result) = run_with(
        json!({"op":"list-organizer","kind":"tasks","start":"","end":"","config":mounted(url)}),
        &[],
    );
    result.unwrap();
    events
        .into_iter()
        .filter(|e| e["item"].is_object())
        .map(|e| e["item"].clone())
        .collect()
}
/// What was written, as "METHOD last-part-of-the-path".
fn writes(log: &Log) -> Vec<(String, Value)> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|r| r.method != "GET")
        .map(|r| {
            let last = r.path.rsplit('/').next().unwrap();
            let body = serde_json::from_str(&r.body).unwrap_or(Value::Null);
            (format!("{} {last}", r.method), body)
        })
        .collect()
}

#[test]
fn tasks_are_read_with_their_steps_oldest_first() {
    let (url, log, _) = todo(Todo::with(vec![
        task(
            "t",
            "Trip",
            vec![step("b", "Pack", false, 9), step("a", "Book", true, 3)],
        ),
        task("none", "Rest", vec![]),
    ]));
    let items = list(&url);
    assert_eq!(
        items[0]["steps"],
        json!([{"id":"a","title":"Book","done":true},{"id":"b","title":"Pack","done":false}])
    );
    assert_eq!(items[1]["steps"], json!([]));
    assert!(items.iter().all(|i| i.get("checklistItems").is_none()));
    let asked = log.lock().unwrap().len();
    assert_eq!(asked, 2, "the lists, and one page of tasks");
}

#[test]
fn a_long_list_of_steps_is_read_to_its_end() {
    let (url, _) = server(|_, path, query, _, base| match path {
        LISTS => (200, json!({"value":[{"id":"L","displayName":"Tasks"}]})),
        TASKS if query.contains("checklistItems") => {
            let mut long = task("t", "Trip", vec![step("a", "Book", true, 1)]);
            long["checklistItems@odata.context"] = json!("anything");
            long["checklistItems@odata.nextLink"] = json!(format!("{base}/v1.0/more-steps"));
            (200, json!({"value":[long]}))
        }
        "/more-steps" => (200, json!({"value":[step("b", "Pack", false, 2)]})),
        _ => super::shared_mailboxes::missing(),
    });
    let items = list(&url);
    assert_eq!(told(&items[0]["steps"]), ["x Book", "Pack"]);
    let left: Vec<_> = items[0]
        .as_object()
        .unwrap()
        .keys()
        .filter(|k| k.starts_with("checklistItems"))
        .collect();
    assert!(left.is_empty(), "{left:?}");
}

#[test]
fn a_mailbox_that_cannot_expand_steps_still_lists_its_tasks() {
    let mut old = Todo::with(vec![task("t", "Trip", vec![])]);
    old.old_tenant = true;
    let (url, log, _) = todo(old);
    let items = list(&url);
    assert_eq!(items.len(), 1);
    assert_eq!(items[0]["title"], "Trip");
    assert!(items[0].get("steps").is_none(), "unknown is not none");
    let log = log.lock().unwrap();
    assert!(log.last().unwrap().path.contains("select"));
    assert!(!log.last().unwrap().path.contains("checklistItems"));
}

#[test]
fn a_new_task_gets_its_steps_after_it_is_made() {
    let (url, log, there) = todo(Todo::default());
    let saved = ask(
        &url,
        json!({"id":"","body":{"title":"Trip","steps":[{"title":"Book","done":true},{"title":"Pack","done":false}]}}),
    );
    let id = val(&saved, "/id");
    assert_eq!(there.lock().unwrap().steps(&id), ["x Book", "Pack"]);
    assert_eq!(told(&saved["steps"]), ["x Book", "Pack"]);
    assert!(saved["steps"][0]["id"].is_string());
    assert!(saved.get("stepsLeft").is_none());
    assert_eq!(
        saved["@odata.etag"],
        there.lock().unwrap().tasks[0]["@odata.etag"],
        "the version is the one after the steps"
    );
    assert_eq!(
        writes(&log),
        [
            ("POST tasks".to_owned(), json!({"title":"Trip"})),
            (
                "POST checklistItems".to_owned(),
                json!({"displayName":"Book","isChecked":true})
            ),
            (
                "POST checklistItems".to_owned(),
                json!({"displayName":"Pack","isChecked":false})
            ),
        ]
    );
}

#[test]
fn only_the_steps_that_changed_here_are_written() {
    let (url, log, there) = todo(Todo::with(vec![task(
        "t",
        "Trip",
        vec![
            step("a", "Book", false, 1),
            step("b", "Pack", false, 2),
            step("c", "Pay", false, 3),
            // Ticked, and added, on a phone since.
            step("d", "Call", true, 4),
            step("new", "Water plants", false, 5),
        ],
    )]));
    let base = json!({"steps":[
        {"id":"a","title":"Book","done":false},{"id":"b","title":"Pack","done":false},
        {"id":"c","title":"Pay","done":false},{"id":"d","title":"Call","done":false},
        {"id":"gone","title":"Removed there","done":false}]});
    let saved = ask(
        &url,
        json!({"id":"t","base":base,"body":{"title":"Trip","steps":[
            {"id":"a","title":"Book","done":true},{"id":"b","title":"Pack bags","done":false},
            {"id":"d","title":"Call","done":false},{"id":"gone","title":"Removed there","done":false},
            {"title":"Lock up","done":false}]}}),
    );
    assert_eq!(
        there.lock().unwrap().steps("t"),
        ["x Book", "Pack bags", "x Call", "Water plants", "Lock up"]
    );
    let mut now = told(&saved["steps"]);
    now.sort();
    assert_eq!(
        now,
        ["Lock up", "Pack bags", "Water plants", "x Book", "x Call"]
    );
    assert_eq!(
        writes(&log)[1..],
        [
            ("PATCH a".to_owned(), json!({"isChecked":true})),
            ("PATCH b".to_owned(), json!({"displayName":"Pack bags"})),
            (
                "POST checklistItems".to_owned(),
                json!({"displayName":"Lock up","isChecked":false})
            ),
            ("DELETE c".to_owned(), Value::Null),
        ]
    );
}

#[test]
fn a_conflict_writes_no_steps() {
    let (url, log, there) = todo(Todo::with(vec![task("t", "Trip", vec![])]));
    let answer = ask(
        &url,
        json!({"id":"t","conditional":true,"etag":"W/\"0\"","base":{"title":"Trip","steps":[]},
            "body":{"title":"Mine","steps":[{"title":"Book","done":false}]}}),
    );
    assert_eq!(answer["conflict"], 412);
    assert!(writes(&log).is_empty());
    assert!(there.lock().unwrap().steps("t").is_empty());
}

#[test]
fn steps_that_fail_never_undo_or_repeat_the_task() {
    for (status, left) in [
        (500, "wait"),
        (503, "wait"),
        (429, "wait"),
        (403, "refused"),
    ] {
        let mut busy = Todo::default();
        busy.refuse_steps = status;
        let (url, log, there) = todo(busy);
        let steps = json!([{"title":"Book","done":true}]);
        let saved = ask(&url, json!({"id":"","body":{"title":"Trip","steps":steps}}));
        let id = val(&saved, "/id");
        assert!(!id.is_empty(), "{status}: {saved}");
        assert_eq!(saved["stepsLeft"], left, "{status}");
        assert!(
            saved.get("steps").is_none(),
            "{status}: not there, not named"
        );
        assert_eq!(there.lock().unwrap().tasks.len(), 1);
        // They go on their own later, without a second task.
        there.lock().unwrap().refuse_steps = 0;
        log.lock().unwrap().clear();
        let later = json!({"id":id,"conditional":true,"etag":"W/\"old\"","base":{"steps":null},"body":{"steps":steps}});
        for _ in 0..2 {
            let saved = ask(&url, later.clone());
            assert_eq!(told(&saved["steps"]), ["x Book"], "{status}: {saved}");
            assert_eq!(
                there.lock().unwrap().steps(&id),
                ["x Book"],
                "{status}: once"
            );
        }
        assert_eq!(writes(&log).len(), 1, "{status}");
    }
}

#[test]
fn a_mailbox_without_steps_keeps_the_task() {
    let mut old = Todo::with(vec![task("t", "Trip", vec![])]);
    old.old_tenant = true;
    let (url, _, there) = todo(old);
    let saved = ask(
        &url,
        json!({"id":"t","base":{"steps":[]},"body":{"title":"Voyage","steps":[{"title":"Book","done":false}]}}),
    );
    assert_eq!(saved["title"], "Voyage");
    assert_eq!(saved["stepsLeft"], "refused");
    assert_eq!(there.lock().unwrap().tasks[0]["title"], "Voyage");
    // Read alone it says what it is, too.
    let now = ask(&url, json!({"id":"t","current":true}));
    assert_eq!(now["item"]["title"], "Voyage");
    assert!(now["item"].get("steps").is_none());
}

#[test]
fn a_step_of_the_same_name_is_only_taken_over_when_it_can_be_no_other() {
    let milk = |id: &str, done: bool, at: usize| step(id, "Milk", done, at);
    let wanted = json!([{"title":"Milk","done":false}]);
    // Nothing says this one's answer was lost: a step ticked by someone else,
    // or two that could be it.
    for (there_now, after) in [
        (vec![milk("x", true, 1)], vec!["x Milk", "Milk"]),
        (
            vec![milk("x", false, 1), milk("y", false, 2)],
            vec!["Milk", "Milk", "Milk"],
        ),
        (vec![milk("x", false, 1)], vec!["Milk"]),
    ] {
        let (url, log, there) = todo(Todo::with(vec![task("t", "Trip", there_now)]));
        let saved = ask(
            &url,
            json!({"id":"t","base":{"steps":[]},"body":{"steps":wanted}}),
        );
        assert_eq!(there.lock().unwrap().steps("t"), after, "{saved}");
        assert!(writes(&log)
            .iter()
            .all(|(what, _)| what == "POST checklistItems"));
    }
    // One deleted elsewhere and changed here comes back as itself, not as
    // another that happens to have its new name.
    let (url, log, there) = todo(Todo::with(vec![task(
        "t",
        "Trip",
        vec![milk("x", false, 1)],
    )]));
    let changed = json!([{"id":"gone","title":"Milk","done":false}]);
    let base = json!({"steps":[{"id":"gone","title":"Bread","done":false}]});
    ask(&url, json!({"id":"t","base":base,"body":{"steps":changed}}));
    assert_eq!(there.lock().unwrap().steps("t"), ["Milk", "Milk"]);
    assert_eq!(writes(&log).len(), 1);
}

#[test]
fn two_new_steps_of_one_name_take_over_none_that_is_there() {
    let (url, log, there) = todo(Todo::with(vec![task(
        "t",
        "Trip",
        vec![step("x", "Milk", false, 1)],
    )]));
    let milk = json!({"title":"Milk","done":false});
    let saved = ask(
        &url,
        json!({"id":"t","base":{"steps":[]},"body":{"steps":[milk, milk]}}),
    );
    assert_eq!(there.lock().unwrap().steps("t"), ["Milk", "Milk", "Milk"]);
    let sent = writes(&log);
    assert_eq!(sent.len(), 2, "{sent:?}");
    assert!(sent.iter().all(|(what, _)| what == "POST checklistItems"));
    // The one that was there is told as one more, not as the first of the two.
    let ids: Vec<_> = saved["steps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| val(s, "/id"))
        .collect();
    assert_eq!(ids.len(), 3, "{saved}");
    assert_eq!(ids.iter().position(|id| id == "x"), Some(2), "{saved}");
}

#[test]
fn a_step_found_again_after_a_lost_answer_is_not_sent_twice() {
    let (url, log, there) = todo(Todo::with(vec![task(
        "t",
        "Trip",
        vec![step("x", "Milk", false, 1)],
    )]));
    let base = json!({"steps":[{"id":"x","title":"Milk","done":false}]});
    let wanted = json!({"steps":[{"title":"Milk","done":false}]});
    let saved = ask(&url, json!({"id":"t","base":base,"body":wanted}));
    assert!(writes(&log).is_empty(), "{:?}", writes(&log));
    assert_eq!(saved["steps"], base["steps"]);
    assert_eq!(there.lock().unwrap().steps("t"), ["Milk"]);
}

#[test]
fn a_try_that_went_halfway_takes_over_none_that_is_there() {
    let milk = json!({"title":"Milk","done":false});
    let went = json!({"id":"s1","title":"Milk","done":false});
    let renamed = json!({"id":"s1","title":"Oat","done":false});
    // The first of two new steps went, the second did not. Someone else's was
    // there all along, also once the first has another name.
    for (first, after, sent) in [
        (&went, ["Milk", "Milk", "Milk"], vec!["POST checklistItems"]),
        (
            &renamed,
            ["Milk", "Oat", "Milk"],
            vec!["PATCH s1", "POST checklistItems"],
        ),
    ] {
        let (url, log, there) = todo(Todo::with(vec![task(
            "t",
            "Trip",
            vec![step("x", "Milk", false, 1), step("s1", "Milk", false, 2)],
        )]));
        let saved = ask(
            &url,
            json!({"id":"t","base":{"steps":[went]},"body":{"steps":[first, milk]}}),
        );
        assert_eq!(there.lock().unwrap().steps("t"), after, "{saved}");
        assert_eq!(saved["steps"].as_array().unwrap().len(), 3, "{saved}");
        let writes = writes(&log);
        let what: Vec<_> = writes.iter().map(|(what, _)| what.as_str()).collect();
        assert_eq!(what, sent);
    }
}
