//! Internationalization (i18n) and localization support for Bareed.
//!
//! All Rust-side user-visible strings flow through `tr`, `tr_fmt`, and `tr_n`,
//! backed by the exact same gettext `.po` catalog that Slint compiles for
//! `@tr(...)` in `src/ui/desktop.slint`.
use chrono::{DateTime, Datelike, NaiveDate, TimeZone, Weekday};
use std::fmt::Display;
#[cfg(not(test))]
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Arc, Once};

mod catalog {
    include!(concat!(env!("OUT_DIR"), "/i18n_catalog.rs"));
}

/// Supported UI languages.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[repr(u8)]
pub enum Lang {
    #[default]
    En = 0,
    Ar = 1,
}

impl Lang {
    /// BCP 47 primary language tag.
    pub const fn code(self) -> &'static str {
        match self {
            Lang::En => "en",
            Lang::Ar => "ar",
        }
    }

    /// Language identifier accepted by `slint::select_bundled_translation`.
    /// Empty string selects Slint's built-in source language (English).
    pub const fn slint_code(self) -> &'static str {
        match self {
            Lang::En => "",
            Lang::Ar => "ar",
        }
    }

    /// HTML `dir` attribute value.
    pub const fn html_dir(self) -> &'static str {
        if self.is_rtl() { "rtl" } else { "ltr" }
    }

    /// Whether this language uses a Right-to-Left layout.
    pub const fn is_rtl(self) -> bool {
        matches!(self, Lang::Ar)
    }

    /// Parses a BCP 47 / POSIX locale tag (e.g. `"ar"`, `"ar-SA"`, `"ar_EG.UTF-8"`, `"en-US"`).
    pub fn from_tag(tag: &str) -> Option<Self> {
        let primary = tag
            .trim()
            .split(['-', '_', '.', '@'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        match primary.as_str() {
            "ar" => Some(Lang::Ar),
            "en" => Some(Lang::En),
            _ => None,
        }
    }
}

#[cfg(not(test))]
static ACTIVE_LANG: AtomicU8 = AtomicU8::new(Lang::En as u8);

#[cfg(test)]
thread_local! {
    static TEST_LANG: std::cell::Cell<u8> = const { std::cell::Cell::new(Lang::En as u8) };
}

/// Returns the currently active UI language.
pub fn current_lang() -> Lang {
    #[cfg(test)]
    let raw = TEST_LANG.with(std::cell::Cell::get);
    #[cfg(not(test))]
    let raw = ACTIVE_LANG.load(Ordering::Relaxed);
    match raw {
        1 => Lang::Ar,
        _ => Lang::En,
    }
}

/// Sets the active UI language process-wide (thread-local in unit tests so
/// parallel tests never race on `ACTIVE_LANG`).
pub fn set_lang(lang: Lang) {
    #[cfg(test)]
    TEST_LANG.with(|c| c.set(lang as u8));
    #[cfg(not(test))]
    ACTIVE_LANG.store(lang as u8, Ordering::Relaxed);
}

/// Returns true when the active UI language is Right-to-Left.
pub fn is_rtl() -> bool {
    current_lang().is_rtl()
}

/// First day of the week for the active UI language:
/// Sunday for Arabic (Sun–Sat week, Sun–Thu work week),
/// Monday for English (Mon–Sun week, Mon–Fri work week).
pub fn first_weekday() -> Weekday {
    match current_lang() {
        Lang::Ar => Weekday::Sun,
        Lang::En => Weekday::Mon,
    }
}

/// Normalizes a persisted `settings/language` value to `"system"`, `"en"`, or `"ar"`.
pub fn normalize_pref(raw: &str) -> &'static str {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("system") {
        return "system";
    }
    match Lang::from_tag(trimmed) {
        Some(Lang::Ar) => "ar",
        Some(Lang::En) => "en",
        None => "system",
    }
}

/// Detects the operating system's preferred UI language.
pub fn detect_os_lang() -> Lang {
    #[cfg(windows)]
    {
        // Primary language ID 0x01 is LANG_ARABIC (sublang covers all Arabic regions).
        let lang_id = unsafe { windows_sys::Win32::Globalization::GetUserDefaultUILanguage() };
        if (lang_id & 0x03FF) == 0x01 {
            return Lang::Ar;
        }
        if (lang_id & 0x03FF) == 0x09 {
            return Lang::En;
        }
    }
    #[cfg(target_os = "macos")]
    {
        if let Some(lang) = detect_macos_lang() {
            return lang;
        }
    }
    for key in ["LC_ALL", "LC_MESSAGES", "LANG"] {
        if let Ok(val) = std::env::var(key) {
            if let Some(lang) = Lang::from_tag(&val) {
                return lang;
            }
        }
    }
    Lang::En
}

