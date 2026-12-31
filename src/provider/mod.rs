//! Provider mode: `bareed-desktop --provider`. One short-lived process per
//! network job. It reads a request line from stdin, talks to the mail
//! service and writes newline-delimited JSON events to stdout. It never
//! opens the mailbox database; the desktop process owns all storage.
mod address_book;
pub mod autoconfig;
pub mod bridge;
pub mod delivery;
pub mod google;
mod google_tasks;
pub mod graph;
pub mod imap;
pub mod mime;
pub mod net;
pub mod oauth;
pub(crate) mod online;
pub(crate) mod protection;
pub(crate) mod proton;
pub(crate) mod rights;
mod server;
#[cfg(test)]
pub(crate) use server::{test_create_confirmed_reload_fail, test_sieve_create_refusal};
#[cfg(test)]
pub mod fixtures;
pub mod smtp;
#[cfg(test)]
mod tests;
#[cfg(test)]
pub mod todo_fixture;

use crate::{store::val, Result};
use serde_json::{json, Value};
use std::io::{BufRead, Write};
use std::sync::{Arc, Mutex};

pub(crate) const SOURCE_LIMIT: usize = 32 * 1024 * 1024;

// Bound each IPC line independently of message size. The receiver commits
// an export only after the final byte count has been verified.
fn source_chunk(io: &mut Io, bytes: &[u8]) -> Result<()> {
    use base64::Engine;
    for chunk in bytes.chunks(48 * 1024) {
        io.emit(&json!({"source":base64::engine::general_purpose::STANDARD.encode(chunk)}))?;
    }
    Ok(())
}

fn emit_source(io: &mut Io, mut input: impl std::io::Read, export: bool) -> Result<()> {
    let mut buf = vec![0; 48 * 1024];
    let mut total = 0u64;
    loop {
        let n = input.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if !export && total > SOURCE_LIMIT as u64 {
            return io.emit(&json!({"tooLarge":true}));
        }
        source_chunk(io, &buf[..n])?;
    }
    io.emit(&json!({"done":total}))
}

