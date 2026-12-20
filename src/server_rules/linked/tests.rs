use super::*;
use crate::i18n::{test_support::ScopedLang, Lang};
use crate::server_rules::to_local::tests::{
    context, copy_into, folders, labels, microsoft_set, sieve, stopping, TWO_BLOCKS,
};

/// The three copies `microsoft_set` leaves: FedEx (id001, on), Invoices
/// (id002, in part) and Newsletters (id003, off).
fn copied() -> (Vec<Value>, Vec<String>, Vec<Value>) {
    let (rules, names) = microsoft_set();
    let mut stored = vec![];
    copy_into(&rules, &names, &mut stored);
    assert_eq!(stored.len(), 3);
    (rules, names, stored)
}
fn ids(flags: &[Flag]) -> Vec<(&str, Drift)> {
    flags.iter().map(|f| (f.id.as_str(), f.drift)).collect()
}
fn plain() -> Value {
    json!({
        "id": "r1", "name": "A", "enabled": true, "mode": "all", "stop": false,
        "conditions": [{"field": "from", "op": "contains", "value": "x"}],
        "exceptions": [], "actions": [{"type": "flag"}],
    })
}

#[test]
fn a_copy_is_flagged_when_its_server_rule_changes_or_is_gone() {
    let _lang = ScopedLang::new(Lang::En);
    let (mut rules, _, stored) = copied();
    // As the server rules were when they were copied: nothing to tell.
    assert!(flags("a", &stored, &listed(&rules)).is_empty());
    // Turning a rule off or renaming it is no change to what it does.
    rules[0]["isEnabled"] = json!(false);
    rules[0]["displayName"] = json!("Renamed");
    assert!(flags("a", &stored, &listed(&rules)).is_empty());
    // It does something else now.
    rules[0]["actions"]["markAsRead"] = json!(true);
    let now = listed(&rules);
    let found = flags("a", &stored, &now);
    assert_eq!(ids(&found), [("id001", Drift::Changed)]);
    assert_eq!(found[0].to.as_deref(), Some(now[0].1[0].as_str()));
    assert_eq!(found[0].server, signature(&now[0].1));
    // Another is no longer on the server.
    rules.remove(1);
    let found = flags("a", &stored, &listed(&rules));
    assert_eq!(
        ids(&found),
        [("id001", Drift::Changed), ("id002", Drift::Deleted)]
    );
    assert_eq!(found[1].to, None);
    // Another account's rules are not this one's.
    assert!(flags("b", &stored, &listed(&rules)).is_empty());
    // A rule that is no copy, and a copy that was unlinked, are never flagged.
    let mut loose = stored.clone();
    unlink(&mut loose[0]);
    unlink(&mut loose[1]);
    loose.push(plain());
    assert!(flags("a", &loose, &listed(&rules)).is_empty());
}

#[test]
fn a_copy_after_a_rule_that_stops_the_others_follows_that_rule_too() {
    let _lang = ScopedLang::new(Lang::En);
    let names = ["A".to_owned(), "B".to_owned()];
    let mut a = stopping(
        "g-a",
        json!({"subjectContains": ["boss"]}),
        json!({"markAsRead": true, "stopProcessingRules": true}),
    );
    let b = stopping(
        "g-b",
        json!({"senderContains": ["shop"]}),
        json!({"moveToFolder": "f-ship"}),
    );
    let mut stored = vec![];
    copy_into(&[a.clone(), b.clone()], &names, &mut stored);
    assert_eq!(stored.len(), 2);
    assert!(flags("a", &stored, &listed(&[a.clone(), b.clone()])).is_empty());
    // A no longer stops the rules after it: B runs on A's mail too on the
    // server, which its copy does not. Both are told.
    a["actions"]["stopProcessingRules"] = json!(false);
    let found = flags("a", &stored, &listed(&[a, b]));
    assert_eq!(
        ids(&found),
        [("id001", Drift::Changed), ("id002", Drift::Changed)]
    );
}

#[test]
fn a_copy_kept_as_it_is_is_flagged_again_only_when_the_rule_changes_again() {
    let _lang = ScopedLang::new(Lang::En);
    let (mut rules, _, mut stored) = copied();
    rules[0]["actions"]["markAsRead"] = json!(true);
    let found = flags("a", &stored, &listed(&rules));
    assert_eq!(ids(&found), [("id001", Drift::Changed)]);
    // The flag is the only thing the listing writes.
    let before = stored[0].clone();
    assert!(set_flag(&mut stored[0], Some(&found[0])));
    assert_eq!(stored[0]["source"]["drift"], "changed");
    assert!(same_body(&before, &stored[0]));
    assert_eq!(stored[0]["enabled"], before["enabled"]);
    assert!(
        !set_flag(&mut stored[0], Some(&found[0])),
        "told once, it is not written again"
    );
    keep(&mut stored[0]);
    assert!(stored[0]["source"].get("drift").is_none());
    assert!(flags("a", &stored, &listed(&rules)).is_empty());
    // It changes once more.
    rules[0]["actions"] = json!({"moveToFolder": "f-work"});
    let found = flags("a", &stored, &listed(&rules));
    assert_eq!(ids(&found), [("id001", Drift::Changed)]);
    // A copy that is as its rule is again loses its flag.
    let mut settled = stored[1].clone();
    settled["source"]["drift"] = json!("changed");
    settled["source"]["server"] = json!("x");
    assert!(set_flag(&mut settled, None));
    assert_eq!(settled["source"], stored[1]["source"]);
}

