//! The search inside attachments, with files made up here and a stand-in
//! for the engines: `viewers::tests` reads real files.
use super::*;
use crate::file_search::{round, round_beside, Round};
use crate::search::parse;
use crate::viewers::{reading::Rest, Refusal};
use base64::Engine as _;
use std::cell::RefCell;
use std::sync::Arc;

fn file(name: &str, text: &str) -> Value {
    json!({"name":name,"contentBytes":base64::engine::general_purpose::STANDARD.encode(text)})
}
fn message(subject: &str, body: &str, files: &[Value]) -> Value {
    json!({"folder":"Inbox","subject":subject,"receivedDateTime":"2026-03-01T09:00:00Z","categories":[],
        "hasAttachments":!files.is_empty(),"attachments":files,"body":{"content":body},
        "policyEvidenceVersion":crate::pictures::POLICY_EVIDENCE_VERSION,
        "from":{"emailAddress":{"name":"Ann","address":"ann@x.test"}}})
}
fn put(s: &Store, id: &str, mut msg: Value) {
    msg["remote"] = json!(format!("r{id}"));
    s.ingest("a", id, msg, &[]).unwrap();
}
fn store() -> (tempfile::TempDir, Arc<Store>) {
    let tmp = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(tmp.path()).unwrap());
    (tmp, store)
}
/// Reads what waits, a text file being its own words.
fn read(s: &Arc<Store>) -> Round {
    let plain = |_: Kind, _: &str, bytes: Vec<u8>| Ok((String::from_utf8(bytes).unwrap(), Rest::All));
    round(&|| Some(&**s), &plain, &|| (), &|| false).unwrap()
}
/// The time after which a file is tried again has passed.
fn hours_later(s: &Store) {
    for row in s.rows(key(&["filequeue"])).collect::<std::result::Result<Vec<_>, _>>().unwrap() {
        let mut value = row.1.to_vec();
        value[LEFT + 1..].fill(0);
        s.db.put(row.0, value).unwrap();
    }
}
fn find(s: &Store, query: &str) -> (Vec<Entry>, bool) {
    let (rows, missing) = s
        .search_mail_sorted("a", &Scope::All, &parse(query).unwrap(), 0, 0, Default::default(), &|| false)
        .unwrap();
    (rows, missing.reading)
}
fn ids(s: &Store, query: &str) -> Vec<String> {
    let mut ids: Vec<String> = find(s, query).0.into_iter().map(|e| e.id).collect();
    ids.sort();
    ids
}
fn kept(s: &Store, id: &str) -> [bool; 3] {
    ["filemark", "filetext", "filequeue"].map(|ns| s.db.get(key(&[ns, "a", id])).unwrap().is_some())
}

#[test]
fn words_inside_files_find_the_message_and_the_result_shows_where() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let (_tmp, s) = store();
    let long = format!("{}the zeppelin lands on Monday {}", "before it ".repeat(20), "and after ".repeat(40));
    put(&s, "1", message("Plans", "See the file", &[file("notes.txt", "nothing"), file("trip.txt", &long)]));
    put(&s, "2", message("Zeppelin", "By name", &[file("trip.txt", "a zeppelin")]));
    put(&s, "3", message("Photos", "Here", &[file("zeppelin.png", "a zeppelin")]));
    // Not read yet: said beside the results, and only for words. The name of
    // a file is known without reading it.
    assert_eq!((ids(&s, "zeppelin"), find(&s, "zeppelin").1), (vec!["2".to_owned(), "3".to_owned()], true));
    assert!(!find(&s, "from:ann").1);
    assert_eq!(kept(&s, "3"), [false; 3]);
    assert_eq!(read(&s), Round::Done);
    assert_eq!((ids(&s, "zeppelin"), find(&s, "zeppelin").1), (vec!["1".to_owned(), "2".to_owned(), "3".to_owned()], false));
    let (rows, _) = find(&s, "zeppelin");
    let row = |id: &str| rows.iter().find(|r| r.id == id).unwrap();
    let shown = crate::bidi::strip_bidi_controls(&row("1").preview);
    assert!(shown.starts_with("In trip.txt: …") && shown.contains("the zeppelin lands") && shown.ends_with('…'), "{shown}");
    assert!(shown.chars().count() < 200, "{shown}");
    assert_eq!(row("2").preview, "By name", "the subject already shows the word");
    // Each word may be somewhere else; a phrase and every other term must fit.
    assert_eq!(ids(&s, "plans monday"), ["1"]);
    assert_eq!(ids(&s, "\"zeppelin lands\" from:ann"), ["1"]);
    assert_eq!(ids(&s, "zeppelin OR photos"), ["1", "2", "3"]);
    assert!(ids(&s, "ann -zeppelin").is_empty());
    assert_eq!(ids(&s, "ann -monday"), ["2", "3"]);
    assert!(ids(&s, "body:zeppelin").is_empty() && ids(&s, "subject:monday").is_empty());
    assert!(ids(&s, "\"nothing before\"").is_empty(), "two files are not one text");
}

#[test]
fn arabic_in_a_file_is_found_as_it_is_in_a_message() {
    let (_tmp, s) = store();
    put(&s, "1", message("ملف", "مرفق", &[file("a.txt", "وصلت الرِّسالةُ الأولى ٢٠٢٦")]));
    read(&s);
    for query in ["الرسالة", "الاولى", "2026", "\"الرساله الأولى\""] {
        assert_eq!(ids(&s, query), ["1"], "{query}");
    }
}

