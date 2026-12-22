//! Search execution over synthetic stores: each filter, folder scope,
//! paging, and the time a 50,000-message mailbox takes.
use crate::search::parse;
use crate::store::{Entry, Scope, Store, PAGE};
use serde_json::{json, Value};
use std::time::{Duration, Instant};

fn who(name: &str) -> Value {
    json!({"emailAddress":{"name":name,"address":format!("{}@x.test", name.to_lowercase())}})
}
#[allow(clippy::too_many_arguments)]
fn message(folder: &str, subject: &str, from: &str, to: &str, at: &str, read: bool, flagged: bool, attach: bool) -> Value {
    json!({"folder":folder,"subject":subject,"from":who(from),"toRecipients":[who(to)],"receivedDateTime":at,
        "isRead":read,"flagged":flagged,"hasAttachments":attach,"categories":[],"body":{"content":format!("{subject} body")}})
}
fn mailbox() -> (tempfile::TempDir, Store) {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    for (id, m) in [
        ("1", message("Inbox", "Quarterly report", "Ann", "Bo", "2026-03-10T12:00:00Z", false, true, true)),
        ("2", message("Inbox", "Lunch", "Lee", "Ann", "2026-03-01T12:00:00Z", true, false, false)),
        ("3", message("Archive", "Quarterly report draft", "Ann", "Cy", "2026-02-10T12:00:00Z", true, false, true)),
        ("4", message("Sent", "Re: Lunch", "Me", "Lee", "2026-03-05T12:00:00Z", true, false, false)),
        ("5", message("Inbox", "Budget next week", "Bo", "Ann", "2026-01-05T12:00:00Z", false, false, false)),
    ] {
        s.ingest("a", id, m, &[]).unwrap();
    }
    (tmp, s)
}
fn search(s: &Store, scope: &Scope, query: &str) -> Vec<Entry> {
    s.search_mail("a", scope, &parse(query).unwrap(), 0, &|| false).unwrap()
}
fn ids(s: &Store, scope: &Scope, query: &str) -> Vec<String> {
    search(s, scope, query).into_iter().map(|e| e.id).collect()
}

#[test]
fn each_filter_finds_its_mail_newest_first() {
    let (_tmp, s) = mailbox();
    let (inbox, all) = (Scope::Folder("Inbox".into()), Scope::All);
    let cases: &[(&Scope, &str, &[&str])] = &[
        (&inbox, "quarterly", &["1"]),
        (&all, "quarterly", &["1", "3"]),
        (&all, "QUARTERLY Report", &["1", "3"]),
        (&all, "\"report draft\"", &["3"]),
        (&all, "report lunch", &[]),
        (&all, "from:ann", &["1", "3"]),
        (&all, "from:ann@x.test", &["1", "3"]),
        (&all, "from:lee", &["2"]),
        (&inbox, "to:bo", &["1"]),
        (&all, "to:lee", &["4"]),
        (&all, "to:ann", &["2", "5"]),
        (&all, "subject:lunch", &["4", "2"]),
        (&all, "subject:ann", &[]),
        (&all, "has:attachment", &["1", "3"]),
        (&inbox, "has:attachment", &["1"]),
        (&inbox, "is:unread", &["1", "5"]),
        (&inbox, "is:read", &["2"]),
        (&all, "is:flagged", &["1"]),
        (&inbox, "is:flagged", &["1"]),
        (&Scope::Folder("Archive".into()), "is:flagged", &[]),
        (&all, "after:2026-03-03", &["1", "4"]),
        (&all, "before:2026-03-03 after:2026-02-01", &["2", "3"]),
        (&all, "before:2026-01-06", &["5"]),
        (&all, "quarterly from:ann has:attachment is:unread", &["1"]),
        (&all, "from:ann is:read after:2026-02-01 before:2026-03-01", &["3"]),
        (&all, "lunch is:read to:lee", &["4"]),
    ];
    for (scope, query, want) in cases {
        assert_eq!(ids(&s, scope, query), *want, "{query} in {scope:?}");
    }
    // A search of all folders names each result's folder.
    let found = search(&s, &all, "quarterly");
    assert_eq!((found[0].folder.as_str(), found[1].folder.as_str()), ("Inbox", "Archive"));
    assert!(search(&s, &inbox, "quarterly")[0].folder.is_empty());
    // The folder list's search runs the same filters, and rejects a bad date clearly.
    assert_eq!(s.mail("a", "Inbox", "from:ann", 0, false, false, &|| false).unwrap().len(), 1);
    let error = s.mail("a", "Inbox", "before:2026-02-30", 0, false, false, &|| false).unwrap_err().to_string();
    assert!(error.contains("YYYY-MM-DD") && error.contains("2026-02-30"), "{error}");
    // Starred and labels are searched too.
    assert_eq!(s.mail("a", "@star", "report", 0, true, false, &|| false).unwrap().len(), 1);
}

