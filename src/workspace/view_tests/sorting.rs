//! Every folder keeps the order its message list was given.
use super::*;
use crate::list_sort::MailSort;

fn sorted_view() -> View {
    let mut old = message("Beta", "Zoe", "2026-03-01T09:00:00Z", "<a@x>", "");
    let mut new = message("Alpha", "Ann", "2026-03-03T09:00:00Z", "<b@x>", "");
    let (first, second) = (old.clone(), new.clone());
    old["folder"] = json!("Archive");
    new["folder"] = json!("Archive");
    View::new(false, &[("a", first), ("b", second), ("c", old), ("d", new)])
}

fn show(v: &mut View, folder: &str) {
    v.w.folder = folder.into();
    v.w.refresh(&v.ui).unwrap();
    v.run(Lane::List);
}

fn order(v: &View) -> (String, String) {
    (v.ui.get_mail_sort_field().into(), v.ui.get_mail_sort_dir().into())
}

/// Saves what the app would save off the UI thread.
fn save(v: &mut View) {
    let saved = v.w.sort_save.take().expect("nothing to save");
    if let Some(rest) = saved.strip_prefix("folder-mail-sort:") {
        let (account, folder, sort): (String, String, String) = serde_json::from_str(rest).unwrap();
        v.store.save_folder_mail_sort(&account, &folder, MailSort::parse(&sort)).unwrap();
    } else {
        v.store.set_mail_sort_everywhere(MailSort::parse(saved.strip_prefix("mail-sort:").unwrap())).unwrap();
    }
}

#[test]
fn each_folder_keeps_its_own_order() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = sorted_view();
    assert_eq!(v.rows(), ["b", "a"]);
    v.command("Mail sort:asc").unwrap();
    v.run(Lane::List);
    assert_eq!(v.rows(), ["a", "b"]);
    save(&mut v);

    // Another folder still shows the newest first, and is sorted by sender.
    show(&mut v, "Archive");
    assert_eq!(order(&v), ("date".into(), "desc".into()));
    assert_eq!(v.rows(), ["d", "c"]);
    v.command("Mail sort:from").unwrap();
    v.run(Lane::List);
    save(&mut v);

    show(&mut v, "Inbox");
    assert_eq!(order(&v), ("date".into(), "asc".into()));
    assert_eq!(v.rows(), ["a", "b"]);
    show(&mut v, "Archive");
    assert_eq!(order(&v), ("from".into(), "asc".into()));

    // The next start reads both back.
    let kept = v.store.folder_mail_sorts("a").unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!(kept["Inbox"].encode(), "date:asc");
    assert_eq!(kept["Archive"].encode(), "from:asc");
}

#[test]
fn one_order_can_be_used_in_every_folder() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = sorted_view();
    show(&mut v, "Archive");
    v.command("Mail sort:from").unwrap();
    v.run(Lane::List);
    save(&mut v);
    show(&mut v, "Inbox");
    v.command("Mail sort:asc").unwrap();
    v.run(Lane::List);
    save(&mut v);
    v.command("Mail sort:every").unwrap();
    save(&mut v);
    show(&mut v, "Archive");
    assert_eq!(order(&v), ("date".into(), "asc".into()));
    assert_eq!(v.rows(), ["c", "d"]);
    assert!(v.store.folder_mail_sorts("a").unwrap().is_empty());
    assert_eq!(v.store.mail_sort().unwrap().encode(), "date:asc");
}

#[test]
fn a_renamed_folder_keeps_its_order_and_a_removed_account_leaves_none() {
    let v = sorted_view();
    v.store.save_folder_mail_sort("a", "Archive", MailSort::parse("size:desc")).unwrap();
    v.store.save_folder_mail_sort("a", "Inbox", MailSort::parse("subject:asc")).unwrap();
    let rows = json!([
        {"id":"Inbox","name":"Inbox","role":"inbox"},
        {"id":"Old mail","name":"Old mail","role":"archive"}
    ]);
    let moves: std::collections::HashMap<String, String> = [("Archive".to_owned(), "Old mail".to_owned())].into();
    v.store.relocate_folders("a", &rows, None, None, &moves, &moves, &[]).unwrap();
    let kept = v.store.folder_mail_sorts("a").unwrap();
    assert_eq!(kept.len(), 2);
    assert_eq!(kept["Old mail"].encode(), "size:desc");
    assert_eq!(kept["Inbox"].encode(), "subject:asc");

    let mut w = Workspace::new(crate::reader::Reader::manual(), v.store.accounts().unwrap()).unwrap();
    w.folder_mail_sorts.insert("a".into(), kept);
    w.folders_changed("a", &json!({"renamed":{"Old mail":"Inbox","Inbox":"Old mail"},"folders":[]}));
    let swapped = &w.folder_mail_sorts["a"];
    assert_eq!(swapped["Inbox"].encode(), "size:desc");
    assert_eq!(swapped["Old mail"].encode(), "subject:asc");

    v.store.remove_account("a").unwrap();
    assert!(v.store.folder_mail_sorts("a").unwrap().is_empty());
    assert!(v.store.save_folder_mail_sort("a", "Inbox", MailSort::default()).is_err());
}
