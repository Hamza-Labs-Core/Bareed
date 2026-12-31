//! Finds IMAP and SMTP settings the way Thunderbird does: the provider's own
//! autoconfig file, then its .well-known copy, then Mozilla's ISPDB.
use super::net;
use crate::{store::val, Result};
use percent_encoding::{utf8_percent_encode, NON_ALPHANUMERIC};
use serde_json::{json, Map, Value};
use std::net::IpAddr;
use std::time::{Duration, Instant};

pub const POP: &str = "POP3";
pub const EXCHANGE: &str = "On-premises Exchange";

pub fn guidance(kind: &str) -> &'static str {
    crate::i18n::tr(if kind == POP {
        "POP3 downloads messages without syncing folders and changes. Bareed requires IMAP. Use IMAP if your provider supports it."
    } else {
        "Bareed uses Microsoft Graph for Microsoft 365 cloud mail. It cannot connect to on-premises Exchange or EWS. Ask your administrator about IMAP."
    })
}

pub fn unsupported(raw: &str, port: &str) -> Option<&'static str> {
    let raw = raw.trim().to_ascii_lowercase();
    if matches!(port.trim().parse::<u16>(), Ok(110 | 995)) { return Some(POP); }
    let url = url::Url::parse(&if raw.contains("://") { raw.clone() } else { format!("https://{raw}") }).ok()?;
    let host = url.host_str()?.trim_end_matches('.');
    if matches!(url.scheme(), "pop" | "pop3" | "pop3s") || matches!(url.port(), Some(110 | 995))
        || matches!(host.split('.').next(), Some("pop" | "pop3")) {
        Some(POP)
    } else if matches!(url.scheme(), "ews" | "exchange") || super::graph::on_premises(host, url.path()) {
        Some(EXCHANGE)
    } else { None }
}

fn legacy_xml(xml: &str) -> Option<&'static str> {
    let doc = roxmltree::Document::parse(xml).ok()?;
    for n in doc.descendants().filter(|n| n.is_element()) {
        if n.has_tag_name("incomingServer") {
            match n.attribute("type").unwrap_or("").to_ascii_lowercase().as_str() {
                "pop" | "pop3" => return Some(POP),
                "imap" if n.children().any(|child| child.has_tag_name("port")
                    && matches!(child.text().unwrap_or("").trim(), "110" | "995")) => return Some(POP),
                "exchange" | "ews" | "exchange-ews" => return Some(EXCHANGE),
                _ => {}
            }
        }
        if matches!(n.tag_name().name(), "EwsUrl" | "ASUrl" | "hostname") {
            if let Some(kind) = unsupported(n.text().unwrap_or(""), "") { return Some(kind); }
        }
    }
    None
}

const LIMIT: u64 = 200_000;
const ISPDB_HOST: &str = "autoconfig.thunderbird.net";

const NON_PUBLIC_SUFFIXES: &[&str] = &[
    ".localhost",
    ".local",
    ".internal",
    ".localdomain",
    ".lan",
    ".home",
    ".arpa",
    ".intranet",
    ".corp",
    ".invalid",
];

fn valid_domain(domain: &str) -> bool {
    let labels: Vec<&str> = domain.split('.').collect();
    labels.len() >= 2
        && labels.iter().all(|l| {
            (1..=63).contains(&l.len())
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
        })
        // A DNS TLD is never all digits; this also rejects numeric IPv4 shorthands like 127.1.
        && labels.last().is_some_and(|tld| !tld.bytes().all(|b| b.is_ascii_digit()))
}

/// Validates and normalizes a mail server hostname from an autoconfig file.
/// Refuses IP literals (v4 or v6) and non-public/local hostnames.
pub fn valid_public_host(raw: &str) -> Option<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed.len() > 253
        || trimmed.starts_with('.')
        || trimmed.ends_with('.')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return None;
    }
    let unbracketed = trimmed.trim_start_matches('[').trim_end_matches(']');
    if unbracketed.parse::<IpAddr>().is_ok() {
        return None;
    }
    let ascii = idna::domain_to_ascii(trimmed).ok()?.to_ascii_lowercase();
    if ascii.parse::<IpAddr>().is_ok() || !valid_domain(&ascii) {
        return None;
    }
    if ascii == "localhost"
        || NON_PUBLIC_SUFFIXES.iter().any(|suffix| ascii.ends_with(suffix))
    {
        return None;
    }
    Some(ascii)
}

