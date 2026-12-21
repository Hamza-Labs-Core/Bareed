//! Copy to Bareed rules, as the Rules screen offers and tells it.
use super::super::rules_import::{COPY, COPY_ALL, FORM, SHOW};
use super::*;

fn english() -> crate::i18n::test_support::ScopedLang {
    crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En)
}
fn pick(v: &mut View, id: &str) {
    let i = rule_index(v, id);
    v.w.pick(i, &v.ui).unwrap();
    v.run(Lane::Detail);
}
/// Asks to copy every server rule of the account and confirms it.
fn confirmed(v: &mut View) -> Value {
    pick(v, "@rules/a");
    v.command(COPY_ALL).unwrap();
    assert_eq!(v.ui.get_form(), FORM);
    v.w.submit("Copy", &v.ui)
        .unwrap()
        .expect("a request to copy the rules")
}
/// Runs a confirmed copy as the app does, and tells the screen it finished.
fn copied(v: &mut View, request: Value) -> Value {
    let result = crate::jobs::execute(&v.store, "a", request).unwrap();
    v.w.finish_rule_copy("a", Ok(result.clone()), &v.ui);
    v.run(Lane::List);
    result
}

#[test]
fn bareed_rules_say_they_run_on_this_account() {
    let _lang = english();
    let v = rules_layout_view();
    let source =
        v.w.entries
            .iter()
            .find(|e| e.id == "@rules/")
            .expect("the Bareed rules source");
    assert_eq!(
        crate::bidi::strip_bidi_controls(&source.subtitle),
        "Run in Bareed while it's open, on alex@outlook.com."
    );
}

#[test]
fn server_rules_offer_a_copy_to_bareed_rules() {
    let _lang = english();
    let mut v = rules_layout_view();
    pick(&mut v, "@rules/a/r0");
    assert!(v.tools().iter().any(|t| t == COPY), "{:?}", v.tools());
    assert!(!v.tools().iter().any(|t| t == COPY_ALL), "{:?}", v.tools());
    assert_eq!(v.w.row_context(rule_index(&v, "@rules/a/r0")), [COPY]);
    pick(&mut v, "@rules/a");
    assert!(v.tools().iter().any(|t| t == COPY_ALL), "{:?}", v.tools());
    assert!(!v.tools().iter().any(|t| t == COPY), "{:?}", v.tools());
    assert_eq!(v.w.row_context(rule_index(&v, "@rules/a")), [COPY_ALL]);
    // Bareed rules are already Bareed rules.
    pick(&mut v, "@rules/");
    assert!(
        !v.tools().iter().any(|t| t == COPY || t == COPY_ALL),
        "{:?}",
        v.tools()
    );
    assert!(v.w.row_context(rule_index(&v, "@rules/")).is_empty());
}

#[test]
fn copying_asks_once_with_what_copies_in_full_and_in_part() {
    let _lang = english();
    let mut v = rules_layout_view();
    pick(&mut v, "@rules/a");
    v.command(COPY_ALL).unwrap();
    assert_eq!(v.ui.get_form(), FORM);
    assert_eq!(v.ui.get_form_title(), "Copy 10 rules to Bareed rules?");
    assert_eq!(
        v.ui.get_form_message(),
        "9 rules copy in full.\n1 rule copies in part, and its copy will be turned off.\nBareed rules run only while Bareed is open."
    );
    // Seven of the nine are turned on, on the server. The first of them
    // stops the rules after it, and one of those stays on there (it copies
    // in part): turned off, it would let that one run on its mail.
    assert_eq!(
        v.ui.get_form_check_text(),
        "Turn off the 6 server rules that copy in full"
    );
    assert!(
        !v.ui.get_form_check(),
        "turning server rules off is never chosen for the reader"
    );
    assert_eq!(
        v.ui.get_form_actions()
            .iter()
            .map(|a| a.to_string())
            .collect::<Vec<_>>(),
        ["Cancel", "Copy"]
    );
    let request =
        v.w.submit("Copy", &v.ui)
            .unwrap()
            .expect("a request to copy the rules");
    assert_eq!(request["op"], "import-server-rules");
    assert_eq!(request["account"], "a");
    assert_eq!(request["turnOff"], false);
    assert_eq!(request["rules"].as_array().map(Vec::len), Some(10));
    assert_eq!(request["names"][7], "Invoices and receipts");
    assert_eq!(v.ui.get_form(), "");
    assert_eq!(v.ui.get_form_check_text(), "");
}

