//! The folder pane's commands against each provider: Microsoft Graph
//! mailFolders, IMAP RENAME/DELETE/CREATE (Gmail labels nest the same way)
//! and Proton Bridge's folders. Native Proton is in `proton/tests.rs`.
use super::*;

/// A Graph mailbox with Inbox and Deleted Items; every write answers OK.
fn graph() -> (String, Arc<Mutex<Vec<Request>>>) {
    http(|r| {
        let path = r.path.split('?').next().unwrap_or_default();
        let body = match (r.method.as_str(), path) {
            ("GET", "/v1.0/me/mailFolders/inbox") => json!({"id":"in","displayName":"Inbox"}),
            ("GET", "/v1.0/me/mailFolders/deleteditems") => json!({"id":"del","displayName":"Deleted Items"}),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.ends_with("/messages") && !p.contains("childFolders") => {
                return (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string());
            }
            ("GET", "/v1.0/me/mailFolders") => json!({"value":[
                {"id":"in","displayName":"Inbox","childFolderCount":0},
                {"id":"del","displayName":"Deleted Items","childFolderCount":0},
                {"id":"p","displayName":"Projects","childFolderCount":0}]}),
            ("GET", "/v1.0/me/mailFolders/recoverableitemsdeletions/messages") => {
                json!({"value":[
                    {"id":"gone-1","subject":"Old","receivedDateTime":"2026-11-01T09:00:00Z","from":{"emailAddress":{"name":"Ann","address":"ann@x.test"}}},
                    {"id":"gone-2","subject":"New","receivedDateTime":"2026-12-01T09:00:00Z","from":{"emailAddress":{"name":"Bob","address":"bob@x.test"}}}]})
            }
            _ => json!({}),
        };
        (200, body.to_string())
    })
}
fn writes(log: &Arc<Mutex<Vec<Request>>>) -> Vec<(String, String, String)> {
    log.lock()
        .unwrap()
        .iter()
        .filter(|r| r.method != "GET")
        .map(|r| (r.method.clone(), r.path.clone(), r.body.clone()))
        .collect()
}