#[cfg(target_os = "macos")]
fn detect_macos_lang() -> Option<Lang> {
    let langs = objc2_foundation::NSLocale::preferredLanguages();
    for entry in langs.iter() {
        let tag = entry.to_string();
        if tag.trim().is_empty() {
            continue;
        }
        if let Some(lang) = Lang::from_tag(&tag) {
            return Some(lang);
        }
        // Stop after checking the primary OS language if it is not yet supported,
        // matching standard English fallback behavior.
        return Some(Lang::En);
    }
    None
}

/// Returns an explicit language override from `--lang` or `BAREED_LANG` if set,
/// together with the source label (`"--lang"` or `"BAREED_LANG"`).
pub fn cli_or_env_override_with_source(cli_arg: Option<&str>) -> Option<(Lang, &'static str)> {
    let parse_explicit = |raw: &str| -> Option<Lang> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return None;
        }
        if trimmed.eq_ignore_ascii_case("system") {
            return Some(detect_os_lang());
        }
        Lang::from_tag(trimmed)
    };
    if let Some(arg) = cli_arg {
        if let Some(lang) = parse_explicit(arg) {
            return Some((lang, "--lang"));
        }
    }
    if let Ok(env_val) = std::env::var("BAREED_LANG") {
        if let Some(lang) = parse_explicit(&env_val) {
            return Some((lang, "BAREED_LANG"));
        }
    }
    None
}

/// Returns an explicit language override from `--lang` or `BAREED_LANG` if set.
pub fn cli_or_env_override(cli_arg: Option<&str>) -> Option<Lang> {
    cli_or_env_override_with_source(cli_arg).map(|(lang, _)| lang)
}

/// Returns `"--lang"` or `"BAREED_LANG"` when a launch-time language override
/// is active for this session.
pub fn active_override_source(cli_arg: Option<&str>) -> Option<&'static str> {
    cli_or_env_override_with_source(cli_arg).map(|(_, src)| src)
}

/// Resolves a Settings language selection through the same precedence rules
/// (`--lang` > `BAREED_LANG` > saved preference > OS language).
/// Returns `(normalized_pref_to_persist, effective_lang, active_override_source)`.
pub fn select_language_pref(cli_arg: Option<&str>, raw_pref: &str) -> (&'static str, Lang, Option<&'static str>) {
    let pref = normalize_pref(raw_pref);
    if let Some((lang, src)) = cli_or_env_override_with_source(cli_arg) {
        return (pref, lang, Some(src));
    }
    let lang = match pref {
        "ar" => Lang::Ar,
        "en" => Lang::En,
        _ => detect_os_lang(),
    };
    (pref, lang, None)
}

/// Localized Settings note explaining an active launch-time language override.
pub fn override_note(cli_arg: Option<&str>) -> String {
    match active_override_source(cli_arg) {
        Some(src) => tr1(
            "Active language is overridden by {} for this session. Changes saved here apply next time Bareed starts without it.",
            &src,
        ),
        None => String::new(),
    }
}

/// Resolves the UI language with precedence:
/// `--lang` CLI flag > `BAREED_LANG` env var > saved `settings/language` pref > OS UI language.
pub fn resolve_lang_with_pref(cli_arg: Option<&str>, pref: &str) -> Lang {
    if let Some(lang) = cli_or_env_override(cli_arg) {
        return lang;
    }
    match normalize_pref(pref) {
        "ar" => Lang::Ar,
        "en" => Lang::En,
        _ => detect_os_lang(),
    }
}

/// Resolves the startup language with precedence:
/// `--lang` CLI flag > `BAREED_LANG` env var > OS UI language.
/// `"system"` (or empty) explicitly selects OS auto-detection.
pub fn resolve_lang(cli_arg: Option<&str>) -> Lang {
    resolve_lang_with_pref(cli_arg, "system")
}

