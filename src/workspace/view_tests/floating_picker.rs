use super::*;
use i_slint_backend_testing::ElementHandle as Element;
use slint::{platform::Key, LogicalPosition, LogicalSize};

fn choices() -> slint::ModelRc<slint::SharedString> {
    model((0..12).map(|i| format!("Folder {i}").into()).collect())
}

fn sweep(height: f32) -> View {
    let mut v = setup_account_view("sample", false, false, false);
    v.ui.window().set_size(LogicalSize::new(1280., height));
    v.ui.show().unwrap();
    v.command("Sweep").unwrap();
    v.ui.set_sweep_destinations(choices());
    v.ui.set_sweep_action_needs_folder(true);
    settled(&v);
    v
}

fn combo(v: &View, label: &str) -> Element {
    Element::find_by_accessible_label(&v.ui, label)
        .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::Combobox))
        .unwrap_or_else(|| panic!("missing {label}"))
}

fn bounds(e: &Element) -> (LogicalPosition, LogicalSize) {
    (e.absolute_position(), e.size())
}

fn center(e: &Element) -> LogicalPosition {
    let (p, s) = bounds(e);
    LogicalPosition::new(p.x + s.width / 2., p.y + s.height / 2.)
}

fn open(v: &View) {
    click(v, center(&combo(v, "Destination folder")));
    settled(v);
    assert_eq!(v.ui.get_open_combo_id(), "sweep-local-dest");
}

fn row(v: &View, label: &str) -> Element {
    Element::find_by_accessible_label(&v.ui, label)
        .find(|e| e.accessible_role() == Some(i_slint_backend_testing::AccessibleRole::ListItem))
        .unwrap_or_else(|| panic!("missing {label}"))
}

#[test]
fn sweep_floats_over_footer_and_picks_beyond_card() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let v = sweep(1200.);
    let card = Element::find_by_element_id(&v.ui, "Desktop::formcard")
        .next()
        .unwrap();
    let before = (bounds(&card), bounds(&combo(&v, "When")));
    let picked = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
    let results = picked.clone();
    v.ui.on_sweep_change(move |key, value| {
        results
            .borrow_mut()
            .push((key.to_string(), value.to_string()))
    });
    for keyboard in [false, true] {
        open(&v);
        assert_eq!(before, (bounds(&card), bounds(&combo(&v, "When"))));
        let (field, size) = bounds(&combo(&v, "Destination folder"));
        let (first, row_size) = bounds(&row(&v, "Folder 0"));
        assert!((first.x - field.x).abs() < 12. && row_size.width >= size.width - 36.);
        assert!(first.y > field.y + size.height);
        let target = center(&row(&v, "Folder 9"));
        assert!(target.y > card.absolute_position().y + card.size().height);
        if keyboard {
            for _ in 0..9 {
                press_keys(&v, &[Key::DownArrow.into()]);
            }
            press_keys(&v, &[Key::Return.into()]);
        } else {
            click(&v, target);
        }
        settled(&v);
        assert_eq!(
            picked.borrow_mut().pop(),
            Some(("local-dest".into(), "9".into()))
        );
        assert_eq!(v.ui.get_open_combo_id(), "");
    }
}

#[test]
fn short_window_opens_above_and_resize_dismisses_or_repositions() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let v = sweep(720.);
    open(&v);
    assert!(center(&row(&v, "Folder 9")).y < combo(&v, "Destination folder").absolute_position().y);
    v.ui.window().set_size(LogicalSize::new(1120., 1200.));
    settled(&v);
    if !v.ui.get_open_combo_id().is_empty() {
        assert!(center(&row(&v, "Folder 0")).y > center(&combo(&v, "Destination folder")).y);
    }
}

#[test]
fn outside_click_is_consumed_and_escape_returns_focus() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let v = sweep(1200.);
    open(&v);
    click(&v, center(&combo(&v, "Action")));
    settled(&v);
    assert_eq!(v.ui.get_open_combo_id(), "");
    assert_eq!(v.ui.get_form(), "Sweep");
    open(&v);
    press_keys(&v, &[Key::Escape.into()]);
    settled(&v);
    assert_eq!(v.ui.get_open_combo_id(), "");
    assert_eq!(v.ui.get_form(), "Sweep");
    press_keys(&v, &[Key::DownArrow.into()]);
    settled(&v);
    assert_eq!(v.ui.get_open_combo_id(), "sweep-local-dest");
}

#[test]
fn long_paths_grow_towards_the_left_in_rtl() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let v = sweep(1200.);
    v.ui.set_rtl(true);
    v.ui.set_sweep_destinations(model(vec![
        "Folder 0".into(),
        "Projects/".repeat(11).into(),
    ]));
    settled(&v);
    let (p, s) = bounds(&combo(&v, "Destination folder"));
    open(&v);
    let (r, size) = bounds(&row(&v, "Folder 0"));
    assert!(r.x >= 8. && r.x < p.x - 40., "{p:?} {r:?}");
    assert!((r.x + size.width - p.x - s.width).abs() < 30.);
}

#[test]
fn rule_list_floats() {
    check_rule(false);
}

#[test]
fn editable_header_list_floats() {
    check_rule(true);
}

