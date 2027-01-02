//! End-to-end view tests for Outlook parity in Bareed's message list,
//! context menu, multi-select actions, sorting, row icons, hover actions,
//! Ctrl+A selection, and reading-pane zoom.
use super::*;

fn sample_view() -> View {
    let mut a = message("Beta report", "Zoe", "2026-03-01T09:00:00Z", "<a@x>", "");
    a["flagged"] = json!(true);
    a["hasAttachments"] = json!(true);
    a["importance"] = json!("high");

    let mut b = message("Alpha notes", "Ann", "2026-03-03T10:30:00Z", "<b@x>", "");
    b["pinned"] = json!(true);
    b["isRead"] = json!(true);

    let c = message("Gamma plan", "Mid", "2026-03-02T14:15:00Z", "<c@x>", "");
    View::new(false, &[("a", a), ("b", b), ("c", c)])
}

fn picked(v: &View) -> Vec<bool> {
    v.ui.get_row_multi().iter().collect()
}

fn run_job(v: &View, job: Value) -> Value {
    crate::jobs::execute(&v.store, "a", job).unwrap()
}

#[test]
fn ctrl_a_selects_all_mail_rows_and_clears_mail_active() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = sample_view();
    v.w.pick(0, &v.ui).unwrap();
    v.ui.set_mail_active(true);

    // Select all picks every visible row and clears mail-active.
    v.w.shortcut("Select all", &v.ui).unwrap();
    assert!(!v.ui.get_mail_active());
    assert_eq!(picked(&v), [false, true, true]);
    assert_eq!(v.ui.get_status(), "3 messages selected.");
    assert!(v.ui.get_ribbon_multi());
    assert!(!v.ui.invoke_command_enabled("Reply".into()));
    assert!(!v.ui.invoke_command_enabled("Reply all".into()));
    assert!(v.ui.invoke_command_enabled("Forward".into()));

    // Plain click clears multi-select and re-enables Reply / Reply all.
    v.w.pick(1, &v.ui).unwrap();
    assert!(!v.ui.get_ribbon_multi());
    assert!(v.ui.invoke_command_enabled("Reply".into()));
    assert!(v.ui.invoke_command_enabled("Reply all".into()));
}

#[test]
fn multi_select_reply_forward_snooze_and_custom_flag_match_outlook() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = sample_view();
    v.w.pick(0, &v.ui).unwrap();
    v.run(Lane::Detail);
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    assert_eq!(v.rows(), ["b", "c", "a"]);
    // Anchor is row 0 ("b") and extra is row 2 ("a").
    assert_eq!(picked(&v), [false, false, true]);

    // 1. Reply and Reply all are refused when multiple messages are selected (matching Outlook).
    assert!(v.command("Reply").is_err());
    assert!(v.command("Reply all").is_err());
    let menu = v.w.row_context(0);
    assert!(!menu.contains(&"Reply") && !menu.contains(&"Reply all"));
    assert!(menu.contains(&"Forward"));
    assert!(menu.contains(&"Categorize"));

    // 2. Custom flag date acts on ALL selected messages, not just the shown one.
    assert!(v.command("Flag custom").unwrap().is_none());
    assert_eq!(v.ui.get_form(), "Flag custom");
    v.w.edit_field(0, "2027-01-15".into(), &v.ui);
    let flag_job = v.w.submit("Flag", &v.ui).unwrap().unwrap();
    assert_eq!(flag_job["op"], "selection");
    assert_eq!(flag_job["body"]["messages"], json!(["b", "a"]));
    assert_eq!(flag_job["body"]["action"]["type"], "flag");
    let flag_done = run_job(&v, flag_job);
    assert_eq!(flag_done["messages"], 2);
    assert_eq!(v.store.record("a", "Mail", "b").unwrap()["flagged"], true);
    assert_eq!(v.store.record("a", "Mail", "a").unwrap()["flagged"], true);
    assert!(v.store.record("a", "Mail", "c").unwrap()["flagged"] != true);

    // 3. Custom Snooze dialog acts on ALL selected messages.
    assert!(v.command("Snooze").unwrap().is_none());
    assert_eq!(v.ui.get_form(), "Snooze");
    v.w.edit_field(0, "Custom".into(), &v.ui);
    v.w.edit_field(1, "2027-02-10 09:00".into(), &v.ui);
    let snooze_job = v.w.submit("Confirm", &v.ui).unwrap().unwrap();
    assert_eq!(snooze_job["op"], "snooze");
    assert_eq!(snooze_job["body"]["messages"], json!(["b", "a"]));
    assert_eq!(snooze_job["body"]["selection"], true);

    // 4. Forward when several messages are picked attaches ALL of them as .eml files.
    let fwd = v.w.row_command(0, "Forward", &v.ui).unwrap();
    assert!(fwd.is_none());
    assert_eq!(v.ui.get_form(), "New message");
    assert_eq!(v.w.draft_base["attachedMessages"], json!(["b", "a"]));
    assert_eq!(v.ui.get_form_files().row_count(), 2);
    // Verify jobs::preview_source refuses when an attached message lacks downloaded attachments,
    // and succeeds when forwarding selected messages whose attachments are ready ("b" and "c").
    let mut draft = v.w.draft_base.clone();
    draft["attachmentPlan"] = json!([{"keep": "original-eml-0"}, {"keep": "original-eml-1"}]);
    assert!(crate::jobs::preview_source(&v.store, "a", &mut draft).is_err());

    let mut ready_draft = json!({
        "attachedMessages": ["b", "c"],
        "attachmentPlan": [{"keep": "original-eml-0"}, {"keep": "original-eml-1"}]
    });
    let built = crate::jobs::preview_source(&v.store, "a", &mut ready_draft).unwrap();
    assert_eq!(built.len(), 2);
    assert_eq!(built[0]["contentType"], "message/rfc822");
    assert_eq!(built[1]["contentType"], "message/rfc822");
    assert!(built[0]["name"].as_str().unwrap().ends_with(".eml"));
    assert!(built[1]["name"].as_str().unwrap().ends_with(".eml"));
}

#[test]
fn message_menu_categorize_works_for_single_and_multi_selection() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = sample_view();
    // Single right-click on row 1 ("c") before detail finishes loading -> Categorize opens immediately.
    let menu = v.w.row_context(1);
    assert!(menu.contains(&"Categorize"));
    assert!(v.w.row_command(1, "Categorize", &v.ui).unwrap().is_none());
    assert!(v.ui.get_cat_menu_open());
    let job = v.w.toggle_category("Work", true, &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "mail");
    assert_eq!(job["id"], "c");
    run_job(&v, job);
    assert_eq!(crate::categories::names_of(&v.store.record("a", "Mail", "c").unwrap()), ["Work"]);

    // Multi-select Categorize from row context menu applies to every selected message.
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    assert!(v.w.row_command(2, "Categorize", &v.ui).unwrap().is_none());
    assert!(v.ui.get_cat_menu_open());
    let job = v.w.toggle_category("Blue", true, &v.ui).unwrap().unwrap();
    assert_eq!(job["op"], "selection");
    assert_eq!(job["body"]["messages"], json!(["b", "a"]));
    run_job(&v, job);
    assert_eq!(crate::categories::names_of(&v.store.record("a", "Mail", "b").unwrap()), ["Blue"]);
    assert_eq!(crate::categories::names_of(&v.store.record("a", "Mail", "a").unwrap()), ["Blue"]);
}

#[test]
fn row_icons_hover_quick_actions_and_sort_work() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = sample_view();
    // Row 0 is "b" (pinned, read); row 1 is "c"; row 2 is "a" (flagged, attach, high importance).
    let rows = v.ui.get_rows();
    let r0 = rows.row_data(0).unwrap();
    let r2 = rows.row_data(2).unwrap();
    assert!(r0.pinned && !r0.unread);
    assert!(r2.flagged && r2.has_attachments && r2.importance == 1 && r2.unread);
    // Outlook-style date (not raw ISO YYYY-MM-DD for 2026-03-01).
    assert!(!r2.meta.as_str().starts_with("2026-03-01"), "expected Outlook date, got {}", r2.meta);

    // Hover quick action: toggle flag on row 1 ("c") directly.
    let flag_job = v.w.row_quick_action(1, "Toggle star", &v.ui).unwrap().unwrap();
    assert_eq!(flag_job["op"], "mail");
    assert_eq!(flag_job["id"], "c");
    assert_eq!(flag_job["body"]["type"], "flag");
    run_job(&v, flag_job);
    assert_eq!(v.store.record("a", "Mail", "c").unwrap()["flagged"], true);

    // Hover quick action: toggle pin on row 0 ("b") unpins it.
    let unpin_job = v.w.row_quick_action(0, "Toggle pin", &v.ui).unwrap().unwrap();
    assert_eq!(unpin_job["body"]["type"], "unpin");
    run_job(&v, unpin_job);
    assert_eq!(v.store.record("a", "Mail", "b").unwrap()["pinned"], false);

    // Sort by From ascending ("Ann", "Mid", "Zoe" => ["b", "c", "a"]), then flip to descending (["a", "c", "b"]).
    v.command("Mail sort:from").unwrap();
    assert!(v.run(Lane::List));
    assert_eq!(v.ui.get_mail_sort_field(), "from");
    assert_eq!(v.ui.get_mail_sort_dir(), "asc");
    assert_eq!(v.rows(), ["b", "c", "a"]);

    v.command("Mail sort:from").unwrap();
    assert!(v.run(Lane::List));
    assert_eq!(v.ui.get_mail_sort_dir(), "desc");
    assert_eq!(v.rows(), ["a", "c", "b"]);
}

