//! Finds IMAP and SMTP settings the way Thunderbird does: the provider's own
//! autoconfig file, then its .well-known copy, then Mozilla's ISPDB.
use super::net;
use crate::Result;
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Map, Value};
use std::time::{Duration, Instant};

const LIMIT: u64 = 200_000;

fn valid_domain(domain: &str) -> bool {
    let labels: Vec<&str> = domain.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| {
            (1..=63).contains(&l.len())
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
}
/// Reads one autoconfig document. Plain-text servers are never offered.
pub fn parse(xml: &str, email: &str) -> Option<Map<String, Value>> {
    let (local, domain) = email.rsplit_once('@')?;
    let doc = roxmltree::Document::parse(xml).ok()?;
    let mut found = Map::new();
    for (tag, kind, prefix) in [("incomingServer", "imap", "imap"), ("outgoingServer", "smtp", "smtp")] {
        for server in doc.descendants().filter(|n| n.has_tag_name(tag)) {
            if server.attribute("type") != Some(kind) {
                continue;
            }
            let text = |name: &str| {
                server
                    .children()
                    .find(|c| c.has_tag_name(name))
                    .and_then(|c| c.text())
                    .unwrap_or("")
                    .trim()
                    .to_owned()
            };
            let socket = text("socketType").to_uppercase();
            if socket != "SSL" && socket != "STARTTLS" {
                continue;
            }
            let user = text("username");
            let user = if user.is_empty() { "%EMAILADDRESS%".into() } else { user };
            found.insert(format!("{prefix}Host"), json!(text("hostname")));
            found.insert(format!("{prefix}Port"), json!(text("port")));
            found.insert(format!("{prefix}Tls"), json!(if socket == "SSL" { "TLS" } else { "STARTTLS" }));
            found.insert(
                "username".into(),
                json!(user
                    .replace("%EMAILADDRESS%", email)
                    .replace("%EMAILLOCALPART%", local)
                    .replace("%EMAILDOMAIN%", domain)),
            );
            break;
        }
    }
    let has = |k: &str| found.get(k).and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    (has("imapHost") && has("smtpHost")).then_some(found)
}
fn fetch(agent: &ureq::Agent, url: &str, deadline: Instant) -> Option<String> {
    if Instant::now() > deadline {
        return None;
    }
    let mut r = agent.get(url).call().ok()?;
    if r.status().as_u16() != 200 {
        return None;
    }
    let bytes = r.body_mut().with_config().limit(LIMIT).read_to_vec().ok()?;
    if Instant::now() > deadline {
        return None;
    }
    String::from_utf8(bytes).ok()
}
pub fn lookup(email: &str) -> Result<Value> {
    let email = email.trim();
    let (local, domain) = email.rsplit_once('@').ok_or("Enter a valid email address.")?;
    let domain = domain.to_lowercase();
    let domain = domain.trim_matches('.');
    if local.is_empty() || !valid_domain(domain) {
        return Err("Enter a valid email address.".into());
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    let agent = net::public_http(10);
    let urls = [
        format!(
            "https://autoconfig.{domain}/mail/config-v1.1.xml?emailaddress={}",
            utf8_percent_encode(email, NON_ALPHANUMERIC)
        ),
        format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"),
        format!("https://autoconfig.thunderbird.net/v1.1/{domain}"),
    ];
    for url in &urls {
        if let Some(found) = fetch(&agent, url, deadline).and_then(|xml| parse(&xml, email)) {
            let mut v = Value::Object(found);
            v["found"] = json!(true);
            v["source"] = json!(url.split('/').nth(2).unwrap_or(""));
            return Ok(v);
        }
    }
    Ok(json!({"found":false,"imapHost":format!("imap.{domain}"),"imapPort":"993","imapTls":"TLS",
              "smtpHost":format!("smtp.{domain}"),"smtpPort":"465","smtpTls":"TLS","username":email}))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_secure_servers_and_skips_plain_ones() {
        let xml = r#"<clientConfig version="1.1"><emailProvider id="example.test">
<incomingServer type="pop3"><hostname>pop.example.test</hostname><port>995</port><socketType>SSL</socketType></incomingServer>
<incomingServer type="imap"><hostname>plain.example.test</hostname><port>143</port><socketType>plain</socketType></incomingServer>
<incomingServer type="imap"><hostname>imap.example.test</hostname><port>993</port><socketType>SSL</socketType><username>%EMAILLOCALPART%</username></incomingServer>
<outgoingServer type="smtp"><hostname>smtp.example.test</hostname><port>587</port><socketType>STARTTLS</socketType><username>%EMAILADDRESS%</username></outgoingServer>
</emailProvider></clientConfig>"#;
        let f = Value::Object(parse(xml, "ann@example.test").unwrap());
        assert_eq!(f["imapHost"], "imap.example.test");
        assert_eq!(f["imapTls"], "TLS");
        assert_eq!(f["smtpPort"], "587");
        assert_eq!(f["smtpTls"], "STARTTLS");
        assert_eq!(f["username"], "ann@example.test");
        let plain = xml.replace("<socketType>SSL</socketType><username>", "<socketType>plain</socketType><username>");
        assert!(parse(&plain, "ann@example.test").is_none());
        assert!(parse("<not xml", "ann@example.test").is_none());
    }
    #[test]
    fn rejects_bad_addresses_and_private_hosts() {
        for bad in ["", "no-at-sign", "@example.com", "a@localhost", "a@-bad.com", "a@exa mple.com"] {
            assert!(lookup(bad).is_err(), "{bad}");
        }
        // The check sits in the resolver the connection itself uses, so a
        // private address is refused before any socket opens.
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        for host in ["127.0.0.1", "localhost"] {
            let err = net::public_http(5).get(&format!("https://{host}:{port}/x")).call().unwrap_err();
            assert!(matches!(err, ureq::Error::HostNotFound), "{host}: {err}");
        }
        assert!(listener.accept().is_err(), "a private address was contacted");
    }
}
