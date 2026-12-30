//! Mounts and what is stored for them.
use super::*;

fn database() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    s.save_config(
        "a",
        &json!({"id":"a","provider":"outlook","email":"me@example.test",
            "folders":[{"id":"inbox","name":"Inbox","role":"inbox"},{"id":"archive","name":"Archive","role":"archive"}]}),
    )
    .unwrap();
    (dir, s)
}
/// Mounts a mailbox with an Inbox and an Archive, and one message in the first.
fn mounted(s: &Store, address: &str, name: &str) -> SharedMailbox {
    let m = s.mount_mailbox("a", address, name).unwrap();
    let id = |raw: &str| qualify(&m.id, raw);
    let folders = json!([{"id":id("inbox"),"name":"Inbox","role":"inbox"},{"id":id("archive"),"name":"Archive","role":"archive"}]);
    s.set_shared_folders("a", &m.id, &folders).unwrap();
    s.merge_remote(
        "a",
        &id("same"),
        &json!({"folder":id("inbox"),"subject":name}),
        &[],
    )
    .unwrap();
    s.set_cursor("a", &id("inbox"), &json!("cursor")).unwrap();
    m
}
fn folder_ids(s: &Store) -> Vec<String> {
    s.config("a").unwrap()["folders"]
        .as_array()
        .unwrap()
        .iter()
        .map(|f| val(f, "/id"))
        .collect()
}

#[test]
fn ids_name_their_mount() {
    let id = qualify("m", "a:b/c");
    assert_eq!(split(&id), Some(("m", "a:b/c")));
    assert_eq!(qualify("other", &id), id, "one that has a mount keeps it");
    for own in ["inbox", "v1:shared:", "v1:shared:m:", "v1:shared::x"] {
        assert_eq!(split(own), None, "{own}");
    }
}

#[test]
fn a_mailbox_is_mounted_once_and_never_the_users_own() {
    let (_dir, s) = database();
    let first = s.mount_mailbox("a", "sales@example.test", "Sales").unwrap();
    assert_eq!(
        s.mount_mailbox("a", "SALES@example.test", "").unwrap().id,
        first.id
    );
    assert!(s.mount_mailbox("a", "Me@example.test", "").is_err());
    assert_eq!(s.shared_mailboxes("a").unwrap().len(), 1);
}

#[test]
fn an_accounts_own_folder_list_leaves_mounted_ones() {
    let (_dir, s) = database();
    let m = mounted(&s, "sales@example.test", "Sales");
    s.change_folders(
        "a",
        Some(&json!([{"id":"inbox","name":"Inbox","role":"inbox"}])),
        None,
    )
    .unwrap();
    let ids = folder_ids(&s);
    assert!(ids.contains(&qualify(&m.id, "archive")), "{ids:?}");
    assert!(!ids.contains(&"archive".to_owned()), "{ids:?}");
}

#[test]
fn revoked_mount_does_not_prune_or_redirect() {
    let (_dir, s) = database();
    let m = mounted(&s, "sales@example.test", "Sales");
    let remote = qualify(&m.id, "same");
    let id = s.remote_id("a", &remote).unwrap().unwrap();
    s.set_mailbox_status("a", &m.id, "revoked").unwrap();
    assert_eq!(s.shared_mailboxes("a").unwrap()[0].status, "revoked");
    assert_eq!(s.record("a", "Mail", &id).unwrap()["subject"], "Sales");
    assert!(folder_ids(&s).contains(&qualify(&m.id, "inbox")));
    // Its mail stays its own: not into the user's folders, nor another mailbox's.
    let other = mounted(&s, "help@example.test", "Help");
    for to in ["archive".to_owned(), qualify(&other.id, "archive")] {
        assert!(
            s.user_mail_action("a", &id, &json!({"type":"move","value":to}))
                .is_err(),
            "{to}"
        );
    }
    s.user_mail_action(
        "a",
        &id,
        &json!({"type":"move","value":qualify(&m.id, "archive")}),
    )
    .unwrap();
    assert_eq!(
        s.record("a", "Mail", &id).unwrap()["folder"],
        qualify(&m.id, "archive")
    );
}

#[test]
fn closing_a_mailbox_removes_its_mail_and_no_other() {
    let (_dir, s) = database();
    s.merge_remote(
        "a",
        "same",
        &json!({"folder":"inbox","subject":"Mine"}),
        &[],
    )
    .unwrap();
    let (sales, help) = (
        mounted(&s, "sales@example.test", "Sales"),
        mounted(&s, "help@example.test", "Help"),
    );
    s.unmount_mailbox("a", &sales.id).unwrap();
    assert!(s
        .remote_id("a", &qualify(&sales.id, "same"))
        .unwrap()
        .is_none());
    assert!(s
        .remote_id("a", &qualify(&help.id, "same"))
        .unwrap()
        .is_some());
    assert!(s.remote_id("a", "same").unwrap().is_some());
    assert!(!folder_ids(&s)
        .iter()
        .any(|f| owner(f) == Some(sales.id.as_str())));
    assert!(s.cursors("a").unwrap()[qualify(&sales.id, "inbox")].is_null());
    assert_eq!(s.shared_mailboxes("a").unwrap(), [help]);
    // A folder list that comes late opens nothing again.
    s.set_shared_folders(
        "a",
        &sales.id,
        &json!([{"id":qualify(&sales.id, "inbox"),"name":"Inbox"}]),
    )
    .unwrap();
    assert!(!folder_ids(&s)
        .iter()
        .any(|f| owner(f) == Some(sales.id.as_str())));
}