#[test]
fn a_file_is_read_once_and_again_when_it_changes() {
    let (_tmp, s) = store();
    put(&s, "1", message("Plans", "See", &[file("a.txt", "zeppelin")]));
    read(&s);
    let reads = RefCell::new(vec![]);
    let count = |_: Kind, name: &str, bytes: Vec<u8>| {
        reads.borrow_mut().push(name.to_owned());
        Ok((String::from_utf8(bytes).unwrap(), Rest::All))
    };
    let again = || round(&|| Some(&*s), &count, &|| (), &|| false).unwrap();
    // Moved, and written again with nothing new in its files.
    let tx = s.tx();
    let old = s.mail_record("a", "1").unwrap().unwrap();
    let mut moved = old.clone();
    moved["folder"] = json!("Archive");
    s.write_mail(&tx, "a", "1", Some(&old), &moved).unwrap();
    s.commit(tx).unwrap();
    again();
    assert!(reads.borrow().is_empty());
    assert_eq!(find(&s, "zeppelin").0[0].folder, "Archive");
    // Another file: the old words go at once, the new ones come once read.
    s.set_attachments("a", "1", "r1", json!([file("a.txt", "airplane")]), json!([])).unwrap();
    assert!(ids(&s, "zeppelin").is_empty());
    again();
    assert_eq!(*reads.borrow(), ["a.txt"]);
    assert_eq!((ids(&s, "airplane"), ids(&s, "zeppelin")), (vec!["1".to_owned()], vec![]));
    // No files any more.
    s.set_attachments("a", "1", "r1", json!([]), json!([])).unwrap();
    assert_eq!((kept(&s, "1"), ids(&s, "airplane")), ([false; 3], vec![]));
}

#[test]
fn the_text_is_encrypted_and_goes_with_the_message_and_the_account() {
    let (_tmp, s) = store();
    for id in ["1", "2"] {
        put(&s, id, message("Plans", "See", &[file("secret-name.txt", "zeppelin")]));
    }
    read(&s);
    assert_eq!(kept(&s, "1"), [true, true, false]);
    for row in s.db.iterator(IteratorMode::Start) {
        let (k, v) = row.unwrap();
        for word in ["zeppelin", "secret-name"] {
            assert!(!String::from_utf8_lossy(&k).contains(word) && !String::from_utf8_lossy(&v).contains(word));
        }
    }
    let tx = s.tx();
    s.forget(&tx, "a", "1", &s.mail_record("a", "1").unwrap().unwrap()).unwrap();
    s.commit(tx).unwrap();
    assert_eq!(kept(&s, "1"), [false; 3]);
    // Waiting to be deleted for good: its files are no longer searched.
    let tx = s.tx();
    let old = s.mail_record("a", "2").unwrap().unwrap();
    let mut purged = old.clone();
    purged["pendingPurge"] = json!("job");
    s.write_mail(&tx, "a", "2", Some(&old), &purged).unwrap();
    s.commit(tx).unwrap();
    assert_eq!((kept(&s, "2"), ids(&s, "zeppelin")), ([false; 3], vec![]));
    for family in ["filemark", "filetext", "filequeue"] {
        assert!(ACCOUNT_FAMILIES.contains(&family), "{family} goes with its account");
    }
}

#[test]
fn a_file_that_cannot_be_read_is_not_tried_for_ever() {
    let (_tmp, s) = store();
    put(&s, "1", message("Plans", "See", &[file("a.txt", "bad"), file("b.txt", "zeppelin")]));
    let tried = RefCell::new(0);
    let answer = |refusal: Refusal| {
        let tried = &tried;
        move |_: Kind, name: &str, bytes: Vec<u8>| {
            *tried.borrow_mut() += 1;
            if name == "a.txt" { Err(refusal) } else { Ok((String::from_utf8(bytes).unwrap(), Rest::All)) }
        }
    };
    let go = |refusal| round(&|| Some(&*s), &answer(refusal), &|| (), &|| false).unwrap();
    // Not the file's fault: nothing is decided about it.
    assert_eq!((go(Refusal::Busy), go(Refusal::Unsealed)), (Round::Later, Round::Unable));
    assert_eq!(kept(&s, "1"), [false, false, true]);
    // Too slow: once again. What could be read is kept and found meanwhile.
    assert_eq!((go(Refusal::TooSlow), kept(&s, "1")), (Round::Done, [true, true, true]));
    assert_eq!(ids(&s, "zeppelin"), ["1"]);
    // Not in the same busy spell, though.
    let once = *tried.borrow();
    assert_eq!((go(Refusal::TooSlow), *tried.borrow()), (Round::Done, once));
    assert!(find(&s, "zeppelin").1, "it is said to be on its way");
    hours_later(&s);
    assert_eq!((go(Refusal::TooSlow), kept(&s, "1")), (Round::Done, [true, true, false]));
    assert_eq!(ids(&s, "zeppelin"), ["1"]);
    let before = *tried.borrow();
    go(Refusal::TooSlow);
    assert_eq!(*tried.borrow(), before);
    // Damaged: known at once to have no words.
    put(&s, "2", message("Other", "See", &[file("a.txt", "bad")]));
    go(Refusal::Unreadable);
    assert_eq!(kept(&s, "2"), [true, false, false]);
    // Locked with a password: the same, without a word about it.
    put(&s, "3", message("Locked", "See", &[file("a.txt", "bad")]));
    assert_eq!((go(Refusal::Protected), kept(&s, "3")), (Round::Done, [true, false, false]));
    assert!(!find(&s, "zeppelin").1);
}

#[test]
fn closing_bareed_in_the_middle_of_a_file_is_no_try() {
    let (tmp, mut s) = store();
    put(&s, "1", message("Plans", "See", &[file("a.txt", "zeppelin"), file("b.txt", "airplane")]));
    for n in 0..TRIES * 2 {
        // Ended at once, as when the computer is switched off, or closed
        // while a file is read.
        let place = s.newest_waiting_files(&Default::default()).unwrap().remove(0);
        assert!(s.waiting_files(&place).unwrap().unwrap().may_try_again(), "{n}");
        let closing = std::cell::Cell::new(false);
        let read = |_: Kind, _: &str, _: Vec<u8>| {
            closing.set(true);
            Err(Refusal::Cancelled)
        };
        assert_eq!(round(&|| Some(&*s), &read, &|| (), &|| closing.get()).unwrap(), Round::Closed);
        drop(s);
        s = Arc::new(Store::open(tmp.path()).unwrap());
    }
    assert_eq!(read(&s), Round::Done);
    assert_eq!((ids(&s, "zeppelin"), ids(&s, "airplane")), (vec!["1".to_owned()], vec!["1".to_owned()]));
}

