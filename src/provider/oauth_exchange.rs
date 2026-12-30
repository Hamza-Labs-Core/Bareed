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
}