/// The provider may have delivered a message even though the call failed.
#[derive(Debug)]
pub struct Uncertain(pub String);
impl std::fmt::Display for Uncertain {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Uncertain {}

/// The server refused a change for good (an IMAP BAD, or a NO whose
/// response code says retrying can't help), rather than failing to answer.
#[derive(Debug)]
pub struct Refused(pub String);
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Refused {}
/// The message a change was meant for is no longer where Bareed last saw it
/// on the server: deleted, or moved by someone else.
#[derive(Debug)]
pub struct Gone(pub String);
impl std::fmt::Display for Gone {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Gone {}
/// Copies the messages `remotes` one by one. A message gone from the server is
/// passed over, and `gone` says why; any other failure stops, and says why beside what was copied
/// until then, so nothing is copied twice by trying it all again. A failure
/// before the first copy is an error. After `COPY_TURN` the rest is left for
/// another call, and `tried` says where to go on: the caller stops waiting
/// for an answer that takes too long, and would not know what was copied.
fn copy_each(
    data: &Value,
    turn: std::time::Duration,
    mut one: impl FnMut(&str) -> Result<Value>,
) -> Result<Value> {
    let (mut copied, mut gone, mut stopped, mut tried) = (vec![], None, Value::Null, 0);
    let started = std::time::Instant::now();
    let remotes: Vec<&str> = data["remotes"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(Value::as_str)
        .collect();
    for remote in &remotes {
        if tried > 0 && started.elapsed() >= turn {
            break;
        }
        tried += 1;
        match one(remote) {
            Ok(copy) => copied.push(copy),
            Err(e) if e.downcast_ref::<Gone>().is_some() => {
                gone = Some(crate::i18n::tr_str(&e.to_string()))
            }
            Err(e) if copied.is_empty() => return Err(e),
            Err(e) => {
                stopped = json!(crate::i18n::tr_str(&e.to_string()));
                break;
            }
        }
    }
    Ok(json!({"copied":copied,"stopped":stopped,"tried":tried,"gone":gone}))
}
/// How long one call copies messages: well under the caller's wait.
const COPY_TURN: std::time::Duration = std::time::Duration::from_secs(60);

/// The server definitively rejected a conditional timed MOVE without executing
/// it (Graph 4xx or IMAP BAD / definitive refusal NO with no COPYUID/EXPUNGE/
/// VANISHED evidence) after source preflight confirmed the message was still in
/// its source folder, so the queue may safely clear its `attempted` checkpoint.
#[derive(Debug)]
pub struct MoveNotExecuted(pub Box<dyn std::error::Error>);
impl std::fmt::Display for MoveNotExecuted {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for MoveNotExecuted {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}
fn unwrap_not_executed<'a>(
    e: &'a (dyn std::error::Error + 'static),
) -> &'a (dyn std::error::Error + 'static) {
    e.downcast_ref::<MoveNotExecuted>()
        .map_or(e, |m| m.0.as_ref())
}

/// What a failed change means for the change queue.
#[derive(Debug, PartialEq, Eq, Clone, Copy)]
pub enum Outcome {
    /// Try again later: connection trouble, a busy or full server,
    /// throttling, a server error, or a refusal without a final reason.
    Retry,
    /// The server will never take this change.
    Refused,
    /// The message isn't where the change expected it on the server.
    Gone,
}
/// Classifies a failed change. IMAP answers are classified where they arise
/// (see `imap::No::is_final`); Graph's by status: 400 and 403 are final unless
/// Microsoft names throttling (see `throttled`), 404 is gone only for
/// `ErrorItemNotFound` (a missing folder `ErrorFolderNotFound` is refused, and
/// any other 404 is retried), 410 is gone unless it names a missing folder,
/// and 429 and 5xx are worth retrying.
pub fn outcome(e: &(dyn std::error::Error + 'static)) -> Outcome {
    let e = unwrap_not_executed(e);
    if e.downcast_ref::<Refused>().is_some() {
        return Outcome::Refused;
    }
    if e.downcast_ref::<Gone>().is_some() {
        return Outcome::Gone;
    }
    if let Some(no) = imap::no_of(e) {
        return if no.is_final() {
            Outcome::Refused
        } else {
            Outcome::Retry
        };
    }
    if let Some(status) = e.downcast_ref::<graph::Status>() {
        return match status.0 {
            400 | 403 if throttled(&status.1) => Outcome::Retry,
            400 | 403 => Outcome::Refused,
            404 if status.1.eq_ignore_ascii_case("ErrorItemNotFound") => Outcome::Gone,
            404 if status.1.eq_ignore_ascii_case("ErrorFolderNotFound") => Outcome::Refused,
            404 => Outcome::Retry,
            410 if status.1.eq_ignore_ascii_case("ErrorFolderNotFound") => Outcome::Refused,
            410 => Outcome::Gone,
            _ => Outcome::Retry,
        };
    }
    Outcome::Retry
}
/// Whether Microsoft's answer names throttling, quota or message limits
/// (ApplicationThrottled, MailboxConcurrency, TooManyRequests,
/// ErrorExceededMessageLimit, ErrorQuotaExceeded and the like), which it sends
/// with 400 and 403 too: worth retrying with backoff.
pub fn throttled(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    [
        "throttl",
        "concurrency",
        "toomanyrequests",
        "too many requests",
        "ratelimit",
        "rate limit",
        "exceededmessagelimit",
        "quotaexceeded",
        "quota exceeded",
    ]
    .iter()
    .any(|w| lower.contains(w))
}
/// Whether an error signals rate limiting / throttling so the queue should
/// back off for the rest of this round.
fn is_throttled(e: &(dyn std::error::Error + 'static)) -> bool {
    unwrap_not_executed(e)
        .downcast_ref::<graph::Status>()
        .is_some_and(|s| s.0 == 429 || (matches!(s.0, 400 | 403) && throttled(&s.1)))
}
/// Refusal of a queued Proton request that may apply to the entire session.
#[derive(Debug)]
struct QueueRefusal;
impl std::fmt::Display for QueueRefusal {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(crate::i18n::tr("Proton rejected this change."))
    }
}
impl std::error::Error for QueueRefusal {}

/// The queue's answer for a change that failed.
fn failure(e: &(dyn std::error::Error + 'static)) -> Value {
    let mut answer = provider_error(e);
    if e.is::<QueueRefusal>() {
        answer["queueRefusal"] = json!(true);
    }
    if e.downcast_ref::<MoveNotExecuted>().is_some() {
        answer["notExecuted"] = json!(true);
    }
    match outcome(e) {
        Outcome::Refused => answer["refused"] = json!(true),
        Outcome::Gone => answer["gone"] = json!(true),
        Outcome::Retry => {
            if is_throttled(e) {
                answer["throttled"] = json!(true);
            }
        }
    }
    answer
}

/// Largest single IPC JSON line accepted between desktop and provider.
pub const MAX_IPC_LINE: usize = 256 * 1024 * 1024;

/// Newline-delimited JSON to and from the desktop process.
#[derive(Clone)]
pub struct Io {
    input: Arc<Mutex<Box<dyn BufRead + Send>>>,
    output: Arc<Mutex<Box<dyn Write + Send>>>,
    emitted: Arc<std::sync::atomic::AtomicUsize>,
    coordinate_refresh: bool,
}
impl Io {
    pub fn new(input: impl BufRead + Send + 'static, output: impl Write + Send + 'static) -> Self {
        Self {
            input: Arc::new(Mutex::new(Box::new(input))),
            output: Arc::new(Mutex::new(Box::new(output))),
            emitted: Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            coordinate_refresh: false,
        }
    }
    pub fn emitted(&self) -> usize {
        self.emitted.load(std::sync::atomic::Ordering::Relaxed)
    }
    /// Ask the desktop to serialize exchanges for this mailbox. A sibling
    /// may already have replaced the rejected or expired token while we waited.
    fn refresh(
        &mut self,
        config: &mut Value,
        settings: bool,
        issue: impl FnOnce(&Value) -> Result<Value>,
    ) -> Result<()> {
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
    /// Tells the desktop how far a send has come and waits until it has
    /// written that down. Without its answer the send goes no further.
    pub fn step(&mut self, v: &Value) -> Result<()> {
        self.emit(v)?;
        if self.receive()?["continue"] == true {
            Ok(())
        } else {
            Err("Sending was interrupted before the message left.".into())
        }
    }
    pub fn emit(&mut self, v: &Value) -> Result<()> {
        let mut output = self.output.lock().unwrap_or_else(|e| e.into_inner());
        serde_json::to_writer(&mut *output, v)?;
        output.write_all(b"\n")?;
        output.flush()?;
        self.emitted
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Ok(())
    }
    pub fn receive(&mut self) -> Result<Value> {
        use std::io::Read;
        let mut buf = zeroize::Zeroizing::new(Vec::new());
        let n = {
            let mut input = self.input.lock().unwrap_or_else(|e| e.into_inner());
            (&mut *input)
                .take((MAX_IPC_LINE + 1) as u64)
                .read_until(b'\n', &mut buf)?
        };
        if n == 0 {
            return Err("Bareed closed the provider connection.".into());
        }
        if buf.len() > MAX_IPC_LINE {
            return Err("Provider IPC message exceeds size limit.".into());
        }
        Ok(serde_json::from_slice(&buf)?)
    }
}

/// Where the provider connects. Tests point these at loopback fixtures.
pub struct Env {
    pub graph: String,
    pub authority: String,
    pub https_only: bool,
    pub browser: fn(&str) -> Result<()>,
    /// Addresses of the mailboxes mounted beside the account's own, by mount.
    pub mailboxes: Arc<std::collections::BTreeMap<String, String>>,
}
impl Env {
    /// The same places, for an account with these mailboxes mounted.
    fn with_mailboxes(&self, mounted: &Value) -> Self {
        let mailboxes = mounted
            .as_object()
            .into_iter()
            .flatten()
            .filter_map(|(mount, address)| Some((mount.clone(), address.as_str()?.to_owned())))
            .collect();
        Self {
            graph: self.graph.clone(),
            authority: self.authority.clone(),
            https_only: self.https_only,
            browser: self.browser,
            mailboxes: Arc::new(mailboxes),
        }
    }
}
impl Default for Env {
    fn default() -> Self {
        Self {
            graph: graph::BASE.into(),
            authority: oauth::AUTHORITY.into(),
            https_only: true,
            browser: net::open_browser,
            mailboxes: Default::default(),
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
            authority: t["authority"]
                .as_str()
                .unwrap_or(oauth::AUTHORITY)
                .to_owned(),
            https_only: false,
            browser: oauth::tests::follow_redirect,
            mailboxes: Default::default(),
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

/// Whether a failed send certainly sent nothing and may work later without
/// any change: no connection, a server that can't be reached or looked up,
/// a connection that dropped before the message was handed over, a 4xx
/// answer, or throttling. These wait in the Outbox and are tried again.
/// An uncertain or permanent failure, and a certificate problem, never are.
pub fn transient(e: &(dyn std::error::Error + 'static)) -> bool {
    failure_passes(e, false)
}
/// The part of `transient` where no server answered: the connection is down.
pub fn unreachable(e: &(dyn std::error::Error + 'static)) -> bool {
    failure_passes(e, true)
}
fn failure_passes(e: &(dyn std::error::Error + 'static), only_unreachable: bool) -> bool {
    use std::io::ErrorKind;
    let e = unwrap_not_executed(e);
    if e.is::<Uncertain>() || e.is::<smtp::Permanent>() || net::is_certificate_error(e) {
        return false;
    }
    let io_kind = |k: ErrorKind| {
        matches!(
            k,
            ErrorKind::TimedOut
                | ErrorKind::WouldBlock
                | ErrorKind::ConnectionRefused
                | ErrorKind::ConnectionReset
                | ErrorKind::ConnectionAborted
                | ErrorKind::NotConnected
                | ErrorKind::BrokenPipe
                | ErrorKind::UnexpectedEof
                | ErrorKind::AddrNotAvailable
                | ErrorKind::NetworkUnreachable
                | ErrorKind::HostUnreachable
                | ErrorKind::NetworkDown
        )
    };
    let mut next: Option<&(dyn std::error::Error + 'static)> = Some(e);
    while let Some(err) = next {
        if err.is::<net::Unreachable>() {
            return true;
        }
        if err.is::<smtp::Deferred>() {
            return !only_unreachable;
        }
        if let Some(io) = err.downcast_ref::<std::io::Error>() {
            if io_kind(io.kind()) {
                return true;
            }
        }
        if let Some(http) = err.downcast_ref::<ureq::Error>() {
            match http {
                // A timeout once the message itself was handed over is Uncertain, above.
                ureq::Error::Timeout(_) => return true,
                ureq::Error::Io(io) if io_kind(io.kind()) => return true,
                ureq::Error::Tls(_)
                | ureq::Error::Rustls(_)
                | ureq::Error::BadUri(_)
                | ureq::Error::RequireHttpsOnly(_) => return false,
                other if net::never_sent(other) => return true,
                _ => {}
            }
        }
        if let Some(status) = err.downcast_ref::<graph::Status>() {
            // A server error for the message itself is Uncertain; this one came before it.
            return !only_unreachable
                && (status.0 == 429
                    || status.0 >= 500
                    || (matches!(status.0, 400 | 403) && throttled(&status.1)));
        }
        if let Some(refused) = err.downcast_ref::<address_book::Refused>() {
            return !only_unreachable && matches!(refused.0, 408 | 429 | 500..=599);
        }
        if let Some(status) = google_tasks::status_of(err) {
            return !only_unreachable && matches!(status, 408 | 429 | 500..=599);
        }
        if let Some(status) = proton::status_of(err) {
            return !only_unreachable && (status == 429 || status >= 500);
        }
        next = err.source();
    }
    false
}

/// Shown when a message went out but its copy for the Sent folder didn't.
pub const NO_SENT_COPY: &str = "Message sent, but saving a Sent copy failed. {}";
pub fn provider_error(e: &(dyn std::error::Error + 'static)) -> Value {
    let e = unwrap_not_executed(e);
    let certificate = net::is_certificate_error(e);
    json!({
        "error":e.to_string().chars().take(300).collect::<String>(),
        "uncertain":e.downcast_ref::<Uncertain>().is_some(),
        "transient":transient(e),
        "unreachable":unreachable(e),
        "status":graph::status_of(e)
            .or_else(|| e.downcast_ref::<address_book::Refused>().map(|r| r.0))
            .or_else(|| google_tasks::status_of(e)),
        "permanent":e.is::<smtp::Permanent>() || certificate,
        "certificate":certificate,
        "needsConsent":oauth::is_consent_required(e)
    })
}

/// Entry point for `--provider`. Never returns.
pub fn main() -> ! {
    #[cfg(unix)]
    watch_parent();
    let done = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let mut io = Io::new(
            std::io::BufReader::new(std::io::stdin()),
            std::io::BufWriter::new(std::io::stdout()),
        );
        let outcome = io
            .receive()
            .and_then(|req| run(&mut io, req, &Env::default()));
        if let Err(e) = outcome {
            let _ = io.emit(&provider_error(e.as_ref()));
        }
    }));
    if done.is_err() {
        // Nobody reads the errors of this process: the desktop logs where it stopped.
        let frame =
            crate::diagnostics::provider_panic_frame(&crate::diagnostics::take_thread_panic());
        let mut out = std::io::stdout();
        let _ = writeln!(out, "{frame}");
        let _ = out.flush();
        std::process::exit(101)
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
    #[serde(default, rename = "keepServer")]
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
pub(crate) fn queue_with(
    io: &mut Io,
    mut apply: impl FnMut(&mut Io, &str, &Value) -> Result<Value>,
    mut locate: impl FnMut(&mut Io, &str) -> Result<Value>,
) -> Result<()> {
    io.emit(&json!({"ready":true}))?;
    loop {
        let job = io.receive()?;
        if job.is_null() {
            break;
        }
        if job.get("bulk").is_some() {
            // Whole-folder jobs pause for review instead of guessing.
            let items = bulk_items(&job)?;
            let e: Box<dyn std::error::Error> =
                "Review: folder actions are not available for this account yet".into();
            io.emit(&json!({"results": bulk_error(&items, e.as_ref())}))?;
            continue;
        }
        if let Some(items) = job["batch"].as_array() {
            let list: Vec<Value> = items
                .iter()
                .map(|j| match apply(io, &val(j, "/remote"), &j["action"]) {
                    Ok(reply) => reply,
                    Err(e) => failure(e.as_ref()),
                })
                .collect();
            io.emit(&json!({"results": list}))?;
            continue;
        }
        // Report each failure and keep going, so one bad message cannot
        // reorder or block later changes.
        let result = if job["reconcile"] == true {
            locate(io, &val(&job, "/remote"))
        } else {
            apply(io, &val(&job, "/remote"), &job["action"])
        };
        match result {
            Ok(reply) => io.emit(&reply)?,
            Err(e) => io.emit(&failure(e.as_ref()))?,
        }
    }
    io.emit(&json!({"ok":true}))
}
/// Runs the IMAP change queue. Each job is a bulk folder batch (`bulk`), a
/// regular batch (`batch`), a change to replay (`remote`, `action`), or a
/// request to locate a message (`reconcile`). When the underlying connection
/// is poisoned, marks the failure `"disconnected": true` and ends the queue so
/// the caller stops immediately without burning attempts on remaining items.
fn queue(io: &mut Io, config: &Value, c: &mut imap::Imap) -> Result<()> {
    let each = |io: &mut Io, c: &mut imap::Imap, job: &Value| -> (Result<Value>, bool) {
        let remote = val(job, "/remote");
        let res = if job["reconcile"] == true {
            imap::locate(config, c, &remote, &job["message"])
        } else {
            imap::apply(config, c, &remote, &job["action"], |event| {
                io.emit(event)?;
                if event["prepared"] == true && io.receive()?["continue"] != true {
                    return Err("Timed move interrupted.".into());
                }
                Ok(())
            })
        };
        (res, c.is_poisoned())
    };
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
            if c.is_poisoned() {
                break;
            }
            continue;
        }
        if let Some(items) = job["batch"].as_array() {
            let mut list = Vec::with_capacity(items.len());
            let mut disconnected = false;
            for item in items {
                if disconnected {
                    list.push(json!({"error":"The mail server closed the connection.","disconnected":true}));
                    continue;
                }
                let (result, stop) = each(io, c, item);
                match result {
                    Ok(reply) => list.push(reply),
                    Err(e) => {
                        let mut answer = failure(e.as_ref());
                        if stop {
                            answer["disconnected"] = json!(true);
                        }
                        list.push(answer);
                    }
                }
                if stop {
                    disconnected = true;
                }
            }
            io.emit(&json!({"results": list}))?;
            if disconnected {
                break;
            }
            continue;
        }
        // Report each failure and keep going, so one bad message cannot
        // reorder or block later changes, unless the connection itself failed.
        let (result, stop) = each(io, c, &job);
        match result {
            Ok(answer) => io.emit(&answer)?,
            Err(e) => {
                let mut answer = failure(e.as_ref());
                if stop {
                    answer["disconnected"] = json!(true);
                }
                io.emit(&answer)?;
            }
        }
        if stop {
            break;
        }
    }
    io.emit(&json!({"ok":true}))
}

/// Runs one standard-scope Graph call. When Microsoft Graph rejects a cached
/// access token early with HTTP 401 (Continuous Access Evaluation, network
/// change, or sleep/resume before `expiresAt`), refreshes once through the
/// shared per-account handshake, updates `config` and `g`, and retries.
fn with_graph_auth<T>(
    io: &mut Io,
    config: &mut Value,
    g: &mut graph::Graph,
    env: &Env,
    timeout_secs: Option<u64>,
    mut f: impl FnMut(&graph::Graph) -> Result<T>,
) -> Result<T> {
    match f(g) {
        Ok(v) => Ok(v),
        Err(e) if graph::status_of(e.as_ref()) == Some(401) => {
            io.refresh(config, false, |c| oauth::access(c, env))?;
            let token = val(config, "/oauth/accessToken");
            *g = match timeout_secs {
                Some(secs) => graph::Graph::with_timeout(&token, env, secs),
                None => graph::Graph::new(&token, env),
            };
            f(g)
        }
        Err(e) => Err(e),
    }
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
            io.refresh(config, true, |c| {
                oauth::settings_access(c, env, needs_consent)
            })?;
            *g = graph::Graph::new(&val(config, "/oauth/accessToken"), env);
            f(g).map_err(|err| {
                if graph::status_of(err.as_ref()) == Some(403)
                    || (needs_consent == crate::server_rules::CONSENT
                        && graph::status_of(err.as_ref()) == Some(401))
                {
                    oauth::ConsentRequired(needs_consent.to_owned()).into()
                } else {
                    err
                }
            })
        }
        Err(e) => Err(e),
    })();
    if needs_consent == crate::categories::NEEDS_CONSENT {
        let missing = matches!(&result, Err(e) if oauth::is_consent_required(e.as_ref()));
        if missing || (result.is_ok() && config["categoryConsentMissing"] == true) {
            config["categoryConsentMissing"] = json!(missing);
            io.emit(&json!({"credentials":{"categoryConsentMissing":missing}}))?;
        }
    }
    result
}

/// Learns a work or school account's own organization once and caches it on
/// the account, so the picture policy can tell its stamps on a message from a
/// sender's. It asks for nothing beyond the sign-in's existing `User.Read`.
/// When the organization cannot be read, the policy keeps treating the
/// account as before, and the next sync tries again.
fn learn_tenant(io: &mut Io, config: &mut Value, g: &graph::Graph) -> Result<()> {
    static WARNING: std::sync::Once = std::sync::Once::new();
    let home = val(config, "/homeId");
    let tenant = home.rsplit_once('.').map_or("", |(_, tenant)| tenant);
    // Only a directory tenant has an organization to read: personal accounts
    // sign in to one fixed tenant that the policy already knows.
    let known = config["tenant"].is_object()
        || crate::pictures::OwnTenant::from_config(config).is_some()
        || tenant.len() != 36;
    if known {
        return Ok(());
    }
    match g.organization() {
        Ok(found) => {
            config["tenant"] = found.clone();
            io.emit(&json!({"credentials":{"tenant":found}}))
        }
        Err(_) => {
            WARNING.call_once(|| {
                eprintln!("Bareed W_TENANT: Could not read the account's organization. Messages are checked without it.")
            });
            Ok(())
        }
    }
}

/// Refreshes Microsoft Graph mailbox aliases from `/me` at most once per 24h using the
/// already-granted `User.Read` scope (no new OAuth scopes). Records the attempt timestamp
/// on failure so a transient error backs off instead of retrying every sync.
fn refresh_outlook_aliases(io: &mut Io, config: &mut Value, g: &graph::Graph) -> Result<()> {
    let last = config["providerAliasesFetchedAt"].as_i64().unwrap_or(0);
    let now_ts = chrono::Utc::now().timestamp();
    if last > 0 && last <= now_ts && now_ts - last < 86_400 {
        return Ok(());
    }
    match oauth::fetch_graph_me(g, oauth::GraphMeFallback::OnlyOn400) {
        Ok((me, true)) => {
            let aliases = oauth::extract_graph_mailbox_aliases(&me, &val(config, "/email"));
            config["providerAliases"] = json!(aliases);
            config["providerAliasesFetchedAt"] = json!(now_ts);
            io.emit(&json!({
                "providerAliases": aliases,
                "providerAliasesFetchedAt": now_ts,
            }))
        }
        Ok((me, false)) => {
            // Reduced HTTP 400 fallback (`mail,userPrincipalName`): merge into existing
            // `providerAliases` so known proxy aliases are never wiped.
            let aliases = oauth::extract_graph_mailbox_aliases(&me, &val(config, "/email"));
            let mut merged: Vec<String> = config["providerAliases"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect();
            for a in &aliases {
                if !merged.contains(a) {
                    merged.push(a.clone());
                }
            }
            config["providerAliases"] = json!(merged);
            config["providerAliasesFetchedAt"] = json!(now_ts);
            io.emit(&json!({
                "providerAliasesMerge": aliases,
                "providerAliasesFetchedAt": now_ts,
            }))
        }
        Err(_) => {
            config["providerAliasesFetchedAt"] = json!(now_ts);
            io.emit(&json!({"providerAliasesAttemptedAt": now_ts}))
        }
    }
}

/// Reads Gmail's "Send mail as" list once a day. A failure waits a day too,
/// and never stops the sync.
fn refresh_gmail_aliases(io: &mut Io, config: &mut Value, env: &Env) -> Result<()> {
    let last = config["providerAliasesFetchedAt"].as_i64().unwrap_or(0);
    let now = chrono::Utc::now().timestamp();
    let fresh = last > 0 && last <= now && now - last < 86_400;
    // Tests with a server of their own say so; the others have no Gmail.
    let absent = cfg!(test) && !config["testEnv"]["gmail"].is_string();
    if config["google"] != true || fresh || absent {
        return Ok(());
    }
    match server::gmail::send_as(config, io, env) {
        Ok((aliases, names)) => io.emit(&json!({
            "providerAliases": aliases,
            "aliasNames": names,
            "providerAliasesFetchedAt": now,
        })),
        Err(_) => io.emit(&json!({"providerAliasesAttemptedAt": now})),
    }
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
            let mut results = g
                .folder_batch(&items)
                .unwrap_or_else(|e| bulk_error(&items, e.as_ref()));
            let mut refresh_expired = false;
            if !refreshed && results.iter().any(|r| r["status"] == 401) {
                refreshed = true;
                // Refresh through the shared per-account handshake so another
                // worker's newer sign-in is reused rather than rotated again.
                match io.refresh(config, false, |c| oauth::access(c, env)) {
                    Ok(()) => {
                        *g = graph::Graph::new(&val(config, "/oauth/accessToken"), env);
                        let retry: Vec<_> = items
                            .into_iter()
                            .filter_map(|mut i| {
                                let r = results.iter().find(|r| {
                                    r["sequence"] == i["sequence"] && r["status"] == 401
                                })?;
                                if r["verify"] == true {
                                    i["verify"] = json!(true);
                                }
                                Some(i)
                            })
                            .collect();
                        results.retain(|r| r["status"] != 401);
                        results.extend(
                            g.folder_batch(&retry)
                                .unwrap_or_else(|e| bulk_error(&retry, e.as_ref())),
                        );
                    }
                    Err(e) if e.to_string() == oauth::EXPIRED => {
                        refresh_expired = true;
                    }
                    Err(_) => {}
                }
            }
            for r in &mut results {
                if r["status"] == 401 {
                    r["review"] = json!(true);
                    r["error"] = json!(if refresh_expired {
                        oauth::EXPIRED
                    } else {
                        "Sign in again to finish these changes."
                    });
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
            let mut outcomes = g.apply_batch_outcomes(&pairs);
            let mut refresh_expired = false;
            if !refreshed
                && outcomes.iter().any(|r| {
                    r.as_ref()
                        .is_err_and(|e| graph::status_of(e.as_ref()) == Some(401))
                })
            {
                refreshed = true;
                match io.refresh(config, false, |c| oauth::access(c, env)) {
                    Ok(()) => {
                        *g = graph::Graph::new(&val(config, "/oauth/accessToken"), env);
                        let retry_indices: Vec<usize> = outcomes
                            .iter()
                            .enumerate()
                            .filter_map(|(idx, r)| {
                                r.as_ref()
                                    .err()
                                    .filter(|e| graph::status_of(e.as_ref()) == Some(401))
                                    .map(|_| idx)
                            })
                            .collect();
                        let retry_pairs: Vec<(String, Value)> = retry_indices
                            .iter()
                            .map(|&idx| pairs[idx].clone())
                            .collect();
                        for (idx, retried) in retry_indices
                            .into_iter()
                            .zip(g.apply_batch_outcomes(&retry_pairs))
                        {
                            outcomes[idx] = retried;
                        }
                    }
                    Err(e) if e.to_string() == oauth::EXPIRED => {
                        refresh_expired = true;
                    }
                    Err(_) => {}
                }
            }
            let list: Vec<Value> = outcomes
                .into_iter()
                .map(|r| match r {
                    Ok(answer) => answer,
                    Err(e) if refresh_expired && graph::status_of(e.as_ref()) == Some(401) => {
                        json!({"error": oauth::EXPIRED})
                    }
                    Err(e) => failure(e.as_ref()),
                })
                .collect();
            io.emit(&json!({"results": list}))?;
            continue;
        }
        let remote = val(&job, "/remote");
        let mut checkpoint_sent = false;
        let mut run_single = |g: &graph::Graph, io: &mut Io| -> Result<Value> {
            if job["reconcile"] == true {
                g.locate(&remote)
            } else {
                g.apply_with_checkpoint(&remote, &job["action"], || {
                    if !checkpoint_sent {
                        io.emit(&json!({"prepared": true}))?;
                        if io.receive()?["continue"] != true {
                            return Err("Timed move interrupted.".into());
                        }
                        checkpoint_sent = true;
                    }
                    Ok(())
                })
            }
        };
        let mut refresh_expired = false;
        let mut result = run_single(g, io);
        if !refreshed
            && result
                .as_ref()
                .is_err_and(|e| graph::status_of(e.as_ref()) == Some(401))
        {
            refreshed = true;
            match io.refresh(config, false, |c| oauth::access(c, env)) {
                Ok(()) => {
                    *g = graph::Graph::new(&val(config, "/oauth/accessToken"), env);
                    result = run_single(g, io);
                }
                Err(e) if e.to_string() == oauth::EXPIRED => {
                    refresh_expired = true;
                }
                Err(_) => {}
            }
        }
        match result {
            Ok(response) => io.emit(&response)?,
            Err(e) if refresh_expired && graph::status_of(e.as_ref()) == Some(401) => {
                io.emit(&json!({"error": oauth::EXPIRED}))?;
            }
            Err(e) => io.emit(&failure(e.as_ref()))?,
        }
    }
    io.emit(&json!({"ok":true}))
}

pub fn run(io: &mut Io, mut data: Value, env: &Env) -> Result<()> {
    io.coordinate_refresh = data["coordinateRefresh"] == true;
    let env = &env.with_mailboxes(&data["config"]["sharedMailboxes"]);
    let op = val(&data, "/op");
    if op == "send" {
        delivery::validate(&data["config"], &data["body"])?;
    }
    if op == "autoconfig" {
        return io.emit(&autoconfig::lookup(&val(&data, "/email"))?);
    }
    if op == "inspect-bridge" {
        return io.emit(&bridge::inspect(&data["config"])?);
    }
    if op == "contact-photo" && data["config"]["provider"] == "proton-native" {
        proton::wipe(&mut data["config"]);
        return io.emit(&json!({"noPhoto":true}));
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
            if op == "onenote" {
                if config["notesEnabled"] != true {
                    return Err(crate::i18n::tr("Connect OneNote first.").into());
                }
                if !oauth::usable(&config["oauth"])
                    || !val(&config, "/oauth/scope")
                        .split_whitespace()
                        .any(|s| s.eq_ignore_ascii_case("Notes.ReadWrite"))
                {
                    io.refresh(&mut config, true, |c| oauth::notes_access(c, env))?;
                }
                let g = graph::Graph::new(&val(&config, "/oauth/accessToken"), env);
                return io.emit(&g.note(&data["note"])?);
            }
            if op == "connect" {
                config = oauth::sign_in(&config, env, grant(&config)?)?;
            }
            if op == "exchange" {
                let b = &data["body"];
                let action = val(b, "/action");
                let permission = if action == "schedule" && b["rooms"] == true {
                    oauth::exchange_permission("rooms")
                } else {
                    oauth::exchange_permission(&action)
                };
                if let Some(scope) = permission {
                    if !crate::avatar::is_microsoft_work_account(&config) {
                        return Err(
                            crate::i18n::tr("Choose a Microsoft work or school account.").into(),
                        );
                    }
                    if !oauth::usable(&config["oauth"])
                        || !oauth::has_exchange_scope(&config, scope)
                    {
                        io.refresh(&mut config, true, |c| oauth::exchange_access(c, env, scope))?;
                    }
                } else if !oauth::usable(&config["oauth"]) {
                    io.refresh(&mut config, false, |c| oauth::access(c, env))?;
                }
                let g = graph::Graph::new(&val(&config, "/oauth/accessToken"), env);
                let result = g.exchange(&config, b);
                tracing::info!(
                    success = result.is_ok(),
                    delegated = b["owner"].is_string(),
                    "Microsoft resource request finished"
                );
                return io.emit(&result?);
            }
            // Automatic replies need a token that may manage mailbox settings.
            if matches!(op.as_str(), "auto-replies" | "set-auto-replies") {
                io.refresh(&mut config, true, |c| {
                    oauth::settings_access(c, env, crate::autoreply::NEEDS_CONSENT)
                })?;
                let g = graph::Graph::new(&val(&config, "/oauth/accessToken"), env);
                let setting = if op == "auto-replies" {
                    g.auto_replies()?
                } else if data["setting"]["calendar"].is_object() {
                    let change = &data["setting"];
                    let plan = g.vacation_plan(change)?;
                    if !change["preview"].is_array() {
                        return io.emit(&json!({"preview": plan}));
                    }
                    g.apply_vacation(change, &plan)?
                } else {
                    g.set_auto_replies(&data["setting"])?
                };
                return io.emit(&json!({"autoReplies":setting}));
            }
            if op == "server-rules" && data["change"]["kind"] != "list" {
                if let Err(e) = io.refresh(&mut config, true, |c| {
                    oauth::settings_access(c, env, crate::server_rules::CONSENT)
                }) {
                    let msg = e.to_string();
                    let needs_consent = oauth::is_consent_required(e.as_ref());
                    if data["change"]["kind"] != "check" {
                        return io.emit(&server::not_applied_json(
                            json!({"graph": true, "reorder": true}),
                            &msg,
                            needs_consent,
                        ));
                    }
                    return Err(e);
                }
            } else if op != "connect" && !oauth::usable(&config["oauth"]) {
                io.refresh(&mut config, false, |c| oauth::access(c, env))?;
            }
            let token = val(&config, "/oauth/accessToken");
            // Sending and downloading files may move tens of megabytes.
            let mut g = if (op == "attachments" && data["inline"] == true) || op == "policy-headers"
            {
                // One background picture worker serves the whole reading pane.
                graph::Graph::with_timeout(&token, env, 10)
            } else if matches!(op.as_str(), "send" | "attachments" | "message-source") {
                graph::Graph::with_timeout(&token, env, 900)
            } else {
                graph::Graph::new(&token, env)
            };
            match op.as_str() {
                "send" => {
                    let mut data = data.clone();
                    // The token may have been renewed with fewer permissions.
                    delivery::validate(&config, &data["body"])?;
                    let delegated = delivery::delegated(&data["body"])?;
                    if let Some(d) = &delegated {
                        data["body"]["delegatedSender"]["by"] = config["email"].clone();
                        if let Some(mount) = &d.mount {
                            if !config["sharedMailboxes"][mount.as_str()]
                                .as_str()
                                .is_some_and(|a| a.eq_ignore_ascii_case(&d.owner))
                            {
                                return Err(crate::i18n::tr(
                                    "This shared mailbox is no longer open in Bareed.",
                                )
                                .into());
                            }
                            g = g.scoped(mount)?;
                        }
                    }
                    // Microsoft answers a message only in the mailbox it is in. From
                    // another one it goes as a new message that names the original.
                    let source = val(&data, "/body/replyRemote");
                    let mount = delegated.as_ref().and_then(|d| d.mount.as_deref());
                    if !source.is_empty() && crate::store::mailboxes::owner(&source) != mount {
                        if let Some(fields) = data["body"].as_object_mut() {
                            fields.remove("replyRemote");
                            fields.remove("replyMethod");
                        }
                    }
                    let refused = |e: Box<dyn std::error::Error>| -> Box<dyn std::error::Error> {
                        if delegated.is_some() && graph::status_of(e.as_ref()) == Some(403) {
                            tracing::warn!(
                                event = "delegated.refused",
                                "Microsoft refused a delegated message"
                            );
                            return Box::new(Refused(crate::i18n::tr("Microsoft refused to send for this mailbox. Ask its owner for the Send As or Send on Behalf permission. Your draft is kept.").into()));
                        }
                        e
                    };
                    if data["body"]["receiptOriginal"].is_string() {
                        data["body"]["receiptSender"] = config["email"].clone();
                    }
                    let identity = delivery::identity(&config, &data["body"]);
                    if data["body"].is_object() {
                        let chosen = val(&data, "/body/deliveryFrom");
                        let from = match &delegated {
                            Some(d) => d.owner.clone(),
                            None if chosen.is_empty() => val(&config, "/email"),
                            None => chosen,
                        };
                        data["body"]["mimeSender"] = json!({"address":from,"name":identity.name,"replyTo":identity.reply_to});
                    }
                    let reply_to = identity.reply_to;
                    if !reply_to.is_empty() && data["body"].is_object() {
                        data["body"]["senderReplyTo"] = json!(reply_to);
                    }
                    let steps = data["steps"] == true;
                    let io = std::cell::RefCell::new(io);
                    let mut emit_step = |step: graph::Step| -> Result<()> {
                        if !steps {
                            return Ok(());
                        }
                        io.borrow_mut().step(&match step {
                            graph::Step::Creating(tag) => json!({"serverDraftTag":tag}),
                            graph::Step::Created(id, tag) => match tag {
                                Some(tag) => json!({"serverDraft":id,"serverDraftTagRemoved":tag}),
                                None => json!({"serverDraft":id}),
                            },
                            graph::Step::Removed(id) => json!({"serverDraftRemoved":id}),
                            graph::Step::TagRemoved(tag) => json!({"serverDraftTagRemoved":tag}),
                            graph::Step::Handover(id) => json!({"handover":true,"serverDraft":id}),
                        })
                    };
                    if protection::requested(&data["body"]) {
                        if data["body"]["sendAt"].is_number() || data["checkpoint"] == true {
                            return Err(crate::i18n::tr("Send protected Microsoft mail now. Server scheduling is unavailable.").into());
                        }
                        let wire = config["protectedWire"].as_str().unwrap_or_default();
                        g.send_protected(wire, &mut emit_step)?;
                        return io.borrow_mut().emit(&json!({"ok":true}));
                    }
                    if data["body"]["sendAt"].is_number() || data["checkpoint"] == true {
                        let remote = g
                            .schedule(
                                &data["body"],
                                |remote| {
                                    if data["checkpoint"] == true {
                                        let mut io = io.borrow_mut();
                                        io.emit(&json!({"prepared":remote}))?;
                                        if io.receive()?["continue"] != true {
                                            return Err("Scheduled send interrupted.".into());
                                        }
                                    }
                                    Ok(())
                                },
                                &mut emit_step,
                            )
                            .map_err(refused)?;
                        let res = io.borrow_mut().emit(&json!({"ok":true,"remote":remote}));
                        return res;
                    }
                    g.send_with(&data["body"], &mut emit_step)
                        .map_err(refused)?;
                    let res = io.borrow_mut().emit(&json!({"ok":true}));
                    res
                }
                "message-headers" => {
                    let headers = with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        g.message_headers(&val(&data, "/remote"))
                    })?;
                    io.emit(&headers)
                }
                "message-sizes" => {
                    let remotes: Vec<String> = data["remotes"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .map(str::to_owned)
                        .collect();
                    let sizes = with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        g.message_sizes(&remotes)
                    })?;
                    io.emit(&json!({"sizes":sizes}))
                }
                "message-source" => {
                    let remote = val(&data, "/remote");
                    let export = data["export"] == true;
                    let before = io.emitted();
                    match g.source(io, &remote, export) {
                        Err(e)
                            if io.emitted() == before
                                && graph::status_of(e.as_ref()) == Some(401) =>
                        {
                            io.refresh(&mut config, false, |c| oauth::access(c, env))?;
                            g = graph::Graph::with_timeout(
                                &val(&config, "/oauth/accessToken"),
                                env,
                                900,
                            );
                            g.source(io, &remote, export)
                        }
                        other => other,
                    }
                }
                "attachments" if data["inline"] == true => {
                    let pics = with_graph_auth(io, &mut config, &mut g, env, Some(10), |g| {
                        g.inline_pictures(&val(&data, "/remote"))
                    })?;
                    io.emit(&pics)
                }
                "contact-photo" => fetch_graph_contact_photo(io, &mut g, &mut config, env, &data),
                "policy-headers" => {
                    let policy = with_graph_auth(io, &mut config, &mut g, env, Some(10), |g| {
                        g.policy_headers(&val(&data, "/remote"))
                    })?;
                    io.emit(&json!({"policy": policy}))
                }
                "schedule-state" => {
                    let state = with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        let remote = val(&data, "/remote");
                        g.for_id(&remote)?.schedule_state(&remote)
                    })?;
                    io.emit(&json!({"state":state}))
                }
                "cancel-schedule" => {
                    let deadline = data["deadline"]
                        .as_i64()
                        .ok_or("Missing cancellation deadline")?;
                    let state = with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        let remote = val(&data, "/remote");
                        g.for_id(&remote)?.cancel_schedule(&remote, deadline)
                    })?;
                    io.emit(&json!({"state":state}))
                }
                "attachments" => {
                    let files = with_graph_auth(io, &mut config, &mut g, env, Some(900), |g| {
                        g.attachments(&val(&data, "/remote"))
                    })?;
                    io.emit(&files)
                }
                "queue" => queue_graph(io, &mut g, &mut config, env),
                "folder-rename" | "folder-delete" | "folder-move" | "folder-copy" => {
                    let path = format!("/me/mailFolders/{}", graph::quote(&val(&data, "/id")));
                    let parent = val(&data, "/parent");
                    let destination = if parent.is_empty() {
                        "msgfolderroot".to_owned()
                    } else {
                        parent
                    };
                    with_graph_auth(io, &mut config, &mut g, env, None, |g| match op.as_str() {
                        "folder-rename" => {
                            g.req(
                                "PATCH",
                                &path,
                                &[],
                                Some(&json!({"displayName":val(&data, "/name")})),
                            )?;
                            Ok(())
                        }
                        // Outlook moves a deleted folder, with its contents,
                        // into Deleted Items; one already there goes for good.
                        "folder-delete" if data["permanent"] == true => {
                            // Graph has no atomic empty-only delete precondition:
                            // GET counts followed by DELETE is a TOCTOU race with
                            // delivery or subfolder creation, so fail closed.
                            if data["ifEmpty"] == true {
                                let f = g.req(
                                    "GET",
                                    &path,
                                    &[("$select", "totalItemCount,childFolderCount")],
                                    None,
                                )?;
                                if f["totalItemCount"].as_u64() != Some(0)
                                    || f["childFolderCount"].as_u64() != Some(0)
                                {
                                    return Err(crate::i18n::tr(
                                        "Mail is in this folder now, so it was kept.",
                                    )
                                    .into());
                                }
                                return Err(crate::i18n::tr(
                                    "This mail server can't safely confirm the folder is empty before deleting it, so it was kept.",
                                )
                                .into());
                            }
                            g.req("DELETE", &path, &[], None)?;
                            Ok(())
                        }
                        "folder-delete" => {
                            g.req(
                                "POST",
                                &format!("{path}/move"),
                                &[],
                                Some(&json!({"destinationId":"deleteditems"})),
                            )?;
                            Ok(())
                        }
                        _ => {
                            let verb = if op == "folder-move" { "move" } else { "copy" };
                            g.req(
                                "POST",
                                &format!("{path}/{verb}"),
                                &[],
                                Some(&json!({"destinationId":destination})),
                            )?;
                            Ok(())
                        }
                    })?;
                    let folders =
                        with_graph_auth(io, &mut config, &mut g, env, None, |g| g.folders())?;
                    io.emit(&json!({"folders":folders}))
                }
                // Items deleted from Deleted Items wait in the recoverable
                // items folder; recovering puts them back in Deleted Items.
                // What can be recovered, newest first, for the user to pick.
                "recover-list" => {
                    let mut items = with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        let mut out = vec![];
                        g.pages(
                            "/me/mailFolders/recoverableitemsdeletions/messages",
                            &[("$select", "id,subject,from,receivedDateTime"), ("$top", "100")],
                            |m| {
                                out.push(json!({"id":val(&m, "/id"),"subject":val(&m, "/subject"),
                                    "from":val(&m, "/from/emailAddress/name"),"address":val(&m, "/from/emailAddress/address"),
                                    "received":val(&m, "/receivedDateTime")}));
                                Ok(())
                            },
                        )?;
                        Ok(out)
                    })?;
                    items.sort_by(|a, b| val(b, "/received").cmp(&val(a, "/received")));
                    io.emit(&json!({"items":items}))
                }
                "recover-deleted" => {
                    // Only the items picked, and only ones still recoverable.
                    // Record per-item outcomes (including requested IDs absent
                    // from the fresh listing) so missing items are reported as
                    // failed instead of silently dropped.
                    let mut requested = vec![];
                    let mut picked = std::collections::HashSet::new();
                    for id in data["ids"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                    {
                        if !id.is_empty() && picked.insert(id.to_owned()) {
                            requested.push(id.to_owned());
                        }
                    }
                    let mut items = vec![];
                    let mut found_ids = std::collections::HashSet::new();
                    g.pages(
                        "/me/mailFolders/recoverableitemsdeletions/messages",
                        &[
                            ("$select", "id,subject,from,receivedDateTime"),
                            ("$top", "100"),
                        ],
                        |m| {
                            let id = val(&m, "/id");
                            if !id.is_empty()
                                && picked.contains(&id)
                                && found_ids.insert(id.clone())
                            {
                                items.push(json!({
                                    "id": id,
                                    "subject": val(&m, "/subject"),
                                    "from": val(&m, "/from/emailAddress/name"),
                                    "address": val(&m, "/from/emailAddress/address"),
                                    "received": val(&m, "/receivedDateTime"),
                                }));
                            }
                            Ok(())
                        },
                    )?;
                    let mut recovered_ids = vec![];
                    let mut failed = vec![];
                    for mut item in items {
                        let id = val(&item, "/id");
                        match g.req(
                            "POST",
                            &format!("/me/messages/{}/move", graph::quote(&id)),
                            &[],
                            Some(&json!({"destinationId":"deleteditems"})),
                        ) {
                            Ok(_) => recovered_ids.push(id),
                            Err(e) => {
                                item["error"] = json!(e.to_string());
                                failed.push(item);
                            }
                        }
                    }
                    for id in &requested {
                        if !found_ids.contains(id) {
                            failed.push(json!({
                                "id": id,
                                "subject": "",
                                "from": "",
                                "address": "",
                                "received": "",
                                "missing": true,
                                "error": crate::i18n::tr("This item is no longer available to recover."),
                            }));
                        }
                    }
                    let failed_ids: Vec<String> = failed.iter().map(|f| val(f, "/id")).collect();
                    io.emit(&json!({
                        "recovered": recovered_ids.len(),
                        "recoveredIds": recovered_ids,
                        "failed": failed,
                        "failedIds": failed_ids,
                    }))
                }
                "folder" => {
                    let parent = val(&data, "/parent");
                    let path = if parent.is_empty() {
                        "/me/mailFolders".to_owned()
                    } else {
                        format!("/me/mailFolders/{}/childFolders", graph::quote(&parent))
                    };
                    let mut created = false;
                    let mut created_id = String::new();
                    match with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        g.req(
                            "POST",
                            &path,
                            &[],
                            Some(&json!({"displayName":val(&data, "/name")})),
                        )
                    }) {
                        Ok(made) => {
                            created_id = val(&made, "/id");
                            created = !created_id.is_empty();
                        }
                        Err(e)
                            if data["ensure"] == true
                                && graph::status_of(e.as_ref()) == Some(409) => {}
                        Err(e) => return Err(e),
                    }
                    let folders =
                        with_graph_auth(io, &mut config, &mut g, env, None, |g| g.folders())?;
                    let mut out = json!({"folders":folders,"created":created});
                    if created {
                        out["createdId"] = json!(created_id);
                    }
                    io.emit(&out)
                }
                "server-rules" => {
                    let consent = crate::server_rules::CONSENT;
                    let change = &data["change"];
                    let kind = val(change, "/kind");
                    let id = server::identity(&change["before"]).to_owned();
                    let caps = json!({"graph": true, "reorder": true});
                    // A failed refetch may retry GET, never replay a successful mutation.
                    let outcome = match with_settings(io, &mut config, &mut g, env, consent, |g| {
                        server::mutate(&mut server::Microsoft(g), change)
                    }) {
                        Ok(outcome) => outcome,
                        Err(e) if kind != "list" && kind != "check" => {
                            let out = server::classify_mutation_error(
                                caps,
                                &id,
                                kind == "toggle" && change["enabled"] == true,
                                e.as_ref(),
                            );
                            return io.emit(&out);
                        }
                        Err(e) => return Err(e),
                    };
                    let mut result =
                        match with_settings(io, &mut config, &mut g, env, consent, |g| {
                            server::reload(&mut server::Microsoft(g), outcome.conflict())
                        }) {
                            Ok(mut v) => {
                                if outcome.is_created() {
                                    v["created"] = json!(true);
                                    if let Some(cid) = outcome.created_id() {
                                        v["createdId"] = json!(cid);
                                    }
                                }
                                v
                            }
                            Err(reload_err) if kind != "list" && kind != "check" => {
                                let msg = reload_err.to_string();
                                let needs_consent = oauth::is_consent_required(reload_err.as_ref());
                                let out = if outcome.pre_write_conflict() {
                                    server::not_applied_json(caps, &msg, needs_consent)
                                } else if outcome.is_created() {
                                    server::create_confirmed_json(
                                        caps,
                                        outcome.created_id(),
                                        &msg,
                                        needs_consent,
                                    )
                                } else {
                                    server::outcome_unknown_json(
                                        caps,
                                        &id,
                                        kind == "toggle" && change["enabled"] == true,
                                        &msg,
                                        needs_consent,
                                        false,
                                    )
                                };
                                return io.emit(&out);
                            }
                            Err(e) => return Err(e),
                        };
                    // This header isn't normally synced. Fetch it only for
                    // the message explicitly chosen as a template.
                    let remote = val(change, "/sourceMessage");
                    if !remote.is_empty() && change["kind"] == "list" {
                        let path = format!("/me/messages/{}", graph::quote(&remote));
                        if let Ok(message) =
                            g.req("GET", &path, &[("$select", "internetMessageHeaders")], None)
                        {
                            result["listHeader"] =
                                crate::server_rules::prefill(&message)["headerContains"].clone();
                        }
                    }
                    io.emit(&result)
                }
                "categories" => {
                    let list = with_settings(
                        io,
                        &mut config,
                        &mut g,
                        env,
                        crate::categories::NEEDS_CONSENT,
                        |g| Ok(json!(g.master_categories()?)),
                    )?;
                    io.emit(&json!({"categories":list}))
                }
                "category-create" => {
                    let name = val(&data, "/name");
                    let color = val(&data, "/color");
                    let created = with_settings(
                        io,
                        &mut config,
                        &mut g,
                        env,
                        crate::categories::NEEDS_CONSENT,
                        |g| g.create_category(&name, &color),
                    )?;
                    io.emit(&json!({"category":created}))
                }
                "category-recolor" => {
                    let id = val(&data, "/id");
                    let color = val(&data, "/color");
                    let updated = with_settings(
                        io,
                        &mut config,
                        &mut g,
                        env,
                        crate::categories::NEEDS_CONSENT,
                        |g| g.recolor_category(&id, &color),
                    )?;
                    io.emit(&json!({"category":updated}))
                }
                "category-delete" => {
                    let id = val(&data, "/id");
                    with_settings(
                        io,
                        &mut config,
                        &mut g,
                        env,
                        crate::categories::NEEDS_CONSENT,
                        |g| g.delete_category(&id),
                    )?;
                    io.emit(&json!({"ok":true}))
                }
                "search-directory" => {
                    if !oauth::has_directory_scope(&config) {
                        io.refresh(&mut config, true, |c| oauth::directory_access(c, env))?;
                    }
                    let directory =
                        graph::Graph::with_timeout(&val(&config, "/oauth/accessToken"), env, 5);
                    let groups = oauth::has_exchange_scope(&config, "GroupMember.Read.All");
                    let q = val(&data, "/query");
                    io.emit(&directory.search_directory(&q, data["all"] == true, groups)?)
                }
                "directory-members" => {
                    let out = with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        g.group_members(&val(&data, "/group"))
                    })?;
                    io.emit(&out)
                }
                "shared-folders" => {
                    let mount = val(&data, "/mailbox");
                    let folders = with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        g.scoped(&mount)?.folders()
                    })?;
                    io.emit(&json!({"sharedFolders":folders}))
                }
                "list-organizer" => {
                    let before = io.emitted();
                    match g.list_organizer(io, &data) {
                        Err(e)
                            if io.emitted() == before
                                && graph::status_of(e.as_ref()) == Some(401) =>
                        {
                            io.refresh(&mut config, false, |c| oauth::access(c, env))?;
                            g = graph::Graph::new(&val(&config, "/oauth/accessToken"), env);
                            g.list_organizer(io, &data)
                        }
                        other => other,
                    }
                }
                "calendar-source" => {
                    let out = with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        g.calendar_source(&data)
                    })?;
                    io.emit(&out)
                }
                "organizer" => {
                    let out = with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        g.organizer(&data)
                    })?;
                    io.emit(&out)
                }
                "copy-message" => {
                    let to = val(&data, "/destination");
                    io.emit(&copy_each(&data, COPY_TURN, |remote| {
                        Ok(json!({"remote":g.copy_message(remote, &to)?}))
                    })?)
                }
                "report-phishing" => {
                    with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        g.report_phishing(&val(&data, "/message"))
                    })?;
                    io.emit(&json!({"reported":true}))
                }
                "search-online" => {
                    let only = match online::scope(&config["folders"], &data["folders"]) {
                        Ok(only) => only,
                        Err(why) => return io.emit(&why.answer()),
                    };
                    let folders = config["folders"].clone();
                    let (hits, more) = with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        graph::online::find(g, &data["ask"], &folders, only.as_deref())
                    })?;
                    let ids: Vec<String> = hits.iter().map(|h| h.0.clone()).collect();
                    let wanted = online::missing(io, &ids)?;
                    graph::online::read(io, &g, &hits, &wanted)?;
                    io.emit(&json!({"ok":true,"more":more}))
                }
                "rsvp" => {
                    let out =
                        with_graph_auth(io, &mut config, &mut g, env, None, |g| g.respond(&data))?;
                    io.emit(&out)
                }
                "meeting" => {
                    let out = with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        g.meeting(&val(&data, "/message"))
                    })?;
                    io.emit(&out)
                }
                "classification-override" => {
                    let item = with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                        g.set_classification_override(
                            &val(&data, "/address"),
                            &val(&data, "/name"),
                            &val(&data, "/classifyAs"),
                        )
                    })?;
                    io.emit(&json!({"override":item}))
                }
                "connect" => {
                    config["folders"] = json!(g.folders()?);
                    io.emit(&json!({"account":config}))
                }
                "sync" => {
                    let folders =
                        with_graph_auth(io, &mut config, &mut g, env, None, |g| g.folders())?;
                    io.emit(&json!({"folders":folders}))?;
                    learn_tenant(io, &mut config, &g)?;
                    refresh_outlook_aliases(io, &mut config, &g)?;
                    if config["categoryConsentMissing"] != true {
                        match with_settings(
                            io,
                            &mut config,
                            &mut g,
                            env,
                            crate::categories::NEEDS_CONSENT,
                            |g| Ok(json!(g.master_categories()?)),
                        ) {
                            Ok(list) => io.emit(&json!({"masterCategories":list}))?,
                            Err(_) => {}
                        }
                    }
                    graph::sync_pages(
                        io,
                        &mut g,
                        &folders,
                        &data["cursors"],
                        &data["skip"],
                        |io| {
                            io.refresh(&mut config, false, |c| oauth::access(c, env))?;
                            Ok(graph::Graph::new(&val(&config, "/oauth/accessToken"), env))
                        },
                    )?;
                    if let Ok(overrides) =
                        with_graph_auth(io, &mut config, &mut g, env, None, |g| {
                            g.classification_overrides()
                        })
                    {
                        io.emit(&json!({"classificationOverrides":overrides}))?;
                    }
                    if let Some(done) = data["backfill"].as_array() {
                        graph::backfill_conversations(io, &g, &folders, done)?;
                    }
                    let consented = oauth::has_exchange_scope(&config, "Mail.ReadWrite.Shared");
                    g.sync_mailboxes(io, consented, &data["cursors"], &data["skip"], &mut |io| {
                        io.refresh(&mut config, false, |c| oauth::access(c, env))?;
                        Ok(graph::Graph::new(&val(&config, "/oauth/accessToken"), env))
                    })?;
                    io.emit(&json!({"ok":true}))
                }
                _ => Err("Unknown provider operation.".into()),
            }
        }
        "imap" | "proton" => {
            if op == "contact-photo" {
                return fetch_imap_contact_photo(io, &mut config, env, &data);
            }
            if data["kind"] == "people"
                && matches!(op.as_str(), "list-organizer" | "organizer")
                && crate::contacts::dav(&config)
            {
                return address_book::run(io, &config, env, &data).map_err(address_book::explained);
            }
            if data["kind"] == "tasks"
                && matches!(op.as_str(), "list-organizer" | "organizer")
                && config["google"] == true
            {
                return google_tasks::run(io, &mut config, env, &op, &data);
            }
            if op == "connect" && config["google"] == true {
                config = google::sign_in_with(env, grant(&config)?, &config)?;
            }
            if op == "server-rules" {
                // Gmail filters live behind the Gmail API, not ManageSieve.
                if config["google"] == true {
                    let rules = server::gmail::run(&mut config, &data["change"], io, env)?;
                    return io.emit(&rules);
                }
                if server::gmail::app_password_host(&config) {
                    return io.emit(&json!({"unsupported":true,"reason":"gmail-app-password"}));
                }
                let rules = server::manage::run(&mut config, &data["change"], io, env)?;
                return io.emit(&rules);
            }
            // So does Gmail's vacation responder.
            if config["google"] == true
                && matches!(op.as_str(), "auto-replies" | "set-auto-replies")
            {
                if data["setting"]["calendar"].is_object() {
                    return Err(crate::i18n::tr(crate::autoreply::NOT_AVAILABLE).into());
                }
                let change = (op == "set-auto-replies").then_some(&data["setting"]);
                let setting = server::gmail::vacation(&mut config, change, io, env)?;
                return io.emit(&json!({"autoReplies":setting}));
            }
            imap::check(&mut config)?;
            if op == "send" {
                let steps = data["steps"] == true;
                let gate = std::cell::RefCell::new(io.clone());
                let bytes = google::with_auth(io, &mut config, env, |c| {
                    smtp::send(c, &data["body"], &|| {
                        if steps {
                            gate.borrow_mut().step(&json!({"handover":true}))
                        } else {
                            Ok(())
                        }
                    })
                })?;
                // The server has it. That is settled first, so nothing that
                // happens while the Sent copy is saved can send it again.
                if steps {
                    io.emit(&json!({"accepted":true}))?;
                }
                let redirected = !val(&data["body"], "/rawMime").is_empty();
                return match imap::append_sent(&config, &bytes, redirected) {
                    Err(e) => {
                        io.emit(&json!({"ok":true,"notice":crate::i18n::tr1(NO_SENT_COPY, &e)}))
                    }
                    Ok(None) => io.emit(&json!({"ok":true})),
                    Ok(Some(own)) => io.emit(&json!({"ok":true,"ownSentCopy":own})),
                };
            }
            if op == "sent-duplicates" {
                let copies = data["copies"].as_array().cloned().unwrap_or_default();
                return io
                    .emit(&json!({"ok":true,"done":imap::sent_duplicates(&config, &copies)?}));
            }
            if op == "attachments" {
                return Err("IMAP messages arrive with their attachments.".into());
            }
            if op == "rsvp" || op == "meeting" {
                return Err("Answering meeting invitations needs a Microsoft account.".into());
            }
            if matches!(op.as_str(), "auto-replies" | "set-auto-replies") {
                if config["provider"] != "imap" || data["setting"]["calendar"].is_object() {
                    return Err(crate::i18n::tr(crate::autoreply::NOT_AVAILABLE).into());
                }
                let change = (op == "set-auto-replies").then_some(&data["setting"]);
                let setting = server::manage::vacation(&mut config, change, io, env)?;
                return io.emit(&json!({"autoReplies":setting}));
            }
            if matches!(op.as_str(), "list-organizer" | "organizer") {
                return Err(
                    "Calendar, contacts and tasks sync with Microsoft accounts only.".into(),
                );
            }
            let mut c = if op == "connect" {
                // The authorization code just minted this token.
                imap::open(&config)?
            } else {
                google::with_auth(io, &mut config, env, imap::open)?
            };
            if op == "idle" {
                // Dedicated connection. Never send LOGOUT inside IDLE.
                return c.watch_inbox(|supported| io.emit(&json!({"idle": supported})));
            }
            let result = match op.as_str() {
                "message-headers" => {
                    let uid = imap::select_source(&mut c, &val(&data, "/remote"))?;
                    let headers = c
                        .fetch(&[uid], "(UID BODY.PEEK[HEADER])")?
                        .remove(&uid)
                        .and_then(|f| f.body)
                        .ok_or(crate::i18n::tr("Missing IMAP message headers."))?;
                    io.emit(&json!({"headers":String::from_utf8_lossy(&headers)}))
                }
                "message-source" => {
                    imap::source(&mut c, io, &val(&data, "/remote"), data["export"] == true)
                }
                "search-online" => {
                    let ran = match online::scope(&config["folders"], &data["folders"]) {
                        Ok(only) => {
                            imap::online::run(io, &config, &mut c, &data["ask"], only.as_deref())?
                        }
                        Err(why) => Err(why),
                    };
                    io.emit(&match ran {
                        Ok(ran) => json!({"ok":true,"more":ran.more,"partial":ran.partial,"unread":ran.unread}),
                        Err(why) => why.answer(),
                    })
                }
                "copy-message" => {
                    let copy = json!({"type":"copy","value":data["destination"]});
                    io.emit(&copy_each(&data, COPY_TURN, |remote| {
                        imap::apply(&config, &mut c, remote, &copy, |_| Ok(()))
                    })?)
                }
                "queue" => queue(io, &config, &mut c),
                "folder-rename" | "folder-delete" | "folder-move" | "folder-copy" => {
                    let outcome = imap::folder_command(&config, &mut c, &op, &data)?;
                    let mut out = json!({"folders":imap::folders_checked(&config, &mut c)?});
                    if let Some((from, to, delim)) = outcome.renamed {
                        out["renamedFrom"] = json!(from);
                        out["renamedTo"] = json!(to);
                        out["delimiter"] = json!(delim);
                    }
                    io.emit(&out)
                }
                "recover-deleted" | "recover-list" => {
                    Err("Recovering deleted items needs a Microsoft account.".into())
                }
                "folder" if !val(&data, "/parent").is_empty() => {
                    let outcome = imap::folder_command(&config, &mut c, &op, &data)?;
                    let mut out = json!({"folders":imap::folders_checked(&config, &mut c)?,"created":outcome.created});
                    if let Some(created_id) = outcome.created_id {
                        out["createdId"] = json!(created_id);
                    }
                    io.emit(&out)
                }
                "folder" => {
                    let name = val(&data, "/name");
                    let created = imap::create_folder_checked(&config, &mut c, &name);
                    let (folders, was_created, created_id) = match created {
                        Ok((target, true)) => {
                            (imap::folders_checked(&config, &mut c)?, true, Some(target))
                        }
                        Ok((_, false)) => (imap::folders_checked(&config, &mut c)?, false, None),
                        Err(e) if data["ensure"] == true => {
                            let folders = imap::folders_checked(&config, &mut c)?;
                            config["folders"] = json!(folders);
                            if crate::timed::folder(&config, "name", &name).is_none() {
                                return Err(e);
                            }
                            (folders, false, None)
                        }
                        Err(e) => return Err(e),
                    };
                    let mut out = json!({"folders":folders,"created":was_created});
                    if let Some(cid) = created_id {
                        out["createdId"] = json!(cid);
                    }
                    io.emit(&out)
                }
                "connect" => {
                    config["folders"] = json!(imap::folders(&config, &mut c)?);
                    io.emit(&json!({"account":config}))
                }
                "sync" => {
                    let folders = imap::folders(&config, &mut c)?;
                    io.emit(&json!({"folders":folders}))?;
                    refresh_gmail_aliases(io, &mut config, env)?;
                    imap::sync_with_options(
                        io,
                        &config,
                        &mut c,
                        &folders,
                        &data["cursors"],
                        data["policyBackfill"] == true,
                        &data["skip"],
                    )?;
                    io.emit(&json!({"ok":true}))
                }
                _ => Err("Unknown provider operation.".into()),
            };
            if !c.is_poisoned() {
                c.logout();
            }
            result
        }
        _ => Err("Unknown mail provider.".into()),
    }
}

