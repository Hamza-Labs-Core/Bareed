//! Whole-body plain-text extraction and compact per-message keyed Bloom filter
//! indexing (`searchb`).
//!
//! Body text is normalized with the exact same multilingual/Arabic-aware
//! normalizer (`search::normalize`) as subjects and senders. Each message stores
//! a single compact Bloom filter record under `searchb/<account>/<folder>/<sort>/<id>`
//! whose bit positions are derived from a per-message 256-bit secret key:
//! `msg_key = HMAC-SHA256(search_key, "body-bloom-v1\0" || len(account) || account || "\0" || id)`
//! combined with SipHash-2-4 over each normalized trigram.
//!
//! Properties:
//! - Whole message bodies are searchable (up to `MAX_BODY_BLOOM_CHARS` /
//!   `MAX_BODY_BLOOM_TRIGRAMS`, covering typical 20 KB–100 KB+ emails completely).
//! - Any extraordinarily large body that exceeds the cap sets `FLAG_TRUNCATED`
//!   in its header; search treats truncated records as matches so `matches()`
//!   verifies the full body directly (zero silent misses, `incomplete = false`).
//! - Empty bodies (or bodies with < 3 normalized chars) still write a 1-byte
//!   marker `[BLOOM_VERSION | FLAG_EMPTY]` so background backfill never re-scans
//!   them and never relies on fragile prefix probes.
//! - Nothing readable from message bodies is written to disk, and independent
//!   per-message keys hide which messages share words.
use hmac::{Hmac, Mac};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::collections::HashSet;

/// Current binary record format version (stored in low 4 bits of byte 0).
/// v2 embeds an 8-byte `brief_fingerprint` (SHA-256 prefix of the encrypted
/// `brief` ciphertext) so post-startup background audits detect in-place
/// downgrade writes by older Bareed builds without decrypting any records.
/// v3 includes recipients and attachment names in the same keyed record.
pub const BLOOM_VERSION: u8 = 3;
/// Byte length of the encrypted-brief fingerprint stored in every v2 Bloom record.
pub const BRIEF_TAG_LEN: usize = 8;
/// Header flag: body exceeded the Bloom cap; search must verify full body directly.
pub const FLAG_TRUNCATED: u8 = 0x10;
/// Header flag: body had no 3-character trigrams (indexed empty marker).
pub const FLAG_EMPTY: u8 = 0x20;
/// Header flag: the record covers the text of the message's files too.
pub const FLAG_FILES: u8 = 0x40;

/// Computes the 8-byte fingerprint of a raw (already-encrypted) `brief` value.
/// Because Fernet uses a fresh random IV on every write, any older Bareed build
/// overwriting a message/brief in place produces a different tag without leaking
/// any plaintext or cross-message correlation.
#[inline]
pub fn brief_fingerprint(raw_brief: &[u8]) -> [u8; BRIEF_TAG_LEN] {
    let digest = Sha256::digest(raw_brief);
    let mut tag = [0u8; BRIEF_TAG_LEN];
    tag.copy_from_slice(&digest[..BRIEF_TAG_LEN]);
    tag
}

/// Bits per unique trigram (10 bits = 1.25 bytes/trigram, k=7 => ~0.82% per-trigram FPR,
/// ~0.0067% for 2 trigrams / 4-char word, ~0.00005% for 3 trigrams / 5-char word).
pub const BITS_PER_TRIGRAM: usize = 10;
/// Number of hash probes per trigram (`round(10 * ln 2) = 7`).
pub const BLOOM_K: u8 = 7;
/// Minimum Bloom bitset size in bytes (64 bits).
pub const MIN_BLOOM_BYTES: usize = 8;

/// Generous character cap per message before setting `FLAG_TRUNCATED` (256K normalized chars).
pub const MAX_BODY_BLOOM_CHARS: usize = 262_144;
/// Generous unique-trigram cap per message before setting `FLAG_TRUNCATED` (~40 KB max filter).
pub const MAX_BODY_BLOOM_TRIGRAMS: usize = 32_768;
/// The same two caps for the text of a message's files.
pub const MAX_FILE_BLOOM_CHARS: usize = 1 << 20;
pub const MAX_FILE_BLOOM_TRIGRAMS: usize = 65_536;

