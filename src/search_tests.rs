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
    // 1. Huge body stores a SINGLE compact Bloom record per message (4 messages -> 4 searchb keys).
    let before_count = s.count_search_postings("searchb").unwrap();
    assert_eq!(before_count, 4, "one compact Bloom record per message: {before_count}");
    // Every word even at the tail of the huge body is searchable!
    assert_eq!(ids(&s, &Scope::All, "tok3999"), ["4"]);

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

/// Generates varied, realistic-vocabulary English filler of at least `min_chars`
/// characters (never repeating a single tiny phrase) so trigram cardinality matches
/// real emails.
fn varied_english_text(seed: usize, min_chars: usize) -> String {
    const WORDS: &[&str] = &[
        "quarter", "forecast", "delivery", "schedule", "contract", "budget", "invoice", "meeting",
        "project", "summary", "review", "approval", "vendor", "partner", "platform", "release",
        "shipping", "logistics", "security", "network", "database", "storage", "backup", "metric",
        "client", "service", "support", "upgrade", "account", "billing", "payment", "receipt",
        "analysis", "document", "proposal", "timeline", "milestone", "feedback", "request", "update",
        "engineering", "operations", "marketing", "finance", "compliance", "policy", "standard", "report",
        "calendar", "reminder", "agenda", "minutes", "action", "decision", "outcome", "status",
        "regional", "global", "internal", "external", "monthly", "weekly", "annual", "priority",
    ];
    let mut out = String::with_capacity(min_chars + 128);
    let mut x = (seed as u64).wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
    let mut idx = 0usize;
    while out.len() < min_chars {
        x = x.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
        let w = WORDS[((x >> 33) as usize) % WORDS.len()];
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(w);
        if idx % 7 == 0 {
            out.push_str(&format!("-{}", (x >> 16) % 9973));
        }
        idx += 1;
    }
    out
}

/// Generates varied Arabic filler of at least `min_chars` Unicode scalar values.
fn varied_arabic_text(seed: usize, min_chars: usize) -> String {
    const WORDS: &[&str] = &[
        "المشروع", "التقرير", "الميزانية", "الفاتورة", "الاجتماع", "المراجعة", "الجدول", "التسليم",
        "الخطة", "الموافقة", "العقد", "العميل", "الخدمة", "الدعم", "التحديث", "الحساب",
        "البيانات", "الأمان", "الشبكة", "النظام", "التطبيق", "الفريق", "الإدارة", "العمليات",
        "التحليل", "المستند", "المقترح", "الملاحظات", "الطلب", "النتيجة", "الحالة", "الأولوية",
        "الشهري", "الأسبوعي", "السنوي", "الداخلي", "الخارجي", "الإقليمي", "العالمي", "المعيار",
    ];
    let mut out = String::with_capacity(min_chars * 2 + 128);
    let mut chars = 0usize;
    let mut x = (seed as u64).wrapping_mul(2862933555777941757).wrapping_add(3037000493);
    let mut idx = 0usize;
    while chars < min_chars {
        x = x.wrapping_mul(2862933555777941757).wrapping_add(3037000493);
        let w = WORDS[((x >> 33) as usize) % WORDS.len()];
        if !out.is_empty() {
            out.push(' ');
            chars += 1;
        }
        out.push_str(w);
        chars += w.chars().count();
        if idx % 6 == 0 {
            let num = format!(" {}", (x >> 17) % 997);
            chars += num.len();
            out.push_str(&num);
        }
        idx += 1;
    }
    out
}

#[test]
fn p1_body_search_finds_end_of_20k_english_and_arabic_bodies_across_lifecycle() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let acct = "sample";
    s.save_config(
        acct,
        &json!({
            "id": acct,
            "email": "me@x.test",
            "provider": "sample",
            "folders": [
                {"id": "Inbox", "name": "Inbox", "role": "inbox"},
                {"id": "Archive", "name": "Archive", "role": "archive"},
                {"id": "Trash", "name": "Trash", "role": "trash"}
            ]
        }),
    )
    .unwrap();
    let ids_in = |scope: &Scope, query: &str| -> Vec<String> {
        s.search_mail(acct, scope, &parse(query).unwrap(), 0, &|| false)
            .unwrap()
            .into_iter()
            .map(|e| e.id)
            .collect()
    };

    // 20,000-character realistic English body with unique word & phrase only at the very end.
    let en_body = format!(
        "{} zephyranthes final audit clause",
        varied_english_text(11, 20_000)
    );
    // 20,000-character realistic Arabic body with unique word & phrase only at the very end.
    let ar_body = format!(
        "{} الكلمةالختامية التقرير النهائي للمشروع",
        varied_arabic_text(22, 20_000)
    );
    let mut m_en = message("Inbox", "Long English", "Ann", "Bo", "2026-03-10T10:00:00Z", false, false, false);
    m_en["remote"] = json!("rem-en");
    m_en["body"]["content"] = json!(en_body);
    let mut m_ar = message("Inbox", "Long Arabic", "Lee", "Bo", "2026-03-09T10:00:00Z", false, false, false);
    m_ar["remote"] = json!("rem-ar");
    m_ar["body"]["content"] = json!(ar_body);
    s.ingest(acct, "en-1", m_en, &[]).unwrap();
    s.merge_remote(acct, "rem-ar", &m_ar, &[]).unwrap();
    let ar_id = s.remote_id(acct, "rem-ar").unwrap().unwrap();

    // 1. After ingest: word & phrase at end of 20k bodies must match with incomplete = false.
    for (q, want) in [
        ("zephyranthes", "en-1"),
        ("\"final audit clause\"", "en-1"),
        ("body:zephyranthes", "en-1"),
        ("الكلمهالختاميه", ar_id.as_str()),
        ("\"التقرير النهائي للمشروع\"", ar_id.as_str()),
    ] {
        let (hits, inc) = s.search_mail_checked(acct, &Scope::All, &parse(q).unwrap(), 0, &|| false).unwrap();
        assert!(!inc, "unexpected incomplete=true for {q}");
        assert_eq!(hits.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), [want], "ingest search failed for {q}");
    }

    // 2. After backfill of an upgraded profile: same words & phrases must still match.
    s.forget_body_search_index().unwrap();
    assert!(s.index_bodies(&|| false).unwrap());
    assert!(s.search_body_ready());
    for (q, want) in [
        ("zephyranthes", "en-1"),
        ("\"final audit clause\"", "en-1"),
        ("الكلمهالختاميه", ar_id.as_str()),
        ("\"التقرير النهائي للمشروع\"", ar_id.as_str()),
    ] {
        let (hits, inc) = s.search_mail_checked(acct, &Scope::All, &parse(q).unwrap(), 0, &|| false).unwrap();
        assert!(!inc, "unexpected incomplete=true after backfill for {q}");
        assert_eq!(hits.iter().map(|e| e.id.as_str()).collect::<Vec<_>>(), [want], "backfill search failed for {q}");
    }

    // 3. Move between folders: old folder leaves nothing behind, new folder matches.
    s.mail_action(acct, "en-1", json!({"type":"move","value":"Archive"})).unwrap();
    assert!(ids_in(&Scope::Folder("Inbox".into()), "zephyranthes").is_empty());
    assert_eq!(ids_in(&Scope::Folder("Archive".into()), "zephyranthes"), ["en-1"]);
    let stale_inbox = s
        .raw_namespace_keys("searchb")
        .unwrap()
        .into_iter()
        .any(|k| {
            let s_k = String::from_utf8_lossy(&k);
            s_k.contains("Inbox") && s_k.contains("en-1")
        });
    assert!(!stale_inbox, "moving en-1 out of Inbox left stale searchb key");

    // 4. Delete / purge from Trash leaves nothing behind in searchb.
    s.mail_action(acct, "en-1", json!({"type":"move","value":"Trash"})).unwrap();
    crate::jobs::execute(
        &s,
        acct,
        json!({"op":"ribbon-delete","id":"en-1","body":{"folder":"Trash","empty":false,"purge":true}}),
    )
    .unwrap();
    assert!(ids_in(&Scope::All, "zephyranthes").is_empty());
    let leftover_en = s
        .raw_namespace_keys("searchb")
        .unwrap()
        .into_iter()
        .any(|k| String::from_utf8_lossy(&k).contains("en-1"));
    assert!(!leftover_en, "purged en-1 left searchb keys behind");

    // 5. Remote removal leaves nothing behind in searchb either.
    s.remove_remote(acct, "Inbox", "rem-ar").unwrap();
    assert!(ids_in(&Scope::All, "الكلمهالختاميه").is_empty());
    let leftover_ar = s
        .raw_namespace_keys("searchb")
        .unwrap()
        .into_iter()
        .any(|k| String::from_utf8_lossy(&k).contains(&ar_id));
    assert!(!leftover_ar, "removed ar message left searchb keys behind");

    // 6. Proton message whose body is decrypted later becomes searchable.
    let mut proton_stub = message("0", "Encrypted mail", "Ann", "Bo", "2026-03-11T10:00:00Z", false, false, false);
    proton_stub["protonBody"] = json!(true);
    proton_stub["remote"] = json!("pm-remote-1");
    proton_stub["body"]["content"] = json!("");
    s.ingest(acct, "pm-1", proton_stub, &[]).unwrap();
    assert!(ids_in(&Scope::All, "protondecryptedtoken").is_empty());
    let decrypted = format!("{} protondecryptedtoken", varied_english_text(33, 20_000));
    s.cache_proton_body(acct, "pm-1", "pm-remote-1", &json!({"body":{"content":decrypted}})).unwrap();
    assert_eq!(ids_in(&Scope::Folder("0".into()), "protondecryptedtoken"), ["pm-1"]);
    assert_eq!(ids_in(&Scope::Folder("5".into()), "protondecryptedtoken"), ["pm-1"]);
}

