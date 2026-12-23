//! The sort menu, with the order for every folder.
use super::super::website_shots::save;
use super::super::*;
use slint::ComponentHandle;
use std::path::Path;

pub(super) fn draw(v: &mut View, out: &Path, theme: &str) {
    press(v, "Sort messages");
    assert!(v.ui.get_flyout().row_count() > 0);
    save(v.ui.window(), out, &format!("sort-menu-{theme}"));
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
