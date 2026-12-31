//! What the reader is told about a signed or encrypted message, and the keys
//! that decide it. Nothing here is logged but the state and the scheme.
use super::*;
use pgp::types::KeyDetails;
use std::sync::atomic::{AtomicU64, Ordering};

/// Counts the changes of saved keys, of any account. What was checked with
/// the keys of an earlier count says nothing about the keys of now.
static GENERATION: AtomicU64 = AtomicU64::new(1);

pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::SeqCst)
}

/// Saved keys changed: call it once the new ones can be read.
pub(crate) fn keys_changed() {
    GENERATION.fetch_add(1, Ordering::SeqCst);
}

#[derive(Default)]
pub(super) struct Facts {
    pub algorithm: String,
    pub fingerprint: String,
    /// Unix time; `None` for a key without an end.
    pub expires: Option<i64>,
    pub issuer: String,
}

/// Groups of four, as people compare them.
pub(super) fn grouped(hex: &str) -> String {
    let hex: Vec<char> = hex
        .chars()
        .filter(char::is_ascii_hexdigit)
        .map(|c| c.to_ascii_uppercase())
        .collect();
    hex.chunks(4)
        .map(|c| c.iter().collect::<String>())
        .collect::<Vec<_>>()
        .join(" ")
}

fn pgp_facts(ring: &Value, email: &str) -> Option<Facts> {
    let armor = ring[email]["asc"].as_str()?;
    let key = if armor.starts_with("-----BEGIN PGP PRIVATE KEY BLOCK") {
        SignedSecretKey::from_string(armor).ok()?.0.to_public_key()
    } else {
        SignedPublicKey::from_string(armor).ok()?.0
    };
    let created = i64::from(key.primary_key.created_at().as_secs());
    let expires = key
        .details
        .users
        .iter()
        .flat_map(|u| &u.signatures)
        .chain(key.details.direct_signatures.iter())
        .filter_map(|s| s.key_expiration_time())
        .map(|t| i64::from(t.as_secs()))
        .filter(|t| *t > 0)
        .min()
        .map(|t| created + t);
    Some(Facts {
        algorithm: format!("{:?}", key.primary_key.algorithm()),
        fingerprint: grouped(&format!("{:x}", key.primary_key.fingerprint())),
        expires,
        issuer: String::new(),
    })
}

fn facts(ring: &Value, email: &str, pgp: bool) -> Facts {
    if pgp {
        pgp_facts(ring, email)
    } else {
        ring[email]["crt"].as_str().and_then(smime::facts)
    }
    .unwrap_or_default()
}

fn slot(pgp: bool) -> &'static str {
    if pgp {
        "asc"
    } else {
        "crt"
    }
}

/// Whether a stored message is worth asking about, from its files alone.
pub(crate) fn hinted(message: &Value) -> bool {
    ["attachments", "attachmentList"]
        .iter()
        .flat_map(|list| message[*list].as_array().into_iter().flatten())
        .any(|file| {
            let kind = val(file, "/contentType").to_ascii_lowercase();
            let name = val(file, "/name").to_ascii_lowercase();
            kind.contains("pkcs7-signature")
                || kind.contains("pkcs7-mime")
                || kind.contains("pgp-signature")
                || kind.contains("pgp-encrypted")
                || matches!(name.as_str(), "smime.p7s" | "smime.p7m" | "signature.asc")
        })
}

/// The state of a protected message; `None` when it is not one.
///
/// `valid` the pinned key of the sender signed it, `encrypted` it opened but
/// nobody signed it, `untrusted` it is intact but the key is not pinned,
/// `expired`, `revoked`, `mismatch` the signature or key is wrong, `locked`
/// it can't be opened with the saved keys.
pub(crate) fn check(raw: &[u8], own: &str, ring: &Value) -> Option<Value> {
    let parsed = MessageParser::default().parse(mime::within(raw))?;
    let root = parsed.root_part();
    let cms = is_cms(root);
    let signed = root.is_content_type("multipart", "signed");
    if !cms && !signed && !root.is_content_type("multipart", "encrypted") {
        return None;
    }
    let part = |i: usize| root.sub_parts().and_then(|p| parsed.part(*p.get(i)?));
    let signature = match (cms, signed) {
        (true, _) => Some(root.contents()).filter(|d| smime::opaque_signed(d)),
        (_, true) => part(1).map(|p| p.contents()),
        _ => None,
    };
    let pgp = !cms
        && (!signed || part(1).is_some_and(|p| p.is_content_type("application", "pgp-signature")));
    let own = own.to_ascii_lowercase();
    let sender = parsed
        .from()
        .and_then(|a| a.as_list())
        .and_then(|list| list.first())
        .and_then(|a| a.address())
        .unwrap_or_default()
        .to_ascii_lowercase();
    let now = chrono::Utc::now().timestamp();
    let mut certificate = Value::Null;
    let mut text = String::new();
    let mut encrypted = signature.is_none();
    let (state, about) = match open(raw, &own, ring) {
        Ok(opened) => {
            encrypted = opened.encrypted;
            text = opened.text;
            if opened.verified {
                ("valid", facts(ring, &sender, pgp))
            } else {
                ("encrypted", facts(ring, &own, pgp))
            }
        }
        Err(_) if signature.is_none() => ("locked", facts(ring, &own, pgp)),
        Err(_) if ring[&sender][slot(pgp)].is_string() => {
            let about = facts(ring, &sender, pgp);
            if revoked(ring, &sender, slot(pgp)) {
                ("revoked", about)
            } else if about.expires.is_some_and(|t| t <= now) {
                ("expired", about)
            } else {
                ("mismatch", about)
            }
        }
        Err(_) if pgp => ("untrusted", Facts::default()),
        Err(_) => match signature.and_then(smime::embedded) {
            Some(pem) => {
                // The certificate in the message shows only that the message
                // is intact. Pinning it is for the user to decide.
                let mut alone = json!({});
                alone[&sender] = json!({"crt":pem});
                let about = facts(&alone, &sender, false);
                match open(raw, &own, &alone) {
                    Ok(opened) => {
                        text = opened.text;
                        certificate = json!(pem);
                        ("untrusted", about)
                    }
                    Err(_) if about.expires.is_some_and(|t| t <= now) => ("expired", about),
                    Err(_) => ("mismatch", about),
                }
            }
            None => ("untrusted", Facts::default()),
        },
    };
    tracing::info!(
        event = "protection.checked",
        state,
        scheme = if pgp { "openpgp" } else { "smime" },
        encrypted,
        "Checked a protected message"
    );
    Some(json!({
        "state": state,
        "scheme": if pgp { "OpenPGP" } else { "S/MIME" },
        "encrypted": encrypted,
        "signer": if signature.is_some() || state == "valid" { sender } else { String::new() },
        "algorithm": about.algorithm,
        "fingerprint": about.fingerprint,
        "expires": about.expires,
        "issuer": about.issuer,
        "certificate": certificate,
        "text": text,
    }))
}