#[test]
fn p2_sorting_reaches_every_message_without_truncation_in_conversations_and_search() {
    use crate::list_sort::{MailSort, SortDir, SortField};
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    // 2,100 distinct conversations/messages (> old 2,000 cap). Oldest message "00000" is largest!
    let n = 2_100usize;
    let messages: Vec<(String, Value)> = (0..n)
        .map(|i| {
            let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
            let mut m = message("Inbox", &format!("Topic {i}"), "Ann", "Bo", &at, true, false, false);
            m["size"] = json!(if i == 0 { 999_999u64 } else { 100 + (i as u64) });
            m["internetMessageId"] = json!(format!("<msg-{i}@x.test>"));
            (format!("{i:05}"), m)
        })
        .collect();
    s.ingest_many("a", messages).unwrap();

    let by_size_desc = MailSort { field: SortField::Size, dir: SortDir::Desc };
    // conversations_sorted must find the oldest/largest message "00000" on page 0!
    let conv_p0 = s.conversations_sorted("a", "Inbox", 0, "", None, by_size_desc, &|| false).unwrap();
    assert_eq!(conv_p0[0].id, "00000", "conversations_sorted hid oldest largest message");
    // R3: 2,100 conversations sorted oldest-first (Date Asc) must start at "00000", not miss older conversations.
    let by_date_asc = MailSort { field: SortField::Date, dir: SortDir::Asc };
    let conv_oldest = s.conversations_sorted("a", "Inbox", 0, "", None, by_date_asc, &|| false).unwrap();
    assert_eq!(conv_oldest[0].id, "00000", "conversations_sorted oldest-first hid oldest conversation");
    // And deep paging must reach the very last conversation (smallest: "00001").
    let last_page = (n - 1) / PAGE;
    let conv_last = s.conversations_sorted("a", "Inbox", last_page, "", None, by_size_desc, &|| false).unwrap();
    assert_eq!(conv_last.last().map(|e| e.id.as_str()), Some("00001"), "conversations_sorted truncated deep pages");

    // search_mail_sorted must find "00000" on page 0 and reach "00001" on the last page!
    let filter = parse("topic").unwrap();
    let (search_p0, _) = s
        .search_mail_sorted("a", &Scope::Folder("Inbox".into()), &filter, 0, 0, by_size_desc, &|| false)
        .unwrap();
    assert_eq!(search_p0[0].id, "00000", "search_mail_sorted hid oldest largest result");
    let (search_last, _) = s
        .search_mail_sorted("a", &Scope::Folder("Inbox".into()), &filter, 0, last_page, by_size_desc, &|| false)
        .unwrap();
    assert_eq!(search_last.last().map(|e| e.id.as_str()), Some("00001"), "search_mail_sorted truncated deep pages");
}

#[test]
fn p2_backfill_repairs_legacy_briefs_missing_size_importance_and_cc() {
    use crate::list_sort::{MailSort, SortDir, SortField};
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut m1 = message("Inbox", "Small normal", "Ann", "Bo", "2026-03-01T10:00:00Z", true, false, false);
    m1["size"] = json!(50);
    m1["importance"] = json!("normal");
    m1["ccRecipients"] = json!([]);
    let mut m2 = message("Inbox", "Huge high", "Lee", "Bo", "2026-03-02T10:00:00Z", true, false, false);
    m2["size"] = json!(500_000);
    m2["importance"] = json!("high");
    m2["ccRecipients"] = json!([who("Cy")]);
    s.ingest("a", "1", m1, &[]).unwrap();
    s.ingest("a", "2", m2, &[]).unwrap();

    // P2 (cc: slow forever): newly ingested brief must explicitly store empty "cc": "".
    let b1 = s.brief_json_for_test("a", "1").unwrap().unwrap();
    assert_eq!(b1.get("cc"), Some(&json!("")), "brief must store empty cc so cc: never loads whole message");

    // Simulate an upgraded legacy profile whose briefs lack size, importance, and cc.
    s.strip_legacy_brief_fields_for_test("a").unwrap();
    s.forget_body_search_index().unwrap();
    assert!(s.index_bodies(&|| false).unwrap());

    // After backfill, brief["size"], brief["importance"], and brief["cc"] are all restored.
    let b1_after = s.brief_json_for_test("a", "1").unwrap().unwrap();
    let b2_after = s.brief_json_for_test("a", "2").unwrap().unwrap();
    assert_eq!(b1_after.get("cc"), Some(&json!("")), "backfill must write empty cc on legacy briefs");
    assert_eq!(b1_after["size"].as_u64(), Some(50));
    assert_eq!(b2_after["size"].as_u64(), Some(500_000));
    assert_eq!(b2_after["importance"].as_str(), Some("high"));

    let by_size = s
        .mail_sorted(
            "a", "Inbox", "", crate::store::Start::Page(0), 0, false, false, None,
            MailSort { field: SortField::Size, dir: SortDir::Desc }, &|| false,
        )
        .unwrap();
    assert_eq!(by_size.iter().map(|e| (e.id.as_str(), e.size, e.importance)).collect::<Vec<_>>(), [
        ("2", 500_000, 1),
        ("1", 50, 0),
    ]);
}

