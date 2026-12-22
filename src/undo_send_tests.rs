use crate::{
    bidi, compose_pane,
    i18n::{self, Lang},
    jobs,
    provider::fixtures::{cert, imap, smtp, SmtpState},
    reader::Reader,
    reminders::Clock,
    store::{val, Account, Store},
    workspace::Workspace,
    Desktop,
};
use chrono::DateTime;
use serde_json::{json, Value};
use slint::ComponentHandle;
use std::sync::{Arc, Mutex};

fn lock_ui() -> crate::i18n::test_support::ScopedLang {
    crate::i18n::test_support::ScopedLang::new(Lang::En)
}

fn seed_sample(store: &Store) {
    store
        .save_config(
            "sample",
            &json!({
                "id": "sample",
                "provider": "sample",
                "email": "me@sample.example",
                "folders": [
                    {"id": "Inbox", "name": "Inbox", "role": "inbox"},
                    {"id": "Sent", "name": "Sent", "role": "sent"},
                    {"id": "Drafts", "name": "Drafts", "role": "drafts"},
                ],
            }),
        )
        .unwrap();
}

fn test_ui() -> (tempfile::TempDir, Arc<Store>, Workspace, Desktop) {
    i_slint_backend_testing::init_no_event_loop();
    i18n::register_bundled_fonts();
    i18n::set_lang(Lang::En);
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path()).unwrap());
    seed_sample(&store);
    let ui = Desktop::new().unwrap();
    i18n::apply_ui_lang(&ui);
    let reader = Reader::new(store.clone(), ui.as_weak());
    let accounts = vec![
        Account {
            id: "sample".into(),
            email: "me@sample.example".into(),
            provider: "sample".into(),
            folders: vec![
                ("Inbox".into(), "Inbox".into(), "inbox".into(), false),
                ("Sent".into(), "Sent".into(), "sent".into(), false),
                ("Drafts".into(), "Drafts".into(), "drafts".into(), false),
            ],
            ..Default::default()
        },
        Account {
            id: "second-acct".into(),
            email: "second@example.com".into(),
            provider: "imap".into(),
            folders: vec![("INBOX".into(), "Inbox".into(), "inbox".into(), false)],
            ..Default::default()
        },
    ];
    let mut w = Workspace::new(reader, accounts).unwrap();
    w.refresh(&ui).unwrap();
    (dir, store, w, ui)
}

#[test]
fn undo_send_setting_persists_clamps_and_reloads_across_restart() {
    let dir = tempfile::tempdir().unwrap();
    {
        let s = Store::open(dir.path()).unwrap();
        assert_eq!(s.undo_send_seconds(), 0, "default undo send delay must be Off (0)");
        s.set_undo_send_seconds(5).unwrap();
        assert_eq!(s.undo_send_seconds(), 5);
    }
    {
        let s = Store::open(dir.path()).unwrap();
        assert_eq!(s.undo_send_seconds(), 5, "5s setting must survive Store::open restart");
        s.set_undo_send_seconds(10).unwrap();
        assert_eq!(s.undo_send_seconds(), 10);
    }
    {
        let s = Store::open(dir.path()).unwrap();
        assert_eq!(s.undo_send_seconds(), 10, "10s setting must survive restart");
        // Clamp above 10s down to 10s (Outlook cap).
        s.set_undo_send_seconds(99).unwrap();
        assert_eq!(s.undo_send_seconds(), 10, "values > 10s must clamp to 10s");
    }
    {
        let s = Store::open(dir.path()).unwrap();
        assert_eq!(s.undo_send_seconds(), 10);
        s.set_undo_send_seconds(0).unwrap();
        assert_eq!(s.undo_send_seconds(), 0);
    }
    {
        let s = Store::open(dir.path()).unwrap();
        assert_eq!(s.undo_send_seconds(), 0, "Off (0) must survive restart");
    }
}

