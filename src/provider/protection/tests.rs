use super::*;
use rcgen::{CertificateParams, KeyPair, PKCS_RSA_SHA256, RsaKeySize, SanType};

fn smime_ring(email: &str) -> Value {
    let pair = KeyPair::generate_rsa_for(&PKCS_RSA_SHA256, RsaKeySize::_2048).unwrap();
    let mut params = CertificateParams::default();
    params
        .subject_alt_names
        .push(SanType::Rfc822Name(email.try_into().unwrap()));
    let certificate = params.self_signed(&pair).unwrap();
    json!({(email): {"crt":certificate.pem(), "key":pair.serialize_pem()}})
}

fn pgp_ring(email: &str) -> Value {
    use pgp::composed::{EncryptionCaps, KeyType, SecretKeyParamsBuilder, SubkeyParamsBuilder};
    use pgp::crypto::ecc_curve::ECCCurve;
    let sub = SubkeyParamsBuilder::default()
        .key_type(KeyType::ECDH(ECCCurve::Curve25519Legacy))
        .can_encrypt(EncryptionCaps::All)
        .build()
        .unwrap();
    let secret = SecretKeyParamsBuilder::default()
        .key_type(KeyType::Ed25519Legacy)
        .can_certify(true)
        .can_sign(true)
        .primary_user_id(format!("Mail <{email}>"))
        .subkeys(vec![sub])
        .build()
        .unwrap()
        .generate(&mut UnwrapErr(SysRng))
        .unwrap();
    json!({(email):{"asc":secret.to_armored_string(Default::default()).unwrap()}})
}

#[test]
fn protected_wire_covers_all_parts_and_rejects_changes() {
    let email = "person@example.test";
    for (ring, modes) in [
        (smime_ring(email), ["smime-sign", "smime-encrypt"]),
        (pgp_ring(email), ["pgp-sign", "pgp-encrypt"]),
    ] {
        for mode in modes {
            let draft = json!({"to":email,"body":"private words","mailProtection":mode,
                "attachments":[{"name":"notes.txt","contentBytes":B64.encode(b"file contents")}]});
            for provider in ["imap", "outlook"] {
                let config = json!({"email":email,"provider":provider});
                let wire = protect(&config, &draft, &ring).unwrap();
                let text = String::from_utf8(wire.clone()).unwrap();
                let encrypted = mode.ends_with("encrypt");
                assert_eq!(text.contains("private words"), !encrypted);
                assert_eq!(text.contains("multipart/signed"), !encrypted);
                if encrypted {
                    assert!(text.contains(if mode.starts_with("pgp") {
                        "multipart/encrypted"
                    } else {
                        "application/pkcs7-mime"
                    }));
                }
                let opened = open(&wire, email, &ring).unwrap();
                assert!(opened.verified);
                assert_eq!(opened.encrypted, encrypted);
                assert!(opened.text.contains("private words"));
                if !encrypted {
                    let changed = text.replace("private words", "changed words");
                    assert!(open(changed.as_bytes(), email, &ring).is_err());
                }
            }
        }
    }
}

#[test]
fn encrypted_mail_opens_for_another_recipient_with_only_the_sender_public_key() {
    let from = "alice@example.test";
    let to = "bob@example.test";
    for mode in ["pgp-encrypt", "smime-encrypt"] {
        let pgp = mode == "pgp-encrypt";
        let generate = |email: &str| {
            if pgp {
                pgp_ring(email)
            } else {
                smime_ring(email)
            }
        };
        let public = |ring: &Value, email: &str| {
            if pgp {
                json!({"asc":pgp_public(ring,email).unwrap().to_armored_string(Default::default()).unwrap()})
            } else {
                json!({"crt":ring[email]["crt"]})
            }
        };
        let mut sender = generate(from);
        let mut receiver = generate(to);
        sender[to] = public(&receiver, to);
        receiver[from] = public(&sender, from);
        let config = json!({"email":from,"provider":"imap"});
        let draft = json!({"mailProtection":mode,"to":to,"body":"private words"});
        let wire = protect(&config, &draft, &sender).unwrap();
        let opened = open(&wire, to, &receiver).unwrap();
        assert!(opened.verified && opened.encrypted && opened.text.contains("private words"));
        receiver[to] = sender[to].clone();
        assert!(open(&wire, to, &receiver).is_err());
    }
}

#[test]
fn every_recipient_is_checked_before_handover_including_blind_copies() {
    let email = "person@example.test";
    let config = json!({"email":email,"provider":"imap"});
    for mode in ["smime-encrypt", "pgp-encrypt"] {
        let draft = json!({"to":"a@x.test","cc":"b@x.test","bcc":"c@x.test","mailProtection":mode});
        let error = protect(&config, &draft, &json!({}))
            .unwrap_err()
            .to_string();
        for missing in ["a@x.test", "b@x.test", "c@x.test"] {
            assert!(error.contains(missing));
        }
    }
    for flag in ["microsoftProtection", "doNotForward"] {
        let draft = json!({"to":email,(flag):true});
        assert!(delivery::validate(&json!({"provider":"outlook"}), &draft).is_err());
    }
    for mode in ["do-not-forward", "unknown"] {
        let draft = json!({"to":email,"mailProtection":mode});
        assert!(protect(&config, &draft, &json!({})).is_err());
    }
    let draft = json!({"to":email,"mailProtection":"pgp-sign"});
    assert!(
        protect(
            &json!({"provider":"proton-native"}),
            &draft,
            &pgp_ring(email)
        )
        .is_err()
    );
}

