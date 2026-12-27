//! Opt-in incremental consent. The normal personal sync never requests shared
//! mailbox, directory membership or place permissions.
use super::*;

pub(crate) fn exchange_permission(action: &str) -> Option<&'static str> {
    match action {
        "mailbox" | "read" => Some("Mail.Read.Shared"),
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

pub(super) fn interactive_scopes(config: &Value) -> String {
    if let Some(scope) = exchange_permission(&val(config, "/exchangeConsent")) {
        format!("{SIGN_IN_SCOPES} {scope}")
    } else if config["notesConsent"] == true {
        NOTES_SCOPES.into()
    } else if config["driveConsent"] == true {
        DRIVE_SCOPES.into()
    } else if config["directoryConsent"] == true {
        DIRECTORY_SIGN_IN_SCOPES.into()
    } else {
        SIGN_IN_SCOPES.into()
    }
}

pub(crate) fn exchange_access(config: &Value, env: &Env, scope: &str) -> Result<Value> {
    let refresh = config["oauth"]["refreshToken"].as_str().ok_or(EXPIRED)?;
    let client = client_id(config)?;
    let scopes = format!("{SCOPES} {scope}");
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
