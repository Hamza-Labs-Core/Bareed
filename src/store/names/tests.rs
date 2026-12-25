use super::*;
use crate::search::parse;

fn store() -> (tempfile::TempDir, Store) {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a", &json!({"id":"a","email":"dee@example.test","provider":"imap","folders":[{"id":"Junk","name":"Junk","role":"junk"}]})).unwrap();
    (tmp, s)
}
fn person(name: &str, address: &str) -> Value {
    json!({"emailAddress":{"name":name,"address":address}})
}
fn put(s: &Store, id: &str, from: Value, to: Value, files: &[&str]) {
    let files: Vec<Value> = files.iter().map(|n| json!({"name":n})).collect();
    let msg = json!({"id":id,"folder":"Inbox","subject":"Plans","from":from,"toRecipients":to,
        "receivedDateTime":"2026-05-01T09:00:00Z","body":{"contentType":"text","content":"See you"},
        "hasAttachments":!files.is_empty(),"attachments":files});
    s.ingest("a", id, msg, &[]).unwrap();
}
fn ids(s: &Store, query: &str) -> Vec<String> {
    let rows = s.search_mail("a", &Scope::All, &parse(query).unwrap(), 0, &|| false).unwrap();
    let mut ids: Vec<String> = rows.into_iter().map(|e| e.id).collect();
    ids.sort();
    ids
}
fn people(s: &Store, query: &str) -> Vec<String> {
    let rows = s.search_mail("a", &Scope::All, &parse(query).unwrap(), 0, &|| false).unwrap();
    s.people_found("a", query, &rows).unwrap().into_iter().map(|(_, address)| address).collect()
}
fn filled(s: &Store) {
    let dee = person("Dee Dove", "dee@example.test");
    put(s, "1", person("Ann", "ann@example.test"), json!([dee, person("Zephyr Quill", "zq@example.test")]), &[]);
    put(s, "2", person("Bo", "bo@example.test"), json!([dee]), &["Lighthouse budget.xlsx"]);
    put(s, "3", person("سارة", "sara@example.test"), json!([dee]), &["ميزانيّة المنارة.pdf"]);
}

#[test]
fn plain_words_find_recipients_and_file_names() {
    let (_tmp, s) = store();
    filled(&s);
    assert_eq!(ids(&s, "zephyr"), ["1"]);
    assert_eq!(ids(&s, "zq@example.test"), ["1"]);
    assert_eq!(ids(&s, "lighthouse"), ["2"]);
    // One word in the name, another in the message; and short ones.
    assert_eq!(ids(&s, "lighthouse see"), ["2"]);
    assert_eq!(ids(&s, "zq"), ["1"]);
    // Arabic, with or without its marks.
    assert_eq!(ids(&s, "ميزانية"), ["3"]);
    assert_eq!(ids(&s, "-lighthouse"), ["1", "3"]);
    assert_eq!(ids(&s, "zephyr OR lighthouse"), ["1", "2"]);
    // They are not the body, and nearly all mail is to this mailbox.
    assert!(ids(&s, "body:lighthouse").is_empty());
    assert!(ids(&s, "dove").is_empty());
    assert_eq!(ids(&s, "to:me").len(), 3);
}

#[test]
fn mail_indexed_by_an_earlier_version_is_indexed_again_in_the_background() {
    let (tmp, s) = store();
    filled(&s);
    s.index_bodies(&|| false).unwrap();
    let base = crate::body_index::base_hmac(&s.search_key);
    for id in ["1", "2", "3"] {
        let msg = s.mail_record("a", id).unwrap().unwrap();
        let brief = s.db.get(key(&["brief", "a", id])).unwrap().unwrap();
        let old = crate::body_index::build_body_bloom(&base, "a", id, &msg, crate::body_index::brief_fingerprint(&brief));
        for k in s.body_search_keys("a", id, &msg) {
            s.db.put(k, &old).unwrap();
        }
    }
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    s.index_bodies(&|| false).unwrap();
    let missing = |query: &str| {
        s.search_mail_sorted("a", &Scope::All, &parse(query).unwrap(), 0, 0, Default::default(), &|| false).unwrap().1.indexing
    };
    // What was found before still is, and the rest is said to be missing.
    assert_eq!(ids(&s, "see").len(), 3);
    assert!(ids(&s, "lighthouse").is_empty() && missing("lighthouse") && !missing("from:ann"));
    let before = s.revision.load(Ordering::Acquire);
    assert!(s.index_names(2).unwrap());
    assert!(!s.index_names(2).unwrap());
    assert!(!s.index_names(2).unwrap());
    assert!(s.revision.load(Ordering::Acquire) > before);
    assert_eq!((ids(&s, "lighthouse"), ids(&s, "zephyr")), (vec!["2".to_owned()], vec!["1".to_owned()]));
    assert!(!missing("lighthouse"));
}

