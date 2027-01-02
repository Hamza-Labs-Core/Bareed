//! Bareed rules read from a file and written to one.
use super::*;
use crate::server_rules::to_local::{self, interchange};

/// What a rule matches and does, whatever it is called.
/// Malformed rules and legacy unmigrated `sweep` rules are never considered
/// duplicates of valid rules because runtime skips them.
fn same(a: &Value, b: &Value) -> bool {
    if crate::rules::has_malformed_folder_spec(a) || crate::rules::has_malformed_folder_spec(b) {
        return false;
    }
    [
        "conditions",
        "exceptions",
        "actions",
        "mode",
        "stop",
        "folder",
        "includeSubfolders",
        "sweep",
    ]
    .iter()
    .all(|key| {
        let empty = |v: &Value| {
            v.is_null() || *v == false || v.as_str().is_some_and(str::is_empty) || *v == json!([])
        };
        a[*key] == b[*key] || (empty(&a[*key]) && empty(&b[*key]))
    })
}
/// True when `rule` is eligible to execute and enforce `stop` at runtime
/// (matches `Prepared::rules_before` in `src/rules.rs`).
fn can_execute_stop(rule: &Value) -> bool {
    rule["enabled"] == true
        && !rule["sweep"].is_object()
        && !crate::rules::has_malformed_folder_spec(rule)
}
/// Sort key matching `Store::rules` execution order in `src/store.rs`.
fn rule_exec_key(rule: &Value) -> (u64, String) {
    (rule["order"].as_u64().unwrap_or(u64::MAX), val(rule, "/id"))
}
/// A rule that sends or deletes mail, or that trusts a sender, waits for the
/// reader to turn it on.
fn needs_a_look(rule: &Value) -> bool {
    crate::rules::rule_has_send_action(rule)
        || crate::rules::rule_grants_trust(rule)
        || rule["actions"]
            .as_array()
            .into_iter()
            .flatten()
            .any(|a| a["purgeAfterMove"] == true)
}

