use super::*;
use crate::compose_recipients::ComposeRecipientState;

fn workspace(store: Arc<Store>) -> (Workspace, Desktop) {
    let _ = slint::platform::set_platform(Box::new(Headless));
    let ui = Desktop::new().unwrap();
    let mut w = Workspace::new(Reader::manual(), store.accounts().unwrap()).unwrap();
    w.contact_store = Some(store);
    w.navigate("People", &ui).unwrap();
    w.settle_loading_for_test();
    (w, ui)
}

#[test]
fn list_editor_restart_review_expand_edit_and_delete() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = Arc::new(Store::open(dir.path()).unwrap());
        let (mut w, ui) = workspace(s.clone());
        w.command("Contact lists", &ui).unwrap();
        assert_eq!(ui.get_form(), "Contact list");
        w.edit_field(0, "Design".into(), &ui);
        w.edit_field(1, "broken".into(), &ui);
        assert!(w.submit("Save", &ui).is_err());
        assert!(s.contact_lists(calendar::LOCAL).unwrap().is_empty());
        w.edit_field(1, "one@x.test, ONE@x.test, two@x.test".into(), &ui);
        w.submit("Save", &ui).unwrap();
        assert!(!s.is_contact(calendar::LOCAL, "two@x.test").unwrap());
    }
    let s = Arc::new(Store::open(dir.path()).unwrap());
    let (mut w, ui) = workspace(s.clone());
    let candidates = s
        .autocomplete_people_with_eligibility(calendar::LOCAL, "des", 10)
        .unwrap();
    assert_eq!(candidates.len(), 1);
    let address = &candidates[0].1;
    for field in 0..3 {
        let mut state = ComposeRecipientState::default();
        state.set_autocomplete(field, "des".into(), candidates.clone());
        let result = state
            .pick_autocomplete(field as usize, "ONE@x.test, des", address, &[])
            .unwrap();
        assert_eq!(result, "ONE@x.test, two@x.test");
        state.set_autocomplete(field, "des".into(), candidates.clone());
        assert_eq!(
            state
                .pick_autocomplete(field as usize, "des", address, &["two@x.test".into()])
                .unwrap(),
            "one@x.test"
        );
        state.set_autocomplete(field, "des".into(), candidates.clone());
        assert!(state
            .pick_autocomplete(field as usize, "different", address, &[])
            .is_none());
    }
    w.command("Contact lists", &ui).unwrap();
    w.submit("Edit", &ui).unwrap();
    assert_eq!(w.form_value(1), "one@x.test, two@x.test");
    w.edit_field(1, "three@x.test".into(), &ui);
    w.submit("Save", &ui).unwrap();
    assert_eq!(
        s.contact_lists(calendar::LOCAL).unwrap()[0]["members"],
        "three@x.test"
    );
    w.command("Contact lists", &ui).unwrap();
    w.submit("Edit", &ui).unwrap();
    w.submit("Delete", &ui).unwrap();
    assert_eq!(ui.get_form(), "Delete list?");
    w.submit("Delete", &ui).unwrap();
    assert!(s.contact_lists(calendar::LOCAL).unwrap().is_empty());
}

