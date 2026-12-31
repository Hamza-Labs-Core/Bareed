use super::super::mail_merge::{csv, queue, sources, Person, MAX_PEOPLE};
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
    assert_eq!(queue(&store, "a", &body, &people, now()).unwrap(), 2);
    let sent = queued(&store);
    assert_eq!(sent.len(), 2);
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
        assert!(queue(&store, "a", &message(), &[whole.clone(), bad], now()).is_err());
        assert!(queued(&store).is_empty());
    }
    assert!(queue(&store, "a", &message(), &[], now()).is_err());
    let many = vec![whole; MAX_PEOPLE + 1];
    assert!(queue(&store, "a", &message(), &many, now()).is_err());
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
    queue(&store, "a", &message(), &[person], now()).unwrap();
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