#[test]
fn people_are_contacts_and_senders_but_never_junk_or_this_mailbox() {
    let (_tmp, s) = store();
    filled(&s);
    let contact = json!({"id":"c","displayName":"Annika Holm","emailAddresses":[{"address":"annika@example.test"}]});
    s.save_item("a", "people", contact).unwrap();
    assert_eq!(people(&s, "ann"), ["annika@example.test", "ann@example.test"]);
    assert_eq!(people(&s, "holm annika"), ["annika@example.test"]);
    assert_eq!(people(&s, "سَارَة"), ["sara@example.test"]);
    for none in ["dee", "a", "from:ann", "ann OR bo", "lighthouse", "is:unread"] {
        assert!(people(&s, none).is_empty(), "{none}");
    }
    let mut junk = json!({"id":"9","folder":"Junk","subject":"Win","from":person("Annabel", "win@example.net"),
        "receivedDateTime":"2026-05-01T09:00:00Z","body":{"contentType":"text","content":"Prize"}});
    junk["isJunk"] = json!(true);
    s.ingest("a", "9", junk, &[]).unwrap();
    assert!(!people(&s, "ann").contains(&"win@example.net".to_owned()));
}

#[test]
fn own_addresses_are_taken_from_the_recipients() {
    let own = ["dee@x.test".to_owned()];
    assert_eq!(others("dee dove dee@x.test, ann ann@x.test,  bo@x.test", &own), "ann ann@x.test,  bo@x.test");
    assert_eq!(others("notdee@x.test", &own), "notdee@x.test");
    assert_eq!(others("", &own), "");
    // A name with a comma goes whole, and takes nobody else along.
    assert_eq!(others("dove, dee dee@x.test, quill, ann ann@x.test", &own), "quill, ann ann@x.test");
    assert_eq!(others("ann ann@x.test, dove, dee dee@x.test, ", &own), "ann ann@x.test, ");
}

#[test]
fn the_own_name_written_with_a_comma_finds_nothing() {
    let (_tmp, s) = store();
    let me = json!([person("Dove, Dee", "dee@example.test"), person("Quill, Zephyr", "zq@example.test")]);
    put(&s, "1", person("Ann", "ann@example.test"), me, &[]);
    assert!(ids(&s, "dove").is_empty() && ids(&s, "dee").is_empty());
    assert_eq!((ids(&s, "quill"), ids(&s, "zephyr")), (vec!["1".to_owned()], vec!["1".to_owned()]));
}

#[test]
fn senders_are_looked_for_in_the_newest_mail() {
    let (_tmp, s) = store();
    // The IDs run against the dates.
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    let mail: Vec<(String, Value)> = (0..450)
        .map(|n| {
            let (name, address) = match n {
                0 => ("Zephyr Old", "old@example.test"),
                449 => ("Zephyr New", "new@example.test"),
                _ => ("Bo", "bo@example.test"),
            };
            let at = (start + chrono::Duration::minutes(n)).to_rfc3339();
            let folder = if n % 2 == 0 { "Inbox" } else { "Archive" };
            let msg = json!({"folder":folder,"subject":"Plans","from":person(name, address),"receivedDateTime":at,
                "body":{"contentType":"text","content":"See you"}});
            (format!("{:03}", 500 - n), msg)
        })
        .collect();
    s.ingest_many("a", mail).unwrap();
    let found = s.autocomplete_people_with_eligibility("a", "zephyr", 6).unwrap();
    assert_eq!(found.into_iter().map(|p| p.1).collect::<Vec<_>>(), ["new@example.test"]);
    let folders = s.mail_folders("a", &|| false).unwrap();
    let dates: Vec<String> = s.newest_briefs("a", &folders, 400).unwrap().iter().map(|b| val(b, "/date")).collect();
    assert_eq!(dates.len(), 400);
    assert!(dates.windows(2).all(|w| w[0] > w[1]));
}

