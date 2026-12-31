//! Read-only message inspection. Decode, parse and paginate on the provider worker.
use crate::{attachments, pictures, store::val, workspace::model, Desktop, Result};
use serde_json::{json, Value};
use slint::{ComponentHandle, SharedString};
use std::sync::Arc;

// There is no wire copy for unsynced or sample mail. Include only fields
// actually present, without synthesizing dates, message ids or trace headers.
pub fn local(record: &Value, with_body: bool) -> Result<Vec<u8>> {
    use mail_builder::mime::MimePart;
    let clean = |v: &Value| v.as_str().unwrap_or("").replace(['\r', '\n'], " ");
    let mut headers = String::from("X-Bareed-Source: reconstructed from local record\r\n");
    for (name, key) in [
        ("From", "from"),
        ("Sender", "sender"),
        ("To", "toRecipients"),
        ("Cc", "ccRecipients"),
        ("Reply-To", "replyTo"),
    ] {
        let mut values = Vec::new();
        for addr in record[key]
            .as_array()
            .map(Vec::as_slice)
            .unwrap_or(std::slice::from_ref(&record[key]))
        {
            let email = clean(&addr["emailAddress"]["address"]);
            let display = clean(&addr["emailAddress"]["name"]);
            if !email.is_empty() {
                values.push(if display.is_empty() {
                    email
                } else {
                    format!(
                        "\"{}\" <{email}>",
                        display.replace('\\', "\\\\").replace('"', "\\\"")
                    )
                });
            }
        }
        if !values.is_empty() {
            headers.push_str(&format!("{name}: {}\r\n", values.join(", ")));
        }
    }
    for (name, key) in [("Subject", "subject"), ("Message-ID", "internetMessageId")] {
        let value = clean(&record[key]);
        if !value.is_empty() {
            headers.push_str(&format!("{name}: {value}\r\n"));
        }
    }
    if let Ok(date) = chrono::DateTime::parse_from_rfc3339(&clean(&record["sentDateTime"])) {
        headers.push_str(&format!("Date: {}\r\n", date.to_rfc2822()));
    }
    if !with_body {
        headers.push_str("\r\n");
        return Ok(headers.into_bytes());
    }
    headers.push_str("MIME-Version: 1.0\r\n");
    let mut out = headers.into_bytes();
    let mut parts = vec![MimePart::new(
        if record["body"]["contentType"]
            .as_str()
            .is_some_and(|v| v.eq_ignore_ascii_case("html"))
        {
            "text/html"
        } else {
            "text/plain"
        },
        record["body"]["content"].as_str().unwrap_or(""),
    )];
    for file in record["attachments"].as_array().into_iter().flatten() {
        use base64::Engine;
        if let Some(data) = file["contentBytes"].as_str() {
            let name = attachments::safe_name(&val(file, "/name"));
            let kind =
                attachments::content_type_or(file["contentType"].as_str().unwrap_or(""), &name)
                    .to_owned();
            parts.push(
                MimePart::new(
                    kind,
                    base64::engine::general_purpose::STANDARD.decode(data)?,
                )
                .attachment(name),
            );
        }
    }
    if parts.len() == 1 {
        parts.remove(0)
    } else {
        MimePart::new("multipart/mixed", parts)
    }
    .write_part(&mut out);
    Ok(out)
}

fn addresses(list: Option<&mail_parser::Address<'_>>) -> String {
    list.into_iter()
        .flat_map(|a| a.iter())
        .filter_map(|a| {
            let email = a.address()?;
            Some(match a.name() {
                Some(name) if !name.is_empty() => format!("{name} <{email}>"),
                _ => email.to_owned(),
            })
        })
        .collect::<Vec<_>>()
        .join(", ")
}

#[cfg(test)]
pub fn details(raw: &[u8], record: &Value, config: &Value) -> Result<Value> {
    details_with_host(raw, record, config, config["imapHost"].as_str())
}

