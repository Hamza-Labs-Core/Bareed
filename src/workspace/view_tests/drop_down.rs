//! Bareed's own drop-down, the choices marked in Settings, and the colour of
//! the zoom bar.
use super::*;
use i_slint_backend_testing::{AccessibleRole, ElementHandle as Element};
use slint::platform::{Key, WindowEvent};

/// A mailbox with the filter panel open, in one language and theme.
fn filters(lang: crate::i18n::Lang, dark: bool) -> (crate::i18n::test_support::ScopedLang, View) {
    let guard = crate::i18n::test_support::ScopedLang::new(lang);
    let mail = message("Summer cover", "Otis", "2026-05-12T09:00:00Z", "<a@example.com>", "");
    let mut v = View::new(false, &[("a", mail)]);
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1440, 900));
    dressed(&v, dark, lang == crate::i18n::Lang::Ar);
    v.ui.window().dispatch_event(WindowEvent::WindowActiveChanged(true));
    v.run(Lane::Detail);
    settled(&v);
    Element::find_by_accessible_label(&v.ui, &crate::i18n::tr_str("Search filters"))
        .next().expect("the filter button").invoke_accessible_default_action();
    settled(&v);
    (guard, v)
}
fn combo(v: &View, label: &str) -> Element {
    let label = crate::i18n::tr_str(label);
    // Its own statement: the search borrows the label until its end.
    let found = Element::find_by_accessible_label(&v.ui, &label)
        .find(|e| e.accessible_role() == Some(AccessibleRole::Combobox));
    found.unwrap_or_else(|| panic!("no drop-down {label}"))
}
fn key(v: &View, key: impl Into<slint::SharedString>) {
    let text: slint::SharedString = key.into();
    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text });
    settled(v);
}
/// The key is still held down.
fn held(v: &View, key: impl Into<slint::SharedString>) {
    v.ui.window().dispatch_event(WindowEvent::KeyPressRepeated { text: key.into() });
    settled(v);
}
/// What a screen reader is told in the open list.
fn marked(v: &View) -> String {
    let list: Vec<_> = Element::find_by_element_id(&v.ui, "DropDown::list-keys").collect();
    assert_eq!(list.len(), 1, "open lists");
    assert_eq!(list[0].accessible_role(), Some(AccessibleRole::ListItem));
    list[0].accessible_label().unwrap().to_string()
}
fn is_open(v: &View, label: &str) -> bool {
    combo(v, label).accessible_expanded() == Some(true)
}
fn shown(v: &View, label: &str) -> String {
    combo(v, label).accessible_value().unwrap().to_string()
}
fn click_on(v: &View, e: &Element) {
    let (p, s) = (e.absolute_position(), e.size());
    click(v, slint::LogicalPosition::new(p.x + 20., p.y + s.height / 2.));
    settled(v);
}
/// Clicks a choice in the open list. `absolute_position` is the place inside
/// the list; this click knows where in the window the list is.
fn pick(v: &View, choice: &str) {
    Element::find_by_element_id(&v.ui, "DropDown::row")
        .find(|r| r.accessible_label().as_deref() == Some(choice)).expect("the choice")
        .mock_single_click(slint::platform::PointerEventButton::Left);
    settled(v);
}
/// The searches asked for from now on.
fn asked(v: &View) -> std::rc::Rc<std::cell::RefCell<Vec<String>>> {
    let asked = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
    let to = asked.clone();
    v.ui.on_search_filter(move |choice| to.borrow_mut().push(choice.to_string()));
    asked
}
fn contrast(a: slint::Color, b: slint::Color) -> f64 {
    let lum = |c: slint::Color| {
        [(c.red(), 0.2126), (c.green(), 0.7152), (c.blue(), 0.0722)].iter().map(|(v, by)| {
            let s = f64::from(*v) / 255.;
            by * if s <= 0.03928 { s / 12.92 } else { ((s + 0.055) / 1.055).powf(2.4) }
        }).sum::<f64>()
    };
    let (a, b) = (lum(a), lum(b));
    (a.max(b) + 0.05) / (a.min(b) + 0.05)
}

