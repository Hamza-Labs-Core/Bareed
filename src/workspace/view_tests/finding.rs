//! Filters as fields and chips, related mail and search suggestions.
use super::*;
use crate::workspace::finding::{FROM_SENDER, RELATED};

fn mailbox() -> View {
    let mut plan = message("Launch plan", "Ann", "2026-03-01T09:00:00Z", "<a@x>", "");
    plan["importance"] = json!("high");
    let mut reply = message("RE: Launch plan", "Zoe", "2026-03-03T09:00:00Z", "<b@x>", "<a@x>");
    reply["folder"] = json!("Archive");
    let mut other = message("Lunch", "Ann", "2026-04-02T09:00:00Z", "<c@x>", "");
    other["folder"] = json!("Archive");
    let last = message("Budget", "Mid", "2026-04-03T09:00:00Z", "<d@x>", "");
    let mut v = View::new(false, &[("a", plan), ("b", reply), ("c", other), ("d", last)]);
    v.ui.set_search_scope("This folder".into());
    v.run(Lane::List);
    v
}
fn choose(v: &mut View, choice: &str) {
    v.w.filter_choice(choice, &v.ui).unwrap();
    v.run(Lane::List);
}
/// What people typed stands between direction marks, so Arabic and Latin text don't mix up.
fn shown(text: &str) -> String {
    crate::bidi::strip_bidi_controls(text)
}
fn chips(v: &View) -> Vec<String> {
    v.ui.get_filter_chips().iter().map(|c| shown(&c.text)).collect()
}
fn hints(v: &View) -> Vec<(String, String)> {
    v.ui.get_search_hints().iter().map(|h| (h.kind.to_string(), shown(&h.text))).collect()
}

#[test]
fn filters_combine_and_each_chip_comes_off_by_itself() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = mailbox();
    choose(&mut v, "All folders");
    choose(&mut v, "Set:from:Ann");
    assert_eq!(v.rows(), ["c", "a"]);
    choose(&mut v, "Set:last:2026-03-31");
    assert_eq!(v.rows(), ["a"]);
    choose(&mut v, "Important");
    assert_eq!(v.rows(), ["a"]);
    assert!(v.ui.get_filter_chips().iter().all(|c| c.text.starts_with(crate::bidi::FSI) && c.text.ends_with(crate::bidi::PDI)));
    // The day keeps its order inside an Arabic chip.
    assert!(v.ui.get_filter_chips().iter().any(|c| c.text.contains(&crate::bidi::isolate_ltr("2026-03-31"))));
    assert_eq!(chips(&v), ["From: Ann", "To day: 2026-03-31", "Important"]);
    assert_eq!(v.ui.get_filter_from(), "Ann");
    assert_eq!(v.ui.get_filter_last_day(), "2026-03-31");
    let day = v.ui.get_filter_chips().iter().nth(1).unwrap().at;
    choose(&mut v, &format!("Remove:{day}"));
    choose(&mut v, "Important");
    assert_eq!(v.rows(), ["c", "a"]);
    choose(&mut v, "Clear filters");
    assert!(chips(&v).is_empty());
    assert!(v.ui.get_search().is_empty());
    assert_eq!(v.rows(), ["d", "a"]);
}

#[test]
fn a_folder_filter_finds_and_moves_mail_of_that_folder() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = mailbox();
    let at = v.ui.get_filter_folders().iter().position(|f| f == "Archive").unwrap();
    choose(&mut v, &format!("Folder:{at}"));
    assert_eq!(v.rows(), ["c", "b"]);
    assert_eq!(v.ui.get_filter_folder() as usize, at);
    // An action on a result names the folder it is in, not the one shown.
    v.w.pick(0, &v.ui).unwrap();
    v.run(Lane::Detail);
    let job = v.command("Trash").unwrap().unwrap();
    assert_eq!(job["body"]["value"], "Trash");
    crate::jobs::execute(&v.store, "a", job).unwrap();
    assert_eq!(v.store.record("a", "Mail", "c").unwrap()["folder"], "Trash");
    // Choosing a scope takes the folder filter off.
    choose(&mut v, "This folder");
    assert_eq!(v.rows(), ["d", "a"]);
    v.ui.set_search("folder:nowhere".into());
    v.w.search(&v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(v.ui.get_search_error(), "There is no folder named \"nowhere\".");
}

