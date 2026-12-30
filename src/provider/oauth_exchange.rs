//! Opt-in incremental consent. The normal personal sync never requests shared
//! mailbox, directory membership or place permissions.
use super::*;

/// What an account can be given beyond its first sign-in, one permission at
/// a time. File access is not here: it is asked for each upload and never kept.
const INCREMENTAL_SCOPES: [&str; 10] = [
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

/// The incremental permissions this account already has. A token asked for
/// without them replaces the account's own, and would take them away.
fn granted(scope: &str) -> Vec<&'static str> {
    let listed: Vec<&str> = scope
        .split_whitespace()
        .map(|s| s.rsplit('/').next().unwrap_or_default())
        .collect();
    INCREMENTAL_SCOPES
        .into_iter()
        .filter(|known| listed.iter().any(|s| s.eq_ignore_ascii_case(known)))
        .collect()
}
/// `scopes`, with the incremental permissions already in `before` and `more`.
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
        with_granted(&before, NOTES_SCOPES, None)
    } else if config["driveConsent"] == true {
        DRIVE_SCOPES.into()
    } else if config["directoryConsent"] == true {
        with_granted(&before, DIRECTORY_SIGN_IN_SCOPES, None)
    } else {
        with_granted(&before, SIGN_IN_SCOPES, None)
    }
}

/// Exchanges the refresh token for one with `scopes` and every incremental
/// permission the account has. When Microsoft refuses the whole set, an
/// administrator may have taken one back: `scopes` alone is asked for then,
/// so one lost permission ends neither the mail nor the feature at hand.
pub(super) fn refresh_with(config: &Value, env: &Env, scopes: &str) -> Result<Value> {
    let oauth = &config["oauth"];
    let refresh = oauth["refreshToken"].as_str().ok_or(EXPIRED)?;
    let before = oauth["scope"].as_str();
    let client = client_id(config)?;
    let ask = |scopes: &str| {
        token_request(
            env,
            &[
                ("client_id", &client),
                ("grant_type", "refresh_token"),
                ("refresh_token", refresh),
                ("scope", scopes),
            ],
        )
    };
    let wanted = with_granted(before.unwrap_or_default(), scopes, None);
    match ask(&wanted) {
        Err(e) if wanted != scopes && e.to_string() == EXPIRED => {
            let token = ask(scopes)?;
            tracing::warn!(
                event = "oauth.scopes_narrowed",
                "Microsoft refused a permission this account had"
            );
            // What was refused is no longer had, even if the answer names nothing.
            credentials_with_scope(&token, Some(refresh), Some(scopes))
        }
        token => credentials_with_scope(&token?, Some(refresh), before),
    }
}

pub(crate) fn exchange_access(config: &Value, env: &Env, scope: &str) -> Result<Value> {
    config["oauth"]["refreshToken"].as_str().ok_or(EXPIRED)?;
    client_id(config)?;
    refresh_with(config, env, &with_granted("", SCOPES, Some(scope))).map_err(|_| {
        crate::i18n::tr("Enable the required Microsoft permissions and try again.").into()
    })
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
