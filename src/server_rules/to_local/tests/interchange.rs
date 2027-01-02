//! Rules read from files and written to them.
use super::super::interchange::{
    self, export_json, from_json, read, to_json, to_sieve, Brought, Kind,
};
use super::*;

fn with<T>(folders: &[Folder], imap: bool, f: impl FnOnce(&Context) -> T) -> T {
    f(&Context {
        account: "a",
        imap,
        outlook: false,
        folders,
        labels: &Value::Null,
    })
}
fn with_outlook<T>(folders: &[Folder], f: impl FnOnce(&Context) -> T) -> T {
    f(&Context {
        account: "a",
        imap: false,
        outlook: true,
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
    let file = to_json(&[shipping()], &folders(), &json!({}), false).to_string();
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
    let file = to_json(&[rule.clone()], &folders(), &json!({}), false);
    let folder = |id: &str, name: &str, role: &str| Folder {
        id: id.into(),
        name: name.into(),
        role: role.into(),
        parent_id: None,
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
    let file = to_json(&[rule], &folders(), &templates, false);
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
    let (script, gaps) = to_sieve(&[shipping()], &folders(), &json!({}), false, false);
    assert!(gaps.is_empty(), "{gaps:?}");
    let written = code(&script);
    for part in [
        "require [\"comparator-i;ascii-numeric\", \"fileinto\", \"imap4flags\", \"relational\"];",
        "address :count \"eq\" :comparator \"i;ascii-numeric\" \"from\" \"1\"",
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
    let (script, _) = to_sieve(&[shipping()], &folders(), &json!({}), true, false);
    assert!(code(&script).contains("fileinto \"f-ship\";"));
}

#[test]
fn a_script_changed_since_is_read_as_it_is_now() {
    let mut rule = shipping();
    rule["conditions"] = json!([{"field":"sender","op":"contains","value":"fedex.com"}]);
    rule["exceptions"] = json!([]);
    let (script, _) = to_sieve(&[rule], &folders(), &json!({}), false, false);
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
    let (script, gaps) = to_sieve(&[off, pattern, sound], &folders(), &json!({}), false, false);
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
    let file = to_json(&[shipping(), forward], &folders(), &json!({}), false).to_string();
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

fn outlook_folder(id: &str, name: &str, role: &str, parent: &str) -> Folder {
    Folder {
        id: id.into(),
        name: name.into(),
        role: role.into(),
        parent_id: Some(parent.into()),
    }
}

fn move_rule(name: &str, folder: &str, dest: &str) -> Value {
    json!({
        "name": name,
        "enabled": true,
        "folder": folder,
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": name}],
        "exceptions": [],
        "actions": [{"type": "move", "value": dest}],
    })
}

#[test]
fn desktop_outlook_export_matches_web_v1_segments_and_root_metadata_fixture() {
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "out",
            &json!({
                "id": "out",
                "email": "me@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "d-inbox", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "d-archive", "name": "Archive", "role": "archive", "parentFolderId": ""},
                    {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
                    {"id": "d-clients", "name": "Clients", "role": "", "parentFolderId": ""},
                    {"id": "d-c27", "name": "Clients / 2027", "role": "", "parentFolderId": "d-clients"},
                    {"id": "d-q1", "name": "Clients / 2027 / Q1", "role": "", "parentFolderId": "d-c27"},
                    {"id": "d-flat", "name": "Clients / 2027", "role": "", "parentFolderId": ""},
                    {"id": "d-in-fam", "name": "Inbox / Family", "role": "", "parentFolderId": "d-inbox"},
                    {"id": "d-arch-27", "name": "Archive / 2027", "role": "", "parentFolderId": "d-archive"},
                    {"id": "d-h2", "name": "Clients / 2027 / H2", "role": "", "parentFolderId": "d-clients"},
                    {"id": "d-dot", "name": "INBOX.Travel", "role": "", "parentFolderId": ""},
                ]
            }),
        )
        .unwrap();
    for rule in [
        move_rule("Nested year", "d-inbox", "d-c27"),
        move_rule("Flat slash", "d-inbox", "d-flat"),
        move_rule("Deep nested", "d-c27", "d-q1"),
        move_rule("Inbox child", "d-inbox", "d-in-fam"),
        move_rule("Archive child", "d-archive", "d-arch-27"),
        move_rule("Slash in child", "d-inbox", "d-h2"),
        move_rule("Dot prefix", "d-inbox", "d-dot"),
        move_rule("Simple", "d-inbox", "d-ship"),
    ] {
        store.save_item("out", "Rules", rule).unwrap();
    }

    let (text, left) = crate::jobs::export_rules(&store, "out", false)
        .unwrap()
        .unwrap();
    assert!(left.is_empty());
    let file: Value = serde_json::from_str(&text).unwrap();
    assert_eq!(file["format"], "bareed-rules");
    assert_eq!(file["version"], 1);
    let folders = &file["folders"];
    // Simple names and top-level Inbox/Archive omit optional path/topRole metadata.
    assert_eq!(folders["d-inbox"], json!({"name": "Inbox", "role": "inbox"}));
    assert_eq!(
        folders["d-archive"],
        json!({"name": "Archive", "role": "archive"})
    );
    assert_eq!(folders["d-ship"], json!({"name": "Shipping", "role": ""}));
    // Nested paths and path-like top-level names carry exact #308 path & topRole metadata.
    assert_eq!(
        folders["d-c27"],
        json!({"name": "Clients / 2027", "role": "", "path": ["Clients", "2027"], "topRole": ""})
    );
    assert_eq!(
        folders["d-q1"],
        json!({"name": "Clients / 2027 / Q1", "role": "", "path": ["Clients", "2027", "Q1"], "topRole": ""})
    );
    assert_eq!(
        folders["d-flat"],
        json!({"name": "Clients / 2027", "role": "", "path": ["Clients / 2027"], "topRole": ""})
    );
    assert_eq!(
        folders["d-in-fam"],
        json!({"name": "Inbox / Family", "role": "", "path": ["Inbox", "Family"], "topRole": "inbox"})
    );
    assert_eq!(
        folders["d-arch-27"],
        json!({"name": "Archive / 2027", "role": "", "path": ["Archive", "2027"], "topRole": "archive"})
    );
    assert_eq!(
        folders["d-h2"],
        json!({"name": "Clients / 2027 / H2", "role": "", "path": ["Clients", "2027 / H2"], "topRole": ""})
    );
    assert_eq!(
        folders["d-dot"],
        json!({"name": "INBOX.Travel", "role": "", "path": ["INBOX.Travel"], "topRole": ""})
    );

    // Every exported record satisfies the #308 web v1 import invariants.
    for (id, rec) in folders.as_object().unwrap() {
        let name = rec["name"].as_str().unwrap();
        let role = rec["role"].as_str().unwrap();
        if let Some(path) = rec.get("path") {
            let segs: Vec<&str> = path
                .as_array()
                .unwrap()
                .iter()
                .map(|s| s.as_str().unwrap())
                .collect();
            assert_eq!(segs.join(" / "), name, "{id}");
            let top_role = rec["topRole"].as_str().unwrap();
            assert!(
                matches!(top_role, "" | "inbox" | "archive"),
                "{id}: {top_role}"
            );
            if !role.is_empty() {
                assert_eq!(segs.len(), 1, "{id}");
                assert_eq!(top_role, role, "{id}");
            }
        }
    }

    // Sieve export embeds the same Outlook v1 metadata and round-trips into another mailbox.
    let (sieve_text, _) = crate::jobs::export_rules(&store, "out", true)
        .unwrap()
        .unwrap();
    let other_folders = vec![
        outlook_folder("b-inbox", "Inbox", "inbox", ""),
        outlook_folder("b-archive", "Archive", "archive", ""),
        outlook_folder("b-ship", "Shipping", "", ""),
        outlook_folder("b-clients", "Clients", "", ""),
        outlook_folder("b-c27", "Clients / 2027", "", "b-clients"),
        outlook_folder("b-q1", "Clients / 2027 / Q1", "", "b-c27"),
        outlook_folder("b-flat", "Clients / 2027", "", ""),
        outlook_folder("b-in-fam", "Inbox / Family", "", "b-inbox"),
        outlook_folder("b-arch-27", "Archive / 2027", "", "b-archive"),
        outlook_folder("b-h2", "Clients / 2027 / H2", "", "b-clients"),
        outlook_folder("b-dot", "INBOX.Travel", "", ""),
    ];
    let (kind, brought) =
        with_outlook(&other_folders, |cx| read(sieve_text.as_bytes(), "me@outlook.test", cx))
            .unwrap();
    assert_eq!(kind, Kind::Sieve);
    assert_eq!(brought.len(), 8);
    assert!(brought.iter().all(|b| b.gaps.is_empty() && b.rule.is_object()));
    let by_name = |n: &str| brought.iter().find(|b| b.name == n).unwrap();
    assert_eq!(by_name("Nested year").rule["actions"][0]["value"], "b-c27");
    assert_eq!(by_name("Flat slash").rule["actions"][0]["value"], "b-flat");
    assert_eq!(by_name("Deep nested").rule["folder"], "b-c27");
    assert_eq!(by_name("Deep nested").rule["actions"][0]["value"], "b-q1");
    assert_eq!(by_name("Inbox child").rule["actions"][0]["value"], "b-in-fam");
    assert_eq!(
        by_name("Archive child").rule["actions"][0]["value"],
        "b-arch-27"
    );
    assert_eq!(by_name("Slash in child").rule["actions"][0]["value"], "b-h2");
    assert_eq!(by_name("Dot prefix").rule["actions"][0]["value"], "b-dot");
    assert_eq!(by_name("Simple").rule["actions"][0]["value"], "b-ship");
}

#[test]
fn web_v1_outlook_fixture_imports_into_desktop_without_substitution() {
    // Exact bareed-rules v1 fixture as exported by #308 web rules.
    let web_export = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "w-inbox": {"name": "Inbox", "role": "inbox"},
            "w-archive": {"name": "Archive", "role": "archive"},
            "w-ship": {"name": "Shipping", "role": ""},
            "w-nested": {"name": "Clients / 2027", "role": "", "path": ["Clients", "2027"], "topRole": ""},
            "w-flat": {"name": "Clients / 2027", "role": "", "path": ["Clients / 2027"], "topRole": ""},
            "w-q1": {"name": "Clients / 2027 / Q1", "role": "", "path": ["Clients", "2027", "Q1"], "topRole": ""},
            "w-in-fam": {"name": "Inbox / Family", "role": "", "path": ["Inbox", "Family"], "topRole": "inbox"},
            "w-arch-27": {"name": "Archive / 2027", "role": "", "path": ["Archive", "2027"], "topRole": "archive"},
        },
        "templates": {},
        "rules": [
            {
                "name": "To nested",
                "enabled": false,
                "folder": "w-inbox",
                "mode": "all",
                "conditions": [{"field": "subject", "op": "contains", "value": "nested"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "w-nested"}],
                "stop": false,
            },
            {
                "name": "To flat",
                "enabled": false,
                "folder": "w-inbox",
                "mode": "all",
                "conditions": [{"field": "subject", "op": "contains", "value": "flat"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "w-flat"}],
                "stop": false,
            },
            {
                "name": "From nested to deep",
                "enabled": false,
                "folder": "w-nested",
                "mode": "all",
                "conditions": [{"field": "subject", "op": "contains", "value": "q1"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}, {"type": "move", "value": "w-q1"}],
                "stop": true,
            },
            {
                "name": "Under Inbox",
                "enabled": false,
                "folder": "w-inbox",
                "mode": "all",
                "conditions": [{"field": "subject", "op": "contains", "value": "family"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "w-in-fam"}],
                "stop": false,
            },
            {
                "name": "Under Archive",
                "enabled": false,
                "folder": "w-archive",
                "mode": "all",
                "conditions": [{"field": "subject", "op": "contains", "value": "arch"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "w-arch-27"}],
                "stop": false,
            },
            {
                "name": "Simple name",
                "enabled": false,
                "folder": "w-inbox",
                "mode": "all",
                "conditions": [{"field": "subject", "op": "contains", "value": "ship"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "w-ship"}],
                "stop": false,
            },
        ]
    });

    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "desk",
            &json!({
                "id": "desk",
                "email": "me@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "desk-inbox", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "desk-archive", "name": "Archive", "role": "archive", "parentFolderId": ""},
                    {"id": "desk-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
                    {"id": "desk-clients", "name": "Clients", "role": "", "parentFolderId": ""},
                    {"id": "desk-nested", "name": "Clients / 2027", "role": "", "parentFolderId": "desk-clients"},
                    {"id": "desk-q1", "name": "Clients / 2027 / Q1", "role": "", "parentFolderId": "desk-nested"},
                    {"id": "desk-flat", "name": "Clients / 2027", "role": "", "parentFolderId": ""},
                    {"id": "desk-in-fam", "name": "Inbox / Family", "role": "", "parentFolderId": "desk-inbox"},
                    {"id": "desk-custom-in", "name": "Inbox", "role": "", "parentFolderId": ""},
                    {"id": "desk-custom-in-fam", "name": "Inbox / Family", "role": "", "parentFolderId": "desk-custom-in"},
                    {"id": "desk-arch-27", "name": "Archive / 2027", "role": "", "parentFolderId": "desk-archive"},
                    {"id": "desk-custom-arch", "name": "Archive", "role": "", "parentFolderId": ""},
                    {"id": "desk-custom-arch-27", "name": "Archive / 2027", "role": "", "parentFolderId": "desk-custom-arch"},
                    // Mounted shared mailbox Inbox must not block own-mailbox role lookup.
                    {"id": "v1:shared:m1:inbox", "name": "Sales / Inbox", "role": "inbox", "parentFolderId": "", "mailbox": "m1"},
                ]
            }),
        )
        .unwrap();

    let bytes = serde_json::to_vec(&web_export).unwrap();
    let report = crate::jobs::import_rules(&store, "desk", &bytes, chrono::Utc::now()).unwrap();
    assert_eq!(report["added"], 6, "{report}");
    assert_eq!(report["left"], json!([]));
    let rules = store.rules("desk").unwrap();
    let by_name = |n: &str| rules.iter().find(|r| r["name"] == n).unwrap();
    assert_eq!(by_name("To nested")["folder"], "desk-inbox");
    assert_eq!(by_name("To nested")["actions"][0]["value"], "desk-nested");
    assert_eq!(by_name("To flat")["actions"][0]["value"], "desk-flat");
    assert_eq!(by_name("From nested to deep")["folder"], "desk-nested");
    assert_eq!(
        by_name("From nested to deep")["actions"][1]["value"],
        "desk-q1"
    );
    assert_eq!(by_name("Under Inbox")["actions"][0]["value"], "desk-in-fam");
    assert_eq!(by_name("Under Archive")["folder"], "desk-archive");
    assert_eq!(
        by_name("Under Archive")["actions"][0]["value"],
        "desk-arch-27"
    );
    assert_eq!(by_name("Simple name")["actions"][0]["value"], "desk-ship");

    // A mailbox with ONLY top-level "Clients / 2027" never accepts nested ["Clients", "2027"].
    let only_flat = vec![
        outlook_folder("f-in", "Inbox", "inbox", ""),
        outlook_folder("f-flat", "Clients / 2027", "", ""),
    ];
    let brought = with_outlook(&only_flat, |cx| from_json(&web_export, cx)).unwrap();
    assert!(brought[0].rule.is_null(), "nested must not match flat");
    assert_eq!(brought[1].rule["actions"][0]["value"], "f-flat");
    assert!(brought[2].rule.is_null(), "missing nested scope must refuse rule");

    // A mailbox with ONLY nested Clients -> 2027 never accepts top-level ["Clients / 2027"].
    let only_nested = vec![
        outlook_folder("f-in", "Inbox", "inbox", ""),
        outlook_folder("f-clients", "Clients", "", ""),
        outlook_folder("f-nested", "Clients / 2027", "", "f-clients"),
    ];
    let brought = with_outlook(&only_nested, |cx| from_json(&web_export, cx)).unwrap();
    assert_eq!(brought[0].rule["actions"][0]["value"], "f-nested");
    assert!(brought[1].rule.is_null(), "flat must not match nested");
}

#[test]
fn outlook_ambiguous_legacy_and_damaged_imports_are_refused_with_readable_info() {
    let legacy_file = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "f-in": {"name": "Inbox", "role": "inbox"},
            "f-c27": {"name": "Clients / 2027", "role": ""},
            "f-slash": {"name": "Clients/2027", "role": ""},
            "f-dots": {"name": "INBOX.Travel", "role": ""},
        },
        "templates": {},
        "rules": [
            {
                "name": "Legacy move with mark",
                "enabled": true,
                "folder": "f-in",
                "mode": "all",
                "conditions": [{"field": "subject", "op": "contains", "value": "a"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}, {"type": "move", "value": "f-c27"}],
                "stop": false,
            },
            {
                "name": "Legacy scope",
                "enabled": true,
                "folder": "f-c27",
                "mode": "all",
                "conditions": [{"field": "subject", "op": "contains", "value": "b"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
                "stop": false,
            },
            {
                "name": "Legacy IMAP slash",
                "enabled": true,
                "folder": "f-in",
                "mode": "all",
                "conditions": [{"field": "subject", "op": "contains", "value": "c"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "f-slash"}],
                "stop": false,
            },
            {
                "name": "Legacy IMAP dots",
                "enabled": true,
                "folder": "f-in",
                "mode": "all",
                "conditions": [{"field": "subject", "op": "contains", "value": "d"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "f-dots"}],
                "stop": false,
            },
        ]
    });

    // 1. Same mailbox (stable ID present) resolves legacy "Clients / 2027" safely.
    let same_mailbox = vec![
        outlook_folder("f-in", "Inbox", "inbox", ""),
        outlook_folder("f-clients", "Clients", "", ""),
        outlook_folder("f-c27", "Clients / 2027", "", "f-clients"),
    ];
    let brought = with_outlook(&same_mailbox, |cx| from_json(&legacy_file, cx)).unwrap();
    assert!(brought[0].gaps.is_empty());
    assert_eq!(brought[0].rule["actions"][1]["value"], "f-c27");
    assert!(brought[1].gaps.is_empty());
    assert_eq!(brought[1].rule["folder"], "f-c27");

    // 2. Different mailbox (missing IDs) safely refuses ALL four legacy path-like rules whole,
    // even when only one candidate exists or when mark read is present beside move.
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "other",
            &json!({
                "id": "other",
                "email": "other@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "o-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "o-clients", "name": "Clients", "role": "", "parentFolderId": ""},
                    {"id": "o-c27", "name": "Clients / 2027", "role": "", "parentFolderId": "o-clients"},
                    {"id": "o-slash", "name": "Clients/2027", "role": "", "parentFolderId": ""},
                    {"id": "o-dots", "name": "INBOX.Travel", "role": "", "parentFolderId": ""},
                ]
            }),
        )
        .unwrap();
    let bytes = serde_json::to_vec(&legacy_file).unwrap();
    let report = crate::jobs::import_rules(&store, "other", &bytes, chrono::Utc::now()).unwrap();
    assert_eq!(report["added"], 0, "{report}");
    assert!(store.rules("other").unwrap().is_empty());
    let skipped = report["left"].as_array().unwrap();
    assert_eq!(skipped.len(), 4);
    assert_eq!(skipped[0]["label"], "Legacy move with mark");
    assert_eq!(skipped[0]["gaps"][0]["t"], "folder_ambiguous");
    let en_reason = {
        let _en = ScopedLang::new(Lang::En);
        gap_text(&skipped[0]["gaps"][0], &|k| k.to_owned())
    };
    assert_eq!(
        en_reason,
        "The folder Clients / 2027 couldn't be matched unambiguously on this account"
    );
    {
        let _ar = ScopedLang::new(Lang::Ar);
        let ar_reason = gap_text(&skipped[0]["gaps"][0], &|k| k.to_owned());
        assert!(ar_reason.contains("Clients / 2027"), "{ar_reason}");
        assert_ne!(ar_reason, en_reason);
    }

    // 3. Duplicate same-name folders on Outlook with missing ID are refused as ambiguous.
    let dup_folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-1", "Projects", "", ""),
        outlook_folder("d-2", "Projects", "", ""),
    ];
    let dup_file = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "old-in": {"name": "Inbox", "role": "inbox"},
            "old-p": {"name": "Projects", "role": ""},
        },
        "templates": {},
        "rules": [move_rule("Dup", "old-in", "old-p")]
    });
    let brought = with_outlook(&dup_folders, |cx| from_json(&dup_file, cx)).unwrap();
    assert!(brought[0].rule.is_null());
    assert_eq!(brought[0].gaps[0]["t"], "folder_ambiguous");

    // 4. Localized Inbox ("Posteingang") + custom "Inbox" -> "Travel" + damaged metadata.
    let localized = vec![
        outlook_folder("f-inbox", "Posteingang", "inbox", ""),
        outlook_folder("f-plain", "Inbox", "", ""),
        outlook_folder("f-travel", "Inbox / Travel", "", "f-plain"),
        outlook_folder("f-clients", "Clients", "", ""),
        outlook_folder("f-c27", "Clients / 2027", "", "f-clients"),
        // Pre-tree cache folder without parentFolderId.
        Folder {
            id: "f-legacy-tree".into(),
            name: "Legacy / Tree".into(),
            role: "".into(),
            parent_id: None,
        },
    ];
    let cases = [
        ("Ordinary", json!({"name": "Inbox / Travel", "role": "", "path": ["Inbox", "Travel"], "topRole": ""}), true),
        ("Standard", json!({"name": "Inbox / Travel", "role": "", "path": ["Inbox", "Travel"], "topRole": "inbox"}), false),
        ("Swapped", json!({"name": "Inbox / Travel", "role": "", "path": ["Clients", "2027"], "topRole": ""}), false),
        ("Split", json!({"name": "Inbox / Travel", "role": "", "path": ["Inbox / Travel"], "topRole": ""}), false),
        ("Text path", json!({"name": "Inbox / Travel", "role": "", "path": "Inbox / Travel", "topRole": ""}), false),
        ("Numeric path", json!({"name": "Inbox / Travel", "role": "", "path": [1], "topRole": ""}), false),
        ("Empty path", json!({"name": "", "role": "", "path": [], "topRole": ""}), false),
        ("Missing path", json!({"name": "Inbox / Travel", "role": "", "topRole": ""}), false),
        ("Missing topRole", json!({"name": "Inbox / Travel", "role": "", "path": ["Inbox", "Travel"]}), false),
        ("Bogus topRole", json!({"name": "Inbox / Travel", "role": "", "path": ["Inbox", "Travel"], "topRole": "bogus"}), false),
        ("Two roles", json!({"name": "Inbox / Travel", "role": "inbox", "path": ["Inbox", "Travel"], "topRole": ""}), false),
        ("Mismatched role top", json!({"name": "Inbox / Main", "role": "inbox", "path": ["Inbox / Main"], "topRole": ""}), false),
        ("Pre-tree target", json!({"name": "Legacy / Tree", "role": "", "path": ["Legacy", "Tree"], "topRole": ""}), false),
    ];
    let mut folder_map = serde_json::Map::new();
    folder_map.insert(
        "old-in".into(),
        json!({"name": "Inbox", "role": "inbox"}),
    );
    let mut rules_vec = vec![];
    for (label, rec, _) in &cases {
        let fid = format!("old-{label}");
        folder_map.insert(fid.clone(), rec.clone());
        rules_vec.push(move_rule(label, "old-in", &fid));
    }
    // Same ID whose exported path disagrees with the local folder's actual structure.
    folder_map.insert(
        "f-c27".into(),
        json!({"name": "Clients / 2027", "role": "", "path": ["Clients / 2027"], "topRole": ""}),
    );
    rules_vec.push(move_rule("Same ID wrong path", "old-in", "f-c27"));

    let damaged_file = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": folder_map,
        "templates": {},
        "rules": rules_vec,
    });
    let brought = with_outlook(&localized, |cx| from_json(&damaged_file, cx)).unwrap();
    for (idx, (label, _, should_import)) in cases.iter().enumerate() {
        if *should_import {
            assert!(brought[idx].gaps.is_empty(), "{label}: {:?}", brought[idx].gaps);
            assert_eq!(brought[idx].rule["folder"], "f-inbox", "top-level Inbox resolves to localized Posteingang");
            assert_eq!(brought[idx].rule["actions"][0]["value"], "f-travel", "{label}");
        } else {
            assert!(brought[idx].rule.is_null(), "{label} must be refused");
            assert!(!brought[idx].gaps.is_empty(), "{label} must explain why");
        }
    }
    let last = brought.last().unwrap();
    assert!(last.rule.is_null(), "same ID with conflicting path must be refused");
    assert_eq!(last.gaps[0]["t"], "folder_ambiguous");

    // Pre-tree cache folder without parentFolderId must not fabricate path/topRole on export.
    let pre_tree_export = to_json(
        &[move_rule("Legacy", "f-inbox", "f-legacy-tree")],
        &localized,
        &json!({}),
        true,
    );
    assert_eq!(
        pre_tree_export["folders"]["f-legacy-tree"],
        json!({"name": "Legacy / Tree", "role": ""})
    );
}

#[test]
fn outlook_simple_legacy_transfers_and_other_providers_are_preserved() {
    // Valid simple-name and Inbox/Archive legacy transfer into Outlook (no path/topRole, missing IDs).
    let legacy_simple = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "old-in": {"name": "Inbox", "role": "inbox"},
            "old-arch": {"name": "Archive", "role": "archive"},
            "old-ship": {"name": "Shipping", "role": ""},
        },
        "templates": {},
        "rules": [
            move_rule("Ship simple", "old-in", "old-ship"),
            move_rule("Archive simple", "old-in", "old-arch"),
        ]
    });
    let outlook_dest = vec![
        outlook_folder("o-in", "Inbox", "inbox", ""),
        outlook_folder("o-arch", "Old Mail", "archive", ""),
        outlook_folder("o-ship", "Shipping", "", ""),
        outlook_folder("o-clients", "Clients", "", ""),
        outlook_folder("o-nested-ship", "Clients / Shipping", "", "o-clients"),
    ];
    let brought = with_outlook(&outlook_dest, |cx| from_json(&legacy_simple, cx)).unwrap();
    assert!(brought[0].gaps.is_empty());
    assert_eq!(brought[0].rule["folder"], "o-in");
    assert_eq!(brought[0].rule["actions"][0]["value"], "o-ship");
    assert!(brought[1].gaps.is_empty());
    assert_eq!(brought[1].rule["actions"][0]["value"], "o-arch");

    // Other providers (IMAP) keep existing export format (no path/topRole) and path import behavior.
    let imap_folders = vec![
        Folder {
            id: "INBOX".into(),
            name: "Inbox".into(),
            role: "inbox".into(),
            parent_id: Some(String::new()),
        },
        Folder {
            id: "Clients/2027".into(),
            name: "Clients/2027".into(),
            role: "".into(),
            parent_id: Some("Clients".into()),
        },
        Folder {
            id: "INBOX.Travel".into(),
            name: "INBOX.Travel".into(),
            role: "".into(),
            parent_id: Some("INBOX".into()),
        },
    ];
    let imap_export = to_json(
        &[
            move_rule("IMAP slash", "INBOX", "Clients/2027"),
            move_rule("IMAP dot", "INBOX", "INBOX.Travel"),
        ],
        &imap_folders,
        &json!({}),
        false,
    );
    assert_eq!(
        imap_export["folders"]["Clients/2027"],
        json!({"name": "Clients/2027", "role": ""})
    );
    assert_eq!(
        imap_export["folders"]["INBOX.Travel"],
        json!({"name": "INBOX.Travel", "role": ""})
    );
    let imap_target = vec![
        Folder {
            id: "INBOX".into(),
            name: "Inbox".into(),
            role: "inbox".into(),
            parent_id: None,
        },
        Folder {
            id: "other-slash".into(),
            name: "Clients/2027".into(),
            role: "".into(),
            parent_id: None,
        },
        Folder {
            id: "other-dot".into(),
            name: "INBOX.Travel".into(),
            role: "".into(),
            parent_id: None,
        },
    ];
    let brought = with(&imap_target, true, |cx| from_json(&imap_export, cx)).unwrap();
    assert!(brought[0].gaps.is_empty());
    assert_eq!(brought[0].rule["actions"][0]["value"], "other-slash");
    assert!(brought[1].gaps.is_empty());
    assert_eq!(brought[1].rule["actions"][0]["value"], "other-dot");
}

