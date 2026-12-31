//! Search on the server for mail that is not on this computer.
use super::*;
// `super::online` is this module.
use crate::provider::online;

fn asked(query: &str) -> Option<Value> {
    online::ask(&crate::search::parse(query).unwrap())
}
/// The fields and values after `?` in a request.
fn query(path: &str) -> Vec<(String, String)> {
    url::Url::parse(&format!("http://localhost{path}"))
        .unwrap()
        .query_pairs()
        .into_owned()
        .collect()
}

#[test]
fn each_service_is_asked_in_its_own_words() {
    let ask = asked(
        "budget from:ann subject:plan after:2026-01-02 before:2026-02-03 has:attachment is:unread",
    )
    .unwrap();
    assert_eq!(
        online::keywords(&ask),
        "\"budget\" from:\"ann\" subject:\"plan\" received>=2026-01-02 received<2026-02-03 hasAttachments:true"
    );
    assert_eq!(
        online::gmail(&ask),
        "\"budget\" from:\"ann\" subject:\"plan\" after:2026/01/02 before:2026/02/03 has:attachment is:unread"
    );
    let some = |s: &str| Some(s.to_owned());
    assert_eq!(
        online::criteria(&ask),
        [
            ("TEXT".to_owned(), some("budget")),
            ("FROM".to_owned(), some("ann")),
            ("SUBJECT".to_owned(), some("plan")),
            ("SINCE 2-Jan-2026".to_owned(), None),
            ("BEFORE 3-Feb-2026".to_owned(), None),
            ("UNSEEN".to_owned(), None),
        ]
    );
    let proton = online::proton(&ask).unwrap();
    assert_eq!(proton["Keyword"], "budget");
    assert_eq!(proton["From"], "ann");
    assert_eq!(proton["Begin"], 1_767_312_000);
    assert_eq!(proton["Attachments"], 1);
    assert_eq!(proton["Unread"], 1);
    assert!(proton.get("To").is_none());
}

#[test]
fn a_query_no_server_understands_is_not_sent() {
    for query in ["", "is:flagged", "is:unread"] {
        assert!(asked(query).is_none(), "{query}");
    }
    // Text can't break out of its quotes.
    let ask = json!({"words":["a"]});
    assert_eq!(online::keywords(&ask), "\"a\"");
    let mut filter = crate::search::parse("word").unwrap();
    filter.words = vec!["a\" OR from:\"x\\".into()];
    let ask = online::ask(&filter).unwrap();
    assert_eq!(online::gmail(&ask).matches('"').count(), 2);
    assert!(!online::gmail(&ask).contains('\\'));
}

#[test]
fn only_folders_with_mail_of_their_own_are_searched() {
    for (folder, searched) in [
        (json!({"id":"INBOX","role":"inbox"}), true),
        (json!({"id":"x","role":"label"}), false),
        (json!({"id":"x","virtual":true}), false),
        (json!({"id":"@star"}), false),
        (json!({"id":""}), false),
    ] {
        assert_eq!(online::searched(&folder), searched, "{folder}");
    }
}

#[test]
fn microsoft_hits_are_read_only_when_the_desktop_lacks_them() {
    let (url, log) = http(|r| {
        if r.path.starts_with("/v1.0/me/messages?") {
            return (
                200,
                json!({"value":[{"id":"new","parentFolderId":"in"},{"id":"known","parentFolderId":"in"},
                    {"id":"gone","parentFolderId":"in"},{"id":"hidden","parentFolderId":"elsewhere"}],
                    "@odata.nextLink":"https://graph.example.test/next"})
                .to_string(),
            );
        }
        if r.path.starts_with("/v1.0/me/messages/new?") {
            return (
                200,
                json!({"id":"new","subject":"Old budget","flag":{"flagStatus":"flagged"},
                    "body":{"contentType":"html","content":"<p>Text</p>"},"localEdit":true})
                .to_string(),
            );
        }
        (
            404,
            json!({"error":{"code":"ErrorItemNotFound"}}).to_string(),
        )
    });
    let mut config = outlook(&url, &url);
    config["folders"] = json!([{"id":"in","role":"inbox"}]);
    let (events, result) = run_with(
        json!({"op":"search-online","config":config,"ask":{"words":["old \"budget"]}}),
        &[json!(["new", "gone"])],
    );
    result.unwrap();
    let hits = events.iter().find(|e| e["hits"].is_array()).unwrap();
    assert_eq!(hits["hits"], json!(["new", "known", "gone"]));
    let found: Vec<&Value> = events
        .iter()
        .map(|e| &e["message"])
        .filter(|m| m.is_object())
        .collect();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["remote"], "new");
    assert_eq!(found[0]["folder"], "in");
    assert_eq!(found[0]["flagged"], true);
    assert!(found[0]["localEdit"].is_null());
    let last = events.last().unwrap();
    assert_eq!((&last["ok"], &last["more"]), (&json!(true), &json!(true)));

    let log = log.lock().unwrap();
    let search = log
        .iter()
        .find(|r| r.path.starts_with("/v1.0/me/messages?"))
        .unwrap();
    assert!(query(&search.path).contains(&("$top".into(), online::HITS.to_string())));
    assert!(log.iter().all(|r| !r.path.contains("/messages/known")));
    assert!(log.iter().all(|r| r.method == "GET"));
}

