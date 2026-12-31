//! Server rules lists past fresh: still shown and searched while a newer
//! one loads in the background.
use super::*;

fn english() -> crate::i18n::test_support::ScopedLang {
    crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En)
}
fn source(v: &View, account: &str) -> Entry {
    v.w.entries
        .iter()
        .find(|e| e.id == format!("@rules/{account}"))
        .cloned()
        .unwrap_or_else(|| panic!("no such source: {:?}", v.rows()))
}
fn queued(v: &mut View) -> Vec<Value> {
    v.w.take_pending_server_rule_loads()
}
fn accounts(loads: &[Value]) -> Vec<String> {
    let mut ids: Vec<String> = loads.iter().map(|r| val(r, "/account")).collect();
    ids.sort();
    ids
}
fn list_op(load: &Value) -> ServerRuleOp {
    ServerRuleOp {
        kind: "list".into(),
        background: true,
        list_gen: load["listGen"].as_u64(),
        ..Default::default()
    }
}
fn search(v: &mut View, query: &str) {
    v.ui.set_search(query.into());
    v.w.search(&v.ui).unwrap();
    v.run(Lane::List);
}
/// Two more IMAP accounts beside "a": `b` with a list, `c` without one.
fn add_accounts(v: &mut View) {
    for id in ["b", "c"] {
        v.store
            .save_config(
                id,
                &json!({"id":id,"email":format!("{id}@x.test"),"provider":"imap"}),
            )
            .unwrap();
    }
    v.w.accounts = v.store.accounts().unwrap();
    v.w.server_result(
        "b",
        Ok(json!({"capabilities":{"sieve":"fileinto"},
            "rules":[{"id":"one","enabled":true,"script":"keep;","structured":true}]})),
        &v.ui,
    );
    v.run(Lane::List);
}

#[test]
fn a_list_older_than_five_minutes_is_still_shown_and_searched() {
    let _lang = english();
    let mut v = rules_layout_view();
    assert!(queued(&mut v).is_empty());
    v.w.advance_rules_clock(std::time::Duration::from_secs(600));
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    assert!(
        v.rows().iter().any(|id| id == "@rules/a/r0"),
        "{:?}",
        v.rows()
    );
    assert_eq!(source(&v, "a").meta, "10 rules");
    search(&mut v, "FedEx");
    assert!(
        v.rows().iter().any(|id| id == "@rules/a/r0"),
        "{:?}",
        v.rows()
    );
    assert!(
        !v.rows().iter().any(|id| id == "@rules/a/r1"),
        "{:?}",
        v.rows()
    );
    assert_eq!(source(&v, "a").count, 1);
}

#[test]
fn a_stale_refresh_keeps_its_rows_and_never_shows_loading() {
    let _lang = english();
    let mut v = rules_layout_view();
    v.w.expire_server_cache("a", false);
    search(&mut v, "FedEx");
    let loads = queued(&mut v);
    assert_eq!(accounts(&loads), ["a"], "searching reloads the stale list");
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    // The rows stay while the newer list loads; the count says it's updating.
    assert!(
        v.rows().iter().any(|id| id == "@rules/a/r0"),
        "{:?}",
        v.rows()
    );
    let head = source(&v, "a");
    assert_ne!(head.subtitle, "Loading…");
    assert_ne!(head.rule_state, "loading");
    assert_eq!(head.meta, "1 of 10 rules · Updating…");
    // A loading list isn't asked for twice.
    search(&mut v, "Fed");
    assert!(queued(&mut v).is_empty());
    // It fails: the last good rows stay, and the source says it failed.
    v.w.finish_server_rule(
        "a",
        Some(&list_op(&loads[0])),
        true,
        Err("Server unavailable".into()),
        &v.ui,
    );
    v.run(Lane::List);
    assert!(
        v.rows().iter().any(|id| id == "@rules/a/r0"),
        "{:?}",
        v.rows()
    );
    let head = source(&v, "a");
    assert_eq!(head.subtitle, "Couldn't load server rules");
    assert_eq!(head.rule_state, "error");
    assert_eq!(head.meta, "1 of 10 rules");
    // A failed account waits for Refresh, even when searching.
    search(&mut v, "FedE");
    assert!(queued(&mut v).is_empty());
}

#[test]
fn a_stale_refresh_that_works_shows_the_newer_list() {
    let _lang = english();
    let mut v = rules_layout_view();
    v.w.expire_server_cache("a", false);
    search(&mut v, "Fresh");
    let loads = queued(&mut v);
    assert_eq!(accounts(&loads), ["a"]);
    v.w.finish_server_rule(
        "a",
        Some(&list_op(&loads[0])),
        true,
        Ok(json!({"capabilities":{"reorder":true,"singleActive":false},
            "rules":[{"id":"n1","displayName":"Fresh rule","isEnabled":true,"sequence":1}]})),
        &v.ui,
    );
    v.run(Lane::List);
    assert!(
        v.rows().iter().any(|id| id == "@rules/a/n1"),
        "{:?}",
        v.rows()
    );
    assert_eq!(source(&v, "a").meta, "1 of 1 rule");
    // Fresh now: another search loads nothing.
    search(&mut v, "Fres");
    assert!(queued(&mut v).is_empty());
}

