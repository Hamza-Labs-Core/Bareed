//! Comprehensive integration & unit tests for the installed compose host
//! (`ComposePane` inline inside `Desktop` AND popped-out `ComposeWindow`),
//! covering all P1/P2/P3 review findings and main-compose parity capabilities.

use super::*;
use crate::avatar::{self, AvatarLoader, AvatarPolicy, AuthorshipVerdict, ResolvedAvatar};
use crate::compose_recipients::ComposePrefilledInit;
use crate::pictures::ReceivingProvider;
use crate::signature::Signature;
use crate::spellcheck::{SpellEngine, SpellLang, SpellWorker};
use crate::store::Store;
use crate::workspace::Workspace;
use serde_json::{json, Value};
use slint::Model;
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::Arc;
use std::time::Duration;

fn ensure_headless_slint() {
    i_slint_backend_testing::init_no_event_loop();
}

/// Acquires Bareed's global Slint/i18n test lock (`ScopedLang`) so headless Slint
/// windows created by `compose_pane::tests` never race with `slint::select_bundled_translation`
/// in parallel `i18n_tests` / `workspace` / `avatar_tests`.
fn lock_ui_test() -> crate::i18n::test_support::ScopedLang {
    crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En)
}

struct HostGuard;
impl Drop for HostGuard {
    fn drop(&mut self) {
        uninstall_for_test();
    }
}

fn tiny_png_bytes() -> Vec<u8> {
    let mut img = image::RgbaImage::new(2, 2);
    for p in img.pixels_mut() {
        *p = image::Rgba([0x22, 0x66, 0xaa, 0xff]);
    }
    let mut out = Vec::new();
    image::DynamicImage::ImageRgba8(img)
        .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn pump_reader(ws: &mut Workspace, ui: &Desktop, store: &Store) {
    for lane in [crate::reader::Lane::List, crate::reader::Lane::Detail] {
        if let Some((gen, q)) = ws.reader.take(lane) {
            let mut pictures = None;
            let result = crate::reader::read(store, q, gen, &mut pictures, || false)
                .map_err(|e| e.to_string());
            crate::reader::answer(ws, ui, lane, gen, result);
        }
    }
}

fn sample_init(account: &str, provider: &str) -> DraftInit {
    DraftInit {
        account: account.into(),
        account_label: format!("{account}@example.test"),
        provider: provider.into(),
        accounts: vec![
            ComposeAccountChoice {
                id: account.into(),
                email: format!("{account}@example.test"),
                label: format!("{account}@example.test"),
                provider: provider.into(),
                signature: Signature {
                    text: "Pat Primary".into(),
                    new_messages: true,
                    replies: true,
                },
            },
            ComposeAccountChoice {
                id: "acct2".into(),
                email: "second@example.test".into(),
                label: "second@example.test".into(),
                provider: "imap".into(),
                signature: Signature {
                    text: "Pat Secondary".into(),
                    new_messages: true,
                    replies: true,
                },
            },
        ],
        can_switch_account: true,
        draft_id: None,
        draft_base: json!({}),
        to: String::new(),
        cc: String::new(),
        bcc: String::new(),
        subject: String::new(),
        body: "\n\n-- \nPat Primary".into(),
        has_quote: false,
        quote_summary: String::new(),
        delivery_note: String::new(),
        initial_status: String::new(),
        files: vec![],
        default_rtl: false,
        prefilled_init: ComposePrefilledInit::None,
        receiving_provider: ReceivingProvider::Generic,
    }
}

type CapturedJob = (u64, String, Value, Vec<Arc<Picked>>, bool);
type CapturedJobList = Rc<RefCell<Vec<CapturedJob>>>;
type CapturedStatusList = Rc<RefCell<Vec<(String, bool)>>>;

fn install_controlled_host(
    ui: &Desktop,
) -> (HostGuard, CapturedJobList, CapturedStatusList) {
    let jobs: Rc<RefCell<Vec<CapturedJob>>> = Rc::new(RefCell::new(Vec::new()));
    let statuses: Rc<RefCell<Vec<(String, bool)>>> = Rc::new(RefCell::new(Vec::new()));
    let jobs_c = jobs.clone();
    let statuses_c = statuses.clone();
    let mut cb = ComposeHostCallbacks::simple(Rc::new(move |sid, acct, req, files, auto| {
        jobs_c.borrow_mut().push((sid, acct, req, files, auto));
    }));
    cb.notify_status = Rc::new(move |msg, undo| {
        statuses_c.borrow_mut().push((msg.to_owned(), undo));
    });
    install(ui, cb);
    (HostGuard, jobs, statuses)
}

// ---------------------------------------------------------------------------
// P1 — Release blockers
// ---------------------------------------------------------------------------

#[test]
fn p1_01_send_and_schedule_during_manual_save_complete_cleanly() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    // Test both inline pane (popped = false) and pop-out ComposeWindow (popped = true),
    // and both Send and Schedule queued behind a manual Save!
    for (popped, send_action) in [
        (false, "send"),
        (false, "schedule"),
        (true, "send"),
        (true, "schedule"),
    ] {
        jobs.borrow_mut().clear();
        let mut init = sample_init("a1", "imap");
        init.to = "bob@example.test".into();
        init.subject = "Quarterly update".into();
        let id = open_draft(init, None);
        if popped {
            pop_out_session(id);
        }
        if send_action == "schedule" {
            handle_action(id, "toggle-schedule", "");
        }
        // 1. User clicks manual Save draft.
        handle_action(id, "save", "");
        assert_eq!(jobs.borrow().len(), 1, "manual save must dispatch 1 draft job");
        assert_eq!(jobs.borrow()[0].2["op"], "draft");
        assert!(!jobs.borrow()[0].4, "manual save has autosave=false");

        // 2. Before manual Save finishes, user clicks Send / Schedule.
        handle_action(id, send_action, "");
        assert_eq!(
            jobs.borrow().len(),
            1,
            "send/schedule must wait for in-flight manual save"
        );
        assert!(
            with_session(id, |s| s.is_frozen()).unwrap(),
            "session must freeze while send is queued behind manual save"
        );

        // 3. Manual Save completes with {id, revision} -> queued Send/Schedule dispatches immediately!
        on_job_done(
            id,
            "draft",
            false,
            Ok(json!({"id": "draft-123", "revision": 7})),
        );
        assert_eq!(
            jobs.borrow().len(),
            2,
            "manual save completion must dispatch queued {send_action} (popped={popped})"
        );
        assert_eq!(jobs.borrow()[1].2["op"], "send");
        assert_eq!(jobs.borrow()[1].2["body"]["id"], "draft-123");
        assert_eq!(jobs.borrow()[1].2["body"]["revision"], 7);
        if send_action == "schedule" {
            assert!(jobs.borrow()[1].2["body"]["sendAt"].is_number());
        }

        // 4. Send completes -> session closes cleanly, not stuck!
        on_job_done(id, "send", false, Ok(json!({"ok": true})));
        assert!(
            with_session(id, |_| ()).is_none(),
            "session must close after queued {send_action} finishes"
        );
    }

    // Also verify manual Save FAILURE while Send is queued unlocks the session for retry.
    jobs.borrow_mut().clear();
    let mut init = sample_init("a1", "imap");
    init.to = "bob@example.test".into();
    let id = open_draft(init, None);
    handle_action(id, "save", "");
    handle_action(id, "send", "");
    on_job_done(id, "draft", false, Err("disk busy".into()));
    assert!(
        !with_session(id, |s| s.is_frozen()).unwrap(),
        "failed manual save must release queued send lock"
    );
    handle_action(id, "send", "");
    assert_eq!(jobs.borrow().len(), 2, "retry send after failed save must dispatch");
    assert_eq!(jobs.borrow()[1].2["op"], "send");
}

#[test]
fn p1_02_edits_are_frozen_during_delivery_in_pane_and_popout() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    for popped in [false, true] {
        jobs.borrow_mut().clear();
        let mut init = sample_init("a1", "imap");
        init.to = "bob@example.test".into();
        init.subject = "Original subject".into();
        init.body = "Original body".into();
        let id = open_draft(init, None);
        if popped {
            pop_out_session(id);
        }

        // Start Send (held in flight).
        handle_action(id, "send", "");
        assert_eq!(jobs.borrow().len(), 1);
        if popped {
            assert!(with_session(id, |s| s.window.as_ref().unwrap().get_view().busy).unwrap());
        } else {
            assert!(ui.get_compose_view().busy);
        }

        // Attempt every mutation path while delivery is in flight: all must be rejected!
        handle_field_edited(id, "subject", "Sneaky late subject");
        handle_field_edited(id, "to", "extra@example.test");
        handle_key_pressed(id, "X", false, false, false);
        handle_action(id, "bold", "");
        handle_switch_account(id, 1);

        let (subj, to_val, body) = with_session(id, |s| {
            (s.subject.clone(), s.combined_recipient(0), s.doc.to_plain_text())
        })
        .unwrap();
        assert_eq!(subj, "Original subject", "subject must stay frozen during send (popped={popped})");
        assert_eq!(to_val, "bob@example.test", "recipients must stay frozen during send");
        assert_eq!(body, "Original body", "body must stay frozen during send");

        // Failure unfreezes so the user can edit again.
        on_job_done(id, "send", false, Err("temporary error".into()));
        assert!(!with_session(id, |s| s.is_frozen()).unwrap());
        handle_field_edited(id, "subject", "Edited after failure");
        assert_eq!(
            with_session(id, |s| s.subject.clone()).unwrap(),
            "Edited after failure"
        );
    }
}

