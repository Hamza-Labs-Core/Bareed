//! Isolate addresses in mixed-direction mail and remove untrusted directional controls.
pub fn strip_bidi_controls(s: &str) -> String {
    s.chars().filter(|c| !matches!(c, '\u{061c}' | '\u{200e}' | '\u{200f}' | '\u{202a}'..='\u{202e}' | '\u{2066}'..='\u{2069}')).collect()
}

pub fn safe_address(s: &str) -> String {
    let clean = strip_bidi_controls(s);
    if clean.is_empty() {
        clean
    } else {
        format!("\u{2066}{clean}\u{2069}")
    }
}