/// Registers the vendored SIL OFL 1.1 Noto Sans Arabic variable font with
/// Slint's shared `fontique` collection so Arabic, Persian, and Urdu render
/// crisply on every OS (including minimal Linux environments).
///
/// Must be called after selecting a Slint backend and before rendering text.
pub fn register_bundled_fonts() {
    static INIT: Once = Once::new();
    INIT.call_once(|| {
        use slint::fontique_012::fontique;
        static NOTO_ARABIC: &[u8] = include_bytes!("../assets/fonts/NotoSansArabic-Variable.ttf");
        let blob = fontique::Blob::new(Arc::new(NOTO_ARABIC));
        let mut collection = slint::fontique_012::shared_collection();
        let fonts = collection.register_fonts(blob, None);
        if fonts.is_empty() {
            return;
        }
        let arabic = fontique::Script::from_bytes(*b"Arab");
        collection.append_fallbacks(
            fontique::FallbackKey::new(arabic, None),
            fonts.iter().map(|(id, _)| *id),
        );
    });
}

/// Applies the active language and RTL state to a Slint `Desktop` instance.
pub fn apply_ui_lang(ui: &crate::Desktop) {
    use slint::ComponentHandle;
    let lang = current_lang();
    let _ = slint::select_bundled_translation(lang.slint_code());
    ui.global::<crate::Dir>().set_rtl(lang.is_rtl());
    ui.set_rtl(lang.is_rtl());
}

/// Translates a static English UI string into the active language.
/// Returns `msgid` verbatim when English is active (zero allocation).
pub fn tr(msgid: &'static str) -> &'static str {
    match current_lang() {
        Lang::En => msgid,
        Lang::Ar => catalog::lookup_ar(msgid).unwrap_or(msgid),
    }
}

/// Translates a dynamically owned string if a catalog entry matches, otherwise
/// returns it unchanged.
pub fn tr_str(msgid: &str) -> String {
    match current_lang() {
        Lang::En => msgid.to_owned(),
        Lang::Ar => catalog::lookup_ar(msgid).unwrap_or(msgid).to_owned(),
    }
}

/// Formats a translated template containing `{}` (sequential) or `{0}`/`{1}`
/// (positional) placeholders, matching Slint's `@tr(...)` formatting syntax.
pub fn tr_fmt(msgid: &'static str, args: &[&dyn Display]) -> String {
    let template = tr(msgid);
    format_template(template, args)
}

/// Convenience for one-argument translated format strings.
pub fn tr1(msgid: &'static str, a: &dyn Display) -> String {
    tr_fmt(msgid, &[a])
}

/// Convenience for two-argument translated format strings.
pub fn tr2(msgid: &'static str, a: &dyn Display, b: &dyn Display) -> String {
    tr_fmt(msgid, &[a, b])
}

/// CLDR / gettext 6-form plural index for Arabic:
/// - 0: zero (`n == 0`)
/// - 1: one (`n == 1`)
/// - 2: two (`n == 2`)
/// - 3: few (`3..=10` mod 100)
/// - 4: many (`11..=99` mod 100)
/// - 5: other (`100, 101, 102, 200, ...`)
pub fn arabic_plural_index(n: i64) -> usize {
    let n = n.unsigned_abs();
    if n == 0 {
        0
    } else if n == 1 {
        1
    } else if n == 2 {
        2
    } else if (3..=10).contains(&(n % 100)) {
        3
    } else if (11..=99).contains(&(n % 100)) {
        4
    } else {
        5
    }
}

/// Translates a pluralized message (using `{}` or `{n}` for the count `n`).
pub fn tr_n(singular: &'static str, plural: &'static str, n: i64) -> String {
    let template = match current_lang() {
        Lang::En => {
            if n == 1 { singular } else { plural }
        }
        Lang::Ar => {
            let idx = arabic_plural_index(n);
            catalog::lookup_ar_plural(singular, idx)
                .unwrap_or(if n == 1 { singular } else { plural })
        }
    };
    format_template(template, &[&n])
}

fn format_template(template: &str, args: &[&dyn Display]) -> String {
    use std::fmt::Write;
    let mut out = String::with_capacity(template.len() + 16);
    let mut pos = 0;
    let mut next_idx = 0;
    while let Some(rel) = template[pos..].find(['{', '}']) {
        let p = pos + rel;
        out.push_str(&template[pos..p]);
        let rest = &template[p..];
        if rest.starts_with("{{") {
            out.push('{');
            pos = p + 2;
            continue;
        }
        if rest.starts_with("}}") {
            out.push('}');
            pos = p + 2;
            continue;
        }
        if rest.starts_with('{') {
            if let Some(close) = rest.find('}') {
                let spec = rest[1..close].trim();
                let picked = if spec.is_empty() || spec == "n" {
                    let i = next_idx;
                    next_idx += 1;
                    args.get(i)
                } else if let Ok(i) = spec.parse::<usize>() {
                    args.get(i)
                } else {
                    None
                };
                if let Some(val) = picked {
                    let _ = write!(out, "{val}");
                } else {
                    out.push_str(&rest[..=close]);
                }
                pos = p + close + 1;
                continue;
            }
        }
        out.push(rest.chars().next().unwrap());
        pos = p + 1;
    }
    out.push_str(&template[pos..]);
    out
}

// ---------------------------------------------------------------------------
// Localized date, month, weekday, folder, provider & search-filter helpers
// ---------------------------------------------------------------------------

const EN_MONTHS: [&str; 12] = [
    "January", "February", "March", "April", "May", "June",
    "July", "August", "September", "October", "November", "December",
];
const AR_MONTHS: [&str; 12] = [
    "يناير", "فبراير", "مارس", "أبريل", "مايو", "يونيو",
    "يوليو", "أغسطس", "سبتمبر", "أكتوبر", "نوفمبر", "ديسمبر",
];
const EN_MONTHS_SHORT: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun",
    "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const AR_MONTHS_SHORT: [&str; 12] = [
    "يناير", "فبراير", "مارس", "أبريل", "مايو", "يونيو",
    "يوليو", "أغسطس", "سبتمبر", "أكتوبر", "نوفمبر", "ديسمبر",
];