#[test]
fn opening_rules_loads_only_missing_or_stale_lists() {
    let _lang = english();
    let mut v = rules_layout_view();
    add_accounts(&mut v);
    assert!(queued(&mut v).is_empty());
    // "a" stays fresh, "b" goes stale, "c" was never loaded.
    v.w.expire_server_cache("b", false);
    v.command("Mail").unwrap();
    v.command("Rules").unwrap();
    v.run(Lane::List);
    // The lists kept show at once.
    assert!(
        v.rows().iter().any(|id| id == "@rules/a/r0"),
        "{:?}",
        v.rows()
    );
    assert!(
        v.rows().iter().any(|id| id == "@rules/b/one"),
        "{:?}",
        v.rows()
    );
    assert_eq!(accounts(&queued(&mut v)), ["b", "c"]);
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    // The stale list updates in place; the missing one says it's loading.
    assert_eq!(source(&v, "b").meta, "1 rule · Updating…");
    assert_ne!(source(&v, "b").subtitle, "Loading…");
    assert_eq!(source(&v, "c").subtitle, "Loading…");
    assert_eq!(source(&v, "a").meta, "10 rules");
}

#[test]
fn searching_rules_loads_only_missing_or_stale_lists() {
    let _lang = english();
    let mut v = rules_layout_view();
    add_accounts(&mut v);
    v.w.expire_server_cache("b", false);
    // Clearing the search loads nothing.
    search(&mut v, "");
    assert!(queued(&mut v).is_empty());
    search(&mut v, "keep");
    assert_eq!(accounts(&queued(&mut v)), ["b", "c"]);
}

/// The cached rules of `account`, as Rules shows them.
fn cached(v: &View, account: &str) -> Value {
    v.w.server.cache.get(account).map(|(_, d)| d.clone()).unwrap_or_default()
}
fn reopen_rules(v: &mut View) {
    v.command("Mail").unwrap();
    v.command("Rules").unwrap();
    v.run(Lane::List);
}

#[test]
fn an_older_background_list_never_overwrites_a_change() {
    let _lang = english();
    let mut v = rules_layout_view();
    v.w.expire_server_cache("a", false);
    search(&mut v, "FedEx");
    let loads = queued(&mut v);
    assert_eq!(accounts(&loads), ["a"]);
    // The background list is read now, before the change.
    let before = cached(&v, "a");
    assert_eq!(before["rules"][0]["isEnabled"], true);
    // The rows stay usable while it loads: r0 is turned off.
    let i = v.w.entries.iter().position(|e| e.id == "@rules/a/r0").unwrap();
    v.w.pick(i, &v.ui).unwrap();
    let job = v.command("Toggle").unwrap().expect("a toggle request");
    assert_eq!(job["change"]["kind"], "toggle");
    let mut after = before.clone();
    after["rules"][0]["isEnabled"] = json!(false);
    v.w.finish_server_rule("a", None, true, Ok(after), &v.ui);
    v.run(Lane::List);
    assert_eq!(cached(&v, "a")["rules"][0]["isEnabled"], false);
    // The list read before the change answers last: it changes nothing.
    v.w.finish_server_rule("a", Some(&list_op(&loads[0])), true, Ok(before), &v.ui);
    v.run(Lane::List);
    assert_eq!(cached(&v, "a")["rules"][0]["isEnabled"], false, "the change stays");
    let head = source(&v, "a");
    assert!(!head.meta.contains("Updating"), "{}", head.meta);
    assert_ne!(head.subtitle, "Loading…");
}

#[test]
fn a_change_in_flight_drops_the_list_when_rules_is_left() {
    let _lang = english();
    let mut v = rules_layout_view();
    let i = v.w.entries.iter().position(|e| e.id == "@rules/a/r0").unwrap();
    v.w.pick(i, &v.ui).unwrap();
    v.command("Toggle").unwrap().expect("a toggle request");
    reopen_rules(&mut v);
    assert!(!v.rows().iter().any(|id| id.starts_with("@rules/a/")), "{:?}", v.rows());
    assert_eq!(accounts(&queued(&mut v)), ["a"]);
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(source(&v, "a").subtitle, "Loading…");
}

#[test]
fn rules_in_doubt_drop_the_list_when_rules_is_left() {
    let _lang = english();
    for how in ["unconfirmed", "filtering-off"] {
        let mut v = rules_layout_view();
        v.w.doubt_server_rules("a", how);
        reopen_rules(&mut v);
        assert!(
            !v.rows().iter().any(|id| id.starts_with("@rules/a/")),
            "{how}: {:?}",
            v.rows()
        );
        assert_eq!(accounts(&queued(&mut v)), ["a"], "{how}");
        v.w.refresh(&v.ui).unwrap();
        v.run(Lane::List);
        assert_eq!(source(&v, "a").subtitle, "Loading…", "{how}");
    }
}

