//! Ordinary-account S/MIME and PGP/MIME. Only the encrypted store holds
//! the pinned keys. The message, draft and provider IPC never carry secrets.
use super::{delivery, mime, proton};
use crate::{Result, i18n, store::val};
use base64::{Engine, engine::general_purpose::STANDARD as B64};
use mail_parser::{MessageParser, MimeHeaders};
use pgp::{
    composed::{
        Deserializable, DetachedSignature, Message, MessageBuilder, SignedPublicKey,
        SignedSecretKey,
    },
    crypto::{hash::HashAlgorithm, sym::SymmetricKeyAlgorithm},
    types::Password,
};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use serde_json::{Value, json};
use std::{collections::BTreeSet, io::Read, path::PathBuf};

mod smime;
#[cfg(test)]
mod tests;
pub(crate) mod trust;

pub const OPTIONS: [&str; 5] = ["", "smime-sign", "smime-encrypt", "pgp-sign", "pgp-encrypt"];
const INVALID: &str = "Invalid protected message.";
pub const RIGHTS_UNAVAILABLE: &str = "This account can't send with the chosen message protection.";

/// Wipe imported secrets on every return path, including a failed batch.
pub(crate) struct KeyRing(pub(crate) Value);
impl Drop for KeyRing {
    fn drop(&mut self) {
        proton::wipe(&mut self.0);
    }
}

pub fn requested(draft: &Value) -> bool {
    draft
        .get("mailProtection")
        .is_some_and(|v| v != "" && !v.is_null())
}

/// A key the user has marked as no longer to be used, in the key manager.
fn revoked(ring: &Value, address: &str, slot: &str) -> bool {
    ring[address][format!("{slot}Revoked")].is_string()
}

fn pgp_secret(ring: &Value, email: &str) -> Result<SignedSecretKey> {
    if revoked(ring, email, "asc") {
        return Err(INVALID.into());
    }
    let (key, _) = SignedSecretKey::from_string(ring[email]["asc"].as_str().ok_or(INVALID)?)?;
    if key.primary_key.secret_params().is_encrypted()
        || key
            .secret_subkeys
            .iter()
            .any(|sub| sub.key.secret_params().is_encrypted())
    {
        return Err(INVALID.into());
    }
    key.verify_bindings()?;
    check_user(&key.to_public_key(), email)?;
    Ok(key)
}

fn check_user(key: &SignedPublicKey, email: &str) -> Result<()> {
    key.verify_bindings()?;
    if !key.details.users.iter().any(|user| {
        user.id
            .as_str()
            .and_then(delivery::single)
            .is_some_and(|a| a.eq_ignore_ascii_case(email))
            && user.verify_bindings(&key.primary_key).is_ok()
    }) || !proton::keys::primary(key, chrono::Utc::now().timestamp() as u32, false)
    {
        return Err(INVALID.into());
    }
    Ok(())
}

fn pgp_public(ring: &Value, email: &str) -> Result<SignedPublicKey> {
    if revoked(ring, email, "asc") {
        return Err(INVALID.into());
    }
    let armor = ring[email]["asc"].as_str().ok_or(INVALID)?;
    let key = if armor.starts_with("-----BEGIN PGP PRIVATE KEY BLOCK") {
        pgp_secret(ring, email)?.to_public_key()
    } else {
        SignedPublicKey::from_string(armor)?.0
    };
    check_user(&key, email)?;
    Ok(key)
}

/// Only explicit file picker selections become pins. Never derive a disk
/// path from an address in incoming mail. A batch is validated atomically.
pub fn import(ring: &mut Value, paths: Vec<PathBuf>) -> Result<()> {
    if paths.is_empty() || paths.len() > 256 {
        return Err(INVALID.into());
    }
    let mut selected = BTreeSet::new();
    for path in paths {
        let address = path
            .file_stem()
            .and_then(|s| s.to_str())
            .ok_or(INVALID)?
            .to_ascii_lowercase();
        let ext = path
            .extension()
            .and_then(|s| s.to_str())
            .ok_or(INVALID)?
            .to_ascii_lowercase();
        if delivery::single(&address).as_ref() != Some(&address)
            || !matches!(ext.as_str(), "crt" | "asc" | "key")
            || !selected.insert((address.clone(), ext.clone()))
        {
            return Err(INVALID.into());
        }
        let mut text = zeroize::Zeroizing::new(String::new());
        std::fs::File::open(path)?
            .take(1024 * 1024 + 1)
            .read_to_string(&mut text)?;
        if text.len() > 1024 * 1024 {
            return Err(INVALID.into());
        }
        if let Some(entry) = ring[&address].as_object_mut() {
            entry.remove(&format!("{ext}Revoked"));
        }
        let slot = &mut ring[&address][&ext];
        proton::wipe(slot);
        *slot = json!(text.trim_start());
    }
    for (address, ext) in &selected {
        if ext == "asc" {
            pgp_public(ring, address)?;
        } else {
            let cert = smime::certificate(ring, address, true)
                .or_else(|_| smime::certificate(ring, address, false))?;
            if ring[address]["key"].is_string() {
                smime::private(ring, address, &cert)?;
            }
        }
    }
    tracing::info!(files = selected.len(), "Validated protection files");
    Ok(())
}