#[test]
fn outlook_mounted_shared_mailbox_refs_never_retarget_personal_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "out",
            &json!({
                "id": "out",
                "email": "me@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "p-inbox", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "p-sales-proj", "name": "Sales / Projects", "role": "", "parentFolderId": ""},
                    {"id": "p-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
                    {"id": "v1:shared:m1:inbox", "name": "Sales / Inbox", "role": "inbox", "parentFolderId": "", "mailbox": "m1"},
                    {"id": "v1:shared:m1:proj", "name": "Sales / Projects", "role": "", "parentFolderId": "", "mailbox": "m1"},
                ]
            }),
        )
        .unwrap();
    store
        .save_item(
            "out",
            "Rules",
            json!({
                "name": "Mounted scope",
                "enabled": true,
                "folder": "v1:shared:m1:inbox",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "sales"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            }),
        )
        .unwrap();
    store
        .save_item(
            "out",
            "Rules",
            json!({
                "name": "Mounted move",
                "enabled": true,
                "folder": "v1:shared:m1:inbox",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "proj"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}, {"type": "move", "value": "v1:shared:m1:proj"}],
            }),
        )
        .unwrap();
    store
        .save_item("out", "Rules", move_rule("Personal", "p-inbox", "p-ship"))
        .unwrap();

    // 1. Export omits portable role/name/path metadata for mounted shared-mailbox IDs.
    let (text, left) = crate::jobs::export_rules(&store, "out", false)
        .unwrap()
        .unwrap();
    assert!(left.is_empty(), "{left:?}");
    let exported: Value = serde_json::from_str(&text).unwrap();
    assert!(exported["folders"].get("v1:shared:m1:inbox").is_none());
    assert!(exported["folders"].get("v1:shared:m1:proj").is_none());
    assert_eq!(
        exported["folders"]["p-inbox"],
        json!({"name": "Inbox", "role": "inbox"})
    );
    assert_eq!(
        exported["folders"]["p-ship"],
        json!({"name": "Shipping", "role": ""})
    );

    // Sieve export never writes mounted shared-mailbox rules into plain Sieve code.
    let (sieve_text, sieve_left) = crate::jobs::export_rules(&store, "out", true)
        .unwrap()
        .unwrap();
    assert!(!code(&sieve_text).contains("Sales / Projects"), "{sieve_text}");
    assert_eq!(sieve_left.len(), 2, "{sieve_left:?}");

    // 2. Re-import on the same account WITH mount m1 matches unique exact qualified IDs.
    let same_folders = super::super::folders(&store.config("out").unwrap());
    let brought = with_outlook(&same_folders, |cx| from_json(&exported, cx)).unwrap();
    let by_name = |n: &str| brought.iter().find(|b| b.name == n).unwrap();
    assert!(by_name("Mounted scope").gaps.is_empty());
    assert_eq!(by_name("Mounted scope").rule["folder"], "v1:shared:m1:inbox");
    assert!(by_name("Mounted move").gaps.is_empty());
    assert_eq!(
        by_name("Mounted move").rule["actions"][1]["value"],
        "v1:shared:m1:proj"
    );
    assert!(by_name("Personal").gaps.is_empty());

    // 3. Import WITHOUT mount m1 (even with personal Inbox and literal "Sales / Projects")
    // refuses both mounted rules whole and imports only Personal.
    store
        .save_config(
            "nomount",
            &json!({
                "id": "nomount",
                "email": "me@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "p-inbox", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "p-sales-proj", "name": "Sales / Projects", "role": "", "parentFolderId": ""},
                    {"id": "p-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
                ]
            }),
        )
        .unwrap();
    let report =
        crate::jobs::import_rules(&store, "nomount", text.as_bytes(), chrono::Utc::now()).unwrap();
    assert_eq!(report["added"], 1, "{report}");
    assert_eq!(report["left"].as_array().unwrap().len(), 2, "{report}");
    let saved = store.rules("nomount").unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0]["name"], "Personal");

    // 4. Previously exported file that DID carry role/path metadata for v1:shared:*
    // must still require the exact unique qualified ID and never retarget personal folders
    // on Outlook or IMAP.
    let legacy_mounted = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "v1:shared:m1:inbox": {"name": "Sales / Inbox", "role": "inbox"},
            "v1:shared:m1:proj": {
                "name": "Sales / Projects",
                "role": "",
                "path": ["Sales / Projects"],
                "topRole": ""
            },
        },
        "templates": {},
        "rules": [
            {
                "name": "Legacy mounted scope",
                "enabled": true,
                "folder": "v1:shared:m1:inbox",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
            {
                "name": "Legacy mounted move",
                "enabled": true,
                "folder": "v1:shared:m1:inbox",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "y"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}, {"type": "move", "value": "v1:shared:m1:proj"}],
            },
        ]
    });
    // With mount m1 present: matches exact unique qualified IDs.
    let brought = with_outlook(&same_folders, |cx| from_json(&legacy_mounted, cx)).unwrap();
    assert!(brought[0].gaps.is_empty());
    assert_eq!(brought[0].rule["folder"], "v1:shared:m1:inbox");
    assert!(brought[1].gaps.is_empty());
    assert_eq!(brought[1].rule["actions"][1]["value"], "v1:shared:m1:proj");

    // Without mount m1 on Outlook: both refused whole (never personal Inbox or "Sales / Projects").
    let nomount_folders = super::super::folders(&store.config("nomount").unwrap());
    let brought = with_outlook(&nomount_folders, |cx| from_json(&legacy_mounted, cx)).unwrap();
    assert!(brought[0].rule.is_null());
    assert!(brought[1].rule.is_null());

    // On IMAP: also refused whole (never personal INBOX or "Sales / Projects").
    let imap_folders = vec![
        Folder {
            id: "INBOX".into(),
            name: "Inbox".into(),
            role: "inbox".into(),
            parent_id: None,
        },
        Folder {
            id: "Sales / Projects".into(),
            name: "Sales / Projects".into(),
            role: "".into(),
            parent_id: None,
        },
    ];
    let brought = with(&imap_folders, true, |cx| from_json(&legacy_mounted, cx)).unwrap();
    assert!(brought[0].rule.is_null());
    assert!(brought[1].rule.is_null());
}

#[test]
fn outlook_mixed_action_rules_are_refused_whole_for_any_unresolved_folder() {
    let mixed_file = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "w-in": {"name": "Inbox", "role": "inbox"},
            "w-nested": {"name": "Clients / 2027", "role": "", "path": ["Clients", "2027"], "topRole": ""},
            "w-flat": {"name": "Clients / 2027", "role": "", "path": ["Clients / 2027"], "topRole": ""},
            "w-legacy-tree": {"name": "Legacy / Tree", "role": "", "path": ["Legacy", "Tree"], "topRole": ""},
            "w-gone": {"name": "Nowhere", "role": ""},
        },
        "templates": {},
        "rules": [
            {
                "name": "Mark and move nested",
                "enabled": true,
                "folder": "w-in",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "a"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}, {"type": "flag"}, {"type": "move", "value": "w-nested"}],
            },
            {
                "name": "Mark and copy pre-tree",
                "enabled": true,
                "folder": "w-in",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "b"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}, {"type": "copy", "value": "w-legacy-tree"}],
            },
            {
                "name": "Mark and move gone",
                "enabled": true,
                "folder": "w-in",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "c"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}, {"type": "move", "value": "w-gone"}],
            },
            {
                "name": "Mark and move flat",
                "enabled": true,
                "folder": "w-in",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "d"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}, {"type": "move", "value": "w-flat"}],
            },
        ]
    });

    // Outlook mailbox with literal "Clients / 2027" and pre-tree "Legacy / Tree" (no parentFolderId):
    // only "Mark and move flat" resolves; all three unresolved mixed-action rules are refused whole.
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "out",
            &json!({
                "id": "out",
                "email": "me@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "d-flat", "name": "Clients / 2027", "role": "", "parentFolderId": ""},
                    {"id": "d-pretree", "name": "Legacy / Tree", "role": ""},
                ]
            }),
        )
        .unwrap();
    let bytes = serde_json::to_vec(&mixed_file).unwrap();
    let report = crate::jobs::import_rules(&store, "out", &bytes, chrono::Utc::now()).unwrap();
    assert_eq!(report["added"], 1, "{report}");
    let saved = store.rules("out").unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0]["name"], "Mark and move flat");
    assert_eq!(saved[0]["actions"][1]["value"], "d-flat");

    let left = report["left"].as_array().unwrap();
    assert_eq!(left.len(), 3, "{left:?}");
    let names: Vec<&str> = left.iter().map(|e| e["label"].as_str().unwrap()).collect();
    assert_eq!(
        names,
        [
            "Mark and move nested",
            "Mark and copy pre-tree",
            "Mark and move gone"
        ]
    );
    let en = {
        let _en = ScopedLang::new(Lang::En);
        gap_text(&left[0]["gaps"][0], &|k| k.to_owned())
    };
    assert_eq!(en, "The folder Clients / 2027 wasn't found on this account");
    {
        let _ar = ScopedLang::new(Lang::Ar);
        let ar = gap_text(&left[0]["gaps"][0], &|k| k.to_owned());
        assert!(ar.contains("Clients / 2027"), "{ar}");
        assert_ne!(ar, en);
    }

    // Non-Outlook (IMAP) still preserves existing partial import for missing move alongside mark read.
    let imap_folders = vec![Folder {
        id: "INBOX".into(),
        name: "Inbox".into(),
        role: "inbox".into(),
        parent_id: None,
    }];
    let brought = with(&imap_folders, true, |cx| from_json(&mixed_file, cx)).unwrap();
    assert!(brought[2].rule.is_object());
    assert_eq!(brought[2].rule["actions"], json!([{"type": "mark read"}]));
    assert_eq!(brought[2].gaps[0]["t"], "folder");
}

#[test]
fn outlook_contradictory_duplicate_ids_are_rejected_on_import_and_export() {
    // 1. Contradictory duplicate leaf ID `x` (nested vs literal) + duplicate ancestor ID `f-clients`
    // + duplicate role ID `d-inbox`.
    let dup_leaf_folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
        outlook_folder("d-clients", "Clients", "", ""),
        outlook_folder("x", "Clients / 2027", "", "d-clients"),
        outlook_folder("x", "Clients / 2027", "", ""),
    ];
    let nested_absent_id = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "old-in": {"name": "Inbox", "role": "inbox"},
            "old-x": {"name": "Clients / 2027", "role": "", "path": ["Clients", "2027"], "topRole": ""},
        },
        "templates": {},
        "rules": [{
            "name": "Mixed to dup leaf",
            "enabled": true,
            "folder": "old-in",
            "mode": "all",
            "stop": false,
            "conditions": [{"field": "subject", "op": "contains", "value": "dup"}],
            "exceptions": [],
            "actions": [{"type": "mark read"}, {"type": "move", "value": "old-x"}],
        }]
    });
    let brought = with_outlook(&dup_leaf_folders, |cx| from_json(&nested_absent_id, cx)).unwrap();
    assert!(brought[0].rule.is_null(), "contradictory duplicate leaf ID must be rejected");
    assert_eq!(brought[0].gaps[0]["t"], "folder_ambiguous");

    // Matching source ID `x` is also rejected.
    let nested_same_id = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "d-in": {"name": "Inbox", "role": "inbox"},
            "x": {"name": "Clients / 2027", "role": "", "path": ["Clients", "2027"], "topRole": ""},
        },
        "templates": {},
        "rules": [move_rule("Same dup leaf", "d-in", "x")]
    });
    let brought = with_outlook(&dup_leaf_folders, |cx| from_json(&nested_same_id, cx)).unwrap();
    assert!(brought[0].rule.is_null());
    assert_eq!(brought[0].gaps[0]["t"], "folder_ambiguous");

    // Export skips rule referencing duplicate leaf ID `x` explicitly while exporting clean rules.
    let (exported, left) = export_json(
        &[
            move_rule("Dup leaf", "d-in", "x"),
            move_rule("Good", "d-in", "d-ship"),
        ],
        &dup_leaf_folders,
        &json!({}),
        true,
    );
    assert_eq!(exported["rules"].as_array().unwrap().len(), 1);
    assert_eq!(exported["rules"][0]["name"], "Good");
    assert!(exported["folders"].get("x").is_none());
    assert_eq!(left.len(), 1);
    assert_eq!(left[0].0, "Dup leaf");
    assert_eq!(left[0].1[0]["t"], "folder_ambiguous");

    // 2. Duplicate ancestor ID (`d-clients` appears twice, unique leaf `d-c27`).
    let dup_ancestor_folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
        outlook_folder("d-clients", "Clients", "", ""),
        outlook_folder("d-clients", "Other", "", ""),
        outlook_folder("d-c27", "Clients / 2027", "", "d-clients"),
    ];
    let brought = with_outlook(&dup_ancestor_folders, |cx| {
        from_json(&nested_absent_id, cx)
    })
    .unwrap();
    assert!(brought[0].rule.is_null(), "duplicate ancestor ID must be rejected on import");
    assert_eq!(brought[0].gaps[0]["t"], "folder_ambiguous");

    let same_child_file = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "d-in": {"name": "Inbox", "role": "inbox"},
            "d-c27": {"name": "Clients / 2027", "role": "", "path": ["Clients", "2027"], "topRole": ""},
        },
        "templates": {},
        "rules": [move_rule("Same child dup ancestor", "d-in", "d-c27")]
    });
    let brought =
        with_outlook(&dup_ancestor_folders, |cx| from_json(&same_child_file, cx)).unwrap();
    assert!(brought[0].rule.is_null());
    assert_eq!(brought[0].gaps[0]["t"], "folder_ambiguous");

    // Export through jobs::export_rules skips duplicate-ancestor rule explicitly.
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "dup",
            &json!({
                "id": "dup",
                "email": "me@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
                    {"id": "d-clients", "name": "Clients", "role": "", "parentFolderId": ""},
                    {"id": "d-clients", "name": "Other", "role": "", "parentFolderId": ""},
                    {"id": "d-c27", "name": "Clients / 2027", "role": "", "parentFolderId": "d-clients"},
                ]
            }),
        )
        .unwrap();
    store
        .save_item("dup", "Rules", move_rule("Dup ancestor", "d-in", "d-c27"))
        .unwrap();
    store
        .save_item("dup", "Rules", move_rule("Good", "d-in", "d-ship"))
        .unwrap();
    let (json_text, export_left) = crate::jobs::export_rules(&store, "dup", false)
        .unwrap()
        .unwrap();
    let parsed: Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(parsed["rules"].as_array().unwrap().len(), 1);
    assert_eq!(parsed["rules"][0]["name"], "Good");
    assert!(parsed["folders"].get("d-c27").is_none());
    assert_eq!(export_left.len(), 1);
    assert_eq!(export_left[0]["label"], "Dup ancestor");
    assert_eq!(export_left[0]["gaps"][0]["t"], "folder_ambiguous");

    // Sieve export also omits duplicate-ancestor rule from both script and embedded JSON.
    let (sieve_text, sieve_left) = crate::jobs::export_rules(&store, "dup", true)
        .unwrap()
        .unwrap();
    assert!(sieve_left.iter().any(|e| e["label"] == "Dup ancestor"));
    assert!(!code(&sieve_text).contains("Clients / 2027"));

    // 3. Contradictory duplicate role ID (one row role=inbox, another row same ID role="").
    let dup_role_folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-in", "NotInbox", "", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
    ];
    let role_file = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "old-in": {"name": "Inbox", "role": "inbox"},
            "old-ship": {"name": "Shipping", "role": ""},
        },
        "templates": {},
        "rules": [move_rule("Role dup", "old-in", "old-ship")]
    });
    let brought = with_outlook(&dup_role_folders, |cx| from_json(&role_file, cx)).unwrap();
    assert!(brought[0].rule.is_null());
    assert_eq!(brought[0].gaps[0]["t"], "folder_ambiguous");

    let (role_exported, role_left) = export_json(
        &[move_rule("Role dup export", "d-in", "d-ship")],
        &dup_role_folders,
        &json!({}),
        true,
    );
    assert!(role_exported["rules"].as_array().unwrap().is_empty());
    assert_eq!(role_left.len(), 1);
    assert_eq!(role_left[0].1[0]["t"], "folder_ambiguous");
}

#[test]
fn outlook_plain_and_edited_sieve_fail_closed_on_ambiguous_or_missing_folders() {
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "out",
            &json!({
                "id": "out",
                "email": "me@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "d-arch", "name": "الأرشيف", "role": "archive", "parentFolderId": ""},
                    {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
                    {"id": "d-sales-proj", "name": "Sales / Projects", "role": "", "parentFolderId": ""},
                    {"id": "d-clients", "name": "Clients", "role": "", "parentFolderId": ""},
                    {"id": "d-c27", "name": "Clients / 2027", "role": "", "parentFolderId": "d-clients"},
                    {"id": "d-flat-c27", "name": "Clients / 2027", "role": "", "parentFolderId": ""},
                    {"id": "dup-id", "name": "Dup", "role": "", "parentFolderId": ""},
                    {"id": "dup-id", "name": "DupOther", "role": "", "parentFolderId": ""},
                    {"id": "dup-par", "name": "Parent", "role": "", "parentFolderId": ""},
                    {"id": "dup-par", "name": "ParentOther", "role": "", "parentFolderId": ""},
                    {"id": "dup-child", "name": "Parent / Child", "role": "", "parentFolderId": "dup-par"},
                ]
            }),
        )
        .unwrap();

    // Plain Sieve with flag + fileinto must refuse the entire rule for path-like,
    // missing mounted, missing simple, or duplicate-ID destinations (never saving
    // a disabled mark-read partial rule or targeting personal "Sales / Projects").
    let unsafe_sieve = concat!(
        "require [\"fileinto\", \"imap4flags\"];\r\n",
        "if header :contains \"subject\" \"sales\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto \"Sales / Projects\";\r\n",
        "}\r\n",
        "if header :contains \"subject\" \"clients\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto \"Clients / 2027\";\r\n",
        "}\r\n",
        "if header :contains \"subject\" \"dots\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto \"INBOX.Travel\";\r\n",
        "}\r\n",
        "if header :contains \"subject\" \"mounted\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto \"v1:shared:m1:proj\";\r\n",
        "}\r\n",
        "if header :contains \"subject\" \"missing\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto \"Nowhere\";\r\n",
        "}\r\n",
        "if header :contains \"subject\" \"dupleaf\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto \"dup-id\";\r\n",
        "}\r\n",
        "if header :contains \"subject\" \"dupanc\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto \"dup-child\";\r\n",
        "}\r\n",
    );
    let report = crate::jobs::import_rules(
        &store,
        "out",
        unsafe_sieve.as_bytes(),
        chrono::Utc::now(),
    )
    .unwrap();
    assert_eq!(report["added"], 0, "{report}");
    assert!(store.rules("out").unwrap().is_empty());
    let left = report["left"].as_array().unwrap();
    assert_eq!(left.len(), 7, "{left:?}");
    assert_eq!(left[0]["gaps"][0]["t"], "folder_ambiguous");
    assert_eq!(left[1]["gaps"][0]["t"], "folder_ambiguous");
    assert_eq!(left[2]["gaps"][0]["t"], "folder_ambiguous");
    assert_eq!(left[3]["gaps"][0]["t"], "folder");
    assert_eq!(left[4]["gaps"][0]["t"], "folder");
    assert_eq!(left[5]["gaps"][0]["t"], "folder_ambiguous");
    assert_eq!(left[6]["gaps"][0]["t"], "folder_ambiguous");
    let en = {
        let _en = ScopedLang::new(Lang::En);
        gap_text(&left[0]["gaps"][0], &|k| k.to_owned())
    };
    assert_eq!(
        en,
        "The folder Sales / Projects couldn't be matched unambiguously on this account"
    );
    {
        let _ar = ScopedLang::new(Lang::Ar);
        let ar = gap_text(&left[0]["gaps"][0], &|k| k.to_owned());
        assert!(ar.contains("Sales / Projects"), "{ar}");
        assert_ne!(ar, en);
    }

    // Safe simple-name and unique localized role imports still succeed cleanly
    // when non-overlapping (mutually exclusive `if`/`elsif` chain).
    let safe_sieve = concat!(
        "require [\"fileinto\", \"imap4flags\"];\r\n",
        "if header :contains \"subject\" \"ship\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto \"Shipping\";\r\n",
        "} elsif header :contains \"subject\" \"old\" {\r\n",
        "  fileinto \"Archive\";\r\n",
        "}\r\n",
    );
    let report =
        crate::jobs::import_rules(&store, "out", safe_sieve.as_bytes(), chrono::Utc::now())
            .unwrap();
    assert_eq!(report["added"], 2, "{report}");
    assert_eq!(report["left"], json!([]));
    let rules = store.rules("out").unwrap();
    let ship = rules
        .iter()
        .find(|r| r["conditions"][0]["value"] == "ship")
        .unwrap();
    assert_eq!(
        ship["actions"],
        json!([{"type": "mark read"}, {"type": "move", "value": "d-ship"}])
    );
    let arch = rules
        .iter()
        .find(|r| r["conditions"][0]["value"] == "old")
        .unwrap();
    assert_eq!(arch["actions"], json!([{"type": "move", "value": "d-arch"}]));

    // Edited Bareed-exported Sieve (checksum mismatch falls back to plain Sieve)
    // must fail closed on a path-like fileinto instead of matching personal folders.
    let export_folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-clients", "Clients", "", ""),
        outlook_folder("d-c27", "Clients / 2027", "", "d-clients"),
    ];
    let (sieve_text, _) = to_sieve(
        &[move_rule("Year", "d-in", "d-c27")],
        &export_folders,
        &json!({}),
        false,
        true,
    );
    let edited = sieve_text.replace("\"Year\"", "\"Year edited\"");
    assert_ne!(edited, sieve_text);
    let out_folders = super::super::folders(&store.config("out").unwrap());
    let (_, brought) =
        with_outlook(&out_folders, |cx| read(edited.as_bytes(), "me@outlook.test", cx)).unwrap();
    assert_eq!(brought.len(), 1);
    assert!(brought[0].rule.is_null());
    assert_eq!(brought[0].gaps[0]["t"], "folder_ambiguous");

    // Role alias colliding with a custom folder of the same name fails closed.
    let colliding_archive = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-arch", "الأرشيف", "archive", ""),
        outlook_folder("d-custom-arch", "archive", "", ""),
    ];
    let arch_sieve = "require [\"fileinto\"];\r\nif header :contains \"subject\" \"a\" { fileinto \"Archive\"; }\r\n";
    let (_, brought) = with_outlook(&colliding_archive, |cx| {
        read(arch_sieve.as_bytes(), "me@outlook.test", cx)
    })
    .unwrap();
    assert!(brought[0].rule.is_null());
    assert_eq!(brought[0].gaps[0]["t"], "folder_ambiguous");
}

#[test]
fn outlook_sieve_permanent_delete_validates_destination_and_scope_before_discard() {
    let folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-trash", "Deleted Items", "trash", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
        outlook_folder("v1:shared:m1:trash", "Sales / Deleted Items", "trash", ""),
        outlook_folder("dup-trash", "Deleted Items", "trash", ""),
        outlook_folder("dup-trash", "Other", "", ""),
        outlook_folder("dup-par", "Parent", "", ""),
        outlook_folder("dup-par", "OtherParent", "", ""),
        outlook_folder("child-trash", "Parent / Trash", "trash", "dup-par"),
    ];
    let purge_rule = |name: &str, scope: Value, dest: &str| {
        json!({
            "name": name,
            "enabled": true,
            "folder": scope,
            "mode": "all",
            "stop": false,
            "conditions": [{"field": "subject", "op": "contains", "value": name}],
            "exceptions": [],
            "actions": [{"type": "move", "value": dest, "purgeAfterMove": true}],
        })
    };
    let rules = vec![
        purge_rule("Mounted trash", json!("d-in"), "v1:shared:m1:trash"),
        purge_rule("Dup trash", json!("d-in"), "dup-trash"),
        purge_rule("Dup ancestor trash", json!("d-in"), "child-trash"),
        purge_rule("Missing trash", json!("d-in"), "gone-trash"),
        purge_rule("Non-trash dest", json!("d-in"), "d-ship"),
        purge_rule("Malformed scope purge", json!(42), "d-trash"),
        purge_rule("Valid personal trash", json!("d-in"), "d-trash"),
    ];
    let (script, left) = to_sieve(&rules, &folders, &json!({}), false, true);
    let executable = code(&script);
    // Only "Valid personal trash" may emit executable `discard;`.
    assert_eq!(executable.matches("discard;").count(), 1, "{executable}");
    assert!(executable.contains("\"Valid personal trash\""), "{executable}");
    for unsafe_name in [
        "Mounted trash",
        "Dup trash",
        "Dup ancestor trash",
        "Missing trash",
        "Non-trash dest",
        "Malformed scope purge",
    ] {
        assert!(!executable.contains(unsafe_name), "{unsafe_name}\n{executable}");
        assert!(
            left.iter().any(|(n, _)| n == unsafe_name),
            "expected {unsafe_name} in left: {left:?}"
        );
    }
    assert_eq!(left.len(), 6, "{left:?}");

    // Embedded JSON is consistent: duplicate and malformed rules are omitted,
    // mounted trash has no portable folder metadata, and valid personal trash is kept.
    let (exported, json_left) = export_json(&rules, &folders, &json!({}), true);
    let exported_names: Vec<&str> = exported["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert!(!exported_names.contains(&"Dup trash"));
    assert!(!exported_names.contains(&"Dup ancestor trash"));
    assert!(!exported_names.contains(&"Malformed scope purge"));
    assert!(exported_names.contains(&"Valid personal trash"));
    assert!(exported["folders"].get("v1:shared:m1:trash").is_none());
    assert!(exported["folders"].get("dup-trash").is_none());
    assert!(exported["folders"].get("child-trash").is_none());
    assert_eq!(json_left.len(), 3, "{json_left:?}");
}

