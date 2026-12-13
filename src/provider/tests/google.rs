use super::*;
use sha2::{Digest, Sha256};
use std::collections::HashMap;

#[test]
fn browser_exchange_ignores_wrong_state_and_binds_pkce() {
    static EXPECTED: Mutex<Option<(String, String)>> = Mutex::new(None);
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
        std::thread::spawn(move || {
            let agent = net::http(5, false);
            let url = &p["redirect_uri"];
            let _ = agent.get(&format!("{url}/?state=wrong&code=stale")).call();
            let _ = agent
                .get(&format!("{url}/?state={}&code=valid", p["state"]))
                .call();
        });
        Ok(())
    }
    let (url, log) = http(|_| {
        (200, json!({"access_token":"access","refresh_token":"refresh",
        "id_token":jwt(json!({"aud":"fixture-id","email":"user@example.test","email_verified":true}))}).to_string())
    });
    let env = Env {
        browser,
        ..test_env(&url)
    };
    let c =
        crate::provider::google::sign_in(&json!({"loginHint":"hint@example.test"}), &env).unwrap();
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
    let (url, log) = http(|_| (503, "{}".into()));
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    let id = store.connect_account(account(&cert(), 993, &url)).unwrap();
    assert_eq!(store.config(&id).unwrap()["oauth"]["refreshToken"], "refresh");
    crate::jobs::execute(&store, &id, json!({"op":"remove-account"})).unwrap();
    assert!(store.config(&id).is_err());
    assert_eq!(store.all_keys_for_account(&id), 0);
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].path, "/revoke");
    assert_eq!(log[0].body, "token=refresh");
}
