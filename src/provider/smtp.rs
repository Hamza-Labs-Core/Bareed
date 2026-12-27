//! A small SMTP submission client. It keeps Bareed's delivery promise: a
//! failure before the message data is sent is a plain error (safe to send
//! again); anything that might have delivered is reported as uncertain.
use super::{imap, mime, net, Uncertain};
use crate::{store::val, Result};
use base64::Engine;
use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};

pub struct Smtp {
    conn: BufReader<net::Stream>,
    pub extensions: Vec<String>,
}
pub struct Reply {
    pub code: u16,
    pub text: String,
}
#[derive(Debug)]
pub struct Permanent(pub(super) String);
/// A 4xx answer: the server can't take the message now but may later.
#[derive(Debug)]
pub struct Deferred(pub(super) String);
impl std::fmt::Display for Deferred {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Deferred {}
impl std::fmt::Display for Permanent {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for Permanent {}

impl Reply {
    fn refusal(&self, context: &str) -> Box<dyn std::error::Error> {
        let message = format!("The outgoing mail server {context}: {} {}", self.code, self.text);
        if (500..600).contains(&self.code) {
            Box::new(Permanent(message))
        } else if (400..500).contains(&self.code) {
            Box::new(Deferred(message))
        } else {
            message.into()
        }
    }
}

/// How a refusal reads when the server takes none of the addresses.
pub const REFUSED_ALL: &str = "refused every recipient";

/// The longest reply an outgoing server may send, in lines and in bytes.
const REPLY_LINES: usize = 100;
const REPLY_BYTES: usize = 64 * 1024;

/// A message as the server reads it, up to the lone dot that ends it: every
/// line ends with CRLF, whatever it ended with, and a dot that starts one is
/// doubled. A lone CR or LF left in the text could hide an end that only some
/// servers see, and what follows would be read as another message.
fn on_the_wire(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len() + 64);
    let mut rest = data;
    while !rest.is_empty() {
        let end = rest.iter().position(|b| matches!(b, b'\r' | b'\n')).unwrap_or(rest.len());
        if rest[0] == b'.' {
            out.push(b'.');
        }
        out.extend_from_slice(&rest[..end]);
        out.extend_from_slice(b"\r\n");
        rest = &rest[end..];
        rest = rest.strip_prefix(b"\r\n").or(rest.get(1..)).unwrap_or_default();
    }
    out
}

impl Smtp {
    fn reply(&mut self) -> Result<Reply> {
        let mut text = String::new();
        let mut first = None;
        for _ in 0..REPLY_LINES {
            let mut line = String::new();
            if (&mut self.conn).take(4096).read_line(&mut line)? == 0 {
                return Err(Box::new(std::io::Error::new(
                    std::io::ErrorKind::UnexpectedEof,
                    "The outgoing mail server closed the connection.",
                )));
            }
            let line = line.trim_end();
            if line.len() < 3 {
                return Err("The outgoing mail server sent an invalid reply.".into());
            }
            let code: u16 = line.get(..3).and_then(|code| code.parse().ok()).ok_or("The outgoing mail server sent an invalid reply.")?;
            // Every line of one reply says the same (RFC 5321 4.2.1).
            if *first.get_or_insert(code) != code || text.len() + line.len() > REPLY_BYTES {
                return Err("The outgoing mail server sent an invalid reply.".into());
            }
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(line.get(4..).unwrap_or(""));
            if line.as_bytes().get(3) != Some(&b'-') {
                return Ok(Reply { code, text });
            }
        }
        Err("The outgoing mail server sent an invalid reply.".into())
    }
    fn send(&mut self, line: &str) -> Result<Reply> {
        let stream = self.conn.get_mut();
        stream.write_all(line.as_bytes())?;
        stream.write_all(b"\r\n")?;
        stream.flush()?;
        self.reply()
    }
    fn expect(&mut self, line: &str, codes: &[u16]) -> Result<Reply> {
        let r = self.send(line)?;
        if !codes.contains(&r.code) {
            return Err(r.refusal("refused"));
        }
        Ok(r)
    }
    fn ehlo(&mut self) -> Result<()> {
        let r = self.expect("EHLO bareed.localhost", &[250])?;
        self.extensions = r.text.lines().skip(1).map(|l| l.trim().to_ascii_uppercase()).collect();
        Ok(())
    }
    pub fn has(&self, name: &str) -> bool {
        self.extensions
            .iter()
            .any(|e| e.split_whitespace().next() == Some(name))
    }
    fn auth_methods(&self) -> Vec<String> {
        self.extensions
            .iter()
            .filter_map(|e| e.strip_prefix("AUTH").map(|m| m.trim_start_matches([' ', '='])))
            .flat_map(|m| m.split_whitespace().map(str::to_owned))
            .collect()
    }
    pub fn connect(
        host: &str,
        port: u16,
        security: &str,
        tls: std::sync::Arc<rustls::ClientConfig>,
    ) -> Result<Self> {
        let tcp = net::Stream::connect(host, port)?;
        let stream = match security {
            "TLS" => net::Stream::tls(tcp, host, tls.clone())?,
            "STARTTLS" => net::Stream::Plain(tcp),
            _ => return Err("Choose TLS or STARTTLS for the outgoing server.".into()),
        };
        let mut s = Self {
            conn: BufReader::new(stream),
            extensions: vec![],
        };
        let greeting = s.reply()?;
        if greeting.code != 220 {
            return Err(greeting.refusal("refused the connection"));
        }
        s.ehlo()?;
        if security == "STARTTLS" {
            s.expect("STARTTLS", &[220])?;
            if !s.conn.buffer().is_empty() {
                return Err("The outgoing mail server sent data before encryption started.".into());
            }
            let tcp = s.conn.into_inner().into_plain()?;
            s = Self {
                conn: BufReader::new(net::Stream::tls(tcp, host, tls)?),
                extensions: vec![],
            };
            s.ehlo()?;
        }
        Ok(s)
    }
    pub fn login(&mut self, user: &str, password: &str) -> Result<()> {
        if !self.conn.get_ref().is_tls() {
            return Err("Refusing to send a password without encryption.".into());
        }
        let b64 = |s: &[u8]| base64::engine::general_purpose::STANDARD.encode(s);
        let methods = self.auth_methods();
        let r = if methods.iter().any(|m| m == "PLAIN") || methods.is_empty() {
            self.send(&format!("AUTH PLAIN {}", b64(format!("\0{user}\0{password}").as_bytes())))?
        } else if methods.iter().any(|m| m == "LOGIN") {
            self.expect("AUTH LOGIN", &[334])?;
            self.expect(&b64(user.as_bytes()), &[334])?;
            self.send(&b64(password.as_bytes()))?
        } else {
            return Err("The outgoing mail server offers no password sign-in Bareed supports.".into());
        };
        if r.code != 235 {
            return Err(r.refusal("rejected the sign-in"));
        }
        Ok(())
    }
    /// Submits one message. Returns the recipients the server refused when it
    /// accepted the message for the others.
    pub fn submit(&mut self, from: &str, to: &[String], data: &[u8], delivery: bool, leaving: &dyn Fn() -> Result<()>) -> Result<Vec<String>> {
        let utf8 = !from.is_ascii() || to.iter().any(|t| !t.is_ascii());
        if utf8 && !self.has("SMTPUTF8") {
            return Err("This server cannot send to or from addresses with non-English letters.".into());
        }
        let params = if utf8 { " SMTPUTF8" } else { "" };
        self.expect(&format!("MAIL FROM:<{from}>{params}"), &[250])?;
        let mut refused = vec![];
        let mut refusal = None;
        let notify = if delivery && self.has("DSN") { " NOTIFY=SUCCESS,FAILURE,DELAY" } else { "" };
        for rcpt in to {
            let r = self.send(&format!("RCPT TO:<{rcpt}>{notify}"))?;
            if !(250..=251).contains(&r.code) {
                refused.push(rcpt.clone());
                // Retrying a wholly rejected envelope is useful if any
                // recipient was deferred. Never retry a partial delivery.
                if refusal.is_none() || (400..500).contains(&r.code) {
                    refusal = Some(r);
                }
            }
        }
        if let Some(reply) = refusal.filter(|_| refused.len() == to.len()) {
            let _ = self.send("RSET");
            return Err(reply.refusal(REFUSED_ALL));
        }
        leaving()?;
        self.expect("DATA", &[354])?;
        // From here the server may deliver even if Bareed never hears back.
        let result = (|| -> Result<Reply> {
            let mut body = on_the_wire(data);
            body.extend_from_slice(b".\r\n");
            let stream = self.conn.get_mut();
            stream.write_all(&body)?;
            stream.flush()?;
            self.reply()
        })();
        match result {
            Ok(r) if r.code == 250 => Ok(refused),
            // Only a clear transient or permanent refusal means nothing was
            // accepted. Any other reply could hide a delivered message.
            Ok(r) if (400..600).contains(&r.code) => {
                Err(r.refusal("rejected the message"))
            }
            Ok(_) | Err(_) => Err(Box::new(Uncertain(
                "Delivery is uncertain. Check Sent before resending.".into(),
            ))),
        }
    }
    pub fn quit(mut self) {
        let _ = self.send("QUIT");
    }
}
fn port(config: &Value) -> Result<u16> {
    let v = &config["smtpPort"];
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
        .filter(|n| (1..65536).contains(n))
        .map(|n| n as u16)
        .ok_or_else(|| "Check the incoming and outgoing TLS settings and ports.".into())
}
/// Sends a draft through the account's SMTP server. When `rawMime` is set
/// (base64 RFC 5322 bytes for a `Resent-*` redirect), submits those exact bytes
/// unchanged so original headers, DKIM-Signature, and ARC-* remain intact.
/// `leaving` runs just before the message itself is handed over; if it fails,
/// nothing is sent.
pub fn send(config: &Value, draft: &Value, leaving: &dyn Fn() -> Result<()>) -> Result<Vec<u8>> {
    let from = val(config, "/email");
    let data = if super::protection::requested(draft) {
        super::delivery::validate(config, draft)?;
        let encoded = config["protectedWire"].as_str().filter(|s| !s.is_empty())
            .ok_or(crate::i18n::tr("Protected mail requires a verified MIME envelope."))?;
        base64::engine::general_purpose::STANDARD.decode(encoded)?
    } else if let Some(encoded) = draft["rawMime"].as_str().filter(|s| !s.is_empty()) {
        base64::engine::general_purpose::STANDARD
            .decode(encoded)
            .map_err(|_| "Redirected message payload is damaged.")?
    } else {
        // An answer to a meeting comes from the address that was invited, one
        // of the account's own; the envelope stays the account's.
        let own = crate::pictures::own_addresses_from_config(config);
        let named = val(draft, "/fromAddress");
        let author = if named.is_empty() {
            from.clone()
        } else if crate::invitation::is_own(&named, &own) {
            named
        } else {
            return Err(crate::i18n::tr("Choose an authorized From address.").into());
        };
        super::delivery::validate(config, draft)?;
        let author = draft["deliveryFrom"].as_str().filter(|a| !a.is_empty()).unwrap_or(&author);
        mime::build_as(&super::delivery::identity(config, draft), author, draft)?
    };
    let mut to: Vec<String> = vec![];
    for k in ["to", "cc", "bcc"] {
        to.extend(mime::recipients(draft[k].as_str().unwrap_or(""))?.into_iter().map(|(_, a)| a));
    }
    if to.is_empty() {
        return Err("Enter a recipient.".into());
    }
    let mut s = Smtp::connect(
        &val(config, "/smtpHost"),
        port(config)?,
        &val(config, "/smtpTls"),
        imap::tls(config)?,
    )?;
    if config["google"] == true {
        if !s.conn.get_ref().is_tls() {
            return Err("Google sign-in requires TLS.".into());
        }
        let mut reply = s.send(&format!("AUTH XOAUTH2 {}", super::google::xoauth2(config)?))?;
        if reply.code == 334 {
            reply = s.send("")?;
        }
        match reply.code {
            235 => {}
            535 => return Err(Box::new(super::google::Rejected)),
            _ => return Err(reply.refusal("rejected the sign-in")),
        }
    } else {
        s.login(&val(config, "/username"), &val(config, "/password"))?;
    }
    let envelope = if draft["receiptOriginal"].is_string() { "" } else { &from };
    let refused = s.submit(envelope, &to, &data, draft["isDeliveryReceiptRequested"] == true, leaving)?;
    s.quit();
    if !refused.is_empty() {
        return Err(Box::new(Uncertain(
            "SMTP accepted only some recipients. Check Sent before resending.".into(),
        )));
    }
    Ok(data)
}

#[cfg(test)]
mod tests {
    use super::super::fixtures::{cert, serve, smtp, SmtpState};
    use super::*;
    use std::sync::{Arc, Mutex};

