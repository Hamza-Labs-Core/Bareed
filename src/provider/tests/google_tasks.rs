//! Google Tasks over a loopback server.
use super::*;

const NOW: &str = "2026-12-20T10:00:00.000Z";

fn account(url: &str) -> Value {
    json!({"provider":"imap","google":true,"email":"me@gmail.com",
        "oauth":{"accessToken":"t","refreshToken":"r","expiresAt":chrono::Utc::now().timestamp()+3600,
            "scope":"openid https://mail.google.com/ https://www.googleapis.com/auth/tasks"},
        "testEnv":{"tasks":format!("{url}/tasks/v1")}})
}
fn run(config: &Value, op: &str, data: Value) -> Result<Vec<Value>> {
    let (mut io, out) = capture(&[]);
    let env = Env {
        https_only: false,
        ..Default::default()
    };
    crate::provider::google_tasks::run(&mut io, &mut config.clone(), &env, op, &data)?;
    let text = String::from_utf8(out.lock().unwrap().clone()).unwrap();
    Ok(text
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect())
}
fn one(config: &Value, data: Value) -> Value {
    run(config, "organizer", data).unwrap().remove(0)
}

#[test]
fn lists_and_subtasks_are_read_across_pages() {
    let (url, seen) = http(|r| {
        if r.path.starts_with("/tasks/v1/users/@me/lists") {
            return (
                200,
                json!({"items":[{"id":"l1","title":"Home"}]}).to_string(),
            );
        }
        if r.path.contains("pageToken=two") {
            return (
                200,
                json!({"items":[{"id":"s1","parent":"t1","title":"Shoes","status":"completed","position":"01"}]})
                    .to_string(),
            );
        }
        (
            200,
            json!({"nextPageToken":"two","items":[{"id":"t1","etag":"\"e1\"","title":"Pack","notes":"Bags",
                "due":"2026-12-20T00:00:00.000Z","status":"needsAction","position":"00"}]})
            .to_string(),
        )
    });
    let lines = run(&account(&url), "list-organizer", json!({"kind":"tasks"})).unwrap();
    assert_eq!(lines[0]["taskLists"], json!([{"id":"l1","name":"Home"}]));
    let items: Vec<_> = lines.iter().filter(|l| l["item"].is_object()).collect();
    assert_eq!(items.len(), 1, "a subtask is a step: {lines:?}");
    let task = &items[0]["item"];
    assert_eq!(task["id"], "gtask:t1");
    assert_eq!(task["body"]["content"], "Bags");
    assert_eq!(task["dueDateTime"]["dateTime"], "2026-12-20T00:00:00");
    assert_eq!(
        task["steps"],
        json!([{"id":"s1","title":"Shoes","done":true}])
    );
    assert_eq!(lines.last().unwrap()["ok"], true);
    assert!(seen
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.path.contains("showHidden=true")));
}

#[test]
fn a_task_is_made_changed_and_ticked_off_with_its_steps() {
    let (url, seen) = http(|r| {
        let body: Value = serde_json::from_str(&r.body).unwrap_or_default();
        match r.method.as_str() {
            "POST" if r.path.contains("parent=") => {
                (200, json!({"id":"s1","title":body["title"],"status":"needsAction","parent":"t1"}).to_string())
            }
            "POST" => (200, json!({"id":"t1","etag":"\"e1\"","title":body["title"],"notes":body["notes"],"due":body["due"],"status":"needsAction"}).to_string()),
            "PATCH" => (200, json!({"id":"t1","etag":"\"e2\"","title":"Pack","status":body["status"]}).to_string()),
            "GET" if r.path.contains("/tasks/t1") => (200, json!({"id":"t1","etag":"\"e1\"","title":"Pack","status":"needsAction"}).to_string()),
            _ => (200, json!({"items":[]}).to_string()),
        }
    });
    let config = account(&url);
    let saved = one(
        &config,
        json!({"kind":"tasks","listId":"l1","listName":"Home","body":{"title":"Pack",
            "body":{"contentType":"text","content":"Bags"},
            "dueDateTime":{"dateTime":"2026-12-20T15:00:00","timeZone":"UTC"},
            "steps":[{"title":"Shoes","done":false}]}}),
    );
    assert_eq!(saved["id"], "gtask:t1", "{saved}");
    assert_eq!(saved["steps"][0]["id"], "s1");
    let done = one(
        &config,
        json!({"kind":"tasks","id":"gtask:t1","listId":"l1","etag":"\"e1\"","conditional":true,
            "body":{"status":"completed"}}),
    );
    assert_eq!(done["status"], "completed", "{done}");
    let late = one(
        &config,
        json!({"kind":"tasks","id":"gtask:t1","listId":"l1","etag":"\"old\"","conditional":true,
            "base":{"title":"Unpack"},"body":{"status":"completed"}}),
    );
    assert_eq!(late["conflict"], 412);

    let requests = seen.lock().unwrap();
    let created: Value =
        serde_json::from_str(&requests.iter().find(|r| r.method == "POST").unwrap().body).unwrap();
    assert_eq!(created["due"], "2026-12-20T00:00:00.000Z");
    assert_eq!(created["notes"], "Bags");
    let patches: Vec<_> = requests.iter().filter(|r| r.method == "PATCH").collect();
    assert_eq!(patches.len(), 1, "a conflict writes nothing");
    assert!(patches[0]
        .headers
        .to_ascii_lowercase()
        .contains("if-match: \"e1\""));
    assert_eq!(
        serde_json::from_str::<Value>(&patches[0].body).unwrap(),
        json!({"status":"completed"})
    );
}

