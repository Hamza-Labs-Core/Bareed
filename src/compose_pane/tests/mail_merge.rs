use super::super::mail_merge::{csv, queue, sources, Merge, Person, MAX_BATCH_BYTES, MAX_PEOPLE};
use super::*;

fn now() -> chrono::DateTime<chrono::Utc> {
    chrono::DateTime::from_timestamp(1_800_000_000, 0).unwrap()
}
fn store() -> (tempfile::TempDir, Store) {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "a",
            &json!({"id":"a","email":"me@example.test","provider":"imap","folders":[]}),
        )
        .unwrap();
    (tmp, store)
}
/// A message with one bold field in its text.
fn message() -> Value {
    let mut doc = RichDocument::from_plain_text("Dear {{FirstName}}, news for {{ company }}.");
    doc.set_selection(DocSelection {
        anchor: DocPos::new(0, 5),
        focus: DocPos::new(0, 18),
    });
    doc.toggle_bold();
    let mut body = json!({"subject":"Hello {{Name}}","body":doc.to_plain_text()});
    doc.save_to_draft(&mut body);
    body
}
fn queued(store: &Store) -> Vec<Value> {
    let mut all: Vec<Value> = store
        .due("a", "outbox", i64::MAX)
        .unwrap()
        .iter()
        .map(|t| {
            store
                .record("a", "drafts", t["id"].as_str().unwrap())
                .unwrap()
        })
        .collect();
    all.sort_by_key(|d| d["retryAt"].as_i64());
    all
}

#[test]
fn a_csv_file_is_read_as_excel_and_contacts_apps_write_it() {
    let (people, columns) = csv("\u{feff}First Name;E-mail Address;Company;City\r\n\
         Nadia;nadia@example.test;\"Acme; \"\"Ltd\"\"\";Amman\r\n\
         \r\n\
         Omar;omar@example.test;;\"Two\nlines\"\r\n\
         Again;NADIA@example.test;Other;x\r\n")
    .unwrap();
    assert_eq!(columns, ["First Name", "E-mail Address", "Company", "City"]);
    // A second row of one address would send that person two messages.
    assert_eq!(people.len(), 2);
    assert_eq!(people[0].address().as_deref(), Some("nadia@example.test"));
    assert_eq!(people[0].fields["company"], "Acme; \"Ltd\"");
    assert_eq!(people[0].fields["firstname"], "Nadia");
    assert_eq!(people[1].fields["city"], "Two lines");
    assert!(!people[1].fields.contains_key("company"));
}

#[test]
fn a_file_that_is_no_list_of_people_is_refused() {
    let _lock = lock_ui_test();
    for bad in ["", "Email", "Name\nNadia", "Email\n\"open"] {
        assert!(csv(bad).is_err(), "{bad:?}");
    }
    let row = |i: usize| format!("p{i}@example.test\n");
    let rows = |n: usize| -> String { (0..n).map(row).collect() };
    assert_eq!(
        csv(&format!("Email\n{}", rows(MAX_PEOPLE)))
            .unwrap()
            .0
            .len(),
        MAX_PEOPLE
    );
    assert!(csv(&format!("Email\n{}", rows(MAX_PEOPLE + 1))).is_err());
}

#[test]
fn each_person_gets_one_message_of_their_own() {
    let _lock = lock_ui_test();
    let (_tmp, store) = store();
    let people = [
        Person::new([
            ("Email", "nadia@example.test"),
            ("Name", "Nadia Hashimi"),
            ("Company", "Acme"),
        ]),
        Person::new([
            ("Email", "omar@example.test"),
            ("First Name", "عمر"),
            ("Company", "<b>x</b>"),
        ]),
    ];
    let mut body = message();
    body["cc"] = json!("everyone@example.test");
    let batch = queue(&store, "a", &body, &people, now(), &|| true).unwrap();
    let sent = queued(&store);
    assert_eq!(sent.len(), 2);
    assert!(sent.iter().all(|d| d["mergeBatchId"] == batch.as_str()));
    assert_eq!(sent[0]["to"], "nadia@example.test");
    assert_eq!(sent[0]["subject"], "Hello Nadia Hashimi");
    assert_eq!(sent[0]["body"], "Dear Nadia, news for Acme.");
    assert_eq!(sent[1]["subject"], "Hello عمر");
    for draft in &sent {
        assert_eq!(draft["cc"], "", "nobody sees the other recipients");
        assert_eq!(draft["outbox"], true);
        assert!(draft["delivery"].is_null());
        assert!(!draft.to_string().contains("{{"), "{draft}");
    }
    // The value has the look of its field and is never read as HTML.
    let html = sent[1]["html"].as_str().unwrap();
    assert!(html.contains("&lt;b&gt;x&lt;/b&gt;"), "{html}");
    assert!(sent[0]["html"].as_str().unwrap().contains("Nadia"));
    // They go one after the other, each under an ID of its own.
    assert_eq!(
        sent[1]["retryAt"].as_i64().unwrap() - sent[0]["retryAt"].as_i64().unwrap(),
        1
    );
    assert_ne!(sent[0]["messageId"], sent[1]["messageId"]);
}

