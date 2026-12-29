use super::*;
use slint::platform::{update_timers_and_animations, Key};

#[test]
fn recent_move_keeps_the_clicked_row_and_rejects_reordered_folders() {
    let mut v = parity_view();
    v.w.remember_move("a", "Archive");
    let roots = v.w.begin_message_menu(1, false, &v.ui);
    assert!(roots.iter().any(|s| s == ">file"));
    assert!(roots.iter().any(|s| s == "Open in new window"));
    assert!(!roots.iter().any(|s| s == "Move"));
    assert!(v
        .w
        .message_children(">file")
        .iter()
        .any(|s| s == "Recent 0"));
    let job =
        v.w.take_message_action(1, "Recent 0", &v.ui)
            .unwrap()
            .unwrap();
    assert_eq!(job["id"], "b");
    assert_eq!(job["body"]["value"], "Archive");
    v.w.begin_message_menu(1, false, &v.ui);
    v.w.remember_move("a", "Trash");
    assert!(v.w.take_message_action(1, "Recent 0", &v.ui).is_err());
}

#[test]
fn card_deadlines_and_print_use_only_the_individual_message() {
    let mut v = parity_view();
    v.w.thread = vec![
        json!({"id":"a","folder":"Inbox"}),
        json!({"id":"b","folder":"Inbox","address":"sender@example.org"}),
    ];
    for (action, status) in [
        ("Flag tomorrow", "flagged"),
        ("Flag no date", "flagged"),
        ("Mark complete", "complete"),
        ("Clear flag", ""),
    ] {
        v.w.begin_message_menu(1, true, &v.ui);
        let job = v.w.take_message_action(1, action, &v.ui).unwrap().unwrap();
        assert_eq!(job["id"], "b");
        assert_eq!(job["op"], "mail");
        let follow = &job["body"]["followUp"];
        assert_eq!(val(follow, "/flagStatus"), status);
        assert_eq!(follow["dueDateTime"].is_object(), action == "Flag tomorrow");
    }
    v.w.begin_message_menu(1, true, &v.ui);
    v.w.take_message_action(1, "Flag custom", &v.ui).unwrap();
    v.w.edit_field(0, "2030-04-09".into(), &v.ui);
    let job = v.w.submit("Flag", &v.ui).unwrap().unwrap();
    assert_eq!(job["id"], "b");
    assert!(val(&job, "/body/followUp/dueDateTime/dateTime").starts_with("2030-04-09"));
    v.w.close_form(&v.ui);
    v.w.begin_message_menu(1, true, &v.ui);
    v.w.take_message_action(1, "Print", &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    let print = v.w.take_pending_deferred_job().unwrap();
    assert_eq!(print["op"], "print-message");
    assert_eq!(print["id"], "b");
    assert_eq!(v.w.selected_id, "a");
}

#[test]
fn card_export_targets_one_message_and_resets_on_close() {
    let mut v = parity_view();
    v.w.thread = vec![
        json!({"id":"a","folder":"Inbox"}),
        json!({"id":"b","folder":"Inbox","address":"sender@example.org"}),
    ];
    v.w.begin_message_menu(1, true, &v.ui);
    v.w.take_message_action(1, "Export message", &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    let job = v.w.take_pending_deferred_job().unwrap();
    assert_eq!(job["op"], "message-source");
    assert_eq!(job["id"], "b");
    assert_eq!(v.w.selected_id, "a");
    assert!(v.ui.get_export_source());
    v.w.close_form(&v.ui);
    assert!(!v.ui.get_export_source());
}

#[test]
fn nested_keyboard_drill_down_and_escape_keep_the_row_in_both_directions() {
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let mut v = parity_view();
        crate::i18n::apply_ui_lang(&v.ui);
        let menu = v.w.begin_message_menu(0, false, &v.ui);
        let flags = v.w.message_children(">flag");
        let at = menu.iter().position(|s| s == ">flag").unwrap();
        let taken = Rc::new(std::cell::RefCell::new(None));
        let sink = taken.clone();
        v.ui.on_row_context(move |_| menu.clone());
        v.ui.on_message_children(move |name| {
            assert_eq!(name, ">flag");
            flags.clone()
        });
        v.ui.on_row_command(move |i, item| *sink.borrow_mut() = Some((i, item.to_string())));
        v.ui.show().unwrap();
        v.ui.window().set_size(slint::PhysicalSize::new(870, 510));
        update_timers_and_animations();
        press_keys(&v, &[Key::Shift.into(), Key::F10.into()]);
        update_timers_and_animations();
        for _ in 0..at {
            press_keys(&v, &[Key::DownArrow.into()]);
        }
        let rtl = lang == crate::i18n::Lang::Ar;
        assert_eq!(v.ui.get_rtl(), rtl);
        assert_eq!(
            v.ui.invoke_row_caption(">flag".into()).as_str(),
            crate::i18n::tr("Follow up")
        );
        press_keys(
            &v,
            &[if rtl { Key::LeftArrow } else { Key::RightArrow }.into()],
        );
        assert_eq!(v.ui.get_mail_menu().row_data(0).unwrap(), "Flag today");
        press_keys(&v, &[Key::Escape.into()]);
        assert_eq!(v.ui.get_row_menu_index(), 0);
        assert_eq!(v.ui.get_mail_menu().row_data(at).unwrap(), ">flag");
        press_keys(&v, &[Key::Return.into()]);
        press_keys(&v, &[Key::DownArrow.into()]);
        press_keys(&v, &[Key::Return.into()]);
        assert_eq!(*taken.borrow(), Some((0, "Flag tomorrow".to_string())));
        v.ui.hide().unwrap();
    }
}

#[test]
fn thread_overflow_opens_the_card_menu_and_rejects_a_replaced_card() {
    use i_slint_backend_testing::ElementHandle;
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::Ar);
    let mut v = View::new(
        true,
        &[
            (
                "m2",
                message("Trip", "Ann", "2026-12-09T09:00:00Z", "<m2@x>", ""),
            ),
            (
                "m3",
                message("Re: Trip", "Bo", "2026-12-10T09:00:00Z", "<m3@x>", "<m2@x>"),
            ),
        ],
    );
    crate::i18n::apply_ui_lang(&v.ui);
    v.w.pick(0, &v.ui).unwrap();
    assert!(v.run(Lane::List) && v.run(Lane::Detail));
    v.w.pick(2, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    let card = v.ui.get_thread_before().row_data(0).unwrap();
    let menu = v.w.begin_message_menu(0, true, &v.ui);
    assert!(menu.iter().any(|s| s == ">read"));
    assert!(menu.iter().any(|s| s == "Open in new window"));
    assert!(v
        .w
        .message_children(">read")
        .iter()
        .any(|s| s == "Export message"));
    v.ui.on_card_context(move |i| {
        assert_eq!(i, 0);
        menu.clone()
    });
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1450, 900));
    update_timers_and_animations();
    let label = crate::i18n::tr_fmt("Message actions for {}", &[&card.sender]);
    ElementHandle::find_by_accessible_label(&v.ui, &label)
        .next()
        .unwrap()
        .invoke_accessible_default_action();
    update_timers_and_animations();
    assert_eq!(v.ui.get_row_menu_index(), 0);
    assert_eq!(v.w.selected_id, "m2");
    v.w.thread.swap(0, 1);
    assert!(v.w.take_message_action(0, "Trash", &v.ui).is_err());
    v.ui.hide().unwrap();
}