/// Full month name for `month` in `1..=12`.
pub fn month_name(month: u32) -> &'static str {
    let idx = month.saturating_sub(1).min(11) as usize;
    match current_lang() {
        Lang::En => EN_MONTHS[idx],
        Lang::Ar => AR_MONTHS[idx],
    }
}

/// Abbreviated month name for `month` in `1..=12`.
pub fn month_short(month: u32) -> &'static str {
    let idx = month.saturating_sub(1).min(11) as usize;
    match current_lang() {
        Lang::En => EN_MONTHS_SHORT[idx],
        Lang::Ar => AR_MONTHS_SHORT[idx],
    }
}

/// Full weekday name.
pub fn weekday_name(w: Weekday) -> &'static str {
    match current_lang() {
        Lang::En => match w {
            Weekday::Mon => "Monday",
            Weekday::Tue => "Tuesday",
            Weekday::Wed => "Wednesday",
            Weekday::Thu => "Thursday",
            Weekday::Fri => "Friday",
            Weekday::Sat => "Saturday",
            Weekday::Sun => "Sunday",
        },
        Lang::Ar => match w {
            Weekday::Mon => "الاثنين",
            Weekday::Tue => "الثلاثاء",
            Weekday::Wed => "الأربعاء",
            Weekday::Thu => "الخميس",
            Weekday::Fri => "الجمعة",
            Weekday::Sat => "السبت",
            Weekday::Sun => "الأحد",
        },
    }
}

/// Short weekday name.
pub fn weekday_short(w: Weekday) -> &'static str {
    match current_lang() {
        Lang::En => match w {
            Weekday::Mon => "Mon",
            Weekday::Tue => "Tue",
            Weekday::Wed => "Wed",
            Weekday::Thu => "Thu",
            Weekday::Fri => "Fri",
            Weekday::Sat => "Sat",
            Weekday::Sun => "Sun",
        },
        Lang::Ar => match w {
            Weekday::Mon => "الاثنين",
            Weekday::Tue => "الثلاثاء",
            Weekday::Wed => "الأربعاء",
            Weekday::Thu => "الخميس",
            Weekday::Fri => "الجمعة",
            Weekday::Sat => "السبت",
            Weekday::Sun => "الأحد",
        },
    }
}

/// `"December 2026"` / `"ديسمبر 2026"`.
pub fn format_month_year(d: NaiveDate) -> String {
    format!("{} {}", month_name(d.month()), d.year())
}

/// `"Saturday, December 12, 2026"` / `"السبت، 12 ديسمبر 2026"`.
pub fn format_long_date(d: NaiveDate) -> String {
    match current_lang() {
        Lang::En => format!("{}, {} {}, {}", weekday_name(d.weekday()), month_name(d.month()), d.day(), d.year()),
        Lang::Ar => format!("{}، {} {} {}", weekday_name(d.weekday()), d.day(), month_name(d.month()), d.year()),
    }
}

