mod interchange;

use super::*;
use crate::i18n::{test_support::ScopedLang, Lang};

pub(crate) fn folders() -> Vec<Folder> {
    [
        ("inbox-id", "Inbox", "inbox"),
        ("trash-id", "Trash", "trash"),
        ("junk-id", "Junk", "junk"),
        ("archive-id", "Archive", "archive"),
        ("f-ship", "Shipping", ""),
        ("f-work", "Work", ""),
    ]
    .into_iter()
    .map(|(id, name, role)| Folder {
        id: id.into(),
        name: name.into(),
        role: role.into(),
        parent_id: None,
    })
    .collect()
}
pub(crate) fn labels() -> Value {
    json!({"Label_1": "Shipping", "Label_2": "Nowhere", "Label_3": "Work"})
}
/// The one Bareed rule `rule` is copied as.
fn one(rule: Value) -> Copy {
    let mut copies = all(rule);
    assert_eq!(copies.len(), 1, "{copies:?}");
    copies.remove(0)
}
fn all(rule: Value) -> Vec<Copy> {
    let (folders, labels) = (folders(), labels());
    let cx = Context {
        account: "a",
        imap: false,
        outlook: false,
        folders: &folders,
        labels: &labels,
    };
    map(&rule, "Named", &cx)
}
/// What was left out, as English tells it; a Microsoft part by its key.
fn told(copy: &Copy) -> Vec<String> {
    copy.gaps
        .iter()
        .map(|g| gap_text(g, &|key| key.to_owned()))
        .collect()
}
pub(crate) fn graph(conditions: Value, actions: Value) -> Value {
    json!({"id": "g1", "displayName": "Named", "isEnabled": true, "conditions": conditions, "actions": actions})
}
fn gmail(criteria: Value, action: Value) -> Value {
    json!({"id": "f1", "criteria": criteria, "action": action})
}
pub(crate) fn sieve(script: &str) -> Value {
    json!({"id": "s1", "script": script, "enabled": true})
}

#[test]
fn a_microsoft_rule_that_fits_is_copied_whole_and_on() {
    let c = one(graph(
        json!({"senderContains": ["fedex.com"]}),
        json!({"moveToFolder": "f-ship", "markAsRead": true, "stopProcessingRules": true}),
    ));
    assert_eq!(c.fit, Fit::Full);
    assert!(c.gaps.is_empty());
    assert_eq!(c.name, "Named");
    assert_eq!(c.server_id, "g1");
    assert_eq!(c.rule["name"], "Named");
    assert_eq!(c.rule["enabled"], true);
    assert_eq!(c.rule["stop"], true);
    assert_eq!(c.rule["mode"], "all");
    assert_eq!(
        c.rule["conditions"],
        json!([{"field": "sender", "op": "contains", "value": "fedex.com"}])
    );
    // The move comes after what marks the message.
    assert_eq!(
        c.rule["actions"],
        json!([{"type": "mark read"}, {"type": "move", "value": "f-ship"}])
    );
    assert_eq!(c.rule["source"]["account"], "a");
    assert_eq!(c.rule["source"]["serverId"], "g1");
    assert_eq!(c.rule["source"]["fingerprint"], c.fingerprint.as_str());
    assert!(c.rule["source"]["gaps"].is_null());
}

#[test]
fn a_microsoft_rule_that_is_off_is_copied_off() {
    let mut rule = graph(
        json!({"subjectContains": ["invoice"]}),
        json!({"markAsRead": true}),
    );
    rule["isEnabled"] = json!(false);
    let c = one(rule);
    assert_eq!(c.fit, Fit::Full);
    assert_eq!(c.rule["enabled"], false);
}

#[test]
fn microsoft_conditions_become_the_same_matches() {
    let conditions =
        |c: Value| one(graph(c, json!({"markAsRead": true}))).rule["conditions"].clone();
    assert_eq!(
        conditions(json!({"fromAddresses": [{"emailAddress": {"address": "boss@x.test"}}]})),
        json!([{"field": "sender", "op": "equals", "value": "boss@x.test"}])
    );
    assert_eq!(
        conditions(json!({"bodyOrSubjectContains": ["booking"]})),
        json!([
            {"field": "subject", "op": "contains", "value": "booking"},
            {"field": "body", "op": "contains", "value": "booking"}
        ])
    );
    assert_eq!(
        conditions(json!({"hasAttachments": true})),
        json!([{"field": "attachments", "op": "equals", "value": "yes"}])
    );
    // Any of the values of one condition holding is the rule holding.
    let c = one(graph(
        json!({"senderContains": ["a.test", "b.test"]}),
        json!({"markAsRead": true}),
    ));
    assert_eq!(c.fit, Fit::Full);
    assert_eq!(c.rule["mode"], "any");
    assert_eq!(c.rule["conditions"].as_array().map(Vec::len), Some(2));
    // An exception holds the rule back.
    let mut rule = graph(
        json!({"subjectContains": ["invoice"]}),
        json!({"markAsRead": true}),
    );
    rule["exceptions"] = json!({"senderContains": ["boss@x.test"]});
    let c = one(rule);
    assert_eq!(c.fit, Fit::Full);
    assert_eq!(
        c.rule["exceptions"],
        json!([{"field": "sender", "op": "contains", "value": "boss@x.test"}])
    );
}

#[test]
fn what_only_a_server_can_do_is_left_out_and_the_copy_is_off() {
    let _lang = ScopedLang::new(Lang::En);
    let c = one(graph(
        json!({"senderContains": ["fedex.com"]}),
        json!({"moveToFolder": "f-ship", "forwardAsAttachmentTo": [{"emailAddress": {"address": "boss@x.test"}}]}),
    ));
    assert_eq!(c.fit, Fit::Partial);
    assert_eq!(
        c.rule["enabled"], false,
        "a copy that leaves something out waits for a look"
    );
    assert_eq!(
        c.rule["actions"],
        json!([{"type": "move", "value": "f-ship"}])
    );
    assert_eq!(
        told(&c),
        ["forwardAsAttachmentTo boss@x.test isn't available in Bareed rules"]
    );
    assert_eq!(c.rule["source"]["gaps"], json!(c.gaps));
    for server_only in [
        "permanentDelete",
        "forwardAsAttachmentTo",
        "copyToFolder",
        "markImportance",
    ] {
        let mut actions = json!({"markAsRead": true});
        actions[server_only] = if server_only == "copyToFolder" {
            json!("f-work")
        } else {
            json!(true)
        };
        let c = one(graph(json!({"subjectContains": ["x"]}), actions));
        assert_eq!(c.fit, Fit::Partial, "{server_only}");
        assert_eq!(c.rule["enabled"], false, "{server_only}");
    }
}

#[test]
fn microsoft_forward_and_redirect_map_to_bareed_actions() {
    let c = one(graph(
        json!({"senderContains": ["fedex.com"]}),
        json!({
            "moveToFolder": "f-ship",
            "forwardTo": [
                {"emailAddress": {"address": "Boss@X.test"}},
                {"emailAddress": {"address": "ops@x.test"}}
            ]
        }),
    ));
    assert_eq!(c.fit, Fit::Full, "{:?}", c.gaps);
    assert_eq!(c.rule["enabled"], true);
    assert_eq!(
        c.rule["actions"],
        json!([
            {"type": "forward", "value": "boss@x.test, ops@x.test"},
            {"type": "move", "value": "f-ship"}
        ])
    );
    let r = one(graph(
        json!({"subjectContains": ["contract"]}),
        json!({"redirectTo": [{"emailAddress": {"address": "legal@x.test"}}]}),
    ));
    assert_eq!(r.fit, Fit::Partial, "{:?}", r.gaps);
    assert_eq!(r.rule["enabled"], false);
    assert_eq!(
        r.rule["actions"],
        json!([{"type": "redirect", "value": "legal@x.test"}])
    );
    assert_eq!(r.gaps[0]["t"], "redirect_attachment");
}

#[test]
fn a_match_bareed_cannot_make_is_never_loosened() {
    let _lang = ScopedLang::new(Lang::En);
    // Beside another condition, several values can't be kept as "any of".
    let c = one(graph(
        json!({"senderContains": ["a.test", "b.test"], "subjectContains": ["invoice"]}),
        json!({"markAsRead": true}),
    ));
    assert_eq!(c.fit, Fit::Partial);
    assert_eq!(c.rule["enabled"], false);
    assert_eq!(told(&c), ["senderContains a.test; b.test can't be combined with the other conditions in Bareed rules"]);
    // A condition Bareed has no match for is named, not guessed at.
    let c = one(graph(
        json!({"subjectContains": ["invoice"], "headerContains": ["X-List"]}),
        json!({"markAsRead": true}),
    ));
    assert_eq!(c.fit, Fit::Partial);
    assert_eq!(
        c.rule["conditions"],
        json!([{"field": "subject", "op": "contains", "value": "invoice"}])
    );
    assert_eq!(
        told(&c),
        ["headerContains X-List isn't available in Bareed rules"]
    );
}

#[test]
fn a_rule_with_nothing_bareed_can_run_is_not_copied() {
    let _lang = ScopedLang::new(Lang::En);
    // No condition Bareed can match.
    let c = one(graph(
        json!({"headerContains": ["X-List"]}),
        json!({"markAsRead": true}),
    ));
    assert_eq!(c.fit, Fit::None);
    assert!(c.rule.is_null());
    assert_eq!(
        told(&c),
        ["headerContains X-List isn't available in Bareed rules"]
    );
    // Nothing Bareed can do.
    let c = one(graph(
        json!({"subjectContains": ["x"]}),
        json!({"permanentDelete": true}),
    ));
    assert_eq!(c.fit, Fit::None);
    assert!(c.rule.is_null());
    // It runs on all mail.
    let c = one(graph(json!({}), json!({"markAsRead": true})));
    assert_eq!(c.fit, Fit::None);
    assert_eq!(
        told(&c),
        ["It runs on every message, and Bareed rules need a condition"]
    );
}

