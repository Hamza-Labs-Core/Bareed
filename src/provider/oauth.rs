//! Browser sign-in for Bareed's public client: authorization code with
//! PKCE in the system browser, a loopback redirect, and token refresh.
use super::{net, Env};
use crate::{store::val, Result};
use base64::Engine;
use percent_encoding::{percent_decode_str, utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use zeroize::Zeroizing;
use std::{
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    time::{Duration, Instant},
};

#[path = "oauth_exchange.rs"]
mod exchange;
pub(crate) use exchange::{exchange_access, exchange_permission, has_exchange_scope};

const NOTES_SCOPES: &str = "offline_access openid profile User.Read Mail.ReadWrite Mail.Send Calendars.ReadWrite Contacts.ReadWrite Tasks.ReadWrite MailboxSettings.ReadWrite Notes.ReadWrite";
// Only the explicit OneDrive upload action requests file access.
const DRIVE_SCOPES: &str = "offline_access openid profile User.Read Files.ReadWrite";
pub const AUTHORITY: &str = "https://login.microsoftonline.com/common/oauth2/v2.0";
pub const SCOPES: &str = "offline_access openid profile User.Read Mail.ReadWrite Mail.Send \
Calendars.ReadWrite Contacts.ReadWrite Tasks.ReadWrite";
/// Incremental scope set requested only when fetching an organisation
/// directory photo on a Microsoft work/school account.
pub const DIRECTORY_SCOPES: &str = "offline_access openid profile User.Read User.ReadBasic.All \
Mail.ReadWrite Mail.Send Calendars.ReadWrite Contacts.ReadWrite Tasks.ReadWrite";
pub const DIRECTORY_NEEDS_CONSENT: &str =
    "Reconnect this Microsoft account to show organisation directory photos.";
/// What a normal new sign-in asks for: everything in `SCOPES`, plus managing
/// automatic replies and Outlook categories. Deliberately omits
/// `User.ReadBasic.All` so admin-consent tenants and existing accounts are never
/// blocked; directory consent is requested via explicit interactive reconnect.
pub const SIGN_IN_SCOPES: &str = "offline_access openid profile User.Read \
Mail.ReadWrite Mail.Send Calendars.ReadWrite Contacts.ReadWrite Tasks.ReadWrite MailboxSettings.ReadWrite";
/// Dedicated scope set for automatic replies and category settings refreshes
/// (explicitly excludes `User.ReadBasic.All` so existing accounts keep working).
pub const SETTINGS_SCOPES: &str = "offline_access openid profile User.Read \
Mail.ReadWrite Mail.Send Calendars.ReadWrite Contacts.ReadWrite Tasks.ReadWrite MailboxSettings.ReadWrite";
/// Interactive directory-consent reconnect scopes (requested ONLY when the user
/// explicitly opts in via "Enable directory photos" in Accounts settings).
pub const DIRECTORY_SIGN_IN_SCOPES: &str = "offline_access openid profile User.Read User.ReadBasic.All \
Mail.ReadWrite Mail.Send Calendars.ReadWrite Contacts.ReadWrite Tasks.ReadWrite MailboxSettings.ReadWrite";

/// Whether the account's current OAuth token already grants `User.ReadBasic.All`.
pub fn has_directory_scope(config: &Value) -> bool {
    let in_scope_str = config["oauth"]["scope"]
        .as_str()
        .unwrap_or_default()
        .split_ascii_whitespace()
        .any(|s| s.eq_ignore_ascii_case("User.ReadBasic.All") || s.eq_ignore_ascii_case("User.Read.All"));
    if in_scope_str {
        return true;
    }
    let jwt = config["oauth"]["accessToken"].as_str().unwrap_or_default();
    if let Some(payload) = jwt.split('.').nth(1) {
        let c = claims(payload);
        if c["scp"]
            .as_str()
            .unwrap_or_default()
            .split_ascii_whitespace()
            .any(|s| s.eq_ignore_ascii_case("User.ReadBasic.All") || s.eq_ignore_ascii_case("User.Read.All"))
        {
            return true;
        }
    }
    false
}
/// How long Bareed waits for the person to finish signing in: long enough
/// for two-step verification, a new password or an unverified-app notice.
const SIGN_IN_WAIT: Duration = Duration::from_secs(600);
pub(crate) const EXPIRED: &str = "Microsoft sign-in expired. Reconnect this account.";

const URL64: base64::engine::GeneralPurpose = base64::engine::general_purpose::URL_SAFE_NO_PAD;

fn random(n: usize) -> Result<Zeroizing<Vec<u8>>> {
    let mut b = Zeroizing::new(vec![0u8; n]);
    getrandom::fill(&mut b).map_err(|e| e.to_string())?;
    Ok(b)
}
pub(super) fn enc(s: &str) -> String {
    utf8_percent_encode(s, NON_ALPHANUMERIC).to_string()
}
/// PKCE verifier and its S256 challenge.
pub fn pkce() -> Result<(Zeroizing<String>, String)> {
    let verifier = Zeroizing::new(URL64.encode(random(32)?.as_slice()));
    let challenge = URL64.encode(Sha256::digest(verifier.as_bytes()));
    Ok((verifier, challenge))
}
/// Decodes the claims of a JWT or the client_info blob without verifying a
/// signature: the token came straight from the provider's token endpoint over TLS.
pub fn claims(part: &str) -> Value {
    let part = part.trim_end_matches('=');
    URL64
        .decode(part)
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or(Value::Null)
}
pub(super) fn query(q: &str) -> Vec<(String, String)> {
    q.split('&')
        .filter_map(|p| {
            let (k, v) = p.split_once('=').unwrap_or((p, ""));
            let d = |s: &str| percent_decode_str(&s.replace('+', " ")).decode_utf8_lossy().into_owned();
            (!k.is_empty()).then(|| (d(k), d(v)))
        })
        .collect()
}
/// What the browser tab shows when the provider sends it back to Bareed.
#[derive(Clone, Copy)]
pub(crate) enum Outcome {
    Received,
    Stopped,
    Unknown,
}
/// A small self-contained page: no scripts, no outside requests, light and
/// dark, in Bareed's colours.
pub(crate) fn sign_in_page(provider: &str, outcome: Outcome, reason: &str) -> String {
    let escape = |t: &str| {
        t.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
    };
    let (mark, title, text) = match outcome {
        Outcome::Received => (
            "<path d='M7 12.5l3.2 3.2L17 9' fill='none' stroke='currentColor' stroke-width='2.4' stroke-linecap='round' stroke-linejoin='round'/>",
            crate::i18n::tr("Sign-in received"),
            crate::i18n::tr("You can close this tab and go back to Bareed to check whether your mailbox was added.").to_owned(),
        ),
        Outcome::Stopped => (
            "<path d='M8.5 8.5l7 7M15.5 8.5l-7 7' fill='none' stroke='currentColor' stroke-width='2.4' stroke-linecap='round'/>",
            crate::i18n::tr("Sign-in didn't finish"),
            if reason.is_empty() {
                crate::i18n::tr("Nothing was changed. Close this tab, go back to Bareed and try again.").to_owned()
            } else {
                crate::i18n::tr2(
                    "{} said: <q dir=auto>{}</q><br>Nothing was changed. Close this tab, go back to Bareed and try again.",
                    &provider,
                    &escape(&crate::bidi::strip_bidi_controls(reason)),
                )
            },
        ),
        Outcome::Unknown => (
            "<path d='M12 7.5v5.5M12 16.5v.1' fill='none' stroke='currentColor' stroke-width='2.4' stroke-linecap='round'/>",
            crate::i18n::tr("This page isn't part of the current sign-in"),
            crate::i18n::tr("It may come from an older sign-in. Close this tab and use the one Bareed opened most recently.").to_owned(),
        ),
    };
    let tone = match outcome {
        Outcome::Received => "ok",
        Outcome::Stopped => "bad",
        Outcome::Unknown => "info",
    };
    let logo = include_str!("../../website/logo-small.svg");
    let lang = crate::i18n::current_lang();
    let html_lang = lang.code();
    let html_dir = lang.html_dir();
    let app_name = crate::i18n::tr("Bareed");
    let footer = crate::i18n::tr1("Bareed never sees your {} password.", &provider);
    format!(
        "<!doctype html><html lang={html_lang} dir={html_dir}><meta charset=utf-8>\
<meta name=viewport content='width=device-width,initial-scale=1'><title>{title} - {app_name}</title>\
<style>\
:root{{color-scheme:light dark;--paper:#fff;--page:#eeecf2;--ink:#0a090d;--body:#2c2a31;--edge:#bcb6c8;--ok:#0d7a3e;--bad:#b3261e;--info:#2a00e0}}\
@media (prefers-color-scheme:dark){{:root{{--paper:#211f28;--page:#17161c;--ink:#f8f6fc;--body:#e0dce8;--edge:#55505f;--ok:#5fd58e;--bad:#ff8a80;--info:#b3a2ff}}}}\
*{{box-sizing:border-box}}body{{margin:0;min-height:100vh;display:grid;place-items:center;background:var(--page);color:var(--ink);\
font:16px/1.55 'Segoe UI',system-ui,-apple-system,sans-serif;padding:24px}}\
main{{width:min(460px,100%);background:var(--paper);border:1px solid var(--edge);border-radius:14px;padding:32px 32px 28px;text-align:center;\
box-shadow:0 12px 40px rgba(20,10,60,.12)}}\
.brand{{display:flex;align-items:center;justify-content:center;gap:10px;font-weight:700;font-size:18px;margin-bottom:26px}}\
.brand svg{{width:30px;height:30px}}\
.mark{{width:64px;height:64px;margin:0 auto 18px;border-radius:50%;display:grid;place-items:center;color:var(--{tone});\
background:color-mix(in srgb,var(--{tone}) 14%,transparent);border:2px solid var(--{tone})}}\
.mark svg{{width:36px;height:36px}}h1{{font-size:22px;margin:0 0 10px}}p{{margin:0;color:var(--body)}}\
q{{font-style:italic}}small{{display:block;margin-top:22px;color:var(--body);font-size:13px}}\
</style><main role=main><div class=brand aria-hidden=true>{logo}<span>{app_name}</span></div>\
<div class=mark aria-hidden=true><svg viewBox='0 0 24 24'>{mark}</svg></div>\
<h1>{title}</h1><p>{text}</p><small>{footer}</small></main></html>"
    )
}
fn page(provider: &str, stream: &mut TcpStream, status: &str, outcome: Outcome, reason: &str) {
    let body = sign_in_page(provider, outcome, reason);
    // Keep the whole response together and bound the time spent on a
    // browser that stops reading, including stale tabs.
    let response = format!(
        "HTTP/1.1 {status}\r\nContent-Type: text/html; charset=utf-8\r\n\
Content-Security-Policy: default-src 'none'; style-src 'unsafe-inline'; img-src data:\r\n\
Cache-Control: no-store\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    if stream.set_write_timeout(Some(Duration::from_millis(100))).is_ok()
        && stream.set_nonblocking(false).is_ok()
    {
        let _ = stream.write_all(response.as_bytes());
    }
}
/// Waits for the browser's redirect carrying `code` and the expected `state`.
fn wait_for_code(provider: &str, listeners: &[TcpListener], state: &str, deadline: Instant,
    mut check: impl FnMut() -> Result<()>) -> Result<String> {
    use std::io::ErrorKind::{ConnectionAborted, ConnectionReset, Interrupted, WouldBlock};
    // Browsers may open several sockets before deciding which one to use.
    // Poll a bounded set, including both localhost address families, fairly.
    const HEADER_LIMIT: usize = 16 * 1024;
    let mut pending = std::collections::VecDeque::new();
    loop {
        check()?;
        if Instant::now() >= deadline {
            return Err(
                crate::i18n::tr1("{} sign-in did not complete in time. Try again.", &provider).into(),
            );
        }
        for listener in listeners {
            // Bound work per listener so a busy address never starves the other.
            for _ in 0..8 {
                let stream = match listener.accept() {
                    Ok((stream, _)) => stream,
                    Err(e) if e.kind() == WouldBlock => break,
                    Err(e) if matches!(e.kind(), ConnectionAborted | ConnectionReset | Interrupted) => continue,
                    Err(e) => return Err(e.into()),
                };
                if stream.set_nonblocking(true).is_err() {
                    continue;
                }
                if pending.len() == 32 {
                    pending.pop_front();
                }
                // Preallocate the bound so growing a request cannot leave a
                // partial authorization code in a freed allocation.
                let request = Zeroizing::new(Vec::with_capacity(HEADER_LIMIT));
                pending.push_back((stream, request, Instant::now()));
            }
        }
        'socket: for _ in 0..pending.len() {
            let (mut stream, mut request, mut last_read) = pending.pop_front().unwrap();
            let mut buf = Zeroizing::new([0u8; 2048]);
            // Drain available data before judging a socket idle. A browser
            // can reuse an old speculative connection for the real redirect.
            while request.len() < HEADER_LIMIT {
                let capacity = buf.len().min(HEADER_LIMIT - request.len());
                match stream.read(&mut buf[..capacity]) {
                    Ok(0) => continue 'socket,
                    Ok(n) => {
                        last_read = Instant::now();
                        let overlap = request.len().saturating_sub(3);
                        request.extend_from_slice(&buf[..n]);
                        if request[overlap..].windows(4).any(|w| w == b"\r\n\r\n") {
                            break;
                        }
                    }
                    Err(e) if matches!(e.kind(), WouldBlock | Interrupted) => {
                        if e.kind() == Interrupted || last_read.elapsed() < Duration::from_secs(5) {
                            pending.push_back((stream, request, last_read));
                        }
                        continue 'socket;
                    }
                    Err(_) => continue 'socket,
                }
            }
            // Oversized cookies are fine, but never redeem a truncated code.
            if !request.windows(2).any(|w| w == b"\r\n") {
                continue;
            }
            check()?;
            let result = redirect(provider, &mut stream, &request, state);
            if request.len() == HEADER_LIMIT && !request.ends_with(b"\r\n\r\n") {
                drain_headers(&mut stream);
            }
            if let Some(result) = result {
                return result;
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}

/// Let the browser receive the response even if oversized cookies left
/// unread data on the socket. Bound both the time and bytes discarded.
fn drain_headers(stream: &mut TcpStream) {
    let _ = stream.shutdown(std::net::Shutdown::Write);
    if stream.set_read_timeout(Some(Duration::from_millis(20))).is_err() {
        return;
    }
    let deadline = Instant::now() + Duration::from_millis(50);
    let mut buf = Zeroizing::new([0u8; 4096]);
    for _ in 0..16 {
        if Instant::now() >= deadline {
            break;
        }
        match stream.read(&mut buf[..]) {
            Ok(0) | Err(_) => break,
            Ok(n) if buf[..n].ends_with(b"\r\n\r\n") => break,
            Ok(_) => {}
        }
    }
}

fn redirect(provider: &str, stream: &mut TcpStream, request: &[u8], state: &str) -> Option<Result<String>> {
    let text = String::from_utf8_lossy(request);
    let target = text
        .lines()
        .next()
        .and_then(|l| l.strip_prefix("GET "))
        .and_then(|l| l.split(' ').next())
        .unwrap_or("");
    let params = query(target.split_once('?').map(|(_, q)| q).unwrap_or(""));
    let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone());
    if get("state").as_deref() != Some(state) {
        // Not our redirect (a favicon request, a stale tab): keep waiting.
        page(provider, stream, "404 Not Found", Outcome::Unknown, "");
        return None;
    }
    if let Some(code) = get("code").filter(|c| !c.is_empty()) {
        page(provider, stream, "200 OK", Outcome::Received, "");
        return Some(Ok(code));
    }
    let reason = get("error_description")
        .filter(|r| !r.trim().is_empty())
        .or(get("error").filter(|r| !r.trim().is_empty()))
        .unwrap_or_default();
    let reason = crate::bidi::strip_bidi_controls(reason.lines().next().unwrap_or(""));
    page(provider, stream, "200 OK", Outcome::Stopped, &reason);
    let reason = if reason.is_empty() {
        crate::i18n::tr("Sign-in was cancelled.")
    } else {
        reason.as_str()
    };
    Some(Err(
        crate::i18n::tr2("{} sign-in did not complete: {}", &provider, &reason).into(),
    ))
}
fn token_request(env: &Env, form: &[(&str, &str)]) -> Result<Value> {
    exchange(env, &format!("{}/token", env.authority), "Microsoft", EXPIRED, form)
}
pub(super) fn exchange(env: &Env, endpoint: &str, provider: &str, expired: &str, form: &[(&str, &str)]) -> Result<Value> {
    let agent = net::http(30, env.https_only);
    let mut response = agent
        .post(endpoint)
        .send_form(form.iter().copied())?;
    let status = response.status().as_u16();
    let body: Value = serde_json::from_slice(
        &response.body_mut().with_config().limit(1 << 20).read_to_vec()?,
    )
    .unwrap_or(Value::Null);
    if status != 200 || body["access_token"].as_str().is_none_or(str::is_empty) {
        if body["error"] == "invalid_grant" || body["error"] == "interaction_required" {
            return Err(expired.into());
        }
        let detail = val(&body, "/error_description");
        let detail = crate::bidi::strip_bidi_controls(detail.lines().next().unwrap_or(""));
        let failed = crate::i18n::tr_fmt(
            "{} sign-in failed (HTTP {}). {}",
            &[&provider, &status, &detail],
        )
        .trim()
        .to_owned();
        // The sign-in server is down or busy, not refusing: mail waits for it.
        if status == 429 || status >= 500 {
            return Err(Box::new(net::Unreachable(failed)));
        }
        return Err(failed.into());
    }
    Ok(body)
}
#[cfg(test)]
pub(super) fn credentials(token: &Value, previous_refresh: Option<&str>) -> Result<Value> {
    credentials_with_scope(token, previous_refresh, None)
}
pub(crate) fn credentials_with_scope(
    token: &Value,
    previous_refresh: Option<&str>,
    previous_scope: Option<&str>,
) -> Result<Value> {
    let access = token["access_token"].as_str().filter(|t| !t.is_empty()).ok_or("The provider returned no access token.")?;
    let refresh = token["refresh_token"]
        .as_str()
        .filter(|t| !t.is_empty())
        .or(previous_refresh.filter(|t| !t.is_empty()))
        .ok_or("The provider did not allow Bareed to stay signed in.")?;
    let expires = token["expires_in"].as_i64().unwrap_or(3600);
    let mut out = json!({"refreshToken":refresh,"accessToken":access,
              "expiresAt":chrono::Utc::now().timestamp() + expires});
    let scope = token["scope"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| previous_scope.map(str::trim).filter(|s| !s.is_empty()));
    if let Some(scope) = scope {
        out["scope"] = json!(scope);
    }
    Ok(out)
}
fn client_id(config: &Value) -> Result<String> {
    let id = val(config, "/clientId");
    uuid::Uuid::parse_str(&id)
        .map_err(|_| crate::i18n::tr("Microsoft sign-in isn't available in this build of Bareed yet."))?;
    Ok(id)
}
/// Passed only on the private provider pipe, never saved in account settings.
#[derive(serde::Serialize, serde::Deserialize)]
pub struct Grant {
    pub(super) code: Zeroizing<String>,
    pub(super) redirect: String,
    pub(super) verifier: Zeroizing<String>,
}

pub fn browser_grant(config: &Value, env: &Env, cancelled: impl Fn() -> bool) -> Result<Grant> {
    let hint = val(config, "/loginHint");
    if config["google"] == true {
        return super::google::authorize_with(
            env,
            &hint,
            config["gmailFiltersConsent"] == true,
            !val(config, "/expectedEmail").trim().is_empty(),
            cancelled,
        );
    }
    let scopes = exchange::interactive_scopes(config);
    let options = if config["directoryConsent"] == true || config["exchangeConsent"].is_string() {
        "response_mode=query&prompt=consent"
    } else {
        "response_mode=query&prompt=select_account"
    };
    authorize(env, "Microsoft", &format!("{}/authorize", env.authority),
        &client_id(config)?, &scopes, options, &hint, cancelled)
}

fn loopback(microsoft: bool, mut bind_v6: impl FnMut(u16) -> std::io::Result<TcpListener>) -> Result<Vec<TcpListener>> {
    // Microsoft requires localhost, so a port already owned on ::1 is
    // unsuitable even when binding its IPv4 counterpart succeeded.
    let mut v4 = TcpListener::bind(("127.0.0.1", 0))?;
    if !microsoft {
        return Ok(vec![v4]);
    }
    let mut retries = 7;
    loop {
        match bind_v6(v4.local_addr()?.port()) {
            Ok(v6) => return Ok(vec![v4, v6]),
            Err(e) if ipv6_unavailable(&e) => return Ok(vec![v4]),
            Err(e) if retries == 0 => {
                return Err(crate::i18n::tr1(
                    "Could not listen on both localhost addresses for Microsoft sign-in. {}",
                    &e,
                )
                .into());
            }
            Err(_) => {
                // Hold the old socket until the OS has allocated a different port.
                v4 = TcpListener::bind(("127.0.0.1", 0))?;
                retries -= 1;
            }
        }
    }
}

fn ipv6_unavailable(e: &std::io::Error) -> bool {
    if e.kind() == std::io::ErrorKind::AddrNotAvailable {
        return true;
    }
    #[cfg(windows)]
    const UNSUPPORTED: [i32; 2] = [10047, 10043]; // WSAEAFNOSUPPORT, WSAEPROTONOSUPPORT
    #[cfg(unix)]
    const UNSUPPORTED: [i32; 2] = [libc::EAFNOSUPPORT, libc::EPROTONOSUPPORT];
    e.raw_os_error().is_some_and(|code| UNSUPPORTED.contains(&code))
}

pub(super) fn authorize(env: &Env, provider: &str, endpoint: &str, client: &str, scopes: &str,
    options: &str, hint: &str, cancelled: impl Fn() -> bool) -> Result<Grant> {
    let (verifier, challenge) = pkce()?;
    let state = URL64.encode(random(16)?.as_slice());
    let microsoft = provider == "Microsoft";
    let listeners = loopback(microsoft, |port| TcpListener::bind(("::1", port)))?;
    let port = listeners[0].local_addr()?.port();
    let host = if microsoft { "localhost" } else { "127.0.0.1" };
    for l in &listeners {
        l.set_nonblocking(true)?;
    }
    let redirect = format!("http://{host}:{port}");
    let mut url = format!(
        "{endpoint}?client_id={}&response_type=code&redirect_uri={}&scope={}&state={}&code_challenge={}&code_challenge_method=S256&{options}",
        enc(client), enc(&redirect), enc(scopes), enc(&state), enc(&challenge)
    );
    if !hint.trim().is_empty() {
        url.push_str(&format!("&login_hint={}", enc(hint.trim())));
    }
    if cancelled() {
        return Err(crate::i18n::tr("Sign-in was cancelled.").into());
    }
    // ShellExecute may wait for an existing browser. Service the listener
    // and honor Cancel even while the OS is still opening the URL.
    let open = env.browser;
    let (tx, rx) = std::sync::mpsc::channel();
    std::thread::Builder::new().name("open-sign-in".into()).spawn(move || {
        let _ = tx.send(open(&url).map_err(|e| e.to_string()));
    })?;
    let mut launched = false;
    let code = wait_for_code(provider, &listeners, &state, Instant::now() + SIGN_IN_WAIT, || {
        if cancelled() {
            return Err(crate::i18n::tr("Sign-in was cancelled.").into());
        }
        if !launched {
            use std::sync::mpsc::TryRecvError;
            match rx.try_recv() {
                Ok(result) => {
                    result?;
                    launched = true;
                }
                Err(TryRecvError::Disconnected) => {
                    return Err(crate::i18n::tr("Could not open your web browser.").into());
                }
                Err(TryRecvError::Empty) => {}
            }
        }
        Ok(())
    })?;
    Ok(Grant { code: Zeroizing::new(code), redirect, verifier })
}
/// Extracts mailbox-owned SMTP aliases from a Microsoft Graph `/me` payload.
/// Collects only `mail`, `userPrincipalName`, and `proxyAddresses` entries carrying a
/// case-insensitive `smtp:` prefix (ignoring `otherMails` and non-SMTP proxies like `sip:`).
pub(crate) fn extract_graph_mailbox_aliases(me: &Value, primary_email: &str) -> Vec<String> {
    let primary_norm = crate::junk::normalize_address(primary_email)
        .unwrap_or_else(|| crate::avatar::normalize_email(primary_email));
    let mut out: Vec<String> = Vec::new();
    let mut push_addr = |raw: &str| {
        let trimmed = raw.trim();
        if crate::avatar::address_photo_eligible(trimmed) {
            if let Some(norm) = crate::junk::normalize_address(trimmed) {
                if norm != primary_norm && !out.contains(&norm) {
                    out.push(norm);
                }
            }
        }
    };
    push_addr(&val(me, "/mail"));
    push_addr(&val(me, "/userPrincipalName"));
    for entry in me["proxyAddresses"].as_array().into_iter().flatten() {
        let Some(raw) = entry.as_str() else {
            continue;
        };
        let trimmed = raw.trim();
        if trimmed.get(..5).is_some_and(|p| p.eq_ignore_ascii_case("smtp:")) {
            push_addr(&trimmed[5..]);
        }
    }
    out
}
/// Controls when `fetch_graph_me` falls back from `$select=mail,userPrincipalName,proxyAddresses`
/// to the reduced `$select=mail,userPrincipalName` query.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum GraphMeFallback {
    /// Fall back only on HTTP 400 (`proxyAddresses` unsupported), preserving existing aliases on
    /// transient 5xx/429/timeout errors.
    OnlyOn400,
    /// Used solely when the sign-in ID token has no `@` address and `/me` must be read to recover
    /// the account email: retry reduced `/me` on any non-401 error while marking the result partial.
    AnyExcept401,
}
/// Reads Microsoft Graph `/me` for mailbox aliases. Returns `(payload, complete)`:
/// - `(me, true)` ONLY when `$select=mail,userPrincipalName,proxyAddresses` returns 200 AND
///   `me["proxyAddresses"].is_array()` (including explicitly empty `[]`, which replaces stored
///   proxies). A 200 response with omitted or `null` `proxyAddresses` returns `(me, false)` so
///   callers merge rather than wiping known proxy aliases.
/// - `(me, false)` when `fallback` permits retrying `$select=mail,userPrincipalName` and the
///   reduced call succeeds (partial snapshot; callers must merge into existing `providerAliases`
///   rather than replacing them).
/// - `Err(e)` otherwise without falling back.
pub(crate) fn fetch_graph_me(
    g: &super::graph::Graph,
    fallback: GraphMeFallback,
) -> Result<(Value, bool)> {
    match g.req(
        "GET",
        "/me",
        &[("$select", "mail,userPrincipalName,proxyAddresses")],
        None,
    ) {
        Ok(me) => {
            let complete = me["proxyAddresses"].is_array();
            Ok((me, complete))
        }
        Err(e) => {
            let allow_fallback = match fallback {
                GraphMeFallback::OnlyOn400 => super::graph::status_of(e.as_ref()) == Some(400),
                GraphMeFallback::AnyExcept401 => super::graph::status_of(e.as_ref()) != Some(401),
            };
            if allow_fallback {
                let me = g.req("GET", "/me", &[("$select", "mail,userPrincipalName")], None)?;
                Ok((me, false))
            } else {
                Err(e)
            }
        }
    }
}
/// Runs the browser sign-in and returns the account config with the
/// address, a stable identity and the tokens filled in.
pub fn sign_in(config: &Value, env: &Env, grant: Grant) -> Result<Value> {
    let client = client_id(config)?;
    let Grant { code, redirect, verifier } = grant;
    let req_scopes = exchange::interactive_scopes(config);
    let token = token_request(
        env,
        &[
            ("client_id", &client),
            ("grant_type", "authorization_code"),
            ("code", &code),
            ("redirect_uri", &redirect),
            ("code_verifier", &verifier),
            ("scope", &req_scopes),
            ("client_info", "1"),
        ],
    )?;
    let id = claims(token["id_token"].as_str().unwrap_or("").split('.').nth(1).unwrap_or(""));
    let info = claims(token["client_info"].as_str().unwrap_or(""));
    // The same identity MSAL used ("uid.utid"), so reconnecting finds the same mailbox.
    let home = match (info["uid"].as_str(), info["utid"].as_str()) {
        (Some(u), Some(t)) => format!("{u}.{t}"),
        _ => match (id["oid"].as_str(), id["tid"].as_str()) {
            (Some(o), Some(t)) => format!("{o}.{t}"),
            _ => return Err(crate::i18n::tr("Microsoft did not identify the account.").into()),
        },
    };
    let mut email = val(&id, "/preferred_username");
    let me_opt = if !email.contains('@') {
        let g = super::graph::Graph::new(token["access_token"].as_str().unwrap_or(""), env);
        let (me, complete) = fetch_graph_me(&g, GraphMeFallback::AnyExcept401)?;
        email = [val(&me, "/mail"), val(&me, "/userPrincipalName")]
            .into_iter()
            .find(|e| e.contains('@'))
            .unwrap_or_default();
        Some((me, complete))
    } else {
        // Best-effort read of own mailbox aliases from `/me` (covered by existing `User.Read`
        // scope; never requests new scopes and never fails sign-in if unavailable).
        let g = super::graph::Graph::new(token["access_token"].as_str().unwrap_or(""), env);
        fetch_graph_me(&g, GraphMeFallback::OnlyOn400).ok()
    };
    if email.is_empty() {
        return Err(crate::i18n::tr("Microsoft did not share this account's address.").into());
    }
    let provider_aliases = me_opt
        .as_ref()
        .map(|(me, complete)| (extract_graph_mailbox_aliases(me, &email), *complete));
    let requested_dir = config["directoryConsent"] == true;
    let expected_home = val(config, "/expectedHomeId");
    if config["exchangeConsent"].is_string() && expected_home.trim().is_empty() {
        return Err(crate::i18n::tr("Reconnect this Microsoft account first.").into());
    }
    if requested_dir && expected_home.trim().is_empty() {
        return Err(crate::i18n::tr(
            "Cannot verify account identity for directory photos. Reconnect this account first.",
        )
        .into());
    }
    if !expected_home.trim().is_empty() && !home.eq_ignore_ascii_case(expected_home.trim()) {
        return Err(crate::i18n::tr(if requested_dir {
            "Signed in with a different Microsoft account. Sign in with the selected account to enable directory photos."
        } else {
            "Signed in with a different Microsoft account. Sign in with the selected account."
        })
        .into());
    }
    let creds = credentials_with_scope(&token, None, None)?;
    let mut out = config.clone();
    let o = out.as_object_mut().ok_or("Invalid account settings.")?;
    o.remove("loginHint");
    o.remove("directoryConsent");
    o.remove("exchangeConsent");
    o.remove("priorScope");
    if o.remove("notesConsent") == Some(json!(true)) { o.insert("notesEnabled".into(), json!(true)); }
    o.remove("expectedHomeId");
    o.insert("email".into(), json!(email));
    if let Some((aliases, complete)) = provider_aliases {
        o.insert("providerAliases".into(), json!(aliases));
        o.insert(
            "providerAliasesFetchedAt".into(),
            json!(chrono::Utc::now().timestamp()),
        );
        if !complete {
            o.insert("providerAliasesPartial".into(), json!(true));
        }
    }
    o.insert("homeId".into(), json!(home));
    o.insert("oauth".into(), creds);
    // Best-effort fetch of verified tenant domains from `/organization` (covered by User.Read)
    // during work/school setup or reconnect so multi-domain tenants resolve directory photos
    // immediately without waiting for a mail sync. Never fails sign-in if unavailable.
    if crate::avatar::is_microsoft_work_account(&out) && !out["tenant"].is_object() {
        if let Ok(org) = super::graph::Graph::new(token["access_token"].as_str().unwrap_or(""), env)
            .organization()
        {
            if let Some(map) = out.as_object_mut() {
                map.insert("tenant".into(), org);
            }
        }
    }
    let granted_dir = has_directory_scope(&out);
    if granted_dir {
        if let Some(map) = out.as_object_mut() {
            map.remove("directoryConsentMissing");
        }
    } else if requested_dir {
        return Err(crate::i18n::tr(
            "Microsoft did not grant organisation directory permission (User.ReadBasic.All).",
        )
        .into());
    }
    Ok(out)
}
pub(super) fn usable(oauth: &Value) -> bool {
    oauth["accessToken"].as_str().is_some_and(|t| !t.is_empty())
        && oauth["expiresAt"].as_i64().unwrap_or(0) > chrono::Utc::now().timestamp() + 120
}

pub fn access(config: &Value, env: &Env) -> Result<Value> {
    access_for(config,env,SCOPES)
}
pub(super) fn notes_access(config:&Value,env:&Env)->Result<Value>{
    access_for(config,env,NOTES_SCOPES)
}
fn access_for(config:&Value,env:&Env,scopes:&str)->Result<Value>{
    let oauth = &config["oauth"];
    let refresh = oauth["refreshToken"].as_str().ok_or(EXPIRED)?;
    let prev_scope = oauth["scope"].as_str();
    let client = client_id(config)?;
    let ask = |scopes: &str| {
        token_request(
            env,
            &[
                ("client_id", &client),
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("scope", scopes),
            ],
        )
    };
    let wanted = exchange::with_granted(prev_scope.unwrap_or_default(), scopes, None);
    let token = match ask(&wanted) {
        // A shared permission an administrator took back must not end the
        // user's own mail: ask again without the shared ones.
        Err(e) if wanted != scopes && e.to_string() == EXPIRED => ask(scopes)?,
        other => other?,
    };
    credentials_with_scope(&token, Some(refresh), prev_scope)
}

/// Incrementally requests `User.ReadBasic.All` when fetching an organisation
/// directory photo. Mailboxes signed in without directory consent receive
/// `DIRECTORY_NEEDS_CONSENT` without affecting normal mail sync.
pub fn directory_access(config: &Value, env: &Env) -> Result<Value> {
    let oauth = &config["oauth"];
    let refresh = oauth["refreshToken"].as_str().ok_or(EXPIRED)?;
    let prev_scope = oauth["scope"].as_str();
    let client = client_id(config)?;
    let token = token_request(
        env,
        &[
            ("client_id", &client),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("scope", DIRECTORY_SCOPES),
        ],
    )
    .map_err(|e| if e.to_string() == EXPIRED { DIRECTORY_NEEDS_CONSENT.into() } else { e })?;
    credentials_with_scope(&token, Some(refresh), prev_scope)
}

/// Typed error indicating that an OAuth permission/consent prompt (reconnect) is required.
#[derive(Debug)]
pub struct ConsentRequired(pub String);
impl std::fmt::Display for ConsentRequired {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ConsentRequired {}
pub fn is_consent_required(e: &(dyn std::error::Error + 'static)) -> bool {
    e.is::<ConsentRequired>() || e.source().is_some_and(is_consent_required)
}

/// A fresh access token that may also manage mailbox settings (automatic
/// replies, server rules or Outlook categories), with the new credentials to store. Always
/// refreshed: a cached token may predate the permission. A mailbox signed in
/// before Bareed asked for that permission is told to reconnect with
/// `needs_consent`; its other work is unaffected.
pub fn settings_access(config: &Value, env: &Env, needs_consent: &str) -> Result<Value> {
    let oauth = &config["oauth"];
    let refresh = oauth["refreshToken"].as_str().ok_or(EXPIRED)?;
    let prev_scope = oauth["scope"].as_str();
    let client = client_id(config)?;
    let token = token_request(
        env,
        &[
            ("client_id", &client),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("scope", SETTINGS_SCOPES),
        ],
    )
    .map_err(|e| {
        if e.to_string() == EXPIRED {
            ConsentRequired(needs_consent.to_owned()).into()
        } else {
            e
        }
    })?;
    credentials_with_scope(&token, Some(refresh), prev_scope)
}

#[cfg(test)]
pub mod tests {
    use super::*;
    /// Stands in for the browser: signs in at once and follows the redirect.
    pub fn follow_redirect(url: &str) -> Result<()> {
        let params = query(url.split_once('?').map(|(_, q)| q).unwrap_or(""));
        let get = |k: &str| params.iter().find(|(n, _)| n == k).map(|(_, v)| v.clone()).unwrap_or_default();
        let target = format!(
            "{}/?code=fixture-code&state={}",
            get("redirect_uri").replace("localhost", "127.0.0.1"),
            enc(&get("state"))
        );
        std::thread::spawn(move || {
            let _ = net::http(10, false).get(&target).call();
        });
        Ok(())
    }
    #[test]
    fn handoff_real_redirect_passes_idle_and_partial_connections() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let _empty = TcpStream::connect(addr).unwrap();
        let mut partial = TcpStream::connect(addr).unwrap();
        partial.write_all(b"GET /?state=current&code=truncated").unwrap();
        let mut browser = TcpStream::connect(addr).unwrap();
        browser.write_all(b"GET /?state=current&code=real HTTP/1.1\r\n\r\n").unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        assert_eq!(wait_for_code("Google", &[listener], "current", deadline, || Ok(())).unwrap(), "real");
        assert!(Instant::now() < deadline);
    }

    #[test]
    fn handoff_redirect_split_over_reads_after_favicon_and_stale_tab() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let _idle = TcpStream::connect(addr).unwrap();
        let mut favicon = TcpStream::connect(addr).unwrap();
        let mut stale = TcpStream::connect(addr).unwrap();
        favicon.write_all(b"GET /favicon.ico HTTP/1.1\r\n\r\n").unwrap();
        stale.write_all(b"GET /?state=old&code=stale HTTP/1.1\r\n\r\n").unwrap();
        let mut browser = TcpStream::connect(addr).unwrap();
        browser.write_all(b"GET /?state=current&code=par").unwrap();
        let mut polls = 0;
        let end = Instant::now() + Duration::from_secs(3);
        let code = wait_for_code("Google", &[listener], "current", end, || {
            polls += 1;
            // Leave idle polling passes between fragments.
            if polls == 8 {
                browser.write_all(b"tial HTTP/1.1\r\nHost: localhost\r\n")?;
            }
            if polls == 10 {
                browser.write_all(b"\r\n")?;
            }
            Ok(())
        }).unwrap();
        assert_eq!(code, "partial");
        for mut socket in [favicon, stale] {
            let mut reply = String::new();
            socket.read_to_string(&mut reply).unwrap();
            let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
            assert!(headers.starts_with("HTTP/1.1 404"));
            assert!(headers.lines().any(|line| line == format!("Content-Length: {}", body.len())));
            assert!(body.ends_with("</html>"));
        }
    }

    #[test]
    fn handoff_large_cookie_preserves_complete_request_line() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let mut browser = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let mut request = b"GET /?state=current&code=large HTTP/1.1\r\nCookie: ".to_vec();
        request.resize(20 * 1024, b'x');
        request.extend_from_slice(b"\r\n\r\n");
        browser.write_all(&request).unwrap();
        let end = Instant::now() + Duration::from_secs(3);
        assert_eq!(wait_for_code("Google", &[listener], "current", end, || Ok(())).unwrap(), "large");
        browser.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
        let mut reply = String::new();
        browser.read_to_string(&mut reply).unwrap();
        let (headers, body) = reply.split_once("\r\n\r\n").unwrap();
        assert!(headers.starts_with("HTTP/1.1 200"));
        assert!(headers.lines().any(|line| line == format!("Content-Length: {}", body.len())));
        assert!(body.contains("Sign-in received") && body.ends_with("</html>"));
    }

    #[test]
    fn handoff_microsoft_retries_an_ipv6_port_collision() {
        if TcpListener::bind(("::1", 0)).is_err() { return; }
        let mut occupied = None;
        let pair = loopback(true, |port| {
            if occupied.is_none() {
                occupied = Some(TcpListener::bind(("::1", port))?);
            }
            TcpListener::bind(("::1", port))
        }).unwrap();
        assert_ne!(occupied.unwrap().local_addr().unwrap().port(), pair[0].local_addr().unwrap().port());
        assert_eq!(pair.len(), 2);
        assert_eq!(pair[0].local_addr().unwrap().port(), pair[1].local_addr().unwrap().port());
    }

    #[test]
    fn handoff_only_uses_ipv4_alone_when_ipv6_is_unavailable() {
        use std::io::ErrorKind::{AddrInUse, AddrNotAvailable};
        assert!(loopback(true, |_| Err(AddrInUse.into())).is_err());
        let pair = loopback(true, |_| Err(AddrNotAvailable.into())).unwrap();
        assert_eq!(pair.len(), 1);
        assert!(pair[0].local_addr().unwrap().is_ipv4());
        #[cfg(windows)]
        let unsupported = 10043;
        #[cfg(unix)]
        let unsupported = libc::EPROTONOSUPPORT;
        let pair = loopback(true, |_| Err(std::io::Error::from_raw_os_error(unsupported))).unwrap();
        assert_eq!(pair.len(), 1);
    }

    #[test]
    fn handoff_ipv6_redirect_passes_idle_ipv4_listener() {
        let v4 = TcpListener::bind("127.0.0.1:0").unwrap();
        let Ok(v6) = TcpListener::bind(("::1", v4.local_addr().unwrap().port())) else { return };
        v4.set_nonblocking(true).unwrap();
        v6.set_nonblocking(true).unwrap();
        let _idle = TcpStream::connect(v4.local_addr().unwrap()).unwrap();
        let mut browser = TcpStream::connect(v6.local_addr().unwrap()).unwrap();
        browser.write_all(b"GET /?state=current&code=ipv6 HTTP/1.1\r\n\r\n").unwrap();
        let end = Instant::now() + Duration::from_secs(2);
        assert_eq!(wait_for_code("Microsoft", &[v4, v6], "current", end, || Ok(())).unwrap(), "ipv6");
    }

    #[test]
    fn handoff_services_redirect_before_browser_launcher_returns() {
        let env = Env {
            https_only: false,
            browser: |url| {
                let params: std::collections::HashMap<_, _> = query(url.split_once('?').unwrap().1).into_iter().collect();
                let target = format!("{}/?code=ok&state={}", params["redirect_uri"], params["state"]);
                net::http(2, false).get(&target).call()?;
                Ok(())
            },
            ..Env::default()
        };
        let grant = browser_grant(&json!({"google":true}), &env, || false).unwrap();
        assert_eq!(grant.code.as_str(), "ok");
    }

    pub fn pending_browser(attempt: crate::jobs::SignIn) -> (std::net::SocketAddr, std::thread::JoinHandle<std::result::Result<String, String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let waiting = std::thread::spawn(move || {
            let end = Instant::now() + Duration::from_secs(3);
            wait_for_code("Google", &[listener], "current", end, || {
                if attempt.cancelled() { Err("Sign-in was cancelled.".into()) } else { Ok(()) }
            }).map_err(|e| e.to_string())
        });
        (addr, waiting)
    }

    #[test]
    fn handoff_cancel_closes_port_and_rejects_late_redirect() {
        let attempt = crate::jobs::SignIn::default();
        let (addr, waiting) = pending_browser(attempt.clone());
        let _idle = TcpStream::connect(addr).unwrap();
        let start = Instant::now();
        assert!(attempt.cancel());
        let err = waiting.join().unwrap().unwrap_err();
        assert!(err.contains("cancelled") && start.elapsed() < Duration::from_secs(1));
        assert!(TcpStream::connect_timeout(&addr, Duration::from_millis(200)).is_err());
    }

    #[test]
    fn handoff_browser_does_not_claim_success_before_exchange() {
        assert!(!sign_in_page("Google", Outcome::Received, "").contains("You're signed in"));
        assert_eq!(SIGN_IN_WAIT, Duration::from_secs(600));
    }

    #[test]
    fn pkce_challenge_matches_rfc7636() {
        // RFC 7636 appendix B.
        let v = "dBjftJeZ4CVP-mB92K27uhbUJU1p1r_wW1gFWFOEjXk";
        assert_eq!(URL64.encode(Sha256::digest(v.as_bytes())), "E9Melhoa2OwvFrEMTJguCHaoeK1t8URWbuGJSstw-cM");
        let (a, b) = pkce().unwrap();
        assert_eq!(a.len(), 43);
        assert_ne!(a.as_str(), b);
    }
    #[test]
    fn empty_tokens_are_absent() {
        assert!(credentials(&json!({"access_token":"","refresh_token":"r"}), None).is_err());
        let reply = json!({"access_token":"a","refresh_token":""});
        assert!(credentials(&reply, None).is_err());
        assert_eq!(credentials(&reply, Some("previous")).unwrap()["refreshToken"], "previous");
    }
    #[test]
    fn reads_claims_and_queries() {
        let part = URL64.encode(br#"{"oid":"o","tid":"t","preferred_username":"me@outlook.com"}"#);
        assert_eq!(claims(&part)["preferred_username"], "me@outlook.com");
        assert_eq!(claims("!!"), Value::Null);
        assert_eq!(
            query("code=a%2Bb&state=x+y&error"),
            [("code".into(), "a+b".into()), ("state".into(), "x y".into()), ("error".into(), "".into())]
        );
    }
}

#[cfg(test)]
mod page_tests {
    use super::*;

    #[test]
    fn sign_in_pages_say_what_happened_and_escape_microsofts_reason() {
        let ok = sign_in_page("Microsoft", Outcome::Received, "");
        assert!(ok.contains("Sign-in received") && ok.contains("go back to Bareed"));
        assert!(!ok.contains("<script"), "no scripts on the page");
        let bad = sign_in_page("Microsoft", Outcome::Stopped, "AADSTS65004: User declined <consent> & \"left\"");
        assert!(bad.contains("Sign-in didn't finish"));
        assert!(bad.contains("&lt;consent&gt; &amp; &quot;left&quot;"));
        assert!(!bad.contains("<consent>"));
        assert!(sign_in_page("Microsoft", Outcome::Stopped, "").contains("Nothing was changed"));
        assert!(sign_in_page("Microsoft", Outcome::Unknown, "").contains("isn't part of the current sign-in"));
    }
}
