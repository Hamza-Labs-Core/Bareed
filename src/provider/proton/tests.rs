use super::*;
use crate::{jobs, provider::fixtures, store::Store};
use pgp::{
    composed::{EncryptionCaps, KeyType, SecretKeyParamsBuilder, SubkeyParamsBuilder},
    crypto::ecc_curve::ECCCurve,
};
use rand::{
    rand_core::UnwrapErr,
    rngs::{StdRng, SysRng},
    SeedableRng,
};
fn challenge() -> Value {
    json!({"Code":1000,"Version":4,"Salt":"yKlc5/CvObfoiw==","Modulus":include_str!("test-modulus.asc"),"ServerEphemeral":B64.encode([7u8;256]),"SRPSession":"fixture"})
}
#[test]
fn srp_vector() {
    let info = challenge();
    let (_, client, server) = srp::proof(&info, "abc123", &[42; 256]).unwrap();
    assert_eq!(client, CLIENT);
    assert_eq!(server, SERVER);
    let mut invalid = info;
    invalid["Modulus"] = json!(include_str!("test-modulus.asc").replace("W2z5", "W2z6"));
    assert!(srp::proof(&invalid, "abc123", &[42; 256]).is_err());
}
pub(super) fn test_key(pass: &str) -> pgp::composed::SignedSecretKey {
    let sub = SubkeyParamsBuilder::default()
        .key_type(KeyType::ECDH(ECCCurve::Curve25519Legacy))
        .can_encrypt(EncryptionCaps::All)
        .passphrase(Some(pass.into()))
        .build()
        .unwrap();
    SecretKeyParamsBuilder::default()
        .key_type(KeyType::Ed25519Legacy)
        .can_certify(true)
        .can_sign(true)
        .primary_user_id("Test <test@example.test>".into())
        .passphrase(Some(pass.into()))
        .subkeys(vec![sub])
        .build()
        .unwrap()
        .generate(&mut StdRng::seed_from_u64(31))
        .unwrap()
}
fn config(base: &str) -> Value {
    json!({"provider":"proton-native","email":"test@example.test","homeId":"user","id":"a","testEnv":{"proton":base},"oauth":{"uid":"uid","accessToken":"old","refreshToken":"first","keyPass":"abc"}})
}
fn api(c: &Value) -> Client {
    Client::new(
        c,
        &Env {
            https_only: false,
            ..Default::default()
        },
    )
}
#[test]
fn refused_and_verification() {
    for code in [5003, 9001] {
        let (base, log) = fixtures::http(move |_| {
            (
                422,
                json!({"Code":code,"Details":{"HumanVerificationToken":"abc"}}).to_string(),
            )
        });
        let err = api(&config(&base))
            .get("/auth/v4/info")
            .unwrap_err()
            .to_string();
        assert!(if code == 5003 {
            err == REFUSED
        } else {
            err.contains("Incomplete Proton")
        });
        let log = log.lock().unwrap();
        let headers = log[0].headers.to_lowercase();
        assert!(
            headers.contains("x-pm-appversion: bareed_")
                && headers.contains("bareed/")
                && headers.contains("https://bareed.hamzalabs.dev")
        );
    }
}
#[test]
fn rotate_once_and_revoke() {
    let barrier = std::sync::Barrier::new(2);
    let (base, requests) = fixtures::http(move |r| {
        let result = match r.path.as_str() {
            "/core/v4/users" if r.headers.contains("Bearer old") => {
                barrier.wait();
                return (401, "{}".into());
            }
            "/core/v4/users" => json!({"Code":1000}),
            "/auth/v4/refresh" => {
                assert!(
                    r.headers.to_lowercase().contains("x-pm-uid: uid")
                        && !r.headers.to_lowercase().contains("authorization:")
                );
                json!({"Code":1000,"UID":"uid","AccessToken":"new","RefreshToken":"second"})
            }
            "/auth/v4" => json!({"Code":1000}),
            "/core/v4/labels?Type=1" | "/core/v4/labels?Type=3" => json!({"Code":1000,"Labels":[]}),
            "/core/v4/labels" => json!({"Code":1000}),
            "/mail/v4/filters" => json!({"Code":1000,"Filters":[]}),
            _ => return (404, "{}".into()),
        };
        (200, result.to_string())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();
    std::thread::scope(|scope| {
        for _ in 0..2 {
            let s = &store;
            scope.spawn(move || {
                jobs::execute(
                    s,
                    "a",
                    json!({"op":"rule-check","change":{"kind":"list"}}),
                )
                .unwrap();
            });
        }
    });
    assert_eq!(
        store.config("a").unwrap()["oauth"]["refreshToken"],
        "second"
    );
    assert!(!store
        .merge_credentials(
            "a",
            &json!({"oauth":{"refreshToken":"stale"}}),
            Some("first")
        )
        .unwrap());
    jobs::execute(&store, "a", json!({"op":"remove-account"})).unwrap();
    assert!(store.config("a").is_err());
    let requests = requests.lock().unwrap();
    assert_eq!(
        requests
            .iter()
            .filter(|r| r.path == "/auth/v4/refresh")
            .count(),
        1
    );
    assert!(requests
        .iter()
        .any(|r| r.method == "DELETE" && r.headers.contains("Bearer new")));
}
#[test]
fn folders_and_incremental_events() {
    let interrupted = std::sync::atomic::AtomicBool::new(false);
    let (base, log) = fixtures::http(move |r| {
        let mut reply = match r.path.as_str() {
            "/core/v4/users" => json!({}),
            "/core/v4/labels?Type=3" => json!({"Labels":[{"ID":"work","Name":"Work"}]}),
            "/core/v4/labels?Type=1" => json!({"Labels":[{"ID":"tag","Name":"Blue"}]}),
            "/core/v4/events/latest" => json!({"EventID":"one"}),
            "/mail/v4/messages"
                if r.body.contains("\"LabelID\":\"5\"") && !r.body.contains("EndID") =>
            {
                let messages = (0..100)
                    .map(
                        |i| json!({"ID":format!("m{i}"),"Time":1700000000,"LabelIDs":["work","5"]}),
                    )
                    .collect::<Vec<_>>();
                json!({"Messages":messages})
            }
            "/mail/v4/messages" if r.body.contains("\"LabelID\":\"5\"") => {
                if !interrupted.swap(true, std::sync::atomic::Ordering::Relaxed) {
                    return (403, json!({"Code":403}).to_string());
                }
                json!({"Messages":[{"ID":"msg","Subject":"secret","Time":1700000000,"LabelIDs":["work","tag","5","10"]}]})
            }
            "/mail/v4/messages" => json!({"Messages":[]}),
            "/core/v4/events/one" => json!({"EventID":"two","More":1}),
            "/core/v4/events/two" => json!({"EventID":"three","More":0}),
            "/core/v4/events/three" => {
                json!({"EventID":"four","Messages":[{"Action":0,"ID":"msg"}]})
            }
            _ => return (404, "{}".into()),
        };
        reply["Code"] = json!(1000);
        (200, reply.to_string())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();
    assert!(jobs::execute(&store, "a", json!({"op":"sync"})).is_err());
    assert_eq!(store.cursors("a").unwrap()["proton"]["end"], "m99");
    drop(store);
    let store = Store::open(tmp.path()).unwrap();
    jobs::execute(&store, "a", json!({"op":"sync"})).unwrap();
    assert!(store.remote_id("a", "m0").unwrap().is_some());
    let id = store.remote_id("a", "msg").unwrap().unwrap();
    let msg = store.record("a", "Mail", &id).unwrap();
    assert_eq!(msg["folder"], "work");
    assert_eq!(msg["categories"], json!(["Blue"]));
    assert_eq!(msg["flagged"], true);
    for folder in ["5", "10"] {
        assert_eq!(
            store
                .mail("a", folder, "secret", 0, false, false, &|| false)
                .unwrap()
                .len(),
            1
        );
    }
    let patch = json!({"body":{"content":"fresh"},"protonSignature":"Signature verified"});
    store.cache_proton_body("a", &id, "msg", &patch).unwrap();
    assert_eq!(
        store.record("a", "Mail", &id).unwrap()["body"]["content"],
        "fresh"
    );
    assert_eq!(store.cursors("a").unwrap()["proton"], "three");
    jobs::execute(&store, "a", json!({"op":"sync"})).unwrap();
    assert!(store.remote_id("a", "msg").unwrap().is_none());
    assert!(store.cache_proton_body("a", &id, "msg", &patch).is_err());
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.path.ends_with("/latest"))
            .count(),
        1
    );
}

#[test]
fn actions_and_empty_respect_folder_membership() {
    let (base, log) = fixtures::http(|r| {
        let headers = r.headers.to_ascii_lowercase();
        assert!(headers.contains("x-pm-appversion: bareed_"));
        let result = match r.path.as_str() {
            "/core/v4/labels?Type=1" => json!({"Code":1000,"Labels":[{"Name":"Blue","ID":"tag"}]}),
            "/mail/v4/messages" => {
                assert_eq!(r.method, "POST");
                assert!(headers.contains("x-http-method-override: get"));
                json!({"Code":1000,"Messages":[{"ID":"trash","LabelIDs":["3"]},{"ID":"moved","LabelIDs":["0"]}]})
            }
            "/mail/v4/messages/read"
            | "/mail/v4/messages/unread"
            | "/mail/v4/messages/label"
            | "/mail/v4/messages/unlabel"
            | "/mail/v4/messages/delete"
                if r.method == "PUT" =>
            {
                json!({"Code":1000})
            }
            _ => return (404, "{}".into()),
        };
        (200, result.to_string())
    });
    let api = api(&config(&base));
    for (action, value, route, label) in [
        ("mark read", "", "read", ""),
        ("mark unread", "", "unread", ""),
        ("flag", "", "label", "10"),
        ("unflag", "", "unlabel", "10"),
        ("move", "3", "label", "3"),
        ("delete", "", "label", "3"),
        ("categorize", "Blue", "label", "tag"),
        ("uncategorize", "Blue", "unlabel", "tag"),
    ] {
        api.apply("m", &json!({"type":action,"value":value}))
            .unwrap();
        let log = log.lock().unwrap();
        let req = log.last().unwrap();
        assert_eq!(req.method, "PUT");
        assert_eq!(req.path, format!("/mail/v4/messages/{route}"));
        let body: Value = serde_json::from_str(&req.body).unwrap();
        assert_eq!(body["IDs"], json!(["m"]));
        assert_eq!(val(&body, "/LabelID"), label);
    }
    assert!(api.purge("0", None).is_err());
    assert!(api.purge("3", Some("moved")).is_err());
    api.purge("3", None).unwrap();
    let log = log.lock().unwrap();
    let deletes = log
        .iter()
        .filter(|r| r.path.ends_with("/delete"))
        .collect::<Vec<_>>();
    assert_eq!(deletes.len(), 1);
    assert_eq!(
        serde_json::from_str::<Value>(&deletes[0].body).unwrap()["CurrentLabelID"],
        "3"
    );
    assert_eq!(
        serde_json::from_str::<Value>(&deletes[0].body).unwrap()["IDs"],
        json!(["trash"])
    );
}
const CLIENT:&str="6QPZujeP7F4td6FhNih+HGkL5JNXrzIIfd/qiOlNVayydgRr5xC+QCPeqDpyAx0lkRvM6AkQfNi3ty+JovWs6Hmy+c9SoKkXB/DKObdKVHj0SSFCLrFMTl9/e4DJy4ENcqg0r7imXbUUp3f3YpDnhHeGHCtb+RYa9eqQ6CPOfKNvUFGvUIGEAsFN9MPTbAPp2FurXBE5+8wEYSfC4vW9gnhoMtNcIUA+2zqwMV2KEd8zApcYIOWEFnktzRCwa2k60pfIXOsb8jZyvv/auXFoo+oohgdN4OWPafHnypH0dPCOlDvz5emrOoj+8bT0+7zdcKwH09dtCyp3gf0g8jqGNw==";
const SERVER:&str="xnPjKuGkZO2pnu5yFiCM1aGzFjpHPA8AfF75JBTs1xkhPMz4FWuUn9/5XzjO/DPvOtHmW2rZJXrLDDEyxWViNnrAsxPq/IpbsvHFTACRHMMF3hqKDt5QD5ovPcZuERwL4b4JibLdabnvr6Ghyhin33KScI8EDxCZi3T/ub2FefqMtNB80vU/ix8A594WbyJuPpLyIAHiSXW2OF3aYZvOfi67qcyWaHSIiRsqgW9eUFwSn4Y66PJLva8o0Ti3k2u/qXttY3DsB4FBO8sGaxrsgcNu/ctABGJVMN2eYSfwn8gKevF9/92KKScjNZi93px01NLOhKpkLRCsiAuM1EGfXw==";
#[test]
fn login_unlock_sign_and_send() {
    let hash = srp::hash("mailbox", &[0; 16]).unwrap();
    let secret = test_key(&hash[29..]);
    let armored = secret.to_armored_string(Default::default()).unwrap();
    let public = secret
        .to_public_key()
        .to_armored_string(Default::default())
        .unwrap();
    let key = json!({"ID":"key","Primary":1,"Active":1,"PrivateKey":armored});
    let user = json!({"User":{"ID":"user","Keys":[key]}});
    let mut plain = secret;
    plain
        .primary_key
        .remove_password(&pgp::types::Password::from(&hash[29..]))
        .unwrap();
    let mut rng = UnwrapErr(SysRng);
    let mut encrypted = pgp::composed::MessageBuilder::from_bytes("", b"verified text".to_vec())
        .seipd_v1(&mut rng, pgp::crypto::sym::SymmetricKeyAlgorithm::AES256);
    let pk = plain.to_public_key();
    // Modern address keys use an encrypted token with a detached user signature.
    let mut token = pgp::composed::MessageBuilder::from_bytes("", hash.as_bytes()[29..].to_vec())
        .seipd_v1(&mut rng, pgp::crypto::sym::SymmetricKeyAlgorithm::AES256);
    token
        .encrypt_to_key(&mut rng, &pk.public_subkeys[0].key)
        .unwrap();
    let mut address_key = key.clone();
    address_key["Token"] = json!(token
        .to_armored_string(&mut rng, Default::default())
        .unwrap());
    let signature = pgp::composed::DetachedSignature::sign_binary_data(
        &mut rng,
        &plain.primary_key,
        &pgp::types::Password::empty(),
        pgp::crypto::hash::HashAlgorithm::Sha256,
        &hash.as_bytes()[29..],
    )
    .unwrap();
    address_key["Signature"] = json!(signature.to_armored_string(Default::default()).unwrap());
    encrypted
        .encrypt_to_key(&mut rng, &pk.public_subkeys[0].key)
        .unwrap();
    encrypted.compression(pgp::types::CompressionAlgorithm::ZIP);
    encrypted.sign(
        &plain.primary_key,
        pgp::types::Password::empty(),
        pgp::crypto::hash::HashAlgorithm::Sha256,
    );
    encrypted.sign(
        &plain.primary_key,
        pgp::types::Password::empty(),
        pgp::crypto::hash::HashAlgorithm::Sha256,
    );
    let body = encrypted
        .to_armored_string(&mut rng, Default::default())
        .unwrap();
    let users = user.clone();
    let (base, log) = fixtures::http(move |r| {
        let mut result = match r.path.as_str() {
            "/auth/v4/info" => challenge(),
            "/auth/v4" => {
                let data: Value = serde_json::from_str(&r.body).unwrap();
                assert_eq!(data["ClientProof"], CLIENT);

                json!({"UID":"uid","ServerProof":SERVER,"AccessToken":"access","RefreshToken":"refresh","PasswordMode":2,"2FA":{"Enabled":1}})
            }
            "/auth/v4/2fa" => {
                assert!(r.body.contains("654321"));
                json!({})
            }
            "/core/v4/users" => user.clone(),
            "/core/v4/keys/salts" => {
                json!({"KeySalts":[{"ID":"key","KeySalt":B64.encode([0;16])}]})
            }
            "/core/v4/addresses" => {
                json!({"Addresses":[{"ID":"address","Send":1,"Status":1,"Email":"test@example.test","DisplayName":"حمزة العلي","Keys":[address_key]}]})
            }
            "/core/v4/labels?Type=1" | "/core/v4/labels?Type=3" => json!({"Labels":[]}),
            "/mail/v4/messages/m" => {
                json!({"Message":{"Sender":{"Address":"rotated@example.test"},"Body":body}})
            }
            "/mail/v4/messages" => {
                let draft: Value = serde_json::from_str(&r.body).unwrap();
                assert_eq!(draft["Message"]["AddressID"], "address");
                // Proton sends under the address's display name, Arabic included.
                assert_eq!(draft["Message"]["Sender"]["Name"], "حمزة العلي");
                assert!(draft["AttachmentKeyPackets"].is_object());
                json!({"Message":{"ID":"draft"}})
            }
            "/mail/v4/attachments" => {
                assert!(
                    r.body.contains("KeyPackets")
                        && r.body.contains("DataPacket")
                        && r.body.contains("Signature")
                );
                assert!(!r.body.contains("private attachment"));
                assert!(r
                    .body
                    .contains("name=\"Disposition\"\r\n\r\nattachment\r\n"));
                json!({"Attachment":{"ID":"file"}})
            }
            "/mail/v4/messages/draft" if r.method == "PUT" => {
                json!({"Message":{"ID":"draft","Attachments":[{"ID":"old"}]}})
            }
            "/mail/v4/attachments/old?MessageID=draft" if r.method == "DELETE" => json!({}),
            "/mail/v4/messages/draft" if r.body.contains("lost@example.test") => {
                return (0, String::new())
            }
            "/mail/v4/messages/draft" if r.body.contains("reject@example.test") => {
                return (422, json!({"Code":2001}).to_string())
            }
            "/mail/v4/messages/draft" => {
                let request: Value = serde_json::from_str(&r.body).unwrap();
                for p in request["Packages"].as_array().unwrap() {
                    if p["Type"] == 4 {
                        let data = B64.decode(val(p, "/Body")).unwrap();
                        let key = B64.decode(val(p, "/BodyKey/Key")).unwrap();
                        let clear = pgp::composed::Message::from_bytes(&data[..])
                            .unwrap()
                            .decrypt_with_session_key(pgp::composed::PlainSessionKey::V3_4 {
                                sym_alg: pgp::crypto::sym::SymmetricKeyAlgorithm::AES256,
                                key: key.into(),
                            })
                            .unwrap();
                        assert!(!clear.is_signed());
                    }
                }
                json!({"Sent":{"ID":"sent"}})
            }
            p if p.starts_with("/core/v4/keys?Email=keyless") => {
                json!({"RecipientType":1,"Keys":[]})
            }
            p if p.starts_with("/core/v4/keys?Email=inline") => {
                json!({"RecipientType":2,"Keys":[{"Flags":3,"PublicKey":public}]})
            }
            p if p.starts_with("/core/v4/keys?Email=rotated") => {
                json!({"RecipientType":1,"Keys":[{"Flags":1,"PublicKey":public}]})
            }
            p if p.starts_with("/core/v4/keys?Email=outside") => {
                json!({"RecipientType":2,"Keys":[]})
            }
            p if p.starts_with("/core/v4/keys?Email=") => {
                json!({"RecipientType":1,"Keys":[{"Flags":3,"PublicKey":public}]})
            }
            _ => return (404, "{}".into()),
        };
        result["Code"] = json!(1000);
        (200, result.to_string())
    });
    let c = json!({"testEnv":{"proton":base},"email":"test","password":"abc123"});
    let mut api = api(&c);
    api.prompt = Some(|kind, _| {
        Ok(Zeroizing::new(
            match kind {
                "totp" => "654321",
                "mailbox" => "mailbox",
                _ => panic!(),
            }
            .into(),
        ))
    });
    let saved = api.login(&c).unwrap();
    assert!(!saved.to_string().contains("mailbox") && !saved.to_string().contains("abc123"));
    let m = api.fetch(&users, "m", false).unwrap();
    assert_eq!(m["protonSignature"], "Signature verified");
    assert_eq!(m["body"]["content"], "verified text");
    assert!(api.lookup("rotated@example.test", true).is_err());
    let draft = json!({"to":"test@example.test","subject":"Subject","body":"private message","protonDraft":"draft"});
    assert_eq!(
        api.submit(&users, &draft, false).unwrap()["protonDraft"],
        "draft"
    );
    for email in ["test@example.test", "outside@example.test"] {
        api.submit(
            &users,
            &json!({"to":email,"subject":"Subject","body":"private message","attachments":[
                {"name":"test.txt","contentType":"text/plain","contentBytes":B64.encode("private attachment")}
            ]}),
            true,
        )
        .unwrap();
    }
    let err = api
        .submit(
            &users,
            &json!({"to":"lost@example.test","body":"check delivery"}),
            true,
        )
        .unwrap_err();
    assert!(err.is::<Uncertain>());
    let rejected = api
        .submit(&users, &json!({"to":"reject@example.test"}), true)
        .unwrap_err();
    assert!(rejected.is::<crate::provider::smtp::Permanent>());
    assert!(api
        .submit(&users, &json!({"to":"keyless@example.test"}), true)
        .is_err());
    // An answer to a meeting never goes from another address than invited.
    let answer = |from: &str| json!({"to":"test@example.test","body":"Accepted","fromAddress":from});
    assert!(api
        .submit(&users, &answer("invited@example.test"), true)
        .unwrap_err()
        .is::<crate::provider::smtp::Permanent>());
    api.submit(&users, &answer("TEST@example.test"), true).unwrap();
    api.submit(&users,&json!({"to":"outside@example.test, inline@example.test, TEST@example.test","cc":"test@example.test","body":"text","html":"<b>text</b>","attachments":[{"name":"test.txt","contentBytes":B64.encode("private attachment"),"isInline":true}]}),true).unwrap();
    let last: Value = serde_json::from_str(&log.lock().unwrap().last().unwrap().body).unwrap();
    let mixed = last["Packages"].as_array().unwrap();
    assert_eq!(mixed.len(), 3);
    assert_eq!(
        mixed
            .iter()
            .map(|p| p["Type"].as_u64().unwrap())
            .collect::<Vec<_>>(),
        [1, 4, 8]
    );
    assert_eq!(mixed[2]["MIMEType"], "text/plain");
    assert!(mixed[2].get("BodyKey").is_none());
    assert!(mixed[0]["Addresses"]
        .as_object()
        .unwrap()
        .values()
        .next()
        .unwrap()["AttachmentKeyPackets"]["file"]
        .is_string());
    assert!(mixed[1]["AttachmentKeys"]["file"]["Key"].is_string());
    let recipient = &mixed[2]["Addresses"]["inline@example.test"];
    assert!(recipient["AttachmentKeyPackets"]["file"].is_string());
    let mut packet = B64.decode(val(recipient, "/BodyKeyPacket")).unwrap();
    packet.extend(B64.decode(val(&mixed[2], "/Body")).unwrap());
    let mut msg = pgp::composed::Message::from_bytes(&packet[..])
        .unwrap()
        .decrypt(&pgp::types::Password::from(&hash[29..]), &plain)
        .unwrap();
    let mut text = String::new();
    std::io::Read::read_to_string(&mut msg, &mut text).unwrap();
    assert_eq!(text, "text");
    msg.verify(&pk.primary_key).unwrap();
    assert_eq!(mixed[0]["Addresses"].as_object().unwrap().len(), 1);
    assert_ne!(mixed[0]["Body"], mixed[1]["Body"]);
    let requests = log.clone();
    let log = log.lock().unwrap();
    assert_eq!(
        log.iter()
            .filter(|r| r.path.ends_with("/draft") && r.body.contains("lost@example.test"))
            .count(),
        1
    );
    let pkgs: Vec<_> = log
        .iter()
        .filter(|r| {
            r.path.ends_with("/draft")
                && r.method == "POST"
                && !r.body.contains("lost@example.test")
                && !r.body.contains("reject@example.test")
                && !r.body.contains("inline@example.test")
        })
        .map(|r| serde_json::from_str::<Value>(&r.body).unwrap()["Packages"][0].clone())
        .collect();
    // The two messages with a file, then the answer to a meeting.
    assert_eq!(pkgs.len(), 3);
    assert!(pkgs[0]["BodyKey"].is_null());
    assert!(pkgs[0]["Addresses"]["test@example.test"]["AttachmentKeyPackets"]["file"].is_string());
    assert!(pkgs[1]["AttachmentKeys"]["file"]["Key"].is_string());
    assert_eq!(pkgs[1]["Addresses"]["outside@example.test"]["Type"], 4);
    assert!(pkgs[1]["BodyKey"]["Key"].is_string());
    let mut bytes = B64
        .decode(
            pkgs[0]["Addresses"]["test@example.test"]["BodyKeyPacket"]
                .as_str()
                .unwrap(),
        )
        .unwrap();
    bytes.extend(B64.decode(pkgs[0]["Body"].as_str().unwrap()).unwrap());
    let mut clear = pgp::composed::Message::from_bytes(&bytes[..])
        .unwrap()
        .decrypt(&pgp::types::Password::from(&hash[29..]), &plain)
        .unwrap();
    let mut text = String::new();
    std::io::Read::read_to_string(&mut clear, &mut text).unwrap();
    assert_eq!(text, "private message");
    clear.verify(&pk.primary_key).unwrap();
    drop(log);
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let mut account = config(&base);
    account["oauth"] = saved["oauth"].clone();
    store.save_config("a", &account).unwrap();
    let before = requests.lock().unwrap().len();
    let result = jobs::execute(
        &store,
        "a",
        json!({"op":"send","body":{"to":"reject@example.test","body":"attempt","subject":"first"}}),
    )
    .unwrap();
    assert_ne!(result["uncertain"], true);
    let id = required(&result, "/draftId").unwrap();
    let mut saved = store.record("a", "drafts", &id).unwrap();
    assert_eq!(saved["protonDraft"], "draft");
    saved["to"] = json!("outside@example.test");
    let result = jobs::execute(&store, "a", json!({"op":"send","body":saved})).unwrap();
    assert_eq!(result["ok"], true, "{result}");
    assert_eq!(
        requests.lock().unwrap()[before..]
            .iter()
            .filter(|r| r.method == "POST" && r.path == "/mail/v4/messages")
            .count(),
        1
    );
}

// ProtonMail/go-srp srp_test.go TestSRPauth, math/rand seed 42.
#[test]
fn official_go_srp_vector() {
    let mut info = challenge();
    info["ServerEphemeral"]=json!("l13IQSVFBEV0ZZREuRQ4ZgP6OpGiIfIjbSDYQG3Yp39FkT2B/k3n1ZhwqrAdy+qvPPFq/le0b7UDtayoX4aOTJihoRvifas8Hr3icd9nAHqd0TUBbkZkT6Iy6UpzmirCXQtEhvGQIdOLuwvy+vZWh24G2ahBM75dAqwkP961EJMh67/I5PA5hJdQZjdPT5luCyVa7BS1d9ZdmuR0/VCjUOdJbYjgtIH7BQoZs+KacjhUN8gybu+fsycvTK3eC+9mCN2Y6GdsuCMuR3pFB0RF9eKae7cA6RbJfF1bjm0nNfWLXzgKguKBOeF3GEAsnCgK68q82/pq9etiUDizUlUBcA==");
    let a=B64.decode("sZJW0Jr9ysC6dIn/J+1va1fjqD8CFsHUDkFE8/1HiUlhEI5lFzhuBSuOgiYjyQU/J15wKeGydFtawi3copbncXAcHKEA2ge2LGlfiC3N2gDhhygQDL79/hJXW0ngw3uu88TG4wztipcWBmJ4WkZDqjyQPO1CihBRp4IbiK6vCxuOx6LPeVV8h6IuzgSsGt0TrI9tVOrrHP5PjD7W6D6EutxM42+9S57ngY50TuWCb57aj+EpGfn0HbQCvHXTYT8IWAebcODLGoQ1hYhMFNbADFulOw2fnwx6YZtCdk2b199Snd0JupI+NNnJCVLyhBRbn+hytEufu5cbv2Sxln+MUw==").unwrap().try_into().unwrap();
    let (_, client, server) = srp::proof(&info, "abc123", &a).unwrap();
    assert_eq!(client,"Qb+1+jEqHRqpJ3nEJX2FEj0kXgCIWHngO0eT4R2Idkwke/ceCIUmQa0RfTYU53ybO1AVergtb7N0W/3bathdHT9FAHhy0vDGQDg/yPnuUneqV76NuU+pQHnO83gcjmZjDq/zvRRSD7dtIORRK97xhdR9W9bG5XRGr2c9Zev40YVcXgUiNUG/0zHSKQfEhUpMKxdauKtGC+dZnZzU6xaU0qvulYEsraawurRf0b1VXwohM6KE52Fj5xlS2FWZ3Mg0WIOC5KW5ziI6QirEUDK2pH/Rxvu4HcW9aMuppUmHk9Bm6kdg99o3vl0G7OgmEI7y6iyEYmXqH44XGORJ2sDMxQ==");
    assert_eq!(server,"SLCSIClioSAtozauZZzcJuVPyY+MjnxfJSgEe9y6RafgjlPqnhQTZclRKPGsEhxVyWan7PIzhL+frPyZNaE1QaV5zbqz1yf9RXpGyTjZwU3FuVCJpkhp6iiCK3Wd2SemxawFXC06dgAdJ7I3HKvfkXeMANOUUh5ofjnJtXg42OGp4x1lKoFcH+IbB/CvRNQCmRTyhOiBJmZyUFwxHXLT/h+PlD0XSehcyybIIBIsscQ7ZPVPxQw4BqlqoYzTjjXPJxLxeQUQm2g9bPzT+izuR0VOPDtjt+dXrWny90k2nzS0Bs2YvNIqbJn1aQwFZr42p/O1I9n5S3mYtMgGk/7b1g==");
}

#[test]
fn verification_replays_only_challenged_request() {
    for (path, method) in [
        ("/auth/v4/info", "captcha"),
        ("/mail/v4/messages/draft", "email"),
    ] {
        let (base, requests) = fixtures::http(move |r| {
            if r.path == "/core/v4/users/code" {
                assert!(r.body.contains("dest@example.test"));
                return (200, json!({"Code":1000}).to_string());
            }
            assert_eq!(r.path, path);
            let headers = r.headers.to_lowercase();
            if !headers.contains("x-pm-human-verification-token:") {
                return (422,json!({"Code":9001,"Details":{"HumanVerificationMethods":[method],"HumanVerificationToken":"challenge","WebUrl":"https://verify.proton.me/challenge"}}).to_string());
            }
            assert!(headers.contains(&format!("x-pm-human-verification-token-type: {method}")));
            assert!(headers.contains(if method == "captcha" {
                "token: solved"
            } else {
                "token: dest@example.test:123456"
            }));
            (200, json!({"Code":1000}).to_string())
        });
        let mut client = api(&config(&base));
        client.prompt = Some(|kind, _| {
            Ok(Zeroizing::new(
                match kind {
                    "captcha" => "solved",
                    "address" => "dest@example.test",
                    "email" => "123456",
                    _ => panic!(),
                }
                .into(),
            ))
        });
        client.request("POST", path, json!({"test":1})).unwrap();
        let requests = requests.lock().unwrap();
        assert_eq!(
            requests.first().unwrap().body,
            requests.last().unwrap().body
        );
    }
    for bad in [
        "http://verify.proton.me",
        "https://verify.proton.me.attacker.test",
        "https://verify.proton.me@attacker.test",
        "https://verify.proton.me:9443/",
    ] {
        assert!(!crate::proton_prompt::allowed(bad))
    }
}

#[test]
fn forged_server_proof_is_rejected_before_credentials() {
    let (base, log) = fixtures::http(|r| {
        (
            200,
            if r.path.ends_with("info") {
                challenge()
            } else {
                json!({"Code":1000,"ServerProof":"forged"})
            }
            .to_string(),
        )
    });
    let mut c = config(&base);
    c["password"] = json!("abc123");
    assert!(api(&c)
        .login(&c)
        .unwrap_err()
        .to_string()
        .contains("server proof"));
    assert_eq!(log.lock().unwrap().len(), 2);
}

#[test]
fn expired_revoke_and_mid_operation_refresh() {
    for op in ["revoke", "folder"] {
        let (base, log) = fixtures::http(|r| {
            if r.path == "/auth/v4/refresh" {
                assert!(r.headers.to_lowercase().contains("x-pm-uid: uid"));
                return (
                    200,
                    json!({"Code":1000,"UID":"uid","AccessToken":"new","RefreshToken":"second"})
                        .to_string(),
                );
            }
            if r.path != "/core/v4/users" && r.headers.contains("Bearer old") {
                return (401, "{}".into());
            }
            (200, json!({"Code":1000,"Labels":[]}).to_string())
        });
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        store.save_config("a", &config(&base)).unwrap();
        let req = if op == "revoke" {
            json!({"op":"remove-account"})
        } else {
            json!({"op":"folder","body":{"name":"work"}})
        };
        let answer = jobs::execute(&store, "a", req).unwrap();
        assert!(answer["notice"].is_null());
        let log = log.lock().unwrap();
        assert_eq!(
            log.iter().filter(|r| r.path.ends_with("refresh")).count(),
            1
        );
        assert!(log.last().unwrap().headers.contains("Bearer new"));
    }
}
#[test]
fn local_draft_survives_offline_and_removal_warns() {
    let (base, _) = fixtures::http(|_| (503, "{}".into()));
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();
    let saved =
        jobs::execute(&store, "a", json!({"op":"draft","body":{"body":"offline"}})).unwrap();
    assert!(
        saved["draftId"].is_string() && saved["revision"].is_number(),
        "{saved}"
    );
    let again=jobs::execute(&store,"a",json!({"op":"draft","body":{"id":saved["draftId"],"revision":saved["revision"],"body":"edited"}})).unwrap();
    assert_eq!(again["draftId"], saved["draftId"]);
    assert!(
        jobs::execute(&store, "a", json!({"op":"remove-account"})).unwrap()["notice"].is_string()
    );
}

#[test]
fn partial_events_reload_metadata_and_remove_missing_messages() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let changed = AtomicBool::new(false);
    let (base, _) = fixtures::http(move |r| {
        let mut payload = match r.path.as_str() {
            "/core/v4/users" => json!({}),
            "/core/v4/labels?Type=3" if changed.load(Ordering::Relaxed) => {
                json!({"Labels":[{"ID":"new","Name":"Work"}]})
            }
            "/core/v4/labels?Type=1" | "/core/v4/labels?Type=3" => json!({"Labels":[]}),
            "/core/v4/events/start" => {
                changed.store(true, Ordering::Relaxed);
                json!({"EventID":"end","Labels":[{"ID":"new"}],"Messages":[{"ID":"one","Action":2,"Message":{"Time":1,"LabelIDs":["0"]}},{"ID":"two","Action":3,"Message":{"LabelIDsAdded":["new"]}},{"ID":"gone","Action":3}]})
            }
            "/mail/v4/messages/gone" => return (422, json!({"Code":2501}).to_string()),
            "/mail/v4/messages/one" | "/mail/v4/messages/two" => {
                json!({"Message":{"ID":r.path.rsplit('/').next(),"Time":1700000000,"Subject":"kept","Sender":{"Address":"sender@test.example"},"ConversationID":"conversation","LabelIDs":["new","7","0"],"NumAttachments":2}})
            }
            _ => return (404, "{}".into()),
        };
        payload["Code"] = json!(1000);
        (200, payload.to_string())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();
    store.set_cursor("a", "proton", &json!("start")).unwrap();
    store
        .merge_remote(
            "a",
            "gone",
            &json!({"folder":"0","remote":"gone","subject":"old","protonBody":true}),
            &[],
        )
        .unwrap();
    for id in ["one", "two"] {
        seed_cached(&store, id, false);
    }
    jobs::execute(&store, "a", json!({"op":"sync"})).unwrap();
    for remote in ["one", "two"] {
        let id = store.remote_id("a", remote).unwrap().unwrap();
        let m = store.record("a", "Mail", &id).unwrap();
        assert_eq!(m["folder"], "new");
        check_cache(&m, remote == "two");
        assert_eq!(m["subject"], "kept");
        assert_eq!(m["conversationId"], "conversation");
        assert_eq!(m["hasAttachments"], true);
        assert_eq!(m["protonSent"], true);
    }
    assert!(store.remote_id("a", "gone").unwrap().is_none());
}

#[test]
fn refresh_rebuild_retries_stale_page_and_prunes_deleted_folder() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let pages = AtomicUsize::new(0);
    let (base, log) = fixtures::http(move |r| {
        let mut v = match r.path.as_str() {
            "/core/v4/users" => json!({}),
            "/core/v4/events/before" => json!({"Refresh":1}),
            "/core/v4/events/latest" => json!({"EventID":"now"}),
            "/core/v4/events/now" => json!({"EventID":"after","Messages":[{"ID":"m2","Action":0}]}),
            "/core/v4/labels?Type=3" | "/core/v4/labels?Type=1" => json!({"Labels":[]}),
            "/mail/v4/messages" if r.body.contains("\"LabelID\":\"5\"") => {
                let query: Value = serde_json::from_str(&r.body).unwrap();
                let headers = r.headers.to_ascii_lowercase();
                assert_eq!(r.method, "POST");
                assert!(headers.contains("x-http-method-override: get"));
                assert!(headers.contains(concat!("x-pm-appversion: bareed_", env!("CARGO_PKG_VERSION"))));
                assert_eq!(query["Sort"], "ID");
                assert!(query.get("Page").is_none());
                match pages.fetch_add(1, Ordering::SeqCst) {
                    0 => json!({"Stale":1}),
                    1 => {
                        json!({"Messages":(0..100).map(|i|json!({"ID":format!("m{i}"),"LabelIDs":["5","0"],"Time":123456})).collect::<Vec<_>>()})
                    }
                    _ => {
                        assert_eq!(query["EndID"], "m99");
                        // m2 disappeared after the first page. The boundary is inclusive.
                        json!({"Messages":[{"ID":"m99","LabelIDs":["5","0"],"Time":123456},{"ID":"m100","LabelIDs":["5","0"],"Time":123456}]})
                    }
                }
            }
            "/mail/v4/messages" => json!({"Messages":[]}),
            _ => return (404, "{}".into()),
        };
        v["Code"] = json!(1000);
        (200, v.to_string())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let mut c = config(&base);
    c["folders"] = json!([{"id":"deleted","name":"Old"}]);
    store.save_config("a", &c).unwrap();
    store.set_cursor("a", "proton", &json!("before")).unwrap();
    store
        .merge_remote(
            "a",
            "old",
            &json!({"folder":"deleted","remote":"old","protonBody":true}),
            &[],
        )
        .unwrap();
    seed_cached(&store, "m0", true);
    seed_cached(&store, "m1", false);
    jobs::execute(&store, "a", json!({"op":"sync"})).unwrap();
    for remote in ["m0", "m1"] {
        let id = store.remote_id("a", remote).unwrap().unwrap();
        check_cache(&store.record("a", "Mail", &id).unwrap(), remote == "m1");
    }
    assert!(store.remote_id("a", "old").unwrap().is_none());
    assert!(store.remote_id("a", "m2").unwrap().is_none());
    assert!(store.remote_id("a", "m100").unwrap().is_some());
    assert_eq!(
        log.lock()
            .unwrap()
            .iter()
            .filter(|r| r.path.ends_with("Type=3"))
            .count(),
        2
    );
}

fn seed_cached(store: &Store, id: &str, draft: bool) {
    store
        .merge_remote(
            "a",
            id,
            &json!({"remote":id,"folder":"8","isDraft":draft,"protonBody":true,
        "body":{"content":"old"},"html":"old","pictureHtml":"old","attachments":[{"name":"old"}],
        "attachmentsSkipped":true,"protonSignature":"old"}),
            &[],
        )
        .unwrap();
}

fn check_cache(msg: &Value, present: bool) {
    for field in [
        "body",
        "html",
        "pictureHtml",
        "attachments",
        "attachmentsSkipped",
        "protonSignature",
    ] {
        assert_eq!(!msg[field].is_null(), present, "{field}");
    }
}

#[test]
fn choose_embedded_captcha() {
    let mut client = api(&config("http://127.0.0.1:1"));
    client.prompt = Some(|kind, input| match kind {
        "choose" => {
            assert_eq!(input, "captcha,email,sms");
            Ok(Zeroizing::new("captcha".into()))
        }
        "captcha" => {
            assert!(matches!(
                input,
                "https://verify.proton.me/?methods=captcha&token=a%26b&embed=true"
                    | "https://verify.proton.me/challenge?id=123&embed=true"
            ));
            Ok(Zeroizing::new("answer".into()))
        }
        _ => panic!(),
    });
    for web in [
        Value::Null,
        json!("https://verify.proton.me/challenge?embed=false&id=123"),
    ] {
        let (method,token) = client.verify_human(&json!({"HumanVerificationToken":"a&b","HumanVerificationMethods":["email","sms","captcha"],"WebUrl":web})).unwrap();
        assert_eq!(method, "captcha");
        assert_eq!(&*token, "answer");
    }
}

#[test]
fn reader_waits_for_lifecycle_and_cancels_before_io() {
    use std::sync::{
        atomic::{AtomicU64, Ordering},
        mpsc, Arc,
    };
    use std::time::Duration;
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let lock = jobs::account_lock(tmp.path(), "a");
    let removing = lock.write().unwrap();
    let epoch = Arc::new(AtomicU64::new(1));
    let (tx, rx) = mpsc::channel();
    std::thread::scope(|scope| {
        scope.spawn(|| {
            let mut record = json!({"protonBody":true,"remote":"m"});
            tx.send(None).unwrap();
            let err = jobs::proton_body(&store, "a", &mut record, Some((&epoch, 1))).unwrap_err();
            tx.send(Some(err.to_string())).unwrap();
        });
        assert_eq!(rx.recv().unwrap(), None);
        assert!(rx.recv_timeout(Duration::from_millis(100)).is_err());
        epoch.store(2, Ordering::Release);
        drop(removing);
        assert_eq!(rx.recv().unwrap().as_deref(), Some("Selection changed."));
    });
}

#[test]
fn inspection_proton_details_no_files_or_unlock() {
    let (base, log) = fixtures::http(|r| {
        let mut reply = match r.path.as_str() {
            "/mail/v4/messages/m" => json!({"Message":{"Header":"From: sender@example.test\r\nMessage-ID: <outer@example.test>",
                "Attachments":[{"ID":"must-not-download"}]}}),
            _ => return (404, "{}".into()),
        };
        reply["Code"] = json!(1000);
        (200, reply.to_string())
    });
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();
    store.merge_remote("a", "m", &json!({"folder":"0","size":54321}), &[]).unwrap();
    let id = store.remote_id("a", "m").unwrap().unwrap();
    let details = jobs::execute(&store, "a", json!({"op":"message-details","id":id}));
    let calls = log.lock().unwrap();
    assert_eq!(calls.iter().map(|r| r.path.as_str()).collect::<Vec<_>>(), ["/mail/v4/messages/m"]);
    assert_eq!(details.unwrap()["size"], 54321);
}

#[test]
fn fetch_encrypted_attachments_and_signed_mime() {
    use pgp::{
        composed::{DetachedSignature, MessageBuilder},
        crypto::{hash::HashAlgorithm, sym::SymmetricKeyAlgorithm},
        packet::PacketParser,
        ser::Serialize,
        types::Password,
    };
    let mut key = test_key("abc");
    let private = json!({"ID":"key","Primary":1,"Active":1,"PrivateKey":key.to_armored_string(Default::default()).unwrap()});
    let users = json!({"User":{"Keys":[private]}});
    key.primary_key
        .remove_password(&Password::from("abc"))
        .unwrap();
    let public = key.to_public_key();
    let armored = public.to_armored_string(Default::default()).unwrap();
    let encrypt = |bytes: &[u8]| {
        let mut rng = UnwrapErr(SysRng);
        let mut builder = MessageBuilder::from_bytes("", bytes.to_vec())
            .seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
        builder
            .encrypt_to_key(&mut rng, &public.public_subkeys[0].key)
            .unwrap();
        builder.to_vec(&mut rng).unwrap()
    };
    let sign = |bytes: &[u8]| {
        DetachedSignature::sign_binary_data(
            &mut UnwrapErr(SysRng),
            &key.primary_key,
            &Password::empty(),
            HashAlgorithm::Sha256,
            bytes,
        )
        .unwrap()
    };
    let bytes = b"attachment";
    let raw = encrypt(bytes);
    let packet = PacketParser::new(&raw[..])
        .next()
        .unwrap()
        .unwrap()
        .to_bytes()
        .unwrap();
    let data = raw.strip_prefix(&packet[..]).unwrap().to_vec();
    let file = json!({"Name":"file.txt","ID":"file","MIMEType":"text/plain","KeyPackets":B64.encode(&packet),
        "EncSignature":B64.encode(encrypt(&sign(bytes).to_bytes().unwrap()))});
    let part = "Content-Type: text/plain\r\n\r\nverified text";
    let signature = sign(part.as_bytes())
        .to_armored_string(Default::default())
        .unwrap();
    let mime = format!("Content-Type: multipart/signed; boundary=b; protocol=\"application/pgp-signature\"\r\n\r\n--b\r\n{part}\r\n--b\r\nContent-Type: application/pgp-signature\r\n\r\n  {signature}\r\n--b--\r\n");
    let encrypt_bytes = |text: &[u8]| {
        let mut rng = UnwrapErr(SysRng);
        let mut builder = MessageBuilder::from_bytes("", text.to_vec())
            .seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
        builder
            .encrypt_to_key(&mut rng, &public.public_subkeys[0].key)
            .unwrap();
        builder
            .to_armored_string(&mut rng, Default::default())
            .unwrap()
    };
    let latin = encrypt_bytes(b"caf\xe9");
    let body = |text: &str| encrypt_bytes(text.as_bytes());
    let valid = body(&mime);
    let invalid = body(&mime.replace("verified text", "changed text"));
    let unsigned = body("<b>hello</b>");
    let inner = body(&format!("From: other@example.test\r\nDate: Wed, 9 Dec 2026 13:00:00 +0000\r\nMessage-ID: <inner@example.test>\r\nReceived: from inner.example.test by relay.example.test; Wed, 9 Dec 2026 13:00:00 +0000\r\n{mime}"));
    let user_response = users.clone();
    let (base, _) = fixtures::http_bytes(move |r| {
        let mut result = match r.path.as_str() {
            "/core/v4/users" => user_response.clone(),
            "/core/v4/addresses" => {
                json!({"Addresses":[{"ID":"a","Email":"test@example.test","Status":1,"Send":1,"Keys":[private]}]})
            }
            "/mail/v4/attachments/file" => return (200, vec![], data.clone()),
            "/mail/v4/messages/cp" => json!({"Message":{"MIMEType":"text/plain","Body":latin,"Header":"From: sender@example.test\r\nContent-Type : text/plain; charset=windows-1256\r\nContent-Transfer-Encoding : base64"}}),
            "/mail/v4/messages/huge" => json!({"Message":{"MIMEType":"text/plain","Body":latin,"Attachments":[{"ID":"huge","Size":34000000}]}}),
            "/mail/v4/messages/latin" => json!({"Message":{"MIMEType":"text/plain","Body":latin,"Header":"From: sender@example.test"}}),
            "/mail/v4/messages/nested" => json!({"Message":{"MIMEType":"message/rfc822","Body":inner,
                "Header":"Authentication-Results: mail.proton.me; dkim=none; dkim=pass; compauth=fail\r\nReceived: from outer.example.test by mail.proton.me; Wed, 9 Dec 2026 09:00:00 +0000\r\nFrom: sender@example.test"}}),
            "/mail/v4/messages/inner" => json!({"Message":{"MIMEType":"multipart/signed","Body":inner,
                "Header":"From: sender@example.test\r\nDate: Wed, 9 Dec 2026 09:00:00 +0000\r\nMessage-ID: <outer@example.test>"}}),
            "/mail/v4/messages/auth" => json!({"Message":{"MIMEType":"text/html","Body":unsigned,
                "Header":"Authentication-Results: mail.proton.me; dkim=pass\r\nFrom: sender@example.test"}}),
            "/mail/v4/messages/files" => {
                json!({"Message":{"Sender":{"Address":"test@example.test"},"Attachments":[file],
                    "Body":unsigned,"MIMEType":"text/html","Header":"From: test@example.test\r\nSubject: Test\r\nContent-Type: application/pgp-encrypted"}})
            }
            "/mail/v4/messages/good" | "/mail/v4/messages/bad" | "/mail/v4/messages/unsigned" => {
                let (content, kind) = if r.path.ends_with("good") {
                    (&valid, "multipart/signed")
                } else if r.path.ends_with("bad") {
                    (&invalid, "multipart/signed")
                } else {
                    (&unsigned, "Text/HTML")
                };
                json!({"Message":{"Sender":{"Address":"test@example.test"},"Body":content,"MIMEType":kind}})
            }
            p if p.starts_with("/core/v4/keys?Email=test") => {
                json!({"RecipientType":1,"Keys":[{"Flags":3,"PublicKey":"broken"},{"Flags":3,"PublicKey":armored}]})
            }
            _ => return (404, vec![], vec![]),
        };
        result["Code"] = json!(1000);
        (200, vec![], serde_json::to_vec(&result).unwrap())
    });
    let client = api(&config(&base));
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();
    let inspect = |remote: &str| {
        store.merge_remote("a", remote, &json!({"folder":"0","policyEvidenceVersion":1}), &[]).unwrap();
        let id = store.remote_id("a", remote).unwrap().unwrap();
        jobs::execute(&store, "a", json!({"op":"message-details","id":id})).unwrap()
    };
    let cp = client.source(&users,"cp",false).unwrap().unwrap();
    let hdr = String::from_utf8_lossy(&cp);
    let huge = client.source(&users,"huge",false);
    assert!(hdr.contains("windows-1256") && !hdr.contains("Encoding :") && matches!(huge,Ok(None)),"{hdr} {huge:?}");
    let latin = client.source(&users, "latin", true);
    store.merge_remote("a","nested",&json!({"folder":"0","policyEvidenceVersion":crate::pictures::POLICY_EVIDENCE_VERSION}), &[]).unwrap();
    let nested = jobs::execute(&store, "a",json!({"op":"message-details","id":store.remote_id("a","nested").unwrap().unwrap()})).unwrap();
    assert!(latin.is_ok() && nested["hops"].to_string().contains("outer.example.test") && nested["auth"]["dkim"] == "pass" && nested["auth"]["compauth"].is_null(),
        "Latin-1 error={:?}, nested={nested}",latin.as_ref().err());
    let attached = client.source(&users, "nested", true).unwrap().unwrap();
    let outer = mail_parser::MessageParser::default().parse(&attached).unwrap();
    assert_eq!(outer.received_all().count(),1);
    assert_eq!(outer.from().unwrap().first().unwrap().address(),Some("sender@example.test"));
    let latin = latin.unwrap().unwrap();
    let decoded = mail_parser::MessageParser::default().parse(&latin).unwrap();
    assert!(decoded.body_text(0).unwrap().contains("café"));
    let identity = inspect("inner");
    let auth = inspect("auth");
    let exported = client.source(&users, "inner", true).unwrap().unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&exported).unwrap();
    let from_count = parsed.headers_raw().filter(|(name, _)| name.eq_ignore_ascii_case("From")).count();
    assert!(identity["fields"][0] == "sender@example.test" && identity["fields"][7] == "<outer@example.test>"
        && identity["fields"][5].as_str().unwrap().contains("09:00")
        && !identity["hops"].to_string().contains("inner.example.test") && from_count == 1 && auth["auth"]["dkim"] == "pass",
        "identity={identity}, top-level From count={from_count}, stale evidence chips={}", auth["auth"]);
    let cached = store.remote_id("a","auth").unwrap().unwrap();
    assert_eq!(store.record("a","Mail",&cached).unwrap()["policyEvidenceVersion"], crate::pictures::POLICY_EVIDENCE_VERSION);
    let (events, result) = crate::provider::tests::run_with(
        json!({"config":config(&base), "op":"message-source", "remote":"good"}), &[]);
    result.unwrap();
    let nested = B64.decode(events[0]["source"].as_str().unwrap()).unwrap();
    assert!(nested.windows(mime.len()).any(|w| w == mime.as_bytes()));
    use mail_parser::MimeHeaders;
    let parsed = mail_parser::MessageParser::default().parse(&nested).unwrap();
    assert_eq!(parsed.parts[1].content_type().unwrap().subtype(), Some("signed"));
    let decrypted = client.source(&users, "files", true).unwrap().unwrap();
    let parsed = mail_parser::MessageParser::default().parse(&decrypted).unwrap();
    assert_eq!(parsed.subject(), Some("Test"));
    assert!(parsed.body_html(0).unwrap().contains("hello"));
    assert_eq!(parsed.attachment(0).unwrap().contents(), bytes);
    let files = client.fetch(&users, "files", true).unwrap();
    assert_eq!(
        files["attachments"][0]["protonSignature"],
        "Signature verified"
    );
    assert_eq!(files["attachments"][0]["contentBytes"], B64.encode(bytes));
    for (id, status) in [
        ("good", "Signature verified"),
        ("bad", "Invalid signature"),
        ("unsigned", "Unsigned"),
    ] {
        let msg = client.fetch(&users, id, false).unwrap();
        assert_eq!(msg["protonSignature"], status, "{id}");
        if id == "unsigned" {
            assert!(val(&msg, "/html").contains("hello"));
        }
    }
}

#[test]
fn junk_actions_move_to_spam_and_reconcile_refusals_and_gone() {
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Mutex,
    };
    let mode = std::sync::Arc::new(Mutex::new("ok".to_owned()));
    let mode_http = mode.clone();
    let sync_pass = AtomicUsize::new(0);
    let (base, log) = fixtures::http(move |r| {
        let m = mode_http.lock().unwrap().clone();
        let mut reply = match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/core/v4/users") => json!({}),
            ("GET", "/core/v4/labels?Type=3") | ("GET", "/core/v4/labels?Type=1") => {
                json!({"Labels":[]})
            }
            ("GET", "/core/v4/events/latest") => json!({"EventID":"ev1"}),
            ("POST", "/mail/v4/messages") if r.body.contains("\"LabelID\":\"5\"") => {
                json!({"Messages":[{"ID":"m1","Subject":"Offer","Time":1700000000,"Sender":{"Address":"spammer@bad.test"},"LabelIDs":["0","5"]}]})
            }
            ("POST", "/mail/v4/messages") => json!({"Messages":[]}),
            ("GET", "/core/v4/events/ev1") => {
                if sync_pass.fetch_add(1, Ordering::SeqCst) == 0 {
                    json!({"EventID":"ev2","More":0})
                } else {
                    json!({"EventID":"ev2","More":0})
                }
            }
            ("GET", "/core/v4/events/ev2") => {
                json!({"EventID":"ev3","More":0,"Messages":[{"ID":"m2","Action":1,"Message":{"ID":"m2","Subject":"Second Offer","Time":1700000100,"Sender":{"Address":"spammer@bad.test"},"LabelIDs":["0","5"]}}]})
            }
            ("PUT", "/mail/v4/messages/label") => {
                let body: Value = serde_json::from_str(&r.body).unwrap();
                if m == "refuse" {
                    json!({"Responses":[{"ID":body["IDs"][0],"Response":{"Code":2000,"Error":"Cannot label spam"}}]})
                } else if m == "gone" {
                    return (422, json!({"Code":2501}).to_string());
                } else {
                    json!({"Responses":[{"ID":body["IDs"][0],"Response":{"Code":1000}}]})
                }
            }
            ("GET", "/mail/v4/messages/m1") => {
                json!({"Message":{"ID":"m1","Time":1700000000,"Subject":"Offer","Sender":{"Address":"spammer@bad.test"},"LabelIDs":["0","5"],"Unread":0}})
            }
            ("GET", "/mail/v4/messages/m2") => {
                return (422, json!({"Code":2501}).to_string());
            }
            _ => return (404, "{}".into()),
        };
        reply["Code"] = json!(1000);
        (200, reply.to_string())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();

    // Initial sync brings m1 into Inbox ("0") and sets Spam ("4") as role "junk".
    jobs::execute(&store, "a", json!({"op":"sync"})).unwrap();
    assert_eq!(store.junk_folder("a").unwrap().as_deref(), Some("4"));
    let id1 = store.remote_id("a", "m1").unwrap().unwrap();
    assert_eq!(store.record("a", "Mail", &id1).unwrap()["folder"], "0");

    // 1. Mark Junk -> moves locally to "4" (excluded from All Mail "5") and labels "4" on Proton.
    store
        .mail_action("a", &id1, crate::junk::move_to("4", Some("junk")))
        .unwrap();
    assert_eq!(store.record("a", "Mail", &id1).unwrap()["folder"], "4");
    assert!(store
        .mail("a", "5", "", 0, false, false, &|| false)
        .unwrap()
        .is_empty());
    let cfg = store.config("a").unwrap();
    jobs::drain_at(&store, "a", &cfg, 100).unwrap();
    assert_eq!(store.queue_count("a", &id1).unwrap(), 0);
    assert!(!store.has_keys("pending-message", "a"));
    {
        let reqs = log.lock().unwrap();
        let last = reqs.iter().rev().find(|r| r.path == "/mail/v4/messages/label").unwrap();
        let body: Value = serde_json::from_str(&last.body).unwrap();
        assert_eq!(body, json!({"IDs":["m1"],"LabelID":"4"}));
    }

    // 2. Mark Not junk -> moves back to Inbox ("0") and restores All Mail ("5") membership.
    store
        .mail_action("a", &id1, json!({"type":"move","value":"0","report":"notJunk"}))
        .unwrap();
    jobs::drain_at(&store, "a", &cfg, 101).unwrap();
    assert_eq!(store.record("a", "Mail", &id1).unwrap()["folder"], "0");
    assert_eq!(
        store.mail("a", "5", "", 0, false, false, &|| false).unwrap().len(),
        1
    );
    {
        let reqs = log.lock().unwrap();
        let last = reqs.iter().rev().find(|r| r.path == "/mail/v4/messages/label").unwrap();
        let body: Value = serde_json::from_str(&last.body).unwrap();
        assert_eq!(body, json!({"IDs":["m1"],"LabelID":"0"}));
    }

    // 3. Block sender is refused in virtual views ("5" All Mail, "10" Starred), works from Inbox ("0").
    for virtual_view in ["5", "10"] {
        let err = jobs::execute(
            &store,
            "a",
            json!({"op":"sender","body":{"address":"spammer@bad.test","list":"blocked","folder":virtual_view,"messages":[id1]}}),
        )
        .unwrap_err()
        .to_string();
        assert!(err.contains("Block sender isn't available"), "{virtual_view}: {err}");
    }
    let blocked = jobs::execute(
        &store,
        "a",
        json!({"op":"sender","body":{"address":"spammer@bad.test","list":"blocked","folder":"0","messages":[id1]}}),
    )
    .unwrap();
    assert!(val(&blocked, "/status").contains("moved 1 message to Junk"));
    assert_eq!(store.record("a", "Mail", &id1).unwrap()["folder"], "4");

    // 4. Sync drains the blocked-sender move AND filters incoming m2 from blocked sender to "4".
    jobs::execute(&store, "a", json!({"op":"sync"})).unwrap();
    let id2 = store.remote_id("a", "m2").unwrap().unwrap();
    assert_eq!(store.record("a", "Mail", &id2).unwrap()["folder"], "4");
    jobs::drain_at(&store, "a", &cfg, 102).unwrap();
    assert_eq!(store.queue_count("a", &id2).unwrap(), 0);

    // 5. Never block sender moves m1 out of Spam ("4") back to Inbox ("0").
    let trusted = jobs::execute(
        &store,
        "a",
        json!({"op":"sender","body":{"address":"spammer@bad.test","list":"safe","folder":"4","messages":[id1]}}),
    )
    .unwrap();
    assert!(val(&trusted, "/status").contains("Moved back to the inbox"));
    jobs::drain_at(&store, "a", &cfg, 103).unwrap();
    assert_eq!(store.record("a", "Mail", &id1).unwrap()["folder"], "0");

    // 6. Refused move on Proton reconciles via locate back to server folder ("0") and clears queue.
    *mode.lock().unwrap() = "refuse".into();
    store
        .mail_action("a", &id1, crate::junk::move_to("4", Some("junk")))
        .unwrap();
    let err = jobs::drain_at(&store, "a", &cfg, 104).unwrap_err().to_string();
    assert!(err.contains("refused"), "{err}");
    assert_eq!(store.record("a", "Mail", &id1).unwrap()["folder"], "0");
    assert_eq!(store.queue_count("a", &id1).unwrap(), 0);
    assert!(!store.has_keys("pending-message", "a"));

    // 7. Gone (422 Code 2501) on Proton reconciles via locate and deletes the missing local copy.
    *mode.lock().unwrap() = "gone".into();
    store
        .mail_action("a", &id2, json!({"type":"move","value":"0","report":"notJunk"}))
        .unwrap();
    let gone_err = jobs::drain_at(&store, "a", &cfg, 105).unwrap_err().to_string();
    assert!(gone_err.contains("deleted on the server first"), "{gone_err}");
    assert!(store.mail_record("a", &id2).unwrap().is_none());
    assert!(!store.has_keys("pending", "a"));
    assert!(!store.has_keys("pending-message", "a"));
    assert!(!store.has_keys("dirty", "a"));
}

#[test]
fn folder_job_pauses_for_review_and_preserves_barrier_with_junk_and_removal() {
    let (base, _) = fixtures::http(|r| {
        let mut reply = match r.path.as_str() {
            "/core/v4/users" => json!({}),
            "/core/v4/labels?Type=3" | "/core/v4/labels?Type=1" => json!({"Labels":[]}),
            _ => return (404, "{}".into()),
        };
        reply["Code"] = json!(1000);
        (200, reply.to_string())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let mut c = config(&base);
    c["folders"] = json!([
        {"id":"0","name":"Inbox","role":"inbox"},
        {"id":"3","name":"Trash","role":"trash","verified":true},
        {"id":"4","name":"Spam","role":"junk","verified":true}
    ]);
    store.save_config("a", &c).unwrap();
    store
        .folder_coverage("a", "0", &json!({"read":true,"move":true,"writable":true}))
        .unwrap();
    store
        .folder_coverage("a", "3", &json!({"read":true,"move":true,"writable":true}))
        .unwrap();
    store
        .merge_remote(
            "a",
            "fj1",
            &json!({"folder":"0","remote":"fj1","subject":"Barrier","protonBody":true}),
            &[],
        )
        .unwrap();
    let id = store.remote_id("a", "fj1").unwrap().unwrap();

    // Queue a folder job (move Inbox -> Trash) and then a Junk move on the same message.
    let snap = store.folder_snapshot("a").unwrap();
    let mut job = jobs::execute(
        &store,
        "a",
        json!({"op":"folder-check","body":{"incarnation":snap["incarnation"],"revision":snap["revision"],"folder":"provider:0","offline":true}}),
    )
    .unwrap();
    assert_eq!(job["phase"], "confirm");
    job = jobs::execute(&store, "a", json!({"op":"folder-confirm","body":job})).unwrap();
    while job["more"] == true {
        job = jobs::execute(&store, "a", json!({"op":"folder-step","body":job})).unwrap();
    }
    store
        .mail_action("a", &id, crate::junk::move_to("4", Some("junk")))
        .unwrap();
    assert_eq!(store.queue_count("a", &id).unwrap(), 2);

    // Sync removal while a folder-job item is queued must NOT delete or mark recheck.
    store.remove_remote("a", "0", "fj1").unwrap();
    assert!(store.mail_record("a", &id).unwrap().is_some());
    assert!(store.rechecks("a").unwrap().is_empty());

    // Draining sends bulk to Proton's queue_with, which answers Review and pauses the job
    // without dropping either the folder-job item or the queued Junk move.
    let cfg = store.config("a").unwrap();
    let err = jobs::drain_at(&store, "a", &cfg, 500).unwrap_err().to_string();
    assert!(err.contains("Review"), "{err}");
    assert_eq!(store.queue_count("a", &id).unwrap(), 2);
    assert!(store.has_keys("pending-message", "a"));
    assert!(store.has_keys("folder-job", "a"));
    let actions = store.queued_actions("a", &id).unwrap();
    assert!(actions[0]["job"].is_string());
    assert_eq!(actions[1]["value"], "4");
}

#[test]
fn discarding_failed_proton_reconciliation_keeps_targeted_lookup_and_fixes_drift() {
    use std::sync::atomic::{AtomicBool, Ordering};
    let lookup_ok = std::sync::Arc::new(AtomicBool::new(false));
    let lookup_ok_http = lookup_ok.clone();
    let (base, log) = fixtures::http(move |r| {
        let mut reply = match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/core/v4/users") => json!({}),
            ("GET", "/core/v4/labels?Type=3") | ("GET", "/core/v4/labels?Type=1") => {
                json!({"Labels":[]})
            }
            ("GET", "/core/v4/events/latest") => json!({"EventID":"ev1"}),
            ("POST", "/mail/v4/messages") if r.body.contains("\"LabelID\":\"5\"") => {
                json!({"Messages":[{"ID":"m1","Subject":"Inbox note","Time":1700000000,"Sender":{"Address":"friend@x.test"},"LabelIDs":["0","5"],"Unread":0}]})
            }
            ("POST", "/mail/v4/messages") => json!({"Messages":[]}),
            ("GET", "/core/v4/events/ev1") => json!({"EventID":"ev2","More":0}),
            // Incremental sync returns no message events because m1 never changed on Proton.
            ("GET", "/core/v4/events/ev2") => json!({"EventID":"ev3","More":0,"Messages":[]}),
            ("PUT", "/mail/v4/messages/label") => {
                json!({"Responses":[{"ID":"m1","Response":{"Code":2000,"Error":"Cannot move to spam"}}]})
            }
            ("GET", "/mail/v4/messages/m1") => {
                if !lookup_ok_http.load(Ordering::Relaxed) {
                    return (503, "{}".into());
                }
                json!({"Message":{"ID":"m1","Time":1700000000,"Subject":"Inbox note","Sender":{"Address":"friend@x.test"},"LabelIDs":["0","5"],"Unread":0}})
            }
            _ => return (404, "{}".into()),
        };
        reply["Code"] = json!(1000);
        (200, reply.to_string())
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();

    // Initial sync brings m1 into Inbox ("0").
    jobs::execute(&store, "a", json!({"op":"sync"})).unwrap();
    let id = store.remote_id("a", "m1").unwrap().unwrap();
    assert_eq!(store.record("a", "Mail", &id).unwrap()["folder"], "0");

    // 1. User marks m1 as Junk ("4"). Proton refuses the move AND follow-up lookup fails (503).
    // Local copy is now drifted in Spam ("4") and marked unplaced.
    store
        .mail_action("a", &id, crate::junk::move_to("4", Some("junk")))
        .unwrap();
    let cfg = store.config("a").unwrap();
    let err = jobs::drain_at(&store, "a", &cfg, 100).unwrap_err().to_string();
    assert!(err.contains("refused"), "{err}");
    assert_eq!(store.record("a", "Mail", &id).unwrap()["folder"], "4");
    assert_eq!(store.unplaced_count("a").unwrap(), 1);

    // 2. User chooses "Discard waiting changes".
    // Must clear the user-visible unplaced state while retaining a targeted `discarded` recheck.
    let res = jobs::execute(
        &store,
        "a",
        json!({"op":"placement","body":{"message":id,"discard":true}}),
    )
    .unwrap();
    assert_eq!(res["ok"], true);
    assert_eq!(store.unplaced_count("a").unwrap(), 0);
    assert_eq!(store.recheck_note("a", &id).unwrap()["discarded"], true);
    assert!(store.rechecks("a").unwrap().contains(&id));

    // 3. Proton's lookup recovers, while incremental event sync returns no changes for m1.
    // Next sync runs the targeted lookup and restores m1 from Spam ("4") back to Inbox ("0").
    lookup_ok.store(true, Ordering::Relaxed);
    jobs::execute(&store, "a", json!({"op":"sync"})).unwrap();
    assert_eq!(store.record("a", "Mail", &id).unwrap()["folder"], "0");
    assert_eq!(
        store.mail("a", "5", "", 0, false, false, &|| false).unwrap().len(),
        1,
        "m1 restored to All Mail too"
    );
    assert!(store.rechecks("a").unwrap().is_empty());
    assert!(!store.has_keys("dirty", "a"));
    assert!(!store.has_keys("pending", "a"));
    assert!(!store.has_keys("pending-message", "a"));
    assert!(
        log.lock().unwrap().iter().any(|r| r.method == "GET" && r.path == "/mail/v4/messages/m1"),
        "targeted Proton lookup must have run"
    );
}

#[test]
fn incomplete_proton_locate_keeps_recheck_and_unread_state() {
    use std::sync::atomic::{AtomicUsize, Ordering};
    let locate_stage = std::sync::Arc::new(AtomicUsize::new(0));
    let locate_stage_http = locate_stage.clone();
    let (base, _) = fixtures::http(move |r| {
        let mut reply = match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/core/v4/users") => json!({}),
            ("GET", "/core/v4/labels?Type=3") | ("GET", "/core/v4/labels?Type=1") => {
                json!({"Labels":[]})
            }
            ("GET", "/core/v4/events/latest") => json!({"EventID":"ev1"}),
            ("POST", "/mail/v4/messages") if r.body.contains("\"LabelID\":\"5\"") => {
                json!({"Messages":[{"ID":"m1","Subject":"Unread note","Time":1700000000,"Sender":{"Address":"a@x.test"},"LabelIDs":["0","5"],"Unread":1}]})
            }
            ("POST", "/mail/v4/messages") => json!({"Messages":[]}),
            ("GET", "/core/v4/events/ev1") => json!({"EventID":"ev2","More":0}),
            ("PUT", "/mail/v4/messages/label") => {
                json!({"Responses":[{"ID":"m1","Response":{"Code":2000,"Error":"Cannot move to spam"}}]})
            }
            ("GET", "/mail/v4/messages/m1") => match locate_stage_http.load(Ordering::SeqCst) {
                // Stage 0: omits Unread -> must be treated as unsure, never settled as read.
                0 => json!({"Message":{"ID":"m1","Time":1700000000,"LabelIDs":["0","5"]}}),
                // Stage 1: empty LabelIDs -> must be treated as unsure, never settled to All Mail.
                1 => json!({"Message":{"ID":"m1","Time":1700000000,"LabelIDs":[],"Unread":1}}),
                // Stage 2: complete authoritative reply with Unread: 1 and Starred ("10").
                _ => json!({"Message":{"ID":"m1","Time":1700000000,"LabelIDs":["0","5","10"],"Unread":1}}),
            },
            _ => return (404, "{}".into()),
        };
        reply["Code"] = json!(1000);
        (200, reply.to_string())
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();
    jobs::execute(&store, "a", json!({"op":"sync"})).unwrap();
    let id = store.remote_id("a", "m1").unwrap().unwrap();
    assert_eq!(store.record("a", "Mail", &id).unwrap()["isRead"], false);

    // Move unread m1 to Spam ("4"); Proton refuses and locate returns reply missing Unread.
    store
        .mail_action("a", &id, crate::junk::move_to("4", Some("junk")))
        .unwrap();
    let cfg = store.config("a").unwrap();
    let err = jobs::drain_at(&store, "a", &cfg, 100).unwrap_err().to_string();
    assert!(err.contains("refused"), "{err}");

    // Recheck marker and unread state must remain intact (NOT settled as read).
    assert!(store.rechecks("a").unwrap().contains(&id), "recheck must remain after missing Unread");
    assert_eq!(store.unplaced_count("a").unwrap(), 1);
    let after_missing_unread = store.record("a", "Mail", &id).unwrap();
    assert_eq!(after_missing_unread["isRead"], false, "unread message must not flip to read");
    assert_eq!(after_missing_unread["folder"], "4", "existing local folder must remain unchanged");

    // Stage 1: empty LabelIDs must also keep recheck and existing local state unchanged.
    locate_stage.store(1, Ordering::SeqCst);
    let _ = jobs::drain_at(&store, "a", &cfg, 10_000);
    assert!(store.rechecks("a").unwrap().contains(&id), "recheck must remain after empty LabelIDs");
    let after_empty_labels = store.record("a", "Mail", &id).unwrap();
    assert_eq!(after_empty_labels["isRead"], false);
    assert_eq!(after_empty_labels["folder"], "4");

    // Stage 2: complete reply settles folder back to Inbox ("0"), preserves unread, applies flag, clears recheck.
    locate_stage.store(2, Ordering::SeqCst);
    jobs::drain_at(&store, "a", &cfg, 100_000).unwrap();
    assert!(store.rechecks("a").unwrap().is_empty());
    let settled = store.record("a", "Mail", &id).unwrap();
    assert_eq!(settled["folder"], "0");
    assert_eq!(settled["isRead"], false);
    assert_eq!(settled["flagged"], true);
}
#[test]
fn folder_pane_commands_rewrite_proton_folders() {
    let (base, log) = fixtures::http(|r| {
        let result = match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/core/v4/labels?Type=3") => json!({"Code":1000,"Labels":[
                {"ID":"f1","Name":"Trips","Path":"Trips","Color":"#123456","ParentID":null},
                {"ID":"f2","Name":"Home","Path":"Home","Color":"#654321","ParentID":null}]}),
            ("GET", "/core/v4/labels?Type=1") => json!({"Code":1000,"Labels":[]}),
            _ => json!({"Code":1000}),
        };
        (200, result.to_string())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();
    for req in [
        json!({"op":"folder","body":{"name":"Hotels","parent":"f1"}}),
        json!({"op":"folder-rename","body":{"id":"f1","name":"Travel"}}),
        json!({"op":"folder-move","body":{"id":"f1","parent":"f2"}}),
        json!({"op":"folder-delete","body":{"id":"f2","permanent":true}}),
    ] {
        jobs::execute(&store, "a", req.clone()).unwrap_or_else(|e| panic!("{req}: {e}"));
    }
    let writes: Vec<(String, String, Value)> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method != "GET" && r.path.starts_with("/core/v4/labels"))
        .map(|r| (r.method.clone(), r.path.clone(), serde_json::from_str(&r.body).unwrap_or(Value::Null)))
        .collect();
    assert_eq!(writes.len(), 4, "{writes:?}");
    assert_eq!((writes[0].0.as_str(), writes[0].2["ParentID"].as_str()), ("POST", Some("f1")));
    assert_eq!((writes[1].0.as_str(), writes[1].1.as_str()), ("PUT", "/core/v4/labels/f1"));
    // A rename keeps the folder's colour and place.
    assert_eq!(writes[1].2, json!({"Name":"Travel","Color":"#123456","ParentID":null}));
    assert_eq!(writes[2].2["ParentID"], "f2");
    assert_eq!((writes[3].0.as_str(), writes[3].1.as_str()), ("DELETE", "/core/v4/labels/f2"));
    // A system folder has no label to change.
    let refused = jobs::execute(&store, "a", json!({"op":"folder-rename","body":{"id":"0","name":"Mine"}}));
    assert!(refused.is_err());
}

#[test]
fn proton_native_refuses_if_empty_folder_delete_without_deleting_label() {
    let (base, log) = fixtures::http(|r| {
        let result = match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/core/v4/labels?Type=3") => json!({"Code":1000,"Labels":[
                {"ID":"f1","Name":"Trips","Path":"Trips","Color":"#123456","ParentID":null}]}),
            ("GET", "/core/v4/labels?Type=1") => json!({"Code":1000,"Labels":[]}),
            _ => json!({"Code":1000}),
        };
        (200, result.to_string())
    });
    let (_, res) = crate::provider::tests::run_with(
        json!({"config":config(&base),"op":"folder-delete","id":"f1","permanent":true,"ifEmpty":true}),
        &[],
    );
    assert!(res.is_err(), "native Proton must refuse ifEmpty deletion");
    let deletes: Vec<_> = log
        .lock()
        .unwrap()
        .iter()
        .filter(|r| r.method == "DELETE")
        .cloned()
        .collect();
    assert!(deletes.is_empty(), "native Proton must not issue DELETE on ifEmpty: {deletes:?}");
}

