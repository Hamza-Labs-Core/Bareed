//! Targeted regression tests for PR #69 review findings 1, 3, 4, 7, and 8
//! (findings 2, 5, 6, and 9 are tested in `proton_keys` and `provider::proton::tests`).
use crate::{i18n, reader::Reader, store, workspace::Workspace, Desktop};
use serde_json::json;
use slint::{ComponentHandle, Model};
use std::path::Path;
use std::sync::{Arc, Mutex};

// Serialize Slint testing-backend + thread-local language tests so they never race.
static UI_LOCK: Mutex<()> = Mutex::new(());

fn test_ui() -> (tempfile::TempDir, Workspace, Desktop) {
    i_slint_backend_testing::init_no_event_loop();
    i18n::register_bundled_fonts();
    i18n::set_lang(i18n::Lang::En);
    let ui = Desktop::new().unwrap();
    i18n::apply_ui_lang(&ui);
    let tmp = tempfile::tempdir().unwrap();
    let s = Arc::new(store::Store::open(tmp.path()).unwrap());
    let reader = Reader::new(s, ui.as_weak());
    let accounts = vec![store::Account {
        id: "a1".into(),
        email: "me@example.test".into(),
        provider: "proton-native".into(),
        folders: vec![("0".into(), "Inbox".into(), "inbox".into(), false)],
        ..Default::default()
    }];
    let w = Workspace::new(reader, accounts).unwrap();
    (tmp, w, ui)
}

#[test]
fn proton_key_change_dialog_lists_every_recipient_in_scrollable_list() {
    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_tmp, mut w, ui) = test_ui();

    // Finding 1: 6 recipients with multi-key rotations must render one row per
    // recipient in `form_key_changes` instead of being crammed into the 54 px status label.
    let changes: Vec<_> = (1..=6)
        .map(|i| {
            json!({
                "email": format!("user{i}@proton.me"),
                "previous": [format!("AAAA00000000000{i}"), format!("BBBB00000000000{i}")],
                "current": [format!("AAAA00000000000{i}"), format!("CCCC00000000000{i}")],
            })
        })
        .collect();
    let result = json!({
        "draftId": "d1",
        "revision": 3,
        "protonKeyChanged": true,
        "keyChanges": changes,
    });
    w.confirm_proton_key_change(&result, false, &ui);

    assert_eq!(ui.get_form().as_str(), "Recipient key changed");
    let rows = ui.get_form_key_changes();
    assert_eq!(rows.row_count(), 6, "one row per recipient");
    for i in 0..6 {
        let row = rows.row_data(i).unwrap();
        let n = i + 1;
        assert!(
            row.recipient.as_str().contains(&format!("user{n}@proton.me")),
            "row {i} missing recipient: {:?}",
            row.recipient
        );
        assert!(
            row.detail.as_str().contains(&format!("CCCC 0000 0000 000{n}"))
                && row.detail.as_str().contains(&format!("BBBB 0000 0000 000{n}")),
            "row {i} must show added C and removed B: {:?}",
            row.detail
        );
    }
    // Status label holds only the short intro sentence, never the per-recipient fingerprints.
    let status = ui.get_status().to_string();
    assert!(!status.contains("user1@proton.me"), "status should stay concise: {status}");
    assert!(!status.contains("CCCC"), "fingerprints belong in the list, not status: {status}");

    // Closing the dialog clears the list.
    w.close_form(&ui);
    assert_eq!(ui.get_form_key_changes().row_count(), 0);
}

