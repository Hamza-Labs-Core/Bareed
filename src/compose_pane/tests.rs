//! Comprehensive integration & unit tests for the installed compose host
//! (`ComposePane` inline inside `Desktop` AND popped-out `ComposeWindow`),
//! covering all P1/P2/P3 review findings and main-compose parity capabilities.

mod authoring;
mod drop_downs;
mod empty_clicks;
mod keys_beside_the_list;
mod leaving;
mod mail_merge;
mod microsoft;
mod quick_parts;
mod recipients;
mod session_end;
mod signing;
mod unsaved_question;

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
                shared: vec![],
                alias_names: Default::default(),
                work: false,
                senders: vec![],
                id: account.into(),
                email: format!("{account}@example.test"),
                label: format!("{account}@example.test"),
                provider: provider.into(),
                signature: Signature {
                    text: "Pat Primary".into(),
                    ..Default::default()
                },
            },
            ComposeAccountChoice {
                shared: vec![],
                alias_names: Default::default(),
                work: false,
                senders: vec![],
                id: "acct2".into(),
                email: "second@example.test".into(),
                label: "second@example.test".into(),
                provider: "imap".into(),
                signature: Signature {
                    text: "Pat Secondary".into(),
                    ..Default::default()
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
        restored_schedule: None,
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
fn recipient_chip_navigation_in_wrapping_fields() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::{PointerEventButton, WindowEvent};

    let _lock = lock_ui_test();
    ensure_headless_slint();
    for rtl in [false, true] {
        let ui = Desktop::new().unwrap();
        ui.set_rtl(rtl);
        let (_guard, _, _) = install_controlled_host(&ui);
        let mut init = sample_init("a1", "imap");
        let addresses = "first@example.com, second@example.com, third@example.com";
        init.to = addresses.into();
        init.cc = addresses.into();
        init.bcc = addresses.into();
        let id = open_draft(init, None);
        pop_out_session(id);
        let win = draft_window(id);
        win.window().set_size(slint::PhysicalSize::new(640, 800));
        win.show().unwrap();
        for (fi, label) in ["To", "Cc", "Bcc"].iter().enumerate() {
            // The fields take the height of their rows of addresses.
            for _ in 0..3 {
                slint::platform::update_timers_and_animations();
            }
            let found: Vec<_> = ElementHandle::find_by_accessible_label(&win, label)
                .map(|e| (e.absolute_position(), e.size(), e))
                .collect();
            let field = &found
                .iter()
                .find(|(_, size, _)| size.width > 70.0)
                .unwrap_or_else(|| panic!("editable field {label}: {:?}", found.iter().map(|f| (f.0, f.1)).collect::<Vec<_>>()))
                .2;
            let p = field.absolute_position();
            if fi == 0 {
                let first_y = ElementHandle::find_by_accessible_label(&win, "Remove first@example.com")
                    .map(|e| e.absolute_position().y)
                    .fold(f32::INFINITY, f32::min);
                assert!(p.y >= first_y + 24.0, "input should wrap after chips: {p:?}, {first_y}");
            }
            let position = slint::LogicalPosition::new(p.x + 5.0, p.y + 10.0);
            let button = PointerEventButton::Left;
            win.window().dispatch_event(WindowEvent::PointerPressed { position, button });
            win.window().dispatch_event(WindowEvent::PointerReleased { position, button });
            let (prev, next) = if rtl {
                (Key::RightArrow, Key::LeftArrow)
            } else {
                (Key::LeftArrow, Key::RightArrow)
            };
            for key in [Key::Backspace, prev, next, prev, Key::Delete] {
                win.window().dispatch_event(WindowEvent::KeyPressed { text: key.into() });
                win.window().dispatch_event(WindowEvent::KeyReleased { text: key.into() });
            }
            let remaining = with_session(id, |s| s.committed_recipients[fi].clone()).unwrap();
            assert_eq!(remaining, ["first@example.com", "third@example.com"], "{label}");
        }
    }
}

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
    assert!(crate::app_idle_for_setup(true, false, false, CloseSafety::Safe));
    assert!(!crate::app_idle_for_setup(true, false, false, CloseSafety::UnsavedDrafts));
    assert!(!crate::app_idle_for_setup(true, false, false, CloseSafety::ActiveWork));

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
        check_close_safety(None)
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
    assert_eq!(with_session(id, |s| s.doc.blocks()[0].indent).unwrap(), 1);
    assert!(handle_key_pressed(id, &char::from(Key::Tab).to_string(), false, true, false));
    assert_eq!(with_session(id, |s| s.doc.blocks()[0].indent).unwrap(), 0);

    // N19: Ctrl+Enter works form-wide through the REAL Slint key binding
    // (`capture-key-pressed` on `ComposePane`), so removing the binding makes this test fail!
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::WindowEvent;

    ui.set_profile_loaded(true);
    ui.window().set_size(slint::PhysicalSize::new(1280, 800));

    for popped in [false, true] {
        jobs.borrow_mut().clear();
        let mut init2 = sample_init("a1", "imap");
        init2.to = "bob@example.test".into();
        let sid = open_draft(init2, None);
        if popped {
            pop_out_session(sid);
            let win = with_session(sid, |s| s.window.as_ref().unwrap().as_weak()).unwrap();
            let w = win.upgrade().unwrap();
            w.window().set_size(slint::PhysicalSize::new(900, 700));
            // Focus the Subject field inside ComposeWindow (proving form-wide Ctrl+Enter!)
            let subj = ElementHandle::find_by_accessible_label(&w, "Subject")
                .next()
                .expect("Subject input in ComposeWindow");
            let pos = subj.absolute_position();
            let sz = subj.size();
            let click = slint::LogicalPosition::new(pos.x + sz.width / 2.0, pos.y + sz.height / 2.0);
            w.window().dispatch_event(WindowEvent::PointerPressed {
                position: click,
                button: slint::platform::PointerEventButton::Left,
            });
            w.window().dispatch_event(WindowEvent::PointerReleased {
                position: click,
                button: slint::platform::PointerEventButton::Left,
            });
            w.window().dispatch_event(WindowEvent::KeyPressed {
                text: Key::Control.into(),
            });
            w.window().dispatch_event(WindowEvent::KeyPressed {
                text: Key::Return.into(),
            });
            w.window().dispatch_event(WindowEvent::KeyReleased {
                text: Key::Return.into(),
            });
            w.window().dispatch_event(WindowEvent::KeyReleased {
                text: Key::Control.into(),
            });
        } else {
            let subj = ElementHandle::find_by_accessible_label(&ui, "Subject")
                .next()
                .expect("Subject input in inline ComposePane");
            let pos = subj.absolute_position();
            let sz = subj.size();
            let click = slint::LogicalPosition::new(pos.x + sz.width / 2.0, pos.y + sz.height / 2.0);
            ui.window().dispatch_event(WindowEvent::PointerPressed {
                position: click,
                button: slint::platform::PointerEventButton::Left,
            });
            ui.window().dispatch_event(WindowEvent::PointerReleased {
                position: click,
                button: slint::platform::PointerEventButton::Left,
            });
            ui.window().dispatch_event(WindowEvent::KeyPressed {
                text: Key::Control.into(),
            });
            ui.window().dispatch_event(WindowEvent::KeyPressed {
                text: Key::Return.into(),
            });
            ui.window().dispatch_event(WindowEvent::KeyReleased {
                text: Key::Return.into(),
            });
            ui.window().dispatch_event(WindowEvent::KeyReleased {
                text: Key::Control.into(),
            });
        }
        assert_eq!(
            jobs.borrow().len(),
            1,
            "real Ctrl+Enter key event must dispatch send (popped={popped})"
        );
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

    // N19: Use a REAL Store with REAL saved PNG bytes via jobs::execute!
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path()).unwrap());
    store.seed().unwrap();
    let acct = store.accounts().unwrap()[0].id.clone();

    let png = tiny_png_bytes();
    let expected_img = image::load_from_memory(&png).unwrap().into_rgba8();
    let (w, h) = (expected_img.width(), expected_img.height());

    let loaded_from_store: Rc<RefCell<Vec<DecodedPicturePreview>>> = Rc::new(RefCell::new(Vec::new()));
    let store_loader = store.clone();
    let loaded_c = loaded_from_store.clone();
    let mut cb = ComposeHostCallbacks::simple(Rc::new(|_, _, _, _, _| {}));
    cb.load_saved_pictures = Rc::new(move |sid, account, draft_id, pic_ids| {
        use base64::Engine;
        let rec = store_loader
            .record(&account, "drafts", &draft_id)
            .expect("draft record must exist in real Store");
        let mut decoded = Vec::new();
        for att in rec["attachments"].as_array().into_iter().flatten() {
            let fid = crate::store::val(att, "/fileId");
            if !pic_ids.iter().any(|p| p == &fid) {
                continue;
            }
            let b64 = att["contentBytes"].as_str().unwrap();
            let raw = base64::engine::general_purpose::STANDARD.decode(b64).unwrap();
            let img = image::load_from_memory(&raw).unwrap().into_rgba8();
            let (iw, ih) = (img.width(), img.height());
            decoded.push((fid, img.into_raw(), iw, ih, raw));
        }
        *loaded_c.borrow_mut() = decoded.clone();
        apply_saved_picture_previews(sid, decoded);
    });
    install(&ui, cb);
    let _guard = HostGuard;

    // 1. Insert picture into a draft and save it into the real Store.
    let id1 = open_draft(sample_init(&acct, "sample"), None);
    let picked = attachments::stage("diagram.png", png.clone());
    let fid = picked.id.clone();
    with_session(id1, |s| s.attaching = 1);
    finish_picture_insert(id1, Ok(Some(picked)));
    let (save_req, _) = with_session(id1, |s| s.build_job("draft", false, None)).unwrap();
    let saved = crate::jobs::execute(&store, &acct, save_req).unwrap();
    let draft_id = saved["id"].as_str().unwrap().to_owned();
    remove_session(id1);

    // 2. Reopen the saved draft directly from the real Store record (as Workspace::command("Edit") does).
    let rec = store.record(&acct, "drafts", &draft_id).unwrap();
    let att_list = crate::attachments::summary(&rec["attachments"]);
    let mut init = sample_init(&acct, "sample");
    init.draft_id = Some(draft_id);
    init.draft_base = rec.clone();
    init.body = rec["editorText"].as_str().unwrap_or("").to_owned();
    init.files = att_list
        .as_array()
        .unwrap()
        .iter()
        .map(|a| SessionFile {
            id: crate::store::val(a, "/id"),
            name: crate::store::val(a, "/name"),
            size: a["size"].as_u64().unwrap_or(0),
            kind: AttachmentKind::InlineBody,
            picked: None,
            raw_bytes: None,
            preview: None,
        })
        .collect();
    let id2 = open_draft(init, None);

    assert_eq!(loaded_from_store.borrow().len(), 1);
    assert_eq!(loaded_from_store.borrow()[0].0, fid);
    assert!(with_session(id2, |s| s.files[0].preview.is_some()).unwrap());
    let pics = ui.get_compose_pictures();
    assert_eq!(pics.row_count(), 1);
    assert_eq!(pics.row_data(0).unwrap().image.size().width, w);
    assert_eq!(pics.row_data(0).unwrap().image.size().height, h);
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

// =========================================================================
// Review R2 TDD tests (N1–N19) — written to fail before their fixes
// =========================================================================

#[test]
fn n1_save_and_close_preserves_edits_made_during_save_pane_and_popout() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store
        .save_config("a1", &json!({"provider":"sample","email":"me@example.test"}))
        .unwrap();

    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    for popped in [false, true] {
        jobs.borrow_mut().clear();
        let id = open_draft(sample_init("a1", "sample"), None);
        if popped {
            pop_out_session(id);
        }
        handle_field_edited(id, "subject", "Before save");
        handle_action(id, "discard-save", "");
        assert_eq!(jobs.borrow().len(), 1);
        let first_req = jobs.borrow()[0].2.clone();

        // Surface must freeze during save-and-close so edits aren't silently dropped;
        // AND even if a late edit arrives before completion, finish_save must save again
        // rather than closing over unpersisted edits!
        let frozen_during_close_save = with_session(id, |s| s.is_frozen()).unwrap();
        assert!(
            frozen_during_close_save,
            "popped={popped}: save-and-close must freeze edits while saving"
        );
        // Simulate a late edit that bumped edit_gen past the in-flight snapshot's gen.
        with_session(id, |s| {
            s.subject = "Late edit before close".into();
            s.mark_dirty();
        });
        let saved1 = crate::jobs::execute(&store, "a1", first_req).unwrap();
        on_job_done(id, "draft", false, Ok(saved1));

        // Session MUST still be open and have dispatched a second save for the late edit!
        assert_eq!(
            open_draft_count(),
            1,
            "popped={popped}: must not close when edit_gen outpaced saved snapshot"
        );
        assert_eq!(
            jobs.borrow().len(),
            2,
            "popped={popped}: must re-save the newer edit before closing"
        );
        let second_req = jobs.borrow()[1].2.clone();
        assert_eq!(second_req["body"]["subject"], "Late edit before close");
        let saved2 = crate::jobs::execute(&store, "a1", second_req).unwrap();
        let draft_id = saved2["id"].as_str().unwrap().to_owned();
        on_job_done(id, "draft", false, Ok(saved2));
        assert_eq!(open_draft_count(), 0, "popped={popped}: closes once latest edit saved");
        let stored = store.record("a1", "drafts", &draft_id).unwrap();
        assert_eq!(stored["subject"], "Late edit before close");
    }
}

#[test]
fn n2_from_account_locked_during_first_save_leaves_no_stray_draft() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store
        .save_config("a1", &json!({"provider":"sample","email":"a1@example.test"}))
        .unwrap();
    store
        .save_config("acct2", &json!({"provider":"sample","email":"second@example.test"}))
        .unwrap();

    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    let id = open_draft(sample_init("a1", "sample"), None);
    handle_field_edited(id, "subject", "First draft on A");
    handle_action(id, "save", "");
    assert_eq!(jobs.borrow().len(), 1);
    assert_eq!(jobs.borrow()[0].1, "a1");

    // Attempting to switch From to account B while first save is in flight MUST be refused.
    assert!(
        !ui.get_compose_view().can_switch_account,
        "From picker must be locked during first save"
    );
    handle_switch_account(id, 1);
    assert_eq!(
        with_session(id, |s| s.account.clone()).unwrap(),
        "a1",
        "account must remain a1 while first save is in flight"
    );

    let saved = crate::jobs::execute(&store, "a1", jobs.borrow()[0].2.clone()).unwrap();
    on_job_done(id, "draft", false, Ok(saved));
    assert_eq!(with_session(id, |s| s.account.clone()).unwrap(), "a1");
    let did = with_session(id, |s| s.draft_id.clone()).unwrap().unwrap();
    assert!(ui.get_compose_view().can_switch_account);
    handle_switch_account(id, 1);
    let request = jobs.borrow()[1].2.clone();
    assert_eq!(request["op"], "move-draft");
    assert!(!begin_account_removal("acct2"));
    assert!(!begin_account_removal("a1"));
    assert!(!ui.get_compose_view().can_switch_account);
    let moved = crate::jobs::execute(&store, "a1", request).unwrap();
    on_job_done(id, "move-draft", false, Ok(moved));
    assert_eq!(with_session(id, |s| s.account.clone()).unwrap(), "acct2");
    assert!(store.record("a1", "drafts", &did).is_err());
    assert_eq!(store.record("acct2", "drafts", &did).unwrap()["subject"], "First draft on A");
}