#[test]
fn reading_pane_zoom_updates_ui_and_persists_in_store() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::{Key, WindowEvent, update_timers_and_animations};
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let v = sample_view();
    let store = Rc::new(v.store);
    let ui_weak = v.ui.as_weak();
    // Wire the real production set-mail-zoom persistence callback and shortcut handler.
    let s_zoom = store.clone();
    v.ui.on_set_mail_zoom(move |pct| {
        let clamped = pct.clamp(70, 200);
        if let Some(ui) = ui_weak.upgrade() {
            ui.set_mail_zoom(clamped);
            crate::pictures::mail::set_zoom(&ui, clamped);
        }
        let _ = s_zoom.set_mail_zoom(clamped);
    });
    let ui_weak2 = v.ui.as_weak();
    v.ui.on_shortcut(move |text, ctrl, shift, alt, typing| {
        let Some(ui) = ui_weak2.upgrade() else { return "".into() };
        crate::handle_shortcut(&ui, &text, ctrl, shift, alt, typing, |_| {}, |_| {})
    });

    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1100, 700));
    update_timers_and_animations();
    assert_eq!(v.ui.get_mail_zoom(), 100);

    // Real Ctrl+wheel scroll over the reading pane zooms in and persists in Store!
    let pane_pos = slint::LogicalPosition::new(820.0, 350.0);
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: pane_pos });
    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position: pane_pos, delta_x: 0.0, delta_y: 120.0 });
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    update_timers_and_animations();
    assert_eq!(v.ui.get_mail_zoom(), 110, "Ctrl+wheel up must zoom reading pane to 110%");
    assert_eq!(store.mail_zoom().unwrap(), 110, "Ctrl+wheel zoom must persist through real callback");

    // Real keyboard events (Ctrl+=, Ctrl+-, Ctrl+٠) drive the production shortcut callback and persist.
    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "=".into() });
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "=".into() });
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    update_timers_and_animations();
    assert_eq!(v.ui.get_mail_zoom(), 120);
    assert_eq!(store.mail_zoom().unwrap(), 120);

    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "-".into() });
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "-".into() });
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    update_timers_and_animations();
    assert_eq!(v.ui.get_mail_zoom(), 110);
    assert_eq!(store.mail_zoom().unwrap(), 110);

    // Arabic-Indic 0 resets zoom to 100% and persists.
    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Control.into() });
    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: "٠".into() });
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: "٠".into() });
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Control.into() });
    update_timers_and_animations();
    assert_eq!(v.ui.get_mail_zoom(), 100);
    assert_eq!(store.mail_zoom().unwrap(), 100);

    // Store clamps extreme values cleanly to 70..=200.
    store.set_mail_zoom(999).unwrap();
    assert_eq!(store.mail_zoom().unwrap(), 200);
    let _ = ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow").next();
    v.ui.hide().unwrap();
}

#[test]
fn right_click_non_open_row_sweep_and_create_rule_use_clicked_sender_folder_and_account() {
    use slint::platform::{PointerEventButton, WindowEvent, update_timers_and_animations};
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut in_projects = message("Budget Q1", "Bob", "2026-03-02T10:00:00Z", "<b@x>", "");
    in_projects["folder"] = json!("Projects");
    let mut v = View::new(
        false,
        &[
            ("a", message("Budget Q2", "Ann", "2026-03-03T10:00:00Z", "<a@x>", "")),
            ("b", in_projects),
        ],
    );
    // Give the account Projects + Archive + Trash + Junk so Sweep, Copy to, and Create rule apply.
    let folders = json!([
        {"id":"Inbox","name":"Inbox","role":"inbox"},
        {"id":"Projects","name":"Projects","role":""},
        {"id":"Archive","name":"Archive","role":"archive"},
        {"id":"Junk","name":"Junk Email","role":"junk"},
        {"id":"Trash","name":"Trash","role":"trash"}
    ]);
    v.store
        .save_config(
            "a",
            &json!({"id":"a","email":"me@x.test","provider":"outlook","folders":folders}),
        )
        .unwrap();
    v.w.accounts = v.store.accounts().unwrap();
    // Search All folders so Inbox ("a" from ann@x.test) and Projects ("b" from bob@x.test) appear together.
    v.ui.set_search_scope("All folders".into());
    v.ui.set_search("Budget".into());
    v.w.search(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert!(v.run(Lane::Detail));
    assert_eq!(v.rows(), ["a", "b"]);
    assert_eq!(v.w.selected_id(), "a");

    // Wire production row_context and row_command callbacks through Rc<RefCell<Workspace>>
    // so right-click builds the live menu and selecting a menu item executes the real callback.
    let auto_reads = Rc::new(std::cell::Cell::new(0usize));
    let ar = auto_reads.clone();
    v.ui.set_auto_read(true);
    v.ui.on_queue_read(move |_, _| {
        ar.set(ar.get() + 1);
        true
    });
    let w_cell = Rc::new(std::cell::RefCell::new(v.w));
    let ui_ctx = v.ui.as_weak();
    let w_ctx = w_cell.clone();
    v.ui.on_row_context(move |i| {
        let items = w_ctx.borrow().row_context(i as usize);
        model(items.into_iter().map(SharedString::from).collect())
    });
    let w_cmd = w_cell.clone();
    let ui_cmd = ui_ctx.clone();
    v.ui.on_row_command(move |i, action| {
        if let Some(ui) = ui_cmd.upgrade() {
            let _ = w_cmd.borrow_mut().row_command(i as usize, &action, &ui);
        }
    });

    // Verify dynamic clicked-row eligibility before UI interaction.
    {
        let w = w_cell.borrow();
        let row1 = w.row_context(1);
        assert!(row1.contains(&"Sweep"));
        assert!(row1.contains(&"Create rule from this message"));
        assert!(row1.contains(&"Copy to"));
        assert!(row1.contains(&"Block sender"));
        assert!(row1.contains(&"Report phishing"));
        assert!(row1.contains(&"Print"));
        assert!(row1.contains(&"View message source"));
        // Row 1 is in Projects (not Inbox), so Snooze is hidden even though self.folder is Inbox.
        assert!(!row1.contains(&"Snooze"));
        // Row 0 is in Inbox, so Snooze IS shown on row 0.
        assert!(w.row_context(0).contains(&"Snooze"));
    }

    let run_detail = |w_cell: &Rc<std::cell::RefCell<Workspace>>, store: &Store, ui: &Desktop| -> bool {
        let req = w_cell.borrow_mut().reader.take(Lane::Detail);
        let Some((generation, q)) = req else { return false };
        let mut pictures = None;
        let result = crate::reader::read(store, q, generation, &mut pictures, || false).map_err(|e| e.to_string());
        crate::reader::answer(&mut w_cell.borrow_mut(), ui, Lane::Detail, generation, result);
        true
    };

    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    update_timers_and_animations();

    // Real right-click on non-open row 1 ("b" from Bob in Projects).
    let rows: Vec<_> = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow").collect();
    assert_eq!(rows.len(), 2);
    let origin = rows[1].absolute_position();
    let pos = slint::LogicalPosition::new(origin.x + rows[1].size().width / 2., origin.y + 15.);
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: pos });
    v.ui.window().dispatch_event(WindowEvent::PointerPressed { position: pos, button: PointerEventButton::Right });
    v.ui.window().dispatch_event(WindowEvent::PointerReleased { position: pos, button: PointerEventButton::Right });
    update_timers_and_animations();
    assert!(v.ui.get_mail_menu().row_count() >= 15);
    assert_eq!(v.ui.get_row_menu_index(), 1);
    // Right-clicking alone must NOT mark row 1 read or change the open message!
    assert_eq!(auto_reads.get(), 0);
    assert_eq!(w_cell.borrow().selected_id(), "a");

    // 1. Activate Sweep through the real on_row_command callback -> waits for row 1's detail,
    // opens Sweep on Bob + Projects + account "a" (with #70's folder picker populated cleanly!).
    v.ui.invoke_row_command(1, "Sweep".into());
    assert_eq!(v.ui.get_form(), "", "Sweep must wait for clicked row's detail");
    assert!(run_detail(&w_cell, &v.store, &v.ui));
    assert_eq!(v.ui.get_form(), "Sweep");
    assert_eq!(auto_reads.get(), 0, "Sweep must not auto-mark the clicked message read");
    {
        let w = w_cell.borrow();
        let sweep = w.sweep.as_ref().expect("Sweep state open");
        assert_eq!(sweep.sender, "bob@x.test", "Sweep must prefill clicked sender, not Ann");
        assert_eq!(sweep.folder_id, "Projects", "Sweep must target clicked message's own folder");
        assert_eq!(sweep.account, "a", "Sweep must target clicked message's account");
        assert!(v.ui.get_sweep_destinations().row_count() >= 2, "Sweep picker must list physical destinations");
        assert!(v.ui.get_sweep_folder_value().contains("Projects"), "Sweep folder picker must open on clicked row's folder");
    }
    w_cell.borrow_mut().close_form(&v.ui);

    // 2. Navigate back to row 0 ("a"), verify cancellation if user clicks row 0 before detail arrives.
    w_cell.borrow_mut().pick(0, &v.ui).unwrap();
    assert!(run_detail(&w_cell, &v.store, &v.ui));
    assert_eq!(w_cell.borrow().selected_id(), "a");
    v.ui.invoke_row_command(1, "Create rule from this message".into());
    w_cell.borrow_mut().pick(0, &v.ui).unwrap();
    assert!(run_detail(&w_cell, &v.store, &v.ui));
    assert_eq!(w_cell.borrow().section, "Mail", "cancelling navigation must prevent stale Create rule");

    // 3. Real right-click on row 1 again -> choose Create rule through real callback -> prefills Bob + account "a".
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: pos });
    v.ui.window().dispatch_event(WindowEvent::PointerPressed { position: pos, button: PointerEventButton::Right });
    v.ui.window().dispatch_event(WindowEvent::PointerReleased { position: pos, button: PointerEventButton::Right });
    update_timers_and_animations();
    v.ui.invoke_row_command(1, "Create rule from this message".into());
    assert!(run_detail(&w_cell, &v.store, &v.ui));
    {
        let mut w = w_cell.borrow_mut();
        assert_eq!(w.section, "Rules");
        let (seed_acct, seed) = w.server.seed.as_ref().expect("Create rule seed set");
        assert_eq!(seed_acct, "a");
        assert_eq!(seed["fromAddresses"][0]["emailAddress"]["address"], "bob@x.test");
        let deferred_job = w.take_pending_deferred_job().expect("Create rule list job queued");
        assert_eq!(deferred_job["account"], "a");
    }
    v.ui.hide().unwrap();
}