fn check_rule(header: bool) {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let v = setup_account_view("imap", false, false, false);
    v.ui.window().set_size(LogicalSize::new(1280., 900.));
    v.ui.show().unwrap();
    v.ui.set_form("New rule".into());
    v.ui.set_fields(model(vec![
        Field {
            choices: choices(),
            ..field("Folder", String::new())
        },
        Field {
            choices: choices(),
            editable_choices: true,
            ..field("Header", String::new())
        },
        field("Last", String::new()),
    ]));
    settled(&v);
    let last = || {
        Element::find_by_accessible_label(&v.ui, "Last")
            .next()
            .unwrap()
            .absolute_position()
    };
    let before = last();
    let picked = std::rc::Rc::new(std::cell::RefCell::new(None));
    let result = picked.clone();
    v.ui.on_change_field(move |i, value| *result.borrow_mut() = Some((i, value.to_string())));
    for select in [false, true] {
        if header {
            v.ui.set_rule_picker_open_index(1);
        } else {
            v.ui.set_open_combo_id("field-0".into());
        }
        settled(&v);
        assert_eq!(last(), before);
        assert!(center(&row(&v, "Folder 9")).y > before.y);
        if select {
            press_keys(&v, &[Key::End.into()]);
            press_keys(&v, &[Key::Return.into()]);
            assert_eq!(
                picked.borrow_mut().take(),
                Some((i32::from(header), "Folder 11".into()))
            );
        } else {
            press_keys(&v, &[Key::Escape.into()]);
        }
        settled(&v);
        assert_eq!(v.ui.get_rule_picker_open_index(), -1);
        assert_eq!(v.ui.get_open_combo_id(), "");
        assert_eq!(v.ui.get_form(), "New rule");
    }
}

#[test]
fn switching_tabs_or_dialogs_clears_the_picker() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let v = sweep(1200.);
    open(&v);
    v.ui.set_sweep_tab("server".into());
    settled(&v);
    assert_eq!(v.ui.get_open_combo_id(), "");
    v.ui.set_sweep_tab("local".into());
    settled(&v);
    open(&v);
    v.ui.set_form("Run rule now".into());
    settled(&v);
    assert_eq!(v.ui.get_open_combo_id(), "");
    assert!(Element::find_by_accessible_label(&v.ui, "Folder 9")
        .next()
        .is_none());
}

#[test]
fn messages_to_sweep_matches_preview_and_saved_rule() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    // The fixture messages are dated December 10, 15 and 19. Pin the clock for both jobs.
    let now = chrono::DateTime::parse_from_rfc3339("2026-12-21T12:00:00Z")
        .unwrap()
        .timestamp_micros();
    let options = [
        "All messages",
        "All except the latest",
        "Only messages older than",
    ];
    for (index, mode, count, scope, extra) in [
        (0, "all", 3, "All messages", None),
        (
            1,
            "keep-latest",
            2,
            "Keep latest 1",
            Some(json!({"field":"keepLatest","op":"keep","value":"1"})),
        ),
        (
            2,
            "older-than",
            1,
            "Older than 8 days",
            Some(json!({"field":"age","op":"older than","value":"8"})),
        ),
    ] {
        let mut v = sweep(1200.);
        v.w.sweep_change("match-domain", "true", &v.ui);
        v.w.sweep_change("when", "future", &v.ui);
        settled(&v);
        let event = std::rc::Rc::new(std::cell::RefCell::new(None));
        let result = event.clone();
        v.ui.on_sweep_change(move |k, s| {
            *result.borrow_mut() = Some((k.to_string(), s.to_string()))
        });
        click(&v, center(&combo(&v, "Messages to sweep")));
        settled(&v);
        assert_eq!(
            v.ui.get_sweep_keep_choices()
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>(),
            options
        );
        click(&v, center(&row(&v, options[index])));
        settled(&v);
        let (key, value) = event.borrow_mut().take().unwrap();
        assert_eq!((key.as_str(), value.as_str()), ("keep-mode", mode));
        v.w.sweep_change(&key, &value, &v.ui);
        if mode == "older-than" {
            v.w.sweep_change("older-days", "8", &v.ui);
        }
        settled(&v);
        let has = |label: &str| {
            Element::find_by_accessible_label(&v.ui, label)
                .next()
                .is_some()
        };
        assert_eq!(
            has("Number of latest messages to keep"),
            mode == "keep-latest"
        );
        assert_eq!(has("Age in days"), mode == "older-than");
        let preview = v.w.take_pending_sweep_preview().unwrap();
        let result = v.store.preview_sweep("a", &preview["body"], now).unwrap();
        assert_eq!(result["count"], count);
        v.w.finish_sweep_preview(result, &v.ui);
        assert_eq!(
            v.ui.get_sweep_preview().as_str(),
            crate::workspace::sweep::format_sweep_preview("move", count)
        );
        let job = v.w.submit("Sweep", &v.ui).unwrap().unwrap();
        assert_eq!(v.store.sweep("a", &job["body"], now).unwrap(), count);
        let rules = v.store.rules("a").unwrap();
        assert_eq!(rules.len(), 1);
        let mut expected = vec![
            json!({"field":"sender","op":"domain","value":"x.test"}),
        ];
        expected.extend(extra);
        assert_eq!(rules[0]["conditions"], json!(expected));
        assert_eq!(rules[0]["name"], format!("Sweep: @x.test ({scope})"));
    }
}