fn inspection_policy(
    m: &mail_parser::Message<'_>,
    config: &Value,
    host: Option<&str>,
) -> Result<(pictures::PolicyInput, bool)> {
    let mut evidence = json!({});
    pictures::apply_policy_headers(&mut evidence, m.headers_raw());
    // The provider supplies only the outer delivery headers, even for
    // message/rfc822. A previously cached verdict may no longer be current.
    let mut policy = pictures::policy_input_from_map(
        "",
        evidence
            .as_object()
            .ok_or(crate::i18n::tr("Invalid message record."))?,
        None,
        pictures::ReceivingProvider::from_account_config(config),
        "",
    );
    let multiple_from = m.header_values(mail_parser::HeaderName::From).count() > 1
        || m.from().is_some_and(|from| from.iter().count() > 1);
    policy.multiple_from = multiple_from;
    // A duplicate From or a list of mailboxes has no single author.
    if let Some(from) = m.from().filter(|_| !multiple_from) {
        let mut addresses = from.iter();
        if let (Some(address), None) = (addresses.next(), addresses.next()) {
            policy.sender = address.address().unwrap_or_default().trim().to_lowercase();
        }
    }
    policy.recipients_present = true;
    policy.recipients = m
        .to()
        .into_iter()
        .flat_map(|list| list.iter())
        .chain(m.cc().into_iter().flat_map(|list| list.iter()))
        .filter_map(|addr| addr.address())
        .map(|s| s.trim().to_lowercase())
        .filter(|s| !s.is_empty())
        .collect();
    policy.has_list_id = m
        .header_raw("List-Id")
        .is_some_and(|s| !s.trim().is_empty());
    policy.own_addresses = pictures::own_addresses_from_config(config);
    policy.own_sender = pictures::is_own_sender(&policy.sender, &policy.own_addresses);
    policy.trusted_auth_host = host.unwrap_or_default().to_owned();
    policy.own_domain = pictures::address_domain(&val(config, "/email")).unwrap_or_default();
    policy.own_tenant = pictures::OwnTenant::from_config(config);
    Ok((policy, multiple_from))
}

pub fn details_with_host(
    raw: &[u8],
    record: &Value,
    config: &Value,
    host: Option<&str>,
) -> Result<Value> {
    let m = mail_parser::MessageParser::default()
        .parse_headers(crate::provider::mime::within(raw))
        .ok_or(crate::i18n::tr("Missing message headers."))?;
    let (policy, multiple_from) = inspection_policy(&m, config, host)?;
    let auth = pictures::authentication_results(&policy);
    // Received is prepended by each relay. Retain signed differences for clock skew.
    let mut received = m.received_all().collect::<Vec<_>>();
    received.reverse();
    let mut previous = None;
    let mut hops = vec![];
    for hop in received {
        let stamp = hop.date().map(|d| d.to_timestamp());
        let delay = stamp
            .zip(previous)
            .map(|(now, before): (i64, i64)| now - before);
        previous = stamp;
        hops.push(json!({
            "from":hop.from().map(ToString::to_string),
            "by":hop.by().map(ToString::to_string),
            "at":hop.date().map(|d| d.to_rfc3339()),
            "delay":delay
        }));
    }
    let received = record["receivedDateTime"]
        .as_str()
        .or_else(|| hops.last().and_then(|h| h["at"].as_str()))
        .unwrap_or_default();
    use mail_parser::HeaderName;
    let field = |name| {
        m.header_values(name)
            .map(|v| {
                if let Some(date) = v.as_datetime() {
                    return date.to_rfc3339();
                }
                if let Some(id) = v.as_text() {
                    return format!("<{id}>");
                }
                addresses(v.as_address())
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    Ok(json!({
        "microsoft":pictures::ReceivingProvider::from_account_config(config) == pictures::ReceivingProvider::Microsoft,
        "multipleFrom":multiple_from,
        "fields":[field(HeaderName::From), field(HeaderName::Sender), field(HeaderName::ReplyTo),
            field(HeaderName::To), field(HeaderName::Cc), field(HeaderName::Date),
            received, field(HeaderName::MessageId)],
        "size":record["size"], "auth":auth, "hops":hops
    }))
}

fn auth_chip(auth: &Value, method: &str) -> crate::AuthChip {
    let outcome = auth[method].as_str().unwrap_or_default();
    let pass = outcome == "pass";
    let other = method == "dkim" && pass && auth["otherSigner"] == true;
    crate::AuthChip {
        outcome: if other { "other" } else { outcome }.into(),
        green: pass && method != "spf" && auth["signedDomain"].is_string(),
    }
}

pub fn show_details(ui: &Desktop, result: &Value) {
    ui.set_status(Default::default());
    ui.set_multiple_from(result["multipleFrom"] == true);
    ui.set_proton_source(false);
    ui.set_protection_note(Default::default());
    ui.set_protected_text(Default::default());
    ui.set_reconstructed(result["reconstructed"] == true);
    let fields = result["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| {
            let clean = crate::bidi::strip_bidi_controls(v.as_str().unwrap_or_default());
            if ui.get_rtl() && !clean.is_empty() {
                crate::bidi::isolate_auto(&clean).into()
            } else {
                clean.into()
            }
        })
        .collect();
    ui.set_message_fields(model(fields));
    ui.set_message_bytes(
        result["size"]
            .as_u64()
            .map(|size| size.to_string())
            .unwrap_or_default()
            .into(),
    );
    ui.set_message_auth(model(
        ["spf", "dkim", "dmarc", "compauth"]
            .iter()
            .take(if result["microsoft"] == true { 4 } else { 3 })
            .map(|&key| auth_chip(&result["auth"], key))
            .collect(),
    ));
    let hops = result["hops"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|hop| {
            // The arrow and the delay's isolation follow the UI direction in
            // Slint (hop-route / hop-delay), so a language change applies live.
            let origin = crate::bidi::safe_address(&val(hop, "/from"));
            let receiver = crate::bidi::safe_address(&val(hop, "/by"));
            let delay = hop["delay"].as_i64().map(|seconds| seconds.to_string()).unwrap_or_default();
            crate::MailHop { origin: origin.into(), receiver: receiver.into(), at: val(hop, "/at").into(), delay: delay.into() }
        })
        .collect();
    ui.set_message_hops(model(hops));
}

#[derive(Clone)]
enum Export {
    Text(SharedString),
    Bytes(Arc<Vec<u8>>),
    Remote(Arc<crate::store::Store>, String, String, String),
}

#[derive(Default, Clone)]
pub struct Cancellation(Arc<std::sync::atomic::AtomicBool>);

impl Cancellation {
    pub(crate) fn cancel(&self) {
        self.0.store(true, std::sync::atomic::Ordering::Release);
    }
    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::Acquire)
    }
    /// Whether anybody else holds this token: a job that waits or runs.
    pub(crate) fn in_use(&self) -> bool {
        Arc::strong_count(&self.0) > 1
    }
    /// Reaches the job without keeping its token alive.
    pub(crate) fn watch(&self) -> Watched {
        Watched(Arc::downgrade(&self.0))
    }
    pub fn check(&self) -> Result<()> {
        if self.is_cancelled() {
            return Err(crate::i18n::tr("Save canceled.").into());
        }
        Ok(())
    }
}