/// The answer to an invitation, from the button to the upload: programs only
/// take the file as an answer when its type says so.
#[test]
fn an_answered_invitation_uploads_a_calendar_file_that_says_reply() {
    let secret = test_key("abc");
    let private = secret.to_armored_string(Default::default()).unwrap();
    let public = secret.to_public_key().to_armored_string(Default::default()).unwrap();
    let (base, log) = fixtures::http(move |r| {
        let key = json!({"ID":"key","Primary":1,"Active":1,"PrivateKey":private});
        let reply = match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/core/v4/users") => json!({"Code":1000,"User":{"ID":"user","Keys":[key]}}),
            ("GET", "/core/v4/addresses") => json!({"Code":1000,"Addresses":[{"ID":"address","Email":"test@example.test",
                "DisplayName":"Test","Order":1,"Status":1,"Send":1,"Keys":[key]}]}),
            ("GET", p) if p.starts_with("/core/v4/keys?Email=") => json!({"Code":1000,"RecipientType":1,"Keys":[{"Flags":3,"PublicKey":public}]}),
            ("POST", "/mail/v4/messages") => json!({"Code":1000,"Message":{"ID":"draft","Attachments":[]}}),
            ("PUT", "/mail/v4/messages/draft") => json!({"Code":1000,"Message":{"ID":"draft","Attachments":[]}}),
            ("POST", "/mail/v4/attachments") => json!({"Code":1000,"Attachment":{"ID":"file"}}),
            ("POST", "/mail/v4/messages/draft") => json!({"Code":1000,"Sent":{"ID":"sent"}}),
            _ => return (404, "{}".into()),
        };
        (200, reply.to_string())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();
    let invitation = "From: ann@example.test\r\nTo: test@example.test\r\nSubject: Plan\r\nMIME-Version: 1.0\r\n\
        Content-Type: text/calendar; method=REQUEST; charset=utf-8\r\n\r\nBEGIN:VCALENDAR\r\nVERSION:2.0\r\nMETHOD:REQUEST\r\n\
        BEGIN:VEVENT\r\nUID:plan@example.test\r\nSEQUENCE:0\r\nDTSTAMP:20261201T080000Z\r\nDTSTART:20270309T090000Z\r\n\
        DTEND:20270309T100000Z\r\nSUMMARY:Plan\r\nORGANIZER:mailto:ann@example.test\r\nATTENDEE;RSVP=TRUE:mailto:test@example.test\r\n\
        END:VEVENT\r\nEND:VCALENDAR\r\n";
    let mut mail = mime::read(invitation.as_bytes(), chrono::Utc::now().fixed_offset());
    mail["folder"] = json!("0");
    store.merge_remote("a", "m1", &mail, &[]).unwrap();
    let id = store.remote_id("a", "m1").unwrap().unwrap();
    let answered = jobs::execute(&store, "a", json!({"op":"rsvp","body":{"message":id,"response":"accept"}})).unwrap();
    assert_eq!(answered["ok"], true, "{answered}");
    let log = log.lock().unwrap();
    let files: Vec<&str> = log.iter().filter(|r| r.path == "/mail/v4/attachments").map(|r| r.body.as_str()).collect();
    assert_eq!(files.len(), 1);
    let field = |name: &str, value: &str| files[0].contains(&format!("name=\"{name}\"\r\n\r\n{value}\r\n"));
    assert!(field("MIMEType", "text/calendar; method=REPLY; charset=utf-8"));
    assert!(field("Filename", "invite.ics") && field("Disposition", "attachment"));
}

#[test]
fn recipient_key_pinning_blocks_changes_across_compose_scheduled_and_outbox() {
    use std::sync::{
        atomic::{AtomicBool, AtomicUsize, Ordering},
        Arc,
    };

    let gen_key = |seed: u64, pass: Option<&str>| {
        let sub = SubkeyParamsBuilder::default()
            .key_type(KeyType::ECDH(ECCCurve::Curve25519Legacy))
            .can_encrypt(EncryptionCaps::All)
            .passphrase(pass.map(Into::into))
            .build()
            .unwrap();
        SecretKeyParamsBuilder::default()
            .key_type(KeyType::Ed25519Legacy)
            .can_certify(true)
            .can_sign(true)
            .primary_user_id(format!("User {seed} <user{seed}@example.test>"))
            .passphrase(pass.map(Into::into))
            .subkeys(vec![sub])
            .build()
            .unwrap()
            .generate(&mut StdRng::seed_from_u64(seed))
            .unwrap()
    };

    let sender = gen_key(101, Some("abc"));
    let sender_armored = sender.to_armored_string(Default::default()).unwrap();
    let k1 = gen_key(201, None).to_public_key();
    let k2 = gen_key(202, None).to_public_key();
    let k3 = gen_key(203, None).to_public_key();
    let k4 = gen_key(204, None).to_public_key();
    let fp1 = crate::proton_keys::fingerprints(std::slice::from_ref(&k1));
    let fp2 = crate::proton_keys::fingerprints(std::slice::from_ref(&k2));
    let fp3 = crate::proton_keys::fingerprints(std::slice::from_ref(&k3));
    let fp4 = crate::proton_keys::fingerprints(std::slice::from_ref(&k4));
    let recipient_keys = Arc::new([
        k1.to_armored_string(Default::default()).unwrap(),
        k2.to_armored_string(Default::default()).unwrap(),
        k3.to_armored_string(Default::default()).unwrap(),
        k4.to_armored_string(Default::default()).unwrap(),
    ]);
    let key_idx = Arc::new(AtomicUsize::new(0));
    let offline = Arc::new(AtomicBool::new(false));
    let sent_count = Arc::new(AtomicUsize::new(0));

    let k_idx = Arc::clone(&key_idx);
    let r_keys = Arc::clone(&recipient_keys);
    let off = Arc::clone(&offline);
    let sends = Arc::clone(&sent_count);
    let (base, _log) = fixtures::http(move |r| {
        if off.load(Ordering::SeqCst) {
            return (503, json!({"Code":503}).to_string());
        }
        let reply = match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/core/v4/users") => json!({
                "Code": 1000,
                "User": {"ID": "user", "Keys": [{"ID": "uk1", "Primary": 1, "Active": 1, "PrivateKey": sender_armored}]}
            }),
            ("GET", "/core/v4/addresses") => json!({
                "Code": 1000,
                "Addresses": [{
                    "ID": "addr1",
                    "Email": "test@example.test",
                    "DisplayName": "Test",
                    "Order": 1,
                    "Status": 1,
                    "Send": 1,
                    "Keys": [{"ID": "ak1", "Primary": 1, "Active": 1, "PrivateKey": sender_armored}]
                }]
            }),
            ("GET", p) if p.starts_with("/core/v4/keys?Email=") => {
                let idx = k_idx.load(Ordering::SeqCst);
                json!({
                    "Code": 1000,
                    "RecipientType": 1,
                    "Keys": [{"Flags": 3, "PublicKey": r_keys[idx]}]
                })
            }
            ("POST", "/mail/v4/messages") => json!({"Code": 1000, "Message": {"ID": "draft1", "Attachments": []}}),
            ("PUT", p) if p.starts_with("/mail/v4/messages/") => json!({"Code": 1000, "Message": {"ID": "draft1", "Attachments": []}}),
            ("POST", "/mail/v4/messages/draft1") => {
                sends.fetch_add(1, Ordering::SeqCst);
                json!({"Code": 1000, "Sent": {"ID": "sent1"}})
            }
            _ => return (404, "{}".into()),
        };
        (200, reply.to_string())
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();

    // 1. First send pins K1 (encrypted at rest).
    let r1 = jobs::execute(
        &store,
        "a",
        json!({"op":"send","body":{"to":"bob@proton.me","subject":"Hello 1","body":"First"}}),
    )
    .unwrap();
    assert_eq!(r1["ok"], true, "{r1}");
    assert_eq!(sent_count.load(Ordering::SeqCst), 1);
    assert_eq!(
        store
            .proton_key_pins("a")
            .unwrap()
            .get("bob@proton.me")
            .map(|e| &e.fingerprints),
        Some(&fp1)
    );
    // Verify the pin record on disk is encrypted (never contains plaintext email or fingerprint).
    let raw_pin = store
        .raw_value_for_test(&["proton-key-pins", "a"])
        .expect("encrypted pin record must exist");
    assert!(!raw_pin.windows(b"bob@proton.me".len()).any(|w| w == b"bob@proton.me"));
    assert!(!raw_pin.windows(fp1[0].len()).any(|w| w == fp1[0].as_bytes()));

    // 2. Server rotates bob's key to K2 -> interactive send returns Permanent + protonKeyChanged,
    //    sends NOTHING, preserves the draft, and keeps K1 pinned until confirmed.
    key_idx.store(1, Ordering::SeqCst);
    let r2 = jobs::execute(
        &store,
        "a",
        json!({"op":"send","body":{"to":"bob@proton.me","subject":"Hello 2","body":"Second"}}),
    )
    .unwrap();
    assert_eq!(r2["permanent"], true, "{r2}");
    assert_eq!(r2["protonKeyChanged"], true, "{r2}");
    assert_eq!(sent_count.load(Ordering::SeqCst), 1, "must not send silently");
    assert_eq!(
        store
            .proton_key_pins("a")
            .unwrap()
            .get("bob@proton.me")
            .map(|e| &e.fingerprints),
        Some(&fp1)
    );
    let draft_id = r2["draftId"].as_str().unwrap().to_owned();
    let draft_rev = r2["revision"].clone();
    assert_eq!(store.record("a", "drafts", &draft_id).unwrap()["body"], "Second");

    // Wrong accepted fingerprint (K3 instead of K2) is still refused.
    let r2_wrong = jobs::execute(
        &store,
        "a",
        json!({"op":"send","fromSavedDraft":true,"id":draft_id,"revision":draft_rev,
               "acceptKeyChanges":{"bob@proton.me":fp3}}),
    )
    .unwrap();
    assert_eq!(r2_wrong["protonKeyChanged"], true, "{r2_wrong}");
    assert_eq!(sent_count.load(Ordering::SeqCst), 1);

    // Accepting exact K2 sends the preserved draft and updates the pin to K2.
    let r2_ok = jobs::execute(
        &store,
        "a",
        json!({"op":"send","fromSavedDraft":true,"id":r2_wrong["draftId"],"revision":r2_wrong["revision"],
               "acceptKeyChanges":{"bob@proton.me":fp2}}),
    )
    .unwrap();
    assert_eq!(r2_ok["ok"], true, "{r2_ok}");
    assert_eq!(sent_count.load(Ordering::SeqCst), 2);
    assert_eq!(
        store
            .proton_key_pins("a")
            .unwrap()
            .get("bob@proton.me")
            .map(|e| &e.fingerprints),
        Some(&fp2)
    );

    // 3. Scheduled send: schedule while pinned to K2, then rotate to K3 before due time.
    let t0 = chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap();
    let due_at = t0.timestamp() + 300;
    let sched = jobs::run_with_clock(
        &store,
        "a",
        json!({"op":"send","body":{"to":"bob@proton.me","subject":"Sched","body":"Later","sendAt":due_at}}),
        &|| t0,
    )
    .unwrap();
    assert_eq!(sched["scheduled"], true, "{sched}");
    let sched_id = sched["id"].as_str().unwrap().to_owned();

    key_idx.store(2, Ordering::SeqCst);
    let t_due = chrono::DateTime::from_timestamp(due_at + 10, 0).unwrap();
    let due_res = crate::reminders::Clock::mail_due(&store, "a", t_due).unwrap();
    assert!(
        due_res["notice"].as_str().is_some_and(|n| n.contains("Outbox")),
        "expected Outbox key-change notice, got: {due_res}"
    );
    assert_eq!(sent_count.load(Ordering::SeqCst), 2, "scheduled send must not send silently");
    assert_eq!(store.outbox_count("a"), 1, "scheduled message must wait in Outbox, never be lost");
    let waiting = store.record("a", "drafts", &sched_id).unwrap();
    assert_eq!(waiting["outbox"], true);
    assert_eq!(waiting["deliveryNeverSent"], true);
    assert_eq!(waiting["body"], "Later");
    assert_eq!(waiting["protonKeyChanges"][0]["current"], json!(fp3));

    // A later timer tick must NOT retry or send it silently.
    let t_later = chrono::DateTime::from_timestamp(due_at + 7200, 0).unwrap();
    crate::reminders::Clock::mail_due(&store, "a", t_later).unwrap();
    assert_eq!(sent_count.load(Ordering::SeqCst), 2);
    assert_eq!(store.outbox_count("a"), 1);

    // Accepting K3 from Outbox via outbox-retry sends it and clears Outbox.
    let sched_sent = jobs::run_with_clock(
        &store,
        "a",
        json!({"op":"outbox-retry","id":sched_id,"revision":waiting["revision"],
               "acceptKeyChanges":{"bob@proton.me":fp3}}),
        &|| t_later,
    )
    .unwrap();
    assert_eq!(sched_sent["ok"], true, "{sched_sent}");
    assert_eq!(sent_count.load(Ordering::SeqCst), 3);
    assert_eq!(store.outbox_count("a"), 0);
    assert_eq!(
        store
            .proton_key_pins("a")
            .unwrap()
            .get("bob@proton.me")
            .map(|e| &e.fingerprints),
        Some(&fp3)
    );

    // 4. Outbox auto-retry: queue while offline, then rotate to K4 when back online.
    offline.store(true, Ordering::SeqCst);
    let queued = jobs::run_with_clock(
        &store,
        "a",
        json!({"op":"send","body":{"to":"bob@proton.me","subject":"Queued","body":"OfflineMsg"}}),
        &|| t_later,
    )
    .unwrap();
    assert_eq!(queued["queued"], true, "{queued}");
    let q_id = queued["id"].as_str().unwrap().to_owned();
    assert_eq!(store.outbox_count("a"), 1);

    offline.store(false, Ordering::SeqCst);
    key_idx.store(3, Ordering::SeqCst);
    let t_retry = chrono::DateTime::from_timestamp(t_later.timestamp() + 600, 0).unwrap();
    let retry_res = crate::reminders::Clock::mail_due(&store, "a", t_retry).unwrap();
    assert!(
        retry_res["notice"].as_str().is_some_and(|n| n.contains("Outbox")),
        "expected Outbox notice on auto-retry key change, got: {retry_res}"
    );
    assert_eq!(sent_count.load(Ordering::SeqCst), 3, "Outbox auto-retry must not send silently");
    assert_eq!(store.outbox_count("a"), 1, "Outbox message must not be lost");
    let q_waiting = store.record("a", "drafts", &q_id).unwrap();
    assert_eq!(q_waiting["outbox"], true);
    assert_eq!(q_waiting["body"], "OfflineMsg");
    assert_eq!(q_waiting["protonKeyChanges"][0]["current"], json!(fp4));

    // Another tick leaves it waiting until the user answers.
    let t_retry2 = chrono::DateTime::from_timestamp(t_retry.timestamp() + 7200, 0).unwrap();
    crate::reminders::Clock::mail_due(&store, "a", t_retry2).unwrap();
    assert_eq!(sent_count.load(Ordering::SeqCst), 3);
    assert_eq!(store.outbox_count("a"), 1);

    // Accepting K4 sends it cleanly.
    let q_sent = jobs::run_with_clock(
        &store,
        "a",
        json!({"op":"outbox-retry","id":q_id,"revision":q_waiting["revision"],
               "acceptKeyChanges":{"bob@proton.me":fp4}}),
        &|| t_retry2,
    )
    .unwrap();
    assert_eq!(q_sent["ok"], true, "{q_sent}");
    assert_eq!(sent_count.load(Ordering::SeqCst), 4);
    assert_eq!(store.outbox_count("a"), 0);
    assert_eq!(
        store
            .proton_key_pins("a")
            .unwrap()
            .get("bob@proton.me")
            .map(|e| &e.fingerprints),
        Some(&fp4)
    );
}

