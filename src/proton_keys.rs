//! First-seen Proton recipient key pinning and change presentation.
//!
//! Fingerprints are stored encrypted per account in `Store` (`proton-key-pins`).
//! A recipient's first-seen active encryption key set is recorded on first send;
//! if `/core/v4/keys` later returns a different set, sending stops until the
//! user explicitly accepts the exact new fingerprint set.
use pgp::{composed::SignedPublicKey, types::KeyDetails};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// A single recipient whose Proton encryption keys differ from what Bareed
/// previously pinned for that address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyChange {
    pub email: String,
    pub previous: Vec<String>,
    pub current: Vec<String>,
}

/// Outcome of comparing observed recipient keys against the encrypted pin table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinDecision {
    /// Every recipient matched its pin, was first-seen, or matched an explicit
    /// user approval for the exact new fingerprint set.
    Proceed {
        /// Pin entries to save or update (empty `Vec` removes a cleared pin).
        updates: BTreeMap<String, Vec<String>>,
    },
    /// At least one previously pinned recipient's key set changed without
    /// matching user approval.
    Changed(Vec<KeyChange>),
}

/// Normalizes a recipient email address for pin table lookup.
pub fn normalize_recipient(email: &str) -> String {
    email.trim().to_ascii_lowercase()
}

/// Returns the sorted, deduplicated uppercase hex primary key fingerprints for
/// a recipient's active encryption keys.
pub fn fingerprints(keys: &[SignedPublicKey]) -> Vec<String> {
    let mut fps: Vec<String> = keys
        .iter()
        .map(|k| {
            k.fingerprint()
                .as_bytes()
                .iter()
                .map(|b| format!("{b:02X}"))
                .collect::<String>()
        })
        .collect();
    fps.sort();
    fps.dedup();
    fps
}

/// Normalizes a fingerprint list (uppercase hex, sorted, deduplicated).
pub fn normalize_fingerprints(fps: impl IntoIterator<Item = String>) -> Vec<String> {
    let mut out: Vec<String> = fps
        .into_iter()
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    out.sort();
    out.dedup();
    out
}

/// Compares observed recipient key sets against pinned ones and any explicit
/// user approvals (`accepted` maps normalized email -> exact approved new set).
pub fn compare_pins(
    pinned: &BTreeMap<String, Vec<String>>,
    observed: &BTreeMap<String, Vec<String>>,
    accepted: &BTreeMap<String, Vec<String>>,
) -> PinDecision {
    let mut updates = BTreeMap::new();
    let mut changes = Vec::new();
    for (raw_email, raw_fps) in observed {
        let email = normalize_recipient(raw_email);
        if email.is_empty() {
            continue;
        }
        let current = normalize_fingerprints(raw_fps.iter().cloned());
        match pinned.get(&email) {
            None => {
                // First time seeing encryption keys for this recipient: pin them.
                if !current.is_empty() {
                    updates.insert(email, current);
                }
            }
            Some(prev_raw) => {
                let previous = normalize_fingerprints(prev_raw.iter().cloned());
                if previous == current {
                    continue;
                }
                let approved = accepted
                    .get(&email)
                    .is_some_and(|acc| normalize_fingerprints(acc.iter().cloned()) == current);
                if approved {
                    updates.insert(email, current);
                } else {
                    changes.push(KeyChange {
                        email,
                        previous,
                        current,
                    });
                }
            }
        }
    }
    if changes.is_empty() {
        PinDecision::Proceed { updates }
    } else {
        changes.sort_by(|a, b| a.email.cmp(&b.email));
        PinDecision::Changed(changes)
    }
}

/// Formats a compact human-readable fingerprint label (first 16 hex chars in
/// 4-char groups) for confirmation dialogs.
pub fn short_fp(fps: &[String]) -> String {
    let Some(first) = fps.first() else {
        return crate::i18n::tr("no encryption key").to_owned();
    };
    let prefix: String = first.chars().take(16).collect();
    let grouped = prefix
        .as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" ");
    if fps.len() > 1 {
        format!("{grouped} (+{})", fps.len() - 1)
    } else {
        grouped
    }
}

/// Builds the `acceptKeyChanges` JSON map (`{ email: [fp, ...] }`) for a set of
/// reviewed key changes.
pub fn accept_map_from_changes(changes: &[KeyChange]) -> Value {
    let mut map = Map::new();
    for c in changes {
        map.insert(normalize_recipient(&c.email), json!(c.current));
    }
    Value::Object(map)
}

/// Parses an `acceptKeyChanges` JSON object into a normalized map.
pub fn parse_accept_map(v: &Value) -> BTreeMap<String, Vec<String>> {
    let mut out = BTreeMap::new();
    let Some(obj) = v.as_object() else {
        return out;
    };
    for (email, fps) in obj {
        let Some(arr) = fps.as_array() else {
            continue;
        };
        let list: Vec<String> = arr
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        out.insert(normalize_recipient(email), normalize_fingerprints(list));
    }
    out
}