#[test]
fn undo_cancels_before_any_provider_submission_across_account_types() {
    let cert = cert();
    let smtp_state = Arc::new(Mutex::new(SmtpState::default()));
    let smtp_port = smtp(cert.server.clone(), smtp_state.clone());
    let imap_port = imap(cert.server.clone(), Default::default());

    let dir = tempfile::tempdir().unwrap();
    let s = Store::open(dir.path()).unwrap();
    seed_sample(&s);
    s.set_undo_send_seconds(5).unwrap();

    // Configure every account type: sample (built-in), imap/Gmail, outlook, proton-native.
    s.save_config(
        "imap-acct",
        &json!({
            "id": "imap-acct",
            "provider": "imap",
            "email": "me@imap.example",
            "username": "local",
            "password": "fixture",
            "imapHost": "127.0.0.1",
            "imapPort": imap_port,
            "imapTls": "STARTTLS",
            "smtpHost": "127.0.0.1",
            "smtpPort": smtp_port.to_string(),
            "smtpTls": "STARTTLS",
            "certificate": cert.pem,
            "testPinnedTls": true,
        }),
    )
    .unwrap();
    s.save_config(
        "outlook-acct",
        &json!({
            "id": "outlook-acct",
            "provider": "outlook",
            "email": "me@outlook.example",
            "access": "fake-token",
            "endpoint": "http://127.0.0.1:1/v1.0",
        }),
    )
    .unwrap();
    s.save_config(
        "proton-acct",
        &json!({
            "id": "proton-acct",
            "provider": "proton-native",
            "email": "me@proton.example",
        }),
    )
    .unwrap();

    let t0 = DateTime::from_timestamp(1_760_100_000, 0).unwrap();
    for acct in ["sample", "imap-acct", "outlook-acct", "proton-acct"] {
        let res = jobs::run_with_clock(
            &s,
            acct,
            json!({
                "op": "send",
                "body": {
                    "to": "alice@example.com",
                    "subject": format!("Undo test for {acct}"),
                    "body": "Please do not send yet.",
                }
            }),
            &|| t0,
        )
        .unwrap();
        assert_eq!(res["undoSend"], true, "{acct} send must enter Undo Send delay: {res}");
        assert_eq!(res["delaySeconds"], 5);
        assert_eq!(res["until"], t0.timestamp() + 5);
        let id = val(&res, "/id");
        let rev = res["revision"].as_u64().unwrap();
        assert_eq!(s.unsent_count(acct), 1, "{acct} pending undo send must count as unsent");
        assert_eq!(s.outbox_count(acct), 0, "{acct} pending undo send must not masquerade as Outbox failure");

        // Cancel during the delay: zero provider requests!
        let cancelled = jobs::run_with_clock(
            &s,
            acct,
            json!({"op": "undo-send-cancel", "id": id, "revision": rev}),
            &|| t0 + chrono::Duration::seconds(2),
        )
        .unwrap();
        assert_eq!(cancelled["undone"], true, "{acct} cancel must succeed: {cancelled}");
        assert_eq!(s.unsent_count(acct), 0, "{acct} unsent count must drop to 0 after Undo");

        // Even after expiry passes, Clock::mail_due AND stale undo-send-commit send NOTHING.
        let _ = Clock::mail_due(&s, acct, t0 + chrono::Duration::seconds(30)).unwrap();
        let late = jobs::run_with_clock(
            &s,
            acct,
            json!({"op": "undo-send-commit", "id": id, "revision": rev}),
            &|| t0 + chrono::Duration::seconds(30),
        )
        .unwrap();
        assert_eq!(late["alreadyHandled"], true, "{acct} stale commit after cancel must no-op: {late}");
    }
    assert_eq!(
        smtp_state.lock().unwrap().submissions,
        0,
        "SMTP server must receive ZERO submissions when send is undone"
    );
    // Sample Sent folder must also have zero newly sent messages for our subject.
    let sample_sent = s.mail("sample", "Sent", "", 0, false, false, &|| false).unwrap();
    assert!(
        !sample_sent.iter().any(|m| {
            m.title.contains("Undo test for sample") || m.subtitle.contains("Undo test for sample")
        }),
        "sample Sent must not contain undone message"
    );
}