#[test]
fn n3_replaced_inline_picture_never_survives_autosave_reopen_or_send() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store
        .save_config("a1", &json!({"provider":"sample","email":"me@example.test"}))
        .unwrap();

    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    let id = open_draft(sample_init("a1", "sample"), None);
    handle_field_edited(id, "to", "dest@example.test,");
    handle_field_edited(id, "subject", "No stale picture");

    // Insert a real inline picture via the real picture-insert completion path.
    let png = tiny_png_bytes();
    let picked = attachments::stage("chart.png", png.clone());
    let pic_id = picked.id.clone();
    with_session(id, |s| {
        s.attaching = 1;
        s.doc.set_selection(DocSelection::collapsed(DocPos::new(0, 0)));
    });
    finish_picture_insert(id, Ok(Some(picked)));
    assert!(with_session(id, |s| s.doc.pictures().contains(&pic_id)).unwrap());

    // Replace the inline picture by selecting all and typing plain text!
    with_session(id, |s| {
        s.doc.select_all();
        s.doc.insert_text("Replaced text only");
        s.mark_dirty();
        s.last_edit = Instant::now() - Duration::from_secs(10);
    });
    assert!(with_session(id, |s| s.doc.pictures().is_empty()).unwrap());

    // Trigger autosave -> persist to real store -> complete -> close!
    tick_autosave();
    assert_eq!(jobs.borrow().len(), 1);
    let autosave_req = jobs.borrow()[0].2.clone();
    let saved = crate::jobs::execute(&store, "a1", autosave_req).unwrap();
    let draft_id = saved["id"].as_str().unwrap().to_owned();
    on_job_done(id, "draft", true, Ok(saved));
    remove_session(id);

    // Reopen from real store and verify the replaced picture is NOT in stored attachments!
    let stored = store.record("a1", "drafts", &draft_id).unwrap();
    let stored_atts = stored["attachments"].as_array().cloned().unwrap_or_default();
    assert!(
        stored_atts.is_empty(),
        "replaced inline picture must not survive autosave as an attachment: {stored_atts:?}"
    );

    // Reopen into compose_pane and send through real store -> sent message has no picture!
    let mut reopen = sample_init("a1", "sample");
    reopen.draft_id = Some(draft_id.clone());
    reopen.draft_base = stored.clone();
    reopen.to = stored["to"].as_str().unwrap_or("").to_owned();
    reopen.subject = stored["subject"].as_str().unwrap_or("").to_owned();
    reopen.body = stored["body"].as_str().unwrap_or("").to_owned();
    let id2 = open_draft(reopen, None);
    jobs.borrow_mut().clear();
    handle_action(id2, "send", "");
    let send_req = jobs.borrow()[0].2.clone();
    let send_res = crate::jobs::execute(&store, "a1", send_req).unwrap();
    assert_eq!(send_res["ok"], true, "send must succeed: {send_res}");
    on_job_done(id2, "send", false, Ok(send_res));
    let sent_rec = store.record("a1", "drafts", &draft_id);
    assert!(sent_rec.is_err(), "draft removed after sample send");
}

#[test]
fn n6_recipient_parser_preserves_invalid_chips_blocks_send_and_handles_quoted_commas() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    // 1. "alice@example.test; bob; carol@example.test" must NOT silently drop `bob`!
    let id = open_draft(sample_init("a1", "sample"), None);
    handle_field_edited(id, "to", "alice@example.test; bob; carol@example.test;");
    handle_field_edited(id, "subject", "Check recipients");
    let chips = ui.get_compose_to_chips();
    assert_eq!(
        chips.row_count(),
        3,
        "all 3 entries including invalid `bob` must appear as chips"
    );
    let chip_addrs: Vec<String> = (0..chips.row_count())
        .map(|i| chips.row_data(i).unwrap().address.to_string())
        .collect();
    assert!(
        chip_addrs.iter().any(|a| a == "bob"),
        "invalid token `bob` must be visible, got {chip_addrs:?}"
    );
    // Send AND Schedule MUST be blocked until `bob` is removed!
    handle_action(id, "send", "");
    assert!(jobs.borrow().is_empty(), "Send must be blocked while invalid chip `bob` exists");
    handle_action(id, "toggle-schedule", "");
    handle_action(id, "schedule", "");
    assert!(jobs.borrow().is_empty(), "Schedule must be blocked while invalid chip `bob` exists");

    // Removing `bob` allows Send to proceed with alice & carol!
    handle_remove_recipient(id, 0, "bob");
    assert_eq!(ui.get_compose_to_chips().row_count(), 2);
    handle_action(id, "send", "");
    assert_eq!(jobs.borrow().len(), 1);
    let sent_to = jobs.borrow()[0].2["body"]["to"]
        .as_str()
        .unwrap_or("")
        .to_owned();
    assert!(sent_to.contains("alice@example.test") && sent_to.contains("carol@example.test"));

    // 2. Quoted display name with comma: `"Doe, Jane" <jane@example.test>, bob@example.test`
    let id2 = open_draft(sample_init("a1", "sample"), None);
    handle_field_edited(id2, "to", "\"Doe, Jane\" <jane@example.test>, bob@example.test,");
    let chips2 = ui.get_compose_to_chips();
    assert_eq!(
        chips2.row_count(),
        2,
        "quoted comma inside display name must stay ONE valid chip"
    );
    assert_eq!(chips2.row_data(0).unwrap().name.as_str(), "Doe, Jane");
    assert_eq!(chips2.row_data(0).unwrap().address.as_str(), "jane@example.test");
}

#[test]
fn n7_plain_text_mode_preserves_draft_inline_pictures_and_omits_on_send() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store
        .save_config("a1", &json!({"provider":"sample","email":"me@example.test"}))
        .unwrap();

    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    let id = open_draft(sample_init("a1", "sample"), None);
    handle_field_edited(id, "to", "dest@example.test,");
    handle_field_edited(id, "subject", "Plain toggle with picture");

    let png = tiny_png_bytes();
    let picked = attachments::stage("inline.png", png.clone());
    with_session(id, |s| s.attaching = 1);
    finish_picture_insert(id, Ok(Some(picked)));
    // First save in rich mode stores the inline picture in Store.
    handle_action(id, "save", "");
    let res1 = crate::jobs::execute(&store, "a1", jobs.borrow()[0].2.clone()).unwrap();
    let draft_id = res1["id"].as_str().unwrap().to_owned();
    on_job_done(id, "draft", false, Ok(res1));

    // Switch to plain-text mode: must tell user what will be left out!
    handle_action(id, "toggle-plain", "");
    assert!(
        !ui.get_compose_view().status.is_empty(),
        "switching to plain text with inline pictures must explain what will be left out"
    );

    // Save in plain-text mode: stored draft MUST KEEP the inline picture!
    jobs.borrow_mut().clear();
    handle_action(id, "save", "");
    let res2 = crate::jobs::execute(&store, "a1", jobs.borrow()[0].2.clone()).unwrap();
    assert!(res2["error"].is_null(), "plain-text save failed: {res2}");
    on_job_done(id, "draft", false, Ok(res2));

    let stored = store.record("a1", "drafts", &draft_id).unwrap();
    assert_eq!(
        stored["attachments"].as_array().map(|a| a.len()).unwrap_or(0),
        1,
        "editable draft must keep stored inline picture across plain-text save"
    );

    // Switch back to Rich mode and save AGAIN — must NOT fail with missing inline picture!
    handle_action(id, "toggle-plain", "");
    jobs.borrow_mut().clear();
    handle_action(id, "save", "");
    let res3 = crate::jobs::execute(&store, "a1", jobs.borrow()[0].2.clone()).unwrap();
    assert!(res3["error"].is_null(), "re-saving after returning to rich mode failed: {res3}");
    on_job_done(id, "draft", false, Ok(res3));

    // Switch back to Plain text and check outgoing MIME omits inline picture AND HTML!
    handle_action(id, "toggle-plain", "");
    let mut outbound = store.record("a1", "drafts", &draft_id).unwrap();
    outbound["plainTextMode"] = json!(true);
    if let Some(rd) = outbound["richDoc"].as_object_mut() {
        rd.insert("plainTextMode".into(), json!(true));
    }
    crate::compose::finish(&mut outbound).unwrap();
    let mime_bytes = crate::provider::mime::build("me@example.test", &outbound).unwrap();
    let mime_text = String::from_utf8_lossy(&mime_bytes);
    assert!(!mime_text.contains("text/html"), "plain-text MIME must not send HTML");
    assert!(
        !mime_text.contains("inline.png"),
        "plain-text outgoing MIME must omit inline picture"
    );
}

#[test]
fn n8_forward_clears_sources_after_first_autosave_so_deleting_original_still_sends() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store
        .save_config("a1", &json!({"provider":"sample","email":"me@example.test"}))
        .unwrap();
    // Seed original message with an inline picture and quoted HTML.
    let png = tiny_png_bytes();
    let orig = json!({
        "id": "orig-fwd-1",
        "folder": "Inbox",
        "subject": "Original with pic",
        "from": {"emailAddress": {"name": "Sender", "address": "sender@example.test"}},
        "body": {"content": "See pic", "contentType": "html"},
        "html": "<p>See pic <img src=\"cid:q1@example.test\"></p>",
        "attachments": [{
            "fileId": "q1",
            "name": "q.png",
            "contentType": "image/png",
            "isInline": true,
            "contentId": "q1@example.test",
            "contentBytes": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, &png),
        }]
    });
    store.store_item("a1", "Mail", orig, false).unwrap();

    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    // Open Forward (no new attachments picked by user — only quoted source!).
    let mut init = sample_init("a1", "sample");
    init.subject = "Fwd: Original with pic".into();
    init.has_quote = true;
    init.draft_base = json!({"forwardSource": "orig-fwd-1", "quoteSource": "orig-fwd-1"});
    let id = open_draft(init, None);
    handle_field_edited(id, "to", "friend@example.test,");
    with_session(id, |s| {
        s.last_edit = Instant::now() - Duration::from_secs(10);
    });

    // Autosave stores the quoted mail & pictures on the draft (acked_ids is EMPTY, v["draftId"] is NULL!).
    tick_autosave();
    assert_eq!(jobs.borrow().len(), 1);
    let saved = crate::jobs::execute(&store, "a1", jobs.borrow()[0].2.clone()).unwrap();
    on_job_done(id, "draft", true, Ok(saved));

    // Delete the original message from the store!
    store.delete_mail_record_for_test("a1", "orig-fwd-1").unwrap();

    // Send MUST succeed without referencing the deleted original!
    jobs.borrow_mut().clear();
    handle_action(id, "send", "");
    assert_eq!(jobs.borrow().len(), 1);
    let send_req = jobs.borrow()[0].2.clone();
    assert!(
        send_req["body"]["forwardSource"].is_null() && send_req["body"]["quoteSource"].is_null(),
        "forwardSource/quoteSource must be cleared after successful save"
    );
    let send_res = crate::jobs::execute(&store, "a1", send_req).unwrap();
    assert_eq!(send_res["ok"], true, "send after deleting original failed: {send_res}");
}

#[test]
fn n10_oversized_paste_is_all_or_nothing_with_clear_status() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let mut init = sample_init("a1", "sample");
    init.body = "Keep this intact".into();
    let id = open_draft(init, None);
    let before = with_session(id, |s| s.doc.to_plain_text()).unwrap();
    // Select "Keep" and try pasting > MAX_DOC_BYTES through the real paste path.
    let huge = "x".repeat(crate::rich_editor::MAX_DOC_BYTES + 100);
    with_session(id, |s| {
        s.doc.set_selection(DocSelection {
            anchor: DocPos::new(0, 0),
            focus: DocPos::new(0, 4),
        });
    });
    assert!(!paste_plain_text_into_session(id, &huge));
    assert_eq!(
        with_session(id, |s| s.doc.to_plain_text()).unwrap(),
        before,
        "rejected oversized paste must leave document completely unchanged (not cut off)"
    );
    assert!(
        ui.get_compose_view().status.as_str().contains("too large"),
        "rejected oversized paste must show a clear message, got: {}",
        ui.get_compose_view().status
    );
}

#[test]
fn n16_from_account_switch_clears_layout_cache() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let id = open_draft(sample_init("a1", "sample"), None);
    let before_runs: String = (0..ui.get_compose_runs().row_count())
        .map(|i| ui.get_compose_runs().row_data(i).unwrap().text.to_string())
        .collect();
    assert!(before_runs.contains("Pat Primary"), "initial runs: {before_runs}");

    handle_switch_account(id, 1);
    let after_runs: String = (0..ui.get_compose_runs().row_count())
        .map(|i| ui.get_compose_runs().row_data(i).unwrap().text.to_string())
        .collect();
    assert!(
        after_runs.contains("Pat Secondary"),
        "switching From account must invalidate layout cache and paint Pat Secondary, got: {after_runs}"
    );
}

#[test]
fn n18_proton_key_prompt_requires_exact_account_draft_and_revision() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    // Open Draft A (inline) with draft_id "d-a", rev 2, account "p1".
    let mut init_a = sample_init("p1", "proton-native");
    init_a.draft_id = Some("d-a".into());
    init_a.draft_base = json!({"id": "d-a", "revision": 2});
    let _id_a = open_draft(init_a, None);

    let kc_payload = |did: &str, rev: u64| {
        json!({
            "draftId": did,
            "revision": rev,
            "protonKeyChanged": true,
            "keyChanges": [{
                "email": "bob@proton.me",
                "previous": ["AAAA111100001111"],
                "current": ["BBBB222200002222"]
            }]
        })
    };

    // Wrong draftId -> must NOT fall back to active inline Draft A!
    assert!(!prompt_proton_key_change_for_draft("p1", &kc_payload("d-other", 2)));
    assert!(!ui.get_compose_view().key_change_open);
    // Wrong account -> must NOT match!
    assert!(!prompt_proton_key_change_for_draft("p2", &kc_payload("d-a", 2)));
    assert!(!ui.get_compose_view().key_change_open);
    // Wrong revision -> must NOT match!
    assert!(!prompt_proton_key_change_for_draft("p1", &kc_payload("d-a", 99)));
    assert!(!ui.get_compose_view().key_change_open);
    // Exact (account, draftId, revision) -> matches!
    assert!(prompt_proton_key_change_for_draft("p1", &kc_payload("d-a", 2)));
    assert!(ui.get_compose_view().key_change_open);
}