#[test]
fn store_pin_retains_last_trusted_key_after_unencrypted_acceptance_and_loads_legacy() {
    use std::collections::BTreeMap;
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();

    // Finding 6: write a pin in the earlier legacy array format directly into
    // the encrypted store and verify Store loads and checks it seamlessly.
    let fp1 = vec!["AAAA111100001111".to_owned()];
    let fp2 = vec!["BBBB222200002222".to_owned()];
    store
        .save_raw_proton_pins_for_test("a", &json!({"alice@proton.me": fp1}))
        .unwrap();
    let loaded = store.proton_key_pins("a").unwrap();
    assert_eq!(loaded["alice@proton.me"].fingerprints, fp1);
    assert!(!loaded["alice@proton.me"].allow_unencrypted);
    let initial = BTreeMap::from([("alice@proton.me".to_owned(), fp1.clone())]);
    let first = store
        .check_and_save_proton_key_pins("a", &initial, &BTreeMap::new())
        .unwrap();
    assert!(matches!(first, crate::proton_keys::PinDecision::Proceed { .. }));

    // Downgrade to no encryption key asks first.
    let no_key = BTreeMap::from([("alice@proton.me".to_owned(), vec![])]);
    let asked = store
        .check_and_save_proton_key_pins("a", &no_key, &BTreeMap::new())
        .unwrap();
    assert!(matches!(asked, crate::proton_keys::PinDecision::Changed(_)));

    // Accepting "no encryption key" keeps fp1 as last trusted with allow_unencrypted=true.
    let accepted = store
        .check_and_save_proton_key_pins("a", &no_key, &no_key)
        .unwrap();
    assert!(matches!(accepted, crate::proton_keys::PinDecision::Proceed { .. }));
    let saved = store.proton_key_pins("a").unwrap();
    let entry = saved.get("alice@proton.me").expect("pin entry must not be deleted");
    assert_eq!(entry.fingerprints, fp1);
    assert!(entry.allow_unencrypted);

    // Still no key -> proceeds silently without re-prompting.
    assert!(matches!(
        store
            .check_and_save_proton_key_pins("a", &no_key, &BTreeMap::new())
            .unwrap(),
        crate::proton_keys::PinDecision::Proceed { .. }
    ));

    // A different key (fp2) appearing later MUST ask, never silently trusted as first-seen.
    let new_key = BTreeMap::from([("alice@proton.me".to_owned(), fp2.clone())]);
    assert!(matches!(
        store
            .check_and_save_proton_key_pins("a", &new_key, &BTreeMap::new())
            .unwrap(),
        crate::proton_keys::PinDecision::Changed(_)
    ));

    // Original trusted key (fp1) returning proceeds silently and clears allow_unencrypted.
    assert!(matches!(
        store
            .check_and_save_proton_key_pins("a", &initial, &BTreeMap::new())
            .unwrap(),
        crate::proton_keys::PinDecision::Proceed { .. }
    ));
    let restored = store.proton_key_pins("a").unwrap();
    assert_eq!(restored["alice@proton.me"].fingerprints, fp1);
    assert!(!restored["alice@proton.me"].allow_unencrypted);
}