#[test]
fn the_newest_mail_is_read_first_and_each_file_waits_for_a_quiet_moment() {
    let (_tmp, s) = store();
    for n in 10..60 {
        let mut m = message("Plans", "See", &[file(&format!("{n}.txt"), "zeppelin"), file("b.txt", "airplane")]);
        // Stored in another order than they came.
        m["receivedDateTime"] = json!(format!("2026-03-01T09:{:02}:00Z", (n * 7) % 60));
        put(&s, &n.to_string(), m);
    }
    let (order, asked) = (RefCell::new(vec![]), RefCell::new(0));
    let note = |_: Kind, name: &str, bytes: Vec<u8>| {
        order.borrow_mut().push((name.to_owned(), *asked.borrow()));
        Ok((String::from_utf8(bytes).unwrap(), Rest::All))
    };
    round(&|| Some(&*s), &note, &|| *asked.borrow_mut() += 1, &|| false).unwrap();
    let order = order.into_inner();
    let times: Vec<u32> = order.iter().filter(|o| o.0 != "b.txt").map(|o| (o.0[..2].parse::<u32>().unwrap() * 7) % 60).collect();
    assert_eq!(times.len(), 50);
    assert!(times.windows(2).all(|w| w[0] >= w[1]), "{times:?}");
    assert!(order.windows(2).all(|w| w[0].1 < w[1].1), "it asks before every file: {order:?}");
}

#[test]
fn the_text_goes_with_a_message_however_it_is_deleted() {
    let (_tmp, s) = store();
    // Gone on the server, no longer listed there, deleted with its folder.
    type Way = fn(&Store, &str);
    let ways: [(&str, Way); 3] = [
        ("removed", |s, id| s.remove_remote("a", "Inbox", &format!("r{id}")).unwrap()),
        ("pruned", |s, id| {
            let listed: std::collections::HashSet<String> = ["1", "2", "3", "4", "5", "6", "7"].iter().filter(|other| **other != id).map(|n| format!("r{n}")).collect();
            s.prune("a", "Inbox", &listed).unwrap();
        }),
        ("erased", |s, id| s.erase_mail_for_test("a", id).unwrap()),
    ];
    // A sync also stores which message the server's one is.
    let sync = |id: &str| {
        put(&s, id, message("Plans", "See", &[file("a.txt", "zeppelin")]));
        s.bind_remote("a", &format!("r{id}"), id).unwrap();
    };
    ["1", "2", "3", "7"].into_iter().for_each(sync);
    read(&s);
    // The last three still wait to be read.
    ["4", "5", "6"].into_iter().for_each(sync);
    for (id, (how, delete)) in ["1", "2", "3", "4", "5", "6"].into_iter().zip(ways.iter().cycle()) {
        assert_eq!(kept(&s, id), if id < "4" { [true, true, false] } else { [false, false, true] }, "{how} {id}");
        delete(&s, id);
        assert!(s.mail_record("a", id).unwrap().is_none(), "{how} {id}");
        assert_eq!(kept(&s, id), [false; 3], "{how} {id}");
    }
    assert_eq!(ids(&s, "zeppelin"), ["7"]);
}

fn change(s: &Store, id: &str, to: impl Fn(&mut Value)) {
    let old = s.mail_record("a", id).unwrap().unwrap();
    let mut new = old.clone();
    to(&mut new);
    let tx = s.tx();
    s.write_mail(&tx, "a", id, Some(&old), &new).unwrap();
    s.commit(tx).unwrap();
}

#[test]
fn files_of_junk_suspicious_and_blocked_mail_are_not_opened() {
    let (_tmp, s) = store();
    s.save_config("a", &json!({"id":"a","email":"me@y.test","provider":"imap","folders":[
        {"id":"Inbox","name":"Inbox","role":"inbox"},{"id":"Unwanted","name":"Unwanted","role":"junk"}]})).unwrap();
    s.set_blocked_sender("a", "eve@z.test", true).unwrap();
    let with = |folder: &str, from: &str, junk: bool| {
        let mut m = message("Plans", "See", &[file("a.txt", "zeppelin")]);
        m["folder"] = json!(folder);
        m["from"]["emailAddress"]["address"] = json!(from);
        m["isJunk"] = json!(junk);
        m
    };
    put(&s, "1", with("Unwanted", "ann@x.test", false));
    put(&s, "2", with("Inbox", "ann@x.test", true));
    put(&s, "3", with("Inbox", "eve@z.test", false));
    put(&s, "4", with("Inbox", "ann@x.test", false));
    let opened = RefCell::new(0);
    let go = || {
        let count = |_: Kind, _: &str, bytes: Vec<u8>| {
            *opened.borrow_mut() += 1;
            Ok((String::from_utf8(bytes).unwrap(), Rest::All))
        };
        assert_eq!(round(&|| Some(&*s), &count, &|| (), &|| false).unwrap(), Round::Done);
        opened.take()
    };
    assert_eq!((go(), ids(&s, "zeppelin")), (1, vec!["4".to_owned()]));
    assert!(!find(&s, "zeppelin").1, "nothing is said to be on its way");
    for id in ["1", "2", "3"] {
        assert_eq!(kept(&s, id), [false; 3], "{id}");
    }
    // Moved out, marked as not junk, and the sender let through again.
    change(&s, "1", |m| m["folder"] = json!("Inbox"));
    assert_eq!((go(), ids(&s, "zeppelin")), (1, vec!["1".to_owned(), "4".to_owned()]));
    change(&s, "2", |m| m["notJunkOverride"] = json!(true));
    assert_eq!((go(), ids(&s, "zeppelin").len()), (1, 3));
    s.set_blocked_sender("a", "eve@z.test", false).unwrap();
    assert_eq!((go(), ids(&s, "zeppelin").len()), (1, 4));
    // It moved to Junk, or its sender was blocked, while it waited.
    put(&s, "5", with("Inbox", "ann@x.test", false));
    put(&s, "6", with("Inbox", "bob@z.test", false));
    change(&s, "5", |m| m["folder"] = json!("Unwanted"));
    s.set_blocked_sender("a", "bob@z.test", true).unwrap();
    assert_eq!(go(), 0);
    assert_eq!((kept(&s, "5"), kept(&s, "6")), ([false; 3], [false; 3]));
}