#[test]
fn n14_long_draft_typing_perf_benchmark() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    // Build a 200 KB formatted body (~1350 paragraphs), 20 inline pictures, and 100 recipients!
    let mut init = sample_init("a1", "sample");
    let recips: Vec<String> = (0..100).map(|i| format!("User {i} <user{i}@example.test>")).collect();
    init.to = recips.join(", ");
    let id = open_draft(init, None);

    let png = tiny_png_bytes();
    with_session(id, |s| {
        let mut doc = RichDocument::new();
        for p in 0..1350 {
            if p > 0 {
                doc.insert_newline();
            }
            if p % 5 == 0 {
                doc.toggle_bold();
            }
            doc.insert_text(&format!(
                "Paragraph {p:04}: The quick brown fox jumps over the lazy dog while drafting a long business report in Bareed. السلام عليكم ورحمة الله. "
            ));
            if p % 5 == 0 {
                doc.toggle_bold();
            }
            if p < 20 {
                let picked = attachments::stage(&format!("pic{p}.png"), png.clone());
                let pid = picked.id.clone();
                doc.insert_picture(&pid, "Chart", Some(40), Some(30));
                s.picture_sizes.insert(pid.clone(), (40, 30));
                s.files.push(SessionFile {
                    id: pid,
                    name: format!("pic{p}.png"),
                    size: png.len() as u64,
                    kind: AttachmentKind::InlineBody,
                    picked: Some(picked),
                    raw_bytes: Some(Arc::new(png.clone())),
                    preview: None,
                });
            }
        }
        assert!(doc.total_bytes() >= 200_000, "body size={}", doc.total_bytes());
        doc.set_selection(DocSelection::collapsed(DocPos::new(0, 10)));
        s.doc = doc;
        s.last_layout_rev = u64::MAX;
    });
    refresh_session(id);

    // Measure 25 consecutive typed keystrokes through the real key handler + UI refresh!
    let t0 = Instant::now();
    for ch in "The quick brown fox jumps".chars() {
        let s = ch.to_string();
        let _ = handle_key_pressed(id, &s, false, false, false);
    }
    let elapsed = t0.elapsed();
    let per_key_ms = elapsed.as_secs_f64() * 1000.0 / 25.0;

    // Q9: Deterministic assertions (no reliance on wall-clock time):
    // Type one single keystroke and verify ONLY the single edited block was re-laid out,
    // ONLY visible blocks were painted, and chips/files models were not rebuilt!
    let (chips_before, files_before) = with_session(id, |s| (s.chips_rev, s.files_rev)).unwrap();
    let _ = handle_key_pressed(id, "!", false, false, false);
    let (rebuilt_blocks, painted_blocks, total_blocks, chips_after, files_after) =
        with_session(id, |s| {
            (
                s.layout.last_rebuilt_blocks(),
                s.last_painted_blocks,
                s.doc.blocks().len(),
                s.chips_rev,
                s.files_rev,
            )
        })
        .unwrap();
    assert_eq!(
        rebuilt_blocks, 1,
        "Q9: typing one character must re-shape ONLY the single edited block, not {rebuilt_blocks}"
    );
    assert!(
        painted_blocks > 0 && painted_blocks < 80 && total_blocks >= 1350,
        "Q9: only visible blocks should be painted (painted={painted_blocks}, total={total_blocks})"
    );
    assert_eq!(chips_after, chips_before, "typing must not rebuild recipient chips");
    assert_eq!(files_after, files_before, "typing must not rebuild file rows");

    // Verify viewport culling (only visible runs painted, not all 1350+ paragraphs!)
    let visible_runs = ui.get_compose_runs().row_count();
    assert!(
        visible_runs < 250,
        "viewport culling should paint only visible window, got {visible_runs} runs"
    );

    // Verify structural sharing in undo history: unchanged blocks share Arc pointers across snapshots!
    let (undo_depth, shared_ratio) = with_session(id, |s| {
        let depth = s.doc.undo_depth_for_test();
        let shared = s.doc.shared_undo_block_ratio_for_test();
        (depth, shared)
    })
    .unwrap();
    eprintln!(
        "N14 PERF AFTER: 25 keys on 200KB/20pics/100recips = {:.2} ms total ({:.2} ms/key), visible_runs={visible_runs}, undo_depth={undo_depth}, shared_undo_blocks={:.1}%",
        elapsed.as_secs_f64() * 1000.0,
        per_key_ms,
        shared_ratio * 100.0
    );
    assert!(
        shared_ratio > 0.90,
        "unchanged blocks in undo snapshots must share Arc allocations (got {:.1}%)",
        shared_ratio * 100.0
    );
}

#[test]
fn n4_shared_close_safety_covers_attaching_and_exit_save_draft_offer() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);
    let mut ws = Workspace::new(crate::reader::Reader::manual(), store.accounts().unwrap()).unwrap();
    let acct = ws.current().id.clone();

    assert_eq!(check_close_safety(None), CloseSafety::Safe);

    // 1. Clean draft with an in-flight attachment read (`attaching > 0`) MUST report ActiveWork!
    let mut init = sample_init(&acct, "sample");
    init.draft_id = Some("saved-1".into());
    let id = open_draft(init, Some(&ws));
    assert_eq!(check_close_safety(None), CloseSafety::Safe);
    with_session(id, |s| s.attaching = 1);
    assert_eq!(check_close_safety(None), CloseSafety::ActiveWork);
    assert_eq!(check_close_safety(Some(&acct)), CloseSafety::ActiveWork);
    assert!(!crate::app_idle_for_setup(true, false, false, check_close_safety(None)));

    // 2. Dirty draft -> UnsavedDrafts, Exit prompt offers Save draft!
    with_session(id, |s| s.attaching = 0);
    handle_field_edited(id, "subject", "Unsaved edits");
    assert_eq!(check_close_safety(None), CloseSafety::UnsavedDrafts);
    assert!(ws.confirm_exit_with_unsaved_drafts(&ui));
    assert_eq!(ui.get_form().as_str(), crate::workspace::UNSAVED_DRAFTS);
    let save_req = ws.submit("Save draft", &ui).unwrap().unwrap();
    assert_eq!(save_req["op"], "exit-save-drafts");

    // C2: Explicitly choosing "Discard" on unsaved-drafts prompt sets allowUnsavedDrafts: true,
    // while choosing "Exit" when no drafts are dirty omits the key (exact {"op":"exit-app"}).
    let exit_unsaved = ws.submit("Discard", &ui).unwrap().unwrap();
    assert_eq!(exit_unsaved, json!({"op":"exit-app","allowUnsavedDrafts":true}));
    ws.close_form(&ui);
    close_all();
    assert!(ws.confirm_exit_with_outbox(1, &ui));
    let exit_clean = ws.submit("Exit", &ui).unwrap().unwrap();
    assert_eq!(exit_clean, json!({"op":"exit-app"}));
}

#[test]
fn n5_clipboard_cache_requires_live_token_and_drops_on_handoff_or_account_removal() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    struct FakeClipboard(RefCell<(Option<String>, Option<String>)>);
    impl ClipboardPort for FakeClipboard {
        fn write_html_and_text(&self, html: &str, plain: &str) {
            *self.0.borrow_mut() = (Some(html.to_owned()), Some(plain.to_owned()));
        }
        fn read_html(&self) -> Option<String> {
            self.0.borrow().0.clone()
        }
        fn read_text(&self) -> Option<String> {
            self.0.borrow().1.clone()
        }
    }
    let fake = Rc::new(FakeClipboard(RefCell::new((None, None))));
    set_clipboard_port_for_test(fake.clone());

    // 1. Copy bold + linked text + inline picture from Account A.
    let mut init_a = sample_init("acct-a", "sample");
    init_a.body = "Secret link".into();
    let id_a = open_draft(init_a, None);
    with_session(id_a, |s| {
        s.doc.select_all();
        s.doc.toggle_bold();
        s.doc.set_link("https://secret.example.test/doc").unwrap();
    });
    copy_to_clipboard(id_a, false);
    assert!(fake.read_html().unwrap().contains("<!--bareed-clip:"));

    // 2. External app copies the EXACT SAME plain text without our token!
    *fake.0.borrow_mut() = (None, Some("Secret link".into()));

    let mut init_b = sample_init("acct-b", "sample");
    init_b.body = String::new();
    let id_b = open_draft(init_b, None);
    paste_from_clipboard(id_b, false);
    let (plain_b, html_b) =
        with_session(id_b, |s| (s.doc.to_plain_text(), s.doc.to_html().unwrap())).unwrap();
    assert_eq!(plain_b, "Secret link");
    assert!(
        !html_b.contains("secret.example.test") && !html_b.contains("<b>"),
        "stale rich cache must NOT leak when external app overwrote clipboard with same plain text: {html_b}"
    );
    assert!(
        RICH_CLIPBOARD.with(|c| c.borrow().is_none()),
        "rich clipboard cache must be dropped once clipboard changes hands"
    );

    // 3. Copy again from Account A, then remove Account A -> cache must be dropped!
    with_session(id_a, |s| s.doc.select_all());
    copy_to_clipboard(id_a, false);
    assert!(RICH_CLIPBOARD.with(|c| c.borrow().is_some()));
    close_account("acct-a");
    assert!(
        RICH_CLIPBOARD.with(|c| c.borrow().is_none()),
        "removing an account must drop its cached rich clipboard entry"
    );
}

#[test]
fn n9_reopen_drafts_over_8192_chars_and_long_arabic_body() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path()).unwrap());
    store.seed().unwrap();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);
    let mut ws = Workspace::new(crate::reader::Reader::manual(), store.accounts().unwrap()).unwrap();
    let acct = ws.current().id.clone();

    // Test around the 8,192 boundary (8191, 8192, 8193) AND a long formatted Arabic draft (~12,000 chars).
    let cases = [
        ("len-8191", "a".repeat(8191)),
        ("len-8192", "b".repeat(8192)),
        ("len-8193", "c".repeat(8193)),
        ("arabic-long", "مرحبا بالعالم في بريد — ".repeat(500)),
    ];

    for (tag, expected_body) in cases {
        let mut doc = RichDocument::from_plain_text(&expected_body);
        doc.set_selection(DocSelection {
            anchor: DocPos::new(0, 0),
            focus: DocPos::new(0, expected_body.len().min(20)),
        });
        doc.toggle_bold();
        let mut body_json = json!({
            "to": "alice@example.test",
            "subject": format!("Long draft {tag}"),
            "body": expected_body,
        });
        doc.save_to_draft(&mut body_json);
        let saved = crate::jobs::execute(&store, &acct, json!({"op": "draft", "body": body_json}))
            .unwrap();
        let draft_id = saved["id"].as_str().unwrap().to_owned();

        // Navigate to local Drafts ("@draft"), open detail (which truncates display body at 8,192 chars),
        // then invoke "Edit" and pump Query::EditDraft through real reader::read!
        ws.refresh(&ui).unwrap();
        pump_reader(&mut ws, &ui, &store);
        let folders = ui.get_folders();
        let draft_folder_idx = (0..folders.row_count())
            .find(|&i| folders.row_data(i).unwrap().name.as_str() == "Drafts")
            .expect("Drafts folder must exist in sidebar");
        ws.pick_folder(draft_folder_idx, &ui).unwrap();
        pump_reader(&mut ws, &ui, &store);
        // Find the draft row index and pick it.
        let rows = ui.get_rows();
        let row_idx = (0..rows.row_count())
            .find(|&i| rows.row_data(i).unwrap().title.as_str().contains(tag))
            .expect("saved draft must appear in Drafts list");
        ws.pick(row_idx, &ui).unwrap();
        pump_reader(&mut ws, &ui, &store);

        // Invoke "Edit" -> for > 8192 chars, this issues Query::EditDraft!
        ws.command("Edit", &ui).unwrap();
        pump_reader(&mut ws, &ui, &store);

        let opened_body = SESSIONS.with(|s| {
            s.borrow()
                .iter()
                .find(|d| d.draft_id.as_deref() == Some(draft_id.as_str()))
                .map(|d| d.doc.to_plain_text())
        });
        assert_eq!(
            opened_body.as_deref(),
            Some(expected_body.as_str()),
            "draft {tag} (chars={}) must reopen with full untruncated text",
            expected_body.chars().count()
        );
        close_all();
    }
}

#[test]
fn n11_external_html_paste_sanitizes_and_ctrl_shift_v_pastes_plain() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    struct StaticClipboard {
        html: Option<String>,
        text: Option<String>,
    }
    impl ClipboardPort for StaticClipboard {
        fn write_html_and_text(&self, _html: &str, _plain: &str) {}
        fn read_html(&self) -> Option<String> {
            self.html.clone()
        }
        fn read_text(&self) -> Option<String> {
            self.text.clone()
        }
    }

    // Windows CF_HTML payload from Word/Outlook/browser with bold, bullet list,
    // safe https link, hostile script, remote tracking pixel, and local file:// link!
    let cf_html = concat!(
        "Version:0.9\r\nStartHTML:00000000\r\nEndHTML:00000000\r\n",
        "<html><body><!--StartFragment-->",
        "<p>Hello <b>Formatted</b> <a href=\"https://example.test/ok\">GoodLink</a> ",
        "<a href=\"file:///C:/Windows/win.ini\">BadFile</a>",
        "<img src=\"https://tracker.evil.test/pixel.png\" alt=\"spy\">",
        "<script>alert(1)</script></p>",
        "<ul><li>Item one</li></ul>",
        "<!--EndFragment--></body></html>"
    );
    set_clipboard_port_for_test(Rc::new(StaticClipboard {
        html: Some(cf_html.into()),
        text: Some("Hello Formatted GoodLink BadFile\nItem one".into()),
    }));

    // 1. Ctrl+V pastes sanitized rich formatting (no remote img, no file://, no script!).
    let mut init1 = sample_init("a1", "sample");
    init1.body = String::new();
    let id1 = open_draft(init1, None);
    assert!(handle_key_pressed(id1, "v", true, false, false));
    let html1 = with_session(id1, |s| s.doc.to_html().unwrap()).unwrap();
    assert!(html1.contains("<b>Formatted</b>") || html1.contains("<strong>Formatted</strong>"), "bold kept: {html1}");
    assert!(html1.contains("https://example.test/ok"), "https link kept: {html1}");
    assert!(html1.contains("<li>Item one</li>"), "bullet list kept: {html1}");
    assert!(!html1.contains("tracker.evil.test"), "remote image stripped: {html1}");
    assert!(!html1.contains("<img"), "unowned img stripped: {html1}");
    assert!(!html1.contains("file://"), "local file link stripped: {html1}");
    assert!(!html1.contains("alert(1)"), "script stripped: {html1}");

    // 2. Ctrl+Shift+V pastes plain text only!
    let mut init2 = sample_init("a1", "sample");
    init2.body = String::new();
    let id2 = open_draft(init2, None);
    assert!(handle_key_pressed(id2, "v", true, true, false));
    let (plain2, html2) =
        with_session(id2, |s| (s.doc.to_plain_text(), s.doc.to_html().unwrap())).unwrap();
    assert_eq!(plain2, "Hello Formatted GoodLink BadFile\nItem one");
    assert!(!html2.contains("<b>") && !html2.contains("<a "), "Ctrl+Shift+V must paste plain text: {html2}");
}