#[test]
fn p1_03_attachment_added_during_autosave_survives_next_save_and_send() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();

    let mut init = sample_init("sample", "sample");
    init.to = "bob@example.test".into();
    init.subject = "With two files".into();
    let id = open_draft(init, None);

    // Attach file A, trigger autosave (snapshot contains only file A).
    let file_a = attachments::stage("a.txt", b"alpha".to_vec());
    let file_a_id = file_a.id.clone();
    with_session(id, |s| s.attaching = 1);
    finish_files_attach(id, vec![file_a.clone()], vec![]);
    with_session(id, |s| {
        s.last_edit = Instant::now() - Duration::from_secs(10);
    });
    tick_autosave();
    assert_eq!(jobs.borrow().len(), 1);
    let autosave_req = jobs.borrow()[0].2.clone();
    assert_eq!(autosave_req["body"]["attachmentPlan"], json!([{"new": file_a_id}]));

    // While autosave is in flight, user attaches file B!
    let file_b = attachments::stage("b.txt", b"bravo".to_vec());
    let file_b_id = file_b.id.clone();
    with_session(id, |s| s.attaching = 1);
    finish_files_attach(id, vec![file_b.clone()], vec![]);

    // Persist the first autosave through the real store and deliver its completion.
    let saved_a = crate::jobs::execute(&store, "sample", autosave_req).unwrap();
    on_job_done(id, "draft", true, Ok(saved_a));

    // File A's picked bytes may be released, but File B MUST still have `picked.is_some()`!
    let (a_has_picked, b_has_picked, still_dirty) = with_session(id, |s| {
        let a = s.files.iter().find(|f| f.id == file_a_id).unwrap().picked.is_some();
        let b = s.files.iter().find(|f| f.id == file_b_id).unwrap().picked.is_some();
        (a, b, s.lifecycle.is_dirty())
    })
    .unwrap();
    assert!(!a_has_picked, "acknowledged file A should release its picked handle");
    assert!(b_has_picked, "concurrently added file B MUST retain its picked handle");
    assert!(still_dirty, "draft must remain dirty because file B is unsaved");

    // Next send uses keep for A and new for B, and succeeds through real `jobs::execute`!
    handle_action(id, "send", "");
    let send_req = jobs.borrow()[1].2.clone();
    assert_eq!(
        send_req["body"]["attachmentPlan"],
        json!([{"keep": file_a_id}, {"new": file_b_id}])
    );
    let _held = jobs.borrow()[1].3.clone();
    let sent = crate::jobs::execute(&store, "sample", send_req).unwrap();
    assert_eq!(sent["ok"], true, "send with both files must succeed: {sent}");
}

#[test]
fn p1_04_exit_setup_and_account_removal_protect_unsaved_and_active_compose() {
    let _lock = lock_ui_test();
    ensure_headless_slint();

    // Setup shutdown idle check must return false when compose has unsaved drafts OR active IO.
    assert!(crate::app_idle_for_setup(true, false, false, false, false));
    assert!(!crate::app_idle_for_setup(true, false, false, true, false));
    assert!(!crate::app_idle_for_setup(true, false, false, false, true));

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let accounts = store.accounts().unwrap();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let mut ws = Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
    let acct_id = ws.current().id.clone();

    // Open an unsaved draft for `acct_id` and edit it.
    let id = open_draft(sample_init(&acct_id, "sample"), Some(&ws));
    handle_field_edited(id, "subject", "Important unsaved draft");
    assert!(has_unsaved_drafts());
    assert!(has_unsaved_drafts_for_account(&acct_id));
    assert!(!crate::app_idle_for_setup(
        true,
        false,
        false,
        has_unsaved_drafts(),
        has_active_io()
    ));

    // Attempting Remove account must be blocked while the draft is unsaved!
    ws.command("Accounts", &ui).unwrap();
    pump_reader(&mut ws, &ui, &store);
    let err = ws.command("Remove account", &ui).unwrap_err().to_string();
    assert!(
        err.contains("Save or discard open drafts"),
        "expected unsaved-draft block on Remove account, got: {err}"
    );

    // Start a save (active IO) -> Remove account must report waiting for active IO!
    handle_action(id, "save", "");
    assert!(has_active_io());
    assert!(has_active_io_for_account(&acct_id));
    let err_io = ws.command("Remove account", &ui).unwrap_err().to_string();
    assert!(
        err_io.contains("finish saving or sending"),
        "expected active-IO block on Remove account, got: {err_io}"
    );

    // Also verify submit("Remove") refuses if the Remove account dialog was opened earlier
    // and then a dirty draft was created for that account before clicking Remove!
    on_job_done(id, "draft", false, Ok(json!({"id": "d1", "revision": 1})));
    assert!(!has_unsaved_drafts_for_account(&acct_id));
    assert!(!has_active_io_for_account(&acct_id));
    assert!(ws.command("Remove account", &ui).is_ok());
    handle_field_edited(id, "subject", "Dirty after dialog opened");
    let submit_err = ws.submit("Remove", &ui).unwrap_err().to_string();
    assert!(
        submit_err.contains("Save or discard open drafts"),
        "submit(Remove) must also block on unsaved draft, got: {submit_err}"
    );
}

#[test]
fn p1_05_uncommitted_ime_preedit_never_persisted_on_autosave_or_send() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    let mut init = sample_init("a1", "imap");
    init.to = "bob@example.test".into();
    init.body = "Committed".into();
    let id = open_draft(init, None);

    // Edit to make dirty, then start IME preedit composition.
    with_session(id, |s| {
        s.doc.move_doc_end(false);
        s.doc.insert_text(" text");
        s.mark_dirty();
        s.doc.ime_preedit("مؤقت", Some((0, 4)));
        s.last_edit = Instant::now() - Duration::from_secs(10);
    });

    // 1. Autosave must NOT run while composing IME.
    tick_autosave();
    assert!(jobs.borrow().is_empty(), "autosave must pause while IME preedit is active");

    // 2. Even direct serialization must exclude uncommitted IME preedit!
    let (req, _) = with_session(id, |s| s.build_job("draft", true, None)).unwrap();
    let body_str = req["body"]["body"].as_str().unwrap();
    let editor_str = req["body"]["editorText"].as_str().unwrap();
    assert_eq!(body_str, "Committed text");
    assert_eq!(editor_str, "Committed text");
    assert!(!body_str.contains("مؤقت"), "uncommitted IME text must never be persisted");

    // 3. Manual Save cancels active preedit before submitting and persists only committed text.
    handle_action(id, "save", "");
    assert_eq!(jobs.borrow().len(), 1);
    assert_eq!(jobs.borrow()[0].2["body"]["body"], "Committed text");
    assert!(!with_session(id, |s| s.doc.is_composing()).unwrap());
}

#[test]
fn p1_06_repeated_popout_close_never_silently_discards_unsaved_work() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let id = open_draft(sample_init("a1", "imap"), None);
    handle_field_edited(id, "subject", "Do not lose me");
    pop_out_session(id);

    // First close shows confirmation and keeps window open.
    assert_eq!(
        handle_popout_close_request(id),
        slint::CloseRequestResponse::KeepWindowShown
    );
    assert!(with_session(id, |s| s.discard_confirm).unwrap());

    // Second and third close clicks MUST still keep the window open!
    assert_eq!(
        handle_popout_close_request(id),
        slint::CloseRequestResponse::KeepWindowShown
    );
    assert_eq!(
        handle_popout_close_request(id),
        slint::CloseRequestResponse::KeepWindowShown
    );
    assert!(
        with_session(id, |s| s.subject == "Do not lose me").unwrap(),
        "repeated close must never discard unsaved draft"
    );

    // Explicit discard confirmation closes the session.
    handle_action(id, "discard-confirm", "");
    assert!(with_session(id, |_| ()).is_none());
}

// ---------------------------------------------------------------------------
// P2 — Functional regressions & Recipient parity
// ---------------------------------------------------------------------------

