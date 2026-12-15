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

pub fn details_with_host(
    raw: &[u8],
    record: &Value,
    config: &Value,
    host: Option<&str>,
) -> Result<Value> {
    let m = mail_parser::MessageParser::default()
        .parse_headers(raw)
        .ok_or(crate::i18n::tr("Missing message headers."))?;
    let mut evidence = json!({});
    pictures::apply_policy_headers(&mut evidence, m.headers_raw());
    // The provider supplies only the outer delivery headers, even for
    // message/rfc822. A previously cached verdict may no longer be current.
    let policy = pictures::policy_input_from_map(
        "",
        evidence
            .as_object()
            .ok_or(crate::i18n::tr("Invalid message record."))?,
        None,
        pictures::ReceivingProvider::from_account_config(config),
        "",
    );
    let auth = pictures::authentication_results(
        &policy.auth_headers,
        pictures::ReceivingProvider::from_account_config(config),
        host,
    );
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
        "multipleFrom":m.header_values(HeaderName::From).count() > 1,
        "fields":[field(HeaderName::From), field(HeaderName::Sender), field(HeaderName::ReplyTo),
            field(HeaderName::To), field(HeaderName::Cc), field(HeaderName::Date),
            received, field(HeaderName::MessageId)],
        "size":record["size"], "auth":auth, "hops":hops
    }))
}

pub fn show_details(ui: &Desktop, result: &Value) {
    ui.set_status(Default::default());
    ui.set_multiple_from(result["multipleFrom"] == true);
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
            .map(|&key| SharedString::from(result["auth"][key].as_str().unwrap_or_default()))
            .collect(),
    ));
    let hops = result["hops"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|hop| crate::MailHop {
            origin: crate::bidi::safe_address(&val(hop, "/from")).into(),
            receiver: crate::bidi::safe_address(&val(hop, "/by")).into(),
            at: val(hop, "/at").into(),
            delay: hop["delay"]
                .as_i64()
                .map(|s| s.to_string())
                .unwrap_or_default()
                .into(),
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
    pub fn check(&self) -> Result<()> {
        if self.0.load(std::sync::atomic::Ordering::Acquire) {
            return Err(crate::i18n::tr("Save canceled.").into());
        }
        Ok(())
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
    let mut temp = tempfile::NamedTempFile::new_in(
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
        let save = |bytes: &[u8]| {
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
                crate::jobs::save_message_source(store, account, id, remote, path, cancel)
            }
        }
    }
}

pub struct Source {
    reconstructed: bool,
    export: Export,
    text: SharedString,
    offsets: Vec<usize>,
}

impl Source {
    fn large(export: Export) -> Self {
        Self {
            reconstructed: false,
            export,
            text: Default::default(),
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
        source.reconstructed = true;
        Ok(source)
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
            reconstructed: false,
            export,
            text,
            offsets,
        }
    }

    pub fn show(self, ui: &Desktop) {
        ui.set_reconstructed(self.reconstructed);
        let Self {
            reconstructed: _,
            export,
            text,
            offsets,
        } = self;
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
                .save_file();
            let export = export.clone();
            let cancel = cancel.clone();
            let weak = weak.clone();
            std::thread::spawn(move || {
                let result = attachments::block_on(dialog)
                    .map(|file| export.save(file.path(), &cancel).map_err(|e| e.to_string()));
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
        if result.is_err() {
            if let Some(ui) = weak.upgrade() {
                ui.set_status(crate::i18n::tr("Could not copy the message source.").into());
            }
        }
    });
}

pub fn clear(ui: &Desktop) {
    ui.invoke_cancel_export();
    ui.on_cancel_export(|| {});
    ui.set_source_saving(false);
    ui.set_status(Default::default());
    ui.set_multiple_from(false);
    ui.set_reconstructed(false);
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
