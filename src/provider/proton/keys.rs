use super::*;
use pgp::{
    composed::VerificationResult,
    composed::{Deserializable, DetachedSignature, Message, SignedPublicKey, SignedSecretKey},
    packet::{Signature, SignatureType},
    types::{KeyDetails, Password, SecretParams},
};
use std::io::Read;

pub(super) struct Keys {
    pub address_id: String,
    pub display_name: String,
    pub email: String,
    pub all_emails: Vec<String>,
    pub addresses: Vec<SignedSecretKey>,
}
// rPGP's plain secret parameters and Password implement ZeroizeOnDrop.
// Keep the unlocked packets local to a single provider operation.
fn unlock_one(k: &Value, pass: &[u8]) -> Result<SignedSecretKey> {
    let mut secret = SignedSecretKey::from_string(&required(k, "/PrivateKey")?)?.0;
    if !matches!(
        secret.primary_key.secret_params(),
        SecretParams::Encrypted(_)
    ) || secret
        .secret_subkeys
        .iter()
        .any(|s| !matches!(s.key.secret_params(), SecretParams::Encrypted(_)))
    {
        return Err("Refusing unprotected Proton key material.".into());
    }
    secret.verify_bindings()?;
    let pw = Password::from(pass);
    secret.primary_key.remove_password(&pw)?;
    for sub in &mut secret.secret_subkeys {
        sub.key.remove_password(&pw)?;
    }
    Ok(secret)
}
pub(super) const UNAUTHENTICATED: &str = "Unauthenticated Proton message refused.";
#[derive(Debug)]
struct Unauthenticated;
impl std::fmt::Display for Unauthenticated {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(UNAUTHENTICATED)
    }
}
impl std::error::Error for Unauthenticated {}