/// Pre-initialized HMAC-SHA256 base keyed with the profile's `search_key`,
/// reusable across thousands of messages without repeating ipad/opad setup.
pub type SearchHmac = Hmac<Sha256>;

/// Per-message 256-bit derived key split into two independent 128-bit SipHash-2-4 keys.
#[derive(Clone, Copy)]
pub struct MessageBloomKey {
    k0: u64,
    k1: u64,
    k2: u64,
    k3: u64,
}

impl MessageBloomKey {
    /// Derives a unique secret key for `(account, id)` from the profile's `search_key`.
    pub fn derive(base_hmac: &SearchHmac, account: &str, id: &str) -> Self {
        let mut mac = base_hmac.clone();
        mac.update(b"body-bloom-v1\0");
        mac.update(&(account.len() as u32).to_be_bytes());
        mac.update(account.as_bytes());
        mac.update(b"\0");
        mac.update(id.as_bytes());
        let bytes = mac.finalize().into_bytes();
        let u = |off: usize| u64::from_le_bytes(bytes[off..off + 8].try_into().unwrap());
        Self { k0: u(0), k1: u(8), k2: u(16), k3: u(24) }
    }

    #[inline]
    fn pair(&self, trigram: &[u8]) -> (u64, u64) {
        let h1 = siphash24(self.k0, self.k1, trigram);
        let h2 = siphash24(self.k2, self.k3, trigram) | 1;
        (h1, h2)
    }
}

/// Initializes a reusable HMAC-SHA256 base from `search_key`.
pub fn base_hmac(search_key: &[u8; 32]) -> SearchHmac {
    Hmac::<Sha256>::new_from_slice(search_key).expect("32-byte key")
}

