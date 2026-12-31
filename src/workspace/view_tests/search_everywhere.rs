//! Searches of several folders and mailboxes, saved searches, and marks.
use super::*;

const LATER: &str = "2026-04-05T09:00:00Z";

/// Two mailboxes. The second has a message with the same ID as one of the
/// first, which no action may ever mix up.
fn two_mailboxes() -> View {
    let mut filed = message("Launch notes", "Zoe", "2026-03-03T09:00:00Z", "<b@x>", "");
    filed["folder"] = json!("Archive");
    let mut v = View::new(
        false,
        &[
            ("a", message("Launch plan", "Ann", "2026-03-01T09:00:00Z", "<a@x>", "")),
            ("b", filed),
            ("c", message("Lunch", "Ann", "2026-04-02T09:00:00Z", "<c@x>", "")),
        ],
    );
    let folders: Vec<Value> =
        ["inbox", "trash"].iter().map(|r| json!({"id":title(r),"name":title(r),"role":r})).collect();
    v.store.save_config("z", &json!({"id":"z","email":"work@y.test","provider":"imap","folders":folders})).unwrap();
    v.store.ingest("z", "a", message("Launch party", "Sam", LATER, "<z@y>", ""), &[]).unwrap();
    v.store.ingest("z", "e", message("Other", "Sam", LATER, "<e@y>", ""), &[]).unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.w.accounts.len(), 2);
    v
}
fn find(v: &mut View, scope: &str, query: &str) {
    v.ui.set_search_scope(scope.into());
    v.ui.set_search(query.into());
    v.w.search(&v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
}
fn titles(v: &View) -> Vec<String> {
    v.w.entries.iter().map(|e| e.title.clone()).collect()
}

#[test]
fn old_alert_opens_only_its_original_message_even_with_colliding_mailbox_ids() {
    let mut v = two_mailboxes();
    let target = crate::alerts::Target {
        account: "z".into(),
        folder: "Inbox".into(),
        id: "a".into(),
    };
    let work = v.w.accounts.iter().position(|a| a.id == "z").unwrap();
    v.w.switch_account(work, &v.ui).unwrap();
    let home = v.w.accounts.iter().position(|a| a.id == "a").unwrap();
    v.w.switch_account(home, &v.ui).unwrap();
    let reads = std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let received = reads.clone();
    v.ui.set_auto_read(true);
    v.ui.on_queue_read(move |account, id| {
        received
            .borrow_mut()
            .push((account.to_string(), id.to_string()));
        true
    });
    v.w.open_alert(work, &target, false, &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.ui.get_subject(), "Launch party");
    assert_eq!(*reads.borrow(), vec![("z".to_owned(), "a".to_owned())]);
}

#[test]
fn results_of_every_mailbox_are_one_list_and_only_open_in_their_own() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    let first = v.w.current().id.clone();
    find(&mut v, "All mailboxes", "launch");
    assert_eq!(titles(&v), ["Launch party", "Launch notes", "Launch plan"]);
    assert!(v.w.entries[0].preview.contains("work@y.test"));
    let marks: Vec<bool> = v.ui.get_rows().iter().map(|r| r.mailbox >= 0).collect();
    assert_eq!(marks, [true, false, false]);
    // The foreign result only offers a detached reader. It stays unselected.
    assert_eq!(v.w.current().id, first);
    assert_eq!(v.w.selected_id(), "");
    assert_eq!(v.w.row_context(0), ["Open in new window"]);
    assert!(v.w.row_quick_action(0, "Trash", &v.ui).unwrap().is_none());
    v.command("Select all").unwrap();
    v.run(Lane::Detail);
    assert_eq!(v.w.selected_count(), 2);
    let job = v.command("Trash").unwrap().unwrap();
    assert!(!job.to_string().contains("\\u0001"), "{job}");
    v.w.pick(1, &v.ui).unwrap();
    v.run(Lane::Detail);
    v.w.pick_with(0, true, false, &v.ui).unwrap();
    assert_eq!(v.w.selected_count(), 1);
    // Nor by its check box, and it cannot be dragged to a folder.
    v.w.tick_row(0, false, &v.ui).unwrap();
    v.w.tick_row(0, true, &v.ui).unwrap();
    assert_eq!(v.w.selected_count(), 1);
    v.w.begin_row_drag(0, &v.ui);
    assert!(v.w.row_drag.is_none());

    // Opened, its mailbox is shown with the same results.
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.w.row_context(0).is_empty(), "the list is still on its way");
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.w.current().id, "z");
    assert_eq!(v.w.selected_id(), "a");
    assert_eq!(v.ui.get_subject(), "Launch party");
    assert_eq!(v.ui.get_search(), "launch");
    assert_eq!(titles(&v), ["Launch party", "Launch notes", "Launch plan"]);
    let job = v.command("Trash").unwrap().unwrap();
    crate::jobs::execute(&v.store, "z", job).unwrap();
    assert_eq!(v.store.record("z", "Mail", "a").unwrap()["folder"], "Trash");
    assert_eq!(v.store.record(&first, "Mail", "a").unwrap()["folder"], "Inbox");
}