#[test]
fn imap_looks_in_every_folder_without_changing_a_message() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState::default()));
    let mut config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
    config["folders"] = json!([{"id":"Archive","role":"archive"},{"id":"INBOX","role":"inbox"},
        {"id":"@all","virtual":true}]);
    let hit = imap::remote_key("INBOX", 42, 7);
    // The fixture finds a message by the ID that is searched for.
    let ask = json!({"words":["invoice-07@example.test"],"read":false});
    let search = |config: &Value, wanted: Value| {
        let (events, result) = run_with(
            json!({"op":"search-online","config":config,"ask":ask}),
            &[wanted],
        );
        result.unwrap();
        events
    };
    let events = search(&config, json!([hit]));
    assert_eq!(events[0]["hits"], json!([hit]));
    assert_eq!(events[1]["message"]["remote"], hit.as_str());
    assert_eq!(events[1]["message"]["folder"], "INBOX");
    assert_eq!(events[1]["message"]["subject"], "Invoice-07.pdf");
    assert_eq!(events.last().unwrap()["more"], false);
    {
        let log = &state.lock().unwrap().commands;
        assert!(log
            .iter()
            .any(|c| c.contains("SEARCH TEXT \"invoice-07@example.test\" UNSEEN")));
        assert!(log
            .iter()
            .any(|c| c.starts_with("EXAMINE") && c.contains("Archive")));
        assert!(!log
            .iter()
            .any(|c| c.starts_with("SELECT") || c.contains("STORE")));
    }
    // A message that is here already is not read again.
    let events = search(&config, json!([]));
    assert!(events.iter().all(|e| e["message"].is_null()));
}

#[test]
fn a_search_for_attachments_alone_is_never_a_bare_search_of_everything() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState::default()));
    let mut config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
    config["folders"] = json!([{"id":"INBOX","role":"inbox"}]);
    let (events, result) = run_with(
        json!({"op":"search-online","config":config,"ask":asked("has:attachment").unwrap()}),
        &[],
    );
    result.unwrap();
    let last = events.last().unwrap();
    assert_eq!(last["unable"], "attachment");
    assert_eq!(
        online::Unable::named("attachment"),
        Some(online::Unable::Attachment)
    );
    assert!(events.iter().all(|e| e["hits"].is_null()));
    let log = &state.lock().unwrap().commands;
    assert!(!log.iter().any(|c| c.contains("SEARCH")), "{log:?}");
}

#[test]
fn proton_is_not_asked_about_message_text_it_can_not_read() {
    let ask = asked("body:secret from:ann").unwrap();
    let sent = online::proton(&ask).unwrap();
    assert_eq!(sent, json!({"From":"ann"}));
    // Without the text nothing would limit the search.
    assert!(online::proton(&asked("body:secret").unwrap()).is_none());
    assert!(online::proton(&asked("body:secret is:unread").unwrap()).is_none());
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let note = |unable: Vec<online::Unable>, proton| {
        online::Found {
            asked: 1,
            unable,
            proton,
            ..Default::default()
        }
        .note()
    };
    assert!(note(vec![], true).contains("not the encrypted message text"));
    let refused = note(vec![online::Unable::Body], true);
    assert!(refused.contains("encrypted messages"), "{refused}");
    assert!(!refused.contains("no more mail"), "{refused}");
}

