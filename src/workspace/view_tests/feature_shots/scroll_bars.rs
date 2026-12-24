//! Scroll bars in a small window, where the message list, Settings and a
//! dialog are all taller than their place.
use super::super::website_shots::save_any;
use super::super::*;
use slint::ComponentHandle;
use std::path::Path;

pub(super) fn draw(v: &mut View, out: &Path, theme: &str) {
    v.ui.window().set_size(slint::PhysicalSize::new(2200, 1120));
    save_any(v.ui.window(), out, &format!("scroll-list-{theme}"));
    v.command("Settings").unwrap();
    v.run(Lane::List);
    assert_eq!(v.ui.get_mode(), "Settings");
    save_any(v.ui.window(), out, &format!("scroll-settings-{theme}"));
    v.command("Add account").unwrap();
    v.w.submit("Advanced setup", &v.ui).unwrap();
    v.w.fields[0].value = "IMAP / SMTP".into();
    v.w.submit("Continue", &v.ui).unwrap();
    assert_eq!(v.ui.get_form(), "IMAP / SMTP");
    save_any(v.ui.window(), out, &format!("scroll-dialog-{theme}"));
}