fn ensure_authenticated(msg: &Message<'_>) -> Result<()> {
    match msg {
        Message::Encrypted {
            edata: pgp::composed::Edata::SymEncryptedProtectedData { .. },
            ..
        } => Ok(()),
        _ => Err(Unauthenticated.into()),
    }
}
pub(crate) fn decrypt<'a>(msg: Message<'a>, keys: &[SignedSecretKey]) -> Result<Message<'a>> {
    ensure_authenticated(&msg)?;
    let mut msg = msg.decrypt_with_keys(vec![&Password::empty()], keys.iter().collect())?;
    for _ in 0..8 {
        if matches!(msg, Message::Encrypted { .. }) {
            return Err(Unauthenticated.into());
        }
        if msg.literal_data_header()?.is_some() {
            return Ok(msg);
        }
        msg = msg.decompress()?;
    }
    if msg.literal_data_header()?.is_none() {
        return Err("Too many compression layers.".into());
    }
    Ok(msg)
}
fn live(sig: &Signature, created: u32, at: u32) -> bool {
    let Some(start) = sig.created().map(|t| t.as_secs()) else {
        return false;
    };
    created <= at
        && start <= at
        && sig
            .key_expiration_time()
            .and_then(|t| t.as_secs())
            .is_none_or(|ttl| at - created < ttl)
        && sig
            .signature_expiration_time()
            .and_then(|t| t.as_secs())
            .is_none_or(|ttl| at - start < ttl)
}
pub(crate) fn primary(key: &SignedPublicKey, at: u32, sign: bool) -> bool {
    key.details.revocation_signatures.is_empty()
        && key
            .details
            .direct_signatures
            .iter()
            .chain(key.details.users.iter().flat_map(|u| &u.signatures))
            .filter(|s| s.created().is_some_and(|t| t.as_secs() <= at))
            .max_by_key(|s| s.created())
            .is_some_and(|sig| {
                live(sig, key.primary_key.created_at().as_secs(), at)
                    && (!sign || sig.key_flags().sign())
            })
}
fn valid_signer(key: &SignedPublicKey, index: Option<usize>, sig: &Signature) -> bool {
    let Some(at) = sig.created().map(|t| t.as_secs()) else {
        return false;
    };
    let now = chrono::Utc::now().timestamp() as u32;
    if at > now
        || !primary(key, at, index.is_none())
        || sig
            .signature_expiration_time()
            .and_then(|t| t.as_secs())
            .is_some_and(|ttl| now - at >= ttl)
    {
        return false;
    }
    let Some(i) = index else { return true };
    let sub = &key.public_subkeys[i];
    sub.signatures
        .iter()
        .all(|s| s.typ() == Some(SignatureType::SubkeyBinding))
        && sub
            .signatures
            .iter()
            .filter(|s| s.created().is_some_and(|t| t.as_secs() <= at))
            .max_by_key(|s| s.created())
            .is_some_and(|s| s.key_flags().sign() && live(s, sub.key.created_at().as_secs(), at))
}
fn verify(
    keys: &[SignedPublicKey],
    mut check: impl FnMut(&dyn pgp::types::VerifyingKey) -> Option<Signature>,
) -> bool {
    keys.iter().any(|key| {
        check(&key.primary_key).is_some_and(|sig| valid_signer(key, None, &sig))
            || key
                .public_subkeys
                .iter()
                .enumerate()
                .any(|(i, sub)| check(&sub.key).is_some_and(|sig| valid_signer(key, Some(i), &sig)))
    })
}
pub(crate) fn detached(keys: &[SignedPublicKey], sig: &DetachedSignature, bytes: &[u8]) -> bool {
    keys.iter().any(|key| {
        (valid_signer(key, None, &sig.signature) && sig.verify(&key.primary_key, bytes).is_ok())
            || key.public_subkeys.iter().enumerate().any(|(i, sub)| {
                valid_signer(key, Some(i), &sig.signature) && sig.verify(&sub.key, bytes).is_ok()
            })
    })
}
fn read(msg: &mut Message<'_>) -> Result<Zeroizing<Vec<u8>>> {
    let mut bytes = Zeroizing::new(vec![]);
    msg.take(64 * 1024 * 1024 + 1).read_to_end(&mut bytes)?;
    if bytes.len() > 64 * 1024 * 1024 {
        return Err("Proton message too large.".into());
    }
    Ok(bytes)
}
impl Client {
    pub(super) fn unlock(&self, users: &Value) -> Result<Keys> {
        self.unlock_as(users, "")
    }
    /// As `unlock`, with `from` as the address to send from when it is one
    /// of the account's own that may send; empty takes the first that may.
    pub(super) fn unlock_as(&self, users: &Value, from: &str) -> Result<Keys> {
        let pass = if self.auth.borrow()["legacyKey"] == true {
            match &self.legacy_pass {
                Some(pass) => pass.clone(),
                None => self.prompt("legacy", "")?,
            }
        } else {
            Zeroizing::new(required(&self.auth.borrow(), "/keyPass")?)
        };
        let mut user_keys = vec![];
        for key in list(&users["User"], "Keys")? {
            let auth = self.auth.borrow();
            let password = auth["keyPasses"][val(key, "/ID")].as_str().unwrap_or(&pass);
            match unlock_one(key, password.as_bytes()) {
                Ok(key) => user_keys.push(key),
                Err(_) if yes(&key["Primary"]) => {
                    return Err("Cannot unlock Proton keys. Check your mailbox password.".into())
                }
                Err(_) => {}
            }
        }
        if user_keys.is_empty() {
            return Err("Missing Proton user key.".into());
        }
        let all = self.get("/core/v4/addresses")?;
        let mut keys = Keys {
            email: String::new(),
            address_id: String::new(),
            display_name: String::new(),
            all_emails: vec![],
            addresses: vec![],
        };
        let mut addresses = list(&all, "Addresses")?.iter().collect::<Vec<_>>();
        addresses.sort_by_key(|a| a["Order"].as_u64().unwrap_or(u64::MAX));
        for address in addresses {
            let addr_email = val(address, "/Email");
            if address["Status"] == 1
                && !addr_email.is_empty()
                && crate::avatar::address_photo_eligible(&addr_email)
            {
                if let Some(norm) = crate::junk::normalize_address(&addr_email) {
                    if !keys.all_emails.contains(&norm) {
                        keys.all_emails.push(norm);
                    }
                }
            }
            for k in list(address, "Keys")? {
                let result = (|| -> Result<SignedSecretKey> {
                    if val(k, "/Token").is_empty() {
                        return unlock_one(k, pass.as_bytes());
                    }
                    let token = required(k, "/Token")?;
                    let mut msg = decrypt(Message::from_string(&token)?.0, &user_keys)?;
                    let bytes = read(&mut msg)?;
                    let sig = DetachedSignature::from_string(&required(k, "/Signature")?)?.0;
                    if !user_keys
                        .iter()
                        .any(|key| detached(&[key.to_public_key()], &sig, &bytes))
                    {
                        return Err("Invalid Proton address key signature.".into());
                    }
                    unlock_one(k, &bytes)
                })();
                if let Ok(secret) = result {
                    if keys.email.is_empty()
                        && (from.is_empty() || addr_email.eq_ignore_ascii_case(from))
                        && yes(&k["Primary"])
                        && yes(&k["Active"])
                        && address["Status"] == 1
                        && yes(&address["Send"])
                        && primary(
                            &secret.to_public_key(),
                            chrono::Utc::now().timestamp() as u32,
                            true,
                        )
                    {
                        keys.address_id = required(address, "/ID")?;
                        keys.display_name = val(address, "/DisplayName");
                        keys.email = required(address, "/Email")?;
                        keys.addresses.insert(0, secret);
                    } else {
                        keys.addresses.push(secret)
                    }
                }
            }
        }
        if keys.email.is_empty() && !from.is_empty() {
            return Err(super::super::smtp::Permanent(
                crate::i18n::tr("Choose an authorized From address.").into(),
            )
            .into());
        }
        if keys.email.is_empty() {
            return Err("Cannot unlock a primary Proton address key.".into());
        }
        Ok(keys)
    }
    pub(super) fn lookup(&self, email: &str, encrypt: bool) -> Result<(u64, Vec<SignedPublicKey>)> {
        let result = self.get(&format!("/core/v4/keys?Email={}", quote(email)))?;
        let kind = result["RecipientType"]
            .as_u64()
            .ok_or("Missing Proton recipient type.")?;
        let mut keys = vec![];
        for k in list(&result, "Keys")? {
            let mask = if encrypt { 3 } else { 1 };
            if k["Flags"].as_u64().unwrap_or(0) & mask != mask {
                continue;
            }
            let Ok((key, _)) = SignedPublicKey::from_string(&val(k, "/PublicKey")) else {
                continue;
            };
            if key.verify_bindings().is_err() {
                continue;
            }
            if !encrypt || send::encrypt_key(&key).is_ok() {
                keys.push(key);
            }
        }
        if encrypt && keys.is_empty() && (kind != 2 || !list(&result, "Keys")?.is_empty()) {
            return Err(super::super::smtp::Permanent(
                "No trusted active recipient key. Sending stopped.".into(),
            )
            .into());
        }
        Ok((kind, keys))
    }
    fn file_bytes(&self, file: &Value, keys: &Keys, total: &mut usize, preview_budget: Option<usize>) -> Result<Option<Zeroizing<Vec<u8>>>> {
        let path = format!("/mail/v4/attachments/{}", quote(&required(file, "/ID")?));
        let (status, data) = self.raw("GET", &path, "application/octet-stream", &[])?;
        if status != 200 {
            return Err(crate::i18n::tr("Could not download Proton attachment.").into());
        }
        if preview_budget.is_some_and(|budget| data.len() > budget) { return Ok(None); }
        let mut packet = B64.decode(required(file, "/KeyPackets")?)?;
        packet.extend(data);
        let mut msg = decrypt(Message::from_bytes(&packet[..])?, &keys.addresses)?;
        let bytes = if let Some(limit) = preview_budget {
            let mut bytes = Zeroizing::new(Vec::new());
            msg.take(limit as u64 + 1).read_to_end(&mut bytes)?;
            if bytes.len() > limit { return Ok(None); }
            bytes
        } else {
            read(&mut msg)?
        };
        *total += bytes.len();
        if *total > 64 * 1024 * 1024 {
            return Err(crate::i18n::tr("Attachments too large.").into());
        }
        Ok(Some(bytes))
    }

