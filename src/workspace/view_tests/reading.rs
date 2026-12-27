use super::*;
use std::{cell::RefCell, rc::Rc, time::Duration};

#[test]
fn delayed_read_is_cancelled_before_new_detail_arrives() {
    i_slint_backend_testing::init_no_event_loop();
    let mut v = parity_view();
    v.ui.set_read_seconds(3);
    let due = Rc::new(RefCell::new(0));
    let ticks = due.clone();
    v.ui.on_read_due(move || *ticks.borrow_mut() += 1);
    let log = Rc::new(RefCell::new(Vec::new()));
    let seen = log.clone();
    v.ui.on_queue_read(move |_, id| {
        seen.borrow_mut().push(id.to_string());
        true
    });
    v.w.pick(1, &v.ui).unwrap();
    assert!(v.run(Lane::Detail));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(2));
    assert!(log.borrow().is_empty());
    v.w.pick(0, &v.ui).unwrap();
    i_slint_backend_testing::mock_elapsed_time(Duration::from_secs(2));
    assert_eq!(*due.borrow(), 0);
    assert!(v.run(Lane::Detail));
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(3100));
    assert_eq!(*due.borrow(), 1);
    v.w.read_due(&v.ui);
    v.w.read_due(&v.ui);
    assert_eq!(*log.borrow(), ["a"]);
    assert!(v.w.entries[1].unread);
}

#[test]
fn leaving_marks_only_the_previous_open_message_and_manual_mode_never_marks() {
    let mut v = parity_view();
    let log = Rc::new(RefCell::new(Vec::new()));
    let seen = log.clone();
    v.ui.on_queue_read(move |_, id| {
        seen.borrow_mut().push(id.to_string());
        true
    });
    v.ui.set_read_on_change(true);
    for i in [1, 1] {
        v.w.pick(i, &v.ui).unwrap();
        v.run(Lane::Detail);
        assert!(log.borrow().is_empty());
    }
    v.w.pick(0, &v.ui).unwrap();
    assert_eq!(*log.borrow(), ["b"]);
    v.run(Lane::Detail);
    v.ui.set_auto_read(false);
    v.w.pick(1, &v.ui).unwrap();
    v.run(Lane::Detail);
    assert_eq!(*log.borrow(), ["b"]);
}

#[test]
fn reading_options_survive_reopening_profile() {
    let temp = tempfile::tempdir().unwrap();
    let v = parity_view();
    let store = Store::open(temp.path()).unwrap();
    assert_eq!(
        store.reading_preferences().unwrap(),
        crate::reading::Preferences::default()
    );
    v.ui.set_read_seconds(17);
    v.ui.set_read_on_change(true);
    v.ui.set_list_width(420);
    v.ui.set_reading_layout(1);
    v.ui.set_reader_first(true);
    v.ui.set_preview_lines(3);
    v.ui.set_list_avatars(false);
    v.ui.set_row_density(2);
    v.ui.set_app_density(0);
    v.ui.set_text_percent(200);
    let prefs = crate::reading::Preferences::capture(&v.ui);
    store.set_reading_preferences(&prefs).unwrap();
    drop(store);
    let saved = Store::open(temp.path())
        .unwrap()
        .reading_preferences()
        .unwrap();
    let restored = Desktop::new().unwrap();
    saved.apply(&restored);
    assert_eq!(crate::reading::Preferences::capture(&restored), prefs);
}