#[test]
fn unauthenticated_proton_message_does_not_block_sync_or_loop_and_shows_translated_reason() {
    use pgp::{
        composed::MessageBuilder,
        crypto::sym::SymmetricKeyAlgorithm,
        packet::PacketParser,
        ser::Serialize,
    };
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };

    let mut rng = UnwrapErr(SysRng);
    let secret = test_key("abc");
    let armored_secret = secret.to_armored_string(Default::default()).unwrap();
    let mut unlocked = secret.clone();
    unlocked
        .primary_key
        .remove_password(&pgp::types::Password::from("abc"))
        .unwrap();
    let pub_key = unlocked.to_public_key();

    // Build one valid SEIPD v1 message.
    let mut good_builder = MessageBuilder::from_bytes("", b"hello good message".to_vec())
        .seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
    good_builder
        .encrypt_to_key(&mut rng, &pub_key.public_subkeys[0].key)
        .unwrap();
    let good_armored = good_builder
        .to_armored_string(&mut rng, Default::default())
        .unwrap();

    // Build one unauthenticated legacy SED (packet tag 9) message armored as PGP MESSAGE.
    let mut sed_builder = MessageBuilder::from_bytes("", b"legacy sed".to_vec())
        .seipd_v1(&mut rng, SymmetricKeyAlgorithm::AES256);
    sed_builder
        .encrypt_to_key(&mut rng, &pub_key.public_subkeys[0].key)
        .unwrap();
    let good_bytes = sed_builder.to_vec(&mut rng).unwrap();
    let pkesk = PacketParser::new(&good_bytes[..])
        .next()
        .unwrap()
        .unwrap()
        .to_bytes()
        .unwrap();
    let mut sed = pkesk;
    sed.push(0xC9); // tag 9: SymEncryptedData
    sed.push(32);
    sed.extend_from_slice(&[0x42; 32]);
    let bad_armored = format!(
        "-----BEGIN PGP MESSAGE-----\r\n\r\n{}\r\n-----END PGP MESSAGE-----\r\n",
        B64.encode(&sed)
    );

    let bad_fetches = Arc::new(AtomicUsize::new(0));
    let good_fetches = Arc::new(AtomicUsize::new(0));
    let bf = Arc::clone(&bad_fetches);
    let gf = Arc::clone(&good_fetches);
    let (base, _log) = fixtures::http(move |r| {
        let reply = match (r.method.as_str(), r.path.as_str()) {
            ("GET", "/core/v4/users") => json!({
                "Code": 1000,
                "User": {"ID": "user", "Keys": [{"ID": "uk1", "Primary": 1, "Active": 1, "PrivateKey": armored_secret}]}
            }),
            ("GET", "/core/v4/addresses") => json!({
                "Code": 1000,
                "Addresses": [{
                    "ID": "addr1",
                    "Email": "test@example.test",
                    "DisplayName": "Test",
                    "Order": 1,
                    "Status": 1,
                    "Send": 1,
                    "Keys": [{"ID": "ak1", "Primary": 1, "Active": 1, "PrivateKey": armored_secret}]
                }]
            }),
            ("GET", "/core/v4/labels?Type=3") | ("GET", "/core/v4/labels?Type=1") => {
                json!({"Code": 1000, "Labels": []})
            }
            ("GET", "/core/v4/events/latest") => json!({"Code": 1000, "EventID": "ev1"}),
            ("GET", "/core/v4/events/ev1") => json!({"Code": 1000, "EventID": "ev1", "More": 0}),
            ("POST", "/mail/v4/messages") if r.body.contains("\"LabelID\":\"5\"") => json!({
                "Code": 1000,
                "Messages": [
                    {"ID": "m_bad", "Subject": "Legacy SED", "Time": 1700000001, "LabelIDs": ["0", "5"],
                     "Sender": {"Address": "sender@example.test", "Name": "Sender"}},
                    {"ID": "m_good", "Subject": "Valid SEIPD", "Time": 1700000002, "LabelIDs": ["0", "5"],
                     "Sender": {"Address": "sender@example.test", "Name": "Sender"}}
                ]
            }),
            ("POST", "/mail/v4/messages") => json!({"Code": 1000, "Messages": []}),
            ("GET", "/mail/v4/messages/m_bad") => {
                bf.fetch_add(1, Ordering::SeqCst);
                json!({
                    "Code": 1000,
                    "Message": {
                        "ID": "m_bad",
                        "Subject": "Legacy SED",
                        "MIMEType": "text/plain",
                        "Sender": {"Address": "sender@example.test", "Name": "Sender"},
                        "Header": "From: sender@example.test\r\nSubject: Legacy SED\r\n",
                        "Body": bad_armored,
                        "Attachments": []
                    }
                })
            }
            ("GET", "/mail/v4/messages/m_good") => {
                gf.fetch_add(1, Ordering::SeqCst);
                json!({
                    "Code": 1000,
                    "Message": {
                        "ID": "m_good",
                        "Subject": "Valid SEIPD",
                        "MIMEType": "text/plain",
                        "Sender": {"Address": "sender@example.test", "Name": "Sender"},
                        "Header": "From: sender@example.test\r\nSubject: Valid SEIPD\r\n",
                        "Body": good_armored,
                        "Attachments": []
                    }
                })
            }
            _ => return (404, "{}".into()),
        };
        (200, reply.to_string())
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();

    // 1. Sync finishes cleanly and ingests both messages.
    jobs::execute(&store, "a", json!({"op": "sync"})).unwrap();
    let bad_id = store.remote_id("a", "m_bad").unwrap().expect("m_bad synced");
    let good_id = store.remote_id("a", "m_good").unwrap().expect("m_good synced");

    // 2. Fetching the refused message caches the refusal once and does not loop on subsequent opens.
    let mut bad_rec = store.record("a", "Mail", &bad_id).unwrap();
    jobs::proton_body(&store, "a", &mut bad_rec, None).unwrap();
    assert_eq!(bad_rec["protonRefused"], "Unauthenticated Proton message refused.");
    assert_eq!(bad_fetches.load(Ordering::SeqCst), 1);

    // Re-opening must NOT re-fetch from Proton in a loop.
    let mut bad_again = store.record("a", "Mail", &bad_id).unwrap();
    jobs::proton_body(&store, "a", &mut bad_again, None).unwrap();
    assert_eq!(
        bad_fetches.load(Ordering::SeqCst),
        1,
        "refused message must not be fetched again in a loop"
    );

    // 3. The other message still downloads and decrypts normally.
    let mut good_rec = store.record("a", "Mail", &good_id).unwrap();
    jobs::proton_body(&store, "a", &mut good_rec, None).unwrap();
    assert_eq!(good_rec["body"]["content"], "hello good message");
    assert_eq!(good_fetches.load(Ordering::SeqCst), 1);

    // 4. The refusal reason translates in both English and Arabic.
    crate::i18n::set_lang(crate::i18n::Lang::En);
    assert_eq!(
        crate::i18n::tr_str(bad_rec["protonRefused"].as_str().unwrap()),
        "Unauthenticated Proton message refused."
    );
    crate::i18n::set_lang(crate::i18n::Lang::Ar);
    assert_eq!(
        crate::i18n::tr_str(bad_rec["protonRefused"].as_str().unwrap()),
        "تم رفض رسالة Proton غير موثّقة السلامة."
    );
    crate::i18n::set_lang(crate::i18n::Lang::En);
}

#[test]
fn proton_refused_clears_on_draft_refresh_and_successful_body_cache() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store
        .save_config("a", &config("https://mail.proton.test"))
        .unwrap();
    let meta = store.sync_meta("a");
    let no_bridge = std::collections::HashSet::new();

    // Path A: A Proton draft with a cached protonRefused drops it when a fresh
    // draft snapshot is merged (via PROTON_DRAFT_CACHED_FIELDS).
    let draft_patch = json!({
        "id": "draft_remote_1",
        "remote": "draft_remote_1",
        "folder": "8",
        "subject": "Draft subject",
        "isDraft": true,
        "isRead": true,
        "flagged": false,
        "categories": [],
        "protonBody": true,
        "body": {"content": "", "contentType": "text"}
    });
    let draft_id = store
        .merge_synced("a", "draft_remote_1", &draft_patch, &[], &no_bridge, &meta)
        .unwrap();
    store
        .cache_proton_body(
            "a",
            &draft_id,
            "draft_remote_1",
            &json!({
                "body": {"content": "", "contentType": "text"},
                "protonRefused": "Unauthenticated Proton message refused."
            }),
        )
        .unwrap();
    let cached_draft = store.record("a", "Mail", &draft_id).unwrap();
    assert_eq!(
        cached_draft["protonRefused"],
        "Unauthenticated Proton message refused."
    );

    // Merging the refreshed draft metadata (without protonRefused) must clear it.
    store
        .merge_synced("a", "draft_remote_1", &draft_patch, &[], &no_bridge, &meta)
        .unwrap();
    let refreshed_draft = store.record("a", "Mail", &draft_id).unwrap();
    assert!(
        refreshed_draft.get("protonRefused").is_none() || refreshed_draft["protonRefused"].is_null(),
        "draft refresh must clear stale protonRefused: {refreshed_draft}"
    );

    // Path B: Storing a readable body via cache_proton_body clears any prior protonRefused.
    let msg_patch = json!({
        "id": "msg_remote_1",
        "remote": "msg_remote_1",
        "folder": "0",
        "subject": "Inbox message",
        "isDraft": false,
        "isRead": false,
        "flagged": false,
        "categories": [],
        "protonBody": true,
        "body": {"content": "", "contentType": "text"}
    });
    let msg_id = store
        .merge_synced("a", "msg_remote_1", &msg_patch, &[], &no_bridge, &meta)
        .unwrap();
    store
        .cache_proton_body(
            "a",
            &msg_id,
            "msg_remote_1",
            &json!({
                "body": {"content": "", "contentType": "text"},
                "protonRefused": "Unauthenticated Proton message refused."
            }),
        )
        .unwrap();
    assert_eq!(
        store.record("a", "Mail", &msg_id).unwrap()["protonRefused"],
        "Unauthenticated Proton message refused."
    );

    let updated = store
        .cache_proton_body(
            "a",
            &msg_id,
            "msg_remote_1",
            &json!({
                "body": {"content": "Now readable body", "contentType": "text"},
                "html": "<p>Now readable body</p>"
            }),
        )
        .unwrap();
    assert!(
        updated.get("protonRefused").is_none() || updated["protonRefused"].is_null(),
        "successful cache_proton_body must clear protonRefused: {updated}"
    );
    assert_eq!(updated["body"]["content"], "Now readable body");
    let persisted = store.record("a", "Mail", &msg_id).unwrap();
    assert!(
        persisted.get("protonRefused").is_none() || persisted["protonRefused"].is_null(),
        "persisted record must clear protonRefused: {persisted}"
    );
    assert_eq!(persisted["body"]["content"], "Now readable body");
}

