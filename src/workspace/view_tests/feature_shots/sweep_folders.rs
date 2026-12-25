//! Sweep with the list of destination folders open, in a mailbox of 400 folders:
//! for a rule on the server, and for one here.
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
    v.ui.set_sweep_server_dest(folders[0].clone());
    v.ui.set_sweep_has_server(true);
    v.ui.set_sweep_destinations(model(folders));
    v.ui.set_sweep_action_needs_folder(true);
    for (tab, id) in [("server", "sweep-server-dest"), ("local", "sweep-local-dest")] {
        v.ui.set_sweep_tab(tab.into());
        settled(v);
        v.ui.set_open_combo_id(id.into());
        settled(v);
        let list = i_slint_backend_testing::ElementHandle::find_by_element_id(&v.ui, "PickerOverlay::panel").next();
        assert!(list.is_some_and(|l| l.size().height > 100.), "the list of {tab} is not open");
        save(v.ui.window(), out, &format!("sweep-folders-{tab}-{theme}"));
        v.ui.set_open_combo_id("".into());
        settled(v);
    }
}