#[test]
fn a_sender_blocked_in_the_mailbox_of_the_mail_is_not_shown() {
    let (_tmp, s) = store();
    s.save_config("b", &json!({"id":"b","email":"work@example.test","provider":"imap","folders":[]})).unwrap();
    let row = |mailbox: &str, name: &str, address: &str| Entry {
        id: address.into(),
        mailbox: mailbox.into(),
        sender_name: name.into(),
        address: address.into(),
        ..Default::default()
    };
    let rows = [
        row("b", "Ann East", "east@example.net"),
        row("", "Ann West", "west@example.net"),
        row("b", "Ann Work", "work@example.test"),
    ];
    let shown = || s.people_found("a", "ann", &rows).unwrap().into_iter().map(|p| p.1).collect::<Vec<_>>();
    assert_eq!(shown(), ["east@example.net", "west@example.net"]);
    // Blocked only here: that says nothing about the other mailbox.
    s.set_blocked_sender("a", "east@example.net", true).unwrap();
    assert_eq!(shown(), ["east@example.net", "west@example.net"]);
    s.set_blocked_sender("b", "east@example.net", true).unwrap();
    s.set_blocked_sender("b", "west@example.net", true).unwrap();
    assert_eq!(shown(), ["west@example.net"]);
}

fn contact(s: &Store, name: &str, address: &str) {
    s.save_item("a", "people", json!({"displayName":name,"emailAddresses":[{"address":address}]})).unwrap();
}

#[test]
fn a_contact_or_summary_that_cannot_be_read_hides_nobody_else() {
    let (_tmp, s) = store();
    filled(&s);
    contact(&s, "Annika Holm", "annika@example.test");
    // Before and after every other contact.
    for id in [String::new(), "~".repeat(99)] {
        s.db.put(key(&["record", "a", "people", &id]), b"damaged").unwrap();
    }
    s.db.put(key(&["brief", "a", "2"]), b"damaged").unwrap();
    assert_eq!(people(&s, "ann"), ["annika@example.test", "ann@example.test"]);
    assert_eq!(ids(&s, "zephyr"), ["1"]);
    // Even when nobody can be looked up, there is no error to show instead
    // of the mail found.
    s.db.put(key(&["account", "a"]), b"damaged").unwrap();
    assert!(s.people_found("a", "ann", &[]).is_err());
    assert!(s.people_beside("a", "ann", &[]).is_empty());
}

#[test]
fn a_blocked_contact_is_not_shown_and_takes_nobody_elses_place() {
    let (_tmp, s) = store();
    filled(&s);
    for n in 0..5 {
        contact(&s, "Annabel", &format!("annabel{n}@example.net"));
        s.set_blocked_sender("a", &format!("annabel{n}@example.net"), true).unwrap();
    }
    contact(&s, "Annika Holm", "annika@example.test");
    assert_eq!(people(&s, "ann"), ["annika@example.test", "ann@example.test"]);
    // Writing to them is still possible.
    assert_eq!(s.autocomplete_people("a", "annabel", 9).unwrap().len(), 5);
    s.set_blocked_sender("a", "annabel3@example.net", false).unwrap();
    assert_eq!(people(&s, "annabel"), ["annabel3@example.net"]);
}

#[test]
fn someone_found_in_the_junk_folder_is_not_shown() {
    let (_tmp, s) = store();
    let row = Entry { sender_name: "Annabel".into(), address: "win@example.net".into(), ..Default::default() };
    let mut rows = [row];
    assert_eq!(s.people_found("a", "annabel", &rows).unwrap().len(), 1);
    // A search of one folder does not name it in the rows.
    s.mark_junk("a", "Inbox", &mut rows).unwrap();
    assert!(!rows[0].junk);
    s.mark_junk("a", "Junk", &mut rows).unwrap();
    assert!(rows[0].junk && s.people_found("a", "annabel", &rows).unwrap().is_empty());
    rows[0].folder = "Inbox".into();
    s.mark_junk("a", "Junk", &mut rows).unwrap();
    assert!(!rows[0].junk);
}

