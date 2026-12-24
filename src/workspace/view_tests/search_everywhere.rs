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
    v.store.note_all_whole("z");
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
fn results_of_every_mailbox_are_one_list_and_only_open_in_their_own() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    let first = v.w.current().id.clone();
    find(&mut v, "All mailboxes", "launch");
    assert_eq!(titles(&v), ["Launch party", "Launch notes", "Launch plan"]);
    assert!(v.w.entries[0].preview.contains("work@y.test"));
    let marks: Vec<bool> = v.ui.get_rows().iter().map(|r| r.mailbox >= 0).collect();
    assert_eq!(marks, [true, false, false]);
    // It is not opened by itself, and nothing acts on it.
    assert_eq!(v.w.current().id, first);
    assert_eq!(v.w.selected_id(), "");
    assert!(v.w.row_context(0).is_empty());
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
    let id = v.w.current().id.clone();
    v.store.ingest(&id, "f", m, &[]).unwrap();
    find(&mut v, "All folders", "pottery");
    assert_eq!((v.rows().len(), v.ui.get_search_files_unread()), (0, true));
    let plain = |_: crate::viewers::Kind, _: &str, bytes: Vec<u8>| Ok((String::from_utf8(bytes).unwrap(), false));
    crate::file_search::round(&|| Some(&v.store), &plain, &|| (), &|| false).unwrap();
    find(&mut v, "All folders", "");
    find(&mut v, "All folders", "pottery");
    assert_eq!((v.rows().len(), v.ui.get_search_files_unread()), (1, false));
    let row = |v: &View| v.ui.get_rows().row_data(0).unwrap();
    let shown = |v: &View| crate::bidi::strip_bidi_controls(&row(v).preview).to_string();
    // The folder is named only where more than one is searched.
    assert_eq!(shown(&v), "In Inbox · In plan.txt: pottery on Tuesday");
    assert!(row(&v).marked);
    find(&mut v, "This folder", "pottery");
    assert_eq!((v.rows().len(), shown(&v).as_str()), (1, "In plan.txt: pottery on Tuesday"));
}

#[test]
fn people_stand_above_the_results_and_one_shows_the_mail_with_them() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    let mut sent = message("Reply", "Me", "2026-06-01T09:00:00Z", "<s@x>", "");
    sent["toRecipients"] = json!([{"emailAddress":{"name":"Ann","address":"ann@x.test"}}]);
    let id = v.w.current().id.clone();
    v.store.ingest(&id, "s", sent, &[]).unwrap();
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    let shown = |v: &View| -> Vec<String> {
        slint::platform::update_timers_and_animations();
        i_slint_backend_testing::ElementHandle::find_by_element_type_name(&v.ui, "PersonFound")
            .map(|e| e.accessible_label().unwrap_or_default().to_string())
            .collect()
    };
    find(&mut v, "This folder", "ann");
    let people = shown(&v);
    assert_eq!(people.len(), 1, "{people:?}");
    assert!(people[0].contains("Ann") && people[0].contains("ann@x.test"), "{people:?}");
    // The button asks for the person of its row.
    let asked = Rc::new(std::cell::RefCell::new(vec![]));
    let heard = asked.clone();
    v.ui.on_search_hint(move |what, i| heard.borrow_mut().push((what.to_string(), i)));
    i_slint_backend_testing::ElementHandle::find_by_element_type_name(&v.ui, "PersonFound")
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    assert!(asked.borrow().contains(&("person".to_owned(), 0)), "{:?}", asked.borrow());
    v.w.pick_person(0, &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.ui.get_search(), "participants:ann@x.test");
    assert_eq!(v.ui.get_search_scope(), "All folders");
    assert_eq!(titles(&v), ["Reply", "Lunch", "Launch plan"]);
    assert!(shown(&v).is_empty());
    // A search that fails or is cleared leaves none behind.
    find(&mut v, "All folders", "ann");
    assert_eq!(shown(&v).len(), 1);
    find(&mut v, "All folders", "is:nothing");
    assert!(shown(&v).is_empty());
    find(&mut v, "All folders", "");
    assert!(shown(&v).is_empty());
    v.ui.hide().unwrap();
}