#[test]
fn pages_of_every_mailbox_neither_skip_nor_repeat() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    let first = v.w.current().id.clone();
    for i in 0..70 {
        let at = |s: usize| format!("2026-05-01T{:02}:{:02}:0{s}Z", i / 60, i % 60);
        v.store.ingest(&first, &format!("m{i}"), message(&format!("news {i} here"), "Ann", &at(1), &format!("<m{i}@x>"), ""), &[]).unwrap();
        v.store.ingest("z", &format!("m{i}"), message(&format!("news {i} there"), "Sam", &at(2), &format!("<m{i}@y>"), ""), &[]).unwrap();
    }
    find(&mut v, "All mailboxes", "news");
    let mut seen = titles(&v);
    for _ in 0..2 {
        assert!(v.ui.get_has_next());
        v.command("Next page").unwrap();
        v.run(Lane::List);
        v.run(Lane::Detail);
        seen.extend(titles(&v));
    }
    assert!(!v.ui.get_has_next());
    let want: Vec<String> = (0..70).rev().flat_map(|i| [format!("news {i} there"), format!("news {i} here")]).collect();
    assert_eq!(seen, want);
    // Opening a result on a later page keeps the page.
    let i = v.w.entries.iter().position(|e| !e.mailbox.is_empty()).unwrap();
    let title = v.w.entries[i].title.clone();
    v.w.pick(i, &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.w.page, 2);
    assert_eq!(v.ui.get_subject(), title);
}

#[test]
fn a_folder_is_searched_with_those_under_it() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    let id = v.w.current().id.clone();
    let mut config = v.store.config(&id).unwrap();
    let list = config["folders"].as_array_mut().unwrap();
    for folder in ["Work", "Work/Plans", "Work/Plans/Old", "Workshop"] {
        list.push(json!({"id":folder,"name":folder,"role":""}));
    }
    v.store.save_config(&id, &config).unwrap();
    for (i, folder) in ["Work", "Work/Plans", "Work/Plans/Old", "Workshop"].iter().enumerate() {
        let mut m = message(&format!("Draft {i}"), "Ann", &format!("2026-06-0{}T09:00:00Z", i + 1), &format!("<w{i}@x>"), "");
        m["folder"] = json!(folder);
        v.store.ingest(&id, &format!("w{i}"), m, &[]).unwrap();
    }
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    v.w.folder = "Work".into();
    find(&mut v, "This folder", "draft");
    assert_eq!(v.rows(), ["w0"]);
    find(&mut v, "With subfolders", "draft");
    assert_eq!(v.rows(), ["w2", "w1", "w0"]);
    assert_eq!(v.w.entries[1].folder, "Work/Plans");
    find(&mut v, "All folders", "draft");
    assert_eq!(v.rows(), ["w3", "w2", "w1", "w0"]);
}