#[test]
fn one_picked_rule_is_copied_alone_and_the_tick_asks_to_turn_it_off() {
    let _lang = english();
    let mut v = rules_layout_view();
    pick(&mut v, "@rules/a/r1");
    v.command(COPY).unwrap();
    assert_eq!(v.ui.get_form_title(), "Copy 1 rule to Bareed rules?");
    assert_eq!(
        v.ui.get_form_check_text(),
        "Turn off the 1 server rule that copies in full"
    );
    v.ui.set_form_check(true);
    let request =
        v.w.submit("Copy", &v.ui)
            .unwrap()
            .expect("a request to copy the rule");
    assert_eq!(request["turnOff"], true);
    assert_eq!(request["rules"].as_array().map(Vec::len), Some(1));
    assert_eq!(request["rules"][0]["id"], "r1");
    assert!(
        !v.ui.get_form_check(),
        "the tick does not stay for the next question"
    );
}

#[test]
fn a_server_that_cannot_turn_rules_off_is_not_offered_to() {
    let _lang = english();
    for capability in ["toggle", "singleActive"] {
        let mut v = rules_layout_view();
        // Gmail filters have no off; a server that runs one script turns the others off itself.
        v.w.server.cache.get_mut("a").unwrap().1["capabilities"][capability] =
            json!(capability == "singleActive");
        pick(&mut v, "@rules/a");
        v.command(COPY_ALL).unwrap();
        assert_eq!(v.ui.get_form(), FORM, "{capability}");
        assert_eq!(v.ui.get_form_check_text(), "", "{capability}");
        v.ui.set_form_check(true);
        let request = v.w.submit("Copy", &v.ui).unwrap().unwrap();
        assert_eq!(request["turnOff"], false, "{capability}");
    }
}

#[test]
fn copies_follow_the_rules_already_there_and_the_result_is_told_in_a_bar() {
    let _lang = english();
    let mut v = rules_layout_view();
    let request = confirmed(&mut v);
    let result = copied(&mut v, request);
    assert_eq!(result["import"]["copied"], 9);
    assert_eq!(result["import"]["partial"], 1);
    let status = v.ui.get_status().to_string();
    assert_eq!(status, "Copied 10 rules to Bareed rules. 1 needs a look.");
    assert_eq!(v.ui.get_status_bar_for(), status.as_str());
    assert_eq!(v.ui.get_status_action(), SHOW);
    // After the three already there, in the order the server runs them.
    let names: Vec<String> = v
        .store
        .rules("a")
        .unwrap()
        .iter()
        .map(|r| val(r, "/name"))
        .collect();
    assert_eq!(names.len(), 13, "{names:?}");
    assert_eq!(names[3], "Messages from FedEx Case Reply");
    assert_eq!(names[10], "Invoices and receipts");
    assert_eq!(names[12], "Old newsletters");
    let rules = v.store.rules("a").unwrap();
    // On as the server rule is; the one copied in part is off and says why.
    assert_eq!(rules[3]["enabled"], true);
    assert_eq!(rules[3]["source"]["account"], "a");
    assert_eq!(rules[3]["source"]["serverId"], "r0");
    assert_eq!(
        rules[7]["enabled"], false,
        "Kickstarter's rule is off on the server"
    );
    assert_eq!(rules[10]["enabled"], false);
    assert_eq!(
        rules[10]["source"]["gaps"].as_array().map(Vec::len),
        Some(1)
    );
    assert_eq!(rules[12]["enabled"], false);
}

#[test]
fn show_lists_the_copies_that_need_a_look() {
    let _lang = english();
    let mut v = rules_layout_view();
    let request = confirmed(&mut v);
    copied(&mut v, request);
    v.command(SHOW).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.w.section, "Rules");
    assert_eq!(v.w.server.view.filter, "With problems");
    assert_eq!(v.w.row_id, "@rules/");
    let listed = rule_titles(&v);
    assert!(
        listed.iter().any(|t| t == "Invoices and receipts"),
        "{listed:?}"
    );
    assert!(
        !listed
            .iter()
            .any(|t| t == "Travel bookings" || t == "Sweep"),
        "{listed:?}"
    );
}

#[test]
fn a_second_copy_skips_what_was_already_copied() {
    let _lang = english();
    let mut v = rules_layout_view();
    let request = confirmed(&mut v);
    copied(&mut v, request);
    let request = confirmed(&mut v);
    let result = copied(&mut v, request);
    assert_eq!(result["import"]["copied"], 0);
    assert_eq!(result["import"]["already"], 10);
    assert_eq!(v.store.rules("a").unwrap().len(), 13);
    assert_eq!(
        v.ui.get_status(),
        "No rules were copied. 10 were already copied."
    );
    assert_eq!(v.ui.get_status_action(), "");
}