#[test]
fn p3_body_backfill_does_not_skip_body_starting_with_arabic_tatweel() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut m = message("Inbox", "Greeting", "Ann", "Bo", "2026-03-10T10:00:00Z", false, false, false);
    m["body"]["content"] = json!(format!("{} الكلمةالمخفية", "ـ".repeat(30)));
    s.ingest("a", "tat-1", m, &[]).unwrap();

    // Simulate upgrade backfill: must NOT skip tat-1 just because first 12 chars normalize to "".
    s.forget_body_search_index().unwrap();
    assert!(s.index_bodies(&|| false).unwrap());
    assert_eq!(ids(&s, &Scope::All, "الكلمهالمخفيه"), ["tat-1"]);
}

/// Recursively sums file sizes in a directory (for measuring RocksDB on-disk size).
fn dir_size_bytes(path: &std::path::Path) -> u64 {
    let mut total = 0u64;
    if let Ok(rd) = std::fs::read_dir(path) {
        for entry in rd.flatten() {
            let p = entry.path();
            if p.is_dir() {
                total += dir_size_bytes(&p);
            } else if let Ok(meta) = entry.metadata() {
                total += meta.len();
            }
        }
    }
    total
}

/// What the text of attachments costs a search of words: the same mailbox
/// before and after its files are read, one message in ten with a file.
#[test]
fn searching_fifty_thousand_messages_stays_bounded_with_files() {
    use base64::Engine as _;
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a", &json!({"id":"a","email":"a@example.test","provider":"fixture","folders":[]})).unwrap();
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    let n = 50_000usize;
    let texts: Vec<String> = (0..16).map(|i| varied_english_text(100 + i, 4_000)).collect();
    let messages: Vec<(String, Value)> = (0..n)
        .map(|i| {
            let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
            let subject = if i % 1000 == 7 { format!("Needle {i}") } else { format!("Update {i}") };
            let mut m = message("Inbox", &subject, "Ann", "Dee", &at, true, false, i % 10 == 0);
            if i % 10 == 0 {
                let text = format!("{} {}", texts[i / 10 % texts.len()], if i % 1000 == 0 { "zeppelin" } else { "" });
                let bytes = base64::engine::general_purpose::STANDARD.encode(text);
                m["attachments"] = json!([{"name":"notes.txt","contentBytes":bytes}]);
                m["policyEvidenceVersion"] = json!(crate::pictures::POLICY_EVIDENCE_VERSION);
            }
            (format!("{i:06}"), m)
        })
        .collect();
    s.ingest_many("a", messages).unwrap();
    // The middle of five, each after the same warm-up.
    let timed = |query: &str| {
        let filter = parse(query).unwrap();
        let mut found = 0;
        let mut took: Vec<Duration> = (0..6)
            .map(|_| {
                let t = Instant::now();
                found = s.search_mail("a", &Scope::All, &filter, 0, &|| false).unwrap().len();
                t.elapsed()
            })
            .skip(1)
            .collect();
        took.sort();
        (found, took[2])
    };
    let queries = ["needle", "update", "zeppelin", "nowhere"];
    let before = queries.map(timed);
    let since = Instant::now();
    let plain = |_: crate::viewers::Kind, _: &str, bytes: Vec<u8>| Ok((String::from_utf8(bytes).unwrap(), crate::viewers::reading::Rest::All));
    crate::file_search::round(&|| Some(&s), &plain, &|| (), &|| false).unwrap();
    let kept = since.elapsed();
    let after = queries.map(timed);
    for ((query, before), after) in queries.iter().zip(before).zip(after) {
        println!("Search of {n} messages for {query}: {before:?} before their files are read, {after:?} after");
        assert!(after.1 < Duration::from_secs(1), "{query}: {after:?}");
    }
    println!("Text of 5000 files kept in {kept:?}");
    assert_eq!((before[2].0, after[2].0), (0, 50), "only the files have the word");
    assert_eq!((before[0].0, after[0].0), (50, 50));
}