/// A mailbox whose sync brings nothing new. `answer` goes first.
fn quiet(
    answer: impl Fn(&fixtures::Request) -> Option<(u16, Value)> + Send + Sync + 'static,
) -> (String, std::sync::Arc<std::sync::Mutex<Vec<fixtures::Request>>>) {
    fixtures::http(move |r| {
        let (status, mut payload) = answer(r).unwrap_or_else(|| match r.path.as_str() {
            "/core/v4/users" => (200, json!({})),
            "/core/v4/labels?Type=1" | "/core/v4/labels?Type=3" => (200, json!({"Labels":[]})),
            "/core/v4/events/start" => (200, json!({"EventID":"start","Messages":[]})),
            "/mail/v4/messages/gone" => (422, json!({"Code":2501})),
            p if p.starts_with("/mail/v4/messages/") => (200, json!({"Message":{"Body":"armored","Attachments":[
                {"ID":"f","Name":"Roof.pdf","Size":900,"MIMEType":"application/pdf"},
                {"ID":"g","Name":"logo.png","Size":9,"MIMEType":"image/png","Disposition":"inline"}]}})),
            _ => (404, json!({"Code":2000})),
        });
        if payload["Code"].is_null() {
            payload["Code"] = json!(1000);
        }
        (status, payload.to_string())
    })
}
fn quiet_store(base: &str, timeout: u64) -> (tempfile::TempDir, Store) {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    let mut c = config(base);
    c["testEnv"]["quickTimeoutMs"] = json!(timeout);
    store.save_config("a", &c).unwrap();
    store.set_cursor("a", "proton", &json!("start")).unwrap();
    (tmp, store)
}
/// Mail with files Bareed does not know the names of, as an earlier version left it.
fn unlisted(store: &Store, remote: &str, days_ago: i64) -> String {
    let at = chrono::Utc::now() - chrono::Duration::days(days_ago);
    store
        .merge_remote(
            "a",
            remote,
            &json!({"folder":"0","subject":"Plans","protonBody":true,"hasAttachments":true,"receivedDateTime":at.to_rfc3339()}),
            &[],
        )
        .unwrap();
    store.remote_id("a", remote).unwrap().unwrap()
}
/// What one more sync asks for besides changes, and how many messages the note counts then.
fn asked(store: &Store, log: &std::sync::Mutex<Vec<fixtures::Request>>) -> (Vec<String>, usize) {
    log.lock().unwrap().clear();
    jobs::execute(store, "a", json!({"op":"sync"})).unwrap();
    let paths = log.lock().unwrap().iter().filter_map(|r| r.path.strip_prefix("/mail/v4/").map(str::to_owned)).collect();
    (paths, missing(store, "drainpipe").listing)
}
fn missing(store: &Store, query: &str) -> crate::store::Missing {
    let query = crate::search::parse(query).unwrap();
    store.search_mail_sorted("a", &crate::store::Scope::All, &query, 0, 0, Default::default(), &|| false).unwrap().1
}
fn found(store: &Store, query: &str) -> Vec<String> {
    let query = crate::search::parse(query).unwrap();
    let rows = store.search_mail("a", &crate::store::Scope::All, &query, 0, &|| false).unwrap();
    rows.into_iter().map(|r| r.id).collect()
}
fn messages(ids: &[&str]) -> Vec<String> {
    ids.iter().map(|id| format!("messages/{id}")).collect()
}

