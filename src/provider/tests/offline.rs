//! What the queue of offline changes asks of Microsoft: finding what a lost
//! create made, and refusing to write over a version nobody has seen.
use super::shared_mailboxes::{missing, mounted, server};
use super::*;

const OPERATION: &str = "0b9f3c52-6c0e-4f0a-9d6e-1d5b7a3c2e10";
const TASKS: &str = "/me/todo/lists/L/tasks";

fn ask(url: &str, more: Value) -> Value {
    let mut request = json!({"op":"organizer","config":mounted(url)});
    for (field, value) in more.as_object().unwrap() {
        request[field.as_str()] = value.clone();
    }
    let (events, result) = run_with(request, &[]);
    result.unwrap();
    events.last().unwrap().clone()
}
fn probe(url: &str, title: &str) -> Value {
    ask(
        url,
        json!({"kind":"tasks","id":"","listId":"L","operation":OPERATION,"probe":true,"body":{"title":title}}),
    )
}
fn marked(id: &str, title: &str, operation: &str) -> Value {
    json!({"id":id,"title":title,"extensions":[{"id":"microsoft.graph.openTypeExtension.dev.hamzalabs.bareed.operation",
        "extensionName":"dev.hamzalabs.bareed.operation","operationId":operation}]})
}

#[test]
fn task_create_stamps_open_extension_and_probe_ignores_unrelated_same_title_task() {
    let tasks = Arc::new(Mutex::new(vec![
        json!({"id":"plain","title":"Pay rent"}),
        marked(
            "another",
            "Pay rent",
            "6d4d5a0e-8f5c-4b6e-8a53-3f1f6a0c9b77",
        ),
    ]));
    let there = tasks.clone();
    let (url, log) = server(move |method, path, _, body, _| match (method, path) {
        ("POST", TASKS) => {
            let mut made = body.clone();
            made["id"] = json!("made");
            (201, made)
        }
        ("GET", TASKS) => (200, json!({"value":*there.lock().unwrap()})),
        _ => missing(),
    });
    let saved = ask(
        &url,
        json!({"kind":"tasks","id":"","listId":"L","operation":OPERATION,"body":{"title":"Pay rent"}}),
    );
    assert_eq!(saved["id"], "made");
    assert!(saved["extensions"].is_null(), "it is not the user's to see");
    let sent: Value = serde_json::from_str(&log.lock().unwrap()[0].body).unwrap();
    let mark = &sent["extensions"][0];
    assert_eq!(mark["extensionName"], "dev.hamzalabs.bareed.operation");
    assert_eq!(mark["operationId"], OPERATION);
    // The same title is no reason to take another's task for it.
    let found = probe(&url, "Pay rent");
    assert!(
        found["item"].is_null() && found["ambiguous"] != true,
        "{found}"
    );
    // Its own mark is, whatever it is called by now.
    tasks
        .lock()
        .unwrap()
        .push(marked("made", "Draft", OPERATION));
    let found = probe(&url, "Final");
    assert_eq!(found["item"]["id"], "made");
    assert_eq!(found["item"]["listId"], "L");
    assert!(found["item"]["extensions"].is_null());
    // Two with the mark can't be told apart, so none is named.
    tasks
        .lock()
        .unwrap()
        .push(marked("copy", "Draft", OPERATION));
    let found = probe(&url, "Final");
    assert_eq!(found["ambiguous"], true);
    assert!(found["item"].is_null());
}