#[test]
fn server_settings_host_edit_recomputes_password_destination_note() {
    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_tmp, mut w, ui) = test_ui();

    // Start with an automatic lookup result for ann@bank.test.
    let found = json!({
        "found": true,
        "source": "autoconfig.bank.test",
        "email": "ann@bank.test",
        "username": "ann@bank.test",
        "imapHost": "imap.bank.test",
        "imapPort": "993",
        "imapTls": "TLS",
        "smtpHost": "smtp.bank.test",
        "smtpPort": "587",
        "smtpTls": "STARTTLS",
        "autoconfigImapHost": "imap.bank.test",
        "autoconfigSmtpHost": "smtp.bank.test",
        "ispdb": false,
        "outsideHosts": []
    });
    w.autoconfig_done(Ok(found), &ui);
    let initial = ui.get_form_message().to_string();
    assert!(
        ui.get_status().is_empty(),
        "setup password destination note must live in form_message, not the 54 px status label"
    );
    assert!(
        initial.contains("imap.bank.test") && initial.contains("smtp.bank.test"),
        "initial note must name discovered hosts: {initial}"
    );
    assert!(!initial.contains("outside your email domain"), "{initial}");

    // Open "Server settings" to reveal editable IMAP/SMTP host fields.
    assert!(w.submit("Server settings", &ui).unwrap().is_none());
    let fields = ui.get_fields();
    let imap_idx = (0..fields.row_count())
        .find(|&i| fields.row_data(i).unwrap().key.as_str() == "Incoming (IMAP) server")
        .expect("IMAP server field must be visible");

    // Finding 3 (round 1 & round 2): editing IMAP host must immediately recompute the
    // wrapped setup note from the values Connect will actually use, dropping the stale
    // host name and noting that the new host is outside ann@bank.test's domain.
    w.edit_field(imap_idx, "mail.other-provider.test".into(), &ui);
    let edited = ui.get_form_message().to_string();
    assert!(
        ui.get_status().is_empty(),
        "edited setup note must stay in form_message, not status"
    );
    assert!(
        !edited.contains("imap.bank.test"),
        "stale autoconfig host must not remain in note: {edited}"
    );
    assert!(
        edited.contains("mail.other-provider.test") && edited.contains("smtp.bank.test"),
        "note must name the live hosts Connect will use: {edited}"
    );
    assert!(
        edited.contains("outside your email domain"),
        "editing to an external host must show the outside-domain note: {edited}"
    );

    // Editing it back to the original host clears the outside-domain note.
    w.edit_field(imap_idx, "imap.bank.test".into(), &ui);
    let restored = ui.get_form_message().to_string();
    assert!(restored.contains("imap.bank.test"), "{restored}");
    assert!(!restored.contains("mail.other-provider.test"), "{restored}");
    assert!(!restored.contains("outside your email domain"), "{restored}");
}

#[test]
fn trust_new_key_action_translates_in_arabic() {
    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_tmp, mut w, ui) = test_ui();

    // Finding 4: switch to Arabic and verify "Trust new key & send" is translated via tr-action.
    i18n::set_lang(i18n::Lang::Ar);
    i18n::apply_ui_lang(&ui);

    let result = json!({
        "draftId": "d1",
        "revision": 1,
        "protonKeyChanged": true,
        "keyChanges": [{
            "email": "bob@proton.me",
            "previous": ["AAAA111100001111"],
            "current": ["BBBB222200002222"]
        }]
    });
    w.confirm_proton_key_change(&result, false, &ui);

    let translated_buttons: Vec<_> =
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(
            &ui,
            "الوثوق بالمفتاح الجديد والإرسال",
        )
        .collect();
    assert!(
        !translated_buttons.is_empty(),
        "Arabic label for 'Trust new key & send' must be rendered by tr-action"
    );
    let untranslated_buttons: Vec<_> =
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(
            &ui,
            "Trust new key & send",
        )
        .collect();
    assert!(
        untranslated_buttons.is_empty(),
        "Untranslated English 'Trust new key & send' must not appear in Arabic"
    );

    i18n::set_lang(i18n::Lang::En);
}

#[test]
fn embedded_browser_guard_uses_portable_regex_and_rejects_decoy() {
    // Finding 7: guard script must not rely on GNU-only \< \> anchors and audit.yml
    // must self-test against a decoy file before checking src/.
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let script = std::fs::read_to_string(
        root.join(".github").join("scripts").join("check-no-embedded-browsers.sh"),
    )
    .expect("read check-no-embedded-browsers.sh");
    assert!(
        !script.contains(r"\<") && !script.contains(r"\>"),
        "guard script must use portable regex without GNU-only \\< or \\>"
    );

    let audit_yml =
        std::fs::read_to_string(root.join(".github").join("workflows").join("audit.yml"))
            .expect("read audit.yml");
    assert!(
        audit_yml.contains("decoy.rs") && audit_yml.contains("check-no-embedded-browsers.sh"),
        "audit.yml must run the guard against a decoy file first"
    );
}