#[test]
fn names_in_a_list_count_only_when_all_are_there() {
    let file = |name: &str| json!({"ID":"f","Name":name,"Size":9,"MIMEType":"application/pdf","Disposition":"attachment"});
    let names = |m: Value| listed_names(&m).map(|n| n.as_array().unwrap().iter().map(|f| val(f, "/name")).collect::<Vec<_>>());
    assert_eq!(names(json!({"NumAttachments":1,"AttachmentsMetadata":[file("a.pdf")]})), Some(vec!["a.pdf".to_owned()]));
    assert_eq!(names(json!({"NumAttachments":2,"AttachmentsMetadata":[file("a.pdf")]})), None);
    assert_eq!(names(json!({"NumAttachments":1,"AttachmentsMetadata":[{"ID":"f"}]})), None);
    assert_eq!(names(json!({"NumAttachments":1})), None);
    assert_eq!(names(json!({"NumAttachments":0,"AttachmentsMetadata":[]})), None);
    // A whole message has them elsewhere.
    assert_eq!(names(json!({"NumAttachments":1,"Attachments":[file("b.pdf")]})), Some(vec!["b.pdf".to_owned()]));
}

#[test]
fn proton_names_come_with_the_list_of_mail_which_is_gone_through_once() {
    // Seven full pages of All Mail, then Trash and Spam.
    let (base, log) = quiet(|r| {
        page_of(r, 620, |n| {
            let files = json!([{"ID":"f","Name":format!("Roof{n}.pdf"),"Size":9,"MIMEType":"application/pdf","Disposition":"attachment"}]);
            // Proton does not say all of the files of two.
            let count = match n { 0 | 610 => 1, 1 | 611 => 2, _ => 0 };
            json!({"ID":format!("m{n}"),"NumAttachments":count,"AttachmentsMetadata":files})
        })
    });
    let (_tmp, store) = quiet_store(&base, 15_000);
    let first = unlisted(&store, "m0", 1);
    unlisted(&store, "m1", 2);
    let old = unlisted(&store, "m610", 800);
    let unknown = unlisted(&store, "m611", 801);
    assert_eq!(asked(&store, &log), (vec!["messages".to_owned(); 5], 3));
    // The end of All Mail, Trash and Spam. What is still unknown and older
    // than a year is told about no more, however it is searched for.
    assert_eq!(asked(&store, &log), (vec!["messages".to_owned(); 4], 1));
    assert_eq!((found(&store, "roof0.pdf"), found(&store, "filename:roof610")), (vec![first], vec![old]));
    // The recent one is fetched by itself, and the list is not gone through again.
    assert_eq!(asked(&store, &log), (messages(&["m1"]), 0));
    assert_eq!(asked(&store, &log), (vec![], 0));
    assert!(!missing(&store, "filename:nowhere").files);
    assert!(store.mail_record("a", &unknown).unwrap().unwrap()["fileNames"].is_null());
}