/// Adds the rules in a file to the account's own. Tells how many were added,
/// how many of those are off, and what each rule left out.
pub(crate) fn import(s: &Store, account: &str, bytes: &[u8], now: DateTime<Utc>) -> Result<Value> {
    let started = std::time::Instant::now();
    let config = s.config(account)?;
    let folders = to_local::folders(&config);
    let cx = to_local::Context {
        account,
        imap: config["provider"] == "imap",
        outlook: config["provider"] == "outlook",
        folders: &folders,
        labels: &Value::Null,
    };
    let (kind, brought) = match interchange::read(bytes, &val(&config, "/email"), &cx) {
        Ok(read) => read,
        Err(e) => {
            tracing::info!(event = "rules.import", success = false, "Read a rules file");
            return Err(e);
        }
    };
    let mut existing = s.rules(account)?;
    let (mut added, mut off, mut already, mut skipped) = (0usize, 0usize, 0usize, 0usize);
    let (mut left, mut last) = (vec![], String::new());
    let total = brought.len();
    let mut lost_stop = false;
    let mut required_stop_before: Option<(u64, String)> = None;
    let mut prior_active_stops: Vec<(u64, String)> = vec![];
    for mut one in brought {
        let mut rule = one.rule;
        if lost_stop && rule.is_object() && rule["enabled"] == true {
            let g = to_local::gap("stopped", "", "", "");
            if !one.gaps.contains(&g) {
                one.gaps.push(g);
            }
            rule["enabled"] = json!(false);
        }
        if rule.is_null() {
            if !one.gaps.is_empty() {
                left.push(json!({"label":one.name,"gaps":one.gaps}));
            }
            skipped += 1;
            continue;
        }
        if val(&rule, "/name").is_empty() {
            rule["name"] = json!(crate::i18n::tr("Rule from a file"));
        }
        let wanted_active_stop = rule["enabled"] == true && rule["stop"] == true;
        if existing.iter().any(|e| same(e, &rule)) {
            already += 1;
            // If an existing executable duplicate executes BEFORE an earlier
            // active stopping rule from this file under `Store::rules` order,
            // report the ordering conflict alongside any prior conversion gaps
            // without silently reordering rules.
            let dup_precedes_prior_stop = existing
                .iter()
                .filter(|e| same(e, &rule) && can_execute_stop(e))
                .map(rule_exec_key)
                .any(|dup_key| prior_active_stops.iter().any(|stop_key| dup_key < *stop_key));
            if dup_precedes_prior_stop {
                let g = to_local::gap("stopped", "", "", "");
                if !one.gaps.contains(&g) {
                    one.gaps.push(g);
                }
            }
            if !one.gaps.is_empty() {
                left.push(json!({"label":one.name,"gaps":one.gaps}));
            }
            if wanted_active_stop {
                if let Some(min_key) = existing
                    .iter()
                    .filter(|e| same(e, &rule) && can_execute_stop(e))
                    .map(rule_exec_key)
                    .min()
                {
                    prior_active_stops.push(min_key.clone());
                    required_stop_before = Some(match required_stop_before {
                        Some(prev) => prev.max(min_key),
                        None => min_key,
                    });
                } else {
                    lost_stop = true;
                }
            }
            continue;
        }
        if let Err(e) = validate_and_prepare_rule(s, account, &mut rule, now) {
            if !one.gaps.is_empty() {
                left.push(json!({"label":one.name,"gaps":one.gaps}));
            }
            left.push(json!({"label":one.name,"problem":e.to_string()}));
            if wanted_active_stop {
                lost_stop = true;
            }
            continue;
        }
        if !one.gaps.is_empty() || needs_a_look(&rule) {
            rule["enabled"] = json!(false);
        }
        if !one.gaps.is_empty() {
            rule["source"] = json!({"file":kind.name(),"gaps":one.gaps});
        }
        // Atomically assign a fresh ID strictly greater than `last`, check
        // execution order against any deduplicated earlier active stopping
        // rule BEFORE `tx.put`, and commit once so no unsafe enabled state is
        // ever exposed on disk or to concurrent sync.
        let enabled_before_insert = rule["enabled"] == true;
        let stop_gap = to_local::gap("stopped", "", "", "");
        let base_gaps = one.gaps.clone();
        let file_kind = kind.name();
        let stored = s.insert_rule_ordered(account, &last, rule, |assigned_id, candidate| {
            let saved_key = (
                candidate["order"].as_u64().unwrap_or(u64::MAX),
                assigned_id.to_owned(),
            );
            if candidate["enabled"] == true
                && required_stop_before
                    .as_ref()
                    .is_some_and(|req| saved_key <= *req)
            {
                let mut gaps = base_gaps.clone();
                if !gaps.contains(&stop_gap) {
                    gaps.push(stop_gap.clone());
                }
                candidate["enabled"] = json!(false);
                candidate["source"] = json!({"file":file_kind,"gaps":gaps});
            }
        })?;
        last = val(&stored, "/id");
        let disabled_by_order = enabled_before_insert && stored["enabled"] != true;
        if disabled_by_order && !one.gaps.contains(&stop_gap) {
            one.gaps.push(stop_gap);
        }
        if !one.gaps.is_empty() {
            left.push(json!({"label":one.name,"gaps":one.gaps}));
        }
        if wanted_active_stop {
            if stored["enabled"] != true {
                lost_stop = true;
            } else {
                prior_active_stops.push(rule_exec_key(&stored));
            }
        }
        let is_off = stored["enabled"] != true;
        existing.push(stored);
        added += 1;
        off += usize::from(is_off);
    }
    tracing::info!(
        event = "rules.import",
        success = true,
        format = kind.name(),
        rules = total,
        added,
        off,
        already,
        skipped,
        incomplete = left.len(),
        milliseconds = started.elapsed().as_millis() as u64,
        "Read a rules file"
    );
    Ok(json!({"added":added,"off":off,"already":already,"left":left}))
}

/// The account's rules as a file, with what a Sieve script leaves out. None
/// when there are no rules.
pub(crate) fn export(
    s: &Store,
    account: &str,
    sieve: bool,
) -> Result<Option<(String, Vec<Value>)>> {
    let config = s.config(account)?;
    let rules = s.rules(account)?;
    if rules.is_empty() {
        return Ok(None);
    }
    let folders = to_local::folders(&config);
    let mut templates = json!({});
    for action in rules
        .iter()
        .filter_map(|r| r["actions"].as_array())
        .flatten()
        .filter(|a| a["type"] == "reply")
    {
        let id = val(action, "/value");
        if let Ok(template) = s.record(account, "Templates", &id) {
            templates[&id] = template;
        }
    }
    let outlook = config["provider"] == "outlook";
    let (text, left) = if sieve {
        let imap = config["provider"] == "imap";
        interchange::to_sieve(&rules, &folders, &templates, imap, outlook)
    } else {
        let (file, left) = interchange::export_json(&rules, &folders, &templates, outlook);
        (serde_json::to_string_pretty(&file)?, left)
    };
    tracing::info!(
        event = "rules.export",
        format = if sieve { "sieve" } else { "json" },
        rules = rules.len(),
        incomplete = left.len(),
        "Wrote the rules to a file"
    );
    let left = left
        .into_iter()
        .map(|(label, gaps)| json!({"label":label,"gaps":gaps}))
        .collect();
    Ok(Some((text, left)))
}