#[test]
fn a_label_is_searched_with_those_below_it() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    let id = v.w.current().id.clone();
    let mut config = v.store.config(&id).unwrap();
    let list = config["folders"].as_array_mut().unwrap();
    for label in ["Work", "Work/Plans", "Workshop"] {
        list.push(json!({"id":label,"name":label,"role":"label","virtual":true}));
    }
    v.store.save_config(&id, &config).unwrap();
    for (i, labels) in [json!(["Work"]), json!(["Work", "Work/Plans"]), json!(["Work/Plans"]), json!(["Workshop"])].into_iter().enumerate() {
        let mut m = message(&format!("Draft {i}"), "Ann", &format!("2026-06-0{}T09:00:00Z", i + 1), &format!("<w{i}@x>"), "");
        m["categories"] = labels;
        v.store.ingest(&id, &format!("w{i}"), m, &[]).unwrap();
    }
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    v.w.folder = "Work".into();
    find(&mut v, "This folder", "draft");
    assert_eq!(v.rows(), ["w1", "w0"]);
    find(&mut v, "With subfolders", "draft");
    assert_eq!(v.rows(), ["w2", "w1", "w0"]);
}

#[test]
fn a_cleared_search_goes_back_to_where_it_began() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    let first = v.w.current().id.clone();
    v.w.folder = "Archive".into();
    v.w.navigate("Mail", &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    find(&mut v, "All mailboxes", "launch");
    v.w.pick(0, &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.w.current().id, "z");
    find(&mut v, "All mailboxes", "");
    assert_eq!((v.w.current().id.clone(), v.w.folder.as_str()), (first, "Archive"));
    assert_eq!(titles(&v), ["Launch notes"]);
    // A saved search leads back too. A folder chosen meanwhile is kept.
    v.w.folder = "@outbox".into();
    v.w.open_saved_search(0, &v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(v.w.folder, "Inbox");
    v.w.shortcut("Clear search", &v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(v.w.folder, "@outbox");
    v.w.open_saved_search(0, &v.ui).unwrap();
    v.w.folder = "Archive".into();
    v.w.navigate("Mail", &v.ui).unwrap();
    find(&mut v, "This folder", "launch");
    find(&mut v, "This folder", "");
    assert_eq!(v.w.folder, "Archive");
}

#[test]
fn what_is_not_known_yet_is_said_beside_the_results() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    let mut m = message("Drawings", "Ann", "2026-06-01T09:00:00Z", "<d@x>", "");
    m["hasAttachments"] = json!(true);
    let id = v.w.current().id.clone();
    v.store.ingest(&id, "d", m, &[]).unwrap();
    let notes = |v: &View| (v.ui.get_search_sizes_unknown(), v.ui.get_search_files_unknown(), v.ui.get_search_incomplete());
    find(&mut v, "All folders", "size:>5mb");
    assert_eq!((v.rows().len(), notes(&v)), (0, (true, false, false)));
    find(&mut v, "All mailboxes", "filename:roof");
    assert_eq!((v.rows().len(), notes(&v)), (0, (false, true, false)));
    find(&mut v, "All folders", "drawings");
    assert_eq!((v.rows().len(), notes(&v)), (1, (false, false, false)));
}

#[test]
fn a_word_inside_an_attachment_is_marked_in_the_result() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    let mut m = message("Schedule", "Ann", "2026-06-01T09:00:00Z", "<f@x>", "");
    m["hasAttachments"] = json!(true);
    m["attachments"] = json!([{"name":"plan.txt","contentBytes":"cG90dGVyeSBvbiBUdWVzZGF5"}]);
    m["policyEvidenceVersion"] = json!(crate::pictures::POLICY_EVIDENCE_VERSION);
    let id = v.w.current().id.clone();
    v.store.ingest(&id, "f", m, &[]).unwrap();
    find(&mut v, "All folders", "pottery");
    assert_eq!((v.rows().len(), v.ui.get_search_files_unread()), (0, true));
    let plain = |_: crate::viewers::Kind, _: &str, bytes: Vec<u8>| Ok((String::from_utf8(bytes).unwrap(), crate::viewers::reading::Rest::All));
    crate::file_search::round(&|| Some(&v.store), &plain, &|| (), &|| false).unwrap();
    find(&mut v, "All folders", "");
    find(&mut v, "All folders", "pottery");
    assert_eq!((v.rows().len(), v.ui.get_search_files_unread()), (1, false));
    let row = |v: &View| v.ui.get_rows().row_data(0).unwrap();
    let shown = |v: &View| crate::bidi::strip_bidi_controls(&row(v).preview).to_string();
    // The folder is named only where more than one is searched.
    assert_eq!(shown(&v), "In Inbox · In plan.txt: pottery on Tuesday");
    assert!(row(&v).marked);
    assert_eq!(row(&v).badge_preview, "In plan.txt: pottery on Tuesday");
    assert!(row(&v).source_folder.contains("Inbox"));
    find(&mut v, "This folder", "pottery");
    assert_eq!((v.rows().len(), shown(&v).as_str()), (1, "In plan.txt: pottery on Tuesday"));
}

