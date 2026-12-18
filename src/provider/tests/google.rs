use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[test]
fn browser_exchange_ignores_wrong_state_and_binds_pkce() {
    static EXPECTED: Mutex<Option<(String, String)>> = Mutex::new(None);
    static CALLBACK: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
    fn browser(url: &str) -> Result<()> {
        let (endpoint, query) = url.split_once('?').unwrap();
        assert_eq!(endpoint, "https://accounts.google.com/o/oauth2/v2/auth");
        let p: HashMap<_, _> = oauth::query(query).into_iter().collect();
        for (key, value) in [
            ("client_id", "fixture-id"),
            ("response_type", "code"),
            ("scope", "https://mail.google.com/ openid email"),
            ("access_type", "offline"),
            ("prompt", "consent"),
            ("code_challenge_method", "S256"),
            ("login_hint", "hint@example.test"),
        ] {
            assert_eq!(p[key], value);
        }
        assert!(p["state"].len() >= 22);
        let redirect = &p["redirect_uri"];
        assert!(
            redirect
                .strip_prefix("http://127.0.0.1:")
                .unwrap()
                .parse::<u16>()
                .unwrap()
                > 0
        );
        *EXPECTED.lock().unwrap() = Some((redirect.clone(), p["code_challenge"].clone()));
        // Hold the slot before spawning. The callback may finish before
        // spawn returns its handle to this browser-launch thread.
        let mut slot = CALLBACK.lock().unwrap();
        *slot = Some(std::thread::spawn(move || {
            let agent = net::http(5, false);
            let url = &p["redirect_uri"];
            let wrong = agent
                .get(&format!("{url}/?state=wrong&code=stale"))
                .call()
                .unwrap();
            assert_eq!(wrong.status(), 404);
            let mut response = agent
                .get(&format!("{url}/?state={}&code=valid", p["state"]))
                .call()
                .unwrap();
            assert_eq!(response.status(), 200);
            assert!(response.headers().contains_key("content-security-policy"));
            let body = response.body_mut().read_to_string().unwrap();
            assert!(body.contains("Google password") && !body.contains("Microsoft"));
        }));
        Ok(())
    }
    let (url, log) = http(|_| {
        (200, json!({"access_token":"access","refresh_token":"refresh",
        "id_token":jwt(json!({"iss":"accounts.google.com","aud":"fixture-id","email":"user@example.test","email_verified":true}))}).to_string())
    });
    let env = Env {
        browser,
        ..test_env(&url)
    };
    let grant = crate::provider::google::authorize(&env, "hint@example.test", || false).unwrap();
    let c = crate::provider::google::sign_in(&env, grant).unwrap();
    CALLBACK.lock().unwrap().take().unwrap().join().unwrap();
    assert_eq!(c["username"], "user@example.test");
    assert_eq!(c["oauth"]["refreshToken"], "refresh");
    assert_eq!(c["imapHost"], "imap.gmail.com");
    assert_eq!(c["smtpHost"], "smtp.gmail.com");
    assert!(c.get("password").is_none());
    let req = &log.lock().unwrap()[0];
    assert_eq!(req.path, "/token");
    let f: HashMap<_, _> = oauth::query(&req.body).into_iter().collect();
    assert_eq!(f["grant_type"], "authorization_code");
    assert_eq!(f["code"], "valid");
    assert_eq!(f["client_secret"], "fixture-secret");
    let challenge = base64::engine::general_purpose::URL_SAFE_NO_PAD
        .encode(Sha256::digest(f["code_verifier"].as_bytes()));
    assert_eq!(
        EXPECTED.lock().unwrap().take(),
        Some((f["redirect_uri"].clone(), challenge))
    );
}

fn account(cert: &Cert, port: u16, url: &str) -> Value {
    json!({"provider":"imap","google":true,"username":"user@example.test","email":"user@example.test",
        "testEnv":{"authority":url},"testPinnedTls":true,"certificate":cert.pem,
        "imapHost":"127.0.0.1","imapPort":port,"imapTls":"STARTTLS",
        "smtpHost":"127.0.0.1","smtpPort":port,"smtpTls":"STARTTLS",
        "oauth":{"accessToken":"old","refreshToken":"refresh","expiresAt":chrono::Utc::now().timestamp()+3600}})
}