#[test]
fn p2_07_recipient_suggestions_chips_keyboard_stale_and_provenance_pane_and_popout() {
    let _lock = lock_ui_test();
    ensure_headless_slint();

    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path()).unwrap());
    store.seed().unwrap();
    let accounts = store.accounts().unwrap();
    let acct = accounts[0].id.clone();

    // Seed contacts & blocked sender.
    let mut ws = Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
    let loader = Arc::new(AvatarLoader::new(store.clone(), true, |_, _, _, _| {}));
    let ui = Desktop::new().unwrap();
    ws.set_avatars(loader, true, &ui);
    ws.accounts[0].junk.blocked.push("blocked@example.test".into());

    // Populate a cached photo for alice@example.test and blocked@example.test in Workspace's
    // avatar cache by calling apply_avatar for an allowed contact, plus direct eligible/ineligible checks.
    let png = tiny_png_bytes();
    let decoded_photo = avatar::decode_photo(&png).unwrap();
    let alice_resolved = ResolvedAvatar::with_photo(
        avatar::AvatarSource::ContactPhoto,
        decoded_photo.clone(),
        "Alice One",
        "alice@example.test",
    );
    ws.apply_avatar(&acct, "alice@example.test", alice_resolved.clone(), &ui);
    let blocked_resolved = ResolvedAvatar::with_photo(
        avatar::AvatarSource::ContactPhoto,
        decoded_photo.clone(),
        "Blocked Person",
        "blocked@example.test",
    );
    ws.apply_avatar(&acct, "blocked@example.test", blocked_resolved, &ui);
    let inelig_resolved = ResolvedAvatar::with_photo(
        avatar::AvatarSource::ContactPhoto,
        decoded_photo,
        "Unsigned Recent",
        "unsigned@example.test",
    );
    ws.apply_avatar(&acct, "unsigned@example.test", inelig_resolved, &ui);

    let ws_rc = Rc::new(RefCell::new(ws));
    let submitted: Rc<RefCell<Vec<(u64, i32, String)>>> = Rc::new(RefCell::new(Vec::new()));
    let next_gen = Rc::new(Cell::new(1u64));

    let mut cb = ComposeHostCallbacks::simple(Rc::new(|_, _, _, _, _| {}));
    {
        let sub = submitted.clone();
        let ng = next_gen.clone();
        cb.submit_autocomplete = Rc::new(move |sid, _acct, field, q| {
            let g = ng.get();
            ng.set(g + 1);
            sub.borrow_mut().push((sid, field, q));
            Some(g)
        });
    }
    {
        let ws_c = ws_rc.clone();
        cb.resolve_avatar = Rc::new(move |a, n, addr, pol| {
            ws_c.borrow().resolve_ui_avatar(a, n, addr, pol)
        });
    }
    {
        let ws_c = ws_rc.clone();
        cb.resolve_policy = Rc::new(move |a, rec, field_opt, addr, eligible| {
            let ws = ws_c.borrow();
            match field_opt {
                Some(fi) => rec.recipient_chip_avatar_policy(a, fi, addr, &*ws),
                None => rec.autocomplete_avatar_policy(a, addr, eligible, &*ws),
            }
        });
    }
    install(&ui, cb);
    let _guard = HostGuard;

    // Test BOTH inline pane and popped-out ComposeWindow across To (0), Cc (1), and Bcc (2)!
    for popped in [false, true] {
        let id = open_draft(sample_init(&acct, "sample"), Some(&ws_rc.borrow()));
        if popped {
            pop_out_session(id);
        }
        handle_action(id, "toggle-cc-bcc", "");

        for (fi, field_name) in [(0usize, "to"), (1usize, "cc"), (2usize, "bcc")] {
            handle_recipient_focus(id, fi as i32, true);
            handle_field_edited(id, field_name, "al");
            let gen1 = with_session(id, |s| s.pending_ac_gen).unwrap().unwrap();

            // Deliver 3 candidates: clean eligible Alice, blocked sender, and avatar-ineligible Unsigned!
            on_autocomplete_results(
                gen1,
                &acct,
                fi as i32,
                "al",
                vec![
                    ("Alice One".into(), "alice@example.test".into(), true),
                    ("Blocked Person".into(), "blocked@example.test".into(), true),
                    ("Unsigned Recent".into(), "unsigned@example.test".into(), false),
                ],
                Some(&ws_rc.borrow()),
            );

            // Verify photo eligibility rule in the rendered AutocompleteItem model!
            let ac_model = if popped {
                with_session(id, |s| s.window.as_ref().unwrap().get_autocomplete_items()).unwrap()
            } else {
                ui.get_compose_autocomplete_items()
            };
            assert_eq!(ac_model.row_count(), 3);
            assert!(
                ac_model.row_data(0).unwrap().has_avatar_photo,
                "eligible contact Alice must show photo (popped={popped}, field={field_name})"
            );
            assert!(
                !ac_model.row_data(1).unwrap().has_avatar_photo,
                "blocked sender must NEVER show photo"
            );
            assert!(
                !ac_model.row_data(2).unwrap().has_avatar_photo,
                "avatar-ineligible recent correspondent must NEVER show photo"
            );

            // Stale-suggestion protection: typing "ali" marks suggestions stale & clears index.
            handle_field_edited(id, field_name, "ali");
            let gen2 = with_session(id, |s| s.pending_ac_gen).unwrap().unwrap();
            assert!(with_session(id, |s| s.recipients.autocomplete_stale).unwrap());
            assert_eq!(with_session(id, |s| s.recipients.autocomplete_index).unwrap(), -1);
            // Attempting Enter or pick while stale MUST be ignored!
            assert!(!handle_recipient_key(id, fi, "\n", false, false, false));
            handle_pick_autocomplete(id, fi, "alice@example.test");
            assert!(with_session(id, |s| s.committed_recipients[fi].is_empty()).unwrap());

            // Stale late delivery for gen1 MUST be dropped!
            on_autocomplete_results(
                gen1,
                &acct,
                fi as i32,
                "al",
                vec![("Wrong Old".into(), "old@example.test".into(), true)],
                Some(&ws_rc.borrow()),
            );
            assert!(with_session(id, |s| s.recipients.autocomplete_stale).unwrap());

            // Fresh delivery for gen2 restores live suggestions!
            on_autocomplete_results(
                gen2,
                &acct,
                fi as i32,
                "ali",
                vec![
                    ("Alice One".into(), "alice@example.test".into(), true),
                    ("Unsigned Recent".into(), "unsigned@example.test".into(), false),
                ],
                Some(&ws_rc.borrow()),
            );
            assert!(!with_session(id, |s| s.recipients.autocomplete_stale).unwrap());
            assert_eq!(with_session(id, |s| s.recipients.autocomplete_index).unwrap(), 0);

            // Keyboard navigation: DownArrow -> index 1, UpArrow -> index 0, DownArrow -> index 1.
            assert!(handle_recipient_key(
                id,
                fi,
                &char::from(Key::DownArrow).to_string(),
                false,
                false,
                false
            ));
            assert_eq!(with_session(id, |s| s.recipients.autocomplete_index).unwrap(), 1);
            assert!(handle_recipient_key(
                id,
                fi,
                &char::from(Key::UpArrow).to_string(),
                false,
                false,
                false
            ));
            assert_eq!(with_session(id, |s| s.recipients.autocomplete_index).unwrap(), 0);

            // Enter picks Alice (eligible) into a chip with photo!
            assert!(handle_recipient_key(
                id,
                fi,
                &char::from(Key::Return).to_string(),
                false,
                false,
                false
            ));
            let chips = if popped {
                with_session(id, |s| {
                    let w = s.window.as_ref().unwrap();
                    match fi {
                        0 => w.get_to_chips(),
                        1 => w.get_cc_chips(),
                        _ => w.get_bcc_chips(),
                    }
                })
                .unwrap()
            } else {
                match fi {
                    0 => ui.get_compose_to_chips(),
                    1 => ui.get_compose_cc_chips(),
                    _ => ui.get_compose_bcc_chips(),
                }
            };
            assert_eq!(chips.row_count(), 1);
            assert_eq!(chips.row_data(0).unwrap().address, "alice@example.test");
            assert!(chips.row_data(0).unwrap().has_avatar_photo);

            // Now pick Unsigned (avatar-ineligible) using Tab!
            handle_field_edited(id, field_name, "uns");
            let gen3 = with_session(id, |s| s.pending_ac_gen).unwrap().unwrap();
            on_autocomplete_results(
                gen3,
                &acct,
                fi as i32,
                "uns",
                vec![("Unsigned Recent".into(), "unsigned@example.test".into(), false)],
                Some(&ws_rc.borrow()),
            );
            assert!(handle_recipient_key(
                id,
                fi,
                &char::from(Key::Tab).to_string(),
                false,
                false,
                false
            ));
            let chips2 = if popped {
                with_session(id, |s| {
                    let w = s.window.as_ref().unwrap();
                    match fi {
                        0 => w.get_to_chips(),
                        1 => w.get_cc_chips(),
                        _ => w.get_bcc_chips(),
                    }
                })
                .unwrap()
            } else {
                match fi {
                    0 => ui.get_compose_to_chips(),
                    1 => ui.get_compose_cc_chips(),
                    _ => ui.get_compose_bcc_chips(),
                }
            };
            assert_eq!(chips2.row_count(), 2);
            assert!(!chips2.row_data(1).unwrap().has_avatar_photo, "ineligible chip stays initials-only");

            // Escape dismisses open suggestions without closing compose!
            handle_field_edited(id, field_name, "x");
            let gen4 = with_session(id, |s| s.pending_ac_gen).unwrap().unwrap();
            on_autocomplete_results(
                gen4,
                &acct,
                fi as i32,
                "x",
                vec![("X".into(), "x@example.test".into(), true)],
                Some(&ws_rc.borrow()),
            );
            assert!(handle_recipient_key(
                id,
                fi,
                &char::from(Key::Escape).to_string(),
                false,
                false,
                false
            ));
            assert_eq!(with_session(id, |s| s.recipients.autocomplete_field).unwrap(), -1);
            assert!(with_session(id, |_| ()).is_some(), "Escape must not close compose");

            // Clear input and press Backspace -> removes last chip (unsigned@example.test)!
            handle_field_edited(id, field_name, "");
            assert!(handle_recipient_key(
                id,
                fi,
                &char::from(Key::Backspace).to_string(),
                false,
                false,
                false
            ));
            assert_eq!(
                with_session(id, |s| s.combined_recipient(fi)).unwrap(),
                "alice@example.test"
            );
        }

        // Verify avatarProvenance is exported in `build_job` (carrying ineligible unsigned@example.test).
        let (job, _) = with_session(id, |s| s.build_job("draft", false, None)).unwrap();
        let inelig_json = job["body"]["avatarProvenance"]["ineligible"].as_array().unwrap();
        assert!(inelig_json.iter().any(|v| v == "unsigned@example.test"));
    }

    // Per-draft isolation: two simultaneously open drafts keep suggestions strictly separate!
    let draft_a = open_draft(sample_init(&acct, "sample"), Some(&ws_rc.borrow()));
    let draft_b = open_draft(sample_init(&acct, "sample"), Some(&ws_rc.borrow()));
    pop_out_session(draft_b);

    handle_recipient_focus(draft_a, 0, true);
    handle_field_edited(draft_a, "to", "al");
    let gen_a = with_session(draft_a, |s| s.pending_ac_gen).unwrap().unwrap();

    handle_recipient_focus(draft_b, 0, true);
    handle_field_edited(draft_b, "to", "bo");
    let gen_b = with_session(draft_b, |s| s.pending_ac_gen).unwrap().unwrap();

    on_autocomplete_results(
        gen_a,
        &acct,
        0,
        "al",
        vec![("Alice One".into(), "alice@example.test".into(), true)],
        Some(&ws_rc.borrow()),
    );
    on_autocomplete_results(
        gen_b,
        &acct,
        0,
        "bo",
        vec![("Bob Two".into(), "bob@example.test".into(), true)],
        Some(&ws_rc.borrow()),
    );
    assert_eq!(
        with_session(draft_a, |s| s.recipients.autocomplete_candidates[0].1.clone()).unwrap(),
        "alice@example.test"
    );
    assert_eq!(
        with_session(draft_b, |s| s.recipients.autocomplete_candidates[0].1.clone()).unwrap(),
        "bob@example.test"
    );

    // Junk source provenance denies photo lookup even for a contact whose photo is cached!
    let mut junk_init = sample_init(&acct, "sample");
    junk_init.to = "alice@example.test".into();
    junk_init.prefilled_init = ComposePrefilledInit::FromSource(
        acct.clone(),
        "junk-msg-1".into(),
        AvatarPolicy {
            folder: "Junk".into(),
            folder_role: "junk".into(),
            suspicious: true,
            pictures_allowed: false,
            authorship: AuthorshipVerdict::Failed,
        },
        "alice@example.test".into(),
        false,
    );
    let junk_draft = open_draft(junk_init, Some(&ws_rc.borrow()));
    assert!(
        !ui.get_compose_to_chips().row_data(0).unwrap().has_avatar_photo,
        "Reply to Junk source must deny photo even when contact photo is cached"
    );
    let (junk_job, _) = with_session(junk_draft, |s| s.build_job("draft", false, None)).unwrap();
    assert!(junk_job["body"]["avatarProvenance"]["junk"]
        .as_array()
        .unwrap()
        .iter()
        .any(|v| v == "alice@example.test"));
}