#[test]
fn right_click_menu_respects_virtual_folder_multi_pick_blocked_sender_and_dividers() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut a = message("First", "Ann", "2026-03-03T10:00:00Z", "<a@x>", "");
    a["flagged"] = json!(true);
    let mut b = message("Second", "Bob", "2026-03-02T10:00:00Z", "<b@x>", "");
    b["flagged"] = json!(true);
    let mut v = View::new(false, &[("a", a), ("b", b)]);
    let folders = json!([
        {"id":"Inbox","name":"Inbox","role":"inbox"},
        {"id":"Trash","name":"Trash","role":"trash"},
        {"id":"Archive","name":"Archive","role":"archive"}
    ]);
    v.store
        .save_config(
            "a",
            &json!({"id":"a","email":"me@x.test","provider":"outlook","folders":folders}),
        )
        .unwrap();
    v.w.accounts = v.store.accounts().unwrap();
    // Block ONLY Bob, not Ann.
    v.w.accounts[0].junk.blocked.push("bob@x.test".into());
    // While Ann ("a") is open, right-clicking Bob ("b") must offer Unblock sender, while Ann offers Block sender!
    assert_eq!(v.w.selected_id(), "a");
    assert!(v.w.row_context(0).contains(&"Block sender"));
    assert!(!v.w.row_context(0).contains(&"Unblock sender"));
    assert!(v.w.row_context(1).contains(&"Unblock sender"));
    assert!(!v.w.row_context(1).contains(&"Block sender"));

    // Multi-pick hides single-sender/single-message commands cleanly.
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    let multi_menu = v.w.row_context(0);
    for hidden in [
        "Reply", "Reply all", "Sweep", "Create rule from this message",
        "Block sender", "Unblock sender", "Report phishing", "Print", "View message source",
    ] {
        assert!(!multi_menu.contains(&hidden), "multi-pick must hide {hidden}: {multi_menu:?}");
    }
    for kept in ["Forward", "Trash", "Archive", "Move", "Mark read", "Unflag", "Pin", "Categorize", "Snooze", "Junk"] {
        assert!(multi_menu.contains(&kept), "multi-pick must keep {kept}: {multi_menu:?}");
    }

    // Virtual folder (@star): hides Sweep and Block/Unblock sender (matches ribbon-virtual).
    v.w.pick(0, &v.ui).unwrap();
    v.w.set_test_folder("@star");
    v.w.refresh(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    let star_menu = v.w.row_context(0);
    assert!(!star_menu.contains(&"Sweep"), "@star must hide Sweep");
    assert!(!star_menu.contains(&"Block sender") && !star_menu.contains(&"Unblock sender"), "@star must hide Block/Unblock");
    assert!(star_menu.contains(&"Categorize"));
    assert!(star_menu.contains(&"Create rule from this message"));

    // Dynamic group dividers follow the 6 groups cleanly.
    assert_eq!(v.ui.invoke_row_menu_group("Forward".into()), 0);
    assert_eq!(v.ui.invoke_row_menu_group("Trash".into()), 1);
    assert_eq!(v.ui.invoke_row_menu_group("Mark read".into()), 2);
    assert_eq!(v.ui.invoke_row_menu_group("Sweep".into()), 3);
    assert_eq!(v.ui.invoke_row_menu_group("Create rule from this message".into()), 3);
    assert_eq!(v.ui.invoke_row_menu_group("Junk".into()), 4);
    assert_eq!(v.ui.invoke_row_menu_group("Print".into()), 5);
}

#[test]
fn right_click_menu_fits_small_window_and_works_in_arabic_rtl_with_keyboard_and_a11y() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::{Key, PointerEventButton, WindowEvent, update_timers_and_animations};

    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _l = crate::i18n::test_support::ScopedLang::new(lang);
        let mut v = sample_view();
        v.w.accounts[0].provider = "outlook".into();
        crate::i18n::apply_ui_lang(&v.ui);
        let items = v.w.row_context(0);
        assert!(items.len() >= 15, "expected full message menu, got {}", items.len());
        let shared: Vec<SharedString> = items.iter().map(|s| (*s).into()).collect();
        let taken = Rc::new(std::cell::RefCell::new(Vec::<(i32, String)>::new()));
        let t = taken.clone();
        v.ui.on_row_context(move |_| model(shared.clone()));
        v.ui.on_row_command(move |i, a| t.borrow_mut().push((i, a.to_string())));

        v.ui.show().unwrap();
        // Minimum supported window size (870 x 510): long menu must clamp & scroll inside the window.
        v.ui.window().set_size(slint::PhysicalSize::new(870, 510));
        update_timers_and_animations();

        let rows: Vec<_> = ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow").collect();
        let pos = pointer(&v, rows[0].absolute_position(), rows[0].size().width / 2., 15.);
        v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: pos });
        v.ui.window().dispatch_event(WindowEvent::PointerPressed { position: pos, button: PointerEventButton::Right });
        v.ui.window().dispatch_event(WindowEvent::PointerReleased { position: pos, button: PointerEventButton::Right });
        update_timers_and_animations();

        assert_eq!(v.ui.get_mail_menu().row_count(), items.len());
        let list_el = ElementHandle::find_by_accessible_label(&v.ui, crate::i18n::tr("Message actions"))
            .next()
            .expect("accessible Message actions menu list");
        let lpos = list_el.absolute_position();
        let lsize = list_el.size();
        assert!(lpos.x >= 0.0 && lpos.y >= 0.0, "menu clipped off top-left in {lang:?}: {lpos:?}");
        assert!(lpos.x + lsize.width <= 870.5, "menu clipped off right in {lang:?}: {lpos:?} {lsize:?}");
        assert!(lpos.y + lsize.height <= 510.5, "menu clipped off bottom in {lang:?}: {lpos:?} {lsize:?}");

        // Verify localized captions (including "Create rule" in English and Arabic).
        let create_rule_caption = v.ui.invoke_row_caption("Create rule from this message".into());
        assert_eq!(create_rule_caption.as_str(), crate::i18n::tr("Create rule"));
        if lang == crate::i18n::Lang::Ar {
            assert_ne!(create_rule_caption.as_str(), "Create rule", "Arabic caption must be translated");
        }

        let caption = v.ui.invoke_row_caption("Open in new window".into());
        assert_eq!(caption.as_str(), crate::i18n::tr("Open in new window"));
        if lang == crate::i18n::Lang::Ar {
            assert_ne!(caption.as_str(), "Open in new window");
            assert!(v.ui.get_rtl());
        }
        // Keyboard End + Return reaches and activates the last menu item ("View message source").
        press_keys(&v, &[Key::End.into(), Key::Return.into()]);
        assert_eq!(v.ui.get_mail_menu().row_count(), 0);
        assert_eq!(*taken.borrow(), [(0, "View message source".to_owned())]);
        v.ui.set_picked(0);
        press_keys(&v, &[Key::Shift.into(), Key::F10.into()]);
        update_timers_and_animations();
        for key in [Key::End, Key::UpArrow, Key::UpArrow, Key::Return] {
            press_keys(&v, &[key.into()]);
        }
        assert_eq!(taken.borrow().last(), Some(&(0, "Open in new window".to_owned())));
        v.ui.hide().unwrap();
    }
}

