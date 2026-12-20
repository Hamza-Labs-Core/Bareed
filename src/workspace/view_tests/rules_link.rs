//! Linked copies and versions, as the Rules screen shows and changes them.
use super::super::rules_import::{COPY_ALL, FORM};
use super::super::rules_link::{
    DELETE_COPY, DELETE_OTHER, KEEP, KEEP_COPY, KEEP_FORM, KEEP_UNLINKED, OPEN_COPY, OPEN_SERVER,
    UNLINK, UPDATE, VERSIONS,
};
use super::*;

const SHOP: &str = "Messages from SpeedCubeShop";

fn english() -> crate::i18n::test_support::ScopedLang {
    crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En)
}
fn pick(v: &mut View, id: &str) {
    let i = rule_index(v, id);
    v.w.pick(i, &v.ui).unwrap();
    v.run(Lane::Detail);
}
fn has(v: &View, tool: &str) -> bool {
    v.tools().iter().any(|t| t == tool)
}
/// Copies every server rule of the account, as the reader would.
fn copy_all(v: &mut View) -> Value {
    pick(v, "@rules/a");
    v.command(COPY_ALL).unwrap();
    assert_eq!(v.ui.get_form(), FORM);
    let request =
        v.w.submit("Copy", &v.ui)
            .unwrap()
            .expect("a request to copy the rules");
    let result = crate::jobs::execute(&v.store, "a", request).unwrap();
    v.w.finish_rule_copy("a", Ok(result.clone()), &v.ui);
    v.run(Lane::List);
    result
}
/// A view whose ten server rules were copied to Bareed rules.
fn copied_view() -> View {
    let mut v = rules_layout_view();
    copy_all(&mut v);
    assert_eq!(v.store.rules("a").unwrap().len(), 13);
    v
}
/// The server's rules, as the screen last listed them.
fn server_rules(v: &View) -> Vec<Value> {
    v.w.server.cache.get("a").expect("the rules are listed").1["rules"]
        .as_array()
        .unwrap()
        .clone()
}
/// The server lists `rules`: its job tells the copies, and the screen shows it.
fn listed(v: &mut View, rules: &[Value]) {
    let mut result = json!({"capabilities": {"reorder": true, "singleActive": false}, "rules": rules});
    crate::jobs::link_server_rules(&v.store, "a", &mut result, None).unwrap();
    v.w.server_result("a", Ok(result), &v.ui);
    v.run(Lane::List);
    v.run(Lane::Detail);
}
/// A stored rule with the versions kept beside it, as `history`.
fn with_versions(v: &View, mut rule: Value) -> Value {
    assert!(rule.get("history").is_none(), "versions are not kept in the rule");
    let versions = v.store.rule_versions("a", &val(&rule, "/id")).unwrap();
    if !versions.is_empty() {
        rule["history"] = json!(versions);
    }
    rule
}
/// The Bareed rule named `name`, as it is stored.
fn stored(v: &View, name: &str) -> Value {
    let rule = v
        .store
        .rules("a")
        .unwrap()
        .into_iter()
        .find(|r| val(r, "/name") == name)
        .unwrap_or_else(|| panic!("no Bareed rule {name}"));
    with_versions(v, rule)
}
fn by_id(v: &View, id: &str) -> Option<Value> {
    v.store
        .rules("a")
        .unwrap()
        .into_iter()
        .find(|r| val(r, "/id") == id)
        .map(|rule| with_versions(v, rule))
}
/// Runs a request about a link as the app does, and tells the screen.
fn job(v: &mut View, request: Value) -> std::result::Result<Value, String> {
    let result = crate::jobs::execute(&v.store, "a", request).map_err(|e| e.to_string());
    v.w.finish_rule_link("a", result.clone(), &v.ui);
    v.run(Lane::List);
    v.run(Lane::Detail);
    result
}
/// SpeedCubeShop's rule now files to Family: its copy is flagged and picked.
fn changed_view() -> (View, String, Vec<Value>) {
    let mut v = copied_view();
    let id = val(&stored(&v, SHOP), "/id");
    let mut rules = server_rules(&v);
    rules[1]["actions"] = json!({"moveToFolder": "Family"});
    listed(&mut v, &rules);
    pick(&mut v, &id);
    (v, id, rules)
}
/// Update copy on the rule picked, against the server's `rules`.
fn update(v: &mut View, rules: &[Value]) -> std::result::Result<Value, String> {
    let mut request = v
        .command(UPDATE)
        .unwrap()
        .expect("a request to update the copy");
    assert_eq!(request["op"], "update-rule-copy");
    // There is no server here: the job is handed the rules it would list.
    request["all"] = json!(rules);
    job(v, request)
}

#[test]
fn a_copy_says_what_it_is_linked_to_and_its_server_rule_says_it_was_copied() {
    let _lang = english();
    let mut v = copied_view();
    let id = val(&stored(&v, SHOP), "/id");
    pick(&mut v, &id);
    let body = v.ui.get_body().to_string();
    assert!(body.contains("Linked to the server rule"), "{body}");
    assert!(body.contains("SpeedCubeShop"), "{body}");
    assert!(body.contains("alex@outlook.com"), "{body}");
    assert!(has(&v, OPEN_SERVER) && has(&v, UNLINK), "{:?}", v.tools());
    assert!(!has(&v, UPDATE) && !has(&v, KEEP) && !has(&v, VERSIONS), "{:?}", v.tools());
    // A rule that is no copy has none of it.
    let own = val(&stored(&v, "Flag mail from the school"), "/id");
    pick(&mut v, &own);
    assert_eq!(
        v.tools(),
        ["New", "Edit", "Toggle", "Run rule now", "Run on folder", "Move up", "Move down", "Delete"]
    );
    assert!(!v.ui.get_body().contains("Linked to"));
    // From the copy to its server rule, and back.
    pick(&mut v, &id);
    v.command(OPEN_SERVER).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.w.row_id, "@rules/a/r1");
    let body = v.ui.get_body().to_string();
    assert!(body.contains("Copied to Bareed rules as"), "{body}");
    assert!(has(&v, OPEN_COPY), "{:?}", v.tools());
    v.command(OPEN_COPY).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.w.row_id, id);
}

