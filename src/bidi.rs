//! Bidirectional (BiDi) text utilities following Unicode UAX #9.
//!
//! Used across Bareed to:
//! - Determine paragraph base direction (`first_strong_dir` / `is_rtl_paragraph`)
//!   for Arabic, Hebrew, Persian, Urdu, Syriac, Thaana, and mixed-script text.
//! - Isolate embedded names, email addresses, URLs, and shortcut keys with
//!   Unicode Bidi Isolates (`FSI`/`LRI`/`PDI`) so punctuation and runs never
//!   bleed across directional boundaries.
//! - Split multi-paragraph mail bodies into directionally homogeneous blocks
//!   so Slint aligns each paragraph to its own natural start edge.

/// Unicode First Strong Isolate (FSI, U+2068).
pub const FSI: char = '\u{2068}';
/// Unicode Left-to-Right Isolate (LRI, U+2066).
pub const LRI: char = '\u{2066}';
/// Unicode Right-to-Left Isolate (RLI, U+2067).
pub const RLI: char = '\u{2067}';
/// Unicode Pop Directional Isolate (PDI, U+2069).
pub const PDI: char = '\u{2069}';

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TextDir {
    Ltr,
    Rtl,
    Neutral,
}

/// True if `c` is a strong Right-to-Left character (Unicode Bidi_Class `R` or `AL`).
/// Covers Hebrew, Arabic, Syriac, Thaana, N'Ko, Samaritan, Mandaic, Arabic Extended,
/// Arabic Presentation Forms, and mathematical Arabic symbols.
pub fn is_strong_rtl(c: char) -> bool {
    let cp = c as u32;
    matches!(
        cp,
        0x0590..=0x05FF   // Hebrew
        | 0x0608          // Arabic Ray
        | 0x060B          // Afghani Sign
        | 0x060D          // Arabic Date Separator
        | 0x061B..=0x064A // Arabic core letters & punctuation
        | 0x066D..=0x066F // Arabic letters & five pointed star
        | 0x0671..=0x06D5 // Arabic extended letters (Persian/Urdu/etc.)
        | 0x06E5..=0x06E6 // Arabic small waw/yeh
        | 0x06EE..=0x06EF // Arabic dal/reh with inverted v
        | 0x06FA..=0x070D // Arabic & Syriac
        | 0x0710..=0x072F // Syriac
        | 0x074D..=0x07A5 // Syriac Supplement & Thaana
        | 0x07B1..=0x07EA // Thaana & N'Ko
        | 0x07F4..=0x07F5 // N'Ko
        | 0x07FA          // N'Ko
        | 0x0800..=0x0815 // Samaritan
        | 0x081A | 0x0824 | 0x0828
        | 0x0830..=0x083E
        | 0x0840..=0x0858 // Mandaic
        | 0x085E
        | 0x0860..=0x086A // Syriac Supplement
        | 0x0870..=0x088E // Arabic Extended-B
        | 0x08A0..=0x08C9 // Arabic Extended-A
        | 0x200F          // Right-to-Left Mark (RLM)
        | 0xFB1D          // Hebrew Presentation Forms
        | 0xFB1F..=0xFB28
        | 0xFB2A..=0xFB4F
        | 0xFB50..=0xFD3D // Arabic Presentation Forms-A
        | 0xFD50..=0xFDFC
        | 0xFE70..=0xFEFC // Arabic Presentation Forms-B
        | 0x10800..=0x10FFF
        | 0x1E800..=0x1EEBB // Adlam, Arabic Mathematical Alphabetic Symbols
    )
}

/// True if `c` is a strong Left-to-Right character (Latin, Greek, Cyrillic, CJK,
/// Hangul, Indic, Thai, etc., plus LRM U+200E).
pub fn is_strong_ltr(c: char) -> bool {
    if c == '\u{200E}' {
        return true;
    }
    if is_strong_rtl(c) {
        return false;
    }
    let cp = c as u32;
    // Exclude neutral / weak / combining / formatting / digits / punctuation / emoji.
    if cp <= 0x0040
        || (0x005B..=0x0060).contains(&cp)
        || (0x007B..=0x00B4).contains(&cp)
        || (0x0660..=0x066C).contains(&cp) // Arabic-Indic digits
        || (0x06F0..=0x06F9).contains(&cp) // Extended Arabic-Indic digits
        || (0x2000..=0x206F).contains(&cp) // General punctuation & bidi controls
        || (0xFE00..=0xFE0F).contains(&cp) // Variation selectors
    {
        return false;
    }
    c.is_alphabetic()
}

/// Returns `true` if `text` contains any strong RTL character.
pub fn has_rtl(text: &str) -> bool {
    text.chars().any(is_strong_rtl)
}