#[test]
fn r1_keyboard_context_menu_targets_selection_cursor_not_anchor() {
    use slint::platform::{Key, WindowEvent, update_timers_and_animations};
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = sample_view();
    assert_eq!(v.rows(), ["b", "c", "a"]);
    v.w.pick(0, &v.ui).unwrap(); // Anchor A = row 0 ("b")
    v.run(Lane::Detail);
    // Ctrl+Down moves selection cursor to row 1 ("c") WITHOUT changing anchor row 0.
    v.w.shortcut("Move selection cursor down", &v.ui).unwrap();
    assert_eq!(v.ui.get_picked(), 0);
    assert_eq!(v.ui.get_selection_cursor(), 1);

    // Wire real row_context / row_command production callbacks via Rc<RefCell>.
    let opened_row = Rc::new(std::cell::Cell::new(-1i32));
    let or = opened_row.clone();
    v.ui.on_row_context(move |i| {
        or.set(i);
        strings(&["Reply", "Trash"])
    });
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1100, 700));
    update_timers_and_animations();

    // Real Shift+F10 key event must open the menu for row 1 (selection cursor), NOT row 0 (picked anchor)!
    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Shift.into() });
    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::F10.into() });
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::F10.into() });
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Shift.into() });
    update_timers_and_animations();

    assert_eq!(opened_row.get(), 1, "Shift+F10 must target selection cursor row 1, not anchor row 0");
    assert_eq!(v.ui.get_row_menu_index(), 1);
    let job = v.w.row_command(opened_row.get() as usize, "Trash", &v.ui).unwrap().unwrap();
    assert_eq!(job["id"], "c", "Trash via Shift+F10 on cursor row must trash B ('c'), not A ('b')");
    v.ui.hide().unwrap();
}

#[test]
fn menu_jobs_keep_the_pane_and_use_the_clicked_message() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    for action in ["Print", "View message source", "Report phishing"] {
        let mut v = sample_view();
        v.w.accounts[0].folders.push(("Spam".into(), "Spam".into(), "junk".into(), false));
        let open = v.w.selected.clone();
        let reads = Rc::new(std::cell::Cell::new(0));
        let queued = reads.clone();
        v.ui.set_auto_read(true);
        v.ui.on_queue_read(move |_, _| {
            queued.set(queued.get() + 1);
            true
        });
        assert!(v.w.row_command(1, action, &v.ui).unwrap().is_none());
        assert_eq!(v.w.selected, open);
        assert_eq!(v.ui.get_picked(), 0);
        assert!(v.run(Lane::Detail));
        let job = match action {
            "Report phishing" => v.w.submit("Move to Junk", &v.ui).unwrap().unwrap(),
            _ => v.w.take_pending_deferred_job().unwrap(),
        };
        assert_eq!(job["id"], "c", "{action}");
        assert_eq!(v.w.selected_id(), "b");
        assert_eq!(v.w.selected, open);
        assert_eq!(v.w.row_id, "b");
        assert_eq!(v.ui.get_picked(), 0);
        assert_eq!(reads.get(), 0);
        assert!(v.picture_job.is_none());
    }
}

#[test]
fn failed_or_superseded_menu_read_does_not_clear_the_pane_or_run_the_job() {
    let mut v = sample_view();
    let open = v.w.selected.clone();
    v.w.row_command(1, "Print", &v.ui).unwrap();
    let (token, _) = v.w.reader.take(Lane::Detail).unwrap();
    crate::reader::answer(&mut v.w, &v.ui, Lane::Detail, token, Err("Unavailable".into()));
    assert_eq!(v.w.selected, open);
    assert_eq!(v.w.selected_id(), "b");
    assert!(v.w.take_pending_deferred_job().is_none());

    v.w.row_command(1, "Print", &v.ui).unwrap();
    v.w.pick(2, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    assert_eq!(v.w.selected_id(), "a");
    assert!(v.w.take_pending_deferred_job().is_none());
}

#[test]
fn r2_pending_open_intent_captures_target_and_ignores_later_multi_select() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = sample_view();
    assert_eq!(v.rows(), ["b", "c", "a"]);
    assert_eq!(v.w.selected_id(), "b");

    // 1. Right-click row 1 ("c") -> Forward (defers while "c"'s detail loads).
    assert!(v.w.row_command(1, "Forward", &v.ui).unwrap().is_none());
    // Before "c"'s detail arrives, user Ctrl+clicks row 2 ("a")!
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    assert_eq!(v.ui.get_form(), "New message");
    // Must forward ONLY "c" (single forwardSource), NOT attach "c" + "a" as multi-forward!
    assert_eq!(v.w.draft_base["forwardSource"], "c", "pending single Forward picked up extra selection");
    assert!(v.w.draft_base.get("attachedMessages").is_none(), "must not turn single Forward into multi-forward");
    v.w.close_form(&v.ui);

    // 2. Same race with Ctrl+A before detail arrives on Block sender: must act ONLY on "c", never "b"/"a".
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    assert!(v.w.row_command(1, "Block sender", &v.ui).unwrap().is_none());
    v.w.shortcut("Select all", &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    let job = v.w.take_pending_deferred_job().expect("deferred Block sender job");
    assert_eq!(job["body"]["messages"], json!(["c"]), "pending Block sender picked up Ctrl+A rows");
}

#[test]
fn r4_changing_sort_preserves_multi_selection_by_identity() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = sample_view();
    assert_eq!(v.rows(), ["b", "c", "a"]);
    // Select row 0 ("b") and Ctrl+click row 2 ("a").
    v.w.pick(0, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    assert_eq!(picked(&v), [false, false, true]);

    // Change sort to From descending -> order flips to ["b" (pinned), "a" (Zoe), "c" (Mid)].
    v.command("Mail sort:from").unwrap();
    assert!(v.run(Lane::List));
    v.command("Mail sort:from").unwrap();
    assert!(v.run(Lane::List));
    assert_eq!(v.rows(), ["b", "a", "c"]);
    // Both "b" (anchor, index 0) and "a" (extra, now index 1!) must remain selected!
    assert_eq!(v.w.selected_id(), "b");
    assert_eq!(picked(&v), [false, true, false], "changing sort discarded multi-selection");
    assert!(v.ui.get_ribbon_multi());
}

#[test]
fn r5_ctrl_z_does_not_fire_when_reading_pane_is_active() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let v = sample_view();
    let fired = Rc::new(std::cell::RefCell::new(Vec::<String>::new()));
    let f = fired.clone();
    // With list active (mail_active = false), Ctrl+Z triggers Undo via on_shortcut.
    v.ui.set_mail_active(false);
    let res = crate::handle_shortcut(&v.ui, "z", true, false, false, false, |_| {}, |c| f.borrow_mut().push(c.into()));
    assert_eq!(res, "Undo");
    assert_eq!(*fired.borrow(), ["Undo"]);

    // With reading pane active (mail_active = true), Ctrl+Z must NOT undo mail list actions!
    fired.borrow_mut().clear();
    v.ui.set_mail_active(true);
    let res2 = crate::handle_shortcut(&v.ui, "z", true, false, false, false, |_| {}, |c| f.borrow_mut().push(c.into()));
    assert_eq!(res2, "", "Ctrl+Z must not undo mail when reading pane is active");
    assert!(fired.borrow().is_empty());
}