#[test]
fn results_come_a_page_at_a_time_and_stop_when_cancelled() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    let messages: Vec<(String, Value)> = (0..240)
        .map(|i| {
            let at = (start + chrono::Duration::minutes(i)).to_rfc3339();
            let folder = ["Inbox", "Archive", "Sent"][i as usize % 3];
            (format!("{i:04}"), message(folder, &format!("Status {i}"), "Ann", "Bo", &at, i % 2 == 0, false, false))
        })
        .collect();
    s.ingest_many("a", messages).unwrap();
    // 120 unread across three folders, merged newest first.
    let page = |n: usize| s.search_mail("a", &Scope::All, &parse("status is:unread").unwrap(), n, &|| false).unwrap();
    let (first, second, third) = (page(0), page(1), page(2));
    assert_eq!((first.len(), second.len(), third.len()), (PAGE + 1, PAGE + 1, 20));
    assert_eq!(first[0].id, "0239");
    assert_eq!(first[PAGE].id, second[0].id, "the extra row starts the next page");
    let mut seen: Vec<String> = first[..PAGE].iter().chain(&second[..PAGE]).chain(&third).map(|e| e.id.clone()).collect();
    assert!(seen.windows(2).all(|w| w[0] > w[1]), "newest first across folders");
    seen.dedup();
    assert_eq!(seen.len(), 120);
    assert!(s.search_mail("a", &Scope::All, &parse("status").unwrap(), 0, &|| true).unwrap().is_empty());
}

/// Local midnight of a day, as search reads `before:` and `after:`.
fn midnight(day: &str) -> i64 {
    let d = chrono::NaiveDate::parse_from_str(day, "%Y-%m-%d").unwrap();
    crate::zones::day_start(&crate::zones::local(), d).unwrap()
}

#[test]
fn searching_fifty_thousand_messages_stays_bounded() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a", &json!({"id":"a","email":"a@example.test","provider":"fixture","folders":[]})).unwrap();
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    let at = |i: usize| start + chrono::Duration::minutes(i as i64);
    let n = 50_000;
    let messages: Vec<(String, Value)> = (0..n)
        .map(|i| {
            let folder = ["Inbox", "Inbox", "Inbox", "Archive", "Sent"][i % 5];
            let subject = if i % 1000 == 7 { format!("Needle {i}") } else { format!("Update {i}") };
            let m = message(folder, &subject, ["Ann", "Bo", "Cy"][i % 3], "Dee", &at(i).to_rfc3339(), i % 2 == 0, i % 500 == 0, i % 100 == 0);
            (format!("{i:06}"), m)
        })
        .collect();
    s.ingest_many("a", messages).unwrap();
    let timed = |query: &str, page: usize| {
        let filter = parse(query).unwrap();
        let t = Instant::now();
        let rows = s.search_mail("a", &Scope::All, &filter, page, &|| false).unwrap();
        (rows, t.elapsed())
    };
    // Rare words read only their posting lists.
    let (rows, word) = timed("needle", 0);
    assert_eq!(rows.len(), PAGE, "fifty needles");
    // A common filter stops once a page is full.
    let (rows, common) = timed("has:attachment", 0);
    assert_eq!(rows.len(), PAGE + 1);
    assert_eq!(rows[0].id, "049900");
    let (rows, deep) = timed("has:attachment", 9);
    assert_eq!((rows.len(), rows.last().map(|r| r.id.as_str())), (50, Some("000000")), "the last of 500");
    // A filter nothing matches reads every summary once, and no more.
    let (rows, everything) = timed("to:nobody", 0);
    assert!(rows.is_empty());
    // A date range reads only the messages in it: the index is in date order.
    let from = midnight("2026-02-03");
    let expected: Vec<String> =
        (0..n).rev().filter(|&i| at(i).timestamp_micros() >= from && i % 100 == 0).map(|i| format!("{i:06}")).collect();
    assert!(!expected.is_empty() && expected.len() < PAGE);
    let (rows, ranged) = timed("after:2026-02-03 has:attachment", 0);
    assert_eq!(rows.iter().map(|r| r.id.clone()).collect::<Vec<_>>(), expected);
    let (rows, _) = timed("before:2026-01-02 is:flagged", 0);
    let until = midnight("2026-01-02");
    assert_eq!(rows.len(), (0..n).filter(|&i| at(i).timestamp_micros() < until && i % 500 == 0).count());
    println!("Search of {n} messages: word {word:?}, first page {common:?}, tenth page {deep:?}, no match {everything:?}, date range {ranged:?}");
    assert!(word < Duration::from_millis(250), "{word:?}");
    assert!(common < Duration::from_millis(250), "{common:?}");
    assert!(ranged < Duration::from_millis(250), "{ranged:?}");
    assert!(everything < Duration::from_secs(5), "{everything:?}");
    assert!(ranged * 4 < everything, "the date range read less than the whole mailbox: {ranged:?} vs {everything:?}");
}