fn with_junk() -> (tempfile::TempDir, Arc<Store>) {
    let (tmp, s) = store();
    s.save_config("a", &json!({"id":"a","email":"me@y.test","provider":"imap","folders":[
        {"id":"Inbox","name":"Inbox","role":"inbox"},{"id":"Unwanted","name":"Unwanted","role":"junk"}]})).unwrap();
    (tmp, s)
}

#[test]
fn a_message_moved_away_between_two_files_has_no_more_of_them_opened() {
    for how in ["junk", "blocked", "deleted"] {
        let (_tmp, s) = with_junk();
        put(&s, "1", message("Plans", "See", &[file("a.txt", "zeppelin"), file("b.txt", "airplane")]));
        let opened = RefCell::new(vec![]);
        let meanwhile = |_: Kind, name: &str, bytes: Vec<u8>| {
            opened.borrow_mut().push(name.to_owned());
            match how {
                "junk" => change(&s, "1", |m| m["folder"] = json!("Unwanted")),
                "blocked" => assert!(s.set_blocked_sender("a", "ann@x.test", true).unwrap()),
                _ => s.erase_mail_for_test("a", "1").unwrap(),
            }
            Ok((String::from_utf8(bytes).unwrap(), Rest::All))
        };
        assert_eq!(round(&|| Some(&*s), &meanwhile, &|| (), &|| false).unwrap(), Round::Done, "{how}");
        assert_eq!((opened.take(), kept(&s, "1")), (vec!["a.txt".to_owned()], [false; 3]), "{how}");
        // Let through again: both are read, and that was no try.
        match how {
            "junk" => change(&s, "1", |m| m["folder"] = json!("Inbox")),
            "blocked" => assert!(!s.set_blocked_sender("a", "ann@x.test", false).unwrap()),
            _ => continue,
        }
        while !s.queue_older_files().unwrap() {}
        assert_eq!(s.waiting_files(&("a".into(), "1".into())).unwrap().unwrap().failed, 0, "{how}");
        read(&s);
        assert_eq!((ids(&s, "zeppelin"), ids(&s, "airplane")), (vec!["1".to_owned()], vec!["1".to_owned()]), "{how}");
    }
}

#[test]
fn text_already_read_is_searched_like_the_body_after_a_move_or_a_block() {
    let (_tmp, s) = with_junk();
    put(&s, "1", message("Plans", "See the harbour", &[file("a.txt", "zeppelin")]));
    read(&s);
    let same = |when: &str| {
        assert_eq!(kept(&s, "1"), [true, true, false], "{when}");
        assert_eq!(ids(&s, "zeppelin"), ids(&s, "harbour"), "{when}");
    };
    s.set_blocked_sender("a", "ann@x.test", true).unwrap();
    same("blocked");
    assert_eq!(ids(&s, "zeppelin"), ["1"]);
    change(&s, "1", |m| m["folder"] = json!("Unwanted"));
    same("in Junk");
    change(&s, "1", |m| m["folder"] = json!("Inbox"));
    same("back");
    // Nothing is read a second time.
    let none = |_: Kind, _: &str, _: Vec<u8>| -> std::result::Result<(String, Rest), Refusal> { panic!("read again") };
    assert_eq!(round(&|| Some(&*s), &none, &|| (), &|| false).unwrap(), Round::Done);
    assert_eq!(ids(&s, "zeppelin"), ["1"]);
}

#[test]
fn the_note_about_files_is_right_for_every_mailbox() {
    let (_tmp, s) = store();
    let missing = |account: &str| {
        let found = s.search_mail_sorted(account, &Scope::All, &parse("zeppelin").unwrap(), 0, 0, Default::default(), &|| false);
        let missing = found.unwrap().1;
        (missing.reading, missing.unreadable)
    };
    assert_eq!(missing("a"), (false, false));
    put(&s, "1", message("Plans", "See", &[file("a.txt", "zeppelin")]));
    s.ingest("b", "1", message("Plans", "See", &[file("a.txt", "zeppelin")]), &[]).unwrap();
    // As an earlier version leaves them: nothing queued, and the second
    // mailbox not come to yet.
    for account in ["a", "b"] {
        s.db.delete(key(&["filequeue", account, "1"])).unwrap();
    }
    let place = key(&["settings", OLDER]);
    s.db.delete(&place).unwrap();
    assert_eq!((missing("a"), missing("b")), ((true, false), (true, false)));
    s.db.put(&place, key(&["brief", "b"])).unwrap();
    assert_eq!((missing("a"), missing("b")), ((false, false), (true, false)));
    s.db.delete(&place).unwrap();
    // The process that reads files cannot be shut in here: that is said.
    let unsealed = |_: Kind, _: &str, _: Vec<u8>| Err(Refusal::Unsealed);
    assert_eq!(round(&|| Some(&*s), &unsealed, &|| (), &|| false).unwrap(), Round::Unable);
    assert_eq!((missing("a"), missing("b")), ((false, true), (false, true)));
    read(&s);
    assert_eq!((missing("a"), missing("b")), ((false, false), (false, false)));
}

