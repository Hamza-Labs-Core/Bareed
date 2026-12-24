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
        || (0x0610..=0x061A).contains(&cp) // Arabic honorific / combining marks
        || (0x064B..=0x065F).contains(&cp) // Arabic harakat / combining marks
        || (0x0660..=0x066C).contains(&cp) // Arabic-Indic digits
        || cp == 0x0670                    // Arabic letter superscript alef (NSM)
        || (0x06D6..=0x06ED).contains(&cp) // Arabic small high/low combining marks
        || (0x06F0..=0x06F9).contains(&cp) // Extended Arabic-Indic digits
        || (0x0898..=0x089F).contains(&cp) // Arabic Extended-B combining marks
        || (0x08CA..=0x08E1).contains(&cp) // Arabic Extended-A combining marks
        || (0x08E3..=0x08FF).contains(&cp) // Arabic Extended-A combining marks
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

/// True if `c` is an untrusted Unicode bidirectional formatting/override/isolate
/// control character that could spoof display order or escape an isolate wrapper.
pub fn is_bidi_control(c: char) -> bool {
    matches!(
        c,
        '\u{061C}' // ALM (Arabic Letter Mark)
        | '\u{200E}' // LRM
        | '\u{200F}' // RLM
        | '\u{202A}' // LRE
        | '\u{202B}' // RLE
        | '\u{202C}' // PDF
        | '\u{202D}' // LRO
        | '\u{202E}' // RLO
        | '\u{2066}' // LRI
        | '\u{2067}' // RLI
        | '\u{2068}' // FSI
        | '\u{2069}' // PDI
    )
}

/// Strips untrusted Unicode bidirectional formatting controls (overrides,
/// embeddings, isolates, and directional marks) from identity fields so an
/// attacker-controlled display name or address cannot reverse surrounding text
/// or prematurely close an isolate wrapper with an unmatched `PDI`.
pub fn strip_bidi_controls(text: &str) -> String {
    if !text.chars().any(is_bidi_control) {
        return text.to_owned();
    }
    text.chars().filter(|&c| !is_bidi_control(c)).collect()
}

/// Wraps `text` in Unicode First-Strong Isolate (`FSI` .. `PDI`), stripping
/// any embedded bidi controls so nothing inside can escape the isolate.
pub fn isolate_auto(text: &str) -> String {
    let clean = strip_bidi_controls(text);
    let mut out = String::with_capacity(clean.len() + 6);
    out.push(FSI);
    out.push_str(&clean);
    out.push(PDI);
    out
}

/// Wraps `text` in Unicode Left-to-Right Isolate (`LRI` .. `PDI`), stripping
/// any embedded bidi controls so nothing inside can escape the isolate.
pub fn isolate_ltr(text: &str) -> String {
    let clean = strip_bidi_controls(text);
    let mut out = String::with_capacity(clean.len() + 6);
    out.push(LRI);
    out.push_str(&clean);
    out.push(PDI);
    out
}

/// Sanitizes and unconditionally isolates a display identity (sender name,
/// contact name, folder/calendar name, reminder title) with `FSI..PDI` after
/// stripping all untrusted bidi controls, in every UI language.
pub fn safe_identity(text: &str) -> String {
    let clean = strip_bidi_controls(text);
    if clean.is_empty() {
        clean
    } else {
        isolate_auto(&clean)
    }
}

/// Sanitizes and unconditionally isolates an email address with `LRI..PDI`
/// after stripping all untrusted bidi controls, in every UI language.
pub fn safe_address(addr: &str) -> String {
    let clean = strip_bidi_controls(addr);
    if clean.is_empty() {
        clean
    } else {
        isolate_ltr(&clean)
    }
}

/// The two parts of an address, each made safe: before the last `@`, and from
/// it on, which tells where mail really goes or comes from.
pub fn address_parts(addr: &str) -> (String, String) {
    let clean = strip_bidi_controls(addr);
    let (local, domain) = clean.split_at(clean.rfind('@').unwrap_or(clean.len()));
    (safe_address(local), safe_address(domain))
}

/// Sanitizes and isolates each sender in a `"; "`-joined conversation sender list.
pub fn safe_sender_list(text: &str) -> String {
    if text.is_empty() {
        return String::new();
    }
    text.split("; ")
        .map(safe_identity)
        .collect::<Vec<_>>()
        .join("; ")
}

