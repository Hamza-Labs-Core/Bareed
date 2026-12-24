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
    let a = connect(&s, "local@example.test", port, &cert.pem);
    (dir, s, a, state)
}
fn connect(s: &Store, email: &str, port: u16, pem: &str) -> String {
    s.connect_account(json!({
        "provider":"imap","email":email,"username":"local","password":"fixture",
        "imapHost":"127.0.0.1","imapPort":port,"imapTls":"STARTTLS",
        "smtpHost":"127.0.0.1","smtpPort":"1","smtpTls":"STARTTLS","certificate":pem,"testPinnedTls":true,
        "folders":[{"id":"INBOX","name":"Inbox","role":"inbox"},{"id":"Archive","name":"Archive","role":"archive"}]
    }))
    .unwrap()
}
/// Waits until some work holds the mailbox.
fn held(s: &Store, account: &str) {
    let lock = lifecycle(&format!("{}\0{account}", s.root.display()));
    let patience = Instant::now() + Duration::from_secs(20);
    while lock.try_write().is_ok() {
        assert!(Instant::now() < patience, "nothing holds the mailbox");
        std::thread::sleep(Duration::from_millis(5));
    }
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
fn only_the_headers_of_the_newest_fifty_of_all_folders_are_read() {
    let dated = |folder: &str, uid: u32, month: &str, minute: u32| {
        let mut mail = mail(folder, uid, "Harbour plan");
        mail.3 = format!("10-{month}-2026 08:{minute:02}:00 +0000");
        mail
    };
    let mut extra: Vec<_> = (0..40).map(|n| dated("INBOX", 100 + n, "Nov", n)).collect();
    extra.extend((0..40).map(|n| dated("Archive", 200 + n, "Dec", n)));
    let (_dir, s, a, state) = mailbox(ImapState { extra, ..Default::default() });
    let (token, found) = ask(&s, &a, "All folders", "harbour");
    stop(token);
    assert_eq!((remotes(&found).len(), &found["more"], &found["partly"]), (50, &json!(true), &json!(false)));
    // The folder looked in last has the newest mail.
    let newest: HashSet<String> =
        (200..240).map(|uid| remote_key("Archive", 42, uid)).chain((130..140).map(|uid| remote_key("INBOX", 42, uid))).collect();
    assert_eq!(remotes(&found).into_iter().collect::<HashSet<_>>(), newest);
    let server = state.lock().unwrap();
    let read: usize = server
        .commands
        .iter()
        .filter(|c| c.contains("BODY.PEEK[HEADER]"))
        .map(|c| c.split_whitespace().find(|w| w.starts_with(|c: char| c.is_ascii_digit()) && w.contains(',')).map_or(1, |set| set.split(',').count()))
        .sum();
    assert_eq!(read, 50, "{:?}", server.commands);
}

#[test]
fn old_mail_moved_into_a_folder_lately_hides_no_newer_mail() {
    let dated = |uid: u32, date: String| {
        let mut mail = mail("Archive", uid, "Harbour plan");
        mail.3 = date;
        mail
    };
    // The move gave the old ones the highest numbers.
    let mut extra: Vec<_> = (0..150).map(|n| dated(300 + n, format!("10-Nov-2020 0{}:{:02}:00 +0000", n / 60, n % 60))).collect();
    extra.push(dated(5, DATE.to_owned()));
    let (_dir, s, a, _state) = mailbox(ImapState { extra, ..Default::default() });
    let (token, found) = ask(&s, &a, "All folders", "harbour");
    stop(token);
    let remotes = remotes(&found);
    assert_eq!((remotes.len(), &found["more"]), (50, &json!(true)));
    assert_eq!(remotes[0], remote_key("Archive", 42, 5));
    assert!(remotes.contains(&remote_key("Archive", 42, 449)) && !remotes.contains(&remote_key("Archive", 42, 300)));
}

#[test]
fn removing_a_mailbox_ends_what_it_asks_the_server_and_no_other_search() {
    let (_dir, s, a, _state) = mailbox(ImapState { extra: vec![mail("INBOX", 8, "Harbour plan")], ..Default::default() });
    // Servers that take the connection and never say a word.
    let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = silent.local_addr().unwrap().port();
    let started = Instant::now();

    let b = connect(&s, "silent@example.test", port, &cert().pem);
    let token = begin();
    let req = json!({"token":token,"accounts":[a,b],"folder":"INBOX","query":"harbour","scope":"All mailboxes"});
    std::thread::scope(|scope| {
        let searching = scope.spawn(|| search(&s, &req).unwrap());
        held(&s, &b);
        execute(&s, &b, json!({"op":"remove-account"})).unwrap();
        let out = searching.join().unwrap();
        assert_eq!(remotes(&out["found"][0]), [remote_key("INBOX", 42, 8)], "{out}");
        assert_eq!(out["found"][1], json!({"account":b,"hits":[]}));
    });
    stop(token);
    assert!(s.try_config(&b).unwrap().is_none());

    // A message on its way is given up, too.
    let c = connect(&s, "quiet@example.test", port, &cert().pem);
    let open = json!({"op":"server-open","remote":remote_key("INBOX", 42, 8),"folder":"INBOX"});
    std::thread::scope(|scope| {
        let opening = scope.spawn(|| execute(&s, &c, open.clone()).map_err(|e| e.to_string()));
        held(&s, &c);
        execute(&s, &c, json!({"op":"remove-account"})).unwrap();
        assert_eq!(opening.join().unwrap(), Err("Account not found".to_owned()));
    });
    assert!(s.try_config(&c).unwrap().is_none());
    assert!(started.elapsed() < Duration::from_secs(20), "waited for the server: {:?}", started.elapsed());

    // Other work is still waited for by the reader.
    let lock = lifecycle(&format!("{}\0{a}", s.root.display()));
    let busy = lock.read().unwrap();
    assert!(execute(&s, &a, json!({"op":"remove-account"})).unwrap_err().to_string().contains("finish its current work"));
    drop(busy);
    assert!(s.try_config(&a).unwrap().is_some());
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
