//! Microsoft rights protection: what the sender of a message allows, and what
//! a message Bareed sends asks Exchange to enforce.
use crate::{i18n::tr, store::val, Result};
use serde_json::{json, Value};

/// What someone wants to do with a message.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Act {
    Forward,
    Print,
    Export,
}

/// The rights that come with a message.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Rights {
    /// Only Outlook, signed in to the organization, can decrypt it.
    pub locked: bool,
    pub do_not_forward: bool,
    pub no_print: bool,
    pub no_export: bool,
    /// The name of the sensitivity label.
    pub label: String,
}

impl Rights {
    pub(crate) fn allows(&self, act: Act) -> bool {
        match act {
            // Without the license nobody can tell what a locked message
            // allows, so it is treated as the strictest kind.
            _ if self.locked => false,
            Act::Forward => !self.do_not_forward,
            Act::Print => !self.do_not_forward && !self.no_print,
            Act::Export => !self.do_not_forward && !self.no_export,
        }
    }
    pub(crate) fn restricts(&self) -> bool {
        [Act::Forward, Act::Print, Act::Export]
            .iter()
            .any(|a| !self.allows(*a))
    }
}

/// `MSIP_Label_<id>_Name=Confidential;` as Outlook writes labels in mail.
fn label(header: &str) -> String {
    let named = |suffix: &str| {
        header.split(';').find_map(|part| {
            let (key, value) = part.split_once('=')?;
            let key = key.trim().to_ascii_lowercase();
            (key.starts_with("msip_label_") && key.ends_with(suffix)).then(|| {
                crate::bidi::strip_bidi_controls(value)
                    .chars()
                    .filter(|c| !c.is_control())
                    .take(80)
                    .collect::<String>()
                    .trim()
                    .to_owned()
            })
        })
    };
    if named("_enabled").is_some_and(|v| v.eq_ignore_ascii_case("false")) {
        return String::new();
    }
    named("_name").unwrap_or_default()
}

/// What the headers of a message say, kept with it. `None` for most mail.
pub(crate) fn from_headers<'a>(
    headers: impl IntoIterator<Item = (&'a str, &'a str)>,
) -> Option<Value> {
    let mut found = json!({});
    for (name, value) in headers {
        let name = name.trim();
        if name.eq_ignore_ascii_case("Content-Class")
            && value.trim().eq_ignore_ascii_case("rpmsg.message")
        {
            found["rpmsg"] = json!(true);
        } else if name.eq_ignore_ascii_case("msip_labels") {
            let name = label(value);
            if !name.is_empty() {
                found["label"] = json!(name);
            }
        }
    }
    found
        .as_object()
        .is_some_and(|o| !o.is_empty())
        .then_some(found)
}

fn is_license_file(file: &Value) -> bool {
    val(file, "/contentType")
        .to_ascii_lowercase()
        .contains("rpmsg")
        || val(file, "/name").to_ascii_lowercase().ends_with(".rpmsg")
}

/// The rights of a stored message, or `None` when nothing limits it.
pub(crate) fn of(message: &Value) -> Option<Rights> {
    let kept = &message["rights"];
    let refused = |name: &str| message[name] == false || kept[name] == false;
    let files = ["attachments", "attachmentList"]
        .iter()
        .flat_map(|list| message[*list].as_array().into_iter().flatten());
    let rights = Rights {
        locked: kept["rpmsg"] == true || files.into_iter().any(is_license_file),
        do_not_forward: refused("isForwardAllowed"),
        no_print: refused("isPrintAllowed"),
        no_export: refused("isExportAllowed"),
        label: val(kept, "/label"),
    };
    (rights != Rights::default()).then_some(rights)
}

/// Refuses what the sender does not allow, whichever way it was asked for.
pub(crate) fn check(message: &Value, act: Act) -> Result<()> {
    let Some(rights) = of(message).filter(|r| !r.allows(act)) else {
        return Ok(());
    };
    tracing::info!(
        event = "rights.refused",
        act = ?act,
        locked = rights.locked,
        "Refused an action on a protected message"
    );
    Err(tr(match act {
        Act::Forward => "This message is protected. It can't be forwarded from Bareed.",
        Act::Print => "This message is protected. It can't be printed from Bareed.",
        Act::Export => "This message is protected. It can't be exported from Bareed.",
    })
    .into())
}