const ONE_BLOCK: &str = "require [\"fileinto\", \"imap4flags\"];\nif header :contains \"Subject\" \"invoice\" {\n    fileinto \"Shipping\";\n    stop;\n}\n";

#[test]
fn the_blocks_of_a_script_are_followed_one_by_one() {
    let _lang = ScopedLang::new(Lang::En);
    let names = ["Script".to_owned()];
    let mut stored = vec![];
    copy_into(&[sieve(TWO_BLOCKS)], &names, &mut stored);
    assert_eq!(stored.len(), 2);
    assert!(flags("a", &stored, &listed(&[sieve(TWO_BLOCKS)])).is_empty());
    // The second block looks for another sender: only its copy is told,
    // and Update copy brings it to that block.
    let other = sieve(&TWO_BLOCKS.replace("boss@x.test", "chief@x.test"));
    let now = listed(&[other]);
    let found = flags("a", &stored, &now);
    assert_eq!(ids(&found), [("id002", Drift::Changed)]);
    assert_eq!(found[0].to.as_deref(), Some(now[0].1[1].as_str()));
    // The second block is gone from the script, which is still there.
    let found = flags("a", &stored, &listed(&[sieve(ONE_BLOCK)]));
    assert!(
        found
            .iter()
            .any(|f| f.id == "id002" && f.drift == Drift::Deleted),
        "{found:?}"
    );
    // The script is gone.
    let found = flags("a", &stored, &listed(&[]));
    assert_eq!(
        ids(&found),
        [("id001", Drift::Deleted), ("id002", Drift::Deleted)]
    );
}

#[test]
fn two_copies_of_one_server_rule_are_flagged_so_one_can_be_kept() {
    let _lang = ScopedLang::new(Lang::En);
    let (mut rules, _, mut stored) = copied();
    // 0.6.49 copied a rule that changed again as "(updated)", turned off,
    // beside the copy made before.
    rules[0]["actions"]["markAsRead"] = json!(true);
    let now = listed(&rules);
    let mut updated = stored[0].clone();
    updated["id"] = json!("id004");
    updated["name"] = json!("FedEx (updated)");
    updated["enabled"] = json!(false);
    updated["source"]["fingerprint"] = json!(now[0].1[0]);
    updated["source"]["gaps"] = json!([{"t": "earlier", "key": "", "label": "", "value": ""}]);
    stored.push(updated);
    // Both still work as they did; both say there are two.
    let found = flags("a", &stored, &now);
    assert_eq!(
        ids(&found),
        [("id001", Drift::Duplicate), ("id004", Drift::Duplicate)]
    );
    assert!(found.iter().all(|f| f.to.is_none()));
    // Each names the other: the one rule that goes when it is kept.
    assert_eq!(found[0].twin.as_deref(), Some("id004"));
    assert_eq!(found[1].twin.as_deref(), Some("id001"));
    // The updated one is kept: it no longer says an earlier copy is there.
    let mut kept = stored.clone();
    kept.remove(0);
    set_flag(&mut kept[2], Some(&found[1]));
    keep_copy(&mut kept[2]);
    assert!(kept[2]["source"].get("gaps").is_none());
    assert!(kept[2]["source"].get("drift").is_none());
    assert_eq!(kept[2]["enabled"], false, "keeping it does not turn it on");
    assert!(flags("a", &kept, &now).is_empty());
    // The earlier one is kept instead: it is a copy of the rule as it was.
    let mut earlier = stored.clone();
    earlier.remove(3);
    assert_eq!(
        ids(&flags("a", &earlier, &now)),
        [("id001", Drift::Changed)]
    );
    // Two copies of a rule as it is now are one too many as well.
    let mut twice = stored.clone();
    twice.remove(3);
    let mut second = twice[2].clone();
    second["id"] = json!("id009");
    twice.push(second);
    assert_eq!(
        ids(&flags("a", &twice, &listed(&microsoft_set().0))),
        [("id003", Drift::Duplicate), ("id009", Drift::Duplicate)]
    );
}

