//! Ephemeral provider adapters. Only a provider worker owns a connection.
use super::graph::{self, Graph};
use crate::{store::val, Result};
use serde_json::{json, Value};
pub(super) mod gmail;
mod jmap;
pub(super) mod manage;
pub(super) trait ServerRules {
    fn capabilities(&self) -> Value;
    fn list(&mut self) -> Result<Vec<Value>>;
    fn get(&mut self, id: &str) -> Result<Value> {
        self.list()?
            .into_iter()
            .find(|r| identity(r) == id)
            .ok_or_else(|| Changed.into())
    }
    fn create(&mut self, rule: &Value) -> Result<Option<String>>;
    fn update(&mut self, old: &Value, patch: &Value) -> Result<()>;
    fn delete(&mut self, id: &str) -> Result<()>;
    fn reorder(&mut self, id: &str, position: u64) -> Result<()>;
    fn set_enabled(&mut self, id: &str, on: bool) -> Result<()>;
    fn active_id(&mut self) -> Result<Option<String>> {
        Ok(None)
    }
    fn check(&mut self, _script: &str) -> Result<()> {
        Ok(())
    }
}
pub(super) fn identity(rule: &Value) -> &str {
    rule["id"]
        .as_str()
        .or_else(|| rule["ID"].as_str())
        .unwrap_or_default()
}
#[derive(Debug)]
pub(super) struct Changed;
impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Changed elsewhere, reloaded")
    }
}
impl std::error::Error for Changed {}
/// Outcome of `mutate`, distinguishing pre-write conflicts (nothing sent)
/// from write-time conflicts (a write was attempted, e.g. a replayed DELETE
/// returning 404 after an earlier attempt already succeeded).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum MutateOutcome {
    Applied,
    Created(Option<String>),
    PreWriteConflict,
    WriteConflict,
}
impl MutateOutcome {
    pub(super) fn conflict(&self) -> bool {
        matches!(self, Self::PreWriteConflict | Self::WriteConflict)
    }
    pub(super) fn pre_write_conflict(&self) -> bool {
        matches!(self, Self::PreWriteConflict)
    }
    pub(super) fn is_created(&self) -> bool {
        matches!(self, Self::Created(_))
    }
    pub(super) fn created_id(&self) -> Option<&str> {
        match self {
            Self::Created(id) => id.as_deref().filter(|s| !s.is_empty()),
            _ => None,
        }
    }
}
/// An explicit ManageSieve `NO` refusal — the server rejected the command and
/// did not apply the requested turn-off.
#[derive(Debug)]
pub(super) struct ExplicitNo(pub(super) String);
impl std::fmt::Display for ExplicitNo {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}
impl std::error::Error for ExplicitNo {}
/// An error proven to occur before any mutation request leaves the wire.
#[derive(Debug)]
pub(super) struct PreWriteError(pub(super) Box<dyn std::error::Error>);
impl std::fmt::Display for PreWriteError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        self.0.fmt(f)
    }
}
impl std::error::Error for PreWriteError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(self.0.as_ref())
    }
}
/// A read-only server rule rejected before any write is sent.
#[derive(Debug)]
pub(super) struct ReadOnlyRule;
impl std::fmt::Display for ReadOnlyRule {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("This rule is read-only. Edit in Outlook on the web.")
    }
}
impl std::error::Error for ReadOnlyRule {}
/// Returned when a single-active `SETACTIVE` command has been written to the
/// connection and the outcome could not be confirmed (EOF, BYE, reset, TLS
/// close_notify, timeout, or post-write reload failure).
#[derive(Debug)]
pub(super) struct OutcomeUnknown {
    pub(super) id: String,
    pub(super) activating: bool,
    pub(super) error: String,
}
impl std::fmt::Display for OutcomeUnknown {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str(&self.error)
    }
}
impl std::error::Error for OutcomeUnknown {}
pub(super) fn outcome_unknown_json(
    caps: Value,
    id: &str,
    activating: bool,
    detail: &str,
    needs_consent: bool,
    single_active_state: bool,
) -> Value {
    json!({
        "outcomeUnknown": true,
        "outcomeAction": if activating { "activate" } else { "deactivate" },
        "singleActive": single_active_state,
        "deactivatedId": id,
        "scriptId": id,
        "detail": detail,
        "needsConsent": needs_consent,
        "capabilities": caps,
        "conflict": false,
    })
}
pub(super) fn create_confirmed_json(
    caps: Value,
    created_id: Option<&str>,
    detail: &str,
    needs_consent: bool,
) -> Value {
    json!({
        "createConfirmed": true,
        "createdId": created_id.unwrap_or(""),
        "detail": detail,
        "needsConsent": needs_consent,
        "capabilities": caps,
        "conflict": false,
    })
}
pub(super) fn not_applied_json(caps: Value, detail: &str, needs_consent: bool) -> Value {
    json!({
        "notApplied": true,
        "detail": detail,
        "needsConsent": needs_consent,
        "capabilities": caps,
        "conflict": false,
    })
}
fn is_definitely_not_applied(e: &(dyn std::error::Error + 'static)) -> bool {
    if e.is::<PreWriteError>()
        || e.is::<ReadOnlyRule>()
        || e.is::<ExplicitNo>()
        || e.is::<super::smtp::Permanent>()
        || super::oauth::is_consent_required(e)
    {
        return true;
    }
    if let Some(status) = graph::status_of(e)
        .or_else(|| super::proton::status_of(e))
        .or_else(|| gmail::status_of(e))
    {
        return (400..500).contains(&status) && status != 408;
    }
    if let Some(ue) = e.downcast_ref::<ureq::Error>() {
        return super::net::never_sent(ue);
    }
    e.to_string() == super::proton::REFUSED
}
pub(super) fn classify_mutation_error(
    caps: Value,
    id: &str,
    activating: bool,
    e: &(dyn std::error::Error + 'static),
) -> Value {
    let msg = e.to_string();
    let needs_consent = super::oauth::is_consent_required(e);
    if is_definitely_not_applied(e) {
        not_applied_json(caps, &msg, needs_consent)
    } else {
        outcome_unknown_json(caps, id, activating, &msg, needs_consent, false)
    }
}
fn http_status(e: &(dyn std::error::Error + 'static)) -> Option<u16> {
    graph::status_of(e).or_else(|| gmail::status_of(e))
}
fn is_conflict_err(e: &(dyn std::error::Error + 'static), kind: &str) -> bool {
    e.is::<Changed>()
        || e.is::<super::proton::FilterConflict>()
        || matches!(http_status(e), Some(409 | 412))
        || (kind != "list" && http_status(e) == Some(404))
}
fn verify_current(p: &mut dyn ServerRules, old: &Value, id: &str) -> Result<Value> {
    let current = p.get(id)?;
    if current["isReadOnly"] == true || current["hasError"] == true {
        return Err(ReadOnlyRule.into());
    }
    let mut comparable = current.clone();
    if !old["structured"].is_boolean() {
        comparable
            .as_object_mut()
            .ok_or("Invalid rule")?
            .remove("structured");
    }
    if comparable != *old {
        return Err(Changed.into());
    }
    Ok(current)
}
pub(super) fn execute(p: &mut dyn ServerRules, c: &Value) -> Result<Value> {
    let kind = val(c, "/kind");
    let patch = &c["patch"];
    if kind == "check" {
        p.check(
            patch["script"]
                .as_str()
                .or_else(|| patch["Sieve"].as_str())
                .ok_or("Missing script")?,
        )?;
        return Ok(json!({"checked":true}));
    }
    let caps = p.capabilities();
    let single_active = caps["singleActive"] == true;
    if kind == "deactivate-and-delete" {
        let old = &c["before"];
        let id = identity(old);
        if id.is_empty() {
            return Ok(not_applied_json(caps, "Missing rule ID", false));
        }
        match verify_current(p, old, id) {
            Ok(_) => {
                if let Err(e) = p.set_enabled(id, false) {
                    if let Some(unk) = e.downcast_ref::<OutcomeUnknown>() {
                        return Ok(outcome_unknown_json(
                            caps,
                            &unk.id,
                            unk.activating,
                            &unk.error,
                            false,
                            single_active,
                        ));
                    }
                    if single_active {
                        return Ok(not_applied_json(caps, &e.to_string(), false));
                    }
                    return Ok(classify_mutation_error(caps, id, false, e.as_ref()));
                }
                if let Err(err) = p.delete(id) {
                    let mut out = match reload(p, false) {
                        Ok(v) => v,
                        Err(reload_err) => json!({
                            "capabilities": caps,
                            "conflict": false,
                            "reloadFailed": true,
                            "reloadError": reload_err.to_string(),
                        }),
                    };
                    out["deactivatedButDeleteFailed"] = json!(true);
                    out["deactivatedId"] = json!(id);
                    out["deleteError"] = json!(err.to_string());
                    return Ok(out);
                }
                return match reload(p, false) {
                    Ok(v) => Ok(v),
                    Err(reload_err) => {
                        let msg = reload_err.to_string();
                        let needs_consent = super::oauth::is_consent_required(reload_err.as_ref());
                        Ok(outcome_unknown_json(
                            caps,
                            id,
                            false,
                            &msg,
                            needs_consent,
                            single_active,
                        ))
                    }
                };
            }
            Err(e) if is_conflict_err(e.as_ref(), &kind) => {
                return match reload(p, true) {
                    Ok(v) => Ok(v),
                    Err(reload_err) => {
                        let msg = reload_err.to_string();
                        let needs_consent = super::oauth::is_consent_required(reload_err.as_ref());
                        Ok(not_applied_json(caps, &msg, needs_consent))
                    }
                };
            }
            Err(e) => {
                let msg = e.to_string();
                let needs_consent = super::oauth::is_consent_required(e.as_ref());
                return Ok(not_applied_json(caps, &msg, needs_consent));
            }
        }
    }
    let id = identity(&c["before"]).to_owned();
    let activating = kind == "toggle" && c["enabled"] == true;
    let is_state_toggle = kind == "toggle" && c["enabled"].is_boolean();
    let outcome = match mutate(p, c) {
        Ok(outcome) => outcome,
        Err(e) => {
            // A Gmail edit that made the new filter but kept the old one is a
            // partial update: reload now so both filters show.
            if let Some(kept) = e.downcast_ref::<gmail::OldFilterKept>() {
                let mut out = match reload(p, false) {
                    Ok(v) => v,
                    Err(reload_err) => json!({
                        "capabilities": caps,
                        "conflict": false,
                        "reloadFailed": true,
                        "reloadError": reload_err.to_string(),
                    }),
                };
                out["oldFilterKept"] = json!(true);
                if let Some(cid) = &kept.created_id {
                    out["createdId"] = json!(cid);
                }
                out["deleteError"] = json!(kept.error);
                return Ok(out);
            }
            if let Some(unk) = e.downcast_ref::<OutcomeUnknown>() {
                return Ok(outcome_unknown_json(
                    caps,
                    &unk.id,
                    unk.activating,
                    &unk.error,
                    false,
                    single_active && is_state_toggle,
                ));
            }
            if kind == "toggle" && single_active {
                return Ok(not_applied_json(caps, &e.to_string(), false));
            }
            if kind != "list" && kind != "check" {
                return Ok(classify_mutation_error(caps, &id, activating, e.as_ref()));
            }
            return Err(e);
        }
    };
    match reload(p, outcome.conflict()) {
        Ok(mut v) => {
            if outcome.is_created() {
                v["created"] = json!(true);
                if let Some(cid) = outcome.created_id() {
                    v["createdId"] = json!(cid);
                }
            }
            Ok(v)
        }
        Err(reload_err) if kind != "list" && kind != "check" => {
            let msg = reload_err.to_string();
            let needs_consent = super::oauth::is_consent_required(reload_err.as_ref());
            if outcome.pre_write_conflict() {
                Ok(not_applied_json(caps, &msg, needs_consent))
            } else if outcome.is_created() {
                Ok(create_confirmed_json(
                    caps,
                    outcome.created_id(),
                    &msg,
                    needs_consent,
                ))
            } else {
                Ok(outcome_unknown_json(
                    caps,
                    &id,
                    activating,
                    &msg,
                    needs_consent,
                    single_active && is_state_toggle,
                ))
            }
        }
        Err(e) => Err(e),
    }
}
// Keep post-write reads out of the authorization retry boundary.
pub(super) fn mutate(p: &mut dyn ServerRules, c: &Value) -> Result<MutateOutcome> {
    let old = &c["before"];
    let id = identity(old);
    let patch = &c["patch"];
    let kind = val(c, "/kind");
    if kind == "list" {
        return Ok(MutateOutcome::Applied);
    }
    if kind == "create" {
        return match p.create(patch) {
            Ok(created_id) => Ok(MutateOutcome::Created(created_id)),
            Err(e) if e.is::<Changed>() => Ok(MutateOutcome::PreWriteConflict),
            Err(e) if is_conflict_err(e.as_ref(), &kind) => Ok(MutateOutcome::WriteConflict),
            Err(e) => Err(e),
        };
    }
    let write_res = {
        if id.is_empty() {
            return Err(PreWriteError("Missing rule ID".into()).into());
        }
        let current = match verify_current(p, old, id) {
            Ok(v) => v,
            Err(e) if is_conflict_err(e.as_ref(), &kind) => {
                return Ok(MutateOutcome::PreWriteConflict);
            }
            Err(e)
                if matches!(http_status(e.as_ref()), Some(401 | 403))
                    || super::oauth::is_consent_required(e.as_ref()) =>
            {
                return Err(e);
            }
            Err(e) => return Err(PreWriteError(e).into()),
        };
        match kind.as_str() {
            "update" => p.update(&current, patch),
            "delete" => p.delete(id),
            "deactivate-and-delete" => {
                p.set_enabled(id, false)?;
                p.delete(id)
            }
            "toggle" => {
                let on = c["enabled"]
                    .as_bool()
                    .ok_or_else(|| PreWriteError("Missing state".into()))?;
                if on {
                    if let Some(expected_active) = c["expectedActive"].as_str() {
                        let actual = p.active_id().map_err(PreWriteError)?.unwrap_or_default();
                        if actual != expected_active && actual != id {
                            return Ok(MutateOutcome::PreWriteConflict);
                        }
                    }
                    p.set_enabled(id, true)
                } else {
                    p.set_enabled(id, false)
                }
            }
            "reorder" => p.reorder(
                id,
                c["sequence"]
                    .as_u64()
                    .filter(|s| *s > 0)
                    .ok_or_else(|| PreWriteError("Invalid position".into()))?,
            ),
            _ => Err(PreWriteError("Unknown rule operation".into()).into()),
        }
    };
    match write_res {
        Ok(()) => Ok(MutateOutcome::Applied),
        Err(e) if e.is::<Changed>() => Ok(MutateOutcome::PreWriteConflict),
        Err(e) if is_conflict_err(e.as_ref(), &kind) => Ok(MutateOutcome::WriteConflict),
        Err(e) => Err(e),
    }
}
pub(super) fn reload(p: &mut dyn ServerRules, conflict: bool) -> Result<Value> {
    let rules = p.list()?;
    Ok(json!({"rules":rules,"capabilities":p.capabilities(),"conflict":conflict}))
}
const BASE: &str = "/me/mailFolders/inbox/messageRules";
pub(super) struct Microsoft<'a>(pub &'a Graph);
impl Microsoft<'_> {
    fn write(&self, id: &str, patch: Value) -> Result<()> {
        self.0.req(
            "PATCH",
            &format!("{BASE}/{}", graph::quote(id)),
            &[],
            Some(&patch),
        )?;
        Ok(())
    }
}
impl ServerRules for Microsoft<'_> {
    fn capabilities(&self) -> Value {
        json!({"graph":true,"reorder":true})
    }
    fn list(&mut self) -> Result<Vec<Value>> {
        let mut out = vec![];
        self.0.pages(BASE, &[], |r| {
            out.push(r);
            Ok(())
        })?;
        out.sort_by_key(|r| r["sequence"].as_u64());
        Ok(out)
    }
    fn get(&mut self, id: &str) -> Result<Value> {
        let mut r = self
            .0
            .req("GET", &format!("{BASE}/{}", graph::quote(id)), &[], None)?;
        if let Some(o) = r.as_object_mut() {
            o.remove("@odata.context");
        }
        Ok(r)
    }
    fn create(&mut self, r: &Value) -> Result<Option<String>> {
        let created = self.0.req("POST", BASE, &[], Some(r))?;
        let id = identity(&created).to_owned();
        Ok((!id.is_empty()).then_some(id))
    }
    fn update(&mut self, old: &Value, patch: &Value) -> Result<()> {
        let mut delta = json!({});
        for (key, value) in patch
            .as_object()
            .ok_or_else(|| PreWriteError("Invalid rule".into()))?
        {
            if value == &old[key] {
                continue;
            }
            match key.as_str() {
                "displayName" | "sequence" | "isEnabled" => delta[key] = value.clone(),
                "actions" | "conditions" | "exceptions" => {
                    let mut merged = old[key].clone();
                    if merged.is_null() {
                        merged = json!({})
                    }
                    for (k, v) in value
                        .as_object()
                        .ok_or_else(|| PreWriteError("Invalid rule field".into()))?
                    {
                        if !crate::server_rules::graph_fields(key == "actions")
                            .contains(&k.as_str())
                        {
                            return Err(PreWriteError("Unknown rule field".into()).into());
                        }
                        merged[k] = v.clone();
                    }
                    if merged != old[key] {
                        delta[key] = merged
                    }
                }
                _ => return Err(PreWriteError("Unknown rule property".into()).into()),
            }
        }
        if delta != json!({}) {
            self.write(identity(old), delta)?
        }
        Ok(())
    }
    fn delete(&mut self, id: &str) -> Result<()> {
        self.0
            .req("DELETE", &format!("{BASE}/{}", graph::quote(id)), &[], None)?;
        Ok(())
    }
    fn reorder(&mut self, id: &str, n: u64) -> Result<()> {
        let rules = self.list().map_err(|e| {
            if matches!(graph::status_of(e.as_ref()), Some(401 | 403)) {
                e
            } else {
                PreWriteError(e).into()
            }
        })?;
        let to = usize::try_from(n.checked_sub(1).ok_or(Changed)?)?;
        let sequence = rules
            .get(to)
            .and_then(|r| r["sequence"].as_u64())
            .ok_or(Changed)?;
        self.write(id, json!({"sequence":sequence}))
    }
    fn set_enabled(&mut self, id: &str, on: bool) -> Result<()> {
        self.write(id, json!({"isEnabled":on}))
    }
}

#[cfg(test)]
pub(crate) fn test_sieve_create_refusal(raw_no: &str, change: &Value) -> Result<Value> {
    struct RefusingSieve(String);
    impl ServerRules for RefusingSieve {
        fn capabilities(&self) -> Value {
            json!({"sieve": "fileinto", "singleActive": true, "checkScript": true})
        }
        fn list(&mut self) -> Result<Vec<Value>> {
            Ok(vec![])
        }
        fn create(&mut self, _: &Value) -> Result<Option<String>> {
            Err(ExplicitNo(self.0.clone()).into())
        }
        fn update(&mut self, _: &Value, _: &Value) -> Result<()> {
            Ok(())
        }
        fn delete(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn reorder(&mut self, _: &str, _: u64) -> Result<()> {
            Ok(())
        }
        fn set_enabled(&mut self, _: &str, _: bool) -> Result<()> {
            Ok(())
        }
    }
    let mut p = RefusingSieve(raw_no.to_owned());
    execute(&mut p, change)
}

#[cfg(test)]
pub(crate) fn test_create_confirmed_reload_fail(
    created_id: Option<&str>,
    reload_err: &str,
    change: &Value,
) -> Result<Value> {
    struct ConfirmedThenFailReload {
        created_id: Option<String>,
        reload_err: String,
    }
    impl ServerRules for ConfirmedThenFailReload {
        fn capabilities(&self) -> Value {
            json!({"graph": true, "reorder": true})
        }
        fn list(&mut self) -> Result<Vec<Value>> {
            Err(self.reload_err.clone().into())
        }
        fn create(&mut self, _: &Value) -> Result<Option<String>> {
            Ok(self.created_id.clone())
        }
        fn update(&mut self, _: &Value, _: &Value) -> Result<()> {
            Ok(())
        }
        fn delete(&mut self, _: &str) -> Result<()> {
            Ok(())
        }
        fn reorder(&mut self, _: &str, _: u64) -> Result<()> {
            Ok(())
        }
        fn set_enabled(&mut self, _: &str, _: bool) -> Result<()> {
            Ok(())
        }
    }
    let mut p = ConfirmedThenFailReload {
        created_id: created_id.map(str::to_owned),
        reload_err: reload_err.to_owned(),
    };
    execute(&mut p, change)
}

#[cfg(test)]
mod tests {
    use super::*;
    struct FakeSingleActive {
        scripts: Vec<(String, bool, String)>,
        set_active_calls: Vec<(String, bool)>,
        fail_delete: bool,
        fail_list_after_delete: bool,
        deleted_attempted: bool,
    }
    impl ServerRules for FakeSingleActive {
        fn capabilities(&self) -> Value {
            json!({"sieve":"fileinto","singleActive":true})
        }
        fn list(&mut self) -> Result<Vec<Value>> {
            if self.fail_list_after_delete && self.deleted_attempted {
                return Err("connection dropped".into());
            }
            Ok(self
                .scripts
                .iter()
                .map(|(id, on, s)| json!({"id":id,"enabled":on,"script":s}))
                .collect())
        }
        fn create(&mut self, _: &Value) -> Result<Option<String>> {
            Ok(None)
        }
        fn update(&mut self, _: &Value, _: &Value) -> Result<()> {
            Ok(())
        }
        fn delete(&mut self, id: &str) -> Result<()> {
            self.deleted_attempted = true;
            if self.fail_delete {
                return Err(r#"NO "Delete denied by server""#.into());
            }
            self.scripts.retain(|(n, _, _)| n != id);
            Ok(())
        }
        fn reorder(&mut self, _: &str, _: u64) -> Result<()> {
            Ok(())
        }
        fn set_enabled(&mut self, id: &str, on: bool) -> Result<()> {
            self.set_active_calls.push((id.to_owned(), on));
            for (n, active, _) in &mut self.scripts {
                *active = on && n == id;
            }
            Ok(())
        }
        fn active_id(&mut self) -> Result<Option<String>> {
            Ok(self
                .scripts
                .iter()
                .find(|(_, on, _)| *on)
                .map(|(n, _, _)| n.clone()))
        }
    }
    #[test]
    fn r7_expected_active_mismatch_blocks_setactive_and_returns_conflict() {
        let mut fake = FakeSingleActive {
            scripts: vec![
                ("x".into(), false, "keep;".into()),
                ("y".into(), false, "keep;".into()),
                ("z".into(), true, "stop;".into()),
            ],
            set_active_calls: vec![],
            fail_delete: false,
            fail_list_after_delete: false,
            deleted_attempted: false,
        };
        let change = json!({
            "kind": "toggle",
            "enabled": true,
            "expectedActive": "y",
            "before": {"id":"x","enabled":false,"script":"keep;"}
        });
        let res = execute(&mut fake, &change).unwrap();
        assert_eq!(res["conflict"], true, "expectedActive mismatch must conflict");
        assert!(
            fake.set_active_calls.is_empty(),
            "SETACTIVE must not be sent when active script changed from y to z"
        );
        assert_eq!(fake.active_id().unwrap().as_deref(), Some("z"));
    }
    #[test]
    fn r7_deactivate_and_delete_partial_failure_reloads_and_flags_filtering_off() {
        let mut fake = FakeSingleActive {
            scripts: vec![("main".into(), true, "keep;".into())],
            set_active_calls: vec![],
            fail_delete: true,
            fail_list_after_delete: false,
            deleted_attempted: false,
        };
        let change = json!({
            "kind": "deactivate-and-delete",
            "before": {"id":"main","enabled":true,"script":"keep;"}
        });
        let res = execute(&mut fake, &change).unwrap();
        assert_eq!(res["deactivatedButDeleteFailed"], true);
        assert_eq!(res["deactivatedId"], "main");
        assert!(res["deleteError"].as_str().unwrap().contains("Delete denied"));
        assert_eq!(res["rules"][0]["enabled"], false, "reloaded rules must show script is now off");
        assert_eq!(fake.active_id().unwrap(), None);
    }
    #[test]
    fn r8_deactivate_and_delete_failed_reload_still_flags_filtering_off() {
        let mut fake = FakeSingleActive {
            scripts: vec![("main".into(), true, "keep;".into())],
            set_active_calls: vec![],
            fail_delete: true,
            fail_list_after_delete: true,
            deleted_attempted: false,
        };
        let change = json!({
            "kind": "deactivate-and-delete",
            "before": {"id":"main","enabled":true,"script":"keep;"}
        });
        let res = execute(&mut fake, &change)
            .expect("failed reload after partial delete must still return Ok with deactivatedButDeleteFailed");
        assert_eq!(res["deactivatedButDeleteFailed"], true);
        assert_eq!(res["deactivatedId"], "main");
        assert!(res["deleteError"].as_str().unwrap().contains("Delete denied"));
        assert_eq!(res["reloadFailed"], true);
        assert!(res.get("rules").is_none(), "failed reload must leave out rules");
        assert_eq!(fake.active_id().unwrap(), None);
    }
}
