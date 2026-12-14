//! Provider mode: `bareed-desktop --provider`. One short-lived process per
//! network job. It reads a request line from stdin, talks to the mail
//! service and writes newline-delimited JSON events to stdout. It never
//! opens the mailbox database; the desktop process owns all storage.
pub mod autoconfig;
pub mod graph;
pub mod google;
pub mod imap;
pub mod mime;
pub mod net;
pub mod oauth;
mod proton;
pub mod smtp;
#[cfg(test)]
pub mod fixtures;
#[cfg(test)]
mod tests;

use crate::{store::val, Result};
use serde_json::{json, Value};
use std::io::{BufRead, Write};

/// The provider may have delivered a message even though the call failed.
#[derive(Debug)]
pub struct Uncertain(pub String);
impl std::fmt::Display for Uncertain {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Uncertain {}

use std::sync::{Arc, Mutex};

/// Newline-delimited JSON to and from the desktop process.
#[derive(Clone)]
pub struct Io {
    input: Arc<Mutex<Box<dyn BufRead + Send>>>,
    output: Arc<Mutex<Box<dyn Write + Send>>>,
    coordinate_refresh: bool,
}
impl Io {
    pub fn new(input: impl BufRead + Send + 'static, output: impl Write + Send + 'static) -> Self {
        Self {
            input: Arc::new(Mutex::new(Box::new(input))),
            output: Arc::new(Mutex::new(Box::new(output))),
            coordinate_refresh: false,
        }
    }
    /// Ask the desktop to serialize exchanges for this mailbox. A sibling
    /// may already have replaced the rejected or expired token while we waited.
    fn refresh(&mut self, config: &mut Value, settings: bool, issue: impl FnOnce(&Value) -> Result<Value>) -> Result<()> {
        if self.coordinate_refresh {
            self.emit(&json!({"beginRefresh":true}))?;
            let latest = self.receive()?;
            let replaced = latest != config["oauth"];
            config["oauth"] = latest;
            if !settings && replaced && oauth::usable(&config["oauth"]) {
                return self.emit(&json!({"endRefresh":true}));
            }
        }
        match issue(config) {
            Ok(fresh) => {
                config["oauth"] = fresh;
                self.emit(&json!({"credentials":{"oauth":config["oauth"]}}))
            }
            Err(e) => {
                if self.coordinate_refresh {
                    self.emit(&json!({"endRefresh":true}))?;
                }
                Err(e)
            }
        }
    }
    pub fn emit(&mut self, v: &Value) -> Result<()> {
        let mut output = self.output.lock().unwrap_or_else(|e| e.into_inner());
        serde_json::to_writer(&mut *output, v)?;
        output.write_all(b"\n")?;
        output.flush()?;
        Ok(())
    }
    pub fn receive(&mut self) -> Result<Value> {
        let mut line = zeroize::Zeroizing::new(String::new());
        if self
            .input
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .read_line(&mut line)?
            == 0
        {
            return Err("Bareed closed the provider connection.".into());
        }
        Ok(serde_json::from_str(&line)?)
    }
}

/// Where the provider connects. Tests point these at loopback fixtures.
pub struct Env {
    pub graph: String,
    pub authority: String,
    pub https_only: bool,
    pub browser: fn(&str) -> Result<()>,
}
impl Default for Env {
    fn default() -> Self {
        Self {
            graph: graph::BASE.into(),
            authority: oauth::AUTHORITY.into(),
            https_only: true,
            browser: net::open_browser,
        }
    }
}

#[cfg(test)]
impl Env {
    /// Unit tests put fixture endpoints in the account config.
    pub fn for_tests(req: &Value) -> Self {
        let t = &req["config"]["testEnv"];
        Self {
            graph: t["graph"].as_str().unwrap_or(graph::BASE).to_owned(),
            authority: t["authority"].as_str().unwrap_or(oauth::AUTHORITY).to_owned(),
            https_only: false,
            browser: oauth::tests::follow_redirect,
        }
    }
}

#[cfg(unix)]
fn watch_parent() {
    // Exit as soon as Bareed closes our stdin, even mid network call.
    std::thread::spawn(|| loop {
        let mut fd = libc::pollfd {
            fd: 0,
            events: 0,
            revents: 0,
        };
        let r = unsafe { libc::poll(&mut fd, 1, -1) };
        if r > 0 && fd.revents & (libc::POLLHUP | libc::POLLERR | libc::POLLNVAL) != 0 {
            std::process::exit(0);
        }
        if r < 0 && std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return;
        }
    });
}

