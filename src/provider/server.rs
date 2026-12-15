//! Ephemeral provider adapters. Only a provider worker owns a connection.
use super::graph::{self, Graph};
use crate::{store::val, Result};
use serde_json::{json, Value};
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
    fn create(&mut self, rule: &Value) -> Result<()>;
    fn update(&mut self, old: &Value, patch: &Value) -> Result<()>;
    fn delete(&mut self, id: &str) -> Result<()>;
    fn reorder(&mut self, id: &str, position: u64) -> Result<()>;
    fn set_enabled(&mut self, id: &str, on: bool) -> Result<()>;
    fn check(&mut self, _script: &str) -> Result<()> {
        Ok(())
    }
}
fn identity(rule: &Value) -> &str {
    rule["id"]
        .as_str()
        .or_else(|| rule["ID"].as_str())
        .unwrap_or_default()
}
#[derive(Debug)]
struct Changed;
impl std::fmt::Display for Changed {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        f.write_str("Changed elsewhere, reloaded")
    }
}
impl std::error::Error for Changed {}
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
    let conflict = mutate(p, c)?;
    reload(p, conflict)
}
// Keep post-write reads out of the authorization retry boundary.
pub(super) fn mutate(p: &mut dyn ServerRules, c: &Value) -> Result<bool> {
    let old = &c["before"];
    let id = identity(old);
    let patch = &c["patch"];
    let kind = val(c, "/kind");
    let mutation = (|| -> Result<()> {
        if kind == "list" {
            return Ok(());
        }
        if kind == "create" {
            return p.create(patch);
        }
        if id.is_empty() {
            return Err("Missing rule ID".into());
        }
        let current = p.get(id)?;
        if current["isReadOnly"] == true || current["hasError"] == true {
            return Err("This rule is read-only. Edit in Outlook on the web.".into());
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
        match kind.as_str() {
            "update" => p.update(&current, patch),
            "delete" => p.delete(id),
            "deactivate-and-delete" => {
                p.set_enabled(id, false)?;
                p.delete(id)
            }
            "toggle" => p.set_enabled(id, c["enabled"].as_bool().ok_or("Missing state")?),
            "reorder" => p.reorder(
                id,
                c["sequence"]
                    .as_u64()
                    .filter(|s| *s > 0)
                    .ok_or("Invalid position")?,
            ),
            _ => Err("Unknown rule operation".into()),
        }
    })();
    let mut conflict = false;
    if let Err(e) = mutation {
        if e.is::<Changed>()
            || e.is::<super::proton::FilterConflict>()
            || matches!(graph::status_of(e.as_ref()), Some(409 | 412))
            || (kind != "list" && graph::status_of(e.as_ref()) == Some(404))
        {
            conflict = true
        } else {
            return Err(e);
        }
    }
    Ok(conflict)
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
    fn create(&mut self, r: &Value) -> Result<()> {
        self.0.req("POST", BASE, &[], Some(r))?;
        Ok(())
    }
    fn update(&mut self, old: &Value, patch: &Value) -> Result<()> {
        let mut delta = json!({});
        for (key, value) in patch.as_object().ok_or("Invalid rule")? {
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
                    for (k, v) in value.as_object().ok_or("Invalid rule field")? {
                        if !crate::server_rules::graph_fields(key == "actions")
                            .contains(&k.as_str())
                        {
                            return Err("Unknown rule field".into());
                        }
                        merged[k] = v.clone();
                    }
                    if merged != old[key] {
                        delta[key] = merged
                    }
                }
                _ => return Err("Unknown rule property".into()),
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
        let rules = self.list()?;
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