pub fn recipients(draft: &Value) -> Result<BTreeSet<String>> {
    let mut addresses = BTreeSet::new();
    for field in ["to", "cc", "bcc"] {
        for (_, address) in mime::recipients(draft[field].as_str().unwrap_or(""))? {
            addresses.insert(address.to_ascii_lowercase());
        }
    }
    if addresses.is_empty() {
        return Err(i18n::tr("Enter a recipient.").into());
    }
    Ok(addresses)
}

fn covered<T>(
    addresses: &BTreeSet<String>,
    mut load: impl FnMut(&str) -> Result<T>,
) -> Result<Vec<T>> {
    let mut missing = vec![];
    let mut keys = vec![];
    for address in addresses {
        match load(address) {
            Ok(key) => keys.push(key),
            Err(_) => missing.push(crate::bidi::safe_address(address)),
        }
    }
    if !missing.is_empty() {
        tracing::warn!(
            missing = missing.len(),
            "Stopped delivery for incomplete encryption coverage"
        );
        return Err(i18n::tr1(
            "Cannot encrypt. A valid certificate or public key is missing for {}.",
            &missing.join(", "),
        )
        .into());
    }
    Ok(keys)
}

fn encoded(data: &[u8]) -> String {
    let b64 = B64.encode(data);
    let mut text = String::new();
    for chunk in b64.as_bytes().chunks(64) {
        text.push_str(std::str::from_utf8(chunk).expect("base64"));
        text.push_str("\r\n");
    }
    text
}

fn multipart(kind: &str, protocol: &str, first: &[u8], second: &str) -> Vec<u8> {
    let boundary = uuid::Uuid::new_v4().simple().to_string();
    let hash = match (kind, protocol) {
        ("signed", "application/pgp-signature") => "; micalg=pgp-sha256",
        ("signed", _) => "; micalg=sha-256",
        _ => "",
    };
    let mut wire=format!("Content-Type: multipart/{kind}; protocol=\"{protocol}\"{hash};\r\n boundary=\"{boundary}\"\r\n\r\n--{boundary}\r\n").into_bytes();
    wire.extend(first);
    wire.extend(format!("\r\n--{boundary}\r\n{second}\r\n--{boundary}--\r\n").as_bytes());
    wire
}

fn armor(text: String) -> String {
    text.replace("\r\n", "\n").replace('\n', "\r\n")
}

