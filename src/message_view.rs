//! Read-only message inspection. Decode, parse and paginate on the provider worker.
use crate::{attachments, pictures, store::val, workspace::model, Desktop, Result};
use base64::Engine;
use serde_json::{json, Value};
use slint::{ComponentHandle, SharedString};
use std::sync::Arc;

pub fn decode(response: &Value) -> Result<Vec<u8>> {
    let encoded = response["source"]
        .as_str()
        .ok_or("Missing message source.")?;
    Ok(base64::engine::general_purpose::STANDARD.decode(encoded)?)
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

pub fn details(raw: &[u8], record: &Value, config: &Value) -> Result<Value> {
    let m = mail_parser::MessageParser::default()
        .parse_headers(raw)
        .ok_or("Missing message headers.")?;
    let mut evidence = json!({});
    pictures::apply_policy_headers(&mut evidence, m.headers_raw());
    // Only Proton's outer delivery headers are receiver evidence. Its decrypted
    // MIME entity may itself contain sender-supplied Authentication-Results.
    let trusted = if config["provider"] == "proton-native" {
        record
    } else {
        &evidence
    };
    let policy = pictures::policy_input_from_map(
        "",
        trusted.as_object().ok_or("Invalid message record.")?,
        None,
        pictures::ReceivingProvider::from_account_config(config),
        "",
    );
    let auth = pictures::authentication_results(&policy.auth_headers, config);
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
    Ok(json!({
        "fields":[addresses(m.from()), addresses(m.sender()), addresses(m.reply_to()),
            addresses(m.to()), addresses(m.cc()), m.date().map(|d| d.to_rfc3339()).unwrap_or_default(),
            received, m.message_id().map(|id| format!("<{id}>")).unwrap_or_default()],
        "size":raw.len(), "auth":auth, "hops":hops
    }))
}

pub fn show_details(ui: &Desktop, result: &Value) {
    let fields = result["fields"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| SharedString::from(v.as_str().unwrap_or_default()))
        .collect();
    ui.set_message_fields(model(fields));
    ui.set_message_bytes(
        result["size"]
            .as_u64()
            .unwrap_or_default()
            .to_string()
            .into(),
    );
    ui.set_message_auth(model(
        ["spf", "dkim", "dmarc", "compauth"]
            .iter()
            .map(|&key| SharedString::from(result["auth"][key].as_str().unwrap_or_default()))
            .collect(),
    ));
    let hops = result["hops"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|hop| crate::MailHop {
            origin: val(hop, "/from").into(),
            receiver: val(hop, "/by").into(),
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

pub struct Source {
    bytes: Arc<Vec<u8>>,
    text: SharedString,
    offsets: Vec<usize>,
}

impl Source {
    pub fn new(bytes: Vec<u8>) -> Self {
        let text = SharedString::from(String::from_utf8_lossy(&bytes).as_ref());
        // Avoid laying out a multi-megabyte base64 attachment in one TextEdit.
        let mut offsets = vec![0];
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
            bytes: Arc::new(bytes),
            text,
            offsets,
        }
    }

    pub fn show(self, ui: &Desktop) {
        let Self {
            bytes,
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
        ui.set_source_text(text.clone());
        ui.on_source_page(move |page| {
            let i = page.max(0) as usize;
            if i >= pages {
                return SharedString::default();
            }
            text[offsets[i]..offsets[i + 1]].into()
        });
        ui.set_source_pages(pages as i32);
        let weak = ui.as_weak();
        ui.on_save_source(move |title| {
            let Some(ui) = weak.upgrade() else { return };
            let dialog = rfd::AsyncFileDialog::new()
                .set_parent(&ui.window().window_handle())
                .set_title(title.as_str())
                .set_file_name("message.eml")
                .add_filter("EML", &["eml"])
                .save_file();
            let mut generation = 0;
            crate::with_state(|w| generation = w.form_version);
            let bytes = bytes.clone();
            let weak = weak.clone();
            std::thread::spawn(move || {
                let Some(file) = attachments::block_on(dialog) else {
                    return;
                };
                let result = attachments::write(file.path(), &bytes).map_err(|e| e.to_string());
                let _ = weak.upgrade_in_event_loop(move |ui| {
                    crate::with_state(|w| {
                        if generation == w.form_version && ui.get_form() == "View message source" {
                            match result {
                                Ok(()) => ui.set_status(ui.invoke_saved_label()),
                                Err(e) => ui.set_status(e.into()),
                            }
                        }
                    })
                });
            });
        });
    }
}

pub fn clear(ui: &Desktop) {
    ui.set_source_pages(0);
    ui.set_source_text(SharedString::default());
    ui.on_source_page(|_| SharedString::default());
    ui.on_save_source(|_| {});
    ui.set_message_fields(Default::default());
    ui.set_message_bytes(Default::default());
    ui.set_message_auth(Default::default());
    ui.set_message_hops(Default::default());
}

#[test]
fn proton_details_ignore_inner_verdicts() {
    let raw =
        b"Authentication-Results: mail.proton.me; dkim=pass\r\nFrom: sender@example.org\r\n\r\n";
    let config = json!({"provider":"proton-native"});
    assert_eq!(
        details(raw, &json!({}), &config).unwrap()["auth"],
        json!({})
    );
    let mut outer = json!({});
    pictures::apply_policy_headers(
        &mut outer,
        [("Authentication-Results", "mail.proton.me; dkim=fail")],
    );
    assert_eq!(
        details(raw, &outer, &config).unwrap()["auth"]["dkim"],
        "fail"
    );
}

#[test]
fn source_export_keeps_original_octets() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("mail.eml");
    let bytes = b"Content-Type: text/plain; charset=iso-8859-1\r\n\r\ncaf\xe9";
    let source = Source::new(bytes.to_vec());
    attachments::write(&file, &source.bytes).unwrap();
    assert_eq!(std::fs::read(file).unwrap(), bytes);
}