fn fetch_graph_contact_photo(
    io: &mut Io,
    g: &mut graph::Graph,
    config: &mut Value,
    env: &Env,
    data: &Value,
) -> Result<()> {
    use base64::Engine;
    let max_bytes = crate::avatar::MAX_PHOTO_BYTES;
    let mut photo_g = graph::Graph::with_timeout(&val(config, "/oauth/accessToken"), env, 10);
    let mut refreshed = false;

    let mut get_contact_photo = |path: &str| -> Result<graph::PhotoResponse> {
        match photo_g.photo_bytes(path, max_bytes) {
            Ok(resp) => Ok(resp),
            Err(e) if !refreshed && graph::status_of(e.as_ref()) == Some(401) => {
                refreshed = true;
                io.refresh(config, false, |c| oauth::access(c, env))?;
                let tok = val(config, "/oauth/accessToken");
                *g = graph::Graph::new(&tok, env);
                photo_g = graph::Graph::with_timeout(&tok, env, 10);
                photo_g.photo_bytes(path, max_bytes)
            }
            Err(e) => Err(e),
        }
    };

    let contact_id = val(data, "/contactId");
    if !contact_id.is_empty() {
        let path = format!("/me/contacts/{}/photo/$value", graph::quote(&contact_id));
        match get_contact_photo(&path) {
            Ok(graph::PhotoResponse::Bytes(bytes)) => {
                let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                return io.emit(&json!({"source":"contact","bytes":encoded}));
            }
            Ok(graph::PhotoResponse::Oversized) => {
                return io.emit(&json!({"noPhoto":true,"rejected":true}));
            }
            Ok(graph::PhotoResponse::NotFound) => {}
            Err(e) if graph::status_of(e.as_ref()) == Some(403) => {}
            Err(e) => return Err(e),
        }
    }

    let upn = val(data, "/directoryUpn");
    if !upn.is_empty() {
        if config["directoryConsentMissing"] == true {
            return io.emit(&json!({"needsConsent":true}));
        }
        let lookup_user_and_photo =
            |client: &graph::Graph| -> Result<(bool, graph::PhotoResponse)> {
                // Stage A: resolve user ID by mail / proxyAddresses.
                match client.resolve_directory_user_id(&upn) {
                    Ok(Some(user_id)) => {
                        // Stage B: fetch 96x96 photo for that specific user.
                        let path = format!("/users/{}/photos/96x96/$value", graph::quote(&user_id));
                        client.photo_bytes(&path, max_bytes).map(|r| (true, r))
                    }
                    Ok(None) => Ok((true, graph::PhotoResponse::NotFound)),
                    Err(e) if graph::status_of(e.as_ref()) == Some(404) => {
                        let path = format!("/users/{}/photos/96x96/$value", graph::quote(&upn));
                        client.photo_bytes(&path, max_bytes).map(|r| (true, r))
                    }
                    Err(e) => Err(e),
                }
            };

        let mut token_has_dir_scope = oauth::has_directory_scope(config);
        let result = match lookup_user_and_photo(&photo_g) {
            Ok((resolved, resp)) => Ok((resolved, resp)),
            Err(e) if graph::status_of(e.as_ref()) == Some(403) && token_has_dir_scope => {
                // Token already grants User.ReadBasic.All: a per-user 403 means that
                // individual user's photo is restricted, NOT account-wide missing consent.
                Ok((true, graph::PhotoResponse::NotFound))
            }
            Err(e) if matches!(graph::status_of(e.as_ref()), Some(401 | 403)) => {
                // Token lacked User.ReadBasic.All (or expired): attempt directory token refresh once.
                match io.refresh(config, true, |c| oauth::directory_access(c, env)) {
                    Ok(()) => {
                        token_has_dir_scope = oauth::has_directory_scope(config);
                        let tok = val(config, "/oauth/accessToken");
                        *g = graph::Graph::new(&tok, env);
                        photo_g = graph::Graph::with_timeout(&tok, env, 10);
                        match lookup_user_and_photo(&photo_g) {
                            Ok(pair) => Ok(pair),
                            Err(e2)
                                if graph::status_of(e2.as_ref()) == Some(403)
                                    && token_has_dir_scope =>
                            {
                                Ok((true, graph::PhotoResponse::NotFound))
                            }
                            Err(e2) => Err(e2),
                        }
                    }
                    Err(refresh_err)
                        if refresh_err.to_string() == oauth::DIRECTORY_NEEDS_CONSENT
                            || refresh_err.to_string() == oauth::EXPIRED =>
                    {
                        config["directoryConsentMissing"] = json!(true);
                        let _ = io.emit(&json!({"credentials":{"directoryConsentMissing":true}}));
                        return io.emit(&json!({"needsConsent":true}));
                    }
                    Err(refresh_err) => Err(refresh_err),
                }
            }
            Err(e) => Err(e),
        };

        match result {
            Ok((_, graph::PhotoResponse::Bytes(bytes))) => {
                if config["directoryConsentMissing"] == true {
                    config["directoryConsentMissing"] = json!(false);
                    let _ = io.emit(&json!({"credentials":{"directoryConsentMissing":false}}));
                }
                let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                return io.emit(&json!({"source":"directory","bytes":encoded}));
            }
            Ok((_, graph::PhotoResponse::Oversized)) => {
                return io.emit(&json!({"malformed":true,"rejected":true}));
            }
            Ok((_, graph::PhotoResponse::NotFound)) => {
                return io.emit(&json!({"noPhoto":true}));
            }
            Err(e) if graph::status_of(e.as_ref()) == Some(403) => {
                if !token_has_dir_scope {
                    config["directoryConsentMissing"] = json!(true);
                    let _ = io.emit(&json!({"credentials":{"directoryConsentMissing":true}}));
                    return io.emit(&json!({"needsConsent":true}));
                }
                return io.emit(&json!({"noPhoto":true}));
            }
            Err(e) => return Err(e),
        }
    }

    io.emit(&json!({"noPhoto":true}))
}

