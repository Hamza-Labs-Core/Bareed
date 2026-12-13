//! Junk email: each account's Junk Email folder, and its blocked and safe
//! senders. The lists are Bareed's own, kept encrypted per account like the
//! signature. Mail from a blocked sender that sync brings into the inbox is
//! moved to Junk, and the move goes to the server through the change queue;
//! mail from a safe sender is never moved to Junk by Bareed, by the lists or
//! by a rule.
//!
//! Microsoft Graph reports a message as junk or not junk (`reportMessage`),
//! but has no API for Outlook's own blocked and safe senders lists, so those
//! are managed in Outlook on the web.
use crate::store::val;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

/// The folder role Bareed gives an account's Junk Email folder.
pub const ROLE: &str = "junk";
/// The most addresses one list keeps.
pub const MAX_ENTRIES: usize = 5000;
/// Shown with the lists of a Microsoft account.
pub const MICROSOFT_NOTE: &str = "Bareed moves mail from blocked senders to Junk Email after each sync, and never moves mail from safe senders there. Outlook's own blocked and safe senders lists aren't available to apps; manage them in Outlook on the web under Settings > Mail > Junk email.";
/// Shown with the lists of any other account.
pub const NOTE: &str = "Bareed moves mail from blocked senders to Junk after each sync, and never moves mail from safe senders there. Separate addresses with commas. An entry like @example.com covers a whole domain.";

/// An account's blocked and safe senders: addresses, or domains written
/// `@example.com`, lower case.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct Senders {
    #[serde(default)]
    pub blocked: Vec<String>,
    #[serde(default)]
    pub safe: Vec<String>,
}

/// One list entry as Bareed keeps it, or None for text that is neither an
/// address nor a domain.
fn entry(raw: &str) -> Option<String> {
    let e = raw.trim().trim_matches(['<', '>', '"', '\'']).trim().to_lowercase();
    let e = e.strip_prefix("mailto:").unwrap_or(&e).to_owned();
    if e.is_empty() || e.len() > 320 || e.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return None;
    }
    match e.rsplit_once('@') {
        // "@example.com": the whole domain.
        Some(("", _)) | None => {
            let domain = domain_of(&e);
            (domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')).then(|| format!("@{domain}"))
        }
        Some((local, domain)) => (!local.is_empty() && domain.contains('.') && !domain.ends_with('.')).then_some(e),
    }
}
fn domain_of(e: &str) -> &str {
    e.trim_start_matches('@')
}
/// Whether list entry `e` covers `address` (lower case): the same address,
/// or an address in the domain or one of its subdomains.
fn covers(e: &str, address: &str) -> bool {
    match e.strip_prefix('@') {
        Some(domain) => address
            .rsplit_once('@')
            .is_some_and(|(_, d)| d == domain || d.ends_with(&format!(".{domain}"))),
        None => e == address,
    }
}
impl Senders {
    /// The entries in `text`, separated by commas, semicolons, spaces or
    /// lines; duplicates and text that is no address are left out.
    pub fn parse(text: &str) -> Vec<String> {
        let mut out: Vec<String> = vec![];
        for e in text.split([',', ';', '\n', '\r', ' ', '\t']).filter_map(entry) {
            if !out.contains(&e) && out.len() < MAX_ENTRIES {
                out.push(e);
            }
        }
        out
    }
    /// The lists from the settings form. An entry in both stays safe only.
    pub fn from_text(blocked: &str, safe: &str) -> Self {
        let safe = Self::parse(safe);
        let blocked = Self::parse(blocked).into_iter().filter(|e| !safe.contains(e)).collect();
        Self { blocked, safe }
    }
    pub fn is_safe(&self, address: &str) -> bool {
        let a = address.trim().to_lowercase();
        !a.is_empty() && self.safe.iter().any(|e| covers(e, &a))
    }
    /// Blocked and not safe: a safe entry always wins.
    pub fn is_blocked(&self, address: &str) -> bool {
        let a = address.trim().to_lowercase();
        !a.is_empty() && !self.is_safe(&a) && self.blocked.iter().any(|e| covers(e, &a))
    }
    /// Blocks one address: it leaves the safe senders, and any safe domain
    /// entry that would still cover it.
    pub fn block(&mut self, address: &str) -> Result<(), &'static str> {
        let e = entry(address).filter(|e| !e.starts_with('@')).ok_or(NO_ADDRESS)?;
        self.safe.retain(|s| !covers(s, &e));
        if !self.blocked.contains(&e) && self.blocked.len() < MAX_ENTRIES {
            self.blocked.push(e);
        }
        Ok(())
    }
    /// Trusts one address: it joins the safe senders and leaves the blocked.
    pub fn trust(&mut self, address: &str) -> Result<(), &'static str> {
        let e = entry(address).filter(|e| !e.starts_with('@')).ok_or(NO_ADDRESS)?;
        self.blocked.retain(|b| b != &e);
        if !self.safe.contains(&e) && self.safe.len() < MAX_ENTRIES {
            self.safe.push(e);
        }
        Ok(())
    }
}
pub const NO_ADDRESS: &str = "This message has no sender address Bareed can block or trust.";

