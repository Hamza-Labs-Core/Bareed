//! Sweep with the list of destination folders open, in a mailbox of 400 folders.
use super::super::website_shots::save;
use super::super::*;
use slint::ComponentHandle;
use std::path::Path;

pub(super) fn draw(v: &mut View, out: &Path, theme: &str) {
    let (projects, clients, letters) = if theme.starts_with("ar") {
        ("المشاريع", "عملاء المرسم", "المراسلات والعقود")
    } else {
        ("Projects", "Studio clients", "Letters and contracts")
    };
    let folders = (1..=400).map(|i| match i % 3 {
        0 => format!("{projects}/{clients} {i}/{letters}"),
        1 => format!("{projects}/{clients} {i}"),
        _ => format!("{letters} {i}"),
    });
    v.command("Sweep").unwrap();
    assert_eq!(v.ui.get_form(), "Sweep");
    let folders: Vec<slint::SharedString> = folders.map(Into::into).collect();
    v.ui.set_sweep_local_dest(folders[0].clone());
    v.ui.set_sweep_destinations(model(folders));
    v.ui.set_sweep_action_needs_folder(true);
    settled(v);
    v.ui.set_open_combo_id("sweep-local-dest".into());
    settled(v);
    save(v.ui.window(), out, &format!("sweep-folders-{theme}"));
}