#[test]
fn a_change_to_what_a_rule_does_keeps_the_rule_as_it_was() {
    let old = plain();
    // Turning it off is not a version.
    let mut off = old.clone();
    off["enabled"] = json!(false);
    record(&old, &mut off, "edit", 10);
    assert!(history(&off).is_empty());
    assert!(off.get("history").is_none());
    assert_eq!(version(&off), 1);
    // Renaming it is, and the versions a request names are not believed.
    let mut second = old.clone();
    second["name"] = json!("B");
    second["history"] = json!([{"n": 99, "rule": {"name": "Forged"}}]);
    record(&old, &mut second, "edit", 20);
    assert_eq!(history(&second).len(), 1);
    assert_eq!(history(&second)[0]["n"], 1);
    assert_eq!(history(&second)[0]["rule"]["name"], "A");
    assert!(history(&second)[0]["rule"].get("id").is_none());
    assert_eq!(second["made"], json!({"by": "edit", "at": 20}));
    assert_eq!(version(&second), 2);
    // The next change keeps that one, with what made it and when.
    let mut third = second.clone();
    third["actions"] = json!([{"type": "read"}]);
    record(&second, &mut third, "server", 30);
    assert_eq!(history(&third).len(), 2);
    assert_eq!(history(&third)[1]["n"], 2);
    assert_eq!(history(&third)[1]["by"], "edit");
    assert_eq!(history(&third)[1]["at"], 20);
    assert_eq!(history(&third)[1]["rule"]["name"], "B");
    assert!(history(&third)[1]["rule"].get("history").is_none());
    assert_eq!(third["made"], json!({"by": "server", "at": 30}));
    // A version brought back is one more version: nothing is dropped.
    let back = restored(&third, 1, 40).expect("version 1 is kept");
    assert_eq!(back["id"], "r1");
    assert_eq!(back["name"], "A");
    assert_eq!(back["actions"], json!([{"type": "flag"}]));
    assert_eq!(back["enabled"], true);
    assert_eq!(history(&back).len(), 3);
    assert_eq!(history(&back)[2]["rule"]["actions"], json!([{"type": "read"}]));
    assert_eq!(back["made"], json!({"by": "restore", "at": 40}));
    // Bringing a version back never turns a rule on.
    let mut stopped = third.clone();
    stopped["enabled"] = json!(false);
    assert_eq!(restored(&stopped, 1, 40).unwrap()["enabled"], false);
    assert!(restored(&third, 77, 40).is_none());
}

#[test]
fn a_rule_keeps_no_more_than_fifty_versions() {
    let mut rule = plain();
    for i in 0..60 {
        let mut next = rule.clone();
        next["name"] = json!(format!("N{i}"));
        record(&rule, &mut next, "edit", i);
        rule = next;
    }
    assert_eq!(history(&rule).len(), HISTORY_CAP);
    assert_eq!(history(&rule)[0]["n"], 11);
    assert_eq!(history(&rule)[HISTORY_CAP - 1]["n"], 60);
    assert_eq!(history(&rule)[HISTORY_CAP - 1]["rule"]["name"], "N58");
    assert_eq!(version(&rule), 61);
    assert_eq!(rule["name"], "N59");
}

#[test]
fn a_version_brought_back_keeps_the_link_as_it_is_now() {
    let _lang = ScopedLang::new(Lang::En);
    let (_, _, stored) = copied();
    let copy = stored[0].clone();
    let mut edited = copy.clone();
    edited["name"] = json!("Mine");
    edited["source"]["drift"] = json!("changed");
    edited["source"]["server"] = json!("x");
    record(&copy, &mut edited, "edit", 5);
    assert_eq!(history(&edited).len(), 1);
    // Still linked: the version comes back linked, without what a listing
    // said of the rule since.
    let back = restored(&edited, 1, 9).unwrap();
    assert_eq!(back["name"], "FedEx");
    assert_eq!(server_id(&back), "g1");
    assert_eq!(
        back["source"]["fingerprint"],
        copy["source"]["fingerprint"]
    );
    assert!(back["source"].get("drift").is_none());
    // Unlinked since: the version comes back unlinked.
    let mut loose = edited.clone();
    unlink(&mut loose);
    assert!(!linked(&loose));
    assert_eq!(loose["source"]["unlinked"], true);
    assert_eq!(loose["source"]["account"], "a");
    assert_eq!(loose["name"], "Mine", "unlinking leaves the rule as it is");
    let back = restored(&loose, 1, 9).unwrap();
    assert_eq!(back["name"], "FedEx");
    assert!(!linked(&back));
}