/// Parses a `checkProtonKeys` JSON object into a normalized map.
pub fn parse_observed_map(v: &Value) -> BTreeMap<String, Vec<String>> {
    parse_accept_map(v)
}

/// Parses a `protonKeyChanges` JSON array into `Vec<KeyChange>`.
pub fn parse_changes(v: &Value) -> Vec<KeyChange> {
    serde_json::from_value::<Vec<KeyChange>>(v.clone()).unwrap_or_default()
}

/// Compact one-line delivery note stored on Outbox/Draft records when sending
/// stops for a recipient key change.
pub fn delivery_note(changes: &[KeyChange]) -> String {
    match changes {
        [one] => crate::i18n::tr1(
            "Recipient encryption key changed for {}. Review before sending.",
            &crate::bidi::safe_address(&one.email),
        ),
        many => {
            let names = many
                .iter()
                .map(|c| crate::bidi::safe_address(&c.email))
                .collect::<Vec<_>>()
                .join(", ");
            crate::i18n::tr1(
                "Recipient encryption keys changed for {}. Review before sending.",
                &names,
            )
        }
    }
}

/// Detailed prompt shown when asking the user to trust a rotated key and send.
pub fn change_prompt(changes: &[KeyChange]) -> String {
    match changes {
        [one] if one.current.is_empty() => crate::i18n::tr2(
            "Proton no longer returned an encryption key for {} (previously {}). Sending would not be end-to-end encrypted. Send anyway?",
            &crate::bidi::safe_address(&one.email),
            &short_fp(&one.previous),
        ),
        [one] => crate::i18n::tr_fmt(
            "The Proton encryption key for {} changed ({} → {}). This is normal after a key rotation, or could mean the key was altered. Trust the new key and send?",
            &[
                &crate::bidi::safe_address(&one.email),
                &short_fp(&one.previous),
                &short_fp(&one.current),
            ],
        ),
        many => {
            let list = many
                .iter()
                .map(|c| {
                    format!(
                        "{} ({} → {})",
                        crate::bidi::safe_address(&c.email),
                        short_fp(&c.previous),
                        short_fp(&c.current)
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            crate::i18n::tr1(
                "The Proton encryption keys changed: {}. This is normal after a key rotation, or could mean a key was altered. Trust the new keys and send?",
                &list,
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pins_first_seen_detects_change_and_requires_exact_approval() {
        let mut pinned = BTreeMap::new();
        let observed_k1 = BTreeMap::from([("Alice@Proton.ME".into(), vec!["aaaa1111bbbb2222".into()])]);

        // First seen: proceeds and records the pin.
        let decision = compare_pins(&pinned, &observed_k1, &BTreeMap::new());
        assert_eq!(
            decision,
            PinDecision::Proceed {
                updates: BTreeMap::from([("alice@proton.me".into(), vec!["AAAA1111BBBB2222".into()])]),
            }
        );
        if let PinDecision::Proceed { updates } = decision {
            pinned.extend(updates);
        }

        // Same key later: proceeds with no update.
        assert_eq!(
            compare_pins(&pinned, &observed_k1, &BTreeMap::new()),
            PinDecision::Proceed { updates: BTreeMap::new() }
        );

        // Key rotates to K2: stops and reports the exact diff.
        let observed_k2 = BTreeMap::from([("alice@proton.me".into(), vec!["cccc3333dddd4444".into()])]);
        let changed = compare_pins(&pinned, &observed_k2, &BTreeMap::new());
        let PinDecision::Changed(list) = changed else {
            panic!("expected key change, got {changed:?}");
        };
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].email, "alice@proton.me");
        assert_eq!(list[0].previous, vec!["AAAA1111BBBB2222"]);
        assert_eq!(list[0].current, vec!["CCCC3333DDDD4444"]);

        // Approving a different key (K3) does NOT approve K2.
        let wrong_accept = BTreeMap::from([("alice@proton.me".into(), vec!["EEEE5555FFFF6666".into()])]);
        assert!(matches!(
            compare_pins(&pinned, &observed_k2, &wrong_accept),
            PinDecision::Changed(_)
        ));

        // Approving exact K2 proceeds and updates the pin.
        let accept = parse_accept_map(&accept_map_from_changes(&list));
        assert_eq!(
            compare_pins(&pinned, &observed_k2, &accept),
            PinDecision::Proceed {
                updates: BTreeMap::from([("alice@proton.me".into(), vec!["CCCC3333DDDD4444".into()])]),
            }
        );

        // Downgrade to no key is also caught as a change.
        let observed_none = BTreeMap::from([("alice@proton.me".into(), vec![])]);
        assert!(matches!(
            compare_pins(&pinned, &observed_none, &BTreeMap::new()),
            PinDecision::Changed(_)
        ));
    }
}
