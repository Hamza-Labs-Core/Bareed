//! Results of every mailbox, with the words found marked, and the saved searches.
use super::super::website_shots::save;
use super::super::*;
use slint::ComponentHandle;
use std::path::Path;

pub(super) fn draw(v: &mut View, out: &Path, theme: &str) {
    let (word, sender, subject, body) = if theme.starts_with("ar") {
        ("المرسم", "ليان التوتي", "مفاتيح المرسم الجديد", "نسلّم مفاتيح المرسم صباح الأحد.")
    } else {
        ("cover", "Nell Mossford", "Cover letter for the grant", "The cover letter is ready to send.")
    };
    let folders = json!([{"id":"Inbox","name":"Inbox","role":"inbox"},{"id":"Trash","name":"Trash","role":"trash"}]);
    v.store.save_config("z", &json!({"id":"z","email":"studio@example.test","provider":"imap","folders":folders})).unwrap();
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
}
