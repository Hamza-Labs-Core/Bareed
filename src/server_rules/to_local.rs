//! Server rules as Bareed rules: what a copy of a Microsoft rule, a Gmail
//! filter or a block of a Sieve script keeps, and what it has to leave out.
//!
//! A copy never matches more mail than the server rule does. A match Bareed
//! rules can't make (a regular expression, a header Bareed doesn't read) and
//! an action only a server can take (deleting for good, forwarding as
//! attachment, Sieve vacation/reject) are left out and named, and the copy is
//! then made turned off. Forward and redirect actions map to Bareed's own
//! forward/redirect actions where exact.
use super::{Node, Script};
use crate::store::val;
use serde_json::{json, Value};
use unicode_casefold::UnicodeCaseFold;

pub mod interchange;
mod outlook;

/// A folder of the account the rules are copied in.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Folder {
    pub id: String,
    pub name: String,
    pub role: String,
    /// The parent folder's ID from the provider tree (`Some("")` at top level,
    /// `Some(id)` when nested, `None` when stored without tree metadata).
    pub parent_id: Option<String>,
}
/// The account's folders, from its stored settings.
pub fn folders(config: &Value) -> Vec<Folder> {
    config["folders"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|f| f["virtual"] != true)
        .map(|f| Folder {
            id: val(f, "/id"),
            name: val(f, "/name"),
            role: val(f, "/role"),
            parent_id: f
                .get("parentFolderId")
                .and_then(Value::as_str)
                .map(str::to_owned),
        })
        .filter(|f| !f.id.is_empty())
        .collect()
}
pub struct Context<'a> {
    pub account: &'a str,
    /// An IMAP mailbox archives to All Mail with a move that says so.
    pub imap: bool,
    /// An Outlook (Microsoft Graph) mailbox keeps folders in a tree whose
    /// display names may themselves contain `" / "`.
    pub outlook: bool,
    pub folders: &'a [Folder],
    /// Gmail's label names, by label ID.
    pub labels: &'a Value,
}
/// How much of a server rule its copy keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fit {
    /// All of it: the copy is on when the server rule is.
    Full,
    /// At least one condition and one action: the copy is made turned off.
    Partial,
    /// Nothing Bareed rules can run: no copy is made.
    None,
}
/// One Bareed rule a server rule would be copied as.
#[derive(Clone, Debug)]
pub struct Copy {
    pub fit: Fit,
    pub name: String,
    /// The server rule's ID; every block of a Sieve script has the script's.
    pub server_id: String,
    /// Changes when what the server rule matches or does changes.
    pub fingerprint: String,
    /// The Bareed rule, null when nothing fits.
    pub rule: Value,
    /// What was left out (see `gap_text`).
    pub gaps: Vec<Value>,
    /// The copy matches the very mail the server rule does, not less of it:
    /// only then can the server rule be turned off for the copy.
    pub exact: bool,
    /// The conditions any one of which holding is the server rule matching,
    /// when that can be said so. For the rules after one that stops others.
    pub only_when: Option<Vec<Value>>,
}
impl Copy {
    /// Leaves `gap` out as well: a copy that was whole is then made turned off.
    fn add_gap(&mut self, gap: Value) {
        if self.gaps.contains(&gap) {
            return;
        }
        self.gaps.push(gap);
        if self.fit == Fit::Full {
            self.fit = Fit::Partial;
        }
        if self.rule.is_object() {
            self.rule["enabled"] = json!(false);
            self.rule["source"]["gaps"] = json!(self.gaps);
        }
    }
    /// An earlier server rule stops the rules after it on the mail it
    /// matches, and nothing in Bareed rules does that for it: this copy
    /// passes over that mail (`when`), or says it can't.
    fn hold_back(&mut self, when: &Option<Vec<Value>>) {
        match when {
            Some(found) => {
                if let Some(list) = self
                    .rule
                    .get_mut("exceptions")
                    .and_then(Value::as_array_mut)
                {
                    for c in found {
                        if !list.contains(c) {
                            list.push(c.clone());
                        }
                    }
                }
            }
            None => self.add_gap(gap("stopped", "", "", "")),
        }
    }
    /// The stopping rules before the server rule (`context`, their
    /// fingerprints) are part of what this copy is.
    fn after(&mut self, context: &str) {
        if context.is_empty() {
            return;
        }
        self.fingerprint = fnv(&format!("{}\n{context}", self.fingerprint));
        if self.rule.is_object() {
            self.rule["source"]["fingerprint"] = json!(self.fingerprint);
        }
    }
}
/// Whether a copy of the same server rule is already among `existing`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Known {
    New,
    /// A copy exists, of the rule as it was before it changed on the server.
    Changed,
    Same,
}
/// `current` holds the fingerprints of every copy the server rule has now:
/// a Sieve script's blocks are told apart by what they say, not by their
/// place, so a block that only moved is still the same one.
pub fn known(copy: &Copy, existing: &[Value], current: &[String]) -> Known {
    if copy.server_id.is_empty() {
        return Known::New;
    }
    if stored(copy, existing).is_some() {
        return Known::Same;
    }
    // A copy the reader kept as it is against the rule as it is now is
    // not one to bring up to date: it stands for its part of the rule.
    let (kept, gone): (Vec<&Value>, Vec<&Value>) = existing
        .iter()
        .filter(|e| {
            e["source"]["serverId"] == copy.server_id.as_str()
                && !current
                    .iter()
                    .any(|f| e["source"]["fingerprint"] == f.as_str())
        })
        .partition(|e| kept_as_is(e, current));
    if !gone.is_empty() {
        Known::Changed
    } else if !kept.is_empty() {
        Known::Same
    } else {
        Known::New
    }
}
/// Whether the reader chose to keep copy `e` as it is though its server
/// rule changed to what it is now (`current`, its fingerprints).
fn kept_as_is(e: &Value, current: &[String]) -> bool {
    e["source"]["kept"] == super::linked::signature(current).as_str()
}
/// The copy of the same server rule, unchanged, already among `existing`.
fn stored<'a>(copy: &Copy, existing: &'a [Value]) -> Option<&'a Value> {
    existing.iter().find(|e| {
        e["source"]["serverId"] == copy.server_id.as_str()
            && e["source"]["fingerprint"] == copy.fingerprint.as_str()
    })
}
/// Whether `e`, a stored copy of `c`'s server rule, still matches, stops
/// and does what the copy was made to: the reader may have changed it
/// since, and it keeps saying where it came from. A row of the question's
/// list carries no actions; there only the rest is compared.
fn unchanged(c: &Copy, e: &Value) -> bool {
    ["conditions", "exceptions", "mode", "stop"]
        .iter()
        .all(|key| e[*key] == c.rule[*key])
        && e.get("actions").is_none_or(|a| *a == c.rule["actions"])
}
/// A stored copy that is on and left nothing out.
fn on_and_whole(e: &Value) -> bool {
    e["enabled"] == true
        && !e["source"]["gaps"]
            .as_array()
            .is_some_and(|g| !g.is_empty())
}
fn fingerprints(copies: &[Copy]) -> Vec<String> {
    copies.iter().map(|c| c.fingerprint.clone()).collect()
}
/// Whether the server lets one rule be turned off without the others:
/// Gmail filters have no off, and a server that runs a single script would
/// stop filtering altogether.
pub fn can_turn_off(capabilities: &Value) -> bool {
    capabilities["toggle"] != false && capabilities["singleActive"] != true
}
/// Whether server rule `r` can be turned off once copied as `copies`: it is
/// on and can be changed, and every copy, new or made before, is on, left
/// nothing out and matches the very mail the server rule does.
pub fn turn_off_ok(r: &Value, copies: &[Copy], existing: &[Value]) -> bool {
    let current = fingerprints(copies);
    enabled(r)
        && r["isReadOnly"] != true
        && r["hasError"] != true
        && !copies.is_empty()
        && copies.iter().all(|c| {
            c.fit == Fit::Full
                && c.exact
                && match known(c, existing, &current) {
                    Known::New => true,
                    // Whether the copy was changed since is the job's to
                    // say, which reads the rules whole.
                    Known::Same => stored(c, existing).is_some_and(|e| {
                        on_and_whole(e) && (e.get("actions").is_none() || unchanged(c, e))
                    }),
                    Known::Changed => false,
                }
        })
}
/// The sentence a left-out part is told with, by its kind; `named` when
/// there is something to name in it.
pub fn gap_template(kind: &str, named: bool) -> &'static str {
    match (kind, named) {
        ("folder", true) => "The folder {} wasn't found on this account",
        ("folder", false) => "The folder it moves mail to wasn't found on this account",
        ("folder_ambiguous", true) => {
            "The folder {} couldn't be matched unambiguously on this account"
        }
        ("folder_ambiguous", false) => {
            "The folder it names couldn't be matched unambiguously on this account"
        }
        ("combine", _) => "{} can't be combined with the other conditions in Bareed rules",
        ("branch", _) => {
            "It runs only when an earlier part of the script doesn't match, which Bareed rules can't keep"
        }
        ("always", _) => "It runs on every message, and Bareed rules need a condition",
        ("nothing", _) => "Nothing it does is available in Bareed rules",
        ("unread", _) => "Bareed couldn't read this script",
        ("damaged", _) => "Bareed couldn't read its conditions or exceptions",
        ("file", _) => "Bareed couldn't read the rest of this file",
        ("off", _) => "It is turned off, and a Sieve script has no rules that are off",
        ("sieve", _) => "{} isn't available in a Sieve script",
        ("scope", _) => "A Sieve script runs only on arriving mail, and this rule covers other folders",
        ("words", _) => {
            "Gmail matches {} in the subject as whole words, and Bareed rules match it anywhere in the subject"
        }
        ("stopped", _) => {
            "An earlier rule stops the rules after it on its mail, and this copy can't tell which mail that is"
        }
        ("spam", _) => "On the server it leaves spam alone, and Bareed rules run on spam too",
        ("earlier", _) => {
            "The server rule changed since it was copied, and the earlier copy is still among the Bareed rules"
        }
        ("server_forwards", _) => "The server already forwards this mail",
        ("redirect_attachment", _) => {
            "Bareed forwards redirected messages as an attachment on this provider instead of resending them unchanged"
        }
        ("redirect_no_keep", _) => {
            "On the server, redirect without :copy removes the message from the inbox, while Bareed keeps a copy"
        }
        (_, true) => "{} isn't available in Bareed rules",
        (_, false) => "Part of it isn't available in Bareed rules",
    }
}
/// Gap entry explaining that a copied send rule was saved turned off because
/// the server rule is still active.
pub fn server_forwards_gap() -> Value {
    gap("server_forwards", "", "", "")
}
/// Every sentence `gap_template` can give.
#[cfg(test)]
pub const GAP_TEMPLATES: [&str; 22] = [
    "The folder {} wasn't found on this account",
    "The folder it moves mail to wasn't found on this account",
    "The folder {} couldn't be matched unambiguously on this account",
    "The folder it names couldn't be matched unambiguously on this account",
    "{} can't be combined with the other conditions in Bareed rules",
    "It runs only when an earlier part of the script doesn't match, which Bareed rules can't keep",
    "It runs on every message, and Bareed rules need a condition",
    "Nothing it does is available in Bareed rules",
    "Bareed couldn't read this script",
    "Bareed couldn't read the rest of this file",
    "It is turned off, and a Sieve script has no rules that are off",
    "{} isn't available in a Sieve script",
    "A Sieve script runs only on arriving mail, and this rule covers other folders",
    "Gmail matches {} in the subject as whole words, and Bareed rules match it anywhere in the subject",
    "An earlier rule stops the rules after it on its mail, and this copy can't tell which mail that is",
    "On the server it leaves spam alone, and Bareed rules run on spam too",
    "The server rule changed since it was copied, and the earlier copy is still among the Bareed rules",
    "The server already forwards this mail",
    "Bareed forwards redirected messages as an attachment on this provider instead of resending them unchanged",
    "On the server, redirect without :copy removes the message from the inbox, while Bareed keeps a copy",
    "{} isn't available in Bareed rules",
    "Part of it isn't available in Bareed rules",
];
/// A left-out part as it is told, in the language shown now. `graph_label`
/// names a Microsoft condition or action by its key.
pub fn gap_text(gap: &Value, graph_label: &dyn Fn(&str) -> String) -> String {
    let key = val(gap, "/key");
    let label = val(gap, "/label");
    let label = if !key.is_empty() {
        graph_label(&key)
    } else if label.is_empty() {
        String::new()
    } else {
        crate::i18n::tr_str(&label)
    };
    let value = val(gap, "/value");
    let what = [label.trim(), value.trim()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    let what = crate::bidi::strip_bidi_controls(&what);
    let template = crate::i18n::tr_str(gap_template(&val(gap, "/t"), !what.is_empty()));
    template.replacen("{}", &what, 1)
}
/// The Bareed rules `rule` would be copied as: one, or one for each block
/// of a Sieve script. `name` is the rule's name as Rules lists it.
pub fn map(rule: &Value, name: &str, cx: &Context) -> Vec<Copy> {
    let id = rule_id(rule);
    let name = if name.trim().is_empty() {
        id
    } else {
        name.trim()
    };
    if rule["criteria"].is_object() || rule["action"].is_object() {
        vec![gmail(rule, name, cx)]
    } else if rule["script"].is_string() || rule["Sieve"].is_string() {
        sieve(rule, name, cx)
    } else {
        vec![graph(rule, name, cx)]
    }
}
/// What a rule that is on stops the rules after it for: `Some(found)` for
/// the mail any of `found` matches, `Some(None)` for mail Bareed rules
/// can't name. None for a rule that stops nothing. A Microsoft rule says
/// "stop processing more rules"; a Proton filter is run as an included
/// script, where `stop` ends all filtering.
fn stopper(r: &Value, copies: &[Copy]) -> Option<Stops> {
    if !enabled(r) {
        return None;
    }
    if is_set(&r["actions"]["stopProcessingRules"]) {
        return Some(Stops {
            when: copies.first().and_then(|c| c.only_when.clone()),
            all: true,
        });
    }
    proton_stop(r)
}
/// The mail a rule stops the rules after it for.
struct Stops {
    /// Any of these matching, when Bareed rules can name the mail.
    when: Option<Vec<Value>>,
    /// It stops them for all of that mail. When not, a later copy that
    /// passes over that mail finds less mail than its server rule.
    all: bool,
}
/// The copy of a rule that stops the rules after it, as it was planned.
#[derive(Clone, Debug)]
pub struct Stopper {
    server_id: String,
    fingerprint: String,
    rule: Value,
}
impl Stopper {
    /// Whether `e`, a stored Bareed rule, is still this copy: one changed
    /// since may stop the rules after it for other mail.
    fn is(&self, e: &Value) -> bool {
        e["source"]["serverId"] == self.server_id.as_str()
            && e["source"]["fingerprint"] == self.fingerprint.as_str()
            && ["conditions", "exceptions", "mode", "stop"]
                .iter()
                .all(|key| e[*key] == self.rule[*key])
    }
}
/// Whether a Bareed rule already there keeps mail from `copies`, the copies
/// of one server rule: it is on, stops the rules after it and comes before
/// one of them (a new copy comes after every rule there is). Not the copy,
/// unchanged, of a rule that does the same on the server (`before`).
pub fn shadowed(existing: &[Value], copies: &[Copy], before: &[Stopper]) -> bool {
    // A copy of the same rule, as it was made, is no stranger to the others.
    let own = |e: &Value| {
        copies.iter().any(|c| {
            e["source"]["serverId"] == c.server_id.as_str()
                && e["source"]["fingerprint"] == c.fingerprint.as_str()
                && unchanged(c, e)
        })
    };
    copies.iter().filter(|c| c.fit != Fit::None).any(|c| {
        let at = existing
            .iter()
            .position(|e| {
                e["source"]["serverId"] == c.server_id.as_str()
                    && e["source"]["fingerprint"] == c.fingerprint.as_str()
            })
            .unwrap_or(existing.len());
        existing[..at].iter().any(|e| {
            e["enabled"] == true && e["stop"] == true && !own(e) && !before.iter().any(|s| s.is(e))
        })
    })
}
/// A rule that is on and stops the rules after it.
fn stops(r: &Value) -> bool {
    enabled(r) && (is_set(&r["actions"]["stopProcessingRules"]) || proton_stop(r).is_some())
}
/// The Bareed rules each of `rules` would be copied as, in the order given.
/// `all` is every rule of the account in the order the server runs them
/// (empty when `rules` is all of them). A rule that is on and stops the
/// rules after it keeps its mail from them on the server: every later copy
/// passes over that mail by itself, as an exception, whether or not the
/// stopping rule is copied, is on, or runs first among the Bareed rules.
/// Where its mail can't be said as an exception, the later copies say so.
/// The stopping rules before a rule are part of what its copy is: a change
/// to them makes it another copy.
#[cfg(test)]
pub fn plan(rules: &[Value], names: &[String], all: &[Value], cx: &Context) -> Vec<Vec<Copy>> {
    plan_all(rules, names, all, cx).0
}
/// With the copies of each rule, the copies of the stopping rules the
/// server runs before it.
pub type Planned = (Vec<Vec<Copy>>, Vec<Vec<Stopper>>);
pub fn plan_all(rules: &[Value], names: &[String], all: &[Value], cx: &Context) -> Planned {
    let all = if all.is_empty() { rules } else { all };
    let mut out: Vec<Option<Vec<Copy>>> = rules.iter().map(|_| None).collect();
    let mut before: Vec<Vec<Stopper>> = rules.iter().map(|_| vec![]).collect();
    let mut earlier: Vec<Stops> = vec![];
    let mut stoppers: Vec<Stopper> = vec![];
    let mut context = String::new();
    for r in all {
        let id = rule_id(r);
        let at = rules
            .iter()
            .position(|p| !id.is_empty() && rule_id(p) == id)
            .filter(|&k| out[k].is_none());
        let name = at.and_then(|k| names.get(k)).map_or("", String::as_str);
        let mut copies = map(r, name, cx);
        for c in &mut copies {
            for stops in &earlier {
                c.hold_back(&stops.when);
                if !stops.all {
                    c.exact = false;
                }
            }
            c.after(&context);
        }
        if let Some(k) = at {
            before[k] = stoppers.clone();
        }
        if let Some(stops) = stopper(r, &copies) {
            earlier.push(stops);
            for c in &copies {
                context.push_str(&c.fingerprint);
                context.push('\n');
                stoppers.push(Stopper {
                    server_id: c.server_id.clone(),
                    fingerprint: c.fingerprint.clone(),
                    rule: c.rule.clone(),
                });
            }
        }
        if let Some(k) = at {
            out[k] = Some(copies);
        }
    }
    let copies = out
        .into_iter()
        .enumerate()
        .map(|(k, copies)| {
            copies.unwrap_or_else(|| map(&rules[k], names.get(k).map_or("", String::as_str), cx))
        })
        .collect();
    (copies, before)
}
/// The rules picked when the question was asked (`rules`, with `names`), as
/// the server lists them `now`: in the order it runs them, each as it is
/// now. With them, the names of those that are no longer there.
pub fn refreshed(
    rules: &[Value],
    names: &[String],
    now: &[Value],
) -> (Vec<Value>, Vec<String>, Vec<String>) {
    let name = |k: usize| names.get(k).cloned().unwrap_or_default();
    let mut found = vec![false; rules.len()];
    let (mut fresh, mut named) = (vec![], vec![]);
    for r in now {
        let id = rule_id(r);
        let at = rules
            .iter()
            .position(|p| !id.is_empty() && rule_id(p) == id)
            .filter(|&k| !found[k]);
        if let Some(k) = at {
            found[k] = true;
            fresh.push(r.clone());
            named.push(name(k));
        }
    }
    let gone = (0..rules.len()).filter(|&k| !found[k]).map(name).collect();
    (fresh, named, gone)
}
/// Of the rules that could be turned off (`ok`, by their place in `rules`),
/// those that are: a rule that stops the rules after it is turned off only
/// when every later rule that is on is turned off with it, or those would
/// start running on its mail.
pub fn turn_off_set(rules: &[Value], all: &[Value], ok: &[usize]) -> Vec<usize> {
    let all = if all.is_empty() { rules } else { all };
    let mut later_off = true;
    let mut out = vec![];
    for r in all.iter().rev().filter(|r| enabled(r)) {
        let id = rule_id(r);
        let at = ok
            .iter()
            .copied()
            .find(|&k| !id.is_empty() && rule_id(&rules[k]) == id);
        match at {
            Some(k) if !stops(r) || later_off => out.push(k),
            _ => later_off = false,
        }
    }
    out.sort_unstable();
    out
}
/// What the server said to turning a rule off, when that is not that it
/// is off now.
pub fn toggle_problem(reply: &Value) -> Option<String> {
    if reply["outcomeUnknown"] == true {
        return Some(
            crate::i18n::tr(
                "The server didn't say whether the rule was turned off. Check it there.",
            )
            .to_string(),
        );
    }
    if reply["notApplied"] == true || reply["conflict"] == true {
        let detail = val(reply, "/detail");
        return Some(match detail.trim() {
            "" => crate::i18n::tr("The server didn't turn the rule off.").to_string(),
            said => said.to_owned(),
        });
    }
    None
}
/// Of the rules that may be turned off (`whole`), those the question
/// counted (`ids`): the server's rules were read again since, and nothing
/// the reader was not asked about is turned off.
pub fn counted(rules: &[Value], all: &[Value], whole: &[usize], ids: &[String]) -> Vec<usize> {
    let asked: Vec<usize> = whole
        .iter()
        .copied()
        .filter(|&k| ids.iter().any(|id| id.as_str() == rule_id(&rules[k])))
        .collect();
    turn_off_set(rules, all, &asked)
}
/// Turns off the rules in `whole` (by their place in `rules`, which is the
/// order the server runs them) with `toggle`, the last first: a rule that
/// stops the rules after it is only turned off once they all are, and is
/// left on when one of them couldn't be. Answers how many were turned off,
/// and why each of the others is still on.
pub fn turn_off(
    rules: &[Value],
    whole: &[usize],
    toggle: &mut dyn FnMut(usize) -> Result<(), String>,
) -> (usize, Vec<(usize, String)>) {
    let mut order = whole.to_vec();
    order.sort_unstable();
    let mut off = 0;
    let mut still = vec![];
    let mut failed = false;
    for &k in order.iter().rev() {
        if failed && stops(&rules[k]) {
            still.push((
                k,
                crate::i18n::tr("It stays on because a later rule couldn't be turned off.")
                    .to_string(),
            ));
            continue;
        }
        match toggle(k) {
            Ok(()) => off += 1,
            Err(e) => {
                failed = true;
                still.push((k, e));
            }
        }
    }
    still.sort_by_key(|(k, _)| *k);
    (off, still)
}
/// What copying `rules` did, and the rules (by their place in `rules`) that
/// were copied whole and can be turned off on the server.
pub struct Outcome {
    pub report: Value,
    pub whole: Vec<usize>,
    /// Those and the rules that stop the others which are left on because
    /// a rule after them is.
    pub fit: Vec<usize>,
    /// The rules with a copy made before that was changed in Bareed since.
    pub edited: Vec<usize>,
    /// The rules that were copied whole and are left on all the same: a
    /// Bareed rule before the copy stops the rules after it, so the copy may
    /// not get to run.
    pub shadowed: Vec<usize>,
    /// Newly saved local copies as `(server_rule_index, local_rule_id, was_full_fit)`.
    pub saved: Vec<(usize, String, bool)>,
}
/// Copies `rules` in the order given (see `plan` for `all`): each copy not
/// already among `existing` is handed to `save`, which stores it and
/// answers its ID. A copy made before of a rule that changed since is
/// brought up to date in place: `save` is handed the rule under the ID it
/// has, and stores it there.
pub fn copy_all(
    rules: &[Value],
    names: &[String],
    all: &[Value],
    cx: &Context,
    existing: &mut Vec<Value>,
    save: &mut dyn FnMut(&Value) -> crate::Result<String>,
) -> Outcome {
    let (mut copied, mut partial, mut already) = (0u64, 0u64, 0u64);
    let (mut updated, mut updated_off) = (0u64, 0u64);
    let mut skipped = vec![];
    let mut failed = vec![];
    let outdated: Vec<Value> = vec![];
    let mut whole = vec![];
    let mut behind = vec![];
    let mut edited = vec![];
    let mut saved = vec![];
    let (planned, before) = plan_all(rules, names, all, cx);
    for (k, (r, copies)) in rules.iter().zip(planned).enumerate() {
        let current = fingerprints(&copies);
        let mut fits = !copies.is_empty();
        let mut made = vec![];
        // The copies made before of this rule as it was then, in their
        // order: each is brought up to date as a part of the rule that has
        // no copy yet.
        let id = rule_id(r);
        let mut stale: Vec<usize> = (0..existing.len())
            .filter(|&i| {
                let e = &existing[i];
                !id.is_empty()
                    && e["source"]["serverId"] == id
                    && !current
                        .iter()
                        .any(|f| e["source"]["fingerprint"] == f.as_str())
            })
            .collect();
        // Those the reader kept as they are stay so: each stands for a
        // part of the rule, and no copy is made beside it.
        let mut kept_copies = stale
            .iter()
            .filter(|&&i| kept_as_is(&existing[i], &current))
            .count();
        stale.retain(|&i| !kept_as_is(&existing[i], &current));
        for c in copies {
            made.push(c.clone());
            if c.fit == Fit::None {
                fits = false;
                skipped.push(json!({"label": c.name, "gaps": c.gaps}));
                continue;
            }
            let mut state = known(&c, existing, &current);
            // A part of the rule with no copy of its own: a copy kept as it
            // is stands for it, one part each; past those it is a part to
            // copy.
            let unmatched = stored(&c, existing).is_none();
            if unmatched && state != Known::New && stale.is_empty() {
                if kept_copies > 0 {
                    kept_copies -= 1;
                    already += 1;
                    fits = false;
                    continue;
                }
                state = Known::New;
            }
            if state == Known::Same {
                already += 1;
                // A copy turned off, one that left something out or one
                // the reader changed since does not stand in for the
                // server rule.
                let kept = stored(&c, existing);
                if kept.is_some_and(|e| !unchanged(&c, e)) && !edited.contains(&k) {
                    edited.push(k);
                }
                if !(c.exact && kept.is_some_and(|e| on_and_whole(e) && unchanged(&c, e))) {
                    fits = false;
                }
                continue;
            }
            if state == Known::Changed && !stale.is_empty() {
                // The copy made before is changed in place, and keeps what
                // it was as a version: the two never both run. It is never
                // turned on by this, and does not stand in for the server
                // rule in the same step.
                let at = stale.remove(0);
                let rule = super::linked::updated(&existing[at], &c);
                fits = false;
                match save(&rule) {
                    Ok(_) => {
                        updated += 1;
                        if c.fit == Fit::Partial {
                            updated_off += 1;
                        }
                        existing[at] = rule;
                    }
                    Err(e) => failed.push(json!({"label": c.name, "problem": e.to_string()})),
                }
                continue;
            }
            if c.fit == Fit::Partial || !c.exact {
                fits = false;
            }
            let mut rule = c.rule.clone();
            match save(&rule) {
                Ok(id) => {
                    rule["id"] = json!(id);
                    existing.push(rule);
                    saved.push((k, id, c.fit == Fit::Full));
                    if c.fit == Fit::Full {
                        copied += 1;
                    } else {
                        partial += 1;
                    }
                }
                Err(e) => {
                    fits = false;
                    failed.push(json!({"label": c.name, "problem": e.to_string()}));
                }
            }
        }
        if !(fits && enabled(r) && r["isReadOnly"] != true && r["hasError"] != true) {
            continue;
        }
        // The copies come after the Bareed rules already there. One of
        // those that is on and stops the rules after it keeps its mail
        // from the copy, unless it is the copy of a rule that does the same
        // to this one on the server.
        if shadowed(existing, &made, &before[k]) {
            behind.push(k);
        } else {
            whole.push(k);
        }
    }
    Outcome {
        report: json!({"copied": copied, "partial": partial, "already": already, "updated": updated, "updatedOff": updated_off, "skipped": skipped, "failed": failed, "outdated": outdated}),
        whole: turn_off_set(rules, all, &whole),
        fit: whole,
        shadowed: behind,
        edited,
        saved,
    }
}
/// A server rule's ID.
pub fn rule_id(r: &Value) -> &str {
    r["id"]
        .as_str()
        .or_else(|| r["ID"].as_str())
        .unwrap_or_default()
}
/// Whether a server rule is on.
pub fn is_on(r: &Value) -> bool {
    enabled(r)
}
fn enabled(r: &Value) -> bool {
    r["isEnabled"] == true || r["enabled"] == true || r["Status"] == 1
}
fn is_set(v: &Value) -> bool {
    !(v.is_null() || *v == false || v.as_array().is_some_and(Vec::is_empty))
}
pub(crate) fn gap(kind: &str, key: &str, label: &str, value: &str) -> Value {
    json!({"t": kind, "key": key, "label": label, "value": value})
}
fn cond(field: &str, op: &str, value: &str) -> Value {
    json!({"field": field, "op": op, "value": value})
}
fn act(kind: &str) -> Value {
    json!({"type": kind})
}
fn fnv(s: &str) -> String {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    format!("{h:016x}")
}
/// `v` written the same way whatever order its fields came in, without the
/// fields a server leaves unset.
fn canonical(v: &Value, out: &mut String) {
    match v {
        Value::Object(o) => {
            let mut fields: Vec<(&String, &Value)> = o.iter().filter(|(_, x)| is_set(x)).collect();
            fields.sort_by(|a, b| a.0.cmp(b.0));
            out.push('{');
            for (k, x) in fields {
                out.push_str(k);
                out.push(':');
                canonical(x, out);
                out.push(',');
            }
            out.push('}');
        }
        Value::Array(a) => {
            out.push('[');
            for x in a {
                canonical(x, out);
                out.push(',');
            }
            out.push(']');
        }
        other => out.push_str(&other.to_string()),
    }
}
fn by_role<'a>(cx: &'a Context, role: &str) -> Option<&'a Folder> {
    cx.folders.iter().find(|f| f.role == role)
}
fn by_path<'a>(cx: &'a Context, path: &str) -> Option<&'a Folder> {
    cx.folders
        .iter()
        .find(|f| f.id == path)
        .or_else(|| cx.folders.iter().find(|f| f.name == path))
        .or_else(|| cx.folders.iter().find(|f| f.id.eq_ignore_ascii_case(path)))
        .or_else(|| cx.folders.iter().find(|f| f.name.eq_ignore_ascii_case(path)))
        .or_else(|| {
            let role = match path.to_ascii_lowercase().as_str() {
                "trash" => "trash",
                "archive" => "archive",
                "spam" | "junk" => "junk",
                "inbox" => "inbox",
                _ => return None,
            };
            by_role(cx, role)
        })
}
fn move_to(cx: &Context, f: &Folder) -> Value {
    let mut action = json!({"type": "move", "value": f.id});
    if cx.imap && f.role == "all" {
        action["archiveAll"] = json!(true);
    }
    action
}
/// A rule being put together.
#[derive(Default)]
struct Draft {
    /// What must all hold. Each is one condition, or several of which any
    /// may hold, with what to say if those can't be kept.
    groups: Vec<(Vec<Value>, Value)>,
    /// The server rule runs when any one of its conditions holds.
    any: bool,
    exceptions: Vec<Value>,
    actions: Vec<Value>,
    moved: bool,
    stop: bool,
    gaps: Vec<Value>,
    /// A match was kept that finds less mail than the server's does.
    inexact: bool,
    /// A condition or an exception of the server rule was left out.
    lossy: bool,
    /// An Outlook folder lookup failed or was ambiguous; refuse the whole rule
    /// instead of saving a partial rule with only remaining flag actions.
    refused: bool,
}
impl Draft {
    fn finish(
        mut self,
        name: &str,
        on: bool,
        server_id: String,
        fingerprint: String,
        cx: &Context,
    ) -> Copy {
        let groups = std::mem::take(&mut self.groups);
        let mut mode = "all";
        let mut conditions: Vec<Value> = vec![];
        if self.any {
            mode = "any";
            for (found, _) in groups {
                conditions.extend(found);
            }
        } else {
            // Bareed rules hold all of their conditions or any of them, never
            // a mix: several values for one condition can't be kept beside
            // other conditions.
            let (single, several): (Vec<_>, Vec<_>) =
                groups.into_iter().partition(|(found, _)| found.len() == 1);
            let mut several = several.into_iter();
            if single.is_empty() {
                if let Some((found, _)) = several.next() {
                    mode = "any";
                    conditions = found;
                }
            } else {
                for (found, _) in single {
                    conditions.extend(found);
                }
            }
            for (_, what) in several {
                self.lossy = true;
                self.gaps.push(what);
            }
        }
        if conditions.len() < 2 {
            mode = "all";
        }
        // A move comes last, after what marks the message.
        self.actions.sort_by_key(|a| a["type"] == "move");
        if conditions.is_empty() && self.gaps.is_empty() {
            self.gaps.push(gap("always", "", "", ""));
        }
        if self.actions.is_empty() && self.gaps.is_empty() {
            self.gaps.push(gap("nothing", "", "", ""));
        }
        let only_when = (!self.lossy
            && !self.inexact
            && self.exceptions.is_empty()
            && !conditions.is_empty()
            // A category an earlier rule gave is not on the message the
            // rules are run on, so it can't hold a later rule back.
            && !conditions.iter().any(|c| c["field"] == "category")
            && (conditions.len() == 1 || mode == "any"))
            .then(|| conditions.clone());
        let fit = if self.refused || conditions.is_empty() || self.actions.is_empty() {
            Fit::None
        } else if self.gaps.is_empty() {
            Fit::Full
        } else {
            Fit::Partial
        };
        let rule = if fit == Fit::None {
            Value::Null
        } else {
            let mut source =
                json!({"account": cx.account, "serverId": server_id, "fingerprint": fingerprint});
            if !self.gaps.is_empty() {
                source["gaps"] = json!(self.gaps);
            }
            json!({
                "name": name,
                "enabled": on && fit == Fit::Full,
                "mode": mode,
                "stop": self.stop,
                "conditions": conditions,
                "exceptions": self.exceptions,
                "actions": self.actions,
                "source": source,
            })
        };
        Copy {
            fit,
            name: name.to_owned(),
            server_id,
            fingerprint,
            rule,
            gaps: self.gaps,
            exact: !self.inexact,
            only_when,
        }
    }
}
/// One condition for each of `fields` and each of `values`.
fn each(fields: &[&str], op: &str, values: &[String]) -> Vec<Value> {
    let mut out = vec![];
    for value in values {
        for field in fields {
            out.push(cond(field, op, value));
        }
    }
    out
}

