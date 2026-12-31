//! Provider behaviour against loopback fixtures: real sockets, real TLS.
mod aliases;
mod bridge;
mod delegated;
mod folders;
mod gmail_vacation;
mod google_tasks;
mod jmap;
mod offline;
mod online;
mod server_rules;
mod shared_mailboxes;
mod todo_steps;
mod visual;
use super::{fixtures::*, *};
use base64::Engine;
use std::{
    io::BufReader,
    sync::{Arc, Mutex},
};

struct Sink(Arc<Mutex<Vec<u8>>>);
impl Write for Sink {
    fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(b);
        Ok(b.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
fn capture(input: &[Value]) -> (Io, Arc<Mutex<Vec<u8>>>) {
    let mut lines = String::new();
    for v in input {
        lines.push_str(&v.to_string());
        lines.push('\n');
    }
    let out = Arc::new(Mutex::new(Vec::<u8>::new()));
    let io = Io::new(
        BufReader::new(std::io::Cursor::new(lines.into_bytes())),
        Sink(out.clone()),
    );
    (io, out)
}
fn events(out: &Arc<Mutex<Vec<u8>>>) -> Vec<Value> {
    String::from_utf8(out.lock().unwrap().clone())
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        // Which message is under way is for the process that started this one.
        .filter(|event: &Value| event.get("reading").is_none())
        .collect()
}
/// Runs one provider request in-process; returns every event it emitted.
pub(super) fn run_with(req: Value, input: &[Value]) -> (Vec<Value>, Result<()>) {
    let (mut io, out) = capture(input);
    let env = Env::for_tests(&req);
    let result = run(&mut io, req, &env);
    (events(&out), result)
}
fn test_env(url: &str) -> Env {
    Env {
        graph: format!("{url}/v1.0"),
        authority: url.to_owned(),
        https_only: false,
        browser: |_| Ok(()),
        mailboxes: Default::default(),
    }
}
fn proton(cert: &Cert, imap: u16, smtp: u16) -> Value {
    json!({"provider":"proton","email":"local@example.test","username":"local","password":"fixture",
           "imapHost":"127.0.0.1","imapPort":imap,"imapTls":"STARTTLS",
           "smtpHost":"127.0.0.1","smtpPort":smtp.to_string(),"smtpTls":"STARTTLS","certificate":cert.pem})
}

#[derive(Clone, Copy, PartialEq)]
enum ArchiveCase {
    Synced,
    Unsynced,
    Real,
    Gmail,
    MessageId,
    Replay,
    Missing,
    BothDirty,
    Undo,
    DoubleUndo,
    RetryUndo,
    Newer,
    Snooze,
    StaleDirty,
}

#[test]
fn inspection_imap_details_only_fetch_headers() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState::default()));
    let config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
    let dir = tempfile::tempdir().unwrap();
    let db = crate::store::Store::open(dir.path()).unwrap();
    let account = db.connect_account(config).unwrap();
    let remote = imap::remote_key("INBOX", 42, 7);
    db.merge_remote(
        &account,
        &remote,
        &json!({"folder":"INBOX","size":98765}),
        &[],
    )
    .unwrap();
    let id = db.remote_id(&account, &remote).unwrap().unwrap();
    let details =
        crate::jobs::execute(&db, &account, json!({"op":"message-details","id":id})).unwrap();
    let log = &state.lock().unwrap().commands;
    assert!(
        !log.iter().any(|s| s.contains("BODY.PEEK[]")),
        "details fetched the entire body"
    );
    assert!(log.iter().any(|s| s.contains("BODY.PEEK[HEADER]")));
    assert_eq!(details["size"], 98765);
    assert!(details["fields"][0].as_str().unwrap().contains("bills@"));
}

#[test]
fn inspection_imap_large_source_checks_size_before_body() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        large_inbox: 7,
        body_size: Some(33 << 20),
        ..Default::default()
    }));
    let config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
    let (events, result) = run_with(
        json!({"op":"message-source","remote":imap::remote_key("INBOX",42,7),"config":config}),
        &[],
    );
    result.unwrap();
    let log = &state.lock().unwrap().commands;
    assert!(
        !log.iter().any(|s| s.contains("BODY.PEEK[]")),
        "33 MiB preview fetched the body"
    );
    assert!(log.iter().any(|s| s.contains("RFC822.SIZE")));
    assert_eq!(events[0]["tooLarge"], true);
}

/// A message past the limit is kept as its headers and text, and the rest of
/// the folder goes on: it never stops a sync, now or the next time.
#[test]
fn a_message_too_large_to_download_does_not_stop_the_sync() {
    let cert = cert();
    let big = b"From: a@b.test\r\nSubject: film\r\nMessage-ID: <film@b.test>\r\nContent-Type: multipart/mixed; boundary=X\r\n\r\n\
--X\r\n\r\nHere it is\r\n--X\r\nContent-Type: video/mp4\r\n\r\nAAAA".to_vec();
    let small =
        b"From: a@b.test\r\nSubject: small\r\nMessage-ID: <small@b.test>\r\n\r\nHi".to_vec();
    for bridge in [false, true] {
        let state = Arc::new(Mutex::new(ImapState {
            extra: vec![
                ("INBOX".into(), 8, big.clone(), INVOICE_DATE.into()),
                ("INBOX".into(), 9, small.clone(), INVOICE_DATE.into()),
            ],
            sizes: [(8, 200_000_000)].into(),
            ..Default::default()
        }));
        let mut config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
        if !bridge {
            config["provider"] = json!("imap");
            config["testPinnedTls"] = json!(true);
        }
        let dir = tempfile::tempdir().unwrap();
        let db = crate::store::Store::open(dir.path()).unwrap();
        let account = db.connect_account(config).unwrap();
        crate::jobs::execute(&db, &account, json!({"op":"sync"})).unwrap();
        let record = |uid: u64| {
            let id = db
                .remote_id(&account, &imap::remote_key("INBOX", 42, uid))
                .unwrap()
                .unwrap();
            db.record(&account, "Mail", &id).unwrap()
        };
        let film = record(8);
        assert_eq!(
            (film["subject"].as_str(), film["tooLarge"].as_bool()),
            (Some("film"), Some(true)),
            "{bridge}"
        );
        assert_eq!(
            film["body"]["content"].as_str().unwrap().trim(),
            "Here it is"
        );
        assert_eq!(film["size"], 200_000_000);
        assert_eq!(record(9)["subject"], "small");
        assert_eq!(record(7)["subject"], "Invoice-07.pdf");
        let fetched = |state: &ImapState| {
            state
                .commands
                .iter()
                .filter(|c| {
                    c.split(' ')
                        .nth(2)
                        .is_some_and(|uids| uids.split(',').any(|uid| uid == "8"))
                        && c.contains("BODY.PEEK[]")
                })
                .cloned()
                .collect::<Vec<_>>()
        };
        let asked = fetched(&state.lock().unwrap());
        assert!(
            !asked.is_empty() && asked.iter().all(|c| c.contains("BODY.PEEK[]<0.262144>")),
            "{asked:?}"
        );
        // The next sync has it already.
        crate::jobs::execute(&db, &account, json!({"op":"sync"})).unwrap();
        assert_eq!(fetched(&state.lock().unwrap()).len(), asked.len());
    }
}

/// A message that ends the mail process, or keeps it busy without end, costs
/// its own text and nothing else: the folder is synced to its end at once.
#[test]
fn a_message_that_stops_the_mail_process_does_not_stop_the_folder() {
    let cert = cert();
    let mail = |name: &str, text: &str| {
        format!("From: Ann <ann@b.test>\r\nSubject: {name}\r\nMessage-ID: <{name}@b.test>\r\nContent-Type: text/html\r\n\r\n<p>{text}</p>").into_bytes()
    };
    for (trip, bridge) in [
        ("test-trip-crash", false),
        ("test-trip-crash", true),
        ("test-trip-hang", false),
        ("test-trip-crash test-trip-twice", false),
    ] {
        let state = Arc::new(Mutex::new(ImapState {
            extra: vec![
                ("INBOX".into(), 8, mail("before", "Hi"), INVOICE_DATE.into()),
                ("INBOX".into(), 9, mail("bad", trip), INVOICE_DATE.into()),
                ("INBOX".into(), 10, mail("after", "Hi"), INVOICE_DATE.into()),
            ],
            ..Default::default()
        }));
        let mut config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
        if !bridge {
            config["provider"] = json!("imap");
            config["testPinnedTls"] = json!(true);
        }
        if trip.contains("hang") {
            config["testEnv"] = json!({"ipcTimeoutMs":4000});
        }
        let dir = tempfile::tempdir().unwrap();
        let db = crate::store::Store::open(dir.path()).unwrap();
        let account = db.connect_account(config).unwrap();
        crate::jobs::execute(&db, &account, json!({"op":"sync"})).unwrap();
        let record = |uid: u64| {
            let id = db
                .remote_id(&account, &imap::remote_key("INBOX", 42, uid))
                .unwrap()
                .unwrap();
            db.record(&account, "Mail", &id).unwrap()
        };
        let subjects: Vec<_> = [7, 8, 10]
            .iter()
            .map(|&uid| record(uid)["subject"].clone())
            .collect();
        assert_eq!(subjects, ["Invoice-07.pdf", "before", "after"], "{trip}");
        let bad = record(9);
        let twice = trip.contains("twice");
        assert_eq!(bad["subject"], if twice { "" } else { "bad" }, "{trip}");
        assert_eq!(
            val(&bad, "/from/emailAddress/address"),
            if twice { "" } else { "ann@b.test" }
        );
        assert_eq!(bad["receivedDateTime"], record(8)["receivedDateTime"]);
        assert_eq!(
            (&bad["html"], val(&bad, "/body/content").trim()),
            (&json!(""), "")
        );
        assert_eq!(bad["attachmentsSkipped"], json!([mime::skipped_note()]));
        assert!(record(10)["attachmentsSkipped"].is_null());
        // The next sync has every message and asks for none.
        let asked = |state: &ImapState| {
            state
                .commands
                .iter()
                .filter(|c| c.contains("BODY.PEEK[]"))
                .count()
        };
        let before = asked(&state.lock().unwrap());
        crate::jobs::execute(&db, &account, json!({"op":"sync"})).unwrap();
        assert_eq!(asked(&state.lock().unwrap()), before, "{trip}");
    }
}

/// A timeout or network stall during `c.fetch` (before MIME parsing begins)
/// fails the sync without permanently persisting an empty `read_skipped` stub,
/// so the next sync fetches the real message intact.
#[test]
fn a_slow_imap_fetch_is_retried_rather_than_permanently_stubbed() {
    let cert = cert();
    let (unblock_tx, unblock_rx) = std::sync::mpsc::channel::<()>();
    let state = Arc::new(Mutex::new(ImapState {
        on_body_fetch: Some(Box::new(move || {
            let _ = unblock_rx.recv_timeout(std::time::Duration::from_secs(10));
        })),
        ..Default::default()
    }));
    let mut config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    config["testEnv"] = json!({"ipcTimeoutMs": 1000});
    let dir = tempfile::tempdir().unwrap();
    let db = crate::store::Store::open(dir.path()).unwrap();
    let account = db.connect_account(config).unwrap();
    let remote = imap::remote_key("INBOX", 42, 7);

    // First sync stalls inside `c.fetch` past `ipcTimeoutMs`: must fail rather
    // than retrying with `skip` and writing an empty stub.
    let err = crate::jobs::execute(&db, &account, json!({"op":"sync"}));
    let _ = unblock_tx.send(());
    assert!(
        err.is_err(),
        "fetch timeout should fail the sync instead of stubbing the message"
    );
    assert!(
        db.remote_id(&account, &remote).unwrap().is_none(),
        "stalled fetch must not persist a read_skipped stub"
    );

    // Next sync (without the stall) fetches the real message intact.
    crate::jobs::execute(&db, &account, json!({"op":"sync"})).unwrap();
    let id = db.remote_id(&account, &remote).unwrap().unwrap();
    let msg = db.record(&account, "Mail", &id).unwrap();
    assert_eq!(msg["subject"], "Invoice-07.pdf");
    assert!(
        msg["attachmentsSkipped"].is_null(),
        "expected intact message, got {msg}"
    );
    assert!(!val(&msg, "/body/content").trim().is_empty());
}

/// Microsoft's mail is read the same way: the message under way is named,
/// and one named to skip is kept without its body, then without its headers.
#[test]
fn a_graph_message_that_stopped_the_mail_process_is_kept_without_its_body() {
    let base = Arc::new(Mutex::new(String::new()));
    let b2 = base.clone();
    let (url, _) = http(move |_| {
        let base = b2.lock().unwrap().clone();
        let mail = |id: &str| {
            json!({"id":id,"subject":id,"body":{"contentType":"html","content":"<p>Hi</p>"},
            "internetMessageHeaders":[{"name":"X-Spam-Flag","value":"YES"}]})
        };
        (200, json!({"value":[mail("one"), mail("bad"), mail("worse")],"@odata.deltaLink":format!("{base}/v1.0/done")}).to_string())
    });
    *base.lock().unwrap() = url.clone();
    let g = graph::Graph::new("live", &test_env(&url));
    let (mut io, out) = capture(&[]);
    graph::sync_pages(
        &mut io,
        &mut g.clone(),
        &[json!({"id":"inbox","role":"inbox"})],
        &json!({}),
        &json!({"bad":1,"worse":2}),
        |_| Err("no token".into()),
    )
    .unwrap();
    let lines: Vec<Value> = String::from_utf8(out.lock().unwrap().clone())
        .unwrap()
        .lines()
        .map(|l| serde_json::from_str(l).unwrap())
        .collect();
    let named: Vec<_> = lines.iter().filter_map(|e| e["reading"].as_str()).collect();
    assert_eq!(named, ["one", "bad", "worse"]);
    let message =
        |id: &str| lines.iter().find(|e| e["message"]["id"] == id).unwrap()["message"].clone();
    assert_eq!(message("one")["body"]["content"], "Hi");
    for id in ["bad", "worse"] {
        let m = message(id);
        assert_eq!(
            (&m["subject"], &m["html"], &m["body"]["content"]),
            (&json!(id), &json!(""), &json!(""))
        );
        assert_eq!(m["attachmentsSkipped"], json!([mime::skipped_note()]));
    }
    assert_eq!(message("bad")["spamFlag"], message("one")["spamFlag"]);
    assert!(message("worse")["spamFlag"].is_null());
}

#[test]
fn inspection_imap_streamed_export_preserves_octets() {
    let cert = cert();
    let mut raw = INVOICE.to_vec();
    raw.extend((0..(1 << 20)).map(|i| i as u8));
    let state = Arc::new(Mutex::new(ImapState {
        extra: vec![("INBOX".into(), 8, raw.clone(), INVOICE_DATE.into())],
        ..Default::default()
    }));
    let config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
    let dir = tempfile::tempdir().unwrap();
    let db = crate::store::Store::open(dir.path()).unwrap();
    let account = db.connect_account(config).unwrap();
    let remote = imap::remote_key("INBOX", 42, 8);
    db.merge_remote(&account, &remote, &json!({"folder":"INBOX"}), &[])
        .unwrap();
    let id = db.remote_id(&account, &remote).unwrap().unwrap();
    let path = dir.path().join("saved.eml");
    std::fs::write(&path, b"previous").unwrap();
    assert!(crate::jobs::save_message_source(
        &db,
        &account,
        &id,
        "other",
        &path,
        &Default::default()
    )
    .is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"previous");
    crate::jobs::save_message_source(&db, &account, &id, &remote, &path, &Default::default())
        .unwrap();
    assert!(std::fs::read(path).unwrap() == raw);
    assert_eq!(
        state
            .lock()
            .unwrap()
            .commands
            .iter()
            .filter(|s| s.contains("BODY.PEEK[]<"))
            .count(),
        2
    );
    let token = crate::message_view::Cancellation::default();
    let hook = token.clone();
    state.lock().unwrap().on_body_fetch = Some(Box::new(move || hook.cancel()));
    let path = dir.path().join("cancel.eml");
    std::fs::write(&path, b"unchanged").unwrap();
    assert!(crate::jobs::save_message_source(&db, &account, &id, &remote, &path, &token).is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"unchanged");
}

#[test]
fn inspection_literal_imap_host_cannot_authenticate() {
    // The wire fixture listens on IPv4 loopback. Exercise the real generic
    // IMAP path with its test certificate, including Store::trusted_auth_host.
    let cert = cert();
    let raw =
        b"Authentication-Results: 127.0.0.1; dkim=pass header.d=b.test\r\nFrom: a@b.test\r\n\r\n";
    let state = Arc::new(Mutex::new(ImapState {
        extra: vec![("INBOX".into(), 8, raw.to_vec(), INVOICE_DATE.into())],
        ..Default::default()
    }));
    let mut cfg = proton(&cert, imap(cert.server.clone(), state), 1);
    cfg["provider"] = json!("imap");
    cfg["testPinnedTls"] = json!(true);
    cfg["imapHost"] = json!("127.0.0.1");
    let dir = tempfile::tempdir().unwrap();
    let db = crate::store::Store::open(dir.path()).unwrap();
    let account = db.connect_account(cfg).unwrap();
    assert_eq!(db.trusted_auth_host(&account).unwrap(), None);
    let remote = imap::remote_key("INBOX", 42, 8);
    db.merge_remote(&account, &remote, &json!({"folder":"INBOX"}), &[])
        .unwrap();
    let id = db.remote_id(&account, &remote).unwrap().unwrap();
    let details =
        crate::jobs::execute(&db, &account, json!({"op":"message-details","id":id})).unwrap();
    assert!(details["auth"]["dkim"].is_null() && details["auth"]["signedDomain"].is_null());
    // Not the reconstruction fallback: the From field came off the wire.
    assert_ne!(details["reconstructed"], true);
    assert!(
        details["fields"][0].as_str().unwrap().contains("a@b.test"),
        "{details}"
    );
}

fn inspection_imap_host(host: &str) -> Value {
    let raw = format!(
        "Authentication-Results: {host}; dkim=pass header.d=b.test\r\nFrom: a@b.test\r\n\r\n"
    );
    let config = json!({"provider":"imap", "imapHost":host});
    crate::message_view::details(raw.as_bytes(), &json!({}), &config).unwrap()["auth"].clone()
}

#[test]
fn inspection_imap_ipv4_is_untrusted() {
    for host in ["127.0.0.1", "127.1"] {
        assert_eq!(inspection_imap_host(host), json!({}), "{host}");
    }
}

#[test]
fn inspection_imap_ipv6_is_untrusted() {
    for host in ["::1", "[::1]", "[2001:db8::1234]"] {
        assert_eq!(inspection_imap_host(host), json!({}), "{host}");
    }
}

#[test]
fn inspection_imap_scoped_ipv6_is_untrusted() {
    for host in ["fe80::1%eth0", "[fe80::1%eth0]"] {
        assert_eq!(inspection_imap_host(host), json!({}), "{host}");
    }
}

#[test]
fn inspection_imap_dns_host_can_authenticate() {
    let auth = inspection_imap_host("imap.receiver.test");
    assert_eq!(auth["dkim"], "pass");
    assert_eq!(auth["signedDomain"], "b.test");
}

#[test]
fn inspection_size_estimates() {
    let cert = cert();
    let mut errors = vec![];
    for (actual, estimate) in [
        (45, 100),
        (100, 45),
        ((1 << 20) + 32, (1 << 20) + 1),
        (1 << 20, 1 << 20),
    ] {
        let raw = vec![b'x'; actual];
        let state = Arc::new(Mutex::new(ImapState {
            body_size: Some(estimate),
            extra: vec![("INBOX".into(), 8, raw.clone(), INVOICE_DATE.into())],
            ..Default::default()
        }));
        let config = proton(&cert, imap(cert.server.clone(), state), 1);
        let (events, result) = run_with(
            json!({"op":"message-source","export":true,"remote":imap::remote_key("INBOX",42,8),"config":config}),
            &[],
        );
        let bytes: Vec<_> = events
            .iter()
            .filter_map(|e| e["source"].as_str())
            .flat_map(|v| base64::engine::general_purpose::STANDARD.decode(v).unwrap())
            .collect();
        if result.is_err() || bytes != raw || events.last().unwrap()["done"] != actual {
            errors.push(format!(
                "{actual}/{estimate}: returned {} {result:?}",
                bytes.len()
            ));
        }
    }
    assert!(errors.is_empty(), "{errors:?}");
}

fn inspection_graph(response: Value) -> crate::Result<Value> {
    let (base, _) = http(move |_| (200, response.to_string()));
    let dir = tempfile::tempdir().unwrap();
    let db = crate::store::Store::open(dir.path())?;
    let mut config = outlook(&base, &base);
    config["homeId"] = json!("fixture");
    let account = db.connect_account(config)?;
    db.merge_remote(
        &account,
        "m",
        &json!({"folder":"Inbox","subject":"hello"}),
        &[],
    )?;
    let id = db.remote_id(&account, "m")?.unwrap();
    crate::jobs::execute(&db, &account, json!({"op":"message-details","id":id}))
}

#[test]
fn inspection_graph_order_size() {
    let d = inspection_graph(json!({"internetMessageHeaders":[{"name":"From","value":"x@y.test"}],
        "singleValueExtendedProperties":[{"id":"String 0x007D","value":"Authentication-Results: dkim=pass\r\nFrom: real@y.test\r\n"},
        {"id":"Integer 0x0E08","value":"12345"}]})).unwrap();
    assert!(d["size"] == 12345 && d["auth"]["dkim"] == "pass", "{d}");
}

#[test]
fn inspection_graph_400_fallback() {
    let (base, log) = http(|req| {
        if req.path.contains("expand") {
            return (400, "{}".into());
        }
        (
            200,
            json!({"internetMessageHeaders":[{"name":"From","value":"sender@example.test"}]})
                .to_string(),
        )
    });
    let (events, result) = run_with(
        json!({"op":"message-headers","remote":"m","config":outlook(&base,&base)}),
        &[],
    );
    result.unwrap();
    assert_eq!(log.lock().unwrap().len(), 2);
    assert!(events[0]["headers"]
        .as_str()
        .unwrap()
        .contains("sender@example.test"));
}

#[test]
fn inspection_graph_missing() {
    assert_eq!(
        inspection_graph(json!({"id":"m"})).unwrap()["reconstructed"],
        true
    );
}

#[test]
fn inspection_duplicates() {
    let mut fields = vec![];
    for (i, addr) in ["sender@example.test", "other@example.test"]
        .iter()
        .enumerate()
    {
        for name in ["From", "Sender", "Reply-To", "To", "Cc"] {
            fields.push(json!({"name":name,"value":addr}));
        }
        fields.push(json!({"name":"Message-ID","value":format!("<{addr}>")}));
        fields.push(json!({"name":"Date","value":format!("Wed, 9 Dec 2026 0{i}:00:00 +0000")}));
    }
    let d = inspection_graph(json!({"internetMessageHeaders":fields})).unwrap();
    assert!(
        d["multipleFrom"] == true
            && [0, 1, 2, 3, 4, 7].iter().all(|&i: &usize| {
                let s = d["fields"][i].as_str().unwrap();
                s.contains("sender@") && s.contains("other@")
            })
            && d["fields"][5].as_str().unwrap().contains("T00:")
            && d["fields"][5].as_str().unwrap().contains("T01:"),
        "{d}"
    );
}

#[test]
fn inspection_multiple_verdicts() {
    let d = inspection_graph(json!({"internetMessageHeaders":[{"name":"Authentication-Results","value":"dkim=pass; dkim=fail; spf=none; spf=pass; compauth=pass"}]})).unwrap();
    assert_eq!(
        d["auth"],
        json!({"dkim":"fail","spf":"pass","compauth":"pass"})
    );
}

#[test]
fn ribbon_flyout_graph_details_trust_and_delay() {
    let raw = concat!(
        "Authentication-Results: spf=pass; dkim/1=fail; dmarc=pass; compauth=fail\r\n",
        "Received: from mx.example by dest.example; Wed, 9 Dec 2026 09:00:14 +0000\r\n",
        "Received: from origin.example by mx.example; Wed, 9 Dec 2026 10:00:00 +0100\r\n",
        "Authentication-Results: spf=fail; dkim=pass\r\n",
        "From: Ann <ann@example.test>\r\nSender: bob@example.test\r\nReply-To: r@example.test\r\n",
        "To: to@example.test\r\nCc: cc@example.test\r\nDate: Wed, 9 Dec 2026 08:59:00 +0000\r\n",
        "Message-ID: <a@example.test>\r\n\r\nhello"
    );
    let (base, log) = http_bytes(move |req| {
        if req.path.ends_with("/$value") {
            return (200, vec![], raw.as_bytes().to_vec());
        }
        let headers = raw
            .lines()
            .take_while(|line| !line.is_empty())
            .map(|line| {
                let (name, value) = line.split_once(": ").unwrap();
                json!({"name":name,"value":value})
            })
            .collect::<Vec<_>>();
        (
            200,
            vec![],
            json!({"internetMessageHeaders":headers})
                .to_string()
                .into_bytes(),
        )
    });
    let dir = tempfile::tempdir().unwrap();
    let db = crate::store::Store::open(dir.path()).unwrap();
    let mut config = outlook(&base, &base);
    config["homeId"] = json!("fixture");
    let account = db.connect_account(config).unwrap();
    db.merge_remote(&account, "m", &json!({"folder":"Inbox","size":7654321,"subject":"hello","receivedDateTime":"2026-12-09T09:00:14Z"}), &[]).unwrap();
    let id = db.remote_id(&account, "m").unwrap().unwrap();
    let details =
        crate::jobs::execute(&db, &account, json!({"op":"message-details","id":id})).unwrap();
    let calls = log.lock().unwrap();
    assert_eq!(calls.len(), 1);
    assert!(
        calls[0].path.contains("internetMessageHeaders"),
        "details used {}",
        calls[0].path
    );
    assert_eq!(
        details["auth"],
        json!({"spf":"pass","dkim":"fail","dmarc":"pass","compauth":"fail"})
    );
    assert_eq!(details["hops"][1]["delay"], 14);
    assert_eq!(details["size"], 7654321);
    for needle in [
        "ann@",
        "bob@",
        "r@",
        "to@",
        "cc@",
        "a@example.test",
        "08:59",
        "09:00",
    ] {
        assert!(
            details["fields"].to_string().contains(needle),
            "missing {needle} in {details}"
        );
    }
}

#[test]
fn ribbon_flyout_source_imap_peek() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState::default()));
    let config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
    let fetch = |validity| {
        run_with(
            json!({"op":"message-source","remote":imap::remote_key("INBOX",validity,7),"config":config}),
            &[],
        )
    };
    let (events, result) = fetch(42);
    result.unwrap();
    assert_eq!(
        events[0]["source"],
        base64::engine::general_purpose::STANDARD.encode(INVOICE)
    );
    assert!(state
        .lock()
        .unwrap()
        .commands
        .iter()
        .any(|s| s.contains("BODY.PEEK[]")));
    assert!(fetch(99).1.is_err());
}

#[test]
fn ribbon_flyout_source_graph_mime() {
    let (base, _) = http_bytes(|r| {
        assert_eq!(r.path, "/v1.0/me/messages/m%2F1/$value");
        (200, vec![], INVOICE.to_vec())
    });
    let (events, result) = run_with(
        json!({"op":"message-source","remote":"m/1","config":outlook(&base,&base)}),
        &[],
    );
    result.unwrap();
    assert_eq!(
        events[0]["source"],
        base64::engine::general_purpose::STANDARD.encode(INVOICE)
    );
}

#[test]
fn imap_archive_moves_to_localized_all_mail_without_duplicating_the_synced_uid() {
    check_archive(ArchiveCase::Synced);
    check_archive(ArchiveCase::Unsynced);
}

#[test]
fn imap_archive_gmail_junk_and_not_junk_round_trip_uses_spam_and_inbox() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        gmail_extension: true,
        relocate: true,
        archive_list: Some(vec![
            r#"* LIST (\All) "/" "[Gmail]/Alle Nachrichten""#,
            r#"* LIST (\Junk) "/" "[Gmail]/Spam""#,
        ]),
        ..Default::default()
    }));
    let mut config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    let mut c = imap::open(&config).unwrap();
    config["folders"] = json!(imap::folders(&config, &mut c).unwrap());
    let tmp = tempfile::tempdir().unwrap();
    let db = crate::store::Store::open(tmp.path()).unwrap();
    let a = db.connect_account(config).unwrap();
    let config = db.config(&a).unwrap();
    let inbox = imap::remote_key("INBOX", 42, 7);
    let spam = imap::remote_key("[Gmail]/Spam", 99, 12);
    db.merge_remote(
        &a,
        &inbox,
        &json!({"folder":"INBOX","subject":"Junk round trip"}),
        &[],
    )
    .unwrap();
    let id = db.remote_id(&a, &inbox).unwrap().unwrap();
    for (folder, report, key) in [
        ("[Gmail]/Spam", "junk", &spam),
        ("INBOX", "notJunk", &inbox),
    ] {
        db.mail_action(
            &a,
            &id,
            json!({"type":"move","value":folder,"report":report}),
        )
        .unwrap();
        crate::jobs::drain(&db, &a, &config).unwrap();
        assert_eq!(db.remote_id(&a, key).unwrap().as_ref(), Some(&id));
        assert_eq!(db.record(&a, "Mail", &id).unwrap()["folder"], folder);
        assert!(db.pending(&a).unwrap().is_empty());
    }
    assert_eq!(state.lock().unwrap().moves, ["[Gmail]/Spam", "INBOX"]);
}

#[test]
fn imap_archive_waits_for_a_stale_owners_edit_before_rebinding() {
    check_archive(ArchiveCase::StaleDirty);
}

#[test]
fn imap_archive_prefers_real_archive_over_all_mail() {
    check_archive(ArchiveCase::Real);
}

#[test]
fn imap_archive_recovers_missing_copyuid_and_replays_without_moving_twice() {
    for case in [
        ArchiveCase::Gmail,
        ArchiveCase::MessageId,
        ArchiveCase::Replay,
        ArchiveCase::Missing,
    ] {
        check_archive(case);
    }
}

#[test]
fn imap_archive_drains_edits_on_both_copies_and_queued_undo() {
    check_archive(ArchiveCase::BothDirty);
    check_archive(ArchiveCase::Undo);
}

#[test]
fn imap_archive_uses_pre_move_flags_after_all_mail_edits_drain() {
    check_archive(ArchiveCase::Newer);
}

#[test]
fn imap_archive_undo_then_snooze_transfers_the_wake_timer() {
    check_archive(ArchiveCase::Snooze);
}

#[test]
fn imap_archive_retries_interrupted_all_mail_search_without_losing_undo() {
    check_archive(ArchiveCase::RetryUndo);
}

#[test]
fn imap_archive_coalesced_undo_drains_without_a_same_mailbox_move() {
    check_archive(ArchiveCase::DoubleUndo);
}

#[test]
fn imap_archive_virtual_all_without_gmail_does_not_offer_archive() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        archive_list: Some(vec![r#"* LIST (\All) "/" "virtual/All""#]),
        ..Default::default()
    }));
    let mut config = proton(&cert, imap(cert.server.clone(), state), 1);
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    let mut c = imap::open(&config).unwrap();
    let folders = imap::folders(&config, &mut c).unwrap();
    let all = folders.iter().find(|f| f["id"] == "virtual/All").unwrap();
    assert_eq!(all["virtual"], true);
    assert_eq!(all["role"], "");
    let account = crate::store::Account {
        provider: "imap".into(),
        folders: folders
            .iter()
            .map(|f| {
                (
                    crate::store::val(f, "/id"),
                    crate::store::val(f, "/name"),
                    crate::store::val(f, "/role"),
                    f["virtual"] == true,
                )
            })
            .collect(),
        ..Default::default()
    };
    assert_eq!(
        crate::workspace::archive_action(&account, "INBOX")
            .unwrap_err()
            .to_string(),
        "This mailbox has no matching destination folder"
    );
}