/// Extracts searchable plain text from a stored mail record: prefers
/// `/body/content`, falling back to stripping `/html` when plain text is empty.
/// Collapses whitespace runs into single spaces so phrase queries match across
/// line breaks and indentation.
pub fn extract_body_text(msg: &Value) -> String {
    if msg["pendingPurge"].is_string() {
        return String::new();
    }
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
    let mut out = String::with_capacity(text.len().min(65_536));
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

/// Extracts unique normalized 3-character trigrams from `text` up to
/// `(max_chars, max_trigrams)`, returning `(trigrams, truncated)`.
pub fn collect_trigrams(
    text: &str,
    max_chars: usize,
    max_trigrams: usize,
) -> (Vec<String>, bool) {
    if text.is_empty() || max_chars < 3 || max_trigrams == 0 {
        return (Vec::new(), !text.is_empty());
    }
    // Bound raw scan conservatively before normalizing to guard against multi-megabyte inputs.
    let raw_limit = max_chars.saturating_mul(3);
    let mut raw_iter = text.chars();
    let mut prefix = String::with_capacity(text.len().min(65_536));
    let mut raw_truncated = false;
    for ch in raw_iter.by_ref().take(raw_limit) {
        prefix.push(ch);
    }
    if raw_iter.next().is_some() {
        raw_truncated = true;
    }
    let normalized = crate::search::normalize(&prefix);
    let mut seen: HashSet<String> = HashSet::new();
    let mut truncated = raw_truncated;
    let mut c0 = '\0';
    let mut c1 = '\0';
    let mut count = 0usize;
    let mut buf = String::with_capacity(12);
    for ch in normalized.chars() {
        if count >= max_chars {
            truncated = true;
            break;
        }
        if count >= 2 {
            buf.clear();
            buf.push(c0);
            buf.push(c1);
            buf.push(ch);
            if !seen.contains(buf.as_str()) {
                if seen.len() >= max_trigrams {
                    truncated = true;
                    break;
                }
                seen.insert(buf.clone());
            }
        }
        c0 = c1;
        c1 = ch;
        count += 1;
    }
    (seen.into_iter().collect(), truncated)
}

/// Extracts all unique normalized 3-character trigrams for a query string.
pub fn query_trigrams(term: &str) -> Vec<String> {
    let chars: Vec<char> = term.chars().collect();
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for w in chars.windows(3) {
        let tri: String = w.iter().collect();
        if seen.insert(tri.clone()) {
            out.push(tri);
        }
    }
    out
}

/// Keep fields separate during verification so a phrase cannot straddle
/// two recipients, an attachment and the body, or two different files.
pub fn mail_fields(msg: &Value, include_bcc: bool) -> Vec<String> {
    let mut fields = Vec::new();
    for key in ["toRecipients", "ccRecipients", "bccRecipients"] {
        if key == "bccRecipients" && !include_bcc {
            continue;
        }
        for person in msg[key].as_array().into_iter().flatten() {
            let email = &person["emailAddress"];
            let name = email["name"].as_str().unwrap_or_default();
            let address = email["address"].as_str().unwrap_or_default();
            fields.push(collapse_whitespace(&format!("{name} {address}")));
        }
    }
    for file in msg["attachments"].as_array().into_iter().flatten() {
        if let Some(name) = file["name"].as_str() {
            fields.push(collapse_whitespace(name));
        }
    }
    fields
}

fn indexed_text(msg: &Value) -> String {
    let mut text = extract_body_text(msg);
    for field in mail_fields(msg, true) {
        text.push('\n');
        text.push_str(&field);
    }
    text
}

/// Builds the compact binary Bloom record for `msg` under `(account, id)`,
/// tagging it with `brief_tag = brief_fingerprint(raw_brief)`.
pub fn build_body_bloom(
    base: &SearchHmac,
    account: &str,
    id: &str,
    msg: &Value,
    brief_tag: [u8; BRIEF_TAG_LEN],
) -> Vec<u8> {
    if msg["pendingPurge"].is_string() {
        return Vec::new();
    }
    let text = indexed_text(msg);
    let (trigrams, truncated) =
        collect_trigrams(&text, MAX_BODY_BLOOM_CHARS, MAX_BODY_BLOOM_TRIGRAMS);
    encode_bloom(base, account, id, &trigrams, truncated, brief_tag)
}

/// As [`build_body_bloom`], with the text of the message's files, if any were read.
pub fn build_mail_bloom(
    base: &SearchHmac,
    account: &str,
    id: &str,
    msg: &Value,
    files: Option<&str>,
    brief_tag: [u8; BRIEF_TAG_LEN],
) -> Vec<u8> {
    let Some(files) = files.filter(|_| !msg["pendingPurge"].is_string()) else {
        return build_body_bloom(base, account, id, msg, brief_tag);
    };
    let (mut trigrams, cut) =
        collect_trigrams(&indexed_text(msg), MAX_BODY_BLOOM_CHARS, MAX_BODY_BLOOM_TRIGRAMS);
    let (more, files_cut) = collect_trigrams(files, MAX_FILE_BLOOM_CHARS, MAX_FILE_BLOOM_TRIGRAMS);
    trigrams.extend(more);
    trigrams.sort_unstable();
    trigrams.dedup();
    let mut out = encode_bloom(base, account, id, &trigrams, cut || files_cut, brief_tag);
    if let Some(header) = out.first_mut() {
        *header |= FLAG_FILES;
    }
    out
}

/// The same record for a message whose summary was written again.
pub fn retag(mut record: Vec<u8>, brief_tag: [u8; BRIEF_TAG_LEN]) -> Option<Vec<u8>> {
    bloom_brief_tag(&record)?;
    let at = if record[0] & FLAG_EMPTY != 0 { 1 } else { 2 };
    record[at..at + BRIEF_TAG_LEN].copy_from_slice(&brief_tag);
    Some(record)
}

/// True if the record covers the text of the message's files.
pub fn covers_files(record: &[u8]) -> bool {
    record.first().is_some_and(|header| header & FLAG_FILES != 0)
}

/// Encodes a set of unique trigrams, truncation flag, and 8-byte encrypted-brief
/// fingerprint into a compact Bloom record.
pub fn encode_bloom(
    base: &SearchHmac,
    account: &str,
    id: &str,
    trigrams: &[String],
    truncated: bool,
    brief_tag: [u8; BRIEF_TAG_LEN],
) -> Vec<u8> {
    if trigrams.is_empty() && !truncated {
        let mut out = Vec::with_capacity(1 + BRIEF_TAG_LEN);
        out.push(BLOOM_VERSION | FLAG_EMPTY);
        out.extend_from_slice(&brief_tag);
        return out;
    }
    let flags = BLOOM_VERSION | if truncated { FLAG_TRUNCATED } else { 0 };
    if trigrams.is_empty() {
        let mut out = Vec::with_capacity(2 + BRIEF_TAG_LEN);
        out.push(flags);
        out.push(0);
        out.extend_from_slice(&brief_tag);
        return out;
    }
    let m_bytes = (trigrams.len().saturating_mul(BITS_PER_TRIGRAM))
        .div_ceil(8)
        .max(MIN_BLOOM_BYTES);
    let m_bits = (m_bytes * 8) as u128;
    let header_len = 2 + BRIEF_TAG_LEN;
    let mut out = vec![0u8; header_len + m_bytes];
    out[0] = flags;
    out[1] = BLOOM_K;
    out[2..header_len].copy_from_slice(&brief_tag);
    let bits = &mut out[header_len..];
    let key = MessageBloomKey::derive(base, account, id);
    for tri in trigrams {
        let (h1, h2) = key.pair(tri.as_bytes());
        let mut h = h1;
        for _ in 0..BLOOM_K {
            let pos = (((h as u128).wrapping_mul(m_bits)) >> 64) as usize;
            bits[pos >> 3] |= 1u8 << (pos & 7);
            h = h.wrapping_add(h2);
        }
    }
    out
}

/// True if `record` is a valid current-version Bloom record (including the empty marker).
#[cfg(test)]
pub fn is_current_bloom(record: &[u8]) -> bool {
    bloom_brief_tag(record).is_some()
}

/// Extracts the 8-byte encrypted-brief fingerprint from a current-version Bloom record.
#[inline]
pub fn bloom_brief_tag(record: &[u8]) -> Option<[u8; BRIEF_TAG_LEN]> {
    let &header = record.first()?;
    if (header & 0x0F) != BLOOM_VERSION {
        return None;
    }
    let slice = if (header & FLAG_EMPTY) != 0 {
        record.get(1..1 + BRIEF_TAG_LEN)?
    } else {
        record.get(2..2 + BRIEF_TAG_LEN)?
    };
    slice.try_into().ok()
}

/// Tests whether `record` may contain ALL `trigrams` (or was truncated and must be
/// verified against the full body). Returns `false` immediately on empty bodies or
/// on the first zero bit.
#[inline]
pub fn bloom_matches(
    record: &[u8],
    base: &SearchHmac,
    account: &str,
    id: &str,
    trigrams: &[String],
) -> bool {
    let Some(&header) = record.first() else {
        return false;
    };
    // A v2 filter cannot rule out a recipient or filename. Verify the
    // original message while the resumable background upgrade runs.
    if (header & 0x0F) == 2 {
        return true;
    }
    if (header & 0x0F) != BLOOM_VERSION {
        return false;
    }
    if (header & FLAG_TRUNCATED) != 0 {
        return true;
    }
    if (header & FLAG_EMPTY) != 0 {
        return false;
    }
    if trigrams.is_empty() {
        return true;
    }
    let header_len = 2 + BRIEF_TAG_LEN;
    if record.len() <= header_len {
        return false;
    }
    let k = record[1];
    if k == 0 {
        return false;
    }
    let bits = &record[header_len..];
    let m_bits = (bits.len() * 8) as u128;
    let key = MessageBloomKey::derive(base, account, id);
    for tri in trigrams {
        let (h1, h2) = key.pair(tri.as_bytes());
        let mut h = h1;
        for _ in 0..k {
            let pos = (((h as u128).wrapping_mul(m_bits)) >> 64) as usize;
            if (bits[pos >> 3] & (1u8 << (pos & 7))) == 0 {
                return false;
            }
            h = h.wrapping_add(h2);
        }
    }
    true
}

/// Standard SipHash-2-4 (Aumasson & Bernstein) keyed with `(k0, k1)`.
#[inline]
pub fn siphash24(k0: u64, k1: u64, data: &[u8]) -> u64 {
    let mut v0 = 0x736f6d6570736575u64 ^ k0;
    let mut v1 = 0x646f72616e646f6du64 ^ k1;
    let mut v2 = 0x6c7967656e657261u64 ^ k0;
    let mut v3 = 0x7465646279746573u64 ^ k1;

    #[inline(always)]
    fn sipround(v0: &mut u64, v1: &mut u64, v2: &mut u64, v3: &mut u64) {
        *v0 = v0.wrapping_add(*v1);
        *v1 = v1.rotate_left(13);
        *v1 ^= *v0;
        *v0 = v0.rotate_left(32);
        *v2 = v2.wrapping_add(*v3);
        *v3 = v3.rotate_left(16);
        *v3 ^= *v2;
        *v0 = v0.wrapping_add(*v3);
        *v3 = v3.rotate_left(21);
        *v3 ^= *v0;
        *v2 = v2.wrapping_add(*v1);
        *v1 = v1.rotate_left(17);
        *v1 ^= *v2;
        *v2 = v2.rotate_left(32);
    }

    let mut chunks = data.chunks_exact(8);
    for chunk in &mut chunks {
        let m = u64::from_le_bytes(chunk.try_into().unwrap());
        v3 ^= m;
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
        v0 ^= m;
    }
    let rem = chunks.remainder();
    let mut b = ((data.len() as u64) & 0xff) << 56;
    for (i, &byte) in rem.iter().enumerate() {
        b |= (byte as u64) << (i * 8);
    }
    v3 ^= b;
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    v0 ^= b;

    v2 ^= 0xff;
    for _ in 0..4 {
        sipround(&mut v0, &mut v1, &mut v2, &mut v3);
    }
    v0 ^ v1 ^ v2 ^ v3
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

/// Whether [`estimate_size`] can be trusted: Microsoft lists mail without its
/// size, and says only that there are files or pictures, not how large.
pub fn knows_size(msg: &Value) -> bool {
    if msg["size"].is_u64() {
        return true;
    }
    if msg["attachmentsSkipped"].as_array().is_some_and(|s| !s.is_empty()) {
        return false;
    }
    let files = msg["attachments"].as_array().map(Vec::as_slice).unwrap_or_default();
    if files.iter().any(|a| a["isInline"] != true) || msg["hasAttachments"] != true && !files.is_empty() {
        return files.iter().all(|a| a["size"].is_u64());
    }
    let pictures = |at: &str| msg.pointer(at).and_then(Value::as_str).is_some_and(|t| t.contains("cid:"));
    msg["hasAttachments"] != true && !pictures("/html") && !pictures("/body/content")
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_size_is_known_only_when_every_part_of_it_is() {
        for (msg, known) in [
            (json!({"size":10,"hasAttachments":true}), true),
            (json!({"body":{"content":"Hi"}}), true),
            (json!({"hasAttachments":true}), false),
            (json!({"hasAttachments":true,"attachments":[]}), false),
            (json!({"hasAttachments":true,"attachments":[{"name":"logo.png","isInline":true,"size":9}]}), false),
            (json!({"hasAttachments":true,"attachments":[{"name":"a.pdf","size":9}]}), true),
            (json!({"hasAttachments":true,"attachments":[{"name":"a.pdf"}]}), false),
            (json!({"hasAttachments":true,"attachments":[{"name":"a.pdf","size":9}],"attachmentsSkipped":["b.zip"]}), false),
            (json!({"html":"<img src=\"cid:logo\">"}), false),
            (json!({"html":"<img src=\"cid:logo\">","attachments":[{"isInline":true,"size":9}]}), true),
        ] {
            assert_eq!(knows_size(&msg), known, "{msg}");
        }
    }

    #[test]
    fn siphash24_matches_official_test_vectors() {
        // Aumasson & Bernstein official SipHash-2-4 test vectors with key 00 01 .. 0f.
        let k0 = u64::from_le_bytes([0, 1, 2, 3, 4, 5, 6, 7]);
        let k1 = u64::from_le_bytes([8, 9, 10, 11, 12, 13, 14, 15]);
        assert_eq!(siphash24(k0, k1, &[]), 0x726fdb47dd0e0e31);
        assert_eq!(siphash24(k0, k1, &[0]), 0x74f839c593dc67fd);
        let v15: Vec<u8> = (0u8..15).collect();
        assert_eq!(siphash24(k0, k1, &v15), 0xa129ca6149be45e5);
    }

    #[test]
    fn extracts_plain_body_or_html_fallback_and_collapses_whitespace() {
        let m = json!({"body": {"content": "Hello\r\n\t  world\n\nquarterly   budget"}});
        assert_eq!(extract_body_text(&m), "Hello world quarterly budget");

        let html_only = json!({"body": {"content": ""}, "html": "<p>Invoice <b>9942</b></p><p>Due soon</p>"});
        let text = extract_body_text(&html_only);
        assert!(text.contains("Invoice 9942") && text.contains("Due soon"), "{text}");
    }

    #[test]
    fn bloom_covers_whole_20k_bodies_hides_shared_words_and_marks_truncation() {
        let base = base_hmac(&[42u8; 32]);
        let tag = brief_fingerprint(b"ciphertext-1");
        let long_body = format!("{} tailkeyword99", "alpha beta gamma delta ".repeat(900));
        let m = json!({"body": {"content": long_body}});
        let b1 = build_body_bloom(&base, "acct", "msg-1", &m, tag);
        let b2 = build_body_bloom(&base, "acct", "msg-2", &m, tag);
        assert!(is_current_bloom(&b1));
        assert_eq!(bloom_brief_tag(&b1), Some(tag));
        assert_eq!(b1[0] & FLAG_TRUNCATED, 0, "20k body must not truncate");
        // Independent per-message keys mean identical bodies produce different bitsets.
        assert_ne!(&b1[2 + BRIEF_TAG_LEN..], &b2[2 + BRIEF_TAG_LEN..], "identical bodies must not share bit patterns");
        let q = query_trigrams("tailkeyword99");
        assert!(bloom_matches(&b1, &base, "acct", "msg-1", &q));
        assert!(bloom_matches(&b2, &base, "acct", "msg-2", &q));
        // Wrong message ID fails to match the other message's bloom filter.
        assert!(!bloom_matches(&b1, &base, "acct", "msg-2", &q));
        assert!(!bloom_matches(&b1, &base, "acct", "msg-1", &query_trigrams("absentword77")));

        // Empty body produces a 9-byte tagged marker.
        let empty = build_body_bloom(&base, "acct", "empty-1", &json!({"body": {"content": ""}}), tag);
        assert_eq!(empty.len(), 1 + BRIEF_TAG_LEN);
        assert_eq!(empty[0], BLOOM_VERSION | FLAG_EMPTY);
        assert_eq!(bloom_brief_tag(&empty), Some(tag));
        assert!(is_current_bloom(&empty));
        assert!(!bloom_matches(&empty, &base, "acct", "empty-1", &q));

        // Truncated record always passes bloom_matches so search verifies full body directly.
        let trunc = encode_bloom(&base, "acct", "big-1", &["abc".to_owned()], true, tag);
        assert_ne!(trunc[0] & FLAG_TRUNCATED, 0);
        assert!(bloom_matches(&trunc, &base, "acct", "big-1", &query_trigrams("anything")));
    }

    #[test]
    fn old_bloom_cannot_exclude_new_search_fields() {
        let base = base_hmac(&[7; 32]);
        let old = [2 | FLAG_EMPTY; 1 + BRIEF_TAG_LEN];
        assert!(!is_current_bloom(&old));
        assert!(bloom_matches(&old, &base, "a", "1", &query_trigrams("invoice.pdf")));
        let msg = json!({"toRecipients":[{"emailAddress":{"address":"lee@example.test"}}],
            "attachments":[{"name":"invoice.pdf"}]});
        let record = build_body_bloom(&base, "a", "1", &msg, [0; BRIEF_TAG_LEN]);
        for word in ["lee@example.test", "invoice.pdf"] {
            assert!(bloom_matches(&record, &base, "a", "1", &query_trigrams(word)));
        }
    }

    #[test]
    fn pending_purge_messages_emit_empty_bloom() {
        let base = base_hmac(&[7u8; 32]);
        let m = json!({"pendingPurge": "1", "body": {"content": "secret text"}});
        assert!(build_body_bloom(&base, "a", "1", &m, [0u8; BRIEF_TAG_LEN]).is_empty());
    }
}
