//! Searches on servers made up here, with invented mail.
use super::*;
use crate::provider::fixtures::{cert, http, imap, ImapState, Request};
use crate::provider::imap::remote_key;
use std::sync::Arc;

const DATE: &str = "10-Dec-2026 08:00:00 +0000";

fn mail(folder: &str, uid: u32, subject: &str) -> (String, u32, Vec<u8>, String) {
    let raw = format!(
        "From: Ann <ann@example.test>\r\nSubject: {subject}\r\nMessage-ID: <m{uid}@example.test>\r\n\r\nWords about the harbour."
    );
    (folder.to_owned(), uid, raw.into_bytes(), DATE.to_owned())
}

/// An IMAP mailbox with nothing downloaded.
fn mailbox(state: ImapState) -> (tempfile::TempDir, Store, String, Arc<Mutex<ImapState>>) {
    let cert = cert();
    let state = Arc::new(Mutex::new(state));
    let port = imap(cert.server.clone(), state.clone());
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = s
        .connect_account(json!({
            "provider":"imap","email":"local@example.test","username":"local","password":"fixture",
            "imapHost":"127.0.0.1","imapPort":port,"imapTls":"STARTTLS",
            "smtpHost":"127.0.0.1","smtpPort":"1","smtpTls":"STARTTLS","certificate":cert.pem,"testPinnedTls":true,
            "folders":[{"id":"INBOX","name":"Inbox","role":"inbox"},{"id":"Archive","name":"Archive","role":"archive"}]
        }))
        .unwrap();
    (dir, s, a, state)
}

fn ask(s: &Store, account: &str, scope: &str, query: &str) -> (u64, Value) {
    let token = begin();
    let req = json!({"op":"server-search","token":token,"accounts":[account],"folder":"INBOX","label":false,"query":query,"scope":scope});
    let mut out = search(s, &req).unwrap();
    (token, out["found"][0].take())
}
fn remotes(found: &Value) -> Vec<String> {
    found["hits"].as_array().unwrap().iter().map(|hit| val(hit, "/remote")).collect()
}

#[test]
fn only_mail_not_on_this_computer_is_found_and_opening_it_keeps_it() {
    let (_dir, s, a, state) = mailbox(ImapState {
        extra: vec![mail("INBOX", 8, "Harbour plan"), mail("INBOX", 9, "Known"), mail("Archive", 3, "Harbour, older")],
        ..Default::default()
    });
    s.merge_remote(&a, &remote_key("INBOX", 42, 9), &json!({"folder":"INBOX","subject":"Known"}), &[]).unwrap();

    let (token, found) = ask(&s, &a, "", "harbour");
    assert_eq!(remotes(&found), [remote_key("INBOX", 42, 8)], "{found}");
    assert_eq!(found["hits"][0]["subject"], "Harbour plan");
    assert_eq!(found["hits"][0]["isRead"], false);
    assert!(s.remote_id(&a, &remote_key("INBOX", 42, 8)).unwrap().is_none(), "a search downloads nothing");
    assert_eq!(remotes(&ask(&s, &a, "All folders", "harbour").1).len(), 2);

    let open = json!({"op":"server-open","remote":remote_key("INBOX", 42, 8),"folder":"INBOX"});
    let id = val(&super::open(&s, &a, &open).unwrap(), "/opened");
    let stored = s.record(&a, "Mail", &id).unwrap();
    assert_eq!((&stored["subject"], &stored["folder"]), (&json!("Harbour plan"), &json!("INBOX")));
    assert_eq!(val(&super::open(&s, &a, &open).unwrap(), "/opened"), id, "once");
    look_again(&s).unwrap();
    assert_eq!(downloaded(token), [(a.clone(), remote_key("INBOX", 42, 8))]);
    stop(token);
    assert!(downloaded(token).is_empty());
    assert!(remotes(&ask(&s, &a, "", "harbour").1).is_empty());

    // Nothing was changed on the server, and the mail is still unread there.
    let server = state.lock().unwrap();
    assert!(server.stored.is_empty());
    assert!(server.commands.iter().all(|c| !c.contains("BODY[")), "{:?}", server.commands);
}

#[test]
fn a_sync_keeps_the_message_and_then_the_server_is_not_asked() {
    let (_dir, s, a, state) = mailbox(ImapState { extra: vec![mail("INBOX", 8, "Harbour plan")], ..Default::default() });
    let remote = remote_key("INBOX", 42, 8);
    let id = val(&super::open(&s, &a, &json!({"remote":remote,"folder":"INBOX"})).unwrap(), "/opened");
    assert!(!s.unfinished_folders(&a).unwrap().is_empty());
    execute(&s, &a, json!({"op":"sync"})).unwrap();
    assert_eq!(s.remote_id(&a, &remote).unwrap(), Some(id));
    assert_eq!(s.mail(&a, "INBOX", "", 0, false, false, &|| false).unwrap().len(), 2);
    assert_eq!(s.unfinished_folders(&a).unwrap(), Vec::<String>::new());
    state.lock().unwrap().commands.clear();
    assert!(remotes(&ask(&s, &a, "All folders", "harbour").1).is_empty());
    assert!(!state.lock().unwrap().commands.iter().any(|c| c.contains("TEXT")), "everything is here");
}

