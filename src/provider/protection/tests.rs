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

fn wire(email: &str, mode: &str, ring: &Value) -> Vec<u8> {
    let config = json!({"email":email,"provider":"imap"});
    let draft = json!({"to":email,"body":"private words","mailProtection":mode});
    protect(&config, &draft, ring).unwrap()
}

#[test]
fn the_reader_is_told_who_signed_and_with_which_key() {
    let email = "person@example.test";
    for (ring, prefix, scheme) in [
        (smime_ring(email), "smime", "S/MIME"),
        (pgp_ring(email), "pgp", "OpenPGP"),
    ] {
        for encrypted in [false, true] {
            let mode = format!("{prefix}-{}", if encrypted { "encrypt" } else { "sign" });
            let state = trust::check(&wire(email, &mode, &ring), email, &ring).unwrap();
            assert_eq!(state["state"], "valid", "{mode}");
            assert_eq!(state["scheme"], scheme);
            assert_eq!(state["encrypted"], encrypted);
            assert_eq!(state["signer"], email);
            assert!(state["fingerprint"].as_str().unwrap().len() >= 40);
            assert_ne!(state["algorithm"], "");
            assert!(state["text"].as_str().unwrap().contains("private words"));
            assert!(state["certificate"].is_null());
        }
    }
    let plain = b"From: a@x.test\r\nSubject: Hi\r\n\r\nHello";
    assert!(trust::check(plain, email, &json!({})).is_none());
}

#[test]
fn an_unknown_signer_is_untrusted_until_the_certificate_is_pinned() {
    let email = "person@example.test";
    let raw = wire(email, "smime-sign", &smime_ring(email));
    let mut ring = json!({});
    let state = trust::check(&raw, "me@example.test", &ring).unwrap();
    assert_eq!(state["state"], "untrusted");
    let pem = state["certificate"].as_str().unwrap();
    assert!(!pem.contains("PRIVATE"));
    // The certificate is for its own address only.
    assert!(trust::change(&mut ring, "other@example.test", "S/MIME", "pin", pem).is_err());
    trust::change(&mut ring, email, "S/MIME", "pin", pem).unwrap();
    let state = trust::check(&raw, "me@example.test", &ring).unwrap();
    assert_eq!(state["state"], "valid");

    // An OpenPGP signature does not bring its key.
    let raw = wire(email, "pgp-sign", &pgp_ring(email));
    let state = trust::check(&raw, "me@example.test", &json!({})).unwrap();
    assert_eq!(state["state"], "untrusted");
    assert_eq!(state["fingerprint"], "");
}

#[test]
fn another_key_or_changed_text_never_looks_signed() {
    let email = "person@example.test";
    for (ring, other, mode) in [
        (smime_ring(email), smime_ring(email), "smime-sign"),
        (pgp_ring(email), pgp_ring(email), "pgp-sign"),
    ] {
        let raw = wire(email, mode, &ring);
        let state = trust::check(&raw, email, &other).unwrap();
        assert_eq!(state["state"], "mismatch", "{mode}");
        let changed = String::from_utf8(raw)
            .unwrap()
            .replace("private words", "changed words");
        for keys in [&ring, &json!({})] {
            let state = trust::check(changed.as_bytes(), "me@example.test", keys).unwrap();
            assert_ne!(state["state"], "valid", "{mode}");
            assert_eq!(state["text"], "", "{mode}");
        }
        let state = trust::check(changed.as_bytes(), email, &ring).unwrap();
        assert_eq!(state["state"], "mismatch", "{mode}");
    }
}

#[test]
fn mail_for_someone_else_is_locked() {
    let email = "person@example.test";
    for (ring, mode) in [
        (smime_ring(email), "smime-encrypt"),
        (pgp_ring(email), "pgp-encrypt"),
    ] {
        let state = trust::check(&wire(email, mode, &ring), "me@example.test", &json!({})).unwrap();
        assert_eq!(state["state"], "locked", "{mode}");
        assert_eq!(state["encrypted"], true);
        assert_eq!(state["signer"], "", "an unopened message names no signer");
        assert_eq!(state["text"], "");
    }
}