#[test]
fn n12_rechecks_popout_edits_before_final_exit_and_account_removal() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);
    let mut ws = Workspace::new(crate::reader::Reader::manual(), store.accounts().unwrap()).unwrap();
    let acct = ws.current().id.clone();

    // Open a clean saved draft and pop it out.
    let mut init = sample_init(&acct, "sample");
    init.draft_id = Some("saved-pop".into());
    let id = open_draft(init, Some(&ws));
    pop_out_session(id);
    assert_eq!(check_close_safety(None), CloseSafety::Safe);

    // 1. Open "Exit Bareed?" while drafts are clean (e.g. for Outbox warning).
    assert!(ws.confirm_exit_with_outbox(1, &ui));
    // While the main window's prompt is open, user types into the popped-out window!
    handle_key_pressed(id, "Z", false, false, false);
    assert_eq!(check_close_safety(None), CloseSafety::UnsavedDrafts);
    // Clicking final "Exit" MUST recheck and refuse instead of discarding the new pop-out edit!
    let exit_err = ws.submit("Exit", &ui).unwrap_err().to_string();
    assert!(
        exit_err.contains("unsaved drafts"),
        "final Exit must catch pop-out edits made while Exit prompt was open, got: {exit_err}"
    );
    ws.close_form(&ui);

    // 2. Open "Remove account" while draft is clean, then edit the pop-out while dialog is open.
    on_job_done(id, "draft", false, Ok(json!({"id": "saved-pop", "revision": 2})));
    with_session(id, |s| s.lifecycle.saved_gen = s.lifecycle.edit_gen);
    ws.command("Accounts", &ui).unwrap();
    pump_reader(&mut ws, &ui, &store);
    assert!(ws.command("Remove account", &ui).is_ok());
    handle_key_pressed(id, "!", false, false, false);
    let rem_err = ws.submit("Remove", &ui).unwrap_err().to_string();
    assert!(
        rem_err.contains("Save or discard open drafts"),
        "final Remove must catch pop-out edits made while Remove dialog was open, got: {rem_err}"
    );
}

#[test]
fn n13_uncertain_drag_coords_attach_normally_instead_of_inline() {
    let pane = Rect2d::new(300.0, 100.0, 600.0, 500.0);
    let body = Rect2d::new(320.0, 260.0, 560.0, 320.0);
    // Live drag coordinates inside body -> inline picture target.
    assert_eq!(
        resolve_drop_target(Some((400.0, 350.0)), true, pane, body, false),
        DropTarget::Body
    );
    // Stale/uncertain coordinates (Linux/macOS when drag didn't report live coords) ->
    // MUST fall back to Attachment (Header) instead of placing inline!
    assert_eq!(
        resolve_drop_target(Some((400.0, 350.0)), false, pane, body, false),
        DropTarget::HeaderOrAttachments
    );
    assert_eq!(
        resolve_drop_target(Some((400.0, 350.0)), false, pane, body, true),
        DropTarget::HeaderOrAttachments
    );
    assert_eq!(
        resolve_drop_target(None, false, pane, body, true),
        DropTarget::HeaderOrAttachments
    );
    // Outside pane with live coords -> Outside.
    assert_eq!(
        resolve_drop_target(Some((50.0, 50.0)), true, pane, body, false),
        DropTarget::Outside
    );
}

#[test]
fn n15_a11y_exposes_selection_and_caret_offsets_for_mixed_arabic_and_english() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    ui.set_profile_loaded(true);
    ui.window().set_size(slint::PhysicalSize::new(1280, 800));
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let text = "Hello مرحبا World";
    let mut init = sample_init("a1", "sample");
    init.body = text.into();
    let id = open_draft(init, None);

    // Select "مرحبا" (UTF-8 bytes 6..16: "Hello " is 6 bytes, 5 Arabic chars × 2 bytes = 10 bytes).
    let ar_start = text.find("مرحبا").unwrap();
    let ar_end = ar_start + "مرحبا".len();
    assert_eq!((ar_start, ar_end), (6, 16));

    with_session(id, |s| {
        s.doc.set_selection(DocSelection {
            anchor: DocPos::new(0, ar_start),
            focus: DocPos::new(0, ar_end),
        });
    });
    refresh_session(id);

    let view = ui.get_compose_view();
    assert_eq!(view.accessible_text.as_str(), text);
    assert_eq!(view.accessible_anchor, ar_start as i32);
    assert_eq!(view.accessible_focus, ar_end as i32);
    let tick1 = view.accessible_tick;

    // Verify a11y-mirror TextInput exists inside body-keys so Slint's AccessKit adapter
    // exposes Role::MultilineTextInput + TextRuns + selection offsets!
    use i_slint_backend_testing::{AccessibleRole, ElementHandle};
    let body_el = ElementHandle::find_by_accessible_label(&ui, "Message body")
        .next()
        .expect("Message body FocusScope must exist in ComposePane");
    assert_eq!(body_el.accessible_role(), Some(AccessibleRole::TextInput));
    assert_eq!(body_el.accessible_value().as_deref(), Some(text));
    assert!(
        ElementHandle::find_by_element_id(&ui, "ComposePane::a11y-mirror")
            .next()
            .is_some(),
        "a11y-mirror TextInput must exist inside body-keys for AccessKit selection exposure"
    );

    // Move caret to after "مرحبا " via accessible_set_selection and confirm tick & offsets update!
    ui.invoke_compose_set_selection((ar_end + 1) as i32, (ar_end + 1) as i32);
    let view2 = ui.get_compose_view();
    assert_eq!(view2.accessible_anchor, (ar_end + 1) as i32);
    assert_eq!(view2.accessible_focus, (ar_end + 1) as i32);
    assert_ne!(view2.accessible_tick, tick1, "accessible_tick must bump so a11y-mirror syncs caret");
}

#[test]
fn n17_picture_vault_prunes_unreachable_and_caps_total_bytes() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let id = open_draft(sample_init("a1", "sample"), None);
    // 1. Insert a picture, delete it, then undo + type a new branch so redo history is cleared
    //    and the picture is no longer reachable from doc OR undo/redo -> must be pruned!
    let pic1 = attachments::stage_with_id("unreach-1", "a.png", vec![1u8; 1024]);
    with_session(id, |s| s.attaching = 1);
    finish_picture_insert(id, Ok(Some(pic1)));
    assert!(with_session(id, |s| s.picture_vault.contains_key("unreach-1")).unwrap());
    // Delete the picture: still in vault because undo can restore it.
    handle_key_pressed(id, &char::from(Key::Backspace).to_string(), false, false, false);
    assert!(with_session(id, |s| s.picture_vault.contains_key("unreach-1")).unwrap());
    // Undo past the insertion (back to empty), then edit to discard redo branch!
    handle_action(id, "undo", ""); // restores pic
    handle_action(id, "undo", ""); // before pic insert (pic is now only in redo)
    handle_key_pressed(id, "X", false, false, false); // clears redo!
    with_session(id, |s| s.sync_inline_pictures());
    assert!(
        !with_session(id, |s| s.picture_vault.contains_key("unreach-1")).unwrap(),
        "picture unreachable from doc and undo/redo must be pruned from vault"
    );

    // 2. Cap test: insert evicted-eligible pictures totaling > MAX_PICTURE_VAULT_BYTES (32 MiB)
    //    into vault while keeping them reachable in undo, and verify oldest non-active entries are evicted!
    with_session(id, |s| {
        for i in 0..4 {
            let pid = format!("big-{i}");
            let big = Arc::new(vec![0u8; 10 * 1024 * 1024]); // 10 MiB each -> 40 MiB > 32 MiB cap
            s.doc.insert_picture(&pid, "Big", Some(10), Some(10));
            s.vault_seq += 1;
            s.picture_vault.insert(
                pid.clone(),
                (
                    s.vault_seq,
                    SessionFile {
                        id: pid,
                        name: format!("big{i}.png"),
                        size: big.len() as u64,
                        kind: AttachmentKind::InlineBody,
                        picked: None,
                        raw_bytes: Some(big),
                        preview: None,
                    },
                ),
            );
            // Delete from active doc so it's only in undo history (evictable).
            s.doc.backspace();
        }
        s.prune_picture_vault();
        let total: usize = s
            .picture_vault
            .values()
            .map(|(_, f)| f.raw_bytes.as_ref().map_or(f.size as usize, |r| r.len()))
            .sum();
        assert!(
            total <= MAX_PICTURE_VAULT_BYTES,
            "picture_vault must stay within 32 MiB cap, got {total} bytes"
        );
        assert!(
            !s.picture_vault.contains_key("big-0"),
            "oldest non-active vault entry must be evicted first"
        );
    });

    // Q2: Undo after eviction must stop cleanly without restoring evicted `big-0`,
    // and saving + building the outgoing message must succeed!
    while with_session(id, |s| s.doc.can_undo()).unwrap() {
        handle_action(id, "undo", "");
        let pics = with_session(id, |s| s.doc.pictures()).unwrap();
        assert!(
            !pics.iter().any(|p| p == "big-0"),
            "N17/Q2: undo must never restore evicted big-0"
        );
    }
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let acct = store.accounts().unwrap()[0].id.clone();
    with_session(id, |s| {
        s.account = acct.clone();
        s.committed_recipients[0] = vec!["alice@example.test".into()];
        s.subject = "After eviction undo".into();
    });
    let (save_req, _) = with_session(id, |s| s.build_job("draft", false, None)).unwrap();
    let saved = crate::jobs::execute(&store, &acct, save_req).unwrap();
    assert!(saved["error"].is_null(), "save after eviction undo failed: {saved}");
    let (send_req, _) = with_session(id, |s| s.build_job("send", false, None)).unwrap();
    let sent = crate::jobs::execute(&store, &acct, send_req).unwrap();
    assert!(sent["error"].is_null(), "send after eviction undo failed: {sent}");
}

// =========================================================================
// Third review (Q1–Q9) + Cross-account rich paste verification
// =========================================================================

#[test]
fn q1_account_removal_freezes_sessions_refuses_from_switch_and_unfreezes_on_failure() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);
    let mut ws = Workspace::new(crate::reader::Reader::manual(), store.accounts().unwrap()).unwrap();
    let acct = ws.current().id.clone();

    // Open a clean saved pop-out draft belonging to `acct`.
    let mut init = sample_init(&acct, "sample");
    init.draft_id = Some("saved-clean".into());
    init.body = "Original".into();
    let pop_id = open_draft(init, Some(&ws));
    pop_out_session(pop_id);

    // Open a second draft on another account that has `acct` in its From switcher.
    let mut other = sample_init("other-acct", "sample");
    other.accounts = vec![
        ComposeAccountChoice {
            shared: vec![],
            alias_names: Default::default(),
            work: false,
            senders: vec![],
            id: "other-acct".into(),
            email: "other@example.test".into(),
            label: "other@example.test".into(),
            provider: "sample".into(),
            signature: crate::signature::Signature::default(),
        },
        ComposeAccountChoice {
            shared: vec![],
            alias_names: Default::default(),
            work: false,
            senders: vec![],
            id: acct.clone(),
            email: "removing@example.test".into(),
            label: "removing@example.test".into(),
            provider: "sample".into(),
            signature: crate::signature::Signature::default(),
        },
    ];
    other.can_switch_account = true;
    let other_id = open_draft(other, Some(&ws));

    // Start account removal via Workspace ("Remove account" -> "Remove").
    ws.command("Accounts", &ui).unwrap();
    pump_reader(&mut ws, &ui, &store);
    ws.command("Remove account", &ui).unwrap();
    let req = ws.submit("Remove", &ui).unwrap().unwrap();
    assert_eq!(req["op"], "remove-account");

    // 1. Pop-out for `acct` MUST be frozen while removal is in flight: typing & attaching refused!
    assert!(
        with_session(pop_id, |s| s.is_frozen()).unwrap(),
        "clean pop-out must be frozen while account removal is in flight"
    );
    let _ = handle_key_pressed(pop_id, "X", false, false, false);
    assert_eq!(
        with_session(pop_id, |s| s.doc.to_plain_text()).unwrap(),
        "Original",
        "typing into a pop-out while account removal is running must be rejected"
    );

    // 2. Switching From INTO the removing account MUST be refused!
    handle_switch_account(other_id, 1);
    assert_eq!(
        with_session(other_id, |s| s.account.clone()).unwrap(),
        "other-acct",
        "switching From into an account being removed must be refused"
    );

    // 3. On removal failure, sessions unfreeze and switching From works again!
    finish_account_removal(&acct, false);
    assert!(!with_session(pop_id, |s| s.is_frozen()).unwrap());
    let _ = handle_key_pressed(pop_id, "Y", false, false, false);
    assert!(with_session(pop_id, |s| s.doc.to_plain_text()).unwrap().contains('Y'));
    handle_switch_account(other_id, 1);
    assert_eq!(with_session(other_id, |s| s.account.clone()).unwrap(), acct);

    // 4. On removal success, all sessions for `acct` are closed cleanly.
    finish_account_removal(&acct, true);
    assert_eq!(open_draft_count(), 0);
}