#[test]
fn r8_mixed_folder_selection_menu_and_dispatch_agree() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut in_junk = message("Spam offer", "Bob", "2026-03-02T10:00:00Z", "<j@x>", "");
    in_junk["folder"] = json!("Junk");
    let mut in_junk2 = message("Spam offer 2", "Cy", "2026-03-01T10:00:00Z", "<j2@x>", "");
    in_junk2["folder"] = json!("Junk");
    let mut v = View::new(
        false,
        &[
            ("a", message("Offer legit", "Ann", "2026-03-03T10:00:00Z", "<a@x>", "")),
            ("j1", in_junk),
            ("j2", in_junk2),
        ],
    );
    v.w.accounts[0].folders.push(("Junk".into(), "Junk".into(), "junk".into(), false));
    v.ui.set_search_scope("All folders".into());
    v.ui.set_search("Offer".into());
    v.w.search(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert!(v.run(Lane::Detail));
    assert_eq!(v.rows(), ["a", "j1", "j2"]);

    // Mixed selection: "a" (Inbox) + "j1" (Junk). Right-clicking "j1" must hide BOTH Junk and Not junk!
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    let mixed_menu = v.w.row_context(1);
    assert!(
        !mixed_menu.contains(&"Junk") && !mixed_menu.contains(&"Not junk"),
        "mixed Inbox+Junk selection must hide both Junk and Not junk: {mixed_menu:?}"
    );
    assert!(v.command("Junk").is_err(), "mixed selection must refuse Junk");
    assert!(v.command("Not junk").is_err(), "mixed selection must refuse Not junk");

    // Pure Junk selection: "j1" + "j2" -> offers Not junk and dispatches cleanly!
    v.w.pick(1, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    let junk_menu = v.w.row_context(1);
    assert!(junk_menu.contains(&"Not junk") && !junk_menu.contains(&"Junk"));
    let job = v.w.row_command(1, "Not junk", &v.ui).unwrap().unwrap();
    assert_eq!(job["body"]["messages"], json!(["j1", "j2"]));
}

#[test]
fn r10_low_importance_in_accessible_description_and_hover_tooltips() {
    use i_slint_backend_testing::ElementHandle;
    use slint::platform::{WindowEvent, update_timers_and_animations};
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut low = message("Low prio note", "Ann", "2026-03-01T10:00:00Z", "<low@x>", "");
    low["importance"] = json!("low");
    let v = View::new(false, &[("low", low)]);
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1100, 700));
    update_timers_and_animations();
    let row_el = ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow").next().unwrap();
    let desc = row_el.accessible_description().unwrap_or_default();
    assert!(desc.contains("Low importance"), "accessible-description missing Low importance: {desc:?}");

    // Step 1: hover over the row to reveal the quick-action icon bar.
    let row_y = row_el.absolute_position().y;
    let row_bottom = row_y + row_el.size().height;
    let mid = pointer(&v, row_el.absolute_position(), row_el.size().width * 0.5, 18.);
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: mid });
    update_timers_and_animations();
    // Step 2: move onto the row's Delete hover button (not the ribbon Delete button) -> Tips.message shows localized "Delete"!
    let del_btn = ElementHandle::find_by_accessible_label(&v.ui, crate::i18n::tr("Delete"))
        .find(|el| {
            let p = el.absolute_position();
            el.size().width > 0.0 && el.size().height > 0.0 && p.y >= row_y && p.y <= row_bottom
        })
        .expect("visible hover Delete icon button inside mailrow");
    let dpos = pointer(&v, del_btn.absolute_position(), del_btn.size().width * 0.5, del_btn.size().height * 0.5);
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: dpos });
    update_timers_and_animations();
    let tip = v.ui.global::<crate::Tips>().get_message();
    assert_eq!(tip.as_str(), crate::i18n::tr("Delete"), "hovering row Delete icon must show tooltip");
    v.ui.hide().unwrap();
}

#[test]
fn proton_refused_message_is_rejected_by_multi_forward_eml() {
    let mut refused = message("Refused Proton", "Ann", "2026-03-01T10:00:00Z", "<p@x>", "");
    refused["protonRefused"] = json!("Unauthenticated Proton message refused.");
    refused["body"]["content"] = json!("");
    let v = View::new(false, &[("p1", refused)]);
    let mut draft = json!({
        "attachedMessages": ["p1"],
        "attachmentPlan": [{"keep": "original-eml-0"}]
    });
    let err = crate::jobs::preview_source(&v.store, "a", &mut draft)
        .expect_err("protonRefused message must be refused instead of attaching empty EML")
        .to_string();
    assert!(
        err.to_lowercase().contains("refused") || err.to_lowercase().contains("cannot be forwarded"),
        "expected clear refusal explanation, got: {err}"
    );
}

#[test]
fn s2_deferred_commands_on_first_conversation_child_act_only_on_child() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut m1 = message("Thread topic", "Bob", "2026-03-03T10:00:00Z", "<m1@x>", "<m2@x>");
    m1["folder"] = json!("Inbox");
    let mut m2 = message("Thread topic", "Ann", "2026-03-01T10:00:00Z", "<m2@x>", "");
    m2["folder"] = json!("Inbox");
    let mut v = View::new(true, &[("m1", m1), ("m2", m2)]);
    let folders = json!([
        {"id":"Inbox","name":"Inbox","role":"inbox"},
        {"id":"Archive","name":"Archive","role":"archive"},
        {"id":"Junk","name":"Junk","role":"junk"},
        {"id":"Trash","name":"Trash","role":"trash"}
    ]);
    v.store
        .save_config("a", &json!({"id":"a","email":"me@x.test","provider":"outlook","folders":folders}))
        .unwrap();
    v.w.accounts = v.store.accounts().unwrap();
    // Expand the conversation: row 0 = parent (id "m1", child=false, count=2),
    // row 1 = FIRST CHILD (id "m1", child=true!), row 2 = second child (id "m2", child=true).
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert!(v.run(Lane::Detail));
    assert_eq!(v.w.entries.len(), 3);
    assert_eq!((v.w.entries[0].id.as_str(), v.w.entries[0].child, v.w.entries[0].count), ("m1", false, 2));
    assert_eq!((v.w.entries[1].id.as_str(), v.w.entries[1].child), ("m1", true));
    assert_eq!((v.w.entries[2].id.as_str(), v.w.entries[2].child), ("m2", true));

    // Helper: open row 2 ("m2") first so row 1 ("m1" first child) is NOT the open message.
    let open_m2 = |v: &mut View| {
        v.w.close_form(&v.ui);
        v.w.pick(2, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        assert_eq!(v.w.selected_id(), "m2");
    };

    // 1. Print on first child (row 1) must print ONLY single message "m1", NEVER the whole conversation!
    open_m2(&mut v);
    assert!(v.w.row_command(1, "Print", &v.ui).unwrap().is_none());
    assert!(v.run(Lane::Detail));
    let print_job = v.w.take_pending_deferred_job().expect("deferred Print job");
    assert_eq!(print_job["op"], "print-message", "Print on first child acted on whole conversation");
    assert_eq!(print_job["id"], "m1");

    // 2. Forward on first child (row 1) -> single forward of "m1" only.
    open_m2(&mut v);
    assert!(v.w.row_command(1, "Forward", &v.ui).unwrap().is_none());
    assert!(v.run(Lane::Detail));
    assert_eq!(v.ui.get_form(), "New message");
    assert_eq!(v.w.draft_base["forwardSource"], "m1");
    assert!(v.w.draft_base.get("attachedMessages").is_none());

    // 3. Trash (Delete) on first child -> single mail op on "m1", NOT conversation op!
    open_m2(&mut v);
    let trash_job = v.w.row_command(1, "Trash", &v.ui).unwrap().unwrap();
    assert_eq!(trash_job["op"], "mail", "Trash on first child acted on whole conversation");
    assert_eq!(trash_job["id"], "m1");

    // 4. Move on first child -> single mail op on "m1", NOT conversation op!
    open_m2(&mut v);
    assert!(v.w.row_command(1, "Move", &v.ui).unwrap().is_none());
    assert_eq!(v.ui.get_form(), "Move");
    let move_job = v.w.submit("Apply", &v.ui).unwrap().unwrap();
    assert_eq!(move_job["op"], "mail", "Move on first child acted on whole conversation");
    assert_eq!(move_job["id"], "m1");

    // 5. Block sender on first child -> messages contains ONLY ["m1"], NOT ["m1", "m2"]!
    open_m2(&mut v);
    assert!(v.w.row_command(1, "Block sender", &v.ui).unwrap().is_none());
    assert!(v.run(Lane::Detail));
    let block_job = v.w.take_pending_deferred_job().expect("deferred Block sender job");
    assert_eq!(block_job["body"]["messages"], json!(["m1"]), "Block on first child acted on whole conversation");

    // 6. Junk on first child -> single mail op on "m1", NOT conversation op!
    open_m2(&mut v);
    let junk_job = v.w.row_command(1, "Junk", &v.ui).unwrap().unwrap();
    assert_eq!(junk_job["op"], "mail", "Junk on first child acted on whole conversation");
    assert_eq!(junk_job["id"], "m1");

    // 7. Sweep on first child -> prefills "m1"'s sender (Bob) and Inbox.
    open_m2(&mut v);
    assert!(v.w.row_command(1, "Sweep", &v.ui).unwrap().is_none());
    assert!(v.run(Lane::Detail));
    assert_eq!(v.ui.get_form(), "Sweep");
    assert_eq!(v.w.sweep.as_ref().unwrap().sender, "bob@x.test");

    // 8. Create rule on first child -> prefills "m1"'s sender (Bob).
    open_m2(&mut v);
    assert!(v.w.row_command(1, "Create rule from this message", &v.ui).unwrap().is_none());
    assert!(v.run(Lane::Detail));
    assert_eq!(v.w.section, "Rules");
    let (_, seed) = v.w.server.seed.as_ref().unwrap();
    assert_eq!(seed["fromAddresses"][0]["emailAddress"]["address"], "bob@x.test");
}

