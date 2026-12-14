//! Google Desktop OAuth. The public client registration stays out of account records.
use super::{net, oauth, Env, Io};
use crate::{store::val, Result};
use base64::Engine;
use serde_json::{json, Value};

const CLIENT_ID: &str = "";
const CLIENT_SECRET: &str = "";
const UNAVAILABLE: &str =
    "Sign in with Google isn't available in this build yet. Use an app password.";
const EXPIRED: &str = "Google sign-in expired. Sign in again.";
const AUTH: &str = "https://accounts.google.com/o/oauth2/v2/auth";
const API: &str = "https://oauth2.googleapis.com";

fn registration(id: &str, secret: &str) -> Result<(String, String)> {
    if id.trim().is_empty() || secret.trim().is_empty() {
        return Err(UNAVAILABLE.into());
    }
    Ok((id.trim().into(), secret.trim().into()))
}

fn client(env: &Env) -> Result<(String, String)> {
    if cfg!(test) && !env.https_only {
        return registration("fixture-id", "fixture-secret");
    }
    registration(
        &std::env::var("BAREED_GOOGLE_CLIENT_ID").unwrap_or_else(|_| {
            option_env!("BAREED_GOOGLE_CLIENT_ID")
                .unwrap_or(CLIENT_ID)
                .into()
        }),
        &std::env::var("BAREED_GOOGLE_CLIENT_SECRET").unwrap_or_else(|_| {
            option_env!("BAREED_GOOGLE_CLIENT_SECRET")
                .unwrap_or(CLIENT_SECRET)
                .into()
        }),
    )
}

fn token(env: &Env, params: &[(&str, &str)]) -> Result<Value> {
    let (id, secret) = client(env)?;
    let mut form = vec![
        ("client_id", id.as_str()),
        ("client_secret", secret.as_str()),
    ];
    form.extend_from_slice(params);
    let base = if cfg!(test) && !env.https_only {
        &env.authority
    } else {
        API
    };
    let reply = oauth::exchange(env, &format!("{base}/token"), "Google", EXPIRED, &form)?;
    if let Some(scope) = reply.get("scope") {
        if !scope
            .as_str()
            .unwrap_or_default()
            .split_ascii_whitespace()
            .any(|s| s == "https://mail.google.com/")
        {
            return Err(
                "Google did not grant Gmail access. Sign in again and allow mail access.".into(),
            );
        }
    }
    Ok(reply)
}

pub(super) fn authorize(env: &Env, hint: &str, cancelled: impl Fn() -> bool) -> Result<oauth::Grant> {
    let (id, _) = client(env)?;
    oauth::authorize(
        env,
        "Google",
        AUTH,
        &id,
        "https://mail.google.com/ openid email",
        "access_type=offline&prompt=consent",
        hint,
        cancelled,
    )
}

pub fn sign_in(env: &Env, grant: oauth::Grant) -> Result<Value> {
    let (id, _) = client(env)?;
    let oauth::Grant { code, redirect, verifier } = grant;
    let reply = token(
        env,
        &[
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &redirect),
            ("code_verifier", &verifier),
        ],
    )?;
    let email = verified_email(&reply, &id)?;
    Ok(
        json!({"provider":"imap","google":true,"email":email,"username":email,
        "imapHost":"imap.gmail.com","imapPort":993,"imapTls":"TLS",
        "smtpHost":"smtp.gmail.com","smtpPort":465,"smtpTls":"TLS",
        "oauth":oauth::credentials(&reply, None)?}),
    )
}

// Only decode the ID token returned directly by Google's TLS token endpoint.
fn verified_email(reply: &Value, id: &str) -> Result<String> {
    const INVALID: &str = "Google did not share a verified email address.";
    let mut parts = reply["id_token"].as_str().ok_or(INVALID)?.split('.');
    let header = parts.next().unwrap_or_default();
    let claims = oauth::claims(parts.next().ok_or(INVALID)?);
    let signature = parts.next().ok_or(INVALID)?;
    let email = val(&claims, "/email");
    if !oauth::claims(header).is_object()
        || base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(signature)
            .is_err()
        || signature.is_empty()
        || parts.next().is_some()
        || !matches!(
            claims["iss"].as_str(),
            Some("accounts.google.com" | "https://accounts.google.com")
        )
        || claims["aud"] != id
        || claims["email_verified"] != true
        || !email.split_once('@').is_some_and(|(local, domain)| {
            !local.is_empty() && !domain.is_empty() && !domain.contains('@')
        })
        || email.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return Err(INVALID.into());
    }
    Ok(email)
}

pub fn revoke(config: &Value) {
    if let Some(refresh) = config["oauth"]["refreshToken"].as_str() {
        #[cfg(test)]
        let Some(base) = config["testEnv"]["authority"]
            .as_str()
            .filter(|s| s.starts_with("http://127.0.0.1:"))
        else {
            return;
        };
        #[cfg(not(test))]
        let base = API;
        let _ = net::http(5, !cfg!(test))
            .post(&format!("{base}/revoke"))
            .send_form([("token", refresh)]);
    }
}

pub fn xoauth2(config: &Value) -> Result<String> {
    let user = val(config, "/username");
    let access = config["oauth"]["accessToken"].as_str().ok_or(EXPIRED)?;
    Ok(base64::engine::general_purpose::STANDARD
        .encode(format!("user={user}\x01auth=Bearer {access}\x01\x01")))
}

#[derive(Debug)]
pub struct Rejected;
impl std::fmt::Display for Rejected {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(EXPIRED)
    }
}
impl std::error::Error for Rejected {}

fn refresh(config: &Value, env: &Env) -> Result<Value> {
    let previous = config["oauth"]["refreshToken"].as_str().ok_or(EXPIRED)?;
    let reply = token(
        env,
        &[("grant_type", "refresh_token"), ("refresh_token", previous)],
    )?;
    oauth::credentials(&reply, Some(previous))
}

/// Only a rejection during AUTH can trigger a retry. Never replay SMTP DATA.
pub fn with_auth<T>(
    io: &mut Io,
    config: &mut Value,
    env: &Env,
    run: impl Fn(&Value) -> Result<T>,
) -> Result<T> {
    if config["google"] != true {
        return run(config);
    }
    if oauth::usable(&config["oauth"]) {
        match run(config) {
            Err(e) if e.is::<Rejected>() => {}
            result => return result,
        }
    }
    io.refresh(config, false, |c| refresh(c, env))?;
    run(config)
}

#[cfg(test)]
#[test]
fn disabled_build_offers_app_password() {
    if std::env::var_os("BAREED_GOOGLE_CLIENT_ID").is_none()
        && option_env!("BAREED_GOOGLE_CLIENT_ID").is_none()
    {
        assert_eq!(
            client(&Env::default()).unwrap_err().to_string(),
            UNAVAILABLE
        );
    }
    for (id, secret) in [("", ""), ("", "secret"), ("id", "")] {
        assert_eq!(
            registration(id, secret).unwrap_err().to_string(),
            "Sign in with Google isn't available in this build yet. Use an app password."
        );
    }
}
