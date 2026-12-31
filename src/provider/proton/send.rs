use super::*;
use pgp::{
    composed::{
        DetachedSignature, MessageBuilder, RawSessionKey, SignedPublicKey, SignedSecretKey,
    },
    crypto::{hash::HashAlgorithm, sym::SymmetricKeyAlgorithm},
    packet::{Packet, PacketParser, PublicKeyEncryptedSessionKey},
    ser::Serialize,
    types::{KeyDetails, Password},
};
use rand::{rand_core::UnwrapErr, rngs::SysRng};
use std::{collections::BTreeMap, io::Write};

const AES: SymmetricKeyAlgorithm = SymmetricKeyAlgorithm::AES256;
pub(crate) fn encrypt_key(key: &SignedPublicKey) -> Result<&pgp::packet::PublicSubkey> {
    let now = chrono::Utc::now().timestamp();
    if !keys::primary(key, now as u32, false) {
        return Err("Recipient key is not valid.".into());
    }
    Ok(&key
        .public_subkeys
        .iter()
        .find(|s| {
            let Some(binding) = s.signatures.iter().max_by_key(|sig| sig.created()) else {
                return false;
            };
            let flags = binding.key_flags();
            let expired = binding
                .key_expiration_time()
                .and_then(|duration| duration.as_secs())
                .is_some_and(|ttl| i64::from(s.key.created_at().as_secs()) + i64::from(ttl) <= now);
            let stale = binding
                .signature_expiration_time()
                .and_then(|duration| duration.as_secs())
                .is_some_and(|ttl| {
                    binding
                        .created()
                        .is_none_or(|t| i64::from(t.as_secs()) + i64::from(ttl) <= now)
                });
            i64::from(s.key.created_at().as_secs()) <= now
                && binding
                    .created()
                    .is_some_and(|t| i64::from(t.as_secs()) <= now)
                && s.key.algorithm().can_encrypt()
                && (flags.encrypt_comms() || flags.encrypt_storage())
                && !expired
                && !stale
                && s.signatures
                    .iter()
                    .all(|sig| sig.typ() == Some(pgp::packet::SignatureType::SubkeyBinding))
        })
        .ok_or("No encryption subkey.")?
        .key)
}
fn wrap(key: &SignedPublicKey, session: &RawSessionKey) -> Result<String> {
    let packet = PublicKeyEncryptedSessionKey::from_session_key_v3(
        &mut UnwrapErr(SysRng),
        session,
        AES,
        encrypt_key(key)?,
        false,
    )?;
    Ok(B64.encode(Packet::PublicKeyEncryptedSessionKey(packet).to_bytes()?))
}
fn clear(key: &RawSessionKey) -> Value {
    json!({"Algorithm":"aes256","Key":B64.encode(key.as_ref())})
}
struct Encrypted {
    key: RawSessionKey,
    packet: Vec<u8>,
    data: Vec<u8>,
}
fn split(bytes: &[u8], sender: &SignedSecretKey, sign: bool) -> Result<Encrypted> {
    let public = sender.to_public_key();
    let mut rng = UnwrapErr(SysRng);
    let mut builder = MessageBuilder::from_bytes("", bytes.to_vec()).seipd_v1(&mut rng, AES);
    if sign {
        builder.sign(
            &sender.primary_key,
            Password::empty(),
            HashAlgorithm::Sha256,
        );
    }
    builder.encrypt_to_key(&mut rng, encrypt_key(&public)?)?;
    let key = builder.session_key().clone();
    let raw = builder.to_vec(&mut rng)?;
    let packet = PacketParser::new(&raw[..])
        .next()
        .ok_or("Missing session key packet.")??
        .to_bytes()?;
    let data = raw
        .strip_prefix(&packet[..])
        .ok_or("Invalid OpenPGP packet boundary.")?
        .to_vec();
    Ok(Encrypted { key, packet, data })
}
impl Client {
    fn upload(
        &self,
        draft: &str,
        file: &Value,
        sender: &SignedSecretKey,
    ) -> Result<(String, RawSessionKey)> {
        let (name, bytes) = crate::attachments::decode(file)?;
        let enc = split(&bytes, sender, false)?;
        let sig = DetachedSignature::sign_binary_data(
            &mut UnwrapErr(SysRng),
            &sender.primary_key,
            &Password::empty(),
            HashAlgorithm::Sha256,
            &bytes[..],
        )?
        .to_bytes()?;
        let boundary = uuid::Uuid::new_v4().simple().to_string();
        let mut body = vec![];
        for (field, value) in [
            ("MessageID", draft),
            ("Filename", &name),
            (
                "MIMEType",
                file["contentType"]
                    .as_str()
                    .unwrap_or("application/octet-stream"),
            ),
            (
                "Disposition",
                if file["isInline"] == true && !val(file, "/contentId").trim().is_empty() {
                    "inline"
                } else {
                    "attachment"
                },
            ),
            ("ContentID", file["contentId"].as_str().unwrap_or("")),
        ] {
            write!(body,"--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"\r\n\r\n{value}\r\n")?;
        }
        for (field, value) in [
            ("KeyPackets", enc.packet),
            ("DataPacket", enc.data),
            ("Signature", sig),
        ] {
            write!(body,"--{boundary}\r\nContent-Disposition: form-data; name=\"{field}\"; filename=\"blob\"\r\nContent-Type: application/octet-stream\r\n\r\n")?;
            body.extend(value);
            body.extend(b"\r\n");
        }
        write!(body, "--{boundary}--\r\n")?;
        let (status, data) = self.raw(
            "POST",
            "/mail/v4/attachments",
            &format!("multipart/form-data; boundary={boundary}"),
            &body,
        )?;
        Ok((
            required(&self.parse(status, &data)?, "/Attachment/ID")?,
            enc.key,
        ))
    }
    #[cfg(test)]
    pub(super) fn submit(&self, users: &Value, d: &Value, send: bool) -> Result<Value> {
        self.submit_with(users, d, send, false)
    }
    /// With `leaving`, the desktop is told just before the message is handed over.
    pub(super) fn submit_with(&self, users: &Value, d: &Value, send: bool, leaving: bool) -> Result<Value> {
        let keys = self.unlock_as(users, &val(d, "/deliveryFrom"))?;
        // Meeting mail names the address it speaks for: from another one,
        // the organizer's calendar would not know whose answer it is.
        let named = val(d, "/fromAddress");
        if send && !named.is_empty() && !named.eq_ignore_ascii_case(&keys.email) {
            return Err(super::super::smtp::Permanent(crate::jobs::meetings::proton_sender(&keys.email, &named)).into());
        }
        let sender = &keys.addresses[0];
        let public = sender.to_public_key();
        let mut recipients = BTreeMap::new();
        let mut seen = std::collections::HashSet::new();
        let mut message = json!({"AddressID":keys.address_id,"Subject":val(d,"/subject"),"Sender":{"Address":keys.email,"Name":keys.display_name},"Unread":0});
        for (key, field) in [("to", "ToList"), ("cc", "CCList"), ("bcc", "BCCList")] {
            let mut addresses = vec![];
            for (name, email) in mime::recipients(&val(d, &format!("/{key}")))? {
                let email = email.to_lowercase();
                if !seen.insert(email.clone()) {
                    continue;
                }
                if send {
                    recipients.insert(email.clone(), self.lookup(&email, true)?);
                }
                addresses.push(json!({"Address":email,"Name":name}));
            }
            message[field] = json!(addresses);
        }
        if send && recipients.is_empty() {
            return Err("No recipients.".into());
        }
        if send && self.channel.is_some() {
            let observed: BTreeMap<String, Vec<String>> = recipients
                .iter()
                .map(|(email, (_, keys))| (email.clone(), crate::proton_keys::fingerprints(keys)))
                .collect();
            let reply = self.exchange(json!({"checkProtonKeys": observed}))?;
            if reply["continue"] != true {
                let msg = reply["error"]
                    .as_str()
                    .filter(|s| !s.is_empty())
                    .unwrap_or("Recipient encryption key changed. Sending stopped.")
                    .to_owned();
                return Err(super::super::smtp::Permanent(msg).into());
            }
        }
        let (content, ty) = Self::body_content_and_type(d);
        let mut rng = UnwrapErr(SysRng);
        let mut draft =
            MessageBuilder::from_bytes("", content.as_bytes().to_vec()).seipd_v1(&mut rng, AES);
        draft.sign(
            &sender.primary_key,
            Password::empty(),
            HashAlgorithm::Sha256,
        );
        draft.encrypt_to_key(&mut rng, encrypt_key(&public)?)?;
        message["Body"] = json!(draft.to_armored_string(&mut rng, Default::default())?);
        message["MIMEType"] = json!(ty);
        let old = val(d, "/protonDraft");
        let (method, path) = if old.is_empty() {
            ("POST", "/mail/v4/messages".to_owned())
        } else {
            ("PUT", format!("/mail/v4/messages/{}", quote(&old)))
        };
        let mut payload = json!({"Message":message,"AttachmentKeyPackets":{}});
        if old.is_empty() && d["protonParent"].is_string() {
            payload["ParentID"] = d["protonParent"].clone();
            payload["Action"] = d["protonAction"].clone();
        }
        let res = self.request(method, &path, payload)?;
        let id = required(&res, "/Message/ID")?;
        if !old.is_empty() && id != old {
            return Err("Proton returned a different draft. Refresh before sending.".into());
        }
        if send
            && self.channel.is_some()
            && self.exchange(json!({"prepared":id}))?["continue"] != true
        {
            return Err("Draft checkpoint failed.".into());
        }
        // The local draft contains the complete attachment set. The API
        // retains earlier uploads on PUT, including files removed in Bareed.
        // Replace them only after every new upload has succeeded.
        let previous = res["Message"]["Attachments"]
            .as_array()
            .into_iter()
            .flatten()
            .map(|file| required(file, "/ID"))
            .collect::<Result<Vec<_>>>()?;
        let mut attachments = BTreeMap::new();
        for file in d["attachments"].as_array().into_iter().flatten() {
            if send && d["plainTextOnly"] == true && crate::pictures::inline_id(file).is_some() {
                continue;
            }
            let (aid, key) = self.upload(&id, file, sender)?;
            attachments.insert(aid, key);
        }
        for aid in previous {
            if !attachments.contains_key(&aid) {
                self.request(
                    "DELETE",
                    &format!(
                        "/mail/v4/attachments/{}?MessageID={}",
                        quote(&aid),
                        quote(&id)
                    ),
                    Value::Null,
                )?;
            }
        }
        if !send {
            return Ok(json!({"protonDraft":id}));
        }
        let mut packages = BTreeMap::new();
        let plain = val(d, "/body");
        for (email, (kind, keys)) in recipients {
            let scheme = match (kind, keys.first()) {
                (1, Some(_)) => 1,
                (2, None) => 4,
                (2, Some(_)) => 8,
                _ => return Err("Unknown Proton recipient type.".into()),
            };
            let (pkg, body) = match packages.entry(scheme) {
                std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::btree_map::Entry::Vacant(e) => {
                    let (text, mime) = if scheme == 8 {
                        (plain.as_str(), "text/plain")
                    } else {
                        (content.as_str(), ty)
                    };
                    let body = split(text.as_bytes(), sender, scheme != 4)?;
                    e.insert((json!({"Type":scheme,"Addresses":{},"Body":B64.encode(&body.data),"MIMEType":mime}),body))
                }
            };
            let mut recipient = json!({"Type":scheme,"Signature":if scheme==4{0}else{1}});
            if let Some(key) = keys.first() {
                recipient["BodyKeyPacket"] = json!(wrap(key, &body.key)?);
                for (id, session) in &attachments {
                    recipient["AttachmentKeyPackets"][id] = json!(wrap(key, session)?);
                }
            } else {
                pkg["BodyKey"] = clear(&body.key);
                for (id, session) in &attachments {
                    pkg["AttachmentKeys"][id] = clear(session);
                }
            }
            pkg["Addresses"][email] = recipient;
        }
        let packages = packages.into_values().map(|(p, _)| p).collect::<Vec<_>>();
        let data = serde_json::to_vec(&json!({"Packages":packages}))?;
        if leaving && self.exchange(json!({"handover":true}))?["continue"] != true {
            return Err("Sending was interrupted before the message left.".into());
        }
        let response = self.raw(
            "POST",
            &format!("/mail/v4/messages/{}", quote(&id)),
            "application/json",
            &data,
        );
        match response {
            Err(e) if e.is::<super::super::smtp::Permanent>() => Err(e),
            // No connection to the server was made: nothing left.
            Err(e) if e.downcast_ref::<ureq::Error>().is_some_and(net::never_sent) => Err(e),
            Ok((status, bytes)) if (400..500).contains(&status) => self.parse(status, &bytes),
            Ok((status, bytes))
                if status < 500
                    && self
                        .parse(status, &bytes)
                        .is_ok_and(|v| !val(&v, "/Sent/ID").is_empty()) =>
            {
                Ok(json!({"ok":true}))
            }
            _ => Err(Uncertain(
                "Proton did not confirm delivery. Check Sent before sending again.".into(),
            )
            .into()),
        }
    }

    pub(crate) fn body_content_and_type(d: &Value) -> (String, &'static str) {
        let html = val(d, "/html");
        if d["plainTextOnly"] == true || html.is_empty() {
            (val(d, "/body"), "text/plain")
        } else {
            (mime::outgoing(&html), "text/html")
        }
    }
}
