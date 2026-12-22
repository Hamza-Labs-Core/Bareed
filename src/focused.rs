//! Focused Inbox classification: Microsoft Graph `inferenceClassification`
//! values (`"focused"` / `"other"`) and local classification for IMAP/Proton
//! mailboxes based on bulk/newsletter headers, automated/noreply senders,
//! prior correspondence, and per-sender user overrides.
use crate::store::val;
use serde_json::Value;

pub const FOCUSED: &str = "focused";
pub const OTHER: &str = "other";

/// Normalizes a classification string to `"focused"` or `"other"`.
pub fn normalize(value: &str) -> Option<&'static str> {
    if value.eq_ignore_ascii_case(FOCUSED) {
        Some(FOCUSED)
    } else if value.eq_ignore_ascii_case(OTHER) {
        Some(OTHER)
    } else {
        None
    }
}

/// The effective inbox tab of a stored message. Missing or unknown values
/// default to `"focused"` so mail is never silently hidden in Other.
pub fn classification_of(msg: &Value) -> &'static str {
    normalize(&val(msg, "/inferenceClassification")).unwrap_or(FOCUSED)
}

/// Lowercase sender address of a message, or empty if absent. Look-alike and
/// hidden characters stay as received, so the sender never passes for the
/// person it imitates.
pub fn sender_address(msg: &Value) -> String {
    crate::rules::fold_address_raw(val(msg, "/from/emailAddress/address").trim_matches(' '))
}

/// Local parts commonly used by automated, bulk, and newsletter senders.
const AUTOMATED_EXACT: &[&str] = &[
    "noreply",
    "no-reply",
    "no_reply",
    "donotreply",
    "do-not-reply",
    "do_not_reply",
    "mailer-daemon",
    "postmaster",
    "newsletter",
    "newsletters",
    "notifications",
    "notification",
    "automated",
    "auto-confirm",
    "marketing",
    "promo",
    "promotions",
    "digest",
    "bounce",
    "bounces",
];

const NOREPLY_SUBSTRINGS: &[&str] = &[
    "noreply",
    "no-reply",
    "no_reply",
    "donotreply",
    "do-not-reply",
    "do_not_reply",
];

/// True when the sender address looks like an automated / noreply sender.
pub fn is_noreply_address(address: &str) -> bool {
    let addr = address.trim().to_lowercase();
    let Some((local, _domain)) = addr.rsplit_once('@') else {
        return false;
    };
    let local = local.trim_matches('"');
    // Strip plus-addressing tag (e.g. noreply+123@example.com).
    let base = local.split('+').next().unwrap_or(local);
    AUTOMATED_EXACT.contains(&base) || NOREPLY_SUBSTRINGS.iter().any(|p| base.contains(p))
}

/// True when the message carries bulk/newsletter/automated headers or comes
/// from an automated/noreply address.
pub fn looks_bulk(msg: &Value) -> bool {
    if msg["listUnsubscribe"] == true
        || msg["listUnsubscribe"].as_str().is_some_and(|s| !s.trim().is_empty())
    {
        return true;
    }
    if msg["listId"] == true || msg["listId"].as_str().is_some_and(|s| !s.trim().is_empty()) {
        return true;
    }
    let precedence = val(msg, "/precedence").trim().to_lowercase();
    if matches!(precedence.as_str(), "bulk" | "list" | "junk" | "auto_reply") {
        return true;
    }
    let auto_submitted = val(msg, "/autoSubmitted").trim().to_lowercase();
    if !auto_submitted.is_empty() && auto_submitted != "no" {
        return true;
    }
    let sender = sender_address(msg);
    if !sender.is_empty() && is_noreply_address(&sender) {
        return true;
    }
    false
}

/// Local Focused Inbox classifier for IMAP/Proton messages:
/// 1. A user sender override (`"Always move to Focused/Other"`) always wins.
/// 2. Prior correspondence with the sender keeps the message in Focused.
/// 3. Bulk/newsletter/automated mail (`List-Unsubscribe`, `Precedence: bulk`,
///    `List-Id`, `Auto-Submitted`, noreply senders) goes to Other.
/// 4. Everything else stays in Focused.
pub fn classify_imap(
    msg: &Value,
    sender_override: Option<&str>,
    has_prior_correspondence: bool,
) -> &'static str {
    if let Some(overridden) = sender_override.and_then(normalize) {
        return overridden;
    }
    if has_prior_correspondence {
        return FOCUSED;
    }
    if looks_bulk(msg) {
        return OTHER;
    }
    FOCUSED
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn msg(address: &str) -> Value {
        json!({
            "subject": "Hello",
            "from": {"emailAddress": {"name": "Sender", "address": address}},
            "body": {"content": "Hi"}
        })
    }

    #[test]
    fn imap_classifier_routes_bulk_newsletters_and_noreply_to_other() {
        let mut unsub = msg("news@shop.test");
        unsub["listUnsubscribe"] = json!(true);
        assert_eq!(classify_imap(&unsub, None, false), OTHER);

        let mut bulk = msg("digest@site.test");
        bulk["precedence"] = json!("bulk");
        assert_eq!(classify_imap(&bulk, None, false), OTHER);

        let mut list = msg("team@forum.test");
        list["precedence"] = json!("LIST");
        assert_eq!(classify_imap(&list, None, false), OTHER);

        let mut list_id = msg("updates@project.test");
        list_id["listId"] = json!(true);
        assert_eq!(classify_imap(&list_id, None, false), OTHER);

        let mut auto = msg("system@corp.test");
        auto["autoSubmitted"] = json!("auto-generated");
        assert_eq!(classify_imap(&auto, None, false), OTHER);

        for addr in [
            "noreply@bank.test",
            "no-reply@service.test",
            "DoNotReply@vendor.test",
            "alerts-noreply+42@cloud.test",
            "newsletter@daily.test",
            "notifications@github.test",
        ] {
            assert_eq!(classify_imap(&msg(addr), None, false), OTHER, "{addr}");
        }
    }

    #[test]
    fn imap_classifier_keeps_personal_mail_and_prior_correspondence_in_focused() {
        assert_eq!(classify_imap(&msg("alice@example.test"), None, false), FOCUSED);
        let mut auto_no = msg("bob@example.test");
        auto_no["autoSubmitted"] = json!("no");
        assert_eq!(classify_imap(&auto_no, None, false), FOCUSED);

        // Prior correspondence keeps a sender in Focused even with a bulk header.
        let mut unsub = msg("partner@example.test");
        unsub["listUnsubscribe"] = json!(true);
        assert_eq!(classify_imap(&unsub, None, true), FOCUSED);
    }

    #[test]
    fn user_override_always_takes_precedence() {
        let mut unsub = msg("noreply@newsletter.test");
        unsub["listUnsubscribe"] = json!(true);
        assert_eq!(classify_imap(&unsub, Some(FOCUSED), false), FOCUSED);

        // Even a correspondent can be overridden to Other.
        assert_eq!(classify_imap(&msg("alice@example.test"), Some(OTHER), true), OTHER);
    }
}
