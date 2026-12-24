//! Another Maktab app changes the language or the theme while Bareed is open.
use super::*;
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