#[test]
fn outlook_malformed_explicit_scope_is_rejected_while_absent_and_null_preserved() {
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "out",
            &json!({
                "id": "out",
                "email": "me@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
                ]
            }),
        )
        .unwrap();

    let file = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "old-in": {"name": "Inbox", "role": "inbox"},
        },
        "templates": {},
        "rules": [
            {
                "name": "Numeric scope",
                "enabled": true,
                "folder": 42,
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "num"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
            {
                "name": "Bool scope",
                "enabled": true,
                "folder": true,
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "bool"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
            {
                "name": "Object scope",
                "enabled": true,
                "folder": {"id": "old-in"},
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "obj"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
            {
                "name": "Array scope",
                "enabled": true,
                "folder": ["old-in"],
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "arr"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
            {
                "name": "Numeric move value",
                "enabled": true,
                "folder": "old-in",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "mv"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}, {"type": "move", "value": 99}],
            },
            {
                "name": "Absent scope",
                "enabled": true,
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "absent"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
            {
                "name": "Null scope",
                "enabled": true,
                "folder": null,
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "null"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
            {
                "name": "Empty scope",
                "enabled": true,
                "folder": "",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "empty"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
            {
                "name": "Wildcard scope",
                "enabled": true,
                "folder": "*",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "star"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
        ]
    });

    let bytes = serde_json::to_vec(&file).unwrap();
    let report = crate::jobs::import_rules(&store, "out", &bytes, chrono::Utc::now()).unwrap();
    assert_eq!(report["added"], 4, "{report}");
    let saved = store.rules("out").unwrap();
    let saved_names: Vec<&str> = saved.iter().map(|r| r["name"].as_str().unwrap()).collect();
    for ok in ["Absent scope", "Null scope", "Empty scope", "Wildcard scope"] {
        assert!(saved_names.contains(&ok), "missing {ok}: {saved_names:?}");
    }
    let left = report["left"].as_array().unwrap();
    assert_eq!(left.len(), 5, "{left:?}");
    for bad in [
        "Numeric scope",
        "Bool scope",
        "Object scope",
        "Array scope",
        "Numeric move value",
    ] {
        let entry = left.iter().find(|e| e["label"] == bad).unwrap();
        assert_eq!(entry["gaps"][0]["t"], "folder_ambiguous", "{bad}");
    }

    // Export also refuses malformed explicit scope on Outlook.
    let out_folders = super::super::folders(&store.config("out").unwrap());
    let (exported, exp_left) = export_json(
        &[json!({
            "name": "Malformed export scope",
            "enabled": true,
            "folder": 42,
            "mode": "all",
            "stop": false,
            "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
            "exceptions": [],
            "actions": [{"type": "mark read"}],
        })],
        &out_folders,
        &json!({}),
        true,
    );
    assert!(exported["rules"].as_array().unwrap().is_empty());
    assert_eq!(exp_left.len(), 1);
    assert_eq!(exp_left[0].1[0]["t"], "folder_ambiguous");
}

#[test]
fn imap_literal_v1_shared_folder_names_are_preserved_without_outlook_fallback() {
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "imap1",
            &json!({
                "id": "imap1",
                "email": "me@imap.test",
                "provider": "imap",
                "folders": [
                    {"id": "INBOX", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "v1:shared:m1:proj", "name": "v1:shared:m1:proj", "role": "", "parentFolderId": ""},
                    {"id": "Sales / Projects", "name": "Sales / Projects", "role": "", "parentFolderId": ""},
                ]
            }),
        )
        .unwrap();
    store
        .save_item(
            "imap1",
            "Rules",
            move_rule("Real IMAP literal", "INBOX", "v1:shared:m1:proj"),
        )
        .unwrap();

    // 1. Real IMAP folder named "v1:shared:m1:proj" exports normally in JSON and Sieve.
    let (json_text, json_left) = crate::jobs::export_rules(&store, "imap1", false)
        .unwrap()
        .unwrap();
    assert!(json_left.is_empty());
    let exported: Value = serde_json::from_str(&json_text).unwrap();
    assert_eq!(
        exported["folders"]["v1:shared:m1:proj"],
        json!({"name": "v1:shared:m1:proj", "role": ""})
    );
    let (sieve_text, sieve_left) = crate::jobs::export_rules(&store, "imap1", true)
        .unwrap()
        .unwrap();
    assert!(sieve_left.is_empty(), "{sieve_left:?}");
    assert!(
        code(&sieve_text).contains("fileinto \"v1:shared:m1:proj\";"),
        "{sieve_text}"
    );

    // 2. Importing into another IMAP account with the same literal folder preserves it.
    let imap_folders = super::super::folders(&store.config("imap1").unwrap());
    let brought = with(&imap_folders, true, |cx| from_json(&exported, cx)).unwrap();
    assert!(brought[0].gaps.is_empty());
    assert_eq!(brought[0].rule["actions"][0]["value"], "v1:shared:m1:proj");

    // 3. Previously exported Outlook mounted records NEVER fall back to IMAP INBOX,
    // personal "Sales / Projects", or even a literal IMAP folder whose name disagrees.
    let mounted_outlook = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "v1:shared:m1:inbox": {"name": "Sales / Inbox", "role": "inbox"},
            "v1:shared:m1:proj": {"name": "Sales / Projects", "role": "", "path": ["Sales / Projects"], "topRole": ""},
        },
        "templates": {},
        "rules": [
            {
                "name": "Mounted Outlook inbox",
                "enabled": true,
                "folder": "v1:shared:m1:inbox",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "a"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
            {
                "name": "Mounted Outlook proj",
                "enabled": true,
                "folder": "INBOX",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "b"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}, {"type": "move", "value": "v1:shared:m1:proj"}],
            },
        ]
    });
    let brought = with(&imap_folders, true, |cx| from_json(&mounted_outlook, cx)).unwrap();
    assert!(brought[0].rule.is_null(), "mounted Outlook inbox must not fall back to IMAP INBOX");
    assert!(brought[1].rule.is_null(), "mounted Outlook proj must not match mismatched literal or personal folder");

    // 4. Newly exported Outlook mounted move (which deliberately omits folders[id] metadata)
    // must NOT match a literal IMAP folder named "v1:shared:m1:proj" without affirmative metadata.
    let outlook_mounted_folders = vec![
        outlook_folder("p-in", "Inbox", "inbox", ""),
        outlook_folder("v1:shared:m1:proj", "Sales / Projects", "", ""),
    ];
    let outlook_mounted_export = to_json(
        &[move_rule("Outlook mounted", "p-in", "v1:shared:m1:proj")],
        &outlook_mounted_folders,
        &json!({}),
        true,
    );
    assert!(outlook_mounted_export["folders"]
        .get("v1:shared:m1:proj")
        .is_none());
    let brought = with(&imap_folders, true, |cx| {
        from_json(&outlook_mounted_export, cx)
    })
    .unwrap();
    assert!(
        brought[0].rule.is_null(),
        "absent-metadata mounted Outlook ref must never retarget literal IMAP folder"
    );

    // Outlook-shaped metadata (carrying path/topRole) is also refused on IMAP even if name matches.
    let outlook_path_meta = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "INBOX": {"name": "Inbox", "role": "inbox"},
            "v1:shared:m1:proj": {
                "name": "v1:shared:m1:proj",
                "role": "",
                "path": ["v1:shared:m1:proj"],
                "topRole": ""
            },
        },
        "templates": {},
        "rules": [move_rule("Outlook path meta", "INBOX", "v1:shared:m1:proj")]
    });
    let brought = with(&imap_folders, true, |cx| from_json(&outlook_path_meta, cx)).unwrap();
    assert!(brought[0].rule.is_null());
}

#[test]
fn outlook_sieve_refuses_copy_multiple_unsupported_fileinto_and_exact_alias_collisions() {
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "out",
            &json!({
                "id": "out",
                "email": "me@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "d-arch", "name": "الأرشيف", "role": "archive", "parentFolderId": ""},
                    {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
                    {"id": "d-sales-proj", "name": "Sales / Projects", "role": "", "parentFolderId": ""},
                ]
            }),
        )
        .unwrap();

    // Every :copy, second fileinto, variable fileinto, or unknown-tag fileinto
    // alongside addflag must refuse the entire rule (never saving a partial rule).
    let mixed_sieve = concat!(
        "require [\"fileinto\", \"copy\", \"imap4flags\", \"variables\"];\r\n",
        "if header :contains \"subject\" \"copy-ambig\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto :copy \"Sales / Projects\";\r\n",
        "}\r\n",
        "if header :contains \"subject\" \"copy-missing\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto :copy \"Nowhere\";\r\n",
        "}\r\n",
        "if header :contains \"subject\" \"copy-valid\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto :copy \"Shipping\";\r\n",
        "}\r\n",
        "if header :contains \"subject\" \"second-ambig\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto \"Shipping\";\r\n",
        "  fileinto \"Sales / Projects\";\r\n",
        "}\r\n",
        "if header :contains \"subject\" \"second-valid\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto \"Shipping\";\r\n",
        "  fileinto \"Archive\";\r\n",
        "}\r\n",
        "if header :contains \"subject\" \"var-fileinto\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto \"${dest}\";\r\n",
        "}\r\n",
        "if header :contains \"subject\" \"tag-fileinto\" {\r\n",
        "  addflag \"\\\\Seen\";\r\n",
        "  fileinto :flags \"\\\\Seen\" \"Shipping\";\r\n",
        "}\r\n",
    );
    let report =
        crate::jobs::import_rules(&store, "out", mixed_sieve.as_bytes(), chrono::Utc::now())
            .unwrap();
    assert_eq!(report["added"], 0, "{report}");
    assert!(store.rules("out").unwrap().is_empty());
    let left = report["left"].as_array().unwrap();
    assert_eq!(left.len(), 7, "{left:?}");
    assert_eq!(left[0]["gaps"][0]["t"], "folder_ambiguous");
    assert_eq!(left[1]["gaps"][0]["t"], "folder");
    assert_eq!(left[2]["gaps"][0]["t"], "unavailable");
    assert_eq!(left[3]["gaps"][0]["t"], "folder_ambiguous");
    assert_eq!(left[4]["gaps"][0]["t"], "unavailable");
    assert_eq!(left[5]["gaps"][0]["t"], "unavailable");
    assert_eq!(left[6]["gaps"][0]["t"], "unavailable");

    // Exact-case AND differently-cased custom folder collisions against localized
    // standard roles must ALL refuse as ambiguous (never silently selecting the custom folder).
    let exact_archive_collision = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-arch", "الأرشيف", "archive", ""),
        outlook_folder("d-custom-arch", "Archive", "", ""),
    ];
    for target in ["Archive", "archive", "ARCHIVE"] {
        let script = format!(
            "require [\"fileinto\", \"imap4flags\"];\r\nif header :contains \"subject\" \"a\" {{ addflag \"\\\\Seen\"; fileinto \"{target}\"; }}\r\n"
        );
        let (_, brought) = with_outlook(&exact_archive_collision, |cx| {
            read(script.as_bytes(), "me@outlook.test", cx)
        })
        .unwrap();
        assert!(brought[0].rule.is_null(), "target {target} must be refused");
        assert_eq!(brought[0].gaps[0]["t"], "folder_ambiguous", "{target}");
    }

    let exact_inbox_collision = vec![
        outlook_folder("d-in", "Posteingang", "inbox", ""),
        outlook_folder("d-custom-in", "Inbox", "", ""),
    ];
    let in_script = "require [\"fileinto\"];\r\nif header :contains \"subject\" \"i\" { fileinto \"Inbox\"; }\r\n";
    let (_, brought) = with_outlook(&exact_inbox_collision, |cx| {
        read(in_script.as_bytes(), "me@outlook.test", cx)
    })
    .unwrap();
    assert!(brought[0].rule.is_null());
    assert_eq!(brought[0].gaps[0]["t"], "folder_ambiguous");

    // Differently-cased custom siblings also refuse as ambiguous.
    let cased_siblings = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-s1", "Shipping", "", ""),
        outlook_folder("d-s2", "shipping", "", ""),
    ];
    let ship_script = "require [\"fileinto\"];\r\nif header :contains \"subject\" \"s\" { fileinto \"Shipping\"; }\r\n";
    let (_, brought) = with_outlook(&cased_siblings, |cx| {
        read(ship_script.as_bytes(), "me@outlook.test", cx)
    })
    .unwrap();
    assert!(brought[0].rule.is_null());
    assert_eq!(brought[0].gaps[0]["t"], "folder_ambiguous");
}

#[test]
fn outlook_malformed_legacy_sweep_and_whitespace_scopes_are_rejected_including_purge() {
    let folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-trash", "Deleted Items", "trash", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
    ];

    // 1. JSON import refuses whitespace-only scope, malformed legacy sweep.folder (numeric
    // and whitespace-only), and malformed sweep.destination while keeping valid legacy sweeps.
    let file = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "d-in": {"name": "Inbox", "role": "inbox"},
            "d-trash": {"name": "Deleted Items", "role": "trash"},
            "d-ship": {"name": "Shipping", "role": ""},
        },
        "templates": {},
        "rules": [
            {
                "name": "Whitespace scope",
                "enabled": true,
                "folder": "   ",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "ws"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
            {
                "name": "Legacy numeric sweep folder",
                "enabled": true,
                "sweep": {"sender": "a@example.test", "folder": 42, "scope": "All messages", "destination": "d-trash"},
            },
            {
                "name": "Legacy whitespace sweep folder",
                "enabled": true,
                "sweep": {"sender": "b@example.test", "folder": "   ", "scope": "All messages", "destination": "d-trash"},
            },
            {
                "name": "Legacy numeric sweep dest",
                "enabled": true,
                "sweep": {"sender": "c@example.test", "folder": "d-in", "scope": "All messages", "destination": 7},
            },
            {
                "name": "Valid legacy sweep with folder",
                "enabled": true,
                "sweep": {"sender": "d@example.test", "folder": "d-in", "scope": "All messages", "destination": "d-ship"},
            },
            {
                "name": "Valid legacy sweep absent folder",
                "enabled": true,
                "sweep": {"sender": "e@example.test", "scope": "All messages", "destination": "d-ship"},
            },
        ]
    });
    let brought = with_outlook(&folders, |cx| from_json(&file, cx)).unwrap();
    for i in 0..4 {
        assert!(brought[i].rule.is_null(), "{} must be refused", brought[i].name);
        assert_eq!(brought[i].gaps[0]["t"], "folder_ambiguous", "{}", brought[i].name);
    }
    assert!(brought[4].gaps.is_empty() && brought[4].rule.is_object());
    assert_eq!(brought[4].rule["folder"], "d-in");
    assert_eq!(brought[4].rule["actions"][0]["value"], "d-ship");
    assert!(brought[5].gaps.is_empty() && brought[5].rule.is_object());
    assert_eq!(brought[5].rule["actions"][0]["value"], "d-ship");

    // 2. Permanent-delete Sieve export refuses whitespace-only scope, malformed legacy
    // sweep.folder (numeric & whitespace-only), and wildcard "*" scope BEFORE emitting `discard;`.
    let rules = vec![
        json!({
            "name": "Whitespace scope purge",
            "enabled": true,
            "folder": "   ",
            "mode": "all",
            "stop": false,
            "conditions": [{"field": "subject", "op": "contains", "value": "ws-purge"}],
            "exceptions": [],
            "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
        }),
        json!({
            "name": "Legacy numeric sweep purge",
            "enabled": true,
            "sweep": {"sender": "a@example.test", "folder": 42, "scope": "All messages", "destination": "d-trash"},
            "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
        }),
        json!({
            "name": "Legacy whitespace sweep purge",
            "enabled": true,
            "sweep": {"sender": "b@example.test", "folder": "   ", "scope": "All messages", "destination": "d-trash"},
            "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
        }),
        json!({
            "name": "All folders purge",
            "enabled": true,
            "folder": "*",
            "mode": "all",
            "stop": false,
            "conditions": [{"field": "subject", "op": "contains", "value": "all-purge"}],
            "exceptions": [],
            "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
        }),
        json!({
            "name": "Valid inbox purge",
            "enabled": true,
            "folder": "d-in",
            "mode": "all",
            "stop": false,
            "conditions": [{"field": "subject", "op": "contains", "value": "ok-purge"}],
            "exceptions": [],
            "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
        }),
    ];
    let (script, sieve_left) = to_sieve(&rules, &folders, &json!({}), false, true);
    let executable = code(&script);
    assert_eq!(executable.matches("discard;").count(), 1, "{executable}");
    assert!(executable.contains("\"ok-purge\""), "{executable}");
    for bad in ["ws-purge", "a@example.test", "b@example.test", "all-purge"] {
        assert!(!executable.contains(bad), "{bad}\n{executable}");
    }
    assert_eq!(sieve_left.len(), 4, "{sieve_left:?}");

    let (exported, json_left) = export_json(&rules, &folders, &json!({}), true);
    let exported_names: Vec<&str> = exported["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["name"].as_str().unwrap())
        .collect();
    assert_eq!(exported_names, ["All folders purge", "Valid inbox purge"]);
    assert_eq!(json_left.len(), 3, "{json_left:?}");
}

#[test]
fn outlook_nested_sieve_fileinto_fails_closed_while_imap_mapping_stays_intact() {
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "out",
            &json!({
                "id": "out",
                "email": "me@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
                    {"id": "d-lit", "name": "Sales / Projects", "role": "", "parentFolderId": ""},
                ]
            }),
        )
        .unwrap();
    store
        .save_config(
            "imap1",
            &json!({
                "id": "imap1",
                "email": "me@imap.test",
                "provider": "imap",
                "folders": [
                    {"id": "INBOX", "name": "INBOX", "role": "inbox"},
                    {"id": "Shipping", "name": "Shipping", "role": ""},
                ]
            }),
        )
        .unwrap();

    // Every unsupported nested command containing `fileinto` (nested `if`, `elsif`,
    // `else`, deeper nesting, extension block, or block-attached `fileinto`) must
    // refuse the whole rule on Outlook so preceding `addflag` never survives as a
    // disabled partial rule, while a valid flat mixed script still imports cleanly.
    let nested_cases = [
        "require [\"fileinto\", \"imap4flags\"];\r\nif header :contains \"subject\" \"n1\" { addflag \"\\\\Seen\"; if true { fileinto \"Nowhere\"; } }\r\n",
        "require [\"fileinto\", \"imap4flags\"];\r\nif header :contains \"subject\" \"n2\" { addflag \"\\\\Seen\"; if false { keep; } elsif true { fileinto \"Sales / Projects\"; } else { keep; } }\r\n",
        "require [\"fileinto\", \"imap4flags\"];\r\nif header :contains \"subject\" \"n3\" { addflag \"\\\\Seen\"; if false { keep; } else { fileinto \"Shipping\"; } }\r\n",
        "require [\"fileinto\", \"imap4flags\"];\r\nif header :contains \"subject\" \"n4\" { addflag \"\\\\Seen\"; if true { if true { fileinto \"Shipping\"; } } }\r\n",
        "require [\"fileinto\", \"imap4flags\"];\r\nif header :contains \"subject\" \"n5\" { addflag \"\\\\Seen\"; foreverypart { fileinto \"Shipping\"; } }\r\n",
        "require [\"fileinto\", \"imap4flags\"];\r\nif header :contains \"subject\" \"n6\" { addflag \"\\\\Seen\"; fileinto \"Shipping\" { fileinto \"Nowhere\"; } }\r\n",
    ];
    for script in nested_cases {
        let out_report = crate::jobs::import_rules(
            &store,
            "out",
            script.as_bytes(),
            chrono::Utc::now(),
        )
        .unwrap();
        assert_eq!(out_report["added"], 0, "{script}\n{out_report}");
        let out_left = out_report["left"].as_array().unwrap();
        assert_eq!(out_left.len(), 1, "{script}\n{out_left:?}");
        let gaps = out_left[0]["gaps"].as_array().unwrap();
        assert!(
            gaps.iter().any(|g| g["t"] == "unavailable"),
            "expected unavailable gap in {script} => {out_left:?}"
        );
    }
    assert!(store.rules("out").unwrap().is_empty());

    let flat_script = "require [\"fileinto\", \"imap4flags\"];\r\nif header :contains \"subject\" \"ok-flat\" { addflag \"\\\\Seen\"; fileinto \"Shipping\"; }\r\n";
    let flat_report = crate::jobs::import_rules(
        &store,
        "out",
        flat_script.as_bytes(),
        chrono::Utc::now(),
    )
    .unwrap();
    assert_eq!(flat_report["added"], 1, "{flat_report}");
    assert_eq!(flat_report["off"], 0, "{flat_report}");
    let out_saved = store.rules("out").unwrap();
    assert_eq!(out_saved.len(), 1, "{out_saved:?}");
    assert_eq!(out_saved[0]["enabled"], true);
    assert_eq!(out_saved[0]["conditions"][0]["value"], "ok-flat");
    assert_eq!(out_saved[0]["actions"][0]["type"], "mark read");
    assert_eq!(out_saved[0]["actions"][1]["type"], "move");
    assert_eq!(out_saved[0]["actions"][1]["value"], "d-ship");

    // Valid IMAP mappings (including partial mapping of nested `if` alongside
    // `addflag` and full mapping of flat `fileinto`) must stay intact.
    let imap_script = concat!(
        "require [\"fileinto\", \"imap4flags\"];\r\n",
        "if header :contains \"subject\" \"n1\" { addflag \"\\\\Seen\"; if true { fileinto \"Nowhere\"; } }\r\n",
        "if header :contains \"subject\" \"imap-ok\" { addflag \"\\\\Seen\"; fileinto \"Shipping\"; }\r\n",
    );
    let imap_report = crate::jobs::import_rules(
        &store,
        "imap1",
        imap_script.as_bytes(),
        chrono::Utc::now(),
    )
    .unwrap();
    assert_eq!(imap_report["added"], 2, "{imap_report}");
    assert_eq!(imap_report["off"], 1, "{imap_report}");
    let imap_saved = store.rules("imap1").unwrap();
    assert_eq!(imap_saved.len(), 2, "{imap_saved:?}");
    let imap_partial = imap_saved
        .iter()
        .find(|r| r["conditions"][0]["value"] == "n1")
        .unwrap();
    assert_eq!(imap_partial["enabled"], false);
    assert_eq!(imap_partial["actions"], json!([{"type": "mark read"}]));
    let imap_full = imap_saved
        .iter()
        .find(|r| r["conditions"][0]["value"] == "imap-ok")
        .unwrap();
    assert_eq!(imap_full["enabled"], true);
    assert_eq!(imap_full["actions"][1]["value"], "Shipping");
}