#[test]
fn proton_names_are_fetched_a_few_at_a_time_when_the_list_has_none() {
    let (base, log) = quiet(|r| {
        (r.method == "POST" && r.path == "/mail/v4/messages").then(|| {
            // Always another full page: it is not read to its end for nothing.
            let query: Value = serde_json::from_str(&r.body).unwrap();
            let from = query["EndID"].as_str().map_or(0, |end| end[1..].parse::<usize>().unwrap() + 1);
            (200, json!({"Messages":(from..from + 100).map(|n| json!({"ID":format!("m{n}"),"NumAttachments":1})).collect::<Vec<_>>()}))
        })
    });
    let (_tmp, store) = quiet_store(&base, 15_000);
    for n in 0..7 {
        unlisted(&store, &format!("m{n}"), n + 1);
    }
    unlisted(&store, "m7", 400);
    assert_eq!(asked(&store, &log), (vec!["messages".to_owned(); 5], 7));
    assert_eq!(asked(&store, &log), (messages(&["m0", "m1", "m2", "m3", "m4"]), 2));
    assert_eq!(asked(&store, &log), (messages(&["m5", "m6"]), 0));
    assert_eq!(asked(&store, &log), (vec![], 0));
}

/// The page of a list of `total` messages that a request asks for.
fn page_of(r: &fixtures::Request, total: usize, item: impl Fn(usize) -> Value) -> Option<(u16, Value)> {
    if (r.method.as_str(), r.path.as_str()) != ("POST", "/mail/v4/messages") {
        return None;
    }
    let query: Value = serde_json::from_str(&r.body).unwrap();
    let from = query["EndID"].as_str().map_or(0, |end| end[1..].parse::<usize>().unwrap() + 1);
    let to = if query["LabelID"] == "5" { (from + 100).min(total) } else { from };
    Some((200, json!({"Messages":(from..to).map(item).collect::<Vec<_>>()})))
}