#[test]
fn a_listing_flags_the_copies_whose_rules_changed_or_are_gone_and_changes_nothing_else() {
    let _lang = english();
    let mut v = copied_view();
    let before = v.store.rules("a").unwrap();
    let mut rules = server_rules(&v);
    // Listed as they were copied: nothing to tell.
    listed(&mut v, &rules);
    assert_eq!(v.store.rules("a").unwrap(), before);
    // One files elsewhere now, and another is deleted.
    rules[1]["actions"] = json!({"moveToFolder": "Family"});
    rules.remove(5);
    listed(&mut v, &rules);
    let changed = stored(&v, SHOP);
    let gone = stored(&v, "Messages from Mersal Foundation");
    assert_eq!(changed["source"]["drift"], "changed");
    assert_eq!(gone["source"]["drift"], "deleted");
    assert!(stored(&v, "Messages from Motorola")["source"].get("drift").is_none());
    // Both still do what they did, and are on as they were.
    for (now, was) in v.store.rules("a").unwrap().iter().zip(&before) {
        for key in ["name", "enabled", "mode", "stop", "conditions", "exceptions", "actions"] {
            assert_eq!(now[key], was[key], "{key} of {}", val(was, "/name"));
        }
    }
    assert_eq!(v.store.rules("a").unwrap().len(), 13);
    // They are listed with the rules that have a problem, and say why.
    let row = |v: &View, rule: &Value| {
        let id = val(rule, "/id");
        v.w.entries.iter().find(|e| e.id == id).cloned().unwrap()
    };
    assert!(row(&v, &changed).rule_problem);
    assert!(row(&v, &changed).subtitle.starts_with("Server rule changed"));
    assert!(row(&v, &gone).rule_problem);
    assert!(row(&v, &gone).subtitle.starts_with("Server rule deleted"));
    assert!(!row(&v, &stored(&v, "Messages from Motorola")).rule_problem);
    // Each offers what can be done about it.
    pick(&mut v, &val(&changed, "/id"));
    assert!(v.ui.get_body().contains("Server rule changed"));
    assert!(has(&v, UPDATE) && has(&v, KEEP) && has(&v, DELETE_COPY), "{:?}", v.tools());
    assert!(!has(&v, KEEP_UNLINKED), "{:?}", v.tools());
    pick(&mut v, &val(&gone, "/id"));
    assert!(v.ui.get_body().contains("Server rule deleted"));
    assert!(has(&v, KEEP_UNLINKED) && has(&v, DELETE_COPY), "{:?}", v.tools());
    assert!(!has(&v, "Delete"), "{:?}", v.tools());
    assert!(!has(&v, UPDATE) && !has(&v, OPEN_SERVER), "{:?}", v.tools());
    // The rule is as it was again: the flag goes.
    rules[1]["actions"] = json!({"moveToFolder": "Shopping"});
    listed(&mut v, &rules);
    assert!(stored(&v, SHOP)["source"].get("drift").is_none());
}

#[test]
fn update_copy_changes_the_copy_in_place_and_keeps_what_it_was() {
    let _lang = english();
    let (mut v, id, rules) = changed_view();
    let before = by_id(&v, &id).unwrap();
    assert!(has(&v, UPDATE), "{:?}", v.tools());
    update(&mut v, &rules).unwrap();
    assert_eq!(
        v.ui.get_status(),
        "Updated the copy. The version before is under Versions."
    );
    assert_eq!(v.store.rules("a").unwrap().len(), 13, "no second copy is made");
    let now = by_id(&v, &id).expect("the copy keeps its ID");
    assert_eq!(now["name"], SHOP);
    assert_eq!(now["actions"], json!([{"type": "move", "value": "Family"}]));
    assert_eq!(now["enabled"], true);
    assert_eq!(now["source"]["serverId"], "r1");
    assert_ne!(now["source"]["fingerprint"], before["source"]["fingerprint"]);
    assert!(now["source"].get("drift").is_none());
    // The rule before it stops the rules after it on the server: the
    // updated copy still passes over that rule's mail.
    assert_eq!(now["exceptions"], before["exceptions"]);
    assert!(now["exceptions"].as_array().is_some_and(|e| !e.is_empty()));
    // What the copy was is its first version.
    let kept = now["history"].as_array().expect("a version is kept");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["n"], 1);
    assert_eq!(kept[0]["by"], "copy");
    assert_eq!(kept[0]["rule"]["actions"], before["actions"]);
    assert_eq!(now["made"]["by"], "server");
    assert!(has(&v, VERSIONS) && !has(&v, UPDATE), "{:?}", v.tools());
    assert!(v.ui.get_body().contains("1 earlier version is kept."));
    // Nothing more to update.
    let again = crate::jobs::execute(
        &v.store,
        "a",
        json!({"op": "update-rule-copy", "id": id, "name": SHOP, "all": rules}),
    );
    assert_eq!(
        again.unwrap_err().to_string(),
        "This copy is already as the server rule is now."
    );
}

#[test]
fn an_updated_copy_is_turned_off_when_it_leaves_something_out_and_never_turned_on() {
    let _lang = english();
    let mut v = copied_view();
    let motorola = val(&stored(&v, "Messages from Motorola"), "/id");
    let kickstarter = val(&stored(&v, "Messages from Kickstarter"), "/id");
    assert_eq!(by_id(&v, &motorola).unwrap()["enabled"], true);
    assert_eq!(by_id(&v, &kickstarter).unwrap()["enabled"], false);
    let mut rules = server_rules(&v);
    // Motorola's rule now files elsewhere and marks mail important, which
    // Bareed rules can't.
    rules[3]["actions"] = json!({"moveToFolder": "Family", "markImportance": "high"});
    // Kickstarter's rule was turned on, and files elsewhere.
    rules[4]["isEnabled"] = json!(true);
    rules[4]["actions"] = json!({"moveToFolder": "Family"});
    listed(&mut v, &rules);
    pick(&mut v, &motorola);
    update(&mut v, &rules).unwrap();
    assert!(v.ui.get_status().contains("so it was turned off"), "{}", v.ui.get_status());
    let now = by_id(&v, &motorola).unwrap();
    assert_eq!(now["enabled"], false);
    assert_eq!(now["source"]["gaps"].as_array().map(Vec::len), Some(1));
    assert_eq!(now["history"][0]["rule"]["enabled"], true);
    let row = v.w.entries.iter().find(|e| e.id == motorola).unwrap();
    assert!(row.rule_problem, "it is listed with the rules to look at");
    assert!(v.ui.get_body().contains("Left out:"));
    // The copy the reader had off stays off, though the server rule is on.
    pick(&mut v, &kickstarter);
    update(&mut v, &rules).unwrap();
    let now = by_id(&v, &kickstarter).unwrap();
    assert_eq!(now["actions"], json!([{"type": "move", "value": "Family"}]));
    assert_eq!(now["enabled"], false);
    // A rule that is gone can't be updated to.
    rules.remove(1);
    let gone = crate::jobs::execute(
        &v.store,
        "a",
        json!({"op": "update-rule-copy", "id": val(&stored(&v, SHOP), "/id"), "name": SHOP, "all": rules}),
    );
    assert_eq!(
        gone.unwrap_err().to_string(),
        "The server rule is no longer on the server."
    );
    assert_eq!(stored(&v, SHOP)["source"]["drift"], "deleted");
}

#[test]
fn keep_this_version_holds_until_the_server_rule_changes_again() {
    let _lang = english();
    let (mut v, id, mut rules) = changed_view();
    let before = by_id(&v, &id).unwrap();
    let request = v.command(KEEP).unwrap().expect("a request to keep it");
    assert_eq!(request["op"], "rule-link");
    assert_eq!(request["action"], "keep");
    job(&mut v, request).unwrap();
    assert_eq!(v.ui.get_status(), "Kept your copy as it is.");
    let now = by_id(&v, &id).unwrap();
    assert!(now["source"].get("drift").is_none());
    assert_eq!(now["actions"], before["actions"]);
    assert_eq!(now["source"]["fingerprint"], before["source"]["fingerprint"]);
    assert!(now.get("history").is_none(), "keeping it is no new version");
    assert!(!has(&v, UPDATE) && has(&v, OPEN_SERVER), "{:?}", v.tools());
    // Listed again the same: still kept.
    listed(&mut v, &rules);
    assert!(by_id(&v, &id).unwrap()["source"].get("drift").is_none());
    // The rule changes once more: told again.
    rules[1]["actions"] = json!({"moveToFolder": "Travel"});
    listed(&mut v, &rules);
    assert_eq!(by_id(&v, &id).unwrap()["source"]["drift"], "changed");
}

