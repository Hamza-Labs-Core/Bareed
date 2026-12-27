use super::*;
use crate::i18n::{Lang, test_support::ScopedLang, tr};
use slint::platform::{Key, update_timers_and_animations};

#[test]
fn ribbon_layout_survives_both_switches_without_repinning() {
    let tmp = tempfile::tempdir().unwrap();
    {
        let store = Store::open(tmp.path()).unwrap();
        assert!(!store.classic_ribbon().unwrap());
        store.set_ribbon_hidden("Archive,Print").unwrap();
    }
    for classic in [true, false] {
        Store::open(tmp.path())
            .unwrap()
            .set_classic_ribbon(classic)
            .unwrap();
        let reopened = Store::open(tmp.path()).unwrap();
        assert_eq!(reopened.classic_ribbon().unwrap(), classic);
        assert_eq!(reopened.ribbon_hidden().unwrap(), "Archive,Print");
    }
}

fn ribbon_view() -> View {
    let v = View::new(
        false,
        &[(
            "a",
            message(
                "Private subject",
                "Ann",
                "2026-12-09T09:00:00Z",
                "<private@example.org>",
                "",
            ),
        )],
    );
    v.ui.show().unwrap();
    v.ui.window().set_size(slint::PhysicalSize::new(1180, 740));
    update_timers_and_animations();
    v
}

fn activate(v: &View, label: &'static str) {
    click(v, ribbon_button(&v.ui, tr(label)));
    update_timers_and_animations();
}

#[test]
fn view_commands_and_key_tips_share_the_mail_ribbon() {
    let _lang = ScopedLang::new(Lang::En);
    let v = ribbon_view();
    let ui = &v.ui;
    ui.global::<crate::Toolbar>().set_mac(false);
    press_keys(&v, &[Key::F10.into()]);
    press_keys(&v, &["2".into()]);
    update_timers_and_animations();
    assert_eq!(ui.get_ribbon_tab(), 1);
    activate(&v, "Use classic ribbon");
    assert!(ui.get_classic_ribbon());
    activate(&v, "Folder pane");
    assert!(ui.get_folders_hidden());
    let before = ui.get_row_height_mail();
    activate(&v, "Message density");
    assert!(ui.get_row_height_mail() > before);
    activate(&v, "Reading pane position");
    assert!(ui.get_reader_first());
    let weak = ui.as_weak();
    ui.on_cmd(move |name| {
        assert_eq!(name.as_str(), "Mail sort:read");
        weak.upgrade().unwrap().set_mail_sort_field("read".into());
    });
    activate(&v, "Group by read status");
    assert!(ui.get_grouping_read());
    let weak = ui.as_weak();
    ui.on_show_conversations(move |on| weak.upgrade().unwrap().set_conversations(on));
    let before = ui.get_conversations();
    activate(&v, "Conversations");
    assert_ne!(ui.get_conversations(), before);
    activate(&v, "Sort messages");
    assert_eq!(ui.get_menu_name().as_str(), "Mail sort");
    ui.hide().unwrap();
}

#[test]
fn arabic_help_mirrors_tabs_and_copies_only_the_reviewed_display_settings() {
    let _lang = ScopedLang::new(Lang::Ar);
    let v = ribbon_view();
    let ui = &v.ui;
    crate::i18n::apply_ui_lang(ui);
    ui.set_release_version("1.2.3".into());
    update_timers_and_animations();
    assert!(ribbon_button(ui, tr("Home")).x > ribbon_button(ui, tr("Help")).x);
    activate(&v, "Help");
    assert_eq!(ui.get_ribbon_tab(), 2);
    for name in ["Keyboard shortcuts", "Support", "Feedback", "Release notes"] {
        assert!(ribbon_button(ui, tr(name)).x > 0.);
    }
    TEST_CLIPBOARD.with(|s| s.borrow_mut().clear());
    activate(&v, "Review diagnostics");
    let preview = ui.get_diagnostics_preview();
    assert!(preview.contains("\u{2066}1.2.3\u{2069}"));
    assert!(preview.contains(tr("Right to left")));
    assert!(
        !preview.contains("Private")
            && !preview.contains("example.org")
            && !preview.contains("Ann")
    );
    TEST_CLIPBOARD.with(|s| assert!(s.borrow().is_empty()));
    activate(&v, "Copy diagnostics");
    TEST_CLIPBOARD.with(|s| assert_eq!(s.borrow().as_str(), preview.as_str()));
    activate(&v, "Home");
    assert!(!ui.get_reviewing_diagnostics());
    ui.hide().unwrap();
}