    fn files(&self, m: &Value, keys: &Keys) -> Result<Value> {
        let mut out = vec![];
        let mut total = 0;
        let mut verification = vec![];
        let mut sender_keys = None;
        for file in list(m, "Attachments")? {
            let bytes = self.file_bytes(file, keys, &mut total, None)?.ok_or(crate::i18n::tr("Attachments too large."))?;
            let mut status = "Unsigned";
            if ["EncSignature", "Signature"]
                .iter()
                .any(|field| !val(file, &format!("/{field}")).is_empty())
            {
                let public = sender_keys.get_or_insert_with(|| {
                    self.lookup(&val(m, "/Sender/Address"), false)
                        .map(|(_, keys)| keys)
                        .unwrap_or_default()
                });
                let signature = attachment_signature(file, &keys.addresses);
                status = if public.is_empty() {
                    "Signature could not be verified"
                } else if signature.is_ok_and(|s| detached(public, &s, &bytes)) {
                    "Signature verified"
                } else {
                    "Invalid signature"
                };
                verification.push(format!(
                    "{} — {}.",
                    crate::attachments::safe_name(&val(file, "/Name")),
                    crate::i18n::tr_str(status)
                ));
            }
            let cid = file["Headers"].as_object().and_then(|h| {
                h.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-id"))
                    .map(|(_, v)| v)
            });
            out.push(json!({"protonSignature":status,"name":file["Name"],"contentType":file["MIMEType"],"contentBytes":B64.encode(&*bytes),"size":bytes.len(),"isInline":file["Disposition"]=="inline","contentId":cid}));
        }
        Ok(json!({"attachments":out,"verification":verification}))
    }