/// The keys of an account for its key manager, without any secret.
pub(crate) fn list(ring: &Value) -> Vec<Value> {
    let now = chrono::Utc::now().timestamp();
    let mut out = vec![];
    for (address, entry) in ring.as_object().into_iter().flatten() {
        for pgp in [false, true] {
            let Some(stored) = entry[slot(pgp)].as_str() else {
                continue;
            };
            let about = facts(ring, address, pgp);
            out.push(json!({
                "address": address,
                "scheme": if pgp { "OpenPGP" } else { "S/MIME" },
                "private": if pgp { stored.contains("PRIVATE KEY BLOCK") } else { entry["key"].is_string() },
                "revoked": revoked(ring, address, slot(pgp)),
                "expired": about.expires.is_some_and(|t| t <= now),
                "algorithm": about.algorithm,
                "fingerprint": about.fingerprint,
                "expires": about.expires,
            }));
        }
    }
    out
}

/// Changes one key: `pin` a certificate from a message, `revoke` it, `allow`
/// it again, or `remove` it with its private key.
pub(crate) fn change(
    ring: &mut Value,
    address: &str,
    scheme: &str,
    what: &str,
    pem: &str,
) -> Result<()> {
    let address = address.to_ascii_lowercase();
    if delivery::single(&address).as_ref() != Some(&address) {
        return Err(INVALID.into());
    }
    let pgp = scheme == "OpenPGP";
    let slot = slot(pgp);
    let mark = format!("{slot}Revoked");
    if what == "pin" {
        if pgp {
            return Err(INVALID.into());
        }
        // An own certificate belongs to a private key and is only imported.
        if ring[&address]["key"].is_string() {
            return Err(INVALID.into());
        }
        let mut alone = json!({});
        alone[&address] = json!({"crt":pem});
        smime::certificate(&alone, &address, true)?;
        ring[&address]["crt"] = json!(pem);
        ring[&address].as_object_mut().ok_or(INVALID)?.remove(&mark);
    } else {
        let entry = ring[&address].as_object_mut().ok_or(INVALID)?;
        if !entry.contains_key(slot) {
            return Err(INVALID.into());
        }
        match what {
            "revoke" => {
                entry.insert(mark, json!("yes"));
            }
            "allow" => {
                entry.remove(&mark);
            }
            "remove" => {
                for key in [slot, mark.as_str(), if pgp { "" } else { "key" }] {
                    if let Some(mut old) = entry.remove(key) {
                        proton::wipe(&mut old);
                    }
                }
                if entry.is_empty() {
                    ring.as_object_mut().ok_or(INVALID)?.remove(&address);
                }
            }
            _ => return Err(INVALID.into()),
        }
    }
    tracing::info!(
        event = "protection.key_changed",
        change = what,
        scheme,
        "Changed a saved key"
    );
    Ok(())
}

/// The public part of a key as a file: its extension and text.
pub(crate) fn export(ring: &Value, address: &str, scheme: &str) -> Result<(&'static str, String)> {
    if scheme == "OpenPGP" {
        let armor = ring[address]["asc"].as_str().ok_or(INVALID)?;
        let key = if armor.starts_with("-----BEGIN PGP PRIVATE KEY BLOCK") {
            SignedSecretKey::from_string(armor)?.0.to_public_key()
        } else {
            SignedPublicKey::from_string(armor)?.0
        };
        return Ok(("asc", key.to_armored_string(Default::default())?));
    }
    let pem = ring[address]["crt"].as_str().ok_or(INVALID)?;
    Ok(("crt", smime::public_pem(pem)?))
}

/// Those a message with this protection can't be encrypted to yet.
pub(crate) fn uncovered(ring: &Value, addresses: &BTreeSet<String>, mode: &str) -> Vec<String> {
    if !mode.ends_with("encrypt") {
        return vec![];
    }
    addresses
        .iter()
        .filter(|a| {
            if mode.starts_with("pgp") {
                pgp_public(ring, a)
                    .and_then(|k| proton::send::encrypt_key(&k).map(|_| ()))
                    .is_err()
            } else {
                smime::certificate(ring, a, false).is_err()
            }
        })
        .cloned()
        .collect()
}