/// A message's sender address, lower case.
pub fn sender(msg: &Value) -> String {
    val(msg, "/from/emailAddress/address").trim().to_lowercase()
}
/// The move that puts a message in Junk. `create` lets an IMAP server that
/// has no Junk folder yet get one; `report` tells Microsoft (see
/// `provider::graph`), for the user's own Junk and Not junk only.
pub fn move_to(folder: &str, report: Option<&str>) -> Value {
    let mut action = json!({"type":"move","value":folder,"create":true});
    if let Some(report) = report {
        action["report"] = json!(report);
    }
    action
}
/// What happens to a message sync just brought into the inbox, given the
/// actions the rules chose: a safe sender's mail is never moved to Junk, and
/// a blocked sender's goes there last, whatever the rules did before.
pub fn filter(mut actions: Vec<Value>, msg: &Value, senders: &Senders, junk: Option<&str>) -> Vec<Value> {
    let Some(junk) = junk.filter(|j| !j.is_empty()) else {
        return actions;
    };
    if !spare_safe(&mut actions, msg, senders, junk) && senders.is_blocked(&sender(msg)) {
        actions.push(move_to(junk, None));
    }
    actions
}
/// Drops the moves to Junk folder `junk` from a safe sender's actions;
/// returns whether the sender is safe.
pub fn spare_safe(actions: &mut Vec<Value>, msg: &Value, senders: &Senders, junk: &str) -> bool {
    let safe = senders.is_safe(&sender(msg));
    if safe {
        actions.retain(|a| !(a["type"] == "move" && a["value"] == junk));
    }
    safe
}