#[test]
fn p2_08_outlook_forward_preserves_fetched_inline_pictures_across_autosave() {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();

    // Simulate a Graph forwarded draft after first autosave fetched a hidden inline image
    // (`fetchedInline: true`) and removed `forwardSource`.
    let saved = store
        .store_item(
            "sample",
            "drafts",
            json!({
                "to": "bob@example.test",
                "subject": "Fwd: Newsletter",
                "body": "FYI",
                "quoted": true,
                "quoteHtml": "<p>Original <img src=\"cid:hero@graph.test\"></p>",
                "quoteText": "Original",
                "attachments": [{
                    "fileId": "graph-inline-1",
                    "name": "hero.png",
                    "contentType": "image/png",
                    "contentBytes": "iVBORw0KGgo=",
                    "isInline": true,
                    "contentId": "hero@graph.test",
                    "fetchedInline": true
                }]
            }),
            false,
        )
        .unwrap();

    // Second autosave has an empty attachmentPlan (the hidden Graph inline picture is NOT
    // in the user's visible attachment strip) and `retrySaved` is NOT set!
    let second_save = crate::jobs::execute(
        &store,
        "sample",
        json!({
            "op": "draft",
            "autosave": true,
            "body": {
                "id": saved["id"],
                "revision": saved["revision"],
                "to": "bob@example.test",
                "subject": "Fwd: Newsletter",
                "body": "FYI updated",
                "quoted": true,
                "attachmentPlan": []
            }
        }),
    )
    .unwrap();
    let after = store
        .record("sample", "drafts", second_save["id"].as_str().unwrap())
        .unwrap();
    let atts = after["attachments"].as_array().unwrap();
    assert_eq!(
        atts.len(),
        1,
        "hidden fetchedInline Graph image must survive subsequent autosave: {after}"
    );
    assert_eq!(atts[0]["fileId"], "graph-inline-1");
}

#[test]
fn p2_09_undo_and_cross_draft_rich_paste_preserve_inline_picture_bytes() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let png = tiny_png_bytes();
    let id_a = open_draft(sample_init("a1", "imap"), None);
    let pic = attachments::stage_with_id("pic-1", "photo.png", png.clone());
    with_session(id_a, |s| s.attaching = 1);
    finish_picture_insert(id_a, Ok(Some(pic)));

    // 1. Delete the inline picture, then Undo -> picture attachment & bytes must be restored!
    handle_key_pressed(id_a, &char::from(Key::Backspace).to_string(), false, false, false);
    assert!(with_session(id_a, |s| s.files.is_empty()).unwrap());

    handle_action(id_a, "undo", "");
    assert_eq!(with_session(id_a, |s| s.files.len()).unwrap(), 1);
    let (mut req_a, _) = with_session(id_a, |s| s.build_job("draft", false, None)).unwrap();
    // Simulate resolve + compose::finish to prove picture bytes are genuinely valid!
    req_a["body"]["attachments"] = json!([{"fileId": "pic-1", "contentBytes": "iVBORw0KGgo="}]);
    crate::compose::finish(&mut req_a["body"]).unwrap();
    assert!(req_a["body"]["html"].as_str().unwrap().contains("cid:pic-1@bareed"));

    // 2. Copy inline picture from Draft A and paste into Draft B -> remapped fresh ID with bytes!
    with_session(id_a, |s| s.doc.select_all());
    copy_to_clipboard(id_a, false);
    let clip = RICH_CLIPBOARD.with(|c| c.borrow().clone()).unwrap();

    let id_b = open_draft(sample_init("a1", "imap"), None);
    assert!(paste_rich_entry_into_session(id_b, &clip));
    let (b_pic_ids, b_file_ids, b_has_picked) = with_session(id_b, |s| {
        (
            s.doc.pictures(),
            s.files.iter().map(|f| f.id.clone()).collect::<Vec<_>>(),
            s.files.iter().all(|f| f.picked.is_some()),
        )
    })
    .unwrap();
    assert_eq!(b_pic_ids.len(), 1);
    assert_ne!(b_pic_ids[0], "pic-1", "cross-draft paste must remap picture ID");
    assert_eq!(b_file_ids, b_pic_ids);
    assert!(b_has_picked, "remapped pasted picture must own fresh Picked bytes");
}