#[test]
fn audit_workflow_avoids_duplicate_pr_build_and_desktop_sets_fuzz_secs() {
    // Finding 8: drop duplicate fuzz-short from audit.yml, keep fuzz-nightly,
    // and set BAREED_FUZZ_SECS on one Desktop job.
    let root = Path::new(env!("CARGO_MANIFEST_DIR"));
    let audit_yml =
        std::fs::read_to_string(root.join(".github").join("workflows").join("audit.yml"))
            .expect("read audit.yml");
    assert!(
        !audit_yml.contains("fuzz-short:"),
        "audit.yml should not compile the app a second time in fuzz-short"
    );
    assert!(
        audit_yml.contains("fuzz-nightly:"),
        "audit.yml must keep the nightly libFuzzer job"
    );
    let desktop_yml =
        std::fs::read_to_string(root.join(".github").join("workflows").join("desktop.yml"))
            .expect("read desktop.yml");
    assert_eq!(
        desktop_yml.matches("BAREED_FUZZ_SECS=").count(),
        1,
        "desktop.yml must set BAREED_FUZZ_SECS on exactly one job"
    );
}

#[test]
fn proton_key_change_cancel_restores_compose_and_trust_sends_post_send_edits() {
    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_tmp, mut w, ui) = test_ui();

    // Open the compose form and fill recipients, subject, body, and an attachment.
    assert!(w.command("Compose", &ui).unwrap().is_none());
    assert_eq!(ui.get_form().as_str(), "New message");
    w.edit_field(0, "bob@proton.me".into(), &ui);
    w.edit_field(1, "carol@proton.me".into(), &ui);
    w.edit_field(3, "Quarterly report".into(), &ui);
    ui.set_editor_body("Initial paragraph.".into());
    w.edit_body("Initial paragraph.", &ui);

    let form_ver = ui.get_dialog_generation() as u64;
    let picked = Arc::new(crate::attachments::Picked {
        id: "att-1".into(),
        name: "budget.pdf".into(),
        bytes: b"%PDF-1.4 dummy".to_vec(),
    });
    w.add_files(form_ver, vec![picked], vec![], &ui);
    assert_eq!(ui.get_form_files().row_count(), 1);
    assert_eq!(ui.get_form_files().row_data(0).unwrap().name.as_str(), "budget.pdf");

    // User clicks Send; while the send is pending the compose editor remains open
    // and the user types additional edits into subject, To, and body.
    w.edit_field(3, "Quarterly report (updated)".into(), &ui);
    let post_send_body = "Initial paragraph.\nPost-send paragraph typed while pending.";
    ui.set_editor_body(post_send_body.into());
    w.edit_body(post_send_body, &ui);

    // Proton key-change response arrives for saved draft d42 revision 7.
    let key_change_res = json!({
        "draftId": "d42",
        "revision": 7,
        "protonKeyChanged": true,
        "keyChanges": [{
            "email": "bob@proton.me",
            "previous": ["AAAA111100001111"],
            "current": ["BBBB222200002222"]
        }]
    });
    w.confirm_proton_key_change(&key_change_res, false, &ui);
    assert_eq!(ui.get_form().as_str(), "Recipient key changed");

    // 1. Cancel must return the user to the exact same compose form with every
    // post-Send edit, recipient, subject, attachment, and draft id/revision intact.
    assert!(w.submit("Cancel", &ui).unwrap().is_none());
    assert_eq!(ui.get_form().as_str(), "New message");
    assert_eq!(ui.get_fields().row_data(0).unwrap().value.as_str(), "bob@proton.me");
    assert_eq!(ui.get_fields().row_data(1).unwrap().value.as_str(), "carol@proton.me");
    assert_eq!(
        ui.get_fields().row_data(3).unwrap().value.as_str(),
        "Quarterly report (updated)"
    );
    assert_eq!(ui.get_editor_body().as_str(), post_send_body);
    assert_eq!(ui.get_form_files().row_count(), 1);
    assert_eq!(ui.get_form_files().row_data(0).unwrap().name.as_str(), "budget.pdf");

    // Next Save draft must update draft d42 at revision 7 (no duplicate, no conflict).
    let save_job = w
        .submit("Save draft", &ui)
        .unwrap()
        .expect("Save draft must return a draft job");
    assert_eq!(save_job["op"], "draft");
    assert_eq!(save_job["body"]["id"], "d42");
    assert_eq!(save_job["body"]["revision"], 7);
    assert_eq!(save_job["body"]["retrySaved"], true);
    assert_eq!(save_job["body"]["subject"], "Quarterly report (updated)");
    assert_eq!(save_job["body"]["body"], post_send_body);
    assert_eq!(save_job["body"]["attachmentPlan"], json!([{"keep": "att-1"}]));

    // 2. "Trust new key & send" must submit the live edited compose draft (saving
    // post-Send edits first onto draft d42 rev 8) with approval tied to the exact
    // fingerprints shown in the prompt.
    let extra_edit = "Initial paragraph.\nPost-send paragraph typed while pending.\nOne more line.";
    ui.set_editor_body(extra_edit.into());
    w.edit_body(extra_edit, &ui);
    let key_change_res_2 = json!({
        "draftId": "d42",
        "revision": 8,
        "protonKeyChanged": true,
        "keyChanges": [{
            "email": "bob@proton.me",
            "previous": ["AAAA111100001111"],
            "current": ["BBBB222200002222"]
        }]
    });
    w.confirm_proton_key_change(&key_change_res_2, false, &ui);
    assert_eq!(ui.get_form().as_str(), "Recipient key changed");

    let send_job = w
        .submit("Trust new key & send", &ui)
        .unwrap()
        .expect("Trust new key & send must return a send job");
    assert_eq!(send_job["op"], "send");
    assert_eq!(send_job["body"]["id"], "d42");
    assert_eq!(send_job["body"]["revision"], 8);
    assert_eq!(send_job["body"]["subject"], "Quarterly report (updated)");
    assert_eq!(send_job["body"]["body"], extra_edit);
    assert_eq!(send_job["body"]["attachmentPlan"], json!([{"keep": "att-1"}]));
    assert_eq!(
        send_job["acceptKeyChanges"],
        json!({"bob@proton.me": ["BBBB222200002222"]})
    );

    // 3. Outbox retries have no compose form, so Cancel closes cleanly.
    w.close_form(&ui);
    let outbox_res = json!({
        "draftId": "d99",
        "revision": 2,
        "protonKeyChanged": true,
        "keyChanges": [{
            "email": "bob@proton.me",
            "previous": ["AAAA111100001111"],
            "current": ["CCCC333300003333"]
        }]
    });
    w.confirm_proton_key_change(&outbox_res, true, &ui);
    assert_eq!(ui.get_form().as_str(), "Recipient key changed");
    assert!(w.submit("Cancel", &ui).unwrap().is_none());
    assert!(
        ui.get_form().is_empty(),
        "Cancel on an Outbox key-change prompt must close without restoring compose"
    );
}