#[test]
fn saved_store_reopen_preserves_malformed_legacy_sweeps_and_blocks_execution_and_export() {
    let dir = tempfile::tempdir().unwrap();
    let config = json!({
        "id": "out",
        "email": "me@outlook.test",
        "provider": "outlook",
        "folders": [
            {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
            {"id": "d-other", "name": "Newsletters", "role": "", "parentFolderId": ""},
            {"id": "d-trash", "name": "Deleted Items", "role": "trash", "parentFolderId": ""},
            {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
        ]
    });
    let raw_bad_num = json!({
        "id": "r-bad-num",
        "name": "Legacy numeric sweep purge",
        "enabled": true,
        "stop": true,
        "sweep": {"sender": "num@example.test", "folder": 42, "scope": "All messages", "destination": "d-trash"},
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let raw_bad_ws = json!({
        "id": "r-bad-ws",
        "name": "Legacy whitespace sweep purge",
        "enabled": true,
        "sweep": {"sender": "ws@example.test", "folder": "   ", "scope": "All messages", "destination": "d-trash"},
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let raw_bad_dest = json!({
        "id": "r-bad-dest",
        "name": "Legacy numeric sweep dest",
        "enabled": true,
        "sweep": {"sender": "dest@example.test", "folder": "d-in", "scope": "All messages", "destination": 7},
    });
    let raw_bad_ord = json!({
        "id": "r-bad-ord",
        "name": "Whitespace ordinary purge",
        "enabled": true,
        "stop": true,
        "folder": "   ",
        "mode": "all",
        "conditions": [{"field": "sender", "op": "equals", "value": "ord@example.test"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let raw_ok_scoped = json!({
        "id": "r-ok-scoped",
        "enabled": true,
        "sweep": {"sender": "ok@example.test", "folder": "d-in", "scope": "All messages", "destination": "d-ship"},
    });
    let raw_ok_absent = json!({
        "id": "r-ok-absent",
        "enabled": true,
        "sweep": {"sender": "ok2@example.test", "scope": "All messages", "destination": "d-ship"},
    });

    {
        let store = crate::store::Store::open(dir.path()).unwrap();
        store.save_config("out", &config).unwrap();
        for rule in [
            &raw_bad_num,
            &raw_bad_ws,
            &raw_bad_dest,
            &raw_bad_ord,
            &raw_ok_scoped,
            &raw_ok_absent,
        ] {
            store.save_item("out", "Rules", rule.clone()).unwrap();
        }
    }

    // First reopen runs startup sweep migration; second reopen verifies repeated reopen safety.
    {
        let store = crate::store::Store::open(dir.path()).unwrap();
        let after_first = store.rules("out").unwrap();
        assert_eq!(after_first.len(), 6);
    }
    let store = crate::store::Store::open(dir.path()).unwrap();
    let persisted = store.rules("out").unwrap();
    assert_eq!(persisted.len(), 6);
    let by_id = |id: &str| {
        persisted
            .iter()
            .find(|r| r["id"] == id)
            .unwrap_or_else(|| panic!("missing rule {id}"))
    };

    // Malformed legacy sweeps and malformed scopes are preserved intact, never widened.
    let bad_num = by_id("r-bad-num");
    assert_eq!(bad_num["sweep"]["folder"], 42);
    assert_eq!(bad_num["actions"][0]["purgeAfterMove"], true);
    assert!(bad_num.get("sweepRule").is_none());

    let bad_ws = by_id("r-bad-ws");
    assert_eq!(bad_ws["sweep"]["folder"], "   ");
    assert_eq!(bad_ws["actions"][0]["purgeAfterMove"], true);
    assert!(bad_ws.get("sweepRule").is_none());

    let bad_dest = by_id("r-bad-dest");
    assert_eq!(bad_dest["sweep"]["destination"], 7);
    assert!(bad_dest.get("sweepRule").is_none());

    let bad_ord = by_id("r-bad-ord");
    assert_eq!(bad_ord["folder"], "   ");

    // Valid legacy sweeps migrate cleanly and survive repeated reopen intact.
    let ok_scoped = by_id("r-ok-scoped");
    assert_eq!(ok_scoped["sweepRule"], true);
    assert!(ok_scoped.get("sweep").is_none());
    assert_eq!(ok_scoped["folder"], "d-in");
    assert_eq!(ok_scoped["actions"][0]["value"], "d-ship");

    let ok_absent = by_id("r-ok-absent");
    assert_eq!(ok_absent["sweepRule"], true);
    assert!(ok_absent.get("sweep").is_none());
    assert_eq!(ok_absent["actions"][0]["value"], "d-ship");

    // Seed synthetic messages and verify runtime execution never runs malformed rules.
    let mk_msg = |folder: &str, sender: &str, subj: &str| {
        json!({
            "folder": folder,
            "subject": subj,
            "isRead": false,
            "receivedDateTime": "2026-12-01T09:00:00Z",
            "from": {"emailAddress": {"name": "Sender", "address": sender}},
        })
    };
    let seeded = [
        ("m-num-in", "d-in", "num@example.test", "Num inbox"),
        ("m-num-other", "d-other", "num@example.test", "Num other"),
        ("m-ws-in", "d-in", "ws@example.test", "Ws inbox"),
        ("m-dest-in", "d-in", "dest@example.test", "Dest inbox"),
        ("m-ord-in", "d-in", "ord@example.test", "Ord inbox"),
        ("m-ok-in", "d-in", "ok@example.test", "Ok inbox"),
        ("m-ok-other", "d-other", "ok@example.test", "Ok other"),
        ("m-ok2-in", "d-in", "ok2@example.test", "Ok2 inbox"),
    ];
    for (id, folder, sender, subj) in seeded {
        store
            .ingest("out", id, mk_msg(folder, sender, subj), &[])
            .unwrap();
    }

    let now = 1_800_000_000_000_000i64;
    for bad in [bad_num, bad_ws, bad_dest, bad_ord] {
        assert!(!crate::rules::applies_in(&config, bad, "d-in"), "{bad}");
        assert!(!crate::rules::applies_in(&config, bad, ""), "{bad}");
        assert!(
            crate::store::Store::rule_folders(&config, bad, None, None).is_empty(),
            "{bad}"
        );
        assert!(
            crate::store::Store::rule_folders(&config, bad, Some("d-in"), None).is_empty(),
            "{bad}"
        );
        assert!(
            store
                .rule_matches("out", bad, None, None, None, None, now)
                .unwrap()
                .is_empty(),
            "{bad}"
        );
        assert!(
            store
                .rule_matches("out", bad, Some("d-in"), None, None, None, now)
                .unwrap()
                .is_empty(),
            "{bad}"
        );
        assert_eq!(
            store
                .run_rule_now("out", bad, None, None, None, None, now)
                .unwrap(),
            0,
            "{bad}"
        );
        assert_eq!(
            store
                .run_rule_now("out", bad, Some("d-in"), None, None, None, now)
                .unwrap(),
            0,
            "{bad}"
        );
    }

    // A malformed rule with `stop: true` must neither match nor stop valid rules after it.
    let valid_after = json!({
        "id": "r-valid-after",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "conditions": [{"field": "sender", "op": "equals", "value": "ord@example.test"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let ord_msg = store.record("out", "Mail", "m-ord-in").unwrap();
    let ordered_rules = [bad_ord.clone(), valid_after];
    let matched_after = crate::rules::matched_rules_in(&config, &ordered_rules, &ord_msg);
    assert_eq!(matched_after.len(), 1);
    assert_eq!(matched_after[0].rule["id"], "r-valid-after");

    // Full store passes (`run_rules` and `run_sweeps`) leave malformed targets untouched
    // while executing valid migrated legacy sweeps within their true scope.
    store.run_rules("out", "d-in").unwrap();
    store.run_sweeps("out", now).unwrap();
    assert_eq!(store.record("out", "Mail", "m-num-in").unwrap()["folder"], "d-in");
    assert_eq!(store.record("out", "Mail", "m-num-other").unwrap()["folder"], "d-other");
    assert_eq!(store.record("out", "Mail", "m-ws-in").unwrap()["folder"], "d-in");
    assert_eq!(store.record("out", "Mail", "m-dest-in").unwrap()["folder"], "d-in");
    assert_eq!(store.record("out", "Mail", "m-ord-in").unwrap()["folder"], "d-in");
    for id in ["m-num-in", "m-num-other", "m-ws-in", "m-dest-in", "m-ord-in"] {
        let msg = store.record("out", "Mail", id).unwrap();
        assert!(msg["pendingPurge"].is_null(), "{id} must not be purged: {msg}");
    }
    assert_eq!(store.record("out", "Mail", "m-ok-in").unwrap()["folder"], "d-ship");
    assert_eq!(store.record("out", "Mail", "m-ok-other").unwrap()["folder"], "d-other");
    assert_eq!(store.record("out", "Mail", "m-ok2-in").unwrap()["folder"], "d-ship");

    // Export safety after repeated reopen: neither JSON nor Sieve emits malformed rules
    // or executable `discard;`, and embedded Sieve JSON matches the clean exported set.
    let (json_text, json_left) = crate::jobs::export_rules(&store, "out", false)
        .unwrap()
        .unwrap();
    let exported: Value = serde_json::from_str(&json_text).unwrap();
    let exported_rules = exported["rules"].as_array().unwrap();
    assert_eq!(exported_rules.len(), 2, "{exported_rules:?}");
    assert_eq!(json_left.len(), 4, "{json_left:?}");
    for entry in &json_left {
        assert_eq!(entry["gaps"][0]["t"], "folder_ambiguous", "{entry}");
    }

    let (sieve_text, sieve_left) = crate::jobs::export_rules(&store, "out", true)
        .unwrap()
        .unwrap();
    let executable = code(&sieve_text);
    assert!(!executable.contains("discard;"), "{executable}");
    for forbidden in [
        "num@example.test",
        "ws@example.test",
        "dest@example.test",
        "ord@example.test",
    ] {
        assert!(!executable.contains(forbidden), "{forbidden}\n{executable}");
    }
    assert!(executable.contains("ok@example.test"), "{executable}");
    assert!(executable.contains("ok2@example.test"), "{executable}");
    assert_eq!(sieve_left.len(), 4, "{sieve_left:?}");

    let out_folders = super::super::folders(&store.config("out").unwrap());
    let (kind, roundtripped) = with_outlook(&out_folders, |cx| {
        read(sieve_text.as_bytes(), "me@outlook.test", cx)
    })
    .unwrap();
    assert_eq!(kind, Kind::Sieve);
    assert_eq!(roundtripped.len(), 2, "{roundtripped:?}");
    assert!(roundtripped.iter().all(|b| b.rule.is_object() && b.gaps.is_empty()));

    // JSON import into a fresh account also rejects raw malformed legacy sweeps while
    // importing valid legacy sweeps intact.
    store
        .save_config(
            "out2",
            &json!({
                "id": "out2",
                "email": "me2@outlook.test",
                "provider": "outlook",
                "folders": config["folders"],
            }),
        )
        .unwrap();
    let import_payload = serde_json::to_vec(&json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "d-in": {"name": "Inbox", "role": "inbox"},
            "d-trash": {"name": "Deleted Items", "role": "trash"},
            "d-ship": {"name": "Shipping", "role": ""},
        },
        "templates": {},
        "rules": [
            raw_bad_num,
            raw_bad_ws,
            raw_bad_dest,
            raw_bad_ord,
            raw_ok_scoped,
            raw_ok_absent,
        ],
    }))
    .unwrap();
    let imp = crate::jobs::import_rules(&store, "out2", &import_payload, chrono::Utc::now())
        .unwrap();
    assert_eq!(imp["added"], 2, "{imp}");
    // Because earlier enabled `stop: true` rules (`raw_bad_num`, `raw_bad_ord`) were refused,
    // subsequent valid rules are conservatively imported disabled with a `stopped` gap.
    assert_eq!(imp["off"], 2, "{imp}");
    assert_eq!(imp["left"].as_array().unwrap().len(), 6, "{imp}");
    let out2_rules = store.rules("out2").unwrap();
    assert_eq!(out2_rules.len(), 2, "{out2_rules:?}");
    assert!(out2_rules.iter().all(|r| r["enabled"] == false));
    assert!(out2_rules
        .iter()
        .all(|r| r["source"]["gaps"][0]["t"] == "stopped"));
}

#[test]
fn outlook_explicit_keep_with_fileinto_fails_closed_while_imap_is_preserved() {
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "out",
            &json!({
                "id": "out",
                "email": "me@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
                    {"id": "d-sales-proj", "name": "Sales / Projects", "role": "", "parentFolderId": ""},
                ]
            }),
        )
        .unwrap();
    store
        .save_config(
            "imap1",
            &json!({
                "id": "imap1",
                "email": "me@imap.test",
                "provider": "imap",
                "folders": [
                    {"id": "INBOX", "name": "INBOX", "role": "inbox"},
                    {"id": "Shipping", "name": "Shipping", "role": ""},
                ]
            }),
        )
        .unwrap();

    // Explicit `keep;` combined with `fileinto` in either order (with or without
    // `addflag` / tags) must refuse the whole rule on Outlook rather than
    // converting into a destructive move or partial flag-only rule. Standalone
    // `addflag + keep` and unreachable `keep` after `stop` remain supported in
    // independent scripts.
    let refused_keep_cases = [
        (
            "require [\"fileinto\"];\r\nif header :contains \"subject\" \"k1\" { keep; fileinto \"Shipping\"; }\r\n",
            "unavailable",
        ),
        (
            "require [\"fileinto\"];\r\nif header :contains \"subject\" \"k2\" { fileinto \"Shipping\"; keep; }\r\n",
            "unavailable",
        ),
        (
            "require [\"fileinto\", \"imap4flags\"];\r\nif header :contains \"subject\" \"k3\" { addflag \"\\\\Seen\"; keep; fileinto \"Shipping\"; }\r\n",
            "unavailable",
        ),
        (
            "require [\"fileinto\", \"imap4flags\"];\r\nif header :contains \"subject\" \"k4\" { addflag \"\\\\Seen\"; fileinto \"Shipping\"; keep; }\r\n",
            "unavailable",
        ),
        (
            "require [\"fileinto\", \"imap4flags\"];\r\nif header :contains \"subject\" \"k5\" { keep :flags \"\\\\Seen\"; fileinto \"Shipping\"; }\r\n",
            "unavailable",
        ),
        (
            "require [\"fileinto\"];\r\nif header :contains \"subject\" \"k6\" { keep; fileinto \"Sales / Projects\"; }\r\n",
            "folder_ambiguous",
        ),
        (
            "require [\"fileinto\"];\r\nif header :contains \"subject\" \"k7\" { keep; fileinto \"Nowhere\"; }\r\n",
            "folder",
        ),
    ];
    for (script, expected_gap) in refused_keep_cases {
        let rep = crate::jobs::import_rules(&store, "out", script.as_bytes(), chrono::Utc::now())
            .unwrap();
        assert_eq!(rep["added"], 0, "{script}\n{rep}");
        let left = rep["left"].as_array().unwrap();
        assert_eq!(left.len(), 1, "{script}\n{left:?}");
        assert_eq!(left[0]["gaps"][0]["t"], expected_gap, "{script}\n{left:?}");
    }
    assert!(store.rules("out").unwrap().is_empty());

    let keep_flag_script = "require [\"imap4flags\"];\r\nif header :contains \"subject\" \"keep-only-flag\" { addflag \"\\\\Seen\"; keep; }\r\n";
    let keep_flag_rep = crate::jobs::import_rules(
        &store,
        "out",
        keep_flag_script.as_bytes(),
        chrono::Utc::now(),
    )
    .unwrap();
    assert_eq!(keep_flag_rep["added"], 1, "{keep_flag_rep}");
    assert_eq!(keep_flag_rep["off"], 0, "{keep_flag_rep}");

    let after_stop_script = "require [\"fileinto\"];\r\nif header :contains \"subject\" \"after-stop-keep\" { fileinto \"Shipping\"; stop; keep; }\r\n";
    let after_stop_rep = crate::jobs::import_rules(
        &store,
        "out",
        after_stop_script.as_bytes(),
        chrono::Utc::now(),
    )
    .unwrap();
    assert_eq!(after_stop_rep["added"], 1, "{after_stop_rep}");
    assert_eq!(after_stop_rep["off"], 0, "{after_stop_rep}");

    let out_saved = store.rules("out").unwrap();
    assert_eq!(out_saved.len(), 2, "{out_saved:?}");
    let flag_only = out_saved
        .iter()
        .find(|r| r["conditions"][0]["value"] == "keep-only-flag")
        .unwrap();
    assert_eq!(flag_only["enabled"], true);
    assert_eq!(flag_only["actions"], json!([{"type": "mark read"}]));
    let after_stop = out_saved
        .iter()
        .find(|r| r["conditions"][0]["value"] == "after-stop-keep")
        .unwrap();
    assert_eq!(after_stop["enabled"], true);
    assert_eq!(after_stop["stop"], true);
    assert_eq!(after_stop["actions"][0]["type"], "move");
    assert_eq!(after_stop["actions"][0]["value"], "d-ship");

    // Genuine IMAP behavior for `keep; fileinto` stays preserved.
    let imap_sieve = concat!(
        "require [\"fileinto\"];\r\n",
        "if header :contains \"subject\" \"imap-k1\" { keep; fileinto \"Shipping\"; }\r\n",
        "if header :contains \"subject\" \"imap-k2\" { fileinto \"Shipping\"; keep; }\r\n",
    );
    let imap_report = crate::jobs::import_rules(
        &store,
        "imap1",
        imap_sieve.as_bytes(),
        chrono::Utc::now(),
    )
    .unwrap();
    assert_eq!(imap_report["added"], 2, "{imap_report}");
    assert_eq!(store.rules("imap1").unwrap().len(), 2);
}

#[test]
fn outlook_cross_block_and_nested_keep_respects_reachability_and_stop() {
    let folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-arch", "Archive", "archive", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
    ];
    let run_outlook = |script: &str| {
        with_outlook(&folders, |cx| {
            read(script.as_bytes(), "me@outlook.test", cx)
        })
        .unwrap()
        .1
    };

    // 1. Unconditional top-level `keep;` BEFORE conditional `fileinto`: refused whole.
    let before = run_outlook(
        "require [\"fileinto\"];\r\nkeep;\r\nif header :contains \"subject\" \"s1\" { fileinto \"Shipping\"; }\r\n",
    );
    assert_eq!(before.len(), 1);
    assert!(before[0].rule.is_null(), "{:?}", before[0]);
    assert_eq!(before[0].gaps[0]["t"], "unavailable");

    // 2. Unconditional top-level `keep;` AFTER conditional `fileinto` WITHOUT `stop;`: refused whole.
    let after_no_stop = run_outlook(
        "require [\"fileinto\"];\r\nif header :contains \"subject\" \"s2\" { fileinto \"Shipping\"; }\r\nkeep;\r\n",
    );
    assert_eq!(after_no_stop.len(), 1);
    assert!(after_no_stop[0].rule.is_null(), "{:?}", after_no_stop[0]);
    assert_eq!(after_no_stop[0].gaps[0]["t"], "unavailable");

    // 3. Conditional `fileinto; stop;` BEFORE top-level `keep;`: `keep` is unreachable -> accepted move.
    let after_with_stop = run_outlook(
        "require [\"fileinto\"];\r\nif header :contains \"subject\" \"s3\" { fileinto \"Shipping\"; stop; }\r\nkeep;\r\n",
    );
    assert_eq!(after_with_stop.len(), 1);
    assert!(after_with_stop[0].gaps.is_empty(), "{:?}", after_with_stop[0]);
    assert_eq!(after_with_stop[0].rule["enabled"], true);
    assert_eq!(after_with_stop[0].rule["stop"], true);
    assert_eq!(after_with_stop[0].rule["actions"][0]["value"], "d-ship");

    // 4. Top-level `stop;` before top-level `keep;`: `keep` is unreachable -> accepted move.
    let top_stop = run_outlook(
        "require [\"fileinto\"];\r\nif header :contains \"subject\" \"s4\" { fileinto \"Shipping\"; }\r\nstop;\r\nkeep;\r\n",
    );
    assert_eq!(top_stop.len(), 1);
    assert!(top_stop[0].gaps.is_empty(), "{:?}", top_stop[0]);
    assert_eq!(top_stop[0].rule["actions"][0]["value"], "d-ship");

    // 5. Top-level `keep;` BEFORE non-moving `addflag`: unaffected representable rule stays enabled.
    let keep_then_flag = run_outlook(
        "require [\"imap4flags\"];\r\nkeep;\r\nif header :contains \"subject\" \"s5\" { addflag \"\\\\Seen\"; }\r\n",
    );
    assert_eq!(keep_then_flag.len(), 1);
    assert!(keep_then_flag[0].gaps.is_empty(), "{:?}", keep_then_flag[0]);
    assert_eq!(keep_then_flag[0].rule["enabled"], true);
    assert_eq!(keep_then_flag[0].rule["actions"], json!([{"type": "mark read"}]));

    // 6. Mutually exclusive `if ... { fileinto; } else { keep; }`: `if` branch is unaffected move.
    let if_else_keep = run_outlook(
        "require [\"fileinto\"];\r\nif header :contains \"subject\" \"s6\" { fileinto \"Shipping\"; } else { keep; }\r\n",
    );
    assert!(if_else_keep[0].gaps.is_empty(), "{:?}", if_else_keep[0]);
    assert_eq!(if_else_keep[0].rule["enabled"], true);
    assert_eq!(if_else_keep[0].rule["actions"][0]["value"], "d-ship");

    // 7. Earlier non-stopping OR inexact-stopping conditional `keep` (including
    // unguarded `address :is "from"`, which misses multi-From mail locally)
    // leaks into later `fileinto` -> refused whole; earlier exact `keep; stop;`
    // (`address :is "to"`) excludes those messages via exceptions -> accepted move.
    let leak_keep = run_outlook(
        "require [\"fileinto\"];\r\nif address :is \"from\" \"vip@example.test\" { keep; }\r\nif header :contains \"subject\" \"s7\" { fileinto \"Shipping\"; }\r\n",
    );
    assert!(leak_keep[1].rule.is_null(), "{:?}", leak_keep[1]);
    for inexact_script in [
        "require [\"fileinto\"];\r\nif header :contains \"from\" \"vip\" { keep; stop; }\r\nif header :contains \"subject\" \"s7b\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\"];\r\nif address :is \"from\" \"vip@example.test\" { keep; stop; }\r\nif header :contains \"subject\" \"s7c\" { fileinto \"Shipping\"; }\r\n",
    ] {
        let inexact_halt_keep = run_outlook(inexact_script);
        assert!(
            inexact_halt_keep[1].rule.is_null(),
            "inexact from halt must conservatively refuse: {inexact_script} => {:?}",
            inexact_halt_keep[1]
        );
    }
    let halted_keep = run_outlook(
        "require [\"fileinto\"];\r\nif address :is \"to\" \"vip@example.test\" { keep; stop; }\r\nif header :contains \"subject\" \"s8\" { fileinto \"Shipping\"; }\r\n",
    );
    assert!(halted_keep[1].gaps.is_empty(), "{:?}", halted_keep[1]);
    assert_eq!(halted_keep[1].rule["actions"][0]["value"], "d-ship");
    assert_eq!(
        halted_keep[1].rule["exceptions"],
        json!([{"field": "to", "op": "equals", "value": "vip@example.test"}])
    );

    // 8. Nested `if true { keep; }` alongside flat `fileinto` (before or after, with or without
    // `addflag`): refused whole, NEVER saved as a disabled partial move or partial flag rule.
    for script in [
        "require [\"fileinto\"];\r\nif header :contains \"subject\" \"n1\" { fileinto \"Shipping\"; if true { keep; } }\r\n",
        "require [\"fileinto\"];\r\nif header :contains \"subject\" \"n2\" { if true { keep; } fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\", \"imap4flags\"];\r\nif header :contains \"subject\" \"n3\" { addflag \"\\\\Seen\"; fileinto \"Shipping\"; if true { keep; } }\r\n",
    ] {
        let res = run_outlook(script);
        assert_eq!(res.len(), 1);
        assert!(res[0].rule.is_null(), "must refuse nested keep: {script} => {:?}", res[0]);
    }

    // 9. Nested `if true { keep; }` AFTER `stop;` is unreachable -> accepted move.
    let nested_after_stop = run_outlook(
        "require [\"fileinto\"];\r\nif header :contains \"subject\" \"n4\" { fileinto \"Shipping\"; stop; if true { keep; } }\r\n",
    );
    assert!(nested_after_stop[0].gaps.is_empty(), "{:?}", nested_after_stop[0]);
    assert_eq!(nested_after_stop[0].rule["actions"][0]["value"], "d-ship");

    // 10. Cross-block overlapping `fileinto :copy` (before, after without `stop`, or top-level)
    // refuses subsequent/prior move; intervening `stop;` or exact halting guard preserves move.
    for script in [
        "require [\"fileinto\", \"copy\"];\r\nif address :is \"from\" \"a@example.test\" { fileinto :copy \"Archive\"; }\r\nif header :contains \"subject\" \"c1\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\", \"copy\"];\r\nfileinto :copy \"Archive\";\r\nif header :contains \"subject\" \"c2\" { fileinto \"Shipping\"; }\r\n",
    ] {
        let res = run_outlook(script);
        let move_draft = res.last().unwrap();
        assert!(move_draft.rule.is_null(), "copy overlap must refuse: {script} => {move_draft:?}");
    }
    let copy_after_no_stop = run_outlook(
        "require [\"fileinto\", \"copy\"];\r\nif header :contains \"subject\" \"c3\" { fileinto \"Shipping\"; }\r\nif address :is \"from\" \"a@example.test\" { fileinto :copy \"Archive\"; }\r\n",
    );
    assert!(copy_after_no_stop[0].rule.is_null(), "{:?}", copy_after_no_stop[0]);
    let copy_after_with_stop = run_outlook(
        "require [\"fileinto\", \"copy\"];\r\nif header :contains \"subject\" \"c4\" { fileinto \"Shipping\"; stop; }\r\nif address :is \"from\" \"a@example.test\" { fileinto :copy \"Archive\"; }\r\n",
    );
    assert!(copy_after_with_stop[0].gaps.is_empty(), "{:?}", copy_after_with_stop[0]);
    assert_eq!(copy_after_with_stop[0].rule["actions"][0]["value"], "d-ship");
    let copy_from_halted = run_outlook(
        "require [\"fileinto\", \"copy\"];\r\nif address :is \"from\" \"vip@example.test\" { fileinto :copy \"Archive\"; stop; }\r\nif header :contains \"subject\" \"c5a\" { fileinto \"Shipping\"; }\r\n",
    );
    assert!(copy_from_halted[1].rule.is_null(), "{:?}", copy_from_halted[1]);
    let copy_exact_halted = run_outlook(
        "require [\"fileinto\", \"copy\"];\r\nif address :is \"to\" \"vip@example.test\" { fileinto :copy \"Archive\"; stop; }\r\nif header :contains \"subject\" \"c5\" { fileinto \"Shipping\"; }\r\n",
    );
    assert!(copy_exact_halted[1].gaps.is_empty(), "{:?}", copy_exact_halted[1]);
    assert_eq!(copy_exact_halted[1].rule["actions"][0]["value"], "d-ship");

    // 11. Consistent Outlook reachability across draft construction, halts, nested
    // commands, and unconditional halts (including all three reviewer repros & variants).
    for script in [
        // Repro 1: dead `if false { keep; stop; }` must neither leak keep nor create an inexact halt.
        "require [\"fileinto\"];\r\nif false { keep; stop; }\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
        // Repro 2: unconditional `if true { stop; }` makes later `fileinto :copy` unreachable.
        "require [\"fileinto\", \"copy\"];\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\nif true { stop; }\r\nfileinto :copy \"Archive\";\r\n",
        // Repro 3: unreachable nested `if false { fileinto :copy ... }` does not refuse valid move.
        "require [\"fileinto\", \"copy\"];\r\nif header :contains \"subject\" \"x\" { if false { fileinto :copy \"Archive\"; } fileinto \"Shipping\"; }\r\n",
        // Dead `if false` before `elsif` move stays enabled without spurious branch gap.
        "require [\"fileinto\"];\r\nif false { keep; } elsif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
        // Dead top-level `if false { keep; }` / `if false { fileinto :copy ... }` / post-`true` `else { keep; }`.
        "require [\"fileinto\"];\r\nif false { keep; }\r\nif header :contains \"subject\" \"f1\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\", \"copy\"];\r\nif false { fileinto :copy \"Archive\"; }\r\nif header :contains \"subject\" \"f2\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\", \"imap4flags\"];\r\nif true { addflag \"\\\\Seen\"; } else { keep; }\r\nif header :contains \"subject\" \"f3\" { fileinto \"Shipping\"; }\r\n",
        // Nested unconditional halt (`if true { stop; }`, or dead `if false` followed by
        // `elsif true { stop; }` / `else { stop; }`) makes later nested `fileinto :copy` unreachable.
        "require [\"fileinto\", \"copy\"];\r\nif header :contains \"subject\" \"f5\" { fileinto \"Shipping\"; if true { stop; } fileinto :copy \"Archive\"; }\r\n",
        "require [\"fileinto\", \"copy\"];\r\nif header :contains \"subject\" \"f6\" { fileinto \"Shipping\"; if false { keep; } elsif true { stop; } fileinto :copy \"Archive\"; }\r\n",
        "require [\"fileinto\", \"copy\"];\r\nif header :contains \"subject\" \"f7\" { fileinto \"Shipping\"; if false { keep; } else { stop; } fileinto :copy \"Archive\"; }\r\n",
        // Top-level dead `if false` followed by `elsif true { stop; }` / `else { stop; }` is truly unconditional.
        "require [\"fileinto\", \"copy\"];\r\nif header :contains \"subject\" \"f8\" { fileinto \"Shipping\"; }\r\nif false { keep; } elsif true { stop; }\r\nfileinto :copy \"Archive\";\r\n",
        "require [\"fileinto\", \"copy\"];\r\nif header :contains \"subject\" \"f9\" { fileinto \"Shipping\"; }\r\nif false { keep; } else { stop; }\r\nfileinto :copy \"Archive\";\r\n",
    ] {
        let res = run_outlook(script);
        let move_draft = res.last().unwrap();
        assert!(
            move_draft.gaps.is_empty() && move_draft.rule["enabled"] == true,
            "unreachable dead branch must not disable/refuse move: {script} => {move_draft:?}"
        );
        assert_eq!(move_draft.rule["actions"][0]["value"], "d-ship");
    }
    let false_after = run_outlook(
        "require [\"fileinto\"];\r\nif header :contains \"subject\" \"f4\" { fileinto \"Shipping\"; }\r\nif false { keep; }\r\n",
    );
    assert!(false_after[0].gaps.is_empty() && false_after[0].rule["enabled"] == true);
    assert_eq!(false_after[0].rule["actions"][0]["value"], "d-ship");

    // Conditional `elsif true { stop; }` / `else { stop; }` after a reachable `if` MUST
    // retain its halt (never broaden a later move into an enabled rule for all subjects).
    for script in [
        "require [\"fileinto\", \"imap4flags\"];\r\nif address :is \"from\" \"vip@example.test\" { addflag \"\\\\Seen\"; } elsif true { stop; }\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\", \"imap4flags\"];\r\nif address :is \"from\" \"vip@example.test\" { addflag \"\\\\Seen\"; } else { stop; }\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
    ] {
        let res = run_outlook(script);
        let move_draft = res.last().unwrap();
        assert!(
            move_draft.rule["enabled"] != true,
            "conditional elsif/else stop must not broaden later move: {script} => {move_draft:?}"
        );
        assert!(
            move_draft.gaps.iter().any(|g| g["t"] == "branch"),
            "expected branch gap for conditional halt: {script} => {move_draft:?}"
        );
    }

    // Negative controls: reachable `keep; stop;` inside `if true`, conditional `stop;`
    // before `fileinto :copy`, nested conditional `elsif true { stop; }` before `fileinto :copy`
    // (or `addflag`), and reachable nested `elsif true { fileinto ... }` STILL refuse / stay disabled.
    for script in [
        "require [\"fileinto\", \"copy\"];\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\nif true { keep; stop; }\r\nfileinto :copy \"Archive\";\r\n",
        "require [\"fileinto\", \"copy\"];\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\nif header :contains \"subject\" \"y\" { stop; }\r\nfileinto :copy \"Archive\";\r\n",
        "require [\"fileinto\"];\r\nif header :contains \"subject\" \"x\" { if false { fileinto \"Nowhere\"; } elsif true { fileinto \"Archive\"; } fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\", \"copy\", \"imap4flags\"];\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; if address :is \"from\" \"vip@example.test\" { addflag \"\\\\Seen\"; } elsif true { stop; } fileinto :copy \"Archive\"; }\r\n",
    ] {
        let res = run_outlook(script);
        assert!(
            res[0].rule.is_null(),
            "reachable overlap/nested fileinto must still refuse: {script} => {:?}",
            res[0]
        );
    }
    let nested_cond_elsif = run_outlook(
        "require [\"fileinto\", \"imap4flags\"];\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; if address :is \"from\" \"vip@example.test\" { addflag \"\\\\Seen\"; } elsif true { stop; } addflag \"\\\\Flagged\"; }\r\n",
    );
    assert_eq!(nested_cond_elsif[0].rule["enabled"], false, "{:?}", nested_cond_elsif[0]);
    assert_eq!(nested_cond_elsif[0].rule["stop"], false, "{:?}", nested_cond_elsif[0]);

    // 12. Genuine IMAP mappings stay intact for top-level `keep` and `fileinto :copy`.
    let imap_folders = vec![
        Folder { id: "INBOX".into(), name: "INBOX".into(), role: "inbox".into(), parent_id: None },
        Folder { id: "Archive".into(), name: "Archive".into(), role: "archive".into(), parent_id: None },
        Folder { id: "Shipping".into(), name: "Shipping".into(), role: "".into(), parent_id: None },
    ];
    let imap_top = with(&imap_folders, true, |cx| {
        read(
            b"require [\"fileinto\"];\r\nkeep;\r\nif header :contains \"subject\" \"im\" { fileinto \"Shipping\"; }\r\n",
            "me@imap.test",
            cx,
        )
    })
    .unwrap()
    .1;
    assert_eq!(imap_top[0].rule["actions"][0]["value"], "Shipping");
    let imap_copy = with(&imap_folders, true, |cx| {
        read(
            b"require [\"fileinto\", \"copy\"];\r\nif address :is \"from\" \"a@example.test\" { fileinto :copy \"Archive\"; }\r\nif header :contains \"subject\" \"im2\" { fileinto \"Shipping\"; }\r\n",
            "me@imap.test",
            cx,
        )
    })
    .unwrap()
    .1;
    assert_eq!(imap_copy[1].rule["actions"][0]["value"], "Shipping");

    // 13. JSON import remapping a specific folder onto a literal `*` IMAP folder refuses
    // instead of silently widening to All folders, while intentional `*` stays preserved.
    let imap_with_star = vec![
        Folder { id: "INBOX".into(), name: "INBOX".into(), role: "inbox".into(), parent_id: None },
        Folder { id: "*".into(), name: "*".into(), role: "".into(), parent_id: None },
    ];
    let star_import = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "f-star": {"name": "*", "role": ""},
        },
        "templates": {},
        "rules": [
            {
                "name": "Scoped to literal star",
                "enabled": true,
                "folder": "f-star",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
            {
                "name": "Intentional all folders",
                "enabled": true,
                "folder": "*",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "y"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
        ]
    });
    let imported = with(&imap_with_star, true, |cx| from_json(&star_import, cx)).unwrap();
    assert!(imported[0].rule.is_null(), "remapping to literal * must refuse: {:?}", imported[0]);
    assert_eq!(imported[0].gaps[0]["t"], "folder_ambiguous");
    assert!(imported[1].gaps.is_empty(), "{:?}", imported[1]);
    assert_eq!(imported[1].rule["folder"], "*");

    // 14. Padded wildcard scopes (`" * "`, `" *"`, `"* "`) are rejected before trimming
    // across import, legacy sweep migration, runtime, and export, preserving exact `"*"`.
    let padded_file = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "d-in": {"name": "Inbox", "role": "inbox"},
            "d-ship": {"name": "Shipping", "role": ""},
        },
        "templates": {},
        "rules": [
            {
                "name": "Padded wildcard ordinary",
                "enabled": true,
                "folder": " * ",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "p1"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
            {
                "name": "Padded wildcard legacy sweep",
                "enabled": true,
                "sweep": {"sender": "p@example.test", "folder": " * ", "scope": "All messages", "destination": "d-ship"},
            },
            {
                "name": "Exact intentional wildcard",
                "enabled": true,
                "folder": "*",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "p2"}],
                "exceptions": [],
                "actions": [{"type": "mark read"}],
            },
        ]
    });
    let padded_res = with_outlook(&folders, |cx| from_json(&padded_file, cx)).unwrap();
    assert!(padded_res[0].rule.is_null());
    assert_eq!(padded_res[0].gaps[0]["t"], "folder_ambiguous");
    assert!(padded_res[1].rule.is_null());
    assert_eq!(padded_res[1].gaps[0]["t"], "folder_ambiguous");
    assert!(padded_res[2].gaps.is_empty());
    assert_eq!(padded_res[2].rule["folder"], "*");

    let raw_padded_sweep = json!({
        "id": "r-pad-sw",
        "enabled": true,
        "sweep": {"sender": "p@example.test", "folder": " * ", "scope": "All messages", "destination": "d-ship"},
    });
    assert_eq!(crate::rules::migrate_sweep_rule(&raw_padded_sweep), raw_padded_sweep);
    let cfg = json!({"folders": [{"id": "d-in", "name": "Inbox", "role": "inbox"}]});
    assert!(!crate::rules::applies_in(&cfg, &raw_padded_sweep, "d-in"));
    assert!(!crate::rules::applies_in(
        &cfg,
        &json!({"enabled": true, "folder": " * ", "conditions": [], "actions": []}),
        "d-in",
    ));
    let (sieve_pad, pad_left) = to_sieve(&[raw_padded_sweep], &folders, &json!({}), false, true);
    assert!(!code(&sieve_pad).contains("fileinto"), "{sieve_pad}");
    assert_eq!(pad_left.len(), 1);
}

#[test]
fn rejected_earlier_stopping_json_rule_disables_later_rules_while_positive_controls_stay_enabled() {
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "out",
            &json!({
                "id": "out",
                "email": "me@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    // Same Archive ID under a changed display name -> refuses Rule 1.
                    {"id": "d-arch", "name": "Old Archive", "role": "archive", "parentFolderId": ""},
                    {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
                    {"id": "d-trash", "name": "Deleted Items", "role": "trash", "parentFolderId": ""},
                ]
            }),
        )
        .unwrap();

    // 1. Exact reviewer case: Rule 1 moves VIP mail to Archive (`stop: true`, `enabled: true`)
    // and is refused because Archive's display name changed on the same ID; Rule 2 moves matching
    // subjects to Shipping (`enabled: true`). Rule 2 MUST be disabled with a `stopped` gap so VIP
    // messages do not silently move to Shipping.
    let ordered_file = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "d-in": {"name": "Inbox", "role": "inbox"},
            "d-arch": {"name": "Archive", "role": "archive"},
            "d-ship": {"name": "Shipping", "role": ""},
        },
        "templates": {},
        "rules": [
            {
                "name": "VIP to Archive",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-arch"}],
            },
            {
                "name": "Subject x to Shipping",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-ship"}],
            },
        ]
    });
    let bytes = serde_json::to_vec(&ordered_file).unwrap();
    let rep = crate::jobs::import_rules(&store, "out", &bytes, chrono::Utc::now()).unwrap();
    assert_eq!(rep["added"], 1, "{rep}");
    assert_eq!(rep["off"], 1, "{rep}");
    let left = rep["left"].as_array().unwrap();
    assert_eq!(left.len(), 2, "{left:?}");
    assert_eq!(left[0]["label"], "VIP to Archive");
    assert_eq!(left[0]["gaps"][0]["t"], "folder_ambiguous");
    assert_eq!(left[1]["label"], "Subject x to Shipping");
    assert_eq!(left[1]["gaps"][0]["t"], "stopped");
    let saved = store.rules("out").unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0]["name"], "Subject x to Shipping");
    assert_eq!(saved[0]["enabled"], false);
    assert_eq!(saved[0]["source"]["gaps"][0]["t"], "stopped");

    // 2. When Rule 1 (`enabled: true, stop: true`) passes `from_json` cleanly but is turned off
    // by `needs_a_look` (e.g. `purgeAfterMove: true`), Rule 2 is also disabled with `stopped`.
    store
        .save_config(
            "out-purge",
            &json!({
                "id": "out-purge",
                "email": "me@outlook.test",
                "provider": "outlook",
                "folders": [
                    {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
                    {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
                    {"id": "d-trash", "name": "Deleted Items", "role": "trash", "parentFolderId": ""},
                ]
            }),
        )
        .unwrap();
    let purge_stop_file = serde_json::to_vec(&json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "d-in": {"name": "Inbox", "role": "inbox"},
            "d-ship": {"name": "Shipping", "role": ""},
            "d-trash": {"name": "Deleted Items", "role": "trash"},
        },
        "templates": {},
        "rules": [
            {
                "name": "Purge VIP",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
            },
            {
                "name": "After purge",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-ship"}],
            },
        ]
    }))
    .unwrap();
    let purge_rep =
        crate::jobs::import_rules(&store, "out-purge", &purge_stop_file, chrono::Utc::now())
            .unwrap();
    assert_eq!(purge_rep["added"], 2, "{purge_rep}");
    assert_eq!(purge_rep["off"], 2, "{purge_rep}");
    let purge_saved = store.rules("out-purge").unwrap();
    assert_eq!(purge_saved[0]["enabled"], false);
    assert_eq!(purge_saved[1]["enabled"], false);
    assert_eq!(purge_saved[1]["source"]["gaps"][0]["t"], "stopped");

    // 3. Positive controls:
    // - Earlier refused rule with `stop: false` does NOT disable Rule 2.
    // - Earlier refused rule with `enabled: false, stop: true` does NOT disable Rule 2.
    // - Earlier valid enabled `stop: true` rule that imports cleanly does NOT disable Rule 2.
    let folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-arch", "Old Archive", "archive", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
    ];
    for (label, r1_enabled, r1_stop, r1_dest) in [
        ("refused non-stop", true, false, "d-arch"),
        ("refused disabled stop", false, true, "d-arch"),
        ("valid active stop", true, true, "d-ship"),
    ] {
        let f = json!({
            "format": "bareed-rules",
            "version": 1,
            "folders": {
                "d-in": {"name": "Inbox", "role": "inbox"},
                "d-arch": {"name": "Archive", "role": "archive"},
                "d-ship": {"name": "Shipping", "role": ""},
            },
            "templates": {},
            "rules": [
                {
                    "name": "First",
                    "enabled": r1_enabled,
                    "folder": "d-in",
                    "mode": "all",
                    "stop": r1_stop,
                    "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
                    "exceptions": [],
                    "actions": [{"type": "move", "value": r1_dest}],
                },
                {
                    "name": "Second",
                    "enabled": true,
                    "folder": "d-in",
                    "mode": "all",
                    "stop": false,
                    "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
                    "exceptions": [],
                    "actions": [{"type": "move", "value": "d-ship"}],
                },
            ]
        });
        let res = with_outlook(&folders, |cx| from_json(&f, cx)).unwrap();
        assert!(res[1].gaps.is_empty(), "{label}: {:?}", res[1]);
        assert_eq!(res[1].rule["enabled"], true, "{label}: {:?}", res[1]);
    }
}

