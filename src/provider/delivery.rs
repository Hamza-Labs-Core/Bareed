//! Per-message settings are draft data. Never mutate the connection config.
use super::mime;
use crate::{i18n, store::val, Result};
use serde_json::{json, Value};

pub fn single(raw: &str) -> Option<String> {
    if raw.contains(['\r', '\n']) {
        return None;
    }
    let list = mime::recipients(raw).ok()?;
    let [(_, address)] = list.as_slice() else {
        return None;
    };
    Some(address.clone())
}

// Graph sendMail has no enforceable IRM/Do Not Forward flags. A sensitivity
// header is informational and must never stand in for a rights policy.
fn protection_unavailable(config: &Value, draft: &Value) -> bool {
    ["doNotForward", "microsoftProtection"].iter().any(|field| {
        let v = &draft[*field];
        !v.is_null() && v.as_bool() != Some(false) && v != ""
    })
        || (super::protection::requested(draft)
            && (!matches!(config["provider"].as_str(), Some("imap" | "outlook"))
                || draft["rawMime"].is_string()))
}

pub fn validate(config: &Value, draft: &Value) -> Result<()> {
    if let Some(links) = draft["oneDriveLinks"].as_object() {
        let recipients = super::protection::recipients(draft)?;
        for (link, approved) in links {
            let retained = draft["body"].as_str().is_some_and(|text| text.contains(link.as_str()))
                || draft["html"].as_str().is_some_and(|html| {
                    html.contains(link.as_str()) || html.contains(link.replace('&', "&amp;").as_str())
                });
            if retained && (config["provider"] != "outlook" || *approved != json!(recipients)) {
                tracing::warn!("Stopped delivery after OneDrive recipients changed");
                return Err(i18n::tr("Recipients changed. Remove the OneDrive link or restore the reviewed addresses.").into());
            }
        }
    }
    if protection_unavailable(config, draft) {
        return Err(i18n::tr(super::protection::RIGHTS_UNAVAILABLE).into());
    }
    let selected = val(draft, "/deliveryFrom");
    if !selected.is_empty()
        && (!matches!(config["provider"].as_str(), Some("imap" | "outlook"))
            || single(&selected).as_deref() != Some(selected.as_str())
            || !(selected.eq_ignore_ascii_case(&val(config, "/email"))
                || config["providerAliases"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .any(|a| {
                        a.as_str()
                            .is_some_and(|v| v.eq_ignore_ascii_case(&selected))
                    })))
    {
        tracing::warn!("Rejected unauthorized message sender");
        return Err(i18n::tr("Choose an authorized From address.").into());
    }
    let reply = val(draft, "/messageReplyTo");
    if !reply.trim().is_empty() && single(&reply).is_none() {
        return Err(i18n::tr("Enter one reply-to address.").into());
    }
    Ok(())
}

pub fn identity(config: &Value, draft: &Value) -> mime::Identity {
    let mut identity = mime::Identity::of(config);
    let reply = val(draft, "/messageReplyTo");
    if !reply.trim().is_empty() {
        identity.reply_to = reply;
    }
    identity
}

pub fn graph(d: &Value, msg: &mut Value) {
    if let Some(address) = d["deliveryFrom"].as_str().filter(|s| !s.is_empty()) {
        msg["from"] = json!({"emailAddress":{"address":address}});
    }
    if let Some(level @ ("high" | "low")) = d["messageImportance"].as_str() {
        msg["importance"] = json!(level);
    }
    for key in ["isReadReceiptRequested", "isDeliveryReceiptRequested"] {
        if d[key] == true {
            msg[key] = json!(true);
        }
    }
    let sensitivity = match d["messageSensitivity"].as_str() {
        Some("Personal") => "1",
        Some("Private") => "2",
        Some("Company-Confidential") => "3",
        _ => return,
    };
    let prop = json!({"id":"Integer 0x0036","value":sensitivity});
    if let Some(properties) = msg["singleValueExtendedProperties"].as_array_mut() {
        properties.push(prop)
    } else {
        msg["singleValueExtendedProperties"] = json!([prop]);
    }
}

#[derive(Debug, PartialEq)]
pub enum Decision {
    Skip,
    Ask(String),
    Send(String),
}
pub fn decision(policy: &str, m: &Value, own: &str) -> Decision {
    if policy == "Never" || m["isReadReceiptRequested"] != true || m["isDraft"] == true {
        return Decision::Skip;
    }
    let from = val(m, "/from/emailAddress/address");
    let Some(to) = single(m["receiptTo"].as_str().unwrap_or(&from)) else {
        return Decision::Skip;
    };
    if to.eq_ignore_ascii_case(own) || from.eq_ignore_ascii_case(own) {
        return Decision::Skip;
    }
    // A third-party notification target requires explicit consent.
    if policy == "Always" && to.eq_ignore_ascii_case(&from) {
        Decision::Send(to)
    } else {
        Decision::Ask(to)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn policies_and_third_party_consent() {
        let mut m =
            json!({"from":{"emailAddress":{"address":"a@x.test"}},"isReadReceiptRequested":true});
        let decide = |p, m: &Value| decision(p, m, "me@x.test");
        assert_eq!(decide("", &m), Decision::Ask("a@x.test".into()));
        assert_eq!(decide("Ask", &m), Decision::Ask("a@x.test".into()));
        assert_eq!(decide("Never", &m), Decision::Skip);
        assert_eq!(decide("Always", &m), Decision::Send("a@x.test".into()));
        m["receiptTo"] = json!("other@x.test");
        assert!(matches!(decide("Always", &m), Decision::Ask(_)));
        m["isReadReceiptRequested"] = json!(false);
        assert_eq!(decide("Always", &m), Decision::Skip);
    }
    #[test]
    fn receipt_request_and_durable_claim() {
        let raw = b"From: a@x.test\r\nDisposition-Notification-To: a@x.test\r\nMessage-ID: <one@x.test>\r\n\r\nhi";
        let message = mime::read(raw, chrono::Utc::now().fixed_offset());
        assert_eq!(
            decision("Always", &message, "me@x.test"),
            Decision::Send("a@x.test".into())
        );
        let dir = tempfile::tempdir().unwrap();
        let store = crate::store::Store::open(dir.path()).unwrap();
        assert!(store.claim_receipt("mailbox", "<one@x.test>").unwrap());
        assert!(!store.claim_receipt("mailbox", "<one@x.test>").unwrap());
        assert!(store.claim_receipt("other", "<one@x.test>").unwrap());
        let bytes = mime::build("me@x.test",&json!({"receiptOriginal":"<one@x.test>","to":"a@x.test","autoSubmitted":"auto-replied"})).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        assert!(text.contains("multipart/report"));
        assert!(text.contains("message/disposition-notification"));
    }

    #[test]
    fn authorized_sender_and_one_message_options() {
        let c = json!({"provider":"outlook","email":"me@x.test","aliases":["fake@x.test"],"providerAliases":["team@x.test"],"replyTo":"default@x.test"});
        let mut d = json!({"to":"user@x.test","deliveryFrom":"team@x.test","messageReplyTo":"once@x.test","messageImportance":"high","messageSensitivity":"Private","isReadReceiptRequested":true,"isDeliveryReceiptRequested":true});
        validate(&c, &d).unwrap();
        let mut msg = json!({});
        graph(&d, &mut msg);
        assert_eq!(msg["from"]["emailAddress"]["address"], "team@x.test");
        assert_eq!(msg["singleValueExtendedProperties"][0]["value"], "2");
        assert_eq!(msg["importance"], "high");
        assert_eq!(msg["isReadReceiptRequested"], true);
        assert_eq!(msg["isDeliveryReceiptRequested"], true);
        let bytes = mime::build_as(&identity(&c, &d), "team@x.test", &d).unwrap();
        let text = String::from_utf8_lossy(&bytes).to_ascii_lowercase();
        for h in [
            "importance: high",
            "sensitivity: private",
            "disposition-notification-to: team@x.test",
            "return-receipt-to: team@x.test",
            "once@x.test",
        ] {
            assert!(text.contains(h), "{h}")
        }
        assert_eq!(identity(&c, &json!({})).reply_to, "default@x.test");
        d["deliveryFrom"] = json!("fake@x.test");
        assert!(validate(&c, &d).is_err());
        d["deliveryFrom"] = json!("");
        d["messageReplyTo"] = json!("a@x.test,b@x.test");
        assert!(validate(&c, &d).is_err());
    }
}
