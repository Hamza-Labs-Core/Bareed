//! The search inside attachments, with files made up here and a stand-in
//! for the engines: `viewers::tests` reads real files.
use super::*;
use crate::file_search::{round, Round};
use crate::search::parse;
use crate::viewers::Refusal;
use base64::Engine as _;
use std::cell::RefCell;
use std::sync::Arc;

fn file(name: &str, text: &str) -> Value {
    json!({"name":name,"contentBytes":base64::engine::general_purpose::STANDARD.encode(text)})
}
fn message(subject: &str, body: &str, files: &[Value]) -> Value {
    json!({"folder":"Inbox","subject":subject,"receivedDateTime":"2026-03-01T09:00:00Z","categories":[],
        "hasAttachments":!files.is_empty(),"attachments":files,"body":{"content":body},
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
    let plain = |_: Kind, _: &str, bytes: Vec<u8>| Ok((String::from_utf8(bytes).unwrap(), false));
    round(&|| Some(&**s), &plain, &|| (), &|| false).unwrap()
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
        Ok((String::from_utf8(bytes).unwrap(), false))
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
            if name == "a.txt" { Err(refusal) } else { Ok((String::from_utf8(bytes).unwrap(), false)) }
        }
    };
    let go = |refusal| round(&|| Some(&*s), &answer(refusal), &|| (), &|| false).unwrap();
    // Not the file's fault: nothing is decided about it.
    assert_eq!((go(Refusal::Busy), go(Refusal::Unsealed)), (Round::Later, Round::Unable));
    assert_eq!(kept(&s, "1"), [false, false, true]);
    // Too slow: once again, then what could be read is kept.
    assert_eq!((go(Refusal::TooSlow), kept(&s, "1")), (Round::Done, [false, false, true]));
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
        Ok((String::from_utf8(bytes).unwrap(), false))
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
            Ok((String::from_utf8(bytes).unwrap(), false))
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
            Ok((String::from_utf8(bytes).unwrap(), false))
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
    let none = |_: Kind, _: &str, _: Vec<u8>| -> std::result::Result<(String, bool), Refusal> { panic!("read again") };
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
        Ok((String::from_utf8(bytes).unwrap(), false))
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
        Ok((String::from_utf8(bytes).unwrap(), false))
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