#[test]
fn a_folder_that_is_gone_is_a_gap() {
    let _lang = ScopedLang::new(Lang::En);
    let c = one(graph(
        json!({"subjectContains": ["x"]}),
        json!({"moveToFolder": "gone", "markAsRead": true}),
    ));
    assert_eq!(c.fit, Fit::Partial);
    assert_eq!(c.rule["actions"], json!([{"type": "mark read"}]));
    assert_eq!(
        told(&c),
        ["The folder it moves mail to wasn't found on this account"]
    );
    let c = one(graph(
        json!({"subjectContains": ["x"]}),
        json!({"moveToFolder": "gone"}),
    ));
    assert_eq!(c.fit, Fit::None);
    // Gmail names the label, and a Sieve script the mailbox.
    let c = one(gmail(
        json!({"from": "news@shop.example"}),
        json!({"addLabelIds": ["Label_2"], "removeLabelIds": ["INBOX", "UNREAD"]}),
    ));
    assert_eq!(c.fit, Fit::Partial);
    assert_eq!(
        told(&c),
        ["The folder Nowhere wasn't found on this account"]
    );
    let c = one(sieve(
        "require [\"fileinto\", \"imap4flags\"];\nif header :contains \"Subject\" \"x\" {\n    addflag \"\\\\Seen\";\n    fileinto \"Nope\";\n}\n",
    ));
    assert_eq!(c.fit, Fit::Partial, "{:?}", told(&c));
    assert_eq!(told(&c), ["The folder Nope wasn't found on this account"]);
    assert_eq!(c.rule["actions"], json!([{"type": "mark read"}]));
}

#[test]
fn gmail_labels_become_moves_categories_and_marks() {
    let actions = |action: Value| {
        let c = one(gmail(json!({"from": "news@shop.example"}), action));
        assert_eq!(c.fit, Fit::Full, "{:?}", c.gaps);
        // A Gmail filter is on for as long as it exists.
        assert_eq!(c.rule["enabled"], true);
        c.rule["actions"].clone()
    };
    // A label with Skip the Inbox files the message in the label's folder.
    assert_eq!(
        actions(json!({"addLabelIds": ["Label_1"], "removeLabelIds": ["INBOX"]})),
        json!([{"type": "move", "value": "f-ship"}])
    );
    // A label alone is a category.
    assert_eq!(
        actions(json!({"addLabelIds": ["Label_1"]})),
        json!([{"type": "categorize", "value": "Shipping"}])
    );
    assert_eq!(
        actions(json!({"removeLabelIds": ["UNREAD"]})),
        json!([{"type": "mark read"}])
    );
    assert_eq!(
        actions(json!({"addLabelIds": ["STARRED"]})),
        json!([{"type": "flag"}])
    );
    assert_eq!(
        actions(json!({"addLabelIds": ["TRASH"]})),
        json!([{"type": "move", "value": "trash-id"}])
    );
    assert_eq!(
        actions(json!({"addLabelIds": ["SPAM"]})),
        json!([{"type": "move", "value": "junk-id"}])
    );
    // Skip the Inbox alone archives.
    assert_eq!(
        actions(json!({"removeLabelIds": ["INBOX"]})),
        json!([{"type": "move", "value": "archive-id"}])
    );
    // One label is the folder, the next a category; the move comes last.
    assert_eq!(
        actions(
            json!({"addLabelIds": ["Label_1", "Label_3", "STARRED"], "removeLabelIds": ["INBOX", "UNREAD"]})
        ),
        json!([
            {"type": "categorize", "value": "Work"},
            {"type": "mark read"},
            {"type": "flag"},
            {"type": "move", "value": "f-ship"}
        ])
    );
}

#[test]
fn gmail_criteria_become_matches_only_when_they_mean_the_same() {
    let _lang = ScopedLang::new(Lang::En);
    let read = json!({"removeLabelIds": ["UNREAD"]});
    let c = one(gmail(json!({"from": "news@shop.example"}), read.clone()));
    assert_eq!(c.name, "Named");
    assert_eq!(c.server_id, "f1");
    assert_eq!(
        c.rule["conditions"],
        json!([{"field": "sender", "op": "equals", "value": "news@shop.example"}])
    );
    // "@domain" is everyone at the domain.
    let c = one(gmail(json!({"from": "@shop.example"}), read.clone()));
    assert_eq!(c.fit, Fit::Full);
    assert_eq!(
        c.rule["conditions"],
        json!([{"field": "sender", "op": "ends with", "value": "@shop.example"}])
    );
    // A word with a dot in it may be a domain or part of an address: it is
    // not guessed at, and never copied as a match that finds nothing.
    for word in ["alice.smith", "shop.example"] {
        let c = one(gmail(json!({"from": word}), read.clone()));
        assert_eq!(c.fit, Fit::None, "{word}");
        assert_eq!(
            told(&c),
            [format!("From {word} isn't available in Bareed rules")]
        );
    }
    // Every word of a subject, or its quoted phrase.
    // Gmail matches whole words and "contains" finds more, so the copy is
    // made turned off and says so.
    let c = one(gmail(json!({"subject": "weekly report"}), read.clone()));
    assert_eq!(c.fit, Fit::Partial);
    assert_eq!(c.rule["enabled"], false);
    assert_eq!(
        told(&c),
        ["Gmail matches weekly report in the subject as whole words, and Bareed rules match it anywhere in the subject"]
    );
    assert_eq!(c.rule["mode"], "all");
    assert_eq!(
        c.rule["conditions"],
        json!([
            {"field": "subject", "op": "contains", "value": "weekly"},
            {"field": "subject", "op": "contains", "value": "report"}
        ])
    );
    let c = one(gmail(json!({"subject": "\"weekly report\""}), read.clone()));
    assert_eq!(c.fit, Fit::Partial);
    assert_eq!(
        c.rule["conditions"],
        json!([{"field": "subject", "op": "contains", "value": "weekly report"}])
    );
    // A search is Gmail's own: left out, and with nothing else to match, not copied.
    let c = one(gmail(
        json!({"from": "news@shop.example", "query": "has:drive larger:5M"}),
        read.clone(),
    ));
    assert_eq!(c.fit, Fit::Partial);
    assert_eq!(c.rule["enabled"], false);
    assert_eq!(
        told(&c),
        ["Has the words has:drive larger:5M isn't available in Bareed rules"]
    );
    let c = one(gmail(json!({"query": "has:drive"}), read.clone()));
    assert_eq!(c.fit, Fit::None);
    // A name is not an address.
    let c = one(gmail(json!({"from": "John"}), read.clone()));
    assert_eq!(c.fit, Fit::None);
    assert_eq!(told(&c), ["From John isn't available in Bareed rules"]);
    // Gmail filter forward redirects the original message, which on Gmail runs
    // as forward-as-attachment (partial fit with a redirect_attachment gap).
    let c = one(gmail(
        json!({"from": "news@shop.example"}),
        json!({"removeLabelIds": ["UNREAD"], "forward": "me@other.test"}),
    ));
    assert_eq!(c.fit, Fit::Partial, "{:?}", c.gaps);
    assert_eq!(c.rule["enabled"], false);
    assert_eq!(
        c.rule["actions"],
        json!([
            {"type": "mark read"},
            {"type": "redirect", "value": "me@other.test"}
        ])
    );
    assert!(
        c.gaps.iter().any(|g| g["t"] == "redirect_attachment"),
        "{:?}",
        c.gaps
    );
    // An invalid forward address remains a gap.
    let bad = one(gmail(
        json!({"from": "news@shop.example"}),
        json!({"removeLabelIds": ["UNREAD"], "forward": "not-an-address"}),
    ));
    assert_eq!(bad.fit, Fit::Partial);
    assert_eq!(
        told(&bad),
        ["Forward it to not-an-address isn't available in Bareed rules"]
    );
}

pub(crate) const TWO_BLOCKS: &str = "require [\"fileinto\", \"imap4flags\"];\nif header :contains \"Subject\" \"invoice\" {\n    fileinto \"Shipping\";\n    stop;\n}\nelsif address :is \"From\" \"boss@x.test\" {\n    addflag \"\\\\Flagged\";\n}\n";

#[test]
fn a_sieve_script_is_one_rule_for_each_block() {
    let copies = all(sieve(TWO_BLOCKS));
    assert_eq!(copies.len(), 2, "{copies:?}");
    let (first, second) = (&copies[0], &copies[1]);
    assert_eq!(first.fit, Fit::Full, "{:?}", first.gaps);
    assert_eq!(first.name, "Named (1)");
    assert_eq!(first.server_id, "s1");
    assert_eq!(first.rule["enabled"], true);
    assert_eq!(first.rule["stop"], true);
    assert_eq!(
        first.rule["conditions"],
        json!([{"field": "subject", "op": "contains", "value": "invoice", "asciiCase": true}])
    );
    assert_eq!(
        first.rule["actions"],
        json!([{"type": "move", "value": "f-ship"}])
    );
    // The second runs only when the first did not match.
    assert_eq!(second.fit, Fit::Full, "{:?}", second.gaps);
    assert_eq!(second.name, "Named (2)");
    assert_eq!(second.server_id, "s1");
    assert_eq!(
        second.rule["conditions"],
        json!([{"field": "sender", "op": "equals", "value": "boss@x.test"}])
    );
    assert_eq!(
        second.rule["exceptions"],
        json!([{"field": "subject", "op": "contains", "value": "invoice", "asciiCase": true}])
    );
    assert_eq!(second.rule["actions"], json!([{"type": "flag"}]));
    assert_ne!(first.fingerprint, second.fingerprint);
    // `asciiCase: true` preserves RFC 5228 `i;ascii-casemap`: matches "Monthly Invoice"
    // without broadening onto the ligature form "\u{fb01}nvoice".
    assert_eq!(
        done(&copies, &mail("Shop", "shop@x.test", "Monthly Invoice")),
        [json!({"type": "move", "value": "f-ship"})]
    );
    assert!(done(&copies, &mail("Shop", "shop@x.test", "\u{fb01}nvoice")).is_empty());
}