#[test]
fn an_update_never_turns_a_copy_on_and_turns_off_one_that_leaves_something_out() {
    let _lang = ScopedLang::new(Lang::En);
    let (mut rules, names, stored) = copied();
    let (folders, labels) = (folders(), labels());
    let cx = context(&folders, &labels);
    let first = |rules: &[Value]| {
        crate::server_rules::to_local::plan(rules, &names, &[], &cx)[0][0].clone()
    };
    // It copies in full, and the copy was on: it stays on, under its ID.
    rules[0]["actions"] = json!({"moveToFolder": "f-work"});
    let new = updated(&stored[0], &first(&rules));
    assert_eq!(new["id"], "id001");
    assert_eq!(new["enabled"], true);
    assert_eq!(new["actions"], json!([{"type": "move", "value": "f-work"}]));
    assert_eq!(server_id(&new), "g1");
    // The copy was off: the update leaves it off though the rule is on.
    let mut off = stored[0].clone();
    off["enabled"] = json!(false);
    assert_eq!(updated(&off, &first(&rules))["enabled"], false);
    // It copies in part now: the copy is turned off and says what is left out.
    rules[0]["actions"]["markImportance"] = json!("high");
    let partly = updated(&stored[0], &first(&rules));
    assert_eq!(partly["enabled"], false);
    assert_eq!(partly["source"]["gaps"].as_array().map(Vec::len), Some(1));
}

const BOTH_CHANGED: [(&str, &str); 2] = [("invoice", "bill"), ("boss@x.test", "chief@x.test")];

#[test]
fn a_kept_copy_holds_its_part_so_the_next_copy_is_paired_with_its_own() {
    let _lang = ScopedLang::new(Lang::En);
    let names = ["Script".to_owned()];
    let mut stored = vec![];
    copy_into(&[sieve(TWO_BLOCKS)], &names, &mut stored);
    // Both blocks change: each copy is told of its own block.
    let mut script = TWO_BLOCKS.to_owned();
    for (was, is) in BOTH_CHANGED {
        script = script.replace(was, is);
    }
    let now = listed(&[sieve(&script)]);
    let found = flags("a", &stored, &now);
    assert_eq!(
        ids(&found),
        [("id001", Drift::Changed), ("id002", Drift::Changed)]
    );
    assert_eq!(found[0].to.as_deref(), Some(now[0].1[0].as_str()));
    assert_eq!(found[1].to.as_deref(), Some(now[0].1[1].as_str()));
    // The first is kept as it is. It still stands for the first block: the
    // second copy is not offered that block to be brought up to date to.
    for (rule, flag) in stored.iter_mut().zip(&found) {
        set_flag(rule, Some(flag));
    }
    keep(&mut stored[0]);
    assert_eq!(stored[0]["source"]["keptAs"], now[0].1[0].as_str());
    assert!(stored[0]["source"].get("to").is_none());
    let found = flags("a", &stored, &now);
    assert_eq!(ids(&found), [("id002", Drift::Changed)]);
    assert_eq!(found[0].to.as_deref(), Some(now[0].1[1].as_str()));
    // The second kept instead holds the second block.
    let mut other = stored.clone();
    other[0]["source"]
        .as_object_mut()
        .unwrap()
        .retain(|key, _| key != "kept" && key != "keptAs");
    keep(&mut other[1]);
    let found = flags("a", &other, &now);
    assert_eq!(ids(&found), [("id001", Drift::Changed)]);
    assert_eq!(found[0].to.as_deref(), Some(now[0].1[0].as_str()));
}

