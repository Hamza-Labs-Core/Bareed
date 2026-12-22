//! First-seen Proton recipient key pinning and change presentation.
//!
//! Fingerprints are stored encrypted per account in `Store` (`proton-key-pins`).
//! A recipient's first-seen active encryption key set is recorded on first send;
//! if `/core/v4/keys` later returns a new/unseen fingerprint or drops encryption,
//! sending stops until the user explicitly accepts the exact observed key set.
use pgp::{composed::SignedPublicKey, types::KeyDetails};
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};
use std::collections::BTreeMap;

/// Stored per-recipient pin record.
///
/// When a user accepts a downgrade to "no encryption key", `fingerprints`
/// retains the last trusted key set while `allow_unencrypted` is `true` so:
/// - subsequent unencrypted sends do not re-prompt while still unencrypted,
/// - returning to a previously trusted key proceeds silently and restores pinning,
/// - any unseen key still prompts before sending.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PinEntry {
    pub fingerprints: Vec<String>,
    #[serde(default, rename = "allowUnencrypted")]
    pub allow_unencrypted: bool,
}

/// A single recipient whose Proton encryption keys differ from what Bareed
/// previously pinned for that address.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct KeyChange {
    pub email: String,
    pub previous: Vec<String>,
    pub current: Vec<String>,
}

/// Added and removed fingerprints between two key sets.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FingerprintDiff {
    pub added: Vec<String>,
    pub removed: Vec<String>,
}

/// Outcome of comparing observed recipient keys against the encrypted pin table.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PinDecision {
    /// Every recipient matched its pin, narrowed to a trusted non-empty subset,
    /// was first-seen, stayed in an accepted unencrypted state, returned to a
    /// previously trusted key, or matched an explicit user approval for the
    /// exact observed fingerprint set.
    Proceed {
        /// Pin entries to save or update.
        updates: BTreeMap<String, PinEntry>,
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

/// Computes which fingerprints were added and which were removed.
pub fn diff_fingerprints(previous: &[String], current: &[String]) -> FingerprintDiff {
    let prev = normalize_fingerprints(previous.iter().cloned());
    let curr = normalize_fingerprints(current.iter().cloned());
    let added = curr.iter().filter(|fp| !prev.contains(fp)).cloned().collect();
    let removed = prev.iter().filter(|fp| !curr.contains(fp)).cloned().collect();
    FingerprintDiff { added, removed }
}

/// Parses an encrypted pin table from JSON, supporting both the current
/// `{ email: { "fingerprints": [...], "allowUnencrypted": bool } }` format
/// and the earlier `{ email: [...] }` array format.
pub fn parse_pin_table(v: &Value) -> BTreeMap<String, PinEntry> {
    let mut out = BTreeMap::new();
    let Some(obj) = v.as_object() else {
        return out;
    };
    for (email, entry) in obj {
        let key = normalize_recipient(email);
        if key.is_empty() {
            continue;
        }
        if let Some(arr) = entry.as_array() {
            let fps = normalize_fingerprints(
                arr.iter().filter_map(Value::as_str).map(str::to_owned),
            );
            if !fps.is_empty() {
                out.insert(
                    key,
                    PinEntry {
                        fingerprints: fps,
                        allow_unencrypted: false,
                    },
                );
            }
        } else if let Some(map) = entry.as_object() {
            let fps = map
                .get("fingerprints")
                .and_then(Value::as_array)
                .map(|arr| {
                    normalize_fingerprints(
                        arr.iter().filter_map(Value::as_str).map(str::to_owned),
                    )
                })
                .unwrap_or_default();
            let allow_unencrypted = map
                .get("allowUnencrypted")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if !fps.is_empty() {
                out.insert(
                    key,
                    PinEntry {
                        fingerprints: fps,
                        allow_unencrypted,
                    },
                );
            }
        }
    }
    out
}

/// Compares observed recipient key sets against pinned ones and any explicit
/// user approvals (`accepted` maps normalized email -> exact approved new set).
pub fn compare_pins(
    pinned: &BTreeMap<String, PinEntry>,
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
                    updates.insert(
                        email,
                        PinEntry {
                            fingerprints: current,
                            allow_unencrypted: false,
                        },
                    );
                }
            }
            Some(entry) => {
                let previous = normalize_fingerprints(entry.fingerprints.iter().cloned());
                if current.is_empty() {
                    if entry.allow_unencrypted {
                        // Already accepted unencrypted state; don't re-prompt while still no key.
                        continue;
                    }
                    let approved = accepted
                        .get(&email)
                        .is_some_and(|acc| normalize_fingerprints(acc.iter().cloned()).is_empty());
                    if approved {
                        // Keep the last trusted fingerprints alongside allow_unencrypted = true.
                        updates.insert(
                            email,
                            PinEntry {
                                fingerprints: previous,
                                allow_unencrypted: true,
                            },
                        );
                    } else {
                        changes.push(KeyChange {
                            email,
                            previous,
                            current,
                        });
                    }
                    continue;
                }

                // Non-empty observed set: if every observed key is already trusted
                // (exact match, normal rotation narrowing [A, B] -> [A], or a trusted
                // key returning after an accepted unencrypted period), proceed silently
                // and narrow/restore the pin.
                let all_trusted = current.iter().all(|fp| previous.contains(fp));
                if all_trusted {
                    if current != previous || entry.allow_unencrypted {
                        updates.insert(
                            email,
                            PinEntry {
                                fingerprints: current,
                                allow_unencrypted: false,
                            },
                        );
                    }
                    continue;
                }

                // At least one new, unseen fingerprint appeared: require exact approval.
                let approved = accepted
                    .get(&email)
                    .is_some_and(|acc| normalize_fingerprints(acc.iter().cloned()) == current);
                if approved {
                    updates.insert(
                        email,
                        PinEntry {
                            fingerprints: current,
                            allow_unencrypted: false,
                        },
                    );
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

/// Formats one fingerprint into readable 4-character hex groups (first 16 hex chars).
pub fn format_fp(fp: &str) -> String {
    let prefix: String = fp.trim().to_ascii_uppercase().chars().take(16).collect();
    prefix
        .as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).unwrap_or_default())
        .collect::<Vec<_>>()
        .join(" ")
}