#[test]
fn the_arrow_is_at_the_end_of_the_reading_direction() {
    for (lang, rtl) in [(crate::i18n::Lang::En, false), (crate::i18n::Lang::Ar, true)] {
        let (_lang, v) = filters(lang, false);
        let arrows: Vec<_> = Element::find_by_element_id(&v.ui, "DropDown::arrow").collect();
        assert!(arrows.len() >= 4, "{} arrows", arrows.len());
        for label in ["Search in", "Received", "Folder", "Category"] {
            let field = combo(&v, label);
            let (at, size) = (field.absolute_position(), field.size());
            let inside: Vec<_> = arrows.iter().map(|a| a.absolute_position())
                .filter(|p| p.x >= at.x && p.x < at.x + size.width && p.y >= at.y && p.y < at.y + size.height)
                .collect();
            assert_eq!(inside.len(), 1, "{label}");
            assert_eq!(inside[0].x < at.x + size.width / 2., rtl, "{label}, right to left: {rtl}");
        }
        v.ui.hide().unwrap();
    }
}

#[test]
fn keys_open_the_list_and_change_the_choice() {
    let (_lang, v) = filters(crate::i18n::Lang::En, false);
    let asked = asked(&v);
    let field = combo(&v, "Received");
    assert_eq!(field.accessible_value().as_deref(), Some("Any time"));
    assert_eq!(field.accessible_expanded(), Some(false));

    // A click opens the list, and Escape closes it with the choice as it was.
    click(&v, slint::LogicalPosition::new(field.absolute_position().x + 20., field.absolute_position().y + 10.));
    settled(&v);
    assert_eq!(combo(&v, "Received").accessible_expanded(), Some(true));
    key(&v, Key::Escape);
    assert_eq!(combo(&v, "Received").accessible_expanded(), Some(false));
    assert!(asked.borrow().is_empty());

    // Closed, the arrows change the choice; at the first one, up does nothing.
    key(&v, Key::UpArrow);
    assert!(asked.borrow().is_empty());
    key(&v, Key::DownArrow);
    assert_eq!(asked.borrow().as_slice(), ["Today"]);
    assert_eq!(combo(&v, "Received").accessible_value().as_deref(), Some("Today"));

    // Open, they only move the highlight; Enter closes the list and picks it.
    key(&v, Key::Return);
    assert!(is_open(&v, "Received"));
    assert_eq!(marked(&v), "Today");
    key(&v, Key::DownArrow);
    assert_eq!(marked(&v), "Last 7 days");
    assert_eq!(asked.borrow().as_slice(), ["Today"], "nothing is picked yet");
    assert_eq!(shown(&v, "Received"), "Today");
    key(&v, Key::Return);
    assert_eq!(asked.borrow().as_slice(), ["Today", "Last 7 days"]);
    assert_eq!(combo(&v, "Received").accessible_expanded(), Some(false));

    // A choice changed elsewhere is followed.
    v.ui.set_filter_date("This year".into());
    settled(&v);
    assert_eq!(combo(&v, "Received").accessible_value().as_deref(), Some("This year"));
    key(&v, Key::UpArrow);
    assert_eq!(asked.borrow().last().map(String::as_str), Some("Last 30 days"));
    v.ui.hide().unwrap();
}

