//! The question about unsaved changes over a form: one that can be saved while Bareed
//! closes, and one that cannot while setup waits. Then the one about a signature.
use super::super::website_shots::save;
use super::super::*;
use slint::ComponentHandle;
use std::path::Path;

pub(super) fn draw(v: &mut View, out: &Path, theme: &str) {
    v.ui.window()
        .dispatch_event(slint::platform::WindowEvent::WindowActiveChanged(true));
    for (name, command, way, can_save) in [
        ("form", "New folder", Leave::Close, true),
        ("setup", "Add account", Leave::Setup, false),
    ] {
        v.command(command).unwrap();
        settled(v);
        let title = v.ui.get_form_title();
        assert!(!title.is_empty());
        crate::leaving::show(&v.ui, &way, &title, can_save);
        settled(v);
        save(v.ui.window(), out, &format!("leaving-{name}-{theme}"));
        v.ui.set_leave_open(false);
        v.w.close_form(&v.ui);
        settled(v);
    }
    v.w.leaving = Leave::Update;
    assert!(v.w.confirm_exit_with_unsaved_drafts(&v.ui));
    settled(v);
    save(v.ui.window(), out, &format!("leaving-signature-{theme}"));
    v.w.close_form(&v.ui);
}
