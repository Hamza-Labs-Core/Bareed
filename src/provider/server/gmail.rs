//! Gmail filters (`users.settings.filters`) and automatic replies
//! (`users.settings.vacation`) through the Gmail API.
//!
//! Gmail filters have no update call. An edit creates the new filter first
//! and deletes the old one only after that succeeded, so a failure part way
//! never loses the user's filter.
use super::*;
use crate::provider::{google, net, oauth, Env, Io};

pub(in crate::provider) const API: &str = "https://gmail.googleapis.com/gmail/v1/users/me";
const MAX_REPLY: u64 = 8 * 1024 * 1024;
use crate::server_rules::OLD_FILTER_KEPT;

/// Gmail answered with a status outside 2xx.
#[derive(Debug)]
pub(in crate::provider) struct Status(pub(in crate::provider) u16, pub(in crate::provider) String);
impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Gmail returned HTTP {}.", self.0)?;
        if !self.1.is_empty() {
            write!(f, " {}", self.1)?;
        }
        Ok(())
    }
}
impl std::error::Error for Status {}
pub(in crate::provider) fn status_of(e: &(dyn std::error::Error + 'static)) -> Option<u16> {
    e.downcast_ref::<Status>().map(|s| s.0)
}

/// The updated filter was created, but the old one is still there. Not a
/// "nothing changed" error: `server::execute` reports it as a partial update
/// and the reload shows both filters.
#[derive(Debug)]
pub(in crate::provider) struct OldFilterKept {
    /// The new filter's ID, when Gmail returned one.
    pub(in crate::provider) created_id: Option<String>,
    /// Why deleting the old filter failed.
    pub(in crate::provider) error: String,
}
impl std::fmt::Display for OldFilterKept {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(OLD_FILTER_KEPT)?;
        if !self.error.is_empty() {
            write!(f, " {}", self.error)?;
        }
        Ok(())
    }
}
impl std::error::Error for OldFilterKept {}

/// A Gmail account added with an app password: IMAP only, no Gmail API token.
pub(in crate::provider) fn app_password_host(c: &Value) -> bool {
    c["google"] != true
        && matches!(
            val(c, "/imapHost").to_ascii_lowercase().as_str(),
            "imap.gmail.com" | "imap.googlemail.com"
        )
}

fn base(c: &Value, env: &Env) -> String {
    if cfg!(test) && !env.https_only {
        if let Some(b) = c["testEnv"]["gmail"].as_str() {
            return b.trim_end_matches('/').to_owned();
        }
    }
    API.to_owned()
}

fn capabilities(labels: Option<&Value>) -> Value {
    json!({
        "gmail": true,
        "reorder": false,
        "toggle": false,
        "labels": labels.cloned().unwrap_or_else(|| json!({})),
    })
}

fn consent(kind: &str) -> Result<Value> {
    if matches!(kind, "list" | "check" | "") {
        return Err(oauth::ConsentRequired(crate::server_rules::CONSENT.to_owned()).into());
    }
    Ok(not_applied_json(
        capabilities(None),
        crate::server_rules::CONSENT,
        true,
    ))
}

/// Runs one server-rules request for a Gmail account signed in with Google.
pub(in crate::provider) fn run(
    c: &mut Value,
    change: &Value,
    io: &mut Io,
    env: &Env,
) -> Result<Value> {
    let kind = val(change, "/kind");
    if !google::has_filters_scope(c) {
        return consent(&kind);
    }
    if !oauth::usable(&c["oauth"]) {
        io.refresh(c, false, |cfg| google::refresh(cfg, env))?;
        if !google::has_filters_scope(c) {
            return consent(&kind);
        }
    }
    match execute(&mut GmailRules::new(c, env), change) {
        // Only a read can be retried. A write is never replayed.
        Err(e)
            if status_of(e.as_ref()) == Some(401) && matches!(kind.as_str(), "list" | "check") =>
        {
            io.refresh(c, false, |cfg| google::refresh(cfg, env))?;
            execute(&mut GmailRules::new(c, env), change)
        }
        result => result,
    }
}