/// The token of a job that may have ended in the meantime.
pub(crate) struct Watched(std::sync::Weak<std::sync::atomic::AtomicBool>);

impl Watched {
    pub(crate) fn runs(&self) -> bool {
        self.0.strong_count() > 0
    }
    /// Cancelled, and not over yet.
    pub(crate) fn ends(&self) -> bool {
        self.0
            .upgrade()
            .is_some_and(|token| token.load(std::sync::atomic::Ordering::Acquire))
    }
    /// False when the job is over, or was cancelled before.
    pub(crate) fn cancel(&self) -> bool {
        self.0
            .upgrade()
            .is_some_and(|token| !token.swap(true, std::sync::atomic::Ordering::AcqRel))
    }
}

// Keep incomplete bytes in a sibling temporary file. Drop removes it on any
// error, including cancellation and a failed rename.
pub fn atomic_save(
    path: &std::path::Path,
    cancel: &Cancellation,
    write: impl FnOnce(&mut std::fs::File) -> Result<()>,
) -> Result<()> {
    cancel.check()?;
    let builder = tempfile::Builder::new();
    #[cfg(unix)]
    let builder = {
        use std::os::unix::fs::PermissionsExt;
        let mut builder = builder;
        builder.permissions(std::fs::Permissions::from_mode(0o666));
        builder
    };
    let mut temp = builder.tempfile_in(
        path.parent()
            .ok_or(crate::i18n::tr("Missing destination folder."))?,
    )?;
    write(temp.as_file_mut())?;
    temp.as_file().sync_all()?;
    let _ = attachments::mark_downloaded(temp.path());
    cancel.check()?;
    temp.persist(path)?;
    Ok(())
}