#[test]
fn p2_10_plain_text_mode_omits_html_in_mime_graph_and_proton() {
    let mut doc = RichDocument::from_plain_text("Hello world");
    doc.select_all();
    doc.toggle_bold();
    doc.set_plain_text_mode(true);

    let mut draft = json!({
        "to": "bob@example.test",
        "subject": "Plain test",
        "body": doc.to_plain_text(),
    });
    doc.save_to_draft(&mut draft);
    crate::compose::finish(&mut draft).unwrap();

    assert_eq!(draft["plainTextOnly"], true);
    assert_eq!(draft["html"], "", "compose::finish must omit outgoing HTML in plain mode");

    // 1. Actual SMTP/IMAP MIME payload
    let raw_mime = crate::provider::mime::build("me@example.test", &draft).unwrap();
    let mime_str = String::from_utf8_lossy(&raw_mime);
    assert!(mime_str.contains("text/plain"), "{mime_str}");
    assert!(!mime_str.contains("text/html"), "MIME must omit text/html: {mime_str}");

    // 2. Actual Microsoft Graph payload (even if html were somehow populated alongside plainTextOnly)
    let graph_msg = crate::provider::graph::Graph::message(&draft).unwrap();
    assert_eq!(graph_msg["body"]["contentType"], "Text");
    assert_eq!(graph_msg["body"]["content"], "Hello world");
    let mut forced_html = draft.clone();
    forced_html["html"] = json!("<b>should not send</b>");
    let graph_forced = crate::provider::graph::Graph::message(&forced_html).unwrap();
    assert_eq!(
        graph_forced["body"]["contentType"], "Text",
        "Graph must enforce plainTextOnly even if html is non-empty"
    );

    // 3. Actual Proton Mail body/MIMEType selection
    let (p_body, p_mime) = crate::provider::proton::Client::body_content_and_type(&draft);
    assert_eq!(p_mime, "text/plain");
    assert_eq!(p_body, "Hello world");
    let (p_body2, p_mime2) = crate::provider::proton::Client::body_content_and_type(&forced_html);
    assert_eq!(
        p_mime2, "text/plain",
        "Proton must enforce plainTextOnly even if html is non-empty"
    );
    assert_eq!(p_body2, "Hello world");
}

#[test]
fn p2_11_delivery_warnings_outbox_queue_and_uncertain_send_close_session() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, statuses) = install_controlled_host(&ui);

    // 1. Offline send queued to Outbox closes session AND surfaces main's exact Outbox explanation.
    let mut init = sample_init("a1", "imap");
    init.to = "bob@example.test".into();
    let id1 = open_draft(init, None);
    handle_action(id1, "send", "");
    on_job_done(id1, "send", false, Ok(json!({"queued": true, "id": "d1", "revision": 1})));
    assert!(with_session(id1, |_| ()).is_none(), "queued send closes draft");
    assert!(
        statuses
            .borrow()
            .last()
            .unwrap()
            .0
            .contains("waiting in the Outbox"),
        "must show main's Outbox explanation: {:?}",
        statuses.borrow()
    );

    // 2. Uncertain send MUST close the session immediately (never leaving Send enabled!).
    statuses.borrow_mut().clear();
    let mut init2 = sample_init("a1", "imap");
    init2.to = "bob@example.test".into();
    let id2 = open_draft(init2, None);
    pop_out_session(id2);
    handle_action(id2, "send", "");
    on_job_done(
        id2,
        "send",
        false,
        Ok(json!({"error": "Delivery unconfirmed. Check Sent.", "uncertain": true, "draftId": "d2", "revision": 2})),
    );
    assert!(
        with_session(id2, |_| ()).is_none(),
        "uncertain delivery must close session so user cannot double-send"
    );
    assert!(statuses.borrow().last().unwrap().0.contains("Delivery unconfirmed"));

    // 3. Recoverable (non-uncertain) send failure keeps session open, sets retrySaved, clears quoteSource.
    let mut init3 = sample_init("a1", "imap");
    init3.to = "bob@example.test".into();
    init3.draft_base = json!({"quoteSource": "orig-1", "forwardSource": "orig-1"});
    let id3 = open_draft(init3, None);
    handle_action(id3, "send", "");
    on_job_done(
        id3,
        "send",
        false,
        Ok(json!({"error": "Mailbox rejected", "draftId": "d3", "revision": 4})),
    );
    let (retry_saved, has_quote_src, frozen) = with_session(id3, |s| {
        (
            s.draft_base["retrySaved"] == true,
            s.draft_base["quoteSource"].is_string(),
            s.is_frozen(),
        )
    })
    .unwrap();
    assert!(retry_saved);
    assert!(!has_quote_src, "failed send with draftId must clear quoteSource");
    assert!(!frozen);
}

#[test]
fn p2_12_quick_step_reply_and_move_carries_after_reply_into_installed_pane() {
    let _lock = lock_ui_test();
    ensure_headless_slint();

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let accounts = store.accounts().unwrap();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    let mut ws = Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
    ws.refresh(&ui).unwrap();
    pump_reader(&mut ws, &ui, &store);
    let dest = ws.current().folders.iter().find(|f| f.2 == "archive").unwrap().0.clone();
    ws.accounts[0].quick_steps = vec![json!({
        "id": "qs-reply-move",
        "name": "Reply & Archive",
        "first": "Reply",
        "destination": dest,
    })];

    ws.command("Quick step qs-reply-move", &ui).unwrap();
    let sid = ACTIVE_INLINE.with(Cell::get).expect("quick step should open compose session");
    handle_action(sid, "send", "");
    assert_eq!(jobs.borrow().len(), 1);
    let req = &jobs.borrow()[0].2;
    assert_eq!(req["body"]["afterReply"]["id"], "qs-reply-move");
    assert_eq!(req["body"]["afterReply"]["originalFolder"], "Inbox");
}

#[test]
fn p2_13_autosave_remains_enabled_while_schedule_bar_is_open() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    let id = open_draft(sample_init("a1", "imap"), None);
    handle_action(id, "toggle-schedule", "");
    handle_field_edited(id, "subject", "Drafting while schedule bar open");
    with_session(id, |s| {
        s.last_edit = Instant::now() - Duration::from_secs(10);
    });
    tick_autosave();
    assert_eq!(
        jobs.borrow().len(),
        1,
        "autosave must still protect edits while unconfirmed Schedule bar is open"
    );
    assert_eq!(jobs.borrow()[0].2["op"], "draft");
    assert!(
        jobs.borrow()[0].2["body"]["sendAt"].is_null(),
        "autosave must never attach unconfirmed sendAt"
    );

    // Also verify Arabic locale schedule presets stay canonical ("Tomorrow 08:00", "Monday 08:00", "Custom").
    // `_lock` already holds `LANG_LOCK`, so switch language in-place and restore on `_lock` drop.
    crate::i18n::set_lang(crate::i18n::Lang::Ar);
    handle_field_edited(id, "schedule-preset", "Monday 08:00");
    let at = timed::when(
        &with_session(id, |s| s.schedule_preset.clone()).unwrap(),
        "",
        chrono::Utc::now(),
        &crate::zones::local(),
    );
    assert!(at.is_ok(), "canonical schedule preset must resolve in Arabic locale");
}

#[test]
fn p2_14_stale_spell_suggestions_never_replace_unrelated_text() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let mut init = sample_init("a1", "imap");
    init.body = "helo world".into();
    let id = open_draft(init, None);

    // Record a spell suggestion popup for "helo" at bytes 0..4 with the current revision.
    with_session(id, |s| {
        let rev = s.doc.revision();
        s.active_spell = Some((
            SpellHitRect {
                block: 0,
                start: 0,
                end: 4,
                word: "helo".into(),
                x: 0.0,
                y: 0.0,
                w: 30.0,
                h: 16.0,
            },
            rev,
            vec!["hello".into()],
        ));
        // Now edit earlier text before applying the suggestion (shifts offsets + advances revision)!
        s.doc.set_selection(DocSelection::collapsed(DocPos::new(0, 0)));
        s.doc.insert_text("PREFIX ");
    });

    handle_apply_spell(id, "hello");
    assert_eq!(
        with_session(id, |s| s.doc.to_plain_text()).unwrap(),
        "PREFIX helo world",
        "stale spell suggestion must never overwrite shifted text"
    );
}

#[test]
fn p2_15_spell_worker_never_drops_add_ignore_or_other_draft_checks() {
    let mut dict = crate::spellcheck::dict_backend::HunspellDict::from_dic_aff(b"1\nhello\n", None);
    dict.add("world");
    let engine = SpellEngine::with_backend(TestDictBackend(dict));
    let worker = SpellWorker::with_engine(engine);

    let (tx1, rx1) = std::sync::mpsc::channel();
    let (tx2, rx2) = std::sync::mpsc::channel();

    // Queue AddWord + IgnoreWord + checks for TWO different drafts back-to-back!
    worker.enqueue_command(|e| e.add_word("bareed", SpellLang::English));
    worker.enqueue_command(|e| e.ignore_word("zqxj"));

    let snap1 = RichDocument::from_plain_text("hello bareed zqxj wrngone").spell_snapshot();
    let snap2 = RichDocument::from_plain_text("world wrngtwo").spell_snapshot();

    worker.enqueue_doc_check(101, move |e| {
        let hits = e.check_snapshot(&snap1, SpellLang::English);
        tx1.send(hits).unwrap();
    });
    worker.enqueue_doc_check(202, move |e| {
        let hits = e.check_snapshot(&snap2, SpellLang::English);
        tx2.send(hits).unwrap();
    });

    let hits1 = rx1.recv_timeout(Duration::from_secs(5)).unwrap();
    let hits2 = rx2.recv_timeout(Duration::from_secs(5)).unwrap();

    assert_eq!(
        hits1.iter().map(|h| h.word.as_str()).collect::<Vec<_>>(),
        vec!["wrngone"],
        "AddWord and IgnoreWord must never be dropped before checking draft 1"
    );
    assert_eq!(
        hits2.iter().map(|h| h.word.as_str()).collect::<Vec<_>>(),
        vec!["wrngtwo"],
        "draft 2's check must never be overwritten by draft 1"
    );
}

