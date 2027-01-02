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
/// The server rules as a link sees them: each rule's ID, the fingerprints of
/// the copies it has now, and whether the server rule is currently on, in the
/// order the server runs them.
pub type Listed = Vec<(String, Vec<String>, bool)>;
/// What the server's `rules` are now. A fingerprint says what a rule matches
/// and does, with the stopping rules before it; folders and labels are no
/// part of it.
pub fn listed(rules: &[Value]) -> Listed {
    let labels = Value::Null;
    let cx = Context {
        account: "",
        imap: false,
        outlook: false,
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
                to_local::is_on(r),
            )
        })
        .collect()
}
/// A server rule as it is now, in one word: what Keep my copy as it is keeps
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
    /// The other copy of the same part of the server rule, for one of two:
    /// the one rule Keep this copy deletes.
    pub twin: Option<String>,
    /// The twin is the only copy that is as a part of the server rule is
    /// now: it is never deleted to keep this one, so Keep this copy is not
    /// offered here.
    pub only: bool,
}
/// The copies among `rules` (the Bareed rules of `account`, in their order)
/// that need a look, given what the server lists now.
///
/// The copies of one server rule are told apart by their fingerprints, as a
/// Sieve script's blocks are. A copy the reader kept as it is holds the part
/// of the rule it was kept against. A copy whose fingerprint the server rule
/// no longer has changed, and is paired with a part of the rule no copy has
/// yet, in order; with no such part left its own part is gone.
///
/// Copies that are one too many are paired one to one, so each names the
/// single rule that goes when it is kept: two copies with one fingerprint,
/// and a copy 0.6.49 made beside an earlier one ("(updated)") with that
/// earlier copy, in their order.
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
        let flag = |i: usize, drift: Drift, to: Option<String>, server: &str, twin: Option<usize>| {
            Some(Flag {
                id: val(&rules[i], "/id"),
                drift,
                to,
                server: server.to_owned(),
                twin: twin.map(|t| val(&rules[t], "/id")),
                only: false,
            })
        };
        let Some(current) = listed
            .iter()
            .find(|(id, _, _)| id == sid)
            .map(|(_, f, _)| f)
        else {
            for &i in &group {
                found[i] = flag(i, Drift::Deleted, None, "", None);
            }
            continue;
        };
        let sign = signature(current);
        // Which copy has each part of the rule as it is now.
        let mut claimed: Vec<Option<usize>> = current.iter().map(|_| None).collect();
        // Two copies of one part: the first, then the one too many.
        let mut pairs: Vec<(usize, usize)> = vec![];
        let mut rest: Vec<usize> = vec![];
        for &i in &group {
            let print = fingerprint(&rules[i]);
            let free = (0..current.len()).find(|&k| claimed[k].is_none() && current[k] == print);
            if let Some(k) = free {
                claimed[k] = Some(i);
            } else if let Some(first) = (0..current.len())
                .find(|&k| current[k] == print)
                .and_then(|k| claimed[k])
            {
                pairs.push((first, i));
            } else {
                rest.push(i);
            }
        }
        // A copy kept as it is holds the part it was kept against, so no
        // other copy is taken for a copy of that part. Only that part:
        // when another copy has it, the kept copy holds none, and takes
        // no part from a copy that is behind.
        let mut stale: Vec<usize> = vec![];
        for i in rest {
            if rules[i]["source"]["kept"] != sign.as_str() {
                stale.push(i);
                continue;
            }
            let kept_as = rules[i]["source"]["keptAs"].as_str().unwrap_or_default();
            let part = (0..current.len()).find(|&k| claimed[k].is_none() && current[k] == kept_as);
            if let Some(k) = part {
                claimed[k] = Some(i);
            }
        }
        // The part a copy's name says it was made from, in a rule of
        // several parts ("Script (2)"): `k` is not that copy's part when
        // its name says another.
        let stated = |i: usize| match current.len() {
            0 | 1 => None,
            _ => stated_part(&made_as(&rules[i])),
        };
        let placed = |i: usize, k: usize| stated(i).is_none_or(|n| n == k + 1);
        let paired = |pairs: &[(usize, usize)], i: usize| pairs.iter().any(|&(a, b)| a == i || b == i);
        // In a rule of several parts the names say where each part stood
        // when it was copied ("Script (2)"), and 0.6.49 named the copies
        // it made beside others by where the parts stood then. Once parts
        // have moved, two copies under one name may be copies of
        // different parts, so names pair nothing in this rule: when a copy
        // that is as its part is now holds another part than its name
        // says, or when a copy made beside another has no copy it could
        // have been made beside.
        let moved = (0..current.len()).any(|k| {
            claimed[k].is_some_and(|u| {
                !has_gap(&rules[u], "earlier") && stated(u).is_some_and(|n| n != k + 1)
            })
        });
        let alone = current.len() > 1
            && claimed.iter().flatten().any(|&u| {
                has_gap(&rules[u], "earlier")
                    && !paired(&pairs, u)
                    && !stale.iter().any(|&i| made_beside(&rules[i], &rules[u]))
            });
        let by_names = !moved && !alone;
        // A copy that is behind, beside the copy 0.6.49 made of the same
        // part as it is now ("... (updated)"): the two are two copies of
        // that part. Only that copy: the parts of one script share its ID,
        // and a copy of another part is no copy of this one.
        let mut behind: Vec<usize> = vec![];
        for i in stale {
            let beside = (0..current.len()).find_map(|k| {
                claimed[k].filter(|&u| {
                    by_names
                        && u != i
                        && !paired(&pairs, u)
                        && made_beside(&rules[i], &rules[u])
                        && placed(i, k)
                })
            });
            match beside {
                Some(u) => pairs.push((i, u)),
                None => behind.push(i),
            }
        }
        // The parts no copy has yet go to the copies still behind: first
        // to one that was kept against that part, then to one whose name
        // says that part, then in the rules' order.
        let mut open: Vec<usize> = (0..current.len()).filter(|&k| claimed[k].is_none()).collect();
        let mut offered: Vec<(usize, usize)> = vec![];
        for by_name in [false, true] {
            let mut at = 0;
            while at < open.len() {
                let k = open[at];
                let who = behind.iter().position(|&i| match by_name {
                    false => rules[i]["source"]["keptAs"] == current[k].as_str(),
                    true => by_names && stated(i) == Some(k + 1),
                });
                match who {
                    Some(who) => {
                        offered.push((behind.remove(who), k));
                        open.remove(at);
                    }
                    None => at += 1,
                }
            }
        }
        while !open.is_empty() && !behind.is_empty() {
            offered.push((behind.remove(0), open.remove(0)));
        }
        for &(i, k) in &offered {
            found[i] = flag(i, Drift::Changed, Some(current[k].clone()), &sign, None);
        }
        // A copy with no part left. The rule may have changed once more
        // since 0.6.49 copied it again: the copy made before and the one
        // made beside it are both behind now, and one of them was offered
        // the part. They are still two copies of it. Any other copy's part
        // is no longer in the rule.
        for i in behind {
            let beside = offered
                .iter()
                .position(|&(t, k)| by_names && made_beside(&rules[i], &rules[t]) && placed(i, k));
            match beside {
                Some(at) => {
                    let (first, _) = offered.remove(at);
                    found[first] = None;
                    pairs.push((first, i));
                }
                None => found[i] = flag(i, Drift::Deleted, None, &sign, None),
            }
        }
        // Whether `go` is the only copy that is as a part of the rule is
        // now: keeping another copy must not delete it.
        let only = |go: usize| {
            let print = fingerprint(&rules[go]);
            current.iter().any(|part| part.as_str() == print)
                && !group
                    .iter()
                    .any(|&j| j != go && fingerprint(&rules[j]) == print)
        };
        for (a, b) in pairs {
            if found[a].is_none() {
                found[a] = flag(a, Drift::Duplicate, None, &sign, Some(b));
                if let Some(f) = found[a].as_mut() {
                    f.only = only(b);
                }
            }
            found[b] = flag(b, Drift::Duplicate, None, &sign, Some(a));
            if let Some(f) = found[b].as_mut() {
                f.only = only(a);
            }
        }
    }
    found.into_iter().flatten().collect()
}
/// Whether deleting copy `go` to keep copy `keep` would leave a part of
/// their server rule without the one copy that is as that part is now.
/// `listed` holds the parts the rule had when it was last listed, as the
/// listing wrote them with `keep` (see `signature`), and `rules` the Bareed
/// rules there are. With no listing to go by, nothing is known to be safe.
pub fn only_copy_of_a_part(keep: &Value, go: &Value, rules: &[Value]) -> bool {
    let listed = keep["source"]["server"].as_str().unwrap_or_default();
    let parts: Vec<&str> = listed.split(',').filter(|part| !part.is_empty()).collect();
    if parts.is_empty() {
        return true;
    }
    let print = fingerprint(go);
    if !parts.contains(&print) {
        return false;
    }
    let same_rule = |r: &Value| {
        server_id(r) == server_id(go) && r["source"]["account"] == go["source"]["account"]
    };
    fingerprint(keep) != print
        && !rules
            .iter()
            .any(|r| r["id"] != go["id"] && r["id"] != keep["id"] && same_rule(r) && fingerprint(r) == print)
}
/// `name` without the mark 0.6.49 put after the name of a copy it made
/// beside an earlier one ("... (updated)"), in whatever language Bareed
/// spoke then.
fn without_mark(name: &str) -> &str {
    crate::i18n::tr_every("{} (updated)")
        .iter()
        .find_map(|said| name.strip_suffix(said.replace("{}", "").as_str()))
        .map(str::trim_end)
        .filter(|plain| !plain.is_empty())
        .unwrap_or(name)
}
/// The name `rule` was made under: the one it was given as a copy where it
/// says, else the name it had in the first version it keeps from before
/// versions said what made them, else the name it has. Without 0.6.49's
/// "(updated)" mark.
fn made_as(rule: &Value) -> String {
    let said = rule["source"]["name"].as_str().or_else(|| {
        history(rule)
            .iter()
            .find(|v| v["by"] == "copy" || v["by"].is_null())
            .and_then(|v| v["rule"]["name"].as_str())
    });
    let name = said.unwrap_or_else(|| rule["name"].as_str().unwrap_or_default());
    without_mark(name.trim()).to_owned()
}
/// The part of its rule a copy's name says it was made from: 2 for
/// "Script (2)", as copying names the parts of a rule of several.
fn stated_part(name: &str) -> Option<usize> {
    let (_, n) = name.strip_suffix(')')?.rsplit_once(" (")?;
    n.parse().ok().filter(|&n| n > 0)
}
/// Whether copies `a` and `b` were made under the same name.
pub fn same_given_name(a: &Value, b: &Value) -> bool {
    let name = made_as(a);
    !name.is_empty() && name == made_as(b)
}
/// Whether one of the copies `a` and `b` is the copy 0.6.49 made beside the
/// other ("... (updated)"): exactly one of them says an earlier copy is
/// still there, and the two were made under the same name. What an earlier
/// listing said of them (`twin`) is no proof: it is this very judgement,
/// made before. Two copies of different parts of one script are not that,
/// though they share the script's ID.
pub fn made_beside(a: &Value, b: &Value) -> bool {
    has_gap(a, "earlier") != has_gap(b, "earlier") && same_given_name(a, b)
}
/// What a listing writes with a copy and a version leaves out: how the copy
/// stood with its server rule when the rules were last listed.
const TOLD: [&str; 6] = ["drift", "server", "to", "twin", "paired", "twinOnly"];
/// How copies are paired as two copies of one part, as a listing writes it
/// beside `twin`: Keep this copy trusts no pairing made another way.
pub const PAIRING: u64 = 2;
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
        for key in TOLD.iter().chain(&["kept", "keptAs"]) {
            source.remove(*key);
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
    for key in TOLD
        .iter()
        .chain(&["serverId", "fingerprint", "kept", "keptAs", "name"])
    {
        source.remove(*key);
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
    source.remove("twin");
    if let Some(server) = source.remove("server") {
        source.insert("kept".into(), server);
    }
    // The part of the rule it was told to follow is the part it holds.
    match source.remove("to") {
        Some(to) => source.insert("keptAs".into(), to),
        None => source.remove("keptAs"),
    };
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
            for (key, said) in [("to", &f.to), ("twin", &f.twin)] {
                match said {
                    Some(said) => source.insert(key.into(), json!(said)),
                    None => source.remove(key),
                };
            }
            match f.twin {
                Some(_) => source.insert("paired".into(), json!(PAIRING)),
                None => source.remove("paired"),
            };
            match f.only {
                true => source.insert("twinOnly".into(), json!(true)),
                false => source.remove("twinOnly"),
            };
        }
        None => {
            for key in TOLD {
                source.remove(key);
            }
        }
    }
    rule["source"] != before
}
/// The name a copy was given when it was made or last brought up to date,
/// where the copy still says: copies made by 0.6.49 don't.
fn given_name(old: &Value) -> Option<&str> {
    old["source"]["name"].as_str().or_else(|| {
        history(old)
            .iter()
            .find(|v| v["by"] == "copy")
            .and_then(|v| v["rule"]["name"].as_str())
    })
}
/// The copy `old` brought up to date as `copy`, the server rule mapped as
/// copying maps it: in place, under the same ID. It is on only if it was on
/// and the new copy leaves nothing out; an update never turns a copy on.
/// A name the reader gave the copy stays: only a copy still under the name
/// it was given takes the server rule's name.
pub fn updated(old: &Value, copy: &Copy) -> Value {
    let mut new = copy.rule.clone();
    new["id"] = old["id"].clone();
    new["enabled"] = json!(copy.fit == Fit::Full && old["enabled"] == true);
    let was = old["name"].as_str().unwrap_or_default();
    if !was.trim().is_empty() && given_name(old) != Some(was) {
        new["name"] = json!(was);
    }
    if new["source"].is_object() {
        new["source"]["name"] = json!(copy.name);
    }
    new
}
/// Whether `rule`, a stored copy, matches, stops and does what `copy` does:
/// the server rule changed only in what the copy leaves out.
pub fn same_work(rule: &Value, copy: &Copy) -> bool {
    copy.fit != Fit::None
        && ["conditions", "exceptions", "mode", "stop", "actions"]
            .iter()
            .all(|key| rule[*key] == copy.rule[*key])
}
/// `rule` follows `copy` without a word: it does the same already, so only
/// the fingerprint and what is left out are brought up to date. Answers
/// whether that changed the rule.
pub fn follow(rule: &mut Value, copy: &Copy) -> bool {
    let before = rule["source"].clone();
    let keep_server_forwards = rule["enabled"] != true && has_gap(rule, "server_forwards");
    let Some(source) = rule.get_mut("source").and_then(Value::as_object_mut) else {
        return false;
    };
    for key in TOLD.iter().chain(&["kept", "keptAs"]) {
        source.remove(*key);
    }
    source.insert("fingerprint".into(), json!(copy.fingerprint));
    let mut gaps = copy.rule["source"]["gaps"]
        .as_array()
        .cloned()
        .unwrap_or_default();
    if keep_server_forwards {
        let sf = to_local::server_forwards_gap();
        if !gaps.contains(&sf) {
            gaps.push(sf);
        }
    }
    if gaps.is_empty() {
        source.remove("gaps");
    } else {
        source.insert("gaps".into(), json!(gaps));
    }
    rule["source"] != before
}
/// The one of two copies kept: it no longer says an earlier copy is still
/// there, in what it leaves out or in the name 0.6.49 gave it
/// ("... (updated)").
pub fn keep_copy(rule: &mut Value) {
    if has_gap(rule, "earlier") {
        let name = rule["name"].as_str().unwrap_or_default();
        let plain = without_mark(name).to_owned();
        if plain != name {
            rule["name"] = json!(plain);
        }
    }
    let Some(source) = rule.get_mut("source").and_then(Value::as_object_mut) else {
        return;
    };
    for key in TOLD {
        source.remove(key);
    }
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