impl Export {
    fn save(&self, path: &std::path::Path, cancel: &Cancellation) -> Result<()> {
        use std::io::Write;
        let ext = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("eml")
            .to_ascii_lowercase();
        let save = |bytes: &[u8]| {
            let converted;
            let bytes = if ext == "eml" {
                bytes
            } else {
                converted =
                    crate::mail_files::convert(bytes, &ext).map_err(|_| crate::i18n::tr("Cannot save message."))?;
                &converted[..]
            };
            atomic_save(path, cancel, |file| {
                for chunk in bytes.chunks(256 * 1024) {
                    cancel.check()?;
                    file.write_all(chunk)?;
                }
                Ok(())
            })
        };
        match self {
            Self::Text(text) => save(text.as_bytes()),
            Self::Bytes(bytes) => save(bytes),
            Self::Remote(store, account, id, remote) => {
                if ext != "eml" {
                    return Err(crate::i18n::tr("Cannot save message.").into());
                }
                crate::jobs::save_message_source(store, account, id, remote, path, cancel)
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Reconstruction {
    Original,
    Local,
    Proton,
}

pub struct Source {
    protection: Option<(String, String)>,
    reconstruction: Reconstruction,
    export: Export,
    text: SharedString,
    offsets: Vec<usize>,
}

impl Source {
    pub(crate) fn with_protection(mut self, result: Option<(String,String)>) -> Self {
        self.protection = result;
        self
    }

    #[cfg(windows)]
    pub(crate) fn drag_copy(&self, path: &std::path::Path) -> Result<()> {
        self.export.save(path, &Cancellation::default())
    }

    fn large(export: Export) -> Self {
        Self {
            reconstruction: Reconstruction::Original,
            export,
            text: Default::default(),
            protection: None,
            offsets: vec![0],
        }
    }

    pub fn remote(
        store: Arc<crate::store::Store>,
        account: &str,
        id: &str,
        remote: String,
    ) -> Self {
        Self::large(Export::Remote(store, account.into(), id.into(), remote))
    }

    pub fn reconstructed(record: &Value) -> Result<Self> {
        let mut source = Self::new(local(record, true)?);
        source.reconstruction = Reconstruction::Local;
        Ok(source)
    }

    // Native Proton reassembles decrypted parts. Bridge returns IMAP wire bytes.
    pub(crate) fn for_provider(mut self, provider: &str) -> Self {
        if provider == "proton-native" {
            self.reconstruction = Reconstruction::Proton;
        }
        self
    }

    pub fn new(bytes: Vec<u8>) -> Self {
        use crate::provider::SOURCE_LIMIT;
        if bytes.len() > SOURCE_LIMIT {
            return Self::large(Export::Bytes(Arc::new(bytes)));
        }
        let (text, export) = if let Ok(valid) = std::str::from_utf8(&bytes) {
            let text = SharedString::from(valid);
            (text.clone(), Export::Text(text))
        } else {
            let mut text = SharedString::default();
            for chunk in bytes.utf8_chunks() {
                let replacement = if chunk.invalid().is_empty() {
                    ""
                } else {
                    "�"
                };
                if text.len() + chunk.valid().len() + replacement.len() > SOURCE_LIMIT {
                    return Self::large(Export::Bytes(Arc::new(bytes)));
                }
                text.push_str(chunk.valid());
                text.push_str(replacement);
            }
            (text, Export::Bytes(Arc::new(bytes)))
        };
        // Avoid laying out a multi-megabyte base64 attachment in one TextEdit.
        let mut offsets = if text.is_empty() { vec![0, 0] } else { vec![0] };
        let mut start = 0;
        while start < text.len() {
            let mut end = (start + 32768).min(text.len());
            if end < text.len() {
                while !text.is_char_boundary(end) {
                    end -= 1;
                }
                if let Some(i) = text[start..end].rfind('\n').filter(|i| *i > 16384) {
                    end = start + i + 1;
                }
            }
            offsets.push(end);
            start = end;
        }
        Self {
            reconstruction: Reconstruction::Original,
            export,
            text,
            offsets,
            protection: None,
        }
    }

    pub fn show(self, ui: &Desktop) {
        ui.set_reconstructed(self.reconstruction != Reconstruction::Original);
        ui.set_proton_source(self.reconstruction == Reconstruction::Proton);
        let Self {
            protection,
            reconstruction: _,
            export,
            text,
            offsets,
        } = self;
        let (note, body) = protection.unwrap_or_default();
        ui.set_protection_note(note.into());
        ui.set_protected_text(body.into());
        let pages = offsets.len() - 1;
        ui.set_source_font(
            if cfg!(windows) {
                "Consolas"
            } else if cfg!(target_os = "macos") {
                "Menlo"
            } else {
                "monospace"
            }
            .into(),
        );
        ui.set_status(Default::default());
        ui.set_source_too_large(pages == 0);
        let copy = text.clone();
        let weak = ui.as_weak();
        ui.on_copy_source(move || {
            if let Some(ui) = weak.upgrade().filter(|_| !copy.is_empty()) {
                ui.invoke_write_clipboard(copy.clone());
            }
        });
        ui.on_source_page(move |page| {
            let i = page.max(0) as usize;
            if i >= pages {
                return SharedString::default();
            }
            text[offsets[i]..offsets[i + 1]].into()
        });
        ui.set_source_pages(pages as i32);
        let weak = ui.as_weak();
        let cancel = Cancellation::default();
        let token = cancel.clone();
        ui.on_cancel_export(move || token.cancel());
        ui.on_save_source(move |title| {
            let Some(ui) = weak.upgrade() else { return };
            if !begin_save(&ui) {
                return;
            }
            let dialog = rfd::AsyncFileDialog::new()
                .set_parent(&ui.window().window_handle())
                .set_title(title.as_str())
                .set_file_name("message.eml")
                .add_filter("EML", &["eml"])
                .add_filter("MBOX", &["mbox"])
                .add_filter("Markdown", &["md"])
                .add_filter("MSG", &["msg"])
                .add_filter("TXT", &["txt"])
                .add_filter("HTML", &["html"])
                .add_filter("PDF", &["pdf"])
                .save_file();
            let export = export.clone();
            let cancel = cancel.clone();
            let weak = weak.clone();
            let saving = crate::leaving::FileSave::begin();
            std::thread::spawn(move || {
                let mut saving = saving;
                let result = attachments::block_on(dialog).map(|file| {
                    saving.chosen();
                    export.save(file.path(), &cancel).map_err(|e| e.to_string())
                });
                if matches!(result, Some(Err(_))) {
                    saving.failed();
                }
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    if cancel.check().is_err() {
                        return;
                    }
                    ui.set_source_saving(false);
                    ui.set_status(match result {
                        None => Default::default(),
                        Some(Ok(())) => ui.invoke_saved_label(),
                        Some(Err(e)) => e.into(),
                    });
                });
            });
        });
    }
}

pub fn begin_save(ui: &Desktop) -> bool {
    if ui.get_source_saving() {
        return false;
    }
    ui.set_source_saving(true);
    ui.set_status(ui.invoke_saving_label());
    true
}

pub fn install_clipboard(ui: &Desktop) {
    // Slint 1.19 exposes the platform trait but no public accessor for the
    // active platform. Keep the arboard owner alive for X11 selections.
    let clipboard = std::cell::RefCell::new(None);
    let weak = ui.as_weak();
    ui.on_write_clipboard(move |text| {
        let mut slot = clipboard.borrow_mut();
        let result = (|| -> std::result::Result<(), arboard::Error> {
            if slot.is_none() {
                *slot = Some(arboard::Clipboard::new()?);
            }
            slot.as_mut().unwrap().set_text(text.as_str())
        })();
        if let Some(ui) = weak.upgrade() {
            if ui.get_reviewing_diagnostics() && text == ui.get_diagnostics_preview() {
                tracing::debug!(copied = result.is_ok(), "Diagnostics clipboard operation");
                let message = if result.is_ok() {
                    crate::i18n::tr("Diagnostics copied.")
                } else {
                    crate::i18n::tr("Could not copy diagnostics.")
                };
                ui.set_status(message.into());
            } else if result.is_err() {
                ui.set_status(crate::i18n::tr("Could not copy the message source.").into());
            }
        }
    });
}

pub fn clear(ui: &Desktop) {
    ui.set_export_source(false);
    ui.invoke_cancel_export();
    ui.on_cancel_export(|| {});
    ui.set_source_saving(false);
    ui.set_status(Default::default());
    ui.set_multiple_from(false);
    ui.set_reconstructed(false);
    ui.set_proton_source(false);
    ui.set_source_pages(0);
    ui.set_source_too_large(false);
    ui.on_copy_source(|| {});
    ui.on_source_page(|_| SharedString::default());
    ui.on_save_source(|_| {});
    ui.set_message_fields(Default::default());
    ui.set_message_bytes(Default::default());
    ui.set_message_auth(Default::default());
    ui.set_message_hops(Default::default());
}

#[test]
fn proton_details_use_fresh_outer_verdicts() {
    let raw =
        b"Authentication-Results: mail.proton.me; dkim=pass\r\nFrom: sender@example.org\r\n\r\n";
    let config = json!({"provider":"proton-native"});
    assert_eq!(
        details(raw, &json!({}), &config).unwrap()["auth"]["dkim"],
        "pass"
    );
    let mut outer = json!({});
    pictures::apply_policy_headers(
        &mut outer,
        [("Authentication-Results", "mail.proton.me; dkim=fail")],
    );
    assert_eq!(
        details(raw, &outer, &config).unwrap()["auth"]["dkim"],
        "pass"
    );
}

#[test]
fn source_export_keeps_original_octets() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("mail.eml");
    let bytes = b"Content-Type: text/plain; charset=iso-8859-1\r\n\r\ncaf\xe9";
    let source = Source::new(bytes.to_vec());
    source.export.save(&file, &Cancellation::default()).unwrap();
    assert_eq!(std::fs::read(file).unwrap(), bytes);
}

#[cfg(unix)]
#[test]
fn source_export_respects_umask() {
    use std::os::unix::fs::PermissionsExt;
    let dir = tempfile::tempdir().unwrap();
    let control = dir.path().join("control");
    std::fs::write(&control, b"").unwrap();
    let saved = dir.path().join("saved.eml");
    Source::new(vec![1]).export.save(&saved, &Cancellation::default()).unwrap();
    let mode = |p| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(saved), mode(control));
}