#[test]
fn q2_evicted_picture_history_dropped_so_undo_never_breaks_save_or_send() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let acct = store.accounts().unwrap()[0].id.clone();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let png = tiny_png_bytes();
    let mut init = sample_init(&acct, "sample");
    init.to = "alice@example.test".into();
    init.subject = "Undo eviction safety".into();
    init.body = "Start ".into();
    let id = open_draft(init, None);

    // Insert 4 huge pictures (10 MiB each -> 40 MiB > 32 MiB vault cap) and delete each,
    // so `big-0` is evicted from `picture_vault`, while keeping a valid final picture `keep-pic`
    // (small real PNG) in a later edit.
    with_session(id, |s| {
        for i in 0..4 {
            let pid = format!("big-{i}");
            let big = Arc::new(vec![0u8; 10 * 1024 * 1024]);
            s.doc.insert_picture(&pid, "Big", Some(10), Some(10));
            s.vault_seq += 1;
            s.picture_vault.insert(
                pid.clone(),
                (
                    s.vault_seq,
                    SessionFile {
                        id: pid,
                        name: format!("big{i}.png"),
                        size: big.len() as u64,
                        kind: AttachmentKind::InlineBody,
                        picked: None,
                        raw_bytes: Some(big),
                        preview: None,
                    },
                ),
            );
            s.doc.backspace();
        }
        s.prune_picture_vault();
        assert!(!s.picture_vault.contains_key("big-0"));
    });

    // Also insert and delete a small real PNG after eviction.
    let small = attachments::stage_with_id("small-ok", "ok.png", png.clone());
    with_session(id, |s| s.attaching = 1);
    finish_picture_insert(id, Ok(Some(small)));
    handle_key_pressed(id, &char::from(Key::Backspace).to_string(), false, false, false);

    // Undo all the way back as far as history allows — EVERY state must save & send cleanly!
    while with_session(id, |s| s.doc.can_undo()).unwrap() {
        handle_action(id, "undo", "");
        let pics = with_session(id, |s| s.doc.pictures()).unwrap();
        assert!(
            !pics.iter().any(|p| p == "big-0"),
            "undo must never restore evicted picture big-0 (pics={pics:?})"
        );
    }

    // Save through real Store + jobs::execute, then build & send outgoing message!
    let (save_req, _) = with_session(id, |s| s.build_job("draft", false, None)).unwrap();
    let saved = crate::jobs::execute(&store, &acct, save_req)
        .expect("saving after undo must succeed");
    assert!(saved["error"].is_null(), "save error: {saved}");

    let (send_req, _) = with_session(id, |s| s.build_job("send", false, None)).unwrap();
    let sent = crate::jobs::execute(&store, &acct, send_req)
        .expect("sending after undo must succeed");
    assert!(sent["error"].is_null(), "send error: {sent}");
}

#[test]
fn q3_drafts_over_10000_paragraphs_are_never_silently_truncated() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);
    let mut ws = Workspace::new(crate::reader::Reader::manual(), store.accounts().unwrap()).unwrap();
    let acct = ws.current().id.clone();

    // Build a stored draft with 10,050 paragraphs (> MAX_BLOCKS = 10,000) using the real
    // RichDocument serializer so `richDoc` deserializes cleanly into `StoredRichDoc`!
    let long_body: String = (0..10_050).map(|i| format!("L{i}")).collect::<Vec<_>>().join("\n");
    let big_doc = RichDocument::from_plain_text(&long_body);
    let mut draft_record = json!({
        "to": "alice@example.test",
        "subject": "Huge draft",
        "body": long_body,
    });
    big_doc.save_to_draft(&mut draft_record);

    // 1. compose::finish on a >10,000-block richDoc must REFUSE cleanly rather than silently cutting to 10,000!
    let mut finish_copy = draft_record.clone();
    let finish_res = crate::compose::finish(&mut finish_copy);
    assert!(
        finish_res.is_err(),
        "compose::finish must refuse >10,000-block richDoc rather than silently truncating"
    );

    // 2. Trying to open via Workspace Edit must refuse with a clear message and leave the stored draft untouched!
    let stored = store.store_item(&acct, "drafts", draft_record, false).unwrap();
    let stored_id = crate::store::val(&stored, "/id");
    ws.refresh(&ui).unwrap();
    pump_reader(&mut ws, &ui, &store);
    let folders = ui.get_folders();
    let draft_idx = (0..folders.row_count())
        .find(|&i| folders.row_data(i).unwrap().name.as_str() == "Drafts")
        .unwrap();
    ws.pick_folder(draft_idx, &ui).unwrap();
    pump_reader(&mut ws, &ui, &store);
    let rows = ui.get_rows();
    let row_idx = (0..rows.row_count())
        .find(|&i| rows.row_data(i).unwrap().title.as_str().contains("Huge draft"))
        .unwrap();
    ws.pick(row_idx, &ui).unwrap();
    pump_reader(&mut ws, &ui, &store);

    let edit_res = ws.command("Edit", &ui);
    if edit_res.is_ok() {
        pump_reader(&mut ws, &ui, &store);
    }
    let opened = SESSIONS.with(|s| {
        s.borrow()
            .iter()
            .any(|d| d.draft_id.as_deref() == Some(stored_id.as_str()))
    });
    assert!(!opened, "over-limit draft must not open truncated in the rich editor");
    assert!(
        edit_res.is_err() || ui.get_status().as_str().contains("too large"),
        "refusing an over-limit draft must report a clear message, got status: {}",
        ui.get_status()
    );
    // Stored draft on disk must remain 100% untouched with all 10,050 lines!
    let still_stored = store.record(&acct, "drafts", &stored_id).unwrap();
    assert!(still_stored["body"].as_str().unwrap().contains("L10049"));
    assert_eq!(
        still_stored["richDoc"]["blocks"].as_array().unwrap().len(),
        10_050
    );
}

#[test]
fn q4_rich_paste_near_attachment_limit_is_all_or_nothing() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let png = tiny_png_bytes();
    let mut src_init = sample_init("a1", "sample");
    src_init.body = "RichText ".into();
    let src_id = open_draft(src_init, None);
    let pic = attachments::stage_with_id("pic-q4", "photo.png", png.clone());
    with_session(src_id, |s| s.attaching = 1);
    finish_picture_insert(src_id, Ok(Some(pic)));
    with_session(src_id, |s| s.doc.select_all());
    copy_to_clipboard(src_id, false);
    let clip = RICH_CLIPBOARD.with(|c| c.borrow().clone()).unwrap();

    // Destination draft is 10 bytes below SEND_LIMIT, with "KeepMe" selected!
    let mut dst_init = sample_init("a1", "sample");
    dst_init.body = "KeepMe intact".into();
    let dst_id = open_draft(dst_init, None);
    with_session(dst_id, |s| {
        s.bytes = attachments::SEND_LIMIT - 10;
        s.doc.set_selection(DocSelection {
            anchor: DocPos::new(0, 0),
            focus: DocPos::new(0, 6),
        });
    });

    assert!(
        !paste_rich_entry_into_session(dst_id, &clip),
        "rich paste exceeding attachment limit must fail atomically"
    );
    refresh_session(dst_id);
    assert_eq!(
        with_session(dst_id, |s| s.doc.to_plain_text()).unwrap(),
        "KeepMe intact",
        "rejected rich paste must NOT replace selection or insert text without its picture"
    );
    assert!(
        with_session(dst_id, |s| s.files.is_empty()).unwrap(),
        "no partial files should be staged on rejected rich paste"
    );
    assert!(
        !ui.get_compose_view().status.is_empty(),
        "rejected rich paste must show a clear too-large message"
    );
}

#[test]
fn q5_closing_clean_compose_while_attaching_waits_instead_of_dropping_file() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    // 1. Popped-out clean saved draft with attaching > 0 -> OS close request MUST keep window open!
    let mut pop_init = sample_init("a1", "sample");
    pop_init.draft_id = Some("saved-pop-q5".into());
    let pop_id = open_draft(pop_init, None);
    pop_out_session(pop_id);
    with_session(pop_id, |s| s.attaching = 1);
    let resp = handle_popout_close_request(pop_id);
    assert_eq!(
        resp,
        slint::CloseRequestResponse::KeepWindowShown,
        "closing a clean pop-out while a file is attaching must keep it open"
    );
    assert_eq!(open_draft_count(), 1, "pop-out session must NOT be removed while attaching");

    // 2. Inline clean saved draft with attaching > 0 -> discard action MUST keep session open!
    let mut inl_init = sample_init("a1", "sample");
    inl_init.draft_id = Some("saved-inl-q5".into());
    let inl_id = open_draft(inl_init, None);
    with_session(inl_id, |s| s.attaching = 1);
    handle_action(inl_id, "discard", "");
    assert_eq!(open_draft_count(), 2, "inline session must NOT be closed while attaching");
    assert!(
        !with_session(inl_id, |s| s.status.clone()).unwrap().is_empty(),
        "closing while attaching must tell the user to wait"
    );
}

#[test]
fn q6_cancelling_ime_composition_repaints_and_clears_preedit_text() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let mut init = sample_init("a1", "sample");
    init.body = "Hello".into();
    let id = open_draft(init, None);

    // Start IME preedit -> must be painted in compose runs.
    with_session(id, |s| {
        s.doc.set_selection(DocSelection::collapsed(DocPos::new(0, 5)));
        s.doc.ime_preedit(" مرحبا", None);
    });
    refresh_session(id);
    let during_runs: String = (0..ui.get_compose_runs().row_count())
        .map(|i| ui.get_compose_runs().row_data(i).unwrap().text.to_string())
        .collect();
    assert!(during_runs.contains("مرحبا"), "preedit should be painted: {during_runs}");

    // Cancel IME -> painted runs MUST immediately clear the cancelled preedit!
    with_session(id, |s| s.doc.ime_cancel());
    refresh_session(id);
    let after_runs: String = (0..ui.get_compose_runs().row_count())
        .map(|i| ui.get_compose_runs().row_data(i).unwrap().text.to_string())
        .collect();
    assert!(
        !after_runs.contains("مرحبا") && after_runs.contains("Hello"),
        "cancelling IME must repaint and remove preedit text, got: {after_runs}"
    );
}

#[test]
fn q7_switching_from_updates_accessible_text_and_word_count() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let id = open_draft(sample_init("a1", "sample"), None);
    assert!(
        ui.get_compose_view().accessible_text.as_str().contains("Pat Primary"),
        "initial accessible_text: {}",
        ui.get_compose_view().accessible_text
    );

    handle_switch_account(id, 1);
    let view = ui.get_compose_view();
    assert!(
        view.accessible_text.as_str().contains("Pat Secondary")
            && !view.accessible_text.as_str().contains("Pat Primary"),
        "switching From must invalidate cached_a11y_rev so accessible_text updates, got: {}",
        view.accessible_text
    );
    let expected_words = view.accessible_text.as_str().split_whitespace().count() as i32;
    assert_eq!(view.fmt.word_count, expected_words);
}

#[test]
fn q8_external_html_paste_over_10000_blocks_returns_overflow_error_and_leaves_selection() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    struct StaticClip(String);
    impl ClipboardPort for StaticClip {
        fn write_html_and_text(&self, _html: &str, _plain: &str) {}
        fn read_html(&self) -> Option<String> {
            Some(self.0.clone())
        }
        fn read_text(&self) -> Option<String> {
            None
        }
    }

    // Build external HTML with 10,050 tiny paragraphs (< MAX_DOC_BYTES, > MAX_BLOCKS).
    let mut html = String::with_capacity(110_000);
    for i in 0..10_050 {
        html.push_str("<p>a</p>");
        let _ = i;
    }
    set_clipboard_port_for_test(Rc::new(StaticClip(html)));

    let mut init = sample_init("a1", "sample");
    init.body = "Keep this intact".into();
    let id = open_draft(init, None);
    with_session(id, |s| {
        s.doc.set_selection(DocSelection {
            anchor: DocPos::new(0, 0),
            focus: DocPos::new(0, 4),
        });
    });

    paste_from_clipboard(id, false);
    assert_eq!(
        with_session(id, |s| s.doc.to_plain_text()).unwrap(),
        "Keep this intact",
        "overflowing >10,000-block HTML paste must leave selection and body untouched"
    );
    assert!(
        ui.get_compose_view().status.as_str().contains("too large"),
        "overflowing HTML paste must show a clear error message, got: {}",
        ui.get_compose_view().status
    );
}

#[test]
fn q_cross_account_rich_picture_paste_stages_independent_attachment_and_clears_on_removal() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    struct MemClipboard(RefCell<(Option<String>, Option<String>)>);
    impl ClipboardPort for MemClipboard {
        fn write_html_and_text(&self, html: &str, plain: &str) {
            *self.0.borrow_mut() = (Some(html.to_owned()), Some(plain.to_owned()));
        }
        fn read_html(&self) -> Option<String> {
            self.0.borrow().0.clone()
        }
        fn read_text(&self) -> Option<String> {
            self.0.borrow().1.clone()
        }
    }
    set_clipboard_port_for_test(Rc::new(MemClipboard(RefCell::new((None, None)))));

    let png = tiny_png_bytes();
    let mut init_a = sample_init("acct-src-a", "sample");
    init_a.draft_id = Some("draft-src-a".into());
    init_a.body = "From A ".into();
    let id_a = open_draft(init_a, None);
    let pic_a = attachments::stage_with_id("pic-src-a", "chart.png", png.clone());
    with_session(id_a, |s| s.attaching = 1);
    finish_picture_insert(id_a, Ok(Some(pic_a)));

    // User copies from Account A and intentionally pastes into Account B's draft!
    with_session(id_a, |s| s.doc.select_all());
    copy_to_clipboard(id_a, false);

    let mut init_b = sample_init("acct-dst-b", "sample");
    init_b.to = "bob@example.test".into();
    init_b.body = String::new();
    let id_b = open_draft(init_b, None);
    paste_from_clipboard(id_b, false);

    let (b_files, send_req) = with_session(id_b, |s| {
        let files: Vec<(String, bool, Option<Vec<u8>>)> = s
            .files
            .iter()
            .map(|f| (f.id.clone(), f.picked.is_some(), f.picked.as_ref().map(|p| p.bytes.clone())))
            .collect();
        let (req, _) = s.build_job("send", false, None);
        (files, req)
    })
    .unwrap();

    assert_eq!(b_files.len(), 1, "destination draft must stage its own inline picture");
    assert_ne!(b_files[0].0, "pic-src-a", "destination picture must get a fresh attachment ID");
    assert!(b_files[0].1, "destination picture must own staged Picked bytes");
    assert_eq!(b_files[0].2.as_deref(), Some(png.as_slice()));

    let serialized = serde_json::to_string(&send_req).unwrap();
    assert!(!serialized.contains("acct-src-a"), "must not reference source account: {serialized}");
    assert!(!serialized.contains("draft-src-a"), "must not reference source draft id: {serialized}");
    assert!(!serialized.contains("pic-src-a"), "must not reference source attachment id: {serialized}");

    // Removing Account A must drop its cached rich copy immediately!
    close_account("acct-src-a");
    assert!(RICH_CLIPBOARD.with(|c| c.borrow().is_none()));
    let mut init_c = sample_init("acct-dst-c", "sample");
    init_c.body = String::new();
    let id_c = open_draft(init_c, None);
    paste_from_clipboard(id_c, false);
    assert!(
        with_session(id_c, |s| s.files.is_empty()).unwrap(),
        "removed account's picture bytes must not be pasted after account removal"
    );
}

