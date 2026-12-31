//! Microsoft Graph for Outlook.com and Microsoft 365 mailboxes.
use super::{mime, net, Env, Io, Uncertain};
use crate::{store::val, Result};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde_json::{json, Value};

mod delegated;
#[cfg(test)]
mod delegated_tests;
mod directory;
pub(crate) mod exchange;
#[cfg(test)]
mod exchange_tests;
pub(crate) mod mailbox;
mod offline;
pub(super) mod online;
use offline::{mark_created, normalize, unmark};
pub(crate) mod drive;
mod notes;
mod sizes;
mod steps;
pub(crate) mod tally;
pub(crate) mod votes;

pub(crate) fn check_protected_size(encoded: &str) -> Result<()> {
    if encoded.is_empty() || encoded.len() as u64 > GRAPH_MESSAGE_LIMIT {
        return Err(
            crate::i18n::tr("Microsoft requires a protected MIME message under 4 MB.").into(),
        );
    }
    Ok(())
}

/// Graph mailboxes are hosted by Microsoft. An arbitrary Exchange URL
/// must never become a Graph authority or a destination for credentials.
pub(super) fn on_premises(host: &str, path: &str) -> bool {
    if [
        "office365.com",
        "outlook.com",
        "office.com",
        "microsoftonline.com",
    ]
    .iter()
    .any(|domain| host == *domain || host.ends_with(&format!(".{domain}")))
    {
        return false;
    }
    matches!(
        host.split('.').next(),
        Some("ews" | "exchange" | "autodiscover" | "owa" | "exch")
    ) || path.split('/').any(|s| {
        matches!(
            s,
            "ews" | "owa" | "autodiscover" | "exchange.asmx" | "autodiscover.xml"
        )
    })
}

pub const BASE: &str = "https://graph.microsoft.com/v1.0";
/// Fields Bareed keeps for each message during sync.
/// Note: `/messages/delta` can reject `internetMessageHeaders` and
/// `$expand=singleValueExtendedProperties` on Exchange Online / Outlook.com,
/// so policy headers (`String 0x007D`, `Integer 0x4076`, `internetMessageHeaders`)
/// are fetched asynchronously on demand via [`Graph::policy_headers`] to enrich
/// messages after open without blocking initial picture display.
const SYNC_FIELDS: &str = "id,subject,from,toRecipients,ccRecipients,replyTo,body,receivedDateTime,\
isRead,isReadReceiptRequested,flag,categories,importance,hasAttachments,internetMessageId,conversationId,inferenceClassification";
/// Version of `SYNC_FIELDS`. Bump whenever fields are added to `SYNC_FIELDS`
/// so saved Graph delta URLs (which encode the old `$select` server-side) are
/// dropped and the next sync re-selects the new fields.
pub const SYNC_SCHEMA_VERSION: u32 = 3;
/// A message whose request, files in base64 included, stays under this
/// travels in one Graph request (Graph refuses bodies over about 4 MB);
/// larger ones go through a draft.
const INLINE_LIMIT: u64 = 3 << 20;
/// Maximum real serialized JSON body size for a single Microsoft Graph message
/// creation / update / sendMail request (safety margin below Graph's 4 MB HTTP cap, T8).
const GRAPH_MESSAGE_LIMIT: u64 = (4 << 20) - (64 << 10);
/// Room for the JSON around one downloaded file's base64.
const JSON_ALLOWANCE: u64 = 64 << 10;
/// Upload session chunks must be multiples of 320 KiB.
const UPLOAD_CHUNK: usize = 320 * 1024 * 12;
/// Fields Bareed keeps for each calendar and each event.
const CALENDAR_FIELDS: &str =
    "id,name,color,hexColor,isDefaultCalendar,canEdit,canViewPrivateItems,allowedOnlineMeetingProviders";
/// A new event Bareed could not place: Microsoft did not name the default calendar.
pub const NO_DEFAULT_CALENDAR: &str =
    "Microsoft didn't say which calendar is your default, so the event wasn't created. Try again in a moment.";
const EVENT_FIELDS: &str = "id,changeKey,subject,start,end,isAllDay,location,recurrence,seriesMasterId,organizer,attendees,\
responseStatus,isOrganizer,responseRequested,isCancelled,reminderMinutesBeforeStart,isReminderOn,categories,type,originalStart,\
body,showAs,sensitivity,originalStartTimeZone,originalEndTimeZone,isOnlineMeeting,onlineMeetingProvider,onlineMeeting";
/// Maximum sub-requests in one Microsoft Graph JSON `$batch` call.
pub const BATCH_LIMIT: usize = 20;
/// Maximum retries on HTTP 429 / 503 throttling responses.
const MAX_THROTTLE_RETRIES: usize = 4;
/// Upper bound on a single `Retry-After` sleep so one header never stalls a worker indefinitely.
const MAX_RETRY_AFTER_SECS: u64 = 60;
/// Upper bound on total `Retry-After` sleep across one `apply_batch` call so
/// sustained throttling returns remaining items as errors instead of blocking
/// a background worker for tens of minutes.
pub(crate) const MAX_BATCH_RETRY_BUDGET_SECS: u64 = 90;
/// Only replay-safe requests may be retried automatically on HTTP 429/503:
/// GET, PATCH, DELETE, and `/$batch` calls containing only GET and idempotent PATCH
/// sub-requests. Non-idempotent POSTs (event creation, meeting responses,
/// moves, sends, folder/override creation) are never auto-retried.
pub(crate) fn is_replay_safe(method: &str, path: &str, body: Option<&Value>) -> bool {
    match method {
        "GET" | "PATCH" | "DELETE" => true,
        "POST" if path == "/$batch" => {
            body.and_then(|b| b["requests"].as_array())
                .is_some_and(|reqs| {
                    !reqs.is_empty()
                        && reqs.iter().all(|r| {
                            r["method"].as_str().is_some_and(|m| {
                                ["GET", "PATCH"]
                                    .iter()
                                    .any(|safe| m.eq_ignore_ascii_case(safe))
                            })
                        })
                })
        }
        _ => false,
    }
}
/// Parses a `Retry-After` header value (delta seconds or RFC 2822 HTTP-date).
pub(crate) fn parse_retry_after(raw: Option<&str>, attempt: usize) -> std::time::Duration {
    if let Some(text) = raw.map(str::trim).filter(|s| !s.is_empty()) {
        if let Ok(secs) = text.parse::<u64>() {
            return std::time::Duration::from_secs(secs.min(MAX_RETRY_AFTER_SECS));
        }
        if let Ok(dt) = chrono::DateTime::parse_from_rfc2822(text) {
            let delta = (dt.to_utc() - chrono::Utc::now()).num_seconds().max(0) as u64;
            return std::time::Duration::from_secs(delta.min(MAX_RETRY_AFTER_SECS));
        }
    }
    #[cfg(test)]
    {
        let _ = attempt;
        std::time::Duration::from_millis(5)
    }
    #[cfg(not(test))]
    {
        std::time::Duration::from_secs((1u64 << attempt.min(4)).min(MAX_RETRY_AFTER_SECS))
    }
}
/// Finds a header value case-insensitively inside a Graph `$batch` sub-response `headers` object.
fn batch_header(resp: &Value, name: &str) -> Option<String> {
    resp["headers"].as_object()?.iter().find_map(|(k, v)| {
        k.eq_ignore_ascii_case(name)
            .then(|| v.as_str().map(str::to_owned))
            .flatten()
    })
}
/// Like Python's quote(id, safe=""): everything but unreserved characters.
const ID: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');
pub fn quote(id: &str) -> String {
    utf8_percent_encode(id, ID).to_string()
}

