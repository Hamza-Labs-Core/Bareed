//! Another Maktab app changes the language or the theme while Bareed is open.
use super::*;
use maktab_kit::{
    settings,
    shared::{Choices, Language, Store as Shared, Theme},
};

fn mail(subject: &str) -> Value {
    json!({"from":"Ann <ann@x.test>","subject":subject,"text":"Hello","folder":"Inbox","date":"2026-05-01T10:00:00Z"})
}

fn look(theme: Theme, language: Language) -> Choices {
    Choices { theme: Some(theme), language: Some(language), ..Choices::default() }
}

#[test]
fn a_change_in_another_app_keeps_the_open_message_the_editor_and_typed_text() {
    let _lang = crate::i18n::test_support::ScopedLang::new(crate::i18n::Lang::En);
    let dir = tempfile::tempdir().unwrap();
    let shared = Shared::at(dir.path().join("Shared"));
    shared.change(&look(Theme::Light, Language::English)).unwrap();
    let mut v = View::new(false, &[("m1", mail("First")), ("m2", mail("Second"))]);
    v.command("Mail").unwrap();
    while v.run(Lane::List) || v.run(Lane::Detail) {}
    let row = v.w.entries.iter().position(|e| e.id == "m1").expect("the message is listed");
    v.w.pick(row, &v.ui).unwrap();
    while v.run(Lane::List) || v.run(Lane::Detail) {}
    let open = v.w.selected_id().to_owned();
    assert_eq!(open, "m1");
    v.ui.set_search("typed, not searched yet".into());
    v.ui.set_form("New rule".into());

    let View { _tmp, store, ui, w, .. } = v;
    let _store = store;
    crate::STATE.with(|s| *s.borrow_mut() = Some(w));
    settings::start_in(Some(shared.clone()), Choices::default());
    let weak = ui.as_weak();
    settings::follow(move |look| {
        crate::show_look(&weak.upgrade().unwrap(), look, None);
        true
    });
    let rows = || crate::STATE.with(|s| s.borrow().as_ref().unwrap().entries.len());
    let selected = || crate::STATE.with(|s| s.borrow().as_ref().unwrap().selected_id().to_owned());
    // A BAREED_LANG of the machine must not decide this test.
    let overridden = crate::i18n::select_language_pref(None, "ar").2.is_some();
    crate::RETRANSLATE.set(false);
    let before = rows();
    assert!(before > 0);

    // The other app. The Kit's watch does this in a running Bareed.
    shared.change(&look(Theme::Dark, Language::Arabic)).unwrap();
    settings::refresh();
    assert!(ui.get_dark());
    assert_eq!(ui.get_theme_mode(), "Dark");
    assert_eq!(ui.get_language_mode(), "ar");
    assert_eq!(ui.get_form(), "New rule", "the editor stays open");
    assert_eq!(ui.get_search(), "typed, not searched yet");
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
        assert_eq!(selected(), open, "the open message stays open");
        assert_eq!(ui.get_search(), "typed, not searched yet");
    }

    // The other way round, from Bareed's own Settings.
    crate::share(&ui, Choices { theme: Some(Theme::Light), ..Choices::default() });
    assert!(!ui.get_dark());
    assert_eq!(shared.read().unwrap(), look(Theme::Light, Language::Arabic));
    crate::STATE.with(|s| s.borrow_mut().take());
}
