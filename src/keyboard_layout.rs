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
        '\u{0639}' | '\u{2018}' => "u", // ع / ‘ (Shift+U)
        '\u{0647}' | '\u{00F7}' => "i", // ه / ÷ (Shift+I)
        '\u{062E}' | '\u{00D7}' => "o", // خ / × (Shift+O)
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
        '\u{0629}' | '\u{2019}' => "m", // ة / ’ (Shift+M)
        '\u{0648}' => ",",              // و
        '\u{0632}' => ".",              // ز
        '\u{0638}' => "/",              // ظ
        '\u{061F}' => "?",              // ؟ (Arabic question mark, Shift+/)

        // Arabic-Indic (٠–٩) and Extended Arabic-Indic / Persian (۰–۹) digits.
        '\u{0660}' | '\u{06F0}' => "0",
        '\u{0661}' | '\u{06F1}' => "1",
        '\u{0662}' | '\u{06F2}' => "2",
        '\u{0663}' | '\u{06F3}' => "3",
        '\u{0664}' | '\u{06F4}' => "4",
        '\u{0665}' | '\u{06F5}' => "5",
        '\u{0666}' | '\u{06F6}' => "6",
        '\u{0667}' | '\u{06F7}' => "7",
        '\u{0668}' | '\u{06F8}' => "8",
        '\u{0669}' | '\u{06F9}' => "9",

        // Arabic 102 / Persian extra variants that map to the same physical keys.
        '\u{06CC}' => "d", // Farsi yeh on D
        '\u{06A9}' => ";", // Keheh on ;
        '\u{067E}' => "m", // Peh variant

        _ => return None,
    })
}

/// Normalizes a key press text for shortcut lookup: maps Arabic keyboard keys
/// to their lowercase Latin equivalent, otherwise lowercases the input.
pub fn normalize_shortcut_key(text: &str) -> String {
    if let Some(latin) = arabic_to_latin(text) {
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
            // Arabic-Indic and Persian digits
            ("٠", "0"), ("١", "1"), ("٢", "2"), ("٣", "3"), ("٤", "4"),
            ("٥", "5"), ("٦", "6"), ("٧", "7"), ("٨", "8"), ("٩", "9"),
            ("۰", "0"), ("۱", "1"), ("۵", "5"),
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
}
