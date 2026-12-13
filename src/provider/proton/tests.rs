use super::*;
use crate::{jobs, provider::fixtures, store::Store};
use pgp::{
    composed::{EncryptionCaps, KeyType, SecretKeyParamsBuilder, SubkeyParamsBuilder},
    crypto::ecc_curve::ECCCurve,
};
use rand::{rngs::StdRng, SeedableRng};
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
fn test_key(pass: &str) -> pgp::composed::SignedSecretKey {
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
        .generate(StdRng::seed_from_u64(31))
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
            browser: |url| {
                assert!(url.starts_with("https://verify.proton.me/?"));
                Ok(())
            },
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
            err.contains("verification token")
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
                json!({"Code":1000,"UID":"uid","AccessToken":"new","RefreshToken":"second"})
            }
            "/auth/v4" => json!({"Code":1000}),
            "/core/v4/labels?Type=1" | "/core/v4/labels?Type=3" => json!({"Code":1000,"Labels":[]}),
            "/core/v4/labels" => json!({"Code":1000}),
            _ => return (404, "{}".into()),
        };
        (200, result.to_string())
    });
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store.save_config("a", &config(&base)).unwrap();
    std::thread::scope(|scope| {
        for name in ["One", "Two"] {
            let s = &store;
            scope.spawn(move || {
                jobs::execute(s, "a", json!({"op":"folder","body":{"name":name}})).unwrap();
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
    let (base, log) = fixtures::http(|r| {
        let mut reply = match r.path.as_str() {
            "/core/v4/users" => json!({}),
            "/core/v4/labels?Type=3" => json!({"Labels":[{"ID":"work","Name":"Work"}]}),
            "/core/v4/labels?Type=1" => json!({"Labels":[{"ID":"tag","Name":"Blue"}]}),
            "/core/v4/events/latest" => json!({"EventID":"one"}),
            "/mail/v4/messages"
                if r.body.contains("\"LabelID\":\"work\"") && r.body.contains("\"Page\":0") =>
            {
                let messages = (0..100)
                    .map(
                        |i| json!({"ID":format!("m{i}"),"Time":1700000000,"LabelIDs":["work","5"]}),
                    )
                    .collect::<Vec<_>>();
                json!({"Messages":messages})
            }
            "/mail/v4/messages" if r.body.contains("\"LabelID\":\"work\"") => {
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
    jobs::execute(&store, "a", json!({"op":"sync"})).unwrap();
    let id = store.remote_id("a", "msg").unwrap().unwrap();
    let msg = store.record("a", "Mail", &id).unwrap();
    assert_eq!(msg["folder"], "work");
    assert_eq!(msg["categories"], json!(["Blue"]));
    assert_eq!(msg["flagged"], true);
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
        let result = match r.path.as_str() {
            "/core/v4/labels?Type=1" => json!({"Code":1000,"Labels":[{"Name":"Blue","ID":"tag"}]}),
            "/mail/v4/messages" => {
                json!({"Code":1000,"Messages":[{"ID":"trash","LabelIDs":["3"]},{"ID":"moved","LabelIDs":["0"]}]})
            }
            _ => json!({"Code":1000}),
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
    let key = json!({"ID":"key","Primary":1,"PrivateKey":armored});
    let user = json!({"User":{"ID":"user","Keys":[key]}});
    let mut plain = secret;
    plain
        .primary_key
        .remove_password(&pgp::types::Password::from(&hash[29..]))
        .unwrap();
    let mut encrypted = pgp::composed::MessageBuilder::from_bytes("", b"verified text".to_vec())
        .seipd_v1(
            rand::rngs::OsRng,
            pgp::crypto::sym::SymmetricKeyAlgorithm::AES256,
        );
    let pk = plain.to_public_key();
    // Modern address keys use an encrypted token with a detached user signature.
    let mut token = pgp::composed::MessageBuilder::from_bytes("", hash.as_bytes()[29..].to_vec())
        .seipd_v1(
            rand::rngs::OsRng,
            pgp::crypto::sym::SymmetricKeyAlgorithm::AES256,
        );
    token
        .encrypt_to_key(rand::rngs::OsRng, &pk.public_subkeys[0].key)
        .unwrap();
    let mut address_key = key.clone();
    address_key["Token"] = json!(token
        .to_armored_string(rand::rngs::OsRng, Default::default())
        .unwrap());
    let signature = pgp::composed::DetachedSignature::sign_binary_data(
        rand::rngs::OsRng,
        &plain.primary_key,
        &pgp::types::Password::empty(),
        pgp::crypto::hash::HashAlgorithm::Sha256,
        &hash.as_bytes()[29..],
    )
    .unwrap();
    address_key["Signature"] = json!(signature.to_armored_string(Default::default()).unwrap());
    encrypted
        .encrypt_to_key(rand::rngs::OsRng, &pk.public_subkeys[0].key)
        .unwrap();
    encrypted.sign(
        &plain.primary_key,
        pgp::types::Password::empty(),
        pgp::crypto::hash::HashAlgorithm::Sha256,
    );
    let body = encrypted
        .to_armored_string(rand::rngs::OsRng, Default::default())
        .unwrap();
    let users = user.clone();
    let (base, log) = fixtures::http(move |r| {
        let mut result = match r.path.as_str() {
            "/auth/v4/info" => challenge(),
            "/auth/v4" => {
                let data: Value = serde_json::from_str(&r.body).unwrap();
                assert_eq!(data["ClientProof"], CLIENT);
                assert!(r.headers.contains("solved"));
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
                json!({"Addresses":[{"Email":"test@example.test","Keys":[address_key]}]})
            }
            "/core/v4/labels?Type=1" | "/core/v4/labels?Type=3" => json!({"Labels":[]}),
            "/mail/v4/messages/m" => {
                json!({"Message":{"Sender":{"Address":"test@example.test"},"Body":body}})
            }
            "/mail/v4/messages" => json!({"Message":{"ID":"draft"}}),
            "/mail/v4/attachments" => {
                assert!(
                    r.body.contains("KeyPackets")
                        && r.body.contains("DataPacket")
                        && r.body.contains("Signature")
                );
                assert!(!r.body.contains("private attachment"));
                json!({"Attachment":{"ID":"file"}})
            }
            "/mail/v4/messages/draft" if r.method == "PUT" => {
                json!({"Message":{"ID":"draft","Attachments":[{"ID":"old"}]}})
            }
            "/mail/v4/attachments/old?MessageID=draft" if r.method == "DELETE" => json!({}),
            "/mail/v4/messages/draft" if r.body.contains("lost@example.test") => {
                return (0, String::new())
            }
            "/mail/v4/messages/draft" => json!({"Sent":{"ID":"sent"}}),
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
    let c = json!({"testEnv":{"proton":base},"email":"test","password":"abc123","mailboxPassword":"mailbox","totp":"654321","verification":"solved"});
    let mut api = api(&c);
    let saved = api.login(&c).unwrap();
    assert!(!saved.to_string().contains("mailbox") && !saved.to_string().contains("abc123"));
    let m = api.fetch(&users, "m", false).unwrap();
    assert_eq!(m["protonSignature"], "Signature verified");
    assert_eq!(m["body"]["content"], "verified text");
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
        })
        .map(|r| serde_json::from_str::<Value>(&r.body).unwrap()["Packages"][0].clone())
        .collect();
    assert_eq!(pkgs.len(), 2);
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
}