#[test]
fn both_blocks_copied_again_by_an_earlier_bareed_are_paired_one_to_one() {
    let _lang = ScopedLang::new(Lang::En);
    let names = ["Script".to_owned()];
    let mut stored = vec![];
    copy_into(&[sieve(TWO_BLOCKS)], &names, &mut stored);
    let mut script = TWO_BLOCKS.to_owned();
    for (was, is) in BOTH_CHANGED {
        script = script.replace(was, is);
    }
    let now = listed(&[sieve(&script)]);
    // 0.6.49 copied each changed block again beside the copy made before.
    for (k, id) in ["id003", "id004"].iter().enumerate() {
        let mut updated = stored[k].clone();
        updated["id"] = json!(id);
        updated["source"]["fingerprint"] = json!(now[0].1[k]);
        updated["source"]["gaps"] = json!([{"t": "earlier", "key": "", "label": "", "value": ""}]);
        stored.push(updated);
    }
    let found = flags("a", &stored, &now);
    assert!(found.iter().all(|f| f.drift == Drift::Duplicate), "{found:?}");
    let twins: Vec<(&str, Option<&str>)> = found
        .iter()
        .map(|f| (f.id.as_str(), f.twin.as_deref()))
        .collect();
    assert_eq!(
        twins,
        [
            ("id001", Some("id003")),
            ("id002", Some("id004")),
            ("id003", Some("id001")),
            ("id004", Some("id002")),
        ]
    );
    // The server rule changes once more. Both copies of each block are
    // behind now: they are still two copies of it, not one copy and one
    // whose rule is gone.
    for flag in &found {
        let at = stored
            .iter()
            .position(|r| r["id"] == flag.id.as_str())
            .unwrap();
        set_flag(&mut stored[at], Some(flag));
    }
    let later = script.replace("bill", "receipt").replace("chief@x.test", "head@x.test");
    let again = listed(&[sieve(&later)]);
    assert!(again[0].1.iter().all(|print| !now[0].1.contains(print)));
    let found = flags("a", &stored, &again);
    assert!(found.iter().all(|f| f.drift == Drift::Duplicate), "{found:?}");
    let twins: Vec<(&str, Option<&str>)> = found
        .iter()
        .map(|f| (f.id.as_str(), f.twin.as_deref()))
        .collect();
    assert_eq!(
        twins,
        [
            ("id001", Some("id003")),
            ("id002", Some("id004")),
            ("id003", Some("id001")),
            ("id004", Some("id002")),
        ]
    );
    // The copy made beside the earlier one is kept: it is a rule like any
    // other again, without the name 0.6.49 gave it.
    let mut kept = stored[2].clone();
    kept["name"] = json!("Script (1) (updated)");
    set_flag(&mut kept, Some(&found[2]));
    keep_copy(&mut kept);
    assert_eq!(kept["name"], "Script (1)");
    assert!(kept["source"].get("gaps").is_none());
    assert!(kept["source"].get("twin").is_none());
    // Made while Bareed spoke Arabic, kept while it speaks English.
    let mut arabic = stored[2].clone();
    arabic["name"] = json!("Script (1) (محدَّثة)");
    keep_copy(&mut arabic);
    assert_eq!(arabic["name"], "Script (1)");
    // A copy that was not made beside another keeps its name whatever it is.
    let mut plain = stored[0].clone();
    plain["name"] = json!("Bills (updated)");
    keep_copy(&mut plain);
    assert_eq!(plain["name"], "Bills (updated)");
    // Three copies of one part: each names one other, and the first names
    // only the first copy too many.
    let (rules, _, mut thrice) = copied();
    for id in ["id008", "id009"] {
        let mut again = thrice[0].clone();
        again["id"] = json!(id);
        thrice.push(again);
    }
    let found = flags("a", &thrice, &listed(&rules));
    let twins: Vec<(&str, Option<&str>)> = found
        .iter()
        .map(|f| (f.id.as_str(), f.twin.as_deref()))
        .collect();
    assert_eq!(
        twins,
        [
            ("id001", Some("id008")),
            ("id008", Some("id001")),
            ("id009", Some("id001")),
        ]
    );
}

#[test]
fn an_update_keeps_a_name_the_reader_gave_and_follows_the_servers_otherwise() {
    let _lang = ScopedLang::new(Lang::En);
    let (mut rules, _, stored) = copied();
    let (folders, labels) = (folders(), labels());
    let cx = context(&folders, &labels);
    rules[0]["actions"] = json!({"moveToFolder": "f-work"});
    let renamed = ["FedEx Express".to_owned()];
    let copy = crate::server_rules::to_local::plan(&rules[..1], &renamed, &rules, &cx)[0][0].clone();
    // Still under the name it was given: it takes the server rule's name.
    let mut given = stored[0].clone();
    given["source"]["name"] = json!("FedEx");
    let new = updated(&given, &copy);
    assert_eq!(new["name"], "FedEx Express");
    assert_eq!(new["source"]["name"], "FedEx Express");
    // Renamed by the reader: the name stays, and the copy still says what
    // it would have been called.
    let mut mine = given.clone();
    mine["name"] = json!("Parcels");
    let new = updated(&mine, &copy);
    assert_eq!(new["name"], "Parcels");
    assert_eq!(new["source"]["name"], "FedEx Express");
    assert_eq!(new["actions"], json!([{"type": "move", "value": "f-work"}]));
    // A copy from 0.6.49 does not say what it was called: its name stays.
    assert_eq!(updated(&stored[0], &copy)["name"], "FedEx");
}

