//! Mailboxes mounted beside the account's own: whose folders, cursors, moves
//! and permissions each request is about.
use super::*;

const SHARED: &str = "User.Read Mail.ReadWrite Mail.Send Mail.ReadWrite.Shared Mail.Send.Shared";

pub(super) fn mounted(url: &str) -> Value {
    let mut config = outlook(url, url);
    config["email"] = json!("me@example.test");
    config["homeId"] = json!("fixture.organization");
    config["categoryConsentMissing"] = json!(true);
    config["oauth"]["scope"] = json!(SHARED);
    config["sharedMailboxes"] = json!({"m1":"sales@example.test","m2":"help@example.test"});
    config
}
/// A mailbox server. The handler gets the method, the path without its query
/// and `/v1.0`, the query, the body and the server's own URL.
pub(super) fn server(
    handler: impl Fn(&str, &str, &str, &Value, &str) -> (u16, Value) + Send + Sync + 'static,
) -> (String, Arc<Mutex<Vec<Request>>>) {
    let base = Arc::new(Mutex::new(String::new()));
    let known = base.clone();
    let (url, log) = http(move |r| {
        let (path, query) = r.path.split_once('?').unwrap_or((&r.path, ""));
        let body = serde_json::from_str(&r.body).unwrap_or(Value::Null);
        let base = known.lock().unwrap().clone();
        let path = path.strip_prefix("/v1.0").unwrap_or(path);
        let (status, answer) = handler(&r.method, path, query, &body, &base);
        (
            status,
            if answer.is_null() {
                String::new()
            } else {
                answer.to_string()
            },
        )
    });
    *base.lock().unwrap() = url.clone();
    (url, log)
}
pub(super) fn missing() -> (u16, Value) {
    (404, json!({"error":{"code":"ErrorItemNotFound"}}))
}
/// Every mailbox has one Inbox, named alike, that holds one message, named alike.
fn alike(path: &str, base: &str) -> (u16, Value) {
    let (mailbox, rest) = path.split_at(path.find("/mailFolders").unwrap_or(path.len()));
    match rest {
        "/mailFolders/inbox" => (200, json!({"id":"inbox","displayName":"Inbox"})),
        "/mailFolders" => (200, json!({"value":[{"id":"inbox","displayName":"Inbox"}]})),
        "/mailFolders/inbox/messages/delta" => (
            200,
            json!({"value":[{"id":"same","subject":mailbox,"conversationId":"talk"}],
                "@odata.deltaLink":format!("{base}/v1.0{mailbox}/mailFolders/inbox/messages/delta?$deltatoken=1")}),
        ),
        _ => missing(),
    }
}
fn sync(config: Value, cursors: Value) -> Vec<Value> {
    let (events, result) = run_with(json!({"op":"sync","config":config,"cursors":cursors}), &[]);
    result.unwrap();
    events
}
fn messages(events: &[Value]) -> Vec<&Value> {
    events.iter().filter_map(|e| e.get("message")).collect()
}
fn paths(log: &Arc<Mutex<Vec<Request>>>) -> Vec<String> {
    log.lock()
        .unwrap()
        .iter()
        .map(|r| format!("{} {}", r.method, r.path))
        .collect()
}

#[test]
fn same_remote_ids_across_three_owners_are_isolated() {
    let (url, _) = server(|_, path, _, _, base| alike(path, base));
    let events = sync(mounted(&url), json!({}));
    let found: Vec<_> = messages(&events)
        .iter()
        .map(|m| {
            (
                val(m, "/remote"),
                val(m, "/folder"),
                val(m, "/conversationId"),
                val(m, "/subject"),
            )
        })
        .collect();
    let row = |prefix: &str, mailbox: &str| {
        (
            format!("{prefix}same"),
            format!("{prefix}inbox"),
            format!("{prefix}talk"),
            mailbox.to_owned(),
        )
    };
    assert_eq!(
        found,
        [
            row("", "/me"),
            row("v1:shared:m1:", "/users/sales%40example.test"),
            row("v1:shared:m2:", "/users/help%40example.test"),
        ]
    );
    // Kept side by side, and a change to one leaves the others alone.
    let dir = tempfile::tempdir().unwrap();
    let s = crate::store::Store::open(dir.path()).unwrap();
    s.save_config(
        "a",
        &json!({"id":"a","provider":"outlook","email":"me@example.test","folders":[]}),
    )
    .unwrap();
    for m in messages(&events) {
        s.merge_remote("a", &val(m, "/remote"), m, &[]).unwrap();
    }
    let id = |remote: &str| s.remote_id("a", remote).unwrap().unwrap();
    s.mail_action("a", &id("v1:shared:m1:same"), json!({"type":"mark read"}))
        .unwrap();
    assert_eq!(
        s.record("a", "Mail", &id("v1:shared:m1:same")).unwrap()["isRead"],
        true
    );
    for other in ["same", "v1:shared:m2:same"] {
        assert_ne!(
            s.record("a", "Mail", &id(other)).unwrap()["isRead"],
            true,
            "{other}"
        );
    }
}