#[test]
fn a_message_that_changes_while_its_file_is_read_keeps_no_old_text() {
    let (_tmp, s) = store();
    put(&s, "1", message("Plans", "See", &[file("a.txt", "zeppelin")]));
    let swap = |_: Kind, _: &str, bytes: Vec<u8>| {
        s.set_attachments("a", "1", "r1", json!([file("a.txt", "airplane")]), json!([])).unwrap();
        Ok((String::from_utf8(bytes).unwrap(), Rest::All))
    };
    round(&|| Some(&*s), &swap, &|| (), &|| false).unwrap();
    assert_eq!((ids(&s, "zeppelin"), kept(&s, "1")), (vec![], [false, false, true]));
    read(&s);
    assert_eq!(ids(&s, "airplane"), ["1"]);
    // Deleted meanwhile: nothing of it is left behind.
    put(&s, "2", message("Plans", "See", &[file("a.txt", "zeppelin")]));
    let delete = |_: Kind, _: &str, bytes: Vec<u8>| {
        let tx = s.tx();
        s.forget(&tx, "a", "2", &s.mail_record("a", "2").unwrap().unwrap()).unwrap();
        s.commit(tx).unwrap();
        Ok((String::from_utf8(bytes).unwrap(), Rest::All))
    };
    round(&|| Some(&*s), &delete, &|| (), &|| false).unwrap();
    assert_eq!(kept(&s, "2"), [false; 3]);
}

#[test]
fn mail_of_an_earlier_version_is_read_and_what_it_left_is_repaired() {
    let (tmp, s) = store();
    let many = OLDER_AT_ONCE + 20;
    for n in 0..many {
        let files = if n % 250 == 0 { vec![file("a.txt", "zeppelin")] } else { vec![] };
        put(&s, &format!("{n:05}"), message("Plans", "See", &files));
    }
    // As an earlier version leaves it: nothing queued.
    for n in (0..many).step_by(250) {
        s.db.delete(key(&["filequeue", "a", &format!("{n:05}")])).unwrap();
    }
    s.db.delete(key(&["settings", OLDER])).unwrap();
    assert!(ids(&s, "zeppelin").is_empty());
    assert_eq!(read(&s), Round::Done);
    assert_eq!(ids(&s, "zeppelin"), ["00000", "00250", "00500"]);
    // The earlier version writes a message again without its files' text,
    // and deletes another without deleting its text.
    let brief = s.db.get(key(&["brief", "a", "00000"])).unwrap().unwrap();
    let base = crate::body_index::base_hmac(&s.search_key);
    let msg = s.mail_record("a", "00000").unwrap().unwrap();
    let bare = crate::body_index::build_body_bloom(&base, "a", "00000", &msg, crate::body_index::brief_fingerprint(&brief));
    for k in s.body_search_keys("a", "00000", &msg) {
        s.db.put(k, &bare).unwrap();
    }
    let kept_text = ["filemark", "filetext"].map(|ns| (key(&[ns, "a", "00250"]), s.db.get(key(&[ns, "a", "00250"])).unwrap().unwrap()));
    let tx = s.tx();
    s.forget(&tx, "a", "00250", &s.mail_record("a", "00250").unwrap().unwrap()).unwrap();
    s.commit(tx).unwrap();
    for (k, v) in kept_text {
        s.db.put(k, v).unwrap();
    }
    assert_eq!(ids(&s, "zeppelin"), ["00500"]);
    drop(s);
    let s = Arc::new(Store::open(tmp.path()).unwrap());
    s.index_bodies(&|| false).unwrap();
    assert_eq!(ids(&s, "zeppelin"), ["00000", "00500"]);
    assert_eq!(kept(&s, "00250"), [false; 3]);
}

#[test]
fn a_very_long_file_is_still_found_to_the_end_of_what_is_kept() {
    let (_tmp, s) = store();
    let mut text: String = (0..200_000u32).map(|n| format!("{n:x} ")).collect();
    text.truncate(MESSAGE_TEXT - 100);
    text.push_str(" zeppelin ");
    text.push_str(&"é".repeat(200));
    text.push_str(" airplane");
    put(&s, "1", message("Plans", "See", &[file("a.txt", &text)]));
    read(&s);
    assert_eq!(ids(&s, "zeppelin"), ["1"]);
    assert!(ids(&s, "airplane").is_empty());
}

/// What is kept of a message's files: each name, how long its text is, and
/// whether the file has more.
fn kept_texts(s: &Store, id: &str) -> Vec<(String, usize, bool)> {
    let stored = s.unpack(&s.db.get(key(&["filetext", "a", id])).unwrap().unwrap()).unwrap();
    let files = stored["files"].as_array().unwrap();
    files.iter().map(|f| (val(f, "/name"), val(f, "/text").len(), f["more"] == true)).collect()
}

#[test]
fn a_file_cut_off_by_the_time_is_read_again_and_then_kept_as_far_as_it_was() {
    let (_tmp, s) = store();
    put(&s, "1", message("Plans", "See", &[file("a.txt", "zeppelin")]));
    let go = |rest: Rest| {
        let read = |_: Kind, _: &str, bytes: Vec<u8>| Ok((String::from_utf8(bytes).unwrap(), rest));
        round(&|| Some(&*s), &read, &|| (), &|| false).unwrap()
    };
    assert_eq!((go(Rest::Late), kept(&s, "1")), (Round::Done, [true, true, true]));
    assert!(find(&s, "zeppelin").1, "it is said to be on its way");
    hours_later(&s);
    assert_eq!((go(Rest::Late), kept(&s, "1")), (Round::Done, [true, true, false]));
    assert_eq!((ids(&s, "zeppelin"), kept_texts(&s, "1")), (vec!["1".to_owned()], vec![("a.txt".to_owned(), 8, true)]));
    // One that has more than is ever read is not tried again for that.
    put(&s, "2", message("Plans", "See", &[file("a.txt", "airplane")]));
    assert_eq!((go(Rest::Cut), kept(&s, "2")), (Round::Done, [true, true, false]));
    assert_eq!(kept_texts(&s, "2"), [("a.txt".to_owned(), 8, true)]);
}

#[test]
fn a_clock_that_was_set_back_does_not_put_a_try_off_for_ever() {
    let mut value = queued(1, 5);
    let now = 1_000 * AGAIN;
    for (until, waits) in [(0, false), (now, false), (now + 1, true), (now + AGAIN, true), (now + AGAIN + 1, false)] {
        value[LEFT + 1..].copy_from_slice(&until.to_be_bytes());
        assert_eq!(is_for_later(&value, now), waits, "{until}");
    }
}

