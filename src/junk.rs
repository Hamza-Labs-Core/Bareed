//! Junk email: each account's Junk Email folder, and its blocked and safe
//! senders. The lists are Bareed's own, kept encrypted per account like the
//! signature. Mail from a blocked sender that sync brings into the inbox is
//! moved to Junk, and the move goes to the server through the change queue;
//! mail from a safe sender is never moved to Junk by Bareed, by the lists or
//! by a rule.
//!
//! Precedence: an exact address beats a domain entry (`@example.com`), so a
//! blocked address in a safe domain is blocked and a safe address in a
//! blocked domain is safe; at the same level a safe entry beats a blocked
//! one. Blocking or trusting one address never removes a domain entry.
//!
//! Mail Bareed moves to Junk on sync is remembered (see [`identity`]), so a
//! server rule that moves it back to the inbox doesn't start a loop: the same
//! message is filtered at most once.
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
pub const NOTE: &str = "Bareed moves mail from blocked senders to Junk after each sync, and never moves mail from safe senders there. Separate addresses with commas. An entry like @example.com covers a whole domain; an address listed on its own beats its domain's entry.";
/// How long Bareed remembers a message it moved to Junk on sync.
pub const FILTERED_DAYS: i64 = 90;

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
    /// Some(true) for a blocked sender, Some(false) for a safe one: an exact
    /// address entry decides first, then the domain entries; at each level
    /// safe beats blocked.
    fn verdict(&self, address: &str) -> Option<bool> {
        let a = address.trim().to_lowercase();
        if a.is_empty() {
            return None;
        }
        if self.safe.contains(&a) {
            return Some(false);
        }
        if self.blocked.contains(&a) {
            return Some(true);
        }
        let domain = |list: &[String]| list.iter().any(|e| e.starts_with('@') && covers(e, &a));
        if domain(&self.safe) {
            return Some(false);
        }
        domain(&self.blocked).then_some(true)
    }
    pub fn is_safe(&self, address: &str) -> bool {
        self.verdict(address) == Some(false)
    }
    pub fn is_blocked(&self, address: &str) -> bool {
        self.verdict(address) == Some(true)
    }
    /// Blocks one address: it joins the blocked senders and leaves the safe
    /// ones. A safe domain entry stays; the address entry beats it.
    pub fn block(&mut self, address: &str) -> Result<(), &'static str> {
        let e = entry(address).filter(|e| !e.starts_with('@')).ok_or(NO_ADDRESS)?;
        if !self.blocked.contains(&e) && self.blocked.len() >= MAX_ENTRIES {
            return Err(BLOCKED_FULL);
        }
        self.safe.retain(|s| s != &e);
        if !self.blocked.contains(&e) {
            self.blocked.push(e);
        }
        Ok(())
    }
    /// Trusts one address: it joins the safe senders and leaves the blocked
    /// ones. A blocked domain entry stays; the address entry beats it.
    pub fn trust(&mut self, address: &str) -> Result<(), &'static str> {
        let e = entry(address).filter(|e| !e.starts_with('@')).ok_or(NO_ADDRESS)?;
        if !self.safe.contains(&e) && self.safe.len() >= MAX_ENTRIES {
            return Err(SAFE_FULL);
        }
        self.blocked.retain(|b| b != &e);
        if !self.safe.contains(&e) {
            self.safe.push(e);
        }
        Ok(())
    }
}
pub const NO_ADDRESS: &str = "This message has no sender address Bareed can block or trust.";
pub const BLOCKED_FULL: &str =
    "The blocked senders list is full (5,000 entries). Remove some under Settings > Junk email, or block a whole domain.";
pub const SAFE_FULL: &str =
    "The safe senders list is full (5,000 entries). Remove some under Settings > Junk email, or trust a whole domain.";

