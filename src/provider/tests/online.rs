//! Search on the server for mail that is not on this computer.
use super::*;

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
    let proton = online::proton(&ask);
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
