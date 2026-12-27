use super::*;
use crate::calendar::{LOCAL, extras::*};
fn database() -> (tempfile::TempDir, Store) {
    let tmp = tempfile::tempdir().unwrap();
    let s = Store::open(tmp.path()).unwrap();
    s.save_config("a",&json!({"id":"a","provider":"local","folders":[{"id":"one","name":"Inbox","role":"inbox"},{"id":"two","name":"Archive","role":"archive","quota":4096},{"id":"bin","role":"deleteditems"}]})).unwrap();
    (tmp, s)
}
const ICS:&[u8]=b"BEGIN:VCALENDAR\r\nVERSION:2.0\r\nBEGIN:VEVENT\r\nUID:meeting\r\nSUMMARY:First\r\nDTSTART:20260105T120000Z\r\nDTEND:20260105T130000Z\r\nEND:VEVENT\r\nBEGIN:VEVENT\r\nUID:meeting\r\nRECURRENCE-ID:20260112T120000Z\r\nSUMMARY:Moved\r\nDTSTART:20260113T120000Z\r\nDTEND:20260113T130000Z\r\nEND:VEVENT\r\nEND:VCALENDAR\r\n";
#[test]
fn import_identity_includes_the_recurrence_and_survives_reopen() {
    let (dir, s) = database();
    assert_eq!(import(&s, LOCAL, local::CALENDAR, ICS).unwrap(), 2);
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    assert_eq!(import(&s, LOCAL, local::CALENDAR, ICS).unwrap(), 0);
    assert_eq!(s.events(LOCAL).unwrap().len(), 2);
    assert!(import(&s, "a", "read-only", ICS).is_err());
}
#[test]
fn disabled_feeds_and_forecast_do_not_fetch_or_change_manual_events() {
    let (_dir, s) = database();
    s.save_item(LOCAL, "calendar", json!({"id":"manual"}))
        .unwrap();
    refresh(&s, |_| panic!("default must be offline")).unwrap();
    let id = subscribe(&s, "webcal://example.test/cal").unwrap();
    weather(&s, "40,-73").unwrap();
    let mut calls = 0;
    refresh(&s, |url| {
        calls += 1;
        Ok(if url.contains("forecast") {
            br#"{"daily":{"temperature_2m_max":[24]}}"#.to_vec()
        } else {
            ICS.to_vec()
        })
    })
    .unwrap();
    assert_eq!(calls, 2);
    assert_eq!(s.events(LOCAL).unwrap().len(), 3);
    disable(&s, &id).unwrap();
    weather(&s, "").unwrap();
    refresh(&s, |_| panic!("disabled")).unwrap();
    assert!(forecast(&s).unwrap().is_empty());
    assert_eq!(s.events(LOCAL).unwrap(), [json!({"id":"manual"})]);
    assert!(subscribe(&s, "http://example.test/").is_err());
}
#[test]
fn storage_and_dry_run_only_touch_the_chosen_mailbox() {
    let (_dir, s) = database();
    for (id, folder, size) in [("1", "one", 300), ("2", "two", 500)] {
        s.import_backup_test_mail(
            "a",
            json!({"id":id,"folder":folder,"size":size,"receivedDateTime":"2020-01-01T00:00:00Z"}),
        )
        .unwrap();
    }
    let report = s.storage_report("a").unwrap();
    assert_eq!(report["bytes"], 800);
    assert_eq!(report["folders"][0]["bytes"], 300);
    assert!(report["quota"].is_null());
    assert_eq!(report["folders"][1]["quota"], 4096);
    let policy = json!({"archive":60,"retain":365,"exit":false});
    assert_eq!(
        s.retention_plan("a", &policy, 1800000000).unwrap()["archive"],
        1
    );
    assert_eq!(
        s.retention_plan("a", &policy, 1800000000).unwrap()["retain"],
        1
    );
    assert_eq!(s.record("a", "Mail", "1").unwrap()["folder"], "one");
    assert_ne!(s.policy("a").unwrap()["exit"], true);
    s.cleanup_exit().unwrap();
    assert_eq!(s.record("a", "Mail", "2").unwrap()["folder"], "two");
}
#[test]
fn offline_local_and_remote_note_edits_survive_reconnect() {
    let (dir, s) = database();
    let original = s.edit_note("a", &Value::Null, "Original").unwrap();
    drop(s);
    let s = Store::open(dir.path()).unwrap();
    let mut sent = 0;
    s.sync_notes_with("a", |op| {
        sent += 1;
        assert_eq!(op["text"], "Original");
        Ok(json!({"id":"page","revision":"v1"}))
    })
    .unwrap();
    assert_eq!(sent, 1);
    let saved = s.notes("a").unwrap().remove(0);
    assert_eq!(saved["id"], original["id"]);
    s.edit_note("a", &saved, "Offline").unwrap();
    s.sync_notes_with("a", |op| {
        assert_eq!(op["action"], "read");
        Ok(json!({"id":"page","revision":"v2","text":"Elsewhere"}))
    })
    .unwrap();
    let notes = s.notes("a").unwrap();
    assert_eq!(notes.len(), 2);
    for text in ["Offline", "Elsewhere"] {
        assert!(notes.iter().any(|n| n["text"] == text));
    }
    s.edit_note("a", &saved, "Still editing").unwrap();
    assert_eq!(s.notes("a").unwrap().len(), 3);
}