/// Exact origin equality check (scheme, host, and effective port).
/// Basic credentials are NEVER sent across origins, subdomains, or port changes.
pub fn same_origin(a: &url::Url, b: &url::Url) -> bool {
    a.scheme().eq_ignore_ascii_case(b.scheme())
        && a.host_str().map(str::to_ascii_lowercase) == b.host_str().map(str::to_ascii_lowercase)
        && a.port_or_known_default() == b.port_or_known_default()
}

/// Outcome of RFC 6764 / RFC 6352 CardDAV address-book discovery.
enum CardDavDiscovery {
    AddressBook(String),
    Absent,
    AuthError,
    OriginMismatch,
    Malformed,
}

/// Outcome of a CardDAV contact-photo query.
/// Only an authoritative 2xx/207 DAV response with no matching photo produces `Absent`
/// (cacheable for 7 days); 404/410 collection-level misses produce `CollectionMissing`.
enum CardDavOutcome {
    Found(Vec<u8>),
    Absent,
    AuthError,
    Malformed,
    CollectionMissing,
}

const DAV_NS: &str = "DAV:";
const CARDDAV_NS: &str = "urn:ietf:params:xml:ns:carddav";
const MAX_DAV_NODES: usize = 4096;
const MAX_DAV_DEPTH: usize = 16;
const CARDDAV_REDISCOVER_COOLDOWN_SECS: i64 = 3600;