#[test]
fn every_file_of_a_message_has_its_share_of_the_room() {
    assert_eq!(shares(&[100, 5, 100], 65), [30, 5, 30]);
    assert_eq!(shares(&[10, 20], 100), [10, 20]);
    assert_eq!(shares(&[90, 10], 50), [40, 10]);
    assert!(shares(&[], 50).is_empty());
    let (_tmp, s) = store();
    let long = |word: &str| format!("{word} {}", "and so on ".repeat(MESSAGE_TEXT / 10));
    put(&s, "1", message("Plans", "See", &[file("a.txt", &long("zeppelin")), file("b.txt", "airplane"), file("c.txt", &long("balloon"))]));
    read(&s);
    for word in ["zeppelin", "airplane", "balloon"] {
        assert_eq!(ids(&s, word), ["1"], "{word}");
    }
    let kept = kept_texts(&s, "1");
    assert_eq!(kept.iter().map(|k| (k.0.as_str(), k.2)).collect::<Vec<_>>(), [("a.txt", true), ("b.txt", false), ("c.txt", true)]);
    assert!(kept.iter().map(|k| k.1).sum::<usize>() <= MESSAGE_TEXT && kept[0].1.abs_diff(kept[2].1) <= 1, "{kept:?}");
}

#[test]
fn no_file_is_taken_out_while_another_is_shown() {
    let (_tmp, s) = store();
    put(&s, "1", message("Plans", "See", &[file("a.txt", "zeppelin")]));
    let none = |_: Kind, _: &str, _: Vec<u8>| -> std::result::Result<(String, Rest), Refusal> { panic!("it was read") };
    let asked = RefCell::new(0);
    let store = || {
        *asked.borrow_mut() += 1;
        Some(&*s)
    };
    assert_eq!(round_beside(&store, &none, &|| (), &|| true, &|| false).unwrap(), Round::Later);
    assert_eq!((*asked.borrow(), kept(&s, "1")), (0, [false, false, true]));
}

#[test]
fn a_word_is_found_in_a_file_however_it_is_typed() {
    let (_tmp, s) = store();
    // As the reading process gives it, in its plainest form.
    let text = "the hall has 10m2 and a stage of 25 m2, add 1\u{2044}2 cup, قال صلى الله عليه وسلم في بريد اليوم";
    put(&s, "1", message("Plans", "See", &[file("a.txt", text)]));
    put(&s, "2", message("Other", "Nothing here", &[]));
    read(&s);
    let drawn = "\u{fe91}\u{feae}\u{fef3}\u{feaa}";
    for query in ["10m²", "10m2", "m²", "½", "ﷺ", drawn, "بريد", "stage ﷺ"] {
        assert_eq!(ids(&s, query), ["1"], "{query}");
    }
    assert_eq!(ids(&s, "-10m²"), ["2"]);
    assert!(ids(&s, "10m³").is_empty());
    let shown = find(&s, "10m²").0.remove(0).preview;
    assert!(shown.contains("10m2"), "{shown}");
}

#[test]
fn files_wait_until_it_is_known_whether_their_message_is_suspicious() {
    let (_tmp, s) = store();
    let mut unjudged = message("Plans", "See", &[file("a.txt", "zeppelin")]);
    unjudged.as_object_mut().unwrap().remove("policyEvidenceVersion");
    put(&s, "1", unjudged);
    assert_eq!(kept(&s, "1"), [false; 3]);
    // Queued with the mail of an earlier version: looked at, and not opened.
    s.db.put(key(&["filequeue", "a", "1"]), queued(0, 0)).unwrap();
    let none = |_: Kind, _: &str, _: Vec<u8>| -> std::result::Result<(String, Rest), Refusal> { panic!("it was read") };
    round(&|| Some(&*s), &none, &|| (), &|| false).unwrap();
    assert_eq!(kept(&s, "1"), [false; 3]);
    s.cache_policy_headers("a", "1", "r1", &json!({"policyEvidenceVersion":crate::pictures::POLICY_EVIDENCE_VERSION})).unwrap();
    assert_eq!(kept(&s, "1"), [false, false, true]);
    read(&s);
    assert_eq!(ids(&s, "zeppelin"), ["1"]);
}

#[test]
fn mail_that_came_while_an_earlier_version_was_used_again_is_read() {
    let (_tmp, s) = store();
    put(&s, "1", message("Plans", "See", &[file("a.txt", "zeppelin")]));
    read(&s);
    s.audit_body_index(&|| false).unwrap();
    let at = || s.db.get(key(&["settings", OLDER])).unwrap();
    assert_eq!(at().as_deref(), Some(&b""[..]));
    // Nothing happens as long as no earlier version starts.
    s.audit_body_index(&|| false).unwrap();
    assert_eq!(at().as_deref(), Some(&b""[..]));
    // One stores mail without queueing it, and removes what looks left over.
    put(&s, "2", message("Plans", "See", &[file("a.txt", "airplane")]));
    s.db.delete(key(&["filequeue", "a", "2"])).unwrap();
    s.db.delete(Store::earlier_version_watch()).unwrap();
    s.audit_body_index(&|| false).unwrap();
    assert!(at().is_none());
    read(&s);
    assert_eq!((ids(&s, "airplane"), ids(&s, "zeppelin")), (vec!["2".to_owned()], vec!["1".to_owned()]));
}

#[test]
fn a_file_that_brings_bareed_down_again_and_again_is_left_out() {
    let (tmp, mut s) = store();
    put(&s, "1", message("Plans", "See", &[file("a.txt", "zeppelin")]));
    let place = ("a".to_owned(), "1".to_owned());
    let restart = |s: Arc<Store>| {
        drop(s);
        let s = Arc::new(Store::open(tmp.path()).unwrap());
        s.note_unfinished_reading().unwrap();
        s
    };
    // Closed as usual in the middle of it, more often than is allowed: the
    // reading or the window says so.
    for _ in 0..UNFINISHED * 2 {
        assert!(s.reading_begins(&place, &|| false).unwrap());
        s.reading_ended().unwrap();
        s = restart(s);
    }
    assert_eq!(kept(&s, "1"), [false, false, true]);
    for n in 1..=UNFINISHED {
        assert!(s.reading_begins(&place, &|| false).unwrap());
        s = restart(s);
        assert_eq!(kept(&s, "1"), if n < UNFINISHED { [false, false, true] } else { [true, false, false] }, "{n}");
        // Another start without a reading counts nothing.
        s = restart(s);
    }
    // Other files in its place are read.
    s.set_attachments("a", "1", "r1", json!([file("b.txt", "airplane")]), json!([])).unwrap();
    read(&s);
    assert_eq!(ids(&s, "airplane"), ["1"]);
    // A round leaves nothing behind.
    assert!(s.db.get(key(&["settings", READING])).unwrap().is_none());
}