/// The folder Bareed treats as Junk when a provider lists none: Graph's
/// well-known name, which Graph accepts wherever a folder ID goes, or a
/// "Junk" folder an IMAP server gets when mail is first moved there.
pub fn ensure_folder(provider: &str, folders: &mut Value) {
    let Some(list) = folders.as_array_mut() else { return };
    if list.iter().any(|f| f["role"] == ROLE) {
        return;
    }
    let (id, name) = if provider == "outlook" { ("junkemail", "Junk Email") } else { ("Junk", "Junk") };
    // A folder of that name the provider listed is the one, whatever its role was.
    if let Some(f) = list.iter_mut().find(|f| val(f, "/role").is_empty() && val(f, "/name").eq_ignore_ascii_case(name)) {
        f["role"] = json!(ROLE);
        return;
    }
    list.push(json!({"id":id,"name":name,"role":ROLE}));
}
/// Whether an IMAP folder's name (its last level) is a usual junk folder name.
pub fn junk_name(name: &str, delimiter: &str) -> bool {
    let last = match delimiter {
        "" => name,
        d => name.rsplit(d).next().unwrap_or(name),
    };
    matches!(
        last.to_lowercase().as_str(),
        "junk" | "spam" | "junk email" | "junk e-mail" | "junk mail" | "bulk mail"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn from(address: &str) -> Value {
        json!({"from":{"emailAddress":{"name":"X","address":address}}})
    }

    #[test]
    fn lists_keep_addresses_and_domains_once_in_lower_case() {
        assert_eq!(
            Senders::parse("Bad@Spam.test, <bad@spam.test>; @Ads.Example.com\nexample.org not-an-address a@b @x"),
            ["bad@spam.test", "@ads.example.com", "@example.org"]
        );
        let s = Senders::from_text("a@x.test, b@x.test", "b@x.test");
        assert_eq!(s.blocked, ["a@x.test"]);
        assert_eq!(s.safe, ["b@x.test"]);
    }

    #[test]
    fn safe_senders_win_over_blocked_ones() {
        let s = Senders { blocked: vec!["@spam.test".into(), "me@x.test".into()], safe: vec!["friend@spam.test".into()] };
        assert!(s.is_blocked("anyone@spam.test"));
        assert!(s.is_blocked("x@mail.spam.test"), "subdomains are covered");
        assert!(!s.is_blocked("x@notspam.test"));
        assert!(!s.is_blocked("Friend@Spam.test"));
        assert!(s.is_safe("friend@spam.test"));
        assert!(!s.is_blocked(""));
    }

    #[test]
    fn blocking_and_trusting_move_an_address_between_the_lists() {
        let mut s = Senders::default();
        s.trust("Pal@x.test").unwrap();
        s.block("pal@x.test").unwrap();
        assert_eq!(s, Senders { blocked: vec!["pal@x.test".into()], safe: vec![] });
        s.trust("pal@x.test").unwrap();
        assert_eq!(s, Senders { blocked: vec![], safe: vec!["pal@x.test".into()] });
        s.safe = vec!["@x.test".into()];
        s.block("pal@x.test").unwrap();
        assert!(s.is_blocked("pal@x.test"), "a safe domain no longer covers a blocked address");
        assert_eq!(s.block(""), Err(NO_ADDRESS));
        assert_eq!(s.trust("@x.test"), Err(NO_ADDRESS));
    }

    #[test]
    fn sync_moves_blocked_mail_last_and_safe_mail_never() {
        let s = Senders { blocked: vec!["bad@x.test".into(), "pal@x.test".into()], safe: vec!["pal@x.test".into()] };
        let rule_move = json!({"type":"move","value":"Archive"});
        let to_junk = filter(vec![rule_move.clone()], &from("BAD@x.test"), &s, Some("J"));
        assert_eq!(to_junk, [rule_move.clone(), move_to("J", None)]);
        // A rule moving a safe sender's mail to Junk is dropped; others stay.
        let flag = json!({"type":"flag"});
        let kept = filter(vec![flag.clone(), json!({"type":"move","value":"J"})], &from("pal@x.test"), &s, Some("J"));
        assert_eq!(kept, [flag.clone()]);
        assert_eq!(filter(vec![flag.clone()], &from("other@x.test"), &s, Some("J")), [flag.clone()]);
        assert_eq!(filter(vec![], &from("bad@x.test"), &s, None), Vec::<Value>::new());
    }

    #[test]
    fn every_account_gets_a_junk_folder() {
        let mut graph = json!([{"id":"AQ1","name":"Inbox","role":"inbox"}]);
        ensure_folder("outlook", &mut graph);
        assert_eq!(graph[1], json!({"id":"junkemail","name":"Junk Email","role":"junk"}));
        let mut listed = json!([{"id":"I","name":"INBOX","role":"inbox"},{"id":"Junk","name":"Junk","role":""}]);
        ensure_folder("imap", &mut listed);
        assert_eq!(listed.as_array().unwrap().len(), 2);
        assert_eq!(listed[1]["role"], "junk");
        let mut flagged = json!([{"id":"[Gmail]/Spam","name":"[Gmail]/Spam","role":"junk"}]);
        let before = flagged.clone();
        ensure_folder("imap", &mut flagged);
        assert_eq!(flagged, before);
        let mut none = json!([{"id":"INBOX","name":"INBOX","role":"inbox"}]);
        ensure_folder("proton", &mut none);
        assert_eq!(none[1], json!({"id":"Junk","name":"Junk","role":"junk"}));
        assert!(junk_name("INBOX.Spam", "."));
        assert!(junk_name("Junk E-mail", "/"));
        assert!(!junk_name("Spam.Reports", "."));
    }
}
