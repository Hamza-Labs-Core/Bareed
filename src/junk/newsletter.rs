//! Destination discovery is side-effect free. Only a confirmed worker job
//! can contact a list, after checking the stored message again.
use crate::provider::net;
use serde_json::Value;
use sha2::{Digest, Sha256};

pub const CHANGED: &str = "The unsubscribe destination changed. Review the message again.";
pub const FAILED: &str = "Could not unsubscribe. Check the destination and try again.";
const POST: &str = "List-Unsubscribe=One-Click";

#[derive(PartialEq, Eq)]
pub struct Destination {
    pub url: String,
    pub action: &'static str,
}

fn headers(msg: &Value, key: &str, name: &str) -> Vec<String> {
    if let Some(values) = msg[key].as_array() {
        return values
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
    }
    crate::rules::header_values(msg, name)
}

pub fn destination(msg: &Value) -> Option<Destination> {
    let fields = headers(msg, "listUnsubscribeValues", "List-Unsubscribe");
    let [field] = fields.as_slice() else {
        return None;
    };
    if field.len() > 8192 {
        return None;
    }
    let post = headers(msg, "listUnsubscribePost", "List-Unsubscribe-Post");
    let one_click = matches!(post.as_slice(), [value] if value.eq_ignore_ascii_case(POST));
    let mut mail = None;
    for part in field.split(',') {
        let Some(raw) = part
            .trim()
            .strip_prefix('<')
            .and_then(|s| s.strip_suffix('>'))
        else {
            continue;
        };
        let Ok(original) = url::Url::parse(raw) else {
            continue;
        };
        if original.scheme() == "mailto"
            && original.query_pairs().any(|(key, _)| {
                !key.eq_ignore_ascii_case("subject") && !key.eq_ignore_ascii_case("body")
            })
        {
            continue;
        }
        let Ok(url) = net::link_allowed(raw) else {
            continue;
        };
        let Ok(parsed) = url::Url::parse(&url) else {
            continue;
        };
        if parsed.fragment().is_some() {
            continue;
        }
        match parsed.scheme() {
            "https"
                if parsed.port().is_none()
                    && matches!(parsed.host(), Some(url::Host::Domain(d))
                if d.contains('.') && !d.trim_end_matches('.').ends_with(".localhost") && !d.trim_end_matches('.').ends_with(".local")) =>
            {
                return Some(Destination {
                    url,
                    action: if one_click {
                        "Unsubscribe"
                    } else {
                        "Open in browser"
                    },
                });
            }
            "mailto"
                if !parsed.path().contains(['%', '?', '#', '/', ':'])
                    && super::normalize_address(parsed.path()).is_some() =>
            {
                mail = Some(Destination {
                    url,
                    action: "Open mail app",
                });
            }
            _ => {}
        }
    }
    mail
}

impl Destination {
    pub fn fingerprint(&self) -> String {
        format!(
            "{:x}",
            Sha256::digest(format!("{}\0{}", self.action, self.url))
        )
    }

    pub fn execute(&self) -> crate::Result<&'static str> {
        let post = self.action == "Unsubscribe";
        let ok = if post {
            net::public_http(20)
                .post(self.url.as_str())
                .header("Content-Type", "application/x-www-form-urlencoded")
                .send(POST)
                .is_ok_and(|r| r.status().is_success())
        } else {
            net::open_link(&self.url, net::open_browser).is_ok()
        };
        tracing::info!(post, ok, "newsletter action completed");
        if !ok {
            return Err(crate::i18n::tr(FAILED).into());
        }
        Ok(if post {
            crate::i18n::tr("Unsubscribe request accepted.")
        } else {
            crate::i18n::tr("Destination opened. Finish unsubscribing there.")
        })
    }
}

pub fn settings(provider: &str, google: bool) -> Option<&'static str> {
    match provider {
        "outlook" => Some("https://outlook.office.com/mail/options/mail/junkEmail"),
        "imap" if google => Some("https://mail.google.com/mail/u/0/#settings/filters"),
        "proton-native" | "proton" | "proton-bridge" => {
            Some("https://account.proton.me/mail/filters")
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn review_prefers_https_and_binds_the_method() {
        let mut msg = json!({});
        crate::rules::apply_loop_headers(
            &mut msg,
            [
                (
                    "list-unsubscribe",
                    "<mailto:leave@news.test>, <https://news.test/remove?t=123>",
                ),
                ("List-Unsubscribe-Post", POST),
            ],
        );
        let dest = destination(&msg).unwrap();
        assert_eq!(dest.action, "Unsubscribe");
        assert_eq!(dest.url, "https://news.test/remove?t=123");
        msg["listUnsubscribePost"] = json!([POST, POST]);
        let open = destination(&msg).unwrap();
        assert_eq!(open.action, "Open in browser");
        assert_ne!(dest.fingerprint(), open.fingerprint());
        assert!(!dest.fingerprint().contains("news.test"));
    }

    #[test]
    fn reject_unsafe_or_ambiguous_targets() {
        for raw in [
            "http://news.test",
            "https://name@news.test",
            "https://127.0.0.1",
            "https://localhost",
            "javascript:alert(1)",
            "mailto:x@test.org?bcc=other@test.org",
            "mailto:x@test.org?subject=x%0abcc:y",
            "mailto:",
        ] {
            assert!(
                destination(&json!({"ruleHeaders":[["List-Unsubscribe",format!("<{raw}>")]]}))
                    .is_none(),
                "{raw}"
            );
        }
        assert!(destination(
            &json!({"listUnsubscribeValues":["<https://a.test>", "<https://b.test>"]})
        )
        .is_none());
        let msg = json!({"internetMessageHeaders":[{"name":"List-Unsubscribe","value":"<mailto:leave@news.test?subject=stop>"}]});
        assert_eq!(destination(&msg).unwrap().action, "Open mail app");
    }

    #[test]
    fn provider_routes_are_fixed() {
        assert!(settings("imap", false).is_none());
        for (provider, google) in [("imap", true), ("outlook", false), ("proton-native", false)] {
            assert!(settings(provider, google).unwrap().starts_with("https://"));
        }
    }
}