#[test]
fn setup_password_destination_note_renders_unclipped_in_scrollable_form() {
    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_tmp, mut w, ui) = test_ui();
    ui.window().set_size(slint::LogicalSize::new(1000.0, 760.0));

    // Autoconfig failed with long fallback explanation + two long external hosts +
    // outside-domain warning: this easily exceeds the old 54 px status label height.
    let long_imap = "imap-incoming-gateway-europe-west.hosting-provider-example.test";
    let long_smtp = "smtp-outgoing-relay-europe-west.hosting-provider-example.test";
    let fallback = json!({
        "found": false,
        "email": "ann@very-long-company-domain.test",
        "username": "ann@very-long-company-domain.test",
        "imapHost": long_imap,
        "imapPort": "993",
        "imapTls": "TLS",
        "smtpHost": long_smtp,
        "smtpPort": "465",
        "smtpTls": "TLS"
    });
    w.autoconfig_done(Ok(fallback), &ui);

    let note = ui.get_form_message().to_string();
    assert!(
        ui.get_status().is_empty(),
        "long setup note must not be put in the 54 px status label"
    );
    assert!(
        note.contains("Couldn't find settings")
            && note.contains(long_imap)
            && note.contains(long_smtp)
            && note.contains("outside your email domain"),
        "full wrapped setup note must include fallback, both hosts, and warning: {note}"
    );

    slint::platform::update_timers_and_animations();
    let rendered = i_slint_backend_testing::ElementHandle::find_by_accessible_label(&ui, &note)
        .find(|e| e.size().width > 100.0)
        .expect("full setup note must be rendered inside the scrollable form");
    assert!(
        rendered.size().height > 54.0,
        "wrapped note should grow past the old 54 px clip cap, got {} px",
        rendered.size().height
    );
}