#[test]
fn local_contact_and_task_context_menus_target_clicked_rows() {
    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(dir.path()).unwrap());
    let (mut w, ui) = workspace(s.clone());
    w.command("New", &ui).unwrap();
    for (i, value) in [
        (0, "Amal"),
        (1, "amal@x.test, work@x.test"),
        (3, "Engineer"),
        (4, "+123"),
        (5, "456, 789"),
        (7, "2000-12-01"),
        (8, "https://x.test"),
        (9, "Notes"),
        (11, "Home"),
    ] {
        w.edit_field(i, value.into(), &ui);
    }
    let request = w.submit("Save", &ui).unwrap().unwrap();
    crate::jobs::execute(&s, calendar::LOCAL, request).unwrap();
    w.close_form(&ui);
    let (contact, _) = s
        .contact_for_email(calendar::LOCAL, "work@x.test")
        .unwrap()
        .unwrap();
    assert_eq!(contact["homeAddress"]["street"], "Home");
    assert_eq!(contact["businessPhones"], json!(["456", "789"]));
    assert_eq!(contact["birthday"], "2000-12-01T00:00:00Z");
    s.save_item(
        calendar::LOCAL,
        "people",
        json!({"displayName":"Amal","emailAddresses":[{"address":"extra@x.test"}]}),
    )
    .unwrap();
    w.entries = s
        .items(calendar::LOCAL, "people", "", 0, &|| false)
        .unwrap();
    let i = w
        .entries
        .iter()
        .position(|r| contact["id"] == r.id)
        .unwrap();
    assert!(w
        .begin_message_menu(i, false, &ui)
        .iter()
        .any(|item| item == "Copy address"));
    let favorite = w
        .take_message_action(i, "Toggle favorite", &ui)
        .unwrap()
        .unwrap();
    crate::jobs::execute(&s, calendar::LOCAL, favorite).unwrap();
    w.take_message_action(i, "Review duplicates", &ui).unwrap();
    assert_eq!(ui.get_form(), "Review duplicates");
    assert!(w.submit("Preview merge", &ui).unwrap().is_none());
    assert!(ui.get_form_message().contains("extra@x.test"));
    assert_eq!(
        s.items(calendar::LOCAL, "people", "", 0, &|| false)
            .unwrap()
            .len(),
        2
    );
    let original = w.draft_base["source"].clone();
    let mut changed = original.clone();
    changed["companyName"] = json!("Updated since preview");
    s.save_item(calendar::LOCAL, "people", changed).unwrap();
    assert!(w.submit("Merge", &ui).is_err());
    s.save_item(calendar::LOCAL, "people", original).unwrap();
    let merge = w.submit("Merge", &ui).unwrap().unwrap();
    crate::jobs::execute(&s, calendar::LOCAL, merge).unwrap();
    let saved = s
        .record(calendar::LOCAL, "people", &val(&contact, "/id"))
        .unwrap();
    assert_eq!(saved["emailAddresses"].as_array().unwrap().len(), 3);
    assert!(saved["categories"]
        .as_array()
        .unwrap()
        .iter()
        .any(|c| c == "Bareed Favorite"));
    assert_eq!(
        s.items(calendar::LOCAL, "people", "", 0, &|| false)
            .unwrap()
            .len(),
        1
    );
    w.close_form(&ui);
    w.navigate("Tasks", &ui).unwrap();
    w.settle_loading_for_test();
    s.save_item(calendar::LOCAL, "tasks", json!({"title":"Call"}))
        .unwrap();
    w.entries = s.items(calendar::LOCAL, "tasks", "", 0, &|| false).unwrap();
    assert_eq!(
        w.begin_message_menu(0, false, &ui)
            .iter()
            .map(|item| item.to_string())
            .collect::<Vec<_>>(),
        ["Edit", "Complete", "Delete"]
    );
    let complete = w.take_message_action(0, "Complete", &ui).unwrap().unwrap();
    assert_eq!(complete["body"]["done"], true);
}