#[test]
fn only_the_slow_file_of_a_message_is_read_again() {
    let (tmp, mut s) = with_junk();
    let files = [file("a.txt", "zeppelin"), file("b.txt", "airplane"), file("c.txt", "balloon")];
    put(&s, "1", message("Plans", "See", &files));
    let read = RefCell::new(vec![]);
    let go = |s: &Arc<Store>, slow: bool| {
        let answer = |_: Kind, name: &str, bytes: Vec<u8>| {
            read.borrow_mut().push(name.to_owned());
            if slow && name == "b.txt" { Err(Refusal::TooSlow) } else { Ok((String::from_utf8(bytes).unwrap(), Rest::All)) }
        };
        assert_eq!(round(&|| Some(&**s), &answer, &|| (), &|| false).unwrap(), Round::Done);
        read.take()
    };
    assert_eq!(go(&s, true), ["a.txt", "b.txt", "c.txt"]);
    assert_eq!((ids(&s, "zeppelin"), ids(&s, "balloon"), ids(&s, "airplane")), (vec!["1".to_owned()], vec!["1".to_owned()], vec![]));
    // It waits on through a change of the message, a move to Junk and back,
    // and another start.
    change(&s, "1", |m| m["isRead"] = json!(true));
    assert_eq!((kept(&s, "1"), ids(&s, "zeppelin")), ([true, true, true], vec!["1".to_owned()]));
    assert!(go(&s, true).is_empty(), "not in the same busy spell");
    change(&s, "1", |m| m["isJunk"] = json!(true));
    assert_eq!(kept(&s, "1"), [true, true, false]);
    change(&s, "1", |m| m["isJunk"] = json!(false));
    assert_eq!(kept(&s, "1"), [true, true, true]);
    drop(s);
    s = Arc::new(Store::open(tmp.path()).unwrap());
    hours_later(&s);
    assert_eq!(go(&s, false), ["b.txt"]);
    assert_eq!(kept(&s, "1"), [true, true, false]);
    for word in ["zeppelin", "airplane", "balloon"] {
        assert_eq!(ids(&s, word), ["1"], "{word}");
    }
    assert_eq!(kept_texts(&s, "1").into_iter().map(|k| k.0).collect::<Vec<_>>(), ["a.txt", "b.txt", "c.txt"]);
    assert!(go(&s, false).is_empty());
    // A slow file that then brings Bareed down does not cost the others.
    put(&s, "2", message("Other", "See", &files));
    go(&s, true);
    for _ in 0..UNFINISHED {
        assert!(s.reading_begins(&("a".into(), "2".into()), &|| false).unwrap());
        s.note_unfinished_reading().unwrap();
    }
    assert_eq!((kept(&s, "2"), ids(&s, "balloon")), ([true, true, false], vec!["1".to_owned(), "2".to_owned()]));
}

#[test]
fn a_file_is_noted_only_while_it_is_read() {
    let (_tmp, s) = store();
    put(&s, "1", message("Plans", "See", &[file("a.txt", "zeppelin"), file("b.txt", "airplane")]));
    let seen = RefCell::new(vec![]);
    let read = |_: Kind, _: &str, bytes: Vec<u8>| {
        seen.borrow_mut().push(s.is_reading_noted());
        Ok((String::from_utf8(bytes).unwrap(), Rest::All))
    };
    let quiet = || assert!(!s.is_reading_noted(), "nothing is read while it rests");
    round(&|| Some(&*s), &read, &quiet, &|| false).unwrap();
    assert_eq!((seen.take(), s.is_reading_noted()), (vec![true, true], false));
    // The session ended just before: nothing is noted after that.
    assert!(!s.reading_begins(&("a".into(), "1".into()), &|| true).unwrap());
    assert!(!s.is_reading_noted());
}