#[test]
fn pages_continue_after_the_last_row_while_mail_arrives() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    let at = |i: i64| (start + chrono::Duration::minutes(i)).to_rfc3339();
    let messages: Vec<(String, Value)> = (0..150)
        .map(|i| (format!("{i:04}"), message(["Inbox", "Archive"][i as usize % 2], &format!("Status {i}"), "Ann", "Bo", &at(i), false, false, false)))
        .collect();
    s.ingest_many("a", messages).unwrap();
    let filter = parse("status").unwrap();
    let first = s.search_mail("a", &Scope::All, &filter, 0, &|| false).unwrap();
    assert_eq!(first.len(), PAGE + 1);
    let cursor = first[PAGE - 1].cursor.clone().expect("search rows carry a cursor");
    // Sync brings ten newer messages: page 1 by number would now repeat
    // ten rows; the cursor continues where it was.
    let newer: Vec<(String, Value)> =
        (150..160).map(|i| (format!("{i:04}"), message("Inbox", &format!("Status {i}"), "Ann", "Bo", &at(i), false, false, false))).collect();
    s.ingest_many("a", newer).unwrap();
    let second = s.search_mail("a", &Scope::All, &filter, &cursor, &|| false).unwrap();
    assert_eq!(second[0].id, first[PAGE].id, "the next page starts right after the last row shown");
    assert_eq!(second[0].id, "0099");
    let third = s.search_mail("a", &Scope::All, &filter, second[PAGE - 1].cursor.as_ref().unwrap(), &|| false).unwrap();
    let ids: Vec<String> = first[..PAGE].iter().chain(&second[..PAGE]).chain(&third).map(|e| e.id.clone()).collect();
    let mut unique = ids.clone();
    unique.dedup();
    assert_eq!(unique.len(), 150, "every row once, none skipped");
    assert!(ids.windows(2).all(|w| w[0] > w[1]));
    // The plain folder list pages the same way.
    let inbox = s.mail("a", "Inbox", "", 0, false, false, &|| false).unwrap();
    let next = s
        .mail_from("a", "Inbox", "", crate::store::Start::After(inbox[PAGE - 1].cursor.as_ref().unwrap()), false, false, None, &|| false)
        .unwrap();
    assert_eq!(next[0].id, inbox[PAGE].id);
}

#[test]
fn a_search_of_every_folder_stops_while_still_finding_where_to_read() {
    let (_tmp, s) = mailbox();
    // Cancelled after a few checks: during folder enumeration and the
    // trigram probes, before any row is read.
    for allowed in 0..6 {
        let checks = std::cell::Cell::new(0);
        let cancelled = || {
            checks.set(checks.get() + 1);
            checks.get() > allowed
        };
        let rows = s.search_mail("a", &Scope::All, &parse("quarterly").unwrap(), 0, &cancelled).unwrap();
        assert!(rows.is_empty(), "cancelled after {allowed} checks: {rows:?}");
    }
    assert_eq!(search(&s, &Scope::All, "quarterly").len(), 2);
}