#[test]
fn proton_key_change_dialog_focuses_cancel_scrolls_by_keyboard_and_escape_restores_compose() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::{Key, WindowEvent};
    use std::cell::RefCell;
    use std::rc::Rc;

    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_tmp, w, ui) = test_ui();
    ui.window().set_size(slint::LogicalSize::new(1000.0, 760.0));

    let state = Rc::new(RefCell::new(w));
    let submitted: Rc<RefCell<Vec<String>>> = Rc::new(RefCell::new(Vec::new()));

    // Wire submit and shortcut just like main.rs.
    {
        let state = state.clone();
        let submitted = submitted.clone();
        let weak = ui.as_weak();
        ui.on_submit(move |action| {
            submitted.borrow_mut().push(action.to_string());
            if let Some(ui) = weak.upgrade() {
                let _ = state.borrow_mut().submit(action.as_str(), &ui);
            }
        });
    }
    {
        let state = state.clone();
        let submitted = submitted.clone();
        let weak = ui.as_weak();
        ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
            let Some(ui) = weak.upgrade() else {
                return "".into();
            };
            crate::handle_shortcut(
                &ui,
                &text,
                ctrl,
                shift,
                alt,
                typing,
                |cmd| {
                    submitted.borrow_mut().push(cmd.to_owned());
                    let _ = state.borrow_mut().submit(cmd, &ui);
                },
                |cmd| {
                    let _ = state.borrow_mut().shortcut(cmd, &ui);
                },
            )
        });
    }

    // Open compose, type post-Send text, and let key-change replace the open form.
    {
        let mut w = state.borrow_mut();
        assert!(w.command("Compose", &ui).unwrap().is_none());
        w.edit_field(0, "user1@proton.me".into(), &ui);
        w.edit_field(3, "Keep this draft".into(), &ui);
        ui.set_editor_body("Typed after Send.".into());
        w.edit_body("Typed after Send.", &ui);
    }
    slint::platform::update_timers_and_animations();

    // Long list of 12 recipients so the key-change list genuinely overflows and scrolls.
    let changes: Vec<_> = (1..=12)
        .map(|i| {
            json!({
                "email": format!("user{i}@proton.me"),
                "previous": [format!("AAAA0000000000{:02}", i)],
                "current": [format!("BBBB0000000000{:02}", i)],
            })
        })
        .collect();
    let result = json!({
        "draftId": "d77",
        "revision": 4,
        "protonKeyChanged": true,
        "keyChanges": changes,
    });
    state
        .borrow_mut()
        .confirm_proton_key_change(&result, false, &ui);
    slint::platform::update_timers_and_animations();

    assert_eq!(ui.get_form().as_str(), "Recipient key changed");
    assert_eq!(ui.get_form_focus_target().as_str(), "Cancel");
    assert!(ui.get_form_focus_tick() > 0);
    assert!(
        ElementHandle::find_by_accessible_label(&ui, "Changed recipient keys")
            .next()
            .is_some(),
        "focusable scrollable key-changes list must be exposed"
    );

    // 1. Keyboard scrolling works on a long list (DownArrow / PageDown shift rows upward,
    // and Home returns to the top).
    let row_label = |idx: usize| -> String {
        ui.get_form_key_changes()
            .row_data(idx)
            .expect("recipient row data must exist")
            .recipient
            .to_string()
    };
    let first_recipient = row_label(0);
    let third_recipient = row_label(2);
    let y_first_top = ElementHandle::find_by_accessible_label(&ui, &first_recipient)
        .next()
        .expect("first recipient row must exist at top")
        .absolute_position()
        .y;
    let y_third_before = ElementHandle::find_by_accessible_label(&ui, &third_recipient)
        .next()
        .expect("third recipient row must exist")
        .absolute_position()
        .y;
    let send_key = |key: Key| {
        ui.window().dispatch_event(WindowEvent::KeyPressed { text: key.into() });
        ui.window().dispatch_event(WindowEvent::KeyReleased { text: key.into() });
        slint::platform::update_timers_and_animations();
    };
    send_key(Key::DownArrow);
    assert_eq!(ui.get_form().as_str(), "Recipient key changed");
    let y_third_after_down = ElementHandle::find_by_accessible_label(&ui, &third_recipient)
        .next()
        .expect("third recipient row must remain visible after DownArrow")
        .absolute_position()
        .y;
    assert!(
        y_third_after_down < y_third_before - 20.0,
        "DownArrow must scroll the long recipient list (y before={y_third_before}, after={y_third_after_down})"
    );
    send_key(Key::PageDown);
    assert_eq!(ui.get_form().as_str(), "Recipient key changed");
    send_key(Key::Home);
    assert_eq!(ui.get_form().as_str(), "Recipient key changed");
    let y_first_after_home = ElementHandle::find_by_accessible_label(&ui, &first_recipient)
        .next()
        .expect("first recipient row must return to view after Home")
        .absolute_position()
        .y;
    assert!(
        (y_first_after_home - y_first_top).abs() < 2.0,
        "Home must scroll back to top (top={y_first_top}, after Home={y_first_after_home})"
    );

    // 2. Pressing Escape when the dialog replaced an open compose form runs Cancel
    // and restores the compose form with its post-Send edits intact.
    send_key(Key::Escape);
    assert_eq!(ui.get_form().as_str(), "New message");
    assert_eq!(ui.get_editor_body().as_str(), "Typed after Send.");
    assert_eq!(
        submitted.borrow().last().map(String::as_str),
        Some("Cancel")
    );

    // 3. Re-opening the key-change dialog over the open compose form starts keyboard
    // focus on Cancel, so pressing Return activates Cancel (never Trust new key & send).
    submitted.borrow_mut().clear();
    state
        .borrow_mut()
        .confirm_proton_key_change(&result, false, &ui);
    slint::platform::update_timers_and_animations();
    assert_eq!(ui.get_form().as_str(), "Recipient key changed");

    send_key(Key::Return);
    assert_eq!(
        submitted.borrow().as_slice(),
        ["Cancel"],
        "initial focus must be on Cancel so Return cancels instead of trusting changed keys"
    );
    assert_eq!(ui.get_form().as_str(), "New message");
    assert_eq!(ui.get_editor_body().as_str(), "Typed after Send.");
}