#[test]
fn searches_are_saved_renamed_run_and_deleted() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    let names = |v: &View| v.ui.get_saved_searches().iter().map(|s| crate::bidi::strip_bidi_controls(&s)).collect::<Vec<_>>();
    assert_eq!(names(&v), ["Unread mail", "Large mail"]);
    let save = |v: &mut View, name: &str| {
        v.command("Save search").unwrap();
        assert_eq!(v.ui.get_form(), "Save search");
        v.w.fields[0].value = name.into();
        v.w.submit("Save", &v.ui).unwrap();
        v.run(Lane::List);
        v.run(Lane::Detail);
    };
    find(&mut v, "All folders", "from:zoe launch");
    save(&mut v, "  From   Zoe ");
    assert_eq!(names(&v), ["Unread mail", "Large mail", "From Zoe"]);
    assert_eq!(v.ui.get_saved_search_at(), 2);
    find(&mut v, "This folder", "launch");
    assert_eq!(v.ui.get_saved_search_at(), -1);
    save(&mut v, "Launch here");

    // Kept on disk, and removed with the mailbox.
    let id = v.w.current().id.clone();
    let text = v.w.searches_save.pop().unwrap();
    let (account, list): (String, Vec<crate::store::SavedSearch>) =
        serde_json::from_str(text.strip_prefix("saved-searches:").unwrap()).unwrap();
    assert_eq!(account, id);
    v.store.save_searches(&account, &list).unwrap();
    assert_eq!(v.store.saved_searches(&id).unwrap(), list);
    assert_eq!((list[1].scope.as_str(), list[1].folder.as_str()), ("This folder", "Inbox"));

    v.w.folder = "Archive".into();
    v.w.open_saved_search(3, &v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(v.rows(), ["a"]);
    assert_eq!(v.w.folder, "Inbox");
    v.w.open_saved_search(2, &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.rows(), ["b"]);

    // The ready-made ones have no menu. The others are renamed and deleted.
    assert!(v.w.folder_context("saved:0").is_empty());
    assert_eq!(v.w.folder_context("saved:2").len(), 2);
    v.w.folder_command("Rename", &v.ui).unwrap();
    assert_eq!(v.w.fields[0].value, "From Zoe");
    v.w.fields[0].value = "launch HERE".into();
    assert!(v.w.submit("Save", &v.ui).is_err(), "the name is taken");
    v.w.fields[0].value = "Zoe".into();
    v.w.submit("Save", &v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(names(&v), ["Unread mail", "Large mail", "Zoe", "Launch here"]);
    v.w.folder_key("saved:2", "Delete", &v.ui).unwrap();
    assert_eq!(names(&v), ["Unread mail", "Large mail", "Launch here"]);
    // Undo puts it back in its place, and then belongs to the mail again.
    assert!(v.ui.get_show_undo());
    assert!(v.command("Undo").unwrap().is_none());
    assert_eq!(names(&v), ["Unread mail", "Large mail", "Zoe", "Launch here"]);
    assert_eq!(v.command("Undo").unwrap().unwrap()["op"], "undo-mail");
    v.w.folder_key("saved:2", "Delete", &v.ui).unwrap();
    // Another mailbox has its own.
    v.w.switch_account(1, &v.ui).unwrap();
    assert_eq!(names(&v), ["Unread mail", "Large mail"]);
    // Undo is still about the search deleted last, not about older mail here.
    assert!(v.command("Undo").unwrap().is_none());
    assert!(!v.ui.get_show_undo());
    assert_eq!(names(&v), ["Unread mail", "Large mail"]);
    v.w.switch_account(0, &v.ui).unwrap();
    assert_eq!(names(&v), ["Unread mail", "Large mail", "Zoe", "Launch here"]);
}

#[test]
fn what_a_search_found_is_marked_in_the_rows_and_the_message() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    assert!(v.ui.get_rows().iter().all(|r| !r.marked));
    assert!(!v.ui.get_rich());
    find(&mut v, "This folder", "plan");
    assert_eq!(v.rows(), ["a"]);
    assert!(v.ui.get_rows().iter().all(|r| r.marked));
    assert_eq!(v.w.selected_id(), "a");
    assert!(v.ui.get_rich(), "the plain text is shown with its marks");
    find(&mut v, "This folder", "");
    assert!(v.ui.get_rows().iter().all(|r| !r.marked));
    let at = v.rows().iter().position(|id| id == "a").unwrap();
    v.w.pick(at, &v.ui).unwrap();
    v.run(Lane::Detail);
    assert!(!v.ui.get_rich());
}