fn check_archive(case: ArchiveCase) {
    use ArchiveCase::*;
    let real_archive = case == Real;
    let cert = cert();
    let mut rows = vec![
        r#"* LIST () "/" "[Gmail]/All Mail""#,
        r#"* LIST (\All) "/" "[Gmail]/Alle Nachrichten""#,
        r#"* LIST (\Sent) "/" "[Gmail]/Sent Mail""#,
        r#"* LIST (\Drafts) "/" "[Gmail]/Drafts""#,
        r#"* LIST (\Junk) "/" "[Gmail]/Spam""#,
        r#"* LIST (\Trash) "/" "[Gmail]/Trash""#,
        r#"* LIST (\Important) "/" "[Gmail]/Important""#,
        r#"* LIST (\Flagged) "/" "[Gmail]/Starred""#,
    ];
    if real_archive {
        rows.push(r#"* LIST (\Archive) "/" "Archiv""#);
    }
    if case == Snooze {
        rows.push(r#"* LIST () "/" "Snoozed""#);
    }
    let state = Arc::new(Mutex::new(ImapState {
        archive_list: Some(rows),
        omit_copyuid: matches!(case, Gmail | MessageId | Missing | Newer),
        gmail_extension: !real_archive,
        omit_gmail_id: matches!(case, MessageId | Missing),
        inbox_gone: case == Replay,
        archive_missing: case == Missing,
        disconnect_archive_search_once: case == RetryUndo,
        allow_keywords: true,
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let mut c = imap::Imap::connect(
        "127.0.0.1",
        port,
        "STARTTLS",
        net::pinned_tls(&cert.pem).unwrap(),
    )
    .unwrap();
    c.login("user", "pw").unwrap();
    let mut config = proton(&cert, port, 1);
    let bridge = imap::folders(&config, &mut c).unwrap();
    assert!(!bridge.iter().any(|f| f["role"] == "all"));
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    config["folders"] = json!(imap::folders(&config, &mut c).unwrap());
    let dir = tempfile::tempdir().unwrap();
    let db = crate::store::Store::open(dir.path()).unwrap();
    let a = db.connect_account(config.clone()).unwrap();
    let account = db.accounts().unwrap().pop().unwrap();
    let dest = if real_archive {
        "Archiv"
    } else {
        "[Gmail]/Alle Nachrichten"
    };
    let source = imap::remote_key("INBOX", 42, 7);
    let target = imap::remote_key(dest, 99, 12);
    let sync = |remote: &str, folder: &str| {
        db.merge_remote(
            &a,
            remote,
            &json!({"folder":folder,"internetMessageId":"<same@example.test>",
            "receivedDateTime":"2026-12-01T10:00:00Z","subject":"Archive me"}),
            &[],
        )
        .unwrap();
        db.remote_id(&a, remote).unwrap().unwrap()
    };
    let id = sync(&source, "INBOX");
    let existing =
        (!matches!(case, Real | Unsynced | Missing | StaleDirty)).then(|| sync(&target, dest));
    if case == Synced {
        db.merge_remote(
            &a,
            &source,
            &json!({"isRead":true,"flagged":true,"categories":["Blue"]}),
            &[],
        )
        .unwrap();
    }
    if case == Newer {
        db.merge_remote(&a, &source, &json!({"isRead":false,"flagged":false}), &[])
            .unwrap();
        for change in ["mark read", "flag"] {
            db.mail_action(&a, existing.as_ref().unwrap(), json!({"type":change}))
                .unwrap();
        }
    }
    if case == Replay {
        db.merge_remote(&a, &target, &json!({"isRead":true,"flagged":true}), &[])
            .unwrap();
    }
    let mail = |folder| db.mail(&a, folder, "", 0, false, false, &|| false).unwrap();
    assert_eq!(mail("INBOX").len(), 1);
    let action = crate::workspace::archive_action(&account, "INBOX")
        .unwrap()
        .unwrap();
    db.mail_action(&a, &id, action).unwrap();
    assert!(mail("INBOX").is_empty());
    if case == Snooze {
        db.mail_action(&a, &id, json!({"type":"move","value":"INBOX"}))
            .unwrap();
        db.mail_action(
            &a,
            &id,
            json!({"type":"snooze","inbox":"INBOX","value":"@snoozed","at":12345}),
        )
        .unwrap();
    }
    if case == StaleDirty {
        // Two different local keys for the same server UID. The stale owner
        // must finish its edit before the normal duplicate cleanup retires it.
        let stale = sync(&format!(" {target}"), dest);
        db.bind_remote(&a, &target, &stale).unwrap();
        db.mail_action(&a, &stale, json!({"type":"mark read"}))
            .unwrap();
    }
    if case == DoubleUndo {
        for owner in [&id, existing.as_ref().unwrap()] {
            db.mail_action(&a, owner, json!({"type":"move","value":"INBOX"}))
                .unwrap();
        }
    }
    if matches!(case, BothDirty | Undo) {
        db.mail_action(&a, existing.as_ref().unwrap(), json!({"type":"mark read"}))
            .unwrap();
        db.mail_action(&a, &id, json!({"type":"flag"})).unwrap();
        if case == Undo {
            db.mail_action(&a, &id, json!({"type":"move","value":"INBOX"}))
                .unwrap();
        }
    }
    drop(c);
    assert_eq!(db.has_pending_moves(&a).unwrap(), !real_archive);
    if case == RetryUndo {
        db.mail_action(&a, &id, json!({"type":"move","value":"INBOX"}))
            .unwrap();
        let queued = db.pending(&a).unwrap();
        assert_eq!(queued.len(), 2);
        assert!(crate::jobs::drain(&db, &a, &db.config(&a).unwrap()).is_err());
        assert!(state.lock().unwrap().inbox_gone);
        assert_eq!(db.pending(&a).unwrap(), queued);
    }
    crate::jobs::drain(&db, &a, &db.config(&a).unwrap()).unwrap();
    assert!(db.pending(&a).unwrap().is_empty());
    let commands = state.lock().unwrap().commands.clone();
    assert_eq!(
        commands.contains(&format!(r#"UID MOVE 7 "{dest}""#)),
        case != Replay,
        "{commands:?}"
    );
    if case == StaleDirty {
        assert!(commands
            .iter()
            .any(|cmd| cmd.starts_with("UID STORE 12") && cmd.contains(r"\Seen")));
        assert_eq!(
            commands
                .iter()
                .filter(|cmd| cmd.starts_with("UID MOVE"))
                .count(),
            1
        );
        assert!(db.remote_id(&a, &format!(" {target}")).unwrap().is_none());
    }
    if case == Gmail {
        assert!(commands.contains(&"UID SEARCH X-GM-MSGID 9876543210123456789".to_owned()));
    }
    if matches!(case, MessageId | Missing | Replay | RetryUndo) {
        assert!(
            commands.contains(&r#"UID SEARCH HEADER Message-ID "<same@example.test>""#.to_owned())
        );
    }
    if matches!(case, BothDirty | Undo) {
        assert!(commands
            .iter()
            .any(|cmd| cmd.starts_with("UID STORE 12") && cmd.contains(r"\Flagged")));
        assert!(commands
            .iter()
            .any(|cmd| cmd.starts_with("UID STORE 12") && cmd.contains(r"\Seen")));
    }
    if matches!(case, Undo | DoubleUndo | RetryUndo) {
        assert_eq!(
            commands
                .iter()
                .filter(|cmd| cmd.starts_with("UID MOVE"))
                .count(),
            2
        );
        assert!(commands.contains(&r#"UID MOVE 12 "INBOX""#.to_owned()));
        assert_eq!(db.remote_id(&a, &source).unwrap(), existing);
        assert_eq!(mail("INBOX").len(), 1);
        assert!(mail(dest).is_empty());
        return;
    }
    if case == Snooze {
        let dest_id = existing.unwrap();
        assert!(commands.contains(&r#"UID MOVE 7 "Snoozed""#.to_owned()));
        let row = db.record(&a, "Mail", &dest_id).unwrap();
        assert_eq!(row["folder"], "Snoozed");
        assert_eq!(row["wakeAt"], 12345);
        assert_eq!(
            db.due(&a, "wake", 12345).unwrap(),
            [json!({"id":dest_id,"inbox":"INBOX","at":12345})]
        );
        return;
    }
    assert!(db.remote_id(&a, &source).unwrap().is_none());
    if case == Missing {
        assert!(db.record_if_present(&a, "Mail", &id).unwrap().is_none());
        assert!(mail(dest).is_empty());
    } else {
        assert_eq!(
            db.remote_id(&a, &target).unwrap().as_ref(),
            Some(existing.as_ref().unwrap_or(&id))
        );
    }
    let survivor = sync(&target, dest);
    assert!(mail("INBOX").is_empty());
    assert_eq!(mail(dest).len(), 1);
    assert_eq!(mail(dest)[0].id, survivor);
    if existing.is_some() {
        assert!(db.record_if_present(&a, "Mail", &id).unwrap().is_none());
    }
    if matches!(case, Synced | BothDirty | Newer | Replay) {
        let row = db.record(&a, "Mail", &survivor).unwrap();
        assert_eq!(row["flagged"], case != Synced);
        assert_eq!(row["isRead"], case != Synced);
        if case == Synced {
            assert_eq!(row["categories"], json!(["Blue"]));
        } else {
            assert!(row.get("categories").is_none());
        }
        // The final edit cleared dirty, so server patches are accepted again.
        db.merge_remote(&a, &target, &json!({"flagged":false}), &[])
            .unwrap();
        assert_eq!(db.record(&a, "Mail", &survivor).unwrap()["flagged"], false);
    }
}

#[test]
fn imap_archive_legacy_move_rule_reconciles_all_mail_without_copyuid() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        omit_copyuid: true,
        ..Default::default()
    }));
    let mut config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
    let target = "[Gmail]/Alle Nachrichten";
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    config["folders"] = json!([{"id":"INBOX","role":"inbox"},{"id":target,"role":"all"}]);
    let dir = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(dir.path()).unwrap();
    let a = store.connect_account(config).unwrap();
    let inbox_key = imap::remote_key("INBOX", 42, 7);
    let all_key = imap::remote_key(target, 99, 12);
    let mut m = json!({"folder":target,"subject":"Trip","internetMessageId":"<same@example.test>",
        "receivedDateTime":"2026-12-01T10:00:00Z"});
    store.merge_remote(&a, &all_key, &m, &[]).unwrap();
    let dest = store.remote_id(&a, &all_key).unwrap().unwrap();
    let rule = json!({"enabled":true,"conditions":[{"field":"subject","op":"equals","value":"Trip"}],
        "actions":[{"type":"move","value":target}]});
    m["folder"] = json!("INBOX");
    store.merge_remote(&a, &inbox_key, &m, &[rule]).unwrap();
    let source = store.remote_id(&a, &inbox_key).unwrap().unwrap();
    assert_eq!(
        store.pending(&a).unwrap()[0].1["action"]["archiveAll"],
        true
    );
    crate::jobs::drain(&store, &a, &store.config(&a).unwrap()).unwrap();
    assert!(store.pending(&a).unwrap().is_empty());
    assert!(store
        .record_if_present(&a, "Mail", &source)
        .unwrap()
        .is_none());
    assert_eq!(store.remote_id(&a, &all_key).unwrap(), Some(dest));
    assert!(state
        .lock()
        .unwrap()
        .commands
        .contains(&r#"UID SEARCH HEADER Message-ID "<same@example.test>""#.to_owned()));
}

#[test]
fn imap_archive_guard_skips_reparented_moves_outside_inbox() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState::default()));
    let mut config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    let mut c = imap::open(&config).unwrap();
    let action = json!({"type":"move","value":"All","archiveAll":true,"inbox":"INBOX"});
    for folder in ["Folders/Snoozed", "Work"] {
        let key = imap::remote_key(folder, 99, 12);
        assert_eq!(
            imap::apply(&config, &mut c, &key, &action, |_| Ok(())).unwrap(),
            json!({"remote":key})
        );
    }
    assert!(!state
        .lock()
        .unwrap()
        .commands
        .iter()
        .any(|c| c.starts_with("UID MOVE") || c.starts_with("SELECT")));
}

#[test]
fn imap_archive_falls_back_to_message_id_only_when_label_examine_is_refused() {
    for failure in ["examine", "disconnect"] {
        let cert = cert();
        let state = Arc::new(Mutex::new(ImapState {
            gmail_extension: true,
            scan_failure: failure,
            ..Default::default()
        }));
        let mut config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
        config["provider"] = json!("imap");
        config["testPinnedTls"] = json!(true);
        config["folders"] = json!([{"id":"INBOX","role":"inbox"}]);
        let mut c = imap::open(&config).unwrap();
        let action = json!({"type":"find inbox","messageId":"<same@example.test>"});
        let result = imap::apply(
            &config,
            &mut c,
            &imap::remote_key("Old/Snoozed", 99, 18),
            &action,
            |_| Ok(()),
        );
        let commands = state.lock().unwrap().commands.clone();
        assert!(commands.contains(&r#"EXAMINE "Old/Snoozed""#.to_owned()));
        if failure == "disconnect" {
            assert!(result.is_err());
        } else {
            assert_eq!(result.unwrap()["remote"], imap::remote_key("INBOX", 42, 7));
            assert!(commands
                .contains(&r#"UID SEARCH HEADER Message-ID "<same@example.test>""#.to_owned()));
        }
    }
}

#[test]
fn imap_archive_reports_partial_success_when_label_lookup_disconnects() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        scan_failure: "disconnect",
        gmail_extension: true,
        ..Default::default()
    }));
    let mut config = proton(&cert, imap(cert.server.clone(), state), 1);
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    config["folders"] =
        json!([{"id":"INBOX","role":"inbox"},{"id":"All","role":"all"},{"id":"Work"}]);
    let tmp = tempfile::tempdir().unwrap();
    let db = crate::store::Store::open(tmp.path()).unwrap();
    let a = db.connect_account(config).unwrap();
    let add = |folder: &str, uid| {
        let remote = imap::remote_key(folder, 42, uid);
        db.merge_remote(
            &a,
            &remote,
            &json!({"folder":folder,"subject":"Offline"}),
            &[],
        )
        .unwrap();
        db.remote_id(&a, &remote).unwrap().unwrap()
    };
    let label = add("Work", 18);
    let first = add("INBOX", 7);
    let last = add("INBOX", 8);
    let archive =
        |messages| crate::jobs::execute(&db, &a, json!({"op":"archive-inbox","messages":messages}));
    assert!(archive(json!([label]))
        .unwrap_err()
        .to_string()
        .contains("Check your connection"));
    let result = archive(json!([first, label, last])).unwrap();
    assert_eq!(result["messages"], 2);
    assert!(result["note"]
        .as_str()
        .unwrap()
        .contains("Check your connection"));
    assert_eq!(db.pending(&a).unwrap().len(), 2);
    assert_eq!(db.record(&a, "Mail", &label).unwrap()["folder"], "Work");
}

/// Picked in a label's list and deleted since: nothing is looked up for it.
#[test]
fn imap_archive_leaves_picked_mail_that_is_in_trash_by_now() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        gmail_extension: true,
        ..Default::default()
    }));
    let mut config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    config["folders"] = json!([{"id":"INBOX","role":"inbox"},{"id":"All","role":"all"},{"id":"Work"},{"id":"Trash","role":"trash"}]);
    let tmp = tempfile::tempdir().unwrap();
    let db = crate::store::Store::open(tmp.path()).unwrap();
    let a = db.connect_account(config).unwrap();
    db.ingest(
        &a,
        "x",
        json!({"folder":"Trash","subject":"Gone","remote":imap::remote_key("Trash", 42, 7),
        "internetMessageId":"<same@example.test>"}),
        &[],
    )
    .unwrap();
    state.lock().unwrap().commands.clear();
    for picked in [
        json!({"folder":"Work"}),
        json!({"folder":"","folders":{"x":"Work"}}),
    ] {
        let mut job = picked;
        job["op"] = json!("archive-inbox");
        job["messages"] = json!(["x"]);
        assert_eq!(crate::jobs::execute(&db, &a, job).unwrap()["messages"], 0);
    }
    assert_eq!(db.record(&a, "Mail", "x").unwrap()["folder"], "Trash");
    assert!(!db.has_pending_moves(&a).unwrap());
    assert_eq!(
        state.lock().unwrap().commands,
        Vec::<String>::new(),
        "the server was asked"
    );
}

#[test]
fn imap_archive_from_labels_only_moves_the_inbox_uid() {
    for folder in [
        "[Gmail]/Starred",
        "[Gmail]/Important",
        "[Gmail]/Sent Mail",
        "Work",
    ] {
        let cert = cert();
        let state = Arc::new(Mutex::new(ImapState {
            gmail_extension: folder != "Work",
            ..Default::default()
        }));
        let port = imap(cert.server.clone(), state.clone());
        let mut config = proton(&cert, port, 1);
        config["provider"] = json!("imap");
        config["testPinnedTls"] = json!(true);
        let all = "[Gmail]/Alle Nachrichten";
        config["folders"] = json!([{"id":"INBOX","role":"inbox"},{"id":all,"role":"all","virtual":true},
            {"id":folder,"role":if folder.ends_with("Sent Mail") {"sent"} else {""},"virtual":folder != "Work"}]);
        let tmp = tempfile::tempdir().unwrap();
        let db = crate::store::Store::open(tmp.path()).unwrap();
        let a = db.connect_account(config).unwrap();
        let account = db.accounts().unwrap().pop().unwrap();
        assert_eq!(
            crate::workspace::archive_action(&account, folder)
                .unwrap()
                .unwrap()["lookupInbox"],
            true
        );
        let add = |folder: &str, validity, uid, mid: &str| {
            let remote = imap::remote_key(folder, validity, uid);
            db.merge_remote(
                &a,
                &remote,
                &json!({"folder":folder,"internetMessageId":mid,"flagged":true,
                "receivedDateTime":"2026-12-01T10:00:00Z","subject":"Keep my label"}),
                &[],
            )
            .unwrap();
            db.remote_id(&a, &remote).unwrap().unwrap()
        };
        let picked = add(folder, 99, 18, "<same@example.test>");
        let absent = add(folder, 99, 19, "<absent@example.test>");
        if folder != "Work" {
            add("INBOX", 42, 7, "<same@example.test>");
        }
        let dest = add(all, 99, 12, "<same@example.test>");
        let no_op =
            crate::jobs::execute(&db, &a, json!({"op":"archive-inbox","messages":[absent]}))
                .unwrap();
        assert_eq!(no_op["note"], "Not in the Inbox.");
        assert!(!db.has_pending_moves(&a).unwrap());
        let result = crate::jobs::execute(
            &db,
            &a,
            json!({"op":"archive-inbox","messages":[absent,picked]}),
        )
        .unwrap();
        assert_eq!(result["messages"], 1);
        assert!(db.has_pending_moves(&a).unwrap());
        crate::jobs::execute(&db, &a, json!({"op":"flush-moves"})).unwrap();
        assert!(db.pending(&a).unwrap().is_empty());
        assert!(db
            .mail(&a, "INBOX", "", 0, false, false, &|| false)
            .unwrap()
            .is_empty());
        assert_eq!(db.record(&a, "Mail", &picked).unwrap()["folder"], folder);
        assert_eq!(db.record(&a, "Mail", &picked).unwrap()["flagged"], true);
        assert_eq!(db.record(&a, "Mail", &dest).unwrap()["folder"], all);
        let commands = state.lock().unwrap().commands.clone();
        let moves: Vec<_> = commands
            .iter()
            .filter(|c| c.starts_with("UID MOVE"))
            .cloned()
            .collect();
        assert_eq!(moves, [format!(r#"UID MOVE 7 "{all}""#)]);
        if folder != "Work" {
            assert!(commands.contains(&"UID SEARCH X-GM-MSGID 9876543210123456789".to_owned()));
        }
    }
}

#[test]
fn imap_archive_from_all_mail_is_a_noop_and_names_alone_do_not_qualify() {
    let mut account = crate::store::Account {
        provider: "imap".into(),
        folders: vec![("x".into(), "[Gmail]/All Mail".into(), String::new(), false)],
        ..Default::default()
    };
    assert!(crate::workspace::archive_action(&account, "INBOX").is_err());
    account.folders[0].2 = "all".into();
    assert!(crate::workspace::archive_action(&account, "x")
        .unwrap()
        .is_none());
}

#[test]
fn imap_uses_starttls_pinned_certificate_and_confirms_changes() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState::default()));
    let port = imap(cert.server.clone(), state.clone());
    let config = proton(&cert, port, 1);
    let key = imap::remote_key("INBOX", 42, 7);
    let (events, result) = run_with(
        json!({"op":"queue","config":config}),
        &[
            json!({"remote":key,"action":{"type":"mark read"}}),
            json!({"remote":imap::remote_key("INBOX", 41, 7),"action":{"type":"mark read"}}),
            json!({"remote":key,"action":{"type":"categorize","value":"Bills"}}),
            json!({"remote":key,"action":{"type":"move","value":"Archive"}}),
            Value::Null,
        ],
    );
    result.unwrap();
    assert_eq!(
        state.lock().unwrap().login_tls,
        Some(true),
        "LOGIN must follow STARTTLS"
    );
    assert!(state.lock().unwrap().seen);
    assert_eq!(events[0], json!({"ready":true}));
    assert_eq!(events[1], json!({"remote":key}));
    assert!(val(&events[2], "/error").contains("UID changed"));
    // Proton keeps colour categories local-only and acks locally instead of failing the queue.
    assert_eq!(events[3], json!({"remote":key}));
    assert_eq!(events[4], json!({"remote":r#"["Archive",99,12]"#}));
    assert_eq!(state.lock().unwrap().moved_to.as_deref(), Some("Archive"));
    assert_eq!(events[5], json!({"ok":true}));

    // A server that acknowledges but does not keep a flag is reported.
    state.lock().unwrap().forget_flags = true;
    let (events, _) = run_with(
        json!({"op":"queue","config":config}),
        &[
            json!({"remote":key,"action":{"type":"mark unread"}}),
            Value::Null,
        ],
    );
    assert!(val(&events[1], "/error").contains("did not retain"));
}

#[test]
fn imap_refuses_a_different_certificate() {
    let (served, other) = (cert(), cert());
    let port = imap(
        served.server.clone(),
        Arc::new(Mutex::new(ImapState::default())),
    );
    let (_, result) = run_with(
        json!({"op":"connect","config":proton(&other, port, 1)}),
        &[],
    );
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("different certificate"));
    // Proton Bridge runs on this computer only.
    let mut remote = proton(&served, port, 1);
    remote["imapHost"] = json!("bridge.example.test");
    assert!(run_with(json!({"op":"connect","config":remote}), &[])
        .1
        .unwrap_err()
        .to_string()
        .contains("this computer"));
}

#[test]
fn imap_connect_lists_folders_with_roles() {
    let cert = cert();
    let port = imap(
        cert.server.clone(),
        Arc::new(Mutex::new(ImapState::default())),
    );
    // The form submits ports as text; the account keeps numbers, as earlier
    // versions stored them, so a reconnect finds the same mailbox.
    let mut config = proton(&cert, port, 1);
    config["imapPort"] = json!(port.to_string());
    let (events, result) = run_with(json!({"op":"connect","config":config}), &[]);
    result.unwrap();
    assert_eq!(events[0]["account"]["imapPort"], json!(port));
    assert_eq!(events[0]["account"]["smtpPort"], json!(1));
    let folders = &events[0]["account"]["folders"];
    assert_eq!(
        folders,
        &json!([{"id":"INBOX","name":"INBOX","role":"inbox","roleSource":"server","parentFolderId":""},{"id":"Archive","name":"Archive","role":"archive","roleSource":"server","parentFolderId":""},
                {"id":"Junk","name":"Junk","role":"junk","roleSource":"name","synthetic":true}])
    );
}

#[test]
fn smtp_sends_over_starttls_and_reports_uncertain_delivery() {
    let cert = cert();
    let state = Arc::new(Mutex::new(SmtpState::default()));
    let port = smtp(cert.server.clone(), state.clone());
    let config = proton(&cert, 1, port);
    let draft = json!({"to":"Friend <friend@example.test>","cc":"refused@example.test","bcc":"hidden@example.test",
                       "subject":"Transport test","body":"Local fixture"});
    // One recipient refused after the message was accepted for the others.
    let err = run_with(json!({"op":"send","config":config,"body":draft}), &[])
        .1
        .unwrap_err();
    assert!(err.downcast_ref::<Uncertain>().is_some(), "{err}");
    {
        let s = state.lock().unwrap();
        assert_eq!(s.login_tls, Some(true));
        assert!(String::from_utf8_lossy(&s.message).contains("Subject: Transport test"));
        assert!(!String::from_utf8_lossy(&s.message).contains("hidden@example.test"));
        assert!(s.envelope.iter().any(|l| l.contains("hidden@example.test")));
    }
    let ok = json!({"to":"friend@example.test","subject":"Fine","body":".leading dot"});
    let (events, result) = run_with(json!({"op":"send","config":config,"body":ok}), &[]);
    result.unwrap();
    assert_eq!(events, [json!({"ok":true})]);
    assert!(String::from_utf8_lossy(&state.lock().unwrap().message).contains("\r\n..leading dot"));
    // Every recipient refused: nothing was sent, so it is safe to try again.
    let none = json!({"to":"refused@example.test","subject":"No","body":"x"});
    let err = run_with(json!({"op":"send","config":config,"body":none}), &[])
        .1
        .unwrap_err();
    assert!(err.is::<smtp::Permanent>() && err.to_string().contains("refused every recipient"));
    // A clear rejection of the data is a failure, not an uncertain delivery.
    state.lock().unwrap().reject_data = true;
    let err = run_with(json!({"op":"send","config":config,"body":ok}), &[])
        .1
        .unwrap_err();
    assert!(err.downcast_ref::<Uncertain>().is_none() && err.to_string().contains("554"));
    // An answer that is neither success nor refusal might hide a delivery.
    {
        let mut s = state.lock().unwrap();
        s.reject_data = false;
        s.odd_data_reply = true;
    }
    let err = run_with(json!({"op":"send","config":config,"body":ok}), &[])
        .1
        .unwrap_err();
    assert!(err.downcast_ref::<Uncertain>().is_some(), "{err}");
    // Recipients a careless parser would drop are refused before anything is sent.
    let typo = json!({"to":"friend@example.test, not an address","subject":"Typo","body":"x"});
    let err = run_with(json!({"op":"send","config":config,"body":typo}), &[])
        .1
        .unwrap_err();
    assert!(
        err.downcast_ref::<Uncertain>().is_none()
            && err.to_string().contains("isn't an email address")
    );
    // Losing the connection after the data might have delivered the message.
    state.lock().unwrap().drop_after_data = true;
    let err = run_with(json!({"op":"send","config":config,"body":ok}), &[])
        .1
        .unwrap_err();
    assert!(err.downcast_ref::<Uncertain>().is_some(), "{err}");
}

fn outlook(graph: &str, authority: &str) -> Value {
    json!({"provider":"outlook","clientId":"5182090e-0573-4349-9975-bb5106527f51","email":"me@outlook.com",
           "oauth":{"accessToken":"live","refreshToken":"r1","expiresAt":chrono::Utc::now().timestamp() + 3600},
           "testEnv":{"graph":format!("{graph}/v1.0"),"authority":authority}})
}

#[test]
fn graph_incremental_deletion_keeps_unchanged_messages() {
    let base = Arc::new(Mutex::new(String::new()));
    let b2 = base.clone();
    let (url, log) = http(move |r| {
        let base = b2.lock().unwrap().clone();
        if r.path == "/v1.0/old" {
            (200, json!({"value":[{"id":"a","@removed":{}}],"@odata.nextLink":format!("{base}/v1.0/next")}).to_string())
        } else {
            (200, json!({"value":[{"id":"b","isRead":true}],"@odata.deltaLink":format!("{base}/v1.0/new")}).to_string())
        }
    });
    *base.lock().unwrap() = url.clone();
    let g = graph::Graph::new("live", &test_env(&url));
    let (mut io, out) = capture(&[]);
    graph::sync(
        &mut io,
        &g,
        &[json!({"id":"inbox","role":"inbox"})],
        &json!({"inbox":format!("{url}/v1.0/old")}),
    )
    .unwrap();
    let events = events(&out);
    let paths: Vec<String> = log.lock().unwrap().iter().map(|r| r.path.clone()).collect();
    assert_eq!(paths, ["/v1.0/old", "/v1.0/next"]);
    assert!(events.contains(&json!({"removed":"a","folder":"inbox"})));
    // An incremental pass must not end the folder: that would prune unchanged mail.
    assert!(!events.iter().any(|e| e.get("end").is_some()));
    assert_eq!(
        events.last().unwrap(),
        &json!({"cursor":"inbox","value":format!("{url}/v1.0/new")})
    );
    // Continuation links pointing anywhere else are refused before the token is sent.
    let (mut io, _) = capture(&[]);
    let err = graph::sync(
        &mut io,
        &g,
        &[json!({"id":"inbox","role":"inbox"})],
        &json!({"inbox":"https://evil.example/v1.0/x"}),
    )
    .unwrap_err();
    assert!(err.to_string().contains("continuation"));
}

#[test]
fn graph_delta_pages_and_expired_cursor_restarts_the_folder() {
    let base = Arc::new(Mutex::new(String::new()));
    let b2 = base.clone();
    let (url, log) = http(move |r| {
        let base = b2.lock().unwrap().clone();
        match r.path.as_str() {
            p if p.starts_with("/v1.0/expired") => (410, json!({"error":{"code":"SyncStateNotFound"}}).to_string()),
            p if p.contains("/messages/delta") => (
                200,
                json!({"value":[{"id":"new-message","flag":{"flagStatus":"flagged"},
                    "body":{"contentType":"html","content":"<p>Hello <b>Sam</b></p><script>steal()</script><img src=\"https://t.test/p.gif\"><p onclick=\"x()\">Bye</p>"}}],
                    "@odata.nextLink":format!("{base}/v1.0/page2")}).to_string(),
            ),
            p if p.starts_with("/v1.0/page2") => (200, json!({"value":[{"id":"gone","@removed":{}}],"@odata.deltaLink":format!("{base}/v1.0/new")}).to_string()),
            _ => (404, "{}".into()),
        }
    });
    *base.lock().unwrap() = url.clone();
    let g = graph::Graph::new("live", &test_env(&url));
    let (mut io, out) = capture(&[]);
    graph::sync(
        &mut io,
        &g,
        &[json!({"id":"inbox","role":"inbox"})],
        &json!({"inbox":format!("{url}/v1.0/expired")}),
    )
    .unwrap();
    let events = events(&out);
    let requests = log.lock().unwrap().clone();
    assert!(requests[1]
        .path
        .contains("/me/mailFolders/inbox/messages/delta?%24select="));
    assert!(requests[1].headers.contains("Bearer live"));
    assert!(requests[1].headers.contains("ImmutableId"));
    // Mail bodies come as HTML: a sanitized copy for reading, plain text for everything else.
    assert!(requests[1]
        .headers
        .contains(r#"outlook.body-content-type="html""#));
    let message = &events[2]["message"];
    assert_eq!(message["html"], "<p>Hello <b>Sam</b></p><p>Bye</p>");
    assert_eq!(
        message["body"],
        json!({"contentType":"text","content":"Hello Sam\n\nBye"})
    );
    assert_eq!(events[0], json!({"begin":"inbox"}));
    assert_eq!(
        events[1],
        json!({"begin":"inbox"}),
        "the folder restarts after 410"
    );
    assert_eq!(events[2]["message"]["flagged"], true);
    assert_eq!(events[2]["message"]["remote"], "new-message");
    assert_eq!(events[3]["value"]["full"], true);
    assert_eq!(events[4], json!({"removed":"gone","folder":"inbox"}));
    // A full pass ends the folder (so unseen messages are pruned) before the checkpoint.
    assert_eq!(
        &events[5..],
        [
            json!({"end":"inbox"}),
            json!({"cursor":"inbox","value":format!("{url}/v1.0/new")})
        ]
    );
}

#[test]
fn graph_send_separates_failures_from_uncertain_delivery() {
    let status = Arc::new(Mutex::new(202u16));
    let s2 = status.clone();
    let (url, log) = http(move |_| (*s2.lock().unwrap(), String::new()));
    let g = graph::Graph::new("live", &test_env(&url));
    let draft = json!({"to":"Ann <ann@x.test>","subject":"Hi","body":"Hello","replyRemote":"orig/1","replyMethod":"replyAll",
                       "attachments":[{"name":"a.txt","contentBytes":"aGk="}]});
    g.send(&draft).unwrap();
    let sent = log.lock().unwrap()[0].clone();
    assert_eq!(
        (sent.method.as_str(), sent.path.as_str()),
        ("POST", "/v1.0/me/messages/orig%2F1/replyAll")
    );
    let body: Value = serde_json::from_str(&sent.body).unwrap();
    assert_eq!(
        body["message"]["toRecipients"][0]["emailAddress"]["address"],
        "ann@x.test"
    );
    assert_eq!(
        body["message"]["attachments"][0]["contentType"],
        "application/octet-stream"
    );
    for (code, uncertain) in [
        (200, true),
        (408, true),
        (500, true),
        (503, true),
        (400, false),
        (403, false),
    ] {
        *status.lock().unwrap() = code;
        let e = g
            .send(&json!({"to":"a@x.test","subject":"s","body":"b"}))
            .unwrap_err();
        assert_eq!(
            e.downcast_ref::<Uncertain>().is_some(),
            uncertain,
            "HTTP {code}: {e}"
        );
    }
    // The connection dropped after the request was written: it may have been sent.
    *status.lock().unwrap() = 0;
    assert!(g
        .send(&json!({"to":"a@x.test","subject":"s","body":"b"}))
        .unwrap_err()
        .downcast_ref::<Uncertain>()
        .is_some());
    // Nothing listening: the request never left this computer.
    let closed = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
    let port = closed.local_addr().unwrap().port();
    drop(closed);
    let e = graph::Graph::new("t", &test_env(&format!("http://127.0.0.1:{port}")))
        .send(&json!({"to":"a@x.test","subject":"s","body":"b"}))
        .unwrap_err();
    assert!(e.downcast_ref::<Uncertain>().is_none(), "{e}");
}

/// After a 408 the message may have gone out: the user is told to look in Sent,
/// and the Outbox never sends it again by itself.
#[test]
fn graph_send_that_times_out_on_the_server_never_goes_again_by_itself() {
    let (url, log) = http(|_| (408, json!({"error":{"code":"RequestTimeout"}}).to_string()));
    let g = graph::Graph::new("live", &test_env(&url));
    let e = g
        .send(&json!({"to":"a@x.test","subject":"s","body":"b"}))
        .unwrap_err();
    let answer = provider_error(e.as_ref());
    assert_eq!(
        (&answer["uncertain"], &answer["transient"]),
        (&json!(true), &json!(false)),
        "{answer}"
    );
    assert_eq!(
        answer["error"],
        "Delivery is uncertain. Check Sent before resending."
    );
    let sent = log.lock().unwrap();
    assert_eq!(sent.len(), 1);
    assert_eq!(
        (sent[0].method.as_str(), sent[0].path.as_str()),
        ("POST", "/v1.0/me/sendMail")
    );
}

mod google;

fn jwt(claims: Value) -> String {
    let e = |b: &[u8]| base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(b);
    format!("{}.{}.sig", e(b"{}"), e(claims.to_string().as_bytes()))
}

#[test]
fn handoff_google_exchange_error_reaches_desktop_without_saving() {
    let (url, _) = http(|_| {
        (
            200,
            json!({"access_token":"access","refresh_token":"refresh"}).to_string(),
        )
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    let config = json!({"provider":"imap","google":true,"testEnv":{"authority":url}});
    let mut finishing = false;
    let error =
        crate::jobs::browser_connect(&store, config, &Default::default(), |_| finishing = true)
            .unwrap_err();
    assert!(
        finishing && error.to_string().contains("verified email"),
        "{error}"
    );
    assert!(store.accounts().unwrap().is_empty());
}

#[test]
fn microsoft_sign_in_uses_pkce_and_the_loopback_redirect() {
    let (url, log) = http(|r| {
        if r.path.ends_with("/token") {
            let token = json!({"access_token":"at","refresh_token":"rt","expires_in":3600,
                "id_token":jwt(json!({"oid":"o","tid":"t","preferred_username":"me@outlook.com"})),
                "client_info":base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"uid":"u","utid":"9188040d"}"#)});
            (200, token.to_string())
        } else if r.path.contains("/me/mailFolders") {
            let missing = r.path.contains("/mailFolders/") && !r.path.contains("/inbox");
            (
                if missing { 404 } else { 200 },
                json!({"id":"inbox-id","value":[]}).to_string(),
            )
        } else {
            (404, "{}".into())
        }
    });
    let mut config = json!({"provider":"outlook","clientId":"5182090e-0573-4349-9975-bb5106527f51","loginHint":"me@outlook.com",
                            "testEnv":{"graph":format!("{url}/v1.0"),"authority":url}});
    config.as_object_mut().unwrap().remove("oauth");
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    let added = crate::jobs::browser_connect(&store, config, &Default::default(), |_| {}).unwrap();
    let account = &store.config(added["account"].as_str().unwrap()).unwrap();
    assert!(account.get("grant").is_none());
    assert_eq!(account["email"], "me@outlook.com");
    assert_eq!(account["homeId"], "u.9188040d", "same identity as MSAL");
    assert_eq!(account["oauth"]["refreshToken"], "rt");
    assert!(account.get("loginHint").is_none());
    let token = log
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.path.ends_with("/token"))
        .cloned()
        .unwrap();
    for part in [
        "grant_type=authorization_code",
        "code=fixture-code",
        "code_verifier=",
        "client_info=1",
        "redirect_uri=http%3A%2F%2Flocalhost%3A",
    ] {
        assert!(token.body.contains(part), "{part} in {}", token.body);
    }
}

#[test]
fn expired_access_tokens_refresh_and_hand_back_new_credentials() {
    let grant = Arc::new(Mutex::new("ok"));
    let g2 = grant.clone();
    let (url, log) = http(move |r| {
        if r.path.ends_with("/token") {
            if *g2.lock().unwrap() == "revoked" {
                return (
                    400,
                    json!({"error":"invalid_grant","error_description":"AADSTS70008: expired"})
                        .to_string(),
                );
            }
            return (
                200,
                json!({"access_token":"fresh","refresh_token":"r2","expires_in":3600}).to_string(),
            );
        }
        (200, json!({"id":"x","value":[]}).to_string())
    });
    let mut config = outlook(&url, &url);
    config["oauth"]["expiresAt"] = json!(chrono::Utc::now().timestamp() + 30);
    let (events, result) = run_with(
        json!({"op":"folder","name":"Receipts","config":config}),
        &[],
    );
    result.unwrap();
    assert_eq!(events[0]["credentials"]["oauth"]["refreshToken"], "r2");
    assert_eq!(events[0]["credentials"]["oauth"]["accessToken"], "fresh");
    let requests = log.lock().unwrap().clone();
    assert!(
        requests[0].body.contains("grant_type=refresh_token")
            && requests[0].body.contains("refresh_token=r1")
    );
    assert!(requests[1].headers.contains("Bearer fresh"));
    // A still-valid token is used as is, with no refresh.
    log.lock().unwrap().clear();
    run_with(
        json!({"op":"folder","name":"Receipts","config":outlook(&url, &url)}),
        &[],
    )
    .1
    .unwrap();
    assert!(!log
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.path.ends_with("/token")));
    *grant.lock().unwrap() = "revoked";
    let (_, result) = run_with(
        json!({"op":"folder","name":"Receipts","config":config}),
        &[],
    );
    assert!(result
        .unwrap_err()
        .to_string()
        .contains("Reconnect this account"));
}

#[test]
fn graph_refuses_answers_that_would_erase_local_data() {
    let (url, _log) = http(move |r| match r.path.as_str() {
        // A full sync whose last page has no usable cursor.
        p if p.contains("/messages/delta") => {
            (200, json!({"value":[],"@odata.deltaLink":""}).to_string())
        }
        // An empty success where the message's categories should be.
        p if p.contains("/messages/m1") => (200, String::new()),
        _ => (404, "{}".into()),
    });
    let g = graph::Graph::new("live", &test_env(&url));
    let (mut io, out) = capture(&[]);
    assert!(graph::sync(
        &mut io,
        &g,
        &[json!({"id":"inbox","role":"inbox"})],
        &json!({})
    )
    .is_err());
    // Without a cursor the folder never ends, so nothing local is pruned.
    assert!(!events(&out)
        .iter()
        .any(|e| e.get("end").is_some() || e.get("cursor").is_some()));
    assert!(g.req("GET", "/me/messages/m1", &[], None).is_err());
}

/// Method, path without the query, decoded query and JSON body of one request.
fn parts(r: &Request) -> (String, String, String, Value) {
    let (path, query) = r.path.split_once('?').unwrap_or((&r.path, ""));
    let query = percent_encoding::percent_decode_str(query)
        .decode_utf8_lossy()
        .into_owned();
    (
        r.method.clone(),
        path.to_owned(),
        query,
        serde_json::from_str(&r.body).unwrap_or(Value::Null),
    )
}

#[test]
fn graph_mail_actions_send_exact_changes_and_report_failures() {
    let (url, log) = http(|r| {
        let (method, path, query, _) = parts(r);
        let missing = || {
            (
                404,
                json!({"error":{"code":"ErrorItemNotFound"}}).to_string(),
            )
        };
        match (method.as_str(), path.as_str()) {
            (_, p) if p.starts_with("/v1.0/me/messages/gone") => missing(),
            ("PATCH", "/v1.0/me/messages/busy") => (
                503,
                json!({"error":{"code":"ServiceUnavailable"}}).to_string(),
            ),
            ("GET", "/v1.0/me/messages/m%2F1") if query == "$select=parentFolderId" => {
                (200, json!({"parentFolderId":"inbox-id"}).to_string())
            }
            ("GET", "/v1.0/me/messages/m%2F1") if query == "$select=categories" => {
                (200, json!({"categories":["Red"]}).to_string())
            }
            // The categories field is missing: adding one must not erase the others.
            ("GET", "/v1.0/me/messages/nocats") => (200, json!({"id":"nocats"}).to_string()),
            ("POST", "/v1.0/me/messages/m%2F1/move") => (
                201,
                json!({"id":"m-archived","parentFolderId":"archive-id"}).to_string(),
            ),
            ("PATCH", "/v1.0/me/messages/m%2F1") => (200, json!({"id":"m/1"}).to_string()),
            _ => missing(),
        }
    });
    let job = |remote: &str, kind: &str, value: Option<&str>| {
        let mut action = json!({"type":kind});
        if let Some(v) = value {
            action["value"] = json!(v);
        }
        json!({"remote":remote,"action":action})
    };
    let (events, result) = run_with(
        json!({"op":"queue","config":outlook(&url, &url)}),
        &[
            job("m/1", "mark read", None),
            job("m/1", "mark unread", None),
            job("m/1", "flag", None),
            job("m/1", "unflag", None),
            job("m/1", "categorize", Some("Bills")),
            job("m/1", "categorize", Some("Red")),
            job("m/1", "move", Some("archive-id")),
            // Already there: nothing moves and the ID stays.
            job("m/1", "move", Some("inbox-id")),
            job("gone", "mark read", None),
            job("busy", "flag", None),
            job("nocats", "categorize", Some("Bills")),
            job("m/1", "explode", None),
            Value::Null,
        ],
    );
    result.unwrap();
    let errors: Vec<String> = events.iter().map(|e| val(e, "/error")).collect();
    assert_eq!(events[0], json!({"ready":true}));
    for (i, remote) in [
        (1, "m/1"),
        (2, "m/1"),
        (3, "m/1"),
        (4, "m/1"),
        (5, "m/1"),
        (6, "m/1"),
        (7, "m-archived"),
        (8, "m/1"),
    ] {
        assert_eq!(events[i], json!({"remote":remote}), "event {i}");
    }
    // Every failure is reported for its own change; none reads as success.
    assert!(
        errors[9].contains("HTTP 404") && errors[9].contains("ErrorItemNotFound"),
        "{}",
        errors[9]
    );
    assert!(errors[10].contains("HTTP 503"), "{}", errors[10]);
    assert!(errors[11].contains("categories"), "{}", errors[11]);
    assert!(errors[12].contains("Unknown change"), "{}", errors[12]);
    assert_eq!(events[13], json!({"ok":true}));
    assert_eq!(events.len(), 14);

    let requests = log.lock().unwrap().clone();
    assert!(requests.iter().all(|r| r.headers.contains("Bearer live")));
    assert!(requests.iter().filter(|r| r.method != "GET").all(|r| r
        .headers
        .to_lowercase()
        .contains("content-type: application/json")));
    let seen: Vec<(String, String, String, Value)> = requests.iter().map(parts).collect();
    let m = "/v1.0/me/messages/m%2F1";
    let expected = [
        ("PATCH", m.to_owned(), "", json!({"isRead":true})),
        ("PATCH", m.to_owned(), "", json!({"isRead":false})),
        (
            "PATCH",
            m.to_owned(),
            "",
            json!({"flag":{"flagStatus":"flagged"}}),
        ),
        (
            "PATCH",
            m.to_owned(),
            "",
            json!({"flag":{"flagStatus":"notFlagged"}}),
        ),
        ("GET", m.to_owned(), "$select=categories", Value::Null),
        (
            "PATCH",
            m.to_owned(),
            "",
            json!({"categories":["Red","Bills"]}),
        ),
        ("GET", m.to_owned(), "$select=categories", Value::Null),
        ("PATCH", m.to_owned(), "", json!({"categories":["Red"]})),
        ("GET", m.to_owned(), "$select=parentFolderId", Value::Null),
        (
            "POST",
            format!("{m}/move"),
            "",
            json!({"destinationId":"archive-id"}),
        ),
        ("GET", m.to_owned(), "$select=parentFolderId", Value::Null),
        (
            "PATCH",
            "/v1.0/me/messages/gone".to_owned(),
            "",
            json!({"isRead":true}),
        ),
        (
            "PATCH",
            "/v1.0/me/messages/busy".to_owned(),
            "",
            json!({"flag":{"flagStatus":"flagged"}}),
        ),
        (
            "GET",
            "/v1.0/me/messages/nocats".to_owned(),
            "$select=categories",
            Value::Null,
        ),
    ];
    assert_eq!(seen.len(), expected.len(), "{seen:#?}");
    for (got, want) in seen.iter().zip(expected) {
        // GET bodies are not JSON; ureq sends none.
        let body = if got.0 == "GET" {
            Value::Null
        } else {
            got.3.clone()
        };
        assert_eq!((got.0.as_str(), got.1.clone(), got.2.as_str(), body), want);
    }
}

#[test]
fn graph_attachment_download_pages_skips_items_and_caps_size() {
    let base = Arc::new(Mutex::new(String::new()));
    let b2 = base.clone();
    let (url, log) = http(move |r| {
        let base = b2.lock().unwrap().clone();
        let list = "/v1.0/me/messages/m%2F1/attachments";
        let answer = match (r.method.as_str(), r.path.split('?').next().unwrap()) {
            ("GET", p) if p == list && r.path.contains("skiptoken") => json!({"value":[
                {"@odata.type":"#microsoft.graph.referenceAttachment","id":"ref","name":"Plan.docx","size":10},
                {"@odata.type":"#microsoft.graph.fileAttachment","id":"huge","name":"disk.iso","size":60u64 << 20},
                {"@odata.type":"#microsoft.graph.fileAttachment","id":"b","name":"../photo.png","size":4}]}),
            ("GET", p) if p == list => json!({"value":[
                {"@odata.type":"#microsoft.graph.fileAttachment","id":"a","name":"invoice.pdf","size":5},
                {"@odata.type":"#microsoft.graph.itemAttachment","id":"item","name":"Meeting notes","size":900}],
                "@odata.nextLink":format!("{base}/v1.0/me/messages/m%2F1/attachments?$skiptoken=2")}),
            ("GET", "/v1.0/me/messages/m%2F1/attachments/a") => {
                json!({"name":"invoice.pdf","contentType":"application/pdf","contentBytes":"JVBERi0="})
            }
            ("GET", "/v1.0/me/messages/m%2F1/attachments/b") => {
                json!({"name":"../photo.png","contentType":"not a type","contentBytes":"iVBORw==","isInline":true})
            }
            ("GET", "/v1.0/me/messages/broken/attachments") => {
                return (500, r#"{"error":{"code":"ServerBusy"}}"#.into())
            }
            ("GET", "/v1.0/me/messages/nobytes/attachments") => {
                json!({"value":[{"@odata.type":"#microsoft.graph.fileAttachment","id":"x","name":"x.txt","size":1}]})
            }
            ("GET", "/v1.0/me/messages/nobytes/attachments/x") => json!({"name":"x.txt"}),
            // Three files within the per-file limit that together pass the per-message one.
            ("GET", "/v1.0/me/messages/many/attachments") => json!({"value":[
                {"@odata.type":"#microsoft.graph.fileAttachment","id":"p1","name":"part1.mp4","size":40u64 << 20},
                {"@odata.type":"#microsoft.graph.fileAttachment","id":"p2","name":"part2.mp4","size":40u64 << 20},
                {"@odata.type":"#microsoft.graph.fileAttachment","id":"p3","name":"part3.mp4","size":40u64 << 20},
                {"@odata.type":"#microsoft.graph.fileAttachment","id":"p4","name":"note.txt","size":10}]}),
            ("GET", p) if p.starts_with("/v1.0/me/messages/many/attachments/") => {
                json!({"name":p.rsplit('/').next().unwrap(),"contentType":"video/mp4","contentBytes":"aGk="})
            }
            _ => return (404, r#"{"error":{"code":"ErrorItemNotFound"}}"#.into()),
        };
        (200, answer.to_string())
    });
    *base.lock().unwrap() = url.clone();
    let g = graph::Graph::new("live", &test_env(&url));
    let found = g.attachments("m/1").unwrap();
    assert_eq!(
        found["attachments"],
        json!([
        {"name":"invoice.pdf","contentType":"application/pdf","contentBytes":"JVBERi0=","isInline":false},
        {"name":"../photo.png","contentType":"image/png","contentBytes":"iVBORw==","isInline":true}])
    );
    let skipped: Vec<String> = found["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect();
    assert_eq!(skipped.len(), 3, "{skipped:?}");
    assert!(skipped[0].contains("Meeting notes") && skipped[0].contains("Outlook item"));
    assert!(skipped[1].contains("Plan.docx") && skipped[1].contains("link"));
    assert!(skipped[2].contains("disk.iso") && skipped[2].contains("50.0 MB"));
    let requested: Vec<String> = log.lock().unwrap().iter().map(|r| r.path.clone()).collect();
    assert!(
        requested[0].contains("%24select=id%2Cname%2CcontentType%2Csize%2CisInline")
            || requested[0].contains("select="),
        "{requested:?}"
    );
    // The oversized file, the item and the link are never downloaded.
    for never in ["/huge", "/item", "/ref"] {
        assert!(
            !requested.iter().any(|p| p.ends_with(never)),
            "{never} in {requested:?}"
        );
    }
    assert!(log
        .lock()
        .unwrap()
        .iter()
        .all(|r| r.headers.contains("Bearer live")));
    // Failures surface instead of reading as "no attachments".
    let err = g.attachments("broken").unwrap_err();
    assert!(
        err.to_string().contains("HTTP 500") && err.to_string().contains("ServerBusy"),
        "{err}"
    );
    let err = g.attachments("nobytes").unwrap_err();
    assert!(err.to_string().contains("x.txt"), "{err}");
    assert!(g
        .attachments("missing")
        .unwrap_err()
        .to_string()
        .contains("HTTP 404"));
    // One message brings at most 100 MB: the file past it is skipped with a
    // note and never fetched; smaller files after it still come.
    log.lock().unwrap().clear();
    let many = g.attachments("many").unwrap();
    let names: Vec<&str> = many["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["p1", "p2", "p4"]);
    let note = many["skipped"][0].as_str().unwrap();
    assert!(
        note.contains("part3.mp4") && note.contains("100.0 MB") && note.contains("per message"),
        "{note}"
    );
    assert!(
        !log.lock().unwrap().iter().any(|r| r.path.ends_with("/p3")),
        "the skipped file is never downloaded"
    );
    // The provider operation reports the same through the protocol.
    let (events, result) = run_with(
        json!({"op":"attachments","remote":"m/1","config":outlook(&url, &url)}),
        &[],
    );
    result.unwrap();
    assert_eq!(events[0]["attachments"][0]["name"], "invoice.pdf");
}

/// How the fixture's upload URL answers the last chunk of a file.
#[derive(Clone, Copy, PartialEq)]
enum Finish {
    /// 201 Created: the whole file is in place.
    Created,
    /// 200 with bytes still outstanding: the file is incomplete.
    Outstanding,
}

#[test]
fn graph_large_attachments_upload_into_a_draft_before_sending() {
    use base64::engine::general_purpose::STANDARD as B64;
    let fail_upload = Arc::new(Mutex::new(false));
    let finish = Arc::new(Mutex::new(Finish::Created));
    let send_status = Arc::new(Mutex::new(202u16));
    let (fail, fin, sent_as) = (fail_upload.clone(), finish.clone(), send_status.clone());
    let base = Arc::new(Mutex::new(String::new()));
    let b2 = base.clone();
    let (url, log) = http(move |r| {
        let base = b2.lock().unwrap().clone();
        let answer = match (r.method.as_str(), r.path.as_str()) {
            ("POST", "/v1.0/me/messages") => json!({"id":"draft/1"}),
            ("POST", "/v1.0/me/messages/orig/createReplyAll") => json!({"id":"draft/1"}),
            ("POST", "/v1.0/me/messages/draft%2F1/attachments") => json!({"id":"small"}),
            ("POST", "/v1.0/me/messages/draft%2F1/attachments/createUploadSession") => {
                if *fail.lock().unwrap() {
                    return (500, r#"{"error":{"code":"ServerBusy"}}"#.into());
                }
                json!({"uploadUrl":format!("{base}/upload/abc?sig=1")})
            }
            ("PUT", "/upload/abc?sig=1") => {
                // Like Graph: each chunk but the last is answered with the next
                // range expected; the last with 201 Created.
                let range = r.headers.to_lowercase();
                let range = range
                    .split("content-range: bytes ")
                    .nth(1)
                    .unwrap_or("")
                    .split("\r\n")
                    .next()
                    .unwrap_or("")
                    .to_owned();
                let (span, total) = range.split_once('/').unwrap();
                let end: u64 = span.split_once('-').unwrap().1.parse().unwrap();
                let total: u64 = total.trim().parse().unwrap();
                if end + 1 < total {
                    return (
                        200,
                        json!({"nextExpectedRanges":[format!("{}-", end + 1)]}).to_string(),
                    );
                }
                return match *fin.lock().unwrap() {
                    Finish::Created => (201, json!({}).to_string()),
                    Finish::Outstanding => (200, json!({"nextExpectedRanges":["0-"]}).to_string()),
                };
            }
            ("POST", "/v1.0/me/messages/draft%2F1/send") => {
                return (*sent_as.lock().unwrap(), String::new())
            }
            ("DELETE", "/v1.0/me/messages/draft%2F1") => return (204, String::new()),
            _ => return (404, r#"{"error":{"code":"ErrorItemNotFound"}}"#.into()),
        };
        (
            if r.method == "POST" && !r.path.ends_with("/send") {
                201
            } else {
                200
            },
            answer.to_string(),
        )
    });
    *base.lock().unwrap() = url.clone();
    let g = graph::Graph::new("live", &test_env(&url));
    let big: Vec<u8> = (0..(5u32 << 20)).map(|i| (i % 251) as u8).collect();
    let draft = json!({"to":"ann@x.test","subject":"Big","body":"See attached","attachments":[
        {"name":"small.txt","contentType":"text/plain","contentBytes":"aGk="},
        {"name":"video.mp4","contentType":"video/mp4","contentBytes":B64.encode(&big)}]});
    g.send(&draft).unwrap();
    let reqs = log.lock().unwrap().clone();
    let calls: Vec<(String, String)> = reqs
        .iter()
        .map(|r| (r.method.clone(), r.path.clone()))
        .collect();
    assert_eq!(calls[0], ("POST".into(), "/v1.0/me/messages".into()));
    assert_eq!(
        calls[1],
        (
            "POST".into(),
            "/v1.0/me/messages/draft%2F1/attachments".into()
        )
    );
    assert_eq!(
        calls[2],
        (
            "POST".into(),
            "/v1.0/me/messages/draft%2F1/attachments/createUploadSession".into()
        )
    );
    let puts: Vec<_> = reqs.iter().filter(|r| r.method == "PUT").collect();
    assert_eq!(puts.len(), 2, "5 MB goes up in two chunks");
    assert!(
        puts[0]
            .headers
            .to_lowercase()
            .contains(&format!("content-range: bytes 0-3932159/{}", big.len())),
        "{}",
        puts[0].headers
    );
    assert!(puts[1].headers.to_lowercase().contains(&format!(
        "content-range: bytes 3932160-{}/{}",
        big.len() - 1,
        big.len()
    )));
    let uploaded: usize = puts.iter().map(|p| p.body.len()).sum::<usize>();
    assert!(uploaded > 0);
    // The upload URL carries its own authorization; the sign-in token never goes there.
    assert!(puts
        .iter()
        .all(|p| !p.headers.to_lowercase().contains("authorization")));
    assert_eq!(
        calls.last().unwrap(),
        &(
            "POST".to_owned(),
            "/v1.0/me/messages/draft%2F1/send".to_owned()
        )
    );
    assert!(
        !calls.iter().any(|c| c.0 == "DELETE"),
        "a sent draft is not deleted"
    );
    let created: Value = serde_json::from_str(&reqs[0].body).unwrap();
    assert_eq!(
        created["toRecipients"][0]["emailAddress"]["address"],
        "ann@x.test"
    );
    assert!(
        created.get("attachments").is_none(),
        "files go up separately"
    );
    let small: Value = serde_json::from_str(&reqs[1].body).unwrap();
    assert_eq!(small["name"], "small.txt");
    let session: Value = serde_json::from_str(&reqs[2].body).unwrap();
    assert_eq!(
        session["AttachmentItem"],
        json!({"attachmentType":"file","name":"video.mp4","size":big.len(),"contentType":"video/mp4"})
    );

    // Replies start from Graph's own reply draft.
    log.lock().unwrap().clear();
    let mut reply = draft.clone();
    reply["replyRemote"] = json!("orig");
    reply["replyMethod"] = json!("replyAll");
    reply["html"] = json!("<img src=\"cid:small\"><img src=\"cid:large\">");
    for (index, id) in ["small", "large"].into_iter().enumerate() {
        reply["attachments"][index]["isInline"] = json!(true);
        reply["attachments"][index]["contentId"] = json!(id);
    }
    g.send(&reply).unwrap();
    {
        let requests = log.lock().unwrap();
        let small: Value = serde_json::from_str(&requests[1].body).unwrap();
        let large: Value = serde_json::from_str(&requests[2].body).unwrap();
        assert_eq!(small["isInline"], true);
        assert_eq!(small["contentId"], "small");
        assert_eq!(large["AttachmentItem"]["isInline"], true);
        assert_eq!(large["AttachmentItem"]["contentId"], "large");
    }
    assert_eq!(
        log.lock().unwrap()[0].path,
        "/v1.0/me/messages/orig/createReplyAll"
    );

    let calls = || -> Vec<(String, String)> {
        log.lock()
            .unwrap()
            .iter()
            .map(|r| (r.method.clone(), r.path.clone()))
            .collect()
    };
    let deleted = |calls: &[(String, String)]| {
        calls.last()
            == Some(&(
                "DELETE".to_owned(),
                "/v1.0/me/messages/draft%2F1".to_owned(),
            ))
    };
    let sent = |calls: &[(String, String)]| calls.iter().any(|c| c.1.ends_with("/send"));

    // The last chunk answered 200 with bytes outstanding: the file is not
    // whole, so nothing is sent and the server draft is removed.
    log.lock().unwrap().clear();
    *finish.lock().unwrap() = Finish::Outstanding;
    let err = g.send(&draft).unwrap_err();
    assert!(err.downcast_ref::<Uncertain>().is_none(), "{err}");
    assert!(err.to_string().contains("video.mp4"), "{err}");
    assert!(!sent(&calls()) && deleted(&calls()), "{:?}", calls());
    *finish.lock().unwrap() = Finish::Created;

    // A failed upload sends nothing, is safe to retry and removes the server draft.
    log.lock().unwrap().clear();
    *fail_upload.lock().unwrap() = true;
    let err = g.send(&draft).unwrap_err();
    assert!(err.downcast_ref::<Uncertain>().is_none(), "{err}");
    assert!(!sent(&calls()) && deleted(&calls()), "{:?}", calls());
    *fail_upload.lock().unwrap() = false;

    // Microsoft clearly refused the final send: nothing went out, so the
    // server draft is removed too.
    for refused in [400u16, 403, 429] {
        log.lock().unwrap().clear();
        *send_status.lock().unwrap() = refused;
        let err = g.send(&draft).unwrap_err();
        assert!(
            err.downcast_ref::<Uncertain>().is_none(),
            "HTTP {refused}: {err}"
        );
        assert!(
            sent(&calls()) && deleted(&calls()),
            "HTTP {refused}: {:?}",
            calls()
        );
    }
    // An uncertain outcome keeps the server draft and says where it is.
    for unclear in [408u16, 500, 503, 200, 0] {
        log.lock().unwrap().clear();
        *send_status.lock().unwrap() = unclear;
        let err = g.send(&draft).unwrap_err();
        assert!(
            err.downcast_ref::<Uncertain>().is_some(),
            "HTTP {unclear}: {err}"
        );
        assert!(err.to_string().contains("Drafts"), "{err}");
        assert!(
            !calls().iter().any(|c| c.0 == "DELETE"),
            "HTTP {unclear}: {:?}",
            calls()
        );
    }
}

#[test]
fn graph_routes_messages_by_their_request_size_not_their_file_size() {
    use base64::engine::general_purpose::STANDARD as B64;
    let (url, log) = http(|r| match (r.method.as_str(), r.path.as_str()) {
        ("POST", "/v1.0/me/sendMail") => (202, String::new()),
        ("POST", "/v1.0/me/messages") => (201, json!({"id":"d"}).to_string()),
        ("POST", "/v1.0/me/messages/d/attachments") => (201, json!({"id":"a"}).to_string()),
        ("POST", "/v1.0/me/messages/d/send") => (202, String::new()),
        _ => (404, r#"{"error":{"code":"ErrorItemNotFound"}}"#.into()),
    });
    let g = graph::Graph::new("live", &test_env(&url));
    let file = |name: &str, size: usize| json!({"name":name,"contentType":"application/pdf","contentBytes":B64.encode(vec![7u8; size])});
    // 2.8 MB of files is under 3 MB, but about 3.7 MB once in base64: too
    // large for one request, so it goes through a draft. Each file is under
    // 3 MB, so each is added in one request rather than an upload session.
    let draft = json!({"to":"a@x.test","subject":"Two","body":"b","attachments":[file("a.pdf", 1_400_000), file("b.pdf", 1_400_000)]});
    g.send(&draft).unwrap();
    let paths: Vec<String> = log.lock().unwrap().iter().map(|r| r.path.clone()).collect();
    assert_eq!(
        paths,
        [
            "/v1.0/me/messages",
            "/v1.0/me/messages/d/attachments",
            "/v1.0/me/messages/d/attachments",
            "/v1.0/me/messages/d/send"
        ]
    );
    // A small message still goes in one request.
    log.lock().unwrap().clear();
    g.send(&json!({"to":"a@x.test","subject":"One","body":"b","attachments":[file("a.pdf", 1_000_000)]})).unwrap();
    let reqs = log.lock().unwrap().clone();
    assert_eq!(reqs.len(), 1);
    assert_eq!(reqs[0].path, "/v1.0/me/sendMail");
    assert!(reqs[0].body.len() < 3 << 20);
}

#[test]
fn graph_small_attachment_posts_must_be_created_with_an_id() {
    use base64::engine::general_purpose::STANDARD as B64;
    let answer = Arc::new(Mutex::new((201u16, json!({"id":"a"}).to_string())));
    let a2 = answer.clone();
    let (url, log) = http(move |r| match (r.method.as_str(), r.path.as_str()) {
        ("POST", "/v1.0/me/messages") => (201, json!({"id":"d"}).to_string()),
        ("POST", "/v1.0/me/messages/d/attachments") => a2.lock().unwrap().clone(),
        ("POST", "/v1.0/me/messages/d/send") => (202, String::new()),
        ("DELETE", "/v1.0/me/messages/d") => (204, String::new()),
        _ => (404, r#"{"error":{"code":"ErrorItemNotFound"}}"#.into()),
    });
    let g = graph::Graph::new("live", &test_env(&url));
    let file = |name: &str| json!({"name":name,"contentType":"application/pdf","contentBytes":B64.encode(vec![7u8; 1_400_000])});
    // Too large for one request together, so each file is added to a server draft.
    let draft = json!({"to":"a@x.test","subject":"Two","body":"b","attachments":[file("a.pdf"), file("b.pdf")]});
    g.send(&draft).unwrap();
    // Any other success, or one without the new attachment's id, is not proof:
    // nothing is sent and the server draft is removed.
    for odd in [
        (200, json!({"id":"a"}).to_string()),
        (202, String::new()),
        (201, json!({}).to_string()),
        (201, json!({"id":""}).to_string()),
        (201, "not json".to_owned()),
    ] {
        log.lock().unwrap().clear();
        *answer.lock().unwrap() = odd.clone();
        let err = g.send(&draft).unwrap_err();
        assert!(err.downcast_ref::<Uncertain>().is_none(), "{odd:?}: {err}");
        let calls: Vec<(String, String)> = log
            .lock()
            .unwrap()
            .iter()
            .map(|r| (r.method.clone(), r.path.clone()))
            .collect();
        assert!(
            !calls.iter().any(|c| c.1.ends_with("/send")),
            "{odd:?}: {calls:?}"
        );
        assert_eq!(
            calls.last().unwrap(),
            &("DELETE".to_owned(), "/v1.0/me/messages/d".to_owned()),
            "{odd:?}"
        );
    }
}

#[test]
fn graph_files_of_3_mb_or_more_use_an_upload_session_and_smaller_ones_one_post() {
    use base64::engine::general_purpose::STANDARD as B64;
    let base = Arc::new(Mutex::new(String::new()));
    let b2 = base.clone();
    let (url, log) = http(move |r| {
        let base = b2.lock().unwrap().clone();
        match (r.method.as_str(), r.path.as_str()) {
            ("POST", "/v1.0/me/messages") => (201, json!({"id":"d"}).to_string()),
            ("POST", "/v1.0/me/messages/d/attachments") => (201, json!({"id":"a"}).to_string()),
            ("POST", "/v1.0/me/messages/d/attachments/createUploadSession") => (
                201,
                json!({"uploadUrl":format!("{base}/upload/s")}).to_string(),
            ),
            ("PUT", "/upload/s") => (201, json!({}).to_string()),
            ("POST", "/v1.0/me/messages/d/send") => (202, String::new()),
            _ => (404, r#"{"error":{"code":"ErrorItemNotFound"}}"#.into()),
        }
    });
    *base.lock().unwrap() = url.clone();
    let g = graph::Graph::new("live", &test_env(&url));
    let file = |name: &str, size: usize| json!({"name":name,"contentType":"application/pdf","contentBytes":B64.encode(vec![7u8; size])});
    // As Microsoft documents: 3 MB or more goes up in a session; a 2.8 MB
    // file (3.73 MB in base64) is still one POST, under the 4 MB limit.
    let draft = json!({"to":"a@x.test","subject":"Two","body":"b","attachments":[file("big.pdf", 3 << 20), file("fits.pdf", 2_800_000)]});
    g.send(&draft).unwrap();
    let reqs = log.lock().unwrap().clone();
    let paths: Vec<&str> = reqs.iter().map(|r| r.path.as_str()).collect();
    assert_eq!(
        paths,
        [
            "/v1.0/me/messages",
            "/v1.0/me/messages/d/attachments/createUploadSession",
            "/upload/s",
            "/v1.0/me/messages/d/attachments",
            "/v1.0/me/messages/d/send"
        ]
    );
    assert!(
        reqs.iter().all(|r| r.body.len() < 4 << 20),
        "no request passes Graph's 4 MB limit"
    );
    let session: Value = serde_json::from_str(&reqs[1].body).unwrap();
    assert_eq!(session["AttachmentItem"]["size"], 3 << 20);
}

#[test]
fn graph_downloads_trust_no_listed_size() {
    use base64::engine::general_purpose::STANDARD as B64;
    let (url, log) = http(move |r| {
        let entry = |id: &str, size: Value| json!({"@odata.type":"#microsoft.graph.fileAttachment","id":id,"name":format!("{id}.txt"),"size":size});
        let answer = match (r.method.as_str(), r.path.split('?').next().unwrap()) {
            ("GET", "/v1.0/me/messages/m/attachments") => json!({"value":[
                entry("nosize", Value::Null), entry("badsize", json!("big")), entry("negative", json!(-5)),
                // Each claims 1,500 bytes but answers with far more.
                entry("liar1", json!(1500)), entry("liar2", json!(1500)), entry("liar3", json!(1500)), entry("liar4", json!(1500)),
                entry("honest", json!(100))]}),
            ("GET", p) if p.contains("/liar") => {
                json!({"name":"liar.txt","contentBytes":B64.encode(vec![1u8; 30_000])})
            }
            ("GET", p) if p.ends_with("/honest") => {
                json!({"name":"honest.txt","contentBytes":B64.encode(vec![2u8; 100])})
            }
            _ => return (404, r#"{"error":{"code":"ErrorItemNotFound"}}"#.into()),
        };
        (200, answer.to_string())
    });
    let g = graph::Graph::new("live", &test_env(&url));
    // 3,000 bytes per message and 200 bytes of JSON room per file: 7,200
    // bytes may come in for the whole message.
    let found = g.attachments_within("m", 3000, 200).unwrap();
    let names: Vec<&str> = found["attachments"]
        .as_array()
        .unwrap()
        .iter()
        .map(|a| a["name"].as_str().unwrap())
        .collect();
    assert_eq!(names, ["honest.txt"]);
    let skipped: Vec<&str> = found["skipped"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap())
        .collect();
    assert_eq!(skipped.len(), 7, "{skipped:?}");
    for (note, name) in skipped.iter().zip(["nosize", "badsize", "negative"]) {
        assert!(note.contains(name) && note.contains("size"), "{note}");
    }
    for note in &skipped[3..6] {
        assert!(note.contains("larger than Microsoft said"), "{note}");
    }
    // Three rejected answers used up the message's allowance: the fourth
    // liar is never fetched, though nothing was kept.
    assert!(
        skipped[6].contains("liar4") && skipped[6].contains("per message"),
        "{}",
        skipped[6]
    );
    let requested: Vec<String> = log.lock().unwrap().iter().map(|r| r.path.clone()).collect();
    for never in ["/nosize", "/badsize", "/negative", "/liar4"] {
        assert!(
            !requested.iter().any(|p| p.ends_with(never)),
            "{never} in {requested:?}"
        );
    }
}

#[test]
fn imap_junk_folder_is_the_special_use_one_else_a_top_level_one_named_junk_or_spam() {
    let cert = cert();
    let connect = |listed: &[&str], namespace: Option<(&str, &str)>| {
        let state = Arc::new(Mutex::new(ImapState {
            listed: listed.iter().map(|l| l.to_string()).collect(),
            namespace: namespace.map(|(p, d)| (p.to_owned(), d.to_owned())),
            ..Default::default()
        }));
        let port = imap(cert.server.clone(), state);
        let (events, result) =
            run_with(json!({"op":"connect","config":proton(&cert, port, 1)}), &[]);
        result.unwrap();
        events[0]["account"]["folders"].as_array().unwrap().clone()
    };
    let role = |folders: &[Value], id: &str| {
        folders
            .iter()
            .find(|f| f["id"] == id)
            .map(|f| val(f, "/role"))
            .unwrap()
    };
    let junk = |folders: &[Value]| {
        folders
            .iter()
            .filter(|f| f["role"] == "junk")
            .cloned()
            .collect::<Vec<_>>()
    };
    // \Junk wins over a folder only named like one.
    let flagged = connect(
        &[
            r#"(\HasNoChildren) "/" "Spam""#,
            r#"(\HasNoChildren \Junk) "/" "Bulk""#,
        ],
        None,
    );
    assert_eq!(
        (role(&flagged, "Spam"), role(&flagged, "Bulk")),
        ("".to_owned(), "junk".to_owned())
    );
    // Without one, a top-level folder named Junk or Spam; never a user's nested folder.
    let named = connect(
        &[
            r#"(\HasNoChildren) "/" "Projects/Spam""#,
            r#"(\HasNoChildren) "/" "INBOX/Spam""#,
            r#"(\HasNoChildren) "/" "Junk""#,
        ],
        None,
    );
    assert_eq!(role(&named, "Projects/Spam"), "");
    assert_eq!(role(&named, "INBOX/Spam"), "");
    assert_eq!(
        junk(&named),
        [json!({"id":"Junk","name":"Junk","role":"junk","roleSource":"name","parentFolderId":""})]
    );
    // Only nested ones: none is Junk; Bareed names one to create when needed.
    let nested = connect(&[r#"(\HasNoChildren) "/" "Projects/Spam""#], None);
    assert_eq!(role(&nested, "Projects/Spam"), "");
    assert_eq!(
        junk(&nested),
        [json!({"id":"Junk","name":"Junk","role":"junk","roleSource":"name","synthetic":true})]
    );
    // Where the personal namespace is "INBOX.", Junk sits right under it.
    let dotted = connect(
        &[
            r#"(\HasNoChildren) "." "INBOX.Projects.Spam""#,
            r#"(\HasNoChildren) "." "INBOX.Spam""#,
        ],
        Some(("INBOX.", ".")),
    );
    assert_eq!(role(&dotted, "INBOX.Projects.Spam"), "");
    assert_eq!(role(&dotted, "INBOX.Spam"), "junk");
    let missing = connect(
        &[r#"(\HasNoChildren) "." "INBOX.Projects.Spam""#],
        Some(("INBOX.", ".")),
    );
    assert_eq!(
        junk(&missing),
        [
            json!({"id":"INBOX.Junk","name":"INBOX.Junk","role":"junk","roleSource":"name","synthetic":true})
        ]
    );
}

#[test]
fn imap_sync_skips_a_junk_folder_the_server_lacks() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState::default()));
    let port = imap(cert.server.clone(), state);
    let (events, result) = run_with(
        json!({"op":"sync","config":proton(&cert, port, 1),"cursors":{}}),
        &[json!([]), json!([])],
    );
    result.unwrap();
    let begun: Vec<String> = events
        .iter()
        .filter_map(|e| e["begin"].as_str().map(str::to_owned))
        .collect();
    assert_eq!(begun, ["INBOX", "Archive"]);
    assert_eq!(
        events[0]["folders"].as_array().unwrap().last().unwrap()["synthetic"],
        true
    );
}

#[test]
fn imap_junk_moves_create_the_junk_folder_only_when_it_is_missing() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState::default()));
    let port = imap(cert.server.clone(), state.clone());
    let config = proton(&cert, port, 1);
    let key = imap::remote_key("INBOX", 42, 7);
    let junk = json!({"remote":key,"action":{"type":"move","value":"Junk","create":true}});
    let (events, result) = run_with(
        json!({"op":"queue","config":config}),
        &[junk.clone(), Value::Null],
    );
    result.unwrap();
    assert_eq!(events[1], json!({"remote":r#"["Junk",99,12]"#}));
    assert_eq!(state.lock().unwrap().created, ["Junk"]);
    assert_eq!(state.lock().unwrap().moved_to.as_deref(), Some("Junk"));
    // Now that it exists, the next move goes straight there.
    let (events, _) = run_with(json!({"op":"queue","config":config}), &[junk, Value::Null]);
    assert_eq!(events[1], json!({"remote":r#"["Junk",99,12]"#}));
    assert_eq!(state.lock().unwrap().created, ["Junk"]);
    // An ordinary move to a missing folder never creates it.
    state.lock().unwrap().moved_to = None;
    let (events, _) = run_with(
        json!({"op":"queue","config":config}),
        &[
            json!({"remote":key,"action":{"type":"move","value":"Elsewhere"}}),
            Value::Null,
        ],
    );
    assert_eq!(events[1], json!({"remote":r#"["Elsewhere",99,12]"#}));
    assert_eq!(state.lock().unwrap().created, ["Junk"]);
}

#[test]
fn imap_creates_junk_in_the_personal_namespace_and_reports_a_refusal_as_final() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        namespace: Some(("INBOX.".into(), ".".into())),
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let config = proton(&cert, port, 1);
    let key = imap::remote_key("INBOX", 42, 7);
    // A move queued before Bareed knew the namespace goes to INBOX.Junk.
    let (events, result) = run_with(
        json!({"op":"queue","config":config}),
        &[
            json!({"remote":key,"action":{"type":"move","value":"Junk","create":true}}),
            Value::Null,
        ],
    );
    result.unwrap();
    assert_eq!(events[1], json!({"remote":r#"["INBOX.Junk",99,12]"#}));
    assert_eq!(state.lock().unwrap().created, ["INBOX.Junk"]);
    assert_eq!(
        state.lock().unwrap().moved_to.as_deref(),
        Some("INBOX.Junk")
    );
    // A server that refuses to create it: the refusal is final, unlike a lost connection.
    let state = Arc::new(Mutex::new(ImapState {
        refuse_create: true,
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let (events, result) = run_with(
        json!({"op":"queue","config":proton(&cert, port, 1)}),
        &[
            json!({"remote":key,"action":{"type":"move","value":"Junk","create":true}}),
            json!({"remote":imap::remote_key("INBOX", 41, 7),"action":{"type":"mark read"}}),
            Value::Null,
        ],
    );
    result.unwrap();
    assert!(
        val(&events[1], "/error").contains("can't be created"),
        "{}",
        events[1]
    );
    assert_eq!(events[1]["refused"], true);
    assert!(val(&events[2], "/error").contains("UID changed"));
    assert_eq!(
        events[2].get("refused"),
        None,
        "a stale UID isn't a refusal by the server"
    );
    assert_eq!(
        events[2]["gone"], true,
        "the queue looks for the message instead"
    );
    assert_eq!(state.lock().unwrap().moved_to, None);
}

/// Replays `jobs` on a fresh IMAP fixture; returns the answers after
/// "ready" and the fixture's state.
fn imap_queue(state: ImapState, jobs: &[Value]) -> (Vec<Value>, Arc<Mutex<ImapState>>) {
    imap_queue_with(state, json!({}), jobs)
}
/// [`imap_queue`] for an account whose configuration also has `extra`'s
/// fields, such as the folders its syncs listed.
fn imap_queue_with(
    state: ImapState,
    extra: Value,
    jobs: &[Value],
) -> (Vec<Value>, Arc<Mutex<ImapState>>) {
    let cert = cert();
    let state = Arc::new(Mutex::new(state));
    let port = imap(cert.server.clone(), state.clone());
    let mut input = jobs.to_vec();
    input.push(Value::Null);
    let mut config = proton(&cert, port, 1);
    for (k, v) in extra.as_object().unwrap() {
        config[k] = v.clone();
    }
    let (events, result) = run_with(json!({"op":"queue","config":config}), &input);
    result.unwrap();
    assert_eq!(events.last(), Some(&json!({"ok":true})));
    (events[1..events.len() - 1].to_vec(), state)
}

#[test]
fn imap_refusals_are_final_only_for_bad_and_codes_that_say_so() {
    let key = imap::remote_key("INBOX", 42, 7);
    let archive = json!({"remote":key,"action":{"type":"move","value":"Archive"}});
    for (reply, outcome) in [
        ("NO [INUSE] Mailbox in use", "retry"),
        ("NO [LIMIT] Too many moves", "retry"),
        ("NO [OVERQUOTA] Over quota", "retry"),
        ("NO [UNAVAILABLE] Try later", "retry"),
        ("NO [SERVERBUG] Oops", "retry"),
        ("NO Server busy", "retry"),
        ("NO [NONEXISTENT] No such mailbox", "refused"),
        ("NO [NOPERM] Not allowed", "refused"),
        ("NO [CANNOT] Can't do that", "refused"),
        ("BAD Invalid arguments", "refused"),
    ] {
        let (answers, state) = imap_queue(
            ImapState {
                move_replies: [reply.to_owned()].into(),
                ..Default::default()
            },
            &[archive.clone()],
        );
        let got = if answers[0]["refused"] == true {
            "refused"
        } else if answers[0]["gone"] == true {
            "gone"
        } else {
            "retry"
        };
        assert_eq!(got, outcome, "{reply}: {}", answers[0]);
        assert!(
            val(&answers[0], "/error").ends_with(reply.split_once(' ').unwrap().1),
            "{}",
            answers[0]
        );
        assert_eq!(state.lock().unwrap().moves, ["Archive"]);
    }
    // [TRYCREATE] for a folder the user has: it was removed on purpose,
    // and a move doesn't bring it back.
    let (answers, state) = imap_queue(
        ImapState {
            move_replies: ["NO [TRYCREATE] No such mailbox".to_owned()].into(),
            ..Default::default()
        },
        &[archive.clone()],
    );
    assert_eq!(answers[0]["refused"], true, "{}", answers[0]);
    let after = state.lock().unwrap();
    assert_eq!((after.created.len(), after.moves.len()), (0, 1));
    drop(after);
    // For Bareed's own Junk folder: created, and the move tried once more.
    let junk_listed = vec![r#"(\HasNoChildren) "/" "Junk""#.to_owned()];
    let junk = json!({"remote":key,"action":{"type":"move","value":"Junk","create":true}});
    let (answers, state) = imap_queue(
        ImapState {
            move_replies: ["NO [TRYCREATE] No such mailbox".to_owned()].into(),
            listed: junk_listed.clone(),
            ..Default::default()
        },
        &[junk.clone()],
    );
    assert_eq!(answers, [json!({"remote":r#"["Junk",99,12]"#})]);
    let after = state.lock().unwrap();
    assert_eq!(
        (after.created.clone(), after.moves.len()),
        (vec!["Junk".to_owned()], 2)
    );
    drop(after);
    // ...and a server that won't create it refuses the move for good.
    let (answers, _) = imap_queue(
        ImapState {
            move_replies: ["NO [TRYCREATE] No such mailbox".to_owned()].into(),
            listed: junk_listed,
            refuse_create: true,
            ..Default::default()
        },
        &[junk.clone()],
    );
    assert_eq!(answers[0]["refused"], true, "{}", answers[0]);
    // A CREATE refused without a final reason leaves the move queued, as
    // the same answer to the move would.
    for (reply, outcome) in [
        ("NO [XUNKNOWN] Odd", "retry"),
        ("NO Server busy", "retry"),
        ("NO [INUSE] Busy", "retry"),
        ("NO [NOPERM] Not allowed", "refused"),
        ("BAD Nope", "refused"),
    ] {
        let (answers, state) = imap_queue(
            ImapState {
                create_reply: Some(reply.into()),
                ..Default::default()
            },
            &[junk.clone()],
        );
        let got = if answers[0]["refused"] == true {
            "refused"
        } else if answers[0]["error"].is_string() {
            "retry"
        } else {
            "ok"
        };
        assert_eq!(got, outcome, "{reply}: {}", answers[0]);
        assert!(state.lock().unwrap().moves.is_empty());
    }
    // A mailbox that exists already is no failure to create one.
    let junk = json!({"remote":key,"action":{"type":"move","value":"Junk","create":true}});
    let (answers, state) = imap_queue(
        ImapState {
            create_reply: Some("NO [ALREADYEXISTS] Mailbox exists".into()),
            ..Default::default()
        },
        &[junk],
    );
    assert_eq!(answers, [json!({"remote":r#"["Junk",99,12]"#})]);
    assert_eq!(state.lock().unwrap().moved_to.as_deref(), Some("Junk"));
}

/// The invoice as sync stores it.
fn invoice_record() -> Value {
    let date = chrono::DateTime::parse_from_str(INVOICE_DATE, "%d-%b-%Y %H:%M:%S %z").unwrap();
    mime::read(INVOICE, date)
}

#[test]
fn imap_locates_a_message_by_uid_then_by_its_identity_else_reports_it_gone() {
    let key = imap::remote_key("INBOX", 42, 7);
    let locate = json!({"reconcile":true,"remote":key,"message":invoice_record()});
    let (answers, _) = imap_queue(ImapState::default(), &[locate.clone()]);
    assert_eq!(answers, [json!({"remote":key,"folder":"INBOX"})]);
    // Moved by another client: found by its Message-ID, subject, sender and date.
    let (answers, _) = imap_queue(
        ImapState {
            elsewhere: Some("Archive".into()),
            ..Default::default()
        },
        &[locate.clone()],
    );
    assert_eq!(
        answers,
        [json!({"remote":r#"["Archive",99,12]"#,"folder":"Archive"})]
    );
    // Deleted: no folder has its Message-ID.
    let (answers, _) = imap_queue(
        ImapState {
            deleted: true,
            ..Default::default()
        },
        &[locate.clone()],
    );
    assert_eq!(answers, [json!({"gone":true})]);
}

#[test]
fn imap_locate_is_unsure_rather_than_gone_or_wrong_when_it_cannot_tell() {
    let key = imap::remote_key("INBOX", 42, 7);
    let locate = json!({"reconcile":true,"remote":key,"message":invoice_record()});
    let unsure = |answers: &[Value]| {
        answers.len() == 1 && answers[0]["unsure"].is_string() && answers[0].get("gone").is_none()
    };
    // Without a Message-ID there is nothing to confirm it gone by.
    let (answers, _) = imap_queue(
        ImapState {
            elsewhere: Some("Archive".into()),
            ..Default::default()
        },
        &[json!({"reconcile":true,"remote":key,"message":{}})],
    );
    assert!(unsure(&answers), "{answers:?}");
    let (answers, _) = imap_queue(
        ImapState {
            deleted: true,
            ..Default::default()
        },
        &[json!({"reconcile":true,"remote":key,"message":{"subject":"x"}})],
    );
    assert!(unsure(&answers), "{answers:?}");
    // Another message shares its Message-ID: not taken for it, and not proof it's gone.
    let impostor = b"From: Someone <else@example.test>\r\nSubject: Other\r\nMessage-ID: <invoice-07@example.test>\r\n\r\nHi".to_vec();
    let (answers, _) = imap_queue(
        ImapState {
            deleted: true,
            extra: vec![("Archive".into(), 30, impostor.clone(), INVOICE_DATE.into())],
            ..Default::default()
        },
        &[locate.clone()],
    );
    assert!(unsure(&answers), "{answers:?}");
    // ...nor is it picked over the real one.
    let (answers, _) = imap_queue(
        ImapState {
            elsewhere: Some("Archive".into()),
            extra: vec![("INBOX".into(), 30, impostor, INVOICE_DATE.into())],
            ..Default::default()
        },
        &[locate.clone()],
    );
    assert_eq!(
        answers,
        [json!({"remote":r#"["Archive",99,12]"#,"folder":"Archive"})]
    );
    // Two exact copies in folders of their own: which one is Bareed's can't be told.
    let (answers, _) = imap_queue(
        ImapState {
            elsewhere: Some("Archive".into()),
            listed: vec![r#"(\HasNoChildren) "/" "Copies""#.into()],
            extra: vec![("Copies".into(), 5, INVOICE.to_vec(), INVOICE_DATE.into())],
            ..Default::default()
        },
        &[locate.clone()],
    );
    assert!(unsure(&answers), "{answers:?}");
    // A copy in a folder that mirrors others (\All) proves it isn't gone,
    // and is where it is when no other folder has it...
    let all = vec![r#"(\HasNoChildren \All) "/" "All Mail""#.to_owned()];
    let (answers, _) = imap_queue(
        ImapState {
            elsewhere: Some("All Mail".into()),
            listed: all.clone(),
            ..Default::default()
        },
        &[locate.clone()],
    );
    assert_eq!(
        answers,
        [json!({"remote":r#"["All Mail",99,12]"#,"folder":"All Mail"})]
    );
    // ...but the folder of its own wins when there is one.
    let (answers, _) = imap_queue(
        ImapState {
            elsewhere: Some("Archive".into()),
            listed: all,
            extra: vec![("All Mail".into(), 40, INVOICE.to_vec(), INVOICE_DATE.into())],
            ..Default::default()
        },
        &[locate],
    );
    assert_eq!(
        answers,
        [json!({"remote":r#"["Archive",99,12]"#,"folder":"Archive"})]
    );
}

#[test]
fn imap_locate_is_unsure_when_a_candidate_could_not_be_checked() {
    let key = imap::remote_key("INBOX", 42, 7);
    let locate = json!({"reconcile":true,"remote":key,"message":invoice_record()});
    let unsure = |answers: &[Value]| {
        answers.len() == 1
            && answers[0]["unsure"].is_string()
            && answers[0].get("remote").is_none()
            && answers[0].get("gone").is_none()
    };
    let bulk = vec![r#"(\HasNoChildren) "/" "Bulk""#.to_owned()];
    // Moved to Archive, but Bulk has more messages with its Message-ID than
    // are worth reading: one of them may be another exact copy, so Archive
    // isn't proven the only place.
    let crowd: Vec<_> = (1..=9)
        .map(|uid| {
            (
                "Bulk".to_owned(),
                uid,
                INVOICE.to_vec(),
                INVOICE_DATE.to_owned(),
            )
        })
        .collect();
    let (answers, _) = imap_queue(
        ImapState {
            elsewhere: Some("Archive".into()),
            listed: bulk.clone(),
            extra: crowd.clone(),
            ..Default::default()
        },
        &[locate.clone()],
    );
    assert!(unsure(&answers), "{answers:?}");
    // ...and deleted, those unchecked candidates aren't proof it's gone.
    let (answers, _) = imap_queue(
        ImapState {
            deleted: true,
            listed: bulk.clone(),
            extra: crowd,
            ..Default::default()
        },
        &[locate.clone()],
    );
    assert!(unsure(&answers), "{answers:?}");
    // A candidate whose headers didn't come back isn't counted as another message.
    let copy = vec![(
        "Bulk".to_owned(),
        5,
        INVOICE.to_vec(),
        INVOICE_DATE.to_owned(),
    )];
    let (answers, _) = imap_queue(
        ImapState {
            deleted: true,
            listed: bulk.clone(),
            extra: copy.clone(),
            headerless: true,
            ..Default::default()
        },
        &[locate.clone()],
    );
    assert!(unsure(&answers), "{answers:?}");
    let (answers, _) = imap_queue(
        ImapState {
            elsewhere: Some("Archive".into()),
            listed: bulk.clone(),
            extra: copy,
            headerless: true,
            ..Default::default()
        },
        &[locate.clone()],
    );
    assert!(unsure(&answers), "{answers:?}");
    // A folder the server won't open may hold it, or another copy.
    for state in [
        ImapState {
            deleted: true,
            listed: bulk.clone(),
            refuse_open: vec!["Bulk".into()],
            ..Default::default()
        },
        ImapState {
            elsewhere: Some("Archive".into()),
            listed: bulk.clone(),
            refuse_open: vec!["Bulk".into()],
            ..Default::default()
        },
    ] {
        let (answers, _) = imap_queue(state, &[locate.clone()]);
        assert!(unsure(&answers), "{answers:?}");
    }
    // Every folder checked: found, or gone, as before.
    let (answers, _) = imap_queue(
        ImapState {
            elsewhere: Some("Archive".into()),
            listed: bulk.clone(),
            ..Default::default()
        },
        &[locate.clone()],
    );
    assert_eq!(
        answers,
        [json!({"remote":r#"["Archive",99,12]"#,"folder":"Archive"})]
    );
    let (answers, _) = imap_queue(
        ImapState {
            deleted: true,
            listed: bulk,
            ..Default::default()
        },
        &[locate],
    );
    assert_eq!(answers, [json!({"gone":true})]);
}

#[test]
fn imap_locate_says_gone_only_after_a_credible_complete_folder_list() {
    let key = imap::remote_key("INBOX", 42, 7);
    let locate = json!({"reconcile":true,"remote":key,"message":invoice_record()});
    let unsure = |answers: &[Value]| {
        answers.len() == 1 && answers[0]["unsure"].is_string() && answers[0].get("gone").is_none()
    };
    let inbox = r#"(\HasNoChildren) "/" "INBOX""#.to_owned();
    let archive = r#"(\HasNoChildren \Archive) "/" "Archive""#.to_owned();
    for (lines, why) in [
        (vec![], "an empty LIST searched no folder"),
        (vec![archive.clone()], "no INBOX"),
        (
            vec![r#"(\Noselect) "/" "INBOX""#.to_owned(), archive.clone()],
            "an INBOX that can't be opened",
        ),
        (
            vec![
                inbox.clone(),
                archive.clone(),
                r#"(\HasNoChildren) "/""#.to_owned(),
            ],
            "a LIST line without a name",
        ),
        (
            vec![
                inbox.clone(),
                archive.clone(),
                r#"\HasNoChildren "/" "Lost""#.to_owned(),
            ],
            "a LIST line without a flag list",
        ),
        (
            vec![
                inbox.clone(),
                archive.clone(),
                r#"(\HasNoChildren "/" "Lost""#.to_owned(),
            ],
            "an unparsable LIST line",
        ),
    ] {
        let (answers, _) = imap_queue(
            ImapState {
                deleted: true,
                list_only: Some(lines),
                ..Default::default()
            },
            &[locate.clone()],
        );
        assert!(unsure(&answers), "{why}: {answers:?}");
    }
    // The folder Bareed last saw it in isn't listed (renamed, say): its
    // messages weren't searched, and a \All folder (which excludes Spam/Trash
    // on Gmail/Proton) must NOT waive that check.
    let in_old =
        json!({"reconcile":true,"remote":imap::remote_key("Old", 5, 3),"message":invoice_record()});
    let (answers, _) = imap_queue(
        ImapState {
            deleted: true,
            ..Default::default()
        },
        &[in_old.clone()],
    );
    assert!(unsure(&answers), "{answers:?}");
    let (answers, _) = imap_queue(
        ImapState {
            deleted: true,
            listed: vec![r#"(\HasNoChildren \All) "/" "All Mail""#.into()],
            ..Default::default()
        },
        &[in_old],
    );
    assert!(
        unsure(&answers),
        "\\All must not waive last folder check: {answers:?}"
    );
    // A complete list: gone.
    let (answers, _) = imap_queue(
        ImapState {
            deleted: true,
            list_only: Some(vec![inbox, archive]),
            ..Default::default()
        },
        &[locate],
    );
    assert_eq!(answers, [json!({"gone":true})]);
}

#[test]
fn imap_locate_is_unsure_when_a_candidate_has_no_valid_arrival_time() {
    let key = imap::remote_key("INBOX", 42, 7);
    let locate = json!({"reconcile":true,"remote":key,"message":invoice_record()});
    let unsure = |answers: &[Value]| {
        answers.len() == 1
            && answers[0]["unsure"].is_string()
            && answers[0].get("remote").is_none()
            && answers[0].get("gone").is_none()
    };
    let copies = vec![r#"(\HasNoChildren) "/" "Copies""#.to_owned()];
    // Moved to Archive; Copies has an exact copy whose INTERNALDATE is
    // missing or doesn't parse. Taken for "now", it would look like another
    // message, and Archive's would win though it may not be Bareed's.
    for (date, undated) in [
        (INVOICE_DATE, vec![5]),
        ("32-Foo-2026 99:00:00 +0000", vec![]),
        ("", vec![]),
    ] {
        let state = ImapState {
            elsewhere: Some("Archive".into()),
            listed: copies.clone(),
            extra: vec![("Copies".into(), 5, INVOICE.to_vec(), date.to_owned())],
            undated: undated.clone(),
            ..Default::default()
        };
        let (answers, _) = imap_queue(state, &[locate.clone()]);
        assert!(unsure(&answers), "{date:?} {undated:?}: {answers:?}");
        // ...nor is it proof that the message is gone.
        let state = ImapState {
            deleted: true,
            listed: copies.clone(),
            extra: vec![("Copies".into(), 5, INVOICE.to_vec(), date.to_owned())],
            undated,
            ..Default::default()
        };
        let (answers, _) = imap_queue(state, &[locate.clone()]);
        assert!(unsure(&answers), "{date:?}: {answers:?}");
    }
    // A candidate without a sender can't be compared either.
    let anonymous =
        b"Subject: Invoice-07.pdf\r\nMessage-ID: <invoice-07@example.test>\r\n\r\nAmount due"
            .to_vec();
    let (answers, _) = imap_queue(
        ImapState {
            elsewhere: Some("Archive".into()),
            listed: copies.clone(),
            extra: vec![("Copies".into(), 5, anonymous, INVOICE_DATE.into())],
            ..Default::default()
        },
        &[locate.clone()],
    );
    assert!(unsure(&answers), "{answers:?}");
    // Nor can Bareed's own copy without an arrival time.
    let mut ours = invoice_record();
    ours["receivedDateTime"] = json!("");
    let (answers, _) = imap_queue(
        ImapState {
            elsewhere: Some("Archive".into()),
            ..Default::default()
        },
        &[json!({"reconcile":true,"remote":key,"message":ours})],
    );
    assert!(unsure(&answers), "{answers:?}");
    // Every candidate dated: found as before.
    let (answers, _) = imap_queue(
        ImapState {
            elsewhere: Some("Archive".into()),
            listed: copies,
            undated: vec![99],
            ..Default::default()
        },
        &[locate],
    );
    assert_eq!(
        answers,
        [json!({"remote":r#"["Archive",99,12]"#,"folder":"Archive"})]
    );
}

#[test]
fn imap_locate_is_unsure_when_the_folder_list_lacks_a_folder_listed_before() {
    let key = imap::remote_key("INBOX", 42, 7);
    let locate = json!({"reconcile":true,"remote":key,"message":invoice_record()});
    let unsure = |answers: &[Value]| {
        answers.len() == 1 && answers[0]["unsure"].is_string() && answers[0].get("gone").is_none()
    };
    let inbox = r#"(\HasNoChildren) "/" "INBOX""#.to_owned();
    let archive = r#"(\HasNoChildren \Archive) "/" "Archive""#.to_owned();
    let known = json!({"knownFolders":{"INBOX":{},"Archive":{}}});
    // A valid LIST with only INBOX, the folder Bareed last saw it in: the
    // Archive the account listed before may hold it. Not gone.
    let (answers, _) = imap_queue_with(
        ImapState {
            deleted: true,
            list_only: Some(vec![inbox.clone()]),
            ..Default::default()
        },
        known.clone(),
        &[locate.clone()],
    );
    assert!(unsure(&answers), "{answers:?}");
    assert!(
        val(&answers[0], "/unsure").contains("Archive"),
        "{answers:?}"
    );
    // An account from before knownFolders: the folders its last sync listed.
    let folders = json!({"folders":[{"id":"INBOX","role":"inbox"},{"id":"Archive","role":"archive"},{"id":"Junk","role":"junk","synthetic":true}]});
    let (answers, _) = imap_queue_with(
        ImapState {
            deleted: true,
            list_only: Some(vec![inbox.clone()]),
            ..Default::default()
        },
        folders.clone(),
        &[locate.clone()],
    );
    assert!(unsure(&answers), "{answers:?}");
    // Listed again: gone. A Junk folder the server doesn't have yet isn't required.
    for extra in [known, folders] {
        let (answers, _) = imap_queue_with(
            ImapState {
                deleted: true,
                list_only: Some(vec![inbox.clone(), archive.clone()]),
                ..Default::default()
            },
            extra,
            &[locate.clone()],
        );
        assert_eq!(answers, [json!({"gone":true})]);
    }
}

#[test]
fn imap_locate_is_unsure_when_the_server_refuses_to_open_the_folder_it_was_in() {
    let key = imap::remote_key("INBOX", 42, 7);
    let locate = json!({"reconcile":true,"remote":key,"message":invoice_record()});
    for reply in [
        "NO [NOPERM] Not allowed",
        "NO [SERVERBUG] Can't open it now",
        "BAD Nope",
    ] {
        let (answers, _) = imap_queue(
            ImapState {
                elsewhere: Some("Archive".into()),
                refuse_open: vec!["INBOX".into()],
                refuse_open_reply: Some(reply.into()),
                ..Default::default()
            },
            &[locate.clone()],
        );
        assert_eq!(answers.len(), 1);
        assert!(
            answers[0].get("error").is_none()
                && answers[0].get("gone").is_none()
                && answers[0].get("remote").is_none(),
            "{reply}: {answers:?}"
        );
        assert!(
            val(&answers[0], "/unsure").contains("INBOX"),
            "{reply}: {answers:?}"
        );
    }
    // A connection that drops still fails the lookup.
    let (answers, _) = imap_queue(
        ImapState {
            elsewhere: Some("Archive".into()),
            hang_up_on_lookup: true,
            ..Default::default()
        },
        &[locate],
    );
    assert!(
        answers[0]["error"].is_string() && answers[0].get("unsure").is_none(),
        "{answers:?}"
    );
}

#[test]
fn imap_a_uid_counts_as_there_only_when_the_fetch_answer_carries_it() {
    // The server adds a FETCH line for another message (UID 99) unasked.
    let key = imap::remote_key("INBOX", 42, 7);
    let (answers, state) = imap_queue(
        ImapState {
            deleted: true,
            unsolicited: true,
            ..Default::default()
        },
        &[
            json!({"remote":key,"action":{"type":"move","value":"Archive"}}),
            json!({"reconcile":true,"remote":key,"message":invoice_record()}),
        ],
    );
    assert_eq!(answers[0]["gone"], true, "{}", answers[0]);
    assert_eq!(answers[1], json!({"gone":true}));
    assert!(state.lock().unwrap().moves.is_empty());
    // Still there: found as before.
    let (answers, _) = imap_queue(
        ImapState {
            unsolicited: true,
            ..Default::default()
        },
        &[json!({"reconcile":true,"remote":key,"message":invoice_record()})],
    );
    assert_eq!(answers, [json!({"remote":key,"folder":"INBOX"})]);
}

#[test]
fn graph_failures_are_final_gone_or_worth_retrying_by_status() {
    use super::{outcome, Outcome};
    let status = |code: u16, name: &str| -> Box<dyn std::error::Error> {
        Box::new(graph::Status(code, name.into()))
    };
    for (code, name, want) in [
        (400, "ErrorInvalidIdMalformed", Outcome::Refused),
        (403, "ErrorAccessDenied", Outcome::Refused),
        (403, "ApplicationThrottled", Outcome::Retry),
        (400, "ApplicationThrottled", Outcome::Retry),
        (
            400,
            "ErrorExceededMessageLimit MailboxConcurrency",
            Outcome::Retry,
        ),
        (400, "TooManyRequests", Outcome::Retry),
        (403, "MailboxConcurrency", Outcome::Retry),
        (400, "ErrorInvalidRequest", Outcome::Refused),
        (404, "ErrorItemNotFound", Outcome::Gone),
        (410, "", Outcome::Gone),
        (429, "TooManyRequests", Outcome::Retry),
        (500, "", Outcome::Retry),
        (503, "", Outcome::Retry),
    ] {
        assert_eq!(outcome(status(code, name).as_ref()), want, "{code} {name}");
    }
    let plain: Box<dyn std::error::Error> = "The mail server closed the connection.".into();
    assert_eq!(outcome(plain.as_ref()), Outcome::Retry);
}

#[test]
fn graph_maps_junkemail_and_junk_actions_move_then_report() {
    let (url, log) = http(|r| {
        let (method, path, query, _) = parts(r);
        let folder =
            |id: &str, name: &str| json!({"id":id,"displayName":name,"childFolderCount":0});
        match (method.as_str(), path.as_str()) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"inbox-id"}).to_string()),
            ("GET", "/v1.0/me/mailFolders/junkemail") => (200, json!({"id":"junk-id"}).to_string()),
            ("GET", "/v1.0/me/mailFolders") => (
                200,
                json!({"value":[folder("inbox-id", "Inbox"), folder("junk-id", "Junk Email")]})
                    .to_string(),
            ),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") => (
                404,
                json!({"error":{"code":"ErrorFolderNotFound"}}).to_string(),
            ),
            ("GET", "/v1.0/me/messages/m1") if query == "$select=parentFolderId" => {
                (200, json!({"parentFolderId":"inbox-id"}).to_string())
            }
            ("GET", "/v1.0/me/messages/m2") if query == "$select=parentFolderId" => {
                (200, json!({"parentFolderId":"junk-id"}).to_string())
            }
            // Already moved by an earlier attempt whose answer was lost.
            ("GET", "/v1.0/me/messages/m3") if query == "$select=parentFolderId" => {
                (200, json!({"parentFolderId":"junk-id"}).to_string())
            }
            ("POST", "/v1.0/me/messages/m1/move") => (
                201,
                json!({"id":"m1","parentFolderId":"junk-id"}).to_string(),
            ),
            ("POST", "/v1.0/me/messages/m2/move") => (
                201,
                json!({"id":"m2","parentFolderId":"inbox-id"}).to_string(),
            ),
            // Some mailboxes refuse reports: the move still stands.
            ("POST", "/v1.0/me/messages/m2/reportMessage") => (
                403,
                json!({"error":{"code":"ErrorAccessDenied"}}).to_string(),
            ),
            ("POST", p) if p.ends_with("/reportMessage") => (200, json!({"id":"m1"}).to_string()),
            _ => (
                404,
                json!({"error":{"code":"ErrorItemNotFound"}}).to_string(),
            ),
        }
    });
    let g = graph::Graph::new("live", &test_env(&url));
    let folders = g.folders().unwrap();
    assert_eq!(
        folders[1],
        json!({"id":"junk-id","name":"Junk Email","role":"junk","roleSource":"provider","verified":true,"parentFolderId":""})
    );
    log.lock().unwrap().clear();
    let (events, result) = run_with(
        json!({"op":"queue","config":outlook(&url, &url)}),
        &[
            json!({"remote":"m1","action":crate::junk::move_to("junk-id", Some("junk"))}),
            json!({"remote":"m2","action":{"type":"move","value":"inbox-id","report":"notJunk"}}),
            // Blocked senders' mail moves without a report.
            json!({"remote":"m1","action":crate::junk::move_to("junk-id", None)}),
            // A replay that finds the message moved already reports nothing again.
            json!({"remote":"m3","action":crate::junk::move_to("junk-id", Some("junk"))}),
            Value::Null,
        ],
    );
    result.unwrap();
    assert_eq!(
        &events[1..],
        [
            json!({"remote":"m1"}),
            json!({"remote":"m2"}),
            json!({"remote":"m1"}),
            json!({"remote":"m3"}),
            json!({"ok":true})
        ]
    );
    let sent: Vec<(String, String, Value)> = log
        .lock()
        .unwrap()
        .iter()
        .map(parts)
        .filter(|p| p.0 == "POST")
        .map(|p| (p.0, p.1, p.3))
        .collect();
    let post = |path: &str, body: Value| ("POST".to_owned(), path.to_owned(), body);
    assert_eq!(
        sent,
        [
            post(
                "/v1.0/me/messages/m1/move",
                json!({"destinationId":"junk-id"})
            ),
            post(
                "/v1.0/me/messages/m1/reportMessage",
                json!({"IsMessageMoveRequested":false,"ReportAction":"junk"})
            ),
            post(
                "/v1.0/me/messages/m2/move",
                json!({"destinationId":"inbox-id"})
            ),
            post(
                "/v1.0/me/messages/m2/reportMessage",
                json!({"IsMessageMoveRequested":false,"ReportAction":"notJunk"})
            ),
            post(
                "/v1.0/me/messages/m1/move",
                json!({"destinationId":"junk-id"})
            ),
        ]
    );
}

#[test]
fn imap_locate_normalizes_message_id_searches_both_forms_and_treats_odd_as_unsure() {
    let key = imap::remote_key("INBOX", 42, 7);
    let unsure = |answers: &[Value]| {
        answers.len() == 1 && answers[0]["unsure"].is_string() && answers[0].get("gone").is_none()
    };
    // Server has the message in Archive with no angle brackets around its Message-ID.
    let no_brackets = b"From: Bills <bills@example.test>\r\nSubject: Invoice-07.pdf\r\nMessage-ID: invoice-07@example.test\r\n\r\nAmount due".to_vec();
    let (answers, _) = imap_queue(
        ImapState {
            deleted: true,
            extra: vec![("Archive".into(), 14, no_brackets, INVOICE_DATE.into())],
            ..Default::default()
        },
        &[json!({"reconcile":true,"remote":key,"message":invoice_record()})],
    );
    assert_eq!(
        answers,
        [json!({"remote":r#"["Archive",99,14]"#,"folder":"Archive"})]
    );

    // Server has padding spaces inside angle brackets.
    let padded = b"From: Bills <bills@example.test>\r\nSubject: Invoice-07.pdf\r\nMessage-ID: <  invoice-07@example.test  >\r\n\r\nAmount due".to_vec();
    let (answers, _) = imap_queue(
        ImapState {
            deleted: true,
            extra: vec![("Archive".into(), 15, padded, INVOICE_DATE.into())],
            ..Default::default()
        },
        &[json!({"reconcile":true,"remote":key,"message":invoice_record()})],
    );
    assert_eq!(
        answers,
        [json!({"remote":r#"["Archive",99,15]"#,"folder":"Archive"})]
    );

    // Local copy itself has bare or padded Message-ID; server has standard bracketed header.
    for local_id in ["invoice-07@example.test", "  < invoice-07@example.test >  "] {
        let mut msg = invoice_record();
        msg["internetMessageId"] = json!(local_id);
        let (answers, _) = imap_queue(
            ImapState {
                elsewhere: Some("Archive".into()),
                ..Default::default()
            },
            &[json!({"reconcile":true,"remote":key,"message":msg})],
        );
        assert_eq!(
            answers,
            [json!({"remote":r#"["Archive",99,12]"#,"folder":"Archive"})],
            "{local_id}"
        );
    }

    // Empty or malformed/odd Message-IDs must always be `unsure`, never `gone`.
    for odd in [
        "",
        "<>",
        "<   >",
        "<unbalanced@example.test",
        "unbalanced@example.test>",
        "<a b@example.test>",
        "<a@x><b@x>",
    ] {
        let mut msg = invoice_record();
        msg["internetMessageId"] = json!(odd);
        let (answers, _) = imap_queue(
            ImapState {
                deleted: true,
                ..Default::default()
            },
            &[json!({"reconcile":true,"remote":key,"message":msg})],
        );
        assert!(unsure(&answers), "{odd:?}: {answers:?}");
    }

    // Odd/incomplete SEARCH response from the server must be `unsure`, never `gone`.
    let (answers, _) = imap_queue(
        ImapState {
            deleted: true,
            odd_search: true,
            ..Default::default()
        },
        &[json!({"reconcile":true,"remote":key,"message":invoice_record()})],
    );
    assert!(unsure(&answers), "{answers:?}");
}

#[test]
fn graph_resolves_junkemail_well_known_folder_and_returns_real_folder_id() {
    let (url, log) = http(|r| {
        let (method, path, query, _) = parts(r);
        match (method.as_str(), path.as_str()) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (
                200,
                json!({"id":"inbox-id","displayName":"Inbox"}).to_string(),
            ),
            ("GET", "/v1.0/me/mailFolders/junkemail") => (
                200,
                json!({"id":"real-junk-id","displayName":"Junk Email"}).to_string(),
            ),
            // `/me/mailFolders` omits the junk folder (e.g. hidden), yet well-known lookup resolved it.
            ("GET", "/v1.0/me/mailFolders") => (
                200,
                json!({"value":[{"id":"inbox-id","displayName":"Inbox","childFolderCount":0}]})
                    .to_string(),
            ),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") => (
                404,
                json!({"error":{"code":"ErrorFolderNotFound"}}).to_string(),
            ),
            ("GET", "/v1.0/me/messages/m1") if query == "$select=parentFolderId" => {
                (200, json!({"parentFolderId":"inbox-id"}).to_string())
            }
            ("GET", "/v1.0/me/messages/m2") if query == "$select=parentFolderId" => {
                (200, json!({"parentFolderId":"real-junk-id"}).to_string())
            }
            ("POST", "/v1.0/me/messages/m1/move") => (
                201,
                json!({"id":"m1","parentFolderId":"real-junk-id"}).to_string(),
            ),
            _ => (
                404,
                json!({"error":{"code":"ErrorItemNotFound"}}).to_string(),
            ),
        }
    });
    let g = graph::Graph::new("live", &test_env(&url));
    let folders = g.folders().unwrap();
    assert!(
        folders
            .iter()
            .any(|f| f["id"] == "real-junk-id" && f["role"] == "junk"),
        "{folders:?}"
    );
    log.lock().unwrap().clear();
    let (events, result) = run_with(
        json!({"op":"queue","config":outlook(&url, &url)}),
        &[
            // Moving to legacy "junkemail" alias resolves to real-junk-id and returns folder.
            json!({"remote":"m1","action":crate::junk::move_to("junkemail", None)}),
            // Replay when m2 is already in real-junk-id recognizes idempotency via resolved ID.
            json!({"remote":"m2","action":crate::junk::move_to("junkemail", Some("junk"))}),
            Value::Null,
        ],
    );
    result.unwrap();
    assert_eq!(
        &events[1..],
        [
            json!({"remote":"m1","folder":"real-junk-id"}),
            json!({"remote":"m2","folder":"real-junk-id"}),
            json!({"ok":true}),
        ]
    );
    let moves: Vec<Value> = log
        .lock()
        .unwrap()
        .iter()
        .map(parts)
        .filter(|p| p.0 == "POST" && p.1.ends_with("/move"))
        .map(|p| p.3)
        .collect();
    assert_eq!(
        moves,
        [json!({"destinationId":"real-junk-id"})],
        "m2 already in real-junk-id wasn't moved again"
    );
}

#[test]
fn graph_folder_not_found_404_is_refused_and_never_deletes() {
    use super::{outcome, Outcome};
    let status = |code: u16, name: &str| -> Box<dyn std::error::Error> {
        Box::new(graph::Status(code, name.into()))
    };
    assert_eq!(
        outcome(status(404, "ErrorFolderNotFound").as_ref()),
        Outcome::Refused
    );
    assert_eq!(outcome(status(404, "").as_ref()), Outcome::Retry);
    assert_eq!(
        outcome(status(404, "ErrorItemNotFound").as_ref()),
        Outcome::Gone
    );
    assert_eq!(
        outcome(status(410, "ErrorFolderNotFound").as_ref()),
        Outcome::Refused
    );

    let (url, _) = http(|r| {
        let (method, path, _, _) = parts(r);
        match (method.as_str(), path.as_str()) {
            ("GET", "/v1.0/me/messages/m1") => (
                200,
                json!({"id":"m1","parentFolderId":"inbox-id","isRead":false}).to_string(),
            ),
            ("POST", "/v1.0/me/messages/m1/move") => (
                404,
                json!({"error":{"code":"ErrorFolderNotFound"}}).to_string(),
            ),
            ("GET", "/v1.0/me/messages/m-odd") => (
                404,
                json!({"error":{"code":"ErrorFolderNotFound"}}).to_string(),
            ),
            ("GET", "/v1.0/me/messages/m-empty404") => (404, json!({}).to_string()),
            ("GET", "/v1.0/me/messages/m-gone") => (
                404,
                json!({"error":{"code":"ErrorItemNotFound"}}).to_string(),
            ),
            _ => (500, "{}".into()),
        }
    });
    let (events, result) = run_with(
        json!({"op":"queue","config":outlook(&url, &url)}),
        &[
            json!({"remote":"m1","action":{"type":"move","value":"deleted-folder"}}),
            json!({"reconcile":true,"remote":"m-odd"}),
            json!({"reconcile":true,"remote":"m-empty404"}),
            json!({"reconcile":true,"remote":"m-gone"}),
            Value::Null,
        ],
    );
    result.unwrap();
    assert_eq!(
        events[1]["refused"], true,
        "ErrorFolderNotFound on move is refused, not gone: {}",
        events[1]
    );
    assert_eq!(events[1].get("gone"), None);
    assert!(
        events[2]["unsure"].is_string() && events[2].get("gone").is_none(),
        "locate ErrorFolderNotFound is unsure: {}",
        events[2]
    );
    assert!(
        events[3]["unsure"].is_string() && events[3].get("gone").is_none(),
        "locate bare 404 is unsure: {}",
        events[3]
    );
    assert_eq!(
        events[4],
        json!({"gone":true}),
        "ErrorItemNotFound confirms gone"
    );
}

#[test]
fn graph_exceeded_message_limit_and_quota_exceeded_are_throttles() {
    use super::{failure, outcome, Outcome};
    let status = |code: u16, name: &str| -> Box<dyn std::error::Error> {
        Box::new(graph::Status(code, name.into()))
    };
    for (code, name) in [
        (400, "ErrorExceededMessageLimit"),
        (403, "ErrorExceededMessageLimit"),
        (400, "ErrorQuotaExceeded"),
        (403, "ErrorQuotaExceeded"),
        (429, "TooManyRequests"),
    ] {
        let e = status(code, name);
        assert_eq!(outcome(e.as_ref()), Outcome::Retry, "{code} {name}");
        let ans = failure(e.as_ref());
        assert_eq!(ans["throttled"], true, "{code} {name}: {ans}");
        assert_eq!(ans.get("refused"), None);
    }
}

#[test]
fn imap_apply_checks_source_before_creating_synthetic_junk_folder() {
    let key = imap::remote_key("INBOX", 42, 7);
    let junk = json!({"remote":key,"action":{"type":"move","value":"Junk","create":true}});
    let (answers, state) = imap_queue(
        ImapState {
            deleted: true,
            ..Default::default()
        },
        &[junk],
    );
    assert_eq!(answers[0]["gone"], true, "{}", answers[0]);
    assert!(
        state.lock().unwrap().created.is_empty(),
        "CREATE must not run when the source message is gone"
    );
}

#[test]
fn imap_locate_all_mail_does_not_waive_known_or_junk_trash_folders() {
    let key = imap::remote_key("INBOX", 42, 7);
    let locate = json!({"reconcile":true,"remote":key,"message":invoice_record()});
    let unsure = |answers: &[Value]| {
        answers.len() == 1 && answers[0]["unsure"].is_string() && answers[0].get("gone").is_none()
    };
    let inbox = r#"(\HasNoChildren) "/" "INBOX""#.to_owned();
    let all_mail = r#"(\HasNoChildren \All) "/" "All Mail""#.to_owned();
    let spam = r#"(\HasNoChildren \Junk) "/" "Spam""#.to_owned();
    let trash = r#"(\HasNoChildren \Trash) "/" "Trash""#.to_owned();

    // Even with \All listed, omitting a known folder or Junk/Trash folder must be unsure.
    let known = json!({"knownFolders":{"INBOX":{},"Spam":{},"Trash":{}}});
    let (answers, _) = imap_queue_with(
        ImapState {
            deleted: true,
            list_only: Some(vec![inbox.clone(), all_mail.clone()]),
            ..Default::default()
        },
        known.clone(),
        &[locate.clone()],
    );
    assert!(
        unsure(&answers),
        "\\All must not waive knownFolders: {answers:?}"
    );

    // Even if knownFolders didn't track Spam/Trash yet, non-synthetic Junk/Trash
    // in config["folders"] must still be present before declaring gone.
    let with_roles = json!({
        "knownFolders":{"INBOX":{},"All Mail":{}},
        "folders":[
            {"id":"INBOX","role":"inbox"},
            {"id":"All Mail","role":""},
            {"id":"Spam","role":"junk"},
            {"id":"Trash","role":"trash"}
        ]
    });
    let (answers, _) = imap_queue_with(
        ImapState {
            deleted: true,
            list_only: Some(vec![inbox.clone(), all_mail.clone(), spam.clone()]),
            ..Default::default()
        },
        with_roles.clone(),
        &[locate.clone()],
    );
    assert!(
        unsure(&answers),
        "missing Trash must be unsure even with \\All: {answers:?}"
    );

    // Once all known and Junk/Trash folders are present, gone is confirmed.
    let (answers, _) = imap_queue_with(
        ImapState {
            deleted: true,
            list_only: Some(vec![inbox, all_mail, spam, trash]),
            ..Default::default()
        },
        with_roles,
        &[locate],
    );
    assert_eq!(answers, [json!({"gone":true})]);
}

#[test]
fn imap_folders_filters_nonexistent_and_locate_unwedges_deleted_last_folder() {
    // Part A: imap::folders() filters \NonExistent like \Noselect.
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        listed: vec![
            r#"(\HasNoChildren \NonExistent) "/" "Ghost""#.into(),
            r#"(\HasNoChildren \Noselect) "/" "Container""#.into(),
            r#"(\HasNoChildren) "/" "Real""#.into(),
        ],
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state);
    let (events, result) = run_with(json!({"op":"connect","config":proton(&cert, port, 1)}), &[]);
    result.unwrap();
    let ids: Vec<String> = events[0]["account"]["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| val(f, "/id"))
        .collect();
    assert!(
        !ids.contains(&"Ghost".to_owned()),
        "\\NonExistent must be filtered: {ids:?}"
    );
    assert!(
        !ids.contains(&"Container".to_owned()),
        "\\Noselect must be filtered: {ids:?}"
    );
    assert!(ids.contains(&"Real".to_owned()), "{ids:?}");

    // Part B: deleted `last` folder (SELECT returns NO [NONEXISTENT]) does not
    // wedge forever once aged out of knownFolders; while still in knownFolders,
    // it stays unsure.
    let in_old =
        json!({"reconcile":true,"remote":imap::remote_key("Old", 5, 3),"message":invoice_record()});
    let still_known =
        json!({"knownFolders":{"INBOX":{},"Archive":{},"Old":{"missing":1,"since":10}}});
    let (answers, _) = imap_queue_with(
        ImapState {
            deleted: true,
            refuse_open: vec!["Old".into()],
            refuse_open_reply: Some("NO [NONEXISTENT] No such mailbox".into()),
            ..Default::default()
        },
        still_known,
        &[in_old.clone()],
    );
    assert!(
        answers[0]["unsure"].is_string(),
        "still in knownFolders -> unsure: {answers:?}"
    );

    let aged_out = json!({"knownFolders":{"INBOX":{},"Archive":{}}});
    let (answers, _) = imap_queue_with(
        ImapState {
            deleted: true,
            refuse_open: vec!["Old".into()],
            refuse_open_reply: Some("NO [NONEXISTENT] No such mailbox".into()),
            ..Default::default()
        },
        aged_out,
        &[in_old],
    );
    assert_eq!(
        answers,
        [json!({"gone":true})],
        "aged out NONEXISTENT last folder settles as gone"
    );
}

#[test]
fn graph_resolve_folder_404_410_is_refused_and_locate_validates_flag_status() {
    use super::{outcome, Outcome};
    let (url, _) = http(|r| {
        let (method, path, _, _) = parts(r);
        match (method.as_str(), path.as_str()) {
            ("GET", "/v1.0/me/mailFolders/junkemail") => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
            ("GET", "/v1.0/me/messages/m-null-flag") => (200, json!({"id":"m-null-flag","parentFolderId":"inbox-id","isRead":false,"flag":null,"categories":[]}).to_string()),
            ("GET", "/v1.0/me/messages/m-flagged") => (200, json!({"id":"m-flagged","parentFolderId":"inbox-id","isRead":true,"flag":{"flagStatus":"flagged"},"categories":["Blue"]}).to_string()),
            ("GET", "/v1.0/me/messages/m-unflagged") => (200, json!({"id":"m-unflagged","parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"},"categories":[]}).to_string()),
            ("GET", "/v1.0/me/messages/m-empty-flag") => (200, json!({"id":"m-empty-flag","parentFolderId":"inbox-id","isRead":false,"flag":{},"categories":[]}).to_string()),
            ("GET", "/v1.0/me/messages/m-bad-flag") => (200, json!({"id":"m-bad-flag","parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":42},"categories":[]}).to_string()),
            ("GET", "/v1.0/me/messages/m-no-cats") => (200, json!({"id":"m-no-cats","parentFolderId":"inbox-id","isRead":false,"flag":{"flagStatus":"notFlagged"}}).to_string()),
            ("GET", "/v1.0/me/messages/m-no-read") => (200, json!({"id":"m-no-read","parentFolderId":"inbox-id","flag":{"flagStatus":"notFlagged"},"categories":[]}).to_string()),
            ("GET", "/v1.0/me/messages/m-no-flag") => (200, json!({"id":"m-no-flag","parentFolderId":"inbox-id","isRead":false,"categories":[]}).to_string()),
            ("GET", "/v1.0/me/messages/m-no-folder") => (200, json!({"id":"m-no-folder","isRead":false,"flag":null,"categories":[]}).to_string()),
            _ => (404, json!({"error":{"code":"ErrorItemNotFound"}}).to_string()),
        }
    });
    let g = graph::Graph::new("live", &test_env(&url));
    // resolve_folder 404 (even with ErrorItemNotFound) must be Refused, never Gone.
    let err = g
        .apply("m1", &crate::junk::move_to("junkemail", None))
        .unwrap_err();
    assert_eq!(outcome(err.as_ref()), Outcome::Refused, "{err}");

    // Also verify HTTP 410 on resolve_folder is Refused, never Gone.
    let (url410, _) = http(|_| (410, json!({}).to_string()));
    let g410 = graph::Graph::new("live", &test_env(&url410));
    let err410 = g410
        .apply("m1", &crate::junk::move_to("junkemail", None))
        .unwrap_err();
    assert_eq!(outcome(err410.as_ref()), Outcome::Refused, "{err410}");

    // Graph::locate requires complete server state (folder, isRead, valid flag,
    // categories array); incomplete 200 responses return `unsure`, never partial state.
    assert_eq!(g.locate("m-null-flag").unwrap()["flagged"], json!(false));
    assert_eq!(g.locate("m-flagged").unwrap()["flagged"], json!(true));
    assert_eq!(g.locate("m-unflagged").unwrap()["flagged"], json!(false));
    for incomplete in [
        "m-empty-flag",
        "m-bad-flag",
        "m-no-cats",
        "m-no-read",
        "m-no-flag",
        "m-no-folder",
    ] {
        let ans = g.locate(incomplete).unwrap();
        assert!(
            ans["unsure"].is_string(),
            "{incomplete} must be unsure: {ans}"
        );
        assert!(
            ans.get("folder").is_none(),
            "{incomplete} must not settle: {ans}"
        );
    }
}

#[test]
fn graph_sync_delta_validates_flag_status_like_locate() {
    let base = std::sync::Arc::new(std::sync::OnceLock::<String>::new());
    let base_for_http = base.clone();
    let (url, _) = http(move |r| {
        let (method, path, _, _) = parts(r);
        match (method.as_str(), path.as_str()) {
            ("GET", "/v1.0/me/mailFolders/inbox/messages/delta") => {
                let u = base_for_http.get().unwrap();
                (
                    200,
                    json!({
                        "value": [
                            {"id":"m-null","flag":null},
                            {"id":"m-flagged","flag":{"flagStatus":"flagged"}},
                            {"id":"m-unflagged","flag":{"flagStatus":"notFlagged"}},
                            {"id":"m-empty","flag":{}},
                            {"id":"m-bad","flag":{"flagStatus":42}},
                            {"id":"m-omit","isRead":true}
                        ],
                        "@odata.deltaLink": format!("{u}/v1.0/next")
                    })
                    .to_string(),
                )
            }
            _ => (404, json!({}).to_string()),
        }
    });
    base.set(url.clone()).unwrap();
    let g = graph::Graph::new("live", &test_env(&url));
    let out = std::sync::Arc::new(std::sync::Mutex::new(Vec::<u8>::new()));
    struct SharedBuf(std::sync::Arc<std::sync::Mutex<Vec<u8>>>);
    impl std::io::Write for SharedBuf {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(buf);
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut io = super::Io::new(
        std::io::Cursor::new(Vec::<u8>::new()),
        SharedBuf(out.clone()),
    );
    graph::sync(
        &mut io,
        &g,
        &[json!({"id":"inbox","role":"inbox"})],
        &json!({}),
    )
    .unwrap();
    let msgs: std::collections::HashMap<String, Value> = events(&out)
        .into_iter()
        .filter_map(|e| e.get("message").cloned())
        .map(|m| (val(&m, "/id"), m))
        .collect();
    assert_eq!(msgs["m-null"]["flagged"], json!(false));
    assert_eq!(msgs["m-flagged"]["flagged"], json!(true));
    assert_eq!(msgs["m-unflagged"]["flagged"], json!(false));
    assert_eq!(
        msgs["m-empty"].get("flagged"),
        None,
        "malformed empty flag must not fabricate flagged:false"
    );
    assert_eq!(
        msgs["m-bad"].get("flagged"),
        None,
        "non-string flagStatus must not fabricate flagged:false"
    );
    assert_eq!(
        msgs["m-omit"].get("flagged"),
        None,
        "omitted flag must stay absent"
    );
}

#[test]
fn graph_master_categories_crud_and_message_uncategorize() {
    let base = Arc::new(Mutex::new(String::new()));
    let b2 = base.clone();
    let need_settings = Arc::new(Mutex::new(false));
    let ns2 = need_settings.clone();
    let (url, log) = http(move |r| {
        let base = b2.lock().unwrap().clone();
        let (method, path, query, body) = parts(r);
        if method == "POST" && path == "/token" {
            return (
                200,
                json!({"access_token":"settings-live","refresh_token":"r2","expires_in":3600})
                    .to_string(),
            );
        }
        if *ns2.lock().unwrap()
            && path.contains("masterCategories")
            && !r.headers.contains("Bearer settings-live")
        {
            return (
                403,
                json!({"error":{"code":"ErrorAccessDenied"}}).to_string(),
            );
        }
        match (method.as_str(), path.as_str(), query.as_str()) {
            ("GET", "/v1.0/me/outlook/masterCategories", "") => (
                200,
                json!({
                    "value":[{"id":"cat-1","displayName":"Bills","color":"preset0"}],
                    "@odata.nextLink":format!("{base}/v1.0/me/outlook/masterCategories?page=2")
                })
                .to_string(),
            ),
            ("GET", "/v1.0/me/outlook/masterCategories", "page=2") => (
                200,
                json!({"value":[{"id":"cat-2","displayName":"Travel","color":"preset7"}]})
                    .to_string(),
            ),
            ("POST", "/v1.0/me/outlook/masterCategories", _) => {
                let name = val(&body, "/displayName");
                let color = val(&body, "/color");
                (
                    201,
                    json!({"id":format!("id-{name}"),"displayName":name,"color":color}).to_string(),
                )
            }
            ("PATCH", "/v1.0/me/outlook/masterCategories/cat-1", _) => {
                let color = val(&body, "/color");
                (
                    200,
                    json!({"id":"cat-1","displayName":"Bills","color":color}).to_string(),
                )
            }
            ("DELETE", "/v1.0/me/outlook/masterCategories/cat-1", _) => (204, String::new()),
            ("DELETE", "/v1.0/me/outlook/masterCategories/gone", _) => (
                404,
                json!({"error":{"code":"ErrorItemNotFound"}}).to_string(),
            ),
            ("GET", "/v1.0/me/messages/m1", "$select=categories") => {
                (200, json!({"categories":["Bills","Urgent"]}).to_string())
            }
            ("PATCH", "/v1.0/me/messages/m1", _) => (200, json!({"id":"m1"}).to_string()),
            _ => (
                404,
                json!({"error":{"code":"ErrorItemNotFound"}}).to_string(),
            ),
        }
    });
    *base.lock().unwrap() = url.clone();

    // GET masterCategories follows @odata.nextLink.
    let (events, result) = run_with(json!({"op":"categories","config":outlook(&url, &url)}), &[]);
    result.unwrap();
    assert_eq!(
        events[0]["categories"],
        json!([
            {"id":"cat-1","displayName":"Bills","color":"preset0"},
            {"id":"cat-2","displayName":"Travel","color":"preset7"}
        ])
    );

    // POST create, PATCH recolor, rename (POST + DELETE), DELETE (including 404 idempotent).
    log.lock().unwrap().clear();
    let (events, result) = run_with(
        json!({"op":"category-create","name":"Finance","color":"preset24","config":outlook(&url, &url)}),
        &[],
    );
    result.unwrap();
    assert_eq!(events[0]["category"]["id"], "id-Finance");
    let (events, result) = run_with(
        json!({"op":"category-recolor","id":"cat-1","color":"preset4","config":outlook(&url, &url)}),
        &[],
    );
    result.unwrap();
    assert_eq!(events[0]["category"]["color"], "preset4");
    let (events, result) = run_with(
        json!({"op":"category-create","name":"Invoices","color":"preset9","config":outlook(&url, &url)}),
        &[],
    );
    result.unwrap();
    assert_eq!(
        events[0]["category"],
        json!({"id":"id-Invoices","displayName":"Invoices","color":"preset9"})
    );
    run_with(
        json!({"op":"category-delete","id":"cat-1","config":outlook(&url, &url)}),
        &[],
    )
    .1
    .unwrap();
    run_with(
        json!({"op":"category-delete","id":"gone","config":outlook(&url, &url)}),
        &[],
    )
    .1
    .unwrap();

    let calls: Vec<(String, String, Value)> = log
        .lock()
        .unwrap()
        .iter()
        .map(|r| {
            let (m, p, _, b) = parts(r);
            (m, p, b)
        })
        .collect();
    assert_eq!(
        calls,
        [
            (
                "POST".into(),
                "/v1.0/me/outlook/masterCategories".into(),
                json!({"displayName":"Finance","color":"preset24"})
            ),
            (
                "PATCH".into(),
                "/v1.0/me/outlook/masterCategories/cat-1".into(),
                json!({"color":"preset4"})
            ),
            (
                "POST".into(),
                "/v1.0/me/outlook/masterCategories".into(),
                json!({"displayName":"Invoices","color":"preset9"})
            ),
            (
                "DELETE".into(),
                "/v1.0/me/outlook/masterCategories/cat-1".into(),
                Value::Null
            ),
            (
                "DELETE".into(),
                "/v1.0/me/outlook/masterCategories/gone".into(),
                Value::Null
            ),
        ]
    );

    // A 403 triggers an automatic token upgrade with MailboxSettings.ReadWrite.
    log.lock().unwrap().clear();
    *need_settings.lock().unwrap() = true;
    let (events, result) = run_with(json!({"op":"categories","config":outlook(&url, &url)}), &[]);
    result.unwrap();
    assert_eq!(
        events[0]["credentials"]["oauth"]["accessToken"],
        "settings-live"
    );
    assert_eq!(events[1]["categories"].as_array().unwrap().len(), 2);
    assert!(log
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.path == "/token" && r.body.contains("MailboxSettings.ReadWrite")));
    *need_settings.lock().unwrap() = false;

    // Queue: categorize (case-insensitive dedup) and uncategorize PATCH exact category lists.
    log.lock().unwrap().clear();
    let (events, result) = run_with(
        json!({"op":"queue","config":outlook(&url, &url)}),
        &[
            json!({"remote":"m1","action":{"type":"categorize","value":"bills"}}),
            json!({"remote":"m1","action":{"type":"categorize","value":"Tax"}}),
            json!({"remote":"m1","action":{"type":"uncategorize","value":"bills"}}),
            Value::Null,
        ],
    );
    result.unwrap();
    assert_eq!(
        events,
        [
            json!({"ready":true}),
            json!({"remote":"m1"}),
            json!({"remote":"m1"}),
            json!({"remote":"m1"}),
            json!({"ok":true})
        ]
    );
    let patches: Vec<Value> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "PATCH")
        .map(|r| parts(r).3)
        .collect();
    assert_eq!(
        patches,
        [
            json!({"categories":["Bills","Urgent"]}),
            json!({"categories":["Bills","Urgent","Tax"]}),
            json!({"categories":["Urgent"]}),
        ]
    );
}

#[test]
fn imap_keywords_round_trip_with_permanentflags_and_stay_local_without() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        allow_keywords: true,
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let config = json!({
        "provider":"imap","email":"user@example.test","username":"user","password":"pw",
        "imapHost":"127.0.0.1","imapPort":port,"imapTls":"STARTTLS",
        "smtpHost":"127.0.0.1","smtpPort":1,"smtpTls":"STARTTLS"
    });
    let mut c = imap::Imap::connect(
        "127.0.0.1",
        port,
        "STARTTLS",
        net::pinned_tls(&cert.pem).unwrap(),
    )
    .unwrap();
    c.login("user", "pw").unwrap();
    let folders = imap::folders(&config, &mut c).unwrap();
    let key = imap::remote_key("INBOX", 42, 7);

    // With PERMANENTFLAGS \*: categorize adds Bareed-<base32>, sync reads it back, uncategorize removes it.
    let res = imap::apply(
        &config,
        &mut c,
        &key,
        &json!({"type":"categorize","value":"Bills & Tax"}),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(res["remote"], key);
    let flag = mime::category_flag("Bills & Tax");
    assert!(state.lock().unwrap().keywords.contains(&flag));

    // Sync reads the keyword back as the category name.
    let (mut io, out) = capture(&[json!([key])]);
    imap::sync(&mut io, &config, &mut c, &folders, &json!({})).unwrap();
    let evs = events(&out);
    let head_cats = evs
        .iter()
        .find_map(|e| {
            e["heads"]
                .as_array()
                .and_then(|h| h.first())
                .map(|h| h["categories"].clone())
        })
        .unwrap();
    assert_eq!(head_cats, json!(["Bills & Tax"]));
    let msg_cats = evs
        .iter()
        .find_map(|e| e.get("message").map(|m| m["categories"].clone()))
        .unwrap();
    assert_eq!(msg_cats, json!(["Bills & Tax"]));

    // Uncategorize removes the keyword with -FLAGS.
    let res = imap::apply(
        &config,
        &mut c,
        &key,
        &json!({"type":"uncategorize","value":"Bills & Tax"}),
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(res["remote"], key);
    assert!(state.lock().unwrap().keywords.is_empty());

    // A server advertising PERMANENTFLAGS \* that drops the keyword is reported.
    state.lock().unwrap().forget_flags = true;
    for refuse in [false, true] {
        state.lock().unwrap().refuse_store = refuse;
        let mut cursor = Value::Null;
        let action = json!({"type":"categorize","value":"Lost"});
        assert_eq!(
            imap::apply(&config, &mut c, &key, &action, |v| {
                cursor = v.clone();
                Ok(())
            })
            .unwrap()["remote"],
            key
        );
        assert_eq!(cursor["value"]["keywords"], false);
    }
    state.lock().unwrap().refuse_store = false;
    for stale in [
        imap::remote_key("INBOX", 41, 7),
        imap::remote_key("INBOX", 42, 8),
    ] {
        let action = json!({"type":"uncategorize","value":"Lost"});
        let err = imap::apply(&config, &mut c, &stale, &action, |_| Ok(())).unwrap_err();
        assert_eq!(super::outcome(err.as_ref()), super::Outcome::Gone);
        let cat_err = imap::apply(
            &config,
            &mut c,
            &stale,
            &json!({"type":"categorize","value":"Lost"}),
            |_| Ok(()),
        )
        .unwrap_err();
        assert_eq!(super::outcome(cat_err.as_ref()), super::Outcome::Gone);
        assert!(imap::apply(&config, &mut c, &stale, &json!({"type":"flag"}), |_| Ok(())).is_err());
    }
    state.lock().unwrap().select_error = Some("NO [NONEXISTENT] Mailbox does not exist");
    for kind in ["categorize", "uncategorize"] {
        let err = imap::apply(
            &config,
            &mut c,
            &key,
            &json!({"type":kind,"value":"Lost"}),
            |_| Ok(()),
        )
        .unwrap_err();
        assert_eq!(
            super::outcome(err.as_ref()),
            super::Outcome::Gone,
            "{kind} NONEXISTENT must be Gone"
        );
    }
    state.lock().unwrap().select_error = None;
    state.lock().unwrap().forget_flags = false;

    // Without PERMANENTFLAGS \*: categorize/uncategorize succeed locally (no STORE sent) and sync retains local categories.
    {
        let mut s = state.lock().unwrap();
        s.allow_keywords = false;
        s.keywords.insert(flag.clone());
        s.stored.clear();
    }
    assert_eq!(
        imap::apply(
            &config,
            &mut c,
            &key,
            &json!({"type":"categorize","value":"Local Only"}),
            |_| Ok(())
        )
        .unwrap()["remote"],
        key
    );
    assert_eq!(
        imap::apply(
            &config,
            &mut c,
            &key,
            &json!({"type":"uncategorize","value":"Local Only"}),
            |_| Ok(())
        )
        .unwrap()["remote"],
        key
    );
    assert!(
        state.lock().unwrap().stored.is_empty(),
        "must not send custom STORE without PERMANENTFLAGS \\*"
    );
    let (mut io, out) = capture(&[json!([])]);
    imap::sync(&mut io, &config, &mut c, &folders, &json!({})).unwrap();
    let head = events(&out)
        .iter()
        .find_map(|e| e["heads"].as_array().and_then(|h| h.first()).cloned())
        .unwrap();
    assert_eq!(head["localCategories"], true);
    assert_eq!(head["categories"], json!(["Bills & Tax"]));
    c.logout();
}

#[test]
fn graph_rename_auth_retry_on_delete_never_repeats_post_and_consent_error_names_categories() {
    let delete_attempts = Arc::new(Mutex::new(0usize));
    let da2 = delete_attempts.clone();
    let fail_consent = Arc::new(Mutex::new(false));
    let fc2 = fail_consent.clone();
    let (url, log) = http(move |r| {
        let (method, path, _, body) = parts(r);
        if method == "POST" && path == "/token" {
            if *fc2.lock().unwrap() {
                return (400, json!({"error":"invalid_grant"}).to_string());
            }
            return (
                200,
                json!({"access_token":"upgraded-token","refresh_token":"r-upgraded","expires_in":3600}).to_string(),
            );
        }
        match (method.as_str(), path.as_str()) {
            ("POST", "/v1.0/me/outlook/masterCategories") => (
                201,
                json!({"id":"g-new","displayName":body["displayName"],"color":body["color"]})
                    .to_string(),
            ),
            ("DELETE", "/v1.0/me/outlook/masterCategories/g-old") => {
                let mut n = da2.lock().unwrap();
                *n += 1;
                if *n == 1 && !r.headers.contains("Bearer upgraded-token") {
                    return (
                        403,
                        json!({"error":{"code":"ErrorAccessDenied"}}).to_string(),
                    );
                }
                (204, String::new())
            }
            ("GET", "/v1.0/me/outlook/masterCategories") => (
                403,
                json!({"error":{"code":"ErrorAccessDenied"}}).to_string(),
            ),
            _ => (
                404,
                json!({"error":{"code":"ErrorItemNotFound"}}).to_string(),
            ),
        }
    });

    // POST succeeds on initial token; DELETE gets 403 -> retries ONLY DELETE after token upgrade.
    let (events, result) = run_with(
        json!({"op":"category-create","name":"Finance","color":"preset4","config":outlook(&url, &url)}),
        &[],
    );
    result.unwrap();
    assert_eq!(events[0]["category"]["id"], "g-new");
    let (events, result) = run_with(
        json!({"op":"category-delete","id":"g-old","config":outlook(&url, &url)}),
        &[],
    );
    result.unwrap();
    assert_eq!(
        events[0]["credentials"]["oauth"]["refreshToken"],
        "r-upgraded"
    );
    let posts = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "POST" && r.path == "/v1.0/me/outlook/masterCategories")
        .count();
    let deletes = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "DELETE" && r.path == "/v1.0/me/outlook/masterCategories/g-old")
        .count();
    assert_eq!(posts, 1, "403 on DELETE must not repeat POST");
    assert_eq!(deletes, 2, "DELETE retried once with upgraded token");

    // Missing MailboxSettings.ReadWrite consent produces category-specific error, not automatic replies.
    *fail_consent.lock().unwrap() = true;
    let (_, err) = run_with(json!({"op":"categories","config":outlook(&url, &url)}), &[]);
    let msg = err.unwrap_err().to_string();
    assert_eq!(msg, crate::categories::NEEDS_CONSENT);
    assert!(msg.to_lowercase().contains("categories"), "{msg}");
    assert!(!msg.to_lowercase().contains("automatic replies"), "{msg}");
}

#[test]
fn imap_empty_omitted_specific_permanentflags_oversized_unicode_and_stored_spelling() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        allow_keywords: true,
        exact_remove_case: true,
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let config = json!({
        "provider":"imap","email":"user@example.test","username":"user","password":"pw",
        "imapHost":"127.0.0.1","imapPort":port,"imapTls":"STARTTLS",
        "smtpHost":"127.0.0.1","smtpPort":1,"smtpTls":"STARTTLS"
    });
    let mut c = imap::Imap::connect(
        "127.0.0.1",
        port,
        "STARTTLS",
        net::pinned_tls(&cert.pem).unwrap(),
    )
    .unwrap();
    c.login("user", "pw").unwrap();
    let folders = imap::folders(&config, &mut c).unwrap();
    let key = imap::remote_key("INBOX", 42, 7);

    // 1. Omitted PERMANENTFLAGS, empty PERMANENTFLAGS (), and specific-only PERMANENTFLAGS (no \*):
    //    apply keeps local-only (no STORE) and sync retains local categories so local categories survive.
    let specific = format!(r"\Seen \Flagged {}", mime::category_flag("Bills"));
    for ov in [None, Some(String::new()), Some(specific)] {
        {
            let mut s = state.lock().unwrap();
            s.permanent_flags_override = Some(ov.clone());
            s.stored.clear();
        }
        assert_eq!(
            imap::apply(
                &config,
                &mut c,
                &key,
                &json!({"type":"categorize","value":"Bills"}),
                |_| Ok(())
            )
            .unwrap()["remote"],
            key
        );
        assert_eq!(
            imap::apply(
                &config,
                &mut c,
                &key,
                &json!({"type":"uncategorize","value":"Bills"}),
                |_| Ok(())
            )
            .unwrap()["remote"],
            key
        );
        assert!(
            state.lock().unwrap().stored.is_empty(),
            "must not STORE for {ov:?}"
        );
        let (mut io, out) = capture(&[json!([key])]);
        imap::sync(&mut io, &config, &mut c, &folders, &json!({})).unwrap();
        let evs = events(&out);
        let head = evs
            .iter()
            .find_map(|e| e["heads"].as_array().and_then(|h| h.first()).cloned())
            .unwrap();
        assert_eq!(head["localCategories"], true);
        let msg = evs.iter().find_map(|e| e.get("message").cloned()).unwrap();
        assert_eq!(msg["localCategories"], true);
    }

    // 2. Oversized Unicode category name exceeds MAX_IMAP_KEYWORD_LEN -> kept local-only, no STORE.
    let long_unicode = "🚀".repeat(60); // 240 UTF-8 bytes -> >384 Base32 bytes (>200 limit)
    assert!(mime::category_flag(&long_unicode).len() > mime::MAX_IMAP_KEYWORD_LEN);
    assert!(mime::category_flag_checked(&long_unicode).is_none());
    {
        let mut s = state.lock().unwrap();
        s.permanent_flags_override = None;
        s.stored.clear();
    }
    assert_eq!(
        imap::apply(
            &config,
            &mut c,
            &key,
            &json!({"type":"categorize","value":long_unicode}),
            |_| Ok(())
        )
        .unwrap()["remote"],
        key
    );
    assert!(
        state.lock().unwrap().stored.is_empty(),
        "oversized keyword must never be sent to IMAP STORE"
    );

    // 3. Removal uses the exact stored keyword spelling (both lowercase keyword and case-variant name).
    let stored_lower_flag = mime::category_flag("bills").to_lowercase();
    {
        let mut s = state.lock().unwrap();
        s.keywords.clear();
        s.keywords.insert(stored_lower_flag.clone());
        s.stored.clear();
    }
    // Uncategorizing "Bills" removes the server's exact "bareed-<base32('bills')>" spelling!
    assert_eq!(
        imap::apply(
            &config,
            &mut c,
            &key,
            &json!({"type":"uncategorize","value":"Bills"}),
            |_| Ok(())
        )
        .unwrap()["remote"],
        key
    );
    assert!(
        state.lock().unwrap().keywords.is_empty(),
        "stored keyword removed with exact spelling"
    );
    assert!(
        state
            .lock()
            .unwrap()
            .stored
            .iter()
            .any(|cmd| cmd.contains(&format!("-FLAGS ({stored_lower_flag})"))),
        "STORE must use exact stored spelling: {:?}",
        state.lock().unwrap().stored
    );
    c.logout();
}

#[test]
fn imap_keyword_cache_expires_and_apply_tracks_acl_changes() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        allow_keywords: true,
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let config = json!({"provider":"imap"});
    let mut c = imap::Imap::connect(
        "127.0.0.1",
        port,
        "STARTTLS",
        net::pinned_tls(&cert.pem).unwrap(),
    )
    .unwrap();
    c.login("user", "pw").unwrap();
    let key = imap::remote_key("INBOX", 42, 7);
    let mut cursor =
        json!({"validity":42,"keywords":true,"checkedAt":chrono::Utc::now().timestamp()-86400});
    state.lock().unwrap().readonly = true;
    for (i, readonly) in [true, false, true].into_iter().enumerate() {
        state.lock().unwrap().readonly = readonly;
        let (mut io, out) = capture(&[json!([])]);
        imap::sync(
            &mut io,
            &config,
            &mut c,
            &[json!({"id":"INBOX"})],
            &json!({"INBOX":cursor}),
        )
        .unwrap();
        let rows = events(&out);
        let head = rows.iter().find(|e| e["heads"].is_array()).unwrap();
        assert_eq!(head["heads"][0]["localCategories"] == true, readonly);
        if let Some(row) = rows.iter().find(|e| e["cursor"] == "INBOX") {
            assert_eq!(row["value"]["keywords"], !readonly);
            assert!(
                row["value"]["checkedAt"].as_i64().unwrap() > cursor["checkedAt"].as_i64().unwrap()
            );
        }
        state.lock().unwrap().readonly = !readonly;
        imap::apply(
            &config,
            &mut c,
            &key,
            &json!({"type":"categorize","value":format!("Work{i}")}),
            |event| {
                cursor = event["value"].clone();
                Ok(())
            },
        )
        .unwrap();
        assert_eq!(cursor["keywords"], readonly);
    }
    assert_eq!(state.lock().unwrap().selects, 4);
}

#[test]
fn readonly_and_acl_mailboxes_sync_locally_and_cache_keyword_access_by_validity() {
    for refuse in [false, true] {
        let cert = cert();
        let state = Arc::new(Mutex::new(ImapState {
            allow_keywords: true,
            readonly: !refuse,
            refuse_select: refuse,
            ..Default::default()
        }));
        let port = imap(cert.server.clone(), state.clone());
        let config = json!({"provider":"imap"});
        let mut c = imap::Imap::connect(
            "127.0.0.1",
            port,
            "STARTTLS",
            net::pinned_tls(&cert.pem).unwrap(),
        )
        .unwrap();
        c.login("user", "pw").unwrap();
        let key = imap::remote_key("INBOX", 42, 7);
        let mut cursors = json!({});
        for expected in [1, 1, 2] {
            if expected == 2 {
                cursors["INBOX"]["validity"] = json!(41);
            }
            let (mut io, out) = capture(&[json!([key])]);
            imap::sync(&mut io, &config, &mut c, &[json!({"id":"INBOX"})], &cursors).unwrap();
            let rows = events(&out);
            assert!(rows
                .iter()
                .any(|e| e["heads"][0]["localCategories"] == true));
            assert!(rows.iter().any(|e| e["message"]["localCategories"] == true));
            for e in rows.iter().filter(|e| e["cursor"] == "INBOX") {
                cursors["INBOX"] = e["value"].clone();
            }
            assert_eq!(state.lock().unwrap().selects, expected);
        }
        imap::apply(
            &config,
            &mut c,
            &key,
            &json!({"type":"categorize","value":"Work"}),
            |_| Ok(()),
        )
        .unwrap();
        assert!(state.lock().unwrap().stored.is_empty());
    }
}

#[test]
fn graph_category_mutations_distinguish_refusal_from_uncertain_delivery() {
    for status in [0, 400, 408, 422, 429, 500, 503] {
        let (url, _) = http(move |_| (status, "{}".into()));
        let graph = graph::Graph::new("live", &test_env(&url));
        for error in [
            graph.create_category("New", "preset0").unwrap_err(),
            graph.delete_category("old").unwrap_err(),
        ] {
            let failure = provider_error(error.as_ref());
            assert_eq!(
                failure["uncertain"],
                matches!(status, 0 | 408 | 429 | 500 | 503),
                "{status}"
            );
        }
    }
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    drop(listener);
    let graph = graph::Graph::new("live", &test_env(&url));
    let error = graph.create_category("New", "preset0").unwrap_err();
    assert_eq!(provider_error(error.as_ref())["uncertain"], false);
}

#[test]
fn keyword_refusal_survives_actions_and_expiry_until_store_or_new_validity() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        allow_keywords: true,
        refuse_store: true,
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let config = json!({"provider":"imap"});
    let mut c = imap::Imap::connect(
        "127.0.0.1",
        port,
        "STARTTLS",
        net::pinned_tls(&cert.pem).unwrap(),
    )
    .unwrap();
    c.login("user", "pw").unwrap();
    let dir = tempfile::tempdir().unwrap();
    let db = crate::store::Store::open(dir.path()).unwrap();
    let key = imap::remote_key("INBOX", 42, 7);
    let save = |v: &Value| db.set_cursor("a", "INBOX", &v["value"]);
    let action = json!({"type":"categorize","value":"Work"});
    imap::apply(&config, &mut c, &key, &action, save).unwrap();
    state.lock().unwrap().refuse_store = false;
    imap::apply(&config, &mut c, &key, &json!({"type":"mark read"}), save).unwrap();
    state.lock().unwrap().readonly = true;
    imap::apply(&config, &mut c, &key, &action, save).unwrap();
    state.lock().unwrap().readonly = false;
    let mut cursors = db.cursors("a").unwrap();
    assert_eq!(cursors["INBOX"]["storeRefused"], true);
    for validity in [42, 41] {
        cursors["INBOX"]["checkedAt"] = json!(0);
        cursors["INBOX"]["validity"] = json!(validity);
        let (mut io, out) = capture(&[json!([])]);
        imap::sync(&mut io, &config, &mut c, &[json!({"id":"INBOX"})], &cursors).unwrap();
        let rows = events(&out);
        assert!(rows
            .iter()
            .any(|e| e["cursor"] == "INBOX" && e["value"]["keywords"] == (validity != 42)));
        assert!(rows.iter().any(|e| e["heads"].is_array()
            && (e["heads"][0]["localCategories"] == true) == (validity == 42)));
    }
    imap::apply(&config, &mut c, &key, &action, save).unwrap();
    assert_eq!(db.cursors("a").unwrap()["INBOX"]["keywords"], true);
}

#[test]
fn keyword_errors_only_downgrade_on_definitive_refusal() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        allow_keywords: true,
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let config = json!({"provider":"imap"});
    let mut c = imap::Imap::connect(
        "127.0.0.1",
        port,
        "STARTTLS",
        net::pinned_tls(&cert.pem).unwrap(),
    )
    .unwrap();
    c.login("user", "pw").unwrap();
    let key = imap::remote_key("INBOX", 42, 7);
    let action = json!({"type":"categorize","value":"Work"});
    for error in [
        "NO [UNAVAILABLE]",
        "NO [INUSE]",
        "NO [SERVERBUG]",
        "NO [OVERQUOTA]",
        "NO [CORRUPTION]",
        "NO [EXPIRED]",
        "NO [AUTHENTICATIONFAILED]",
        "NO try later",
        "NO text [CANNOT]",
    ] {
        state.lock().unwrap().store_error = Some(error);
        assert!(imap::apply(&config, &mut c, &key, &action, |_| panic!("{error}")).is_err());
    }
    for error in [
        "BAD invalid",
        "NO [cannot]",
        "NO [LIMIT]",
        "NO [NOPERM]",
        "NO [READ-ONLY]",
        "NO [CLIENTBUG]",
    ] {
        state.lock().unwrap().store_error = Some(error);
        let mut cursor = Value::Null;
        imap::apply(&config, &mut c, &key, &action, |v| {
            cursor = v["value"].clone();
            Ok(())
        })
        .unwrap();
        assert_eq!(cursor["storeRefused"], true, "{error}");
        assert_eq!(cursor["keywords"], false);
    }
    for error in [Some("NO [NONEXISTENT]"), Some("NO [EXPUNGEISSUED]"), None] {
        state.lock().unwrap().store_error = error;
        state.lock().unwrap().vanish_after_store = error.is_none();
        let err = imap::apply(&config, &mut c, &key, &action, |_| panic!("vanished")).unwrap_err();
        assert_eq!(
            outcome(err.as_ref()),
            Outcome::Gone,
            "categorize {error:?}: {err}"
        );
    }
    // Also verify uncategorize vanishing between preflight FETCH and STORE returns Gone
    // without emitting a false keyword_cursor downgrade.
    state
        .lock()
        .unwrap()
        .keywords
        .insert(mime::category_flag_checked("Work").unwrap());
    let uncat = json!({"type":"uncategorize","value":"Work"});
    for error in [Some("NO [NONEXISTENT]"), Some("NO [EXPUNGEISSUED]"), None] {
        state.lock().unwrap().store_error = error;
        state.lock().unwrap().vanish_after_store = error.is_none();
        let err =
            imap::apply(&config, &mut c, &key, &uncat, |_| panic!("vanished uncat")).unwrap_err();
        assert_eq!(
            outcome(err.as_ref()),
            Outcome::Gone,
            "uncategorize {error:?}: {err}"
        );
    }
    state.lock().unwrap().store_error = None;
    state.lock().unwrap().vanish_after_store = false;
    state.lock().unwrap().select_error = Some("NO [UNAVAILABLE]");
    assert!(imap::apply(&config, &mut c, &key, &action, |_| panic!(
        "transient SELECT"
    ))
    .is_err());
    let (mut io, _) = capture(&[]);
    assert!(imap::sync(
        &mut io,
        &config,
        &mut c,
        &[json!({"id":"INBOX"})],
        &json!({})
    )
    .is_err());
}

#[test]
fn graph_inference_classification_sync_patch_and_overrides() {
    let base = Arc::new(Mutex::new(String::new()));
    let b2 = base.clone();
    let (url, log) = http(move |r| {
        let base = b2.lock().unwrap().clone();
        let (method, path, _query, body) = parts(r);
        match (method.as_str(), path.as_str()) {
            ("GET", "/v1.0/me/mailFolders/inbox/messages/delta") => (
                200,
                json!({
                    "value": [
                        {"id":"m1","subject":"Important","inferenceClassification":"focused","isRead":false,"flag":{"flagStatus":"notFlagged"},"body":{"contentType":"text","content":"Hi"}},
                        {"id":"m2","subject":"Newsletter","inferenceClassification":"Other","isRead":false,"flag":{"flagStatus":"notFlagged"},"body":{"contentType":"text","content":"Sale"}}
                    ],
                    "@odata.deltaLink": format!("{base}/v1.0/cursor/inbox")
                })
                .to_string(),
            ),
            ("PATCH", "/v1.0/me/messages/m%2F1") => (200, json!({"id":"m/1","inferenceClassification":body["inferenceClassification"]}).to_string()),
            ("GET", "/v1.0/me/inferenceClassification/overrides") => {
                if r.path.contains("page=2") {
                    (
                        200,
                        json!({"value":[{"id":"ov-2","classifyAs":"other","senderEmailAddress":{"name":"Promo","address":"promo@shop.test"}}]}).to_string(),
                    )
                } else {
                    (
                        200,
                        json!({
                            "value":[{"id":"ov-1","classifyAs":"focused","senderEmailAddress":{"name":"Alice","address":"alice@example.test"}}],
                            "@odata.nextLink": format!("{base}/v1.0/me/inferenceClassification/overrides?page=2")
                        })
                        .to_string(),
                    )
                }
            }
            ("POST", "/v1.0/me/inferenceClassification/overrides") => {
                let mut created = body;
                created["id"] = json!("ov-new");
                (201, created.to_string())
            }
            ("PATCH", "/v1.0/me/inferenceClassification/overrides/ov-1") => {
                (200, json!({"id":"ov-1","classifyAs":body["classifyAs"],"senderEmailAddress":{"name":"Alice","address":"alice@example.test"}}).to_string())
            }
            _ => (404, r#"{"error":{"code":"ErrorItemNotFound"}}"#.into()),
        }
    });
    *base.lock().unwrap() = url.clone();
    let g = graph::Graph::new("live", &test_env(&url));

    // 1. Delta sync requests inferenceClassification and normalizes casing.
    let (mut io, out) = capture(&[]);
    graph::sync(
        &mut io,
        &g,
        &[json!({"id":"inbox","role":"inbox"})],
        &json!({}),
    )
    .unwrap();
    let sync_events = events(&out);
    let delta_req = log
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.path.contains("/messages/delta"))
        .cloned()
        .unwrap();
    assert!(
        delta_req.path.contains("inferenceClassification"),
        "{}",
        delta_req.path
    );
    assert_eq!(
        sync_events[1]["message"]["inferenceClassification"],
        "focused"
    );
    assert_eq!(
        sync_events[2]["message"]["inferenceClassification"],
        "other"
    );

    // 2. Offline queue replays classify as PATCH /me/messages/{id}.
    log.lock().unwrap().clear();
    let (queue_events, res) = run_with(
        json!({"op":"queue","config":outlook(&url, &url)}),
        &[
            json!({"remote":"m/1","action":{"type":"classify","value":"other"}}),
            json!({"remote":"m/1","action":{"type":"classify","value":"focused"}}),
            json!({"remote":"m/1","action":{"type":"classify","value":"bogus"}}),
            Value::Null,
        ],
    );
    res.unwrap();
    assert_eq!(queue_events[1], json!({"remote":"m/1"}));
    assert_eq!(queue_events[2], json!({"remote":"m/1"}));
    assert!(val(&queue_events[3], "/error").contains("Unknown inbox tab"));
    let patches: Vec<(String, String, Value)> = log
        .lock()
        .unwrap()
        .iter()
        .map(|r| {
            let (m, p, _, b) = parts(r);
            (m, p, b)
        })
        .collect();
    assert_eq!(
        patches,
        [
            (
                "PATCH".into(),
                "/v1.0/me/messages/m%2F1".into(),
                json!({"inferenceClassification":"other"})
            ),
            (
                "PATCH".into(),
                "/v1.0/me/messages/m%2F1".into(),
                json!({"inferenceClassification":"focused"})
            ),
        ]
    );

    // 3. Listing overrides follows @odata.nextLink pagination.
    let listed = g.classification_overrides().unwrap();
    assert_eq!(listed.len(), 2);
    assert_eq!(listed[0]["id"], "ov-1");
    assert_eq!(listed[1]["id"], "ov-2");

    // 4. Setting an override for a new sender POSTs exact Graph payload.
    log.lock().unwrap().clear();
    let (ov_events, res) = run_with(
        json!({"op":"classification-override","config":outlook(&url, &url),"address":"news@daily.test","name":"Daily News","classifyAs":"other"}),
        &[],
    );
    res.unwrap();
    assert_eq!(ov_events[0]["override"]["id"], "ov-new");
    let post = log
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.method == "POST")
        .cloned()
        .unwrap();
    assert_eq!(post.path, "/v1.0/me/inferenceClassification/overrides");
    assert_eq!(
        serde_json::from_str::<Value>(&post.body).unwrap(),
        json!({"classifyAs":"other","senderEmailAddress":{"name":"Daily News","address":"news@daily.test"}})
    );

    // 5. Updating an existing sender (case-insensitive) PATCHes /overrides/{id}.
    log.lock().unwrap().clear();
    let (ov_events, res) = run_with(
        json!({"op":"classification-override","config":outlook(&url, &url),"address":"ALICE@example.test","name":"Alice","classifyAs":"other"}),
        &[],
    );
    res.unwrap();
    assert_eq!(ov_events[0]["override"]["id"], "ov-1");
    assert_eq!(ov_events[0]["override"]["classifyAs"], "other");
    let patch = log
        .lock()
        .unwrap()
        .iter()
        .find(|r| r.method == "PATCH")
        .cloned()
        .unwrap();
    assert_eq!(
        patch.path,
        "/v1.0/me/inferenceClassification/overrides/ov-1"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&patch.body).unwrap(),
        json!({"classifyAs":"other"})
    );
}

#[test]
fn imap_mime_extracts_bulk_classification_headers() {
    let when = chrono::DateTime::parse_from_rfc3339("2026-12-10T08:00:00+00:00").unwrap();
    let newsletter = mime::read(
        b"From: Weekly <news@site.test>\r\nTo: me@example.test\r\nSubject: Digest\r\n\
List-Unsubscribe: <mailto:unsub@site.test>\r\nPrecedence: bulk\r\n\r\nTop stories",
        when,
    );
    assert_eq!(newsletter["listUnsubscribe"], true);
    assert_eq!(
        crate::junk::newsletter::destination(&newsletter)
            .unwrap()
            .url,
        "mailto:unsub@site.test"
    );
    assert_eq!(newsletter["precedence"], "bulk");
    assert_eq!(
        crate::focused::classify_imap(&newsletter, None, false),
        crate::focused::OTHER
    );

    let list_mail = mime::read(
        b"From: Dev <dev@project.test>\r\nTo: me@example.test\r\nSubject: Patch\r\n\
List-Id: <dev.project.test>\r\nAuto-Submitted: auto-generated\r\n\r\nAutomated notice",
        when,
    );
    assert_eq!(list_mail["listId"], true);
    assert_eq!(list_mail["autoSubmitted"], "auto-generated");
    assert_eq!(
        crate::focused::classify_imap(&list_mail, None, false),
        crate::focused::OTHER
    );

    let personal = mime::read(
        b"From: Friend <friend@example.test>\r\nTo: me@example.test\r\nSubject: Coffee?\r\n\r\nTomorrow at 10?",
        when,
    );
    assert!(personal.get("listUnsubscribe").is_none());
    assert!(personal.get("precedence").is_none());
    assert_eq!(
        crate::focused::classify_imap(&personal, None, false),
        crate::focused::FOCUSED
    );
}

#[test]
fn graph_defers_delivery_and_never_resubmits_at_the_deadline() {
    use crate::{jobs, store::Store};
    let folder = Arc::new(Mutex::new("outbox"));
    let server = folder.clone();
    let (url, log) = http(
        move |r| match (r.method.as_str(), r.path.split('?').next().unwrap()) {
            ("POST", "/v1.0/me/messages") => (201, json!({"id":"pending"}).to_string()),
            ("POST", "/v1.0/me/messages/pending/send") => (202, String::new()),
            ("GET", "/v1.0/me/messages/pending") => (
                200,
                json!({"isDraft":false,"parentFolderId":*server.lock().unwrap()}).to_string(),
            ),
            ("DELETE", "/v1.0/me/mailFolders/outbox/messages/pending") => {
                *server.lock().unwrap() = "deleteditems";
                (204, String::new())
            }
            ("GET", path) if path.contains("/mailFolders/") => {
                (200, json!({"id":path.rsplit('/').next()}).to_string())
            }
            _ => (404, String::new()),
        },
    );
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut config = outlook(&url, &url);
    config["id"] = json!("ms");
    s.save_config("ms", &config).unwrap();
    let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
    let submit = || {
        jobs::run_at(
            &s,
            "ms",
            json!({"op":"send","body":{"sendAt":1800000100,"to":"a@example.test","subject":"Deferred","body":"text"}}),
            now,
        )
        .unwrap()
    };
    let d = submit();
    assert_eq!(d["scheduled"], true, "{d}");
    let msg: Value = serde_json::from_str(&log.lock().unwrap()[0].body).unwrap();
    let props = msg["singleValueExtendedProperties"].as_array().unwrap();
    assert_eq!(props.len(), 2, "{props:?}");
    assert_eq!(
        props[0],
        json!({"id":"SystemTime 0x3FEF","value":"2027-01-15T08:01:40Z"})
    );
    assert_eq!(
        props[1]["id"],
        json!("String {4f2e8c1a-7b3d-4e92-9a15-6c8d3f2e1b04} Name BareedDraftTag")
    );
    assert!(!props[1]["value"].as_str().unwrap_or_default().is_empty());
    jobs::run_at(
        &s,
        "ms",
        json!({"op":"schedule-change","id":d["id"],"revision":d["revision"],"cancel":true}),
        now,
    )
    .unwrap();
    assert!(log
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.method == "DELETE" && r.path.ends_with("/outbox/messages/pending")));
    *folder.lock().unwrap() = "sentitems";
    assert_eq!(submit()["scheduled"], true);
    let count = log.lock().unwrap().len();
    crate::reminders::Clock::mail_due(&s, "ms", now + chrono::Duration::seconds(101)).unwrap();
    assert!(log.lock().unwrap()[count..]
        .iter()
        .all(|r| r.method == "GET"));
    assert!(s
        .items("ms", "scheduled", "", 0, &|| false)
        .unwrap()
        .is_empty());
}

#[test]
fn imap_scheduled_send_uses_smtp_only_when_due_after_restart() {
    use crate::{jobs, reminders::Clock, store::Store};
    let cert = cert();
    let state = Arc::new(Mutex::new(SmtpState::default()));
    let smtp_port = smtp(cert.server.clone(), state.clone());
    let imap_port = imap(cert.server.clone(), Default::default());
    let mut config = proton(&cert, imap_port, smtp_port);
    config["id"] = json!("local");
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("local", &config).unwrap();
    let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
    jobs::run_at(
        &s,
        "local",
        json!({"op":"send","body":{"sendAt":1800000100,"to":"a@example.test","subject":"Deferred","body":"text"}}),
        now,
    )
    .unwrap();
    Clock::mail_due(&s, "local", now).unwrap();
    assert!(state.lock().unwrap().message.is_empty());
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    let notice = Clock::mail_due(&s, "local", now + chrono::Duration::seconds(150)).unwrap();
    assert!(
        String::from_utf8_lossy(&state.lock().unwrap().message).contains("Deferred"),
        "{notice}"
    );
    assert!(s.due("local", "outbox", i64::MAX).unwrap().is_empty());
}

#[test]
fn imap_ensure_accepts_generic_create_refusal_only_for_listed_folder() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        snoozed_folder: true,
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state);
    let config = proton(&cert, port, 1);
    let (events, result) = run_with(
        json!({"op":"folder","name":"Snoozed","ensure":true,"config":config}),
        &[],
    );
    result.unwrap();
    assert!(events[0]["folders"]
        .as_array()
        .unwrap()
        .iter()
        .any(|f| f["id"] == "Folders/Snoozed"));
    let (_, denied) = run_with(
        json!({"op":"folder","name":"Denied","ensure":true,"config":config}),
        &[],
    );
    assert!(denied.is_err());
}

#[test]
fn imap_snooze_creates_folder_and_replays_both_moves() {
    use crate::{jobs, reminders::Clock, store::Store};
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        seen: true,
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let mut config = proton(&cert, port, 1);
    config["id"] = json!("local");
    config["folders"] = json!([{"id":"INBOX","name":"INBOX","role":"inbox"}]);
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("local", &config).unwrap();
    let remote = imap::remote_key("INBOX", 42, 7);
    s.merge_remote(
        "local",
        &remote,
        &json!({"folder":"INBOX","subject":"Sleep","isRead":true}),
        &[],
    )
    .unwrap();
    let id = s.remote_id("local", &remote).unwrap().unwrap();
    let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
    jobs::run_at(
        &s,
        "local",
        json!({"op":"snooze","id":id,"at":1800000100}),
        now,
    )
    .unwrap();
    assert_eq!(s.pending("local").unwrap().len(), 1);
    jobs::flush_moves(&s, "local").unwrap();
    assert_eq!(
        state.lock().unwrap().moved_to.as_deref(),
        Some("Folders/Snoozed")
    );
    assert_eq!(
        s.record("local", "Mail", &id).unwrap()["folder"],
        "Folders/Snoozed"
    );
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    Clock::mail_due(&s, "local", now + chrono::Duration::seconds(100)).unwrap();
    assert_eq!(state.lock().unwrap().moved_to.as_deref(), Some("INBOX"));
    assert!(!state.lock().unwrap().seen);
    assert!(s.pending("local").unwrap().is_empty());
}
#[test]
fn scheduled_replies_patch_the_created_draft_before_submission() {
    for (method, create) in [("reply", "createReply"), ("replyAll", "createReplyAll")] {
        let (url, log) = http(|r| match r.method.as_str() {
            "POST" if r.path.ends_with("/send") => (202, String::new()),
            "POST" => (201, json!({"id":"draft"}).to_string()),
            "PATCH" => (200, "{}".into()),
            _ => (404, String::new()),
        });
        let draft = json!({"replyRemote":"original","replyMethod":method,"body":"Thanks","to":"a@example.test","sendAt":1800000100});
        run_with(
            json!({"op":"send","config":outlook(&url,&url),"body":draft}),
            &[],
        )
        .1
        .unwrap();
        let log = log.lock().unwrap();
        assert_eq!(log.len(), 3);
        assert!(log[0].path.ends_with(&format!("/original/{create}")));
        let create_body: Value = serde_json::from_str(&log[0].body).unwrap();
        assert_eq!(
            create_body["message"]["singleValueExtendedProperties"][0]["id"],
            crate::provider::graph::BAREED_DRAFT_TAG_PROP
        );
        assert!(create_body["message"].get("body").is_none());
        assert!(create_body["message"].get("toRecipients").is_none());
        assert_eq!(log[1].method, "PATCH");
        assert!(log[1].path.ends_with("/messages/draft"));
        let patch: Value = serde_json::from_str(&log[1].body).unwrap();
        assert_eq!(
            patch["singleValueExtendedProperties"][0]["id"],
            "SystemTime 0x3FEF"
        );
        assert_eq!(patch["body"]["content"], "Thanks");
        assert_eq!(
            patch["toRecipients"][0]["emailAddress"]["address"],
            "a@example.test"
        );
        assert!(log[2].path.ends_with("/draft/send"));
    }
}

#[test]
fn graph_cancel_races_and_failed_replacements_never_lose_the_local_copy() {
    for outcome in ["sentitems", "unknown", "deleteditems"] {
        for edit in [true, false] {
            let folder = Arc::new(Mutex::new("outbox"));
            let server = folder.clone();
            let (url, log) =
                http(
                    move |r| match (r.method.as_str(), r.path.split('?').next().unwrap()) {
                        ("GET", "/v1.0/me/messages/m") => (
                            200,
                            json!({"parentFolderId":*server.lock().unwrap(),"isDraft":false})
                                .to_string(),
                        ),
                        ("GET", path) => (200, json!({"id":path.rsplit('/').next()}).to_string()),
                        ("DELETE", "/v1.0/me/mailFolders/outbox/messages/m") => {
                            *server.lock().unwrap() = outcome;
                            (
                                if outcome == "sentitems" { 404 } else { 204 },
                                String::new(),
                            )
                        }
                        _ => (400, String::new()),
                    },
                );
            let tmp = tempfile::tempdir().unwrap();
            let s = crate::store::Store::open(tmp.path()).unwrap();
            let mut config = outlook(&url, &url);
            config["id"] = json!("ms");
            s.save_config("ms", &config).unwrap();
            let d = s
                .store_item(
                    "ms",
                    "drafts",
                    json!({"serverSchedule":"m","sendAt":1800000100,"to":"a@example.test","body":"keep"}),
                    false,
                )
                .unwrap();
            let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
            let mut req = json!({"op":"schedule-change","id":d["id"],"revision":d["revision"]});
            if edit {
                req["at"] = json!(1800000200);
            }
            let result = crate::jobs::run_at(&s, "ms", req, now);
            if outcome == "sentitems" {
                assert_eq!(result.unwrap()["sent"], true);
                assert!(s.record("ms", "drafts", &val(&d, "/id")).is_err());
                assert!(s.due("ms", "outbox", i64::MAX).unwrap().is_empty());
                assert!(!log.lock().unwrap().iter().any(|r| r.method == "POST"));
                continue;
            }
            let saved = s.record("ms", "drafts", &val(&d, "/id")).unwrap();
            assert_eq!(saved["body"], "keep");
            let posts = log
                .lock()
                .unwrap()
                .iter()
                .filter(|r| r.method == "POST")
                .count();
            if outcome == "deleteditems" {
                assert!(result.unwrap()["error"].is_string());
                assert!(saved["sendAt"].is_null() && saved["delivery"].is_null());
                assert_eq!(posts, 1);
            } else {
                let error = result.unwrap_err().to_string();
                assert!(error.contains("Could not cancel"), "{error}");
                assert_eq!(posts, 0);
                assert_eq!(saved["cancelling"], true);
            }
        }
    }
}

#[test]
fn smtp_due_retries_clean_failure_continues_batch_and_never_retries_ambiguous_data() {
    let cert = cert();
    let state = Arc::new(Mutex::new(SmtpState {
        defer_once: true,
        ..Default::default()
    }));
    let port = smtp(cert.server.clone(), state.clone());
    let mut config = proton(&cert, 1, port);
    config["id"] = json!("local");
    let tmp = tempfile::tempdir().unwrap();
    let s = crate::store::Store::open(tmp.path()).unwrap();
    s.save_config("local", &config).unwrap();
    let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
    let schedule = |subject| {
        crate::jobs::run_at(
            &s,
            "local",
            json!({"op":"send","body":{"to":"a@example.test","subject":subject,"body":"test","sendAt":1800000100}}),
            now,
        )
        .unwrap()
    };
    let tick = |seconds| {
        crate::reminders::Clock::mail_due(&s, "local", now + chrono::Duration::seconds(seconds))
            .unwrap()
    };
    schedule("first");
    schedule("second");
    let notice = tick(100);
    assert!(val(&notice, "/notice").contains("retry"), "{notice}");
    assert!(!state.lock().unwrap().message.is_empty());
    assert!(s.due("local", "outbox", 1800000159).unwrap().is_empty());
    let retry = s.due("local", "outbox", 1800000160).unwrap();
    assert_eq!(retry.len(), 1);
    assert_eq!(
        s.record("local", "drafts", &val(&retry[0], "/id")).unwrap()["sendAt"],
        1800000100
    );
    tick(160);
    assert!(s.due("local", "outbox", i64::MAX).unwrap().is_empty());
    state.lock().unwrap().reject_data = true;
    let rejected = schedule("rejected");
    let notice = tick(165);
    assert!(val(&notice, "/notice").contains("554"), "{notice}");
    let saved = s.record("local", "drafts", &val(&rejected, "/id")).unwrap();
    assert!(saved["sendAt"].is_null() && val(&saved, "/deliveryNote").contains("554"));
    assert!(s.due("local", "outbox", i64::MAX).unwrap().is_empty());
    state.lock().unwrap().reject_data = false;
    state.lock().unwrap().drop_after_data = true;
    let d = schedule("uncertain");
    tick(170);
    let saved = s.record("local", "drafts", &val(&d, "/id")).unwrap();
    assert!(saved["sendAt"].is_null() && saved["deliveryNote"].is_string());
    assert!(s.due("local", "outbox", i64::MAX).unwrap().is_empty());
}

#[test]
fn graph_wake_respects_external_moves_and_deletions_on_either_side_of_sync() {
    use crate::{jobs, store::Store};
    for gone in [false, true] {
        for synced in [false, true] {
            let (url, log) = http(move |_| {
                if gone {
                    (
                        404,
                        json!({"error":{"code":"ErrorItemNotFound"}}).to_string(),
                    )
                } else {
                    (
                        200,
                        json!({"isRead":true,"parentFolderId":"archive"}).to_string(),
                    )
                }
            });
            let tmp = tempfile::tempdir().unwrap();
            let s = Store::open(tmp.path()).unwrap();
            let mut config = outlook(&url, &url);
            config["id"] = json!("ms");
            config["folders"] = json!([{"id":"in","role":"inbox"},{"id":"nap","name":"Snoozed"}]);
            s.save_config("ms", &config).unwrap();
            s.merge_remote("ms", "r", &json!({"folder":"in","isRead":true}), &[])
                .unwrap();
            let id = s.remote_id("ms", "r").unwrap().unwrap();
            let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
            jobs::run_at(
                &s,
                "ms",
                json!({"op":"snooze","id":id,"at":1800000100}),
                now,
            )
            .unwrap();
            s.ack("ms", &id, &s.pending("ms").unwrap()[0].0, "r")
                .unwrap();
            if synced {
                if gone {
                    s.remove_remote("ms", "nap", "r").unwrap();
                } else {
                    s.merge_remote("ms", "r", &json!({"folder":"archive","isRead":true}), &[])
                        .unwrap();
                }
            }
            crate::reminders::Clock::mail_due(&s, "ms", now + chrono::Duration::seconds(101))
                .unwrap();
            assert!(s.pending("ms").unwrap().is_empty());
            assert!(s.due("ms", "wake", i64::MAX).unwrap().is_empty());
            assert!(log.lock().unwrap().iter().all(|r| r.method == "GET"));
            if gone {
                assert!(s.remote_id("ms", "r").unwrap().is_none());
            } else {
                let m = s.record("ms", "Mail", &id).unwrap();
                assert_eq!(m["folder"], "archive");
                assert_eq!(m["isRead"], true);
                assert!(m["wakeAt"].is_null() && m["wokeAt"].is_null());
            }
        }
    }
}

#[test]
fn imap_existing_snoozed_and_missing_uid_do_not_leave_dirty_mail() {
    use crate::{jobs, store::Store};
    for (synced, moved) in [(false, false), (false, true), (true, true), (true, false)] {
        let cert = cert();
        let state = Arc::new(Mutex::new(ImapState {
            snoozed_folder: true,
            seen: true,
            ..Default::default()
        }));
        let port = imap(cert.server.clone(), state.clone());
        let mut config = proton(&cert, port, 1);
        config["id"] = json!("local");
        config["folders"] = json!([{"id":"INBOX","role":"inbox"}]);
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        s.save_config("local", &config).unwrap();
        let remote = imap::remote_key("INBOX", 42, 7);
        let archive_remote = imap::remote_key("Archive", 99, 12);
        let mut message = if moved {
            let mut m = invoice_record();
            m["folder"] = json!("INBOX");
            m["isRead"] = json!(true);
            m
        } else {
            json!({"folder":"INBOX","isRead":true})
        };
        s.merge_remote("local", &remote, &message, &[]).unwrap();
        let id = s.remote_id("local", &remote).unwrap().unwrap();
        let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
        jobs::run_at(
            &s,
            "local",
            json!({"op":"snooze","id":id,"at":1800000100}),
            now,
        )
        .unwrap();
        jobs::flush_moves(&s, "local").unwrap();
        {
            let mut st = state.lock().unwrap();
            st.gone = true;
            if moved {
                st.elsewhere = Some("Archive".into());
            } else {
                st.deleted = true;
            }
        }
        if synced {
            s.prune("local", "Folders/Snoozed", &Default::default())
                .unwrap();
            if moved {
                message["folder"] = json!("Archive");
                s.merge_remote("local", &archive_remote, &message, &[])
                    .unwrap();
            }
        }
        crate::reminders::Clock::mail_due(&s, "local", now + chrono::Duration::seconds(101))
            .unwrap();
        assert!(s.pending("local").unwrap().is_empty());
        if moved {
            let located = s.remote_id("local", &archive_remote).unwrap().unwrap();
            let rec = s.record("local", "Mail", &located).unwrap();
            assert_eq!(rec["folder"], "Archive");
            assert_eq!(rec["isRead"], true);
        } else {
            assert!(s.record("local", "Mail", &id).is_err());
        }
        assert!(state.lock().unwrap().seen);
    }
}

#[test]
fn imap_sent_copy_uses_the_submitted_mime_as_a_seen_literal() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState::default()));
    let port = imap(cert.server.clone(), state.clone());
    let mut config = proton(&cert, port, 1);
    config["folders"] = json!([{"id":"Sent Mail","role":"sent"}]);
    let data = b"Subject: copy\r\n\r\n.body\r\n";
    imap::append_copy(&config, imap::open(&config).unwrap(), data, 2).unwrap();
    assert!(state.lock().unwrap().logged_out);
    assert_eq!(state.lock().unwrap().appended, data);
    imap::append_sent(&json!({"smtpHost":"smtp.gmail.com"}), data, false).unwrap();
}

#[test]
fn offline_schedule_and_move_retries_are_independent_and_quiet() {
    let (url, log) = http(|_| (400, json!({"error":{"message":"Offline"}}).to_string()));
    let tmp = tempfile::tempdir().unwrap();
    let s = crate::store::Store::open(tmp.path()).unwrap();
    let mut config = outlook(&url, &url);
    config["id"] = json!("ms");
    config["folders"] = json!([{"id":"inbox","role":"inbox","name":"Inbox"}]);
    s.save_config("ms", &config).unwrap();
    s.store_item(
        "ms",
        "drafts",
        json!({"sendAt":100,"serverSchedule":"deferred"}),
        false,
    )
    .unwrap();
    s.merge_remote(
        "ms",
        "remote",
        &json!({"folder":"inbox","subject":"Move"}),
        &[],
    )
    .unwrap();
    let id = s.remote_id("ms", "remote").unwrap().unwrap();
    let at = |t| chrono::DateTime::from_timestamp(t, 0).unwrap();
    crate::jobs::run_at(&s, "ms", json!({"op":"snooze","id":id,"at":10000}), at(90)).unwrap();
    let tick = |t| crate::reminders::Clock::mail_due(&s, "ms", at(t)).unwrap();
    let first = val(&tick(100), "/notice");
    assert!(
        first.contains("scheduled delivery") && first.contains("pending changes"),
        "{first}"
    );
    let calls = || log.lock().unwrap().len();
    let n = calls();
    assert!(n >= 2);
    for (t, attempts) in [(110, 1), (129, 1), (130, 2), (160, 2), (189, 2), (190, 3)] {
        assert!(tick(t)["notice"].is_null());
        assert_eq!(calls(), n * attempts);
    }
}

#[test]
fn restart_checks_graph_claim_and_cancellation_before_expiry() {
    let (url, log) = http(|r| {
        let path = r.path.split('?').next().unwrap();
        let name = path.rsplit('/').next().unwrap();
        if path.contains("mailFolders") {
            (200, json!({"id":name}).to_string())
        } else {
            (
                200,
                json!({"parentFolderId":name,"isDraft":false}).to_string(),
            )
        }
    });
    let tmp = tempfile::tempdir().unwrap();
    let s = crate::store::Store::open(tmp.path()).unwrap();
    let mut config = outlook(&url, &url);
    config["id"] = json!("ms");
    s.save_config("ms", &config).unwrap();
    let cancelled = s
        .store_item(
            "ms",
            "drafts",
            json!({"cancelling":true,"sendAt":100,"serverSchedule":"deleteditems","body":"keep"}),
            false,
        )
        .unwrap();
    let sent = s
        .store_item("ms", "drafts", json!({"sendAt":100}), true)
        .unwrap();
    s.checkpoint_send("ms", &val(&sent, "/id"), "sentitems")
        .unwrap();
    let immediate = s
        .store_item("ms", "drafts", json!({"subject":"Send now"}), true)
        .unwrap();
    s.checkpoint_send("ms", &val(&immediate, "/id"), "outbox")
        .unwrap();
    let pending = s
        .store_item("ms", "drafts", json!({"sendAt":300}), true)
        .unwrap();
    s.checkpoint_send("ms", &val(&pending, "/id"), "outbox")
        .unwrap();
    drop(s);
    let s = crate::store::Store::open(tmp.path()).unwrap();
    crate::reminders::Clock::mail_due(&s, "ms", chrono::DateTime::from_timestamp(200, 0).unwrap())
        .unwrap();
    let saved = s.record("ms", "drafts", &val(&cancelled, "/id")).unwrap();
    assert_eq!(saved["body"], "keep");
    assert!(saved["sendAt"].is_null());
    assert!(s.record("ms", "drafts", &val(&sent, "/id")).is_err());
    let d = s.record("ms", "drafts", &val(&pending, "/id")).unwrap();
    let immediate = s.record("ms", "drafts", &val(&immediate, "/id")).unwrap();
    assert!(immediate["sendAt"].is_null());
    assert_eq!(immediate["recovering"], true);
    assert!(s
        .items("ms", "scheduled", "", 0, &|| false)
        .unwrap()
        .iter()
        .any(|row| row.title == "Send now" && row.subtitle == "Checking delivery..."));
    assert!(s
        .due("ms", "outbox", 200)
        .unwrap()
        .iter()
        .any(|item| item["id"] == immediate["id"]));
    assert_eq!(d["sendAt"], 300);
    assert!(d["delivery"].is_null() && d["recovering"].is_null());
    assert!(log.lock().unwrap().iter().all(|r| r.method == "GET"));
}

#[test]
fn graph_snooze_folder_conflict_refreshes_existing_folder() {
    let (url, _) = http(
        |r| match (r.method.as_str(), r.path.split('?').next().unwrap()) {
            ("POST", "/v1.0/me/mailFolders") => (409, "{}".into()),
            ("GET", "/v1.0/me/mailFolders") => (
                200,
                json!({"value":[{"id":"existing","displayName":"Snoozed"}]}).to_string(),
            ),
            ("GET", "/v1.0/me/mailFolders/inbox") => (200, json!({"id":"in"}).to_string()),
            _ => (404, String::new()),
        },
    );
    let (events, result) = run_with(
        json!({"op":"folder","name":"Snoozed","ensure":true,"config":outlook(&url,&url)}),
        &[],
    );
    result.unwrap();
    assert_eq!(events[0]["folders"][0]["id"], "existing");
}

#[test]
fn missing_graph_schedule_checks_sent_before_returning_to_drafts() {
    for outcome in ["sent", "missing", "deleted", "delete-race", "offline"] {
        let removed = Mutex::new(false);
        let (url, log) = http(move |r| {
            let gone = (
                404,
                json!({"error":{"code":"ErrorItemNotFound"}}).to_string(),
            );
            match (r.method.as_str(), r.path.split('?').next().unwrap()) {
                ("GET", "/v1.0/me/messages/m") if outcome == "deleted" => {
                    (200, json!({"parentFolderId":"deleteditems"}).to_string())
                }
                ("GET", "/v1.0/me/messages/m")
                    if outcome == "delete-race" && !*removed.lock().unwrap() =>
                {
                    (200, json!({"parentFolderId":"outbox"}).to_string())
                }
                ("DELETE", "/v1.0/me/mailFolders/outbox/messages/m") => {
                    *removed.lock().unwrap() = true;
                    gone
                }
                ("GET", "/v1.0/me/mailFolders/sentitems/messages/m") => match outcome {
                    "sent" => (200, json!({"id":"m","isDraft":false}).to_string()),
                    "offline" => (403, String::new()),
                    _ => gone,
                },
                ("GET", path) if path.starts_with("/v1.0/me/mailFolders/") => {
                    (200, json!({"id":path.rsplit('/').next()}).to_string())
                }
                _ => gone,
            }
        });
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::store::Store::open(tmp.path()).unwrap();
        let mut config = outlook(&url, &url);
        config["id"] = json!("ms");
        s.save_config("ms", &config).unwrap();
        let d = s.store_item("ms", "drafts",
            json!({"serverSchedule":"m","sendAt":1800000100,"body":"keep","to":"a@example.test"}), false).unwrap();
        let req = json!({"op":"schedule-change","id":d["id"],"revision":d["revision"]});
        let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
        let result = crate::jobs::run_at(&s, "ms", req, now);
        let saved = s.record("ms", "drafts", &val(&d, "/id"));
        let requests = log.lock().unwrap();
        assert!(requests
            .iter()
            .any(|r| r.path.contains("/sentitems/messages/m")));
        assert!(!requests.iter().any(|r| r.method == "POST"));
        assert_eq!(
            requests.iter().any(|r| r.method == "DELETE"),
            outcome == "delete-race"
        );
        if outcome == "offline" {
            assert!(result.is_err());
            assert_eq!(saved.unwrap()["serverSchedule"], "m");
            continue;
        }
        assert!(s.due("ms", "outbox", i64::MAX).unwrap().is_empty());
        if outcome == "sent" {
            assert_eq!(result.unwrap()["sent"], true);
            assert!(saved.is_err());
        } else {
            let saved = saved.unwrap();
            assert_eq!(saved["body"], "keep");
            assert!(saved["deliveryNote"].is_string());
            assert_eq!(result.unwrap()["notice"], saved["deliveryNote"]);
            for key in ["serverSchedule", "sendAt", "cancelling"] {
                assert!(saved[key].is_null());
            }
        }
    }
}

#[test]
fn graph_changes_within_one_minute_leave_the_schedule_untouched() {
    let (url, log) = http(|_| (400, String::new()));
    let tmp = tempfile::tempdir().unwrap();
    let s = crate::store::Store::open(tmp.path()).unwrap();
    let mut config = outlook(&url, &url);
    config["id"] = json!("ms");
    s.save_config("ms", &config).unwrap();
    let d = s
        .store_item(
            "ms",
            "drafts",
            json!({"serverSchedule":"m","sendAt":1800000060}),
            false,
        )
        .unwrap();
    let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
    for mut req in [json!({"cancel":true}), json!({"at":1800000200}), json!({})] {
        req["op"] = json!("schedule-change");
        req["id"] = d["id"].clone();
        req["revision"] = d["revision"].clone();
        let err = crate::jobs::run_at(&s, "ms", req, now).unwrap_err();
        assert!(err.to_string().contains("too close"));
    }
    assert_eq!(s.record("ms", "drafts", &val(&d, "/id")).unwrap(), d);
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn graph_soft_delete_allows_each_schedule_change() {
    for mut req in [
        json!({"cancel":true}),
        json!({"cancel":true,"edit":true}),
        json!({"at":1800000300}),
        json!({}),
    ] {
        let deleted = Mutex::new(false);
        let (url, log) = http(move |r| {
            let missing = (
                404,
                json!({"error":{"code":"ErrorItemNotFound"}}).to_string(),
            );
            match (r.method.as_str(), r.path.split('?').next().unwrap()) {
                ("GET", "/v1.0/me/messages/m") if !*deleted.lock().unwrap() => {
                    (200, json!({"parentFolderId":"outbox"}).to_string())
                }
                ("GET", "/v1.0/me/mailFolders/outbox") => (200, json!({"id":"outbox"}).to_string()),
                ("DELETE", "/v1.0/me/mailFolders/outbox/messages/m") => {
                    *deleted.lock().unwrap() = true;
                    (204, String::new())
                }
                ("POST", "/v1.0/me/messages") => (201, json!({"id":"replacement"}).to_string()),
                ("POST", "/v1.0/me/messages/replacement/send") => (202, String::new()),
                _ => missing,
            }
        });
        let tmp = tempfile::tempdir().unwrap();
        let s = crate::store::Store::open(tmp.path()).unwrap();
        let mut config = outlook(&url, &url);
        config["id"] = json!("ms");
        s.save_config("ms", &config).unwrap();
        let draft = s.store_item("ms", "drafts",
            json!({"serverSchedule":"m","sendAt":1800000200,"body":"text","to":"a@example.test"}), false).unwrap();
        req["op"] = json!("schedule-change");
        req["id"] = draft["id"].clone();
        req["revision"] = draft["revision"].clone();
        let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
        let result = crate::jobs::run_at(&s, "ms", req.clone(), now).unwrap();
        assert!(
            result["notice"].is_null() && result["error"].is_null(),
            "{result}"
        );
        if req["cancel"] == true {
            assert_eq!(result["cancelled"], true);
            assert_eq!(result["edit"], req["edit"]);
        } else if req["at"].is_number() {
            assert_eq!(result["scheduled"], true);
        } else {
            assert_eq!(result["ok"], true);
        }
        let log = log.lock().unwrap();
        assert_eq!(log.iter().filter(|r| r.method == "DELETE").count(), 1);
        assert!(log.iter().any(|r| r.path.contains("/sentitems/messages/m")));
    }
}

#[test]
fn graph_schedule_checks_sent_even_without_an_outbox_folder() {
    let (url, _) = http(|r| match r.path.split('?').next().unwrap() {
        "/v1.0/me/messages/m" => (
            200,
            json!({"parentFolderId":"sent","isDraft":false}).to_string(),
        ),
        "/v1.0/me/mailFolders/sentitems" => (200, json!({"id":"sent"}).to_string()),
        _ => (
            404,
            json!({"error":{"code":"ErrorFolderNotFound"}}).to_string(),
        ),
    });
    let (events, result) = run_with(
        json!({"op":"schedule-state","remote":"m","config":outlook(&url,&url)}),
        &[],
    );
    result.unwrap();
    assert_eq!(events[0]["state"], "sent");
}

#[test]
fn imap_timed_move_refuses_unchecked_scan_folders_and_keeps_transport_errors() {
    let identity = invoice_record();
    for failure in ["examine", "search", "disconnect"] {
        let cert = cert();
        let state = Arc::new(Mutex::new(ImapState {
            scan_failure: failure,
            snoozed_folder: true,
            refuse_open: vec!["Vanished".into()],
            refuse_open_reply: Some("NO [NONEXISTENT] Mailbox does not exist".into()),
            ..Default::default()
        }));
        let port = imap(cert.server.clone(), state);
        let config = proton(&cert, port, 1);
        let mut c = imap::open(&config).unwrap();
        let action = |source| {
            json!({
                "type":"move",
                "source":source,
                "value":"Archive",
                "messageId":"<invoice-07@example.test>",
                "identity":identity,
            })
        };
        assert!(imap::apply(
            &config,
            &mut c,
            &imap::remote_key("INBOX", 42, 7),
            &action("INBOX"),
            |_| Ok(())
        )
        .is_err());
        let err = imap::apply(
            &config,
            &mut c,
            &imap::remote_key("Vanished", 42, 7),
            &action("Vanished"),
            |_| Ok(()),
        )
        .expect_err("unchecked folder or disconnect during locate_timed must retry, never bind");
        assert_eq!(
            super::outcome(err.as_ref()),
            super::Outcome::Retry,
            "{failure}: {err}"
        );
        assert_eq!(c.is_poisoned(), failure == "disconnect", "{failure}");
    }
    // When every folder is readable and searchable, locate_timed uniquely locates the matching copy.
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        snoozed_folder: true,
        refuse_open: vec!["Vanished".into()],
        refuse_open_reply: Some("NO [NONEXISTENT] Mailbox does not exist".into()),
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state);
    let config = proton(&cert, port, 1);
    let mut c = imap::open(&config).unwrap();
    let action = json!({
        "type":"move",
        "source":"Vanished",
        "value":"Archive",
        "messageId":"<invoice-07@example.test>",
        "identity":identity,
    });
    let result = imap::apply(
        &config,
        &mut c,
        &imap::remote_key("Vanished", 42, 7),
        &action,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(result["gone"], true);
    assert_eq!(result["remote"], imap::remote_key("INBOX", 42, 7));
    assert_eq!(result["folder"], "INBOX");
}

#[test]
fn imap_send_now_appends_and_uncertain_normal_send_requires_edit() {
    let cert = cert();
    let incoming = Arc::new(Mutex::new(ImapState::default()));
    let outgoing = Arc::new(Mutex::new(SmtpState::default()));
    let mut config = proton(
        &cert,
        imap(cert.server.clone(), incoming.clone()),
        smtp(cert.server.clone(), outgoing.clone()),
    );
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    config["id"] = json!("local");
    config["folders"] = json!([{"id":"Sent Mail","role":"sent"}]);
    let tmp = tempfile::tempdir().unwrap();
    let s = crate::store::Store::open(tmp.path()).unwrap();
    s.save_config("local", &config).unwrap();
    let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
    let run = |req| crate::jobs::run_at(&s, "local", req, now);
    let d = run(
        json!({"op":"send","body":{"sendAt":1800000100,"to":"a@example.test","body":"Send now"}}),
    )
    .unwrap();
    let result =
        run(json!({"op":"schedule-change","id":d["id"],"revision":d["revision"]})).unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert!(incoming.lock().unwrap().logged_out);
    assert!(!incoming.lock().unwrap().appended.is_empty());
    outgoing.lock().unwrap().drop_after_data = true;
    let result = run(json!({"op":"send","body":{"to":"a@example.test","body":"Check"}})).unwrap();
    assert_eq!(result["uncertain"], true);
    let mut saved = s
        .record("local", "drafts", &val(&result, "/draftId"))
        .unwrap();
    assert!(saved["deliveryNote"].is_string());
    outgoing.lock().unwrap().drop_after_data = false;
    outgoing.lock().unwrap().message.clear();
    assert!(run(json!({"op":"send","body":saved})).is_err());
    saved.as_object_mut().unwrap().remove("deliveryNote");
    assert!(run(json!({"op":"send","body":saved})).is_err());
    assert!(outgoing.lock().unwrap().message.is_empty());
    saved["body"] = json!("Reviewed");
    assert_eq!(
        run(json!({"op":"send","body":saved,"edited":true})).unwrap()["ok"],
        true
    );
}

#[test]
fn graph_timed_move_only_treats_item_not_found_404_as_gone() {
    let (url, _) = http(|r| {
        let (method, path, _, _) = parts(r);
        match (method.as_str(), path.as_str()) {
            ("GET", "/v1.0/me/messages/m-gone") => (
                404,
                json!({"error":{"code":"ErrorItemNotFound"}}).to_string(),
            ),
            ("GET", "/v1.0/me/messages/m-folder-404") => (
                404,
                json!({"error":{"code":"ErrorFolderNotFound"}}).to_string(),
            ),
            ("GET", "/v1.0/me/messages/m-generic-404") => {
                (404, json!({"error":{"code":""}}).to_string())
            }
            _ => (500, json!({}).to_string()),
        }
    });
    let g = graph::Graph::new("live", &test_env(&url));
    let action = json!({"type":"move","source":"inbox-id","value":"snoozed-id"});
    assert_eq!(g.apply("m-gone", &action).unwrap(), json!({"gone":true}));
    assert!(
        g.apply("m-folder-404", &action).is_err(),
        "404 ErrorFolderNotFound must not be treated as gone"
    );
    assert!(
        g.apply("m-generic-404", &action).is_err(),
        "generic 404 without ErrorItemNotFound must not be treated as gone"
    );
}

#[test]
fn imap_locate_timed_treats_unchecked_no_folders_as_uncertain_not_gone() {
    for failure in ["examine", "search"] {
        let cert = cert();
        let state = Arc::new(Mutex::new(ImapState {
            scan_failure: failure,
            snoozed_folder: true,
            deleted: true,
            refuse_open: vec!["Vanished".into()],
            refuse_open_reply: Some("NO [NONEXISTENT] Mailbox does not exist".into()),
            ..Default::default()
        }));
        let port = imap(cert.server.clone(), state);
        let config = proton(&cert, port, 1);
        let mut c = imap::open(&config).unwrap();
        let mut identity = invoice_record();
        identity["internetMessageId"] = json!("<missing@example.test>");
        let action = json!({
            "type":"move",
            "source":"Vanished",
            "value":"Archive",
            "messageId":"<missing@example.test>",
            "identity":identity,
        });
        let err = imap::apply(
            &config,
            &mut c,
            &imap::remote_key("Vanished", 42, 7),
            &action,
            |_| Ok(()),
        )
        .expect_err("unchecked NO folder during locate_timed must retry, never answer gone");
        assert_eq!(
            super::outcome(err.as_ref()),
            super::Outcome::Retry,
            "{failure}: {err}"
        );
    }
}

#[test]
fn scheduled_graph_send_keeps_inline_cids() {
    let (url, log) = http(|r| match r.method.as_str() {
        "POST" if r.path.ends_with("/send") => (202, String::new()),
        "POST" => (201, json!({"id":"d1"}).to_string()),
        _ => (404, String::new()),
    });
    let draft = json!({"to":"a@example.test","subject":"Later","body":"pic","sendAt":1800000100,
        "html":"<p>Hi &amp; bye</p><img src=\"cid:pic@bareed\">",
        "attachments":[{"name":"pic.png","contentType":"image/png","contentBytes":"AQID","isInline":true,"contentId":"pic@bareed"},
                       {"name":"doc.txt","contentType":"text/plain","contentBytes":"aGk="}]});
    let (events, result) = run_with(
        json!({"op":"send","config":outlook(&url,&url),"body":draft,"checkpoint":true}),
        &[json!({"continue":true})],
    );
    result.unwrap();
    assert_eq!(events[0], json!({"prepared":"d1"}));
    assert_eq!(events[1], json!({"ok":true,"remote":"d1"}));
    let log = log.lock().unwrap();
    let paths: Vec<String> = log
        .iter()
        .map(|r| r.path.split('?').next().unwrap().to_owned())
        .collect();
    assert_eq!(
        paths,
        [
            "/v1.0/me/messages",
            "/v1.0/me/messages/d1/attachments",
            "/v1.0/me/messages/d1/attachments",
            "/v1.0/me/messages/d1/send"
        ]
    );
    let created: Value = serde_json::from_str(&log[0].body).unwrap();
    assert_eq!(
        created["singleValueExtendedProperties"][0]["id"],
        "SystemTime 0x3FEF"
    );
    assert!(created["body"]["content"]
        .as_str()
        .unwrap()
        .contains("cid:pic@bareed"));
    let pic: Value = serde_json::from_str(&log[1].body).unwrap();
    assert_eq!(pic["isInline"], true);
    assert_eq!(pic["contentId"], "pic@bareed");
    assert_eq!(pic["contentBytes"], "AQID");
    let doc: Value = serde_json::from_str(&log[2].body).unwrap();
    assert!(doc.get("contentId").is_none(), "{doc}");
    assert!(doc.get("isInline").is_none(), "{doc}");
}

#[test]
fn scheduled_imap_send_carries_inline_parts() {
    use crate::{jobs, reminders::Clock, store::Store};
    let cert = cert();
    let state = Arc::new(Mutex::new(SmtpState::default()));
    let smtp_port = smtp(cert.server.clone(), state.clone());
    let imap_state = Arc::new(Mutex::new(ImapState::default()));
    let imap_port = imap(cert.server.clone(), imap_state.clone());
    let mut config = proton(&cert, imap_port, smtp_port);
    config["id"] = json!("local");
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    config["folders"] = json!([{"id":"Sent Mail","role":"sent","name":"Sent Mail"}]);
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("local", &config).unwrap();
    let now = chrono::DateTime::from_timestamp(1800000000, 0).unwrap();
    jobs::run_at(&s, "local", json!({"op":"send","body":{"sendAt":1800000100,"to":"a@example.test","subject":"Deferred",
        "editorText":"Hi[Picture]","formats":[{"start":2,"end":11,"style":"Picture","value":"p1"}],
        "attachments":[{"fileId":"p1","name":"pic.png","contentType":"image/png","contentBytes":"AQID"}]}}), now).unwrap();
    Clock::mail_due(&s, "local", now).unwrap();
    assert!(
        state.lock().unwrap().message.is_empty(),
        "nothing before the time"
    );
    Clock::mail_due(&s, "local", now + chrono::Duration::seconds(150)).unwrap();
    let text = String::from_utf8_lossy(&state.lock().unwrap().message).to_string();
    assert!(text.contains("Subject: Deferred"), "{text}");
    assert!(text.contains("Content-ID: <p1@bareed>"), "{text}");
    assert!(text.contains("Content-Disposition: inline"), "{text}");
    assert!(text.contains("cid:p1@bareed"), "{text}");
    assert!(text.contains("multipart/related"), "{text}");
    let appended = String::from_utf8_lossy(&imap_state.lock().unwrap().appended).to_string();
    assert!(appended.contains("Content-ID: <p1@bareed>"), "{appended}");
    assert!(s.due("local", "outbox", i64::MAX).unwrap().is_empty());
}

#[test]
fn graph_inline_download_and_send_preserve_the_same_cid() {
    let (url, log) = http(|r| {
        match (r.method.as_str(), r.path.split('?').next().unwrap()) {
        ("GET", "/v1.0/me/messages/m/attachments") => (200, json!({"value":[
            {"@odata.type":"#microsoft.graph.fileAttachment","id":"photo","isInline":true,"size":(crate::pictures::BYTES.div_ceil(3)*4),"name":"photo.png"},
            {"@odata.type":"#microsoft.graph.fileAttachment","id":"document","size":3,"name":"memo.pdf"}]}).to_string()),
        ("GET", "/v1.0/me/messages/m/attachments/photo") => (200, json!({"contentId":"photo@bareed",
            "isInline":true,"name":"photo.png","contentBytes":"AQID","contentType":"image/png"}).to_string()),
        ("POST", "/v1.0/me/sendMail") => (202, String::new()),
        _ => (404, String::new()),
    }
    });
    let graph = graph::Graph::new("live", &test_env(&url));
    let files = graph.inline_pictures("m").unwrap();
    graph
        .send(
            &json!({"to":"a@example.test","body":"photo","html":"<img src=\"cid:photo@bareed\">",
        "attachments":files["attachments"]}),
        )
        .unwrap();
    let reqs = log.lock().unwrap();
    assert_eq!(reqs.len(), 3);
    let sent: Value = serde_json::from_str(&reqs[2].body).unwrap();
    assert_eq!(sent["message"]["body"]["contentType"], "HTML");
    assert_eq!(
        sent["message"]["body"]["content"],
        "<img src=\"cid:photo@bareed\">"
    );
    assert_eq!(sent["message"]["attachments"][0]["isInline"], true);
    assert_eq!(
        sent["message"]["attachments"][0]["contentId"],
        "photo@bareed"
    );
}

#[test]
fn graph_inline_rejects_decoded_bytes_over_picture_limit() {
    let (url, _) = http(|r| match r.path.split('?').next().unwrap() {
        "/v1.0/me/messages/m/attachments" => (
            200,
            json!({"value":[
            {"@odata.type":"#microsoft.graph.fileAttachment","id":"photo","isInline":true,
             "size":crate::pictures::BYTES,"name":"photo.png"}]})
            .to_string(),
        ),
        "/v1.0/me/messages/m/attachments/photo" => (
            200,
            format!(
                r#"{{"contentId":"x","contentBytes":"{}"}}"#,
                "A".repeat(crate::pictures::BYTES.div_ceil(3) * 4)
            ),
        ),
        _ => (404, String::new()),
    });
    // The same encoded length as an 8 MiB image, but missing one padding
    // character and thus one byte over the decoded cap.
    let graph = graph::Graph::new("live", &test_env(&url));
    let files = graph.inline_pictures("m").unwrap();
    assert_eq!(files["attachments"], json!([]));
    assert!(files["skipped"][0].as_str().unwrap().contains("larger"));
}
#[test]
fn graph_locate_normalizes_null_classification_and_rejects_malformed() {
    let (url, _) = http(|r| {
        let (_, path, _, _) = parts(r);
        match path.as_str() {
            "/v1.0/me/messages/m-null" => (
                200,
                json!({
                    "id":"m-null","parentFolderId":"inbox-id","isRead":false,
                    "flag":{"flagStatus":"notFlagged"},"categories":[],
                    "inferenceClassification":null
                })
                .to_string(),
            ),
            "/v1.0/me/messages/m-num" => (
                200,
                json!({
                    "id":"m-num","parentFolderId":"inbox-id","isRead":false,
                    "flag":{"flagStatus":"notFlagged"},"categories":[],
                    "inferenceClassification":42
                })
                .to_string(),
            ),
            "/v1.0/me/messages/m-badstr" => (
                200,
                json!({
                    "id":"m-badstr","parentFolderId":"inbox-id","isRead":false,
                    "flag":{"flagStatus":"notFlagged"},"categories":[],
                    "inferenceClassification":"unknown-tab"
                })
                .to_string(),
            ),
            "/v1.0/me/messages/m-draft" => (
                200,
                json!({
                    "id":"m-draft","parentFolderId":"drafts-id","isRead":true,
                    "flag":{"flagStatus":"notFlagged"},"categories":[]
                })
                .to_string(),
            ),
            _ => (
                404,
                json!({"error":{"code":"ErrorItemNotFound"}}).to_string(),
            ),
        }
    });
    let g = graph::Graph::new("live", &test_env(&url));
    let nulled = g.locate("m-null").unwrap();
    assert_eq!(
        nulled["inferenceClassification"], "focused",
        "explicit null normalizes to focused: {nulled}"
    );
    let num = g.locate("m-num").unwrap();
    assert!(
        num["unsure"].is_string(),
        "malformed non-string must be unsure: {num}"
    );
    let bad = g.locate("m-badstr").unwrap();
    assert!(
        bad["unsure"].is_string(),
        "malformed string must be unsure: {bad}"
    );
    let draft = g.locate("m-draft").unwrap();
    assert!(
        draft.get("unsure").is_none(),
        "omitted field on Drafts is returned without unsure: {draft}"
    );
    assert!(draft.get("inferenceClassification").is_none());
}

#[test]
fn imap_locate_timed_checks_identity_uniqueness_and_destination_ack() {
    let cert = cert();
    let identity = invoice_record();

    // 1. Two identical copies sharing Message-ID across folders -> uncertain (retry), never found.
    let dup_state = Arc::new(Mutex::new(ImapState {
        deleted: true,
        snoozed_folder: true,
        extra: vec![
            ("Archive".into(), 14, INVOICE.to_vec(), INVOICE_DATE.into()),
            (
                "Folders/Snoozed".into(),
                15,
                INVOICE.to_vec(),
                INVOICE_DATE.into(),
            ),
        ],
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), dup_state);
    let config = proton(&cert, port, 1);
    let mut c = imap::open(&config).unwrap();
    let snooze = json!({
        "type":"move",
        "source":"INBOX",
        "value":"Folders/Snoozed",
        "messageId":"<invoice-07@example.test>",
        "identity":identity,
    });
    let err = imap::apply(
        &config,
        &mut c,
        &imap::remote_key("INBOX", 42, 7),
        &snooze,
        |_| Ok(()),
    )
    .expect_err("duplicate copies must retry, never bind");
    assert_eq!(super::outcome(err.as_ref()), super::Outcome::Retry, "{err}");

    // 2. Single hit with same Message-ID but different sender -> uncertain (retry), never bound.
    let impostor = b"From: Impostor <other@example.test>\r\nSubject: Invoice-07.pdf\r\nMessage-ID: <invoice-07@example.test>\r\n\r\nDifferent";
    let mismatch_state = Arc::new(Mutex::new(ImapState {
        deleted: true,
        snoozed_folder: true,
        extra: vec![("Archive".into(), 19, impostor.to_vec(), INVOICE_DATE.into())],
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), mismatch_state);
    let config = proton(&cert, port, 1);
    let mut c = imap::open(&config).unwrap();
    let err = imap::apply(
        &config,
        &mut c,
        &imap::remote_key("INBOX", 42, 7),
        &snooze,
        |_| Ok(()),
    )
    .expect_err("non-matching Message-ID hit must retry, never bind");
    assert_eq!(super::outcome(err.as_ref()), super::Outcome::Retry, "{err}");

    // 3. Unique matching copy already in destination folder:
    //    - without `attempted: true`, treated as external manual move (`gone: true`)
    //    - with `attempted: true`, treated as lost snooze ack (acked without `gone`)
    let moved_state = Arc::new(Mutex::new(ImapState {
        elsewhere: Some("Folders/Snoozed".into()),
        snoozed_folder: true,
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), moved_state);
    let config = proton(&cert, port, 1);
    let mut c = imap::open(&config).unwrap();
    let manual = imap::apply(
        &config,
        &mut c,
        &imap::remote_key("INBOX", 42, 7),
        &snooze,
        |_| Ok(()),
    )
    .unwrap();
    assert_eq!(
        manual["gone"], true,
        "unattempted move at destination must be gone: {manual}"
    );
    assert_eq!(manual["folder"], "Folders/Snoozed");
    assert_eq!(
        manual["remote"],
        imap::remote_key("Folders/Snoozed", 99, 12)
    );

    let mut attempted_snooze = snooze.clone();
    attempted_snooze["attempted"] = json!(true);
    let ack = imap::apply(
        &config,
        &mut c,
        &imap::remote_key("INBOX", 42, 7),
        &attempted_snooze,
        |_| Ok(()),
    )
    .unwrap();
    assert!(
        ack.get("gone").is_none(),
        "attempted move already at destination must ack, not gone: {ack}"
    );
    assert_eq!(ack["remote"], imap::remote_key("Folders/Snoozed", 99, 12));
}

#[test]
fn imap_locate_timed_rejects_missing_last_or_dest_folder_in_list() {
    let cert = cert();
    let identity = invoice_record();

    // 1. Last-confirmed folder (`Archive`) exists (SELECT ok, UID missing) but LIST omits it -> retry, never gone.
    let omit_last = Arc::new(Mutex::new(ImapState {
        deleted: true,
        list_only: Some(vec![
            r#"(\HasNoChildren) "/" "INBOX""#.into(),
            r#"(\HasNoChildren) "/" "Folders/Snoozed""#.into(),
        ]),
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), omit_last);
    let config = proton(&cert, port, 1);
    let mut c = imap::open(&config).unwrap();
    let action = json!({
        "type":"move",
        "source":"Archive",
        "value":"Folders/Snoozed",
        "messageId":"<invoice-07@example.test>",
        "identity":identity,
        "attempted":true,
    });
    let err = imap::apply(
        &config,
        &mut c,
        &imap::remote_key("Archive", 99, 7),
        &action,
        |_| Ok(()),
    )
    .expect_err("omitting last-confirmed folder from LIST must retry, never answer gone");
    assert_eq!(super::outcome(err.as_ref()), super::Outcome::Retry, "{err}");

    // 2. Destination folder (`Folders/Snoozed`) omitted from LIST -> retry, never gone.
    let omit_dest = Arc::new(Mutex::new(ImapState {
        deleted: true,
        list_only: Some(vec![
            r#"(\HasNoChildren) "/" "INBOX""#.into(),
            r#"(\HasNoChildren \Archive) "/" "Archive""#.into(),
        ]),
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), omit_dest);
    let config = proton(&cert, port, 1);
    let mut c = imap::open(&config).unwrap();
    let action2 = json!({
        "type":"move",
        "source":"INBOX",
        "value":"Folders/Snoozed",
        "messageId":"<invoice-07@example.test>",
        "identity":identity,
        "attempted":true,
    });
    let err2 = imap::apply(
        &config,
        &mut c,
        &imap::remote_key("INBOX", 42, 7),
        &action2,
        |_| Ok(()),
    )
    .expect_err("omitting move destination from LIST must retry, never answer gone");
    assert_eq!(
        super::outcome(err2.as_ref()),
        super::Outcome::Retry,
        "{err2}"
    );
}

#[test]
fn folder_graph_scoped_shuffled_partial_and_throttled() {
    let (url, log) = http(move |r| {
        let req: Value = serde_json::from_str(&r.body).unwrap();
        let mut responses = vec![];
        for i in req["requests"].as_array().unwrap() {
            let seq = val(i, "/id");
            match seq.as_str() {
                "1" => continue,
                "2" => {
                    responses.push(json!({"id":seq,"status":429,"headers":{"Retry-After":"17"}}))
                }
                "3" => responses.push(json!({"id":seq,"status":503})),
                "4" => {
                    for _ in 0..2 {
                        responses
                            .push(json!({"id":seq,"status":200,"body":{"isRead":true,"id":seq}}))
                    }
                }
                _ => responses.push(json!({"id":seq,"status":200,"body":{"isRead":true,"id":seq}})),
            }
        }
        responses.reverse();
        (200, json!({"responses":responses}).to_string())
    });
    let g = graph::Graph::new("token", &test_env(&url));
    let items=(1..=21).map(|seq|json!({"sequence":seq,"remote":seq.to_string(),"action":{"type":"mark read","source":"in/box"}})).collect::<Vec<_>>();
    let result = g.folder_batch(&items).unwrap();
    assert_eq!(result.iter().filter(|r| r["ok"] == true).count(), 17);
    assert!(!result
        .iter()
        .any(|r| r["sequence"] == 1 || r["sequence"] == 4));
    assert_eq!(
        result.iter().find(|r| r["sequence"] == 2).unwrap()["retryAfter"],
        17
    );
    let log = log.lock().unwrap_or_else(|e| e.into_inner());
    assert_eq!(log.len(), 2);
    for (r, len) in log.iter().zip([20, 1]) {
        assert_eq!(r.path, "/v1.0/$batch");
        let body: Value = serde_json::from_str(&r.body).unwrap();
        let req = body["requests"].as_array().unwrap();
        assert_eq!(req.len(), len);
        for i in req {
            assert_eq!(i["headers"]["Prefer"], r#"IdType="ImmutableId""#);
            assert!(val(i, "/url").starts_with("/me/mailFolders/in%2Fbox/messages/"));
            assert_eq!(i["method"], "PATCH");
        }
    }
}
#[test]
fn folder_graph_verifies_lost_move_and_scopes_purge() {
    let (url, log) = http(move |r| {
        let path = r.path.split('?').next().unwrap();
        let v = match path {
            "/v1.0/me/messages/m" => json!({"id":"m","parentFolderId":"trash","isRead":true}),
            "/v1.0/me/messages/other" => {
                json!({"id":"other","parentFolderId":"elsewhere","isRead":false})
            }
            "/v1.0/me/mailFolders/deleteditems" => json!({"id":"trash"}),
            "/v1.0/me" => json!({"id":"user"}),
            "/v1.0/$batch" => json!({"responses":[{"id":"3","status":204}]}),
            _ => return (404, "{}".into()),
        };
        (200, v.to_string())
    });
    let g = graph::Graph::new("token", &test_env(&url));
    let mut items = vec![];
    for (seq, id) in [(1, "m"), (2, "other")] {
        items.push(json!({"sequence":seq,"remote":id,"verify":true,"action":{"source":"in","value":"trash","type":"move"}}))
    }
    let v = g.folder_batch(&items).unwrap();
    assert_eq!(v[0]["ok"], true);
    assert_eq!(v[1]["refused"], true);
    let purge = json!({"sequence":3,"remote":"m","action":{"source":"trash","role":"trash","type":"purge"}});
    assert_eq!(g.folder_batch(&[purge]).unwrap()[0]["gone"], true);
    let log = log.lock().unwrap_or_else(|e| e.into_inner());
    let writes = log.iter().filter(|r| r.method != "GET").collect::<Vec<_>>();
    assert_eq!(writes.len(), 1);
    let body: Value = serde_json::from_str(&writes[0].body).unwrap();
    let req = &body["requests"][0];
    assert_eq!(req["method"], "POST");
    assert_eq!(
        req["url"],
        "/users/user/mailFolders/trash/messages/m/permanentDelete"
    );
    assert!(req.get("body").is_none());
    assert!(req["headers"].get("Content-Type").is_none());
}
#[test]
fn folder_imap_uidplus_and_flag_evidence() {
    for case in [
        "read",
        "ignored",
        "readonly",
        "stale",
        "no-move",
        "no-plus",
        "move",
        "purge",
        "interrupted",
        "label",
        "junk",
    ] {
        let cert = cert();
        let state = Arc::new(Mutex::new(ImapState {
            bulk_trash: true,
            readonly: case == "readonly",
            forget_flags: case == "ignored",
            no_uidplus: case == "no-plus",
            no_move: case == "no-move",
            allow_keywords: true,
            interrupt_expunge: case == "interrupted",
            permanent_flags_override: Some(Some(r"\Seen \Deleted".into())),
            ..Default::default()
        }));
        let port = imap(cert.server.clone(), state.clone());
        let (source, role, validity, kind) = match case {
            "purge" | "no-plus" | "interrupted" => ("Papierkorb", "trash", 99, "purge"),
            "junk" => ("Junk", "junk", 99, "purge"),
            "label" => ("Labels/Work", "label", 99, "mark read"),
            "move" | "no-move" => ("INBOX", "inbox", 42, "move"),
            _ => (
                "INBOX",
                "inbox",
                if case == "stale" { 41 } else { 42 },
                "mark read",
            ),
        };
        let item = json!({"sequence":15,"remote":imap::remote_key(source,validity,7),"action":{"type":kind,"source":source,"role":role,"validity":validity,"value":"Papierkorb","destinationValidity":99}});
        let (events, result) = run_with(
            json!({"op":"queue","config":proton(&cert,port,1)}),
            &[json!({"bulk":[item]}), Value::Null],
        );
        if case == "interrupted" {
            assert!(result.is_err());
            continue;
        }
        result.unwrap();
        let r = &events[1]["results"][0];
        assert_eq!(r["sequence"], 15, "{case} {events:?}");
        assert_eq!(
            r["ok"] == true,
            matches!(case, "read" | "move" | "purge"),
            "{case} {events:?}"
        );
        if case == "move" {
            assert_eq!(r["remote"], imap::remote_key("Papierkorb", 99, 12));
        }
        let state = state.lock().unwrap_or_else(|e| e.into_inner());
        if case == "purge" {
            assert!(state.expunged);
            assert!(state.commands.iter().any(|c| c == "UID EXPUNGE 7"));
        }
        if matches!(
            case,
            "readonly" | "stale" | "no-plus" | "no-move" | "label" | "junk"
        ) {
            assert!(state.stored.is_empty());
            assert!(state.moved_to.is_none());
        }
        assert!(!state.commands.iter().any(|c| c.starts_with("EXPUNGE")
            || c.starts_with("CLOSE")
            || c.contains("1:*")
            || c.contains("SUBSCRIBE")
            || c.contains("METADATA")));
    }
}
#[test]
fn folder_graph_lost_purge_needs_complete_evidence_and_move_rechecks_trash() {
    let (url, log) = http(move |r| {
        let path = r.path.split('?').next().unwrap();
        let response = match path {
            "/v1.0/me/messages/lost" => return (404, "{}".into()),
            "/v1.0/me/mailFolders/bin/messages" => json!({"value":[{"id":"unrelated"}]}),
            "/v1.0/me/mailFolders/deleteditems" => json!({"id":"bin"}),
            "/v1.0/$batch" => {
                json!({"responses":[{"id":"2","status":201,"body":{"id":"moved","parentFolderId":"bin"}}]})
            }
            _ => return (403, "{}".into()),
        };
        (200, response.to_string())
    });
    let g = graph::Graph::new("token", &test_env(&url));
    let lost = json!({"verify":true,"sequence":1,"remote":"lost","action":{"source":"bin","role":"trash","type":"purge"}});
    let proof = g.folder_batch(&[lost]).unwrap();
    assert_eq!(proof[0]["evidence"], "absent");
    let mut m = json!({"sequence":2,"remote":"src/id","action":{"source":"Inbox","type":"move","value":"old"}});
    assert!(g.folder_batch(&[m.clone()]).is_err());
    m["action"]["value"] = json!("bin");
    assert_eq!(g.folder_batch(&[m]).unwrap()[0]["remote"], "moved");
    let log = log.lock().unwrap_or_else(|e| e.into_inner());
    let writes = log.iter().filter(|r| r.method != "GET").collect::<Vec<_>>();
    assert_eq!(writes.len(), 1);
    let v: Value = serde_json::from_str(&writes[0].body).unwrap();
    assert_eq!(
        v["requests"][0]["url"],
        "/me/mailFolders/Inbox/messages/src%2Fid/move"
    );
    assert_eq!(
        v["requests"][0]["body"],
        json!({"destinationId":"deleteditems"})
    );
}

#[test]
fn folder_imap_sparse_purge_and_changed_validity_discard() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        bulk_trash: true,
        deleted_uids: [8].into(),
        permanent_flags_override: Some(Some(r"\Seen \Deleted".into())),
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let items = |validity: u64, keep: bool| {
        [7,19].map(|id|json!({"sequence":id,"remote":imap::remote_key("Papierkorb",validity,id),"keepServer":keep,"action":{"type":"purge","source":"Papierkorb","role":"trash","validity":validity}}))
    };
    let (events, result) = run_with(
        json!({"op":"queue","config":proton(&cert,port,1)}),
        &[
            json!({"bulk":items(98,true)}),
            json!({"bulk":items(99,false)}),
            Value::Null,
        ],
    );
    result.unwrap();
    for n in 0..2 {
        assert_eq!(events[1]["results"][n]["discardMissing"], true);
        assert_eq!(events[2]["results"][n]["gone"], true);
    }
    let state = state.lock().unwrap();
    assert_eq!(state.deleted_uids, [8].into());
    assert_eq!(state.stored.len(), 1);
    assert!(state.commands.iter().any(|c| c == "UID EXPUNGE 7,19"));
}
#[test]
fn folder_keyword_cache_upgrades_rights_and_preserves_select_evidence() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        allow_keywords: true,
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let mut c = imap::Imap::connect(
        "127.0.0.1",
        port,
        "STARTTLS",
        net::pinned_tls(&cert.pem).unwrap(),
    )
    .unwrap();
    c.login("user", "pw").unwrap();
    let mut cursors =
        json!({"INBOX":{"validity":42,"keywords":true,"checkedAt":chrono::Utc::now().timestamp()}});
    for expected in [1, 1, 2] {
        if expected == 2 {
            cursors["INBOX"]["rights"]["validity"] = json!(41);
        }
        let (mut io, out) = capture(&[json!([])]);
        imap::sync(
            &mut io,
            &json!({"provider":"imap"}),
            &mut c,
            &[json!({"id":"INBOX"})],
            &cursors,
        )
        .unwrap();
        let rows = events(&out);
        for e in &rows {
            if e["cursor"] == "INBOX" {
                cursors["INBOX"] = e["value"].clone();
            }
        }
        assert_eq!(cursors["INBOX"]["rights"]["writable"], true);
        assert!(rows.iter().any(|e| e["coverage"]["writable"] == true));
        assert_eq!(state.lock().unwrap().selects, expected);
    }
}
#[test]
fn folder_graph_refreshes_evidence_once_and_discards_deleted_source() {
    let (url, log) = http(|r| {
        if r.path.ends_with("/token") {
            return (
                200,
                json!({"access_token":"fresh","refresh_token":"r2","expires_in":3600}).to_string(),
            );
        }
        if !r.headers.contains("Bearer fresh") {
            return (401, "{}".into());
        }
        (404, "{}".into())
    });
    let items=["a","b"].map(|id|json!({"sequence":if id=="a"{1}else{2},"remote":id,"keepServer":true,"verify":true,"action":{"source":"gone","type":"move","value":"trash"}}));
    let (events, result) = run_with(
        json!({"op":"queue","config":outlook(&url,&url)}),
        &[json!({"bulk":items}), Value::Null],
    );
    result.unwrap();
    let rows = events.iter().find_map(|e| e["results"].as_array()).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(
        rows.iter().all(|r| r["discardMissing"] == true),
        "{events:?}"
    );
    let log = log.lock().unwrap();
    assert_eq!(log.iter().filter(|r| r.path.ends_with("/token")).count(), 1);
    assert_eq!(
        log.iter()
            .filter(|r| r.path.contains("/gone/messages"))
            .count(),
        1
    );
    assert!(!log.iter().any(|r| r.path.contains("$batch")));
}

#[test]
fn folder_graph_refresh_after_scoped_conflict_verifies_before_retry() {
    let (url, log) = http(|r| {
        if r.path.ends_with("/token") {
            return (
                200,
                json!({"access_token":"fresh","refresh_token":"r2","expires_in":3600}).to_string(),
            );
        }
        if r.path.contains("$batch") {
            return (
                200,
                json!({"responses":[{"id":"1","status":409}]}).to_string(),
            );
        }
        if r.path.contains("/me/messages/a") {
            if !r.headers.contains("Bearer fresh") {
                return (401, "{}".into());
            }
            return (
                200,
                json!({"id":"a","parentFolderId":"Inbox","isRead":true}).to_string(),
            );
        }
        (404, "{}".into())
    });
    let item = json!({"sequence":1,"remote":"a","action":{"source":"Inbox","type":"mark read"}});
    let (events, result) = run_with(
        json!({"op":"queue","config":outlook(&url,&url)}),
        &[json!({"bulk":[item]}), Value::Null],
    );
    result.unwrap();
    let rows = events.iter().find_map(|e| e["results"].as_array()).unwrap();
    assert_eq!(rows[0]["evidence"], "verified", "{events:?}");
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.path.contains("$batch"))
            .count(),
        1
    );
}

#[test]
fn imap_folder_batch_move_uses_shared_definitive_refusal_allowlist_and_move_evidence() {
    let cert = fixtures::cert();
    let cases: &[(&str, &[&str], bool)] = &[
        // Definitive non-execution allowlist without evidence -> verified refusal.
        ("NO [NOPERM] Access denied", &[], true),
        ("BAD Syntax error", &[], true),
        ("NO [CANNOT] Move forbidden", &[], true),
        ("NO [TRYCREATE] No such mailbox", &[], true),
        ("NO [NONEXISTENT] Missing destination", &[], true),
        // Same definitive codes WITH COPYUID / EXPUNGE / VANISHED evidence -> review, never refused.
        (
            "NO [NOPERM] Partial move",
            &["* OK [COPYUID 99 7 41] Copied"],
            false,
        ),
        ("NO [CANNOT] Partial move", &["* 1 EXPUNGE"], false),
        ("NO [TRYCREATE] Partial move", &["* VANISHED 7"], false),
        // Ambiguous / non-allowlisted codes -> review, never refused.
        ("NO [OVERQUOTA] Mailbox full", &[], false),
        ("NO [READ-ONLY] Became read-only", &[], false),
        ("NO [SERVERBUG] Internal failure", &[], false),
        ("NO [CLIENTBUG] Client error", &[], false),
        ("NO Failed", &[], false),
    ];
    for (reply, untagged, expect_refused) in cases {
        let state = Arc::new(Mutex::new(fixtures::ImapState {
            bulk_trash: true,
            move_replies: std::collections::VecDeque::from([(*reply).to_owned()]),
            move_partial: std::collections::VecDeque::from([(
                false,
                untagged.iter().map(|s| (*s).to_owned()).collect(),
            )]),
            ..Default::default()
        }));
        let port = fixtures::imap(cert.server.clone(), state);
        let config = json!({
            "provider": "imap",
            "imapHost": "127.0.0.1",
            "imapPort": port,
            "imapTls": "STARTTLS",
            "smtpHost": "127.0.0.1",
            "smtpPort": 25,
            "smtpTls": "STARTTLS",
            "username": "u",
            "password": "p",
            "certificate": cert.pem,
            "testPinnedTls": true,
        });
        let item = json!({
            "sequence": 1,
            "remote": imap::remote_key("INBOX", 42, 7),
            "action": {
                "type": "move",
                "source": "INBOX",
                "value": "Papierkorb",
                "validity": 42,
                "destinationValidity": 99,
                "role": "inbox"
            }
        });
        let (events, result) = run_with(
            json!({"op": "queue", "config": config}),
            &[json!({"bulk": [item]}), Value::Null],
        );
        result.unwrap();
        let rows = events.iter().find_map(|e| e["results"].as_array()).unwrap();
        assert_eq!(
            rows.len(),
            1,
            "case `{reply}` untagged={untagged:?}: {events:?}"
        );
        if *expect_refused {
            assert_eq!(rows[0]["refused"], true, "case `{reply}`: {rows:?}");
            assert_eq!(rows[0]["folder"], "INBOX", "case `{reply}`: {rows:?}");
            assert_eq!(rows[0]["isRead"], false, "case `{reply}`: {rows:?}");
        } else {
            assert_ne!(
                rows[0]["refused"], true,
                "case `{reply}` untagged={untagged:?}: {rows:?}"
            );
            assert_eq!(
                rows[0]["review"], true,
                "case `{reply}` untagged={untagged:?}: {rows:?}"
            );
        }
    }
}

#[test]
fn large_sync_graph_resumes_stream_after_pipe_closes() {
    let base = Arc::new(Mutex::new(String::new()));
    let server = base.clone();
    let (url, log) = http(move |r| {
        let start = r
            .path
            .strip_prefix("/v1.0/page/")
            .map_or(150_000, |n| n.parse::<usize>().unwrap());
        let mut page = json!({"value":(start-100..start).rev().map(|n|json!({"id":n.to_string()})).collect::<Vec<_>>()});
        let base = server.lock().unwrap();
        if start > 100 {
            page["@odata.nextLink"] = json!(format!("{base}/v1.0/page/{}", start - 100));
        } else {
            page["@odata.deltaLink"] = json!(format!("{base}/v1.0/done"));
        }
        (200, page.to_string())
    });
    *base.lock().unwrap() = url.clone();
    let stream = |cursor: Value| {
        let g = graph::Graph::new("live", &test_env(&url));
        let (read, write) = std::io::pipe().unwrap();
        let worker = std::thread::spawn(move || {
            let mut io = Io::new(std::io::empty(), std::io::BufWriter::new(write));
            graph::sync(
                &mut io,
                &g,
                &[json!({"id":"inbox","role":"inbox"})],
                &json!({"inbox":cursor}),
            )
            .map_err(|e| e.to_string())
        });
        (
            worker,
            BufReader::new(read)
                .lines()
                .map(|line| {
                    let line = line.unwrap();
                    assert!(line.len() < 512);
                    serde_json::from_str::<Value>(&line).unwrap()
                })
                .filter(|event| event.get("reading").is_none()),
        )
    };
    let (worker, mut rows) = stream(Value::Null);
    assert_eq!(rows.next().unwrap()["begin"], "inbox");
    for n in (149900..150000).rev() {
        assert_eq!(rows.next().unwrap()["message"]["id"], n.to_string());
    }
    let checkpoint = rows.next().unwrap();
    drop(rows);
    assert!(worker.join().unwrap().is_err());
    assert_eq!(checkpoint["value"]["full"], true);
    assert_eq!(checkpoint["value"]["count"], 100);
    let (worker, rows) = stream(checkpoint["value"].clone());
    let mut remaining = 149900;
    let mut ended = false;
    for row in rows {
        if row["message"].is_object() {
            remaining -= 1;
            assert_eq!(row["message"]["id"], remaining.to_string());
        }
        if row["end"] == "inbox" {
            ended = true;
        }
    }
    worker.join().unwrap().unwrap();
    assert!(ended && remaining == 0);
    let requests = log.lock().unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.path.contains("/delta"))
            .count(),
        1
    );
    assert!(
        requests[0].path.contains("receivedDateTime%20desc")
            || requests[0].path.contains("receivedDateTime+desc")
    );
}

#[test]
fn large_sync_imap_starts_at_newest_and_resumes_below_checkpoint() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        large_inbox: 150_000,
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let config = proton(&cert, port, 1);
    let (first, result) = run_with(json!({"op":"sync","config":config}), &[json!([])]);
    assert!(result.is_err());
    let heads = first.iter().find_map(|v| v["heads"].as_array()).unwrap();
    assert_eq!(heads[0]["remote"], imap::remote_key("INBOX", 42, 150000));
    assert!(heads.len() <= 128);
    let checkpoint = first.iter().find(|v| v["scan"] == "INBOX").unwrap();
    let req = json!({"op":"sync","config":config,"cursors":{"INBOX":{"scan":checkpoint["value"]}}});
    // Simulate cached bodies and consume the entire remaining flag stream
    // without collecting 150k messages in the test harness.
    let (read, write) = std::io::pipe().unwrap();
    let worker = std::thread::spawn(move || {
        let mut io = Io::new(
            std::io::Cursor::new("[]\n".repeat(2400)),
            std::io::BufWriter::new(write),
        );
        let env = Env::for_tests(&req);
        run(&mut io, req, &env).map_err(|e| e.to_string())
    });
    let mut remaining = 150000 - heads.len() as u64;
    let mut ended = false;
    for line in BufReader::new(read).lines() {
        let line = line.unwrap();
        assert!(line.len() < 32768);
        let row: Value = serde_json::from_str(&line).unwrap();
        if let Some(page) = row["heads"].as_array() {
            assert!(page.len() <= 64);
            for head in page {
                assert_eq!(head["remote"], imap::remote_key("INBOX", 42, remaining));
                remaining -= 1;
            }
        }
        if row["scan"] == "INBOX" {
            assert_eq!(row["value"]["count"], 150000 - remaining);
        }
        if row["end"] == "INBOX" {
            ended = true;
        }
    }
    worker.join().unwrap().unwrap();
    assert!(ended && remaining == 0);
    assert!(!state
        .lock()
        .unwrap()
        .commands
        .iter()
        .any(|cmd| cmd == "UID SEARCH ALL"));
}

#[test]
fn large_sync_condstore_skips_only_unchanged_completed_scans() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        modseq: Some(900),
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let mut c = imap::Imap::connect(
        "127.0.0.1",
        port,
        "STARTTLS",
        net::pinned_tls(&cert.pem).unwrap(),
    )
    .unwrap();
    c.login("user", "pw").unwrap();
    let folders = [json!({"id":"INBOX","role":"inbox"})];
    let mut cursors = json!({});
    for (seq, expected) in [(900, true), (900, false), (901, true)] {
        state.lock().unwrap().modseq = Some(seq);
        let (mut io, out) = capture(&[json!([])]);
        imap::sync(
            &mut io,
            &json!({"provider":"imap"}),
            &mut c,
            &folders,
            &cursors,
        )
        .unwrap();
        let rows = events(&out);
        assert_eq!(rows.iter().any(|v| v["heads"].is_array()), expected);
        for row in rows {
            if row["cursor"] == "INBOX" {
                cursors["INBOX"] = row["value"].clone();
            }
            if row["end"] == "INBOX" {
                cursors["INBOX"]["scan"] = row["unchanged"].clone();
            }
        }
    }
}

#[test]
fn large_sync_refreshes_graph_token_on_the_interrupted_page() {
    let (url, log) = http(|r| {
        if r.headers.contains("Bearer old") {
            return (401, "{}".into());
        }
        let host = r
            .headers
            .lines()
            .find_map(|s| s.to_lowercase().strip_prefix("host: ").map(str::to_owned))
            .unwrap();
        (
            200,
            json!({"value":[],"@odata.deltaLink":format!("http://{host}/v1.0/done")}).to_string(),
        )
    });
    let mut g = graph::Graph::new("old", &test_env(&url));
    let (mut io, _) = capture(&[]);
    graph::sync_pages(
        &mut io,
        &mut g,
        &[json!({"id":"inbox"})],
        &json!({"inbox":{"next":format!("{url}/v1.0/page2"),"full":true,"count":50}}),
        &Value::Null,
        |_| Ok(graph::Graph::new("new", &test_env(&url))),
    )
    .unwrap();
    let requests = log.lock().unwrap();
    assert_eq!(requests.len(), 2);
    assert!(requests.iter().all(|r| r.path == "/v1.0/page2"));
}

fn interrupted_store(state: &Arc<Mutex<ImapState>>, dir: &std::path::Path) -> String {
    let cert = cert();
    let port = imap(cert.server.clone(), state.clone());
    let store = crate::store::Store::open(dir).unwrap();
    let mut config = proton(&cert, port, 1025);
    config["folders"] = json!([]);
    let account = store.connect_account(config).unwrap();
    assert!(crate::jobs::execute(&store, &account, json!({"op":"sync"})).is_err());
    assert!(!state.lock().unwrap().disconnect_at_one);
    account
}

#[test]
fn large_sync_imap_resume_sweeps_arrivals_and_drained_move_before_pruning() {
    let state = Arc::new(Mutex::new(ImapState {
        large_inbox: 66,
        snoozed_folder: true,
        disconnect_at_one: true,
        ..Default::default()
    }));
    let dir = tempfile::tempdir().unwrap();
    let a = interrupted_store(&state, dir.path());
    let s = crate::store::Store::open(dir.path()).unwrap();
    let scan = &s.cursors(&a).unwrap()["INBOX"]["scan"];
    assert_eq!(scan["remaining"], 2);
    assert_eq!(scan["before"], 3);
    assert_eq!(scan["top"], 66);
    let source = imap::remote_key("Folders/Snoozed", 99, 12);
    s.merge_remote(
        &a,
        &source,
        &json!({"folder":"Folders/Snoozed","subject":"Moved"}),
        &[],
    )
    .unwrap();
    let moved = s.remote_id(&a, &source).unwrap().unwrap();
    s.mail_action(&a, &moved, json!({"type":"move","value":"INBOX"}))
        .unwrap();
    s.merge_remote(
        &a,
        "stale",
        &json!({"folder":"INBOX","subject":"Stale"}),
        &[],
    )
    .unwrap();
    state.lock().unwrap().large_inbox = 131;
    crate::jobs::execute(&s, &a, json!({"op":"sync"})).unwrap();
    assert!(s.pending(&a).unwrap().is_empty());
    assert_eq!(state.lock().unwrap().moved_to.as_deref(), Some("INBOX"));
    assert_eq!(
        s.remote_id(&a, &imap::remote_key("INBOX", 42, 132))
            .unwrap(),
        Some(moved)
    );
    for uid in 1..=131 {
        assert!(
            s.remote_id(&a, &imap::remote_key("INBOX", 42, uid))
                .unwrap()
                .is_some(),
            "{uid}"
        );
    }
    assert!(s.remote_id(&a, "stale").unwrap().is_none());
    assert!(s.cursors(&a).unwrap()["INBOX"]["scan"].is_null());
}

#[test]
fn large_sync_imap_validity_change_discards_interrupted_marks() {
    let state = Arc::new(Mutex::new(ImapState {
        large_inbox: 65,
        disconnect_at_one: true,
        ..Default::default()
    }));
    let dir = tempfile::tempdir().unwrap();
    let a = interrupted_store(&state, dir.path());
    let s = crate::store::Store::open(dir.path()).unwrap();
    let old = imap::remote_key("INBOX", 42, 65);
    assert!(s.remote_id(&a, &old).unwrap().is_some());
    state.lock().unwrap().inbox_validity = Some(43);
    crate::jobs::execute(&s, &a, json!({"op":"sync"})).unwrap();
    assert!(s.remote_id(&a, &old).unwrap().is_none());
    for uid in 1..=65 {
        assert!(s
            .remote_id(&a, &imap::remote_key("INBOX", 43, uid))
            .unwrap()
            .is_some());
    }
}

#[test]
fn large_sync_bridge_rebuilds_interrupted_membership_and_bounds_large_bodies() {
    let state = Arc::new(Mutex::new(ImapState {
        large_inbox: 66,
        work_uids: (1..=65).collect(),
        disconnect_at_one: true,
        body_size: Some(5 << 20),
        ..Default::default()
    }));
    let dir = tempfile::tempdir().unwrap();
    let a = interrupted_store(&state, dir.path());
    let s = crate::store::Store::open(dir.path()).unwrap();
    // Exercise a continuation written by the previous implementation.
    s.set_cursor(
        &a,
        "Labels/Work",
        &json!({"validity":99,"labelRemaining":1}),
    )
    .unwrap();
    s.bridge_page(
        &a,
        "Labels/Work",
        &json!({"validity":98,"keys":{"90":"obsolete"}}),
        "old",
    )
    .unwrap();
    state.lock().unwrap().work_uids = (1..=66).filter(|&uid| uid != 65).collect();
    crate::jobs::execute(&s, &a, json!({"op":"sync"})).unwrap();
    for (validity, uid) in [(99, 65), (98, 90)] {
        assert_eq!(
            s.bridge_keys(&a, "Labels/Work", &json!(validity), &[json!(uid)])
                .unwrap(),
            json!({})
        );
    }
    for uid in [1, 2, 65, 66] {
        let id = s
            .remote_id(&a, &imap::remote_key("INBOX", 42, uid))
            .unwrap()
            .unwrap();
        let cats = s.record(&a, "Mail", &id).unwrap()["categories"].clone();
        assert_eq!(
            cats,
            if uid == 65 {
                json!([])
            } else {
                json!(["Labels/Work"])
            },
            "{uid}"
        );
    }
    let server = state.lock().unwrap();
    let bodies: Vec<_> = server
        .commands
        .iter()
        .filter(|c| c.contains("BODY.PEEK[]"))
        .collect();
    // 64 original label digests, two uncached on retry, then all 66 mail bodies.
    assert_eq!(bodies.len(), 132);
    assert!(bodies.iter().all(|c| !c.contains(',')));
}

#[test]
fn large_sync_condstore_validity_reset_prunes_flushed_move_before_unchanged_skip() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        large_inbox: 1,
        snoozed_folder: true,
        modseq: Some(900),
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let mut config = proton(&cert, port, 1025);
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    config["folders"] = json!([]);
    let dir = tempfile::tempdir().unwrap();
    let s = crate::store::Store::open(dir.path()).unwrap();
    let a = s.connect_account(config).unwrap();
    crate::jobs::execute(&s, &a, json!({"op":"sync"})).unwrap();
    let source = imap::remote_key("Folders/Snoozed", 99, 12);
    s.merge_remote(
        &a,
        &source,
        &json!({"folder":"Folders/Snoozed","subject":"Moved"}),
        &[],
    )
    .unwrap();
    let id = s.remote_id(&a, &source).unwrap().unwrap();
    s.mail_action(
        &a,
        &id,
        json!({"type":"move","source":"Folders/Snoozed","value":"INBOX"}),
    )
    .unwrap();
    crate::jobs::flush_moves(&s, &a).unwrap();
    let old = imap::remote_key("INBOX", 42, 2);
    assert_eq!(s.remote_id(&a, &old).unwrap(), Some(id));
    assert!(s.pending(&a).unwrap().is_empty());
    state.lock().unwrap().inbox_validity = Some(43);
    crate::jobs::execute(&s, &a, json!({"op":"sync"})).unwrap();
    assert!(s.remote_id(&a, &old).unwrap().is_none());
    assert!(s
        .remote_id(&a, &imap::remote_key("INBOX", 43, 2))
        .unwrap()
        .is_some());
    assert_eq!(s.cursors(&a).unwrap()["INBOX"]["scan"]["validity"], 43);
    state.lock().unwrap().commands.clear();
    crate::jobs::execute(&s, &a, json!({"op":"sync"})).unwrap();
    assert!(!state
        .lock()
        .unwrap()
        .commands
        .iter()
        .any(|cmd| cmd.starts_with("UID SEARCH")));
    assert_eq!(
        s.mail(&a, "INBOX", "", 0, false, false, &|| false)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn imap_policy_backfill_scans_unchanged_modseq_folder_and_not_junk_clears_server_keyword() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        allow_keywords: true,
        modseq: Some(777),
        keywords: std::collections::BTreeSet::from(["$Junk".into()]),
        ..Default::default()
    }));
    let port = imap(cert.server.clone(), state.clone());
    let config = json!({"provider": "imap"});
    let mut c = imap::Imap::connect(
        "127.0.0.1",
        port,
        "STARTTLS",
        net::pinned_tls(&cert.pem).unwrap(),
    )
    .unwrap();
    c.login("user", "pw").unwrap();

    // Build a matching completed scan cursor for INBOX with modseq=777.
    let cursor = json!({
        "INBOX": {
            "validity": 42,
            "keywords": true,
            "rights": {"validity": 42, "writable": true},
            "checkedAt": chrono::Utc::now().timestamp(),
            "scan": {"validity": 42, "modseq": 777, "exists": 1, "keywords": true}
        }
    });

    // Normal sync skips unchanged-MODSEQ INBOX without emitting heads.
    let (mut io, out) = capture(&[]);
    imap::sync(&mut io, &config, &mut c, &[json!({"id": "INBOX"})], &cursor).unwrap();
    assert!(
        !events(&out).iter().any(|e| e["heads"].is_array()),
        "normal sync skips unchanged-MODSEQ folder"
    );

    // Policy backfill MUST scan unchanged-MODSEQ INBOX and emit heads; when the store
    // requests header-only backfill (`{"bodies": [], "headers": [...]}`), IMAP fetches
    // ONLY `BODY.PEEK[HEADER]` (never `BODY.PEEK[]`) and emits `{"policy": ...}`.
    let remote = imap::remote_key("INBOX", 42, 7);
    let (mut io, out) = capture(&[json!({"bodies": [], "headers": [remote]})]);
    imap::sync_with_options(
        &mut io,
        &config,
        &mut c,
        &[json!({"id": "INBOX"})],
        &cursor,
        true,
        &Value::Null,
    )
    .unwrap();
    let evs = events(&out);
    assert!(
        evs.iter().any(|e| e["heads"].is_array()),
        "policy backfill must scan unchanged-MODSEQ folder"
    );
    let policy_ev = evs
        .iter()
        .find(|e| e.get("policy").is_some())
        .expect("header-only backfill must emit policy event");
    assert_eq!(
        policy_ev["policy"]["policyEvidenceVersion"],
        crate::pictures::POLICY_EVIDENCE_VERSION
    );
    assert_eq!(policy_ev["policy"]["remote"], remote);
    {
        let srv = state.lock().unwrap();
        assert!(
            srv.commands
                .iter()
                .any(|cmd| cmd.contains("BODY.PEEK[HEADER]")),
            "policy backfill must use BODY.PEEK[HEADER]: {:?}",
            srv.commands
        );
        assert!(
            !srv.commands
                .iter()
                .any(|cmd| cmd.contains("BODY.PEEK[HEADER.FIELDS")),
            "policy backfill must NOT strip ordinary headers via HEADER.FIELDS: {:?}",
            srv.commands
        );
        assert!(
            !srv.commands.iter().any(|cmd| cmd.contains("BODY.PEEK[]")),
            "header-only policy backfill must NOT fetch full BODY.PEEK[]: {:?}",
            srv.commands
        );
    }

    // Not junk on IMAP clears server-side $Junk keyword before moving.
    let reply = imap::apply(
        &config,
        &mut c,
        &remote,
        &json!({"type": "move", "value": "Archive", "notJunk": true}),
        |_| Ok(()),
    )
    .unwrap();
    assert!(!reply["remote"].as_str().unwrap_or("").is_empty());
    let srv = state.lock().unwrap();
    assert!(
        srv.stored.iter().any(|cmd| cmd.contains("-FLAGS ($Junk)")),
        "Not junk must clear $Junk on the server before moving: {:?}",
        srv.stored
    );
    assert_eq!(srv.moved_to.as_deref(), Some("Archive"));
    c.logout();
}

/// Which failed sends wait in the Outbox and are tried again: only those that
/// certainly sent nothing and may work later without any change.
#[test]
fn only_failures_that_may_clear_up_wait_in_the_outbox() {
    let boxed = |e: Box<dyn std::error::Error>| transient(e.as_ref());
    // No connection, or a server that can't be reached or looked up.
    assert!(boxed(Box::new(net::Unreachable(
        "Could not find smtp.example.test.".into()
    ))));
    for kind in [
        std::io::ErrorKind::TimedOut,
        std::io::ErrorKind::ConnectionRefused,
        std::io::ErrorKind::ConnectionReset,
        std::io::ErrorKind::UnexpectedEof,
        std::io::ErrorKind::NetworkUnreachable,
    ] {
        assert!(
            boxed(Box::new(std::io::Error::new(kind, "down"))),
            "{kind:?}"
        );
    }
    assert!(boxed(Box::new(ureq::Error::HostNotFound)));
    assert!(boxed(Box::new(ureq::Error::ConnectionFailed)));
    // A 4xx answer from the mail server, or Microsoft throttling.
    assert!(boxed(Box::new(smtp::Deferred("451 try later".into()))));
    assert!(boxed(Box::new(graph::Status(429, String::new()))));
    assert!(boxed(Box::new(graph::Status(
        403,
        "ErrorExceededMessageLimit".into()
    ))));
    // An address book that is busy or down, but not one that refuses. It did answer.
    for status in [408, 429, 500, 503, 599] {
        assert!(boxed(Box::new(address_book::Refused(status))), "{status}");
        assert!(!unreachable(&address_book::Refused(status)), "{status}");
    }
    for status in [400, 403, 404, 412, 428] {
        assert!(!boxed(Box::new(address_book::Refused(status))), "{status}");
    }
    // Any timeout, or a server error, before the message itself was handed over.
    assert!(boxed(Box::new(ureq::Error::Timeout(ureq::Timeout::Global))));
    assert!(boxed(Box::new(graph::Status(503, String::new()))));
    assert!(boxed(Box::new(proton::HttpStatus(503, "busy".into()))));
    assert!(boxed(Box::new(proton::HttpStatus(429, "slow down".into()))));
    assert!(!boxed(Box::new(proton::HttpStatus(
        413,
        "too large".into()
    ))));
    // Final refusals, unknown outcomes and anything Bareed can't tell stop.
    assert!(!boxed(Box::new(smtp::Permanent("550 no such user".into()))));
    assert!(!boxed(Box::new(Uncertain("Delivery is uncertain.".into()))));
    assert!(!boxed(Box::new(graph::Status(
        400,
        "ErrorInvalidRecipients".into()
    ))));
    // Microsoft gave up waiting for a request it may have read.
    assert!(!boxed(Box::new(graph::Status(408, String::new()))));
    assert!(!boxed("Enter a recipient.".into()));
    assert!(!boxed(Box::new(ureq::Error::BadUri("x".into()))));
    // The answer the desktop reads carries the same verdict.
    let answer = provider_error(&net::Unreachable("offline".into()));
    assert_eq!(
        (answer["transient"].clone(), answer["permanent"].clone()),
        (json!(true), json!(false))
    );
    let answer = provider_error(&smtp::Permanent("535 authentication failed".into()));
    assert_eq!(
        (answer["transient"].clone(), answer["permanent"].clone()),
        (json!(false), json!(true))
    );
}

/// A closed port and a hostname that does not resolve are both "unreachable",
/// with the same text as before.
#[test]
fn unreachable_servers_are_typed_and_keep_their_message() {
    let closed = std::net::TcpListener::bind("127.0.0.1:0")
        .unwrap()
        .local_addr()
        .unwrap()
        .port();
    let err = net::Stream::connect("127.0.0.1", closed).unwrap_err();
    assert!(err.is::<net::Unreachable>(), "{err}");
    assert!(transient(err.as_ref()));
    let err = net::Stream::connect("no-such-host.invalid", 465).unwrap_err();
    assert!(err.is::<net::Unreachable>(), "{err}");
}

/// Microsoft sends under the mailbox's own name (Bareed sets no From), and
/// the Reply-To from the account settings goes along when one is set.
#[test]
fn graph_sends_the_account_reply_to_and_leaves_the_name_to_microsoft() {
    let (url, log) = http(|r| match (r.method.as_str(), r.path.as_str()) {
        ("POST", "/v1.0/me/sendMail") => (202, String::new()),
        _ => (404, r#"{"error":{"code":"ErrorItemNotFound"}}"#.into()),
    });
    let g = graph::Graph::new("live", &test_env(&url));
    g.send(
        &json!({"to":"a@x.test","subject":"Hi","body":"b","senderReplyTo":"Team <team@x.test>"}),
    )
    .unwrap();
    g.send(&json!({"to":"a@x.test","subject":"Hi","body":"b"}))
        .unwrap();
    let reqs = log.lock().unwrap().clone();
    let first: Value = serde_json::from_str(&reqs[0].body).unwrap();
    assert_eq!(
        first["message"]["replyTo"],
        json!([{"emailAddress":{"name":"Team","address":"team@x.test"}}])
    );
    assert!(first["message"].get("from").is_none());
    let second: Value = serde_json::from_str(&reqs[1].body).unwrap();
    assert!(second["message"].get("replyTo").is_none());
}

/// The system's own answer to a name that can't be looked up, on every web
/// connection: nothing was sent, and it may work later.
#[test]
fn a_failed_name_lookup_is_known_to_have_sent_nothing() {
    const GONE: &str = "http://no-such-host.invalid";
    let raw = net::http(10, false).get(GONE).call().unwrap_err();
    assert!(matches!(raw, ureq::Error::HostNotFound), "{raw:?}");
    assert!(net::never_sent(&raw) && transient(&raw) && unreachable(&raw));
    let sent = graph::Graph::new("live", &test_env(GONE))
        .send(&json!({"to":"a@x.test","subject":"Hi","body":"b"}))
        .unwrap_err();
    assert!(
        !sent.is::<Uncertain>() && unreachable(sent.as_ref()),
        "{sent}"
    );
    let renewal = oauth::exchange(
        &test_env(GONE),
        &format!("{GONE}/token"),
        "Google",
        "expired",
        &[("a", "b")],
    )
    .unwrap_err();
    assert!(unreachable(renewal.as_ref()), "{renewal}");
    // A busy server answered: wait, but the connection is there.
    assert!(
        !unreachable(&smtp::Deferred("451".into()))
            && !unreachable(&graph::Status(503, String::new()))
    );
}

#[test]
fn t8_oversized_graph_message_refused_before_network_and_draft_kept() {
    let (url, log) = http(|_| (202, String::new()));
    let g = graph::Graph::new("live", &test_env(&url));

    // A draft whose HTML/body serializes past Microsoft Graph's 4 MB single-request JSON limit
    // (even with zero attachments, e.g. 3.8 MiB of '<' characters escaped or 4.2 MiB HTML).
    let huge_html = format!("<p>{}</p>", "a".repeat(4_300_000));
    let oversized_draft = json!({
        "to": "bob@example.test",
        "subject": "Huge Outlook mail",
        "body": "a".repeat(3_900_000),
        "html": huge_html,
    });

    let err = g
        .send(&oversized_draft)
        .expect_err("T8: oversized Graph message (>4 MB serialized JSON) must fail before sending");
    let msg = err.to_string();
    assert!(
        msg.to_lowercase().contains("shorten") || msg.to_lowercase().contains("too large"),
        "T8: error must tell the user plainly what to shorten, got: {msg}"
    );
    assert!(
        !err.is::<Uncertain>(),
        "T8: preflight size refusal must be a definite non-sent error, not Uncertain"
    );
    assert!(
        log.lock().unwrap().is_empty(),
        "T8: zero HTTP requests must be sent when serialized Graph payload exceeds 4 MB, got {} requests",
        log.lock().unwrap().len()
    );

    // Also verify schedule() refuses before network too!
    let mut scheduled = oversized_draft.clone();
    scheduled["sendAt"] = json!(1_900_000_000i64);
    let err_sched = g
        .schedule(&scheduled, |_| Ok(()), &mut |_| Ok(()))
        .expect_err("T8: oversized scheduled Graph message must also fail before network");
    assert!(!err_sched.is::<Uncertain>());
    assert!(log.lock().unwrap().is_empty());

    // And through a real Store draft record, confirm a failed send never removes or marks the draft sent!
    let dir = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let acct = store.accounts().unwrap()[0].id.clone();
    let stored = store
        .store_item(&acct, "drafts", oversized_draft.clone(), false)
        .unwrap();
    let draft_id = val(&stored, "/id");
    assert!(g.send(&stored).is_err());
    let still_there = store.record(&acct, "drafts", &draft_id).unwrap();
    assert!(still_there["serverSent"].is_null());
    assert_eq!(val(&still_there, "/subject"), "Huge Outlook mail");
}

#[test]
fn outlook_sync_refreshes_early_401_on_folders_and_heals_400_stale_delta_cursor() {
    let base = Arc::new(Mutex::new(String::new()));
    let b2 = base.clone();
    let (url, log) = http(move |r| {
        let base = b2.lock().unwrap().clone();
        let (method, path, _, _) = parts(r);
        if path.ends_with("/token") {
            return (
                200,
                json!({
                    "access_token": "fresh",
                    "refresh_token": "r2",
                    "expires_in": 3600
                })
                .to_string(),
            );
        }
        if !r.headers.contains("Bearer fresh") {
            return (
                401,
                json!({"error": {"code": "InvalidAuthenticationToken"}}).to_string(),
            );
        }
        match (method.as_str(), path.as_str()) {
            ("GET", "/v1.0/me/mailFolders/inbox") => (
                200,
                json!({"id": "inbox-id", "displayName": "Inbox"}).to_string(),
            ),
            // Optional unprovisioned well-known Archive folder returning HTTP 400 must not abort sync.
            ("GET", "/v1.0/me/mailFolders/archive") => (
                400,
                json!({"error": {"code": "ErrorFolderNotFound"}}).to_string(),
            ),
            ("GET", p) if p.starts_with("/v1.0/me/mailFolders/") && !p.contains("/messages") => (
                404,
                json!({"error": {"code": "ErrorFolderNotFound"}}).to_string(),
            ),
            ("GET", "/v1.0/me/mailFolders") => (
                200,
                json!({
                    "value": [
                        {"id": "inbox-id", "displayName": "Inbox", "childFolderCount": 0},
                        {"id": "vanished-id", "displayName": "Old Project", "childFolderCount": 0}
                    ]
                })
                .to_string(),
            ),
            // Exchange Online returns HTTP 400 ErrorSyncStateNotFound on expired delta tokens.
            ("GET", "/v1.0/stale-delta") => (
                400,
                json!({"error": {"code": "ErrorSyncStateNotFound"}}).to_string(),
            ),
            ("GET", "/v1.0/me/mailFolders/inbox-id/messages/delta") => (
                200,
                json!({
                    "value": [{"id": "m-healed", "isRead": false, "body": {"contentType": "html", "content": "<p>Recovered</p>"}}],
                    "@odata.deltaLink": format!("{base}/v1.0/fresh-delta")
                })
                .to_string(),
            ),
            // Non-inbox folder deleted concurrently between folders() and sync_pages().
            ("GET", "/v1.0/me/mailFolders/vanished-id/messages/delta") => (
                404,
                json!({"error": {"code": "ErrorFolderNotFound"}}).to_string(),
            ),
            ("GET", "/v1.0/me/inferenceClassification/overrides") => {
                (200, json!({"value": []}).to_string())
            }
            ("GET", "/v1.0/me") => (
                200,
                json!({"mail": "me@outlook.com", "userPrincipalName": "me@outlook.com"}).to_string(),
            ),
            _ => (404, "{}".into()),
        }
    });
    *base.lock().unwrap() = url.clone();
    let mut config = outlook(&url, &url);
    // Access token appears locally unexpired (+3600s), simulating Microsoft CAE early invalidation.
    config["oauth"]["accessToken"] = json!("stale");
    config["categoryConsentMissing"] = json!(true);
    config["providerAliasesFetchedAt"] = json!(chrono::Utc::now().timestamp());
    let (events, result) = run_with(
        json!({
            "op": "sync",
            "config": config,
            "cursors": {"inbox-id": format!("{url}/v1.0/stale-delta")},
            "skip": {}
        }),
        &[],
    );
    result.expect("Outlook sync must refresh early 401 and heal HTTP 400 stale delta cursor");
    assert!(
        events
            .iter()
            .any(|e| e["credentials"]["oauth"]["accessToken"] == "fresh"
                && e["credentials"]["oauth"]["refreshToken"] == "r2"),
        "rotated OAuth credentials must be emitted: {events:?}"
    );
    assert!(
        events.iter().any(|e| e["message"]["remote"] == "m-healed"),
        "restarted inbox delta must emit recovered message: {events:?}"
    );
    assert_eq!(
        events.last(),
        Some(&json!({"ok": true})),
        "sync must complete with ok:true: {events:?}"
    );
    assert!(
        log.lock()
            .unwrap()
            .iter()
            .any(|r| r.path.ends_with("/token")),
        "token refresh endpoint must have been called after early 401"
    );
}

#[test]
fn outlook_queue_and_organizer_refresh_on_early_401_and_surface_revoked_grant() {
    let revoked = Arc::new(Mutex::new(false));
    let rev2 = revoked.clone();
    let (url, _log) = http(move |r| {
        let (method, path, _, _) = parts(r);
        if path.ends_with("/token") {
            if *rev2.lock().unwrap() {
                return (
                    400,
                    json!({"error": "invalid_grant", "error_description": "AADSTS700082: expired"})
                        .to_string(),
                );
            }
            return (
                200,
                json!({
                    "access_token": "fresh",
                    "refresh_token": "r2",
                    "expires_in": 3600
                })
                .to_string(),
            );
        }
        if !r.headers.contains("Bearer fresh") {
            return (
                401,
                json!({"error": {"code": "InvalidAuthenticationToken"}}).to_string(),
            );
        }
        match (method.as_str(), path.as_str()) {
            ("POST", "/v1.0/$batch") => (
                200,
                json!({
                    "responses": [
                        {"id": "0", "status": 200, "body": {"id": "m1"}},
                        {"id": "1", "status": 200, "body": {"id": "m2"}}
                    ]
                })
                .to_string(),
            ),
            ("PATCH", "/v1.0/me/messages/m3") => (200, json!({"id": "m3"}).to_string()),
            ("GET", "/v1.0/me/calendars") => (
                200,
                json!({"value": [{"id": "cal-1", "name": "Calendar", "isDefaultCalendar": true}]})
                    .to_string(),
            ),
            ("GET", "/v1.0/me/calendars/cal-1/calendarView") => {
                (200, json!({"value": []}).to_string())
            }
            _ => (404, "{}".into()),
        }
    });

    let mut cfg = outlook(&url, &url);
    cfg["oauth"]["accessToken"] = json!("stale");
    let (events, result) = run_with(
        json!({"op": "queue", "config": cfg.clone()}),
        &[
            json!({"batch": [
                {"remote": "m1", "action": {"type": "classify", "value": "focused"}},
                {"remote": "m2", "action": {"type": "classify", "value": "other"}}
            ]}),
            json!({"remote": "m3", "action": {"type": "mark read"}}),
            Value::Null,
        ],
    );
    result.expect("queue_graph must refresh early 401 on batch and single actions");
    let batch_reply = events
        .iter()
        .find(|e| e["results"].is_array())
        .expect("batch results must be emitted");
    assert_eq!(
        batch_reply["results"],
        json!([{"remote": "m1"}, {"remote": "m2"}])
    );
    assert!(events.contains(&json!({"remote": "m3"})));

    // Calendar organizer listing also refreshes early 401 cleanly before any events are emitted.
    let (cal_events, cal_res) = run_with(
        json!({
            "op": "list-organizer",
            "kind": "calendar",
            "start": "2026-12-01T00:00:00Z",
            "end": "2026-12-31T23:59:59Z",
            "config": cfg.clone()
        }),
        &[],
    );
    cal_res.expect("list-organizer must refresh early 401");
    assert_eq!(
        cal_events
            .iter()
            .filter(|e| e["calendars"].is_array())
            .count(),
        1,
        "calendars must be emitted once after 401 refresh: {cal_events:?}"
    );

    // When the refresh token itself is revoked, queue_graph surfaces oauth::EXPIRED clearly.
    *revoked.lock().unwrap() = true;
    let (rev_events, rev_res) = run_with(
        json!({"op": "queue", "config": cfg}),
        &[
            json!({"remote": "m3", "action": {"type": "mark read"}}),
            Value::Null,
        ],
    );
    rev_res.unwrap();
    assert!(
        rev_events.iter().any(|e| e["error"] == oauth::EXPIRED),
        "revoked refresh token must surface EXPIRED message: {rev_events:?}"
    );
}