#[test]
fn an_unlinked_copy_stays_and_is_never_flagged_again() {
    let _lang = english();
    let mut v = copied_view();
    let id = val(&stored(&v, SHOP), "/id");
    let before = by_id(&v, &id).unwrap();
    pick(&mut v, &id);
    let request = v.command(UNLINK).unwrap().expect("a request to unlink");
    assert_eq!(request["action"], "unlink");
    job(&mut v, request).unwrap();
    assert_eq!(v.ui.get_status(), "Unlinked. The rule stays in Bareed rules.");
    let now = by_id(&v, &id).expect("the rule stays");
    assert_eq!(now["source"]["unlinked"], true);
    assert!(now["source"].get("serverId").is_none());
    assert_eq!(now["actions"], before["actions"]);
    assert_eq!(now["enabled"], before["enabled"]);
    assert!(!has(&v, OPEN_SERVER) && !has(&v, UNLINK), "{:?}", v.tools());
    assert!(!v.ui.get_body().contains("Linked to"));
    // Its server rule changes, and another's is deleted.
    let mut rules = server_rules(&v);
    rules[1]["actions"] = json!({"moveToFolder": "Family"});
    rules.remove(5);
    listed(&mut v, &rules);
    assert!(by_id(&v, &id).unwrap()["source"].get("drift").is_none());
    // The server rule no longer says it has a copy.
    pick(&mut v, "@rules/a/r1");
    assert!(!has(&v, OPEN_COPY), "{:?}", v.tools());
    // The copy of the deleted rule is kept as a rule of its own.
    let gone = val(&stored(&v, "Messages from Mersal Foundation"), "/id");
    pick(&mut v, &gone);
    let request = v
        .command(KEEP_UNLINKED)
        .unwrap()
        .expect("a request to keep it unlinked");
    assert_eq!(request["action"], "unlink");
    job(&mut v, request).unwrap();
    let now = by_id(&v, &gone).expect("the rule stays");
    assert_eq!(now["source"]["unlinked"], true);
    assert!(now["source"].get("drift").is_none());
    let row = v.w.entries.iter().find(|e| e.id == gone).unwrap();
    assert!(!row.rule_problem);
    assert_eq!(v.store.rules("a").unwrap().len(), 13);
}

#[test]
fn versions_are_listed_viewed_and_restored() {
    let _lang = english();
    let (mut v, id, rules) = changed_view();
    update(&mut v, &rules).unwrap();
    pick(&mut v, &id);
    v.command(VERSIONS).unwrap();
    assert_eq!(v.ui.get_form(), VERSIONS);
    assert!(v.ui.get_form_title().starts_with("Versions of"), "{}", v.ui.get_form_title());
    assert_eq!(
        v.ui.get_form_actions()
            .iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>(),
        ["Cancel", "Restore", "View"]
    );
    // The version before the update: the copy as it was made.
    let shown = v.ui.get_form_message().to_string();
    assert!(shown.contains("Copied from the server rule"), "{shown}");
    assert!(shown.contains("Shopping"), "{shown}");
    assert_eq!(v.w.submit("View", &v.ui).unwrap(), None);
    assert_eq!(v.ui.get_form(), VERSIONS, "viewing leaves the list open");
    assert!(v.ui.get_form_message().contains("Shopping"));
    let request =
        v.w.submit("Restore", &v.ui)
            .unwrap()
            .expect("a request to restore the version");
    assert_eq!(request["op"], "rule-link");
    assert_eq!(request["action"], "restore");
    assert_eq!(request["version"], 1);
    assert_eq!(request["id"], id.as_str());
    assert_eq!(v.ui.get_form(), "");
    job(&mut v, request).unwrap();
    assert_eq!(
        v.ui.get_status(),
        "Restored the version. The rule as it was is kept under Versions."
    );
    let now = by_id(&v, &id).unwrap();
    assert_eq!(now["actions"], json!([{"type": "move", "value": "Shopping"}]));
    assert_eq!(now["enabled"], true);
    assert_eq!(now["source"]["serverId"], "r1");
    // Restoring is one more version; the updated copy is not lost.
    let kept = now["history"].as_array().unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!(kept[1]["by"], "server");
    assert_eq!(kept[1]["rule"]["actions"], json!([{"type": "move", "value": "Family"}]));
    assert_eq!(now["made"]["by"], "restore");
    // A version that is not kept is refused.
    let missing = crate::jobs::execute(
        &v.store,
        "a",
        json!({"op": "rule-link", "action": "restore", "id": id, "version": 40}),
    );
    assert_eq!(missing.unwrap_err().to_string(), "That version is no longer kept.");
}

#[test]
fn a_change_made_in_bareed_is_a_version_and_a_switch_is_not() {
    let _lang = english();
    let v = copied_view();
    let run = |request: Value| crate::jobs::execute(&v.store, "a", request).unwrap();
    let rule = stored(&v, "Flag mail from the school");
    let id = val(&rule, "/id");
    assert_eq!(rule["made"]["by"], "new");
    assert!(rule.get("history").is_none());
    // Renamed in its form, which claims versions of its own.
    let mut edit = rule.clone();
    edit["name"] = json!("School");
    edit["history"] = json!([{"n": 7, "rule": {"name": "Forged"}}]);
    run(json!({"op": "rule", "body": edit}));
    let now = by_id(&v, &id).unwrap();
    assert_eq!(now["name"], "School");
    assert_eq!(now["history"].as_array().map(Vec::len), Some(1));
    assert_eq!(now["history"][0]["n"], 1);
    assert_eq!(now["history"][0]["by"], "new");
    assert_eq!(now["history"][0]["rule"]["name"], "Flag mail from the school");
    assert_eq!(now["made"]["by"], "edit");
    // Turned on, then off again by its row: no version either time.
    let mut on = now.clone();
    on["enabled"] = json!(true);
    run(json!({"op": "rule", "body": on}));
    run(json!({"op": "toggle-rule", "id": id}));
    let now = by_id(&v, &id).unwrap();
    assert_eq!(now["enabled"], false);
    assert_eq!(now["history"].as_array().map(Vec::len), Some(1));
    // A linked copy changed in Bareed keeps its link, whatever its form
    // sends back, and what it was.
    let copy = stored(&v, SHOP);
    let copy_id = val(&copy, "/id");
    let mut edit = copy.clone();
    edit["name"] = json!("Cubes");
    edit.as_object_mut().unwrap().remove("source");
    run(json!({"op": "rule", "body": edit}));
    let now = by_id(&v, &copy_id).unwrap();
    assert_eq!(now["source"]["serverId"], "r1");
    assert_eq!(now["history"][0]["by"], "copy");
    assert_eq!(now["history"][0]["rule"]["name"], SHOP);
    // A duplicate of a copy is a rule of its own, with no past.
    run(json!({"op": "rules-batch", "action": "duplicate", "ids": [copy_id]}));
    let twin = stored(&v, "Cubes (Copy)");
    assert!(twin["source"].get("serverId").is_none());
    assert!(twin.get("history").is_none());
    // Fifty versions at most.
    let mut last = by_id(&v, &id).unwrap();
    for i in 0..55 {
        last["name"] = json!(format!("School {i}"));
        run(json!({"op": "rule", "body": last.clone()}));
    }
    let now = by_id(&v, &id).unwrap();
    assert_eq!(now["history"].as_array().map(Vec::len), Some(50));
    assert_eq!(now["history"][49]["rule"]["name"], "School 53");
}