#[test]
fn a_failed_copy_says_so() {
    let _lang = english();
    let mut v = rules_layout_view();
    confirmed(&mut v);
    v.w.finish_rule_copy("a", Err("The disk is full.".into()), &v.ui);
    assert_eq!(
        v.ui.get_status(),
        "Couldn't copy the rules. The disk is full."
    );
}

#[test]
fn the_question_and_the_result_are_told_in_arabic() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    let mut v = rules_layout_view();
    pick(&mut v, "@rules/a");
    v.command(COPY_ALL).unwrap();
    assert_eq!(v.ui.get_form_title(), "نسخ 10 قواعد إلى قواعد بريد؟");
    assert!(v
        .ui
        .get_form_message()
        .contains("تعمل قواعد بريد فقط ما دام بريد مفتوحًا."));
    assert_eq!(v.ui.get_form_check_text(), "إيقاف 6 قواعد خادم تُنسخ كاملة");
    let request = v.w.submit("Copy", &v.ui).unwrap().unwrap();
    copied(&mut v, request);
    assert_eq!(
        v.ui.get_status(),
        "نُسخت 10 قواعد إلى قواعد بريد. واحدة تحتاج إلى مراجعة."
    );
}

#[test]
fn a_copy_turned_on_after_a_look_is_no_longer_a_problem() {
    let _lang = english();
    let mut v = rules_layout_view();
    let request = confirmed(&mut v);
    copied(&mut v, request);
    let problems = |v: &View| -> Vec<String> {
        let rules = v.store.items("a", "Rules", "", 0, &|| false).unwrap();
        rules
            .into_iter()
            .filter(|e| e.rule_problem)
            .map(|e| e.id)
            .collect()
    };
    let waiting = problems(&v);
    assert_eq!(waiting.len(), 1, "only the copy that left something out");
    crate::jobs::execute(&v.store, "a", json!({"op":"toggle-rule","id":waiting[0]})).unwrap();
    assert!(
        problems(&v).is_empty(),
        "turning it on is saying it was looked at"
    );
}

/// The tick in the question and Show in the result bar, used as a reader
/// uses them: found by their names and pressed.
#[test]
fn the_tick_and_show_work_from_the_window() {
    use i_slint_backend_testing::ElementHandle;
    let _lang = english();
    let mut v = rules_layout_view();
    pick(&mut v, "@rules/a");
    v.command(COPY_ALL).unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1770, 1110));
    v.ui.show().unwrap();
    slint::platform::update_timers_and_animations();
    ElementHandle::find_by_accessible_label(&v.ui, "Turn off the 6 server rules that copy in full")
        .next()
        .expect("the tick is in the question")
        .invoke_accessible_default_action();
    assert!(v.ui.get_form_check(), "pressing the tick ticks it");
    let mut request = v.w.submit("Copy", &v.ui).unwrap().unwrap();
    assert_eq!(request["turnOff"], true);
    // Copied here without reaching any server.
    request["turnOff"] = json!(false);
    copied(&mut v, request);
    slint::platform::update_timers_and_animations();
    let asked = Rc::new(std::cell::RefCell::new(String::new()));
    let heard = asked.clone();
    v.ui.on_cmd(move |name| *heard.borrow_mut() = name.to_string());
    ElementHandle::find_by_accessible_label(&v.ui, "Show the copied rules that need a look")
        .next()
        .expect("the result bar offers Show")
        .invoke_accessible_default_action();
    assert_eq!(*asked.borrow(), SHOW);
    v.command(SHOW).unwrap();
    v.run(Lane::List);
    assert_eq!(v.w.server.view.filter, "With problems");
    v.ui.hide().unwrap();
}

#[test]
fn rules_picked_together_are_copied_together_in_the_order_they_run() {
    let _lang = english();
    let mut v = rules_layout_view();
    v.w.rule_click(rule_index(&v, "@rules/a/r5"), false, false, &v.ui)
        .unwrap();
    v.w.rule_click(rule_index(&v, "@rules/a/r2"), true, false, &v.ui)
        .unwrap();
    assert!(v.tools().iter().any(|t| t == COPY), "{:?}", v.tools());
    v.command(COPY).unwrap();
    assert_eq!(v.ui.get_form_title(), "Copy 2 rules to Bareed rules?");
    let request =
        v.w.submit("Copy", &v.ui)
            .unwrap()
            .expect("a request to copy both");
    let ids: Vec<String> = request["rules"]
        .as_array()
        .unwrap()
        .iter()
        .map(|r| val(r, "/id"))
        .collect();
    assert_eq!(ids, ["r2", "r5"]);
    assert_eq!(v.ui.get_rule_marked(), 0, "nothing stays picked together");
}

