use super::*;

#[test]
fn explicit_mentions_preview_only_new_to_recipients_and_votes_survive_reopen() {
    let _lang = lock_ui_test();
    ensure_headless_slint();
    let mut init = sample_init("a1", "outlook");
    init.to = "Dana <dana@example.test>".into();
    let mut session = DraftSession::from_init(1, init);
    session.insert_mention("DANA@example.test").unwrap();
    assert!(session.mention_preview().is_empty());
    session.insert_mention("@sam@example.test").unwrap();
    session.insert_mention("SAM@example.test").unwrap();
    assert_eq!(session.committed_recipients[0].len(), 2);
    assert!(session.mention_preview().contains("sam@example.test"));
    assert!(
        session
            .insert_mention("two@example.test, other@example.test")
            .is_err()
    );
    session.draft_base["voting"] = json!("Approve;Reject");
    let (job, _) = session.build_job("draft", true, None);
    let mut reopened = sample_init("a1", "outlook");
    reopened.draft_base = job["body"].clone();
    reopened.to = job["body"]["to"].as_str().unwrap().into();
    let session = DraftSession::from_init(2, reopened);
    assert!(session.mention_preview().contains("sam@example.test"));
    assert_eq!(
        session.build_job("send", false, None).0["body"]["voting"],
        "Approve;Reject"
    );
}

#[test]
fn mentions_do_not_expose_blind_recipients_or_apply_to_other_providers() {
    let _lang = lock_ui_test();
    ensure_headless_slint();
    let mut init = sample_init("a1", "outlook");
    init.bcc = "hidden@example.test".into();
    let mut session = DraftSession::from_init(1, init);
    assert!(session.insert_mention("hidden@example.test").is_err());
    let mut imap = DraftSession::from_init(2, sample_init("a2", "imap"));
    assert!(imap.insert_mention("sam@example.test").is_err());
}

#[test]
fn an_account_change_never_drops_protection_without_a_word() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);
    let id = open_draft(sample_init("a1", "outlook"), None);
    let account = || with_session(id, |s| s.account.clone()).unwrap();
    let base = || with_session(id, |s| s.draft_base.clone()).unwrap();
    for (field, value, nothing) in [
        ("rightsPolicy", "2", "0"),
        (
            "sensitivityLabel",
            "7f3a1c52-0b1d-4a55-9a55-2f6f4d0e1b11",
            "  ",
        ),
    ] {
        handle_field_edited(id, field, value);
        handle_switch_account(id, 1);
        assert_eq!(account(), "a1", "{field}");
        assert!(!base()[field].is_null(), "{field} is still asked for");
        let status = with_session(id, |s| s.status.clone()).unwrap();
        assert!(status.contains("before you change the account"), "{status}");
        handle_field_edited(id, field, nothing);
        assert!(base().get(field).is_none(), "{field} is gone, not empty");
    }
    handle_switch_account(id, 1);
    assert_eq!(account(), "acct2");
}

#[test]
fn who_has_no_key_follows_the_recipients() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = std::sync::Arc::new(Store::open(dir.path()).unwrap());
    store
        .save_config("a1", &json!({"provider":"imap","email":"a1@example.test"}))
        .unwrap();
    struct Closed;
    impl Drop for Closed {
        fn drop(&mut self) {
            crate::DB.with(|db| db.borrow_mut().take());
        }
    }
    crate::DB.with(|db| *db.borrow_mut() = Some(store));
    let _closed = Closed;
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);
    let id = open_draft(sample_init("a1", "imap"), None);
    let note = || with_session(id, |s| s.protection_note.clone()).unwrap();
    handle_field_edited(id, "mailProtection", "4");
    handle_field_edited(id, "to", "bo@example.test");
    assert!(note().contains("bo@example.test"), "{}", note());
    handle_field_edited(id, "to", "cy@example.test");
    assert!(note().contains("cy@example.test"), "{}", note());
    assert!(!note().contains("bo@example.test"), "{}", note());
    handle_field_edited(id, "cc", "dee@example.test");
    assert!(note().contains("dee@example.test"), "{}", note());
    handle_field_edited(id, "mailProtection", "3");
    assert!(note().is_empty(), "signing needs no key of theirs");
}
