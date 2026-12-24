//! Another Maktab app changes the language or the theme while Bareed is open.
use super::*;
use slint::Model;
use maktab_kit::{
    settings,
    shared::{Choices, Language, Store as Shared, Theme},
};

fn look(theme: Theme, language: Language) -> Choices {
    Choices { theme: Some(theme), language: Some(language), ..Choices::default() }
}

#[test]
fn a_change_in_another_app_keeps_the_open_message_the_editor_and_typed_text() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let dir = tempfile::tempdir().unwrap();
    let shared = Shared::at(dir.path().join("Shared"));
    shared.change(&look(Theme::Light, Language::English)).unwrap();
    let mut v = View::new(false, &[
        ("m1", message("First", "Ann", "2026-12-09T09:00:00Z", "<m1@x>", "")),
        ("m2", message("Second", "Ann", "2026-12-08T09:00:00Z", "<m2@x>", "")),
    ]);
    v.command("Mail").unwrap();
    while v.run(Lane::List) || v.run(Lane::Detail) {}
    // Typed text is a search: Bareed lists what matches while you type.
    v.ui.set_search("ann".into());
    v.w.search_edited();
    v.w.search_due(&v.ui).unwrap();
    while v.run(Lane::List) || v.run(Lane::Detail) {}
    assert_eq!(v.w.entries.len(), 2, "the search finds both messages");
    let row = v.w.entries.iter().position(|e| e.id == "m1").expect("the message is listed");
    v.w.pick(row, &v.ui).unwrap();
    while v.run(Lane::List) || v.run(Lane::Detail) {}
    let other = v.w.entries.iter().position(|e| e.id == "m2").unwrap();
    v.w.pick_with(other, true, false, &v.ui).unwrap();
    while v.run(Lane::List) || v.run(Lane::Detail) {}
    let open = v.w.selected_id().to_owned();
    assert_eq!(open, "m1");
    v.ui.set_form("New rule".into());

    let View { _tmp, store, ui, w, .. } = v;
    crate::STATE.with(|s| *s.borrow_mut() = Some(w));
    settings::start_in(Some(shared.clone()), Choices::default());
    let weak = ui.as_weak();
    settings::follow(move |look| {
        crate::show_look(&weak.upgrade().unwrap(), look, None);
        true
    });
    let rows = || crate::STATE.with(|s| s.borrow().as_ref().unwrap().entries.len());
    let selected = || crate::STATE.with(|s| s.borrow().as_ref().unwrap().selected_id().to_owned());
    let picked = || crate::STATE.with(|s| s.borrow().as_ref().unwrap().selected_count());
    assert_eq!(picked(), 2);
    // A BAREED_LANG of the machine must not decide this test.
    let overridden = crate::i18n::select_language_pref(None, "ar").2.is_some();
    crate::RETRANSLATE.set(false);
    let before = rows();
    assert!(before > 0);

    // The other app writes its whole file, as the Kit does, with choices that
    // Bareed does not use. The Kit's watch looks again in a running Bareed.
    let file = shared.folder().join("settings.json");
    let new = shared.folder().join("settings.json.new");
    let written = json!({"version":1,"language":"arabic","theme":"dark","dark_page":"slate","dark_pages":true});
    std::fs::write(&new, written.to_string()).unwrap();
    std::fs::rename(&new, &file).unwrap();
    settings::refresh();
    assert!(ui.get_dark());
    assert_eq!(ui.get_theme_mode(), "Dark");
    assert_eq!(ui.get_language_mode(), "ar");
    assert_eq!(ui.get_form(), "New rule", "the editor stays open");
    assert_eq!(ui.get_search(), "ann");
    assert_eq!((rows(), selected()), (before, open.clone()), "the list waits under an editor");
    if !overridden {
        assert!(ui.get_rtl());
        assert!(crate::RETRANSLATE.get());
        // The next look after the editor closed draws the list again.
        crate::retranslate_when_free(&ui);
        assert!(crate::RETRANSLATE.get());
        ui.set_form("".into());
        crate::retranslate_when_free(&ui);
        assert!(!crate::RETRANSLATE.get());
        crate::STATE.with(|s| {
            let mut s = s.borrow_mut();
            let w = s.as_mut().unwrap();
            for lane in [Lane::List, Lane::Detail, Lane::List, Lane::Detail] {
                let Some((generation, q)) = w.reader.take(lane) else { continue };
                let result = crate::reader::read(&store, q, generation, &mut None, || false).map_err(|e| e.to_string());
                crate::reader::answer(w, &ui, lane, generation, result);
            }
        });
        assert_eq!(rows(), before, "the list is drawn again");
        assert_eq!(selected(), open, "the open message stays open");
        assert_eq!(picked(), 2, "both messages stay picked");
        assert_eq!(ui.get_search(), "ann");
    }

    // The other way round, from Bareed's own Settings.
    crate::share(&ui, Some(&shared), Choices { theme: Some(Theme::Light), ..Choices::default() });
    assert!(!ui.get_dark());
    let mut expected = written;
    expected["theme"] = json!("light");
    let now: Value = serde_json::from_slice(&std::fs::read(&file).unwrap()).unwrap();
    assert_eq!(now, expected, "only the theme changes");
    crate::STATE.with(|s| s.borrow_mut().take());
}