#[test]
fn a_late_refresh_cannot_restore_disabled_data() {
    let (_dir, s) = database();
    let id = subscribe(&s, "https://example.test/shared.ics").unwrap();
    refresh(&s, |_| {
        disable(&s, &id)?;
        Ok(ICS.to_vec())
    })
    .unwrap();
    assert!(s.events(LOCAL).unwrap().is_empty());
    weather(&s, "38,10").unwrap();
    refresh(&s, |_| {
        weather(&s, "")?;
        Ok(br#"{"daily":{"temperature_2m_max":[22]}}"#.to_vec())
    })
    .unwrap();
    assert!(forecast(&s).unwrap().is_empty());
    assert!(s.extras(LOCAL, "sources").unwrap().is_empty());
}
#[test]
fn bilingual_holidays_are_local_and_repeatable() {
    let (_dir, s) = database();
    holidays(&s, "EG").unwrap();
    holidays(&s, "EG").unwrap();
    let events = s.events(LOCAL).unwrap();
    assert_eq!(events.len(), 3);
    assert!(
        events
            .iter()
            .any(|v| val(v, "/subject").contains("Revolution Day · عيد الثورة"))
    );
    refresh(&s, |_| panic!("offline holidays")).unwrap();
    disable(&s, "holiday-EG").unwrap();
    assert!(s.events(LOCAL).unwrap().is_empty());
}
#[test]
fn remote_failure_keeps_pending_text_and_edits_during_upload_are_preserved() {
    let (_dir, s) = database();
    let note = s.edit_note("a", &Value::Null, "First").unwrap();
    assert!(s.sync_notes_with("a", |_| Err("offline".into())).is_err());
    assert_eq!(s.notes("a").unwrap(), [note.clone()]);
    s.sync_notes_with("a", |_| {
        s.edit_note("a", &note, "During upload")?;
        Ok(json!({"id":"page","revision":"v1"}))
    })
    .unwrap();
    let copies = s.notes("a").unwrap();
    assert_eq!(copies.len(), 2);
    assert!(
        copies
            .iter()
            .any(|v| v["text"] == "During upload" && v["dirty"] == true)
    );
    assert!(
        copies
            .iter()
            .any(|v| v["text"] == "First" && v["page"] == "page")
    );
}

#[test]
fn scheduled_archiving_is_off_until_saved_and_never_removes_the_original() {
    let (_dir, s) = database();
    let cfg = json!({"id":"a","provider":"sample","folders":[{"id":"one","role":"inbox"},{"id":"two","role":"archive"},{"id":"bin","role":"trash"}]});
    s.save_config("a", &cfg).unwrap();
    for (id, folder) in [("old", "one"), ("archived", "two"), ("recent", "one")] {
        let date = if id == "recent" {
            "2027-01-14T07:00:00Z"
        } else {
            "2020-01-01T00:00:00Z"
        };
        s.import_backup_test_mail(
            "a",
            json!({"id":id,"folder":folder,"receivedDateTime":date,"body":{"content":"Kept"}}),
        )
        .unwrap();
    }
    let now = 1800000000;
    s.run_retention("a", now).unwrap();
    assert_eq!(s.record("a", "Mail", "old").unwrap()["folder"], "one");
    s.put_extra(
        "a",
        "policy",
        "daily",
        &json!({"archive":60,"retain":365,"exit":false}),
    )
    .unwrap();
    s.run_retention("a", now).unwrap();
    s.run_retention("a", now + 1).unwrap();
    for (id, folder) in [("old", "two"), ("archived", "bin"), ("recent", "one")] {
        let record = s.record("a", "Mail", id).unwrap();
        assert_eq!(record["folder"], folder);
        assert_eq!(record["body"]["content"], "Kept");
    }
    s.cleanup_exit().unwrap();
    assert_eq!(s.record("a", "Mail", "archived").unwrap()["folder"], "bin");
}

#[test]
fn exit_cleanup_requires_explicit_consent_and_only_purges_trash() {
    let (_dir, s) = database();
    s.save_config("sample",&json!({"id":"sample","provider":"sample","folders":[{"id":"Inbox","name":"Inbox","role":"inbox"},{"id":"Trash","name":"Trash","role":"trash"}]})).unwrap();
    for id in ["Inbox", "Trash"] {
        s.import_backup_test_mail(
            "sample",
            json!({"id":id,"folder":id,"receivedDateTime":"2025-01-01T00:00:00Z"}),
        )
        .unwrap();
    }
    let policy = json!({"exit":true,"archive":0,"retain":0});
    assert_eq!(
        s.retention_plan("sample", &policy, 1800000000).unwrap()["deleted"],
        1
    );
    s.cleanup_exit().unwrap();
    assert!(s.record("sample", "Mail", "Trash").is_ok());
    s.put_extra("sample", "policy", "daily", &policy).unwrap();
    s.cleanup_exit().unwrap();
    assert!(s.record("sample", "Mail", "Trash").is_err());
    assert!(s.record("sample", "Mail", "Inbox").is_ok());
}

#[test]
fn paths_distinguish_graph_folders_with_the_same_leaf_name() {
    let (_dir, s) = database();
    s.save_config(
        "a",
        &json!({"id":"a","provider":"outlook","folders":[
            {"id":"top","name":"Work"},{"id":"other","name":"Travel"},
            {"id":"one","name":"May","parentFolderId":"top"},
            {"id":"two","name":"May","parentFolderId":"other"}
        ]}),
    )
    .unwrap();
    for id in ["one", "two"] {
        s.import_backup_test_mail("a", json!({"id":id,"folder":id,"size":10}))
            .unwrap();
    }
    let report = s.storage_report("a").unwrap();
    assert_eq!(report["folders"][2]["name"], "Work/May");
    assert_eq!(report["folders"][3]["name"], "Travel/May");
    assert_ne!(
        crate::i18n::storage_usage(20, None),
        crate::i18n::storage_usage(20, Some(0))
    );
}

#[test]
fn unavailable_page_does_not_block_other_offline_notes() {
    let (_dir, s) = database();
    s.edit_note("a", &Value::Null, "Linked").unwrap();
    s.sync_notes_with("a", |_| Ok(json!({"id":"old","revision":"v1"})))
        .unwrap();
    s.edit_note("a", &Value::Null, "New").unwrap();
    assert!(
        s.sync_notes_with("a", |op| {
            if op["action"] == "read" {
                return Err("unavailable".into());
            }
            Ok(json!({"id":"new","revision":"v2"}))
        })
        .is_err()
    );
    let notes = s.notes("a").unwrap();
    assert!(
        notes
            .iter()
            .any(|v| v["text"] == "Linked" && v["page"] == "old")
    );
    assert!(
        notes
            .iter()
            .any(|v| v["text"] == "New" && v["page"] == "new" && v["dirty"] == false)
    );
}