/// A message's sender address, lower case.
pub fn sender(msg: &Value) -> String {
    val(msg, "/from/emailAddress/address").trim().to_lowercase()
}
/// The move that puts a message in Junk; `report` tells Microsoft (see
/// `provider::graph`), for the user's own Junk and Not junk only. Whether
/// the server needs the folder created first is decided when the change
/// queue replays the move (see [`synthetic`]), whatever made it.
pub fn move_to(folder: &str, report: Option<&str>) -> Value {
    let mut action = json!({"type":"move","value":folder});
    if let Some(report) = report {
        action["report"] = json!(report);
    }
    action
}
/// What happens to a message sync just brought into the inbox, given the
/// actions the rules chose: a safe sender's mail is never moved to Junk, and
/// a blocked sender's goes there last, whatever the rules did before, unless
/// Bareed moved this very message to Junk `before` (a server rule may have
/// moved it back). Returns the actions and whether a move to Junk was added.
pub fn filter(mut actions: Vec<Value>, msg: &Value, senders: &Senders, junk: Option<&str>, before: bool) -> (Vec<Value>, bool) {
    let Some(junk) = junk.filter(|j| !j.is_empty()) else {
        return (actions, false);
    };
    let block = !spare_safe(&mut actions, msg, senders, junk) && !before && senders.is_blocked(&sender(msg));
    if block {
        actions.push(move_to(junk, None));
    }
    (actions, block)
}
/// A message's identity that survives a move between folders (which gives
/// an IMAP message a new UID): its Message-ID, or without one its sender,
/// date and subject; hashed, so the record keeps no address or subject.
pub fn identity(msg: &Value) -> String {
    use sha2::{Digest, Sha256};
    let id = val(msg, "/internetMessageId").trim().to_lowercase();
    let basis = if id.is_empty() {
        format!("from:{}\n{}\n{}", sender(msg), val(msg, "/receivedDateTime"), val(msg, "/subject"))
    } else {
        format!("id:{id}")
    };
    format!("{:x}", Sha256::digest(basis.as_bytes()))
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
/// "Junk" folder an IMAP server gets when mail is first moved there (marked
/// `synthetic`; the IMAP provider names it in the server's personal
/// namespace at the next sync, see `provider::imap::folders`).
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
    let mut folder = json!({"id":id,"name":name,"role":ROLE});
    if provider != "outlook" {
        folder["synthetic"] = json!(true);
    }
    list.push(folder);
}
/// The ID of an account's Junk folder when the server may not have it yet
/// (see [`ensure_folder`]): a move there asks the server to create it.
pub fn synthetic(config: &Value) -> Option<String> {
    let mut folders = config["folders"].clone();
    if !folders.is_array() {
        folders = json!([]);
    }
    ensure_folder(&val(config, "/provider"), &mut folders);
    folders.as_array()?.iter().find(|f| f["role"] == ROLE && f["synthetic"] == true).map(|f| val(f, "/id"))
}
/// Whether an IMAP folder is a usual junk folder at the top of the personal
/// namespace `prefix` (such as "Junk", or "INBOX.Junk" where the namespace
/// is "INBOX."), never a user's folder nested deeper.
pub fn junk_name(name: &str, prefix: &str) -> bool {
    let leaf = match name.get(..prefix.len()) {
        Some(head) if head.eq_ignore_ascii_case(prefix) => &name[prefix.len()..],
        _ => return false,
    };
    matches!(
        leaf.to_lowercase().as_str(),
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
        assert_eq!(s.block(""), Err(NO_ADDRESS));
        assert_eq!(s.trust("@x.test"), Err(NO_ADDRESS));
    }

    #[test]
    fn an_address_entry_is_an_exception_to_its_domain_and_never_removes_it() {
        // Blocking one address in a safe domain keeps the domain safe.
        let mut s = Senders { blocked: vec![], safe: vec!["@example.com".into()] };
        s.block("bad@example.com").unwrap();
        assert_eq!(s, Senders { blocked: vec!["bad@example.com".into()], safe: vec!["@example.com".into()] });
        assert!(s.is_blocked("bad@example.com"), "the address beats its safe domain");
        assert!(s.is_safe("good@example.com") && !s.is_blocked("good@example.com"));
        assert!(s.is_safe("x@mail.example.com"));
        // Trusting one address in a blocked domain keeps the domain blocked.
        let mut s = Senders { blocked: vec!["@spam.test".into()], safe: vec![] };
        s.trust("friend@spam.test").unwrap();
        assert_eq!(s, Senders { blocked: vec!["@spam.test".into()], safe: vec!["friend@spam.test".into()] });
        assert!(s.is_safe("friend@spam.test") && !s.is_blocked("friend@spam.test"));
        assert!(s.is_blocked("other@spam.test"));
        // At the same level safe beats blocked.
        let both = Senders { blocked: vec!["a@x.test".into(), "@y.test".into()], safe: vec!["a@x.test".into(), "@y.test".into()] };
        assert!(both.is_safe("a@x.test") && !both.is_blocked("a@x.test"));
        assert!(both.is_safe("b@y.test") && !both.is_blocked("b@y.test"));
    }

    #[test]
    fn a_full_list_refuses_a_new_entry_and_changes_neither_list() {
        let full = |prefix: &str| (0..MAX_ENTRIES).map(|i| format!("{prefix}{i}@full.test")).collect::<Vec<_>>();
        let mut s = Senders { blocked: full("b"), safe: vec!["pal@x.test".into()] };
        let before = s.clone();
        assert_eq!(s.block("pal@x.test"), Err(BLOCKED_FULL));
        assert_eq!(s, before, "the safe entry stays when the block can't be kept");
        s.block("b7@full.test").unwrap();
        assert_eq!(s, before, "an address already blocked needs no room");
        let mut s = Senders { blocked: vec!["pal@x.test".into()], safe: full("s") };
        let before = s.clone();
        assert_eq!(s.trust("pal@x.test"), Err(SAFE_FULL));
        assert_eq!(s, before);
    }

    #[test]
    fn a_message_keeps_its_identity_across_folders() {
        let m = |id: &str, subject: &str| {
            json!({"internetMessageId":id,"subject":subject,"receivedDateTime":"2026-12-10T08:00:00+00:00",
                "from":{"emailAddress":{"address":"Bad@X.test"}},"folder":"INBOX","remote":"r1"})
        };
        let mut moved = m("<A@x.test>", "Offer");
        moved["folder"] = json!("Junk");
        moved["remote"] = json!("r2");
        assert_eq!(identity(&m("<a@x.test>", "Offer")), identity(&moved));
        assert_ne!(identity(&m("<a@x.test>", "Offer")), identity(&m("<b@x.test>", "Offer")));
        // Without a Message-ID: sender, date and subject.
        assert_eq!(identity(&m("", "Offer")), identity(&m("", "Offer")));
        assert_ne!(identity(&m("", "Offer")), identity(&m("", "Other")));
        assert!(!identity(&m("", "Offer")).contains("bad@x.test"));
    }

    #[test]
    fn sync_moves_blocked_mail_last_and_safe_mail_never() {
        let s = Senders { blocked: vec!["bad@x.test".into(), "pal@x.test".into()], safe: vec!["pal@x.test".into()] };
        let rule_move = json!({"type":"move","value":"Archive"});
        let to_junk = filter(vec![rule_move.clone()], &from("BAD@x.test"), &s, Some("J"), false);
        assert_eq!(to_junk, (vec![rule_move.clone(), move_to("J", None)], true));
        assert_eq!(move_to("J", None), json!({"type":"move","value":"J"}));
        // Moved to Junk once already: not again.
        assert_eq!(filter(vec![rule_move.clone()], &from("BAD@x.test"), &s, Some("J"), true), (vec![rule_move.clone()], false));
        // A rule moving a safe sender's mail to Junk is dropped; others stay.
        let flag = json!({"type":"flag"});
        let kept = filter(vec![flag.clone(), json!({"type":"move","value":"J"})], &from("pal@x.test"), &s, Some("J"), false);
        assert_eq!(kept, (vec![flag.clone()], false));
        assert_eq!(filter(vec![flag.clone()], &from("other@x.test"), &s, Some("J"), false), (vec![flag.clone()], false));
        assert_eq!(filter(vec![], &from("bad@x.test"), &s, None, false), (Vec::<Value>::new(), false));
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
        assert_eq!(none[1], json!({"id":"Junk","name":"Junk","role":"junk","synthetic":true}));
        assert_eq!(synthetic(&json!({"provider":"imap","folders":[]})).as_deref(), Some("Junk"));
        assert_eq!(synthetic(&json!({"provider":"imap","folders":listed})), None);
        assert_eq!(synthetic(&json!({"provider":"outlook","folders":[]})), None);
    }

    #[test]
    fn only_a_top_level_folder_of_the_personal_namespace_is_named_junk() {
        assert!(junk_name("Junk", ""));
        assert!(junk_name("Junk E-mail", ""));
        assert!(junk_name("INBOX.Spam", "INBOX."));
        assert!(junk_name("inbox.junk", "INBOX."));
        assert!(!junk_name("INBOX.Spam", ""), "nested under INBOX without an INBOX. namespace");
        assert!(!junk_name("Projects/Spam", ""));
        assert!(!junk_name("INBOX.Projects.Spam", "INBOX."));
        assert!(!junk_name("Junk", "INBOX."), "outside the personal namespace");
        assert!(!junk_name("Spam.Reports", ""));
    }
}