    #[test]
    fn a_stray_return_or_line_feed_never_ends_a_message_early() {
        for (data, wire) in [
            (&b"a\r\nb\r\n"[..], &b"a\r\nb\r\n"[..]),
            (b"a", b"a\r\n"),
            (b"a\r.\r\nMAIL FROM:<x@y.test>\r\n", b"a\r\n..\r\nMAIL FROM:<x@y.test>\r\n"),
            (b"a\n.\nX", b"a\r\n..\r\nX\r\n"),
            (b"a\n.\r\nX", b"a\r\n..\r\nX\r\n"),
            (b"a\r\n.\rX", b"a\r\n..\r\nX\r\n"),
            (b".\r\n..\r\n", b"..\r\n...\r\n"),
            (b"a\r\r\n\r\nb", b"a\r\n\r\n\r\nb\r\n"),
            (b"", b""),
        ] {
            assert_eq!(on_the_wire(data), wire, "{:?}", String::from_utf8_lossy(data));
        }
        // What the server receives: one message, with the rest as its text.
        let cert = cert();
        let state = Arc::new(Mutex::new(SmtpState::default()));
        let port = smtp(cert.server.clone(), state.clone());
        let mut s = Smtp::connect("127.0.0.1", port, "STARTTLS", net::pinned_tls(&cert.pem).unwrap()).unwrap();
        s.submit("a@b.test", &["c@d.test".into()], b"Subject: s\r\n\r\na\r.\r\nMAIL FROM:<x@y.test>\r\nb\n.\nc", false, &|| Ok(())).unwrap();
        s.quit();
        let state = state.lock().unwrap();
        assert_eq!(state.submissions, 1);
        assert_eq!(state.message, b"Subject: s\r\n\r\na\r\n..\r\nMAIL FROM:<x@y.test>\r\nb\r\n..\r\nc\r\n");
        assert_eq!(state.envelope[0], "MAIL FROM:<a@b.test>");
    }

    #[test]
    fn a_reply_without_end_or_with_two_codes_is_refused() {
        let cert = cert();
        for (greeting, ok) in [
            ("220-x\r\n".repeat(1_000_000), false),
            (format!("{}220 x\r\n", format!("220-{}\r\n", "x".repeat(4000)).repeat(20)), false),
            ("220-a\r\n250 b\r\n".to_owned(), false),
            ("2é0 a\r\n".to_owned(), false),
            ("220-a\r\n220 b\r\n".to_owned(), true),
        ] {
            let shown: String = greeting.chars().take(20).collect();
            let port = serve(cert.server.clone(), true, move |mut c| {
                c.send(greeting.as_bytes());
                while c.line().is_some() {
                    c.say("250 OK");
                }
            });
            let result = Smtp::connect("127.0.0.1", port, "TLS", net::pinned_tls(&cert.pem).unwrap());
            assert_eq!(result.is_ok(), ok, "{shown}: {:?}", result.err());
        }
    }
}