#[test]
fn a_rule_changed_only_in_what_is_left_out_is_followed_and_a_kept_copy_is_not_copied_over() {
    let _lang = ScopedLang::new(Lang::En);
    let (mut rules, names, mut stored) = copied();
    let (folders, labels) = (folders(), labels());
    let cx = context(&folders, &labels);
    // The second rule marks its mail another way, which its copy left out.
    rules[1]["actions"]["markImportance"] = json!("low");
    let now = listed(&rules);
    let found = flags("a", &stored, &now);
    assert_eq!(ids(&found), [("id002", Drift::Changed)]);
    let copy = crate::server_rules::to_local::plan(&rules, &names, &[], &cx)[1][0].clone();
    assert_eq!(Some(&copy.fingerprint), found[0].to.as_ref());
    assert!(same_work(&stored[1], &copy));
    let before = stored[1].clone();
    assert!(follow(&mut stored[1], &copy));
    assert!(same_body(&before, &stored[1]));
    assert_eq!(stored[1]["enabled"], before["enabled"]);
    assert!(flags("a", &stored, &now).is_empty());
    assert!(!follow(&mut stored[1], &copy), "followed once, nothing more to write");
    // The first rule does something else: that is not the same work.
    rules[0]["actions"] = json!({"moveToFolder": "f-work"});
    let now = listed(&rules);
    let found = flags("a", &stored, &now);
    assert_eq!(ids(&found), [("id001", Drift::Changed)]);
    let copy = crate::server_rules::to_local::plan(&rules, &names, &[], &cx)[0][0].clone();
    assert!(!same_work(&stored[0], &copy));
    // Kept as it is, it is left alone when the rules are copied again.
    set_flag(&mut stored[0], Some(&found[0]));
    keep(&mut stored[0]);
    let kept = stored[0].clone();
    let again = copy_into(&rules, &names, &mut stored);
    assert_eq!(again.report["updated"], 0, "{:?}", again.report);
    assert_eq!(again.report["copied"], 0);
    assert_eq!(stored.len(), 3);
    assert_eq!(stored[0], kept);
    // The rule changes once more: copying again brings the copy up to date.
    rules[0]["actions"] = json!({"moveToFolder": "f-ship", "markAsRead": true});
    let again = copy_into(&rules, &names, &mut stored);
    assert_eq!(again.report["updated"], 1, "{:?}", again.report);
    assert_eq!(stored.len(), 3);
}

#[test]
fn a_copy_of_another_block_is_never_taken_for_the_copy_made_beside_one() {
    let _lang = ScopedLang::new(Lang::En);
    let names = ["Script".to_owned()];
    let mut stored = vec![];
    copy_into(&[sieve(TWO_BLOCKS)], &names, &mut stored);
    let was = listed(&[sieve(TWO_BLOCKS)]);
    // The second block changed, and 0.6.49 copied it again beside its copy.
    let second = TWO_BLOCKS.replace("boss@x.test", "chief@x.test");
    let mid = listed(&[sieve(&second)]);
    assert_eq!(mid[0].1[0], was[0].1[0], "the first block is as it was");
    let mut beside = stored[1].clone();
    beside["id"] = json!("id003");
    beside["source"]["fingerprint"] = json!(mid[0].1[1]);
    beside["source"]["gaps"] = json!([{"t": "earlier", "key": "", "label": "", "value": ""}]);
    stored.push(beside);
    // Then the whole script changed before the rules were listed again.
    // The first block's only copy shares the script's ID with the copy
    // made beside the second block's: it is not its other copy.
    let whole = second.replace("invoice", "bill").replace("chief@x.test", "head@x.test");
    let now = listed(&[sieve(&whole)]);
    let found = flags("a", &stored, &now);
    let twins: Vec<(&str, Drift, Option<&str>)> = found
        .iter()
        .map(|f| (f.id.as_str(), f.drift, f.twin.as_deref()))
        .collect();
    // The two copies of the second block are told apart from it by the
    // name they were made under, with no listing in between to say so.
    assert_eq!(
        twins,
        [
            ("id001", Drift::Changed, None),
            ("id002", Drift::Duplicate, Some("id003")),
            ("id003", Drift::Duplicate, Some("id002")),
        ]
    );
    assert!(!made_beside(&stored[0], &stored[2]));
    assert!(made_beside(&stored[1], &stored[2]));
    // Listed in between, the two copies of the second block were paired:
    // they still are, and the first block's copy is only told it changed.
    let mut paired = stored.clone();
    for flag in flags("a", &paired, &mid) {
        let at = paired
            .iter()
            .position(|r| r["id"] == flag.id.as_str())
            .unwrap();
        set_flag(&mut paired[at], Some(&flag));
    }
    assert_eq!(paired[1]["source"]["twin"], "id003");
    assert!(paired[0]["source"].get("twin").is_none());
    let found = flags("a", &paired, &now);
    let twins: Vec<(&str, Drift, Option<&str>)> = found
        .iter()
        .map(|f| (f.id.as_str(), f.drift, f.twin.as_deref()))
        .collect();
    assert_eq!(
        twins,
        [
            ("id001", Drift::Changed, None),
            ("id002", Drift::Duplicate, Some("id003")),
            ("id003", Drift::Duplicate, Some("id002")),
        ]
    );
}