#[test]
fn an_expired_certificate_is_called_expired() {
    let email = "person@example.test";
    let pair = KeyPair::generate_rsa_for(&PKCS_RSA_SHA256, RsaKeySize::_2048).unwrap();
    let mut params = CertificateParams::default();
    params
        .subject_alt_names
        .push(SanType::Rfc822Name(email.try_into().unwrap()));
    params.not_after = rcgen::date_time_ymd(2001, 1, 1);
    let old = json!({(email): {"crt":params.self_signed(&pair).unwrap().pem()}});
    let raw = wire(email, "smime-sign", &smime_ring(email));
    let state = trust::check(&raw, "me@example.test", &old).unwrap();
    assert_eq!(state["state"], "expired");
    assert_eq!(trust::list(&old)[0]["expired"], true);
}

#[test]
fn a_revoked_key_signs_opens_and_encrypts_nothing() {
    let email = "person@example.test";
    for (mut ring, prefix, scheme) in [
        (smime_ring(email), "smime", "S/MIME"),
        (pgp_ring(email), "pgp", "OpenPGP"),
    ] {
        let raw = wire(email, &format!("{prefix}-sign"), &ring);
        let to = BTreeSet::from([email.to_owned()]);
        let mode = format!("{prefix}-encrypt");
        assert!(trust::uncovered(&ring, &to, &mode).is_empty());
        trust::change(&mut ring, email, scheme, "revoke", "").unwrap();
        let state = trust::check(&raw, "me@example.test", &ring).unwrap();
        assert_eq!(state["state"], "revoked", "{scheme}");
        assert_eq!(trust::uncovered(&ring, &to, &mode), [email]);
        assert!(trust::uncovered(&ring, &to, "").is_empty());
        let config = json!({"email":email,"provider":"imap"});
        let draft = json!({"to":email,"body":"x","mailProtection":mode});
        assert!(protect(&config, &draft, &ring).is_err());
        trust::change(&mut ring, email, scheme, "allow", "").unwrap();
        assert!(protect(&config, &draft, &ring).is_ok());
    }
}

#[test]
fn the_key_list_and_exported_files_hold_no_secret() {
    let email = "person@example.test";
    let mut ring = smime_ring(email);
    ring[email]["asc"] = pgp_ring(email)[email]["asc"].clone();
    let listed = trust::list(&ring);
    assert_eq!(listed.len(), 2);
    for key in &listed {
        assert_eq!(key["address"], email);
        assert_eq!(key["private"], true);
        assert!(!key.to_string().contains("PRIVATE KEY"));
    }
    for (scheme, ext, begins) in [
        ("S/MIME", "crt", "-----BEGIN CERTIFICATE"),
        ("OpenPGP", "asc", "-----BEGIN PGP PUBLIC KEY BLOCK"),
    ] {
        let (kind, text) = trust::export(&ring, email, scheme).unwrap();
        assert_eq!(kind, ext);
        assert!(text.starts_with(begins), "{scheme}");
        assert!(!text.contains("PRIVATE"));
        // An own key is not replaced by one from a message.
        assert!(trust::change(&mut ring, email, scheme, "pin", &text).is_err());
        trust::change(&mut ring, email, scheme, "remove", "").unwrap();
    }
    assert_eq!(ring, json!({}));
}

#[test]
fn files_tell_which_messages_to_check() {
    for (name, kind, hinted) in [
        ("smime.p7s", "application/octet-stream", true),
        (
            "x",
            "application/pkcs7-mime; smime-type=enveloped-data",
            true,
        ),
        ("x", "application/pgp-encrypted", true),
        ("report.pdf", "application/pdf", false),
    ] {
        let message = json!({"attachments":[{"name":name,"contentType":kind}]});
        assert_eq!(trust::hinted(&message), hinted, "{name} {kind}");
    }
    assert!(!trust::hinted(&json!({})));
}