#[test]
fn one_of_two_copies_of_a_server_rule_is_kept() {
    let _lang = english();
    let mut v = copied_view();
    let earlier = stored(&v, SHOP);
    let mut rules = server_rules(&v);
    rules[1]["actions"] = json!({"moveToFolder": "Family"});
    // 0.6.49 left the earlier copy and made another beside it, turned off.
    let print = crate::server_rules::linked::listed(&rules)[1].1[0].clone();
    let mut updated = earlier.clone();
    updated.as_object_mut().unwrap().remove("id");
    updated["name"] = json!("Messages from SpeedCubeShop (updated)");
    updated["enabled"] = json!(false);
    updated["actions"] = json!([{"type": "move", "value": "Family"}]);
    updated["source"]["fingerprint"] = json!(print);
    updated["source"]["gaps"] = json!([{"t": "earlier", "key": "", "label": "", "value": ""}]);
    let new_id = v.store.save_item("a", "Rules", updated).unwrap();
    assert_eq!(v.store.rules("a").unwrap().len(), 14);
    // Both keep working as they did, and both say there are two.
    listed(&mut v, &rules);
    assert_eq!(stored(&v, SHOP)["source"]["drift"], "duplicate");
    assert_eq!(by_id(&v, &new_id).unwrap()["source"]["drift"], "duplicate");
    // Each names the other: the one rule that goes when it is kept.
    assert_eq!(stored(&v, SHOP)["source"]["twin"], new_id.as_str());
    assert_eq!(
        by_id(&v, &new_id).unwrap()["source"]["twin"],
        val(&earlier, "/id").as_str()
    );
    assert_eq!(stored(&v, SHOP)["enabled"], true);
    let row = v.w.entries.iter().find(|e| e.id == new_id).unwrap();
    assert!(row.rule_problem);
    assert!(row.subtitle.starts_with("Two copies of this server rule"));
    // The updated one is kept, after asking: the earlier one is deleted.
    pick(&mut v, &new_id);
    assert!(has(&v, KEEP_COPY), "{:?}", v.tools());
    assert_eq!(v.command(KEEP_COPY).unwrap(), None);
    assert_eq!(v.ui.get_form(), KEEP_FORM);
    let asked = v.ui.get_form_message().to_string();
    assert!(asked.starts_with("The other copy, "), "{asked}");
    assert!(asked.contains(SHOP), "{asked}");
    assert!(asked.ends_with("will be deleted. This can't be undone."), "{asked}");
    assert_eq!(v.store.rules("a").unwrap().len(), 14, "nothing is deleted before the answer");
    let request =
        v.w.submit(DELETE_OTHER, &v.ui)
            .unwrap()
            .expect("a request to keep this copy");
    assert_eq!(request["action"], "keep-copy");
    job(&mut v, request).unwrap();
    assert_eq!(v.ui.get_status(), "Kept this copy and deleted its duplicate.");
    assert_eq!(v.store.rules("a").unwrap().len(), 13);
    assert!(by_id(&v, &val(&earlier, "/id")).is_none());
    let kept = by_id(&v, &new_id).unwrap();
    assert!(kept["source"].get("drift").is_none());
    assert!(kept["source"].get("gaps").is_none());
    assert_eq!(kept["enabled"], false, "keeping it does not turn it on");
    assert_eq!(kept["source"]["serverId"], "r1");
    // Listed again: one copy, as its rule is.
    listed(&mut v, &rules);
    assert!(by_id(&v, &new_id).unwrap()["source"].get("drift").is_none());
}

#[test]
fn copying_a_changed_rule_again_updates_its_copy_and_an_unchanged_one_is_already_copied() {
    let _lang = english();
    let (mut v, id, _) = changed_view();
    pick(&mut v, "@rules/a");
    v.command(COPY_ALL).unwrap();
    let asked = v.ui.get_form_message().to_string();
    assert!(
        asked.contains("1 rule changed on the server since it was copied. Its copy will be updated"),
        "{asked}"
    );
    let request = v.w.submit("Copy", &v.ui).unwrap().unwrap();
    let result = crate::jobs::execute(&v.store, "a", request).unwrap();
    v.w.finish_rule_copy("a", Ok(result.clone()), &v.ui);
    v.run(Lane::List);
    assert_eq!(result["import"]["updated"], 1);
    assert_eq!(result["import"]["copied"], 0);
    assert_eq!(result["import"]["partial"], 0);
    assert_eq!(result["import"]["already"], 9);
    assert_eq!(v.ui.get_status(), "Updated 1 copy. 9 were already copied.");
    let names: Vec<String> = v
        .store
        .rules("a")
        .unwrap()
        .iter()
        .map(|r| val(r, "/name"))
        .collect();
    assert_eq!(names.len(), 13, "{names:?}");
    assert!(names.iter().all(|n| !n.contains("(updated)")), "{names:?}");
    let now = by_id(&v, &id).unwrap();
    assert_eq!(now["actions"], json!([{"type": "move", "value": "Family"}]));
    assert_eq!(now["history"].as_array().map(Vec::len), Some(1));
    assert_eq!(now["made"]["by"], "server");
    assert!(now["source"].get("drift").is_none());
}

#[test]
fn rules_turned_off_while_copying_are_not_told_as_a_change() {
    let _lang = english();
    let v = copied_view();
    let linked: Vec<String> = v
        .store
        .rules("a")
        .unwrap()
        .iter()
        .filter(|r| crate::server_rules::linked::linked(r))
        .map(|r| val(r, "/id"))
        .collect();
    assert_eq!(linked.len(), 10);
    // The first rule stops the rules after it. Turned off on the server,
    // it no longer keeps its mail from them there.
    let mut rules = server_rules(&v);
    rules[0]["isEnabled"] = json!(false);
    // Turned off by the copy itself, with the copies as their rules were:
    // nothing is told, and the copies are kept as they are.
    let mut result = json!({"rules": rules});
    crate::jobs::link_server_rules(&v.store, "a", &mut result, Some(linked.as_slice())).unwrap();
    assert_eq!(result["copies"].as_array().map(Vec::len), Some(10));
    assert!(v
        .store
        .rules("a")
        .unwrap()
        .iter()
        .all(|r| r["source"].get("drift").is_none()));
    assert!(stored(&v, SHOP)["source"]["kept"].is_string());
    let mut result = json!({"rules": rules});
    crate::jobs::link_server_rules(&v.store, "a", &mut result, None).unwrap();
    assert!(stored(&v, SHOP)["source"].get("drift").is_none());
    // Turned off by someone else, it is a change like any other.
    let other = copied_view();
    let mut result = json!({"rules": rules});
    crate::jobs::link_server_rules(&other.store, "a", &mut result, None).unwrap();
    assert_eq!(stored(&other, SHOP)["source"]["drift"], "changed");
    assert!(stored(&other, "Messages from FedEx Case Reply")["source"]
        .get("drift")
        .is_none());
}