/// Formats one recipient's fingerprint change explicitly naming which
/// fingerprints were added and which were removed.
pub fn format_change_detail(change: &KeyChange) -> String {
    let diff = diff_fingerprints(&change.previous, &change.current);
    let fmt_list = |list: &[String]| {
        list.iter()
            // Isolated, or Arabic text would show the groups in reverse.
            .map(|fp| crate::bidi::isolate_ltr(&format_fp(fp)))
            .collect::<Vec<_>>()
            .join(", ")
    };
    if change.current.is_empty() {
        return crate::i18n::tr1(
            "No encryption key returned (removed: {})",
            &fmt_list(&diff.removed),
        );
    }
    match (!diff.added.is_empty(), !diff.removed.is_empty()) {
        (true, true) => crate::i18n::tr2(
            "Added: {} · Removed: {}",
            &fmt_list(&diff.added),
            &fmt_list(&diff.removed),
        ),
        (true, false) => crate::i18n::tr1("Added: {}", &fmt_list(&diff.added)),
        (false, true) => crate::i18n::tr1("Removed: {}", &fmt_list(&diff.removed)),
        (false, false) => String::new(),
    }
}

/// Builds one `(recipient, detail)` row per changed recipient for the
/// scrollable read-only confirmation list.
pub fn change_rows(changes: &[KeyChange]) -> Vec<(String, String)> {
    changes
        .iter()
        .map(|c| (crate::bidi::safe_address(&c.email), format_change_detail(c)))
        .collect()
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

/// Short intro sentence shown below the scrollable recipient key-change list.
pub fn change_prompt(changes: &[KeyChange]) -> String {
    if changes.iter().any(|c| c.current.is_empty()) {
        crate::i18n::tr(
            "Proton no longer returned an encryption key for one or more recipients. Sending would not be end-to-end encrypted. Review the changes below before sending.",
        )
        .to_owned()
    } else {
        crate::i18n::tr(
            "Recipient Proton encryption keys changed. This is normal after a key rotation, or could mean a key was altered. Review the changes below before sending.",
        )
        .to_owned()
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
                updates: BTreeMap::from([(
                    "alice@proton.me".into(),
                    PinEntry {
                        fingerprints: vec!["AAAA1111BBBB2222".into()],
                        allow_unencrypted: false,
                    }
                )]),
            }
        );
        if let PinDecision::Proceed { updates } = decision {
            pinned.extend(updates);
        }

        // Same key later: proceeds with no update.
        assert_eq!(
            compare_pins(&pinned, &observed_k1, &BTreeMap::new()),
            PinDecision::Proceed {
                updates: BTreeMap::new()
            }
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
                updates: BTreeMap::from([(
                    "alice@proton.me".into(),
                    PinEntry {
                        fingerprints: vec!["CCCC3333DDDD4444".into()],
                        allow_unencrypted: false,
                    }
                )]),
            }
        );
    }

    #[test]
    fn key_change_detail_lists_added_and_removed_fingerprints() {
        // Finding 2: [A, B] -> [A, C] must explicitly show C added and B removed
        // (never "A (+1) -> A (+1)").
        let change = KeyChange {
            email: "alice@proton.me".into(),
            previous: vec!["AAAA111100001111".into(), "BBBB222200002222".into()],
            current: vec!["AAAA111100001111".into(), "CCCC333300003333".into()],
        };
        let detail = format_change_detail(&change);
        assert!(
            detail.contains("\u{2066}CCCC 3333 0000 3333\u{2069}"),
            "must show added fingerprint C: {detail}"
        );
        assert!(
            detail.contains("\u{2066}BBBB 2222 0000 2222\u{2069}"),
            "must show removed fingerprint B: {detail}"
        );
        assert!(
            !detail.contains("AAAA 1111"),
            "unchanged fingerprint A should not obscure the diff: {detail}"
        );
        assert!(!detail.contains("(+1)"), "must not collapse into (+1): {detail}");
    }

    #[test]
    fn rotation_subset_narrowing_proceeds_silently_while_new_key_still_asks() {
        // Finding 5: [A, B] -> [A] is the normal end of key rotation.
        let mut pinned = BTreeMap::from([(
            "alice@proton.me".into(),
            PinEntry {
                fingerprints: vec!["AAAA111100001111".into(), "BBBB222200002222".into()],
                allow_unencrypted: false,
            },
        )]);

        let narrowed = compare_pins(
            &pinned,
            &BTreeMap::from([("alice@proton.me".into(), vec!["AAAA111100001111".into()])]),
            &BTreeMap::new(),
        );
        assert_eq!(
            narrowed,
            PinDecision::Proceed {
                updates: BTreeMap::from([(
                    "alice@proton.me".into(),
                    PinEntry {
                        fingerprints: vec!["AAAA111100001111".into()],
                        allow_unencrypted: false,
                    }
                )]),
            }
        );
        if let PinDecision::Proceed { updates } = narrowed {
            pinned.extend(updates);
        }

        // After narrowing to [A], re-introducing an unseen key C (or even adding C alongside A) must ask.
        let with_new = compare_pins(
            &pinned,
            &BTreeMap::from([(
                "alice@proton.me".into(),
                vec!["AAAA111100001111".into(), "CCCC333300003333".into()],
            )]),
            &BTreeMap::new(),
        );
        assert!(matches!(with_new, PinDecision::Changed(_)), "{with_new:?}");
    }

    #[test]
    fn accepting_no_key_retains_last_trusted_pin_and_loads_legacy_format() {
        // Finding 6: legacy array format loads seamlessly.
        let legacy_json = json!({"alice@proton.me": ["AAAA111100001111"]});
        let mut pinned = parse_pin_table(&legacy_json);
        assert_eq!(
            pinned.get("alice@proton.me"),
            Some(&PinEntry {
                fingerprints: vec!["AAAA111100001111".into()],
                allow_unencrypted: false,
            })
        );

        // Downgrade to no key asks first.
        let observed_none = BTreeMap::from([("alice@proton.me".into(), vec![])]);
        assert!(matches!(
            compare_pins(&pinned, &observed_none, &BTreeMap::new()),
            PinDecision::Changed(_)
        ));

        // Accepting "no key" keeps A as last trusted fingerprint alongside allow_unencrypted=true.
        let accept_none = BTreeMap::from([("alice@proton.me".into(), vec![])]);
        let decision = compare_pins(&pinned, &observed_none, &accept_none);
        assert_eq!(
            decision,
            PinDecision::Proceed {
                updates: BTreeMap::from([(
                    "alice@proton.me".into(),
                    PinEntry {
                        fingerprints: vec!["AAAA111100001111".into()],
                        allow_unencrypted: true,
                    }
                )]),
            }
        );
        if let PinDecision::Proceed { updates } = decision {
            pinned.extend(updates);
        }

        // Subsequent send while still unencrypted proceeds silently without asking again.
        assert_eq!(
            compare_pins(&pinned, &observed_none, &BTreeMap::new()),
            PinDecision::Proceed {
                updates: BTreeMap::new()
            }
        );

        // A DIFFERENT unseen key B appearing later MUST still ask (never treated as first-seen!).
        let observed_b = BTreeMap::from([("alice@proton.me".into(), vec!["BBBB222200002222".into()])]);
        let diff_key = compare_pins(&pinned, &observed_b, &BTreeMap::new());
        let PinDecision::Changed(changes) = diff_key else {
            panic!("unseen key after accepted unencrypted period must prompt: {diff_key:?}");
        };
        assert_eq!(changes[0].previous, vec!["AAAA111100001111"]);
        assert_eq!(changes[0].current, vec!["BBBB222200002222"]);

        // Previously trusted key A returning proceeds silently and restores active pinning.
        let observed_a = BTreeMap::from([("alice@proton.me".into(), vec!["AAAA111100001111".into()])]);
        assert_eq!(
            compare_pins(&pinned, &observed_a, &BTreeMap::new()),
            PinDecision::Proceed {
                updates: BTreeMap::from([(
                    "alice@proton.me".into(),
                    PinEntry {
                        fingerprints: vec!["AAAA111100001111".into()],
                        allow_unencrypted: false,
                    }
                )]),
            }
        );
    }
}
