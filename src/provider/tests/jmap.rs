//! Sieve scripts and automatic replies over JMAP, where a mail server has no
//! ManageSieve.
use super::*;

const SCRIPT: &str = "require \"fileinto\";\r\nif header :contains \"subject\" \"offer\" {\r\n  fileinto \"Offers\";\r\n}\r\n";

/// What the server holds, and the methods it was asked, in order.
struct Held {
    script: String,
    uploaded: String,
    state: u32,
    vacation: Value,
    calls: Vec<(String, Value)>,
    /// Someone else changes the scripts right after the list was read.
    raced: bool,
}
fn server(api: &'static str) -> (String, Arc<Mutex<Vec<Request>>>, Arc<Mutex<Held>>) {
    let held = Arc::new(Mutex::new(Held {
        script: SCRIPT.into(),
        uploaded: String::new(),
        state: 1,
        vacation: json!({"id":"singleton","isEnabled":true,"textBody":"Away until Monday"}),
        calls: vec![],
        raced: false,
    }));
    let inside = held.clone();
    let (url, log) = http(move |r| {
        let mut held = inside.lock().unwrap();
        let sieve = "urn:ietf:params:jmap:sieve";
        let vacation = "urn:ietf:params:jmap:vacationresponse";
        if r.path == "/.well-known/jmap" {
            return (
                200,
                json!({"capabilities":{"urn:ietf:params:jmap:core":{},(sieve):{},(vacation):{}},
                    "primaryAccounts":{(sieve):"u1",(vacation):"u1"},
                    "accounts":{"u1":{"accountCapabilities":{
                        (sieve):{"sieveExtensions":["fileinto","imap4flags"]},(vacation):{}}}},
                    "apiUrl":api,"uploadUrl":"/up/{accountId}/",
                    "downloadUrl":"/down/{accountId}/{blobId}/{name}?type={type}"})
                .to_string(),
            );
        }
        if r.path.starts_with("/down/u1/") {
            return (200, held.script.clone());
        }
        if r.path == "/up/u1/" {
            held.uploaded = r.body.clone();
            return (200, json!({"blobId":"fresh"}).to_string());
        }
        if r.path != "/api" {
            return (404, "{}".into());
        }
        let body: Value = serde_json::from_str(&r.body).unwrap();
        let call = &body["methodCalls"][0];
        let (method, args) = (call[0].as_str().unwrap().to_owned(), call[1].clone());
        held.calls.push((method.clone(), args.clone()));
        let answer = match method.as_str() {
            "SieveScript/get" => {
                let state = held.state;
                held.state += u32::from(held.raced);
                json!({"state":state.to_string(),
                    "list":[{"id":"s1","name":"main","blobId":"b1","isActive":true}]})
            }
            "SieveScript/validate" if held.uploaded.contains("nonsense") => {
                json!({"error":{"type":"invalidSieve","description":"line 1: unknown command"}})
            }
            "SieveScript/validate" => json!({"error":null}),
            "SieveScript/set" if args["ifInState"] != held.state.to_string().as_str() => {
                return (
                    200,
                    json!({"methodResponses":[["error",{"type":"stateMismatch"},"0"]]}).to_string(),
                );
            }
            "SieveScript/set" => {
                held.script = held.uploaded.clone();
                held.state += 1;
                json!({"updated":{"s1":null},"newState":held.state.to_string()})
            }
            "VacationResponse/get" => json!({"list":[held.vacation]}),
            _ => {
                let change = args["update"]["singleton"].clone();
                for (key, value) in change.as_object().unwrap() {
                    held.vacation[key] = value.clone();
                }
                json!({"updated":{"singleton":null}})
            }
        };
        (
            200,
            json!({"methodResponses":[[method,answer,"0"]]}).to_string(),
        )
    });
    (url, log, held)
}
/// An account whose server has nothing where ManageSieve would be.
fn account(url: &str) -> Value {
    let free = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = free.local_addr().unwrap().port();
    json!({"provider":"imap","email":"me@example.test","username":"me","password":"fixture",
        "imapHost":"127.0.0.1","imapPort":port,"imapTls":"STARTTLS",
        "smtpHost":"127.0.0.1","smtpPort":port,"smtpTls":"STARTTLS",
        "testEnv":{"sievePort":port,"jmap":url}})
}
fn rules(config: &Value, change: Value) -> Result<Value> {
    let (events, result) = run_with(
        json!({"op":"server-rules","config":config,"change":change}),
        &[],
    );
    result?;
    Ok(events.last().unwrap().clone())
}

#[test]
fn scripts_are_listed_checked_and_changed_over_jmap() {
    let (url, log, held) = server("/api");
    let config = account(&url);
    let listed = rules(&config, json!({"kind":"list"})).unwrap();
    let main = listed["rules"][0].clone();
    assert_eq!(main["id"], "main");
    assert_eq!(main["script"], SCRIPT);
    assert_eq!(main["enabled"], true);
    assert_eq!(listed["capabilities"]["jmap"], true);
    assert!(log.lock().unwrap().iter().all(|r| r
        .headers
        .to_ascii_lowercase()
        .contains("authorization: basic")));

    let change = |script: &str| json!({"kind":"update","before":main,"patch":{"script":script}});
    let kept = "require \"fileinto\";\r\nkeep;\r\n";
    rules(&config, change(kept)).unwrap();
    {
        let held = held.lock().unwrap();
        assert_eq!(held.script, kept);
        let names: Vec<&str> = held.calls.iter().map(|c| c.0.as_str()).collect();
        let at = |name: &str| names.iter().position(|n| *n == name).unwrap();
        assert!(
            at("SieveScript/validate") < at("SieveScript/set"),
            "{names:?}"
        );
        let set = &held.calls[at("SieveScript/set")].1;
        assert_eq!(set["update"]["s1"]["blobId"], "fresh");
        assert_eq!(set["ifInState"], "1", "only the script that was read");
    }
    // What the server can't read never replaces the script it runs.
    let before = rules(&config, json!({"kind":"list"})).unwrap()["rules"][0].clone();
    let sets = |held: &Held| {
        held.calls
            .iter()
            .filter(|c| c.0 == "SieveScript/set")
            .count()
    };
    let _ = rules(
        &config,
        json!({"kind":"update","before":before,"patch":{"script":"nonsense;"}}),
    );
    let held = held.lock().unwrap();
    assert_eq!(held.script, kept);
    assert_eq!(sets(&held), 1);
}