#[test]
fn flagged_mail_stored_before_summaries_named_folders_keeps_its_folder() {
    let (_tmp, s) = mailbox();
    s.forget_summary_folders("a");
    let found = search(&s, &Scope::All, "is:flagged");
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].folder, "Inbox", "read from the message, not the @star key");
    assert_eq!(search(&s, &Scope::All, "lunch")[0].folder, "Sent");
}

#[test]
fn a_woken_message_is_found_by_its_date_not_its_wake() {
    let (_tmp, s) = mailbox();
    for id in ["1", "5"] {
        s.mail_action("a", id, json!({"type":"categorize","value":"Work"})).unwrap();
    }
    // Budget (5 January) snoozes and wakes long after every other message.
    s.mail_action("a", "5", json!({"type":"snooze","value":"Snoozed","at":1800000000,"inbox":"Inbox"})).unwrap();
    s.mail_action("a", "5", json!({"type":"wake","inbox":"Inbox","now":1800000000000000_i64})).unwrap();
    let (inbox, all) = (Scope::Folder("Inbox".into()), Scope::All);
    let label = Scope::Label("Work".into());
    assert_eq!(ids(&s, &label, "is:unread"), ["5", "1"]);
    assert_eq!(ids(&s, &label, "category:Work before:2026-02-01"), ["5"]);
    // It lists first in its folder, where its wake puts it...
    assert_eq!(ids(&s, &inbox, "is:unread"), ["5", "1"]);
    // ...but date bounds judge it by when it arrived.
    assert_eq!(ids(&s, &inbox, "before:2026-02-01"), ["5"]);
    assert_eq!(ids(&s, &all, "before:2026-02-01"), ["5"]);
    assert_eq!(ids(&s, &all, "budget before:2026-02-01"), ["5"]);
    assert_eq!(ids(&s, &all, "after:2026-01-01 before:2026-01-06"), ["5"]);
    assert_eq!(ids(&s, &inbox, "after:2026-02-01"), ["1", "2"]);
    assert_eq!(ids(&s, &all, "before:2026-03-02"), ["5", "2", "3"]);
    // Moved away, it leaves no trace for a later search to find.
    s.mail_action("a", "5", json!({"type":"move","value":"Archive"})).unwrap();
    assert_eq!(ids(&s, &inbox, "before:2026-02-01"), Vec::<String>::new());
    assert_eq!(ids(&s, &all, "before:2026-02-01"), ["5"]);
}

#[test]
fn snoozing_and_waking_preserve_tab_and_promote_both_list_views() {
    for tab in ["focused", "other"] {
        let (_tmp, s) = mailbox();
        for id in ["1", "5"] {
            s.mail_action("a", id, json!({"type":"classify","value":tab})).unwrap();
        }
        let rows = |t| s.mail_tab("a", "Inbox", "", 0, false, false, Some(t), &|| false).unwrap();
        let threads = |t| s.conversations_tab("a", "Inbox", 0, "", Some(t), &|| false).unwrap();
        s.mail_action("a", "5", json!({"type":"snooze","value":"Snoozed","at":1800000000,"inbox":"Inbox"})).unwrap();
        for t in ["focused", "other"] {
            assert!(rows(t).iter().all(|r| r.id != "5"));
            assert!(threads(t).iter().all(|r| r.id != "5"));
        }
        s.mail_action("a", "5", json!({"type":"wake","inbox":"Inbox","now":1800000000000000_i64})).unwrap();
        assert_eq!(rows(tab)[0].id, "5");
        assert_eq!(threads(tab)[0].id, "5");
        s.forget_focused_index().unwrap();
        s.index_focused().unwrap();
        assert_eq!(rows(tab)[0].id, "5");
        assert_eq!(threads(tab)[0].id, "5");
    }
}

#[test]
fn legacy_search_backfill_resumes_and_repairs_words_sender_and_subject() {
    let (tmp, s) = mailbox();
    s.forget_search_index().unwrap();
    s.make_legacy_focused_profile().unwrap();
    assert!(!s.index_conversations().unwrap());
    for query in ["quarterly", "from:ann", "subject:report"] {
        assert!(ids(&s, &Scope::All, query).is_empty());
    }
    let stop = std::cell::Cell::new(false);
    assert!(s.index_search_in(2, &|| stop.replace(true)).unwrap());
    assert_eq!(ids(&s, &Scope::All, "quarterly"), ["1"]);
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    // One more batch must reach message 3, even after reopening.
    stop.set(false);
    assert!(s.index_search_in(2, &|| stop.replace(true)).unwrap());
    assert_eq!(ids(&s, &Scope::All, "quarterly"), ["1", "3"]);
    assert!(s.index_search(&|| false).unwrap());
    s.index_focused().unwrap();
    for query in ["quarterly", "from:ann", "subject:report"] {
        assert_eq!(ids(&s, &Scope::All, query), ["1", "3"]);
    }
    assert!(!s.index_search(&|| false).unwrap());
}