static CARDDAV_BOOK_CACHE: std::sync::OnceLock<
    std::sync::Mutex<std::collections::HashMap<(String, String), String>>,
> = std::sync::OnceLock::new();

fn carddav_book_cache(
) -> &'static std::sync::Mutex<std::collections::HashMap<(String, String), String>> {
    CARDDAV_BOOK_CACHE.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

#[cfg(test)]
pub fn clear_carddav_cache_for_test() {
    carddav_book_cache()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clear();
}

fn carddav_agent(env: &Env) -> ureq::Agent {
    net::agent(
        ureq::Agent::config_builder()
            .https_only(env.https_only)
            .http_status_as_error(false)
            .max_redirects(0)
            .allow_non_standard_methods(true)
            .timeout_connect(Some(std::time::Duration::from_secs(10)))
            .timeout_global(Some(std::time::Duration::from_secs(10)))
            .user_agent(concat!("Bareed/", env!("CARGO_PKG_VERSION")))
            .build(),
    )
}

fn dav_propfind(
    agent: &ureq::Agent,
    allowed_origin: &url::Url,
    target_url: &url::Url,
    basic: &str,
    depth: &str,
    body_xml: &str,
) -> Result<std::result::Result<String, u16>> {
    if !same_origin(allowed_origin, target_url) {
        return Err("Refused cross-origin CardDAV PROPFIND.".into());
    }
    let req = ureq::http::Request::builder()
        .method("PROPFIND")
        .uri(target_url.as_str())
        .header("Authorization", format!("Basic {basic}"))
        .header("Depth", depth)
        .header("Content-Type", "application/xml; charset=utf-8")
        .body(body_xml.as_bytes().to_vec())?;
    let mut resp = agent.run(req)?;
    let status = resp.status().as_u16();
    if !(200..300).contains(&status) {
        return Ok(Err(status));
    }
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(512 * 1024)
        .read_to_vec()?;
    Ok(Ok(String::from_utf8_lossy(&bytes).into_owned()))
}