/// What the message form offers, in its order.
pub(crate) const POLICIES: [&str; 3] = ["", "encrypt-only", "do-not-forward"];

/// The policy a draft asks for. `doNotForward` and `microsoftProtection` are
/// what drafts of earlier versions could hold.
pub(crate) fn requested(draft: &Value) -> Option<&'static str> {
    let named = |v: &Value| POLICIES[1..].iter().copied().find(|p| v == *p);
    if draft["doNotForward"] == true {
        return Some("do-not-forward");
    }
    named(&draft["rightsPolicy"]).or_else(|| named(&draft["microsoftProtection"]))
}

fn label_id(draft: &Value) -> Option<String> {
    uuid::Uuid::parse_str(val(draft, "/sensitivityLabel").trim())
        .ok()
        .map(|id| id.hyphenated().to_string())
}

/// Whether an option of a draft asks for nothing: it isn't there, is off, or
/// is only spaces.
pub(crate) fn unset(option: &Value) -> bool {
    match option {
        Value::Null | Value::Bool(false) => true,
        Value::String(text) => text.trim().is_empty(),
        _ => false,
    }
}

/// Whether a draft asks for a Microsoft protection or a sensitivity label,
/// which only its own account can give it.
pub(crate) fn asks(draft: &Value) -> bool {
    [
        "rightsPolicy",
        "doNotForward",
        "microsoftProtection",
        "sensitivityLabel",
    ]
    .iter()
    .any(|key| !unset(&draft[*key]))
}

/// Whether the draft can be sent with what it asks for.
pub(crate) fn validate(config: &Value, draft: &Value) -> Result<()> {
    let set = |key: &str| !unset(&draft[key]);
    let policy = ["doNotForward", "microsoftProtection", "rightsPolicy"]
        .iter()
        .any(|k| set(k));
    let label = !val(draft, "/sensitivityLabel").trim().is_empty();
    if !policy && !label {
        return Ok(());
    }
    if !crate::avatar::is_microsoft_work_account(config) {
        return Err(tr("Do Not Forward, Encrypt-Only and sensitivity labels need a Microsoft 365 work or school account.").into());
    }
    if label && label_id(draft).is_none() {
        return Err(
            tr("Enter the ID of the sensitivity label, as your administrator gave it.").into(),
        );
    }
    if policy && requested(draft).is_none() {
        return Err(tr("Choose the protection again.").into());
    }
    if super::protection::requested(draft) {
        return Err(
            tr("Choose either Microsoft protection or S/MIME and OpenPGP, not both.").into(),
        );
    }
    Ok(())
}

/// The header mail flow rules of the organization can act on. Graph has no
/// call that encrypts a message.
pub(crate) const HEADER: &str = "x-bareed-protection";
const LABELS: &str = "String {00020386-0000-0000-C000-000000000046} Name msip_labels";

/// Puts the request in a Graph message. Exchange, not Bareed, enforces it.
pub(crate) fn apply(draft: &Value, msg: &mut Value) {
    let mut push = |list: &str, item: Value| match msg[list].as_array_mut() {
        Some(items) => items.push(item),
        None => msg[list] = json!([item]),
    };
    let policy = requested(draft);
    if let Some(policy) = policy {
        push(
            "internetMessageHeaders",
            json!({"name":HEADER,"value":policy}),
        );
    }
    let label = label_id(draft);
    if let Some(id) = &label {
        let value = format!(
            "MSIP_Label_{id}_Enabled=true; MSIP_Label_{id}_Method=Privileged; MSIP_Label_{id}_SetDate={};",
            chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
        );
        push(
            "singleValueExtendedProperties",
            json!({"id":LABELS,"value":value}),
        );
    }
    if policy.is_some() || label.is_some() {
        tracing::info!(
            event = "rights.requested",
            policy = policy.unwrap_or("none"),
            label = label.is_some(),
            "Added protection metadata to an outgoing message"
        );
    }
}