/// Determines the base direction of `text` per UAX #9 rules P2/P3,
/// skipping characters inside explicit isolate sequences (`FSI`/`LRI`/`RLI`..`PDI`).
pub fn first_strong_dir(text: &str) -> TextDir {
    let mut isolate_depth: usize = 0;
    for c in text.chars() {
        match c {
            FSI | LRI | RLI => {
                isolate_depth = isolate_depth.saturating_add(1);
                continue;
            }
            PDI => {
                isolate_depth = isolate_depth.saturating_sub(1);
                continue;
            }
            _ if isolate_depth > 0 => continue,
            _ => {}
        }
        if is_strong_rtl(c) {
            return TextDir::Rtl;
        }
        if is_strong_ltr(c) {
            return TextDir::Ltr;
        }
    }
    TextDir::Neutral
}

/// Resolves whether a paragraph should be treated as RTL, falling back to
/// `fallback_rtl` when the paragraph has no strong directional characters
/// (e.g., digits, punctuation, or emoji only).
pub fn is_rtl_paragraph(text: &str, fallback_rtl: bool) -> bool {
    match first_strong_dir(text) {
        TextDir::Rtl => true,
        TextDir::Ltr => false,
        TextDir::Neutral => fallback_rtl,
    }
}

/// Resolves direction for a subject line, ignoring common ASCII reply/forward
/// prefixes (`Re:`, `Fwd:`, `FW:`, `AW:`, `رد:`, `إعادة توجيه:`) so `"Re: مرحبا"`
/// resolves as RTL instead of LTR.
pub fn is_rtl_subject(subject: &str, fallback_rtl: bool) -> bool {
    let mut rest = subject.trim();
    loop {
        let lower = rest.to_ascii_lowercase();
        let prefix_len = if lower.starts_with("re:") {
            Some(3)
        } else if lower.starts_with("fw:") {
            Some(3)
        } else if lower.starts_with("fwd:") {
            Some(4)
        } else if lower.starts_with("aw:") || lower.starts_with("sv:") {
            Some(3)
        } else if rest.starts_with("رد:") {
            Some("رد:".len())
        } else if rest.starts_with("إعادة توجيه:") {
            Some("إعادة توجيه:".len())
        } else {
            None
        };
        if let Some(n) = prefix_len {
            rest = rest[n..].trim_start();
        } else {
            break;
        }
    }
    is_rtl_paragraph(rest, fallback_rtl)
}

/// Wraps `text` in Unicode First-Strong Isolate (`FSI` .. `PDI`).
pub fn isolate_auto(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 6);
    out.push(FSI);
    out.push_str(text);
    out.push(PDI);
    out
}

/// Wraps `text` in Unicode Left-to-Right Isolate (`LRI` .. `PDI`).
pub fn isolate_ltr(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 6);
    out.push(LRI);
    out.push_str(text);
    out.push(PDI);
    out
}

/// Wraps `text` in `FSI..PDI` when either the surrounding UI is RTL or `text`
/// itself contains RTL characters. Pure-LTR text in an LTR UI is returned
/// unchanged so English output stays byte-identical.
pub fn isolate_if_needed(text: &str, ui_rtl: bool) -> String {
    if text.is_empty() || (!ui_rtl && !has_rtl(text)) {
        text.to_owned()
    } else {
        isolate_auto(text)
    }
}

/// Formats `"Name <address>"` with bidi isolation whenever `ui_rtl` is true or
/// `name`/`address` contains RTL characters. For plain LTR names in an LTR UI,
/// returns byte-identical `"{name} <{address}>"`.
pub fn format_person(name: &str, address: &str, ui_rtl: bool) -> String {
    let name_empty = name.trim().is_empty() || name.eq_ignore_ascii_case(address);
    let addr_empty = address.is_empty();
    let needs_bidi = ui_rtl || has_rtl(name) || has_rtl(address);
    match (name_empty, addr_empty) {
        (true, _) => {
            if ui_rtl && !addr_empty {
                isolate_ltr(address)
            } else {
                address.to_owned()
            }
        }
        (false, true) => isolate_if_needed(name, ui_rtl),
        (false, false) => {
            if needs_bidi {
                format!("{} <{}>", isolate_auto(name), isolate_ltr(address))
            } else {
                format!("{name} <{address}>")
            }
        }
    }
}