/// Measures realistic 50,000-message body Bloom index size (after compaction),
/// backfill time, query times (common word, rare word, no match), and full
/// 50,000-message sorting without truncation.
#[test]
fn fifty_thousand_realistic_bodies_bloom_measurements_and_full_sorting() {
    use crate::list_sort::{MailSort, SortDir, SortField};
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config(
        "a",
        &json!({"id":"a","email":"a@example.test","provider":"outlook","folders":[]}),
    )
    .unwrap();
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    let n = 50_000usize;
    let graph_prefix = "AAMkAGI2TG93AAA0123456789abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789_";
    let oldest_id = format!("{graph_prefix}{:06}", 0);

    // Pre-generate a pool of 64 distinct realistic English & Arabic bodies (~1,200–2,000 chars each)
    // and vary each message with unique tokens so trigram distributions are realistic.
    let en_pool: Vec<String> = (0..32).map(|i| varied_english_text(100 + i, 1_400)).collect();
    let ar_pool: Vec<String> = (0..32).map(|i| varied_arabic_text(200 + i, 900)).collect();

    // Ingest in batches of 5,000 to keep peak RAM modest during setup.
    for chunk_start in (0..n).step_by(5_000) {
        let chunk_end = (chunk_start + 5_000).min(n);
        let batch: Vec<(String, Value)> = (chunk_start..chunk_end)
            .map(|i| {
                let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
                let folder = ["Inbox", "Inbox", "Inbox", "Archive", "Sent"][i % 5];
                let id = format!("{graph_prefix}{i:06}");
                let mut body = if i == 0 {
                    // Oldest message has a 20,000-char body with rare needle at the very end + largest size!
                    format!("{} rarequantumneedle99", varied_english_text(777, 20_000))
                } else if i % 2 == 0 {
                    format!("{} msgref{i} {}", en_pool[i % en_pool.len()], if i % 5 == 0 { "quarterly" } else { "routine" })
                } else {
                    format!("{} مرجع{i} {}", ar_pool[i % ar_pool.len()], if i % 2000 == 17 { "rarequantumneedle99" } else { "عادي" })
                };
                if i == 25_000 {
                    body.push_str(" rarequantumneedle99");
                }
                let mut m = message(
                    folder,
                    &format!("Note {i}"),
                    ["Ann", "Bo", "Cy"][i % 3],
                    "Dee",
                    &at,
                    i % 2 == 0,
                    i % 500 == 0,
                    i % 100 == 0,
                );
                m["body"]["content"] = json!(body);
                m["size"] = json!(if i == 0 { 9_999_999u64 } else { 1_000 + (i as u64 % 50_000) });
                m["internetMessageId"] = json!(format!("<g-{i}@example.test>"));
                (id, m)
            })
            .collect();
        s.ingest_many("a", batch).unwrap();
    }

    // Measure size WITH Bloom index (after compaction), and WITHOUT Bloom index (for delta).
    // First forget body index so we can measure baseline size + exact backfill time.
    s.forget_body_search_index().unwrap();
    drop(s);
    let db_dir = tmp.path().join("mail.rocks");
    {
        let mut opts = rocksdb::Options::default();
        opts.create_if_missing(false);
        let db = rocksdb::DB::open(&opts, &db_dir).unwrap();
        db.compact_range::<&[u8], &[u8]>(None, None);
    }
    let size_without_searchb = dir_size_bytes(&db_dir);

    // Reopen and time full 50,000-message background backfill.
    let s = Store::open(tmp.path()).unwrap();
    let t_backfill = Instant::now();
    assert!(s.index_bodies(&|| false).unwrap());
    let backfill_elapsed = t_backfill.elapsed();
    assert!(s.search_body_ready());
    let searchb_count = s.count_search_postings("searchb").unwrap();
    assert_eq!(searchb_count, n);

    // Query timings (before closing for compaction, hot cache like a running app).
    let t_common = Instant::now();
    let common_hits = s.search_mail("a", &Scope::All, &parse("body:quarterly").unwrap(), 0, &|| false).unwrap();
    let common_elapsed = t_common.elapsed();
    assert_eq!(common_hits.len(), PAGE + 1);

    let t_rare = Instant::now();
    let (rare_hits, rare_inc) = s
        .search_mail_checked("a", &Scope::All, &parse("rarequantumneedle99").unwrap(), 0, &|| false)
        .unwrap();
    let rare_elapsed = t_rare.elapsed();
    assert!(!rare_inc);
    assert!(rare_hits.iter().any(|e| e.id == oldest_id), "must find rare word at end of oldest 20k body");

    let t_nomatch = Instant::now();
    let (none_hits, none_inc) = s
        .search_mail_checked("a", &Scope::All, &parse("body:xyznonexistenttoken42").unwrap(), 0, &|| false)
        .unwrap();
    let nomatch_elapsed = t_nomatch.elapsed();
    assert!(!none_inc && none_hits.is_empty());

    // Full 50,000-message sorting without truncation:
    // Inbox has 30,000 messages; oldest_id (index 0) is the largest -> must appear FIRST on page 0!
    let t_sort_size = Instant::now();
    let by_size = s
        .mail_sorted(
            "a",
            "Inbox",
            "",
            crate::store::Start::Page(0),
            0,
            false,
            false,
            None,
            MailSort { field: SortField::Size, dir: SortDir::Desc },
            &|| false,
        )
        .unwrap();
    let sort_size_elapsed = t_sort_size.elapsed();
    assert_eq!(by_size[0].id, oldest_id, "mail_sorted Size Desc must reach oldest largest message beyond 20k");

    // conversations_sorted oldest-first (Date Asc) across 30,000 conversations in Inbox -> zero-decrypt fast path!
    let t_conv_asc = Instant::now();
    let conv_asc = s
        .conversations_sorted(
            "a",
            "Inbox",
            0,
            "",
            None,
            MailSort { field: SortField::Date, dir: SortDir::Asc },
            &|| false,
        )
        .unwrap();
    let conv_asc_elapsed = t_conv_asc.elapsed();
    assert_eq!(conv_asc[0].id, oldest_id, "conversations_sorted Date Asc must start at oldest");

    // Cancellation stops sorting immediately.
    let cancelled_rows = s
        .mail_sorted(
            "a",
            "Inbox",
            "",
            crate::store::Start::Page(0),
            0,
            false,
            false,
            None,
            MailSort { field: SortField::Size, dir: SortDir::Desc },
            &|| true,
        )
        .unwrap();
    assert!(cancelled_rows.is_empty());

    // Measure compacted on-disk size WITH searchb.
    drop(s);
    {
        let mut opts = rocksdb::Options::default();
        opts.create_if_missing(false);
        let db = rocksdb::DB::open(&opts, &db_dir).unwrap();
        db.compact_range::<&[u8], &[u8]>(None, None);
    }
    let size_with_searchb = dir_size_bytes(&db_dir);
    let delta_mb = size_with_searchb.saturating_sub(size_without_searchb) as f64 / (1024.0 * 1024.0);
    println!(
        "50k realistic benchmark: db_without={:.1}MB db_with={:.1}MB searchb_delta={:.1}MB backfill={:?} common={:?} rare={:?} ({} hits) nomatch={:?} sort_size={:?} conv_date_asc={:?}",
        size_without_searchb as f64 / (1024.0 * 1024.0),
        size_with_searchb as f64 / (1024.0 * 1024.0),
        delta_mb,
        backfill_elapsed,
        common_elapsed,
        rare_elapsed,
        rare_hits.len(),
        nomatch_elapsed,
        sort_size_elapsed,
        conv_asc_elapsed,
    );
    assert!(common_elapsed < Duration::from_millis(250), "common word too slow: {common_elapsed:?}");
    assert!(rare_elapsed < Duration::from_secs(2), "rare word too slow: {rare_elapsed:?}");
    assert!(nomatch_elapsed < Duration::from_secs(2), "no match too slow: {nomatch_elapsed:?}");
    assert!(conv_asc_elapsed < Duration::from_secs(2), "conv Date Asc too slow: {conv_asc_elapsed:?}");
    assert!(sort_size_elapsed < Duration::from_secs(5), "mail_sorted Size Desc too slow: {sort_size_elapsed:?}");

    // S3 measurement: reopen the 50,000-message profile and measure the post-startup
    // key-only background audit (`audit_body_index` via `index_bodies`).
    let open_t0 = Instant::now();
    let s = Store::open(tmp.path()).unwrap();
    let reopen_elapsed = open_t0.elapsed();
    let audit_t0 = Instant::now();
    let audited = s.index_bodies(&|| false).unwrap();
    let audit_elapsed = audit_t0.elapsed();
    eprintln!(
        "50K S3 AUDIT: reopen={reopen_elapsed:?}, clean_audit={audit_elapsed:?}, repaired={audited}"
    );
    assert!(!audited, "clean 50k profile must need zero repairs");
    assert!(audit_elapsed < Duration::from_secs(3), "50k background audit too slow: {audit_elapsed:?}");
}