#[test]
fn c1_confusable_zero_width_bidi_fullwidth_addresses_stay_invalid_across_chips_paste_reply_all_and_reopen() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Arc::new(Store::open(dir.path()).unwrap());
    store.seed().unwrap();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);
    let mut ws = Workspace::new(crate::reader::Reader::manual(), store.accounts().unwrap()).unwrap();
    let acct = ws.current().id.clone();

    // Cache a photo for clean `alice@corp.test` to prove confusable lookalikes NEVER borrow it!
    let png = tiny_png_bytes();
    let decoded = crate::avatar::decode_photo(&png).unwrap();
    ws.apply_avatar(
        &acct,
        "alice@corp.test",
        crate::avatar::ResolvedAvatar::with_photo(
            crate::avatar::AvatarSource::DirectoryPhoto,
            decoded,
            "Alice",
            "alice@corp.test",
        ),
        &ui,
    );

    let confusables = [
        ("zwsp", "a\u{200B}lice@corp.test"),
        ("bidi", "a\u{202E}lice@corp.test"),
        ("fullwidth", "\u{FF41}lice@corp.test"),
    ];

    for (label, bad) in confusables {
        // 1. Typing / pasting into compose pane To field -> invalid chip verbatim, NO photo, Send blocked!
        jobs.borrow_mut().clear();
        let id = open_draft(sample_init(&acct, "sample"), Some(&ws));
        handle_field_edited(id, "to", &format!("{bad}; "));
        refresh_session_with(id, Some(&ws));
        let chips = ui.get_compose_to_chips();
        assert_eq!(chips.row_count(), 1, "{label}: expected 1 chip");
        let chip = chips.row_data(0).unwrap();
        assert_eq!(chip.address.as_str(), bad, "{label}: address must stay verbatim");
        assert!(chip.invalid, "{label}: confusable address must be an invalid chip");
        assert!(!chip.has_avatar_photo, "{label}: confusable address must NOT borrow cached photo");
        handle_action(id, "send", "");
        assert!(jobs.borrow().is_empty(), "{label}: Send must be blocked for confusable address");
        close_all();

        // 2. Reply all on a message containing the confusable address -> stays verbatim invalid chip!
        let msg_id = format!("msg-c1-{label}");
        store
            .ingest(
                &acct,
                &msg_id,
                json!({
                    "folder": ws.current().folders[0].0,
                    "subject": format!("C1 {label}"),
                    "from": {"emailAddress": {"name": "Sender", "address": "sender@corp.test"}},
                    "toRecipients": [{"emailAddress": {"name": "Lookalike", "address": bad}}],
                    "receivedDateTime": "2026-06-01T10:00:00Z",
                    "isRead": true,
                    "body": {"content": "Hi"},
                }),
                &[],
            )
            .unwrap();
        ws.refresh(&ui).unwrap();
        pump_reader(&mut ws, &ui, &store);
        let rows = ui.get_rows();
        let idx = (0..rows.row_count())
            .find(|&i| rows.row_data(i).unwrap().title.as_str().contains(&format!("C1 {label}")))
            .expect("ingested message must appear in Inbox");
        ws.pick(idx, &ui).unwrap();
        pump_reader(&mut ws, &ui, &store);
        ws.command("Reply all", &ui).unwrap();
        let ra_chips = ui.get_compose_to_chips();
        let found_bad = (0..ra_chips.row_count())
            .map(|i| ra_chips.row_data(i).unwrap())
            .find(|c| c.address.as_str().contains(bad));
        let found_clean_alice = (0..ra_chips.row_count())
            .map(|i| ra_chips.row_data(i).unwrap())
            .any(|c| c.address.as_str() == "alice@corp.test");
        assert!(
            found_bad.as_ref().is_some_and(|c| c.invalid && !c.has_avatar_photo),
            "{label}: Reply-all must preserve confusable address verbatim as invalid chip without photo"
        );
        assert!(
            !found_clean_alice,
            "{label}: Reply-all must NEVER silently clean confusable address into alice@corp.test"
        );
        close_all();

        // 3. Reopening a stored draft containing the confusable address -> stays verbatim invalid chip!
        let draft = store
            .store_item(
                &acct,
                "drafts",
                json!({
                    "to": bad,
                    "subject": format!("Draft C1 {label}"),
                    "body": "Body",
                }),
                false,
            )
            .unwrap();
        let _did = crate::store::val(&draft, "/id");
        let folders = ui.get_folders();
        let draft_folder_idx = (0..folders.row_count())
            .find(|&i| folders.row_data(i).unwrap().name.as_str() == "Drafts")
            .unwrap();
        ws.pick_folder(draft_folder_idx, &ui).unwrap();
        pump_reader(&mut ws, &ui, &store);
        let drows = ui.get_rows();
        let d_idx = (0..drows.row_count())
            .find(|&i| drows.row_data(i).unwrap().title.as_str().contains(&format!("Draft C1 {label}")))
            .unwrap();
        ws.pick(d_idx, &ui).unwrap();
        pump_reader(&mut ws, &ui, &store);
        ws.command("Edit", &ui).unwrap();
        pump_reader(&mut ws, &ui, &store);
        let reopen_chips = ui.get_compose_to_chips();
        assert_eq!(reopen_chips.row_count(), 1, "{label}: reopened draft chip count");
        let rc = reopen_chips.row_data(0).unwrap();
        assert_eq!(rc.address.as_str(), bad, "{label}: reopened draft must keep address verbatim");
        assert!(rc.invalid && !rc.has_avatar_photo, "{label}: reopened draft chip must be invalid without photo");
        close_all();

        // Return to Inbox for next iteration.
        ws.pick_folder(0, &ui).unwrap();
        pump_reader(&mut ws, &ui, &store);
    }
}

#[test]
fn r1_removing_invalid_chip_keeps_valid_chip_and_separates_identity_classes() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let confusable = "a\u{200B}lice@example.com";
    let mut init = sample_init("a1", "sample");
    init.to = format!("alice@example.com, {confusable}, bob@example.com");
    let id = open_draft(init, None);

    // Both valid alice@example.com AND invalid a\u{200B}lice@example.com plus bob@example.com must coexist!
    let chips = ui.get_compose_to_chips();
    assert_eq!(chips.row_count(), 3, "valid and invalid look-alike chips must not collide");

    // Removing the INVALID chip must remove ONLY the invalid chip, keeping valid alice@example.com and bob@example.com!
    handle_remove_recipient(id, 0, confusable);
    let after = ui.get_compose_to_chips();
    let remaining: Vec<(String, bool)> = (0..after.row_count())
        .map(|i| {
            let c = after.row_data(i).unwrap();
            (c.address.to_string(), c.invalid)
        })
        .collect();
    assert_eq!(
        remaining,
        vec![
            ("alice@example.com".to_owned(), false),
            ("bob@example.com".to_owned(), false),
        ],
        "removing invalid chip a\\u{{200B}}lice@example.com must NOT remove valid alice@example.com"
    );

    // Conversely, adding the invalid chip back and removing the VALID chip must keep the invalid chip intact!
    with_session(id, |s| {
        s.apply_recipient_input(0, &format!("{confusable};"));
    });
    refresh_session(id);
    assert_eq!(ui.get_compose_to_chips().row_count(), 3);
    handle_remove_recipient(id, 0, "alice@example.com");
    let after_valid_rm = ui.get_compose_to_chips();
    let remaining2: Vec<(String, bool)> = (0..after_valid_rm.row_count())
        .map(|i| {
            let c = after_valid_rm.row_data(i).unwrap();
            (c.address.to_string(), c.invalid)
        })
        .collect();
    assert_eq!(
        remaining2,
        vec![
            ("bob@example.com".to_owned(), false),
            (confusable.to_owned(), true),
        ],
        "removing valid alice@example.com must NOT remove invalid a\\u{{200B}}lice@example.com"
    );

    // Same check on ComposeRecipientState::remove_recipient directly (used by legacy modal / shared helper).
    let mut rstate = crate::compose_recipients::ComposeRecipientState::default();
    let combined = format!("alice@example.com, {confusable}, bob@example.com");
    let next = rstate.remove_recipient(0, &combined, confusable);
    assert!(
        next.contains("alice@example.com") && next.contains("bob@example.com") && !next.contains(confusable),
        "ComposeRecipientState::remove_recipient must keep valid alice@example.com when removing invalid chip, got: {next}"
    );
}

#[test]
fn r3_drafts_between_2mib_and_4mib_remain_editable_and_sendable() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let mut ws = Workspace::new(crate::reader::Reader::manual(), store.accounts().unwrap()).unwrap();
    let acct = ws.current().id.clone();

    // A 2.5 MiB legacy plain-text draft saved by the previous release (within 4 MiB limit).
    let big_body = "A".repeat(2_600_000);
    let stored = store
        .store_item(
            &acct,
            "drafts",
            json!({
                "to": "bob@example.test",
                "subject": "Large 2.5 MiB draft",
                "body": big_body,
            }),
            false,
        )
        .unwrap();
    let stored_id = crate::store::val(&stored, "/id");

    // 1. Reader Query::EditDraft must load the full 2.5 MiB draft.
    let mut pic_job = None;
    let data = crate::reader::read(
        &store,
        crate::reader::Query::EditDraft {
            account: acct.clone(),
            id: stored_id.clone(),
        },
        1,
        &mut pic_job,
        || false,
    )
    .expect("2.5 MiB draft must load via EditDraft");
    let record = match data {
        crate::reader::Data::EditDraft(v) => v,
        _ => panic!("expected EditDraft"),
    };
    assert_eq!(record["body"].as_str().unwrap().len(), 2_600_000);

    // 2. Opening in Workspace Edit must succeed without losing or truncating a single byte!
    ws.refresh(&ui).unwrap();
    pump_reader(&mut ws, &ui, &store);
    let folders = ui.get_folders();
    let draft_idx = (0..folders.row_count())
        .find(|&i| folders.row_data(i).unwrap().name.as_str() == "Drafts")
        .unwrap();
    ws.pick_folder(draft_idx, &ui).unwrap();
    pump_reader(&mut ws, &ui, &store);
    let rows = ui.get_rows();
    let row_idx = (0..rows.row_count())
        .find(|&i| rows.row_data(i).unwrap().title.as_str().contains("Large 2.5 MiB draft"))
        .unwrap();
    ws.pick(row_idx, &ui).unwrap();
    pump_reader(&mut ws, &ui, &store);

    ws.command("Edit", &ui)
        .expect("Edit on a 2.5 MiB draft must succeed");
    pump_reader(&mut ws, &ui, &store);

    let sid = SESSIONS
        .with(|s| {
            s.borrow()
                .iter()
                .find(|d| d.draft_id.as_deref() == Some(stored_id.as_str()))
                .map(|d| d.id)
        })
        .expect("2.5 MiB draft must open in compose pane");

    // 3. Edit the draft, save through the real trigger_save + jobs::execute + on_job_done path,
    //    reopen via EditDraft, and send through handle_action("send") + jobs::execute!
    with_session(sid, |s| {
        s.doc.move_doc_end(false);
        s.doc.try_insert_text(" TAIL").expect("appending to 2.5 MiB draft must succeed");
        s.mark_dirty();
    });
    trigger_save(sid, false);
    let (_, _, save_req, _, _) = jobs.borrow_mut().remove(0);
    let saved = crate::jobs::execute(&store, &acct, save_req)
        .expect("saving edited 2.5 MiB draft must succeed");
    assert!(saved["error"].is_null(), "save error: {saved}");
    on_job_done(sid, "draft", false, Ok(saved));

    let data2 = crate::reader::read(
        &store,
        crate::reader::Query::EditDraft {
            account: acct.clone(),
            id: stored_id.clone(),
        },
        2,
        &mut pic_job,
        || false,
    )
    .expect("re-saved 2.5 MiB richDoc draft must reopen cleanly via EditDraft");
    let rec2 = match data2 {
        crate::reader::Data::EditDraft(v) => v,
        _ => panic!("expected EditDraft"),
    };
    let reopened_doc = crate::rich_editor::RichDocument::try_open_from_draft(
        rec2["editorText"].as_str().unwrap_or(""),
        &rec2,
    )
    .expect("re-saved 2.5 MiB richDoc must open in RichDocument");
    assert_eq!(reopened_doc.to_plain_text().len(), 2_600_005);
    assert!(reopened_doc.to_plain_text().ends_with(" TAIL"));

    handle_action(sid, "send", "");
    let (_, _, send_req, _, _) = jobs.borrow_mut().remove(0);
    let sent = crate::jobs::execute(&store, &acct, send_req)
        .expect("sending edited 2.5 MiB draft must succeed");
    assert!(sent["error"].is_null(), "send error: {sent}");
    on_job_done(sid, "send", false, Ok(sent));
}

#[test]
fn r5_removing_account_b_removes_it_from_surviving_session_a_from_choices() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let mut init_a = sample_init("acct-a", "sample");
    init_a.account_label = "a@example.test".into();
    init_a.accounts = vec![
        ComposeAccountChoice {
            shared: vec![],
            alias_names: Default::default(),
            work: false,
            senders: vec![],
            id: "acct-a".into(),
            email: "a@example.test".into(),
            label: "a@example.test".into(),
            provider: "sample".into(),
            signature: crate::signature::Signature::default(),
        },
        ComposeAccountChoice {
            shared: vec![],
            alias_names: Default::default(),
            work: false,
            senders: vec![],
            id: "acct-b".into(),
            email: "b@example.test".into(),
            label: "b@example.test".into(),
            provider: "sample".into(),
            signature: crate::signature::Signature::default(),
        },
    ];
    init_a.can_switch_account = true;
    let id_a = open_draft(init_a, None);

    // Before removing B, session A sees [A, B] in From.
    assert_eq!(ui.get_compose_account_choices().row_count(), 2);
    assert!(ui.get_compose_view().can_switch_account);

    // Remove account B while session A stays open on A.
    assert!(begin_account_removal("acct-b"));
    finish_account_removal("acct-b", true);

    // Session A must survive on account A, with B completely gone from its From list!
    assert_eq!(open_draft_count(), 1, "session on A must survive removal of B");
    let (acct, ids, can_switch) = with_session(id_a, |s| {
        (
            s.account.clone(),
            s.accounts.iter().map(|a| a.id.clone()).collect::<Vec<_>>(),
            s.can_switch_account,
        )
    })
    .unwrap();
    assert_eq!(acct, "acct-a", "surviving session must remain on account A");
    assert_eq!(
        ids,
        vec!["acct-a".to_owned()],
        "removed account B must be stripped from surviving session A's accounts"
    );
    assert!(!can_switch, "with only account A left, can_switch_account must be false");

    // UI account dropdown on A must also be refreshed without B.
    let ui_accts: Vec<String> = (0..ui.get_compose_account_choices().row_count())
        .map(|i| ui.get_compose_account_choices().row_data(i).unwrap().to_string())
        .collect();
    assert_eq!(
        ui_accts,
        vec!["a@example.test".to_owned()],
        "UI compose_account_choices must drop removed account B"
    );
    assert!(!ui.get_compose_view().can_switch_account);

    // Attempting to switch From to index 1 (formerly B) must fail and keep session on A.
    let switched = with_session(id_a, |s| s.switch_account(1)).unwrap();
    assert!(!switched, "switching From to removed account B must be refused");
    assert_eq!(with_session(id_a, |s| s.account.clone()).unwrap(), "acct-a");
}

