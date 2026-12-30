//! Opt-in incremental consent. The normal personal sync never requests shared
//! mailbox, directory membership or place permissions.
use super::*;

const EXCHANGE_SCOPES: [&str; 7] = [
    "Mail.Read.Shared",
    "Mail.ReadWrite.Shared",
    "Mail.Send.Shared",
    "Calendars.Read.Shared",
    "Calendars.ReadWrite.Shared",
    "GroupMember.Read.All",
    "Place.Read.All",
];

pub(crate) fn exchange_permission(action: &str) -> Option<&'static str> {
    match action {
        "mailbox" | "read" => Some("Mail.Read.Shared"),
        "mount" => Some("Mail.ReadWrite.Shared"),
        "send" => Some("Mail.Send.Shared"),
        "calendar" => Some("Calendars.Read.Shared"),
        "addEvent" => Some("Calendars.ReadWrite.Shared"),
        "groups" => Some("GroupMember.Read.All"),
        "rooms" => Some("Place.Read.All"),
        _ => None,
    }
}

pub(crate) fn has_exchange_scope(config: &Value, scope: &str) -> bool {
    val(config, "/oauth/scope").split_whitespace().any(|s| {
        let s = s.rsplit('/').next().unwrap_or_default();
        s.eq_ignore_ascii_case(scope)
            || (scope == "Calendars.Read.Shared"
                && s.eq_ignore_ascii_case("Calendars.ReadWrite.Shared"))
            || (scope == "Mail.Read.Shared" && s.eq_ignore_ascii_case("Mail.ReadWrite.Shared"))
    })
}

/// The shared permissions this account already has. Asking for a token
/// without them would leave a mounted mailbox behind.
fn granted(scope: &str) -> Vec<&'static str> {
    let listed: Vec<&str> = scope
        .split_whitespace()
        .map(|s| s.rsplit('/').next().unwrap_or_default())
        .collect();
    EXCHANGE_SCOPES
        .into_iter()
        .filter(|known| listed.iter().any(|s| s.eq_ignore_ascii_case(known)))
        .collect()
}
/// `scopes`, with the shared permissions already in `before` and `more`.
pub(super) fn with_granted(before: &str, scopes: &str, more: Option<&str>) -> String {
    let mut out = scopes.to_owned();
    for scope in granted(before).into_iter().chain(more) {
        if !out
            .split_whitespace()
            .any(|s| s.eq_ignore_ascii_case(scope))
        {
            out.push(' ');
            out.push_str(scope);
        }
    }
    out
}

pub(super) fn interactive_scopes(config: &Value) -> String {
    // Set when an account reconnects, which sends no other part of it.
    let before = val(config, "/priorScope");
    if let Some(scope) = exchange_permission(&val(config, "/exchangeConsent")) {
        with_granted(&before, SIGN_IN_SCOPES, Some(scope))
    } else if config["notesConsent"] == true {
        NOTES_SCOPES.into()
    } else if config["driveConsent"] == true {
        DRIVE_SCOPES.into()
    } else if config["directoryConsent"] == true {
        DIRECTORY_SIGN_IN_SCOPES.into()
    } else {
        with_granted(&before, SIGN_IN_SCOPES, None)
    }
}

pub(crate) fn exchange_access(config: &Value, env: &Env, scope: &str) -> Result<Value> {
    let refresh = config["oauth"]["refreshToken"].as_str().ok_or(EXPIRED)?;
    let client = client_id(config)?;
    let scopes = with_granted(&val(config, "/oauth/scope"), SCOPES, Some(scope));
    let token = token_request(
        env,
        &[
            ("client_id", &client),
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh),
            ("scope", &scopes),
        ],
    )
    .map_err(|_| crate::i18n::tr("Enable the required Microsoft permissions and try again."))?;
    credentials_with_scope(&token, Some(refresh), None)
}

