//! Maps keys typed on non-Latin keyboard layouts (especially Windows, macOS,
//! and Linux Arabic 101 / 102 layouts) back to their physical QWERTY key
//! equivalents so keyboard shortcuts work identically regardless of the active
//! input language.
//!
//! ASCII characters are returned unchanged so Latin shortcuts are never altered.
//! Multi-character Arabic ligature keys (e.g. `لا`, `لأ`, `لإ`, `لآ` on physical
//! keys B, G, T) are handled on the full `&str`.

/// Maps a key event's `text` to its lowercase Latin equivalent when the key
/// comes from an Arabic (101 / 102 / macOS) keyboard layout or Arabic-Indic
/// digits. Returns `None` if `text` is already ASCII or has no Arabic mapping.
pub fn arabic_to_latin(text: &str) -> Option<&'static str> {
    if text.is_empty() || text.is_ascii() {
        return None;
    }
    // Multi-char Arabic ligature keys (Windows Arabic 101/102: B, Shift+B, Shift+G, Shift+T).
    match text {
        "لا" | "لآ" => return Some("b"),
        "لأ" => return Some("g"),
        "لإ" => return Some("t"),
        _ => {}
    }
    let mut chars = text.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        return None;
    }
    Some(match c {
        // Row 1: Q W E R T Y U I O P [ ]
        '\u{0636}' | '\u{064E}' => "q", // ض / fathah (Shift+Q)
        '\u{0635}' | '\u{064B}' => "w", // ص / fathatan (Shift+W)
        '\u{062B}' | '\u{064F}' => "e", // ث / dammah (Shift+E)
        '\u{0642}' | '\u{064C}' => "r", // ق / dammatan (Shift+R)
        '\u{0641}' => "t",              // ف (T)
        '\u{063A}' | '\u{0625}' => "y", // غ / إ (Shift+Y)
        '\u{0639}' => "u",              // ع (U)
        '\u{0647}' => "i",              // ه (I)
        '\u{062E}' => "o",              // خ (O)
        '\u{062D}' | '\u{061B}' => "p", // ح / ؛ (Shift+P)
        '\u{062C}' => "[",              // ج
        '\u{062F}' => "]",              // د

        // Row 2: A S D F G H J K L ; '
        '\u{0634}' | '\u{0650}' => "a", // ش / kasrah (Shift+A)
        '\u{0633}' | '\u{064D}' => "s", // س / kasratan (Shift+S)
        '\u{064A}' => "d",              // ي (D)
        '\u{0628}' => "f",              // ب (F)
        '\u{0644}' => "g",              // ل (G)
        '\u{0627}' | '\u{0623}' => "h", // ا / أ (Shift+H)
        '\u{062A}' | '\u{0640}' => "j", // ت / tatweel (Shift+J)
        '\u{0646}' | '\u{060C}' => "k", // ن / ، (Shift+K)
        '\u{0645}' => "l",              // م (L)
        '\u{0643}' => ";",              // ك
        '\u{0637}' => "'",              // ط

        // Row 3: Z X C V B N M , . / ?
        '\u{0626}' => "z",              // ئ (Z)
        '\u{0621}' | '\u{0652}' => "x", // ء / sukun (Shift+X)
        '\u{0624}' => "c",              // ؤ (C)
        '\u{0631}' => "v",              // ر (V)
        '\u{0649}' | '\u{0622}' => "n", // ى / آ (Shift+N)
        '\u{0629}' => "m",              // ة (M)
        '\u{0648}' => ",",              // و
        '\u{0632}' => ".",              // ز
        '\u{0638}' => "/",              // ظ
        '\u{061F}' => "?",              // ؟ (Arabic question mark, Shift+/)

        // Arabic-Indic digits (٠–٩) produced by Arabic layouts.
        '\u{0660}' => "0",
        '\u{0661}' => "1",
        '\u{0662}' => "2",
        '\u{0663}' => "3",
        '\u{0664}' => "4",
        '\u{0665}' => "5",
        '\u{0666}' => "6",
        '\u{0667}' => "7",
        '\u{0668}' => "8",
        '\u{0669}' => "9",

        _ => return None,
    })
}

thread_local! {
    /// The Latin letter or digit of the key being pressed (see `physical_key`).
    static PRESSED: std::cell::Cell<Option<&'static str>> = const { std::cell::Cell::new(None) };
}

/// Notes the key being pressed; `None` for other keys and once it is let go.
pub fn set_pressed(latin: Option<&'static str>) {
    PRESSED.set(latin);
}

/// Whether `text` is letters or digits of a script other than Latin, such as
/// Cyrillic, Greek, Hebrew, Persian or Thai. Accented Latin letters are not:
/// the letters of those keyboards are where their users expect them.
fn other_script(text: &str) -> bool {
    !text.is_empty()
        && text.chars().all(|c| {
            c.is_alphanumeric()
                && c >= '\u{0370}'
                && !matches!(c, '\u{1E00}'..='\u{1EFF}' | '\u{2C60}'..='\u{2C7F}' | '\u{A720}'..='\u{A7FF}'
                    | '\u{E000}'..='\u{F8FF}' | '\u{FB00}'..='\u{FB06}' | '\u{FF21}'..='\u{FF5A}')
        })
}