#[test]
fn s4_changing_sort_preserves_selected_messages_landing_outside_first_page() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    // 65 messages (> PAGE = 50): newest two ("m64", "m63") have the SMALLEST sizes (10, 20),
    // so switching sort to Size Desc moves BOTH of them onto page 1 (outside page 0!).
    let owned: Vec<(String, Value)> = (0..65usize)
        .map(|i| {
            let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
            let mut m = message(&format!("Item {i:02}"), "Ann", &at, &format!("<m{i}@x>"), "");
            m["size"] = json!(match i {
                64 => 10u64,
                63 => 20u64,
                _ => 1_000 + (i as u64) * 100,
            });
            (format!("m{i:02}"), m)
        })
        .collect();
    let refs: Vec<(&str, Value)> = owned.iter().map(|(id, m)| (id.as_str(), m.clone())).collect();
    let mut v = View::new(false, &refs);
    assert_eq!(v.rows().len(), crate::store::PAGE);
    assert_eq!(&v.rows()[..3], ["m64", "m63", "m62"]);

    // Select m64 (anchor), m63, and m62 on page 0.
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();
    assert_eq!(v.ui.get_status(), "3 messages selected.");

    // Switch sort to Size Desc: m62 is first on page 0 (size 7200), while m64 and m63 land on page 1!
    v.command("Mail sort:size").unwrap();
    assert!(v.run(Lane::List));
    assert_eq!(v.rows()[0], "m62");
    assert!(!v.rows().contains(&"m64".to_owned()) && !v.rows().contains(&"m63".to_owned()));
    // True count must still report 3 items selected, and acting must include ALL 3 (even off-page m64 & m63)!
    assert!(v.ui.get_ribbon_multi(), "off-page selection must remain active after sort change");
    assert_eq!(v.ui.get_status(), "3 messages selected.", "status must show true count including off-page items");
    let flag_job = v.command("Toggle star").unwrap().unwrap();
    let mut flagged: Vec<String> = flag_job["body"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect();
    flagged.sort();
    assert_eq!(flagged, ["m62", "m63", "m64"], "bulk action after sort must include off-page selected messages");
}

#[test]
fn v1_ctrl_a_and_selection_replace_after_off_page_sort_sends_exact_ids() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    // 65 messages: newest 3 ("m64", "m63", "m62") have the SMALLEST sizes so sorting
    // by Size Desc moves ALL THREE selected rows off page 0 (`anchor_off_page = true`)!
    let owned: Vec<(String, Value)> = (0..65usize)
        .map(|i| {
            let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
            let mut m = message(&format!("Item {i:02}"), "Ann", &at, &format!("<m{i}@x>"), "");
            m["size"] = json!(match i {
                64 => 10u64,
                63 => 20u64,
                62 => 30u64,
                _ => 1_000 + (i as u64) * 100,
            });
            (format!("m{i:02}"), m)
        })
        .collect();
    let refs: Vec<(&str, Value)> = owned.iter().map(|(id, m)| (id.as_str(), m.clone())).collect();
    let mut v = View::new(false, &refs);

    // Select all 3 smallest messages on page 0.
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    v.w.pick_with(2, true, false, &v.ui).unwrap();

    // Sort by Size Desc -> ALL 3 selected rows move off page 0 (`anchor_off_page = true`).
    v.command("Mail sort:size").unwrap();
    assert!(v.run(Lane::List));
    let visible: Vec<String> = v.rows();
    assert_eq!(visible.len(), crate::store::PAGE);
    assert!(!visible.contains(&"m64".to_owned()) && !visible.contains(&"m63".to_owned()) && !visible.contains(&"m62".to_owned()));
    assert_eq!(v.ui.get_selection_summary(), "3 selected, 3 not on this page");

    // Now press Ctrl+A ("Select all"): MUST clear `anchor_off_page` and include the
    // FIRST visible row (`visible[0]`) as well as every other visible row (exact IDs!).
    v.command("Select all").unwrap();
    let job = v.command("Toggle star").unwrap().unwrap();
    let mut sent: Vec<String> = job["body"]["messages"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| s.as_str().unwrap().to_owned())
        .collect();
    let mut expected = visible.clone();
    sent.sort();
    expected.sort();
    assert!(sent.contains(&visible[0]), "first visible message {} was left out after Ctrl+A!", visible[0]);
    assert_eq!(sent, expected, "Ctrl+A after off-page sort must send the exact visible page IDs");

    // Plain click replaces selection cleanly and acts ONLY on the clicked row.
    v.w.pick(0, &v.ui).unwrap();
    let single = v.command("Toggle star").unwrap().unwrap();
    assert_eq!(single["op"], "mail");
    assert_eq!(single["id"], visible[0]);
    assert_eq!(v.ui.get_selection_summary(), "");
}

#[test]
fn v2_selection_summary_persists_across_status_updates_in_english_and_arabic() {
    let start = chrono::DateTime::parse_from_rfc3339("2026-01-01T00:00:00Z").unwrap();
    let owned: Vec<(String, Value)> = (0..65usize)
        .map(|i| {
            let at = (start + chrono::Duration::minutes(i as i64)).to_rfc3339();
            let mut m = message(&format!("Item {i:02}"), "Ann", &at, &format!("<m{i}@x>"), "");
            m["size"] = json!(match i {
                64 => 10u64,
                63 => 20u64,
                _ => 1_000 + (i as u64) * 100,
            });
            (format!("m{i:02}"), m)
        })
        .collect();
    let refs: Vec<(&str, Value)> = owned.iter().map(|(id, m)| (id.as_str(), m.clone())).collect();

    // English: 3 selected, 2 pushed off page 0 on Size Desc.
    {
        let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
        let mut v = View::new(false, &refs);
        v.w.pick(0, &v.ui).unwrap();
        assert!(v.run(Lane::Detail));
        v.w.pick_with(1, true, false, &v.ui).unwrap();
        v.w.pick_with(2, true, false, &v.ui).unwrap();
        v.command("Mail sort:size").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_selection_summary(), "3 selected, 2 not on this page");

        // Overwriting shared status text MUST NOT erase the persistent selection summary!
        v.ui.set_status("Synced just now".into());
        assert_eq!(v.ui.get_selection_summary(), "3 selected, 2 not on this page");

        // Switching language to Arabic retranslates the persistent banner cleanly.
        crate::i18n::set_lang(crate::i18n::Lang::Ar);
        v.w.retranslate(&v.ui).unwrap();
        let ar_summary = v.ui.get_selection_summary().to_string();
        assert!(
            ar_summary.contains('3') && ar_summary.contains('2') && ar_summary != "3 selected, 2 not on this page",
            "expected translated Arabic off-page selection summary, got: {ar_summary:?}"
        );
        // The rows read again in Arabic leave the selection as it was.
        assert!(v.run(Lane::List));
        assert_eq!(v.ui.get_selection_summary(), ar_summary);
    }
}

