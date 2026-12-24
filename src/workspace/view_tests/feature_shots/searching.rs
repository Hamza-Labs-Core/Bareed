//! Results of every mailbox, with the words found marked, and the saved searches.
use super::super::website_shots::save;
use super::super::*;
use slint::ComponentHandle;
use std::path::Path;

/// Reads the attachments that wait, each a text file.
fn read_files(v: &View) {
    let plain = |_: crate::viewers::Kind, _: &str, bytes: Vec<u8>| Ok((String::from_utf8(bytes).unwrap(), false));
    crate::file_search::round(&|| Some(&v.store), &plain, &|| (), &|| false).unwrap();
}

pub(super) fn draw(v: &mut View, out: &Path, theme: &str) {
    let (word, sender, subject, body) = if theme.starts_with("ar") {
        ("المرسم", "ليان التوتي", "مفاتيح المرسم الجديد", "نسلّم مفاتيح المرسم صباح الأحد.")
    } else {
        ("cover", "Nell Mossford", "Cover letter for the grant", "The cover letter is ready to send.")
    };
    let folders = json!([{"id":"Inbox","name":"Inbox","role":"inbox"},{"id":"Trash","name":"Trash","role":"trash"}]);
    v.store.save_config("z", &json!({"id":"z","email":"studio@example.test","provider":"imap","folders":folders})).unwrap();
    v.store.note_all_whole("z");
    let mut mail = message(subject, sender, "2026-05-12T19:30:00Z", "<z@example.test>", "");
    mail["from"]["emailAddress"]["address"] = json!("grants@example.com");
    mail["body"]["content"] = json!(body);
    v.store.ingest("z", "z", mail, &[]).unwrap();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    v.ui.set_search_scope("All mailboxes".into());
    v.ui.set_search(word.into());
    v.w.search(&v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert!(v.w.entries.iter().any(|e| !e.mailbox.is_empty()) && v.w.entries.iter().any(|e| e.mailbox.is_empty()));
    let mine = v.w.entries.iter().position(|e| e.mailbox.is_empty()).unwrap();
    v.w.pick(mine, &v.ui).unwrap();
    v.run(Lane::Detail);
    save(v.ui.window(), out, &format!("search-everywhere-{theme}"));

    // Part of a name: the person, and the mail.
    v.ui.set_search(sender.split(' ').next().unwrap_or(sender).into());
    v.w.search(&v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert!(v.ui.get_search_people().row_count() > 0);
    save(v.ui.window(), out, &format!("search-people-{theme}"));

    // A word that is only inside an attachment.
    let (word, subject, body, name, text) = if theme.starts_with("ar") {
        ("الخزف", "جدول الورش", "الجدول مرفق.", "الجدول.txt", "ورشة الخزف مساء الثلاثاء في القاعة الثانية، وورشة الخط صباح الخميس.")
    } else {
        ("pottery", "Workshop schedule", "The schedule is attached.", "Schedule.txt", "The pottery workshop is on Tuesday evening in room two, and lettering is on Thursday morning.")
    };
    let mut mail = message(subject, sender, "2026-05-13T10:00:00Z", "<files@example.test>", "");
    mail["body"]["content"] = json!(body);
    mail["hasAttachments"] = json!(true);
    mail["attachments"] = json!([{"name":name,"contentBytes":base64::Engine::encode(&base64::engine::general_purpose::STANDARD, text)}]);
    v.store.ingest("z", "files", mail, &[]).unwrap();
    read_files(v);
    v.ui.set_search(word.into());
    v.w.search(&v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.w.entries.len(), 1);
    assert!(v.w.entries[0].preview.contains(word), "{}", v.w.entries[0].preview);
    save(v.ui.window(), out, &format!("search-in-files-{theme}"));

    // A mailbox still being downloaded, and what its server found.
    v.store.note_unfinished("z", "Inbox");
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    assert_eq!(v.ui.get_server_search(), "offer");
    save(v.ui.window(), out, &format!("search-server-offer-{theme}"));
    let (account, asked) = v.w.search_on_server(&v.ui).unwrap();
    let found = if theme.starts_with("ar") {
        [("سلمى الورّاق", "عرض أسعار أفران الخزف", false), (sender, "صور معرض الخزف", true)]
    } else {
        [("Orla Fenwick", "Quote for the pottery kiln", false), (sender, "Photos of the pottery fair", true)]
    };
    let hits: Vec<Value> = found
        .iter()
        .enumerate()
        .map(|(i, (name, subject, read))| {
            json!({"remote":format!("s{i}"),"folder":"Inbox","subject":subject,"isRead":read,
                "from":{"emailAddress":{"name":name,"address":"someone@example.com"}},"receivedDateTime":format!("2026-02-1{i}T10:00:00Z")})
        })
        .collect();
    let answer = json!({"token":asked["token"],"found":[{"account":"z","hits":hits,"more":false}]});
    v.w.server_answered(&account, &asked, Ok(answer), &v.ui).unwrap();
    assert_eq!(v.ui.get_server_mail().row_count(), 2);
    save(v.ui.window(), out, &format!("search-server-{theme}"));
}
