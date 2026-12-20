//! Linked copies and versions, as the Rules screen shows and changes them.
use super::super::rules_import::{COPY_ALL, FORM};
use super::super::rules_link::{
    DELETE_OTHER, KEEP, KEEP_COPY, KEEP_FORM, KEEP_UNLINKED, OPEN_COPY, OPEN_SERVER, UNLINK,
    UPDATE, VERSIONS,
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
/// The Bareed rule named `name`, as it is stored.
fn stored(v: &View, name: &str) -> Value {
    v.store
        .rules("a")
        .unwrap()
        .into_iter()
        .find(|r| val(r, "/name") == name)
        .unwrap_or_else(|| panic!("no Bareed rule {name}"))
}
fn by_id(v: &View, id: &str) -> Option<Value> {
    v.store
        .rules("a")
        .unwrap()
        .into_iter()
        .find(|r| val(r, "/id") == id)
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
    assert_eq!(v.tools(), ["New", "Edit", "Toggle", "Run on folder", "Delete"]);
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
    assert_eq!(row(&v, &changed).subtitle, "Server rule changed");
    assert!(row(&v, &gone).rule_problem);
    assert_eq!(row(&v, &gone).subtitle, "Server rule deleted");
    assert!(!row(&v, &stored(&v, "Messages from Motorola")).rule_problem);
    // Each offers what can be done about it.
    pick(&mut v, &val(&changed, "/id"));
    assert!(v.ui.get_body().contains("Server rule changed"));
    assert!(has(&v, UPDATE) && has(&v, KEEP) && has(&v, "Delete"), "{:?}", v.tools());
    assert!(!has(&v, KEEP_UNLINKED), "{:?}", v.tools());
    pick(&mut v, &val(&gone, "/id"));
    assert!(v.ui.get_body().contains("Server rule deleted"));
    assert!(has(&v, KEEP_UNLINKED) && has(&v, "Delete"), "{:?}", v.tools());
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
    assert_eq!(v.ui.get_status(), "Kept this version of the copy.");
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
    assert_eq!(stored(&v, SHOP)["enabled"], true);
    let row = v.w.entries.iter().find(|e| e.id == new_id).unwrap();
    assert!(row.rule_problem);
    assert_eq!(row.subtitle, "Two copies of this server rule");
    // The updated one is kept, after asking: the earlier one is deleted.
    pick(&mut v, &new_id);
    assert!(has(&v, KEEP_COPY), "{:?}", v.tools());
    assert_eq!(v.command(KEEP_COPY).unwrap(), None);
    assert_eq!(v.ui.get_form(), KEEP_FORM);
    assert_eq!(
        v.ui.get_form_message(),
        "The other copy of the same server rule will be deleted. This can't be undone."
    );
    assert_eq!(v.store.rules("a").unwrap().len(), 14, "nothing is deleted before the answer");
    let request =
        v.w.submit(DELETE_OTHER, &v.ui)
            .unwrap()
            .expect("a request to keep this copy");
    assert_eq!(request["action"], "keep-copy");
    job(&mut v, request).unwrap();
    assert_eq!(v.ui.get_status(), "Kept this copy and deleted the other.");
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
    assert_eq!(row.subtitle, "تغيّرت قاعدة الخادم");
    let body = v.ui.get_body().to_string();
    assert!(body.contains("مرتبطة بقاعدة الخادم"), "{body}");
    assert!(body.contains("تغيّرت قاعدة الخادم"), "{body}");
    let request = v.command(KEEP).unwrap().unwrap();
    job(&mut v, request).unwrap();
    assert_eq!(v.ui.get_status(), "أُبقي على هذا الإصدار من النسخة.");
}