#[test]
fn a_click_on_marked_words_opens_the_row() {
    use slint::platform::{update_timers_and_animations, PointerEventButton, WindowEvent};
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    find(&mut v, "All folders", "launch");
    assert_eq!(v.rows(), ["b", "a"]);
    let clicked = Rc::new(std::cell::Cell::new(-1));
    let seen = clicked.clone();
    v.ui.on_select_row(move |i| seen.set(i));
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    update_timers_and_animations();
    let row = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow").nth(1).unwrap();
    // The sender, the subject and the preview are one under another.
    for y in [0.3, 0.5, 0.75] {
        clicked.set(-1);
        let at = row.absolute_position();
        let position = slint::LogicalPosition::new(at.x + row.size().width / 3., at.y + row.size().height * y);
        v.ui.window().dispatch_event(WindowEvent::PointerMoved { position });
        v.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        v.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        update_timers_and_animations();
        assert_eq!(clicked.get(), 1, "at {y}");
    }
    v.ui.hide().unwrap();
}

/// A search of bodies, folders and mailboxes over 200,000 messages. The times
/// are far above what an ordinary computer needs.
#[test]
#[cfg_attr(debug_assertions, ignore = "times an optimized build")]
fn searches_of_two_hundred_thousand_messages_stay_quick() {
    use crate::{reader::search, search::Reach, store::Start};
    use std::time::{Duration, Instant};
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let folders = json!([{"id":"Inbox","name":"Inbox","role":"inbox"},{"id":"Work","name":"Work","role":""},
        {"id":"Work/Old","name":"Work/Old","role":""}]);
    for id in ["a", "z"] {
        s.save_config(id, &json!({"id":id,"email":format!("{id}@x.test"),"provider":"imap","folders":folders})).unwrap();
    }
    let n = 200_000usize;
    let mail = |i: usize| {
        let date = chrono::DateTime::from_timestamp(1_700_000_000 + i as i64 * 60, 0).unwrap().to_rfc3339();
        let rare = if i % 20_000 == 7 { "الميزانيّة السنوية zebra" } else { "nothing to see" };
        json!({"folder":(["Inbox", "Work", "Work/Old"][i % 3]),"subject":format!("Report {i}"),"isRead":!i.is_multiple_of(5),"categories":[],
            "from":{"emailAddress":{"name":format!("Person {}", i % 900),"address":format!("p{}@x.test", i % 900)}},
            "body":{"content":format!("Hello, the weekly numbers of team {} are in the file. {}{rare}", i % 77, "Many thanks for reading. ".repeat(12))},
            "receivedDateTime":date})
    };
    for chunk in (0..n).collect::<Vec<_>>().chunks(10_000) {
        let account = if chunk[0] < n / 2 { "a" } else { "z" };
        s.ingest_many(account, chunk.iter().map(|&i| (format!("m{i:06}"), mail(i))).collect()).unwrap();
    }
    let accounts = s.accounts().unwrap();
    for (query, reach, hits) in [
        ("zebra", Reach::Everywhere, 10),
        ("الميزانية", Reach::Everywhere, 10),
        ("zebra", Reach::Mailbox, 5),
        ("zebra", Reach::Below, 3),
        ("weekly numbers", Reach::Everywhere, crate::store::PAGE + 1),
        ("is:unread", Reach::Everywhere, crate::store::PAGE + 1),
        ("zebra OR subject:\"report 199999\"", Reach::Everywhere, 11),
        ("nowhereatall", Reach::Everywhere, 0),
    ] {
        let ask = search::Ask { account: "a", folder: "Work", query, label: false, reach, page: 0, sort: Default::default() };
        let start = Instant::now();
        let (rows, partial) = search::mail(&s, &accounts, &ask, Start::Page(0), &|| false).unwrap();
        let took = start.elapsed();
        println!("{query:?} {reach:?}: {} in {took:?}", rows.len());
        assert_eq!(rows.len(), hits, "{query} {reach:?}");
        assert!(!partial.any());
        assert!(took < Duration::from_secs(5), "{query} {reach:?} took {took:?}");
    }
}