/// Normalizes a key press text for shortcut lookup: letters and digits of
/// other scripts become the lowercase Latin letter or digit of the same key,
/// everything else is lowercased.
pub fn normalize_shortcut_key(text: &str) -> String {
    if let Some(latin) = PRESSED.get().filter(|_| other_script(text)) {
        latin.to_owned()
    } else if let Some(latin) = arabic_to_latin(text) {
        latin.to_owned()
    } else {
        text.to_lowercase()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_every_arabic_101_letter_and_punctuation_to_qwerty() {
        let cases = [
            ("ض", "q"), ("ص", "w"), ("ث", "e"), ("ق", "r"), ("ف", "t"),
            ("غ", "y"), ("ع", "u"), ("ه", "i"), ("خ", "o"), ("ح", "p"),
            ("ش", "a"), ("س", "s"), ("ي", "d"), ("ب", "f"), ("ل", "g"),
            ("ا", "h"), ("ت", "j"), ("ن", "k"), ("م", "l"),
            ("ئ", "z"), ("ء", "x"), ("ؤ", "c"), ("ر", "v"), ("لا", "b"),
            ("ى", "n"), ("ة", "m"), ("؟", "?"),
            // Shifted Arabic forms (Ctrl+Shift on Arabic layout)
            ("ٌ", "r"), ("لأ", "g"), ("لإ", "t"), ("لآ", "b"), ("آ", "n"),
            ("ِ", "a"), ("َ", "q"), ("ُ", "e"), ("ـ", "j"), ("،", "k"),
            // Arabic-Indic digits
            ("٠", "0"), ("١", "1"), ("٢", "2"), ("٣", "3"), ("٤", "4"),
            ("٥", "5"), ("٦", "6"), ("٧", "7"), ("٨", "8"), ("٩", "9"),
        ];
        for (arabic, latin) in cases {
            assert_eq!(arabic_to_latin(arabic), Some(latin), "mapping {arabic}");
            assert_eq!(normalize_shortcut_key(arabic), latin, "normalizing {arabic}");
        }
    }

    #[test]
    fn leaves_ascii_and_unknown_strings_alone() {
        assert_eq!(arabic_to_latin("r"), None);
        assert_eq!(arabic_to_latin("R"), None);
        assert_eq!(arabic_to_latin("?"), None);
        assert_eq!(arabic_to_latin(""), None);
        assert_eq!(normalize_shortcut_key("R"), "r");
        assert_eq!(normalize_shortcut_key("+"), "+");
        assert_eq!(normalize_shortcut_key("-"), "-");
    }

    #[test]
    fn shortcuts_follow_the_key_in_every_keyboard_language() {
        let mail = crate::shortcuts::Context { mode: "Mail", ..Default::default() };
        let press = |text| crate::shortcuts::command(crate::shortcuts::Press { text, ctrl: true, shift: false, alt: false }, &mail);
        // Russian, Greek, Hebrew and Persian texts of the N, R and 1 keys.
        for (key, texts, want) in [
            ("n", ["\u{0442}", "\u{03BD}", "\u{05DE}", "\u{062F}"], "Compose"),
            ("r", ["\u{043A}", "\u{03C1}", "\u{05E8}", "\u{0642}"], "Reply"),
            ("1", ["\u{06F1}", "\u{0967}", "\u{0E51}", "\u{0661}"], "Mail"),
        ] {
            set_pressed(Some(key));
            for text in texts {
                assert_eq!(press(text), Some(want), "{text} on the {key} key");
            }
        }
        // Latin letters stay what they are, wherever they are on the keyboard:
        // here a French A on the English Q key.
        set_pressed(Some("q"));
        assert_eq!(press("a"), Some("Select all"));
        assert_eq!(normalize_shortcut_key("\u{00E9}"), "\u{00E9}");
        assert_eq!(normalize_shortcut_key("\u{1EBF}"), "\u{1EBF}");
        assert_eq!(normalize_shortcut_key("\u{F700}"), "\u{F700}", "keys without a letter are left alone");
        // Nothing is held on to once the key is up.
        set_pressed(None);
        assert_eq!(press("\u{0442}"), None);
    }

    #[test]
    fn r9_non_arabic_layout_chars_are_not_remapped() {
        // Curly quotes, math signs, and Persian-only digits/letters must NOT hijack non-Arabic layouts.
        for ch in ["\u{2018}", "\u{2019}", "\u{00F7}", "\u{00D7}", "۱", "۰", "۵", "ی", "ک", "پ"] {
            assert_eq!(arabic_to_latin(ch), None, "must not remap {ch:?}");
        }
        let mail = crate::shortcuts::Context { mode: "Mail", ..Default::default() };
        assert_eq!(
            crate::shortcuts::command(
                crate::shortcuts::Press { text: "\u{2018}", ctrl: true, shift: false, alt: false },
                &mail,
            ),
            None,
            "Ctrl+‘ must not trigger Mark unread"
        );
        assert_eq!(
            crate::shortcuts::command(
                crate::shortcuts::Press { text: "۱", ctrl: true, shift: false, alt: false },
                &mail,
            ),
            None,
            "Ctrl+Persian-1 must not trigger Mail"
        );
    }
}
