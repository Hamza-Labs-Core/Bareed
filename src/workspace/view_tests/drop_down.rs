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
fn key(v: &View, key: Key) {
    let text: slint::SharedString = key.into();
    v.ui.window().dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    v.ui.window().dispatch_event(WindowEvent::KeyReleased { text });
    settled(v);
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
    let asked = std::rc::Rc::new(std::cell::RefCell::new(vec![]));
    let to = asked.clone();
    v.ui.on_search_filter(move |choice| to.borrow_mut().push(choice.to_string()));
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

    // Open, they do too, and Enter closes the list.
    key(&v, Key::Return);
    assert_eq!(combo(&v, "Received").accessible_expanded(), Some(true));
    key(&v, Key::DownArrow);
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