/// Validates a TCP port from an autoconfig file: decimal 1..=65535 only.
pub fn valid_port(raw: &str) -> Option<u16> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || !trimmed.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let port: u16 = trimmed.parse().ok()?;
    (port >= 1).then_some(port)
}

fn registrable_domain(host: &str) -> String {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    if let Some(d) = psl::domain_str(&host) {
        if d.contains('.') {
            return d.to_owned();
        }
    }
    let parts: Vec<&str> = host.split('.').collect();
    if parts.len() >= 2 {
        format!("{}.{}", parts[parts.len() - 2], parts[parts.len() - 1])
    } else {
        host
    }
}

/// True when `host` belongs to the same registrable domain as `email_domain`.
pub fn same_domain(host: &str, email_domain: &str) -> bool {
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    let email_domain = email_domain.trim().trim_end_matches('.').to_ascii_lowercase();
    !host.is_empty()
        && !email_domain.is_empty()
        && (host == email_domain
            || host.ends_with(&format!(".{email_domain}"))
            || registrable_domain(&host) == registrable_domain(&email_domain))
}

/// Returns distinct server hosts that are outside both the email's domain and
/// any matching ISPDB entry.
pub fn outside_hosts(
    imap_host: &str,
    smtp_host: &str,
    email: &str,
    ispdb_hosts: Option<&[String]>,
) -> Vec<String> {
    let Some((_, email_domain)) = email.trim().rsplit_once('@') else {
        return vec![];
    };
    let mut out = Vec::new();
    for host in [imap_host, smtp_host] {
        let normalized = host.trim().trim_end_matches('.').to_ascii_lowercase();
        if normalized.is_empty() {
            continue;
        }
        let in_email_domain = same_domain(&normalized, email_domain);
        let in_ispdb = ispdb_hosts
            .is_some_and(|list| list.iter().any(|h| h.eq_ignore_ascii_case(&normalized)));
        if !in_email_domain && !in_ispdb && !out.iter().any(|h: &String| h == &normalized) {
            out.push(normalized);
        }
    }
    out
}

/// Formats the account setup note for an autoconfig result, naming the exact
/// IMAP and SMTP hosts the password will be sent to and noting (without
/// blocking) any host outside both the email domain and the ISPDB entry.
pub fn setup_note(settings: &Value, email: &str) -> String {
    current_setup_note(settings, email)
}