#[test]
fn a_sieve_script_with_one_block_keeps_its_name() {
    let mut rule = sieve("require \"fileinto\";\nif address :domain :is \"From\" \"shop.example\" {\n    fileinto \"Work\";\n}\n");
    let c = one(rule.clone());
    assert_eq!(c.fit, Fit::Full, "{:?}", c.gaps);
    assert_eq!(c.name, "Named");
    assert_eq!(c.server_id, "s1");
    assert_eq!(c.rule["enabled"], true);
    assert_eq!(
        c.rule["conditions"],
        json!([{"field": "sender", "op": "ends with", "value": "@shop.example"}])
    );
    assert_eq!(
        c.rule["actions"],
        json!([{"type": "move", "value": "f-work"}])
    );
    // A script that is not the active one is copied off.
    rule["enabled"] = json!(false);
    assert_eq!(one(rule).rule["enabled"], false);
}

#[test]
fn what_sieve_does_on_the_server_is_left_out() {
    let _lang = ScopedLang::new(Lang::En);
    // redirect :copy maps cleanly to Bareed's redirect action; plain redirect (no :copy)
    // cancels implicit keep on the server, so Bareed records a partial-fit gap.
    let copy_script = "if header :contains \"Subject\" \"x\" {\n    fileinto \"Work\";\n    redirect :copy \"me@other.test\";\n}\n";
    let c_copy = one(sieve(copy_script));
    assert_eq!(c_copy.fit, Fit::Full, "{:?}", told(&c_copy));
    assert_eq!(
        c_copy.rule["actions"],
        json!([
            {"type": "redirect", "value": "me@other.test"},
            {"type": "move", "value": "f-work"}
        ])
    );
    let plain_script = "if header :contains \"Subject\" \"x\" {\n    fileinto \"Work\";\n    redirect \"me@other.test\";\n}\n";
    let c_plain = one(sieve(plain_script));
    assert_eq!(c_plain.fit, Fit::Partial, "{:?}", told(&c_plain));
    assert_eq!(c_plain.rule["enabled"], false);
    assert_eq!(
        c_plain.rule["actions"],
        json!([
            {"type": "redirect", "value": "me@other.test"},
            {"type": "move", "value": "f-work"}
        ])
    );
    assert_eq!(c_plain.gaps[0]["t"], "redirect_no_keep");
    for server_only in [
        "vacation \"Away\";",
        "reject \"No\";",
        "discard;",
    ] {
        let script = format!("if header :contains \"Subject\" \"x\" {{\n    fileinto \"Work\";\n    {server_only}\n}}\n");
        let c = one(sieve(&script));
        assert_eq!(c.fit, Fit::Partial, "{server_only}: {:?}", told(&c));
        assert_eq!(c.rule["enabled"], false, "{server_only}");
        let told = told(&c);
        assert_eq!(told.len(), 1, "{server_only}: {told:?}");
        assert!(
            told[0].ends_with(" isn't available in Bareed rules"),
            "{told:?}"
        );
        assert!(
            told[0].starts_with(server_only.split([' ', ';']).next().unwrap()),
            "{told:?}"
        );
    }
    // A match Bareed rules can't make is not turned into "contains".
    let c = one(sieve(
        "require \"regex\";\nif header :regex \"Subject\" \"inv.*\" {\n    fileinto \"Work\";\n}\n",
    ));
    assert_eq!(c.fit, Fit::None);
    assert!(c.rule.is_null());
    // Spaces around what is looked for count on the server; Bareed rules
    // would drop them and match more mail.
    for test in [
        "header :contains \"Subject\" \" sale \"",
        "body :contains \"sale \"",
    ] {
        let c = one(sieve(&format!(
            "if {test} {{\n    fileinto \"Work\";\n}}\n"
        )));
        assert_eq!(c.fit, Fit::None, "{test}");
    }
    // A command outside any test runs on all mail.
    let c = one(sieve("require \"fileinto\";\nfileinto \"Work\";\n"));
    assert_eq!(c.fit, Fit::None);
}

pub(crate) fn microsoft_set() -> (Vec<Value>, Vec<String>) {
    let mut off = graph(
        json!({"subjectContains": ["newsletter"]}),
        json!({"markAsRead": true}),
    );
    off["id"] = json!("g-off");
    off["isEnabled"] = json!(false);
    let mut part = graph(
        json!({"subjectContains": ["invoice"]}),
        json!({"markAsRead": true, "markImportance": "high"}),
    );
    part["id"] = json!("g-part");
    let mut none = graph(
        json!({"subjectContains": ["x"]}),
        json!({"permanentDelete": true}),
    );
    none["id"] = json!("g-none");
    let rules = vec![
        graph(
            json!({"senderContains": ["fedex.com"]}),
            json!({"moveToFolder": "f-ship"}),
        ),
        part,
        off,
        none,
    ];
    let names = ["FedEx", "Invoices", "Newsletters", "Purge"]
        .map(String::from)
        .to_vec();
    (rules, names)
}
/// Copies `rules`, storing each copy in `stored` under a new ID.
pub(crate) fn copy_into(rules: &[Value], names: &[String], stored: &mut Vec<Value>) -> Outcome {
    let (folders, labels) = (folders(), labels());
    let cx = Context {
        account: "a",
        imap: false,
        outlook: false,
        folders: &folders,
        labels: &labels,
    };
    let mut next = stored.len();
    let mut save = |_: &Value| -> crate::Result<String> {
        next += 1;
        Ok(format!("id{next:03}"))
    };
    copy_all(rules, names, &[], &cx, stored, &mut save)
}

#[test]
fn copies_keep_the_servers_order_and_only_whole_ones_are_turned_off() {
    let _lang = ScopedLang::new(Lang::En);
    let (rules, names) = microsoft_set();
    let mut stored = vec![json!({"id": "id000", "name": "Mine"})];
    let outcome = copy_into(&rules, &names, &mut stored);
    assert_eq!(outcome.report["copied"], 2);
    assert_eq!(outcome.report["partial"], 1);
    assert_eq!(outcome.report["already"], 0);
    assert_eq!(outcome.report["skipped"].as_array().map(Vec::len), Some(1));
    assert_eq!(outcome.report["skipped"][0]["label"], "Purge");
    assert_eq!(outcome.report["failed"], json!([]));
    let stored_names: Vec<String> = stored.iter().map(|r| val(r, "/name")).collect();
    assert_eq!(stored_names, ["Mine", "FedEx", "Invoices", "Newsletters"]);
    // Only a rule copied whole that is on is turned off on the server:
    // not the one copied in part, the one already off, or the one not copied.
    assert_eq!(outcome.whole, [0]);
}

#[test]
fn a_rule_copied_before_is_skipped_and_a_changed_one_updates_its_copy_in_place() {
    let _lang = ScopedLang::new(Lang::En);
    let (mut rules, names) = microsoft_set();
    let mut stored = vec![];
    copy_into(&rules, &names, &mut stored);
    assert_eq!(stored.len(), 3);
    let again = copy_into(&rules, &names, &mut stored);
    assert_eq!(again.report["copied"], 0);
    assert_eq!(again.report["partial"], 0);
    assert_eq!(again.report["already"], 3);
    assert_eq!(again.report["updated"], 0);
    assert_eq!(stored.len(), 3, "nothing is copied twice");
    // The rule changed on the server: its copy is brought up to date in
    // place, under the ID it had. No second copy is made beside it.
    let before = stored[0].clone();
    rules[0]["actions"]["markAsRead"] = json!(true);
    let changed = copy_into(&rules, &names, &mut stored);
    assert_eq!(changed.report["copied"], 0);
    assert_eq!(changed.report["partial"], 0);
    assert_eq!(changed.report["already"], 2);
    assert_eq!(changed.report["updated"], 1);
    assert_eq!(changed.report["updatedOff"], 0);
    assert_eq!(changed.report["outdated"], json!([]));
    assert_eq!(stored.len(), 3);
    assert_eq!(stored[0]["id"], before["id"]);
    assert_eq!(stored[0]["name"], "FedEx");
    assert_eq!(stored[0]["enabled"], true, "it was on, and still copies in full");
    assert_eq!(stored[0]["source"]["serverId"], "g1");
    assert_ne!(
        stored[0]["source"]["fingerprint"],
        before["source"]["fingerprint"]
    );
    assert!(stored[0]["source"].get("gaps").is_none());
    let actions = stored[0]["actions"].as_array().unwrap();
    assert_eq!(actions.len(), 2, "{actions:?}");
    assert_eq!(actions[1], json!({"type": "move", "value": "f-ship"}));
    // A copy just updated does not stand in for its server rule in the
    // same step: the rule is left on.
    assert!(changed.whole.is_empty());
    // A server that lists a rule's fields in another order has not changed it.
    let reordered: Value = serde_json::from_str(
        r#"{"actions":{"markAsRead":true,"moveToFolder":"f-ship"},"conditions":{"senderContains":["fedex.com"]},"isEnabled":true,"displayName":"Named","id":"g1"}"#,
    )
    .unwrap();
    rules[0] = reordered;
    let same = copy_into(&rules, &names, &mut stored);
    assert_eq!(same.report["already"], 3);
    assert_eq!(same.report["updated"], 0);
}

