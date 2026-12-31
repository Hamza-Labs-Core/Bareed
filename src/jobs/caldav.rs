//! A CalDAV calendar home belongs to one mailbox. Keep credentials in the
//! encrypted profile and never follow a server-provided URL off that home.
use super::{checkpoint, val, Result, Store};
use crate::{i18n, provider::net};
use base64::{engine::general_purpose::STANDARD, Engine};
use roxmltree::{Document, Node};
use serde_json::{json, Value};
use url::Url;

mod series;
pub(super) mod vtodo;

fn failed() -> &'static str {
    i18n::tr("CalDAV request failed. Check the calendar home URL, credentials and permissions.")
}
fn conflict() -> &'static str {
    i18n::tr("This event changed remotely. Refresh and reopen it before editing.")
}
/// A request that got no usable answer. `status` is none when it may not have
/// arrived, or its answer was lost.
#[derive(Debug)]
struct Refused {
    status: Option<u16>,
    text: &'static str,
}
impl std::fmt::Display for Refused {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(self.text)
    }
}
impl std::error::Error for Refused {}
fn refused(status: Option<u16>, text: &'static str) -> Box<dyn std::error::Error> {
    Box::new(Refused { status, text })
}
/// The status the server refused a request with, if it did.
fn status_of(e: &(dyn std::error::Error + 'static)) -> Option<u16> {
    e.downcast_ref::<Refused>().and_then(|r| r.status)
}
fn xml(raw: &str) -> Result<Document<'_>> {
    let doc = Document::parse(raw).map_err(|_| failed())?;
    if !doc.root_element().has_tag_name(("DAV:", "multistatus")) {
        return Err(failed().into());
    }
    Ok(doc)
}
fn text(n: Node<'_, '_>, name: &str) -> String {
    n.descendants()
        .find(|e| e.has_tag_name(name))
        .and_then(|e| e.text())
        .unwrap_or_default()
        .to_owned()
}
fn ok(status: &str) -> bool {
    status
        .split_whitespace()
        .nth(1)
        .is_some_and(|s| s.starts_with('2'))
}
struct Home {
    url: Url,
    auth: String,
    agent: ureq::Agent,
}
impl Home {
    fn new(settings: &Value) -> Result<Self> {
        let mut url = Url::parse(val(settings, "/url").trim()).map_err(|_| failed())?;
        let user = val(settings, "/user");
        let password = val(settings, "/password");
        let fixture = cfg!(test) && url.scheme() == "http" && url.host_str() == Some("127.0.0.1");
        if (url.scheme() != "https" && !fixture)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
            || user.is_empty()
            || user.contains(':')
            || password.is_empty()
        {
            return Err(failed().into());
        }
        if !url.path().ends_with('/') {
            url.path_segments_mut().map_err(|_| failed())?.push("");
        }
        Ok(Self {
            url,
            auth: format!("Basic {}", STANDARD.encode(format!("{user}:{password}"))),
            agent: net::agent(
                net::http_config(60, !fixture)
                    .allow_non_standard_methods(true)
                    .build(),
            ),
        })
    }
    fn child(&self, parent: &Url, href: &str) -> Result<Url> {
        let url = parent.join(href).map_err(|_| failed())?;
        let rest = url
            .as_str()
            .strip_prefix(parent.as_str())
            .ok_or_else(failed)?
            .trim_end_matches('/');
        if rest.is_empty()
            || rest.to_ascii_lowercase().contains("%2f")
            || rest.to_ascii_lowercase().contains("%5c")
            || rest.contains('/')
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(failed().into());
        }
        Ok(url)
    }
    fn request(
        &self,
        method: &str,
        url: &Url,
        body: &str,
        tag: Option<&str>,
    ) -> Result<(String, String)> {
        super::require_connection()?;
        let mut req = ureq::http::Request::builder()
            .method(method)
            .uri(url.as_str())
            .header("Authorization", &self.auth)
            .header(
                "Content-Type",
                if method == "PUT" {
                    "text/calendar; charset=utf-8"
                } else {
                    "application/xml; charset=utf-8"
                },
            );
        if matches!(method, "PROPFIND" | "REPORT") {
            req = req.header("Depth", "1");
        }
        if let Some(tag) = tag {
            req = req.header(
                if tag == "*" {
                    "If-None-Match"
                } else {
                    "If-Match"
                },
                tag,
            );
        }
        let mut res = self
            .agent
            .run(req.body(body.as_bytes()).map_err(|_| failed())?)
            .map_err(|_| refused(None, failed()))?;
        let status = res.status().as_u16();
        tracing::debug!(method, status, "CalDAV response");
        if matches!(status, 409 | 412 | 404) && tag.is_some() {
            return Err(refused(Some(status), conflict()));
        }
        if !res.status().is_success() {
            return Err(refused(Some(status), failed()));
        }
        let etag = res
            .headers()
            .get("etag")
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_owned();
        let data = res
            .body_mut()
            .with_config()
            .limit(32 << 20)
            .read_to_string()
            .map_err(|_| refused(None, failed()))?;
        if status == 207
            && matches!(method, "PROPPATCH" | "MKCALENDAR" | "DELETE")
            && xml(&data)?
                .descendants()
                .any(|n| n.has_tag_name("status") && !ok(n.text().unwrap_or_default()))
        {
            return Err(failed().into());
        }
        Ok((data, etag))
    }
    fn sources(&self, raw: &str) -> Result<Vec<Value>> {
        let doc = xml(raw)?;
        if !doc
            .descendants()
            .any(|n| n.has_tag_name(("DAV:", "response")))
        {
            return Err(failed().into());
        }
        let mut list = vec![];
        for n in doc
            .descendants()
            .filter(|n| n.has_tag_name(("DAV:", "response")))
        {
            if n.children()
                .any(|e| e.has_tag_name("status") && !ok(e.text().unwrap_or_default()))
            {
                return Err(failed().into());
            }
            let props: Vec<_> = n
                .children()
                .filter(|p| p.has_tag_name("propstat") && ok(&text(*p, "status")))
                .collect();
            if !props.iter().any(|p| {
                p.descendants()
                    .any(|e| e.has_tag_name(("DAV:", "resourcetype")))
            }) {
                return Err(failed().into());
            }
            if !props.iter().any(|p| {
                p.descendants()
                    .any(|e| e.has_tag_name(("urn:ietf:params:xml:ns:caldav", "calendar")))
            }) {
                continue;
            }
            let mut url = self.child(&self.url, &text(n, "href"))?;
            if !url.path().ends_with('/') {
                url.path_segments_mut().map_err(|_| failed())?.push("");
            }
            let can = props.iter().any(|p| {
                p.descendants().any(|e| {
                    e.has_tag_name(("DAV:", "privilege"))
                        && e.children().any(|c| {
                            c.has_tag_name(("DAV:", "all")) || c.has_tag_name(("DAV:", "write"))
                        })
                })
            });
            let color = text(n, "calendar-color");
            let name = text(n, "displayname");
            // A server that doesn't say what a calendar holds takes everything
            // in it (RFC 4791, 5.2.3).
            let holds: Vec<String> = props
                .iter()
                .flat_map(|p| p.descendants())
                .filter(|e| e.has_tag_name(("urn:ietf:params:xml:ns:caldav", "comp")))
                .filter_map(|e| e.attribute("name").map(str::to_ascii_uppercase))
                .collect();
            let events = holds.is_empty() || holds.iter().any(|h| h == "VEVENT");
            let tasks = holds.is_empty() || holds.iter().any(|h| h == "VTODO");
            list.push(json!({"events":events,"tasks":tasks,"assumed":holds.is_empty(),"id":format!("dav:{url}"),"name":if name.is_empty(){i18n::tr("Calendar")}else{&name},"canEdit":can,"hexColor":color.get(..7).unwrap_or_default()}));
        }
        Ok(list)
    }
    fn list(&self) -> Result<Vec<Value>> {
        self.sources(&self.request("PROPFIND",&self.url,r#"<propfind xmlns="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:a="http://apple.com/ns/ical/"><prop><resourcetype/><displayname/><current-user-privilege-set/><c:supported-calendar-component-set/><a:calendar-color/></prop></propfind>"#,None)?.0)
    }
    fn collection(&self, id: &str) -> Result<Url> {
        self.child(&self.url, id.strip_prefix("dav:").ok_or_else(failed)?)
    }
    fn events(&self, c: &Value) -> Result<Vec<Value>> {
        let url = self.collection(&val(c, "/id"))?;
        let (raw,_)=self.request("REPORT",&url,r#"<c:calendar-query xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><d:prop><d:getetag/><c:calendar-data/></d:prop><c:filter><c:comp-filter name="VCALENDAR"><c:comp-filter name="VEVENT"/></c:comp-filter></c:filter></c:calendar-query>"#,None)?;
        let doc = xml(&raw)?;
        let mut rows = vec![];
        for n in doc
            .descendants()
            .filter(|e| e.has_tag_name(("DAV:", "response")))
        {
            let href = self.child(&url, &text(n, "href"))?;
            rows.extend(events_of(
                c,
                &href,
                &text(n, "calendar-data"),
                &text(n, "getetag"),
            )?);
        }
        Ok(rows)
    }
}
/// The event in a file, or the series.
fn event(c: &Value, url: &Url, raw: &str, tag: &str) -> Result<Value> {
    Ok(events_of(c, url, raw, tag)?.remove(0))
}
/// Everything a file holds: an event, or a series followed by the occurrences
/// it changes or leaves out.
fn events_of(c: &Value, url: &Url, raw: &str, tag: &str) -> Result<Vec<Value>> {
    let m = crate::invitation::read(raw.as_bytes()).ok_or_else(failed)?;
    if m.uid.is_empty() || m.start.is_none() || m.end.is_none() {
        return Err(failed().into());
    }
    let mut v = m.calendar_record();
    v["id"] = json!(format!("dav:{url}"));
    v["calendarId"] = c["id"].clone();
    v["calendarName"] = c["name"].clone();
    v["calendarColor"] = c["hexColor"].clone();
    v["davRaw"] = json!(raw);
    let mine = m.organizer.as_ref().is_some_and(|o| {
        c["own"].as_array().into_iter().flatten().any(|a| {
            a.as_str()
                .is_some_and(|a| a.eq_ignore_ascii_case(&o.address))
        })
    });
    v["@odata.etag"] = json!(tag);
    v["davReadOnly"] = json!(
        !tag.starts_with('"')
            || m.repeats && (m.extra_dates || m.recurrence().is_none())
            || m.occurrence.is_some()
            || m.organizer.is_some() && !mine
    );
    if m.organizer.is_some() {
        v["isOrganizer"] = json!(mine);
        // Answers go through the server's own calendar, not from here.
        v["responseRequested"] = json!(false);
    }
    if let Some(rule) = m.recurrence() {
        v["recurrence"] = rule;
    }
    let mut out = series::occurrences(&v, &m);
    out.insert(0, v);
    Ok(out)
}
/// The user as this server's meetings name them.
fn me(c: &Value) -> crate::invitation::Person {
    crate::invitation::Person {
        name: val(c, "/ownName"),
        address: val(c, "/own/0"),
        ..Default::default()
    }
}
/// A calendar's record with who the user is, which is never stored with it.
fn with_owner(s: &Store, account: &str, settings: &Value, c: &Value) -> Result<Value> {
    let mut c = c.clone();
    c["own"] = json!(series::own_addresses(s, account, settings)?);
    c["ownName"] = s.try_config(account)?.unwrap_or_default()["displayName"].clone();
    Ok(c)
}
pub(super) fn refresh(s: &Store, account: &str, settings: &Value) -> Result<()> {
    checkpoint()?;
    let home = Home::new(settings)?;
    let version = s.organizer_version(account, "calendar")?;
    let mut list = home.list()?;
    list.retain(|c| c["events"] != false);
    for c in &mut list {
        if let Some(fields) = c.as_object_mut() {
            for field in ["events", "tasks", "assumed"] {
                fields.remove(field);
            }
        }
    }
    let mut seen = std::collections::HashSet::new();
    let _batch = s.calendar_batch();
    for c in &list {
        checkpoint()?;
        for v in home.events(&with_owner(s, account, settings, c)?)? {
            let id = val(&v, "/id");
            s.cache_organizer(account, "calendar", &version, &id, Some(&v))?;
            seen.insert(id);
        }
    }
    s.set_calendars(account, &json!(list))?;
    s.prune_organizer(account, "calendar", &version, &seen, &|v| {
        val(v, "/calendarId").starts_with("dav:")
    })?;
    tracing::info!(
        sources = list.len(),
        events = seen.len(),
        "CalDAV refresh complete"
    );
    Ok(())
}
pub(super) fn change(settings: &Value, id: &str, action: &str, props: &Value) -> Result<()> {
    let home = Home::new(settings)?;
    let url = if action == "create" {
        home.child(&home.url, &format!("{}/", uuid::Uuid::new_v4()))?
    } else {
        home.collection(id)?
    };
    if action == "remove" {
        home.request("DELETE", &url, "", None)?;
        return Ok(());
    }
    let (method, root) = if action == "create" {
        ("MKCALENDAR", "c:mkcalendar")
    } else {
        ("PROPPATCH", "d:propertyupdate")
    };
    let mut fields = String::new();
    if let Some(name) = props["name"].as_str() {
        let name = name
            .replace('&', "&amp;")
            .replace('<', "&lt;")
            .replace('>', "&gt;");
        fields.push_str(&format!("<d:displayname>{name}</d:displayname>"));
    }
    if let Some(color) = props["color"]
        .as_str()
        .and_then(|v| crate::calendar::color(v, ""))
    {
        fields.push_str(&format!(
            "<a:calendar-color>{}FF</a:calendar-color>",
            crate::calendar::hex(color)
        ));
    }
    let body = format!(
        r#"<{root} xmlns:d="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:a="http://apple.com/ns/ical/"><d:set><d:prop>{fields}</d:prop></d:set></{root}>"#
    );
    home.request(method, &url, &body, None)?;
    Ok(())
}

// Replace only fields controlled by the editor. Keep server extensions,
// notes, VTIMEZONE and alarms intact, including folded content lines.
fn render(old: &Value, v: &mut Value, operation: &str) -> Result<String> {
    v["iCalUId"] = old
        .get("iCalUId")
        .cloned()
        .unwrap_or_else(|| json!(operation));
    v["sequence"] = json!(old["sequence"].as_i64().unwrap_or(-1).saturating_add(1));
    let fresh = crate::invitation::calendar_file(v).ok_or_else(failed)?;
    let Some(raw) = old["davRaw"].as_str() else {
        return Ok(fresh);
    };
    let mut out = String::new();
    let mut inside = false;
    let mut skip = false;
    let mut sub = false;
    for line in raw.lines() {
        if !line.starts_with([' ', '\t']) {
            skip = false;
            if line.eq_ignore_ascii_case("BEGIN:VEVENT") {
                inside = true;
                out.push_str("BEGIN:VEVENT\r\n");
                out.push_str(
                    fresh
                        .split_once("BEGIN:VEVENT\r\n")
                        .and_then(|(_, s)| s.split_once("END:VEVENT"))
                        .ok_or_else(failed)?
                        .0,
                );
                continue;
            }
            if line.eq_ignore_ascii_case("END:VEVENT") {
                inside = false;
            }
            if inside && line.starts_with("BEGIN:") {
                sub = true;
            }
            if inside && line.starts_with("END:") {
                sub = false;
            }
            if inside && !sub {
                skip = matches!(
                    line.split([';', ':'])
                        .next()
                        .unwrap_or_default()
                        .to_ascii_uppercase()
                        .as_str(),
                    "UID"
                        | "SEQUENCE"
                        | "DTSTAMP"
                        | "DTSTART"
                        | "DTEND"
                        | "DURATION"
                        | "SUMMARY"
                        | "LOCATION"
                        | "STATUS"
                        | "DESCRIPTION"
                        | "CLASS"
                        | "TRANSP"
                );
            }
        }
        if !skip {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    Ok(out)
}
pub(crate) fn write(
    settings: &Value,
    c: &Value,
    old: &Value,
    v: &mut Value,
    remove: bool,
) -> Result<()> {
    let operation = uuid::Uuid::new_v4().to_string();
    write_as(settings, c, old, v, remove, &operation)
}
/// A new event is named after `operation`, in its address and in the event,
/// so it can be found again if the answer to its create is lost.
fn write_as(
    settings: &Value,
    c: &Value,
    old: &Value,
    v: &mut Value,
    remove: bool,
    operation: &str,
) -> Result<()> {
    let home = Home::new(settings)?;
    let parent = home.collection(&val(c, "/id"))?;
    let (url, tag) = if old.is_null() && !remove {
        (home.child(&parent, &format!("{operation}.ics"))?, "*")
    } else {
        let href = old["id"]
            .as_str()
            .and_then(|s| s.strip_prefix("dav:"))
            .ok_or_else(failed)?;
        (
            home.child(&parent, href)?,
            old["@odata.etag"]
                .as_str()
                .filter(|t| t.starts_with('"'))
                .ok_or_else(|| refused(Some(412), conflict()))?,
        )
    };
    if remove {
        home.request("DELETE", &url, "", Some(tag))?;
    } else {
        let data = if series::applies(old, v) {
            series::render(old, v, operation, &me(c))?
        } else {
            render(old, v, operation)?
        };
        let (_, saved) = home.request("PUT", &url, &data, Some(tag))?;
        *v = match home.request("GET", &url, "", None) {
            Ok((raw, tag)) => event(c, &url, &raw, &tag)?,
            // A named version means the server has what it was given.
            Err(_) if saved.starts_with('"') => event(c, &url, &data, &saved)?,
            Err(_) => {
                return Err(refused(
                    None,
                    i18n::tr("Event saved. Refresh to reload the server copy."),
                ))
            }
        };
    }
    Ok(())
}

/// What the editor sets. The rest of an event stays as the server has it.
const EDITED: [&str; 15] = [
    "subject",
    "body",
    "start",
    "end",
    "isAllDay",
    "location",
    "attendees",
    "recurrence",
    "reminderMinutesBeforeStart",
    "isReminderOn",
    "categories",
    "showAs",
    "sensitivity",
    "originalStartTimeZone",
    "originalEndTimeZone",
];
pub(super) fn edited(v: &Value) -> Value {
    let mut out = json!({});
    for field in EDITED {
        if let Some(value) = v.get(field) {
            out[field] = value.clone();
        }
    }
    out
}

/// Carries out one request of the queue, and answers as the mail process does
/// for the other servers: the item, `{"conflict": status}` when the server has
/// another version, or `{"error": …}`.
pub(super) fn dispatch(s: &Store, account: &str, request: &Value) -> Result<Value> {
    match carry_out(s, account, request) {
        Err(e) if !e.is::<super::Offline>() => {
            let mut answer = json!({"error":e.to_string()});
            match e.downcast_ref::<Refused>() {
                Some(Refused { status: None, .. }) => answer["unreachable"] = json!(true),
                Some(r) => answer["status"] = json!(r.status),
                // The change itself can't be made; the server was not asked to.
                None => answer["status"] = json!(422),
            }
            Ok(answer)
        }
        answer => answer,
    }
}
fn carry_out(s: &Store, account: &str, request: &Value) -> Result<Value> {
    super::require_connection()?;
    let settings = s
        .dav_settings(account)?
        .ok_or(i18n::tr("Connect CalDAV first."))?;
    let calendar = val(request, "/calendar");
    let list = s.calendars(account)?;
    let source = list
        .iter()
        .find(|c| c["id"] == calendar && c["canEdit"] == true)
        .ok_or(i18n::tr("This calendar cannot be changed."))?;
    let source = &with_owner(s, account, &settings, source)?;
    let home = Home::new(&settings)?;
    let parent = home.collection(&calendar)?;
    let read = |url: &Url| -> Result<Option<Value>> {
        match home.request("GET", url, "", None) {
            Ok((raw, tag)) => event(source, url, &raw, &tag).map(Some),
            Err(e) if matches!(status_of(e.as_ref()), Some(404 | 410)) => Ok(None),
            Err(e) => Err(e),
        }
    };
    let id = val(request, "/id");
    let conflicted = |e: Box<dyn std::error::Error>| match status_of(e.as_ref()) {
        Some(status @ (404 | 409 | 412)) => Ok(json!({"conflict":status})),
        _ => Err(e),
    };
    if request["occurrence"].is_object() {
        let master = val(&request["occurrence"], "/master");
        let url = home.child(&parent, master.strip_prefix("dav:").ok_or_else(failed)?)?;
        let Some(old) = read(&url)? else {
            return Ok(json!({"conflict":404}));
        };
        let tag = old["@odata.etag"].as_str().unwrap_or_default();
        if old["@odata.etag"] != request["etag"] || !tag.starts_with('"') {
            return Ok(json!({"conflict":412}));
        }
        let data = series::changed(&old, request, &edited(&request["body"]), &me(source))?;
        let Some(data) = data else {
            return match home.request("DELETE", &url, "", Some(tag)) {
                Ok(_) => {
                    super::meetings::drop_occurrences(s, account, &master)?;
                    s.remove(account, "calendar", &master)?;
                    Ok(json!({"ok":true}))
                }
                Err(e) => conflicted(e),
            };
        };
        let saved = match home.request("PUT", &url, &data, Some(tag)) {
            Ok((_, saved)) => saved,
            Err(e) => return conflicted(e),
        };
        let records = match home.request("GET", &url, "", None) {
            Ok((raw, tag)) => match events_of(source, &url, &raw, &tag) {
                Ok(records) => records,
                // Written it is, whatever came back.
                Err(_) => events_of(source, &url, &data, &saved)?,
            },
            Err(_) => events_of(source, &url, &data, &saved)?,
        };
        tracing::info!(
            event = "calendar.occurrence.written",
            provider = "caldav",
            remove = request["remove"] == true,
            exceptions = records.len().saturating_sub(1)
        );
        // The file is one version: its series and occurrences change together.
        let _batch = s.calendar_batch();
        super::meetings::drop_occurrences(s, account, &master)?;
        let mut answer = json!({"ok":true});
        for record in records {
            if record["id"] == id {
                answer = record.clone();
            }
            s.save_item(account, "calendar", record)?;
        }
        return Ok(answer);
    }
    if id.is_empty() {
        let operation = val(request, "/operation");
        uuid::Uuid::parse_str(&operation).map_err(|_| failed())?;
        let url = home.child(&parent, &format!("{operation}.ics"))?;
        if request["probe"] == true {
            return Ok(json!({"item":read(&url)?}));
        }
        let mut v = edited(&request["body"]);
        return match write_as(&settings, source, &Value::Null, &mut v, false, &operation) {
            Ok(()) => Ok(v),
            // It is there already: an earlier try went through.
            Err(e) if status_of(e.as_ref()) == Some(412) => read(&url)?.ok_or(e),
            Err(e) => Err(e),
        };
    }
    let url = home.child(&parent, id.strip_prefix("dav:").ok_or_else(failed)?)?;
    if request["current"] == true {
        return Ok(match read(&url)? {
            Some(item) => json!({"item":item}),
            None => json!({"missing":true}),
        });
    }
    if request["remove"] == true {
        let old = json!({"id":id,"@odata.etag":request["etag"]});
        return match write_as(&settings, source, &old, &mut Value::Null, true, "") {
            Ok(()) => Ok(json!({"ok":true})),
            Err(e) => conflicted(e),
        };
    }
    // Only what the user edited is written over the event as it is there.
    let Some(old) = read(&url)? else {
        return Ok(json!({"conflict":404}));
    };
    if old["@odata.etag"] != request["etag"] {
        return Ok(json!({"conflict":412}));
    }
    let mut v = old.clone();
    if let (Some(v), Some(changes)) = (v.as_object_mut(), edited(&request["body"]).as_object()) {
        v.extend(changes.clone());
    }
    match write_as(&settings, source, &old, &mut v, false, "") {
        Ok(()) => Ok(v),
        Err(e) => conflicted(e),
    }
}

#[cfg(test)]
mod sync_tests;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn remote_refresh_and_conditional_writes_across_two_calendars() {
        let files = std::sync::Arc::new(std::sync::Mutex::new(std::collections::HashMap::<
            String,
            String,
        >::new()));
        let server = files.clone();
        let (base, log) = crate::provider::fixtures::http_with_headers(move |r| {
            let mut files = server.lock().unwrap();
            let headers = r.headers.to_ascii_lowercase();
            match r.method.as_str() {
                "PROPFIND" => {
                    let rows=["one","two"].map(|id|format!(r#"<response><href>/home/{id}/</href><propstat><prop><resourcetype><c:calendar/></resourcetype><displayname>{id}</displayname><current-user-privilege-set><privilege><write/></privilege></current-user-privilege-set></prop><status>HTTP/1.1 200 OK</status></propstat></response>"#)).join("");
                    (
                        207,
                        vec![],
                        format!(
                            r#"<multistatus xmlns="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">{rows}</multistatus>"#
                        ),
                    )
                }
                "REPORT" => {
                    let rows=files.iter().filter(|(path,_)|path.starts_with(r.path.as_str())).map(|(path,data)|format!(r#"<response><href>{path}</href><propstat><prop><getetag>"remote"</getetag><c:calendar-data><![CDATA[{data}]]></c:calendar-data></prop><status>HTTP/1.1 200 OK</status></propstat></response>"#)).collect::<Vec<_>>().join("");
                    (
                        207,
                        vec![],
                        format!(
                            r#"<multistatus xmlns="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav">{rows}</multistatus>"#
                        ),
                    )
                }
                "PUT"
                    if headers.contains("if-none-match: *")
                        || headers.contains("if-match: \"saved\"") =>
                {
                    files.insert(r.path.clone(), r.body.clone());
                    (201, vec![], String::new())
                }
                "GET" => (
                    200,
                    vec![("ETag".into(), "\"saved\"".into())],
                    files[&r.path].clone(),
                ),
                _ => (412, vec![], String::new()),
            }
        });
        let settings = json!({"url":format!("{base}/home/"),"user":"u","password":"p"});
        let tmp = tempfile::tempdir().unwrap();
        let s = Store::open(tmp.path()).unwrap();
        refresh(&s, "a", &settings).unwrap();
        let calendars = s.calendars("a").unwrap();
        assert_eq!(calendars.len(), 2);
        for c in &calendars {
            let mut v = json!({"subject":"Created","start":{"dateTime":"2026-12-01T08:00:00","timeZone":"UTC"},"end":{"dateTime":"2026-12-01T09:00:00","timeZone":"UTC"}});
            write(&settings, c, &Value::Null, &mut v, false).unwrap();
            let old = v.clone();
            v["subject"] = json!("Edited");
            write(&settings, c, &old, &mut v, false).unwrap();
        }
        for raw in files.lock().unwrap().values_mut() {
            *raw = raw.replace("SUMMARY:Edited", "SUMMARY:Remote");
        }
        refresh(&s, "a", &settings).unwrap();
        let events = s.events("a").unwrap();
        assert_eq!(events.len(), 2);
        for old in &events {
            assert_eq!(old["subject"], "Remote");
            let c = calendars
                .iter()
                .find(|c| c["id"] == old["calendarId"])
                .unwrap();
            assert!(write(&settings, c, old, &mut old.clone(), false).is_err());
        }
        assert_eq!(
            log.lock()
                .unwrap()
                .iter()
                .filter(|r| r.method == "PUT")
                .count(),
            6
        );
    }
    #[test]
    fn home_confines_hrefs_and_requires_explicit_write_privilege() {
        let home = Home::new(&json!({"url":"https://dav.example/home/","user":"u","password":"p"}))
            .unwrap();
        assert!(home.child(&home.url, "https://other.example/a/").is_err());
        assert!(home.child(&home.url, "../other/").is_err());
        let raw = r#"<multistatus xmlns="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav"><response><href>/home/work/</href><propstat><prop><resourcetype><c:calendar/></resourcetype><displayname>Team 42</displayname><current-user-privilege-set><privilege><write/></privilege></current-user-privilege-set></prop><status>HTTP/1.1 200 OK</status></propstat></response></multistatus>"#;
        assert_eq!(home.sources(raw).unwrap()[0]["canEdit"], true);
        assert_eq!(
            home.sources(&raw.replace("<write/>", "<read/>")).unwrap()[0]["canEdit"],
            false
        );
    }
    #[test]
    fn two_calendars_round_trip_and_keep_remote_fields() {
        for cal in ["one", "two"] {
            let c = json!({"id":format!("dav:https://dav.example/{cal}/"),"name":cal});
            let url = Url::parse(&format!("https://dav.example/{cal}/sample.ics")).unwrap();
            let mut draft = json!({"subject":"عمل 42","start":{"dateTime":"2026-12-01T08:00:00","timeZone":"UTC"},"end":{"dateTime":"2026-12-01T09:00:00","timeZone":"UTC"}});
            let raw = render(&Value::Null, &mut draft, "one")
                .unwrap()
                .replace("END:VEVENT", "DESCRIPTION:Keep me\r\nEND:VEVENT");
            let before = event(&c, &url, &raw, "\"1\"").unwrap();
            assert_eq!(before["calendarId"], c["id"]);
            assert_eq!(before["body"]["content"], "Keep me");
            draft = before.clone();
            draft["subject"] = json!("Changed");
            let updated = render(&before, &mut draft, "").unwrap();
            assert_eq!(updated.matches("DESCRIPTION:Keep me").count(), 1);
            draft["body"]["content"] = json!("Updated agenda");
            draft["sensitivity"] = json!("private");
            draft["showAs"] = json!("free");
            let updated = render(&before, &mut draft, "").unwrap();
            assert_eq!(updated.matches("DESCRIPTION:").count(), 1);
            let after = event(&c, &url, &updated, "\"2\"").unwrap();
            assert_eq!(after["iCalUId"], before["iCalUId"]);
            assert_eq!(after["subject"], "Changed");
            assert_eq!(after["body"]["content"], "Updated agenda");
            assert_eq!(after["sensitivity"], "private");
            assert_eq!(after["showAs"], "free");
            assert_ne!(
                crate::calendar::revision(&before),
                crate::calendar::revision(&after)
            );
            assert_eq!(event(&c, &url, &raw, "").unwrap()["davReadOnly"], true);
        }
    }
}