#[test]
fn escape_and_a_click_beside_the_list_pick_nothing() {
    let (_lang, v) = filters(crate::i18n::Lang::En, false);
    let asked = asked(&v);
    click_on(&v, &combo(&v, "Received"));
    key(&v, Key::DownArrow);
    assert_eq!(marked(&v), "Today");
    key(&v, Key::Escape);
    assert!(!is_open(&v, "Received"));
    // Opened again, the highlight is on the choice made.
    key(&v, " ");
    assert_eq!(marked(&v), "Any time");
    key(&v, Key::DownArrow);
    click(&v, slint::LogicalPosition::new(1400., 860.));
    settled(&v);
    assert!(!is_open(&v, "Received"));
    assert_eq!(shown(&v, "Received"), "Any time");
    assert!(asked.borrow().is_empty(), "{:?}", asked.borrow());
    v.ui.hide().unwrap();
}

#[test]
fn a_choice_is_picked_with_the_mouse_and_once() {
    let (_lang, v) = filters(crate::i18n::Lang::En, false);
    let asked = asked(&v);
    click_on(&v, &combo(&v, "Received"));
    pick(&v, "Last 7 days");
    assert!(!is_open(&v, "Received"));
    assert_eq!(asked.borrow().as_slice(), ["Last 7 days"]);
    assert_eq!(shown(&v, "Received"), "Last 7 days");
    v.ui.hide().unwrap();
}

#[test]
fn tab_picks_and_goes_to_the_field_after_or_before() {
    let (_lang, v) = filters(crate::i18n::Lang::En, false);
    let asked = asked(&v);
    click_on(&v, &combo(&v, "Search in"));
    key(&v, Key::DownArrow);
    key(&v, Key::Tab);
    assert!(!is_open(&v, "Search in"));
    assert_eq!(asked.borrow().as_slice(), ["With subfolders"]);
    // The next field has the keyboard.
    key(&v, Key::F4);
    assert!(is_open(&v, "Received") && !is_open(&v, "Search in"));
    key(&v, Key::DownArrow);
    key(&v, Key::Backtab);
    assert_eq!(asked.borrow().as_slice(), ["With subfolders", "Today"]);
    key(&v, Key::F4);
    assert!(is_open(&v, "Search in") && !is_open(&v, "Received"));
    v.ui.hide().unwrap();
}

#[test]
fn letters_home_and_end_move_the_highlight() {
    use crate::i18n::Lang;
    // Any time, Today, Last 7 days, Last 30 days, This year.
    for (lang, typed) in [
        (Lang::En, [("t", 1), ("T", 4), ("t", 1), ("l", 2), ("l", 3), ("z", 3)]),
        (Lang::Ar, [("ا", 1), ("ا", 2), ("أ", 3), ("ه", 4), ("ف", 0), ("ظ", 0)]),
    ] {
        let (_lang, v) = filters(lang, false);
        let asked = asked(&v);
        let choices: Vec<_> = ["Any time", "Today", "Last 7 days", "Last 30 days", "This year"]
            .iter().map(|c| crate::i18n::tr_str(c)).collect();
        click_on(&v, &combo(&v, "Received"));
        for (letter, place) in typed {
            key(&v, letter);
            assert_eq!(marked(&v), *choices[place], "after {letter}");
        }
        key(&v, Key::End);
        assert_eq!(marked(&v), *choices[4]);
        key(&v, Key::DownArrow);
        assert_eq!(marked(&v), *choices[4]);
        key(&v, Key::Home);
        assert_eq!(marked(&v), *choices[0]);
        assert!(asked.borrow().is_empty());
        key(&v, Key::Escape);
        // Closed, a letter does nothing.
        key(&v, typed[0].0);
        assert!(asked.borrow().is_empty());
        assert_eq!(shown(&v, "Received"), choices[0]);
        v.ui.hide().unwrap();
    }
}