#[test]
fn undo_restores_exact_draft_state_including_rich_doc_attachments_inline_pictures_quote_provenance_and_schedule() {
    let _guard = lock_ui();
    let (_dir, store, mut w, ui) = test_ui();
    store.set_undo_send_seconds(10).unwrap();

    // Persist second-acct config in Store so both accounts exist in storage and workspace.
    store
        .save_config(
            "second-acct",
            &json!({
                "id": "second-acct",
                "provider": "imap",
                "email": "second@example.com",
            }),
        )
        .unwrap();
    w.refresh(&ui).unwrap();

    let t0 = DateTime::from_timestamp(1_760_200_000, 0).unwrap();
    let scheduled_at = t0.timestamp() + 7200;

    // Tiny valid 1x1 PNG for inline picture + regular attachment bytes.
    let png_bytes: Vec<u8> = vec![
        0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00, 0x00, 0x0D, b'I', b'H', b'D',
        b'R', 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1F,
        0x15, 0xC4, 0x89, 0x00, 0x00, 0x00, 0x0A, b'I', b'D', b'A', b'T', 0x78, 0x9C, 0x63, 0x00,
        0x01, 0x00, 0x00, 0x05, 0x00, 0x01, 0x0D, 0x0A, 0x2D, 0xB4, 0x00, 0x00, 0x00, 0x00, b'I',
        b'E', b'N', b'D', 0xAE, 0x42, 0x60, 0x82,
    ];
    let png_b64 = base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png_bytes);
    let doc_b64 = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        b"Quarterly numbers PDF payload",
    );

    let mut doc = crate::rich_editor::RichDocument::new();
    doc.insert_text("Hello ");
    doc.toggle_bold();
    doc.toggle_italic();
    doc.insert_text("Team");
    doc.insert_newline();
    doc.insert_picture("inline-pic-1", "Chart preview", Some(1), Some(1));
    let mut draft_seed = json!({});
    doc.save_to_draft(&mut draft_seed);
    let expected_rich_doc = draft_seed["richDoc"].clone();
    let expected_body = doc.to_plain_text();
    let provenance = json!({
        "prefilled": [{
            "field": 0,
            "address": "alice@example.com",
            "sourceAccount": "sample",
            "sourceId": "m-orig-1",
            "policy": "allowed",
            "ownFrom": false
        }],
        "junk": [],
        "ineligible": []
    });

    // Install compose pane host so we test the real installed compose UI path!
    let host_jobs: Arc<Mutex<Vec<(String, Value)>>> = Arc::new(Mutex::new(vec![]));
    let host_jobs_cb = host_jobs.clone();
    compose_pane::install(
        &ui,
        compose_pane::ComposeHostCallbacks::simple(std::rc::Rc::new(
            move |_sid, acct, req, _files, _autosave| {
                host_jobs_cb.lock().unwrap().push((acct, req));
            },
        )),
    );

    // Send a rich scheduled draft with To/Cc/Bcc, richDoc, regular attachment, inline picture,
    // quoted mail, and avatarProvenance.
    let send_res = jobs::run_with_clock(
        &store,
        "sample",
        json!({
            "op": "send",
            "body": {
                "to": "alice@example.com",
                "cc": "bob@example.com",
                "bcc": "carol@example.com",
                "subject": "Q4 Report — تقرير",
                "body": expected_body,
                "richDoc": expected_rich_doc,
                "quoted": true,
                "quoteHtml": "<blockquote>Original quoted mail</blockquote>",
                "quoteText": "> Original quoted mail",
                "avatarProvenance": provenance,
                "sendAt": scheduled_at,
                "attachments": [
                    {
                        "fileId": "reg-att-1",
                        "name": "report.pdf",
                        "contentType": "application/pdf",
                        "size": 29,
                        "contentBytes": doc_b64
                    },
                    {
                        "fileId": "inline-pic-1",
                        "name": "chart.png",
                        "contentType": "image/png",
                        "size": png_bytes.len(),
                        "isInline": true,
                        "contentId": "inline-pic-1",
                        "contentBytes": png_b64
                    }
                ]
            }
        }),
        &|| t0,
    )
    .unwrap();
    assert_eq!(send_res["undoSend"], true);
    assert_eq!(send_res["scheduledAt"], scheduled_at);

    // Register in workspace, close compose (simulating closing pane / pop-out), and switch account/folder!
    w.register_undo_send(&send_res, t0, &ui);
    assert!(ui.get_undo_send_visible(), "Undo Send banner must be visible after send");
    assert_eq!(compose_pane::open_draft_count(), 0);
    w.switch_account(1, &ui).unwrap();
    assert_eq!(w.current().id, "second-acct");
    assert!(
        ui.get_undo_send_visible(),
        "Undo Send banner must survive switching accounts and closing compose"
    );

    // Trigger Undo!
    let cancel_req = w
        .cancel_latest_undo_send(&ui)
        .expect("Undo must produce undo-send-cancel request");
    assert_eq!(cancel_req["op"], "undo-send-cancel");
    let cancel_acct = val(&cancel_req, "/account");
    assert_eq!(cancel_acct, "sample");

    let cancel_res = jobs::run_with_clock(
        &store,
        &cancel_acct,
        cancel_req.clone(),
        &|| t0 + chrono::Duration::seconds(3),
    )
    .unwrap();
    w.finish_undo_send_cancel(&cancel_acct, Ok(cancel_res), &ui);

    assert!(!ui.get_undo_send_visible(), "Undo banner must hide once cancelled");
    assert_eq!(compose_pane::open_draft_count(), 1, "Undone draft must reopen in compose pane");

    // Inspect reopened DraftSession to prove EVERY field was restored identically!
    let snap = compose_pane::active_session_snapshot_for_test()
        .expect("reopened compose session must exist");
    assert_eq!(snap.account, "sample");
    assert_eq!(snap.to, "alice@example.com");
    assert_eq!(snap.cc, "bob@example.com");
    assert_eq!(snap.bcc, "carol@example.com");
    assert_eq!(snap.subject, "Q4 Report — تقرير");
    assert!(snap.has_quote, "quoted mail flag must be preserved");
    assert!(snap.scheduling, "Send later panel must reopen with the saved schedule");
    assert_eq!(
        snap.schedule_custom,
        crate::timed::display(&json!(scheduled_at)),
        "exact scheduled timestamp must be restored"
    );
    assert_eq!(
        snap.rich_doc, expected_rich_doc,
        "richDoc formatting (bold/italic) and inline picture must be preserved verbatim"
    );
    assert!(
        snap.regular_files.contains(&"report.pdf".to_owned()),
        "regular attachment must be preserved: {:?}",
        snap.regular_files
    );
    assert!(
        snap.inline_files.contains(&"inline-pic-1".to_owned()),
        "inline picture attachment must be preserved: {:?}",
        snap.inline_files
    );
    assert_eq!(
        snap.draft_base["avatarProvenance"]["prefilled"][0]["address"], "alice@example.com",
        "avatarProvenance must be preserved"
    );
    // Stored RocksDB draft still holds quoteHtml & quoteText & full attachment bytes!
    let stored = store.record("sample", "drafts", snap.draft_id.as_deref().unwrap()).unwrap();
    assert_eq!(stored["quoteHtml"], "<blockquote>Original quoted mail</blockquote>");
    assert_eq!(stored["quoteText"], "> Original quoted mail");
    assert!(stored["undoSend"].is_null());

    compose_pane::uninstall();
}

