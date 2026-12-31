//! Rules read from files and written to them.
use super::super::interchange::{self, from_json, read, to_json, to_sieve, Brought, Kind};
use super::*;

fn with<T>(folders: &[Folder], imap: bool, f: impl FnOnce(&Context) -> T) -> T {
    f(&Context {
        account: "a",
        imap,
        folders,
        labels: &Value::Null,
    })
}
fn read_here(bytes: &[u8]) -> crate::Result<(Kind, Vec<Brought>)> {
    with(&folders(), false, |cx| read(bytes, "me@example.test", cx))
}
fn left(one: &Brought) -> Vec<String> {
    one.gaps
        .iter()
        .map(|g| gap_text(g, &|key| key.to_owned()))
        .collect()
}
fn shipping() -> Value {
    json!({"id":"r1","order":4,"activeSince":1,"history":{"runs":[1]},"name":"Ship","enabled":true,
        "mode":"any","stop":true,"folder":"",
        "conditions":[{"field":"sender","op":"contains","value":"fedex.com"},
            {"field":"subject","op":"starts with","value":"Track*"}],
        "exceptions":[{"field":"subject","op":"contains","value":"\"advert\""}],
        "actions":[{"type":"mark read"},{"type":"move","value":"f-ship"}]})
}

#[test]
fn a_json_file_brings_rules_back_whole() {
    let file = to_json(&[shipping()], &folders(), &json!({})).to_string();
    // What is only about this computer stays here.
    for own in ["activeSince", "history", "\"order\""] {
        assert!(!file.contains(own), "{own}");
    }
    let (kind, rules) = read_here(file.as_bytes()).unwrap();
    assert_eq!(kind, Kind::Json);
    assert_eq!(rules.len(), 1);
    assert!(rules[0].gaps.is_empty());
    for part in [
        "name",
        "mode",
        "stop",
        "enabled",
        "conditions",
        "exceptions",
        "actions",
    ] {
        assert_eq!(rules[0].rule[part], shipping()[part], "{part}");
    }
}

#[test]
fn another_account_finds_its_own_folder_by_name_or_role() {
    let mut rule = shipping();
    rule["actions"] =
        json!([{"type":"copy","value":"f-ship"},{"type":"move","value":"archive-id"}]);
    let file = to_json(&[rule.clone()], &folders(), &json!({}));
    let folder = |id: &str, name: &str, role: &str| Folder {
        id: id.into(),
        name: name.into(),
        role: role.into(),
    };
    let other = [
        folder("77", "Shipping", ""),
        folder("78", "Old mail", "archive"),
        // The same ID is another folder there.
        folder("f-ship", "Private", ""),
    ];
    let found = with(&other, false, |cx| from_json(&file, cx)).unwrap();
    assert_eq!(found[0].rule["actions"][0]["value"], "77");
    assert_eq!(found[0].rule["actions"][1]["value"], "78");

    let none = with(&[], false, |cx| from_json(&file, cx)).unwrap();
    assert!(none[0].rule.is_null(), "nothing is left to do");
    assert_eq!(none[0].gaps.len(), 2);
    assert!(left(&none[0])[0].contains("Shipping"));
}

#[test]
fn what_bareed_does_not_know_is_named_and_not_run() {
    let mut rule = shipping();
    rule["conditions"] = json!([{"field":"moon","op":"contains","value":"full"},
        {"field":"subject","op":"regex","value":"(open"},
        {"field":"subject","op":"contains","value":"offer"}]);
    rule["actions"] = json!([{"type":"launch","value":"x"},{"type":"mark read"}]);
    let file = json!({"format":"bareed-rules","version":1,"rules":[rule, 7]});
    let (_, rules) = read_here(file.to_string().as_bytes()).unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0].gaps.len(), 3, "{:?}", rules[0].gaps);
    assert_eq!(rules[0].rule["conditions"].as_array().unwrap().len(), 1);
    assert_eq!(rules[0].rule["actions"], json!([{"type":"mark read"}]));
    assert!(rules[1].rule.is_null());
}

#[test]
fn a_reply_brings_its_template() {
    let mut rule = shipping();
    rule["actions"] = json!([{"type":"reply","value":"t1","templateName":"Away"}]);
    let templates = json!({"t1":{"id":"t1","name":"Away","subject":"Out","body":"Back soon"}});
    let file = to_json(&[rule], &folders(), &templates);
    let found = with(&folders(), false, |cx| from_json(&file, cx)).unwrap();
    assert_eq!(
        found[0].rule["actions"][0]["inlineTemplate"],
        json!({"name":"Away","subject":"Out","body":"Back soon"})
    );
}