#[test]
fn an_updated_copy_is_never_turned_on_and_is_off_when_it_leaves_something_out() {
    let _lang = ScopedLang::new(Lang::En);
    let (mut rules, names) = microsoft_set();
    let mut stored = vec![];
    copy_into(&rules, &names, &mut stored);
    // The reader turned the copy off; the rule then changed on the server,
    // where it is on. The update leaves the copy off.
    stored[0]["enabled"] = json!(false);
    rules[0]["actions"] = json!({"moveToFolder": "f-work"});
    let changed = copy_into(&rules, &names, &mut stored);
    assert_eq!(changed.report["updated"], 1);
    assert_eq!(stored[0]["enabled"], false);
    assert_eq!(
        stored[0]["actions"],
        json!([{"type": "move", "value": "f-work"}])
    );
    // A copy that was on, of a rule that no longer copies in full, is
    // turned off and says what was left out, as a new copy would.
    stored[0]["enabled"] = json!(true);
    rules[0]["actions"]["markImportance"] = json!("high");
    let partly = copy_into(&rules, &names, &mut stored);
    assert_eq!(partly.report["updated"], 1);
    assert_eq!(partly.report["updatedOff"], 1);
    assert_eq!(stored.len(), 3);
    assert_eq!(stored[0]["enabled"], false);
    assert_eq!(
        stored[0]["source"]["gaps"].as_array().map(Vec::len),
        Some(1)
    );
    assert!(partly.whole.is_empty());
}

#[test]
fn an_updated_copy_passes_over_the_mail_of_a_rule_that_began_to_stop_the_others() {
    let _lang = ScopedLang::new(Lang::En);
    let names = ["A".to_owned(), "B".to_owned()];
    let mut a = stopping(
        "g-a",
        json!({"subjectContains": ["boss"]}),
        json!({"markAsRead": true}),
    );
    let b = stopping(
        "g-b",
        json!({"senderContains": ["shop"]}),
        json!({"moveToFolder": "f-ship"}),
    );
    let mut stored = vec![];
    copy_into(&[a.clone(), b.clone()], &names, &mut stored);
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[1]["exceptions"], json!([]));
    // A now stops the rules after it: B's copy is another copy, and the
    // update gives it A's mail as an exception, so it never runs on more
    // mail than B does on the server.
    a["actions"]["stopProcessingRules"] = json!(true);
    let changed = copy_into(&[a, b], &names, &mut stored);
    assert_eq!(changed.report["updated"], 2);
    assert_eq!(changed.report["copied"], 0);
    assert_eq!(stored.len(), 2);
    assert_eq!(stored[0]["stop"], true);
    assert_eq!(
        stored[1]["exceptions"],
        json!([{"field": "subject", "op": "contains", "value": "boss"}])
    );
    assert_eq!(stored[1]["enabled"], true);
    assert!(changed.whole.is_empty());
}

#[test]
fn a_copy_that_cannot_be_stored_is_told_and_the_rest_go_on() {
    let (rules, names) = microsoft_set();
    let (folders, labels) = (folders(), labels());
    let cx = Context {
        account: "a",
        imap: false,
        outlook: false,
        folders: &folders,
        labels: &labels,
    };
    let mut stored = vec![];
    let mut calls = 0;
    let mut save = |_: &Value| -> crate::Result<String> {
        calls += 1;
        if calls == 1 {
            Err("The disk is full.".into())
        } else {
            Ok(format!("id{calls}"))
        }
    };
    let outcome = copy_all(&rules, &names, &[], &cx, &mut stored, &mut save);
    assert_eq!(
        outcome.report["failed"],
        json!([{"label": "FedEx", "problem": "The disk is full."}])
    );
    assert_eq!(outcome.report["copied"], 1);
    assert_eq!(outcome.report["partial"], 1);
    assert!(
        outcome.whole.is_empty(),
        "a rule that was not stored stays on, on the server"
    );
}

#[test]
fn arabic_names_and_what_was_left_out_are_told_in_arabic() {
    let _lang = ScopedLang::new(Lang::Ar);
    let (folders, labels) = (folders(), labels());
    let cx = Context {
        account: "a",
        imap: false,
        outlook: false,
        folders: &folders,
        labels: &labels,
    };
    let rule = graph(
        json!({"subjectContains": ["فاتورة"]}),
        json!({"markAsRead": true, "forwardAsAttachmentTo": [{"emailAddress": {"address": "boss@x.test"}}]}),
    );
    let c = map(&rule, "فواتير المورّدين", &cx).remove(0);
    assert_eq!(c.name, "فواتير المورّدين");
    assert_eq!(c.rule["name"], "فواتير المورّدين");
    assert_eq!(c.rule["conditions"][0]["value"], "فاتورة");
    let told = gap_text(&c.gaps[0], &|_| "إعادة التوجيه إلى".to_owned());
    assert_eq!(told, "إعادة التوجيه إلى boss@x.test غير متاح في قواعد بريد");
    // A changed rule's copy is brought up to date under its Arabic name.
    let mut stored = vec![json!({"source": {"serverId": "g1", "fingerprint": "old"}})];
    let mut save = |_: &Value| -> crate::Result<String> { Ok("id1".into()) };
    copy_all(
        &[rule],
        &["فواتير المورّدين".to_owned()],
        &[],
        &cx,
        &mut stored,
        &mut save,
    );
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0]["name"], "فواتير المورّدين");
    let damaged = gap_template("damaged", false);
    for template in GAP_TEMPLATES.into_iter().chain([damaged]) {
        let arabic = crate::i18n::tr_str(template);
        assert_ne!(arabic, template, "no Arabic for {template:?}");
        assert_eq!(
            arabic.contains("{}"),
            template.contains("{}"),
            "{template:?}"
        );
        assert!(gap_template_known(template), "{template:?}");
    }
}
/// Every listed sentence is one `gap_template` gives.
fn gap_template_known(template: &str) -> bool {
    [
        "folder",
        "folder_ambiguous",
        "combine",
        "branch",
        "always",
        "nothing",
        "unread",
        "damaged",
        "file",
        "off",
        "sieve",
        "scope",
        "words",
        "stopped",
        "spam",
        "earlier",
        "server_forwards",
        "redirect_attachment",
        "redirect_no_keep",
        "unavailable",
    ]
    .iter()
    .any(|kind| gap_template(kind, true) == template || gap_template(kind, false) == template)
}

// What a review of the first version found.

pub(crate) fn context<'a>(folders: &'a [Folder], labels: &'a Value) -> Context<'a> {
    Context {
        account: "a",
        imap: false,
        outlook: false,
        folders,
        labels,
    }
}
pub(crate) fn mail(name: &str, address: &str, subject: &str) -> Value {
    json!({"from": {"emailAddress": {"name": name, "address": address}}, "subject": subject})
}
/// What the copies do to `message`, run as Bareed runs its rules.
pub(crate) fn done(copies: &[Copy], message: &Value) -> Vec<Value> {
    let rules: Vec<Value> = copies
        .iter()
        .filter(|c| c.rule.is_object())
        .map(|c| c.rule.clone())
        .collect();
    crate::rules::actions(&rules, message)
}
const BRANCH: &str =
    "It runs only when an earlier part of the script doesn't match, which Bareed rules can't keep";

#[test]
fn a_block_after_one_that_stops_the_script_leaves_its_mail_alone() {
    let _lang = ScopedLang::new(Lang::En);
    // The first block can't be copied, and it stops the script for the
    // boss's mail: the second is not left to trash the boss's invoices.
    let copies = all(sieve(
        "require [\"regex\", \"fileinto\"];\nif header :regex \"from\" \"boss\" {\n    stop;\n}\nif header :contains \"subject\" \"invoice\" {\n    fileinto \"Trash\";\n}\n",
    ));
    assert_eq!(copies.len(), 2, "{copies:?}");
    assert_eq!(copies[0].fit, Fit::None);
    assert_eq!(copies[1].fit, Fit::Partial, "{:?}", told(&copies[1]));
    assert_eq!(copies[1].rule["enabled"], false);
    assert_eq!(told(&copies[1]), [BRANCH]);
    assert!(done(&copies, &mail("The Boss", "boss@x.test", "invoice 7")).is_empty());
    // A test Bareed rules can make exactly (`to` checks all recipients just
    // like RFC 5228 `address`) is the later block's exception.
    let copies = all(sieve(
        "require \"fileinto\";\nif address :is \"to\" \"boss@x.test\" {\n    stop;\n}\nif header :contains \"subject\" \"invoice\" {\n    fileinto \"Trash\";\n}\n",
    ));
    assert_eq!(copies.len(), 2, "{copies:?}");
    assert_eq!(copies[1].fit, Fit::Full, "{:?}", told(&copies[1]));
    assert_eq!(copies[1].rule["enabled"], true);
    assert_eq!(
        copies[1].rule["exceptions"],
        json!([{"field": "to", "op": "equals", "value": "boss@x.test"}])
    );
    let to_boss = json!({
        "from": {"emailAddress": {"name": "A Shop", "address": "shop@x.test"}},
        "toRecipients": [{"emailAddress": {"address": "boss@x.test"}}],
        "subject": "invoice 7",
    });
    let to_other = json!({
        "from": {"emailAddress": {"name": "A Shop", "address": "shop@x.test"}},
        "toRecipients": [{"emailAddress": {"address": "me@x.test"}}],
        "subject": "invoice 7",
    });
    assert!(done(&copies, &to_boss).is_empty());
    assert_eq!(
        done(&copies, &to_other),
        [json!({"type": "move", "value": "trash-id"})]
    );
    // An unguarded `address :is "from"` stop can match any address in a
    // multi-From header while Bareed checks only the first address, so the
    // later block stays disabled with a branch gap.
    let from_stop = all(sieve(
        "require \"fileinto\";\nif address :is \"from\" \"boss@x.test\" {\n    stop;\n}\nif header :contains \"subject\" \"invoice\" {\n    fileinto \"Trash\";\n}\n",
    ));
    assert_eq!(from_stop[1].fit, Fit::Partial, "{:?}", told(&from_stop[1]));
    assert_eq!(from_stop[1].rule["enabled"], false);
    assert_eq!(told(&from_stop[1]), [BRANCH]);
    // A stop inside an `elsif` ends the script for mail no test here names.
    let copies = all(sieve(
        "require \"fileinto\";\nif header :contains \"subject\" \"a\" {\n    fileinto \"Work\";\n}\nelsif header :contains \"subject\" \"b\" {\n    stop;\n}\nif header :contains \"subject\" \"invoice\" {\n    fileinto \"Trash\";\n}\n",
    ));
    assert_eq!(copies.len(), 3, "{copies:?}");
    assert_eq!(copies[2].rule["enabled"], false);
    assert_eq!(told(&copies[2]), [BRANCH]);
}