#[test]
fn inspection_atomic_save() {
    let dir = tempfile::tempdir().unwrap();
    for bytes in [b"new".to_vec(), vec![0xff]] {
        let file = dir.path().join("message.eml");
        std::fs::write(&file, b"previous").unwrap();
        let alias = dir.path().join("other.eml");
        std::fs::hard_link(&file, &alias).unwrap();
        Source::new(bytes)
            .export
            .save(&file, &Cancellation::default())
            .unwrap();
        assert_eq!(
            std::fs::read(&alias).unwrap(),
            b"previous",
            "save overwrote the original in place"
        );
        std::fs::remove_file(alias).unwrap();
    }
}

#[test]
fn inspection_cancel_before_commit_cleans_up() {
    use std::io::Write;
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("saved.eml");
    std::fs::write(&path, b"unchanged").unwrap();
    let token = Cancellation::default();
    assert!(atomic_save(&path, &token, |file| {
        file.write_all(b"incomplete")?;
        token.cancel();
        Ok(())
    })
    .is_err());
    assert_eq!(std::fs::read(path).unwrap(), b"unchanged");
    assert_eq!(std::fs::read_dir(dir.path()).unwrap().count(), 1);
}

#[cfg(test)]
pub(crate) mod auth_tests {
    use super::*;