#[test]
fn a_long_name_leaves_the_address_of_a_person_in_view() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = two_mailboxes();
    let name = "Ann from the Helpful Support Team of Your Bank ".repeat(6);
    let mut mail = message("Hello", name.trim(), "2026-06-01T09:00:00Z", "<l@x>", "");
    mail["from"]["emailAddress"]["address"] = json!("someone.unknown@example.test");
    let id = v.w.current().id.clone();
    v.store.ingest(&id, "l", mail, &[]).unwrap();
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    find(&mut v, "All folders", "helpful");
    for rtl in [false, true] {
        v.ui.set_rtl(rtl);
        v.ui.global::<crate::Dir>().set_rtl(rtl);
        slint::platform::update_timers_and_animations();
        let one = |id: &str| i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, id).next().unwrap();
        let [line, name, address] = ["PersonLine::line", "PersonLine::name", "PersonLine::address"].map(one);
        let (w, n, a) = (line.size().width, name.size().width, address.size().width);
        assert!(a >= 120. && n > 30. && n + a <= w, "{w}: name {n}, address {a}");
        let (first, last) = if rtl { (&address, &name) } else { (&name, &address) };
        assert!(first.absolute_position().x + first.size().width <= last.absolute_position().x);
    }
    v.ui.hide().unwrap();
}

fn focus_search_box(v: &View) {
    use slint::platform::{PointerEventButton, WindowEvent};
    v.ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    if !v.ui.get_search_focused() {
        let search = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::search-input").next().unwrap();
        let (at, size) = (search.absolute_position(), search.size());
        let position = slint::LogicalPosition::new(at.x + size.width / 2., at.y + size.height / 2.);
        v.ui.window().dispatch_event(WindowEvent::PointerPressed { position, button: PointerEventButton::Left });
        v.ui.window().dispatch_event(WindowEvent::PointerReleased { position, button: PointerEventButton::Left });
        slint::platform::update_timers_and_animations();
    }
    assert!(v.ui.get_search_focused());
}

#[test]
fn the_domain_of_a_person_is_never_cut_away() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let bank = "security.bank.example.".repeat(12);
    let long_name = "Your Helpful Bank ".repeat(12);
    let addresses = [
        ("a@evil-domain.test".to_owned(), true),
        (format!("{}@evil-domain.test", "security.bank.example.team.".repeat(8).trim_end_matches('.')), true),
        // The end of a domain is what counts.
        (format!("a@{bank}evil-domain.test"), false),
    ];
    for name in [long_name.trim(), ""] {
        let mut whole = None;
        for (address, fits) in &addresses {
            let mut v = two_mailboxes();
            let mut mail = message("Hello", name, "2026-06-01T09:00:00Z", "<l@x>", "");
            mail["from"]["emailAddress"]["address"] = json!(address);
            let id = v.w.current().id.clone();
            v.store.ingest(&id, "l", mail, &[]).unwrap();
            v.ui.show().unwrap();
            v.ui.window().set_size(slint::PhysicalSize::new(1200, 800));
            // Above the results, and among the suggestions under the search box.
            for (place, rtl) in [("result", false), ("result", true), ("suggestion", false), ("suggestion", true)] {
                if place == "result" {
                    find(&mut v, "All folders", "evil");
                } else {
                    find(&mut v, "All folders", "");
                    v.ui.set_search("evil".into());
                    focus_search_box(&v);
                    let people = vec![(name.to_owned(), address.clone())];
                    v.w.hint_people(&id, "evil", people, &v.ui);
                    assert_eq!(v.ui.get_search_hints().row_count(), 1);
                }
                v.ui.set_rtl(rtl);
                v.ui.global::<crate::Dir>().set_rtl(rtl);
                slint::platform::update_timers_and_animations();
                let one = |id: &str| {
                    let e = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, id).next().unwrap();
                    (e.absolute_position().x, e.absolute_position().x + e.size().width)
                };
                let [line, tail, domain] = ["PersonLine::line", "AddressLine::tail", "AddressLine::whole"].map(one);
                let near = |a: f32, b: f32| (a - b).abs() < 1.;
                assert!(tail.0 >= line.0 - 1. && tail.1 <= line.1 + 1., "{address}: {tail:?} in {line:?}");
                assert!(near(domain.1, tail.1), "{address}: its end shows: {domain:?} in {tail:?}");
                assert_eq!(near(domain.0, tail.0), *fits, "{address}: {domain:?} in {tail:?}");
                if *fits {
                    // As wide as for the short address: nothing of it is missing.
                    let width = tail.1 - tail.0;
                    assert!(width > 50. && near(*whole.get_or_insert(width), width), "{address}: {width}");
                }
            }
            v.ui.hide().unwrap();
        }
    }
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