#[test]
fn narrow_reading_geometry_and_row_metrics_in_both_directions() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let _lang = crate::i18n::test_support::ScopedLang::new(lang);
        let v = parity_view();
        let ui = &v.ui;
        crate::i18n::apply_ui_lang(ui);
        ui.set_profile_loaded(true);
        ui.show().unwrap();
        ui.window().set_size(slint::LogicalSize::new(870., 510.));
        ui.set_show_folders(false);
        ui.set_list_width(360);
        for scale in [100, 200] {
            ui.set_text_percent(scale);
            slint::platform::update_timers_and_animations();
            if scale == 200 {
                // Slint only exposes items intersecting the scroll viewport.
                // Pan toward the divider so both panes are visible together.
                let width = 870.;
                ui.invoke_pan_surface(-width, -200.);
                ui.invoke_pan_surface(width / 2., 0.);
            }
            for layout in [0, 1, 2] {
                ui.set_reading_layout(layout);
                let list = ElementHandle::find_by_element_id(ui, "Desktop::message-list")
                    .next()
                    .unwrap();
                let reader = ElementHandle::find_by_element_id(ui, "Desktop::reading-panel").next();
                if layout == 2 {
                    assert!(reader.is_none());
                    continue;
                }
                let pane = reader.unwrap();
                assert!(pane.size().height > 0. && list.size().height > 0.);
                if layout == 1 {
                    assert!(
                        pane.absolute_position().y
                            >= list.absolute_position().y + list.size().height - 1.
                    );
                } else {
                    assert_eq!(
                        pane.absolute_position().x < list.absolute_position().x,
                        ui.get_rtl()
                    );
                }
            }
        }
        ui.set_text_percent(100);
        ui.invoke_pan_surface(0., 0.);
        slint::platform::update_timers_and_animations();
        ui.set_reading_layout(0);
        ui.set_list_width(300);
        let find = |id: &str| ElementHandle::find_by_element_id(ui, id).next();
        assert_eq!(find("Desktop::message-list").unwrap().size().width, 300.);
        let picture = if ui.get_rtl() {
            "Desktop::list-picture-rtl"
        } else {
            "Desktop::list-picture"
        };
        assert!(find(picture).is_some());
        ui.set_list_avatars(false);
        assert!(find(picture).is_none());
        ui.set_list_avatars(true);
        for lines in 0..=3 {
            ui.set_preview_lines(lines);
            assert_eq!(find("Desktop::list-preview").is_some(), lines > 0);
            let mut last = 0.;
            for density in 0..=2 {
                ui.set_row_density(density);
                let height = ui.get_row_height_mail();
                assert!(height > last);
                last = height;
                ui.set_list_avatars(false);
                assert_eq!(height, ui.get_row_height_mail());
                ui.set_list_avatars(true);
            }
        }
        ui.set_reading_layout(2);
        ui.set_active_pane(2);
        ui.invoke_cycle_pane(1);
        assert_eq!(ui.get_active_pane(), 0, "F6 skips a hidden reader");
        ui.hide().unwrap();
    }
}

#[test]
fn settings_actions_apply_independently_and_report_checked_state() {
    use i_slint_backend_testing::ElementHandle;
    i_slint_backend_testing::init_no_event_loop();
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let ui = Desktop::new().unwrap();
    crate::i18n::apply_ui_lang(&ui);
    ui.set_profile_loaded(true);
    ui.set_mode("Settings".into());
    ui.show().unwrap();
    // The reading section precedes About, below the initial viewport.
    use slint::{platform::WindowEvent, LogicalPosition, LogicalSize};
    ui.window().set_size(LogicalSize::new(1180., 1200.));
    let position = LogicalPosition::new(720., 450.);
    ui.window()
        .dispatch_event(WindowEvent::PointerMoved { position });
    ui.window().dispatch_event(WindowEvent::PointerScrolled {
        position,
        delta_x: 0.,
        delta_y: -20_000.,
    });
    i_slint_backend_testing::mock_elapsed_time(Duration::from_millis(300));
    let button = |label: &str| {
        ElementHandle::find_by_accessible_label(&ui, label)
            .next()
            .unwrap_or_else(|| panic!("missing button {label}"))
    };
    button("Left").invoke_accessible_default_action();
    assert!(ui.get_reader_first());
    assert_eq!(ui.get_reading_layout(), 0);
    button("Bottom").invoke_accessible_default_action();
    assert!(!ui.get_reader_first());
    assert_eq!(ui.get_reading_layout(), 1);
    assert_eq!(button("Bottom").accessible_checked(), Some(true));
    button("After 5 seconds").invoke_accessible_default_action();
    assert_eq!(ui.get_read_seconds(), 5);
    button("Increase Delay in seconds").invoke_accessible_default_action();
    assert_eq!(ui.get_read_seconds(), 6);
    button("Increase Application text size").invoke_accessible_default_action();
    assert_eq!(ui.get_text_percent(), 110);
    assert_eq!(ui.get_mail_zoom(), 100);
    assert_eq!(ui.get_list_width(), 324);
    assert_eq!(ui.get_reading_layout(), 1);
    ui.hide().unwrap();
}