#[test]
fn body_search_matches_hashed_bodies_arabic_phrases_and_cc_without_plaintext_on_disk() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let long_body = format!(
        "{} secretkeyword42 {} أَحمَدُ المَدرَسَة",
        "padding text ".repeat(20),
        "more text ".repeat(5)
    );
    let m1 = json!({
        "folder": "Inbox",
        "subject": "Quarterly review",
        "from": who("Ann"),
        "toRecipients": [who("Bo")],
        "ccRecipients": [who("Cy")],
        "receivedDateTime": "2026-03-10T12:00:00Z",
        "isRead": false,
        "flagged": false,
        "hasAttachments": false,
        "importance": "high",
        "categories": [],
        "body": {"content": long_body}
    });
    let m2 = json!({
        "folder": "Archive",
        "subject": "Plain subject",
        "from": who("Lee"),
        "toRecipients": [who("Ann")],
        "ccRecipients": [],
        "receivedDateTime": "2026-03-09T12:00:00Z",
        "isRead": true,
        "flagged": false,
        "hasAttachments": false,
        "categories": [],
        "body": {"content": "Nothing here about that topic"}
    });
    s.ingest("a", "1", m1, &[]).unwrap();
    s.ingest("a", "2", m2, &[]).unwrap();

    // Free word inside body (beyond 120-char preview) matches.
    assert_eq!(ids(&s, &Scope::All, "secretkeyword42"), ["1"]);
    // Multi-word query combining a subject word and a body word matches!
    assert_eq!(ids(&s, &Scope::All, "quarterly secretkeyword42"), ["1"]);
    // Arabic normalized body search matches with stripped diacritics and folded letters.
    assert_eq!(ids(&s, &Scope::All, "احمد المدرسه"), ["1"]);
    // body: operator matches body only, not subject.
    assert_eq!(ids(&s, &Scope::All, "body:secretkeyword42"), ["1"]);
    assert_eq!(ids(&s, &Scope::All, "body:quarterly"), Vec::<String>::new());
    // subject: does NOT match body-only text.
    assert_eq!(ids(&s, &Scope::All, "subject:secretkeyword42"), Vec::<String>::new());
    // cc: operator matches Cc recipients.
    assert_eq!(ids(&s, &Scope::All, "cc:cy"), ["1"]);
    assert_eq!(ids(&s, &Scope::All, "cc:ann"), Vec::<String>::new());

    // Nothing readable from the body exists in any raw `searchb` RocksDB key.
    let raw_keys = s.raw_namespace_keys("searchb").unwrap();
    assert!(!raw_keys.is_empty());
    for k in &raw_keys {
        let lossy = String::from_utf8_lossy(k);
        assert!(
            !lossy.contains("sec") && !lossy.contains("key") && !lossy.contains("word") && !lossy.contains("secret"),
            "raw key leaked plaintext: {lossy}"
        );
    }
}

