use super::*;

fn request(config: Value, change: Value) -> Result<Value> {
    let (events, result) = run_with(
        json!({"op":"server-rules","config":config,"change":change}),
        &[],
    );
    result?;
    Ok(events.last().unwrap().clone())
}
fn graph_case(kind: &str) {
    let old = json!({"id":"r","displayName":"old","sequence":1,"isEnabled":true,"conditions":{"future":["x"]},"actions":{"delete":true},"isReadOnly":kind=="locked"});
    let r = old.clone();
    let (url, log) = http(move |req| {
        if req.method == "GET" && req.path.ends_with("/r") {
            return (200, r.to_string());
        }
        (200, json!({"value":[r]}).to_string())
    });
    let change = json!({"kind":if kind=="locked" {"update"} else {kind},"before":old,"patch":{"displayName":"new","isEnabled":true},"sequence":2});
    let result = request(outlook(&url, &url), change);
    if kind == "locked" {
        assert!(result.unwrap_err().to_string().contains("read-only"));
        return;
    }
    assert_eq!(result.unwrap()["rules"][0]["id"], "r");
    let log = log.lock().unwrap();
    let path = "/v1.0/me/mailFolders/inbox/messageRules";
    assert_eq!(log.last().unwrap().path, path);
    if kind == "list" {
        return;
    }
    let m = log.iter().find(|r| r.method != "GET").unwrap();
    assert_eq!(
        m.path,
        if kind == "create" {
            path.to_string()
        } else {
            format!("{path}/r")
        }
    );
    assert_eq!(
        m.method,
        match kind {
            "create" => "POST",
            "delete" => "DELETE",
            _ => "PATCH",
        }
    );
    if kind == "update" {
        assert_eq!(parts(m).3, json!({"displayName":"new"}))
    }
    if kind == "reorder" {
        assert_eq!(parts(m).3, json!({"sequence":2}))
    }
}
#[test]
fn graph_list() {
    graph_case("list")
}
#[test]
fn graph_create() {
    graph_case("create")
}
#[test]
fn graph_delete() {
    graph_case("delete")
}
#[test]
fn graph_reorder() {
    graph_case("reorder")
}
#[test]
fn graph_patch_preserves_unknown() {
    graph_case("update")
}
#[test]
fn graph_read_only() {
    graph_case("locked")
}
#[test]
fn consent_only_on_open() {
    let (url, log) = http(|r| {
        if r.path == "/token" {
            (400, r#"{"error":"invalid_grant"}"#.into())
        } else {
            (403, "{}".into())
        }
    });
    let c = outlook(&url, &url);
    assert!(!oauth::SCOPES.contains("MailboxSettings"));
    assert!(log.lock().unwrap().is_empty());
    let err = request(c, json!({"kind":"list"})).unwrap_err();
    assert!(err.to_string().contains("Reconnect"), "{err}");
    assert!(log
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.body.contains("MailboxSettings.ReadWrite")));
}
#[test]
fn proton_crud_toggle() {
    let old = json!({"ID":"x","Name":"test","Status":1,"Sieve":"stop;","Version":2,"Priority":1});
    let r = old.clone();
    let (url, log) = http(move |_| {
        (
            200,
            json!({"Code":1000,"Filters":[r],"Filter":r}).to_string(),
        )
    });
    for kind in ["list", "create", "update", "toggle", "delete"] {
        let res=request(json!({"provider":"proton-native","testEnv":{"proton":url},"oauth":{"uid":"mock","accessToken":"test"}}),
 json!({"kind":kind,"before":old,"patch":{"Name":"new","Sieve":"discard;"},"enabled":false})).unwrap();
        assert_eq!(res["rules"][0]["ID"], "x");
    }
    let log = log.lock().unwrap();
    for (method, path) in [
        ("POST", "filters"),
        ("PUT", "filters/x"),
        ("PUT", "filters/x/disable"),
        ("DELETE", "filters/x"),
    ] {
        assert!(
            log.iter()
                .any(|r| r.method == method && r.path.ends_with(path)),
            "{method} {path}"
        );
    }
    assert!(log
        .iter()
        .all(|r| r.headers.to_lowercase().contains("bareed")));
}
const SIMPLE: &str = r#"require ["fileinto","imap4flags"]; if allof (header :contains "Subject" "test", anyof (address :is "From" "a@x", size :over 1K)) { fileinto "x"; addflag "\\Seen"; stop; }"#;
fn sieve(script: &'static str, kind: &str) -> Result<Value> {
    let cert = cert();
    let calls = Arc::new(Mutex::new(Vec::new()));
    let seen = calls.clone();
    let port = serve(cert.server.clone(), false, move |mut c| {
        c.say("\"STARTTLS\"");
        c.say("OK");
        if !c.line().unwrap_or_default().starts_with("STARTTLS") {
            return;
        }
        c.say("OK");
        c.secure();
        c.say("\"SASL\" \"PLAIN\"");
        c.say("\"SIEVE\" \"fileinto imap4flags\"");
        c.say("OK");
        while let Some(line) = c.line() {
            seen.lock().unwrap().push(line.clone());
            match line.split_whitespace().next().unwrap() {
                "AUTHENTICATE" => c.say("OK"),
                "LISTSCRIPTS" => {
                    c.say("\"main\" ACTIVE");
                    c.say("OK")
                }
                "GETSCRIPT" => {
                    c.say(&format!("{{{}}}", script.len()));
                    c.say(script);
                    c.say("OK")
                }
                "CHECKSCRIPT" => {
                    c.line();
                    c.say("NO \"line 1: invalid test\"")
                }
                _ => break,
            }
        }
    });
    let mut config = proton(&cert, port, port);
    config["testEnv"] = json!({"sievePort":port});
    let result = request(
        config,
        json!({"kind":kind,"before":{"id":"main","script":script,"enabled":true},"patch":{"script":"bad;"}}),
    );
    assert!(!calls
        .lock()
        .unwrap()
        .iter()
        .any(|s| s.starts_with("PUTSCRIPT") || s.starts_with("SETACTIVE")));
    result
}
#[test]
fn sieve_roundtrip() {
    let v = sieve(SIMPLE, "list").unwrap();
    let r = &v["rules"][0];
    assert_eq!(r["enabled"], true);
    assert_eq!(r["script"], SIMPLE);
    assert_eq!(r["structured"], true);
}
#[test]
fn sieve_unknown_isolated() {
    let raw = "if true { x-future \"gone\"; }";
    let v = sieve(raw, "list").unwrap();
    assert_eq!(v["rules"][0]["structured"], true);
    assert_eq!(v["rules"][0]["script"], raw);
}
#[test]
fn sieve_check_preserves_active() {
    let e = sieve(SIMPLE, "update").unwrap_err();
    assert!(e.to_string().contains("invalid test"), "{e}");
}
#[test]
fn local_unchanged() {
    let local = json!({"enabled":true,"conditions":[{"field":"subject","op":"contains","value":"test"}],"actions":[{"type":"read"}]});
    assert_eq!(
        crate::rules::actions(
            &[local, json!({"isEnabled":true,"actions":{"delete":true}})],
            &json!({"subject":"TEST"})
        ),
        vec![json!({"type":"read"})]
    );
}

