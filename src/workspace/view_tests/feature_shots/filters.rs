//! The filter panel with its chips, and the suggestions under the search box.
use super::super::website_shots::save;
use super::super::*;
use slint::ComponentHandle;
use std::path::Path;

pub(super) fn draw(v: &mut View, out: &Path, theme: &str) {
    let sender = if theme.starts_with("ar") { "نديم" } else { "Otis" };
    press(v, "Search filters");
    for choice in ["All folders", &format!("Set:from:{sender}"), "Set:after:2026-05-01"] {
        v.w.filter_choice(choice, &v.ui).unwrap();
        v.run(Lane::List);
        v.run(Lane::Detail);
    }
    assert_eq!(v.ui.get_filter_chips().row_count(), 2);
    assert!(!v.w.entries.is_empty());
    save(v.ui.window(), out, &format!("filters-{theme}"));

    v.w.remember_search(&v.ui);
    v.w.filter_choice("Clear filters", &v.ui).unwrap();
    v.run(Lane::List);
    v.run(Lane::Detail);
    press(v, "Search filters");
    v.ui.window().dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    let search = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "Desktop::search-input").next().unwrap();
    let (at, size) = (search.absolute_position(), search.size());
    let position = slint::LogicalPosition::new(at.x + size.width / 2., at.y + size.height / 2.);
    let button = slint::platform::PointerEventButton::Left;
    v.ui.window().dispatch_event(slint::platform::WindowEvent::PointerPressed { position, button });
    v.ui.window().dispatch_event(slint::platform::WindowEvent::PointerReleased { position, button });
    settled(v);
    assert!(v.ui.get_search_focused());
    // Typed, so the caret is where a user has it.
    for key in ["f", "r"] {
        v.ui.window().dispatch_event(slint::platform::WindowEvent::KeyPressed { text: key.into() });
        v.ui.window().dispatch_event(slint::platform::WindowEvent::KeyReleased { text: key.into() });
    }
    assert_eq!(v.ui.get_search(), "fr");
    assert_eq!(v.w.show_hints(&v.ui).as_deref(), Some("fr"));
    let person = if theme.starts_with("ar") { "فريال السنابل" } else { "Frida Baycroft" };
    v.w.hint_people("a", "fr", vec![(person.into(), "frida@example.com".into())], &v.ui);
    assert!(v.ui.get_search_hints().row_count() > 1);
    save(v.ui.window(), out, &format!("suggestions-{theme}"));
}

/// Presses the button of this name.
fn press(v: &View, name: &str) {
    settled(v);
    let name = crate::i18n::tr_str(name);
    i_slint_backend_testing::ElementHandle::find_by_accessible_label(&v.ui, &name)
        .next()
        .unwrap_or_else(|| panic!("no button {name}"))
        .invoke_accessible_default_action();
}
