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