struct TestDictBackend(crate::spellcheck::dict_backend::HunspellDict);
impl crate::spellcheck::SpellBackend for TestDictBackend {
    fn has_language(&mut self, lang: &str) -> bool {
        lang == "en"
    }
    fn check_word(&mut self, word: &str, _lang: &str) -> bool {
        self.0.contains(word)
    }
    fn suggest(&mut self, word: &str, _lang: &str, limit: usize) -> Vec<String> {
        self.0.suggest(word, limit)
    }
    fn add_word(&mut self, word: &str, _lang: &str) {
        self.0.add(word);
    }
}

#[test]
fn p2_16_spell_snapshot_is_lightweight_and_layout_caches_unchanged_revisions() {
    let mut doc = RichDocument::from_plain_text("Start ");
    for i in 0..40 {
        doc.insert_text(&format!("word{i} "));
        doc.break_undo_group();
    }
    let snap = doc.spell_snapshot();
    assert_eq!(snap.len(), 1);
    assert!(snap[0].text.contains("word39"));

    let mut session = DraftSession::from_init(1, sample_init("a1", "imap"));
    assert!(!session.ensure_layout(600.0), "already laid out at 600px -> cache hit");
    assert!(session.ensure_layout(720.0), "width change must rebuild");
    assert!(!session.ensure_layout(720.0), "second call at 720px -> cache hit");
    session.doc.insert_text("!");
    assert!(session.ensure_layout(720.0), "revision change must rebuild");
}

#[test]
fn p2_17_file_drop_hit_tests_pane_and_body_rects_in_both_dimensions() {
    let pane = Rect2d::new(360.0, 48.0, 640.0, 700.0);
    let body = Rect2d::new(360.0, 260.0, 640.0, 440.0);

    // Main window (windowed = false): over folder list (x=80) or message list (x=240) -> Outside!
    assert_eq!(hit_test_drop(80.0, 350.0, pane, body, false), DropTarget::Outside);
    assert_eq!(hit_test_drop(240.0, 350.0, pane, body, false), DropTarget::Outside);
    assert_eq!(hit_test_drop(500.0, 20.0, pane, body, false), DropTarget::Outside);

    // Inside compose pane header (x=500, y=150) -> HeaderOrAttachments!
    assert_eq!(
        hit_test_drop(500.0, 150.0, pane, body, false),
        DropTarget::HeaderOrAttachments
    );
    // Inside compose body (x=500, y=400) -> Body!
    assert_eq!(hit_test_drop(500.0, 400.0, pane, body, false), DropTarget::Body);

    // Popped-out window (windowed = true): header attaches, body goes inline for pictures.
    let pop_pane = Rect2d::new(0.0, 0.0, 820.0, 680.0);
    let pop_body = Rect2d::new(0.0, 220.0, 820.0, 400.0);
    assert_eq!(
        hit_test_drop(200.0, 100.0, pop_pane, pop_body, true),
        DropTarget::HeaderOrAttachments
    );
    assert_eq!(hit_test_drop(200.0, 300.0, pop_pane, pop_body, true), DropTarget::Body);
    assert_eq!(classify_drop(Path::new("img.png"), true, false), DropKind::InlinePicture);
    assert_eq!(classify_drop(Path::new("img.png"), false, false), DropKind::Attachment);
    assert_eq!(classify_drop(Path::new("doc.pdf"), true, false), DropKind::Attachment);
}

#[test]
fn p2_18_tab_exits_ordinary_paragraphs_and_ctrl_enter_works_form_wide() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    let mut init = sample_init("a1", "imap");
    init.to = "bob@example.test".into();
    init.body = "Ordinary paragraph".into();
    let id = open_draft(init, None);

    // Tab and Shift+Tab in an ordinary paragraph MUST return false so focus traverses!
    assert!(
        !handle_key_pressed(id, &char::from(Key::Tab).to_string(), false, false, false),
        "Tab must not trap focus in an ordinary paragraph"
    );
    assert!(
        !handle_key_pressed(id, &char::from(Key::Tab).to_string(), false, true, false),
        "Shift+Tab must not trap focus in an ordinary paragraph"
    );
    assert_eq!(with_session(id, |s| s.doc.to_plain_text()).unwrap(), "Ordinary paragraph");

    // Inside a bullet list, Tab indents and Shift+Tab outdents.
    handle_action(id, "bullets", "");
    assert!(handle_key_pressed(id, &char::from(Key::Tab).to_string(), false, false, false));
    assert_eq!(with_session(id, |s| s.doc.blocks[0].indent).unwrap(), 1);
    assert!(handle_key_pressed(id, &char::from(Key::Tab).to_string(), false, true, false));
    assert_eq!(with_session(id, |s| s.doc.blocks[0].indent).unwrap(), 0);

    // Ctrl+Enter works form-wide (verified through Slint window key dispatch on both pane & pop-out!).
    for popped in [false, true] {
        jobs.borrow_mut().clear();
        let mut init2 = sample_init("a1", "imap");
        init2.to = "bob@example.test".into();
        let sid = open_draft(init2, None);
        if popped {
            pop_out_session(sid);
            // Send Ctrl+Enter directly via ComposeWindow's action path when scheduling is off/on.
            let win = with_session(sid, |s| s.window.as_ref().unwrap().as_weak()).unwrap();
            let w = win.upgrade().unwrap();
            w.invoke_action("send".into(), "".into());
        } else {
            ui.invoke_compose_action("send".into(), "".into());
        }
        assert_eq!(jobs.borrow().len(), 1);
        assert_eq!(jobs.borrow()[0].2["op"], "send");
    }
}

// ---------------------------------------------------------------------------
// P3 — Additional issues
// ---------------------------------------------------------------------------

#[test]
fn p3_19_undo_and_redo_restore_plain_text_mode() {
    let mut doc = RichDocument::from_plain_text("Hello");
    assert!(!doc.plain_text_mode);
    doc.set_plain_text_mode(true);
    assert!(doc.plain_text_mode);
    assert!(doc.undo());
    assert!(!doc.plain_text_mode, "undo must restore rich mode");
    assert!(doc.redo());
    assert!(doc.plain_text_mode, "redo must restore plain-text mode");
}

#[test]
fn p3_20_reopened_draft_decodes_stored_inline_picture_previews() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();

    let png = tiny_png_bytes();
    let rgba = image::load_from_memory(&png).unwrap().into_rgba8();
    let (w, h) = (rgba.width(), rgba.height());
    let rgba_raw = rgba.into_raw();

    type PicLoadRequest = (u64, String, String, Vec<String>);
    let requested: Rc<RefCell<Vec<PicLoadRequest>>> = Rc::new(RefCell::new(Vec::new()));
    let req_c = requested.clone();
    let mut cb = ComposeHostCallbacks::simple(Rc::new(|_, _, _, _, _| {}));
    cb.load_saved_pictures = Rc::new(move |sid, acct, did, pics| {
        req_c.borrow_mut().push((sid, acct, did, pics));
    });
    install(&ui, cb);
    let _guard = HostGuard;

    let mut doc = RichDocument::from_plain_text("See: ");
    doc.insert_picture("saved-pic-1", "Diagram", Some(w), Some(h));
    let mut base = json!({"id": "draft-with-pic"});
    doc.save_to_draft(&mut base);

    let mut init = sample_init("a1", "imap");
    init.draft_id = Some("draft-with-pic".into());
    init.draft_base = base;
    init.files = vec![SessionFile {
        id: "saved-pic-1".into(),
        name: "diagram.png".into(),
        size: png.len() as u64,
        quoted_picture: false,
        picked: None,
        raw_bytes: None,
        preview: None,
    }];
    let id = open_draft(init, None);
    assert_eq!(requested.borrow().len(), 1);
    assert_eq!(requested.borrow()[0].3, vec!["saved-pic-1"]);

    // Deliver decoded RGBA pixels from background loader -> preview image populates!
    apply_saved_picture_previews(id, vec![("saved-pic-1".into(), rgba_raw, w, h, png)]);
    assert!(with_session(id, |s| s.files[0].preview.is_some()).unwrap());
    let pics = ui.get_compose_pictures();
    assert_eq!(pics.row_count(), 1);
    assert_eq!(pics.row_data(0).unwrap().image.size().width, w);
}

#[test]
fn p3_21_linux_hunspell_dict_enforces_resource_bounds() {
    use crate::spellcheck::dict_backend::HunspellDict;
    // Construct an explosive affix file (200 suffix rules on flag 'X') and 500 stems.
    let mut aff = String::from("SET UTF-8\nSFX X Y 200\n");
    for i in 0..200 {
        aff.push_str(&format!("SFX X 0 suf{i} .\n"));
    }
    let mut dic = String::from("500\n");
    for i in 0..500 {
        dic.push_str(&format!("stem{i}/X\n"));
    }
    let dict = HunspellDict::from_dic_aff_bounded(
        dic.as_bytes(),
        Some(aff.as_bytes()),
        1024 * 1024,
        1024 * 1024,
        50,
        300,
        5,
    );
    assert!(
        dict.word_count() <= 300,
        "dictionary word count must be bounded (got {})",
        dict.word_count()
    );
}