// Microsoft rules.

fn texts(v: &Value) -> Vec<String> {
    v.as_array()
        .into_iter()
        .flatten()
        .filter_map(|x| x.as_str().or_else(|| x["emailAddress"]["address"].as_str()))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}
fn shown(v: &Value) -> String {
    if let Some(s) = v.as_str() {
        return s.to_owned();
    }
    if v.is_array() {
        return texts(v).join("; ");
    }
    if let Some(n) = v.as_u64() {
        return n.to_string();
    }
    String::new()
}
/// The conditions a Microsoft condition is in Bareed rules: any of them
/// holding is the condition holding. Empty when there is none.
fn graph_conditions(key: &str, v: &Value) -> Vec<Value> {
    let values = texts(v);
    match key {
        "subjectContains" => each(&["subject"], "contains", &values),
        "bodyContains" => each(&["body"], "contains", &values),
        "senderContains" => each(&["sender"], "contains", &values),
        "bodyOrSubjectContains" => each(&["subject", "body"], "contains", &values),
        "fromAddresses" => each(&["sender"], "equals", &values),
        "sentToAddresses" => each(&["to", "cc"], "equals", &values),
        "recipientContains" => each(&["to", "cc"], "contains", &values),
        "categories" => each(&["category"], "equals", &values),
        "hasAttachments" if *v == true => vec![cond("attachments", "equals", "yes")],
        "importance" => v
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|s| vec![cond("importance", "equals", s)])
            .unwrap_or_default(),
        _ => vec![],
    }
}
/// A value `texts` would change or drop: one with spaces around it, which
/// Bareed rules look for without them, or one that is nothing but spaces.
/// Either way the copy would not match the mail the server does.
fn padded(v: &Value) -> bool {
    v.as_array().into_iter().flatten().any(|x| {
        match x.as_str().or_else(|| x["emailAddress"]["address"].as_str()) {
            Some(s) => s.trim().is_empty() || s.trim().len() != s.len(),
            None => true,
        }
    })
}
fn graph(r: &Value, name: &str, cx: &Context) -> Copy {
    let mut d = Draft::default();
    for (k, v) in r["conditions"].as_object().into_iter().flatten() {
        if !is_set(v) {
            continue;
        }
        let found = graph_conditions(k, v);
        if found.is_empty() || padded(v) {
            d.lossy = true;
            d.gaps.push(gap("unavailable", k, "", &shown(v)));
        } else {
            d.groups.push((found, gap("combine", k, "", &shown(v))));
        }
    }
    for (k, v) in r["exceptions"].as_object().into_iter().flatten() {
        if !is_set(v) {
            continue;
        }
        // The rule holds back when any exception holds, as a Bareed rule
        // does. Not for a category: one an earlier rule gave is not on the
        // message the rules are run on.
        let found = graph_conditions(k, v);
        if found.is_empty() || padded(v) || k == "categories" {
            d.lossy = true;
            d.gaps.push(gap("unavailable", k, "", &shown(v)));
        } else {
            d.exceptions.extend(found);
        }
    }
    for (k, v) in r["actions"].as_object().into_iter().flatten() {
        if !is_set(v) {
            continue;
        }
        match k.as_str() {
            "stopProcessingRules" => d.stop = true,
            "markAsRead" => d.actions.push(act("mark read")),
            "assignCategories" => {
                for category in texts(v) {
                    d.actions
                        .push(json!({"type": "categorize", "value": category}));
                }
            }
            "moveToFolder" => match v
                .as_str()
                .and_then(|id| cx.folders.iter().find(|f| f.id == id))
            {
                Some(f) => d.actions.push(move_to(cx, f)),
                None => d.gaps.push(gap("folder", "", "", "")),
            },
            "delete" => match by_role(cx, "trash") {
                Some(f) => d.actions.push(move_to(cx, f)),
                None => d.gaps.push(gap("unavailable", k, "", "")),
            },
            "forwardTo" | "redirectTo" => {
                let raw = texts(v);
                let normalized: Option<Vec<String>> = (v.is_array() && !raw.is_empty())
                    .then(|| {
                        raw.iter()
                            .map(|a| crate::junk::normalize_address(a))
                            .collect::<Option<Vec<_>>>()
                    })
                    .flatten();
                match normalized {
                    Some(addrs) if !addrs.is_empty() => {
                        let kind = if k == "forwardTo" { "forward" } else { "redirect" };
                        d.actions.push(json!({"type": kind, "value": addrs.join(", ")}));
                        if k == "redirectTo" {
                            // Microsoft Graph cannot preserve foreign From/Resent-* headers,
                            // so Bareed runs redirect as forward-as-attachment (partial fit).
                            d.gaps.push(gap("redirect_attachment", "", "", ""));
                        }
                    }
                    _ => d.gaps.push(gap("unavailable", k, "", &shown(v))),
                }
            }
            _ => {
                let value = if k.ends_with("Folder") {
                    v.as_str()
                        .and_then(|id| cx.folders.iter().find(|f| f.id == id))
                        .map(|f| f.name.clone())
                        .unwrap_or_default()
                } else {
                    shown(v)
                };
                d.gaps.push(gap("unavailable", k, "", &value));
            }
        }
    }
    let mut print = String::new();
    for part in ["conditions", "exceptions", "actions"] {
        canonical(&r[part], &mut print);
    }
    d.finish(name, enabled(r), rule_id(r).to_owned(), fnv(&print), cx)
}