#[test]
fn s3_downgrade_write_after_body_index_complete_is_detected_and_reindexed() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let mut m1 = message("Inbox", "Original", "Ann", "Bo", "2026-03-10T10:00:00Z", false, false, false);
    m1["body"]["content"] = json!("initial body before downgrade");
    s.ingest("a", "1", m1, &[]).unwrap();
    assert!(s.search_body_ready());
    assert_eq!(ids(&s, &Scope::All, "initial"), ["1"]);

    // Simulate an older Bareed version writing after the index was marked complete:
    // - adds new message "old-new" with no searchb and missing size/importance/cc in brief,
    // - overwrites "1"'s body in place under the SAME (folder, sort, id) with "downgradeupdated99",
    // - leaves an orphaned searchb entry for a deleted/moved message "orphan-1".
    let mut m_new = message("Inbox", "From older Bareed", "Lee", "Bo", "2026-03-11T10:00:00Z", false, false, false);
    m_new["size"] = json!(12345);
    m_new["importance"] = json!("high");
    m_new["body"]["content"] = json!("written by older bareed downgradeword77");
    s.simulate_older_bareed_write_for_test(
        "a",
        "old-new",
        m_new,
        "1",
        "overwritten body with downgradeupdated99",
        "Inbox",
        "orphan-1",
    )
    .unwrap();
    drop(s);

    // Reopen: startup must NOT block, and background index_bodies must detect and repair all three!
    let s = Store::open(tmp.path()).unwrap();
    assert!(s.index_bodies(&|| false).unwrap(), "background check must notice downgrade writes");
    assert!(s.search_body_ready());
    assert_eq!(ids(&s, &Scope::All, "downgradeword77"), ["old-new"]);
    assert_eq!(ids(&s, &Scope::All, "downgradeupdated99"), ["1"]);
    // Repaired brief must carry size, importance, and empty cc.
    let b_new = s.brief_json_for_test("a", "old-new").unwrap().unwrap();
    assert_eq!(b_new["size"].as_u64(), Some(12345));
    assert_eq!(b_new["importance"].as_str(), Some("high"));
    assert_eq!(b_new.get("cc"), Some(&json!("")));
    // Orphaned searchb entry must be cleaned up.
    let has_orphan = s
        .raw_namespace_keys("searchb")
        .unwrap()
        .into_iter()
        .any(|k| String::from_utf8_lossy(&k).contains("orphan-1"));
    assert!(!has_orphan, "orphaned searchb key from downgrade delete/move must be removed");
}

#[test]
fn v3_audit_body_index_uses_single_snapshot_and_rechecks_before_deleting_orphans() {
    let tmp = tempfile::tempdir().unwrap();
    let s = std::sync::Arc::new(Store::open(tmp.path()).unwrap());
    let mut m1 = message("Inbox", "Initial", "Ann", "Bo", "2026-03-10T10:00:00Z", false, false, false);
    m1["body"]["content"] = json!("seed body alpha");
    s.ingest("a", "1", m1, &[]).unwrap();

    // Plant an orphan `searchb` entry at the exact (account, folder, sort, id) key
    // of a message "race-1" that does NOT exist when the snapshot is taken, then
    // concurrently ingest "race-1" right before orphan deletion runs.
    let stamp = "2026-03-12T12:00:00Z";
    let mut race_msg = message("Inbox", "Concurrent arrival", "Cy", "Bo", stamp, false, false, false);
    race_msg["body"]["content"] = json!("concurrently ingested unique9988 body");
    s.simulate_older_bareed_write_for_test(
        "a",
        "unused-old",
        message("Inbox", "Unused", "Lee", "Bo", "2026-03-09T10:00:00Z", false, false, false),
        "1",
        "seed body alpha",
        "Inbox",
        "race-orphan",
    )
    .unwrap();
    // Plant a candidate orphan at the exact future `searchb` key of "race-1" (by
    // ingesting "race-1", deleting its `list`, `record`, and `brief` keys so the
    // snapshot sees searchb-only, and then concurrently ingesting "race-1" inside
    // `audit_orphan_hook` right before orphan deletion!).
    s.ingest("a", "race-1", race_msg.clone(), &[]).unwrap();
    let mut to_remove: Vec<Vec<u8>> = Vec::new();
    for ns in ["list", "record", "brief", "search2"] {
        for k in s.raw_namespace_keys(ns).unwrap() {
            if String::from_utf8_lossy(&k).contains("race-1") {
                to_remove.push(k);
            }
        }
    }
    assert!(!to_remove.is_empty());
    s.delete_raw_keys_for_test(&to_remove).unwrap();

    let s_bg = s.clone();
    let race_clone = race_msg.clone();
    *s.audit_orphan_hook.lock().unwrap() = Some(Box::new(move || {
        // Concurrent writer ingests "race-1" AFTER the snapshot saw it as an orphan!
        s_bg.ingest("a", "race-1", race_clone, &[]).unwrap();
    }));

    assert!(s.audit_body_index(&|| false).unwrap());
    // "race-1"'s valid searchb entry MUST NOT have been deleted by the stale orphan pass!
    assert_eq!(
        ids(&s, &Scope::All, "unique9988"),
        ["race-1"],
        "audit must recheck inside write tx and never delete a concurrently inserted valid searchb entry"
    );
    // Genuine orphan "race-orphan" MUST still be cleaned up.
    let still_orphan = s
        .raw_namespace_keys("searchb")
        .unwrap()
        .into_iter()
        .any(|k| String::from_utf8_lossy(&k).contains("race-orphan"));
    assert!(!still_orphan, "genuine orphan must still be deleted");
}

#[test]
fn final_review_pending_purge_excludes_retained_body_for_short_and_long_queries_until_failure_restores() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config(
        "a",
        &json!({
            "id": "a",
            "email": "me@x.test",
            "provider": "imap",
            "folders": [
                {"id": "Inbox", "name": "Inbox", "role": "inbox", "verified": true},
                {"id": "Trash", "name": "Trash", "role": "trash", "verified": true}
            ]
        }),
    )
    .unwrap();
    s.folder_coverage(
        "a",
        "Trash",
        &json!({"read": true, "move": true, "purge": true, "verified": true, "validity": 7}),
    )
    .unwrap();

    let mut m = message(
        "Trash",
        "Status update",
        "Ann",
        "Bo",
        "2026-03-10T10:00:00Z",
        true,
        false,
        false,
    );
    m["remote"] = json!("uid-1");
    m["body"]["content"] = json!("Notes about zx and quasar token.");
    s.ingest("a", "p1", m, &[]).unwrap();

    let trash_scope = Scope::Folder("Trash".into());
    for q in ["zx", "body:zx", "quasar", "body:quasar", "Status zx"] {
        assert_eq!(ids(&s, &Scope::All, q), ["p1"], "before purge: All {q}");
        assert_eq!(ids(&s, &trash_scope, q), ["p1"], "before purge: Trash {q}");
    }

    // Queue permanent deletion on the remote account without server confirmation yet.
    let snap = s.folder_snapshot("a").unwrap();
    let mut ev = s
        .start_folder(
            "a",
            &json!({
                "folder": "provider:Trash",
                "incarnation": snap["incarnation"],
                "revision": snap["revision"],
                "offline": true,
                "expectedMode": "purge",
                "onlyMessage": "p1",
            }),
            false,
            || true,
        )
        .unwrap();
    assert_eq!(ev["phase"], "confirm");
    ev = s.folder_command("a", &ev, "folder-confirm").unwrap();
    while ev["more"] == true {
        ev = s.folder_command("a", &ev, "folder-step").unwrap();
    }
    assert_eq!(ev["phase"], "queued");

    // The message is still on disk with its retained body while awaiting server confirmation,
    // but search MUST exclude its body across both short-query fallback and Bloom paths.
    let queued_rec = s.record("a", "Mail", "p1").unwrap();
    assert!(queued_rec["pendingPurge"].is_string());
    assert!(queued_rec["body"]["content"].as_str().unwrap().contains("zx"));
    assert!(
        crate::body_index::extract_body_text(&queued_rec).is_empty(),
        "extract_body_text must return empty for pendingPurge records"
    );
    for q in ["zx", "body:zx", "quasar", "body:quasar", "Status zx"] {
        assert!(
            ids(&s, &Scope::All, q).is_empty(),
            "pendingPurge retained body must not match All query {q}"
        );
        assert!(
            ids(&s, &trash_scope, q).is_empty(),
            "pendingPurge retained body must not match Trash query {q}"
        );
    }

    // When the server refuses the purge and the message returns, its body becomes searchable again.
    let pending = s.pending("a").unwrap();
    assert_eq!(pending.len(), 1);
    let (pk, pv) = &pending[0];
    s.settle_folder("a", pk, pv, &json!({"refused": true, "reason": "Permission denied"}))
        .unwrap();
    let restored = s.record("a", "Mail", "p1").unwrap();
    assert!(restored["pendingPurge"].is_null());
    for q in ["zx", "body:zx", "quasar", "body:quasar", "Status zx"] {
        assert_eq!(ids(&s, &Scope::All, q), ["p1"], "after purge failure: All {q}");
        assert_eq!(ids(&s, &trash_scope, q), ["p1"], "after purge failure: Trash {q}");
    }
}