#[test]
fn a_flagged_copy_is_told_in_arabic() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    let (mut v, id, _) = changed_view();
    assert!(crate::i18n::is_rtl());
    let row = v.w.entries.iter().find(|e| e.id == id).unwrap();
    assert!(row.subtitle.starts_with("تغيّرت قاعدة الخادم"));
    let body = v.ui.get_body().to_string();
    assert!(body.contains("مرتبطة بقاعدة الخادم"), "{body}");
    assert!(body.contains("تغيّرت قاعدة الخادم"), "{body}");
    let request = v.command(KEEP).unwrap().unwrap();
    job(&mut v, request).unwrap();
    assert_eq!(v.ui.get_status(), "أُبقيت نسختك كما هي.");
}

/// A Bareed rule that says it is a copy of part `print` of server rule `server`.
fn copy_of(v: &View, name: &str, server: &str, print: &str, updated: bool) -> String {
    let mut rule = json!({
        "name": name, "enabled": !updated, "mode": "all", "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": name}],
        "exceptions": [], "actions": [{"type": "flag"}],
        "source": {"account": "a", "serverId": server, "fingerprint": print},
    });
    if updated {
        rule["source"]["gaps"] = json!([{"t": "earlier", "key": "", "label": "", "value": ""}]);
    }
    v.store.save_item("a", "Rules", rule).unwrap()
}

#[test]
fn keeping_one_copy_of_a_script_block_deletes_only_the_copy_it_was_paired_with() {
    use crate::server_rules::linked::listed as parts;
    use crate::server_rules::to_local::tests::{sieve, TWO_BLOCKS};
    let _lang = english();
    let mut v = rules_layout_view();
    // A script of two blocks was copied, both blocks changed, and 0.6.49
    // copied each again beside the copy made before.
    let was = parts(&[sieve(TWO_BLOCKS)]);
    let script = sieve(
        &TWO_BLOCKS
            .replace("invoice", "bill")
            .replace("boss@x.test", "chief@x.test"),
    );
    let now = parts(std::slice::from_ref(&script));
    let server = now[0].0.clone();
    assert_eq!((was[0].1.len(), now[0].1.len()), (2, 2));
    let old: Vec<String> = ["A", "B"]
        .iter()
        .zip(&was[0].1)
        .map(|(name, print)| copy_of(&v, name, &server, print, false))
        .collect();
    let new: Vec<String> = ["A (updated)", "B (updated)"]
        .iter()
        .zip(&now[0].1)
        .map(|(name, print)| copy_of(&v, name, &server, print, true))
        .collect();
    assert_eq!(v.store.rules("a").unwrap().len(), 7);
    let list = |v: &View| {
        let mut result = json!({"rules": [script.clone()]});
        crate::jobs::link_server_rules(&v.store, "a", &mut result, None).unwrap();
    };
    list(&v);
    // All four say there are two, and each names one other: an earlier
    // copy and a copy made beside it, never two of a kind.
    let twin = |v: &View, id: &str| val(&by_id(v, id).unwrap(), "/source/twin");
    for id in old.iter().chain(&new) {
        assert_eq!(by_id(&v, id).unwrap()["source"]["drift"], "duplicate");
        assert_eq!(twin(&v, &twin(&v, id)), *id, "the pairing is mutual");
        assert_eq!(old.contains(id), new.contains(&twin(&v, id)));
    }
    assert_ne!(twin(&v, &new[0]), twin(&v, &new[1]));
    // One of the new copies is kept: its one earlier copy goes, and the
    // other block's two copies stay as they are.
    let gone = twin(&v, &new[0]);
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    pick(&mut v, &new[0]);
    assert_eq!(v.command(KEEP_COPY).unwrap(), None);
    let request = v.w.submit(DELETE_OTHER, &v.ui).unwrap().unwrap();
    job(&mut v, request).unwrap();
    assert_eq!(v.store.rules("a").unwrap().len(), 6);
    assert!(by_id(&v, &gone).is_none());
    assert!(by_id(&v, &new[0]).unwrap()["source"].get("drift").is_none());
    assert_eq!(by_id(&v, &new[0]).unwrap()["name"], "A", "it is the one copy now");
    let other = twin(&v, &new[1]);
    assert!(by_id(&v, &other).is_some() && by_id(&v, &new[1]).is_some());
    // Listed again, the other block still has its two copies to choose from.
    list(&v);
    assert!(by_id(&v, &new[0]).unwrap()["source"].get("drift").is_none());
    assert_eq!(by_id(&v, &new[1]).unwrap()["source"]["drift"], "duplicate");
    assert_eq!(twin(&v, &other), new[1]);
    // A copy that is no longer one of two is not asked to delete anything.
    let again = crate::jobs::execute(
        &v.store,
        "a",
        json!({"op": "rule-link", "action": "keep-copy", "id": new[0]}),
    );
    assert_eq!(
        again.unwrap_err().to_string(),
        "This rule is no longer one of two copies."
    );
    assert_eq!(v.store.rules("a").unwrap().len(), 6);
}

#[test]
fn an_update_uses_the_copy_as_it_is_when_the_server_answers() {
    let _lang = english();
    let (mut v, id, rules) = changed_view();
    assert_eq!(by_id(&v, &id).unwrap()["enabled"], true);
    // While the server is asked for its rules, the reader turns the copy
    // off and gives it a name of their own.
    let picked = id.clone();
    crate::jobs::WHILE_LISTING.with(|c| {
        *c.borrow_mut() = Some(Box::new(move |s: &crate::store::Store| {
            let mut rule = s.record("a", "Rules", &picked).unwrap();
            rule["id"] = json!(picked);
            rule["enabled"] = json!(false);
            rule["name"] = json!("Cubes");
            s.save_item("a", "Rules", rule).unwrap();
        }));
    });
    update(&mut v, &rules).unwrap();
    let now = by_id(&v, &id).unwrap();
    assert_eq!(now["actions"], json!([{"type": "move", "value": "Family"}]));
    assert_eq!(now["enabled"], false, "the update does not turn it back on");
    assert_eq!(now["name"], "Cubes", "the reader's own name stays");
    // The version kept is the copy as it was just before the update.
    let kept = now["history"].as_array().expect("a version is kept");
    assert_eq!(kept.len(), 1);
    assert_eq!(kept[0]["rule"]["name"], "Cubes");
    assert_eq!(kept[0]["rule"]["enabled"], false);
}