#[test]
fn card_uses_active_mailbox_and_prefills_contact_and_meeting() {
    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(dir.path()).unwrap());
    s.save_config("a",&json!({"id":"a","email":"me@x.test","provider":"imap","folders":[{"id":"Inbox","name":"Inbox","role":"inbox"}]})).unwrap();
    let msg = message("This mailbox", "Ann", "2026-12-09T09:00:00Z", "<a@x>", "");
    s.ingest("a", "first", msg.clone(), &[]).unwrap();
    s.ingest(
        "b",
        "second",
        message("Private", "Ann", "2026-12-10T09:00:00Z", "<b@x>", ""),
        &[],
    )
    .unwrap();
    let (mut w, ui) = workspace(s.clone());
    w.navigate("Mail", &ui).unwrap();
    w.settle_loading_for_test();
    w.detail_account = "a".into();
    w.thread = vec![
        json!({"sender":"Ann","address":"ann@x.test"}),
        json!({"sender":"Bo","address":"bo@x.test"}),
    ];
    w.thread.reverse();
    w.sender_card(2, &ui).unwrap();
    assert!(ui.get_form_message().contains("This mailbox"));
    assert!(!ui.get_form_message().contains("Private"));
    w.close_form(&ui);
    for action in ["Mail", "Find mail", "Meeting", "Save contact"] {
        w.navigate("Mail", &ui).unwrap();
        w.settle_loading_for_test();
        w.detail_account = "a".into();
        w.selected = msg.clone();
        w.sender_card(0, &ui).unwrap();
        assert!(ui.get_form_message().contains("This mailbox"));
        assert!(!ui.get_form_message().contains("Private"));
        w.submit(action, &ui).unwrap();
        if action == "Mail" {
            assert_eq!(ui.get_form(), "New message");
            assert_eq!(w.form_value(0), "ann@x.test");
        } else if action == "Find mail" {
            assert!(ui.get_search().contains("ann@x.test"));
            assert_eq!(ui.get_search_scope(), "All folders");
        } else if action == "Meeting" {
            assert_eq!(
                w.fields.iter().find(|f| f.key == INVITE).unwrap().value,
                "ann@x.test"
            );
        } else {
            assert_eq!(w.form_value(1), "ann@x.test");
            let request = w.submit("Save", &ui).unwrap().unwrap();
            assert_eq!(request["kind"], "people");
            crate::jobs::execute(&s, "a", request).unwrap();
            assert!(s.is_contact("a", "ann@x.test").unwrap());
        }
        w.close_form(&ui);
    }
}

const LEGACY_CARD: &str = "BEGIN:VCARD\r\nVERSION:3.0\r\nFN:Nadia\r\nEMAIL:nadia@x.test\r\nTEL;TYPE=CELL:+966500000001\r\nCATEGORIES:Clients\r\nNOTE:From the card\r\nEND:VCARD\r\n";

/// An address book whose contacts an older version cached with three fields.
fn legacy_book(dir: &std::path::Path) -> Arc<Store> {
    let s = Arc::new(Store::open(dir).unwrap());
    s.save_config("dav",&json!({"id":"dav","email":"me@x.test","provider":"imap","carddavUrl":"https://dav.test/book/","folders":[{"id":"Inbox","name":"Inbox","role":"inbox"}]})).unwrap();
    for (id, name) in [("a", "Nadia"), ("b", "Nadia Hashimi")] {
        let card = LEGACY_CARD.replace("+966500000001", &format!("+9665{id}"));
        s.save_item("dav", "people", json!({"id":format!("dav:https://dav.test/book/{id}.vcf"),"displayName":name,
            "emailAddresses":[{"address":"nadia@x.test"}],"companyName":"","davCard":card,"davEtag":"\"1\""}))
            .unwrap();
    }
    s
}

#[test]
fn a_contact_cached_by_an_older_version_shows_and_keeps_its_whole_card() {
    let dir = tempfile::tempdir().unwrap();
    let s = legacy_book(dir.path());
    let (mut w, ui) = workspace(s.clone());
    let raw = s
        .record("dav", "people", "dav:https://dav.test/book/a.vcf")
        .unwrap();
    w.selected = raw.clone();
    let request = w.people_command("Toggle favorite", &ui).unwrap().unwrap();
    let contact = &request["body"]["contact"];
    assert_eq!(contact["categories"], json!(["Clients", "Bareed Favorite"]));
    assert_eq!(contact["mobilePhone"], "+9665a");
    assert_eq!(contact["personalNotes"], "From the card");

    let mut starred = raw.clone();
    let card = LEGACY_CARD.replace("Clients", "Clients,Bareed Favorite");
    starred["davCard"] = json!(card);
    w.selected = starred;
    let request = w.people_command("Toggle favorite", &ui).unwrap().unwrap();
    assert_eq!(request["body"]["contact"]["categories"], json!(["Clients"]));
    w.selected = raw.clone();

    w.people_command("Contact card", &ui).unwrap();
    assert!(ui.get_form_message().contains("+9665a"));
    w.submit("Edit", &ui).unwrap();
    assert_eq!(w.form_value(4), "+9665a");
    w.close_form(&ui);

    w.selected = raw.clone();
    w.people_command("Review duplicates", &ui).unwrap();
    w.submit("Preview merge", &ui).unwrap();
    let message = ui.get_form_message();
    assert!(message.contains("+9665a") && message.contains("+9665b"));
    let merge = w.submit("Merge", &ui).unwrap().unwrap();
    // The stored records, so the worker can tell whether they changed.
    assert_eq!(merge["body"]["mergePrimary"], raw);
    assert_eq!(merge["body"]["mergeSource"]["displayName"], "Nadia Hashimi");
    assert!(merge["body"]["mergeSource"]["mobilePhone"].is_null());
    let contact = &merge["body"]["contact"];
    assert_eq!(contact["mobilePhone"], "+9665a");
    assert_eq!(
        contact["morePhones"],
        json!([{"type":"mobile","number":"+9665b"}])
    );
    assert_eq!(contact["personalNotes"], "From the card");
}