#[test]
fn outlook_independent_overlapping_plain_fileinto_is_refused_while_disjoint_and_imap_preserved() {
    let folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-arch", "Archive", "archive", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
    ];
    let run_outlook = |script: &str| {
        with_outlook(&folders, |cx| {
            read(script.as_bytes(), "me@outlook.test", cx)
        })
        .unwrap()
        .1
    };

    // 1. Exact reviewer case: independent `fileinto "INBOX"` + `fileinto "Shipping"` without
    // `stop;` or disjointness can overlap on a VIP message with subject `"x"` and lose the INBOX
    // delivery if imported as sequential enabled moves -> both moves MUST be refused on Outlook.
    let inbox_and_ship = concat!(
        "require [\"fileinto\"];\r\n",
        "if address :is \"from\" \"vip@example.test\" { fileinto \"INBOX\"; }\r\n",
        "if header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
    );
    let res = run_outlook(inbox_and_ship);
    assert_eq!(res.len(), 2, "{res:?}");
    assert!(res[0].rule.is_null(), "INBOX move must be refused: {:?}", res[0]);
    assert!(res[1].rule.is_null(), "Shipping move must be refused: {:?}", res[1]);

    // Overlapping non-Inbox plain `fileinto` blocks without `stop;` are also refused.
    let two_contains = concat!(
        "require [\"fileinto\"];\r\n",
        "if header :contains \"subject\" \"ship\" { fileinto \"Shipping\"; }\r\n",
        "if header :contains \"subject\" \"old\" { fileinto \"Archive\"; }\r\n",
    );
    let res2 = run_outlook(two_contains);
    assert!(res2[0].rule.is_null(), "{:?}", res2[0]);
    assert!(res2[1].rule.is_null(), "{:?}", res2[1]);

    // 2. Positive controls on Outlook: representable and provably disjoint scripts stay enabled.
    let positive_cases = [
        // Exact `stop;` on first block (`to` matches all recipients) excludes VIP from second block.
        concat!(
            "require [\"fileinto\"];\r\n",
            "if address :is \"to\" \"vip@example.test\" { fileinto \"INBOX\"; stop; }\r\n",
            "if header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
        ),
        // Mutually exclusive `if` / `elsif` chain on exact `to` predicate.
        concat!(
            "require [\"fileinto\"];\r\n",
            "if address :is \"to\" \"vip@example.test\" { fileinto \"INBOX\"; }\r\n",
            "elsif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
        ),
        // Provably disjoint via explicit `not(...)` on exact `to` predicate.
        concat!(
            "require [\"fileinto\"];\r\n",
            "if address :is \"to\" \"vip@example.test\" { fileinto \"INBOX\"; }\r\n",
            "if allof(not address :is \"to\" \"vip@example.test\", header :contains \"subject\" \"x\") { fileinto \"Shipping\"; }\r\n",
        ),
        // Provably disjoint exact `Subject` `:is` values.
        concat!(
            "require [\"fileinto\"];\r\n",
            "if header :is \"subject\" \"ship\" { fileinto \"Shipping\"; }\r\n",
            "if header :is \"subject\" \"old\" { fileinto \"Archive\"; }\r\n",
        ),
        // Non-delivery `addflag` block followed by plain `fileinto` block.
        concat!(
            "require [\"fileinto\", \"imap4flags\"];\r\n",
            "if address :is \"from\" \"vip@example.test\" { addflag \"\\\\Seen\"; }\r\n",
            "if header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
        ),
    ];
    for script in positive_cases {
        let out = run_outlook(script);
        assert_eq!(out.len(), 2, "{script} => {out:?}");
        assert!(
            out.iter().all(|b| b.gaps.is_empty() && b.rule["enabled"] == true),
            "representable/disjoint case must stay enabled: {script} => {out:?}"
        );
    }

    // 3. Genuine IMAP behavior for independent `fileinto "INBOX"` + `fileinto "Shipping"` stays
    // preserved.
    let imap_folders = vec![
        Folder { id: "INBOX".into(), name: "INBOX".into(), role: "inbox".into(), parent_id: None },
        Folder { id: "Shipping".into(), name: "Shipping".into(), role: "".into(), parent_id: None },
    ];
    let imap_res = with(&imap_folders, true, |cx| {
        read(inbox_and_ship.as_bytes(), "me@imap.test", cx)
    })
    .unwrap()
    .1;
    assert_eq!(imap_res.len(), 2);
    assert_eq!(imap_res[0].rule["actions"][0]["value"], "INBOX");
    assert_eq!(imap_res[1].rule["actions"][0]["value"], "Shipping");

    // 4. Padded ordinary IMAP folder IDs (`"Projects "` vs `"Projects"`) round-trip through
    // JSON export/import without collapsing into each other.
    let padded_imap = vec![
        Folder { id: "INBOX".into(), name: "INBOX".into(), role: "inbox".into(), parent_id: None },
        Folder { id: "Projects".into(), name: "Projects".into(), role: "".into(), parent_id: None },
        Folder { id: "Projects ".into(), name: "Projects ".into(), role: "".into(), parent_id: None },
    ];
    let (exported, left) = export_json(
        &[move_rule("Padded scope", "Projects ", "Projects ")],
        &padded_imap,
        &json!({}),
        false,
    );
    assert!(left.is_empty(), "{left:?}");
    let imported = with(&padded_imap, true, |cx| from_json(&exported, cx)).unwrap();
    assert!(imported[0].gaps.is_empty(), "{:?}", imported[0]);
    assert_eq!(imported[0].rule["folder"], "Projects ");
    assert_eq!(imported[0].rule["actions"][0]["value"], "Projects ");
}