#[test]
fn a_result_says_which_recipient_or_file_name_has_the_word() {
    let (_tmp, s) = store();
    filled(&s);
    let dee = person("Dee Dove", "dee@example.test");
    let mail = |id: &str, from: &Value| {
        let msg = json!({"id":id,"folder":"Sent","subject":"Plans","from":from,"toRecipients":[person("Bo", "bo@example.test")],
            "ccRecipients":[person("", "carol@example.test")],"bccRecipients":[person("Quentin Roe", "quentin@example.test")],
            "receivedDateTime":"2026-05-01T09:00:00Z","body":{"contentType":"text","content":"See you"}});
        s.ingest("a", id, msg, &[]).unwrap();
    };
    mail("4", &dee);
    let shown = |query: &str| -> Vec<(String, String, bool)> {
        let rows = s.search_mail("a", &Scope::All, &parse(query).unwrap(), 0, &|| false).unwrap();
        rows.into_iter().map(|e| (e.id, crate::bidi::strip_bidi_controls(&e.preview), e.found)).collect()
    };
    let one = |id: &str, line: &str| vec![(id.to_owned(), line.to_owned(), true)];
    {
        let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        assert_eq!(shown("zephyr"), one("1", "To: Zephyr Quill <zq@example.test>"));
        assert_eq!(shown("lighthouse"), one("2", "File: Lighthouse budget.xlsx"));
        assert_eq!(shown("ميزانية"), one("3", "File: ميزانيّة المنارة.pdf"));
        assert_eq!(shown("carol"), one("4", "Cc: carol@example.test"));
        // A word that only someone in Bcc has.
        assert_eq!(shown("quentin"), one("4", "Bcc: Quentin Roe <quentin@example.test>"));
        assert_eq!(shown("quentin carol"), one("4", "Bcc: Quentin Roe <quentin@example.test> · Cc: carol@example.test"));
        // Nothing is said about what the row shows anyway.
        assert!(shown("plans").iter().all(|r| !r.2 && r.1 == "See you"));
        // Someone else's Bcc is not told.
        mail("5", &person("Ann", "ann@example.test"));
        assert_eq!(ids(&s, "quentin"), ["4", "5"]);
        let (own, others): (Vec<_>, Vec<_>) = shown("quentin").into_iter().partition(|r| r.0 == "4");
        assert_eq!(own, one("4", "Bcc: Quentin Roe <quentin@example.test>"));
        assert!(others.len() == 1 && others.iter().all(|r| !r.2 && !r.1.contains("Quentin")), "{others:?}");
    }
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    assert_eq!(shown("zephyr"), one("1", "إلى: Zephyr Quill <zq@example.test>"));
    assert_eq!(shown("lighthouse"), one("2", "الملف: Lighthouse budget.xlsx"));
}

#[test]
fn plain_words_tell_of_files_that_are_not_listed_yet() {
    let (_tmp, s) = store();
    s.save_config("a", &json!({"id":"a","email":"dee@example.test","provider":"outlook","folders":[]})).unwrap();
    filled(&s);
    let told = |query: &str| {
        s.search_mail_sorted("a", &Scope::All, &parse(query).unwrap(), 0, 0, Default::default(), &|| false).unwrap().1.listing > 0
    };
    assert!(!told("lighthouse"));
    let listed = json!({"folder":"Inbox","subject":"Drawings","from":person("Bo", "bo@example.test"),"remote":"r7",
        "receivedDateTime":"2026-05-01T09:00:00Z","body":{"content":"Here"},"hasAttachments":true});
    s.ingest("a", "7", listed.clone(), &[]).unwrap();
    assert!(told("lighthouse") && told("lighthouse OR roof") && !told("from:bo"));
    s.set_attachments("a", "7", "r7", json!([{"name":"Roof.pdf"}]), Value::Null).unwrap();
    assert!(!told("lighthouse"));
    assert_eq!(ids(&s, "roof"), ["7"]);
    // Mail of an earlier version, and mail that is deleted.
    s.ingest("a", "8", listed, &[]).unwrap();
    s.db.delete(key(&["fileunlisted", "a", "8"])).unwrap();
    let msg = s.mail_record("a", "8").unwrap().unwrap();
    for k in s.body_search_keys("a", "8", &msg) {
        s.db.delete(k).unwrap();
    }
    s.forget_names_for_test(&[("a", "8")]);
    assert!(!told("lighthouse"));
    s.index_names(9).unwrap();
    assert!(told("lighthouse"));
    s.erase_mail_for_test("a", "8").unwrap();
    assert!(!told("lighthouse"));
}