pub fn provider_error(e: &(dyn std::error::Error + 'static)) -> Value {
    json!({
        "error":e.to_string().chars().take(300).collect::<String>(),
        "uncertain":e.downcast_ref::<Uncertain>().is_some(),
        "status":graph::status_of(e),
        "permanent":e.is::<smtp::Permanent>()
    })
}

/// Entry point for `--provider`. Never returns.
pub fn main() -> ! {
    #[cfg(unix)]
    watch_parent();
    let mut io = Io::new(std::io::BufReader::new(std::io::stdin()), std::io::BufWriter::new(std::io::stdout()));
    let outcome = io.receive().and_then(|req| run(&mut io, req, &Env::default()));
    if let Err(e) = outcome {
        let _ = io.emit(&provider_error(e.as_ref()));
    }
    std::process::exit(0)
}

#[derive(serde::Deserialize, serde::Serialize)]
struct BulkItem {
    sequence: u64,
    remote: String,
    action: Value,
    #[serde(default)]
    verify: bool,
    #[serde(default, rename="keepServer")]
    keep_server: bool,
}
fn bulk_items(job: &Value) -> Result<Vec<Value>> {
    let items: Vec<BulkItem> = serde_json::from_value(job["bulk"].clone())?;
    let mut sequences = std::collections::HashSet::new();
    let mut remotes = std::collections::HashSet::new();
    if items.is_empty()
        || items.len() > 64
        || items.iter().any(|i| {
            i.remote.is_empty()
                || !sequences.insert(i.sequence)
                || !remotes.insert(&i.remote)
                || i.keep_server != items[0].keep_server
                || i.action["source"] != items[0].action["source"]
                || i.action["type"] != items[0].action["type"]
                || i.action["value"] != items[0].action["value"]
                || i.action["role"] != items[0].action["role"]
        })
    {
        return Err("Invalid bulk envelope".into());
    }
    Ok(items.iter().map(|i| json!(i)).collect())
}
fn bulk_error(items: &[Value], e: &(dyn std::error::Error + 'static)) -> Vec<Value> {
    let message = e.to_string();
    let review = message.starts_with("Review")
        || matches!(
            message.as_str(),
            "Unverified purge role" | "Missing signed-in user"
        );
    items.iter().map(|item| json!({
        "sequence": item["sequence"], "error": message, "review": review, "status": graph::status_of(e)
    })).collect()
}
/// The per-message change queue for providers without folder batches (Proton).
pub(crate) fn queue_with(io: &mut Io, mut apply: impl FnMut(&mut Io, &str, &Value) -> Result<Value>) -> Result<()> {
    io.emit(&json!({"ready":true}))?;
    loop {
        let job = io.receive()?;
        if job.is_null() {
            break;
        }
        if job.get("bulk").is_some() {
            // Whole-folder jobs pause for review instead of guessing.
            let items = bulk_items(&job)?;
            let e: Box<dyn std::error::Error> = "Review: folder actions are not available for this account yet".into();
            io.emit(&json!({"results": bulk_error(&items, e.as_ref())}))?;
            continue;
        }
        if let Some(items) = job["batch"].as_array() {
            let list: Vec<Value> = items
                .iter()
                .map(|j| match apply(io, &val(j, "/remote"), &j["action"]) {
                    Ok(reply) => reply,
                    Err(e) => provider_error(e.as_ref()),
                })
                .collect();
            io.emit(&json!({"results": list}))?;
            continue;
        }
        // Report each failure and keep going, so one bad message cannot
        // reorder or block later changes.
        match apply(io, &val(&job, "/remote"), &job["action"]) {
            Ok(reply) => io.emit(&reply)?,
            Err(e) => io.emit(&provider_error(e.as_ref()))?,
        }
    }
    io.emit(&json!({"ok":true}))
}
fn queue(io: &mut Io, config: &Value, c: &mut imap::Imap) -> Result<()> {
    io.emit(&json!({"ready":true}))?;
    loop {
        let job = io.receive()?;
        if job.is_null() {
            break;
        }
        if job.get("bulk").is_some() {
            let items = bulk_items(&job)?;
            let results = match imap::folder_batch(config, c, &items) {
                Ok(results) => results,
                Err(e) if e.to_string().starts_with("Review") => bulk_error(&items, e.as_ref()),
                Err(e) => return Err(e),
            };
            io.emit(&json!({"results":results}))?;
            continue;
        }
        if let Some(items) = job["batch"].as_array() {
            let list: Vec<Value> = items
                .iter()
                .map(|j| match imap::apply(config, c, &val(j, "/remote"), &j["action"], |event| io.emit(event)) {
                    Ok(reply) => reply,
                    Err(e) => provider_error(e.as_ref()),
                })
                .collect();
            io.emit(&json!({"results": list}))?;
            continue;
        }
        // Report each failure and keep going, so one bad message cannot
        // reorder or block later changes.
        match imap::apply(config, c, &val(&job, "/remote"), &job["action"], |event| io.emit(event)) {
            Ok(reply) => io.emit(&reply)?,
            Err(e) => io.emit(&provider_error(e.as_ref()))?,
        }
    }
    io.emit(&json!({"ok":true}))
}

/// Runs one Graph call that may require `MailboxSettings.ReadWrite`. On
/// 401/403, refreshes using the latest rotated `config`, persists the new
/// credentials, updates `config` and `g`, and retries only this single call.
fn with_settings<T>(
    io: &mut Io,
    config: &mut Value,
    g: &mut graph::Graph,
    env: &Env,
    needs_consent: &str,
    f: impl Fn(&graph::Graph) -> Result<T>,
) -> Result<T> {
    let result = (|| match f(g) {
        Ok(v) => Ok(v),
        Err(e) if matches!(graph::status_of(e.as_ref()), Some(401 | 403)) => {
            io.refresh(config, true, |c| oauth::settings_access(c, env, needs_consent))?;
            *g = graph::Graph::new(&val(config, "/oauth/accessToken"), env);
            f(g).map_err(|err| {
                if graph::status_of(err.as_ref()) == Some(403) {
                    needs_consent.to_owned().into()
                } else {
                    err
                }
            })
        }
        Err(e) => Err(e),
    })();
    if needs_consent == crate::categories::NEEDS_CONSENT {
        let missing = matches!(&result, Err(e) if e.to_string() == needs_consent);
        if missing || (result.is_ok() && config["categoryConsentMissing"] == true) {
            config["categoryConsentMissing"] = json!(missing);
            io.emit(&json!({"credentials":{"categoryConsentMissing":missing}}))?;
        }
    }
    result
}

fn queue_graph(io: &mut Io, g: &mut graph::Graph, config: &mut Value, env: &Env) -> Result<()> {
    let mut refreshed = false;
    io.emit(&json!({"ready":true}))?;
    loop {
        let job = io.receive()?;
        if job.is_null() {
            break;
        }
        if job.get("bulk").is_some() {
            let items = bulk_items(&job)?;
            let mut results = g.folder_batch(&items).unwrap_or_else(|e| bulk_error(&items, e.as_ref()));
            if !refreshed && results.iter().any(|r| r["status"] == 401) {
                refreshed = true;
                // Refresh through the shared per-account handshake so another
                // worker's newer sign-in is reused rather than rotated again.
                if io.refresh(config, false, |c| oauth::access(c, env)).is_ok() {
                    *g = graph::Graph::new(&val(config, "/oauth/accessToken"), env);
                    let retry: Vec<_> = items
                        .into_iter()
                        .filter_map(|mut i| {
                            let r = results
                                .iter()
                                .find(|r| r["sequence"] == i["sequence"] && r["status"] == 401)?;
                            if r["verify"] == true {
                                i["verify"] = json!(true);
                            }
                            Some(i)
                        })
                        .collect();
                    results.retain(|r| r["status"] != 401);
                    results.extend(g.folder_batch(&retry).unwrap_or_else(|e| bulk_error(&retry, e.as_ref())));
                }
            }
            for r in &mut results {
                if r["status"] == 401 {
                    r["review"] = json!(true);
                    r["error"] = json!("Sign in again to finish these changes.");
                }
            }
            io.emit(&json!({"results":results}))?;
            continue;
        }
        if let Some(items) = job["batch"].as_array() {
            let pairs: Vec<(String, Value)> = items
                .iter()
                .map(|j| (val(j, "/remote"), j["action"].clone()))
                .collect();
            let list: Vec<Value> = g
                .apply_batch(&pairs)
                .into_iter()
                .map(|r| match r {
                    Ok(remote) => json!({"remote": remote}),
                    Err(e) => json!({"error": e.chars().take(300).collect::<String>()}),
                })
                .collect();
            io.emit(&json!({"results": list}))?;
            continue;
        }
        match g.apply(&val(&job, "/remote"), &job["action"]) {
            Ok(response) => io.emit(&response)?,
            Err(e) => io.emit(&provider_error(e.as_ref()))?,
        }
    }
    io.emit(&json!({"ok":true}))
}

pub fn run(io: &mut Io, mut data: Value, env: &Env) -> Result<()> {
    io.coordinate_refresh = data["coordinateRefresh"] == true;
    let op = val(&data, "/op");
    if op == "autoconfig" {
        return io.emit(&autoconfig::lookup(&val(&data, "/email"))?);
    }
    if data["config"]["provider"] == "proton-native" {
        let result = proton::run(io, &data, env);
        proton::wipe(&mut data["config"]);
        return result;
    }
    let mut config = data["config"].clone();
    let supplied = data.get_mut("grant").map(Value::take);
    let grant = |config: &Value| -> Result<oauth::Grant> {
        match supplied {
            Some(grant) => Ok(serde_json::from_value(grant)?),
            None => oauth::browser_grant(config, env, || false),
        }
    };
    match val(&config, "/provider").as_str() {
        "outlook" => {
            if op == "connect" {
                config = oauth::sign_in(&config, env, grant(&config)?)?;
            }
            // Automatic replies need a token that may manage mailbox settings.
            if matches!(op.as_str(), "auto-replies" | "set-auto-replies") {
                io.refresh(&mut config, true, |c| oauth::settings_access(c, env, crate::autoreply::NEEDS_CONSENT))?;
                let g = graph::Graph::new(&val(&config, "/oauth/accessToken"), env);
                let setting = if op == "auto-replies" { g.auto_replies()? } else { g.set_auto_replies(&data["setting"])? };
                return io.emit(&json!({"autoReplies":setting}));
            }
            if op != "connect" && !oauth::usable(&config["oauth"]) {
                io.refresh(&mut config, false, |c| oauth::access(c, env))?;
            }
            let token = val(&config, "/oauth/accessToken");
            // Sending and downloading files may move tens of megabytes.
            let mut g = if op == "attachments" && data["inline"] == true {
                // One background picture worker serves the whole reading pane.
                graph::Graph::with_timeout(&token, env, 10)
            } else if matches!(op.as_str(), "send" | "attachments") {
                graph::Graph::with_timeout(&token, env, 900)
            } else {
                graph::Graph::new(&token, env)
            };
            match op.as_str() {
                "send" => {
                    if data["body"]["sendAt"].is_number() || data["checkpoint"] == true {
                        let remote = g.schedule(&data["body"], |remote| {
                            if data["checkpoint"] == true {
                                io.emit(&json!({"prepared":remote}))?;
                                if io.receive()?["continue"] != true {
                                    return Err("Scheduled send interrupted.".into());
                                }
                            }
                            Ok(())
                        })?;
                        return io.emit(&json!({"ok":true,"remote":remote}));
                    }
                    g.send(&data["body"])?;
                    io.emit(&json!({"ok":true}))
                }
                "attachments" if data["inline"] == true => io.emit(&g.inline_pictures(&val(&data, "/remote"))?),
                "schedule-state" => io.emit(&json!({"state":g.schedule_state(&val(&data,"/remote"))?})),
                "cancel-schedule" => {
                    let deadline = data["deadline"].as_i64().ok_or("Missing cancellation deadline")?;
                    io.emit(&json!({"state":g.cancel_schedule(&val(&data, "/remote"), deadline)?}))
                }
                "attachments" => io.emit(&g.attachments(&val(&data, "/remote"))?),
                "queue" => queue_graph(io, &mut g, &mut config, env),
                "folder" => {
                    if let Err(e) = g.req(
                        "POST",
                        "/me/mailFolders",
                        &[],
                        Some(&json!({"displayName":val(&data, "/name")})),
                    ) {
                        if data["ensure"] != true || graph::status_of(e.as_ref()) != Some(409) {
                            return Err(e);
                        }
                    }
                    io.emit(&json!({"folders":g.folders()?}))
                }
                "categories" => {
                    let list = with_settings(io, &mut config, &mut g, env, crate::categories::NEEDS_CONSENT, |g| {
                        Ok(json!(g.master_categories()?))
                    })?;
                    io.emit(&json!({"categories":list}))
                }
                "category-create" => {
                    let name = val(&data, "/name");
                    let color = val(&data, "/color");
                    let created = with_settings(io, &mut config, &mut g, env, crate::categories::NEEDS_CONSENT, |g| {
                        g.create_category(&name, &color)
                    })?;
                    io.emit(&json!({"category":created}))
                }
                "category-recolor" => {
                    let id = val(&data, "/id");
                    let color = val(&data, "/color");
                    let updated = with_settings(io, &mut config, &mut g, env, crate::categories::NEEDS_CONSENT, |g| {
                        g.recolor_category(&id, &color)
                    })?;
                    io.emit(&json!({"category":updated}))
                }
                "category-delete" => {
                    let id = val(&data, "/id");
                    with_settings(io, &mut config, &mut g, env, crate::categories::NEEDS_CONSENT, |g| {
                        g.delete_category(&id)
                    })?;
                    io.emit(&json!({"ok":true}))
                }
                "list-organizer" => g.list_organizer(io, &data),
                "organizer" => io.emit(&g.organizer(&data)?),
                "copy-message" => {
                    g.copy_message(&val(&data, "/remote"), &val(&data, "/destination"))?;
                    io.emit(&json!({"copied":true}))
                }
                "report-phishing" => {
                    g.report_phishing(&val(&data, "/message"))?;
                    io.emit(&json!({"reported":true}))
                }
                "rsvp" => io.emit(&g.respond(&data)?),
                "meeting" => io.emit(&g.meeting(&val(&data, "/message"))?),
                "classification-override" => {
                    let item = g.set_classification_override(
                        &val(&data, "/address"),
                        &val(&data, "/name"),
                        &val(&data, "/classifyAs"),
                    )?;
                    io.emit(&json!({"override":item}))
                }
                "connect" => {
                    config["folders"] = json!(g.folders()?);
                    io.emit(&json!({"account":config}))
                }
                "sync" => {
                    let folders = g.folders()?;
                    io.emit(&json!({"folders":folders}))?;
                    if config["categoryConsentMissing"] != true {
                        match with_settings(io, &mut config, &mut g, env, crate::categories::NEEDS_CONSENT, |g| {
                            Ok(json!(g.master_categories()?))
                        }) {
                            Ok(list) => io.emit(&json!({"masterCategories":list}))?,
                            Err(_) => {}
                        }
                    }
                    graph::sync_pages(io, &mut g, &folders, &data["cursors"], |io| {
                        io.refresh(&mut config, false, |c| oauth::access(c, env))?;
                        Ok(graph::Graph::new(&val(&config, "/oauth/accessToken"), env))
                    })?;
                    if let Ok(overrides) = g.classification_overrides() {
                        io.emit(&json!({"classificationOverrides":overrides}))?;
                    }
                    if let Some(done) = data["backfill"].as_array() {
                        graph::backfill_conversations(io, &g, &folders, done)?;
                    }
                    io.emit(&json!({"ok":true}))
                }
                _ => Err("Unknown provider operation.".into()),
            }
        }
        "imap" | "proton" => {
            if op == "connect" && config["google"] == true {
                config = google::sign_in(env, grant(&config)?)?;
            }
            imap::check(&mut config)?;
            if op == "send" {
                let bytes = google::with_auth(io, &mut config, env, |c| smtp::send(c, &data["body"]))?;
                if data["due"] == true || data["replacement"] == true {
                    if let Err(e) = imap::append_sent(&config, &bytes) {
                        return io.emit(
                            &json!({"ok":true,"notice":format!("Message sent, but saving a Sent copy failed. {e}")}),
                        );
                    }
                }
                return io.emit(&json!({"ok":true}));
            }
            if op == "attachments" {
                return Err("IMAP messages arrive with their attachments.".into());
            }
            if op == "rsvp" || op == "meeting" {
                return Err("Answering meeting invitations needs a Microsoft account.".into());
            }
            if matches!(op.as_str(), "auto-replies" | "set-auto-replies") {
                return Err(crate::autoreply::NOT_AVAILABLE.into());
            }
            if matches!(op.as_str(), "list-organizer" | "organizer") {
                return Err("Calendar, contacts and tasks sync with Microsoft accounts only.".into());
            }
            let mut c = if op == "connect" {
                // The authorization code just minted this token.
                imap::open(&config)?
            } else {
                google::with_auth(io, &mut config, env, imap::open)?
            };
            let result = match op.as_str() {
                "copy-message" => {
                    let result = imap::apply(&config, &mut c, &val(&data, "/remote"),
                        &json!({"type":"copy","value":data["destination"]}), |_| Ok(()))?;
                    io.emit(&result)
                }
                "queue" => queue(io, &config, &mut c),
                "folder" => {
                    let name = val(&data, "/name");
                    let created = imap::create_folder(&config, &mut c, &name);
                    let folders = match created {
                        Ok(()) => imap::folders(&config, &mut c)?,
                        Err(e) if data["ensure"] == true => {
                            let folders = imap::folders(&config, &mut c)?;
                            config["folders"] = json!(folders);
                            if crate::timed::folder(&config, "name", &name).is_none() {
                                return Err(e);
                            }
                            folders
                        }
                        Err(e) => return Err(e),
                    };
                    io.emit(&json!({"folders":folders}))
                }
                "connect" => {
                    config["folders"] = json!(imap::folders(&config, &mut c)?);
                    io.emit(&json!({"account":config}))
                }
                "sync" => {
                    let folders = imap::folders(&config, &mut c)?;
                    io.emit(&json!({"folders":folders}))?;
                    imap::sync(io, &config, &mut c, &folders, &data["cursors"])?;
                    io.emit(&json!({"ok":true}))
                }
                _ => Err("Unknown provider operation.".into()),
            };
            c.logout();
            result
        }
        _ => Err("Unknown mail provider.".into()),
    }
}