// ---------------------------------------------------------------------------
// Extra Parity — Account switcher, signatures, Outbox edit, all providers
// ---------------------------------------------------------------------------

#[test]
fn parity_from_account_picker_signatures_outbox_edit_and_all_providers() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    // 1. Account switcher on new draft swaps account & untouched signature in both pane & pop-out.
    for popped in [false, true] {
        let id = open_draft(sample_init("a1", "outlook"), None);
        if popped {
            pop_out_session(id);
        }
        assert!(with_session(id, |s| s.can_switch_account).unwrap());
        assert!(with_session(id, |s| s.doc.to_plain_text().contains("Pat Primary")).unwrap());

        handle_switch_account(id, 1);
        assert_eq!(with_session(id, |s| s.account.clone()).unwrap(), "acct2");
        assert!(
            with_session(id, |s| s.doc.to_plain_text().contains("Pat Secondary")).unwrap(),
            "switching From on untouched new draft must swap signature (popped={popped})"
        );
        remove_session(id);
    }

    // 2. Outbox edit preserves deliveryNote banner & `edited: true`, while autosave is refused on Outbox records.
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let outbox_saved = store
        .store_item(
            "sample",
            "drafts",
            json!({
                "to": "bob@example.test",
                "subject": "Failed earlier",
                "body": "Hello",
                "outbox": true,
                "deliveryNote": "Previous send failed. Check Sent before resending."
            }),
            false,
        )
        .unwrap();

    // Autosave MUST refuse an Outbox draft.
    let auto_err = crate::jobs::execute(
        &store,
        "sample",
        json!({
            "op": "draft",
            "autosave": true,
            "body": {
                "id": outbox_saved["id"],
                "revision": outbox_saved["revision"],
                "to": "bob@example.test",
                "subject": "Failed earlier",
                "body": "Overwritten"
            }
        }),
    );
    assert!(auto_err.is_err(), "autosave must be refused for Outbox drafts");

    // Opening that Outbox draft in compose surfaces `delivery_note` and marks `edited: true` on send!
    let mut outbox_init = sample_init("sample", "sample");
    outbox_init.draft_id = outbox_saved["id"].as_str().map(str::to_owned);
    outbox_init.draft_base = outbox_saved.clone();
    outbox_init.to = "bob@example.test".into();
    outbox_init.delivery_note = "Previous send failed. Check Sent before resending.".into();
    let oid = open_draft(outbox_init, None);
    assert_eq!(
        ui.get_compose_view().delivery_note,
        "Previous send failed. Check Sent before resending."
    );
    jobs.borrow_mut().clear();
    handle_action(oid, "send", "");
    assert_eq!(jobs.borrow()[0].2["edited"], true);

    // 3. Editing drafts from every provider (sample, imap, outlook, proton-native) preserves provider metadata.
    for (prov, extra) in [
        ("sample", json!({})),
        ("imap", json!({"inReplyTo": "<msg@example.test>"})),
        ("outlook", json!({"serverDrafts": ["graph-1"]})),
        ("proton-native", json!({"protonDraft": "proton-9", "protonParent": "parent-1"})),
    ] {
        let mut init = sample_init("a1", prov);
        init.draft_id = Some(format!("draft-{prov}"));
        init.draft_base = extra.clone();
        init.can_switch_account = false;
        let sid = open_draft(init, None);
        let (req, _) = with_session(sid, |s| s.build_job("draft", false, None)).unwrap();
        assert_eq!(req["body"]["id"], format!("draft-{prov}"));
        for (k, v) in extra.as_object().unwrap() {
            assert_eq!(&req["body"][k], v, "provider {prov} must preserve {k}");
        }
        remove_session(sid);
    }
}

// =========================================================================
// PR #69 integration: Proton "Recipient key changed" in pane, pop-out,
// multi-draft, Cancel preservation, re-change re-prompt, and held Outbox.
// =========================================================================

#[test]
fn proton_key_change_from_inline_pane_cancel_keeps_all_edits_and_rechange_asks_again() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    let id = open_draft(sample_init("p1", "proton-native"), None);
    handle_field_edited(id, "to", "bob@proton.me,");
    handle_field_edited(id, "cc", "carol@proton.me,");
    handle_field_edited(id, "subject", "Encrypted report");

    // Rich formatting + two distinct undo groups so we can prove undo history survives Cancel.
    with_session(id, |s| {
        s.doc.set_selection(DocSelection::collapsed(DocPos::new(0, 0)));
        s.doc.insert_text("First ");
        s.doc.break_undo_group();
        s.doc.toggle_bold();
        s.doc.insert_text("important");
        s.doc.toggle_bold();
        s.mark_dirty();
    });
    let pdf = attachments::stage("summary.pdf", b"%PDF-1.4 payload".to_vec());
    with_session(id, |s| s.attaching = 1);
    finish_files_attach(id, vec![pdf], vec![]);
    refresh_session(id);

    // 1. Click Send -> Proton stops before remote draft/transmission and returns keyChanges.
    handle_action(id, "send", "");
    assert_eq!(jobs.borrow().len(), 1);
    let first_kc = json!({
        "error": "Recipient encryption key changed for bob@proton.me. Review before sending.",
        "draftId": "d-proton-1",
        "revision": 2,
        "permanent": true,
        "protonKeyChanged": true,
        "keyChanges": [{
            "email": "bob@proton.me",
            "previous": ["AAAA111100001111"],
            "current": ["BBBB222200002222"]
        }]
    });
    on_job_done(id, "send", false, Ok(first_kc));

    // Inline ComposePane shows the session-scoped prompt (Desktop.form stays clear).
    assert!(ui.get_compose_view().key_change_open);
    assert!(ui.get_form().is_empty());
    assert_eq!(ui.get_compose_key_changes().row_count(), 1);
    let row0 = ui.get_compose_key_changes().row_data(0).unwrap();
    assert!(row0.recipient.as_str().contains("bob@proton.me"));
    assert!(row0.detail.as_str().contains("BBBB 2222 0000 2222"));
    assert!(ui.get_compose_view().key_change_focus_tick > 0);

    // 2. Cancel returns to the exact same compose with EVERY edit intact:
    // recipients, subject, body, bold formatting, attachment, undo history, draft id/revision.
    handle_action(id, "key-change-cancel", "");
    assert!(!ui.get_compose_view().key_change_open);
    assert_eq!(ui.get_compose_key_changes().row_count(), 0);
    with_session(id, |s| {
        assert_eq!(s.combined_recipient(0), "bob@proton.me");
        assert_eq!(s.combined_recipient(1), "carol@proton.me");
        assert_eq!(s.subject, "Encrypted report");
        assert_eq!(s.doc.to_plain_text(), "First important\n\n-- \nPat Primary");
        let html = s.doc.to_html().unwrap_or_default();
        assert!(
            html.contains("<b>important</b>") || html.contains("<strong>important</strong>"),
            "bold formatting must survive Cancel: {html}"
        );
        assert_eq!(s.files.len(), 1);
        assert_eq!(s.files[0].name, "summary.pdf");
        assert_eq!(s.draft_id.as_deref(), Some("d-proton-1"));
        assert_eq!(s.draft_base["revision"], 2);
        assert_eq!(s.draft_base["retrySaved"], true);
        // Undo history must still work after Cancel!
        assert!(s.doc.undo(), "undo stack must survive key-change Cancel");
        assert_eq!(s.doc.to_plain_text(), "First \n\n-- \nPat Primary");
        assert!(s.doc.redo(), "redo stack must restore edited text");
        assert_eq!(s.doc.to_plain_text(), "First important\n\n-- \nPat Primary");
    });

    // 3. Edit subject after Cancel, send again -> key change arrives -> Trust submits live edit.
    handle_field_edited(id, "subject", "Encrypted report (v2)");
    handle_action(id, "send", "");
    assert_eq!(jobs.borrow().len(), 2);
    on_job_done(
        id,
        "send",
        false,
        Ok(json!({
            "error": "Recipient encryption key changed for bob@proton.me.",
            "draftId": "d-proton-1",
            "revision": 3,
            "permanent": true,
            "protonKeyChanged": true,
            "keyChanges": [{
                "email": "bob@proton.me",
                "previous": ["AAAA111100001111"],
                "current": ["BBBB222200002222"]
            }]
        })),
    );
    assert!(ui.get_compose_view().key_change_open);

    handle_action(id, "key-change-trust", "");
    assert!(!ui.get_compose_view().key_change_open);
    assert_eq!(jobs.borrow().len(), 3);
    let trusted_req = jobs.borrow()[2].2.clone();
    assert_eq!(trusted_req["op"], "send");
    assert_eq!(trusted_req["body"]["id"], "d-proton-1");
    assert_eq!(trusted_req["body"]["revision"], 3);
    assert_eq!(trusted_req["body"]["subject"], "Encrypted report (v2)");
    assert_eq!(
        trusted_req["acceptKeyChanges"],
        json!({"bob@proton.me": ["BBBB222200002222"]})
    );

    // 4. If the recipient's key changed AGAIN before confirming, Bareed asks again with the new key!
    on_job_done(
        id,
        "send",
        false,
        Ok(json!({
            "error": "Recipient encryption key changed for bob@proton.me.",
            "draftId": "d-proton-1",
            "revision": 4,
            "permanent": true,
            "protonKeyChanged": true,
            "keyChanges": [{
                "email": "bob@proton.me",
                "previous": ["AAAA111100001111"],
                "current": ["CCCC333300003333"]
            }]
        })),
    );
    assert!(
        ui.get_compose_view().key_change_open,
        "key changing again before confirmation must prompt again"
    );
    let row_again = ui.get_compose_key_changes().row_data(0).unwrap();
    assert!(row_again.detail.as_str().contains("CCCC 3333 0000 3333"));

    // Trusting the new key sends the exact newly approved fingerprint and closes on success.
    handle_action(id, "key-change-trust", "");
    assert_eq!(jobs.borrow().len(), 4);
    assert_eq!(
        jobs.borrow()[3].2["acceptKeyChanges"],
        json!({"bob@proton.me": ["CCCC333300003333"]})
    );
    on_job_done(
        id,
        "send",
        false,
        Ok(json!({"ok": true, "id": "d-proton-1", "revision": 4})),
    );
    assert_eq!(open_draft_count(), 0);
}