#[test]
fn server_settings_email_edit_recomputes_outside_domain_and_drops_published_note() {
    let _guard = UI_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let (_tmp, mut w, ui) = test_ui();

    // Autoconfig found imap.bank.test / smtp.bank.test for ann@bank.test (in-domain).
    let found = json!({
        "found": true,
        "source": "autoconfig.bank.test",
        "email": "ann@bank.test",
        "username": "ann@bank.test",
        "imapHost": "imap.bank.test",
        "imapPort": "993",
        "imapTls": "TLS",
        "smtpHost": "smtp.bank.test",
        "smtpPort": "587",
        "smtpTls": "STARTTLS",
        "autoconfigEmail": "ann@bank.test",
        "autoconfigImapHost": "imap.bank.test",
        "autoconfigSmtpHost": "smtp.bank.test",
        "ispdb": false,
        "outsideHosts": []
    });
    w.autoconfig_done(Ok(found), &ui);
    let initial = ui.get_form_message().to_string();
    assert!(
        initial.contains("Found settings published by") && initial.contains("autoconfig.bank.test"),
        "{initial}"
    );
    assert!(!initial.contains("outside your email domain"), "{initial}");

    // Edit the Email field to another domain while keeping imap.bank.test / smtp.bank.test.
    let fields = ui.get_fields();
    let email_idx = (0..fields.row_count())
        .find(|&i| fields.row_data(i).unwrap().key.as_str() == "Email")
        .expect("Email field must be visible");
    w.edit_field(email_idx, "ann@other.test".into(), &ui);

    let after_email_edit = ui.get_form_message().to_string();
    assert!(
        !after_email_edit.contains("Found settings published by"),
        "must not claim settings were published for an email that was not looked up: {after_email_edit}"
    );
    assert!(
        after_email_edit.contains("imap.bank.test") && after_email_edit.contains("smtp.bank.test"),
        "must still name the hosts the password will go to: {after_email_edit}"
    );
    assert!(
        after_email_edit.contains("outside your email domain"),
        "must recompute the outside-domain warning for ann@other.test: {after_email_edit}"
    );

    // Inverse case: hosts were outside ann@bank.test, then user edits email to match those hosts.
    let external_found = json!({
        "found": true,
        "source": "autoconfig.bank.test",
        "email": "ann@bank.test",
        "username": "ann@bank.test",
        "imapHost": "imap.external.test",
        "imapPort": "993",
        "imapTls": "TLS",
        "smtpHost": "smtp.external.test",
        "smtpPort": "587",
        "smtpTls": "STARTTLS",
        "autoconfigEmail": "ann@bank.test",
        "autoconfigImapHost": "imap.external.test",
        "autoconfigSmtpHost": "smtp.external.test",
        "ispdb": false,
        "outsideHosts": ["imap.external.test", "smtp.external.test"]
    });
    w.autoconfig_done(Ok(external_found), &ui);
    assert!(ui.get_form_message().as_str().contains("outside your email domain"));
    let fields = ui.get_fields();
    let email_idx = (0..fields.row_count())
        .find(|&i| fields.row_data(i).unwrap().key.as_str() == "Email")
        .expect("Email field must be visible");
    w.edit_field(email_idx, "ann@external.test".into(), &ui);
    let matching_email = ui.get_form_message().to_string();
    assert!(
        !matching_email.contains("Found settings published by"),
        "must drop published-by note for unlooked-up email: {matching_email}"
    );
    assert!(
        !matching_email.contains("outside your email domain"),
        "warning must clear once email matches the hosts: {matching_email}"
    );
}