#[test]
fn or_not_sizes_files_and_hidden_recipients() {
    let (_tmp, s) = mailbox();
    let mut m = message("Sent", "Plans", "Me", "Lee", "2026-03-20T12:00:00Z", true, false, true);
    m["bccRecipients"] = json!([who("Zed")]);
    m["attachments"] = json!([{"id":"f1","name":"Floor plan.pdf"}]);
    m["size"] = json!(6_000_000);
    m["categories"] = json!(["Home"]);
    s.ingest("a", "6", m, &[]).unwrap();
    let all = Scope::All;
    let cases: &[(&str, &[&str])] = &[
        ("lunch OR budget", &["4", "2", "5"]),
        ("lunch OR budget to:ann", &["2", "5"]),
        ("lunch OR budget -from:lee", &["4", "5"]),
        ("from:ann OR from:bo is:unread", &["1", "5"]),
        ("quarterly NOT draft", &["1"]),
        ("-quarterly -lunch", &["6", "5"]),
        ("has:attachment -has:attachment", &[]),
        ("category:home OR budget", &["6", "5"]),
        ("-category:home from:me", &["4"]),
        ("size:>5mb", &["6"]),
        ("bcc:zed", &["6"]),
        ("participants:zed OR participants:cy", &["6", "3"]),
        ("participants:lee", &["6", "4", "2"]),
        ("filename:\"floor plan\"", &["6"]),
        ("filename:roof", &[]),
        ("received:2026-03-10 OR received:2026-01-05", &["1", "5"]),
    ];
    for (q, want) in cases {
        assert_eq!(ids(&s, &all, q), *want, "{q}");
    }
    // Pages of an OR neither repeat nor lose a message.
    for i in 0..120 {
        let subject = if i % 2 == 0 { "Apple pear" } else { "Pear" };
        s.ingest("a", &format!("p{i:03}"), message("Inbox", subject, "Ann", "Bo", &format!("2025-01-01T{:02}:{:02}:00Z", i / 60, i % 60), true, false, false), &[]).unwrap();
    }
    let f = parse("apple OR pear").unwrap();
    let mut seen = vec![];
    for page in 0..3 {
        seen.extend(s.search_mail("a", &all, &f, page, &|| false).unwrap().into_iter().take(PAGE).map(|e| e.id));
    }
    assert_eq!(seen.len(), 120);
    seen.sort();
    seen.dedup();
    assert_eq!(seen.len(), 120);
}

#[test]
fn a_whole_address_and_to_me_match_exactly() {
    let (_tmp, s) = mailbox();
    s.save_config("a", &json!({"id":"a","provider":"imap","email":"me@x.test","aliases":["Sales@x.test"],"folders":[]})).unwrap();
    let to = |own: &str| json!([{"emailAddress":{"name":"","address":own}}]);
    for (id, from, address) in [("j", "Joann", "me@x.test"), ("k", "Kim", "sales@x.test"), ("l", "Leo", "presales@x.test")] {
        let mut m = message("Inbox", "Hello", from, "Bo", "2026-04-01T12:00:00Z", true, false, false);
        m["toRecipients"] = to(address);
        m["ccRecipients"] = to("joann@x.test");
        s.ingest("a", id, m, &[]).unwrap();
    }
    let all = Scope::All;
    assert_eq!(ids(&s, &all, "from:ann@x.test"), ["1", "3"], "not joann@x.test");
    assert_eq!(ids(&s, &all, "from:joann@x.test"), ["j"]);
    assert_eq!(ids(&s, &all, "to:sales@x.test"), ["k"]);
    assert!(ids(&s, &all, "cc:ann@x.test").is_empty());
    let mut mine = ids(&s, &all, "to:me");
    mine.sort();
    assert_eq!(mine, ["j", "k"], "the other address of the account too, and no part of one");
}

#[test]
fn free_words_cover_people_and_names_before_and_after_reindex_and_restart() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config(
        "a",
        &json!({"id":"a","email":"me@x.test","provider":"imap",
        "folders":[{"id":"Sent","name":"Sent","role":"sent"}]}),
    )
    .unwrap();
    let mut m = message(
        "Sent",
        "Plans",
        "Me",
        "Khaled",
        "2026-03-20T12:00:00Z",
        true,
        false,
        true,
    );
    m["ccRecipients"] = json!([who("Mariam")]);
    m["bccRecipients"] = json!([who("Nadia")]);
    m["attachments"] = json!([{"id":"f","name":"ميزانية 2026.pdf"}]);
    m["body"]["content"] = json!(format!("{} riverbank", "intro ".repeat(150)));
    // Use the sync path so a later recipient patch updates the same record.
    s.merge_remote("a", "remote-sent", &m, &[]).unwrap();
    let id = s.remote_id("a", "remote-sent").unwrap().unwrap();
    let verify = |s: &Store| {
        for q in [
            "khaled",
            "mariam@x.test",
            "nadia",
            "ميزانية",
            "2026.pdf",
            "khaled AND mariam riverbank",
            "nadia OR nowhere",
            "ميزانية NOT body:nadia",
        ] {
            assert_eq!(ids(s, &Scope::All, q), [id.as_str()], "{q}");
        }
        for q in [
            "body:khaled",
            "body:ميزانية",
            "subject:nadia",
            "plans NOT mariam",
            "filename:riverbank",
        ] {
            assert!(ids(s, &Scope::All, q).is_empty(), "{q}");
        }
        assert!(search(s, &Scope::All, "riverbank")[0].preview.contains("riverbank"));
    };
    verify(&s);
    let saved = crate::store::SavedSearch {
        name: "تقرير 2026".into(),
        query: "khaled AND ميزانية".into(),
        scope: "With subfolders".into(),
        folder: "Sent".into(),
    };
    s.save_searches("a", std::slice::from_ref(&saved)).unwrap();
    s.forget_body_search_index().unwrap();
    drop(s);
    let s = Store::open(tmp.path()).unwrap();
    s.index_bodies(&|| false).unwrap();
    verify(&s);
    assert_eq!(s.saved_searches("a").unwrap(), [saved]);
    let patch = json!({"ccRecipients":[who("Salma")]});
    s.merge_remote("a", "remote-sent", &patch, &[]).unwrap();
    assert_eq!(s.remote_id("a", "remote-sent").unwrap().as_ref(), Some(&id));
    assert!(ids(&s, &Scope::All, "mariam").is_empty());
    assert_eq!(ids(&s, &Scope::All, "salma"), [id]);
}