#[test]
fn a_rule_that_changed_only_in_what_its_copy_leaves_out_is_followed_without_a_word() {
    let _lang = english();
    let mut v = copied_view();
    let before = stored(&v, SHOP);
    let invoices = stored(&v, "Invoices and receipts");
    let mut rules = server_rules(&v);
    // SpeedCubeShop's rule now forwards as attachment too, which only the server does;
    // the invoices rule marks its mail another way, which was left out.
    rules[1]["actions"]["forwardAsAttachmentTo"] = json!([{"emailAddress": {"address": "boss@x.test"}}]);
    rules[7]["actions"]["markImportance"] = json!("low");
    listed(&mut v, &rules);
    let now = stored(&v, SHOP);
    assert!(now["source"].get("drift").is_none(), "{}", now["source"]);
    assert_ne!(now["source"]["fingerprint"], before["source"]["fingerprint"]);
    assert_eq!(now["source"]["gaps"].as_array().map(Vec::len), Some(1));
    for key in ["name", "enabled", "mode", "stop", "conditions", "exceptions", "actions"] {
        assert_eq!(now[key], before[key], "{key}");
    }
    assert!(now.get("history").is_none(), "nothing it does changed");
    let now = stored(&v, "Invoices and receipts");
    assert!(now["source"].get("drift").is_none(), "{}", now["source"]);
    assert_ne!(now["source"]["fingerprint"], invoices["source"]["fingerprint"]);
    assert_eq!(now["actions"], invoices["actions"]);
    let row = v.w.entries.iter().find(|e| e.id == val(&before, "/id")).unwrap();
    assert!(!row.rule_problem);
    // Listed again the same: nothing more is written.
    let settled = v.store.rules("a").unwrap();
    listed(&mut v, &rules);
    assert_eq!(v.store.rules("a").unwrap(), settled);
}

#[test]
fn a_copy_kept_as_it_is_is_left_alone_when_the_rules_are_copied_again() {
    let _lang = english();
    let (mut v, id, _) = changed_view();
    let before = by_id(&v, &id).unwrap();
    let request = v.command(KEEP).unwrap().unwrap();
    job(&mut v, request).unwrap();
    let result = copy_all(&mut v);
    assert_eq!(result["import"]["updated"], 0, "{}", result["import"]);
    assert_eq!(result["import"]["copied"], 0);
    assert_eq!(result["import"]["already"], 10);
    assert_eq!(v.store.rules("a").unwrap().len(), 13);
    let now = by_id(&v, &id).unwrap();
    assert_eq!(now["actions"], before["actions"]);
    assert!(now.get("history").is_none());
    assert!(now["source"].get("drift").is_none());
}

#[test]
fn deleting_a_rule_takes_its_versions_with_it_and_a_server_rule_forgets_its_copy() {
    let _lang = english();
    let (mut v, id, rules) = changed_view();
    update(&mut v, &rules).unwrap();
    assert_eq!(v.store.rule_versions("a", &id).unwrap().len(), 1);
    // The versions are beside the rule, not in what the rules run from.
    assert!(v.store.rules("a").unwrap().iter().all(|r| r.get("history").is_none()));
    // Unlinked: the server rule no longer offers to open a copy, though
    // its list was not read again.
    pick(&mut v, &id);
    let request = v.command(UNLINK).unwrap().unwrap();
    job(&mut v, request).unwrap();
    pick(&mut v, "@rules/a/r1");
    assert!(!has(&v, OPEN_COPY), "{:?}", v.tools());
    crate::jobs::execute(&v.store, "a", json!({"op": "remove-rule", "id": id})).unwrap();
    assert!(v.store.rule_versions("a", &id).unwrap().is_empty());
}

#[test]
fn keeping_a_copy_deletes_only_the_copy_that_was_shown_and_only_if_it_is_still_there() {
    let _lang = english();
    let mut v = copied_view();
    // Three copies of SpeedCubeShop's rule.
    let first = stored(&v, SHOP);
    let mut ids = vec![val(&first, "/id")];
    for name in ["Second copy", "Third copy"] {
        let mut again = first.clone();
        again.as_object_mut().unwrap().remove("id");
        again["name"] = json!(name);
        ids.push(v.store.save_item("a", "Rules", again).unwrap());
    }
    let mut result = json!({"rules": server_rules(&v)});
    crate::jobs::link_server_rules(&v.store, "a", &mut result, None).unwrap();
    let twin = |id: &str| val(&by_id(&v, id).unwrap(), "/source/twin");
    // Two of them name the same one: the copy each would delete.
    let named: Vec<String> = ids.iter().map(|id| twin(id)).collect();
    let shared = ids
        .iter()
        .find(|id| named.iter().filter(|n| n == id).count() == 2)
        .expect("two copies name one")
        .clone();
    let extra: Vec<String> = ids.iter().filter(|id| **id != shared).cloned().collect();
    let keep = |id: &str, twin: &str| {
        crate::jobs::execute(
            &v.store,
            "a",
            json!({"op": "rule-link", "action": "keep-copy", "id": id, "twin": twin}),
        )
        .map_err(|e| e.to_string())
    };
    // Asked to delete another rule than the one this copy is paired with:
    // nothing goes.
    assert_eq!(
        keep(&extra[1], &extra[0]).unwrap_err(),
        "The other copy is no longer the one shown. Check the rules and choose again."
    );
    assert_eq!(v.store.rules("a").unwrap().len(), 15);
    // One is kept: the copy it named goes.
    keep(&extra[0], &shared).unwrap();
    assert_eq!(v.store.rules("a").unwrap().len(), 14);
    assert!(by_id(&v, &shared).is_none());
    // The other named the same copy, which is gone: nothing is deleted,
    // and it is not said to be the one copy left.
    // The screen says so and reads the server's rules again, so the copy
    // is told how it stands now.
    let before = by_id(&v, &extra[1]).unwrap();
    v.w.take_pending_server_rule_loads();
    let answer = job(
        &mut v,
        json!({"op": "rule-link", "action": "keep-copy", "id": extra[1], "twin": shared}),
    );
    assert_eq!(answer.unwrap_err(), super::super::rules_link::OTHER_COPY_GONE);
    assert_eq!(v.ui.get_status(), super::super::rules_link::OTHER_COPY_GONE);
    let loads = v.w.take_pending_server_rule_loads();
    assert!(loads.iter().any(|load| load["account"] == "a"), "{loads:?}");
    assert_eq!(v.store.rules("a").unwrap().len(), 14);
    assert_eq!(by_id(&v, &extra[1]).unwrap(), before);
    assert_eq!(before["source"]["drift"], "duplicate");
}

#[test]
fn a_copy_changed_between_the_read_and_the_write_of_a_listing_keeps_the_change() {
    let _lang = english();
    let mut v = copied_view();
    let id = val(&stored(&v, SHOP), "/id");
    let mut rules = server_rules(&v);
    rules[1]["actions"] = json!({"moveToFolder": "Family"});
    // The listing has read the rules and found this copy behind. Just as
    // it goes to write that, the reader's own save of the copy lands:
    // renamed and turned off.
    let picked = id.clone();
    crate::store::BEFORE_RULE_CHANGE.with(|c| {
        *c.borrow_mut() = Some(Box::new(move |s: &crate::store::Store| {
            let mut rule = s.record("a", "Rules", &picked).unwrap();
            rule["id"] = json!(picked);
            rule["enabled"] = json!(false);
            rule["name"] = json!("Cubes");
            s.save_item("a", "Rules", rule).unwrap();
        }));
    });
    listed(&mut v, &rules);
    assert!(
        crate::store::BEFORE_RULE_CHANGE.with(|c| c.borrow().is_none()),
        "the save landed between the read and the write"
    );
    let now = by_id(&v, &id).unwrap();
    assert_eq!(now["name"], "Cubes", "the change made meanwhile stays");
    assert_eq!(now["enabled"], false);
    assert_eq!(now["source"]["drift"], "changed");
    assert!(now.get("history").is_none(), "being told is not a version");
}

