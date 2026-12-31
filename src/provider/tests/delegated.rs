//! Sending for a shared mailbox: who the message is from, where it is made,
//! and that it never goes out in the user's own name instead.
use super::shared_mailboxes::{missing, mounted, server};
use super::*;

fn draft(mode: &str) -> Value {
    json!({"to":"ann@example.test","subject":"Offer","body":"Hello",
        "delegatedSender":{"owner":"sales@example.test","name":"Sales","mode":mode,"mount":"m1"}})
}
fn send(url: &str, body: Value) -> (Vec<Value>, Result<()>) {
    run_with(json!({"op":"send","config":mounted(url),"body":body}), &[])
}
fn body_of(r: &Request) -> Value {
    serde_json::from_str(&r.body).unwrap()
}
fn accepts() -> (String, Arc<Mutex<Vec<Request>>>) {
    server(|method, path, _, _, _| match (method, path) {
        ("POST", p)
            if p.ends_with("/sendMail") || p.ends_with("/reply") || p.ends_with("/replyAll") =>
        {
            (202, Value::Null)
        }
        _ => missing(),
    })
}

#[test]
fn send_as_names_the_mailbox_and_send_on_behalf_names_both() {
    let (url, log) = accepts();
    for mode in ["as", "onBehalf"] {
        send(&url, draft(mode)).1.unwrap();
    }
    let log = log.lock().unwrap();
    assert!(log
        .iter()
        .all(|r| r.path == "/v1.0/users/sales%40example.test/sendMail"));
    let messages: Vec<Value> = log.iter().map(|r| body_of(r)["message"].clone()).collect();
    let sales = json!({"emailAddress":{"address":"sales@example.test","name":"Sales"}});
    assert_eq!(
        (&messages[0]["from"], &messages[1]["from"]),
        (&sales, &sales)
    );
    assert!(messages[0]["sender"].is_null());
    assert_eq!(
        messages[1]["sender"]["emailAddress"]["address"],
        "me@example.test"
    );
}

#[test]
fn mime_carries_the_sender_only_on_behalf() {
    let build = |mode: &str, by: &str| {
        let mut d = draft(mode);
        d["delegatedSender"]["by"] = json!(by);
        mime::build("sales@example.test", &d).map(|raw| String::from_utf8(raw).unwrap())
    };
    let behalf = build("onBehalf", "me@example.test").unwrap();
    assert!(
        behalf
            .lines()
            .any(|l| l.starts_with("From:") && l.contains("sales@example.test")),
        "{behalf}"
    );
    assert!(
        behalf
            .lines()
            .any(|l| l.starts_with("Sender:") && l.contains("me@example.test")),
        "{behalf}"
    );
    let sent_as = build("as", "me@example.test").unwrap();
    assert!(
        !sent_as.contains("Sender:") && !sent_as.contains("me@example.test"),
        "{sent_as}"
    );
    assert!(build("onBehalf", "me@example.test\r\nBcc: x@example.test").is_err());
    assert!(build("onBehalf", "").is_err());
}

#[test]
fn delegated_html_cc_bcc_cid_and_attachments_round_trip() {
    let (url, log) = accepts();
    let mut d = draft("as");
    d["cc"] = json!("cc@example.test");
    d["bcc"] = json!("bcc@example.test");
    d["html"] = json!("<p>Hi</p><img src=\"cid:pic@bareed\">");
    d["attachments"] = json!([
        {"name":"pic.png","contentType":"image/png","contentBytes":"AQID","isInline":true,"contentId":"pic@bareed"},
        {"name":"doc.txt","contentType":"text/plain","contentBytes":"aGk="}]);
    send(&url, d).1.unwrap();
    let sent = body_of(&log.lock().unwrap()[0])["message"].clone();
    assert_eq!(
        sent["ccRecipients"][0]["emailAddress"]["address"],
        "cc@example.test"
    );
    assert_eq!(
        sent["bccRecipients"][0]["emailAddress"]["address"],
        "bcc@example.test"
    );
    assert!(sent["body"]["content"]
        .as_str()
        .unwrap()
        .contains("cid:pic@bareed"));
    assert_eq!(sent["attachments"][0]["contentId"], "pic@bareed");
    assert_eq!(sent["attachments"][0]["contentBytes"], "AQID");
    assert_eq!(sent["attachments"][1]["name"], "doc.txt");
}

