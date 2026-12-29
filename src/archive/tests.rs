use super::*;

fn sample(folder: &str) -> Mail {
    Mail {
        folder: folder.into(),
        subject: "Plans".into(),
        from: "someone@example.test".into(),
        to: "team@example.test".into(),
        body: "Day 1\r\nFrom a\r\n>From b\r\n>>From c".into(),
        files: vec![File {
            name: "plan.bin".into(),
            kind: "application/octet-stream".into(),
            bytes: (0..=255).cycle().take(19000).collect(),
        }],
        date: 1700000000,
        mid: "plan@example.test".into(),
        ..Default::default()
    }
}
#[test]
fn folders_mime_and_binary_attachments_survive_both_pst_versions_and_mboxrd() {
    let mut items = vec![sample("Inbox"), sample("Work/Year")];
    items[1].mid = "second@example.test".into();
    items[1].subject = "خطة".into();
    for format in ["pst", "ansi", "mbox"] {
        let bytes = encode(&items, format).unwrap();
        if format != "mbox" {
            assert_eq!(&bytes[..4], b"!BDN");
            assert_eq!(bytes[10], if format == "pst" { 23 } else { 14 });
        }
        let restored = decode(&bytes, "Inbox").unwrap_or_else(|e| panic!("{format} decode: {e}"));
        verify(&items, &restored).unwrap_or_else(|e| panic!("{format} verification: {e}"));
        assert_eq!(counts(&restored), (2, 2));
        assert_eq!(restored[1].subject, "خطة");
        assert_eq!(restored[0].files, items[0].files);
    }
}
#[test]
fn verification_blocks_missing_or_changed_data_and_existing_destinations() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("saved.pst");
    let mut copy = sample("Work");
    let original = vec![copy.clone()];
    copy.files[0].bytes[0] ^= 1;
    assert!(verify(&original, &[copy]).is_err());
    assert!(verify(&original, &[]).is_err());
    std::fs::write(&path, b"untouched").unwrap();
    assert!(export(&path, &original, "pst").is_err());
    assert_eq!(std::fs::read(&path).unwrap(), b"untouched");
}
#[test]
fn bad_or_truncated_pst_is_rejected() {
    let bytes = encode(&[sample("Work")], "pst").unwrap();
    for n in [4, 12, 256, 512, 1024, bytes.len() - 1] {
        assert!(decode(&bytes[..n], "Work").is_err());
    }
}
#[test]
fn thunderbird_apple_and_takeout_layouts() {
    let dir = tempfile::tempdir().unwrap();
    let raw = b"From x@example.test Mon Dec 22 12:00:00 2025\nSubject: Message\n\nBody\n\n";
    for file in [
        "Projects.sbd/April",
        "Apple.mbox/mbox",
        "Takeout/Mail/Inbox.mbox",
    ] {
        let path = dir.path().join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, raw).unwrap();
    }
    let loaded = read_path(dir.path()).unwrap();
    let folders = loaded
        .iter()
        .map(|m| m.folder.as_str())
        .collect::<BTreeSet<_>>();
    assert_eq!(
        folders,
        BTreeSet::from(["Projects/April", "Apple", "Takeout/Mail/Inbox"])
    );
}

#[test]
fn two_phase_transfer_does_not_write_until_review_and_rechecks_source() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "a",
            &json!({"id":"a","provider":"local","folders":[{"id":"Inbox","name":"Inbox"}]}),
        )
        .unwrap();
    let mut msg = sample("Inbox").record().unwrap();
    msg["id"] = json!("source");
    store.import_backup_test_mail("a", msg).unwrap();
    let path = tmp.path().join("saved.mbox");
    let preview = transfer(&store, "a", &json!({"path":path,"format":"mbox"})).unwrap();
    assert!(!path.exists());
    assert_eq!(preview["messages"], 1);
    assert_eq!(preview["folders"], 1);
    transfer(&store, "a", &preview["request"]).unwrap();
    let read = transfer(&store, "a", &json!({"format":"import","path":path})).unwrap();
    assert_eq!(read["messages"], preview["messages"]);
    assert_eq!(read["folders"], preview["folders"]);
    let original = std::fs::read(&path).unwrap();
    std::fs::write(&path, encode(&[sample("Elsewhere")], "mbox").unwrap()).unwrap();
    assert!(transfer(&store, "a", &read["request"]).is_err());
    std::fs::write(&path, &original).unwrap();
    transfer(&store, "a", &read["request"]).unwrap();
    let dest = format!("archive-{}", val(&read, "/request/preview"));
    let accounts = store.accounts().unwrap();
    let archive = accounts.iter().find(|account| account.id == dest).unwrap();
    assert_eq!(archive.folders.len(), 1);
    assert_eq!(archive.folders[0].0, "Inbox");
    let imported = store.record(&dest, "Mail", "copy-0").unwrap();
    assert_eq!(
        imported["attachments"][0]["contentBytes"],
        store.record("a", "Mail", "source").unwrap()["attachments"][0]["contentBytes"]
    );
    assert_eq!(std::fs::read(path).unwrap(), original);
}
#[test]
fn external_mboxrd_unescapes_exactly_one_level_and_reads_takeout_labels() {
    let bytes=b"From x@example.test Mon Dec 22 12:00:00 2025\nSubject: Once\nX-Gmail-Labels: Inbox,Important\n\n>From one\n>>From two\n\n";
    let messages = decode(bytes, "Mail").unwrap();
    assert_eq!(messages[0].folder, "Inbox");
    assert_eq!(messages[0].body.trim(), "From one\n>From two");
}