#[test]
fn training_and_sender_actions_stay_with_the_card_and_its_folder() {
    let mut v = parity_view();
    v.w.thread = vec![json!({"id":"b","folder":"Inbox","address":"bob@x.test","sender":"Bob"})];
    v.w.begin_message_menu(0, true, &v.ui);
    let job =
        v.w.take_message_action(0, "Always move to Other", &v.ui)
            .unwrap()
            .unwrap();
    assert_eq!(job["body"]["address"], "bob@x.test");
    assert_eq!(job["body"]["classifyAs"], crate::focused::OTHER);
    v.w.thread[0]["folder"] = json!("Sent");
    let roots = v.w.begin_message_menu(0, true, &v.ui);
    assert!(!roots.iter().any(|s| s == ">focus" || s == ">later"));
    v.w.take_message_action(0, "Never block sender", &v.ui)
        .unwrap();
    assert!(v.run(Lane::Detail));
    let job = v.w.take_pending_deferred_job().unwrap();
    assert_eq!(job["body"]["list"], "safe");
    assert_eq!(job["body"]["messages"], json!(["b"]));
    assert_eq!(job["body"]["address"], "bob@x.test");
}

#[test]
fn message_menu_offers_markdown_and_mbox_export_in_english_and_arabic() {
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let mut v = parity_view();
        crate::i18n::apply_ui_lang(&v.ui);
        let _roots = v.w.begin_message_menu(0, false, &v.ui);
        let read_items = v.w.message_children(">read");
        assert!(read_items.iter().any(|s| s == "Export as Markdown"));
        assert!(read_items.iter().any(|s| s == "Export as mbox"));
        let md_caption = v.ui.invoke_row_caption("Export as Markdown".into());
        let mbox_caption = v.ui.invoke_row_caption("Export as mbox".into());
        assert_eq!(md_caption.as_str(), crate::i18n::tr("Export as Markdown"));
        assert_eq!(mbox_caption.as_str(), crate::i18n::tr("Export as mbox"));
        if lang == crate::i18n::Lang::Ar {
            assert_ne!(md_caption.as_str(), "Export as Markdown");
            assert_ne!(mbox_caption.as_str(), "Export as mbox");
        }
        v.w.take_message_action(0, "Export as Markdown", &v.ui)
            .unwrap();
        assert!(v.run(Lane::Detail));
        let job = v.w.take_pending_deferred_job().unwrap();
        assert_eq!(job["op"], "export-markdown");
    }
}