#[test]
fn missing_revision_detects_null_to_value_remote_edit_and_blocks_blind_delete() {
    let now = Arc::new(Mutex::new(Value::Null));
    let there = now.clone();
    let (url, log) = server(move |method, path, _, _, _| match (method, path) {
        ("GET", "/me/contacts/c") => (200, there.lock().unwrap().clone()),
        ("PATCH", "/me/contacts/c") => (
            200,
            json!({"id":"c","changeKey":"k9","displayName":"Ann","personalNotes":"Mine"}),
        ),
        ("DELETE", "/me/contacts/c") => (204, Value::Null),
        _ => missing(),
    });
    // Neither side names a version.
    let base = json!({"id":"c","displayName":"Ann","emailAddresses":[]});
    let write = |base: &Value, remove: bool| {
        let body = json!({"personalNotes":"Mine"});
        ask(
            &url,
            json!({"kind":"people","id":"c","conditional":true,"etag":null,"base":base,"remove":remove,"body":body}),
        )
    };
    let writes = || {
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.method != "GET")
            .count()
    };
    for (field, theirs) in [
        ("personalNotes", json!("Theirs")),
        ("birthday", json!("1990-05-17T00:00:00Z")),
        ("mobilePhone", json!("555-0100")),
    ] {
        let mut changed = base.clone();
        changed[field] = theirs;
        *now.lock().unwrap() = changed;
        assert_eq!(write(&base, true)["conflict"], 412, "{field}");
        if field == "personalNotes" {
            assert_eq!(write(&base, false)["conflict"], 412);
        }
    }
    // Nor is anything written when what it started from is not known.
    *now.lock().unwrap() = base.clone();
    for remove in [false, true] {
        assert_eq!(write(&Value::Null, remove)["conflict"], 412);
    }
    assert_eq!(writes(), 0, "nothing was written over");
    // Empty in another way is no change.
    *now.lock().unwrap() =
        json!({"id":"c","displayName":"Ann","personalNotes":"","birthday":null,"homeAddress":{}});
    assert_eq!(write(&base, false)["personalNotes"], "Mine");
    assert_eq!(write(&base, true)["ok"], true);
    assert_eq!(writes(), 2);
}

#[test]
fn an_edit_never_sends_or_keeps_the_mark_of_a_create() {
    let (url, log) = server(|method, path, _, _, _| {
        let mut task = marked("t", "Before", OPERATION);
        task["@odata.etag"] = json!("W/\"1\"");
        match (method, path) {
            ("GET" | "PATCH", "/me/todo/lists/L/tasks/t") => (200, task),
            _ => missing(),
        }
    });
    let mark = marked("t", "After", OPERATION)["extensions"].clone();
    for conditional in [false, true] {
        let saved = ask(
            &url,
            json!({"kind":"tasks","id":"t","listId":"L","operation":OPERATION,"conditional":conditional,
                "etag":"W/\"1\"","body":{"id":"t","title":"After","extensions":mark}}),
        );
        assert_eq!(saved["id"], "t", "{saved}");
        assert!(saved["extensions"].is_null(), "{saved}");
    }
    let log = log.lock().unwrap();
    let edits: Vec<Value> = log
        .iter()
        .filter(|r| r.method == "PATCH")
        .map(|r| serde_json::from_str(&r.body).unwrap())
        .collect();
    assert_eq!(edits, [json!({"title":"After"}), json!({"title":"After"})]);
}

#[test]
fn carddav_failures_keep_their_cause_under_the_same_words() {
    let failure = |status: u16| {
        let (url, _) = http(move |_| (status, String::new()));
        let (_, result) = run_with(
            json!({"op":"organizer","kind":"people","id":"","operation":OPERATION,"body":{"displayName":"Ann"},
                "config":{"provider":"imap","username":"u","password":"p","carddavUrl":format!("{url}/book/")}}),
            &[],
        );
        let told = provider_error(result.unwrap_err().as_ref());
        assert_eq!(
            told["error"],
            "CardDAV sync failed. Check the address book URL and refresh before editing."
        );
        told
    };
    // The connection drops: the change can wait for it.
    let down = failure(0);
    assert_eq!(down["unreachable"], true, "{down}");
    // The server answers and refuses: waiting for a connection is no help.
    let refused = failure(403);
    assert_eq!(refused["unreachable"], false, "{refused}");
    assert_eq!(refused["status"], 403);
}