    pub(crate) const M365_RELAYED_SPOOF: &[u8] = b"Authentication-Results: spf=pass (sender IP is 192.0.2.10)\r\n smtp.mailfrom=relay.other.test; dkim=pass (signature was verified)\r\n header.d=relay.other.test;dmarc=pass action=none\r\n header.from=example.test;compauth=pass reason=100\r\nReceived: from relay.other.test (192.0.2.10) by\r\n AM0PR01MB0001.eurprd01.prod.outlook.com with HTTPS; Mon, 14 Dec 2026 09:00:00 +0000\r\nFrom: ceo@example.test\r\nTo: user@example.test\r\nSubject: wire\r\n\r\n";

    pub(crate) const SOFTSEAL: &[u8] = concat!(
        "Authentication-Results: spf=pass smtp.mailfrom=example.test;\r\n",
        " dkim=none; dmarc=pass header.from=example.test; arc=pass; compauth=pass\r\n",
        "ARC-Authentication-Results: i=1; mx.microsoft.com; dkim=pass header.d=example.test\r\n",
        "Received: from relay.other.test by AM0PR01MB0001.eurprd01.prod.outlook.com\r\n",
        " with HTTPS; Mon, 14 Dec 2026 09:00:00 +0000\r\n",
        "From: ceo@example.test\r\nTo: user@example.test\r\n\r\n",
    ).as_bytes();

    fn check_chips(raw: &[u8], expected: pictures::Authorship) {
        let config = json!({
            "provider": "outlook", "email": "user@recipient.test",
            "homeId": "user.11111111-2222-3333-4444-555555555555",
            "tenant": {"id": "11111111-2222-3333-4444-555555555555", "domains": ["recipient.test"]}
        });
        let message = mail_parser::MessageParser::default().parse_headers(raw).unwrap();
        let (policy, _) = inspection_policy(&message, &config, None).unwrap();
        assert_eq!(pictures::authorship(&policy), expected);
        let info = details(raw, &json!({}), &config).unwrap();
        let auth = &info["auth"];
        assert_eq!(auth["signedDomain"].as_str(), expected.signed_domain());
        for method in ["spf", "dkim", "dmarc", "compauth"] {
            let chip = auth_chip(auth, method);
            assert_eq!(chip.green, expected.signed_domain().is_some() && method != "spf", "{method}");
            assert_ne!(chip.outcome, "verified");
        }
    }

