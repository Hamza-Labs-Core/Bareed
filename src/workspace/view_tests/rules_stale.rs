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
        .unwrap_or_else(|| panic!("no source for {account}: {:?}", v.rows()))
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