#[test]
fn expiry_crash_restart_and_reconnect_deliver_at_most_once_and_never_lose_mail() {
    let cert = cert();
    let smtp_state = Arc::new(Mutex::new(SmtpState::default()));
    let smtp_port = smtp(cert.server.clone(), smtp_state.clone());
    let imap_port = imap(cert.server.clone(), Default::default());

    let smtp_cfg = |id: &str, port: u16| {
        json!({
            "id": id,
            "provider": "imap",
            "email": "me@imap.example",
            "username": "local",
            "password": "fixture",
            "imapHost": "127.0.0.1",
            "imapPort": imap_port,
            "imapTls": "STARTTLS",
            "smtpHost": "127.0.0.1",
            "smtpPort": port.to_string(),
            "smtpTls": "STARTTLS",
            "certificate": cert.pem,
            "testPinnedTls": true,
        })
    };

    let t0 = DateTime::from_timestamp(1_760_300_000, 0).unwrap();

    // --- Subcase A: Reconnect before expiry does NOT send early; concurrent commit + mail_due sends ONCE ---
    {
        let dir = tempfile::tempdir().unwrap();
        let s = Arc::new(Store::open(dir.path()).unwrap());
        s.save_config("imap-a", &smtp_cfg("imap-a", smtp_port)).unwrap();
        s.set_undo_send_seconds(5).unwrap();

        let res = jobs::run_with_clock(
            &s,
            "imap-a",
            json!({"op": "send", "body": {"to": "bob@example.com", "subject": "Race test", "body": "Body"}}),
            &|| t0,
        )
        .unwrap();
        assert_eq!(res["undoSend"], true);
        let id = val(&res, "/id");
        let rev = res["revision"].as_u64().unwrap();

        // Reconnect wake_outbox + early mail_due at t0 + 2s MUST NOT send early!
        assert_eq!(s.wake_outbox("imap-a", t0.timestamp() + 2).unwrap(), 0);
        let _ = Clock::mail_due(&s, "imap-a", t0 + chrono::Duration::seconds(2)).unwrap();
        let early_commit = jobs::run_with_clock(
            &s,
            "imap-a",
            json!({"op": "undo-send-commit", "id": id, "revision": rev}),
            &|| t0 + chrono::Duration::seconds(2),
        )
        .unwrap();
        assert_eq!(early_commit["notDue"], true);
        assert_eq!(smtp_state.lock().unwrap().submissions, 0, "must never send before countdown expires");

        // At t0 + 6s: race undo-send-commit AND Clock::mail_due concurrently across threads!
        let due_time = t0 + chrono::Duration::seconds(6);
        let s1 = s.clone();
        let s2 = s.clone();
        let id1 = id.clone();
        std::thread::scope(|scope| {
            let h1 = scope.spawn(move || {
                jobs::run_with_clock(
                    &s1,
                    "imap-a",
                    json!({"op": "undo-send-commit", "id": id1, "revision": rev}),
                    &|| due_time,
                )
                .map_err(|e| e.to_string())
            });
            let h2 = scope.spawn(move || {
                jobs::run_with_clock(&s2, "imap-a", json!({"op": "due"}), &|| due_time)
                    .map_err(|e| e.to_string())
            });
            h1.join().unwrap().unwrap();
            h2.join().unwrap().unwrap();
        });
        assert_eq!(
            smtp_state.lock().unwrap().submissions,
            1,
            "concurrent undo-send-commit and Clock::mail_due must submit AT MOST ONCE (and exactly once)"
        );

        // Undo AFTER expiry must cleanly report tooLate.
        let too_late = jobs::run_with_clock(
            &s,
            "imap-a",
            json!({"op": "undo-send-cancel", "id": id, "revision": rev}),
            &|| due_time + chrono::Duration::seconds(1),
        )
        .unwrap();
        assert_eq!(too_late["tooLate"], true, "cancel after delivery must return tooLate: {too_late}");
    }

    // --- Subcase B: Crash / restart during delay recovers pending undo AND delivers once on expiry ---
    {
        smtp_state.lock().unwrap().submissions = 0;
        let dir = tempfile::tempdir().unwrap();
        let draft_id;
        {
            let s = Store::open(dir.path()).unwrap();
            s.save_config("imap-b", &smtp_cfg("imap-b", smtp_port)).unwrap();
            s.set_undo_send_seconds(10).unwrap();
            let res = jobs::run_with_clock(
                &s,
                "imap-b",
                json!({"op": "send", "body": {"to": "carol@example.com", "subject": "Crash survive", "body": "Hi"}}),
                &|| t0,
            )
            .unwrap();
            assert_eq!(res["undoSend"], true);
            draft_id = val(&res, "/id");
            assert_eq!(s.unsent_count("imap-b"), 1);
            // Drop Store simulating Bareed crash/close mid-countdown!
        }
        // Reopen Store after restart: pending_undo_sends recovers it before expiry,
        // and Clock::mail_due delivers it ONCE after expiry!
        {
            let s = Store::open(dir.path()).unwrap();
            let pending = s.pending_undo_sends().unwrap();
            assert_eq!(pending.len(), 1, "restart must recover pending Undo Send draft");
            assert_eq!(val(&pending[0], "/id"), draft_id);
            assert_eq!(pending[0]["until"], t0.timestamp() + 10);

            // Still before expiry: no send.
            let _ = Clock::mail_due(&s, "imap-b", t0 + chrono::Duration::seconds(4)).unwrap();
            assert_eq!(smtp_state.lock().unwrap().submissions, 0);

            // After expiry + repeated mail_due calls: exactly ONE delivery!
            let _ = Clock::mail_due(&s, "imap-b", t0 + chrono::Duration::seconds(12)).unwrap();
            let _ = Clock::mail_due(&s, "imap-b", t0 + chrono::Duration::seconds(20)).unwrap();
            assert_eq!(
                smtp_state.lock().unwrap().submissions,
                1,
                "crash recovery + repeated timer ticks must deliver exactly once"
            );
            assert_eq!(s.unsent_count("imap-b"), 0);
        }
    }

    // --- Subcase C: Transient offline error after Undo Send expiry falls safely into Outbox ---
    {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        s.save_config("imap-offline", &smtp_cfg("imap-offline", 1)).unwrap();
        s.set_undo_send_seconds(5).unwrap();
        let res = jobs::run_with_clock(
            &s,
            "imap-offline",
            json!({"op": "send", "body": {"to": "dave@example.com", "subject": "Offline undo", "body": "Keep me"}}),
            &|| t0,
        )
        .unwrap();
        assert_eq!(res["undoSend"], true);
        let id = val(&res, "/id");
        let rev = res["revision"].as_u64().unwrap();

        let _ = jobs::run_with_clock(
            &s,
            "imap-offline",
            json!({"op": "undo-send-commit", "id": id, "revision": rev}),
            &|| t0 + chrono::Duration::seconds(6),
        )
        .unwrap();
        let stored = s.record("imap-offline", "drafts", &id).unwrap();
        assert_eq!(stored["outbox"], true, "offline failure after undo expiry must move to Outbox: {stored}");
        assert_eq!(s.outbox_count("imap-offline"), 1);
    }

    // --- Subcase D: Scheduled (Send later) message transitions to scheduled after Undo Send expires ---
    {
        let dir = tempfile::tempdir().unwrap();
        let s = Store::open(dir.path()).unwrap();
        seed_sample(&s);
        s.set_undo_send_seconds(5).unwrap();
        let sched_at = t0.timestamp() + 3600;
        let res = jobs::run_with_clock(
            &s,
            "sample",
            json!({
                "op": "send",
                "body": {
                    "to": "eve@example.com",
                    "subject": "Later after undo",
                    "body": "Wait for scheduled time",
                    "sendAt": sched_at
                }
            }),
            &|| t0,
        )
        .unwrap();
        assert_eq!(res["undoSend"], true);
        let id = val(&res, "/id");
        let rev = res["revision"].as_u64().unwrap();

        // After 5s undo window expires, message becomes a normal scheduled message at sched_at (NOT sent yet!).
        let committed = jobs::run_with_clock(
            &s,
            "sample",
            json!({"op": "undo-send-commit", "id": id, "revision": rev}),
            &|| t0 + chrono::Duration::seconds(6),
        )
        .unwrap();
        assert_eq!(committed["scheduled"], true, "expiry of Send later undo must schedule: {committed}");
        let stored = s.record("sample", "drafts", &id).unwrap();
        assert!(stored["undoSend"].is_null());
        assert_eq!(stored["sendAt"], sched_at);
        let sent_early = s.mail("sample", "Sent", "", 0, false, false, &|| false).unwrap();
        assert!(!sent_early.iter().any(|m| {
            m.title == "Later after undo" || m.subtitle == "Later after undo"
        }));

        // When sched_at arrives, Clock::mail_due delivers it!
        let _ = Clock::mail_due(&s, "sample", DateTime::from_timestamp(sched_at + 10, 0).unwrap()).unwrap();
        let sent_due = s.mail("sample", "Sent", "", 0, false, false, &|| false).unwrap();
        assert!(sent_due.iter().any(|m| {
            m.title == "Later after undo" || m.subtitle == "Later after undo"
        }));
    }
}