#[test]
fn unicode_sieve_folding_unreachable_nested_stop_and_prepared_rules_for() {
    let folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-arch", "Archive", "archive", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
    ];
    let config = json!({
        "folders": [
            {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
            {"id": "d-arch", "name": "Archive", "role": "archive", "parentFolderId": ""},
            {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
        ]
    });
    let run_outlook = |script: &str| {
        with_outlook(&folders, |cx| {
            read(script.as_bytes(), "me@outlook.test", cx)
        })
        .unwrap()
        .1
    };

    // 1. Unicode case-folding equivalence (`Straße` vs `STRASSE`) must NOT be classified as
    // disjoint, matching Bareed runtime `UnicodeCaseFold` and Sieve `i;unicode-casemap`.
    let unicode_overlap = concat!(
        "require [\"fileinto\", \"comparator-i;unicode-casemap\"];\r\n",
        "if header :comparator \"i;unicode-casemap\" :is \"subject\" \"Straße\" { fileinto \"INBOX\"; }\r\n",
        "if header :comparator \"i;unicode-casemap\" :is \"subject\" \"STRASSE\" { fileinto \"Shipping\"; }\r\n",
    );
    let res = run_outlook(unicode_overlap);
    assert_eq!(res.len(), 2, "{res:?}");
    assert!(res[0].rule.is_null(), "Straße move must be refused: {:?}", res[0]);
    assert!(res[1].rule.is_null(), "STRASSE move must be refused: {:?}", res[1]);

    // Same Unicode collision against `keep;` and `fileinto :copy` must also refuse.
    for script in [
        "require [\"fileinto\", \"comparator-i;unicode-casemap\"];\r\nif header :comparator \"i;unicode-casemap\" :is \"subject\" \"Straße\" { keep; }\r\nif header :comparator \"i;unicode-casemap\" :is \"subject\" \"STRASSE\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\", \"copy\", \"comparator-i;unicode-casemap\"];\r\nif header :comparator \"i;unicode-casemap\" :is \"subject\" \"Straße\" { fileinto :copy \"Archive\"; }\r\nif header :comparator \"i;unicode-casemap\" :is \"subject\" \"STRASSE\" { fileinto \"Shipping\"; }\r\n",
    ] {
        let out = run_outlook(script);
        assert!(out[1].rule.is_null(), "unicode overlap must refuse: {script} => {:?}", out[1]);
    }

    // Positive control: truly distinct Unicode subjects stay enabled and match disjointly
    // under actual `Prepared::rules_for`.
    let unicode_disjoint = concat!(
        "require [\"fileinto\", \"comparator-i;unicode-casemap\"];\r\n",
        "if header :comparator \"i;unicode-casemap\" :is \"subject\" \"Straße\" { fileinto \"INBOX\"; }\r\n",
        "if header :comparator \"i;unicode-casemap\" :is \"subject\" \"Brücke\" { fileinto \"Shipping\"; }\r\n",
    );
    let ok_u = run_outlook(unicode_disjoint);
    assert!(ok_u.iter().all(|b| b.gaps.is_empty() && b.rule["enabled"] == true), "{ok_u:?}");
    let rules_u: Vec<Value> = ok_u.into_iter().map(|b| b.rule).collect();
    let prep_u = crate::rules::Prepared::new(&config, &rules_u);
    let now = 1_800_000_000_000_000i64;
    let past = crate::rules::PastKept::new();
    let msg_strasse = json!({"folder": "d-in", "subject": "STRASSE", "from": {"emailAddress": {"address": "a@example.test"}}});
    let (m1, _) = prep_u.rules_for(&msg_strasse, now, &past);
    assert_eq!(m1.len(), 1);
    assert_eq!(m1[0].actions[0]["value"], "d-in");
    let msg_bruecke = json!({"folder": "d-in", "subject": "BRÜCKE", "from": {"emailAddress": {"address": "a@example.test"}}});
    let (m2, _) = prep_u.rules_for(&msg_bruecke, now, &past);
    assert_eq!(m2.len(), 1);
    assert_eq!(m2[0].actions[0]["value"], "d-ship");

    // Verify `Prepared::rules_for` on exact-stop Sieve exclusion (`to` evaluates all recipients):
    // VIP+x hits only rule 1 (stops), non-VIP+x hits only rule 2.
    let stop_script = concat!(
        "require [\"fileinto\"];\r\n",
        "if address :is \"to\" \"vip@example.test\" { fileinto \"INBOX\"; stop; }\r\n",
        "if header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
    );
    let ok_stop = run_outlook(stop_script);
    assert!(ok_stop.iter().all(|b| b.gaps.is_empty() && b.rule["enabled"] == true));
    let rules_stop: Vec<Value> = ok_stop.into_iter().map(|b| b.rule).collect();
    let prep_stop = crate::rules::Prepared::new(&config, &rules_stop);
    let vip_x = json!({
        "folder": "d-in",
        "subject": "x",
        "from": {"emailAddress": {"address": "a@example.test"}},
        "toRecipients": [{"emailAddress": {"address": "vip@example.test"}}],
    });
    let (m_vip, stopped) = prep_stop.rules_for(&vip_x, now, &past);
    assert!(stopped);
    assert_eq!(m_vip.len(), 1);
    assert_eq!(m_vip[0].actions[0]["value"], "d-in");
    let other_x = json!({
        "folder": "d-in",
        "subject": "x",
        "from": {"emailAddress": {"address": "a@example.test"}},
        "toRecipients": [{"emailAddress": {"address": "other@example.test"}}],
    });
    let (m_other, _) = prep_stop.rules_for(&other_x, now, &past);
    assert_eq!(m_other.len(), 1);
    assert_eq!(m_other[0].actions[0]["value"], "d-ship");

    // 2. Unreachable nested `stop;` (`if false { stop; }` or `else { stop; }` after `if true`)
    // must NOT disable a subsequent valid Shipping move with a spurious `branch` gap, while a
    // genuinely reachable conditional nested `stop;` MUST still disable it.
    for script in [
        "require [\"fileinto\", \"imap4flags\"];\r\nif address :is \"from\" \"vip@example.test\" { addflag \"\\\\Seen\"; if false { stop; } }\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\", \"imap4flags\"];\r\nif address :is \"from\" \"vip@example.test\" { addflag \"\\\\Seen\"; if true { addflag \"\\\\Flagged\"; } else { stop; } }\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
    ] {
        let out = run_outlook(script);
        assert_eq!(out.len(), 2, "{script} => {out:?}");
        assert!(
            out[1].gaps.is_empty() && out[1].rule["enabled"] == true,
            "unreachable nested stop must not disable later move: {script} => {:?}",
            out[1]
        );
        assert_eq!(out[1].rule["actions"][0]["value"], "d-ship");
    }
    let reachable_nested_stop = concat!(
        "require [\"fileinto\", \"imap4flags\"];\r\n",
        "if address :is \"from\" \"vip@example.test\" { addflag \"\\\\Seen\"; if header :contains \"subject\" \"y\" { stop; } }\r\n",
        "if header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
    );
    let cond_out = run_outlook(reachable_nested_stop);
    assert_eq!(cond_out[1].rule["enabled"], false, "{:?}", cond_out[1]);
    assert!(cond_out[1].gaps.iter().any(|g| g["t"] == "branch"), "{:?}", cond_out[1]);
}

#[test]
fn ordered_stop_semantics_across_export_rwz_and_execution_aware_dedup() {
    let now = 1_800_000_000_000_000i64;
    let past = crate::rules::PastKept::new();

    // 1. Export JSON + embedded Sieve JSON: omitting an enabled VIP stop referencing a
    // duplicate ancestor ID exports the subsequent Shipping rule disabled (`stopped` gap) so
    // reimport never runs Shipping on VIP mail.
    let dup_folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-arch", "Archive", "archive", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
        outlook_folder("d-trash", "Deleted Items", "trash", ""),
        outlook_folder("dup-par", "Parent", "", ""),
        outlook_folder("dup-par", "OtherParent", "", ""),
        outlook_folder("child-vip", "Parent / VIP", "", "dup-par"),
    ];
    let vip_dup_stop = json!({
        "name": "VIP dup stop",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "child-vip"}],
    });
    let ship_after = json!({
        "name": "Subject x to Shipping",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-ship"}],
    });
    let (exported, exp_left) =
        export_json(&[vip_dup_stop.clone(), ship_after.clone()], &dup_folders, &json!({}), true);
    assert_eq!(exported["rules"].as_array().unwrap().len(), 1);
    assert_eq!(exported["rules"][0]["name"], "Subject x to Shipping");
    assert_eq!(
        exported["rules"][0]["enabled"], false,
        "subsequent rule must be exported disabled when earlier active stop is omitted"
    );
    assert_eq!(exp_left.len(), 2, "{exp_left:?}");
    assert_eq!(exp_left[0].1[0]["t"], "folder_ambiguous");
    assert_eq!(exp_left[1].1[0]["t"], "stopped");

    // Embedded Sieve JSON and executable Sieve both respect the omitted active stop.
    let (sieve_dup, sieve_left) =
        to_sieve(&[vip_dup_stop, ship_after.clone()], &dup_folders, &json!({}), false, true);
    assert!(!code(&sieve_dup).contains("fileinto"), "{sieve_dup}");
    assert_eq!(sieve_left.len(), 2, "{sieve_left:?}");
    assert_eq!(sieve_left[1].1[0]["t"], "stopped");
    let (_, reimported) =
        with_outlook(&dup_folders, |cx| read(sieve_dup.as_bytes(), "me@outlook.test", cx))
            .unwrap();
    assert_eq!(reimported.len(), 1);
    assert_eq!(reimported[0].rule["enabled"], false);

    // Omitting an unrepresentable enabled Inbox stop (e.g. regex) prevents a later executable
    // `discard;` in `to_sieve`, while omitting an Archive-only non-Inbox stop does NOT block it.
    let regex_stop = json!({
        "name": "Regex VIP stop",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "subject", "op": "regex", "value": "^vip"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let inbox_purge = json!({
        "name": "Inbox purge",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let (sieve_purge, purge_left) =
        to_sieve(&[regex_stop, inbox_purge.clone()], &dup_folders, &json!({}), false, true);
    assert!(!code(&sieve_purge).contains("discard;"), "{sieve_purge}");
    assert_eq!(purge_left.len(), 2, "{purge_left:?}");
    assert_eq!(purge_left[1].1[0]["t"], "stopped");

    let arch_only_stop = json!({
        "name": "Archive only stop",
        "enabled": true,
        "folder": "d-arch",
        "includeSubfolders": false,
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let (sieve_ok_purge, ok_left) =
        to_sieve(&[arch_only_stop, inbox_purge], &dup_folders, &json!({}), false, true);
    assert_eq!(code(&sieve_ok_purge).matches("discard;").count(), 1, "{sieve_ok_purge}");
    assert_eq!(ok_left.len(), 1, "{ok_left:?}");

    // 2. Native Outlook RWZ import: rejected (null) or partial-disabled enabled stop (`0x142`)
    // disables subsequent enabled rules with `stopped`, while non-stop / disabled-stop controls
    // leave subsequent rules enabled.
    let rwz_null_stop = rwz(&[
        (
            "VIP missing stop",
            true,
            vec![
                arrives(),
                part(0xCB, people("vip@example.test")),
                part(0x12C, folder("NoSuchFolder")),
                bare(0x142),
            ],
        ),
        (
            "Subject x to Shipping",
            true,
            vec![
                arrives(),
                part(0xCD, Rwz::default().text("x")),
                part(0x12C, folder("Shipping")),
            ],
        ),
    ]);
    let (kind, rwz_res) = read_here(&rwz_null_stop).unwrap();
    assert_eq!(kind, Kind::Outlook);
    assert_eq!(rwz_res.len(), 2);
    assert!(rwz_res[0].rule.is_null());
    assert_eq!(rwz_res[1].rule["enabled"], false);
    assert_eq!(rwz_res[1].gaps[0]["t"], "stopped");

    let rwz_partial_stop = rwz(&[
        (
            "VIP partial stop",
            true,
            vec![
                arrives(),
                part(0xCB, people("vip@example.test")),
                bare(0x14C),
                part(0x12C, folder("NoSuchFolder")),
                bare(0x142),
            ],
        ),
        (
            "Subject x to Shipping",
            true,
            vec![
                arrives(),
                part(0xCD, Rwz::default().text("x")),
                part(0x12C, folder("Shipping")),
            ],
        ),
    ]);
    let (_, rwz_part) = read_here(&rwz_partial_stop).unwrap();
    assert_eq!(rwz_part[0].rule["enabled"], false);
    assert_eq!(rwz_part[1].rule["enabled"], false);
    assert_eq!(rwz_part[1].gaps[0]["t"], "stopped");

    let rwz_non_stop = rwz(&[
        (
            "VIP missing non-stop",
            true,
            vec![
                arrives(),
                part(0xCB, people("vip@example.test")),
                part(0x12C, folder("NoSuchFolder")),
            ],
        ),
        (
            "Subject x to Shipping",
            true,
            vec![
                arrives(),
                part(0xCD, Rwz::default().text("x")),
                part(0x12C, folder("Shipping")),
            ],
        ),
    ]);
    let (_, rwz_ok) = read_here(&rwz_non_stop).unwrap();
    assert!(rwz_ok[1].gaps.is_empty());
    assert_eq!(rwz_ok[1].rule["enabled"], true);

    // 3. Execution-aware deduplication: an existing enabled VIP stop with malformed `sweep.folder`
    // cannot execute in `Prepared::rules_for`, so it must NEVER satisfy deduplication for a valid
    // imported VIP stop; and an existing disabled valid VIP stop must disable later rules.
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    let cfg = json!({
        "id": "out",
        "email": "me@outlook.test",
        "provider": "outlook",
        "folders": [
            {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
            {"id": "d-arch", "name": "Archive", "role": "archive", "parentFolderId": ""},
            {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
        ]
    });
    store.save_config("out", &cfg).unwrap();
    store
        .save_item(
            "out",
            "Rules",
            json!({
                "id": "r-bad-sweep-vip",
                "name": "Malformed VIP stop",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "sweep": {"sender": "vip@example.test", "folder": 42, "scope": "All messages", "destination": "d-arch"},
                "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-arch"}],
            }),
        )
        .unwrap();
    let valid_pair = serde_json::to_vec(&json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "d-in": {"name": "Inbox", "role": "inbox"},
            "d-arch": {"name": "Archive", "role": "archive"},
            "d-ship": {"name": "Shipping", "role": ""},
        },
        "templates": {},
        "rules": [
            {
                "name": "VIP to Archive",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-arch"}],
            },
            ship_after,
        ]
    }))
    .unwrap();
    let rep = crate::jobs::import_rules(&store, "out", &valid_pair, chrono::Utc::now()).unwrap();
    assert_eq!(rep["added"], 2, "valid VIP stop must not be dropped as duplicate of malformed sweep: {rep}");
    assert_eq!(rep["already"], 0, "{rep}");
    let saved_rules = store.rules("out").unwrap();
    let prep = crate::rules::Prepared::new(&cfg, &saved_rules);
    let vip_x = json!({"folder": "d-in", "subject": "x", "from": {"emailAddress": {"address": "vip@example.test"}}});
    let (matched, stopped) = prep.rules_for(&vip_x, now, &past);
    assert!(stopped, "valid VIP stop must execute and stop before Shipping");
    assert_eq!(matched.len(), 1);
    assert_eq!(matched[0].actions[0]["value"], "d-arch");

    // Existing disabled valid VIP stop deduplicates as `already == 1` and disables Shipping.
    store.save_config("out-off", &cfg).unwrap();
    store
        .save_item(
            "out-off",
            "Rules",
            json!({
                "id": "r-off-vip",
                "name": "VIP to Archive",
                "enabled": false,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-arch"}],
            }),
        )
        .unwrap();
    let rep_off =
        crate::jobs::import_rules(&store, "out-off", &valid_pair, chrono::Utc::now()).unwrap();
    assert_eq!(rep_off["already"], 1, "{rep_off}");
    assert_eq!(rep_off["added"], 1, "{rep_off}");
    assert_eq!(rep_off["off"], 1, "{rep_off}");
    let off_rules = store.rules("out-off").unwrap();
    let prep_off = crate::rules::Prepared::new(&cfg, &off_rules);
    let (matched_off, _) = prep_off.rules_for(&vip_x, now, &past);
    assert!(matched_off.is_empty(), "VIP mail must not move to Shipping when VIP stop is off");
}

#[test]
fn malformed_action_stop_execution_order_dedup_and_unicode_address_stop_guards() {
    let now = 1_800_000_000_000_000i64;
    let past = crate::rules::PastKept::new();
    let folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-arch", "Archive", "archive", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
        outlook_folder("d-trash", "Deleted Items", "trash", ""),
    ];
    let cfg = json!({
        "id": "out",
        "email": "me@outlook.test",
        "provider": "outlook",
        "folders": [
            {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
            {"id": "d-arch", "name": "Archive", "role": "archive", "parentFolderId": ""},
            {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
            {"id": "d-trash", "name": "Deleted Items", "role": "trash", "parentFolderId": ""},
        ]
    });

    // 1. Malformed Outlook action (`{"type":"move","value":42}`) on an enabled Inbox VIP stop
    // STILL matches and stops in `Prepared::rules_for`. Exporting must therefore treat its
    // omission as a lost stop across JSON export, embedded Sieve JSON, and executable Sieve.
    let bad_action_vip_stop = json!({
        "id": "r-bad-act-vip",
        "name": "VIP malformed action stop",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": 42}],
    });
    let ship_after = json!({
        "name": "Subject x to Shipping",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-ship"}],
    });
    let purge_after = json!({
        "name": "Subject x purge",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let vip_x = json!({
        "folder": "d-in",
        "subject": "x",
        "from": {"emailAddress": {"address": "vip@example.test"}},
    });
    let runtime_rules = [bad_action_vip_stop.clone(), ship_after.clone()];
    let prep_rt = crate::rules::Prepared::new(&cfg, &runtime_rules);
    let (rt_matched, rt_stopped) = prep_rt.rules_for(&vip_x, now, &past);
    assert!(rt_stopped, "malformed-action rule still stops at runtime");
    assert_eq!(rt_matched.len(), 1);
    assert_eq!(rt_matched[0].rule["id"], "r-bad-act-vip");

    let (exp_json, exp_left) = export_json(
        &[bad_action_vip_stop.clone(), ship_after.clone()],
        &folders,
        &json!({}),
        true,
    );
    assert_eq!(exp_json["rules"].as_array().unwrap().len(), 1);
    assert_eq!(exp_json["rules"][0]["enabled"], false);
    assert_eq!(exp_left.len(), 2, "{exp_left:?}");
    assert_eq!(exp_left[1].1[0]["t"], "stopped");

    let (sieve_purge, sieve_left) = to_sieve(
        &[bad_action_vip_stop, purge_after],
        &folders,
        &json!({}),
        false,
        true,
    );
    assert!(!code(&sieve_purge).contains("discard;"), "{sieve_purge}");
    assert_eq!(sieve_left.len(), 2, "{sieve_left:?}");
    assert_eq!(sieve_left[1].1[0]["t"], "stopped");
    let (_, reimported) =
        with_outlook(&folders, |cx| read(sieve_purge.as_bytes(), "me@outlook.test", cx)).unwrap();
    assert_eq!(reimported.len(), 1);
    assert_eq!(reimported[0].rule["enabled"], false);

    // 2. Deduplication must validate actual `Store::rules` execution order without reordering
    // existing unrelated rules. An enabled VIP stop with id `"r-vip"` and no `order` sorts
    // AFTER newly generated timestamp IDs, so importing `[VIP stop, Shipping]` must disable
    // Shipping rather than letting Shipping run before `r-vip`.
    let tmp = tempfile::tempdir().unwrap();
    let store = crate::store::Store::open(tmp.path()).unwrap();
    store.save_config("out-late", &cfg).unwrap();
    store
        .save_item(
            "out-late",
            "Rules",
            json!({
                "id": "r-unrelated",
                "name": "Unrelated",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "zz"}],
                "exceptions": [],
                "actions": [{"type": "flag"}],
            }),
        )
        .unwrap();
    store
        .save_item(
            "out-late",
            "Rules",
            json!({
                "id": "r-vip",
                "name": "VIP to Archive",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-arch"}],
            }),
        )
        .unwrap();
    let pair_bytes = serde_json::to_vec(&json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "d-in": {"name": "Inbox", "role": "inbox"},
            "d-arch": {"name": "Archive", "role": "archive"},
            "d-ship": {"name": "Shipping", "role": ""},
        },
        "templates": {},
        "rules": [
            {
                "name": "VIP to Archive",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-arch"}],
            },
            ship_after.clone(),
        ]
    }))
    .unwrap();
    let late_rep =
        crate::jobs::import_rules(&store, "out-late", &pair_bytes, chrono::Utc::now()).unwrap();
    assert_eq!(late_rep["already"], 1, "{late_rep}");
    assert_eq!(late_rep["added"], 1, "{late_rep}");
    assert_eq!(late_rep["off"], 1, "{late_rep}");
    // Existing rules were not reordered or given synthetic `order` values.
    assert!(store.record("out-late", "Rules", "r-vip").unwrap()["order"].is_null());
    assert!(store.record("out-late", "Rules", "r-unrelated").unwrap()["order"].is_null());
    let late_rules = store.rules("out-late").unwrap();
    let prep_late = crate::rules::Prepared::new(&cfg, &late_rules);
    let (late_matched, late_stopped) = prep_late.rules_for(&vip_x, now, &past);
    assert!(late_stopped);
    assert_eq!(late_matched.len(), 1);
    assert_eq!(late_matched[0].rule["id"], "r-vip");
    assert_eq!(late_matched[0].actions[0]["value"], "d-arch");

    // Positive control: when existing `r-vip` has `order: 1` (genuinely precedes newly saved
    // rules in `Store::rules`), Shipping imports enabled and VIP mail still stops at `r-vip`.
    store.save_config("out-ordered", &cfg).unwrap();
    store
        .save_item(
            "out-ordered",
            "Rules",
            json!({
                "id": "r-vip",
                "order": 1,
                "name": "VIP to Archive",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-arch"}],
            }),
        )
        .unwrap();
    let ord_rep =
        crate::jobs::import_rules(&store, "out-ordered", &pair_bytes, chrono::Utc::now()).unwrap();
    assert_eq!(ord_rep["already"], 1, "{ord_rep}");
    assert_eq!(ord_rep["added"], 1, "{ord_rep}");
    assert_eq!(ord_rep["off"], 0, "{ord_rep}");
    let ord_rules = store.rules("out-ordered").unwrap();
    let prep_ord = crate::rules::Prepared::new(&cfg, &ord_rules);
    let (ord_vip, ord_stopped) = prep_ord.rules_for(&vip_x, now, &past);
    assert!(ord_stopped);
    assert_eq!(ord_vip.len(), 1);
    assert_eq!(ord_vip[0].actions[0]["value"], "d-arch");
    let non_vip_x = json!({
        "folder": "d-in",
        "subject": "x",
        "from": {"emailAddress": {"address": "other@example.test"}},
    });
    let (ord_other, _) = prep_ord.rules_for(&non_vip_x, now, &past);
    assert_eq!(ord_other.len(), 1);
    assert_eq!(ord_other[0].actions[0]["value"], "d-ship");

    // 3. Sieve `address :comparator "i;unicode-casemap"` disagrees with Bareed's
    // `fold_address_raw` (`ß` != `ss`), so neither direct `stop;` nor nested unconditional
    // `if true { stop; }` may treat it as an exact exception guarding a later Shipping move.
    let run_outlook = |script: &str| {
        with_outlook(&folders, |cx| {
            read(script.as_bytes(), "me@outlook.test", cx)
        })
        .unwrap()
        .1
    };
    for script in [
        "require [\"fileinto\", \"comparator-i;unicode-casemap\"];\r\nif address :comparator \"i;unicode-casemap\" :is \"from\" \"straße@example.test\" { keep; if true { stop; } }\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\", \"comparator-i;unicode-casemap\"];\r\nif address :comparator \"i;unicode-casemap\" :is \"from\" \"straße@example.test\" { keep; stop; }\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\", \"comparator-i;unicode-casemap\"];\r\nif address :comparator \"i;unicode-casemap\" :is \"to\" \"straße@example.test\" { keep; if true { stop; } }\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\", \"comparator-i;unicode-casemap\"];\r\nif address :comparator \"i;unicode-casemap\" :is \"to\" \"straße@example.test\" { keep; stop; }\r\nif header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
    ] {
        let out = run_outlook(script);
        assert!(
            out[1].rule.is_null(),
            "unicode address stop must not silently let STRASSE@example.test move: {script} => {:?}",
            out[1]
        );
    }

    // Positive control: ASCII `address :is "to"` (which evaluates all recipients) with nested
    // unconditional `if true { stop; }` agrees with `fold_address_raw` and excludes VIP mail
    // accurately in `Prepared::rules_for`.
    let ascii_nested_stop = concat!(
        "require [\"fileinto\"];\r\n",
        "if address :is \"to\" \"vip@example.test\" { keep; if true { stop; } }\r\n",
        "if header :contains \"subject\" \"x\" { fileinto \"Shipping\"; }\r\n",
    );
    let ok_ascii = run_outlook(ascii_nested_stop);
    assert!(ok_ascii[1].gaps.is_empty() && ok_ascii[1].rule["enabled"] == true, "{:?}", ok_ascii[1]);
    let ascii_rules = [ok_ascii[1].rule.clone()];
    let prep_ascii = crate::rules::Prepared::new(&cfg, &ascii_rules);
    let to_vip_x = json!({
        "folder": "d-in",
        "subject": "x",
        "from": {"emailAddress": {"address": "a@example.test"}},
        "toRecipients": [{"emailAddress": {"address": "vip@example.test"}}],
    });
    let to_other_x = json!({
        "folder": "d-in",
        "subject": "x",
        "from": {"emailAddress": {"address": "a@example.test"}},
        "toRecipients": [{"emailAddress": {"address": "other@example.test"}}],
    });
    assert!(prep_ascii.rules_for(&to_vip_x, now, &past).0.is_empty());
    assert_eq!(prep_ascii.rules_for(&to_other_x, now, &past).0.len(), 1);
}

