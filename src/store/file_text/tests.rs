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
fn a_file_that_takes_bareed_down_is_left_out_for_good() {
    let (tmp, mut s) = store();
    put(&s, "1", message("Plans", "See", &[file("a.txt", "bad")]));
    put(&s, "2", message("Plans", "See", &[file("a.txt", "zeppelin")]));
    // Bareed is gone in the middle of the file, at two starts.
    for _ in 0..TRIES {
        assert_eq!(s.next_waiting_files(&Default::default()).unwrap().unwrap().id, "1");
        drop(s);
        s = Arc::new(Store::open(tmp.path()).unwrap());
    }
    assert_eq!(s.next_waiting_files(&Default::default()).unwrap().unwrap().id, "2");
    assert_eq!(kept(&s, "1"), [true, false, false]);
    assert_eq!(read(&s), Round::Done);
    assert_eq!(ids(&s, "zeppelin"), ["2"]);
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