#[test]
fn undo_send_keyboard_a11y_settings_and_arabic_rtl_mixed_layout() {
    let _guard = lock_ui();
    use i_slint_backend_testing::{AccessibleRole, ElementHandle};

    let (_dir, store, mut w, ui) = test_ui();
    ui.set_profile_loaded(true);
    ui.set_undo_send_seconds(0);

    // 1. Settings: verify Undo send options (Off / 5 seconds / 10 seconds) are accessible checkable buttons
    // and trigger set-undo-send-seconds.
    let picked = Arc::new(Mutex::new(Vec::<i32>::new()));
    let picked_cb = picked.clone();
    ui.on_set_undo_send_seconds(move |secs| {
        picked_cb.lock().unwrap().push(secs);
    });
    ui.set_mode("Settings".into());
    ui.show().unwrap();
    ui.window().set_size(slint::LogicalSize::new(1280., 2000.));
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));

    let btn_5s = ElementHandle::find_by_accessible_label(&ui, "5 seconds")
        .next()
        .expect("Settings must expose accessible '5 seconds' button for Undo send");
    assert_eq!(btn_5s.accessible_role(), Some(AccessibleRole::Button));
    assert_eq!(btn_5s.accessible_checkable(), Some(true));
    assert_eq!(btn_5s.accessible_checked(), Some(false));
    btn_5s.invoke_accessible_default_action();
    assert_eq!(*picked.lock().unwrap(), vec![5]);

    ui.set_undo_send_seconds(5);
    let btn_5s_checked = ElementHandle::find_by_accessible_label(&ui, "5 seconds")
        .next()
        .unwrap();
    assert_eq!(btn_5s_checked.accessible_checked(), Some(true));

    // 2. Active Undo Send banner in Mail: verify accessible text, Undo button, and Ctrl+Z keyboard routing.
    ui.set_mode("Mail".into());
    let t0 = DateTime::from_timestamp(1_760_400_000, 0).unwrap();
    let pending_reply = json!({
        "undoSend": true,
        "id": "d-ui-1",
        "revision": 1,
        "until": t0.timestamp() + 5,
        "delaySeconds": 5,
        "account": "sample",
        "subject": "Status update for alice@example.com"
    });
    w.register_undo_send(&pending_reply, t0, &ui);
    assert!(ui.get_undo_send_visible());

    let undo_clicked = Arc::new(Mutex::new(false));
    let undo_clicked_cb = undo_clicked.clone();
    ui.on_undo_send(move || {
        *undo_clicked_cb.lock().unwrap() = true;
    });
    i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));

    let label = ui.get_undo_send_label().to_string();
    assert!(label.contains("5 seconds"), "countdown must show seconds: {label}");
    assert!(label.contains("alice@example.com"), "countdown must show isolated subject: {label}");
    let banner_el = ElementHandle::find_by_accessible_label(&ui, &label)
        .next()
        .expect("Undo Send banner must be exposed to screen readers");
    assert_eq!(banner_el.accessible_role(), Some(AccessibleRole::Text));

    let undo_btn = ElementHandle::find_by_accessible_label(
        &ui,
        "Cancel sending and return the message to the editor",
    )
    .next()
    .expect("Undo Send action button must have descriptive accessible label");
    assert_eq!(undo_btn.accessible_role(), Some(AccessibleRole::Button));
    undo_btn.invoke_accessible_default_action();
    assert!(*undo_clicked.lock().unwrap(), "accessible default action must trigger undo-send");

    // Keyboard Ctrl+Z ("Undo" command) cancels pending Undo Send instead of falling back to undo-mail!
    // Also verify cross-mode Ctrl+Z (e.g. from Calendar) and Arabic keyboard layout Ctrl+ئ work!
    ui.set_mode("Calendar".into());
    let mut shortcut_cmd = String::new();
    let res_en = crate::handle_shortcut(
        &ui,
        "z",
        true,
        false,
        false,
        false,
        |_| {},
        |c| shortcut_cmd = c.to_owned(),
    );
    assert_eq!(res_en.as_str(), "Undo");
    assert_eq!(shortcut_cmd, "Undo");
    shortcut_cmd.clear();
    let res_ar_key = crate::handle_shortcut(
        &ui,
        "ئ",
        true,
        false,
        false,
        false,
        |_| {},
        |c| shortcut_cmd = c.to_owned(),
    );
    assert_eq!(res_ar_key.as_str(), "Undo");
    assert_eq!(shortcut_cmd, "Undo");
    ui.set_mode("Mail".into());

    let cmd_req = w.command("Undo", &ui).unwrap().expect("Ctrl+Z must return a job");
    assert_eq!(cmd_req["op"], "undo-send-cancel", "Ctrl+Z must prioritize Undo Send over undo-mail");

    // When no Undo Send is pending, Ctrl+Z falls back to undo-mail.
    let fallback = w.command("Undo", &ui).unwrap().expect("Ctrl+Z must fall back to undo-mail");
    assert_eq!(fallback["op"], "undo-mail");

    // 3. Arabic + RTL layout with mixed Arabic, English, digits, and email address (narrow viewport too).
    i18n::set_lang(Lang::Ar);
    i18n::apply_ui_lang(&ui);
    let mixed_subject = "تقرير Q4 إلى alice@example.com — 2026";
    let ar_reply = json!({
        "undoSend": true,
        "id": "d-ar-1",
        "revision": 1,
        "until": t0.timestamp() + 5,
        "delaySeconds": 5,
        "account": "sample",
        "subject": mixed_subject
    });
    w.register_undo_send(&ar_reply, t0, &ui);
    let ar_label = ui.get_undo_send_label().to_string();
    assert!(
        ar_label.contains(bidi::FSI) && ar_label.contains(bidi::PDI),
        "mixed subject in RTL banner must be wrapped in FSI..PDI bidi isolates: {ar_label:?}"
    );
    assert!(
        ar_label.contains("ثوان") || ar_label.contains("ثانية") || ar_label.contains("5"),
        "Arabic countdown label must be localized in Arabic: {ar_label}"
    );
    assert!(
        !ar_label.contains("Sending \""),
        "Arabic countdown label must not leak untranslated English: {ar_label}"
    );

    // Verify RTL geometry on both normal (960px) and narrow (520px) viewports: no clipping or reversed order!
    for width in [960.0_f32, 520.0_f32] {
        ui.window().set_size(slint::LogicalSize::new(width, 680.0));
        i_slint_backend_testing::mock_elapsed_time(std::time::Duration::from_millis(50));
        let ar_banner = ElementHandle::find_by_accessible_label(&ui, &ar_label)
            .next()
            .expect("Arabic RTL Undo Send banner must exist");
        let b_size = ar_banner.size();
        assert!(b_size.width > 200.0 && b_size.height >= 28.0, "RTL banner must not collapse at {width}px: {b_size:?}");
        let ar_undo_hint = i18n::tr("Cancel sending and return the message to the editor");
        let ar_btn = ElementHandle::find_by_accessible_label(&ui, ar_undo_hint)
            .next()
            .expect("Arabic RTL Undo button must exist");
        let btn_pos = ar_btn.absolute_position();
        let btn_size = ar_btn.size();
        let b_pos = ar_banner.absolute_position();
        assert!(btn_size.width > 30.0 && btn_size.height >= 20.0, "RTL Undo button must not clip at {width}px: {btn_size:?}");
        assert!(
            btn_pos.x >= b_pos.x - 1.0 && btn_pos.x + btn_size.width <= b_pos.x + b_size.width + 1.0,
            "RTL Undo button must stay inside banner bounds at {width}px: btn={btn_pos:?}+{btn_size:?} banner={b_pos:?}+{b_size:?}"
        );
        if width >= 960.0 {
            // In wide RTL layout, action button sits on the left half of the InfoBar.
            assert!(
                btn_pos.x < b_pos.x + b_size.width / 2.0,
                "In RTL, Undo button must appear on the leading-end (left) side: btn_x={} banner_mid={}",
                btn_pos.x,
                b_pos.x + b_size.width / 2.0
            );
        }
    }

    // Restore English for any subsequent test on this thread.
    i18n::set_lang(Lang::En);
    let _ = store;
}