#[test]
fn a_match_that_finds_less_mail_is_never_an_exception() {
    let _lang = ScopedLang::new(Lang::En);
    // The server finds "Boss" in the sender's name; Bareed rules look at
    // the address alone. As a condition that only matches less mail. As
    // what holds the next branch back it would let that branch run on the
    // boss's mail.
    let copies = all(sieve(
        "require \"fileinto\";\nif header :contains \"from\" \"Boss\" {\n    fileinto \"Work\";\n}\nelsif header :contains \"subject\" \"invoice\" {\n    fileinto \"Trash\";\n}\n",
    ));
    assert_eq!(copies.len(), 2, "{copies:?}");
    let (first, second) = (&copies[0], &copies[1]);
    assert_eq!(first.fit, Fit::Full, "{:?}", told(first));
    assert!(!first.exact, "it finds less mail than the server does");
    assert_eq!(second.fit, Fit::Partial, "{:?}", told(second));
    assert_eq!(second.rule["enabled"], false);
    assert_eq!(told(second), [BRANCH]);
    let moved = done(&copies, &mail("Boss", "b@x.test", "invoice"));
    assert!(
        !moved.contains(&json!({"type": "move", "value": "trash-id"})),
        "{moved:?}"
    );
    // The same for "not".
    let c = one(sieve(
        "require \"fileinto\";\nif allof (header :contains \"subject\" \"x\", not header :contains \"from\" \"Boss\") {\n    fileinto \"Work\";\n}\n",
    ));
    assert_eq!(c.fit, Fit::Partial, "{:?}", told(&c));
    assert_eq!(c.rule["enabled"], false);
    assert_eq!(c.rule["exceptions"], json!([]));
    // Unguarded `not address :is "from"` also finds less mail in Bareed on
    // multi-From headers, so it is never kept as an enabled exception.
    let c_from = one(sieve(
        "require \"fileinto\";\nif allof (header :contains \"subject\" \"x\", not address :is \"from\" \"boss@x.test\") {\n    fileinto \"Work\";\n}\n",
    ));
    assert_eq!(c_from.fit, Fit::Partial, "{:?}", told(&c_from));
    assert_eq!(c_from.rule["enabled"], false);
    assert_eq!(c_from.rule["exceptions"], json!([]));
    // An exact one (`to`, which evaluates all recipients) is kept as the
    // exception it is.
    let c = one(sieve(
        "require \"fileinto\";\nif allof (header :contains \"subject\" \"x\", not address :is \"to\" \"boss@x.test\") {\n    fileinto \"Work\";\n}\n",
    ));
    assert_eq!(c.fit, Fit::Full, "{:?}", told(&c));
    assert_eq!(
        c.rule["exceptions"],
        json!([{"field": "to", "op": "equals", "value": "boss@x.test"}])
    );
}

#[test]
fn a_server_rule_is_turned_off_only_for_copies_that_are_on_whole_and_exact() {
    let _lang = ScopedLang::new(Lang::En);
    let (rules, names) = microsoft_set();
    let mut stored = vec![];
    assert_eq!(copy_into(&rules, &names, &mut stored).whole, [0]);
    // Copied before and still on: the copy stands in for the server rule.
    assert_eq!(copy_into(&rules, &names, &mut stored).whole, [0]);
    // The reader turned the copy off since: the server rule stays on.
    stored[0]["enabled"] = json!(false);
    let again = copy_into(&rules, &names, &mut stored);
    assert_eq!(again.report["already"], 3);
    assert!(again.whole.is_empty(), "{:?}", again.whole);
    let (folders, labels) = (folders(), labels());
    let cx = context(&folders, &labels);
    let copies = map(&rules[0], "FedEx", &cx);
    assert!(!turn_off_ok(&rules[0], &copies, &stored));
    stored[0]["enabled"] = json!(true);
    assert!(turn_off_ok(&rules[0], &copies, &stored));
    // A copy that left something out does not stand in for it either.
    stored[0]["source"]["gaps"] = json!([{"t": "stopped"}]);
    assert!(!turn_off_ok(&rules[0], &copies, &stored));
    assert!(copy_into(&rules, &names, &mut stored).whole.is_empty());
    // A copy that matches less mail than the server rule is made and on,
    // and the server rule is left on to catch the rest.
    for script_text in [
        "require \"fileinto\";\nif header :contains \"from\" \"shop\" {\n    fileinto \"Work\";\n}\n",
        "require \"fileinto\";\nif address :is \"from\" \"shop@x.test\" {\n    fileinto \"Work\";\n}\n",
    ] {
        let script = sieve(script_text);
        let mut stored = vec![];
        let outcome = copy_into(&[script.clone()], &["Shop".to_owned()], &mut stored);
        assert_eq!(outcome.report["copied"], 1, "{script_text}");
        assert_eq!(stored[0]["enabled"], true, "{script_text}");
        assert!(outcome.whole.is_empty(), "inexact From copy must not qualify for auto-off: {script_text}");
        assert!(!turn_off_ok(&script, &map(&script, "Shop", &cx), &[]), "{script_text}");
    }
}

#[test]
fn only_a_server_that_turns_one_rule_off_is_asked_to() {
    assert!(can_turn_off(&json!({})));
    assert!(can_turn_off(
        &json!({"toggle": true, "singleActive": false})
    ));
    // Gmail filters have no off.
    assert!(!can_turn_off(&json!({"toggle": false})));
    // A server that runs one script would stop filtering altogether.
    assert!(!can_turn_off(&json!({"singleActive": true})));
}

pub(crate) fn stopping(id: &str, conditions: Value, actions: Value) -> Value {
    let mut rule = graph(conditions, actions);
    rule["id"] = json!(id);
    rule
}

#[test]
fn a_microsoft_rule_that_stops_the_others_is_kept_out_of_their_way() {
    let _lang = ScopedLang::new(Lang::En);
    let (folders, labels) = (folders(), labels());
    let cx = context(&folders, &labels);
    let names = ["A".to_owned(), "B".to_owned()];
    let b = stopping(
        "g-b",
        json!({"senderContains": ["shop"]}),
        json!({"delete": true}),
    );
    let trash = json!({"type": "move", "value": "trash-id"});
    let both = mail("Shop", "orders@shop.test", "boss asks");
    // A permanently deletes and stops: it is not copied, and B passes over A's mail.
    let a = stopping(
        "g-a",
        json!({"subjectContains": ["boss"]}),
        json!({"permanentDelete": true, "stopProcessingRules": true}),
    );
    let copies: Vec<Copy> = plan(&[a.clone(), b.clone()], &names, &[], &cx)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(copies[0].fit, Fit::None);
    assert_eq!(copies[1].fit, Fit::Full, "{:?}", told(&copies[1]));
    assert_eq!(
        copies[1].rule["exceptions"],
        json!([{"field": "subject", "op": "contains", "value": "boss"}])
    );
    assert!(done(&copies, &both).is_empty());
    assert_eq!(
        done(&copies, &mail("Shop", "orders@shop.test", "hello")),
        [trash.clone()]
    );
    // What A matches can't be said as an exception: B is made turned off.
    let a = stopping(
        "g-a",
        json!({"subjectContains": ["boss"], "bodyContains": ["urgent"]}),
        json!({"permanentDelete": true, "stopProcessingRules": true}),
    );
    let copies: Vec<Copy> = plan(&[a, b.clone()], &names, &[], &cx)
        .into_iter()
        .flatten()
        .collect();
    assert_eq!(copies[1].fit, Fit::Partial);
    assert_eq!(copies[1].rule["enabled"], false);
    assert_eq!(
        told(&copies[1]),
        ["An earlier rule stops the rules after it on its mail, and this copy can't tell which mail that is"]
    );
    assert!(done(&copies, &both).is_empty());
    // A copies whole and stops in Bareed rules as it does on the server.
    let a = stopping(
        "g-a",
        json!({"subjectContains": ["boss"]}),
        json!({"markAsRead": true, "stopProcessingRules": true}),
    );
    let copies: Vec<Copy> = plan(&[a.clone(), b.clone()], &names, &[], &cx)
        .into_iter()
        .flatten()
        .collect();
    // B passes over A's mail by itself all the same: A's copy may be
    // turned off, fail to be stored, or come after B among the Bareed rules.
    let unless = json!([{"field": "subject", "op": "contains", "value": "boss"}]);
    assert_eq!(copies[0].rule["stop"], true);
    assert_eq!(copies[1].rule["exceptions"], unless);
    assert_eq!(done(&copies, &both), [json!({"type": "mark read"})]);
    assert!(done(&copies[1..], &both).is_empty());
    // B copied alone: A is not among the Bareed rules, and still counts.
    let rest = [a.clone(), b.clone()];
    let alone = plan(&[b.clone()], &names[1..], &rest, &cx).remove(0);
    assert_eq!(alone[0].name, "B");
    assert_eq!(alone[0].rule["exceptions"], unless);
    // Copied alone or with the others, it is the same copy.
    assert_eq!(alone[0].fingerprint, copies[1].fingerprint);
    assert_eq!(
        alone[0].rule["source"]["fingerprint"],
        copies[1].fingerprint.as_str()
    );
}