#[test]
fn a_right_click_copies_the_rule_under_the_pointer() {
    let _lang = english();
    let mut v = rules_layout_view();
    pick(&mut v, "@rules/a/r0");
    // The menu of another rule picks that rule and asks about it alone.
    let i = rule_index(&v, "@rules/a/r3");
    v.w.row_command(i, COPY, &v.ui).unwrap();
    assert_eq!(v.w.row_id, "@rules/a/r3");
    assert_eq!(v.ui.get_form(), FORM);
    assert_eq!(v.ui.get_form_title(), "Copy 1 rule to Bareed rules?");
    let request = v.w.submit("Copy", &v.ui).unwrap().unwrap();
    assert_eq!(request["rules"][0]["id"], "r3");
    // A source's menu copies all of its rules; a menu that went stale does nothing.
    let i = rule_index(&v, "@rules/a");
    v.w.row_command(i, COPY_ALL, &v.ui).unwrap();
    assert_eq!(v.ui.get_form_title(), "Copy 10 rules to Bareed rules?");
    v.w.close_form(&v.ui);
    assert!(v.w.row_command(i, COPY, &v.ui).unwrap().is_none());
    assert_eq!(v.ui.get_form(), "");
}

#[test]
fn a_script_with_several_blocks_is_counted_as_the_one_rule_it_is() {
    let _lang = english();
    let mut v = rules_layout_view();
    let script = "require \"imap4flags\";\nif header :contains \"subject\" \"a\" {\n    addflag \"\\\\Flagged\";\n}\nif header :contains \"subject\" \"b\" {\n    addflag \"\\\\Seen\";\n}\n";
    v.w.server.cache.get_mut("a").unwrap().1["rules"]
        .as_array_mut()
        .unwrap()
        .push(json!({"id": "s1", "name": "Filters", "enabled": true, "script": script}));
    pick(&mut v, "@rules/a");
    v.command(COPY_ALL).unwrap();
    // Eleven rules were picked; the script becomes two Bareed rules.
    assert_eq!(v.ui.get_form_title(), "Copy 11 rules to Bareed rules?");
    assert_eq!(
        v.ui.get_form_message(),
        "10 rules copy in full.\n1 rule copies in part, and its copy will be turned off.\n12 Bareed rules will be made.\nBareed rules run only while Bareed is open."
    );
}

#[test]
fn a_server_rule_whose_copy_was_turned_off_is_not_offered_to_be_turned_off() {
    let _lang = english();
    let mut v = rules_layout_view();
    let request = confirmed(&mut v);
    copied(&mut v, request);
    // The reader turns one of the copies off.
    let copy = v
        .store
        .items("a", "Rules", "", 0, &|| false)
        .unwrap()
        .into_iter()
        .find(|e| e.rule_source.contains("\"serverId\":\"r1\""))
        .expect("the copy says which server rule it came from");
    crate::jobs::execute(&v.store, "a", json!({"op":"toggle-rule","id":copy.id})).unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    pick(&mut v, "@rules/a");
    v.command(COPY_ALL).unwrap();
    // Six could be turned off; one of them has no copy that is on.
    assert_eq!(
        v.ui.get_form_check_text(),
        "Turn off the 5 server rules that copy in full"
    );
}

#[test]
fn a_rule_copied_alone_passes_over_the_mail_of_an_earlier_rule_that_stops() {
    let _lang = english();
    let mut v = rules_layout_view();
    // The FedEx rule runs first on the server and stops the rules after it.
    pick(&mut v, "@rules/a/r1");
    v.command(COPY).unwrap();
    let request = v.w.submit("Copy", &v.ui).unwrap().unwrap();
    assert_eq!(request["rules"].as_array().map(Vec::len), Some(1));
    assert_eq!(request["all"].as_array().map(Vec::len), Some(10));
    copied(&mut v, request);
    let rules = v.store.rules("a").unwrap();
    assert_eq!(rules.len(), 4);
    assert_eq!(rules[3]["name"], "Messages from SpeedCubeShop");
    assert_eq!(rules[3]["enabled"], true);
    assert_eq!(
        rules[3]["exceptions"],
        json!([{"field": "sender", "op": "contains", "value": "CaseReply@fedex.com"}])
    );
}

