//! Sieve scripts (RFC 9661) and vacation replies (RFC 8621) over JMAP, for a
//! mail server that offers them there and not over ManageSieve.
//!
//! The mailbox's sign-in only ever goes to the mail server itself: every
//! address the server names must be on that host.
use super::*;
use crate::provider::{net, Env};
use base64::{engine::general_purpose::STANDARD, Engine};
use url::Url;
use zeroize::Zeroizing;

const CORE: &str = "urn:ietf:params:jmap:core";
const SIEVE: &str = "urn:ietf:params:jmap:sieve";
const VACATION: &str = "urn:ietf:params:jmap:vacationresponse";
const LIMIT: u64 = 8 * 1024 * 1024;
const MAX_SCRIPTS: usize = 256;

/// The server answered with a status outside 2xx.
#[derive(Debug)]
struct Status(u16);
impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "The mail server returned HTTP {}.", self.0)
    }
}
impl std::error::Error for Status {}

/// The account that has `capability`, and what it says of it.
pub(super) fn offered(session: &Value, capability: &str) -> Option<(String, Value)> {
    session["capabilities"].get(capability)?;
    let id = session["primaryAccounts"][capability].as_str()?;
    let said = session["accounts"][id]["accountCapabilities"].get(capability)?;
    Some((id.to_owned(), said.clone()))
}
/// What Bareed's rule editor may use, as a ManageSieve server says it.
pub(super) fn capabilities(said: &Value) -> Value {
    let extensions: Vec<String> = said["sieveExtensions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|e| Some(e.as_str()?.to_ascii_lowercase()))
        .collect();
    json!({"sieve":extensions.join(" "),"singleActive":true,"checkScript":true,"jmap":true})
}
/// JMAP's VacationResponse as Bareed keeps automatic replies.
pub(super) fn from_vacation(reply: &Value) -> Value {
    let time = |key: &str| {
        reply[key]
            .as_str()
            .map(|t| t.trim_end_matches('Z').to_owned())
    };
    let (from, to) = (time("fromDate"), time("toDate"));
    let html = val(reply, "/htmlBody");
    let text = if html.trim().is_empty() {
        val(reply, "/textBody")
    } else {
        crate::autoreply::plain(&html)
    };
    let mut out = json!({
        "status": "disabled",
        "mailboxTimeZone": "UTC",
        "canSchedule": true,
        // One of the two times is enough.
        "openEnded": true,
        "internalReplyMessage": text,
    });
    if reply["isEnabled"] != true {
        return out;
    }
    out["status"] = json!("alwaysEnabled");
    if from.is_some() || to.is_some() {
        out["status"] = json!("scheduled");
        // A side the server leaves open is null, as from Gmail.
        let pair = |at: Option<String>| match at {
            Some(at) => json!({"dateTime":at,"timeZone":"UTC"}),
            None => Value::Null,
        };
        out["scheduledStartDateTime"] = pair(from);
        out["scheduledEndDateTime"] = pair(to);
    }
    out
}
/// The change to VacationResponse that makes it `setting`.
pub(super) fn to_vacation(setting: &Value) -> Result<Value> {
    if setting["status"] == "disabled" {
        return Ok(json!({"isEnabled":false}));
    }
    let message = val(setting, "/internalReplyMessage");
    if message.trim().is_empty() {
        return Err(crate::i18n::tr("Write the automatic reply.").into());
    }
    let (mut from, mut to) = (Value::Null, Value::Null);
    if setting["status"] == "scheduled" {
        // One of the times is enough, as for Gmail.
        crate::autoreply::check_gmail(setting)?;
        let at = |key: &str| crate::autoreply::pair_instant(&setting[key]);
        let (start, end) = (at("scheduledStartDateTime"), at("scheduledEndDateTime"));
        if let (Some(start), Some(end)) = (start, end) {
            if end <= start {
                return Err(crate::i18n::tr("Automatic replies must end after they start.").into());
            }
        }
        for (key, found) in [
            ("scheduledStartDateTime", start),
            ("scheduledEndDateTime", end),
        ] {
            if found.is_none() && !setting[key].is_null() {
                return Err(crate::i18n::tr(
                    "Enter when automatic replies start and end, with a time zone.",
                )
                .into());
            }
        }
        let utc = |t: Option<chrono::DateTime<chrono::Utc>>| {
            t.map_or(Value::Null, |t| {
                json!(t.format("%Y-%m-%dT%H:%M:%SZ").to_string())
            })
        };
        (from, to) = (utc(start), utc(end));
    }
    Ok(json!({
        "isEnabled": true,
        "fromDate": from,
        "toDate": to,
        "textBody": message.replace("**", ""),
        "htmlBody": crate::autoreply::html(&message),
    }))
}

pub(super) struct Jmap {
    agent: ureq::Agent,
    auth: Zeroizing<String>,
    root: Url,
    session: Value,
}
impl Jmap {
    /// The server's JMAP service. None when it has none, or won't let this
    /// sign-in use it.
    pub(super) fn open(c: &Value, env: &Env) -> Result<Option<Self>> {
        let Some(root) = root(c, env) else {
            return Ok(None);
        };
        let token = c["oauth"]["accessToken"].as_str().unwrap_or_default();
        let auth = Zeroizing::new(if token.is_empty() {
            let Some(password) = c["password"].as_str().filter(|p| !p.is_empty()) else {
                return Ok(None);
            };
            let pair = Zeroizing::new(format!("{}:{password}", val(c, "/username")));
            format!("Basic {}", STANDARD.encode(pair.as_bytes()))
        } else {
            format!("Bearer {token}")
        });
        let agent = net::http(20, env.https_only);
        let mut at = root.join("/.well-known/jmap")?;
        for _ in 0..3 {
            let mut reply = agent
                .get(at.as_str())
                .header("Authorization", auth.as_str())
                .call()?;
            let status = reply.status().as_u16();
            if (300..400).contains(&status) {
                let next = reply
                    .headers()
                    .get("location")
                    .and_then(|l| l.to_str().ok())
                    .and_then(|l| at.join(l).ok())
                    .filter(|next| same_server(&root, next));
                let Some(next) = next else {
                    return Ok(None);
                };
                at = next;
                continue;
            }
            if status != 200 {
                tracing::debug!(event = "jmap.session", status, "No JMAP service");
                return Ok(None);
            }
            let bytes = reply.body_mut().with_config().limit(LIMIT).read_to_vec()?;
            let session: Value = match serde_json::from_slice(&bytes) {
                Ok(v) => v,
                // A web page, not a JMAP session.
                Err(_) => return Ok(None),
            };
            tracing::info!(
                event = "jmap.session",
                status,
                sieve = offered(&session, SIEVE).is_some(),
                vacation = offered(&session, VACATION).is_some(),
                "Read what the server's JMAP service offers"
            );
            return Ok(Some(Self {
                agent,
                auth,
                root: at,
                session,
            }));
        }
        Ok(None)
    }
    pub(super) fn rules(self) -> Option<Scripts> {
        let (account, said) = offered(&self.session, SIEVE)?;
        Some(Scripts {
            capabilities: capabilities(&said),
            jmap: self,
            account,
            state: None,
            seen: None,
        })
    }
    /// The address the session names under `key`, with its `{}` parts put in.
    fn address(&self, key: &str, parts: &[(&str, &str)]) -> Result<Url> {
        let mut address = val(&self.session, &format!("/{key}"));
        for (name, value) in parts {
            address = address.replace(&format!("{{{name}}}"), &graph::quote(value));
        }
        let url = self.root.join(&address)?;
        if address.is_empty() || !same_server(&self.root, &url) {
            return Err("The mail server's JMAP service is on another host.".into());
        }
        Ok(url)
    }
    fn send(&self, url: &Url, kind: &str, body: Option<&[u8]>) -> Result<Vec<u8>> {
        let auth = self.auth.as_str();
        let mut reply = match body {
            Some(body) => self
                .agent
                .post(url.as_str())
                .header("Authorization", auth)
                .content_type(kind)
                .send(body)?,
            None => self
                .agent
                .get(url.as_str())
                .header("Authorization", auth)
                .call()?,
        };
        let status = reply.status().as_u16();
        if !(200..300).contains(&status) {
            return Err(Status(status).into());
        }
        Ok(reply.body_mut().with_config().limit(LIMIT).read_to_vec()?)
    }
    /// One method call's answer.
    fn call(&self, using: &str, method: &str, args: Value) -> Result<Value> {
        let started = std::time::Instant::now();
        let request = json!({"using":[CORE,using],"methodCalls":[[method,args,"0"]]});
        let reply = self.address("apiUrl", &[]).and_then(|url| {
            self.send(
                &url,
                "application/json",
                Some(request.to_string().as_bytes()),
            )
        });
        tracing::debug!(
            event = "jmap.call",
            method,
            success = reply.is_ok(),
            milliseconds = started.elapsed().as_millis() as u64
        );
        let mut reply: Value = serde_json::from_slice(&reply?)?;
        let mut first = reply["methodResponses"][0].take();
        if first[0] == method {
            return Ok(first[1].take());
        }
        if first[1]["type"] == "stateMismatch" {
            return Err(Changed.into());
        }
        Err(refused(&first[1]).into())
    }
}
/// The mail server's own address. In tests only a server that is named.
fn root(c: &Value, env: &Env) -> Option<Url> {
    if c["provider"] != "imap" || c["google"] == true {
        return None;
    }
    #[cfg(test)]
    if !env.https_only {
        return Url::parse(c["testEnv"]["jmap"].as_str()?).ok();
    }
    let _ = env;
    let host = val(c, "/imapHost").to_ascii_lowercase();
    if host.is_empty() || matches!(host.as_str(), "imap.gmail.com" | "imap.googlemail.com") {
        return None;
    }
    Url::parse(&format!("https://{host}/")).ok()
}
fn same_server(root: &Url, url: &Url) -> bool {
    root.scheme() == url.scheme()
        && root.host_str() == url.host_str()
        // Another port is another service.
        && root.port_or_known_default() == url.port_or_known_default()
        && url.username().is_empty()
        && url.password().is_none()
}
/// Why the server turned a request down, in its own words.
fn refused(error: &Value) -> ExplicitNo {
    let said = val(error, "/description");
    let said = if said.is_empty() {
        val(error, "/type")
    } else {
        said
    };
    ExplicitNo(said.chars().take(200).collect())
}

/// Bareed names a script by its name, as ManageSieve does.
pub(super) struct Scripts {
    jmap: Jmap,
    account: String,
    capabilities: Value,
    /// What the list was when last read: a change is made only to that.
    state: Option<Value>,
    /// The script that was last read by its name, and the state it had then.
    seen: Option<(Value, Option<Value>)>,
}
impl Scripts {
    fn all(&mut self) -> Result<Vec<Value>> {
        let args = json!({"accountId":self.account,"ids":null});
        let mut reply = self.jmap.call(SIEVE, "SieveScript/get", args)?;
        let list = reply["list"].take();
        let list = list.as_array().cloned().unwrap_or_default();
        if list.len() > MAX_SCRIPTS {
            return Err("Too many Sieve scripts".into());
        }
        self.state = Some(reply["state"].take()).filter(Value::is_string);
        Ok(list)
    }
    fn found(&mut self, name: &str) -> Result<Value> {
        let all = self.all()?;
        all.into_iter()
            .find(|s| s["name"] == name)
            .ok_or_else(|| Changed.into())
    }
    /// The script a change is for. One that was compared with what the reader
    /// changed is not read again: the server then refuses the change if
    /// anything was changed since.
    fn target(&mut self, name: &str) -> Result<Value> {
        match self.seen.take() {
            Some((script, state)) if script["name"] == name => {
                self.state = state;
                Ok(script)
            }
            _ => self.found(name),
        }
    }
    fn read(&self, script: &Value) -> Result<Value> {
        let (blob, name) = (val(script, "/blobId"), val(script, "/name"));
        let url = self.jmap.address(
            "downloadUrl",
            &[
                ("accountId", self.account.as_str()),
                ("blobId", blob.as_str()),
                ("name", "script.siv"),
                ("type", "application/sieve"),
            ],
        )?;
        let text = String::from_utf8(self.jmap.send(&url, "", None)?)?;
        let structured = crate::server_rules::Script::parse(&text).is_ok();
        Ok(
            json!({"script":text,"id":name,"enabled":script["isActive"] == true,"structured":structured}),
        )
    }
    fn upload(&self, script: &str) -> Result<Value> {
        let url = self
            .jmap
            .address("uploadUrl", &[("accountId", self.account.as_str())])?;
        let reply = self
            .jmap
            .send(&url, "application/sieve", Some(script.as_bytes()))?;
        let reply: Value = serde_json::from_slice(&reply)?;
        match reply["blobId"].as_str() {
            Some(_) => Ok(reply["blobId"].clone()),
            None => Err("The mail server didn't keep the script.".into()),
        }
    }
    /// Uploads `script` and has the server read it, before anything changes.
    fn checked(&self, script: &str) -> Result<Value> {
        let blob = self.upload(script)?;
        let args = json!({"accountId":self.account,"blobId":blob});
        let reply = self.jmap.call(SIEVE, "SieveScript/validate", args)?;
        if reply["error"].is_object() {
            return Err(refused(&reply["error"]).into());
        }
        Ok(blob)
    }
    fn set(&mut self, mut change: Value) -> Result<()> {
        change["accountId"] = json!(self.account);
        if let Some(state) = self.state.take() {
            change["ifInState"] = state;
        }
        let reply = self.jmap.call(SIEVE, "SieveScript/set", change)?;
        for part in ["notCreated", "notUpdated", "notDestroyed"] {
            if let Some(why) = reply[part].as_object().and_then(|o| o.values().next()) {
                return Err(refused(why).into());
            }
        }
        self.state = Some(reply["newState"].clone()).filter(Value::is_string);
        Ok(())
    }
}
fn before_write(e: Box<dyn std::error::Error>) -> Box<dyn std::error::Error> {
    PreWriteError(e).into()
}
impl ServerRules for Scripts {
    fn capabilities(&self) -> Value {
        self.capabilities.clone()
    }
    fn list(&mut self) -> Result<Vec<Value>> {
        let mut size = 0;
        let mut out = vec![];
        for script in self.all()? {
            let item = self.read(&script)?;
            size += item["script"].as_str().map_or(0, str::len);
            if size as u64 > LIMIT {
                return Err("Script too large".into());
            }
            out.push(item);
        }
        Ok(out)
    }
    fn get(&mut self, id: &str) -> Result<Value> {
        self.seen = None;
        let script = self.found(id)?;
        let read = self.read(&script)?;
        self.seen = Some((script, self.state.clone()));
        Ok(read)
    }
    fn check(&mut self, script: &str) -> Result<()> {
        self.checked(script).map(|_| ())
    }
    fn create(&mut self, rule: &Value) -> Result<Option<String>> {
        let name = val(rule, "/id");
        if name.trim().is_empty() {
            return Err(before_write("Invalid script name".into()));
        }
        if self
            .all()
            .map_err(before_write)?
            .iter()
            .any(|s| s["name"] == name.as_str())
        {
            return Err(Changed.into());
        }
        let blob = self.checked(&val(rule, "/script")).map_err(before_write)?;
        self.set(json!({"create":{"new":{"name":name,"blobId":blob}}}))?;
        Ok(Some(name))
    }
    fn update(&mut self, old: &Value, patch: &Value) -> Result<()> {
        let script = patch["script"]
            .as_str()
            .ok_or_else(|| PreWriteError("Missing script".into()))?;
        let id = val(&self.target(identity(old)).map_err(before_write)?, "/id");
        let blob = self.checked(script).map_err(before_write)?;
        self.set(json!({"update":{id:{"blobId":blob}}}))
    }
    fn delete(&mut self, id: &str) -> Result<()> {
        let id = val(&self.target(id).map_err(before_write)?, "/id");
        self.set(json!({"destroy":[id]}))
    }
    fn reorder(&mut self, _: &str, _: u64) -> Result<()> {
        Err("Only one Sieve script can be active.".into())
    }
    fn set_enabled(&mut self, id: &str, on: bool) -> Result<()> {
        let mut script = self.target(id).map_err(before_write)?;
        // Never turns off a script that is not the one that is on.
        if on || script["isActive"] == true {
            self.set(if on {
                json!({"onSuccessActivateScript":script["id"]})
            } else {
                json!({"onSuccessDeactivateScript":true})
            })?;
            script["isActive"] = json!(on);
        }
        // A delete that comes next is of this script, as it is now.
        if self.state.is_some() {
            self.seen = Some((script, self.state.clone()));
        }
        Ok(())
    }
    fn active_id(&mut self) -> Result<Option<String>> {
        Ok(self
            .all()?
            .iter()
            .find(|s| s["isActive"] == true)
            .map(|s| val(s, "/name")))
    }
}

/// The server's automatic replies, after `change` if there is one. None when
/// it has none over JMAP.
pub(super) fn vacation(c: &Value, change: Option<&Value>, env: &Env) -> Result<Option<Value>> {
    let Ok(Some(jmap)) = Jmap::open(c, env) else {
        return Ok(None);
    };
    let Some((account, _)) = offered(&jmap.session, VACATION) else {
        return Ok(None);
    };
    if let Some(change) = change {
        let args = json!({"accountId":account,"update":{"singleton":to_vacation(change)?}});
        let reply = jmap.call(VACATION, "VacationResponse/set", args)?;
        if let Some(why) = reply["notUpdated"]["singleton"].as_object() {
            return Err(refused(&json!(why)).into());
        }
        tracing::info!(
            event = "vacation.jmap.saved",
            enabled = change["status"] != "disabled"
        );
    }
    let args = json!({"accountId":account,"ids":["singleton"]});
    let reply = jmap.call(VACATION, "VacationResponse/get", args)?;
    Ok(Some(from_vacation(&reply["list"][0])))
}