// Gmail filters.

/// The addresses a Gmail From or To names, as conditions on `fields`: any
/// holding is the criterion holding. None when it names anything else (a
/// word of a name, a search operator), which Bareed rules can't match. A
/// word with a dot in it may be a domain or part of an address
/// ("alice.smith"), so only "@domain" is taken as a domain.
fn gmail_addresses(v: &str, fields: &[&str]) -> Option<Vec<Value>> {
    let t = v.trim();
    let braces = t.len() > 1 && t.starts_with('{') && t.ends_with('}');
    let parens = t.len() > 1 && t.starts_with('(') && t.ends_with(')');
    let inner = if braces || parens {
        &t[1..t.len() - 1]
    } else {
        t
    };
    let parts: Vec<&str> = if braces {
        inner.split_whitespace().collect()
    } else {
        inner
            .split(" OR ")
            .flat_map(|p| p.split(['|', ',']))
            .collect()
    };
    let mut out = vec![];
    for part in parts {
        let p = part.trim().trim_matches('"');
        if p.is_empty()
            || p.starts_with('-')
            || p.chars()
                .any(|c| c.is_whitespace() || "(){}\"*:<>".contains(c))
        {
            return None;
        }
        match p.split_once('@') {
            Some((local, domain)) if !domain.is_empty() && !domain.contains('@') => {
                for field in fields {
                    out.push(cond(
                        field,
                        // "@domain" is everyone at the domain.
                        match local {
                            "" => "ends with",
                            _ => "equals",
                        },
                        p,
                    ));
                }
            }
            _ => return None,
        }
    }
    (!out.is_empty()).then_some(out)
}
/// The words a Gmail Subject asks for: a quoted phrase as one, or every
/// word. None when it uses a search operator. Gmail matches them as whole
/// words, which Bareed rules can't.
fn gmail_words(v: &str) -> Option<Vec<String>> {
    let s = v.trim();
    let quoted = s.len() > 1 && s.starts_with('"') && s.ends_with('"');
    let p = if quoted { &s[1..s.len() - 1] } else { s };
    if p.trim().is_empty() || p.chars().any(|c| "\"(){}|*".contains(c)) {
        return None;
    }
    if quoted {
        return Some(vec![p.trim().to_owned()]);
    }
    let words: Vec<&str> = p.split_whitespace().collect();
    if words
        .iter()
        .any(|w| matches!(*w, "OR" | "AND" | "AROUND") || w.starts_with('-') || w.starts_with('+'))
    {
        return None;
    }
    Some(words.into_iter().map(str::to_owned).collect())
}
fn gmail(r: &Value, name: &str, cx: &Context) -> Copy {
    let mut d = Draft::default();
    let c = &r["criteria"];
    let senders: &[&str] = &["sender"];
    let recipients: &[&str] = &["to", "cc"];
    for (key, label, fields) in [("from", "From", senders), ("to", "To", recipients)] {
        let v = val(c, &format!("/{key}"));
        if v.trim().is_empty() {
            continue;
        }
        match gmail_addresses(&v, fields) {
            Some(found) => d.groups.push((found, gap("combine", "", label, v.trim()))),
            None => d.gaps.push(gap("unavailable", "", label, v.trim())),
        }
    }
    let subject = val(c, "/subject");
    if !subject.trim().is_empty() {
        match gmail_words(&subject) {
            Some(words) => {
                // Gmail matches whole words; "contains" also finds them
                // inside longer words, so the copy waits for a look.
                d.gaps.push(gap("words", "", "", subject.trim()));
                for word in words {
                    d.groups.push((
                        vec![cond("subject", "contains", &word)],
                        gap("combine", "", "Subject", &word),
                    ));
                }
            }
            None => d
                .gaps
                .push(gap("unavailable", "", "Subject", subject.trim())),
        }
    }
    for (key, label) in [("query", "Has the words"), ("negatedQuery", "Doesn't have")] {
        let v = val(c, &format!("/{key}"));
        if !v.trim().is_empty() {
            d.gaps.push(gap("unavailable", "", label, v.trim()));
        }
    }
    if c["hasAttachment"] == true {
        d.groups.push((
            vec![cond("attachments", "equals", "yes")],
            gap("combine", "", "Has attachment", ""),
        ));
    }
    if c["size"].is_number() {
        let size = format!("{} {}", val(c, "/sizeComparison"), c["size"]);
        d.gaps.push(gap("unavailable", "", "Size", size.trim()));
    }
    let ids = |key: &str| -> Vec<String> {
        r["action"][key]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect()
    };
    let add = ids("addLabelIds");
    let remove = ids("removeLabelIds");
    let has = |list: &[String], id: &str| list.iter().any(|x| x == id);
    // Trash and Spam are folders here; a label with Skip the Inbox is a
    // move to its folder, and a label alone is a category.
    let mut filed = false;
    if has(&add, "TRASH") {
        filed = true;
        match by_role(cx, "trash") {
            Some(f) => d.actions.push(move_to(cx, f)),
            None => d.gaps.push(gap("unavailable", "", "Delete it", "")),
        }
    } else if has(&add, "SPAM") {
        filed = true;
        match by_role(cx, "junk") {
            Some(f) => d.actions.push(move_to(cx, f)),
            None => d
                .gaps
                .push(gap("unavailable", "", "Apply the label", "SPAM")),
        }
    }
    let archive = has(&remove, "INBOX");
    for id in add.iter().filter(|id| id.starts_with("Label_")) {
        let Some(label) = cx.labels[id.as_str()]
            .as_str()
            .filter(|s| !s.trim().is_empty())
        else {
            d.gaps.push(gap("unavailable", "", "Apply the label", id));
            continue;
        };
        if archive && !filed {
            filed = true;
            match by_path(cx, label) {
                Some(f) => d.actions.push(move_to(cx, f)),
                None => d.gaps.push(gap("folder", "", "", label)),
            }
        } else {
            d.actions
                .push(json!({"type": "categorize", "value": label}));
        }
    }
    if archive && !filed {
        match by_role(cx, "archive").or_else(|| by_role(cx, "all").filter(|_| cx.imap)) {
            Some(f) => d.actions.push(move_to(cx, f)),
            None => d
                .gaps
                .push(gap("unavailable", "", "Skip the Inbox (Archive it)", "")),
        }
    }
    if has(&remove, "UNREAD") {
        d.actions.push(act("mark read"));
    }
    if has(&add, "STARRED") {
        d.actions.push(act("flag"));
    }
    for id in &add {
        if !id.starts_with("Label_") && !matches!(id.as_str(), "TRASH" | "SPAM" | "STARRED") {
            d.gaps.push(gap("unavailable", "", "Apply the label", id));
        }
    }
    for id in &remove {
        match id.as_str() {
            "INBOX" | "UNREAD" => {}
            "SPAM" => d
                .gaps
                .push(gap("unavailable", "", "Never send it to Spam", "")),
            _ => d.gaps.push(gap("unavailable", "", "Labels removed", id)),
        }
    }
    let forward = val(&r["action"], "/forward");
    if !forward.trim().is_empty() {
        match crate::junk::normalize_address(forward.trim()) {
            Some(addr) => {
                // Gmail's filter forward redirects the original message, while
                // Gmail's send path cannot preserve foreign From/Resent-*
                // headers, so Bareed runs redirect as forward-as-attachment
                // (partial fit).
                d.actions.push(json!({"type": "redirect", "value": addr}));
                d.gaps.push(gap("redirect_attachment", "", "", ""));
            }
            None => d
                .gaps
                .push(gap("unavailable", "", "Forward it to", forward.trim())),
        }
    }
    let mut print = String::new();
    canonical(c, &mut print);
    canonical(&r["action"], &mut print);
    // A Gmail filter is on for as long as it exists.
    d.finish(name, true, rule_id(r).to_owned(), fnv(&print), cx)
}