#[test]
fn body_reindex_resumes_in_background_and_bounds_huge_bodies() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let huge = (0..4_000).map(|i| format!("tok{i:04}")).collect::<Vec<_>>().join(" ");
    for (id, body) in [
        ("1", "alpha uniqueone body"),
        ("2", "beta uniquetwo body"),
        ("3", "gamma uniquethree body"),
        ("4", huge.as_str()),
    ] {
        let mut m = message("Inbox", &format!("Subj {id}"), "Ann", "Bo", &format!("2026-03-0{id}T12:00:00Z"), true, false, false);
        m["body"]["content"] = json!(body);
        s.ingest("a", id, m, &[]).unwrap();
    }
    // Huge body postings are strictly bounded per message.
    let before_count = s.count_search_postings("searchb").unwrap();
    assert!(before_count <= crate::body_index::MAX_BODY_TRIGRAMS + 100, "bounded postings: {before_count}");

    // Simulate an upgraded profile with existing subject index (`search2`) but no body index (`searchb`).
    s.forget_body_search_index().unwrap();
    assert!(!s.search_body_ready());
    assert_eq!(s.count_search_postings("searchb").unwrap(), 0);
    // Subject search keeps working immediately while body reindex has not finished.
    assert_eq!(ids(&s, &Scope::All, "subject:subj"), ["4", "3", "2", "1"]);
    // Body search reports incomplete while indexing.
    let (hits, incomplete) = s
        .search_mail_checked("a", &Scope::All, &parse("uniquetwo").unwrap(), 0, &|| false)
        .unwrap();
    assert!(hits.is_empty() && incomplete);

    // Run 1 batch of 2 messages, then reopen the store to prove resumability.
    assert!(s.index_bodies_batches(2, 1, &|| false).unwrap());
    assert!(!s.search_body_ready());
    assert_eq!(ids(&s, &Scope::All, "uniqueone"), ["1"]);
    assert_eq!(ids(&s, &Scope::All, "uniquetwo"), ["2"]);
    assert!(ids(&s, &Scope::All, "uniquethree").is_empty());
    drop(s);

    let s = Store::open(tmp.path()).unwrap();
    assert!(!s.search_body_ready());
    assert!(s.index_bodies(&|| false).unwrap());
    assert!(s.search_body_ready());
    let (hits, incomplete) = s
        .search_mail_checked("a", &Scope::All, &parse("uniquethree").unwrap(), 0, &|| false)
        .unwrap();
    assert!(!incomplete);
    assert_eq!(hits.into_iter().map(|e| e.id).collect::<Vec<_>>(), ["3"]);
    // Second call is a fast no-op.
    assert!(!s.index_bodies(&|| false).unwrap());
}

#[test]
fn mail_sorted_orders_every_field_in_both_directions_with_pinned_on_top() {
    use crate::list_sort::{MailSort, SortDir, SortField};
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mk = |subj: &str, from: &str, to: &str, at: &str, read: bool, flag: bool, pin: bool, attach: bool, imp: &str, body: &str| {
        json!({
            "folder": "Inbox", "subject": subj, "from": who(from), "toRecipients": [who(to)],
            "receivedDateTime": at, "isRead": read, "flagged": flag, "pinned": pin,
            "hasAttachments": attach, "importance": imp, "categories": [],
            "body": {"content": body}
        })
    };
    s.ingest("a", "1", mk("Beta", "Zoe", "Cy", "2026-03-01T10:00:00Z", true, false, false, false, "normal", "short"), &[]).unwrap();
    s.ingest("a", "2", mk("Alpha", "Ann", "Bo", "2026-03-03T10:00:00Z", false, true, false, true, "high", &"x".repeat(500)), &[]).unwrap();
    s.ingest("a", "3", mk("Gamma", "Mid", "Ann", "2026-03-02T10:00:00Z", true, false, true, false, "low", "medium body"), &[]).unwrap();

    let run = |field: SortField, dir: SortDir| -> Vec<String> {
        s.mail_sorted(
            "a", "Inbox", "", crate::store::Start::Page(0), 0, false, false, None,
            MailSort { field, dir }, &|| false,
        )
        .unwrap()
        .into_iter()
        .map(|e| e.id)
        .collect()
    };
    assert_eq!(run(SortField::Date, SortDir::Desc), ["3", "2", "1"]);
    assert_eq!(run(SortField::Date, SortDir::Asc), ["3", "1", "2"]);
    assert_eq!(run(SortField::From, SortDir::Asc), ["3", "2", "1"]);
    assert_eq!(run(SortField::From, SortDir::Desc), ["3", "1", "2"]);
    assert_eq!(run(SortField::Subject, SortDir::Asc), ["3", "2", "1"]);
    assert_eq!(run(SortField::Size, SortDir::Desc), ["3", "2", "1"]);
    assert_eq!(run(SortField::Importance, SortDir::Desc), ["3", "2", "1"]);
    assert_eq!(run(SortField::Flagged, SortDir::Desc), ["3", "2", "1"]);
    assert_eq!(run(SortField::Attachments, SortDir::Desc), ["3", "2", "1"]);
    assert_eq!(run(SortField::Read, SortDir::Desc), ["3", "2", "1"]);
}