#[test]
fn account_deletion_removes_all_shared_mailbox_keys() {
    let (_dir, s) = database();
    mounted(&s, "sales@example.test", "Sales");
    assert_ne!(s.all_keys_for_account("a"), 0);
    s.remove_account("a").unwrap();
    assert_eq!(s.all_keys_for_account("a"), 0);
    assert!(s.shared_mailboxes("a").unwrap().is_empty());
}

#[test]
fn unmount_mailbox_purges_dirty_records_pending_ops_and_snoozed_mail() {
    let (_dir, s) = database();
    s.merge_remote(
        "a",
        "same",
        &json!({"folder":"inbox","subject":"Mine"}),
        &[],
    )
    .unwrap();
    let (sales, help) = (
        mounted(&s, "sales@example.test", "Sales"),
        mounted(&s, "help@example.test", "Help"),
    );
    let of = |m: &SharedMailbox, raw: &str| qualify(&m.id, raw);
    let id = |remote: &str| s.remote_id("a", remote).unwrap().unwrap();
    let mut gone = vec![id(&of(&sales, "same"))];
    for m in [&sales, &help] {
        // One message moved here and one snoozed; the server knows neither yet.
        let late = of(m, "late");
        s.merge_remote("a", &late, &json!({"folder":of(m, "inbox")}), &[])
            .unwrap();
        s.mail_action(
            "a",
            &id(&of(m, "same")),
            json!({"type":"move","value":of(m, "archive")}),
        )
        .unwrap();
        s.mail_action(
            "a",
            &id(&late),
            json!({"type":"snooze","inbox":of(m, "inbox"),"value":"@snoozed","at":4_000_000_000_i64}),
        )
        .unwrap();
        s.enqueue_pending_action(
            "a",
            &json!({"op":"copy","id":id(&late),"body":{"value":"archive"}}),
        )
        .unwrap();
        s.enqueue_pending_action(
            "a",
            &json!({"op":"mark-folder-read","body":{"folder":of(m, "inbox")}}),
        )
        .unwrap();
        s.add_pending_policy_header("a", &late).unwrap();
        for family in ["sync-scan", "sync-seen"] {
            s.db.put(
                key(&[family, "a", &of(m, "inbox")]),
                s.pack(&json!({"folder":of(m, "inbox")})),
            )
            .unwrap();
        }
    }
    gone.push(id(&of(&sales, "late")));
    s.mail_action("a", &id("same"), json!({"type":"mark read"}))
        .unwrap();
    let both = ["inbox".to_owned(), of(&sales, "inbox"), of(&help, "inbox")];
    s.save_favorite_folders("a", &both).unwrap();
    s.save_folder_sort("a", &both).unwrap();
    s.db.put(
        key(&["backfill", "a"]),
        s.pack(&json!({"done":["inbox", both[1], {"folder":of(&sales, "archive")}, {"folder":both[2]}]})),
    )
    .unwrap();

    s.unmount_mailbox("a", &sales.id).unwrap();

    for id in &gone {
        assert!(s.record_if_present("a", "Mail", id).unwrap().is_none());
        for family in ["pending-message", "dirty", "brief"] {
            assert!(
                s.rows(key(&[family, "a", id])).next().is_none(),
                "{family} of a removed message"
            );
        }
    }
    // No key names the mailbox any more.
    for family in ACCOUNT_FAMILIES {
        for row in s.rows(key(&[family, "a"])) {
            let k = row.unwrap().0;
            let named = split_key(&k)
                .iter()
                .any(|part| String::from_utf8_lossy(part).contains(&sales.id));
            assert!(!named, "{family}");
        }
    }
    let kept = [both[0].clone(), both[2].clone()];
    assert_eq!(s.favorite_folders("a").unwrap().unwrap(), kept);
    assert_eq!(s.folder_sort("a").unwrap().unwrap(), kept);
    assert_eq!(
        s.conversation_backfill("a").unwrap().unwrap(),
        json!(["inbox", {"folder":both[2]}])
    );
    // The user's own mail and the other mailbox keep theirs, changes included.
    let waiting: BTreeSet<String> = s
        .pending("a")
        .unwrap()
        .iter()
        .map(|(_, job)| val(job, "/message"))
        .collect();
    let left = ["same".to_owned(), of(&help, "same"), of(&help, "late")].map(|r| id(&r));
    assert_eq!(waiting, left.iter().cloned().collect());
    let actions = s.list_queued_pending_actions("a").unwrap();
    assert_eq!(actions.len(), 2);
    assert!(!json!(actions).to_string().contains(&sales.id));
    assert_eq!(
        s.pending_policy_headers("a").unwrap(),
        std::collections::HashSet::from([of(&help, "late")])
    );
    for id in left {
        assert!(s.record_if_present("a", "Mail", &id).unwrap().is_some());
    }
    // Again, as after a crash half way: nothing more goes.
    s.unmount_mailbox("a", &sales.id).unwrap();
    assert_eq!(s.pending("a").unwrap().len(), waiting_len(&s));
}
fn waiting_len(s: &Store) -> usize {
    s.rows(key(&["pending-message", "a"])).count()
}