#[test]
fn r7_pasting_tab_terminated_address_stays_invalid_while_newline_list_splits() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    // 1. Pasting "alice@example.com\t;" MUST NOT silently trim '\t'; it must stay invalid and block Send!
    let id = open_draft(sample_init("a1", "sample"), None);
    with_session(id, |s| {
        s.apply_recipient_input(0, "alice@example.com\t;");
    });
    refresh_session(id);
    let chips = ui.get_compose_to_chips();
    assert_eq!(chips.row_count(), 1, "tab-suffixed token must appear as a chip");
    let chip = chips.row_data(0).unwrap();
    assert!(
        chip.invalid,
        "alice@example.com\\t; must stay an INVALID chip instead of trimming the tab"
    );
    assert!(
        chip.address.as_str().contains('\t'),
        "invalid chip must preserve the tab character verbatim, got {:?}",
        chip.address.as_str()
    );
    // Sending must be blocked!
    handle_action(id, "send", "");
    assert!(
        jobs.borrow().is_empty(),
        "draft with tab-suffixed invalid chip must block Send"
    );
    close_all();

    // 2. Pasting a newline-separated list of valid addresses must still split cleanly into valid chips!
    let id2 = open_draft(sample_init("a1", "sample"), None);
    with_session(id2, |s| {
        s.apply_recipient_input(0, "alice@example.com\nbob@example.com\r\ncarol@example.com\n");
    });
    refresh_session(id2);
    let chips2 = ui.get_compose_to_chips();
    let got: Vec<(String, bool)> = (0..chips2.row_count())
        .map(|i| {
            let c = chips2.row_data(i).unwrap();
            (c.address.to_string(), c.invalid)
        })
        .collect();
    assert_eq!(
        got,
        vec![
            ("alice@example.com".to_owned(), false),
            ("bob@example.com".to_owned(), false),
            ("carol@example.com".to_owned(), false),
        ],
        "pasting a newline-separated list must split into valid chips"
    );
    // And mime::recipients directly must reject trailing tab too.
    assert!(
        crate::provider::mime::recipients("alice@example.com\t").is_err(),
        "mime::recipients must reject trailing tab"
    );
}

#[test]
fn t4_every_saved_draft_near_limit_with_lists_quotes_pictures_and_formatting_reopens_identical() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let acct = store.accounts().unwrap()[0].id.clone();
    let mut pic_job = None;

    // Case 1: Near-4 MiB document with numbered lists + quoteText whose derived `body`
    //         exceeds 4 MiB even though the editable richDoc is within 4 MiB!
    let mut list_doc = RichDocument::new();
    let line = "x".repeat(400);
    // 10,000 blocks * 400 bytes + 9,999 separators = 4,009,999 bytes (< 4,194,304 = 4 MiB),
    // while numbered list prefixes ("1. " .. "10000. ") + 250 KiB quoteText push derived `body` > 4.3 MiB!
    let mut raw_text = String::with_capacity(4_010_000);
    for i in 0..10_000 {
        if i > 0 {
            raw_text.push('\n');
        }
        raw_text.push_str(&line);
    }
    list_doc.try_insert_text(&raw_text).unwrap();
    list_doc.select_all();
    list_doc.toggle_list(crate::rich_editor::BlockKind::NumberedItem);
    assert!(list_doc.total_bytes() <= crate::rich_editor::MAX_DOC_BYTES);

    let mut draft1 = json!({
        "to": "bob@example.test",
        "subject": "T4 list + quote near limit",
        "quoteText": "Q".repeat(250_000),
        "quoteHtml": format!("<p>{}</p>", "Q".repeat(250_000)),
        "quoted": true,
    });
    list_doc.save_to_draft(&mut draft1);
    crate::compose::finish(&mut draft1).expect("T4: saving near-limit list+quote draft must succeed");
    assert!(
        draft1["body"].as_str().unwrap().len() > crate::rich_editor::MAX_DOC_BYTES,
        "test setup: derived body must exceed 4 MiB so we actually test the derived-text bug"
    );
    let stored1 = store.store_item(&acct, "drafts", draft1, false).unwrap();
    let id1 = crate::store::val(&stored1, "/id");

    // Reopen through the REAL reader::Query::EditDraft entry point -> MUST succeed and match identically!
    let reopened1 = crate::reader::read(
        &store,
        crate::reader::Query::EditDraft {
            account: acct.clone(),
            id: id1,
        },
        1,
        &mut pic_job,
        || false,
    )
    .expect("T4: any draft Save accepts must reopen cleanly through reader::Query::EditDraft");
    let rec1 = match reopened1 {
        crate::reader::Data::EditDraft(v) => v,
        _ => panic!("expected EditDraft"),
    };
    let doc1_back = RichDocument::try_open_from_draft(
        rec1["editorText"].as_str().unwrap_or(""),
        &rec1,
    )
    .expect("T4: reopened near-limit list+quote draft must open in RichDocument");
    assert_eq!(doc1_back.to_plain_text(), list_doc.to_plain_text());

    // Case 2: Near-4 MiB document with inline pictures (\u{FFFC} -> "[Picture]" expands editorText > 4 MiB).
    let mut pic_doc = RichDocument::new();
    let base_pad = "p".repeat(crate::rich_editor::MAX_DOC_BYTES - 120);
    pic_doc.try_insert_text(&base_pad).unwrap();
    let mut atts = Vec::new();
    for i in 0..30 {
        let pid = format!("t4-pic-{i}");
        pic_doc.try_insert_picture(&pid, "img", Some(10), Some(10)).unwrap();
        atts.push(json!({
            "fileId": pid,
            "name": format!("p{i}.png"),
            "isInline": true,
            "contentId": format!("{pid}@bareed"),
            "contentBytes": base64::Engine::encode(&base64::engine::general_purpose::STANDARD, tiny_png_bytes()),
        }));
    }
    let mut draft2 = json!({
        "to": "bob@example.test",
        "subject": "T4 pictures near limit",
        "attachments": atts,
    });
    pic_doc.save_to_draft(&mut draft2);
    crate::compose::finish(&mut draft2).expect("T4: saving near-limit inline pictures draft must succeed");
    assert!(
        draft2["editorText"].as_str().unwrap().len() > crate::rich_editor::MAX_DOC_BYTES,
        "test setup: derived editorText with [Picture] markers must exceed 4 MiB"
    );
    let stored2 = store.store_item(&acct, "drafts", draft2, false).unwrap();
    let id2 = crate::store::val(&stored2, "/id");
    let reopened2 = crate::reader::read(
        &store,
        crate::reader::Query::EditDraft {
            account: acct.clone(),
            id: id2,
        },
        2,
        &mut pic_job,
        || false,
    )
    .expect("T4: near-limit draft with inline pictures must reopen cleanly");
    let rec2 = match reopened2 {
        crate::reader::Data::EditDraft(v) => v,
        _ => panic!("expected EditDraft"),
    };
    let doc2_back = RichDocument::try_open_from_draft(
        rec2["editorText"].as_str().unwrap_or(""),
        &rec2,
    )
    .expect("T4: reopened inline pictures draft must open identically");
    assert_eq!(doc2_back.pictures(), pic_doc.pictures());
    assert_eq!(doc2_back.to_plain_text(), pic_doc.to_plain_text());

    // Case 3: A richDoc whose JSON exceeds 16 MiB must be refused at SAVE time (compose::finish),
    //         so Save never accepts a draft that EditDraft cannot reopen!
    let huge_spans: Vec<Value> = (0..180_000)
        .map(|i| {
            json!({
                "start": i,
                "end": i + 1,
                "style": {
                    "bold": true,
                    "fontFamily": "Times New Roman",
                    "link": "https://example.test/very-long-link-path-for-json-cap-check"
                }
            })
        })
        .collect();
    let mut draft3 = json!({
        "to": "bob@example.test",
        "subject": "T4 huge richDoc JSON",
        "richDoc": {
            "version": 1,
            "plainTextMode": false,
            "blocks": [{"text": "a".repeat(180_000), "spans": huge_spans}]
        }
    });
    assert!(
        serde_json::to_string(&draft3["richDoc"]).unwrap().len() > (16 << 20),
        "test setup: richDoc JSON must exceed 16 MiB"
    );
    assert!(
        crate::compose::finish(&mut draft3).is_err(),
        "T4: Save (compose::finish) must refuse richDoc JSON exceeding the 16 MiB cap"
    );
}

#[test]
fn t5_spelling_replacement_respects_size_limit_and_reports_refusal() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    let id = open_draft(sample_init("a1", "sample"), None);
    with_session(id, |s| {
        s.doc.select_all();
        s.doc.backspace();
        let pad = crate::rich_editor::MAX_DOC_BYTES - 4;
        s.doc.try_insert_text(&format!("wrng{}", "a".repeat(pad))).unwrap();
        assert_eq!(s.doc.total_bytes(), crate::rich_editor::MAX_DOC_BYTES);
        let rev = s.doc.revision();
        s.active_spell = Some((
            crate::rich_editor::layout::SpellHitRect {
                block: 0,
                start: 0,
                end: 4,
                word: "wrng".into(),
                x: 0.0,
                y: 0.0,
                w: 30.0,
                h: 16.0,
            },
            rev,
            vec!["muchlongerword".into()],
        ));
    });

    handle_apply_spell(id, "muchlongerword");

    let (bytes, starts_wrng, status) = with_session(id, |s| {
        (
            s.doc.total_bytes(),
            s.doc.to_plain_text().starts_with("wrng"),
            s.status.clone(),
        )
    })
    .unwrap();
    assert!(
        bytes <= crate::rich_editor::MAX_DOC_BYTES,
        "T5: spelling replacement must never push document past MAX_DOC_BYTES ({bytes})"
    );
    assert!(starts_wrng, "T5: refused spelling replacement must leave original word untouched");
    assert!(
        !status.is_empty(),
        "T5: refused spelling replacement must tell the user in session status"
    );
}

#[test]
fn t6_legacy_crlf_draft_preserves_formatting_and_inline_pictures_through_edit_save_reopen_send() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    let mut ws = Workspace::new(crate::reader::Reader::manual(), store.accounts().unwrap()).unwrap();
    let acct = ws.current().id.clone();

    // Legacy draft with Windows CRLF line endings, Bold span, and inline Picture span.
    let editor_text = "Intro\r\n[Picture]\r\nImportant";
    let pic_start = editor_text.find("[Picture]").unwrap();
    let pic_end = pic_start + "[Picture]".len();
    let bold_start = editor_text.find("Important").unwrap();
    let bold_end = bold_start + "Important".len();
    let pic_id = "legacy-crlf-pic";
    let png_b64 = base64::Engine::encode(
        &base64::engine::general_purpose::STANDARD,
        tiny_png_bytes(),
    );

    let stored = store
        .store_item(
            &acct,
            "drafts",
            json!({
                "to": "bob@example.test",
                "subject": "T6 CRLF legacy draft",
                "body": editor_text,
                "editorText": editor_text,
                "formats": [
                    {"start": pic_start, "end": pic_end, "style": "Picture", "value": pic_id},
                    {"start": bold_start, "end": bold_end, "style": "Bold", "value": ""}
                ],
                "attachments": [{
                    "fileId": pic_id,
                    "name": "photo.png",
                    "contentType": "image/png",
                    "size": tiny_png_bytes().len(),
                    "isInline": true,
                    "contentId": format!("{pic_id}@bareed"),
                    "contentBytes": png_b64,
                }]
            }),
            false,
        )
        .unwrap();
    let stored_id = crate::store::val(&stored, "/id");

    // 1. Open via real Workspace Edit -> Query::EditDraft.
    ws.refresh(&ui).unwrap();
    pump_reader(&mut ws, &ui, &store);
    let folders = ui.get_folders();
    let draft_idx = (0..folders.row_count())
        .find(|&i| folders.row_data(i).unwrap().name.as_str() == "Drafts")
        .unwrap();
    ws.pick_folder(draft_idx, &ui).unwrap();
    pump_reader(&mut ws, &ui, &store);
    let rows = ui.get_rows();
    let row_idx = (0..rows.row_count())
        .find(|&i| rows.row_data(i).unwrap().title.as_str().contains("T6 CRLF legacy draft"))
        .unwrap();
    ws.pick(row_idx, &ui).unwrap();
    pump_reader(&mut ws, &ui, &store);

    ws.command("Edit", &ui).unwrap();
    pump_reader(&mut ws, &ui, &store);
    let sid = SESSIONS
        .with(|s| {
            s.borrow()
                .iter()
                .find(|d| d.draft_id.as_deref() == Some(stored_id.as_str()))
                .map(|d| d.id)
        })
        .expect("T6 draft must open");

    let (pics_on_open, html_on_open) = with_session(sid, |s| {
        (s.doc.pictures(), s.doc.to_html().unwrap())
    })
    .unwrap();
    assert_eq!(
        pics_on_open,
        vec![pic_id.to_owned()],
        "T6: CRLF legacy draft must preserve inline picture on open"
    );
    assert!(
        html_on_open.contains("<b>Important</b>"),
        "T6: CRLF legacy draft must preserve Bold formatting on open, got: {html_on_open}"
    );

    // 2. Edit, save via real jobs::execute, close, reopen, and send!
    with_session(sid, |s| {
        s.doc.move_doc_end(false);
        s.doc.try_insert_text(" edited").unwrap();
        s.mark_dirty();
    });
    trigger_save(sid, false);
    let (_, _, save_req, _, _) = jobs.borrow_mut().remove(0);
    let saved = crate::jobs::execute(&store, &acct, save_req).unwrap();
    assert!(saved["error"].is_null(), "save error: {saved}");
    on_job_done(sid, "draft", false, Ok(saved));
    close_all();

    // 3. Reopen saved draft and verify picture + bold formatting survived.
    ws.pick(row_idx, &ui).unwrap();
    pump_reader(&mut ws, &ui, &store);
    ws.command("Edit", &ui).unwrap();
    pump_reader(&mut ws, &ui, &store);
    let sid2 = SESSIONS
        .with(|s| {
            s.borrow()
                .iter()
                .find(|d| d.draft_id.as_deref() == Some(stored_id.as_str()))
                .map(|d| d.id)
        })
        .expect("T6 draft must reopen after save");
    let (pics_reopen, html_reopen) = with_session(sid2, |s| {
        (s.doc.pictures(), s.doc.to_html().unwrap())
    })
    .unwrap();
    assert_eq!(pics_reopen, vec![pic_id.to_owned()]);
    assert!(html_reopen.contains("<b>Important edited</b>"), "{html_reopen}");
    assert!(html_reopen.contains(&format!("cid:{pic_id}@bareed")), "{html_reopen}");

    // 4. Send through real jobs::execute and confirm picture + formatting survived into Sent!
    handle_action(sid2, "send", "");
    let (_, _, send_req, _, _) = jobs.borrow_mut().remove(0);
    let sent = crate::jobs::execute(&store, &acct, send_req).unwrap();
    assert!(sent["error"].is_null(), "send error: {sent}");
    let mut cfg = store.config(&acct).unwrap();
    let sent_folder = Store::folder_with_role(&mut cfg, "sent").unwrap_or_else(|| "Sent".into());
    let sent_ids = store.folder_message_ids(&acct, &sent_folder).unwrap();
    let sent_msg = sent_ids
        .iter()
        .filter_map(|mid| store.record(&acct, "Mail", mid).ok())
        .find(|m| crate::store::val(m, "/subject") == "T6 CRLF legacy draft")
        .expect("sent message must appear in Sent folder");
    let sent_html = sent_msg["pictureHtml"]
        .as_str()
        .filter(|s| !s.is_empty())
        .or_else(|| sent_msg["html"].as_str())
        .unwrap_or("");
    assert!(
        sent_html.contains(&format!("cid:{pic_id}@bareed")),
        "T6: sent message must keep inline picture cid, got html={sent_html:?}"
    );
    assert!(
        sent_html.contains("<b>Important edited</b>"),
        "T6: sent message must keep bold formatting, got html={sent_html:?}"
    );
    let sent_atts = sent_msg["attachments"].as_array().expect("sent attachments");
    assert!(
        sent_atts.iter().any(|a| a["contentId"] == format!("{pic_id}@bareed")),
        "T6: sent message must carry the inline picture attachment bytes"
    );
}