#[test]
fn a_missing_permission_is_told_and_says_the_edit_is_kept() {
    let (url, seen) = http(|_| {
        (
            403,
            json!({"error":{"errors":[{"reason":"insufficientPermissions"}]}}).to_string(),
        )
    });
    let refused = run(
        &account(&url),
        "organizer",
        json!({"kind":"tasks","listId":"l1","body":{"title":"Pack"}}),
    )
    .unwrap_err();
    let told = failure(refused.as_ref());
    assert_eq!(told["status"], 403);
    assert!(refused.to_string().contains("Sync Google Tasks"));
    assert!(refused.to_string().contains("kept on this computer"));
    let asked = seen.lock().unwrap().len();
    // Without the scope Google is not even asked.
    let mut config = account(&url);
    config["oauth"]["scope"] = json!("openid https://mail.google.com/");
    assert!(run(&config, "list-organizer", json!({"kind":"tasks"})).is_err());
    assert_eq!(seen.lock().unwrap().len(), asked);
}

#[test]
fn a_create_without_an_answer_is_looked_for_before_it_is_sent_again() {
    let (url, _) = http(|_| {
        (
            200,
            json!({"items":[{"id":"t9","title":"Pack","updated":NOW,"status":"needsAction"},
                {"id":"t1","title":"Pack","updated":"2020-01-01T00:00:00.000Z","status":"needsAction"}]})
            .to_string(),
        )
    });
    let since = chrono::DateTime::parse_from_rfc3339(NOW)
        .unwrap()
        .timestamp()
        - 60;
    let found = one(
        &account(&url),
        json!({"kind":"tasks","listId":"l1","probe":true,"since":since,"body":{"title":"Pack"}}),
    );
    assert_eq!(found["item"]["id"], "gtask:t9", "{found}");
}

#[test]
fn steps_are_never_written_under_a_task_that_was_deleted() {
    // Google answers for a deleted task as for any other.
    let (url, seen) = http(|r| {
        if r.path.contains("/tasks/t1") {
            return (
                200,
                json!({"id":"t1","etag":"\"e1\"","title":"Pack","status":"needsAction","deleted":true})
                    .to_string(),
            );
        }
        (200, json!({"id":"s1","items":[]}).to_string())
    });
    let answer = one(
        &account(&url),
        json!({"kind":"tasks","id":"gtask:t1","listId":"l1","base":{"steps":[]},
            "body":{"steps":[{"title":"Shoes","done":false}]}}),
    );
    assert_eq!(answer["conflict"], 404, "{answer}");
    assert!(seen.lock().unwrap().iter().all(|r| r.method == "GET"));
}

#[test]
fn a_list_that_never_ends_is_an_error_and_not_a_short_list() {
    // The pages go round in a circle, or simply go on.
    for circle in [true, false] {
        let (url, _) = http(move |r| {
            if r.path.starts_with("/tasks/v1/users/@me/lists") {
                return (
                    200,
                    json!({"items":[{"id":"l1","title":"Home"}]}).to_string(),
                );
            }
            let page = r
                .path
                .split_once("pageToken=p")
                .map_or(0, |(_, n)| n.split('&').next().unwrap().parse().unwrap());
            let next: u32 = if circle { (page + 1) % 3 } else { page + 1 };
            (
                200,
                json!({"nextPageToken":format!("p{next}"),"items":[{"id":format!("t{page}"),"title":"Pack","status":"needsAction"}]})
                    .to_string(),
            )
        });
        let refused = run(&account(&url), "list-organizer", json!({"kind":"tasks"})).unwrap_err();
        assert!(refused.to_string().contains("only part"), "{refused}");
        assert_eq!(failure(refused.as_ref())["status"], 502);
    }
}