#[test]
fn shared_reply_all_preserves_source_owner_and_thread() {
    let (url, log) = accepts();
    let mut d = draft("as");
    d["replyRemote"] = json!("v1:shared:m1:source");
    d["replyMethod"] = json!("replyAll");
    send(&url, d.clone()).1.unwrap();
    // The source is in the user's own mailbox, or in another shared one:
    // Microsoft can't answer it from here, so it goes as a new message.
    for elsewhere in ["source", "v1:shared:m2:source"] {
        d["replyRemote"] = json!(elsewhere);
        send(&url, d.clone()).1.unwrap();
    }
    let log = log.lock().unwrap();
    let paths: Vec<_> = log.iter().map(|r| r.path.as_str()).collect();
    let mailbox = "/v1.0/users/sales%40example.test";
    assert_eq!(
        paths,
        [
            format!("{mailbox}/messages/source/replyAll"),
            format!("{mailbox}/sendMail"),
            format!("{mailbox}/sendMail")
        ]
    );
}

#[test]
fn revoked_send_scope_never_falls_back_to_personal() {
    let (url, log) = accepts();
    let mut config = mounted(&url);
    config["oauth"]["scope"] = json!("Mail.ReadWrite Mail.Send Mail.ReadWrite.Shared");
    let (_, result) = run_with(json!({"op":"send","config":config,"body":draft("as")}), &[]);
    assert!(result.is_err());
    // The mailbox was closed, or the choice can't be read.
    let mut config = mounted(&url);
    config["sharedMailboxes"] = json!({"m2":"help@example.test"});
    assert!(
        run_with(json!({"op":"send","config":config,"body":draft("as")}), &[])
            .1
            .is_err()
    );
    for broken in [
        json!("sales@example.test"),
        json!({"owner":"sales@example.test","mode":"other"}),
        json!({"owner":"","mode":"as"}),
    ] {
        let mut d = draft("as");
        d["delegatedSender"] = broken;
        assert!(send(&url, d).1.is_err());
    }
    assert_eq!(
        log.lock().unwrap().len(),
        0,
        "nothing goes out, from anyone"
    );
}

#[test]
fn delegated_403_keeps_the_original_draft() {
    let (url, log) = server(|_, _, _, _, _| {
        (
            403,
            json!({"error":{"code":"ErrorSendAsDenied","message":"sales@example.test"}}),
        )
    });
    let dir = tempfile::tempdir().unwrap();
    let s = crate::store::Store::open(dir.path()).unwrap();
    let mut config = mounted(&url);
    config["id"] = json!("a");
    config["folders"] = json!([]);
    s.save_config("a", &config).unwrap();
    let mut d = draft("onBehalf");
    // Not among the open mailboxes: named by its address alone.
    d["delegatedSender"]
        .as_object_mut()
        .unwrap()
        .remove("mount");
    let answer =
        crate::jobs::execute(&s, "a", json!({"op":"send","bypassUndo":true,"body":d})).unwrap();
    let told = val(&answer, "/error");
    assert!(!told.is_empty() && !told.contains('@'), "{told}");
    assert_ne!(answer["uncertain"], true);
    let kept = s.record("a", "drafts", &val(&answer, "/draftId")).unwrap();
    assert_eq!(kept["delegatedSender"], d["delegatedSender"]);
    assert_eq!(
        (&kept["subject"], &kept["body"]),
        (&d["subject"], &d["body"])
    );
    assert_eq!(
        log.lock().unwrap().len(),
        1,
        "one attempt, and none from the user's own address"
    );
}

