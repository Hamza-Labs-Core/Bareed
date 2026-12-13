//! Native Proton Mail. Only this worker handles plaintext keys and Proton HTTP.
use super::{graph::quote, mime, net, Env, Io, Uncertain};
use crate::{store::val, Result};
use base64::{engine::general_purpose::STANDARD as B64, Engine};
use serde_json::{json, Value};
use subtle::ConstantTimeEq;
use zeroize::Zeroizing;
mod keys;
mod mail;
mod send;
mod srp;
#[cfg(test)]
mod tests;
const REFUSED: &str = "Proton has not yet approved Bareed as a mail app";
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
struct Client {
    agent: ureq::Agent,
    base: String,
    auth: Value,
    browser: fn(&str) -> Result<()>,
    hv: String,
}
impl Client {
    fn new(c: &Value, env: &Env) -> Self {
        let base = "https://mail.proton.me/api".to_owned();
        #[cfg(test)]
        let base = c["testEnv"]["proton"].as_str().unwrap_or(&base).to_owned();
        Self {
            agent: net::http(60, env.https_only),
            base,
            auth: c["oauth"].clone(),
            browser: env.browser,
            hv: val(c, "/verification"),
        }
    }
    fn raw(&self, method: &str, path: &str, content: &str, bytes: &[u8]) -> Result<(u16, Vec<u8>)> {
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
        if self.auth["uid"].is_string() && path != "/auth/v4/refresh" {
            req = req
                .header("x-pm-uid", required(&self.auth, "/uid")?)
                .header(
                    "authorization",
                    format!("Bearer {}", required(&self.auth, "/accessToken")?),
                );
        }
        if !self.hv.is_empty() && path == "/auth/v4" {
            req = req
                .header("x-pm-human-verification-token", &self.hv)
                .header("x-pm-human-verification-token-type", "captcha");
        }
        if path == "/mail/v4/messages" && method == "LIST" {
            req = req.method("POST").header("x-http-method-override", "GET");
        }
        let mut res = self.agent.run(req.body(bytes)?)?;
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
            Some(9001) => {
                let token = required(&v, "/Details/HumanVerificationToken")?;
                let fallback = format!(
                    "https://verify.proton.me/?methods=captcha&token={}",
                    quote(&token)
                );
                let url = url::Url::parse(v["Details"]["WebUrl"].as_str().unwrap_or(&fallback))?;
                if url.scheme() != "https"
                    || url.host_str() != Some("verify.proton.me")
                    || !url.username().is_empty()
                    || url.password().is_some()
                    || url.port().is_some()
                {
                    return Err("Unexpected Proton verification page.".into());
                }
                (self.browser)(url.as_str())?;
                Err("Complete Proton verification in your browser, paste the verification token, and sign in again.".into())
            }
            _ if status == 401 => {
                Err("Proton sign-in expired or credentials were rejected.".into())
            }
            _ => Err(format!("Proton request failed (HTTP {status}, code {}).", v["Code"]).into()),
        }
    }
    fn request(&self, method: &str, path: &str, body: Value) -> Result<Value> {
        let bytes = if body.is_null() {
            vec![]
        } else {
            serde_json::to_vec(&body)?
        };
        let (status, data) = self.raw(method, path, "application/json", &bytes)?;
        self.parse(status, &data)
    }
    fn get(&self, path: &str) -> Result<Value> {
        self.request("GET", path, Value::Null)
    }
    fn tokens(&mut self, v: &Value) -> Result<()> {
        self.auth["uid"] = json!(required(v, "/UID")?);
        self.auth["accessToken"] = json!(required(v, "/AccessToken")?);
        self.auth["refreshToken"] = json!(required(v, "/RefreshToken")?);
        Ok(())
    }
    fn refresh(&mut self) -> Result<()> {
        let reply = self.request(
            "POST",
            "/auth/v4/refresh",
            json!({
                "UID":self.auth["uid"], "RefreshToken":self.auth["refreshToken"],
                "GrantType":"refresh_token", "ResponseType":"token",
                "RedirectURI":"https://protonmail.ch", "State":uuid::Uuid::new_v4().to_string()
            }),
        )?;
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
        if auth["2FA"]["Enabled"].as_u64().unwrap_or(0) != 0 {
            if val(c, "/totp").is_empty() {
                return Err("Enter your Proton authenticator code.".into());
            }
            self.request("POST", "/auth/v4/2fa", json!({"TwoFactorCode":c["totp"]}))?;
        }
        let mailbox = if auth["PasswordMode"] == 2 {
            Zeroizing::new(
                required(c, "/mailboxPassword")
                    .map_err(|_| "Enter your separate Proton mailbox password.")?,
            )
        } else {
            password
        };
        let users = self.get("/core/v4/users")?;
        let primary = list(&users["User"], "Keys")?
            .iter()
            .find(|k| yes(&k["Primary"]))
            .ok_or("No primary Proton key.")?;
        let salts = self.get("/core/v4/keys/salts")?;
        let salt = list(&salts, "KeySalts")?
            .iter()
            .find(|k| k["ID"] == primary["ID"])
            .ok_or("Missing Proton key salt.")?;
        let hash = srp::hash(&mailbox, &B64.decode(required(salt, "/KeySalt")?)?)?;
        self.auth["keyPass"] = json!(&hash[29..]);
        let keys = self.unlock(&users)?;
        let (folders, _) = self.labels()?;
        Ok(
            json!({"provider":"proton-native","homeId":required(&users,"/User/ID")?,"email":keys.email,"oauth":self.auth,"folders":folders}),
        )
    }
}
pub(super) fn run(io: &mut Io, data: &Value, env: &Env) -> Result<()> {
    let c = &data["config"];
    let mut api = Client::new(c, env);
    let op = val(data, "/op");
    match op.as_str() {
        "connect" => {
            let result = api.login(c);
            if result.is_err() && api.auth["uid"].is_string() {
                let _ = api.request("DELETE", "/auth/v4", Value::Null);
            }
            return io.emit(&json!({"account":result?}));
        }
        "revoke" => {
            // The desktop holds the exclusive removal lock and has already
            // deleted the local record. Never write credentials back here.
            let (status, body) = api.raw("DELETE", "/auth/v4", "application/json", &[])?;
            if status == 401 {
                api.refresh()?;
                api.request("DELETE", "/auth/v4", Value::Null)?;
            } else {
                api.parse(status, &body)?;
            }
            return io.emit(&json!({"ok":true}));
        }
        "refresh" => {
            api.refresh()?;
            return io.emit(&json!({"credentials":{"oauth":api.auth},"ok":true}));
        }
        _ => {}
    }
    let (status, body) = api.raw("GET", "/core/v4/users", "application/json", &[])?;
    let users = if status == 401 {
        io.emit(&json!({"refreshProton":true}))?;
        api.auth = io.receive()?;
        api.get("/core/v4/users")?
    } else {
        api.parse(status, &body)?
    };
    match op.as_str() {
        "sync" => api.sync(io, &data["cursors"]),
        "purge" => {
            api.purge(&required(data, "/folder")?, data["remote"].as_str())?;
            io.emit(&json!({"ok":true}))
        }
        "queue" => super::queue(io, |_, remote, action| api.apply(remote, action)),
        "attachments" | "body" => {
            io.emit(&api.fetch(&users, &required(data, "/remote")?, op == "attachments")?)
        }
        "send" | "draft" => io.emit(&api.submit(&users, &data["body"], op == "send")?),
        "folder" => {
            api.request(
                "POST",
                "/core/v4/labels",
                json!({"Name":data["name"],"Type":3,"Color":"#808080"}),
            )?;
            io.emit(&json!({"folders":api.labels()?.0}))
        }
        _ => Err("This operation isn't available for Proton Mail.".into()),
    }
}