/// The names CI passes to skip the tests of large mailboxes. The first stands for
/// two tests, the second with files.
const LARGE_MAILBOX_TESTS: [&str; 3] = [
    "searching_fifty_thousand_messages_stays_bounded",
    "a_thousand_rules_over_two_hundred_thousand_messages_stay_bounded",
    "searches_of_two_hundred_thousand_messages_stay_quick",
];

fn source(path: &str) -> String {
    std::fs::read_to_string(Path::new(env!("CARGO_MANIFEST_DIR")).join(path))
        .unwrap_or_else(|e| panic!("read {path}: {e}"))
}

#[test]
fn the_generated_window_is_compiled_in_one_crate_only() {
    // It takes longer to compile than everything else together, and once took over
    // an hour of every macOS run. The library has it; the program and the title
    // bar test use it from there.
    const EXPANDED: &str = "slint::include_modules!()";
    assert_eq!(source("src/fuzz_lib.rs").matches(EXPANDED).count(), 1);
    for path in ["src/main.rs", "tests/cashmere.rs"] {
        assert!(
            !source(path).contains(EXPANDED),
            "{path} compiles the whole window again"
        );
    }
    assert!(
        !source(".github/workflows/desktop.yml").contains("-j 1 --no-run"),
        "the test programs no longer need to be built one after the other"
    );
}

#[test]
fn large_mailbox_tests_run_once_on_every_system_and_on_their_own() {
    let workflow = source(".github/workflows/desktop.yml");
    let runs: Vec<&str> = workflow
        .lines()
        .map(str::trim)
        .filter(|line| {
            line.contains("cargo test --release") && line.contains(LARGE_MAILBOX_TESTS[0])
        })
        .collect();
    let (ordinary, own): (Vec<&str>, Vec<&str>) =
        runs.into_iter().partition(|line| line.contains("--skip"));
    assert_eq!(ordinary.len(), 3, "Linux, macOS and Windows: {ordinary:?}");
    assert_eq!(own.len(), 1, "one step for every system: {own:?}");
    assert!(own[0].contains("--test-threads=1"), "{own:?}");
    for name in LARGE_MAILBOX_TESTS {
        for line in &ordinary {
            assert!(
                line.contains(&format!("--skip {name}")),
                "{name} skews the clock of: {line}"
            );
        }
        assert!(own[0].contains(name), "{name} is skipped and never run");
    }
    let (_, step) = workflow
        .split_once("- name: Check search and rule scaling on large mailboxes")
        .expect("the step of the large mailboxes");
    let step = step.split("\n      - ").next().unwrap();
    assert!(step.contains(own[0]), "{step}");
    assert!(
        !step.contains("runner.os"),
        "it runs on every system: {step}"
    );
}