#[test]
fn ambiguous_handover_never_automatically_resubmits() {
    let (url, log) = server(|_, _, _, _, _| (503, json!({"error":{"code":"ServiceUnavailable"}})));
    let error = send(&url, draft("as")).1.unwrap_err();
    assert!(error.is::<Uncertain>(), "{error}");
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[test]
fn scheduled_and_outbox_retry_revalidate_original_identity() {
    let (url, log) = server(|method, path, _, _, _| match (method, path) {
        ("POST", p) if p.ends_with("/send") => (202, Value::Null),
        ("POST", p) if p.ends_with("/messages") => (201, json!({"id":"d1"})),
        _ => missing(),
    });
    let mut d = draft("as");
    d["sendAt"] = json!(4_000_000_000_i64);
    let request = |config: Value, d: &Value| {
        run_with(
            json!({"op":"send","config":config,"body":d,"checkpoint":true,"due":true}),
            &[json!({"continue":true})],
        )
    };
    let (events, result) = request(mounted(&url), &d);
    result.unwrap();
    // The ID says whose Outbox it waits in, for when it is cancelled.
    assert_eq!(events.last().unwrap()["remote"], "v1:shared:m1:d1");
    assert!(log
        .lock()
        .unwrap()
        .iter()
        .all(|r| r.path.starts_with("/v1.0/users/sales%40example.test/")));
    log.lock().unwrap().clear();
    let mut later = mounted(&url);
    later["oauth"]["scope"] = json!("Mail.ReadWrite Mail.Send");
    assert!(request(later, &d).1.is_err());
    assert!(log.lock().unwrap().is_empty());
}

#[test]
fn delegated_large_upload_cleanup_uses_original_mailbox() {
    use base64::engine::general_purpose::STANDARD as B64;
    let (url, log) = server(|method, path, _, _, _| match (method, path) {
        ("POST", p) if p.ends_with("/createUploadSession") => {
            (500, json!({"error":{"code":"ServerBusy"}}))
        }
        ("POST", p) if p.ends_with("/messages") => (201, json!({"id":"d1"})),
        ("DELETE", _) => (204, Value::Null),
        _ => missing(),
    });
    let mut d = draft("as");
    d["attachments"] = json!([{"name":"video.mp4","contentType":"video/mp4","contentBytes":B64.encode(vec![7_u8; 4 << 20])}]);
    assert!(send(&url, d).1.is_err());
    // A draft an earlier try left is removed where it was made, though the
    // message is sent from the user's own address now.
    let own = json!({"to":"ann@example.test","subject":"Offer","body":"Hello","serverDrafts":["v1:shared:m2:left"]});
    let _ = send(&url, own);
    let log = log.lock().unwrap();
    let mailbox = "/v1.0/users/sales%40example.test/messages";
    assert_eq!(log[0].path, mailbox);
    assert!(log
        .iter()
        .any(|r| r.method == "DELETE" && r.path == format!("{mailbox}/d1")));
    assert!(log.iter().any(|r| r
        .path
        .starts_with("/v1.0/users/help%40example.test/messages/left")));
    assert!(!log.iter().any(|r| r.path.contains("/me/messages/left")));
}

#[test]
fn cross_mailbox_reply_preserves_in_reply_to_and_references_via_mime() {
    use base64::engine::general_purpose::STANDARD as B64;
    let (url, log) = accepts();
    // Answered from the shared mailbox, but the message is in another; and
    // from the user's own address, to a message in the shared one.
    let mut theirs = draft("as");
    theirs["replyRemote"] = json!("v1:shared:m2:source");
    let mut own =
        json!({"to":"ann@example.test","subject":"Offer","body":"Hello","bcc":"bcc@example.test"});
    own["replyRemote"] = json!("v1:shared:m1:source");
    for (mut d, path, from) in [
        (
            theirs,
            "/v1.0/users/sales%40example.test/sendMail",
            "sales@example.test",
        ),
        (own, "/v1.0/me/sendMail", "me@example.test"),
    ] {
        d["replyMethod"] = json!("reply");
        d["inReplyTo"] = json!("<parent@example.test>");
        d["references"] = json!("<root@example.test> <parent@example.test>");
        // Options that were chosen and taken back ask for nothing.
        d["rightsPolicy"] = json!("");
        d["sensitivityLabel"] = json!("  ");
        send(&url, d).1.unwrap();
        let log = log.lock().unwrap();
        let sent = log.last().unwrap();
        assert_eq!(sent.path, path);
        assert!(sent
            .headers
            .to_lowercase()
            .contains("content-type: text/plain"));
        let raw = String::from_utf8(B64.decode(sent.body.trim()).unwrap()).unwrap();
        let header = |name: &str| {
            raw.replace("\r\n ", " ")
                .replace("\r\n\t", " ")
                .lines()
                .find(|l| l.to_lowercase().starts_with(&format!("{name}:")))
                .unwrap_or_else(|| panic!("no {name} in {raw}"))
                .to_owned()
        };
        assert!(header("in-reply-to").contains("<parent@example.test>"));
        let references = header("references");
        assert!(references.contains("<root@example.test>"), "{references}");
        assert!(references.contains("<parent@example.test>"), "{references}");
        assert!(header("from").contains(from));
        assert!(header("to").contains("ann@example.test"));
        if from.starts_with("me@") {
            assert!(header("bcc").contains("bcc@example.test"));
        }
    }
    // In the mailbox it is sent from, Microsoft answers the message itself.
    let mut d = draft("as");
    d["replyRemote"] = json!("v1:shared:m1:source");
    d["replyMethod"] = json!("reply");
    d["inReplyTo"] = json!("<parent@example.test>");
    send(&url, d).1.unwrap();
    assert!(log
        .lock()
        .unwrap()
        .last()
        .unwrap()
        .path
        .ends_with("/messages/source/reply"));
}

#[test]
fn null_or_stripped_delegated_sender_never_falls_back_to_personal() {
    let (url, log) = accepts();
    let plain = || json!({"to":"ann@example.test","subject":"Offer","body":"Hello"});
    for lost in [
        json!({"delegatedSender":null}),
        json!({"senderKind":"delegated"}),
        json!({"senderKind":"delegated","delegatedSender":null}),
        json!({"senderKind":"other"}),
        json!({"senderKind":null}),
        json!({"senderKind":1}),
    ] {
        let mut d = plain();
        for (field, value) in lost.as_object().unwrap() {
            d[field.as_str()] = value.clone();
        }
        assert!(delivery::delegated(&d).is_err(), "{lost}");
        assert!(send(&url, d).1.is_err(), "{lost}");
    }
    assert!(
        log.lock().unwrap().is_empty(),
        "nothing goes out, from anyone"
    );
    // One that is said to be the user's own still goes.
    let mut d = plain();
    d["senderKind"] = json!("personal");
    send(&url, d).1.unwrap();
    assert_eq!(log.lock().unwrap()[0].path, "/v1.0/me/sendMail");
}

#[test]
fn oversized_and_scheduled_cross_mailbox_replies_stamp_mapi_threading_properties() {
    use base64::engine::general_purpose::STANDARD as B64;
    const PARENT: &str = "String 0x1042";
    const THREAD: &str = "String 0x1039";
    let (url, log) = server(|method, path, _, _, _| match (method, path) {
        ("POST", p) if p.ends_with("/createUploadSession") => {
            (500, json!({"error":{"code":"ServerBusy"}}))
        }
        ("POST", p) if p.ends_with("/send") || p.ends_with("/reply") => (202, Value::Null),
        ("POST", p) if p.ends_with("/messages") || p.ends_with("/createReply") => {
            (201, json!({"id":"d1"}))
        }
        ("PATCH", _) => (200, json!({"id":"d1"})),
        ("DELETE", _) => (204, Value::Null),
        _ => missing(),
    });
    let reply = |source: &str| {
        let mut d = draft("as");
        d["replyRemote"] = json!(source);
        d["replyMethod"] = json!("reply");
        d["inReplyTo"] = json!("<parent@example.test>");
        d["references"] = json!("<root@example.test> <parent@example.test>");
        d
    };
    let large = |mut d: Value| {
        d["attachments"] = json!([{"name":"video.mp4","contentType":"video/mp4","contentBytes":B64.encode(vec![7_u8; 4 << 20])}]);
        d
    };
    let scheduled = |mut d: Value| {
        d["sendAt"] = json!(4_000_000_000_i64);
        d["messageSensitivity"] = json!("Private");
        run_with(
            json!({"op":"send","config":mounted(&url),"body":d,"checkpoint":true,"due":true}),
            &[json!({"continue":true})],
        )
        .1
        .unwrap();
    };
    // The draft made first, and its properties by ID.
    let made = || {
        let log = log.lock().unwrap();
        let first = &log[0];
        assert_eq!(
            (first.method.as_str(), first.path.as_str()),
            ("POST", "/v1.0/users/sales%40example.test/messages")
        );
        let body = body_of(first);
        let headers = body["internetMessageHeaders"].to_string().to_lowercase();
        assert!(
            !headers.contains("in-reply-to") && !headers.contains("references"),
            "{headers}"
        );
        body["singleValueExtendedProperties"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| (val(p, "/id"), val(p, "/value")))
            .collect::<Vec<_>>()
    };
    let has = |props: &[(String, String)], id: &str, value: &str| {
        let of: Vec<_> = props.iter().filter(|p| p.0 == id).collect();
        assert_eq!(of.len(), 1, "{id}: {props:?}");
        assert_eq!(of[0].1, value, "{id}");
    };
    let threaded = |props: &[(String, String)]| {
        has(props, PARENT, "<parent@example.test>");
        has(props, THREAD, "<root@example.test> <parent@example.test>");
        assert!(
            props.iter().any(|p| p.0.ends_with("Name BareedDraftTag")),
            "{props:?}"
        );
    };

    // Too large to be sent whole. The upload is refused; the draft was made.
    assert!(send(&url, large(reply("v1:shared:m2:source"))).1.is_err());
    threaded(&made());

    log.lock().unwrap().clear();
    scheduled(reply("v1:shared:m2:source"));
    let props = made();
    threaded(&props);
    has(&props, "SystemTime 0x3FEF", "2096-10-02T07:06:40Z");
    has(&props, "Integer 0x0036", "2");

    // In the mailbox it is sent from, Microsoft makes the reply and names it.
    log.lock().unwrap().clear();
    let same = || reply("v1:shared:m1:source");
    send(&url, same()).1.unwrap();
    assert!(send(&url, large(same())).1.is_err());
    scheduled(same());
    let log = log.lock().unwrap();
    for ending in ["/reply", "/createReply"] {
        assert!(log.iter().any(|r| r.path.ends_with(ending)), "{ending}");
    }
    assert!(log.iter().any(|r| r.method == "PATCH"));
    for r in log.iter() {
        assert!(
            !r.body.contains(PARENT) && !r.body.contains(THREAD),
            "{}",
            r.path
        );
    }
}
