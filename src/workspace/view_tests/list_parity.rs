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
    assert_eq!(v.ui.get_status(), "3 items selected.");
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
    let _l = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let v = sample_view();
    assert_eq!(v.ui.get_mail_zoom(), 100);
    // Shortcuts step zoom in, out, and reset.
    assert_eq!(
        crate::handle_shortcut(&v.ui, "+", true, false, false, false, |_| {}, |_| {}),
        "Zoom in"
    );
    assert_eq!(v.ui.get_mail_zoom(), 110);
    assert_eq!(
        crate::handle_shortcut(&v.ui, "-", true, false, false, false, |_| {}, |_| {}),
        "Zoom out"
    );
    assert_eq!(v.ui.get_mail_zoom(), 100);
    // Arabic-Indic 0 resets zoom too.
    v.ui.set_mail_zoom(140);
    assert_eq!(
        crate::handle_shortcut(&v.ui, "٠", true, false, false, false, |_| {}, |_| {}),
        "Reset zoom"
    );
    assert_eq!(v.ui.get_mail_zoom(), 100);

    // Store persists zoom clamped to 70..=200.
    v.store.set_mail_zoom(135).unwrap();
    assert_eq!(v.store.mail_zoom().unwrap(), 135);
    v.store.set_mail_zoom(999).unwrap();
    assert_eq!(v.store.mail_zoom().unwrap(), 200);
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

    // Wire real right-click callback and auto-read spy.
    let auto_reads = Rc::new(std::cell::Cell::new(0usize));
    let ar = auto_reads.clone();
    v.ui.set_auto_read(true);
    v.ui.on_queue_read(move |_, _| {
        ar.set(ar.get() + 1);
        true
    });
    let menu_items_for_row1 = v.w.row_context(1);
    assert!(menu_items_for_row1.contains(&"Sweep"));
    assert!(menu_items_for_row1.contains(&"Create rule from this message"));
    assert!(menu_items_for_row1.contains(&"Copy to"));
    assert!(menu_items_for_row1.contains(&"Block sender"));
    assert!(menu_items_for_row1.contains(&"Report phishing"));
    assert!(menu_items_for_row1.contains(&"Print"));
    assert!(menu_items_for_row1.contains(&"View message source"));
    // Row 1 is in Projects (not Inbox), so Snooze is hidden even though self.folder is Inbox!
    assert!(!menu_items_for_row1.contains(&"Snooze"));
    // Row 0 is in Inbox, so Snooze IS shown on row 0.
    assert!(v.w.row_context(0).contains(&"Snooze"));

    let items_copy: Vec<SharedString> = menu_items_for_row1.iter().map(|s| (*s).into()).collect();
    v.ui.on_row_context(move |_| model(items_copy.clone()));
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1200, 800));
    update_timers_and_animations();

    // Real right-click on non-open row 1 ("b" from Bob in Projects).
    let rows: Vec<_> = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::mailrow").collect();
    assert_eq!(rows.len(), 2);
    let pos = pointer(&v, rows[1].absolute_position(), rows[1].size().width / 2., 15.);
    v.ui.window().dispatch_event(WindowEvent::PointerMoved { position: pos });
    v.ui.window().dispatch_event(WindowEvent::PointerPressed { position: pos, button: PointerEventButton::Right });
    v.ui.window().dispatch_event(WindowEvent::PointerReleased { position: pos, button: PointerEventButton::Right });
    update_timers_and_animations();
    assert!(v.ui.get_mail_menu().row_count() >= 15);
    assert_eq!(v.ui.get_row_menu_index(), 1);
    // Right-clicking alone must NOT mark row 1 read or change the open message!
    assert_eq!(auto_reads.get(), 0);
    assert_eq!(v.w.selected_id(), "a");

    // 1. Choose Sweep on non-open row 1 -> defers until row 1's detail arrives, does NOT prefill Ann!
    assert!(v.w.row_command(1, "Sweep", &v.ui).unwrap().is_none());
    assert_eq!(v.ui.get_form(), "", "Sweep must wait for clicked row's detail");
    assert!(v.run(Lane::Detail));
    assert_eq!(v.ui.get_form(), "Sweep");
    assert_eq!(auto_reads.get(), 0, "Sweep must not auto-mark the clicked message read");
    let sweep = v.w.sweep.as_ref().expect("Sweep state open");
    assert_eq!(sweep.sender, "bob@x.test", "Sweep must prefill clicked sender, not Ann");
    assert_eq!(sweep.folder_id, "Projects", "Sweep must target clicked message's own folder");
    assert_eq!(sweep.account, "a", "Sweep must target clicked message's account");
    v.w.close_form(&v.ui);

    // 2. Navigate back to row 0 ("a"), then choose Create rule on non-open row 1 -> prefills Bob + account "a".
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    assert_eq!(v.w.selected_id(), "a");
    // If user clicks row 0 before row 1's detail arrives, deferred Create rule is cancelled cleanly.
    assert!(v.w.row_command(1, "Create rule from this message", &v.ui).unwrap().is_none());
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    assert_eq!(v.w.section, "Mail", "cancelling navigation must prevent stale Create rule");

    // Now let row 1's detail arrive -> Create rule navigates to Rules with Bob's seed and queues list job.
    assert!(v.w.row_command(1, "Create rule from this message", &v.ui).unwrap().is_none());
    assert!(v.run(Lane::Detail));
    assert_eq!(v.w.section, "Rules");
    let (seed_acct, seed) = v.w.server.seed.as_ref().expect("Create rule seed set");
    assert_eq!(seed_acct, "a");
    assert_eq!(seed["fromAddresses"][0]["emailAddress"]["address"], "bob@x.test");
    let deferred_job = v.w.take_pending_deferred_job().expect("Create rule list job queued");
    assert_eq!(deferred_job["account"], "a");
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
    v.w.pick_with(1, true, false, &v.ui).unwrap();
    let multi_menu = v.w.row_context(0);
    for hidden in [
        "Reply", "Reply all", "Copy to", "Sweep", "Create rule from this message",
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

        // Keyboard End + Return reaches and activates the last menu item ("View message source").
        press_keys(&v, &[Key::End.into(), Key::Return.into()]);
        assert_eq!(v.ui.get_mail_menu().row_count(), 0);
        assert_eq!(*taken.borrow(), [(0, "View message source".to_owned())]);
        v.ui.hide().unwrap();
    }
}