/// Computes the live account setup status note directly from the form values
/// `Connect` will actually use (`imapHost`, `smtpHost`, `email`), so editing a
/// host in Server settings immediately updates where the password will go and
/// whether any host sits outside the email domain and ISPDB entry.
pub fn current_setup_note(values: &Value, fallback_email: &str) -> String {
    let email = val(values, "/email");
    let email = if email.trim().is_empty() {
        fallback_email
    } else {
        email.as_str()
    };
    let imap = val(values, "/imapHost").trim().to_owned();
    let smtp = val(values, "/smtpHost").trim().to_owned();
    if imap.is_empty() || smtp.is_empty() {
        if values["autoconfigFailed"] == true
            && val(values, "/autoconfigImapHost").is_empty()
            && val(values, "/autoconfigSmtpHost").is_empty()
        {
            return crate::i18n::tr(
                "Couldn't find settings for this address automatically. These are common defaults; check them with your email provider.",
            )
            .to_owned();
        }
        return crate::i18n::tr(
            "Enter the incoming (IMAP) and outgoing (SMTP) server names from your email provider, then your password.",
        )
        .to_owned();
    }
    let safe_imap = crate::bidi::safe_identity(&imap);
    let safe_smtp = crate::bidi::safe_identity(&smtp);

    let orig_email = val(values, "/autoconfigEmail").trim().to_owned();
    let same_email = orig_email.is_empty() || orig_email.eq_ignore_ascii_case(email.trim());
    let orig_imap = val(values, "/autoconfigImapHost");
    let orig_smtp = val(values, "/autoconfigSmtpHost");
    let unchanged_autoconfig = values["found"] == true
        && same_email
        && (orig_imap.is_empty() || orig_imap.eq_ignore_ascii_case(&imap))
        && (orig_smtp.is_empty() || orig_smtp.eq_ignore_ascii_case(&smtp));
    let unchanged_guess = values["autoconfigFailed"] == true
        && same_email
        && orig_imap.eq_ignore_ascii_case(&imap)
        && orig_smtp.eq_ignore_ascii_case(&smtp);

    let mut note = if unchanged_autoconfig && !val(values, "/source").is_empty() {
        let source = crate::bidi::safe_identity(&val(values, "/source"));
        if imap.eq_ignore_ascii_case(&smtp) {
            crate::i18n::tr2(
                "Found settings published by {}. Your password will be sent to {}.",
                &source,
                &safe_imap,
            )
        } else {
            crate::i18n::tr_fmt(
                "Found settings published by {}. Your password will be sent to {} (IMAP) and {} (SMTP).",
                &[&source, &safe_imap, &safe_smtp],
            )
        }
    } else if unchanged_guess {
        let base = crate::i18n::tr(
            "Couldn't find settings for this address automatically. These are common defaults; check them with your email provider.",
        );
        let dest = if imap.eq_ignore_ascii_case(&smtp) {
            crate::i18n::tr1("Your password will be sent to {}.", &safe_imap)
        } else {
            crate::i18n::tr2(
                "Your password will be sent to {} (IMAP) and {} (SMTP).",
                &safe_imap,
                &safe_smtp,
            )
        };
        format!("{base} {dest}")
    } else if imap.eq_ignore_ascii_case(&smtp) {
        crate::i18n::tr1("Your password will be sent to {}.", &safe_imap)
    } else {
        crate::i18n::tr2(
            "Your password will be sent to {} (IMAP) and {} (SMTP).",
            &safe_imap,
            &safe_smtp,
        )
    };

    let ispdb_hosts: Option<Vec<String>> = same_email
        .then(|| values["ispdbHosts"].as_array())
        .flatten()
        .map(|arr| {
            arr.iter()
                .filter_map(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .collect()
        });
    let outside: Vec<String> = if unchanged_autoconfig && values["outsideHosts"].is_array() {
        values["outsideHosts"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .filter(|s| !s.trim().is_empty())
            .map(str::to_owned)
            .collect()
    } else if unchanged_autoconfig && values["ispdb"] == true {
        vec![]
    } else {
        outside_hosts(&imap, &smtp, email, ispdb_hosts.as_deref())
    };
    match outside.as_slice() {
        [one] => {
            note.push(' ');
            note.push_str(&crate::i18n::tr1(
                "Note: {} is outside your email domain. Check it before entering your password.",
                &crate::bidi::safe_identity(one),
            ));
        }
        [first, second, ..] => {
            note.push(' ');
            note.push_str(&crate::i18n::tr2(
                "Note: {} and {} are outside your email domain. Check them before entering your password.",
                &crate::bidi::safe_identity(first),
                &crate::bidi::safe_identity(second),
            ));
        }
        [] => {}
    }
    note
}

/// Formats the password-step note when known IMAP/SMTP hosts are collapsed.
pub fn known_servers_note(imap: &str, smtp: &str) -> String {
    let safe_imap = crate::bidi::safe_identity(imap);
    let safe_smtp = crate::bidi::safe_identity(smtp);
    if imap.eq_ignore_ascii_case(smtp) {
        crate::i18n::tr1(
            "Enter your password to connect. Your password will be sent to {}.",
            &safe_imap,
        )
    } else {
        crate::i18n::tr2(
            "Enter your password to connect. Your password will be sent to {} (IMAP) and {} (SMTP).",
            &safe_imap,
            &safe_smtp,
        )
    }
}

/// Reads one autoconfig document. Plain-text servers, IP literals, non-public
/// hosts, and invalid ports are never offered.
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
            let Some(host) = valid_public_host(&text("hostname")) else {
                continue;
            };
            let Some(port) = valid_port(&text("port")) else {
                continue;
            };
            if kind == "imap" && unsupported(&host, &port.to_string()).is_some() {
                continue;
            }
            let user = text("username");
            let user = if user.is_empty() { "%EMAILADDRESS%".into() } else { user };
            found.insert(format!("{prefix}Host"), json!(host));
            found.insert(format!("{prefix}Port"), json!(port.to_string()));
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
    (has("imapHost") && has("imapPort") && has("smtpHost") && has("smtpPort")).then_some(found)
}

enum FetchOutcome {
    Ok(String),
    HttpStatus,
    NetworkError,
}

fn fetch(agent: &ureq::Agent, url: &str, deadline: Instant) -> FetchOutcome {
    if Instant::now() > deadline {
        return FetchOutcome::NetworkError;
    }
    let mut r = match agent.get(url).call() {
        Ok(r) => r,
        Err(_) => return FetchOutcome::NetworkError,
    };
    if r.status().as_u16() != 200 {
        return FetchOutcome::HttpStatus;
    }
    let Ok(bytes) = r.body_mut().with_config().limit(LIMIT).read_to_vec() else {
        return FetchOutcome::HttpStatus;
    };
    if Instant::now() > deadline {
        return FetchOutcome::NetworkError;
    }
    match String::from_utf8(bytes) {
        Ok(s) => FetchOutcome::Ok(s),
        Err(_) => FetchOutcome::HttpStatus,
    }
}

struct LookupEndpoints {
    /// Domain-only autoconfig URL (first request; must not include the full email).
    autoconfig_domain: String,
    /// Domain-only .well-known autoconfig URL.
    well_known: String,
    /// Fallback autoconfig URL with `emailaddress=` only if the domain-only lookup
    /// reached the server without yielding a valid config.
    autoconfig_email: String,
    /// Mozilla ISPDB URL (domain-only).
    ispdb: String,
}

fn lookup_with(
    email: &str,
    domain: &str,
    agent: &ureq::Agent,
    endpoints: &LookupEndpoints,
    deadline: Instant,
) -> Value {
    let mut autoconfig_reached = false;
    let mut legacy = None;
    let mut try_parse = |outcome: FetchOutcome| -> (Option<Map<String, Value>>, bool) {
        match outcome {
            FetchOutcome::Ok(xml) => {
                let parsed = parse(&xml, email);
                if parsed.is_none() && legacy.is_none() { legacy = legacy_xml(&xml); }
                (parsed, true)
            },
            FetchOutcome::HttpStatus => (None, true),
            FetchOutcome::NetworkError => (None, false),
        }
    };

    let mut matched: Option<(Map<String, Value>, &str, bool)> = None;

    // 1. Domain-only autoconfig (never sends the full address on the first lookup).
    let (parsed, reached) = try_parse(fetch(agent, &endpoints.autoconfig_domain, deadline));
    autoconfig_reached |= reached;
    if let Some(found) = parsed {
        matched = Some((found, endpoints.autoconfig_domain.as_str(), false));
    }

    // 2. Domain-only .well-known autoconfig.
    if matched.is_none() {
        let (parsed, _) = try_parse(fetch(agent, &endpoints.well_known, deadline));
        if let Some(found) = parsed {
            matched = Some((found, endpoints.well_known.as_str(), false));
        }
    }

    // 3. Address-specific autoconfig fallback, only when step 1 reached the host.
    if matched.is_none() && autoconfig_reached {
        let (parsed, _) = try_parse(fetch(agent, &endpoints.autoconfig_email, deadline));
        if let Some(found) = parsed {
            matched = Some((found, endpoints.autoconfig_email.as_str(), false));
        }
    }

    // 4. Mozilla ISPDB (domain-only).
    if matched.is_none() {
        let (parsed, _) = try_parse(fetch(agent, &endpoints.ispdb, deadline));
        if let Some(found) = parsed {
            matched = Some((found, endpoints.ispdb.as_str(), true));
        }
    }

    if let Some((found, source_url, is_ispdb)) = matched {
        let mut v = Value::Object(found);
        let imap = val(&v, "/imapHost");
        let smtp = val(&v, "/smtpHost");
        let (outside, ispdb_hosts) = if is_ispdb {
            (vec![], Some(vec![imap.clone(), smtp.clone()]))
        } else {
            let initial = outside_hosts(&imap, &smtp, email, None);
            if initial.is_empty() {
                (vec![], None)
            } else {
                // Check whether Mozilla's ISPDB entry for this domain names the same host(s).
                let ispdb_hosts = match try_parse(fetch(agent, &endpoints.ispdb, deadline)).0 {
                    Some(entry) => {
                        let ev = Value::Object(entry);
                        let mut list = Vec::new();
                        for key in ["/imapHost", "/smtpHost"] {
                            let h = val(&ev, key);
                            if !h.is_empty() {
                                list.push(h);
                            }
                        }
                        Some(list)
                    }
                    None => None,
                };
                let out = outside_hosts(&imap, &smtp, email, ispdb_hosts.as_deref());
                (out, ispdb_hosts)
            }
        };
        v["found"] = json!(true);
        v["source"] = json!(source_url.split('/').nth(2).unwrap_or(""));
        v["ispdb"] = json!(is_ispdb);
        v["outsideHosts"] = json!(outside);
        v["autoconfigEmail"] = json!(email);
        v["autoconfigImapHost"] = json!(imap);
        v["autoconfigSmtpHost"] = json!(smtp);
        if let Some(hosts) = ispdb_hosts {
            v["ispdbHosts"] = json!(hosts);
        }
        return v;
    }

    if let Some(kind) = legacy {
        tracing::info!(protocol = kind, "Only unsupported incoming settings found");
        return json!({"found":false, "unsupported":kind});
    }
    json!({"found":false,"imapHost":format!("imap.{domain}"),"imapPort":"993","imapTls":"TLS",
           "smtpHost":format!("smtp.{domain}"),"smtpPort":"465","smtpTls":"TLS","username":email})
}

/// One mail server of a domain, from the text form of its record.
fn mail_server(record: &str) -> Option<(u16, String)> {
    let (rank, host) = record.trim().split_once(' ')?;
    let host = host.trim().trim_end_matches('.').to_ascii_lowercase();
    (!host.is_empty()).then_some((rank.parse().ok()?, host))
}
/// The mail servers a domain names, asked of the system's own resolver. A
/// resolver that takes its time must not hold up the rest of the lookup.
fn mail_servers(domain: &str) -> Option<Vec<(u16, String)>> {
    let (tx, rx) = std::sync::mpsc::channel();
    let domain = domain.to_owned();
    std::thread::spawn(move || {
        let _ = tx.send(crate::bimi::SystemDnsResolver::lookup_mx(&domain, &|| false));
    });
    let records = rx.recv_timeout(Duration::from_secs(4)).ok()?.ok()?;
    Some(records.iter().filter_map(|r| mail_server(&r.value)).collect())
}
/// Whether mail for `domain` is delivered to Proton. Such a domain may still
/// publish the settings of its web host, which are not those of its mail.
fn proton_mail(domain: &str, servers: impl FnOnce(&str) -> Option<Vec<(u16, String)>>) -> bool {
    let first = servers(domain).and_then(|list| list.into_iter().min_by_key(|s| s.0));
    first.is_some_and(|(_, host)| {
        let host = host.trim_end_matches('.').to_ascii_lowercase();
        matches!(host.as_str(), "mail.protonmail.ch" | "mailsec.protonmail.ch")
    })
}

pub fn lookup(email: &str) -> Result<Value> {
    let email = email.trim();
    let (local, domain) = email.rsplit_once('@').ok_or("Enter a valid email address.")?;
    let domain = domain.to_lowercase();
    let domain = domain.trim_matches('.');
    if local.is_empty() || !valid_domain(domain) {
        return Err("Enter a valid email address.".into());
    }
    if proton_mail(domain, mail_servers) {
        tracing::info!(event = "setup.domain", mail = "proton", "The domain's mail is at Proton");
        return Ok(json!({"found":false,"proton":true}));
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    let agent = net::public_http(10);
    let endpoints = LookupEndpoints {
        autoconfig_domain: format!("https://autoconfig.{domain}/mail/config-v1.1.xml"),
        well_known: format!("https://{domain}/.well-known/autoconfig/mail/config-v1.1.xml"),
        autoconfig_email: format!(
            "https://autoconfig.{domain}/mail/config-v1.1.xml?emailaddress={}",
            utf8_percent_encode(email, NON_ALPHANUMERIC)
        ),
        ispdb: format!("https://{ISPDB_HOST}/v1.1/{domain}"),
    };
    Ok(lookup_with(email, domain, &agent, &endpoints, deadline))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    fn sample_xml(imap_host: &str, imap_port: &str, smtp_host: &str, smtp_port: &str) -> String {
        format!(
            r#"<clientConfig version="1.1"><emailProvider id="example.test">
<incomingServer type="imap"><hostname>{imap_host}</hostname><port>{imap_port}</port><socketType>SSL</socketType><username>%EMAILADDRESS%</username></incomingServer>
<outgoingServer type="smtp"><hostname>{smtp_host}</hostname><port>{smtp_port}</port><socketType>STARTTLS</socketType><username>%EMAILADDRESS%</username></outgoingServer>
</emailProvider></clientConfig>"#
        )
    }

    fn mock_https_server(
        handler: impl Fn(&str) -> (u16, String) + Send + Sync + 'static,
    ) -> (u16, ureq::Agent, Arc<Mutex<Vec<String>>>) {
        let cert = rcgen::generate_simple_self_signed(vec!["localhost".into(), "127.0.0.1".into()]).unwrap();
        let cert_der = rustls_pki_types::CertificateDer::from(cert.cert.der().to_vec());
        let key_der = rustls_pki_types::PrivateKeyDer::try_from(cert.signing_key.serialize_der()).unwrap();
        let server_cfg = Arc::new(
            rustls::ServerConfig::builder_with_provider(Arc::new(
                rustls::crypto::aws_lc_rs::default_provider(),
            ))
            .with_safe_default_protocol_versions()
            .unwrap()
            .with_no_client_auth()
            .with_single_cert(vec![cert_der.clone()], key_der)
            .unwrap(),
        );
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let seen = Arc::new(Mutex::new(Vec::new()));
        let seen_bg = Arc::clone(&seen);
        let handler = Arc::new(handler);
        std::thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let server_cfg = Arc::clone(&server_cfg);
                let seen_bg = Arc::clone(&seen_bg);
                let handler = Arc::clone(&handler);
                std::thread::spawn(move || {
                    let Ok(conn) = rustls::ServerConnection::new(server_cfg) else {
                        return;
                    };
                    let mut tls = rustls::StreamOwned::new(conn, stream);
                    let mut buf = [0u8; 4096];
                    let n = tls.read(&mut buf).unwrap_or(0);
                    let req = String::from_utf8_lossy(&buf[..n]);
                    let path = req
                        .lines()
                        .next()
                        .and_then(|l| l.split_whitespace().nth(1))
                        .unwrap_or("/")
                        .to_owned();
                    seen_bg.lock().unwrap().push(path.clone());
                    let (status, body) = handler(&path);
                    let reason = if status == 200 { "OK" } else { "Not Found" };
                    let resp = format!(
                        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                        body.len()
                    );
                    let _ = tls.write_all(resp.as_bytes());
                    let _ = tls.flush();
                });
            }
        });
        let tls_cfg = ureq::tls::TlsConfig::builder()
            .root_certs(ureq::tls::RootCerts::new_with_certs(&[
                ureq::tls::Certificate::from_der(cert_der.as_ref()).to_owned(),
            ]))
            .build();
        let agent = ureq::Agent::config_builder()
            .https_only(true)
            .http_status_as_error(false)
            .max_redirects(0)
            .tls_config(tls_cfg)
            .timeout_global(Some(Duration::from_secs(5)))
            .build()
            .into();
        (port, agent, seen)
    }

    #[test]
    fn a_domain_whose_mail_goes_to_proton_is_recognized() {
        let mx = |list: &[(u16, &str)]| {
            let list: Vec<(u16, String)> = list.iter().map(|(p, h)| (*p, (*h).to_owned())).collect();
            move |_: &str| Some(list)
        };
        for list in [
            &[(10, "mail.protonmail.ch"), (20, "mailsec.protonmail.ch")][..],
            &[(20, "mailsec.protonmail.ch")],
            &[(10, "MAIL.ProtonMail.CH.")],
            &[(20, "backup.example.org"), (10, "mail.protonmail.ch")],
        ] {
            assert!(proton_mail("example.org", mx(list)), "{list:?}");
        }
        for list in [
            &[][..],
            &[(10, "mx.example.org")],
            // Mail goes to the first server; Proton only stands by here.
            &[(10, "mx.example.org"), (20, "mail.protonmail.ch")],
            &[(10, "mail.protonmail.ch.example.org")],
            &[(10, "evilprotonmail.ch")],
        ] {
            assert!(!proton_mail("example.org", mx(list)), "{list:?}");
        }
        assert!(!proton_mail("example.org", |_: &str| None));
        // The question names the domain, never the person.
        proton_mail("example.org", |domain: &str| {
            assert_eq!(domain, "example.org");
            None
        });
    }

    #[test]
    fn mail_server_records_read_from_their_text_form() {
        assert_eq!(mail_server("10 mail.protonmail.ch."), Some((10, "mail.protonmail.ch".into())));
        for bad in ["", "10", "x mail.example.org", "70000 mail.example.org", "0 ."] {
            assert_eq!(mail_server(bad), None, "{bad}");
        }
    }

    #[test]
    fn legacy_detection_precedes_authentication_and_prefers_secure_imap() {
        for endpoint in ["pop.example.org", "POP3.example.org:995", "pop3://example.org", "mail.example.org:110"] {
            assert_eq!(unsupported(endpoint, ""), Some(POP));
        }
        for port in ["995", "110"] {
            assert_eq!(unsupported("mail.example.org", port), Some(POP));
        }
        for endpoint in ["https://mail.example.org/EWS/Exchange.asmx", "autodiscover.corp.test", "exchange.example.org", "ews://mail.example.org"] {
            assert_eq!(unsupported(endpoint, ""), Some(EXCHANGE));
        }
        for endpoint in ["imap.gmail.com", "outlook.office365.com", "https://outlook.office365.com/EWS/Exchange.asmx", "autodiscover.outlook.com"] {
            assert_eq!(unsupported(endpoint, "993"), None);
        }
        let xml = sample_xml("imap.example.org", "993", "smtp.example.org", "465");
        let only = xml.replace("type=\"imap\"", "type=\"pop3\"");
        assert_eq!(legacy_xml(&only), Some(POP));
        assert!(parse(&only, "me@example.org").is_none());
        assert!(parse(&xml, "me@example.org").is_some());
    }

    #[test]
    fn pop_only_discovery_gives_way_to_an_imap_alternative() {
        for imap_available in [true, false] {
            let imap = sample_xml("imap.bank.test", "993", "smtp.bank.test", "587");
            let pop = imap.replace("type=\"imap\"", "type=\"pop3\"");
            let (port, agent, _) = mock_https_server(move |path| {
                if path == "/domain" {
                    (200, pop.clone())
                } else if imap_available && path == "/ispdb" {
                    (200, imap.clone())
                } else {
                    (404, String::new())
                }
            });
            let url = format!("https://127.0.0.1:{port}");
            let endpoints = LookupEndpoints {
                autoconfig_domain: format!("{url}/domain"),
                well_known: format!("{url}/well-known"),
                autoconfig_email: format!("{url}/address"),
                ispdb: format!("{url}/ispdb"),
            };
            let found = lookup_with(
                "ann@bank.test", "bank.test", &agent, &endpoints,
                Instant::now() + Duration::from_secs(5),
            );
            assert_eq!(found["found"], imap_available);
            if imap_available {
                assert_eq!(found["imapHost"], "imap.bank.test");
            } else {
                assert_eq!(found["unsupported"], POP);
                assert!(found.get("imapHost").is_none());
            }
        }
    }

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
    fn rejects_ip_literals_non_public_hosts_and_bad_ports() {
        for bad_host in [
            "192.168.1.5",
            "127.0.0.1",
            "8.8.8.8",
            "::1",
            "[::1]",
            "2001:db8::1",
            "localhost",
            "imap.localhost",
            "mail.local",
            "mail.internal",
            "mail.home.arpa",
            "mail.lan",
            "mail.localdomain",
            "127.1",
            "foo.123",
            "",
            ".example.test",
            "example.test.",
        ] {
            let xml = sample_xml(bad_host, "993", "smtp.bank.test", "587");
            assert!(
                parse(&xml, "ann@bank.test").is_none(),
                "expected bad IMAP host {bad_host:?} to be rejected"
            );
            let xml = sample_xml("imap.bank.test", "993", bad_host, "587");
            assert!(
                parse(&xml, "ann@bank.test").is_none(),
                "expected bad SMTP host {bad_host:?} to be rejected"
            );
        }
        for bad_port in ["", "0", "65536", "99999", "-1", "+993", "993abc", "imap"] {
            let xml = sample_xml("imap.bank.test", bad_port, "smtp.bank.test", "587");
            assert!(
                parse(&xml, "ann@bank.test").is_none(),
                "expected bad IMAP port {bad_port:?} to be rejected"
            );
            let xml = sample_xml("imap.bank.test", "993", "smtp.bank.test", bad_port);
            assert!(
                parse(&xml, "ann@bank.test").is_none(),
                "expected bad SMTP port {bad_port:?} to be rejected"
            );
        }
        // Valid third-party host is allowed (not blocked) and noted as outside the email domain.
        let external = sample_xml("evil.test", "993", "smtp.bank.test", "587");
        let parsed = Value::Object(parse(&external, "ann@bank.test").unwrap());
        assert_eq!(parsed["imapHost"], "evil.test");
        assert_eq!(parsed["smtpHost"], "smtp.bank.test");
        assert_eq!(outside_hosts("evil.test", "smtp.bank.test", "ann@bank.test", None), vec!["evil.test"]);
        let mut v = parsed;
        v["found"] = json!(true);
        v["source"] = json!("autoconfig.bank.test");
        let note = setup_note(&v, "ann@bank.test");
        assert!(note.contains("evil.test"), "note must name evil.test: {note}");
        assert!(note.contains("smtp.bank.test"), "note must name smtp.bank.test: {note}");
        assert!(note.contains("outside your email domain"), "note must flag external host: {note}");

        // Same-domain hosts do not trigger the outside-domain note.
        let same = Value::Object(parse(&sample_xml("imap.bank.test", "993", "smtp.bank.test", "587"), "ann@bank.test").unwrap());
        let mut same = same;
        same["found"] = json!(true);
        same["source"] = json!("autoconfig.bank.test");
        let note = setup_note(&same, "ann@bank.test");
        assert!(note.contains("imap.bank.test") && note.contains("smtp.bank.test"), "{note}");
        assert!(!note.contains("outside your email domain"), "{note}");
    }

    #[test]
    fn first_lookup_omits_email_address_and_notes_hosts_outside_domain_and_ispdb() {
        // 1. Domain-only autoconfig succeeds on the first request: full address is never sent.
        let xml_ok = sample_xml("imap.bank.test", "993", "smtp.bank.test", "587");
        let (port, agent, seen) = mock_https_server(move |path| {
            if path == "/mail/config-v1.1.xml" {
                (200, xml_ok.clone())
            } else {
                (404, String::new())
            }
        });
        let endpoints = LookupEndpoints {
            autoconfig_domain: format!("https://127.0.0.1:{port}/mail/config-v1.1.xml"),
            well_known: format!("https://127.0.0.1:{port}/.well-known/autoconfig/mail/config-v1.1.xml"),
            autoconfig_email: format!("https://127.0.0.1:{port}/mail/config-v1.1.xml?emailaddress=ann%40bank%2Etest"),
            ispdb: format!("https://127.0.0.1:{port}/v1.1/bank.test"),
        };
        let found = lookup_with(
            "ann@bank.test",
            "bank.test",
            &agent,
            &endpoints,
            Instant::now() + Duration::from_secs(5),
        );
        assert_eq!(found["found"], true);
        assert_eq!(found["outsideHosts"], json!([]));
        let requests = seen.lock().unwrap().clone();
        assert_eq!(requests, vec!["/mail/config-v1.1.xml"]);
        assert!(!requests[0].contains("emailaddress="));

        // 2. Server requires emailaddress= -> first request still has no emailaddress=,
        //    second request to autoconfig includes it, and external host outside ISPDB is noted.
        let xml_evil = sample_xml("evil.test", "993", "evil.test", "587");
        let (port, agent, seen) = mock_https_server(move |path| {
            if path == "/mail/config-v1.1.xml?emailaddress=ann%40bank%2Etest" {
                (200, xml_evil.clone())
            } else {
                (404, String::new())
            }
        });
        let endpoints = LookupEndpoints {
            autoconfig_domain: format!("https://127.0.0.1:{port}/mail/config-v1.1.xml"),
            well_known: format!("https://127.0.0.1:{port}/.well-known/autoconfig/mail/config-v1.1.xml"),
            autoconfig_email: format!("https://127.0.0.1:{port}/mail/config-v1.1.xml?emailaddress=ann%40bank%2Etest"),
            ispdb: format!("https://127.0.0.1:{port}/v1.1/bank.test"),
        };
        let found = lookup_with(
            "ann@bank.test",
            "bank.test",
            &agent,
            &endpoints,
            Instant::now() + Duration::from_secs(5),
        );
        assert_eq!(found["found"], true);
        assert_eq!(found["outsideHosts"], json!(["evil.test"]));
        let requests = seen.lock().unwrap().clone();
        assert!(
            !requests[0].contains("emailaddress="),
            "first request must not send emailaddress=: {requests:?}"
        );
        assert!(requests.iter().any(|r| r.contains("emailaddress=")));

        // 3. External host that matches the ISPDB entry is NOT flagged as outside.
        let xml_hosted = sample_xml("imap.mailhost.test", "993", "smtp.mailhost.test", "587");
        let xml_ispdb = xml_hosted.clone();
        let (port, agent, _) = mock_https_server(move |path| {
            if path == "/mail/config-v1.1.xml" {
                (200, xml_hosted.clone())
            } else if path == "/v1.1/bank.test" {
                (200, xml_ispdb.clone())
            } else {
                (404, String::new())
            }
        });
        let endpoints = LookupEndpoints {
            autoconfig_domain: format!("https://127.0.0.1:{port}/mail/config-v1.1.xml"),
            well_known: format!("https://127.0.0.1:{port}/.well-known/autoconfig/mail/config-v1.1.xml"),
            autoconfig_email: format!("https://127.0.0.1:{port}/mail/config-v1.1.xml?emailaddress=ann%40bank%2Etest"),
            ispdb: format!("https://127.0.0.1:{port}/v1.1/bank.test"),
        };
        let found = lookup_with(
            "ann@bank.test",
            "bank.test",
            &agent,
            &endpoints,
            Instant::now() + Duration::from_secs(5),
        );
        assert_eq!(found["found"], true);
        assert_eq!(found["outsideHosts"], json!([]));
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