#[test]
fn combined_inbox_keyboard_opens_the_owner_and_preserves_the_other_copy() {
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let mut v = two_mailboxes();
        v.w.conversations = true;
        v.w.shortcut("All inboxes", &v.ui).unwrap();
        v.run(Lane::List);
        v.run(Lane::Detail);
        assert!(v.ui.get_combined_inbox());
        assert_eq!(v.ui.get_heading(), crate::i18n::tr("All inboxes"));
        assert_eq!(
            v.ui.get_combined_unread(),
            v.ui.get_account_unread().iter().sum::<i32>()
        );
        assert_eq!(
            titles(&v),
            ["Launch party", "Other", "Lunch", "Launch plan"]
        );
        assert!(v.w.entries[0].preview.contains("work@y.test"));
        v.w.shortcut("First item", &v.ui).unwrap();
        v.run(Lane::List);
        v.run(Lane::Detail);
        assert_eq!(v.w.current().id, "z");
        assert_eq!(v.w.selected_id(), "a");
        assert!(v.ui.get_combined_inbox());
        let job = v.command("Trash").unwrap().unwrap();
        crate::jobs::execute(&v.store, &v.w.current().id, job).unwrap();
        assert_eq!(v.store.record("z", "Mail", "a").unwrap()["folder"], "Trash");
        assert_eq!(v.store.record("a", "Mail", "a").unwrap()["folder"], "Inbox");
        v.w.switch_account(0, &v.ui).unwrap();
        assert!(!v.ui.get_combined_inbox());
    }
}

#[test]
fn combined_page_boundary_breaks_identical_date_and_id_ties_by_account() {
    let mut v = two_mailboxes();
    for i in 0..crate::store::PAGE - 1 {
        let id = format!("new{i}");
        v.store
            .ingest(
                "a",
                &id,
                message(&id, "Ann", "2026-09-02T09:00:00Z", &format!("<{id}@x>"), ""),
                &[],
            )
            .unwrap();
    }
    for account in ["a", "z"] {
        v.store
            .ingest(
                account,
                "tie",
                message(
                    account,
                    "Ann",
                    "2026-09-01T09:00:00Z",
                    &format!("<tie@{account}>"),
                    "",
                ),
                &[],
            )
            .unwrap();
    }
    v.command("All inboxes").unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(titles(&v).last().unwrap(), "a");
    v.command("Next page").unwrap();
    v.run(Lane::List);
    assert_eq!(titles(&v)[0], "z");
}

#[test]
fn combined_reply_archive_and_move_use_the_opened_account() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    let mut config = v.store.config("z").unwrap();
    config["folders"].as_array_mut().unwrap().push(json!({
        "id":"WorkArchive", "name":"Filed", "role":"archive"
    }));
    v.store.save_config("z", &config).unwrap();
    v.command("All inboxes").unwrap();
    v.run(Lane::List);
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.command("Reply").is_err());
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.w.current().id, "z");
    for command in ["Archive", "Recent WorkArchive"] {
        let job = v.command(command).unwrap().unwrap();
        assert_eq!(job["id"], "a");
        assert_eq!(job["body"]["value"], "WorkArchive");
    }
    v.command("Reply").unwrap();
    assert_eq!(v.w.current().email, "work@y.test");
    assert_eq!(v.w.form_value(0), "sam@x.test");
    assert_eq!(v.w.draft_base["replySource"], "a");
}