    // Proton may return an intact encrypted MIME entity, or separate encrypted
    // body and file packets. Keep the decrypted entity inside its envelope.
    pub(super) fn source(&self, users: &Value, id: &str, export: bool) -> Result<Option<Vec<u8>>> {
        use mail_builder::mime::MimePart;
        let response = self.get(&format!("/mail/v4/messages/{}", quote(id)))?;
        let m = &response["Message"];
        if !export && m["Size"].as_u64().is_some_and(|n| n > super::super::SOURCE_LIMIT as u64) {
            return Ok(None);
        }
        let keys = self.unlock(users)?;
        let armored = m["Body"].as_str().ok_or(crate::i18n::tr("Missing encrypted body."))?;
        let mut msg = decrypt(Message::from_string(armored)?.0, &keys.addresses)?;
        let bytes = read(&mut msg)?;
        if !export && bytes.len() > super::super::SOURCE_LIMIT { return Ok(None); }
        let kind = val(m, "/MIMEType").to_ascii_lowercase();
        let mut out = Vec::new();
        // Keep trace, identity and authentication headers, excluding the
        // encrypted envelope's MIME framing (including continuation lines).
        let mut content_type = String::new();
        let mut reading_type = false;
        let mut skip = false;
        for line in m["Header"].as_str().unwrap_or_default().lines() {
            if line.is_empty() { break; }
            if !line.starts_with([' ', '\t']) {
                let (name, value) = line.split_once(':').unwrap_or_default();
                let name = name.trim().to_ascii_lowercase();
                reading_type = name == "content-type";
                if reading_type { content_type = value.to_owned(); }
                skip = matches!(name.as_str(), "content-type" | "content-transfer-encoding" | "content-length");
            } else if reading_type {
                content_type.push_str(line);
            }
            if !skip {
                out.extend_from_slice(line.as_bytes());
                out.extend_from_slice(b"\r\n");
            }
        }
        // Decrypted headers belong to the inner entity. Never let them
        // replace the envelope identity or append fabricated transport hops.
        if kind.starts_with("multipart/") || kind == "message/rfc822" {
            let inner = if kind == "message/rfc822" {
                MimePart::new("message/rfc822", bytes.as_slice())
                    .header("Content-Transfer-Encoding", mail_builder::headers::raw::Raw::new("binary"))
            } else {
                MimePart::raw(bytes.as_slice())
            };
            MimePart::new("multipart/mixed", vec![inner]).write_part(&mut out);
            return Ok(Some(out));
        }
        let kind = if kind == "text/html" { "text/html" } else { "text/plain" };
        let charset = content_type.split(';').skip(1).find_map(|param| {
            let (key, value) = param.split_once('=')?;
            let value = value.trim().trim_matches('"');
            (key.trim().eq_ignore_ascii_case("charset") && !value.is_empty() && value.len() <= 64
                && value.bytes().all(|c| c.is_ascii_alphanumeric() || b"-._".contains(&c))).then_some(value)
        });
        let body = match (charset, std::str::from_utf8(&bytes)) {
            (None, Ok(text)) => MimePart::new(kind, text),
            _ => MimePart::new(mail_builder::headers::content_type::ContentType::new(kind)
                .attribute("charset",charset.unwrap_or("iso-8859-1")), bytes.as_slice()),
        };
        if m["Attachments"].as_array().is_some_and(|files| !files.is_empty()) {
            let mut decrypted = Vec::new();
            // Keep raw decrypted packets for MIME encoding. Going through
            // files() would retain a second base64 copy of every attachment.
            let mut total = 0;
            for file in list(m, "Attachments")? {
                let name = crate::attachments::safe_name(&val(file, "/Name"));
                let kind = crate::attachments::content_type_or(file["MIMEType"].as_str().unwrap_or(""), &name);
                let remaining = super::super::SOURCE_LIMIT.saturating_sub(total + bytes.len());
                if !export && file["Size"].as_u64().is_some_and(|n| n > remaining as u64) {
                    return Ok(None);
                }
                let Some(data) = self.file_bytes(file, &keys, &mut total, (!export).then_some(remaining))? else { return Ok(None); };
                decrypted.push((file, kind.to_owned(), name, data));
            }
            // Borrow the Zeroizing buffers until the encoder has finished.
            let mut parts = vec![body];
            for (file, kind, name, data) in &decrypted {
                let mut part = MimePart::new(kind.as_str(), data.as_slice()).attachment(name.as_str());
                let cid = file["Headers"].as_object().and_then(|h| h.iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case("content-id")).map(|(_, v)| v));
                let metadata = json!({"contentId":cid,"isInline":file["Disposition"]=="inline"});
                if let Some(cid) = crate::pictures::inline_id(&metadata) { part = part.cid(cid.to_owned()); }
                parts.push(part);
            }
            MimePart::new("multipart/mixed", parts).write_part(&mut out);
        } else {
            body.write_part(&mut out);
        }
        Ok(Some(out))
    }

    pub(super) fn fetch(&self, users: &Value, id: &str, files: bool) -> Result<Value> {
        let keys = self.unlock(users)?;
        let res = self.get(&format!("/mail/v4/messages/{}", quote(id)))?;
        let m = &res["Message"];
        if files {
            return self.files(m, &keys);
        }
        let armored = required(m, "/Body")?;
        let parsed_msg = Message::from_string(&armored)?.0;
        let mut msg = match decrypt(parsed_msg, &keys.addresses) {
            Ok(msg) => msg,
            Err(e) if e.is::<Unauthenticated>() => {
                // Cache the refusal on the message record so Bareed shows the
                // translated reason without fetching the message in a loop or
                // blocking other messages in the same mailbox or thread.
                let mut patch = json!({
                    "protonRefused": UNAUTHENTICATED,
                    "protonSignature": "Unsigned",
                    "body": {"contentType": "text", "content": ""},
                    "html": "",
                    "pictureHtml": "",
                    "attachments": [],
                    "hasAttachments": false,
                });
                apply_proton_headers(m, &mut patch);
                return Ok(patch);
            }
            Err(e) => return Err(e),
        };
        let bytes = read(&mut msg)?;
        let status = if msg.is_signed() {
            match self.lookup(&required(m, "/Sender/Address")?, false) {
                Ok((_, keys)) if !keys.is_empty() => {
                    if verify(&keys, |key| {
                        match msg.verify_nested(&[key]).ok()?.pop()? {
                            VerificationResult::Valid(sig) => Some(sig),
                            _ => None,
                        }
                    }) {
                        "Signature verified"
                    } else {
                        "Invalid signature"
                    }
                }
                _ => "Signature could not be verified",
            }
        } else {
            "Unsigned"
        };
        let kind = val(m, "/MIMEType").to_ascii_lowercase();
        if kind.starts_with("multipart/") || kind == "message/rfc822" {
            return self.mime_body(m, &bytes, status);
        }
        let body = String::from_utf8_lossy(&bytes);
        let mut patch =
            json!({"protonSignature":status,"body":{"contentType":"text","content":body}});
        if kind == "text/html" {
            let (html, pictures) = mime::stored_html(&body);
            patch["html"] = json!(html);
            patch["pictureHtml"] = json!(pictures);
            patch["body"]["content"] = json!(mime::shown_text(&val(&patch, "/html"), &val(&patch, "/pictureHtml")));
        }
        apply_proton_headers(m, &mut patch);
        Ok(patch)
    }

    fn mime_body(&self, m: &Value, raw: &[u8], outer: &str) -> Result<Value> {
        use mail_parser::{MessageParser, MimeHeaders, PartType};
        let whole = raw;
        let raw = mime::within(whole);
        let parsed = MessageParser::default()
            .parse(raw)
            .ok_or("Malformed Proton MIME body.")?;
        let mut status = outer;
        let root = parsed.root_part();
        if root.is_content_type("multipart", "signed") {
            status = "Signature could not be verified";
            if let PartType::Multipart(parts) = &root.body {
                if let [first, last] = parts.as_slice() {
                    let part = &parsed.parts[*first as usize];
                    let signed = raw
                        .get(part.offset_header as usize..part.offset_end as usize)
                        .ok_or("Invalid signed MIME part.")?;
                    let signature = &parsed.parts[*last as usize];
                    if signature.is_content_type("application", "pgp-signature") {
                        if let Ok((_, keys)) = self.lookup(&required(m, "/Sender/Address")?, false)
                        {
                            if !keys.is_empty() {
                                let bytes = signature.contents();
                                let sig = if bytes.trim_ascii_start().starts_with(b"-----BEGIN") {
                                    DetachedSignature::from_string(&String::from_utf8_lossy(
                                        bytes.trim_ascii_start(),
                                    ))
                                    .map(|(s, _)| s)
                                } else {
                                    DetachedSignature::from_bytes(bytes)
                                };
                                status = if sig.is_ok_and(|sig| detached(&keys, &sig, signed)) {
                                    "Signature verified"
                                } else {
                                    "Invalid signature"
                                };
                            }
                        }
                    }
                }
            }
        }
        let mut patch = mime::read(whole, chrono::Utc::now().fixed_offset());
        patch["protonSignature"] = json!(status);
        if let Some(files) = patch["attachments"].as_array_mut() {
            files.retain(|f| f["contentType"] != "application/pgp-signature");
            for file in files.iter_mut() {
                file["protonSignature"] = json!(status)
            }
            crate::attachments::ensure_ids(files);
            patch["hasAttachments"] = json!(!files.is_empty());
        }
        // Always discard policy evidence from the inner decrypted MIME and extract
        // only from the outer transport `Header` (which preserves wire order).
        apply_proton_headers(m, &mut patch);
        Ok(patch)
    }
}