fn is_xml_tag(node: roxmltree::Node<'_, '_>, ns: &str, local: &str) -> bool {
    node.is_element()
        && node.tag_name().namespace() == Some(ns)
        && node.tag_name().name().eq_ignore_ascii_case(local)
}

fn dav_status_is_200(text: &str) -> bool {
    let mut parts = text.split_ascii_whitespace();
    let proto = parts.next().unwrap_or("");
    let code = parts.next().unwrap_or("");
    proto.starts_with("HTTP/") && code == "200"
}

fn check_xml_bounds(doc: &roxmltree::Document<'_>) -> bool {
    let mut visited = 0usize;
    let mut stack = vec![(doc.root(), 0usize)];
    while let Some((node, depth)) = stack.pop() {
        visited += 1;
        if visited > MAX_DAV_NODES || depth > MAX_DAV_DEPTH {
            return false;
        }
        for child in node.children() {
            if child.is_element() {
                stack.push((child, depth + 1));
            }
        }
    }
    true
}

/// Visits every `<D:response>` -> `<D:propstat>` whose `<D:status>` is HTTP 200
/// inside a `<D:multistatus>` document, passing `(response_href, prop_node)` once
/// per valid 200 propstat under strict DAV namespace and node/depth bounds.
fn visit_dav_200_props<'a>(
    doc: &'a roxmltree::Document<'a>,
    mut f: impl FnMut(Option<&'a str>, roxmltree::Node<'a, 'a>) -> bool,
) -> bool {
    if !check_xml_bounds(doc) {
        return false;
    }
    let root = doc.root_element();
    if !is_xml_tag(root, DAV_NS, "multistatus") {
        return false;
    }
    for resp in root
        .children()
        .filter(|n| is_xml_tag(*n, DAV_NS, "response"))
    {
        let resp_href = resp
            .children()
            .find(|c| is_xml_tag(*c, DAV_NS, "href"))
            .and_then(|c| c.text())
            .map(str::trim)
            .filter(|s| !s.is_empty());
        for ps in resp
            .children()
            .filter(|n| is_xml_tag(*n, DAV_NS, "propstat"))
        {
            let ok_200 = ps
                .children()
                .find(|c| is_xml_tag(*c, DAV_NS, "status"))
                .and_then(|c| c.text())
                .is_some_and(dav_status_is_200);
            if !ok_200 {
                continue;
            }
            for prop in ps.children().filter(|n| is_xml_tag(*n, DAV_NS, "prop")) {
                if f(resp_href, prop) {
                    return true;
                }
            }
        }
    }
    true
}