#[test]
fn atomic_rule_publish_mixed_order_conflict_and_unicode_sieve_export_guards() {
    let now = 1_800_000_000_000_000i64;
    let past = crate::rules::PastKept::new();
    let folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-arch", "Archive", "archive", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
        outlook_folder("d-trash", "Deleted Items", "trash", ""),
    ];
    let cfg = json!({
        "id": "out",
        "email": "me@outlook.test",
        "provider": "outlook",
        "folders": [
            {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
            {"id": "d-arch", "name": "Archive", "role": "archive", "parentFolderId": ""},
            {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
            {"id": "d-trash", "name": "Deleted Items", "role": "trash", "parentFolderId": ""},
        ]
    });

    // 1. Atomic single-publish & failure safety for ordered rule insertion:
    // - Impossible `after_id` (`"~"`) fails without persisting any partial/enabled rule.
    // - Single commit publishes disabled state directly without ever exposing an enabled
    //   Shipping rule to concurrent readers or overwriting `"r-vip"`.
    let tmp = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(crate::store::Store::open(tmp.path()).unwrap());
    store.save_config("out-atomic", &cfg).unwrap();
    let vip_rule = json!({
        "id": "r-vip",
        "name": "VIP to Archive",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-arch"}],
    });
    store
        .save_item("out-atomic", "Rules", vip_rule.clone())
        .unwrap();
    let ship_rule = json!({
        "name": "Subject x to Shipping",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-ship"}],
    });
    // Failure to allocate an ID strictly greater than `"~"` leaves the store untouched.
    assert!(store
        .insert_rule_ordered("out-atomic", "~", ship_rule.clone(), |_, _| {})
        .is_err());
    assert_eq!(store.rules("out-atomic").unwrap().len(), 1);

    // Concurrent reader polling `store.rules` during import of `[VIP stop, Shipping]`
    // with un-ordered existing `"r-vip"` must NEVER observe Shipping with `enabled == true`.
    let pair_bytes = serde_json::to_vec(&json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "d-in": {"name": "Inbox", "role": "inbox"},
            "d-arch": {"name": "Archive", "role": "archive"},
            "d-ship": {"name": "Shipping", "role": ""},
        },
        "templates": {},
        "rules": [
            {
                "name": "VIP to Archive",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-arch"}],
            },
            ship_rule.clone(),
        ]
    }))
    .unwrap();
    let done = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let saw_enabled_ship = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let reader_store = store.clone();
    let reader_done = done.clone();
    let reader_flag = saw_enabled_ship.clone();
    let reader = std::thread::spawn(move || {
        while !reader_done.load(std::sync::atomic::Ordering::Acquire) {
            if let Ok(list) = reader_store.rules("out-atomic") {
                if list
                    .iter()
                    .any(|r| r["name"] == "Subject x to Shipping" && r["enabled"] == true)
                {
                    reader_flag.store(true, std::sync::atomic::Ordering::Release);
                    break;
                }
            }
            std::thread::yield_now();
        }
    });
    let rep =
        crate::jobs::import_rules(&store, "out-atomic", &pair_bytes, chrono::Utc::now()).unwrap();
    done.store(true, std::sync::atomic::Ordering::Release);
    reader.join().unwrap();
    assert!(
        !saw_enabled_ship.load(std::sync::atomic::Ordering::Acquire),
        "concurrent reader must never observe an intermediate enabled Shipping rule"
    );
    assert_eq!(rep["already"], 1, "{rep}");
    assert_eq!(rep["added"], 1, "{rep}");
    assert_eq!(rep["off"], 1, "{rep}");
    assert_eq!(
        store.record("out-atomic", "Rules", "r-vip").unwrap()["name"],
        "VIP to Archive"
    );

    // 2. Mixed-order duplicate detection (P2): importing `[new VIP stop, existing Shipping at
    // order 1]` detects and reports the ordering conflict without altering existing rules.
    store.save_config("out-mixed", &cfg).unwrap();
    store
        .save_item(
            "out-mixed",
            "Rules",
            json!({
                "id": "r-ship-first",
                "order": 1,
                "name": "Subject x to Shipping",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-ship"}],
            }),
        )
        .unwrap();
    store
        .save_item(
            "out-mixed",
            "Rules",
            json!({
                "id": "r-other",
                "order": 2,
                "name": "Unrelated",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": false,
                "conditions": [{"field": "subject", "op": "contains", "value": "zzz"}],
                "exceptions": [],
                "actions": [{"type": "flag"}],
            }),
        )
        .unwrap();
    let mixed_bytes = serde_json::to_vec(&json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "d-in": {"name": "Inbox", "role": "inbox"},
            "d-arch": {"name": "Archive", "role": "archive"},
            "d-ship": {"name": "Shipping", "role": ""},
        },
        "templates": {},
        "rules": [
            {
                "name": "VIP to Archive",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-arch"}],
            },
            {
                "name": "Subject x to Shipping",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-ship"}],
            },
        ]
    }))
    .unwrap();
    let mixed_rep =
        crate::jobs::import_rules(&store, "out-mixed", &mixed_bytes, chrono::Utc::now()).unwrap();
    assert_eq!(mixed_rep["added"], 1, "{mixed_rep}");
    assert_eq!(mixed_rep["already"], 1, "{mixed_rep}");
    let mixed_left = mixed_rep["left"].as_array().unwrap();
    assert_eq!(mixed_left.len(), 1, "{mixed_left:?}");
    assert_eq!(mixed_left[0]["label"], "Subject x to Shipping");
    assert_eq!(mixed_left[0]["gaps"][0]["t"], "stopped");
    // Existing rules were not reordered.
    assert_eq!(
        store.record("out-mixed", "Rules", "r-ship-first").unwrap()["order"],
        1
    );
    assert_eq!(
        store.record("out-mixed", "Rules", "r-other").unwrap()["order"],
        2
    );
    let mixed_rules = store.rules("out-mixed").unwrap();
    assert_eq!(mixed_rules[0]["id"], "r-ship-first");

    // Positive control: existing duplicates already in file order produce no conflict.
    store.save_config("out-inorder", &cfg).unwrap();
    store
        .save_item(
            "out-inorder",
            "Rules",
            json!({
                "id": "r-vip-1",
                "order": 1,
                "name": "VIP to Archive",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-arch"}],
            }),
        )
        .unwrap();
    store
        .save_item(
            "out-inorder",
            "Rules",
            json!({
                "id": "r-ship-2",
                "order": 2,
                "name": "Subject x to Shipping",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-ship"}],
            }),
        )
        .unwrap();
    let inorder_rep =
        crate::jobs::import_rules(&store, "out-inorder", &mixed_bytes, chrono::Utc::now())
            .unwrap();
    assert_eq!(inorder_rep["already"], 2, "{inorder_rep}");
    assert_eq!(inorder_rep["left"], json!([]), "{inorder_rep}");

    // Mixed-order duplicate that ALREADY carries another conversion gap (unsupported extra
    // action `"launch"`) must report BOTH gaps (`unavailable` AND `stopped`) in `left`.
    store.save_config("out-mixed-gap", &cfg).unwrap();
    store
        .save_item(
            "out-mixed-gap",
            "Rules",
            json!({
                "id": "r-ship-first",
                "order": 1,
                "name": "Subject x to Shipping",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-ship"}],
            }),
        )
        .unwrap();
    let mixed_gap_bytes = serde_json::to_vec(&json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {
            "d-in": {"name": "Inbox", "role": "inbox"},
            "d-arch": {"name": "Archive", "role": "archive"},
            "d-ship": {"name": "Shipping", "role": ""},
        },
        "templates": {},
        "rules": [
            {
                "name": "VIP to Archive",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
                "exceptions": [],
                "actions": [{"type": "move", "value": "d-arch"}],
            },
            {
                "name": "Subject x to Shipping",
                "enabled": true,
                "folder": "d-in",
                "mode": "all",
                "stop": true,
                "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
                "exceptions": [],
                "actions": [{"type": "launch", "value": "cmd"}, {"type": "move", "value": "d-ship"}],
            },
        ]
    }))
    .unwrap();
    let mixed_gap_rep =
        crate::jobs::import_rules(&store, "out-mixed-gap", &mixed_gap_bytes, chrono::Utc::now())
            .unwrap();
    assert_eq!(mixed_gap_rep["added"], 1, "{mixed_gap_rep}");
    assert_eq!(mixed_gap_rep["already"], 1, "{mixed_gap_rep}");
    let mg_left = mixed_gap_rep["left"].as_array().unwrap();
    assert_eq!(mg_left.len(), 1, "{mg_left:?}");
    let mg_types: Vec<&str> = mg_left[0]["gaps"]
        .as_array()
        .unwrap()
        .iter()
        .map(|g| g["t"].as_str().unwrap())
        .collect();
    assert!(
        mg_types.contains(&"unavailable") && mg_types.contains(&"stopped"),
        "report must keep both conversion gap and ordering conflict: {mg_left:?}"
    );

    // 3. Executable Sieve export RFC 5228 / RFC 5051 comparator safety:
    // Because neither RFC 5228 `i;ascii-casemap` nor RFC 5051 `i;unicode-casemap` implements
    // Bareed's full `CaseFolding.txt` (`ß` -> `ss` without decomposition):
    // - A stopping guard `subject equals "STRASSE"` cannot prove `Straße` stops under Sieve,
    //   so dependent `Stra` purge MUST be suppressed (ZERO `discard;`) in direct executable
    //   output while embedded JSON still preserves both rules for Bareed round-trip.
    let strasse_stop = json!({
        "name": "STRASSE stop",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "subject", "op": "equals", "value": "STRASSE"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let stra_purge = json!({
        "name": "Stra purge",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "Stra"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    // Confirm Bareed runtime stops on `Straße` for `[strasse_stop, stra_purge]`.
    let rt_pair = [strasse_stop.clone(), stra_purge.clone()];
    let prep_rt = crate::rules::Prepared::new(&cfg, &rt_pair);
    let msg_strasse = json!({
        "folder": "d-in",
        "subject": "Straße",
        "from": {"emailAddress": {"address": "a@example.test"}},
    });
    let (m_rt, stopped_rt) = prep_rt.rules_for(&msg_strasse, now, &past);
    assert!(stopped_rt && m_rt.len() == 1 && m_rt[0].rule["name"] == "STRASSE stop");

    let (sieve_text, sieve_left) = to_sieve(
        &[strasse_stop.clone(), stra_purge.clone()],
        &folders,
        &json!({}),
        false,
        true,
    );
    let exec = code(&sieve_text);
    assert!(Script::parse(&exec).is_ok(), "{exec}");
    assert!(
        !exec.contains("discard;"),
        "dependent discard must be suppressed when STRASSE stop cannot match Straße under RFC Sieve: {exec}"
    );
    assert!(
        !exec.contains("comparator-i;unicode-casemap"),
        "must not emit RFC 5051 comparator claiming full case-folding equivalence: {exec}"
    );
    assert_eq!(sieve_left.len(), 1, "{sieve_left:?}");
    assert_eq!(sieve_left[0].0, "Stra purge");
    assert_eq!(sieve_left[0].1[0]["t"], "stopped");
    // Embedded JSON still preserves both rules intact for Bareed round-trip.
    let (_, roundtrip) =
        with_outlook(&folders, |cx| read(sieve_text.as_bytes(), "me@outlook.test", cx)).unwrap();
    assert_eq!(roundtrip.len(), 2, "{roundtrip:?}");
    for (got, want) in roundtrip.iter().zip([&strasse_stop, &stra_purge]) {
        for field in ["name", "enabled", "stop", "folder", "conditions", "exceptions", "actions"] {
            assert_eq!(got.rule[field], want[field], "{field}");
        }
    }

    // Decomposed `Cafe\u{0301}` vs precomposed `Café`: Bareed does NOT match `Cafe\u{0301}`
    // against `Café`. Exported Sieve uses `i;ascii-casemap` (NO RFC 5051 decomposition), so
    // `Café` purge never widens to `Cafe\u{0301}`; and a `Café` stopping guard suppresses a
    // dependent `discard;` because `i;ascii-casemap` cannot match `CAFÉ`.
    let cafe_purge = json!({
        "name": "Cafe purge",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "equals", "value": "Caf\u{00e9}"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let cafe_rules = [cafe_purge.clone()];
    let prep_cafe = crate::rules::Prepared::new(&cfg, &cafe_rules);
    let decomposed_cafe = json!({
        "folder": "d-in",
        "subject": "Cafe\u{0301}",
        "from": {"emailAddress": {"address": "a@example.test"}},
    });
    assert!(prep_cafe.rules_for(&decomposed_cafe, now, &past).0.is_empty());
    let (sieve_cafe, cafe_left) =
        to_sieve(&[cafe_purge], &folders, &json!({}), false, true);
    assert!(cafe_left.is_empty(), "{cafe_left:?}");
    let exec_cafe = code(&sieve_cafe);
    assert!(
        !exec_cafe.contains("comparator-i;unicode-casemap"),
        "must not emit RFC 5051 decomposing comparator that widens Café to Cafe\\u0301: {exec_cafe}"
    );
    assert!(exec_cafe.contains("header :is \"subject\" \"Caf\u{00e9}\""), "{exec_cafe}");
    assert!(exec_cafe.contains("discard;"), "{exec_cafe}");

    let cafe_stop = json!({
        "name": "Cafe stop",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "subject", "op": "equals", "value": "Caf\u{00e9}"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let (sieve_cafe_stop, cafe_stop_left) =
        to_sieve(&[cafe_stop, stra_purge.clone()], &folders, &json!({}), false, true);
    assert!(!code(&sieve_cafe_stop).contains("discard;"), "{sieve_cafe_stop}");
    assert_eq!(cafe_stop_left[0].1[0]["t"], "stopped");

    // Non-ASCII cased address stopping guard cannot be represented equivalently in Sieve ->
    // omitted and suppresses subsequent executable `discard;`.
    let unicode_addr_stop = json!({
        "name": "Unicode addr stop",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "sender", "op": "equals", "value": "straße@example.test"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let (sieve_addr, addr_left) =
        to_sieve(&[unicode_addr_stop, stra_purge], &folders, &json!({}), false, true);
    assert!(!code(&sieve_addr).contains("discard;"), "{sieve_addr}");
    assert_eq!(addr_left.len(), 2, "{addr_left:?}");
    assert_eq!(addr_left[1].1[0]["t"], "stopped");

    // Purge rule with an inexact subject exception (`STRASSE` missing `Straße` under RFC Sieve)
    // must fail closed rather than emitting executable `discard;` that would purge `Straße`.
    let purge_with_exc = json!({
        "name": "Purge with STRASSE exception",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "Stra"}],
        "exceptions": [{"field": "subject", "op": "equals", "value": "STRASSE"}],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let (sieve_exc, exc_left) =
        to_sieve(&[purge_with_exc], &folders, &json!({}), false, true);
    assert!(!code(&sieve_exc).contains("discard;"), "{sieve_exc}");
    assert_eq!(exc_left.len(), 1, "{exc_left:?}");
    assert_eq!(exc_left[0].1[0]["t"], "sieve");

    // Positive controls: provably exact ASCII guards (pure ASCII address stop, and ASCII
    // subject with no Unicode case-folding collision letters like `"ORDER-42"`) emit both
    // `stop;` and dependent `discard;` cleanly without `comparator-i;unicode-casemap`.
    let ascii_addr_stop = json!({
        "name": "ASCII VIP stop",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let x_purge = json!({
        "name": "X purge",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let (sieve_ascii, ascii_left) =
        to_sieve(&[ascii_addr_stop, x_purge], &folders, &json!({}), false, true);
    assert!(ascii_left.is_empty(), "{ascii_left:?}");
    let exec_ascii = code(&sieve_ascii);
    assert!(Script::parse(&exec_ascii).is_ok(), "{exec_ascii}");
    assert!(!exec_ascii.contains("comparator-i;unicode-casemap"), "{exec_ascii}");
    assert!(exec_ascii.contains("comparator-i;ascii-numeric"), "{exec_ascii}");
    assert!(exec_ascii.contains("\"relational\""), "{exec_ascii}");
    assert!(
        exec_ascii.contains("address :count \"eq\" :comparator \"i;ascii-numeric\" \"from\" \"1\""),
        "{exec_ascii}"
    );
    assert!(exec_ascii.contains("address :is \"from\" \"vip@example.test\""), "{exec_ascii}");
    assert!(
        exec_ascii.contains("} elsif address :is \"from\" \"vip@example.test\" {"),
        "{exec_ascii}"
    );
    assert!(exec_ascii.contains("discard;"), "{exec_ascii}");

    let exact_subj_stop = json!({
        "name": "ORDER-42 stop",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "subject", "op": "equals", "value": "ORDER-42"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let overlapping_order_purge = json!({
        "name": "ORDER purge",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "ORDER"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    // Confirm overlapping Bareed runtime behavior: `ORDER-42` stops at Rule 1 while `ORDER-99`
    // reaches Rule 2; and exported executable Sieve preserves both cleanly.
    let order_pair = [exact_subj_stop.clone(), overlapping_order_purge.clone()];
    let prep_order = crate::rules::Prepared::new(&cfg, &order_pair);
    let msg_order_42 = json!({
        "folder": "d-in",
        "subject": "ORDER-42",
        "from": {"emailAddress": {"address": "a@example.test"}},
    });
    let msg_order_99 = json!({
        "folder": "d-in",
        "subject": "ORDER-99",
        "from": {"emailAddress": {"address": "a@example.test"}},
    });
    let (m42, s42) = prep_order.rules_for(&msg_order_42, now, &past);
    assert!(s42 && m42.len() == 1 && m42[0].rule["name"] == "ORDER-42 stop");
    let (m99, s99) = prep_order.rules_for(&msg_order_99, now, &past);
    assert!(!s99 && m99.len() == 1 && m99[0].rule["name"] == "ORDER purge");
    let (sieve_exact_subj, exact_left) = to_sieve(
        &[exact_subj_stop, overlapping_order_purge],
        &folders,
        &json!({}),
        false,
        true,
    );
    assert!(exact_left.is_empty(), "{exact_left:?}");
    let exec_exact_subj = code(&sieve_exact_subj);
    assert!(exec_exact_subj.contains("header :is \"subject\" \"ORDER-42\""), "{exec_exact_subj}");
    assert!(exec_exact_subj.contains("header :contains \"subject\" \"ORDER\""), "{exec_exact_subj}");
    assert!(exec_exact_subj.contains("stop;"), "{exec_exact_subj}");
    assert!(exec_exact_subj.contains("discard;"), "{exec_exact_subj}");
}

#[test]
fn executable_sieve_rejects_wildcard_qmark_specialcasing_addr_reference_and_body_widening() {
    let now = 1_800_000_000_000_000i64;
    let past = crate::rules::PastKept::new();
    let folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
        outlook_folder("d-trash", "Deleted Items", "trash", ""),
    ];
    let cfg = json!({
        "id": "out",
        "email": "me@outlook.test",
        "provider": "outlook",
        "folders": [
            {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
            {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
            {"id": "d-trash", "name": "Deleted Items", "role": "trash", "parentFolderId": ""},
        ]
    });
    let msg_e1 = json!({
        "folder": "d-in",
        "subject": "\u{00e9}1",
        "from": {"emailAddress": {"address": "a@example.test"}},
    });

    // 1. Wildcard `?` (UTF-8 char vs RFC 5228 octet): all three table cases for `é1`, plus
    // header and address wildcards with `?`, must never emit unsafe `discard;` in executable
    // Sieve, while embedded JSON still preserves the rules for Bareed round-trip.
    let stop_q1 = json!({
        "name": "Stop ?1",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "subject", "op": "wildcard", "value": "?1"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let purge_contains_1 = json!({
        "name": "Purge contains 1",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "1"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let rt_q1 = [stop_q1.clone(), purge_contains_1.clone()];
    let (m_q1, s_q1) = crate::rules::Prepared::new(&cfg, &rt_q1).rules_for(&msg_e1, now, &past);
    assert!(s_q1 && m_q1.len() == 1 && m_q1[0].rule["name"] == "Stop ?1");

    let (sieve_q1, left_q1) = to_sieve(
        &[stop_q1.clone(), purge_contains_1.clone()],
        &folders,
        &json!({}),
        false,
        true,
    );
    assert!(!code(&sieve_q1).contains("discard;"), "{sieve_q1}");
    assert_eq!(left_q1.len(), 2, "{left_q1:?}");
    assert_eq!(left_q1[0].1[0]["t"], "sieve");
    assert_eq!(left_q1[1].1[0]["t"], "stopped");
    let (_, rt_back) =
        with_outlook(&folders, |cx| read(sieve_q1.as_bytes(), "me@outlook.test", cx)).unwrap();
    assert_eq!(rt_back.len(), 2);
    for (got, want) in rt_back.iter().zip([&stop_q1, &purge_contains_1]) {
        for field in ["name", "enabled", "stop", "folder", "conditions", "exceptions", "actions"] {
            assert_eq!(got.rule[field], want[field], "{field}");
        }
    }

    // Case 2: Purge on `contains 1`, except `?1`.
    let purge_except_q1 = json!({
        "name": "Purge 1 except ?1",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "1"}],
        "exceptions": [{"field": "subject", "op": "wildcard", "value": "?1"}],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    assert!(crate::rules::Prepared::new(&cfg, std::slice::from_ref(&purge_except_q1))
        .rules_for(&msg_e1, now, &past)
        .0
        .is_empty());
    let (sieve_exc_q1, left_exc_q1) =
        to_sieve(&[purge_except_q1], &folders, &json!({}), false, true);
    assert!(!code(&sieve_exc_q1).contains("discard;"), "{sieve_exc_q1}");
    assert_eq!(left_exc_q1.len(), 1, "{left_exc_q1:?}");
    assert_eq!(left_exc_q1[0].1[0]["t"], "sieve");

    // Case 3: Positive purge on `??1` (Bareed does NOT match `é1`; Sieve would match 2 octets + `1`).
    let purge_qq1 = json!({
        "name": "Purge ??1",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "wildcard", "value": "??1"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    assert!(crate::rules::Prepared::new(&cfg, std::slice::from_ref(&purge_qq1))
        .rules_for(&msg_e1, now, &past)
        .0
        .is_empty());
    let (sieve_qq1, left_qq1) = to_sieve(&[purge_qq1], &folders, &json!({}), false, true);
    assert!(!code(&sieve_qq1).contains("discard;"), "{sieve_qq1}");
    assert_eq!(left_qq1.len(), 1, "{left_qq1:?}");
    assert_eq!(left_qq1[0].1[0]["t"], "sieve");

    // Header and address `?` wildcards are also rejected in executable Sieve.
    for cond_json in [
        json!({"field": "header", "header": "X-Tag", "op": "wildcard", "value": "??1"}),
        json!({"field": "sender", "op": "wildcard", "value": "??@example.test"}),
    ] {
        let r = json!({
            "name": "Qmark rule",
            "enabled": true,
            "folder": "d-in",
            "mode": "all",
            "stop": false,
            "conditions": [cond_json],
            "exceptions": [],
            "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
        });
        let (s, l) = to_sieve(&[r], &folders, &json!({}), false, true);
        assert!(!code(&s).contains("discard;"), "{s}");
        assert_eq!(l.len(), 1, "{l:?}");
    }

    // Positive control: `*`-only wildcard without `?` (e.g. `*42*`) still exports cleanly.
    let star_only = json!({
        "name": "Star only",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "wildcard", "value": "*42*"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-ship"}],
    });
    let (sieve_star, left_star) = to_sieve(&[star_only], &folders, &json!({}), false, true);
    assert!(left_star.is_empty(), "{left_star:?}");
    assert!(code(&sieve_star).contains("header :matches \"subject\" \"*42*\""), "{sieve_star}");

    // 2. Address exactness under Unicode SpecialCasing (`İ` -> `i\u{0307}`):
    // `sender starts with "i"` matches `İ@x.test` in Bareed, so it is NOT exact under Sieve
    // `i;ascii-casemap` -> suppresses dependent `discard;` and rejects exception usage.
    let msg_dotted_i = json!({
        "folder": "d-in",
        "subject": "x",
        "from": {"emailAddress": {"address": "\u{0130}@x.test"}},
    });
    let stop_starts_i = json!({
        "name": "Stop sender starts with i",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "sender", "op": "starts with", "value": "i"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let purge_x = json!({
        "name": "Purge x",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let rt_i = [stop_starts_i.clone(), purge_x.clone()];
    let (m_i, s_i) = crate::rules::Prepared::new(&cfg, &rt_i).rules_for(&msg_dotted_i, now, &past);
    assert!(s_i && m_i.len() == 1 && m_i[0].rule["name"] == "Stop sender starts with i");

    let (sieve_starts_i, left_starts_i) = to_sieve(
        &[stop_starts_i, purge_x.clone()],
        &folders,
        &json!({}),
        false,
        true,
    );
    assert!(!code(&sieve_starts_i).contains("discard;"), "{sieve_starts_i}");
    assert_eq!(left_starts_i.len(), 1, "{left_starts_i:?}");
    assert_eq!(left_starts_i[0].1[0]["t"], "stopped");

    let purge_exc_starts_i = json!({
        "name": "Purge x except starts i",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
        "exceptions": [{"field": "sender", "op": "starts with", "value": "i"}],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let (sieve_exc_i, left_exc_i) =
        to_sieve(&[purge_exc_starts_i], &folders, &json!({}), false, true);
    assert!(!code(&sieve_exc_i).contains("discard;"), "{sieve_exc_i}");
    assert_eq!(left_exc_i.len(), 1, "{left_exc_i:?}");
    assert_eq!(left_exc_i[0].1[0]["t"], "sieve");

    // `contains "i"` and `wildcard "i*"` share the same `İ -> i\u{0307}` SpecialCasing risk.
    for (op, value) in [("contains", "i"), ("wildcard", "i*")] {
        let stop_i = json!({
            "name": format!("Stop sender {op} {value}"),
            "enabled": true,
            "folder": "d-in",
            "mode": "all",
            "stop": true,
            "conditions": [{"field": "sender", "op": op, "value": value}],
            "exceptions": [],
            "actions": [{"type": "mark read"}],
        });
        let (s, l) = to_sieve(&[stop_i, purge_x.clone()], &folders, &json!({}), false, true);
        assert!(!code(&s).contains("discard;"), "{op}: {s}");
        assert_eq!(l.len(), 1, "{op}: {l:?}");
        assert_eq!(l[0].1[0]["t"], "stopped");

        let exc_i = json!({
            "name": format!("Purge x except {op} {value}"),
            "enabled": true,
            "folder": "d-in",
            "mode": "all",
            "stop": false,
            "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
            "exceptions": [{"field": "sender", "op": op, "value": value}],
            "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
        });
        let (s_exc, l_exc) = to_sieve(&[exc_i], &folders, &json!({}), false, true);
        assert!(!code(&s_exc).contains("discard;"), "{op}: {s_exc}");
        assert_eq!(l_exc.len(), 1, "{op}: {l_exc:?}");
        assert_eq!(l_exc[0].1[0]["t"], "sieve");
    }

    // Confusable domain pattern (e.g. ZWSP) is rejected by `address_matches_domain` at runtime,
    // so executable Sieve must not emit `discard;` for it; padded size exceptions are unreadable
    // in `rules::unreadable_exception` and must likewise be omitted.
    let confusable_domain_purge = json!({
        "name": "Confusable domain purge",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "sender", "op": "domain", "value": "foo\u{200b}.test"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let (s_conf, l_conf) = to_sieve(&[confusable_domain_purge], &folders, &json!({}), false, true);
    assert!(!code(&s_conf).contains("discard;"), "{s_conf}");
    assert_eq!(l_conf.len(), 1, "{l_conf:?}");
    assert_eq!(l_conf[0].1[0]["t"], "sieve");

    let padded_size_exc = json!({
        "name": "Padded size exception purge",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
        "exceptions": [{"field": "size at least", "op": "equals", "value": " 100 "}],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let (s_sz, l_sz) = to_sieve(&[padded_size_exc], &folders, &json!({}), false, true);
    assert!(!code(&s_sz).contains("discard;"), "{s_sz}");
    assert_eq!(l_sz.len(), 1, "{l_sz:?}");
    assert_eq!(l_sz[0].1[0]["t"], "sieve");

    // Positive address controls: ASCII `domain`, `ends with`, and `starts with` not ending in `i`
    // stay exact and allow dependent purge.
    for (op, value) in [
        ("domain", "example.test"),
        ("ends with", "@example.test"),
        ("starts with", "vip"),
    ] {
        let stop_addr = json!({
            "name": "Exact addr stop",
            "enabled": true,
            "folder": "d-in",
            "mode": "all",
            "stop": true,
            "conditions": [{"field": "sender", "op": op, "value": value}],
            "exceptions": [],
            "actions": [{"type": "mark read"}],
        });
        let (s, l) = to_sieve(&[stop_addr, purge_x.clone()], &folders, &json!({}), false, true);
        assert!(l.is_empty(), "{op}: {l:?}");
        assert!(code(&s).contains("stop;"), "{op}: {s}");
        assert!(code(&s).contains("discard;"), "{op}: {s}");
    }

    // 3. `reference` (exact parsed Message-IDs in Bareed) must not widen via Sieve `:contains`,
    // and `body` (raw stored content in Bareed vs RFC 5173 §5.3 tag-stripping `:text`) must not
    // bypass raw-HTML stops or broaden positive purges.
    let ignore_conv = json!({
        "name": "Ignore thread 42",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "reference", "op": "equals", "value": "42@example.org"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash"}],
    });
    let msg_142 = json!({
        "folder": "d-in",
        "subject": "unrelated",
        "references": "<142@example.org>",
        "from": {"emailAddress": {"address": "a@example.test"}},
    });
    assert!(crate::rules::Prepared::new(&cfg, std::slice::from_ref(&ignore_conv))
        .rules_for(&msg_142, now, &past)
        .0
        .is_empty());
    let (sieve_ref, left_ref) = to_sieve(
        &[ignore_conv.clone(), purge_x.clone()],
        &folders,
        &json!({}),
        false,
        true,
    );
    let exec_ref = code(&sieve_ref);
    assert!(!exec_ref.contains("fileinto"), "{exec_ref}");
    assert!(!exec_ref.contains("discard;"), "{exec_ref}");
    assert_eq!(left_ref.len(), 2, "{left_ref:?}");
    assert_eq!(left_ref[0].1[0]["t"], "sieve");
    assert_eq!(left_ref[1].1[0]["t"], "stopped");
    let (_, ref_back) =
        with_outlook(&folders, |cx| read(sieve_ref.as_bytes(), "me@outlook.test", cx)).unwrap();
    assert_eq!(ref_back.len(), 2);
    for (got, want) in ref_back.iter().zip([&ignore_conv, &purge_x]) {
        for field in ["name", "enabled", "stop", "folder", "conditions", "exceptions", "actions"] {
            assert_eq!(got.rule[field], want[field], "{field}");
        }
    }

    let body_html_stop = json!({
        "name": "Stop raw HTML <b>",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "body", "op": "contains", "value": "<b>"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let msg_html = json!({
        "folder": "d-in",
        "subject": "x",
        "body": {"contentType": "html", "content": "<b>keep me</b>"},
        "from": {"emailAddress": {"address": "a@example.test"}},
    });
    let rt_body = [body_html_stop.clone(), purge_x.clone()];
    let (m_body, s_body) = crate::rules::Prepared::new(&cfg, &rt_body).rules_for(&msg_html, now, &past);
    assert!(s_body && m_body.len() == 1 && m_body[0].rule["name"] == "Stop raw HTML <b>");

    let (sieve_body, left_body) =
        to_sieve(&[body_html_stop.clone(), purge_x.clone()], &folders, &json!({}), false, true);
    let exec_body = code(&sieve_body);
    assert!(!exec_body.contains("body "), "{exec_body}");
    assert!(!exec_body.contains("discard;"), "{exec_body}");
    assert_eq!(left_body.len(), 2, "{left_body:?}");
    assert_eq!(left_body[0].1[0]["t"], "sieve");
    assert_eq!(left_body[1].1[0]["t"], "stopped");
    let (_, body_back) =
        with_outlook(&folders, |cx| read(sieve_body.as_bytes(), "me@outlook.test", cx)).unwrap();
    assert_eq!(body_back.len(), 2);
    for (got, want) in body_back.iter().zip([&body_html_stop, &purge_x]) {
        for field in ["name", "enabled", "stop", "folder", "conditions", "exceptions", "actions"] {
            assert_eq!(got.rule[field], want[field], "{field}");
        }
    }

    // Standalone `body` purge is also omitted so RFC 5173 tag-stripping cannot broaden matches.
    let body_purge = json!({
        "name": "Body ab purge",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "body", "op": "contains", "value": "ab"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let (sieve_body_purge, left_body_purge) =
        to_sieve(&[body_purge.clone()], &folders, &json!({}), false, true);
    assert!(!code(&sieve_body_purge).contains("discard;"), "{sieve_body_purge}");
    assert_eq!(left_body_purge.len(), 1, "{left_body_purge:?}");
    assert_eq!(left_body_purge[0].1[0]["t"], "sieve");
    let (_, body_purge_back) =
        with_outlook(&folders, |cx| read(sieve_body_purge.as_bytes(), "me@outlook.test", cx))
            .unwrap();
    assert_eq!(body_purge_back.len(), 1);
    for field in ["name", "enabled", "stop", "folder", "conditions", "exceptions", "actions"] {
        assert_eq!(body_purge_back[0].rule[field], body_purge[field], "{field}");
    }
}

#[test]
fn executable_sieve_guards_all_star_wildcards_multi_from_and_outlook_sizes() {
    let now = 1_800_000_000_000_000i64;
    let past = crate::rules::PastKept::new();
    let folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
        outlook_folder("d-trash", "Deleted Items", "trash", ""),
    ];
    let imap_folders = vec![
        Folder { id: "INBOX".into(), name: "Inbox".into(), role: "inbox".into(), parent_id: None },
        Folder { id: "Trash".into(), name: "Trash".into(), role: "trash".into(), parent_id: None },
    ];
    let cfg = json!({
        "id": "out",
        "email": "me@outlook.test",
        "provider": "outlook",
        "folders": [
            {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
            {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
            {"id": "d-trash", "name": "Deleted Items", "role": "trash", "parentFolderId": ""},
        ]
    });
    let assert_rt_eq = |got: &[Brought], want: &[&Value]| {
        assert_eq!(got.len(), want.len());
        for (g, w) in got.iter().zip(want.iter()) {
            for field in [
                "name",
                "enabled",
                "stop",
                "folder",
                "conditions",
                "exceptions",
                "actions",
            ] {
                assert_eq!(g.rule[field], w[field], "round-trip mismatch on {field}");
            }
        }
    };

    // 1. All-star wildcard patterns (`*`, `**`):
    // - Absent Subject matches `*` locally (`rules.rs` supplies `""`) but fails Sieve `header`,
    //   so a `subject wildcard "*"` stop must NOT allow a subsequent purge to emit `discard;`,
    //   and a `subject wildcard "*"` exception must not emit `discard;`.
    // - Empty custom header `X-Tag:   ` is ignored locally (`header_values`) but matches `*` in
    //   Sieve, so a positive custom-header `*` purge must not emit `discard;`.
    let stop_star_subject = json!({
        "name": "Stop star subject",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "subject", "op": "wildcard", "value": "*"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let purge_from_a = json!({
        "name": "Purge from a",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "sender", "op": "equals", "value": "a@example.test"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let msg_no_subject = json!({
        "folder": "d-in",
        "from": {"emailAddress": {"address": "a@example.test"}},
    });
    let pair_star = [stop_star_subject.clone(), purge_from_a.clone()];
    let (m_star, s_star) =
        crate::rules::Prepared::new(&cfg, &pair_star).rules_for(&msg_no_subject, now, &past);
    assert!(s_star && m_star.len() == 1 && m_star[0].rule["name"] == "Stop star subject");

    let (sieve_star_stop, left_star_stop) = to_sieve(
        &[stop_star_subject.clone(), purge_from_a.clone()],
        &folders,
        &json!({}),
        false,
        true,
    );
    assert!(!code(&sieve_star_stop).contains("discard;"), "{sieve_star_stop}");
    assert_eq!(left_star_stop.len(), 2, "{left_star_stop:?}");
    assert_eq!(left_star_stop[0].1[0]["t"], "sieve");
    assert_eq!(left_star_stop[1].1[0]["t"], "stopped");
    let (_, rt_star_stop) = with_outlook(&folders, |cx| {
        read(sieve_star_stop.as_bytes(), "me@outlook.test", cx)
    })
    .unwrap();
    assert_rt_eq(&rt_star_stop, &[&stop_star_subject, &purge_from_a]);

    for stars in ["*", "**"] {
        let purge_exc_star = json!({
            "name": "Purge except star subject",
            "enabled": true,
            "folder": "d-in",
            "mode": "all",
            "stop": false,
            "conditions": [{"field": "sender", "op": "equals", "value": "a@example.test"}],
            "exceptions": [{"field": "subject", "op": "wildcard", "value": stars}],
            "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
        });
        assert!(crate::rules::Prepared::new(&cfg, std::slice::from_ref(&purge_exc_star))
            .rules_for(&msg_no_subject, now, &past)
            .0
            .is_empty());
        let (s_exc, l_exc) =
            to_sieve(&[purge_exc_star.clone()], &folders, &json!({}), false, true);
        assert!(!code(&s_exc).contains("discard;"), "{stars}: {s_exc}");
        assert_eq!(l_exc.len(), 1, "{stars}: {l_exc:?}");
        assert_eq!(l_exc[0].1[0]["t"], "sieve");
        let (_, rt_exc) =
            with_outlook(&folders, |cx| read(s_exc.as_bytes(), "me@outlook.test", cx)).unwrap();
        assert_rt_eq(&rt_exc, &[&purge_exc_star]);
    }

    let empty_hdr_msg = json!({
        "folder": "d-in",
        "subject": "hello",
        "internetMessageHeaders": [{"name": "X-Tag", "value": "   "}],
        "from": {"emailAddress": {"address": "a@example.test"}},
    });
    let hdr_star_purge = json!({
        "name": "Header star purge",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "header", "header": "X-Tag", "op": "wildcard", "value": "*"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    assert!(crate::rules::Prepared::new(&cfg, std::slice::from_ref(&hdr_star_purge))
        .rules_for(&empty_hdr_msg, now, &past)
        .0
        .is_empty());
    let (s_hdr_star, l_hdr_star) =
        to_sieve(&[hdr_star_purge.clone()], &folders, &json!({}), false, true);
    assert!(!code(&s_hdr_star).contains("discard;"), "{s_hdr_star}");
    assert_eq!(l_hdr_star.len(), 1, "{l_hdr_star:?}");
    assert_eq!(l_hdr_star[0].1[0]["t"], "sieve");
    let (_, rt_hdr_star) =
        with_outlook(&folders, |cx| read(s_hdr_star.as_bytes(), "me@outlook.test", cx)).unwrap();
    assert_rt_eq(&rt_hdr_star, &[&hdr_star_purge]);

    // Positive control: `*42*` still exports as both a stop and an overlapping purge.
    let stop_star42 = json!({
        "name": "Stop *42*",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "subject", "op": "wildcard", "value": "*42*"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let purge_contains_4 = json!({
        "name": "Purge 4",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "4"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let (s_star42, l_star42) = to_sieve(
        &[stop_star42, purge_contains_4],
        &folders,
        &json!({}),
        false,
        true,
    );
    assert!(l_star42.is_empty(), "{l_star42:?}");
    let exec_star42 = code(&s_star42);
    assert!(Script::parse(&exec_star42).is_ok(), "{exec_star42}");
    assert!(exec_star42.contains("header :matches \"subject\" \"*42*\""), "{exec_star42}");
    assert!(exec_star42.contains("stop;"), "{exec_star42}");
    assert!(exec_star42.contains("discard;"), "{exec_star42}");

    // 2. Multi-address `From:` (`sender`) guards:
    // Bareed projects only the first address (`mime.rs`) into `from`, while RFC 5228 `address`
    // matches any address in `From:`. Positive `sender` conditions must include RFC 5231
    // `address :count "eq" :comparator "i;ascii-numeric" "from" "1"` (with required capabilities),
    // and `stop: true` rules must emit an `elsif <upper> { stop; }` guard so multi-From mail
    // neither broadens Rule 1's actions nor falls through to a subsequent `discard;`.
    let purge_domain = json!({
        "name": "Purge domain example.test",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "sender", "op": "domain", "value": "example.test"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    // Locally, `From: first@other.test, second@example.test` projects only `first@other.test`.
    let msg_multi_from_first_other = json!({
        "folder": "d-in",
        "subject": "hello",
        "from": {"emailAddress": {"address": "first@other.test"}},
    });
    assert!(crate::rules::Prepared::new(&cfg, std::slice::from_ref(&purge_domain))
        .rules_for(&msg_multi_from_first_other, now, &past)
        .0
        .is_empty());
    let (s_dom, l_dom) = to_sieve(&[purge_domain.clone()], &folders, &json!({}), false, true);
    assert!(l_dom.is_empty(), "{l_dom:?}");
    let exec_dom = code(&s_dom);
    assert!(Script::parse(&exec_dom).is_ok(), "{exec_dom}");
    assert!(
        exec_dom.contains("require [\"comparator-i;ascii-numeric\", \"relational\"];"),
        "{exec_dom}"
    );
    assert!(
        exec_dom.contains(
            "allof (address :count \"eq\" :comparator \"i;ascii-numeric\" \"from\" \"1\", address :domain :is \"from\" \"example.test\")"
        ),
        "{exec_dom}"
    );
    assert!(!exec_dom.contains("elsif"), "non-stop rule must not emit elsif: {exec_dom}");
    let (_, rt_dom) =
        with_outlook(&folders, |cx| read(s_dom.as_bytes(), "me@outlook.test", cx)).unwrap();
    assert_rt_eq(&rt_dom, &[&purge_domain]);

    // `stop: true` rule with `sender` exception: `if` uses broad `not anyof (address ...)` (never
    // broadens Rule 1), while `elsif` uses narrow `not anyof (allof (:count "1", address ...))`
    // so `From: other@x.test, vip@example.test` cannot fall through to the later `discard;`.
    let stop_order_exc_vip = json!({
        "name": "Stop ORDER except VIP",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "subject", "op": "contains", "value": "ORDER"}],
        "exceptions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
        "actions": [{"type": "mark read"}],
    });
    let purge_order = json!({
        "name": "Purge ORDER",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "ORDER"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let (s_exc_stop, l_exc_stop) = to_sieve(
        &[stop_order_exc_vip.clone(), purge_order.clone()],
        &folders,
        &json!({}),
        false,
        true,
    );
    assert!(l_exc_stop.is_empty(), "{l_exc_stop:?}");
    let exec_exc_stop = code(&s_exc_stop);
    assert!(Script::parse(&exec_exc_stop).is_ok(), "{exec_exc_stop}");
    assert!(exec_exc_stop.contains("\"relational\""), "{exec_exc_stop}");
    assert!(exec_exc_stop.contains("comparator-i;ascii-numeric"), "{exec_exc_stop}");
    assert!(
        exec_exc_stop.contains("not anyof (address :is \"from\" \"vip@example.test\")"),
        "{exec_exc_stop}"
    );
    assert!(
        exec_exc_stop.contains(
            "elsif allof (\n  header :contains \"subject\" \"ORDER\",\n  not anyof (allof (address :count \"eq\" :comparator \"i;ascii-numeric\" \"from\" \"1\", address :is \"from\" \"vip@example.test\"))\n) {\n  stop;\n}"
        ),
        "{exec_exc_stop}"
    );
    assert!(exec_exc_stop.contains("discard;"), "{exec_exc_stop}");
    let (_, rt_exc_stop) = with_outlook(&folders, |cx| {
        read(s_exc_stop.as_bytes(), "me@outlook.test", cx)
    })
    .unwrap();
    assert_rt_eq(&rt_exc_stop, &[&stop_order_exc_vip, &purge_order]);

    // Non-stop purge with `sender` exception uses plain `not anyof (address ...)` without
    // requiring `relational` (so multi-From VIP mail stays protected).
    let purge_exc_vip = json!({
        "name": "Purge ORDER except VIP",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "ORDER"}],
        "exceptions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let (s_pe, l_pe) = to_sieve(&[purge_exc_vip], &folders, &json!({}), false, true);
    assert!(l_pe.is_empty(), "{l_pe:?}");
    let exec_pe = code(&s_pe);
    assert!(Script::parse(&exec_pe).is_ok(), "{exec_pe}");
    assert!(!exec_pe.contains(":count"), "{exec_pe}");
    assert!(exec_pe.contains("not anyof (address :is \"from\" \"vip@example.test\")"), "{exec_pe}");
    assert!(exec_pe.contains("discard;"), "{exec_pe}");

    // Positive control: `to` evaluates `.any(...)` locally just like RFC 5228 `address`, so it
    // does NOT emit `:count` or require `relational`.
    let to_move = json!({
        "name": "To list",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "to", "op": "equals", "value": "list@example.test"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-ship"}],
    });
    let (s_to, l_to) = to_sieve(&[to_move], &folders, &json!({}), false, true);
    assert!(l_to.is_empty(), "{l_to:?}");
    let exec_to = code(&s_to);
    assert!(Script::parse(&exec_to).is_ok(), "{exec_to}");
    assert!(!exec_to.contains(":count"), "{exec_to}");
    assert!(!exec_to.contains("relational"), "{exec_to}");
    assert!(exec_to.contains("address :is \"to\" \"list@example.test\""), "{exec_to}");

    // 3. Outlook size thresholds vs IMAP RFC 5228 wire octets:
    // Outlook stores MAPI `PidTagMessageSize` (0x0E08), which differs from RFC 5228 wire size.
    // Omit Outlook size predicates (stops, exceptions, and positive purges) from executable Sieve
    // while preserving exact embedded JSON round-trip and IMAP wire-size positive controls.
    let size_stop = json!({
        "name": "Stop large mail",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "size at least", "op": "equals", "value": "1000"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let purge_subj_x = json!({
        "name": "Purge x",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
    });
    let msg_mapi_1200 = json!({
        "folder": "d-in",
        "subject": "x",
        "size": 1200,
        "from": {"emailAddress": {"address": "a@example.test"}},
    });
    let size_pair = [size_stop.clone(), purge_subj_x.clone()];
    let (m_sz, s_sz) =
        crate::rules::Prepared::new(&cfg, &size_pair).rules_for(&msg_mapi_1200, now, &past);
    assert!(s_sz && m_sz.len() == 1 && m_sz[0].rule["name"] == "Stop large mail");

    let (s_out_sz, l_out_sz) = to_sieve(
        &[size_stop.clone(), purge_subj_x.clone()],
        &folders,
        &json!({}),
        false,
        true,
    );
    let exec_out_sz = code(&s_out_sz);
    assert!(!exec_out_sz.contains("size :over"), "{exec_out_sz}");
    assert!(!exec_out_sz.contains("discard;"), "{exec_out_sz}");
    assert_eq!(l_out_sz.len(), 2, "{l_out_sz:?}");
    assert_eq!(l_out_sz[0].1[0]["t"], "sieve");
    assert_eq!(l_out_sz[1].1[0]["t"], "stopped");
    let (_, rt_out_sz) =
        with_outlook(&folders, |cx| read(s_out_sz.as_bytes(), "me@outlook.test", cx)).unwrap();
    assert_rt_eq(&rt_out_sz, &[&size_stop, &purge_subj_x]);

    for out_size_rule in [
        json!({
            "name": "Purge x except large",
            "enabled": true,
            "folder": "d-in",
            "mode": "all",
            "stop": false,
            "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
            "exceptions": [{"field": "size at least", "op": "equals", "value": "1000"}],
            "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
        }),
        json!({
            "name": "Purge small Outlook",
            "enabled": true,
            "folder": "d-in",
            "mode": "all",
            "stop": false,
            "conditions": [{"field": "size at most", "op": "equals", "value": "1000"}],
            "exceptions": [],
            "actions": [{"type": "move", "value": "d-trash", "purgeAfterMove": true}],
        }),
    ] {
        let (s, l) = to_sieve(&[out_size_rule.clone()], &folders, &json!({}), false, true);
        assert!(!code(&s).contains("discard;"), "{s}");
        assert!(!code(&s).contains("size :"), "{s}");
        assert_eq!(l.len(), 1, "{l:?}");
        assert_eq!(l[0].1[0]["t"], "sieve");
        let (_, rt) =
            with_outlook(&folders, |cx| read(s.as_bytes(), "me@outlook.test", cx)).unwrap();
        assert_rt_eq(&rt, &[&out_size_rule]);
    }

    // IMAP positive control: IMAP stores RFC822.SIZE wire octets, so exact unpadded size stops
    // export cleanly, while padded size exceptions remain blocked.
    let imap_size_stop = json!({
        "name": "IMAP large stop",
        "enabled": true,
        "folder": "INBOX",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "size at least", "op": "equals", "value": "1000"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let imap_purge_x = json!({
        "name": "IMAP purge x",
        "enabled": true,
        "folder": "INBOX",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "Trash", "purgeAfterMove": true}],
    });
    let (s_imap_sz, l_imap_sz) = to_sieve(
        &[imap_size_stop, imap_purge_x],
        &imap_folders,
        &json!({}),
        true,
        false,
    );
    assert!(l_imap_sz.is_empty(), "{l_imap_sz:?}");
    let exec_imap_sz = code(&s_imap_sz);
    assert!(Script::parse(&exec_imap_sz).is_ok(), "{exec_imap_sz}");
    assert!(exec_imap_sz.contains("size :over 999"), "{exec_imap_sz}");
    assert!(exec_imap_sz.contains("stop;"), "{exec_imap_sz}");
    assert!(exec_imap_sz.contains("discard;"), "{exec_imap_sz}");

    let imap_padded_sz_exc = json!({
        "name": "IMAP padded size exc",
        "enabled": true,
        "folder": "INBOX",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
        "exceptions": [{"field": "size at least", "op": "equals", "value": " 100 "}],
        "actions": [{"type": "move", "value": "Trash", "purgeAfterMove": true}],
    });
    let (s_imap_pad, l_imap_pad) =
        to_sieve(&[imap_padded_sz_exc], &imap_folders, &json!({}), true, false);
    assert!(!code(&s_imap_pad).contains("discard;"), "{s_imap_pad}");
    assert_eq!(l_imap_pad.len(), 1, "{l_imap_pad:?}");
    assert_eq!(l_imap_pad[0].1[0]["t"], "sieve");
}

#[test]
fn edited_sieve_fallback_guards_multi_from_exceptions_stops_and_all_star_matches() {
    let now = 1_800_000_000_000_000i64;
    let past = crate::rules::PastKept::new();
    let folders = vec![
        outlook_folder("d-in", "Inbox", "inbox", ""),
        outlook_folder("d-ship", "Shipping", "", ""),
    ];
    let cfg = json!({
        "id": "out",
        "email": "me@outlook.test",
        "provider": "outlook",
        "folders": [
            {"id": "d-in", "name": "Inbox", "role": "inbox", "parentFolderId": ""},
            {"id": "d-ship", "name": "Shipping", "role": "", "parentFolderId": ""},
        ]
    });
    let run_outlook = |script: &str| {
        with_outlook(&folders, |cx| {
            read(script.as_bytes(), "me@outlook.test", cx)
        })
        .unwrap()
        .1
    };

    // 1. Edited-script multi-From exception:
    // Export `ORDER -> Shipping except From: vip@example.test`, then edit `"ORDER"` -> `"INVOICE"`.
    // Unchanged export preserves exact embedded JSON (`enabled: true`); edited fallback MUST NOT
    // import an enabled rule with a first-address-only VIP exception (which would move
    // `From: other@example.test, vip@example.test`).
    let move_order_exc_vip = json!({
        "name": "Move ORDER except VIP",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "ORDER"}],
        "exceptions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
        "actions": [{"type": "move", "value": "d-ship"}],
    });
    let (s_exc, l_exc) = to_sieve(&[move_order_exc_vip.clone()], &folders, &json!({}), false, true);
    assert!(l_exc.is_empty(), "{l_exc:?}");
    let unchanged = run_outlook(&s_exc);
    assert_eq!(unchanged.len(), 1);
    assert_eq!(unchanged[0].rule["enabled"], true);
    assert_eq!(unchanged[0].rule["exceptions"], move_order_exc_vip["exceptions"]);

    let edited_exc = s_exc.replace("\"ORDER\"", "\"INVOICE\"");
    assert_ne!(edited_exc, s_exc);
    let fallback_exc = run_outlook(&edited_exc);
    assert_eq!(fallback_exc.len(), 1, "{fallback_exc:?}");
    assert_eq!(
        fallback_exc[0].rule["enabled"], false,
        "edited multi-From exception must not produce an enabled rule: {:?}",
        fallback_exc[0]
    );
    assert_eq!(fallback_exc[0].rule["exceptions"], json!([]));
    assert!(
        fallback_exc[0].gaps.iter().any(|g| g["t"] == "unavailable"),
        "expected actionable unavailable gap: {:?}",
        fallback_exc[0].gaps
    );
    // Disabled imported rule does not move mail at runtime.
    let multi_from_invoice = json!({
        "folder": "d-in",
        "subject": "INVOICE 42",
        "from": {"emailAddress": {"address": "other@example.test"}},
    });
    assert!(
        crate::rules::Prepared::new(&cfg, std::slice::from_ref(&fallback_exc[0].rule))
            .rules_for(&multi_from_invoice, now, &past)
            .0
            .is_empty()
    );

    // 2. Edited-script stop/halt exclusion with multi-From guard:
    // Export `[VIP stop, ORDER -> Shipping]`, then edit `"ORDER"` -> `"INVOICE"`.
    // The trailing `elsif` guard suppresses a phantom draft while retaining its halt; the later
    // Shipping rule MUST stay disabled with a `branch` gap (no unsafe fallthrough).
    let vip_stop = json!({
        "name": "VIP stop",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": true,
        "conditions": [{"field": "sender", "op": "equals", "value": "vip@example.test"}],
        "exceptions": [],
        "actions": [{"type": "mark read"}],
    });
    let order_move = json!({
        "name": "ORDER move",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "ORDER"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-ship"}],
    });
    let (s_stop, l_stop) = to_sieve(&[vip_stop, order_move], &folders, &json!({}), false, true);
    assert!(l_stop.is_empty(), "{l_stop:?}");
    let edited_stop = s_stop.replace("\"ORDER\"", "\"INVOICE\"");
    let fallback_stop = run_outlook(&edited_stop);
    assert_eq!(fallback_stop.len(), 2, "{fallback_stop:?}");
    assert_eq!(fallback_stop[1].rule["enabled"], false, "{:?}", fallback_stop[1]);
    assert!(
        fallback_stop[1].gaps.iter().any(|g| g["t"] == "branch"),
        "expected branch gap preventing fallthrough: {:?}",
        fallback_stop[1].gaps
    );

    // 3. Edited all-star wildcard & missing/empty header cases in fallback import:
    // Export `*42* -> Shipping`; editing `*42*` -> `*` (or `**`, `?1`, `""`) must NOT enable a
    // move that matches messages with an absent Subject header.
    let star42_move = json!({
        "name": "Star 42 move",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "wildcard", "value": "*42*"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-ship"}],
    });
    let (s_star42, l_star42) = to_sieve(&[star42_move], &folders, &json!({}), false, true);
    assert!(l_star42.is_empty(), "{l_star42:?}");

    for bad_pat in ["*", "**", "?1", ""] {
        let edited_bad = s_star42.replace("\"*42*\"", &format!("\"{bad_pat}\""));
        assert_ne!(edited_bad, s_star42);
        let res = run_outlook(&edited_bad);
        assert_eq!(res.len(), 1, "{bad_pat}: {res:?}");
        assert!(
            res[0].rule.is_null(),
            "unsupported pattern {bad_pat:?} must not produce an enabled rule: {:?}",
            res[0]
        );
        assert!(
            res[0].gaps.iter().any(|g| g["t"] == "unavailable"),
            "expected actionable unavailable gap for {bad_pat:?}: {:?}",
            res[0].gaps
        );
    }

    // Combined with another condition, all-star wildcard produces a disabled draft with gap.
    let combined_star = concat!(
        "require [\"fileinto\"];\r\n",
        "if allof (header :matches \"subject\" \"*\", header :contains \"subject\" \"x\") { fileinto \"Shipping\"; }\r\n",
    );
    let combined_res = run_outlook(combined_star);
    assert_eq!(combined_res.len(), 1);
    assert_eq!(combined_res[0].rule["enabled"], false, "{:?}", combined_res[0]);
    assert!(
        combined_res[0].gaps.iter().any(|g| g["t"] == "unavailable"),
        "{:?}",
        combined_res[0].gaps
    );

    // Related missing/empty header cases (`address :matches "from"/"to" "*"`, empty `:is`/`:contains`).
    for script in [
        "require [\"fileinto\"];\r\nif address :matches \"from\" \"*\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\"];\r\nif address :matches \"to\" \"*\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\"];\r\nif header :is \"subject\" \"\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\"];\r\nif header :contains \"subject\" \"\" { fileinto \"Shipping\"; }\r\n",
    ] {
        let res = run_outlook(script);
        assert_eq!(res.len(), 1, "{script} => {res:?}");
        assert!(res[0].rule.is_null(), "must reject {script}: {:?}", res[0]);
        assert!(res[0].gaps.iter().any(|g| g["t"] == "unavailable"), "{script}: {:?}", res[0].gaps);
    }

    // 4. Positive controls & RFC 5228 `i;ascii-casemap` preservation in edited fallback import:
    // - Editing `*42*` -> `*99*` stays enabled (without needing `asciiCase`) and skips absent Subject.
    let edited_star99 = s_star42.replace("\"*42*\"", "\"*99*\"");
    let ok_star99 = run_outlook(&edited_star99);
    assert_eq!(ok_star99.len(), 1);
    assert!(ok_star99[0].gaps.is_empty(), "{:?}", ok_star99[0]);
    assert_eq!(ok_star99[0].rule["enabled"], true);
    assert!(
        ok_star99[0].rule["conditions"][0].get("asciiCase").is_none(),
        "already-exact *99* needs no asciiCase flag: {:?}",
        ok_star99[0].rule["conditions"]
    );
    let prep_99 = crate::rules::Prepared::new(&cfg, std::slice::from_ref(&ok_star99[0].rule));
    let no_subj = json!({"folder": "d-in", "from": {"emailAddress": {"address": "a@example.test"}}});
    let subj_99 = json!({"folder": "d-in", "subject": "Order 99", "from": {"emailAddress": {"address": "a@example.test"}}});
    assert!(prep_99.rules_for(&no_subj, now, &past).0.is_empty());
    assert_eq!(prep_99.rules_for(&subj_99, now, &past).0.len(), 1);

    // - Editing `*42*` -> `*STRASSE*` preserves RFC 5228 `i;ascii-casemap` via `asciiCase: true`:
    //   moves `"My Strasse 1"` to Shipping, and does NOT broaden onto `"Straße"`.
    let edited_strasse = s_star42.replace("\"*42*\"", "\"*STRASSE*\"");
    let ok_strasse = run_outlook(&edited_strasse);
    assert_eq!(ok_strasse.len(), 1);
    assert!(ok_strasse[0].gaps.is_empty(), "{:?}", ok_strasse[0]);
    assert_eq!(ok_strasse[0].rule["enabled"], true);
    assert_eq!(ok_strasse[0].rule["conditions"][0]["asciiCase"], true);
    let prep_strasse = crate::rules::Prepared::new(&cfg, std::slice::from_ref(&ok_strasse[0].rule));
    let msg_strasse_ascii = json!({
        "folder": "d-in",
        "subject": "My Strasse 1",
        "from": {"emailAddress": {"address": "a@example.test"}},
    });
    let msg_sharp_s = json!({
        "folder": "d-in",
        "subject": "Straße",
        "from": {"emailAddress": {"address": "a@example.test"}},
    });
    assert_eq!(prep_strasse.rules_for(&msg_strasse_ascii, now, &past).0.len(), 1);
    assert!(
        prep_strasse.rules_for(&msg_sharp_s, now, &past).0.is_empty(),
        "edited *STRASSE* must not broaden onto Straße"
    );
    // Unchanged embedded JSON export of a user-authored `*STRASSE*` rule keeps it verbatim without
    // injecting `asciiCase`.
    let native_strasse = json!({
        "name": "Native STRASSE",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "wildcard", "value": "*STRASSE*"}],
        "exceptions": [],
        "actions": [{"type": "move", "value": "d-ship"}],
    });
    let (s_native_strasse, _) =
        to_sieve(&[native_strasse.clone()], &folders, &json!({}), false, true);
    let unchanged_strasse = run_outlook(&s_native_strasse);
    assert_eq!(unchanged_strasse[0].rule["conditions"], native_strasse["conditions"]);

    // - Equivalent non-wildcard positive predicates (`:contains "STRASSE"`, `:is "STRASSE"`):
    //   also preserve `i;ascii-casemap` so `"Straße"` is never moved.
    for script in [
        "require [\"fileinto\"];\r\nif header :contains \"subject\" \"STRASSE\" { fileinto \"Shipping\"; }\r\n",
        "require [\"fileinto\"];\r\nif header :is \"subject\" \"STRASSE\" { fileinto \"Shipping\"; }\r\n",
    ] {
        let res = run_outlook(script);
        assert!(res[0].gaps.is_empty() && res[0].rule["enabled"] == true, "{script} => {res:?}");
        assert_eq!(res[0].rule["conditions"][0]["asciiCase"], true, "{script}");
        let prep = crate::rules::Prepared::new(&cfg, std::slice::from_ref(&res[0].rule));
        let exact_ascii = json!({
            "folder": "d-in",
            "subject": "STRASSE",
            "from": {"emailAddress": {"address": "a@example.test"}},
        });
        assert_eq!(prep.rules_for(&exact_ascii, now, &past).0.len(), 1, "{script}");
        assert!(
            prep.rules_for(&msg_sharp_s, now, &past).0.is_empty(),
            "non-wildcard ASCII predicate must not broaden onto Straße: {script}"
        );
    }

    // - Address wildcard (`*i*` vs `İ`) and non-wildcard (`:contains "i"` vs `İ`):
    //   preserve `i;ascii-casemap` so `İ@x.test` (`U+0130`) is never matched.
    for (script, msg_match, msg_dotted_i) in [
        (
            "require [\"fileinto\"];\r\nif address :matches \"to\" \"*i*\" { fileinto \"Shipping\"; }\r\n",
            json!({
                "folder": "d-in",
                "subject": "hi",
                "from": {"emailAddress": {"address": "a@example.test"}},
                "toRecipients": [
                    {"emailAddress": {"address": "other@x.test"}},
                    {"emailAddress": {"address": "vip@x.test"}},
                ],
            }),
            json!({
                "folder": "d-in",
                "subject": "hi",
                "from": {"emailAddress": {"address": "a@example.test"}},
                "toRecipients": [{"emailAddress": {"address": "\u{0130}@x.test"}}],
            }),
        ),
        (
            "require [\"fileinto\"];\r\nif address :matches \"from\" \"*i*\" { fileinto \"Shipping\"; }\r\n",
            json!({
                "folder": "d-in",
                "subject": "hi",
                "from": {"emailAddress": {"address": "vip@x.test"}},
            }),
            json!({
                "folder": "d-in",
                "subject": "hi",
                "from": {"emailAddress": {"address": "\u{0130}@x.test"}},
            }),
        ),
        (
            "require [\"fileinto\"];\r\nif address :contains \"to\" \"i\" { fileinto \"Shipping\"; }\r\n",
            json!({
                "folder": "d-in",
                "subject": "hi",
                "from": {"emailAddress": {"address": "a@example.test"}},
                "toRecipients": [{"emailAddress": {"address": "vip@x.test"}}],
            }),
            json!({
                "folder": "d-in",
                "subject": "hi",
                "from": {"emailAddress": {"address": "a@example.test"}},
                "toRecipients": [{"emailAddress": {"address": "\u{0130}@x.test"}}],
            }),
        ),
    ] {
        let res = run_outlook(script);
        assert!(res[0].gaps.is_empty() && res[0].rule["enabled"] == true, "{script} => {res:?}");
        assert_eq!(res[0].rule["conditions"][0]["asciiCase"], true, "{script}");
        let prep = crate::rules::Prepared::new(&cfg, std::slice::from_ref(&res[0].rule));
        assert_eq!(prep.rules_for(&msg_match, now, &past).0.len(), 1, "{script}");
        assert!(
            prep.rules_for(&msg_dotted_i, now, &past).0.is_empty(),
            "address predicate must not broaden onto dotted-I: {script}"
        );
    }

    // - Standalone positive `address :is "from"` move stays enabled (subset, never broadens).
    let ok_from_pos = run_outlook(
        "require [\"fileinto\"];\r\nif address :is \"from\" \"vip@example.test\" { fileinto \"Shipping\"; }\r\n",
    );
    assert!(ok_from_pos[0].gaps.is_empty(), "{:?}", ok_from_pos[0]);
    assert_eq!(ok_from_pos[0].rule["enabled"], true);
    assert_eq!(ok_from_pos[0].rule["actions"][0]["value"], "d-ship");

    // - Edited rule with exact `to` exception stays enabled with its exception intact, and
    //   excludes multi-recipient mail even when the excepted address is the second recipient.
    let move_order_exc_to = json!({
        "name": "Move ORDER except To list",
        "enabled": true,
        "folder": "d-in",
        "mode": "all",
        "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": "ORDER"}],
        "exceptions": [{"field": "to", "op": "equals", "value": "list@example.test"}],
        "actions": [{"type": "move", "value": "d-ship"}],
    });
    let (s_to_exc, l_to_exc) = to_sieve(&[move_order_exc_to], &folders, &json!({}), false, true);
    assert!(l_to_exc.is_empty(), "{l_to_exc:?}");
    let edited_to_exc = s_to_exc.replace("\"ORDER\"", "\"INVOICE\"");
    let ok_to_exc = run_outlook(&edited_to_exc);
    assert!(ok_to_exc[0].gaps.is_empty(), "{:?}", ok_to_exc[0]);
    assert_eq!(ok_to_exc[0].rule["enabled"], true);
    assert_eq!(
        ok_to_exc[0].rule["exceptions"],
        json!([{"field": "to", "op": "equals", "value": "list@example.test"}])
    );
    let prep_to_exc = crate::rules::Prepared::new(&cfg, std::slice::from_ref(&ok_to_exc[0].rule));
    let multi_to_excepted = json!({
        "folder": "d-in",
        "subject": "INVOICE 42",
        "from": {"emailAddress": {"address": "a@example.test"}},
        "toRecipients": [
            {"emailAddress": {"address": "other@example.test"}},
            {"emailAddress": {"address": "list@example.test"}},
        ],
    });
    let multi_to_moved = json!({
        "folder": "d-in",
        "subject": "INVOICE 42",
        "from": {"emailAddress": {"address": "a@example.test"}},
        "toRecipients": [
            {"emailAddress": {"address": "other@example.test"}},
            {"emailAddress": {"address": "second@example.test"}},
        ],
    });
    assert!(prep_to_exc.rules_for(&multi_to_excepted, now, &past).0.is_empty());
    assert_eq!(prep_to_exc.rules_for(&multi_to_moved, now, &past).0.len(), 1);

    // - Desktop JSON round-trip preserves `asciiCase: true` and rejects invalid `asciiCase` values.
    let ascii_json = to_json(std::slice::from_ref(&ok_strasse[0].rule), &folders, &json!({}), true);
    let rt_ascii = with_outlook(&folders, |cx| from_json(&ascii_json, cx)).unwrap();
    assert!(rt_ascii[0].gaps.is_empty(), "{:?}", rt_ascii[0]);
    assert_eq!(rt_ascii[0].rule["conditions"][0]["asciiCase"], true);
    let bad_ascii_json = json!({
        "format": "bareed-rules",
        "version": 1,
        "folders": {"d-in": {"name": "Inbox", "role": "inbox"}, "d-ship": {"name": "Shipping", "role": ""}},
        "templates": {},
        "rules": [{
            "name": "Bad asciiCase regex",
            "enabled": true,
            "folder": "d-in",
            "mode": "all",
            "stop": false,
            "conditions": [{"field": "subject", "op": "regex", "value": "foo", "asciiCase": true}],
            "exceptions": [],
            "actions": [{"type": "move", "value": "d-ship"}],
        }]
    });
    let bad_rt = with_outlook(&folders, |cx| from_json(&bad_ascii_json, cx)).unwrap();
    assert!(bad_rt[0].rule.is_null(), "{:?}", bad_rt[0]);
    assert_eq!(bad_rt[0].gaps[0]["t"], "unavailable");
}