#[test]
fn a_block_changed_after_another_was_copied_again_keeps_its_own_copy() {
    let _lang = ScopedLang::new(Lang::En);
    let names = ["Script".to_owned()];
    let mut stored = vec![];
    copy_into(&[sieve(TWO_BLOCKS)], &names, &mut stored);
    // The first block changed, and 0.6.49 copied it again beside its copy:
    // the copies are the first block's, the second block's, and the first
    // block's again.
    let first = TWO_BLOCKS.replace("invoice", "bill");
    let mid = listed(&[sieve(&first)]);
    stored[1]["source"]["fingerprint"] = json!(mid[0].1[1]);
    let mut beside = stored[0].clone();
    beside["id"] = json!("id003");
    beside["name"] = json!(format!("{} (updated)", val(&stored[0], "/name")));
    beside["source"]["fingerprint"] = json!(mid[0].1[0]);
    beside["source"]["gaps"] = json!([{"t": "earlier", "key": "", "label": "", "value": ""}]);
    stored.push(beside);
    // Then the second block changes on the server.
    let second = first.replace("boss@x.test", "chief@x.test");
    let now = listed(&[sieve(&second)]);
    assert_eq!(now[0].1[0], mid[0].1[0], "the first block is as it was");
    assert_ne!(now[0].1[1], mid[0].1[1]);
    let found = flags("a", &stored, &now);
    // The second block's only copy is offered the second block. It is not
    // taken for another copy of the first, whose two copies are paired.
    let told: Vec<(&str, Drift, Option<&str>, Option<&str>)> = found
        .iter()
        .map(|f| (f.id.as_str(), f.drift, f.twin.as_deref(), f.to.as_deref()))
        .collect();
    assert_eq!(
        told,
        [
            ("id001", Drift::Duplicate, Some("id003"), None),
            ("id002", Drift::Changed, None, Some(now[0].1[1].as_str())),
            ("id003", Drift::Duplicate, Some("id001"), None),
        ]
    );
    // What an earlier listing said is no proof: told it is the other copy
    // of the one made beside the first block's, the second block's copy
    // still is not.
    let mut wrong = stored.clone();
    wrong[1]["source"]["twin"] = json!("id003");
    wrong[2]["source"]["twin"] = json!("id002");
    assert!(!made_beside(&wrong[1], &wrong[2]));
    assert_eq!(flags("a", &wrong, &now), found);
    // A copy the reader renamed is still known by the name it was made
    // under, kept with its first version.
    let mut renamed = stored.clone();
    renamed[0]["history"] = json!([{"n": 1, "rule": {"name": renamed[0]["name"]}}]);
    renamed[0]["name"] = json!("Mine");
    assert!(made_beside(&renamed[0], &renamed[2]));
    assert_eq!(ids(&flags("a", &renamed, &now)), ids(&found));
}

#[test]
fn a_copy_whose_part_is_gone_is_not_told_its_server_rule_was_deleted() {
    let _lang = ScopedLang::new(Lang::En);
    let gone = json!({"source": {"drift": "deleted", "server": ""}});
    assert_eq!(crate::store::rule_drift_label(&gone), Some("Server rule deleted"));
    let part = json!({"source": {"drift": "deleted", "server": "abc"}});
    assert_eq!(
        crate::store::rule_drift_label(&part),
        Some("Server rule part removed")
    );
}

/// A copy of part `print` of script `s1`, as 0.6.49 left it.
fn left_by_0649(id: &str, name: &str, print: &str, beside: bool) -> Value {
    let mut rule = json!({
        "id": id, "name": name, "enabled": !beside, "mode": "all", "stop": false,
        "conditions": [{"field": "subject", "op": "contains", "value": print}],
        "exceptions": [], "actions": [{"type": "flag"}],
        "source": {"account": "a", "serverId": "s1", "fingerprint": print},
    });
    if beside {
        rule["source"]["gaps"] = json!([{"t": "earlier", "key": "", "label": "", "value": ""}]);
    }
    rule
}
fn parts_now(prints: &[&str]) -> Listed {
    vec![("s1".to_owned(), prints.iter().map(|p| (*p).to_owned()).collect(), true)]
}