#[test]
fn files_that_hold_no_rules_are_refused() {
    let _lang = ScopedLang::new(Lang::En);
    for bad in [
        &b"{\"format\":\"other\"}"[..],
        b"{broken",
        b"\xff\xfe\x00",
        b"keep \"open",
    ] {
        assert!(read_here(bad).is_err(), "{bad:?}");
    }
    let newer = json!({"format":"bareed-rules","version":2,"rules":[]}).to_string();
    let error = read_here(newer.as_bytes()).unwrap_err().to_string();
    assert!(error.contains("newer version"), "{error}");
    let long = vec![b' '; interchange::MAX_BYTES + 1];
    assert!(read_here(&long).is_err());
}

/// The script without its comments.
fn code(script: &str) -> String {
    script
        .lines()
        .filter(|l| !l.starts_with('#'))
        .collect::<Vec<_>>()
        .join("\n")
}

#[test]
fn a_sieve_script_says_the_rule_and_brings_it_back() {
    let (script, gaps) = to_sieve(&[shipping()], &folders(), &json!({}), false);
    assert!(gaps.is_empty(), "{gaps:?}");
    let written = code(&script);
    for part in [
        "require [\"fileinto\", \"imap4flags\"];",
        "address :contains \"from\" \"fedex.com\"",
        // A star in the text is no pattern.
        "header :matches \"subject\" \"Track\\\\**\"",
        "not anyof (header :contains \"subject\" \"\\\"advert\\\"\")",
        "addflag \"\\\\Seen\";",
        "fileinto \"Shipping\";",
        "stop;",
    ] {
        assert!(written.contains(part), "{part}\n{written}");
    }
    assert!(Script::parse(&script).is_ok(), "{script}");
    let (kind, rules) = read_here(script.as_bytes()).unwrap();
    assert_eq!(kind, Kind::Sieve);
    assert_eq!(rules[0].rule["conditions"], shipping()["conditions"]);
    assert_eq!(rules[0].rule["actions"], shipping()["actions"]);
    // An IMAP server files by the path of the folder.
    let (script, _) = to_sieve(&[shipping()], &folders(), &json!({}), true);
    assert!(code(&script).contains("fileinto \"f-ship\";"));
}

#[test]
fn a_script_changed_since_is_read_as_it_is_now() {
    let mut rule = shipping();
    rule["conditions"] = json!([{"field":"sender","op":"contains","value":"fedex.com"}]);
    rule["exceptions"] = json!([]);
    let (script, _) = to_sieve(&[rule], &folders(), &json!({}), false);
    let edited = script.replace("\"fedex.com\"", "\"dhl.com\"");
    assert_ne!(edited, script);
    let (kind, rules) = read_here(edited.as_bytes()).unwrap();
    assert_eq!(kind, Kind::Sieve);
    assert_eq!(rules.len(), 1);
    assert_eq!(rules[0].rule["conditions"][0]["value"], "dhl.com");
    let actions = rules[0].rule["actions"].as_array().unwrap();
    assert!(actions
        .iter()
        .any(|a| a["type"] == "move" && a["value"] == "f-ship"));
}

#[test]
fn a_rule_sieve_can_not_say_is_told_and_left_out() {
    let mut off = shipping();
    off["name"] = json!("Off");
    off["enabled"] = json!(false);
    let mut pattern = shipping();
    pattern["name"] = json!("Pattern\r\ndiscard;");
    pattern["conditions"] = json!([{"field":"subject","op":"regex","value":"^a"}]);
    let mut sound = shipping();
    sound["name"] = json!("Sound");
    sound["actions"] = json!([{"type":"mark read"},{"type":"play sound"}]);
    let (script, gaps) = to_sieve(&[off, pattern, sound], &folders(), &json!({}), false);
    let names: Vec<&str> = gaps.iter().map(|(name, _)| name.as_str()).collect();
    assert_eq!(names.len(), 3);
    assert_eq!((names[0], names[2]), ("Off", "Sound"));
    let written = code(&script);
    // Without its condition the second rule would take all mail.
    // The third would do only half of what it says.
    assert_eq!(written.matches("if ").count(), 0, "{written}");
    assert!(!written.contains("discard"), "{written}");
    assert!(!written.contains("addflag"), "{written}");
    // Bareed still gets all three back.
    assert_eq!(read_here(script.as_bytes()).unwrap().1.len(), 3);
}