fn encoded(token: &str) -> String {
    let response = base64::engine::general_purpose::STANDARD.encode(format!(
        "user=user@example.test\x01auth=Bearer {token}\x01\x01"
    ));
    format!("XOAUTH2 {response}")
}

#[test]
fn imap_retries_rejected_xoauth2_and_persists_refresh() {
    let cert = cert();
    let (url, log) = http(|_| (200, r#"{"access_token":"fresh","expires_in":3600}"#.into()));
    let state = Arc::new(Mutex::new(ImapState::default()));
    let port = imap(cert.server.clone(), state.clone());
    let config = account(&cert, port, &url);
    let (events, result) = run_with(json!({"op":"queue","config":config}), &[Value::Null]);
    result.unwrap();
    assert_eq!(
        state.lock().unwrap().xoauth,
        [encoded("old"), encoded("fresh")]
    );
    assert_eq!(events[0]["credentials"]["oauth"]["refreshToken"], "refresh");
    assert_eq!(events[0]["credentials"]["oauth"]["accessToken"], "fresh");
    assert_eq!(events[1]["ready"], true);
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert!(log[0].body.contains("grant_type=refresh_token"));
    assert!(log[0].body.contains("refresh_token=refresh"));
}

#[test]
fn smtp_refreshes_before_xoauth2_and_submits_over_tls() {
    let cert = cert();
    let (url, log) = http(|_| {
        (
            200,
            r#"{"access_token":"fresh","refresh_token":"rotated"}"#.into(),
        )
    });
    let state = Arc::new(Mutex::new(SmtpState::default()));
    let port = smtp(cert.server.clone(), state.clone());
    let mut config = account(&cert, port, &url);
    config["oauth"]["expiresAt"] = json!(0);
    let (events, result) = run_with(
        json!({"op":"send","config":config,
        "body":{"to":"friend@example.test","subject":"Test","body":"fixture"}}),
        &[],
    );
    result.unwrap();
    let s = state.lock().unwrap();
    assert_eq!(s.login_tls, Some(true));
    assert_eq!(s.auth, format!("AUTH {}", encoded("fresh")));
    assert!(!s.message.is_empty());
    assert_eq!(events[0]["credentials"]["oauth"]["refreshToken"], "rotated");
    assert_eq!(events[1]["ok"], true);
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[test]
fn invalid_grant_requires_sign_in() {
    let (url, _) = http(|_| (400, r#"{"error":"invalid_grant"}"#.into()));
    let mut config = account(&cert(), 1, &url);
    config["oauth"]["expiresAt"] = json!(0);
    let (_, result) = run_with(json!({"op":"queue","config":config}), &[]);
    assert_eq!(
        result.unwrap_err().to_string(),
        "Google sign-in expired. Sign in again."
    );
}

#[test]
fn removal_clears_the_account_even_when_revocation_fails() {
    let (sent, received) = std::sync::mpsc::channel();
    let (url, log) = http(move |_| {
        sent.send(()).unwrap();
        (503, "{}".into())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    let id = store.connect_account(account(&cert(), 993, &url)).unwrap();
    assert_eq!(
        store.config(&id).unwrap()["oauth"]["refreshToken"],
        "refresh"
    );
    crate::jobs::execute(&store, &id, json!({"op":"remove-account"})).unwrap();
    assert!(store.config(&id).is_err());
    assert_eq!(store.all_keys_for_account(&id), 0);
    received
        .recv_timeout(std::time::Duration::from_secs(5))
        .unwrap();
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].path, "/revoke");
    assert_eq!(log[0].body, "token=refresh");
}

#[test]
fn rejects_untrusted_google_identity_and_missing_mail_consent() {
    let valid = json!({"iss":"https://accounts.google.com","aud":"fixture-id","email":"a@b.test","email_verified":true});
    let mut replies = vec![
        json!({}),
        json!({"id_token":"bogus"}),
        json!({"id_token":"a.!!.b"}),
        json!({"id_token":jwt(valid.clone()), "scope":"openid https://mail.google.com/extra"}),
    ];
    for (key, value) in [
        ("aud", json!("other")),
        ("iss", json!("evil.test")),
        ("email_verified", json!(false)),
        ("email", json!("broken")),
        ("email", json!("@b")),
        ("email", json!("a@b@c")),
        ("email", json!("x y@b")),
        ("email", json!("x\u{1}@b")),
    ] {
        let mut claims = valid.clone();
        claims[key] = value;
        replies.push(json!({"id_token":jwt(claims)}));
    }
    for mut reply in replies {
        reply["access_token"] = json!("a");
        reply["refresh_token"] = json!("r");
        let scope = reply.get("scope").is_some();
        let (url, _) = http(move |_| (200, reply.to_string()));
        let env = Env {
            browser: oauth::tests::follow_redirect,
            ..test_env(&url)
        };
        let grant = crate::provider::google::authorize(&env, "", || false).unwrap();
        let error = crate::provider::google::sign_in(&env, grant).unwrap_err().to_string();
        assert!(
            error.contains(if scope {
                "allow mail access"
            } else {
                "verified email"
            }),
            "{error}"
        );
    }
}

fn send() -> Value {
    json!({"op":"send","body":{"to":"friend@example.test","subject":"Test","body":"fixture"}})
}

#[test]
fn smtp_challenge_then_retry_and_permanent_refusals_are_bounded() {
    let cert = cert();
    for (reject_auth, expired) in [(1, false), (usize::MAX, false), (usize::MAX, true)] {
        let (url, log) = http(|_| (200, r#"{"access_token":"fresh","refresh_token":""}"#.into()));
        let state = Arc::new(Mutex::new(SmtpState {
            reject_auth,
            ..Default::default()
        }));
        let port = smtp(cert.server.clone(), state.clone());
        let mut req = send();
        req["config"] = account(&cert, port, &url);
        if expired {
            req["config"]["oauth"]["expiresAt"] = json!(0);
        }
        let (events, result) = run_with(req, &[]);
        let s = state.lock().unwrap();
        assert_eq!(log.lock().unwrap().len(), 1);
        assert_eq!(events[0]["credentials"]["oauth"]["refreshToken"], "refresh");
        assert_eq!(s.attempts.len(), if expired { 1 } else { 2 });
        assert_eq!(s.auth, format!("AUTH {}", encoded("fresh")));
        if reject_auth == 1 {
            result.unwrap();
            assert!(!s.message.is_empty());
        } else {
            assert_eq!(
                result.unwrap_err().to_string(),
                "Google sign-in expired. Sign in again."
            );
            assert!(s.message.is_empty());
        }
    }
}

#[test]
fn imap_stops_after_one_refresh_or_an_extra_challenge() {
    let cert = cert();
    for (expired, repeat_challenge) in [(false, false), (true, false), (false, true)] {
        let (url, log) = http(|_| (200, r#"{"access_token":"fresh"}"#.into()));
        let state = Arc::new(Mutex::new(ImapState {
            reject_all: true,
            repeat_challenge,
            ..Default::default()
        }));
        let port = imap(cert.server.clone(), state.clone());
        let mut config = account(&cert, port, &url);
        if expired {
            config["oauth"]["expiresAt"] = json!(0);
        }
        let (_, result) = run_with(json!({"op":"queue","config":config}), &[]);
        assert_eq!(
            result.unwrap_err().to_string(),
            if repeat_challenge {
                "Unexpected second IMAP authentication challenge."
            } else {
                "Google sign-in expired. Sign in again."
            }
        );
        assert_eq!(log.lock().unwrap().len(), usize::from(!repeat_challenge));
        assert_eq!(
            state.lock().unwrap().xoauth.len(),
            if expired || repeat_challenge { 1 } else { 2 }
        );
    }
}

#[test]
fn concurrent_sends_share_one_refresh_and_persist_rotation() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let redeemed = AtomicBool::new(false);
    let (url, log) = http(move |_| {
        if redeemed.swap(true, Ordering::SeqCst) {
            return (400, r#"{"error":"invalid_grant"}"#.into());
        }
        std::thread::sleep(std::time::Duration::from_millis(150));
        (
            200,
            r#"{"access_token":"fresh","refresh_token":"rotated","expires_in":3600}"#.into(),
        )
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    let cert = cert();
    let state = Arc::new(Mutex::new(SmtpState::default()));
    let port = smtp(cert.server.clone(), state.clone());
    let mut config = account(&cert, port, &url);
    config["oauth"]["expiresAt"] = json!(0);
    let id = store.connect_account(config).unwrap();
    let barrier = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        for _ in 0..2 {
            scope.spawn(|| {
                barrier.wait();
                crate::jobs::execute(&store, &id, send()).unwrap();
            });
        }
    });
    let requests = log.lock().unwrap();
    assert_eq!(requests.len(), 1);
    assert_eq!(requests[0].method, "POST");
    assert!(requests[0].body.contains("refresh_token=refresh"));
    assert_eq!(
        state.lock().unwrap().attempts,
        vec![format!("AUTH {}", encoded("fresh")); 2]
    );
    let saved = store.config(&id).unwrap()["oauth"].clone();
    assert_eq!(saved["refreshToken"], "rotated");
    assert_eq!(saved["accessToken"], "fresh");
    let stale = json!({"oauth":{"refreshToken":"rotated","accessToken":"stale","expiresAt":1}});
    assert!(!store
        .merge_credentials(&id, &stale, Some("rotated"))
        .unwrap());
    assert_eq!(store.config(&id).unwrap()["oauth"], saved);
}

#[test]
fn gmail_filter_consent_is_incremental_verified_and_held_to_the_account() {
    static URLS: Mutex<Vec<String>> = Mutex::new(Vec::new());
    fn browser(url: &str) -> Result<()> {
        URLS.lock().unwrap().push(url.to_owned());
        oauth::tests::follow_redirect(url)
    }
    let filters_scope = "https://mail.google.com/ openid email https://www.googleapis.com/auth/gmail.settings.basic";
    let mail_scope = "https://mail.google.com/ openid email";
    let cases = [
        // (filters, keep granted, granted scope, signed-in email, request, error)
        (true, true, filters_scope, "me@gmail.com",
            json!({"expectedEmail":"me@gmail.com","gmailFiltersConsent":true}), None),
        (true, true, mail_scope, "me@gmail.com",
            json!({"expectedEmail":"me@gmail.com","gmailFiltersConsent":true}),
            Some("manage Gmail filters")),
        (false, true, mail_scope, "other@gmail.com",
            json!({"expectedEmail":"me@gmail.com"}), Some("different account")),
        (false, false, mail_scope, "new@gmail.com", json!({}), None),
    ];
    for (filters, keep, scope, email, request, error) in cases {
        let reply = json!({"access_token":"a","refresh_token":"r","scope":scope,
            "id_token":jwt(json!({"iss":"accounts.google.com","aud":"fixture-id","email":email,"email_verified":true}))})
        .to_string();
        let (url, _) = http(move |_| (200, reply.clone()));
        let env = Env {
            browser,
            ..test_env(&url)
        };
        URLS.lock().unwrap().clear();
        let grant = crate::provider::google::authorize_with(&env, "me@gmail.com", filters, keep, || false).unwrap();
        let asked = URLS.lock().unwrap()[0].clone();
        let p: HashMap<_, _> = oauth::query(asked.split_once('?').unwrap().1).into_iter().collect();
        assert_eq!(p["scope"].contains("gmail.settings.basic"), filters, "{asked}");
        assert_eq!(p.get("include_granted_scopes").map(String::as_str), (filters || keep).then_some("true"));
        let result = crate::provider::google::sign_in_with(&env, grant, &request);
        match error {
            Some(text) => {
                let e = result.unwrap_err().to_string();
                assert!(e.contains(text), "{e}");
            }
            None => {
                let c = result.unwrap();
                assert_eq!(c["email"], email);
                assert_eq!(crate::provider::google::has_filters_scope(&c), filters);
                for temporary in ["gmailFiltersConsent", "expectedEmail", "expectedAccount", "loginHint"] {
                    assert!(c.get(temporary).is_none(), "{temporary} is never saved");
                }
            }
        }
    }
}
