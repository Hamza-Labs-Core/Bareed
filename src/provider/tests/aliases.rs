//! The addresses a mailbox may send from, and their names.
use super::*;

fn gmail(url: &str) -> Value {
    json!({"provider":"imap","google":true,"email":"me@gmail.com","username":"me@gmail.com",
        "oauth":{"accessToken":"live","refreshToken":"r1","scope":"https://mail.google.com/",
                 "expiresAt":chrono::Utc::now().timestamp() + 3600},
        "testEnv":{"gmail":format!("{url}/gmail/v1/users/me"),"authority":url}})
}
fn gmail_server() -> (String, Arc<Mutex<Vec<Request>>>) {
    http(|r| {
        if r.path != "/gmail/v1/users/me/settings/sendAs" {
            return (404, "{}".into());
        }
        (
            200,
            json!({"sendAs":[
                {"sendAsEmail":"me@gmail.com","displayName":"Me","isPrimary":true},
                {"sendAsEmail":"Sales@Example.test","displayName":"Sales team","verificationStatus":"accepted"},
                {"sendAsEmail":"waiting@example.test","verificationStatus":"pending"},
                {"sendAsEmail":"not an address","verificationStatus":"accepted"}]})
            .to_string(),
        )
    })
}

#[test]
fn gmail_offers_only_confirmed_addresses() {
    let (url, log) = gmail_server();
    let mut config = gmail(&url);
    let env = Env::for_tests(&json!({"config":config}));
    let (mut io, out) = capture(&[]);
    refresh_gmail_aliases(&mut io, &mut config, &env).unwrap();
    let found = events(&out);
    assert_eq!(found.len(), 1);
    assert_eq!(found[0]["providerAliases"], json!(["sales@example.test"]));
    assert_eq!(found[0]["aliasNames"]["sales@example.test"], "Sales team");
    assert_eq!(found[0]["aliasNames"]["me@gmail.com"], "Me");
    assert!(found[0]["providerAliasesFetchedAt"].is_i64());
    // Once a day is enough.
    config["providerAliasesFetchedAt"] = json!(chrono::Utc::now().timestamp() - 60);
    refresh_gmail_aliases(&mut io, &mut config, &env).unwrap();
    assert_eq!(log.lock().unwrap().len(), 1);
}

#[test]
fn a_list_that_can_not_be_read_never_stops_the_sync() {
    let (url, _) = http(|_| (403, "{}".into()));
    let mut config = gmail(&url);
    let env = Env::for_tests(&json!({"config":config}));
    let (mut io, out) = capture(&[]);
    refresh_gmail_aliases(&mut io, &mut config, &env).unwrap();
    let found = events(&out);
    assert!(found[0]["providerAliasesAttemptedAt"].is_i64());
    assert!(found[0]["providerAliases"].is_null());
}

#[test]
fn mail_from_an_alias_has_the_alias_and_its_name() {
    let dir = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(dir.path()).unwrap();
    store
        .save_config(
            "a",
            &json!({"id":"a","provider":"proton-native","email":"me@proton.test","displayName":"Me",
                "folders":[],"providerAliases":["sales@proton.test"]}),
        )
        .unwrap();
    store
        .set_alias_names(
            "a",
            &json!({"Sales@proton.test":"Sales\r\nBcc: x@example.test","other@proton.test":""}),
        )
        .unwrap();
    let config = store.config("a").unwrap();
    let draft = json!({"to":"you@example.test","subject":"Hi","body":"Text","deliveryFrom":"sales@proton.test"});
    delivery::validate(&config, &draft).unwrap();
    let identity = delivery::identity(&config, &draft);
    assert!(identity.name.starts_with("Sales"));
    let wire = mime::build_as(&identity, "sales@proton.test", &draft).unwrap();
    let wire = String::from_utf8(wire).unwrap();
    assert!(
        wire.contains("Sales") && wire.contains("<sales@proton.test>"),
        "{wire}"
    );
    assert!(!wire.lines().any(|l| l.starts_with("Bcc:")), "{wire}");
    // An address the provider did not confirm is refused.
    let forged = json!({"to":"you@example.test","deliveryFrom":"boss@proton.test"});
    assert!(delivery::validate(&config, &forged).is_err());
}