#[test]
fn an_update_that_finds_the_copy_already_doing_the_same_says_so() {
    let _lang = english();
    let mut v = copied_view();
    let before = stored(&v, SHOP);
    let id = val(&before, "/id");
    let original = server_rules(&v);
    let mut rules = original.clone();
    rules[1]["actions"] = json!({"moveToFolder": "Family"});
    listed(&mut v, &rules);
    pick(&mut v, &id);
    // By the time Update copy asks the server, the rule does what the copy
    // does again, and forwards as attachment too, which only the server does.
    let mut later = original.clone();
    later[1]["actions"]["forwardAsAttachmentTo"] = json!([{"emailAddress": {"address": "boss@x.test"}}]);
    let result = update(&mut v, &later).unwrap();
    assert_eq!(
        result["note"],
        "The copy already does what the server rule does now. It was brought up to date."
    );
    let now = by_id(&v, &id).unwrap();
    assert!(now["source"].get("drift").is_none(), "{}", now["source"]);
    assert_ne!(now["source"]["fingerprint"], before["source"]["fingerprint"]);
    assert_eq!(now["actions"], before["actions"]);
    assert_eq!(now["enabled"], before["enabled"]);
    assert!(now.get("history").is_none(), "nothing it does changed");
}

#[test]
fn keeping_a_copy_never_deletes_the_only_copy_of_another_block() {
    use crate::server_rules::linked::listed as parts;
    use crate::server_rules::to_local::tests::{sieve, TWO_BLOCKS};
    let _lang = english();
    let v = rules_layout_view();
    // The second block changed and 0.6.49 copied it again beside its copy;
    // then the whole script changed.
    let was = parts(&[sieve(TWO_BLOCKS)]);
    let second = TWO_BLOCKS.replace("boss@x.test", "chief@x.test");
    let mid = parts(&[sieve(&second)]);
    let script = sieve(
        &second
            .replace("invoice", "bill")
            .replace("chief@x.test", "head@x.test"),
    );
    let server = was[0].0.clone();
    let first = copy_of(&v, "A", &server, &was[0].1[0], false);
    let _old = copy_of(&v, "B", &server, &was[0].1[1], false);
    let new = copy_of(&v, "B (updated)", &server, &mid[0].1[1], true);
    assert_eq!(v.store.rules("a").unwrap().len(), 6);
    let mut result = json!({"rules": [script]});
    crate::jobs::link_server_rules(&v.store, "a", &mut result, None).unwrap();
    // The first block's only copy is not the other copy of the one made
    // beside the second block's, though they share the script's ID.
    let source = |id: &str| by_id(&v, id).unwrap()["source"].clone();
    assert_ne!(source(&first)["twin"], new.as_str());
    assert_ne!(source(&new)["twin"], first.as_str());
    let keep = |twin: &str| {
        crate::jobs::execute(
            &v.store,
            "a",
            json!({"op": "rule-link", "action": "keep-copy", "id": new, "twin": twin}),
        )
        .map_err(|e| e.to_string())
    };
    assert!(keep(&first).is_err());
    assert!(by_id(&v, &first).is_some());
    // Even with the copy saying the first block's copy is its other copy,
    // the job sees for itself that it is not, and deletes nothing.
    let mut wrong = by_id(&v, &new).unwrap();
    wrong["source"]["drift"] = json!("duplicate");
    wrong["source"]["twin"] = json!(first);
    v.store.save_item("a", "Rules", wrong).unwrap();
    assert_eq!(
        keep(&first).unwrap_err(),
        "The other copy is no longer the one shown. Check the rules and choose again."
    );
    assert_eq!(v.store.rules("a").unwrap().len(), 6);
    assert!(by_id(&v, &first).is_some());
}

#[test]
fn an_update_maps_gmail_labels_as_the_server_just_listed_them() {
    let _lang = english();
    let v = rules_layout_view();
    v.store
        .save_config(
            "g",
            &json!({"id": "g", "email": "sam@gmail.com", "provider": "gmail",
                "folders": [{"id": "Inbox", "name": "Inbox", "role": "inbox"}]}),
        )
        .unwrap();
    let id = v
        .store
        .save_item(
            "g",
            "Rules",
            json!({
                "name": "News", "enabled": true, "mode": "all", "stop": false,
                "conditions": [{"field": "from", "op": "contains", "value": "news@shop.example"}],
                "exceptions": [], "actions": [{"type": "mark read"}],
                "source": {"account": "g", "serverId": "f1", "fingerprint": "as it was"},
            }),
        )
        .unwrap();
    // The filter adds a label now. The request names no labels: the list
    // the server gives says what the label is called.
    let filter = json!({"id": "f1", "criteria": {"from": "news@shop.example"},
        "action": {"addLabelIds": ["Label_9"]}});
    let result = crate::jobs::execute(
        &v.store,
        "g",
        json!({
            "op": "update-rule-copy", "id": id, "name": "News", "all": [filter],
            "capabilities": {"labels": {"Label_9": "Projects"}},
        }),
    );
    let now = v.store.record("g", "Rules", &id).unwrap();
    assert_eq!(
        now["actions"],
        json!([{"type": "categorize", "value": "Projects"}]),
        "{result:?}"
    );
}

#[test]
fn keeping_the_copy_made_beside_one_block_leaves_another_blocks_only_copy() {
    use crate::server_rules::linked::listed as parts;
    use crate::server_rules::to_local::tests::{sieve, TWO_BLOCKS};
    let _lang = english();
    let v = rules_layout_view();
    // The first block changed and 0.6.49 copied it again beside its copy;
    // then the second block changed on the server.
    let was = parts(&[sieve(TWO_BLOCKS)]);
    let first = TWO_BLOCKS.replace("invoice", "bill");
    let mid = parts(&[sieve(&first)]);
    let script = sieve(&first.replace("boss@x.test", "chief@x.test"));
    let server = was[0].0.clone();
    let p = copy_of(&v, "Script (1)", &server, &was[0].1[0], false);
    let q = copy_of(&v, "Script (2)", &server, &mid[0].1[1], false);
    let u = copy_of(&v, "Script (1) (updated)", &server, &mid[0].1[0], true);
    let mut result = json!({"rules": [script]});
    crate::jobs::link_server_rules(&v.store, "a", &mut result, None).unwrap();
    let source = |id: &str| by_id(&v, id).unwrap()["source"].clone();
    // The second block's only copy is told its block changed; the first
    // block's two copies are the two copies.
    assert_eq!(source(&q)["drift"], "changed");
    assert!(source(&q).get("twin").is_none());
    assert_eq!(source(&u)["twin"], p.as_str());
    assert_eq!(source(&p)["twin"], u.as_str());
    let keep = |twin: &str| {
        crate::jobs::execute(
            &v.store,
            "a",
            json!({"op": "rule-link", "action": "keep-copy", "id": u, "twin": twin}),
        )
        .map_err(|e| e.to_string())
    };
    // Even were the copy to say the second block's copy is its other copy,
    // as a listing by 0.6.50 could have, that copy does not go.
    assert!(keep(&q).is_err());
    let mut wrong = by_id(&v, &u).unwrap();
    wrong["source"]["twin"] = json!(q);
    v.store.save_item("a", "Rules", wrong.clone()).unwrap();
    assert_eq!(
        keep(&q).unwrap_err(),
        "The other copy is no longer the one shown. Check the rules and choose again."
    );
    assert!(by_id(&v, &q).is_some());
    // Its own other copy does.
    wrong["source"]["twin"] = json!(p);
    v.store.save_item("a", "Rules", wrong).unwrap();
    keep(&p).unwrap();
    assert!(by_id(&v, &p).is_none());
    assert!(by_id(&v, &q).is_some());
    let kept = by_id(&v, &u).unwrap();
    assert_eq!(kept["name"], "Script (1)");
    assert!(kept["source"].get("drift").is_none());
}

