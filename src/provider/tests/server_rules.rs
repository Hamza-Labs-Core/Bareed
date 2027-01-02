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
        if req.path == "/token" {
            return review_token();
        }
        if req.method == "GET" && req.path.ends_with("/r") {
            return (200, r.to_string());
        }
        (
            200,
            json!({"value":[r,{"id":"second","sequence":2}]}).to_string(),
        )
    });
    let mut change = json!({"kind":if kind=="locked" {"update"} else {kind},"before":old,"patch":{"displayName":"new","isEnabled":true},"sequence":2});
    if kind == "update" {
        change["patch"]["conditions"] = json!({"subjectContains":["new"]});
    }
    let result = request(outlook(&url, &url), change);
    if kind == "locked" {
        let val = result.expect("read-only rule must return typed notApplied JSON");
        assert_eq!(val["notApplied"], true, "expected notApplied=true: {val}");
        assert!(val.get("error").is_none(), "typed reply must not carry error key: {val}");
        assert!(val["detail"].as_str().unwrap_or("").contains("read-only"), "{val}");
        return;
    }
    assert_eq!(result.unwrap()["rules"][0]["id"], "r");
    let log = log.lock().unwrap();
    let path = "/v1.0/me/mailFolders/inbox/messageRules";
    assert_eq!(log.last().unwrap().path, path);
    if kind == "list" {
        return;
    }
    let m = log
        .iter()
        .find(|r| r.method != "GET" && r.path != "/token")
        .unwrap();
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
        assert_eq!(
            parts(m).3,
            json!({"displayName":"new","conditions":{"future":["x"],"subjectContains":["new"]}})
        )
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
        c.say("\"VERSION\" \"1.0\"");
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
fn imap_vacation_uses_an_isolated_script_and_clears_it() {
    let cert = cert();
    let stored = Arc::new(Mutex::new(None::<String>));
    let server = stored.clone();
    let port = serve(cert.server.clone(), false, move |mut c| {
        c.say("\"STARTTLS\"");
        c.say("OK");
        if c.line().unwrap_or_default().trim() != "STARTTLS" {
            return;
        }
        c.say("OK");
        c.secure();
        c.say("\"SASL\" \"PLAIN\"");
        c.say("\"SIEVE\" \"vacation\"");
        c.say("OK");
        while let Some(line) = c.line() {
            let mut script = server.lock().unwrap();
            match line.split_whitespace().next().unwrap_or_default() {
                "AUTHENTICATE" | "SETACTIVE" => {}
                "LISTSCRIPTS" => {
                    if script.is_some() {
                        c.say("\"Bareed-vacation\" ACTIVE");
                    }
                }
                "PUTSCRIPT" => {
                    let n = line
                        .trim()
                        .rsplit_once('{')
                        .unwrap()
                        .1
                        .trim_end_matches("+}")
                        .parse()
                        .unwrap();
                    *script = Some(String::from_utf8(c.read_exact(n)).unwrap());
                    c.line();
                }
                "GETSCRIPT" => {
                    let body = script.as_ref().unwrap();
                    c.say(&format!("{{{}}}", body.len()));
                    c.say(body);
                }
                "DELETESCRIPT" => *script = None,
                _ => break,
            }
            c.say("OK");
        }
    });
    let mut config = proton(&cert, port, port);
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    config["testEnv"] = json!({"sievePort":port});
    let run = |op: &str, setting: Value| {
        let (events, result) = run_with(json!({"op":op,"config":config,"setting":setting}), &[]);
        result.unwrap();
        events.last().unwrap()["autoReplies"].clone()
    };
    assert_eq!(run("auto-replies", Value::Null)["canSchedule"], false);
    run(
        "set-auto-replies",
        json!({"status":"alwaysEnabled","internalReplyMessage":"**Away**"}),
    );
    assert!(stored
        .lock()
        .unwrap()
        .as_ref()
        .unwrap()
        .contains("vacation :days"));
    assert_eq!(
        run("auto-replies", Value::Null)["internalReplyMessage"],
        "**Away**"
    );
    assert_eq!(
        run("set-auto-replies", json!({"status":"disabled"}))["status"],
        "disabled"
    );
    assert!(stored.lock().unwrap().is_none());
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
    let val = sieve(SIMPLE, "update")
        .expect("refused CHECKSCRIPT must return typed notApplied JSON");
    assert_eq!(val["notApplied"], true, "{val}");
    assert!(val.get("error").is_none(), "{val}");
    assert!(
        val["detail"].as_str().unwrap_or("").contains("invalid test"),
        "{val}"
    );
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
            if r.path == "/token" {
                return review_token();
            }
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
        let (url, log) = http(move |req| {
            if req.path == "/token" {
                review_token()
            } else {
                (200, r.to_string())
            }
        });
        for kind in ["toggle", "update", "delete", "reorder"] {
            let val = request(outlook(&url, &url), json!({"kind":kind,"before":rule}))
                .expect("read-only rule must return typed notApplied JSON");
            assert_eq!(val["notApplied"], true, "{kind}: {val}");
            assert!(val.get("error").is_none(), "{kind}: {val}");
            assert!(val["detail"].as_str().unwrap_or("").contains("read-only"), "{kind}: {val}");
        }
        assert!(log
            .lock()
            .unwrap()
            .iter()
            .all(|r| r.method == "GET" || r.path == "/token"));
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

fn review_sasl(challenge: bool) {
    let cert = cert();
    let (tx, rx) = std::sync::mpsc::channel();
    let port = serve(cert.server.clone(), false, move |mut c| {
        c.say("\"STARTTLS\"");
        c.say("OK");
        if c.line().is_none() {
            return;
        }
        c.say("OK");
        c.secure();
        c.say("\"SASL\" \"XOAUTH2\"");
        c.say("OK");
        let command = c.line().unwrap();
        if challenge {
            c.say("\"e30=\"");
            let _ = tx.send(c.line().unwrap_or_default() == "\"*\"\r\n");
            c.say("NO \"authentication failed\"");
        } else {
            let literal = command
                .trim()
                .strip_prefix("AUTHENTICATE \"XOAUTH2\" {")
                .and_then(|v| v.strip_suffix("+}"))
                .and_then(|s| s.parse::<usize>().ok());
            let ok = literal.is_some_and(|n| n > 2048 && c.line().unwrap().len() == n + 2);
            let _ = tx.send(ok);
            c.say("NO \"fixture\"");
        }
    });
    let mut config = proton(&cert, port, port);
    config["testEnv"] = json!({"sievePort":port});
    config["oauth"] = json!({"accessToken":if challenge{"short".into()}else{"x".repeat(2048)}});
    let worker = std::thread::spawn(move || request(config, json!({"kind":"list"})).is_err());
    assert_eq!(rx.recv_timeout(std::time::Duration::from_secs(3)), Ok(true));
    assert!(worker.join().unwrap());
}
#[test]
fn review_long_token() {
    review_sasl(false)
}
#[test]
fn review_challenge() {
    review_sasl(true)
}
#[test]
fn review_connect_retry() {
    let cert = cert();
    let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = socket.local_addr().unwrap().port();
    drop(socket);
    let mut c = proton(&cert, port, port);
    c["provider"] = json!("imap");
    c["testEnv"] = json!({"sievePort":port});
    let start = std::time::Instant::now();
    let result = request(c, json!({"kind":"list"}));
    assert!(result.is_err(), "transient failure cached as {result:?}");
    assert!(
        start.elapsed() >= std::time::Duration::from_millis(100),
        "no backoff"
    );
}
fn review_token() -> (u16, String) {
    (
        200,
        json!({"access_token":"settings","refresh_token":"r2","expires_in":3600}).to_string(),
    )
}
#[test]
fn review_graph_sparse() {
    let rules = json!([{"id":"a","sequence":1},{"id":"b","sequence":5},{"id":"c","sequence":10}]);
    let old = rules[0].clone();
    let (url, log) = http(move |r| {
        if r.path == "/token" {
            return review_token();
        }
        if r.path.ends_with("/a") {
            return (200, rules[0].to_string());
        }
        (200, json!({"value":rules}).to_string())
    });
    request(
        outlook(&url, &url),
        json!({"kind":"reorder","before":old,"sequence":2}),
    )
    .unwrap();
    let log = log.lock().unwrap();
    assert_eq!(
        parts(log.iter().find(|r| r.method == "PATCH").unwrap()).3,
        json!({"sequence":5})
    );
}
#[test]
fn review_graph_scoped_write() {
    let (url, log) = http(|r| {
        if r.path == "/token" {
            review_token()
        } else {
            (200, r#"{"value":[]}"#.into())
        }
    });
    request(
        outlook(&url, &url),
        json!({"kind":"create","patch":{"displayName":"a"}}),
    )
    .unwrap();
    let log = log.lock().unwrap();
    assert_eq!(log[0].path, "/token");
    assert!(log[0].body.contains("MailboxSettings.ReadWrite"));
    assert!(log[1].headers.contains("Bearer settings"));
}
#[test]
fn review_graph_retry() {
    for code in [401, 403] {
        let attempts = std::sync::atomic::AtomicUsize::new(0);
        let (url, log) = http(move |r| {
            if r.path == "/token" {
                return review_token();
            }
            if r.method == "POST" && attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst) == 0
            {
                return (code, "{}".into());
            }
            (200, r#"{"value":[]}"#.into())
        });
        request(
            outlook(&url, &url),
            json!({"kind":"create","patch":{"displayName":"a"}}),
        )
        .unwrap();
        let log = log.lock().unwrap();
        assert_eq!(log.iter().filter(|r| r.path == "/token").count(), 2);
        assert_eq!(
            log.iter()
                .filter(|r| r.method == "POST" && r.path != "/token")
                .count(),
            2
        );
    }
}
#[test]
fn review_graph_no_replay() {
    let (url, log) = http(|r| {
        if r.path == "/token" {
            return review_token();
        }
        if r.method == "GET" {
            return (403, "{}".into());
        }
        (200, r#"{"id":"r-created-1"}"#.into())
    });
    let val = request(
        outlook(&url, &url),
        json!({"kind":"create","patch":{"displayName":"a"}}),
    )
    .expect("post-write reload 403 must return typed createConfirmed JSON");
    assert_eq!(val["createConfirmed"], true, "{val}");
    assert_eq!(val["createdId"], "r-created-1", "{val}");
    assert!(val.get("outcomeUnknown").is_none(), "{val}");
    assert_eq!(val["needsConsent"], true, "{val}");
    assert!(val.get("error").is_none(), "{val}");
    assert!(val["detail"].as_str().unwrap_or("").contains("Reconnect"), "{val}");
    let log = log.lock().unwrap();
    assert_eq!(
        log.iter()
            .filter(|r| r.method == "POST" && r.path != "/token")
            .count(),
        1
    );
    assert_eq!(log.iter().filter(|r| r.method == "GET").count(), 2);
}

fn neon_protocol(case: &'static str) -> Result<Value> {
    let cert = cert();
    let port = serve(cert.server.clone(), false, move |mut c| {
        if case == "missing" {
            c.say("OK");
            return;
        }
        c.say("\"STARTTLS\"");
        c.say("OK");
        if c.line().is_none() {
            return;
        }
        if case == "buffer" {
            c.send(b"OK\r\ninjected\r\n");
            return;
        }
        c.say("OK");
        c.secure();
        if case == "cap" {
            c.say("\"SASL\" {5}");
            c.say("PLAIN")
        } else {
            c.say("\"SASL\" \"PLAIN XOAUTH2\"")
        }
        c.say("OK");
        let Some(auth) = c.line() else { return };
        if case == "refresh" {
            let expected = base64::engine::general_purpose::STANDARD
                .encode("user=local\x01auth=Bearer settings\x01\x01");
            if !auth.contains(&expected) {
                c.say("NO \"stale token\"");
                return;
            }
        }
        c.say("OK");
        if c.line().is_none() {
            return;
        }
        if case == "name" {
            c.say("{4}");
            c.say("main")
        } else {
            c.say("\"main\"")
        }
        c.say("OK");
        if c.line().is_none() {
            return;
        }
        let script = "\"quoted\"; stop;";
        c.say(&format!("{{{}}}", script.len()));
        c.say(script);
        c.say("OK");
    });
    let mut config = proton(&cert, port, port);
    config["testEnv"] = json!({"sievePort":port});
    if case == "refresh" {
        let (url, _) = http(|_| review_token());
        config["provider"] = json!("imap");
        config["oauth"] = json!({"tokenEndpoint":format!("{url}/token"),"accessToken":"expired","expiresAt":1,"refreshToken":"r1"});
        config["clientId"] = json!("fixture");
        config["testPinnedTls"] = json!(true);
    }
    request(config, json!({"kind":"list"}))
}
#[test]
fn neon_missing_tls() {
    assert_eq!(neon_protocol("missing").unwrap()["unsupported"], true)
}
#[test]
fn neon_buffer() {
    assert!(neon_protocol("buffer")
        .unwrap_err()
        .to_string()
        .contains("STARTTLS"))
}
#[test]
fn neon_capability() {
    assert_eq!(neon_protocol("cap").unwrap()["rules"][0]["id"], "main")
}
#[test]
fn neon_name() {
    assert_eq!(neon_protocol("name").unwrap()["rules"][0]["enabled"], false)
}
#[test]
fn neon_body() {
    assert_eq!(
        neon_protocol("body").unwrap()["rules"][0]["script"],
        "\"quoted\"; stop;"
    )
}
#[test]
fn neon_refresh() {
    neon_protocol("refresh").unwrap();
}

/// A pre-RFC 5804 server (no VERSION capability) has no CHECKSCRIPT.
/// PUTSCRIPT validates by itself (RFC 5804 2.6), so a save must still work.
#[test]
fn repro_no_version_server_can_save() {
    let cert = cert();
    let puts = Arc::new(Mutex::new(0));
    let seen = puts.clone();
    let script = "keep;";
    let port = serve(cert.server.clone(), false, move |mut c| {
        c.say("\"STARTTLS\"");
        c.say("OK");
        if c.line().is_none() {
            return;
        }
        c.say("OK");
        c.secure();
        c.say("\"SASL\" \"PLAIN\"");
        c.say("\"SIEVE\" \"fileinto\"");
        c.say("OK");
        while let Some(line) = c.line() {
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
                    c.say("NO \"Unknown command\"")
                }
                "PUTSCRIPT" => {
                    c.line();
                    *seen.lock().unwrap() += 1;
                    c.say("OK")
                }
                _ => break,
            }
        }
    });
    let mut config = proton(&cert, port, port);
    config["provider"] = json!("imap");
    config["testPinnedTls"] = json!(true);
    config["testEnv"] = json!({"sievePort":port});
    let result = run_with(
        json!({"op":"server-rules","config":config,"change":{"kind":"update","before":{"id":"main","script":script,"enabled":true},"patch":{"script":"discard;"}}}),
        &[],
    ).1;
    assert!(result.is_ok(), "save refused: {result:?}");
    assert_eq!(*puts.lock().unwrap(), 1);
}

fn eval(test: &str, m: Value) -> std::result::Result<bool, &'static str> {
    crate::server_rules::outcome(&json!({"script":format!("if {test} {{ keep; }}")}), &m)
}
/// The same class as the fixed `header` finding: a legacy record with no
/// raw headers cannot prove a custom date header is absent.
#[test]
fn repro_date_on_legacy_record() {
    assert_eq!(
        eval(r#"date :is "X-Sent" "year" "2026""#, json!({"subject":"a"})),
        Err("server")
    );
}
/// The envelope sender is not the From header. Without Return-Path the
/// preview must not decide from From.
#[test]
fn repro_envelope_from_without_return_path() {
    let m = json!({"ruleHeaders":[["From","boss@example.org"],["Subject","x"]]});
    assert_eq!(
        eval(r#"envelope :is "from" "boss@example.org""#, m),
        Err("server")
    );
}

#[test]
fn round4_repro_managesieve_chained_literals_capped() {
    let cert = cert();
    let port = serve(cert.server.clone(), false, move |mut c| {
        c.say("\"STARTTLS\"");
        c.say("OK");
        if c.line().is_none() { return; }
        c.say("OK");
        c.secure();
        c.say("\"SASL\" \"PLAIN\"");
        c.say("OK");
        if c.line().is_none() { return; }
        c.say("OK");
        if c.line().is_none() { return; }
        let mut payload = String::from("{0}\r\n");
        for _ in 0..5000 {
            payload.push_str(" {0}\r\n");
        }
        payload.push_str("\r\nOK\r\n");
        c.send(payload.as_bytes());
    });
    let mut config = proton(&cert, port, port);
    config["testEnv"] = json!({"sievePort":port});
    let err = request(config, json!({"kind":"list"})).unwrap_err();
    assert!(err.to_string().to_lowercase().contains("literal") || err.to_string().to_lowercase().contains("large"), "{err}");
}

#[test]
fn round4_repro_managesieve_list_script_count_cap() {
    let cert = cert();
    let fetched = Arc::new(Mutex::new(0usize));
    let seen = fetched.clone();
    let port = serve(cert.server.clone(), false, move |mut c| {
        c.say("\"STARTTLS\"");
        c.say("OK");
        if c.line().is_none() { return; }
        c.say("OK");
        c.secure();
        c.say("\"SASL\" \"PLAIN\"");
        c.say("OK");
        while let Some(line) = c.line() {
            match line.split_whitespace().next().unwrap_or("") {
                "AUTHENTICATE" => c.say("OK"),
                "LISTSCRIPTS" => {
                    for i in 0..400 {
                        c.say(&format!("\"s{i}\""));
                    }
                    c.say("OK");
                }
                "GETSCRIPT" => {
                    *seen.lock().unwrap() += 1;
                    c.say("{5}");
                    c.say("keep;");
                    c.say("OK");
                }
                _ => break,
            }
        }
    });
    let mut config = proton(&cert, port, port);
    config["testEnv"] = json!({"sievePort":port});
    let err = request(config, json!({"kind":"list"})).unwrap_err();
    assert!(*fetched.lock().unwrap() == 0, "should reject excessive script list before fetching: {err}");
}

#[test]
fn round4_repro_managesieve_slow_drip_deadline() {
    let cert = cert();
    let port = serve(cert.server.clone(), false, move |mut c| {
        c.say("\"STARTTLS\"");
        c.say("OK");
        if c.line().is_none() { return; }
        c.say("OK");
        c.secure();
        c.say("\"SASL\" \"PLAIN\"");
        c.say("OK");
        if c.line().is_none() { return; }
        c.say("OK");
        if c.line().is_none() { return; }
        c.say("\"main\" ACTIVE");
        c.say("OK");
        if c.line().is_none() { return; }
        c.say("{20}");
        for _ in 0..20 {
            std::thread::sleep(std::time::Duration::from_millis(60));
            c.send(b"a");
        }
        c.say("");
        c.say("OK");
    });
    let mut config = proton(&cert, port, port);
    config["testEnv"] = json!({"sievePort":port,"sieveTimeoutMs":300});
    let start = std::time::Instant::now();
    let res = request(config, json!({"kind":"list"}));
    assert!(res.is_err(), "slow drip should time out: {res:?}");
    assert!(start.elapsed() < std::time::Duration::from_secs(2), "took too long: {:?}", start.elapsed());
}

#[test]
fn round4_repro_preview_correctness() {
    // Null reverse-path Return-Path: <> must match envelope :is "from" ""
    assert_eq!(
        eval(r#"envelope :is "from" """#, json!({"ruleHeaders":[["Return-Path","<>"]]})),
        Ok(true)
    );
    // Unknown tags (:mime, :type, :param) on known tests must give Err("unsupported")
    assert_eq!(
        eval(r#"header :mime :type "Content-Type" "text""#, json!({"ruleHeaders":[["Content-Type","text/plain"]]})),
        Err("unsupported")
    );
    assert_eq!(
        eval(r#"header :mime :param "charset" "Content-Type" "utf-8""#, json!({"ruleHeaders":[["Content-Type","text/plain; charset=utf-8"]]})),
        Err("unsupported")
    );
    // :last / :index on partial headers must give Err("server") even when present header matches
    assert_eq!(
        eval(r#"header :last :index 1 :contains "Received" "mx1""#, json!({"ruleHeaders":[["Received","from mx1"]],"ruleHeadersPartial":true})),
        Err("server")
    );
    assert_eq!(
        eval(r#"header :index 1 :contains "Received" "mx1""#, json!({"ruleHeaders":[["Received","from mx1"]],"ruleHeadersPartial":true})),
        Err("server")
    );
    // envelope parts other than from/to must give Err("unsupported")
    assert_eq!(
        eval(r#"envelope :is "auth" "alice@example.org""#, json!({"ruleHeaders":[["Return-Path","<alice@example.org>"]]})),
        Err("unsupported")
    );
    // Graph: messageActionFlag "any" matches any flag present
    assert_eq!(
        crate::server_rules::outcome(
            &json!({"conditions":{"messageActionFlag":"any"}}),
            &json!({"messageActionFlag":"followUp"})
        ),
        Ok(true)
    );
    assert_eq!(
        crate::server_rules::outcome(
            &json!({"conditions":{"messageActionFlag":"any"}}),
            &json!({"flag":{"flagStatus":"flagged"}})
        ),
        Ok(true)
    );
    // Graph: notSentToMe without ruleMailbox must give Err("server")
    assert_eq!(
        crate::server_rules::outcome(
            &json!({"conditions":{"notSentToMe":true}}),
            &json!({"toRecipients":[{"emailAddress":{"address":"alice@example.org"}}]})
        ),
        Err("server")
    );
}

#[test]
fn round4_repro_preview_work_budget() {
    // Variable count cap
    let mut many_vars = String::from("require \"variables\";\n");
    for i in 0..300 {
        many_vars.push_str(&format!("set \"v{i}\" \"x\";\n"));
    }
    many_vars.push_str("keep;");
    assert_eq!(
        crate::server_rules::outcome(&json!({"script":many_vars}), &json!({"subject":"a"})),
        Err("server")
    );
    // Aggregate variable bytes cap
    let mut big_vars = String::from("require \"variables\";\nset \"a\" \"");
    big_vars.push_str(&"x".repeat(4096));
    big_vars.push_str("\";\n");
    for i in 0..30 {
        big_vars.push_str(&format!("set \"b{i}\" \"${{a}}${{a}}\";\n"));
    }
    big_vars.push_str("keep;");
    assert_eq!(
        crate::server_rules::outcome(&json!({"script":big_vars}), &json!({"subject":"a"})),
        Err("server")
    );
    // Step budget cap
    let keys = (0..250).map(|i| format!("\"k{i}\"")).collect::<Vec<_>>().join(",");
    let hdrs: Vec<_> = (0..100).map(|i| json!(["X-H", format!("v{i}")])).collect();
    let heavy = format!("if header :is \"X-H\" [{keys}] {{ keep; }}");
    assert_eq!(
        crate::server_rules::outcome(&json!({"script":heavy}), &json!({"ruleHeaders":hdrs})),
        Err("server")
    );
    // Parse once + regex cache reuse across multiple messages
    let mut eval = crate::server_rules::Evaluator::prepare(&json!({
        "script": "require \"regex\"; if header :regex \"Subject\" \"^INV-[0-9]+$\" { keep; }"
    }))
    .unwrap();
    assert_eq!(eval.outcome(&json!({"ruleHeaders":[["Subject","inv-123"]]})), Ok(true));
    assert_eq!(eval.outcome(&json!({"ruleHeaders":[["Subject","other"]]})), Ok(false));
    assert_eq!(eval.outcome(&json!({"ruleHeaders":[["Subject","INV-999"]]})), Ok(true));
}

#[test]
fn round4_repro_managesieve_list_total_bytes_cap() {
    let cert = cert();
    let body = Arc::new(format!("# {}\nkeep;", "x".repeat(3 * 1024 * 1024)));
    let payload = body.clone();
    let port = serve(cert.server.clone(), false, move |mut c| {
        c.say("\"STARTTLS\"");
        c.say("OK");
        if c.line().is_none() { return; }
        c.say("OK");
        c.secure();
        c.say("\"SASL\" \"PLAIN\"");
        c.say("OK");
        while let Some(line) = c.line() {
            match line.split_whitespace().next().unwrap_or("") {
                "AUTHENTICATE" => c.say("OK"),
                "LISTSCRIPTS" => {
                    for i in 0..4 {
                        c.say(&format!("\"big{i}\""));
                    }
                    c.say("OK");
                }
                "GETSCRIPT" => {
                    c.say(&format!("{{{}}}", payload.len()));
                    c.say(&payload);
                    c.say("OK");
                }
                _ => break,
            }
        }
    });
    let mut config = proton(&cert, port, port);
    config["testEnv"] = json!({"sievePort":port});
    let err = request(config, json!({"kind":"list"})).unwrap_err();
    assert!(err.to_string().to_lowercase().contains("large"), "{err}");
}

#[test]
fn r9_managesieve_turn_off_unknown_outcome_cases() {
    #[derive(Clone, Copy)]
    enum Fault {
        EofCloseNotify,
        Bye,
        DropReset,
        ReloadFailAfterToggle,
        ReloadFailAfterDeactivateDelete,
        ExplicitNo,
    }
    let cases = [
        ("eof", Fault::EofCloseNotify, "toggle"),
        ("bye", Fault::Bye, "toggle"),
        ("reset", Fault::DropReset, "toggle"),
        ("reload_toggle", Fault::ReloadFailAfterToggle, "toggle"),
        (
            "reload_deactivate_delete",
            Fault::ReloadFailAfterDeactivateDelete,
            "deactivate-and-delete",
        ),
        ("explicit_no", Fault::ExplicitNo, "toggle"),
    ];
    for (label, fault, kind) in cases {
        let cert = cert();
        let deactivated = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let deactivated_s = deactivated.clone();
        let port = serve(cert.server.clone(), false, move |mut c| {
            c.say("\"IMPLEMENTATION\" \"MockSieve\"");
            c.say("\"SIEVE\" \"fileinto\"");
            c.say("\"STARTTLS\"");
            c.say("OK");
            if c.line().is_none() {
                return;
            }
            c.say("OK");
            c.secure();
            c.say("\"IMPLEMENTATION\" \"MockSieve\"");
            c.say("\"SIEVE\" \"fileinto\"");
            c.say("\"SASL\" \"PLAIN\"");
            c.say("OK");
            while let Some(line) = c.line() {
                let cmd = line.split_whitespace().next().unwrap_or("");
                match cmd {
                    "AUTHENTICATE" => c.say("OK"),
                    "LISTSCRIPTS" => {
                        if deactivated_s.load(std::sync::atomic::Ordering::SeqCst)
                            && matches!(
                                fault,
                                Fault::ReloadFailAfterToggle
                                    | Fault::ReloadFailAfterDeactivateDelete
                            )
                        {
                            c.say("BYE \"reload connection lost\"");
                            return;
                        }
                        c.say("\"main\" ACTIVE");
                        c.say("OK");
                    }
                    "GETSCRIPT" => {
                        let script = "keep;";
                        c.say(&format!("{{{}}}", script.len()));
                        c.say(script);
                        c.say("OK");
                    }
                    "SETACTIVE" => {
                        deactivated_s.store(true, std::sync::atomic::Ordering::SeqCst);
                        match fault {
                            Fault::EofCloseNotify => {
                                c.close_tls();
                                return;
                            }
                            Fault::Bye => {
                                c.say("BYE \"server shutting down\"");
                                return;
                            }
                            Fault::DropReset => {
                                c.drop_connection();
                                return;
                            }
                            Fault::ReloadFailAfterToggle
                            | Fault::ReloadFailAfterDeactivateDelete => {
                                c.say("OK");
                            }
                            Fault::ExplicitNo => {
                                c.say("NO \"Refused by server\"");
                            }
                        }
                    }
                    "DELETESCRIPT" => {
                        c.say("OK");
                    }
                    _ => {
                        c.say("OK");
                    }
                }
            }
        });
        let mut config = proton(&cert, port, port);
        config["testEnv"] = json!({"sievePort": port});
        let before = json!({"id": "main", "enabled": true, "script": "keep;"});
        let change = if kind == "deactivate-and-delete" {
            json!({"kind": "deactivate-and-delete", "before": before})
        } else {
            json!({"kind": "toggle", "before": before, "enabled": false})
        };
        let res = request(config, change);
        match fault {
            Fault::ExplicitNo => {
                let val = res.unwrap_or_else(|e| {
                    panic!("{label}: explicit NO must return typed notApplied JSON, got Err({e})")
                });
                assert_eq!(
                    val["notApplied"], true,
                    "{label}: expected notApplied=true, got: {val}"
                );
                assert_ne!(
                    val["outcomeUnknown"], true,
                    "{label}: explicit NO must not set outcomeUnknown: {val}"
                );
                assert!(
                    val.get("error").is_none(),
                    "{label}: typed notApplied must not carry an 'error' key that jobs::checked would turn into Err: {val}"
                );
                assert!(
                    val["detail"].as_str().unwrap_or("").contains("NO"),
                    "{label}: expected NO in detail, got: {val}"
                );
            }
            _ => {
                let val = res.unwrap_or_else(|e| {
                    panic!("{label}: expected Ok(outcomeUnknown), got Err({e})")
                });
                assert_eq!(
                    val["outcomeUnknown"], true,
                    "{label}: expected outcomeUnknown=true, got: {val}"
                );
                assert_eq!(
                    val["singleActive"], true,
                    "{label}: expected singleActive=true, got: {val}"
                );
                assert_eq!(
                    val["deactivatedId"], "main",
                    "{label}: expected deactivatedId=main, got: {val}"
                );
                assert!(
                    val.get("error").is_none(),
                    "{label}: typed outcomeUnknown must not carry an 'error' key that jobs::checked would turn into Err: {val}"
                );
                assert!(
                    !val["detail"].as_str().unwrap_or("").is_empty(),
                    "{label}: expected non-empty detail, got: {val}"
                );
            }
        }
    }
}

#[test]
fn r10_managesieve_activation_unknown_outcome_and_prewrite_not_applied() {
    #[derive(Clone, Copy)]
    enum Mode {
        ActivateDropAck,
        ActivateEofAck,
        ActivateReloadFail,
        ActivateExplicitNo,
        PrewriteAuthFail,
        PrewriteListFail,
    }
    let cases = [
        ("activate_drop_ack", Mode::ActivateDropAck),
        ("activate_eof_ack", Mode::ActivateEofAck),
        ("activate_reload_fail", Mode::ActivateReloadFail),
        ("activate_explicit_no", Mode::ActivateExplicitNo),
        ("prewrite_auth_fail", Mode::PrewriteAuthFail),
        ("prewrite_list_fail", Mode::PrewriteListFail),
    ];
    for (label, mode) in cases {
        let cert = cert();
        let activated = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let activated_s = activated.clone();
        let port = serve(cert.server.clone(), false, move |mut c| {
            c.say("\"IMPLEMENTATION\" \"MockSieve\"");
            c.say("\"SIEVE\" \"fileinto\"");
            c.say("\"STARTTLS\"");
            c.say("OK");
            if c.line().is_none() {
                return;
            }
            c.say("OK");
            c.secure();
            c.say("\"IMPLEMENTATION\" \"MockSieve\"");
            c.say("\"SIEVE\" \"fileinto\"");
            c.say("\"SASL\" \"PLAIN\"");
            c.say("OK");
            while let Some(line) = c.line() {
                let cmd = line.split_whitespace().next().unwrap_or("");
                match cmd {
                    "AUTHENTICATE" => {
                        if matches!(mode, Mode::PrewriteAuthFail) {
                            c.say("NO \"Authentication failed\"");
                            return;
                        }
                        c.say("OK");
                    }
                    "LISTSCRIPTS" => {
                        if matches!(mode, Mode::PrewriteListFail) {
                            c.say("BYE \"connection lost before write\"");
                            return;
                        }
                        if activated_s.load(std::sync::atomic::Ordering::SeqCst)
                            && matches!(mode, Mode::ActivateReloadFail)
                        {
                            c.say("BYE \"reload failed after SETACTIVE\"");
                            return;
                        }
                        c.say("\"main\"");
                        c.say("OK");
                    }
                    "GETSCRIPT" => {
                        let script = "keep;";
                        c.say(&format!("{{{}}}", script.len()));
                        c.say(script);
                        c.say("OK");
                    }
                    "SETACTIVE" => {
                        activated_s.store(true, std::sync::atomic::Ordering::SeqCst);
                        match mode {
                            Mode::ActivateDropAck => {
                                c.drop_connection();
                                return;
                            }
                            Mode::ActivateEofAck => {
                                c.close_tls();
                                return;
                            }
                            Mode::ActivateReloadFail => c.say("OK"),
                            Mode::ActivateExplicitNo => c.say("NO \"Refused activation\""),
                            _ => c.say("OK"),
                        }
                    }
                    _ => c.say("OK"),
                }
            }
        });
        let mut config = proton(&cert, port, port);
        config["testEnv"] = json!({"sievePort": port});
        let before = json!({"id": "main", "enabled": false, "script": "keep;"});
        let change = json!({"kind": "toggle", "before": before, "enabled": true});
        let val = request(config, change)
            .unwrap_or_else(|e| panic!("{label}: expected typed JSON result, got Err({e})"));
        match mode {
            Mode::ActivateDropAck | Mode::ActivateEofAck | Mode::ActivateReloadFail => {
                assert_eq!(val["outcomeUnknown"], true, "{label}: {val}");
                assert_eq!(val["outcomeAction"], "activate", "{label}: {val}");
                assert_eq!(val["scriptId"], "main", "{label}: {val}");
                assert!(val.get("error").is_none(), "{label}: {val}");
                assert!(!val["detail"].as_str().unwrap_or("").is_empty(), "{label}: {val}");
            }
            Mode::ActivateExplicitNo | Mode::PrewriteAuthFail | Mode::PrewriteListFail => {
                assert_eq!(val["notApplied"], true, "{label}: {val}");
                assert_ne!(val["outcomeUnknown"], true, "{label}: {val}");
                assert!(val.get("error").is_none(), "{label}: {val}");
                assert!(!val["detail"].as_str().unwrap_or("").is_empty(), "{label}: {val}");
            }
        }
    }
}

#[test]
fn r11_outlook_and_proton_typed_outcome_classification() {
    let old_graph = json!({"id":"r1","displayName":"VIP","sequence":1,"isEnabled":true});
    // 1. Outlook toggle PATCH -> HTTP 504 => outcomeUnknown (not notApplied).
    {
        let r = old_graph.clone();
        let (url, _) = http(move |req| {
            if req.path == "/token" {
                return review_token();
            }
            if req.method == "GET" && req.path.ends_with("/r1") {
                return (200, r.to_string());
            }
            if req.method == "PATCH" {
                return (504, "{}".into());
            }
            (200, json!({"value":[r]}).to_string())
        });
        let val = request(
            outlook(&url, &url),
            json!({"kind":"toggle","before":old_graph,"enabled":false}),
        )
        .expect("Graph 504 must return typed outcomeUnknown");
        assert_eq!(val["outcomeUnknown"], true, "{val}");
        assert_eq!(val["singleActive"], false, "{val}");
        assert_eq!(val["scriptId"], "r1", "{val}");
        assert_eq!(val["needsConsent"], false, "{val}");
        assert!(val.get("error").is_none(), "{val}");
        assert!(val["detail"].as_str().unwrap_or("").contains("504"), "{val}");
    }
    // 2. Outlook toggle PATCH -> HTTP 200, then reload GET -> HTTP 500 or HTTP 403 => outcomeUnknown.
    for reload_status in [500u16, 403u16] {
        let r = old_graph.clone();
        let (url, log) = http(move |req| {
            if req.path == "/token" {
                return review_token();
            }
            if req.method == "GET" && req.path.ends_with("/r1") {
                return (200, r.to_string());
            }
            if req.method == "PATCH" {
                return (200, r.to_string());
            }
            (reload_status, "{}".into())
        });
        let val = request(
            outlook(&url, &url),
            json!({"kind":"toggle","before":old_graph,"enabled":false}),
        )
        .expect("post-write reload failure must return typed outcomeUnknown");
        assert_eq!(val["outcomeUnknown"], true, "reload {reload_status}: {val}");
        assert_eq!(val["scriptId"], "r1", "reload {reload_status}: {val}");
        assert_eq!(
            val["needsConsent"],
            reload_status == 403,
            "reload {reload_status}: {val}"
        );
        assert!(val.get("error").is_none(), "reload {reload_status}: {val}");
        let patches = log
            .lock()
            .unwrap()
            .iter()
            .filter(|req| req.method == "PATCH")
            .count();
        assert_eq!(patches, 1, "reload {reload_status} must never replay PATCH");
    }
    // 3. Outlook toggle PATCH -> HTTP 400 => notApplied (definitely rejected before applying).
    {
        let r = old_graph.clone();
        let (url, _) = http(move |req| {
            if req.path == "/token" {
                return review_token();
            }
            if req.method == "GET" && req.path.ends_with("/r1") {
                return (200, r.to_string());
            }
            if req.method == "PATCH" {
                return (400, "{}".into());
            }
            (200, json!({"value":[r]}).to_string())
        });
        let val = request(
            outlook(&url, &url),
            json!({"kind":"toggle","before":old_graph,"enabled":false}),
        )
        .expect("Graph 400 must return typed notApplied");
        assert_eq!(val["notApplied"], true, "{val}");
        assert_ne!(val["outcomeUnknown"], true, "{val}");
        assert_eq!(val["needsConsent"], false, "{val}");
        assert!(val.get("error").is_none(), "{val}");
    }
    // 4. Outlook toggle PATCH -> HTTP 403 (both attempts) => notApplied with needsConsent=true.
    {
        let r = old_graph.clone();
        let (url, _) = http(move |req| {
            if req.path == "/token" {
                return review_token();
            }
            if req.method == "GET" && req.path.ends_with("/r1") {
                return (200, r.to_string());
            }
            if req.method == "PATCH" {
                return (403, "{}".into());
            }
            (200, json!({"value":[r]}).to_string())
        });
        let val = request(
            outlook(&url, &url),
            json!({"kind":"toggle","before":old_graph,"enabled":false}),
        )
        .expect("Graph 403 on write must return typed notApplied with needsConsent");
        assert_eq!(val["notApplied"], true, "{val}");
        assert_eq!(val["needsConsent"], true, "{val}");
        assert!(val.get("error").is_none(), "{val}");
    }
    // 5. Proton toggle PUT -> HTTP 502, reload HTTP 500, and PUT HTTP 400.
    let old_proton = json!({"ID":"p1","Name":"PVIP","Status":1,"Sieve":"keep;","Version":2,"Priority":1});
    for (label, put_status, reload_status, expect_unknown) in [
        ("proton_put_502", 502u16, 200u16, true),
        ("proton_reload_500", 200u16, 500u16, true),
        ("proton_put_400", 400u16, 200u16, false),
    ] {
        let r = old_proton.clone();
        let wrote = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let wrote_s = wrote.clone();
        let (url, _) = http(move |req| {
            if req.path == "/core/v4/users" {
                return (200, json!({"Code":1000,"User":{"Subscribed":1}}).to_string());
            }
            if req.method == "PUT" && req.path.ends_with("/disable") {
                wrote_s.store(true, std::sync::atomic::Ordering::SeqCst);
                return (
                    put_status,
                    json!({"Code": if put_status == 200 { 1000 } else { 2000 }}).to_string(),
                );
            }
            if req.method == "GET"
                && req.path == "/mail/v4/filters"
                && wrote_s.load(std::sync::atomic::Ordering::SeqCst)
                && reload_status != 200
            {
                return (reload_status, json!({"Code": 2000}).to_string());
            }
            (
                200,
                json!({"Code":1000,"Filters":[r],"Filter":r}).to_string(),
            )
        });
        let val = request(
            json!({"provider":"proton-native","testEnv":{"proton":url},"oauth":{"uid":"mock","accessToken":"test"}}),
            json!({"kind":"toggle","before":old_proton,"enabled":false}),
        )
        .unwrap_or_else(|e| panic!("{label}: expected typed JSON, got Err({e})"));
        assert!(val.get("error").is_none(), "{label}: {val}");
        if expect_unknown {
            assert_eq!(val["outcomeUnknown"], true, "{label}: {val}");
            assert_eq!(val["scriptId"], "p1", "{label}: {val}");
        } else {
            assert_eq!(val["notApplied"], true, "{label}: {val}");
            assert_ne!(val["outcomeUnknown"], true, "{label}: {val}");
        }
    }
}

#[test]
fn r11_managesieve_activation_conflict_failed_reload_returns_not_applied() {
    let cert = cert();
    let list_calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let list_calls_s = list_calls.clone();
    let setactive_called = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let setactive_s = setactive_called.clone();
    let port = serve(cert.server.clone(), false, move |mut c| {
        c.say("\"IMPLEMENTATION\" \"MockSieve\"");
        c.say("\"SIEVE\" \"fileinto\"");
        c.say("\"STARTTLS\"");
        c.say("OK");
        if c.line().is_none() {
            return;
        }
        c.say("OK");
        c.secure();
        c.say("\"IMPLEMENTATION\" \"MockSieve\"");
        c.say("\"SIEVE\" \"fileinto\"");
        c.say("\"SASL\" \"PLAIN\"");
        c.say("OK");
        while let Some(line) = c.line() {
            let cmd = line.split_whitespace().next().unwrap_or("");
            match cmd {
                "AUTHENTICATE" => c.say("OK"),
                "LISTSCRIPTS" => {
                    let n = list_calls_s.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                    // Call 0: verify_current -> get("x"); Call 1: active_id() sees "z" instead of expected "y".
                    // Call 2: reload after conflict fails with BYE!
                    if n >= 2 {
                        c.say("BYE \"connection lost during reload\"");
                        return;
                    }
                    c.say("\"x\"");
                    c.say("\"z\" ACTIVE");
                    c.say("OK");
                }
                "GETSCRIPT" => {
                    let script = "keep;";
                    c.say(&format!("{{{}}}", script.len()));
                    c.say(script);
                    c.say("OK");
                }
                "SETACTIVE" => {
                    setactive_s.store(true, std::sync::atomic::Ordering::SeqCst);
                    c.say("OK");
                }
                _ => c.say("OK"),
            }
        }
    });
    let mut config = proton(&cert, port, port);
    config["testEnv"] = json!({"sievePort": port});
    let change = json!({
        "kind": "toggle",
        "enabled": true,
        "expectedActive": "y",
        "before": {"id": "x", "enabled": false, "script": "keep;"}
    });
    let val = request(config, change)
        .expect("conflict + failed reload must return typed notApplied JSON");
    assert!(
        !setactive_called.load(std::sync::atomic::Ordering::SeqCst),
        "SETACTIVE must not have been written on conflict"
    );
    assert!(
        list_calls.load(std::sync::atomic::Ordering::SeqCst) >= 3,
        "conflict path must have attempted reload LISTSCRIPTS"
    );
    assert_eq!(val["notApplied"], true, "nothing was written, must be notApplied: {val}");
    assert_ne!(
        val["outcomeUnknown"], true,
        "conflict + failed reload must NOT report outcomeUnknown: {val}"
    );
    assert!(val.get("error").is_none(), "{val}");
}

#[test]
fn r12_proton_429_is_not_applied_and_408_is_outcome_unknown() {
    let old_proton =
        json!({"ID":"p1","Name":"PVIP","Status":1,"Sieve":"keep;","Version":2,"Priority":1});
    for (label, status, expect_unknown) in [
        ("proton_429_rate_limit", 429u16, false),
        ("proton_413_payload_too_large", 413u16, false),
        ("proton_408_request_timeout", 408u16, true),
    ] {
        let r = old_proton.clone();
        let (url, _) = http(move |req| {
            if req.path == "/core/v4/users" {
                return (
                    200,
                    json!({"Code":1000,"User":{"Subscribed":1}}).to_string(),
                );
            }
            if req.method == "PUT" && req.path.ends_with("/disable") {
                return (status, json!({"Code": 2000}).to_string());
            }
            (
                200,
                json!({"Code":1000,"Filters":[r],"Filter":r}).to_string(),
            )
        });
        let val = request(
            json!({"provider":"proton-native","testEnv":{"proton":url},"oauth":{"uid":"mock","accessToken":"test"}}),
            json!({"kind":"toggle","before":old_proton,"enabled":false}),
        )
        .unwrap_or_else(|e| panic!("{label}: expected typed JSON, got Err({e})"));
        assert!(val.get("error").is_none(), "{label}: {val}");
        if expect_unknown {
            assert_eq!(val["outcomeUnknown"], true, "{label}: {val}");
            assert_ne!(val["notApplied"], true, "{label}: {val}");
            assert_eq!(val["scriptId"], "p1", "{label}: {val}");
        } else {
            assert_eq!(val["notApplied"], true, "{label}: {val}");
            assert_ne!(val["outcomeUnknown"], true, "{label}: {val}");
        }
    }
}

#[test]
fn r12_write_conflict_vs_prewrite_conflict_on_failed_reload() {
    let old_graph = json!({"id":"r1","displayName":"VIP","sequence":1,"isEnabled":true});
    // 1. Write-time conflict (GET /r1 matches, DELETE /r1 returns 404 — e.g. replay after apply)
    //    followed by reload HTTP 500 => outcomeUnknown (NOT notApplied).
    {
        let r = old_graph.clone();
        let (url, log) = http(move |req| {
            if req.path == "/token" {
                return review_token();
            }
            if req.method == "GET" && req.path.ends_with("/r1") {
                return (200, r.to_string());
            }
            if req.method == "DELETE" && req.path.ends_with("/r1") {
                return (404, "{}".into());
            }
            (500, "{}".into())
        });
        let val = request(
            outlook(&url, &url),
            json!({"kind":"delete","before":old_graph}),
        )
        .expect("write-time conflict + failed reload must return typed JSON");
        assert_eq!(
            val["outcomeUnknown"], true,
            "write-time conflict + failed reload must be outcomeUnknown: {val}"
        );
        assert_ne!(val["notApplied"], true, "{val}");
        assert_eq!(val["scriptId"], "r1", "{val}");
        assert!(
            log.lock().unwrap().iter().any(|r| r.method == "DELETE"),
            "DELETE must have been sent"
        );
    }
    // 2. Pre-write conflict (GET /r1 returns 404 before any DELETE) followed by reload HTTP 500
    //    => notApplied (0 DELETEs sent).
    {
        let (url, log) = http(move |req| {
            if req.path == "/token" {
                return review_token();
            }
            if req.method == "GET" && req.path.ends_with("/r1") {
                return (404, "{}".into());
            }
            (500, "{}".into())
        });
        let val = request(
            outlook(&url, &url),
            json!({"kind":"delete","before":old_graph}),
        )
        .expect("pre-write conflict + failed reload must return typed JSON");
        assert_eq!(
            val["notApplied"], true,
            "pre-write conflict + failed reload must be notApplied: {val}"
        );
        assert_ne!(val["outcomeUnknown"], true, "{val}");
        assert!(
            !log.lock().unwrap().iter().any(|r| r.method == "DELETE"),
            "DELETE must not be sent on pre-write conflict"
        );
    }
}

#[test]
fn r12_typed_consent_distinguished_from_plain_text_in_provider_error_and_checked_reply() {
    // 1. Typed ConsentRequired produces needsConsent: true and survives jobs::checked_reply as Ok(notApplied).
    let typed_err: Box<dyn std::error::Error> =
        oauth::ConsentRequired(crate::server_rules::CONSENT.into()).into();
    let wire_typed = provider_error(typed_err.as_ref());
    assert_eq!(wire_typed["needsConsent"], true, "{wire_typed}");
    let decoded_typed = crate::jobs::checked_reply(wire_typed).expect("typed consent must decode to Ok(notApplied)");
    assert_eq!(decoded_typed["notApplied"], true, "{decoded_typed}");
    assert_eq!(decoded_typed["needsConsent"], true, "{decoded_typed}");

    // 2. Plain text error from Proton /mail/v4/filters/check whose body equals CONSENT must NOT set
    //    needsConsent and must remain Err through jobs::checked_reply.
    let (url, _) = http(|req| {
        if req.path == "/mail/v4/filters/check" {
            return (
                400,
                json!({"Code": 2000, "Error": crate::server_rules::CONSENT}).to_string(),
            );
        }
        (200, json!({"Code": 1000}).to_string())
    });
    let err = request(
        json!({"provider":"proton-native","testEnv":{"proton":url},"oauth":{"uid":"mock","accessToken":"test"}}),
        json!({"kind":"check","patch":{"Sieve":"bad;"}}),
    )
    .expect_err("Proton check 400 must fail");
    let wire_plain = provider_error(err.as_ref());
    assert_eq!(
        wire_plain["needsConsent"], false,
        "Proton raw error text equal to CONSENT must NOT set needsConsent: {wire_plain}"
    );
    assert!(
        crate::jobs::checked_reply(wire_plain).is_err(),
        "plain text error matching CONSENT must remain Err in jobs::checked_reply"
    );
}

#[test]
fn r12_managesieve_create_update_delete_post_write_wrap_outcome_unknown() {
    for (label, kind, fail_no) in [
        ("create_drop", "create", false),
        ("update_drop", "update", false),
        ("delete_drop", "delete", false),
        ("delete_explicit_no", "delete", true),
    ] {
        let cert = cert();
        let port = serve(cert.server.clone(), false, move |mut c| {
            c.say("\"IMPLEMENTATION\" \"MockSieve\"");
            c.say("\"SIEVE\" \"fileinto\"");
            c.say("\"STARTTLS\"");
            c.say("OK");
            if c.line().is_none() {
                return;
            }
            c.say("OK");
            c.secure();
            c.say("\"IMPLEMENTATION\" \"MockSieve\"");
            c.say("\"SIEVE\" \"fileinto\"");
            c.say("\"SASL\" \"PLAIN\"");
            c.say("OK");
            while let Some(line) = c.line() {
                let cmd = line.split_whitespace().next().unwrap_or("");
                match cmd {
                    "AUTHENTICATE" => c.say("OK"),
                    "LISTSCRIPTS" => {
                        c.say("\"main\" ACTIVE");
                        c.say("\"idle\"");
                        c.say("OK");
                    }
                    "GETSCRIPT" => {
                        let script = "keep;";
                        c.say(&format!("{{{}}}", script.len()));
                        c.say(script);
                        c.say("OK");
                    }
                    "CHECKSCRIPT" => {
                        c.line();
                        c.say("OK");
                    }
                    "PUTSCRIPT" => {
                        c.line();
                        c.say("BYE \"connection lost after PUTSCRIPT\"");
                        return;
                    }
                    "DELETESCRIPT" => {
                        if fail_no {
                            c.say("NO \"Refused delete\"");
                        } else {
                            c.say("BYE \"connection lost after DELETESCRIPT\"");
                            return;
                        }
                    }
                    _ => c.say("OK"),
                }
            }
        });
        let mut config = proton(&cert, port, port);
        config["testEnv"] = json!({"sievePort": port});
        let change = match kind {
            "create" => json!({"kind":"create","patch":{"id":"newrule","script":"keep;"}}),
            "update" => json!({
                "kind":"update",
                "before":{"id":"main","enabled":true,"script":"keep;"},
                "patch":{"script":"stop;"}
            }),
            _ => json!({
                "kind":"delete",
                "before":{"id":"idle","enabled":false,"script":"keep;"}
            }),
        };
        let res = request(config, change);
        if fail_no {
            let val = res.unwrap_or_else(|e| {
                panic!("{label}: explicit NO on delete must return typed notApplied JSON, got Err({e})")
            });
            assert_eq!(val["notApplied"], true, "{label}: {val}");
            assert_ne!(val["outcomeUnknown"], true, "{label}: {val}");
            assert!(val.get("error").is_none(), "{label}: {val}");
        } else {
            let val = res.unwrap_or_else(|e| {
                panic!("{label}: post-write failure must return Ok(outcomeUnknown), got Err({e})")
            });
            assert_eq!(val["outcomeUnknown"], true, "{label}: {val}");
            assert_eq!(
                val["singleActive"], false,
                "{label}: create/update/delete of non-state op must not claim filtering is off: {val}"
            );
            assert!(val.get("error").is_none(), "{label}: {val}");
            let expected_id = match kind {
                "create" => "newrule",
                "update" => "main",
                _ => "idle",
            };
            assert_eq!(val["scriptId"], expected_id, "{label}: {val}");
        }
    }
}

#[test]
fn r13_managesieve_create_refusal_returns_not_applied_not_err() {
    for (label, fail_at) in [("checkscript_no", "CHECKSCRIPT"), ("putscript_no", "PUTSCRIPT")] {
        let cert = cert();
        let port = serve(cert.server.clone(), false, move |mut c| {
            c.say("\"IMPLEMENTATION\" \"MockSieve\"");
            c.say("\"SIEVE\" \"fileinto\"");
            c.say("\"STARTTLS\"");
            c.say("OK");
            if c.line().is_none() {
                return;
            }
            c.say("OK");
            c.secure();
            c.say("\"IMPLEMENTATION\" \"MockSieve\"");
            c.say("\"VERSION\" \"1.0\"");
            c.say("\"SIEVE\" \"fileinto\"");
            c.say("\"SASL\" \"PLAIN\"");
            c.say("OK");
            while let Some(line) = c.line() {
                let cmd = line.split_whitespace().next().unwrap_or("");
                match cmd {
                    "AUTHENTICATE" => c.say("OK"),
                    "LISTSCRIPTS" => {
                        c.say("\"main\" ACTIVE");
                        c.say("OK");
                    }
                    "CHECKSCRIPT" => {
                        c.line();
                        if fail_at == "CHECKSCRIPT" {
                            c.say("NO \"line 3: unknown extension\"");
                        } else {
                            c.say("OK");
                        }
                    }
                    "PUTSCRIPT" => {
                        c.line();
                        c.say("NO \"line 3: unknown extension\"");
                    }
                    _ => c.say("OK"),
                }
            }
        });
        let mut config = proton(&cert, port, port);
        config["testEnv"] = json!({"sievePort": port});
        let change = json!({
            "kind": "create",
            "patch": {"id": "newrule", "script": "keep;"}
        });
        let val = request(config, change)
            .unwrap_or_else(|e| panic!("{label}: refused create must return typed notApplied JSON, got Err({e})"));
        assert_eq!(val["notApplied"], true, "{label}: {val}");
        assert_ne!(val["outcomeUnknown"], true, "{label}: {val}");
        assert!(val.get("error").is_none(), "{label}: {val}");
        assert!(
            val["detail"]
                .as_str()
                .unwrap_or("")
                .contains("line 3: unknown extension"),
            "{label}: {val}"
        );
    }
}
#[test]
fn r16_successful_but_stale_first_reload_carries_created_id_for_graph_proton_and_managesieve() {
    // 1. Microsoft Graph: POST returns created id "r-graph-stale", immediate GET succeeds without it.
    let (graph_url, _) = http(|r| {
        if r.path == "/token" {
            return review_token();
        }
        if r.method == "POST" {
            return (200, r#"{"id":"r-graph-stale","displayName":"Lag Graph"}"#.into());
        }
        (
            200,
            json!({"value":[{"id":"r-old","displayName":"Old","isEnabled":true,"sequence":1}]}).to_string(),
        )
    });
    let g_val = request(
        outlook(&graph_url, &graph_url),
        json!({"kind":"create","patch":{"displayName":"Lag Graph"}}),
    )
    .expect("Graph create with stale reload must return Ok JSON");
    assert_eq!(g_val["created"], true, "Graph: {g_val}");
    assert_eq!(g_val["createdId"], "r-graph-stale", "Graph: {g_val}");
    assert!(
        !g_val["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == "r-graph-stale"),
        "Graph stale reload omits created id: {g_val}"
    );

    // 2. Proton: POST /filters returns Filter.ID "pf-stale-1", immediate GET /filters omits it.
    let old_proton = json!({"ID":"pf-old","Name":"Old","Status":1,"Sieve":"keep;","Version":2,"Priority":1});
    let old_p = old_proton.clone();
    let (proton_url, _) = http(move |r| {
        if r.method == "POST" && r.path.ends_with("/filters") {
            return (
                200,
                json!({"Code":1000,"Filter":{"ID":"pf-stale-1","Name":"Lag Proton","Status":1,"Sieve":"keep;","Version":2}}).to_string(),
            );
        }
        (
            200,
            json!({"Code":1000,"Filters":[old_p],"Issues":[]}).to_string(),
        )
    });
    let p_val = request(
        json!({"provider":"proton-native","testEnv":{"proton":proton_url},"oauth":{"uid":"mock","accessToken":"test"}}),
        json!({"kind":"create","patch":{"Name":"Lag Proton","Sieve":"keep;"}}),
    )
    .expect("Proton create with stale reload must return Ok JSON");
    assert_eq!(p_val["created"], true, "Proton: {p_val}");
    assert_eq!(p_val["createdId"], "pf-stale-1", "Proton: {p_val}");
    assert!(
        !p_val["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["ID"] == "pf-stale-1"),
        "Proton stale reload omits created id: {p_val}"
    );

    // 3. ManageSieve: PUTSCRIPT "lag-script" returns OK, immediate LISTSCRIPTS omits "lag-script".
    let cert = cert();
    let port = serve(cert.server.clone(), false, move |mut c| {
        c.say("\"STARTTLS\"");
        c.say("OK");
        if !c.line().unwrap_or_default().starts_with("STARTTLS") {
            return;
        }
        c.say("OK");
        c.secure();
        c.say("\"SASL\" \"PLAIN\"");
        c.say("\"VERSION\" \"1.0\"");
        c.say("\"SIEVE\" \"fileinto\"");
        c.say("OK");
        while let Some(line) = c.line() {
            match line.split_whitespace().next().unwrap_or("") {
                "AUTHENTICATE" => c.say("OK"),
                "LISTSCRIPTS" => {
                    c.say("\"main\" ACTIVE");
                    c.say("OK");
                }
                "GETSCRIPT" => {
                    let s = "keep;";
                    c.say(&format!("{{{}}}", s.len()));
                    c.say(s);
                    c.say("OK");
                }
                "CHECKSCRIPT" | "PUTSCRIPT" => {
                    c.line();
                    c.say("OK");
                }
                _ => c.say("OK"),
            }
        }
    });
    let mut sieve_cfg = proton(&cert, port, port);
    sieve_cfg["testEnv"] = json!({"sievePort": port});
    let s_val = request(
        sieve_cfg,
        json!({"kind":"create","patch":{"id":"lag-script","script":"keep;"}}),
    )
    .expect("ManageSieve create with stale reload must return Ok JSON");
    assert_eq!(s_val["created"], true, "ManageSieve: {s_val}");
    assert_eq!(s_val["createdId"], "lag-script", "ManageSieve: {s_val}");
    assert!(
        !s_val["rules"]
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == "lag-script"),
        "ManageSieve stale reload omits created id: {s_val}"
    );
}

const GMAIL_SCOPE: &str =
    "https://mail.google.com/ openid email https://www.googleapis.com/auth/gmail.settings.basic";
const GMAIL_API: &str = "/gmail/v1/users/me";
fn gmail_config(url: &str, scope: &str) -> Value {
    json!({"provider":"imap","google":true,"email":"me@gmail.com","username":"me@gmail.com",
           "imapHost":"imap.gmail.com","imapPort":993,
           "oauth":{"accessToken":"live","refreshToken":"r1",
                    "expiresAt":chrono::Utc::now().timestamp() + 3600,"scope":scope},
           "testEnv":{"gmail":format!("{url}{GMAIL_API}")}})
}
/// A Gmail settings API holding `filters`; it answers like Google does.
fn gmail_server(filters: Arc<Mutex<Vec<Value>>>) -> (String, Arc<Mutex<Vec<Request>>>) {
    http(move |req| {
        let (method, path, _, body) = parts(req);
        let Some(rest) = path.strip_prefix(GMAIL_API) else {
            return (404, "{}".into());
        };
        let mut fs = filters.lock().unwrap();
        let missing = || (404, json!({"error":{"code":404,"status":"NOT_FOUND"}}).to_string());
        match (method.as_str(), rest) {
            ("GET", "/labels") => (
                200,
                json!({"labels":[{"id":"INBOX","name":"INBOX"},{"id":"Label_1","name":"Receipts"}]})
                    .to_string(),
            ),
            ("GET", "/settings/filters") if fs.is_empty() => (200, "{}".into()),
            ("GET", "/settings/filters") => (200, json!({"filter": *fs}).to_string()),
            ("POST", "/settings/filters") => {
                let mut f = body;
                f["id"] = json!(format!("new{}", fs.len()));
                fs.push(f.clone());
                (200, f.to_string())
            }
            (m, p) if p.starts_with("/settings/filters/") => {
                let id = &p["/settings/filters/".len()..];
                let Some(i) = fs.iter().position(|f| f["id"] == id) else {
                    return missing();
                };
                if m == "DELETE" {
                    fs.remove(i);
                    (200, String::new())
                } else {
                    (200, fs[i].to_string())
                }
            }
            _ => (400, "{}".into()),
        }
    })
}
#[test]
fn gmail_filters_without_the_filters_scope_ask_for_consent() {
    let filters = Arc::new(Mutex::new(vec![]));
    let (url, log) = gmail_server(filters);
    let config = gmail_config(&url, "https://mail.google.com/ openid email");
    let err = request(config.clone(), json!({"kind":"list"})).unwrap_err();
    assert_eq!(err.to_string(), crate::server_rules::CONSENT);
    assert!(oauth::is_consent_required(err.as_ref()));
    let reply = request(
        config,
        json!({"kind":"create","patch":{"criteria":{"from":"a@x.test"},"action":{"removeLabelIds":["UNREAD"]}}}),
    )
    .unwrap();
    assert_eq!(reply["notApplied"], true, "{reply}");
    assert_eq!(reply["needsConsent"], true, "{reply}");
    assert!(log.lock().unwrap().is_empty(), "nothing reaches Gmail without the scope");
}
#[test]
fn gmail_insufficient_scope_reply_asks_for_consent() {
    let (url, _log) = http(|_| {
        (
            403,
            json!({"error":{"code":403,"status":"PERMISSION_DENIED",
                "message":"Request had insufficient authentication scopes.",
                "details":[{"reason":"ACCESS_TOKEN_SCOPE_INSUFFICIENT"}]}})
            .to_string(),
        )
    });
    let err = request(gmail_config(&url, GMAIL_SCOPE), json!({"kind":"list"})).unwrap_err();
    assert!(oauth::is_consent_required(err.as_ref()), "{err}");
}
#[test]
fn gmail_filters_list_create_update_and_delete() {
    let f1 = json!({"id":"f1","criteria":{"from":"a@x.test","size":10,"sizeComparison":"larger"},
        "action":{"addLabelIds":["Label_1"]}});
    let filters = Arc::new(Mutex::new(vec![f1.clone()]));
    let (url, log) = gmail_server(filters.clone());
    let config = gmail_config(&url, GMAIL_SCOPE);

    let listed = request(config.clone(), json!({"kind":"list"})).unwrap();
    assert_eq!(listed["rules"], json!([f1]));
    assert_eq!(listed["capabilities"]["gmail"], true);
    assert_eq!(listed["capabilities"]["toggle"], false);
    assert_eq!(listed["capabilities"]["reorder"], false);
    assert_eq!(listed["capabilities"]["labels"]["Label_1"], "Receipts");
    assert!(log.lock().unwrap().iter().all(|r| r.headers.contains("Bearer live")));

    // Create sends only the criteria and the action.
    let created = request(
        config.clone(),
        json!({"kind":"create","patch":{"id":"ignored","criteria":{"subject":"Invoice"},
            "action":{"removeLabelIds":["UNREAD"]}}}),
    )
    .unwrap();
    assert_eq!(created["created"], true, "{created}");
    assert_eq!(created["createdId"], "new1");
    let post = log.lock().unwrap().iter().find(|r| r.method == "POST").cloned().unwrap();
    assert_eq!(
        parts(&post).3,
        json!({"criteria":{"subject":"Invoice"},"action":{"removeLabelIds":["UNREAD"]}})
    );

    // Update: Gmail has no update, so the new filter is made before the old one goes.
    log.lock().unwrap().clear();
    let updated = request(
        config.clone(),
        json!({"kind":"update","before":f1,"patch":{"criteria":{"from":"b@x.test","size":10,"sizeComparison":"larger"}}}),
    )
    .unwrap();
    assert!(updated["rules"].is_array(), "{updated}");
    let writes: Vec<(String, String)> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method != "GET")
        .map(|r| (r.method.clone(), parts(r).1))
        .collect();
    assert_eq!(
        writes,
        [
            ("POST".to_owned(), format!("{GMAIL_API}/settings/filters")),
            ("DELETE".to_owned(), format!("{GMAIL_API}/settings/filters/f1")),
        ]
    );
    let now = filters.lock().unwrap().clone();
    assert!(!now.iter().any(|f| f["id"] == "f1"));
    let replaced = now.iter().find(|f| f["criteria"]["from"] == "b@x.test").unwrap().clone();
    assert_eq!(replaced["action"], json!({"addLabelIds":["Label_1"]}), "the action is kept");

    // A filter changed elsewhere is not overwritten.
    let stale = json!({"id":replaced["id"],"criteria":{"from":"old@x.test"},"action":{}});
    let conflict = request(
        config.clone(),
        json!({"kind":"update","before":stale,"patch":{"criteria":{"from":"c@x.test"}}}),
    )
    .unwrap();
    assert_eq!(conflict["conflict"], true, "{conflict}");

    // Delete, then reorder and toggle are refused before any write.
    let deleted = request(config.clone(), json!({"kind":"delete","before":replaced})).unwrap();
    assert!(deleted["rules"].as_array().unwrap().iter().all(|f| f["criteria"]["from"] != "b@x.test"));
    for change in [
        json!({"kind":"reorder","before":now[0],"sequence":1}),
        json!({"kind":"toggle","enabled":false,"before":now[0]}),
    ] {
        let before = filters.lock().unwrap().clone();
        let reply = request(config.clone(), change).unwrap();
        assert_eq!(reply["notApplied"], true, "{reply}");
        assert_eq!(*filters.lock().unwrap(), before);
    }
}
#[test]
fn gmail_update_that_keeps_the_old_filter_reports_both_filters() {
    let f1 = json!({"id":"f1","criteria":{"from":"a@x.test"},"action":{"addLabelIds":["Label_1"]}});
    let filters = Arc::new(Mutex::new(vec![f1.clone()]));
    let held = filters.clone();
    // Gmail makes the new filter, then fails to delete the old one.
    let (url, _log) = http(move |req| {
        let (method, path, _, body) = parts(req);
        let Some(rest) = path.strip_prefix(GMAIL_API) else {
            return (404, "{}".into());
        };
        let mut fs = held.lock().unwrap();
        match (method.as_str(), rest) {
            ("GET", "/labels") => (200, json!({"labels":[{"id":"Label_1","name":"Receipts"}]}).to_string()),
            ("GET", "/settings/filters") => (200, json!({"filter": *fs}).to_string()),
            ("POST", "/settings/filters") => {
                let mut f = body;
                f["id"] = json!("new1");
                fs.push(f.clone());
                (200, f.to_string())
            }
            ("GET", p) if p.starts_with("/settings/filters/") => {
                let id = &p["/settings/filters/".len()..];
                match fs.iter().find(|f| f["id"] == id) {
                    Some(f) => (200, f.to_string()),
                    None => (404, json!({"error":{"code":404}}).to_string()),
                }
            }
            ("DELETE", _) => (500, json!({"error":{"code":500,"status":"INTERNAL"}}).to_string()),
            _ => (400, "{}".into()),
        }
    });
    let reply = request(
        gmail_config(&url, GMAIL_SCOPE),
        json!({"kind":"update","before":f1,"patch":{"criteria":{"from":"b@x.test"}}}),
    )
    .unwrap();
    assert_eq!(reply["oldFilterKept"], true, "{reply}");
    assert_eq!(reply["createdId"], "new1", "{reply}");
    assert!(reply["deleteError"].as_str().unwrap().contains("500"), "{reply}");
    assert!(reply.get("outcomeUnknown").is_none() && reply.get("error").is_none(), "{reply}");
    let ids: Vec<&str> = reply["rules"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|r| r["id"].as_str())
        .collect();
    assert_eq!(ids, ["f1", "new1"], "the reload shows both filters");
    assert_eq!(filters.lock().unwrap().len(), 2);
}
#[test]
fn gmail_app_password_accounts_report_unsupported() {
    let reply = request(
        json!({"provider":"imap","email":"me@gmail.com","username":"me@gmail.com","password":"x",
               "imapHost":"imap.gmail.com","imapPort":993}),
        json!({"kind":"list"}),
    )
    .unwrap();
    assert_eq!(reply, json!({"unsupported":true,"reason":"gmail-app-password"}));
}

#[test]
fn sweep_server_rules_map_and_link_for_graph_gmail_proton_and_managesieve() {
    use crate::server_rules::{linked, to_local};
    use crate::store::Account;
    use crate::workspace::sweep::build_server_sweep_change;

    // 1. Microsoft Graph (Outlook): "Move all ... and any future messages" -> messageRules POST.
    let created_graph = Arc::new(Mutex::new(Vec::<Value>::new()));
    let cg = created_graph.clone();
    let (graph_url, graph_log) = http(move |req| {
        if req.path == "/token" {
            return review_token();
        }
        let mut list = cg.lock().unwrap();
        if req.method == "POST" && req.path.ends_with("/messageRules") {
            let mut body: Value = serde_json::from_str(&req.body).unwrap();
            body["id"] = json!(format!("gr-{}", list.len() + 1));
            list.push(body.clone());
            return (201, body.to_string());
        }
        (200, json!({"value": *list}).to_string())
    });
    let outlook_acct = Account {
        id: "ms".into(),
        email: "me@outlook.com".into(),
        provider: "outlook".into(),
        folders: vec![
            ("inbox-id".into(), "Inbox".into(), "inbox".into(), false),
            ("trash-id".into(), "Deleted Items".into(), "trash".into(), false),
            ("arch-id".into(), "Archive".into(), "archive".into(), false),
        ],
        ..Default::default()
    };
    let (ch_trash, act1) = build_server_sweep_change(
        &outlook_acct,
        "news@shop.test",
        "trash-id",
        "Deleted Items",
        "trash",
        None,
    )
    .unwrap();
    assert!(!act1);
    let res = request(outlook(&graph_url, &graph_url), ch_trash).unwrap();
    assert_eq!(res["created"], true);
    assert_eq!(res["rules"][0]["displayName"], "Sweep: news@shop.test");
    assert_eq!(res["rules"][0]["actions"]["delete"], true);
    assert!(graph_log
        .lock()
        .unwrap()
        .iter()
        .any(|r| r.method == "POST" && r.path.ends_with("/messageRules")));
    // Verify Graph Sweep rule round-trips cleanly through to_local & linked.
    let g_folders = vec![
        to_local::Folder { id: "inbox-id".into(), name: "Inbox".into(), role: "inbox".into(), parent_id: Some(String::new()) },
        to_local::Folder { id: "trash-id".into(), name: "Deleted Items".into(), role: "trash".into(), parent_id: Some(String::new()) },
        to_local::Folder { id: "arch-id".into(), name: "Archive".into(), role: "archive".into(), parent_id: Some(String::new()) },
    ];
    let g_cx = to_local::Context { account: "ms", imap: false, outlook: true, folders: &g_folders, labels: &Value::Null };
    let copies = to_local::map(&res["rules"][0], "Sweep: news@shop.test", &g_cx);
    assert_eq!(copies.len(), 1);
    assert_eq!(copies[0].fit, to_local::Fit::Full);
    assert!(linked::linked(&copies[0].rule));
    assert!(linked::flags("ms", &[copies[0].rule.clone()], &linked::listed(res["rules"].as_array().unwrap())).is_empty());

    // Archive destination uses moveToFolder on Graph.
    let (ch_arch, _) = build_server_sweep_change(
        &outlook_acct,
        "digest@shop.test",
        "arch-id",
        "Archive",
        "archive",
        Some(&res),
    )
    .unwrap();
    let res2 = request(outlook(&graph_url, &graph_url), ch_arch).unwrap();
    assert_eq!(res2["rules"][1]["actions"]["moveToFolder"], "arch-id");
    assert_eq!(res2["rules"][1]["sequence"], 2);

    // 2. Gmail: uses existing GMAIL_FILTERS_SCOPE, never adds any new OAuth scope.
    let gmail_filters = Arc::new(Mutex::new(Vec::<Value>::new()));
    let gf = gmail_filters.clone();
    let (gmail_url, gmail_log) = http(move |req| {
        let (method, path, _, body) = parts(req);
        let Some(rest) = path.strip_prefix(GMAIL_API) else {
            return (404, "{}".into());
        };
        let mut list = gf.lock().unwrap();
        match (method.as_str(), rest) {
            ("GET", "/labels") => (
                200,
                json!({"labels":[{"id":"Label_7","name":"Newsletters"}]}).to_string(),
            ),
            ("GET", "/settings/filters") => (200, json!({"filter": *list}).to_string()),
            ("POST", "/settings/filters") => {
                let mut f = body;
                f["id"] = json!(format!("gf-{}", list.len() + 1));
                list.push(f.clone());
                (200, f.to_string())
            }
            _ => (400, "{}".into()),
        }
    });
    let gmail_acct = Account {
        id: "gm".into(),
        email: "me@gmail.com".into(),
        provider: "imap".into(),
        google: true,
        gmail: true,
        folders: vec![
            ("INBOX".into(), "Inbox".into(), "inbox".into(), false),
            ("[Gmail]/Trash".into(), "Trash".into(), "trash".into(), false),
            ("[Gmail]/All Mail".into(), "All Mail".into(), "all".into(), false),
            ("Newsletters".into(), "Newsletters".into(), "".into(), false),
        ],
        ..Default::default()
    };
    let gm_cache = json!({"capabilities":{"gmail":true,"labels":{"Label_7":"Newsletters"}}});
    let (gm_ch, _) = build_server_sweep_change(
        &gmail_acct,
        "promo@store.test",
        "Newsletters",
        "Newsletters",
        "",
        Some(&gm_cache),
    )
    .unwrap();
    // Without GMAIL_FILTERS_SCOPE, existing consent flow asks to reconnect (no write sent).
    let no_scope = request(gmail_config(&gmail_url, "https://mail.google.com/"), gm_ch.clone()).unwrap();
    assert_eq!(no_scope["needsConsent"], true, "{no_scope}");
    assert_eq!(no_scope["notApplied"], true, "{no_scope}");
    assert!(gmail_log.lock().unwrap().is_empty());

    // With existing GMAIL_FILTERS_SCOPE, filter is created and links cleanly.
    let gm_res = request(gmail_config(&gmail_url, GMAIL_SCOPE), gm_ch).unwrap();
    assert_eq!(gm_res["created"], true);
    assert_eq!(gm_res["rules"][0]["criteria"]["from"], "promo@store.test");
    assert_eq!(gm_res["rules"][0]["action"]["addLabelIds"], json!(["Label_7"]));
    assert_eq!(gm_res["rules"][0]["action"]["removeLabelIds"], json!(["INBOX"]));
    let gm_folders = vec![
        to_local::Folder { id: "INBOX".into(), name: "Inbox".into(), role: "inbox".into(), parent_id: None },
        to_local::Folder { id: "[Gmail]/Trash".into(), name: "Trash".into(), role: "trash".into(), parent_id: None },
        to_local::Folder { id: "[Gmail]/All Mail".into(), name: "All Mail".into(), role: "all".into(), parent_id: None },
        to_local::Folder { id: "Newsletters".into(), name: "Newsletters".into(), role: "".into(), parent_id: None },
    ];
    let gm_cx = to_local::Context {
        account: "gm",
        imap: true,
        outlook: false,
        folders: &gm_folders,
        labels: &gm_res["capabilities"]["labels"],
    };
    let gm_copies = to_local::map(&gm_res["rules"][0], "Sweep: promo@store.test", &gm_cx);
    assert_eq!(gm_copies[0].fit, to_local::Fit::Full);
    assert!(linked::flags("gm", &[gm_copies[0].rule.clone()], &linked::listed(gm_res["rules"].as_array().unwrap())).is_empty());

    // 3. Proton native: validated via PUT /mail/v4/filters/check then POST /mail/v4/filters.
    let proton_filters = Arc::new(Mutex::new(Vec::<Value>::new()));
    let pf = proton_filters.clone();
    let (proton_url, proton_log) = http(move |req| {
        let mut list = pf.lock().unwrap();
        match (req.method.as_str(), req.path.as_str()) {
            ("GET", "/core/v4/users") => (200, json!({"Code":1000,"User":{"Subscribed":1}}).to_string()),
            ("PUT", "/mail/v4/filters/check") => {
                let body: Value = serde_json::from_str(&req.body).unwrap();
                let script = body["Sieve"].as_str().unwrap_or("");
                assert!(crate::server_rules::Script::parse(script).is_ok(), "invalid Sieve: {script}");
                (200, json!({"Code":1000}).to_string())
            }
            ("POST", "/mail/v4/filters") => {
                let mut f: Value = serde_json::from_str(&req.body).unwrap();
                f["ID"] = json!(format!("pf-{}", list.len() + 1));
                f["Priority"] = json!(list.len() + 1);
                list.push(f.clone());
                (200, json!({"Code":1000,"Filter":f}).to_string())
            }
            ("GET", "/mail/v4/filters") => (200, json!({"Code":1000,"Filters":*list}).to_string()),
            _ => (200, json!({"Code":1000}).to_string()),
        }
    });
    let proton_acct = Account {
        id: "pr".into(),
        email: "me@proton.me".into(),
        provider: "proton-native".into(),
        folders: vec![
            ("0".into(), "Inbox".into(), "inbox".into(), false),
            ("3".into(), "Trash".into(), "trash".into(), false),
            ("6".into(), "Archive".into(), "archive".into(), false),
            ("fld-1".into(), "Receipts".into(), "".into(), false),
        ],
        ..Default::default()
    };
    let (pr_ch, _) = build_server_sweep_change(
        &proton_acct,
        "alerts@bank.test",
        "3",
        "Trash",
        "trash",
        None,
    )
    .unwrap();
    let pr_res = request(
        json!({"provider":"proton-native","testEnv":{"proton":proton_url},"oauth":{"uid":"mock","accessToken":"test"}}),
        pr_ch,
    )
    .unwrap();
    assert_eq!(pr_res["created"], true);
    let plog = proton_log.lock().unwrap();
    assert!(plog.iter().any(|r| r.method == "PUT" && r.path == "/mail/v4/filters/check"));
    assert!(plog.iter().any(|r| r.method == "POST" && r.path == "/mail/v4/filters"));
    let pr_folders = vec![
        to_local::Folder { id: "0".into(), name: "Inbox".into(), role: "inbox".into(), parent_id: None },
        to_local::Folder { id: "3".into(), name: "Trash".into(), role: "trash".into(), parent_id: None },
        to_local::Folder { id: "6".into(), name: "Archive".into(), role: "archive".into(), parent_id: None },
    ];
    let pr_cx = to_local::Context { account: "pr", imap: false, outlook: false, folders: &pr_folders, labels: &Value::Null };
    let pr_copies = to_local::map(&pr_res["rules"][0], "Sweep: alerts@bank.test", &pr_cx);
    assert_eq!(pr_copies.len(), 1);
    assert_eq!(pr_copies[0].fit, to_local::Fit::Full, "Proton fileinto trash must copy cleanly: {:?}", pr_copies[0].gaps);
    assert!(linked::flags("pr", &[pr_copies[0].rule.clone()], &linked::listed(pr_res["rules"].as_array().unwrap())).is_empty());

    // 4. IMAP ManageSieve: appends to an active script via PUTSCRIPT after CHECKSCRIPT.
    let cert = cert();
    let stored_script = Arc::new(Mutex::new(
        "require [\"fileinto\"];\r\nif header :is \"Subject\" \"old\" { fileinto \"Archive\"; }\r\n".to_owned(),
    ));
    let ss = stored_script.clone();
    let ms_cmds = Arc::new(Mutex::new(Vec::<String>::new()));
    let mc = ms_cmds.clone();
    let port = serve(cert.server.clone(), false, move |mut c| {
        c.say("\"STARTTLS\"");
        c.say("OK");
        if !c.line().unwrap_or_default().starts_with("STARTTLS") {
            return;
        }
        c.say("OK");
        c.secure();
        c.say("\"SASL\" \"PLAIN\"");
        c.say("\"VERSION\" \"1.0\"");
        c.say("\"SIEVE\" \"fileinto imap4flags\"");
        c.say("OK");
        while let Some(line) = c.line() {
            mc.lock().unwrap().push(line.clone());
            match line.split_whitespace().next().unwrap_or("") {
                "AUTHENTICATE" => c.say("OK"),
                "LISTSCRIPTS" => {
                    c.say("\"main\" ACTIVE");
                    c.say("OK");
                }
                "GETSCRIPT" => {
                    let s = ss.lock().unwrap().clone();
                    c.say(&format!("{{{}}}", s.len()));
                    c.say(&s);
                    c.say("OK");
                }
                "CHECKSCRIPT" => {
                    let len: usize = line
                        .rsplit_once('{')
                        .and_then(|(_, rest)| rest.trim().trim_end_matches("+}").parse().ok())
                        .unwrap_or(0);
                    let _ = c.read_exact(len);
                    let _ = c.line();
                    c.say("OK");
                }
                "PUTSCRIPT" => {
                    let len: usize = line
                        .rsplit_once('{')
                        .and_then(|(_, rest)| rest.trim().trim_end_matches("+}").parse().ok())
                        .unwrap_or(0);
                    let buf = c.read_exact(len);
                    let _ = c.line();
                    *ss.lock().unwrap() = String::from_utf8(buf).unwrap();
                    c.say("OK");
                }
                _ => break,
            }
        }
    });
    let mut sieve_cfg = proton(&cert, port, port);
    sieve_cfg["provider"] = json!("imap");
    sieve_cfg["testPinnedTls"] = json!(true);
    sieve_cfg["testEnv"] = json!({"sievePort": port});
    let sieve_acct = Account {
        id: "im".into(),
        email: "me@fastmail.test".into(),
        provider: "imap".into(),
        folders: vec![
            ("INBOX".into(), "Inbox".into(), "inbox".into(), false),
            ("Trash".into(), "Trash".into(), "trash".into(), false),
            ("Archive".into(), "Archive".into(), "archive".into(), false),
        ],
        ..Default::default()
    };
    let active_cache = json!({
        "capabilities": {"sieve": "fileinto imap4flags", "singleActive": true},
        "rules": [{"id": "main", "enabled": true, "script": stored_script.lock().unwrap().clone(), "structured": true}]
    });
    let (sv_ch, act_after) = build_server_sweep_change(
        &sieve_acct,
        "deals@vendor.test",
        "Trash",
        "Trash",
        "trash",
        Some(&active_cache),
    )
    .unwrap();
    assert!(!act_after, "appending to an active script should not re-activate");
    let sv_res = request(sieve_cfg, sv_ch).unwrap();
    let final_script = sv_res["rules"][0]["script"].as_str().unwrap();
    assert!(final_script.contains("deals@vendor.test"), "{final_script}");
    assert!(final_script.contains("fileinto \"Trash\""), "{final_script}");
    assert!(ms_cmds.lock().unwrap().iter().any(|l| l.starts_with("PUTSCRIPT")));
}

type SieveScripts = Arc<Mutex<Vec<(String, String, bool)>>>;

/// A mail account whose server keeps `first` as its scripts (name, text,
/// whether it runs). `activates` is whether it does what it is asked to.
fn sieve_account(first: &[(&str, &str, bool)], activates: bool) -> (Cert, SieveScripts, Value) {
    let cert = cert();
    let scripts: SieveScripts = Arc::new(Mutex::new(first.iter().map(|(n, s, on)| (n.to_string(), s.to_string(), *on)).collect()));
    let state = scripts.clone();
    let port = serve(cert.server.clone(), false, move |mut c| {
        c.say("\"STARTTLS\"");
        c.say("OK");
        if !c.line().unwrap_or_default().starts_with("STARTTLS") { return; }
        c.say("OK");
        c.secure();
        c.say("\"SASL\" \"PLAIN\"");
        c.say("\"VERSION\" \"1.0\"");
        c.say("\"SIEVE\" \"fileinto imap4flags\"");
        c.say("OK");
        while let Some(line) = c.line() {
            let name = line.split('"').nth(1).unwrap_or("").to_owned();
            let len = || line.rsplit_once('{').and_then(|(_, r)| r.trim().trim_end_matches("+}").parse::<usize>().ok()).unwrap_or(0);
            match line.split_whitespace().next().unwrap_or("") {
                "AUTHENTICATE" | "HAVESPACE" => c.say("OK"),
                "LISTSCRIPTS" => {
                    for (n, _, on) in state.lock().unwrap().iter() {
                        c.say(&format!("\"{n}\"{}", if *on { " ACTIVE" } else { "" }));
                    }
                    c.say("OK");
                }
                "GETSCRIPT" => {
                    let s = state.lock().unwrap().iter().find(|s| s.0 == name).map(|s| s.1.clone()).unwrap_or_default();
                    c.say(&format!("{{{}}}", s.len()));
                    c.say(&s);
                    c.say("OK");
                }
                "CHECKSCRIPT" => { let n = len(); let _ = c.read_exact(n); let _ = c.line(); c.say("OK"); }
                "PUTSCRIPT" => {
                    let n = len();
                    let buf = String::from_utf8(c.read_exact(n)).unwrap();
                    let _ = c.line();
                    let mut state = state.lock().unwrap();
                    match state.iter_mut().find(|s| s.0 == name) {
                        Some(s) => s.1 = buf,
                        None => state.push((name, buf, false)),
                    }
                    c.say("OK");
                }
                "SETACTIVE" => {
                    if activates {
                        for s in state.lock().unwrap().iter_mut() { s.2 = s.0 == name; }
                    }
                    c.say("OK");
                }
                "DELETESCRIPT" => {
                    state.lock().unwrap().retain(|s| s.0 != name);
                    c.say("OK");
                }
                _ => break,
            }
        }
    });
    let mut cfg = proton(&cert, port, port);
    cfg["id"] = json!("im");
    cfg["provider"] = json!("imap");
    cfg["testPinnedTls"] = json!(true);
    cfg["testEnv"] = json!({"sievePort": port});
    cfg["folders"] = json!([{"id":"INBOX","name":"Inbox","role":"inbox"},{"id":"Trash","name":"Trash","role":"trash"}]);
    (cert, scripts, cfg)
}

#[test]
fn server_sweep_refuses_a_look_alike_sender_on_every_provider() {
    use crate::workspace::sweep::build_server_sweep_change;
    let account = |provider: &str, google: bool| crate::store::Account { id: "a".into(), provider: provider.into(), google, ..Default::default() };
    for acct in [account("outlook", false), account("imap", true), account("proton-native", false), account("imap", false)] {
        for sender in ["\u{212A}ate@example.com", "k\u{200B}ate@example.com", "\u{3000}kate@example.com"] {
            assert!(build_server_sweep_change(&acct, sender, "Trash", "Trash", "trash", None).is_err(), "{} {sender:?}", acct.provider);
        }
        let (change, _) = build_server_sweep_change(&acct, " Kate@Example.com ", "Trash", "Trash", "trash", None).unwrap();
        assert!(change.to_string().contains("kate@example.com"), "{}", acct.provider);
    }
    assert!(crate::workspace::sweep::sieve_sweep_change("\u{212A}ate@example.com", "Trash", None).is_err());
}

/// Runs the server Sweep of d@v.test's mail to Trash as the dialog asks for it
/// when it has no list of the server's rules.
fn sieve_sweep(store: &crate::store::Store, cfg: &Value) -> crate::Result<Value> {
    let acct = crate::store::Account { id: "im".into(), provider: "imap".into(), ..Default::default() };
    let (change, activate) = crate::workspace::sweep::build_server_sweep_change(&acct, "d@v.test", "Trash", "Trash", "trash", None).unwrap();
    store.save_config("im", cfg).unwrap();
    crate::jobs::execute(store, "im", json!({"op":"sweep-server","account":"im","change":change,"activateAfterCreate":activate,
        "body":{"folder":"INBOX","destination":"Trash","sender":"d@v.test","scope":"All messages","always":false}}))
}

#[test]
fn review_sieve_sweep_without_a_loaded_list_never_claims_a_rule_that_is_off() {
    let (_cert, scripts, cfg) = sieve_account(&[("main", "keep;\r\n", true)], true);
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    let res = sieve_sweep(&store, &cfg);
    let now = scripts.lock().unwrap().clone();
    let running = now.iter().any(|(_, body, on)| *on && body.contains("d@v.test"));
    let claims = res.as_ref().is_ok_and(|v| v["ok"] == true);
    assert!(!claims || running);
}

fn sieve_mail(store: &crate::store::Store, cfg: &Value) {
    store.save_config("im", cfg).unwrap();
    store.ingest("im", "m", json!({"folder":"INBOX","subject":"x","receivedDateTime":"2026-12-01T00:00:00Z",
        "from":{"emailAddress":{"name":"D","address":"d@v.test"}}}), &[]).unwrap();
}

/// The Sweep joins the script the server runs, and one Undo takes both the
/// mail and the rule back, leaving that script as it was.
#[test]
fn undoing_a_server_sweep_takes_the_server_rule_back_too() {
    for (first, left) in [(vec![("main", "keep;\r\n", true)], 1), (vec![], 0)] {
        let (_cert, scripts, cfg) = sieve_account(&first, true);
        let tmp = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(tmp.path()).unwrap();
        sieve_mail(&store, &cfg);
        let res = sieve_sweep(&store, &cfg).unwrap();
        assert_eq!((&res["ok"], &res["undoable"], &res["count"]), (&json!(true), &json!(true), &json!(1)));
        assert!(scripts.lock().unwrap().iter().any(|(_, body, on)| *on && body.contains("d@v.test")));
        assert_eq!(store.record("im", "Mail", "m").unwrap()["folder"], "Trash");
        let undone = crate::jobs::execute(&store, "im", json!({"op":"undo-mail"})).unwrap();
        assert_eq!(store.record("im", "Mail", "m").unwrap()["folder"], "INBOX");
        let undone = crate::jobs::execute(&store, "im", json!({"op":"undo-server-rule","change":undone["serverUndo"]})).unwrap();
        assert_eq!(undone["ok"], true);
        let now = scripts.lock().unwrap().clone();
        assert_eq!(now.len(), left);
        assert!(now.iter().all(|(_, body, on)| *on && body.trim() == "keep;"));
    }
}

/// A server that takes the rule but doesn't turn it on: said as it is, and no
/// mail is moved on the strength of it.
#[test]
fn a_server_sweep_that_is_not_on_moves_nothing_and_says_so() {
    let (_cert, _scripts, cfg) = sieve_account(&[], false);
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    sieve_mail(&store, &cfg);
    let res = sieve_sweep(&store, &cfg).unwrap();
    assert_eq!(res["ok"], false);
    assert!(val(&res, "/detail").contains("isn't on"));
    assert_eq!(store.record("im", "Mail", "m").unwrap()["folder"], "INBOX");
    assert!(store.undo_mail("im").is_err());
}

/// When the script was changed since, Undo leaves the server alone and says
/// that the rule stays.
#[test]
fn undo_says_when_the_server_rule_stays() {
    let (_cert, scripts, cfg) = sieve_account(&[("main", "keep;\r\n", true)], true);
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    sieve_mail(&store, &cfg);
    sieve_sweep(&store, &cfg).unwrap();
    scripts.lock().unwrap()[0].1.push_str("# mine\r\n");
    let undone = crate::jobs::execute(&store, "im", json!({"op":"undo-mail"})).unwrap();
    let undone = crate::jobs::execute(&store, "im", json!({"op":"undo-server-rule","change":undone["serverUndo"]})).unwrap();
    assert_eq!(undone["ok"], false);
    assert!(val(&undone, "/note").contains("stays on"));
    assert!(scripts.lock().unwrap()[0].1.contains("# mine"));
}
