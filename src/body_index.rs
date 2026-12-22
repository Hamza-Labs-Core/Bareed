//! Bounded plain-text extraction and trigram generation for full-body search
//! indexing (`searchb`).
//!
//! Body words are normalized with the exact same multilingual/Arabic-aware
//! normalizer (`search::normalize`) as subjects and senders, and the caller
//! (`Store`) hashes every trigram with the same per-profile HMAC-SHA256
//! `search_key` so nothing readable from message bodies is written to disk.
//!
//! To keep on-disk index size and write latency strictly bounded even on huge
//! newsletters or log emails, extraction stops once either
//! `MAX_BODY_INDEX_CHARS` characters or `MAX_BODY_TRIGRAMS` unique trigrams
//! have been collected from the message body.
use serde_json::Value;
use std::collections::BTreeSet;

/// Maximum normalized characters of a message body considered for trigram indexing.
pub const MAX_BODY_INDEX_CHARS: usize = 4_096;

/// Hard upper bound on unique body trigrams stored per message.
pub const MAX_BODY_TRIGRAMS: usize = 512;

/// Extracts searchable plain text from a stored mail record: prefers
/// `/body/content`, falling back to stripping `/html` when plain text is empty.
/// Collapses whitespace runs into single spaces so phrase queries match across
/// line breaks and indentation.
pub fn extract_body_text(msg: &Value) -> String {
    let raw = msg
        .pointer("/body/content")
        .and_then(Value::as_str)
        .unwrap_or("");
    let owned;
    let source = if raw.trim().is_empty() {
        let html = msg.get("html").and_then(Value::as_str).unwrap_or("");
        if html.trim().is_empty() {
            return String::new();
        }
        owned = crate::rich::plain(html);
        owned.as_str()
    } else {
        raw
    };
    collapse_whitespace(source)
}

/// Collapses any run of whitespace into a single ASCII space and trims ends.
pub fn collapse_whitespace(text: &str) -> String {
    let mut out = String::with_capacity(text.len().min(MAX_BODY_INDEX_CHARS * 2));
    let mut prev_space = true;
    for ch in text.chars() {
        if ch.is_whitespace() {
            if !prev_space {
                out.push(' ');
                prev_space = true;
            }
        } else {
            out.push(ch);
            prev_space = false;
        }
    }
    if out.ends_with(' ') {
        out.pop();
    }
    out
}

/// Returns the bounded set of normalized 3-character trigrams for a message
/// body, stopping as soon as `MAX_BODY_INDEX_CHARS` or `MAX_BODY_TRIGRAMS` is
/// reached. All trigrams within the scanned prefix are emitted without gaps so
/// substring and phrase queries on the indexed prefix never miss a trigram.
pub fn body_trigrams(msg: &Value) -> BTreeSet<String> {
    if msg["pendingPurge"].is_string() {
        return BTreeSet::new();
    }
    let text = extract_body_text(msg);
    bounded_trigrams(&text, MAX_BODY_INDEX_CHARS, MAX_BODY_TRIGRAMS)
}

/// Returns the first body trigram (if any), used by resumable background
/// reindexing to probe whether a message already has `searchb` postings without
/// recomputing or rewriting all of them.
pub fn first_body_trigram(msg: &Value) -> Option<String> {
    if msg["pendingPurge"].is_string() {
        return None;
    }
    let text = extract_body_text(msg);
    let prefix: String = text.chars().take(12).collect();
    let normalized = crate::search::normalize(&prefix);
    let chars: Vec<char> = normalized.chars().take(3).collect();
    if chars.len() < 3 {
        None
    } else {
        Some(chars.into_iter().collect())
    }
}

/// Computes normalized trigrams from `text`, bounded by both character count
/// and maximum unique trigram count.
pub fn bounded_trigrams(text: &str, max_chars: usize, max_trigrams: usize) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    if max_chars < 3 || max_trigrams == 0 {
        return out;
    }
    // Bound raw characters before normalization to avoid allocating megabytes on huge emails.
    let slice: String = text.chars().take(max_chars.saturating_mul(2)).collect();
    let normalized = crate::search::normalize(&slice);
    let chars: Vec<char> = normalized.chars().take(max_chars).collect();
    for w in chars.windows(3) {
        let tri: String = w.iter().collect();
        if out.len() >= max_trigrams && !out.contains(&tri) {
            break;
        }
        out.insert(tri);
    }
    out
}

/// Approximate message size in bytes for `Size` sorting (computed from stored
/// body, HTML, and attachment metadata without touching disk).
pub fn estimate_size(msg: &Value) -> u64 {
    if let Some(n) = msg.get("size").and_then(Value::as_u64) {
        return n;
    }
    let body_len = msg
        .pointer("/body/content")
        .and_then(Value::as_str)
        .map_or(0, str::len) as u64;
    let html_len = msg.get("html").and_then(Value::as_str).map_or(0, str::len) as u64;
    let attach_len: u64 = msg
        .get("attachments")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .map(|a| a.get("size").and_then(Value::as_u64).unwrap_or(0))
        .sum();
    body_len.max(html_len).saturating_add(attach_len)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn extracts_plain_body_or_html_fallback_and_collapses_whitespace() {
        let m = json!({"body": {"content": "Hello\r\n\t  world\n\nquarterly   budget"}});
        assert_eq!(extract_body_text(&m), "Hello world quarterly budget");

        let html_only = json!({"body": {"content": ""}, "html": "<p>Invoice <b>9942</b></p><p>Due soon</p>"});
        let text = extract_body_text(&html_only);
        assert!(text.contains("Invoice 9942") && text.contains("Due soon"), "{text}");
    }

    #[test]
    fn bounds_trigrams_on_huge_bodies_and_normalizes_arabic() {
        // Huge body with thousands of distinct 3-letter sequences stays strictly <= MAX_BODY_TRIGRAMS.
        let mut huge = String::new();
        for i in 0..5_000u32 {
            huge.push_str(&format!("w{i:04} "));
        }
        let m = json!({"body": {"content": huge}});
        let tris = body_trigrams(&m);
        assert_eq!(tris.len(), MAX_BODY_TRIGRAMS);
        assert!(tris.contains("w00"));
        assert!(tris.contains("000"));

        // Arabic diacritics and letter variants normalize identically to search::normalize.
        let ar = json!({"body": {"content": "مَدْرَسَة إِبْرَاهِيم"}});
        let ar_tris = body_trigrams(&ar);
        assert!(ar_tris.contains("مدر"));
        assert!(ar_tris.contains("رسه"), "ta marbuta folds to ha: {ar_tris:?}");
        assert!(ar_tris.contains("ابر"), "alef with hamza folds to bare alef: {ar_tris:?}");
        assert_eq!(first_body_trigram(&ar), Some("مدر".to_owned()));
    }

    #[test]
    fn pending_purge_messages_emit_no_body_trigrams() {
        let m = json!({"pendingPurge": "1", "body": {"content": "secret text"}});
        assert!(body_trigrams(&m).is_empty());
        assert_eq!(first_body_trigram(&m), None);
    }
}