/// Sanitizes and isolates a comma/semicolon-separated recipient header string
/// (such as a draft's `To`, `Cc`, or `Bcc` line), isolating each display name
/// (`FSI..PDI`) and email address (`LRI..PDI`) separately.
pub fn safe_recipient_list(raw: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    if let Ok(parsed) = crate::provider::mime::recipients(trimmed) {
        if !parsed.is_empty() {
            return parsed
                .into_iter()
                .map(|(name, addr)| format_person(&name, &addr, false))
                .collect::<Vec<_>>()
                .join(", ");
        }
    }
    trimmed
        .split([',', ';'])
        .map(str::trim)
        .filter(|part| !part.is_empty())
        .map(safe_identity)
        .collect::<Vec<_>>()
        .join(", ")
}

/// Formats `"Name <address>"` safely: strips all untrusted bidi formatting
/// controls from both `name` and `address`, and ALWAYS isolates the display
/// name (`FSI..PDI`) and email address (`LRI..PDI`) separately in every UI
/// language so spoofed RLO/override/PDI characters can never leak across them.
pub fn format_person(name: &str, address: &str, _ui_rtl: bool) -> String {
    let clean_name = strip_bidi_controls(name);
    let clean_addr = strip_bidi_controls(address);
    let name_empty = clean_name.trim().is_empty() || clean_name.eq_ignore_ascii_case(&clean_addr);
    let addr_empty = clean_addr.trim().is_empty();
    match (name_empty, addr_empty) {
        (true, true) => String::new(),
        (true, false) => isolate_ltr(&clean_addr),
        (false, true) => isolate_auto(&clean_name),
        (false, false) => format!("{} <{}>", isolate_auto(&clean_name), isolate_ltr(&clean_addr)),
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

/// Parses a single CSS `direction` property value (`rtl` or `ltr`, stripping
/// any trailing `!important`), shared across all HTML renderers.
pub fn parse_css_direction_value(value: &str) -> Option<&'static str> {
    let v = value.split('!').next().unwrap_or(value).trim();
    if v.eq_ignore_ascii_case("rtl") {
        Some("rtl")
    } else if v.eq_ignore_ascii_case("ltr") {
        Some("ltr")
    } else {
        None
    }
}

/// Extracts an explicit CSS `direction: rtl` or `direction: ltr` declaration
/// from an inline HTML `style="..."` attribute value (last valid declaration wins).
pub fn parse_css_direction(style: &str) -> Option<&'static str> {
    let mut found = None;
    for decl in style.split(';') {
        let Some((k, v)) = decl.split_once(':') else { continue };
        if !k.trim().eq_ignore_ascii_case("direction") {
            continue;
        }
        if let Some(dir) = parse_css_direction_value(v) {
            found = Some(dir);
        }
    }
    found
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
    fn format_person_always_isolates_and_strips_spoofing_controls() {
        for ui_rtl in [false, true] {
            // Plain LTR name + address: both isolated separately in both UI languages.
            assert_eq!(
                format_person("Ann", "ann@x.test", ui_rtl),
                format!("{FSI}Ann{PDI} <{LRI}ann@x.test{PDI}>")
            );
            assert_eq!(
                format_person("", "ann@x.test", ui_rtl),
                format!("{LRI}ann@x.test{PDI}")
            );

            // Arabic name + ASCII address.
            assert_eq!(
                format_person("أحمد علي", "ahmed@example.com", ui_rtl),
                format!("{FSI}أحمد علي{PDI} <{LRI}ahmed@example.com{PDI}>")
            );

            // RLO spoofing attack: `Alice\u{202E}` must NOT leak into the address.
            let rlo = format_person("Alice\u{202E}", "evil@example.com", ui_rtl);
            assert_eq!(rlo, format!("{FSI}Alice{PDI} <{LRI}evil@example.com{PDI}>"));
            assert!(!rlo.contains('\u{202E}'));

            // Unmatched PDI trying to break out of isolate wrapper.
            let pdi = format_person("Alice\u{2069}spoof", "a\u{2069}@example.com", ui_rtl);
            assert_eq!(pdi, format!("{FSI}Alicespoof{PDI} <{LRI}a@example.com{PDI}>"));
            assert_eq!(pdi.matches(PDI).count(), 2);

            // Nested overrides and embeddings (RLE + LRO + RLO + PDF + LRM/RLM + ALM).
            let nested = format_person(
                "\u{202B}\u{202D}Bob\u{202E}\u{200F}\u{061C}\u{202C}",
                "\u{202E}bob@example.com\u{202C}\u{200E}",
                ui_rtl,
            );
            assert_eq!(nested, format!("{FSI}Bob{PDI} <{LRI}bob@example.com{PDI}>"));
            assert!(!nested.chars().any(|c| matches!(
                c,
                '\u{061C}' | '\u{200E}' | '\u{200F}' | '\u{202A}'..='\u{202E}'
            )));
        }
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