#[test]
fn files_that_wait_for_headers_are_told_about_until_they_need_not() {
    let (_tmp, s) = with_junk();
    let unjudged = |id: &str| {
        let mut m = message("Plans", "See", &[file("a.txt", "zeppelin")]);
        m.as_object_mut().unwrap().remove("policyEvidenceVersion");
        put(&s, id, m);
    };
    let told = || {
        let missing = s.search_mail_sorted("a", &Scope::All, &parse("zeppelin").unwrap(), 0, 0, Default::default(), &|| false).unwrap().1;
        assert!(!missing.unreadable);
        (missing.reading, missing.unjudged)
    };
    unjudged("1");
    assert_eq!(told(), (false, true));
    assert!(s.files_await_headers("a", "1") && !s.files_await_headers("a", "2"));
    // The headers came.
    s.cache_policy_headers("a", "1", "r1", &json!({"policyEvidenceVersion":crate::pictures::POLICY_EVIDENCE_VERSION})).unwrap();
    assert_eq!(told(), (true, false));
    read(&s);
    assert_eq!((told(), ids(&s, "zeppelin")), ((false, false), vec!["1".to_owned()]));
    // Asked for in vain, they are asked for again a day later, also after
    // the message was written meanwhile. A clock set back changes nothing.
    unjudged("5");
    assert_eq!(s.unjudged_mail("a", 9).unwrap(), ["5"]);
    s.headers_did_not_come("a", "5").unwrap();
    change(&s, "5", |m| m["isRead"] = json!(true));
    assert!(s.unjudged_mail("a", 9).unwrap().is_empty());
    let now = chrono::Utc::now().timestamp_micros();
    for asked in [now - ASK_AGAIN, now + ASK_AGAIN] {
        s.db.put(key(&["fileunjudged", "a", "5"]), asked.to_be_bytes()).unwrap();
        assert_eq!(s.unjudged_mail("a", 9).unwrap(), ["5"]);
    }
    s.erase_mail_for_test("a", "5").unwrap();
    s.headers_did_not_come("a", "5").unwrap();
    assert_eq!(told(), (false, false));
    // It moved to Junk, lost its files, or was deleted.
    unjudged("2");
    change(&s, "2", |m| m["folder"] = json!("Unwanted"));
    assert_eq!(told(), (false, false));
    change(&s, "2", |m| m["folder"] = json!("Inbox"));
    assert_eq!(told(), (false, true));
    s.set_attachments("a", "2", "r2", json!([]), json!([])).unwrap();
    assert_eq!(told(), (false, false));
    unjudged("3");
    s.erase_mail_for_test("a", "3").unwrap();
    assert_eq!(told(), (false, false));
    // Its sender was blocked, and let through again.
    unjudged("4");
    s.set_blocked_sender("a", "ann@x.test", true).unwrap();
    read(&s);
    assert_eq!(told(), (false, false));
    s.set_blocked_sender("a", "ann@x.test", false).unwrap();
    read(&s);
    assert_eq!(told(), (false, true));
    // Mail of an earlier version is found out in the same way.
    s.db.delete(key(&["fileunjudged", "a", "4"])).unwrap();
    s.db.delete(key(&["settings", OLDER])).unwrap();
    read(&s);
    assert_eq!(told(), (false, true));
    assert!(ACCOUNT_FAMILIES.contains(&"fileunjudged"));
}

#[test]
fn long_arabic_files_are_searched_in_time_and_a_search_can_be_given_up() {
    let (_tmp, s) = store();
    let words = ["وصلت", "الرِّسالةُ", "الأولى", "إلى", "المكتبة", "صباحًا", "وبدأ", "العمل", "٢٠٢٦"];
    let mut text = String::with_capacity(MESSAGE_TEXT);
    for n in 0.. {
        let word = words[(n * 7 + n / 9) % words.len()];
        if text.len() + word.len() + 1 > MESSAGE_TEXT - 100 {
            break;
        }
        text.push_str(word);
        text.push(' ');
    }
    text.push_str("منطاد فوق المدينة");
    for n in 0..20 {
        put(&s, &format!("{n:02}"), message("ملف", "مرفق", &[file("a.txt", &text)]));
    }
    read(&s);
    let calls = std::cell::Cell::new(0usize);
    let search = |stop_at: usize| {
        calls.set(0);
        let cancelled = || {
            calls.set(calls.get() + 1);
            calls.get() >= stop_at
        };
        s.search_mail_sorted("a", &Scope::All, &parse("منطاد").unwrap(), 0, 0, Default::default(), &cancelled).unwrap().0
    };
    let since = std::time::Instant::now();
    let rows = search(usize::MAX);
    let took = since.elapsed();
    println!("Search of 20 Arabic files of 1 MB: {took:?}");
    assert_eq!(rows.len(), 20);
    assert!(rows.iter().all(|r| r.preview.contains("منطاد")));
    assert!(took < std::time::Duration::from_secs(10), "{took:?}");
    // Given up while the second lines are looked for.
    let all = calls.get();
    assert!(search(all - 5).is_empty());
}

#[test]
fn headers_that_never_come_are_given_up_and_the_note_goes_away() {
    let (_tmp, s) = with_junk();
    let told = || {
        s.search_mail_sorted("a", &Scope::All, &parse("zeppelin").unwrap(), 0, 0, Default::default(), &|| false).unwrap().1.unjudged
    };
    let long_ago = |hours: i64| chrono::Utc::now().timestamp_micros() - hours * 60 * 60 * 1_000_000;
    let note = |asked: Asked| s.db.put(key(&["fileunjudged", "a", "1"]), asked.value()).unwrap();
    let mut m = message("Plans", "See", &[file("a.txt", "zeppelin")]);
    m.as_object_mut().unwrap().remove("policyEvidenceVersion");
    put(&s, "1", m);
    // Too slow once: others are asked for, and this one gets a longer try.
    s.headers_are_slow("a", "1").unwrap();
    assert!(told() && s.unjudged_mail("a", 9).unwrap().is_empty());
    assert_eq!(s.slow_unjudged("a").unwrap().as_deref(), Some("1"));
    s.give_up_headers("a", "1").unwrap();
    // Writing the message does not bring the note back.
    change(&s, "1", |m| m["isRead"] = json!(true));
    assert!(!told() && s.unjudged_mail("a", 9).unwrap().is_empty() && s.slow_unjudged("a").unwrap().is_none());
    // Refused a second time, a day later.
    note(Asked { at: long_ago(25), ..Default::default() });
    assert_eq!((told(), s.unjudged_mail("a", 9).unwrap()), (true, vec!["1".to_owned()]));
    s.headers_did_not_come("a", "1").unwrap();
    assert!(!told());
    // The server failed on it for days.
    for (hours, failures, still) in [(47, 9, true), (49, 3, true), (49, 4, false)] {
        let failing = || Asked { tried: long_ago(1), since: long_ago(hours), failures, ..Default::default() };
        // However often it was busy, or refused the sign-in.
        note(failing());
        for _ in 0..9 {
            s.headers_not_now("a", "1").unwrap();
        }
        assert!(told());
        note(failing());
        s.ask_for_headers_last("a", "1").unwrap();
        assert_eq!(told(), still, "{hours} {failures}");
    }
    // Opening the message brings its headers, and its files are read after all.
    s.cache_policy_headers("a", "1", "r1", &json!({"policyEvidenceVersion":crate::pictures::POLICY_EVIDENCE_VERSION})).unwrap();
    read(&s);
    assert_eq!(ids(&s, "zeppelin"), ["1"]);
}
