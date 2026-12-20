//! Linked copies: a Bareed rule copied from a server rule stays linked to it.
//!
//! When the account's server rules are listed again, each linked copy is
//! compared with its server rule and flagged when the rule changed or is
//! gone. Nothing else is changed for the reader: a flagged copy keeps doing
//! what it did until the reader updates it, keeps it or deletes it.
//!
//! A rule also keeps the versions it had before each change to what it
//! matches or does, so an update or an edit can be looked at and taken back.
use super::to_local::{self, Context, Copy, Fit};
use crate::store::val;
use serde_json::{json, Value};

/// The versions a rule keeps; the oldest are dropped past this.
pub const HISTORY_CAP: usize = 50;
/// What a version tells apart: a change to any of these is another version.
/// Turning a rule on or off is not.
const BODY: [&str; 6] = ["name", "mode", "stop", "conditions", "exceptions", "actions"];

/// The ID of the server rule `rule` is linked to; empty for a rule that is
/// no copy, or a copy that was unlinked.
pub fn server_id(rule: &Value) -> &str {
    rule["source"]["serverId"].as_str().unwrap_or_default()
}
/// Whether `rule` is a copy linked to a server rule.
pub fn linked(rule: &Value) -> bool {
    !server_id(rule).is_empty()
}
fn fingerprint(rule: &Value) -> &str {
    rule["source"]["fingerprint"].as_str().unwrap_or_default()
}
fn has_gap(rule: &Value, kind: &str) -> bool {
    rule["source"]["gaps"]
        .as_array()
        .is_some_and(|gaps| gaps.iter().any(|g| g["t"] == kind))
}
/// The server rules as a link sees them: each rule's ID with the
/// fingerprints of the copies it has now, in the order the server runs them.
pub type Listed = Vec<(String, Vec<String>)>;
/// What the server's `rules` are now. A fingerprint says what a rule matches
/// and does, with the stopping rules before it; folders and labels are no
/// part of it.
pub fn listed(rules: &[Value]) -> Listed {
    let labels = Value::Null;
    let cx = Context {
        account: "",
        imap: false,
        folders: &[],
        labels: &labels,
    };
    let (copies, _) = to_local::plan_all(rules, &[], &[], &cx);
    rules
        .iter()
        .zip(copies)
        .map(|(r, copies)| {
            (
                to_local::rule_id(r).to_owned(),
                copies.into_iter().map(|c| c.fingerprint).collect(),
            )
        })
        .collect()
}
/// A server rule as it is now, in one word: what Keep this version keeps
/// the copy against. It changes when the rule changes again.
pub fn signature(fingerprints: &[String]) -> String {
    fingerprints.join(",")
}
/// Why a linked copy needs a look.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Drift {
    /// The server rule matches or does something else now.
    Changed,
    /// The server rule, or the part of its script the copy was made from,
    /// is no longer on the server.
    Deleted,
    /// Another Bareed rule is a copy of the same server rule.
    Duplicate,
}
impl Drift {
    /// As it is stored with the copy.
    pub fn key(self) -> &'static str {
        match self {
            Drift::Changed => "changed",
            Drift::Deleted => "deleted",
            Drift::Duplicate => "duplicate",
        }
    }
}
/// A linked copy that needs a look.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Flag {
    /// The Bareed rule's ID.
    pub id: String,
    pub drift: Drift,
    /// The fingerprint Update copy brings the copy to, for one that changed.
    pub to: Option<String>,
    /// The server rule as it is now (see `signature`); empty when it is gone.
    pub server: String,
}
/// The copies among `rules` (the Bareed rules of `account`, in their order)
/// that need a look, given what the server lists now.
///
/// The copies of one server rule are told apart by their fingerprints, as a
/// Sieve script's blocks are. A copy whose fingerprint the server rule no
/// longer has changed, and is paired with a part of the rule no copy has
/// yet, in order; with no such part left its own part is gone. Two copies
/// with one fingerprint are one too many, and so are a copy 0.6.49 made
/// beside an earlier one ("(updated)") and that earlier copy.
pub fn flags(account: &str, rules: &[Value], listed: &Listed) -> Vec<Flag> {
    let ours = |e: &Value| linked(e) && e["source"]["account"] == account;
    let mut found: Vec<Option<Flag>> = rules.iter().map(|_| None).collect();
    let mut seen: Vec<&str> = vec![];
    for r in rules.iter().filter(|r| ours(r)) {
        let sid = server_id(r);
        if seen.contains(&sid) {
            continue;
        }
        seen.push(sid);
        let group: Vec<usize> = (0..rules.len())
            .filter(|&i| ours(&rules[i]) && server_id(&rules[i]) == sid)
            .collect();
        let flag = |i: usize, drift: Drift, to: Option<String>, server: &str| {
            Some(Flag {
                id: val(&rules[i], "/id"),
                drift,
                to,
                server: server.to_owned(),
            })
        };
        let Some(current) = listed.iter().find(|(id, _)| id == sid).map(|(_, f)| f) else {
            for &i in &group {
                found[i] = flag(i, Drift::Deleted, None, "");
            }
            continue;
        };
        let sign = signature(current);
        // Which copy has each part of the rule as it is now.
        let mut claimed: Vec<Option<usize>> = current.iter().map(|_| None).collect();
        let mut twice: Vec<usize> = vec![];
        let mut stale: Vec<usize> = vec![];
        for &i in &group {
            let print = fingerprint(&rules[i]);
            let free = (0..current.len()).find(|&k| claimed[k].is_none() && current[k] == print);
            if let Some(k) = free {
                claimed[k] = Some(i);
            } else if let Some(k) = (0..current.len()).find(|&k| current[k] == print) {
                twice.push(i);
                if let Some(first) = claimed[k] {
                    if !twice.contains(&first) {
                        twice.push(first);
                    }
                }
            } else if rules[i]["source"]["kept"] != sign.as_str() {
                stale.push(i);
            }
        }
        let mut free = (0..current.len()).filter(|&k| claimed[k].is_none());
        let mut left: Vec<usize> = vec![];
        for i in stale {
            match free.next() {
                Some(k) => found[i] = flag(i, Drift::Changed, Some(current[k].clone()), &sign),
                None => left.push(i),
            }
        }
        if !left.is_empty() {
            let updated: Vec<usize> = group
                .iter()
                .copied()
                .filter(|&i| has_gap(&rules[i], "earlier"))
                .collect();
            if updated.is_empty() {
                for i in left {
                    found[i] = flag(i, Drift::Deleted, None, &sign);
                }
            } else {
                for i in left.into_iter().chain(updated) {
                    if !twice.contains(&i) {
                        twice.push(i);
                    }
                }
            }
        }
        for i in twice {
            found[i] = flag(i, Drift::Duplicate, None, &sign);
        }
    }
    found.into_iter().flatten().collect()
}
/// `rule` as a version keeps it: without its ID, its versions and what the
/// last listing said of it.
fn snapshot(rule: &Value) -> Value {
    let mut kept = rule.clone();
    if let Some(o) = kept.as_object_mut() {
        for key in ["id", "history", "made"] {
            o.remove(key);
        }
    }
    if let Some(source) = kept.get_mut("source").and_then(Value::as_object_mut) {
        for key in ["drift", "server", "kept"] {
            source.remove(key);
        }
    }
    kept
}
/// Whether `a` and `b` match and do the same, under the same name.
pub fn same_body(a: &Value, b: &Value) -> bool {
    BODY.iter().all(|key| a[*key] == b[*key])
}
/// The versions `rule` keeps, the oldest first.
pub fn history(rule: &Value) -> &[Value] {
    rule["history"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default()
}
/// The number of the version `rule` is now.
pub fn version(rule: &Value) -> u64 {
    history(rule)
        .last()
        .and_then(|v| v["n"].as_u64())
        .unwrap_or(0)
        + 1
}
/// `new` replaces `old`, the rule stored under the same ID: it takes over
/// the versions `old` kept and, when it matches or does something else,
/// keeps `old` as one more. `by` says what made `new` ("edit", "server",
/// "restore") at `at`, in seconds. The versions a request names are not
/// trusted: only the stored ones count.
pub fn record(old: &Value, new: &mut Value, by: &str, at: i64) {
    let mut kept: Vec<Value> = history(old).to_vec();
    if same_body(old, new) {
        new["made"] = old["made"].clone();
    } else {
        kept.push(json!({
            "n": version(old),
            "by": old["made"]["by"],
            "at": old["made"]["at"],
            "rule": snapshot(old),
        }));
        if kept.len() > HISTORY_CAP {
            kept.drain(..kept.len() - HISTORY_CAP);
        }
        new["made"] = json!({"by": by, "at": at});
    }
    if let Some(o) = new.as_object_mut() {
        if kept.is_empty() {
            o.remove("history");
        } else {
            o.insert("history".into(), json!(kept));
        }
        if o.get("made").is_some_and(Value::is_null) {
            o.remove("made");
        }
    }
}
/// A rule stored for the first time says what made it.
pub fn made(rule: &mut Value, by: &str, at: i64) {
    if let Some(o) = rule.as_object_mut() {
        o.remove("history");
        o.insert("made".into(), json!({"by": by, "at": at}));
    }
}
/// `rule` with version `n` brought back, as one more version: nothing kept
/// is dropped. A rule that is off stays off, and one that is on stays on
/// only if the version was on: bringing a version back never turns a rule
/// on. The link stays as it is now: a copy that was unlinked stays so.
pub fn restored(rule: &Value, n: u64, at: i64) -> Option<Value> {
    let kept = history(rule).iter().find(|v| v["n"].as_u64() == Some(n))?;
    let mut new = kept["rule"].clone();
    if !new.is_object() {
        return None;
    }
    new["id"] = rule["id"].clone();
    new["enabled"] = json!(new["enabled"] == true && rule["enabled"] == true);
    if linked(rule) {
        if !linked(&new) {
            new["source"] = snapshot(rule)["source"].clone();
        }
    } else if new["source"].is_object() {
        unlink(&mut new);
    }
    record(rule, &mut new, "restore", at);
    Some(new)
}
/// Drops the link: the rule stays as it is and says no longer which server
/// rule it came from, so it is never flagged again. What its copy left out
/// stays told.
pub fn unlink(rule: &mut Value) {
    let Some(source) = rule.get_mut("source").and_then(Value::as_object_mut) else {
        return;
    };
    for key in ["serverId", "fingerprint", "drift", "server", "kept"] {
        source.remove(key);
    }
    source.insert("unlinked".into(), json!(true));
}
/// Keeps a copy as it is though its server rule changed: it is not flagged
/// again until the server rule changes once more.
pub fn keep(rule: &mut Value) {
    let Some(source) = rule.get_mut("source").and_then(Value::as_object_mut) else {
        return;
    };
    source.remove("drift");
    if let Some(server) = source.remove("server") {
        source.insert("kept".into(), server);
    }
}
/// Sets what the last listing said of a copy (`flag`), or that it said
/// nothing. Answers whether that changed the rule.
pub fn set_flag(rule: &mut Value, flag: Option<&Flag>) -> bool {
    let before = rule["source"].clone();
    let Some(source) = rule.get_mut("source").and_then(Value::as_object_mut) else {
        return false;
    };
    match flag {
        Some(f) => {
            source.insert("drift".into(), json!(f.drift.key()));
            source.insert("server".into(), json!(f.server));
        }
        None => {
            source.remove("drift");
            source.remove("server");
        }
    }
    rule["source"] != before
}
/// The copy `old` brought up to date as `copy`, the server rule mapped as
/// copying maps it: in place, under the same ID. It is on only if it was on
/// and the new copy leaves nothing out; an update never turns a copy on.
pub fn updated(old: &Value, copy: &Copy) -> Value {
    let mut new = copy.rule.clone();
    new["id"] = old["id"].clone();
    new["enabled"] = json!(copy.fit == Fit::Full && old["enabled"] == true);
    new
}
/// The one of two copies kept: it no longer says an earlier copy is still
/// there.
pub fn keep_copy(rule: &mut Value) {
    let Some(source) = rule.get_mut("source").and_then(Value::as_object_mut) else {
        return;
    };
    source.remove("drift");
    source.remove("server");
    let gaps: Vec<Value> = source
        .get("gaps")
        .and_then(Value::as_array)
        .map(|gaps| gaps.iter().filter(|g| g["t"] != "earlier").cloned().collect())
        .unwrap_or_default();
    if gaps.is_empty() {
        source.remove("gaps");
    } else {
        source.insert("gaps".into(), json!(gaps));
    }
}

#[cfg(test)]
mod tests;