#[test]
fn what_the_sender_forbids_is_refused() {
    use crate::provider::rights::{self, Act};
    let allowed = |m: &Value| {
        [Act::Forward, Act::Print, Act::Export].map(|act| rights::check(m, act).is_ok())
    };
    assert_eq!(allowed(&json!({"subject":"Hi"})), [true; 3]);
    assert!(rights::of(&json!({"subject":"Hi"})).is_none());
    assert_eq!(allowed(&json!({"isForwardAllowed":false})), [false; 3]);
    assert_eq!(
        allowed(&json!({"rights":{"isPrintAllowed":false}})),
        [true, false, true]
    );
    // Without its license a message is held to the strictest rights.
    let locked = json!({"attachments":[{"name":"message_v2.rpmsg","contentType":"application/octet-stream"}]});
    assert_eq!(allowed(&locked), [false; 3]);
    assert!(rights::of(&locked).unwrap().locked);

    let kept = rights::from_headers([
        ("Subject", "Hi"),
        ("content-class", "rpmsg.message"),
        (
            "msip_labels",
            "MSIP_Label_1f_Enabled=true; MSIP_Label_1f_Name=Confidential;",
        ),
    ])
    .unwrap();
    assert_eq!(kept, json!({"rpmsg":true,"label":"Confidential"}));
    assert!(rights::from_headers([(
        "msip_labels",
        "MSIP_Label_1f_Enabled=false; MSIP_Label_1f_Name=Old"
    )])
    .is_none());
    assert!(rights::from_headers([("Subject", "Do Not Forward")]).is_none());
    // A label alone limits nothing.
    let labelled = json!({"rights":{"label":"Confidential"}});
    assert_eq!(allowed(&labelled), [true; 3]);
    assert!(!rights::of(&labelled).unwrap().restricts());
}

#[test]
fn a_work_account_asks_exchange_to_protect_a_message() {
    use crate::provider::rights;
    let work = json!({"provider":"outlook","homeId":"user.organization","email":"me@example.test"});
    let label = "7f3a1c52-0b1d-4a55-9a55-2f6f4d0e1b11";
    let draft = json!({"to":"a@example.test","body":"x","rightsPolicy":"do-not-forward",
        "sensitivityLabel":label});
    delivery::validate(&work, &draft).unwrap();
    let mut msg = json!({});
    delivery::graph(&draft, &mut msg);
    assert_eq!(
        msg["internetMessageHeaders"],
        json!([{"name":rights::HEADER,"value":"do-not-forward"}])
    );
    let property = msg["singleValueExtendedProperties"][0]["value"]
        .as_str()
        .unwrap();
    assert!(property.contains(&format!("MSIP_Label_{label}_Enabled=true")));
    // Drafts of earlier versions say it in another way.
    assert_eq!(
        rights::requested(&json!({"doNotForward":true})),
        Some("do-not-forward")
    );
    assert_eq!(rights::requested(&json!({"doNotForward":false})), None);

    for (config, change) in [
        (json!({"provider":"imap"}), json!({})),
        (json!({"provider":"proton-native"}), json!({})),
        (json!({"provider":"outlook"}), json!({})),
        (work.clone(), json!({"rightsPolicy":"something else"})),
        (work.clone(), json!({"sensitivityLabel":"Confidential"})),
        (work.clone(), json!({"mailProtection":"pgp-sign"})),
    ] {
        let mut draft = draft.clone();
        for (key, value) in change.as_object().unwrap() {
            draft[key] = value.clone();
        }
        assert!(
            delivery::validate(&config, &draft).is_err(),
            "{config} {change}"
        );
    }
}

#[test]
fn an_option_taken_back_asks_for_no_protection() {
    use crate::provider::rights;
    for nothing in [json!(null), json!(""), json!(" \t"), json!(false)] {
        assert!(rights::unset(&nothing), "{nothing}");
        assert!(!rights::asks(
            &json!({"rightsPolicy":nothing,"sensitivityLabel":nothing})
        ));
    }
    for asked in [
        json!({"rightsPolicy":"encrypt-only"}),
        json!({"doNotForward":true}),
        json!({"sensitivityLabel":"7f3a1c52-0b1d-4a55-9a55-2f6f4d0e1b11"}),
    ] {
        assert!(rights::asks(&asked), "{asked}");
    }
}

#[test]
fn each_change_of_saved_keys_starts_a_new_generation() {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(&dir.path().join("profile")).unwrap();
    let email = "person@example.test";
    let account = store
        .connect_account(json!({"email":email,"provider":"imap","username":email}))
        .unwrap();
    let before = trust::generation();
    store
        .change_protection(&account, |ring| {
            *ring = pgp_ring(email);
            Ok(())
        })
        .unwrap();
    let after = trust::generation();
    assert!(after > before);
    store
        .change_protection(&account, |ring| {
            trust::change(ring, email, "OpenPGP", "revoke", "")
        })
        .unwrap();
    assert!(trust::generation() > after);
}