/// Gmail's automatic replies, after `change` if there is one. They need the
/// same permission as filters; a sign-in without it is asked for before
/// anything reaches Gmail.
pub(in crate::provider) fn vacation(
    c: &mut Value,
    change: Option<&Value>,
    io: &mut Io,
    env: &Env,
) -> Result<Value> {
    let consent = || oauth::ConsentRequired(crate::autoreply::GMAIL_NEEDS_CONSENT.to_owned());
    if !google::has_filters_scope(c) {
        return Err(consent().into());
    }
    if !oauth::usable(&c["oauth"]) {
        io.refresh(c, false, |cfg| google::refresh(cfg, env))?;
        if !google::has_filters_scope(c) {
            return Err(consent().into());
        }
    }
    let result = match vacation_once(&GmailRules::new(c, env), change) {
        // The whole setting is replaced, so saving it twice does no harm.
        Err(e) if status_of(e.as_ref()) == Some(401) => {
            io.refresh(c, false, |cfg| google::refresh(cfg, env))?;
            vacation_once(&GmailRules::new(c, env), change)
        }
        result => result,
    };
    result.map_err(|e| {
        if oauth::is_consent_required(e.as_ref()) {
            consent().into()
        } else {
            e
        }
    })
}
fn vacation_once(gmail: &GmailRules, change: Option<&Value>) -> Result<Value> {
    const PATH: &str = "/settings/vacation";
    let current = gmail.call("GET", PATH, None)?;
    let Some(change) = change else {
        return Ok(crate::autoreply::from_gmail(&current));
    };
    let next = crate::autoreply::to_gmail(change, &current)?;
    let saved = gmail.call("PUT", PATH, Some(&next))?;
    tracing::info!(
        event = "vacation.gmail.saved",
        enabled = next["enableAutoReply"] == true
    );
    let saved = if saved.is_object() { saved } else { next };
    Ok(crate::autoreply::from_gmail(&saved))
}

/// The addresses Gmail lets this account send from, and their names. Only
/// those whose owner has confirmed them; the account's own has just a name.
/// The permission to read and send mail covers this list.
pub(in crate::provider) fn send_as(
    c: &mut Value,
    io: &mut Io,
    env: &Env,
) -> Result<(Vec<String>, Value)> {
    if !oauth::usable(&c["oauth"]) {
        io.refresh(c, false, |cfg| google::refresh(cfg, env))?;
    }
    const PATH: &str = "/settings/sendAs";
    let list = match GmailRules::new(c, env).call("GET", PATH, None) {
        Err(e) if status_of(e.as_ref()) == Some(401) => {
            io.refresh(c, false, |cfg| google::refresh(cfg, env))?;
            GmailRules::new(c, env).call("GET", PATH, None)?
        }
        reply => reply?,
    };
    let (mut aliases, mut names) = (vec![], json!({}));
    for one in list["sendAs"].as_array().into_iter().flatten() {
        let own = one["isPrimary"] == true;
        if !own && one["verificationStatus"] != "accepted" {
            continue;
        }
        let Some(address) = crate::junk::normalize_address(&val(one, "/sendAsEmail")) else {
            continue;
        };
        names[&address] = json!(val(one, "/displayName"));
        if !own && !aliases.contains(&address) {
            aliases.push(address);
        }
    }
    Ok((aliases, names))
}