#[test]
fn mention_search_uses_current_aliases_and_text_beyond_the_preview() {
    let (_tmp, s) = mailbox();
    let account = |aliases: Vec<&str>| json!({"id":"a","provider":"imap","email":"me@x.test","aliases":aliases,"folders":[]});
    s.save_config("a", &account(vec!["Sales@x.test"])).unwrap();
    for (id, text) in [("direct", "@me"), ("alias", "@Sales"), ("other", "ann@me")] {
        let mut m = message("Inbox", "Report", "Ann", "Bo", "2026-03-12T12:00:00Z", false, true, true);
        m["body"]["content"] = json!(format!("{} {text}", "words ".repeat(40)));
        m["categories"] = json!(["Blue"]);
        s.ingest("a", id, m, &[]).unwrap();
    }
    let scope = Scope::Folder("Inbox".into());
    let q = "report from:ann to:bo is:unread is:starred has:attachment category:Blue after:2026-03-11 before:2026-03-14 is:mentioned";
    let mut hits = ids(&s, &scope, q);
    hits.sort();
    assert_eq!(hits, ["alias", "direct"]);
    assert_eq!(ids(&s, &scope, "category:Blue NOT is:mentioned"), ["other"]);
    s.save_config("a", &account(vec![])).unwrap();
    assert_eq!(ids(&s, &scope, q), ["direct"]);
}

#[test]
fn recent_filters_survive_restart_and_forgetting_only_affects_one_mailbox() {
    let dir = tempfile::tempdir().unwrap();
    let query = "from:ann is:mentioned is:unread";
    {
        let s = Store::open(dir.path()).unwrap();
        for id in ["personal", "work"] {
            s.save_config(id, &json!({"id":id,"provider":"imap","email":format!("{id}@x.test"),"folders":[]}))
                .unwrap();
            s.save_recent_searches(id, &[query.to_owned()]).unwrap();
        }
    }
    {
        let s = Store::open(dir.path()).unwrap();
        assert_eq!(s.recent_searches("personal").unwrap(), [query]);
        s.save_recent_searches("personal", &[]).unwrap();
    }
    let s = Store::open(dir.path()).unwrap();
    assert!(s.recent_searches("personal").unwrap().is_empty());
    assert_eq!(s.recent_searches("work").unwrap(), [query]);
}

/// Lists mail as the window does when conversations are on.
fn grouped(
    s: &Store,
    query: &str,
    reach: crate::search::Reach,
    expanded: &str,
    prefix: Vec<Entry>,
) -> Vec<Entry> {
    use crate::reader::{read, Data, MailWindow, Query};
    let q = Query::List {
        account: "a".into(),
        kind: "Mail".into(),
        tab: None,
        inbox_folder: None,
        reach,
        after: None,
        page: 0,
        window: MailWindow {
            pages: 1,
            prefix,
            ..Default::default()
        },
        label: false,
        conversations: true,
        folder: "Inbox".into(),
        query: query.into(),
        expanded: expanded.into(),
        sort: crate::list_sort::MailSort::default(),
        picked: vec![],
    };
    let Ok(Data::List(rows, ..)) = read(s, q, 0, &mut None, || false) else {
        panic!("no list")
    };
    rows
}
fn threaded(mut m: Value, conversation: &str) -> Value {
    m["conversationId"] = json!(conversation);
    m
}

#[test]
fn search_results_are_listed_as_conversations() {
    use crate::search::Reach;
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config(
        "a",
        &json!({"id":"a","email":"bo@x.test","provider":"imap","folders":[]}),
    )
    .unwrap();
    s.index_conversations().unwrap();
    let day = |n: u32| format!("2026-03-{n:02}T12:00:00Z");
    for (id, m) in [
        (
            "1",
            threaded(
                message("Inbox", "Plan", "Ann", "Bo", &day(1), true, true, false),
                "A",
            ),
        ),
        (
            "2",
            threaded(
                message("Archive", "Plan", "Ann", "Bo", &day(2), true, false, false),
                "A",
            ),
        ),
        (
            "3",
            threaded(
                message("Inbox", "Plan", "Cy", "Bo", &day(3), true, false, false),
                "B",
            ),
        ),
        (
            "4",
            threaded(
                message(
                    "Inbox",
                    "Re: Plan",
                    "Lee",
                    "Bo",
                    &day(4),
                    false,
                    false,
                    true,
                ),
                "A",
            ),
        ),
        (
            "5",
            threaded(
                message("Inbox", "Lunch", "Lee", "Bo", &day(5), false, false, false),
                "A",
            ),
        ),
    ] {
        s.ingest("a", id, m, &[]).unwrap();
    }
    let rows = grouped(&s, "plan", Reach::Mailbox, "", vec![]);
    let listed: Vec<(&str, usize)> = rows
        .iter()
        .map(|r| (r.id.as_str(), r.members.len()))
        .collect();
    // One row for each conversation in each folder, the newest message first;
    // a message that was not found is not counted.
    assert_eq!(listed, [("4", 2), ("3", 1), ("2", 1)]);
    let top = &rows[0];
    assert_eq!((top.count, top.unread_count, top.unread), (2, 1, true));
    assert!(
        top.flagged && top.attach,
        "what one message has, its row shows"
    );
    assert!(
        top.subtitle.contains("Lee") && top.subtitle.contains("Ann"),
        "{}",
        top.subtitle
    );
    assert_eq!(top.members, ["4", "1"]);

    let open = grouped(&s, "plan", Reach::Mailbox, top.group_key(), vec![]);
    let listed: Vec<(&str, bool)> = open.iter().map(|r| (r.id.as_str(), r.child)).collect();
    assert_eq!(listed[..3], [("4", false), ("4", true), ("1", true)]);
    assert!(
        !open[1].flagged && open[2].flagged,
        "a message under it shows its own marks"
    );
}