pub fn protect(config: &Value, draft: &Value, ring: &Value) -> Result<Vec<u8>> {
    let mode = val(draft, "/mailProtection");
    if !matches!(config["provider"].as_str(), Some("imap" | "outlook"))
        || !OPTIONS[1..].contains(&mode.as_str())
        || draft["rawMime"].is_string()
    {
        return Err(i18n::tr(RIGHTS_UNAVAILABLE).into());
    }
    let from = draft["deliveryFrom"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or(config["email"].as_str())
        .ok_or(INVALID)?
        .to_ascii_lowercase();
    let encrypt = mode.ends_with("encrypt");
    let pgp = mode.starts_with("pgp");
    let mut addresses = recipients(draft)?;
    if encrypt {
        addresses.insert(from.clone());
    } else {
        addresses.clear();
    }
    let mut wire = mime::build_for_protection(
        &delivery::identity(config, draft),
        &from,
        draft,
        config["provider"] == "outlook",
    )?;
    // mail-builder writes the MIME entity immediately after MIME-Version.
    let marker = b"\r\nMIME-Version: 1.0\r\n";
    let start = wire
        .windows(marker.len())
        .position(|w| w == marker)
        .ok_or(INVALID)?
        + marker.len();
    let body = wire.split_off(start);
    let sender_error = i18n::tr1(
        "Check the signing certificate or private key for {}.",
        &crate::bidi::safe_address(&from),
    );
    let protected = if pgp {
        let keys = covered(&addresses, |email| {
            let key = pgp_public(ring, email)?;
            proton::send::encrypt_key(&key)?;
            Ok(key)
        })?;
        let sender = pgp_secret(ring, &from).map_err(|_| sender_error.clone())?;
        if !proton::keys::primary(
            &sender.to_public_key(),
            chrono::Utc::now().timestamp() as u32,
            true,
        ) {
            return Err(sender_error.into());
        }
        let mut rng = UnwrapErr(SysRng);
        let sig = DetachedSignature::sign_binary_data(
            &mut rng,
            &sender.primary_key,
            &Password::empty(),
            HashAlgorithm::Sha256,
            body.as_slice(),
        )
        .map_err(|_| sender_error.clone())?
        .to_armored_string(Default::default())?;
        let signed = multipart(
            "signed",
            "application/pgp-signature",
            &body,
            &format!(
                "Content-Type: application/pgp-signature\r\n\r\n{}",
                armor(sig)
            ),
        );
        if !encrypt {
            signed
        } else {
            let mut builder = MessageBuilder::from_bytes("", signed)
                .seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
            for key in &keys {
                builder.encrypt_to_key_anonymous(&mut rng, proton::send::encrypt_key(key)?)?;
            }
            let payload = armor(builder.to_armored_string(&mut rng, Default::default())?);
            multipart(
                "encrypted",
                "application/pgp-encrypted",
                b"Content-Type: application/pgp-encrypted\r\n\r\nVersion: 1",
                &format!("Content-Type: application/octet-stream\r\n\r\n{payload}"),
            )
        }
    } else {
        let certs = covered(&addresses, |email| smime::certificate(ring, email, false))?;
        if encrypt && !val(draft, "/bcc").trim().is_empty() {
            return Err(i18n::tr(
                "S/MIME would reveal blind recipients. Send separate encrypted messages.",
            )
            .into());
        }
        let cert = smime::certificate(ring, &from, true).map_err(|_| sender_error.clone())?;
        let key = smime::private(ring, &from, &cert).map_err(|_| sender_error.clone())?;
        let sig = smime::sign(&cert, &key, &body).map_err(|_| sender_error.clone())?;
        let signed = multipart(
            "signed",
            "application/pkcs7-signature",
            &body,
            &format!(
                "Content-Type: application/pkcs7-signature; name=\"smime.p7s\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",
                encoded(&sig)
            ),
        );
        if !encrypt {
            signed
        } else {
            let data = smime::encrypt(&certs, &signed)?;
            format!("Content-Type: application/pkcs7-mime; smime-type=authEnveloped-data; name=\"smime.p7m\"\r\nContent-Transfer-Encoding: base64\r\n\r\n{}",encoded(&data)).into_bytes()
        }
    };
    tracing::info!(
        pgp,
        encrypt,
        coverage = addresses.len(),
        "Prepared protected MIME"
    );
    wire.extend(protected);
    Ok(wire)
}

pub struct Opened {
    pub verified: bool,
    pub encrypted: bool,
    pub text: String,
}

fn is_cms(p: &mail_parser::MessagePart<'_>) -> bool {
    p.is_content_type("application", "pkcs7-mime")
        || p.is_content_type("application", "x-pkcs7-mime")
}

pub fn inspect(raw: &[u8], own: &str, ring: &Value) -> Option<(String, String)> {
    let parsed = MessageParser::default().parse(mime::within(raw))?;
    let p = parsed.root_part();
    if !is_cms(p)
        && !p.is_content_type("multipart", "signed")
        && !p.is_content_type("multipart", "encrypted")
    {
        return None;
    }
    Some(match open(raw, &own.to_ascii_lowercase(), ring) {
        Ok(opened) => {
            tracing::info!(
                verified = opened.verified,
                encrypted = opened.encrypted,
                "Opened protected message"
            );
            let note = match (opened.encrypted, opened.verified) {
                (true, true) => "Decrypted. Signature verified with the saved key.",
                (true, false) => "Decrypted. The sender is unverified.",
                _ => "Signature verified with the saved key.",
            };
            (i18n::tr(note).to_owned(), opened.text)
        }
        Err(_) => {
            tracing::warn!("Could not open protected MIME");
            (i18n::tr("Cannot decrypt or verify this message. Check the saved keys and the message format.").into(), String::new())
        }
    })
}

fn open(raw: &[u8], own: &str, ring: &Value) -> Result<Opened> {
    let parse = |bytes: &[u8]| {
        if bytes.len() <= mime::MAX_MESSAGE_BYTES && mime::within(bytes).len() == bytes.len() {
            Ok(())
        } else {
            Err(INVALID)
        }
    };
    parse(raw)?;
    let outer = MessageParser::default().parse(raw).ok_or(INVALID)?;
    let sender = outer
        .from()
        .and_then(|a| a.as_list())
        .filter(|list| list.len() == 1)
        .and_then(|list| list[0].address())
        .ok_or(INVALID)?
        .to_ascii_lowercase();
    if outer.header_values("From").count() != 1 {
        return Err(INVALID.into());
    }
    let mut bytes = raw.to_vec();
    let mut encrypted = false;
    let mut verified = false;
    for _ in 0..2 {
        parse(&bytes)?;
        let msg = MessageParser::default().parse(&bytes).ok_or(INVALID)?;
        let root = msg.root_part();
        if is_cms(root) {
            let data = root.contents();
            if smime::opaque_signed(data) {
                let cert = smime::certificate(ring, &sender, true)?;
                bytes = smime::verify(&cert, data, None)?;
                verified = true;
                break;
            }
            if encrypted {
                return Err(INVALID.into());
            }
            let cert = smime::certificate(ring, own, false)?;
            bytes = smime::decrypt(&cert, &smime::private(ring, own, &cert)?, data)?;
            encrypted = true;
        } else if root.is_content_type("multipart", "signed")
            || root.is_content_type("multipart", "encrypted")
        {
            let [a, b] = root.sub_parts().ok_or(INVALID)? else {
                return Err(INVALID.into());
            };
            let first = msg.part(*a).ok_or(INVALID)?;
            let second = msg.part(*b).ok_or(INVALID)?;
            if root.is_content_type("multipart", "signed") {
                let boundary = root
                    .content_type()
                    .and_then(|ct| ct.attribute("boundary"))
                    .ok_or(INVALID)?;
                let before = bytes
                    .get(first.raw_header_offset() as usize..second.raw_header_offset() as usize)
                    .ok_or(INVALID)?;
                let body = before
                    .strip_suffix(format!("\r\n--{boundary}\r\n").as_bytes())
                    .ok_or(INVALID)?;
                if second.is_content_type("application", "pgp-signature") {
                    let sig =
                        DetachedSignature::from_string(std::str::from_utf8(second.contents())?)?.0;
                    if !proton::keys::detached(&[pgp_public(ring, &sender)?], &sig, body) {
                        return Err(INVALID.into());
                    }
                } else if second.is_content_type("application", "pkcs7-signature")
                    || second.is_content_type("application", "x-pkcs7-signature")
                {
                    smime::verify(
                        &smime::certificate(ring, &sender, true)?,
                        second.contents(),
                        Some(body),
                    )?;
                } else {
                    return Err(INVALID.into());
                }
                bytes = body.to_vec();
                verified = true;
                break;
            }
            if encrypted
                || !first.is_content_type("application", "pgp-encrypted")
                || !second.is_content_type("application", "octet-stream")
                || first.contents().trim_ascii() != b"Version: 1"
            {
                return Err(INVALID.into());
            }
            let secret = pgp_secret(ring, own)?;
            let msg = Message::from_string(std::str::from_utf8(second.contents())?)?.0;
            let mut decoded = vec![];
            proton::keys::decrypt(msg, &[secret])?
                .take(mime::MAX_MESSAGE_BYTES as u64 + 1)
                .read_to_end(&mut decoded)?;
            parse(&decoded)?;
            bytes = decoded;
            encrypted = true;
        } else {
            break;
        }
    }
    if !encrypted && !verified {
        return Err(INVALID.into());
    }
    let mail = mime::read(&bytes, chrono::Utc::now().fixed_offset());
    Ok(Opened {
        verified,
        encrypted,
        text: val(&mail, "/body/content"),
    })
}