#[test]
fn a_copy_is_not_kept_at_the_cost_of_a_block_put_before_its_own() {
    use crate::server_rules::linked::listed as parts;
    use crate::server_rules::to_local::tests::sieve;
    let _lang = english();
    let v = rules_layout_view();
    let head = "require [\"fileinto\", \"imap4flags\"];\n";
    let block = |word: &str, flag: &str| {
        format!("if header :contains \"subject\" \"{word}\" {{\n    addflag \"\\\\{flag}\";\n}}\n")
    };
    // The script was [a, b]. A block is put on top and a rewritten.
    let was = parts(&[sieve(&format!("{head}{}{}", block("a", "Flagged"), block("b", "Seen")))]);
    let top = "if header :contains \"subject\" \"c\" {\n    fileinto \"Work\";\n}\n";
    let script = sieve(&format!(
        "{head}{top}{}{}",
        block("aa", "Flagged"),
        block("b", "Seen")
    ));
    let now = parts(std::slice::from_ref(&script));
    assert_eq!((was[0].1.len(), now[0].1.len()), (2, 3));
    assert_eq!(now[0].1[2], was[0].1[1], "b is as it was, one place down");
    let server = was[0].0.clone();
    // 0.6.49 copied c and the new a beside the copies it had, under the
    // places they stand in now.
    let p = copy_of(&v, "F (1)", &server, &was[0].1[0], false);
    let _q = copy_of(&v, "F (2)", &server, &was[0].1[1], false);
    let u = copy_of(&v, "F (1) (updated)", &server, &now[0].1[0], true);
    let _v = copy_of(&v, "F (2) (updated)", &server, &now[0].1[1], true);
    let mut result = json!({"rules": [script]});
    crate::jobs::link_server_rules(&v.store, "a", &mut result, None).unwrap();
    // a's copy is not the other copy of c's, though both are "F (1)".
    let told = by_id(&v, &p).unwrap();
    assert!(told["source"].get("twin").is_none(), "{}", told["source"]);
    assert_eq!(
        crate::store::rule_drift_label(&told),
        Some("Server rule part removed")
    );
    assert!(by_id(&v, &u).unwrap()["source"].get("drift").is_none());
    let keep = || {
        crate::jobs::execute(
            &v.store,
            "a",
            json!({"op": "rule-link", "action": "keep-copy", "id": p, "twin": u}),
        )
        .map_err(|e| e.to_string())
    };
    assert!(keep().is_err());
    // As 0.6.50 paired them, by name alone: still c's only copy stays.
    let mut wrong = told.clone();
    wrong["source"]["drift"] = json!("duplicate");
    wrong["source"]["twin"] = json!(u);
    v.store.save_item("a", "Rules", wrong).unwrap();
    assert_eq!(
        keep().unwrap_err(),
        "The other copy is no longer the one shown. Check the rules and choose again."
    );
    assert!(by_id(&v, &u).is_some());
    assert_eq!(v.store.rules("a").unwrap().len(), 7);
}

#[test]
fn no_keep_deletes_the_only_copy_of_a_part_the_server_rule_has() {
    use crate::server_rules::linked::listed as parts;
    use crate::server_rules::to_local::tests::sieve;
    let _lang = english();
    let v = rules_layout_view();
    let head = "require [\"fileinto\", \"imap4flags\"];\n";
    let block = |word: &str, flag: &str| {
        format!("if header :contains \"subject\" \"{word}\" {{\n    addflag \"\\\\{flag}\";\n}}\n")
    };
    // The script was [a, b]. Both are rewritten and c is put between
    // them: [a2, c, b2]. 0.6.49 copied a2 and c beside the copies it had,
    // under the places they stand in; nothing in the copies shows that
    // "F (2)" and "F (2) (updated)" are copies of different blocks.
    let was = parts(&[sieve(&format!("{head}{}{}", block("a", "Flagged"), block("b", "Seen")))]);
    let between = "if header :contains \"subject\" \"c\" {\n    fileinto \"Work\";\n}\n";
    let script = sieve(&format!(
        "{head}{}{between}{}",
        block("aa", "Flagged"),
        block("bb", "Seen")
    ));
    let now = parts(std::slice::from_ref(&script));
    assert_eq!(now[0].1.len(), 3);
    let server = was[0].0.clone();
    let p = copy_of(&v, "F (1)", &server, &was[0].1[0], false);
    let q = copy_of(&v, "F (2)", &server, &was[0].1[1], false);
    let u = copy_of(&v, "F (1) (updated)", &server, &now[0].1[0], true);
    let c = copy_of(&v, "F (2) (updated)", &server, &now[0].1[1], true);
    let mut result = json!({"rules": [script]});
    crate::jobs::link_server_rules(&v.store, "a", &mut result, None).unwrap();
    // The copy of b is taken for another copy of c. It is told the other
    // copy stays, and is not offered to keep itself in its place.
    let told = by_id(&v, &q).unwrap();
    assert_eq!(told["source"]["twin"], c.as_str(), "{}", told["source"]);
    assert_eq!(told["source"]["twinOnly"], true);
    let offered = super::super::rules_link::tools(&told, true);
    assert!(!offered.contains(&KEEP_COPY) && offered.contains(&KEEP_UNLINKED), "{offered:?}");
    assert!(super::super::rules_link::tools(&by_id(&v, &c).unwrap(), true).contains(&KEEP_COPY));
    // Every keep there is to ask for is asked for, the unsafe ones first.
    let keep = |id: &str| {
        let twin = by_id(&v, id).map(|rule| val(&rule, "/source/twin")).unwrap_or_default();
        crate::jobs::execute(
            &v.store,
            "a",
            json!({"op": "rule-link", "action": "keep-copy", "id": id, "twin": twin}),
        )
        .map_err(|e| e.to_string())
    };
    let only = "This copy is the only one of a server rule part, so Bareed kept both.";
    assert_eq!(keep(&p).unwrap_err(), only);
    assert_eq!(keep(&q).unwrap_err(), only);
    assert_eq!(v.store.rules("a").unwrap().len(), 7);
    let _ = keep(&u);
    let _ = keep(&c);
    // Whatever was paired with what, each part that had a copy has it still.
    let left = v.store.rules("a").unwrap();
    for part in &now[0].1[..2] {
        assert!(
            left.iter().any(|r| r["source"]["fingerprint"] == part.as_str()),
            "the only copy of a part the rule has was deleted"
        );
    }
    assert!(by_id(&v, &u).is_some() && by_id(&v, &c).is_some());
}
