use super::*;
use crate::{
    contacts::{card, cards, Contact},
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
        let parsed = cards(raw)?;
        if parsed.len() != 1 {
            return Err(failure().into());
        }
        let mut v = parsed[0].item();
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
    let mut req = request(if remove { "DELETE" } else { "PUT" }, &href);
    req = if id.is_empty() {
        req.header("If-None-Match", "*")
    } else {
        let tag = val(data, "/davEtag");
        if !tag.starts_with('"') || !tag.ends_with('"') {
            return Err(failure().into());
        }
        req.header("If-Match", tag)
    };
    let mut v = data["body"].clone();
    let raw = card(&Contact::from_item(&v), &val(data, "/davCard"));
    let resp = agent.run(
        req.header("Content-Type", "text/vcard; charset=utf-8")
            .body(if remove {
                vec![]
            } else {
                raw.as_bytes().to_vec()
            })?,
    )?;
    if !resp.status().is_success() {
        return Err(failure().into());
    }
    if remove {
        return io.emit(&json!({"ok":true}));
    }
    v["id"] = json!(format!("dav:{href}"));
    v["davCard"] = json!(raw);
    v["davEtag"] = json!(resp.headers().get("etag").and_then(|h| h.to_str().ok()));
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
}