#[test]
fn detached_readers_keep_their_mailbox_even_with_identical_message_ids() {
    let mut v = two_mailboxes();
    find(&mut v, "All mailboxes", "launch");
    let work = v.w.window_target(0).unwrap();
    let personal = v.w.window_target(2).unwrap();
    assert_eq!(work.id, personal.id);
    assert_ne!(work.account, personal.account);
    let first = crate::MessageWindow::new().unwrap();
    let second = crate::MessageWindow::new().unwrap();
    let (first_heading, first_cards) = work.load(&v.store).unwrap();
    let (second_heading, second_cards) = personal.load(&v.store).unwrap();
    let (owner, job) = work.request(&work.id, "mark read");
    let owner = owner.to_owned();
    crate::message_window::populate(&first, work, first_heading, first_cards);
    crate::message_window::populate(&second, personal, second_heading, second_cards);
    let other = v.w.accounts.iter().position(|a| a.id == "z").unwrap();
    v.w.switch_account(other, &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(first.get_heading(), "Launch party");
    assert_eq!(second.get_heading(), "Launch plan");
    assert!(first.get_letters().row_data(0).unwrap().text.contains("Sam"));
    assert!(second.get_letters().row_data(0).unwrap().text.contains("Ann"));
    first.invoke_command(0, "collapse".into());
    assert!(!first.get_letters().row_data(0).unwrap().open);
    assert!(second.get_letters().row_data(0).unwrap().open);
    first.invoke_command(0, "expand".into());
    assert!(first.get_letters().row_data(0).unwrap().open);
    crate::jobs::execute(&v.store, &owner, job).unwrap();
    assert_eq!(v.store.record("z", "Mail", "a").unwrap()["isRead"], true);
    assert_eq!(v.store.record("a", "Mail", "a").unwrap()["isRead"], false);
}

#[test]
fn scope_keys_people_and_partial_results_follow_the_current_search() {
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let mut v = two_mailboxes();
        let account = v.w.current().id.clone();
        v.store
            .save_item(
                "z",
                "people",
                json!({"displayName":"سارة 42", "emailAddresses":[{"address":"sara42@example.test"}]}),
            )
            .unwrap();
        find(&mut v, "This folder", "سارة");
        assert!(v.ui.get_search_partial());
        assert_eq!(v.ui.get_search_people().row_count(), 0);
        for scope in ["With subfolders", "All folders", "All mailboxes"] {
            v.w.shortcut("Next search scope", &v.ui).unwrap();
            v.run(Lane::List);
            v.run(Lane::Detail);
            assert_eq!(v.ui.get_search_scope(), scope);
            assert_eq!(v.ui.get_search(), "سارة");
        }
        assert!(v.ui.get_search_partial());
        assert_eq!(v.ui.get_search_people().row_count(), 1);
        let label = v.ui.get_search_people().row_data(0).unwrap();
        assert!(label.contains("سارة 42") && label.contains("sara42@example.test"));
        v.w.filter_choice("Person:sara42@example.test", &v.ui).unwrap();
        v.run(Lane::List);
        assert_eq!(v.ui.get_search(), "participants:sara42@example.test");
        assert_eq!(v.ui.get_search_people().row_count(), 0);
        v.store
            .folder_coverage(&account, "Inbox", &json!({"read":true}))
            .unwrap();
        find(&mut v, "This folder", "launch");
        assert!(!v.ui.get_search_partial());
        assert!(v
            .store
            .set_scan_if_gen(&account, "Inbox", &json!({"remaining":42}), 0)
            .unwrap());
        find(&mut v, "This folder", "plan");
        assert!(v.ui.get_search_partial());
        assert_eq!(v.command("Refresh").unwrap().unwrap(), json!({"op":"sync"}));
        v.w.shortcut("Save search", &v.ui).unwrap();
        assert_eq!(v.ui.get_form(), "Save search");
    }
}

