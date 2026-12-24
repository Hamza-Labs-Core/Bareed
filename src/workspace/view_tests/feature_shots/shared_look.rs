//! The language and theme of all Maktab apps, in Settings.
use super::super::website_shots::save;
use super::super::*;
use slint::{platform::WindowEvent, ComponentHandle, LogicalPosition};
use std::path::Path;

pub(super) fn draw(v: &mut View, out: &Path, theme: &str) {
    v.command("Settings").unwrap();
    v.run(Lane::List);
    v.ui.set_theme_mode(if theme.ends_with("dark") { "Dark" } else { "Light" }.into());
    v.ui.set_language_mode(if theme.starts_with("ar") { "ar" } else { "en" }.into());
    save(v.ui.window(), out, &format!("settings-theme-{theme}"));
    let label = crate::i18n::tr("Hijri dates (Umm al-Qura)");
    let below = |v: &View| {
        i_slint_backend_testing::ElementHandle::find_by_accessible_label(&v.ui, label)
            .next()
            .is_none_or(|e| e.absolute_position().y > 600.)
    };
    for _ in 0..60 {
        if !below(v) {
            break;
        }
        let position = LogicalPosition::new(720., 450.);
        v.ui.window().dispatch_event(WindowEvent::PointerScrolled { position, delta_x: 0., delta_y: -60. });
        settled(v);
    }
    assert!(!below(v), "Settings did not scroll to the language");
    save(v.ui.window(), out, &format!("settings-language-{theme}"));
}