#[test]
fn nothing_is_queued_when_one_message_can_not_be() {
    let _lock = lock_ui_test();
    let (_tmp, store) = store();
    let whole = Person::new([
        ("Email", "nadia@example.test"),
        ("Name", "Nadia"),
        ("Company", "Acme"),
    ]);
    for bad in [
        Person::new([("Email", "omar@example.test"), ("Name", "Omar")]),
        Person::new([("Email", "not an address"), ("Name", "O"), ("Company", "C")]),
        Person::new([
            ("Email", "a@example.test, b@example.test"),
            ("Name", "O"),
            ("Company", "C"),
        ]),
    ] {
        assert!(queue(
            &store,
            "a",
            &message(),
            &[whole.clone(), bad],
            now(),
            &|| true
        )
        .is_err());
        assert!(queued(&store).is_empty());
    }
    assert!(queue(&store, "a", &message(), &[], now(), &|| true).is_err());
    let many = vec![whole; MAX_PEOPLE + 1];
    assert!(queue(&store, "a", &message(), &many, now(), &|| true).is_err());
    assert_eq!(store.outbox_count("a"), 0);
}

#[test]
fn a_value_can_not_add_a_header() {
    let _lock = lock_ui_test();
    let (_tmp, store) = store();
    let person = Person::new([
        ("Email", "nadia@example.test"),
        ("Name", "Nadia\r\nBcc: other@example.test"),
        ("Company", "Acme"),
    ]);
    queue(&store, "a", &message(), &[person], now(), &|| true).unwrap();
    let subject = queued(&store)[0]["subject"].as_str().unwrap().to_owned();
    assert!(!subject.contains(['\r', '\n']), "{subject:?}");
}

#[test]
fn contacts_and_their_lists_are_sources() {
    let (_tmp, store) = store();
    let contact = |name: &str, address: &str, company: &str| json!({"displayName":name,"emailAddresses":[{"address":address}],"companyName":company});
    for c in [
        contact("Omar", "omar@example.test", "Globex"),
        contact("Nadia Hashimi", "nadia@example.test", "Acme"),
    ] {
        store.save_item("a", "people", c).unwrap();
    }
    store
        .save_item(
            "a",
            "contact-lists",
            json!({"displayName":"Team","members":"nadia@example.test, New One <new@example.test>"}),
        )
        .unwrap();
    let (everyone, lists) = sources(&store, "a").unwrap();
    let names: Vec<&str> = everyone.iter().map(|p| p.fields["name"].as_str()).collect();
    assert_eq!(names, ["Nadia Hashimi", "Omar"]);
    let (name, members) = &lists[0];
    assert_eq!(name, "Team");
    assert_eq!(members[0].fields["company"], "Acme");
    assert_eq!(members[0].fields["firstname"], "Nadia");
    assert_eq!(members[1].fields["name"], "New One");
    assert!(!members[1].fields.contains_key("company"));
}

fn people(count: usize) -> Vec<Person> {
    (0..count)
        .map(|i| {
            let address = format!("p{i}@example.test");
            Person::new([
                ("Email", address.as_str()),
                ("Name", "Pat"),
                ("Company", "Acme"),
            ])
        })
        .collect()
}

#[test]
fn nothing_is_queued_when_the_account_changes_first() {
    let _lock = lock_ui_test();
    let (_tmp, store) = store();
    // The message became another account's while it was prepared.
    assert!(queue(&store, "a", &message(), &people(3), now(), &|| false).is_err());
    assert_eq!(store.outbox_count("a"), 0);
    // And right before the messages were written, after all were made.
    let asked = std::cell::Cell::new(0);
    let wanted = || {
        asked.set(asked.get() + 1);
        asked.get() <= 3
    };
    assert!(queue(&store, "a", &message(), &people(3), now(), &wanted).is_err());
    assert_eq!(asked.get(), 4);
    assert_eq!(store.outbox_count("a"), 0);
    assert_eq!(store.open_merge("a").unwrap(), None);
    // The address they would come from is another one now.
    let changes = std::cell::Cell::new(false);
    let changed = || {
        if !changes.replace(true) {
            store
                .save_config(
                    "a",
                    &json!({"id":"a","email":"other@example.test","provider":"imap","folders":[]}),
                )
                .unwrap();
        }
        true
    };
    assert!(queue(&store, "a", &message(), &people(3), now(), &changed).is_err());
    assert!(queued(&store).is_empty());
}