#[test]
fn a_copy_made_before_a_rule_began_to_stop_the_others_is_not_the_same_copy() {
    let _lang = ScopedLang::new(Lang::En);
    let (folders, labels) = (folders(), labels());
    let cx = context(&folders, &labels);
    let names = ["A".to_owned(), "B".to_owned()];
    let mut a = stopping(
        "g-a",
        json!({"subjectContains": ["boss"]}),
        json!({"markAsRead": true, "stopProcessingRules": true}),
    );
    a["isEnabled"] = json!(false);
    let b = stopping(
        "g-b",
        json!({"senderContains": ["shop"]}),
        json!({"delete": true}),
    );
    // A is off on the server: B is copied alone, on, and holds nothing back.
    let mut stored = vec![];
    let mut next = 0;
    let mut save = |_: &Value| -> crate::Result<String> {
        next += 1;
        Ok(format!("id{next:03}"))
    };
    let all = [a.clone(), b.clone()];
    let first = copy_all(&[b.clone()], &names[1..], &all, &cx, &mut stored, &mut save);
    assert_eq!(first.whole, [0]);
    assert_eq!(stored[0]["enabled"], true);
    assert_eq!(stored[0]["exceptions"], json!([]));
    // A is turned on: B's copy no longer says what the server does, so it
    // does not stand in for B, and B is copied again, turned off.
    a["isEnabled"] = json!(true);
    let all = [a.clone(), b.clone()];
    let planned = plan(&all, &names, &[], &cx);
    assert_eq!(
        known(
            &planned[1][0],
            &stored,
            &[planned[1][0].fingerprint.clone()]
        ),
        Known::Changed
    );
    assert!(!turn_off_ok(&b, &planned[1], &stored));
    let second = copy_all(&all, &names, &[], &cx, &mut stored, &mut save);
    assert!(second.whole.is_empty(), "{:?}", second.whole);
    // A is copied, and B's copy is brought up to date in place: no second
    // copy of B is made, and it passes over A's mail now.
    assert_eq!(stored.len(), 2);
    assert_eq!(second.report["updated"], 1, "{:?}", second.report);
    assert_eq!(second.report["outdated"], json!([]));
    assert_eq!(stored[0]["name"], "B");
    assert_eq!(
        stored[0]["exceptions"],
        json!([{"field": "subject", "op": "contains", "value": "boss"}])
    );
}

#[test]
fn a_rule_that_stops_the_others_is_turned_off_only_with_all_of_them() {
    let _lang = ScopedLang::new(Lang::En);
    let names = ["A".to_owned(), "B".to_owned()];
    let a = stopping(
        "g-a",
        json!({"fromAddresses": [{"emailAddress": {"address": "boss@x.test"}}]}),
        json!({"moveToFolder": "f-work", "stopProcessingRules": true}),
    );
    // B permanently deletes, which only the server does: it stays on there, and with
    // A turned off it would start deleting the boss's invoices.
    let b = stopping(
        "g-b",
        json!({"subjectContains": ["invoice"]}),
        json!({"permanentDelete": true}),
    );
    let outcome = copy_into(&[a.clone(), b.clone()], &names, &mut vec![]);
    assert_eq!(outcome.report["copied"], 1);
    assert!(outcome.whole.is_empty(), "{:?}", outcome.whole);
    // With every later rule that is on turned off too, A may be.
    let c = stopping(
        "g-c",
        json!({"subjectContains": ["x"]}),
        json!({"markAsRead": true}),
    );
    let rules = [a.clone(), c.clone()];
    assert_eq!(copy_into(&rules, &names, &mut vec![]).whole, [0, 1]);
    // A later rule that is off on the server runs on nothing either way.
    let mut off = b.clone();
    off["isEnabled"] = json!(false);
    assert_eq!(copy_into(&[a.clone(), off], &names, &mut vec![]).whole, [0]);
    // A later rule that is not copied at all counts as well.
    assert!(turn_off_set(&[a.clone()], &[a.clone(), b.clone()], &[0]).is_empty());
    assert_eq!(turn_off_set(&[c.clone()], &[a, c], &[0]), [0]);
}

#[test]
fn a_stopping_rule_that_could_not_be_stored_is_still_kept_out_of_the_way() {
    let _lang = ScopedLang::new(Lang::En);
    let (folders, labels) = (folders(), labels());
    let cx = context(&folders, &labels);
    let names = ["A".to_owned(), "B".to_owned()];
    let a = stopping(
        "g-a",
        json!({"subjectContains": ["boss"]}),
        json!({"markAsRead": true, "stopProcessingRules": true}),
    );
    let b = stopping(
        "g-b",
        json!({"senderContains": ["shop"]}),
        json!({"delete": true}),
    );
    let mut stored = vec![];
    let mut calls = 0;
    let mut save = |_: &Value| -> crate::Result<String> {
        calls += 1;
        if calls == 1 {
            Err("The disk is full.".into())
        } else {
            Ok(format!("id{calls}"))
        }
    };
    let outcome = copy_all(&[a, b], &names, &[], &cx, &mut stored, &mut save);
    assert_eq!(outcome.report["failed"][0]["label"], "A");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0]["name"], "B");
    assert!(
        crate::rules::actions(&stored, &mail("Shop", "orders@shop.test", "boss asks")).is_empty()
    );
}

#[test]
fn a_return_outside_any_test_ends_the_script() {
    let c = one(sieve(
        "require [\"fileinto\", \"imap4flags\", \"include\"];\nif header :contains \"subject\" \"a\" {\n    addflag \"\\\\Flagged\";\n}\nreturn;\nif header :contains \"subject\" \"b\" {\n    fileinto \"Work\";\n}\n",
    ));
    assert_eq!(c.fit, Fit::Full, "{:?}", c.gaps);
    assert_eq!(c.name, "Named");
    assert_eq!(c.rule["actions"], json!([{"type": "flag"}]));
}

#[test]
fn a_reply_that_the_rule_may_still_be_on_is_not_a_rule_turned_off() {
    let _lang = ScopedLang::new(Lang::En);
    assert_eq!(toggle_problem(&json!({"rules": []})), None);
    assert_eq!(toggle_problem(&json!({"conflict": false})), None);
    assert_eq!(
        toggle_problem(&json!({"outcomeUnknown": true, "detail": "timeout"})).as_deref(),
        Some("The server didn't say whether the rule was turned off. Check it there.")
    );
    assert_eq!(
        toggle_problem(&json!({"notApplied": true, "detail": "Busy"})).as_deref(),
        Some("Busy")
    );
    assert_eq!(
        toggle_problem(&json!({"conflict": true})).as_deref(),
        Some("The server didn't turn the rule off.")
    );
}

#[test]
fn letters_the_server_folds_differently_are_not_matched_more_loosely() {
    let _lang = ScopedLang::new(Lang::En);
    let block = |test: &str| {
        one(sieve(&format!(
            "if {test} {{\n    fileinto \"Work\";\n}}\n"
        )))
    };
    // The server's default comparator tells "Über" from "über".
    assert_eq!(
        block("header :contains \"subject\" \"Über\"").fit,
        Fit::None
    );
    assert_eq!(block("body :contains \"über\"").fit, Fit::None);
    // Asked to fold every letter, it matches as Bareed rules do.
    let c = block("header :comparator \"i;unicode-casemap\" :contains \"subject\" \"Über\"");
    assert_eq!(c.fit, Fit::Full, "{:?}", told(&c));
    // Letters without case, and ASCII ones, are the same either way.
    for value in ["فاتورة", "Invoice 7"] {
        let c = block(&format!("header :contains \"subject\" \"{value}\""));
        assert_eq!(c.fit, Fit::Full, "{value}: {:?}", told(&c));
        assert_eq!(c.rule["conditions"][0]["value"], value);
    }
}

#[test]
fn a_category_never_holds_a_rule_back() {
    let _lang = ScopedLang::new(Lang::En);
    // "Except if it has the category": an earlier rule may have given it,
    // and that is not on the message Bareed rules are run on.
    let mut rule = graph(
        json!({"subjectContains": ["x"]}),
        json!({"markAsRead": true}),
    );
    rule["exceptions"] = json!({"categories": ["Work"]});
    let c = one(rule);
    assert_eq!(c.fit, Fit::Partial, "{:?}", told(&c));
    assert_eq!(c.rule["enabled"], false);
    assert_eq!(c.rule["exceptions"], json!([]));
    // The same for a rule that stops the others when the mail has a category.
    let (folders, labels) = (folders(), labels());
    let cx = context(&folders, &labels);
    let names = ["A".to_owned(), "B".to_owned()];
    let a = stopping(
        "g-a",
        json!({"categories": ["Work"]}),
        json!({"markAsRead": true, "stopProcessingRules": true}),
    );
    let b = stopping(
        "g-b",
        json!({"senderContains": ["shop"]}),
        json!({"delete": true}),
    );
    let copies = plan(&[a, b], &names, &[], &cx);
    assert_eq!(copies[0][0].fit, Fit::Full);
    assert_eq!(copies[1][0].fit, Fit::Partial);
    assert_eq!(copies[1][0].rule["enabled"], false);
    assert_eq!(copies[1][0].rule["exceptions"], json!([]));
}

#[test]
fn rules_are_copied_as_the_server_has_them_now() {
    let was = |id: &str, word: &str| {
        stopping(
            id,
            json!({"subjectContains": [word]}),
            json!({"markAsRead": true}),
        )
    };
    let picked = [was("g1", "a"), was("g2", "b"), was("g3", "c")];
    let names = ["One", "Two", "Three"].map(String::from);
    // Since the question: g2 is gone, g3 runs first and has changed, and
    // there is a new rule nobody picked.
    let now = [was("g3", "changed"), was("g9", "new"), was("g1", "a")];
    let (rules, named, gone) = refreshed(&picked, &names, &now);
    assert_eq!(rules, [now[0].clone(), now[2].clone()]);
    assert_eq!(named, ["Three", "One"]);
    assert_eq!(gone, ["Two"]);
}