#[test]
fn graph_folder_commands_use_mail_folders() {
    let cases = [
        (json!({"op":"folder","name":"Q1","parent":"p"}), "POST", "/v1.0/me/mailFolders/p/childFolders", r#""displayName":"Q1""#),
        (json!({"op":"folder-rename","id":"p","name":"Work"}), "PATCH", "/v1.0/me/mailFolders/p", r#""displayName":"Work""#),
        // Outlook moves a deleted folder into Deleted Items.
        (json!({"op":"folder-delete","id":"p"}), "POST", "/v1.0/me/mailFolders/p/move", r#""destinationId":"deleteditems""#),
        // One already in Deleted Items goes for good.
        (json!({"op":"folder-delete","id":"p","permanent":true}), "DELETE", "/v1.0/me/mailFolders/p", ""),
        (json!({"op":"folder-move","id":"p","parent":"in"}), "POST", "/v1.0/me/mailFolders/p/move", r#""destinationId":"in""#),
        (json!({"op":"folder-move","id":"p","parent":""}), "POST", "/v1.0/me/mailFolders/p/move", r#""destinationId":"msgfolderroot""#),
        (json!({"op":"folder-copy","id":"p","parent":"in"}), "POST", "/v1.0/me/mailFolders/p/copy", r#""destinationId":"in""#),
    ];
    for (mut req, method, path, body) in cases {
        let (url, log) = graph();
        req["config"] = outlook(&url, &url);
        let (events, result) = run_with(req.clone(), &[]);
        result.unwrap_or_else(|e| panic!("{req}: {e}"));
        let w = writes(&log);
        assert_eq!(w.len(), 1, "{req}: {w:?}");
        assert_eq!((w[0].0.as_str(), w[0].1.as_str()), (method, path), "{req}");
        assert!(w[0].2.contains(body), "{req}: {}", w[0].2);
        // The folders come back listed again, for the pane.
        assert!(events.last().unwrap()["folders"].as_array().is_some_and(|f| f.len() == 3), "{events:?}");
    }
}

#[test]
fn graph_recovers_the_picked_deleted_items_into_deleted_items() {
    let (url, log) = graph();
    // The list to pick from, newest first.
    let (events, result) = run_with(json!({"op":"recover-list","config":outlook(&url, &url)}), &[]);
    result.unwrap();
    let items = events.last().unwrap()["items"].clone();
    assert_eq!(items[0], json!({"id":"gone-2","subject":"New","from":"Bob","address":"bob@x.test","received":"2026-12-01T09:00:00Z"}));
    assert_eq!(items[1]["id"], "gone-1");
    assert!(writes(&log).is_empty(), "listing changes nothing");
    // Only the picked item, and only one still recoverable, is restored;
    // missing requested IDs are explicitly reported in failed / failedIds.
    let (events, result) = run_with(json!({"op":"recover-deleted","ids":["gone-2","made-up"],"config":outlook(&url, &url)}), &[]);
    result.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last["recovered"], 1);
    assert_eq!(last["recoveredIds"], json!(["gone-2"]));
    assert_eq!(last["failed"].as_array().unwrap().len(), 1);
    assert_eq!(last["failedIds"], json!(["made-up"]));
    assert_eq!(last["failed"][0]["missing"], true);
    let w = writes(&log);
    assert_eq!(w.iter().map(|r| r.1.as_str()).collect::<Vec<_>>(), ["/v1.0/me/messages/gone-2/move"]);
    assert!(w.iter().all(|r| r.2.contains("deleteditems")));
}

fn imap_server(listed: &[&str], gmail: bool) -> (Value, Arc<Mutex<ImapState>>) {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        listed: listed.iter().map(|l| l.to_string()).collect(),
        gmail_extension: gmail,
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let mut config = proton(&cert, port, 1);
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    (config, state)
}
fn folder_commands(state: &Arc<Mutex<ImapState>>) -> Vec<String> {
    state
        .lock()
        .unwrap()
        .commands
        .iter()
        .filter(|c| ["RENAME", "DELETE", "CREATE", "UID COPY"].iter().any(|k| c.starts_with(k)) || c.starts_with("UID COPY"))
        .map(|c| c.trim().to_owned())
        .collect()
}

#[test]
fn imap_folder_commands_rename_delete_create_move_and_copy() {
    let listed = [
        r#"(\HasChildren) "/" "Projects""#,
        r#"(\HasNoChildren) "/" "Projects/2026""#,
        r#"(\HasChildren) "/" "Clients""#,
        r#"(\HasNoChildren) "/" "Clients/Acme""#,
        r#"(\HasNoChildren \Trash) "/" "Trash""#,
    ];
    let run_op = |req: Value| {
        let (config, state) = imap_server(&listed, false);
        let mut req = req;
        req["config"] = config;
        let (events, result) = run_with(req.clone(), &[]);
        result.unwrap_or_else(|e| panic!("{req}: {e}"));
        assert!(events.last().unwrap()["folders"].is_array());
        folder_commands(&state)
    };
    assert_eq!(run_op(json!({"op":"folder","name":"Q1","parent":"Projects"})), [r#"CREATE "Projects/Q1""#]);
    assert_eq!(run_op(json!({"op":"folder-rename","id":"Projects/2026","name":"Year"})), [r#"RENAME "Projects/2026" "Projects/Year""#]);
    // The folders under a deleted folder go first.
    assert_eq!(
        run_op(json!({"op":"folder-delete","id":"Projects","permanent":true})),
        [r#"DELETE "Projects/2026""#, r#"DELETE "Projects""#]
    );
    // Deleted, not for good: the folder and all it holds go into Trash,
    // as Outlook moves them into Deleted Items.
    assert_eq!(run_op(json!({"op":"folder-delete","id":"Projects","trash":"Trash"})), [r#"RENAME "Projects" "Trash/Projects""#]);
    let (config, _) = imap_server(&listed, false);
    let (_, result) = run_with(json!({"op":"folder-delete","id":"Projects","config":config}), &[]);
    assert!(result.is_err(), "a delete that would lose mail needs a Trash folder or a clear choice");
    assert_eq!(run_op(json!({"op":"folder-move","id":"Clients","parent":"Projects"})), [r#"RENAME "Clients" "Projects/Clients""#]);
    assert_eq!(run_op(json!({"op":"folder-move","id":"Projects/2026","parent":""})), [r#"RENAME "Projects/2026" "2026""#]);
    let copied = run_op(json!({"op":"folder-copy","id":"Clients","parent":"Projects"}));
    // The whole tree is copied, parents first.
    let created: Vec<&String> = copied.iter().filter(|c| c.starts_with("CREATE")).collect();
    assert_eq!(created, [r#"CREATE "Projects/Clients""#, r#"CREATE "Projects/Clients/Acme""#]);
    // A folder never goes inside itself.
    let (config, _) = imap_server(&listed, false);
    let (_, result) = run_with(json!({"op":"folder-move","id":"Projects","parent":"Projects/2026","config":config}), &[]);
    assert!(result.is_err());
}

#[test]
fn gmail_labels_nest_rename_and_delete_by_name() {
    let listed = [r#"(\HasChildren) "/" "Work""#, r#"(\HasNoChildren) "/" "Work/Clients""#];
    let (mut config, state) = imap_server(&listed, true);
    config["email"] = json!("me@gmail.com");
    let (_, result) = run_with(json!({"op":"folder-rename","id":"Work","name":"Job","config":config.clone()}), &[]);
    result.unwrap();
    let (_, result) = run_with(json!({"op":"folder","name":"Leads","parent":"Work","config":config.clone()}), &[]);
    result.unwrap();
    assert_eq!(folder_commands(&state), [r#"RENAME "Work" "Job""#, r#"CREATE "Work/Leads""#]);
}

#[test]
fn proton_bridge_folders_stay_under_folders() {
    let listed = [r#"(\HasNoChildren) "/" "Folders/Trips""#, r#"(\HasNoChildren) "/" "Folders/Home""#];
    let (mut config, state) = imap_server(&listed, false);
    config["provider"] = json!("proton");
    let (_, result) = run_with(json!({"op":"folder-move","id":"Folders/Trips","parent":"Folders/Home","config":config.clone()}), &[]);
    result.unwrap();
    let (_, result) = run_with(json!({"op":"folder-move","id":"Folders/Home/Trips","parent":"","config":config.clone()}), &[]);
    result.unwrap();
    assert_eq!(
        folder_commands(&state),
        [r#"RENAME "Folders/Trips" "Folders/Home/Trips""#, r#"RENAME "Folders/Home/Trips" "Folders/Trips""#]
    );
    // Recovering deleted items is Microsoft's alone.
    let (_, result) = run_with(json!({"op":"recover-deleted","config":config}), &[]);
    assert!(result.unwrap_err().to_string().contains("Microsoft"));
}

#[test]
fn imap_create_reports_explicit_created_flag_and_alreadyexists_is_not_new() {
    let listed = [r#"(\HasNoChildren) "/" "Projects""#];
    // 1. Fresh CREATE emits created=true and authoritative createdId.
    let (config, _) = imap_server(&listed, false);
    let (events, result) = run_with(
        json!({"op":"folder","name":"Q1","parent":"Projects","config":config}),
        &[],
    );
    result.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last["created"], true);
    assert_eq!(last["createdId"], "Projects/Q1");

    // 2. ALREADYEXISTS emits created=false and NO createdId.
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        listed: listed.iter().map(|l| l.to_string()).collect(),
        create_reply: Some("NO [ALREADYEXISTS] Mailbox already exists".into()),
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state);
    let mut cfg = proton(&cert, port, 1);
    cfg["provider"] = json!("imap");
    cfg["testPinnedTls"] = json!(true);
    let (events, result) = run_with(
        json!({"op":"folder","name":"Q1","parent":"Projects","config":cfg}),
        &[],
    );
    result.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last["created"], false);
    assert!(last["createdId"].is_null());
}

#[test]
fn imap_and_graph_fail_closed_on_incomplete_list_and_if_empty_delete() {
    // 1. IMAP malformed LIST line fails closed on folder-delete (no DELETE sent).
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        listed: vec![
            r#"(\HasNoChildren) "/" "Projects""#.into(),
            "MALFORMED_UNPARSABLE_LINE".into(),
        ],
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let mut cfg = proton(&cert, port, 1);
    cfg["provider"] = json!("imap");
    cfg["testPinnedTls"] = json!(true);
    let (_, res) = run_with(
        json!({"op":"folder-delete","id":"Projects","permanent":true,"config":cfg}),
        &[],
    );
    assert!(res.is_err(), "malformed LIST must fail closed");
    assert!(
        folder_commands(&state).is_empty(),
        "no DELETE may be issued after incomplete LIST: {:?}",
        folder_commands(&state)
    );

    // 2. IMAP ifEmpty with subfolder refuses and sends no DELETE.
    let (cfg, state) = imap_server(
        &[
            r#"(\HasChildren) "/" "Projects""#,
            r#"(\HasNoChildren) "/" "Projects/Child""#,
        ],
        false,
    );
    let (_, res) = run_with(
        json!({"op":"folder-delete","id":"Projects","permanent":true,"ifEmpty":true,"config":cfg}),
        &[],
    );
    assert!(res.is_err());
    assert!(folder_commands(&state).is_empty());

    // 3. IMAP ifEmpty on an empty folder STILL fails closed (TOCTOU protection) and sends no DELETE.
    let (cfg, state) = imap_server(&[r#"(\HasNoChildren) "/" "EmptyBox""#], false);
    let (_, res) = run_with(
        json!({"op":"folder-delete","id":"EmptyBox","permanent":true,"ifEmpty":true,"config":cfg}),
        &[],
    );
    assert!(res.is_err(), "IMAP ifEmpty must fail closed against TOCTOU");
    assert!(folder_commands(&state).is_empty());

    // 4. Graph ifEmpty fails closed and sends no DELETE.
    let (url, log) = graph();
    let (_, res) = run_with(
        json!({"op":"folder-delete","id":"p","permanent":true,"ifEmpty":true,"config":outlook(&url, &url)}),
        &[],
    );
    assert!(res.is_err(), "Graph ifEmpty must fail closed against TOCTOU");
    assert!(
        writes(&log).is_empty(),
        "Graph ifEmpty must never issue DELETE: {:?}",
        writes(&log)
    );
}

#[test]
fn imap_rename_and_move_emit_authoritative_rename_metadata() {
    let listed = [
        r#"(\HasChildren) "/" "Projects""#,
        r#"(\HasNoChildren) "/" "Projects/2026""#,
        r#"(\HasNoChildren) "/" "Clients""#,
    ];
    let (cfg, _) = imap_server(&listed, false);
    let (events, res) = run_with(
        json!({"op":"folder-rename","id":"Projects","name":"Work","config":cfg}),
        &[],
    );
    res.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last["renamedFrom"], "Projects");
    assert_eq!(last["renamedTo"], "Work");
    assert_eq!(last["delimiter"], "/");
}

#[test]
fn graph_recover_deleted_reports_per_item_partial_outcomes() {
    let (url, log) = http(|r| {
        let path = r.path.split('?').next().unwrap_or_default();
        match (r.method.as_str(), path) {
            ("GET", "/v1.0/me/mailFolders/recoverableitemsdeletions/messages") => (
                200,
                json!({"value":[
                    {"id":"gone-1","subject":"First","receivedDateTime":"2026-11-01T09:00:00Z","from":{"emailAddress":{"name":"Ann","address":"ann@x.test"}}},
                    {"id":"gone-2","subject":"Second","receivedDateTime":"2026-12-01T09:00:00Z","from":{"emailAddress":{"name":"Bob","address":"bob@x.test"}}}
                ]})
                .to_string(),
            ),
            ("POST", "/v1.0/me/messages/gone-1/move") => (200, json!({"id":"restored-1"}).to_string()),
            ("POST", "/v1.0/me/messages/gone-2/move") => (
                500,
                json!({"error":{"code":"ErrorInternalServerError","message":"transient"}}).to_string(),
            ),
            _ => (200, json!({}).to_string()),
        }
    });
    let (events, res) = run_with(
        json!({"op":"recover-deleted","ids":["gone-1","gone-2"],"config":outlook(&url, &url)}),
        &[],
    );
    res.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last["recovered"], 1);
    assert_eq!(last["recoveredIds"], json!(["gone-1"]));
    assert_eq!(last["failedIds"], json!(["gone-2"]));
    assert_eq!(last["failed"].as_array().unwrap().len(), 1);
    assert_eq!(last["failed"][0]["subject"], "Second");
    assert_eq!(writes(&log).len(), 2);
}

#[test]
fn copying_messages_names_each_copy_and_passes_over_the_ones_gone() {
    let listed = [r#"(\HasNoChildren) "/" "Projects""#];
    let here = imap::remote_key("INBOX", 42, 7);
    let gone = imap::remote_key("INBOX", 41, 7);
    for (gmail, copies) in [(false, json!([{"remote":imap::remote_key("Projects", 99, 107)}])), (true, json!([{}]))] {
        let (config, _) = imap_server(&listed, gmail);
        let (events, result) = run_with(json!({"op":"copy-message","remotes":[gone, here],"destination":"Projects","config":config}), &[]);
        result.unwrap();
        // On Gmail a copy is a label of the same message, so it has no name of its own.
        assert_eq!(events.last().unwrap()["copied"], copies, "gmail {gmail}");
        assert!(events.last().unwrap()["stopped"].is_null());
    }
    let (config, _) = imap_server(&listed, false);
    // All of them gone is no failure: there may be more to copy after these.
    let (events, result) = run_with(json!({"op":"copy-message","remotes":[gone],"destination":"Projects","config":config}), &[]);
    result.unwrap();
    let last = events.last().unwrap();
    assert_eq!((&last["copied"], &last["tried"], &last["stopped"]), (&json!([]), &json!(1), &Value::Null));
    assert!(last["gone"].as_str().is_some_and(|why| !why.is_empty()), "{last}");
}

#[test]
fn a_copy_that_stops_part_way_says_what_was_copied() {
    let mut left = 2;
    let out = copy_each(&json!({"remotes":["1","2","3","4"]}), COPY_TURN, |remote| {
        left -= 1;
        if left < 0 { Err("The server closed the connection.".into()) } else { Ok(json!({"remote":format!("copy {remote}")})) }
    })
    .unwrap();
    assert_eq!(out["copied"], json!([{"remote":"copy 1"},{"remote":"copy 2"}]));
    assert_eq!(out["stopped"], "The server closed the connection.");
    assert!(copy_each(&json!({"remotes":["1"]}), COPY_TURN, |_| Err("Offline.".into())).is_err());
    // Out of time: the rest is left for the next call.
    let out = copy_each(&json!({"remotes":["1","2","3"]}), std::time::Duration::ZERO, |_| Ok(json!({}))).unwrap();
    assert_eq!((&out["tried"], &out["copied"], &out["stopped"]), (&json!(1), &json!([{}]), &Value::Null));
}