/// The choices in Settings write the shared file, and show what another app chose.
#[test]
fn the_choices_in_settings_are_the_shared_ones() {
    use i_slint_backend_testing::ElementHandle as Element;
    use slint::ComponentHandle;
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let dir = tempfile::tempdir().unwrap();
    let shared = Shared::at(dir.path().join("Shared"));
    shared.change(&look(Theme::Light, Language::English)).unwrap();
    let mut v = View::new(false, &[]);
    v.ui.show().unwrap();
    // The whole page: only what is in view is found by its label.
    v.ui.window().set_size(slint::PhysicalSize::new(1440, 4000));
    v.command("Settings").unwrap();
    v.run(Lane::List);
    settled(&v);
    settings::start_in(Some(shared.clone()), Choices::default());
    let weak = v.ui.as_weak();
    settings::follow(move |look| {
        crate::show_look(&weak.upgrade().unwrap(), look, None);
        true
    });
    let (weak, store) = (v.ui.as_weak(), shared.clone());
    v.ui.on_theme(move |mode| {
        let theme = Some(crate::shared_look::theme(&mode));
        crate::share(&weak.unwrap(), Some(&store), Choices { theme, ..Choices::default() });
    });
    let (weak, store) = (v.ui.as_weak(), shared.clone());
    v.ui.on_language(move |pref| {
        let language = Some(crate::shared_look::language(&pref));
        crate::share(&weak.unwrap(), Some(&store), Choices { language, ..Choices::default() });
    });
    let button = |label: &str| Element::find_by_accessible_label(&v.ui, label).next().unwrap_or_else(|| panic!("no {label}"));
    let checked = |label: &str| {
        settled(&v);
        button(label).accessible_checked() == Some(true)
    };
    assert!(checked("Light") && checked("English"));

    button("Dark").invoke_accessible_default_action();
    assert_eq!(shared.read().unwrap(), look(Theme::Dark, Language::English));
    assert!(checked("Dark") && !checked("Light"));

    // Another app chooses. Its Arabic comes last: it renames the buttons.
    shared.change(&look(Theme::Light, Language::English)).unwrap();
    settings::refresh();
    assert!(checked("Light") && !checked("Dark"));
    shared.change(&look(Theme::Light, Language::Arabic)).unwrap();
    settings::refresh();
    assert!(checked("العربية"));
    // Back again, from Bareed.
    button("English").invoke_accessible_default_action();
    assert_eq!(shared.read().unwrap(), look(Theme::Light, Language::English));
    assert!(checked("English") && !checked("العربية"));
    v.ui.hide().unwrap();
}

/// The question about unsaved drafts stays as it was asked while another app
/// changes the look, and Keep editing still goes back to the draft.
#[test]
fn a_change_in_another_app_leaves_the_unsaved_question_open() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let mut v = View::new(false, &[]);
    assert!(v.w.confirm_exit_with_unsaved_drafts(&v.ui));
    let (title, actions) = (v.ui.get_form_title(), v.ui.get_form_actions().iter().collect::<Vec<_>>());
    assert_eq!(v.ui.get_form(), UNSAVED_DRAFTS);
    crate::RETRANSLATE.set(false);
    let look = settings::Look { dark: true, rtl: true, page: 1, language: Language::Arabic, theme: Theme::Dark, saved: true };
    crate::show_look(&v.ui, &look, None);
    assert!(v.ui.get_dark());
    assert_eq!(v.ui.get_form(), UNSAVED_DRAFTS);
    assert_eq!(v.ui.get_form_title(), title);
    assert_eq!(v.ui.get_form_actions().iter().collect::<Vec<_>>(), actions);
    // Settings behind the question take no choice, and the list waits.
    assert!(!crate::workspace_available(&v.ui));
    if crate::i18n::select_language_pref(None, "ar").2.is_none() {
        assert!(crate::RETRANSLATE.get());
    }
    v.w.submit("Keep editing", &v.ui).unwrap();
    assert_eq!(v.ui.get_form(), "");
    assert!(crate::workspace_available(&v.ui));
}