#[test]
fn conversations_of_two_inboxes_stay_apart() {
    use crate::search::Reach;
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.index_conversations().unwrap();
    for account in ["a", "b"] {
        let config = json!({"id":account,"email":format!("{account}@x.test"),"provider":"imap",
            "folders":[{"id":"Inbox","name":"Inbox","role":"inbox"}]});
        s.save_config(account, &config).unwrap();
        for (n, id) in ["1", "2"].iter().enumerate() {
            let at = format!("2026-03-0{}T12:00:00Z", n + 1);
            let m = message("Inbox", "Plan", "Ann", "Bo", &at, n == 0, false, false);
            s.ingest(account, id, threaded(m, "same"), &[]).unwrap();
        }
    }
    let rows = grouped(&s, "", Reach::Inboxes, "", vec![]);
    assert_eq!(rows.len(), 2);
    for row in &rows {
        assert_eq!((row.count, row.unread_count), (2, 1));
    }
    assert_ne!(rows[0].mailbox, rows[1].mailbox);
    // Both have the same conversation, and only the one chosen is opened.
    assert_eq!(rows[0].conversation, rows[1].conversation);
    assert_ne!(rows[0].group_key(), rows[1].group_key());
    for (chosen, row) in rows.iter().enumerate() {
        let open = grouped(&s, "", Reach::Inboxes, row.group_key(), vec![]);
        assert_eq!(open.iter().filter(|r| r.child).count(), 2);
        let tops: Vec<usize> = (0..open.len()).filter(|i| !open[*i].child).collect();
        let next = open.get(tops[chosen] + 1).unwrap();
        assert!(next.child && next.mailbox == row.mailbox);
    }
}

#[test]
fn a_conversation_opens_in_one_folder_of_the_results() {
    use crate::search::Reach;
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config(
        "a",
        &json!({"id":"a","email":"bo@x.test","provider":"imap","folders":[]}),
    )
    .unwrap();
    s.index_conversations().unwrap();
    for (n, (id, folder)) in [
        ("1", "Inbox"),
        ("2", "Inbox"),
        ("3", "Archive"),
        ("4", "Archive"),
    ]
    .into_iter()
    .enumerate()
    {
        let at = format!("2026-03-0{}T12:00:00Z", n + 1);
        let m = message(folder, "Plan", "Ann", "Bo", &at, true, false, false);
        s.ingest("a", id, threaded(m, "one"), &[]).unwrap();
    }
    let rows = grouped(&s, "plan", Reach::Mailbox, "", vec![]);
    assert_eq!(rows.len(), 2);
    let open = grouped(&s, "plan", Reach::Mailbox, rows[1].group_key(), vec![]);
    let listed: Vec<(&str, bool)> = open.iter().map(|r| (r.id.as_str(), r.child)).collect();
    assert_eq!(
        listed,
        [("4", false), ("2", false), ("2", true), ("1", true)]
    );
}

#[test]
fn a_search_on_the_server_that_was_left_keeps_nothing() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config(
        "a",
        &json!({"id":"a","email":"bo@x.test","provider":"imap","folders":[]}),
    )
    .unwrap();
    let cancel = crate::message_view::Cancellation::default();
    cancel.cancel();
    let body = json!({"ask":{"words":["plan"]},"folders":null});
    assert!(crate::jobs::search_online(&s, "a", &body, &cancel).is_err());
    assert!(ids(&s, &Scope::All, "plan").is_empty());
}

#[test]
fn pages_of_conversations_go_on_where_the_last_one_ended() {
    use crate::search::Reach;
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config(
        "a",
        &json!({"id":"a","email":"bo@x.test","provider":"imap","folders":[]}),
    )
    .unwrap();
    s.index_conversations().unwrap();
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    let conversations = PAGE * 2 + 20;
    let messages: Vec<(String, Value)> = (0..conversations * 2)
        .map(|i| {
            let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
            let m = message(
                "Inbox",
                &format!("Status {i}"),
                "Ann",
                "Bo",
                &at,
                true,
                false,
                false,
            );
            (format!("{i:04}"), threaded(m, &format!("c{}", i / 2)))
        })
        .collect();
    s.ingest_many("a", messages).unwrap();
    let mut rows = grouped(&s, "status", Reach::Folder, "", vec![]);
    assert_eq!(
        rows.len(),
        PAGE + 1,
        "one row more tells that there is a next page"
    );
    for pages in 2..=3 {
        rows.truncate(PAGE * (pages - 1));
        rows = grouped(&s, "status", Reach::Folder, "", rows);
        assert_eq!(rows.len(), conversations.min(PAGE * pages + 1));
    }
    assert!(
        rows.iter().all(|r| r.count == 2),
        "no message is missed or counted twice"
    );
    let mut names: Vec<&str> = rows.iter().map(|r| r.conversation.as_str()).collect();
    names.sort_unstable();
    names.dedup();
    assert_eq!(names.len(), conversations);
}

#[test]
fn pin_and_snooze_say_what_other_devices_see() {
    use crate::timed::capability::{due, notice, pins, Kept};
    assert_eq!(pins("imap", true), Kept::Server);
    for (provider, marks) in [("imap", false), ("outlook", true), ("proton-native", true)] {
        assert_eq!(pins(provider, marks), Kept::Device, "{provider}");
        assert_eq!(notice("Pin", provider, marks).unwrap().0, "pin-device");
    }
    // No provider wakes a snoozed message while Bareed is closed.
    for provider in ["imap", "outlook", "proton-native"] {
        let (name, text) = notice("Snooze", provider, true).unwrap();
        assert_eq!(name, "snooze");
        assert!(text.contains("Only this computer"), "{text}");
    }
    assert!(notice("Archive", "imap", true).is_none());

    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    let shown = |action: &str| due(Some(&s), "a", "imap", "Inbox", action).map(|n| n.0);
    // Nothing is promised about a folder that was never read, or that says no.
    assert_eq!(shown("Pin"), Some("pin-device"));
    let known = |value: Value| s.set_cursor("a", "Inbox", &value).unwrap();
    known(json!({"validity":1}));
    assert_eq!(shown("Pin"), Some("pin-device"));
    known(json!({"validity":1,"keywords":false}));
    assert_eq!(shown("Pin"), Some("pin-device"));
    assert_eq!(
        due(None, "a", "imap", "Inbox", "Pin").map(|n| n.0),
        Some("pin-device")
    );
    known(json!({"validity":1,"keywords":true}));
    assert_eq!(shown("Pin"), Some("pin-server"));
    s.close_notice("pin-server").unwrap();
    assert_eq!(shown("Pin"), None, "a closed notice stays closed");
    assert_eq!(shown("Snooze"), Some("snooze"));
}

#[test]
fn a_result_names_its_conversation_as_the_index_does() {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config(
        "a",
        &json!({"id":"a","email":"bo@x.test","provider":"imap","folders":[]}),
    )
    .unwrap();
    s.index_conversations().unwrap();
    for (id, folder, at) in [
        ("1", "Inbox", "2026-03-01T12:00:00Z"),
        ("2", "Archive", "2026-03-02T12:00:00Z"),
    ] {
        let mail = message(folder, "Plan", "Ann", "Bo", at, true, false, false);
        s.ingest("a", id, threaded(mail, "A"), &[]).unwrap();
    }
    let rows = grouped(&s, "plan", crate::search::Reach::Mailbox, "", vec![]);
    assert_eq!(rows.len(), 2, "one for each folder");
    for row in &rows {
        assert_eq!(s.thread("a", &row.conversation).unwrap().len(), 2);
    }
    assert_eq!(s.conversation_size("a", "1").unwrap(), (2, "2".to_owned()));
}