/// A mark another program left is not Bareed's to hide, send again or lose.
#[test]
fn contact_and_task_normalization_strips_only_bareed_marker_and_preserves_foreign_extensions() {
    const EARLIER: &str = "6d4d5a0e-8f5c-4b6e-8a53-3f1f6a0c9b77";
    let people = |guid: &str, operation: &str| json!({"id":format!("String {{{guid}}} Name BareedOperation"),"value":operation});
    let tasks = |operation: &str| {
        json!({"@odata.type":"#microsoft.graph.openTypeExtension",
            "extensionName":"dev.hamzalabs.bareed.operation","operationId":operation})
    };
    const GUID: &str = "4f2e8c1a-7b3d-4e92-9a15-6c8d3f2e1b04";
    // (kind, collection, title, field, the mark as sent, as answered, another's)
    let kinds = [
        (
            "people",
            "/me/contacts",
            "displayName",
            "singleValueExtendedProperties",
            people(GUID, OPERATION),
            people(&GUID.to_uppercase(), OPERATION),
            json!({"id":"String {00020329-0000-0000-c000-000000000046} Name Other","value":"theirs"}),
        ),
        (
            "tasks",
            TASKS,
            "title",
            "extensions",
            tasks(OPERATION),
            marked("", "", OPERATION)["extensions"][0].clone(),
            json!({"@odata.type":"#microsoft.graph.openTypeExtension","id":"microsoft.graph.openTypeExtension.com.example.other",
                "extensionName":"com.example.other","note":"theirs"}),
        ),
    ];
    for (kind, collection, title, field, sent, answered, foreign) in kinds {
        for others in [vec![foreign], vec![]] {
            let told = format!("{kind}, {} of another", others.len());
            let with = |mark: &Value| {
                let mut all = others.clone();
                all.push(mark.clone());
                json!(all)
            };
            let mut item = json!({"id":"x","@odata.etag":"W/\"1\""});
            item[title] = json!("Before");
            item[field] = with(&answered);
            let single = format!("{collection}/x");
            let there = item;
            let (url, log) = server(move |method, path, _, body, _| match method {
                "POST" if path == collection => {
                    let mut made = body.clone();
                    made["id"] = json!("x");
                    (201, made)
                }
                "GET" if path == collection => (200, json!({"value":[there]})),
                "GET" | "PATCH" if path == single => (200, there.clone()),
                _ => missing(),
            });
            let request = |more: Value| {
                let mut request = json!({"kind":kind,"id":"x","listId":"L","operation":OPERATION});
                for (name, value) in more.as_object().unwrap() {
                    request[name.as_str()] = value.clone();
                }
                ask(&url, request)
            };
            // Copied from an item another change made, and with another's mark.
            let mut body = json!({});
            body[title] = json!("New");
            body[field] = with(&match kind {
                "people" => people(GUID, EARLIER),
                _ => tasks(EARLIER),
            });
            let answers = [
                ("create", request(json!({"id":"","body":body}))),
                (
                    "probe",
                    request(json!({"id":"","probe":true,"body":{}}))["item"].clone(),
                ),
                ("current", request(json!({"current":true}))["item"].clone()),
                (
                    "edit",
                    request(json!({"conditional":true,"etag":"W/\"1\"","body":body})),
                ),
            ];
            let kept = if others.is_empty() {
                Value::Null
            } else {
                json!(others)
            };
            for (way, answer) in answers {
                assert_eq!(answer["id"], "x", "{told}, {way}: {answer}");
                assert_eq!(answer[field], kept, "{told}, {way}");
                assert_eq!(
                    answer.get(field).is_some(),
                    !others.is_empty(),
                    "{told}, {way}: nothing left, nothing named"
                );
            }
            let log = log.lock().unwrap();
            let written = |method: &str| -> Value {
                let request = log.iter().find(|r| r.method == method).unwrap();
                serde_json::from_str::<Value>(&request.body).unwrap()[field].clone()
            };
            assert_eq!(written("POST"), with(&sent), "{told}");
            assert_eq!(written("PATCH"), kept, "{told}");
        }
    }
}