#[test]
fn a_list_from_before_leaving_rules_is_still_dropped_after_coming_back() {
    let _lang = english();
    let mut v = rules_layout_view();
    v.w.expire_server_cache("a", false);
    search(&mut v, "FedEx");
    let old = queued(&mut v);
    assert_eq!(accounts(&old), ["a"]);
    reopen_rules(&mut v);
    let new = queued(&mut v);
    assert_eq!(accounts(&new), ["a"], "still stale: loaded again");
    assert!(new[0]["listGen"].as_u64() > old[0]["listGen"].as_u64(), "{new:?} {old:?}");
    // The older list answers late: it changes nothing.
    let empty = json!({"capabilities":{"reorder":true,"singleActive":false},"rules":[]});
    v.w.finish_server_rule("a", Some(&list_op(&old[0])), true, Ok(empty), &v.ui);
    v.run(Lane::List);
    assert!(v.rows().iter().any(|id| id == "@rules/a/r0"), "{:?}", v.rows());
    assert_eq!(source(&v, "a").meta, "10 rules · Updating…");
    // The newer one shows.
    let one = json!({"capabilities":{"reorder":true,"singleActive":false},
        "rules":[{"id":"n1","displayName":"Fresh rule","isEnabled":true,"sequence":1}]});
    v.w.finish_server_rule("a", Some(&list_op(&new[0])), true, Ok(one), &v.ui);
    v.run(Lane::List);
    assert!(v.rows().iter().any(|id| id == "@rules/a/n1"), "{:?}", v.rows());
    assert_eq!(source(&v, "a").meta, "1 rule");
}

#[test]
fn a_list_sent_while_a_change_runs_never_overwrites_it() {
    let _lang = english();
    let mut v = rules_layout_view();
    v.w.expire_server_cache("a", false);
    let before = cached(&v, "a");
    let i = v.w.entries.iter().position(|e| e.id == "@rules/a/r0").unwrap();
    v.w.pick(i, &v.ui).unwrap();
    v.command("Toggle").unwrap().expect("a toggle request");
    // While the toggle runs, a search loads the stale list: it may read
    // the server before the toggle lands.
    search(&mut v, "FedEx");
    let loads = queued(&mut v);
    assert_eq!(accounts(&loads), ["a"]);
    let mut after = before.clone();
    after["rules"][0]["isEnabled"] = json!(false);
    v.w.finish_server_rule("a", None, true, Ok(after), &v.ui);
    v.run(Lane::List);
    assert_eq!(cached(&v, "a")["rules"][0]["isEnabled"], false);
    // That list answers after the toggle, with the rules from before it.
    v.w.finish_server_rule("a", Some(&list_op(&loads[0])), true, Ok(before), &v.ui);
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(cached(&v, "a")["rules"][0]["isEnabled"], false, "the change stays");
    let head = source(&v, "a");
    assert!(!head.meta.contains("Updating"), "{}", head.meta);
    assert_ne!(head.subtitle, "Loading…");
}

#[test]
fn a_failed_batch_or_copy_reloads_a_stale_list() {
    let _lang = english();
    let mut v = rules_layout_view();
    v.w.expire_server_cache("a", false);
    v.w.finish_rule_batch("a", Err("Server unavailable".into()), &v.ui);
    assert_eq!(accounts(&queued(&mut v)), ["a"]);
    let mut v = rules_layout_view();
    v.w.expire_server_cache("a", false);
    v.w.finish_rule_copy("a", Err("Server unavailable".into()), &v.ui);
    assert_eq!(accounts(&queued(&mut v)), ["a"]);
    // A fresh list isn't loaded again.
    let mut v = rules_layout_view();
    v.w.finish_rule_batch("a", Err("Server unavailable".into()), &v.ui);
    assert!(queued(&mut v).is_empty());
}

/// The check of a rule that is being typed ends with its editor.
#[test]
fn closing_the_rule_editor_stops_its_check() {
    let _lang = english();
    let mut v = View::new(false, &[]);
    v.command("Rules").unwrap();
    v.run(Lane::List);
    let script = r#"if header :is "Subject" "old" { keep; }"#;
    v.w.server_result(
        "a",
        Ok(json!({
            "capabilities": {"sieve": "fileinto", "singleActive": true, "checkScript": true},
            "rules": [{"id": "main", "enabled": true, "script": script, "structured": true}]
        })),
        &v.ui,
    );
    v.run(Lane::List);
    let row =
        v.ui.get_rows()
            .iter()
            .position(|r| r.title == "main")
            .unwrap();
    v.w.pick(row, &v.ui).unwrap();
    v.command("Edit").unwrap();
    let field = v.w.fields.iter().position(|f| f.value == "old").unwrap();
    v.w.edit_field(field, "new".into(), &v.ui);
    let revision = v.w.rule_edited(field as i32, &v.ui).unwrap();
    let request =
        v.w.rule_check(revision, &v.ui)
            .expect("the rule is checked");
    assert_eq!(request["op"], "rule-check");

    let work = crate::rule_check_work(&v.w, request, v.w.form_version);
    assert_eq!((work.account.as_str(), work.form), ("a", v.w.form_version));
    let token = work.cancel.expect("something stops it");
    assert!(!token.is_cancelled());
    v.w.close_form(&v.ui);
    assert!(token.is_cancelled());
}
