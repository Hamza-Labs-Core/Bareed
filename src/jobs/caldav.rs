//! A CalDAV calendar home belongs to one mailbox. Keep credentials in the
//! encrypted profile and never follow a server-provided URL off that home.
use super::{val, Result, Store};
use crate::{i18n, provider::net};
use base64::{engine::general_purpose::STANDARD, Engine};
use roxmltree::{Document, Node};
use serde_json::{json, Value};
use url::Url;

fn failed() -> &'static str {
    i18n::tr("CalDAV request failed. Check the calendar home URL, credentials and permissions.")
}
fn conflict() -> &'static str {
    i18n::tr("This event changed remotely. Refresh and reopen it before editing.")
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
            .map_err(|_| failed())?;
        let status = res.status().as_u16();
        tracing::debug!(method, status, "CalDAV response");
        if matches!(status, 409 | 412 | 404) && tag.is_some() {
            return Err(conflict().into());
        }
        if !res.status().is_success() {
            return Err(failed().into());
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
            .map_err(|_| failed())?;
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
            list.push(json!({"id":format!("dav:{url}"),"name":if name.is_empty(){i18n::tr("Calendar")}else{&name},"canEdit":can,"hexColor":color.get(..7).unwrap_or_default()}));
        }
        Ok(list)
    }
    fn list(&self) -> Result<Vec<Value>> {
        self.sources(&self.request("PROPFIND",&self.url,r#"<propfind xmlns="DAV:" xmlns:c="urn:ietf:params:xml:ns:caldav" xmlns:a="http://apple.com/ns/ical/"><prop><resourcetype/><displayname/><current-user-privilege-set/><a:calendar-color/></prop></propfind>"#,None)?.0)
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
            rows.push(event(
                c,
                &href,
                &text(n, "calendar-data"),
                &text(n, "getetag"),
            )?);
        }
        Ok(rows)
    }
}
fn event(c: &Value, url: &Url, raw: &str, tag: &str) -> Result<Value> {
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
    v["@odata.etag"] = json!(tag);
    v["davReadOnly"] = json!(
        !tag.starts_with('"')
            || m.repeats
            || m.occurrence.is_some()
            || !m.attendees.is_empty()
            || m.organizer.is_some()
    );
    if let Some(rule) = m.recurrence() {
        v["recurrence"] = rule;
    }
    Ok(v)
}
pub(super) fn refresh(s: &Store, account: &str, settings: &Value) -> Result<()> {
    let home = Home::new(settings)?;
    let version = s.organizer_version(account, "calendar")?;
    let list = home.list()?;
    let mut seen = std::collections::HashSet::new();
    let _batch = s.calendar_batch();
    for c in &list {
        for v in home.events(c)? {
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
fn render(old: &Value, v: &mut Value) -> Result<String> {
    if v["recurrence"].is_object() || v["attendees"].as_array().is_some_and(|a| !a.is_empty()) {
        return Err(
            i18n::tr("Use the CalDAV provider to edit invitations or recurring events.").into(),
        );
    }
    v["iCalUId"] = old
        .get("iCalUId")
        .cloned()
        .unwrap_or_else(|| json!(uuid::Uuid::new_v4().to_string()));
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
    let home = Home::new(settings)?;
    let parent = home.collection(&val(c, "/id"))?;
    let (url, tag) = if old.is_null() && !remove {
        (
            home.child(&parent, &format!("{}.ics", uuid::Uuid::new_v4()))?,
            "*",
        )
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
                .ok_or_else(conflict)?,
        )
    };
    if remove {
        home.request("DELETE", &url, "", Some(tag))?;
    } else {
        let data = render(old, v)?;
        home.request("PUT", &url, &data, Some(tag))?;
        let (raw, tag) = home
            .request("GET", &url, "", None)
            .map_err(|_| i18n::tr("Event saved. Refresh to reload the server copy."))?;
        *v = event(c, &url, &raw, &tag)?;
    }
    Ok(())
}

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
            let raw = render(&Value::Null, &mut draft)
                .unwrap()
                .replace("END:VEVENT", "DESCRIPTION:Keep me\r\nEND:VEVENT");
            let before = event(&c, &url, &raw, "\"1\"").unwrap();
            assert_eq!(before["calendarId"], c["id"]);
            assert_eq!(before["body"]["content"], "Keep me");
            draft = before.clone();
            draft["subject"] = json!("Changed");
            let updated = render(&before, &mut draft).unwrap();
            assert_eq!(updated.matches("DESCRIPTION:Keep me").count(), 1);
            draft["body"]["content"] = json!("Updated agenda");
            draft["sensitivity"] = json!("private");
            draft["showAs"] = json!("free");
            let updated = render(&before, &mut draft).unwrap();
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
