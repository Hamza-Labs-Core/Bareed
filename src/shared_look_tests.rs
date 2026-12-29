//! Only temporary folders: never this user's own settings.
use super::*;
use maktab_kit::shared::Values;

fn shared() -> (tempfile::TempDir, Store) {
    let dir = tempfile::tempdir().unwrap();
    let store = Store::at(dir.path().join("Shared"));
    (dir, store)
}

fn kept(theme: &str, language: &str, seen: Option<&str>) -> Kept {
    Kept {
        theme: theme.into(),
        language: language.into(),
        seen: seen.map(Into::into),
    }
}

/// Starts as Bareed does and tells what it shows, and what it keeps as `seen`.
fn begin(store: &Store, kept: &Kept) -> (Theme, Language, Option<String>) {
    settings::start_in(Some(store.clone()), Choices::default());
    hand_over(Some(store), kept);
    let look = settings::look().unwrap();
    (look.theme, look.language, seen(Some(store), &look))
}

fn chosen(theme: Option<Theme>, language: Option<Language>) -> Choices {
    Choices {
        theme,
        language,
        ..Choices::default()
    }
}

/// A folder's settings that cannot be read: a folder stands in for the file.
fn block(store: &Store) {
    std::fs::create_dir_all(store.folder().join("settings.json")).unwrap();
}

#[test]
fn who_never_chose_follows_the_system_and_writes_nothing() {
    let (_dir, store) = shared();
    let (theme, language, seen) = begin(&store, &kept("System", "system", None));
    assert_eq!((theme, language), (Theme::System, Language::System));
    assert_eq!(seen.as_deref(), Some("-|-"));
    assert!(matches!(store.read(), Err(NotRead::Missing)));
}

#[test]
fn a_choice_moves_over_only_where_there_is_none() {
    let (_dir, store) = shared();
    store.change(&chosen(Some(Theme::Light), None)).unwrap();
    let (theme, language, seen) = begin(&store, &kept("Dark", "ar", None));
    assert_eq!((theme, language), (Theme::Light, Language::Arabic));
    assert_eq!(
        store.read().unwrap(),
        chosen(Some(Theme::Light), Some(Language::Arabic))
    );
    assert_eq!(seen.as_deref(), Some("Light|ar"));
}

#[test]
fn what_another_app_chose_while_bareed_was_closed_wins() {
    let (_dir, store) = shared();
    store
        .change(&chosen(Some(Theme::Light), Some(Language::English)))
        .unwrap();
    let (theme, language, _) = begin(&store, &kept("Dark", "ar", Some("Dark|ar")));
    assert_eq!((theme, language), (Theme::Light, Language::English));
}

#[test]
fn a_choice_that_could_not_be_shared_is_shared_at_the_next_start() {
    let (_dir, store) = shared();
    store
        .change(&chosen(Some(Theme::Light), Some(Language::English)))
        .unwrap();
    // Back to the system's theme is a choice too.
    let (theme, language, seen) = begin(&store, &kept("System", "ar", Some("Light|en")));
    assert_eq!((theme, language), (Theme::System, Language::Arabic));
    assert_eq!(seen.as_deref(), Some("System|ar"));
}

#[test]
fn removed_shared_settings_are_not_brought_back() {
    let (_dir, store) = shared();
    let (theme, language, _) = begin(&store, &kept("Dark", "ar", Some("Dark|ar")));
    assert_eq!((theme, language), (Theme::System, Language::System));
    assert!(matches!(store.read(), Err(NotRead::Missing)));
}

#[test]
fn a_choice_after_the_shared_file_was_deleted_keeps_the_other_choice() {
    let (_dir, store) = shared();
    store
        .change(&chosen(Some(Theme::Dark), Some(Language::Arabic)))
        .unwrap();
    begin(&store, &kept("Dark", "ar", Some("Dark|ar")));
    std::fs::remove_file(store.folder().join("settings.json")).unwrap();
    settings::refresh();
    assert!(choose(Some(&store), chosen(Some(Theme::Light), None)));
    assert_eq!(
        store.read().unwrap(),
        chosen(Some(Theme::Light), Some(Language::Arabic))
    );
    let look = settings::look().unwrap();
    assert_eq!(
        (look.theme, look.language),
        (Theme::Light, Language::Arabic)
    );
    // The same for a new language.
    std::fs::remove_file(store.folder().join("settings.json")).unwrap();
    assert!(choose(Some(&store), chosen(None, Some(Language::English))));
    assert_eq!(
        store.read().unwrap(),
        chosen(Some(Theme::Light), Some(Language::English))
    );
}