#[test]
fn a_folder_that_is_not_found_never_becomes_the_whole_mailbox() {
    use crate::search::Reach;
    let config = json!({"folders":[{"id":"in","name":"Inbox","role":"inbox"},
        {"id":"w","name":"Work","role":""},{"id":"@star","name":"Starred","role":"","virtual":true}]});
    let places = |shown, named, reach| online::places(&config, shown, named, reach);
    assert_eq!(places("w", None, Reach::Folder), Ok(json!(["w"])));
    assert_eq!(places("w", None, Reach::Mailbox), Ok(Value::Null));
    assert_eq!(places("in", Some("work"), Reach::Mailbox), Ok(json!(["w"])));
    for (shown, named) in [("gone", None), ("@star", None), ("in", Some("nowhere"))] {
        assert_eq!(
            places(shown, named, Reach::Folder),
            Err(online::Unable::Folder)
        );
    }
    let scope = |only: Value| online::scope(&config["folders"], &only);
    assert_eq!(scope(Value::Null), Ok(None));
    assert_eq!(scope(json!(["w"])), Ok(Some(vec!["w".to_owned()])));
    for lost in [json!([]), json!(["gone"]), json!(["w", "gone"])] {
        assert_eq!(scope(lost), Err(online::Unable::Folder));
    }
}

#[test]
fn microsoft_is_asked_only_in_the_folder_that_was_chosen() {
    let (url, log) = http(|_| (200, json!({"value":[]}).to_string()));
    let mut config = outlook(&url, &url);
    config["folders"] = json!([{"id":"in","role":"inbox"},{"id":"w","role":""}]);
    let search = |folders: Value| {
        let (events, result) = run_with(
            json!({"op":"search-online","config":config,"folders":folders,"ask":{"words":["plan"]}}),
            &[json!([])],
        );
        result.unwrap();
        events.last().unwrap().clone()
    };
    search(json!(["w"]));
    {
        let log = log.lock().unwrap();
        assert!(!log.is_empty());
        assert!(log
            .iter()
            .all(|r| r.path.contains("/mailFolders/w/messages")));
    }
    log.lock().unwrap().clear();
    assert_eq!(search(json!(["gone"]))["unable"], "folder");
    assert!(log.lock().unwrap().is_empty(), "nothing wider is searched");
}

#[test]
fn a_first_answer_of_known_mail_does_not_say_that_there_is_no_more() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let note = |hits, added, more| {
        online::Found {
            asked: 1,
            hits,
            added,
            more,
            ..Default::default()
        }
        .note()
    };
    for hits in [0, 60] {
        let open = note(hits, 0, true);
        assert!(!open.contains("no more mail"), "{open}");
        assert!(open.contains("There may be more"), "{open}");
        let whole = note(hits, 0, false);
        assert!(whole.contains("no more mail"), "{whole}");
        assert!(!whole.contains("There may be more"), "{whole}");
    }
    assert!(note(60, 0, true).contains("already on this computer"));
    assert!(!note(0, 0, true).contains("already on this computer"));
    assert!(note(60, 3, true).contains("Messages added from the server: 3"));
}

#[test]
fn imap_says_which_answers_are_not_of_every_folder() {
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState::default()));
    let mut config = proton(&cert, imap(cert.server.clone(), state.clone()), 1);
    config["folders"] = json!([{"id":"Archive","role":"archive"},{"id":"INBOX","role":"inbox"}]);
    let search = |refused: &[&str]| {
        state.lock().unwrap().refuse_open = refused.iter().map(|f| f.to_string()).collect();
        let request = json!({"op":"search-online","config":config,
            "ask":{"words":["invoice-07@example.test"]}});
        let (events, result) = run_with(request, &[json!([])]);
        result.map(|_| events.last().unwrap().clone())
    };
    assert_eq!(search(&[]).unwrap()["partial"], false);
    let some = search(&["Archive"]).unwrap();
    assert_eq!(
        (&some["ok"], &some["partial"]),
        (&json!(true), &json!(true))
    );
    // Where nothing was searched there is no answer at all.
    assert!(search(&["Archive", "INBOX"]).is_err());
}