/// What the server says of one mailbox.
fn answer(asked: &Value, found: Value) -> std::result::Result<Value, String> {
    Ok(json!({"token":asked["token"],"found":[found]}))
}
fn hit(remote: &str, subject: &str) -> Value {
    json!({"remote":remote,"folder":"Inbox","subject":subject,"isRead":false,
        "from":{"emailAddress":{"name":"Ann","address":"ann@x.test"}},"receivedDateTime":"2026-02-01T09:00:00Z"})
}

#[test]
fn the_server_is_offered_only_while_mail_is_missing_and_searched_only_when_asked() {
    let mut v = two_mailboxes();
    find(&mut v, "", "launch");
    assert_eq!((v.ui.get_server_search().as_str(), v.ui.get_server_note().as_str()), ("", ""));

    v.store.note_unfinished("a", "Archive");
    find(&mut v, "", "launch");
    assert_eq!(v.ui.get_server_search(), "", "the folder searched is whole");
    v.store.note_unfinished("a", "Inbox");
    find(&mut v, "", "launch");
    assert_eq!(v.ui.get_server_search(), "offer");
    assert!(v.ui.get_server_note().contains("not on this computer yet"));

    let (account, asked) = v.w.search_on_server(&v.ui).unwrap();
    assert_eq!((account.as_str(), asked["query"].as_str(), &asked["accounts"]), ("a", Some("launch"), &json!(["a"])));
    assert_eq!(v.ui.get_server_search(), "searching");
    assert!(v.w.search_on_server(&v.ui).is_none(), "one at a time");
    v.w.server_answered("a", &asked, answer(&asked, json!({"account":"a","hits":[hit("r1", "Launch budget")],"more":false})), &v.ui).unwrap();
    assert_eq!(v.ui.get_server_search(), "done");
    assert!(v.ui.get_server_note().contains("On the server, not on this computer"));
    let plain = crate::bidi::strip_bidi_controls;
    let shown: Vec<_> = v.ui.get_server_mail().iter().map(|m| (plain(&m.sender), plain(&m.subject), m.unread)).collect();
    assert_eq!(shown, [("Ann".to_owned(), "Launch budget".to_owned(), true)]);

    // Another search starts over, and a late answer is not taken for it.
    find(&mut v, "", "lunch");
    assert_eq!(v.ui.get_server_search(), "offer");
    assert_eq!(v.ui.get_server_mail().row_count(), 0);
    v.w.server_answered("a", &asked, answer(&asked, json!({"account":"a","hits":[hit("r1", "Launch budget")]})), &v.ui).unwrap();
    assert_eq!((v.ui.get_server_search().as_str(), v.ui.get_server_mail().row_count()), ("offer", 0));
    find(&mut v, "", "");
    assert_eq!(v.ui.get_server_search(), "");
}

#[test]
fn a_failed_search_on_the_server_says_so_and_can_be_repeated() {
    let mut v = two_mailboxes();
    v.store.note_unfinished("a", "Inbox");
    find(&mut v, "", "launch");
    let failures = [
        (Err("Background workers are busy.".to_owned()), "Background workers are busy."),
        (Ok(json!({"account":"a","error":"No route","offline":true})), "can't reach the mail server"),
        (Ok(json!({"account":"a","error":"Too long","offline":false})), "Too long"),
        (Ok(json!({"account":"a","hits":[],"partly":true})), "refused to search some folders"),
    ];
    for (result, said) in failures {
        let (_, asked) = v.w.search_on_server(&v.ui).unwrap();
        let result = result.and_then(|found| answer(&asked, found));
        v.w.server_answered("a", &asked, result, &v.ui).unwrap();
        assert_eq!(v.ui.get_server_search(), "failed", "{said}");
        assert!(v.ui.get_server_note().contains(said), "{}", v.ui.get_server_note());
    }
    // Nothing new, with or without more to look at.
    for (more, said) in [(true, "already on this computer"), (false, "Nothing more was found")] {
        let (_, asked) = v.w.search_on_server(&v.ui).unwrap();
        v.w.server_answered("a", &asked, answer(&asked, json!({"account":"a","hits":[],"more":more})), &v.ui).unwrap();
        assert_eq!(v.ui.get_server_search(), "done");
        assert!(v.ui.get_server_note().contains(said), "{}", v.ui.get_server_note());
    }
}

