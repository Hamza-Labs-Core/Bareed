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
pub const PEOPLE_API: &str = "https://people.googleapis.com";
/// The default Gmail sign-in scopes. Kept unchanged so Google's OAuth app
/// verification for normal sign-in is not disturbed.
pub const DEFAULT_SCOPES: &str = "https://mail.google.com/ openid email";
/// Read and manage Gmail filters (`users.settings.filters`) and automatic
/// replies (`users.settings.vacation`), and read labels.
pub const GMAIL_FILTERS_SCOPE: &str = "https://www.googleapis.com/auth/gmail.settings.basic";
/// Requested only when the user explicitly allows Bareed to manage Gmail
/// filters or automatic replies. Paired with `include_granted_scopes=true` so mail access is kept.
pub const GMAIL_FILTERS_SCOPES: &str =
    "https://mail.google.com/ https://www.googleapis.com/auth/gmail.settings.basic openid email";
/// Read and change the tasks in Google Tasks.
pub const TASKS_SCOPE: &str = "https://www.googleapis.com/auth/tasks";
/// Requested only when the user chooses to sync Google Tasks, and paired with
/// `include_granted_scopes=true` like the filters.
pub const TASKS_SCOPES: &str =
    "https://mail.google.com/ https://www.googleapis.com/auth/tasks openid email";
const TASKS_NOT_GRANTED: &str =
    "Google did not grant permission to sync Google Tasks. Try again and allow it.";
const FILTERS_NOT_GRANTED: &str =
    "Google did not grant permission to manage Gmail filters and automatic replies. Reconnect and allow it.";

/// Whether the account's granted Google OAuth scopes include managing Gmail filters.
pub fn has_filters_scope(config: &Value) -> bool {
    config["oauth"]["scope"]
        .as_str()
        .unwrap_or_default()
        .split_ascii_whitespace()
        .any(|s| s == GMAIL_FILTERS_SCOPE)
}

/// Whether the account allowed Bareed to sync Google Tasks.
pub fn has_tasks_scope(config: &Value) -> bool {
    config["google"] == true
        && config["oauth"]["scope"]
            .as_str()
            .unwrap_or_default()
            .split_ascii_whitespace()
            .any(|s| s == TASKS_SCOPE)
}

/// Whether the Google OAuth token already carries a Contacts/People read scope.
/// Bareed's Gmail sign-in currently requests only `https://mail.google.com/ openid email`
/// while Google verification is pending; we never add new scopes automatically.
/// Exact Google People photo hosts allowed for signed photo downloads (no bearer token sent).
pub fn is_allowed_photo_url(photo_url: &str, https_only: bool, people_base: &str) -> bool {
    let Ok(parsed) = url::Url::parse(photo_url) else {
        return false;
    };
    if https_only {
        parsed.scheme() == "https"
            && parsed.host_str().is_some_and(|h| {
                matches!(
                    h.to_ascii_lowercase().as_str(),
                    "lh3.googleusercontent.com"
                        | "lh4.googleusercontent.com"
                        | "lh5.googleusercontent.com"
                        | "lh6.googleusercontent.com"
                )
            })
    } else {
        photo_url.starts_with(people_base)
    }
}

pub fn has_contacts_scope(config: &Value) -> bool {
    config["oauth"]["scope"]
        .as_str()
        .unwrap_or_default()
        .split_ascii_whitespace()
        .any(|s| {
            s == "https://www.googleapis.com/auth/contacts.readonly"
                || s == "https://www.googleapis.com/auth/contacts"
        })
}

/// Distinct outcomes for Google People API photo lookups so only definite
/// absences are cached long-term (never 403 auth failures or malformed replies).
pub enum PhotoLookup {
    Found(Vec<u8>),
    Absent,
    AuthError,
    Malformed,
}

static PEOPLE_WARMED: std::sync::OnceLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::OnceLock::new();

fn people_warmed() -> &'static std::sync::Mutex<std::collections::HashSet<String>> {
    PEOPLE_WARMED.get_or_init(|| std::sync::Mutex::new(std::collections::HashSet::new()))
}

