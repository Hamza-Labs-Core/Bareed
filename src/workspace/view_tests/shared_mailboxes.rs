//! Shared mailboxes in the folder pane: whose folders are used, how the keys go past
//! their headings, and what an answer is sent from.
use super::account_switcher::{found, in_folders, key, listening};
use super::*;
use crate::i18n::{test_support::ScopedLang, Lang};
use crate::store::mailboxes::{owner, qualify};
use slint::platform::Key;
use std::cell::RefCell;

/// A work account with two mailboxes beside it, and a message in each of the three.
fn three() -> (View, [String; 2]) {
    let mut v = View::new(
        false,
        &[(
            "a",
            message("Mine", "Ann", "2026-12-09T09:00:00Z", "<a@x>", ""),
        )],
    );
    let mut config = v.store.config("a").unwrap();
    config["provider"] = json!("outlook");
    config["homeId"] = json!("fixture.organization");
    v.store.save_config("a", &config).unwrap();
    let mounts = [("sales@x.test", "Sales"), ("help@x.test", "Help")].map(|(address, name)| {
        let m = v.store.mount_mailbox("a", address, name).unwrap();
        let id = |raw: &str| qualify(&m.id, raw);
        let folders: Vec<Value> = ["inbox", "trash", "archive"]
            .iter()
            .map(|r| json!({"id":id(r),"name":title(r),"role":r}))
            .collect();
        v.store
            .set_shared_folders("a", &m.id, &json!(folders))
            .unwrap();
        let mut mail = message(name, "Bob", "2026-12-08T09:00:00Z", "<b@x>", "");
        mail["folder"] = json!(id("inbox"));
        v.store.merge_remote("a", &id("same"), &mail, &[]).unwrap();
        m.id
    });
    v.w.accounts = v.store.accounts().unwrap();
    v.w.refresh(&v.ui).unwrap();
    (v, mounts)
}
fn open(v: &mut View, folder: &str) {
    let at = v.w.sidebar().iter().position(|f| f.0 == folder).unwrap();
    v.w.pick_folder(at, &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
}

#[test]
fn switcher_preserves_shared_mount_ownership_and_account_count() {
    let _l = ScopedLang::new(Lang::En);
    let (v, [sales, help]) = three();
    assert_eq!(v.w.accounts.len(), 1, "a shared mailbox is no account");
    assert_eq!(v.ui.get_accounts_meta().row_count(), 1);
    let owners: Vec<_> =
        v.w.sidebar()
            .iter()
            .map(|f| owner(&f.0).map(str::to_owned))
            .collect();
    let first_shared = owners.iter().position(Option::is_some).unwrap();
    assert!(
        owners[first_shared..].iter().all(Option::is_some),
        "the account's own folders come first"
    );
    for mount in [&sales, &help] {
        let of: Vec<_> = owners
            .iter()
            .enumerate()
            .filter(|(_, o)| o.as_ref() == Some(mount))
            .map(|(i, _)| i)
            .collect();
        assert_eq!(of.len(), 3);
        assert_eq!(of[2] - of[0], 2, "each mailbox's folders stand together");
    }
}

#[test]
fn delete_and_archive_use_the_mailbox_of_the_message() {
    let _l = ScopedLang::new(Lang::En);
    let (mut v, mounts) = three();
    for mount in &mounts {
        open(&mut v, &qualify(mount, "inbox"));
        for (command, role) in [("Archive", "archive"), ("Trash", "trash")] {
            let job = v.w.row_command(0, command, &v.ui).unwrap().unwrap();
            assert_eq!(job["body"]["value"], qualify(mount, role), "{command}");
        }
    }
    open(&mut v, "Inbox");
    let job = v.w.row_command(0, "Archive", &v.ui).unwrap().unwrap();
    assert_eq!(job["body"]["value"], "Archive");
}

#[test]
fn fkeys_skip_group_headers_and_restore_selection() {
    let _l = ScopedLang::new(Lang::En);
    let (mut v, mounts) = three();
    listening(&v, 1500, 900);
    let headings = found(&v, "Desktop::shared-heading");
    assert_eq!(headings.len(), 2);
    assert!(headings[0]
        .accessible_label()
        .unwrap()
        .ends_with(", Shared mailbox"));
    let picked = Rc::new(RefCell::new(vec![]));
    let log = picked.clone();
    v.ui.on_select_folder(move |i| log.borrow_mut().push(i as usize));
    in_folders(&v);
    let folders = v.w.sidebar();
    // The saved searches stand below the folders, and End goes to the last of them.
    let searches = slint::Model::row_count(&v.ui.get_saved_searches());
    key(&v, Key::End);
    for _ in 1..folders.len() + searches {
        key(&v, Key::UpArrow);
    }
    // Every folder once, from the last to the first: no key stops on a heading.
    let expected: Vec<_> = (0..folders.len()).rev().collect();
    assert_eq!(picked.borrow().as_slice(), expected);
    // A sync redraws the pane, and the same folder stays open.
    let inbox = qualify(&mounts[1], "inbox");
    open(&mut v, &inbox);
    v.w.accounts = v.store.accounts().unwrap();
    v.w.refresh(&v.ui).unwrap();
    assert_eq!(v.w.folder, inbox);
}

#[test]
fn an_answer_is_from_the_mailbox_the_message_is_in() {
    let _l = ScopedLang::new(Lang::En);
    for action in ["Reply", "Reply all", "Forward"] {
        let (mut v, mounts) = three();
        open(&mut v, &qualify(&mounts[0], "inbox"));
        v.command(action).unwrap();
        let sender = &v.w.draft_base["delegatedSender"];
        assert_eq!(sender["owner"], "sales@x.test", "{action}");
        assert_eq!(sender["mount"], mounts[0], "{action}");
        assert_eq!(sender["mode"], "as", "{action}");
    }
    let (mut v, _) = three();
    open(&mut v, "Inbox");
    v.command("Reply").unwrap();
    assert!(v.w.draft_base["delegatedSender"].is_null());
}

#[test]
fn a_mailbox_that_lost_its_rights_says_so_in_both_languages() {
    for lang in [Lang::En, Lang::Ar] {
        let _l = ScopedLang::new(lang);
        let (mut v, mounts) = three();
        crate::i18n::apply_ui_lang(&v.ui);
        v.store
            .set_mailbox_status("a", &mounts[0], "revoked")
            .unwrap();
        v.w.accounts = v.store.accounts().unwrap();
        v.w.refresh(&v.ui).unwrap();
        listening(&v, 1500, 900);
        let told: Vec<_> = found(&v, "Desktop::shared-heading")
            .iter()
            .map(|e| e.accessible_label().unwrap())
            .collect();
        let note = crate::i18n::tr("You no longer have access to this shared mailbox. Its saved mail stays here until you close it.");
        assert_eq!(
            told.iter().filter(|t| t.contains(note)).count(),
            1,
            "{told:?}"
        );
        assert!(told
            .iter()
            .all(|t| t.contains(crate::i18n::tr("Shared mailbox"))));
    }
}