/// Splits plain text into consecutive paragraph groups where each group shares
/// one resolved base direction `(is_rtl, chunk_text)`. Empty lines stay attached
/// to the surrounding paragraph direction so vertical rhythm is preserved.
pub fn split_paragraphs_by_dir(text: &str, fallback_rtl: bool) -> Vec<(bool, String)> {
    if text.is_empty() {
        return Vec::new();
    }
    let mut groups: Vec<(bool, String)> = Vec::new();
    let mut current_rtl: Option<bool> = None;
    for raw_line in text.split('\n') {
        let line = raw_line.trim_end_matches('\r');
        let line_dir = match first_strong_dir(line) {
            TextDir::Rtl => true,
            TextDir::Ltr => false,
            TextDir::Neutral => current_rtl.unwrap_or(fallback_rtl),
        };
        if let Some((last_rtl, last_text)) = groups.last_mut() {
            if *last_rtl == line_dir {
                last_text.push('\n');
                last_text.push_str(line);
                current_rtl = Some(line_dir);
                continue;
            }
        }
        groups.push((line_dir, line.to_owned()));
        current_rtl = Some(line_dir);
    }
    groups
}

/// Extracts an explicit HTML `dir="..."` value if valid (`"ltr"`, `"rtl"`, `"auto"`).
pub fn parse_html_dir(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "ltr" => Some("ltr"),
        "rtl" => Some("rtl"),
        "auto" => Some("auto"),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn first_strong_dir_detects_scripts() {
        assert_eq!(first_strong_dir("مرحبا بالعالم"), TextDir::Rtl);
        assert_eq!(first_strong_dir("שלום עולם"), TextDir::Rtl);
        assert_eq!(first_strong_dir("سلام دنیا"), TextDir::Rtl); // Persian
        assert_eq!(first_strong_dir("ہیلو دنیا"), TextDir::Rtl); // Urdu
        assert_eq!(first_strong_dir("Hello world"), TextDir::Ltr);
        assert_eq!(first_strong_dir("こんにちは世界"), TextDir::Ltr); // Japanese
        assert_eq!(first_strong_dir("你好世界"), TextDir::Ltr); // Chinese
        assert_eq!(first_strong_dir("안녕하세요"), TextDir::Ltr); // Korean
        assert_eq!(first_strong_dir("12345 !!! 🙂"), TextDir::Neutral);
        assert_eq!(first_strong_dir("٢٠٢٦/١٢/١٣"), TextDir::Neutral);
    }

    #[test]
    fn first_strong_dir_skips_isolates() {
        // Isolated English prefix followed by Arabic text -> RTL!
        let mixed = format!("{}Budget{} التقرير الربعي", LRI, PDI);
        assert_eq!(first_strong_dir(&mixed), TextDir::Rtl);
        // Isolated Arabic prefix followed by English text -> LTR!
        let mixed_ltr = format!("{}أحمد{} Quarterly report", FSI, PDI);
        assert_eq!(first_strong_dir(&mixed_ltr), TextDir::Ltr);
    }

    #[test]
    fn subject_direction_ignores_reply_prefixes() {
        assert!(is_rtl_subject("Re: اجتماع الفريق غداً", false));
        assert!(is_rtl_subject("Fwd: Re: تقرير المبيعات", false));
        assert!(!is_rtl_subject("رد: Quarterly Budget Review", true));
        assert!(is_rtl_subject("12345", true));
        assert!(!is_rtl_subject("12345", false));
    }

    #[test]
    fn format_person_isolates_mixed_and_preserves_ascii_ltr() {
        // Pure LTR in English UI: byte-identical, no invisible control chars.
        assert_eq!(format_person("Ann", "ann@x.test", false), "Ann <ann@x.test>");
        assert_eq!(format_person("", "ann@x.test", false), "ann@x.test");

        // Arabic name in English UI: isolated so `<address>` does not scramble.
        let ar_in_en = format_person("أحمد علي", "ahmed@example.com", false);
        assert_eq!(ar_in_en, format!("{FSI}أحمد علي{PDI} <{LRI}ahmed@example.com{PDI}>"));

        // English name in Arabic UI: isolated so punctuation and email stay intact.
        let en_in_ar = format_person("Alice", "alice@example.com", true);
        assert_eq!(en_in_ar, format!("{FSI}Alice{PDI} <{LRI}alice@example.com{PDI}>"));

        // Bare email in Arabic UI: LRI-isolated.
        assert_eq!(
            format_person("", "alice@example.com", true),
            format!("{LRI}alice@example.com{PDI}")
        );
    }

    #[test]
    fn split_paragraphs_separates_mixed_direction_mail() {
        let body = "مرحباً أحمد،\nيرجى مراجعة التقرير.\n\nPlease find the Q4 report attached.\nBest regards,\nAlice";
        let parts = split_paragraphs_by_dir(body, false);
        assert_eq!(parts.len(), 2);
        assert!(parts[0].0, "Arabic paragraph is RTL");
        assert!(parts[0].1.contains("مرحباً أحمد"));
        assert!(!parts[1].0, "English paragraph is LTR");
        assert!(parts[1].1.contains("Please find the Q4 report"));
    }
}