#[test]
fn cms_interoperates_with_openssl_when_available() {
    use std::process::Command;
    if Command::new("openssl").arg("version").output().is_err() {
        return;
    }
    let email = "person@example.test";
    let ring = smime_ring(email);
    let temp = tempfile::tempdir().unwrap();
    let path = temp.path();
    let bytes = b"Content-Type: text/plain\r\n\r\nhello\r\n";
    std::fs::write(path.join("body"), bytes).unwrap();
    std::fs::write(path.join("cert.pem"), ring[email]["crt"].as_str().unwrap()).unwrap();
    std::fs::write(
        path.join("private.pem"),
        ring[email]["key"].as_str().unwrap(),
    )
    .unwrap();
    let cert = smime::certificate(&ring, email, true).unwrap();
    let key = smime::private(&ring, email, &cert).unwrap();
    std::fs::write(
        path.join("signed.der"),
        smime::sign(&cert, &key, bytes).unwrap(),
    )
    .unwrap();
    let openssl = |args: &[&str]| {
        let out = Command::new("openssl")
            .current_dir(path)
            .arg("cms")
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    assert_eq!(
        openssl(&[
            "-verify",
            "-binary",
            "-inform",
            "DER",
            "-in",
            "signed.der",
            "-content",
            "body",
            "-noverify"
        ]),
        bytes
    );
    let signature = openssl(&[
        "-sign",
        "-binary",
        "-outform",
        "DER",
        "-in",
        "body",
        "-signer",
        "cert.pem",
        "-inkey",
        "private.pem",
        "-md",
        "sha256",
    ]);
    smime::verify(&cert, &signature, Some(bytes)).unwrap();
    let envelope = smime::encrypt(&[cert], bytes).unwrap();
    std::fs::write(path.join("encrypted.der"), envelope).unwrap();
    let version = Command::new("openssl").arg("version").output().unwrap();
    if version.stdout.starts_with(b"OpenSSL 3.") {
        assert_eq!(
            openssl(&[
                "-decrypt",
                "-binary",
                "-inform",
                "DER",
                "-in",
                "encrypted.der",
                "-recip",
                "cert.pem",
                "-inkey",
                "private.pem"
            ]),
            bytes
        );
    }
}

#[test]
fn protected_graph_send_is_mime_and_never_a_json_draft() {
    use crate::provider::{Env, fixtures, graph::Graph};
    let email = "person@example.test";
    let ring = pgp_ring(email);
    let draft = json!({"to":email,"body":"private words","mailProtection":"pgp-encrypt"});
    let config = json!({"email":email,"provider":"outlook"});
    let wire = protect(&config, &draft, &ring).unwrap();
    let (graph, log) = fixtures::http(|_| (202, String::new()));
    let client = Graph::new(
        &uuid::Uuid::new_v4().to_string(),
        &Env {
            graph,
            https_only: false,
            ..Default::default()
        },
    );
    assert!(client.send(&draft).is_err());
    assert!(
        client
            .schedule(&draft, |_| Ok(()), &mut |_| Ok(()))
            .is_err()
    );
    assert!(log.lock().unwrap().is_empty());
    let mut handover = false;
    client
        .send_protected(&B64.encode(&wire), &mut |_| {
            handover = true;
            Ok(())
        })
        .unwrap();
    assert!(handover);
    let log = log.lock().unwrap();
    assert_eq!(log.len(), 1);
    assert_eq!(log[0].path, "/me/sendMail");
    assert!(
        log[0]
            .headers
            .to_ascii_lowercase()
            .contains("content-type: text/plain")
    );
    assert_eq!(B64.decode(&log[0].body).unwrap(), wire);
}

#[test]
fn pins_are_bound_to_the_address_and_removed_with_the_account() {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(&dir.path().join("profile")).unwrap();
    let email = "person@example.test";
    let account = store
        .connect_account(json!({"email":email,"provider":"imap","username":email}))
        .unwrap();
    let ring = pgp_ring(email);
    let path = dir.path().join(format!("{email}.asc"));
    std::fs::write(&path, ring[email]["asc"].as_str().unwrap()).unwrap();
    store.import_protection(&account, vec![path]).unwrap();
    assert!(pgp_secret(&store.protection_keys(&account).unwrap().0, email).is_ok());
    assert!(
        store
            .config(&account)
            .unwrap()
            .get("mailProtection")
            .is_none()
    );
    let wrong = dir.path().join("wrong@example.test.asc");
    std::fs::write(&wrong, ring[email]["asc"].as_str().unwrap()).unwrap();
    assert!(store.import_protection(&account, vec![wrong]).is_err());
    store.remove_account(&account).unwrap();
    assert_eq!(store.protection_keys(&account).unwrap().0, json!({}));
}