#[test]
fn a_message_opened_from_the_server_is_read_even_when_the_list_leaves_it_out() {
    for subject in ["Launch budget", "Figures for the rocket"] {
        let mut v = two_mailboxes();
        v.store.note_unfinished("a", "Inbox");
        find(&mut v, "", "launch");
        let (_, asked) = v.w.search_on_server(&v.ui).unwrap();
        v.w.server_answered("a", &asked, answer(&asked, json!({"account":"a","hits":[hit("r1", subject)]})), &v.ui).unwrap();
        let (account, asked) = v.w.open_from_server(0, &v.ui).unwrap();
        assert_eq!((account.as_str(), &asked["remote"]), ("a", &json!("r1")));
        assert!(v.w.open_from_server(0, &v.ui).is_none(), "asked for once");
        // Refused: it stays in the list, and the reader is told why.
        v.w.server_answered("a", &asked, Err("Gone".into()), &v.ui).unwrap();
        assert!(v.ui.get_status().contains("Gone"));
        assert_eq!(v.ui.get_server_mail().row_count(), 1);

        let (_, asked) = v.w.open_from_server(0, &v.ui).unwrap();
        v.store.ingest("a", "n", message(subject, "Ann", "2026-02-01T09:00:00Z", "<n@x>", ""), &[]).unwrap();
        v.w.server_answered("a", &asked, Ok(json!({"opened":"n"})), &v.ui).unwrap();
        v.run(Lane::List);
        v.run(Lane::Detail);
        assert_eq!(v.w.selected_id, "n", "{subject}");
        assert_eq!(v.ui.get_subject(), subject);
        assert_eq!(v.ui.get_server_mail().row_count(), 0);
        assert_eq!(v.rows().contains(&"n".to_owned()), subject.contains("Launch"));
        // It stays open when the same list is read again.
        v.w.refresh(&v.ui).unwrap();
        v.run(Lane::List);
        v.run(Lane::Detail);
        assert_eq!((v.w.selected_id.as_str(), v.ui.get_subject().as_str()), ("n", subject));
        // Another message of the list is opened as always.
        let other = v.w.entries.iter().position(|e| e.id == "a").unwrap();
        v.w.pick(other, &v.ui).unwrap();
        v.run(Lane::Detail);
        assert_eq!(v.w.selected_id, "a");
    }
}

#[test]
fn a_late_download_never_takes_the_place_of_what_was_opened_meanwhile() {
    for how in ["click", "keyboard", "search", "refresh"] {
        let mut v = two_mailboxes();
        v.store.note_unfinished("a", "Inbox");
        find(&mut v, "", "launch");
        let (_, asked) = v.w.search_on_server(&v.ui).unwrap();
        v.w.server_answered("a", &asked, answer(&asked, json!({"account":"a","hits":[hit("r1", "Launch budget")]})), &v.ui).unwrap();
        let (_, asked) = v.w.open_from_server(0, &v.ui).unwrap();
        assert!(!v.ui.get_status().is_empty());
        let at = v.w.entries.iter().position(|e| e.id == "a").unwrap();
        match how {
            "click" => v.w.pick(at, &v.ui).unwrap(),
            "keyboard" => {
                v.w.row_id.clear();
                v.w.shortcut("Open item", &v.ui).unwrap();
            }
            "search" => find(&mut v, "", "lunch"),
            // The same list read again is no choice of the reader's.
            _ => find(&mut v, "", "launch"),
        }
        v.run(Lane::List);
        v.run(Lane::Detail);
        let before = v.w.selected_id.clone();
        if how != "refresh" {
            assert_eq!(v.ui.get_status(), "", "{how}");
        }
        v.store.ingest("a", "n", message("Launch budget", "Ann", "2026-02-01T09:00:00Z", "<n@x>", ""), &[]).unwrap();
        v.w.server_answered("a", &asked, Ok(json!({"opened":"n"})), &v.ui).unwrap();
        v.run(Lane::List);
        v.run(Lane::Detail);
        let after = if how == "refresh" { "n".to_owned() } else { before };
        assert_eq!(v.w.selected_id, after, "{how}");
    }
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
        s.note_all_whole(id);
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