#[test]
fn the_request_names_the_rules_the_question_counted_to_turn_off() {
    let _lang = english();
    let mut v = rules_layout_view();
    pick(&mut v, "@rules/a");
    v.command(COPY_ALL).unwrap();
    v.ui.set_form_check(true);
    let request = v.w.submit("Copy", &v.ui).unwrap().unwrap();
    assert_eq!(request["turnOff"], true);
    // Not the FedEx rule, which stops the others, nor the one copied in part.
    assert_eq!(
        request["turnOffIds"],
        json!(["r1", "r2", "r3", "r5", "r6", "r8"])
    );
}

#[test]
fn an_earlier_copy_that_is_still_on_is_told() {
    let _lang = english();
    let mut v = rules_layout_view();
    let report = json!({"copied": 0, "partial": 1, "already": 0, "skipped": [], "failed": [],
        "outdated": [{"label": "Messages from Motorola"}], "turnedOff": 0, "stillOn": []});
    v.w.finish_rule_copy("a", Ok(json!({"import": report})), &v.ui);
    assert_eq!(
        v.ui.get_status(),
        "Copied 1 rule to Bareed rules. 1 needs a look. 1 earlier copy is still on."
    );
    let details = v.ui.get_status_details().to_string();
    assert!(details.contains("Messages from Motorola"), "{details}");
    assert!(
        details.contains("This earlier copy is still on, and the server rule has changed since."),
        "{details}"
    );
}

#[test]
fn a_counted_rule_that_is_left_on_is_told_why() {
    let _lang = english();
    let mut v = rules_layout_view();
    let mut request = confirmed(&mut v);
    // The question counted these two, and the rules have changed since: the
    // first stops the rules after it and one of them stays on, and the
    // other copies in part. No server is reached: nothing is turned off.
    request["turnOff"] = json!(true);
    request["turnOffIds"] = json!(["r0", "r7"]);
    let result = copied(&mut v, request);
    assert_eq!(result["import"]["turnedOff"], 0);
    assert_eq!(
        result["import"]["stillOn"],
        json!([
            {"label": "Messages from FedEx Case Reply",
                "problem": "It stops the rules after it, and one of them is still on."},
            {"label": "Invoices and receipts",
                "problem": "Its copy doesn't stand in for it, so the server rule stays on."},
        ])
    );
}

#[test]
fn a_bareed_rule_that_stops_the_others_leaves_no_server_rule_to_turn_off() {
    let _lang = english();
    let mut v = rules_layout_view();
    // A rule of the reader's own, on, that stops the rules after it: the
    // copies come after it and may never see its mail.
    crate::jobs::execute(
        &v.store,
        "a",
        json!({"op": "rule", "body": {"name": "Mine", "enabled": true, "stop": true,
            "conditions": [{"field": "subject", "op": "contains", "value": "x"}],
            "actions": [{"type": "flag"}]}}),
    )
    .unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    pick(&mut v, "@rules/a");
    v.command(COPY_ALL).unwrap();
    assert_eq!(v.ui.get_form(), FORM);
    assert_eq!(v.ui.get_form_check_text(), "");
}

#[test]
fn a_rule_whose_copy_was_changed_in_bareed_is_told_to_stay_on() {
    let _lang = english();
    let mut v = rules_layout_view();
    let request = confirmed(&mut v);
    copied(&mut v, request);
    // The reader has the copy of one rule do something else.
    let id = v
        .store
        .items("a", "Rules", "", 0, &|| false)
        .unwrap()
        .into_iter()
        .find(|e| e.rule_source.contains("\"serverId\":\"r2\""))
        .expect("the copy says which server rule it came from")
        .id;
    let mut copy = v.store.record("a", "Rules", &id).unwrap();
    copy["id"] = json!(id);
    copy["actions"] = json!([{"type": "flag"}]);
    v.store.save_item("a", "Rules", copy).unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    let mut request = confirmed(&mut v);
    // No server is reached: only this rule is asked to be turned off.
    request["turnOff"] = json!(true);
    request["turnOffIds"] = json!(["r2"]);
    let result = copied(&mut v, request);
    assert_eq!(result["import"]["turnedOff"], 0);
    assert_eq!(
        result["import"]["stillOn"],
        json!([{"label": "Messages from Masjid 'Eesa ibn Maryam",
            "problem": "Its copy was changed in Bareed, so the server rule stays on."}])
    );
}