#[test]
fn messages_that_are_too_large_together_are_refused() {
    let _lock = lock_ui_test();
    let (_tmp, store) = store();
    let mut body = message();
    let text = "word ".repeat(40_000);
    let doc = RichDocument::from_plain_text(&text);
    body["body"] = json!(text);
    doc.save_to_draft(&mut body);
    let one = body.to_string().len() as u64;
    let count = (MAX_BATCH_BYTES / one) as usize + 1;
    assert!(count <= MAX_PEOPLE);
    assert!(queue(&store, "a", &body, &people(count), now(), &|| true).is_err());
    assert_eq!(store.outbox_count("a"), 0);
}

#[test]
fn a_merge_is_counted_and_what_was_not_sent_can_be_canceled() {
    let _lock = lock_ui_test();
    let (_tmp, store) = store();
    // Another merge, and a message of its own, are left alone.
    let other = queue(&store, "a", &message(), &people(2), now(), &|| true).unwrap();
    let batch = queue(&store, "a", &message(), &people(5), now(), &|| true).unwrap();
    assert_ne!(other, batch);
    let state = || store.merge_batch("a", &batch).unwrap();
    assert_eq!((state().total, state().waiting), (5, 5));

    let mine: Vec<Value> = queued(&store)
        .into_iter()
        .filter(|d| d["mergeBatchId"] == batch.as_str())
        .collect();
    let claim = |at: usize| {
        store
            .store_item("a", "drafts", mine[at].clone(), true)
            .unwrap();
    };
    let id = |at: usize| mine[at]["id"].as_str().unwrap();
    claim(0);
    store.finish_send("a", id(0), "ok", json!({})).unwrap();
    claim(1);
    store
        .finish_send(
            "a",
            id(1),
            "permanent",
            json!({"error":"554 No","neverSent":true,"outbox":true}),
        )
        .unwrap();
    claim(2);
    let now = state();
    assert_eq!(
        (now.sent, now.failed, now.sending, now.waiting),
        (1, 1, 1, 2)
    );

    assert_eq!(store.cancel_merge("a", &batch).unwrap(), 2);
    let now = state();
    assert_eq!(
        (
            now.sent,
            now.failed,
            now.sending,
            now.waiting,
            now.cancelled
        ),
        (1, 1, 1, 0, 2)
    );
    assert!(
        store.record("a", "drafts", id(2)).is_ok(),
        "one that is being sent stays"
    );
    assert!(store.record("a", "drafts", id(3)).is_err());
    assert_eq!(store.merge_batch("a", &other).unwrap().waiting, 2);
    store.finish_send("a", id(2), "ok", json!({})).unwrap();
    assert_eq!(state().sent, 2);
    // Canceling again finds nothing more.
    assert_eq!(store.cancel_merge("a", &batch).unwrap(), 0);
    assert_eq!(state().cancelled, 2);
    let (open, _) = store.open_merge("a").unwrap().unwrap();
    assert!(open == batch || open == other);
}

#[test]
fn a_message_that_may_have_been_sent_is_not_counted_as_failed() {
    let _lock = lock_ui_test();
    let (_tmp, store) = store();
    let batch = queue(&store, "a", &message(), &people(2), now(), &|| true).unwrap();
    let mine = queued(&store);
    for (draft, result) in mine.iter().zip(["uncertain", "permanent"]) {
        store
            .store_item("a", "drafts", draft.clone(), true)
            .unwrap();
        let id = draft["id"].as_str().unwrap();
        store
            .finish_send(
                "a",
                id,
                result,
                json!({"error":"554 No","neverSent":result == "permanent","outbox":true}),
            )
            .unwrap();
    }
    let state = store.merge_batch("a", &batch).unwrap();
    assert_eq!(
        (state.uncertain, state.failed, state.sent, state.waiting),
        (1, 1, 0, 0)
    );
    // Nothing takes it back, and it is still shown later.
    assert_eq!(store.cancel_merge("a", &batch).unwrap(), 0);
    assert_eq!(store.open_merge("a").unwrap(), Some((batch, state)));
}

#[test]
fn a_merge_being_prepared_keeps_its_sender_and_ends_with_its_message() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);
    let mut init = sample_init("a1", "imap");
    init.accounts[0].senders = vec!["a1@example.test".into(), "sales@example.test".into()];
    let id = open_draft(init, None);
    let begin = || with_session(id, |s| s.begin_merge()).unwrap();
    let from = || with_session(id, |s| s.draft_base["deliveryFrom"].clone()).unwrap();

    let running = begin();
    handle_field_edited(id, "deliveryFrom", "1");
    assert!(from().is_null(), "the sender can't be changed meanwhile");
    assert!(!with_session(id, |s| s.status.is_empty()).unwrap());
    refresh_session(id);
    assert!(!running.is_cancelled());
    // Changed in another way, nothing of the merge is written.
    with_session(id, |s| {
        s.draft_base = json!({"deliveryFrom":"sales@example.test"})
    });
    refresh_session(id);
    assert!(running.is_cancelled());

    // The next one is not stopped by that, but by closing the message.
    let running = begin();
    refresh_session(id);
    assert!(!running.is_cancelled());
    remove_session(id);
    assert!(running.is_cancelled());
}