#[test]
fn shared_tree_follows_every_next_link() {
    let (url, _) = server(|_, path, query, _, base| {
        let users = "/users/sales%40example.test/mailFolders";
        match path.strip_prefix(users) {
            Some("/inbox") => (200, json!({"id":"inbox","displayName":"Inbox"})),
            Some("") if query.contains("page=2") => (
                200,
                json!({"value":[{"id":"b","displayName":"Second page","childFolderCount":1}]}),
            ),
            Some("") => (
                200,
                json!({"value":[{"id":"inbox","displayName":"Inbox"}],"@odata.nextLink":format!("{base}/v1.0{users}?page=2")}),
            ),
            Some("/b/childFolders") if query.contains("page=2") => {
                (200, json!({"value":[{"id":"d","displayName":"Last"}]}))
            }
            Some("/b/childFolders") => (
                200,
                json!({"value":[{"id":"c","displayName":"First"}],"@odata.nextLink":format!("{base}/v1.0{users}/b/childFolders?page=2")}),
            ),
            _ => missing(),
        }
    });
    let (events, result) = run_with(
        json!({"op":"shared-folders","mailbox":"m1","config":mounted(&url)}),
        &[],
    );
    result.unwrap();
    let folders = events[0]["sharedFolders"].as_array().unwrap();
    let names: Vec<_> = folders
        .iter()
        .map(|f| (val(f, "/id"), val(f, "/name")))
        .collect();
    let row = |id: &str, name: &str| (format!("v1:shared:m1:{id}"), name.to_owned());
    assert_eq!(
        names,
        [
            row("inbox", "Inbox"),
            row("b", "Second page"),
            row("c", "Second page / First"),
            row("d", "Second page / Last")
        ]
    );
}

#[test]
fn shared_delta_resumes_after_restart() {
    let (url, log) = server(|_, path, _, _, base| alike(path, base));
    let events = sync(mounted(&url), json!({}));
    let mut cursors = json!({});
    for e in events.iter().filter(|e| e["cursor"].is_string()) {
        cursors[val(e, "/cursor")] = e["value"].clone();
    }
    assert!(cursors["v1:shared:m1:inbox"]
        .as_str()
        .unwrap()
        .contains("/users/sales%40example.test/"));
    log.lock().unwrap().clear();
    let events = sync(mounted(&url), cursors);
    let deltas: Vec<_> = paths(&log)
        .into_iter()
        .filter(|p| p.contains("/messages/delta"))
        .collect();
    assert_eq!(deltas.len(), 3);
    assert!(
        deltas
            .iter()
            .all(|p| p.contains("deltatoken=1") && !p.contains("select")),
        "{deltas:?}"
    );
    // A round that resumes proves nothing gone, so nothing is pruned.
    assert!(!events.iter().any(|e| e["end"].is_string()));
}

#[test]
fn expired_shared_cursor_resets_only_one_folder() {
    let (url, log) = server(|_, path, query, _, base| {
        if path.starts_with("/users/sales%40example.test/mailFolders/inbox/messages/delta")
            && query.contains("deltatoken=old")
        {
            return (410, json!({"error":{"code":"syncStateNotFound"}}));
        }
        alike(path, base)
    });
    let cursor = |mailbox: &str, token: &str| {
        json!(format!(
            "{url}/v1.0{mailbox}/mailFolders/inbox/messages/delta?$deltatoken={token}"
        ))
    };
    let events = sync(
        mounted(&url),
        json!({"inbox":cursor("/me", "1"),
            "v1:shared:m1:inbox":cursor("/users/sales%40example.test", "old"),
            "v1:shared:m2:inbox":cursor("/users/help%40example.test", "1")}),
    );
    let restarted: Vec<_> = events.iter().filter_map(|e| e["end"].as_str()).collect();
    assert_eq!(restarted, ["v1:shared:m1:inbox"]);
    let fresh = paths(&log)
        .into_iter()
        .filter(|p| p.contains("/messages/delta") && p.contains("select"))
        .count();
    assert_eq!(fresh, 1);
}

#[test]
fn shared_delta_denied_uses_owner_scoped_listing() {
    let (url, log) = server(|_, path, _, _, base| match path {
        "/users/sales%40example.test/mailFolders/inbox/messages/delta" => {
            (403, json!({"error":{"code":"ErrorAccessDenied"}}))
        }
        "/users/sales%40example.test/mailFolders/inbox/messages" => (
            200,
            json!({"value":[{"id":"listed","subject":"From the list"}]}),
        ),
        _ => alike(path, base),
    });
    let events = sync(mounted(&url), json!({}));
    let listed = messages(&events)
        .into_iter()
        .find(|m| m["subject"] == "From the list")
        .unwrap();
    assert_eq!(listed["remote"], "v1:shared:m1:listed");
    assert_eq!(listed["folder"], "v1:shared:m1:inbox");
    // A plain list can't tell what is gone, and never reads the user's own mail instead.
    assert!(!events.iter().any(|e| e["end"] == "v1:shared:m1:inbox"));
    assert!(!paths(&log)
        .iter()
        .any(|p| p.starts_with("GET /v1.0/me/mailFolders/inbox/messages?")));
    assert!(events
        .iter()
        .any(|e| e["mailbox"] == "m1" && e["mailboxStatus"] == "connected"));
}