#[test]
fn a_block_that_moved_in_its_script_is_not_copied_again() {
    let _lang = ScopedLang::new(Lang::En);
    let blocks = "if header :contains \"subject\" \"a\" {\n    addflag \"\\\\Flagged\";\n}\nif header :contains \"subject\" \"b\" {\n    addflag \"\\\\Seen\";\n}\n";
    let head = "require [\"fileinto\", \"imap4flags\"];\n";
    let names = ["Filters".to_owned()];
    let mut stored = vec![];
    let first = copy_into(&[sieve(&format!("{head}{blocks}"))], &names, &mut stored);
    assert_eq!(first.report["copied"], 2, "{:?}", first.report);
    // A block is put before the two: they are the same blocks still.
    let grown = format!(
        "{head}if header :contains \"subject\" \"c\" {{\n    fileinto \"Work\";\n}}\n{blocks}"
    );
    let second = copy_into(&[sieve(&grown)], &names, &mut stored);
    assert_eq!(second.report["already"], 2, "{:?}", second.report);
    assert_eq!(second.report["copied"], 1);
    assert_eq!(second.report["partial"], 0);
    assert_eq!(stored.len(), 3);
    assert_eq!(stored[2]["name"], "Filters (1)");
    assert_eq!(stored[2]["enabled"], true);
    assert!(stored.iter().all(|r| r["source"]["serverId"] == "s1"));
    // A block rewritten has its copy brought up to date in place.
    let third = copy_into(
        &[sieve(&grown.replace("\"b\"", "\"bb\""))],
        &names,
        &mut stored,
    );
    assert_eq!(third.report["already"], 2, "{:?}", third.report);
    assert_eq!(third.report["updated"], 1);
    assert_eq!(third.report["copied"], 0);
    assert_eq!(stored.len(), 3);
    assert!(stored.iter().all(|r| !val(r, "/name").contains("(updated)")));
}

#[test]
fn protons_spam_guard_is_told_since_bareed_rules_run_on_spam() {
    let _lang = ScopedLang::new(Lang::En);
    let spam = "On the server it leaves spam alone, and Bareed rules run on spam too";
    let guard = "require [\"fileinto\", \"environment\", \"variables\", \"relational\", \"comparator-i;ascii-numeric\", \"spamtest\"];\nif allof (environment :matches \"vnd.proton.spam-threshold\" \"*\", spamtest :value \"ge\" :comparator \"i;ascii-numeric\" \"${1}\") {\n    return;\n}\n";
    for next in ["if", "elsif"] {
        let script = format!(
            "{guard}{next} address :is \"from\" \"a@x.test\" {{\n    fileinto \"Work\";\n}}\n"
        );
        let c = one(sieve(&script));
        assert_eq!(c.name, "Named", "{next}");
        assert_eq!(c.fit, Fit::Partial, "{next}: {:?}", told(&c));
        assert_eq!(c.rule["enabled"], false, "{next}");
        assert_eq!(told(&c), [spam], "{next}");
        assert_eq!(
            c.rule["actions"],
            json!([{"type": "move", "value": "f-work"}]),
            "{next}"
        );
    }
}

// What a third review found.

#[test]
fn rules_are_turned_off_the_last_first_and_a_stopping_rule_only_after_them() {
    let _lang = ScopedLang::new(Lang::En);
    let a = stopping(
        "g-a",
        json!({"subjectContains": ["boss"]}),
        json!({"markAsRead": true, "stopProcessingRules": true}),
    );
    let c = stopping(
        "g-c",
        json!({"subjectContains": ["x"]}),
        json!({"markAsRead": true}),
    );
    let rules = [a, c.clone(), c];
    // The later rule can't be turned off: the stopping rule is not asked,
    // or the later one would start running on its mail.
    let mut asked = vec![];
    let (off, still) = turn_off(&rules, &[0, 1], &mut |k: usize| -> Result<(), String> {
        asked.push(k);
        Err("Busy".to_owned())
    });
    assert_eq!(asked, [1]);
    assert_eq!(off, 0);
    assert_eq!(still.len(), 2);
    assert_eq!(
        still[0],
        (
            0,
            "It stays on because a later rule couldn't be turned off.".to_owned()
        )
    );
    assert_eq!(still[1], (1, "Busy".to_owned()));
    // A rule that stops nothing is turned off whatever became of the others.
    let mut asked = vec![];
    let (off, still) = turn_off(&rules, &[1, 2], &mut |k: usize| -> Result<(), String> {
        asked.push(k);
        if k == 2 {
            Err("Busy".to_owned())
        } else {
            Ok(())
        }
    });
    assert_eq!(asked, [2, 1]);
    assert_eq!(off, 1);
    assert_eq!(still, [(2, "Busy".to_owned())]);
    // All goes well: the last first.
    let mut asked = vec![];
    let (off, still) = turn_off(&rules, &[0, 1, 2], &mut |k: usize| -> Result<(), String> {
        asked.push(k);
        Ok(())
    });
    assert_eq!(asked, [2, 1, 0]);
    assert_eq!(off, 3);
    assert!(still.is_empty());
}

fn proton(id: &str, script: &str) -> Value {
    json!({"ID": id, "Name": id, "Status": 1, "Sieve": script})
}

#[test]
fn a_proton_filter_that_stops_keeps_its_mail_from_the_filters_after_it() {
    let _lang = ScopedLang::new(Lang::En);
    let (folders, labels) = (folders(), labels());
    let cx = context(&folders, &labels);
    let names = ["A".to_owned(), "B".to_owned()];
    let a = proton(
        "p-a",
        "require \"fileinto\";\nif address :is \"to\" \"boss@x.test\" {\n    fileinto \"Work\";\n    stop;\n}\n",
    );
    let b = proton(
        "p-b",
        "require \"fileinto\";\nif header :contains \"subject\" \"invoice\" {\n    fileinto \"Trash\";\n}\n",
    );
    let mut stored = vec![];
    let outcome = copy_into(&[a.clone(), b.clone()], &names, &mut stored);
    assert_eq!(outcome.report["copied"], 2, "{:?}", outcome.report);
    assert_eq!(
        stored[1]["exceptions"],
        json!([{"field": "to", "op": "equals", "value": "boss@x.test"}])
    );
    // B's copy alone leaves the boss's invoices be, as B does on the server.
    let to_boss = json!({
        "from": {"emailAddress": {"name": "Shop", "address": "shop@x.test"}},
        "toRecipients": [{"emailAddress": {"address": "boss@x.test"}}],
        "subject": "invoice",
    });
    let to_shop = json!({
        "from": {"emailAddress": {"name": "Shop", "address": "shop@x.test"}},
        "toRecipients": [{"emailAddress": {"address": "me@x.test"}}],
        "subject": "invoice",
    });
    assert!(crate::rules::actions(&stored[1..], &to_boss).is_empty());
    assert_eq!(
        crate::rules::actions(&stored[1..], &to_shop),
        [json!({"type": "move", "value": "trash-id"})]
    );
    // Both go off together, and A never without B.
    assert_eq!(outcome.whole, [0, 1]);
    assert!(turn_off_set(&[a.clone()], &[a.clone(), b.clone()], &[0]).is_empty());
    // A filter that stops for every message it gets: B can't tell that mail.
    let top = proton(
        "p-a",
        "require \"fileinto\";\nif address :is \"to\" \"boss@x.test\" {\n    fileinto \"Work\";\n}\nstop;\n",
    );
    let copies = plan(&[top, b], &names, &[], &cx);
    assert_eq!(copies[1][0].fit, Fit::Partial);
    assert_eq!(copies[1][0].rule["enabled"], false);
    assert_eq!(
        told(&copies[1][0]),
        ["An earlier rule stops the rules after it on its mail, and this copy can't tell which mail that is"]
    );
}

#[test]
fn a_server_rule_stays_on_when_a_bareed_rule_before_its_copy_stops_the_others() {
    let _lang = ScopedLang::new(Lang::En);
    let (folders, labels) = (folders(), labels());
    let cx = context(&folders, &labels);
    let a = stopping(
        "g-a",
        json!({"senderContains": ["shop"]}),
        json!({"delete": true}),
    );
    let s = stopping(
        "g-s",
        json!({"subjectContains": ["sale"]}),
        json!({"markAsRead": true, "stopProcessingRules": true}),
    );
    // On the server A runs before S. S is copied first, so its copy comes
    // before A's among the Bareed rules and keeps mail from it.
    let all = [a.clone(), s.clone()];
    let mut stored = vec![];
    let mut next = 0;
    let mut save = |_: &Value| -> crate::Result<String> {
        next += 1;
        Ok(format!("id{next:03}"))
    };
    let first = copy_all(&[s], &["S".to_owned()], &all, &cx, &mut stored, &mut save);
    assert_eq!(first.whole, [0]);
    let second = copy_all(
        &[a.clone()],
        &["A".to_owned()],
        &all,
        &cx,
        &mut stored,
        &mut save,
    );
    assert_eq!(second.report["copied"], 1);
    assert!(second.whole.is_empty(), "{:?}", second.whole);
    assert_eq!(second.shadowed, [0]);
    // The same for a rule of the reader's own that stops the others.
    let mut stored = vec![json!({"id": "id000", "name": "Mine", "enabled": true, "stop": true})];
    let third = copy_into(&[a.clone()], &["A".to_owned()], &mut stored);
    assert!(third.whole.is_empty());
    assert_eq!(third.shadowed, [0]);
    // One that is off stops nothing.
    let mut stored = vec![json!({"id": "id000", "name": "Mine", "enabled": false, "stop": true})];
    assert_eq!(copy_into(&[a], &["A".to_owned()], &mut stored).whole, [0]);
}