#[test]
fn related_mail_is_found_in_every_folder() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = mailbox();
    let plan = v.rows().iter().position(|r| r == "a").unwrap();
    assert!(v.w.row_context(plan).contains(&FROM_SENDER));
    assert!(v.w.row_command(plan, RELATED, &v.ui).unwrap().is_none());
    v.run(Lane::List);
    assert_eq!(v.rows(), ["b", "a"]);
    let plan = v.rows().iter().position(|r| r == "a").unwrap();
    v.w.row_command(plan, FROM_SENDER, &v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(v.rows(), ["c", "a"]);
    assert_eq!(v.ui.get_search(), "from:ann@x.test");
}

#[test]
fn suggestions_offer_earlier_searches_people_and_filters() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = mailbox();
    for q in ["plan is:unread", "budget", "from:ann lunch"] {
        v.ui.set_search(q.into());
        v.w.remember_search(&v.ui);
    }
    let saved = v.w.recents_save.pop().unwrap();
    let (account, list): (String, Vec<String>) =
        serde_json::from_str(saved.strip_prefix("recent-searches:").unwrap()).unwrap();
    v.store.save_recent_searches(&account, &list).unwrap();
    assert_eq!(v.store.recent_searches("a").unwrap(), ["from:ann lunch", "budget", "plan is:unread"]);

    v.ui.set_search("".into());
    assert_eq!(v.w.show_hints(&v.ui), None);
    let kinds: Vec<String> = hints(&v).into_iter().map(|h| h.0).collect();
    assert_eq!(kinds, ["recent", "recent", "recent", "forget"]);
    v.w.forget_hint(1, &v.ui);
    assert!(!hints(&v).iter().any(|h| h.1 == "budget"));

    v.ui.set_search("is:unread fro".into());
    assert_eq!(v.w.show_hints(&v.ui).as_deref(), Some("fro"));
    assert_eq!(hints(&v), [("filter".to_owned(), "from:".to_owned())]);
    v.w.pick_hint(0, &v.ui).unwrap();
    assert_eq!(v.ui.get_search(), "is:unread from:");
    v.ui.set_search("pla".into());
    v.w.show_hints(&v.ui);
    assert_eq!(hints(&v), [("recent".to_owned(), "plan is:unread".to_owned())]);
    v.w.pick_hint(0, &v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(v.rows(), ["a"]);

    v.ui.set_search("".into());
    v.w.show_hints(&v.ui);
    let last = hints(&v).len() - 1;
    v.w.pick_hint(last, &v.ui).unwrap();
    assert!(!v.w.recent_searches.contains_key("a"));
    // Clearing waits its turn behind the earlier saves, and none is dropped.
    assert!(v.w.recents_save.len() > 1);
    assert_eq!(v.w.recents_save.last().unwrap(), "recent-searches:[\"a\",[]]");
    assert!(hints(&v).is_empty());
    v.store.save_recent_searches("a", &[]).unwrap();
    assert!(v.store.recent_searches("a").unwrap().is_empty());
}

#[test]
fn to_me_is_any_address_of_the_account() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = parity_view();
    v.w.filter_choice("To me", &v.ui).unwrap();
    assert_eq!(v.ui.get_search(), "to:me");
    assert!(v.ui.get_filter_to_me());
    let chips: Vec<String> = v.ui.get_filter_chips().iter().map(|c| crate::bidi::strip_bidi_controls(&c.text)).collect();
    assert_eq!(chips, ["To me"]);
    v.w.filter_choice("To me", &v.ui).unwrap();
    assert_eq!(v.ui.get_search(), "");
    assert!(!v.ui.get_filter_to_me());
}