/// `"Saturday, 12 December 2026"` (accessible date label) / `"السبت، 12 ديسمبر 2026"`.
pub fn format_accessible_date(d: NaiveDate) -> String {
    match current_lang() {
        Lang::En => format!("{}, {} {} {}", weekday_name(d.weekday()), d.day(), month_name(d.month()), d.year()),
        Lang::Ar => format!("{}، {} {} {}", weekday_name(d.weekday()), d.day(), month_name(d.month()), d.year()),
    }
}

/// `"12 December 2026"` / `"12 ديسمبر 2026"`.
pub fn format_dmy(d: NaiveDate) -> String {
    format!("{} {} {}", d.day(), month_name(d.month()), d.year())
}

/// `"Saturday, December 12"` / `"السبت، 12 ديسمبر"`.
pub fn format_weekday_month_day(d: NaiveDate) -> String {
    match current_lang() {
        Lang::En => format!("{}, {} {}", weekday_name(d.weekday()), month_name(d.month()), d.day()),
        Lang::Ar => format!("{}، {} {}", weekday_name(d.weekday()), d.day(), month_name(d.month())),
    }
}

/// `"December 12, 2026"` / `"12 ديسمبر 2026"`.
pub fn format_month_day_year_long(d: NaiveDate) -> String {
    match current_lang() {
        Lang::En => format!("{} {}, {}", month_name(d.month()), d.day(), d.year()),
        Lang::Ar => format!("{} {} {}", d.day(), month_name(d.month()), d.year()),
    }
}

/// `"Sat Dec 12"` / `"السبت 12 ديسمبر"`.
pub fn format_short_weekday_date(d: NaiveDate) -> String {
    match current_lang() {
        Lang::En => format!("{} {} {}", weekday_short(d.weekday()), month_short(d.month()), d.day()),
        Lang::Ar => format!("{} {} {}", weekday_short(d.weekday()), d.day(), month_short(d.month())),
    }
}

/// `"Dec 12, 2026"` / `"12 ديسمبر 2026"`.
pub fn format_short_month_day_year(d: NaiveDate) -> String {
    match current_lang() {
        Lang::En => format!("{} {}, {}", month_short(d.month()), d.day(), d.year()),
        Lang::Ar => format!("{} {} {}", d.day(), month_short(d.month()), d.year()),
    }
}

/// `"Dec 12, 2026 · 14:30"` / `"12 ديسمبر 2026 · 14:30"`.
pub fn format_mail_datetime<Tz: TimeZone>(dt: &DateTime<Tz>) -> String
where
    Tz::Offset: Display,
{
    let d = dt.date_naive();
    let hm = dt.format("%H:%M");
    match current_lang() {
        Lang::En => format!("{} {:02}, {} · {hm}", month_short(d.month()), d.day(), d.year()),
        Lang::Ar => format!("{} {} {} · {hm}", d.day(), month_short(d.month()), d.year()),
    }
}

/// `"Saturday, December 12, 2026 14:30"` / `"السبت، 12 ديسمبر 2026 14:30"`.
pub fn format_sent_datetime<Tz: TimeZone>(dt: &DateTime<Tz>) -> String
where
    Tz::Offset: Display,
{
    format!("{} {}", format_long_date(dt.date_naive()), dt.format("%H:%M"))
}

/// Translates well-known built-in folder display names while leaving custom
/// user-created folders untouched.
pub fn format_folder_name(name: &str, role: &str) -> String {
    if current_lang() == Lang::En {
        return name.to_owned();
    }
    match role {
        "inbox" => return tr("Inbox").to_owned(),
        "starred" => return tr("Starred").to_owned(),
        "sent" => return tr("Sent").to_owned(),
        "draft" => {
            if name == "Scheduled" {
                return tr("Scheduled").to_owned();
            }
            return tr("Drafts").to_owned();
        }
        "drafts" => return tr("Server drafts").to_owned(),
        "archive" => return tr("Archive").to_owned(),
        "junk" | "spam" => return tr("Junk Email").to_owned(),
        "trash" => return tr("Trash").to_owned(),
        _ => {}
    }
    match name {
        "Inbox" => tr("Inbox").to_owned(),
        "Starred" => tr("Starred").to_owned(),
        "Sent" | "Sent Items" | "Sent Mail" => tr("Sent").to_owned(),
        "Drafts" => tr("Drafts").to_owned(),
        "Server drafts" => tr("Server drafts").to_owned(),
        "Scheduled" => tr("Scheduled").to_owned(),
        "Snoozed" => tr("Snoozed").to_owned(),
        "Archive" => tr("Archive").to_owned(),
        "Trash" | "Deleted Items" => tr("Trash").to_owned(),
        "Junk" | "Junk Email" | "Spam" => tr("Junk Email").to_owned(),
        other => other.to_owned(),
    }
}