#[test]
fn a_microsoft_value_with_spaces_around_it_is_left_out() {
    // "re " is not "re": without the space it finds "recipe" too.
    let c = one(graph(
        json!({"subjectContains": ["re "], "bodyContains": ["x"]}),
        json!({"markAsRead": true}),
    ));
    assert_eq!(c.fit, Fit::Partial);
    assert_eq!(c.rule["enabled"], false);
    assert_eq!(
        c.rule["conditions"],
        json!([{"field": "body", "op": "contains", "value": "x"}])
    );
    let c = one(graph(
        json!({"subjectContains": ["re "]}),
        json!({"markAsRead": true}),
    ));
    assert_eq!(c.fit, Fit::None);
}

#[test]
fn only_the_rules_the_question_counted_are_turned_off() {
    let a = stopping(
        "g-a",
        json!({"subjectContains": ["boss"]}),
        json!({"markAsRead": true, "stopProcessingRules": true}),
    );
    let c = stopping(
        "g-c",
        json!({"subjectContains": ["x"]}),
        json!({"markAsRead": true}),
    );
    let rules = [a, c];
    let ids = |ids: &[&str]| -> Vec<String> { ids.iter().map(|id| id.to_string()).collect() };
    assert_eq!(counted(&rules, &[], &[0, 1], &ids(&["g-a", "g-c"])), [0, 1]);
    // A rule that could be turned off now but was not counted then stays on.
    assert_eq!(counted(&rules, &[], &[0, 1], &ids(&["g-c"])), [1]);
    // And with it the rule that stops it.
    assert!(counted(&rules, &[], &[0, 1], &ids(&["g-a"])).is_empty());
    assert!(counted(&rules, &[], &[0, 1], &[]).is_empty());
}

// What the fourth review found.

#[test]
fn a_proton_filter_that_may_return_before_it_stops_does_not_stop_for_all_its_mail() {
    let _lang = ScopedLang::new(Lang::En);
    let names = ["A".to_owned(), "B".to_owned()];
    let b = proton(
        "p-b",
        "require \"fileinto\";\nif header :contains \"subject\" \"invoice\" {\n    fileinto \"Trash\";\n}\n",
    );
    for script in [
        // An earlier part returns: the filters after this one still run.
        "require [\"fileinto\", \"include\"];\nif header :contains \"subject\" \"keep\" {\n    return;\n}\nif address :is \"to\" \"boss@x.test\" {\n    fileinto \"Work\";\n    stop;\n}\n",
        // The same from inside the part that stops.
        "require [\"fileinto\", \"include\"];\nif address :is \"to\" \"boss@x.test\" {\n    if header :contains \"subject\" \"keep\" {\n        return;\n    }\n    fileinto \"Work\";\n    stop;\n}\n",
    ] {
        let a = proton("p-a", script);
        let mut stored = vec![];
        let outcome = copy_into(&[a, b.clone()], &names, &mut stored);
        // On the server B files the boss's "keep invoice" mail, which A
        // returns from. B's copy may pass over all the boss's mail, so it
        // does not stand in for B.
        assert!(
            !outcome.whole.contains(&1),
            "{script}: {:?}",
            outcome.whole
        );
    }
}

#[test]
fn a_microsoft_value_that_is_only_spaces_is_left_out() {
    // The server never finds " " in "big deal"; dropped, the exception
    // would be gone and the copy would act where the rule doesn't.
    let mut rule = graph(
        json!({"senderContains": ["shop"]}),
        json!({"markAsRead": true}),
    );
    rule["exceptions"] = json!({"subjectContains": [" ", "sale"]});
    let c = one(rule);
    assert_eq!(c.fit, Fit::Partial);
    assert_eq!(c.rule["enabled"], false);
    assert!(done(&[c], &mail("Shop", "shop@x.test", "big deal")).is_empty());
    // As a condition the copy would find less mail than the rule.
    let c = one(graph(
        json!({"subjectContains": [" ", "sale"], "senderContains": ["shop"]}),
        json!({"markAsRead": true}),
    ));
    assert_eq!(c.fit, Fit::Partial);
    assert_eq!(c.rule["enabled"], false);
    // An address is read the same way.
    let c = one(graph(
        json!({"fromAddresses": [{"emailAddress": {"address": " boss@x.test"}}], "bodyContains": ["x"]}),
        json!({"markAsRead": true}),
    ));
    assert_eq!(c.fit, Fit::Partial);
    assert_eq!(
        c.rule["conditions"],
        json!([{"field": "body", "op": "contains", "value": "x"}])
    );
}

#[test]
fn a_stopping_copy_changed_in_bareed_keeps_the_rules_after_it_on() {
    let _lang = ScopedLang::new(Lang::En);
    let (folders, labels) = (folders(), labels());
    let cx = context(&folders, &labels);
    let a = stopping(
        "g-a",
        json!({"senderContains": ["boss"]}),
        json!({"markAsRead": true, "stopProcessingRules": true}),
    );
    let b = stopping(
        "g-b",
        json!({"subjectContains": ["invoice"]}),
        json!({"delete": true}),
    );
    let all = [a.clone(), b.clone()];
    let mut stored = vec![];
    let mut next = 0;
    let mut save = |_: &Value| -> crate::Result<String> {
        next += 1;
        Ok(format!("id{next:03}"))
    };
    let first = copy_all(&[a], &["A".to_owned()], &all, &cx, &mut stored, &mut save);
    assert_eq!(first.report["copied"], 1);
    assert_eq!(stored[0]["stop"], true);
    // A's copy as it was made stops what A stops: B can be turned off.
    let mut same = stored.clone();
    let second = copy_all(
        &[b.clone()],
        &["B".to_owned()],
        &all,
        &cx,
        &mut same,
        &mut save,
    );
    assert_eq!(second.whole, [0]);
    assert!(second.shadowed.is_empty());
    // The reader has A's copy stop other mail since: B's copy never sees it.
    stored[0]["conditions"] = json!([{"field": "subject", "op": "contains", "value": "invoice"}]);
    let second = copy_all(&[b], &["B".to_owned()], &all, &cx, &mut stored, &mut save);
    assert_eq!(second.report["copied"], 1);
    assert!(second.whole.is_empty(), "{:?}", second.whole);
    assert_eq!(second.shadowed, [0]);
}

#[test]
fn a_copy_that_comes_before_a_stopping_copy_is_not_kept_from_its_mail() {
    let _lang = ScopedLang::new(Lang::En);
    let c = stopping(
        "g-c",
        json!({"bodyContains": ["x"]}),
        json!({"markAsRead": true}),
    );
    let s = stopping(
        "g-s",
        json!({"subjectContains": ["sale"]}),
        json!({"markAsRead": true, "stopProcessingRules": true}),
    );
    let rules = [c, s];
    let names = ["C".to_owned(), "S".to_owned()];
    let mut stored = vec![];
    assert_eq!(copy_into(&rules, &names, &mut stored).whole, [0, 1]);
    // Asked again: C's copy is where it was, before S's.
    let again = copy_into(&rules, &names, &mut stored);
    assert_eq!(again.report["already"], 2);
    assert_eq!(again.whole, [0, 1]);
    assert!(again.shadowed.is_empty());
}

// What the fifth review found.

#[test]
fn a_copy_changed_in_bareed_does_not_stand_in_for_its_server_rule() {
    let _lang = ScopedLang::new(Lang::En);
    let b = stopping(
        "g-b",
        json!({"subjectContains": ["invoice"]}),
        json!({"delete": true}),
    );
    let names = ["B".to_owned()];
    let mut stored = vec![];
    assert_eq!(copy_into(&[b.clone()], &names, &mut stored).whole, [0]);
    let made = stored[0].clone();
    // Asked again with the copy as it was made: it still stands in.
    let again = copy_into(&[b.clone()], &names, &mut stored);
    assert_eq!(again.report["already"], 1);
    assert_eq!(again.whole, [0]);
    assert!(again.edited.is_empty());
    // The reader has it find less mail: B still does the rest on the server.
    stored[0]["conditions"] =
        json!([{"field": "subject", "op": "contains", "value": "invoice 2026"}]);
    let again = copy_into(&[b.clone()], &names, &mut stored);
    assert_eq!(again.report["already"], 1);
    assert!(again.whole.is_empty(), "{:?}", again.whole);
    assert_eq!(again.edited, [0]);
    assert_eq!(stored.len(), 1);
    // Or do something else with it.
    stored[0] = made;
    stored[0]["actions"] = json!([{"type": "flag"}]);
    let again = copy_into(&[b], &names, &mut stored);
    assert!(again.whole.is_empty(), "{:?}", again.whole);
    assert_eq!(again.edited, [0]);
}

#[test]
fn a_copy_made_to_stop_the_others_since_keeps_its_filter_on() {
    let _lang = ScopedLang::new(Lang::En);
    let (folders, labels) = (folders(), labels());
    let cx = context(&folders, &labels);
    // One Proton filter, copied as two Bareed rules.
    let p = proton(
        "p-two",
        "require \"fileinto\";\nif header :contains \"subject\" \"alpha\" {\n    fileinto \"Work\";\n}\nif header :contains \"subject\" \"beta\" {\n    fileinto \"Trash\";\n}\n",
    );
    let names = ["P".to_owned()];
    let mut stored = vec![];
    let first = copy_into(&[p.clone()], &names, &mut stored);
    assert_eq!(first.report["copied"], 2, "{:?}", first.report);
    assert_eq!(first.whole, [0]);
    let copies = plan(&[p.clone()], &names, &[], &cx).remove(0);
    assert!(!shadowed(&stored, &copies, &[]));
    // The reader has the first stop the rules after it: mail with both
    // words never gets to the second, which the filter files on the server.
    stored[0]["stop"] = json!(true);
    assert!(shadowed(&stored, &copies, &[]));
    let again = copy_into(&[p], &names, &mut stored);
    assert_eq!(again.report["already"], 2);
    assert!(again.whole.is_empty(), "{:?}", again.whole);
    assert_eq!(again.edited, [0]);
}