#[cfg(test)]
mod tests {
    use super::*;
    /// Every permission an account can be given on top of its first sign-in.
    const EVERY: [&str; 10] = [
        "Mail.Read.Shared",
        "Mail.ReadWrite.Shared",
        "Mail.Send.Shared",
        "Calendars.Read.Shared",
        "Calendars.ReadWrite.Shared",
        "GroupMember.Read.All",
        "Place.Read.All",
        "User.ReadBasic.All",
        "Notes.ReadWrite",
        "MailboxSettings.ReadWrite",
    ];
    #[test]
    fn incremental_permissions_are_independent() {
        let config = json!({"oauth":{"scope":"Mail.Read.Shared Calendars.Read.Shared"}});
        assert!(has_exchange_scope(
            &config,
            exchange_permission("mailbox").unwrap()
        ));
        assert!(!has_exchange_scope(
            &config,
            exchange_permission("send").unwrap()
        ));
        assert!(!has_exchange_scope(
            &config,
            exchange_permission("addEvent").unwrap()
        ));
        assert_eq!(interactive_scopes(&config), SIGN_IN_SCOPES);
        assert!(
            !interactive_scopes(&json!({"exchangeConsent":"mailbox"})).contains("Mail.Send.Shared")
        );
    }
    /// The scopes of one form post to the token address.
    fn asked(body: &str) -> Vec<String> {
        let (_, scope) = body
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .find(|(name, _)| *name == "scope")
            .unwrap();
        percent_encoding::percent_decode_str(&scope.replace('+', " "))
            .decode_utf8_lossy()
            .split_whitespace()
            .map(|s| s.rsplit('/').next().unwrap().to_owned())
            .collect()
    }
    #[test]
    fn all_interactive_and_refresh_paths_preserve_granted_scopes() {
        let had = EVERY.join(" ");
        // Every sign-in page but the one for files, which is asked for each
        // upload and kept apart.
        for asks in [
            json!({}),
            json!({"notesConsent":true}),
            json!({"directoryConsent":true}),
            json!({"exchangeConsent":"mount"}),
            json!({"exchangeConsent":"send"}),
        ] {
            let mut config = asks.clone();
            config["priorScope"] = json!(had);
            let wanted = interactive_scopes(&config);
            for scope in EVERY {
                let times = wanted
                    .split_whitespace()
                    .filter(|s| s.rsplit('/').next() == Some(scope))
                    .count();
                assert_eq!(times, 1, "{asks}: {scope} in {wanted}");
            }
        }
        assert_eq!(
            interactive_scopes(&json!({"driveConsent":true,"priorScope":had})),
            DRIVE_SCOPES
        );

        let (url, log) = crate::provider::fixtures::http(|_| {
            let token = json!({"access_token":"new","refresh_token":"next","expires_in":3600});
            (200, token.to_string())
        });
        let config = json!({"provider":"outlook","clientId":"5182090e-0573-4349-9975-bb5106527f51",
            "email":"me@example.test","oauth":{"refreshToken":"r","scope":format!("Mail.ReadWrite Mail.Send {had}")},
            "testEnv":{"authority":url}});
        let env = Env::for_tests(&json!({"config":config}));
        type Path = fn(&Value, &Env) -> Result<Value>;
        let paths: [(&str, Path); 6] = [
            ("mail", |c, e| access_for(c, e, SCOPES)),
            ("notes", notes_access),
            ("directory", directory_access),
            ("settings", |c, e| settings_access(c, e, "Reconnect")),
            ("send", |c, e| exchange_access(c, e, "Mail.Send.Shared")),
            ("rooms", |c, e| exchange_access(c, e, "Place.Read.All")),
        ];
        for (name, refresh) in paths {
            let saved = refresh(&config, &env).unwrap();
            let sent = asked(&log.lock().unwrap().last().unwrap().body);
            for scope in EVERY {
                assert!(sent.iter().any(|s| s == scope), "{name}: {scope}");
                // What the account is remembered to have stays whole too.
                let kept = val(&saved, "/scope");
                assert!(
                    kept.split_whitespace().any(|s| s == scope),
                    "{name}: {kept}"
                );
            }
        }
        // One permission taken back ends neither the mail nor the others' use.
        let (url, log) = crate::provider::fixtures::http(|r| {
            if asked(&r.body).iter().any(|s| s == "Mail.Send.Shared") {
                return (400, json!({"error":"invalid_grant"}).to_string());
            }
            let token = json!({"access_token":"new","refresh_token":"next","expires_in":3600});
            (200, token.to_string())
        });
        let mut config = config;
        config["testEnv"]["authority"] = json!(url);
        let env = Env::for_tests(&json!({"config":config}));
        let saved = access_for(&config, &env, SCOPES).unwrap();
        assert_eq!(log.lock().unwrap().len(), 2);
        assert!(!val(&saved, "/scope").contains("Mail.Send.Shared"));
    }
}
