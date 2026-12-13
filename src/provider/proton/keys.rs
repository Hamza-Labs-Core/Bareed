use super::*;
use pgp::{
    composed::{Deserializable, DetachedSignature, Message, SignedPublicKey, SignedSecretKey},
    types::Password,
};
use std::io::Read;

pub(super) struct Keys {
    pub email: String,
    pub addresses: Vec<SignedSecretKey>,
}
// rPGP's plain secret parameters and Password implement ZeroizeOnDrop.
// Keep the unlocked packets local to a single provider operation.
fn unlock_one(k: &Value, pass: &[u8]) -> Result<SignedSecretKey> {
    let mut secret = SignedSecretKey::from_string(&required(k, "/PrivateKey")?)?.0;
    secret.verify_bindings()?;
    let pw = Password::from(pass);
    secret.primary_key.remove_password(&pw)?;
    for sub in &mut secret.secret_subkeys {
        sub.key.remove_password(&pw)?;
    }
    Ok(secret)
}
fn decrypt<'a>(msg: Message<'a>, keys: &[SignedSecretKey]) -> Result<Message<'a>> {
    let mut msg = msg.decrypt_with_keys(vec![&Password::empty()], keys.iter().collect())?;
    if msg.is_compressed() {
        msg = msg.decompress()?;
    }
    Ok(msg)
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
        let pass = Zeroizing::new(required(&self.auth, "/keyPass")?);
        let mut user_keys = vec![];
        for key in list(&users["User"], "Keys")? {
            match unlock_one(key, pass.as_bytes()) {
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
            addresses: vec![],
        };
        for address in list(&all, "Addresses")? {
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
                        .any(|key| sig.verify(&key.to_public_key().primary_key, &bytes).is_ok())
                    {
                        return Err("Invalid Proton address key signature.".into());
                    }
                    unlock_one(k, &bytes)
                })();
                if let Ok(secret) = result {
                    if keys.email.is_empty() && yes(&k["Primary"]) && address["Status"] != 0 {
                        keys.email = required(address, "/Email")?;
                        keys.addresses.insert(0, secret);
                    } else {
                        keys.addresses.push(secret)
                    }
                }
            }
        }
        if keys.email.is_empty() {
            return Err("Cannot unlock a primary Proton address key.".into());
        }
        Ok(keys)
    }
    pub(super) fn lookup(&self, email: &str) -> Result<(u64, Vec<SignedPublicKey>)> {
        let result = self.get(&format!("/core/v4/keys?Email={}", quote(email)))?;
        let kind = result["RecipientType"]
            .as_u64()
            .ok_or("Missing Proton recipient type.")?;
        let mut keys = vec![];
        for k in list(&result, "Keys")? {
            if k["Flags"].as_u64().unwrap_or(0) & 3 != 3 {
                continue;
            }
            let key = SignedPublicKey::from_string(&required(k, "/PublicKey")?)?.0;
            key.verify_bindings()?;
            keys.push(key);
        }
        if keys.is_empty() && (kind != 2 || !list(&result, "Keys")?.is_empty()) {
            return Err("No trusted active recipient key. Sending stopped.".into());
        }
        Ok((kind, keys))
    }
    pub(super) fn fetch(&self, users: &Value, id: &str, files: bool) -> Result<Value> {
        let keys = self.unlock(users)?;
        let res = self.get(&format!("/mail/v4/messages/{}", quote(id)))?;
        let m = &res["Message"];
        if files {
            let mut out = vec![];
            let mut total = 0;
            let mut verification = vec![];
            let mut sender_keys = None;
            for file in list(m, "Attachments")? {
                let path = format!("/mail/v4/attachments/{}", quote(&required(file, "/ID")?));
                let (status, data) = self.raw("GET", &path, "application/octet-stream", &[])?;
                if status != 200 {
                    return Err("Could not download Proton attachment.".into());
                }
                let mut packet = B64.decode(required(file, "/KeyPackets")?)?;
                packet.extend(data);
                let mut msg = decrypt(Message::from_bytes(&packet[..])?, &keys.addresses)?;
                let bytes = read(&mut msg)?;
                total += bytes.len();
                if total > 64 * 1024 * 1024 {
                    return Err("Attachments too large.".into());
                }
                if let Some(sig) = file["Signature"].as_str().filter(|s| !s.is_empty()) {
                    let public = sender_keys.get_or_insert_with(|| {
                        self.lookup(&val(m, "/Sender/Address"))
                            .map(|(_, keys)| keys)
                            .unwrap_or_default()
                    });
                    let signature = if sig.starts_with("-----BEGIN") {
                        DetachedSignature::from_string(sig).ok().map(|s| s.0)
                    } else {
                        B64.decode(sig)
                            .ok()
                            .and_then(|bytes| DetachedSignature::from_bytes(&bytes[..]).ok())
                    };
                    let verified = signature.is_some_and(|s| {
                        public.iter().any(|key| {
                            s.verify(&key.primary_key, &bytes).is_ok()
                                || key
                                    .public_subkeys
                                    .iter()
                                    .any(|sub| s.verify(&sub.key, &bytes).is_ok())
                        })
                    });
                    let status = if verified {
                        "signature verified"
                    } else {
                        "signature could not be verified"
                    };
                    verification.push(format!(
                        "{} — {status}.",
                        crate::attachments::safe_name(&val(file, "/Name"))
                    ));
                }
                out.push(json!({"name":file["Name"],"contentType":file["MIMEType"],"contentBytes":B64.encode(&*bytes),"size":bytes.len(),"isInline":file["Disposition"]=="inline","contentId":file["Headers"]["content-id"]}));
            }
            return Ok(json!({"attachments":out,"verification":verification}));
        }
        let armored = required(m, "/Body")?;
        let mut msg = decrypt(Message::from_string(&armored)?.0, &keys.addresses)?;
        let bytes = read(&mut msg)?;
        let status = if msg.is_signed() {
            match self.lookup(&required(m, "/Sender/Address")?) {
                Ok((_, keys)) if !keys.is_empty() => {
                    if keys.iter().any(|key| {
                        msg.verify(&key.primary_key).is_ok()
                            || key
                                .public_subkeys
                                .iter()
                                .any(|s| msg.verify(&s.key).is_ok())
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
        let body = String::from_utf8_lossy(&bytes);
        let mut patch =
            json!({"protonSignature":status,"body":{"contentType":"text","content":body}});
        if m["MIMEType"] == "text/html" {
            patch["html"] = json!(mime::safe_html(&body));
            patch["pictureHtml"] = json!(mime::picture_html(&body));
            patch["body"]["content"] = json!(crate::rich::plain(&val(&patch, "/html")));
        }
        Ok(patch)
    }
}