#[test]
fn explicit_system_survives_deletion_in_either_field() {
    for (before, change, expected) in [
        (
            chosen(Some(Theme::System), None),
            chosen(None, Some(Language::Arabic)),
            chosen(Some(Theme::System), Some(Language::Arabic)),
        ),
        (
            chosen(None, Some(Language::System)),
            chosen(Some(Theme::Dark), None),
            chosen(Some(Theme::Dark), Some(Language::System)),
        ),
    ] {
        // The Kit keeps its state for each thread.
        std::thread::spawn(move || {
            let (_dir, store) = shared();
            store.change(&before).unwrap();
            begin(&store, &kept("System", "system", Some(&write_seen(before))));
            std::fs::remove_file(store.folder().join("settings.json")).unwrap();
            settings::refresh();
            assert!(choose(Some(&store), change));
            assert_eq!(store.read().unwrap(), expected);
        })
        .join()
        .unwrap();
    }
}

#[test]
fn damaged_without_backup_preserves_either_theme() {
    for theme in [Theme::Light, Theme::Dark] {
        // The Kit keeps its state for each thread.
        std::thread::spawn(move || {
            let (_dir, store) = shared();
            let before = chosen(Some(theme), Some(Language::English));
            store.change(&before).unwrap();
            begin(
                &store,
                &kept(theme_mode(theme), "en", Some(&write_seen(before))),
            );
            std::fs::write(store.folder().join("settings.json"), b"{").unwrap();
            let _ = std::fs::remove_file(store.folder().join("settings.json.bak"));
            assert!(matches!(store.read(), Err(NotRead::Damaged)));
            settings::refresh();
            assert!(choose(Some(&store), chosen(None, Some(Language::Arabic))));
            assert_eq!(
                store.read().unwrap(),
                chosen(Some(theme), Some(Language::Arabic))
            );
        })
        .join()
        .unwrap();
    }
}

#[test]
fn a_first_choice_writes_only_itself() {
    let (_dir, store) = shared();
    begin(&store, &kept("System", "system", None));
    assert!(choose(Some(&store), chosen(Some(Theme::Light), None)));
    assert_eq!(store.read().unwrap(), chosen(Some(Theme::Light), None));
}

#[test]
fn unusable_shared_settings_leave_bareed_with_its_own() {
    for known in [None, Some("Light|en")] {
        // The Kit keeps its state for each thread.
        std::thread::spawn(move || {
            let (_dir, store) = shared();
            block(&store);
            let (theme, language, seen) = begin(&store, &kept("Dark", "ar", known));
            assert_eq!(
                (theme, language, seen),
                (Theme::Dark, Language::Arabic, None)
            );
            // A new choice still applies here, and says it is not shared.
            assert!(!settings::change(chosen(Some(Theme::Light), None)));
            assert_eq!(settings::look().unwrap().theme, Theme::Light);
        })
        .join()
        .unwrap();
    }
}

#[test]
fn a_trial_mailbox_keeps_its_choices_to_itself() {
    settings::start_in(None, Choices::default());
    hand_over(None, &kept("Dark", "ar", None));
    let look = settings::look().unwrap();
    assert_eq!((look.theme, look.language), (Theme::Dark, Language::Arabic));
    assert_eq!(seen(None, &look), None);
    if std::env::var_os("MAKTAB_SETTINGS_DIR").is_none() {
        assert_eq!(super::store(true), None);
    }
}

#[test]
fn the_page_choices_of_other_apps_stay() {
    let (_dir, store) = shared();
    let page = Choices {
        dark_pages: Some(false),
        ..Choices::default()
    };
    store.change(&page).unwrap();
    begin(&store, &kept("Dark", "system", None));
    let Values {
        theme, dark_pages, ..
    } = store.read().unwrap().values();
    assert_eq!((theme, dark_pages), (Theme::Dark, false));
}

#[test]
fn what_was_seen_reads_back() {
    for theme in [
        None,
        Some(Theme::System),
        Some(Theme::Light),
        Some(Theme::Dark),
    ] {
        for language in [
            None,
            Some(Language::System),
            Some(Language::Arabic),
            Some(Language::English),
        ] {
            let file = chosen(theme, language);
            assert_eq!(read_seen(&write_seen(file)), file);
        }
    }
}