#[test]
fn graph_predicate_update_preserves_siblings_and_conflicts_reload() {
    for changed in [false, true] {
        let old = json!({"id":"r","displayName":"old","conditions":{"future":{"a":1},"subjectContains":["old"]},"actions":{"delete":true}});
        let mut fresh = old.clone();
        if changed {
            fresh["displayName"] = json!("remote")
        }
        let (url, log) = http(move |r| {
            if r.path.ends_with("/r") {
                (200, fresh.to_string())
            } else {
                (200, json!({"value":[fresh]}).to_string())
            }
        });
        let result=request(outlook(&url,&url),json!({"kind":"update","before":old,"patch":{"conditions":{"subjectContains":["new"]}}})).unwrap();
        assert_eq!(result["conflict"], changed);
        let log = log.lock().unwrap();
        let write = log.iter().find(|r| r.method == "PATCH");
        if changed {
            assert!(write.is_none());
            assert_eq!(result["rules"][0]["displayName"], "remote");
        } else {
            assert_eq!(
                parts(write.unwrap()).3,
                json!({"conditions":{"subjectContains":["new"],"future":{"a":1}}})
            );
        }
    }
}
#[test]
fn graph_error_and_readonly_do_not_write() {
    for reason in ["isReadOnly", "hasError"] {
        let rule = json!({"id":"a",reason:true});
        let r = rule.clone();
        let (url, log) = http(move |_| (200, r.to_string()));
        for kind in ["toggle", "update", "delete", "reorder"] {
            let err = request(outlook(&url, &url), json!({"kind":kind,"before":rule})).unwrap_err();
            assert!(err.to_string().contains("read-only"));
        }
        assert!(log.lock().unwrap().iter().all(|r| r.method == "GET"));
    }
}

#[test]
fn completion_proton_documented_capabilities() {
    let (url, _) = http(|_| {
        (
            200,
            json!({"Code":1000,"Filters":[],"User":{"Subscribed":0}}).to_string(),
        )
    });
    let data=request(json!({"provider":"proton-native","testEnv":{"proton":url},"oauth":{"uid":"mock","accessToken":"test"}}),json!({"kind":"list"})).unwrap();
    let caps = val(&data, "/capabilities/sieve");
    for yes in [
        "fileinto",
        "regex",
        "extlists",
        "vnd.proton.expire",
        "comparator-i;ascii-numeric",
    ] {
        assert!(caps.split_whitespace().any(|x| x == yes), "missing {yes}")
    }
    for no in [
        "body",
        "vacation",
        "enotify",
        "mailbox",
        "editheader",
        "copy",
        "virustest",
    ] {
        assert!(
            !caps.split_whitespace().any(|x| x == no),
            "unsupported {no}"
        )
    }
}

#[test]
fn completion_proton_wire_contract() {
    let old =
        json!({"ID":"a","Name":"Example","Status":1,"Version":2,"Priority":1,"Sieve":"keep;"});
    let r = old.clone();
    let (url, log) = http(move |_| {
        (200,json!({"Code":1000,"User":{"Subscribed":1},"Filters":[r,{"ID":"b","Priority":2,"Sieve":"keep;"}]}).to_string())
    });
    let c = json!({"provider":"proton-native","testEnv":{"proton":url},"oauth":{"uid":"mock","accessToken":"test"}});
    for kind in ["check", "update", "reorder"] {
        request(
            c.clone(),
            json!({"kind":kind,"before":old,"sequence":2,"patch":{"Sieve":"discard;"}}),
        )
        .unwrap();
    }
    let log = log.lock().unwrap();
    let sent = |path: &str| {
        log.iter()
            .find(|r| r.path == path && r.method == "PUT")
            .map(|r| parts(r).3)
            .unwrap_or_default()
    };
    assert_eq!(sent("/mail/v4/filters/check")["Sieve"], "discard;");
    assert_eq!(sent("/mail/v4/filters/a")["Sieve"], "discard;");
    assert_eq!(
        sent("/mail/v4/filters/order")["FilterIDs"],
        json!(["b", "a"])
    );
}
