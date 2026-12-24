//! A drop-down with its list open.
use super::super::website_shots::save;
use super::super::*;
use i_slint_backend_testing::ElementHandle;
use slint::ComponentHandle;
use std::path::Path;

pub(super) fn draw(v: &mut View, out: &Path, theme: &str) {
    settled(v);
    v.ui.window().dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    for name in ["Search filters", "Received"] {
        ElementHandle::find_by_accessible_label(&v.ui, &crate::i18n::tr_str(name))
            .next().unwrap_or_else(|| panic!("no {name}")).invoke_accessible_default_action();
        settled(v);
    }
    save(v.ui.window(), out, &format!("drop-down-{theme}"));
}