fn dav_prop_href(
    doc: &roxmltree::Document<'_>,
    parent_ns: &str,
    parent_local: &str,
) -> std::result::Result<Option<String>, ()> {
    let mut found = None;
    let valid = visit_dav_200_props(doc, |_, prop| {
        for item in prop
            .children()
            .filter(|c| is_xml_tag(*c, parent_ns, parent_local))
        {
            if let Some(href) = item
                .children()
                .find(|c| is_xml_tag(*c, DAV_NS, "href"))
                .and_then(|c| c.text())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                found = Some(href.to_owned());
                return true;
            }
        }
        false
    });
    if !valid {
        return Err(());
    }
    Ok(found)
}

fn dav_has_addressbook_resourcetype(
    doc: &roxmltree::Document<'_>,
) -> std::result::Result<bool, ()> {
    let mut found = false;
    let valid = visit_dav_200_props(doc, |_, prop| {
        for rt in prop
            .children()
            .filter(|c| is_xml_tag(*c, DAV_NS, "resourcetype"))
        {
            if rt
                .children()
                .any(|c| is_xml_tag(c, CARDDAV_NS, "addressbook"))
            {
                found = true;
                return true;
            }
        }
        false
    });
    if !valid {
        return Err(());
    }
    Ok(found)
}

fn dav_find_addressbook_href(
    doc: &roxmltree::Document<'_>,
) -> std::result::Result<Option<String>, ()> {
    let mut found = None;
    let valid = visit_dav_200_props(doc, |resp_href, prop| {
        let Some(href) = resp_href else {
            return false;
        };
        for rt in prop
            .children()
            .filter(|c| is_xml_tag(*c, DAV_NS, "resourcetype"))
        {
            if rt
                .children()
                .any(|c| is_xml_tag(c, CARDDAV_NS, "addressbook"))
            {
                found = Some(href.to_owned());
                return true;
            }
        }
        false
    });
    if !valid {
        return Err(());
    }
    Ok(found)
}

/// Full RFC 6764 / RFC 6352 CardDAV discovery:
/// `/.well-known/carddav` -> same-origin context path -> PROPFIND `current-user-principal`
/// -> PROPFIND `addressbook-home-set` -> PROPFIND Depth:1 `<addressbook/>`.
/// Strictly enforces exact same origin (scheme, host, port) and DAV XML namespaces + 200 propstat.
fn discover_carddav_addressbook(
    host_or_url: &str,
    username: &str,
    password: &str,
    env: &Env,
) -> Result<CardDavDiscovery> {
    use base64::Engine;
    let raw = host_or_url.trim().trim_end_matches('/');
    if raw.is_empty() {
        return Ok(CardDavDiscovery::Absent);
    }
    let start_str = if raw.starts_with("http://") || raw.starts_with("https://") {
        if raw.ends_with("/.well-known/carddav") {
            raw.to_owned()
        } else {
            format!("{raw}/.well-known/carddav")
        }
    } else if env.https_only {
        format!("https://{raw}/.well-known/carddav")
    } else {
        format!("http://{raw}/.well-known/carddav")
    };
    let start_url = match url::Url::parse(&start_str) {
        Ok(u) => u,
        Err(_) => return Ok(CardDavDiscovery::Malformed),
    };
    if env.https_only && start_url.scheme() != "https" {
        return Ok(CardDavDiscovery::OriginMismatch);
    }
    let allowed_origin = start_url.clone();
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("{username}:{password}"));
    let agent = carddav_agent(env);

    // Step 1: Resolve /.well-known/carddav (max_redirects=0; enforce exact same origin).
    let resp = agent
        .get(start_url.as_str())
        .header("Authorization", &format!("Basic {basic}"))
        .call()?;
    let status = resp.status().as_u16();
    let context_url = if matches!(status, 301 | 302 | 303 | 307 | 308) {
        let Some(loc) = resp
            .headers()
            .get("location")
            .and_then(|v| v.to_str().ok())
            .map(str::trim)
            .filter(|s| !s.is_empty())
        else {
            return Ok(CardDavDiscovery::Absent);
        };
        let Ok(resolved) = start_url.join(loc) else {
            return Ok(CardDavDiscovery::OriginMismatch);
        };
        if (env.https_only && resolved.scheme() != "https")
            || !same_origin(&allowed_origin, &resolved)
        {
            return Ok(CardDavDiscovery::OriginMismatch);
        }
        resolved
    } else if matches!(status, 401 | 403) {
        return Ok(CardDavDiscovery::AuthError);
    } else if matches!(status, 404 | 410) {
        return Ok(CardDavDiscovery::Absent);
    } else if (200..300).contains(&status) {
        start_url.clone()
    } else {
        return Err(format!("CardDAV well-known discovery returned HTTP {status}.").into());
    };

    // Step 2: PROPFIND Depth:0 at context path for current-user-principal (or direct addressbook).
    let step2_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:">
  <D:prop>
    <D:current-user-principal/>
    <D:resourcetype/>
  </D:prop>
</D:propfind>"#;
    let principal_body = match dav_propfind(
        &agent,
        &allowed_origin,
        &context_url,
        &basic,
        "0",
        step2_xml,
    )? {
        Ok(b) => b,
        Err(401 | 403) => return Ok(CardDavDiscovery::AuthError),
        Err(404 | 410) => return Ok(CardDavDiscovery::Absent),
        Err(st) => return Err(format!("CardDAV principal PROPFIND returned HTTP {st}.").into()),
    };
    let Ok(doc2) = roxmltree::Document::parse(&principal_body) else {
        return Ok(CardDavDiscovery::Malformed);
    };
    match dav_has_addressbook_resourcetype(&doc2) {
        Ok(true) => return Ok(CardDavDiscovery::AddressBook(context_url.to_string())),
        Ok(false) => {}
        Err(()) => return Ok(CardDavDiscovery::Malformed),
    }
    let principal_href = match dav_prop_href(&doc2, DAV_NS, "current-user-principal") {
        Ok(Some(h)) => h,
        Ok(None) => return Ok(CardDavDiscovery::Absent),
        Err(()) => return Ok(CardDavDiscovery::Malformed),
    };
    let Ok(principal_url) = context_url.join(&principal_href) else {
        return Ok(CardDavDiscovery::OriginMismatch);
    };
    if !same_origin(&allowed_origin, &principal_url) {
        return Ok(CardDavDiscovery::OriginMismatch);
    }

    // Step 3: PROPFIND Depth:0 at principal URL for addressbook-home-set.
    let step3_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav">
  <D:prop>
    <C:addressbook-home-set/>
  </D:prop>
</D:propfind>"#;
    let home_body = match dav_propfind(
        &agent,
        &allowed_origin,
        &principal_url,
        &basic,
        "0",
        step3_xml,
    )? {
        Ok(b) => b,
        Err(401 | 403) => return Ok(CardDavDiscovery::AuthError),
        Err(404 | 410) => return Ok(CardDavDiscovery::Absent),
        Err(st) => return Err(format!("CardDAV home-set PROPFIND returned HTTP {st}.").into()),
    };
    let Ok(doc3) = roxmltree::Document::parse(&home_body) else {
        return Ok(CardDavDiscovery::Malformed);
    };
    let home_href = match dav_prop_href(&doc3, CARDDAV_NS, "addressbook-home-set") {
        Ok(Some(h)) => h,
        Ok(None) => return Ok(CardDavDiscovery::Absent),
        Err(()) => return Ok(CardDavDiscovery::Malformed),
    };
    let Ok(home_url) = principal_url.join(&home_href) else {
        return Ok(CardDavDiscovery::OriginMismatch);
    };
    if !same_origin(&allowed_origin, &home_url) {
        return Ok(CardDavDiscovery::OriginMismatch);
    }

    // Step 4: PROPFIND Depth:1 at home-set URL to locate an <addressbook/> collection.
    let step4_xml = r#"<?xml version="1.0" encoding="utf-8"?>
<D:propfind xmlns:D="DAV:">
  <D:prop>
    <D:resourcetype/>
  </D:prop>
</D:propfind>"#;
    let books_body = match dav_propfind(&agent, &allowed_origin, &home_url, &basic, "1", step4_xml)?
    {
        Ok(b) => b,
        Err(401 | 403) => return Ok(CardDavDiscovery::AuthError),
        Err(404 | 410) => return Ok(CardDavDiscovery::Absent),
        Err(st) => {
            return Err(format!("CardDAV addressbook list PROPFIND returned HTTP {st}.").into())
        }
    };
    let Ok(doc4) = roxmltree::Document::parse(&books_body) else {
        return Ok(CardDavDiscovery::Malformed);
    };
    let book_href = match dav_find_addressbook_href(&doc4) {
        Ok(Some(h)) => h,
        Ok(None) => return Ok(CardDavDiscovery::Absent),
        Err(()) => return Ok(CardDavDiscovery::Malformed),
    };
    let Ok(book_url) = home_url.join(&book_href) else {
        return Ok(CardDavDiscovery::OriginMismatch);
    };
    if !same_origin(&allowed_origin, &book_url) {
        return Ok(CardDavDiscovery::OriginMismatch);
    }
    Ok(CardDavDiscovery::AddressBook(book_url.to_string()))
}