#[test]
fn a_folder_the_server_refuses_is_told_and_hides_no_other() {
    let (_dir, s, a, state) = mailbox(ImapState {
        extra: vec![mail("INBOX", 8, "Harbour plan")],
        refuse_open: vec!["Archive".into()],
        ..Default::default()
    });
    let (_, found) = ask(&s, &a, "All folders", "harbour");
    assert_eq!((remotes(&found).len(), &found["partly"]), (1, &json!(true)));
    state.lock().unwrap().refuse_open.push("INBOX".into());
    let (_, found) = ask(&s, &a, "All folders", "harbour");
    assert!(found["error"].as_str().is_some_and(|e| !e.is_empty()), "{found}");
    // A filter the server has no answer for is said, too.
    let (_, found) = ask(&s, &a, "", "harbour has:attachment");
    assert!(found["error"].as_str().unwrap().contains("attachment"), "{found}");
}

#[test]
fn no_connection_is_told_and_a_stopped_search_asks_nobody() {
    let (_dir, s, a, state) = mailbox(ImapState::default());
    let token = begin();
    stop(token);
    let req = json!({"token":token,"accounts":[a],"folder":"INBOX","query":"harbour","scope":""});
    assert_eq!(search(&s, &req).unwrap(), json!({"token":token}));
    assert!(state.lock().unwrap().commands.is_empty());

    let mut config = s.config(&a).unwrap();
    config["imapPort"] = json!(1);
    s.save_config(&a, &config).unwrap();
    let (_, found) = ask(&s, &a, "", "harbour");
    assert_eq!(found["offline"], true, "{found}");
    assert!(!val(&found, "/error").is_empty());
}

#[test]
fn microsoft_is_searched_in_the_folder_and_opens_one_message() {
    let item = |id: &str, subject: &str, read: bool| {
        json!({"id":id,"parentFolderId":"in","subject":subject,"isRead":read,"receivedDateTime":"2026-02-01T09:00:00Z",
            "from":{"emailAddress":{"name":"Ann","address":"ann@example.test"}},"categories":[],"flag":{"flagStatus":"notFlagged"}})
    };
    let (base, log) = http(move |r: &Request| match r.path.split('?').next().unwrap_or_default() {
        "/v1.0/me/mailFolders/in/messages" => (
            200,
            json!({"value":[item("new", "Harbour plan", false), item("old", "Harbour, known", false), item("read", "Harbour, read", true)]})
                .to_string(),
        ),
        "/v1.0/me/messages/new" => {
            let mut whole = item("new", "Harbour plan", false);
            whole["body"] = json!({"contentType":"html","content":"<p>Words about the harbour.</p>"});
            (200, whole.to_string())
        }
        _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
    });
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    let a = s
        .connect_account(json!({
            "provider":"outlook","email":"me@example.test","homeId":"u.9188040d-6c67-4c5b-b112-36a304b66dad",
            "oauth":{"accessToken":"made-up","expiresAt":Utc::now().timestamp() + 3600,"refreshToken":"r"},
            "folders":[{"id":"in","name":"Inbox","role":"inbox"}],
            "testEnv":{"graph":format!("{base}/v1.0"),"authority":base}
        }))
        .unwrap();
    s.merge_remote(&a, "old", &json!({"folder":"in","subject":"Harbour, known"}), &[]).unwrap();
    let token = begin();
    let req = json!({"token":token,"accounts":[a],"folder":"in","label":false,"query":"harbour is:unread","scope":""});
    let out = search(&s, &req).unwrap();
    stop(token);
    let found = &out["found"][0];
    assert_eq!(remotes(found), ["new"], "{found}");
    assert_eq!(found["more"], false);
    let id = val(&super::open(&s, &a, &json!({"remote":"new","folder":"in"})).unwrap(), "/opened");
    let stored = s.record(&a, "Mail", &id).unwrap();
    assert_eq!((&stored["subject"], &stored["folder"]), (&json!("Harbour plan"), &json!("in")));
    let log = log.lock().unwrap();
    assert!(log.iter().all(|r| r.method == "GET"), "only read");
    assert!(log[0].path.contains("harbour") && log[0].path.contains("search="), "{}", log[0].path);
}