#[test]
fn interrupted_unmount_resumes_on_reopen_and_cleans_pending_actions() {
    let (dir, s) = database();
    s.merge_remote(
        "a",
        "same",
        &json!({"folder":"inbox","subject":"Mine"}),
        &[],
    )
    .unwrap();
    let (sales, help) = (
        mounted(&s, "sales@example.test", "Sales"),
        mounted(&s, "help@example.test", "Help"),
    );
    let of = |m: &SharedMailbox, raw: &str| qualify(&m.id, raw);
    let remote = of(&sales, "r1");
    s.merge_remote("a", &remote, &json!({"folder":of(&sales, "inbox")}), &[])
        .unwrap();
    let id = |s: &Store, remote: &str| s.remote_id("a", remote).unwrap().unwrap();
    let gone = [id(&s, &remote), id(&s, &of(&sales, "same"))];
    let kept = [id(&s, "same"), id(&s, &of(&help, "same"))];
    // Each names its message by the ID it has here alone.
    for id in [&gone[0], &kept[0], &kept[1]] {
        s.enqueue_pending_action(
            "a",
            &json!({"op":"copy","id":id,"body":{"value":"archive"}}),
        )
        .unwrap();
    }
    for id in &kept {
        s.mail_action("a", id, json!({"type":"mark read"})).unwrap();
    }
    let favorites = ["inbox".to_owned(), of(&sales, "inbox"), of(&help, "inbox")];
    s.save_favorite_folders("a", &favorites).unwrap();

    // Bareed stops just after the first message went.
    let journal = key(&["mailbox-unmount", "a", &sales.id]);
    let left = json!({"folders":[of(&sales, "inbox"), of(&sales, "archive")],"messages":gone});
    s.db.put(&journal, s.pack(&left)).unwrap();
    s.db.delete(key(&["shared-mailboxes", "a", &sales.id]))
        .unwrap();
    let message = s.record("a", "Mail", &gone[0]).unwrap();
    let tx = s.tx();
    s.forget(&tx, "a", &gone[0], &message).unwrap();
    s.commit(tx).unwrap();
    assert_eq!(s.remote_id("a", &remote).unwrap(), None);
    assert_eq!(s.list_queued_pending_actions("a").unwrap().len(), 3);
    drop(s);

    let s = Store::open(dir.path()).unwrap();
    let actions = json!(s.list_queued_pending_actions("a").unwrap()).to_string();
    assert!(!actions.contains(&gone[0]), "{actions}");
    assert!(kept.iter().all(|id| actions.contains(id)), "{actions}");
    assert!(s.db.get(&journal).unwrap().is_none());
    // No key names the mailbox any more.
    for family in ACCOUNT_FAMILIES {
        for row in s.rows(key(&[family, "a"])) {
            let k = row.unwrap().0;
            let named = split_key(&k)
                .iter()
                .any(|part| String::from_utf8_lossy(part).contains(&sales.id));
            assert!(!named, "{family}");
        }
    }
    for id in &gone {
        assert!(s.record_if_present("a", "Mail", id).unwrap().is_none());
    }
    assert!(folder_ids(&s)
        .iter()
        .all(|f| owner(f) != Some(sales.id.as_str())));
    assert_eq!(
        s.favorite_folders("a").unwrap().unwrap(),
        [favorites[0].clone(), favorites[2].clone()]
    );
    // The user's own mail and the other mailbox keep theirs, changes included.
    assert_eq!(s.shared_mailboxes("a").unwrap().len(), 1);
    assert!(folder_ids(&s).contains(&of(&help, "inbox")));
    assert!(s
        .rows(key(&["cursor", "a", &of(&help, "inbox")]))
        .next()
        .is_some());
    let waiting: BTreeSet<String> = s
        .pending("a")
        .unwrap()
        .iter()
        .map(|(_, job)| val(job, "/message"))
        .collect();
    assert_eq!(waiting, kept.iter().cloned().collect());
    for id in &kept {
        assert!(s.record_if_present("a", "Mail", id).unwrap().is_some());
    }

    // One still to finish goes with the account.
    s.db.put(&journal, s.pack(&left)).unwrap();
    s.remove_account("a").unwrap();
    assert!(s.db.get(&journal).unwrap().is_none());
    assert_eq!(s.all_keys_for_account("a"), 0);
}