/// Maps a possibly-localized search filter choice (from a ComboBox) back to
/// its canonical English token used by `search::apply` / `workspace`.
pub fn canonical_search_choice(choice: &str) -> &str {
    for &canon in &[
        "This folder",
        "All folders",
        "Any time",
        "Today",
        "Last 7 days",
        "Last 30 days",
        "This year",
        "Custom dates",
        "Unread",
        "Flagged",
        "Attachments",
        "From",
        "To",
        "Subject",
    ] {
        if choice == canon || catalog::lookup_ar(canon) == Some(choice) {
            return canon;
        }
    }
    choice
}

#[cfg(test)]
pub mod test_support {
    use super::*;
    use std::sync::{Mutex, MutexGuard};

    static LANG_LOCK: Mutex<()> = Mutex::new(());

    /// Acquires the global test language lock and sets `lang`, restoring the
    /// previous language on drop. Ensures parallel tests never race on `ACTIVE_LANG`.
    pub struct ScopedLang {
        prev: Lang,
        _guard: MutexGuard<'static, ()>,
    }

    impl ScopedLang {
        pub fn new(lang: Lang) -> Self {
            let guard = LANG_LOCK.lock().unwrap_or_else(|e| e.into_inner());
            let prev = current_lang();
            set_lang(lang);
            Self { prev, _guard: guard }
        }
    }

    impl Drop for ScopedLang {
        fn drop(&mut self) {
            set_lang(self.prev);
            let _ = slint::select_bundled_translation(self.prev.slint_code());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn arabic_plural_forms_match_cldr_rules() {
        assert_eq!(arabic_plural_index(0), 0);
        assert_eq!(arabic_plural_index(1), 1);
        assert_eq!(arabic_plural_index(2), 2);
        for n in [3, 5, 10, 103, 110] {
            assert_eq!(arabic_plural_index(n), 3, "few for {n}");
        }
        for n in [11, 15, 25, 99, 111, 199] {
            assert_eq!(arabic_plural_index(n), 4, "many for {n}");
        }
        for n in [100, 101, 102, 200, 1000] {
            assert_eq!(arabic_plural_index(n), 5, "other for {n}");
        }
    }

    #[test]
    fn lang_tag_parsing_and_formatting() {
        assert_eq!(Lang::from_tag("ar"), Some(Lang::Ar));
        assert_eq!(Lang::from_tag("ar-SA"), Some(Lang::Ar));
        assert_eq!(Lang::from_tag("ar_EG.UTF-8"), Some(Lang::Ar));
        assert_eq!(Lang::from_tag("en-US"), Some(Lang::En));
        assert_eq!(Lang::from_tag("fr-FR"), None);
        assert_eq!(format_template("Hello {}, {}!", &[&"World", &42]), "Hello World, 42!");
        assert_eq!(format_template("{1} before {0}", &[&"A", &"B"]), "B before A");
        assert_eq!(format_template("Escaped {{braces}} {}", &[&1]), "Escaped {braces} 1");
    }

    #[test]
    fn dates_match_english_and_localize_in_arabic() {
        let d = NaiveDate::from_ymd_opt(2026, 12, 12).unwrap();
        {
            let _g = test_support::ScopedLang::new(Lang::En);
            assert_eq!(format_month_year(d), "December 2026");
            assert_eq!(format_long_date(d), "Saturday, December 12, 2026");
            assert_eq!(format_short_weekday_date(d), "Sat Dec 12");
            assert_eq!(format_dmy(d), "12 December 2026");
        }
        {
            let _g = test_support::ScopedLang::new(Lang::Ar);
            assert_eq!(format_month_year(d), "ديسمبر 2026");
            assert_eq!(format_long_date(d), "السبت، 12 ديسمبر 2026");
            assert_eq!(format_short_weekday_date(d), "السبت 12 ديسمبر");
            assert_eq!(format_dmy(d), "12 ديسمبر 2026");
        }
    }
}