#[test]
fn a_task_mark_is_known_by_its_whole_name_alone() {
    const MARK: &str = "dev.hamzalabs.bareed.operation";
    const TYPES: [&str; 2] = [
        "Microsoft.OutlookServices.OpenTypeExtension",
        "microsoft.graph.openTypeExtension",
    ];
    let task = |extension: &Value| json!({"id":"x","title":"Pay rent","extensions":[extension]});
    let ways = |extension: &Value| {
        let there = task(extension);
        let (url, _) = server(move |method, path, _, _, _| match (method, path) {
            ("GET", TASKS) => (200, json!({"value":[there]})),
            ("GET", "/me/todo/lists/L/tasks/x") => (200, there.clone()),
            _ => missing(),
        });
        let current = ask(
            &url,
            json!({"kind":"tasks","id":"x","listId":"L","current":true}),
        );
        (
            probe(&url, "Pay rent")["item"].clone(),
            current["item"].clone(),
        )
    };
    // Named by its ID alone, in each of the forms Microsoft gives it.
    let own = [
        MARK.to_owned(),
        format!("{}.{MARK}", TYPES[0]),
        format!("{}.{MARK}", TYPES[1]),
    ];
    for id in own {
        let (found, current) = ways(&json!({"id":id,"operationId":OPERATION}));
        assert_eq!(found["id"], "x", "{id}");
        assert!(found.get("extensions").is_none(), "{id}: {found}");
        assert_eq!(current["id"], "x", "{id}");
        assert!(current.get("extensions").is_none(), "{id}: {current}");
    }
    // Another program's may end alike, and even hold the same value.
    let name = format!("com.evil.{MARK}");
    let foreign = [
        name.clone(),
        format!("{}.{name}", TYPES[0]),
        format!("{}.{name}", TYPES[1]),
    ];
    for id in foreign {
        let extension = json!({"id":id,"extensionName":name,"operationId":OPERATION});
        let (found, current) = ways(&extension);
        assert!(found.is_null(), "{id}: {found}");
        assert_eq!(current["extensions"], json!([extension]), "{id}");
    }
}

#[test]
fn a_saved_card_whose_version_is_not_named_is_read_for_it() {
    const CARD: &str =
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:a\r\nFN:Nadia\r\nEMAIL:nadia@example.test\r\nEND:VCARD\r\n";
    // Edits the card, and gives what is reported and the requests it took.
    let edit = |named: Option<&'static str>, read: u16, stored: &'static str| {
        let (url, log) = http_with_headers(move |r| match r.method.as_str() {
            "PUT" => {
                let tag = named.map(|tag| ("ETag".to_owned(), tag.to_owned()));
                (204, tag.into_iter().collect(), String::new())
            }
            "GET" => {
                let tag = ("ETag".to_owned(), "\"v2\"".to_owned());
                (read, vec![tag], stored.to_owned())
            }
            _ => (405, vec![], String::new()),
        });
        let (events, result) = run_with(
            json!({"op":"organizer","kind":"people","id":format!("dav:{url}/book/a.vcf"),
                "davCard":CARD,"davEtag":"\"v1\"","verify":false,
                "body":{"displayName":"Nada","emailAddresses":[{"address":"nadia@example.test"}]},
                "config":{"provider":"imap","username":"u","password":"p","carddavUrl":format!("{url}/book/")}}),
            &[],
        );
        result.unwrap();
        let log = log.lock().unwrap();
        let put = log[0].headers.to_lowercase();
        assert!(put.contains("if-match: \"v1\""), "{put}");
        let asked: Vec<String> = log.iter().map(|r| r.method.clone()).collect();
        (events.last().unwrap().clone(), asked)
    };
    // What the server stored, which is not quite what it was sent.
    const STORED: &str =
        "BEGIN:VCARD\r\nVERSION:3.0\r\nUID:a\r\nFN:Nada H\r\nEMAIL:nadia@example.test\r\nEND:VCARD\r\n";
    for named in [None, Some("W/\"v2\"")] {
        let (saved, asked) = edit(named, 200, STORED);
        assert_eq!(asked, ["PUT", "GET"], "{named:?}");
        assert_eq!(saved["davEtag"], "\"v2\"", "{named:?}");
        assert_eq!(saved["davCard"], STORED, "{named:?}");
        assert_eq!(saved["displayName"], "Nada H", "{named:?}");
    }
    // The next change can name this one already.
    let (saved, asked) = edit(Some("\"v2\""), 200, STORED);
    assert_eq!(asked, ["PUT"]);
    assert_eq!(saved["davEtag"], "\"v2\"");
    assert_eq!(saved["displayName"], "Nada");
    // The change is saved, whatever comes of the read.
    for (read, stored) in [(404, ""), (500, ""), (200, "not a card")] {
        let (saved, asked) = edit(None, read, stored);
        assert_eq!(asked, ["PUT", "GET"], "{read}");
        assert_eq!(saved["displayName"], "Nada", "{read}");
        assert!(saved["davEtag"].is_null(), "{read}: {saved}");
    }
}