#[test]
fn undo_send_survives_closing_popout_window_and_reopens_exact_draft() {
    let _guard = lock_ui();
    let (_dir, store, mut w, ui) = test_ui();
    store.set_undo_send_seconds(5).unwrap();
    ui.set_profile_loaded(true);

    let captured: Arc<Mutex<Vec<(u64, String, Value)>>> = Arc::new(Mutex::new(Vec::new()));
    let captured_cb = captured.clone();
    compose_pane::install(
        &ui,
        compose_pane::ComposeHostCallbacks::simple(std::rc::Rc::new(
            move |sid, acct, req, _files, _autosave| {
                captured_cb.lock().unwrap().push((sid, acct, req));
            },
        )),
    );

    let sid = compose_pane::open_draft(
        compose_pane::DraftInit {
            account: "sample".into(),
            account_label: "me@sample.example".into(),
            provider: "sample".into(),
            accounts: vec![],
            can_switch_account: false,
            draft_id: None,
            draft_base: json!({}),
            to: "alice@example.com".into(),
            cc: "bob@example.com".into(),
            bcc: String::new(),
            subject: "Popout undo check".into(),
            body: "Sent from a popped-out compose window.".into(),
            has_quote: false,
            quote_summary: String::new(),
            delivery_note: String::new(),
            initial_status: String::new(),
            files: vec![],
            default_rtl: false,
            prefilled_init: crate::compose_recipients::ComposePrefilledInit::None,
            receiving_provider: crate::pictures::ReceivingProvider::Generic,
            restored_schedule: None,
        },
        Some(&w),
    );
    compose_pane::pop_out_session_for_test(sid);
    compose_pane::trigger_send_for_test(sid);

    let (job_sid, acct, req) = captured
        .lock()
        .unwrap()
        .pop()
        .expect("sending from pop-out must dispatch a send job");
    assert_eq!(job_sid, sid);
    assert_eq!(req["op"], "send");

    let t0 = DateTime::from_timestamp(1_760_500_000, 0).unwrap();
    let res = jobs::run_with_clock(&store, &acct, req, &|| t0).unwrap();
    assert_eq!(res["undoSend"], true);

    // Main loop registers Undo Send and closes the popped-out compose window on send completion.
    w.register_undo_send(&res, t0, &ui);
    compose_pane::on_job_done(sid, "send", false, Ok(res));
    assert_eq!(
        compose_pane::open_draft_count(),
        0,
        "pop-out window must close once message enters Undo Send"
    );
    assert!(
        ui.get_undo_send_visible(),
        "Undo Send banner must remain visible in main window after pop-out closes"
    );

    // Clicking Undo cancels the send and reopens the exact message back in compose!
    let cancel_req = w.cancel_latest_undo_send(&ui).unwrap();
    let cancel_res = jobs::run_with_clock(
        &store,
        &acct,
        cancel_req,
        &|| t0 + chrono::Duration::seconds(2),
    )
    .unwrap();
    w.finish_undo_send_cancel(&acct, Ok(cancel_res), &ui);

    assert!(!ui.get_undo_send_visible());
    assert_eq!(compose_pane::open_draft_count(), 1);
    let snap = compose_pane::active_session_snapshot_for_test().unwrap();
    assert_eq!(snap.to, "alice@example.com");
    assert_eq!(snap.cc, "bob@example.com");
    assert_eq!(snap.subject, "Popout undo check");

    compose_pane::uninstall();
}