    #[test]
    fn signed_chips_ignore_an_unrelated_failing_signature() {
        for clauses in [
            "dkim=pass header.d=example.test; dkim=fail header.d=other.test",
            "dkim=fail header.d=other.test; dkim=pass header.d=example.test",
        ] {
            let raw = String::from_utf8_lossy(M365_RELAYED_SPOOF)
                .replace("dkim=pass (signature was verified)\r\n header.d=relay.other.test", clauses)
                .replace("To: user@example.test", "To: user@recipient.test");
            check_chips(raw.as_bytes(), pictures::Authorship::Signed("example.test".into()));
            let d = details(raw.as_bytes(), &json!({}), &json!({"provider":"outlook"})).unwrap();
            assert_eq!(d["auth"]["dkim"], "pass");
        }
    }

    #[test]
    fn signed_chips_accept_the_shared_header_i_verdict() {
        let raw = String::from_utf8_lossy(M365_RELAYED_SPOOF)
            .replace("header.d=relay.other.test", "header.i=@mail.example.test")
            .replace("To: user@example.test", "To: user@recipient.test");
        check_chips(raw.as_bytes(), pictures::Authorship::Signed("example.test".into()));
    }

    #[test]
    fn replayed_signed_chips_drop_verified_when_not_addressed_to_account() {
        let raw = String::from_utf8_lossy(M365_RELAYED_SPOOF)
            .replace("header.d=relay.other.test", "header.d=example.test");
        check_chips(
            raw.as_bytes(),
            pictures::Authorship::NotAddressedToYou { domain: "example.test".into() },
        );
        let with_list = raw.replace("Subject: wire\r\n", "Subject: wire\r\nList-Id: <news.example.test>\r\n");
        check_chips(with_list.as_bytes(), pictures::Authorship::Signed("example.test".into()));
    }

    #[test]
    fn path_only_softseal_chips_are_neutral_despite_spf_dmarc_and_arc() {
        check_chips(SOFTSEAL, pictures::Authorship::PathOnly { relay: String::new() });
    }

    #[test]
    fn foreign_tenant_chips_never_verify_the_sender() {
        for relayed in [false, true] {
            let stamps = if relayed {
                "X-MS-Exchange-CrossTenant-FromEntityHeader: HybridOnPrem\r\nX-Forefront-Antispam-Report: SFP:1501;\r\n"
            } else { "" };
            let raw = format!("X-OriginatorOrg: outside.onmicrosoft.com\r\n{stamps}{}", String::from_utf8_lossy(SOFTSEAL));
            check_chips(raw.as_bytes(), pictures::Authorship::ForeignTenant {
                org: "outside.onmicrosoft.com".into(), relayed,
            });
        }
    }

    #[test]
    fn failed_chips_suppress_an_aligned_pass() {
        let raw = String::from_utf8_lossy(M365_RELAYED_SPOOF)
            .replace("header.d=relay.other.test", "header.d=example.test")
            .replace("compauth=pass", "compauth=fail");
        check_chips(raw.as_bytes(), pictures::Authorship::Failed);
    }

    #[test]
    fn unknown_chips_ignore_missing_or_ambiguous_from() {
        for from in ["", "From: other@example.test\r\nFrom: ceo@example.test\r\n",
            "From: ceo@example.test, other@example.test\r\n"] {
            let raw = String::from_utf8_lossy(M365_RELAYED_SPOOF)
                .replace("header.d=relay.other.test", "header.d=example.test")
                .replace("From: ceo@example.test\r\n", from);
            check_chips(raw.as_bytes(), pictures::Authorship::Unknown);
        }
    }

    // SoftSeal: DKIM passes only for the relay's d=, which is not aligned with From.
    #[test]
    fn repro_chips_green_without_aligned_dkim_m365() {
        let config = json!({"provider":"outlook"});
        let d = crate::message_view::details(M365_RELAYED_SPOOF, &json!({}), &config).unwrap();

        assert!(d["auth"]["signedDomain"].is_null());
        assert_eq!(auth_chip(&d["auth"], "dkim").outcome, "other");
        for m in ["spf", "dkim", "dmarc", "compauth"] {
            assert!(!auth_chip(&d["auth"], m).green, "{m}");
        }
    }