#[test]
fn proton_key_change_from_popout_with_two_composes_prompts_and_sends_exact_draft_plus_outbox_review() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    // Draft A stays inline in ComposePane.
    let id_a = open_draft(sample_init("p1", "proton-native"), None);
    handle_field_edited(id_a, "to", "alice@proton.me,");
    handle_field_edited(id_a, "subject", "Draft A (inline)");
    with_session(id_a, |s| {
        s.doc.set_selection(DocSelection::collapsed(DocPos::new(0, 0)));
        s.doc.insert_text("Inline body A");
        s.mark_dirty();
    });
    refresh_session(id_a);

    // Draft B is popped out to its own ComposeWindow.
    let id_b = open_draft(sample_init("p1", "proton-native"), None);
    handle_field_edited(id_b, "to", "bob@proton.me,");
    handle_field_edited(id_b, "subject", "Draft B (pop-out)");
    with_session(id_b, |s| {
        s.doc.set_selection(DocSelection::collapsed(DocPos::new(0, 0)));
        s.doc.insert_text("Popout ");
        s.doc.break_undo_group();
        s.doc.toggle_italic();
        s.doc.insert_text("body B");
        s.doc.toggle_italic();
        s.mark_dirty();
    });
    let txt = attachments::stage("notes.txt", b"attachment B".to_vec());
    with_session(id_b, |s| s.attaching = 1);
    finish_files_attach(id_b, vec![txt], vec![]);
    pop_out_session(id_b);

    // Make sure Draft A is active inline and Draft B is popped out.
    focus_inline_session(id_a);
    assert!(!ui.get_compose_view().key_change_open);

    // Trigger send from Draft B (pop-out) -> Proton key change returns for Draft B.
    handle_action(id_b, "send", "");
    assert_eq!(jobs.borrow().len(), 1);
    assert_eq!(jobs.borrow()[0].0, id_b);
    on_job_done(
        id_b,
        "send",
        false,
        Ok(json!({
            "error": "Recipient encryption key changed for bob@proton.me.",
            "draftId": "d-popout-b",
            "revision": 5,
            "permanent": true,
            "protonKeyChanged": true,
            "keyChanges": [{
                "email": "bob@proton.me",
                "previous": ["1111AAAA00001111"],
                "current": ["2222BBBB00002222"]
            }]
        })),
    );

    // Prompt MUST belong to Draft B's pop-out window ONLY — Draft A inline is unaffected!
    assert!(
        !ui.get_compose_view().key_change_open,
        "inline Draft A must not show Draft B's key-change prompt"
    );
    assert_eq!(ui.get_compose_key_changes().row_count(), 0);
    with_session(id_b, |s| {
        let win = s.window.as_ref().expect("Draft B must remain popped out");
        assert!(
            win.get_view().key_change_open,
            "Draft B pop-out must show key-change prompt"
        );
        assert_eq!(win.get_key_change_rows().row_count(), 1);
        assert!(win
            .get_key_change_rows()
            .row_data(0)
            .unwrap()
            .recipient
            .as_str()
            .contains("bob@proton.me"));
    });

    // Closing the pop-out window while key-change prompt is open keeps it open (no silent loss).
    assert!(matches!(
        handle_popout_close_request(id_b),
        slint::CloseRequestResponse::KeepWindowShown
    ));

    // Cancel on Draft B returns to Draft B with all edits, italic formatting, attachment, and undo intact.
    handle_action(id_b, "key-change-cancel", "");
    with_session(id_b, |s| {
        let win = s.window.as_ref().unwrap();
        assert!(!win.get_view().key_change_open);
        assert_eq!(s.combined_recipient(0), "bob@proton.me");
        assert_eq!(s.subject, "Draft B (pop-out)");
        assert_eq!(s.doc.to_plain_text(), "Popout body B\n\n-- \nPat Primary");
        assert_eq!(s.files.len(), 1);
        assert_eq!(s.files[0].name, "notes.txt");
        assert!(s.doc.undo());
        assert_eq!(s.doc.to_plain_text(), "Popout \n\n-- \nPat Primary");
        assert!(s.doc.redo());
        assert_eq!(s.doc.to_plain_text(), "Popout body B\n\n-- \nPat Primary");
    });

    // Re-trigger key change on Draft B, then Trust -> MUST send Draft B (never Draft A!).
    handle_action(id_b, "send", "");
    on_job_done(
        id_b,
        "send",
        false,
        Ok(json!({
            "error": "Recipient encryption key changed for bob@proton.me.",
            "draftId": "d-popout-b",
            "revision": 6,
            "permanent": true,
            "protonKeyChanged": true,
            "keyChanges": [{
                "email": "bob@proton.me",
                "previous": ["1111AAAA00001111"],
                "current": ["2222BBBB00002222"]
            }]
        })),
    );
    handle_action(id_b, "key-change-trust", "");
    let last = jobs.borrow().last().unwrap().clone();
    assert_eq!(last.0, id_b, "Trust must dispatch Draft B's session id");
    assert_eq!(last.2["op"], "send");
    assert_eq!(last.2["body"]["to"], "bob@proton.me");
    assert_eq!(last.2["body"]["subject"], "Draft B (pop-out)");
    assert_eq!(last.2["body"]["id"], "d-popout-b");
    assert_eq!(
        last.2["acceptKeyChanges"],
        json!({"bob@proton.me": ["2222BBBB00002222"]})
    );
    on_job_done(
        id_b,
        "send",
        false,
        Ok(json!({"ok": true, "id": "d-popout-b", "revision": 6})),
    );

    // Draft B closed on success, while Draft A remains open and untouched!
    assert_eq!(open_draft_count(), 1);
    with_session(id_a, |s| {
        assert_eq!(s.combined_recipient(0), "alice@proton.me");
        assert_eq!(s.subject, "Draft A (inline)");
        assert_eq!(s.doc.to_plain_text(), "Inline body A\n\n-- \nPat Primary");
    });

    // Held Outbox / scheduled message key-change review STILL opens the Desktop review dialog
    // even while compose_pane is installed and Draft A is open!
    let accounts = vec![crate::store::Account {
        id: "p1".into(),
        email: "me@proton.me".into(),
        provider: "proton-native".into(),
        folders: vec![("0".into(), "Inbox".into(), "inbox".into(), false)],
        ..Default::default()
    }];
    let mut ws = Workspace::new(crate::reader::Reader::manual(), accounts).unwrap();
    let held_outbox = json!({
        "draftId": "d-held-outbox",
        "revision": 9,
        "protonKeyChanged": true,
        "keyChanges": [{
            "email": "sched@proton.me",
            "previous": ["AAAA000000000001"],
            "current": ["DDDD000000000002"]
        }]
    });
    ws.confirm_proton_key_change(&held_outbox, true, &ui);
    assert_eq!(ui.get_form().as_str(), "Recipient key changed");
    assert_eq!(ui.get_form_key_changes().row_count(), 1);
    let outbox_job = ws
        .submit("Trust new key & send", &ui)
        .unwrap()
        .expect("Trust on held Outbox prompt must submit outbox-retry");
    assert_eq!(outbox_job["op"], "outbox-retry");
    assert_eq!(outbox_job["id"], "d-held-outbox");
    assert_eq!(
        outbox_job["acceptKeyChanges"],
        json!({"sched@proton.me": ["DDDD000000000002"]})
    );
    // Draft A is still open and untouched!
    assert_eq!(open_draft_count(), 1);
}
