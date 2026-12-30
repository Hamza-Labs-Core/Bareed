use super::*;
use crate::{
    contacts::{card, cards, same_card, updated_card, Contact},
    i18n,
};
use base64::Engine;

fn failure() -> &'static str {
    i18n::tr("CardDAV sync failed. Check the address book URL and refresh before editing.")
}
fn resource(book: &url::Url, href: &str) -> Result<url::Url> {
    let url = book.join(href).map_err(|_| failure())?;
    if !same_origin(book, &url)
        || !url.path().starts_with(book.path())
        || url.path() == book.path()
        || url.query().is_some()
        || url.fragment().is_some()
        || !url.username().is_empty()
        || url.password().is_some()
    {
        return Err(failure().into());
    }
    Ok(url)
}
fn single(raw: &str) -> Result<Contact> {
    let mut parsed = cards(raw)?;
    if parsed.len() != 1 {
        return Err(failure().into());
    }
    parsed.pop().ok_or_else(|| failure().into())
}
fn tag_of<T>(resp: &ureq::http::Response<T>) -> Option<String> {
    let tag = resp.headers().get("etag")?;
    tag.to_str().ok().map(|t| t.trim().to_owned())
}
/// `If-Match` needs a strong tag: a weak one never matches (RFC 9110 13.1.1).
/// Between its quotes stand only the characters of section 8.8.3.
fn strong(tag: &str) -> bool {
    tag.strip_prefix('"')
        .and_then(|rest| rest.strip_suffix('"'))
        .is_some_and(|inner| {
            let mut bytes = inner.bytes();
            bytes.all(|b| b == 0x21 || (0x23..=0x7e).contains(&b) || b >= 0x80)
        })
}
fn parse(book: &url::Url, xml: &str) -> Result<Vec<Value>> {
    let doc = roxmltree::Document::parse(xml).map_err(|_| failure())?;
    let root = doc.root_element();
    if !root.has_tag_name(("DAV:", "multistatus")) {
        return Err(failure().into());
    }
    if root.children().any(|node| {
        node.is_element()
            && !node.has_tag_name(("DAV:", "response"))
            && !node.has_tag_name(("DAV:", "sync-token"))
    }) {
        return Err(failure().into());
    }
    let mut rows = vec![];
    for node in root
        .children()
        .filter(|n| n.has_tag_name(("DAV:", "response")))
    {
        let get = |name: &str| {
            node.descendants()
                .find(|n| n.is_element() && n.tag_name().name() == name)
                .and_then(|n| n.text())
                .ok_or_else(failure)
        };
        let href = resource(book, get("href")?)?;
        let raw = get("address-data")?;
        let mut v = single(raw)?.item();
        v["id"] = json!(format!("dav:{href}"));
        v["davCard"] = json!(raw);
        v["davEtag"] = json!(get("getetag")?);
        rows.push(v)
    }
    Ok(rows)
}
pub(super) fn run(io: &mut Io, config: &Value, env: &Env, data: &Value) -> Result<()> {
    let configured = val(config, "/carddavUrl");
    let raw = configured.trim();
    let user = val(config, "/username");
    let pass = val(config, "/password");
    let origin = url::Url::parse(&if raw.contains("://") {
        raw.to_owned()
    } else {
        format!("https://{raw}")
    })
    .map_err(|_| failure())?;
    let target = if !raw.contains("://") || raw.ends_with("/.well-known/carddav") {
        match super::discover_carddav_addressbook(raw, &user, &pass, env)? {
            CardDavDiscovery::AddressBook(url) => url,
            _ => return Err(failure().into()),
        }
    } else {
        raw.to_owned()
    };
    let book =
        url::Url::parse(&format!("{}/", target.trim_end_matches('/'))).map_err(|_| failure())?;
    if !same_origin(&origin, &book)
        || (env.https_only && book.scheme() != "https")
        || !book.username().is_empty()
        || book.password().is_some()
        || book.query().is_some()
        || book.fragment().is_some()
    {
        return Err(failure().into());
    }
    let auth = base64::engine::general_purpose::STANDARD.encode(format!("{user}:{pass}"));
    let agent = carddav_agent(env);
    let request = |method: &str, url: &url::Url| {
        ureq::http::Request::builder()
            .method(method)
            .uri(url.as_str())
            .header("Authorization", format!("Basic {auth}"))
    };
    if data["op"] == "list-organizer" {
        let query = r#"<C:addressbook-query xmlns:D="DAV:" xmlns:C="urn:ietf:params:xml:ns:carddav"><D:prop><D:getetag/><C:address-data/></D:prop><C:filter/></C:addressbook-query>"#;
        let mut resp = agent.run(
            request("REPORT", &book)
                .header("Depth", "1")
                .header("Content-Type", "application/xml; charset=utf-8")
                .body(query.as_bytes().to_vec())?,
        )?;
        if resp.status().as_u16() != 207 {
            return Err(failure().into());
        }
        let xml = resp
            .body_mut()
            .with_config()
            .limit(32 * 1024 * 1024)
            .read_to_string()?;
        let rows = parse(&book, &xml)?;
        tracing::debug!(count = rows.len(), "CardDAV contacts received");
        for item in rows {
            io.emit(&json!({"item":item}))?
        }
        return io.emit(&json!({"ok":true}));
    }
    let id = val(data, "/id");
    let remove = data["remove"] == true;
    let href = if id.is_empty() && !remove {
        resource(&book, &format!("{}.vcf", uuid::Uuid::new_v4()))?
    } else {
        resource(&book, id.strip_prefix("dav:").ok_or_else(failure)?)?
    };
    // The card as the server has it now, or none if it is gone.
    let read = || -> Result<Option<(String, Option<String>)>> {
        let mut resp = agent.run(request("GET", &href).body(())?)?;
        match resp.status().as_u16() {
            200 => {}
            404 | 410 => return Ok(None),
            _ => return Err(failure().into()),
        }
        let tag = tag_of(&resp);
        let raw = resp
            .body_mut()
            .with_config()
            .limit(32 * 1024 * 1024)
            .read_to_string()?;
        Ok(Some((raw, tag)))
    };
    let old = val(data, "/davCard");
    let mut tag = Some(val(data, "/davEtag").trim().to_owned()).filter(|t| strong(t));
    if remove {
        let merged = data["merged"] == true;
        // This process has no log. The job names the reason in its own.
        let mut refuse =
            |reason: &str, status: u16| io.emit(&json!({"refused":reason,"status":status}));
        if tag.is_none() {
            // Some servers don't name the version an edit made. A merged
            // duplicate can still go if it is the card the user saw.
            if !merged {
                return Err(failure().into());
            }
            let Some((now, current)) = read()? else {
                return io.emit(&json!({"ok":true}));
            };
            // The fields alone don't show a new photo or another program's
            // changes, which would be lost with the card.
            if old.is_empty() || single(&now)? != single(&old)? || !same_card(&now, &old) {
                return refuse("changed", 200);
            }
            // Without a version to name, a change made after this read would
            // be deleted too.
            let unnamed = if current.is_some() {
                "weak_etag"
            } else {
                "missing_etag"
            };
            tag = current.filter(|t| strong(t));
            if tag.is_none() {
                return refuse(unnamed, 200);
            }
        }
        let tag = tag.ok_or_else(failure)?;
        let req = request("DELETE", &href).header("If-Match", tag);
        let status = agent.run(req.body(())?)?.status();
        let gone = merged && matches!(status.as_u16(), 404 | 410);
        if !status.is_success() && !gone {
            if merged {
                return refuse("rejected", status.as_u16());
            }
            return Err(failure().into());
        }
        return io.emit(&json!({"ok":true}));
    }
    let body = &data["body"];
    let (req, mut raw) = if id.is_empty() {
        let req = request("PUT", &href).header("If-None-Match", "*");
        (req, card(&Contact::from_item(body), ""))
    } else {
        let tag = tag.ok_or_else(failure)?;
        let req = request("PUT", &href).header("If-Match", tag);
        (req, updated_card(&old, &data["davSeen"], body)?)
    };
    let resp = agent.run(
        req.header("Content-Type", "text/vcard; charset=utf-8")
            .body(raw.as_bytes().to_vec())?,
    )?;
    let status = resp.status();
    let verify = data["verify"] == true;
    tracing::debug!(
        event = "carddav.saved",
        status = status.as_u16(),
        created = id.is_empty(),
        verify
    );
    if !status.is_success() {
        return Err(failure().into());
    }
    let mut tag = tag_of(&resp);
    if verify {
        // A server may accept a card and store less of it.
        (raw, tag) = read()?.ok_or_else(failure)?;
    }
    // Report what the card holds, never what was asked for.
    let mut v = single(&raw)?.item();
    v["id"] = json!(format!("dav:{href}"));
    v["davCard"] = json!(raw);
    v["davEtag"] = json!(tag);
    io.emit(&v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn failed_or_foreign_resources_never_count_as_a_complete_book() {
        let book = url::Url::parse("https://example.test/dav/").unwrap();
        assert!(resource(&book, "https://other.test/dav/item.vcf").is_err());
        assert!(resource(&book, "../another/item.vcf").is_err());
        assert!(parse(&book,r#"<multistatus xmlns="DAV:"><response><href>/dav/item.vcf</href><status>HTTP/1.1 403 Forbidden</status></response></multistatus>"#).is_err());
        assert!(parse(&book, "<html/>").is_err());
    }

    #[test]
    fn only_a_whole_strong_tag_can_guard_a_change() {
        for tag in ["\"\"", "\"b-2\"", "\"W/x\"", "\"é1\"", "\"C=123@U=abc\""] {
            assert!(strong(tag), "{tag:?}");
        }
        for tag in [
            "",
            "\"",
            "b-2",
            "W/\"b-2\"",
            "w/\"b-2\"",
            "\"b-2",
            "\"a\", \"b\"",
            "\"a\tb\"",
            "\"é 1\"",
            "\"a\u{7f}\"",
            "*",
        ] {
            assert!(!strong(tag), "{tag:?}");
        }
        let resp = ureq::http::Response::builder()
            .header("ETag", "  \"b-2\" ")
            .body(())
            .unwrap();
        assert_eq!(tag_of(&resp).as_deref(), Some("\"b-2\""));
    }
}