    // An unrelated pass must not mask an aligned failure.
    #[test]
    fn repro_dkim_chip_pass_hides_aligned_fail() {
        let raw = b"Authentication-Results: spf=fail smtp.mailfrom=example.test;\r\n dkim=fail (body hash did not verify) header.d=example.test;\r\n dkim=pass header.d=attacker.other.test;\r\n dmarc=fail action=quarantine header.from=example.test;compauth=fail reason=000\r\nReceived: from attacker.other.test (192.0.2.11) by\r\n AM0PR01MB0001.eurprd01.prod.outlook.com with HTTPS; Mon, 14 Dec 2026 09:00:00 +0000\r\nFrom: ceo@example.test\r\n\r\n";
        let config = json!({"provider":"outlook"});
        let d = crate::message_view::details(raw, &json!({}), &config).unwrap();

        assert_eq!(d["auth"]["dkim"], "fail");
        assert!(!auth_chip(&d["auth"], "dkim").green);
    }

    // Conflicting trusted headers must agree with the policy verdict.
    #[test]
    fn repro_chips_pass_while_policy_fails() {
        let raw = b"Authentication-Results: dkim=fail header.d=example.test; dmarc=fail action=quarantine header.from=example.test; compauth=fail reason=000\r\nAuthentication-Results: dkim=pass header.d=example.test; dmarc=pass header.from=example.test; compauth=pass reason=100\r\nReceived: from relay.other.test (192.0.2.10) by\r\n AM0PR01MB0001.eurprd01.prod.outlook.com with HTTPS; Mon, 14 Dec 2026 09:00:00 +0000\r\nFrom: ceo@example.test\r\n\r\n";
        let config = json!({"provider":"outlook"});
        let d = crate::message_view::details(raw, &json!({}), &config).unwrap();
        let mut evidence = json!({});
        let m = mail_parser::MessageParser::default().parse_headers(raw).unwrap();
        crate::pictures::apply_policy_headers(&mut evidence, m.headers_raw());
        let input = crate::pictures::policy_input_from_map("", evidence.as_object().unwrap(), None,
            crate::pictures::ReceivingProvider::Microsoft, "");
        let outcome = crate::pictures::evaluate_auth_with_host(&input.auth_headers,
            crate::pictures::ReceivingProvider::Microsoft, None);

        for method in ["dkim", "dmarc", "compauth"] {
            assert_eq!(d["auth"][method], "fail");
            assert!(!auth_chip(&d["auth"], method).green);
        }
        assert!(matches!(outcome, crate::pictures::AuthOutcome::Fail));
    }

    #[test]
    fn scoped_ipv6_and_numeric_hosts_are_rejected() {
        for host in ["[::1]", "::1", "[fe80::1%eth0]", "fe80::1%eth0", "127.1", "[127.1]", "1234"] {
            assert_eq!(crate::pictures::trusted_host_name(host), None, "{host}");
        }
    }

    #[test]
    fn dkim_alignment_requires_one_from_and_a_real_signing_property() {
        let raw = String::from_utf8_lossy(M365_RELAYED_SPOOF);
        let check = |property: &str| {
            let raw = raw.replace("header.d=relay.other.test", property);
            details(raw.as_bytes(), &json!({}), &json!({"provider":"outlook"})).unwrap()
        };
        let d = check("header.d=relay.EXAMPLE.test");
        assert_eq!(d["auth"]["signedDomain"], "example.test");
        assert!(!auth_chip(&d["auth"], "spf").green);
        for method in ["dkim", "dmarc", "compauth"] {
            assert!(auth_chip(&d["auth"], method).green);
        }
        for property in ["", "(header.d=example.test)", "reason=\"x header.d=example.test y\"",
            "header.d=example.test\r\nFrom: second@example.test"] {
            let d = check(property);
            assert!(d["auth"]["signedDomain"].is_null(), "{property}");
            assert!(!auth_chip(&d["auth"], "dkim").green);
        }
    }

    #[test]
    fn self_sent_signed_mail_stays_signed_in_message_details() {
        let raw = concat!(
            "Authentication-Results: mx.company.test; dkim=pass header.d=company.test; dmarc=pass header.from=company.test\r\n",
            "From: Me <me@company.test>\r\n",
            "To: Colleague <colleague@other.test>\r\n",
            "Subject: Self sent\r\n\r\n",
            "Hello"
        );
        let config = json!({
            "provider": "imap",
            "email": "me@company.test",
            "imapHost": "mx.company.test"
        });
        let m = mail_parser::MessageParser::default()
            .parse_headers(raw.as_bytes())
            .unwrap();
        let (policy, _) = inspection_policy(&m, &config, Some("mx.company.test")).unwrap();
        assert!(policy.own_sender);
        assert_eq!(
            pictures::authorship(&policy),
            pictures::Authorship::Signed("company.test".into())
        );
        let d = details(raw.as_bytes(), &json!({}), &config).unwrap();
        assert_eq!(d["auth"]["signedDomain"], "company.test");
    }
}