/// Discovers a CardDAV address book URL via RFC 6764/6352 on `host`.
#[cfg(test)]
pub fn discover_carddav(host: &str, username: &str, password: &str, env: &Env) -> Option<String> {
    match discover_carddav_addressbook(host, username, password, env) {
        Ok(CardDavDiscovery::AddressBook(url)) => Some(url),
        _ => None,
    }
}

fn fetch_imap_contact_photo(
    io: &mut Io,
    config: &mut Value,
    env: &Env,
    data: &Value,
) -> Result<()> {
    use base64::Engine;
    if val(config, "/provider") == "proton" {
        return io.emit(&json!({"noPhoto":true}));
    }
    let email = val(data, "/email");
    if email.trim().is_empty() {
        return io.emit(&json!({"noPhoto":true}));
    }
    if config["google"] == true {
        return match google::contact_photo(io, config, env, &email, crate::avatar::MAX_PHOTO_BYTES)?
        {
            google::PhotoLookup::Found(bytes) => {
                let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                io.emit(&json!({"source":"contact","bytes":encoded}))
            }
            google::PhotoLookup::Absent => io.emit(&json!({"noPhoto":true})),
            google::PhotoLookup::AuthError => io.emit(&json!({"authError":true})),
            google::PhotoLookup::Malformed => io.emit(&json!({"malformed":true})),
        };
    }
    if !val(config, "/carddavUrl").trim().is_empty() {
        return match carddav_contact_photo(io, config, env, &email, crate::avatar::MAX_PHOTO_BYTES)?
        {
            CardDavOutcome::Found(bytes) => {
                let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
                io.emit(&json!({"source":"contact","bytes":encoded}))
            }
            CardDavOutcome::Absent => io.emit(&json!({"noPhoto":true})),
            CardDavOutcome::AuthError => io.emit(&json!({"authError":true})),
            CardDavOutcome::Malformed => io.emit(&json!({"malformed":true})),
            CardDavOutcome::CollectionMissing => io.emit(&json!({"collectionMissing":true})),
        };
    }
    io.emit(&json!({"noPhoto":true}))
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

fn carddav_contact_photo(
    io: &mut Io,
    config: &mut Value,
    env: &Env,
    email: &str,
    max_bytes: usize,
) -> Result<CardDavOutcome> {
    use base64::Engine;
    let url_str = val(config, "/carddavUrl");
    let url_str = url_str.trim();
    if url_str.is_empty() {
        return Ok(CardDavOutcome::CollectionMissing);
    }
    let target = crate::avatar::normalize_email(email);
    if target.is_empty() {
        return Ok(CardDavOutcome::Absent);
    }
    let user = val(config, "/username");
    let pass = val(config, "/password");
    let needs_discovery = !url_str.contains("://") || url_str.ends_with("/.well-known/carddav");
    let configured_origin_str = if url_str.contains("://") {
        url_str.to_owned()
    } else if env.https_only {
        format!("https://{url_str}")
    } else {
        format!("http://{url_str}")
    };
    let Ok(allowed_origin) = url::Url::parse(&configured_origin_str) else {
        return Ok(CardDavOutcome::Malformed);
    };
    if env.https_only && allowed_origin.scheme() != "https" {
        return Ok(CardDavOutcome::AuthError);
    }
    let cache_key = (url_str.to_owned(), user.clone());
    let cache_for = format!("{url_str}|{user}");
    let now = chrono::Utc::now().timestamp();
    let mut freshly_discovered = false;
    let mut target_url = if needs_discovery {
        // Only reuse `carddavDiscoveredUrl` if it was discovered for THIS exact
        // `(carddavUrl, username)`. Changing `carddavUrl` (even only its path)
        // invalidates any stale discovered URL.
        let stored_for = val(config, "/carddavDiscoveredFor");
        let cached = if !stored_for.is_empty() && stored_for == cache_for {
            let c = val(config, "/carddavDiscoveredUrl");
            if !c.is_empty() {
                Some(c)
            } else {
                carddav_book_cache()
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get(&cache_key)
                    .cloned()
            }
        } else {
            // `carddavUrl` or `username` changed: drop stale discovered URL.
            carddav_book_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&cache_key);
            None
        };
        if let Some(c) = cached.filter(|u| {
            url::Url::parse(u)
                .map(|parsed| same_origin(&allowed_origin, &parsed))
                .unwrap_or(false)
        }) {
            c
        } else {
            // Respect persisted discovery-absent cooldown so accounts whose server has no
            // CardDAV address book do not re-run .well-known/PROPFIND discovery every minute.
            let recent_absent = !stored_for.is_empty()
                && stored_for == cache_for
                && config["carddavDiscoverFailedAt"]
                    .as_i64()
                    .is_some_and(|ts| now.saturating_sub(ts) < CARDDAV_REDISCOVER_COOLDOWN_SECS);
            if recent_absent {
                return Ok(CardDavOutcome::CollectionMissing);
            }
            match discover_carddav_addressbook(url_str, &user, &pass, env)? {
                CardDavDiscovery::AddressBook(found) => {
                    {
                        let mut map = carddav_book_cache()
                            .lock()
                            .unwrap_or_else(|e| e.into_inner());
                        if map.len() > 256 {
                            map.clear();
                        }
                        map.insert(cache_key.clone(), found.clone());
                    }
                    config["carddavDiscoveredUrl"] = json!(found);
                    config["carddavDiscoveredFor"] = json!(cache_for);
                    config["carddavRediscoveredAt"] = Value::Null;
                    config["carddavDiscoverFailedAt"] = Value::Null;
                    freshly_discovered = true;
                    let _ = io.emit(&json!({"credentials":{
                        "carddavDiscoveredUrl": found,
                        "carddavDiscoveredFor": cache_for,
                        "carddavRediscoveredAt": null,
                        "carddavDiscoverFailedAt": null
                    }}));
                    found
                }
                CardDavDiscovery::Absent => {
                    config["carddavDiscoveredFor"] = json!(cache_for);
                    config["carddavDiscoverFailedAt"] = json!(now);
                    let _ = io.emit(&json!({"credentials":{
                        "carddavDiscoveredFor": cache_for,
                        "carddavDiscoverFailedAt": now
                    }}));
                    return Ok(CardDavOutcome::CollectionMissing);
                }
                CardDavDiscovery::AuthError | CardDavDiscovery::OriginMismatch => {
                    return Ok(CardDavOutcome::AuthError);
                }
                CardDavDiscovery::Malformed => return Ok(CardDavOutcome::Malformed),
            }
        }
    } else {
        url_str.to_owned()
    };

    // Enforce exact same origin before ever sending Basic credentials on REPORT.
    let Ok(parsed_target) = url::Url::parse(&target_url) else {
        return Ok(CardDavOutcome::Malformed);
    };
    if (env.https_only && parsed_target.scheme() != "https")
        || !same_origin(&allowed_origin, &parsed_target)
    {
        return Ok(CardDavOutcome::AuthError);
    }
    let basic = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
    let query = format!(
        r#"<?xml version="1.0" encoding="utf-8"?>
<C:addressbook-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav">
  <D:prop>
    <D:getetag/>
    <C:address-data/>
  </D:prop>
  <C:filter>
    <C:prop-filter name="EMAIL">
      <C:text-match collation="i;unicode-casemap" match-type="equals">{}</C:text-match>
    </C:prop-filter>
  </C:filter>
</C:addressbook-query>"#,
        xml_escape(&target)
    );
    let agent = carddav_agent(env);
    let send_report = |uri: &str| -> Result<ureq::http::Response<ureq::Body>> {
        let req = ureq::http::Request::builder()
            .method("REPORT")
            .uri(uri)
            .header("Authorization", format!("Basic {basic}"))
            .header("Depth", "1")
            .header("Content-Type", "application/xml; charset=utf-8")
            .body(query.as_bytes().to_vec())?;
        Ok(agent.run(req)?)
    };
    let mut resp = send_report(&target_url)?;
    let mut status = resp.status().as_u16();
    if matches!(status, 404 | 410) && needs_discovery && !freshly_discovered {
        // Respect cooldown if we already rediscovered the same unchanged URL recently
        // so REPORT 404 never triggers 3 PROPFINDs on every single lookup.
        let recent_rediscover = config["carddavRediscoveredAt"]
            .as_i64()
            .is_some_and(|ts| now.saturating_sub(ts) < CARDDAV_REDISCOVER_COOLDOWN_SECS);
        if !recent_rediscover {
            carddav_book_cache()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .remove(&cache_key);
            match discover_carddav_addressbook(url_str, &user, &pass, env)? {
                CardDavDiscovery::AddressBook(fresh) => {
                    if !url::Url::parse(&fresh)
                        .map(|u| same_origin(&allowed_origin, &u))
                        .unwrap_or(false)
                    {
                        return Ok(CardDavOutcome::AuthError);
                    }
                    carddav_book_cache()
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .insert(cache_key, fresh.clone());
                    config["carddavDiscoveredUrl"] = json!(fresh);
                    config["carddavDiscoveredFor"] = json!(cache_for);
                    if fresh == target_url {
                        config["carddavRediscoveredAt"] = json!(now);
                        let _ = io.emit(&json!({"credentials":{
                            "carddavDiscoveredUrl": fresh,
                            "carddavDiscoveredFor": cache_for,
                            "carddavRediscoveredAt": now
                        }}));
                    } else {
                        target_url = fresh.clone();
                        let _ = io.emit(&json!({"credentials":{
                            "carddavDiscoveredUrl": fresh,
                            "carddavDiscoveredFor": cache_for,
                            "carddavRediscoveredAt": null
                        }}));
                        resp = send_report(&target_url)?;
                        status = resp.status().as_u16();
                    }
                }
                CardDavDiscovery::AuthError | CardDavDiscovery::OriginMismatch => {
                    return Ok(CardDavOutcome::AuthError);
                }
                CardDavDiscovery::Malformed => return Ok(CardDavOutcome::Malformed),
                CardDavDiscovery::Absent => {
                    config["carddavDiscoveredFor"] = json!(cache_for);
                    config["carddavRediscoveredAt"] = json!(now);
                    config["carddavDiscoverFailedAt"] = json!(now);
                    let _ = io.emit(&json!({"credentials":{
                        "carddavDiscoveredUrl": null,
                        "carddavDiscoveredFor": cache_for,
                        "carddavRediscoveredAt": now,
                        "carddavDiscoverFailedAt": now
                    }}));
                    return Ok(CardDavOutcome::CollectionMissing);
                }
            }
        }
    }
    if matches!(status, 401 | 403) {
        return Ok(CardDavOutcome::AuthError);
    }
    if matches!(status, 404 | 410) {
        // Collection missing/gone is NOT an authoritative per-email "no photo" answer;
        // never cache it for 7 days and never treat 410 after rediscovery as a generic error.
        return Ok(CardDavOutcome::CollectionMissing);
    }
    if !(200..300).contains(&status) {
        return Err(format!("CardDAV server returned HTTP {status}.").into());
    }
    let body = resp
        .body_mut()
        .with_config()
        .limit((max_bytes * 4).max(1024 * 1024) as u64)
        .read_to_vec()?;
    let text = String::from_utf8_lossy(&body);
    let doc = match roxmltree::Document::parse(&text) {
        Ok(d) => d,
        Err(_) => return Ok(CardDavOutcome::Malformed),
    };
    let mut found_photo: Option<std::result::Result<Vec<u8>, ()>> = None;
    let valid = visit_dav_200_props(&doc, |_, prop| {
        for ad in prop
            .children()
            .filter(|c| is_xml_tag(*c, CARDDAV_NS, "address-data"))
        {
            if let Some(vcard) = ad.text() {
                if crate::avatar::vcard_has_email(vcard, &target) {
                    if let Some(photo) = crate::avatar::parse_vcard_photo(vcard) {
                        if photo.len() <= max_bytes {
                            found_photo = Some(Ok(photo));
                        } else {
                            found_photo = Some(Err(()));
                        }
                        return true;
                    }
                }
            }
        }
        false
    });
    if !valid {
        return Ok(CardDavOutcome::Malformed);
    }
    match found_photo {
        Some(Ok(photo)) => Ok(CardDavOutcome::Found(photo)),
        Some(Err(())) => Ok(CardDavOutcome::Malformed),
        None => Ok(CardDavOutcome::Absent),
    }
}