#[test]
fn a_few_messages_without_names_do_not_end_the_way_through_the_list() {
    let (base, log) = quiet(|r| {
        page_of(r, 750, |n| {
            let files = json!([{"ID":"f","Name":format!("Roof{n}.pdf"),"Size":9,"MIMEType":"application/pdf"}]);
            let count = match n { 510 => 2, 720 => 1, _ => 0 };
            json!({"ID":format!("m{n}"),"NumAttachments":count,"AttachmentsMetadata":files})
        })
    });
    let (_tmp, store) = quiet_store(&base, 15_000);
    unlisted(&store, "m510", 500);
    let old = unlisted(&store, "m720", 800);
    assert_eq!(asked(&store, &log), (vec!["messages".to_owned(); 5], 2));
    // Three pages more, Trash and Spam.
    assert_eq!(asked(&store, &log), (vec!["messages".to_owned(); 5], 0));
    assert_eq!(found(&store, "roof720"), [old]);
}

#[test]
fn a_refused_page_begins_its_folder_once_more_before_the_list_is_left() {
    for lasting in [false, true] {
        let refusals = std::sync::atomic::AtomicUsize::new(0);
        let (base, log) = quiet(move |r| {
            let first = refusals.load(std::sync::atomic::Ordering::SeqCst) == 0;
            if r.path == "/mail/v4/messages" && r.body.contains("m99") && (first || lasting) {
                refusals.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                return Some((422, json!({"Code":2501})));
            }
            page_of(r, 150, |n| {
                let files = json!([{"ID":"f","Name":format!("Roof{n}.pdf"),"Size":9,"MIMEType":"application/pdf"}]);
                json!({"ID":format!("m{n}"),"NumAttachments":1,"AttachmentsMetadata":files})
            })
        });
        let (_tmp, store) = quiet_store(&base, 15_000);
        unlisted(&store, "m120", 1);
        assert_eq!(asked(&store, &log), (vec!["messages".to_owned(); 2], 1));
        if lasting {
            assert_eq!(asked(&store, &log), (vec!["messages".to_owned(); 2], 1));
            assert_eq!(asked(&store, &log), (messages(&["m120"]), 0));
        } else {
            assert_eq!(asked(&store, &log), (vec!["messages".to_owned(); 4], 0));
        }
    }
}

#[test]
fn a_message_proton_always_refuses_does_not_keep_the_others_waiting() {
    // The keys are unlocked before a message is asked for its headers.
    let private = test_key("abc").to_armored_string(Default::default()).unwrap();
    let (base, log) = quiet(move |r| {
        let keys = json!([{"ID":"key","Primary":1,"Active":1,"PrivateKey":private}]);
        match r.path.as_str() {
            "/core/v4/users" => Some((200, json!({"User":{"ID":"user","Keys":keys}}))),
            "/core/v4/addresses" => Some((200, json!({"Addresses":[{"ID":"address","Email":"test@example.test",
                "DisplayName":"Test","Order":1,"Status":1,"Send":1,"Keys":keys}]}))),
            p if p.contains("/messages/no") => Some((403, json!({"Code":2011}))),
            _ => None,
        }
    });
    let (_tmp, store) = quiet_store(&base, 15_000);
    store.save_names_place("a", &json!({"done":true})).unwrap();
    // One without its headers, and three without the names of their files.
    let files = json!([{"name":"contract.txt","contentType":"text/plain","contentBytes":"emVwcGVsaW4="}]);
    let id = unlisted(&store, "no-headers", 1);
    store.set_attachments("a", &id, "no-headers", files, json!([])).unwrap();
    unlisted(&store, "no-names", 2);
    unlisted(&store, "m1", 3);
    unlisted(&store, "m2", 4);
    for (paths, left) in [(vec!["no-headers"], 3), (vec!["no-names"], 3), (vec!["m1", "m2"], 1), (vec![], 1)] {
        assert_eq!(asked(&store, &log), (messages(&paths), left));
        // The mailbox is left alone after a refusal.
        assert_eq!(store.asking_paused("a"), paths.first().is_some_and(|p| p.starts_with("no")));
        store.resume_asking("a");
    }
}

#[test]
fn a_whole_message_a_sync_fetches_brings_its_names() {
    let (base, log) = quiet(|r| match r.path.as_str() {
        "/core/v4/events/start" => Some((200, json!({"EventID":"end","Messages":[{"ID":"m","Action":2}]}))),
        "/core/v4/events/end" => Some((200, json!({"EventID":"end","Messages":[]}))),
        "/mail/v4/messages/m" => Some((200, json!({"Message":{"ID":"m","Time":1700000000,"Subject":"Plans",
            "Sender":{"Address":"sender@test.example"},"ConversationID":"c","LabelIDs":["0"],"NumAttachments":1,
            "Attachments":[{"ID":"f","Name":"Roof.pdf","Size":9,"MIMEType":"application/pdf"}]}}))),
        _ => None,
    });
    let (_tmp, store) = quiet_store(&base, 15_000);
    let id = unlisted(&store, "m", 1);
    assert_eq!(asked(&store, &log), (messages(&["m"]), 0));
    assert_eq!(found(&store, "roof"), [id]);
    assert_eq!(asked(&store, &log), (vec![], 0));
}

#[test]
fn a_background_request_never_asks_a_person_to_prove_anything() {
    let challenge = || Some((422, json!({"Code":9001,"Details":{"HumanVerificationToken":"abc","HumanVerificationMethods":["captcha"]}})));
    let (base, log) = quiet(move |r| if r.path.starts_with("/mail/v4/messages/") { challenge() } else { None });
    // No window opens, and nothing else is tried.
    let mut client = api(&config(&base));
    client.background = true;
    client.prompt = Some(|_, _| panic!("a window opened"));
    let e = client.get("/mail/v4/messages/m").unwrap_err();
    let told = crate::provider::provider_error(e.as_ref());
    assert_eq!((&told["challenge"], &told["pause"], &told["declined"]), (&json!(true), &json!(6 * 60 * 60), &json!(false)));
    assert_eq!(log.lock().unwrap().len(), 1);
    // After a sync: one request, then none, and nothing is held against the message.
    let (_tmp, store) = quiet_store(&base, 15_000);
    store.save_names_place("a", &json!({"done":true})).unwrap();
    unlisted(&store, "m1", 1);
    unlisted(&store, "m2", 2);
    let before = store.unlisted_mail("a", 9).unwrap();
    assert_eq!(asked(&store, &log), (messages(&["m1"]), 2));
    assert_eq!(asked(&store, &log), (vec![], 2));
    assert!(store.asking_paused("a"));
    assert_eq!((before.len(), store.unlisted_mail("a", 9).unwrap()), (2, before));
}

#[test]
fn a_busy_proton_is_left_alone_and_nothing_is_held_against_the_message() {
    let (base, log) = quiet(|r| r.path.starts_with("/mail/v4/messages/").then(|| (429, json!({"Code":2028}))));
    let (_tmp, store) = quiet_store(&base, 15_000);
    store.save_names_place("a", &json!({"done":true})).unwrap();
    unlisted(&store, "m1", 1);
    for _ in 0..6 {
        store.resume_asking("a");
        assert_eq!(asked(&store, &log), (messages(&["m1"]), 1));
        assert_eq!(asked(&store, &log), (vec![], 1));
    }
}

#[test]
fn a_slow_proton_message_gets_one_longer_try() {
    // So slow that what is left of the first try asks nothing more meanwhile.
    let (base, log) = quiet(|r| {
        if r.path == "/mail/v4/messages/huge" {
            std::thread::sleep(std::time::Duration::from_secs(30));
        }
        None
    });
    let (_tmp, store) = quiet_store(&base, 1_500);
    store.save_names_place("a", &json!({"done":true})).unwrap();
    unlisted(&store, "huge", 1);
    unlisted(&store, "gone", 5);
    let fine = unlisted(&store, "fine", 9);
    assert_eq!(asked(&store, &log), (messages(&["huge"]), 3));
    // While another job waits for a worker, the slow one gets no longer try.
    jobs::job_waits(true);
    assert_eq!(asked(&store, &log), (messages(&["gone", "fine"]), 1));
    jobs::job_waits(false);
    assert_eq!(asked(&store, &log), (messages(&["huge"]), 0));
    assert_eq!(asked(&store, &log), (vec![], 0));
    assert_eq!(found(&store, "roof"), [fine]);
}

#[test]
fn proton_headers_that_take_too_long_twice_are_given_up() {
    // The first thing asked for a message's headers is slow; a sync waits for it.
    let (base, _log) = quiet(|r| {
        if r.path == "/core/v4/users" {
            std::thread::sleep(std::time::Duration::from_secs(2));
        }
        None
    });
    let (_tmp, store) = quiet_store(&base, 700);
    let id = unlisted(&store, "m", 1);
    let files = json!([{"name":"contract.txt","contentType":"text/plain","contentBytes":"emVwcGVsaW4="}]);
    store.set_attachments("a", &id, "m", files, json!([])).unwrap();
    for still in [true, false] {
        jobs::execute(&store, "a", json!({"op":"sync"})).unwrap();
        assert_eq!(missing(&store, "zeppelin").unjudged, still);
    }
}