// Sieve scripts (IMAP servers and Proton).

/// A test's or command's arguments: its tags, and its strings and lists.
struct Operands {
    tags: Vec<String>,
    lists: Vec<Vec<String>>,
    comparator: String,
}
fn operands(ast: &Script, n: &Node) -> Operands {
    let mut out = Operands {
        tags: vec![],
        lists: vec![],
        comparator: String::new(),
    };
    let mut rest = n.operands.iter();
    while let Some(op) = rest.next() {
        let Some(tokens) = n.args.get(op.clone()) else {
            continue;
        };
        let raw: Vec<&str> = tokens.iter().map(|r| &ast.source[r.clone()]).collect();
        if raw.len() == 1 && raw[0].starts_with(':') {
            let tag = raw[0].to_ascii_lowercase();
            if tag == ":comparator" {
                out.comparator = rest
                    .next()
                    .and_then(|next| n.args.get(next.clone()))
                    .and_then(|tokens| tokens.first())
                    .map(|r| super::decode(&ast.source[r.clone()]).to_ascii_lowercase())
                    .unwrap_or_default();
            } else {
                out.tags.push(tag);
            }
        } else {
            out.lists
                .push(raw.iter().map(|s| super::decode(s)).collect());
        }
    }
    out
}
fn has_variable(o: &Operands) -> bool {
    o.lists.iter().flatten().any(|s| s.contains("${"))
}
/// A piece of a script as written, on one line.
fn snippet(ast: &Script, n: &Node) -> String {
    let text = ast.source[n.span.clone()]
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.chars().count() > 80 {
        format!("{}…", text.chars().take(80).collect::<String>())
    } else {
        text
    }
}
/// Whether Bareed rules look for `value` as the server does. They drop the
/// spaces around it, and fold the case of every letter where the server
/// (`ascii`) folds only that of ASCII letters: either would match more mail.
fn same_value(value: &str, ascii: bool) -> bool {
    !value.trim().is_empty()
        && value.trim().len() == value.len()
        && !(ascii
            && value.chars().any(|c| {
                !c.is_ascii()
                    && (c.is_lowercase()
                        || c.is_uppercase()
                        || c.to_lowercase().ne(std::iter::once(c))
                        || c.to_uppercase().ne(std::iter::once(c)))
            }))
}
/// Builds a local condition for a Sieve leaf, preserving RFC 4790
/// `i;ascii-casemap` semantics (`asciiCase: true`) whenever default Unicode /
/// SpecialCasing folding would broaden matching (e.g. `*STRASSE*` vs `Straße`,
/// `STRASSE` vs `Straße`, `invoice` vs `ﬁnvoice`, or address `*i*` vs `İ`).
fn sieve_cond(field: &str, op: &str, text: &str, ascii: bool) -> Value {
    let mut c = cond(field, op, text);
    if ascii {
        let same_as_default_fold = match field {
            "subject" | "body" => interchange::ascii_casemap_exact_for_unicode_fold(op, text),
            "sender" | "to" | "cc" => interchange::ascii_casemap_exact_for_address_fold(op, text),
            _ => true,
        };
        if !same_as_default_fold {
            c["asciiCase"] = json!(true);
        }
    }
    c
}
/// The conditions a Sieve test is in Bareed rules: any of them holding is
/// the test holding. None when Bareed rules can't make the same match. With
/// them, whether they find the very mail the test does: false when they
/// find less of it, which is safe for a condition and never for an
/// exception.
fn sieve_leaf(ast: &Script, n: &Node, vars: bool) -> Option<(Vec<Value>, bool)> {
    let o = operands(ast, n);
    let known = |t: &String| {
        matches!(
            t.as_str(),
            ":is" | ":contains" | ":matches" | ":all" | ":localpart" | ":domain" | ":text"
        )
    };
    // Bareed rules match without regard to case, as these comparators do.
    if !o.tags.iter().all(known)
        || !matches!(
            o.comparator.as_str(),
            "" | "i;ascii-casemap" | "i;unicode-casemap"
        )
    {
        return None;
    }
    if vars && has_variable(&o) {
        return None;
    }
    // The server's default comparator folds the case of ASCII letters
    // only, and Bareed rules that of every letter.
    let ascii = o.comparator != "i;unicode-casemap";
    let has = |t: &str| o.tags.iter().any(|x| x == t);
    let kind = [":contains", ":matches", ":is"]
        .into_iter()
        .find(|t| has(t))
        .unwrap_or(":is");
    let part = [":localpart", ":domain", ":all"]
        .into_iter()
        .find(|t| has(t))
        .unwrap_or(":all");
    let parted = has(":all") || has(":localpart") || has(":domain");
    let mut out = vec![];
    let mut exact = true;
    match n.key.as_str() {
        "header" | "address" => {
            let address = n.key == "address";
            if o.lists.len() != 2 || has(":text") || (!address && parted) {
                return None;
            }
            for name in &o.lists[0] {
                let field = match name.to_ascii_lowercase().as_str() {
                    "subject" if !address => "subject",
                    "from" => "sender",
                    "to" => "to",
                    "cc" => "cc",
                    _ => return None,
                };
                for value in &o.lists[1] {
                    if !same_value(value, ascii) {
                        return None;
                    }
                    // Bareed evaluates `sender` against the first address in
                    // `From:` only, whereas RFC 5228 `address ... "from"`
                    // matches any address in `From:`. Likewise `fold_address_raw`
                    // preserves `ß` and confusable characters rather than full
                    // Unicode case-folding. As a positive condition Bareed
                    // finds less mail (never broadens), so it stays importable;
                    // as an exception (`not`), branch exclusion (`elsif`), or
                    // halt exclusion (`stop;`) it would under-exclude mail and
                    // broaden the protected rule.
                    if field == "sender" || (!ascii && field != "subject") {
                        exact = false;
                    }
                    let (op, text) = if !address && field != "subject" {
                        // The header holds a name too; only "contains" finds
                        // the same mail in the address alone.
                        if kind != ":contains" {
                            return None;
                        }
                        // The server finds it in the name as well.
                        exact = false;
                        ("contains", value.clone())
                    } else {
                        match (part, kind) {
                            (":all", ":is") => ("equals", value.clone()),
                            (":all", ":contains") => ("contains", value.clone()),
                            // Bareed `glob` matches `?` against one Unicode
                            // scalar value (vs one octet in RFC 5228 §2.7.1)
                            // and matches all-`*` patterns against empty/absent
                            // `Subject`/`From` values where Sieve fails on
                            // absent headers. Reject both so fallback import
                            // never broadens moves.
                            (":all", ":matches")
                                if !value.contains('\\')
                                    && !value.contains('?')
                                    && !value.bytes().all(|b| b == b'*') =>
                            {
                                ("wildcard", value.clone())
                            }
                            (":domain", ":is") => ("ends with", format!("@{value}")),
                            (":localpart", ":is") => ("starts with", format!("{value}@")),
                            _ => return None,
                        }
                    };
                    out.push(sieve_cond(field, op, &text, ascii));
                }
            }
        }
        "body" => {
            if o.lists.len() != 1 || kind != ":contains" || parted {
                return None;
            }
            for value in &o.lists[0] {
                if !same_value(value, ascii) {
                    return None;
                }
                out.push(sieve_cond("body", "contains", value, ascii));
            }
        }
        _ => return None,
    }
    (!out.is_empty()).then_some((out, exact))
}
fn sieve_leaves(ast: &Script, ids: &[usize], vars: bool) -> Option<(Vec<Value>, bool)> {
    let mut out = vec![];
    let mut exact = true;
    for &id in ids {
        let (found, same) = sieve_leaf(ast, &ast.nodes[id], vars)?;
        out.extend(found);
        exact &= same;
    }
    (!out.is_empty()).then_some((out, exact))
}
/// One of the tests that must all hold.
fn sieve_part(ast: &Script, id: usize, vars: bool, d: &mut Draft) {
    let n = &ast.nodes[id];
    match n.key.as_str() {
        "allof" => {
            for &child in &n.children {
                sieve_part(ast, child, vars, d);
            }
        }
        "true" => {}
        "anyof" => match sieve_leaves(ast, &n.children, vars) {
            Some((found, exact)) => {
                d.inexact |= !exact;
                d.groups
                    .push((found, gap("combine", "", "", &snippet(ast, n))));
            }
            None => d.gaps.push(gap("unavailable", "", "", &snippet(ast, n))),
        },
        // "Not this" is an exception when Bareed rules can match "this".
        "not" => {
            let found = n.children.first().and_then(|&inner| {
                let m = &ast.nodes[inner];
                match m.key.as_str() {
                    "anyof" => sieve_leaves(ast, &m.children, vars),
                    "allof" if m.children.len() == 1 => sieve_leaves(ast, &m.children, vars),
                    _ => sieve_leaf(ast, m, vars),
                }
            });
            // An exception that finds less mail would let the rule run on
            // mail the server holds it back from.
            match found {
                Some((found, true)) => d.exceptions.extend(found),
                _ => d.gaps.push(gap("unavailable", "", "", &snippet(ast, n))),
            }
        }
        _ => match sieve_leaf(ast, n, vars) {
            Some((found, exact)) => {
                d.inexact |= !exact;
                d.groups
                    .push((found, gap("combine", "", "", &snippet(ast, n))));
            }
            None => d.gaps.push(gap("unavailable", "", "", &snippet(ast, n))),
        },
    }
}
/// The test of an `if` or `elsif`.
fn sieve_test(ast: &Script, id: usize, vars: bool, d: &mut Draft) {
    let n = &ast.nodes[id];
    match n.key.as_str() {
        "anyof" => {
            let mut all = vec![];
            for &child in &n.children {
                match sieve_leaf(ast, &ast.nodes[child], vars) {
                    Some((found, exact)) => {
                        d.inexact |= !exact;
                        all.extend(found);
                    }
                    None => {
                        d.gaps
                            .push(gap("unavailable", "", "", &snippet(ast, &ast.nodes[child])))
                    }
                }
            }
            if !all.is_empty() {
                d.any = true;
                d.groups.push((all, Value::Null));
            }
        }
        "not" => d.gaps.push(gap("unavailable", "", "", &snippet(ast, n))),
        _ => sieve_part(ast, id, vars, d),
    }
}
/// What an earlier branch matches, as the exceptions of a later one. None
/// when Bareed rules can't say "unless the earlier branch matched" for the
/// very mail it matches.
fn branch_exceptions(ast: &Script, id: usize, vars: bool) -> Option<Vec<Value>> {
    let n = &ast.nodes[id];
    let (found, exact) = match n.key.as_str() {
        "anyof" => sieve_leaves(ast, &n.children, vars)?,
        "allof" if n.children.len() == 1 => return branch_exceptions(ast, n.children[0], vars),
        "allof" | "not" | "true" | "false" => return None,
        _ => sieve_leaf(ast, n, vars)?,
    };
    exact.then_some(found)
}
/// An earlier part of a script that ends the script for the mail it
/// matches, so nothing after it runs on that mail.
struct Halt {
    root: usize,
    /// What it matches, when Bareed rules can say so exactly.
    when: Option<Vec<Value>>,
    /// Proton's leading block, which leaves spam alone.
    spam: bool,
}
fn ends_script(key: &str) -> bool {
    matches!(key, "stop" | "return")
}
/// `stop` or `return` anywhere in it.
fn may_end(ast: &Script, id: usize) -> bool {
    let n = &ast.nodes[id];
    ends_script(&n.key) || n.children.iter().any(|&child| may_end(ast, child))
}
/// True when `ids` contains any reachable `stop` or `return` command, skipping
/// provably dead `false` branches and `elsif`/`else` after a provably `true`
/// branch.
fn reachable_may_end_in(ast: &Script, ids: &[usize]) -> bool {
    let mut idx = 0;
    while idx < ids.len() {
        let id = ids[idx];
        let n = &ast.nodes[id];
        if ends_script(&n.key) {
            return true;
        }
        if n.key == "if" {
            let mut end = idx + 1;
            while end < ids.len()
                && matches!(ast.nodes[ids[end]].key.as_str(), "elsif" | "else")
            {
                end += 1;
            }
            let mut taken = false;
            for &bid in &ids[idx..end] {
                let bn = &ast.nodes[bid];
                match bn.key.as_str() {
                    "if" | "elsif" => {
                        let test = bn.children.first().copied();
                        if taken || test.is_some_and(|t| provably_false(ast, t)) {
                            continue;
                        }
                        if reachable_may_end_in(ast, bn.children.get(1..).unwrap_or(&[])) {
                            return true;
                        }
                        if test.is_some_and(|t| provably_true(ast, t)) {
                            taken = true;
                        }
                    }
                    "else" => {
                        if taken {
                            continue;
                        }
                        if reachable_may_end_in(ast, &bn.children) {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            idx = end;
            continue;
        }
        if n.key == "elsif" {
            if !n.children.first().is_some_and(|&t| provably_false(ast, t))
                && reachable_may_end_in(ast, n.children.get(1..).unwrap_or(&[]))
            {
                return true;
            }
        } else if reachable_may_end_in(ast, &n.children) {
            return true;
        }
        idx += 1;
    }
    false
}
/// The halt a block of a script is, if it may end the script.
fn halt(ast: &Script, root: usize, vars: bool, outlook: bool) -> Option<Halt> {
    let n = &ast.nodes[root];
    if n.key == "if" && spam_guard(ast, n) {
        return Some(Halt {
            root,
            when: None,
            spam: true,
        });
    }
    let body = match n.key.as_str() {
        "if" | "elsif" => n.children.get(1..).unwrap_or(&[]),
        "else" => n.children.as_slice(),
        _ => &[],
    };
    let ends = if outlook {
        reachable_may_end_in(ast, body)
    } else {
        may_end(ast, root)
    };
    if !ends {
        return None;
    }
    // Only a plain `if` that ends the script itself (or unconditionally halts
    // on every path of its body on Outlook) ends it for all the mail its test
    // matches, and no other.
    let direct = n
        .children
        .iter()
        .skip(1)
        .any(|&c| ends_script(&ast.nodes[c].key))
        || (outlook && unconditionally_halts_in(ast, body));
    let when = (n.key == "if" && direct)
        .then(|| n.children.first().copied())
        .flatten()
        .and_then(|test| branch_exceptions(ast, test, vars));
    Some(Halt {
        root,
        when,
        spam: false,
    })
}
fn sieve_commands(ast: &Script, ids: &[usize], vars: bool, cx: &Context, d: &mut Draft) {
    let mut kept_snippet: Option<String> = None;
    let mut branch_taken = false;
    let mut prior_reachable_in_chain = false;
    let mut chain_start: Option<usize> = None;
    for (pos, &id) in ids.iter().enumerate() {
        let n = &ast.nodes[id];
        let o = operands(ast, n);
        let plain = o.comparator.is_empty() && !(vars && has_variable(&o));
        if cx.outlook {
            match n.key.as_str() {
                "if" => {
                    branch_taken = false;
                    prior_reachable_in_chain = false;
                    chain_start = Some(pos);
                    let test = n.children.first().copied();
                    if test.is_some_and(|t| provably_false(ast, t)) {
                        continue;
                    }
                    if test.is_some_and(|t| provably_true(ast, t)) {
                        branch_taken = true;
                        let body = n.children.get(1..).unwrap_or(&[]);
                        if pure_stop_body(ast, body) {
                            d.stop = true;
                            break;
                        }
                    }
                    prior_reachable_in_chain = true;
                }
                "elsif" => {
                    let test = n.children.first().copied();
                    if branch_taken || test.is_some_and(|t| provably_false(ast, t)) {
                        continue;
                    }
                    if test.is_some_and(|t| provably_true(ast, t)) {
                        branch_taken = true;
                        let body = n.children.get(1..).unwrap_or(&[]);
                        if !prior_reachable_in_chain && pure_stop_body(ast, body) {
                            d.stop = true;
                            break;
                        }
                    }
                    prior_reachable_in_chain = true;
                }
                "else" => {
                    if branch_taken {
                        continue;
                    }
                    if !prior_reachable_in_chain && pure_stop_body(ast, &n.children) {
                        d.stop = true;
                        break;
                    }
                }
                _ => {
                    branch_taken = false;
                    prior_reachable_in_chain = false;
                    chain_start = None;
                }
            }
            if n.key != "fileinto" && reachable_fileinto_in(ast, &[id]) {
                d.gaps.push(gap("unavailable", "", "", &snippet(ast, n)));
                d.refused = true;
                continue;
            }
        }
        match n.key.as_str() {
            "keep" if o.tags.is_empty() && o.lists.is_empty() && n.children.is_empty() => {
                if cx.outlook {
                    if d.moved {
                        d.gaps.push(gap("unavailable", "", "", &snippet(ast, n)));
                        d.refused = true;
                    } else if kept_snippet.is_none() {
                        kept_snippet = Some(snippet(ast, n));
                    }
                }
            }
            "stop" if n.children.is_empty() => {
                d.stop = true;
                break;
            }
            "fileinto" if cx.outlook => {
                let simple_target =
                    plain && n.children.is_empty() && o.lists.len() == 1 && o.lists[0].len() == 1;
                let single_move = simple_target
                    && !d.moved
                    && kept_snippet.is_none()
                    && o.tags.iter().all(|t| t == ":create");
                if single_move {
                    d.moved = true;
                    let path = &o.lists[0][0];
                    match interchange::place_outlook_sieve(path, cx) {
                        interchange::Placed::Found(f) => d.actions.push(move_to(cx, f)),
                        interchange::Placed::Ambiguous => {
                            d.gaps.push(gap("folder_ambiguous", "", "", path));
                            d.refused = true;
                        }
                        interchange::Placed::Missing => {
                            d.gaps.push(gap("folder", "", "", path));
                            d.refused = true;
                        }
                    }
                } else {
                    if simple_target {
                        let path = &o.lists[0][0];
                        match interchange::place_outlook_sieve(path, cx) {
                            interchange::Placed::Ambiguous => {
                                d.gaps.push(gap("folder_ambiguous", "", "", path));
                            }
                            interchange::Placed::Missing => {
                                d.gaps.push(gap("folder", "", "", path));
                            }
                            interchange::Placed::Found(_) => {
                                let shown = kept_snippet
                                    .as_deref()
                                    .map(str::to_owned)
                                    .unwrap_or_else(|| snippet(ast, n));
                                d.gaps.push(gap("unavailable", "", "", &shown));
                            }
                        }
                    } else {
                        d.gaps.push(gap("unavailable", "", "", &snippet(ast, n)));
                    }
                    d.refused = true;
                }
            }
            "fileinto"
                if plain
                    && !d.moved
                    && o.tags.iter().all(|t| t == ":create")
                    && o.lists.len() == 1
                    && o.lists[0].len() == 1 =>
            {
                d.moved = true;
                let path = &o.lists[0][0];
                match by_path(cx, path) {
                    Some(f) => d.actions.push(move_to(cx, f)),
                    None => d.gaps.push(gap("folder", "", "", path)),
                }
            }
            "addflag" | "setflag" | "removeflag"
                if plain && o.tags.is_empty() && o.lists.len() == 1 =>
            {
                let on = n.key != "removeflag";
                for flag in o.lists[0].iter().flat_map(|s| s.split_whitespace()) {
                    match flag.to_ascii_lowercase().as_str() {
                        "\\seen" => {
                            d.actions
                                .push(act(if on { "mark read" } else { "mark unread" }))
                        }
                        "\\flagged" => d.actions.push(act(if on { "flag" } else { "unflag" })),
                        _ => d
                            .gaps
                            .push(gap("unavailable", "", "", &format!("{} {flag}", n.key))),
                    }
                }
            }
            "redirect"
                if plain
                    && o.tags.iter().all(|t| t == ":copy")
                    && o.lists.len() == 1
                    && o.lists[0].len() == 1 =>
            {
                let has_copy = o.tags.iter().any(|t| t == ":copy");
                match crate::junk::normalize_address(&o.lists[0][0]) {
                    Some(addr) => {
                        d.actions.push(json!({"type": "redirect", "value": addr}));
                        if !has_copy {
                            // Plain Sieve `redirect` (without `:copy`) cancels implicit keep;
                            // Bareed keeps the message in the inbox, so record a gap.
                            d.gaps.push(gap("redirect_no_keep", "", "", ""));
                        }
                    }
                    None => d.gaps.push(gap("unavailable", "", "", &snippet(ast, n))),
                }
            }
            _ => {
                if cx.outlook {
                    if let Some(found) = reachable_overlap_in(ast, &[id]) {
                        if d.moved {
                            d.refused = true;
                        } else if kept_snippet.is_none() {
                            kept_snippet = Some(found);
                        }
                    }
                }
                d.gaps.push(gap("unavailable", "", "", &snippet(ast, n)));
            }
        }
        if cx.outlook {
            let next_continues = ids
                .get(pos + 1)
                .is_some_and(|&next| matches!(ast.nodes[next].key.as_str(), "elsif" | "else"));
            if !next_continues {
                if let Some(start) = chain_start.take() {
                    if unconditionally_halts_in(ast, &ids[start..=pos]) {
                        d.stop = true;
                        break;
                    }
                }
            }
        }
    }
}
/// One `if`, `elsif` or `else` with the branches before it in its chain
/// and the earlier parts of the script that end it.
fn sieve_block(
    ast: &Script,
    id: usize,
    earlier: &[usize],
    halts: &[Halt],
    vars: bool,
    cx: &Context,
) -> Draft {
    let n = &ast.nodes[id];
    let mut d = Draft::default();
    if n.key == "else" {
        d.gaps.push(gap("branch", "", "", ""));
        return d;
    }
    let Some((&test, commands)) = n.children.split_first() else {
        return d;
    };
    sieve_test(ast, test, vars, &mut d);
    let mut kept = true;
    let mut spam = false;
    let mut unless: Vec<Value> = vec![];
    for &branch in earlier {
        if spam_guard(ast, &ast.nodes[branch]) {
            spam = true;
            continue;
        }
        match ast.nodes[branch]
            .children
            .first()
            .and_then(|&t| branch_exceptions(ast, t, vars))
        {
            Some(found) => unless.extend(found),
            None => kept = false,
        }
    }
    for h in halts.iter().filter(|h| !earlier.contains(&h.root)) {
        if h.spam {
            spam = true;
        } else if let Some(found) = &h.when {
            unless.extend(found.iter().cloned());
        } else {
            kept = false;
        }
    }
    for c in unless {
        if !d.exceptions.contains(&c) {
            d.exceptions.push(c);
        }
    }
    if !kept {
        d.gaps.push(gap("branch", "", "", ""));
    }
    if spam {
        d.gaps.push(gap("spam", "", "", ""));
    }
    sieve_commands(ast, commands, vars, cx, &mut d);
    d
}
/// Proton starts its scripts with a block that leaves spam alone.
fn spam_guard(ast: &Script, n: &Node) -> bool {
    fn only_spam(ast: &Script, id: usize) -> bool {
        let t = &ast.nodes[id];
        match t.key.as_str() {
            "allof" | "anyof" | "not" => {
                !t.children.is_empty() && t.children.iter().all(|&child| only_spam(ast, child))
            }
            "environment" | "spamtest" => true,
            _ => false,
        }
    }
    let Some((&test, commands)) = n.children.split_first() else {
        return false;
    };
    only_spam(ast, test) && commands.len() == 1 && ast.nodes[commands[0]].key == "return"
}
/// The variable Bareed's own editor writes a literal `$` with.
fn dollar_helper(ast: &Script, n: &Node) -> bool {
    let args = ast.args(n);
    n.key == "set" && args.len() == 2 && args[1] == "$" && args[0].starts_with("bareed_dollar")
}
/// The command `key` anywhere in it.
fn has(ast: &Script, id: usize, key: &str) -> bool {
    let n = &ast.nodes[id];
    n.key == key || n.children.iter().any(|&child| has(ast, child, key))
}
fn provably_false(ast: &Script, id: usize) -> bool {
    let n = &ast.nodes[id];
    match n.key.as_str() {
        "false" => true,
        "not" => n.children.first().is_some_and(|&c| provably_true(ast, c)),
        "allof" => n.children.iter().any(|&c| provably_false(ast, c)),
        "anyof" => n.children.iter().all(|&c| provably_false(ast, c)),
        _ => false,
    }
}
fn provably_true(ast: &Script, id: usize) -> bool {
    let n = &ast.nodes[id];
    match n.key.as_str() {
        "true" => true,
        "not" => n.children.first().is_some_and(|&c| provably_false(ast, c)),
        "allof" => n.children.iter().all(|&c| provably_true(ast, c)),
        "anyof" => n.children.iter().any(|&c| provably_true(ast, c)),
        _ => false,
    }
}
fn same_sieve_test(ast: &Script, a: usize, b: usize) -> bool {
    let (na, nb) = (&ast.nodes[a], &ast.nodes[b]);
    if na.key != nb.key || na.children.len() != nb.children.len() {
        return false;
    }
    let (oa, ob) = (operands(ast, na), operands(ast, nb));
    oa.comparator == ob.comparator
        && oa.tags == ob.tags
        && oa.lists == ob.lists
        && na
            .children
            .iter()
            .zip(&nb.children)
            .all(|(&ca, &cb)| same_sieve_test(ast, ca, cb))
}
/// Exact Unicode case-folded literal values tested by
/// `header :is "subject" [...]` (or default `:is`), matching both Sieve
/// `i;unicode-casemap` and Bareed runtime (`Cond::new`/`Cond::hit`) folding so
/// pairs like `"Straße"` and `"STRASSE"` are never misclassified as disjoint.
/// Because RFC 5322 messages have at most one unstructured `Subject` header,
/// two such tests with disjoint folded value sets cannot both match.
fn single_subject_is_values(ast: &Script, id: usize, vars: bool) -> Option<Vec<String>> {
    let n = &ast.nodes[id];
    if n.key != "header" {
        return None;
    }
    let o = operands(ast, n);
    if vars && has_variable(&o) {
        return None;
    }
    if !matches!(
        o.comparator.as_str(),
        "" | "i;octet" | "i;ascii-casemap" | "i;unicode-casemap"
    ) {
        return None;
    }
    if !o.tags.iter().all(|t| t == ":is") {
        return None;
    }
    if o.lists.len() != 2
        || o.lists[0].len() != 1
        || !o.lists[0][0].eq_ignore_ascii_case("subject")
        || o.lists[1].is_empty()
    {
        return None;
    }
    let mut folded = Vec::with_capacity(o.lists[1].len());
    for s in &o.lists[1] {
        let f: String = s.trim().case_fold().collect();
        if f.is_empty() {
            return None;
        }
        folded.push(f);
    }
    Some(folded)
}
/// Conservative proof that no message can satisfy both Sieve tests `a` and `b`.
fn provably_disjoint(ast: &Script, a: usize, b: usize, vars: bool) -> bool {
    if provably_false(ast, a) || provably_false(ast, b) {
        return true;
    }
    let (na, nb) = (&ast.nodes[a], &ast.nodes[b]);
    if na.key == "allof" {
        return na
            .children
            .iter()
            .any(|&ca| provably_disjoint(ast, ca, b, vars));
    }
    if nb.key == "allof" {
        return nb
            .children
            .iter()
            .any(|&cb| provably_disjoint(ast, a, cb, vars));
    }
    if na.key == "anyof" {
        return !na.children.is_empty()
            && na
                .children
                .iter()
                .all(|&ca| provably_disjoint(ast, ca, b, vars));
    }
    if nb.key == "anyof" {
        return !nb.children.is_empty()
            && nb
                .children
                .iter()
                .all(|&cb| provably_disjoint(ast, a, cb, vars));
    }
    if na.key == "not" && na.children.len() == 1 && same_sieve_test(ast, na.children[0], b) {
        return true;
    }
    if nb.key == "not" && nb.children.len() == 1 && same_sieve_test(ast, a, nb.children[0]) {
        return true;
    }
    if let (Some(va), Some(vb)) = (
        single_subject_is_values(ast, a, vars),
        single_subject_is_values(ast, b, vars),
    ) {
        if va.iter().all(|x| !vb.contains(x)) {
            return true;
        }
    }
    false
}
/// True when executing `ids` always terminates the script (`stop`/`return`)
/// on every path (direct `stop;`, `if true { stop; }`, or an `if`/`elsif`/`else`
/// chain where every reachable path halts).
fn unconditionally_halts_in(ast: &Script, ids: &[usize]) -> bool {
    let mut idx = 0;
    while idx < ids.len() {
        let n = &ast.nodes[ids[idx]];
        if ends_script(&n.key) && n.children.is_empty() {
            return true;
        }
        if n.key == "if" {
            let mut end = idx + 1;
            while end < ids.len()
                && matches!(ast.nodes[ids[end]].key.as_str(), "elsif" | "else")
            {
                end += 1;
            }
            let mut taken = false;
            let mut all_reachable_halt = true;
            let mut has_else = false;
            for &bid in &ids[idx..end] {
                let bn = &ast.nodes[bid];
                match bn.key.as_str() {
                    "if" | "elsif" => {
                        let test = bn.children.first().copied();
                        if taken || test.is_some_and(|t| provably_false(ast, t)) {
                            continue;
                        }
                        let body = bn.children.get(1..).unwrap_or(&[]);
                        if !unconditionally_halts_in(ast, body) {
                            all_reachable_halt = false;
                        }
                        if test.is_some_and(|t| provably_true(ast, t)) {
                            taken = true;
                        }
                    }
                    "else" => {
                        if taken {
                            continue;
                        }
                        has_else = true;
                        if !unconditionally_halts_in(ast, &bn.children) {
                            all_reachable_halt = false;
                        }
                    }
                    _ => {}
                }
            }
            if (taken || has_else) && all_reachable_halt {
                return true;
            }
            idx = end;
            continue;
        }
        idx += 1;
    }
    false
}
/// True when `id` (or a nested test inside it) is Bareed's RFC 5231
/// single-address `From:` guard (`address :count "eq" :comparator
/// "i;ascii-numeric" "from" "1"`).
fn has_single_from_guard(ast: &Script, id: usize) -> bool {
    let n = &ast.nodes[id];
    if n.key == "address" {
        let o = operands(ast, n);
        if o.tags.iter().any(|t| t == ":count")
            && o.comparator == "i;ascii-numeric"
            && o.lists.len() == 3
            && o.lists[0].len() == 1
            && o.lists[0][0].eq_ignore_ascii_case("eq")
            && o.lists[1].len() == 1
            && o.lists[1][0].eq_ignore_ascii_case("from")
            && o.lists[2].len() == 1
            && o.lists[2][0] == "1"
        {
            return true;
        }
    }
    n.children.iter().any(|&c| has_single_from_guard(ast, c))
}

/// True when `root` is Bareed's trailing pure-stop `elsif <upper> { stop; }`
/// guard paired with an earlier `if` carrying `has_single_from_guard`. It still
/// records its halt in `halts`, without emitting a phantom empty rule draft.
fn sender_count_stop_guard(ast: &Script, root: usize, chain: &[usize]) -> bool {
    let n = &ast.nodes[root];
    n.key == "elsif"
        && pure_stop_body(ast, n.children.get(1..).unwrap_or(&[]))
        && (chain.first().is_some_and(|&head| {
            ast.nodes[head]
                .children
                .first()
                .is_some_and(|&test_id| has_single_from_guard(ast, test_id))
        }) || n
            .children
            .first()
            .is_some_and(|&test_id| has_single_from_guard(ast, test_id)))
}

/// True when `ids` consists solely of a direct `stop`/`return` (after skipping
/// any provably dead `if false` guards), with no other reachable actions.
fn pure_stop_body(ast: &Script, ids: &[usize]) -> bool {
    for &id in ids {
        let n = &ast.nodes[id];
        if ends_script(&n.key) && n.children.is_empty() {
            return true;
        }
        match n.key.as_str() {
            "if" | "elsif" => {
                let test = n.children.first().copied();
                if test.is_some_and(|t| provably_false(ast, t)) {
                    continue;
                }
                if test.is_some_and(|t| provably_true(ast, t)) {
                    return pure_stop_body(ast, n.children.get(1..).unwrap_or(&[]));
                }
                return false;
            }
            "else" => return pure_stop_body(ast, &n.children),
            _ => return false,
        }
    }
    false
}
/// True when `ids` contains any reachable `fileinto` command (skipping provably
/// dead `false` branches, `elsif`/`else` after `true`, and statements after an
/// unconditional halt).
fn reachable_fileinto_in(ast: &Script, ids: &[usize]) -> bool {
    let mut idx = 0;
    while idx < ids.len() {
        let id = ids[idx];
        let n = &ast.nodes[id];
        if ends_script(&n.key) && n.children.is_empty() {
            break;
        }
        if n.key == "if" {
            let mut end = idx + 1;
            while end < ids.len()
                && matches!(ast.nodes[ids[end]].key.as_str(), "elsif" | "else")
            {
                end += 1;
            }
            let mut taken = false;
            for &bid in &ids[idx..end] {
                let bn = &ast.nodes[bid];
                match bn.key.as_str() {
                    "if" | "elsif" => {
                        let test = bn.children.first().copied();
                        if taken || test.is_some_and(|t| provably_false(ast, t)) {
                            continue;
                        }
                        if reachable_fileinto_in(ast, bn.children.get(1..).unwrap_or(&[])) {
                            return true;
                        }
                        if test.is_some_and(|t| provably_true(ast, t)) {
                            taken = true;
                        }
                    }
                    "else" => {
                        if taken {
                            continue;
                        }
                        if reachable_fileinto_in(ast, &bn.children) {
                            return true;
                        }
                    }
                    _ => {}
                }
            }
            if unconditionally_halts_in(ast, &ids[idx..end]) {
                break;
            }
            idx = end;
            continue;
        }
        match n.key.as_str() {
            "fileinto" => return true,
            "elsif" => {
                if !n.children.first().is_some_and(|&t| provably_false(ast, t))
                    && reachable_fileinto_in(ast, n.children.get(1..).unwrap_or(&[]))
                {
                    return true;
                }
            }
            _ => {
                if reachable_fileinto_in(ast, &n.children) {
                    return true;
                }
            }
        }
        idx += 1;
    }
    false
}
/// First reachable delivery command (`keep`, `fileinto`, `fileinto :copy`,
/// nested `fileinto`) inside `ids`, skipping provably unreachable `false`
/// branches, `elsif`/`else` after a provably `true` branch, and commands after
/// any unconditional halt.
fn reachable_overlap_in(ast: &Script, ids: &[usize]) -> Option<String> {
    let mut idx = 0;
    while idx < ids.len() {
        let id = ids[idx];
        let n = &ast.nodes[id];
        if ends_script(&n.key) && n.children.is_empty() {
            break;
        }
        if n.key == "if" {
            let mut end = idx + 1;
            while end < ids.len()
                && matches!(ast.nodes[ids[end]].key.as_str(), "elsif" | "else")
            {
                end += 1;
            }
            let mut taken = false;
            for &bid in &ids[idx..end] {
                let bn = &ast.nodes[bid];
                match bn.key.as_str() {
                    "if" | "elsif" => {
                        let test = bn.children.first().copied();
                        if taken || test.is_some_and(|t| provably_false(ast, t)) {
                            continue;
                        }
                        if let Some(found) =
                            reachable_overlap_in(ast, bn.children.get(1..).unwrap_or(&[]))
                        {
                            return Some(found);
                        }
                        if test.is_some_and(|t| provably_true(ast, t)) {
                            taken = true;
                        }
                    }
                    "else" => {
                        if taken {
                            continue;
                        }
                        if let Some(found) = reachable_overlap_in(ast, &bn.children) {
                            return Some(found);
                        }
                    }
                    _ => {}
                }
            }
            if unconditionally_halts_in(ast, &ids[idx..end]) {
                break;
            }
            idx = end;
            continue;
        }
        match n.key.as_str() {
            "elsif" => {
                if !n.children.first().is_some_and(|&t| provably_false(ast, t)) {
                    if let Some(found) =
                        reachable_overlap_in(ast, n.children.get(1..).unwrap_or(&[]))
                    {
                        return Some(found);
                    }
                }
            }
            "keep" | "fileinto" => return Some(snippet(ast, n)),
            _ => {
                if let Some(found) = reachable_overlap_in(ast, &n.children) {
                    return Some(found);
                }
            }
        }
        idx += 1;
    }
    None
}
/// What a Proton filter stops the filters after it for (see `stopper`).
/// Each filter is its own script, run as an included one: `return` ends
/// the filter, and `stop` ends filtering.
fn proton_stop(r: &Value) -> Option<Stops> {
    let source = r["Sieve"].as_str()?;
    let Ok(ast) = Script::parse(source) else {
        // It can't be read: it may stop them for any mail.
        return Some(Stops {
            when: None,
            all: true,
        });
    };
    let vars = ast
        .required()
        .iter()
        .any(|s| s.eq_ignore_ascii_case("variables"));
    let mut found = vec![];
    let (mut any, mut sure) = (false, true);
    // A `return` ends the filter and lets the filters after it run: where
    // one may come before a `stop`, the filter stops them for less mail
    // than the test of that `stop` matches.
    let (mut returned, mut all) = (false, true);
    for &root in &ast.roots {
        let n = &ast.nodes[root];
        match n.key.as_str() {
            // For every message that gets this far.
            "stop" => {
                any = true;
                sure = false;
                break;
            }
            "return" => break,
            _ if has(&ast, root, "stop") => {
                any = true;
                if returned || has(&ast, root, "return") {
                    all = false;
                }
                // Only a plain `if` that stops by itself stops for all the
                // mail its test matches, and no other.
                let direct = n.key == "if"
                    && n.children
                        .iter()
                        .skip(1)
                        .any(|&c| ast.nodes[c].key == "stop");
                match direct
                    .then(|| n.children.first().copied())
                    .flatten()
                    .and_then(|test| branch_exceptions(&ast, test, vars))
                {
                    Some(when) => found.extend(when),
                    None => sure = false,
                }
            }
            _ => {}
        }
        returned = returned || has(&ast, root, "return");
    }
    any.then(|| Stops {
        when: sure.then_some(found),
        all,
    })
}
fn sieve(r: &Value, name: &str, cx: &Context) -> Vec<Copy> {
    let id = rule_id(r);
    let source = r["script"]
        .as_str()
        .or_else(|| r["Sieve"].as_str())
        .unwrap_or("");
    let on = enabled(r);
    let Ok(ast) = Script::parse(source) else {
        let mut d = Draft::default();
        d.gaps.push(gap("unread", "", "", ""));
        return vec![d.finish(name, false, id.to_owned(), fnv(source), cx)];
    };
    let vars = ast
        .required()
        .iter()
        .any(|s| s.eq_ignore_ascii_case("variables"));
    // Partition reachable top-level statements (before any top-level
    // `stop`/`return` or, on Outlook, any unconditionally halting chain such as
    // `if true { stop; }`) into mutually exclusive control-flow groups and note
    // whether each branch is provably unreachable (`false` / after `true`).
    let mut grouped_roots: Vec<(usize, usize, bool)> = vec![];
    let mut group_id = 0usize;
    let mut idx = 0usize;
    while idx < ast.roots.len() {
        let root = ast.roots[idx];
        let n = &ast.nodes[root];
        if matches!(n.key.as_str(), "stop" | "return") && n.children.is_empty() {
            break;
        }
        if n.key == "if" {
            group_id += 1;
            let mut end = idx + 1;
            while end < ast.roots.len()
                && matches!(ast.nodes[ast.roots[end]].key.as_str(), "elsif" | "else")
            {
                end += 1;
            }
            let mut taken = false;
            for &bid in &ast.roots[idx..end] {
                let bn = &ast.nodes[bid];
                let reachable = match bn.key.as_str() {
                    "if" | "elsif" => {
                        let test = bn.children.first().copied();
                        let dead = taken || test.is_some_and(|t| provably_false(&ast, t));
                        if !dead && test.is_some_and(|t| provably_true(&ast, t)) {
                            taken = true;
                        }
                        !dead
                    }
                    "else" => !taken,
                    _ => true,
                };
                grouped_roots.push((bid, group_id, reachable));
            }
            if cx.outlook && unconditionally_halts_in(&ast, &ast.roots[idx..end]) {
                break;
            }
            idx = end;
            continue;
        }
        group_id += 1;
        grouped_roots.push((root, group_id, true));
        idx += 1;
    }
    let root_delivery = |root: usize, reachable: bool| -> Option<String> {
        if !reachable {
            return None;
        }
        let n = &ast.nodes[root];
        match n.key.as_str() {
            "if" | "elsif" => reachable_overlap_in(&ast, n.children.get(1..).unwrap_or(&[])),
            "else" => reachable_overlap_in(&ast, &n.children),
            _ => reachable_overlap_in(&ast, &[root]),
        }
    };
    let roots_disjoint = |r1: usize, r2: usize| -> bool {
        let test_of = |r: usize| {
            let n = &ast.nodes[r];
            matches!(n.key.as_str(), "if" | "elsif")
                .then(|| n.children.first().copied())
                .flatten()
        };
        test_of(r1)
            .zip(test_of(r2))
            .is_some_and(|(t1, t2)| provably_disjoint(&ast, t1, t2, vars))
    };
    // Each draft with the text its fingerprint is taken from, its group, and its root node.
    let mut drafts: Vec<(Draft, String, usize, usize)> = vec![];
    let mut chain: Vec<usize> = vec![];
    let mut halts: Vec<Halt> = vec![];
    let mut loose = false;
    let mut prior_deliveries: Vec<(usize, String)> = vec![];
    let mut pending_group_deliveries: Vec<(usize, String)> = vec![];
    let mut last_group = 0usize;
    for &(root, grp, reachable) in &grouped_roots {
        if grp != last_group {
            prior_deliveries.append(&mut pending_group_deliveries);
            chain.clear();
            last_group = grp;
        }
        let n = &ast.nodes[root];
        let text = &ast.source[n.span.clone()];
        match n.key.as_str() {
            "require" => {}
            "keep" => {
                if cx.outlook {
                    pending_group_deliveries.push((root, snippet(&ast, n)));
                }
            }
            "set" if dollar_helper(&ast, n) => {}
            // Nothing after it runs.
            "stop" | "return" if n.children.is_empty() => break,
            "if" | "elsif" | "else" => {
                loose = false;
                if cx.outlook && !reachable {
                    // Provably dead branch (`if false`, or `elsif`/`else` after
                    // `if true`): neither produces a rule nor records a halt.
                    continue;
                }
                if cx.outlook
                    && chain.is_empty()
                    && match n.key.as_str() {
                        "if" | "elsif" => {
                            n.children.first().is_some_and(|&t| provably_true(&ast, t))
                                && pure_stop_body(&ast, n.children.get(1..).unwrap_or(&[]))
                        }
                        "else" => pure_stop_body(&ast, &n.children),
                        _ => false,
                    }
                {
                    // Pure unconditional stop (`if true { stop; }`, or
                    // `if false { ... } elsif true/else { stop; }` with no
                    // earlier reachable branch in this chain) acts like
                    // top-level `stop;` without emitting a spurious draft.
                    continue;
                }
                // What the block does depends on the parts before it that
                // keep mail from it: a change to them changes it.
                let mut print = String::new();
                for h in halts.iter().filter(|h| !chain.contains(&h.root)) {
                    print.push_str(&ast.source[ast.nodes[h.root].span.clone()]);
                    print.push('\n');
                }
                for &branch in &chain {
                    print.push_str(&ast.source[ast.nodes[branch].span.clone()]);
                    print.push('\n');
                }
                print.push_str(text);
                let branch_halt = halt(&ast, root, vars, cx.outlook);
                if !(n.key == "if" && spam_guard(&ast, n))
                    && !sender_count_stop_guard(&ast, root, &chain)
                {
                    let mut d = sieve_block(&ast, root, &chain, &halts, vars, cx);
                    if cx.outlook && d.moved {
                        if let Some((_, snip)) = prior_deliveries
                            .iter()
                            .find(|(r_prev, _)| !roots_disjoint(*r_prev, root))
                        {
                            let g = gap("unavailable", "", "", snip);
                            if !d.gaps.contains(&g) {
                                d.gaps.push(g);
                            }
                            d.refused = true;
                        }
                    }
                    drafts.push((d, print, grp, root));
                }
                if cx.outlook {
                    if let Some(snip) = root_delivery(root, reachable) {
                        let exact_stop = branch_halt
                            .as_ref()
                            .is_some_and(|h| h.spam || h.when.is_some());
                        if !exact_stop {
                            pending_group_deliveries.push((root, snip));
                        }
                    }
                }
                chain.push(root);
                halts.extend(branch_halt);
            }
            // A command outside any `if` runs on every message.
            _ => {
                chain.clear();
                if cx.outlook {
                    if let Some(snip) = root_delivery(root, reachable) {
                        pending_group_deliveries.push((root, snip));
                    }
                }
                if !loose {
                    loose = true;
                    let mut d = Draft::default();
                    d.gaps.push(gap("always", "", "", ""));
                    drafts.push((d, text.to_owned(), grp, root));
                }
            }
        }
    }
    if cx.outlook {
        for (d, _, grp, root) in &mut drafts {
            if d.moved && !d.stop {
                if let Some(snip) = grouped_roots
                    .iter()
                    .filter(|&&(r_next, r_grp, _)| r_grp > *grp && !roots_disjoint(*root, r_next))
                    .find_map(|&(r, _, r_ok)| root_delivery(r, r_ok))
                {
                    let g = gap("unavailable", "", "", &snip);
                    if !d.gaps.contains(&g) {
                        d.gaps.push(g);
                    }
                    d.refused = true;
                }
            }
        }
    }
    if drafts.is_empty() {
        let mut d = Draft::default();
        d.gaps.push(gap("nothing", "", "", ""));
        return vec![d.finish(name, false, id.to_owned(), fnv(source), cx)];
    }
    let several = drafts.len() > 1;
    drafts
        .into_iter()
        .enumerate()
        .map(|(i, (d, text, _, _))| {
            if several {
                // Every block is a copy of the one script: they are told
                // apart by what they say, so a block that moves stays itself.
                d.finish(
                    &format!("{name} ({})", i + 1),
                    on,
                    id.to_owned(),
                    fnv(&text),
                    cx,
                )
            } else {
                d.finish(name, on, id.to_owned(), fnv(&text), cx)
            }
        })
        .collect()
}

#[cfg(test)]
pub(crate) mod tests;