#[test]
fn contacts_on_this_computer_merge_while_a_mailbox_is_in_view() {
    for changed in [false, true] {
        let dir = tempfile::tempdir().unwrap();
        let s = Arc::new(Store::open(dir.path()).unwrap());
        s.save_config("a",&json!({"id":"a","email":"me@x.test","provider":"imap","folders":[{"id":"Inbox","name":"Inbox","role":"inbox"}]})).unwrap();
        for (id, address) in [("1", "one@x.test"), ("2", "two@x.test")] {
            s.save_item(
                calendar::LOCAL,
                "people",
                json!({"id":id,"displayName":"أمل","emailAddresses":[{"address":address}]}),
            )
            .unwrap();
        }
        let (mut w, ui) = workspace(s.clone());
        w.selected = s.listed_record("a", "people", "@here/1").unwrap();
        w.people_command("Review duplicates", &ui).unwrap();
        w.submit("Preview merge", &ui).unwrap();
        let merge = w.submit("Merge", &ui).unwrap().unwrap();
        if changed {
            let mut other = s.record(calendar::LOCAL, "people", "1").unwrap();
            other["companyName"] = json!("Changed since the preview");
            s.save_item(calendar::LOCAL, "people", other).unwrap();
        }
        let done = crate::jobs::execute(&s, "a", merge);
        assert_eq!(done.is_err(), changed, "{done:?}");
        let left = s
            .items(calendar::LOCAL, "people", "", 0, &|| false)
            .unwrap();
        assert_eq!(left.len(), if changed { 2 } else { 1 });
        let kept = s.record(calendar::LOCAL, "people", "1").unwrap();
        let addresses = kept["emailAddresses"].as_array().unwrap().len();
        assert_eq!(addresses, if changed { 1 } else { 2 });
    }
}

#[test]
fn a_contact_without_email_has_nothing_to_copy_and_a_clear_label() {
    let dir = tempfile::tempdir().unwrap();
    let s = Arc::new(Store::open(dir.path()).unwrap());
    for (id, phone) in [("1", "+44 20"), ("2", "+44 21"), ("3", "")] {
        s.save_item(
            calendar::LOCAL,
            "people",
            json!({"id":id,"displayName":"Reception","emailAddresses":[],"mobilePhone":phone}),
        )
        .unwrap();
    }
    let (mut w, ui) = workspace(s.clone());
    let clipboard = std::rc::Rc::new(std::cell::RefCell::new("before".to_owned()));
    let copied = clipboard.clone();
    ui.on_write_clipboard(move |text| *copied.borrow_mut() = text.to_string());
    w.selected = s.record(calendar::LOCAL, "people", "1").unwrap();
    let failed = w.people_command("Copy address", &ui).unwrap_err();
    assert_eq!(
        failed.to_string(),
        crate::i18n::tr("This contact has no email address.")
    );
    assert_eq!(*clipboard.borrow(), "before");

    w.people_command("Review duplicates", &ui).unwrap();
    let labels = crate::workspace::contacts::duplicate_labels(
        &s.possible_duplicates(calendar::LOCAL, &w.selected).unwrap(),
    );
    assert!(labels[0].1.contains(" · ") && labels[0].1.contains("+44 21"));
    assert!(!labels[1].1.contains('·'));

    let entries = s
        .items(calendar::LOCAL, "people", "", 0, &|| false)
        .unwrap();
    let (_, address) = w.entry_avatar_target(&entries[0]).unwrap();
    assert_eq!(address, "", "a phone number never looks up a picture");
}