#[test]
fn a_rule_whose_exceptions_can_not_be_read_is_not_brought() {
    let _lang = ScopedLang::new(Lang::En);
    for broken in [json!({"field":"subject"}), json!("subject"), json!(true)] {
        for part in ["exceptions", "conditions"] {
            let mut rule = shipping();
            rule[part] = broken.clone();
            let file = json!({"format":"bareed-rules","version":1,"rules":[rule]});
            let (_, rules) = read_here(file.to_string().as_bytes()).unwrap();
            assert!(rules[0].rule.is_null(), "{part}");
            assert_eq!(rules[0].gaps.len(), 1);
            assert!(left(&rules[0])[0].contains("couldn't read its"));
        }
    }
    // No exceptions at all are no damage.
    let mut rule = shipping();
    rule["exceptions"] = Value::Null;
    let file = json!({"format":"bareed-rules","version":1,"rules":[rule]});
    let (_, rules) = read_here(file.to_string().as_bytes()).unwrap();
    assert!(rules[0].gaps.is_empty() && rules[0].rule.is_object());
}

/// Writes rules as Outlook does.
#[derive(Default)]
struct Rwz(Vec<u8>);
impl Rwz {
    fn n(mut self, n: u32) -> Self {
        self.0.extend(n.to_le_bytes());
        self
    }
    fn short(mut self, n: u16) -> Self {
        self.0.extend(n.to_le_bytes());
        self
    }
    fn text(mut self, s: &str) -> Self {
        self.0.push(s.encode_utf16().count() as u8);
        self.0.extend(s.encode_utf16().flat_map(u16::to_le_bytes));
        self
    }
    fn blob(self, b: &[u8]) -> Self {
        let mut out = self.n(b.len() as u32);
        out.0.extend(b);
        out
    }
    fn raw(mut self, b: &[u8]) -> Self {
        self.0.extend(b);
        self
    }
}
/// A part that says something once.
fn part(kind: u32, said: Rwz) -> (u32, Vec<u8>) {
    (kind, Rwz::default().n(1).n(0).raw(&said.0).0)
}
/// A part that is all in its kind.
fn bare(kind: u32) -> (u32, Vec<u8>) {
    (kind, Rwz::default().n(0).0)
}
fn rwz(rules: &[(&str, bool, Vec<(u32, Vec<u8>)>)]) -> Vec<u8> {
    let mut file = Rwz::default().n(1_200_000);
    for _ in 0..9 {
        file = file.n(0);
    }
    file = file.blob(b"").short(rules.len() as u16);
    for (name, on, parts) in rules {
        let mut body = Rwz::default().short(parts.len() as u16);
        for (i, (kind, said)) in parts.iter().enumerate() {
            body = if i == 0 {
                body.short(0xFFFF).short(0).short(12).raw(b"CRuleElement")
            } else {
                body.short(0x8001)
            };
            body = body.n(*kind).raw(said);
        }
        file = file.n(1_200_000).text(name).n(u32::from(*on));
        file = file.n(0).n(0).n(0).n(0).blob(&body.0);
    }
    file.0
}
fn people(address: &str) -> Rwz {
    let mut properties = Rwz::default().n(0x3003_001F).n(0).n(16).n(0);
    properties
        .0
        .extend(address.encode_utf16().flat_map(u16::to_le_bytes));
    let properties = properties.short(0);
    Rwz::default().n(1).n(0).n(1).blob(&properties.0).n(0).n(0)
}
fn arrives() -> (u32, Vec<u8>) {
    part(0x64, Rwz::default().n(0))
}
fn folder(name: &str) -> Rwz {
    Rwz::default().blob(b"").blob(b"").text(name).n(0)
}

#[test]
fn an_outlook_file_becomes_the_same_rules() {
    let file = rwz(&[
        (
            "Offers",
            true,
            vec![
                arrives(),
                part(0xCD, Rwz::default().text("offer")),
                part(0xE6 + 0x12C, Rwz::default().text("boss")),
                part(0x12C, folder("Shipping")),
                bare(0x14C),
                bare(0x142),
            ],
        ),
        (
            "العمل",
            false,
            vec![
                arrives(),
                part(0xCB, people("Boss@example.test")),
                part(0x133, Rwz::default().text("Red; Blue")),
            ],
        ),
    ]);
    let (kind, rules) = read_here(&file).unwrap();
    assert_eq!(kind, Kind::Outlook);
    assert_eq!(rules.len(), 2);
    let first = &rules[0];
    assert!(first.gaps.is_empty(), "{:?}", first.gaps);
    assert_eq!(first.name, "Offers");
    assert_eq!(
        first.rule["conditions"],
        json!([{"field":"subject","op":"contains","value":"offer"}])
    );
    assert_eq!(
        first.rule["exceptions"],
        json!([{"field":"sender","op":"contains","value":"boss"}])
    );
    assert_eq!(
        first.rule["actions"],
        json!([{"type":"mark read"},{"type":"move","value":"f-ship"}])
    );
    assert_eq!(first.rule["stop"], true);
    assert_eq!(first.rule["enabled"], true);
    assert!(first.rule["source"].is_null());
    let second = &rules[1];
    assert_eq!(second.name, "العمل");
    assert_eq!(second.rule["enabled"], false);
    assert_eq!(
        second.rule["conditions"],
        json!([{"field":"sender","op":"equals","value":"boss@example.test"}])
    );
    assert_eq!(second.rule["actions"].as_array().unwrap().len(), 2);
}