#[test]
fn a_sign_in_is_never_sent_to_another_host() {
    let (other, seen) = http(|_| (200, "{}".into()));
    let elsewhere: &'static str =
        Box::leak(other.replace("127.0.0.1", "localhost").into_boxed_str());
    let (url, _, _) = server(elsewhere);
    assert!(rules(&account(&url), json!({"kind":"list"})).is_err());
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn automatic_replies_are_read_and_saved_over_jmap() {
    let (url, _, held) = server("/api");
    let config = account(&url);
    let ask = |op: &str, setting: Value| {
        let (events, result) = run_with(json!({"op":op,"config":config,"setting":setting}), &[]);
        result.unwrap();
        events.last().unwrap()["autoReplies"].clone()
    };
    let now = ask("auto-replies", Value::Null);
    assert_eq!(now["status"], "alwaysEnabled");
    assert_eq!(now["internalReplyMessage"], "Away until Monday");
    assert_eq!(now["canSchedule"], true);
    let pair = |at: &str| json!({"dateTime":at,"timeZone":"UTC"});
    let saved = ask(
        "set-auto-replies",
        json!({"status":"scheduled","internalReplyMessage":"Back **soon**",
            "scheduledStartDateTime":pair("2100-01-01T08:00:00"),
            "scheduledEndDateTime":pair("2100-01-08T17:00:00")}),
    );
    assert_eq!(saved["status"], "scheduled");
    assert_eq!(saved["internalReplyMessage"], "Back **soon**");
    {
        let held = held.lock().unwrap();
        assert_eq!(held.vacation["fromDate"], "2100-01-01T08:00:00Z");
        assert_eq!(held.vacation["toDate"], "2100-01-08T17:00:00Z");
        assert_eq!(held.vacation["textBody"], "Back soon");
    }
    let off = ask("set-auto-replies", json!({"status":"disabled"}));
    assert_eq!(off["status"], "disabled");
    assert_eq!(held.lock().unwrap().vacation["isEnabled"], false);
}

#[test]
fn a_sign_in_is_never_sent_to_another_port_of_the_host() {
    let (other, seen) = http(|_| (200, "{}".into()));
    let elsewhere: &'static str = Box::leak(format!("{other}/api").into_boxed_str());
    let (url, _, _) = server(elsewhere);
    assert!(rules(&account(&url), json!({"kind":"list"})).is_err());
    assert!(seen.lock().unwrap().is_empty());
}

#[test]
fn a_change_is_made_only_to_the_script_that_was_compared() {
    let (url, _, held) = server("/api");
    let config = account(&url);
    let main = rules(&config, json!({"kind":"list"})).unwrap()["rules"][0].clone();
    {
        let mut held = held.lock().unwrap();
        held.calls.clear();
        held.raced = true;
    }
    for change in [
        json!({"kind":"update","before":main,"patch":{"script":"keep;"}}),
        json!({"kind":"delete","before":main}),
    ] {
        let _ = rules(&config, change);
        let mut held = held.lock().unwrap();
        assert_eq!(held.script, SCRIPT, "the other change is not written over");
        let sets: Vec<usize> = (0..held.calls.len())
            .filter(|i| held.calls[*i].0 == "SieveScript/set")
            .collect();
        for at in sets {
            // The state is the one of the read that was compared, not of a
            // second read that already has the other change.
            let gets = held.calls[..at]
                .iter()
                .filter(|c| c.0 == "SieveScript/get")
                .count();
            assert_eq!(gets, 1);
        }
        held.calls.clear();
    }
}

#[test]
fn replies_with_one_time_keep_the_other_open() {
    let (url, _, held) = server("/api");
    let config = account(&url);
    let ask = |op: &str, setting: Value| {
        let (events, result) = run_with(json!({"op":op,"config":config,"setting":setting}), &[]);
        result.unwrap();
        events.last().unwrap()["autoReplies"].clone()
    };
    held.lock().unwrap().vacation["toDate"] = json!("2100-01-08T17:00:00Z");
    let now = ask("auto-replies", Value::Null);
    assert_eq!(now["status"], "scheduled");
    assert!(now["scheduledStartDateTime"].is_null(), "{now}");
    assert_eq!(
        now["scheduledEndDateTime"]["dateTime"],
        "2100-01-08T17:00:00"
    );
    ask(
        "set-auto-replies",
        json!({"status":"scheduled","internalReplyMessage":"Away",
            "scheduledStartDateTime":{"dateTime":"2100-02-01T08:00:00","timeZone":"UTC"},
            "scheduledEndDateTime":null}),
    );
    let held = held.lock().unwrap();
    assert_eq!(held.vacation["fromDate"], "2100-02-01T08:00:00Z");
    assert!(held.vacation["toDate"].is_null(), "no end is made up");
}