/// Graph answered with a status outside 2xx.
#[derive(Debug)]
pub struct Status(pub u16, pub String);
impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "Microsoft Graph returned HTTP {}.", self.0)?;
        if !self.1.is_empty() {
            write!(f, " {}", self.1)?;
        }
        Ok(())
    }
}
impl std::error::Error for Status {}
/// The length of a value as JSON, without building the text.
pub(crate) fn json_size(v: &Value) -> u64 {
    struct Count(u64);
    impl std::io::Write for Count {
        fn write(&mut self, b: &[u8]) -> std::io::Result<usize> {
            self.0 += b.len() as u64;
            Ok(b.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    let _ = serde_json::to_writer(&mut count, v);
    count.0
}
pub fn status_of(e: &(dyn std::error::Error + 'static)) -> Option<u16> {
    e.downcast_ref::<Status>()
        .map(|s| s.0)
        .or_else(|| e.source().and_then(status_of))
}

fn is_stale_delta_cursor(e: &(dyn std::error::Error + 'static)) -> bool {
    let Some(s) = e.downcast_ref::<Status>() else {
        return false;
    };
    if super::throttled(&s.1) {
        return false;
    }
    if matches!(s.0, 400 | 404 | 410) {
        return true;
    }
    matches!(
        s.1.to_ascii_lowercase().as_str(),
        "syncstatenotfound"
            | "errorsyncstatenotfound"
            | "errorinvalidsyncstatedata"
            | "errorsyncstateinvalid"
            | "syncstateinvalid"
            | "invaliddeltatoken"
            | "resyncrequired"
            | "syncfolderhierarchyrequired"
    )
}

fn is_missing_folder(e: &(dyn std::error::Error + 'static)) -> bool {
    e.downcast_ref::<Status>().is_some_and(|s| {
        s.0 == 404
            && (s.1.eq_ignore_ascii_case("ErrorFolderNotFound")
                || s.1.eq_ignore_ascii_case("ErrorItemNotFound"))
    })
}

#[derive(Clone)]
pub struct Graph {
    agent: ureq::Agent,
    base: String,
    token: String,
    /// The body format Graph returns: "text", or "html" for mail sync.
    body: &'static str,
    /// Addresses of the mailboxes mounted beside this one, by mount.
    mailboxes: std::sync::Arc<std::collections::BTreeMap<String, String>>,
    /// Set when every request is about one of them.
    scope: Option<mailbox::Scope>,
}
type Response = ureq::http::Response<ureq::Body>;
fn missing_item(e: &(dyn std::error::Error + 'static)) -> bool {
    e.downcast_ref::<Status>()
        .is_some_and(|s| s.0 == 404 || s.1 == "ErrorItemNotFound")
}

/// Binary response from a Graph `/photo/$value` or `/photos/96x96/$value` endpoint.
#[derive(Debug)]
pub enum PhotoResponse {
    Bytes(Vec<u8>),
    NotFound,
    Oversized,
}

/// Hidden named MAPI property used to tag Bareed-created Outlook server drafts
/// so a cut-off create whose response was lost can still be found and deleted.
pub(crate) const BAREED_DRAFT_TAG_PROP: &str =
    "String {4f2e8c1a-7b3d-4e92-9a15-6c8d3f2e1b04} Name BareedDraftTag";

/// How far a send has come.
pub enum Step<'a> {
    /// About to create a server draft carrying this hidden marker.
    Creating(&'a str),
    /// A draft was made on the server; it must go again if the send fails.
    /// The optional tag is the hidden marker from `Creating`, now superseded by `id`.
    Created(&'a str, Option<&'a str>),
    Removed(&'a str),
    TagRemoved(&'a str),
    /// The message leaves next. From here it may be delivered.
    Handover(&'a str),
}
mod vacation;

impl Graph {
    /// Downloads raw photo bytes from a Graph photo endpoint, capping reads at `max_bytes`.
    /// 404 is treated as `NotFound` (definite "no photo").
    /// 401, 403 (missing consent), and 429/5xx are returned as `Status` errors so callers can
    /// refresh tokens, request incremental consent, or treat transient failures without caching.
    pub fn photo_bytes(&self, path: &str, max_bytes: usize) -> Result<PhotoResponse> {
        use std::io::Read;
        let url = self.url(path)?;
        let auth = format!("Bearer {}", self.token);
        let resp = self.agent.get(&url).header("Authorization", &auth).call();
        let mut r = match resp {
            Ok(r) => r,
            Err(ureq::Error::StatusCode(404)) => return Ok(PhotoResponse::NotFound),
            Err(ureq::Error::StatusCode(code)) => {
                return Err(Box::new(Status(code, String::new())))
            }
            Err(e) => return Err(Box::new(e)),
        };
        let status = r.status().as_u16();
        if status == 404 {
            return Ok(PhotoResponse::NotFound);
        }
        if !(200..300).contains(&status) {
            return Err(Box::new(Status(status, String::new())));
        }
        if let Some(len) = r
            .headers()
            .get("content-length")
            .and_then(|v| v.to_str().ok())
            .and_then(|s| s.trim().parse::<usize>().ok())
        {
            if len > max_bytes {
                return Ok(PhotoResponse::Oversized);
            }
        }
        let mut bytes = Vec::new();
        r.body_mut()
            .as_reader()
            .take((max_bytes as u64).saturating_add(1))
            .read_to_end(&mut bytes)?;
        if bytes.len() > max_bytes {
            return Ok(PhotoResponse::Oversized);
        }
        Ok(PhotoResponse::Bytes(bytes))
    }

    /// Resolves a same-tenant SMTP email address (which may differ from UPN) to its Graph
    /// directory user ID via `mail` or `proxyAddresses` using `ConsistencyLevel: eventual`,
    /// `$top=1`, and a strict 64 KiB JSON response cap.
    pub fn resolve_directory_user_id(&self, email: &str) -> Result<Option<String>> {
        use std::io::Read;
        const DIRECTORY_LOOKUP_LIMIT: u64 = 64 * 1024;
        let clean = crate::avatar::normalize_email(email);
        if clean.is_empty() || clean.chars().any(char::is_control) {
            return Ok(None);
        }
        let escaped = clean.replace('\'', "''");
        let filter = format!("mail eq '{escaped}' or proxyAddresses/any(p:p eq 'smtp:{escaped}')");
        let url = self.url("/users")?;
        let auth = format!("Bearer {}", self.token);
        let mut r = self
            .agent
            .get(&url)
            .header("Authorization", &auth)
            .header("ConsistencyLevel", "eventual")
            .query("$filter", &filter)
            .query("$select", "id")
            .query("$top", "1")
            .query("$count", "true")
            .call()?;
        let status = r.status().as_u16();
        let mut bytes = Vec::new();
        r.body_mut()
            .as_reader()
            .take(DIRECTORY_LOOKUP_LIMIT + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > DIRECTORY_LOOKUP_LIMIT {
            if !(200..300).contains(&status) {
                return Err(Box::new(Status(status, String::new())));
            }
            return Err("Microsoft directory lookup exceeded response size limit.".into());
        }
        let value = Self::parse(status, bytes)?;
        let id = value["value"]
            .as_array()
            .and_then(|arr| arr.first())
            .map(|u| val(u, "/id"))
            .filter(|s| !s.is_empty());
        Ok(id)
    }

    pub fn new(token: &str, env: &Env) -> Self {
        Self::with_timeout(token, env, 60)
    }
    /// A connection allowed `seconds` per request, for moving large files.
    pub fn with_timeout(token: &str, env: &Env, seconds: u64) -> Self {
        Self {
            agent: net::http(seconds, env.https_only),
            base: env.graph.clone(),
            token: token.to_owned(),
            body: "text",
            mailboxes: env.mailboxes.clone(),
            scope: None,
        }
    }
    /// The same connection, asking for message bodies as HTML.
    pub fn html(&self) -> Self {
        Self {
            body: "html",
            ..self.clone()
        }
    }
    fn url(&self, path: &str) -> Result<String> {
        let url = if path.starts_with('/') {
            format!("{}{path}", self.base)
        } else {
            path.to_owned()
        };
        // Paging links come from the server; never send the token elsewhere.
        if !url.starts_with(&format!("{}/", self.base)) {
            return Err("Invalid Graph continuation URL.".into());
        }
        Ok(url)
    }
    fn call(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<std::result::Result<Response, ureq::Error>> {
        self.conditional_call(method, path, query, body, None)
    }
    fn conditional_call(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
        etag: Option<&str>,
    ) -> Result<std::result::Result<Response, ureq::Error>> {
        let (path, body) = self.route(path, body)?;
        let path = path.as_ref();
        let url = self.url(path)?;
        let auth = format!("Bearer {}", self.token);
        let mut prefer = format!(
            r#"IdType="ImmutableId", outlook.body-content-type="{}""#,
            self.body
        );
        if path.contains("/messages/delta") {
            prefer.push_str(", odata.maxpagesize=50");
        }
        macro_rules! go {
            ($b:expr) => {{
                let mut b = $b.header("Authorization", &auth).header("Prefer", &prefer);
                // Directory casts require this header on every page, including nextLink.
                if directory::needs_eventual(path, &self.base) {
                    b = b.header("ConsistencyLevel", "eventual");
                }
                if let Some(tag) = etag {
                    b = b.header("If-Match", tag);
                }
                for (k, v) in query {
                    b = b.query(*k, *v);
                }
                b
            }};
        }
        let json = body.map(|b| b.to_string()).unwrap_or_else(|| "{}".into());
        Ok(match method {
            "GET" => go!(self.agent.get(&url)).call(),
            "DELETE" => go!(self.agent.delete(&url)).call(),
            "POST" => go!(self.agent.post(&url))
                .content_type("application/json")
                .send(json.as_bytes()),
            "PATCH" => go!(self.agent.patch(&url))
                .content_type("application/json")
                .send(json.as_bytes()),
            _ => return Err("Unsupported request.".into()),
        })
    }
    fn read(mut r: Response) -> Result<Value> {
        let bytes = r.body_mut().with_config().limit(256 << 20).read_to_vec()?;
        Self::parse(r.status().as_u16(), bytes)
    }
    fn parse(status: u16, bytes: Vec<u8>) -> Result<Value> {
        // An empty body reads as null, which no caller mistakes for content.
        let parsed = if bytes.is_empty() {
            Ok(Value::Null)
        } else {
            serde_json::from_slice::<Value>(&bytes)
        };
        if !(200..300).contains(&status) {
            let code = parsed.map(|b| val(&b, "/error/code")).unwrap_or_default();
            return Err(Box::new(Status(status, code)));
        }
        // A garbled success must never read as "nothing there": sync would
        // take an empty page for an empty folder and prune the local copy.
        parsed.map_err(|_| "Microsoft returned a response Bareed couldn't read.".into())
    }
    /// The items of one collection page, refusing a page without them.
    fn items(page: &Value) -> Result<&Vec<Value>> {
        page["value"]
            .as_array()
            .ok_or_else(|| "Microsoft returned an incomplete list.".into())
    }
    /// GETs one JSON object, reading no more than `limit` bytes of the answer.
    /// Returns the object, or None if the answer was longer, and how many
    /// bytes came in either way.
    fn get_capped(&self, path: &str, limit: u64) -> Result<(Option<Value>, u64)> {
        use std::io::Read;
        let mut r = self.call("GET", path, &[], None)??;
        let mut bytes = vec![];
        r.body_mut()
            .as_reader()
            .take(limit.saturating_add(1))
            .read_to_end(&mut bytes)?;
        let read = bytes.len() as u64;
        let status = r.status().as_u16();
        if read > limit {
            if !(200..300).contains(&status) {
                return Err(Box::new(Status(status, String::new())));
            }
            return Ok((None, read));
        }
        let value = Self::parse(status, bytes)?;
        if !value.is_object() {
            return Err("Microsoft returned an empty answer. Try again.".into());
        }
        Ok((Some(value), read))
    }
    pub(super) fn message_headers(&self, remote: &str) -> Result<Value> {
        let msg = self.header_properties(remote, "singleValueExtendedProperties($filter=id eq 'String 0x007D' or id eq 'Integer 0x0E08')")?;
        let mut size = None;
        let mut wire = None;
        for prop in msg["singleValueExtendedProperties"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let id = prop["id"]
                .as_str()
                .unwrap_or("")
                .trim()
                .to_ascii_lowercase();
            match id.as_str() {
                "integer 0x0e08" | "integer 0xe08" => {
                    size = prop["value"]
                        .as_u64()
                        .or_else(|| prop["value"].as_str()?.trim().parse().ok())
                }
                "string 0x007d" | "string 0x7d" => {
                    wire = prop["value"].as_str().filter(|s| !s.trim().is_empty())
                }
                _ => {}
            }
        }
        if let Some(raw) = wire {
            return Ok(json!({"headers":format!("{}\r\n\r\n",raw.trim_end()),"size":size}));
        }
        let mut headers = String::new();
        for field in msg["internetMessageHeaders"]
            .as_array()
            .into_iter()
            .flatten()
        {
            let (Some(name), Some(value)) = (field["name"].as_str(), field["value"].as_str())
            else {
                continue;
            };
            if name.is_empty() || !name.bytes().all(|c| c.is_ascii_graphic() && c != b':') {
                continue;
            }
            headers.push_str(name);
            headers.push_str(": ");
            // A value with embedded line breaks must not inject another header.
            for line in value.split(['\r', '\n']).filter(|s| !s.is_empty()) {
                headers.push_str(line);
                headers.push(' ');
            }
            headers.push_str("\r\n");
        }
        headers.push_str("\r\n");
        Ok(json!({"headers":headers,"size":size}))
    }

    pub(super) fn source(&self, io: &mut super::Io, remote: &str, export: bool) -> Result<()> {
        let path = format!("/me/messages/{}/$value", quote(remote));
        let mut response = self.call("GET", &path, &[], None)??;
        let status = response.status().as_u16();
        if status == 401 {
            return Err(Box::new(Status(401, String::new())));
        }
        if status != 200 {
            return Err(crate::i18n::tr1(
                "Could not download message source (HTTP {}).",
                &response.status(),
            )
            .into());
        }
        if !export
            && response
                .headers()
                .get("content-length")
                .and_then(|v| v.to_str().ok()?.parse::<u64>().ok())
                .is_some_and(|n| n > super::SOURCE_LIMIT as u64)
        {
            return io.emit(&json!({"tooLarge":true}));
        }
        super::emit_source(io, response.body_mut().as_reader(), export)
    }

    /// Copies one message; returns what the copy is called.
    pub fn copy_message(&self, remote: &str, destination: &str) -> Result<String> {
        let result = self
            .req(
                "POST",
                &format!("/me/messages/{}/copy", quote(remote)),
                &[],
                Some(&json!({"destinationId":destination})),
            )
            .map_err(|e| {
                if missing_item(e.as_ref()) {
                    super::Gone(e.to_string()).into()
                } else {
                    e
                }
            })?;
        match result["id"].as_str() {
            Some(id) if !id.is_empty() => Ok(id.to_owned()),
            _ => Err(crate::i18n::tr(
                "Microsoft did not confirm the copy. Check the destination before retrying.",
            )
            .into()),
        }
    }

    pub fn report_phishing(&self, remote: &str) -> Result<()> {
        if remote.is_empty() {
            return Err(crate::i18n::tr("No Microsoft message ID.").into());
        }
        // Keep the message in place. Reporting and moving are separate
        // operations and a submitted report cannot be undone.
        let result = self.req(
            "POST",
            &format!("/me/messages/{}/reportMessage", quote(remote)),
            &[],
            Some(&json!({"ReportAction":"phish", "IsMessageMoveRequested":false})),
        )?;
        if result["id"].as_str().is_none_or(str::is_empty) {
            return Err(crate::i18n::tr("Microsoft did not confirm the report.").into());
        }
        Ok(())
    }

    pub fn req(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
    ) -> Result<Value> {
        self.req_with_budget(method, path, query, body, None)
    }
    fn req_with_budget(
        &self,
        method: &str,
        path: &str,
        query: &[(&str, &str)],
        body: Option<&Value>,
        mut sleep_budget: Option<&mut std::time::Duration>,
    ) -> Result<Value> {
        let replay_safe = is_replay_safe(method, path, body);
        let mut attempt = 0;
        let value = loop {
            let r = self.call(method, path, query, body)??;
            let status = r.status().as_u16();
            let retry_after = r
                .headers()
                .get("retry-after")
                .and_then(|v| v.to_str().ok())
                .map(str::to_owned);
            if replay_safe
                && (status == 429
                    || (status == 503
                        && (retry_after.is_some()
                            || method == "GET" && path.contains("/messages/delta"))))
                && attempt < MAX_THROTTLE_RETRIES
            {
                let wait = parse_retry_after(retry_after.as_deref(), attempt);
                let allowed = match sleep_budget.as_deref_mut() {
                    Some(remaining) => {
                        if wait > *remaining {
                            false
                        } else {
                            *remaining -= wait;
                            true
                        }
                    }
                    None => true,
                };
                if allowed {
                    drop(r);
                    if !wait.is_zero() {
                        std::thread::sleep(wait);
                    }
                    attempt += 1;
                    continue;
                }
            }
            let mut value = Self::read(r)?;
            match body
                .filter(|_| path == "/$batch")
                .and_then(|b| b["requests"].as_array())
            {
                Some(requests) => self.owned_batch(requests, &mut value)?,
                None => self.owned(path, &mut value)?,
            }
            break value;
        };
        // Every GET Bareed makes returns a JSON object. Without one, a change
        // built on it (such as adding a category) would erase what was there.
        if method == "GET" && !value.is_object() {
            return Err("Microsoft returned an empty answer. Try again.".into());
        }
        Ok(value)
    }
    /// Every item of a paged collection, following @odata.nextLink.
    pub fn pages(
        &self,
        path: &str,
        query: &[(&str, &str)],
        mut each: impl FnMut(Value) -> Result<()>,
    ) -> Result<()> {
        let mut next = Some(path.to_owned());
        let mut first = true;
        while let Some(path) = next {
            let page = self.req("GET", &path, if first { query } else { &[] }, None)?;
            first = false;
            for item in Self::items(&page)? {
                each(item.clone())?;
            }
            next = page["@odata.nextLink"].as_str().map(str::to_owned);
        }
        Ok(())
    }
    pub fn folders(&self) -> Result<Vec<Value>> {
        let mut roles = std::collections::HashMap::new();
        let mut junk_folder: Option<(String, String)> = None;
        for (name, role) in [
            ("inbox", "inbox"),
            ("deleteditems", "trash"),
            ("junkemail", crate::junk::ROLE),
            ("sentitems", "sent"),
            ("archive", "archive"),
            ("drafts", "drafts"),
            ("outbox", "outbox"),
        ] {
            match self.req(
                "GET",
                &format!("/me/mailFolders/{name}"),
                &[("$select", "id,displayName")],
                None,
            ) {
                Ok(r) => {
                    let id = val(&r, "/id");
                    if !id.is_empty() {
                        roles.insert(id.clone(), role);
                        if role == crate::junk::ROLE {
                            junk_folder = Some((id, val(&r, "/displayName")));
                        }
                    }
                }
                Err(e)
                    if role != "inbox"
                        && matches!(status_of(e.as_ref()), Some(400 | 403 | 404))
                        && !e
                            .downcast_ref::<Status>()
                            .is_some_and(|s| super::throttled(&s.1)) => {}
                // Only keeps rules out of it, which its name does too.
                Err(e) if role == "outbox" && status_of(e.as_ref()) != Some(401) => {}
                Err(e) => return Err(e),
            }
        }
        let mut out = vec![];
        self.visit("/me/mailFolders", "", "", &roles, &mut out)?;
        // If Graph resolved the well-known junkemail folder to its real ID but
        // `/me/mailFolders` didn't list it (for instance a hidden folder), keep
        // the real folder ID rather than falling back to the synthetic alias.
        if !out.iter().any(|f| f["role"] == crate::junk::ROLE) {
            if let Some((id, name)) = junk_folder {
                let name = if name.is_empty() {
                    "Junk Email".to_owned()
                } else {
                    name
                };
                out.push(json!({"id":id,"name":name,"role":crate::junk::ROLE,"roleSource":"provider","verified":true}));
            }
        }
        Ok(out)
    }
    fn visit(
        &self,
        path: &str,
        prefix: &str,
        parent: &str,
        roles: &std::collections::HashMap<String, &str>,
        out: &mut Vec<Value>,
    ) -> Result<()> {
        let mut children = vec![];
        self.pages(path, &[], |f| {
            let id = val(&f, "/id");
            let name = format!("{prefix}{}", val(&f, "/displayName"));
            let role = roles.get(&id).copied().unwrap_or("");
            let mut row = json!({"id":id,"name":name,"role":role,"parentFolderId":parent});
            if !role.is_empty() {
                row["roleSource"] = json!("provider");
            }
            if matches!(roles.get(&id), Some(&"trash" | &"junk")) {
                row["verified"] = json!(true);
            }
            if val(&f, "/@odata.type")
                .to_lowercase()
                .contains("searchfolder")
            {
                row["virtual"] = json!(true);
            }
            out.push(row);
            if f["childFolderCount"].as_u64().unwrap_or(0) > 0 {
                children.push((id, name));
            }
            Ok(())
        })?;
        for (id, name) in children {
            match self.visit(
                &format!("/me/mailFolders/{}/childFolders", quote(&id)),
                &format!("{name} / "),
                &id,
                roles,
                out,
            ) {
                Ok(()) => {}
                Err(e) if status_of(e.as_ref()) == Some(404) => {}
                Err(e) => return Err(e),
            }
        }
        Ok(())
    }
    /// Resolves Graph's well-known `"junkemail"` alias to the mailbox's actual
    /// Junk Email folder ID so comparisons and stored folders use the real ID.
    fn resolve_folder(&self, id: &str) -> Result<String> {
        if id.eq_ignore_ascii_case("junkemail") {
            let r = match self.req(
                "GET",
                "/me/mailFolders/junkemail",
                &[("$select", "id")],
                None,
            ) {
                Ok(r) => r,
                Err(e) if matches!(status_of(e.as_ref()), Some(404 | 410)) => {
                    return Err(Box::new(super::Refused(e.to_string())));
                }
                Err(e) => return Err(e),
            };
            let resolved = val(&r, "/id");
            if resolved.is_empty() {
                return Err("Microsoft didn't return the Junk Email folder ID.".into());
            }
            return Ok(resolved);
        }
        Ok(id.to_owned())
    }
    /// Replays one queued local change; returns the message's ID afterwards
    /// (plus resolved `folder` when a move target alias resolved, or `gone`
    /// for a conditional snooze/wake action whose source folder changed to
    /// somewhere other than the move's destination).
    pub fn apply(&self, remote: &str, action: &Value) -> Result<Value> {
        self.apply_with_checkpoint(remote, action, || Ok(()))
    }
    /// Like [`Self::apply`], invoking `before_move` after source verification
    /// and immediately before issuing `POST .../move` for a conditional timed
    /// move when `action["checkpoint"] == true` and `action["attempted"] != true`.
    pub fn apply_with_checkpoint(
        &self,
        remote: &str,
        action: &Value,
        before_move: impl FnOnce() -> Result<()>,
    ) -> Result<Value> {
        if self.scope.is_none() && crate::store::mailboxes::split(remote).is_some() {
            return self
                .for_id(remote)?
                .apply_with_checkpoint(remote, action, before_move);
        }
        if let Some(source) = action["source"].as_str() {
            let lookup = || -> Result<Value> {
                match self.req(
                    "GET",
                    &format!("/me/messages/{}", quote(remote)),
                    &[("$select", "id,parentFolderId,isRead")],
                    None,
                ) {
                    Ok(m) if !val(&m, "/parentFolderId").is_empty() => {
                        let id = Some(val(&m, "/id"))
                            .filter(|i| !i.is_empty())
                            .unwrap_or_else(|| remote.to_owned());
                        Ok(
                            json!({"gone":true,"remote":id,"folder":m["parentFolderId"],"isRead":m["isRead"]}),
                        )
                    }
                    Ok(_) => Err("Microsoft did not return the current folder.".into()),
                    Err(e) if super::outcome(e.as_ref()) == super::Outcome::Gone => {
                        Ok(json!({"gone":true}))
                    }
                    Err(e) => Err(e),
                }
            };
            let dest = (action["type"] == "move")
                .then(|| val(action, "/value"))
                .filter(|d| !d.is_empty());
            let attempted = action["attempted"] == true;
            let already_moved = |found: &Value| {
                attempted
                    && dest
                        .as_deref()
                        .is_some_and(|d| found["folder"].as_str() == Some(d))
            };
            let current = lookup()?;
            if current["folder"] != source {
                if already_moved(&current) {
                    return Ok(json!({"remote": current["remote"]}));
                }
                return Ok(current);
            }
            let path = format!(
                "/me/mailFolders/{}/messages/{}",
                quote(source),
                quote(remote)
            );
            let is_move = action["type"] == "move";
            let result = if is_move {
                if !attempted && action["checkpoint"] == true {
                    before_move()?;
                }
                self.req(
                    "POST",
                    &format!("{path}/move"),
                    &[],
                    Some(&json!({"destinationId":action["value"]})),
                )
                .map(|m| json!({"remote":m["id"]}))
            } else {
                self.req("PATCH", &path, &[], Some(&json!({"isRead":false})))
                    .map(|_| json!({"remote":remote}))
            };
            // Destination-not-found on a timed MOVE is a definitive refusal from
            // the MOVE response itself: return MoveNotExecuted immediately without
            // issuing any follow-up lookup (which could block on 429 Retry-After
            // past the IPC deadline and leave `attempted` stuck set).
            let definitive_move_refusal = |e: &(dyn std::error::Error + 'static)| {
                is_move
                    && e.downcast_ref::<Status>().is_some_and(|s| {
                        s.0 == 404 && s.1.eq_ignore_ascii_case("ErrorFolderNotFound")
                    })
            };
            return match result {
                Err(e) if definitive_move_refusal(e.as_ref()) => {
                    Err(Box::new(super::MoveNotExecuted(e)))
                }
                Err(e) if status_of(e.as_ref()) == Some(404) => match lookup() {
                    Ok(latest) => {
                        if latest["folder"] == source {
                            if is_move {
                                Err(Box::new(super::MoveNotExecuted(e)))
                            } else {
                                Err(e)
                            }
                        } else if already_moved(&latest) {
                            Ok(json!({"remote": latest["remote"]}))
                        } else {
                            Ok(latest)
                        }
                    }
                    Err(lookup_err) => Err(lookup_err),
                },
                Err(e)
                    if is_move
                        && status_of(e.as_ref())
                            .is_some_and(|s| (400..500).contains(&s) && s != 408) =>
                {
                    Err(Box::new(super::MoveNotExecuted(e)))
                }
                other => other,
            };
        }
        let (id, folder) = self.apply_regular(remote, action)?;
        let mut out = json!({"remote":id});
        if let Some(folder) = folder.filter(|f| *f != val(action, "/value")) {
            out["folder"] = json!(folder);
        }
        Ok(out)
    }
    fn apply_regular(&self, remote: &str, action: &Value) -> Result<(String, Option<String>)> {
        self.apply_with_budget(
            remote,
            action,
            std::time::Duration::from_secs(MAX_BATCH_RETRY_BUDGET_SECS),
        )
    }
    pub(crate) fn apply_with_budget(
        &self,
        remote: &str,
        action: &Value,
        mut classify_budget: std::time::Duration,
    ) -> Result<(String, Option<String>)> {
        if self.scope.is_none() && crate::store::mailboxes::split(remote).is_some() {
            return self
                .for_id(remote)?
                .apply_with_budget(remote, action, classify_budget);
        }
        let path = format!("/me/messages/{}", quote(remote));
        let value = val(action, "/value");
        let patch = match val(action, "/type").as_str() {
            "move" => {
                let dest = self.resolve_folder(&value)?;
                let current = self.req("GET", &path, &[("$select", "parentFolderId")], None)?;
                if val(&current, "/parentFolderId") == dest {
                    // Already there: a replay of a move that went through,
                    // whose report (if any) was sent with it.
                    return Ok((remote.to_owned(), Some(dest)));
                }
                let moved = self.req(
                    "POST",
                    &format!("{path}/move"),
                    &[],
                    Some(&json!({"destinationId":dest})),
                )?;
                let id = val(&moved, "/id");
                let folder = Some(val(&moved, "/parentFolderId"))
                    .filter(|f| !f.is_empty())
                    .unwrap_or(dest);
                // The user's own Junk or Not junk is also reported to
                // Microsoft, once: only by the attempt that moved it.
                if let Some(report) = action["report"].as_str() {
                    self.report(&id, report);
                }
                return Ok((id, Some(folder)));
            }
            "categorize" => {
                let current = self.req("GET", &path, &[("$select", "categories")], None)?;
                if !current["categories"].is_array() {
                    return Err(
                        "Microsoft didn't return the message's categories. Try again.".into(),
                    );
                }
                let mut cats = crate::categories::names_of(&current);
                if !cats.iter().any(|s| crate::categories::same_name(s, &value)) {
                    cats.push(value);
                }
                json!({"categories":cats})
            }
            "uncategorize" => {
                let current = self.req("GET", &path, &[("$select", "categories")], None)?;
                if !current["categories"].is_array() {
                    return Err(
                        "Microsoft didn't return the message's categories. Try again.".into(),
                    );
                }
                let mut cats = crate::categories::names_of(&current);
                cats.retain(|s| !crate::categories::same_name(s, &value));
                json!({"categories":cats})
            }
            "flag" | "unflag" if action["followUp"].is_object() => {
                json!({"flag":action["followUp"]})
            }
            "flag" => json!({"flag":{"flagStatus":"flagged"}}),
            "unflag" => json!({"flag":{"flagStatus":"notFlagged"}}),
            "mark read" => json!({"isRead":true}),
            "mark unread" => json!({"isRead":false}),
            "classify" => {
                let Some(tab) = crate::focused::normalize(&value) else {
                    return Err("Unknown inbox tab.".into());
                };
                self.req_with_budget(
                    "PATCH",
                    &path,
                    &[],
                    Some(&json!({"inferenceClassification":tab})),
                    Some(&mut classify_budget),
                )?;
                return Ok((remote.to_owned(), None));
            }
            _ => return Err("Unknown change.".into()),
        };
        self.req("PATCH", &path, &[], Some(&patch))?;
        Ok((remote.to_owned(), None))
    }
    /// Where Microsoft has a message now, for the change queue: its ID, folder
    /// and complete server state (`remote`, `folder`, `isRead`, `flagged`,
    /// `categories`), or `gone` only when Microsoft confirms the item itself
    /// no longer exists (`ErrorItemNotFound` / 410). A 200 response lacking
    /// folder, `isRead`, a valid `flag` (via `parse_flag`) or `categories`
    /// array is `unsure`, never settled, so refused local changes cannot stay
    /// stuck. A missing folder (`ErrorFolderNotFound`) or other unexpected 404
    /// is `unsure`, never `gone`.
    pub fn locate(&self, remote: &str) -> Result<Value> {
        let path = format!("/me/messages/{}", quote(remote));
        let mut no_sleep = std::time::Duration::ZERO;
        match self.req_with_budget(
            "GET",
            &path,
            &[(
                "$select",
                "id,parentFolderId,isRead,flag,categories,inferenceClassification",
            )],
            None,
            Some(&mut no_sleep),
        ) {
            Ok(m) => {
                let folder = val(&m, "/parentFolderId");
                let is_read = m["isRead"].as_bool();
                let flagged = m.get("flag").and_then(parse_flag);
                let categories = m["categories"].as_array();
                if folder.is_empty()
                    || is_read.is_none()
                    || flagged.is_none()
                    || categories.is_none()
                {
                    return Ok(json!({"unsure":"Microsoft returned an incomplete message state."}));
                }
                let id = Some(val(&m, "/id"))
                    .filter(|i| !i.is_empty())
                    .unwrap_or_else(|| remote.to_owned());
                let mut out = json!({
                    "remote": id,
                    "folder": folder,
                    "isRead": is_read.unwrap(),
                    "flagged": flagged.unwrap(),
                    "categories": categories.unwrap(),
                });
                match m.get("inferenceClassification") {
                    None => {}
                    Some(Value::Null) => {
                        out["inferenceClassification"] = json!(crate::focused::FOCUSED);
                    }
                    Some(Value::String(s)) => {
                        let Some(tab) = crate::focused::normalize(s) else {
                            return Ok(
                                json!({"unsure":"Microsoft returned an invalid inbox classification."}),
                            );
                        };
                        out["inferenceClassification"] = json!(tab);
                    }
                    Some(_) => {
                        return Ok(
                            json!({"unsure":"Microsoft returned an invalid inbox classification."}),
                        );
                    }
                }
                Ok(out)
            }
            Err(e) => match e.downcast_ref::<Status>() {
                Some(s) if s.0 == 404 && s.1.eq_ignore_ascii_case("ErrorItemNotFound") => {
                    Ok(json!({"gone":true}))
                }
                Some(s) if s.0 == 410 && !s.1.eq_ignore_ascii_case("ErrorFolderNotFound") => {
                    Ok(json!({"gone":true}))
                }
                Some(s) if s.0 == 404 || (matches!(s.0, 400 | 403) && !super::throttled(&s.1)) => {
                    Ok(json!({"unsure":e.to_string()}))
                }
                _ => Err(e),
            },
        }
    }
    /// Reports a message Bareed already moved as junk or not junk, with
    /// Graph's documented v1.0 `POST /me/messages/{id}/reportMessage`,
    /// asking Microsoft not to move it again. The report only helps
    /// Microsoft's filtering: the message is where the user put it either
    /// way, so a report Microsoft refuses (some mailboxes don't take them)
    /// fails nothing.
    fn report(&self, id: &str, action: &str) {
        if id.is_empty() || !matches!(action, "junk" | "notJunk") {
            return;
        }
        let body = json!({"IsMessageMoveRequested":false,"ReportAction":action});
        let _ = self.req(
            "POST",
            &format!("/me/messages/{}/reportMessage", quote(id)),
            &[],
            Some(&body),
        );
    }
    /// Replays up to `BATCH_LIMIT` (20) queued `classify` PATCHes in one
    /// Microsoft Graph JSON `$batch` call, honoring `Retry-After` on both outer
    /// and per-subrequest HTTP 429/503 responses within a total sleep budget
    /// (`MAX_BATCH_RETRY_BUDGET_SECS`). Always returns per-item outcomes so
    /// already-finalized successes are never discarded if a later retry or
    /// chunk fails.
    #[cfg(test)]
    pub(crate) fn apply_batch_with_budget(
        &self,
        items: &[(String, Value)],
        max_sleep: std::time::Duration,
    ) -> Vec<std::result::Result<String, String>> {
        self.apply_batch_outcomes_with_budget(items, max_sleep)
            .into_iter()
            .map(|r| match r {
                Ok(v) => Ok(val(&v, "/remote")),
                Err(e) => Err(e.to_string()),
            })
            .collect()
    }
    /// Like [`Self::apply_batch`], preserving typed [`Status`] errors so
    /// `queue_graph` classifies `refused`, `gone`, and `throttled` per item.
    pub fn apply_batch_outcomes(&self, items: &[(String, Value)]) -> Vec<Result<Value>> {
        self.apply_batch_outcomes_with_budget(
            items,
            std::time::Duration::from_secs(MAX_BATCH_RETRY_BUDGET_SECS),
        )
    }
    fn apply_batch_outcomes_with_budget(
        &self,
        items: &[(String, Value)],
        max_sleep: std::time::Duration,
    ) -> Vec<Result<Value>> {
        if items.is_empty() {
            return vec![];
        }
        let mut results: Vec<Option<Result<Value>>> = Vec::with_capacity(items.len());
        results.resize_with(items.len(), || None);
        let mut sleep_budget = max_sleep;
        for (chunk_start, chunk) in items.chunks(BATCH_LIMIT).enumerate() {
            let offset = chunk_start * BATCH_LIMIT;
            let mut pending: Vec<(usize, String, &'static str)> = vec![];
            for (local_i, (remote, action)) in chunk.iter().enumerate() {
                let idx = offset + local_i;
                if val(action, "/type") != "classify" {
                    results[idx] = Some(self.apply(remote, action));
                    continue;
                }
                let Some(tab) = crate::focused::normalize(&val(action, "/value")) else {
                    results[idx] = Some(Err("Unknown inbox tab.".into()));
                    continue;
                };
                pending.push((idx, remote.clone(), tab));
            }
            let mut attempt = 0;
            while !pending.is_empty() {
                let requests: Vec<Value> = pending
                    .iter()
                    .enumerate()
                    .map(|(req_id, (_, remote, tab))| {
                        json!({
                            "id": req_id.to_string(),
                            "method": "PATCH",
                            "url": format!("/me/messages/{}", quote(remote)),
                            "headers": {"Content-Type": "application/json"},
                            "body": {"inferenceClassification": tab}
                        })
                    })
                    .collect();
                let answer = match self.req_with_budget(
                    "POST",
                    "/$batch",
                    &[],
                    Some(&json!({"requests": requests})),
                    Some(&mut sleep_budget),
                ) {
                    Ok(v) => v,
                    Err(e) => {
                        // Only per-subrequest statuses inside a 200 `$batch` response may
                        // produce per-message Refused or Gone; an outer error keeps auth (401)
                        // and throttle handling (429/503 or throttled 400/403) and is otherwise retryable.
                        let outer_status = e.downcast_ref::<Status>().and_then(|s| {
                            let keep = matches!(s.0, 401 | 429 | 503)
                                || (matches!(s.0, 400 | 403) && super::throttled(&s.1));
                            keep.then(|| (s.0, s.1.clone()))
                        });
                        let msg = e.to_string();
                        for (idx, _, _) in pending {
                            results[idx] = Some(match &outer_status {
                                Some((code, tag)) => Err(Box::new(Status(*code, tag.clone()))),
                                None => Err(msg.clone().into()),
                            });
                        }
                        break;
                    }
                };
                let Some(responses) = answer["responses"].as_array() else {
                    let msg = "Microsoft returned an incomplete batch response.".to_owned();
                    for (idx, _, _) in pending {
                        results[idx] = Some(Err(msg.clone().into()));
                    }
                    break;
                };
                let mut by_id: std::collections::HashMap<usize, &Value> = Default::default();
                for resp in responses {
                    if let Some(id) = resp["id"].as_str().and_then(|s| s.parse::<usize>().ok()) {
                        by_id.insert(id, resp);
                    }
                }
                let mut throttled: Vec<(usize, String, &'static str, u16, String)> = vec![];
                let mut wait = std::time::Duration::ZERO;
                for (req_id, (idx, remote, tab)) in pending.into_iter().enumerate() {
                    let Some(resp) = by_id.get(&req_id).copied() else {
                        results[idx] = Some(Err("Microsoft omitted a batch item response.".into()));
                        continue;
                    };
                    let status = resp["status"].as_u64().unwrap_or(0) as u16;
                    if (200..300).contains(&status) {
                        results[idx] = Some(Ok(json!({"remote": remote})));
                    } else if (status == 429 || status == 503) && attempt < MAX_THROTTLE_RETRIES {
                        let header = batch_header(resp, "retry-after");
                        wait = wait.max(parse_retry_after(header.as_deref(), attempt));
                        let code = val(&resp["body"], "/error/code");
                        throttled.push((idx, remote, tab, status, code));
                    } else {
                        let code = val(&resp["body"], "/error/code");
                        results[idx] = Some(Err(Box::new(Status(status, code))));
                    }
                }
                if !throttled.is_empty() {
                    if wait <= sleep_budget {
                        sleep_budget -= wait;
                        if !wait.is_zero() {
                            std::thread::sleep(wait);
                        }
                        attempt += 1;
                        pending = throttled
                            .into_iter()
                            .map(|(idx, remote, tab, _, _)| (idx, remote, tab))
                            .collect();
                    } else {
                        for (idx, _, _, status, code) in throttled {
                            results[idx] = Some(Err(Box::new(Status(status, code))));
                        }
                        pending = vec![];
                    }
                } else {
                    pending = vec![];
                }
            }
        }
        results
            .into_iter()
            .map(|r| r.unwrap_or_else(|| Err("Missing batch result.".into())))
            .collect()
    }
    /// Downloads the files of one message. Graph lists a message's
    /// attachments with their sizes first; each file within the size limits
    /// is then fetched on its own, so an oversized file is never transferred.
    /// One message brings at most MESSAGE_DOWNLOAD_LIMIT; files past it are
    /// skipped with a note, like attached Outlook items and cloud links.
    /// Listed sizes are only claims: each answer is read no further than its
    /// file's base64 and some JSON, within what the message has left, and
    /// every byte that came in counts against the message, kept or not.
    pub fn attachments(&self, remote: &str) -> Result<Value> {
        self.attachments_within(
            remote,
            crate::attachments::MESSAGE_DOWNLOAD_LIMIT,
            JSON_ALLOWANCE,
        )
    }
    /// [`Self::attachments`] with the per-message limit and the JSON room
    /// for each file given, so tests can reach them with small files.
    pub(super) fn attachments_within(
        &self,
        remote: &str,
        per_message: u64,
        allowance: u64,
    ) -> Result<Value> {
        self.download_files(remote, per_message, allowance, false)
    }
    pub fn inline_pictures(&self, remote: &str) -> Result<Value> {
        self.download_files(remote, 24 << 20, JSON_ALLOWANCE, true)
    }
    /// The signed-in account's own organization: its tenant id and verified
    /// domains. `User.Read` covers exactly these fields for a work or school
    /// account; personal accounts have no organization to read.
    pub fn organization(&self) -> Result<Value> {
        let found = self.req(
            "GET",
            "/organization",
            &[("$select", "id,verifiedDomains")],
            None,
        )?;
        let org = &found["value"][0];
        let id = org["id"]
            .as_str()
            .ok_or("Organization has no id")?
            .to_ascii_lowercase();
        let domains: Vec<String> = org["verifiedDomains"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|d| d["name"].as_str())
            .map(|name| name.trim().to_ascii_lowercase())
            .filter(|name| !name.is_empty() && name.len() <= 255)
            .collect();
        if domains.is_empty() || domains.len() > crate::pictures::MAX_TENANT_DOMAINS {
            return Err("Organization domains are unavailable".into());
        }
        Ok(json!({"id": id, "domains": domains}))
    }
    /// Fetches bounded picture-policy evidence (transport headers `String 0x007D`,
    /// MAPI SCL `Integer 0x4076`, and `internetMessageHeaders`) for one message on demand.
    /// Falls back to `internetMessageHeaders` alone if the server rejects `$expand`.
    fn header_properties(&self, remote: &str, expand: &str) -> Result<Value> {
        let path = format!("/me/messages/{}", quote(remote));
        let select = ("$select", "id,internetMessageHeaders");
        match self.req("GET", &path, &[select, ("$expand", expand)], None) {
            Err(e) if status_of(e.as_ref()) == Some(400) => self.req("GET", &path, &[select], None),
            result => result,
        }
    }

    pub fn policy_headers(&self, remote: &str) -> Result<Value> {
        let msg = self.header_properties(remote, "singleValueExtendedProperties($filter=id eq 'String 0x007D' or id eq 'Integer 0x4076')")?;
        let mut patch = json!({});
        let headers = msg["internetMessageHeaders"]
            .as_array()
            .into_iter()
            .flatten();
        if let Some(rights) = super::rights::from_headers(
            headers.filter_map(|h| Some((h["name"].as_str()?, h["value"].as_str()?))),
        ) {
            patch["rights"] = rights;
        }
        if !extract_policy_headers(&msg, &mut patch) {
            // Graph returned HTTP 200 with no policy headers (e.g. intra-tenant/draft);
            // cache the negative result so opening this message does not re-fetch every time.
            crate::pictures::apply_policy_headers(&mut patch, std::iter::empty());
        }
        Ok(patch)
    }
    fn download_files(
        &self,
        remote: &str,
        per_message: u64,
        allowance: u64,
        inline: bool,
    ) -> Result<Value> {
        use crate::attachments::{decoded_size, size_label, DOWNLOAD_LIMIT};
        let encoded = |size: u64| size.div_ceil(3) * 4;
        let limit = if inline {
            crate::pictures::BYTES as u64
        } else {
            DOWNLOAD_LIMIT
        };
        let listed_limit = if inline {
            encoded(limit) + allowance
        } else {
            limit
        };
        // What all of one message's answers may add up to on the wire.
        let budget = encoded(per_message) + 16 * allowance;
        let mut spent = 0u64;
        let base = format!("/me/messages/{}/attachments", quote(remote));
        let mut listed = vec![];
        self.pages(
            &base,
            &[("$select", "id,name,contentType,size,isInline")],
            |a| {
                listed.push(a);
                Ok(())
            },
        )?;
        let mut files = vec![];
        let mut skipped = vec![];
        let mut total = 0u64;
        let started = std::time::Instant::now();
        for a in listed {
            if inline {
                if files.len() >= 16 || started.elapsed().as_secs() >= 15 {
                    break;
                }
                if a["isInline"] != true {
                    continue;
                }
            }
            // Shown in messages only; files on disk get crate::attachments::safe_name.
            let raw_name: String = val(&a, "/name")
                .chars()
                .filter(|&c| !c.is_control() && !crate::bidi::is_bidi_control(c))
                .take(120)
                .collect();
            let name = crate::bidi::isolate_auto(&raw_name);
            let size = a["size"].as_u64();
            match val(&a, "/@odata.type").as_str() {
                "#microsoft.graph.fileAttachment" => {}
                "#microsoft.graph.itemAttachment" => {
                    skipped.push(crate::i18n::tr1(
                        "{} is an attached Outlook item. Open it in Outlook on the web.",
                        &name,
                    ));
                    continue;
                }
                "#microsoft.graph.referenceAttachment" => {
                    skipped.push(crate::i18n::tr1(
                        "{} is a link to a file in the cloud, not a copy.",
                        &name,
                    ));
                    continue;
                }
                _ => {
                    skipped.push(crate::i18n::tr1(
                        "{} is a kind of attachment Bareed can't download.",
                        &name,
                    ));
                    continue;
                }
            }
            let Some(size) = size else {
                skipped.push(crate::i18n::tr1(
                    "{} didn't come with its size, so Bareed didn't download it.",
                    &name,
                ));
                continue;
            };
            if size > listed_limit {
                skipped.push(crate::i18n::tr_fmt(
                    "{} ({}) is larger than the {} Bareed downloads.",
                    &[&name, &size_label(size), &size_label(limit)],
                ));
                continue;
            }
            if !inline && total + size > per_message {
                skipped.push(crate::i18n::tr_fmt(
                    "{} ({}) would take this message past the {} Bareed downloads per message.",
                    &[&name, &size_label(size), &size_label(per_message)],
                ));
                continue;
            }
            let past_message = || {
                crate::i18n::tr2(
                    "{} would take this message past the {} Bareed downloads per message.",
                    &name,
                    &size_label(per_message),
                )
            };
            let left = budget.saturating_sub(spent);
            let cap = encoded(size.min(limit)) + allowance;
            if cap > left {
                skipped.push(past_message());
                continue;
            }
            let (file, read) =
                self.get_capped(&format!("{base}/{}", quote(&val(&a, "/id"))), cap)?;
            spent += read;
            let Some(mut file) = file else {
                skipped.push(crate::i18n::tr1(
                    "{} is larger than Microsoft said, so Bareed didn't keep it.",
                    &name,
                ));
                continue;
            };
            // Taken, not copied: a file can be tens of megabytes.
            let Some(Value::String(bytes)) =
                file.as_object_mut().and_then(|f| f.remove("contentBytes"))
            else {
                return Err(crate::i18n::tr1(
                    "Microsoft didn't return the contents of {}. Try again.",
                    &name,
                )
                .into());
            };
            // The listed size counts the whole attachment record; check the file itself too.
            let actual = decoded_size(bytes.trim());
            if actual > limit {
                skipped.push(crate::i18n::tr2(
                    "{} is larger than the {} Bareed downloads.",
                    &name,
                    &size_label(limit),
                ));
                continue;
            }
            // Graph may count the base64 and metadata in its listing.
            let charge = if inline { actual } else { actual.max(size) };
            if total + charge > per_message {
                skipped.push(past_message());
                continue;
            }
            total += charge;
            let mut entry = json!({"name":val(&file, "/name"),
                "contentType":crate::attachments::content_type_or(&val(&file, "/contentType"), &raw_name),
                "contentBytes":bytes,"isInline":file["isInline"] == true || a["isInline"] == true});
            if file["contentId"].is_string() {
                entry["contentId"] = file["contentId"].take();
            }
            files.push(entry);
        }
        Ok(json!({"attachments":files,"skipped":skipped}))
    }
    /// Sends a draft. Errors that might hide a delivered message are Uncertain.
    /// A message whose whole request (files in base64 included) fits well
    /// within what one Graph request may carry goes in one request; larger
    /// ones go through a server draft, with each file too large for one
    /// request in an upload session.
    #[cfg(test)]
    pub fn send(&self, draft: &Value) -> Result<()> {
        self.send_with(draft, &mut |_| Ok(()))
    }
    /// `step` hears how far the send has come; if it fails, nothing is sent.
    pub fn send_with(&self, draft: &Value, step: &mut dyn FnMut(Step) -> Result<()>) -> Result<()> {
        if super::protection::requested(draft) {
            return Err(
                crate::i18n::tr("Protected mail requires a verified MIME envelope.").into(),
            );
        }
        let mut cleared = std::collections::HashSet::new();
        self.remove_leftovers(draft, &mut cleared, step)?;
        self.send_once(draft, step)?;
        // Those that wouldn't go before the send get one more try.
        let _ = self.remove_leftovers(draft, &mut cleared, &mut |_| Ok(()));
        Ok(())
    }
    /// Removes the drafts earlier attempts left on the server because the
    /// connection dropped before they could, including drafts created before a
    /// cut-off whose response was lost (found via their hidden marker). One
    /// that has been sent since, or is gone, is left alone.
    fn remove_leftovers(
        &self,
        draft: &Value,
        cleared: &mut std::collections::HashSet<String>,
        step: &mut dyn FnMut(Step) -> Result<()>,
    ) -> Result<()> {
        // Each lies in the mailbox it was made in, whoever sends the message now.
        let whole = Self {
            scope: None,
            ..self.clone()
        };
        for id in draft["serverDrafts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !cleared.insert(format!("id:{id}")) {
                continue;
            }
            let Ok(home) = whole.for_id(id) else { continue };
            let path = format!("/me/messages/{}", quote(id));
            let gone = match home.req("GET", &path, &[("$select", "isDraft")], None) {
                Ok(m) if m["isDraft"] == true => match home.req("DELETE", &path, &[], None) {
                    Ok(_) => true,
                    Err(e) => missing_item(e.as_ref()),
                },
                Ok(_) => true,
                // Offline: the send would fail the same way.
                Err(e) if super::unreachable(e.as_ref()) => {
                    cleared.remove(&format!("id:{id}"));
                    return Err(e);
                }
                Err(e) => missing_item(e.as_ref()),
            };
            if gone {
                step(Step::Removed(id))?;
            } else {
                cleared.remove(&format!("id:{id}"));
            }
        }
        for tag in draft["serverDraftTags"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
        {
            if !cleared.insert(format!("tag:{tag}")) {
                continue;
            }
            let step_tag = tag;
            let Ok(home) = whole.for_id(tag) else {
                continue;
            };
            let tag = crate::store::mailboxes::split(tag).map_or(tag, |(_, raw)| raw);
            if tag.is_empty() || !tag.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
                step(Step::TagRemoved(step_tag))?;
                continue;
            }
            let filter = format!(
                "singleValueExtendedProperties/Any(ep: ep/id eq '{BAREED_DRAFT_TAG_PROP}' and ep/value eq '{tag}')"
            );
            let listed = match home.req(
                "GET",
                "/me/mailFolders/drafts/messages",
                &[("$select", "id,isDraft"), ("$filter", &filter)],
                None,
            ) {
                Ok(v) => v,
                Err(e) if super::unreachable(e.as_ref()) => {
                    cleared.remove(&format!("tag:{step_tag}"));
                    return Err(e);
                }
                Err(e) if missing_item(e.as_ref()) => json!({"value":[]}),
                Err(_) => {
                    cleared.remove(&format!("tag:{step_tag}"));
                    continue;
                }
            };
            let mut all_gone = true;
            for m in listed["value"].as_array().into_iter().flatten() {
                if m["isDraft"] != true {
                    continue;
                }
                let id = val(m, "/id");
                if id.is_empty() {
                    continue;
                }
                let path = format!("/me/messages/{}", quote(&id));
                match home.req("DELETE", &path, &[], None) {
                    Ok(_) => {}
                    Err(e) if super::unreachable(e.as_ref()) => {
                        cleared.remove(&format!("tag:{step_tag}"));
                        return Err(e);
                    }
                    Err(e) if missing_item(e.as_ref()) => {}
                    Err(_) => all_gone = false,
                }
            }
            if all_gone {
                step(Step::TagRemoved(step_tag))?;
            } else {
                cleared.remove(&format!("tag:{step_tag}"));
            }
        }
        Ok(())
    }
    fn send_once(&self, draft: &Value, step: &mut dyn FnMut(Step) -> Result<()>) -> Result<()> {
        let files_owned: Vec<Value>;
        let files: &[Value] = if draft["plainTextOnly"] == true {
            files_owned = draft["attachments"]
                .as_array()
                .into_iter()
                .flatten()
                .filter(|f| crate::pictures::inline_id(f).is_none())
                .cloned()
                .collect();
            &files_owned
        } else {
            draft["attachments"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or(&[])
        };
        let ids =
            crate::pictures::references(&mime::outgoing(draft["html"].as_str().unwrap_or("")));
        let size = Self::inline_size(draft, files)?;
        if Self::names_its_parent(draft)? {
            let encoded = if size <= GRAPH_MESSAGE_LIMIT {
                Self::whole_mime(draft)?
            } else {
                String::new()
            };
            if check_protected_size(&encoded).is_ok() {
                return self.send_mime(&encoded, step);
            }
            tracing::info!(
                event = "graph.reply_as_draft",
                size,
                "A reply too large for one request names its message in a draft"
            );
            return self.send_large(draft, files, |_| Ok(()), step).map(drop);
        }
        if size >= INLINE_LIMIT {
            return self.send_large(draft, files, |_| Ok(()), step).map(drop);
        }
        self.send_inline(draft, &ids, step)
    }
    /// Whether this answers a message Microsoft can't answer from here, as it
    /// is in another mailbox. Sent whole, it carries its own `In-Reply-To`
    /// and `References`; one too large for that names them as `name_parent`
    /// does.
    fn names_its_parent(draft: &Value) -> Result<bool> {
        Ok(Self::reply_method(draft)?.is_none()
            && !val(draft, "/inReplyTo").trim().is_empty()
            && draft["mimeSender"].is_object()
            && !draft["sendAt"].is_number()
            // What only the JSON form carries, or has its own form.
            && ["voting", "voteResponse", "receiptOriginal", "internetMessageHeaders", "rightsPolicy", "doNotForward", "microsoftProtection", "sensitivityLabel"].iter().all(|f| super::rights::unset(&draft[*f]))
            && val(draft, "/bareedAuto").trim().is_empty())
    }
    fn whole_mime(draft: &Value) -> Result<String> {
        use base64::Engine;
        let sender = &draft["mimeSender"];
        let identity = mime::Identity {
            name: val(sender, "/name"),
            reply_to: val(sender, "/replyTo"),
        };
        let bytes = mime::build_for_graph(&identity, &val(sender, "/address"), draft)?;
        Ok(base64::engine::general_purpose::STANDARD.encode(bytes))
    }
    /// The size of the one-request form of a message, as sent: counted
    /// without copying the files.
    fn inline_size(draft: &Value, files: &[Value]) -> Result<u64> {
        let mut size = json_size(&json!({"message":Self::message(draft)?}));
        for a in files {
            let shell = Self::file_shell(a, None);
            size += json_size(&shell) + json_size(&a["contentBytes"]) + 2;
        }
        // Room for the attachments array itself.
        Ok(size + 64)
    }
    /// Has a new message name the one it answers. Graph takes no standard
    /// header in `internetMessageHeaders`, but Exchange writes these
    /// properties as `In-Reply-To` and `References`. A reply Microsoft makes
    /// itself has them already.
    fn name_parent(draft: &Value, msg: &mut Value) -> Result<()> {
        if Self::reply_method(draft)?.is_some() {
            return Ok(());
        }
        let (parents, references) =
            mime::thread_ids(&val(draft, "/inReplyTo"), &val(draft, "/references"));
        if parents.is_empty() {
            return Ok(());
        }
        let header = |ids: Vec<String>| {
            ids.iter()
                .map(|id| format!("<{id}>"))
                .collect::<Vec<_>>()
                .join(" ")
        };
        let named = [
            json!({"id":"String 0x1042","value":header(parents)}),
            json!({"id":"String 0x1039","value":header(references)}),
        ];
        match msg["singleValueExtendedProperties"].as_array_mut() {
            Some(list) => list.extend(named),
            None => msg["singleValueExtendedProperties"] = json!(named),
        }
        Ok(())
    }
    pub(crate) fn message(draft: &Value) -> Result<Value> {
        let mut msg = json!({"subject":val(draft, "/subject"),"body":{"contentType":"Text","content":val(draft, "/body")}});
        if draft["plainTextOnly"] != true && !val(draft, "/html").is_empty() {
            msg["body"] =
                json!({"contentType":"HTML","content":mime::outgoing(&val(draft, "/html"))});
        }
        for field in ["to", "cc", "bcc"] {
            msg[format!("{field}Recipients")] =
                mime::graph_recipients(&val(draft, &format!("/{field}")))?;
        }
        // Microsoft sends under the mailbox's own display name; a Reply-To
        // set in the account settings goes with every message.
        let reply_to = val(draft, "/senderReplyTo");
        if !reply_to.trim().is_empty() {
            msg["replyTo"] = mime::graph_recipients(&reply_to)?;
        }
        if let Some(at) = draft["sendAt"].as_i64() {
            let time = chrono::DateTime::from_timestamp(at, 0).ok_or("Invalid scheduled time")?;
            msg["singleValueExtendedProperties"] = json!([{"id":"SystemTime 0x3FEF","value":time.to_rfc3339_opts(chrono::SecondsFormat::Secs,true)}]);
        }
        super::delivery::graph(draft, &mut msg);
        votes::apply(draft, &mut msg)?;
        Self::name_parent(draft, &mut msg)?;
        // Microsoft Graph rejects standard headers such as `Auto-Submitted` in
        // `internetMessageHeaders` (only custom `X-*` headers are accepted).
        // Stamp both Bareed's loop marker and Exchange's `X-Auto-Response-Suppress: All`,
        // appending to any headers already present on `draft` or `msg` instead of replacing.
        let mut extra_headers: Vec<Value> = draft["internetMessageHeaders"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        if let Some(existing) = msg["internetMessageHeaders"].as_array() {
            for h in existing {
                extra_headers.push(h.clone());
            }
        }
        let bareed_auto = val(draft, "/bareedAuto");
        if !bareed_auto.trim().is_empty() && !bareed_auto.contains(['\r', '\n']) {
            let push_unique = |list: &mut Vec<Value>, name: &str, value: &str| {
                if !list.iter().any(|h| {
                    h["name"]
                        .as_str()
                        .is_some_and(|n| n.eq_ignore_ascii_case(name))
                }) {
                    list.push(json!({"name": name, "value": value}));
                }
            };
            push_unique(
                &mut extra_headers,
                crate::rules::BAREED_AUTO_HEADER,
                bareed_auto.trim(),
            );
            push_unique(&mut extra_headers, "X-Auto-Response-Suppress", "All");
        }
        if !extra_headers.is_empty() {
            msg["internetMessageHeaders"] = json!(extra_headers);
        }
        Ok(msg)
    }
    pub fn schedule(
        &self,
        draft: &Value,
        prepared: impl FnOnce(&str) -> Result<()>,
        step: &mut dyn FnMut(Step) -> Result<()>,
    ) -> Result<String> {
        if super::protection::requested(draft) {
            return Err(crate::i18n::tr(
                "Send protected Microsoft mail now. Server scheduling is unavailable.",
            )
            .into());
        }
        let mut cleared = std::collections::HashSet::new();
        self.remove_leftovers(draft, &mut cleared, step)?;
        let id = self.send_large(
            draft,
            draft["attachments"]
                .as_array()
                .map(Vec::as_slice)
                .unwrap_or_default(),
            prepared,
            step,
        )?;
        let _ = self.remove_leftovers(draft, &mut cleared, &mut |_| Ok(()));
        Ok(id)
    }
    pub fn schedule_state(&self, id: &str) -> Result<&'static str> {
        let msg = match self.req(
            "GET",
            &format!("/me/messages/{}", quote(id)),
            &[("$select", "parentFolderId,isDraft")],
            None,
        ) {
            Ok(m) => m,
            Err(e) if missing_item(e.as_ref()) => return self.sent_or_missing(id),
            Err(e) => return Err(e),
        };
        let parent = val(&msg, "/parentFolderId");
        if !parent.is_empty() {
            for (folder, state) in [
                ("outbox", "pending"),
                ("sentitems", "sent"),
                ("deleteditems", "deleted"),
            ] {
                let f = match self.req(
                    "GET",
                    &format!("/me/mailFolders/{folder}"),
                    &[("$select", "id")],
                    None,
                ) {
                    Err(e) if status_of(e.as_ref()) == Some(404) => continue,
                    other => other?,
                };
                if val(&f, "/id") == parent && (state != "sent" || msg["isDraft"] == false) {
                    return Ok(state);
                }
            }
        }
        Ok("unknown")
    }
    // A missing Outbox item may have moved during submission. Check Sent
    // with the same immutable ID before releasing the local copy.
    fn sent_or_missing(&self, id: &str) -> Result<&'static str> {
        match self.req(
            "GET",
            &format!("/me/mailFolders/sentitems/messages/{}", quote(id)),
            &[("$select", "id,isDraft")],
            None,
        ) {
            Ok(msg) if msg["id"] == id && msg["isDraft"] == false => Ok("sent"),
            Err(e) if missing_item(e.as_ref()) => Ok("missing"),
            Err(e) => Err(e),
            _ => Err("Could not verify delivery in Sent Items.".into()),
        }
    }
    pub fn cancel_schedule(&self, id: &str, deadline: i64) -> Result<&'static str> {
        const UNKNOWN: &str = "Could not cancel delivery. Check Outlook before trying again.";
        match self.schedule_state(id)? {
            state @ ("sent" | "missing") => return Ok(state),
            "deleted" => return self.sent_or_missing(id),
            "pending" => (),
            _ => return Err(UNKNOWN.into()),
        }
        // Token refresh and the folder lookups can consume the margin.
        if chrono::Utc::now().timestamp() >= deadline {
            return Err(crate::timed::TOO_CLOSE.into());
        }
        let deleted = self.req(
            "DELETE",
            &format!("/me/mailFolders/outbox/messages/{}", quote(id)),
            &[],
            None,
        );
        match self.schedule_state(id)? {
            "deleted" | "missing" if deleted.is_ok() => Ok("cancelled"),
            "deleted" => self.sent_or_missing(id),
            state @ ("sent" | "missing") => Ok(state),
            _ => Err(UNKNOWN.into()),
        }
    }
    fn reply_method(draft: &Value) -> Result<Option<(String, String)>> {
        match draft["replyRemote"].as_str().filter(|r| !r.is_empty()) {
            Some(source) => {
                let method = val(draft, "/replyMethod");
                let method = if method.is_empty() {
                    "reply".to_owned()
                } else {
                    method
                };
                if !matches!(method.as_str(), "reply" | "replyAll") {
                    return Err("Invalid reply type.".into());
                }
                Ok(Some((source.to_owned(), method)))
            }
            None => Ok(None),
        }
    }
    /// Verifies the REAL serialized JSON payload size before sending a single
    /// request to Microsoft Graph (T8). Returns a plain-language non-`Uncertain`
    /// error telling the user what to shorten if over Graph's 4 MB request cap,
    /// leaving the local draft intact and never marking it sent.
    fn check_graph_payload_size(draft: &Value, payload: &Value) -> Result<()> {
        let serialized = serde_json::to_vec(payload)?;
        if (serialized.len() as u64) <= GRAPH_MESSAGE_LIMIT {
            return Ok(());
        }
        let has_quote = draft["quoted"] == true
            || !val(draft, "/quoteHtml").is_empty()
            || !val(draft, "/quoteText").is_empty();
        let html_len = val(draft, "/html").len();
        let body_len = val(draft, "/body").len();
        let heavy_formatting = html_len > body_len.saturating_add(512 * 1024);
        let msg = if has_quote && heavy_formatting {
            "This message is too large for Outlook/Microsoft 365 to send (over 4 MB). Shorten the message text, remove some formatting, or trim the quoted text and try again."
        } else if has_quote {
            "This message is too large for Outlook/Microsoft 365 to send (over 4 MB). Shorten the message text or trim the quoted text and try again."
        } else if heavy_formatting {
            "This message is too large for Outlook/Microsoft 365 to send (over 4 MB). Shorten the message text or remove some formatting and try again."
        } else {
            "This message is too large for Outlook/Microsoft 365 to send (over 4 MB). Shorten the message text and try again."
        };
        Err(msg.into())
    }

    /// Large files: save a draft on the server, upload each file into it,
    /// then send it. Until the final send nothing has been delivered, so
    /// earlier failures are plain errors and the server draft is removed.
    fn send_large(
        &self,
        draft: &Value,
        files: &[Value],
        prepared: impl FnOnce(&str) -> Result<()>,
        step: &mut dyn FnMut(Step) -> Result<()>,
    ) -> Result<String> {
        let mut msg = Self::message(draft)?;
        let tag = uuid::Uuid::new_v4().to_string();
        let tag_entry = json!({"id": BAREED_DRAFT_TAG_PROP, "value": tag});
        match msg["singleValueExtendedProperties"].as_array_mut() {
            Some(list) => list.push(tag_entry.clone()),
            None => msg["singleValueExtendedProperties"] = json!([tag_entry.clone()]),
        }
        // T8: check REAL serialized JSON size before creating any draft or sending any request!
        let reply = Self::reply_method(draft)?;
        let patch_reply = reply.is_some() && draft["sendAt"].is_number();
        if reply.is_some() && !patch_reply {
            Self::check_graph_payload_size(draft, &json!({"message": &msg}))?;
        } else {
            Self::check_graph_payload_size(draft, &msg)?;
        }
        // On record with the mailbox it is in, as the draft's ID will be.
        let known_tag = match &self.scope {
            Some(scope) => crate::store::mailboxes::qualify(&scope.mount, &tag),
            None => tag.clone(),
        };
        step(Step::Creating(&known_tag))?;
        let ids =
            crate::pictures::references(&mime::outgoing(draft["html"].as_str().unwrap_or("")));
        let ids = &ids;
        let created = match reply {
            Some((source, method)) => {
                let create = if method == "replyAll" {
                    "createReplyAll"
                } else {
                    "createReply"
                };
                let body = if patch_reply {
                    // Tag the reply draft at creation so a lost createReply response
                    // is still found and cleaned up on retry, then PATCH the full reply.
                    json!({"message": {"singleValueExtendedProperties": [tag_entry]}})
                } else {
                    json!({"message": msg})
                };
                self.req(
                    "POST",
                    &format!("/me/messages/{}/{create}", quote(&source)),
                    &[],
                    Some(&body),
                )?
            }
            None => self.req("POST", "/me/messages", &[], Some(&msg))?,
        };
        let id = val(&created, "/id");
        if id.is_empty() {
            return Err("Microsoft didn't create the draft for this message. Try again.".into());
        }
        let path = format!("/me/messages/{}", quote(&id));
        let upload = || -> Result<()> {
            step(Step::Created(&id, Some(&known_tag)))?;
            if patch_reply {
                self.req("PATCH", &path, &[], Some(&msg))?;
            }
            for file in files {
                self.upload(&path, file, ids)?;
            }
            prepared(&id)?;
            step(Step::Handover(&id))
        };
        if let Err(e) = upload() {
            // If this fails too, the draft stays on record and the next try removes it.
            if self.req("DELETE", &path, &[], None).is_ok() {
                let _ = step(Step::Removed(&id));
            }
            return Err(e);
        }
        // A clear refusal means nothing went out: the server draft goes too.
        // An uncertain result keeps the server draft and warns the user
        // to check Sent. Never retry an ambiguous submission automatically.
        const KEPT: &str =
            "If it isn't in Sent, the message is still in Drafts in Outlook on the web.";
        let mut discard = |e: Box<dyn std::error::Error>| -> Result<String> {
            if self.req("DELETE", &path, &[], None).is_err() {
                let _ = step(Step::Created(&id, None));
            }
            Err(e)
        };
        match self.call("POST", &format!("{path}/send"), &[], None)? {
            Ok(r) => match r.status().as_u16() {
                202 => Ok(id),
                s @ 200..=299 => Err(Box::new(Uncertain(format!(
                    "Microsoft returned an unexpected send status ({s}). Check Sent before resending. {KEPT}"
                )))),
                408 => Err(Box::new(Uncertain(format!(
                    "Delivery is uncertain. Check Sent before resending. {KEPT}"
                )))),
                s if s >= 500 => Err(Box::new(Uncertain(format!(
                    "Microsoft returned a server error. Check Sent before resending. {KEPT}"
                )))),
                _ => match Self::read(r) {
                    Ok(_) => Ok(id),
                    Err(e) => discard(e),
                },
            },
            Err(e) if net::never_sent(&e) => discard(e.into()),
            Err(_) => Err(Box::new(Uncertain(format!(
                "Delivery is uncertain. Check Sent before resending. {KEPT}"
            )))),
        }
    }
    fn with_cid(
        mut object: Value,
        file: &Value,
        ids: Option<&std::collections::HashSet<String>>,
    ) -> Value {
        if let Some(cid) = crate::pictures::inline_id(file)
            .filter(|id| ids.is_none_or(|set| set.contains(&id.to_ascii_lowercase())))
        {
            object["isInline"] = json!(true);
            object["contentId"] = json!(cid);
        }
        object
    }
    fn file_shell(file: &Value, ids: Option<&std::collections::HashSet<String>>) -> Value {
        Self::with_cid(
            json!({"@odata.type":"#microsoft.graph.fileAttachment","name":file["name"],
                "contentType":file["contentType"].as_str().unwrap_or("application/octet-stream"),
                "contentBytes":""}),
            file,
            ids,
        )
    }
    /// Adds one file to a server draft the way Microsoft documents it: a file
    /// under 3 MB in one POST (its base64 request stays under Graph's 4 MB
    /// limit), 3 MB or more through an upload session in chunks.
    fn upload(
        &self,
        message: &str,
        file: &Value,
        ids: &std::collections::HashSet<String>,
    ) -> Result<()> {
        let name = val(file, "/name");
        let kind =
            crate::attachments::content_type_or(&val(file, "/contentType"), &name).to_owned();
        let b64 = file["contentBytes"].as_str().unwrap_or("");
        let shell = json!({"@odata.type":"#microsoft.graph.fileAttachment","name":name,"contentType":kind,"contentBytes":""});
        if crate::attachments::decoded_size(b64) < INLINE_LIMIT {
            let mut request = Self::with_cid(shell, file, Some(ids));
            request["contentBytes"] = json!(b64);
            let r = self.call(
                "POST",
                &format!("{message}/attachments"),
                &[],
                Some(&request),
            )??;
            let status = r.status().as_u16();
            let added = Self::read(r)?;
            // Only 201 Created with the new attachment's id says the file is on the draft.
            if status != 201 || val(&added, "/id").is_empty() {
                return Err(format!("Microsoft didn't confirm that {name} was attached, so nothing was sent. Try again.").into());
            }
            return Ok(());
        }
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64.trim())
            .map_err(|_| "An attachment is damaged.")?;
        let session = self.req("POST", &format!("{message}/attachments/createUploadSession"), &[],
            Some(&json!({"AttachmentItem":Self::with_cid(json!({"attachmentType":"file","name":name,"size":bytes.len(),"contentType":kind}), file, Some(ids))})))?;
        let url = val(&session, "/uploadUrl");
        if url.is_empty() {
            return Err("Microsoft didn't start the upload. Try again.".into());
        }
        let total = bytes.len();
        let incomplete = || -> Box<dyn std::error::Error> {
            format!("Microsoft didn't confirm that all of {name} arrived, so nothing was sent. Try again.").into()
        };
        for (i, chunk) in bytes.chunks(UPLOAD_CHUNK).enumerate() {
            let start = i * UPLOAD_CHUNK;
            let end = start + chunk.len() - 1;
            // The upload URL carries its own authorization: the token is never sent there.
            let mut r = self
                .agent
                .put(&url)
                .header("Content-Range", &format!("bytes {start}-{end}/{total}"))
                .content_type("application/octet-stream")
                .send(chunk)?;
            let status = r.status().as_u16();
            let body = r
                .body_mut()
                .with_config()
                .limit(1 << 20)
                .read_to_vec()
                .unwrap_or_default();
            let reply = serde_json::from_slice::<Value>(&body).unwrap_or(Value::Null);
            if !(200..300).contains(&status) {
                return Err(Box::new(Status(status, val(&reply, "/error/code"))));
            }
            if end + 1 == total {
                // Only 201 Created says the whole file is in place.
                if status != 201 {
                    return Err(incomplete());
                }
            } else {
                // Each chunk before the last is answered with where the next one starts.
                let next = reply["nextExpectedRanges"][0]
                    .as_str()
                    .and_then(|r| r.split('-').next())
                    .and_then(|n| n.trim().parse::<usize>().ok());
                if status != 200 || next != Some(end + 1) {
                    return Err(incomplete());
                }
            }
        }
        Ok(())
    }
    fn send_inline(
        &self,
        draft: &Value,
        ids: &std::collections::HashSet<String>,
        step: &mut dyn FnMut(Step) -> Result<()>,
    ) -> Result<()> {
        let mut msg = Self::message(draft)?;
        msg["attachments"] = json!(draft["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|a| draft["plainTextOnly"] != true || crate::pictures::inline_id(a).is_none())
            .map(|a| {
                let mut file = Self::file_shell(a, Some(ids));
                file["contentBytes"] = a["contentBytes"].clone();
                file
            })
            .collect::<Vec<_>>());
        let payload = json!({"message":msg});
        // T8: verify real serialized sendMail / reply JSON fits within Graph's 4 MB cap before handover.
        Self::check_graph_payload_size(draft, &payload)?;
        let path = match Self::reply_method(draft)? {
            Some((source, method)) => format!("/me/messages/{}/{method}", quote(&source)),
            None => "/me/sendMail".into(),
        };
        // Graph JSON has no multipart/report representation. Send the same
        // disposition notification as SMTP through the MIME sendMail endpoint.
        let response = if draft["receiptOriginal"].is_string() {
            use base64::Engine;
            let bytes = mime::build(&val(draft, "/receiptSender"), draft)?;
            let encoded = base64::engine::general_purpose::STANDARD.encode(bytes);
            let url = self.url(&self.route("/me/sendMail", None)?.0)?;
            let request = self
                .agent
                .post(&url)
                .header("Authorization", &format!("Bearer {}", self.token))
                .content_type("text/plain");
            step(Step::Handover(""))?;
            request.send(encoded.as_bytes())
        } else {
            step(Step::Handover(""))?;
            self.call("POST", &path, &[], Some(&payload))?
        };
        Self::send_result(response)
    }

    pub(super) fn send_protected(
        &self,
        encoded: &str,
        step: &mut dyn FnMut(Step) -> Result<()>,
    ) -> Result<()> {
        check_protected_size(encoded)?;
        self.send_mime(encoded, step)
    }
    fn send_mime(&self, encoded: &str, step: &mut dyn FnMut(Step) -> Result<()>) -> Result<()> {
        let request = self
            .agent
            .post(self.url(&self.route("/me/sendMail", None)?.0)?)
            .header("Authorization", &format!("Bearer {}", self.token))
            .content_type("text/plain");
        step(Step::Handover(""))?;
        Self::send_result(request.send(encoded.as_bytes()))
    }

    fn send_result(response: std::result::Result<Response, ureq::Error>) -> Result<()> {
        match response {
            Ok(r) => match r.status().as_u16() {
                202 => Ok(()),
                s @ 200..=299 => Err(Box::new(Uncertain(format!(
                    "Microsoft returned an unexpected send status ({s}). Check Sent before resending."
                )))),
                // The server gave up waiting, but may have read the message.
                408 => Err(Box::new(Uncertain(
                    "Delivery is uncertain. Check Sent before resending.".into(),
                ))),
                s if s >= 500 => Err(Box::new(Uncertain(
                    "Microsoft returned a server error. Check Sent before resending.".into(),
                ))),
                _ => Self::read(r).map(|_| ()),
            },
            Err(e) if net::never_sent(&e) => Err(e.into()),
            Err(_) => Err(Box::new(Uncertain(
                "Delivery is uncertain. Check Sent before resending.".into(),
            ))),
        }
    }
    fn item_path(&self, kind: &str) -> Result<String> {
        Ok(match kind {
            "tasks" => {
                let mut default = None;
                self.pages("/me/todo/lists", &[], |l| {
                    if default.is_none() && l["wellknownListName"] == "defaultList" {
                        default = Some(val(&l, "/id"));
                    }
                    Ok(())
                })?;
                format!(
                    "/me/todo/lists/{}/tasks",
                    quote(&default.ok_or("Microsoft To Do has no default list.")?)
                )
            }
            "people" => "/me/contacts".into(),
            "calendar" => "/me/events".into(),
            _ => return Err("Unknown collection.".into()),
        })
    }
    pub fn list_organizer(&self, io: &mut Io, data: &Value) -> Result<()> {
        let kind = val(data, "/kind");
        let (start, end) = (val(data, "/start"), val(data, "/end"));
        let (path, query): (String, Vec<(&str, &str)>) = match kind.as_str() {
            "calendar" => return self.list_calendars(io, &start, &end, data),
            "people" => (
                self.item_path("people")?,
                vec![("$select", offline::CONTACT_FIELDS)],
            ),
            "tasks" => {
                // Project flags from mail, including non-Microsoft mailboxes.
                let mut known = true;
                self.pages("/me/todo/lists", &[], |list| {
                    if list["wellknownListName"] == "flaggedEmails" {
                        return Ok(());
                    }
                    let path = format!("/me/todo/lists/{}/tasks", quote(&val(&list, "/id")));
                    self.tasks_with_steps(
                        &path,
                        &[(
                            "$select",
                            "id,title,status,dueDateTime,reminderDateTime,isReminderOn,importance,body,categories,recurrence",
                        )],
                        "",
                        &mut known,
                        |mut task| {
                            match task.pointer("/recurrence/pattern/type").and_then(Value::as_str) {
                                Some("daily") => task["repeat"] = json!("Daily"),
                                Some("weekly") => task["repeat"] = json!("Weekly"),
                                _ => {}
                            }
                            task["listId"] = list["id"].clone();
                            task["listName"] = list["displayName"].clone();
                            io.emit(&json!({"item":task}))
                        },
                    )
                })?;
                return io.emit(&json!({"ok":true}));
            }
            _ => return Err("Unknown collection.".into()),
        };
        self.pages(&path, &query, |item| io.emit(&json!({"item":item})))?;
        io.emit(&json!({"ok":true}))
    }
    /// Lists the user's calendars, then each one's events in the window.
    /// calendarView expands recurring series into the occurrences a month
    /// grid shows. Every event is stamped with its calendar's ID, name and
    /// colour, so edits go back to the calendar that holds it.
    ///
    /// Each calendar is read on its own: one that fails (no access, gone,
    /// a passing outage) is reported with `calendarFailed` and the rest still
    /// refresh. `calendarDone` marks a calendar read in full, the only kind
    /// whose missing events may be pruned.
    ///
    /// The calendars other people share, `mounted`, come after the user's own.
    fn list_calendars(&self, io: &mut Io, start: &str, end: &str, data: &Value) -> Result<()> {
        let started = std::time::Instant::now();
        let mut calendars = vec![];
        self.pages("/me/calendars", &[("$select", CALENDAR_FIELDS)], |c| {
            calendars.push(c);
            Ok(())
        })?;
        if calendars.iter().any(|c| val(c, "/id").is_empty()) {
            return Err("Microsoft returned a calendar without an ID.".into());
        }
        let mut unread = std::collections::HashMap::new();
        for (record, failed) in self.mounted_calendars(&data["config"], &data["mounted"])? {
            if let Some(failed) = failed {
                unread.insert(val(&record, "/id"), failed);
            }
            calendars.push(record);
        }
        let mounted = calendars
            .iter()
            .filter(|c| crate::calendar::shared::is_shared(&val(c, "/id")))
            .count();
        let (mut events, mut failures) = (0usize, unread.len());
        io.emit(&json!({"calendars":calendars}))?;
        for c in &calendars {
            let id = val(c, "/id");
            if let Some(e) = unread.remove(&id) {
                let revoked = delegated::access_lost(&id, e.as_ref());
                let e = delegated::explained::<()>(&id, Err(e)).unwrap_err();
                io.emit(&json!({"calendarFailed":id,"name":c["name"],"reason":e.to_string(),"revoked":revoked}))?;
                continue;
            }
            let color = crate::calendar::color(&val(c, "/color"), &val(c, "/hexColor"))
                .map(crate::calendar::hex);
            let query = [
                ("$select", EVENT_FIELDS),
                ("startDateTime", start),
                ("endDateTime", end),
                ("$top", "200"),
            ];
            // Only a failed request is this calendar's problem; a broken
            // pipe to the desktop process ends the whole job.
            let mut written = Ok(());
            let open = crate::calendar::shared::shows_private(c);
            let read = self.pages(
                &format!("{}/calendarView", delegated::root(&id)),
                &query,
                |mut item| {
                    item["calendarId"] = json!(id);
                    item["calendarName"] = c["name"].clone();
                    item["calendarColor"] = json!(color.clone().unwrap_or_default());
                    if !open {
                        crate::calendar::shared::conceal(&mut item);
                    }
                    events += 1;
                    written = io.emit(&json!({"item":item}));
                    written
                        .as_ref()
                        .map(|_| ())
                        .map_err(|e| e.to_string().into())
                },
            );
            written?;
            match delegated::explained(&id, read) {
                Ok(()) => io.emit(&json!({"calendarDone":id}))?,
                Err(e) => {
                    failures += 1;
                    let revoked = delegated::access_lost(&id, e.as_ref());
                    io.emit(&json!({"calendarFailed":id,"name":c["name"],"reason":e.to_string(),"revoked":revoked}))?
                }
            }
        }
        tracing::info!(
            event = "calendar.sync",
            provider = "graph",
            calendars = calendars.len(),
            mounted,
            events,
            failures,
            elapsed_ms = started.elapsed().as_millis() as u64
        );
        io.emit(&json!({"ok":true}))
    }
    /// Answers a meeting invitation: accept, tentativelyAccept or decline,
    /// with an optional comment, telling the organizer only if asked to. An
    /// invitation message is answered through the event it carries.
    pub fn respond(&self, data: &Value) -> Result<Value> {
        let response = val(data, "/response");
        if !matches!(
            response.as_str(),
            "accept" | "tentativelyAccept" | "decline"
        ) {
            return Err("Unknown meeting response.".into());
        }
        let mut event = val(data, "/event");
        if event.is_empty() {
            let message = val(data, "/message");
            if message.is_empty() {
                return Err("Select a meeting first.".into());
            }
            // Checked again here: only a meeting request is answered.
            let meeting = self.meeting(&message)?;
            if meeting["invitation"] != true {
                return Err("This message has no meeting Bareed can answer.".into());
            }
            event = val(&meeting, "/event");
        }
        let mut body = json!({"sendResponse":data["sendResponse"] != false});
        let comment = val(data, "/comment");
        if !comment.trim().is_empty() {
            body["comment"] = json!(comment);
        }
        if data["proposed"].is_object() {
            if response == "accept" {
                return Err("Unknown meeting response.".into());
            }
            let at = |field: &str| -> Result<Value> {
                let time = chrono::DateTime::parse_from_rfc3339(&val(data, field))?
                    .with_timezone(&chrono::Utc);
                Ok(
                    json!({"dateTime":time.format("%Y-%m-%dT%H:%M:%S").to_string(),"timeZone":"UTC"}),
                )
            };
            body["proposedNewTime"] =
                json!({"start":at("/proposed/start")?,"end":at("/proposed/end")?});
            body["sendResponse"] = json!(true);
        }
        let calendar = val(data, "/calendar");
        let mailbox = if crate::calendar::shared::is_shared(&calendar) {
            delegated::root(&calendar)
        } else {
            "/me".into()
        };
        let answered = self.req(
            "POST",
            &format!("{mailbox}/events/{}/{response}", quote(&event)),
            &[],
            Some(&body),
        );
        delegated::explained(&calendar, answered)?;
        Ok(json!({"ok":true,"event":event}))
    }
    /// Whether a message is a meeting request the user can answer, as
    /// Microsoft types it: an eventMessageRequest (meetingMessageType
    /// meetingRequest) that carries its event. Returns `invitation` and the
    /// event's ID.
    pub fn meeting(&self, message: &str) -> Result<Value> {
        let m = self.req(
            "GET",
            &format!("/me/messages/{}", quote(message)),
            &[("$expand", "microsoft.graph.eventMessage/event($select=id,start,end,isAllDay,location,organizer,allowNewTimeProposals)")],
            None,
        )?;
        let mut details = json!({});
        for field in [
            "start",
            "end",
            "isAllDay",
            "location",
            "organizer",
            "allowNewTimeProposals",
        ] {
            if !m["event"][field].is_null() {
                details[field] = m["event"][field].clone();
            }
        }
        Ok(
            json!({"invitation":is_meeting_request(&m),"event":val(&m, "/event/id"),"details":details}),
        )
    }
    pub fn calendar_source(&self, data: &Value) -> Result<Value> {
        let id = val(data, "/id");
        let path = format!("/me/calendars/{}", quote(&id));
        match data["action"].as_str() {
            Some("create") => self.req("POST", "/me/calendars", &[], Some(&data["properties"])),
            Some("remove") if !id.is_empty() => {
                self.req("DELETE", &path, &[], None)?;
                Ok(json!({"ok":true}))
            }
            Some("update") if !id.is_empty() => {
                self.req("PATCH", &path, &[], Some(&data["properties"]))?;
                Ok(json!({"ok":true}))
            }
            _ => Err(crate::i18n::tr("That calendar is no longer available.").into()),
        }
    }
    pub fn organizer(&self, data: &Value) -> Result<Value> {
        let calendar = val(data, "/calendar");
        if data["kind"] != "calendar" || !crate::calendar::shared::is_shared(&calendar) {
            return self.organize(data);
        }
        let started = std::time::Instant::now();
        let result = self.organize(data);
        tracing::info!(
            event = "calendar.shared.write",
            provider = "graph",
            remove = data["remove"] == true,
            status = result
                .as_ref()
                .err()
                .and_then(|e| status_of(e.as_ref()))
                .unwrap_or(if result.is_ok() { 200 } else { 0 }),
            elapsed_ms = started.elapsed().as_millis() as u64
        );
        delegated::explained(&calendar, result)
    }
    fn organize(&self, data: &Value) -> Result<Value> {
        if Self::writes_steps(data) {
            return self.task_with_steps(data);
        }
        let kind = val(data, "/kind");
        let mut calendar = val(data, "/calendar");
        let id = val(data, "/id");
        // A new event with no calendar named goes to the default calendar,
        // named by ID so Bareed knows which calendar holds it. If Microsoft
        // won't say which that is, nothing is created: an event stored without
        // its calendar would ignore that calendar being switched off.
        if kind == "calendar" && calendar.is_empty() && id.is_empty() && data["remove"] != true {
            calendar = match self.req("GET", "/me/calendar", &[("$select", "id")], None) {
                Ok(c) => val(&c, "/id"),
                Err(e) if status_of(e.as_ref()) == Some(401) || super::unreachable(e.as_ref()) => {
                    return Err(e)
                }
                Err(_) => String::new(),
            };
            if calendar.is_empty() {
                return Err(NO_DEFAULT_CALENDAR.into());
            }
        }
        let mut list = val(data, "/listId");
        let name = val(data, "/listName");
        if kind == "tasks" && id.is_empty() && !name.is_empty() {
            self.pages("/me/todo/lists", &[], |l| {
                if l["wellknownListName"] != "flaggedEmails" && l["displayName"] == name {
                    list = val(&l, "/id");
                }
                Ok(())
            })?;
            if list.is_empty() {
                let created = self.req(
                    "POST",
                    "/me/todo/lists",
                    &[],
                    Some(&json!({"displayName":name})),
                )?;
                list = val(&created, "/id");
                if list.is_empty() {
                    return Err(crate::i18n::tr("Microsoft did not return a task list ID.").into());
                }
            }
        }
        let mut path = if kind == "tasks" && !list.is_empty() {
            format!("/me/todo/lists/{}/tasks", quote(&list))
        } else if kind == "calendar" && !calendar.is_empty() {
            format!("{}/events", delegated::root(&calendar))
        } else if kind == "calendar" {
            "/me/calendar/events".to_owned()
        } else {
            self.item_path(&kind)?
        };
        if !id.is_empty() {
            path = format!("{path}/{}", quote(&id));
        }
        if data["probe"] == true {
            return self.find_created(&kind, &path, &list, &name, data);
        }
        if data["current"] == true {
            return self.current_item(&kind, &path, &list, &name);
        }
        if kind == "calendar" && data["readMaster"] == true && !id.is_empty() {
            return self.req("GET", &path, &[("$select", EVENT_FIELDS)], None);
        }
        if kind == "calendar" && data["instances"] == true && !id.is_empty() {
            // The occurrences of a series between two moments, by their own IDs.
            let (start, end) = (val(data, "/start"), val(data, "/end"));
            let mut instances = vec![];
            self.pages(
                &format!("{path}/instances"),
                &[
                    ("startDateTime", start.as_str()),
                    ("endDateTime", end.as_str()),
                    ("$select", EVENT_FIELDS),
                ],
                |one| {
                    instances.push(one);
                    Ok(())
                },
            )?;
            return Ok(json!({"instances":instances}));
        }
        if kind == "calendar" && data["remove"] != true && data["roomCheck"].is_object() {
            self.check_room(&data["roomCheck"])?;
        }
        if kind == "calendar" && !id.is_empty() && data["etag"].is_string() {
            let mut body = data["body"].clone();
            if let Some(o) = body.as_object_mut() {
                o.remove("id");
            }
            let (method, payload) = if data["remove"] != true {
                ("PATCH", Some(&body))
            } else if data["body"]["cancelNote"].is_string() {
                path.push_str("/cancel");
                body = json!({"comment":data["body"]["cancelNote"]});
                ("POST", Some(&body))
            } else {
                ("DELETE", None)
            };
            let response =
                self.conditional_call(method, &path, &[], payload, data["etag"].as_str())??;
            if data["conditional"] == true && matches!(response.status().as_u16(), 404 | 409 | 412)
            {
                return Ok(json!({"conflict":response.status().as_u16()}));
            }
            if matches!(response.status().as_u16(), 404 | 409 | 412) {
                tracing::warn!(provider = "graph", "Calendar revision conflict");
                return Err(crate::i18n::tr(
                    "This event changed remotely. Refresh and reopen it before editing.",
                )
                .into());
            }
            let result = Self::read(response)?;
            if data["remove"] == true {
                return Ok(json!({"ok":true}));
            }
            if result.get("id").is_none()
                || (result.get("@odata.etag").is_none() && result.get("changeKey").is_none())
            {
                return self.req("GET", &path, &[("$select", EVENT_FIELDS)], None);
            }
            return Ok(result);
        }
        if kind == "calendar" && data["remove"] == true && data["body"]["cancelNote"].is_string() {
            let cancel = if crate::calendar::shared::is_shared(&calendar) {
                format!("{path}/cancel")
            } else {
                format!("/me/events/{}/cancel", quote(&id))
            };
            self.req(
                "POST",
                &cancel,
                &[],
                Some(&json!({"comment":data["body"]["cancelNote"]})),
            )?;
            return Ok(json!({"ok":true}));
        }
        if data["conditional"] == true && !id.is_empty() {
            return self.write_if_unchanged(&kind, &path, &list, &name, data);
        }
        if data["remove"] == true {
            self.req("DELETE", &path, &[], None)?;
            return Ok(json!({"ok":true}));
        }
        let mut body = data["body"].clone();
        if let Some(o) = body.as_object_mut() {
            o.remove("id");
        }
        if id.is_empty() {
            mark_created(&kind, &val(data, "/operation"), &mut body);
        } else {
            unmark(&mut body);
        }
        let result = self.req(
            if id.is_empty() { "POST" } else { "PATCH" },
            &path,
            &[],
            Some(&body),
        )?;
        if !id.is_empty() && result.as_object().is_none_or(|o| o.is_empty()) {
            body["id"] = json!(id);
            if kind == "tasks" && !list.is_empty() {
                body["listId"] = json!(list);
                body["listName"] = json!(name);
            }
            return Ok(body);
        }
        let mut result = normalize(&kind, result, &list, &name);
        if kind == "tasks" {
            steps::forget_checklist(&mut result);
        }
        if kind == "calendar" && id.is_empty() && !calendar.is_empty() {
            if let Some(o) = result.as_object_mut() {
                o.insert("calendarId".into(), json!(calendar));
            }
        }
        Ok(result)
    }
    /// Lists the user's Focused Inbox sender overrides from Microsoft Graph.
    pub fn classification_overrides(&self) -> Result<Vec<Value>> {
        let mut out = vec![];
        self.pages("/me/inferenceClassification/overrides", &[], |item| {
            out.push(item);
            Ok(())
        })?;
        Ok(out)
    }
    /// Creates or updates a Focused Inbox override ("Always move to Focused/Other")
    /// for a sender via `/me/inferenceClassification/overrides`.
    pub fn set_classification_override(
        &self,
        address: &str,
        name: &str,
        classify_as: &str,
    ) -> Result<Value> {
        let address = address.trim();
        if address.is_empty() {
            return Err("Missing sender address.".into());
        }
        let Some(classify_as) = crate::focused::normalize(classify_as) else {
            return Err("Unknown inbox tab.".into());
        };
        let existing = self.classification_overrides()?.into_iter().find(|o| {
            val(o, "/senderEmailAddress/address").eq_ignore_ascii_case(address)
                && !val(o, "/id").is_empty()
        });
        if let Some(found) = existing {
            let id = val(&found, "/id");
            let answer = self.req(
                "PATCH",
                &format!("/me/inferenceClassification/overrides/{}", quote(&id)),
                &[],
                Some(&json!({"classifyAs":classify_as})),
            )?;
            if answer.is_object() && !val(&answer, "/id").is_empty() {
                return Ok(answer);
            }
            let mut updated = found;
            updated["classifyAs"] = json!(classify_as);
            return Ok(updated);
        }
        let sender_name = if name.trim().is_empty() {
            address
        } else {
            name.trim()
        };
        let body = json!({
            "classifyAs": classify_as,
            "senderEmailAddress": {"name": sender_name, "address": address}
        });
        self.req(
            "POST",
            "/me/inferenceClassification/overrides",
            &[],
            Some(&body),
        )
    }
    /// The automatic replies setting: GET /me/mailboxSettings, in Bareed's
    /// shape (see `autoreply`).
    pub fn auto_replies(&self) -> Result<Value> {
        crate::autoreply::from_graph(&self.req("GET", "/me/mailboxSettings", &[], None)?)
    }
    /// Changes the automatic replies setting with PATCH /me/mailboxSettings
    /// and returns it as Microsoft now has it.
    pub fn set_auto_replies(&self, change: &Value) -> Result<Value> {
        let body = crate::autoreply::to_graph(change)?;
        let answer = self.req("PATCH", "/me/mailboxSettings", &[], Some(&body))?;
        // PATCH answers with the settings; read them back if it didn't.
        match crate::autoreply::from_graph(&answer) {
            Ok(setting) => Ok(setting),
            Err(_) => self.auto_replies(),
        }
    }
    /// Lists the mailbox's Outlook master categories: GET /me/outlook/masterCategories.
    pub fn master_categories(&self) -> Result<Vec<Value>> {
        let mut out = vec![];
        self.pages("/me/outlook/masterCategories", &[], |c| {
            out.push(c);
            Ok(())
        })?;
        Ok(out)
    }
    // Only failures that could hide a committed mutation are uncertain.
    fn category_write(&self, method: &str, path: &str, body: Option<&Value>) -> Result<Value> {
        let response = match self.call(method, path, &[], body)? {
            Ok(r) => r,
            Err(e) if net::never_sent(&e) => return Err(e.into()),
            Err(e) => return Err(Box::new(Uncertain(e.to_string()))),
        };
        let status = response.status().as_u16();
        if (400..500).contains(&status) && !matches!(status, 408 | 429) {
            return Err(Box::new(Status(status, String::new())));
        }
        Self::read(response).map_err(|e| Box::new(Uncertain(e.to_string())) as _)
    }

    /// Creates one category in the Outlook master list: POST /me/outlook/masterCategories.
    pub fn create_category(&self, name: &str, color: &str) -> Result<Value> {
        let name = crate::categories::clean_name(name)?;
        let color = crate::categories::normalize_color(color)?;
        self.category_write(
            "POST",
            "/me/outlook/masterCategories",
            Some(&json!({"displayName":name,"color":color})),
        )
    }
    /// Recolours an Outlook master category: PATCH /me/outlook/masterCategories/{id}.
    pub fn recolor_category(&self, id: &str, color: &str) -> Result<Value> {
        let color = crate::categories::normalize_color(color)?;
        self.req(
            "PATCH",
            &format!("/me/outlook/masterCategories/{}", quote(id)),
            &[],
            Some(&json!({"color":color})),
        )
    }
    /// Deletes an Outlook master category: DELETE /me/outlook/masterCategories/{id}.
    pub fn delete_category(&self, id: &str) -> Result<()> {
        match self.category_write(
            "DELETE",
            &format!("/me/outlook/masterCategories/{}", quote(id)),
            None,
        ) {
            Ok(_) => Ok(()),
            Err(e) if status_of(e.as_ref()) == Some(404) => Ok(()),
            Err(e) => Err(e),
        }
    }
}
/// Parses Graph's `flag` field strictly: `null` means unflagged (`false`),
/// a string `flagStatus` is `"flagged"` vs anything else, and malformed shapes
/// (missing or non-string `flagStatus`) return `None` instead of fabricating
/// `false`.
fn parse_flag(flag: &Value) -> Option<bool> {
    if flag.is_null() {
        Some(false)
    } else {
        flag.get("flagStatus")
            .and_then(Value::as_str)
            .map(|status| status == "flagged")
    }
}

/// A message Microsoft typed as a meeting request, carrying its event.
pub fn is_meeting_request(m: &Value) -> bool {
    let request = val(m, "/@odata.type").ends_with("eventMessageRequest")
        || m["meetingMessageType"] == "meetingRequest";
    let other = matches!(
        val(m, "/meetingMessageType").as_str(),
        "meetingCancelled"
            | "meetingAccepted"
            | "meetingTenativelyAccepted"
            | "meetingTentativelyAccepted"
            | "meetingDeclined"
    );
    request && !other && !val(m, "/event/id").is_empty()
}
/// Streams each folder's delta to the desktop process. An expired delta
/// cursor restarts that folder in full so deletions are never missed.
///
/// Bodies arrive as HTML. Bareed keeps a sanitized copy in `html` for the
/// reading pane and plain text in `body` for search, previews and replies,
/// the same shape IMAP mail has.
#[cfg(test)]
pub fn sync(io: &mut Io, g: &Graph, folders: &[Value], cursors: &Value) -> Result<()> {
    sync_pages(io, &mut g.clone(), folders, cursors, &Value::Null, |_| {
        Err("Expired test token".into())
    })
}

/// Names where a message Graph sent is kept, without fields only Bareed sets.
fn tidy_synced(m: &mut Value, folder: &str) {
    m["remote"] = m["id"].clone();
    m["folder"] = json!(folder);
    if let Some(obj) = m.as_object_mut() {
        // Local-only Bareed fields must never be accepted from remote Graph JSON.
        obj.remove("notJunkOverride");
        obj.remove("localCategories");
        obj.remove("localEdit");
        obj.remove("pendingPurge");
    }
}
fn take_policy_headers(m: &mut Value) -> Value {
    let mut headers = json!({});
    for field in ["internetMessageHeaders", "singleValueExtendedProperties"] {
        if let Some(found) = m.as_object_mut().and_then(|o| o.remove(field)) {
            headers[field] = found;
        }
    }
    headers
}
/// Puts the body, the headers and the marks of a message as Bareed keeps them.
fn finish_synced(m: &mut Value, headers: &Value) {
    html_body(m);
    extract_policy_headers(headers, m);
    if let Some(flagged) = m.get("flag").and_then(parse_flag) {
        m["flagged"] = json!(flagged);
    }
    match m.get("inferenceClassification") {
        None => {}
        Some(Value::Null) => {
            m["inferenceClassification"] = json!(crate::focused::FOCUSED);
        }
        Some(Value::String(raw)) => {
            if let Some(tab) = crate::focused::normalize(raw) {
                m["inferenceClassification"] = json!(tab);
            } else if let Some(fields) = m.as_object_mut() {
                fields.remove("inferenceClassification");
            }
        }
        Some(_) => {
            if let Some(fields) = m.as_object_mut() {
                fields.remove("inferenceClassification");
            }
        }
    }
}
pub fn sync_pages(
    io: &mut Io,
    g: &mut Graph,
    folders: &[Value],
    cursors: &Value,
    skip: &Value,
    mut refresh: impl FnMut(&mut Io) -> Result<Graph>,
) -> Result<()> {
    let mut mail = g.html();
    let mut ordered: Vec<_> = folders.iter().filter(|f| f["virtual"] != true).collect();
    ordered.sort_by_key(|f| f["role"] != "inbox");
    for folder in ordered {
        let fid = val(folder, "/id");
        let entry = format!("/me/mailFolders/{}/messages/delta", quote(&fid));
        let saved = &cursors[&fid];
        let mut path = saved["next"]
            .as_str()
            .or_else(|| saved.as_str())
            .filter(|c| !c.is_empty())
            .unwrap_or(&entry)
            .to_owned();
        let mut full = path == entry || saved["full"] == true;
        let mut count = saved["count"].as_u64().unwrap_or_default();
        let mut reset = false;
        io.emit(&json!({"begin":fid}))?;
        loop {
            let query: &[(&str, &str)] = if path == entry {
                &[
                    ("$select", SYNC_FIELDS),
                    ("$orderby", "receivedDateTime desc"),
                ]
            } else {
                &[]
            };
            // The first pass can outlive several access tokens. Retry only
            // this GET once, preserving the exact continuation URL.
            let mut response = mail.req("GET", &path, query, None);
            if response
                .as_ref()
                .is_err_and(|e| status_of(e.as_ref()) == Some(401))
            {
                *g = refresh(io)?;
                mail = g.html();
                response = mail.req("GET", &path, query, None);
            }
            let page = match response {
                Ok(p) => p,
                Err(e) if path != entry && !reset && is_stale_delta_cursor(e.as_ref()) => {
                    reset = true;
                    count = 0;
                    path = entry.clone();
                    full = true;
                    io.emit(&json!({"begin":fid}))?;
                    continue;
                }
                Err(e) if folder["role"] != "inbox" && is_missing_folder(e.as_ref()) => {
                    break;
                }
                Err(e) => return Err(e),
            };
            for item in Graph::items(&page)? {
                let mut m = item.clone();
                count += 1;
                if m.get("@removed").is_some() {
                    io.emit(&json!({"removed":m["id"],"folder":fid}))?;
                    continue;
                }
                tidy_synced(&mut m, &fid);
                let mut raw_msg_headers = take_policy_headers(&mut m);
                // As for IMAP: a message that stopped the process is kept
                // without its body, then also without its headers.
                io.emit(&json!({"reading":m["id"]}))?;
                let attempt = m["id"]
                    .as_str()
                    .and_then(|id| skip[id].as_u64())
                    .unwrap_or(0);
                #[cfg(test)]
                mime::trip(m.to_string().as_bytes(), attempt);
                if attempt > 0 {
                    m["body"] = json!({"contentType":"text","content":""});
                    mime::left_out(&mut m, &[mime::skipped_note()]);
                }
                if attempt > 1 {
                    raw_msg_headers = json!({});
                }
                finish_synced(&mut m, &raw_msg_headers);
                io.emit(
                    &json!({"message":m,"incoming":folder["role"] == "inbox" && g.scope.is_none()}),
                )?;
            }
            match page["@odata.nextLink"].as_str() {
                Some(next) => {
                    if next == path || !next.starts_with(&format!("{}/", g.base)) {
                        return Err("Invalid Graph continuation URL.".into());
                    }
                    io.emit(
                        &json!({"cursor":fid,"value":{"next":next,"full":full,"count":count}}),
                    )?;
                    path = next.to_owned();
                }
                None => {
                    // The last page of a delta round always carries the next cursor.
                    let cursor = page["@odata.deltaLink"].as_str().unwrap_or_default();
                    if !cursor.starts_with(&format!("{}/", g.base)) {
                        return Err(
                            "Microsoft ended the mail list without a usable sync cursor.".into(),
                        );
                    }
                    if full {
                        io.emit(&json!({"end":fid}))?;
                    }
                    io.emit(&json!({"cursor":fid,"value":cursor}))?;
                    break;
                }
            }
        }
    }
    Ok(())
}

/// Messages per page of the conversation backfill: only two short fields each.
const BACKFILL_PAGE: &str = "500";
/// Fetches the conversation ID of every message in the folders not yet
/// `done`, for mail synced by Bareed 0.6.1 and earlier. It pages each
/// folder's message list for IDs only, apart from the delta sync, so the
/// sync checkpoints stay as they are and no message is downloaded again.
/// Each page is stored as it arrives and each folder is noted once
/// complete, so an interrupted backfill resumes with the next folder. A
/// folder Microsoft refuses ends this round without failing the sync; the
/// next sync tries it again.
pub fn backfill_conversations(
    io: &mut Io,
    g: &Graph,
    folders: &[Value],
    done: &[Value],
) -> Result<()> {
    for folder in folders {
        let fid = val(folder, "/id");
        if fid.is_empty() || done.contains(&json!(fid)) {
            continue;
        }
        let entry = format!("/me/mailFolders/{}/messages", quote(&fid));
        let mut path = done
            .iter()
            .find(|v| v["folder"] == fid)
            .and_then(|v| v["next"].as_str())
            .unwrap_or(&entry)
            .to_owned();
        loop {
            let query: &[(&str, &str)] = if path == entry {
                &[("$select", "id,conversationId"), ("$top", BACKFILL_PAGE)]
            } else {
                &[]
            };
            let page = match g.req("GET", &path, query, None) {
                Ok(page) => page,
                Err(e) if path != entry && matches!(status_of(e.as_ref()), Some(400 | 410)) => {
                    io.emit(&json!({"backfillPage":{"folder":fid}}))?;
                    return Ok(());
                }
                Err(_) => return Ok(()),
            };
            let listed: Vec<Value> = Graph::items(&page)?
                .iter()
                .map(|m| json!({"id":m["id"],"conversationId":m["conversationId"]}))
                .collect();
            if !listed.is_empty() {
                io.emit(&json!({"conversations":listed}))?;
            }
            match page["@odata.nextLink"].as_str() {
                Some(next) if next != path && next.starts_with(&format!("{}/", g.base)) => {
                    io.emit(&json!({"backfillPage":{"folder":fid,"next":next}}))?;
                    path = next.to_owned();
                }
                Some(_) => return Ok(()),
                None => break,
            }
        }
        io.emit(&json!({"backfilled":fid}))?;
    }
    io.emit(&json!({"backfillFinished":true}))
}

/// Moves an HTML message body into `html`, sanitized, and leaves plain text
/// in `body`. A text body clears any older `html`, so the reading pane never
/// shows a version that search and replies no longer have. A missing or
/// malformed body leaves both stored fields alone.
fn html_body(m: &mut Value) {
    let Some(content) = m.pointer("/body/content").and_then(Value::as_str) else {
        if let Some(fields) = m.as_object_mut() {
            fields.remove("body");
        }
        return;
    };
    if val(m, "/body/contentType").eq_ignore_ascii_case("html") {
        let (html, pictures) = mime::stored_html(content);
        m["body"] = json!({"contentType":"text","content":mime::shown_text(&html, &pictures)});
        m["pictureHtml"] = json!(pictures);
        m["html"] = json!(html);
    } else {
        m["pictureHtml"] = json!("");
        m["html"] = json!("");
    }
}

/// Extracts bounded picture-policy headers from a Graph message's
/// `singleValueExtendedProperties` (`String 0x007D` raw transport headers,
/// `Integer 0x4076` Exchange SCL) and/or `internetMessageHeaders`.
/// Returns `true` if at least one policy header source was present on `source`.
fn extract_policy_headers(source: &Value, target: &mut Value) -> bool {
    let mut pairs: Vec<(String, String)> = Vec::new();
    let mut mapi_scl: Option<i64> = None;

    if let Some(props) = source["singleValueExtendedProperties"].as_array() {
        for prop in props {
            let id = prop["id"].as_str().unwrap_or("").trim();
            if id.eq_ignore_ascii_case("String 0x007D") || id.eq_ignore_ascii_case("String 0x7D") {
                if let Some(raw_headers) = prop["value"].as_str().filter(|s| !s.trim().is_empty()) {
                    pairs.extend(mime::header_lines(raw_headers.as_bytes()));
                }
            } else if id.eq_ignore_ascii_case("Integer 0x4076") {
                let parsed = prop["value"].as_i64().or_else(|| {
                    prop["value"]
                        .as_str()
                        .and_then(|s| s.trim().parse::<i64>().ok())
                });
                if let Some(scl) = parsed {
                    mapi_scl = Some(scl);
                }
            }
        }
    }

    if pairs.is_empty() {
        if let Some(headers) = source["internetMessageHeaders"].as_array() {
            for h in headers {
                if let (Some(n), Some(v)) = (
                    h.get("name").and_then(Value::as_str),
                    h.get("value").and_then(Value::as_str),
                ) {
                    if !v.trim().is_empty() {
                        pairs.push((n.to_owned(), v.to_owned()));
                    }
                }
            }
        }
    }

    if pairs.is_empty() && mapi_scl.is_none() {
        return false;
    }

    crate::pictures::apply_policy_headers(
        target,
        pairs.iter().map(|(n, v)| (n.as_str(), v.as_str())),
    );
    if !pairs.is_empty() {
        crate::rules::apply_loop_headers(
            target,
            pairs.iter().map(|(n, v)| (n.as_str(), v.as_str())),
        );
    }
    if let Some(scl) = mapi_scl {
        target["exchangeScl"] = json!(scl);
    }
    true
}

#[cfg(test)]
mod html_body_tests {
    use super::html_body;
    use serde_json::json;

    #[test]
    fn bodies_replace_both_copies_or_neither() {
        let mut m = json!({"body":{"contentType":"html","content":"<p>Hi <a href=\"https://x.test/pay\">pay</a></p>"}});
        html_body(&mut m);
        assert_eq!(m["html"], "<p>Hi <a href=\"https://x.test/pay\" target=\"_blank\" rel=\"noopener noreferrer\">pay</a></p>");
        assert_eq!(m["body"]["content"], "Hi pay (https://x.test/pay)");
        let mut text = json!({"body":{"contentType":"text","content":"Now plain"}});
        html_body(&mut text);
        assert_eq!(text["html"], "", "an older formatted copy is cleared");
        for mut odd in [
            json!({"subject":"x"}),
            json!({"body":{"contentType":"html"}}),
            json!({"body":null}),
        ] {
            html_body(&mut odd);
            assert!(
                odd.get("body").is_none() && odd.get("html").is_none(),
                "{odd}"
            );
        }
    }

    #[test]
    fn graph_message_appends_bareed_auto_and_auto_response_suppress_without_replacing() {
        let draft = json!({
            "to": "dest@work.test",
            "subject": "Fwd: Invoice",
            "body": "Body",
            "bareedAuto": "rule-forward",
            "internetMessageHeaders": [
                {"name": "X-Custom-Tag", "value": "keep-me"}
            ]
        });
        let msg = super::Graph::message(&draft).unwrap();
        let headers = msg["internetMessageHeaders"].as_array().unwrap();
        assert_eq!(headers.len(), 3);
        assert!(headers
            .iter()
            .any(|h| h["name"] == "X-Custom-Tag" && h["value"] == "keep-me"));
        assert!(headers
            .iter()
            .any(|h| h["name"] == "X-Bareed-Auto" && h["value"] == "rule-forward"));
        assert!(headers
            .iter()
            .any(|h| h["name"] == "X-Auto-Response-Suppress" && h["value"] == "All"));
    }
}
impl Graph {
    fn folder_evidence(
        &self,
        item: &Value,
        refusal: bool,
        listed: &mut Option<std::collections::HashSet<String>>,
    ) -> Result<Option<Value>> {
        let a = &item["action"];
        let id = val(item, "/remote");
        let m = match self.req(
            "GET",
            &format!("/me/messages/{}", quote(&id)),
            &[("$select", "id,parentFolderId,isRead")],
            None,
        ) {
            Ok(message) => message,
            Err(e)
                if missing_item(e.as_ref())
                    && (a["type"] == "purge" || item["keepServer"] == true) =>
            {
                // A scoped 404 alone cannot prove deletion. Finish an independent
                // source enumeration without changing the normal delta cursor.
                let path = format!("/me/mailFolders/{}/messages", quote(&val(a, "/source")));
                if listed.is_none() {
                    let mut ids = std::collections::HashSet::new();
                    let result = self.pages(&path, &[("$select", "id")], |row| {
                        ids.insert(
                            row["id"]
                                .as_str()
                                .filter(|s| !s.is_empty())
                                .ok_or("Incomplete folder evidence")?
                                .to_owned(),
                        );
                        Ok(())
                    });
                    if let Err(e) = result {
                        if item["keepServer"] != true || status_of(e.as_ref()) != Some(404) {
                            return Err(e);
                        }
                        ids.clear();
                    }
                    *listed = Some(ids);
                }
                if listed.as_ref().is_some_and(|ids| ids.contains(&id)) {
                    return Err("Contradictory deletion evidence".into());
                }
                return Ok(Some(
                    json!({"sequence":item["sequence"],"ok":true,"gone":true,"evidence":"absent",
                    "discardMissing":item["keepServer"]==true}),
                ));
            }
            Err(e) => return Err(e),
        };
        if m["id"] != id || !m["parentFolderId"].is_string() || !m["isRead"].is_boolean() {
            return Err("Incomplete message evidence".into());
        }
        let folder = &m["parentFolderId"];
        if a["type"] == "move" && *folder == a["value"]
            || a["type"] == "mark read" && m["isRead"] == true && *folder == a["source"]
        {
            return Ok(Some(
                json!({"sequence":item["sequence"],"remote":id,"ok":true,"evidence":"verified"}),
            ));
        }
        if refusal || *folder != a["source"] {
            return Ok(Some(
                json!({"sequence":item["sequence"],"refused":true,"folder":folder,"isRead":m["isRead"],"error":"Server kept the message or moved it elsewhere"}),
            ));
        }
        Ok(None)
    }
    pub(super) fn folder_batch(&self, items: &[Value]) -> Result<Vec<Value>> {
        // Every item of a batch comes from one folder, so from one mailbox.
        if self.scope.is_none() {
            let source = items
                .first()
                .map(|i| val(i, "/action/source"))
                .unwrap_or_default();
            if crate::store::mailboxes::split(&source).is_some() {
                return self.for_id(&source)?.folder_batch(items);
            }
        }
        let mut results = vec![];
        for group in items.chunks(BATCH_LIMIT) {
            if results.iter().any(|r: &Value| r["status"] == 403)
                && group[0]["action"]["type"] != "mark read"
            {
                break;
            }
            let mut requests = vec![];
            let mut pending = vec![];
            let mut user = None;
            let mut trash = None;
            let mut listed = None;
            for item in group {
                let a = &item["action"];
                let id = val(item, "/remote");
                let source = val(a, "/source");
                let seq = item["sequence"].as_u64().ok_or("Invalid sequence")?;
                if id.is_empty() || source.is_empty() {
                    return Err("Missing folder identity".into());
                }
                if item["verify"] == true || item["keepServer"] == true {
                    match self.folder_evidence(item, item["keepServer"] == true, &mut listed) {
                        Ok(Some(v)) => {
                            results.push(v);
                            continue;
                        }
                        Ok(None) => {}
                        Err(e) => {
                            if status_of(e.as_ref()) == Some(403) && a["type"] != "mark read" {
                                return Err(e);
                            }
                            results.push(json!({"sequence":seq,"status":status_of(e.as_ref()),"review":missing_item(e.as_ref()),"error":"Unable to verify previous delivery"}));
                            continue;
                        }
                    }
                }
                if item["keepServer"] == true {
                    return Err("Review incomplete server evidence".into());
                }
                let path = format!("mailFolders/{}/messages/{}", quote(&source), quote(&id));
                let mut req = json!({"id":seq.to_string(),"headers":{"Prefer":r#"IdType="ImmutableId""#},"method":"POST"});
                match val(a, "/type").as_str() {
                    "mark read" => {
                        req["method"] = json!("PATCH");
                        req["url"] = json!(format!("/me/{path}"));
                        req["body"] = json!({"isRead":true});
                    }
                    "move" => {
                        if trash.is_none() {
                            let known = self.req(
                                "GET",
                                "/me/mailFolders/deleteditems",
                                &[("$select", "id")],
                                None,
                            )?;
                            trash = Some(val(&known, "/id"));
                        }
                        if trash
                            .as_deref()
                            .is_none_or(|id| id.is_empty() || a["value"] != id || id == source)
                        {
                            return Err("Review changed Deleted Items folder".into());
                        }
                        req["url"] = json!(format!("/me/{path}/move"));
                        req["body"] = json!({"destinationId":"deleteditems"});
                    }
                    "purge" => {
                        if user.is_none() {
                            let role = match val(a, "/role").as_str() {
                                "junk" => "junkemail",
                                "trash" => "deleteditems",
                                _ => return Err("Unverified purge role".into()),
                            };
                            if self.req(
                                "GET",
                                &format!("/me/mailFolders/{role}"),
                                &[("$select", "id")],
                                None,
                            )?["id"]
                                != source
                            {
                                return Err("Review changed purge folder".into());
                            }
                            user = Some(self.user_segment()?);
                        }
                        req["url"] = json!(format!(
                            "/users/{}/{path}/permanentDelete",
                            user.as_deref().unwrap_or_default()
                        ));
                    }
                    _ => return Err("Unknown folder action".into()),
                }
                if req.get("body").is_some() {
                    req["headers"]["Content-Type"] = json!("application/json");
                }
                requests.push(req);
                pending.push(item);
            }
            if requests.is_empty() {
                continue;
            }
            let reply =
                self.call("POST", "/$batch", &[], Some(&json!({"requests":requests})))??;
            let outer = reply.status().as_u16();
            if outer != 200 {
                let delay = parse_retry_after(
                    reply
                        .headers()
                        .get("retry-after")
                        .and_then(|h| h.to_str().ok()),
                    0,
                )
                .as_secs();
                for item in pending {
                    results.push(json!({"sequence":item["sequence"],"status":outer,"retryAfter":delay,"error":format!("Graph returned {outer}")}))
                }
                continue;
            }
            let mut answer = Self::read(reply)?;
            self.owned_batch(&requests, &mut answer)?;
            listed = None; // Pre-write evidence cannot establish post-write absence.
            for item in pending {
                let seq = &item["sequence"];
                let id = seq.to_string();
                let mut matches = answer["responses"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter(|v| v["id"] == id);
                let Some(r) = matches.next().filter(|_| matches.next().is_none()) else {
                    continue;
                };
                let status = r["status"].as_u64().unwrap_or(0);
                let body = &r["body"];
                let mut v = json!({"sequence":seq,"status":status});
                let success = match val(&item["action"], "/type").as_str() {
                    "mark read" => {
                        status == 200 && body["isRead"] == true && body["id"] == item["remote"]
                    }
                    "move" => {
                        status == 201
                            && body["id"].as_str().is_some_and(|s| !s.is_empty())
                            && (!body["parentFolderId"].is_string()
                                || body["parentFolderId"] == item["action"]["value"])
                    }
                    "purge" => status == 204,
                    _ => false,
                };
                if success {
                    v["ok"] = json!(true);
                    v["remote"] = body["id"].clone();
                    v["gone"] = json!(status == 204);
                } else if status == 403 && item["action"]["type"] != "mark read" {
                    v["review"] = json!(true);
                    v["error"] = json!("Folder operation forbidden");
                } else if matches!(status, 403 | 404 | 409 | 412) {
                    match self.folder_evidence(item, true, &mut listed) {
                        Ok(Some(e)) => v = e,
                        other => {
                            if let Err(e) = other {
                                if let Some(code) = status_of(e.as_ref()) {
                                    v["status"] = json!(code);
                                    v["verify"] = json!(true);
                                }
                            }
                            v["review"] = json!(v["status"] != 401);
                            v["error"] = json!("Cannot verify the server copy");
                        }
                    }
                } else {
                    let delay = r["headers"]
                        .as_object()
                        .and_then(|h| {
                            h.iter()
                                .find(|(k, _)| k.eq_ignore_ascii_case("retry-after"))
                        })
                        .and_then(|(_, v)| v.as_str());
                    v["retryAfter"] = json!(parse_retry_after(delay, 0).as_secs());
                    v["error"] = json!(format!("Graph did not confirm the change ({status})"));
                }
                results.push(v);
            }
        }
        Ok(results)
    }
}
