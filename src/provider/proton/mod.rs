//! Native Proton Mail. Only this worker handles plaintext keys and Proton HTTP.
use super::{graph::quote, mime, net, Env, Io, Uncertain};
use crate::{store::val, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;
mod filters;
#[derive(Debug)]
pub(super) struct FilterConflict;
impl std::fmt::Display for FilterConflict {
    fn fmt(&self,f:&mut std::fmt::Formatter)->std::fmt::Result{f.write_str("Changed elsewhere, reloaded")}
}
impl std::error::Error for FilterConflict {}
#[derive(Debug)]
pub(super) struct HttpStatus(pub(super) u16, pub(super) String);
impl std::fmt::Display for HttpStatus {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.1)
    }
}
impl std::error::Error for HttpStatus {}
/// How long Proton is left alone after it was busy, or wanted a person to
/// prove they are one, in seconds.
const BUSY: u64 = 60 * 60;
const CHALLENGED: u64 = 6 * 60 * 60;
/// Whether Proton refused a request with 403. That is mostly about the session.
/// When only one message gets it time after time, it is about that one.
pub(super) fn refused(e: &(dyn std::error::Error + 'static)) -> bool {
    e.is::<super::smtp::Permanent>() && e.to_string().starts_with("Proton rejected the request (HTTP 403,")
}
/// Whether Proton refuses the sign-in, or Bareed as a whole.
pub(super) fn refuses_sign_in(e: &(dyn std::error::Error + 'static)) -> bool {
    let text = e.to_string();
    text == REFUSED || refused(e) || e.is::<super::smtp::Permanent>() && text.starts_with("Proton sign-in expired")
}
/// The names of some files, never what is in them.
fn names_of(files: &[Value]) -> Value {
    json!(files
        .iter()
        .map(|f| {
            let shown = val(f, "/Disposition") == "inline" && val(f, "/MIMEType").starts_with("image/");
            super::listed_file(&val(f, "/Name"), &f["Size"], shown)
        })
        .collect::<Vec<_>>())
}
/// The names of a message's files, when Proton told all of them along with
/// it: a whole message has them, and a list may.
fn listed_names(m: &Value) -> Option<Value> {
    let count = m["NumAttachments"].as_u64().filter(|n| *n > 0)?;
    ["Attachments", "AttachmentsMetadata"]
        .into_iter()
        .filter_map(|field| m[field].as_array())
        .find(|files| files.len() as u64 >= count && files.iter().all(|f| f["Name"].is_string()))
        .map(|files| names_of(files))
}
pub(super) fn status_of(e: &(dyn std::error::Error + 'static)) -> Option<u16> {
    e.downcast_ref::<HttpStatus>().map(|s| s.0)
}
/// Whether Proton refused only what was asked for. A 403 is mostly about
/// the session: `refused` tells.
pub(super) fn declined(e: &(dyn std::error::Error + 'static)) -> bool {
    e.is::<super::smtp::Permanent>()
        && [400, 404, 422].iter().any(|n| e.to_string().starts_with(&format!("Proton rejected the request (HTTP {n},")))
}
mod keys;
mod mail;
mod send;
mod srp;
#[cfg(test)]
mod tests;
pub(super) const REFUSED: &str = "Proton has not yet approved Bareed as a mail app";
fn required(v: &Value, p: &str) -> Result<String> {
    let s = val(v, p);
    if s.is_empty() {
        return Err(format!("Proton response missing {p}").into());
    }
    Ok(s)
}
fn list<'a>(v: &'a Value, k: &str) -> Result<&'a [Value]> {
    Ok(v[k].as_array().ok_or("Incomplete Proton response.")?)
}
fn yes(v: &Value) -> bool {
    v == true || v == 1
}
#[cfg(test)]
type PromptFn = fn(&str, &str) -> Result<Zeroizing<String>>;
pub(crate) struct Client {
    paid_mail: bool,
    agent: ureq::Agent,
    base: String,
    auth: std::cell::RefCell<Value>,
    channel: Option<Io>,
    legacy_pass: Option<Zeroizing<String>>,
    /// Nobody asked for this: no window opens, and a busy server is left alone.
    background: bool,
    /// The `Retry-After` of the last answer, in seconds.
    retry_after: std::cell::Cell<Option<u64>>,
    #[cfg(test)]
    prompt: Option<PromptFn>,
}
pub(super) fn wipe(value: &mut Value) {
    use zeroize::Zeroize;
    match value {
        Value::String(s) => s.zeroize(),
        Value::Object(o) => o.values_mut().for_each(wipe),
        Value::Array(a) => a.iter_mut().for_each(wipe),
        _ => {}
    }
}
impl Drop for Client {
    fn drop(&mut self) {
        wipe(self.auth.get_mut());
    }
}
impl Client {
    fn exchange(&self, event: Value) -> Result<Value> {
        let mut io = self
            .channel
            .clone()
            .ok_or("Missing Proton interaction channel.")?;
        io.emit(&event)?;
        io.receive()
    }

    fn new(c: &Value, env: &Env) -> Self {
        let base = "https://mail.proton.me/api".to_owned();
        #[cfg(test)]
        let base = c["testEnv"]["proton"].as_str().unwrap_or(&base).to_owned();
        Self {
            paid_mail: false,
            agent: net::http(180, env.https_only),
            base,
            auth: c["oauth"].clone().into(),
            channel: None,
            legacy_pass: None,
            background: false,
            retry_after: Default::default(),
            #[cfg(test)]
            prompt: None,
        }
    }
    fn raw(&self, method: &str, path: &str, content: &str, bytes: &[u8]) -> Result<(u16, Vec<u8>)> {
        let mut verified = None;
        let mut rotated = false;
        loop {
            let result = self.once(method, path, content, bytes, verified.as_ref())?;
            let retry = self.retry_after.get();
            if self.background && (result.0 == 429 || result.0 == 503 && retry.is_some()) {
                let why = format!("Proton request failed (HTTP {}).", result.0);
                return Err(super::NotNow { why, pause: retry.unwrap_or(0).max(BUSY), challenge: false }.into());
            }
            if result.0 != 200 || content == "application/json" {
                if let Ok(v) = serde_json::from_slice::<Value>(&result.1) {
                    if v["Code"] == 9001 && self.background {
                        let why = "Proton asks for human verification.".to_owned();
                        return Err(super::NotNow { why, pause: CHALLENGED, challenge: true }.into());
                    }
                    if v["Code"] == 9001 {
                        if verified.is_some() {
                            return Err(super::smtp::Permanent(
                                "Proton rejected human verification.".into(),
                            )
                            .into());
                        }
                        verified = Some(
                            self.verify_human(&v["Details"])
                                .map_err(|e| super::smtp::Permanent(e.to_string()))?,
                        );
                        continue;
                    }
                }
            }
            if result.0 != 401
                || rotated
                || path == "/auth/v4/refresh"
                || !self.auth.borrow()["refreshToken"].is_string()
            {
                return Ok(result);
            }
            rotated = true;
            if self.channel.is_some() {
                let next = self.exchange(json!({"refreshProton":true}))?;
                if next["unreachable"] == true {
                    return Err(Box::new(net::Unreachable(val(&next, "/error"))));
                }
                if let (true, Some(pause)) = (self.background, next["pause"].as_u64()) {
                    let why = val(&next, "/error");
                    return Err(super::NotNow { why, pause, challenge: next["challenge"] == true }.into());
                }
                if next["error"].is_string() {
                    return Err(super::smtp::Permanent(
                        "Proton sign-in expired. Reconnect the mailbox.".into(),
                    )
                    .into());
                }
                wipe(&mut self.auth.replace(next));
            } else {
                self.refresh()?;
            }
        }
    }
    fn prompt(&self, kind: &str, url: &str) -> Result<Zeroizing<String>> {
        #[cfg(test)]
        if let Some(prompt) = self.prompt {
            return prompt(kind, url);
        }
        crate::proton_prompt::ask(kind, url)
    }
    fn verify_human(&self, d: &Value) -> Result<(String, Zeroizing<String>)> {
        let challenge = required(d, "/HumanVerificationToken")?;
        let url = val(d, "/WebUrl");
        if !url.is_empty() && !crate::proton_prompt::allowed(&url) {
            return Err("Unexpected Proton verification page.".into());
        }
        let mut url = if url.is_empty() {
            let mut fallback = url::Url::parse("https://verify.proton.me/?methods=captcha")?;
            fallback.query_pairs_mut().append_pair("token", &challenge);
            fallback
        } else {
            url::Url::parse(&url)?
        };
        let params = url
            .query_pairs()
            .filter(|(name, _)| name != "embed")
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect::<Vec<_>>();
        url.query_pairs_mut()
            .clear()
            .extend_pairs(params)
            .append_pair("embed", "true");
        let methods = list(d, "HumanVerificationMethods")?;
        let choices = ["captcha", "email", "sms"]
            .into_iter()
            .filter(|m| methods.iter().any(|v| v == m))
            .collect::<Vec<_>>();
        let selected = if choices.len() > 1 {
            Some(self.prompt("choose", &choices.join(","))?)
        } else {
            None
        };
        for method in choices {
            if selected.as_ref().is_some_and(|s| s.as_str() != method) {
                continue;
            }
            match method {
                "captcha" => return Ok((method.into(), self.prompt(method, url.as_str())?)),
                "email" | "sms" => {
                    let destination = self.prompt(
                        if method == "email" {
                            "address"
                        } else {
                            "phone"
                        },
                        "",
                    )?;
                    let destination = destination.split_whitespace().collect::<String>();
                    if destination.contains(':') || destination.is_empty() {
                        return Err("Invalid verification destination.".into());
                    }
                    let target = if method == "email" {
                        json!({"Address":destination})
                    } else {
                        json!({"Phone":destination})
                    };
                    let data = serde_json::to_vec(&json!({"Type":method,"Destination":target}))?;
                    let (status, body) = self.once(
                        "POST",
                        "/core/v4/users/code",
                        "application/json",
                        &data,
                        None,
                    )?;
                    self.parse(status, &body)?;
                    let code = self.prompt(method, "")?;
                    return Ok((
                        method.into(),
                        Zeroizing::new(format!("{destination}:{}", code.trim())),
                    ));
                }
                _ => {}
            }
        }
        Err("Proton offered no supported verification method.".into())
    }
    fn once(
        &self,
        method: &str,
        path: &str,
        content: &str,
        bytes: &[u8],
        verification: Option<&(String, Zeroizing<String>)>,
    ) -> Result<(u16, Vec<u8>)> {
        let auth = self.auth.borrow();
        let mut req = ureq::http::Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.base))
            .header(
                "x-pm-appversion",
                concat!("bareed_", env!("CARGO_PKG_VERSION")),
            )
            .header(
                "user-agent",
                concat!(
                    "Bareed/",
                    env!("CARGO_PKG_VERSION"),
                    " (+https://bareed.hamzalabs.dev)"
                ),
            )
            .header("accept", "application/vnd.protonmail.v1+json")
            .header("content-type", content);
        if auth["uid"].is_string() {
            req = req.header("x-pm-uid", required(&auth, "/uid")?);
            if path != "/auth/v4/refresh" {
                req = req.header(
                    "authorization",
                    format!("Bearer {}", required(&auth, "/accessToken")?),
                );
            }
        }
        if let Some((kind, token)) = verification {
            req = req
                .header("x-pm-human-verification-token", token.as_str())
                .header("x-pm-human-verification-token-type", kind);
        }
        if path == "/mail/v4/messages" && method == "LIST" {
            req = req.method("POST").header("x-http-method-override", "GET");
        }
        let mut res = self.agent.run(req.body(bytes)?)?;
        let retry = res.headers().get("retry-after").and_then(|v| v.to_str().ok());
        self.retry_after.set(retry.and_then(super::graph::retry_after_secs));
        Ok((
            res.status().as_u16(),
            res.body_mut()
                .with_config()
                .limit(64 * 1024 * 1024)
                .read_to_vec()?,
        ))
    }
    fn parse(&self, status: u16, bytes: &[u8]) -> Result<Value> {
        let v: Value = serde_json::from_slice(bytes).unwrap_or_default();
        match v["Code"].as_u64() {
            Some(1000 | 1001) if (200..300).contains(&status) => Ok(v),
            Some(5001..=5003) => Err(REFUSED.into()),
            _ if matches!(status, 400 | 403 | 404 | 409 | 422) => {
                Err(super::smtp::Permanent(format!(
                    "Proton rejected the request (HTTP {status}, code {}).",
                    v["Code"]
                ))
                .into())
            }
            _ if status == 401 => Err(super::smtp::Permanent(
                "Proton sign-in expired or credentials were rejected.".into(),
            )
            .into()),
            _ => Err(HttpStatus(
                status,
                format!("Proton request failed (HTTP {status}, code {}).", v["Code"]),
            )
            .into()),
        }
    }
    fn request(&self, method: &str, path: &str, mut body: Value) -> Result<Value> {
        let bytes = if body.is_null() {
            vec![]
        } else {
            serde_json::to_vec(&body)?
        };
        let bytes = Zeroizing::new(bytes);
        wipe(&mut body);
        let (status, data) = self.raw(method, path, "application/json", &bytes)?;
        if path=="/mail/v4/filters/check" && matches!(status,400|422) {
            if let Ok(json)=serde_json::from_slice::<Value>(&data) {
                if let Some(reason)=json["Error"].as_str(){return Err(reason.to_owned().into())}
            }
        }
        if path.starts_with("/mail/v4/filters/") && matches!(status,404|409|412){
            return Err(FilterConflict.into());
        }
        self.parse(status, &data)
    }
    fn get(&self, path: &str) -> Result<Value> {
        self.request("GET", path, Value::Null)
    }
    fn tokens(&self, v: &Value) -> Result<()> {
        let mut auth = self.auth.borrow_mut();
        auth["uid"] = json!(required(v, "/UID")?);
        auth["accessToken"] = json!(required(v, "/AccessToken")?);
        auth["refreshToken"] = json!(required(v, "/RefreshToken")?);
        Ok(())
    }
    fn refresh(&self) -> Result<()> {
        let auth = self.auth.borrow();
        let reply = self.request(
            "POST",
            "/auth/v4/refresh",
            json!({
                "UID":auth["uid"], "RefreshToken":auth["refreshToken"],
                "GrantType":"refresh_token", "ResponseType":"token",
                "RedirectURI":"https://protonmail.ch", "State":uuid::Uuid::new_v4().to_string()
            }),
        )?;
        drop(auth);
        self.tokens(&reply)
    }
    fn login(&mut self, c: &Value) -> Result<Value> {
        let username = required(c, "/email")?;
        let password = Zeroizing::new(required(c, "/password")?);
        let info = self.request("POST", "/auth/v4/info", json!({"Username":username}))?;
        let mut random = Zeroizing::new([0u8; 256]);
        getrandom::fill(&mut *random).map_err(|_| "Secure randomness unavailable.")?;
        #[cfg(test)]
        if self.base.starts_with("http://127.0.0.1:") {
            random.fill(42);
        }
        let (public, proof, expected) = srp::proof(&info, &password, &random)?;
        let auth = self.request(
            "POST",
            "/auth/v4",
            json!({
                "Username": username,
                "ClientEphemeral": public,
                "ClientProof": proof,
                "SRPSession": required(&info,"/SRPSession")?
            }),
        )?;
        if !bool::from(
            expected
                .as_bytes()
                .ct_eq(required(&auth, "/ServerProof")?.as_bytes()),
        ) {
            return Err("Proton server proof failed.".into());
        }
        self.tokens(&auth)?;
        let factors = auth["2FA"]["Enabled"].as_u64().unwrap_or_default();
        if factors & 1 != 0 {
            let code = self.prompt("totp", "")?;
            self.request(
                "POST",
                "/auth/v4/2fa",
                json!({"TwoFactorCode":code.as_str()}),
            )?;
        } else if factors != 0 {
            return Err(
                "FIDO2-only Proton accounts are not supported. Enable authenticator codes first."
                    .into(),
            );
        }
        let mailbox = if auth["PasswordMode"] == 2 {
            self.prompt("mailbox", "")?
        } else {
            password
        };
        let users = self.get("/core/v4/users")?;
        let primary = list(&users["User"], "Keys")?
            .iter()
            .find(|k| yes(&k["Primary"]))
            .ok_or("No primary Proton key.")?;
        let salts = self.get("/core/v4/keys/salts")?;
        for salt in list(&salts, "KeySalts")? {
            let id = required(salt, "/ID")?;
            if salt.get("KeySalt").is_some_and(Value::is_null) {
                // Legacy keys use the actual password. Keep it in this process only.
                if salt["ID"] == primary["ID"] {
                    self.legacy_pass = Some(mailbox.clone());
                    self.auth.borrow_mut()["legacyKey"] = json!(true);
                }
                continue;
            }
            let hash = srp::hash(&mailbox, &B64.decode(required(salt, "/KeySalt")?)?)?;
            self.auth.borrow_mut()["keyPasses"][&id] = json!(&hash[29..]);
            if salt["ID"] == primary["ID"] {
                self.auth.borrow_mut()["keyPass"] = json!(&hash[29..]);
            }
        }
        let keys = self.unlock(&users)?;
        let (folders, _) = self.labels()?;
        let primary_norm = crate::junk::normalize_address(&keys.email)
            .unwrap_or_else(|| crate::avatar::normalize_email(&keys.email));
        let aliases: Vec<String> = keys
            .all_emails
            .into_iter()
            .filter(|a| a != &primary_norm)
            .collect();
        Ok(json!({
            "provider": "proton-native",
            "homeId": required(&users, "/User/ID")?,
            "email": keys.email,
            "providerAliases": aliases,
            "providerAliasesFetchedAt": chrono::Utc::now().timestamp(),
            "oauth": *self.auth.borrow(),
            "folders": folders
        }))
    }
}
pub(super) fn run(io: &mut Io, data: &Value, env: &Env) -> Result<()> {
    let c = &data["config"];
    let mut api = Client::new(c, env);
    api.background = data["quick"] == true || data["patient"] == true;
    let op = val(data, "/op");
    match op.as_str() {
        "connect" => {
            let result = api.login(c);
            if result.is_err() && api.auth.borrow()["uid"].is_string() {
                let _ = api.request("DELETE", "/auth/v4", Value::Null);
            }
            return io.emit(&json!({"account":result?}));
        }
        "revoke" => {
            // The desktop holds the exclusive removal lock and has already
            // deleted the local record. Never write credentials back here.
            api.request("DELETE", "/auth/v4", Value::Null)?;
            return io.emit(&json!({"ok":true}));
        }
        "refresh" => {
            api.refresh()?;
            return io.emit(&json!({"credentials":{"oauth":*api.auth.borrow()},"ok":true}));
        }
        _ => {}
    }
    api.channel = Some(io.clone());
    if op == "server-rules" {
        let kind = val(&data["change"], "/kind");
        if kind != "check" {
            // PRODUCT_BIT.MAIL, as used by Proton's hasPaidMail helper.
            match api.get("/core/v4/users") {
                Ok(user) => {
                    api.paid_mail =
                        user["User"]["Subscribed"].as_u64().unwrap_or_default() & 1 != 0;
                }
                Err(e) if kind != "list" => {
                    return io.emit(&super::server::not_applied_json(
                        json!({"reorder": true, "proton": true}),
                        &e.to_string(),
                        false,
                    ));
                }
                Err(e) => return Err(e),
            }
        }
        return io.emit(&super::server::execute(&mut api, &data["change"])?);
    }
    if op == "message-headers" {
        let remote = required(data, "/remote")?;
        let reply = api.get(&format!("/mail/v4/messages/{}", quote(&remote)))?;
        let headers = reply["Message"]["Header"].as_str().ok_or(crate::i18n::tr("Missing Proton message headers."))?;
        return io.emit(&json!({"headers":format!("{}\r\n\r\n", headers.trim_end())}));
    }
    if op == "file-names" {
        // One answer for each, so that those before a slow one are kept.
        // Proton tells the names with the message, and what is in the files
        // only when they are asked for.
        for remote in super::remotes_of(data) {
            let names = match api.get(&format!("/mail/v4/messages/{}", quote(&remote))) {
                Ok(reply) => names_of(reply["Message"]["Attachments"].as_array().map(Vec::as_slice).unwrap_or_default()),
                Err(e) if declined(e.as_ref()) => Value::Null,
                Err(e) => return Err(e),
            };
            io.emit(&json!({"names":names}))?;
        }
        return Ok(());
    }
    if op == "list-names" {
        return api.list_names(io, data);
    }
    let users = api.get("/core/v4/users")?;
    match op.as_str() {
        "sync" => api.sync(io, &data["cursors"], c),
        "purge" => {
            api.purge(&required(data, "/folder")?, data["remote"].as_str())?;
            io.emit(&json!({"ok":true}))
        }
        "queue" => super::queue_with(
            io,
            |_, remote, action| api.apply(remote, action),
            |_, remote| api.locate(remote),
        ),
        "message-source" => {
            let export = data["export"] == true;
            match api.source(&users, &required(data, "/remote")?, export)? {
                Some(bytes) => super::emit_source(io, bytes.as_slice(), export),
                None => io.emit(&json!({"tooLarge":true})),
            }
        }
        "attachments" | "body" => {
            io.emit(&api.fetch(&users, &required(data, "/remote")?, op == "attachments")?)
        }
        "send" | "draft" => io.emit(&api.submit_with(&users, &data["body"], op == "send", data["steps"] == true)?),
        "folder" => {
            if data["ensure"] == true {
                let (folders, _) = api.labels()?;
                if folders
                    .iter()
                    .any(|f| val(f, "/name").eq_ignore_ascii_case(&val(data, "/name")))
                {
                    return io.emit(&json!({"folders":folders,"created":false}));
                }
            }
            let mut label = json!({"Name":data["name"],"Type":3,"Color":"#808080"});
            let parent = val(data, "/parent");
            if !parent.is_empty() {
                label["ParentID"] = json!(parent);
            }
            let resp = api.request("POST", "/core/v4/labels", label)?;
            let created_id = val(&resp, "/Label/ID");
            let created = !created_id.is_empty();
            let mut out = json!({"folders":api.labels()?.0,"created":created});
            if created {
                out["createdId"] = json!(created_id);
            }
            io.emit(&out)
        }
        // Proton's own folders are labels of type 3: renaming and moving
        // one rewrites it, deleting one removes it for good (its mail
        // stays in All Mail). System folders have numeric IDs and no label.
        "folder-rename" | "folder-move" | "folder-delete" => {
            let id = required(data, "/id")?;
            // Native Proton has no conditional empty-only label deletion; fail closed.
            if op == "folder-delete" && data["ifEmpty"] == true {
                return Err(crate::i18n::tr(
                    "This mail server can't safely confirm the folder is empty before deleting it, so it was kept.",
                )
                .into());
            }
            let listed = api.get("/core/v4/labels?Type=3")?;
            let label = listed["Labels"]
                .as_array()
                .into_iter()
                .flatten()
                .find(|l| l["ID"] == id.as_str())
                .cloned()
                .ok_or(crate::i18n::tr("Proton Mail keeps this folder in place."))?;
            let path = format!("/core/v4/labels/{}", quote(&id));
            if op == "folder-delete" {
                api.request("DELETE", &path, Value::Null)?;
            } else {
                let mut change = json!({"Name":label["Name"],"Color":label["Color"],"ParentID":label["ParentID"]});
                if op == "folder-rename" {
                    change["Name"] = json!(required(data, "/name")?);
                } else {
                    let parent = val(data, "/parent");
                    change["ParentID"] = if parent.is_empty() { Value::Null } else { json!(parent) };
                }
                api.request("PUT", &path, change)?;
            }
            io.emit(&json!({"folders":api.labels()?.0}))
        }
        _ => Err("This operation isn't available for Proton Mail.".into()),
    }
}