pub(super) struct GmailRules {
    agent: ureq::Agent,
    base: String,
    token: String,
    labels: Option<Value>,
}
impl GmailRules {
    fn new(c: &Value, env: &Env) -> Self {
        Self {
            agent: net::http(30, env.https_only),
            base: base(c, env),
            token: val(c, "/oauth/accessToken"),
            labels: None,
        }
    }
    fn call(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let url = format!("{}{path}", self.base);
        let auth = format!("Bearer {}", self.token);
        let json = body.map(Value::to_string).unwrap_or_else(|| "{}".into());
        let reply = match method {
            "GET" => self.agent.get(&url).header("Authorization", &auth).call(),
            "DELETE" => self
                .agent
                .delete(&url)
                .header("Authorization", &auth)
                .call(),
            "POST" => self
                .agent
                .post(&url)
                .header("Authorization", &auth)
                .content_type("application/json")
                .send(json.as_bytes()),
            "PUT" => self
                .agent
                .put(&url)
                .header("Authorization", &auth)
                .content_type("application/json")
                .send(json.as_bytes()),
            _ => return Err(PreWriteError("Unsupported request.".into()).into()),
        };
        let mut reply = reply?;
        let status = reply.status().as_u16();
        let bytes = reply
            .body_mut()
            .with_config()
            .limit(MAX_REPLY)
            .read_to_vec()?;
        let parsed = if bytes.is_empty() {
            Some(Value::Null)
        } else {
            serde_json::from_slice::<Value>(&bytes).ok()
        };
        if !(200..300).contains(&status) {
            let body = parsed.unwrap_or(Value::Null);
            if status == 403 && insufficient_scope(&body) {
                return Err(oauth::ConsentRequired(crate::server_rules::CONSENT.to_owned()).into());
            }
            return Err(Status(status, reason(&body)).into());
        }
        parsed.ok_or_else(|| "Gmail returned a response Bareed couldn't read.".into())
    }
    fn path(id: &str) -> String {
        format!("/settings/filters/{}", graph::quote(id))
    }
    fn load_labels(&mut self) {
        if self.labels.is_some() {
            return;
        }
        // Label names only make filters readable. A failure leaves IDs shown.
        let Ok(reply) = self.call("GET", "/labels", None) else {
            return;
        };
        let mut map = serde_json::Map::new();
        for l in reply["labels"].as_array().into_iter().flatten() {
            let (id, name) = (val(l, "/id"), val(l, "/name"));
            if !id.is_empty() {
                map.insert(
                    id,
                    json!(if name.is_empty() { val(l, "/id") } else { name }),
                );
            }
        }
        self.labels = Some(Value::Object(map));
    }
}
/// Google reports a missing scope as 403 with `ACCESS_TOKEN_SCOPE_INSUFFICIENT`
/// (or the older `insufficientPermissions` reason).
fn insufficient_scope(body: &Value) -> bool {
    body.to_string()
        .to_ascii_lowercase()
        .contains("insufficient")
}
fn reason(body: &Value) -> String {
    let e = &body["error"];
    e["errors"][0]["reason"]
        .as_str()
        .or_else(|| e["status"].as_str())
        .unwrap_or_default()
        .chars()
        .take(120)
        .collect()
}
/// Only the fields Gmail accepts on create; never an ID from a copied filter.
fn filter_body(rule: &Value) -> Result<Value> {
    let criteria = rule["criteria"].clone();
    let action = rule["action"].clone();
    if !criteria.is_object() || !action.is_object() {
        return Err(PreWriteError("Invalid rule".into()).into());
    }
    Ok(json!({"criteria": criteria, "action": action}))
}
impl ServerRules for GmailRules {
    fn capabilities(&self) -> Value {
        capabilities(self.labels.as_ref())
    }
    fn list(&mut self) -> Result<Vec<Value>> {
        let reply = self.call("GET", "/settings/filters", None)?;
        self.load_labels();
        // An account without filters answers `{}`.
        Ok(reply["filter"].as_array().cloned().unwrap_or_default())
    }
    fn get(&mut self, id: &str) -> Result<Value> {
        match self.call("GET", &Self::path(id), None) {
            Err(e) if status_of(e.as_ref()) == Some(404) => Err(Changed.into()),
            other => other,
        }
    }
    fn create(&mut self, rule: &Value) -> Result<Option<String>> {
        let body = filter_body(rule)?;
        let created = self.call("POST", "/settings/filters", Some(&body))?;
        let id = identity(&created).to_owned();
        Ok((!id.is_empty()).then_some(id))
    }
    fn update(&mut self, old: &Value, patch: &Value) -> Result<()> {
        let pick = |key: &str| {
            patch
                .get(key)
                .filter(|v| v.is_object())
                .unwrap_or(&old[key])
                .clone()
        };
        let next = json!({"criteria": pick("criteria"), "action": pick("action")});
        if next["criteria"] == old["criteria"] && next["action"] == old["action"] {
            return Ok(());
        }
        // Gmail has no update: create the new filter first, then remove the old.
        let created_id = self.create(&next)?;
        match self.delete(identity(old)) {
            Ok(()) => Ok(()),
            Err(e) if status_of(e.as_ref()) == Some(404) => Ok(()),
            Err(e) => Err(OldFilterKept {
                created_id,
                error: e.to_string(),
            }
            .into()),
        }
    }
    fn delete(&mut self, id: &str) -> Result<()> {
        self.call("DELETE", &Self::path(id), None)?;
        Ok(())
    }
    fn reorder(&mut self, _: &str, _: u64) -> Result<()> {
        Err(PreWriteError("Gmail filters can't be reordered.".into()).into())
    }
    fn set_enabled(&mut self, _: &str, _: bool) -> Result<()> {
        Err(
            PreWriteError("Gmail filters can't be turned off. Delete the filter instead.".into())
                .into(),
        )
    }
}