#[test]
fn closing_every_message_stops_the_merges_being_prepared() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let (_tmp, store) = store();
    let ui = Desktop::new().unwrap();
    let forgotten = || drop(SESSIONS.with(|s| std::mem::take(&mut *s.borrow_mut())));
    // The last one is no way to close them: nothing else tells the merge.
    let ways: [&dyn Fn(); 3] = [&close_all, &close_all_at_the_end, &forgotten];
    for (way, close) in ways.into_iter().enumerate() {
        let (_guard, _jobs, _statuses) = install_controlled_host(&ui);
        let begin = |account: &str| {
            let id = open_draft(sample_init(account, "imap"), None);
            with_session(id, |s| s.begin_merge()).unwrap()
        };
        let (first, second) = (begin("a1"), begin("a2"));
        // They are closed while the second of three messages is made.
        let asked = std::cell::Cell::new(0);
        let wanted = || {
            asked.set(asked.get() + 1);
            if asked.get() == 2 {
                close();
            }
            !first.is_cancelled()
        };
        assert!(queue(&store, "a", &message(), &people(3), now(), &wanted).is_err());
        assert_eq!(asked.get(), 2, "way {way}");
        assert!(second.is_cancelled(), "way {way}");
        assert_eq!(store.outbox_count("a"), 0, "way {way}");
        assert_eq!(store.open_merge("a").unwrap(), None, "way {way}");
    }
}

#[test]
fn a_message_sent_while_the_merge_is_counted_is_never_missing() {
    let _lock = lock_ui_test();
    let (_tmp, store) = store();
    let batch = queue(&store, "a", &message(), &people(40), now(), &|| true).unwrap();
    let ids: Vec<String> = queued(&store)
        .into_iter()
        .map(|draft| {
            let id = draft["id"].as_str().unwrap().to_owned();
            store.store_item("a", "drafts", draft, true).unwrap();
            id
        })
        .collect();
    std::thread::scope(|scope| {
        let sending = scope.spawn(|| {
            for id in &ids {
                store.finish_send("a", id, "ok", json!({})).unwrap();
            }
        });
        loop {
            let done = sending.is_finished();
            let state = store.merge_batch("a", &batch).unwrap();
            assert_eq!(state.sending + state.sent, 40, "{state:?}");
            if done {
                assert_eq!(state.sent, 40);
                break;
            }
        }
    });
}

#[test]
fn a_message_found_in_sent_later_is_counted_and_shown_as_sent() {
    let _lock = lock_ui_test();
    let (_tmp, store) = store();
    store
        .save_config(
            "a",
            &json!({"id":"a","email":"me@example.test","provider":"imap",
                "folders":[{"id":"S","name":"Sent","role":"sent"}]}),
        )
        .unwrap();
    let batch = queue(&store, "a", &message(), &people(1), now(), &|| true).unwrap();
    let draft = queued(&store).remove(0);
    let id = draft["id"].as_str().unwrap();
    let mut merge = Merge::default();
    // How long until the counts on the screen are read again.
    let mut recount = || {
        let state = store.merge_batch("a", &batch).unwrap();
        merge.watch(Some((batch.clone(), state)));
        (state, merge.recount())
    };
    let (_, waiting) = recount();
    assert!(waiting > 0);

    store
        .store_item("a", "drafts", draft.clone(), true)
        .unwrap();
    store
        .finish_send("a", id, "uncertain", json!({"outbox":true,"error":""}))
        .unwrap();
    let (state, unsure) = recount();
    assert_eq!((state.waiting, state.uncertain, state.sent), (0, 1, 0));
    assert!(unsure > waiting, "still followed, but not as often");

    store
        .ingest(
            "a",
            "copy",
            json!({"folder":"S","subject":"Hello Pat","isRead":true,"categories":[],
                "internetMessageId":draft["messageId"],"body":{"content":"Dear"},
                "receivedDateTime":chrono::Utc::now().to_rfc3339()}),
            &[],
        )
        .unwrap();
    store.settle_uncertain("a").unwrap();
    let (state, settled) = recount();
    assert_eq!((state.uncertain, state.sent), (0, 1));
    assert_eq!(settled, 0, "nothing can change any more");
}