#[test]
fn an_outlook_part_bareed_can_not_run_is_named_and_the_rule_is_off() {
    let words = || part(0xCD, Rwz::default().text("offer"));
    let file = rwz(&[
        (
            "Script",
            true,
            vec![
                arrives(),
                words(),
                bare(0x14C),
                part(0x149, Rwz::default().text("run.bas")),
            ],
        ),
        // Nobody can tell where a part of an unknown kind ends.
        (
            "Unknown",
            true,
            vec![
                words(),
                bare(0x14C),
                part(0x1AF, Rwz::default().n(9)),
                words(),
            ],
        ),
        (
            "No folder",
            true,
            vec![words(), part(0x12C, folder("Nowhere"))],
        ),
        ("After", true, vec![words(), bare(0x14C)]),
    ]);
    let (_, rules) = read_here(&file).unwrap();
    assert_eq!(rules.len(), 4);
    for one in &rules[..2] {
        assert!(!one.gaps.is_empty(), "{}", one.name);
        assert_eq!(one.rule["enabled"], false, "{}", one.name);
        assert_eq!(one.rule["actions"], json!([{"type":"mark read"}]));
    }
    assert!(rules[2].rule.is_null());
    assert!(left(&rules[2]).iter().any(|g| g.contains("Nowhere")));
    assert!(rules[3].gaps.is_empty(), "the next rule is still found");
    assert_eq!(rules[3].rule["enabled"], true);
}

#[test]
fn a_cut_off_outlook_file_is_read_as_far_as_it_goes() {
    let file = rwz(&[
        (
            "One",
            true,
            vec![part(0xCD, Rwz::default().text("offer")), bare(0x14C)],
        ),
        ("Two", true, vec![part(0xCB, people("a@example.test"))]),
    ]);
    for end in 0..file.len() {
        // Never a crash, and never a rule that is on without being whole.
        if let Ok((Kind::Outlook, rules)) = read_here(&file[..end]) {
            for one in rules.iter().filter(|r| r.rule["enabled"] == true) {
                assert_eq!(one.name, "One");
                assert_eq!(one.rule["actions"], json!([{"type":"mark read"}]));
            }
        }
    }
}

#[test]
fn an_import_adds_each_rule_once_and_keeps_those_that_send_off() {
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "a",
            &json!({"id":"a","email":"me@example.test","provider":"imap","folders":[
                {"id":"INBOX","name":"Inbox","role":"inbox"},
                {"id":"f-ship","name":"Shipping","role":""}]}),
        )
        .unwrap();
    let mut forward = shipping();
    forward["name"] = json!("Send on");
    forward["actions"] = json!([{"type":"forward","value":"you@example.test"}]);
    let file = to_json(&[shipping(), forward], &folders(), &json!({})).to_string();
    let import =
        || crate::jobs::import_rules(&store, "a", file.as_bytes(), chrono::Utc::now()).unwrap();
    let report = import();
    assert_eq!((&report["added"], &report["off"]), (&json!(2), &json!(1)));
    let rules = store.rules("a").unwrap();
    assert_eq!(rules.len(), 2);
    assert_eq!(rules[0]["name"], "Ship", "in the order of the file");
    assert_eq!(rules[0]["enabled"], true);
    assert_eq!(rules[1]["enabled"], false);
    let again = import();
    assert_eq!((&again["added"], &again["already"]), (&json!(0), &json!(2)));
    assert_eq!(store.rules("a").unwrap().len(), 2);

    let (text, left) = crate::jobs::export_rules(&store, "a", true)
        .unwrap()
        .unwrap();
    assert_eq!(left.len(), 1, "a forward is no part of the script");
    assert!(text.contains("fileinto \"f-ship\";"));
}