#[test]
fn shared_archive_delete_move_use_owner_roles() {
    let (url, log) = server(|method, path, _, _, _| match (method, path) {
        ("GET", p) if p.ends_with("/messages/m") => {
            (200, json!({"id":"m","parentFolderId":"inbox"}))
        }
        ("POST", p) if p.ends_with("/messages/m/move") => {
            (201, json!({"id":"m","parentFolderId":"there"}))
        }
        _ => missing(),
    });
    let job = |to: &str| json!({"remote":"v1:shared:m1:m","action":{"type":"move","value":to}});
    let (events, result) = run_with(
        json!({"op":"queue","config":mounted(&url)}),
        &[
            job("v1:shared:m1:archive-id"),
            job("v1:shared:m1:trash-id"),
            job("v1:shared:m1:projects"),
            // Another mailbox's folder, and the user's own.
            job("v1:shared:m2:archive-id"),
            job("own-archive"),
            Value::Null,
        ],
    );
    result.unwrap();
    // It says it is ready, answers each job in turn, and says it is done.
    assert_eq!(events.len(), 7, "{events:?}");
    assert_eq!(events[0]["ready"], true);
    assert_eq!(events[6]["ok"], true);
    assert!(
        events[1..4].iter().all(|e| e["error"].is_null()),
        "{events:?}"
    );
    assert!(
        events[4..6].iter().all(|e| e["error"].is_string()),
        "{events:?}"
    );
    let log = log.lock().unwrap();
    let moves: Vec<_> = log.iter().filter(|r| r.method == "POST").collect();
    let targets: Vec<_> = moves
        .iter()
        .map(|r| val(&serde_json::from_str(&r.body).unwrap(), "/destinationId"))
        .collect();
    assert_eq!(targets, ["archive-id", "trash-id", "projects"]);
    assert!(moves
        .iter()
        .all(|r| r.path == "/v1.0/users/sales%40example.test/messages/m/move"));
    assert!(
        !log.iter().any(|r| r.path.contains("/me/")),
        "nothing touches the user's own mail"
    );
}

#[test]
fn a_mailbox_that_is_closed_to_the_user_says_so_and_the_rest_sync() {
    let denied = |_: &str, path: &str, _: &str, _: &Value, base: &str| {
        if path.starts_with("/users/sales%40example.test") {
            return (403, json!({"error":{"code":"ErrorAccessDenied"}}));
        }
        alike(path, base)
    };
    let (url, _) = server(denied);
    let status = |config: Value| {
        let events = sync(config, json!({}));
        assert!(!events
            .iter()
            .any(|e| e["mailbox"] == "m1" && e["sharedFolders"].is_array()));
        assert_eq!(messages(&events).len(), 2);
        let of = |m: &str| {
            events
                .iter()
                .find(|e| e["mailbox"] == m && e["mailboxStatus"].is_string())
                .unwrap()["mailboxStatus"]
                .clone()
        };
        assert_eq!(of("m2"), "connected");
        of("m1")
    };
    assert_eq!(status(mounted(&url)), "revoked");
    let mut unasked = mounted(&url);
    unasked["oauth"]["scope"] = json!("Mail.ReadWrite Mail.Send");
    assert_eq!(status(unasked), "needsConsent");
}

#[test]
fn incremental_consent_preserves_readwrite_when_adding_send_scope() {
    let (url, log) = http(|r| {
        if r.path.ends_with("/token") {
            return (400, json!({"error":"invalid_client"}).to_string());
        }
        (404, "{}".into())
    });
    // A token for the send permission, on an account that has a mounted mailbox.
    let mut config = mounted(&url);
    config["oauth"]["scope"] = json!("https://graph.microsoft.com/Mail.ReadWrite https://graph.microsoft.com/Mail.ReadWrite.Shared");
    config["oauth"]["refreshToken"] = json!("r");
    let env = Env::for_tests(&json!({"config":config}));
    assert!(oauth::exchange_access(&config, &env, "Mail.Send.Shared").is_err());
    let asked = |log: &Arc<Mutex<Vec<Request>>>| {
        let body = log.lock().unwrap().last().unwrap().body.replace('+', " ");
        percent_encoding::percent_decode_str(&body)
            .decode_utf8_lossy()
            .into_owned()
    };
    let first = asked(&log);
    assert!(
        first.contains("Mail.ReadWrite.Shared") && first.contains("Mail.Send.Shared"),
        "{first}"
    );
    // The next ordinary renewal keeps what was granted, and asks for nothing new.
    assert!(oauth::access(&config, &env).is_err());
    let next = asked(&log);
    assert!(next.contains("Mail.ReadWrite.Shared"), "{next}");
    assert!(!next.contains("Mail.Send.Shared"), "{next}");
}