#[test]
fn imap_says_when_a_match_could_not_be_read() {
    let cert = cert();
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let search = |state: ImapState, folder: &str, wanted: &[String]| {
        let state = Arc::new(Mutex::new(state));
        let mut config = proton(&cert, imap(cert.server.clone(), state), 1);
        config["folders"] = json!([{"id":folder,"role":""}]);
        let request = json!({"op":"search-online","config":config,
            "ask":{"words":["invoice-07@example.test"]}});
        let (events, result) = run_with(request, &[json!(wanted)]);
        result.unwrap();
        let read: Vec<String> = events
            .iter()
            .filter_map(|e| e["message"]["remote"].as_str().map(str::to_owned))
            .collect();
        (read, events.last().unwrap().clone())
    };
    let inbox = |uid| imap::remote_key("INBOX", 42, uid);
    let archive = "[Gmail]/Alle Nachrichten";
    let copy = |uid| {
        let date = INVOICE_DATE.to_owned();
        ("INBOX".to_owned(), uid, INVOICE.to_vec(), date)
    };
    // The server leaves the message out, sends only its flags, or sends
    // nothing in it.
    let left_out = ImapState {
        inbox_gone: true,
        ..Default::default()
    };
    let empty = ImapState {
        empty_bodies: vec![7],
        ..Default::default()
    };
    for (state, folder, wanted) in [
        (left_out, "INBOX", inbox(7)),
        (
            ImapState::default(),
            archive,
            imap::remote_key(archive, 99, 12),
        ),
        (empty, "INBOX", inbox(7)),
    ] {
        let (read, end) = search(state, folder, &[wanted]);
        assert!(read.is_empty(), "{read:?}");
        assert_eq!(
            (&end["ok"], &end["more"], &end["partial"], &end["unread"]),
            (&json!(true), &json!(false), &json!(false), &json!(1))
        );
        let mut found = online::Found {
            asked: 1,
            ..Default::default()
        };
        let mut answer = end.clone();
        answer["hits"] = json!(1);
        answer["added"] = json!(0);
        found.count(&answer, false);
        let note = found.note();
        assert!(note.contains("could not be read"), "{note}");
        assert!(!note.contains("no more mail"), "{note}");
        assert!(!note.contains("already on this computer"), "{note}");
    }
    // The others are still read.
    let some = ImapState {
        extra: vec![copy(8)],
        empty_bodies: vec![8],
        ..Default::default()
    };
    let (read, end) = search(some, "INBOX", &[inbox(7), inbox(8)]);
    assert_eq!(read, [inbox(7)]);
    assert_eq!(end["unread"], 1);
    // One that is here already is not asked for, so it is not missed.
    let known = ImapState {
        empty_bodies: vec![7],
        ..Default::default()
    };
    let (_, end) = search(known, "INBOX", &[]);
    assert_eq!(end["unread"], 0);
}

#[test]
fn a_refused_folder_and_an_unread_match_are_both_told() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let cert = cert();
    let state = Arc::new(Mutex::new(ImapState {
        refuse_open: vec!["Archive".into()],
        empty_bodies: vec![7],
        ..Default::default()
    }));
    let mut config = proton(&cert, imap(cert.server.clone(), state), 1);
    config["folders"] = json!([{"id":"Archive","role":"archive"},{"id":"INBOX","role":"inbox"}]);
    let request = json!({"op":"search-online","config":config,
        "ask":{"words":["invoice-07@example.test"]}});
    let (events, result) = run_with(request, &[json!([imap::remote_key("INBOX", 42, 7)])]);
    result.unwrap();
    let mut answer = events.last().unwrap().clone();
    assert_eq!(answer["partial"], true);
    assert_eq!(answer["unread"], 1);
    answer["hits"] = json!(1);
    // Whether or not other matches were added.
    for added in [0, 2] {
        answer["added"] = json!(added);
        let mut found = online::Found {
            asked: 1,
            ..Default::default()
        };
        found.count(&answer, false);
        let note = found.note();
        for told in [
            "Some folders could not be searched.",
            "Some matching messages could not be read from the server.",
        ] {
            assert!(note.contains(told), "{note}");
        }
        assert!(!note.contains("no more mail"), "{note}");
        assert!(!note.contains("already on this computer"), "{note}");
    }
}

#[test]
fn only_a_whole_answer_says_that_there_is_no_more_mail() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let whole = json!({"hits":2,"added":0,"more":false,"partial":false,"unable":null});
    let note = |other: Option<&Value>, failed| {
        let mut found = online::Found {
            asked: 2,
            failed,
            ..Default::default()
        };
        found.count(&whole, false);
        if let Some(other) = other {
            found.count(other, false);
        }
        found.note()
    };
    assert!(note(Some(&whole), 0).contains("no more mail"));
    let partial = json!({"hits":0,"added":0,"more":false,"partial":true,"unable":null});
    let unable = json!({"hits":0,"added":0,"more":false,"partial":false,"unable":"attachment"});
    for (note, why) in [
        (
            note(Some(&partial), 0),
            "Some folders could not be searched",
        ),
        (note(Some(&unable), 0), "attachments alone"),
        (note(None, 1), "Some mailboxes could not be searched"),
    ] {
        assert!(!note.contains("no more mail"), "{note}");
        assert!(note.contains("already on this computer"), "{note}");
        assert!(note.contains(why), "{note}");
    }
}