#[test]
fn a_message_of_another_mailbox_opens_inside_its_conversation() {
    let mut v = two_mailboxes();
    v.store.index_conversations().unwrap();
    v.store
        .ingest(
            "z",
            "f",
            message(
                "Re: Launch party",
                "Lee",
                "2026-04-06T09:00:00Z",
                "<f@y>",
                "<z@y>",
            ),
            &[],
        )
        .unwrap();
    v.w.conversations = true;
    v.w.shortcut("All inboxes", &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    let top = v.w.entries.iter().position(|e| e.count == 2).unwrap();
    assert_eq!(v.w.entries[top].mailbox, "z");
    v.w.pick(top, &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    let children = |v: &View| v.w.entries.iter().filter(|e| e.child).count();
    assert_eq!(children(&v), 2);
    let child = v.w.entries[top + 2].clone();
    assert!(child.child);
    let id = crate::reader::search::message_id(&child.id).to_owned();
    v.w.pick(top + 2, &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.w.current().id, "z");
    assert_eq!(v.w.selected_id(), id);
    assert!(v.ui.get_combined_inbox());
    assert_eq!(v.w.expanded, child.group_key());
    assert_eq!(children(&v), 2, "its conversation stays open");
    // The reader has the whole conversation too.
    assert_eq!(v.w.selected["thread"].as_array().unwrap().len(), 2);
    // New mail lists it again, still open.
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    assert_eq!(children(&v), 2);
}

#[test]
fn a_conversation_found_in_another_folder_is_changed_where_it_is() {
    let mut v = two_mailboxes();
    v.store.index_conversations().unwrap();
    let mut reply = message(
        "Re: Launch notes",
        "Lee",
        "2026-03-04T09:00:00Z",
        "<d@x>",
        "<b@x>",
    );
    reply["folder"] = json!("Archive");
    v.store.ingest("a", "d", reply, &[]).unwrap();
    v.w.conversations = true;
    find(&mut v, "All folders", "launch");
    assert_eq!(v.w.folder, "Inbox");
    let top = v.w.entries.iter().position(|e| e.count == 2).unwrap();
    assert_eq!(v.w.entries[top].folder, "Archive");
    v.w.pick(top, &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    let mut jobs = vec![];
    for action in ["Toggle star", "Recent Trash"] {
        jobs.push(v.command(action).unwrap().unwrap());
    }
    v.command("Move").unwrap();
    v.w.fields[0].value = "Trash".into();
    v.w.fields[0].value_key = "Trash".into();
    jobs.push(v.w.submit("Apply", &v.ui).unwrap().unwrap());
    for job in &jobs {
        assert_eq!(job["op"], "conversation", "{job}");
        assert_eq!(job["body"]["folder"], "Archive", "{job}");
        assert_eq!(job["body"]["messages"], json!(["d", "b"]), "{job}");
    }
    let done = crate::jobs::execute(&v.store, "a", jobs.pop().unwrap()).unwrap();
    assert_eq!(done["messages"], 2);
    for id in ["b", "d"] {
        assert_eq!(v.store.record("a", "Mail", id).unwrap()["folder"], "Trash");
    }
}

#[test]
fn a_search_on_the_server_ends_when_mail_is_left() {
    let mut v = two_mailboxes();
    for section in ["Calendar", "People", "Tasks"] {
        v.w.navigate("Mail", &v.ui).unwrap();
        v.run(Lane::List);
        let running = v.w.begin_server_search(&v.ui);
        // New mail lists the same view again.
        v.w.refresh(&v.ui).unwrap();
        assert!(!running.is_cancelled());
        assert!(v.ui.get_server_search_busy());
        v.w.navigate(section, &v.ui).unwrap();
        assert!(running.is_cancelled(), "{section}");
        assert!(!v.ui.get_server_search_busy(), "{section}");
    }
}

#[test]
fn an_incomplete_search_on_the_server_does_not_say_that_there_is_no_more() {
    use crate::provider::online::Found;
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let v = two_mailboxes();
        let none = crate::i18n::tr("The server has no more mail that matches.");
        let shown = |partial: bool| {
            v.w.begin_server_search(&v.ui);
            let mut found = Found {
                asked: 1,
                ..Default::default()
            };
            found.count(&json!({"hits":0,"added":0,"partial":partial}), false);
            super::super::server_search::end(&found, &v.ui);
            assert!(!v.ui.get_server_search_busy());
            v.ui.get_server_search_note().to_string()
        };
        assert_eq!(shown(false), none);
        let partial = shown(true);
        assert!(!partial.contains(none), "{partial}");
        assert!(
            partial.contains(crate::i18n::tr("Some folders could not be searched.")),
            "{partial}"
        );
    }
}