#[test]
fn copies_are_not_paired_by_name_once_the_parts_of_a_script_have_moved() {
    let _lang = ScopedLang::new(Lang::En);
    // Script F was [a, b], copied as "F (1)" and "F (2)". Then c was put
    // on top and a rewritten: [c, a2, b]. 0.6.49 copied c and a2 beside
    // the copies it had, under the places they stand in now.
    let stored = vec![
        left_by_0649("P", "F (1)", "a", false),
        left_by_0649("Q", "F (2)", "b", false),
        left_by_0649("U", "F (1) (updated)", "c", true),
        left_by_0649("V", "F (2) (updated)", "a2", true),
    ];
    // "F (1)" is a's copy and "F (1) (updated)" is c's: not two copies of
    // one part. The copy of b, under "F (2)" in the third place, shows
    // the parts have moved, so no name pairs anything here.
    let found = flags("a", &stored, &parts_now(&["c", "a2", "b"]));
    assert_eq!(found.len(), 1, "{found:?}");
    assert_eq!((found[0].id.as_str(), found[0].twin.as_deref()), ("P", None));
    assert_eq!(found[0].drift, Drift::Deleted);
    assert!(!found[0].server.is_empty(), "the rule itself is still there");
    // b rewritten too, and copied beside as "F (3) (updated)": that copy
    // has no copy it could have been made beside, which shows the same.
    let mut all = stored.clone();
    all.push(left_by_0649("W", "F (3) (updated)", "b2", true));
    let found = flags("a", &all, &parts_now(&["c", "a2", "b2"]));
    assert!(found.iter().all(|f| f.twin.is_none()), "{found:?}");
    assert_eq!(
        ids(&found),
        [("P", Drift::Deleted), ("Q", Drift::Deleted)]
    );
    // Nothing moved: a and b rewritten in place pair as before.
    let still = vec![
        left_by_0649("P", "F (1)", "a", false),
        left_by_0649("Q", "F (2)", "b", false),
        left_by_0649("U", "F (1) (updated)", "a2", true),
        left_by_0649("V", "F (2) (updated)", "b2", true),
    ];
    let found = flags("a", &still, &parts_now(&["a2", "b2"]));
    let twins: Vec<(&str, Option<&str>)> = found
        .iter()
        .map(|f| (f.id.as_str(), f.twin.as_deref()))
        .collect();
    assert_eq!(
        twins,
        [("P", Some("U")), ("Q", Some("V")), ("U", Some("P")), ("V", Some("Q"))]
    );
    // What a listing writes with a pair says how it was made.
    let mut told = still[0].clone();
    set_flag(&mut told, Some(&found[0]));
    assert_eq!(told["source"]["paired"], PAIRING);
    set_flag(&mut told, None);
    assert!(told["source"].get("paired").is_none());
}

#[test]
fn a_kept_copy_whose_part_another_copy_has_takes_no_part_from_a_copy_behind() {
    let _lang = ScopedLang::new(Lang::En);
    let now = parts_now(&["x", "y"]);
    let mut kept = left_by_0649("K", "F (1)", "x0", false);
    kept["source"]["kept"] = json!(signature(&now[0].1));
    kept["source"]["keptAs"] = json!("x");
    let stored = vec![
        kept,
        left_by_0649("E", "F (1)", "x", false),
        left_by_0649("S", "F (2)", "y0", false),
    ];
    // The part K was kept against is E's. K holds none, and the part that
    // is free goes to the copy that is behind.
    let found = flags("a", &stored, &now);
    assert_eq!(ids(&found), [("S", Drift::Changed)]);
    assert_eq!(found[0].to.as_deref(), Some("y"));
}

#[test]
fn a_pair_says_when_its_other_copy_is_the_only_one_of_a_part() {
    let _lang = ScopedLang::new(Lang::En);
    // a and b rewritten in place: each earlier copy is beside the one copy
    // of its part as it is now. Keeping the earlier one must not delete it.
    let stored = vec![
        left_by_0649("P", "F (1)", "a", false),
        left_by_0649("Q", "F (2)", "b", false),
        left_by_0649("U", "F (1) (updated)", "a2", true),
        left_by_0649("V", "F (2) (updated)", "b2", true),
    ];
    let now = parts_now(&["a2", "b2"]);
    let found = flags("a", &stored, &now);
    let only: Vec<(&str, bool)> = found.iter().map(|f| (f.id.as_str(), f.only)).collect();
    assert_eq!(only, [("P", true), ("Q", true), ("U", false), ("V", false)]);
    let mut told = stored.clone();
    for (rule, flag) in told.iter_mut().zip(&found) {
        set_flag(rule, Some(flag));
    }
    assert_eq!(told[0]["source"]["twinOnly"], true);
    assert!(told[2]["source"].get("twinOnly").is_none());
    // Keeping P would delete U, the only copy of a2; keeping U deletes P,
    // which is a copy of nothing the rule has now.
    assert!(only_copy_of_a_part(&told[0], &told[2], &told));
    assert!(!only_copy_of_a_part(&told[2], &told[0], &told));
    // Two copies of one part as it is now: either may go.
    let twice = vec![
        left_by_0649("U", "F (1)", "a2", false),
        left_by_0649("X", "F (1)", "a2", false),
    ];
    let found = flags("a", &twice, &now);
    assert!(found.iter().all(|f| f.drift == Drift::Duplicate && !f.only), "{found:?}");
    let mut told = twice.clone();
    for (rule, flag) in told.iter_mut().zip(&found) {
        set_flag(rule, Some(flag));
    }
    assert!(!only_copy_of_a_part(&told[0], &told[1], &told));
    assert!(!only_copy_of_a_part(&told[1], &told[0], &told));
    // With no listing to go by, nothing is known to be safe.
    assert!(only_copy_of_a_part(&twice[0], &twice[1], &twice));
}