#[test]
fn t9_live_recipient_input_with_tab_blocks_send_without_trimming() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, jobs, _statuses) = install_controlled_host(&ui);

    let id = open_draft(sample_init("a1", "sample"), None);
    // Live recipient text (no trailing ';' or ',') with a tab must STILL be flagged invalid!
    with_session(id, |s| {
        s.apply_recipient_input(0, "alice@example.com\t");
    });
    assert!(
        with_session(id, |s| s.has_invalid_recipients()).unwrap(),
        "T9: live recipient input ending in \\t must report has_invalid_recipients() == true"
    );
    handle_action(id, "send", "");
    assert!(
        jobs.borrow().is_empty(),
        "T9: Send must be blocked when live recipient input contains a tab"
    );
}

#[test]
fn x6_hidden_invalid_cc_or_bcc_expands_cc_bcc_row() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let (_guard, _jobs, _statuses) = install_controlled_host(&ui);

    // Draft with only a tab in Cc (invalid hidden value): show_cc_bcc MUST be true so it's visible!
    let mut init_cc = sample_init("a1", "sample");
    init_cc.cc = "\t".into();
    let id1 = open_draft(init_cc, None);
    assert!(
        with_session(id1, |s| s.show_cc_bcc).unwrap(),
        "X6: draft with tab-only Cc must expand Cc/Bcc row so hidden invalid value is visible"
    );
    assert!(ui.get_compose_view().show_cc_bcc);
    close_all();

    // Same for Bcc with spaces + tab!
    let mut init_bcc = sample_init("a1", "sample");
    init_bcc.bcc = " \t ".into();
    let id2 = open_draft(init_bcc, None);
    assert!(
        with_session(id2, |s| s.show_cc_bcc).unwrap(),
        "X6: draft with spaces+tab Bcc must expand Cc/Bcc row so hidden invalid value is visible"
    );
    assert!(ui.get_compose_view().show_cc_bcc);
}

#[test]
fn ctrl_k_check_names_resolves_disambiguates_and_reports_unresolved() {
    use crate::send_guard::NameCandidate;

    let _lock = lock_ui_test();
    ensure_headless_slint();
    let ui = Desktop::new().unwrap();
    let mut cb = ComposeHostCallbacks::simple(Rc::new(|_, _, _, _, _| {}));
    cb.check_names = Rc::new(|_acct, token| match token.to_lowercase().as_str() {
        "nina" => vec![NameCandidate {
            display_name: "Nina Novak".into(),
            email: "nina.novak@example.com".into(),
        }],
        "alex" => vec![
            NameCandidate {
                display_name: "Alex Alpha".into(),
                email: "alex.alpha@example.com".into(),
            },
            NameCandidate {
                display_name: "Alex Beta".into(),
                email: "alex.beta@example.com".into(),
            },
        ],
        _ => Vec::new(),
    });
    install(&ui, cb);
    let _guard = HostGuard;
    let id = open_draft(sample_init("a1", "outlook"), None);

    // 1. Single exact match resolves immediately to a committed chip.
    with_session(id, |s| {
        s.recipients.focused_field = 0;
        s.recipient_inputs[0] = "Nina".into();
    });
    assert!(handle_recipient_key(id, 0, "k", true, false, false));
    with_session(id, |s| {
        assert_eq!(
            s.committed_recipients[0],
            vec!["Nina Novak <nina.novak@example.com>"]
        );
        assert!(s.recipient_inputs[0].is_empty());
        assert!(s.status.is_empty());
    });

    // 2. Multiple matches open the disambiguation picker with full addresses.
    with_session(id, |s| {
        s.recipients.focused_field = 0;
        s.recipient_inputs[0] = "Alex".into();
    });
    assert!(handle_recipient_key(id, 0, "k", true, false, false));
    with_session(id, |s| {
        assert_eq!(s.recipient_inputs[0], "Alex");
        assert_eq!(s.recipients.autocomplete_field, 0);
        assert_eq!(s.recipients.autocomplete_candidates.len(), 2);
        assert_eq!(s.recipients.autocomplete_index, 0);
        assert!(s.status.is_empty());
    });

    // 3. Unresolved token stays in input and sets localized error (EN + AR).
    with_session(id, |s| {
        s.recipients.focused_field = 0;
        s.recipient_inputs[0] = "UnknownPerson".into();
    });
    assert!(handle_recipient_key(id, 0, "k", true, false, false));
    with_session(id, |s| {
        assert_eq!(s.recipient_inputs[0], "UnknownPerson");
        assert!(s.status.contains("Could not resolve recipient"));
    });

    drop(_lock);
    let _ar = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    assert!(handle_recipient_key(id, 0, "k", true, false, false));
    with_session(id, |s| {
        assert!(s.status.contains("تعذّر التعرّف على المستلم"));
    });
}

#[test]
fn delivery_keyboard_and_arabic_draft_options() {
    use slint::platform::WindowEvent;
    use i_slint_backend_testing::ElementHandle;
    let _lock = lock_ui_test();
    ensure_headless_slint();
    for rtl in [false, true] {
        if rtl {
            crate::i18n::set_lang(crate::i18n::Lang::Ar);
        }
        let ui = Desktop::new().unwrap();
        crate::i18n::apply_ui_lang(&ui);
        let (_guard, _, _) = install_controlled_host(&ui);
        let mut init = sample_init("a1", "imap");
        init.default_rtl = rtl;
        init.accounts[0].senders = vec!["a1@example.test".into(), "team2@example.test".into()];
        let id = open_draft(init, None);
        pop_out_session(id);
        let win = draft_window(id);
        win.window().set_size(slint::PhysicalSize::new(900, 800));
        win.show().unwrap();
        slint::platform::update_timers_and_animations();
        for text in [char::from(Key::Control), char::from(Key::Shift), 'd'] {
            win.window().dispatch_event(WindowEvent::KeyPressed { text: text.to_string().into() });
        }
        for text in ['d', char::from(Key::Shift), char::from(Key::Control)] {
            win.window().dispatch_event(WindowEvent::KeyReleased { text: text.to_string().into() });
        }
        slint::platform::update_timers_and_animations();
        let label = i18n::tr("Reply-To for this message");
        if rtl { assert!(label.contains("الرد")); }
        assert!(ElementHandle::find_by_accessible_label(&win, label).next().is_some());
        assert!(ElementHandle::find_by_accessible_label(&win, i18n::tr("Message protection")).next().is_some());
        handle_field_edited(id, "mailProtection", "4");
        handle_field_edited(id, "deliveryFrom", "1");
        handle_field_edited(id, "messageReplyTo", "reply3@example.test");
        handle_field_edited(id, "messageImportance", "1");
        handle_field_edited(id, "messageSensitivity", "2");
        handle_field_edited(id, "isReadReceiptRequested", "1");
        let job = with_session(id, |s| s.build_job("send", false, None).0).unwrap();
        assert_eq!(job["body"]["mailProtection"], "pgp-encrypt");
        assert_eq!(job["body"]["deliveryFrom"], "team2@example.test");
        assert_eq!(job["body"]["messageReplyTo"], "reply3@example.test");
        assert_eq!(job["body"]["messageImportance"], "high");
        assert_eq!(job["body"]["messageSensitivity"], "Private");
        assert_eq!(job["body"]["isReadReceiptRequested"], true);
    }
}

#[test]
fn reusable_reply_survives_reopening_and_mime_rendering() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    let dir = tempfile::tempdir().unwrap();
    let store = Store::open(dir.path()).unwrap();
    store.seed().unwrap();
    store
        .compose_templates("sample", Some(("Greeting", Some("Hello"))))
        .unwrap();
    store
        .compose_templates("sample", Some(("Greeting", Some("مرحبا"))))
        .unwrap();
    let saved = store.compose_templates("sample", None).unwrap();
    assert_eq!(saved.len(), 1);
    let mut session = DraftSession::from_init(1, sample_init("sample", "sample"));
    session.doc = RichDocument::new();
    session.doc.try_paste_plain(&saved["Greeting"]).unwrap();
    session.has_quote = true;
    session.edit_quote("First\nLast").unwrap();
    session
        .doc
        .accessible_set_selection("مرحبا\n\n> First".len(), "مرحبا\n\n> First".len());
    session.doc.try_insert_text("\nReply").unwrap();
    let picked = crate::jobs::pick_message(&store, "sample", "1").unwrap();
    session.files.push(SessionFile {
        id: picked.id.clone(),
        name: picked.name.clone(),
        size: picked.bytes.len() as u64,
        kind: AttachmentKind::Regular,
        picked: Some(picked.clone()),
        raw_bytes: None,
        preview: None,
    });
    let saved =
        crate::jobs::execute(&store, "sample", session.build_job("draft", false, None).0).unwrap();
    let mut draft = store
        .record("sample", "drafts", saved["id"].as_str().unwrap())
        .unwrap();
    assert_eq!(draft["attachments"][0]["contentType"], "message/rfc822");
    use base64::Engine;
    assert_eq!(
        base64::engine::general_purpose::STANDARD
            .decode(draft["attachments"][0]["contentBytes"].as_str().unwrap())
            .unwrap(),
        picked.bytes
    );
    draft["to"] = json!("to@example.test");
    let wire = crate::provider::mime::build("from@example.test", &draft).unwrap();
    assert!(String::from_utf8_lossy(&wire)
        .to_ascii_lowercase()
        .contains("message/rfc822"));
    let received = crate::provider::mime::read(&wire, chrono::Utc::now().fixed_offset());
    let body = crate::store::val(&received, "/body/content");
    for part in ["مرحبا", "First", "Reply", "Last"] {
        assert!(body.contains(part));
    }
    let reopened =
        RichDocument::try_open_from_draft(draft["editorText"].as_str().unwrap(), &draft).unwrap();
    assert_eq!(reopened.to_plain_text(), "مرحبا\n\n> First\nReply\n> Last");
    assert_eq!(draft["quoted"], false);
    assert!(store
        .compose_templates("sample", Some(("Greeting", None)))
        .unwrap()
        .is_empty());
}

#[test]
fn onedrive_review_keyboard_cancel_and_rtl_do_not_send() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::{WindowEvent, update_timers_and_animations};
    let _lock = lock_ui_test();
    ensure_headless_slint();
    for rtl in [false, true] {
        if rtl {
            i18n::set_lang(i18n::Lang::Ar);
        }
        let ui = empty_clicks::desktop();
        i18n::apply_ui_lang(&ui);
        let (_guard, jobs, _) = install_controlled_host(&ui);
        let mut init = sample_init("a1", "outlook");
        init.default_rtl = rtl;
        init.to = "person@example.test".into();
        let id = open_draft(init, None);
        pop_out_session(id);
        let win = draft_window(id);
        win.window().set_size(slint::PhysicalSize::new(800, 700));
        win.show().unwrap();
        let token = with_session(id, mail_tools::review_for_test).unwrap();
        refresh_session(id);
        update_timers_and_animations();
        let button = |label| {
            ElementHandle::find_by_accessible_label(&win, i18n::tr(label))
                .find(|e| e.size().width > 0.)
                .unwrap()
        };
        let cancel = button("Cancel");
        let share = button("Upload and share");
        assert_eq!(
            cancel.absolute_position().x > share.absolute_position().x,
            rtl
        );
        for key in [Key::Tab, Key::Tab, Key::Backtab, Key::Escape] {
            win.window()
                .dispatch_event(WindowEvent::KeyPressed { text: key.into() });
            win.window()
                .dispatch_event(WindowEvent::KeyReleased { text: key.into() });
            update_timers_and_animations();
        }
        assert!(token.load(std::sync::atomic::Ordering::Acquire));
        assert!(with_session(id, |s| !s.is_locked()).unwrap());
        assert!(jobs.borrow().is_empty());
    }
}

#[test]
fn explicit_from_change_preserves_the_source_for_quotes_and_forwarded_files() {
    let _lock = lock_ui_test();
    ensure_headless_slint();
    for key in ["replySource", "forwardSource", "attachedMessage"] {
        let mut init = sample_init("receiving", "imap");
        init.draft_base = json!({"quoteSource":"original"});
        init.draft_base[key] = json!("original");
        let mut session = DraftSession::from_init(1, init);
        assert!(session.switch_account(1));
        let (job, _) = session.build_job("draft", false, None);
        assert_eq!(session.account, "acct2");
        assert_eq!(job["sourceAccount"], "receiving");
        assert_eq!(job["body"][key], "original");
        assert!(session.switch_account(0));
        let (job, _) = session.build_job("send", false, None);
        assert!(job["sourceAccount"].is_null());
    }
}