#[test]
fn previewed_pst_imports_both_formats_into_a_fresh_local_mailbox() {
    for format in ["pst", "ansi"] {
        let tmp = tempfile::tempdir().unwrap();
        let store = Store::open(tmp.path()).unwrap();
        let path = tmp.path().join("mail.pst");
        let mail = [sample("Work/May"), sample("Travel/May")];
        export(&path, &mail, format).unwrap();
        let source = std::fs::read(&path).unwrap();
        let local = crate::calendar::LOCAL;
        let preview = transfer(&store, local, &json!({"format":"import","path":path})).unwrap();
        assert!(store.accounts().unwrap().is_empty());
        assert_eq!(preview["folders"], 2);
        assert_eq!(preview["messages"], 2);
        transfer(&store, local, &preview["request"]).unwrap();
        assert!(transfer(&store, local, &preview["request"]).is_err());
        let accounts = store.accounts().unwrap();
        assert_eq!(accounts.len(), 1);
        assert_eq!(accounts[0].folders.len(), 2);
        let paths: BTreeSet<_> = accounts[0].folders.iter().map(|f| f.0.as_str()).collect();
        assert_eq!(paths, BTreeSet::from(["Work/May", "Travel/May"]));
        assert_eq!(store.junk_folder(&accounts[0].id).unwrap(), None);
        let record = store.record(&accounts[0].id, "Mail", "copy-0").unwrap();
        assert_eq!(
            record["attachments"][0]["contentBytes"],
            B64.encode(&mail[0].files[0].bytes)
        );
        assert_eq!(std::fs::read(&path).unwrap(), source);
    }
}

#[test]
fn mbox_selection_export_and_bounded_decode_with_redacted_logging() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::open(tmp.path()).unwrap();
    store
        .save_config(
            "a",
            &json!({"id":"a","provider":"local","folders":[{"id":"Inbox","name":"Inbox"}]}),
        )
        .unwrap();
    let mut m1 = sample("Inbox");
    m1.subject = "Canary Selected One".into();
    m1.from = "canary.one@example.test".into();
    m1.body = "Start\rFrom cr-line\nFrom plain-line\n>From quoted-line".into();
    let mut r1 = m1.record().unwrap();
    r1["id"] = json!("sel-1");
    let mut m2 = sample("Inbox");
    m2.subject = "Canary Excluded Two".into();
    m2.mid = "second-excl@example.test".into();
    let mut r2 = m2.record().unwrap();
    r2["id"] = json!("sel-2");
    store.import_backup_test_mail("a", r1.clone()).unwrap();
    store.import_backup_test_mail("a", r2).unwrap();

    let sub = crate::diagnostics::RedactedFileSubscriber::for_profile(tmp.path()).unwrap();
    let out_path = tmp.path().join("canary-selection.mbox");
    tracing::subscriber::with_default(sub, || {
        let preview = transfer(
            &store,
            "a",
            &json!({"path": out_path, "format": "mbox", "messages": ["sel-1"]}),
        )
        .unwrap();
        assert_eq!(preview["messages"], 1);
        transfer(&store, "a", &preview["request"]).unwrap();
    });
    let raw = std::fs::read(&out_path).unwrap();
    let decoded = decode_mbox_bytes(&raw, "Inbox").unwrap();
    assert_eq!(decoded.len(), 1);
    assert_eq!(decoded[0]["subject"], "Canary Selected One");

    let direct = encode_mbox_records(&[("Inbox".into(), r1)]).unwrap();
    assert_eq!(decode_mbox_bytes(&direct, "Inbox").unwrap().len(), 1);

    let log = std::fs::read_to_string(tmp.path().join("logs").join("bareed.log")).unwrap();
    assert!(log.contains("event=archive.completed"), "{log}");
    for leaked in [
        "Canary Selected One",
        "canary.one@example.test",
        "canary-selection.mbox",
    ] {
        assert!(!log.contains(leaked), "log leaked {leaked:?}: {log}");
    }
}