/// Both lists of the filter row are as wide as the pane allows, not wider.
#[test]
fn the_filter_lists_stay_inside_the_list_pane() {
    use i_slint_backend_testing::ElementHandle;
    for rtl in [false, true] {
        let _l = crate::i18n::test_support::ScopedLang::new(if rtl { crate::i18n::Lang::Ar } else { crate::i18n::Lang::En });
        let v = View::new(false, &[("a", message("First", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""))]);
        v.ui.set_search_scope("All folders".into());
        v.ui.set_search("First".into());
        v.ui.show().unwrap();
        v.ui.window().set_size(slint::PhysicalSize::new(1440, 900));
        dressed(&v, false, rtl);
        let sides = |e: ElementHandle| (e.absolute_position().x, e.absolute_position().x + e.size().width);
        let (left, right) = sides(ElementHandle::find_by_element_id(&v.ui, "Desktop::list-scroll").next().expect("the list"));
        for name in ["Search in", "Received"] {
            let label = crate::i18n::tr_str(name);
            let (from, to) = sides(ElementHandle::find_by_accessible_label(&v.ui, &label).next().unwrap_or_else(|| panic!("no {name}")));
            assert!(from >= left && to <= right, "rtl {rtl}: {name} at {from}..{to} in {left}..{right}");
        }
        v.ui.hide().unwrap();
    }
}

#[test]
fn mentions_and_dates_replay_the_same_ids_in_both_languages() {
    use crate::i18n::{test_support::ScopedLang, Lang};
    for lang in [Lang::En, Lang::Ar] {
        let _guard = ScopedLang::new(lang);
        let mut hit = message("Launch", "Ann", "2026-03-02T12:00:00Z", "<hit@x>", "");
        hit["body"]["content"] = json!("مرحبا @Me");
        let miss = message("Launch", "Ann", "2026-03-03T12:00:00Z", "<miss@x>", "");
        let mut v = View::new(false, &[("hit", hit), ("miss", miss)]);
        v.ui.set_search("Launch".into());
        for choice in ["Set:from:ann@x.test", "Set:after:٢٠٢٦-٠٣-٠١", "Set:last:٢٠٢٦-٠٣-٠٤", "Mentions me"] {
            choose(&mut v, choice);
        }
        assert!(v.ui.get_filter_mentioned());
        assert_eq!(chips(&v).last().unwrap(), crate::i18n::tr("Mentions me"));
        assert_eq!(v.rows(), ["hit"]);
        v.w.remember_search(&v.ui);
        choose(&mut v, "Remove:4");
        assert_eq!(v.rows(), ["miss", "hit"]);
        choose(&mut v, "Clear filters");
        v.w.show_hints(&v.ui);
        v.w.pick_hint(0, &v.ui).unwrap();
        v.run(Lane::List);
        assert_eq!(v.rows(), ["hit"]);
        choose(&mut v, "Set:last:2026-02-28");
        assert!(!v.ui.get_search_error().is_empty());
    }
}

#[test]
fn keywords_complete_only_the_last_word_and_stay_in_their_mailbox() {
    let mut v = mailbox();
    v.w.recent_searches.insert("a".into(), vec!["Launch budget".into()]);
    v.w.recent_searches.insert("b".into(), vec!["Laundry".into()]);
    v.ui.set_search("from:ann lau".into());
    v.w.show_hints(&v.ui);
    assert_eq!(hints(&v), [("keyword".to_owned(), "Launch".to_owned())]);
    v.w.pick_hint(0, &v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(v.ui.get_search(), "from:ann Launch");
    assert_eq!(v.rows(), ["a"]);
}

#[test]
fn related_uses_thread_membership_even_when_the_subject_changes() {
    let original = message("Budget", "Ann", "2026-03-01T12:00:00Z", "<one@x>", "");
    let mut reply = message("A new subject", "Lee", "2026-03-02T12:00:00Z", "<two@x>", "<one@x>");
    reply["folder"] = json!("Archive");
    let unrelated = message("Budget", "Bo", "2026-03-03T12:00:00Z", "<three@x>", "");
    let mut v = View::new(false, &[("one", original), ("two", reply), ("three", unrelated)]);
    let at = v.rows().iter().position(|id| id == "one").unwrap();
    v.w.row_command(at, RELATED, &v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(v.rows(), ["two", "one"]);
    choose(&mut v, "Set:from:Lee");
    assert_eq!(v.rows(), ["two"]);
}