#[test]
fn a_key_held_down_opens_the_list_once_and_alt_with_down_closes_it() {
    let (_lang, v) = filters(crate::i18n::Lang::En, false);
    let asked = asked(&v);
    click_on(&v, &combo(&v, "Received"));
    key(&v, Key::Escape);
    for opener in [slint::SharedString::from(Key::Return), " ".into()] {
        key(&v, opener.clone());
        for _ in 0..3 {
            held(&v, opener.clone());
            assert!(is_open(&v, "Received"));
        }
        key(&v, Key::Escape);
        held(&v, opener);
        assert!(!is_open(&v, "Received"));
    }
    assert!(asked.borrow().is_empty());

    let alt: slint::SharedString = Key::Alt.into();
    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: alt.clone() });
    key(&v, Key::DownArrow);
    assert!(is_open(&v, "Received"));
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: alt.clone() });
    key(&v, Key::DownArrow);
    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: alt.clone() });
    key(&v, Key::DownArrow);
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: alt });
    assert!(!is_open(&v, "Received"));
    assert_eq!(asked.borrow().as_slice(), ["Today"]);
    v.ui.hide().unwrap();
}

#[test]
fn a_list_left_without_moving_the_highlight_asks_for_nothing() {
    let (_lang, v) = filters(crate::i18n::Lang::En, false);
    let asked = asked(&v);
    for closer in [Key::Return.into(), slint::SharedString::from(" "), Key::Tab.into()] {
        click_on(&v, &combo(&v, "Received"));
        key(&v, closer);
        assert!(!is_open(&v, "Received"));
    }
    assert!(asked.borrow().is_empty(), "{:?}", asked.borrow());
    // A click says which one is wanted, also the one there is.
    click_on(&v, &combo(&v, "Received"));
    pick(&v, "Any time");
    assert_eq!(asked.borrow().as_slice(), ["Any time"]);
    v.ui.hide().unwrap();
}

#[test]
fn escape_held_down_closes_the_list_and_not_the_dialog() {
    let (_lang, v) = filters(crate::i18n::Lang::En, false);
    let sent = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
    let to = sent.clone();
    v.ui.on_submit(move |action| to.borrow_mut().push(action.to_string()));
    v.ui.set_form("Rename folder".into());
    v.ui.set_fields(model(vec![crate::Field {
        label: "Colour".into(),
        value: "Red".into(),
        choices: model(vec!["Red".into(), "Blue".into()]),
        ..Default::default()
    }]));
    settled(&v);
    click_on(&v, &combo(&v, "Colour"));
    assert!(is_open(&v, "Colour"));
    key(&v, Key::DownArrow);
    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: Key::Escape.into() });
    settled(&v);
    for _ in 0..3 {
        held(&v, Key::Escape);
    }
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text: Key::Escape.into() });
    assert!(!is_open(&v, "Colour"));
    assert_eq!(shown(&v, "Colour"), "Red");
    assert!(sent.borrow().is_empty());
    // Pressed again, it is for the dialog.
    key(&v, Key::Escape);
    assert_eq!(sent.borrow().as_slice(), ["Cancel"]);
    v.ui.hide().unwrap();
}

#[test]
fn a_finger_barely_moving_on_a_touchpad_changes_nothing() {
    let (_lang, v) = filters(crate::i18n::Lang::En, false);
    let asked = asked(&v);
    click_on(&v, &combo(&v, "Received"));
    key(&v, Key::Escape);
    let at = combo(&v, "Received").absolute_position();
    let scroll = |delta_y: f32| {
        let position = slint::LogicalPosition::new(at.x + 20., at.y + 10.);
        v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y });
        settled(&v);
    };
    for delta in [-1., 2., -2.] {
        scroll(delta);
    }
    assert!(asked.borrow().is_empty());
    scroll(-10.);
    assert_eq!(asked.borrow().as_slice(), ["Today"]);
    v.ui.hide().unwrap();
}

#[test]
fn the_outline_can_be_seen_in_both_themes() {
    let (_lang, v) = filters(crate::i18n::Lang::En, false);
    for dark in [false, true] {
        dressed(&v, dark, false);
        assert_eq!(v.ui.global::<crate::Colors>().get_dark(), dark);
        let outline = v.ui.global::<crate::DropDownLook>().get_outline();
        let colors = v.ui.global::<crate::Colors>();
        for panel in [colors.get_paper(), colors.get_list(), colors.get_sidebar(), colors.get_toolbar()] {
            let ratio = contrast(outline, panel);
            assert!(ratio >= 3., "dark: {dark}, {ratio:.2}:1 on {panel:?}");
        }
    }
    v.ui.hide().unwrap();
}

