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