#[cfg(test)]
pub fn clear_warmup_cache_for_test() {
    people_warmed()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

const PEOPLE_WARMUP_TTL_SECS: i64 = 86_400;

/// Fetches a contact's photo from the Google People API ONLY when the account's
/// already-granted OAuth scopes include Contacts access.
pub fn contact_photo(
    io: &mut Io,
    config: &mut Value,
    env: &Env,
    email: &str,
    max_bytes: usize,
) -> Result<PhotoLookup> {
    if !has_contacts_scope(config) {
        return Ok(PhotoLookup::AuthError);
    }
    let target = crate::avatar::normalize_email(email);
    if target.is_empty() {
        return Ok(PhotoLookup::Absent);
    }
    let people_base = if cfg!(test) && !env.https_only {
        config["testEnv"]["people"]
            .as_str()
            .unwrap_or(PEOPLE_API)
            .trim_end_matches('/')
            .to_owned()
    } else {
        PEOPLE_API.to_owned()
    };
    let warm_key = format!("{}|{}", people_base, val(config, "/email").to_lowercase());
    let now = chrono::Utc::now().timestamp();
    let persisted_warm = config["googlePeopleWarmedAt"]
        .as_i64()
        .is_some_and(|ts| now.saturating_sub(ts) < PEOPLE_WARMUP_TTL_SECS);
    let did_warm = std::cell::Cell::new(false);
    let outcome = with_auth(io, config, env, |cfg| {
        use std::io::Read;
        let token = val(cfg, "/oauth/accessToken");
        let agent = net::http(10, env.https_only);
        let search_url = format!("{people_base}/v1/people:searchContacts");

        // Google People API requires an initial warm-up call with `query=""` so
        // the server populates its search cache; persist `googlePeopleWarmedAt`
        // across fresh provider child processes so warm-up doesn't repeat on every lookup.
        let needs_warmup = !persisted_warm && {
            let set = people_warmed().lock().unwrap_or_else(|e| e.into_inner());
            !set.contains(&warm_key)
        };
        if needs_warmup {
            let warm_resp = agent
                .get(&search_url)
                .header("Authorization", &format!("Bearer {token}"))
                .query("query", "")
                .query("readMask", "emailAddresses")
                .call()?;
            let warm_status = warm_resp.status().as_u16();
            if warm_status == 401 {
                return Err(format!("Google People API returned HTTP {warm_status}.").into());
            }
            if warm_status == 403 {
                return Ok(PhotoLookup::AuthError);
            }
            if !(200..300).contains(&warm_status) && warm_status != 404 {
                return Err(format!("Google People warm-up returned HTTP {warm_status}.").into());
            }
            let mut set = people_warmed().lock().unwrap_or_else(|e| e.into_inner());
            if set.len() > 256 {
                set.clear();
            }
            set.insert(warm_key.clone());
            did_warm.set(true);
        }

        let mut resp = agent
            .get(&search_url)
            .header("Authorization", &format!("Bearer {token}"))
            .query("query", &target)
            .query("readMask", "emailAddresses,photos")
            .call()?;
        let status = resp.status().as_u16();
        if status == 403 {
            return Ok(PhotoLookup::AuthError);
        }
        if status == 404 {
            return Ok(PhotoLookup::Absent);
        }
        if !(200..300).contains(&status) {
            return Err(format!("Google People API returned HTTP {status}.").into());
        }
        let Ok(raw_body) = resp
            .body_mut()
            .with_config()
            .limit(1024 * 1024)
            .read_to_vec()
        else {
            return Ok(PhotoLookup::Malformed);
        };
        let Ok(body) = serde_json::from_slice::<Value>(&raw_body) else {
            return Ok(PhotoLookup::Malformed);
        };
        let photo_url = body["results"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.get("person"))
            .find(|person| {
                person["emailAddresses"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|e| crate::avatar::normalize_email(&val(e, "/value")) == target)
            })
            .and_then(|person| {
                person["photos"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .find(|p| p["default"] != true)
                    .and_then(|p| p["url"].as_str())
                    .map(str::to_owned)
            });
        let Some(photo_url) = photo_url else {
            return Ok(PhotoLookup::Absent);
        };
        if !is_allowed_photo_url(&photo_url, env.https_only, &people_base) {
            return Ok(PhotoLookup::Malformed);
        }
        // Google People photo URLs on lh*.googleusercontent.com are signed and must NEVER
        // receive the user's Gmail OAuth Bearer token.
        let mut img_resp = agent.get(&photo_url).call()?;
        let img_status = img_resp.status().as_u16();
        if img_status == 404 {
            return Ok(PhotoLookup::Absent);
        }
        if img_status == 403 {
            return Err("Google signed photo URL returned HTTP 403.".into());
        }
        if !(200..300).contains(&img_status) {
            return Err(format!("Google photo download returned HTTP {img_status}.").into());
        }
        if let Some(len) = img_resp
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<usize>().ok())
        {
            if len > max_bytes {
                return Ok(PhotoLookup::Malformed);
            }
        }
        let mut bytes = Vec::new();
        img_resp
            .body_mut()
            .as_reader()
            .take((max_bytes as u64).saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() > max_bytes {
            return Ok(PhotoLookup::Malformed);
        }
        Ok(PhotoLookup::Found(bytes))
    })?;
    if did_warm.get() {
        config["googlePeopleWarmedAt"] = json!(now);
        let _ = io.emit(&json!({"credentials":{"googlePeopleWarmedAt":now}}));
    }
    Ok(outcome)
}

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

#[cfg(test)]
pub(super) fn authorize(
    env: &Env,
    hint: &str,
    cancelled: impl Fn() -> bool,
) -> Result<oauth::Grant> {
    authorize_with(env, hint, false, false, cancelled)
}

/// Browser authorization. `filters` asks, incrementally, for permission to
/// manage Gmail filters on top of the mail access already granted.
/// `keep_granted` (a reconnect) keeps every scope the account allowed before,
/// so reconnecting never drops filter access granted earlier.
pub(super) fn authorize_with(
    env: &Env,
    hint: &str,
    filters: bool,
    keep_granted: bool,
    cancelled: impl Fn() -> bool,
) -> Result<oauth::Grant> {
    let (id, _) = client(env)?;
    let scopes = if filters {
        GMAIL_FILTERS_SCOPES
    } else {
        DEFAULT_SCOPES
    };
    let options = if filters || keep_granted {
        "include_granted_scopes=true&access_type=offline&prompt=consent"
    } else {
        "access_type=offline&prompt=consent"
    };
    oauth::authorize(env, "Google", AUTH, &id, scopes, options, hint, cancelled)
}

/// Browser authorization that asks for Google Tasks on top of everything the
/// account has allowed so far.
pub(super) fn authorize_tasks(
    env: &Env,
    hint: &str,
    cancelled: impl Fn() -> bool,
) -> Result<oauth::Grant> {
    let (id, _) = client(env)?;
    oauth::authorize(
        env,
        "Google",
        AUTH,
        &id,
        TASKS_SCOPES,
        "include_granted_scopes=true&access_type=offline&prompt=consent",
        hint,
        cancelled,
    )
}

#[cfg(test)]
pub fn sign_in(env: &Env, grant: oauth::Grant) -> Result<Value> {
    sign_in_with(env, grant, &Value::Null)
}

/// Redeems the grant and returns a fresh account config. Temporary request
/// fields (`loginHint`, `gmailFiltersConsent`, `tasksConsent`,
/// `expectedAccount`) are never copied into it. When more access was requested, the granted scopes must
/// include it, and a reconnect must sign in to the address it was started for.
pub fn sign_in_with(env: &Env, grant: oauth::Grant, request: &Value) -> Result<Value> {
    let config = sign_in_grant(env, grant)?;
    let expected = val(request, "/expectedEmail");
    if !expected.trim().is_empty() && !val(&config, "/email").eq_ignore_ascii_case(expected.trim())
    {
        return Err(crate::i18n::tr(
            "Sign-in matched a different account. Sign in with the original account.",
        )
        .into());
    }
    if request["gmailFiltersConsent"] == true && !has_filters_scope(&config) {
        return Err(crate::i18n::tr(FILTERS_NOT_GRANTED).into());
    }
    if request["tasksConsent"] == true && !has_tasks_scope(&config) {
        return Err(crate::i18n::tr(TASKS_NOT_GRANTED).into());
    }
    Ok(config)
}

fn sign_in_grant(env: &Env, grant: oauth::Grant) -> Result<Value> {
    let (id, _) = client(env)?;
    let oauth::Grant {
        code,
        redirect,
        verifier,
    } = grant;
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
        "oauth":oauth::credentials_with_scope(&reply, None, None)?}),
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
    if crate::connectivity::POLICY.paused() {
        return;
    }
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

/// Refreshes the access token, keeping the scopes granted before when
/// Google's answer leaves them out.
pub(super) fn refresh(config: &Value, env: &Env) -> Result<Value> {
    let previous = config["oauth"]["refreshToken"].as_str().ok_or(EXPIRED)?;
    let prev_scope = config["oauth"]["scope"].as_str();
    let reply = token(
        env,
        &[("grant_type", "refresh_token"), ("refresh_token", previous)],
    )?;
    oauth::credentials_with_scope(&reply, Some(previous), prev_scope)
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