#[test]
fn the_zoom_bar_is_dark_in_the_dark_theme() {
    let (_lang, v) = filters(crate::i18n::Lang::En, true);
    let button = Element::find_by_accessible_label(&v.ui, "Zoom out").next().expect("the zoom bar");
    let (at, size) = (button.absolute_position(), button.size());
    let shot = v.ui.window().take_snapshot().unwrap();
    // Beside the first button, on the bar itself.
    let p = shot.as_slice()[(at.y + size.height / 2.) as usize * shot.width() as usize + (at.x - 12.) as usize];
    let bar = slint::Color::from_rgb_u8(p.r, p.g, p.b);
    let colors = v.ui.global::<crate::Colors>();
    assert_eq!(bar, colors.get_toolbar());
    assert!(contrast(bar, slint::Color::from_rgb_u8(255, 255, 255)) > 10., "{bar:?} is not dark");
    assert!(contrast(bar, colors.get_body()) >= 4.5);
    v.ui.hide().unwrap();
}

#[test]
fn settings_say_which_theme_and_language_are_chosen() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = View::new(false, &[]);
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1440, 1400));
    dressed(&v, false, false);
    v.command("Settings").unwrap();
    v.run(Lane::List);
    for mode in ["System", "Light", "Dark"] {
        v.ui.set_theme_mode(mode.into());
        settled(&v);
        for (name, label) in [("Light", "Light"), ("Dark", "Dark"), ("System", "Follow system")] {
            // The theme's "Follow system" comes before the language's.
            let button = Element::find_by_accessible_label(&v.ui, label).next().unwrap_or_else(|| panic!("no {label}"));
            assert_eq!(button.accessible_checkable(), Some(true), "{label}");
            assert_eq!(button.accessible_checked(), Some(name == mode), "{label} with {mode}");
        }
    }
    v.ui.hide().unwrap();
}

#[test]
fn mention_filter_has_a_localized_accessible_action() {
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let (_guard, v) = filters(lang, false);
        let asked = asked(&v);
        let label = crate::i18n::tr_str("Mentions me");
        let button = Element::find_by_accessible_label(&v.ui, &label).next().expect("mention filter");
        assert_eq!(button.accessible_checked(), Some(false));
        button.invoke_accessible_default_action();
        assert_eq!(asked.borrow().as_slice(), ["Mentions me"]);
        v.ui.hide().unwrap();
    }
}

#[test]
fn keyboard_selects_a_keyword_without_leaving_search() {
    for lang in [crate::i18n::Lang::En, crate::i18n::Lang::Ar] {
        let (_guard, mut v) = filters(lang, false);
        let input = Element::find_by_element_id(&v.ui, "Desktop::search-input").next().unwrap();
        click_on(&v, &input);
        v.w.recent_searches.insert("a".into(), vec!["Summer".into()]);
        v.ui.set_search("from:otis su".into());
        v.w.show_hints(&v.ui);
        settled(&v);
        let picked = std::rc::Rc::new(std::cell::Cell::new(-1));
        let target = picked.clone();
        v.ui.on_search_hint(move |action, i| {
            if action == "pick" {
                target.set(i);
            }
        });
        key(&v, Key::DownArrow);
        key(&v, Key::Return);
        assert_eq!(picked.get(), 0);
        assert!(v.ui.get_search_focused());
        v.w.pick_hint(0, &v.ui).unwrap();
        v.run(Lane::List);
        assert_eq!(v.rows(), ["a"]);
        v.ui.hide().unwrap();
    }
}