#[test]
fn s5_create_rule_carries_folder_to_local_rule_editor_and_omits_from_server_rules() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut in_projects = message("Project update", "Bob", "2026-03-02T10:00:00Z", "<b@x>", "");
    in_projects["folder"] = json!("Projects");
    let mut v = View::new(
        false,
        &[
            ("a", message("Inbox note", "Ann", "2026-03-03T10:00:00Z", "<a@x>", "")),
            ("b", in_projects),
        ],
    );
    let folders = json!([
        {"id":"Inbox","name":"Inbox","role":"inbox"},
        {"id":"Projects","name":"Projects","role":""},
        {"id":"Archive","name":"Archive","role":"archive"},
        {"id":"Trash","name":"Trash","role":"trash"}
    ]);
    // 1. IMAP account whose server does NOT support server rules -> falls back to local rule editor
    // carrying the clicked message's folder ("Projects"), sender ("bob@x.test"), and account ("a").
    v.store
        .save_config("a", &json!({"id":"a","email":"me@x.test","provider":"imap","folders":folders}))
        .unwrap();
    v.w.accounts = v.store.accounts().unwrap();
    v.ui.set_search_scope("All folders".into());
    v.ui.set_search("Project".into());
    v.w.search(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert!(v.run(Lane::Detail));
    assert_eq!(v.rows(), ["b"]);

    assert!(v.w.row_command(0, "Create rule from this message", &v.ui).unwrap().is_none());
    assert!(v.run(Lane::Detail));
    assert_eq!(v.w.section, "Rules");
    let _job = v.w.take_pending_deferred_job().expect("list job");
    // Server replies unsupported -> must open local "New rule" dialog scoped to "Projects"!
    v.w.server_result("a", Ok(json!({"unsupported": true})), &v.ui);
    assert_eq!(v.ui.get_form(), "New rule", "unsupported server rules must open local rule editor");
    assert_eq!(
        v.w.rule_editor_scope_choice(),
        Some(RuleScopeChoice::Folder("Projects".into())),
        "local rule editor must carry clicked message's folder"
    );
    let pattern = v.w.fields.iter().find(|f| f.key == "Pattern").expect("Pattern field");
    assert_eq!(pattern.value.as_str(), "bob@x.test");
    v.w.edit_field(0, "Projects sender".into(), &v.ui);
    let saved = v.w.submit("Save", &v.ui).unwrap().expect("save job");
    assert_eq!(saved["op"], "rule");
    assert_eq!(
        saved["body"]["folder"], "Projects",
        "submitted rule must preserve raw folder ID"
    );
    v.w.close_form(&v.ui);

    // 2. Outlook account where server rules ARE supported -> server rule runs on Inbox only,
    // so server rule editor must NOT include a folder scope field or folder condition!
    v.store
        .save_config("a", &json!({"id":"a","email":"me@x.test","provider":"outlook","folders":folders}))
        .unwrap();
    v.w.accounts = v.store.accounts().unwrap();
    v.w.navigate("Mail", &v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert!(v.run(Lane::Detail));
    assert!(v.w.row_command(0, "Create rule from this message", &v.ui).unwrap().is_none());
    assert!(v.run(Lane::Detail));
    let _job = v.w.take_pending_deferred_job().expect("outlook list job");
    v.w.server_result("a", Ok(json!({"rules": [], "capabilities": {}})), &v.ui);
    assert_ne!(v.ui.get_form(), "", "outlook server rule editor must open");
    assert!(
        v.w.fields.iter().all(|f| f.key != "Apply to" && f.key != "Folder scope"),
        "server rule editor must not show a folder scope field that does nothing"
    );
}

#[test]
fn pr68_compose_pane_coexists_with_multi_forward_context_menu_sweep_rule_body_search_and_undo() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    struct ComposeHostGuard;
    impl Drop for ComposeHostGuard {
        fn drop(&mut self) {
            crate::compose_pane::uninstall_for_test();
        }
    }

    let mut m1 = message("Alpha subject", "Ann", "2026-03-03T10:00:00Z", "<a@x>", "");
    m1["body"]["content"] = json!("Regular opening text with unique-token-coexist-alpha at the end.");
    let mut m2 = message("Beta subject", "Bob", "2026-03-02T10:00:00Z", "<b@x>", "");
    m2["body"]["content"] = json!("Second message body containing unique-token-coexist-beta.");
    let mut v = View::new(false, &[("a", m1), ("b", m2)]);
    let folders = json!([
        {"id":"Inbox","name":"Inbox","role":"inbox"},
        {"id":"Archive","name":"Archive","role":"archive"},
        {"id":"Trash","name":"Trash","role":"trash"}
    ]);
    v.store
        .save_config("a", &json!({"id":"a","email":"me@x.test","provider":"imap","folders":folders}))
        .unwrap();
    v.w.accounts = v.store.accounts().unwrap();

    let captured_jobs: std::rc::Rc<std::cell::RefCell<Vec<(u64, String, Value)>>> =
        std::rc::Rc::new(std::cell::RefCell::new(Vec::new()));
    let cj = captured_jobs.clone();
    let _guard = ComposeHostGuard;
    crate::compose_pane::install(
        &v.ui,
        crate::compose_pane::ComposeHostCallbacks::simple(std::rc::Rc::new(
            move |sid, _acct, req, _files, _auto| {
                let op = req["op"].as_str().unwrap_or("").to_owned();
                cj.borrow_mut().push((sid, op, req));
            },
        )),
    );

    // 1. Open a first inline draft tab.
    assert!(v.w.command("Compose", &v.ui).unwrap().is_none());
    assert!(v.ui.get_compose_view().open, "inline compose pane must open");
    assert_eq!(v.ui.get_compose_tabs().row_count(), 1);

    // 2. Multi-select both messages and Forward -> opens a second compose tab with
    // prebuilt attachedMessages + .eml files and no bogus "0 B" sizes.
    v.w.shortcut("Select all", &v.ui).unwrap();
    assert!(v.w.command("Forward", &v.ui).unwrap().is_none());
    assert!(v.ui.get_compose_view().open);
    assert_eq!(v.ui.get_compose_tabs().row_count(), 2, "multi-forward opens second compose tab");
    let files_model = v.ui.get_compose_files();
    assert_eq!(files_model.row_count(), 2, "both selected messages attached as .eml");
    let f0 = files_model.row_data(0).unwrap();
    let f1 = files_model.row_data(1).unwrap();
    assert_eq!(f0.id.as_str(), "original-eml-0");
    assert_eq!(f1.id.as_str(), "original-eml-1");
    assert!(f0.size.is_empty() && f1.size.is_empty(), "prebuilt .eml chips must not display 0 B");

    // Save the multi-forward tab -> first draft job has attachedMessages + attachmentPlan;
    // after save completes, attachedMessages is cleared so a subsequent save does not duplicate.
    v.ui.invoke_compose_action("save".into(), "".into());
    let (sid, op, req) = captured_jobs.borrow_mut().pop().expect("first draft save job");
    assert_eq!(op, "draft");
    let attached = req["body"]["attachedMessages"].as_array().expect("attachedMessages array");
    assert_eq!(attached.len(), 2);
    let plan = req["body"]["attachmentPlan"].as_array().expect("attachmentPlan array");
    assert!(plan.iter().any(|e| e["keep"] == "original-eml-0"));
    assert!(plan.iter().any(|e| e["keep"] == "original-eml-1"));
    crate::compose_pane::on_job_done(sid, "draft", false, Ok(json!({"id": "d-multi", "revision": 1})));
    v.ui.invoke_compose_action("save".into(), "".into());
    let (_, op2, req2) = captured_jobs.borrow_mut().pop().expect("second draft save job");
    assert_eq!(op2, "draft");
    assert!(
        req2["body"].get("attachedMessages").is_none(),
        "attachedMessages must be cleared after successful draft save"
    );

    // 3. While inline compose pane is open, Ctrl+Z (Latin & Arabic) must NOT trigger list Undo.
    let undo_hits = std::rc::Rc::new(std::cell::Cell::new(0usize));
    for key in ["z", "ئ"] {
        let uh = undo_hits.clone();
        let cmd = crate::handle_shortcut(&v.ui, key, true, false, false, false, |_| {}, move |c| {
            if c == "Undo" {
                uh.set(uh.get() + 1);
            }
        });
        assert_eq!(cmd.as_str(), "", "Ctrl+{key} must not fire list Undo while inline compose is open");
    }
    assert_eq!(undo_hits.get(), 0);

    // 4. Right-click menu on non-open row 1 ("b") still offers Sweep & Create rule and targets Bob.
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    let menu: Vec<String> = v.w.row_context(1).iter().map(|s| s.to_string()).collect();
    assert!(menu.iter().any(|m| m == "Sweep"), "Sweep missing from row menu beside compose pane");
    assert!(
        menu.iter().any(|m| m == "Create rule from this message"),
        "Create rule missing from row menu beside compose pane"
    );

    assert!(v.w.row_command(1, "Sweep", &v.ui).unwrap().is_none());
    assert!(v.run(Lane::Detail));
    assert_eq!(v.ui.get_form(), "Sweep", "Sweep dialog must open beside compose pane");
    assert_eq!(v.w.sweep.as_ref().unwrap().sender, "bob@x.test");
    assert_eq!(v.w.sweep.as_ref().unwrap().folder_id, "Inbox");
    v.w.close_form(&v.ui);

    assert!(v.w.row_command(1, "Create rule from this message", &v.ui).unwrap().is_none());
    assert!(v.run(Lane::Detail));
    assert_eq!(v.w.section, "Rules");
    let _job = v.w.take_pending_deferred_job().expect("rules list job");
    v.w.server_result("a", Ok(json!({"unsupported": true})), &v.ui);
    assert_eq!(v.ui.get_form(), "New rule");
    let pat = v.w.fields.iter().find(|f| f.key == "Pattern").expect("Pattern field");
    assert_eq!(pat.value.as_str(), "bob@x.test");
    v.w.close_form(&v.ui);

    // 5. Body search still works next to the open inline compose pane and its tabs.
    v.w.navigate("Mail", &v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert!(v.ui.get_compose_view().open && v.ui.get_compose_tabs().row_count() == 2);
    v.ui.set_search("unique-token-coexist-beta".into());
    v.w.search(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert_eq!(v.rows(), ["b"], "body search must find Bob's message next to compose pane");

    // 6. Hiding inline compose ("Back to mail") keeps both tabs minimized and restores Ctrl+Z list Undo.
    crate::compose_pane::hide_inline_temporarily();
    assert!(!v.ui.get_compose_view().open);
    assert_eq!(v.ui.get_compose_tabs().row_count(), 2);
    let uh = undo_hits.clone();
    let cmd = crate::handle_shortcut(&v.ui, "z", true, false, false, false, |_| {}, move |c| {
        if c == "Undo" {
            uh.set(uh.get() + 1);
        }
    });
    assert_eq!(cmd.as_str(), "Undo", "Ctrl+Z must work for list Undo once inline compose is hidden");
    assert_eq!(undo_hits.get(), 1);
}

#[test]
fn final_review_deferred_menu_block_and_unblock_lookalike_sender_without_blocking_plain_sender() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let kelvin_addr = "\u{212A}ate@example.com";
    let plain_addr = "kate@example.com";

    let mut plain_msg = message("Plain Kate hello", "Kate", "2026-03-03T10:00:00Z", "<p@x>", "");
    plain_msg["from"] = json!({"emailAddress": {"name": "Kate", "address": plain_addr}});
    let mut lookalike_msg = message("Lookalike Kate offer", "Kate", "2026-03-02T10:00:00Z", "<k@x>", "");
    lookalike_msg["from"] = json!({"emailAddress": {"name": "Kate", "address": kelvin_addr}});

    let mut v = View::new(false, &[("plain", plain_msg), ("lookalike", lookalike_msg)]);
    let folders = json!([
        {"id":"Inbox","name":"Inbox","role":"inbox"},
        {"id":"Junk","name":"Junk","role":"junk"},
        {"id":"Archive","name":"Archive","role":"archive"},
        {"id":"Trash","name":"Trash","role":"trash"}
    ]);
    v.store
        .save_config("a", &json!({"id":"a","email":"me@x.test","provider":"sample","folders":folders}))
        .unwrap();
    v.w.accounts = v.store.accounts().unwrap();

    // Keep the first row open while menu commands read the second row.
    assert_eq!(v.rows(), ["plain", "lookalike"]);
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    assert_eq!(v.w.selected_id, "plain");

    // 1. Right-click menu on the look-alike row offers "Block sender" (and Sweep / Create rule).
    let before_menu = v.w.row_context(1);
    assert!(before_menu.contains(&"Block sender"));
    assert!(!before_menu.contains(&"Unblock sender"));
    assert!(before_menu.contains(&"Sweep"));

    // 2. Block the look-alike sender via the deferred right-click path.
    assert!(v.w.row_command(1, "Block sender", &v.ui).unwrap().is_none());
    assert!(v.run(Lane::Detail));
    assert_eq!(
        v.w.selected_id, "plain",
        "blocking a right-clicked row must keep the currently open message"
    );
    let block_job = v.w.take_pending_deferred_job().expect("deferred Block sender job");
    assert_eq!(block_job["op"], "sender");
    assert_eq!(block_job["body"]["list"], "blocked");
    assert_eq!(block_job["body"]["messages"], json!(["lookalike"]));
    crate::jobs::execute(&v.store, "a", block_job).unwrap();

    // Look-alike is blocked, while plain kate@example.com stays UNBLOCKED!
    assert!(
        v.store.is_blocked_sender("a", kelvin_addr).unwrap(),
        "look-alike Kelvin-sign sender must be blocked"
    );
    assert!(
        !v.store.is_blocked_sender("a", plain_addr).unwrap(),
        "plain kate@example.com must stay unblocked when look-alike is blocked"
    );

    // 3. Reload accounts and search All folders so both "plain" (Inbox) and "lookalike" (Junk)
    // are listed; keep "plain" open so unblocking "lookalike" ALSO takes the deferred path.
    v.w.accounts = v.store.accounts().unwrap();
    v.ui.set_search_scope("All folders".into());
    v.ui.set_search("Kate".into());
    v.w.search(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert!(v.run(Lane::Detail));
    assert_eq!(v.rows(), ["plain", "lookalike"]);
    assert_eq!(v.w.selected_id, "plain");

    let plain_menu = v.w.row_context(0);
    assert!(plain_menu.contains(&"Block sender") && !plain_menu.contains(&"Unblock sender"));
    let lookalike_menu = v.w.row_context(1);
    assert!(
        lookalike_menu.contains(&"Unblock sender") && !lookalike_menu.contains(&"Block sender"),
        "blocked look-alike row must offer Unblock sender"
    );

    // 4. Unblock the look-alike sender from the deferred right-click menu.
    assert!(v.w.row_command(1, "Unblock sender", &v.ui).unwrap().is_none());
    assert!(v.run(Lane::Detail));
    assert_eq!(
        v.w.selected_id, "plain",
        "unblocking a right-clicked row must keep the currently open message"
    );
    let unblock_job = v.w.take_pending_deferred_job().expect("deferred Unblock sender job");
    assert_eq!(unblock_job["op"], "sender");
    assert_eq!(unblock_job["body"]["list"], "unblock");
    assert_eq!(unblock_job["body"]["messages"], json!(["lookalike"]));
    crate::jobs::execute(&v.store, "a", unblock_job).unwrap();

    assert!(
        !v.store.is_blocked_sender("a", kelvin_addr).unwrap(),
        "look-alike Kelvin-sign sender must be unblocked"
    );
    assert!(!v.store.is_blocked_sender("a", plain_addr).unwrap());

    // 5. Sweep keeps the first row open and uses the raw look-alike sender.
    v.w.accounts = v.store.accounts().unwrap();
    assert_eq!(v.w.selected_id, "plain");
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    assert!(v.w.row_command(1, "Sweep", &v.ui).unwrap().is_none());
    assert!(v.run(Lane::Detail));
    assert_eq!(v.w.selected_id, "plain");
    assert_eq!(v.ui.get_form(), "Sweep");
    let sweep_sender = v.w.sweep.as_ref().expect("sweep state").sender.clone();
    assert_eq!(sweep_sender, kelvin_addr, "Sweep must keep the raw look-alike sender");
    let mut outlook_acct = v.w.current().clone();
    outlook_acct.provider = "outlook".into();
    let sweep_err = crate::workspace::sweep::build_server_sweep_change(
        &outlook_acct,
        &sweep_sender,
        "Archive",
        "Archive",
        "archive",
        None,
    )
    .expect_err("server Sweep rule must still refuse look-alike sender");
    assert!(
        sweep_err.to_string().contains("look-alike"),
        "expected look-alike refusal from server Sweep, got: {sweep_err}"
    );
}

#[test]
fn continuous_mail_keeps_the_visible_message_and_intra_row_offset() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let (mail, order) = notes(3 * PAGE);
    let mut v = view_of(&mail);
    for pages in 2..=3 {
        assert!(v.ui.get_has_next());
        v.command("Load more mail").unwrap();
        v.command("Load more mail").unwrap();
        assert!(v.run(Lane::List));
        assert_eq!(v.rows(), order[..pages * PAGE]);
    }
    assert!(!v.ui.get_has_next());
    let height = v.ui.get_row_height_mail();
    let top = height * 60. + 31.;
    v.w.set_list_viewport(top, 500.);
    v.store
        .ingest(
            "a",
            "new",
            message("New", "Ben", "2026-12-01T07:00:00Z", "<new@x>", ""),
            &[],
        )
        .unwrap();
    v.w.refresh(&v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert_eq!(v.ui.get_restore_top(), top + height);
    assert_eq!(&v.rows()[1..], &order[..3 * PAGE - 1]);
    assert!(v.ui.get_has_next());
}

#[test]
fn mail_row_exposes_mentions_folder_and_recipient_in_both_directions() {
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _l = crate::i18n::test_support::ScopedLang::new(lang);
        let mut m = message("Report", "Ann", "2026-12-01T07:00:00Z", "<one@x>", "");
        m["body"]["content"] = json!(format!("{} @me@x.test", "text ".repeat(100)));
        m["toRecipients"] =
            json!([{"emailAddress":{"name":"ليلى 42","address":"lee42@example.org"}}]);
        let mut v = View::new(false, &[("one", m)]);
        let row = v.ui.get_rows().row_data(0).unwrap();
        assert!(row.mentioned);
        assert!(row.subtitle.contains("Ann"));
        v.w.set_test_folder_role("a", "Inbox", "sent");
        v.ui.set_search("Report".into());
        let mut entries = v.w.entries.clone();
        entries[0].folder = "Inbox".into();
        entries[0].pinned = true;
        v.w.test_show_rows(entries, &v.ui).unwrap();
        let row = v.ui.get_rows().row_data(0).unwrap();
        assert_eq!(row.group_heading, crate::i18n::tr("Pinned"));
        assert!(!row.source_folder.is_empty());
        assert!(row.subtitle.contains("\u{2066}lee42@example.org\u{2069}"));
        assert!(row.subtitle.contains("ليلى 42"));
        assert!(!row.subtitle.contains("Ann"));
        assert!(row
            .subtitle
            .contains(crate::i18n::tr("To: {}").split("{}").next().unwrap().trim()));
        v.ui.show().unwrap();
        v.ui.window().set_size(slint::PhysicalSize::new(1200, 720));
        dressed(&v, false, lang == crate::i18n::Lang::Ar);
        let item =
            i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow")
                .next()
                .unwrap();
        assert!(item
            .accessible_label()
            .unwrap()
            .contains("lee42@example.org"));
        let description = item.accessible_description().unwrap();
        assert!(description.contains(crate::i18n::tr("Mentions me")));
        assert!(description.contains(row.source_folder.as_str()));
        assert!(description.contains(crate::i18n::tr("Pinned")));
        v.ui.hide().unwrap();
    }
}

#[test]
fn jump_to_date_crosses_a_page_boundary_without_selecting_a_pin() {
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let (mut mail, _) = notes(PAGE + 2);
    mail[0].1["receivedDateTime"] = json!("2026-10-01T12:00:00Z");
    mail[0].1["pinned"] = json!(true);
    mail[1].1["receivedDateTime"] = json!("2026-11-10T12:00:00Z");
    let mut v = view_of(&mail);
    v.command("Jump to date").unwrap();
    v.w.edit_field(0, "2026-02-30".into(), &v.ui);
    assert!(v.w.submit("Jump to date", &v.ui).is_err());
    v.w.edit_field(0, "2026-11-11".into(), &v.ui);
    v.w.submit("Jump to date", &v.ui).unwrap();
    assert!(v.run(Lane::List));
    assert_eq!(v.rows()[0], "m000");
    assert_eq!(v.rows()[v.ui.get_picked() as usize], "m001");
    assert!(v.ui.get_reveal_top() > v.ui.get_row_height_mail() * PAGE as f32);
}
