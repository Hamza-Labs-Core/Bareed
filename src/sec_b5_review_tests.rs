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
    let initial = ui.get_status().to_string();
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

    // Finding 3: editing IMAP host must immediately recompute the status note
    // from the values Connect will actually use, dropping the stale host name
    // and noting that the new host is outside ann@bank.test's domain.
    w.edit_field(imap_idx, "mail.other-provider.test".into(), &ui);
    let edited = ui.get_status().to_string();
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
    let restored = ui.get_status().to_string();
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
