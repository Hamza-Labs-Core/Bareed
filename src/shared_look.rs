//! Language and theme are one choice for all Maktab apps. The Kit keeps it in
//! a small file of its own and follows it; Bareed keeps a copy in the mailbox
//! for when that file cannot be used, and shows it in its own Settings.
use maktab_kit::{
    settings::{self, Look},
    shared::{Choices, Language, NotRead, Store, Theme},
};

/// What the mailbox says: the last choices in Bareed, and what the shared
/// settings said when both were last the same. No `seen` before the first
/// start with shared settings.
#[derive(Clone, Debug, Default)]
pub struct Kept {
    pub theme: String,
    pub language: String,
    pub seen: Option<String>,
}

/// This user's shared settings. A mailbox opened with `--data-dir` is a trial:
/// it leaves them alone and keeps its own choices.
pub fn store(custom: bool) -> Option<Store> {
    if custom && std::env::var_os("MAKTAB_SETTINGS_DIR").is_none() {
        return None;
    }
    Store::user()
}

pub fn theme(mode: &str) -> Theme {
    match mode {
        "Light" => Theme::Light,
        "Dark" => Theme::Dark,
        _ => Theme::System,
    }
}

pub fn theme_mode(theme: Theme) -> &'static str {
    match theme {
        Theme::System => "System",
        Theme::Light => "Light",
        Theme::Dark => "Dark",
    }
}

pub fn language(pref: &str) -> Language {
    match pref {
        "ar" => Language::Arabic,
        "en" => Language::English,
        _ => Language::System,
    }
}

pub fn language_pref(language: Language) -> &'static str {
    match language {
        Language::System => "system",
        Language::Arabic => "ar",
        Language::English => "en",
    }
}

/// What the file says, or nothing chosen where there is none yet.
fn read(shared: &Store) -> Option<Choices> {
    match shared.read() {
        Ok(file) => Some(file),
        Err(NotRead::Missing) => Some(Choices::default()),
        Err(_) => None,
    }
}

fn write_seen(file: Choices) -> String {
    let theme = file.theme.map_or("-", theme_mode);
    format!("{theme}|{}", file.language.map_or("-", language_pref))
}

fn read_seen(seen: &str) -> Choices {
    let (mode, pref) = seen.split_once('|').unwrap_or(("-", "-"));
    Choices {
        theme: (mode != "-").then(|| theme(mode)),
        language: (pref != "-").then(|| language(pref)),
        ..Choices::default()
    }
}

// Like the Kit's settings hub, scoped to the UI thread. An explicit System
// looks exactly like an unset choice in Look, so retain the presence bits.
thread_local! {
    static EXPLICIT: std::cell::Cell<(bool, bool)> = const { std::cell::Cell::new((false, false)) };
}

fn remember(file: Choices) {
    EXPLICIT.set((file.theme.is_some(), file.language.is_some()));
}

/// Once the mailbox is open: hand over what was chosen in Bareed. The first
/// time only choices that differ from Bareed's defaults, and only where the
/// shared settings have none. Later only a choice that could not be shared
/// when it was made, unless another app has chosen since.
pub fn hand_over(shared: Option<&Store>, kept: &Kept) {
    remember(kept.seen.as_deref().map(read_seen).unwrap_or_default());
    let mine = (theme(&kept.theme), language(&kept.language));
    let own = Choices {
        theme: Some(mine.0).filter(|t| *t != Theme::System),
        language: Some(mine.1).filter(|l| *l != Language::System),
        ..Choices::default()
    };
    let Some(shared) = shared else {
        settings::change(own);
        return;
    };
    let (Some(seen), Some(file)) = (kept.seen.as_deref().map(read_seen), read(shared)) else {
        // They count here until the file can be used.
        settings::start_in(Some(shared.clone()), own);
        return;
    };
    let late = Choices {
        theme: Some(mine.0).filter(|t| *t != seen.theme.unwrap_or_default() && file.theme == seen.theme),
        language: Some(mine.1).filter(|l| *l != seen.language.unwrap_or_default() && file.language == seen.language),
        ..Choices::default()
    };
    if !late.is_empty() {
        settings::change(late);
    }
}

/// A choice made in Bareed's Settings. When the shared file was deleted while
/// Bareed is open, the other choice Bareed shows goes with it: alone in a new
/// file, this one would send the other back to the system's.
pub fn choose(shared: Option<&Store>, choice: Choices) -> bool {
    let gone = shared.is_some_and(|s| matches!(s.read(), Err(NotRead::Missing | NotRead::Damaged)));
    let (had_theme, had_language) = EXPLICIT.get();
    tracing::debug!(gone, had_theme, had_language, "Sharing appearance preferences");
    let shown = settings::look().filter(|_| gone).map_or(Choices::default(), |look| Choices {
        theme: Some(look.theme).filter(|t| had_theme || *t != Theme::System),
        language: Some(look.language).filter(|l| had_language || *l != Language::System),
        ..Choices::default()
    });
    settings::change(choice.or(shown))
}

/// What to keep as `seen`, when the shared settings say what Bareed shows.
pub fn seen(shared: Option<&Store>, look: &Look) -> Option<String> {
    let file = match shared?.read() {
        Ok(file) => {
            remember(file);
            file
        }
        Err(NotRead::Missing) if EXPLICIT.get() == (false, false) => Choices::default(),
        Err(_) => return None,
    };
    let values = file.values();
    (values.theme == look.theme && values.language == look.language).then(|| write_seen(file))
}

#[cfg(test)]
#[path = "shared_look_tests.rs"]
mod tests;
