//! Microsoft Graph for Outlook.com and Microsoft 365 mailboxes.
use super::{mime, net, Env, Io, Uncertain};
use crate::{store::val, Result};
use percent_encoding::{utf8_percent_encode, AsciiSet, NON_ALPHANUMERIC};
use serde_json::{json, Value};

pub const BASE: &str = "https://graph.microsoft.com/v1.0";
/// Fields Bareed keeps for each message during sync.
const SYNC_FIELDS: &str = "id,subject,from,toRecipients,ccRecipients,replyTo,body,receivedDateTime,\
isRead,flag,categories,importance,hasAttachments,internetMessageId";
/// Files up to this size travel inside one Graph request; larger messages
/// use upload sessions (Graph refuses request bodies over about 4 MB).
const INLINE_LIMIT: u64 = 3 << 20;
/// Upload session chunks must be multiples of 320 KiB.
const UPLOAD_CHUNK: usize = 320 * 1024 * 12;
/// Like Python's quote(id, safe=""): everything but unreserved characters.
const ID: &AsciiSet = &NON_ALPHANUMERIC.remove(b'-').remove(b'.').remove(b'_').remove(b'~');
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
pub fn status_of(e: &(dyn std::error::Error + 'static)) -> Option<u16> {
    e.downcast_ref::<Status>().map(|s| s.0)
}

#[derive(Clone)]
pub struct Graph {
    agent: ureq::Agent,
    base: String,
    token: String,
    /// The body format Graph returns: "text", or "html" for mail sync.
    body: &'static str,
}
type Response = ureq::http::Response<ureq::Body>;
impl Graph {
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
        }
    }
    /// The same connection, asking for message bodies as HTML.
    pub fn html(&self) -> Self {
        Self { body: "html", ..self.clone() }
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
        let url = self.url(path)?;
        let auth = format!("Bearer {}", self.token);
        let prefer = format!(r#"IdType="ImmutableId", outlook.body-content-type="{}""#, self.body);
        macro_rules! go {
            ($b:expr) => {{
                let mut b = $b.header("Authorization", &auth).header("Prefer", &prefer);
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
        let status = r.status().as_u16();
        let bytes = r.body_mut().with_config().limit(256 << 20).read_to_vec()?;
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
    pub fn req(&self, method: &str, path: &str, query: &[(&str, &str)], body: Option<&Value>) -> Result<Value> {
        let value = Self::read(self.call(method, path, query, body)??)?;
        // Every GET Bareed makes returns a JSON object. Without one, a change
        // built on it (such as adding a category) would erase what was there.
        if method == "GET" && !value.is_object() {
            return Err("Microsoft returned an empty answer. Try again.".into());
        }
        Ok(value)
    }
    /// Every item of a paged collection, following @odata.nextLink.
    pub fn pages(&self, path: &str, query: &[(&str, &str)], mut each: impl FnMut(Value) -> Result<()>) -> Result<()> {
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
        for (name, role) in [
            ("inbox", "inbox"),
            ("deleteditems", "trash"),
            ("sentitems", "sent"),
            ("archive", "archive"),
            ("drafts", "drafts"),
        ] {
            match self.req("GET", &format!("/me/mailFolders/{name}"), &[("$select", "id")], None) {
                Ok(r) => {
                    roles.insert(val(&r, "/id"), role);
                }
                Err(e) if status_of(e.as_ref()) == Some(404) && role != "inbox" => {}
                Err(e) => return Err(e),
            }
        }
        let mut out = vec![];
        self.visit("/me/mailFolders", "", &roles, &mut out)?;
        Ok(out)
    }
    fn visit(
        &self,
        path: &str,
        prefix: &str,
        roles: &std::collections::HashMap<String, &str>,
        out: &mut Vec<Value>,
    ) -> Result<()> {
        let mut children = vec![];
        self.pages(path, &[], |f| {
            let id = val(&f, "/id");
            let name = format!("{prefix}{}", val(&f, "/displayName"));
            out.push(json!({"id":id,"name":name,"role":roles.get(&id).copied().unwrap_or("")}));
            if f["childFolderCount"].as_u64().unwrap_or(0) > 0 {
                children.push((id, name));
            }
            Ok(())
        })?;
        for (id, name) in children {
            self.visit(
                &format!("/me/mailFolders/{}/childFolders", quote(&id)),
                &format!("{name} / "),
                roles,
                out,
            )?;
        }
        Ok(())
    }
    /// Replays one queued local change; returns the message's ID afterwards.
    pub fn apply(&self, remote: &str, action: &Value) -> Result<String> {
        let path = format!("/me/messages/{}", quote(remote));
        let value = val(action, "/value");
        let patch = match val(action, "/type").as_str() {
            "move" => {
                let current = self.req("GET", &path, &[("$select", "parentFolderId")], None)?;
                if val(&current, "/parentFolderId") != value {
                    let moved = self.req("POST", &format!("{path}/move"), &[], Some(&json!({"destinationId":value})))?;
                    return Ok(val(&moved, "/id"));
                }
                return Ok(remote.to_owned());
            }
            "categorize" => {
                let current = self.req("GET", &path, &[("$select", "categories")], None)?;
                let mut cats: Vec<Value> = current["categories"]
                    .as_array()
                    .cloned()
                    .ok_or("Microsoft didn't return the message's categories. Try again.")?;
                if !cats.contains(&json!(value)) {
                    cats.push(json!(value));
                }
                json!({"categories":cats})
            }
            "flag" => json!({"flag":{"flagStatus":"flagged"}}),
            "unflag" => json!({"flag":{"flagStatus":"notFlagged"}}),
            "mark read" => json!({"isRead":true}),
            "mark unread" => json!({"isRead":false}),
            _ => return Err("Unknown change.".into()),
        };
        self.req("PATCH", &path, &[], Some(&patch))?;
        Ok(remote.to_owned())
    }
    /// Downloads the files of one message. Graph lists a message's
    /// attachments with their sizes first; each file within the size limit is
    /// then fetched on its own, so an oversized file is never transferred.
    /// Attached Outlook items and cloud links are reported as skipped.
    pub fn attachments(&self, remote: &str) -> Result<Value> {
        let base = format!("/me/messages/{}/attachments", quote(remote));
        let mut listed = vec![];
        self.pages(&base, &[("$select", "id,name,contentType,size,isInline")], |a| {
            listed.push(a);
            Ok(())
        })?;
        let mut files = vec![];
        let mut skipped = vec![];
        for a in listed {
            // Shown in messages only; files on disk get crate::attachments::safe_name.
            let name: String = val(&a, "/name").chars().filter(|c| !c.is_control()).take(120).collect();
            let size = a["size"].as_u64().unwrap_or(0);
            match val(&a, "/@odata.type").as_str() {
                "#microsoft.graph.fileAttachment" => {}
                "#microsoft.graph.itemAttachment" => {
                    skipped.push(format!("{name} is an attached Outlook item. Open it in Outlook on the web."));
                    continue;
                }
                "#microsoft.graph.referenceAttachment" => {
                    skipped.push(format!("{name} is a link to a file in the cloud, not a copy."));
                    continue;
                }
                _ => {
                    skipped.push(format!("{name} is a kind of attachment Bareed can't download."));
                    continue;
                }
            }
            if size > crate::attachments::DOWNLOAD_LIMIT {
                skipped.push(format!(
                    "{name} ({}) is larger than the {} Bareed downloads.",
                    crate::attachments::size_label(size),
                    crate::attachments::size_label(crate::attachments::DOWNLOAD_LIMIT)
                ));
                continue;
            }
            let file = self.req("GET", &format!("{base}/{}", quote(&val(&a, "/id"))), &[], None)?;
            let Some(bytes) = file["contentBytes"].as_str() else {
                return Err(format!("Microsoft didn't return the contents of {name}. Try again.").into());
            };
            // The listed size counts the whole attachment record; check the file itself too.
            if crate::attachments::decoded_size(bytes) > crate::attachments::DOWNLOAD_LIMIT {
                skipped.push(format!("{name} is larger than the {} Bareed downloads.",
                    crate::attachments::size_label(crate::attachments::DOWNLOAD_LIMIT)));
                continue;
            }
            files.push(json!({"name":val(&file, "/name"),
                "contentType":crate::attachments::content_type_or(&val(&file, "/contentType"), &name),
                "contentBytes":bytes,"isInline":file["isInline"] == true}));
        }
        Ok(json!({"attachments":files,"skipped":skipped}))
    }
    /// Sends a draft. Errors that might hide a delivered message are Uncertain.
    /// Small messages go in one request; files past what one Graph request
    /// may carry go through a draft and upload sessions.
    pub fn send(&self, draft: &Value) -> Result<()> {
        let files: Vec<Value> = draft["attachments"].as_array().cloned().unwrap_or_default();
        if crate::attachments::total(&files) > INLINE_LIMIT {
            return self.send_large(draft, &files);
        }
        self.send_inline(draft)
    }
    fn message(draft: &Value) -> Result<Value> {
        let mut msg = json!({"subject":val(draft, "/subject"),"body":{"contentType":"Text","content":val(draft, "/body")}});
        if !val(draft, "/html").is_empty() {
            msg["body"] = json!({"contentType":"HTML","content":val(draft, "/html")});
        }
        for field in ["to", "cc", "bcc"] {
            msg[format!("{field}Recipients")] = mime::graph_recipients(&val(draft, &format!("/{field}")))?;
        }
        Ok(msg)
    }
    fn reply_method(draft: &Value) -> Result<Option<(String, String)>> {
        match draft["replyRemote"].as_str().filter(|r| !r.is_empty()) {
            Some(source) => {
                let method = val(draft, "/replyMethod");
                let method = if method.is_empty() { "reply".to_owned() } else { method };
                if !matches!(method.as_str(), "reply" | "replyAll") {
                    return Err("Invalid reply type.".into());
                }
                Ok(Some((source.to_owned(), method)))
            }
            None => Ok(None),
        }
    }
    /// Large files: save a draft on the server, upload each file into it,
    /// then send it. Until the final send nothing has been delivered, so
    /// earlier failures are plain errors and the server draft is removed.
    fn send_large(&self, draft: &Value, files: &[Value]) -> Result<()> {
        let msg = Self::message(draft)?;
        let created = match Self::reply_method(draft)? {
            Some((source, method)) => {
                let create = if method == "replyAll" { "createReplyAll" } else { "createReply" };
                self.req("POST", &format!("/me/messages/{}/{create}", quote(&source)), &[], Some(&json!({"message":msg})))?
            }
            None => self.req("POST", "/me/messages", &[], Some(&msg))?,
        };
        let id = val(&created, "/id");
        if id.is_empty() {
            return Err("Microsoft didn't create the draft for this message. Try again.".into());
        }
        let path = format!("/me/messages/{}", quote(&id));
        let upload = || -> Result<()> {
            for file in files {
                self.upload(&path, file)?;
            }
            Ok(())
        };
        if let Err(e) = upload() {
            let _ = self.req("DELETE", &path, &[], None);
            return Err(e);
        }
        match self.call("POST", &format!("{path}/send"), &[], None)? {
            Ok(r) => match r.status().as_u16() {
                202 => Ok(()),
                s @ 200..=299 => Err(Box::new(Uncertain(format!(
                    "Microsoft returned an unexpected send status ({s}). Check Sent before resending."
                )))),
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
    /// Adds one file to a server draft: small files in one request, larger
    /// ones through an upload session in chunks.
    fn upload(&self, message: &str, file: &Value) -> Result<()> {
        let name = val(file, "/name");
        let kind = crate::attachments::content_type_or(&val(file, "/contentType"), &name).to_owned();
        let b64 = val(file, "/contentBytes");
        let size = crate::attachments::decoded_size(&b64);
        if size < INLINE_LIMIT {
            self.req("POST", &format!("{message}/attachments"), &[], Some(&json!({
                "@odata.type":"#microsoft.graph.fileAttachment","name":name,"contentType":kind,"contentBytes":b64})))?;
            return Ok(());
        }
        let bytes = base64::Engine::decode(&base64::engine::general_purpose::STANDARD, b64.trim())
            .map_err(|_| "An attachment is damaged.")?;
        let session = self.req("POST", &format!("{message}/attachments/createUploadSession"), &[],
            Some(&json!({"AttachmentItem":{"attachmentType":"file","name":name,"size":bytes.len(),"contentType":kind}})))?;
        let url = val(&session, "/uploadUrl");
        if url.is_empty() {
            return Err("Microsoft didn't start the upload. Try again.".into());
        }
        let total = bytes.len();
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
            if !(200..300).contains(&status) {
                let body = r.body_mut().with_config().limit(1 << 20).read_to_vec().unwrap_or_default();
                let code = serde_json::from_slice::<Value>(&body).map(|b| val(&b, "/error/code")).unwrap_or_default();
                return Err(Box::new(Status(status, code)));
            }
        }
        Ok(())
    }
    fn send_inline(&self, draft: &Value) -> Result<()> {
        let mut msg = Self::message(draft)?;
        msg["attachments"] = json!(draft["attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|a| json!({"@odata.type":"#microsoft.graph.fileAttachment","name":a["name"],
                "contentType":a["contentType"].as_str().unwrap_or("application/octet-stream"),
                "contentBytes":a["contentBytes"]}))
            .collect::<Vec<_>>());
        let path = match Self::reply_method(draft)? {
            Some((source, method)) => format!("/me/messages/{}/{method}", quote(&source)),
            None => "/me/sendMail".into(),
        };
        match self.call("POST", &path, &[], Some(&json!({"message":msg})))? {
            Ok(r) => match r.status().as_u16() {
                202 => Ok(()),
                s @ 200..=299 => Err(Box::new(Uncertain(format!(
                    "Microsoft returned an unexpected send status ({s}). Check Sent before resending."
                )))),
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
                format!("/me/todo/lists/{}/tasks", quote(&default.ok_or("Microsoft To Do has no default list.")?))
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
            // calendarView expands recurring series into the occurrences a month grid shows.
            "calendar" => (
                "/me/calendarView".into(),
                vec![
                    ("$select", "id,subject,start,end,isAllDay,location,recurrence,seriesMasterId"),
                    ("startDateTime", &start),
                    ("endDateTime", &end),
                    ("$top", "200"),
                ],
            ),
            "people" => (self.item_path("people")?, vec![("$select", "id,displayName,companyName,emailAddresses")]),
            "tasks" => (self.item_path("tasks")?, vec![("$select", "id,title,status,dueDateTime")]),
            _ => return Err("Unknown collection.".into()),
        };
        self.pages(&path, &query, |item| io.emit(&json!({"item":item})))?;
        io.emit(&json!({"ok":true}))
    }
    pub fn organizer(&self, data: &Value) -> Result<Value> {
        let kind = val(data, "/kind");
        let mut path = if kind == "calendar" {
            "/me/calendar/events".to_owned()
        } else {
            self.item_path(&kind)?
        };
        let id = val(data, "/id");
        if !id.is_empty() {
            path = format!("{path}/{}", quote(&id));
        }
        if data["remove"] == true {
            self.req("DELETE", &path, &[], None)?;
            return Ok(json!({"ok":true}));
        }
        let mut body = data["body"].clone();
        if let Some(o) = body.as_object_mut() {
            o.remove("id");
        }
        let result = self.req(if id.is_empty() { "POST" } else { "PATCH" }, &path, &[], Some(&body))?;
        if !id.is_empty() && result.as_object().is_none_or(|o| o.is_empty()) {
            body["id"] = json!(id);
            return Ok(body);
        }
        Ok(result)
    }
}
/// Streams each folder's delta to the desktop process. An expired delta
/// cursor restarts that folder in full so deletions are never missed.
///
/// Bodies arrive as HTML. Bareed keeps a sanitized copy in `html` for the
/// reading pane and plain text in `body` for search, previews and replies,
/// the same shape IMAP mail has.
pub fn sync(io: &mut Io, g: &Graph, folders: &[Value], cursors: &Value) -> Result<()> {
    let g = &g.html();
    for folder in folders {
        let fid = val(folder, "/id");
        let entry = format!("/me/mailFolders/{}/messages/delta", quote(&fid));
        let mut path = cursors[&fid].as_str().filter(|c| !c.is_empty()).unwrap_or(&entry).to_owned();
        let mut full = path == entry;
        io.emit(&json!({"begin":fid}))?;
        loop {
            let query: &[(&str, &str)] = if path == entry { &[("$select", SYNC_FIELDS)] } else { &[] };
            let page = match g.req("GET", &path, query, None) {
                Ok(p) => p,
                Err(e) if status_of(e.as_ref()) == Some(410) && path != entry => {
                    path = entry.clone();
                    full = true;
                    io.emit(&json!({"begin":fid}))?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            for mut m in Graph::items(&page)?.clone() {
                if m.get("@removed").is_some() {
                    io.emit(&json!({"removed":m["id"],"folder":fid}))?;
                    continue;
                }
                m["remote"] = m["id"].clone();
                m["folder"] = json!(fid);
                html_body(&mut m);
                if m.get("flag").is_some() {
                    m["flagged"] = json!(m["flag"]["flagStatus"] == "flagged");
                }
                io.emit(&json!({"message":m,"incoming":folder["role"] == "inbox"}))?;
            }
            match page["@odata.nextLink"].as_str() {
                Some(next) => path = next.to_owned(),
                None => {
                    // The last page of a delta round always carries the next cursor.
                    let cursor = page["@odata.deltaLink"].as_str().unwrap_or_default();
                    if !cursor.starts_with(&format!("{}/", g.base)) {
                        return Err("Microsoft ended the mail list without a usable sync cursor.".into());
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
        let html = mime::safe_html(content);
        m["body"] = json!({"contentType":"text","content":crate::rich::plain(&html)});
        m["html"] = json!(html);
    } else {
        m["html"] = json!("");
    }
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
        for mut odd in [json!({"subject":"x"}), json!({"body":{"contentType":"html"}}), json!({"body":null})] {
            html_body(&mut odd);
            assert!(odd.get("body").is_none() && odd.get("html").is_none(), "{odd}");
        }
    }
}