fn apply_proton_headers(m: &Value, patch: &mut Value) {
    if let Some(obj) = patch.as_object_mut() {
        for field in [
            "authHeaders",
            "authResults",
            "spamFlag",
            "exchangeScl",
            "pathHints",
            "policyEvidenceVersion",
        ]
        .into_iter()
        .chain(crate::rules::LOOP_HEADER_FIELDS)
        {
            obj.remove(field);
        }
    }
    let mut pairs: Vec<(String, String)> = Vec::new();
    // Only raw RFC 5322 `Header` preserves top-to-bottom wire order and the
    // external-Received boundary. Unordered `ParsedHeaders` maps are treated as missing.
    if let Some(raw_header) = m["Header"].as_str().filter(|s| !s.trim().is_empty()) {
        pairs = mime::header_lines(raw_header.as_bytes());
    }
    crate::pictures::apply_policy_headers(
        patch,
        pairs.iter().map(|(n, v)| (n.as_str(), v.as_str())),
    );
    if !pairs.is_empty() {
        crate::rules::apply_loop_headers(
            patch,
            pairs.iter().map(|(n, v)| (n.as_str(), v.as_str())),
        );
    }
}

fn attachment_signature(file: &Value, addresses: &[SignedSecretKey]) -> Result<DetachedSignature> {
    let encrypted = val(file, "/EncSignature");
    if !encrypted.is_empty() {
        let encrypted = encrypted.trim();
        let mut signed = if encrypted.starts_with("-----BEGIN") {
            decrypt(Message::from_string(encrypted)?.0, addresses)?
        } else {
            decrypt(
                Message::from_bytes(std::io::Cursor::new(B64.decode(encrypted)?))?,
                addresses,
            )?
        };
        let clear = read(&mut signed)?;
        // Binary signatures start with a packet tag (high bit set), so only armour can have leading space.
        let armored = clear.trim_ascii();
        return if armored.starts_with(b"-----BEGIN") {
            Ok(DetachedSignature::from_string(std::str::from_utf8(armored)?)?.0)
        } else {
            Ok(DetachedSignature::from_bytes(&clear[..])?)
        };
    }
    let sig = required(file, "/Signature")?;
    let sig = sig.trim();
    if sig.starts_with("-----BEGIN") {
        Ok(DetachedSignature::from_string(sig)?.0)
    } else {
        Ok(DetachedSignature::from_bytes(&B64.decode(sig)?[..])?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use pgp::{
        composed::MessageBuilder,
        crypto::{hash::HashAlgorithm, sym::SymmetricKeyAlgorithm},
        ser::Serialize,
    };
    use rand::{rand_core::UnwrapErr, rngs::SysRng};
    #[test]
    fn refuse_unauthenticated_sed_and_accept_seipd() {
        use pgp::packet::{Packet, PacketParser, PublicKeyEncryptedSessionKey};
        let mut rng = UnwrapErr(SysRng);
        let secret = super::super::tests::test_key("test");
        let unlocked = unlock_one(
            &json!({"PrivateKey": secret.to_armored_string(Default::default()).unwrap()}),
            b"test",
        )
        .unwrap();
        let public = unlocked.to_public_key();

        // 1. SEIPD v1 message (integrity-protected) decrypts cleanly.
        let mut seipd = MessageBuilder::from_bytes("", b"integrity ok".to_vec())
            .seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
        seipd
            .encrypt_to_key(&mut rng, &public.public_subkeys[0].key)
            .unwrap();
        let seipd_bytes = seipd.to_vec(&mut rng).unwrap();
        let mut dec = decrypt(
            Message::from_bytes(&seipd_bytes[..]).unwrap(),
            std::slice::from_ref(&unlocked),
        )
        .unwrap();
        assert_eq!(&*read(&mut dec).unwrap(), b"integrity ok");

        // 2. Legacy SymEncryptedData (packet tag 9, no MDC/integrity protection) is refused.
        let pkesk_bytes = PacketParser::new(&seipd_bytes[..])
            .next()
            .unwrap()
            .unwrap()
            .to_bytes()
            .unwrap();
        assert!(matches!(
            PacketParser::new(&pkesk_bytes[..]).next().unwrap().unwrap(),
            Packet::PublicKeyEncryptedSessionKey(PublicKeyEncryptedSessionKey::V3 { .. })
                | Packet::PublicKeyEncryptedSessionKey(PublicKeyEncryptedSessionKey::V6 { .. })
        ));
        let mut sed_bytes = pkesk_bytes;
        // New-format packet header for tag 9 (SymEncryptedData): 0xC0 | 9 = 0xC9, length = 32.
        sed_bytes.push(0xC9);
        sed_bytes.push(32);
        sed_bytes.extend_from_slice(&[0x55; 32]);
        let parsed = Message::from_bytes(&sed_bytes[..]).unwrap();
        assert!(matches!(
            parsed,
            Message::Encrypted {
                edata: pgp::composed::Edata::SymEncryptedData { .. },
                ..
            }
        ));
        let err = decrypt(parsed, std::slice::from_ref(&unlocked)).unwrap_err();
        assert_eq!(err.to_string(), "Unauthenticated Proton message refused.");
    }

    #[test]
    fn refuse_plain_packets_and_verify_encrypted_file_signature() {
        let mut rng = UnwrapErr(SysRng);
        let secret = super::super::tests::test_key("test");
        let pw = Password::from("test");
        let mut plain = secret.clone();
        plain.primary_key.remove_password(&pw).unwrap();
        let unlock = |s: &SignedSecretKey| {
            unlock_one(
                &json!({"PrivateKey":s.to_armored_string(Default::default()).unwrap()}),
                b"test",
            )
        };
        assert!(unlock(&plain).is_err());
        let mut mixed = secret.clone();
        mixed.secret_subkeys[0].key.remove_password(&pw).unwrap();
        assert!(unlock(&mixed).is_err());
        let key = unlock(&secret).unwrap();
        let public = key.to_public_key();
        let sig = DetachedSignature::sign_binary_data(
            &mut rng,
            &key.primary_key,
            &Password::empty(),
            HashAlgorithm::Sha256,
            &b"attachment"[..],
        )
        .unwrap();
        let mut msg = MessageBuilder::from_bytes("", sig.to_bytes().unwrap())
            .seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
        msg.encrypt_to_key(&mut rng, &public.public_subkeys[0].key)
            .unwrap();
        let file =
            json!({"EncSignature":msg.to_armored_string(&mut rng, Default::default()).unwrap()});
        let parsed = attachment_signature(&file, &[key]).unwrap();
        assert!(detached(
            std::slice::from_ref(&public),
            &parsed,
            b"attachment"
        ));
        assert!(!detached(
            std::slice::from_ref(&public),
            &parsed,
            b"tampered"
        ));
        assert!(!valid_signer(&public, Some(0), &sig.signature));
        let mut revoked = public;
        revoked
            .details
            .revocation_signatures
            .push(sig.signature.clone());
        assert!(!detached(&[revoked], &parsed, b"attachment"));
    }

    #[test]
    fn expired_and_revoked_signing_subkeys_are_rejected() {
        use pgp::{
            composed::{KeyType, SecretKeyParamsBuilder, SubkeyParamsBuilder},
            packet::{Subpacket, SubpacketData},
            types::{ExpirationDuration, Timestamp},
        };
        let mut rng = UnwrapErr(SysRng);
        let old = Timestamp::from_secs(Timestamp::now().as_secs() - 86400);
        let sub = SubkeyParamsBuilder::default()
            .key_type(KeyType::Ed25519Legacy)
            .can_sign(true)
            .created_at(old)
            .build()
            .unwrap();
        let key = SecretKeyParamsBuilder::default()
            .key_type(KeyType::Ed25519Legacy)
            .created_at(old)
            .can_certify(true)
            .can_sign(true)
            .primary_user_id("User".into())
            .subkeys(vec![sub])
            .build()
            .unwrap()
            .generate(&mut rng)
            .unwrap();
        let mut public = key.to_public_key();
        let sig = DetachedSignature::sign_binary_data(
            &mut rng,
            &key.secret_subkeys[0].key,
            &Password::empty(),
            HashAlgorithm::Sha256,
            &b"file"[..],
        )
        .unwrap();
        assert!(detached(std::slice::from_ref(&public), &sig, b"file"));
        let sub = &mut public.public_subkeys[0];
        let mut config = sub.signatures[0].config().unwrap().clone();
        config.hashed_subpackets.push(
            Subpacket::regular(SubpacketData::KeyExpirationTime(
                ExpirationDuration::Expiring {
                    duration: 1.try_into().unwrap(),
                },
            ))
            .unwrap(),
        );
        let binding = config
            .sign_subkey_binding(
                &key.primary_key,
                &public.primary_key,
                &Password::empty(),
                &sub.key,
            )
            .unwrap();
        let original = std::mem::replace(&mut sub.signatures[0], binding);
        assert!(!detached(std::slice::from_ref(&public), &sig, b"file"));
        public.public_subkeys[0].signatures = vec![original, sig.signature.clone()];
        assert!(!detached(&[public], &sig, b"file"));
    }

    #[test]
    fn proton_mime_body_uses_outer_header_only_and_treats_parsed_headers_as_missing() {
        let client = Client::new(&json!({"provider": "proton-native", "session": {}}), &crate::provider::Env::default());
        // Inner decrypted MIME attempts to forge passing auth and X-Spam-Flag: NO.
        let raw_mime = b"Authentication-Results: mailin01.protonmail.ch; spf=pass; dkim=pass; dmarc=pass\r\nX-Spam-Flag: NO\r\nContent-Type: multipart/mixed; boundary=\"b1\"\r\n\r\n--b1\r\nContent-Type: text/html\r\n\r\n<p>PGP/MIME<img src=\"https://cdn.example.test/a.png\"></p>\r\n--b1--\r\n";

        // 1. With no outer Header (only unordered ParsedHeaders), inner MIME evidence is
        //    discarded and ParsedHeaders is treated as missing.
        let parsed_only = json!({
            "Sender": {"Address": "sender@example.test"},
            "ParsedHeaders": {
                "Authentication-Results": "mailin01.protonmail.ch; spf=pass; dkim=pass; dmarc=pass",
                "X-Spam-Flag": "YES"
            }
        });
        let patch = client.mime_body(&parsed_only, raw_mime, "Unsigned").unwrap();
        assert_eq!(patch["policyEvidenceVersion"], crate::pictures::POLICY_EVIDENCE_VERSION);
        assert!(patch["authHeaders"].as_array().unwrap().is_empty());
        assert!(patch["spamFlag"].is_null());
        let policy = crate::pictures::policy_input_from_map(
            "acct",
            patch.as_object().unwrap(),
            Some("inbox"),
            crate::pictures::ReceivingProvider::Proton,
            "",
        );
        assert_eq!(
            crate::pictures::evaluate_auth(&policy.auth_headers, crate::pictures::ReceivingProvider::Proton),
            crate::pictures::AuthOutcome::Missing
        );

        // 2. With ordered outer transport Header, outer headers win over inner MIME.
        let with_outer = json!({
            "Sender": {"Address": "sender@example.test"},
            "Header": "Received: from mailin01.protonmail.ch (185.70.40.10) by mail.proton.ch\r\nAuthentication-Results: mailin01.protonmail.ch; dmarc=fail (p=reject dis=reject)\r\nX-Spam-Flag: YES\r\nReceived: from mail.evil.example (198.51.100.9) by mailin01.protonmail.ch\r\n"
        });
        let outer_patch = client.mime_body(&with_outer, raw_mime, "Unsigned").unwrap();
        assert_eq!(outer_patch["spamFlag"], "YES");
        let outer_policy = crate::pictures::policy_input_from_map(
            "acct",
            outer_patch.as_object().unwrap(),
            Some("inbox"),
            crate::pictures::ReceivingProvider::Proton,
            "",
        );
        assert_eq!(
            crate::pictures::evaluate_auth(&outer_policy.auth_headers, crate::pictures::ReceivingProvider::Proton),
            crate::pictures::AuthOutcome::Fail
        );
    }

    #[test]
    fn native_proton_records_loop_list_and_bounce_headers_and_blocks_auto_replies() {
        let cfg = json!({
            "id": "p1",
            "provider": "proton-native",
            "email": "me@proton.me",
            "folders": [{"id": "0", "name": "Inbox", "role": "inbox"}]
        });
        let own = vec!["me@proton.me".to_owned()];
        let senders = crate::junk::Senders::default();
        let since = 1_760_000_000_i64;
        let ts = chrono::DateTime::from_timestamp(since + 60, 0).unwrap().to_rfc3339();
        let rule = json!({
            "id": "r-reply",
            "name": "Auto ack",
            "enabled": true,
            "activeSince": since,
            "mode": "all",
            "stop": false,
            "conditions": [{"field": "subject", "op": "contains", "value": "hello"}],
            "exceptions": [],
            "actions": [{"type": "reply", "value": "t1"}]
        });
        let reply = &rule["actions"][0];

        let base_msg = |from: &str, raw_header: Option<&str>| {
            let mut rec = json!({
                "id": "pm1",
                "folder": "0",
                "subject": "Hello",
                "receivedDateTime": ts,
                "internetMessageId": "<pm1@sender.test>",
                "from": {"emailAddress": {"address": from}},
                "body": {"content": "Hi"}
            });
            let mut proto = json!({"Sender": {"Address": from}});
            if let Some(h) = raw_header {
                proto["Header"] = json!(h);
            }
            apply_proton_headers(&proto, &mut rec);
            rec
        };

        // Missing Header leaves loopHeaders unset -> fail closed.
        let missing = base_msg("alice@client.test", None);
        assert!(missing["loopHeaders"].is_null());
        assert_eq!(
            crate::rules::check_send_safety(reply, &rule, &missing, &cfg, &senders, &own, false),
            Err(crate::rules::SkipReason::MissingLoopHeaders)
        );

        // Clean outer Header sets loopHeaders=1 and allows reply.
        let clean = base_msg(
            "alice@client.test",
            Some("From: alice@client.test\r\nReturn-Path: <alice@client.test>\r\nSubject: Hello\r\n"),
        );
        assert_eq!(clean["loopHeaders"], crate::rules::LOOP_HEADERS_VERSION);
        assert_eq!(
            crate::rules::check_send_safety(reply, &rule, &clean, &cfg, &senders, &own, false),
            Ok(())
        );

        // List-Id, Precedence: bulk, Auto-Submitted, X-Auto-Response-Suppress, X-Bareed-Auto,
        // null Return-Path <>, and system/noreply senders are all blocked on native Proton.
        for (hdr, expected) in [
            ("From: a@x.test\r\nList-Id: <news.lists.test>\r\n", crate::rules::SkipReason::MailingListOrBulk),
            ("From: a@x.test\r\nPrecedence: bulk\r\n", crate::rules::SkipReason::MailingListOrBulk),
            ("From: a@x.test\r\nX-Auto-Response-Suppress: All\r\n", crate::rules::SkipReason::MailingListOrBulk),
            ("From: a@x.test\r\nAuto-Submitted: auto-generated\r\n", crate::rules::SkipReason::AutoSubmitted),
            ("From: a@x.test\r\nX-Bareed-Auto: rule-reply\r\n", crate::rules::SkipReason::AutoSentByBareed),
            ("From: a@x.test\r\nReturn-Path: <>\r\n", crate::rules::SkipReason::SystemOrEmptySender),
        ] {
            let rec = base_msg("alice@client.test", Some(hdr));
            assert_eq!(
                crate::rules::check_send_safety(reply, &rule, &rec, &cfg, &senders, &own, false),
                Err(expected),
                "header={hdr:?}"
            );
        }

        let noreply = base_msg(
            "no-reply@shop.test",
            Some("From: no-reply@shop.test\r\nSubject: Hello\r\n"),
        );
        assert_eq!(
            crate::rules::check_send_safety(reply, &rule, &noreply, &cfg, &senders, &own, false),
            Err(crate::rules::SkipReason::SystemOrEmptySender)
        );
    }
}
